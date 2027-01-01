//! Analitik toplayıcısı ve toplu PostgreSQL yazıcısı.
//!
//! Mesaj, ses ve üye akışı sıcak yollarında doğrudan veritabanına gidilmez; sayaçlar
//! Redis hash'lerinde biriktirilir ve 10 dakikada bir `flush` göreviyle tek toplu
//! `UNNEST` sorgusuyla PostgreSQL tablolarına aktarılır.

pub mod voice;

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context as _;
use chrono::NaiveDate;
use poise::serenity_prelude::{ChannelId, GuildId, UserId};
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use tracing::{debug, warn};

pub use voice::spawn_voice_tracker;

use crate::db::snowflake;

/// Kirli analitik kayıtlarının Redis anahtarları.
const DIRTY_SERVERS: &str = "stat:dirty:s";
const DIRTY_CHANNELS: &str = "stat:dirty:c";
const DIRTY_MEMBERS: &str = "stat:dirty:m";
const DIRTY_VOICE: &str = "stat:dirty:mv";

const FLUSH_BATCH: usize = 500;
/// Seyrek: her tur PostgreSQL'e 4 kez diske indirme (fsync) yaptırır. Bekleyen sayaçlar Redis'te durur.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(10 * 60);
const STAT_EXPIRE_SECS: u64 = 30 * 86_400;

/// Atomik hash oku ve sil: deltalari güvenle çeker.
const POP_HASH_SCRIPT: &str = r"
local val = redis.call('HGETALL', KEYS[1])
if #val > 0 then
    redis.call('DEL', KEYS[1])
end
return val
";

/// Türkiye saatiyle (UTC+3) bugünün tarihi.
pub fn today() -> NaiveDate {
    crate::tz::turkey_now().date_naive()
}

pub fn server_key(guild_id: GuildId, date: NaiveDate) -> String {
    format!("stat:s:{guild_id}:{date}")
}

pub fn channel_key(guild_id: GuildId, channel_id: ChannelId, date: NaiveDate) -> String {
    format!("stat:c:{guild_id}:{channel_id}:{date}")
}

pub fn member_key(guild_id: GuildId, user_id: UserId, date: NaiveDate) -> String {
    format!("stat:m:{guild_id}:{user_id}:{date}")
}

pub fn voice_key(guild_id: GuildId, user_id: UserId) -> String {
    format!("stat:mv:{guild_id}:{user_id}")
}

/// Mesaj sayısını Redis tamponuna ekler (mesaj sıcak yolunda sıfır-DB).
pub async fn record_message(
    redis: &ConnectionManager,
    guild_id: GuildId,
    channel_id: ChannelId,
    user_id: UserId,
) {
    let date = today();
    let s_key = server_key(guild_id, date);
    let c_key = channel_key(guild_id, channel_id, date);
    let m_key = member_key(guild_id, user_id, date);
    let mut conn = redis.clone();

    let _: redis::RedisResult<()> = redis::pipe()
        .cmd("HINCRBY").arg(&s_key).arg("messages").arg(1).ignore()
        .cmd("EXPIRE").arg(&s_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_SERVERS).arg(format!("{guild_id}:{date}")).ignore()
        .cmd("HINCRBY").arg(&c_key).arg("messages").arg(1).ignore()
        .cmd("HSETNX").arg(&c_key).arg("is_voice").arg(0).ignore()
        .cmd("EXPIRE").arg(&c_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_CHANNELS).arg(format!("{guild_id}:{channel_id}:{date}")).ignore()
        .cmd("HINCRBY").arg(&m_key).arg("messages").arg(1).ignore()
        .cmd("EXPIRE").arg(&m_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_MEMBERS).arg(format!("{guild_id}:{user_id}:{date}")).ignore()
        .query_async(&mut conn)
        .await;
}

