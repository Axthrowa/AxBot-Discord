//! Moderasyon komutları: ban, unban, kick, timeout, untimeout, karantina, warn, uyarılar, uyarı-sil, log-kanalı.
//!
//! Ortak akış: hiyerarşi kontrolü → üyeye DM → Discord işlemi → vaka kaydı → log kanalı → onay.

use std::time::Duration;

use anyhow::anyhow;
use poise::serenity_prelude::{
    self as serenity, CreateEmbed, CreateEmbedFooter, CreateMessage, EditMember, GuildId, Member,
    Mentionable, User,
};
use poise::CreateReply;
use tracing::debug;

use crate::data::Context;
use crate::error::Error;
use crate::guild_config::Setting;
use crate::moderation::{self, duration, hierarchy, ModAction, NewCase};
use crate::modlog::CaseLog;
use crate::net::twice;

const DEFAULT_REASON: &str = "Sebep belirtilmedi";

/// Bir kullanıcıyı sunucudan yasaklar (sunucuda olmasa bile).
#[poise::command(
    slash_command,
    rename = "yasakla",
    guild_only,
    default_member_permissions = "BAN_MEMBERS", required_permissions = "BAN_MEMBERS",
    required_bot_permissions = "BAN_MEMBERS",
    category = "Moderasyon"
)]
pub async fn ban(
    ctx: Context<'_>,
    #[rename = "kullanıcı"]
    #[description = "Yasaklanacak kullanıcı (ID de yapıştırabilirsin)"]
    user: User,
    #[rename = "sebep"]
    #[description = "Yasaklama sebebi"]
    reason: Option<String>,
    #[rename = "mesaj_sil"]
    #[description = "Son kaç günün mesajları silinsin (0-7, varsayılan 0)"]
    #[min = 0]
    #[max = 7]
    delete_days: Option<u8>,
    #[rename = "süre"]
    #[description = "Süreli yasak (örn. 1g, 1hf); boşsa kalıcı"]
    length: Option<String>,
) -> Result<(), Error> {
    let length = match length.as_deref().map(duration::parse) {
        None => None,
        Some(Ok(d)) => Some(d),
        Some(Err(e)) => return reply_private(ctx, format!("Geçersiz süre: {e}")).await,
    };
    do_ban(ctx, user, reason, delete_days.unwrap_or(0), length).await
}

/// Yasaklama akışı (`/mod yasakla` ve sağ tık "Hızlı ceza" ortak kullanır).
pub(super) async fn do_ban(ctx: Context<'_>, user: User, reason: Option<String>, delete_days: u8, length: Option<Duration>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let reason = reason_text(ctx, reason).await;

    // Sunucudaysa hiyerarşi kontrol edilir ve yasaklanmadan önce DM atılır
    // (yasaktan sonra ortak sunucu kalmadığı için DM gönderilemez).
    let in_guild = match guild_id.member(ctx.serenity_context(), user.id).await {
        Ok(member) => {
            if let Some(problem) = hierarchy_problem(ctx, guild_id, &member).await {
                return reply_private(ctx, problem).await;
            }
            true
        }
        Err(e) if crate::net::missing(&e) => false,
        // Üyelik bilinmeden yasaklanırsa rol sırası denetlenmemiş olur.
        Err(e) => return reply_private(ctx, discord_error(&e)).await,
    };
    // Buradan sonra birkaç Discord isteği yapılır (DM, işlem, log); 3 sn sınırını aşmamak için erteleriz.
    ctx.defer().await?;
    let notice = async { if in_guild { notify(ctx, &user, ModAction::Ban, reason.as_deref(), length).await } else { None } };

    let until = length.map(|d| i64::try_from(d.as_secs()).map(|secs| serenity::Timestamp::now().unix_timestamp() + secs)).transpose()?;
    let ban = twice(|| guild_id.ban_with_reason(ctx.http(), user.id, delete_days, reason.as_deref().unwrap_or(DEFAULT_REASON)));
    // Haber yasağın içinde: bitişi kaydedilemeyen süreli yasak uygulanmaz, üyeye de haber gitmez.
    if let Err(e) = ctx.data().scheduler.ban_until(guild_id, user.id, until, moderation::notify_then(ctx.http(), notice, ban)).await? {
        return reply_private(ctx, discord_error(&e)).await;
    }

    finish(ctx, guild_id, ModAction::Ban, &user, reason, length).await
}

