//! Sunucu etiketi (Server Tag) rolü: üye bu sunucunun etiketini profilinde taşıyorsa rol alır, çıkarınca rol alınır.
//!
//! Etiket bilgisi kullanıcı nesnesinin `primary_guild` alanındadır. Gateway bu alanı üye güncelleme olaylarında
//! güvenilir biçimde göndermediği için asıl kaynak mesaj yazarıdır: mesaj başına yalnızca bellekte karşılaştırma
//! yapılır (etiket var mı, rol var mı); ağ çağrısı yalnızca ikisi uyuşmadığında olur. Panelden açılırsa son 7 günde
//! aktif üyeler saatte en fazla N kişi olacak biçimde `GET /users/{id}` ile de taranır.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{self as serenity, ChannelId, CreateMessage, GuildId, Mentionable, RoleId, User, UserId};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, info, warn};

use crate::data::Data;
use crate::settings::PluginConfig;

pub const DEFAULT_THANKS: &str = "💜 {kullanıcı}, sunucu etiketimizi taktığın için teşekkürler!";
/// Aynı üye için bu süre içinde ikinci kez işlem yapılmaz (art arda mesajlarda rol iki kez verilmesin).
const RECENT: Duration = Duration::from_secs(120);
const RECENT_CAP: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerTagSettings {
    pub enabled: bool,
    /// Etiketi taşıyanlara verilen rol.
    pub role: Option<u64>,
    /// Teşekkür mesajının gittiği kanal; boşsa teşekkür yok.
    pub thanks_channel: Option<u64>,
    pub thanks_message: Option<String>,
    /// Takma / çıkarma kayıtlarının yazıldığı kanal; boşsa log yok.
    pub log_channel: Option<u64>,
    /// Son 7 günde aktif üyeleri arka planda tara.
    pub scan: bool,
    /// Saatte en fazla bu kadar üye taranır.
    pub scan_per_hour: u32,
}

impl Default for ServerTagSettings {
    fn default() -> Self {
        Self { enabled: false, role: None, thanks_channel: None, thanks_message: None, log_channel: None, scan: false, scan_per_hour: 100 }
    }
}

impl PluginConfig for ServerTagSettings {
    const KEY: &'static str = "sunucu_etiketi";
}

/// Kullanıcı bu sunucunun etiketini taşıyor mu? Alan hiç gelmediyse `None` (bilinmiyor; dokunma).
pub fn wears(user: &User, guild_id: GuildId) -> Option<bool> {
    user.primary_guild.as_ref().map(|p| p.identity_guild_id == Some(guild_id) && p.identity_enabled == Some(true))
}

/// Yapılacak iş: rol ver (`Some(true)`), rol al (`Some(false)`) ya da hiçbir şey.
fn change(wearing: Option<bool>, has_role: bool) -> Option<bool> {
    match wearing {
        Some(true) if !has_role => Some(true),
        Some(false) if has_role => Some(false),
        _ => None,
    }
}

static RECENTLY: LazyLock<DashMap<(GuildId, UserId), Instant>> = LazyLock::new(DashMap::new);

fn acted_recently(guild_id: GuildId, user: UserId) -> bool {
    if RECENTLY.len() > RECENT_CAP {
        RECENTLY.retain(|_, at| at.elapsed() < RECENT);
    }
    let now = Instant::now();
    let mut fresh = true;
    RECENTLY
        .entry((guild_id, user))
        .and_modify(|at| {
            if at.elapsed() < RECENT {
                fresh = false;
            } else {
                *at = now;
            }
        })
        .or_insert(now);
    !fresh
}

/// Mesaj ya da üye güncellemesi: etiket durumu rolle uyuşmuyorsa düzeltir. Kapalıyken yalnızca bellekteki ayar okunur.
pub async fn sync(ctx: &serenity::Context, data: &Data, guild_id: GuildId, user: &User, roles: &[RoleId]) {
    if user.bot {
        return;
    }
    let wearing = wears(user, guild_id);
    if wearing.is_none() {
        return;
    }
    let Ok(settings) = data.settings.get::<ServerTagSettings>(&data.db, guild_id).await else {
        return;
    };
    let Some(role) = settings.role.filter(|_| settings.enabled).map(RoleId::new) else {
        return;
    };
    let Some(give) = change(wearing, roles.contains(&role)) else {
        return;
    };
    if acted_recently(guild_id, user.id) {
        return;
    }
    apply(ctx, guild_id, user.id, role, give, &settings).await;
}

