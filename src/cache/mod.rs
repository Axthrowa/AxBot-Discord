//! Redis bağlantısı.
//!
//! Redis tek iş parçacıklı olduğu için klasik bir havuz yerine `ConnectionManager`
//! kullanıyoruz: tek bir multiplexed TCP bağlantısı üzerinden tüm görevlerin komutlarını
//! pipeline eder, kopyalaması ucuzdur (içeride `Arc`) ve bağlantı koparsa kendisi yeniden bağlanır.

use std::time::{Duration, Instant};

use anyhow::Context as _;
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
