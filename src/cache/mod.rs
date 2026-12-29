//! Redis bağlantısı ve sunucu başına bellek önbelleği (`GuildCache`).
//!
//! Redis tek iş parçacıklı olduğu için klasik bir havuz yerine `ConnectionManager`
//! kullanıyoruz: tek bir multiplexed TCP bağlantısı üzerinden tüm görevlerin komutlarını
//! pipeline eder, kopyalaması ucuzdur (içeride `Arc`) ve bağlantı koparsa kendisi yeniden bağlanır.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use dashmap::DashMap;
use poise::serenity_prelude::GuildId;
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use tracing::info;

pub async fn connect(url: &str) -> anyhow::Result<ConnectionManager> {
    let client = redis::Client::open(url).context("REDIS_URL geçersiz")?;

    let config = ConnectionManagerConfig::new()
        .set_connection_timeout(Some(Duration::from_secs(5)))
        .set_response_timeout(Some(Duration::from_secs(2)))
        .set_number_of_retries(5);

    let manager = ConnectionManager::new_with_config(client, config)
        .await
        .context("Redis'e bağlanılamadı")?;

    info!("Redis bağlantısı hazır");
    Ok(manager)
}

/// Bir kez yapılacak işi üstlenir: anahtar yoksa yazar ve `true` döner. Redis'e ulaşılamazsa `false` (sonraki turda yeniden denenir).
/// İş sonradan geçici bir hatayla yarım kalırsa `forget` çağrılmalı; yoksa bir daha denenmez.
pub async fn first_time(redis: &ConnectionManager, key: &str, ttl_secs: u64) -> bool {
    let set: Option<String> = redis::cmd("SET").arg(key).arg(1).arg("EX").arg(ttl_secs).arg("NX").query_async(&mut redis.clone()).await.unwrap_or(None);
    set.is_some()
}

/// `work` başarısız olduysa önceden yazılan `key` beklemesini kaldırır: üye bir şey almadan beklemesin.
pub async fn or_forget<T, E>(redis: &ConnectionManager, key: &str, work: Result<T, E>) -> Result<T, E> {
    if work.is_err() {
        forget(redis, key).await;
    }
    work
}

/// `first_time` işaretini geri alır.
pub async fn forget(redis: &ConnectionManager, key: &str) {
    let gone: redis::RedisResult<()> = redis::cmd("DEL").arg(key).query_async(&mut redis.clone()).await;
    if let Err(e) = gone {
        tracing::warn!(key, error = %e, "Yarım kalan işin işareti silinemedi; bu iş yeniden denenmeyecek");
    }
}

/// `PING` komutunun gidiş-dönüş süresini ölçer.
pub async fn ping(redis: &ConnectionManager) -> anyhow::Result<Duration> {
    let mut conn = redis.clone();
    let started = Instant::now();
    let _: String = redis::cmd("PING").query_async(&mut conn).await?;
    Ok(started.elapsed())
}

/// Sunucu başına veritabanından bir kez okunup bellekte tutulan kayıt. Yazan taraf kaydettikten sonra `forget` çağırır.
/// Okuma sürerken kayıt değiştiyse okunan eski hâl belleğe konmaz; yoksa yeni ayar bot yeniden başlayana dek uygulanmazdı.
pub struct GuildCache<T> {
    /// (okunduğu andaki `PURGES`, kayıt)
    entries: DashMap<GuildId, (u64, T)>,
    changes: AtomicU64,
}

/// Verisi silinen sunucu sayısı; artınca bütün `GuildCache`'ler yeniden okunur.
static PURGES: AtomicU64 = AtomicU64::new(0);

/// Bir sunucunun verisi silindi: bellekteki kopyalar da geçersiz olur (silme seyrektir, hepsi yeniden okunur).
pub fn guild_purged() {
    PURGES.fetch_add(1, Ordering::SeqCst);
}

impl<T> Default for GuildCache<T> {
    fn default() -> Self {
        Self { entries: DashMap::new(), changes: AtomicU64::new(0) }
    }
}

impl<T: Clone> GuildCache<T> {
    pub async fn get_or_load(&self, guild: GuildId, load: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
        // Kilit `await`'ten önce bırakılır.
        let purges = PURGES.load(Ordering::SeqCst);
        let found = self.entries.get(&guild).filter(|entry| entry.0 == purges).map(|entry| entry.1.clone());
        if let Some(found) = found {
            return Ok(found);
        }
        let before = self.changes.load(Ordering::SeqCst);
        let value = load.await?;
        // Sayaca satır kilidi altında bakılır: `forget` önce sayacı artırır, sonra aynı kilitle siler.
        let entry = self.entries.entry(guild);
        if self.changes.load(Ordering::SeqCst) == before {
            entry.insert((purges, value.clone()));
        }
        Ok(value)
    }

    pub fn forget(&self, guild: GuildId) {
        self.changes.fetch_add(1, Ordering::SeqCst);
        self.entries.remove(&guild);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_save_during_a_read_is_not_hidden_by_the_old_value() -> anyhow::Result<()> {
        let (cache, guild) = (GuildCache::default(), GuildId::new(1));
        // Eski hâl okunurken yenisi kaydediliyor.
        let old = cache.get_or_load(guild, async {
            cache.forget(guild);
            Ok("eski")
        });
        assert_eq!(old.await?, "eski");
        assert_eq!(cache.get_or_load(guild, async { Ok("yeni") }).await?, "yeni");
        assert_eq!(cache.get_or_load(guild, async { anyhow::bail!("bellekten gelmeliydi") }).await?, "yeni");
        cache.forget(guild);
        assert!(cache.get_or_load(guild, async { anyhow::bail!("okunamadı") }).await.is_err());
        assert_eq!(cache.get_or_load(guild, async { Ok("son") }).await?, "son", "okunamayan kayıt belleğe girmez");
        guild_purged();
        assert_eq!(cache.get_or_load(guild, async { Ok("boş") }).await?, "boş", "silinen sunucunun eski ayarı kalmaz");
        Ok(())
    }
}
