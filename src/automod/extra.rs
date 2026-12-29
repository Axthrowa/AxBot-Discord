//! G9 moderasyon kuralları: tuzak kanal, kanallar arası spam, ek sınırı, özel regex kalıpları,
//! kelime içi yasaklı parçalar ve resim kara listesi.

use std::collections::VecDeque;
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{self as serenity, Attachment, ChannelId, GuildId, Mentionable, UserId};
use regex::{RegexSet, RegexSetBuilder};
use sha2::{Digest as _, Sha256};
use tracing::{debug, info, warn};

use super::rules::{BlockedImage, HoneypotAction, ModSettings};
use super::Candidate;
use crate::data::Data;

/// Üye başına tutulan son mesaj özetleri (kanallar arası spam için; panelde seçilebilen en büyük kanal sayısından, 10'dan büyük olmalı).
const RECENT_PER_MEMBER: usize = 20;
/// Tuzak / kalkan cezasından sonra aynı üyenin yoldaki mesajlarının yeniden cezalandırılmadığı süre.
const PUNISH_ONCE: Duration = Duration::from_secs(30);
/// İndirilip özeti alınacak en büyük resim.
pub const MAX_IMAGE_BYTES: u32 = 8 * 1024 * 1024;
/// Özel regex kalıbının derlenmiş en büyük boyutu (aşırı büyük / yavaş kalıpları reddeder).
const REGEX_SIZE_LIMIT: usize = 1 << 20;

type Recent = VecDeque<(u64, ChannelId, Instant)>;
static RECENT: LazyLock<DashMap<(GuildId, UserId), Recent>> = LazyLock::new(DashMap::new);
/// Sunucu başına derlenmiş kalıplar: (kalıpların özeti, derleme sonucu).
type Compiled = (u64, Option<Arc<RegexSet>>);
static REGEXES: LazyLock<DashMap<GuildId, Compiled>> = LazyLock::new(DashMap::new);

static PUNISHED: LazyLock<DashMap<(GuildId, UserId), Instant>> = LazyLock::new(DashMap::new);

/// Üyeye tuzak / kalkan cezası son 30 saniyede uygulandı mı?
pub fn recently_punished(guild: GuildId, user: UserId) -> bool {
    PUNISHED.get(&(guild, user)).is_some_and(|at| at.elapsed() < PUNISH_ONCE)
}

/// Cezayı üstlenir. `false`: aynı anda gelen başka mesajı için zaten uygulanıyor (ikinci atma "uygulanamadı" diye bildirilirdi).
pub fn claim_punishment(guild: GuildId, user: UserId) -> bool {
    if PUNISHED.len() > 1_000 {
        PUNISHED.retain(|_, at| at.elapsed() < PUNISH_ONCE);
    }
    let mut first = false;
    let mut at = PUNISHED.entry((guild, user)).or_insert_with(|| {
        first = true;
        Instant::now()
    });
    if at.elapsed() >= PUNISH_ONCE {
        *at = Instant::now();
        first = true;
    }
    first
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    super::filter::normalize(text.trim()).hash(&mut hasher);
    hasher.finish()
}

/// Aynı metin son `secs` saniyede en az `limit` farklı kanala gönderildi mi? (Bu mesaj da kaydedilir.)
pub fn cross_channel(guild: GuildId, user: UserId, channel: ChannelId, content: &str, limit: u16, secs: u16) -> bool {
    if content.trim().chars().count() < 4 {
        return false;
    }
    if RECENT.len() > 20_000 {
        RECENT.retain(|_, list| list.back().is_some_and(|(_, _, at)| at.elapsed() < Duration::from_secs(300)));
    }
    let hash = text_hash(content);
    let window = Duration::from_secs(u64::from(secs.max(1)));
    let mut list = RECENT.entry((guild, user)).or_default();
    list.retain(|(_, _, at)| at.elapsed() < window);
    list.push_back((hash, channel, Instant::now()));
    while list.len() > RECENT_PER_MEMBER {
        list.pop_front();
    }
    let mut channels: Vec<ChannelId> = list.iter().filter(|(h, _, _)| *h == hash).map(|(_, c, _)| *c).collect();
    channels.sort_unstable();
    channels.dedup();
    channels.len() >= usize::from(limit.max(2))
}

