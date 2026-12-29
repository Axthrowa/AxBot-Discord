//! Geçici ses odaları: "➕ Oda Oluştur" kanalına giren üyeye kendi ses odası açılır ve üye
//! oraya taşınır; oda boşalınca silinir. Oda sahibi oda ayar kartıyla odasını yönetir.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, ChannelType, ComponentInteraction, CreateActionRow,
    CreateButton, CreateChannel, CreateEmbed, CreateInteractionResponse, CreateInteractionResponseMessage,
    CreateMessage, CreateModal, CreateSelectMenu, CreateSelectMenuKind, EditChannel, EditInteractionResponse,
    GuildId, Mentionable, ModalInteraction, PermissionOverwrite, PermissionOverwriteType, Permissions,
    UserId, VoiceState,
};
use sqlx::PgPool;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::data::Data;
use crate::db::snowflake;
use crate::guild_config::to_id;
use crate::modals;
use crate::net::remove_channel;

pub const PREFIX: &str = "tempvoice:";
/// Butonla açılan odaya katılmak için süre; içine hiç girilmemiş oda bu süreden önce silinmez.
const GRACE: Duration = Duration::from_secs(60);

/// Yeni odaların varsayılanları (panelden). Oda kanalı `guild_settings.tempvoice_hub_id`'dedir.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TempVoiceSettings {
    /// Boşsa `DEFAULT_NAME`. Değişkenler: `{kullanıcı}`, `{sayı}` (sunucudaki kaçıncı oda).
    pub name_template: String,
    /// Kişi sınırı (0 = sınırsız, en fazla 99).
    pub user_limit: u32,
    /// Ses kalitesi kbps (0 = Discord varsayılanı); takviye seviyesinin izin verdiğine indirilir.
    pub bitrate_kbps: u32,
}

impl crate::settings::PluginConfig for TempVoiceSettings {
    const KEY: &'static str = "tempvoice";
}

pub const DEFAULT_NAME: &str = "🔊 {kullanıcı} odası";

impl TempVoiceSettings {
    pub fn room_name(&self, display: &str, number: usize) -> String {
        let template = if self.name_template.trim().is_empty() { DEFAULT_NAME } else { self.name_template.as_str() };
        let name = template.replace("{kullanıcı}", display).replace("{kullanici}", display).replace("{sayı}", &number.to_string()).replace("{sayi}", &number.to_string());
        name.chars().take(100).collect()
    }
}

/// Takviye seviyesine göre en yüksek ses kalitesi (kbps).
pub fn max_bitrate_kbps(tier: serenity::PremiumTier) -> u32 {
    match tier {
        serenity::PremiumTier::Tier1 => 128,
        serenity::PremiumTier::Tier2 => 256,
        serenity::PremiumTier::Tier3 => 384,
        _ => 96,
    }
}

/// Oda sahibinin (ve botun) odadaki izinleri.
pub const ROOM_MANAGE: Permissions = Permissions::VIEW_CHANNEL
    .union(Permissions::CONNECT)
    .union(Permissions::SPEAK)
    .union(Permissions::MANAGE_CHANNELS)
    .union(Permissions::MOVE_MEMBERS);

const EDIT_FAILED: &str = "❌ Oda değiştirilemedi. Botun **Kanalları Yönet** ve **İzinleri Yönet** izni olduğundan emin ol ya da biraz sonra tekrar dene.";
const RENAME_LIMIT: &str = "⏳ Discord bir kanalın adını 10 dakikada en fazla 2 kez değiştirmeye izin verir; biraz sonra tekrar dene.";

/// Yeni odanın izinleri: kategorinin izinleri (özel kategorideki oda herkese açılmasın) + sahip ve bot.
/// Bot kendinde olmayan bir izni yazamaz; öyle bitler çıkarılır.
fn room_overwrites(category: &[PermissionOverwrite], bot_permissions: Permissions, user: UserId, bot: UserId) -> Vec<PermissionOverwrite> {
    let own = [user, bot].map(PermissionOverwriteType::Member);
    let mut writable = bot_permissions | ROOM_MANAGE;
    if !bot_permissions.administrator() {
        writable -= Permissions::MANAGE_ROLES;
    }
    category
        .iter()
        .filter(|o| !own.contains(&o.kind))
        .map(|o| PermissionOverwrite { allow: o.allow & writable, deny: o.deny & writable, kind: o.kind })
        .filter(|o| !(o.allow | o.deny).is_empty())
        .chain(own.map(|kind| PermissionOverwrite { allow: ROOM_MANAGE, deny: Permissions::empty(), kind }))
        .collect()
}

/// `bit` izni kapalı mı: @everyone'a yasak ve hiçbir role açık değil.
fn is_closed(overwrites: &[PermissionOverwrite], guild_id: GuildId, bit: Permissions) -> bool {
    let everyone = PermissionOverwriteType::Role(guild_id.everyone_role());
    overwrites.iter().any(|o| o.kind == everyone && o.deny.contains(bit))
        && !overwrites.iter().any(|o| matches!(o.kind, PermissionOverwriteType::Role(_)) && o.allow.contains(bit))
}

