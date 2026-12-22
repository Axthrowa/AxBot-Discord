//! Eğlence: `/oyun` (XOX, 4'lü bağla, adam asmaca, bilgi yarışması), `/eğlence` (8top, zar, seç,
//! doğruluk-cesaret, anket), `/hayvan` (yakalama oyunu).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::LazyLock;

use dashmap::DashMap;
use std::time::{Duration, Instant};

use poise::futures_util::StreamExt;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ComponentInteraction, ComponentInteractionCollector, CreateActionRow,
    CreateButton, CreateEmbed, CreateEmbedFooter, CreateInteractionResponse, CreateInteractionResponseMessage,
    CreatePoll, CreatePollAnswer, Mentionable, MessageCollector, ReactionType, UserId,
};
use poise::CreateReply;

use super::moderation::{guild_id, reply_private};
use crate::data::Context;
use crate::economy;
use crate::error::Error;
use crate::games::boards::{self, Grid, COLS, EMPTY, P1, P2, ROWS};
use crate::games::content::{self, ANIMALS};
use crate::games::hangman::{Guess, Hangman, MAX_WRONG};
use crate::games::animals;
use crate::guild_config::Setting;

const MOVE_TIMEOUT: Duration = Duration::from_secs(60);
const HANGMAN_IDLE: Duration = Duration::from_secs(120);
const TRIVIA_TIME: Duration = Duration::from_secs(20);
const WIN_REWARD: i64 = 50;
const TRIVIA_REWARD: i64 = 40;
/// Üye başına saatte en fazla bu kadar ödüllü oyun (iki arkadaş sırayla kaybederek para kasmasın).
const REWARDS_PER_HOUR: i64 = 6;

/// Son sorulan sorular (sunucu/tür başına) — aynı sorular art arda gelmesin.
static RECENT: LazyLock<DashMap<(u64, &'static str), VecDeque<usize>>> = LazyLock::new(DashMap::new);

fn fresh(guild: u64, kind: &'static str, len: usize, keep: usize) -> usize {
    let mut recent = RECENT.entry((guild, kind)).or_default();
    content::pick_fresh(len, &mut recent, keep)
}

/// Kanal başına tek sohbet oyunu (adam asmaca / bilgi yarışması) — mesajlar karışmasın.
pub(super) struct ChannelLock<'a> {
    ctx: Context<'a>,
}

impl Drop for ChannelLock<'_> {
    fn drop(&mut self) {
        self.ctx.data().game_channels.remove(&self.ctx.channel_id());
    }
}

pub(super) async fn lock_channel(ctx: Context<'_>) -> Result<Option<ChannelLock<'_>>, Error> {
    if !ctx.data().game_channels.insert(ctx.channel_id()) {
        reply_private(ctx, "Bu kanalda zaten bir oyun sürüyor; bitmesini bekle.").await?;
        return Ok(None);
    }
    Ok(Some(ChannelLock { ctx }))
}

/// Düğmeye basana yalnız onun göreceği cevabı verir. Cevap gidemezse oyun bozulmaz: bir üyenin tıklaması herkesin oyununu
/// (ve ödülünü) bitirmemeli.
pub(super) async fn reject(ctx: Context<'_>, press: &ComponentInteraction, text: &str) {
    let reply = CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content(text).ephemeral(true));
    if let Err(e) = press.create_response(ctx, reply).await {
        tracing::debug!(error = %e, "Düğme cevabı gönderilemedi");
    }
}

/// Oyun ekranını düğme cevabı olarak yeniler. Cevap gidemezse mesaj kanal üzerinden düzenlenir; oyun her durumda sürer.
pub(super) async fn update(ctx: Context<'_>, press: &ComponentInteraction, embed: CreateEmbed, rows: Vec<CreateActionRow>) {
    let reply = CreateInteractionResponseMessage::new().embed(embed.clone()).components(rows.clone());
    let Err(e) = press.create_response(ctx, CreateInteractionResponse::UpdateMessage(reply)).await else { return };
    let edit = serenity::EditMessage::new().embed(embed).components(rows);
    if let Err(second) = press.channel_id.edit_message(ctx, press.message.id, edit).await {
        tracing::warn!(error = %e, %second, "Oyun ekranı yenilenemedi");
    }
}

/// Komutun gönderdiği mesajı son hâline getirir. Discord, komut cevabını 15 dakika sonra bu yolla düzenletmez;
/// uzun süren oyun ve anketlerde mesaj kanal üzerinden düzenlenir.
pub(super) async fn finish(ctx: Context<'_>, reply: &poise::ReplyHandle<'_>, message: serenity::MessageId, edit: CreateReply) -> Result<(), Error> {
    if reply.edit(ctx, edit.clone()).await.is_err() {
        ctx.channel_id().edit_message(ctx, message, edit.to_prefix_edit(serenity::EditMessage::new())).await?;
    }
    Ok(())
}

/// Kazananı (bot değilse) ödüllendirir; saatlik sınır dolduysa ödül verilmez.
pub(super) async fn reward(ctx: Context<'_>, user: UserId, amount: i64) -> String {
    let Some(guild) = ctx.guild_id() else {
        return String::new();
    };
    let key = format!("eko:oyun:{guild}:{user}");
    let mut conn = ctx.data().redis.clone();
    let won: redis::RedisResult<(i64, bool)> = redis::pipe().atomic().incr(&key, 1).expire(&key, 3600).arg("NX").query_async(&mut conn).await;
    if won.is_ok_and(|(count, _)| count > REWARDS_PER_HOUR) {
        return " _(saatlik oyun ödülü sınırı doldu)_".to_owned();
    }
    match economy::add(&ctx.data().db, guild, user, amount).await {
        Ok(_) => format!(" **+{}**", economy::cash(guild, amount)),
        Err(_) => String::new(),
    }
}

// ===================== /oyun =====================

