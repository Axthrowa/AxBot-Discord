//! G15 2. kısım (`/oyun` alt komutları): satranç, evcil hayvan, çiftlik, gacha (istek listesiyle) ve klanlar.

use std::time::Duration;

use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ComponentInteractionCollector, ComponentInteractionDataKind, CreateActionRow, CreateButton,
    CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption, GuildId, Mentionable,
    UserId,
};
use poise::CreateReply;

use super::fun::{finish, game_embed, opponent, reject, reward, update};
use super::moderation::reply_private;
use crate::data::Context;
use crate::db::snowflake;
use crate::economy::{self, cash};
use crate::error::Error;
use crate::games::chess::{self, Move, Position, Status};
use crate::games::collect::{self, PET_KINDS};

fn now() -> i64 {
    serenity::Timestamp::now().unix_timestamp()
}

fn ids(guild: GuildId, user: UserId) -> Result<(i64, i64), Error> {
    Ok((snowflake(guild.get())?, snowflake(user.get())?))
}

// ---------------------------------------------------------------- Satranç

fn chess_board(pos: &Position, marked: Option<usize>) -> String {
    let mut out = String::from("```\n   a b c d e f g h\n");
    for r in (0..8).rev() {
        out.push_str(&format!("{} ", r + 1));
        for c in 0..8 {
            let sq = r * 8 + c;
            out.push(if Some(sq) == marked { '[' } else { ' ' });
            out.push(chess::glyph(pos.board[sq]));
        }
        out.push('\n');
    }
    out.push_str("```");
    out
}