/// `bit` iznini bütün rollere kapatır ya da kategorideki hâline döndürür; öbür izinler ve üye izinleri değişmez.
fn toggled(current: &[PermissionOverwrite], category: &[PermissionOverwrite], guild_id: GuildId, bit: Permissions, close: bool) -> Vec<PermissionOverwrite> {
    let everyone = PermissionOverwriteType::Role(guild_id.everyone_role());
    let mut list = current.to_vec();
    for kind in std::iter::once(everyone).chain(category.iter().map(|o| o.kind)) {
        if matches!(kind, PermissionOverwriteType::Role(_)) && !list.iter().any(|o| o.kind == kind) {
            list.push(PermissionOverwrite { allow: Permissions::empty(), deny: Permissions::empty(), kind });
        }
    }
    for o in list.iter_mut().filter(|o| matches!(o.kind, PermissionOverwriteType::Role(_))) {
        o.allow -= bit;
        if close {
            if o.kind == everyone {
                o.deny |= bit;
            }
        } else {
            o.deny -= bit;
            if let Some(base) = category.iter().find(|c| c.kind == o.kind) {
                o.allow |= base.allow & bit;
                o.deny |= base.deny & bit;
            }
        }
    }
    list.retain(|o| !(o.allow | o.deny).is_empty());
    list
}

/// Odayı kilitler / açar (`CONNECT`) ya da gizler / gösterir (`VIEW_CHANNEL`). Kanalın yeni hâlini döner.
pub async fn set_closed(ctx: &serenity::Context, guild_id: GuildId, channel: ChannelId, bit: Permissions, close: bool) -> anyhow::Result<serenity::GuildChannel> {
    // Önbellek az önce verilen bir yasağı henüz görmemiş olabilir; izinler tazesinden değiştirilir.
    let fresh = ctx.http.get_channel(channel).await?.guild().ok_or_else(|| anyhow::anyhow!("oda bir sunucu kanalı değil"))?;
    let category = category_overwrites(ctx, guild_id, fresh.parent_id);
    Ok(channel.edit(ctx, EditChannel::new().permissions(toggled(&fresh.permission_overwrites, &category, guild_id, bit, close))).await?)
}

fn category_overwrites(ctx: &serenity::Context, guild_id: GuildId, category: Option<ChannelId>) -> Vec<PermissionOverwrite> {
    category
        .and_then(|id| ctx.cache.guild(guild_id).and_then(|g| g.channels.get(&id).map(|c| c.permission_overwrites.clone())))
        .unwrap_or_default()
}

/// Odanın adını değiştirir. Discord'un ad sınırı dolduysa dakikalarca beklemek yerine açıklama döner.
pub async fn rename(ctx: &serenity::Context, channel: ChannelId, name: &str) -> Result<serenity::GuildChannel, &'static str> {
    match tokio::time::timeout(Duration::from_secs(10), channel.edit(ctx, EditChannel::new().name(name))).await {
        Ok(Ok(channel)) => Ok(channel),
        Ok(Err(e)) => {
            warn!(channel = %channel, error = %e, "Geçici odanın adı değiştirilemedi");
            Err(EDIT_FAILED)
        }
        Err(_) => Err(RENAME_LIMIT),
    }
}

#[derive(Debug, Clone, Copy)]
struct Room {
    guild_id: GuildId,
    owner: UserId,
    created: Instant,
    /// Odaya en az bir kez girildi mi (girildiyse boşalınca beklemeden silinir).
    used: bool,
}

#[derive(Default, Clone)]
pub struct TempVoice {
    rooms: Arc<DashMap<ChannelId, Room>>,
    /// Sunucu başına: bir sunucunun yavaş oda açması diğerlerini bekletmez.
    locks: Arc<DashMap<GuildId, Arc<Mutex<()>>>>,
}

impl TempVoice {
    fn lock(&self, guild: GuildId) -> Arc<Mutex<()>> {
        Arc::clone(&self.locks.entry(guild).or_default())
    }

    /// Açılışta önceki odaları yükler (boş olanlar ilk ses olayında silinir).
    pub async fn load(&self, db: &PgPool) -> anyhow::Result<()> {
        let rows: Vec<(i64, i64, i64)> = sqlx::query_as("SELECT channel_id, guild_id, owner_id FROM temp_voice_channels")
            .fetch_all(db)
            .await?;
        let old = Instant::now().checked_sub(GRACE).unwrap_or_else(Instant::now);
        for (channel, guild, owner) in rows {
            if let (Some(c), Some(g), Some(o)) = (to_id(Some(channel)), to_id(Some(guild)), to_id(Some(owner))) {
                self.rooms.insert(
                    ChannelId::new(c),
                    Room { guild_id: GuildId::new(g), owner: UserId::new(o), created: old, used: true },
                );
            }
        }
        Ok(())
    }

    pub fn owner_of(&self, channel: ChannelId) -> Option<UserId> {
        self.rooms.get(&channel).map(|r| r.owner)
    }

    pub fn room_of_user(&self, guild_id: GuildId, user: UserId) -> Option<ChannelId> {
        self.rooms.iter().find(|r| r.guild_id == guild_id && r.owner == user).map(|r| *r.key())
    }

    pub async fn set_owner(&self, db: &PgPool, channel: ChannelId, owner: UserId) -> anyhow::Result<()> {
        if let Some(mut room) = self.rooms.get_mut(&channel) {
            room.owner = owner;
        }
        sqlx::query("UPDATE temp_voice_channels SET owner_id = $2 WHERE channel_id = $1")
            .bind(snowflake(channel.get())?)
            .bind(snowflake(owner.get())?)
            .execute(db)
            .await?;
        Ok(())
    }

