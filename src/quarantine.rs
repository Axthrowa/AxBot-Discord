//! Karantina: üyenin rolleri saklanıp alınır, yalnızca karantina rolü verilir; kaldırılınca roller geri gelir.
//! Rol listesi `quarantines` tablosunda durur (bot yeniden başlasa da kaybolmaz).

use poise::serenity_prelude::{self as serenity, EditMember, GuildId, Member, RoleId};
use sqlx::PgPool;

use crate::db::snowflake;

/// Üyeyi karantinaya alır. Zaten karantinadaysa `Ok(false)`; kaydı olup karantina rolü olmayan üyede işlem tamamlanır.
/// Discord'un yönettiği roller (bot / Nitro takviye rolleri) alınamadığı için üyede kalır.
pub async fn apply(
    cache: &serenity::Cache,
    http: &serenity::Http,
    db: &PgPool,
    guild_id: GuildId,
    member: &Member,
    role: RoleId,
    reason: &str,
) -> anyhow::Result<bool> {
    let managed: Vec<RoleId> = match cache.guild(guild_id) {
        Some(guild) => member.roles.iter().filter(|r| guild.roles.get(r).is_some_and(|r| r.managed)).copied().collect(),
        None => Vec::new(),
    };
    let saved: Vec<i64> = member
        .roles
        .iter()
        .filter(|r| **r != role && !managed.contains(r))
        .map(|r| snowflake(r.get()))
        .collect::<Result<_, _>>()?;
    // Yeni kayıt mı, yarım kalmış (rolü verilememiş ya da elle alınmış) karantina mı? Bir dakikadan yeni kayıt
    // aynı anda çalışan başka bir karantinanındır.
    let fresh: Option<bool> = sqlx::query_scalar(
        "INSERT INTO quarantines (guild_id, user_id, roles, reason) VALUES ($1, $2, $3, $4)
         ON CONFLICT (guild_id, user_id) DO UPDATE
             SET roles = ARRAY(SELECT DISTINCT unnest(quarantines.roles || EXCLUDED.roles)), created_at = now()
             WHERE NOT $5 AND quarantines.created_at < now() - interval '1 minute'
         RETURNING (xmax = 0)",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(member.user.id.get())?)
    .bind(&saved)
    .bind(reason)
    .bind(member.roles.contains(&role))
    .fetch_optional(db)
    .await?;
    let Some(fresh) = fresh else {
        return Ok(false);
    };
    let mut roles = managed;
    roles.push(role);
    let edit = EditMember::new().roles(roles).audit_log_reason(reason);
    if let Err(e) = guild_id.edit_member(http, member.user.id, edit).await {
        // Discord reddettiyse roller değişmedi, kayıt da kalmamalı. Bağlantı koptuysa roller alınmış olabilir:
        // kayıt silinirse üyenin eski rolleri bir daha geri verilemez.
        if fresh && crate::net::refused(&e) {
            forget(db, guild_id, member.user.id).await?;
        }
        return Err(e.into());
    }
    Ok(true)
}

/// Karantina kalkınca geri verilecek roller; üye karantinada değilse `None`.
pub async fn saved_roles(db: &PgPool, guild_id: GuildId, user: serenity::UserId) -> anyhow::Result<Option<Vec<RoleId>>> {
    let saved: Option<Vec<i64>> = sqlx::query_scalar("SELECT roles FROM quarantines WHERE guild_id = $1 AND user_id = $2")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user.get())?)
        .fetch_optional(db)
        .await?;
    Ok(saved.map(|roles| roles.into_iter().filter_map(|r| u64::try_from(r).ok()).filter(|r| *r != 0).map(RoleId::new).collect()))
}