/// Satranç: benimle ya da bir üyeyle. Önce taşı, sonra gideceği kareyi menüden seç (terfi hep vezir).
#[poise::command(slash_command, guild_only, rename = "satranç")]
pub async fn satranc(
    ctx: Context<'_>,
    #[description = "Rakip (boşsa benimle oynarsın)"] rakip: Option<serenity::User>,
) -> Result<(), Error> {
    let black = match opponent(ctx, rakip) {
        Ok(p) => p,
        Err(m) => return reply_private(ctx, m).await,
    };
    let white = ctx.author().id;
    let id = ctx.id();
    let mut pos = Position::default();
    let mut picked: Option<usize> = None;
    let name = |w: bool| if w { white.mention().to_string() } else { black.map_or_else(|| "🤖 AxBot".to_owned(), |u| u.mention().to_string()) };
    let moves_of = |pos: &Position| pos.legal().into_iter().filter(|m| m.promo.is_none() || m.promo == Some(chess::QUEEN)).collect::<Vec<Move>>();
    let controls = |pos: &Position, picked: Option<usize>, off: bool| -> Vec<CreateActionRow> {
        if off {
            return Vec::new();
        }
        let moves = moves_of(pos);
        let menu = match picked {
            None => {
                let mut froms: Vec<usize> = moves.iter().map(|m| m.from).collect();
                froms.sort_unstable();
                froms.dedup();
                let options = froms.iter().take(25).map(|f| CreateSelectMenuOption::new(format!("{} {}", chess::glyph(pos.board[*f]), chess::square_name(*f)), f.to_string())).collect();
                CreateSelectMenu::new(format!("sc:{id}:from"), CreateSelectMenuKind::String { options }).placeholder("Oynatacağın taşı seç")
            }
            Some(from) => {
                let options = moves.iter().filter(|m| m.from == from).take(25).map(|m| CreateSelectMenuOption::new(chess::square_name(m.to), m.to.to_string())).collect();
                CreateSelectMenu::new(format!("sc:{id}:to"), CreateSelectMenuKind::String { options }).placeholder(format!("{} nereye?", chess::square_name(from)))
            }
        };
        vec![
            CreateActionRow::SelectMenu(menu),
            CreateActionRow::Buttons(vec![
                CreateButton::new(format!("sc:{id}:geri")).label("Başka taş").style(ButtonStyle::Secondary).disabled(picked.is_none()),
                CreateButton::new(format!("sc:{id}:pes")).label("Pes et").emoji('🏳').style(ButtonStyle::Danger),
            ]),
        ]
    };
    let title = "♟️ Satranç";
    let text = |pos: &Position, picked: Option<usize>, line: &str| {
        let check = if pos.in_check() { " · **Şah!**" } else { "" };
        format!("♔ {} vs ♚ {}\n{}\nSıra: {}{check}\n{line}", name(true), name(false), chess_board(pos, picked), name(pos.white))
    };
    let reply = ctx.send(CreateReply::default().embed(game_embed(title, text(&pos, None, ""))).components(controls(&pos, None, false))).await?;
    let message = reply.message().await?.id;
    loop {
        let Some(press) = ComponentInteractionCollector::new(ctx.serenity_context()).message_id(message).timeout(Duration::from_secs(600)).await else {
            return finish(ctx, &reply, message, CreateReply::default().embed(game_embed(title, text(&pos, None, &format!("⏰ {} 10 dakika oynamadı; oyun bitti.", name(pos.white))))).components(Vec::new())).await;
        };
        let player = if pos.white { Some(white) } else { black };
        let action = press.data.custom_id.rsplit(':').next().unwrap_or_default().to_owned();
        if action == "pes" && (press.user.id == white || Some(press.user.id) == black) {
            let quitter_white = press.user.id == white;
            let line = format!("🏳️ {} pes etti. Kazanan: {}", name(quitter_white), name(!quitter_white));
            update(ctx, &press, game_embed(title, text(&pos, None, &line)), Vec::new()).await;
            return Ok(());
        }
        if Some(press.user.id) != player {
            reject(ctx, &press, if press.user.id == white || Some(press.user.id) == black { "Sıra sende değil." } else { "Bu oyunda değilsin." }).await;
            continue;
        }
        let value = match &press.data.kind {
            ComponentInteractionDataKind::StringSelect { values } => values.first().and_then(|v| v.parse::<usize>().ok()),
            _ => None,
        };
        match (action.as_str(), value, picked) {
            ("geri", _, _) => picked = None,
            ("from", Some(from), _) => picked = Some(from),
            ("to", Some(to), Some(from)) => {
                let Some(m) = moves_of(&pos).into_iter().find(|m| m.from == from && m.to == to) else {
                    reject(ctx, &press, "Bu hamle geçersiz.").await;
                    continue;
                };
                pos = pos.apply(m);
                picked = None;
                let mut line = format!("Son hamle: {}-{}", chess::square_name(m.from), chess::square_name(m.to));
                // Bot, ayrı iş parçacığında düşünür (birkaç yüz ms).
                if black.is_none() && !pos.white && matches!(pos.status(), Status::Playing | Status::Check) {
                    let thinking = pos.clone();
                    if let Ok(Some(reply_move)) = tokio::task::spawn_blocking(move || chess::best_move(&thinking, 3)).await {
                        pos = pos.apply(reply_move);
                        line = format!("🤖 {}-{}", chess::square_name(reply_move.from), chess::square_name(reply_move.to));
                    }
                }
                let end = match pos.status() {
                    Status::Checkmate => {
                        let winner_white = !pos.white;
                        let bonus = match (winner_white, black) {
                            (true, _) => reward(ctx, white, 100).await,
                            (false, Some(u)) => reward(ctx, u, 100).await,
                            (false, None) => String::new(),
                        };
                        Some(format!("♚ **Şah mat!** Kazanan: {}{bonus}", name(winner_white)))
                    }
                    Status::Stalemate => Some("🤝 Pat: berabere.".to_owned()),
                    _ => None,
                };
                if let Some(end) = end {
                    update(ctx, &press, game_embed(title, text(&pos, None, &format!("{line}\n{end}"))), Vec::new()).await;
                    return Ok(());
                }
                update(ctx, &press, game_embed(title, text(&pos, None, &line)), controls(&pos, None, false)).await;
                continue;
            }
            _ => {}
        }
        update(ctx, &press, game_embed(title, text(&pos, picked, "")), controls(&pos, picked, false)).await;
    }
}

// ---------------------------------------------------------------- Evcil hayvan

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum PetAction {
    #[name = "Durum"]
    Status,
    #[name = "Sahiplen"]
    Adopt,
    #[name = "Besle"]
    Feed,
    #[name = "Oyna"]
    Play,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum PetKind {
    Kedi,
    #[name = "Köpek"]
    Kopek,
    #[name = "Tavşan"]
    Tavsan,
    Ejderha,
    #[name = "Kaplumbağa"]
    Kaplumbaga,
    #[name = "Baykuş"]
    Baykus,
}

impl PetKind {
    fn name(self) -> &'static str {
        PET_KINDS[self as usize].0
    }
}

