//! ModMail: üye bota özelden yazar, mesaj yetkili kanalında o üyeye ait bir alt başlığa düşer;
//! yetkililer alt başlığa yazarak cevaplar (cevap üyeye botun özel mesajı olarak gider).
//!
//! - Alt başlıkta `.` ile başlayan mesajlar iç nottur, üyeye gitmez.
//! - `!kapat` konuşmayı kapatır (üyeye haber verilir, alt başlık arşivlenir).
//! - Eşleşmeler Redis'te: `modmail:{sunucu}:{üye}` → alt başlık, `modmail:baslik:{alt başlık}` → üye.

use std::time::Duration;

use poise::serenity_prelude::{
    self as serenity, AutoArchiveDuration, ChannelId, ChannelType, CreateAllowedMentions, CreateEmbed, CreateEmbedAuthor, CreateEmbedFooter, CreateMessage,
    CreateThread, EditThread, GuildId, Message, ReactionType, UserId,
};
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::data::Data;
use crate::settings::PluginConfig;

pub const MAX_GREETING: usize = 500;
const LINK_SECS: u64 = 30 * 24 * 3600;
/// Üye başına dakikada en fazla bu kadar özel mesaj iletilir.
const RATE_LIMIT: i64 = 6;
/// Gömülü mesaj metninin Discord sınırı.
const MAX_TEXT: usize = 4096;
/// Ek bağlantılarına ayrılan en çok yer; kalanı metnindir.
const MAX_LINKS: usize = 3000;
const NOTE_PREFIX: char = '.';
const CLOSE_COMMAND: &str = "!kapat";
const DEFAULT_GREETING: &str = "Mesajın yetkili ekibine iletildi. Cevap geldiğinde buradan haber vereceğim.";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModmailSettings {
    /// Alt başlıkların açılacağı yetkili kanalı; boşsa ModMail kapalı.
    pub channel: Option<u64>,
    /// Üyeye ilk mesajında gönderilen karşılama.
    pub greeting: Option<String>,
}

impl PluginConfig for ModmailSettings {
    const KEY: &'static str = "modmail";
}

fn user_key(guild_id: GuildId, user: UserId) -> String {
    format!("modmail:{guild_id}:{user}")
}

fn thread_key(thread: ChannelId) -> String {
    format!("modmail:baslik:{thread}")
}

/// Mesajın iletilecek metni: içerik + eklerin bağlantıları (Discord gömülü metin sınırına göre kırpılır).
pub fn relay_text(content: &str, attachments: &[String]) -> String {
    let mut links = String::new();
    for url in attachments {
        let line = format!("\n📎 {url}");
        if links.chars().count() + line.chars().count() <= MAX_LINKS {
            links.push_str(&line);
        }
    }
    let room = MAX_TEXT - links.chars().count();
    let content: String = content.trim().chars().take(room).collect();
    format!("{content}{links}").trim_start().to_owned()
}

/// Alt başlıktaki yetkili mesajının türü.
#[derive(Debug, PartialEq, Eq)]
pub enum StaffMessage {
    Note,
    Close,
    Reply,
}

pub fn classify(content: &str) -> StaffMessage {
    let trimmed = content.trim();
    if trimmed.eq_ignore_ascii_case(CLOSE_COMMAND) {
        StaffMessage::Close
    } else if trimmed.starts_with(NOTE_PREFIX) {
        StaffMessage::Note
    } else {
        StaffMessage::Reply
    }
}

async fn redis_get(redis: &ConnectionManager, key: &str) -> redis::RedisResult<Option<u64>> {
    let mut conn = redis.clone();
    Ok(redis::cmd("GET").arg(key).query_async::<Option<u64>>(&mut conn).await?.filter(|id| *id != 0))
}

/// Konuşmanın iki yönlü eşleşmesini yazar; her mesajda süresi de uzar.
async fn link(redis: &ConnectionManager, guild_id: GuildId, user: UserId, thread: ChannelId) -> bool {
    let mut conn = redis.clone();
    let mut pipe = redis::pipe();
    pipe.atomic()
        .cmd("SET").arg(user_key(guild_id, user)).arg(thread.get()).arg("EX").arg(LINK_SECS).ignore()
        .cmd("SET").arg(thread_key(thread)).arg(user.get()).arg("EX").arg(LINK_SECS).ignore();
    let saved: redis::RedisResult<()> = pipe.query_async(&mut conn).await;
    if let Err(e) = &saved {
        warn!(error = %e, "ModMail eşleşmesi kaydedilemedi");
    }
    saved.is_ok()
}