    /// Ses durumu değişti: oda oluşturma kanalına girildiyse oda açar, boşalan odaları siler.
    pub async fn on_voice_update(&self, ctx: &serenity::Context, data: &Data, new: &VoiceState) {
        let Some(guild_id) = new.guild_id else {
            return;
        };
        let has_rooms = self.rooms.iter().any(|r| r.guild_id == guild_id);
        let hub = match data.guild_configs.get(&data.db, guild_id).await {
            Ok(cfg) => cfg.tempvoice_hub,
            Err(e) => {
                warn!(guild = %guild_id, error = ?e, "Sunucu ayarları okunamadı");
                return;
            }
        };
        if hub.is_none() && !has_rooms {
            return;
        }

        if let Some(mut room) = new.channel_id.and_then(|c| self.rooms.get_mut(&c)) {
            room.used = true;
        }
        let lock = self.lock(guild_id);
        let _guard = lock.lock().await;
        if let (Some(hub), Some(joined)) = (hub, new.channel_id) {
            if hub == joined {
                let defaults = data.settings.get::<TempVoiceSettings>(&data.db, guild_id).await.unwrap_or_default();
                if let Err(e) = self.open_room(ctx, &data.db, &defaults, guild_id, hub, new.user_id, new.member.as_ref()).await {
                    warn!(guild = %guild_id, error = ?e, "Geçici oda açılamadı");
                }
            }
        }
        self.sweep(ctx, &data.db, guild_id).await;
    }

    /// Yeni geçici ses odası açar ve üyeyi oraya taşır.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_room(
        &self,
        ctx: &serenity::Context,
        db: &PgPool,
        defaults: &TempVoiceSettings,
        guild_id: GuildId,
        hub: ChannelId,
        user: UserId,
        member: Option<&serenity::Member>,
    ) -> anyhow::Result<ChannelId> {
        if let Some(room) = self.room_of_user(guild_id, user) {
            // Kanal elle/bot kapalıyken silindiyse kayıt bayattır: unut ve yenisini aç.
            let exists = ctx.cache.guild(guild_id).is_some_and(|g| g.channels.contains_key(&room));
            if exists {
                let _ = guild_id.move_member(ctx, user, room).await;
                return Ok(room);
            }
            let _ = self.forget(db, room).await;
        }

        let bot_id = ctx.cache.current_user().id;
        let (category, display, avatar_url, max_kbps, bot_permissions) = {
            let guild = ctx.cache.guild(guild_id);
            let max_kbps = guild.as_ref().map_or(96, |g| max_bitrate_kbps(g.premium_tier));
            let category = guild.as_ref().and_then(|g| g.channels.get(&hub)).and_then(|c| c.parent_id);
            let display = member
                .map(|m| m.display_name().to_owned())
                .or_else(|| guild.as_ref().and_then(|g| g.members.get(&user)).map(|m| m.display_name().to_owned()))
                .unwrap_or_else(|| "Üye".to_owned());
            let avatar = member.and_then(|m| m.user.avatar_url()).unwrap_or_else(|| {
                guild.as_ref().and_then(|g| g.members.get(&user)).and_then(|m| m.user.avatar_url()).unwrap_or_default()
            });
            let bot_permissions = guild.as_ref().and_then(|g| g.members.get(&bot_id).map(|me| g.member_permissions(me))).unwrap_or(ROOM_MANAGE);
            (category, display, avatar, max_kbps, bot_permissions)
        };

        let overwrites = room_overwrites(&category_overwrites(ctx, guild_id, category), bot_permissions, user, bot_id);
        let number = self.rooms.iter().filter(|r| r.guild_id == guild_id).count() + 1;
        let mut builder = CreateChannel::new(defaults.room_name(&display, number))
            .kind(ChannelType::Voice)
            .permissions(overwrites)
            .audit_log_reason("Geçici ses odası");
        if defaults.user_limit > 0 {
            builder = builder.user_limit(defaults.user_limit.min(99));
        }
        if defaults.bitrate_kbps > 0 {
            builder = builder.bitrate(defaults.bitrate_kbps.clamp(8, max_kbps) * 1000);
        }
        if let Some(category) = category {
            builder = builder.category(category);
        }
        let channel = guild_id.create_channel(ctx, builder).await?;
        self.rooms.insert(channel.id, Room { guild_id, owner: user, created: Instant::now(), used: false });
        // Kayıt yazılamasa da oda çalışır ve boşalınca silinir; yalnız yeniden başlatma onu unutur.
        if let Err(e) = remember(db, channel.id, guild_id, user).await {
            warn!(guild = %guild_id, channel = %channel.id, error = ?e, "Geçici oda kaydedilemedi");
        }

        // `used` burada açılmaz: üyenin odaya girdiği önbelleğe henüz işlenmediyse yeni oda boş sanılıp silinirdi. Giriş olayı açar.
        if let Err(e) = guild_id.move_member(ctx, user, channel.id).await {
            debug!(error = %e, "Üye geçici odaya taşınamadı");
        }
        // Kimse girmezse ya da hemen çıkılırsa başka ses olayı gelmeyebilir; süre dolunca yeniden bak.
        let this = self.clone();
        let (ctx2, db2) = (ctx.clone(), db.clone());
        tokio::spawn(async move {
            tokio::time::sleep(GRACE + Duration::from_secs(2)).await;
            this.clean(&ctx2, &db2, guild_id).await;
        });
        info!(guild = %guild_id, channel = %channel.id, owner = %user, "Geçici oda açıldı");

        // Ses kanalının sohbetine oda yönetim kartı davetini gönderir:
        let manage_button = CreateButton::new(format!("{PREFIX}manage:{}", channel.id))
            .label("Odamı Yönet")
            .emoji(serenity::ReactionType::Unicode("⚙️".to_string()))
            .style(ButtonStyle::Secondary);
        let mut intro_embed = CreateEmbed::new()
            .title(format!("🎧 {display} Odası Açıldı!"))
            .description(
                "Odanızı kilitlemek, adını ve limitini değiştirmek ya da arkadaşlarınızı yönetmek için aşağıdaki butona tıklayın.\n\n\
                 _Kontrol paneli **yalnızca size özel** (gizli) olarak açılacaktır._"
            )
            .colour(serenity::Colour::from_rgb(32, 102, 148));
        if !avatar_url.is_empty() {
            intro_embed = intro_embed.thumbnail(avatar_url);
        }
        let msg = CreateMessage::new()
            .embed(intro_embed)
            .components(vec![CreateActionRow::Buttons(vec![manage_button])]);
        let _ = channel.id.send_message(ctx, msg).await;

        Ok(channel.id)
    }

    pub async fn clean(&self, ctx: &serenity::Context, db: &PgPool, guild_id: GuildId) -> usize {
        let lock = self.lock(guild_id);
        let _guard = lock.lock().await;
        self.sweep(ctx, db, guild_id).await
    }

    async fn sweep(&self, ctx: &serenity::Context, db: &PgPool, guild_id: GuildId) -> usize {
        let candidates: Vec<ChannelId> = self
            .rooms
            .iter()
            .filter(|r| r.guild_id == guild_id && (r.used || r.created.elapsed() >= GRACE))
            .map(|r| *r.key())
            .collect();
        if candidates.is_empty() {
            return 0;
        }
        let empty: Vec<ChannelId> = match ctx.cache.guild(guild_id) {
            Some(guild) => candidates
                .into_iter()
                .filter(|c| !guild.voice_states.values().any(|vs| vs.channel_id == Some(*c)))
                .collect(),
            None => return 0,
        };
        let mut count = 0;
        for channel in empty {
            if !remove_channel(&ctx.http, channel).await {
                continue;
            }
            count += 1;
            if let Err(e) = self.forget(db, channel).await {
                warn!(error = ?e, "Geçici oda kaydı silinemedi");
            }
        }
        count
    }

    pub async fn forget(&self, db: &PgPool, channel: ChannelId) -> anyhow::Result<()> {
        if self.rooms.remove(&channel).is_some() {
            sqlx::query("DELETE FROM temp_voice_channels WHERE channel_id = $1")
                .bind(snowflake(channel.get())?)
                .execute(db)
                .await?;
        }
        Ok(())
    }
}

