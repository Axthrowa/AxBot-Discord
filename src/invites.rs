//! Davet takibi: yeni üyenin hangi davet bağlantısıyla (kimin davetiyle) geldiğini bulur.
//!
//! Discord bunu doğrudan söylemez; davetlerin kullanım sayıları bellekte tutulur ve her girişte
//! yeniden okunup karşılaştırılır (kullanımı artan davet = kullanılan davet). Bunun için botun
//! "Sunucuyu Yönet" izni olmalı. Aynı anda gelen girişler karışmasın diye girişler sıraya alınır.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use dashmap::DashMap;
use poise::serenity_prelude::{self as serenity, GuildId, Member, UserId};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::db::snowflake;
use crate::guild_config::to_id;
use crate::settings::{PluginConfig, PluginSettings};

/// Sunucu bazlı yapılandırılabilir davet koruma kuralları.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InviteSettings {
    /// Bu günden yeni hesaplar sahte işaretlenir.
    pub fake_account_days: u32,
    /// Katıldıktan sonra bu dakika içinde ayrılanlar sahte işaretlenir.
    pub quick_leave_mins: u32,
    /// Belirli davetle girene verilen roller (aynı koda birden çok satır olabilir).
    pub invite_roles: Vec<InviteRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRole {
    /// Davet kodu (discord.gg/ sonrası).
    pub code: String,
    pub role: u64,
}

pub const MAX_INVITE_ROLES: usize = 25;

impl Default for InviteSettings {
    fn default() -> Self {
        Self {
            fake_account_days: 7,
            quick_leave_mins: 10,
            invite_roles: Vec::new(),
        }
    }
}

/// Panelden girilen davet bağlantısını ya da kodunu koda çevirir.
pub fn invite_code(raw: &str) -> Result<String, &'static str> {
    let raw = raw.trim().trim_end_matches('/');
    let code = raw.rsplit('/').next().unwrap_or(raw);
    if (2..=32).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Ok(code.to_owned())
    } else {
        Err("davet")
    }
}

impl PluginConfig for InviteSettings {
    const KEY: &'static str = "invites";
}

impl InviteSettings {
    /// Bu davetle girene verilecek roller.
    pub fn roles_for(&self, code: &str) -> Vec<u64> {
        self.invite_roles.iter().filter(|r| r.code == code && r.role != 0).map(|r| r.role).collect()
    }

    #[must_use]
    pub fn is_fake_age(&self, account_age_days: i64) -> bool {
        account_age_days < i64::from(self.fake_account_days)
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_quick_leave(&self, joined_at_epoch: i64, left_at_epoch: i64) -> bool {
        let diff_secs = left_at_epoch.saturating_sub(joined_at_epoch);
        diff_secs < (i64::from(self.quick_leave_mins) * 60)
    }
}

#[derive(Debug, Clone)]
struct CachedInvite {
    uses: u64,
    inviter: Option<UserId>,
    /// `uses` içinde olup henüz bir üyeye yazılmayan girişler (aynı anda birkaç kişi girince).
    unclaimed: u64,
    /// Bir kullanımı kaldı: kullanılınca Discord daveti siler. Öbür davetler yalnız süresi dolunca ya da elle silinince kaybolur.
    last: bool,
}

impl CachedInvite {
    fn new(uses: u64, max_uses: u8, inviter: Option<UserId>) -> Self {
        Self { uses, inviter, unclaimed: 0, last: max_uses > 0 && uses + 1 >= u64::from(max_uses) }
    }
}

/// Son girişten bu kadar sonra yazılmamış kullanım başkasına sayılmaz (üyesi görülmemiştir).
const BURST: std::time::Duration = std::time::Duration::from_secs(10);

/// Girişte bulunan davet.
#[derive(Debug, Clone)]
pub struct UsedInvite {
    pub code: String,
    pub inviter: Option<UserId>,
}

#[derive(Default)]
pub struct Invites {
    cache: DashMap<GuildId, HashMap<String, CachedInvite>>,
    /// Sunucunun son giriş anı; kilidi o sunucunun girişlerini sıraya da sokar (öbür sunucular beklemez).
    joins: DashMap<GuildId, Arc<Mutex<Option<Instant>>>>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct InviteStats {
    /// Hâlâ sunucuda olan, sahte olmayan davetler.
    pub active: i64,
    pub left: i64,
    pub fake: i64,
}

impl Invites {
    /// Sunucunun davetlerini okuyup önbelleğe alır (açılışta ve bot sunucuya eklenince).
    pub async fn refresh(&self, http: &serenity::Http, guild_id: GuildId) {
        match guild_id.invites(http).await {
            Ok(list) => {
                let map = list
                    .into_iter()
                    .map(|i| (i.code, CachedInvite::new(i.uses, i.max_uses, i.inviter.map(|u| u.id))))
                    .collect();
                self.cache.insert(guild_id, map);
            }
            Err(e) => debug!(guild = %guild_id, error = %e, "Davetler okunamadı ('Sunucuyu Yönet' izni yok olabilir)"),
        }
    }

