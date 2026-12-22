//! Müzik çalınan ses kanalının bit hızı: bot girince sunucunun izin verdiği en yükseğe çekilir,
//! ayrılınca eski değerine döner. Eski değer Redis'te de tutulur; bot çökse bile açılışta geri yazılır.

use std::sync::Arc;

use poise::serenity_prelude::{self as serenity, ChannelId, EditChannel, GuildId, Http, PremiumTier};
use redis::aio::ConnectionManager;
use tracing::{info, warn};

use super::Shared;

const KEY_PREFIX: &str = "axbot:music:bitrate:";
/// Kanal okunamazsa kodlayıcının kullanacağı bit hızı.
pub const FALLBACK: u32 = 128_000;

/// Yükseltilmiş kanal: ayrılınca `original` geri yazılır.
pub struct Boost {
    channel: ChannelId,
    original: u32,
    /// Kanalın şimdiki (yükseltilmiş) değeri.
    bitrate: u32,
    http: Arc<Http>,
}

/// Discord'un takviye seviyesine göre ses kanalı üst sınırı.
pub fn max_for(tier: PremiumTier, vip_regions: bool) -> u32 {
    if vip_regions {
        return 384_000;
    }
    match tier {
        PremiumTier::Tier1 => 128_000,
        PremiumTier::Tier2 => 256_000,
        PremiumTier::Tier3 => 384_000,
        _ => 96_000,
    }
}

fn key(channel: ChannelId) -> String {
    format!("{KEY_PREFIX}{channel}")
}

async fn saved(redis: Option<&ConnectionManager>, channel: ChannelId) -> Option<u32> {
    let mut conn = redis?.clone();
    redis::cmd("GET").arg(key(channel)).query_async::<Option<u32>>(&mut conn).await.ok().flatten()
}

async fn save(redis: Option<&ConnectionManager>, channel: ChannelId, original: u32) {
    if let Some(redis) = redis {
        let mut conn = redis.clone();
        let _: Result<(), _> = redis::cmd("SET").arg(key(channel)).arg(original).query_async(&mut conn).await;
    }
}

async fn forget(redis: Option<&ConnectionManager>, channel: ChannelId) {
    if let Some(redis) = redis {
        let mut conn = redis.clone();
        let _: Result<(), _> = redis::cmd("DEL").arg(key(channel)).query_async(&mut conn).await;
    }
}

#[allow(clippy::result_large_err)]
async fn set(http: &Http, channel: ChannelId, bitrate: u32, reason: &str) -> serenity::Result<()> {
    crate::net::twice(|| channel.edit(http, EditChannel::new().bitrate(bitrate).audit_log_reason(reason))).await?;
    Ok(())
}

/// Asıl bit hızını geri yazar. Discord'a ulaşılamadıysa kayıt durur: sonraki açılışta ya da bot kanala yeniden girince
/// asıl değer bilinir, kanal yüksekte kalmaz. Kanal silindiyse ya da yetki yoksa kayıt da silinir.
async fn put_back(http: &Http, redis: Option<&ConnectionManager>, channel: ChannelId, original: u32) {
    let result = set(http, channel, original, "Müzik bitti: bit hızı eski değerine döndü").await;
    match &result {
        Ok(()) => info!(channel = %channel, to = original, "Kanal bit hızı geri alındı"),
        Err(e) => warn!(channel = %channel, error = %e, "Kanal bit hızı geri alınamadı"),
    }
    if result.as_ref().err().is_none_or(crate::net::refused) {
        forget(redis, channel).await;
    }
}

impl Shared {
    /// Kanalı en yüksek bit hızına çeker; kodlayıcının kullanacağı bit hızını döner (kanalın geçerli değeri).
    pub(crate) async fn boost_bitrate(&self, http: &Arc<Http>, guild_id: GuildId, channel_id: ChannelId) -> u32 {
        if let Some(boost) = self.boosted.get(&guild_id) {
            if boost.channel == channel_id {
                return boost.bitrate;
            }
        }
        // Başka kanala taşındıysa eskisi geri alınır.
        self.restore_bitrate(guild_id).await;

        let Ok(serenity::Channel::Guild(channel)) = channel_id.to_channel(http.as_ref()).await else {
            return FALLBACK;
        };
        let Some(current) = channel.bitrate else { return FALLBACK };
        let Ok(guild) = guild_id.to_partial_guild(http.as_ref()).await else {
            return current;
        };
        let max = max_for(guild.premium_tier, guild.features.iter().any(|f| f == "VIP_REGIONS"));
        let redis = self.redis.as_ref();
        // Önceki oturumda geri yazılamadıysa asıl değer Redis'tedir (kanal şu an yükseltilmiş olabilir).
        let original = saved(redis, channel_id).await.unwrap_or(current);
        if original >= max {
            forget(redis, channel_id).await;
            return current;
        }
        if current < max {
            save(redis, channel_id, original).await;
            if let Err(e) = set(http, channel_id, max, "Müzik kalitesi (bot ayrılınca eski değerine döner)").await {
                warn!(guild = %guild_id, channel = %channel_id, error = %e, "Kanal bit hızı yükseltilemedi (Kanalları Yönet izni?)");
                if crate::net::refused(&e) {
                    forget(redis, channel_id).await;
                }
                return current;
            }
            info!(guild = %guild_id, channel = %channel_id, from = original, to = max, "Kanal bit hızı yükseltildi");
        }
        self.boosted.insert(guild_id, Boost { channel: channel_id, original, bitrate: max, http: Arc::clone(http) });
        max
    }

