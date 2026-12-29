//! Yapay zekâ kotası: `/yaz`, `/hayal-et` ve karakter cevapları için role göre aylık sınır.
//!
//! Sayaçlar Redis'te ay ay tutulur (`yz-kota:{sunucu}:{YYYYMM}` üye → kullanım, `yz-kota-tur:…` tür → kullanım);
//! 40 gün sonra kendiliğinden silinir. Kota yoksa (varsayılan) hiçbir sınır uygulanmaz.

use poise::serenity_prelude::{GuildId, RoleId, UserId};
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};

use super::characters::AiSettings;

pub const MAX_QUOTAS: usize = 20;
const TTL_SECS: u64 = 40 * 86_400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleQuota {
    pub role: u64,
    /// Aylık kullanım; -1 = sınırsız.
    pub monthly: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Write,
    Image,
    Chat,
}

impl Use {
    pub const ALL: [Self; 3] = [Self::Write, Self::Image, Self::Chat];

    pub fn key(self) -> &'static str {
        match self {
            Self::Write => "yaz",
            Self::Image => "resim",
            Self::Chat => "sohbet",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Write => "/yaz",
            Self::Image => "/hayal-et",
            Self::Chat => "Sohbet / karakter cevabı",
        }
    }
}

/// Üyenin aylık sınırı: rollerinin kotalarından en cömerdi, rol kotası yoksa sunucunun varsayılanı.
/// `None` = sınırsız.
pub fn limit_for(settings: &AiSettings, roles: &[RoleId]) -> Option<i32> {
    let matched: Vec<i32> = settings.quotas.iter().filter(|q| roles.iter().any(|r| r.get() == q.role)).map(|q| q.monthly).collect();
    let limit = if matched.is_empty() { settings.default_quota } else { Some(if matched.contains(&-1) { -1 } else { matched.into_iter().max().unwrap_or(0) }) };
    limit.filter(|l| *l >= 0)
}

pub fn month(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix + crate::tz::TURKEY_OFFSET_SECS, 0).map_or_else(String::new, |d| d.format("%Y%m").to_string())
}

pub enum Quota {
    Allowed,
    Exceeded { limit: i32 },
}

/// Bir kullanım düşer; sınır aşıldıysa geri alınır ve `Exceeded` döner. Redis hatasında izin verilir.
pub async fn consume(redis: &ConnectionManager, settings: &AiSettings, guild_id: GuildId, user: UserId, roles: &[RoleId], kind: Use) -> Quota {
    let limit = limit_for(settings, roles);
    let month = month(poise::serenity_prelude::Timestamp::now().unix_timestamp());
    let users = format!("yz-kota:{guild_id}:{month}");
    let kinds = format!("yz-kota-tur:{guild_id}:{month}");
    let mut conn = redis.clone();
    let used: i64 = match redis::cmd("HINCRBY").arg(&users).arg(user.get()).arg(1).query_async(&mut conn).await {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!(error = %e, "YZ kotası okunamadı");
            return Quota::Allowed;
        }
    };
    if let Some(limit) = limit {
        if used > i64::from(limit) {
            let _: redis::RedisResult<i64> = redis::cmd("HINCRBY").arg(&users).arg(user.get()).arg(-1).query_async(&mut conn).await;
            return Quota::Exceeded { limit };
        }
    }
    let _: redis::RedisResult<()> = redis::pipe()
        .cmd("HINCRBY").arg(&kinds).arg(kind.key()).arg(1).ignore()
        .cmd("EXPIRE").arg(&users).arg(TTL_SECS).ignore()
        .cmd("EXPIRE").arg(&kinds).arg(TTL_SECS).ignore()
        .query_async(&mut conn)
        .await;
    Quota::Allowed
}

/// Bu ayın kullanımı: (tür → sayı, en çok kullanan 10 üye).
pub async fn usage(redis: &ConnectionManager, guild_id: GuildId) -> (Vec<(Use, i64)>, Vec<(u64, i64)>) {
    let month = month(poise::serenity_prelude::Timestamp::now().unix_timestamp());
    let mut conn = redis.clone();
    let kinds: std::collections::HashMap<String, i64> = redis::cmd("HGETALL").arg(format!("yz-kota-tur:{guild_id}:{month}")).query_async(&mut conn).await.unwrap_or_default();
    let users: std::collections::HashMap<u64, i64> = redis::cmd("HGETALL").arg(format!("yz-kota:{guild_id}:{month}")).query_async(&mut conn).await.unwrap_or_default();
    let mut top: Vec<(u64, i64)> = users.into_iter().filter(|(_, n)| *n > 0).collect();
    top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    top.truncate(10);
    (Use::ALL.iter().map(|k| (*k, kinds.get(k.key()).copied().unwrap_or(0))).collect(), top)
}

/// Üyeye gösterilecek kota uyarısı.
pub fn exceeded_text(limit: i32) -> String {
    format!("📉 Bu ayki yapay zekâ kotanı doldurdun ({limit} kullanım). Kota her ayın 1'inde yenilenir.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(default: Option<i32>, quotas: &[(u64, i32)]) -> AiSettings {
        AiSettings { default_quota: default, quotas: quotas.iter().map(|(role, monthly)| RoleQuota { role: *role, monthly: *monthly }).collect(), ..AiSettings::default() }
    }

    #[test]
    fn picks_most_generous_role() {
        let s = settings(Some(10), &[(1, 50), (2, 200), (3, -1)]);
        assert_eq!(limit_for(&s, &[]), Some(10));
        assert_eq!(limit_for(&s, &[RoleId::new(1)]), Some(50));
        assert_eq!(limit_for(&s, &[RoleId::new(1), RoleId::new(2)]), Some(200));
        assert_eq!(limit_for(&s, &[RoleId::new(1), RoleId::new(3)]), None);
        assert_eq!(limit_for(&settings(None, &[]), &[]), None);
        assert_eq!(limit_for(&settings(Some(-1), &[]), &[]), None);
    }

    #[test]
    fn month_key() {
        // 2026-11-30 22:00 UTC = 1 Aralık 01:00 Türkiye.
        assert_eq!(month(1_796_076_000), "202612");
        assert_eq!(month(1_796_076_000 - 3601), "202611");
    }
}