async fn redis_del(redis: &ConnectionManager, keys: &[String]) {
    let mut conn = redis.clone();
    let _: redis::RedisResult<()> = redis::cmd("DEL").arg(keys).query_async(&mut conn).await;
}

/// Üyenin bu dakikadaki kaçıncı mesajı. Süre sayaçla birlikte başlar; ayrı yazılsaydı süresiz kalan sayaç üyeyi hep engellerdi.
async fn sent_this_minute(redis: &ConnectionManager, user: UserId) -> i64 {
    let key = format!("modmail:hiz:{user}");
    let mut conn = redis.clone();
    let mut pipe = redis::pipe();
    pipe.atomic().cmd("SET").arg(&key).arg(0).arg("EX").arg(60).arg("NX").ignore().cmd("INCR").arg(&key);
    pipe.query_async::<(i64,)>(&mut conn).await.map_or(1, |(count,)| count)
}

/// Üyenin bulunduğu ve ModMail'i açık olan sunucu. Birden çoksa açık konuşması olan, o da yoksa hep aynı (ilk) sunucu:
/// cevap başka sunucunun yetkililerine gitmesin.
async fn target_guild(ctx: &serenity::Context, data: &Data, user: UserId) -> Option<(GuildId, ChannelId, std::sync::Arc<ModmailSettings>)> {
    let mut guilds = ctx.cache.guilds();
    guilds.sort_unstable();
    let mut first = None;
    for guild_id in guilds {
        let Ok(settings) = data.settings.get::<ModmailSettings>(&data.db, guild_id).await else { continue };
        let Some(channel) = settings.channel.filter(|c| *c != 0) else { continue };
        // Önbellek kilidi hemen bırakılır.
        let is_member = ctx.cache.guild(guild_id).is_some_and(|g| g.members.contains_key(&user));
        if !is_member {
            continue;
        }
        let found = (guild_id, ChannelId::new(channel), settings);
        if matches!(redis_get(&data.redis, &user_key(guild_id, user)).await, Ok(Some(_))) {
            return Some(found);
        }
        first.get_or_insert(found);
    }
    first
}

fn attachment_urls(msg: &Message) -> Vec<String> {
    // İşaretli medya yetkililere aktarılmaz.
    msg.attachments.iter().filter(|a| !crate::automod::rules::scan::flagged(a.flags)).map(|a| a.url.clone()).collect()
}

/// Bota özelden gelen mesaj.
pub async fn on_dm(ctx: &serenity::Context, data: &Data, msg: &Message) {
    let text = relay_text(&msg.content, &attachment_urls(msg));
    if text.is_empty() {
        return;
    }
    // ModMail hiçbir ortak sunucuda açık değilse sessiz kalınır.
    let Some((guild_id, staff_channel, settings)) = target_guild(ctx, data, msg.author.id).await else {
        return;
    };
    let count = sent_this_minute(&data.redis, msg.author.id).await;
    if count > RATE_LIMIT {
        if count == RATE_LIMIT + 1 {
            let _ = msg.channel_id.say(&ctx.http, "⏳ Çok hızlı yazıyorsun; bu mesajın iletilmedi. Bir dakika sonra tekrar yaz.").await;
        }
        return;
    }
    // Art arda yazılan ilk iki mesaj iki ayrı konuşma açmasın.
    let delivered = crate::starboard::one_at_a_time(msg.author.id.get(), relay_dm(ctx, data, msg, &text, guild_id, staff_channel, &settings)).await;
    if !delivered {
        let _ = msg.channel_id.say(&ctx.http, "⚠️ Mesajın şu an iletilemedi; lütfen biraz sonra tekrar dene.").await;
    }
}