    pub fn on_create(&self, guild_id: GuildId, code: &str, inviter: Option<UserId>, uses: u64, max_uses: u8) {
        // Sunucunun davetleri okunamadıysa eklenmez: listede yalnız bu davet olur, öbür hepsi "yeni kullanılmış" görünürdü.
        if let Some(mut map) = self.cache.get_mut(&guild_id) {
            map.insert(code.to_owned(), CachedInvite::new(uses, max_uses, inviter));
        }
    }

    pub fn on_delete(&self, guild_id: GuildId, code: &str) {
        if let Some(mut map) = self.cache.get_mut(&guild_id) {
            map.remove(code);
        }
    }

    /// Kullanılan daveti bulur ve kaydeder. Bulunamazsa (özel URL, izin yok) davet eden boş kalır.
    pub async fn on_join(
        &self,
        http: &serenity::Http,
        db: &PgPool,
        settings: &PluginSettings,
        member: &Member,
        account_age_days: i64,
    ) -> Option<UsedInvite> {
        let guild_id = member.guild_id;
        let turn = Arc::clone(&self.joins.entry(guild_id).or_default());
        let mut last_join = turn.lock().await;
        let burst = last_join.replace(Instant::now()).is_some_and(|last| last.elapsed() < BURST);

        let used = match guild_id.invites(http).await {
            Ok(list) => {
                let mut now: HashMap<String, CachedInvite> = list
                    .into_iter()
                    .map(|i| (i.code, CachedInvite::new(i.uses, i.max_uses, i.inviter.map(|u| u.id))))
                    .collect();
                // Önceki sayılar bilinmiyorsa hangi davetin kullanıldığı da bilinemez.
                let before = self.cache.get(&guild_id).map(|m| m.clone());
                let used = before.and_then(|before| claim(before, &mut now, burst));
                self.cache.insert(guild_id, now);
                used
            }
            Err(e) => {
                debug!(guild = %guild_id, error = %e, "Davetler okunamadı");
                // Bu girişin kullanımı sonraki üyeye yazılmasın.
                self.cache.remove(&guild_id);
                None
            }
        };

        let invite_settings = settings.get::<InviteSettings>(db, guild_id).await.unwrap_or_default();
        let fake = invite_settings.is_fake_age(account_age_days);
        if let Err(e) = record_join(db, guild_id, member.user.id, used.as_ref(), fake).await {
            warn!(guild = %guild_id, error = ?e, "Davet kaydı yazılamadı");
        }
        used
    }
}

/// Bu girişin davetini bulur. Aynı anda birkaç kişi girdiyse artışın kalanını sıradaki girişlere bırakır (`burst`: önceki giriş
/// az önceydi, ondan kalan sayılır).
fn claim(mut before: HashMap<String, CachedInvite>, now: &mut HashMap<String, CachedInvite>, burst: bool) -> Option<UsedInvite> {
    if burst {
        for invite in before.values_mut() {
            invite.uses = invite.uses.saturating_sub(invite.unclaimed);
        }
    }
    let used = find_used(&before, now);
    for (code, invite) in now.iter_mut() {
        let old = before.get(code).map_or(0, |b| b.uses);
        let mine = used.as_ref().is_some_and(|u| u.code == *code);
        invite.unclaimed = invite.uses.saturating_sub(old + u64::from(mine));
    }
    used
}

/// Kullanımı artan davet; yoksa (son kullanımla silinen tek kullanımlık davetler için)
/// son kullanımında olup artık olmayan tek davet.
fn find_used(before: &HashMap<String, CachedInvite>, now: &HashMap<String, CachedInvite>) -> Option<UsedInvite> {
    let increased = now.iter().find(|(code, inv)| {
        let old = before.get(*code).map_or(0, |b| b.uses);
        inv.uses > old
    });
    if let Some((code, inv)) = increased {
        return Some(UsedInvite { code: code.clone(), inviter: inv.inviter });
    }
    let mut vanished = before.iter().filter(|(code, inv)| inv.last && !now.contains_key(*code));
    match (vanished.next(), vanished.next()) {
        (Some((code, inv)), None) => Some(UsedInvite { code: code.clone(), inviter: inv.inviter }),
        _ => None,
    }
}

async fn record_join(db: &PgPool, guild_id: GuildId, user: UserId, used: Option<&UsedInvite>, fake: bool) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO invite_joins (guild_id, user_id, inviter_id, code, fake) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (guild_id, user_id) DO UPDATE
             SET inviter_id = EXCLUDED.inviter_id, code = EXCLUDED.code, fake = EXCLUDED.fake,
                 joined_at = now(), left_at = NULL",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user.get())?)
    .bind(used.and_then(|u| u.inviter).map(|u| snowflake(u.get())).transpose()?)
    .bind(used.map(|u| u.code.as_str()))
    .bind(fake)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn on_leave(
    db: &PgPool,
    settings: &PluginSettings,
    guild_id: GuildId,
    user: UserId,
) -> anyhow::Result<()> {
    let invite_settings = settings.get::<InviteSettings>(db, guild_id).await.unwrap_or_default();
    let mins = i32::try_from(invite_settings.quick_leave_mins).unwrap_or(10);
    sqlx::query(
        "UPDATE invite_joins
         SET left_at = now(),
             fake = fake OR (now() - joined_at < make_interval(mins => $3))
         WHERE guild_id = $1 AND user_id = $2",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user.get())?)
    .bind(mins)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn stats(db: &PgPool, guild_id: GuildId, inviter: UserId) -> anyhow::Result<InviteStats> {
    let (active, left, fake): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE left_at IS NULL AND NOT fake),
                COUNT(*) FILTER (WHERE left_at IS NOT NULL AND NOT fake),
                COUNT(*) FILTER (WHERE fake)
         FROM invite_joins WHERE guild_id = $1 AND inviter_id = $2",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(inviter.get())?)
    .fetch_one(db)
    .await?;
    Ok(InviteStats { active, left, fake })
}

/// Üyeyi kimin davet ettiği (biliniyorsa) ve hangi kodla.
pub async fn invited_by(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Option<(Option<UserId>, Option<String>)>> {
    let row: Option<(Option<i64>, Option<String>)> =
        sqlx::query_as("SELECT inviter_id, code FROM invite_joins WHERE guild_id = $1 AND user_id = $2")
            .bind(snowflake(guild_id.get())?)
            .bind(snowflake(user.get())?)
            .fetch_optional(db)
            .await?;
    Ok(row.map(|(inviter, code)| (to_id(inviter).map(UserId::new), code)))
}

/// En çok aktif daveti olan üyeler ve davet istatistikleri.
pub async fn leaderboard(db: &PgPool, guild_id: GuildId, limit: i64) -> anyhow::Result<Vec<(UserId, InviteStats)>> {
    let rows: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT inviter_id,
                COUNT(*) FILTER (WHERE left_at IS NULL AND NOT fake) AS active,
                COUNT(*) FILTER (WHERE left_at IS NOT NULL AND NOT fake) AS left_count,
                COUNT(*) FILTER (WHERE fake) AS fake_count
         FROM invite_joins
         WHERE guild_id = $1 AND inviter_id IS NOT NULL
         GROUP BY inviter_id
         ORDER BY active DESC, fake_count ASC
         LIMIT $2",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, active, left, fake)| {
            to_id(Some(id)).map(|id| (UserId::new(id), InviteStats { active, left, fake }))
        })
        .collect())
}

// ===================== Rol veren davet =====================

/// Bir davete en fazla bu kadar hedef kullanıcı yazılabilir (Discord sınırı 1000; panelde elle yazılır).
pub const MAX_INVITE_TARGETS: usize = 100;
/// Discord'un davet süresi üst sınırı (7 gün); 0 = süresiz.
pub const MAX_INVITE_AGE: u32 = 604_800;

/// Discord'un yerel "davetle rol" özelliğiyle oluşturulacak davet: girene rolleri Discord verir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleInvite {
    pub roles: Vec<u64>,
    /// Saniye; 0 = süresiz.
    pub max_age: u32,
    /// 0 = sınırsız; en fazla 100.
    pub max_uses: u8,
    /// Boş değilse davet yalnızca bu kullanıcılar için geçerlidir.
    pub targets: Vec<u64>,
}

