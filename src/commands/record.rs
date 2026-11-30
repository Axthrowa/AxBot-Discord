//! `/kayıt`: ses kanalı kaydı (bkz. `crate::recording`).

use std::sync::Arc;

use poise::serenity_prelude::Mentionable;
use poise::CreateReply;

use crate::data::Context;
use crate::error::Error;
use crate::recording;

/// Ses kanalını kaydeder; yalnızca "Kayda katıl"a basanların sesi kaydedilir.
#[poise::command(
    slash_command,
    guild_only,
    rename = "kayıt",
    subcommands("baslat", "durdur"),
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD",
    required_permissions = "MANAGE_GUILD",
    category = "Müzik"
)]
pub async fn kayit(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

async fn private(ctx: Context<'_>, text: impl Into<String>) -> Result<(), Error> {
    ctx.send(CreateReply::default().ephemeral(true).content(text)).await?;
    Ok(())
}

/// Bulunduğun ses kanalında kaydı başlatır (en fazla 6 saat).
#[poise::command(slash_command, guild_only, rename = "başlat")]
async fn baslat(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else { return Ok(()) };
    let Some(channel) = ctx.guild().and_then(|g| g.voice_states.get(&ctx.author().id).and_then(|v| v.channel_id)) else {
        return private(ctx, "🔇 Önce kaydedilecek ses kanalına katıl.").await;
    };
    if recording::is_active(guild_id) {
        return private(ctx, "🔴 Bu sunucuda zaten bir kayıt sürüyor; `/kayıt durdur` ile bitir.").await;
    }
    let player = ctx.data().player(guild_id, Some(channel)).await;
    // Bot başka kanalda müzik çalıyorsa oradan koparılmaz.
    if player.channel_in(guild_id).await.is_some_and(|c| c != channel) {
        return private(ctx, "🎧 Bot şu an başka bir ses kanalında; orası bitince tekrar dene.").await;
    }
    ctx.defer().await?;
    let http = Arc::clone(&ctx.serenity_context().http);
    let call = match player.ensure_connected(&http, guild_id, channel).await {
        Ok(call) => call,
        Err(e) => {
            tracing::warn!(guild = %guild_id, error = ?e, "Kayıt için ses kanalına katılınamadı");
            ctx.say("❌ Ses kanalına katılamadım (Bağlan izni?).").await?;
            return Ok(());
        }
    };
    if let Err(e) = recording::start(Arc::clone(&http), guild_id, channel, ctx.channel_id(), call).await {
        ctx.say(format!("❌ Kayıt başlatılamadı: {e}")).await?;
        return Ok(());
    }
    let text = format!(
        "🔴 **Kayıt başladı:** {}\nSesin yalnızca **Kayda katıl**'a basarsan kaydedilir; istediğin an **Kayıttan çık**. \
         Her konuşmacı ayrı dosyaya yazılır. En fazla 6 saat sürer; dosyalar panelde 7 gün saklanıp silinir. \
         Yetkililer **Kaydı durdur** ile bitirebilir.",
        channel.mention()
    );
    let reply = ctx.send(CreateReply::default().content(text).components(recording::buttons())).await?;
    recording::set_message(guild_id, reply.message().await?.id);
    Ok(())
}

/// Süren kaydı bitirir.
#[poise::command(slash_command, guild_only)]
async fn durdur(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else { return Ok(()) };
    ctx.defer_ephemeral().await?;
    let stopped_by = format!("{} durdurdu", ctx.author().name);
    match recording::stop(guild_id, None, &stopped_by).await {
        Some(summary) => {
            let text = format!(
                "⏹️ Kayıt bitti: {}, {} konuşmacı. Dosyalar: Panel → Ses kayıtları.",
                crate::music::format_duration(summary.duration),
                summary.speakers
            );
            private(ctx, text).await
        }
        None => private(ctx, "Şu an kayıt yok.").await,
    }
}