    /// Bot ayrılınca kanalın bit hızını eski değerine döndürür.
    pub(crate) async fn restore_bitrate(&self, guild_id: GuildId) {
        let Some((_, boost)) = self.boosted.remove(&guild_id) else { return };
        put_back(&boost.http, self.redis.as_ref(), boost.channel, boost.original).await;
    }

    /// `restore_bitrate` gibi, ama Discord isteği arka planda (ayrılma / ses olayı beklemesin).
    /// Kayıt hemen silinir: hemen yeniden katılan bot kanalı yeniden yükseltir.
    pub(crate) fn restore_bitrate_later(&self, guild_id: GuildId) {
        // Bütün ayrılma yolları buradan geçer; ses kanalı durumu da silinir.
        self.clear_status(guild_id);
        if let Some((_, boost)) = self.boosted.remove(&guild_id) {
            let redis = self.redis.clone();
            tokio::spawn(async move { put_back(&boost.http, redis.as_ref(), boost.channel, boost.original).await });
        }
    }
}

impl Shared {
    /// Arka planda kanalı yükseltir ve kodlayıcıyı kanalın bit hızına ayarlar (katılma beklemesin).
    pub(crate) fn boost_bitrate_later(this: &Arc<Self>, http: &Arc<Http>, guild_id: GuildId, channel_id: ChannelId, call: Arc<tokio::sync::Mutex<songbird::Call>>) {
        // Sürmekte olan yükseltme aynı sunucunun tek `Call`'ını zaten ayarlayacak.
        if !this.boosting.insert(guild_id) {
            return;
        }
        let (this, http) = (Arc::clone(this), Arc::clone(http));
        tokio::spawn(async move {
            let bitrate = this.boost_bitrate(&http, guild_id, channel_id).await;
            this.boosting.remove(&guild_id);
            // Bu arada ayrıldıysa kanal yükseltilmiş kalmasın.
            if this.songbird.get(guild_id).is_none() {
                this.restore_bitrate(guild_id).await;
                return;
            }
            call.lock().await.set_bitrate(songbird::driver::Bitrate::Bits(i32::try_from(bitrate).unwrap_or(128_000)));
        });
    }
}

/// Açılışta: önceki oturumdan (çökme, kapatma) geri yazılamamış kanalları eski değerine döndürür.
pub async fn restore_leftovers(http: &Http, redis: &ConnectionManager) {
    let mut conn = redis.clone();
    let keys: Vec<String> = match redis::cmd("KEYS").arg(format!("{KEY_PREFIX}*")).query_async(&mut conn).await {
        Ok(keys) => keys,
        Err(e) => {
            warn!(error = %e, "Bekleyen kanal bit hızları okunamadı");
            return;
        }
    };
    for k in keys {
        let Some(channel) = k.strip_prefix(KEY_PREFIX).and_then(|id| id.parse::<u64>().ok()).filter(|id| *id != 0).map(ChannelId::new) else {
            continue;
        };
        if let Some(original) = saved(Some(redis), channel).await {
            put_back(http, Some(redis), channel, original).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_follow_boost_level() {
        assert_eq!(max_for(PremiumTier::Tier0, false), 96_000);
        assert_eq!(max_for(PremiumTier::Tier1, false), 128_000);
        assert_eq!(max_for(PremiumTier::Tier2, false), 256_000);
        assert_eq!(max_for(PremiumTier::Tier3, false), 384_000);
        assert_eq!(max_for(PremiumTier::Tier0, true), 384_000);
    }

    /// Ağ hatasında asıl değer unutulmaz; Discord geri çevirdiyse kayıt kalmaz.
    #[tokio::test]
    #[ignore = "gerçek Redis gerektirir (docker compose up)"]
    async fn live_bitrate_is_remembered() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let channel = ChannelId::new(1);
        for (status, left) in [(None, Some(64_000)), (Some("404 Not Found"), None)] {
            save(Some(&redis), channel, 64_000).await;
            put_back(&crate::net::tests::fake_discord(status).await?, Some(&redis), channel, 64_000).await;
            assert_eq!(saved(Some(&redis), channel).await, left, "{status:?}");
        }
        Ok(())
    }
}