/// Evcil hayvan: sahiplen, besle, onunla oyna. Bakılmayan hayvan huysuzlaşır.
#[poise::command(slash_command, guild_only, rename = "evcil")]
pub async fn evcil(
    ctx: Context<'_>,
    #[rename = "işlem"]
    #[description = "Ne yapılsın?"]
    islem: PetAction,
    #[rename = "tür"]
    #[description = "Sahiplenirken hayvanın türü"]
    tur: Option<PetKind>,
    #[description = "Sahiplenirken hayvanın adı"]
    #[max_length = 24]
    ad: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else { return Ok(()) };
    let user = ctx.author().id;
    let (g, u) = ids(guild, user)?;
    let db = &ctx.data().db;
    let pet: Option<(String, String, i32, i64, i64)> = sqlx::query_as(
        "SELECT name, kind, xp, EXTRACT(EPOCH FROM last_fed)::BIGINT, EXTRACT(EPOCH FROM last_played)::BIGINT FROM game_pets WHERE guild_id = $1 AND user_id = $2",
    )
    .bind(g)
    .bind(u)
    .fetch_optional(db)
    .await?;
    let t = now();
    let card = |name: &str, kind: &str, xp: i32, fed: i64, played: i64, line: &str| {
        let (full, joy) = (collect::fullness(t - fed), collect::joy(t - played));
        game_embed(
            &format!("{} {name}", collect::pet_emoji(kind)),
            format!(
                "{kind} · Seviye **{}** ({xp} XP)\n🍖 Tokluk {}\n🎾 Mutluluk {}\nRuh hâli: {}\n{line}",
                collect::pet_level(xp),
                collect::bar(full),
                collect::bar(joy),
                collect::mood(full, joy)
            ),
        )
    };
    match (islem, pet) {
        (PetAction::Adopt, Some(_)) => reply_private(ctx, "Zaten bir evcil hayvanın var; ona iyi bak! 🐾").await,
        (PetAction::Adopt, None) => {
            let (Some(kind), Some(name)) = (tur, ad.map(|a| a.trim().to_owned()).filter(|a| !a.is_empty())) else {
                return reply_private(ctx, "Sahiplenmek için `tür` ve `ad` seç.").await;
            };
            sqlx::query("INSERT INTO game_pets (guild_id, user_id, name, kind) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
                .bind(g)
                .bind(u)
                .bind(&name)
                .bind(kind.name())
                .execute(db)
                .await?;
            ctx.send(CreateReply::default().embed(card(&name, kind.name(), 0, t, t, "🎉 Yeni dostunla tanış!"))).await?;
            Ok(())
        }
        (_, None) => reply_private(ctx, "Henüz evcil hayvanın yok: `/oyun evcil işlem:Sahiplen tür:… ad:…`").await,
        (PetAction::Status, Some((name, kind, xp, fed, played))) => {
            ctx.send(CreateReply::default().embed(card(&name, &kind, xp, fed, played, ""))).await?;
            Ok(())
        }
        (PetAction::Feed, Some((name, kind, xp, _, played))) => {
            let mut tx = db.begin().await?;
            if economy::spend(&mut *tx, guild, user, collect::FEED_COST).await?.is_none() {
                return reply_private(ctx, format!("Mama {} — cüzdanında yeterli para yok.", cash(guild, collect::FEED_COST))).await;
            }
            sqlx::query("UPDATE game_pets SET last_fed = now(), xp = xp + 5 WHERE guild_id = $1 AND user_id = $2").bind(g).bind(u).execute(&mut *tx).await?;
            tx.commit().await?;
            let line = format!("🍖 {name} karnını doyurdu! (-{}, +5 XP)", cash(guild, collect::FEED_COST));
            ctx.send(CreateReply::default().embed(card(&name, &kind, xp + 5, t, played, &line))).await?;
            Ok(())
        }
        (PetAction::Play, Some((name, kind, xp, fed, played))) => {
            if t - played < collect::PLAY_COOLDOWN_SECS {
                return reply_private(ctx, format!("{name} biraz dinleniyor; <t:{}:R> tekrar oynayabilirsin.", played + collect::PLAY_COOLDOWN_SECS)).await;
            }
            // Süre veritabanında da denetlenir: aynı anda iki kez kullanılırsa ödül bir kez verilir.
            let rested = sqlx::query(
                "UPDATE game_pets SET last_played = now(), xp = xp + 10
                 WHERE guild_id = $1 AND user_id = $2 AND EXTRACT(EPOCH FROM now() - last_played) >= $3 - 1",
            )
            .bind(g)
            .bind(u)
            .bind(collect::PLAY_COOLDOWN_SECS)
            .execute(db)
            .await?;
            if rested.rows_affected() == 0 {
                return reply_private(ctx, format!("{name} biraz dinleniyor; az önce oynadınız.")).await;
            }
            // Tok ve mutlu hayvan sahibine ufak bir hediye getirir.
            let gift = if collect::fullness(t - fed) >= 50 { reward(ctx, user, 15).await } else { String::new() };
            let line = format!("🎾 {name} ile oynadın! (+10 XP){gift}");
            ctx.send(CreateReply::default().embed(card(&name, &kind, xp + 10, fed, t, &line))).await?;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------- Çiftlik

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum FarmAction {
    #[name = "Durum"]
    Status,
    #[name = "Ek (boş tarlalara)"]
    Plant,
    #[name = "Hasat et"]
    Harvest,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum CropChoice {
    #[name = "Buğday (1 sa)"]
    Bugday,
    #[name = "Domates (3 sa)"]
    Domates,
    #[name = "Mısır (6 sa)"]
    Misir,
    #[name = "Çilek (12 sa)"]
    Cilek,
    #[name = "Balkabağı (24 sa)"]
    Balkabagi,
}

/// Çiftlik: 4 tarlaya tohum ek, olgunlaşınca hasat edip sat.
#[poise::command(slash_command, guild_only, rename = "çiftlik")]
pub async fn ciftlik(
    ctx: Context<'_>,
    #[rename = "işlem"]
    #[description = "Ne yapılsın?"]
    islem: FarmAction,
    #[rename = "ürün"]
    #[description = "Ekilecek ürün"]
    urun: Option<CropChoice>,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else { return Ok(()) };
    let user = ctx.author().id;
    let (g, u) = ids(guild, user)?;
    let db = &ctx.data().db;
    let plots: Vec<(i16, String, i64)> =
        sqlx::query_as("SELECT plot, crop, EXTRACT(EPOCH FROM planted_at)::BIGINT FROM game_farm_plots WHERE guild_id = $1 AND user_id = $2 ORDER BY plot")
            .bind(g)
            .bind(u)
            .fetch_all(db)
            .await?;
    let t = now();
    let mut line = String::new();
    match islem {
        FarmAction::Status => {}
        FarmAction::Plant => {
            let Some(crop) = urun.map(|c| &collect::CROPS[c as usize]) else {
                return reply_private(ctx, "Ne ekileceğini `ürün` ile seç.").await;
            };
            let empty: Vec<i16> = (1..=collect::PLOTS).filter(|p| !plots.iter().any(|(q, _, _)| q == p)).collect();
            let mut planted = 0;
            let mut tx = db.begin().await?;
            for plot in empty {
                if economy::spend(&mut *tx, guild, user, crop.seed).await?.is_none() {
                    break;
                }
                let sown = sqlx::query("INSERT INTO game_farm_plots (guild_id, user_id, plot, crop) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
                    .bind(g)
                    .bind(u)
                    .bind(plot)
                    .bind(crop.name)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if sown == 0 {
                    // Aynı anda gelen başka bir komut bu tarlayı ekmiş: tohum parası geri verilir.
                    economy::add(&mut *tx, guild, user, crop.seed).await?;
                    continue;
                }
                planted += 1;
            }
            tx.commit().await?;
            line = match planted {
                0 => "Boş tarla ya da tohum parası yok.".to_owned(),
                n => format!("{} {n} tarlaya {} ekildi (-{}). Hasat: <t:{}:R>", crop.emoji, crop.name, cash(guild, crop.seed * n), t + crop.hours * 3600),
            };
        }
        FarmAction::Harvest => {
            let ripe: Vec<(i16, &collect::Crop)> =
                plots.iter().filter_map(|(p, name, at)| collect::crop(name).filter(|c| collect::ripe_in(c, t - at) == 0).map(|c| (*p, c))).collect();
            if ripe.is_empty() {
                line = "Henüz olgun ürün yok.".to_owned();
            } else {
                let mut tx = db.begin().await?;
                let mut earned = 0;
                for (plot, crop) in &ripe {
                    let gone = sqlx::query("DELETE FROM game_farm_plots WHERE guild_id = $1 AND user_id = $2 AND plot = $3").bind(g).bind(u).bind(plot).execute(&mut *tx).await?;
                    if gone.rows_affected() > 0 {
                        earned += crop.price;
                    }
                }
                economy::add(&mut *tx, guild, user, earned).await?;
                tx.commit().await?;
                line = format!("🧺 {} tarla hasat edildi: **+{}**", ripe.len(), cash(guild, earned));
            }
        }
    }
    let plots: Vec<(i16, String, i64)> =
        sqlx::query_as("SELECT plot, crop, EXTRACT(EPOCH FROM planted_at)::BIGINT FROM game_farm_plots WHERE guild_id = $1 AND user_id = $2 ORDER BY plot")
            .bind(g)
            .bind(u)
            .fetch_all(db)
            .await?;
    let mut fields = String::new();
    for plot in 1..=collect::PLOTS {
        let state = match plots.iter().find(|(p, _, _)| *p == plot).and_then(|(_, name, at)| collect::crop(name).map(|c| (c, *at))) {
            None => "🟫 boş".to_owned(),
            Some((c, at)) => match collect::ripe_in(c, t - at) {
                0 => format!("{} {} — **hasada hazır**", c.emoji, c.name),
                left => format!("🌱 {} — <t:{}:R>", c.name, t + left),
            },
        };
        fields.push_str(&format!("**{plot}.** {state}\n"));
    }
    let prices = collect::CROPS.iter().map(|c| format!("{} {} {}→{}", c.emoji, c.name, c.seed, c.price)).collect::<Vec<_>>().join(" · ");
    ctx.send(CreateReply::default().embed(game_embed("🚜 Çiftliğin", format!("{fields}\n{line}\n-# Tohum→satış: {prices}")))).await?;
    Ok(())
}

// ---------------------------------------------------------------- Gacha

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum GachaAction {
    #[name = "Kart çek"]
    Draw,
    #[name = "Koleksiyon"]
    Collection,
    #[name = "İstek listesine ekle"]
    Wish,
    #[name = "İstek listesinden çıkar"]
    Unwish,
    #[name = "İstek listesi"]
    Wishlist,
}

async fn card_names(_ctx: Context<'_>, partial: &str) -> Vec<String> {
    let key = crate::games::hangman::tr_lower(partial);
    collect::CARDS.iter().map(|c| c.name.to_owned()).filter(|n| crate::games::hangman::tr_lower(n).contains(&key)).take(25).collect()
}

/// Gacha: kart çek, koleksiyonunu tamamla; istek listendeki kartı biri çekerse haber verilir.
#[poise::command(slash_command, guild_only, rename = "gacha", user_cooldown = 5)]
pub async fn gacha(
    ctx: Context<'_>,
    #[rename = "işlem"]
    #[description = "Ne yapılsın?"]
    islem: GachaAction,
    #[description = "İstek listesi için kart"]
    #[autocomplete = "card_names"]
    kart: Option<String>,
    #[rename = "üye"]
    #[description = "Koleksiyonuna / istek listesine bakılacak üye"]
    uye: Option<serenity::User>,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else { return Ok(()) };
    let who = uye.as_ref().map_or(ctx.author().id, |u| u.id);
    let (g, u) = ids(guild, who)?;
    let db = &ctx.data().db;
    match islem {
        GachaAction::Draw => {
            let me = ctx.author().id;
            let mut tx = db.begin().await?;
            if economy::spend(&mut *tx, guild, me, collect::GACHA_COST).await?.is_none() {
                return reply_private(ctx, format!("Bir çekiliş {} — cüzdanında yeterli para yok.", cash(guild, collect::GACHA_COST))).await;
            }
            let card = collect::draw(crate::rand_util::random_u64(), crate::rand_util::random_u64());
            let (g, m) = ids(guild, me)?;
            let (count,): (i32,) = sqlx::query_as(
                "INSERT INTO game_gacha_cards (guild_id, user_id, card) VALUES ($1, $2, $3) \
                 ON CONFLICT (guild_id, user_id, card) DO UPDATE SET count = game_gacha_cards.count + 1 RETURNING count",
            )
            .bind(g)
            .bind(m)
            .bind(card.name)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            let wishers: Vec<(i64,)> = sqlx::query_as("SELECT user_id FROM game_gacha_wishlist WHERE guild_id = $1 AND card = $2 AND user_id <> $3 LIMIT 10")
                .bind(g)
                .bind(card.name)
                .bind(m)
                .fetch_all(db)
                .await?;
            let wish_users: Vec<UserId> = wishers.iter().filter_map(|(id,)| u64::try_from(*id).ok().map(UserId::new)).collect();
            let mut text = format!("{} **{}**\n{}\n{}", card.emoji, card.name, card.rarity.label(), if count > 1 { format!("Kopya ×{count}") } else { "✨ Yeni kart!".to_owned() });
            if !wish_users.is_empty() {
                text.push_str(&format!("\n\n📣 İstek listesinde vardı: {}", wish_users.iter().map(|u| u.mention().to_string()).collect::<Vec<_>>().join(" ")));
            }
            ctx.send(
                CreateReply::default()
                    .content(me.mention().to_string())
                    .embed(game_embed("🎴 Gacha", text))
                    .allowed_mentions(serenity::CreateAllowedMentions::new().users(wish_users)),
            )
            .await?;
            Ok(())
        }
        GachaAction::Collection => {
            let owned: Vec<(String, i32)> = sqlx::query_as("SELECT card, count FROM game_gacha_cards WHERE guild_id = $1 AND user_id = $2").bind(g).bind(u).fetch_all(db).await?;
            let mut lines = Vec::new();
            for c in collect::CARDS {
                let n = owned.iter().find(|(name, _)| name == c.name).map_or(0, |(_, n)| *n);
                lines.push(if n > 0 { format!("{} {} ×{n} · {}", c.emoji, c.name, c.rarity.label()) } else { format!("❔ ??? · {}", c.rarity.label()) });
            }
            let have = collect::CARDS.iter().filter(|c| owned.iter().any(|(n, _)| n == c.name)).count();
            ctx.send(CreateReply::default().embed(game_embed("🎴 Koleksiyon", format!("{} · **{have}/{}**\n\n{}", who.mention(), collect::CARDS.len(), lines.join("\n"))))).await?;
            Ok(())
        }
        GachaAction::Wish | GachaAction::Unwish => {
            let Some(card) = kart.as_deref().and_then(collect::card) else {
                return reply_private(ctx, "Kartı `kart` seçeneğinden seç.").await;
            };
            let (g, m) = ids(guild, ctx.author().id)?;
            let wish = matches!(islem, GachaAction::Wish);
            if wish {
                let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM game_gacha_wishlist WHERE guild_id = $1 AND user_id = $2").bind(g).bind(m).fetch_one(db).await?;
                if n >= 10 {
                    return reply_private(ctx, "İstek listende en fazla 10 kart olabilir.").await;
                }
                sqlx::query("INSERT INTO game_gacha_wishlist (guild_id, user_id, card) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING").bind(g).bind(m).bind(card.name).execute(db).await?;
            } else {
                sqlx::query("DELETE FROM game_gacha_wishlist WHERE guild_id = $1 AND user_id = $2 AND card = $3").bind(g).bind(m).bind(card.name).execute(db).await?;
            }
            reply_private(ctx, format!("{} {} istek listesi{}", card.emoji, card.name, if wish { "ne eklendi. Biri çekerse haber veririm." } else { "nden çıkarıldı." })).await
        }
        GachaAction::Wishlist => {
            let list: Vec<(String,)> = sqlx::query_as("SELECT card FROM game_gacha_wishlist WHERE guild_id = $1 AND user_id = $2 ORDER BY card").bind(g).bind(u).fetch_all(db).await?;
            let text = if list.is_empty() {
                "İstek listesi boş.".to_owned()
            } else {
                list.iter().filter_map(|(n,)| collect::card(n)).map(|c| format!("{} {} · {}", c.emoji, c.name, c.rarity.label())).collect::<Vec<_>>().join("\n")
            };
            ctx.send(CreateReply::default().embed(game_embed("⭐ İstek listesi", format!("{}\n\n{text}", who.mention())))).await?;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------- Klanlar

const CLAN_COST: i64 = 1_000;
const CLAN_MAX: i64 = 20;

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum ClanAction {
    #[name = "Bilgi"]
    Info,
    #[name = "Kur"]
    Create,
    #[name = "Katıl"]
    Join,
    #[name = "Ayrıl"]
    Leave,
    #[name = "Kasaya yatır"]
    Deposit,
    #[name = "Kasadan çek (kurucu)"]
    Withdraw,
    #[name = "Sıralama"]
    Top,
}

/// Klanlar: kur, katıl, ortak kasaya para yatır; en zengin klanlar sıralanır.
#[poise::command(slash_command, guild_only, rename = "klan")]
pub async fn klan(
    ctx: Context<'_>,
    #[rename = "işlem"]
    #[description = "Ne yapılsın?"]
    islem: ClanAction,
    #[description = "Klan adı (kur / katıl / bilgi)"]
    #[max_length = 32]
    ad: Option<String>,
    #[description = "Miktar (yatır / çek: örn. 500, 1k, hepsi)"]
    miktar: Option<String>,
) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else { return Ok(()) };
    let me = ctx.author().id;
    let (g, m) = ids(guild, me)?;
    let db = &ctx.data().db;
    let mine: Option<(i64, String, i64, i64)> = sqlx::query_as(
        "SELECT c.id, c.name, c.owner_id, c.bank FROM game_clan_members m JOIN game_clans c ON c.id = m.clan_id WHERE m.guild_id = $1 AND m.user_id = $2",
    )
    .bind(g)
    .bind(m)
    .fetch_optional(db)
    .await?;
    let name = ad.map(|a| a.trim().to_owned()).filter(|a| !a.is_empty());
    match islem {
        ClanAction::Create => {
            if mine.is_some() {
                return reply_private(ctx, "Zaten bir klandasın; önce ayrıl.").await;
            }
            let Some(name) = name.filter(|n| n.chars().count() >= 3) else {
                return reply_private(ctx, "Klan adı en az 3 karakter olmalı.").await;
            };
            let mut tx = db.begin().await?;
            if economy::spend(&mut *tx, guild, me, CLAN_COST).await?.is_none() {
                return reply_private(ctx, format!("Klan kurmak {} — cüzdanında yeterli para yok.", cash(guild, CLAN_COST))).await;
            }
            let created: Option<(i64,)> =
                sqlx::query_as("INSERT INTO game_clans (guild_id, name, owner_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING RETURNING id").bind(g).bind(&name).bind(m).fetch_optional(&mut *tx).await?;
            let Some((id,)) = created else {
                return reply_private(ctx, "Bu adda bir klan zaten var.").await;
            };
            sqlx::query("INSERT INTO game_clan_members (guild_id, user_id, clan_id) VALUES ($1, $2, $3)").bind(g).bind(m).bind(id).execute(&mut *tx).await?;
            tx.commit().await?;
            ctx.say(format!("🏰 **{name}** klanı kuruldu! Arkadaşların `/oyun klan işlem:Katıl ad:{name}` ile katılabilir.")).await?;
            Ok(())
        }
        ClanAction::Join => {
            if mine.is_some() {
                return reply_private(ctx, "Zaten bir klandasın; önce ayrıl.").await;
            }
            let Some(name) = name else { return reply_private(ctx, "Katılacağın klanın adını yaz.").await };
            let clan: Option<(i64, String, i64)> = sqlx::query_as(
                "SELECT c.id, c.name, (SELECT COUNT(*) FROM game_clan_members m WHERE m.clan_id = c.id) FROM game_clans c WHERE c.guild_id = $1 AND lower(c.name) = lower($2)",
            )
            .bind(g)
            .bind(&name)
            .fetch_optional(db)
            .await?;
            let Some((id, real, members)) = clan else { return reply_private(ctx, "Bu adda bir klan yok.").await };
            if members >= CLAN_MAX {
                return reply_private(ctx, format!("Klan dolu (en fazla {CLAN_MAX} üye).")).await;
            }
            sqlx::query("INSERT INTO game_clan_members (guild_id, user_id, clan_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING").bind(g).bind(m).bind(id).execute(db).await?;
            ctx.say(format!("🤝 {} **{real}** klanına katıldı!", me.mention())).await?;
            Ok(())
        }
        ClanAction::Leave => {
            let Some((id, real, owner, _)) = mine else { return reply_private(ctx, "Bir klanda değilsin.").await };
            let mut tx = db.begin().await?;
            sqlx::query("DELETE FROM game_clan_members WHERE guild_id = $1 AND user_id = $2").bind(g).bind(m).execute(&mut *tx).await?;
            let text = if owner == m {
                // Kurucu ayrılınca en eski üye kurucu olur; kimse yoksa klan (kasasıyla) dağılır.
                let heir: Option<(i64,)> = sqlx::query_as("SELECT user_id FROM game_clan_members WHERE clan_id = $1 ORDER BY joined_at LIMIT 1").bind(id).fetch_optional(&mut *tx).await?;
                match heir {
                    Some((heir,)) => {
                        sqlx::query("UPDATE game_clans SET owner_id = $1 WHERE id = $2").bind(heir).bind(id).execute(&mut *tx).await?;
                        format!("👋 **{real}** klanından ayrıldın; yeni kurucu <@{heir}>.")
                    }
                    None => {
                        sqlx::query("DELETE FROM game_clans WHERE id = $1").bind(id).execute(&mut *tx).await?;
                        format!("👋 **{real}** klanı dağıldı.")
                    }
                }
            } else {
                format!("👋 **{real}** klanından ayrıldın.")
            };
            tx.commit().await?;
            reply_private(ctx, text).await
        }
        ClanAction::Deposit | ClanAction::Withdraw => {
            let Some((id, real, owner, bank)) = mine else { return reply_private(ctx, "Bir klanda değilsin.").await };
            let deposit = matches!(islem, ClanAction::Deposit);
            if !deposit && owner != m {
                return reply_private(ctx, "Kasadan yalnız kurucu para çekebilir.").await;
            }
            let available = if deposit { economy::account(db, guild, me).await?.wallet } else { bank };
            let amount = match economy::parse_amount(miktar.as_deref().unwrap_or_default(), available) {
                Ok(a) if a > 0 => a,
                Ok(_) => return reply_private(ctx, "Miktar sıfırdan büyük olmalı.").await,
                Err(e) => return reply_private(ctx, format!("❌ {e}")).await,
            };
            let mut tx = db.begin().await?;
            if deposit {
                if economy::spend(&mut *tx, guild, me, amount).await?.is_none() {
                    return reply_private(ctx, "Cüzdanında yeterli para yok.").await;
                }
                sqlx::query("UPDATE game_clans SET bank = bank + $1 WHERE id = $2").bind(amount).bind(id).execute(&mut *tx).await?;
            } else {
                let done = sqlx::query("UPDATE game_clans SET bank = bank - $1 WHERE id = $2 AND bank >= $1").bind(amount).bind(id).execute(&mut *tx).await?;
                if done.rows_affected() == 0 {
                    return reply_private(ctx, "Kasada o kadar para yok.").await;
                }
                economy::add(&mut *tx, guild, me, amount).await?;
            }
            tx.commit().await?;
            let verb = if deposit { "kasaya yatırdı" } else { "kasadan çekti" };
            ctx.say(format!("🏦 {} **{real}** için {} {verb}.", me.mention(), cash(guild, amount))).await?;
            Ok(())
        }
        ClanAction::Info => {
            let clan: Option<(i64, String, i64, i64)> = match &name {
                Some(n) => sqlx::query_as("SELECT id, name, owner_id, bank FROM game_clans WHERE guild_id = $1 AND lower(name) = lower($2)").bind(g).bind(n).fetch_optional(db).await?,
                None => mine,
            };
            let Some((id, real, owner, bank)) = clan else { return reply_private(ctx, "Klan bulunamadı. Ad yaz ya da bir klana katıl.").await };
            let members: Vec<(i64,)> = sqlx::query_as("SELECT user_id FROM game_clan_members WHERE clan_id = $1 ORDER BY joined_at").bind(id).fetch_all(db).await?;
            let list = members.iter().map(|(u,)| if *u == owner { format!("👑 <@{u}>") } else { format!("<@{u}>") }).collect::<Vec<_>>().join(", ");
            ctx.send(
                CreateReply::default()
                    .embed(game_embed(&format!("🏰 {real}"), format!("Kasa: **{}**\nÜyeler ({}/{CLAN_MAX}): {list}", cash(guild, bank), members.len())))
                    .allowed_mentions(serenity::CreateAllowedMentions::new()),
            )
            .await?;
            Ok(())
        }
        ClanAction::Top => {
            let top: Vec<(String, i64, i64)> = sqlx::query_as(
                "SELECT c.name, c.bank, (SELECT COUNT(*) FROM game_clan_members m WHERE m.clan_id = c.id) FROM game_clans c WHERE c.guild_id = $1 ORDER BY c.bank DESC LIMIT 10",
            )
            .bind(g)
            .fetch_all(db)
            .await?;
            let text = if top.is_empty() {
                "Henüz klan yok. `/oyun klan işlem:Kur ad:…`".to_owned()
            } else {
                top.iter().enumerate().map(|(i, (n, b, c))| format!("`#{}` **{n}** — {} · {c} üye", i + 1, cash(guild, *b))).collect::<Vec<_>>().join("\n")
            };
            ctx.send(CreateReply::default().embed(game_embed("🏰 En zengin klanlar", text))).await?;
            Ok(())
        }
    }
}
