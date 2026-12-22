//! Ele geçirilmiş hesap kalkanı.
//!
//! Çalınan hesaplar çoğunlukla aynı şeyi yapar: birkaç saniyede her kanala aynı ekran görüntülerini
//! (kripto kumarhanesi "çekim" görüntüsü, sahte çekiliş) ya da müstehcen resimleri atar. Bu dosya üç
//! işarete bakar; biri görülünce mesaj (ve kaydı tutulan kopyaları) silinir, üyeye panelde seçilen
//! ceza (varsayılan karantina; rol seçilmemişse atma) uygulanır.
//!
//! 1. Discord'un **müstehcen** diye işaretlediği medya, yaş sınırlı olmayan kanalda.
//! 2. **Yayılan resimler**: aynı ek kümesi 2 dakikada `hijack_channels` farklı kanala gönderildi.
//! 3. **Dolandırıcı ekran görüntüsü**: en az 2 resim + dolandırıcı ifadesi ("promo code", "withdraw", `@everyone`…).

use std::collections::VecDeque;
use std::hash::{Hash as _, Hasher as _};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, Mentionable as _, MessageId, UserId};
use tracing::info;

use super::extra::{claim_punishment, punish, recently_punished};
use super::rules::{scan, ModSettings};
use super::Candidate;
use crate::data::Data;

/// Yayılan resimlerin bakıldığı süre.
const SPREAD_WINDOW: Duration = Duration::from_secs(120);
/// Üye başına tutulan son resimli mesaj sayısı (panelde seçilebilen en büyük kanal sayısından, 10'dan büyük olmalı).
const RECENT_PER_MEMBER: usize = 20;

/// Resim ve ekran görüntüsü dolandırıcılığında geçen ifadeler (küçük harf). Tek başına yetmez; en az 2 resimle birlikte aranır
/// (tek resimle "@everyone bakın" yazan sıradan üye yakalanmasın).
const SCAM_WORDS: &[&str] = &[
    "@everyone",
    "@here",
    "promo code",
    "promocode",
    "bonus code",
    "promosyon kodu",
    "bonus kodu",
    "withdraw",
    "çekim yaptım",
    "casino",
    "kumarhane",
    "free nitro",
    "bedava nitro",
    "airdrop",
    "onlyfans",
    "nudes",
    "18+",
    "+18",
    "check my bio",
    "bio'ma bak",
];

type Recent = VecDeque<(u64, ChannelId, MessageId, Instant)>;
static RECENT: LazyLock<DashMap<(GuildId, UserId), Recent>> = LazyLock::new(DashMap::new);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
    ExplicitMedia,
    SpreadImages,
    ScamScreenshots,
}

impl Sign {
    pub fn reason(self) -> &'static str {
        match self {
            Self::ExplicitMedia => "müstehcen medya paylaştı (ele geçirilmiş hesap şüphesi)",
            Self::SpreadImages => "aynı resimleri kısa sürede birçok kanala gönderdi (ele geçirilmiş hesap)",
            Self::ScamScreenshots => "dolandırıcılık ekran görüntüsü paylaştı (ele geçirilmiş hesap)",
        }
    }
}

/// Ek kümesinin parmak izi: boyut + içerik türü (aynı resimler her kanala aynı boyutla gider). Resim yoksa `None`.
fn print(attachments: &[serenity::Attachment]) -> Option<u64> {
    let mut parts: Vec<(u32, &str)> = attachments
        .iter()
        .filter(|a| a.content_type.as_deref().is_some_and(|t| t.starts_with("image/") || t.starts_with("video/")))
        .map(|a| (a.size, a.content_type.as_deref().unwrap_or_default()))
        .collect();
    if parts.is_empty() {
        return None;
    }
    parts.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut hasher);
    Some(hasher.finish())
}

/// Aynı parmak izi son 2 dakikada en az `limit` farklı kanala gönderildi mi? (Bu mesaj da kaydedilir.)
/// Evetse o kopyaların (kanal, mesaj) listesini döner.
fn spread(guild: GuildId, user: UserId, channel: ChannelId, message: MessageId, print: u64, limit: u16) -> Option<Vec<(ChannelId, MessageId)>> {
    if RECENT.len() > 20_000 {
        RECENT.retain(|_, list| list.back().is_some_and(|(.., at)| at.elapsed() < SPREAD_WINDOW));
    }
    let mut list = RECENT.entry((guild, user)).or_default();
    list.retain(|(.., at)| at.elapsed() < SPREAD_WINDOW);
    list.push_back((print, channel, message, Instant::now()));
    while list.len() > RECENT_PER_MEMBER {
        list.pop_front();
    }
    let copies: Vec<(ChannelId, MessageId)> = list.iter().filter(|(p, ..)| *p == print).map(|(_, c, m, _)| (*c, *m)).collect();
    let mut channels: Vec<ChannelId> = copies.iter().map(|(c, _)| *c).collect();
    channels.sort_unstable();
    channels.dedup();
    (channels.len() >= usize::from(limit.max(2))).then_some(copies)
}

/// Mesaj dolandırıcı ekran görüntüsü paylaşımına benziyor mu?
fn scam_screenshots(images: usize, content: &str) -> bool {
    if images < 2 {
        return false;
    }
    let text = content.to_lowercase();
    SCAM_WORDS.iter().any(|w| text.contains(w))
}

