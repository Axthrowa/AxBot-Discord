//! G15 oyunları (`/oyun` alt komutları): mayın tarlası, günlük kelime, taş-kağıt-makas, sayı tahmini, hafıza, 2048,
//! Othello, Rus ruleti, haftalık baskın, rumble ve metin macerası. Kurallar `games/arcade.rs`'te.

use std::time::Duration;

use poise::futures_util::StreamExt;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ComponentInteraction, ComponentInteractionCollector, ComponentInteractionDataKind, CreateActionRow, CreateButton,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateSelectMenu, CreateSelectMenuKind, CreateSelectMenuOption, Mentionable,
    MessageCollector, UserId,
};
use poise::CreateReply;

use super::fun::{game_embed, lock_channel, opponent, reject, reward};
use super::moderation::reply_private;
use crate::data::Context;
use crate::error::Error;
use crate::games::arcade::{self, Dir, Flip, Memory, Minefield, Sweep};

const IDLE: Duration = Duration::from_secs(120);

async fn update(ctx: Context<'_>, press: &ComponentInteraction, embed: serenity::CreateEmbed, rows: Vec<CreateActionRow>) -> Result<(), Error> {
    press
        .create_response(ctx, CreateInteractionResponse::UpdateMessage(CreateInteractionResponseMessage::new().embed(embed).components(rows)))
        .await?;
    Ok(())
}

/// Mesajdaki düğmelere basılmasını bekler (süre dolunca `None`).
async fn next_press(ctx: Context<'_>, message: serenity::MessageId, wait: Duration) -> Option<ComponentInteraction> {
    ComponentInteractionCollector::new(ctx.serenity_context()).message_id(message).timeout(wait).await
}

fn index_of(press: &ComponentInteraction) -> Option<usize> {
    press.data.custom_id.rsplit(':').next().and_then(|s| s.parse().ok())
}

// ---------------------------------------------------------------- Mayın tarlası

/// 5×5 mayın tarlası (4 mayın); ilk tıklama hep güvenli.
#[poise::command(slash_command, guild_only, rename = "mayın-tarlası")]
pub async fn mayin(ctx: Context<'_>) -> Result<(), Error> {
    let id = ctx.id();
    let mut field = Minefield::default();
    let rows = |f: &Minefield, done: bool| -> Vec<CreateActionRow> {
        (0..arcade::MINE_SIDE)
            .map(|r| {
                CreateActionRow::Buttons(
                    (0..arcade::MINE_SIDE)
                        .map(|c| {
                            let i = r * arcade::MINE_SIDE + c;
                            let b = CreateButton::new(format!("mt:{id}:{i}"));
                            if f.open[i] {
                                let n = f.count(i);
                                b.label(if n == 0 { "\u{2800}".to_owned() } else { n.to_string() }).style(ButtonStyle::Secondary).disabled(true)
                            } else if done && f.is_mine(i) {
                                b.emoji('💣').style(if f.exploded == Some(i) { ButtonStyle::Danger } else { ButtonStyle::Secondary }).disabled(true)
                            } else {
                                b.label("\u{2800}").style(ButtonStyle::Primary).disabled(done)
                            }
                        })
                        .collect(),
                )
            })
            .collect()
    };
    let title = "💣 Mayın Tarlası";
    let start = format!("{} · {} mayın var. Mayınsız kareleri aç!", ctx.author().mention(), arcade::MINES);
    let reply = ctx.send(CreateReply::default().embed(game_embed(title, start.clone())).components(rows(&field, false))).await?;
    let message = reply.message().await?.id;
    loop {
        let Some(press) = next_press(ctx, message, IDLE).await else {
            reply.edit(ctx, CreateReply::default().embed(game_embed(title, "⏰ Süre doldu.")).components(rows(&field, true))).await?;
            return Ok(());
        };
        if press.user.id != ctx.author().id {
            reject(ctx, &press, "Bu oyun senin değil; kendi oyununu `/oyun mayın-tarlası` ile başlat.").await?;
            continue;
        }
        let Some(cell) = index_of(&press) else { continue };
        let (text, done) = match field.reveal(cell) {
            Sweep::Boom => ("💥 Mayına bastın! Oyun bitti.".to_owned(), true),
            Sweep::Won => (format!("🏆 Bütün mayınları atlattın!{}", reward(ctx, ctx.author().id, 40).await), true),
            _ => (start.clone(), false),
        };
        update(ctx, &press, game_embed(title, text), rows(&field, done)).await?;
        if done {
            return Ok(());
        }
    }
}

// ---------------------------------------------------------------- Günlük kelime

const WORDLE_TRIES: usize = 6;

