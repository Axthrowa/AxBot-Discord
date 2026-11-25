//! `/ai` — yapay zekâ sohbet kanallarının yönetimi.

use anyhow::anyhow;
use poise::serenity_prelude::{self as serenity, GuildId, Mentionable};
use poise::CreateReply;

use crate::ai;
use crate::data::Context;
use crate::error::Error;

/// Yapay zekâ sohbet ayarları.
#[poise::command(
    slash_command,
    guild_only,
    default_member_permissions = "MANAGE_GUILD",
    subcommands("kanal_ekle", "kanal_sil", "karakter", "durum", "sifirla", "otomasyon", "sunucu_kur"),
    subcommand_required,
    category = "Yapay Zekâ"
)]
pub async fn ai(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Botun her mesaja yapay zekâ ile yanıt vereceği bir kanal ekler.
#[poise::command(slash_command, guild_only, rename = "kanal-ekle")]
async fn kanal_ekle(
    ctx: Context<'_>,
    #[description = "Yapay zekâ kanalı"]
    #[channel_types("Text")]
    kanal: serenity::GuildChannel,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();

    let added = data.ai.add_channel(&data.db, guild_id, kanal.id).await?;
    let mut text = if added {
        format!("✅ {} artık yapay zekâ kanalı. Oraya yazılan her mesaja yanıt vereceğim.", kanal.id.mention())
    } else {
        format!("ℹ️ {} zaten yapay zekâ kanalı.", kanal.id.mention())
    };
    if data.ai.describe().is_none() {
        text.push_str(
            "\n\n⚠️ Ancak yapay zekâ anahtarı ayarlı değil: `.env` dosyasına `NVIDIA_API_KEY` \
             veya `GEMINI_API_KEY` eklenip bot yeniden başlatılmalı.",
        );
    }
    reply(ctx, text).await
}

/// Bir kanalda yapay zekâ yanıtlarını kapatır.
#[poise::command(slash_command, guild_only, rename = "kanal-sil")]
async fn kanal_sil(
    ctx: Context<'_>,
    #[description = "Yapay zekâsı kapatılacak kanal"]
    #[channel_types("Text")]
    kanal: serenity::GuildChannel,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let text = if data.ai.remove_channel(&data.db, guild_id, kanal.id).await? {
        ai::clear_history(&data.redis, kanal.id).await?;
        format!("✅ {} artık yapay zekâ kanalı değil.", kanal.id.mention())
    } else {
        format!("ℹ️ {} zaten yapay zekâ kanalı değil.", kanal.id.mention())
    };
    reply(ctx, text).await
}

/// Bu kanalda botun canlandıracağı karakteri seçer.
#[poise::command(slash_command, guild_only)]
async fn karakter(
    ctx: Context<'_>,
    #[description = "Karakterin adı; varsayılana dönmek için boş bırak"]
    #[max_length = 40]
    #[autocomplete = "autocomplete_character"]
    ad: Option<String>,
) -> Result<(), Error> {
    use crate::ai::characters::AiSettings;
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let channel = ctx.channel_id();
    let mut settings = (*data.settings.get::<AiSettings>(&data.db, guild_id).await?).clone();
    let (key, text) = match ad.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        None => (None, "✅ Bu kanal varsayılan kişiliğe döndü.".to_owned()),
        Some(name) => match settings.find_by_name(name) {
            Some(key) => {
                let shown = settings.resolve(&key).map_or_else(String::new, |(name, _)| name.to_owned());
                (Some(key), format!("✅ Bu kanalda artık **{shown}** konuşuyor."))
            }
            None => {
                let names: Vec<String> = settings.choices().into_iter().map(|(_, name)| name).collect();
                return reply(ctx, format!("Böyle bir karakter yok. Seçenekler: {}", names.join(", "))).await;
            }
        },
    };
    if settings.assign(channel.get(), key) {
        data.settings.set(&data.db, guild_id, settings).await?;
        ai::clear_history(&data.redis, channel).await?;
    }
    let mut text = text;
    if !data.ai.channels(&data.db, guild_id).await?.contains(&channel) {
        text.push_str("\nℹ️ Bu kanal henüz yapay zekâ kanalı değil; `/ai kanal-ekle` ile açabilirsin.");
    }
    reply(ctx, text).await
}