async fn apply(ctx: &serenity::Context, guild_id: GuildId, user: UserId, role: RoleId, give: bool, settings: &ServerTagSettings) {
    let result = if give {
        crate::net::twice(|| ctx.http.add_member_role(guild_id, user, role, Some("Sunucu etiketini taktı"))).await
    } else {
        crate::net::twice(|| ctx.http.remove_member_role(guild_id, user, role, Some("Sunucu etiketini çıkardı"))).await
    };
    if let Err(e) = result {
        warn!(guild = %guild_id, user = %user, error = %e, "Sunucu etiketi rolü güncellenemedi (botun rolü bu rolün üstünde mi?)");
        return;
    }
    info!(guild = %guild_id, user = %user, give, "Sunucu etiketi rolü güncellendi");
    if let Some(channel) = settings.log_channel.map(ChannelId::new) {
        let text = if give { format!("🏷️ {} sunucu etiketini taktı, {} verildi.", user.mention(), role.mention()) } else { format!("🏷️ {} sunucu etiketini çıkardı, {} alındı.", user.mention(), role.mention()) };
        send(ctx, channel, text, None).await;
    }
    if give {
        if let Some(channel) = settings.thanks_channel.map(ChannelId::new) {
            let template = settings.thanks_message.as_deref().filter(|m| !m.trim().is_empty()).unwrap_or(DEFAULT_THANKS);
            let text = template.replace("{kullanıcı}", &user.mention().to_string()).replace("{kullanici}", &user.mention().to_string());
            send(ctx, channel, text, Some(user)).await;
        }
    }
}

async fn send(ctx: &serenity::Context, channel: ChannelId, text: String, ping: Option<UserId>) {
    let mentions = serenity::CreateAllowedMentions::new().users(ping.into_iter().collect::<Vec<_>>());
    if let Err(e) = channel.send_message(&ctx.http, CreateMessage::new().content(text).allowed_mentions(mentions)).await {
        debug!(channel = %channel, error = %e, "Sunucu etiketi mesajı gönderilemedi");
    }
}

/// Etiketi taşıyan ve rolü olan üye sayısı (önbellekten; mesaj yazmamış üyeler bilinmeyebilir).
pub fn counts(ctx: &serenity::Context, guild_id: GuildId, role: Option<RoleId>) -> (usize, usize) {
    let Some(guild) = ctx.cache.guild(guild_id) else {
        return (0, 0);
    };
    let wearing = guild.members.values().filter(|m| wears(&m.user, guild_id) == Some(true)).count();
    let with_role = role.map_or(0, |role| guild.members.values().filter(|m| m.roles.contains(&role)).count());
    (wearing, with_role)
}

/// Sıradaki taranacak üyeler: son 7 günde mesaj yazmış ya da seste olmuş, `offset`'ten başlayarak.
async fn active_members(db: &PgPool, guild_id: GuildId, offset: i64, limit: i64) -> anyhow::Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT user_id FROM member_daily_stats WHERE guild_id = $1 AND stat_date > CURRENT_DATE - 7
         ORDER BY user_id OFFSET $2 LIMIT $3",
    )
    .bind(crate::db::snowflake(guild_id.get())?)
    .bind(offset)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// Sunucu başına tarama konumu (bellekte; yeniden başlatınca baştan başlar).
static SCAN_OFFSET: LazyLock<DashMap<GuildId, i64>> = LazyLock::new(DashMap::new);

