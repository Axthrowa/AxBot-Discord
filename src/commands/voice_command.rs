//! `/sesli-komut`: konuşarak müzik ve birkaç küçük komut (bkz. `crate::voice_command`).

use std::sync::Arc;

use poise::serenity_prelude::Mentionable;
use poise::CreateReply;

use crate::data::Context;
use crate::error::Error;
use crate::voice_command;

/// Konuşarak komut ver: "Ax geç", "Ax durdur", "Ax tarkan çal". Yalnızca katılanların sesi işlenir.
#[poise::command(slash_command, guild_only, rename = "sesli-komut", subcommands("ac", "kapat"), subcommand_required, category = "Müzik")]
pub async fn sesli_komut(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

async fn private(ctx: Context<'_>, text: impl Into<String>) -> Result<(), Error> {
    ctx.send(CreateReply::default().ephemeral(true).content(text)).await?;
    Ok(())
}

/// Bulunduğun ses kanalında sesli komutu açar (en fazla 3 saat).
#[poise::command(slash_command, guild_only, rename = "aç")]
async fn ac(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else { return Ok(()) };
    if !voice_command::available() {
        return private(ctx, "🎙️ Sesli komut bu botta kapalı: bot sahibi `.env` içinde `STT_URL` ayarlamalı (README → Sesli komut).").await;
    }
    let Some(channel) = ctx.guild().and_then(|g| g.voice_states.get(&ctx.author().id).and_then(|v| v.channel_id)) else {
        return private(ctx, "🔇 Önce bir ses kanalına katıl.").await;
    };
    if voice_command::is_active(guild_id) {
        return private(ctx, "🎙️ Bu sunucuda sesli komut zaten açık; **Sesli komuta katıl** butonunu kullan.").await;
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
            tracing::warn!(guild = %guild_id, error = ?e, "Sesli komut için ses kanalına katılınamadı");
            ctx.say("❌ Ses kanalına katılamadım (Bağlan izni?).").await?;
            return Ok(());
        }
    };
    let started =
        voice_command::start(ctx.serenity_context(), guild_id, channel, ctx.channel_id(), call, player.clone(), ctx.author().id).await;
    if let Err(e) = started {
        ctx.say(format!("❌ Sesli komut açılamadı: {e}")).await?;
        return Ok(());
    }
    let text = format!(
        "🎙️ **Sesli komut açık:** {}\nCümleye **Ax** diye başla: *Ax geç*, *Ax durdur*, *Ax devam*, *Ax sesi kıs*, *Ax tarkan çal*, \
         *Ax zar at*, *Ax sor …*. Yalnızca **Sesli komuta katıl**'a basanların sesi işlenir ({} katıldı); ses kaydedilmez. \
         3 saat sonra kendiliğinden kapanır.",
        channel.mention(),
        ctx.author().mention()
    );
    let reply = ctx.send(CreateReply::default().content(text).components(voice_command::buttons())).await?;
    voice_command::set_message(guild_id, reply.message().await?.id);
    Ok(())
}

/// Sesli komutu kapatır.
#[poise::command(slash_command, guild_only)]
async fn kapat(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else { return Ok(()) };
    let reason = format!("{} kapattı", ctx.author().name);
    let text = if voice_command::stop(guild_id, None, &reason).await { "🎙️ Sesli komut kapatıldı." } else { "Şu an sesli komut açık değil." };
    private(ctx, text).await
}