/// Oyunlar: XOX, 4'lü bağla, adam asmaca, bilgi yarışması.
#[poise::command(
    slash_command,
    guild_only,
    subcommands("oyun_panel", "xox", "dort_bagla", "adam_asmaca", "bilgi_yarismasi", "muzik_yarismasi", "super::teamup::takim_ara", "super::ai::yz_yarisma", "super::ai::roast",
        "super::arcade::mayin", "super::arcade::kelime", "super::arcade::tkm", "super::arcade::sayi", "super::arcade::hafiza", "super::arcade::oyun_2048",
        "super::arcade::othello", "super::arcade::rulet", "super::arcade::rumble", "super::arcade::baskin", "super::arcade::macera",
        "super::sim::satranc", "super::sim::evcil", "super::sim::ciftlik", "super::sim::gacha", "super::sim::klan"),
    subcommand_required,
    category = "Eğlence"
)]
pub async fn oyun(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Oyun seçmek için düğmeli panel (seçilen oyun bu kanalda başlar).
#[poise::command(slash_command, guild_only, rename = "panel", category = "Eğlence")]
async fn oyun_panel(ctx: Context<'_>) -> Result<(), Error> {
    let intro = crate::ui::Message::new().accent(serenity::Colour::DARK_GREEN).text(
        "## 🎮 Oyunlar\nBir oyun seç, bu kanalda başlasın. XOX ve 4'lü bağla benimle oynanır; \
         bir arkadaşınla oynamak için `/oyun xox rakip:…` yaz.",
    );
    let items = [
        ("❌", "XOX", "xox"),
        ("🔴", "4'lü bağla", "dort_bagla"),
        ("🪢", "Adam asmaca", "adam_asmaca"),
        ("🧠", "Bilgi yarışması", "bilgi_yarismasi"),
        ("🎧", "Müzik yarışması", "muzik_yarismasi"),
        ("💣", "Mayın tarlası", "mayin"),
        ("🟩", "Günün kelimesi", "kelime"),
        ("🪨", "Taş-kağıt-makas", "tkm"),
        ("🔢", "Sayı tahmini", "sayi"),
        ("🧠", "Hafıza", "hafiza"),
        ("🧮", "2048", "oyun_2048"),
        ("⚫", "Othello", "othello"),
        ("🔫", "Rus ruleti", "rulet"),
        ("⚔️", "Rumble", "rumble"),
        ("🐉", "Haftalık baskın", "baskin"),
        ("🗺️", "Macera", "macera"),
        ("♟️", "Satranç", "satranc"),
    ];
    super::hub::run(ctx, intro, &items, true).await
}

/// İki oyunculu sıra tabanlı oyunlarda oyuncular.
struct Players {
    p1: UserId,
    /// `None` = bot.
    p2: Option<UserId>,
}

impl Players {
    fn of(&self, piece: u8) -> Option<UserId> {
        if piece == P1 { Some(self.p1) } else { self.p2 }
    }
    fn name(&self, piece: u8) -> String {
        self.of(piece).map_or_else(|| "🤖 AxBot".to_owned(), |u| u.mention().to_string())
    }
}

pub(super) fn opponent(ctx: Context<'_>, rakip: Option<serenity::User>) -> Result<Option<UserId>, String> {
    match rakip {
        None => Ok(None),
        Some(u) if u.bot => Ok(None),
        Some(u) if u.id == ctx.author().id => Err("Kendinle oynayamazsın; rakip seçme, benimle oyna! 🤖".to_owned()),
        Some(u) => Ok(Some(u.id)),
    }
}

/// XOX (tic-tac-toe). Rakip seçmezsen botla oynarsın.
#[poise::command(slash_command, guild_only)]
async fn xox(
    ctx: Context<'_>,
    #[description = "Rakip (boşsa benimle oynarsın)"] rakip: Option<serenity::User>,
) -> Result<(), Error> {
    let p2 = match opponent(ctx, rakip) {
        Ok(p) => p,
        Err(m) => return reply_private(ctx, m).await,
    };
    let players = Players { p1: ctx.author().id, p2 };
    let mut board = [EMPTY; 9];
    let mut turn = P1;
    let id = ctx.id();

    let render = |board: &[u8; 9], disabled: bool| -> Vec<CreateActionRow> {
        (0..3)
            .map(|r| {
                CreateActionRow::Buttons(
                    (0..3)
                        .map(|c| {
                            let i = r * 3 + c;
                            let button = CreateButton::new(format!("xox:{id}:{i}")).disabled(disabled || board[i] != EMPTY);
                            match board[i] {
                                P1 => button.emoji('❌').style(ButtonStyle::Danger),
                                P2 => button.emoji('⭕').style(ButtonStyle::Primary),
                                _ => button.label("\u{2800}").style(ButtonStyle::Secondary),
                            }
                        })
                        .collect(),
                )
            })
            .collect()
    };
    let status = |turn: u8| format!("❌ {} vs ⭕ {}\nSıra: {}", players.name(P1), players.name(P2), players.name(turn));

    let reply = ctx
        .send(CreateReply::default().embed(game_embed("❌⭕ XOX", status(turn))).components(render(&board, false)))
        .await?;
    let message = reply.message().await?.id;

    let result = loop {
        let Some(press) = ComponentInteractionCollector::new(ctx.serenity_context())
            .message_id(message)
            .timeout(MOVE_TIMEOUT)
            .await
        else {
            break format!("⏰ {} 60 saniye içinde oynamadı; oyun bitti.", players.name(turn));
        };
        if Some(press.user.id) != players.of(turn) {
            let text = if press.user.id == players.p1 || Some(press.user.id) == players.p2 { "Sıra sende değil." } else { "Bu oyunda değilsin." };
            reject(ctx, &press, text).await;
            continue;
        }
        let Some(cell) = press.data.custom_id.rsplit(':').next().and_then(|s| s.parse::<usize>().ok()).filter(|i| *i < 9) else {
            continue;
        };
        if board[cell] != EMPTY {
            reject(ctx, &press, "Bu kare dolu.").await;
            continue;
        }
        board[cell] = turn;
        turn = boards::other(turn);
        // Botun hamlesi.
        if players.p2.is_none() && turn == P2 && boards::xox_winner(&board).is_none() && !boards::xox_full(&board) {
            if let Some(i) = boards::xox_bot_move(&board, P2, 25) {
                board[i] = P2;
            }
            turn = P1;
        }
        let finished = boards::xox_winner(&board).or_else(|| boards::xox_full(&board).then_some(EMPTY));
        let (text, done) = match finished {
            Some(EMPTY) => ("🤝 Berabere!".to_owned(), true),
            Some(w) => {
                let bonus = match players.of(w) {
                    Some(u) => reward(ctx, u, WIN_REWARD).await,
                    None => String::new(),
                };
                (format!("🏆 {} kazandı!{bonus}", players.name(w)), true)
            }
            None => (status(turn), false),
        };
        update(ctx, &press, game_embed("❌⭕ XOX", &text), render(&board, done)).await;
        if done {
            return Ok(());
        }
    };
    finish(ctx, &reply, message, CreateReply::default().embed(game_embed("❌⭕ XOX", result)).components(render(&board, true))).await
}

pub(super) fn game_embed(title: &str, description: impl Into<String>) -> CreateEmbed {
    CreateEmbed::new().title(title).description(description).colour(serenity::Colour::BLURPLE)
}

fn c4_text(grid: &Grid) -> String {
    let mut out = String::from("1️⃣2️⃣3️⃣4️⃣5️⃣6️⃣7️⃣\n");
    for row in grid {
        for cell in row {
            out.push_str(match *cell {
                P1 => "🔴",
                P2 => "🟡",
                _ => "⚫",
            });
        }
        out.push('\n');
    }
    out
}

/// 4'lü bağla. Rakip seçmezsen botla oynarsın.
#[poise::command(slash_command, guild_only, rename = "dört-bağla")]
async fn dort_bagla(
    ctx: Context<'_>,
    #[description = "Rakip (boşsa benimle oynarsın)"] rakip: Option<serenity::User>,
) -> Result<(), Error> {
    let p2 = match opponent(ctx, rakip) {
        Ok(p) => p,
        Err(m) => return reply_private(ctx, m).await,
    };
    let players = Players { p1: ctx.author().id, p2 };
    let mut grid: Grid = [[EMPTY; COLS]; ROWS];
    let mut turn = P1;
    let id = ctx.id();
    let buttons = |grid: &Grid, disabled: bool| -> Vec<CreateActionRow> {
        let make = |c: usize| {
            CreateButton::new(format!("c4:{id}:{c}"))
                .label((c + 1).to_string())
                .style(ButtonStyle::Secondary)
                .disabled(disabled || grid[0][c] != EMPTY)
        };
        vec![
            CreateActionRow::Buttons((0..4).map(make).collect()),
            CreateActionRow::Buttons((4..COLS).map(make).collect()),
        ]
    };
    let text = |grid: &Grid, line: &str| format!("🔴 {} vs 🟡 {}\n\n{}\n{line}", players.name(P1), players.name(P2), c4_text(grid));

    let reply = ctx
        .send(
            CreateReply::default()
                .embed(game_embed("🔴🟡 Dört Bağla", text(&grid, &format!("Sıra: {}", players.name(turn)))))
                .components(buttons(&grid, false)),
        )
        .await?;
    let message = reply.message().await?.id;

    let timeout_line = loop {
        let Some(press) = ComponentInteractionCollector::new(ctx.serenity_context())
            .message_id(message)
            .timeout(MOVE_TIMEOUT)
            .await
        else {
            break format!("⏰ {} 60 saniye içinde oynamadı; oyun bitti.", players.name(turn));
        };
        if Some(press.user.id) != players.of(turn) {
            let text = if press.user.id == players.p1 || Some(press.user.id) == players.p2 { "Sıra sende değil." } else { "Bu oyunda değilsin." };
            reject(ctx, &press, text).await;
            continue;
        }
        let Some(col) = press.data.custom_id.rsplit(':').next().and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        if boards::drop_piece(&mut grid, col, turn).is_none() {
            reject(ctx, &press, "Bu sütun dolu.").await;
            continue;
        }
        turn = boards::other(turn);
        if players.p2.is_none() && turn == P2 && boards::c4_winner(&grid).is_none() && !boards::c4_full(&grid) {
            if let Some(c) = boards::c4_bot_move(&grid, P2) {
                boards::drop_piece(&mut grid, c, P2);
            }
            turn = P1;
        }
        let (line, done) = match (boards::c4_winner(&grid), boards::c4_full(&grid)) {
            (Some(w), _) => {
                let bonus = match players.of(w) {
                    Some(u) => reward(ctx, u, WIN_REWARD).await,
                    None => String::new(),
                };
                (format!("🏆 {} kazandı!{bonus}", players.name(w)), true)
            }
            (None, true) => ("🤝 Berabere!".to_owned(), true),
            (None, false) => (format!("Sıra: {}", players.name(turn)), false),
        };
        update(ctx, &press, game_embed("🔴🟡 Dört Bağla", text(&grid, &line)), buttons(&grid, done)).await;
        if done {
            return Ok(());
        }
    };
    finish(ctx, &reply, message, CreateReply::default().embed(game_embed("🔴🟡 Dört Bağla", text(&grid, &timeout_line))).components(buttons(&grid, true))).await
}

/// Adam asmaca: kanaldaki herkes harf veya kelime yazarak tahmin eder.
#[poise::command(
    slash_command,
    guild_only,
    rename = "adam-asmaca",
    // Tahminler kanal mesajlarından okunur; bot kanalı göremiyorsa oyun hiç başlamaz.
    required_bot_permissions = "VIEW_CHANNEL | SEND_MESSAGES | READ_MESSAGE_HISTORY | ADD_REACTIONS"
)]
async fn adam_asmaca(ctx: Context<'_>) -> Result<(), Error> {
    let Some(_lock) = lock_channel(ctx).await? else {
        return Ok(());
    };
    let (category, words) = content::pick(content::WORDS).copied().unwrap_or(("Hayvan", &["kedi"]));
    let word = content::pick(words).copied().unwrap_or("kedi");
    let mut game = Hangman::new(word);
    let render = |game: &Hangman, line: &str| {
        let stage = content::HANGMAN_STAGES.get(game.wrong_count().min(MAX_WRONG)).copied().unwrap_or_default();
        let wrong = game.wrong_letters();
        let wrong = if wrong.is_empty() { "—".to_owned() } else { wrong };
        game_embed(
            "🪢 Adam Asmaca",
            format!(
                "{stage}\n**{}**\n\nKategori: **{category}** · Harf: **{}**\nYanlış: {wrong} ({}/{MAX_WRONG})\n\n{line}",
                game.masked(),
                word.chars().count(),
                game.wrong_count()
            ),
        )
    };
    let reply = ctx
        .send(CreateReply::default().embed(render(&game, "Bu kanala **bir harf** ya da **kelimenin tamamını** yaz!")))
        .await?;

    let word_len = word.chars().count();
    let mut stream = MessageCollector::new(ctx.serenity_context())
        .channel_id(ctx.channel_id())
        .filter(move |m| {
            let n = m.content.trim().chars().count();
            !m.author.bot && (n == 1 || n == word_len) && m.content.trim().chars().all(char::is_alphabetic)
        })
        .timeout(Duration::from_secs(15 * 60))
        .stream();

    let outcome = loop {
        let next = tokio::time::timeout(HANGMAN_IDLE, stream.next()).await;
        let Ok(Some(message)) = next else {
            break format!("⏰ Kimse tahmin yapmadı. Kelime **{}** idi.", game.word());
        };
        let result = game.guess(&message.content);
        let emoji = match result {
            Guess::Hit => Some('✅'),
            Guess::Miss => Some('❌'),
            Guess::AlreadyTried => Some('🔁'),
            Guess::Invalid => None,
        };
        if let Some(emoji) = emoji {
            let _ = message.react(ctx, ReactionType::Unicode(emoji.to_string())).await;
        }
        if game.is_won() {
            let bonus = reward(ctx, message.author.id, WIN_REWARD).await;
            break format!("🎉 {} bildi! Kelime **{}**.{bonus}", message.author.id.mention(), game.word());
        }
        if game.is_lost() {
            break format!("💀 Adam asıldı! Kelime **{}** idi.", game.word());
        }
        if matches!(result, Guess::Hit | Guess::Miss) {
            let _ = reply.edit(ctx, CreateReply::default().embed(render(&game, "Tahmin etmeye devam!"))).await;
        }
    };
    // Oyun mesajı silinmişse (Unknown Message) sonuç yeni mesajla duyurulur.
    if reply.edit(ctx, CreateReply::default().embed(render(&game, &outcome))).await.is_err() {
        ctx.channel_id().send_message(ctx, serenity::CreateMessage::new().embed(render(&game, &outcome))).await?;
    }
    Ok(())
}