/// Bir kullanıcının yasağını kaldırır.
#[poise::command(
    slash_command,
    rename = "yasağı-kaldır",
    guild_only,
    default_member_permissions = "BAN_MEMBERS", required_permissions = "BAN_MEMBERS",
    required_bot_permissions = "BAN_MEMBERS",
    category = "Moderasyon"
)]
pub async fn unban(
    ctx: Context<'_>,
    #[rename = "kullanıcı"]
    #[description = "Yasağı kaldırılacak kullanıcı (ID yapıştırabilirsin)"]
    user: User,
    #[rename = "sebep"]
    #[description = "Yasak kaldırma sebebi"]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let reason = reason_text(ctx, reason).await;

    // Buradan sonra birkaç Discord isteği yapılır (DM, işlem, log); 3 sn sınırını aşmamak için erteleriz.
    ctx.defer().await?;
    let result = twice(|| ctx.http().remove_ban(guild_id, user.id, Some(reason.as_deref().unwrap_or(DEFAULT_REASON)))).await;
    if let Err(e) = result {
        return reply_private(ctx, discord_error(&e)).await;
    }

    finish(ctx, guild_id, ModAction::Unban, &user, reason, None).await
}

/// Bir üyeyi sunucudan atar.
#[poise::command(
    slash_command,
    rename = "at",
    guild_only,
    default_member_permissions = "KICK_MEMBERS", required_permissions = "KICK_MEMBERS",
    required_bot_permissions = "KICK_MEMBERS",
    category = "Moderasyon"
)]
pub async fn kick(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Atılacak üye"]
    member: Member,
    #[rename = "sebep"]
    #[description = "Atma sebebi"]
    reason: Option<String>,
) -> Result<(), Error> {
    do_kick(ctx, member, reason).await
}

/// Atma akışı (komut ve sağ tık ortak).
pub(super) async fn do_kick(ctx: Context<'_>, member: Member, reason: Option<String>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let reason = reason_text(ctx, reason).await;

    if let Some(problem) = hierarchy_problem(ctx, guild_id, &member).await {
        return reply_private(ctx, problem).await;
    }
    // Buradan sonra birkaç Discord isteği yapılır (DM, işlem, log); 3 sn sınırını aşmamak için erteleriz.
    ctx.defer().await?;
    let notice = notify(ctx, &member.user, ModAction::Kick, reason.as_deref(), None);
    let kick = twice(|| guild_id.kick_with_reason(ctx.http(), member.user.id, reason.as_deref().unwrap_or(DEFAULT_REASON)));
    if let Err(e) = moderation::notify_then(ctx.http(), notice, kick).await {
        return reply_private(ctx, discord_error(&e)).await;
    }

    finish(ctx, guild_id, ModAction::Kick, &member.user, reason, None).await
}

/// Bir üyeyi belirli bir süre susturur (Discord timeout, en fazla 28 gün).
#[poise::command(
    slash_command,
    rename = "sustur",
    guild_only,
    default_member_permissions = "MODERATE_MEMBERS", required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MODERATE_MEMBERS",
    category = "Moderasyon"
)]
pub async fn timeout(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Susturulacak üye"]
    member: Member,
    #[rename = "süre"]
    #[description = "Örn. 10dk, 1sa30dk, 2g, 1hf (en fazla 28g)"]
    length: String,
    #[rename = "sebep"]
    #[description = "Susturma sebebi"]
    reason: Option<String>,
) -> Result<(), Error> {
    let length = match duration::parse(&length) {
        Ok(d) if d > duration::MAX_TIMEOUT => {
            return reply_private(ctx, "Discord en fazla 28 günlük susturmaya izin veriyor.").await;
        }
        Ok(d) => d,
        Err(e) => return reply_private(ctx, format!("Geçersiz süre: {e}")).await,
    };
    do_timeout(ctx, member, length, reason).await
}

