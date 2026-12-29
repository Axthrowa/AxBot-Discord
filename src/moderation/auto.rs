//! Bot adına yapılan moderasyon: otomatik moderasyonun verdiği uyarılar ve uyarı sayısı bir
//! eşiğe ulaşınca uygulanan otomatik cezalar. Hem `/mod uyar` komutu hem otomatik moderasyon kullanır.

use std::time::Duration;

use anyhow::anyhow;
use poise::serenity_prelude::{self as serenity, CreateEmbed, CreateMessage, EditMember, GuildId, User, UserId};
use sqlx::PgPool;
use tracing::{debug, warn};

use super::{case_label, duration, notify_then, record_applied, record_case, ModAction, NewCase, Punishment, PunishmentRule};
use crate::data::Data;
use crate::modlog::CaseLog;

/// Süresi verilmemiş otomatik susturmanın uzunluğu.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3600);

/// Aktif uyarılara (zaman, puan) göre tetiklenen kural. Eşik uyarı PUANI toplamıdır; son uyarının (`latest` puan)
/// toplamı eşiğin altından eşiğe ya da üstüne taşıdığı kurallardan en ağırı seçilir (eşik bir kez tetiklenir).
/// Bütün uyarılar 1 puanken bu, "uyarı sayısı tam eşikte" demektir.
pub fn due_rule(rules: Vec<PunishmentRule>, warnings: &[(i64, i32)], now: i64, latest: i32) -> Option<(PunishmentRule, i32)> {
    rules
        .into_iter()
        .filter_map(|rule| {
            let since = rule.window.map_or(i64::MIN, |window| now - i64::try_from(window.as_secs()).unwrap_or(i64::MAX));
            let total: i32 = warnings.iter().filter(|(t, _)| *t >= since).map(|(_, p)| *p).sum();
            (total >= rule.warn_count && total - latest < rule.warn_count).then_some((rule, total))
        })
        .max_by_key(|(rule, _)| rule.warn_count)
}

/// `case` numaralı uyarının tetiklediği otomatik ceza. Yalnız o uyarıya kadarkiler sayılır: iki uyarı aynı anda gelirse
/// ikisi de öbürünü görür, ceza iki kez uygulanır ya da hiç uygulanmazdı.
pub async fn due_punishment(db: &PgPool, guild_id: GuildId, user: UserId, case: i32) -> anyhow::Result<Option<(PunishmentRule, i32)>> {
    let rules = super::punishments(db, guild_id).await?;
    if rules.is_empty() {
        return Ok(None);
    }
    let mut warnings = super::active_warnings(db, guild_id, user).await?;
    warnings.retain(|w| w.case_number <= case);
    let Some(latest) = warnings.iter().find(|w| w.case_number == case).map(|w| w.points) else {
        return Ok(None);
    };
    let rows: Vec<(i64, i32)> = warnings.iter().map(|w| (w.created_unix, w.points)).collect();
    Ok(due_rule(rules, &rows, serenity::Timestamp::now().unix_timestamp(), latest))
}

pub fn punishment_reason(count: i32) -> String {
    format!("Otomatik ceza: uyarı puanı {count} oldu")
}