/// Klip kanalında en çok klip paylaşanlar (AxT Capture ya da elle yüklenen videolar).
#[poise::command(slash_command, guild_only, rename = "klipler")]
async fn klipler(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let channel = data.settings.get::<crate::community::CommunitySettings>(&data.db, guild_id).await.ok().and_then(|s| s.clip_channel);
    let Some(channel) = channel else {
        return reply_private(ctx, "Bu sunucuda klip kanalı ayarlı değil (yöneticiler panelden açabilir).").await;
    };
    let board = crate::community::clip_board(&data.redis, guild_id, 10).await;
    let text = if board.is_empty() {
        format!("Henüz klip paylaşılmadı. <#{channel}> kanalına bir video yükle ya da AxT Capture'dan gönder!")
    } else {
        board.iter().enumerate().map(|(i, (owner, count))| format!("`#{}` {} — **{count}** klip", i + 1, crate::community::clip_label(owner))).collect::<Vec<_>>().join("\n")
    };
    ctx.send(CreateReply::default().embed(game_embed("🎬 Klip sıralaması", text)).allowed_mentions(serenity::CreateAllowedMentions::new())).await?;
    Ok(())
}

/// Müzik yarışmasında çalınan şarkılar: (sanatçı, şarkı).
const QUIZ_SONGS: &[(&str, &str)] = &[
    ("Tarkan", "Şımarık"),
    ("Tarkan", "Dudu"),
    ("Sezen Aksu", "Hadi Bakalım"),
    ("Barış Manço", "Gülpembe"),
    ("Barış Manço", "Dönence"),
    ("Cem Karaca", "Resimdeki Gözyaşları"),
    ("Sertab Erener", "Everyway That I Can"),
    ("Mor ve Ötesi", "Bir Derdim Var"),
    ("Duman", "Senden Daha Güzel"),
    ("Manga", "We Could Be The Same"),
    ("Athena", "For Real"),
    ("Teoman", "Paramparça"),
    ("Şebnem Ferah", "Sil Baştan"),
    ("Kenan Doğulu", "Çakkıdı"),
    ("Mustafa Sandal", "İsyankar"),
    ("Ajda Pekkan", "Bambaşka Biri"),
    ("Zeki Müren", "Gitme Sana Muhtacım"),
    ("Müslüm Gürses", "Nilüfer"),
    ("Sagopa Kajmer", "Galiba"),
    ("Ceza", "Holocaust"),
    ("Queen", "Bohemian Rhapsody"),
    ("Michael Jackson", "Billie Jean"),
    ("Nirvana", "Smells Like Teen Spirit"),
    ("Eminem", "Lose Yourself"),
    ("Adele", "Rolling in the Deep"),
    ("Coldplay", "Viva La Vida"),
    ("The Weeknd", "Blinding Lights"),
    ("Dua Lipa", "Levitating"),
    ("Imagine Dragons", "Believer"),
    ("Linkin Park", "In the End"),
    ("Daft Punk", "Get Lucky"),
    ("AC/DC", "Thunderstruck"),
    ("Metallica", "Enter Sandman"),
    ("Shakira", "Waka Waka"),
    ("Luis Fonsi", "Despacito"),
    ("Ed Sheeran", "Shape of You"),
    ("Billie Eilish", "Bad Guy"),
    ("a-ha", "Take On Me"),
    ("Survivor", "Eye of the Tiger"),
    ("Europe", "The Final Countdown"),
];
const QUIZ_ROUND: Duration = Duration::from_secs(30);
const QUIZ_REWARD: i64 = 150;

/// Tahmin karşılaştırması için: küçük harf, Türkçe harfler sadeleşir, yalnızca harf ve rakam kalır.
fn quiz_fold(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c {
            'İ' | 'I' | 'ı' => vec!['i'],
            'Ş' | 'ş' => vec!['s'],
            'Ç' | 'ç' => vec!['c'],
            'Ğ' | 'ğ' => vec!['g'],
            'Ö' | 'ö' => vec!['o'],
            'Ü' | 'ü' => vec!['u'],
            c => c.to_lowercase().collect(),
        })
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Tahmin doğru mu? Şarkının ya da sanatçının adını (yazım farklarına aldırmadan) içermesi yeterli.
fn quiz_match(guess: &str, artist: &str, title: &str) -> bool {
    let guess = quiz_fold(guess);
    [quiz_fold(title), quiz_fold(artist)].iter().any(|answer| answer.len() >= 3 && guess.contains(answer.as_str()))
}