/// Susturma akışı (komut ve sağ tık ortak). `length` en fazla 28 gün olmalı.
pub(super) async fn do_timeout(ctx: Context<'_>, member: Member, length: Duration, reason: Option<String>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let reason = reason_text(ctx, reason).await;

    if let Some(problem) = hierarchy_problem(ctx, guild_id, &member).await {
        return reply_private(ctx, problem).await;
    }
    // Buradan sonra birkaç Discord isteği yapılır (DM, işlem, log); 3 sn sınırını aşmamak için erteleriz.
    ctx.defer().await?;

    let until_unix = serenity::Timestamp::now().unix_timestamp()
        + i64::try_from(length.as_secs()).map_err(|_| anyhow!("süre çok uzun"))?;
    let until = serenity::Timestamp::from_unix_timestamp(until_unix)
        .map_err(|e| anyhow!("geçersiz zaman damgası: {e}"))?;

    let edit = EditMember::new()
        .disable_communication_until_datetime(until)
        .audit_log_reason(reason.as_deref().unwrap_or(DEFAULT_REASON));
    if let Err(e) = twice(|| guild_id.edit_member(ctx.serenity_context(), member.user.id, edit.clone())).await {
        return reply_private(ctx, discord_error(&e)).await;
    }

    notify(ctx, &member.user, ModAction::Timeout, reason.as_deref(), Some(length)).await;
    finish(ctx, guild_id, ModAction::Timeout, &member.user, reason, Some(length)).await
}

/// Bir üyenin susturmasını kaldırır.
#[poise::command(
    slash_command,
    rename = "susturmayı-kaldır",
    guild_only,
    default_member_permissions = "MODERATE_MEMBERS", required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MODERATE_MEMBERS",
    category = "Moderasyon"
)]
pub async fn untimeout(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Susturması kaldırılacak üye"]
    member: Member,
    #[rename = "sebep"]
    #[description = "Kaldırma sebebi"]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let reason = reason_text(ctx, reason).await;

    let muted = member
        .communication_disabled_until
        .is_some_and(|until| until.unix_timestamp() > serenity::Timestamp::now().unix_timestamp());
    if !muted {
        return reply_private(ctx, "Bu üye şu anda susturulmuş değil.").await;
    }
    // Buradan sonra birkaç Discord isteği yapılır (DM, işlem, log); 3 sn sınırını aşmamak için erteleriz.
    ctx.defer().await?;

    let edit = EditMember::new()
        .enable_communication()
        .audit_log_reason(reason.as_deref().unwrap_or(DEFAULT_REASON));
    if let Err(e) = twice(|| guild_id.edit_member(ctx.serenity_context(), member.user.id, edit.clone())).await {
        return reply_private(ctx, discord_error(&e)).await;
    }

    finish(ctx, guild_id, ModAction::Untimeout, &member.user, reason, None).await
}

/// Bir üyeyi karantinaya alır: rolleri saklanıp alınır, yalnızca karantina rolü kalır.
#[poise::command(
    slash_command,
    rename = "karantina",
    guild_only,
    default_member_permissions = "MODERATE_MEMBERS", required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MANAGE_ROLES",
    category = "Moderasyon"
)]
pub async fn karantina(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Karantinaya alınacak üye"]
    member: Member,
    #[rename = "sebep"]
    #[description = "Karantina sebebi"]
    reason: Option<String>,
) -> Result<(), Error> {
    do_quarantine(ctx, member, reason).await
}

