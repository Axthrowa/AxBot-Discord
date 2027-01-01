//! Zamanlı topluluk etkileşimi: günün sorusu / "hangisini seçerdin?", haftalık sunucu özeti,
//! DISBOARD öne çıkarma hatırlatıcısı, "haftanın üyesi" rolü, teşekkürle itibar ve başka botların
//! bekleme sürelerini okuyan hatırlatıcı.
//!
//! Ayarlar `CommunitySettings` içinde (bellekte önbellekli). Günlük / haftalık gönderimler Redis `SET NX`
//! ile bir kez yapılır; saatler Türkiye saatidir (UTC+3), sezon duyurularıyla aynı.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use dashmap::DashSet;

use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAllowedMentions, CreateEmbed, CreateMessage, CreatePoll, CreatePollAnswer, CreateThread, GuildId, Mentionable, Message,
    RoleId, UserId,
};
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use tracing::{info, warn};

use crate::cache::first_time;
use crate::community::CommunitySettings;
use crate::data::Data;
use crate::db::snowflake;

/// DISBOARD botunun kimliği.
pub const DISBOARD_ID: u64 = 302_050_872_383_242_240;
/// DISBOARD iki saatte bir öne çıkarmaya izin verir.
pub const BUMP_COOLDOWN_SECS: i64 = 2 * 3600;
pub const MAX_BUMP_REWARD: u32 = 100_000;
pub const MAX_CUSTOM_QUESTIONS: usize = 100;
pub const MAX_QUESTION_LEN: usize = 300;
/// Soru saati verilmemişse öğlen.
pub const DEFAULT_QOTD_HOUR: u8 = 12;
const TZ_OFFSET_SECS: i64 = crate::tz::TURKEY_OFFSET_SECS;

pub const QUESTIONS: &[&str] = &[
    "Hayatında en çok etkisini hissettiğin öğretmen kimdi ve neden?",
    "Bir yıl boyunca tek bir şehirde yaşamak zorunda olsan hangisini seçerdin?",
    "Son zamanlarda öğrendiğin en ilginç bilgi ne?",
    "Çocukken büyüyünce ne olmak istiyordun?",
    "Bir günlüğüne herhangi bir mesleği deneyebilseydin hangisini seçerdin?",
    "Tekrar tekrar izleyebileceğin film ya da dizi hangisi?",
    "En sevdiğin ev yemeği ne ve kim en iyi yapıyor?",
    "Hiç beklemediğin hâlde çok sevdiğin bir oyun oldu mu?",
    "Bir süper gücün olsaydı ne olurdu ve onu nasıl kullanırdın?",
    "Bu yıl kendine koyduğun bir hedef var mı?",
    "Seni en çok güldüren anı hangisi?",
    "Hangi alışkanlığını değiştirmek isterdin?",
    "Gitmek istediğin ama henüz gidemediğin bir yer var mı?",
    "Bir kitabı ya da oyunu herkese okutabilseydin / oynatabilseydin hangisi olurdu?",
    "En verimli olduğun saatler hangileri: sabah mı, gece mi?",
    "Hayatını kolaylaştıran küçük bir ipucu paylaşır mısın?",
    "Sunucuda en çok hangi kanalda vakit geçiriyorsun?",
    "Bir hobiye bugün başlayacak olsan hangisini seçerdin?",
    "Dinlemekten hiç sıkılmadığın şarkı hangisi?",
    "Zaman makinesiyle bir güne gidebilseydin hangi güne giderdin?",
    "En son kimin için bir iyilik yaptın ya da kim senin için yaptı?",
    "Sabah ilk iş ne yaparsın?",
    "Ömür boyu tek bir tatlı yiyebilecek olsan hangisi olurdu?",
    "Bir uygulamayı silmek zorunda olsan ilk hangisini silerdin?",
    "Yeni bir dil öğrenecek olsan hangisini seçerdin?",
    "En unutulmaz tatilin hangisiydi?",
    "Hayatta seni en çok ne motive ediyor?",
    "Bir hafta boyunca internet olmasaydı ne yapardın?",
    "En sevdiğin mevsim hangisi ve neden?",
    "Bir arkadaşına bugün söylemek istediğin güzel bir şey var mı?",
];