async fn autocomplete_character(ctx: Context<'_>, partial: &str) -> Vec<String> {
    use crate::ai::characters::AiSettings;
    let Some(guild_id) = ctx.guild_id() else {
        return Vec::new();
    };
    let data = ctx.data();
    let Ok(settings) = data.settings.get::<AiSettings>(&data.db, guild_id).await else {
        return Vec::new();
    };
    let wanted = partial.to_lowercase();
    settings.choices().into_iter().map(|(_, name)| name).filter(|name| name.to_lowercase().contains(&wanted)).take(25).collect()
}

/// Yapay zekâya kısa bir metin yazdırır (duyuru, şiir, açıklama…).
#[poise::command(slash_command, guild_only, rename = "yaz", user_cooldown = 20, category = "Yapay Zekâ")]
pub async fn yaz(
    ctx: Context<'_>,
    #[description = "Ne yazılsın? (ör. sunucu kuralları için kısa bir duyuru)"]
    #[max_length = 600]
    istek: String,
) -> Result<(), Error> {
    use crate::ai::characters::AiSettings;
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    if data.ai.describe().is_none() {
        return reply(ctx, "Yapay zekâ bu botta açık değil.".to_owned()).await;
    }
    ctx.defer().await?;
    let guild_name = ctx.guild().map_or_else(|| "bu".to_owned(), |g| g.name.clone());
    let settings = data.settings.get::<AiSettings>(&data.db, guild_id).await.ok();
    let persona = settings.as_deref().and_then(|s| s.persona_for(ctx.channel_id().get()));
    super::ai_live::ai_reply(ctx, &guild_name, persona, &istek, "⚠️ Şu an yazamıyorum, biraz sonra tekrar dene.", |answer| {
        // Model çıktısındaki etiketler kimseyi bildirmez.
        CreateReply::default().content(answer.chars().take(1900).collect::<String>()).allowed_mentions(serenity::CreateAllowedMentions::new())
    })
    .await
}