/// Karantina akışı (komut ve sağ tık ortak).
pub(super) async fn do_quarantine(ctx: Context<'_>, member: Member, reason: Option<String>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let reason = reason_text(ctx, reason).await;
    let Some(role) = quarantine_role(ctx, guild_id).await? else {
        return reply_private(ctx, "Önce panelin Moderasyon sayfasından bir karantina rolü seç.").await;
    };
    if let Some(problem) = hierarchy_problem(ctx, guild_id, &member).await {
        return reply_private(ctx, problem).await;
    }
    ctx.defer().await?;
    let data = ctx.data();
    let text = reason.as_deref().unwrap_or(DEFAULT_REASON);
    match crate::quarantine::apply(&ctx.serenity_context().cache, ctx.http(), &data.db, guild_id, &member, role, text).await {
        Ok(true) => {}
        Ok(false) => return reply_private(ctx, "Bu üye zaten karantinada.").await,
        Err(e) => return reply_private(ctx, quarantine_error(&e)).await,
    }
    notify(ctx, &member.user, ModAction::Quarantine, reason.as_deref(), None).await;
    finish(ctx, guild_id, ModAction::Quarantine, &member.user, reason, None).await
}

/// Karantinayı kaldırır ve üyenin eski rollerini geri verir.
#[poise::command(
    slash_command,
    rename = "karantina-kaldır",
    guild_only,
    default_member_permissions = "MODERATE_MEMBERS", required_permissions = "MODERATE_MEMBERS",
    required_bot_permissions = "MANAGE_ROLES",
    category = "Moderasyon"
)]
pub async fn karantina_kaldir(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Karantinadan çıkarılacak üye"]
    member: Member,
    #[rename = "sebep"]
    #[description = "Kaldırma sebebi"]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let reason = reason_text(ctx, reason).await;
    let role = quarantine_role(ctx, guild_id).await?;
    let data = ctx.data();
    let Some(saved) = crate::quarantine::saved_roles(&data.db, guild_id, member.user.id).await? else {
        return reply_private(ctx, "Bu üye karantinada değil.").await;
    };
    // Geri verilecek rollerle birlikte denetlenir: moderatör, kendinden üstteki bir rolü bu yolla veremez.
    let mut restored = member.clone();
    restored.roles.extend(saved);
    if let Some(problem) = hierarchy_problem(ctx, guild_id, &restored).await {
        return reply_private(ctx, problem).await;
    }
    ctx.defer().await?;
    let text = reason.as_deref().unwrap_or(DEFAULT_REASON);
    match crate::quarantine::release(&ctx.serenity_context().cache, ctx.http(), &data.db, guild_id, &member, role, text).await {
        Ok(true) => {}
        Ok(false) => return reply_private(ctx, "Bu üye karantinada değil.").await,
        Err(e) => return reply_private(ctx, quarantine_error(&e)).await,
    }
    finish(ctx, guild_id, ModAction::Unquarantine, &member.user, reason, None).await
}

async fn quarantine_role(ctx: Context<'_>, guild_id: GuildId) -> Result<Option<serenity::RoleId>, Error> {
    let data = ctx.data();
    let settings = data.settings.get::<crate::automod::rules::ModSettings>(&data.db, guild_id).await?;
    Ok(settings.quarantine_role.filter(|r| *r != 0).map(serenity::RoleId::new))
}

/// Sebebi temizler; sunucunun sebep kısayollarından biriyse tam metne çevirir.
async fn reason_text(ctx: Context<'_>, reason: Option<String>) -> Option<String> {
    let data = ctx.data();
    let shortcuts = match ctx.guild_id() {
        Some(guild_id) => data.settings.get::<crate::automod::rules::ModSettings>(&data.db, guild_id).await.map(|s| s.reason_shortcuts.clone()).unwrap_or_default(),
        None => Vec::new(),
    };
    moderation::expand_reason(reason, &shortcuts)
}

fn quarantine_error(e: &anyhow::Error) -> String {
    match e.downcast_ref::<serenity::Error>() {
        Some(e) => discord_error(e),
        None => format!("Karantina uygulanamadı: {e}"),
    }
}