pub const WOULD_YOU_RATHER: &[(&str, &str)] = &[
    ("Hiç uyumadan yaşamak", "Hiç yemek yemeden yaşamak"),
    ("Geçmişe gitmek", "Geleceğe gitmek"),
    ("Her dili konuşabilmek", "Her enstrümanı çalabilmek"),
    ("Denizde tatil", "Dağda tatil"),
    ("Bir yıl internetsiz", "Bir yıl müziksiz"),
    ("Görünmez olmak", "Uçabilmek"),
    ("Hep yaz", "Hep kış"),
    ("Kalabalık bir parti", "Evde sakin bir film gecesi"),
    ("Kedi", "Köpek"),
    ("Çay", "Kahve"),
    ("Erken kalkmak", "Geç yatmak"),
    ("Çok zengin ama yalnız", "Orta hâlli ama arkadaş dolu"),
    ("Sadece tek oyunculu oyunlar", "Sadece çok oyunculu oyunlar"),
    ("Hiç film izlememek", "Hiç dizi izlememek"),
    ("Düşünce okuyabilmek", "Geleceği görebilmek"),
    ("Şehir merkezinde küçük bir ev", "Doğada büyük bir ev"),
    ("Pizza", "Hamburger"),
    ("Kitabı okumak", "Filmini izlemek"),
    ("Her zaman 10 dakika erken", "Her zaman 10 dakika geç"),
    ("Tatlı", "Tuzlu"),
    ("Uzayda bir gün", "Okyanusun dibinde bir gün"),
    ("Bir hayvanla konuşabilmek", "Bütün dilleri konuşabilmek"),
    ("Kumanda ile oyun", "Klavye fare ile oyun"),
    ("Sabah sporu", "Akşam sporu"),
    ("Her gün aynı yemek", "Her gün aynı kıyafet"),
];

/// Günün sorusu türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionMode {
    Question,
    WouldYouRather,
    Mixed,
}

impl QuestionMode {
    pub const ALL: [Self; 3] = [Self::Question, Self::WouldYouRather, Self::Mixed];

    pub fn key(self) -> &'static str {
        match self {
            Self::Question => "soru",
            Self::WouldYouRather => "hangisi",
            Self::Mixed => "karisik",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Question => "Günün sorusu",
            Self::WouldYouRather => "Hangisini seçerdin? (anket)",
            Self::Mixed => "Karışık (gün aşırı)",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL.into_iter().find(|m| m.key() == key).unwrap_or(Self::Question)
    }
}

/// Bugün ne sorulacak? Gün numarasına göre sırayla döner (liste bitmeden tekrar etmez).
#[derive(Debug, PartialEq, Eq)]
pub enum Daily {
    Question(String),
    WouldYouRather(&'static str, &'static str),
}

pub fn pick_daily(mode: QuestionMode, day: i64, custom: &[String]) -> Daily {
    let use_wyr = match mode {
        QuestionMode::Question => false,
        QuestionMode::WouldYouRather => true,
        QuestionMode::Mixed => day.rem_euclid(2) == 1,
    };
    if use_wyr {
        let index = usize::try_from(day.rem_euclid(i64::try_from(WOULD_YOU_RATHER.len()).unwrap_or(1))).unwrap_or(0);
        let (a, b) = WOULD_YOU_RATHER.get(index).copied().unwrap_or(("Evet", "Hayır"));
        return Daily::WouldYouRather(a, b);
    }
    // Sunucunun kendi soruları hazır listenin önüne geçer.
    let pool: Vec<&str> = custom.iter().map(String::as_str).filter(|q| !q.trim().is_empty()).chain(QUESTIONS.iter().copied()).collect();
    let len = i64::try_from(pool.len().max(1)).unwrap_or(1);
    let index = usize::try_from(day.rem_euclid(len)).unwrap_or(0);
    Daily::Question(pool.get(index).copied().unwrap_or("Bugün nasılsın?").to_owned())
}