/// Yeni üye katılımını Redis tamponuna ekler.
pub async fn record_member_join(redis: &ConnectionManager, guild_id: GuildId) {
    let date = today();
    let s_key = server_key(guild_id, date);
    let mut conn = redis.clone();

    let _: redis::RedisResult<()> = redis::pipe()
        .cmd("HINCRBY").arg(&s_key).arg("joined").arg(1).ignore()
        .cmd("EXPIRE").arg(&s_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_SERVERS).arg(format!("{guild_id}:{date}")).ignore()
        .query_async(&mut conn)
        .await;
}

/// Üye ayrılışını Redis tamponuna ekler.
pub async fn record_member_leave(redis: &ConnectionManager, guild_id: GuildId) {
    let date = today();
    let s_key = server_key(guild_id, date);
    let mut conn = redis.clone();

    let _: redis::RedisResult<()> = redis::pipe()
        .cmd("HINCRBY").arg(&s_key).arg("left").arg(1).ignore()
        .cmd("EXPIRE").arg(&s_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_SERVERS).arg(format!("{guild_id}:{date}")).ignore()
        .query_async(&mut conn)
        .await;
}

/// Bir dakikalık ses oturumunu (60 sn ve kazanılan XP) Redis tamponuna işler.
pub async fn record_voice_minute(
    redis: &ConnectionManager,
    guild_id: GuildId,
    channel_id: ChannelId,
    user_id: UserId,
    xp_earned: u64,
) {
    let date = today();
    let s_key = server_key(guild_id, date);
    let c_key = channel_key(guild_id, channel_id, date);
    let m_key = member_key(guild_id, user_id, date);
    let mv_key = voice_key(guild_id, user_id);
    let mut conn = redis.clone();

    let _: redis::RedisResult<()> = redis::pipe()
        .cmd("HINCRBY").arg(&s_key).arg("voice_secs").arg(60).ignore()
        .cmd("EXPIRE").arg(&s_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_SERVERS).arg(format!("{guild_id}:{date}")).ignore()
        .cmd("HINCRBY").arg(&c_key).arg("voice_secs").arg(60).ignore()
        .cmd("HSET").arg(&c_key).arg("is_voice").arg(1).ignore()
        .cmd("EXPIRE").arg(&c_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_CHANNELS).arg(format!("{guild_id}:{channel_id}:{date}")).ignore()
        .cmd("HINCRBY").arg(&m_key).arg("voice_secs").arg(60).ignore()
        .cmd("HINCRBY").arg(&m_key).arg("voice_xp").arg(xp_earned).ignore()
        .cmd("EXPIRE").arg(&m_key).arg(STAT_EXPIRE_SECS).ignore()
        .cmd("SADD").arg(DIRTY_MEMBERS).arg(format!("{guild_id}:{user_id}:{date}")).ignore()
        .cmd("HINCRBY").arg(&mv_key).arg("voice_secs").arg(60).ignore()
        .cmd("HINCRBY").arg(&mv_key).arg("voice_xp").arg(xp_earned).ignore()
        .cmd("SADD").arg(DIRTY_VOICE).arg(format!("{guild_id}:{user_id}")).ignore()
        .query_async(&mut conn)
        .await;
}

/// Tüm kirli analitik sayaçlarını PostgreSQL'e toplu olarak aktarır.
pub async fn flush(db: &PgPool, redis: &ConnectionManager) -> anyhow::Result<usize> {
    let mut written = flush_servers(db, redis).await?;
    written += flush_channels(db, redis).await?;
    written += flush_members(db, redis).await?;
    written += flush_member_voice(db, redis).await?;
    Ok(written)
}

/// Redis'ten çekilmiş bir sayaç.
struct Popped<T> {
    /// Kirli listesindeki adı.
    dirty: String,
    key: String,
    id: T,
    hash: HashMap<String, i64>,
}

/// Redis'ten çekilmiş, henüz PostgreSQL'e yazılmamış sayaçlar.
struct Batch<T> {
    dirty_set: &'static str,
    items: Vec<Popped<T>>,
    /// Okunamayanlar: listeye geri konur, sonraki turda denenir.
    unread: Vec<String>,
    error: Option<redis::RedisError>,
}

