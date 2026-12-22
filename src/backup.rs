//! Sunucu yedeği: rollerin ve kanalların yapısı (adlar, renkler, izinler, kategoriler, konu, yavaş mod…).
//!
//! Geri yükleme YIKICI DEĞİLDİR: hiçbir şeyi silmez ya da değiştirmez; yalnızca yedekte olup sunucuda
//! (aynı adla) bulunmayan rolleri ve kanalları yeniden oluşturur. Üyeler yedeklenmez.
//!
//! İsteğe bağlı olarak ban listesi ve her metin kanalının son mesajları da yedeklenir. Mesajlar geri
//! yüklenirken webhook ile, yazanın adı ve avatarıyla gönderilir.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use dashmap::DashMap;
use poise::serenity_prelude::{
    self as serenity, ChannelId, ChannelType, CreateAllowedMentions, CreateChannel, CreateWebhook, EditRole, ExecuteWebhook, GetMessages, GuildId, Permissions,
    RoleId, UserId, UserPagination,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::Mutex;
use tracing::warn;

use crate::db::snowflake;

pub const MAX_BACKUPS: i64 = 5;
pub const MAX_NAME: usize = 50;
/// Mesaj yedeği: en fazla bu kadar metin kanalının son `MESSAGES_PER_CHANNEL` mesajı.
pub const MESSAGE_CHANNELS: usize = 25;
pub const MESSAGES_PER_CHANNEL: u8 = 20;
const MAX_BANS: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSnap {
    pub name: String,
    pub colour: u32,
    pub hoist: bool,
    pub mentionable: bool,
    pub permissions: u64,
    pub position: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverwriteSnap {
    pub role_name: String,
    pub allow: u64,
    pub deny: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSnap {
    pub name: String,
    /// `text`, `news`, `voice`, `stage`, `forum`, `category`
    pub kind: String,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub nsfw: bool,
    #[serde(default)]
    pub slowmode: u16,
    /// Bağlı olduğu kategorinin adı.
    #[serde(default)]
    pub parent: Option<String>,
    pub position: u16,
    #[serde(default)]
    pub user_limit: Option<u32>,
    #[serde(default)]
    pub overwrites: Vec<OverwriteSnap>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BanSnap {
    pub user: u64,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageSnap {
    pub author: u64,
    pub name: String,
    pub avatar: Option<String>,
    pub content: String,
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub guild_name: String,
    pub roles: Vec<RoleSnap>,
    pub channels: Vec<ChannelSnap>,
    pub bans: Vec<BanSnap>,
    /// Kanal adı → eskiden yeniye son mesajlar.
    pub messages: BTreeMap<String, Vec<MessageSnap>>,
}

impl Snapshot {
    pub fn message_count(&self) -> usize {
        self.messages.values().map(Vec::len).sum()
    }
}

/// Ban listesini ekler (botun 'Üyeleri Yasakla' izni yoksa boş kalır).
pub async fn add_bans(http: &serenity::Http, guild_id: GuildId, snapshot: &mut Snapshot) {
    let mut after: Option<UserId> = None;
    while snapshot.bans.len() < MAX_BANS {
        let page = match guild_id.bans(http, after.map(UserPagination::After), Some(u8::MAX)).await {
            Ok(page) => page,
            Err(e) => {
                warn!(guild = %guild_id, error = %e, "Ban listesi yedeklenemedi");
                return;
            }
        };
        let Some(last) = page.last().map(|b| b.user.id) else { return };
        let full = page.len() == usize::from(u8::MAX);
        snapshot.bans.extend(page.into_iter().map(|b| BanSnap { user: b.user.id.get(), reason: b.reason }));
        if !full {
            return;
        }
        after = Some(last);
    }
}

/// Yedekteki metin kanallarının son mesajlarını ekler (botun okuyamadığı kanallar atlanır).
pub async fn add_messages(http: &serenity::Http, cache: &serenity::Cache, guild_id: GuildId, snapshot: &mut Snapshot) {
    let channels: Vec<(ChannelId, String)> = cache
        .guild(guild_id)
        .map(|g| {
            let mut list: Vec<&serenity::GuildChannel> = g.channels.values().filter(|c| matches!(c.kind, ChannelType::Text | ChannelType::News) && !is_hidden(c) && snapshot.channels.iter().any(|s| s.name == c.name)).collect();
            list.sort_by_key(|c| c.position);
            list.into_iter().map(|c| (c.id, c.name.clone())).collect()
        })
        .unwrap_or_default();
    for (channel, name) in channels {
        if snapshot.messages.len() >= MESSAGE_CHANNELS || snapshot.messages.contains_key(&name) {
            continue;
        }
        let Ok(mut messages) = channel.messages(http, GetMessages::new().limit(MESSAGES_PER_CHANNEL)).await else { continue };
        messages.reverse();
        let kept: Vec<MessageSnap> = messages
            .into_iter()
            .filter(|m| !m.content.trim().is_empty() || !m.attachments.is_empty())
            .map(|m| MessageSnap {
                author: m.author.id.get(),
                name: m.author.global_name.clone().unwrap_or_else(|| m.author.name.clone()),
                avatar: m.author.avatar_url(),
                content: m.content,
                attachments: m.attachments.into_iter().map(|a| a.url).collect(),
            })
            .collect();
        if !kept.is_empty() {
            snapshot.messages.insert(name, kept);
        }
    }
}

/// Yedekteki ama sunucuda yasaklı olmayan kullanıcıları yeniden yasaklar.
pub async fn restore_bans(http: &serenity::Http, guild_id: GuildId, snapshot: &Snapshot) -> (usize, usize) {
    let mut current = Snapshot::default();
    add_bans(http, guild_id, &mut current).await;
    let banned: HashSet<u64> = current.bans.iter().map(|b| b.user).collect();
    let (mut done, mut failed) = (0, 0);
    for ban in snapshot.bans.iter().filter(|b| b.user != 0 && !banned.contains(&b.user)) {
        let reason: String = format!("Yedekten: {}", ban.reason.as_deref().unwrap_or("sebep yok")).chars().take(500).collect();
        match guild_id.ban_with_reason(http, UserId::new(ban.user), 0, &reason).await {
            Ok(()) => done += 1,
            Err(e) => {
                warn!(guild = %guild_id, user = ban.user, error = %e, "Yedekten ban uygulanamadı");
                failed += 1;
            }
        }
    }
    (done, failed)
}

/// Webhook kullanıcı adında "discord" ve "clyde" geçemez; uzunluk 1-80.
fn webhook_name(name: &str) -> String {
    let mut clean = name.to_owned();
    for banned in ["discord", "Discord", "DISCORD", "clyde", "Clyde", "CLYDE"] {
        clean = clean.replace(banned, "");
    }
    let clean: String = clean.trim().chars().take(80).collect();
    if clean.is_empty() { "Üye".to_owned() } else { clean }
}

/// Yedekteki mesajları aynı adlı metin kanallarına webhook ile gönderir (çağıran, yalnızca yeni açılan kanalları bırakır). Dönen: (gönderilen, kanal sayısı).
pub async fn restore_messages(http: &serenity::Http, guild_id: GuildId, snapshot: &Snapshot) -> (usize, usize) {
    let channels = guild_id.channels(http).await.unwrap_or_default();
    let (mut sent, mut used) = (0, 0);
    for (name, messages) in &snapshot.messages {
        let Some(channel) = channels.values().find(|c| &c.name == name && matches!(c.kind, ChannelType::Text | ChannelType::News)) else { continue };
        let webhook = match channel.id.create_webhook(http, CreateWebhook::new("AxBot geri yükleme").audit_log_reason("Yedekten mesaj geri yükleme")).await {
            Ok(webhook) => webhook,
            Err(e) => {
                warn!(guild = %guild_id, channel = %name, error = %e, "Geri yükleme webhook'u açılamadı");
                continue;
            }
        };
        used += 1;
        for message in messages {
            let mut content = message.content.clone();
            for url in &message.attachments {
                content.push('\n');
                content.push_str(url);
            }
            let content: String = content.chars().take(2000).collect();
            let mut builder = ExecuteWebhook::new().content(content).username(webhook_name(&message.name)).allowed_mentions(CreateAllowedMentions::new());
            if let Some(avatar) = &message.avatar {
                builder = builder.avatar_url(avatar);
            }
            if webhook.execute(http, true, builder).await.is_ok() {
                sent += 1;
            }
        }
        if let Err(e) = webhook.delete(http).await {
            warn!(guild = %guild_id, error = %e, "Geri yükleme webhook'u silinemedi");
        }
    }
    (sent, used)
}

/// Kullanıcı verisini silerken: bütün yedeklerden bu kişinin mesajlarını çıkarır. Dönen: güncellenen yedek sayısı.
pub async fn forget_author(db: &PgPool, user: u64) -> anyhow::Result<u64> {
    let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, data FROM guild_backups WHERE data LIKE $1")
        .bind(format!("%\"author\":{user}%"))
        .fetch_all(db)
        .await?;
    let mut changed = 0;
    for (id, data) in rows {
        let Ok(mut snapshot) = serde_json::from_str::<Snapshot>(&data) else { continue };
        let before = snapshot.message_count();
        for messages in snapshot.messages.values_mut() {
            messages.retain(|m| m.author != user);
        }
        snapshot.messages.retain(|_, m| !m.is_empty());
        if snapshot.message_count() != before {
            sqlx::query("UPDATE guild_backups SET data = $1 WHERE id = $2").bind(serde_json::to_string(&snapshot)?).bind(id).execute(db).await?;
            changed += 1;
        }
    }
    Ok(changed)
}

fn kind_code(kind: ChannelType) -> Option<&'static str> {
    Some(match kind {
        ChannelType::Text => "text",
        ChannelType::News => "news",
        ChannelType::Voice => "voice",
        ChannelType::Stage => "stage",
        ChannelType::Forum => "forum",
        ChannelType::Category => "category",
        _ => return None,
    })
}

fn kind_from(code: &str) -> Option<ChannelType> {
    Some(match code {
        "text" => ChannelType::Text,
        // Duyuru ve sahne kanalları her sunucuda açılamaz; düz metin / ses olarak geri yüklenir.
        "news" => ChannelType::Text,
        "voice" | "stage" => ChannelType::Voice,
        "forum" => ChannelType::Forum,
        "category" => ChannelType::Category,
        _ => return None,
    })
}

/// Botun göremediği kanal: Discord 16 Kasım 2026'dan beri böyle kanalları adı gizlenmiş olarak gönderir.
pub fn is_hidden(channel: &serenity::GuildChannel) -> bool {
    channel.name == "___hidden___"
}

/// Kanalın panelde görünen adı. Botun göremediği kanalın adı bilinmez, kimliğinin son hanesiyle ayırt edilir.
pub fn shown_name(channel: &serenity::GuildChannel) -> String {
    if is_hidden(channel) { format!("gizli-kanal-{:04}", channel.id.get() % 10_000) } else { channel.name.clone() }
}

/// Yedeklenecek yapı: geçici odalar, biletler ve sayaç kanalları alınmaz; geri kurulsalar bot onları tanımaz,
/// ortada kalırlardı.
pub async fn take_lasting(cache: &serenity::Cache, db: &PgPool, guild_id: GuildId) -> anyhow::Result<Option<Snapshot>> {
    let skip = passing_channels(db, guild_id).await?;
    Ok(cache.guild(guild_id).map(|g| {
        let channels = g.channels.iter().filter(|(id, _)| !skip.contains(&id.get())).map(|(id, c)| (*id, c.clone())).collect();
        structure(guild_id, g.name.clone(), &g.roles, &channels)
    }))
}

async fn passing_channels(db: &PgPool, guild_id: GuildId) -> anyhow::Result<HashSet<u64>> {
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT channel_id FROM temp_voice_channels WHERE guild_id = $1
         UNION SELECT channel_id FROM tickets WHERE guild_id = $1
         UNION SELECT channel_id FROM stat_channels WHERE guild_id = $1",
    )
    .bind(snowflake(guild_id.get())?)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(i64::unsigned_abs).collect())
}

/// Sunucunun şu anki yapısı (önbellekten; ağ isteği yok). Botun göremediği kanallar alınmaz.
pub fn take(cache: &serenity::Cache, guild_id: GuildId) -> Option<Snapshot> {
    let guild = cache.guild(guild_id)?;
    Some(structure(guild_id, guild.name.clone(), &guild.roles, &guild.channels))
}

fn structure(guild_id: GuildId, guild_name: String, all_roles: &HashMap<RoleId, serenity::Role>, all_channels: &HashMap<ChannelId, serenity::GuildChannel>) -> Snapshot {
    let mut roles: Vec<RoleSnap> = all_roles
        .values()
        // @everyone ve botlara / entegrasyonlara ait roller elle oluşturulamaz.
        .filter(|r| r.id != guild_id.everyone_role() && !r.managed)
        .map(|r| RoleSnap { name: r.name.clone(), colour: r.colour.0, hoist: r.hoist, mentionable: r.mentionable, permissions: r.permissions.bits(), position: r.position })
        .collect();
    roles.sort_by(|a, b| b.position.cmp(&a.position).then(a.name.cmp(&b.name)));
    let mut channels: Vec<ChannelSnap> = all_channels
        .values()
        .filter(|c| !is_hidden(c))
        .filter_map(|c| {
            let overwrites: Vec<OverwriteSnap> = c
                .permission_overwrites
                .iter()
                .filter_map(|ow| {
                    let role_name = match ow.kind {
                        serenity::PermissionOverwriteType::Role(role_id) => {
                            if role_id == guild_id.everyone_role() {
                                "@everyone".to_string()
                            } else {
                                all_roles.get(&role_id).map(|r| r.name.clone())?
                            }
                        }
                        _ => return None,
                    };
                    Some(OverwriteSnap {
                        role_name,
                        allow: ow.allow.bits(),
                        deny: ow.deny.bits(),
                    })
                })
                .collect();

            Some(ChannelSnap {
                name: c.name.clone(),
                kind: kind_code(c.kind)?.to_owned(),
                topic: c.topic.clone().filter(|t| !t.is_empty()),
                nsfw: c.nsfw,
                slowmode: c.rate_limit_per_user.unwrap_or(0),
                parent: c.parent_id.and_then(|p| all_channels.get(&p)).map(|p| p.name.clone()),
                position: c.position,
                user_limit: c.user_limit,
                overwrites,
            })
        })
        .collect();
    channels.sort_by(|a, b| a.position.cmp(&b.position).then(a.name.cmp(&b.name)));
    Snapshot { guild_name, roles, channels, ..Snapshot::default() }
}

pub struct Stored {
    pub id: i64,
    pub name: String,
    pub created_unix: i64,
    pub roles: usize,
    pub channels: usize,
    pub bans: usize,
    pub messages: usize,
}

/// Elle alınan yedekler (otomatik yedekler kendi sınırıyla ayrı sayılır).
pub async fn count(db: &PgPool, guild_id: GuildId) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM guild_backups WHERE guild_id = $1 AND name NOT LIKE $2")
        .bind(snowflake(guild_id.get())?)
        .bind(format!("{AUTO_PREFIX}%"))
        .fetch_one(db)
        .await?)
}