/// Kalıpları derler; geçersiz ya da çok büyük kalıp hatadır (panel kaydederken de kullanır).
pub fn compile(patterns: &[String]) -> Result<Option<RegexSet>, regex::Error> {
    if patterns.is_empty() {
        return Ok(None);
    }
    RegexSetBuilder::new(patterns).case_insensitive(true).size_limit(REGEX_SIZE_LIMIT).dfa_size_limit(REGEX_SIZE_LIMIT).build().map(Some)
}

/// Mesaj özel kalıplardan biriyle eşleşiyor mu? Derleme sunucu başına önbellekte tutulur.
pub fn regex_hit(guild: GuildId, patterns: &[String], content: &str) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    patterns.hash(&mut hasher);
    let key = hasher.finish();
    let cached = REGEXES.get(&guild).filter(|entry| entry.0 == key).map(|entry| entry.1.clone());
    let set = match cached {
        Some(set) => set,
        None => {
            let set = match compile(patterns) {
                Ok(set) => set.map(Arc::new),
                Err(e) => {
                    warn!(guild = %guild, error = %e, "Özel regex kalıpları derlenemedi");
                    None
                }
            };
            REGEXES.insert(guild, (key, set.clone()));
            set
        }
    };
    set.is_some_and(|set| set.is_match(content))
}

/// Kelime içinde de aranan yasaklı parçalar (küçük harf, Türkçe ve leet düzeltmeli).
pub fn substring_hit(words: &[String], content: &str) -> bool {
    if words.is_empty() {
        return false;
    }
    let text = super::filter::normalize(content);
    words.iter().map(|w| super::filter::normalize(w.trim())).any(|w| !w.is_empty() && text.contains(&w))
}

/// Tek mesajda sınırdan çok ek var mı?
pub fn too_many_attachments(attachments: &[Attachment], limit: u16) -> bool {
    limit > 0 && attachments.len() > usize::from(limit)
}