/// Panelden girilen soru listesi: satır başına bir soru.
pub fn parse_questions(text: &str) -> Result<Vec<String>, &'static str> {
    let list: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
    if list.len() > MAX_CUSTOM_QUESTIONS || list.iter().any(|q| q.chars().count() > MAX_QUESTION_LEN) {
        return Err("metin");
    }
    Ok(list)
}

/// Türkiye saatiyle gün numarası ve saat.
fn local_day_hour(now: i64) -> (i64, u8) {
    let local = now + TZ_OFFSET_SECS;
    (local.div_euclid(86_400), u8::try_from(local.rem_euclid(86_400) / 3600).unwrap_or(0))
}

/// Günün sorusu ve haftalık özet döngüsü.
pub fn spawn(ctx: serenity::Context, db: PgPool, redis: ConnectionManager, settings: crate::settings::PluginSettings, ai: Arc<crate::ai::Ai>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(5 * 60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            crate::supervise::round("topluluk zamanlayıcıları", Duration::from_secs(300), async {
                let now = serenity::Timestamp::now().unix_timestamp();
                let (day, hour) = local_day_hour(now);
                for guild_id in ctx.cache.guilds() {
                    let Ok(current) = settings.get::<CommunitySettings>(&db, guild_id).await else { continue };
                    if let Some(channel) = current.qotd_channel.filter(|c| *c != 0).map(ChannelId::new) {
                        let due = hour >= current.qotd_hour.unwrap_or(DEFAULT_QOTD_HOUR);
                        let mark = format!("gunun-sorusu:{guild_id}:{day}");
                        if due && first_time(&redis, &mark, 2 * 86_400).await {
                            if let Err(e) = post_daily(&ctx, channel, &current, day).await {
                                warn!(guild = %guild_id, error = ?e, "Günün sorusu gönderilemedi");
                                retry_unless_refused(&redis, &mark, &e).await;
                            }
                        }
                    }
                    if let Some(channel) = current.recap_channel.filter(|c| *c != 0).map(ChannelId::new) {
                        let week_start = crate::community::period_start(crate::leveling::Period::Week, now);
                        // Pazartesi ilk 3 gün içinde; bot uzun süre kapalı kaldıysa eski hafta yazılmaz.
                        let mark = format!("haftalik-ozet:{guild_id}:{week_start}");
                        if now - week_start < 3 * 86_400 && first_time(&redis, &mark, 10 * 86_400).await {
                            let ai = current.recap_ai.then_some(ai.as_ref());
                            if let Err(e) = post_recap(&ctx, &db, &redis, guild_id, channel, week_start, ai).await {
                                warn!(guild = %guild_id, error = ?e, "Haftalık özet gönderilemedi");
                                retry_unless_refused(&redis, &mark, &e).await;
                            }
                        }
                    }
                }
            })
            .await;
        }
    });
}

/// Geçici hatada (ağ, veritabanı) işaret silinir, sonraki tur yeniden dener. Discord reddettiyse ısrar edilmez.
pub async fn retry_unless_refused(redis: &ConnectionManager, mark: &str, error: &anyhow::Error) {
    if !error.downcast_ref::<serenity::Error>().is_some_and(crate::net::refused) {
        crate::cache::forget(redis, mark).await;
    }
}

