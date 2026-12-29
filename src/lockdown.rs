//! Sunucu kilidi: baskın sırasında bütün yazı kanallarında @everyone'ın mesaj
//! göndermesi tek seferde kapatılır; kilit açılınca her kanalın ÖNCEKİ izni aynen geri yüklenir.
//!
//! Hangi kanalın kilitlendiği ve eski izni Redis'te (`kilit:{sunucu}`) tutulur; zaten kapalı olan kanallara
//! dokunulmaz (kilit açılınca yanlışlıkla açılmasınlar). Tek kanal kilidi (`/kanal kilitle`) aynı işi
//! `kilit-kanal:{sunucu}` ile yapar.

use poise::serenity_prelude::{self as serenity, ChannelId, ChannelType, GuildId, PermissionOverwrite, PermissionOverwriteType, Permissions, UserId};
use redis::aio::ConnectionManager;
use tracing::warn;

/// Kilitte kapatılan izinler (tek kanal kilidiyle aynı).
pub fn send_permissions() -> Permissions {
    Permissions::SEND_MESSAGES | Permissions::SEND_MESSAGES_IN_THREADS | Permissions::CREATE_PUBLIC_THREADS | Permissions::CREATE_PRIVATE_THREADS
}

fn key(guild_id: GuildId) -> String {
    format!("kilit:{guild_id}")
}

fn single_key(guild_id: GuildId) -> String {
    format!("kilit-kanal:{guild_id}")
}

fn overwrite_of(overwrites: &[PermissionOverwrite], kind: PermissionOverwriteType) -> Option<(Permissions, Permissions)> {
    overwrites.iter().find(|o| o.kind == kind).map(|o| (o.allow, o.deny))
}

/// Üyeler bu kanala zaten yazamıyor mu (duyuru, kurallar ya da önceden kilitli)?
fn is_closed(overwrites: &[PermissionOverwrite], guild_id: GuildId) -> bool {
    overwrite_of(overwrites, PermissionOverwriteType::Role(guild_id.everyone_role())).is_some_and(|(_, deny)| deny.contains(Permissions::SEND_MESSAGES))
}

/// Kanalı yazmaya kapatır. Eski izin kapatmadan ÖNCE `key`e yazılır: işlem yarıda kalsa da kilit açılınca geri yüklenir.
async fn close(http: &serenity::Http, redis: &ConnectionManager, key: &str, guild_id: GuildId, bot: UserId, channel: ChannelId, overwrites: &[PermissionOverwrite]) -> anyhow::Result<()> {
    let everyone = PermissionOverwriteType::Role(guild_id.everyone_role());
    let previous = overwrite_of(overwrites, everyone);
    let mut conn = redis.clone();
    let _: () = redis::cmd("HSET").arg(key).arg(channel.get()).arg(encode(previous)).query_async(&mut conn).await?;
    let (allow, deny) = previous.unwrap_or_default();
    let locked = PermissionOverwrite { allow: allow - send_permissions(), deny: deny | send_permissions(), kind: everyone };
    if let Err(e) = channel.create_permission(http, locked).await {
        // Ağ hatasında kanal kapanmış olabilir: kayıt durur, kilit açılınca eski izin yazılır.
        if crate::net::refused(&e) {
            let _: () = redis::cmd("HDEL").arg(key).arg(channel.get()).query_async(&mut conn).await?;
        }
        return Err(e.into());
    }
    // Bot kilitli kanalda da yazabilsin (duyuru, moderasyon); öbür izinleri korunur.
    let bot = PermissionOverwriteType::Member(bot);
    let needed = Permissions::SEND_MESSAGES | Permissions::VIEW_CHANNEL;
    let (allow, deny) = overwrite_of(overwrites, bot).unwrap_or_default();
    let _ = channel.create_permission(http, PermissionOverwrite { allow: allow | needed, deny: deny - needed, kind: bot }).await;
    Ok(())
}