// ---------------------------------------------------------------- Zamanlanmış yedek

/// Otomatik yedeklerin ad öneki; en fazla `MAX_AUTO` tanesi tutulur, eskisi silinir.
pub const AUTO_PREFIX: &str = "Otomatik yedek";
const MAX_AUTO: i64 = 3;
/// Panelde seçilebilen aralıklar (gün; 0 = kapalı).
pub const AUTO_DAYS: [u32; 5] = [0, 1, 3, 7, 30];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupSettings {
    pub every_days: u32,
    /// Son otomatik yedeğin zamanı (Unix saniyesi).
    pub last_unix: i64,
}

impl crate::settings::PluginConfig for BackupSettings {
    const KEY: &'static str = "backup";
}

/// Yedek zamanı geldi mi?
pub fn auto_due(settings: &BackupSettings, now: i64) -> bool {
    settings.every_days > 0 && now - settings.last_unix >= i64::from(settings.every_days) * 86_400
}

/// Saatte bir, zamanı gelen sunucuların yapısını (roller, kanallar, izinler) yedekler.
pub fn spawn_auto(ctx: serenity::Context, db: PgPool, settings: crate::settings::PluginSettings) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::supervise::round("otomatik sunucu yedeği", std::time::Duration::from_secs(600), async {
                let now = serenity::Timestamp::now().unix_timestamp();
                for guild_id in ctx.cache.guilds() {
                    let Ok(current) = settings.get::<BackupSettings>(&db, guild_id).await else { continue };
                    if !auto_due(&current, now) {
                        continue;
                    }
                    let mut snapshot = match take_lasting(&ctx.cache, &db, guild_id).await {
                        Ok(Some(snapshot)) => snapshot,
                        Ok(None) => continue,
                        Err(e) => {
                            warn!(guild = %guild_id, error = ?e, "Otomatik sunucu yedeği alınamadı");
                            continue;
                        }
                    };
                    let name = format!("{AUTO_PREFIX} {}", chrono::Utc::now().format("%Y-%m-%d"));
                    add_bans(&ctx.http, guild_id, &mut snapshot).await;
                    let saved = async {
                        save(&db, guild_id, &name, &snapshot).await?;
                        sqlx::query(
                            "DELETE FROM guild_backups WHERE guild_id = $1 AND name LIKE $2 AND id NOT IN \
                             (SELECT id FROM guild_backups WHERE guild_id = $1 AND name LIKE $2 ORDER BY id DESC LIMIT $3)",
                        )
                        .bind(snowflake(guild_id.get())?)
                        .bind(format!("{AUTO_PREFIX}%"))
                        .bind(MAX_AUTO)
                        .execute(&db)
                        .await?;
                        anyhow::Ok(())
                    };
                    match saved.await {
                        // Zaman ancak yedek alınınca yazılır: kesintide yedek bir ay ertelenmez, bir saat sonra yeniden denenir.
                        Ok(()) => {
                            tracing::info!(guild = %guild_id, "Otomatik sunucu yedeği alındı");
                            if let Err(e) = settings.update(&db, guild_id, |s: &mut BackupSettings| s.last_unix = now).await {
                                warn!(guild = %guild_id, error = ?e, "Otomatik yedek zamanı kaydedilemedi");
                            }
                        }
                        Err(e) => warn!(guild = %guild_id, error = ?e, "Otomatik sunucu yedeği alınamadı"),
                    }
                }
            })
            .await;
        }
    });
}

