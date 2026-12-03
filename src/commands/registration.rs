//! `/üye kaydet · kayıt-bilgi · kayıt-sayısı · kayıtsız`: üye kayıt sistemi (`crate::registration`).

use poise::serenity_prelude::{self as serenity, CreateEmbed, Mentionable, RoleId, UserId};
use poise::CreateReply;

use super::moderation::reply_private;
use crate::data::Context;
use crate::error::Error;
use crate::registration::{self, may_register};

/// Kayıt yetkilisi mi? Değilse kullanıcıya söyler ve `false` döner.
async fn staff_only(ctx: Context<'_>) -> Result<bool, Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(false);
    };
    let settings = registration::settings(ctx.data(), guild_id).await;
    let member = ctx.author_member().await;
    let allowed = member.as_ref().is_some_and(|m| may_register(&settings, &m.roles, m.permissions));
    if !allowed {
        reply_private(ctx, "Bunun için kayıt yetkilisi rolü ya da 'Rolleri Yönet' + 'Kullanıcı Adlarını Yönet' izni gerekir.").await?;
    }
    Ok(allowed)
}

/// Üyeyi kaydeder: takma ad biçime göre ayarlanır, kayıtsız rolü alınır, kayıt rolü verilir.
#[poise::command(slash_command, guild_only, rename = "kaydet")]
pub async fn kaydet(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kaydedilecek üye"]
    user: serenity::User,
    #[rename = "isim"]
    #[description = "Üyenin ismi"]
    #[max_length = 24]
    name: String,
    #[rename = "rol"]
    #[description = "Verilecek kayıt rolü (panelde tanımlı olmalı; tek rol varsa boş bırakılabilir)"]
    role: Option<serenity::Role>,
    #[rename = "yaş"]
    #[description = "Üyenin yaşı (isim biçiminde ya da yaş sınırı varsa gerekli)"]
    #[min = 1]
    #[max = 120]
    age: Option<u32>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    if !staff_only(ctx).await? {
        return Ok(());
    }
    let settings = registration::settings(ctx.data(), guild_id).await;
    let role = match (role, settings.roles.as_slice()) {
        (Some(role), _) => role.id,
        (None, [only]) => RoleId::new(only.role),
        (None, _) => return reply_private(ctx, "Hangi kayıt rolünün verileceğini `rol` ile seç.").await,
    };
    ctx.defer().await?;
    let request = registration::Request { target: user.id, staff: Some(ctx.author().id), name: &name, age, role };
    let text = match registration::register(ctx.serenity_context(), ctx.data(), guild_id, request).await {
        Ok(text) => text,
        Err(e) => format!("⚠️ {e}"),
    };
    ctx.say(text).await?;
    Ok(())
}

/// Kaydı geri alır: kayıt rolleri alınır, kayıtsız rolü geri verilir, takma ad silinir.
#[poise::command(slash_command, guild_only, rename = "kayıtsız")]
pub async fn kayitsiz(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kaydı geri alınacak üye"]
    user: serenity::User,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    if !staff_only(ctx).await? {
        return Ok(());
    }
    ctx.defer().await?;
    let text = match registration::unregister(ctx.serenity_context(), ctx.data(), guild_id, user.id, ctx.author().id).await {
        Ok(text) => text,
        Err(e) => format!("⚠️ {e}"),
    };
    ctx.say(text).await?;
    Ok(())
}

/// Bir üyenin kayıt geçmişi: kim, ne zaman kaydetti, eski isimler.
#[poise::command(slash_command, guild_only, rename = "kayıt-bilgi")]
pub async fn kayit_bilgi(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kayıt geçmişi gösterilecek üye"]
    user: serenity::User,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    if !staff_only(ctx).await? {
        return Ok(());
    }
    let rows = registration::history(&ctx.data().db, guild_id, user.id).await?;
    if rows.is_empty() {
        return reply_private(ctx, format!("{} hiç kaydedilmemiş.", user.tag())).await;
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|(staff, name, age, at, undone)| {
            let by = staff.map_or_else(|| "kendisi".to_owned(), |s| format!("<@{s}>"));
            let age = age.map(|a| format!(" · {a}")).unwrap_or_default();
            let undone = if *undone { " · ~~geri alındı~~" } else { "" };
            format!("**{name}**{age} · {by} · <t:{at}:d>{undone}")
        })
        .collect();
    let embed = CreateEmbed::new()
        .title(format!("📝 {} — kayıt geçmişi", user.tag()))
        .description(lines.join("\n"))
        .colour(serenity::Colour::DARK_GREEN);
    ctx.send(CreateReply::default().embed(embed).ephemeral(true)).await?;
    Ok(())
}

/// Yetkililerin kayıt sayıları (toplam ve son 7 gün).
#[poise::command(slash_command, guild_only, rename = "kayıt-sayısı")]
pub async fn kayit_sayisi(
    ctx: Context<'_>,
    #[rename = "yetkili"]
    #[description = "Yalnızca bu yetkilinin sayısı (boşsa sıralama)"]
    staff: Option<serenity::User>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let rows = registration::counts(&ctx.data().db, guild_id, staff.as_ref().map(|u| u.id), 15).await?;
    if rows.is_empty() {
        return reply_private(ctx, "Henüz yetkili kaydı yok.").await;
    }
    let lines: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, (staff, total, week))| {
            let who = u64::try_from(*staff).ok().filter(|s| *s != 0).map_or_else(|| "?".to_owned(), |s| UserId::new(s).mention().to_string());
            format!("**{}.** {who} · toplam **{total}** · bu hafta **{week}**", i + 1)
        })
        .collect();
    let embed = CreateEmbed::new().title("📝 Kayıt sayıları").description(lines.join("\n")).colour(serenity::Colour::DARK_GREEN);
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}