async fn sha256_of(client: &reqwest::Client, url: &str) -> anyhow::Result<String> {
    let response = client.get(url).timeout(Duration::from_secs(10)).send().await?.error_for_status()?;
    if response.content_length().is_some_and(|len| len > u64::from(MAX_IMAGE_BYTES)) {
        anyhow::bail!("resim çok büyük");
    }
    let bytes = response.bytes().await?;
    if bytes.len() > MAX_IMAGE_BYTES as usize {
        anyhow::bail!("resim çok büyük");
    }
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

fn is_image(attachment: &Attachment) -> bool {
    attachment.content_type.as_deref().is_some_and(|t| t.starts_with("image/"))
}

/// Kara liste kaydı için ekin özeti.
pub async fn image_entry(client: &reqwest::Client, attachment: &Attachment) -> anyhow::Result<BlockedImage> {
    if !is_image(attachment) {
        anyhow::bail!("ek resim değil");
    }
    if attachment.size > MAX_IMAGE_BYTES {
        anyhow::bail!("resim çok büyük");
    }
    Ok(BlockedImage {
        size: attachment.size,
        content_type: attachment.content_type.clone().unwrap_or_default(),
        hash: sha256_of(client, &attachment.url).await?,
        name: attachment.filename.chars().take(80).collect(),
    })
}

/// Eklerden biri kara listede mi? Önce boyut + içerik türüyle elenir; yalnız eşleşen ek indirilir.
pub async fn blocked_image(client: &reqwest::Client, list: &[BlockedImage], attachments: &[Attachment]) -> bool {
    for attachment in attachments.iter().filter(|a| is_image(a)) {
        let kind = attachment.content_type.as_deref().unwrap_or_default();
        if !list.iter().any(|b| b.size == attachment.size && b.content_type == kind) {
            continue;
        }
        match sha256_of(client, &attachment.url).await {
            Ok(hash) if list.iter().any(|b| b.hash == hash) => return true,
            Ok(_) => {}
            Err(e) => debug!(error = %e, "Kara liste için resim indirilemedi"),
        }
    }
    false
}

/// Tuzak kanala yazan üye: mesaj silinir, ayarlanan ceza uygulanır, vaka kaydı ve log tutulur.
/// Kanal tuzak değilse `false`.
pub async fn honeypot(ctx: &serenity::Context, data: &Data, msg: &Candidate<'_>, settings: &ModSettings) -> bool {
    if msg.is_edit || !settings.honeypot_channels.contains(&msg.channel_id.get()) {
        return false;
    }
    let (guild_id, user) = (msg.guild_id, msg.author.id);
    let reason = "Tuzak kanala yazdı (ele geçirilmiş hesap ya da bot şüphesi)";
    let first = claim_punishment(guild_id, user);
    let deleted = super::remove(&ctx.http, &data.automod, msg.channel_id, msg.message_id, Some(reason)).await;
    if !first {
        return true;
    }
    let action = settings.honeypot_action;
    let outcome = punish(ctx, data, msg, settings, action, reason, "yalnız botları yakalamak için açılmış bir kanala yazdın").await;
    info!(guild = %guild_id, user = %user, action = action.code(), "Tuzak kanal tetiklendi");
    data.modlog
        .automod(
            &ctx.http,
            &data.db,
            guild_id,
            crate::modlog::AutoModLog { channel_id: msg.channel_id, author: msg.author, reason: "tuzak kanal", content: msg.content, deleted },
        )
        .await;
    crate::eventlog::alert(ctx, data, guild_id, "🪤 Tuzak kanal", format!("{} {} kanalına yazdı; {outcome}.", user.mention(), msg.channel_id.mention())).await;
    true
}

/// Üyeye önce özelden haber verir (yalnız silmede vermez), cezayı uygular ve vaka kaydı açar.
/// Kayıtta gösterilecek sonucu döner. `why`: DM'de "… sunucusunda {why}; bu yüzden …" cümlesine girer.
pub async fn punish(ctx: &serenity::Context, data: &Data, msg: &Candidate<'_>, settings: &ModSettings, action: HoneypotAction, reason: &str, why: &str) -> String {
    let (guild_id, user) = (msg.guild_id, msg.author.id);
    let guild_name = ctx.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    // Karantina rolü seçilmemişse üye atılır (tuzak boşa çıkmasın).
    let role = settings.quarantine_role.filter(|r| *r != 0).map(serenity::RoleId::new);
    let action = if action == HoneypotAction::Quarantine && role.is_none() { HoneypotAction::Kick } else { action };
    let mut notice = None;
    if action != HoneypotAction::Delete {
        let dm = format!(
            "🛡️ **{guild_name}** sunucusunda {why}; bu yüzden {}. \
             Hesabın ele geçirildiyse şifreni değiştir, iki adımlı doğrulamayı aç ve tanımadığın oturumları kapat.",
            match action {
                HoneypotAction::Ban => "sunucudan yasaklandın",
                HoneypotAction::Quarantine => "karantinaya alındın",
                _ => "sunucudan çıkarıldın",
            }
        );
        notice = msg
            .author
            .direct_message(ctx, serenity::CreateMessage::new().content(dm))
            .await
            .inspect_err(|e| debug!(user = %user, error = %e, "Ceza DM'i gönderilemedi"))
            .ok();
    }
    let applied = match (action, role) {
        (HoneypotAction::Quarantine, Some(role)) => quarantine(ctx, data, guild_id, user, role, reason).await,
        (HoneypotAction::Kick | HoneypotAction::Quarantine, _) => crate::net::twice(|| guild_id.kick_with_reason(&ctx.http, user, reason)).await.map(|()| Some(crate::moderation::ModAction::Kick)).map_err(anyhow::Error::from),
        (HoneypotAction::Ban, _) => {
            // Üyenin eski süreli yasağının bitişi bu yasağı kaldırmasın.
            let ban = crate::net::twice(|| guild_id.ban_with_reason(&ctx.http, user, 1, reason));
            data.scheduler.ban_until(guild_id, user, None, ban).await.and_then(|done| Ok(done.map(|()| Some(crate::moderation::ModAction::Ban))?))
        }
        (HoneypotAction::Delete, _) => Ok(None),
    };
    let case = match applied {
        Ok(case) => case,
        Err(e) => {
            warn!(guild = %guild_id, user = %user, error = %e, "Otomatik ceza uygulanamadı");
            if let Some(e) = e.downcast_ref::<serenity::Error>() {
                crate::moderation::take_back(&ctx.http, notice, e).await;
            }
            return format!("⚠️ **{}** UYGULANAMADI (botun izinleri ve rol sırası kontrol edilmeli), elle müdahale edin", action.label());
        }
    };
    if let Some(action) = case {
        let moderator = ctx.cache.current_user().id;
        let new = crate::moderation::NewCase { action, target: user, moderator, reason: Some(reason), duration: None, points: 1 };
        crate::moderation::record_applied(&data.db, guild_id, new).await;
    }
    format!("uygulanan: **{}**", action.label())
}

async fn quarantine(
    ctx: &serenity::Context,
    data: &Data,
    guild_id: GuildId,
    user: UserId,
    role: serenity::RoleId,
    reason: &str,
) -> anyhow::Result<Option<crate::moderation::ModAction>> {
    let member = crate::net::twice(|| guild_id.member(ctx, user)).await?;
    let applied = crate::quarantine::apply(&ctx.cache, &ctx.http, &data.db, guild_id, &member, role, reason).await?;
    // Zaten karantinadaysa yeni vaka açılmaz.
    Ok(applied.then_some(crate::moderation::ModAction::Quarantine))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punishment_is_claimed_once() {
        let (g, u) = (GuildId::new(78), UserId::new(1));
        assert!(!recently_punished(g, u));
        assert!(claim_punishment(g, u));
        assert!(!claim_punishment(g, u), "aynı anda gelen ikinci mesaj");
        assert!(recently_punished(g, u));
        assert!(claim_punishment(g, UserId::new(2)));
    }

    #[test]
    fn cross_channel_needs_distinct_channels() {
        let (g, u) = (GuildId::new(77), UserId::new(1));
        assert!(!cross_channel(g, u, ChannelId::new(1), "ücretsiz nitro burada", 3, 30));
        assert!(!cross_channel(g, u, ChannelId::new(1), "ücretsiz nitro burada", 3, 30));
        assert!(!cross_channel(g, u, ChannelId::new(2), "Ücretsiz NITRO burada", 3, 30));
        assert!(cross_channel(g, u, ChannelId::new(3), "ücretsiz nitro burada", 3, 30));
        // Kısa mesajlar (selam, gg) sayılmaz.
        let other = UserId::new(2);
        for c in 1..=4 {
            assert!(!cross_channel(g, other, ChannelId::new(c), "gg", 2, 30));
        }
    }

    #[test]
    fn regex_and_substring_filters() {
        let g = GuildId::new(78);
        let patterns = vec![r"free\s*nitro".to_owned(), r"\bsteam(community)?\.ru\b".to_owned()];
        assert!(regex_hit(g, &patterns, "FREE   Nitro here"));
        assert!(regex_hit(g, &patterns, "git steamcommunity.ru"));
        assert!(!regex_hit(g, &patterns, "nitro boost aldım"));
        assert!(compile(&["(".to_owned()]).is_err());
        assert!(compile(&[]).is_ok_and(|s| s.is_none()));
        // Bozuk kalıp kaydedilmiş olsa bile mesaj işlenir, kimse cezalandırılmaz.
        assert!(!regex_hit(GuildId::new(79), &["(".to_owned()], "("));

        let words = vec!["salak".to_owned()];
        assert!(substring_hit(&words, "tamamen SALAKça bir fikir"));
        assert!(!substring_hit(&words, "salata"));
        assert!(!substring_hit(&[], "salak"));
    }
}