/// Sıradaki sayaçları Redis'ten çeker; liste boşsa `None`. `parse`: liste adı → (kimlik, sayaç anahtarı).
async fn pop<T>(redis: &ConnectionManager, dirty_set: &'static str, parse: fn(&str) -> Option<(T, String)>) -> anyhow::Result<Option<Batch<T>>> {
    let mut conn = redis.clone();
    let script = redis::Script::new(POP_HASH_SCRIPT);
    let members: Vec<String> = redis::cmd("SPOP").arg(dirty_set).arg(FLUSH_BATCH).query_async(&mut conn).await?;
    if members.is_empty() {
        return Ok(None);
    }
    let mut batch = Batch { dirty_set, items: Vec::with_capacity(members.len()), unread: Vec::new(), error: None };
    for dirty in members {
        let Some((id, key)) = parse(&dirty) else { continue };
        match script.key(&key).invoke_async::<HashMap<String, i64>>(&mut conn).await {
            Ok(hash) if hash.is_empty() => {}
            Ok(hash) => batch.items.push(Popped { dirty, key, id, hash }),
            Err(e) => {
                batch.unread.push(dirty);
                batch.error = Some(e);
            }
        }
    }
    Ok(Some(batch))
}

impl<T> Batch<T> {
    fn ids(&self, id: impl Fn(&T) -> u64) -> anyhow::Result<Vec<i64>> {
        self.items.iter().map(|i| snowflake(id(&i.id))).collect()
    }

    fn sums(&self, field: &str) -> Vec<i64> {
        self.items.iter().map(|i| i.hash.get(field).copied().unwrap_or(0)).collect()
    }

    fn sums32(&self, field: &str) -> Vec<i32> {
        self.sums(field).into_iter().map(|n| i32::try_from(n).unwrap_or(0)).collect()
    }

    /// Yazılan kayıt sayısı. Yazılamayan sayaçları ve okunamayanların adını Redis'e geri koyar, hatayı döner.
    async fn finish(self, redis: &ConnectionManager, written: sqlx::Result<sqlx::postgres::PgQueryResult>) -> anyhow::Result<usize> {
        let count = self.items.len();
        let mut pipe = redis::pipe();
        if written.is_err() {
            for item in &self.items {
                for (field, n) in &item.hash {
                    pipe.cmd("HINCRBY").arg(&item.key).arg(field).arg(*n).ignore();
                }
                pipe.cmd("SADD").arg(self.dirty_set).arg(&item.dirty).ignore();
            }
        }
        for dirty in &self.unread {
            pipe.cmd("SADD").arg(self.dirty_set).arg(dirty).ignore();
        }
        if written.is_err() || !self.unread.is_empty() {
            let restored: redis::RedisResult<()> = pipe.query_async(&mut redis.clone()).await;
            if let Err(e) = restored {
                warn!(error = %e, set = self.dirty_set, "Analitik sayaçları Redis'e geri konamadı");
            }
        }
        written?;
        match self.error {
            Some(e) => Err(e).context("Redis sayaçları okunamadı"),
            None => Ok(count),
        }
    }
}

async fn flush_servers(db: &PgPool, redis: &ConnectionManager) -> anyhow::Result<usize> {
    let mut written = 0;
    while let Some(batch) = pop(redis, DIRTY_SERVERS, |m| parse_dirty_server(m).map(|id| (id, server_key(GuildId::new(id.0), id.1)))).await? {
        let result = sqlx::query(
            "INSERT INTO server_daily_stats (guild_id, stat_date, messages_count, voice_seconds, members_joined, members_left)
             SELECT * FROM UNNEST($1::BIGINT[], $2::DATE[], $3::BIGINT[], $4::BIGINT[], $5::INT[], $6::INT[])
             ON CONFLICT (guild_id, stat_date) DO UPDATE SET
                 messages_count = server_daily_stats.messages_count + EXCLUDED.messages_count,
                 voice_seconds = server_daily_stats.voice_seconds + EXCLUDED.voice_seconds,
                 members_joined = server_daily_stats.members_joined + EXCLUDED.members_joined,
                 members_left = server_daily_stats.members_left + EXCLUDED.members_left",
        )
        .bind(batch.ids(|id| id.0)?)
        .bind(batch.items.iter().map(|i| i.id.1).collect::<Vec<_>>())
        .bind(batch.sums("messages"))
        .bind(batch.sums("voice_secs"))
        .bind(batch.sums32("joined"))
        .bind(batch.sums32("left"))
        .execute(db)
        .await;
        written += batch.finish(redis, result).await.context("server_daily_stats PostgreSQL'e yazılamadı")?;
    }
    Ok(written)
}