/// Bir üyeyi uyarır; uyarı kaydedilir ve üyeye DM ile bildirilir.
#[poise::command(
    slash_command,
    rename = "uyar",
    guild_only,
    default_member_permissions = "MODERATE_MEMBERS", required_permissions = "MODERATE_MEMBERS",
    category = "Moderasyon"
)]
pub async fn warn(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Uyarılacak üye"]
    member: Member,
    #[rename = "sebep"]
    #[description = "Uyarı sebebi"]
    reason: String,
    #[rename = "puan"]
    #[description = "Uyarının ağırlığı (varsayılan 1); otomatik cezalar puan toplamına bakar"]
    #[min = 1]
    #[max = 10]
    points: Option<i32>,
) -> Result<(), Error> {
    let points = points.unwrap_or(1).clamp(1, 10);
    let guild_id = guild_id(ctx)?;
    let Some(reason) = reason_text(ctx, Some(reason)).await else {
        return reply_private(ctx, "Uyarı için bir sebep yazmalısın.").await;
    };
    do_warn(ctx, guild_id, member, reason, points).await
}

pub(super) async fn do_warn(ctx: Context<'_>, guild_id: GuildId, member: Member, reason: String, points: i32) -> Result<(), Error> {
    if member.user.bot {
        return reply_private(ctx, "Botlar uyarılamaz.").await;
    }
    if let Some(problem) = hierarchy_problem(ctx, guild_id, &member).await {
        return reply_private(ctx, problem).await;
    }
    // Buradan sonra birkaç Discord isteği yapılır (DM, işlem, log); 3 sn sınırını aşmamak için erteleriz.
    ctx.defer().await?;

    // Önce kayıt: kaydedilemeyen uyarı üyeye haber verilmez.
    let new = NewCase { action: ModAction::Warn, target: member.user.id, moderator: ctx.author().id, reason: Some(&reason), duration: None, points };
    let case = match moderation::record_case(&ctx.data().db, guild_id, new).await {
        Ok(case) => case,
        Err(e) => {
            tracing::warn!(guild = %guild_id, user = %member.user.id, error = ?e, "Uyarı kaydedilemedi");
            return reply_private(ctx, "❌ Uyarı kaydedilemedi, üyeye de haber verilmedi; biraz sonra tekrar dene.").await;
        }
    };
    notify(ctx, &member.user, ModAction::Warn, Some(&reason), None).await;
    announce(ctx, guild_id, ModAction::Warn, &member.user, Some(reason), None, Some(case)).await?;
    auto_punish(ctx, guild_id, &member, case).await
}

/// Uyarı sayısı tanımlı bir eşiğe ulaştıysa cezayı bot adına uygular.
async fn auto_punish(ctx: Context<'_>, guild_id: GuildId, member: &Member, case: i32) -> Result<(), Error> {
    let data = ctx.data();
    let Some((rule, count)) = moderation::auto::due_punishment(&data.db, guild_id, member.user.id, case).await? else {
        return Ok(());
    };
    let reason = moderation::auto::punishment_reason(count);
    let notice = notify(ctx, &member.user, rule.punishment.action(), Some(&reason), rule.duration);
    let outcome = moderation::auto::apply_punishment(ctx.serenity_context(), data, guild_id, &member.user, &rule, count, notice).await?;
    ctx.say(match outcome {
        Ok(text) | Err(text) => text,
    })
    .await?;
    Ok(())
}

