//! Discord'un olay eylemleri (incident actions): sunucunun davetlerini ve üyeler arası özel mesajları süreli durdurur.
//! Panik modu bunları kanal kilidiyle birlikte açar; `/koruma baskın-bitir` ve kilit açma kapatır.
//! Ayrıca Discord'un kendi baskın / DM spam tespiti (`incidents_data`) GUILD_UPDATE ile gelince olay kanalına bildirilir.
//!
//! serenity 0.12'de bu uç nokta yok: `PUT /guilds/{id}/incident-actions` ham istekle gönderilir. Discord en fazla
//! 24 saat ileriye izin verir. Gövde iki alanı birden yazar; değiştirilmeyen alan önbellekteki değeriyle korunur.

use std::time::Duration;

use poise::serenity_prelude::{self as serenity, GuildId, IncidentsData, Timestamp};
use serde_json::json;
use tracing::{info, warn};

use crate::data::Data;

/// Discord'un izin verdiği en uzun süre.
pub const MAX_SECS: i64 = 24 * 3600;
const TIMEOUT: Duration = Duration::from_secs(10);

/// Bir eylemin yeni hâli: dokunma, şu ana kadar durdur ya da kaldır.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Keep,
    PauseFor(i64),
    Clear,
}

/// Önbellekteki geçerli değer ve istenen değişiklikten gönderilecek ISO 8601 değeri (`None` = kapalı).
fn resolve(current: Option<Timestamp>, change: Change, now: i64) -> Option<String> {
    match change {
        Change::Keep => current.filter(|t| t.unix_timestamp() > now).map(|t| t.to_string()),
        Change::Clear => None,
        Change::PauseFor(secs) => {
            let until = now + secs.clamp(60, MAX_SECS);
            // Zaten daha uzun süre durdurulmuşsa kısaltma.
            let until = current.map_or(until, |t| t.unix_timestamp().max(until));
            Timestamp::from_unix_timestamp(until).ok().map(|t| t.to_string())
        }
    }
}

fn current(ctx: &serenity::Context, guild_id: GuildId) -> Option<IncidentsData> {
    ctx.cache.guild(guild_id).and_then(|g| g.incidents_data)
}

/// Davetleri ve/veya özel mesajları durdurur ya da açar. `MANAGE_GUILD` izni gerekir.
pub async fn apply(ctx: &serenity::Context, data: &Data, guild_id: GuildId, invites: Change, dms: Change) -> anyhow::Result<()> {
    let now = Timestamp::now().unix_timestamp();
    let cur = current(ctx, guild_id);
    let body = json!({
        "invites_disabled_until": resolve(cur.and_then(|c| c.invites_disabled_until), invites, now),
        "dms_disabled_until": resolve(cur.and_then(|c| c.dms_disabled_until), dms, now),
    });
    let token = ctx.http.token();
    let auth = if token.starts_with("Bot ") { token.to_owned() } else { format!("Bot {token}") };
    let response = data
        .http_client
        .put(format!("https://discord.com/api/v10/guilds/{guild_id}/incident-actions"))
        .header("Authorization", auth)
        .header("X-Audit-Log-Reason", "AxBot koruma")
        .json(&body)
        .timeout(TIMEOUT)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        anyhow::bail!("Discord olay eylemi reddedildi ({status}): {}", text.chars().take(200).collect::<String>());
    }
    info!(guild = %guild_id, %body, "Olay eylemleri güncellendi");
    Ok(())
}

/// Panik bitince ya da kilit açılınca: botun açtığı durdurmaları kaldırır. Hata loglanır, akışı durdurmaz.
pub async fn clear(ctx: &serenity::Context, data: &Data, guild_id: GuildId) -> bool {
    let active = current(ctx, guild_id).is_some_and(|c| {
        let now = Timestamp::now().unix_timestamp();
        [c.invites_disabled_until, c.dms_disabled_until].iter().flatten().any(|t| t.unix_timestamp() > now)
    });
    if !active {
        return false;
    }
    match apply(ctx, data, guild_id, Change::Clear, Change::Clear).await {
        Ok(()) => true,
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "Davet / DM durdurması kaldırılamadı");
            false
        }
    }
}