async fn remember(db: &PgPool, channel: ChannelId, guild_id: GuildId, owner: UserId) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO temp_voice_channels (channel_id, guild_id, owner_id) VALUES ($1, $2, $3)")
        .bind(snowflake(channel.get())?)
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(owner.get())?)
        .execute(db)
        .await?;
    Ok(())
}

/// Görseldeki ayar kartını üretir: (Embed, Bileşenler).
/// `fresh`: az önce değiştirilen kanalın yeni hâli (önbelleğe henüz işlenmemiş olabilir).
pub async fn build_settings_card(
    ctx: &serenity::Context,
    guild_id: GuildId,
    channel_id: ChannelId,
    owner_id: UserId,
    fresh: Option<&serenity::GuildChannel>,
) -> (CreateEmbed, Vec<CreateActionRow>) {
    let (display, avatar_url, member_count, user_limit, is_locked) = {
        let guild = ctx.cache.guild(guild_id);
        let member = guild.as_ref().and_then(|g| g.members.get(&owner_id));
        let display = member
            .map(|m| m.display_name().to_owned())
            .unwrap_or_else(|| "Üye".to_owned());
        let avatar = member
            .and_then(|m| m.user.avatar_url())
            .unwrap_or_else(|| "https://cdn.discordapp.com/embed/avatars/0.png".to_owned());

        let count = guild
            .as_ref()
            .map(|g| g.voice_states.values().filter(|vs| vs.channel_id == Some(channel_id)).count())
            .unwrap_or(0);

        let channel = fresh.or_else(|| guild.as_ref().and_then(|g| g.channels.get(&channel_id)));
        let limit = channel.and_then(|c| c.user_limit).unwrap_or(0);

        let locked = channel.is_some_and(|c| is_closed(&c.permission_overwrites, guild_id, Permissions::CONNECT));

        (display, avatar, count, limit, locked)
    };

    let limit_str = if user_limit == 0 {
        "limitsiz".to_owned()
    } else {
        format!("{user_limit} kişi")
    };
    let lock_icon = if is_locked { "🔒" } else { "🔓" };
    let lock_text = if is_locked { "Kilitli" } else { "Herkese açık" };
    let lock_btn_label = if is_locked { "Kilidi Aç" } else { "Kilitle" };
    let lock_btn_icon = if is_locked { "🔓" } else { "🔒" };

    let description = format!(
        "👑 {} · 👤 {} kişi - {}\n{} {} · Oda yetkilileri: yok",
        owner_id.mention(),
        member_count,
        limit_str,
        lock_icon,
        lock_text
    );

    let embed = CreateEmbed::new()
        .title(format!("🎵 {display}"))
        .description(description)
        .thumbnail(avatar_url)
        .colour(serenity::Colour::from_rgb(31, 41, 55)); // Koyu şık gri/teal

    // 1. Satır: [🔒 Kilitle] [👤 Limit] [✏️ Ad] [🗑️ Kapat]
    let row1 = vec![
        CreateButton::new(format!("{PREFIX}lock:{channel_id}"))
            .label(lock_btn_label)
            .emoji(serenity::ReactionType::Unicode(lock_btn_icon.to_string()))
            .style(ButtonStyle::Secondary),
        CreateButton::new(format!("{PREFIX}limit:{channel_id}"))
            .label("Limit")
            .emoji(serenity::ReactionType::Unicode("👤".to_string()))
            .style(ButtonStyle::Secondary),
        CreateButton::new(format!("{PREFIX}rename:{channel_id}"))
            .label("Ad")
            .emoji(serenity::ReactionType::Unicode("✏️".to_string()))
            .style(ButtonStyle::Secondary),
        CreateButton::new(format!("{PREFIX}devret:{channel_id}"))
            .label("Kapat")
            .emoji(serenity::ReactionType::Unicode("🗑️".to_string()))
            .style(ButtonStyle::Danger),
    ];

    // 2. Satır: Kullanıcı Seçim Menüsü
    let user_select = CreateSelectMenu::new(
        format!("{PREFIX}select_user:{channel_id}"),
        CreateSelectMenuKind::User { default_users: None },
    )
    .placeholder("👤 Bir kişi seç: izin ver, at, yasakla...");

    let components = vec![
        CreateActionRow::Buttons(row1),
        CreateActionRow::SelectMenu(user_select),
    ];

    (embed, components)
}