async fn post_daily(ctx: &serenity::Context, channel: ChannelId, settings: &CommunitySettings, day: i64) -> anyhow::Result<()> {
    let date = chrono::DateTime::from_timestamp(day * 86_400, 0).map_or_else(String::new, |d| d.format("%d.%m").to_string());
    let mode = QuestionMode::from_key(&settings.qotd_mode);
    let message = match pick_daily(mode, day, &settings.qotd_questions) {
        Daily::Question(question) => CreateMessage::new().embed(
            CreateEmbed::new().title("💬 Günün sorusu").description(question).colour(serenity::Colour::BLURPLE).footer(serenity::CreateEmbedFooter::new(date.clone())),
        ),
        Daily::WouldYouRather(a, b) => CreateMessage::new()
            .content("🤔 **Hangisini seçerdin?**")
            .poll(CreatePoll::new().question("Hangisini seçerdin?").answers(vec![CreatePollAnswer::new().text(a), CreatePollAnswer::new().text(b)]).duration(Duration::from_secs(24 * 3600))),
    };
    let sent = channel.send_message(&ctx.http, message).await?;
    if settings.qotd_thread {
        let thread = CreateThread::new(format!("Günün sorusu · {date}")).auto_archive_duration(serenity::AutoArchiveDuration::OneDay);
        if let Err(e) = channel.create_thread_from_message(&ctx.http, sent.id, thread).await {
            warn!(channel = %channel, error = %e, "Günün sorusu için alt başlık açılamadı");
        }
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct RecapTotals {
    messages: Option<i64>,
    voice_seconds: Option<i64>,
    joined: Option<i64>,
    left: Option<i64>,
}

/// Biten haftanın özeti: mesaj, ses, giriş / çıkış, en aktif kanallar ve üyeler.
async fn post_recap(ctx: &serenity::Context, db: &PgPool, redis: &ConnectionManager, guild_id: GuildId, channel: ChannelId, week_start: i64, ai: Option<&crate::ai::Ai>) -> anyhow::Result<()> {
    let to = chrono::DateTime::from_timestamp(week_start + TZ_OFFSET_SECS, 0).map(|d| d.date_naive()).ok_or_else(|| anyhow::anyhow!("tarih"))?;
    let from = to - chrono::Duration::days(7);
    let g = snowflake(guild_id.get())?;
    // Haftanın son dakikaları hâlâ Redis'te bekliyor olabilir.
    crate::analytics::flush(db, redis).await?;
    let totals: RecapTotals = sqlx::query_as(
        "SELECT SUM(messages_count)::BIGINT AS messages, SUM(voice_seconds)::BIGINT AS voice_seconds,
                SUM(members_joined)::BIGINT AS joined, SUM(members_left)::BIGINT AS left
         FROM server_daily_stats WHERE guild_id = $1 AND stat_date >= $2 AND stat_date < $3",
    )
    .bind(g)
    .bind(from)
    .bind(to)
    .fetch_one(db)
    .await?;
    let messages = totals.messages.unwrap_or(0);
    if messages == 0 && totals.joined.unwrap_or(0) == 0 {
        return Ok(()); // Sessiz hafta: boş özet yazılmaz.
    }
    let channels: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT channel_id, SUM(messages_count)::BIGINT AS n FROM channel_daily_stats
         WHERE guild_id = $1 AND stat_date >= $2 AND stat_date < $3 AND NOT is_voice
         GROUP BY channel_id ORDER BY n DESC LIMIT 3",
    )
    .bind(g)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?;
    let members: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT user_id, SUM(messages_count)::BIGINT AS n FROM member_daily_stats
         WHERE guild_id = $1 AND stat_date >= $2 AND stat_date < $3
         GROUP BY user_id ORDER BY n DESC LIMIT 3",
    )
    .bind(g)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?;
    // En çok tepki alanlar: ⭐ panosuna düşen mesajlar (mesaj kimliği zamanı taşır).
    let starred: Vec<(i64, i64, i32)> = sqlx::query_as(
        "SELECT channel_id, message_id, stars FROM starboard_posts
         WHERE guild_id = $1 AND message_id >= $2 AND message_id < $3 ORDER BY stars DESC LIMIT 3",
    )
    .bind(g)
    .bind(snowflake_at(week_start - 7 * 86_400))
    .bind(snowflake_at(week_start))
    .fetch_all(db)
    .await?;
    let medal = |i: usize| ["🥇", "🥈", "🥉"].get(i).copied().unwrap_or("•");
    let channel_lines: Vec<String> = channels.iter().enumerate().filter(|(_, (_, n))| *n > 0).map(|(i, (id, n))| format!("{} <#{id}> — {}", medal(i), crate::statchannels::format_count(n.unsigned_abs()))).collect();
    let member_lines: Vec<String> = members.iter().enumerate().filter(|(_, (_, n))| *n > 0).map(|(i, (id, n))| format!("{} <@{id}> — {}", medal(i), crate::statchannels::format_count(n.unsigned_abs()))).collect();
    let mut embed = CreateEmbed::new()
        .title("📊 Haftalık özet")
        .description(format!("{} – {}", from.format("%d.%m"), (to - chrono::Duration::days(1)).format("%d.%m")))
        .colour(serenity::Colour::TEAL)
        .field("💬 Mesaj", crate::statchannels::format_count(messages.unsigned_abs()), true)
        .field("🔊 Ses", format!("{} saat", totals.voice_seconds.unwrap_or(0) / 3600), true)
        .field("👋 Giriş / çıkış", format!("+{} / -{}", totals.joined.unwrap_or(0), totals.left.unwrap_or(0)), true);
    if !channel_lines.is_empty() {
        embed = embed.field("En aktif kanallar", channel_lines.join("\n"), false);
    }
    if !member_lines.is_empty() {
        embed = embed.field("En çok yazanlar", member_lines.join("\n"), false);
    }
    let links: Vec<String> = starred.iter().map(|(c, m, stars)| format!("⭐ {stars} — https://discord.com/channels/{guild_id}/{c}/{m}")).collect();
    if !links.is_empty() {
        embed = embed.field("En çok tepki alanlar", links.join("\n"), false);
    }
    if let Some(ai) = ai {
        // Modele yalnız sayılar ve bağlantılar gider; mesaj içerikleri gitmez.
        let request = format!(
            "Bir Discord sunucusunun geçen haftasını 2-3 cümlelik samimi bir Türkçe yorumla özetle. Sayılar: {messages} mesaj, {} saat ses, {} yeni üye, {} ayrılan. \
             En aktif kanal sayısı {}, en çok tepki alan {} mesaj var. Kimseyi etiketleme, sayı uydurma.",
            totals.voice_seconds.unwrap_or(0) / 3600,
            totals.joined.unwrap_or(0),
            totals.left.unwrap_or(0),
            channel_lines.len(),
            links.len()
        );
        let guild_name = ctx.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
        if let Some(Ok(text)) = crate::ai::write_once_ai(ai, &guild_name, None, &request, None).await {
            embed = embed.field("🤖 Yorum", text.chars().take(1000).collect::<String>(), false);
        }
    }
    // Özette etiket bildirimi gitmez.
    channel.send_message(&ctx.http, CreateMessage::new().embed(embed).allowed_mentions(CreateAllowedMentions::new())).await?;
    info!(guild = %guild_id, "Haftalık özet gönderildi");
    Ok(())
}