impl RoleInvite {
    /// `POST /channels/{id}/invites` gövdesi.
    pub fn body(&self) -> serde_json::Value {
        let ids = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>();
        let mut body = serde_json::json!({
            "max_age": self.max_age.min(MAX_INVITE_AGE),
            "max_uses": self.max_uses.min(100),
            "unique": true,
            "role_ids": ids(&self.roles),
        });
        if !self.targets.is_empty() {
            body["target_user_ids"] = serde_json::json!(ids(&self.targets));
        }
        body
    }
}

/// Elle yazılan kullanıcı listesi: kimlikler ya da `<@kimlik>` etiketleri; boşluk, virgül, satır ayırır.
/// Geçersiz bir parça varsa onu döner (yazım hatası sessizce atlanmasın).
pub fn parse_targets(text: &str) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    for part in text.split(|c: char| c.is_whitespace() || c == ',').filter(|p| !p.is_empty()) {
        let raw = part.trim_start_matches("<@").trim_start_matches('!').trim_end_matches('>');
        match raw.parse::<u64>() {
            Ok(id) if id > 0 => {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            _ => return Err(part.chars().take(40).collect()),
        }
    }
    if out.len() > MAX_INVITE_TARGETS {
        return Err(format!("en fazla {MAX_INVITE_TARGETS} kullanıcı"));
    }
    Ok(out)
}