/// Değişiklikten sonraki kart; değişiklik yapılamadıysa nedeni üstünde yazar.
async fn updated_card(
    ctx: &serenity::Context,
    guild_id: GuildId,
    channel_id: ChannelId,
    owner: UserId,
    changed: Result<serenity::GuildChannel, &'static str>,
) -> EditInteractionResponse {
    let (embed, components) = build_settings_card(ctx, guild_id, channel_id, owner, changed.as_ref().ok()).await;
    EditInteractionResponse::new().content(changed.err().unwrap_or_default()).embed(embed).components(components)
}

/// "Kendi odanı oluştur" panel mesajı (ekran görüntüsündeki en üstteki mesaj).
pub fn build_main_hub_message() -> (CreateEmbed, Vec<CreateActionRow>) {
    let embed = CreateEmbed::new()
        .title("Kendi odanı oluştur")
        .description(
            "Arkadaşlarınla baş başa oynamak için sana özel bir ses odası aç. Kilitle, limit koy, kimin girebileceğine sen karar ver.\n\n\
             **NASIL ÇALIŞIR?**\n\
             • **Oda Oluştur** butonuna bas, odan anında açılsın.\n\
             • **60 saniye** içinde odana katıl, yoksa oda kapanır.\n\
             • Odanı ses kanalının sohbetindeki kontrol panelinden ya da **Odamı Yönet** butonundan yönet.\n\
             • Odadan çıksan da oda senin kalır; oda tamamen boşalınca otomatik silinir.\n\n\
             *Noi apriamo la strada, chi viene dopo segue solo le nostre orme.*"
        )
        .colour(serenity::Colour::from_rgb(255, 102, 0)); // Turuncu vurgulu

    let row = vec![
        CreateButton::new(format!("{PREFIX}create_btn"))
            .label("Oda Oluştur")
            .emoji(serenity::ReactionType::Unicode("🔊".to_string()))
            .style(ButtonStyle::Success),
        CreateButton::new(format!("{PREFIX}manage_my"))
            .label("Odamı Yönet")
            .emoji(serenity::ReactionType::Unicode("⚙️".to_string()))
            .style(ButtonStyle::Secondary),
    ];

    (embed, vec![CreateActionRow::Buttons(row)])
}