/// Müzik yarışması: ses kanalında şarkı çalar, adını ya da sanatçısını ilk yazan puanı alır.
#[poise::command(slash_command, guild_only, rename = "müzik-yarışması", required_bot_permissions = "CONNECT | SPEAK")]
async fn muzik_yarismasi(
    ctx: Context<'_>,
    #[description = "Kaç şarkı çalınsın (varsayılan 5)"]
    #[min = 1]
    #[max = 10]
    tur: Option<usize>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let voice = ctx.guild().and_then(|g| g.voice_states.get(&ctx.author().id).and_then(|v| v.channel_id));
    let Some(voice) = voice else {
        return reply_private(ctx, "🔊 Önce bir ses kanalına gir; şarkıları orada çalacağım.").await;
    };
    if data.music.card_state(guild_id).await.is_some() {
        return reply_private(ctx, "Şu an müzik çalıyor. Yarışma için önce `/müzik durdur` ile müziği bitir.").await;
    }
    if data.music.settings(guild_id).autoplay {
        return reply_private(ctx, "Otomatik çalma açıkken yarışma yapılamaz (araya şarkı ekler). Önce `/müzik otomatik` ile kapat.").await;
    }
    let Some(_lock) = lock_channel(ctx).await? else {
        return Ok(());
    };
    let rounds = tur.unwrap_or(5);
    let mut order: Vec<usize> = (0..QUIZ_SONGS.len()).collect();
    crate::rand_util::shuffle(&mut order);
    ctx.send(CreateReply::default().embed(game_embed(
        "🎧 Müzik Yarışması",
        format!("**{rounds}** şarkı çalacağım. Her şarkıda **şarkının ya da sanatçının adını** ilk yazan puanı alır; şarkı başına 30 saniye var.\nSes kanalı: <#{voice}>"),
    )))
    .await?;

    let http = std::sync::Arc::clone(&ctx.serenity_context().http);
    // Duyurulardan biri gidemezse yarışma sürer; yoksa müzik açık kalır, puanlar da yanardı.
    let mut scores: HashMap<UserId, u32> = HashMap::new();
    let mut played = 0;
    for index in order {
        if played >= rounds {
            break;
        }
        let Some((artist, title)) = QUIZ_SONGS.get(index).copied() else { continue };
        // Bulunamayan şarkı atlanır, yerine sıradaki denenir.
        let Ok((input, info)) = data.music.resolve(&format!("{artist} {title} audio"), ctx.author().id, guild_id).await else {
            continue;
        };
        if let Err(e) = data.music.enqueue(std::sync::Arc::clone(&http), guild_id, voice, ctx.channel_id(), input, info).await {
            tracing::warn!(guild = %guild_id, error = ?e, "Müzik yarışması: şarkı çalınamadı");
            let _ = ctx.channel_id().say(&http, "⚠️ Ses kanalına bağlanamadım; yarışma bitti.").await;
            break;
        }
        played += 1;
        let _ = ctx.channel_id().say(&http, format!("🎵 **{played}. şarkı çalıyor…** Adını ya da sanatçısını yaz!")).await;

        let deadline = Instant::now() + QUIZ_ROUND;
        let mut winner = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let Some(guess) = MessageCollector::new(ctx.serenity_context()).channel_id(ctx.channel_id()).timeout(left).await else {
                break;
            };
            if !guess.author.bot && quiz_match(&guess.content, artist, title) {
                winner = Some(guess.author.id);
                break;
            }
        }
        // Çalan şarkı kesilir; olay dinleyicileri kilit beklemesin diye kilit hemen bırakılır.
        if let Some(call) = data.music.songbird().get(guild_id) {
            let queue = call.lock().await.queue().clone();
            let _ = queue.skip();
        }
        let text = match winner {
            Some(user) => {
                *scores.entry(user).or_default() += 1;
                format!("✅ <@{user}> bildi! **{artist} — {title}**")
            }
            None => format!("⌛ Bilen çıkmadı: **{artist} — {title}**"),
        };
        let _ = ctx.channel_id().send_message(&http, serenity::CreateMessage::new().content(text).allowed_mentions(serenity::CreateAllowedMentions::new())).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    data.music.stop_and_leave(guild_id).await;

    let mut ranking: Vec<(UserId, u32)> = scores.into_iter().collect();
    ranking.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut text = if ranking.is_empty() {
        "Kimse puan alamadı. 😅".to_owned()
    } else {
        ranking.iter().take(10).enumerate().map(|(i, (user, points))| format!("**{}.** <@{user}> — {points} puan", i + 1)).collect::<Vec<_>>().join("\n")
    };
    if let Some((champion, _)) = ranking.first() {
        text.push_str(&reward(ctx, *champion, QUIZ_REWARD).await);
    }
    ctx.channel_id()
        .send_message(&http, serenity::CreateMessage::new().embed(game_embed("🏁 Müzik Yarışması bitti", text)).allowed_mentions(serenity::CreateAllowedMentions::new()))
        .await?;
    Ok(())
}

/// Bilgi yarışması: 20 saniyede doğru cevabı seç (herkes katılabilir).
#[poise::command(slash_command, guild_only, rename = "bilgi-yarışması")]
async fn bilgi_yarismasi(ctx: Context<'_>) -> Result<(), Error> {
    let Some(_lock) = lock_channel(ctx).await? else {
        return Ok(());
    };
    let guild = ctx.guild_id().map_or(0, |g| g.get());
    let Some(question) = content::QUESTIONS.get(fresh(guild, "trivia", content::QUESTIONS.len(), 40)) else {
        return Ok(());
    };
    let mut order: Vec<usize> = (0..4).collect();
    crate::rand_util::shuffle(&mut order);
    let correct_slot = order.iter().position(|i| *i == 0).unwrap_or(0);
    let letters = ['A', 'B', 'C', 'D'];
    let id = ctx.id();
    let options: Vec<&str> = order.iter().map(|i| question.options.get(*i).copied().unwrap_or_default()).collect();
    let buttons = |reveal: bool| {
        vec![CreateActionRow::Buttons(
            (0..4)
                .map(|slot| {
                    let style = match (reveal, slot == correct_slot) {
                        (true, true) => ButtonStyle::Success,
                        (true, false) => ButtonStyle::Secondary,
                        _ => ButtonStyle::Primary,
                    };
                    CreateButton::new(format!("trivia:{id}:{slot}"))
                        .label(letters.get(slot).map(char::to_string).unwrap_or_default())
                        .style(style)
                        .disabled(reveal)
                })
                .collect(),
        )]
    };
    let listing = options
        .iter()
        .enumerate()
        .map(|(slot, text)| format!("**{}** · {text}", letters.get(slot).copied().unwrap_or('?')))
        .collect::<Vec<_>>()
        .join("\n");
    let deadline = Instant::now() + TRIVIA_TIME;
    let ends = serenity::Timestamp::now().unix_timestamp() + TRIVIA_TIME.as_secs() as i64;
    let embed = game_embed(&format!("🧠 Bilgi Yarışması · {}", question.category), format!("**{}**\n\n{listing}\n\n⏳ Bitiş: <t:{ends}:R>", question.text));
    let reply = ctx.send(CreateReply::default().embed(embed).components(buttons(false))).await?;
    let message = reply.message().await?.id;

    // Kullanıcı → (seçtiği şık, sıra)
    let mut answers: HashMap<UserId, usize> = HashMap::new();
    let mut correct_order: Vec<UserId> = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Some(press) = ComponentInteractionCollector::new(ctx.serenity_context())
            .message_id(message)
            .timeout(left)
            .await
        else {
            break;
        };
        if answers.contains_key(&press.user.id) {
            reject(ctx, &press, "Zaten cevap verdin.").await;
            continue;
        }
        let Some(slot) = press.data.custom_id.rsplit(':').next().and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        answers.insert(press.user.id, slot);
        if slot == correct_slot {
            correct_order.push(press.user.id);
        }
        reject(ctx, &press, &format!("Cevabın alındı: **{}**", letters.get(slot).copied().unwrap_or('?'))).await;
    }

    let right = options.get(correct_slot).copied().unwrap_or_default();
    let mut lines = vec![format!(
        "Doğru cevap: **{} · {right}**",
        letters.get(correct_slot).copied().unwrap_or('?')
    )];
    if correct_order.is_empty() {
        lines.push(format!("Kimse bilemedi. ({} kişi cevapladı)", answers.len()));
    } else {
        let mut winners = Vec::new();
        for (i, user) in correct_order.iter().enumerate() {
            let amount = if i == 0 { TRIVIA_REWARD * 2 } else { TRIVIA_REWARD };
            let bonus = reward(ctx, *user, amount).await;
            winners.push(format!("{}{} {}{bonus}", if i == 0 { "🥇 " } else { "• " }, user.mention(), if i == 0 { "(ilk bilen)" } else { "" }));
        }
        lines.push(format!("✅ Bilenler ({}/{}):\n{}", correct_order.len(), answers.len(), winners.join("\n")));
    }
    let embed = game_embed(&format!("🧠 Bilgi Yarışması · {}", question.category), format!("**{}**\n\n{listing}\n\n{}", question.text, lines.join("\n")));
    reply.edit(ctx, CreateReply::default().embed(embed).components(buttons(true))).await?;
    Ok(())
}