/// Karantinayı kaldırır ve saklanan rolleri geri verir (o arada silinmiş roller atlanır).
/// Üye karantinada değilse `Ok(false)`.
pub async fn release(
    cache: &serenity::Cache,
    http: &serenity::Http,
    db: &PgPool,
    guild_id: GuildId,
    member: &Member,
    role: Option<RoleId>,
    reason: &str,
) -> anyhow::Result<bool> {
    let Some(mut roles) = saved_roles(db, guild_id, member.user.id).await? else {
        return Ok(false);
    };
    let existing = |id: &RoleId| cache.guild(guild_id).is_none_or(|g| g.roles.contains_key(id));
    roles.retain(existing);
    // Karantina sırasında eklenen roller (karantina rolü hariç) korunur.
    let added: Vec<RoleId> = member.roles.iter().filter(|r| Some(**r) != role && !roles.contains(r)).copied().collect();
    roles.extend(added);
    guild_id.edit_member(http, member.user.id, EditMember::new().roles(roles).audit_log_reason(reason)).await?;
    forget(db, guild_id, member.user.id).await?;
    Ok(true)
}

/// Üyenin rolleri değişti: karantinadayken gelen roller (Doğrula düğmesi, tepki rolü, başka bot…) alınır ve karantina
/// kalkınca verilmek üzere saklanır; yoksa üye bu yolla karantinadan çıkardı. Karantina rolü varsa `true`.
pub async fn hold_roles(ctx: &serenity::Context, data: &crate::data::Data, guild_id: GuildId, user: serenity::UserId, roles: &[RoleId]) -> bool {
    let Ok(settings) = data.settings.get::<crate::automod::rules::ModSettings>(&data.db, guild_id).await else { return false };
    let Some(role) = settings.quarantine_role.filter(|r| *r != 0).map(RoleId::new).filter(|r| roles.contains(r)) else { return false };
    let extra: Vec<RoleId> = match ctx.cache.guild(guild_id) {
        Some(guild) => roles.iter().filter(|r| **r != role && guild.roles.get(r).is_some_and(|r| !r.managed)).copied().collect(),
        None => Vec::new(),
    };
    if extra.is_empty() {
        return true;
    }
    match keep(&data.db, guild_id, user, &extra).await {
        Ok(true) => {}
        // Rol elle verilmiş, karantina kaydı yok: dokunulmaz.
        Ok(false) => return true,
        Err(e) => {
            tracing::warn!(guild = %guild_id, user = %user, error = ?e, "Karantinadaki üyenin yeni rolleri saklanamadı");
            return true;
        }
    }
    for extra in extra {
        if let Err(e) = ctx.http.remove_member_role(guild_id, user, extra, Some("Karantinada: rol, karantina kalkınca verilir")).await {
            tracing::warn!(guild = %guild_id, user = %user, role = %extra, error = %e, "Karantinadaki üyenin yeni rolü alınamadı");
        }
    }
    true
}

/// Rolleri saklananlara ekler; üye karantinada değilse `false`.
async fn keep(db: &PgPool, guild_id: GuildId, user: serenity::UserId, roles: &[RoleId]) -> anyhow::Result<bool> {
    let roles: Vec<i64> = roles.iter().map(|r| snowflake(r.get())).collect::<Result<_, _>>()?;
    let done = sqlx::query("UPDATE quarantines SET roles = ARRAY(SELECT DISTINCT unnest(roles || $3)) WHERE guild_id = $1 AND user_id = $2")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user.get())?)
        .bind(roles)
        .execute(db)
        .await?;
    Ok(done.rows_affected() > 0)
}

async fn forget(db: &PgPool, guild_id: GuildId, user: serenity::UserId) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM quarantines WHERE guild_id = $1 AND user_id = $2")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user.get())?)
        .execute(db)
        .await?;
    Ok(())
}