/// Buton ve menü etkileşimlerini işler.
pub async fn handle_component(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let Some(guild_id) = interaction.guild_id else {
        return Ok(());
    };
    let custom_id = &interaction.data.custom_id;
    let action_str = custom_id.strip_prefix(PREFIX).unwrap_or_default();
    let parts: Vec<&str> = action_str.split(':').collect();
    let action = parts.first().copied().unwrap_or_default();

    // 1. Hub'daki "Oda Oluştur" butonu
    if action == "create_btn" {
        let user = interaction.user.id;
        let hub = match data.guild_configs.get(&data.db, guild_id).await {
            Ok(cfg) => cfg.tempvoice_hub,
            Err(_) => None,
        };
        let Some(hub) = hub else {
            let reply = CreateInteractionResponseMessage::new()
                .content("❌ Bu sunucuda geçici oda sistemi henüz ayarlanmamış.")
                .ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
            return Ok(());
        };

        // Kanal açmak 3 saniyeyi aşabilir; önce yanıtı ertele ki etkileşim zaman aşımına düşmesin.
        interaction
            .create_response(ctx, CreateInteractionResponse::Defer(CreateInteractionResponseMessage::new().ephemeral(true)))
            .await?;
        let defaults = data.settings.get::<TempVoiceSettings>(&data.db, guild_id).await.unwrap_or_default();
        // Düğmeye iki kez basılırsa iki oda açılmasın.
        let opened = {
            let lock = data.tempvoice.lock(guild_id);
            let _guard = lock.lock().await;
            data.tempvoice.open_room(ctx, &data.db, &defaults, guild_id, hub, user, interaction.member.as_ref()).await
        };
        let channel_id = match opened {
            Ok(c) => c,
            Err(e) => {
                warn!(guild = %guild_id, error = ?e, "Geçici oda açılamadı");
                interaction
                    .edit_response(ctx, EditInteractionResponse::new().content("❌ Oda açılamadı. Botun **Kanalları Yönet** ve **Üyeleri Taşı** izni olduğundan emin ol."))
                    .await?;
                return Ok(());
            }
        };
        let link_btn = CreateButton::new_link(format!("https://discord.com/channels/{}/{}", guild_id.get(), channel_id.get()))
            .label("Odaya Git ↗");

        let ready_embed = CreateEmbed::new()
            .title("Odan hazır 🎵")
            .description(format!(
                "🔊 🎧 <#{}> odası açıldı. **60 saniye** içinde katılmazsan oda kapanır.\n\
                 Kontrol paneli ses kanalının sohbetinde.",
                channel_id.get()
            ))
            .colour(serenity::Colour::from_rgb(32, 102, 148));

        let reply = EditInteractionResponse::new()
            .embed(ready_embed)
            .components(vec![CreateActionRow::Buttons(vec![link_btn])]);
        interaction.edit_response(ctx, reply).await?;
        return Ok(());
    }

    // 2. Hub'daki "Odamı Yönet" butonu
    if action == "manage_my" {
        let user = interaction.user.id;
        let room_opt = data.tempvoice.room_of_user(guild_id, user);
        let Some(channel_id) = room_opt else {
            let reply = CreateInteractionResponseMessage::new()
                .content("Şu an açık bir odan yok. **Oda Oluştur** butonuyla hemen açabilirsin.")
                .ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
            return Ok(());
        };

        let (embed, components) = build_settings_card(ctx, guild_id, channel_id, user, None).await;
        let reply = CreateInteractionResponseMessage::new()
            .embed(embed)
            .components(components)
            .ephemeral(true);
        interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        return Ok(());
    }

    // Kanal ID'si gerektiren eylemler
    let channel_id: ChannelId = parts.get(1).and_then(|id| id.parse::<u64>().ok()).map(ChannelId::new).unwrap_or_default();
    let owner = data.tempvoice.owner_of(channel_id);

    // Oda yönetim kartını açma (ses kanalının sohbetindeki butondan)
    if action == "manage" {
        let user = interaction.user.id;
        if owner != Some(user) {
            let reply = CreateInteractionResponseMessage::new()
                .content("❌ Bu oda sana ait değil; ayar kartını yalnızca oda sahibi açabilir.")
                .ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
            return Ok(());
        }

        let (embed, components) = build_settings_card(ctx, guild_id, channel_id, user, None).await;
        let reply = CreateInteractionResponseMessage::new()
            .embed(embed)
            .components(components)
            .ephemeral(true);
        interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        return Ok(());
    }

    // Sahiplik kontrolü
    if owner != Some(interaction.user.id) {
        let reply = CreateInteractionResponseMessage::new()
            .content("❌ Bu odayı yönetme yetkin yok.")
            .ephemeral(true);
        interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        return Ok(());
    }

    match action {
        "lock" => {
            // Discord'a birkaç istek gider; önce yanıt verilir ki etkileşim zaman aşımına düşmesin.
            interaction.create_response(ctx, CreateInteractionResponse::Acknowledge).await?;
            let locked = ctx
                .cache
                .guild(guild_id)
                .and_then(|g| g.channels.get(&channel_id).map(|c| is_closed(&c.permission_overwrites, guild_id, Permissions::CONNECT)))
                .unwrap_or(false);
            let changed = set_closed(ctx, guild_id, channel_id, Permissions::CONNECT, !locked).await.map_err(|e| {
                warn!(channel = %channel_id, error = %e, "Geçici oda kilidi değiştirilemedi");
                EDIT_FAILED
            });
            interaction.edit_response(ctx, updated_card(ctx, guild_id, channel_id, interaction.user.id, changed).await).await?;
        }
        "limit" => {
            let modal = CreateModal::new(format!("{PREFIX}modal_limit:{channel_id}"), "Kişi Sayısı Sınırı")
                .components(vec![modals::text_field("limit", "Kişi sayısı sınırı (0-99, 0 = sınırsız)", false, true, 2)]);
            interaction.create_response(ctx, CreateInteractionResponse::Modal(modal)).await?;
        }
        "rename" => {
            let modal = CreateModal::new(format!("{PREFIX}modal_rename:{channel_id}"), "Yeni Oda Adı")
                .components(vec![modals::text_field("name", "Odanın yeni adını yaz", false, true, 90)]);
            interaction.create_response(ctx, CreateInteractionResponse::Modal(modal)).await?;
        }
        "devret" => {
            let row = vec![
                CreateButton::new(format!("{PREFIX}confirm_delete:{channel_id}"))
                    .label("Odayı Kapat")
                    .style(ButtonStyle::Danger),
            ];
            let reply = CreateInteractionResponseMessage::new()
                .content("⚠️ Odanı kapatmak istiyor musun?")
                .components(vec![CreateActionRow::Buttons(row)])
                .ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        }
        "confirm_delete" => {
            let text = if remove_channel(&ctx.http, channel_id).await {
                let _ = data.tempvoice.forget(&data.db, channel_id).await;
                "🗑️ Odan kapatıldı."
            } else {
                "❌ Oda kapatılamadı. Botun **Kanalları Yönet** izni olduğundan emin ol ya da biraz sonra tekrar dene."
            };
            let reply = CreateInteractionResponseMessage::new().content(text).ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        }
        "select_user" => {
            let selected_user_id = match &interaction.data.kind {
                serenity::ComponentInteractionDataKind::UserSelect { values } => values.first().copied(),
                _ => None,
            };
            let Some(target) = selected_user_id else {
                return Ok(());
            };

            let row = vec![
                CreateButton::new(format!("{PREFIX}perm_allow:{channel_id}:{target}"))
                    .label("İzin Ver")
                    .emoji(serenity::ReactionType::Unicode("✅".to_string()))
                    .style(ButtonStyle::Success),
                CreateButton::new(format!("{PREFIX}perm_kick:{channel_id}:{target}"))
                    .label("Odadan At")
                    .emoji(serenity::ReactionType::Unicode("🚪".to_string()))
                    .style(ButtonStyle::Secondary),
                CreateButton::new(format!("{PREFIX}perm_ban:{channel_id}:{target}"))
                    .label("Yasakla")
                    .emoji(serenity::ReactionType::Unicode("🚫".to_string()))
                    .style(ButtonStyle::Danger),
            ];

            let reply = CreateInteractionResponseMessage::new()
                .content(format!("👤 <@{target}> için ne yapmak istiyorsun?"))
                .components(vec![CreateActionRow::Buttons(row)])
                .ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        }
        "perm_allow" | "perm_kick" | "perm_ban" if target_problem(ctx, interaction.user.id, &parts).is_some() => {
            let text = target_problem(ctx, interaction.user.id, &parts).unwrap_or_default();
            let reply = CreateInteractionResponseMessage::new().content(text).ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        }
        "perm_allow" => {
            let target: UserId = parts.get(2).and_then(|id| id.parse::<u64>().ok()).map(UserId::new).unwrap_or_default();
            let ow = PermissionOverwrite {
                allow: Permissions::VIEW_CHANNEL | Permissions::CONNECT | Permissions::SPEAK,
                deny: Permissions::empty(),
                kind: PermissionOverwriteType::Member(target),
            };
            let text = match channel_id.create_permission(ctx, ow).await {
                Ok(()) => format!("✅ <@{target}> kullanıcısına odaya giriş izni verildi."),
                Err(_) => EDIT_FAILED.to_owned(),
            };
            let reply = CreateInteractionResponseMessage::new().content(text).ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        }
        "perm_kick" => {
            let target: UserId = parts.get(2).and_then(|id| id.parse::<u64>().ok()).map(UserId::new).unwrap_or_default();
            // Yalnızca bu odadaki üye çıkarılır; başka ses kanalındakine dokunulmaz.
            let text = if in_room(ctx, guild_id, channel_id, target) {
                let _ = guild_id.disconnect_member(ctx, target).await;
                format!("🚪 <@{target}> odadan çıkarıldı.")
            } else {
                "Bu üye odanda değil.".to_owned()
            };
            let reply = CreateInteractionResponseMessage::new().content(text).ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        }
        "perm_ban" => {
            let target: UserId = parts.get(2).and_then(|id| id.parse::<u64>().ok()).map(UserId::new).unwrap_or_default();
            let ow = PermissionOverwrite {
                allow: Permissions::empty(),
                deny: Permissions::CONNECT,
                kind: PermissionOverwriteType::Member(target),
            };
            let banned = channel_id.create_permission(ctx, ow).await;
            if in_room(ctx, guild_id, channel_id, target) {
                let _ = guild_id.disconnect_member(ctx, target).await;
            }
            let text = match banned {
                Ok(()) => format!("🚫 <@{target}> artık odana giremez."),
                Err(_) => EDIT_FAILED.to_owned(),
            };
            let reply = CreateInteractionResponseMessage::new().content(text).ephemeral(true);
            interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        }
        _ => {}
    }

    Ok(())
}

