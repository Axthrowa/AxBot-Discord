//! Güvenlik paketi: giriş kapısı (profil fotoğrafsız hesap, yasaklı isim deseni) ve panik modu.

use poise::serenity_prelude::{self as serenity, GuildId, User};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::data::Data;
use crate::settings::PluginConfig;

pub const MAX_PATTERNS: usize = 25;
/// Panik taramasında "yeni giren" sayılan süre.
const SCAN_SECS: i64 = 10 * 60;
/// Panik taramasında "yeni hesap" sayılan yaş.
const NEW_ACCOUNT_DAYS: i64 = 7;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GateSettings {
    pub enabled: bool,
    /// Profil fotoğrafı olmayan hesaplar atılır.
    pub no_avatar: bool,
    pub patterns: Vec<NamePattern>,
    /// Baskın algılanınca ya da yıkım koruması tetiklenince sunucu kilitlenir.
    pub panic: bool,
    /// Panikte sunucu davetleri de Discord tarafında durdurulur (baskın modu süresince).
    pub pause_invites: bool,
    /// Panikte üyeler arası özel mesajlar da durdurulur.
    pub pause_dms: bool,
    /// Discord'un kendi baskın / DM spam tespiti gelince panik modu başlar.
    pub panic_on_discord_alert: bool,
}

impl Default for GateSettings {
    fn default() -> Self {
        Self { enabled: false, no_avatar: false, patterns: Vec::new(), panic: false, pause_invites: true, pause_dms: false, panic_on_discord_alert: false }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NamePattern {
    pub pattern: String,
}

impl PluginConfig for GateSettings {
    const KEY: &'static str = "giris_kapisi";
}

impl GateSettings {
    /// Üye kapıdan geçemiyorsa nedeni.
    pub fn reason(&self, user: &User) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if self.no_avatar && user.avatar.is_none() {
            return Some("Profil fotoğrafı yok".to_owned());
        }
        let names = [Some(user.name.as_str()), user.global_name.as_deref()];
        self.patterns
            .iter()
            .find(|p| names.iter().flatten().any(|name| matches(&p.pattern, name)))
            .map(|p| format!("İsim yasaklı desene uyuyor ({})", p.pattern))
    }
}

/// `*` herhangi bir metin demektir; `*` yoksa ismin içinde geçmesi yeter. Büyük/küçük harf farkı yok.
pub fn matches(pattern: &str, name: &str) -> bool {
    let (pattern, name) = (pattern.trim().to_lowercase(), name.to_lowercase());
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('*') {
        return name.contains(&pattern);
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    let Some(mut rest) = name.strip_prefix(first) else { return false };
    for middle in &parts[1..parts.len() - 1] {
        match rest.find(middle) {
            Some(i) => rest = &rest[i + middle.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// Panik modu: ayar açıksa sunucuyu kilitler, baskın modunu açar ve son girenleri tarayıp yetkililere bildirir.
pub async fn panic(ctx: &serenity::Context, data: &Data, guild_id: GuildId, why: &str) {
    let Ok(settings) = data.settings.get::<GateSettings>(&data.db, guild_id).await else { return };
    if !(settings.enabled && settings.panic) || crate::lockdown::is_locked(&data.redis, guild_id).await {
        return;
    }
    let exempt = data.settings.get::<crate::automod::rules::ModSettings>(&data.db, guild_id).await.map(|s| s.lockdown_exempt.clone()).unwrap_or_default();
    let locked = match crate::lockdown::lock_all(ctx, &data.redis, guild_id, &format!("Panik modu: {why}"), &exempt).await {
        Ok((done, _, failed)) => format!("{done} kanal kilitlendi{}", if failed > 0 { format!(", {failed} kanal kilitlenemedi") } else { String::new() }),
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "Panik modu: kilit başarısız");
            "kanallar kilitlenemedi".to_owned()
        }
    };
    if let Err(e) = crate::members::start_raid_mode(&data.redis, guild_id).await {
        warn!(guild = %guild_id, error = %e, "Panik modu: baskın modu açılamadı");
    }
    let paused = pause_discord(ctx, guild_id, &settings).await;

    let now = serenity::Timestamp::now().unix_timestamp();
    let recent: Vec<(serenity::UserId, bool)> = ctx.cache.guild(guild_id).map_or_else(Vec::new, |g| {
        g.members
            .values()
            .filter(|m| !m.user.bot && m.joined_at.is_some_and(|at| now - at.unix_timestamp() <= SCAN_SECS))
            .map(|m| (m.user.id, now - m.user.created_at().unix_timestamp() < NEW_ACCOUNT_DAYS * 86_400))
            .collect()
    });
    let fresh: Vec<String> = recent.iter().filter(|(_, new)| *new).take(15).map(|(id, _)| format!("<@{id}>")).collect();
    let scan = if recent.is_empty() {
        "Son 10 dakikada kimse girmedi.".to_owned()
    } else {
        format!(
            "Son 10 dakikada **{}** üye girdi, **{}** tanesi {NEW_ACCOUNT_DAYS} günden yeni hesap.{}",
            recent.len(),
            recent.iter().filter(|(_, new)| *new).count(),
            if fresh.is_empty() { String::new() } else { format!("\n{}", fresh.join(" ")) }
        )
    };
    crate::eventlog::alert(
        ctx,
        data,
        guild_id,
        "🚨 Panik modu",
        format!(
            "Sebep: {why}. {locked}; {} dakika boyunca {NEW_ACCOUNT_DAYS} günden yeni hesaplar atılacak.{paused}\n{scan}\n\
             Açmak için: `/koruma kilit durum:Kilidi aç` ve `/koruma baskın-bitir`",
            crate::members::RAID_MODE_SECS / 60
        ),
    )
    .await;
}

/// Ayara göre davetleri / özel mesajları Discord tarafında baskın modu süresince durdurur; duyuru için kısa metin döner.
async fn pause_discord(ctx: &serenity::Context, guild_id: GuildId, settings: &GateSettings) -> String {
    use crate::incidents::Change;
    if !settings.pause_invites && !settings.pause_dms {
        return String::new();
    }
    let secs = i64::try_from(crate::members::RAID_MODE_SECS).unwrap_or(crate::incidents::MAX_SECS);
    let pick = |on: bool| if on { Change::PauseFor(secs) } else { Change::Keep };
    let what = match (settings.pause_invites, settings.pause_dms) {
        (true, true) => "Davetler ve üyeler arası özel mesajlar",
        (true, false) => "Davetler",
        _ => "Üyeler arası özel mesajlar",
    };
    match crate::incidents::apply(ctx, guild_id, pick(settings.pause_invites), pick(settings.pause_dms)).await {
        Ok(()) => format!("\n{what} Discord tarafında aynı süre durduruldu."),
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "Panik modu: davet / DM durdurulamadı");
            format!("\n⚠️ {what} durdurulamadı (botun 'Sunucuyu Yönet' izni olmalı).")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_like_wildcards() {
        assert!(matches("free nitro", "Get FREE NITRO now"));
        assert!(matches("discord*mod", "discord_mod"));
        assert!(matches("*bot", "spambot"));
        assert!(!matches("*bot", "botspam"));
        assert!(matches("bot*", "botspam"));
        assert!(matches("a*b*c", "axxbyyc"));
        assert!(!matches("a*a", "a"));
        assert!(!matches("  ", "herkes"));
    }
}