async fn flush_channels(db: &PgPool, redis: &ConnectionManager) -> anyhow::Result<usize> {
    let mut written = 0;
    while let Some(batch) = pop(redis, DIRTY_CHANNELS, |m| parse_dirty_channel(m).map(|id| (id, channel_key(GuildId::new(id.0), ChannelId::new(id.1), id.2)))).await? {
        let result = sqlx::query(
            "INSERT INTO channel_daily_stats (guild_id, channel_id, stat_date, is_voice, messages_count, voice_seconds)
             SELECT * FROM UNNEST($1::BIGINT[], $2::BIGINT[], $3::DATE[], $4::BOOLEAN[], $5::BIGINT[], $6::BIGINT[])
             ON CONFLICT (guild_id, channel_id, stat_date) DO UPDATE SET
                 is_voice = EXCLUDED.is_voice OR channel_daily_stats.is_voice,
                 messages_count = channel_daily_stats.messages_count + EXCLUDED.messages_count,
                 voice_seconds = channel_daily_stats.voice_seconds + EXCLUDED.voice_seconds",
        )
        .bind(batch.ids(|id| id.0)?)
        .bind(batch.ids(|id| id.1)?)
        .bind(batch.items.iter().map(|i| i.id.2).collect::<Vec<_>>())
        .bind(batch.sums("is_voice").iter().map(|n| *n > 0).collect::<Vec<_>>())
        .bind(batch.sums("messages"))
        .bind(batch.sums("voice_secs"))
        .execute(db)
        .await;
        written += batch.finish(redis, result).await.context("channel_daily_stats PostgreSQL'e yazılamadı")?;
    }
    Ok(written)
}

async fn flush_members(db: &PgPool, redis: &ConnectionManager) -> anyhow::Result<usize> {
    let mut written = 0;
    while let Some(batch) = pop(redis, DIRTY_MEMBERS, |m| parse_dirty_member(m).map(|id| (id, member_key(GuildId::new(id.0), UserId::new(id.1), id.2)))).await? {
        let result = sqlx::query(
            "INSERT INTO member_daily_stats (guild_id, user_id, stat_date, messages_count, voice_seconds, voice_xp_earned)
             SELECT * FROM UNNEST($1::BIGINT[], $2::BIGINT[], $3::DATE[], $4::INT[], $5::INT[], $6::BIGINT[])
             ON CONFLICT (guild_id, user_id, stat_date) DO UPDATE SET
                 messages_count = member_daily_stats.messages_count + EXCLUDED.messages_count,
                 voice_seconds = member_daily_stats.voice_seconds + EXCLUDED.voice_seconds,
                 voice_xp_earned = member_daily_stats.voice_xp_earned + EXCLUDED.voice_xp_earned",
        )
        .bind(batch.ids(|id| id.0)?)
        .bind(batch.ids(|id| id.1)?)
        .bind(batch.items.iter().map(|i| i.id.2).collect::<Vec<_>>())
        .bind(batch.sums32("messages"))
        .bind(batch.sums32("voice_secs"))
        .bind(batch.sums("voice_xp"))
        .execute(db)
        .await;
        written += batch.finish(redis, result).await.context("member_daily_stats PostgreSQL'e yazılamadı")?;
    }
    Ok(written)
}

