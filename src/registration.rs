//! Üye kayıt sistemi (Türk sunucularında yaygın "kayıt"): yeni üye "Kayıtsız" rolüyle girer, kayıt kanalına
//! karşılama düşer; kayıt yetkilisi `/üye kaydet` ya da mesajdaki butonlarla isim / yaş yazıp kayıt rolünü verir.
//! İsteğe bağlı olarak üye butonla kendi kendine kaydolabilir.
//!
//! Kayıt rolleri sunucunun tanımladığı genel bir listedir (erkek / kız gibi ayrımlar kodda yoktur).
//! Ses kaydı (`/kayıt`, `kayit:` Redis öneki) ile karışmasın diye ad ve önek `uyekayit`.
//! Kapalıyken giriş olayında yalnızca bellekteki ayar okunur; başka iş yapılmaz.

use std::fmt::Write as _;

use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow, CreateAllowedMentions, CreateButton, CreateEmbed,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, CreateModal, EditMember, GuildId, Mentionable,
    ModalInteraction, Permissions, RoleId, UserId,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{info, warn};

use crate::data::Data;
use crate::db::snowflake;
use crate::modals;
use crate::settings::PluginConfig;

pub const PREFIX: &str = "uyekayit:";
pub const MAX_ROLES: usize = 10;
pub const DEFAULT_FORMAT: &str = "{tag} {isim} | {yaş}";
const NAME_MAX: usize = 24;
/// Discord takma ad sınırı.
const NICK_MAX: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegistrationSettings {
    pub enabled: bool,
    /// Yeni gelen üyeye verilen, kayıtla alınan rol.
    pub unregistered_role: Option<u64>,
    /// Karşılama ve kayıt butonlarının gittiği kanal.
    pub channel: Option<u64>,
    /// Kayıt yetkilisi rolü (Rolleri Yönet + Kullanıcı Adlarını Yönet izni olanlar da kayıt yapabilir).
    pub staff_role: Option<u64>,
    /// Kayıtta verilebilecek roller.
    pub roles: Vec<RegistrationRole>,
    /// Takma ad biçimi: `{tag}`, `{isim}`, `{yaş}`. Boşsa `DEFAULT_FORMAT`.
    pub name_format: Option<String>,
    /// İsmin başına konan sunucu sembolü (`{tag}`).
    pub tag: Option<String>,
    /// En düşük yaş; 0 = sınır yok.
    pub min_age: u32,
    /// Doluysa üye butonla kendi kendine kaydolur ve bu rolü alır.
    pub self_role: Option<u64>,
    /// Kayıt kaydının yazıldığı kanal; boşsa olay kayıt kanalı.
    pub log_channel: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegistrationRole {
    pub role: u64,
    /// Butondaki yazı; boşsa rolün adı.
    pub label: Option<String>,
}

impl PluginConfig for RegistrationSettings {
    const KEY: &'static str = "uye_kayit";
}

impl RegistrationSettings {
    /// Yaş sorulmalı mı? (sınır varsa ya da biçimde geçiyorsa)
    pub fn needs_age(&self) -> bool {
        self.min_age > 0 || self.format().contains("{yaş}") || self.format().contains("{yas}")
    }

    fn format(&self) -> &str {
        self.name_format.as_deref().filter(|f| !f.trim().is_empty()).unwrap_or(DEFAULT_FORMAT)
    }

    fn is_listed(&self, role: RoleId) -> bool {
        self.roles.iter().any(|r| r.role == role.get()) || self.self_role == Some(role.get())
    }
}

/// İsmi temizler: harf, boşluk, kesme ve tire; her kelimenin ilk harfi Türkçe kurala göre büyük.
pub fn clean_name(raw: &str) -> Option<String> {
    let words: Vec<String> = raw
        .split_whitespace()
        .map(|word| {
            let lower = crate::games::hangman::tr_lower(word);
            let mut chars = lower.chars();
            chars.next().map(|first| crate::games::hangman::tr_upper_char(first) + chars.as_str()).unwrap_or_default()
        })
        .collect();
    let name = words.join(" ");
    let valid = name.chars().all(|c| c.is_alphabetic() || matches!(c, ' ' | '\'' | '-' | '.'));
    (valid && (2..=NAME_MAX).contains(&name.chars().count())).then_some(name)
}

/// Biçimden takma ad üretir; boş kalan yer tutucular ve uçta kalan ayraçlar atılır, 32 karaktere kısaltılır.
pub fn format_name(format: &str, tag: Option<&str>, name: &str, age: Option<u32>) -> String {
    let age = age.map(|a| a.to_string()).unwrap_or_default();
    let text = format.replace("{tag}", tag.unwrap_or_default()).replace("{isim}", name).replace("{yaş}", &age).replace("{yas}", &age);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '|' | '-' | '•' | '・' | ','));
    text.chars().take(NICK_MAX).collect::<String>().trim_end().to_owned()
}