pub async fn save(db: &PgPool, guild_id: GuildId, name: &str, snapshot: &Snapshot) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar("INSERT INTO guild_backups (guild_id, name, data) VALUES ($1, $2, $3) RETURNING id")
        .bind(snowflake(guild_id.get())?)
        .bind(name)
        .bind(serde_json::to_string(snapshot)?)
        .fetch_one(db)
        .await?)
}

pub async fn list(db: &PgPool, guild_id: GuildId) -> anyhow::Result<Vec<Stored>> {
    let rows: Vec<(i64, String, i64, String)> =
        sqlx::query_as("SELECT id, name, EXTRACT(EPOCH FROM created_at)::BIGINT, data FROM guild_backups WHERE guild_id = $1 ORDER BY id DESC")
            .bind(snowflake(guild_id.get())?)
            .fetch_all(db)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, created_unix, data)| {
            let snapshot: Snapshot = serde_json::from_str(&data).unwrap_or_default();
            Stored { id, name, created_unix, roles: snapshot.roles.len(), channels: snapshot.channels.len(), bans: snapshot.bans.len(), messages: snapshot.message_count() }
        })
        .collect())
}

/// Yalnızca bu sunucunun yedeği okunabilir.
pub async fn load(db: &PgPool, guild_id: GuildId, id: i64) -> anyhow::Result<Option<Snapshot>> {
    let data: Option<String> = sqlx::query_scalar("SELECT data FROM guild_backups WHERE id = $1 AND guild_id = $2")
        .bind(id)
        .bind(snowflake(guild_id.get())?)
        .fetch_optional(db)
        .await?;
    Ok(data.and_then(|d| serde_json::from_str(&d).ok()))
}