// ===================== /eğlence =====================

/// Küçük eğlenceler: 8top, zar, seç, doğruluk-cesaret, anket, etkileşim.
#[poise::command(
    slash_command,
    guild_only,
    rename = "eğlence",
    subcommands("sekiz_top", "zar", "sec", "dogruluk_cesaret", "anket", "klipler", "etkilesim", "super::teamup::sira", "super::teamup::geri_sayim", "super::teamup::bekleme_hatirlat"),
    subcommand_required,
    category = "Eğlence"
)]
pub async fn eglence(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum Gesture {
    #[name = "Sarıl"]
    Hug,
    #[name = "Okşa"]
    Pat,
    #[name = "Tokat at"]
    Slap,
    #[name = "Dürt"]
    Poke,
    #[name = "El salla"]
    Wave,
    #[name = "Beşlik çak"]
    HighFive,
    #[name = "Dans et"]
    Dance,
    #[name = "Kucakla"]
    Cuddle,
}

impl Gesture {
    /// (nekos.best uç noktası, cümle: {a} yapan, {b} hedef)
    fn spec(self) -> (&'static str, &'static str) {
        match self {
            Self::Hug => ("hug", "🤗 {a}, {b} kişisine sarıldı!"),
            Self::Pat => ("pat", "🫳 {a}, {b} kişisinin başını okşadı."),
            Self::Slap => ("slap", "👋 {a}, {b} kişisine tokat attı!"),
            Self::Poke => ("poke", "👉 {a}, {b} kişisini dürttü."),
            Self::Wave => ("wave", "👋 {a}, {b} kişisine el salladı."),
            Self::HighFive => ("highfive", "🙌 {a} ile {b} beşlik çaktı!"),
            Self::Dance => ("dance", "💃 {a}, {b} ile dans ediyor!"),
            Self::Cuddle => ("cuddle", "🫂 {a}, {b} kişisini kucakladı."),
        }
    }
}

/// Birine GIF'li etkileşim gönder (sarıl, okşa, tokat…).
#[poise::command(slash_command, guild_only, rename = "etkileşim", user_cooldown = 5)]
async fn etkilesim(
    ctx: Context<'_>,
    #[rename = "tür"]
    #[description = "Ne yapılsın"]
    kind: Gesture,
    #[rename = "üye"]
    #[description = "Kime"]
    member: serenity::User,
) -> Result<(), Error> {
    let (endpoint, sentence) = kind.spec();
    let text = sentence.replace("{a}", &ctx.author().mention().to_string()).replace("{b}", &member.mention().to_string());
    // Herkese açık, anahtarsız GIF servisi; ulaşılamazsa yalnız metin gider.
    let gif = async {
        let json: serde_json::Value = ctx.data().http_client.get(format!("https://nekos.best/api/v2/{endpoint}")).timeout(Duration::from_secs(8)).send().await?.error_for_status()?.json().await?;
        anyhow::Ok(json.pointer("/results/0/url").and_then(serde_json::Value::as_str).map(str::to_owned))
    }
    .await
    .ok()
    .flatten();
    let mut embed = CreateEmbed::new().description(text).colour(serenity::Colour::from_rgb(255, 160, 200));
    if let Some(url) = gif {
        embed = embed.image(url).footer(CreateEmbedFooter::new("GIF: nekos.best"));
    }
    ctx.send(CreateReply::default().embed(embed).allowed_mentions(serenity::CreateAllowedMentions::new().users(vec![member.id]))).await?;
    Ok(())
}

/// Sihirli 8 top'a bir evet/hayır sorusu sor.
#[poise::command(slash_command, guild_only, rename = "8top")]
async fn sekiz_top(
    ctx: Context<'_>,
    #[rename = "soru"]
    #[description = "Evet/hayır sorusu"]
    #[max_length = 200]
    question: String,
) -> Result<(), Error> {
    let (answer, verdict) = content::eight_ball();
    let (icon, colour) = match verdict {
        content::Verdict::Yes => ("🟢", serenity::Colour::from_rgb(87, 242, 135)),
        content::Verdict::Maybe => ("🟡", serenity::Colour::from_rgb(254, 231, 92)),
        content::Verdict::No => ("🔴", serenity::Colour::from_rgb(237, 66, 69)),
    };
    let embed = CreateEmbed::new()
        .title("🎱 Sihirli 8 Top")
        .description(format!("❓ **{question}**\n\n{icon} **{answer}**"))
        .colour(colour)
        .footer(CreateEmbedFooter::new(
            "Evet/hayır sorusu sor, 8 top rastgele cevaplasın. Sadece eğlence, ciddiye alma 😄",
        ));
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Zar at.
#[poise::command(slash_command, guild_only)]
async fn zar(
    ctx: Context<'_>,
    #[rename = "adet"]
    #[description = "Kaç zar (1-10, varsayılan 1)"]
    #[min = 1]
    #[max = 10]
    count: Option<u8>,
    #[rename = "yüz"]
    #[description = "Zarın yüz sayısı (2-100, varsayılan 6)"]
    #[min = 2]
    #[max = 100]
    sides: Option<u8>,
    #[rename = "ifade"]
    #[description = "Zar ifadesi (ör. 2d6+3, d20); verilirse adet ve yüz yok sayılır"]
    #[max_length = 20]
    expr: Option<String>,
) -> Result<(), Error> {
    if let Some(expr) = expr {
        let text = crate::proxy::roll_text(&expr).unwrap_or_else(|| "❌ Geçersiz ifade. Örnek: `2d6+3` (1-20 zar, 2-1000 yüz).".to_owned());
        ctx.say(text).await?;
        return Ok(());
    }
    let (count, sides) = (count.unwrap_or(1), sides.unwrap_or(6));
    let rolls: Vec<u64> = (0..count).map(|_| 1 + crate::rand_util::below(u64::from(sides))).collect();
    let total: u64 = rolls.iter().sum();
    let list = rolls.iter().map(|r| format!("**{r}**")).collect::<Vec<_>>().join(" + ");
    let text = if count > 1 { format!("{list} = **{total}**") } else { list };
    ctx.say(format!("🎲 {count}d{sides}: {text}")).await?;
    Ok(())
}

/// Seçenekler arasından rastgele seçer (virgülle ayır).
#[poise::command(slash_command, guild_only, rename = "seç")]
async fn sec(
    ctx: Context<'_>,
    #[rename = "seçenekler"]
    #[description = "Virgülle ayır (örn. pizza, döner, lahmacun)"]
    #[max_length = 500]
    options: String,
) -> Result<(), Error> {
    let list: Vec<&str> = options.split([',', '|']).map(str::trim).filter(|o| !o.is_empty()).collect();
    if list.len() < 2 {
        return reply_private(ctx, "En az iki seçenek yaz (virgülle ayır).").await;
    }
    let choice = content::pick(&list).copied().unwrap_or_default();
    ctx.say(format!("🤔 {} seçenek arasından seçimim: **{choice}**", list.len())).await?;
    Ok(())
}

pub const TOD_PREFIX: &str = "tod:";

fn tod_buttons() -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![
        CreateButton::new("tod:truth").label("Doğruluk").emoji('😇').style(ButtonStyle::Success),
        CreateButton::new("tod:dare").label("Cesaret").emoji('😈').style(ButtonStyle::Danger),
        CreateButton::new("tod:random").label("Rastgele").emoji('🎲').style(ButtonStyle::Primary),
    ]), CreateActionRow::Buttons(vec![
        CreateButton::new("tod:wyr").label("Hangisini seçerdin?").emoji('🤔').style(ButtonStyle::Secondary),
        CreateButton::new("tod:nhie").label("Hiç … yapmadım").emoji('🙊').style(ButtonStyle::Secondary),
        CreateButton::new("tod:para").label("Paranoya").emoji('🫣').style(ButtonStyle::Secondary),
    ])]
}