/// Bir kullanıcının aktif uyarılarını listeler.
#[poise::command(
    slash_command,
    guild_only,
    rename = "uyarılar",
    default_member_permissions = "MODERATE_MEMBERS", required_permissions = "MODERATE_MEMBERS",
    category = "Moderasyon"
)]
pub async fn uyarilar(
    ctx: Context<'_>,
    #[rename = "kullanıcı"]
    #[description = "Uyarıları gösterilecek kullanıcı"]
    user: User,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let warnings = moderation::active_warnings(&ctx.data().db, guild_id, user.id).await?;

    let description = if warnings.is_empty() {
        "Aktif uyarı yok. ✨".to_owned()
    } else {
        let mut lines: Vec<String> = warnings
            .iter()
            .take(15)
            .map(|w| {
                format!(
                    "**#{}** • {} puan • <t:{}:R> • <@{}>\n{}",
                    w.case_number,
                    w.points,
                    w.created_unix,
                    w.moderator_id,
                    w.reason.as_deref().unwrap_or(DEFAULT_REASON)
                )
            })
            .collect();
        if warnings.len() > 15 {
            lines.push(format!("_…ve {} uyarı daha._", warnings.len() - 15));
        }
        lines.join("\n\n")
    };

    let embed = CreateEmbed::new()
        .title(format!("⚠️ {} — {} aktif uyarı", user.tag(), warnings.len()))
        .colour(ModAction::Warn.colour())
        .description(description)
        .footer(CreateEmbedFooter::new(format!("Kullanıcı ID: {}", user.id)));

    ctx.send(CreateReply::default().embed(embed).ephemeral(true))
        .await?;
    Ok(())
}

/// Bir uyarıyı vaka numarasıyla kaldırır (kayıt geçmişte kalır).
#[poise::command(
    slash_command,
    guild_only,
    rename = "uyarı-sil",
    default_member_permissions = "MODERATE_MEMBERS", required_permissions = "MODERATE_MEMBERS",
    category = "Moderasyon"
)]
pub async fn uyari_sil(
    ctx: Context<'_>,
    #[description = "Kaldırılacak uyarının vaka numarası (/mod uyarılar ile görebilirsin)"]
    #[min = 1]
    vaka: i32,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;

    match moderation::deactivate_warning(&ctx.data().db, guild_id, vaka).await? {
        Some(target) => {
            ctx.say(format!("✅ {} kullanıcısının **#{vaka}** numaralı uyarısı kaldırıldı.", target.mention()))
                .await?;
            Ok(())
        }
        None => reply_private(ctx, format!("#{vaka} numaralı aktif bir uyarı bulunamadı.")).await,
    }
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum LogKind {
    #[name = "Moderasyon (ceza, auto-mod, bilet)"]
    Moderation,
    #[name = "Sunucu olayları (mesaj, üye, ses)"]
    Events,
}

/// Log kanalını ayarlar: moderasyon kayıtları veya sunucu olayları (boş bırakırsan kapatır).
#[poise::command(
    slash_command,
    guild_only,
    rename = "log-kanalı",
    default_member_permissions = "MANAGE_GUILD", required_permissions = "MANAGE_GUILD",
    category = "Moderasyon"
)]
pub async fn log_kanali(
    ctx: Context<'_>,
    #[description = "Log kanalı (boş bırakırsan bu log türü kapanır)"]
    #[channel_types("Text")]
    kanal: Option<serenity::GuildChannel>,
    #[rename = "tür"]
    #[description = "Hangi loglar (varsayılan: Moderasyon)"]
    kind: Option<LogKind>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let kind = kind.unwrap_or(LogKind::Moderation);

    let Some(channel) = kanal else {
        match kind {
            LogKind::Moderation => data.modlog.set_channel(&data.db, guild_id, None).await?,
            LogKind::Events => data.guild_configs.set(&data.db, guild_id, Setting::EventLog(None)).await?,
        }
        return reply_private(ctx, "Bu log türü kapatıldı.").await;
    };

    // Ayarı kaydetmeden önce kanala yazabildiğimizi doğrula.
    let description = match kind {
        LogKind::Moderation => "Moderasyon işlemleri, auto-mod ve bilet kayıtları bu kanala gönderilecek.",
        LogKind::Events => {
            "Silinen/düzenlenen mesajlar, üye giriş/çıkışları, rol ve ses kanalı değişiklikleri bu kanala gönderilecek."
        }
    };
    let test = CreateMessage::new().embed(
        CreateEmbed::new()
            .title("📋 Log kanalı ayarlandı")
            .description(description)
            .colour(serenity::Colour::BLURPLE),
    );
    if let Err(e) = channel.id.send_message(ctx.http(), test).await {
        return reply_private(
            ctx,
            format!(
                "{} kanalına yazamıyorum ({}). Kanalda 'Kanalı Görüntüle', 'Mesaj Gönder' ve \
                 'Bağlantı Yerleştir' iznim olduğundan emin ol.",
                channel.id.mention(),
                discord_error(&e)
            ),
        )
        .await;
    }

    match kind {
        LogKind::Moderation => data.modlog.set_channel(&data.db, guild_id, Some(channel.id)).await?,
        LogKind::Events => {
            data.guild_configs
                .set(&data.db, guild_id, Setting::EventLog(Some(channel.id)))
                .await?;
        }
    }
    let mut text = format!("✅ Log kanalı {} olarak ayarlandı.", channel.id.mention());
    if matches!(kind, LogKind::Events) && !data.members_intent {
        text.push_str(
            "\n⚠️ Üye giriş/çıkış ve rol logları için Developer Portal → Bot → **Server Members Intent** açılmalı.",
        );
    }
    reply_private(ctx, text).await
}