/// Cezayı Discord'da uygular, vakayı kaydeder ve log kanalına yazar.
/// Başarılıysa herkese gösterilebilecek özet metni, değilse kullanıcıya gösterilecek hata döner.
pub async fn apply_punishment(
    ctx: &serenity::Context,
    data: &Data,
    guild_id: GuildId,
    user: &User,
    rule: &PunishmentRule,
    count: i32,
    notice: impl std::future::Future<Output = Option<serenity::Message>>,
) -> anyhow::Result<Result<String, String>> {
    let reason = punishment_reason(count);
    let action = rule.punishment.action();
    let result = match rule.punishment {
        Punishment::Timeout => {
            let length = rule.duration.unwrap_or(DEFAULT_TIMEOUT).min(duration::MAX_TIMEOUT);
            let until = serenity::Timestamp::from_unix_timestamp(
                serenity::Timestamp::now().unix_timestamp() + i64::try_from(length.as_secs())?,
            )
            .map_err(|e| anyhow!("geçersiz zaman: {e}"))?;
            let edit = EditMember::new().disable_communication_until_datetime(until).audit_log_reason(&reason);
            let mute = async { crate::net::twice(|| guild_id.edit_member(ctx, user.id, edit.clone())).await.map(|_| ()) };
            notify_then(&ctx.http, notice, mute).await
        }
        Punishment::Kick => notify_then(&ctx.http, notice, crate::net::twice(|| guild_id.kick_with_reason(&ctx.http, user.id, &reason))).await,
        Punishment::Ban => {
            let until = rule.duration.map(|d| i64::try_from(d.as_secs()).map(|secs| serenity::Timestamp::now().unix_timestamp() + secs)).transpose()?;
            let ban = crate::net::twice(|| guild_id.ban_with_reason(&ctx.http, user.id, 0, &reason));
            data.scheduler.ban_until(guild_id, user.id, until, notify_then(&ctx.http, notice, ban)).await?
        }
    };
    if let Err(e) = result {
        warn!(guild = %guild_id, user = %user.id, error = %e, "Otomatik ceza uygulanamadı");
        return Ok(Err(format!("⚠️ Otomatik ceza uygulanamadı: {e}")));
    }
    let bot_id = ctx.cache.current_user().id;
    let new = NewCase { action, target: user.id, moderator: bot_id, reason: Some(&reason), duration: rule.duration, points: 1 };
    let case_number = record_applied(&data.db, guild_id, new).await;
    data.modlog
        .case(
            &ctx.http,
            &data.db,
            guild_id,
            CaseLog { action, case_number, target: user, moderator: bot_id, reason: Some(&reason), duration: rule.duration },
        )
        .await;

    let mut text = format!("⚖️ **{}** {} ({reason}) | {}", user.tag(), action.past_tense(), case_label(case_number));
    if let Some(d) = rule.duration {
        text.push_str(&format!(" | {}", duration::format(d)));
    }
    Ok(Ok(text))
}

/// Hedefe özelden kısa bilgi verir ve gönderilen mesajı döner; DM'leri kapalıysa sessizce geçilir.
async fn dm(ctx: &serenity::Context, guild_id: GuildId, user: &User, action: ModAction, reason: &str, length: Option<Duration>) -> Option<serenity::Message> {
    let guild_name = ctx.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_else(|| "sunucu".to_owned());
    let mut embed = CreateEmbed::new()
        .title(format!("{} — {guild_name}", action.title()))
        .colour(action.colour())
        .field("Sebep", reason, false);
    if let Some(d) = length {
        embed = embed.field("Süre", duration::format(d), true);
    }
    user.direct_message(ctx, CreateMessage::new().embed(embed))
        .await
        .inspect_err(|e| debug!(user = %user.id, error = %e, "Moderasyon DM'i gönderilemedi"))
        .ok()
}

