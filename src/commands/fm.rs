//! `/fm`: AxBot müziğinin dinleme istatistiği ve ListenBrainz bağlantısı (bkz. `crate::listens`).

use poise::serenity_prelude::{self as serenity, CreateEmbed};
use poise::CreateReply;

use crate::data::Context;
use crate::error::Error;
use crate::listens;

const ACCENT: [u8; 3] = [213, 16, 7];

/// Müzik istatistiği ve ListenBrainz.
#[poise::command(
    slash_command,
    rename = "fm",
    install_context = "Guild|User", interaction_context = "Guild|BotDm|PrivateChannel",
    subcommands("bagla", "kopar", "kim_dinliyor", "taclar", "haftalik"),
    subcommand_required,
    category = "Müzik"
)]
pub async fn fm(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// ListenBrainz hesabını bağlar; AxBot'ta dinlediğin şarkılar oraya da yazılır.
#[poise::command(slash_command, rename = "bağla", user_cooldown = 5)]
async fn bagla(
    ctx: Context<'_>,
    #[description = "ListenBrainz kullanıcı token'ın (listenbrainz.org/settings)"]
    #[min_length = 10]
    #[max_length = 100]
    token: String,
) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;
    let text = match listens::link(&ctx.data().db, ctx.author().id, &token).await {
        Ok(Some(name)) => format!("✅ ListenBrainz hesabın bağlandı: **{name}**. AxBot'ta dinlediğin şarkılar artık oraya da yazılacak."),
        Ok(None) => "❌ Bu token geçersiz. listenbrainz.org/settings sayfasındaki **User token**'ı kopyala.".to_owned(),
        Err(e) => {
            tracing::warn!(error = ?e, "ListenBrainz bağlanamadı");
            "❌ ListenBrainz'e şu an ulaşılamıyor. Biraz sonra tekrar dene.".to_owned()
        }
    };
    ctx.send(CreateReply::default().ephemeral(true).content(text)).await?;
    Ok(())
}

/// ListenBrainz bağlantısını kaldırır.
#[poise::command(slash_command, rename = "kopar")]
async fn kopar(ctx: Context<'_>) -> Result<(), Error> {
    let text = if listens::unlink(&ctx.data().db, ctx.author().id).await? {
        "✅ ListenBrainz bağlantın kaldırıldı."
    } else {
        "Bağlı bir ListenBrainz hesabın yok."
    };
    ctx.send(CreateReply::default().ephemeral(true).content(text)).await?;
    Ok(())
}

async fn autocomplete_artist(ctx: Context<'_>, partial: &str) -> Vec<serenity::AutocompleteChoice> {
    let Some(guild_id) = ctx.guild_id() else {
        return Vec::new();
    };
    listens::artists(&ctx.data().db, guild_id, partial)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|a| serenity::AutocompleteChoice::new(a.clone(), a))
        .collect()
}

/// Bu sunucuda bir sanatçıyı en çok kimin dinlediğini gösterir.
#[poise::command(slash_command, check = "super::in_bot_guild", rename = "kim-dinliyor", user_cooldown = 3)]
async fn kim_dinliyor(
    ctx: Context<'_>,
    #[rename = "sanatçı"]
    #[description = "Sanatçı adı"]
    #[autocomplete = "autocomplete_artist"]
    #[max_length = 100]
    artist: String,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let rows = listens::who_listens(&ctx.data().db, guild_id, &artist).await?;
    if rows.is_empty() {
        ctx.send(CreateReply::default().ephemeral(true).content(format!("Bu sunucuda **{artist}** dinleyen yok (AxBot'la çalınanlar sayılır).")))
            .await?;
        return Ok(());
    }
    let lines: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, (user, n))| format!("{} <@{user}> · **{n}** kez", if i == 0 { "👑".to_owned() } else { format!("{}.", i + 1) }))
        .collect();
    let embed = CreateEmbed::new().title(format!("🎧 {artist} · kim dinliyor")).description(lines.join("\n")).colour(serenity::Colour::from_rgb(ACCENT[0], ACCENT[1], ACCENT[2]));
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Bir üyenin taçları: bu sunucuda en çok onun dinlediği sanatçılar.
#[poise::command(slash_command, check = "super::in_bot_guild", rename = "taçlar", user_cooldown = 3)]
async fn taclar(ctx: Context<'_>, #[rename = "üye"] #[description = "Kimin taçları (boşsa senin)"] member: Option<serenity::User>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let user = member.as_ref().unwrap_or_else(|| ctx.author());
    let rows = listens::crowns(&ctx.data().db, guild_id, user.id).await?;
    let description = if rows.is_empty() {
        "Henüz taç yok. Bir sanatçıyı sunucuda en çok (en az 3 kez) sen dinlersen taç senin olur.".to_owned()
    } else {
        rows.iter().take(20).map(|(a, n)| format!("👑 **{a}** · {n} kez")).collect::<Vec<_>>().join("\n")
    };
    let embed = CreateEmbed::new()
        .title(format!("👑 {} · {} taç", user.display_name(), rows.len()))
        .description(description)
        .colour(serenity::Colour::GOLD);
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Son 7 günün müzik grafiği (resimli).
#[poise::command(slash_command, check = "super::in_bot_guild", rename = "haftalık", user_cooldown = 10)]
async fn haftalik(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kimin grafiği (boşsa senin)"]
    member: Option<serenity::User>,
    #[rename = "sunucu"]
    #[description = "Bütün sunucunun grafiği"]
    whole: Option<bool>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    ctx.defer().await?;
    let whole = whole.unwrap_or(false);
    let user = member.as_ref().unwrap_or_else(|| ctx.author());
    let week = listens::week(&ctx.data().db, guild_id, (!whole).then_some(user.id)).await?;
    let title = if whole {
        ctx.guild().map(|g| g.name.clone()).unwrap_or_else(|| "Sunucu".to_owned())
    } else {
        user.display_name().to_owned()
    };
    let card = crate::cards::ChartCard {
        title: format!("{title} · haftalık"),
        subtitle: format!("Son 7 gün · {} şarkı dinlendi", week.total),
        artists: week.artists,
        tracks: week.tracks,
        accent: ACCENT,
    };
    let _permit = crate::cards::RENDER_SEMAPHORE.acquire().await.ok();
    match tokio::task::spawn_blocking(move || crate::cards::render_chart(&card)).await {
        Ok(Ok(bytes)) => {
            ctx.send(CreateReply::default().attachment(serenity::CreateAttachment::bytes(bytes, "haftalik.jpg"))).await?;
        }
        _ => {
            ctx.send(CreateReply::default().content("❌ Grafik çizilemedi.")).await?;
        }
    }
    Ok(())
}