/// Bu Unix saniyesindeki en küçük Discord kimliği.
fn snowflake_at(unix: i64) -> i64 {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    (unix * 1000 - DISCORD_EPOCH_MS).max(0) << 22
}

/// "Haftanın üyesi" rolünü yeni birinciye geçirir (öncekinden alınır). Rol verildiyse `true`.
pub async fn move_weekly_role(ctx: &serenity::Context, redis: &ConnectionManager, guild_id: GuildId, role: RoleId, winner: UserId) -> bool {
    let Some(role_obj) = ctx.cache.guild(guild_id).and_then(|g| g.roles.get(&role).cloned()) else {
        return false;
    };
    if let Err(reason) = crate::reaction_roles::check_role(ctx, guild_id, &role_obj) {
        warn!(guild = %guild_id, reason, "Haftanın üyesi rolü verilemez");
        return false;
    }
    let key = format!("haftanin-uyesi:{guild_id}");
    let mut conn = redis.clone();
    let previous: Option<String> = match redis::cmd("GET").arg(&key).query_async(&mut conn).await {
        Ok(previous) => previous,
        Err(e) => {
            // Öncekiler bilinmeden geçilseydi rol onlarda kalırdı.
            warn!(guild = %guild_id, error = %e, "Haftanın üyesi okunamadı, rol devredilmedi");
            return false;
        }
    };
    // Rolü alınamayanlar listede kalır, haftaya yeniden denenir; yoksa rol onlarda sonsuza dek kalırdı.
    let mut holders = Vec::new();
    for previous in previous.unwrap_or_default().split(',').filter_map(|p| p.parse::<u64>().ok()).filter(|p| *p != 0 && *p != winner.get()) {
        let removed = ctx.http.remove_member_role(guild_id, UserId::new(previous), role, Some("Haftanın üyesi değişti")).await;
        // Üye ayrılmışsa (Discord reddeder) yapacak bir şey yok.
        if removed.is_err_and(|e| !crate::net::refused(&e)) {
            holders.push(previous.to_string());
        }
    }
    let given = ctx.http.add_member_role(guild_id, winner, role, Some("Haftanın üyesi")).await;
    if given.as_ref().map_or_else(|e| !crate::net::refused(e), |()| true) {
        holders.push(winner.to_string());
    }
    let _: redis::RedisResult<()> = redis::cmd("SET").arg(&key).arg(holders.join(",")).query_async(&mut conn).await;
    match given {
        Ok(()) => true,
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "Haftanın üyesi rolü verilemedi");
            false
        }
    }
}