/// İşlem başarılıysa: vaka kaydı, log kanalı ve herkese açık onay mesajı.
async fn finish(ctx: Context<'_>, guild_id: GuildId, action: ModAction, target: &User, reason: Option<String>, length: Option<Duration>) -> Result<(), Error> {
    let new = NewCase { action, target: target.id, moderator: ctx.author().id, reason: reason.as_deref(), duration: length, points: 1 };
    let case = moderation::record_applied(&ctx.data().db, guild_id, new).await;
    announce(ctx, guild_id, action, target, reason, length, case).await
}

/// Kaydedilmiş işlemi log kanalına ve komutun kullanıldığı kanala yazar.
async fn announce(
    ctx: Context<'_>,
    guild_id: GuildId,
    action: ModAction,
    target: &User,
    reason: Option<String>,
    length: Option<Duration>,
    case_number: Option<i32>,
) -> Result<(), Error> {
    let data = ctx.data();
    let log = CaseLog { action, case_number, target, moderator: ctx.author().id, reason: reason.as_deref(), duration: length };
    data.modlog.case(ctx.http(), &data.db, guild_id, log).await;

    let mut text = format!("✅ **{}** {} | {}", target.tag(), action.past_tense(), moderation::case_label(case_number));
    if let Some(d) = length {
        text.push_str(&format!(" | {}", duration::format(d)));
    }
    if action == ModAction::Warn {
        let warnings = moderation::active_warnings(&data.db, guild_id, target.id).await?;
        let total: i32 = warnings.iter().map(|w| w.points).sum();
        text.push_str(&format!(" | Toplam aktif uyarı: **{}** ({total} puan)", warnings.len()));
    }
    if let Some(r) = &reason {
        text.push_str(&format!("\n> {r}"));
    }

    ctx.say(text).await?;
    Ok(())
}

/// Hiyerarşi uygunsa `None`, değilse kullanıcıya gösterilecek sebep.
async fn hierarchy_problem(ctx: Context<'_>, guild_id: GuildId, target: &Member) -> Option<String> {
    let Some(moderator) = ctx.author_member().await else {
        return Some("Yetkili üyelik bilgisi alınamadı.".to_owned());
    };
    hierarchy::check(ctx.serenity_context(), guild_id, &moderator, target)
        .await
        .err()
}