fn tod_embed(guild: u64, kind: &str, requester: UserId) -> CreateEmbed {
    let wyr;
    let (title, text, colour) = match kind {
        "wyr" => {
            let i = fresh(guild, "wyr", crate::engage::WOULD_YOU_RATHER.len(), 15);
            let (a, b) = crate::engage::WOULD_YOU_RATHER.get(i).copied().unwrap_or_default();
            wyr = format!("🅰️ {a}
🅱️ {b}");
            ("🤔 Hangisini seçerdin?", wyr.as_str(), serenity::Colour::from_rgb(88, 101, 242))
        }
        "nhie" => {
            let i = fresh(guild, "nhie", content::NEVER_HAVE_I.len(), 15);
            ("🙊 Hiç … yapmadım", content::NEVER_HAVE_I.get(i).copied().unwrap_or_default(), serenity::Colour::from_rgb(254, 231, 92))
        }
        "para" => {
            let i = fresh(guild, "para", content::PARANOIA.len(), 10);
            ("🫣 Paranoya", content::PARANOIA.get(i).copied().unwrap_or_default(), serenity::Colour::from_rgb(155, 89, 182))
        }
        "dare" => {
            let i = fresh(guild, "dare", content::DARES.len(), 20);
            ("😈 Cesaret", content::DARES.get(i).copied().unwrap_or_default(), serenity::Colour::from_rgb(237, 66, 69))
        }
        _ => {
            let i = fresh(guild, "truth", content::TRUTHS.len(), 20);
            ("😇 Doğruluk", content::TRUTHS.get(i).copied().unwrap_or_default(), serenity::Colour::from_rgb(87, 242, 135))
        }
    };
    CreateEmbed::new()
        .title(title)
        .description(format!("{}\n\n{text}", requester.mention()))
        .colour(colour)
        .footer(CreateEmbedFooter::new("Yeni soru için butonlara bas."))
}

/// Doğruluk mu cesaret mi?
#[poise::command(slash_command, guild_only, rename = "doğruluk-cesaret")]
async fn dogruluk_cesaret(ctx: Context<'_>) -> Result<(), Error> {
    let embed = game_embed("😇 Doğruluk mu 😈 Cesaret mi?", "Aşağıdan seç! Herkes butonlara basabilir.");
    ctx.send(CreateReply::default().embed(embed).components(tod_buttons())).await?;
    Ok(())
}

/// Doğruluk/cesaret butonları (bot yeniden başlasa da çalışır).
pub async fn handle_tod(ctx: &serenity::Context, press: &ComponentInteraction) -> anyhow::Result<()> {
    let kind = match press.data.custom_id.as_str() {
        "tod:truth" => "truth",
        "tod:dare" => "dare",
        "tod:wyr" => "wyr",
        "tod:nhie" => "nhie",
        "tod:para" => "para",
        _ => {
            if crate::rand_util::below(2) == 0 { "truth" } else { "dare" }
        }
    };
    press
        .create_response(
            ctx,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .embed(tod_embed(press.guild_id.map_or(0, |g| g.get()), kind, press.user.id))
                    .components(tod_buttons()),
            ),
        )
        .await?;
    Ok(())
}

/// Discord anketi oluşturur.
#[poise::command(slash_command, guild_only)]
async fn anket(
    ctx: Context<'_>,
    #[rename = "soru"]
    #[description = "Anket sorusu"]
    #[max_length = 300]
    question: String,
    #[rename = "seçenekler"]
    #[description = "Virgülle ayır (2-10 seçenek)"]
    #[max_length = 1000]
    options: String,
    #[rename = "süre"]
    #[description = "Örn. 5dk, 30dk, 1sa30dk, 2sa, 1g (sadece sayı = dakika; varsayılan 1g)"]
    #[max_length = 20]
    length: Option<String>,
) -> Result<(), Error> {
    let length = match length.as_deref().map(str::trim) {
        None | Some("") => Duration::from_secs(24 * 3600),
        // Birimsiz sayı dakika sayılır.
        Some(raw) if raw.chars().all(|c| c.is_ascii_digit()) => match raw.parse::<u64>() {
            Ok(m) if m > 0 => Duration::from_secs(m * 60),
            _ => return reply_private(ctx, "❌ Süre 0'dan büyük olmalı.").await,
        },
        Some(raw) => match crate::moderation::duration::parse(raw) {
            Ok(d) => d,
            Err(e) => return reply_private(ctx, format!("❌ Geçersiz süre: {e}. Örnek: `30dk`, `2sa`, `1g`.")).await,
        },
    };
    if length < Duration::from_secs(60) {
        return reply_private(ctx, "❌ Anket en az 1 dakika sürmeli.").await;
    }
    if length > NATIVE_POLL_MAX {
        return reply_private(ctx, "❌ Anket en fazla 32 gün sürebilir.").await;
    }
    let mut seen = HashSet::new();
    let list: Vec<String> = options
        .split([',', '|'])
        .map(|o| o.trim().chars().take(55).collect::<String>())
        .filter(|o| !o.is_empty() && seen.insert(o.to_lowercase()))
        .take(10)
        .collect();
    if list.len() < 2 {
        return reply_private(ctx, "En az iki farklı seçenek yaz (virgülle ayır).").await;
    }
    // Discord'un yerleşik anketi sadece tam saat kabul eder; dakikalı süreler için butonlu anket.
    if length.as_secs() % 3600 == 0 {
        let poll = CreatePoll::new()
            .question(question)
            .answers(list.into_iter().map(|o| CreatePollAnswer::new().text(o)).collect())
            .duration(length);
        // Komutun cevabı olarak gönderilir: botun kanala ayrıca yazma izni gerekmez.
        ctx.send(CreateReply::default().poll(poll)).await?;
        return Ok(());
    }
    if length > BUTTON_POLL_MAX {
        return reply_private(
            ctx,
            "❌ Dakikalı anketler en fazla 6 saat sürebilir. Daha uzun anket için tam saat yaz (örn. `8sa`, `1g`).",
        )
        .await;
    }
    button_poll(ctx, &question, &list, length).await
}

/// Discord anketlerinin en uzun süresi (32 gün).
const NATIVE_POLL_MAX: Duration = Duration::from_secs(32 * 24 * 3600);
/// Butonlu anket bellekte yürür; bot yeniden başlarsa sonuç kaybolmasın diye kısa tutulur.
const BUTTON_POLL_MAX: Duration = Duration::from_secs(6 * 3600);
const NUMBER_EMOJIS: [&str; 10] = ["1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣", "9️⃣", "🔟"];