/// DISBOARD'un başarılı öne çıkarma mesajı mı? Başarılı yanıtta 👍 vardır (dil fark etmez).
/// shortcut: DISBOARD metni değişirse tanıma bozulur; o zaman embed rengine / görsele bakılmalı.
pub fn bump_user(msg: &Message) -> Option<UserId> {
    if msg.author.id.get() != DISBOARD_ID {
        return None;
    }
    let ok = msg.embeds.iter().any(|e| e.description.as_deref().is_some_and(|d| d.contains("👍") || d.contains(":thumbsup:") || d.to_lowercase().contains("bump done")));
    if !ok {
        return None;
    }
    match msg.interaction_metadata.as_deref() {
        Some(serenity::MessageInteractionMetadata::Command(meta)) => Some(meta.user.id),
        _ => None,
    }
}

/// DISBOARD öne çıkarma yanıtı: teşekkür + ödül, 2 saat sonra hatırlatma.
pub async fn on_bot_message(ctx: &serenity::Context, data: &Data, guild_id: GuildId, msg: &Message) {
    let Some(user) = bump_user(msg) else {
        read_cooldown(data, msg).await;
        return;
    };
    let Ok(settings) = data.settings.get::<CommunitySettings>(&data.db, guild_id).await else { return };
    if !settings.bump_enabled {
        return;
    }
    let mut rewards = Vec::new();
    let money = i64::from(settings.bump_reward.min(MAX_BUMP_REWARD));
    if money > 0 && crate::economy::add(&data.db, guild_id, user, money).await.is_ok() {
        rewards.push(crate::economy::cash(guild_id, money));
    }
    let xp = i64::from(settings.bump_xp.min(MAX_BUMP_REWARD));
    if xp > 0 && data.leveling.add_xp(&data.db, &data.redis, guild_id, user, xp).await.is_ok() {
        rewards.push(format!("{xp} XP"));
    }
    let reward = if rewards.is_empty() { String::new() } else { format!(" Ödülün: **{}**.", rewards.join(" + ")) };
    let reminder = crate::scheduler::Task::BumpReminder {
        guild_id: guild_id.get(),
        channel_id: msg.channel_id.get(),
        role_id: settings.bump_role.filter(|r| *r != 0),
    };
    let at = serenity::Timestamp::now().unix_timestamp() + BUMP_COOLDOWN_SECS;
    if let Err(e) = data.scheduler.schedule(at, &reminder).await {
        warn!(guild = %guild_id, error = ?e, "Bump hatırlatıcısı kurulamadı");
    }
    let text = format!("🚀 Teşekkürler {}! Sunucu öne çıkarıldı.{reward} Bir sonraki öne çıkarma <t:{at}:R>; zamanı gelince hatırlatacağım.", user.mention());
    let _ = msg.channel_id.send_message(&ctx.http, CreateMessage::new().content(text).allowed_mentions(CreateAllowedMentions::new().users(vec![user]))).await;
}

/// Hatırlatma zamanı geldi.
pub async fn remind_bump(http: &serenity::Http, channel_id: u64, role_id: Option<u64>) -> anyhow::Result<()> {
    let channel = ChannelId::new(channel_id.max(1));
    let role = role_id.filter(|r| *r != 0).map(RoleId::new);
    let ping = role.map_or_else(String::new, |r| format!("{} ", r.mention()));
    let message = CreateMessage::new()
        .content(format!("{ping}⏰ Öne çıkarma zamanı! `/bump` yazarak sunucuyu DISBOARD'da yukarı taşıyabilirsin."))
        .allowed_mentions(CreateAllowedMentions::new().roles(role.into_iter().collect::<Vec<_>>()));
    channel.send_message(http, message).await?;
    Ok(())
}