/// Karantinadaki biri çıkıp geri girerse karantina rolü yeniden verilir (`members::on_join`). Karantinadaysa `true`.
pub async fn on_rejoin(http: &serenity::Http, data: &crate::data::Data, member: &Member) -> anyhow::Result<bool> {
    let found: Option<i32> = sqlx::query_scalar("SELECT 1 FROM quarantines WHERE guild_id = $1 AND user_id = $2")
        .bind(snowflake(member.guild_id.get())?)
        .bind(snowflake(member.user.id.get())?)
        .fetch_optional(&data.db)
        .await?;
    if found.is_none() {
        return Ok(false);
    }
    let settings = data.settings.get::<crate::automod::rules::ModSettings>(&data.db, member.guild_id).await?;
    if let Some(role) = settings.quarantine_role.filter(|r| *r != 0) {
        // Verilemezse yeniden denenir; üye bu arada yeni gelmiş gibi karşılanıp otomatik rol almaz.
        crate::members::give_or_retry(http, &data.scheduler, member.guild_id, member.user.id, &[RoleId::new(role)]).await;
    }
    Ok(true)
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// `cargo test live_quarantine_keeps_roles -- --ignored` (önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_quarantine_keeps_roles() -> anyhow::Result<()> {
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let (guild, role, cache) = (GuildId::new(1), RoleId::new(9), serenity::Cache::new());
        let member = |roles: &[&str]| {
            serde_json::from_value::<Member>(serde_json::json!({
                "guild_id": "1", "user": { "id": "51", "username": "deneme", "discriminator": "0", "avatar": null },
                "roles": roles, "joined_at": null, "deaf": false, "mute": false, "flags": 0
            }))
        };
        let saved = || async { sqlx::query_scalar::<_, Vec<i64>>("SELECT roles FROM quarantines WHERE guild_id = 1 AND user_id = 51").fetch_optional(&db).await };
        let down = crate::net::tests::fake_discord(None).await?;
        let forbidden = crate::net::tests::fake_discord(Some("403 Forbidden")).await?;
        let user = serenity::UserId::new(51);
        forget(&db, guild, user).await?;

        assert!(apply(&cache, &forbidden, &db, guild, &member(&["5", "6"])?, role, "deneme").await.is_err());
        assert_eq!(saved().await?, None, "Discord reddettiyse üye karantinada görünmez");
        assert!(apply(&cache, &down, &db, guild, &member(&["5", "6"])?, role, "deneme").await.is_err());
        assert_eq!(saved().await?, Some(vec![5, 6]), "bağlantı koptuysa eski roller unutulmaz");
        assert!(!apply(&cache, &down, &db, guild, &member(&["5"])?, role, "deneme").await?, "aynı anda ikinci karantina");

        // Yarım kalan karantina sonra tamamlanabilir, eski roller korunur.
        sqlx::query("UPDATE quarantines SET created_at = now() - interval '5 minutes' WHERE guild_id = 1 AND user_id = 51").execute(&db).await?;
        assert!(!apply(&cache, &down, &db, guild, &member(&["9"])?, role, "deneme").await?, "rolü olan zaten karantinada");
        assert!(apply(&cache, &forbidden, &db, guild, &member(&["7"])?, role, "deneme").await.is_err());
        let mut kept = saved().await?.unwrap_or_default();
        kept.sort_unstable();
        assert_eq!(kept, [5, 6, 7]);
        // Karantinadayken gelen rol de saklanır; karantinada olmayana dokunulmaz.
        assert!(keep(&db, guild, user, &[RoleId::new(7), RoleId::new(8)]).await?);
        let mut kept = saved().await?.unwrap_or_default();
        kept.sort_unstable();
        assert_eq!(kept, [5, 6, 7, 8]);
        let back = saved_roles(&db, guild, user).await?.unwrap_or_default();
        assert!([5, 6, 7, 8].iter().all(|r| back.contains(&RoleId::new(*r))), "{back:?}");
        forget(&db, guild, user).await?;
        assert!(saved_roles(&db, guild, user).await?.is_none());
        assert!(!keep(&db, guild, user, &[RoleId::new(8)]).await?);
        Ok(())
    }
}