fn turkey_day() -> i64 {
    (serenity::Timestamp::now().unix_timestamp() + 3 * 3600).div_euclid(86_400)
}

/// Günün kelimesi: 5 harfli Türkçe kelimeyi 6 denemede bul. Herkes aynı kelimeyi çözer; seri tutulur.
#[poise::command(slash_command, guild_only, rename = "kelime")]
pub async fn kelime(
    ctx: Context<'_>,
    #[description = "5 harfli tahminin (boşsa tahtanı gösterir)"]
    #[max_length = 10]
    tahmin: Option<String>,
) -> Result<(), Error> {
    let day = turkey_day();
    let answer = arcade::daily_word(day);
    let user = ctx.author().id;
    let key = format!("kelime:{day}:{user}");
    let mut conn = ctx.data().redis.clone();
    let mut guesses: Vec<String> = redis::cmd("LRANGE").arg(&key).arg(0).arg(-1).query_async(&mut conn).await.unwrap_or_default();
    let solved = guesses.iter().any(|g| g == answer);
    let over = solved || guesses.len() >= WORDLE_TRIES;

    let mut news = String::new();
    if let Some(raw) = tahmin {
        if over {
            news = "Bugünkü kelimeyi zaten bitirdin; yarın yenisi gelir.".to_owned();
        } else if let Some(guess) = arcade::normalize_guess(&raw) {
            let _: redis::RedisResult<()> = redis::pipe().cmd("RPUSH").arg(&key).arg(&guess).ignore().cmd("EXPIRE").arg(&key).arg(2 * 86_400).ignore().query_async(&mut conn).await;
            guesses.push(guess.clone());
            if guess == answer || guesses.len() >= WORDLE_TRIES {
                let won = guess == answer;
                let streak = update_streak(ctx, day, won).await;
                let grid: String = guesses.iter().map(|g| arcade::marks_line(&arcade::score(g, answer)) + "\n").collect();
                let headline = if won {
                    format!("🟩 {} günün kelimesini **{}/{WORDLE_TRIES}** denemede buldu! Seri: **{streak}** 🔥", user.mention(), guesses.len())
                } else {
                    format!("⬛ {} bugünün kelimesini bulamadı. Yarın yeni kelime!", user.mention())
                };
                let bonus = if won { reward(ctx, user, 40 + 10 * (WORDLE_TRIES - guesses.len()) as i64).await } else { String::new() };
                // Herkese açık paylaşım: yalnız renkler, harfler gizli.
                ctx.send(CreateReply::default().content(format!("{headline}{bonus}\n{grid}")).allowed_mentions(serenity::CreateAllowedMentions::new())).await?;
                if !won {
                    news = format!("Kelime **{answer}** idi.");
                }
            }
        } else {
            news = "Tahmin tam 5 harf olmalı (yalnız harf).".to_owned();
        }
    }
    let mut board = String::new();
    for g in &guesses {
        board.push_str(&format!("{} `{}`\n", arcade::marks_line(&arcade::score(g, answer)), g.chars().map(|c| format!("{c} ")).collect::<String>().trim_end()));
    }
    for _ in guesses.len()..WORDLE_TRIES {
        board.push_str("⬜⬜⬜⬜⬜\n");
    }
    let text = format!(
        "{board}\n{news}\n-# 🟩 doğru yer · 🟨 kelimede var · ⬛ yok · Tahmin: `/oyun kelime tahmin:KALEM` · Kalan: {}",
        WORDLE_TRIES.saturating_sub(guesses.len())
    );
    reply_private(ctx, text).await
}

/// Seriyi günceller ve yeni seriyi döner (dün de çözdüyse +1).
async fn update_streak(ctx: Context<'_>, day: i64, won: bool) -> i64 {
    let key = format!("kelime-seri:{}", ctx.author().id);
    let mut conn = ctx.data().redis.clone();
    let (last, streak): (Option<i64>, Option<i64>) = redis::cmd("HMGET").arg(&key).arg("son").arg("seri").query_async(&mut conn).await.unwrap_or((None, None));
    let streak = match (won, last) {
        (false, _) => 0,
        (true, Some(l)) if l == day - 1 => streak.unwrap_or(0) + 1,
        (true, Some(l)) if l == day => streak.unwrap_or(1),
        (true, _) => 1,
    };
    let _: redis::RedisResult<()> = redis::cmd("HSET").arg(&key).arg("son").arg(day).arg("seri").arg(streak).query_async(&mut conn).await;
    streak
}

// ---------------------------------------------------------------- Taş-kağıt-makas

