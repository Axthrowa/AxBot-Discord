//! Zamanlı topluluk etkileşimi: günün sorusu / "hangisini seçerdin?", haftalık sunucu özeti,
//! DISBOARD öne çıkarma hatırlatıcısı ve "haftanın üyesi" rolü.
//!
//! Ayarlar `CommunitySettings` içinde (bellekte önbellekli). Günlük / haftalık gönderimler Redis `SET NX`
//! ile bir kez yapılır; saatler Türkiye saatidir (UTC+3), sezon duyurularıyla aynı.

use std::time::Duration;

use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAllowedMentions, CreateEmbed, CreateMessage, CreatePoll, CreatePollAnswer, CreateThread, GuildId, Mentionable, Message,
    RoleId, UserId,
};
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use tracing::{info, warn};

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
const TZ_OFFSET_SECS: i64 = 3 * 3600;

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

/// Yalnızca bir kez: anahtar yoksa yazar ve `true` döner.
async fn first_time(redis: &ConnectionManager, key: &str, ttl_secs: u64) -> bool {
    let mut conn = redis.clone();
    let set: Option<String> = redis::cmd("SET").arg(key).arg(1).arg("EX").arg(ttl_secs).arg("NX").query_async(&mut conn).await.unwrap_or(None);
    set.is_some()
}

/// Günün sorusu ve haftalık özet döngüsü.
pub fn spawn(ctx: serenity::Context, db: PgPool, redis: ConnectionManager, settings: crate::settings::PluginSettings) {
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
                        if due && first_time(&redis, &format!("gunun-sorusu:{guild_id}:{day}"), 2 * 86_400).await {
                            if let Err(e) = post_daily(&ctx, channel, &current, day).await {
                                warn!(guild = %guild_id, error = ?e, "Günün sorusu gönderilemedi");
                            }
                        }
                    }
                    if let Some(channel) = current.recap_channel.filter(|c| *c != 0).map(ChannelId::new) {
                        let week_start = crate::community::period_start(crate::leveling::Period::Week, now);
                        // Pazartesi ilk 3 gün içinde; bot uzun süre kapalı kaldıysa eski hafta yazılmaz.
                        if now - week_start < 3 * 86_400 && first_time(&redis, &format!("haftalik-ozet:{guild_id}:{week_start}"), 10 * 86_400).await {
                            if let Err(e) = post_recap(&ctx, &db, guild_id, channel, week_start).await {
                                warn!(guild = %guild_id, error = ?e, "Haftalık özet gönderilemedi");
                            }
                        }
                    }
                }
            })
            .await;
        }
    });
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
async fn post_recap(ctx: &serenity::Context, db: &PgPool, guild_id: GuildId, channel: ChannelId, week_start: i64) -> anyhow::Result<()> {
    let to = chrono::DateTime::from_timestamp(week_start + TZ_OFFSET_SECS, 0).map(|d| d.date_naive()).ok_or_else(|| anyhow::anyhow!("tarih"))?;
    let from = to - chrono::Duration::days(7);
    let g = snowflake(guild_id.get())?;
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
    // Özette etiket bildirimi gitmez.
    channel.send_message(&ctx.http, CreateMessage::new().embed(embed).allowed_mentions(CreateAllowedMentions::new())).await?;
    info!(guild = %guild_id, "Haftalık özet gönderildi");
    Ok(())
}

/// "Haftanın üyesi" rolünü yeni birinciye geçirir (öncekinden alınır).
pub async fn move_weekly_role(ctx: &serenity::Context, redis: &ConnectionManager, guild_id: GuildId, role: RoleId, winner: UserId) {
    let Some(role_obj) = ctx.cache.guild(guild_id).and_then(|g| g.roles.get(&role).cloned()) else {
        return;
    };
    if let Err(reason) = crate::reaction_roles::check_role(ctx, guild_id, &role_obj) {
        warn!(guild = %guild_id, reason, "Haftanın üyesi rolü verilemez");
        return;
    }
    let key = format!("haftanin-uyesi:{guild_id}");
    let mut conn = redis.clone();
    let previous: Option<u64> = redis::cmd("GET").arg(&key).query_async(&mut conn).await.unwrap_or(None);
    if let Some(previous) = previous.filter(|p| *p != 0 && *p != winner.get()) {
        // Üye ayrılmış olabilir; hata önemsiz.
        let _ = ctx.http.remove_member_role(guild_id, UserId::new(previous), role, Some("Haftanın üyesi değişti")).await;
    }
    match ctx.http.add_member_role(guild_id, winner, role, Some("Haftanın üyesi")).await {
        Ok(()) => {
            let _: redis::RedisResult<()> = redis::cmd("SET").arg(&key).arg(winner.get()).query_async(&mut conn).await;
        }
        Err(e) => warn!(guild = %guild_id, error = %e, "Haftanın üyesi rolü verilemedi"),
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
    let Some(user) = bump_user(msg) else { return };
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

#[cfg(test)]
mod tests {
    use super::*;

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