/// Discord'un kendi tespitlerinden yeni olanlar: (baskın, DM spam). Önceki hâl önbellekte yoksa Redis ile tekrar önlenir.
fn detected(old: Option<&IncidentsData>, new: &IncidentsData) -> [(&'static str, Option<Timestamp>); 2] {
    let fresh = |before: Option<Timestamp>, after: Option<Timestamp>| after.filter(|a| before.is_none_or(|b| b != *a));
    [
        ("raid", fresh(old.and_then(|o| o.raid_detected_at), new.raid_detected_at)),
        ("dm_spam", fresh(old.and_then(|o| o.dm_spam_detected_at), new.dm_spam_detected_at)),
    ]
}

/// GUILD_UPDATE: Discord baskın ya da DM spam'i tespit ettiyse olay kanalına bildirir; ayar açıksa panik modunu başlatır.
pub async fn on_guild_update(ctx: &serenity::Context, data: &Data, guild_id: GuildId, old: Option<IncidentsData>, new: Option<IncidentsData>) {
    let Some(new) = new else { return };
    for (kind, at) in detected(old.as_ref(), &new) {
        let Some(at) = at else { continue };
        // Aynı tespit birden çok GUILD_UPDATE'te tekrar gelebilir: bir kez bildirilir.
        let mut conn = data.redis.clone();
        let first: redis::RedisResult<Option<String>> = redis::cmd("SET")
            .arg(format!("incident:{guild_id}:{kind}:{}", at.unix_timestamp()))
            .arg(1)
            .arg("NX")
            .arg("EX")
            .arg(MAX_SECS)
            .query_async(&mut conn)
            .await;
        if !matches!(first, Ok(Some(_))) {
            continue;
        }
        let (title, what) = if kind == "raid" {
            ("🚨 Discord baskın tespit etti", "Discord bu sunucuda olağan dışı bir katılım dalgası (baskın) tespit etti.")
        } else {
            ("🚨 Discord DM spam'i tespit etti", "Discord bu sunucunun üyelerine yoğun özel mesaj spam'i tespit etti.")
        };
        let gate = data.settings.get::<crate::gate::GateSettings>(&data.db, guild_id).await.ok();
        let panics = gate.as_ref().is_some_and(|g| g.enabled && g.panic && g.panic_on_discord_alert);
        let next = if panics {
            "Ayar açık olduğu için panik modu başlatılıyor."
        } else {
            "Panik modunu otomatik başlatmak için panel → Giriş kapısı → \"Discord'un tespitinde panik modunu başlat\"."
        };
        crate::eventlog::alert(ctx, data, guild_id, title, format!("{what} <t:{}:R>\n{next}", at.unix_timestamp())).await;
        if panics {
            crate::gate::panic(ctx, data, guild_id, if kind == "raid" { "Discord baskın tespit etti" } else { "Discord DM spam'i tespit etti" }).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_keeps_extends_and_clears() -> Result<(), Box<dyn std::error::Error>> {
        let now = 1_800_000_000;
        let later = Timestamp::from_unix_timestamp(now + 7200)?;
        let past = Timestamp::from_unix_timestamp(now - 10)?;
        assert_eq!(resolve(Some(later), Change::Keep, now), Some(later.to_string()));
        assert_eq!(resolve(Some(past), Change::Keep, now), None);
        assert_eq!(resolve(None, Change::Keep, now), None);
        assert_eq!(resolve(Some(later), Change::Clear, now), None);
        // 10 dk istenir ama zaten 2 saat durdurulmuş: kısaltılmaz.
        assert_eq!(resolve(Some(later), Change::PauseFor(600), now), Some(later.to_string()));
        // 24 saatten uzun istek 24 saate indirilir.
        let max = Timestamp::from_unix_timestamp(now + MAX_SECS)?;
        assert_eq!(resolve(None, Change::PauseFor(10 * MAX_SECS), now), Some(max.to_string()));
        Ok(())
    }

    #[test]
    fn only_new_detections_are_reported() -> Result<(), Box<dyn std::error::Error>> {
        let at = Timestamp::from_unix_timestamp(1_800_000_000)?;
        let raid = |t: Option<Timestamp>| -> Result<IncidentsData, serde_json::Error> {
            serde_json::from_value(json!({ "invites_disabled_until": null, "dms_disabled_until": null, "raid_detected_at": t }))
        };
        assert_eq!(detected(None, &raid(Some(at))?)[0].1, Some(at));
        assert_eq!(detected(Some(&raid(Some(at))?), &raid(Some(at))?)[0].1, None);
        assert_eq!(detected(None, &raid(None)?)[1].1, None);
        Ok(())
    }
}