/// Üyenin mesajını alt başlığına iletir, yoksa alt başlığı açar. `false`: iletilemedi.
async fn relay_dm(
    ctx: &serenity::Context,
    data: &Data,
    msg: &Message,
    text: &str,
    guild_id: GuildId,
    staff_channel: ChannelId,
    settings: &ModmailSettings,
) -> bool {
    let embed = CreateEmbed::new()
        .author(CreateEmbedAuthor::new(msg.author.tag()).icon_url(msg.author.face()))
        .description(text)
        .colour(serenity::Colour::from_rgb(52, 152, 219))
        .footer(CreateEmbedFooter::new(format!("Üye kimliği: {}", msg.author.id)));
    let relay = || CreateMessage::new().embed(embed.clone()).allowed_mentions(CreateAllowedMentions::new());

    // Açık konuşma varsa oraya; alt başlık silinmiş / arşivlenip kilitlenmişse yenisi açılır.
    match redis_get(&data.redis, &user_key(guild_id, msg.author.id)).await.map(|id| id.map(ChannelId::new)) {
        Ok(Some(thread)) => match thread.send_message(&ctx.http, relay()).await {
            Ok(_) => {
                link(&data.redis, guild_id, msg.author.id, thread).await;
                let _ = msg.react(&ctx.http, ReactionType::Unicode("✅".to_owned())).await;
                return true;
            }
            Err(e) if crate::net::refused(&e) => redis_del(&data.redis, &[user_key(guild_id, msg.author.id), thread_key(thread)]).await,
            // Geçici hata: konuşma ikiye bölünmesin.
            Err(e) => {
                warn!(guild = %guild_id, error = %e, "ModMail mesajı iletilemedi");
                return false;
            }
        },
        Ok(None) => {}
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "ModMail eşleşmesi okunamadı");
            return false;
        }
    }

    let name: String = format!("modmail-{}", msg.author.name).chars().take(90).collect();
    let builder = CreateThread::new(name).kind(ChannelType::PublicThread).auto_archive_duration(AutoArchiveDuration::OneWeek);
    let thread = match staff_channel.create_thread(&ctx.http, builder).await {
        Ok(thread) => thread,
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "ModMail alt başlığı açılamadı");
            return false;
        }
    };
    if !link(&data.redis, guild_id, msg.author.id, thread.id).await {
        // Eşleşmesi olmayan alt başlıktan üyeye cevap gitmez.
        crate::net::remove_channel(&ctx.http, thread.id).await;
        return false;
    }
    let intro = format!(
        "📬 **Yeni ModMail** — <@{}> (`{}`)\nBu alt başlığa yazdığın her mesaj üyeye **yetkili ekibi** adına özelden gider. \
         `.` ile başlayan mesajlar iç nottur (gitmez). Konuşmayı bitirmek için `{CLOSE_COMMAND}` yaz.",
        msg.author.id, msg.author.id
    );
    let _ = thread.id.send_message(&ctx.http, CreateMessage::new().content(intro).allowed_mentions(CreateAllowedMentions::new())).await;
    if let Err(e) = thread.id.send_message(&ctx.http, relay()).await {
        warn!(guild = %guild_id, error = %e, "ModMail mesajı iletilemedi");
        return false;
    }
    let greeting = settings.greeting.as_deref().filter(|g| !g.trim().is_empty()).unwrap_or(DEFAULT_GREETING);
    let _ = msg.channel_id.send_message(&ctx.http, CreateMessage::new().content(format!("📨 {greeting}")).allowed_mentions(CreateAllowedMentions::new())).await;
    true
}