async fn scan_guild(ctx: &serenity::Context, db: &PgPool, guild_id: GuildId, settings: &ServerTagSettings) -> anyhow::Result<()> {
    let Some(role) = settings.role.map(RoleId::new) else {
        return Ok(());
    };
    let limit = i64::from(settings.scan_per_hour.clamp(10, 1000));
    let offset = SCAN_OFFSET.get(&guild_id).map_or(0, |o| *o);
    let mut users = active_members(db, guild_id, offset, limit).await?;
    if users.is_empty() && offset > 0 {
        // Liste bitti; baştan başla.
        users = active_members(db, guild_id, 0, limit).await?;
        SCAN_OFFSET.insert(guild_id, 0);
    }
    // Saat içine yayılır; serenity'nin hız sınırlayıcısı 429'ları ayrıca bekletir.
    let gap = Duration::from_secs(3600 / u64::try_from(limit).unwrap_or(100).max(1)).min(Duration::from_secs(30));
    for user in users {
        // Üye başına ilerler: tur yarıda kesilirse kalanlar atlanmaz.
        *SCAN_OFFSET.entry(guild_id).or_insert(0) += 1;
        let Some(user) = u64::try_from(user).ok().filter(|u| *u != 0).map(UserId::new) else { continue };
        let roles = ctx.cache.guild(guild_id).and_then(|g| g.members.get(&user).map(|m| m.roles.clone()));
        // Sunucudan ayrılmış üye atlanır.
        let Some(roles) = roles else { continue };
        match ctx.http.get_user(user).await {
            Ok(fetched) => {
                if let Some(give) = change(wears(&fetched, guild_id), roles.contains(&role)) {
                    apply(ctx, guild_id, user, role, give, settings).await;
                }
            }
            Err(e) => debug!(user = %user, error = %e, "Sunucu etiketi taraması: kullanıcı alınamadı"),
        }
        tokio::time::sleep(gap).await;
    }
    Ok(())
}

/// Saatlik tarama döngüsü. Taramayı açan sunucu yoksa yalnızca ayarlar okunur.
pub fn spawn(ctx: serenity::Context, db: PgPool, settings: crate::settings::PluginSettings) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            crate::supervise::round("sunucu etiketi taraması", Duration::from_secs(3500), async {
                // Bir sunucunun taraması bir saate yayılır; sırayla yapılsa öbür sunuculara sıra gelmezdi.
                let scans = ctx.cache.guilds().into_iter().map(|guild_id| {
                    let (ctx, db, settings) = (&ctx, &db, &settings);
                    async move {
                        let Ok(current) = settings.get::<ServerTagSettings>(db, guild_id).await else { return };
                        if !(current.enabled && current.scan) {
                            return;
                        }
                        if let Err(e) = scan_guild(ctx, db, guild_id, &current).await {
                            warn!(guild = %guild_id, error = ?e, "Sunucu etiketi taraması başarısız");
                        }
                    }
                });
                poise::futures_util::future::join_all(scans).await;
            })
            .await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decides_only_on_known_mismatch() {
        assert_eq!(change(Some(true), false), Some(true));
        assert_eq!(change(Some(false), true), Some(false));
        assert_eq!(change(Some(true), true), None);
        assert_eq!(change(None, true), None);
    }

    #[test]
    fn reads_primary_guild() -> Result<(), serde_json::Error> {
        let user = |pg: serde_json::Value| serde_json::from_value::<User>(serde_json::json!({ "id": "5", "username": "a", "primary_guild": pg }));
        let guild = GuildId::new(42);
        assert_eq!(wears(&user(serde_json::json!({ "identity_guild_id": "42", "identity_enabled": true, "tag": "AX" }))?, guild), Some(true));
        assert_eq!(wears(&user(serde_json::json!({ "identity_guild_id": "42", "identity_enabled": false }))?, guild), Some(false));
        assert_eq!(wears(&user(serde_json::json!({ "identity_guild_id": "7", "identity_enabled": true }))?, guild), Some(false));
        assert_eq!(wears(&user(serde_json::Value::Null)?, guild), None);
        Ok(())
    }

    #[test]
    fn repeated_actions_are_suppressed() {
        let (g, u) = (GuildId::new(1), UserId::new(99));
        assert!(!acted_recently(g, u));
        assert!(acted_recently(g, u));
    }
}
