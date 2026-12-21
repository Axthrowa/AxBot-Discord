//! Ekonomi komutları: bakiye, günlük, çalış, banka, gönder, soygun, şans oyunları, mağaza.

use std::time::Duration;

use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ComponentInteractionCollector, CreateActionRow, CreateButton,
    CreateEmbed, CreateEmbedFooter, CreateInteractionResponse, CreateInteractionResponseMessage,
    GuildId, Mentionable,
};
use poise::CreateReply;

use super::moderation::{guild_id, reply_private};
use crate::data::Context;
use crate::economy::games::{self, Card, Outcome};
use crate::economy::items::{self, Applied, Craft};
use crate::economy::perks::{self, Grind, GrindResult};
use crate::economy::progress::{self, Business, Prestige, Quest, Ticket};
use crate::economy::{self, cash, Buy, Claim, Rob, Work, MIN_BET};
use crate::error::Error;

const COLOUR: serenity::Colour = serenity::Colour::from_rgb(241, 196, 15);
const BLACKJACK_TIMEOUT: Duration = Duration::from_secs(60);

fn embed(title: impl Into<String>, description: impl Into<String>) -> CreateEmbed {
    CreateEmbed::new().title(title).description(description).colour(COLOUR)
}

async fn send(ctx: Context<'_>, embed: CreateEmbed) -> Result<(), Error> {
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Bahsi okur, sınırları kontrol eder ve cüzdandan düşer. Olmadıysa kullanıcıya söyler.
async fn take_bet(ctx: Context<'_>, guild: GuildId, input: &str) -> Result<Option<i64>, Error> {
    let db = &ctx.data().db;
    let settings = economy::load_settings(&ctx.data().settings, db, guild).await?;
    if !settings.game_channels.is_empty() && !settings.game_channels.contains(&ctx.channel_id().get()) {
        let list = settings.game_channels.iter().map(|c| format!("<#{c}>")).collect::<Vec<_>>().join(", ");
        reply_private(ctx, format!("🎰 Bu sunucuda oyunlar yalnız şu kanallarda oynanır: {list}")).await?;
        return Ok(None);
    }
    let max_bet = settings.bet_limit();
    let wallet = economy::account(db, guild, ctx.author().id).await?.wallet;
    let available = wallet.min(i64::try_from(max_bet)?);
    let bet = match economy::parse_amount(input, available) {
        Ok(bet) => bet,
        Err(message) => {
            reply_private(ctx, format!("❌ {message}")).await?;
            return Ok(None);
        }
    };
    if bet < i64::try_from(MIN_BET)? || bet > i64::try_from(max_bet)? {
        reply_private(ctx, format!("❌ Bahis {} ile {} arasında olmalı.", cash(guild, MIN_BET as i64), cash(guild, i64::try_from(max_bet)?))).await?;
        return Ok(None);
    }
    if economy::spend(db, guild, ctx.author().id, bet).await?.is_none() {
        reply_private(ctx, format!("❌ Cüzdanında yeterli para yok (cüzdan: {}).", cash(guild, wallet))).await?;
        return Ok(None);
    }
    if let Some(done) = quest(ctx, guild, Quest::Gamble).await {
        reply_private(ctx, done.trim_start().to_owned()).await?;
    }
    Ok(Some(bet))
}

/// Görev ilerlemesi; tamamlandıysa mesaja eklenecek satır.
async fn quest(ctx: Context<'_>, guild: GuildId, quest: Quest) -> Option<String> {
    let data = ctx.data();
    progress::quest_step(&data.db, &data.redis, guild, ctx.author().id, quest).await
}

/// Kayıp artışı varsa kaybın bir kısmını geri verir: (yeni cüzdan, açıklama).
async fn refund_loss(ctx: Context<'_>, guild: GuildId, lost: i64) -> Result<Option<(i64, String)>, Error> {
    let data = ctx.data();
    let settings = economy::load_settings(&data.settings, &data.db, guild).await?;
    let back = perks::loss_refund(&settings, lost);
    if back == 0 {
        return Ok(None);
    }
    let wallet = economy::add(&data.db, guild, ctx.author().id, back).await?;
    Ok(Some((wallet, format!("\n🍀 Şans saati: **{}** geri verildi.", cash(guild, back)))))
}

/// Kazanç artışı varsa farkı ekler: (toplam kazanç, yeni cüzdan, açıklama).
async fn apply_boost(ctx: Context<'_>, guild: GuildId, amount: i64, wallet: i64) -> Result<(i64, i64, String), Error> {
    let data = ctx.data();
    let settings = economy::load_settings(&data.settings, &data.db, guild).await?;
    let (extra, percent) = perks::boost_extra(&settings, amount);
    let prestige = economy::account(&data.db, guild, ctx.author().id).await?.prestige;
    let prestige_extra = amount.max(0) * i64::from(prestige) * progress::PRESTIGE_BONUS_PERCENT / 100;
    if extra + prestige_extra == 0 {
        return Ok((amount, wallet, String::new()));
    }
    let wallet = economy::add(&data.db, guild, ctx.author().id, extra + prestige_extra).await?;
    let mut note = String::new();
    if extra > 0 {
        note.push_str(&format!(" ⚡ (%{percent} kazanç artışı)"));
    }
    if prestige_extra > 0 {
        note.push_str(&format!(" ⭐ (prestij +%{})", i64::from(prestige) * progress::PRESTIGE_BONUS_PERCENT));
    }
    Ok((amount + extra + prestige_extra, wallet, note))
}

// ===================== Temel =====================

/// Cüzdan ve banka bakiyesi.
#[poise::command(slash_command, guild_only, category = "Ekonomi")]
pub async fn bakiye(
    ctx: Context<'_>,
    #[rename = "kullanıcı"]
    #[description = "Bakılacak üye (boşsa sen)"]
    user: Option<serenity::User>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let user = user.unwrap_or_else(|| ctx.author().clone());
    let acc = economy::account(&ctx.data().db, guild, user.id).await?;
    let e = CreateEmbed::new()
        .author(serenity::CreateEmbedAuthor::new(user.tag()).icon_url(user.face()))
        .colour(COLOUR)
        .field("👛 Cüzdan", cash(guild, acc.wallet), true)
        .field("🏦 Banka", cash(guild, acc.bank), true)
        .field("💰 Toplam", cash(guild, acc.wallet + acc.bank), true)
        .field(
            "📈 İlerleme",
            format!(
                "⭐ Prestij: **{}** · 💼 Meslek: **{}** ({} vardiya) · 🏭 İşletme: **{}**",
                acc.prestige,
                progress::career(acc.job.as_deref()).map_or("yok", |c| c.name),
                acc.shifts,
                if acc.business_level > 0 { format!("{}. seviye", acc.business_level) } else { "yok".to_owned() }
            ),
            false,
        )
        .footer(CreateEmbedFooter::new("Bankadaki para soyulamaz. /ekonomi günlük ve /ekonomi çalış ile para kazan."));
    send(ctx, e).await
}

/// Günlük ödülünü al (her gün alırsan seri bonusu artar).
#[poise::command(slash_command, guild_only, rename = "günlük", category = "Ekonomi")]
pub async fn gunluk(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    match economy::claim_daily(&ctx.data().db, guild, ctx.author().id).await? {
        Claim::Ok { amount, wallet, streak } => {
            let (amount, wallet, boost_text) = apply_boost(ctx, guild, amount, wallet).await?;
            let streak_text = if streak > 1 { format!("\n🔥 **{streak} günlük seri!** Yarın da gelirsen bonus artar.") } else { String::new() };
            let done = quest(ctx, guild, Quest::Daily).await.unwrap_or_default();
            send(ctx, embed("🎁 Günlük ödül", format!("**{}** kazandın!{boost_text}{streak_text}\nCüzdan: {}{done}", cash(guild, amount), cash(guild, wallet)))).await
        }
        Claim::Wait(wait) => reply_private(ctx, format!("⏳ Günlük ödülünü zaten aldın. **{}** sonra tekrar gel.", economy::format_wait(wait))).await,
    }
}

/// Çalışıp para kazan: mesai (saatte bir), balık tutma ya da madencilik (20 dakikada bir).
#[poise::command(slash_command, guild_only, rename = "çalış", category = "Ekonomi")]
pub async fn calis(
    ctx: Context<'_>,
    #[rename = "tür"]
    #[description = "Ne yapacaksın? (boşsa mesai)"]
    job: Option<economy::gather::Job>,
) -> Result<(), Error> {
    use economy::gather::{self, Job, Outcome};
    let guild = guild_id(ctx)?;
    match job {
        Some(Job::Crime) => return grind_command(ctx, Grind::Crime).await,
        Some(Job::Beg) => return grind_command(ctx, Grind::Beg).await,
        _ => {}
    }
    if let Some(job @ (Job::Fishing | Job::Mining)) = job {
        let data = ctx.data();
        let (title, verb) = if job == Job::Fishing { ("🎣 Balık tutma", "Oltana") } else { ("⛏️ Madencilik", "Kazmana") };
        return match gather::gather(&data.db, &data.redis, guild, ctx.author().id, job).await? {
            Outcome::Found { find, amount, wallet } => {
                let done = quest(ctx, guild, Quest::Work).await.unwrap_or_default();
                send(ctx, embed(title, format!("{verb} {} **{}** takıldı ve **{}** kazandın.\nCüzdan: {}{done}", find.emoji, find.name, cash(guild, amount), cash(guild, wallet)))).await
            }
            Outcome::Wait(seconds) => reply_private(ctx, format!("😮‍💨 Biraz dinlen; **{}** sonra tekrar deneyebilirsin.", economy::format_wait(std::time::Duration::from_secs(seconds)))).await,
        };
    }
    match economy::work(&ctx.data().db, guild, ctx.author().id).await? {
        Work::Ok { job, amount, wallet } => {
            let (amount, wallet, boost_text) = apply_boost(ctx, guild, amount, wallet).await?;
            let done = quest(ctx, guild, Quest::Work).await.unwrap_or_default();
            send(ctx, embed("💼 Mesai bitti", format!("{job} ve **{}** kazandın.{boost_text}\nCüzdan: {}{done}", cash(guild, amount), cash(guild, wallet)))).await
        }
        Work::Wait(wait) => reply_private(ctx, format!("😮‍💨 Biraz dinlen; **{}** sonra tekrar çalışabilirsin.", economy::format_wait(wait))).await,
    }
}

/// Bankaya para yatır (bankadaki para soyulamaz).
#[poise::command(slash_command, guild_only, rename = "yatır", category = "Ekonomi")]
pub async fn yatir(
    ctx: Context<'_>,
    #[rename = "miktar"]
    #[description = "Miktar (örn. 500, 1.5k, hepsi, yarısı)"]
    amount: String,
) -> Result<(), Error> {
    bank_move(ctx, &amount, true).await
}

/// Bankadan para çek.
#[poise::command(slash_command, guild_only, rename = "çek", category = "Ekonomi")]
pub async fn cek(
    ctx: Context<'_>,
    #[rename = "miktar"]
    #[description = "Miktar (örn. 500, 1.5k, hepsi, yarısı)"]
    amount: String,
) -> Result<(), Error> {
    bank_move(ctx, &amount, false).await
}

async fn bank_move(ctx: Context<'_>, input: &str, to_bank: bool) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let acc = economy::account(db, guild, ctx.author().id).await?;
    let available = if to_bank { acc.wallet } else { acc.bank };
    let amount = match economy::parse_amount(input, available) {
        Ok(a) => a,
        Err(m) => return reply_private(ctx, format!("❌ {m}")).await,
    };
    match economy::move_bank(db, guild, ctx.author().id, amount, to_bank).await? {
        Some((wallet, bank)) => {
            let verb = if to_bank { "bankaya yatırıldı" } else { "bankadan çekildi" };
            send(ctx, embed("🏦 Banka", format!("**{}** {verb}.\n👛 Cüzdan: {}\n🏦 Banka: {}", cash(guild, amount), cash(guild, wallet), cash(guild, bank)))).await
        }
        None => {
            let place = if to_bank { "Cüzdanında" } else { "Bankanda" };
            reply_private(ctx, format!("❌ {place} yeterli para yok ({}).", cash(guild, available))).await
        }
    }
}

/// Bir üyeye para gönder.
#[poise::command(slash_command, guild_only, rename = "gönder", category = "Ekonomi")]
pub async fn gonder(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Parayı alacak üye"]
    user: serenity::User,
    #[rename = "miktar"]
    #[description = "Miktar (örn. 500, 1.5k, hepsi)"]
    amount: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if user.bot || user.id == ctx.author().id {
        return reply_private(ctx, "❌ Kendine veya botlara para gönderemezsin.").await;
    }
    let db = &ctx.data().db;
    let wallet = economy::account(db, guild, ctx.author().id).await?.wallet;
    let amount = match economy::parse_amount(&amount, wallet) {
        Ok(a) => a,
        Err(m) => return reply_private(ctx, format!("❌ {m}")).await,
    };
    if !economy::transfer(db, guild, ctx.author().id, user.id, amount).await? {
        return reply_private(ctx, format!("❌ Cüzdanında yeterli para yok ({}).", cash(guild, wallet))).await;
    }
    let done = quest(ctx, guild, Quest::Give).await.unwrap_or_default();
    send(ctx, embed("💸 Para gönderildi", format!("{} → {}: **{}**{done}", ctx.author().id.mention(), user.id.mention(), cash(guild, amount)))).await
}

/// Bir üyeyi soy (riskli!) ya da üye seçmeden sunucu çapında banka soygunu başlat.
#[poise::command(slash_command, guild_only, rename = "soy", category = "Ekonomi")]
pub async fn soy(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Soyulacak üye (boş bırakırsan herkesin katılabildiği banka soygunu başlar)"]
    user: Option<serenity::User>,
) -> Result<(), Error> {
    let Some(user) = user else {
        return super::heist::run(ctx).await;
    };
    let guild = guild_id(ctx)?;
    if user.bot || user.id == ctx.author().id {
        return reply_private(ctx, "❌ Kendini veya botları soyamazsın.").await;
    }
    if items::break_padlock(&ctx.data().redis, guild, user.id).await? {
        let done = quest(ctx, guild, Quest::Rob).await.unwrap_or_default();
        return send(ctx, embed("🔒 Soygun", format!("{} adlı üyenin cüzdanında **asma kilit** vardı! Kilit kırıldı ama soygun başarısız.{done}", user.id.mention()))).await;
    }
    let text = match economy::rob(&ctx.data().db, guild, ctx.author().id, user.id).await? {
        Rob::Success(stolen) => format!("🦹 Başardın! {} adlı üyenin cüzdanından **{}** aşırdın.", user.id.mention(), cash(guild, stolen)),
        Rob::Caught(fine) => format!("🚓 Yakalandın! {} adlı üyeye **{}** ceza ödedin.", user.id.mention(), cash(guild, fine)),
        Rob::Wait(wait) => return reply_private(ctx, format!("⏳ Polis peşinde; **{}** sonra tekrar dene.", economy::format_wait(wait))).await,
        Rob::TargetTooPoor => return reply_private(ctx, format!("🙄 {} adlı üyenin cüzdanında soymaya değecek para yok (en az {}).", user.id.mention(), cash(guild, economy::ROB_MIN_TARGET))).await,
        Rob::RobberTooPoor => return reply_private(ctx, format!("❌ Soygun için cüzdanında en az {} olmalı (yakalanırsan ceza ödersin).", cash(guild, economy::ROB_MIN_TARGET / 2))).await,
    };
    let done = quest(ctx, guild, Quest::Rob).await.unwrap_or_default();
    send(ctx, embed("🦹 Soygun", format!("{text}{done}"))).await
}

/// En zengin 10 üye.
#[poise::command(slash_command, guild_only, category = "Ekonomi")]
pub async fn zenginler(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let top = economy::leaderboard(&ctx.data().db, guild, 10).await?;
    let description = if top.is_empty() {
        "Henüz kimsenin parası yok. `/ekonomi günlük` ile başla! 🪙".to_owned()
    } else {
        top.iter()
            .enumerate()
            .map(|(i, (user, total))| {
                let medal = ["🥇", "🥈", "🥉"].get(i).map_or_else(|| format!("`#{}`", i + 1), |m| (*m).to_owned());
                format!("{medal} {} — **{}**", user.mention(), cash(guild, *total))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    send(ctx, embed("💰 En zenginler", description)).await
}

// ===================== Şans oyunları =====================

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum CoinSide {
    #[name = "Yazı"]
    Tails,
    #[name = "Tura"]
    Heads,
}

/// Yazı-tura: bilirsen bahsini ikiye katlarsın.
#[poise::command(slash_command, guild_only, rename = "yazı-tura", category = "Ekonomi")]
pub async fn yazi_tura(
    ctx: Context<'_>,
    #[rename = "seçim"]
    #[description = "Yazı mı tura mı?"]
    side: CoinSide,
    #[rename = "bahis"]
    #[description = "Bahis (örn. 100, 1k, hepsi)"]
    bet: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let Some(bet) = take_bet(ctx, guild, &bet).await? else {
        return Ok(());
    };
    let heads = crate::rand_util::below(2) == 0;
    let result = if heads { "Tura" } else { "Yazı" };
    let won = matches!((side, heads), (CoinSide::Heads, true) | (CoinSide::Tails, false));
    let db = &ctx.data().db;
    record_gamble(ctx, guild, "yazı-tura", if won { bet } else { -bet }).await;
    let text = if won {
        let wallet = economy::add(db, guild, ctx.author().id, bet * 2).await?;
        format!("🪙 Para havada döndü… **{result}!**\n🎉 Kazandın: **+{}**\nCüzdan: {}", cash(guild, bet), cash(guild, wallet))
    } else {
        let wallet = economy::account(db, guild, ctx.author().id).await?.wallet;
        let (wallet, lucky) = refund_loss(ctx, guild, bet).await?.unwrap_or((wallet, String::new()));
        format!("🪙 Para havada döndü… **{result}!**\n😢 Kaybettin: **-{}**{lucky}\nCüzdan: {}", cash(guild, bet), cash(guild, wallet))
    };
    send(ctx, embed("🪙 Yazı-Tura", text)).await
}

/// Slot makinesi: üç aynı sembol büyük ödül, iki aynı bahsin 1,5 katı.
#[poise::command(slash_command, guild_only, category = "Ekonomi")]
pub async fn slot(
    ctx: Context<'_>,
    #[rename = "bahis"]
    #[description = "Bahis (örn. 100, 1k, hepsi)"]
    bet: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let Some(bet) = take_bet(ctx, guild, &bet).await? else {
        return Ok(());
    };
    let reels = games::spin();
    let payout = i64::try_from(games::slot_payout(reels, u64::try_from(bet)?))?;
    let db = &ctx.data().db;
    let (wallet, lucky) = if payout > 0 {
        (economy::add(db, guild, ctx.author().id, payout).await?, String::new())
    } else {
        let wallet = economy::account(db, guild, ctx.author().id).await?.wallet;
        refund_loss(ctx, guild, bet).await?.unwrap_or((wallet, String::new()))
    };
    record_gamble(ctx, guild, "slot", payout - bet).await;
    let line = reels.map(games::slot_symbol).join(" | ");
    let result = match payout {
        0 => format!("😢 Kaybettin: **-{}**{lucky}", cash(guild, bet)),
        p if p >= bet * 10 => format!("🎰 **BÜYÜK İKRAMİYE!** **+{}**", cash(guild, p - bet)),
        p => format!("🎉 Kazandın: **+{}**", cash(guild, p - bet)),
    };
    let paytable = games::SLOT_SYMBOLS.iter().map(|(s, m)| format!("{s}×{m}")).collect::<Vec<_>>().join(" ");
    let e = embed("🎰 Slot", format!("**[ {line} ]**\n\n{result}\nCüzdan: {}", cash(guild, wallet)))
        .footer(CreateEmbedFooter::new(format!("Üçlü: {paytable} · İkili: ×1,5")));
    send(ctx, e).await
}

/// Blackjack: 21'e krupiyeden daha çok yaklaş ama geçme.
#[poise::command(slash_command, guild_only, category = "Ekonomi")]
pub async fn blackjack(
    ctx: Context<'_>,
    #[rename = "bahis"]
    #[description = "Bahis (örn. 100, 1k, hepsi)"]
    bet: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let Some(bet) = take_bet(ctx, guild, &bet).await? else {
        return Ok(());
    };
    let mut deck = games::shuffled_deck();
    let draw = |deck: &mut Vec<Card>| deck.pop().unwrap_or(Card { rank: 10, suit: 0 });
    let mut player = vec![draw(&mut deck), draw(&mut deck)];
    let mut dealer = vec![draw(&mut deck), draw(&mut deck)];

    // Doğal blackjack varsa hemen biter.
    if games::is_blackjack(&player) || games::is_blackjack(&dealer) {
        let outcome = games::settle(&player, &dealer);
        let wallet = pay(ctx, guild, outcome, bet).await?;
        ctx.send(CreateReply::default().embed(bj_embed(guild, &player, &dealer, false, Some((outcome, bet, wallet)))))
            .await?;
        return Ok(());
    }

    let id = ctx.id();
    let hit_id = format!("bj:hit:{id}");
    let stand_id = format!("bj:stand:{id}");
    let buttons = |disabled: bool| {
        vec![CreateActionRow::Buttons(vec![
            CreateButton::new(&hit_id).label("Kart çek").emoji('🃏').style(ButtonStyle::Primary).disabled(disabled),
            CreateButton::new(&stand_id).label("Dur").emoji('✋').style(ButtonStyle::Secondary).disabled(disabled),
        ])]
    };
    // Oyun ekranı gönderilemezse bahis geri verilir (oyun hiç başlamadı).
    let sent = async {
        let reply = ctx.send(CreateReply::default().embed(bj_embed(guild, &player, &dealer, true, None)).components(buttons(false))).await?;
        let id = reply.message().await?.id;
        Ok::<_, serenity::Error>((reply, id))
    }
    .await;
    let (reply, message_id) = match sent {
        Ok(sent) => sent,
        Err(e) => {
            economy::add(&ctx.data().db, guild, ctx.author().id, bet).await?;
            return Err(e.into());
        }
    };

    let author = ctx.author().id;
    let hold = ctx.data().scheduler.hold_bet(guild, author, bet).await;
    let mut last_press = None;
    loop {
        let press = ComponentInteractionCollector::new(ctx.serenity_context())
            .message_id(message_id)
            .author_id(author)
            .timeout(BLACKJACK_TIMEOUT)
            .await;
        let Some(press) = press else {
            break; // Süre doldu → durmuş sayılır.
        };
        if press.data.custom_id == hit_id {
            player.push(draw(&mut deck));
            if games::hand_value(&player) >= 21 {
                last_press = Some(press);
                break;
            }
            // Ekran güncellenemezse oyun sürer; bahis sonda yine ödenir.
            let _ = press
                .create_response(
                    ctx,
                    CreateInteractionResponse::UpdateMessage(
                        CreateInteractionResponseMessage::new()
                            .embed(bj_embed(guild, &player, &dealer, true, None))
                            .components(buttons(false)),
                    ),
                )
                .await;
        } else {
            last_press = Some(press);
            break;
        }
    }

    if games::hand_value(&player) <= 21 {
        games::dealer_play(&mut dealer, &mut deck);
    }
    let outcome = games::settle(&player, &dealer);
    ctx.data().scheduler.release_bets(hold.as_slice()).await?;
    let wallet = pay(ctx, guild, outcome, bet).await?;
    let finished = CreateInteractionResponseMessage::new()
        .embed(bj_embed(guild, &player, &dealer, false, Some((outcome, bet, wallet))))
        .components(buttons(true));
    match last_press {
        Some(press) => press.create_response(ctx, CreateInteractionResponse::UpdateMessage(finished)).await?,
        None => {
            reply
                .edit(
                    ctx,
                    CreateReply::default()
                        .embed(bj_embed(guild, &player, &dealer, false, Some((outcome, bet, wallet))))
                        .components(buttons(true)),
                )
                .await?;
        }
    }
    Ok(())
}

/// Oyun sonucunu öder; güncel cüzdanı döner.
async fn pay(ctx: Context<'_>, guild: GuildId, outcome: Outcome, bet: i64) -> Result<i64, Error> {
    let db = &ctx.data().db;
    let payout = i64::try_from(outcome.payout(u64::try_from(bet)?))?;
    record_gamble(ctx, guild, "blackjack", payout - bet).await;
    if payout > 0 {
        Ok(economy::add(db, guild, ctx.author().id, payout).await?)
    } else {
        // Kayıp artışı varsa iade cüzdana eklenir (blackjack sonucunda ayrıca yazılmaz).
        let wallet = economy::account(db, guild, ctx.author().id).await?.wallet;
        Ok(refund_loss(ctx, guild, bet).await?.map_or(wallet, |(w, _)| w))
    }
}

/// Kumar istatistiği (oyun başına oynanan, kazanılan, net). Yazılamazsa oyun etkilenmez.
async fn record_gamble(ctx: Context<'_>, guild: GuildId, game: &str, net: i64) {
    let (Ok(g), Ok(u)) = (crate::db::snowflake(guild.get()), crate::db::snowflake(ctx.author().id.get())) else { return };
    let result = sqlx::query(
        "INSERT INTO economy_gamble_stats (guild_id, user_id, game, played, wins, net) VALUES ($1, $2, $3, 1, $4, $5)          ON CONFLICT (guild_id, user_id, game) DO UPDATE SET played = economy_gamble_stats.played + 1,          wins = economy_gamble_stats.wins + EXCLUDED.wins, net = economy_gamble_stats.net + EXCLUDED.net",
    )
    .bind(g)
    .bind(u)
    .bind(game)
    .bind(i32::from(net > 0))
    .bind(net)
    .execute(&ctx.data().db)
    .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, "kumar istatistiği yazılamadı");
    }
}

/// Kumar istatistiğin: yazı-tura, slot ve blackjack'te kaç oyun, kaç galibiyet, net kâr/zarar.
#[poise::command(slash_command, guild_only, rename = "kumar-istatistik", category = "Ekonomi")]
pub async fn kumar_istatistik(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kimin istatistiği? (boşsa senin)"]
    uye: Option<serenity::User>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let who = uye.as_ref().map_or(ctx.author().id, |u| u.id);
    let rows: Vec<(String, i32, i32, i64)> =
        sqlx::query_as("SELECT game, played, wins, net FROM economy_gamble_stats WHERE guild_id = $1 AND user_id = $2 ORDER BY played DESC")
            .bind(crate::db::snowflake(guild.get())?)
            .bind(crate::db::snowflake(who.get())?)
            .fetch_all(&ctx.data().db)
            .await?;
    let text = if rows.is_empty() {
        format!("{} henüz şans oyunu oynamamış.", who.mention())
    } else {
        let (played, wins, net) = rows.iter().fold((0, 0, 0), |(p, w, n), r| (p + r.1, w + r.2, n + r.3));
        let lines = rows
            .iter()
            .map(|(g, p, w, n)| format!("**{g}** — {p} oyun · {w} galibiyet (%{}) · net {}{}", w * 100 / (*p).max(1), if *n >= 0 { "+" } else { "" }, cash(guild, *n)))
            .collect::<Vec<_>>()
            .join("
");
        format!("{}

{lines}

Toplam: {played} oyun · %{} galibiyet · net **{}{}**", who.mention(), wins * 100 / played.max(1), if net >= 0 { "+" } else { "" }, cash(guild, net))
    };
    send(ctx, embed("🎲 Kumar istatistiği", text)).await
}

fn hand_text(hand: &[Card]) -> String {
    hand.iter().map(|c| c.label()).collect::<Vec<_>>().join(" ")
}

fn bj_embed(guild: GuildId, player: &[Card], dealer: &[Card], hide_dealer: bool, result: Option<(Outcome, i64, i64)>) -> CreateEmbed {
    let dealer_text = if hide_dealer {
        let first = dealer.first().map(|c| c.label()).unwrap_or_default();
        format!("{first} `??`")
    } else {
        format!("{} — **{}**", hand_text(dealer), games::hand_value(dealer))
    };
    let mut e = CreateEmbed::new()
        .title("🃏 Blackjack")
        .colour(COLOUR)
        .field("Senin elin", format!("{} — **{}**", hand_text(player), games::hand_value(player)), false)
        .field("Krupiye", dealer_text, false);
    match result {
        None => e = e.footer(CreateEmbedFooter::new("Kart çek veya dur. 60 saniye içinde seçmezsen durmuş sayılırsın.")),
        Some((outcome, bet, wallet)) => {
            let line = match outcome {
                Outcome::Blackjack => format!("🎉 **Blackjack!** +{}", cash(guild, outcome_gain(outcome, bet))),
                Outcome::Win => format!("🎉 **Kazandın!** +{}", cash(guild, outcome_gain(outcome, bet))),
                Outcome::Push => "🤝 **Berabere**, bahsin iade edildi.".to_owned(),
                Outcome::Lose if games::hand_value(player) > 21 => format!("💥 **21'i geçtin!** -{}", cash(guild, bet)),
                Outcome::Lose => format!("😢 **Kaybettin.** -{}", cash(guild, bet)),
            };
            e = e.field("Sonuç", format!("{line}\nCüzdan: {}", cash(guild, wallet)), false);
            e = e.colour(match outcome {
                Outcome::Blackjack | Outcome::Win => serenity::Colour::from_rgb(87, 242, 135),
                Outcome::Push => serenity::Colour::LIGHT_GREY,
                Outcome::Lose => serenity::Colour::from_rgb(237, 66, 69),
            });
        }
    }
    e
}

fn outcome_gain(outcome: Outcome, bet: i64) -> i64 {
    let payout = u64::try_from(bet).map(|b| outcome.payout(b)).unwrap_or(0);
    i64::try_from(payout).unwrap_or(0) - bet
}

// ===================== Mağaza =====================

/// Sunucu mağazası.
#[poise::command(slash_command, guild_only, rename = "mağaza", category = "Ekonomi")]
pub async fn magaza(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let items = economy::shop(&ctx.data().db, guild).await?;
    let description = if items.is_empty() {
        "Mağaza boş. Yöneticiler `/mağaza-yönet ekle` ile ürün (veya satılık rol) ekleyebilir.".to_owned()
    } else {
        items
            .iter()
            .map(|item| {
                let role = item.role().map_or_else(String::new, |r| format!(" → {}", r.mention()));
                let desc = item.description.as_deref().map_or_else(String::new, |d| format!("\n  _{d}_"));
                let mut tags = Vec::new();
                if item.usable {
                    tags.push("kullanılabilir".to_owned());
                }
                match item.stock {
                    Some(0) => tags.push("tükendi".to_owned()),
                    Some(n) => tags.push(format!("stok {n}")),
                    None => {}
                }
                if let Some(max) = item.max_per_user {
                    tags.push(format!("kişi başı {max}"));
                }
                let tags = if tags.is_empty() { String::new() } else { format!(" · _{}_", tags.join(", ")) };
                format!("**{}** — {}{role}{tags}{desc}", item.name, cash(guild, item.price))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let e = embed("🛒 Mağaza", description).footer(CreateEmbedFooter::new("Satın almak için: /ekonomi satın-al ürün"));
    send(ctx, e).await
}

async fn autocomplete_item(ctx: Context<'_>, partial: &str) -> Vec<String> {
    let Some(guild) = ctx.guild_id() else {
        return Vec::new();
    };
    let partial = partial.to_lowercase();
    economy::shop(&ctx.data().db, guild)
        .await
        .map(|items| {
            items
                .into_iter()
                .map(|i| i.name)
                .filter(|n| n.to_lowercase().contains(&partial))
                .take(25)
                .collect()
        })
        .unwrap_or_default()
}

/// Mağazadan ürün satın al.
#[poise::command(slash_command, guild_only, rename = "satın-al", category = "Ekonomi")]
pub async fn satin_al(
    ctx: Context<'_>,
    #[rename = "ürün"]
    #[description = "Ürün adı"]
    #[autocomplete = "autocomplete_item"]
    name: String,
    #[rename = "adet"]
    #[description = "Kaç tane (kullanılabilir ürünlerde; varsayılan 1)"]
    #[min = 1]
    #[max = 100]
    quantity: Option<i32>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let Some(item) = economy::find_item(db, guild, &name).await? else {
        return reply_private(ctx, format!("❌ Mağazada **{name}** adında ürün yok.")).await;
    };
    let user = ctx.author().id;
    // Rol ürünü (kullanılamaz) bir kez alınır.
    let role_on_buy = item.role().filter(|_| !item.usable);
    let quantity = if role_on_buy.is_some() || item.auto_use { 1 } else { quantity.unwrap_or(1) };
    if let Some(role) = role_on_buy {
        let has = ctx.author_member().await.is_some_and(|m| m.roles.contains(&role));
        if has {
            return reply_private(ctx, format!("Zaten {} rolün var.", role.mention())).await;
        }
    }
    let total = item.price.saturating_mul(i64::from(quantity));
    let wallet = match economy::buy(db, guild, user, &item, quantity).await? {
        Buy::Ok { wallet } => wallet,
        Buy::NoMoney { wallet } => return reply_private(ctx, format!("❌ Yeterli paran yok. Tutar: {}, cüzdan: {}.", cash(guild, total), cash(guild, wallet))).await,
        Buy::NoStock { left: 0 } => return reply_private(ctx, format!("❌ **{}** tükendi.", item.name)).await,
        Buy::NoStock { left } => return reply_private(ctx, format!("❌ Stokta yalnız **{left}** tane **{}** kaldı.", item.name)).await,
        Buy::Limit { max, have } => return reply_private(ctx, format!("❌ Bu üründen en fazla **{max}** tane tutabilirsin (envanterinde {have} var).")).await,
    };
    if let Some(role) = role_on_buy {
        if let Err(e) = ctx.http().add_member_role(guild, user, role, Some("Mağaza satın alımı")).await {
            economy::add(db, guild, user, total).await?;
            if item.stock.is_some() {
                // Stok da geri verilir.
                let _ = sqlx::query("UPDATE shop_items SET stock = stock + $2 WHERE id = $1").bind(item.id).bind(quantity).execute(db).await;
            }
            tracing::warn!(guild = %guild, role = %role, error = %e, "Mağaza rolü verilemedi");
            return reply_private(ctx, "❌ Rol verilemedi, paran iade edildi. (Botun rolü bu rolün üstünde olmalı.)").await;
        }
    }
    crate::achievements::bump(ctx.serenity_context(), ctx.data(), guild, ctx.author(), crate::achievements::Kind::Purchases, 1, Some(ctx.channel_id())).await;
    let done = quest(ctx, guild, Quest::Buy).await.unwrap_or_default();
    let what = role_on_buy.map_or_else(|| format!("**{}** ×{quantity}", item.name), |r| format!("**{}** ({})", item.name, r.mention()));
    let custom = item.buy_message.as_deref().filter(|m| !m.trim().is_empty()).map(|m| format!("\n\n{}", economy::item_message(m, user, &item.name, i64::from(quantity))));
    send(ctx, embed("🛍️ Satın alındı", format!("{what} satın aldın! -{}\nCüzdan: {}{}{done}", cash(guild, total), cash(guild, wallet), custom.unwrap_or_default()))).await?;
    if item.auto_use {
        use_item(ctx, guild, &item).await?;
    }
    Ok(())
}

/// Envanterdeki ürünü kullanır: rolü varsa verilir, kullanma mesajı gönderilir, gerekirse ürün düşer.
async fn use_item(ctx: Context<'_>, guild: GuildId, item: &economy::ShopItem) -> Result<(), Error> {
    let db = &ctx.data().db;
    let user = ctx.author().id;
    if item.consume {
        if economy::take_items(db, guild, user, item.id, 1).await?.is_none() {
            return reply_private(ctx, format!("❌ Envanterinde **{}** yok.", item.name)).await;
        }
    } else if economy::owned(db, guild, user, item.id).await? == 0 {
        return reply_private(ctx, format!("❌ Envanterinde **{}** yok.", item.name)).await;
    }
    if let Some(role) = item.role() {
        if let Err(e) = ctx.http().add_member_role(guild, user, role, Some("Mağaza ürünü kullanıldı")).await {
            if item.consume {
                economy::give_items(db, guild, user, item.id, 1).await?;
            }
            tracing::warn!(guild = %guild, role = %role, error = %e, "Ürün rolü verilemedi");
            return reply_private(ctx, "❌ Rol verilemedi, ürün envanterine geri kondu. (Botun rolü bu rolün üstünde olmalı.)").await;
        }
    }
    let mut text = item
        .use_message
        .as_deref()
        .filter(|m| !m.trim().is_empty())
        .map_or_else(|| format!("{} **{}** kullandı! ✨", user.mention(), item.name), |m| economy::item_message(m, user, &item.name, 1));
    match items::apply(db, &ctx.data().redis, guild, user, item).await? {
        Some(Applied::Potion { percent, hours }) => text.push_str(&format!("\n🧪 {hours} saat boyunca **%{percent}** ek XP.")),
        Some(Applied::Padlock { hours }) => text.push_str(&format!("\n🔒 {hours} saat boyunca cüzdanın soyguna karşı kilitli (ilk denemede kırılır).")),
        Some(Applied::Money(amount)) => text.push_str(&format!("\n💰 İçinden **{}** çıktı!", cash(guild, amount))),
        Some(Applied::Item(name)) => text.push_str(&format!("\n🎁 İçinden **{name}** çıktı! (envanterinde)")),
        None => {}
    }
    text.push_str(&quest(ctx, guild, Quest::Use).await.unwrap_or_default());
    ctx.send(CreateReply::default().content(text).allowed_mentions(serenity::CreateAllowedMentions::new().users([user]))).await?;
    Ok(())
}

/// Envanterindeki bir ürünü kullan.
#[poise::command(slash_command, guild_only, rename = "kullan", category = "Ekonomi")]
pub async fn kullan(
    ctx: Context<'_>,
    #[rename = "ürün"]
    #[description = "Ürün adı"]
    #[autocomplete = "autocomplete_item"]
    name: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let Some(item) = economy::find_item(&ctx.data().db, guild, &name).await? else {
        return reply_private(ctx, format!("❌ **{name}** adında ürün yok.")).await;
    };
    if !item.usable {
        return reply_private(ctx, format!("**{}** kullanılabilen bir ürün değil.", item.name)).await;
    }
    use_item(ctx, guild, &item).await
}

/// Envanterindeki bir ürünü başka üyeye hediye et.
#[poise::command(slash_command, guild_only, rename = "hediye-et", category = "Ekonomi")]
pub async fn hediye_et(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kime"]
    user: serenity::User,
    #[rename = "ürün"]
    #[description = "Ürün adı"]
    #[autocomplete = "autocomplete_item"]
    name: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if user.bot || user.id == ctx.author().id {
        return reply_private(ctx, "❌ Kendine ya da bir bota hediye veremezsin.").await;
    }
    let db = &ctx.data().db;
    let Some(item) = economy::find_item(db, guild, &name).await? else {
        return reply_private(ctx, format!("❌ **{name}** adında ürün yok.")).await;
    };
    if let Some(max) = item.max_per_user {
        if economy::owned(db, guild, user.id, item.id).await? >= max {
            return reply_private(ctx, format!("❌ {} bu üründen tutabileceği en fazla adede ({max}) ulaştı.", user.id.mention())).await;
        }
    }
    if !economy::gift(db, guild, ctx.author().id, user.id, item.id).await? {
        return reply_private(ctx, format!("❌ Envanterinde **{}** yok.", item.name)).await;
    }
    send(ctx, embed("🎁 Hediye", format!("{} adlı üyeye **{}** hediye ettin!", user.id.mention(), item.name))).await
}

async fn grind_command(ctx: Context<'_>, kind: Grind) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let settings = economy::load_settings(&data.settings, &data.db, guild).await?;
    match perks::grind(&data.db, &data.redis, guild, ctx.author().id, kind, &settings).await? {
        GrindResult::Done(text, change, wallet) if change >= 0 => {
            let title = if kind == Grind::Crime { "🦹 Suç" } else { "🥺 Dilenme" };
            let (change, wallet, boost_text) = apply_boost(ctx, guild, change, wallet).await?;
            let done = quest(ctx, guild, Quest::Work).await.unwrap_or_default();
            send(ctx, embed(title, format!("{text} ve **{}** kazandın.{boost_text}\nCüzdan: {}{done}", cash(guild, change), cash(guild, wallet)))).await
        }
        GrindResult::Done(text, change, wallet) => {
            let done = quest(ctx, guild, Quest::Work).await.unwrap_or_default();
            send(ctx, embed("🚓 Yakalandın", format!("{text}: **-{}**\nCüzdan: {}{done}", cash(guild, -change), cash(guild, wallet)))).await
        }
        GrindResult::Wait(seconds) => reply_private(ctx, format!("⏳ **{}** sonra tekrar deneyebilirsin.", economy::format_wait(Duration::from_secs(seconds)))).await,
    }
}

/// Satın aldığın ürünler.
#[poise::command(slash_command, guild_only, rename = "envanter", category = "Ekonomi")]
pub async fn envanter(
    ctx: Context<'_>,
    #[rename = "kullanıcı"]
    #[description = "Bakılacak üye (boşsa sen)"]
    user: Option<serenity::User>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let user = user.unwrap_or_else(|| ctx.author().clone());
    let items = economy::inventory(&ctx.data().db, guild, user.id).await?;
    let description = if items.is_empty() {
        "Envanter boş. 🛒 `/ekonomi mağaza`".to_owned()
    } else {
        items.iter().map(|(name, n)| format!("• **{name}** ×{n}")).collect::<Vec<_>>().join("\n")
    };
    send(ctx, embed(format!("🎒 {} envanteri", user.name), description)).await
}

/// Mağazayı yönet (yöneticiler).
#[poise::command(
    slash_command,
    guild_only,
    rename = "mağaza-yönet",
    default_member_permissions = "MANAGE_GUILD",
    subcommands("magaza_ekle", "magaza_sil"),
    subcommand_required,
    category = "Ekonomi"
)]
pub async fn magaza_yonet(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Mağazaya ürün veya satılık rol ekler (aynı adla eklersen günceller).
#[poise::command(slash_command, guild_only, rename = "ekle")]
#[allow(clippy::too_many_arguments)]
async fn magaza_ekle(
    ctx: Context<'_>,
    #[rename = "ad"]
    #[description = "Ürün adı"]
    #[max_length = 50]
    name: String,
    #[rename = "fiyat"]
    #[description = "Fiyat"]
    #[min = 1]
    price: u32,
    #[description = "Satın alana verilecek rol (opsiyonel)"] rol: Option<serenity::Role>,
    #[rename = "açıklama"]
    #[description = "Kısa açıklama"]
    #[max_length = 150]
    description: Option<String>,
    #[rename = "kullanılabilir"]
    #[description = "Envantere girsin, /ekonomi kullan ile kullanılsın (rol varsa kullanınca verilir)"]
    usable: Option<bool>,
    #[rename = "stok"]
    #[description = "Satılacak toplam adet (boşsa sınırsız)"]
    #[min = 0]
    #[max = 1000000]
    stock: Option<i32>,
    #[rename = "kişi-başı"]
    #[description = "Bir üyenin en fazla tutabileceği adet"]
    #[min = 1]
    #[max = 1000]
    max_per_user: Option<i32>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if let Some(role) = &rol {
        if let Err(reason) = crate::reaction_roles::check_role(ctx.serenity_context(), guild, role) {
            return reply_private(ctx, format!("❌ {reason}")).await;
        }
    }
    let item = economy::NewItem {
        name: &name,
        price: i64::from(price),
        role: rol.as_ref().map(|r| r.id),
        description: description.as_deref(),
        usable: usable.unwrap_or(false),
        consume: true,
        stock,
        max_per_user,
        ..economy::NewItem::default()
    };
    if let Err(e) = economy::add_item(&ctx.data().db, guild, &item).await {
        return reply_private(ctx, format!("❌ {e}")).await;
    }
    reply_private(ctx, format!("✅ **{}** mağazada: {}", name.trim(), cash(guild, i64::from(price)))).await
}

/// Mağazadan ürün siler.
#[poise::command(slash_command, guild_only, rename = "sil")]
async fn magaza_sil(
    ctx: Context<'_>,
    #[rename = "ürün"]
    #[description = "Ürün adı"]
    #[autocomplete = "autocomplete_item"]
    name: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let text = if economy::remove_item(&ctx.data().db, guild, &name).await? {
        format!("🗑️ **{name}** mağazadan kaldırıldı.")
    } else {
        format!("Mağazada **{name}** adında ürün yok.")
    };
    reply_private(ctx, text).await
}

/// Üyelerin parasını yönet (yöneticiler).
#[poise::command(
    slash_command,
    guild_only,
    rename = "ekonomi-yönet",
    default_member_permissions = "MANAGE_GUILD",
    subcommands("eko_ver", "eko_al", "eko_urun_ver", "eko_urun_al", "eko_sifirla"),
    subcommand_required,
    category = "Ekonomi"
)]
pub async fn ekonomi_yonet(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Bir üyeye para verir.
#[poise::command(slash_command, guild_only, rename = "ver")]
async fn eko_ver(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Üye"]
    user: serenity::User,
    #[rename = "miktar"]
    #[description = "Miktar"]
    #[min = 1]
    amount: u32,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let wallet = economy::add(&ctx.data().db, guild, user.id, i64::from(amount)).await?;
    reply_private(ctx, format!("✅ {} adlı üyeye {} verildi. Cüzdanı: {}", user.id.mention(), cash(guild, i64::from(amount)), cash(guild, wallet))).await
}

/// Bir üyenin cüzdanından para alır.
#[poise::command(slash_command, guild_only, rename = "al")]
async fn eko_al(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Üye"]
    user: serenity::User,
    #[rename = "miktar"]
    #[description = "Miktar"]
    #[min = 1]
    amount: u32,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let wallet = economy::add(&ctx.data().db, guild, user.id, -i64::from(amount)).await?;
    reply_private(ctx, format!("✅ {} adlı üyenin cüzdanından para alındı. Cüzdanı: {}", user.id.mention(), cash(guild, wallet))).await
}

/// Tarifi olan ürünü envanterindeki malzemelerle üret.
#[poise::command(slash_command, guild_only, rename = "üret", category = "Ekonomi")]
pub async fn uret(
    ctx: Context<'_>,
    #[rename = "ürün"]
    #[description = "Üretilecek ürün"]
    #[autocomplete = "autocomplete_item"]
    name: String,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let Some(item) = economy::find_item(db, guild, &name).await? else {
        return reply_private(ctx, format!("❌ **{name}** adında ürün yok.")).await;
    };
    match items::craft(db, guild, ctx.author().id, item.id).await? {
        Craft::Done => send(ctx, embed("🛠️ Üretildi", format!("**{}** üretildi ve envanterine eklendi.", item.name))).await,
        Craft::NoRecipe => reply_private(ctx, format!("**{}** üretilemez; tarifi yok.", item.name)).await,
        Craft::Missing(ingredient, need, have) => reply_private(ctx, format!("❌ **{ingredient}** yetmiyor: {need} gerekli, sende {have} var.")).await,
    }
}

/// Saatlik piyango: bilet al ya da durumuna bak.
#[poise::command(slash_command, guild_only, rename = "piyango", category = "Ekonomi")]
pub async fn piyango(
    ctx: Context<'_>,
    #[rename = "bilet"]
    #[description = "Kaç bilet alınsın (boşsa yalnız durum)"]
    #[min = 1]
    #[max = 1000]
    count: Option<i32>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let settings = economy::load_settings(&data.settings, &data.db, guild).await?;
    let price = settings.lottery_ticket;
    if price <= 0 {
        return reply_private(ctx, "🎟️ Bu sunucuda piyango kapalı. (Yönetici panelden bilet fiyatı girerek açabilir.)").await;
    }
    if let Some(count) = count {
        match progress::buy_tickets(&data.db, guild, ctx.author().id, count, price).await? {
            Ticket::Ok => {}
            Ticket::NoMoney { wallet } => return reply_private(ctx, format!("❌ {} gerekiyor, cüzdanında {} var.", cash(guild, price * i64::from(count)), cash(guild, wallet))).await,
            Ticket::Limit => return reply_private(ctx, format!("❌ Bir çekilişte en fazla {} bilet alınabilir.", progress::MAX_TICKETS)).await,
        }
    }
    let (total, mine) = progress::lottery_state(&data.db, guild, ctx.author().id).await?;
    let chance = if total > 0 { mine * 100 / total } else { 0 };
    let bought = count.map_or_else(String::new, |n| format!("✅ **{n}** bilet aldın.\n\n"));
    send(
        ctx,
        embed(
            "🎟️ Piyango",
            format!(
                "{bought}Bilet fiyatı: **{}**\nİkramiye: **{}** ({total} bilet)\nSenin biletin: **{mine}** (şansın ≈ %{chance})\n\nÇekiliş saatte bir yapılır; bütün para kazanana gider.",
                cash(guild, price),
                cash(guild, total * price)
            ),
        ),
    )
    .await
}

/// Bugünkü 3 görevin ve ilerlemen.
#[poise::command(slash_command, guild_only, rename = "görevler", category = "Ekonomi")]
pub async fn gorevler(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let status = progress::quest_status(&ctx.data().redis, guild, ctx.author().id).await?;
    let lines = status
        .iter()
        .map(|(quest, n)| {
            let (label, target, reward) = quest.spec();
            let mark = if *n >= target { "✅" } else { "▫️" };
            format!("{mark} **{label}** — {}/{target} · ödül {}", (*n).min(target), cash(guild, reward))
        })
        .collect::<Vec<_>>()
        .join("\n");
    send(ctx, embed("📜 Günlük görevler", format!("{lines}\n\nGörevler gece yarısı (Türkiye saati) yenilenir; tamamlayınca ödül kendiliğinden verilir."))).await
}

/// Servetini sıfırlayıp prestij kazan (her seviye kazançlara %10 ekler).
#[poise::command(slash_command, guild_only, rename = "prestij", category = "Ekonomi")]
pub async fn prestij(
    ctx: Context<'_>,
    #[rename = "onay"]
    #[description = "Cüzdan ve bankan sıfırlanır; emin misin?"]
    confirm: bool,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let cost = economy::load_settings(&data.settings, &data.db, guild).await?.prestige_cost();
    if !confirm {
        return reply_private(ctx, format!("Prestij için cüzdan + bankanda en az **{}** olmalı; hepsi sıfırlanır, kalıcı olarak kazançların %{} artar. Onaylamak için `onay: True`.", cash(guild, cost), progress::PRESTIGE_BONUS_PERCENT)).await;
    }
    match progress::prestige(&data.db, guild, ctx.author().id, cost).await? {
        Prestige::Done(level) => send(ctx, embed("⭐ Prestij!", format!("{} **{level}. prestije** ulaştı! Kazançlar artık **%{}** fazla.", ctx.author().id.mention(), i64::from(level) * progress::PRESTIGE_BONUS_PERCENT))).await,
        Prestige::NotEnough { total, cost } => reply_private(ctx, format!("❌ {} gerekiyor, servetin {}.", cash(guild, cost), cash(guild, total))).await,
        Prestige::Max => reply_private(ctx, format!("🏆 En yüksek prestijdesin ({}).", progress::MAX_PRESTIGE)).await,
    }
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum CareerChoice {
    #[name = "Çaycı"]
    Caycı,
    #[name = "Kurye (10 vardiya)"]
    Kurye,
    #[name = "Barista (25 vardiya)"]
    Barista,
    #[name = "Yazılımcı (50 vardiya)"]
    Yazilimci,
    #[name = "Doktor (100 vardiya)"]
    Doktor,
    #[name = "Pilot (200 vardiya)"]
    Pilot,
}

/// Meslekler: listele ya da seç (mesai ücreti mesleğe göre; her mesai bir vardiya).
#[poise::command(slash_command, guild_only, rename = "meslek", category = "Ekonomi")]
pub async fn meslek(
    ctx: Context<'_>,
    #[rename = "seç"]
    #[description = "Geçilecek meslek (boşsa liste)"]
    choice: Option<CareerChoice>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let acc = economy::account(db, guild, ctx.author().id).await?;
    if let Some(choice) = choice {
        let Some(career) = progress::CAREERS.get(choice as usize) else {
            return reply_private(ctx, "❌ Meslek bulunamadı.").await;
        };
        if acc.shifts < career.shifts {
            return reply_private(ctx, format!("🔒 {} {} için **{}** vardiya gerekli; sende {} var. `/ekonomi çalış` ile vardiya topla.", career.emoji, career.name, career.shifts, acc.shifts)).await;
        }
        progress::set_career(db, guild, ctx.author().id, career.key).await?;
        return send(ctx, embed("💼 Meslek", format!("Artık **{} {}** olarak çalışıyorsun. Mesai başına {}–{}.", career.emoji, career.name, cash(guild, i64::try_from(career.min)?), cash(guild, i64::try_from(career.max)?)))).await;
    }
    let current = acc.job.as_deref();
    let lines = progress::CAREERS
        .iter()
        .map(|c| {
            let state = if current == Some(c.key) { "👉" } else if acc.shifts >= c.shifts { "🔓" } else { "🔒" };
            format!("{state} {} **{}** — {}–{} · {} vardiya", c.emoji, c.name, cash(guild, i64::try_from(c.min).unwrap_or(0)), cash(guild, i64::try_from(c.max).unwrap_or(0)), c.shifts)
        })
        .collect::<Vec<_>>()
        .join("\n");
    send(ctx, embed("💼 Meslekler", format!("{lines}\n\nToplam vardiyan: **{}**. Seçmek için `/ekonomi meslek seç:`", acc.shifts))).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum BusinessAction {
    #[name = "Durum"]
    Status,
    #[name = "Biriken kazancı topla"]
    Collect,
    #[name = "Kur / yükselt"]
    Upgrade,
}

/// Boşta para kazanan işletmen (en fazla 8 saatlik kazanç birikir).
#[poise::command(slash_command, guild_only, rename = "işletme", category = "Ekonomi")]
pub async fn isletme(
    ctx: Context<'_>,
    #[rename = "işlem"]
    #[description = "Ne yapılsın (boşsa durum)"]
    action: Option<BusinessAction>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let user = ctx.author().id;
    let note = match action.unwrap_or(BusinessAction::Status) {
        BusinessAction::Status => String::new(),
        BusinessAction::Collect => match progress::collect(db, guild, user).await? {
            Business::Collected(n, wallet) => format!("💰 **{}** topladın. Cüzdan: {}\n\n", cash(guild, n), cash(guild, wallet)),
            _ => return reply_private(ctx, "Henüz işletmen yok. `/ekonomi işletme işlem: Kur / yükselt`").await,
        },
        BusinessAction::Upgrade => match progress::upgrade(db, guild, user).await? {
            Business::Upgraded { level, cost, collected } => {
                let got = if collected > 0 { format!(" (önce {} toplandı)", cash(guild, collected)) } else { String::new() };
                format!("🏗️ İşletme **{level}. seviyeye** çıktı: -{}{got}\n\n", cash(guild, cost))
            }
            Business::NoMoney { cost } => return reply_private(ctx, format!("❌ Yükseltme {} tutuyor; cüzdanında yeterli para yok.", cash(guild, cost))).await,
            Business::Max => return reply_private(ctx, format!("🏆 İşletmen en yüksek seviyede ({}).", progress::MAX_BUSINESS_LEVEL)).await,
            _ => String::new(),
        },
    };
    let acc = economy::account(db, guild, user).await?;
    let status = if acc.business_level == 0 {
        format!("Henüz işletmen yok. Kurmak **{}** tutar ve saatte {} kazandırır.", cash(guild, progress::business_cost(0)), cash(guild, progress::business_rate(1)))
    } else {
        let pending = progress::business_pending(acc.business_level, acc.business_since, chrono::Utc::now());
        let next = if acc.business_level < progress::MAX_BUSINESS_LEVEL {
            format!("\nSonraki seviye: **{}** (saatte {})", cash(guild, progress::business_cost(acc.business_level)), cash(guild, progress::business_rate(acc.business_level + 1)))
        } else {
            String::new()
        };
        format!(
            "Seviye **{}** · saatte **{}**\nBiriken: **{}** (en fazla {} saatlik){next}",
            acc.business_level,
            cash(guild, progress::business_rate(acc.business_level)),
            cash(guild, pending),
            progress::BUSINESS_CAP_HOURS
        )
    };
    send(ctx, embed("🏭 İşletme", format!("{note}{status}"))).await
}

/// Bir üyenin envanterine ürün koyar (stoktan düşmez).
#[poise::command(slash_command, guild_only, rename = "ürün-ver")]
async fn eko_urun_ver(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Üye"]
    user: serenity::User,
    #[rename = "ürün"]
    #[description = "Ürün adı"]
    #[autocomplete = "autocomplete_item"]
    name: String,
    #[rename = "adet"]
    #[description = "Kaç tane (varsayılan 1)"]
    #[min = 1]
    #[max = 1000]
    quantity: Option<i32>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let Some(item) = economy::find_item(db, guild, &name).await? else {
        return reply_private(ctx, format!("❌ **{name}** adında ürün yok.")).await;
    };
    let n = quantity.unwrap_or(1);
    economy::give_items(db, guild, user.id, item.id, n).await?;
    reply_private(ctx, format!("✅ {} adlı üyeye **{}** ×{n} verildi.", user.id.mention(), item.name)).await
}

/// Bir üyenin envanterinden ürün alır.
#[poise::command(slash_command, guild_only, rename = "ürün-al")]
async fn eko_urun_al(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Üye"]
    user: serenity::User,
    #[rename = "ürün"]
    #[description = "Ürün adı"]
    #[autocomplete = "autocomplete_item"]
    name: String,
    #[rename = "adet"]
    #[description = "Kaç tane (varsayılan 1)"]
    #[min = 1]
    #[max = 1000]
    quantity: Option<i32>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let db = &ctx.data().db;
    let Some(item) = economy::find_item(db, guild, &name).await? else {
        return reply_private(ctx, format!("❌ **{name}** adında ürün yok.")).await;
    };
    let n = quantity.unwrap_or(1);
    let text = match economy::take_items(db, guild, user.id, item.id, n).await? {
        Some(left) => format!("✅ {} adlı üyeden **{}** ×{n} alındı (kalan {left}).", user.id.mention(), item.name),
        None => format!("❌ {} adlı üyede {n} tane **{}** yok.", user.id.mention(), item.name),
    };
    reply_private(ctx, text).await
}

/// Bir üyenin tüm parasını ve envanterini sıfırlar.
#[poise::command(slash_command, guild_only, rename = "sıfırla")]
async fn eko_sifirla(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Üye"]
    user: serenity::User,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    economy::reset(&ctx.data().db, guild, user.id).await?;
    reply_private(ctx, format!("✅ {} adlı üyenin parası ve envanteri sıfırlandı.", user.id.mention())).await
}

/// Ekonomi komutları (bakiye, günlük ödül, iş, oyunlar, mağaza, borsa).
#[poise::command(
    slash_command,
    guild_only,
    rename = "ekonomi",
    subcommands(
        "ekonomi_panel",
        "bakiye",
        "gunluk",
        "calis",
        "yatir",
        "cek",
        "gonder",
        "soy",
        "zenginler",
        "yazi_tura",
        "slot",
        "blackjack",
        "magaza",
        "satin_al",
        "kullan",
        "hediye_et",
        "envanter",
        "uret",
        "piyango",
        "gorevler",
        "prestij",
        "meslek",
        "isletme",
        "super::stocks::borsa",
        "kumar_istatistik"
    ),
    subcommand_required,
    category = "Ekonomi"
)]
pub async fn ekonomi(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Sık kullanılan ekonomi işlemleri için düğmeli panel.
#[poise::command(slash_command, guild_only, rename = "panel", category = "Ekonomi")]
pub async fn ekonomi_panel(ctx: Context<'_>) -> Result<(), Error> {
    let intro = crate::ui::Message::new().accent(COLOUR).text(
        "## 🪙 Ekonomi\nBir düğmeye bas, işlem hemen yapılır. Para göndermek, bankaya yatırmak ya da oyun oynamak için \
         `/ekonomi` komutlarını kullan.",
    );
    let items = [
        ("👛", "Bakiye", "bakiye"),
        ("🎁", "Günlük", "gunluk"),
        ("💼", "Çalış", "calis"),
        ("🏆", "Zenginler", "zenginler"),
        ("🛒", "Mağaza", "magaza"),
        ("🎒", "Envanter", "envanter"),
    ];
    super::hub::run(ctx, intro, &items, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blackjack net kazancı (ödeme - bahis): kazanç 1:1, blackjack 3:2, beraberlik 0, kayıp -bahis.
    #[test]
    fn blackjack_gain_is_net_of_bet() {
        assert_eq!(outcome_gain(Outcome::Win, 100), 100);
        assert_eq!(outcome_gain(Outcome::Blackjack, 100), 150);
        assert_eq!(outcome_gain(Outcome::Push, 100), 0);
        assert_eq!(outcome_gain(Outcome::Lose, 100), -100);
        assert_eq!(outcome_gain(Outcome::Blackjack, 1), 1); // 2.5 aşağı yuvarlanır
        // (Negatif bahis buraya ulaşmaz: `take_bet` en az MIN_BET ister.)
    }
}