/// Kayıt yapabilir mi? Yönetici, Rolleri Yönet + Kullanıcı Adlarını Yönet izni ya da kayıt yetkilisi rolü.
pub fn may_register(settings: &RegistrationSettings, roles: &[RoleId], permissions: Option<Permissions>) -> bool {
    let perms = permissions.unwrap_or_default();
    perms.administrator()
        || perms.contains(Permissions::MANAGE_ROLES | Permissions::MANAGE_NICKNAMES)
        || settings.staff_role.is_some_and(|staff| roles.iter().any(|r| r.get() == staff))
}

pub async fn settings(data: &Data, guild_id: GuildId) -> std::sync::Arc<RegistrationSettings> {
    data.settings.get::<RegistrationSettings>(&data.db, guild_id).await.unwrap_or_default()
}

/// Bir kayıt isteği. `staff` boşsa üye kendi kendine kaydoluyor.
pub struct Request<'a> {
    pub target: UserId,
    pub staff: Option<UserId>,
    pub name: &'a str,
    pub age: Option<u32>,
    pub role: RoleId,
}

/// Discord reddettiyse `refused`, ulaşılamadıysa geçici hata metni.
fn why(error: &serenity::Error, refused: &str) -> String {
    if crate::net::refused(error) { refused } else { crate::net::OFFLINE }.to_owned()
}

/// Üyenin rollerinden `taken` çıkarılır, `given` eklenir.
fn swap_roles(current: &[RoleId], taken: &[RoleId], given: Option<RoleId>) -> Vec<RoleId> {
    let kept = current.iter().copied().filter(|r| !taken.contains(r) && Some(*r) != given);
    kept.chain(given).collect()
}

/// Üyenin geri alınmamış son kaydı: (kimlik, verilen roller).
async fn last_registration(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Option<(i64, Vec<RoleId>)>> {
    let row: Option<(i64, Vec<i64>)> = sqlx::query_as(
        "SELECT id, roles FROM member_registrations WHERE guild_id = $1 AND user_id = $2 AND undone_at IS NULL ORDER BY id DESC LIMIT 1",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user.get())?)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(id, roles)| (id, roles.iter().filter_map(|r| u64::try_from(*r).ok()).filter(|r| *r != 0).map(RoleId::new).collect())))
}