/// Daveti oluşturur ve bağlantısını döner.
pub async fn create_role_invite(http: &serenity::Http, channel: serenity::ChannelId, invite: &RoleInvite, reason: &str) -> anyhow::Result<String> {
    Ok(http.create_invite(channel, &invite.body(), Some(reason)).await?.url())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_codes_and_roles() {
        assert_eq!(invite_code(" https://discord.gg/AbC-12/ "), Ok("AbC-12".to_owned()));
        assert_eq!(invite_code("discord.com/invite/xyz9"), Ok("xyz9".to_owned()));
        assert_eq!(invite_code("kod"), Ok("kod".to_owned()));
        for bad in ["", "a", "kötü kod", "discord.gg/"] {
            assert_eq!(invite_code(bad), Err("davet"), "{bad}");
        }
        let settings = InviteSettings {
            invite_roles: vec![
                InviteRole { code: "a".to_owned(), role: 1 },
                InviteRole { code: "b".to_owned(), role: 2 },
                InviteRole { code: "a".to_owned(), role: 3 },
            ],
            ..InviteSettings::default()
        };
        assert_eq!(settings.roles_for("a"), vec![1, 3]);
        assert!(settings.roles_for("c").is_empty());
    }

    #[test]
    fn invite_settings_default_and_json_compatibility() {
        let def = InviteSettings::default();
        assert_eq!(def.fake_account_days, 7);
        assert_eq!(def.quick_leave_mins, 10);

        // Boş JSON nesnesi tüm varsayılanları korumalı
        let parsed: Result<InviteSettings, _> = serde_json::from_str("{}");
        assert_eq!(parsed.ok(), Some(InviteSettings::default()));

        // Kısmi JSON nesnesi
        let partial: Result<InviteSettings, _> = serde_json::from_str("{\"fake_account_days\": 3}");
        assert_eq!(
            partial.ok(),
            Some(InviteSettings {
                fake_account_days: 3,
                quick_leave_mins: 10,
                invite_roles: Vec::new(),
            })
        );
    }

    #[test]
    fn invite_fake_age_and_quick_leave_calculations() {
        let settings = InviteSettings {
            fake_account_days: 7,
            quick_leave_mins: 10,
            invite_roles: Vec::new(),
        };

        // Hesap yaşı kontrolü
        assert!(settings.is_fake_age(0));
        assert!(settings.is_fake_age(6));
        assert!(!settings.is_fake_age(7));
        assert!(!settings.is_fake_age(30));

        // Hızlı çıkış kontrolü (10 dakika = 600 saniye)
        let joined = 1_000_000;
        assert!(settings.is_quick_leave(joined, joined + 60)); // 1 dk sonra çıkış -> sahte
        assert!(settings.is_quick_leave(joined, joined + 599)); // 9 dk 59 sn -> sahte
        assert!(!settings.is_quick_leave(joined, joined + 600)); // 10 dk tam -> normal
        assert!(!settings.is_quick_leave(joined, joined + 3600)); // 1 saat sonra -> normal
    }

    fn map(items: &[(&str, u64)]) -> HashMap<String, CachedInvite> {
        items
            .iter()
            .map(|(c, u)| ((*c).to_owned(), CachedInvite::new(*u, 1, Some(UserId::new(7)))))
            .collect()
    }

    #[test]
    fn finds_invite_with_increased_uses() {
        let before = map(&[("a", 1), ("b", 5)]);
        let now = map(&[("a", 1), ("b", 6)]);
        assert_eq!(find_used(&before, &now).map(|u| u.code), Some("b".to_owned()));
    }

    #[test]
    fn simultaneous_joins_share_the_increase() {
        let code = |used: Option<UsedInvite>| used.map(|u| u.code);
        let (before, latest) = (map(&[("a", 1), ("b", 5)]), map(&[("a", 1), ("b", 7)]));
        let mut first = latest.clone();
        assert_eq!(code(claim(before, &mut first, false)), Some("b".to_owned()));
        // İkinci üye geldiğinde sayı değişmemiştir; kalan kullanım onundur.
        let mut second = latest.clone();
        assert_eq!(code(claim(first.clone(), &mut second, true)), Some("b".to_owned()));
        assert_eq!(code(claim(second, &mut latest.clone(), true)), None);
        // Çok sonra gelen üyeye yazılmaz.
        assert_eq!(code(claim(first, &mut latest.clone(), false)), None);
    }

    #[test]
    fn new_invite_used_for_the_first_time() {
        let before = map(&[("a", 1)]);
        let now = map(&[("a", 1), ("yeni", 1)]);
        assert_eq!(find_used(&before, &now).map(|u| u.code), Some("yeni".to_owned()));
    }

    #[test]
    fn single_use_invite_that_vanished() {
        let before = map(&[("a", 1), ("tek", 0)]);
        let now = map(&[("a", 1)]);
        assert_eq!(find_used(&before, &now).map(|u| u.code), Some("tek".to_owned()));
    }

    #[test]
    fn expired_invite_is_not_the_one_used() {
        let mut before = map(&[("a", 1)]);
        before.insert("suresi-dolan".to_owned(), CachedInvite::new(3, 0, None));
        before.insert("on-kullanimlik".to_owned(), CachedInvite::new(3, 10, None));
        assert!(find_used(&before, &map(&[("a", 1)])).is_none());
    }

    #[test]
    fn ambiguous_or_unknown_is_none() {
        let before = map(&[("a", 1), ("b", 1), ("c", 1)]);
        let now = map(&[("a", 1)]);
        assert!(find_used(&before, &now).is_none());
        assert!(find_used(&map(&[("a", 1)]), &map(&[("a", 1)])).is_none());
    }

    #[test]
    fn role_invite_body_and_targets() -> Result<(), String> {
        let targets = parse_targets("<@12>, 34\n<@!56> 12")?;
        assert_eq!(targets, vec![12, 34, 56]);
        assert!(parse_targets("12 abc").is_err());
        assert!(parse_targets("").map(|t| t.is_empty())?);
        let invite = RoleInvite { roles: vec![5], max_age: 999_999, max_uses: 200, targets: Vec::new() };
        let body = invite.body();
        assert_eq!(body["max_age"], 604_800);
        assert_eq!(body["max_uses"], 100);
        assert_eq!(body["role_ids"], serde_json::json!(["5"]));
        assert!(body.get("target_user_ids").is_none());
        let body = RoleInvite { targets, ..invite }.body();
        assert_eq!(body["target_user_ids"], serde_json::json!(["12", "34", "56"]));
        Ok(())
    }
}
