//! `/çekiliş` — butonlu çekilişler.

use poise::serenity_prelude::{self as serenity, Mentionable};

use super::moderation::{guild_id, reply_private};
use crate::data::Context;
use crate::error::Error;
use crate::giveaway::{self, NewGiveaway, MAX_DURATION, MAX_WINNERS};
use crate::moderation::duration;

/// Çekiliş başlatma ve yönetme.
#[poise::command(
    slash_command,
    guild_only,
    rename = "çekiliş",
    default_member_permissions = "MANAGE_GUILD",
    subcommands("baslat", "bitir", "yeniden_cek"),
    subcommand_required,
    category = "Topluluk"
)]
pub async fn cekilis(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Yeni bir çekiliş başlatır.
#[allow(clippy::too_many_arguments)]
#[poise::command(slash_command, guild_only, rename = "başlat", required_bot_permissions = "SEND_MESSAGES | EMBED_LINKS")]
async fn baslat(
    ctx: Context<'_>,
    #[rename = "süre"]
    #[description = "Ne kadar sürsün (örn. 1sa, 2g, 1hf; en fazla 30g)"]
    length: String,
    #[rename = "ödül"]
    #[description = "Ödül"]
    #[max_length = 200]
    prize: String,
    #[rename = "kazanan"]
    #[description = "Kazanan sayısı (varsayılan 1)"]
    #[min = 1]
    #[max = 20]
    winners: Option<u32>,
    #[description = "Kanal (boşsa bu kanal)"]
    #[channel_types("Text", "News")]
    kanal: Option<serenity::GuildChannel>,
    #[rename = "gereken_rol"]
    #[description = "Yalnızca bu roldekiler katılabilir"]
    required_role: Option<serenity::Role>,
    #[rename = "en_az_seviye"]
    #[description = "Katılmak için gereken en düşük seviye"]
    #[min = 1]
    #[max = 500]
    min_level: Option<u32>,
    #[rename = "hesap_yaşı"]
    #[description = "Hesap en az kaç günlük olmalı (sahte hesaplara karşı)"]
    #[min = 1]
    #[max = 3650]
    min_account_days: Option<u32>,
    #[rename = "ek_şans_rolü"]
    #[description = "Bu roldekiler 2 kat şanslı (ör. takviyeciler)"]
    bonus_role: Option<serenity::Role>,
    #[rename = "para_ödülü"]
    #[description = "Her kazananın cüzdanına eklenecek ekonomi parası"]
    #[min = 1]
    #[max = 100000000]
    money: Option<u32>,
    #[rename = "xp_ödülü"]
    #[description = "Her kazanana verilecek XP"]
    #[min = 1]
    #[max = 1000000]
    xp: Option<u32>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let length = match duration::parse(&length) {
        Ok(d) if d > MAX_DURATION => return reply_private(ctx, "Çekiliş en fazla 30 gün sürebilir.").await,
        Ok(d) if d.as_secs() < 10 => return reply_private(ctx, "Çekiliş en az 10 saniye sürmeli.").await,
        Ok(d) => d,
        Err(e) => return reply_private(ctx, format!("Geçersiz süre: {e}")).await,
    };
    let channel = kanal.map_or_else(|| ctx.channel_id(), |c| c.id);
    let data = ctx.data();

    let id = giveaway::create(
        ctx.http(),
        &data.db,
        &data.scheduler,
        NewGiveaway {
            guild_id,
            channel_id: channel,
            host: ctx.author().id,
            prize: prize.trim(),
            winners: winners.unwrap_or(1).clamp(1, MAX_WINNERS),
            duration: length,
            requirements: giveaway::Requirements {
                role: required_role.map(|r| r.id).filter(|r| *r != guild_id.everyone_role()),
                min_level: min_level.unwrap_or(0).min(giveaway::MAX_MIN_LEVEL),
                min_account_days: min_account_days.unwrap_or(0).min(giveaway::MAX_ACCOUNT_DAYS),
                bonus_role: bonus_role.map(|r| r.id).filter(|r| *r != guild_id.everyone_role()),
            },
            money: i64::from(money.unwrap_or(0)),
            xp: i64::from(xp.unwrap_or(0)),
        },
    )
    .await?;
    reply_private(
        ctx,
        format!("🎉 Çekiliş **#{id}** {} kanalında başladı ({}).", channel.mention(), duration::format(length)),
    )
    .await
}

/// Çekilişi hemen bitirir ve kazananları seçer.
#[poise::command(slash_command, guild_only, rename = "bitir")]
async fn bitir(
    ctx: Context<'_>,
    #[description = "Çekiliş numarası (mesajın altında yazar)"]
    #[min = 1]
    numara: i64,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    if !giveaway::is_active(&data.db, guild_id, numara).await? {
        return reply_private(ctx, format!("#{numara} numaralı aktif bir çekiliş yok.")).await;
    }
    let payout = giveaway::Payout { leveling: &data.leveling, redis: &data.redis };
    if let Err(e) = giveaway::end(ctx.http(), &data.db, &payout, numara).await {
        tracing::warn!(guild = %guild_id, giveaway = numara, error = ?e, "Çekiliş tamamlanamadı, 1 dk sonra yeniden denenecek");
        let retry_at = serenity::Timestamp::now().unix_timestamp() + 60;
        data.scheduler.schedule(retry_at, &crate::scheduler::Task::GiveawayEnd { giveaway_id: numara }).await?;
        return reply_private(ctx, format!("⚠️ Çekiliş #{numara} şu an tamamlanamadı; 1 dakika sonra kendiliğinden yeniden denenecek.")).await;
    }
    reply_private(ctx, format!("✅ Çekiliş #{numara} bitirildi.")).await
}

/// Bitmiş çekiliş için yeni kazanan seçer.
#[poise::command(slash_command, guild_only, rename = "yeniden-çek")]
async fn yeniden_cek(
    ctx: Context<'_>,
    #[description = "Çekiliş numarası"]
    #[min = 1]
    numara: i64,
    #[rename = "kazanan"]
    #[description = "Kaç yeni kazanan (varsayılan 1)"]
    #[min = 1]
    #[max = 20]
    count: Option<u32>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let payout = giveaway::Payout { leveling: &data.leveling, redis: &data.redis };
    match giveaway::reroll(ctx.http(), &data.db, &payout, guild_id, numara, count.unwrap_or(1)).await {
        Ok(winners) if winners.is_empty() => reply_private(ctx, "Seçilebilecek başka katılımcı yok.").await,
        Ok(_) => reply_private(ctx, "✅ Yeni kazanan duyuruldu.").await,
        Err(e) => reply_private(ctx, format!("❌ {e}")).await,
    }
}