/// Kanalın kilitten önceki iznini geri yükler ve kaydını siler.
async fn open(http: &serenity::Http, redis: &ConnectionManager, key: &str, guild_id: GuildId, channel: ChannelId, raw: &str) -> anyhow::Result<()> {
    let everyone = PermissionOverwriteType::Role(guild_id.everyone_role());
    let result = match decode(raw) {
        Some(Some((allow, deny))) => channel.create_permission(http, PermissionOverwrite { allow, deny, kind: everyone }).await,
        Some(None) => channel.delete_permission(http, everyone).await,
        None => Ok(()),
    };
    match result {
        // Kanal ya da izin silinmişse geri yüklenecek bir şey yok.
        Err(e) if !["Unknown Channel", "Unknown Overwrite"].iter().any(|m| e.to_string().contains(m)) => return Err(e.into()),
        _ => {}
    }
    let _: () = redis::cmd("HDEL").arg(key).arg(channel.get()).query_async(&mut redis.clone()).await?;
    Ok(())
}

fn overwrites(ctx: &serenity::Context, guild_id: GuildId, channel: ChannelId) -> anyhow::Result<Vec<PermissionOverwrite>> {
    // Bilinmeyen kanal "izni yok" sayılırsa kilit açılınca gerçek izinleri silinirdi.
    let found = ctx.cache.guild(guild_id).and_then(|g| g.channels.get(&channel).map(|c| c.permission_overwrites.clone()));
    found.ok_or_else(|| anyhow::anyhow!("kanal bulunamadı (alt başlıklar kilitlenemez)"))
}

/// Tek kanalı kilitler. Kanal zaten yazmaya kapalıysa `false`.
pub async fn lock_one(ctx: &serenity::Context, redis: &ConnectionManager, guild_id: GuildId, channel: ChannelId) -> anyhow::Result<bool> {
    let current = overwrites(ctx, guild_id, channel)?;
    if is_closed(&current, guild_id) {
        return Ok(false);
    }
    let bot = ctx.cache.current_user().id;
    close(&ctx.http, redis, &single_key(guild_id), guild_id, bot, channel, &current).await?;
    Ok(true)
}

/// Tek kanalın kilidini açar: botun kilitlediği kanal eski iznine döner, elle kapatılmış kanalda yalnız yazma yasağı kalkar.
pub async fn unlock_one(ctx: &serenity::Context, redis: &ConnectionManager, guild_id: GuildId, channel: ChannelId) -> anyhow::Result<()> {
    for key in [key(guild_id), single_key(guild_id)] {
        let saved: Option<String> = redis::cmd("HGET").arg(&key).arg(channel.get()).query_async(&mut redis.clone()).await?;
        if let Some(raw) = saved {
            return open(&ctx.http, redis, &key, guild_id, channel, &raw).await;
        }
    }
    let everyone = PermissionOverwriteType::Role(guild_id.everyone_role());
    let (allow, deny) = overwrite_of(&overwrites(ctx, guild_id, channel)?, everyone).unwrap_or_default();
    channel.create_permission(&ctx.http, PermissionOverwrite { allow, deny: deny - send_permissions(), kind: everyone }).await?;
    Ok(())
}

/// Kanalın eski @everyone izni: `"-"` = hiç yoktu, yoksa `"izin:yasak"` bitleri.
fn encode(previous: Option<(Permissions, Permissions)>) -> String {
    previous.map_or_else(|| "-".to_owned(), |(allow, deny)| format!("{}:{}", allow.bits(), deny.bits()))
}

fn decode(raw: &str) -> Option<Option<(Permissions, Permissions)>> {
    if raw == "-" {
        return Some(None);
    }
    let (allow, deny) = raw.split_once(':')?;
    Some(Some((Permissions::from_bits_truncate(allow.parse().ok()?), Permissions::from_bits_truncate(deny.parse().ok()?))))
}

pub async fn is_locked(redis: &ConnectionManager, guild_id: GuildId) -> bool {
    let mut conn = redis.clone();
    redis::cmd("EXISTS").arg(key(guild_id)).query_async::<bool>(&mut conn).await.unwrap_or(false)
}