/// Numarayla herhangi bir sunucunun yedeği (başka sunucuya kopyalamak için; yetki çağıran yerde denetlenir).
pub async fn load_any(db: &PgPool, id: i64) -> anyhow::Result<Option<(GuildId, Snapshot)>> {
    let row: Option<(i64, String)> = sqlx::query_as("SELECT guild_id, data FROM guild_backups WHERE id = $1").bind(id).fetch_optional(db).await?;
    Ok(row.and_then(|(guild, data)| Some((GuildId::new(u64::try_from(guild).ok().filter(|g| *g != 0)?), serde_json::from_str(&data).ok()?))))
}

pub async fn delete(db: &PgPool, guild_id: GuildId, id: i64) -> anyhow::Result<bool> {
    let result = sqlx::query("DELETE FROM guild_backups WHERE id = $1 AND guild_id = $2").bind(id).bind(snowflake(guild_id.get())?).execute(db).await?;
    Ok(result.rows_affected() > 0)
}

/// Geri yüklemede oluşturulacaklar: yedekte olup sunucuda aynı adla (ve kanal için aynı türde) bulunmayanlar.
pub fn missing(snapshot: &Snapshot, current: &Snapshot) -> (Vec<RoleSnap>, Vec<ChannelSnap>) {
    let roles = snapshot.roles.iter().filter(|r| !current.roles.iter().any(|c| c.name == r.name)).cloned().collect();
    let channels = snapshot.channels.iter().filter(|ch| !current.channels.iter().any(|c| c.name == ch.name && c.kind == ch.kind)).cloned().collect();
    (roles, channels)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub roles: usize,
    pub channels: usize,
    pub failed: usize,
}