/// Kaydı yapar: takma ad + roller tek istekte, sonra veritabanı ve log. Hata metni kullanıcıya gösterilir.
pub async fn register(ctx: &serenity::Context, data: &Data, guild_id: GuildId, request: Request<'_>) -> Result<String, String> {
    let Request { target, staff, name: raw_name, age, role } = request;
    let settings = settings(data, guild_id).await;
    if !settings.enabled {
        return Err("Kayıt sistemi bu sunucuda kapalı (panel → Üye kaydı).".to_owned());
    }
    if !settings.is_listed(role) {
        return Err("Bu rol kayıt rolleri arasında değil; panelden ekle.".to_owned());
    }
    let name = clean_name(raw_name).ok_or_else(|| format!("İsim yalnızca harflerden oluşmalı (2–{NAME_MAX} karakter)."))?;
    if settings.needs_age() && age.is_none() {
        return Err("Yaş yazılmalı.".to_owned());
    }
    if let Some(age) = age {
        if !(1..=120).contains(&age) {
            return Err("Geçersiz yaş.".to_owned());
        }
        if age < settings.min_age {
            return Err(format!("Bu sunucuya kayıt için en az {} yaşında olmak gerekiyor.", settings.min_age));
        }
    }
    let member = guild_id.member(ctx, target).await.map_err(|e| why(&e, "Üye sunucuda bulunamadı."))?;
    if member.user.bot {
        return Err("Botlar kaydedilmez.".to_owned());
    }
    // Rol hâlâ var mı ve bot verebilir mi? (ayardan sonra yetkisi değişmiş olabilir)
    let checked = ctx.cache.guild(guild_id).and_then(|g| g.roles.get(&role).cloned()).map(|r| crate::reaction_roles::check_role(ctx, guild_id, &r));
    match checked {
        None => return Err("Kayıt rolü sunucuda yok.".to_owned()),
        Some(Err(why)) => return Err(why),
        Some(Ok(())) => {}
    }

    let nick = format_name(settings.format(), settings.tag.as_deref(), &name, age);
    // Yeniden kayıtta önceki kaydın rolü de alınır; yoksa üye iki kayıt rolünü birden taşırdı.
    let mut taken = match last_registration(&data.db, guild_id, target).await {
        Ok(last) => last.map(|(_, roles)| roles).unwrap_or_default(),
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Önceki kayıt okunamadı; eski kayıt rolü üyede kalabilir");
            Vec::new()
        }
    };
    taken.extend(settings.unregistered_role.map(RoleId::new));
    let roles = swap_roles(&member.roles, &taken, Some(role));
    let reason = match staff {
        Some(staff) => format!("Üye kaydı ({staff})"),
        None => "Üye kendi kendine kaydoldu".to_owned(),
    };
    // Sunucu sahibinin takma adı değiştirilemez; o durumda yalnızca roller verilir.
    let is_owner = ctx.cache.guild(guild_id).is_some_and(|g| g.owner_id == target);
    let mut edit = EditMember::new().roles(roles).audit_log_reason(&reason);
    if !is_owner {
        edit = edit.nickname(&nick);
    }
    crate::net::twice(|| guild_id.edit_member(ctx, target, edit.clone())).await.map_err(|e| {
        warn!(guild = %guild_id, user = %target, error = %e, "Üye kaydı uygulanamadı");
        why(&e, "Kayıt uygulanamadı: botun rolü üyenin ve kayıt rolünün üstünde olmalı, 'Rolleri Yönet' ve 'Kullanıcı Adlarını Yönet' izni olmalı.")
    })?;

    let mut note = "";
    if let Err(e) = save(&data.db, guild_id, target, staff, &name, age, role).await {
        warn!(guild = %guild_id, error = ?e, "Üye kaydı veritabanına yazılamadı");
        note = "\n⚠️ Rol verildi ama kayıt geçmişe yazılamadı; geri alınabilmesi için biraz sonra yeniden kaydet.";
    }
    info!(guild = %guild_id, user = %target, staff = ?staff, "Üye kaydedildi");
    let by = staff.map_or_else(|| "kendisi".to_owned(), |s| s.mention().to_string());
    log(ctx, data, guild_id, &settings, format!("{} kaydedildi: **{nick}**, rol {} (kaydeden: {by})", target.mention(), role.mention())).await;
    Ok(format!("✅ {} kaydedildi: **{nick}** ({}){note}", target.mention(), role.mention()))
}

async fn save(db: &PgPool, guild_id: GuildId, user: UserId, staff: Option<UserId>, name: &str, age: Option<u32>, role: RoleId) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO member_registrations (guild_id, user_id, staff_id, name, age, roles) VALUES ($1, $2, $3, $4, $5, $6)")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user.get())?)
        .bind(staff.map(|s| snowflake(s.get())).transpose()?)
        .bind(name)
        .bind(age.and_then(|a| i16::try_from(a).ok()))
        .bind(vec![snowflake(role.get())?])
        .execute(db)
        .await?;
    Ok(())
}

/// Son kaydı geri alır: kayıt rolleri alınır, kayıtsız rolü verilir, takma ad silinir.
pub async fn unregister(ctx: &serenity::Context, data: &Data, guild_id: GuildId, target: UserId, staff: UserId) -> Result<String, String> {
    let settings = settings(data, guild_id).await;
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Kayıt geri alınamadı");
        "Veritabanı hatası; tekrar dene.".to_owned()
    };
    let last = last_registration(&data.db, guild_id, target).await.map_err(failed)?;
    let member = guild_id.member(ctx, target).await.map_err(|e| why(&e, "Üye sunucuda bulunamadı."))?;
    let taken = last.as_ref().map_or(&[][..], |(_, roles)| roles);
    let roles = swap_roles(&member.roles, taken, settings.unregistered_role.map(RoleId::new));
    let reason = format!("Kayıt geri alındı ({staff})");
    let edit = EditMember::new().roles(roles).nickname("").audit_log_reason(&reason);
    crate::net::twice(|| guild_id.edit_member(ctx, target, edit.clone())).await.map_err(|e| {
        warn!(guild = %guild_id, user = %target, error = %e, "Kayıt geri alınamadı");
        why(&e, "Kayıt geri alınamadı: botun rolü üyenin üstünde olmalı.")
    })?;
    if let Some((id, _)) = last {
        if let Err(e) = sqlx::query("UPDATE member_registrations SET undone_at = now() WHERE id = $1").bind(id).execute(&data.db).await {
            warn!(error = %e, "Kayıt geri alma zamanı yazılamadı");
        }
    }
    log(ctx, data, guild_id, &settings, format!("{} kaydı geri alındı (yetkili: {})", target.mention(), staff.mention())).await;
    Ok(format!("↩️ {} kayıtsıza alındı.", target.mention()))
}