/// Bütün yazı kanallarını kilitler. (kilitlenen, atlanan, başarısız) sayıları.
/// `exempt`: dokunulmayacak kanallar (panelde "acil kilit istisnaları").
pub async fn lock_all(ctx: &serenity::Context, redis: &ConnectionManager, guild_id: GuildId, reason: &str, exempt: &[u64]) -> anyhow::Result<(usize, usize, usize)> {
    let bot = ctx.cache.current_user().id;
    // Önbellek kilidi `await`'ten önce bırakılır.
    let channels: Vec<(ChannelId, Vec<PermissionOverwrite>)> = ctx
        .cache
        .guild(guild_id)
        .map(|g| {
            g.channels
                .values()
                .filter(|c| matches!(c.kind, ChannelType::Text | ChannelType::News | ChannelType::Forum) && !exempt.contains(&c.id.get()))
                .map(|c| (c.id, c.permission_overwrites.clone()))
                .collect()
        })
        .unwrap_or_default();
    let (mut locked, mut skipped, mut failed) = (0, 0, 0);
    for (channel, current) in channels {
        // Zaten yazılamayan kanallar (duyuru, kurallar…) olduğu gibi kalır.
        if is_closed(&current, guild_id) {
            skipped += 1;
            continue;
        }
        match close(&ctx.http, redis, &key(guild_id), guild_id, bot, channel, &current).await {
            Ok(()) => locked += 1,
            Err(e) => {
                failed += 1;
                warn!(guild = %guild_id, channel = %channel, error = %e, reason, "Sunucu kilidi: kanal kilitlenemedi");
            }
        }
    }
    Ok((locked, skipped, failed))
}

/// Kilidi açar: kilitlenen kanalların eski izinleri geri yüklenir. (açılan, başarısız) sayıları.
pub async fn unlock_all(ctx: &serenity::Context, redis: &ConnectionManager, guild_id: GuildId) -> anyhow::Result<(usize, usize)> {
    let key = key(guild_id);
    let saved: Vec<(u64, String)> = redis::cmd("HGETALL").arg(&key).query_async(&mut redis.clone()).await?;
    let (mut opened, mut failed) = (0, 0);
    for (channel, raw) in saved.into_iter().filter(|(channel, _)| *channel != 0) {
        // Açılan kanalın kaydı hemen silinir; açılamayanlar için komut yeniden kullanılabilir.
        match open(&ctx.http, redis, &key, guild_id, ChannelId::new(channel), &raw).await {
            Ok(()) => opened += 1,
            Err(e) => {
                failed += 1;
                warn!(guild = %guild_id, channel, error = %e, "Sunucu kilidi: kanal açılamadı");
            }
        }
    }
    Ok((opened, failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_permissions_round_trip() {
        assert_eq!(decode(&encode(None)), Some(None));
        let perms = (Permissions::VIEW_CHANNEL, Permissions::ATTACH_FILES);
        assert_eq!(decode(&encode(Some(perms))), Some(Some(perms)));
        assert_eq!(decode("bozuk"), None);
    }

    /// `cargo test live_lock_remembers_permissions -- --ignored` (`REDIS_URL` gerekir; yalnız kendi deneme anahtarını yazar ve siler).
    #[tokio::test]
    #[ignore = "gerçek Redis gerekir"]
    async fn live_lock_remembers_permissions() -> anyhow::Result<()> {
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let (key, guild, bot, channel) = ("kilit-deneme:1", GuildId::new(1), UserId::new(2), ChannelId::new(3));
        let saved = || async { redis::cmd("HGET").arg(key).arg(3).query_async::<Option<String>>(&mut redis.clone()).await };
        let ok = crate::net::tests::fake_discord(Some("200 OK")).await?;
        let down = crate::net::tests::fake_discord(None).await?;
        let forbidden = crate::net::tests::fake_discord(Some("403 Forbidden")).await?;
        let before = [PermissionOverwrite { allow: Permissions::SEND_MESSAGES, deny: Permissions::CREATE_PUBLIC_THREADS, kind: PermissionOverwriteType::Role(guild.everyone_role()) }];
        let raw = encode(Some((before[0].allow, before[0].deny)));
        assert!(!is_closed(&before, guild));

        // Yetki yoksa kanal kapanmamıştır, kayıt kalmaz.
        assert!(close(&forbidden, &redis, key, guild, bot, channel, &before).await.is_err());
        assert_eq!(saved().await?, None);
        // Bağlantı koptuysa kanal kapanmış olabilir: eski izin unutulmaz.
        assert!(close(&down, &redis, key, guild, bot, channel, &before).await.is_err());
        assert_eq!(saved().await?.as_ref(), Some(&raw));
        close(&ok, &redis, key, guild, bot, channel, &before).await?;
        assert_eq!(saved().await?.as_ref(), Some(&raw));

        assert!(open(&down, &redis, key, guild, channel, &raw).await.is_err());
        assert!(saved().await?.is_some(), "açılamayan kanal yeniden denenebilir");
        open(&ok, &redis, key, guild, channel, &raw).await?;
        assert_eq!(saved().await?, None);
        Ok(())
    }
}