/// Aynı sunucuda geri yüklemeler sırayla çalışır: yıkımda koruma art arda tetiklenir, her şey iki kez açılmasın.
static RESTORING: LazyLock<DashMap<GuildId, Arc<Mutex<()>>>> = LazyLock::new(DashMap::new);

/// Eksik rolleri ve kanalları oluşturur. `bot_permissions`: bot kendinde olmayan bir izni role veremez,
/// bu yüzden rol izinleri botun izinleriyle kesiştirilir.
pub async fn restore(http: &serenity::Http, guild_id: GuildId, snapshot: &Snapshot, bot_permissions: Permissions) -> Option<Restored> {
    let lock = RESTORING.entry(guild_id).or_default().clone();
    let _guard = lock.lock().await;
    // Önbellek az önce açılan / silinenleri henüz görmemiş olabilir; şimdiki hâl Discord'dan okunur.
    let (current_roles, current_channels) = match tokio::try_join!(guild_id.roles(http), guild_id.channels(http)) {
        Ok(found) => found,
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "Geri yükleme: sunucunun şimdiki hâli okunamadı");
            return None;
        }
    };
    let (roles, channels) = missing(snapshot, &structure(guild_id, String::new(), &current_roles, &current_channels));
    let mut role_map: HashMap<String, RoleId> = current_roles.into_values().map(|r| (r.name, r.id)).collect();
    let mut done = Restored::default();
    let reason = "Yedekten geri yükleme";

    // Roller alttan üste oluşturulur: Discord yeni rolü en alta koyar, böylece sıra yaklaşık korunur.
    for role in roles.iter().rev() {
        let permissions = Permissions::from_bits_truncate(role.permissions) & bot_permissions;
        let builder = EditRole::new().name(&role.name).colour(role.colour).hoist(role.hoist).mentionable(role.mentionable).permissions(permissions).audit_log_reason(reason);
        match guild_id.create_role(http, builder).await {
            Ok(created) => {
                done.roles += 1;
                // Kanal izinleri bu role de verilebilsin.
                role_map.insert(role.name.clone(), created.id);
            }
            Err(e) => {
                warn!(guild = %guild_id, role = %role.name, error = %e, "Yedekten rol oluşturulamadı");
                done.failed += 1;
            }
        }
    }

    // Önce kategoriler; kanallar kategorinin adına göre bağlanır.
    let mut categories: HashMap<String, ChannelId> = current_channels.into_values().filter(|c| c.kind == ChannelType::Category).map(|c| (c.name, c.id)).collect();

    let (cats, others): (Vec<&ChannelSnap>, Vec<&ChannelSnap>) = channels.iter().partition(|c| c.kind == "category");
    for channel in cats.into_iter().chain(others) {
        let Some(kind) = kind_from(&channel.kind) else {
            done.failed += 1;
            continue;
        };
        let mut builder = CreateChannel::new(&channel.name).kind(kind).audit_log_reason(reason);
        if let Some(parent) = channel.parent.as_ref().and_then(|name| categories.get(name)) {
            builder = builder.category(*parent);
        }
        if matches!(kind, ChannelType::Text | ChannelType::Forum) {
            if let Some(topic) = &channel.topic {
                builder = builder.topic(topic);
            }
            builder = builder.nsfw(channel.nsfw).rate_limit_per_user(channel.slowmode.min(21_600));
        }
        if let (ChannelType::Voice, Some(limit)) = (kind, channel.user_limit) {
            builder = builder.user_limit(limit.min(99));
        }

        // Kanal izin ezmelerini uygula
        let discord_overwrites: Vec<serenity::PermissionOverwrite> = channel
            .overwrites
            .iter()
            .filter_map(|ow| {
                let role_id = if ow.role_name == "@everyone" {
                    Some(guild_id.everyone_role())
                } else {
                    role_map.get(&ow.role_name).copied()
                }?;
                Some(serenity::PermissionOverwrite {
                    allow: Permissions::from_bits_truncate(ow.allow) & bot_permissions,
                    deny: Permissions::from_bits_truncate(ow.deny),
                    kind: serenity::PermissionOverwriteType::Role(role_id),
                })
            })
            .collect();
        if !discord_overwrites.is_empty() {
            builder = builder.permissions(discord_overwrites);
        }

        match guild_id.create_channel(http, builder).await {
            Ok(created) => {
                done.channels += 1;
                if kind == ChannelType::Category {
                    categories.insert(channel.name.clone(), created.id);
                }
            }
            Err(e) => {
                warn!(guild = %guild_id, channel = %channel.name, error = %e, "Yedekten kanal oluşturulamadı");
                done.failed += 1;
            }
        }
    }
    Some(done)
}

