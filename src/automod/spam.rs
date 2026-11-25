//! Redis tabanlı sabit pencereli ısı (heat) sayacı: her mesaj pencereyi ağırlığı kadar ısıtır.
//!
//! Sayaç Redis'te tutulduğu için bot yeniden başlasa veya birden fazla shard/instance
//! çalışsa da tutarlıdır.

use poise::serenity_prelude::{GuildId, UserId};
use redis::aio::ConnectionManager;

/// Mesajın ısısı: düz mesaj 1; etiket, bağlantı ve ek dosya ek puan getirir (en çok 5).
/// Böylece çok etiketli ya da bağlantılı birkaç mesaj, sınırı düz mesajlardan daha çabuk doldurur.
pub fn heat(content: &str, attachments: usize) -> i64 {
    let mentions = content.matches("<@").count() + content.matches("@everyone").count() + content.matches("@here").count();
    let links = content.matches("http://").count() + content.matches("https://").count();
    let extra = mentions.div_ceil(2) + links + attachments;
    1 + i64::try_from(extra.min(4)).unwrap_or(4)
}

/// Kullanıcının penceresini `weight` kadar ısıtıp yeni değeri döner.
/// Pencere ilk mesajla başlar ve `window_secs` sonra kendiliğinden sıfırlanır.
pub async fn register_message(
    redis: &ConnectionManager,
    guild_id: GuildId,
    user_id: UserId,
    window_secs: i32,
    weight: i64,
) -> redis::RedisResult<i64> {
    let key = format!("automod:spam:{guild_id}:{user_id}");
    let mut conn = redis.clone();

    // SET NX EX + INCR tek atomik pipeline: tek gidiş-dönüş.
    let (count,): (i64,) = redis::pipe()
        .atomic()
        .cmd("SET")
        .arg(&key)
        .arg(0)
        .arg("EX")
        .arg(window_secs)
        .arg("NX")
        .ignore()
        .cmd("INCRBY")
        .arg(&key)
        .arg(weight)
        .query_async(&mut conn)
        .await?;

    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::heat;

    #[test]
    fn heat_weights_mentions_links_and_files() {
        assert_eq!(heat("selam", 0), 1);
        assert_eq!(heat("<@1> <@2>", 0), 2);
        assert_eq!(heat("<@1> <@2> <@3>", 0), 3);
        assert_eq!(heat("bak https://x.com", 1), 3);
        assert_eq!(heat("@everyone https://a https://b https://c", 3), 5);
    }
}