/// Taş-kağıt-makas. Rakip seçmezsen benimle oynarsın.
#[poise::command(slash_command, guild_only, rename = "taş-kağıt-makas")]
pub async fn tkm(
    ctx: Context<'_>,
    #[description = "Rakip (boşsa benimle oynarsın)"] rakip: Option<serenity::User>,
) -> Result<(), Error> {
    let p2 = match opponent(ctx, rakip) {
        Ok(p) => p,
        Err(m) => return reply_private(ctx, m).await,
    };
    let p1 = ctx.author().id;
    let id = ctx.id();
    let buttons = |off: bool| {
        vec![CreateActionRow::Buttons(
            arcade::RPS.iter().enumerate().map(|(i, (e, n))| CreateButton::new(format!("tkm:{id}:{i}")).label(*n).emoji(serenity::ReactionType::Unicode((*e).to_owned())).style(ButtonStyle::Primary).disabled(off)).collect(),
        )]
    };
    let title = "🪨📄✂️ Taş-Kağıt-Makas";
    let vs = p2.map_or_else(|| "🤖 AxBot".to_owned(), |u| u.mention().to_string());
    let reply = ctx
        .send(CreateReply::default().embed(game_embed(title, format!("{} ⚔️ {vs}\nSeçimini yap! (Seçimler gizlidir.)", p1.mention()))).components(buttons(false)))
        .await?;
    let message = reply.message().await?.id;
    let (mut a, mut b): (Option<u8>, Option<u8>) = (None, p2.is_none().then(|| crate::rand_util::below(3) as u8));
    let mut last = None;
    while a.is_none() || b.is_none() {
        let Some(press) = next_press(ctx, message, IDLE).await else {
            reply.edit(ctx, CreateReply::default().embed(game_embed(title, "⏰ Süre doldu.")).components(buttons(true))).await?;
            return Ok(());
        };
        let Some(pick) = index_of(&press).and_then(|i| u8::try_from(i).ok()).filter(|i| *i < 3) else { continue };
        let slot = if press.user.id == p1 { &mut a } else if Some(press.user.id) == p2 { &mut b } else {
            reject(ctx, &press, "Bu oyunda değilsin.").await?;
            continue;
        };
        if slot.is_some() {
            reject(ctx, &press, "Seçimini zaten yaptın.").await?;
            continue;
        }
        *slot = Some(pick);
        if a.is_none() || b.is_none() {
            press.create_response(ctx, CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content("✅ Seçimin alındı, rakibini bekliyoruz.").ephemeral(true))).await?;
        } else {
            last = Some(press);
        }
    }
    let (Some(x), Some(y)) = (a, b) else { return Ok(()) };
    let show = |i: u8| arcade::RPS.get(usize::from(i)).map_or_else(String::new, |(e, n)| format!("{e} {n}"));
    let result = match arcade::rps(x, y) {
        None => "🤝 Berabere!".to_owned(),
        Some(true) => format!("🏆 {} kazandı!{}", p1.mention(), reward(ctx, p1, 20).await),
        Some(false) => match p2 {
            Some(u) => format!("🏆 {} kazandı!{}", u.mention(), reward(ctx, u, 20).await),
            None => "🤖 Ben kazandım!".to_owned(),
        },
    };
    let text = format!("{}: {}\n{vs}: {}\n\n{result}", p1.mention(), show(x), show(y));
    match last {
        Some(press) => update(ctx, &press, game_embed(title, text), buttons(true)).await,
        None => reply.edit(ctx, CreateReply::default().embed(game_embed(title, text)).components(buttons(true))).await.map_err(Into::into),
    }
}

// ---------------------------------------------------------------- Sayı tahmini