/// İşaret varsa (işaret, silinecek diğer kopyalar).
fn detect(msg: &Candidate<'_>, settings: &ModSettings, nsfw_channel: bool) -> Option<(Sign, Vec<(ChannelId, MessageId)>)> {
    // Kendine zarar içerikli medya hiçbir zaman cezalandırılmaz (işaretli medya kuralı ele alır).
    if msg.media.scan & scan::SELF_HARM == 0 && msg.media.scan & scan::EXPLICIT != 0 && !nsfw_channel {
        return Some((Sign::ExplicitMedia, Vec::new()));
    }
    if !msg.is_edit {
        if let Some(copies) = print(msg.attachments).and_then(|p| spread(msg.guild_id, msg.author.id, msg.channel_id, msg.message_id, p, settings.hijack_channels)) {
            return Some((Sign::SpreadImages, copies));
        }
    }
    scam_screenshots(msg.media.images, msg.content).then(|| (Sign::ScamScreenshots, Vec::new()))
}

/// Kalkan tetiklendiyse mesajları siler, cezayı uygular ve `true` döner.
pub async fn check(ctx: &serenity::Context, data: &Data, msg: &Candidate<'_>, settings: &ModSettings, nsfw_channel: bool) -> bool {
    if !settings.hijack_shield {
        return false;
    }
    let Some((sign, copies)) = detect(msg, settings, nsfw_channel) else {
        // Ceza uygulanırken yoldaki son resimler de silinir.
        return recently_punished(msg.guild_id, msg.author.id)
            && print(msg.attachments).is_some()
            && super::remove(&ctx.http, &data.automod, msg.channel_id, msg.message_id, Some("Ele geçirilmiş hesap kalkanı")).await;
    };
    let reason = sign.reason();
    // Aynı anda gelen kopyalar yalnız silinir; ceza, DM ve uyarı bir kez.
    let first = claim_punishment(msg.guild_id, msg.author.id);
    RECENT.remove(&(msg.guild_id, msg.author.id));
    let mut targets = copies;
    if !targets.contains(&(msg.channel_id, msg.message_id)) {
        targets.push((msg.channel_id, msg.message_id));
    }
    let mut deleted = 0;
    for (channel, message) in &targets {
        if super::remove(&ctx.http, &data.automod, *channel, *message, Some(reason)).await {
            deleted += 1;
        }
    }
    if !first {
        return true;
    }
    let action = settings.hijack_action;
    let outcome = punish(ctx, data, msg, settings, action, reason, reason).await;
    info!(guild = %msg.guild_id, user = %msg.author.id, sign = ?sign, action = action.code(), "Ele geçirilmiş hesap kalkanı tetiklendi");
    data.modlog
        .automod(
            &ctx.http,
            &data.db,
            msg.guild_id,
            crate::modlog::AutoModLog { channel_id: msg.channel_id, author: msg.author, reason: "ele geçirilmiş hesap", content: msg.content, deleted: true },
        )
        .await;
    crate::eventlog::alert(
        ctx,
        data,
        msg.guild_id,
        "🛡️ Ele geçirilmiş hesap kalkanı",
        format!("{} {}; {deleted}/{} mesaj silindi, {outcome}.", msg.author.id.mention(), reason, targets.len()),
    )
    .await;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_needs_distinct_channels() {
        let (g, u) = (GuildId::new(91), UserId::new(1));
        let m = MessageId::new;
        assert!(spread(g, u, ChannelId::new(1), m(1), 42, 3).is_none());
        assert!(spread(g, u, ChannelId::new(1), m(2), 42, 3).is_none());
        assert!(spread(g, u, ChannelId::new(2), m(3), 7, 3).is_none());
        assert!(spread(g, u, ChannelId::new(2), m(4), 42, 3).is_none());
        let copies = spread(g, u, ChannelId::new(3), m(5), 42, 3).unwrap_or_default();
        // Farklı resimli mesaj (7) silinecekler listesine girmez.
        assert_eq!(copies.len(), 4);
        assert!(!copies.iter().any(|(_, id)| *id == m(3)));
    }

    /// Panelde seçilebilen en büyük sınır (10 kanal) da tetiklenmeli.
    #[test]
    fn highest_limit_still_fires() {
        let (g, u) = (GuildId::new(92), UserId::new(1));
        let fired: Vec<bool> = (1..=10).map(|c| spread(g, u, ChannelId::new(c), MessageId::new(c), 42, 10).is_some()).collect();
        assert_eq!(fired.iter().position(|f| *f), Some(9));
    }

    #[test]
    fn scam_screenshot_signals() {
        assert!(scam_screenshots(4, "@everyone bakın ne kazandım"));
        assert!(scam_screenshots(4, "Use PROMO CODE vip500 and withdraw"));
        assert!(scam_screenshots(2, "+18 ifşa"));
        // Tek resim + ifade (ör. "@everyone" ile tek fotoğraf), resimsiz ifade ve sıradan resimler yetmez.
        assert!(!scam_screenshots(1, "@everyone bakın"));
        assert!(!scam_screenshots(1, "promo code"));
        assert!(!scam_screenshots(0, "@everyone free nitro"));
        assert!(!scam_screenshots(3, "tatil fotoğrafları"));
    }
}
