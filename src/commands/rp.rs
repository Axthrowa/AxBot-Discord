//! `/rp`: rol yapma karakterleri (bkz. `crate::proxy`).

use poise::serenity_prelude::{self as serenity, CreateEmbed};
use poise::CreateReply;

use crate::data::Context;
use crate::error::Error;
use crate::proxy::{self, Character, Create, MAX_CHARACTERS};

/// Rol yapma karakterleri: "önek:metin" diye yaz, mesaj karakterin adıyla gönderilsin.
#[poise::command(slash_command, guild_only, rename = "rp", subcommands("olustur", "sil", "liste"), subcommand_required, category = "Eğlence")]
pub async fn rp(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

async fn reply(ctx: Context<'_>, text: impl Into<String>) -> Result<(), Error> {
    ctx.send(CreateReply::default().ephemeral(true).content(text)).await?;
    Ok(())
}

/// Karakter açar ya da aynı adlı karakteri günceller.
#[poise::command(slash_command, guild_only, rename = "oluştur", user_cooldown = 3)]
async fn olustur(
    ctx: Context<'_>,
    #[rename = "ad"]
    #[description = "Karakterin adı (mesajlarda görünür)"]
    #[min_length = 1]
    #[max_length = 80]
    name: String,
    #[rename = "önek"]
    #[description = "Mesajın başına yazacağın kısa önek (ör. e → \"e: Merhaba\")"]
    #[min_length = 1]
    #[max_length = 10]
    prefix: String,
    #[description = "Avatar resminin bağlantısı (https://…)"]
    #[max_length = 500]
    avatar: Option<String>,
) -> Result<(), Error> {
    let (name, prefix) = (name.trim().to_owned(), prefix.trim().to_owned());
    if !proxy::valid_prefix(&prefix) {
        return reply(ctx, "❌ Önek boşluk ve `:` içeremez (1-10 karakter).").await;
    }
    // Discord webhook adında "discord" / "clyde" geçemez.
    let lower = name.to_lowercase();
    if name.is_empty() || lower.contains("discord") || lower.contains("clyde") {
        return reply(ctx, "❌ Bu ad kullanılamaz (\"discord\" ve \"clyde\" geçemez).").await;
    }
    let avatar_url = avatar.map(|a| a.trim().to_owned()).filter(|a| !a.is_empty());
    if avatar_url.as_deref().is_some_and(|a| !a.starts_with("https://")) {
        return reply(ctx, "❌ Avatar `https://` ile başlayan bir resim bağlantısı olmalı.").await;
    }
    let character = Character { name: name.clone(), prefix: prefix.clone(), avatar_url };
    match proxy::create(&ctx.data().db, ctx.author().id, &character).await? {
        Create::Done => reply(ctx, format!("🎭 **{name}** hazır. Kullanmak için mesajının başına `{prefix}:` yaz (ör. `{prefix}: Merhaba!`). Zar için `[[2d6+3]]`.")).await,
        Create::Full => reply(ctx, format!("❌ En fazla {MAX_CHARACTERS} karakterin olabilir; `/rp sil` ile yer aç.")).await,
        Create::PrefixTaken => reply(ctx, format!("❌ `{prefix}` öneki başka bir karakterinde kullanılıyor.")).await,
    }
}

async fn autocomplete_mine(ctx: Context<'_>, partial: &str) -> Vec<serenity::AutocompleteChoice> {
    let partial = partial.to_lowercase();
    proxy::characters(&ctx.data().db, ctx.author().id)
        .await
        .map(|list| list.iter().filter(|c| c.name.to_lowercase().contains(&partial)).take(25).map(|c| serenity::AutocompleteChoice::new(c.name.clone(), c.name.clone())).collect())
        .unwrap_or_default()
}

/// Karakterini siler.
#[poise::command(slash_command, guild_only)]
async fn sil(
    ctx: Context<'_>,
    #[rename = "ad"]
    #[description = "Silinecek karakter"]
    #[autocomplete = "autocomplete_mine"]
    name: String,
) -> Result<(), Error> {
    if proxy::delete(&ctx.data().db, ctx.author().id, &name).await? {
        reply(ctx, format!("🗑️ **{name}** silindi.")).await
    } else {
        reply(ctx, "Bu adda bir karakterin yok.").await
    }
}

/// Karakterlerini gösterir.
#[poise::command(slash_command, guild_only)]
async fn liste(ctx: Context<'_>) -> Result<(), Error> {
    let list = proxy::characters(&ctx.data().db, ctx.author().id).await?;
    if list.is_empty() {
        return reply(ctx, "Henüz karakterin yok. `/rp oluştur ad:… önek:…` ile aç.").await;
    }
    let lines: Vec<String> = list.iter().map(|c| format!("🎭 **{}** · `{}:`{}", c.name, c.prefix, if c.avatar_url.is_some() { " · 🖼️" } else { "" })).collect();
    let embed = CreateEmbed::new()
        .title(format!("Karakterlerin ({}/{MAX_CHARACTERS})", list.len()))
        .description(lines.join("\n"))
        .colour(serenity::Colour::PURPLE);
    ctx.send(CreateReply::default().ephemeral(true).embed(embed)).await?;
    Ok(())
}