/// Sunucu mesajı bir ModMail alt başlığındaysa işler. Ayar bellekten, alt başlık bilgisi önbellekten okunur;
/// Redis'e yalnızca ModMail kanalının alt başlıklarında gidilir.
pub async fn on_staff_message(ctx: &serenity::Context, data: &Data, guild_id: GuildId, msg: &Message) {
    let Ok(settings) = data.settings.get::<ModmailSettings>(&data.db, guild_id).await else { return };
    let Some(staff_channel) = settings.channel else { return };
    let in_modmail_thread = ctx
        .cache
        .guild(guild_id)
        .is_some_and(|g| g.threads.iter().any(|t| t.id == msg.channel_id && t.parent_id.map(ChannelId::get) == Some(staff_channel)));
    if !in_modmail_thread {
        return;
    }
    let user = match redis_get(&data.redis, &thread_key(msg.channel_id)).await {
        Ok(Some(user)) => UserId::new(user),
        Ok(None) => return,
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "ModMail eşleşmesi okunamadı");
            if classify(&msg.content) != StaffMessage::Note {
                let _ = msg.channel_id.say(&ctx.http, "❌ Şu an iletilemedi; biraz sonra tekrar yaz.").await;
            }
            return;
        }
    };
    let guild_name = ctx.cache.guild(guild_id).map_or_else(|| "Sunucu".to_owned(), |g| g.name.clone());
    let send_dm = |text: String, colour: serenity::Colour| {
        let embed = CreateEmbed::new()
            .author(CreateEmbedAuthor::new(format!("{guild_name} — yetkili ekibi")))
            .description(text)
            .colour(colour)
            .footer(CreateEmbedFooter::new("Cevap vermek için bu sohbete yaz."));
        async move {
            let dm = user.create_dm_channel(&ctx.http).await?;
            dm.id.send_message(&ctx.http, CreateMessage::new().embed(embed).allowed_mentions(CreateAllowedMentions::new())).await
        }
    };
    match classify(&msg.content) {
        StaffMessage::Note => {}
        StaffMessage::Close => {
            let _ = send_dm("🔒 Bu konuşma yetkili ekibi tarafından kapatıldı. Yeniden yazarsan yeni bir konuşma açılır.".to_owned(), serenity::Colour::DARK_GREY).await;
            redis_del(&data.redis, &[user_key(guild_id, user), thread_key(msg.channel_id)]).await;
            let _ = msg.channel_id.say(&ctx.http, "🔒 Konuşma kapatıldı.").await;
            // Arşivleme biraz gecikmeli: yukarıdaki mesaj alt başlığı yeniden açmasın.
            tokio::time::sleep(Duration::from_millis(400)).await;
            if let Err(e) = msg.channel_id.edit_thread(&ctx.http, EditThread::new().archived(true)).await {
                debug!(error = %e, "ModMail alt başlığı arşivlenemedi");
            }
        }
        StaffMessage::Reply => {
            let text = relay_text(&msg.content, &attachment_urls(msg));
            if text.is_empty() {
                return;
            }
            let reaction = match send_dm(text, serenity::Colour::from_rgb(46, 204, 113)).await {
                Ok(_) => {
                    link(&data.redis, guild_id, user, msg.channel_id).await;
                    "✅"
                }
                Err(e) => {
                    let why = if crate::net::refused(&e) {
                        "üye özel mesajlarını kapatmış ya da sunucudan ayrılmış olabilir."
                    } else {
                        "Discord'a şu an ulaşılamıyor; biraz sonra tekrar yaz."
                    };
                    let _ = msg.channel_id.say(&ctx.http, format!("❌ Mesaj iletilemedi: {why}")).await;
                    "❌"
                }
            };
            let _ = msg.react(&ctx.http, ReactionType::Unicode(reaction.to_owned())).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_staff_messages() {
        assert_eq!(classify("  !KAPAT "), StaffMessage::Close);
        assert_eq!(classify(". bunu üye görmesin"), StaffMessage::Note);
        assert_eq!(classify("Merhaba, nasıl yardımcı olabiliriz?"), StaffMessage::Reply);
        assert_eq!(classify("!kapat lütfen"), StaffMessage::Reply);
    }

    #[test]
    fn relay_text_includes_attachments_and_is_bounded() {
        assert_eq!(relay_text("  selam ", &[]), "selam");
        assert_eq!(relay_text("", &["https://cdn/a.png".to_owned()]), "📎 https://cdn/a.png");
        assert_eq!(relay_text("bak", &["https://cdn/a.png".to_owned()]), "bak\n📎 https://cdn/a.png");
        assert_eq!(relay_text(&"a".repeat(4000), &[]).chars().count(), 4000, "Discord'un izin verdiği en uzun mesaj kırpılmaz");
        let files = vec![format!("https://cdn/{}", "b".repeat(300)); 10];
        let full = relay_text(&"a".repeat(4000), &files);
        assert_eq!(full.chars().count(), 4096, "ekli uzun mesaj da gömülü mesaja sığar");
        assert_eq!(full.matches("📎").count(), 9);
        assert_eq!(relay_text("   ", &[]), "");
    }
}