// ---------------------------------------------------------------- Sunucu Şablonları

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerTemplate {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_template_category")]
    pub category: String,
    pub snapshot: Snapshot,
    #[serde(default)]
    pub settings: Option<serde_json::Value>,
}

fn default_template_category() -> String {
    "genel".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub category: String,
    pub uses_count: i32,
    pub roles_count: usize,
    pub channels_count: usize,
    pub created_unix: i64,
}

pub fn generate_template_id() -> String {
    format!("{:08x}", crate::rand_util::random_u64() as u32)
}

pub async fn save_template(
    db: &PgPool,
    guild_id: Option<GuildId>,
    creator_id: Option<serenity::UserId>,
    template: &ServerTemplate,
) -> anyhow::Result<String> {
    let guild = guild_id.map(|g| snowflake(g.get())).transpose()?;
    let creator = creator_id.map(|u| snowflake(u.get())).transpose()?;
    let data = serde_json::to_string(template)?;

    sqlx::query(
        "INSERT INTO server_templates (id, guild_id, creator_id, name, description, category, data)
         VALUES ($1, $2, $3, $4, $5, $6, $7::jsonb)
         ON CONFLICT (id) DO UPDATE SET name = EXCLUDED.name, description = EXCLUDED.description,
                                        category = EXCLUDED.category, data = EXCLUDED.data",
    )
    .bind(&template.id)
    .bind(guild)
    .bind(creator)
    .bind(&template.name)
    .bind(&template.description)
    .bind(&template.category)
    .bind(&data)
    .execute(db)
    .await?;

    Ok(template.id.clone())
}