/// Bir üyenin kayıt geçmişi: (yetkili, isim, yaş, zaman, geri alındı mı), en yeni önce.
pub async fn history(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Vec<(Option<i64>, String, Option<i16>, i64, bool)>> {
    Ok(sqlx::query_as(
        "SELECT staff_id, name, age, EXTRACT(EPOCH FROM created_at)::BIGINT, undone_at IS NOT NULL FROM member_registrations
         WHERE guild_id = $1 AND user_id = $2 ORDER BY id DESC LIMIT 10",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user.get())?)
    .fetch_all(db)
    .await?)
}

/// Yetkili başına kayıt sayıları: (yetkili, toplam, son 7 gün), çoktan aza. `staff` verilirse yalnızca o.
pub async fn counts(db: &PgPool, guild_id: GuildId, staff: Option<UserId>, limit: i64) -> anyhow::Result<Vec<(i64, i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT staff_id, COUNT(*), COUNT(*) FILTER (WHERE created_at > now() - interval '7 days') FROM member_registrations
         WHERE guild_id = $1 AND staff_id IS NOT NULL AND undone_at IS NULL AND ($2::BIGINT IS NULL OR staff_id = $2)
         GROUP BY staff_id ORDER BY 2 DESC LIMIT $3",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(staff.map(|s| snowflake(s.get())).transpose()?)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

async fn log(ctx: &serenity::Context, data: &Data, guild_id: GuildId, settings: &RegistrationSettings, text: String) {
    match settings.log_channel.map(ChannelId::new) {
        Some(channel) => {
            let embed = CreateEmbed::new().title("📝 Üye kaydı").description(text).colour(serenity::Colour::DARK_GREEN);
            if let Err(e) = channel.send_message(&ctx.http, CreateMessage::new().embed(embed)).await {
                warn!(channel = %channel, error = %e, "Kayıt logu gönderilemedi");
            }
        }
        None => crate::eventlog::alert(ctx, data, guild_id, "📝 Üye kaydı", text).await,
    }
}

/// Seste olan kayıt yetkilileri (önbellekten).
pub fn staff_in_voice(ctx: &serenity::Context, guild_id: GuildId, staff_role: u64) -> Vec<UserId> {
    let Some(guild) = ctx.cache.guild(guild_id) else {
        return Vec::new();
    };
    guild
        .voice_states
        .values()
        .filter(|v| v.channel_id.is_some())
        .filter(|v| guild.members.get(&v.user_id).is_some_and(|m| m.roles.iter().any(|r| r.get() == staff_role)))
        .map(|v| v.user_id)
        .collect()
}

/// Yeni üye: kayıtsız rolü ve kayıt kanalına karşılama (yetkili butonları, açıksa "Kayıt ol").
pub async fn on_join(ctx: &serenity::Context, data: &Data, member: &serenity::Member) {
    let guild_id = member.guild_id;
    let settings = settings(data, guild_id).await;
    if !settings.enabled || member.user.bot {
        return;
    }
    if let Some(role) = settings.unregistered_role.map(RoleId::new) {
        crate::members::give_or_retry(&ctx.http, &data.scheduler, guild_id, member.user.id, &[role]).await;
    }
    let Some(channel) = settings.channel.map(ChannelId::new) else {
        return;
    };
    let user = member.user.id;
    let age_days = (serenity::Timestamp::now().unix_timestamp() - member.user.created_at().unix_timestamp()) / 86_400;
    let mut text = format!("Hesap yaşı: **{age_days} gün**.");
    if let Some(staff) = settings.staff_role {
        let _ = write!(text, "\nKayıt için {} bekleniyor.", RoleId::new(staff).mention());
        let in_voice = staff_in_voice(ctx, guild_id, staff);
        if !in_voice.is_empty() {
            let names: Vec<String> = in_voice.iter().take(10).map(|u| u.mention().to_string()).collect();
            let _ = write!(text, "\nSeste olan yetkililer: {}", names.join(", "));
        }
    }
    if settings.self_role.is_some() {
        text.push_str("\nBeklemek istemezsen **Kayıt ol** butonuyla kendin de kaydolabilirsin.");
    }
    let role_names: Vec<(u64, String)> = {
        let guild = ctx.cache.guild(guild_id);
        settings
            .roles
            .iter()
            .take(MAX_ROLES)
            .map(|r| {
                let label = r.label.clone().filter(|l| !l.trim().is_empty()).or_else(|| guild.as_ref().and_then(|g| g.roles.get(&RoleId::new(r.role)).map(|x| x.name.clone())));
                (r.role, label.unwrap_or_else(|| "Kaydet".to_owned()))
            })
            .collect()
    };
    let mut buttons: Vec<CreateButton> = role_names
        .into_iter()
        .map(|(role, label)| CreateButton::new(format!("{PREFIX}r:{user}:{role}")).label(label.chars().take(80).collect::<String>()).style(ButtonStyle::Primary))
        .collect();
    if settings.self_role.is_some() {
        buttons.push(CreateButton::new(format!("{PREFIX}s:{user}")).label("Kayıt ol").emoji('📝').style(ButtonStyle::Success));
    }
    let rows: Vec<CreateActionRow> = buttons.chunks(5).map(|chunk| CreateActionRow::Buttons(chunk.to_vec())).collect();
    let embed = CreateEmbed::new().title(format!("👋 Hoş geldin, {}!", member.user.name)).description(text).thumbnail(member.user.face());
    let message = CreateMessage::new()
        .content(user.mention().to_string())
        .embed(embed)
        .components(rows)
        .allowed_mentions(CreateAllowedMentions::new().users(vec![user]))
        // Karşılama gelmezse üye butonsuz kalır, kaydolamaz; ağ hatasında aynı `nonce` ile bir kez daha denenir.
        .nonce(serenity::Nonce::String(crate::rand_util::random_u64().to_string()))
        .enforce_nonce(true);
    if let Err(e) = crate::net::twice(|| channel.send_message(&ctx.http, message.clone())).await {
        warn!(channel = %channel, error = %e, "Kayıt karşılaması gönderilemedi");
    }
}

/// `uyekayit:{r|s|m}:...` ayrıştırması.
fn parse(id: &str) -> Option<(&str, UserId, Option<RoleId>)> {
    let mut parts = id.strip_prefix(PREFIX)?.split(':');
    let kind = parts.next()?;
    let user = parts.next()?.parse().ok().filter(|u| *u != 0).map(UserId::new)?;
    let role = parts.next().and_then(|r| r.parse().ok()).filter(|r| *r != 0).map(RoleId::new);
    Some((kind, user, role))
}

async fn reply(ctx: &serenity::Context, interaction: &ComponentInteraction, text: &str) -> anyhow::Result<()> {
    let message = CreateInteractionResponseMessage::new().content(text).ephemeral(true);
    interaction.create_response(ctx, CreateInteractionResponse::Message(message)).await?;
    Ok(())
}

/// Karşılamadaki butonlar: yetkili rol butonu ya da üyenin "Kayıt ol"u → isim / yaş formu.
pub async fn handle_component(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let (Some(guild_id), Some((kind, target, role))) = (interaction.guild_id, parse(&interaction.data.custom_id)) else {
        return Ok(());
    };
    let settings = settings(data, guild_id).await;
    let role = match kind {
        "r" => {
            let member = interaction.member.as_ref();
            let roles = member.map_or(&[][..], |m| m.roles.as_slice());
            if !may_register(&settings, roles, member.and_then(|m| m.permissions)) {
                return reply(ctx, interaction, "Kayıt yapmak için kayıt yetkilisi olmalısın.").await;
            }
            role
        }
        "s" => {
            if interaction.user.id != target {
                return reply(ctx, interaction, "Bu buton yalnızca karşılanan üye içindir.").await;
            }
            settings.self_role.map(RoleId::new)
        }
        _ => return Ok(()),
    };
    let Some(role) = role else {
        return reply(ctx, interaction, "Kendi kendine kayıt kapalı.").await;
    };
    let mut fields = vec![modals::text_field("isim", "İsim", false, true, 24)];
    if settings.needs_age() {
        fields.push(modals::text_field("yas", "Yaş", false, true, 3));
    }
    let modal = CreateModal::new(format!("{PREFIX}m:{target}:{role}"), "Üye kaydı").components(fields);
    interaction.create_response(ctx, CreateInteractionResponse::Modal(modal)).await?;
    Ok(())
}

pub async fn handle_modal(ctx: &serenity::Context, data: &Data, modal: &ModalInteraction) -> anyhow::Result<()> {
    let (Some(guild_id), Some(("m", target, Some(role)))) = (modal.guild_id, parse(&modal.data.custom_id)) else {
        return Ok(());
    };
    modal.defer_ephemeral(ctx).await?;
    let settings = settings(data, guild_id).await;
    let self_service = modal.user.id == target && settings.self_role == Some(role.get());
    let member = modal.member.as_ref();
    let staff = may_register(&settings, member.map_or(&[][..], |m| m.roles.as_slice()), member.and_then(|m| m.permissions));
    let text = if !self_service && !staff {
        "Kayıt yapmak için kayıt yetkilisi olmalısın.".to_owned()
    } else {
        let values = modals::values(modal);
        let name = values.first().cloned().unwrap_or_default();
        let age = values.get(1).map(|a| a.trim().parse::<u32>());
        match age {
            Some(Err(_)) => "Yaş bir sayı olmalı.".to_owned(),
            _ => {
                let age = age.and_then(Result::ok);
                let by = (!self_service).then_some(modal.user.id);
                let request = Request { target, staff: by, name: &name, age, role };
                register(ctx, data, guild_id, request).await.unwrap_or_else(|e| format!("⚠️ {e}"))
            }
        }
    };
    modal.edit_response(ctx, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registering_again_swaps_the_role() {
        let [other, unregistered, old, new] = [1, 2, 3, 4].map(RoleId::new);
        assert_eq!(swap_roles(&[other, unregistered], &[unregistered], Some(old)), [other, old]);
        assert_eq!(swap_roles(&[other, old], &[old, unregistered], Some(new)), [other, new]);
        // Aynı rolle yeniden kayıt rolü ne siler ne çoğaltır.
        assert_eq!(swap_roles(&[old, other], &[old, unregistered], Some(old)), [other, old]);
        assert_eq!(swap_roles(&[other, old], &[old], None), [other]);
    }

    #[test]
    fn names_are_cleaned_and_capitalised() {
        assert_eq!(clean_name("  ismail   ılgaz "), Some("İsmail Ilgaz".to_owned()));
        assert_eq!(clean_name("AYŞE"), Some("Ayşe".to_owned()));
        assert_eq!(clean_name("x"), None);
        assert_eq!(clean_name("ali123"), None);
        assert_eq!(clean_name("@everyone"), None);
    }

    #[test]
    fn format_fills_and_trims() {
        assert_eq!(format_name(DEFAULT_FORMAT, Some("★"), "Ali", Some(18)), "★ Ali | 18");
        assert_eq!(format_name(DEFAULT_FORMAT, None, "Ali", None), "Ali");
        assert_eq!(format_name("{isim}", None, &"A".repeat(40), None).chars().count(), 32);
    }

    #[test]
    fn staff_check() {
        let mut settings = RegistrationSettings { staff_role: Some(7), ..RegistrationSettings::default() };
        assert!(may_register(&settings, &[RoleId::new(7)], None));
        assert!(!may_register(&settings, &[RoleId::new(8)], Some(Permissions::MANAGE_NICKNAMES)));
        assert!(may_register(&settings, &[], Some(Permissions::MANAGE_ROLES | Permissions::MANAGE_NICKNAMES)));
        settings.staff_role = None;
        assert!(may_register(&settings, &[], Some(Permissions::ADMINISTRATOR)));
        // Varsayılan biçim yaş içerir; yaşsız biçimde sınır yoksa yaş sorulmaz.
        assert!(settings.needs_age());
        settings.name_format = Some("{tag} {isim}".to_owned());
        assert!(!settings.needs_age());
    }

    #[test]
    fn button_ids_round_trip() {
        assert_eq!(parse("uyekayit:r:5:9"), Some(("r", UserId::new(5), Some(RoleId::new(9)))));
        assert_eq!(parse("uyekayit:s:5"), Some(("s", UserId::new(5), None)));
        assert_eq!(parse("uyekayit:r:0:9"), None);
        assert_eq!(parse("baska:r:5:9"), None);
    }
}