async fn flush_member_voice(db: &PgPool, redis: &ConnectionManager) -> anyhow::Result<usize> {
    let mut written = 0;
    while let Some(batch) = pop(redis, DIRTY_VOICE, |m| parse_dirty_voice(m).map(|id| (id, voice_key(GuildId::new(id.0), UserId::new(id.1))))).await? {
        let result = sqlx::query(
            "INSERT INTO member_voice_stats (guild_id, user_id, total_voice_seconds, total_voice_xp)
             SELECT * FROM UNNEST($1::BIGINT[], $2::BIGINT[], $3::BIGINT[], $4::BIGINT[])
             ON CONFLICT (guild_id, user_id) DO UPDATE SET
                 total_voice_seconds = member_voice_stats.total_voice_seconds + EXCLUDED.total_voice_seconds,
                 total_voice_xp = member_voice_stats.total_voice_xp + EXCLUDED.total_voice_xp,
                 updated_at = now()",
        )
        .bind(batch.ids(|id| id.0)?)
        .bind(batch.ids(|id| id.1)?)
        .bind(batch.sums("voice_secs"))
        .bind(batch.sums("voice_xp"))
        .execute(db)
        .await;
        written += batch.finish(redis, result).await.context("member_voice_stats PostgreSQL'e yazılamadı")?;
    }
    Ok(written)
}

/// 90 günden eski günlük analitik kayıtlarını temizler.
pub async fn purge_old_stats(db: &PgPool) -> anyhow::Result<u64> {
    let mut total = 0;
    total += sqlx::query("DELETE FROM server_daily_stats WHERE stat_date < CURRENT_DATE - INTERVAL '90 days'")
        .execute(db)
        .await?
        .rows_affected();
    total += sqlx::query("DELETE FROM channel_daily_stats WHERE stat_date < CURRENT_DATE - INTERVAL '90 days'")
        .execute(db)
        .await?
        .rows_affected();
    total += sqlx::query("DELETE FROM member_daily_stats WHERE stat_date < CURRENT_DATE - INTERVAL '90 days'")
        .execute(db)
        .await?
        .rows_affected();
    Ok(total)
}

/// Periyodik olarak `flush` çalıştıran arka plan görevini başlatır.
pub fn spawn_flusher(db: PgPool, redis: ConnectionManager) {
    tokio::spawn(async move {
        // Açılışta diğer servislerin yükünü yaymak için kısa bir gecikme
        tokio::time::sleep(Duration::from_secs(20)).await;
        let mut interval = tokio::time::interval(FLUSH_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::supervise::round("analitik yazıcısı", Duration::from_secs(120), async {
                match flush(&db, &redis).await {
                    Ok(0) => {}
                    Ok(n) => debug!(records = n, "Analitik verileri PostgreSQL'e yazıldı"),
                    Err(e) => warn!(error = ?e, "Analitik flush başarısız, sonraki turda tekrar denenecek"),
                }
            })
            .await;
        }
    });
}

pub fn parse_dirty_server(raw: &str) -> Option<(u64, NaiveDate)> {
    let (g, d) = raw.split_once(':')?;
    let guild = g.parse::<u64>().ok()?;
    let date = NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()?;
    Some((guild, date))
}

pub fn parse_dirty_channel(raw: &str) -> Option<(u64, u64, NaiveDate)> {
    let mut parts = raw.split(':');
    let guild = parts.next()?.parse::<u64>().ok()?;
    let channel = parts.next()?.parse::<u64>().ok()?;
    let date_str = parts.next()?;
    let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d").ok()?;
    Some((guild, channel, date))
}

pub fn parse_dirty_member(raw: &str) -> Option<(u64, u64, NaiveDate)> {
    let mut parts = raw.split(':');
    let guild = parts.next()?.parse::<u64>().ok()?;
    let user = parts.next()?.parse::<u64>().ok()?;
    let date_str = parts.next()?;
    let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d").ok()?;
    Some((guild, user, date))
}