/// Yapay zekâ sağlayıcısını ve açık kanalları gösterir.
#[poise::command(slash_command, guild_only)]
async fn durum(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let channels = data.ai.channels(&data.db, guild_id).await?;

    let provider = data
        .ai
        .describe()
        .unwrap_or_else(|| "❌ Kapalı (`NVIDIA_API_KEY` veya `GEMINI_API_KEY` yok)".to_owned());
    let list = if channels.is_empty() {
        "_Yok — `/ai kanal-ekle` ile ekleyebilirsin._".to_owned()
    } else {
        channels
            .iter()
            .map(|c| c.mention().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    reply(ctx, format!("🤖 **Sağlayıcı:** {provider}\n**Kanallar:** {list}")).await
}

/// Bu kanalın yapay zekâ sohbet geçmişini siler (bot önceki konuşmayı unutur).
#[poise::command(slash_command, guild_only, rename = "sıfırla")]
async fn sifirla(ctx: Context<'_>) -> Result<(), Error> {
    ai::clear_history(&ctx.data().redis, ctx.channel_id()).await?;
    reply(ctx, "🧹 Bu kanalın sohbet geçmişi silindi.".to_owned()).await
}

/// Sunucunun rolleri (dağıtılabilenler) ve metin kanalları: (kimlik, ad).
/// (kimlik, ad) listesi.
type Named = Vec<(u64, String)>;

fn roles_and_channels(ctx: Context<'_>) -> (Named, Named) {
    let Some(guild) = ctx.guild() else {
        return (Vec::new(), Vec::new());
    };
    let mut roles: Vec<(u64, String)> = guild
        .roles
        .values()
        .filter(|r| r.id.get() != guild.id.get() && !r.managed)
        .map(|r| (r.id.get(), r.name.clone()))
        .collect();
    roles.sort_by(|a, b| a.1.cmp(&b.1));
    let mut channels: Vec<(u64, String)> = guild
        .channels
        .values()
        .filter(|c| matches!(c.kind, serenity::ChannelType::Text | serenity::ChannelType::News | serenity::ChannelType::Forum))
        .map(|c| (c.id.get(), c.name.clone()))
        .collect();
    channels.sort_by(|a, b| a.1.cmp(&b.1));
    // Model bağlamı şişmesin.
    roles.truncate(150);
    channels.truncate(150);
    (roles, channels)
}

/// Modele sorar ve cevaptaki JSON'u okur; hata metni kullanıcıya gösterilir.
async fn ask_json<T: serde::de::DeserializeOwned>(ctx: Context<'_>, system: &str, request: &str) -> Result<T, String> {
    const UNCLEAR: &str = "Yapay zekâ anlaşılır bir taslak yazmadı; isteği biraz daha açık yaz.";
    let answer = tokio::time::timeout(std::time::Duration::from_secs(60), ai::complete_once(&ctx.data().ai, system, request))
        .await
        .map_err(|_| "Yapay zekâ zamanında cevap vermedi, tekrar dene.".to_owned())?;
    let text = match answer {
        None => return Err("Yapay zekâ bu botta açık değil.".to_owned()),
        Some(Err(e)) => {
            tracing::warn!(error = ?e, "YZ kurulum isteği başarısız");
            return Err("Yapay zekâ şu an cevap veremiyor, biraz sonra tekrar dene.".to_owned());
        }
        Some(Ok(text)) => text,
    };
    let json = ai::build::extract_json(&text).ok_or(UNCLEAR)?;
    serde_json::from_str(json).map_err(|e| {
        tracing::debug!(error = %e, text, "YZ taslağı okunamadı");
        UNCLEAR.to_owned()
    })
}

/// Önizlemeyi onay / iptal düğmeleriyle gösterir; onaylanırsa `true`.
async fn confirm(ctx: Context<'_>, embed: serenity::CreateEmbed, ok_label: &str) -> Result<bool, Error> {
    let prefix = format!("aibuild:{}:", ctx.id());
    let row = serenity::CreateActionRow::Buttons(vec![
        serenity::CreateButton::new(format!("{prefix}ok")).label(ok_label).style(serenity::ButtonStyle::Success),
        serenity::CreateButton::new(format!("{prefix}no")).label("İptal").style(serenity::ButtonStyle::Secondary),
    ]);
    let reply = ctx.send(CreateReply::default().embed(embed.clone()).components(vec![row]).ephemeral(true)).await?;
    let filter_prefix = prefix.clone();
    let press = serenity::ComponentInteractionCollector::new(ctx.serenity_context())
        .author_id(ctx.author().id)
        .filter(move |i| i.data.custom_id.starts_with(&filter_prefix))
        .timeout(std::time::Duration::from_secs(120))
        .await;
    let Some(press) = press else {
        reply.edit(ctx, CreateReply::default().embed(embed).content("⌛ Süre doldu, hiçbir şey yapılmadı.").components(Vec::new())).await?;
        return Ok(false);
    };
    let ok = press.data.custom_id.ends_with(":ok");
    let text = if ok { "⏳ Uygulanıyor…" } else { "İptal edildi, hiçbir şey yapılmadı." };
    let update = serenity::CreateInteractionResponseMessage::new().embed(embed).content(text).components(Vec::new());
    press.create_response(ctx.http(), serenity::CreateInteractionResponse::UpdateMessage(update)).await?;
    Ok(ok)
}

/// Anlattığın kuralı yapay zekâ otomasyona çevirir; önizlemeyi onaylarsan kaydedilir.
#[poise::command(slash_command, guild_only, user_cooldown = 10)]
async fn otomasyon(
    ctx: Context<'_>,
    #[description = "Ne olsun? (ör. biri katılınca Üye rolünü ver ve #hoş-geldin'e selam yaz)"]
    #[max_length = 500]
    istek: String,
) -> Result<(), Error> {
    use crate::automations::{AutomationSettings, MAX_AUTOMATIONS};
    let guild_id = guild_id(ctx)?;
    ctx.defer_ephemeral().await?;
    let (roles, channels) = roles_and_channels(ctx);
    let draft = match ask_json::<ai::build::AutomationDraft>(ctx, &ai::build::automation_system(&roles, &channels), &istek).await {
        Ok(draft) => draft,
        Err(e) => return reply(ctx, format!("❌ {e}")).await,
    };
    let mut automation = match ai::build::to_automation(draft, &roles, &channels) {
        Ok(a) => a,
        Err(e) => return reply(ctx, format!("❌ {e}")).await,
    };
    let data = ctx.data();
    if data.settings.get::<AutomationSettings>(&data.db, guild_id).await?.automations.len() >= MAX_AUTOMATIONS {
        return reply(ctx, format!("❌ En fazla {MAX_AUTOMATIONS} otomasyon olabilir; panelden birini sil.")).await;
    }
    let embed = serenity::CreateEmbed::new()
        .title(format!("🤖 {}", automation.name))
        .description(ai::build::describe(&automation, &roles, &channels))
        .colour(serenity::Colour::BLURPLE)
        .footer(serenity::CreateEmbedFooter::new("Yapay zekâ taslağı · sonra panelden düzenleyebilirsin"));
    if !confirm(ctx, embed, "Kaydet").await? {
        return Ok(());
    }
    let mut settings = (*data.settings.get::<AutomationSettings>(&data.db, guild_id).await?).clone();
    if settings.automations.len() >= MAX_AUTOMATIONS {
        return reply(ctx, format!("❌ En fazla {MAX_AUTOMATIONS} otomasyon olabilir.")).await;
    }
    automation.id = settings.next_id();
    let name = automation.name.clone();
    settings.automations.push(automation);
    data.settings.set(&data.db, guild_id, settings).await?;
    tracing::info!(guild = %guild_id, user = %ctx.author().id, name, "YZ otomasyonu kaydedildi");
    reply(ctx, format!("✅ **{name}** otomasyonu kaydedildi ve açık. Panel → Otomasyonlar'dan düzenleyebilir ya da kapatabilirsin.")).await
}

/// Anlattığın sunucu için yapay zekâ rol ve kanal önerir; onaylarsan eksikler oluşturulur.
#[poise::command(slash_command, guild_only, rename = "sunucu-kur", required_permissions = "MANAGE_CHANNELS | MANAGE_ROLES", user_cooldown = 30)]
async fn sunucu_kur(
    ctx: Context<'_>,
    #[rename = "açıklama"]
    #[description = "Nasıl bir sunucu? (ör. Valorant takımı için turnuva ve sohbet sunucusu)"]
    #[max_length = 500]
    aciklama: String,
) -> Result<(), Error> {
    use ai::build::{exists, tidy_plan, ServerPlan};
    let guild_id = guild_id(ctx)?;
    ctx.defer_ephemeral().await?;
    let plan = match ask_json::<ServerPlan>(ctx, ai::build::SERVER_SYSTEM, &aciklama).await {
        Ok(plan) => tidy_plan(plan),
        Err(e) => return reply(ctx, format!("❌ {e}")).await,
    };
    if plan.roles.is_empty() && plan.categories.is_empty() {
        return reply(ctx, "❌ Yapay zekâ bir öneri çıkaramadı; sunucuyu biraz daha anlat.".to_owned()).await;
    }
    let Some((existing_roles, existing_channels)) =
        ctx.guild().map(|g| (g.roles.values().map(|r| r.name.clone()).collect::<Vec<_>>(), g.channels.values().map(|c| c.name.clone()).collect::<Vec<_>>()))
    else {
        return Ok(());
    };
    let mark = |there: bool| if there { " _(var, atlanır)_" } else { "" };
    let mut text = String::new();
    if !plan.roles.is_empty() {
        text.push_str("**Roller**\n");
        for r in &plan.roles {
            text.push_str(&format!("• {}{}\n", r.name, mark(exists(&existing_roles, &r.name))));
        }
    }
    for c in &plan.categories {
        text.push_str(&format!("\n**📁 {}**{}\n", c.name, mark(exists(&existing_channels, &c.name))));
        for ch in &c.channels {
            // Satır başındaki "#" Discord'da başlık olur.
            let icon = if ch.voice() { "🔊" } else { "💬" };
            text.push_str(&format!("{icon} {}{}\n", ch.name, mark(exists(&existing_channels, &ch.name))));
        }
    }
    let embed = serenity::CreateEmbed::new()
        .title("🏗️ Sunucu iskeleti önerisi")
        .description(text.chars().take(4000).collect::<String>())
        .colour(serenity::Colour::BLURPLE)
        .footer(serenity::CreateEmbedFooter::new("Yalnızca eksikler oluşturulur; hiçbir şey silinmez. Roller izinsiz açılır."));
    if !confirm(ctx, embed, "Kur").await? {
        return Ok(());
    }

    let http = ctx.http();
    let reason = format!("/ai sunucu-kur ({})", ctx.author().name);
    let (mut made, mut failed) = (0u32, 0u32);
    for r in plan.roles.iter().filter(|r| !exists(&existing_roles, &r.name)) {
        let mut role = serenity::EditRole::new().name(&r.name).audit_log_reason(&reason);
        if let Some([red, green, blue]) = r.color.as_deref().and_then(crate::cards::parse_hex) {
            role = role.colour(serenity::Colour::from_rgb(red, green, blue));
        }
        match guild_id.create_role(http, role).await {
            Ok(_) => made += 1,
            Err(e) => {
                failed += 1;
                tracing::debug!(error = %e, "YZ kurulum: rol açılamadı");
            }
        }
    }
    for c in &plan.categories {
        let category = match existing_category(ctx, &c.name) {
            Some(id) => Some(id),
            None => match guild_id
                .create_channel(http, serenity::CreateChannel::new(&c.name).kind(serenity::ChannelType::Category).audit_log_reason(&reason))
                .await
            {
                Ok(channel) => {
                    made += 1;
                    Some(channel.id)
                }
                Err(e) => {
                    failed += 1;
                    tracing::debug!(error = %e, "YZ kurulum: kategori açılamadı");
                    None
                }
            },
        };
        for ch in c.channels.iter().filter(|ch| !exists(&existing_channels, &ch.name)) {
            let kind = if ch.voice() { serenity::ChannelType::Voice } else { serenity::ChannelType::Text };
            let mut builder = serenity::CreateChannel::new(&ch.name).kind(kind).audit_log_reason(&reason);
            if let Some(category) = category {
                builder = builder.category(category);
            }
            match guild_id.create_channel(http, builder).await {
                Ok(_) => made += 1,
                Err(e) => {
                    failed += 1;
                    tracing::debug!(error = %e, "YZ kurulum: kanal açılamadı");
                }
            }
        }
    }
    tracing::info!(guild = %guild_id, user = %ctx.author().id, made, failed, "YZ sunucu kurulumu");
    let tail = if failed > 0 { format!(" {failed} tanesi açılamadı (botun Kanalları / Rolleri Yönet izni ve rol sırası?).") } else { String::new() };
    reply(ctx, format!("✅ {made} rol / kanal oluşturuldu.{tail} Kanal izinlerini ve rollerin yetkilerini kendin ayarla.")).await
}

/// Aynı adlı mevcut kategori (yeni kanallar onun altına açılır).
fn existing_category(ctx: Context<'_>, name: &str) -> Option<serenity::ChannelId> {
    let guild = ctx.guild()?;
    let names = [name.to_owned()];
    guild
        .channels
        .values()
        .find(|c| c.kind == serenity::ChannelType::Category && ai::build::exists(&names, &c.name))
        .map(|c| c.id)
}

fn guild_id(ctx: Context<'_>) -> Result<GuildId, Error> {
    ctx.guild_id()
        .ok_or_else(|| anyhow!("guild_only komut sunucu dışında çalıştı"))
}

async fn reply(ctx: Context<'_>, content: String) -> Result<(), Error> {
    ctx.send(CreateReply::default().content(content).ephemeral(true))
        .await?;
    Ok(())
}