/// Oy dağılımı çubukları: "1️⃣ Kedi ▰▰▰▱▱▱▱▱▱▱ %30 (3)"
fn poll_results(options: &[String], votes: &HashMap<UserId, usize>) -> String {
    let total = votes.len();
    options
        .iter()
        .enumerate()
        .map(|(i, option)| {
            let count = votes.values().filter(|v| **v == i).count();
            let percent = (count * 100).checked_div(total).unwrap_or(0);
            let filled = percent / 10;
            format!(
                "{} **{option}**\n{}{} %{percent} ({count})",
                NUMBER_EMOJIS.get(i).copied().unwrap_or("▫️"),
                "▰".repeat(filled),
                "▱".repeat(10 - filled)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Butonlu anket: her üye bir oy verir (başka şıkka basarak değiştirir, aynısına basarak geri alır).
async fn button_poll(ctx: Context<'_>, question: &str, options: &[String], length: Duration) -> Result<(), Error> {
    let id = ctx.id();
    let buttons = |disabled: bool| -> Vec<CreateActionRow> {
        options
            .chunks(5)
            .enumerate()
            .map(|(row, chunk)| {
                CreateActionRow::Buttons(
                    chunk
                        .iter()
                        .enumerate()
                        .map(|(j, option)| {
                            let i = row * 5 + j;
                            let label: String = option.chars().take(70).collect();
                            CreateButton::new(format!("poll:{id}:{i}"))
                                .label(label)
                                .emoji(ReactionType::Unicode(NUMBER_EMOJIS.get(i).copied().unwrap_or("▫️").to_owned()))
                                .style(ButtonStyle::Secondary)
                                .disabled(disabled)
                        })
                        .collect(),
                )
            })
            .collect()
    };
    let ends = serenity::Timestamp::now().unix_timestamp() + i64::try_from(length.as_secs())?;
    let render = |votes: &HashMap<UserId, usize>, footer: String| {
        CreateEmbed::new()
            .title(format!("📊 {question}"))
            .description(poll_results(options, votes))
            .colour(serenity::Colour::BLURPLE)
            .footer(CreateEmbedFooter::new(footer))
    };
    let open_footer = |n: usize| format!("{n} oy · Bitiş: {} · Oyunu değiştirmek için başka şıkka bas", crate::moderation::duration::format(length));

    let mut votes: HashMap<UserId, usize> = HashMap::new();
    let reply = ctx
        .send(
            CreateReply::default()
                .content(format!("⏳ Anket <t:{ends}:R> bitiyor."))
                .embed(render(&votes, open_footer(0)))
                .components(buttons(false)),
        )
        .await?;
    let message = reply.message().await?.id;
    let deadline = Instant::now() + length;

    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Some(press) = ComponentInteractionCollector::new(ctx.serenity_context())
            .message_id(message)
            .timeout(left)
            .await
        else {
            break;
        };
        let Some(choice) = press.data.custom_id.rsplit(':').next().and_then(|s| s.parse::<usize>().ok()).filter(|i| *i < options.len()) else {
            continue;
        };
        if votes.get(&press.user.id) == Some(&choice) {
            votes.remove(&press.user.id);
        } else {
            votes.insert(press.user.id, choice);
        }
        update(ctx, &press, render(&votes, open_footer(votes.len())), buttons(false)).await;
    }

    // Sonuç: en çok oy alan(lar).
    let counts: Vec<usize> = (0..options.len()).map(|i| votes.values().filter(|v| **v == i).count()).collect();
    let best = counts.iter().copied().max().unwrap_or(0);
    let summary = if best == 0 {
        "Kimse oy vermedi.".to_owned()
    } else {
        let winners: Vec<&str> = options
            .iter()
            .zip(&counts)
            .filter(|(_, c)| **c == best)
            .map(|(o, _)| o.as_str())
            .collect();
        if winners.len() == 1 {
            format!("🏆 Kazanan: **{}** ({best} oy)", winners.join(""))
        } else {
            format!("🤝 Berabere: **{}** ({best}'er oy)", winners.join("**, **"))
        }
    };
    let closed = CreateReply::default()
        .content(format!("✅ Anket bitti. {summary}"))
        .embed(render(&votes, format!("Toplam {} oy · Anket sona erdi", votes.len())))
        .components(buttons(true));
    finish(ctx, &reply, message, closed).await
}

// ===================== /hayvan =====================

/// Hayvan yakalama oyunu.
#[poise::command(
    slash_command,
    guild_only,
    subcommands(
        "hayvan_koleksiyon",
        "hayvan_siralama",
        "hayvan_liste",
        "hayvan_takas",
        "hayvan_duello",
        "hayvan_sat",
        "hayvan_pazar",
        "hayvan_al",
        "hayvan_ilan_kaldir",
        "hayvan_kanal"
    ),
    subcommand_required,
    category = "Eğlence"
)]
pub async fn hayvan(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Yakaladığın hayvanlar.
#[poise::command(slash_command, guild_only, rename = "koleksiyon")]
async fn hayvan_koleksiyon(
    ctx: Context<'_>,
    #[rename = "kullanıcı"]
    #[description = "Bakılacak üye (boşsa sen)"]
    user: Option<serenity::User>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let user = user.unwrap_or_else(|| ctx.author().clone());
    let caught: HashMap<String, i32> = animals::collection(&ctx.data().db, guild, user.id).await?.into_iter().collect();
    let total: i32 = caught.values().sum();
    let lines = ANIMALS
        .iter()
        .map(|a| match caught.get(a.id) {
            Some(n) => format!("{} **{}** ×{n} · _{}_", a.emoji, a.name, a.rarity.label()),
            None => format!("❔ ??? · _{}_", a.rarity.label()),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let embed = CreateEmbed::new()
        .title(format!("🐾 {} koleksiyonu", user.name))
        .description(lines)
        .colour(serenity::Colour::from_rgb(46, 204, 113))
        .footer(CreateEmbedFooter::new(format!("{}/{} tür · toplam {total} yakalama", caught.len(), ANIMALS.len())));
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// En çok tür toplayanlar.
#[poise::command(slash_command, guild_only, rename = "sıralama")]
async fn hayvan_siralama(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let top = animals::leaderboard(&ctx.data().db, guild, 10).await?;
    let description = if top.is_empty() {
        "Henüz kimse hayvan yakalamadı. 🐾".to_owned()
    } else {
        top.iter()
            .enumerate()
            .map(|(i, (u, total, unique))| {
                let medal = ["🥇", "🥈", "🥉"].get(i).map_or_else(|| format!("`#{}`", i + 1), |m| (*m).to_owned());
                format!("{medal} {} — **{unique}/{}** tür · {total} yakalama", u.mention(), ANIMALS.len())
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    ctx.send(CreateReply::default().embed(game_embed("🐾 Hayvan sıralaması", description))).await?;
    Ok(())
}

/// Tüm hayvanlar ve nadirlikleri.
#[poise::command(slash_command, guild_only, rename = "liste")]
async fn hayvan_liste(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let lines = ANIMALS
        .iter()
        .map(|a| {
            let season = if a.season.is_some() { format!(" · 📅 {}", a.season_label()) } else { String::new() };
            format!("{} **{}** · _{}_ · {}{season}", a.emoji, a.name, a.rarity.label(), economy::cash(guild_id, a.rarity.reward()))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let embed = game_embed("📖 Hayvan ansiklopedisi", lines).footer(CreateEmbedFooter::new(format!(
        "Yaygın %60 · Nadir %25 · Epik %11 · Efsanevi %4 · Sezonluk %{} (yalnızca kendi aylarında)",
        content::SEASONAL_CHANCE
    )));
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Komutu kullananın koleksiyonundaki hayvanlar.
async fn autocomplete_mine(ctx: Context<'_>, partial: &str) -> Vec<String> {
    let Some(guild) = ctx.guild_id() else {
        return Vec::new();
    };
    let owned = animals::collection(&ctx.data().db, guild, ctx.author().id).await.unwrap_or_default();
    let key = crate::games::hangman::tr_lower(partial);
    owned
        .iter()
        .filter_map(|(id, _)| content::find_animal(id))
        .filter(|a| crate::games::hangman::tr_lower(a.name).contains(&key))
        .map(|a| a.name.to_owned())
        .take(25)
        .collect()
}

async fn autocomplete_any(_ctx: Context<'_>, partial: &str) -> Vec<String> {
    let key = crate::games::hangman::tr_lower(partial);
    ANIMALS.iter().filter(|a| crate::games::hangman::tr_lower(a.name).contains(&key)).map(|a| a.name.to_owned()).take(25).collect()
}

fn named_animal(input: &str) -> Result<&'static content::Animal, String> {
    content::find_animal(input).ok_or_else(|| format!("“{input}” diye bir hayvan yok. `/hayvan liste` ile bakabilirsin."))
}

async fn owns(ctx: Context<'_>, guild: serenity::GuildId, animal: &content::Animal) -> Result<bool, Error> {
    Ok(animals::collection(&ctx.data().db, guild, ctx.author().id).await?.iter().any(|(id, _)| id == animal.id))
}

/// Teklif mesajı: yalnızca hedef üye etiketlenir, Kabul / Reddet düğmeleriyle.
async fn send_offer(ctx: Context<'_>, offer: animals::Offer, text: String) -> Result<(), Error> {
    let target = match &offer {
        animals::Offer::Trade { to, .. } | animals::Offer::Duel { to, .. } => *to,
    };
    let id = ctx.data().animals.offer(offer);
    let buttons = vec![
        CreateButton::new(format!("{}offer:{id}:ok", animals::PREFIX)).label("Kabul").style(ButtonStyle::Success),
        CreateButton::new(format!("{}offer:{id}:no", animals::PREFIX)).label("Reddet").style(ButtonStyle::Danger),
    ];
    ctx.send(
        CreateReply::default()
            .content(format!("{text}\n-# 10 dakika içinde cevaplanmazsa geçersiz olur."))
            .components(vec![CreateActionRow::Buttons(buttons)])
            .allowed_mentions(serenity::CreateAllowedMentions::new().users(vec![target])),
    )
    .await?;
    Ok(())
}

/// Hayvanını bir üyeyle takas eder ya da ona hediye eder.
#[poise::command(slash_command, guild_only, rename = "takas")]
async fn hayvan_takas(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Takas yapacağın üye"]
    member: serenity::User,
    #[description = "Vereceğin hayvan"]
    #[autocomplete = "autocomplete_mine"]
    ver: String,
    #[description = "Karşılığında istediğin hayvan (boşsa hediye)"]
    #[autocomplete = "autocomplete_any"]
    al: Option<String>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if member.id == ctx.author().id || member.bot {
        return reply_private(ctx, "Kendinle ya da bir botla takas yapamazsın.").await;
    }
    let give = match named_animal(&ver) {
        Ok(a) => a,
        Err(e) => return reply_private(ctx, e).await,
    };
    let want = match al.as_deref().map(named_animal).transpose() {
        Ok(a) => a,
        Err(e) => return reply_private(ctx, e).await,
    };
    if !owns(ctx, guild, give).await? {
        return reply_private(ctx, format!("Koleksiyonunda {} {} yok.", give.emoji, give.name)).await;
    }
    let text = match want {
        Some(w) => format!(
            "🤝 {}, {} sana {} **{}** veriyor; karşılığında senin {} **{}** hayvanını istiyor.",
            member.mention(), ctx.author().mention(), give.emoji, give.name, w.emoji, w.name
        ),
        None => format!("🎁 {}, {} sana {} **{}** hediye etmek istiyor.", member.mention(), ctx.author().mention(), give.emoji, give.name),
    };
    send_offer(ctx, animals::Offer::Trade { from: ctx.author().id, to: member.id, give, want }, text).await
}

/// Hayvanınla bir üyeye meydan okur; kazanan bahsi alır.
#[poise::command(slash_command, guild_only, rename = "düello")]
async fn hayvan_duello(
    ctx: Context<'_>,
    #[description = "Meydan okuyacağın üye"] rakip: serenity::User,
    #[description = "Düelloya sokacağın hayvan"]
    #[autocomplete = "autocomplete_mine"]
    hayvan: String,
    #[description = "İkinizin de koyacağı para (boşsa bahissiz)"]
    #[min = 1]
    #[max = 1_000_000]
    bahis: Option<i64>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if rakip.id == ctx.author().id || rakip.bot {
        return reply_private(ctx, "Kendinle ya da bir botla düello yapamazsın.").await;
    }
    let animal = match named_animal(&hayvan) {
        Ok(a) => a,
        Err(e) => return reply_private(ctx, e).await,
    };
    if !owns(ctx, guild, animal).await? {
        return reply_private(ctx, format!("Koleksiyonunda {} {} yok.", animal.emoji, animal.name)).await;
    }
    let bet = bahis.unwrap_or(0);
    if bet > 0 && economy::account(&ctx.data().db, guild, ctx.author().id).await?.wallet < bet {
        return reply_private(ctx, "Cüzdanında bu bahse yetecek para yok.").await;
    }
    let stake = if bet > 0 { format!(" Bahis: **{}** (kazanan ikisini de alır).", economy::cash(guild, bet)) } else { String::new() };
    let text = format!(
        "⚔️ {}, {} seni {} **{}** ile düelloya çağırıyor!{stake}\nKabul edersen en güçlü hayvanınla girersin; güç = nadirlik + zar.",
        rakip.mention(), ctx.author().mention(), animal.emoji, animal.name
    );
    send_offer(ctx, animals::Offer::Duel { from: ctx.author().id, to: rakip.id, animal, bet }, text).await
}

/// Hayvanını sunucu pazarında satışa koyar.
#[poise::command(slash_command, guild_only, rename = "sat")]
async fn hayvan_sat(
    ctx: Context<'_>,
    #[description = "Satacağın hayvan"]
    #[autocomplete = "autocomplete_mine"]
    hayvan: String,
    #[description = "Fiyat"]
    #[min = 1]
    #[max = 1_000_000]
    fiyat: i64,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let animal = match named_animal(&hayvan) {
        Ok(a) => a,
        Err(e) => return reply_private(ctx, e).await,
    };
    match animals::sell(&ctx.data().db, guild, ctx.author().id, animal, fiyat).await? {
        animals::Sell::Listed(id) => {
            ctx.say(format!(
                "🏷️ {} **{}** pazarda: **{}** · ilan `#{id}`. Alan olursa para cüzdanına gelir; `/hayvan ilan-kaldır numara:{id}` ile geri alabilirsin.",
                animal.emoji, animal.name, economy::cash(guild, fiyat)
            ))
            .await?;
            Ok(())
        }
        animals::Sell::NotOwned => reply_private(ctx, format!("Koleksiyonunda {} {} yok.", animal.emoji, animal.name)).await,
        animals::Sell::TooMany => reply_private(ctx, format!("En fazla {} açık ilanın olabilir.", animals::MAX_LISTINGS)).await,
    }
}

/// Sunucu pazarındaki ilanlar (en ucuzdan).
#[poise::command(slash_command, guild_only, rename = "pazar")]
async fn hayvan_pazar(ctx: Context<'_>) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let listings = animals::market(&ctx.data().db, guild, 20).await?;
    let description = if listings.is_empty() {
        "Pazarda ilan yok. `/hayvan sat` ile ilk ilanı sen ver.".to_owned()
    } else {
        listings
            .iter()
            .map(|l| format!("`#{}` {} **{}** · _{}_ — **{}** · {}", l.id, l.animal.emoji, l.animal.name, l.animal.rarity.label(), economy::cash(guild, l.price), l.seller.mention()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let embed = game_embed("🛒 Hayvan pazarı", description).footer(CreateEmbedFooter::new("Satın almak için: /hayvan al numara:<ilan>"));
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Pazardaki bir ilanı satın alır.
#[poise::command(slash_command, guild_only, rename = "al")]
async fn hayvan_al(ctx: Context<'_>, #[description = "İlan numarası (/hayvan pazar)"] #[min = 1] numara: i64) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    match animals::buy(&ctx.data().db, guild, ctx.author().id, numara).await? {
        animals::Buy::Bought(l) => {
            ctx.send(
                CreateReply::default()
                    .content(format!(
                        "✅ {} {} **{}** hayvanını {} karşılığında satın aldı.",
                        ctx.author().mention(), l.seller.mention(), format_args!("{} {}", l.animal.emoji, l.animal.name), economy::cash(guild, l.price)
                    ))
                    .allowed_mentions(serenity::CreateAllowedMentions::new().users(vec![l.seller])),
            )
            .await?;
            Ok(())
        }
        animals::Buy::NotFound => reply_private(ctx, "Bu numarada bir ilan yok (satılmış ya da kaldırılmış olabilir).").await,
        animals::Buy::Own => reply_private(ctx, "Kendi ilanını alamazsın; `/hayvan ilan-kaldır` ile geri alabilirsin.").await,
        animals::Buy::Poor(price) => reply_private(ctx, format!("Cüzdanında yeterli para yok ({} gerekli).", economy::cash(guild, price))).await,
    }
}

/// Kendi ilanını kaldırır; hayvan koleksiyonuna döner.
#[poise::command(slash_command, guild_only, rename = "ilan-kaldır")]
async fn hayvan_ilan_kaldir(ctx: Context<'_>, #[description = "İlan numarası"] #[min = 1] numara: i64) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    match animals::unlist(&ctx.data().db, guild, ctx.author().id, numara).await? {
        Some(a) => reply_private(ctx, format!("🗑️ İlan kaldırıldı; {} {} koleksiyonuna döndü.", a.emoji, a.name)).await,
        None => reply_private(ctx, "Bu numarada senin bir ilanın yok.").await,
    }
}

/// Hayvanların belireceği kanalı ayarlar (boşsa oyun kapanır).
#[poise::command(slash_command, guild_only, rename = "kanal", required_permissions = "MANAGE_GUILD")]
async fn hayvan_kanal(
    ctx: Context<'_>,
    #[description = "Hayvanların belireceği sohbet kanalı"]
    #[channel_types("Text")]
    kanal: Option<serenity::GuildChannel>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    data.guild_configs
        .set(&data.db, guild, Setting::AnimalChannel(kanal.as_ref().map(|c| c.id)))
        .await?;
    let text = match &kanal {
        Some(c) => format!(
            "🐾 Hayvanlar {} kanalında belirecek (her 10-20 mesajda bir). Butona ilk basan yakalar ve para kazanır!",
            c.id.mention()
        ),
        None => "Hayvan yakalama oyunu kapatıldı.".to_owned(),
    };
    reply_private(ctx, text).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_bars_show_percentages() {
        let options = vec!["Kedi".to_owned(), "Köpek".to_owned()];
        let mut votes = HashMap::new();
        votes.insert(UserId::new(1), 0);
        votes.insert(UserId::new(2), 0);
        votes.insert(UserId::new(3), 1);
        votes.insert(UserId::new(4), 0);
        let text = poll_results(&options, &votes);
        assert!(text.contains("▰▰▰▰▰▰▰▱▱▱ %75 (3)"), "{text}");
        assert!(text.contains("▰▰▱▱▱▱▱▱▱▱ %25 (1)"), "{text}");
        assert!(poll_results(&options, &HashMap::new()).contains("%0 (0)"));
    }
}