pub fn parse_dirty_voice(raw: &str) -> Option<(u64, u64)> {
    let (g, u) = raw.split_once(':')?;
    let guild = g.parse::<u64>().ok()?;
    let user = u.parse::<u64>().ok()?;
    Some((guild, user))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test live_unread_counters_stay_queued -- --ignored` (sahte sunucu 9403).
    #[tokio::test]
    #[ignore = "canlı veritabanı ve Redis gerekir"]
    async fn live_unread_counters_stay_queued() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let mut conn = redis.clone();
        const SET: &str = "stat:dirty:deneme";
        let parse = |m: &str| parse_dirty_voice(m).map(|id| (id, format!("stat:deneme:{}:{}", id.0, id.1)));
        // Biri okunur; öbürünün anahtarı hash değil, okuma hata verir.
        let _: () = redis::pipe()
            .cmd("DEL").arg(SET).arg("stat:deneme:9403:1").arg("stat:deneme:9403:2").ignore()
            .cmd("HSET").arg("stat:deneme:9403:1").arg("voice_secs").arg(60).ignore()
            .cmd("SET").arg("stat:deneme:9403:2").arg("x").ignore()
            .cmd("SADD").arg(SET).arg("9403:1").arg("9403:2").ignore()
            .query_async(&mut conn).await?;
        let Some(batch) = pop(&redis, SET, parse).await? else { anyhow::bail!("liste boş") };
        assert_eq!(batch.sums("voice_secs"), [60]);
        assert!(batch.finish(&redis, sqlx::query("SELECT 1").execute(&db).await).await.is_err());
        let left: Vec<String> = redis::cmd("SMEMBERS").arg(SET).query_async(&mut conn).await?;
        assert_eq!(left, ["9403:2"], "okunamayan sayaç listede kalır");

        // PostgreSQL yazamazsa sayaç da adı da geri konur.
        let _: () = redis::pipe()
            .cmd("DEL").arg(SET).arg("stat:deneme:9403:2").ignore()
            .cmd("HSET").arg("stat:deneme:9403:1").arg("voice_secs").arg(60).ignore()
            .cmd("SADD").arg(SET).arg("9403:1").ignore()
            .query_async(&mut conn).await?;
        let Some(batch) = pop(&redis, SET, parse).await? else { anyhow::bail!("liste boş") };
        assert!(batch.finish(&redis, Err(sqlx::Error::PoolClosed)).await.is_err());
        let Some(batch) = pop(&redis, SET, parse).await? else { anyhow::bail!("sayaç geri konmadı") };
        assert_eq!(batch.sums("voice_secs"), [60]);
        Ok(())
    }

    #[test]
    fn parses_dirty_keys_correctly() {
        let date = NaiveDate::from_ymd_opt(2026, 11, 21).unwrap_or_default();

        assert_eq!(parse_dirty_server("123:2026-11-21"), Some((123, date)));
        assert_eq!(parse_dirty_server("invalid"), None);
        assert_eq!(parse_dirty_server("123:not-a-date"), None);

        assert_eq!(parse_dirty_channel("123:456:2026-11-21"), Some((123, 456, date)));
        assert_eq!(parse_dirty_channel("123:456"), None);

        assert_eq!(parse_dirty_member("123:789:2026-11-21"), Some((123, 789, date)));
        assert_eq!(parse_dirty_member("123:789:bad-date"), None);

        assert_eq!(parse_dirty_voice("123:789"), Some((123, 789)));
        assert_eq!(parse_dirty_voice("bad"), None);
    }

    #[test]
    fn key_builders_produce_expected_formats() {
        let date = NaiveDate::from_ymd_opt(2026, 11, 21).unwrap_or_default();
        let g = GuildId::new(10);
        let c = ChannelId::new(20);
        let u = UserId::new(30);

        assert_eq!(server_key(g, date), "stat:s:10:2026-11-21");
        assert_eq!(channel_key(g, c, date), "stat:c:10:20:2026-11-21");
        assert_eq!(member_key(g, u, date), "stat:m:10:30:2026-11-21");
        assert_eq!(voice_key(g, u), "stat:mv:10:30");
    }
}
