//! Ses yönetimi kısayolları (`/mod` altında): `ses-çek`, `bağlantı-kes`, `ses-yetkilileri`.

use std::collections::BTreeMap;
use std::time::Duration;

use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, Mentionable, Permissions, UserId};
use poise::CreateReply;

use super::moderation::{discord_error, guild_id, reply_private};
use crate::data::Context;
use crate::error::Error;

/// Onay butonu bu kadar bekler.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(60);

/// Üyenin bulunduğu ses kanalı (önbellekten).
fn voice_channel(ctx: Context<'_>, guild_id: GuildId, user: UserId) -> Option<ChannelId> {
    ctx.cache().guild(guild_id).and_then(|g| g.voice_states.get(&user).and_then(|v| v.channel_id))
}

/// Üyeyi kendi bulunduğun ses kanalına taşır. Varsayılan olarak üyeye onay butonu gider.
#[poise::command(
    slash_command,
    guild_only,
    rename = "ses-çek",
    required_permissions = "MOVE_MEMBERS",
    required_bot_permissions = "MOVE_MEMBERS"
)]
pub async fn ses_cek(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kanalına çekilecek üye (seste olmalı)"]
    user: serenity::User,
    #[rename = "onaysız"]
    #[description = "Üyeye sormadan taşı (varsayılan: hayır, önce üye onaylar)"]
    no_consent: Option<bool>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let Some(target_channel) = voice_channel(ctx, guild_id, ctx.author().id) else {
        return reply_private(ctx, "Önce bir ses kanalına gir.").await;
    };
    match voice_channel(ctx, guild_id, user.id) {
        None => return reply_private(ctx, format!("{} şu an seste değil.", user.tag())).await,
        Some(current) if current == target_channel => return reply_private(ctx, format!("{} zaten senin kanalında.", user.tag())).await,
        Some(_) => {}
    }

    if !no_consent.unwrap_or(false) {
        let prefix = format!("sescek:{}:", ctx.id());
        let row = serenity::CreateActionRow::Buttons(vec![
            serenity::CreateButton::new(format!("{prefix}ok")).label("Gel").style(serenity::ButtonStyle::Success),
            serenity::CreateButton::new(format!("{prefix}no")).label("Hayır").style(serenity::ButtonStyle::Secondary),
        ]);
        let text = format!("🔊 {}, {} seni {} kanalına çekmek istiyor.", user.id.mention(), ctx.author().id.mention(), target_channel.mention());
        let mentions = serenity::CreateAllowedMentions::new().users(vec![user.id]);
        let reply = ctx.send(CreateReply::default().content(&text).components(vec![row]).allowed_mentions(mentions)).await?;
        let filter_prefix = prefix.clone();
        let press = serenity::ComponentInteractionCollector::new(ctx.serenity_context())
            .author_id(user.id)
            .filter(move |i| i.data.custom_id.starts_with(&filter_prefix))
            .timeout(CONSENT_TIMEOUT)
            .await;
        let accepted = press.as_ref().is_some_and(|p| p.data.custom_id.ends_with(":ok"));
        let result = if !accepted {
            if press.is_some() { "❌ Üye gelmek istemedi." } else { "⌛ Üye cevap vermedi." }.to_owned()
        } else {
            match guild_id.move_member(ctx.http(), user.id, target_channel).await {
                Ok(_) => format!("✅ {} {} kanalına taşındı.", user.id.mention(), target_channel.mention()),
                Err(e) => format!("⚠️ Taşınamadı: {}", discord_error(&e)),
            }
        };
        let done = CreateReply::default().content(format!("{text}\n{result}")).components(Vec::new());
        match press {
            Some(press) => {
                let update = serenity::CreateInteractionResponseMessage::new().content(format!("{text}\n{result}")).components(Vec::new());
                press.create_response(ctx.http(), serenity::CreateInteractionResponse::UpdateMessage(update)).await?;
            }
            None => reply.edit(ctx, done).await?,
        }
        return Ok(());
    }

    match guild_id.move_member(ctx.http(), user.id, target_channel).await {
        Ok(_) => reply_private(ctx, format!("✅ {} {} kanalına taşındı.", user.tag(), target_channel.mention())).await,
        Err(e) => reply_private(ctx, format!("⚠️ Taşınamadı: {}", discord_error(&e))).await,
    }
}

/// Üyenin ses bağlantısını keser.
#[poise::command(
    slash_command,
    guild_only,
    rename = "bağlantı-kes",
    required_permissions = "MOVE_MEMBERS",
    required_bot_permissions = "MOVE_MEMBERS"
)]
pub async fn baglanti_kes(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Sesten çıkarılacak üye"]
    user: serenity::User,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    if voice_channel(ctx, guild_id, user.id).is_none() {
        return reply_private(ctx, format!("{} şu an seste değil.", user.tag())).await;
    }
    match guild_id.disconnect_member(ctx.http(), user.id).await {
        Ok(_) => {
            tracing::info!(guild = %guild_id, user = %user.id, by = %ctx.author().id, "Üyenin ses bağlantısı kesildi");
            reply_private(ctx, format!("🔇 {} sesten çıkarıldı.", user.tag())).await
        }
        Err(e) => reply_private(ctx, format!("⚠️ Bağlantı kesilemedi: {}", discord_error(&e))).await,
    }
}

/// Yetkili sayılan izinler (herhangi biri yeterli).
fn is_staff(perms: Permissions) -> bool {
    perms.intersects(Permissions::ADMINISTRATOR | Permissions::MODERATE_MEMBERS | Permissions::KICK_MEMBERS | Permissions::BAN_MEMBERS | Permissions::MOVE_MEMBERS)
}

/// Ses kanallarındaki yetkilileri kanal kanal listeler.
#[poise::command(slash_command, guild_only, rename = "ses-yetkilileri")]
pub async fn ses_yetkilileri(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    // Kanal → yetkililer; kilit `await`'ten önce bırakılır.
    let by_channel: BTreeMap<String, Vec<String>> = {
        let Some(guild) = ctx.cache().guild(guild_id) else {
            return reply_private(ctx, "Sunucu bilgisi henüz hazır değil.").await;
        };
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for state in guild.voice_states.values() {
            let (Some(channel), Some(member)) = (state.channel_id, guild.members.get(&state.user_id)) else { continue };
            if member.user.bot || !is_staff(guild.member_permissions(member)) {
                continue;
            }
            let name = guild.channels.get(&channel).map_or_else(|| channel.to_string(), |c| c.name.clone());
            map.entry(name).or_default().push(state.user_id.mention().to_string());
        }
        map
    };
    if by_channel.is_empty() {
        return reply_private(ctx, "Şu an seste yetkili yok.").await;
    }
    let lines: Vec<String> = by_channel.into_iter().map(|(channel, staff)| format!("🔊 **{channel}**: {}", staff.join(", "))).collect();
    let embed = serenity::CreateEmbed::new().title("Seste olan yetkililer").description(lines.join("\n").chars().take(4000).collect::<String>());
    ctx.send(CreateReply::default().embed(embed).ephemeral(true)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staff_permissions() {
        assert!(is_staff(Permissions::MOVE_MEMBERS));
        assert!(is_staff(Permissions::ADMINISTRATOR));
        assert!(!is_staff(Permissions::SEND_MESSAGES | Permissions::CONNECT));
    }
}