/// Üye şu an bu ses odasında mı?
fn in_room(ctx: &serenity::Context, guild_id: GuildId, channel: ChannelId, user: UserId) -> bool {
    ctx.cache
        .guild(guild_id)
        .is_some_and(|g| g.voice_states.get(&user).is_some_and(|vs| vs.channel_id == Some(channel)))
}

/// Oda sahibi kendine veya bota işlem yapamaz (`/oda` komutlarındaki kuralın aynısı).
fn target_problem(ctx: &serenity::Context, actor: UserId, parts: &[&str]) -> Option<&'static str> {
    let target = parts.get(2).and_then(|id| id.parse::<u64>().ok())?;
    if target == actor.get() {
        Some("Bunu kendine yapamazsın.")
    } else if target == ctx.cache.current_user().id.get() {
        Some("Beni odamdan edemezsin. 🙂")
    } else {
        None
    }
}

/// Modal formlarını işler.
pub async fn handle_modal(ctx: &serenity::Context, data: &Data, modal: &ModalInteraction) -> anyhow::Result<()> {
    let Some(guild_id) = modal.guild_id else {
        return Ok(());
    };
    let custom_id = &modal.data.custom_id;
    let action_str = custom_id.strip_prefix(PREFIX).unwrap_or_default();
    let parts: Vec<&str> = action_str.split(':').collect();
    let action = parts.first().copied().unwrap_or_default();
    let channel_id: ChannelId = parts.get(1).and_then(|id| id.parse::<u64>().ok()).map(ChannelId::new).unwrap_or_default();

    let owner = data.tempvoice.owner_of(channel_id);
    if owner != Some(modal.user.id) {
        let reply = CreateInteractionResponseMessage::new()
            .content("❌ Bu odayı yönetme yetkin yok.")
            .ephemeral(true);
        modal.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        return Ok(());
    }

    let value = modals::values(modal).into_iter().next().unwrap_or_default();

    match action {
        "modal_limit" => {
            let Ok(limit) = value.trim().parse::<u32>().map(|n| n.min(99)) else {
                let reply = CreateInteractionResponseMessage::new().content("❌ 0 ile 99 arasında bir sayı yaz (0 = sınırsız).").ephemeral(true);
                modal.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
                return Ok(());
            };
            modal.create_response(ctx, CreateInteractionResponse::Acknowledge).await?;
            let changed = channel_id.edit(ctx, EditChannel::new().user_limit(limit)).await.map_err(|_| EDIT_FAILED);
            modal.edit_response(ctx, updated_card(ctx, guild_id, channel_id, modal.user.id, changed).await).await?;
        }
        "modal_rename" => {
            modal.create_response(ctx, CreateInteractionResponse::Acknowledge).await?;
            let name = value.trim();
            if !name.is_empty() {
                let changed = rename(ctx, channel_id, name).await;
                modal.edit_response(ctx, updated_card(ctx, guild_id, channel_id, modal.user.id, changed).await).await?;
            }
        }
        _ => {}
    }

    Ok(())
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn room_names_and_bitrate() {
        let defaults = TempVoiceSettings::default();
        assert_eq!(defaults.room_name("Ali", 2), "🔊 Ali odası");
        let custom = TempVoiceSettings { name_template: "🎮 Oda #{sayı} · {kullanıcı}".to_owned(), ..TempVoiceSettings::default() };
        assert_eq!(custom.room_name("Ali", 3), "🎮 Oda #3 · Ali");
        assert_eq!(max_bitrate_kbps(serenity::PremiumTier::Tier0), 96);
        assert_eq!(max_bitrate_kbps(serenity::PremiumTier::Tier2), 256);
    }

    #[test]
    fn rooms_keep_the_privacy_of_their_category() {
        let (guild, staff, user, bot) = (GuildId::new(1), serenity::RoleId::new(5), UserId::new(7), UserId::new(8));
        let (view, connect, none) = (Permissions::VIEW_CHANNEL, Permissions::CONNECT, Permissions::empty());
        let role = |id, allow, deny| PermissionOverwrite { allow, deny, kind: PermissionOverwriteType::Role(id) };
        let everyone = guild.everyone_role();
        let category = [role(everyone, none, view | connect), role(staff, view | connect | Permissions::MANAGE_ROLES, none)];

        let room = room_overwrites(&category, Permissions::empty(), user, bot);
        assert!(room.contains(&role(everyone, none, view | connect)), "özel kategorideki oda herkese açılmaz");
        assert!(room.contains(&role(staff, view | connect, none)), "botun veremeyeceği izin çıkarılır");
        assert_eq!(room.len(), 4);

        // Kilit, kategoride izinli rolü de dışarıda bırakır; açılınca kategorinin izinleri aynen döner.
        assert!(!is_closed(&room, guild, connect));
        let locked = toggled(&room, &category, guild, connect, true);
        assert!(is_closed(&locked, guild, connect) && !is_closed(&locked, guild, view));
        assert_eq!(toggled(&locked, &category, guild, connect, false), room);

        // Herkese açık kategoride kilit @everyone kaydını ekler, açılınca kaldırır; verilen üye yasağı kalır.
        let banned = PermissionOverwrite { allow: none, deny: connect, kind: PermissionOverwriteType::Member(UserId::new(9)) };
        let mut open = room_overwrites(&[], none, user, bot);
        open.push(banned.clone());
        let locked = toggled(&open, &[], guild, connect, true);
        assert!(is_closed(&locked, guild, connect) && locked.contains(&banned));
        assert_eq!(toggled(&locked, &[], guild, connect, false), open);
    }

    #[tokio::test]
    async fn rooms_that_could_not_be_deleted_are_remembered() -> anyhow::Result<()> {
        use crate::net::tests::fake_discord;
        assert!(!remove_channel(&fake_discord(None).await?, ChannelId::new(3)).await);
        assert!(!remove_channel(&fake_discord(Some("403 Forbidden")).await?, ChannelId::new(3)).await);
        assert!(remove_channel(&fake_discord(Some("404 Not Found")).await?, ChannelId::new(3)).await);
        Ok(())
    }
}