/// Hedefe DM ile bilgi verir ve gönderilen mesajı döner. DM'leri kapalıysa sessizce geçilir.
async fn notify(
    ctx: Context<'_>,
    user: &User,
    action: ModAction,
    reason: Option<&str>,
    length: Option<Duration>,
) -> Option<serenity::Message> {
    if user.bot {
        return None;
    }
    let guild_name = ctx
        .guild()
        .map(|g| g.name.clone())
        .unwrap_or_else(|| "sunucu".to_owned());

    let mut embed = CreateEmbed::new()
        .title(format!("{} — {guild_name}", action.title()))
        .colour(action.colour())
        .field("Sebep", reason.unwrap_or(DEFAULT_REASON), false);
    if let Some(d) = length {
        embed = embed.field("Süre", duration::format(d), true);
    }

    let mut message = CreateMessage::new().embed(embed);
    // Yasakta, itiraz kanalı ayarlıysa DM'e "İtiraz et" butonu eklenir.
    if action == ModAction::Ban {
        if let Some(guild_id) = ctx.guild_id() {
            let data = ctx.data();
            if let Ok(cfg) = data.guild_configs.get(&data.db, guild_id).await {
                if cfg.appeal_channel.is_some() {
                    // Web formu açıksa kişiye özel bağlantı (itiraz sunucusuna gerek kalmaz).
                    let web_link = match &data.public_url.public() {
                        Some(base) => match crate::appeals::create_token(&data.db, guild_id, user.id).await {
                            Ok(token) => Some(format!("{base}/itiraz/{token}")),
                            Err(e) => {
                                debug!(error = ?e, "İtiraz anahtarı oluşturulamadı");
                                None
                            }
                        },
                        None => None,
                    };
                    message = match web_link {
                        Some(link) => message
                            .content(crate::appeals::DM_WEB_TEXT)
                            .components(vec![crate::appeals::dm_web_button(&link)]),
                        None => {
                            let invite = cfg.appeal_invite.as_deref();
                            message
                                .content(crate::appeals::dm_text(invite))
                                .components(vec![crate::appeals::dm_buttons(guild_id, invite)])
                        }
                    };
                }
            }
        }
    }
    user.direct_message(ctx.serenity_context(), message)
        .await
        .inspect_err(|e| debug!(user = %user.id, error = %e, "Moderasyon DM'i gönderilemedi"))
        .ok()
}

pub(super) fn guild_id(ctx: Context<'_>) -> Result<GuildId, Error> {
    ctx.guild_id()
        .ok_or_else(|| anyhow!("guild_only komut sunucu dışında çalıştı"))
}

/// Sadece komutu kullanan kişinin göreceği yanıt.
pub(super) async fn reply_private(ctx: Context<'_>, message: impl Into<String>) -> Result<(), Error> {
    ctx.send(CreateReply::default().content(message).ephemeral(true))
        .await?;
    Ok(())
}

pub(super) fn discord_error(e: &serenity::Error) -> String {
    let text = e.to_string();
    if text.contains("Missing Permissions") {
        "Discord izin vermedi: yetkim ya da rol sıralamam yetersiz".to_owned()
    } else if text.contains("Unknown Ban") {
        "bu kullanıcı yasaklı değil".to_owned()
    } else if matches!(e, serenity::Error::Http(_)) && !crate::net::refused(e) {
        crate::net::OFFLINE.to_owned()
    } else {
        format!("Discord hatası: {text}")
    }
}

/// Moderasyon: yasaklama, atma, susturma, uyarılar. Her alt komut kendi iznini ayrıca denetler.
#[poise::command(
    slash_command,
    guild_only,
    rename = "mod",
    default_member_permissions = "MODERATE_MEMBERS",
    subcommands(
        "ban",
        "unban",
        "kick",
        "timeout",
        "untimeout",
        "warn",
        "uyarilar",
        "uyari_sil",
        "karantina",
        "karantina_kaldir",
        "super::mod_tools::uyarilari_sifirla",
        "super::mod_tools::uyari_cezasi",
        "super::mod_tools::mesaj_ara",
        "log_kanali",
        "super::voice_tools::ses_cek",
        "super::voice_tools::baglanti_kes",
        "super::voice_tools::ses_yetkilileri"
    ),
    subcommand_required,
    category = "Moderasyon"
)]
pub async fn moderasyon(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}