/// 1-100 arasında tuttuğum sayıyı 7 denemede bul (bu kanala sayı yaz).
#[poise::command(slash_command, guild_only, rename = "sayı-tahmin")]
pub async fn sayi(ctx: Context<'_>) -> Result<(), Error> {
    let Some(_lock) = lock_channel(ctx).await? else { return Ok(()) };
    let secret = crate::rand_util::below(100) as i64 + 1;
    let me = ctx.author().id;
    ctx.send(CreateReply::default().embed(game_embed("🔢 Sayı Tahmini", format!("{} · 1 ile 100 arasında bir sayı tuttum. **7** hakkın var; bu kanala sayı yaz!", me.mention())))).await?;
    let mut stream = MessageCollector::new(ctx.serenity_context())
        .channel_id(ctx.channel_id())
        .author_id(me)
        .filter(|m| m.content.trim().parse::<i64>().is_ok())
        .timeout(Duration::from_secs(5 * 60))
        .stream();
    for left in (0..7).rev() {
        let Ok(Some(msg)) = tokio::time::timeout(IDLE, stream.next()).await else {
            ctx.say(format!("⏰ Süre doldu. Sayı **{secret}** idi.")).await?;
            return Ok(());
        };
        let guess: i64 = msg.content.trim().parse().unwrap_or(0);
        let text = if guess == secret {
            format!("🎉 Bildin, sayı **{secret}**!{}", reward(ctx, me, 30).await)
        } else if left == 0 {
            format!("❌ Hakların bitti. Sayı **{secret}** idi.")
        } else {
            format!("{} Kalan hak: {left}", if guess < secret { "⬆️ Daha büyük." } else { "⬇️ Daha küçük." })
        };
        let _ = msg.reply(ctx, &text).await;
        if guess == secret {
            return Ok(());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- Hafıza

/// Hafıza oyunu: 8 çifti en az hamlede eşleştir.
#[poise::command(slash_command, guild_only, rename = "hafıza")]
pub async fn hafiza(ctx: Context<'_>) -> Result<(), Error> {
    let id = ctx.id();
    let mut game = Memory::new();
    let rows = |g: &Memory, done: bool| -> Vec<CreateActionRow> {
        (0..4)
            .map(|r| {
                CreateActionRow::Buttons(
                    (0..4)
                        .map(|c| {
                            let i = r * 4 + c;
                            let b = CreateButton::new(format!("hf:{id}:{i}"));
                            let face = arcade::MEMORY_EMOJI.get(g.cards[i]).copied().unwrap_or("❔");
                            if g.matched[i] {
                                b.emoji(serenity::ReactionType::Unicode(face.to_owned())).style(ButtonStyle::Success).disabled(true)
                            } else if g.shown.contains(&i) || done {
                                b.emoji(serenity::ReactionType::Unicode(face.to_owned())).style(ButtonStyle::Primary).disabled(done)
                            } else {
                                b.label("❔").style(ButtonStyle::Secondary)
                            }
                        })
                        .collect(),
                )
            })
            .collect()
    };
    let title = "🧠 Hafıza";
    let line = |g: &Memory| format!("{} · Çiftleri bul! Hamle: **{}**", ctx.author().mention(), g.moves);
    let reply = ctx.send(CreateReply::default().embed(game_embed(title, line(&game))).components(rows(&game, false))).await?;
    let message = reply.message().await?.id;
    loop {
        let Some(press) = next_press(ctx, message, IDLE).await else {
            reply.edit(ctx, CreateReply::default().embed(game_embed(title, "⏰ Süre doldu.")).components(rows(&game, true))).await?;
            return Ok(());
        };
        if press.user.id != ctx.author().id {
            reject(ctx, &press, "Bu oyun senin değil.").await?;
            continue;
        }
        let Some(cell) = index_of(&press) else { continue };
        let (text, done) = match game.flip(cell) {
            Flip::Won => {
                // 8 çift en az 8 hamle; 16 hamleye kadar tam ödül.
                let bonus = if game.moves <= 16 { reward(ctx, ctx.author().id, 40).await } else { String::new() };
                (format!("🏆 Hepsini **{}** hamlede buldun!{bonus}", game.moves), true)
            }
            _ => (line(&game), false),
        };
        update(ctx, &press, game_embed(title, text), rows(&game, done)).await?;
        if done {
            return Ok(());
        }
    }
}

// ---------------------------------------------------------------- 2048

fn board_text(b: &arcade::Board2048) -> String {
    let mut out = String::from("```\n");
    for row in b {
        out.push_str(&row.iter().map(|v| if *v == 0 { "    .".to_owned() } else { format!("{v:>5}") }).collect::<String>());
        out.push('\n');
    }
    out.push_str("```");
    out
}

/// 2048: kareleri kaydır, aynı sayıları birleştir.
#[poise::command(slash_command, guild_only, rename = "2048")]
pub async fn oyun_2048(ctx: Context<'_>) -> Result<(), Error> {
    let id = ctx.id();
    let mut board: arcade::Board2048 = [[0; 4]; 4];
    arcade::spawn(&mut board);
    arcade::spawn(&mut board);
    let mut score: u32 = 0;
    let rows = |off: bool| {
        vec![CreateActionRow::Buttons(
            [("⬅️", "sol"), ("⬆️", "yukari"), ("⬇️", "asagi"), ("➡️", "sag"), ("🛑", "bitir")]
                .into_iter()
                .map(|(e, k)| CreateButton::new(format!("2048:{id}:{k}")).emoji(serenity::ReactionType::Unicode(e.to_owned())).style(if k == "bitir" { ButtonStyle::Danger } else { ButtonStyle::Secondary }).disabled(off))
                .collect(),
        )]
    };
    let title = "🔢 2048";
    let text = |b: &arcade::Board2048, s: u32, line: &str| format!("{}\nPuan: **{s}**\n{line}", board_text(b));
    let reply = ctx.send(CreateReply::default().embed(game_embed(title, text(&board, 0, ""))).components(rows(false))).await?;
    let message = reply.message().await?.id;
    let end = loop {
        let Some(press) = next_press(ctx, message, IDLE).await else { break (None, "⏰ Süre doldu.") };
        if press.user.id != ctx.author().id {
            reject(ctx, &press, "Bu oyun senin değil.").await?;
            continue;
        }
        let dir = match press.data.custom_id.rsplit(':').next() {
            Some("sol") => Dir::Left,
            Some("sag") => Dir::Right,
            Some("yukari") => Dir::Up,
            Some("asagi") => Dir::Down,
            _ => break (Some(press), "🛑 Oyunu bitirdin."),
        };
        let (moved, gained) = arcade::slide(&mut board, dir);
        if moved {
            score += gained;
            arcade::spawn(&mut board);
        }
        if board.iter().flatten().any(|v| *v >= 2048) {
            break (Some(press), "🏆 2048'e ulaştın!");
        }
        if !arcade::can_move(&board) {
            break (Some(press), "🧱 Hamle kalmadı.");
        }
        update(ctx, &press, game_embed(title, text(&board, score, "")), rows(false)).await?;
    };
    let (press, why) = end;
    let prize = i64::from(score / 40).min(100);
    let bonus = if prize >= 10 { reward(ctx, ctx.author().id, prize).await } else { String::new() };
    let embed = game_embed(title, text(&board, score, &format!("{why}{bonus}")));
    match press {
        Some(p) => update(ctx, &p, embed, rows(true)).await,
        None => reply.edit(ctx, CreateReply::default().embed(embed).components(rows(true))).await.map_err(Into::into),
    }
}

// ---------------------------------------------------------------- Othello

fn othello_text(b: &arcade::Othello, line: &str) -> String {
    let mut out = String::from("⬛🇦🇧🇨🇩🇪🇫🇬🇭\n");
    let nums = ["1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣"];
    for (r, row) in b.iter().enumerate() {
        out.push_str(nums[r]);
        for v in row {
            out.push_str(match v {
                1 => "⚫",
                2 => "⚪",
                _ => "🟩",
            });
        }
        out.push('\n');
    }
    let (me, bot) = arcade::othello_count(b);
    format!("{out}\n⚫ Sen: **{me}** · ⚪ AxBot: **{bot}**\n{line}")
}

/// Othello (Reversi): benimle oyna. Hamleni menüden seç.
#[poise::command(slash_command, guild_only, rename = "othello")]
pub async fn othello(ctx: Context<'_>) -> Result<(), Error> {
    let id = ctx.id();
    let mut board = arcade::othello_start();
    let menu = |b: &arcade::Othello, off: bool| -> Vec<CreateActionRow> {
        let moves = arcade::legal_moves(b, 1);
        if off || moves.is_empty() {
            return Vec::new();
        }
        let options = moves.iter().take(25).map(|(r, c)| CreateSelectMenuOption::new(arcade::othello_name(*r, *c), format!("{r}-{c}"))).collect();
        vec![CreateActionRow::SelectMenu(CreateSelectMenu::new(format!("ot:{id}"), CreateSelectMenuKind::String { options }).placeholder("Hamleni seç"))]
    };
    let title = "⚫⚪ Othello";
    let reply = ctx.send(CreateReply::default().embed(game_embed(title, othello_text(&board, "Sıra sende (⚫)."))).components(menu(&board, false))).await?;
    let message = reply.message().await?.id;
    loop {
        let Some(press) = next_press(ctx, message, Duration::from_secs(180)).await else {
            reply.edit(ctx, CreateReply::default().embed(game_embed(title, othello_text(&board, "⏰ Süre doldu."))).components(Vec::new())).await?;
            return Ok(());
        };
        if press.user.id != ctx.author().id {
            reject(ctx, &press, "Bu oyun senin değil.").await?;
            continue;
        }
        let ComponentInteractionDataKind::StringSelect { values } = &press.data.kind else { continue };
        let Some((r, c)) = values.first().and_then(|v| v.split_once('-')).and_then(|(r, c)| Some((r.parse::<usize>().ok()?, c.parse::<usize>().ok()?))) else { continue };
        if r >= 8 || c >= 8 || !arcade::play(&mut board, r, c, 1) {
            reject(ctx, &press, "Bu hamle geçersiz.").await?;
            continue;
        }
        // Bot oynar; oyuncunun hamlesi yoksa bot hamle yapabildiği sürece devam eder.
        let mut note = String::new();
        loop {
            match arcade::othello_bot(&board, 2) {
                Some((br, bc)) => {
                    arcade::play(&mut board, br, bc, 2);
                    note = format!("🤖 {} oynadım.", arcade::othello_name(br, bc));
                }
                None => note.push_str(" 🤖 Hamlem yok, pas."),
            }
            if !arcade::legal_moves(&board, 1).is_empty() || arcade::legal_moves(&board, 2).is_empty() {
                break;
            }
            note.push_str(" Senin hamlen yok, pas.");
        }
        if arcade::legal_moves(&board, 1).is_empty() && arcade::legal_moves(&board, 2).is_empty() {
            let (me, bot) = arcade::othello_count(&board);
            let result = match me.cmp(&bot) {
                std::cmp::Ordering::Greater => format!("🏆 Kazandın!{}", reward(ctx, ctx.author().id, 60).await),
                std::cmp::Ordering::Less => "🤖 Ben kazandım!".to_owned(),
                std::cmp::Ordering::Equal => "🤝 Berabere!".to_owned(),
            };
            update(ctx, &press, game_embed(title, othello_text(&board, &format!("{note}\n{result}"))), Vec::new()).await?;
            return Ok(());
        }
        update(ctx, &press, game_embed(title, othello_text(&board, &format!("{note}\nSıra sende (⚫)."))), menu(&board, false)).await?;
    }
}

// ---------------------------------------------------------------- Katılım düğmesi (rulet, rumble)

/// "Katıl" düğmesiyle oyuncu toplar; başlatan otomatik katılır.
async fn gather<'a>(ctx: Context<'a>, title: &str, about: &str, secs: u64, max: usize) -> Result<(poise::ReplyHandle<'a>, Vec<UserId>), Error> {
    let id = ctx.id();
    let mut players = vec![ctx.author().id];
    let join = |off: bool| vec![CreateActionRow::Buttons(vec![CreateButton::new(format!("katil:{id}")).label("Katıl").emoji('✋').style(ButtonStyle::Success).disabled(off)])];
    let body = |p: &[UserId]| format!("{about}\n\n**Katılanlar ({}/{max}):** {}\n-# {secs} saniye içinde katıl.", p.len(), p.iter().map(|u| u.mention().to_string()).collect::<Vec<_>>().join(" "));
    let reply = ctx.send(CreateReply::default().embed(game_embed(title, body(&players))).components(join(false))).await?;
    let message = reply.message().await?.id;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while players.len() < max {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let Some(press) = next_press(ctx, message, left).await else { break };
        if players.contains(&press.user.id) {
            reject(ctx, &press, "Zaten katıldın.").await?;
            continue;
        }
        players.push(press.user.id);
        update(ctx, &press, game_embed(title, body(&players)), join(false)).await?;
    }
    reply.edit(ctx, CreateReply::default().embed(game_embed(title, body(&players))).components(join(true))).await?;
    Ok((reply, players))
}

/// Rus ruleti (oyuncak tabanca 🔫): altı hazneden birinde mantar var; patlatan elenir.
#[poise::command(slash_command, guild_only, rename = "rus-ruleti")]
pub async fn rulet(ctx: Context<'_>) -> Result<(), Error> {
    let title = "🔫 Rus Ruleti";
    let (reply, mut players) = gather(ctx, title, "Oyuncak tabancada tek mantar var. Sırayla tetik çekilir; \"PAT!\" diyen elenir.", 30, 6).await?;
    if players.len() < 2 {
        reply.edit(ctx, CreateReply::default().embed(game_embed(title, "Yeterli oyuncu yok (en az 2)."))).await?;
        return Ok(());
    }
    crate::rand_util::shuffle(&mut players);
    let bang = crate::rand_util::below(6) as usize;
    let mut log = Vec::new();
    for shot in 0..6 {
        let who = players[shot % players.len()];
        tokio::time::sleep(Duration::from_millis(1500)).await;
        if shot == bang {
            log.push(format!("💥 {} — **PAT!** Elendi.", who.mention()));
            let survivors: Vec<String> = players.iter().filter(|p| **p != who).map(|p| p.mention().to_string()).collect();
            log.push(format!("\n🎉 Hayatta kalanlar: {}", survivors.join(" ")));
            reply.edit(ctx, CreateReply::default().embed(game_embed(title, log.join("\n")))).await?;
            return Ok(());
        }
        log.push(format!("😮‍💨 {} — *klik*", who.mention()));
        reply.edit(ctx, CreateReply::default().embed(game_embed(title, log.join("\n")))).await?;
    }
    Ok(())
}

/// Rumble: katılanlar sırayla elenir, son kalan kazanır.
#[poise::command(slash_command, guild_only)]
pub async fn rumble(ctx: Context<'_>) -> Result<(), Error> {
    let title = "⚔️ Rumble";
    let (reply, mut alive) = gather(ctx, title, "Herkes arenaya! Son ayakta kalan kazanır.", 45, 25).await?;
    if alive.len() < 2 {
        reply.edit(ctx, CreateReply::default().embed(game_embed(title, "Yeterli oyuncu yok (en az 2)."))).await?;
        return Ok(());
    }
    let mut log: Vec<String> = Vec::new();
    while let Some((w, l)) = arcade::rumble_round(alive.len()) {
        let line = crate::games::content::pick(arcade::RUMBLE_LINES).copied().unwrap_or("{a}, {b}'yi eledi.");
        log.push(format!("❌ {}", line.replace("{a}", &alive[w].mention().to_string()).replace("{b}", &alive[l].mention().to_string())));
        alive.remove(l);
        let shown: Vec<&String> = log.iter().rev().take(10).collect::<Vec<_>>().into_iter().rev().collect();
        let body = format!("{}\n\nKalan: **{}**", shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"), alive.len());
        tokio::time::sleep(Duration::from_millis(1800)).await;
        reply.edit(ctx, CreateReply::default().embed(game_embed(title, body))).await?;
    }
    let Some(winner) = alive.first().copied() else { return Ok(()) };
    let bonus = reward(ctx, winner, 80).await;
    ctx.send(CreateReply::default().content(format!("🏆 Rumble'ı {} kazandı!{bonus}", winner.mention())).allowed_mentions(serenity::CreateAllowedMentions::new().users(vec![winner]))).await?;
    Ok(())
}

// ---------------------------------------------------------------- Haftalık baskın

const BOSSES: &[(&str, &str)] = &[
    ("🐉", "Kızıl Ejderha"),
    ("🦑", "Derinlerin Krakeni"),
    ("🤖", "Paslı Golem"),
    ("👻", "Sisli Hayalet"),
    ("🧌", "Köprü Trolü"),
    ("🦂", "Çöl Akrebi"),
];
const BOSS_HP: i64 = 5_000;
const BOSS_POOL: i64 = 3_000;

/// Haftalık boss baskını: herkes saatte bir vurur; boss ölünce vuranlar hasarlarına göre ödül alır.
#[poise::command(slash_command, guild_only, rename = "baskın")]
pub async fn baskin(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild) = ctx.guild_id() else { return Ok(()) };
    let week = turkey_day().div_euclid(7);
    let (emoji, name) = BOSSES[usize::try_from(week.rem_euclid(BOSSES.len() as i64)).unwrap_or(0)];
    let user = ctx.author().id;
    let key = format!("baskin:{guild}:{week}");
    let mut conn = ctx.data().redis.clone();
    let total: i64 = redis::cmd("HGET").arg(&key).arg("toplam").query_async::<Option<i64>>(&mut conn).await.ok().flatten().unwrap_or(0);
    let bar = |dealt: i64| {
        let left = (BOSS_HP - dealt).max(0);
        let full = usize::try_from(left * 10 / BOSS_HP).unwrap_or(0);
        format!("{}{} {left}/{BOSS_HP} ❤️", "🟥".repeat(full), "⬛".repeat(10 - full.min(10)))
    };
    if total >= BOSS_HP {
        return reply_private(ctx, format!("{emoji} **{name}** bu hafta yenildi! Yeni boss Pazartesi gelir.")).await;
    }
    let wait_key = format!("baskin-cd:{guild}:{user}");
    let cooldown: Option<String> = redis::cmd("SET").arg(&wait_key).arg(1).arg("NX").arg("EX").arg(3600).query_async(&mut conn).await?;
    if cooldown.is_none() {
        return reply_private(ctx, format!("⏳ Saatte bir vurabilirsin.\n{emoji} **{name}**\n{}", bar(total))).await;
    }
    let crit = crate::rand_util::below(10) == 0;
    let damage = (50 + crate::rand_util::below(201) as i64) * if crit { 2 } else { 1 };
    let hit: redis::RedisResult<(i64,)> = redis::pipe()
        .cmd("HINCRBY").arg(&key).arg("toplam").arg(damage)
        .cmd("HINCRBY").arg(&key).arg(user.get()).arg(damage).ignore()
        .cmd("EXPIRE").arg(&key).arg(14 * 86_400).ignore()
        .query_async(&mut conn)
        .await;
    let (now,) = crate::cache::or_forget(&ctx.data().redis, &wait_key, hit).await?;
    let hit = format!("{} {} **{damage}** hasar verdi{}!", user.mention(), emoji, if crit { " (kritik 💥)" } else { "" });
    if now < BOSS_HP || now - damage >= BOSS_HP {
        ctx.send(CreateReply::default().embed(game_embed(&format!("{emoji} {name}"), format!("{hit}\n{}", bar(now))))).await?;
        return Ok(());
    }
    // Son vuruş: herkes hasarı oranında havuzdan pay alır.
    let share = |dealt: i64| (BOSS_POOL * dealt / now.max(1)).clamp(10, 1_000);
    let paid = async {
        let all: std::collections::HashMap<String, i64> = redis::cmd("HGETALL").arg(&key).query_async(&mut conn.clone()).await?;
        let mut ranked: Vec<(u64, i64)> = all.iter().filter_map(|(k, v)| k.parse::<u64>().ok().map(|u| (u, *v))).collect();
        ranked.sort_by_key(|(_, d)| std::cmp::Reverse(*d));
        let mut tx = ctx.data().db.begin().await?;
        for (u, dealt) in &ranked {
            crate::economy::add(&mut *tx, guild, UserId::new(*u), share(*dealt)).await?;
        }
        tx.commit().await?;
        anyhow::Ok(ranked)
    };
    let ranked = match paid.await {
        Ok(ranked) => ranked,
        Err(e) => {
            // Ödül dağıtılamadı: son vuruş geri alınır, boss yeniden devrilebilir.
            tracing::warn!(guild = %guild, error = ?e, "Baskın ödülleri verilemedi");
            let _: redis::RedisResult<()> = redis::pipe()
                .cmd("HINCRBY").arg(&key).arg("toplam").arg(-damage).ignore()
                .cmd("HINCRBY").arg(&key).arg(user.get()).arg(-damage).ignore()
                .cmd("DEL").arg(format!("baskin-cd:{guild}:{user}")).ignore()
                .query_async(&mut conn)
                .await;
            return reply_private(ctx, "❌ Ödüller şu an dağıtılamadı, son vuruşun geri alındı. Birazdan yeniden vur.").await;
        }
    };
    let lines: Vec<String> = ranked.iter().take(10).map(|(u, dealt)| format!("<@{u}> — {dealt} hasar · +{}", crate::economy::cash(guild, share(*dealt)))).collect();
    let text = format!("{hit}\n\n🏆 **{name} yenildi!** {} kahraman katıldı.\n{}", ranked.len(), lines.join("\n"));
    ctx.send(CreateReply::default().embed(game_embed(&format!("{emoji} {name}"), text)).allowed_mentions(serenity::CreateAllowedMentions::new())).await?;
    Ok(())
}

// ---------------------------------------------------------------- Metin macerası

/// Dallanan kısa bir macera: seçimlerin sonunu belirler.
#[poise::command(slash_command, guild_only, rename = "macera")]
pub async fn macera(ctx: Context<'_>) -> Result<(), Error> {
    let id = ctx.id();
    let Some(mut scene) = arcade::scene("basla") else { return Ok(()) };
    let rows = |s: &arcade::Scene| -> Vec<CreateActionRow> {
        if s.choices.is_empty() {
            return Vec::new();
        }
        vec![CreateActionRow::Buttons(s.choices.iter().map(|(label, next)| CreateButton::new(format!("mc:{id}:{next}")).label(*label).style(ButtonStyle::Primary)).collect())]
    };
    let reply = ctx.send(CreateReply::default().embed(game_embed(arcade::STORY_TITLE, scene.text)).components(rows(scene))).await?;
    let message = reply.message().await?.id;
    loop {
        let Some(press) = next_press(ctx, message, Duration::from_secs(300)).await else {
            reply.edit(ctx, CreateReply::default().embed(game_embed(arcade::STORY_TITLE, format!("{}\n\n⏰ Macera yarım kaldı.", scene.text))).components(Vec::new())).await?;
            return Ok(());
        };
        if press.user.id != ctx.author().id {
            reject(ctx, &press, "Bu macera senin değil; kendininkini `/oyun macera` ile başlat.").await?;
            continue;
        }
        let Some(next) = press.data.custom_id.rsplit(':').next().and_then(arcade::scene) else { continue };
        scene = next;
        if scene.choices.is_empty() {
            let end = if scene.reward > 0 { format!("\n\n🏁 **Mutlu son!**{}", reward(ctx, ctx.author().id, scene.reward).await) } else { "\n\n🏁 **Son.** Başka bir yol denemek için `/oyun macera`.".to_owned() };
            update(ctx, &press, game_embed(arcade::STORY_TITLE, format!("{}{end}", scene.text)), Vec::new()).await?;
            return Ok(());
        }
        update(ctx, &press, game_embed(arcade::STORY_TITLE, scene.text), rows(scene)).await?;
    }
}