// ---------------------------------------------------------------- Bekleme hatırlatıcısı

/// Başka botların bekleme süresini okumak isteyen üyeler (Redis kümesi + bellek kopyası).
static COOLDOWN_READERS: LazyLock<DashSet<u64>> = LazyLock::new(DashSet::new);
static READERS_LOADED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
const READERS_KEY: &str = "bekleme-oku";
const MAX_COOLDOWN_SECS: i64 = 24 * 3600;

async fn load_readers(redis: &ConnectionManager) {
    READERS_LOADED
        .get_or_init(|| async {
            let mut conn = redis.clone();
            let ids: Vec<u64> = redis::cmd("SMEMBERS").arg(READERS_KEY).query_async(&mut conn).await.unwrap_or_default();
            for id in ids {
                COOLDOWN_READERS.insert(id);
            }
        })
        .await;
}

pub async fn set_cooldown_reader(redis: &ConnectionManager, user: UserId, on: bool) -> anyhow::Result<()> {
    load_readers(redis).await;
    let mut conn = redis.clone();
    redis::cmd(if on { "SADD" } else { "SREM" }).arg(READERS_KEY).arg(user.get()).query_async::<()>(&mut conn).await?;
    if on {
        COOLDOWN_READERS.insert(user.get());
    } else {
        COOLDOWN_READERS.remove(&user.get());
    }
    Ok(())
}

/// Metindeki ilk gelecekteki Discord zaman damgası (`<t:1700000000:R>`), 24 saat içindeyse.
pub fn future_timestamp(text: &str, now: i64) -> Option<i64> {
    text.split("<t:")
        .skip(1)
        .filter_map(|rest| rest.split(['>', ':']).next()?.parse::<i64>().ok())
        .find(|at| *at > now + 30 && *at <= now + MAX_COOLDOWN_SECS)
}

/// Açan üyenin çalıştırdığı bot komutunun cevabında bekleme süresi varsa süre dolunca DM.
/// shortcut: yalnız Discord zaman damgası okunur ("2 saat 3 dk" gibi düz metin okunmaz); bot düzenlediği mesajda süre verirse kaçar.
async fn read_cooldown(data: &Data, msg: &Message) {
    let Some(serenity::MessageInteractionMetadata::Command(meta)) = msg.interaction_metadata.as_deref() else { return };
    load_readers(&data.redis).await;
    if !COOLDOWN_READERS.contains(&meta.user.id.get()) {
        return;
    }
    let mut text = msg.content.clone();
    for embed in &msg.embeds {
        text.extend(embed.title.iter().chain(embed.description.iter()).map(|t| format!(" {t}")));
        text.extend(embed.fields.iter().map(|f| format!(" {}", f.value)));
    }
    let now = serenity::Timestamp::now().unix_timestamp();
    let Some(at) = future_timestamp(&text, now) else { return };
    let task = crate::scheduler::Task::DirectMessage {
        user_id: meta.user.id.get(),
        text: format!("⏰ **{}** bekleme süren doldu ({}).", msg.author.name, msg.link()),
    };
    if let Err(e) = data.scheduler.schedule(at, &task).await {
        warn!(error = ?e, "Bekleme hatırlatıcısı kurulamadı");
    }
}

// ---------------------------------------------------------------- Teşekkürle itibar

const THANKS: [&str; 8] = ["teşekkür", "tesekkur", "sağol", "sağ ol", "eyvallah", "tşk", "thanks", "thx"];

/// Mesaj bir teşekkür mü? (Büyük / küçük harf fark etmez.)
pub fn is_thanks(content: &str) -> bool {
    let lower = crate::games::hangman::tr_lower(content);
    THANKS.iter().any(|w| lower.contains(w))
}