/// Otomatik moderasyon adına uyarı verir: vaka kaydı, log, DM ve gerekiyorsa otomatik ceza.
/// Ceza gerekiyorsa sonucunu (uygulanamadıysa nedenini) döner; eşik bir kez tetiklendiği için sessiz kalınmaz.
pub async fn warn_by_bot(ctx: &serenity::Context, data: &Data, guild_id: GuildId, user: &User, reason: &str) -> anyhow::Result<Option<String>> {
    let bot_id = ctx.cache.current_user().id;
    let new = NewCase { action: ModAction::Warn, target: user.id, moderator: bot_id, reason: Some(reason), duration: None, points: 1 };
    let case = record_case(&data.db, guild_id, new).await?;
    data.modlog
        .case(
            &ctx.http,
            &data.db,
            guild_id,
            CaseLog { action: ModAction::Warn, case_number: Some(case), target: user, moderator: bot_id, reason: Some(reason), duration: None },
        )
        .await;
    dm(ctx, guild_id, user, ModAction::Warn, reason, None).await;

    let Some((rule, count)) = due_punishment(&data.db, guild_id, user.id, case).await? else {
        return Ok(None);
    };
    let why = punishment_reason(count);
    let notice = dm(ctx, guild_id, user, rule.punishment.action(), &why, rule.duration);
    let (Ok(text) | Err(text)) = apply_punishment(ctx, data, guild_id, user, &rule, count, notice).await?;
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(warn_count: i32, punishment: Punishment, window_secs: Option<u64>) -> PunishmentRule {
        PunishmentRule { warn_count, punishment, duration: None, window: window_secs.map(Duration::from_secs) }
    }

    /// Her uyarı 1 puan.
    fn ones(times: &[i64]) -> Vec<(i64, i32)> {
        times.iter().map(|t| (*t, 1)).collect()
    }

    #[test]
    fn rule_fires_exactly_at_its_threshold() {
        let now = 10_000;
        let times = ones(&[9_990, 9_000, 100]);
        let due = due_rule(vec![rule(3, Punishment::Kick, None), rule(5, Punishment::Ban, None)], &times, now, 1);
        assert!(matches!(due, Some((r, 3)) if r.punishment == Punishment::Kick));
        // Dördüncü uyarıda 3'lük kural yeniden tetiklenmez.
        assert!(due_rule(vec![rule(3, Punishment::Kick, None)], &ones(&[1, 2, 3, 4]), now, 1).is_none());
    }

    #[test]
    fn window_counts_only_recent_warnings() {
        let now = 10_000;
        let times = ones(&[9_990, 9_500, 100]);
        // Son 1 saatte 2 uyarı var: pencereli 2'lik kural tetiklenir, pencereli 3'lük tetiklenmez.
        assert!(due_rule(vec![rule(2, Punishment::Timeout, Some(3600))], &times, now, 1).is_some());
        assert!(due_rule(vec![rule(3, Punishment::Timeout, Some(3600))], &times, now, 1).is_none());
        // Aynı anda iki kural tutarsa ağır olan (eşiği yüksek) uygulanır.
        let both = due_rule(vec![rule(2, Punishment::Timeout, Some(3600)), rule(3, Punishment::Ban, None)], &times, now, 1);
        assert!(matches!(both, Some((r, 3)) if r.punishment == Punishment::Ban));
    }

    #[test]
    fn heavy_warning_can_jump_past_a_threshold() {
        let now = 10_000;
        let rules = || vec![rule(3, Punishment::Timeout, None), rule(5, Punishment::Kick, None)];
        // 2 puan vardı, 3 puanlık uyarı geldi (toplam 5): iki eşik birden geçildi, ağır olan seçilir.
        let warnings = [(9_990, 3), (9_000, 1), (8_000, 1)];
        assert!(matches!(due_rule(rules(), &warnings, now, 3), Some((r, 5)) if r.punishment == Punishment::Kick));
        // Sonraki 1 puanlık uyarı (toplam 6) geçilmiş eşikleri yeniden tetiklemez.
        let later = [(9_995, 1), (9_990, 3), (9_000, 1), (8_000, 1)];
        assert!(due_rule(rules(), &later, now, 1).is_none());
    }

    /// `cargo test live_simultaneous_warnings -- --ignored` (önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_simultaneous_warnings_punish_once() -> anyhow::Result<()> {
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 4 }).await?;
        let (guild, moderator) = (GuildId::new(9501), UserId::new(1));
        let clean = || async {
            for sql in ["DELETE FROM mod_cases WHERE guild_id = 9501", "DELETE FROM warn_punishments WHERE guild_id = 9501", "DELETE FROM guild_settings WHERE guild_id = 9501"] {
                sqlx::query(sql).execute(&db).await?;
            }
            anyhow::Ok(())
        };
        clean().await?;
        super::super::set_punishment(&db, guild, &rule(3, Punishment::Timeout, None)).await?;
        // Hepsi kaydedildikten sonra bakılıyor: her uyarı öbürlerini de görür. Eşiği geçiren uyarı cezayı bir kez tetikler.
        for (user, points) in [(71, vec![3, 1]), (72, vec![1, 1, 1, 1]), (73, vec![1, 1])] {
            let user = UserId::new(user);
            let expected = usize::from(points.iter().sum::<i32>() >= 3);
            let new = |points| NewCase { action: ModAction::Warn, target: user, moderator, reason: Some("deneme"), duration: None, points };
            let cases = futures_util::future::try_join_all(points.into_iter().map(|p| record_case(&db, guild, new(p)))).await?;
            let mut fired = 0;
            for case in cases {
                fired += usize::from(due_punishment(&db, guild, user, case).await?.is_some());
            }
            assert_eq!(fired, expected, "{user}");
        }
        clean().await
    }
}