pub async fn get_template(db: &PgPool, id: &str) -> anyhow::Result<Option<ServerTemplate>> {
    let row: Option<(String,)> = sqlx::query_as(
        "UPDATE server_templates SET uses_count = uses_count + 1
         WHERE id = $1
         RETURNING data::text",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;

    Ok(row.and_then(|(data,)| serde_json::from_str(&data).ok()))
}

pub async fn get_template_peek(db: &PgPool, id: &str) -> anyhow::Result<Option<ServerTemplate>> {
    let data: Option<String> = sqlx::query_scalar(
        "SELECT data::text FROM server_templates WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;

    Ok(data.and_then(|d| serde_json::from_str(&d).ok()))
}

type TemplateRow = (String, String, Option<String>, String, i32, i64, String);

pub async fn list_templates(
    db: &PgPool,
    category: Option<&str>,
    limit: i64,
) -> anyhow::Result<Vec<TemplateSummary>> {
    let rows: Vec<TemplateRow> = match category {
        Some(cat) => {
            sqlx::query_as(
                "SELECT id, name, description, category, uses_count,
                        EXTRACT(EPOCH FROM created_at)::BIGINT, data::text
                 FROM server_templates
                 WHERE category = $1
                 ORDER BY uses_count DESC, created_at DESC LIMIT $2",
            )
            .bind(cat)
            .bind(limit)
            .fetch_all(db)
            .await?
        }
        None => {
            sqlx::query_as(
                "SELECT id, name, description, category, uses_count,
                        EXTRACT(EPOCH FROM created_at)::BIGINT, data::text
                 FROM server_templates
                 ORDER BY uses_count DESC, created_at DESC LIMIT $1",
            )
            .bind(limit)
            .fetch_all(db)
            .await?
        }
    };

    Ok(rows
        .into_iter()
        .map(|(id, name, description, cat, uses_count, created_unix, data)| {
            let (roles_count, channels_count) = serde_json::from_str::<ServerTemplate>(&data)
                .map(|t| (t.snapshot.roles.len(), t.snapshot.channels.len()))
                .unwrap_or((0, 0));
            TemplateSummary {
                id,
                name,
                description,
                category: cat,
                uses_count,
                roles_count,
                channels_count,
                created_unix,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_backup_runs_on_schedule() {
        let off = BackupSettings::default();
        assert!(!auto_due(&off, 1_000_000));
        let weekly = BackupSettings { every_days: 7, last_unix: 1_000_000 };
        assert!(!auto_due(&weekly, 1_000_000 + 6 * 86_400));
        assert!(auto_due(&weekly, 1_000_000 + 7 * 86_400));
        // Hiç yedek alınmamışsa ilk turda alınır.
        assert!(auto_due(&BackupSettings { every_days: 1, last_unix: 0 }, 1_000_000));
    }

    fn role(name: &str) -> RoleSnap {
        RoleSnap { name: name.to_owned(), colour: 0, hoist: false, mentionable: false, permissions: 0, position: 1 }
    }

    fn channel(name: &str, kind: &str) -> ChannelSnap {
        ChannelSnap {
            name: name.to_owned(),
            kind: kind.to_owned(),
            topic: None,
            nsfw: false,
            slowmode: 0,
            parent: None,
            position: 0,
            user_limit: None,
            overwrites: Vec::new(),
        }
    }

    #[test]
    fn overwrites_serialization_and_backward_compatibility() -> anyhow::Result<()> {
        let snap = ChannelSnap {
            name: "yetkili-sohbet".to_owned(),
            kind: "text".to_owned(),
            topic: None,
            nsfw: false,
            slowmode: 0,
            parent: None,
            position: 1,
            user_limit: None,
            overwrites: vec![
                OverwriteSnap {
                    role_name: "@everyone".to_owned(),
                    allow: 0,
                    deny: 1024,
                },
                OverwriteSnap {
                    role_name: "Yönetici".to_owned(),
                    allow: 3072,
                    deny: 0,
                },
            ],
        };
        let json = serde_json::to_string(&snap)?;
        let parsed: ChannelSnap = serde_json::from_str(&json)?;
        assert_eq!(parsed.overwrites.len(), 2);
        assert_eq!(parsed.overwrites[0].role_name, "@everyone");

        // Eski JSON (overwrites alanı olmayan) geriye dönük uyumlu okunur
        let legacy = r#"{"name":"genel","kind":"text","position":0}"#;
        let legacy_parsed: ChannelSnap = serde_json::from_str(legacy)?;
        assert!(legacy_parsed.overwrites.is_empty());
        Ok(())
    }

    #[test]
    fn server_template_serialization_and_defaults() -> anyhow::Result<()> {
        let tmpl = ServerTemplate {
            id: "a1b2c3d4".to_owned(),
            name: "Oyun Topluluğu".to_owned(),
            description: Some("Oyun sunucuları için hazır şablon".to_owned()),
            category: "oyun".to_owned(),
            snapshot: Snapshot {
                guild_name: "Gaming Hub".to_owned(),
                roles: vec![role("Admin"), role("Oyuncu")],
                channels: vec![channel("genel-sohbet", "text"), channel("ses-odasi", "voice")],
                ..Snapshot::default()
            },
            settings: Some(serde_json::json!({"leveling": {"rate": 1.5}})),
        };
        let json = serde_json::to_string(&tmpl)?;
        let parsed: ServerTemplate = serde_json::from_str(&json)?;
        assert_eq!(parsed.id, "a1b2c3d4");
        assert_eq!(parsed.category, "oyun");
        assert_eq!(parsed.snapshot.roles.len(), 2);

        // Kategori ve ayarlar alanı olmayan minimal JSON varsayılanlarla açılır
        let minimal_json = r#"{"id":"test1234","name":"Basit","snapshot":{"guild_name":"B","roles":[],"channels":[]}}"#;
        let minimal_parsed: ServerTemplate = serde_json::from_str(minimal_json)?;
        assert_eq!(minimal_parsed.category, "genel");
        assert_eq!(minimal_parsed.settings, None);
        Ok(())
    }

    #[test]
    fn generate_template_id_format() {
        let id = generate_template_id();
        assert_eq!(id.len(), 8);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn only_missing_items_are_restored() {
        let backup = Snapshot { guild_name: "S".to_owned(), roles: vec![role("Üye"), role("VIP")], channels: vec![channel("genel", "text"), channel("genel", "voice"), channel("Sohbet", "category")], ..Snapshot::default() };
        let now = Snapshot { guild_name: "S".to_owned(), roles: vec![role("Üye")], channels: vec![channel("genel", "text")], ..Snapshot::default() };
        let (roles, channels) = missing(&backup, &now);
        assert_eq!(roles.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["VIP"]);
        // Aynı adlı ama farklı türdeki kanal eksik sayılır.
        assert_eq!(channels.iter().map(|c| (c.name.as_str(), c.kind.as_str())).collect::<Vec<_>>(), [("genel", "voice"), ("Sohbet", "category")]);
        assert_eq!(missing(&backup, &backup), (Vec::new(), Vec::new()));
    }

    #[test]
    fn snapshots_survive_json_and_old_formats() -> anyhow::Result<()> {
        let backup = Snapshot { guild_name: "S".to_owned(), roles: vec![role("VIP")], channels: vec![channel("genel", "text")], ..Snapshot::default() };
        assert_eq!(serde_json::from_str::<Snapshot>(&serde_json::to_string(&backup)?)?, backup);
        // Eksik alanlı eski kayıt varsayılanlarla okunur.
        let old: Snapshot = serde_json::from_str(r#"{"channels":[{"name":"a","kind":"text","position":1}]}"#)?;
        assert_eq!(old.channels.first().map(|c| c.slowmode), Some(0));
        Ok(())
    }

    #[test]
    fn bans_and_messages_are_optional_in_old_backups() -> anyhow::Result<()> {
        let old: Snapshot = serde_json::from_str(r#"{"guild_name":"S","roles":[],"channels":[]}"#)?;
        assert!(old.bans.is_empty() && old.messages.is_empty());
        let mut full = Snapshot::default();
        full.bans.push(BanSnap { user: 7, reason: Some("spam".to_owned()) });
        full.messages.insert("genel".to_owned(), vec![MessageSnap { author: 9, name: "Ali".to_owned(), content: "selam".to_owned(), ..MessageSnap::default() }]);
        let json = serde_json::to_string(&full)?;
        // forget_author bu kalıpla arar.
        assert!(json.contains("\"author\":9"));
        assert_eq!(serde_json::from_str::<Snapshot>(&json)?.message_count(), 1);
        Ok(())
    }

    /// `cargo test live_backup_skips_passing -- --ignored` (önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_backup_skips_passing_channels() -> anyhow::Result<()> {
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 1 }).await?;
        // Deneme satırları işlemle birlikte geri alınmaz: önce ve sonra yalnız kendi kanal numaraları silinir.
        let clean = || async {
            sqlx::query("DELETE FROM temp_voice_channels WHERE channel_id = 9101").execute(&db).await?;
            sqlx::query("DELETE FROM stat_channels WHERE channel_id = 9102").execute(&db).await
        };
        clean().await?;
        sqlx::query("INSERT INTO temp_voice_channels (channel_id, guild_id, owner_id) VALUES (9101, 1, 5)").execute(&db).await?;
        sqlx::query("INSERT INTO stat_channels (channel_id, guild_id, kind, template) VALUES (9102, 1, 'members', 'x')").execute(&db).await?;
        let skip = passing_channels(&db, GuildId::new(1)).await;
        clean().await?;
        let skip = skip?;
        assert!(skip.contains(&9101) && skip.contains(&9102), "{skip:?}");
        Ok(())
    }

    /// Silinen rol ve onun görebildiği özel kanal birlikte kurulunca izin yeni role verilir.
    #[tokio::test]
    async fn restored_channels_know_the_restored_roles() -> anyhow::Result<()> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let http = serenity::HttpBuilder::new("MQ.sahte.deneme").proxy(format!("http://{}", listener.local_addr()?)).ratelimiter_disabled(true).build();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (mut request, mut chunk) = (String::new(), [0u8; 4096]);
                // Gövdenin sonuna kadar okunur (`Content-Length`).
                while let Ok(n) = stream.read(&mut chunk).await {
                    request.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    let length = request.to_lowercase().split("content-length: ").nth(1).and_then(|t| t.lines().next()?.trim().parse::<usize>().ok()).unwrap_or(0);
                    if n == 0 || request.split_once("\r\n\r\n").is_some_and(|(_, body)| body.len() >= length) {
                        break;
                    }
                }
                let path = request.lines().next().unwrap_or_default().to_owned();
                let body = match (path.starts_with("POST"), path.contains("/roles")) {
                    (true, true) => r#"{"id":"77","name":"VIP","color":0,"colors":{"primary_color":0,"secondary_color":null,"tertiary_color":null},"hoist":false,"managed":false,"mentionable":false,"permissions":"0","position":1,"flags":0}"#,
                    (true, false) => r#"{"id":"88","type":0,"guild_id":"1","name":"ozel","position":1,"permission_overwrites":[]}"#,
                    _ => "[]",
                };
                if path.starts_with("POST") {
                    log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(request);
                }
                let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        let mut private = channel("ozel", "text");
        private.overwrites = vec![OverwriteSnap { role_name: "VIP".to_owned(), allow: Permissions::VIEW_CHANNEL.bits(), deny: 0 }];
        let backup = Snapshot { roles: vec![role("VIP")], channels: vec![private], ..Snapshot::default() };

        let done = restore(&http, GuildId::new(1), &backup, Permissions::all()).await;
        assert_eq!(done, Some(Restored { roles: 1, channels: 1, failed: 0 }));
        let seen = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert!(seen.last().is_some_and(|request| request.contains("\"77\"")), "{seen:?}");

        let down = crate::net::tests::fake_discord(None).await?;
        assert_eq!(restore(&down, GuildId::new(1), &backup, Permissions::all()).await, None, "sunucu okunamadıysa hiçbir şey açılmaz");
        Ok(())
    }

    #[test]
    fn webhook_names_are_allowed() {
        assert_eq!(webhook_name("Discord Fan"), "Fan");
        assert_eq!(webhook_name("clyde"), "Üye");
        assert_eq!(webhook_name(&"a".repeat(100)).len(), 80);
    }

    #[test]
    fn channel_kinds_map_back() {
        for kind in [ChannelType::Text, ChannelType::Voice, ChannelType::Forum, ChannelType::Category] {
            assert_eq!(kind_code(kind).and_then(kind_from), Some(kind));
        }
        assert_eq!(kind_from("news"), Some(ChannelType::Text));
        assert_eq!(kind_code(ChannelType::PublicThread), None);
        assert_eq!(kind_from("x"), None);
    }
}