/// "Teşekkürler @x" ya da teşekkür yanıtı → x'e bir itibar (günde bir, `/kartım rep` ile aynı sınır).
pub async fn on_thanks(ctx: &serenity::Context, data: &Data, guild_id: GuildId, msg: &Message) {
    if !is_thanks(&msg.content) {
        return;
    }
    let Ok(settings) = data.settings.get::<CommunitySettings>(&data.db, guild_id).await else { return };
    if !settings.thanks_rep {
        return;
    }
    let target = msg
        .mentions
        .iter()
        .chain(msg.referenced_message.as_deref().map(|m| &m.author))
        .find(|u| !u.bot && u.id != msg.author.id)
        .map(|u| u.id);
    let Some(target) = target else { return };
    match crate::profile::give_rep(&data.db, &data.redis, guild_id, msg.author.id, target).await {
        Ok(crate::profile::RepOutcome::Given(_)) => {
            let _ = msg.react(&ctx.http, serenity::ReactionType::Unicode("💖".to_owned())).await;
        }
        Ok(crate::profile::RepOutcome::Wait(_)) => {}
        Err(e) => warn!(guild = %guild_id, error = ?e, "Teşekkür itibarı verilemedi"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_future_timestamps() {
        let now = 1_000_000;
        assert_eq!(future_timestamp("Tekrar <t:1003600:R> dene", now), Some(1_003_600));
        assert_eq!(future_timestamp("<t:999000:R> ve <t:1000600>", now), Some(1_000_600));
        assert_eq!(future_timestamp("<t:1000010:R>", now), None, "30 sn'den kısa");
        assert_eq!(future_timestamp("<t:2000000:R>", now), None, "24 saatten uzun");
        assert_eq!(future_timestamp("zaman yok", now), None);
    }

    #[test]
    fn thanks_words() {
        assert!(is_thanks("Çok TEŞEKKÜRLER @ali"));
        assert!(is_thanks("sağ ol kanka"));
        assert!(!is_thanks("merhaba"));
    }

    #[test]
    fn snowflake_from_time() {
        // 2015-01-01 (Discord başlangıcı) → 0; bir saniye sonra 1000 << 22.
        assert_eq!(snowflake_at(1_420_070_400), 0);
        assert_eq!(snowflake_at(1_420_070_401), 1000 << 22);
    }

    #[test]
    fn daily_rotates_without_repeats() {
        let first = pick_daily(QuestionMode::Question, 0, &[]);
        let next = pick_daily(QuestionMode::Question, 1, &[]);
        assert_ne!(first, next);
        // Liste dolunca başa döner.
        let len = i64::try_from(QUESTIONS.len()).unwrap_or(1);
        assert_eq!(pick_daily(QuestionMode::Question, len, &[]), first);
        assert!(matches!(pick_daily(QuestionMode::WouldYouRather, 3, &[]), Daily::WouldYouRather(..)));
        assert!(matches!(pick_daily(QuestionMode::Mixed, 1, &[]), Daily::WouldYouRather(..)));
        assert!(matches!(pick_daily(QuestionMode::Mixed, 2, &[]), Daily::Question(_)));
        // Sunucunun soruları önce gelir.
        assert_eq!(pick_daily(QuestionMode::Question, 0, &["Kendi sorum?".to_owned()]), Daily::Question("Kendi sorum?".to_owned()));
    }

    #[test]
    fn questions_parse() {
        assert_eq!(parse_questions("  a \n\n b "), Ok(vec!["a".to_owned(), "b".to_owned()]));
        assert!(parse_questions(&"x".repeat(MAX_QUESTION_LEN + 1)).is_err());
    }

    #[test]
    fn local_hour() {
        // 1970-01-01 21:00 UTC = 2 Ocak 00:00 Türkiye.
        assert_eq!(local_day_hour(21 * 3600), (1, 0));
        assert_eq!(local_day_hour(9 * 3600), (0, 12));
    }

    #[test]
    fn modes_round_trip() {
        for mode in QuestionMode::ALL {
            assert_eq!(QuestionMode::from_key(mode.key()), mode);
        }
        assert_eq!(QuestionMode::from_key("?"), QuestionMode::Question);
    }
}
