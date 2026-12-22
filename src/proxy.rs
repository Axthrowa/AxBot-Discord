//! Rol yapma proxy'si: üye `/rp oluştur` ile karakter açar; `önek:metin` diye yazdığı mesaj silinip
//! kanalın webhook'u üzerinden karakterin adı ve avatarıyla yeniden gönderilir. Metindeki `[[2d6+3]]`
//! zar ifadeleri atılıp sonucuyla değiştirilir.
//!
//! Karakterler üyeye aittir (her sunucuda geçerli). Mesaj başına veritabanına gidilmez: üyenin karakterleri
//! bellekte tutulur, yalnızca karakteri olmayan üye için de boş liste saklanır.

use std::sync::{Arc, LazyLock};

use dashmap::DashMap;
use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAllowedMentions, CreateAttachment, CreateWebhook, ExecuteWebhook, GuildId, Message, UserId, Webhook,
};
use sqlx::PgPool;
use tracing::{debug, warn};

use crate::data::Data;
use crate::db::snowflake;

pub const MAX_CHARACTERS: usize = 10;
pub const MODULE: &str = "rol-yapma";
const WEBHOOK_NAME: &str = "AxBot RP";
/// Discord'un botlara tanıdığı yükleme sınırının (10 MB) altında.
const MAX_FILES_BYTES: u32 = 9 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Character {
    pub name: String,
    pub prefix: String,
    pub avatar_url: Option<String>,
}

static CHARACTERS: LazyLock<DashMap<UserId, Arc<Vec<Character>>>> = LazyLock::new(DashMap::new);
static WEBHOOKS: LazyLock<DashMap<ChannelId, Arc<Webhook>>> = LazyLock::new(DashMap::new);

pub async fn characters(db: &PgPool, user: UserId) -> anyhow::Result<Arc<Vec<Character>>> {
    if let Some(list) = CHARACTERS.get(&user) {
        return Ok(Arc::clone(&list));
    }
    let list: Vec<Character> = sqlx::query_as("SELECT name, prefix, avatar_url FROM rp_characters WHERE user_id = $1 ORDER BY name")
        .bind(snowflake(user.get())?)
        .fetch_all(db)
        .await?;
    let list = Arc::new(list);
    CHARACTERS.insert(user, Arc::clone(&list));
    Ok(list)
}

pub enum Create {
    Done,
    Full,
    PrefixTaken,
}

pub async fn create(db: &PgPool, user: UserId, character: &Character) -> anyhow::Result<Create> {
    let current = characters(db, user).await?;
    if current.iter().any(|c| c.prefix.eq_ignore_ascii_case(&character.prefix) && !c.name.eq_ignore_ascii_case(&character.name)) {
        return Ok(Create::PrefixTaken);
    }
    let replacing = current.iter().any(|c| c.name.eq_ignore_ascii_case(&character.name));
    if !replacing && current.len() >= MAX_CHARACTERS {
        return Ok(Create::Full);
    }
    sqlx::query(
        "INSERT INTO rp_characters (user_id, name, prefix, avatar_url) VALUES ($1, $2, $3, $4)
         ON CONFLICT (user_id, lower(name)) DO UPDATE SET prefix = EXCLUDED.prefix, avatar_url = EXCLUDED.avatar_url",
    )
    .bind(snowflake(user.get())?)
    .bind(&character.name)
    .bind(&character.prefix)
    .bind(&character.avatar_url)
    .execute(db)
    .await?;
    CHARACTERS.remove(&user);
    Ok(Create::Done)
}

pub async fn delete(db: &PgPool, user: UserId, name: &str) -> anyhow::Result<bool> {
    let gone = sqlx::query("DELETE FROM rp_characters WHERE user_id = $1 AND lower(name) = lower($2)")
        .bind(snowflake(user.get())?)
        .bind(name.trim())
        .execute(db)
        .await?
        .rows_affected()
        > 0;
    CHARACTERS.remove(&user);
    Ok(gone)
}

/// Önek: 1-10 karakter, boşluksuz, `:` içermez.
pub fn valid_prefix(prefix: &str) -> bool {
    (1..=10).contains(&prefix.chars().count()) && !prefix.chars().any(|c| c.is_whitespace() || c == ':')
}

/// `önek:metin` ile başlıyorsa karakter ve metin.
pub fn match_prefix<'a>(list: &'a [Character], content: &'a str) -> Option<(&'a Character, &'a str)> {
    let (head, rest) = content.split_once(':')?;
    let character = list.iter().find(|c| c.prefix == head)?;
    let rest = rest.trim();
    (!rest.is_empty()).then_some((character, rest))
}

/// `2d6+3` → (zarlar, toplam). 1-20 zar, 2-1000 yüz, ±1000 ek.
pub fn roll(expr: &str) -> Option<(Vec<u64>, i64)> {
    let expr: String = expr.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    let (dice, modifier) = match expr.find(['+', '-']) {
        Some(i) => (&expr[..i], expr[i..].parse::<i64>().ok()?),
        None => (expr.as_str(), 0),
    };
    let (count, sides) = dice.split_once('d')?;
    let count: u64 = if count.is_empty() { 1 } else { count.parse().ok()? };
    let sides: u64 = sides.parse().ok()?;
    if !(1..=20).contains(&count) || !(2..=1000).contains(&sides) || modifier.abs() > 1000 {
        return None;
    }
    let rolls: Vec<u64> = (0..count).map(|_| 1 + crate::rand_util::below(sides)).collect();
    let total = rolls.iter().sum::<u64>() as i64 + modifier;
    Some((rolls, total))
}

/// "🎲 2d6+3: 4 + 5 + 3 = **12**"
pub fn roll_text(expr: &str) -> Option<String> {
    let (rolls, total) = roll(expr)?;
    let expr: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    let modifier = expr.find(['+', '-']).map(|i| &expr[i..]).unwrap_or_default();
    let mut parts = rolls.iter().map(u64::to_string).collect::<Vec<_>>().join(" + ");
    if !modifier.is_empty() {
        parts.push_str(&format!(" {} {}", &modifier[..1], &modifier[1..]));
    }
    Some(format!("🎲 {expr}: {parts} = **{total}**"))
}

/// Metindeki `[[ifade]]` parçalarını zar sonucuyla değiştirir (en fazla 5); geçersiz ifade olduğu gibi kalır.
pub fn replace_dice(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut done = 0;
    while let Some(start) = rest.find("[[") {
        let Some(len) = rest[start + 2..].find("]]") else { break };
        let expr = &rest[start + 2..start + 2 + len];
        out.push_str(&rest[..start]);
        match (done < 5).then(|| roll_text(expr)).flatten() {
            Some(result) => {
                out.push_str(&result);
                done += 1;
            }
            None => out.push_str(&rest[start..start + 4 + len]),
        }
        rest = &rest[start + 4 + len..];
    }
    out.push_str(rest);
    out
}

/// Kanalın (alt başlıkta üst kanalın) botun açtığı webhook'u; yoksa açılır.
async fn webhook(http: &serenity::Http, channel: ChannelId, bot: UserId) -> anyhow::Result<Arc<Webhook>> {
    if let Some(hook) = WEBHOOKS.get(&channel) {
        return Ok(Arc::clone(&hook));
    }
    let existing = channel.webhooks(http).await?.into_iter().find(|w| w.name.as_deref() == Some(WEBHOOK_NAME) && w.user.as_ref().is_some_and(|u| u.id == bot) && w.token.is_some());
    let hook = match existing {
        Some(hook) => hook,
        None => channel.create_webhook(http, CreateWebhook::new(WEBHOOK_NAME).audit_log_reason("Rol yapma karakterleri")).await?,
    };
    let hook = Arc::new(hook);
    WEBHOOKS.insert(channel, Arc::clone(&hook));
    Ok(hook)
}

/// Mesajın dosyalarını yeniden yüklemek için indirir: asıl mesaj silinince Discord dosyaların bağlantılarını da kapatır.
pub(crate) async fn copy_files(client: &reqwest::Client, files: &[&serenity::Attachment]) -> anyhow::Result<Vec<CreateAttachment>> {
    anyhow::ensure!(files.iter().fold(0_u32, |sum, f| sum.saturating_add(f.size)) <= MAX_FILES_BYTES, "dosyalar çok büyük");
    let mut copies = Vec::with_capacity(files.len());
    for file in files {
        let bytes = client.get(&file.url).timeout(std::time::Duration::from_secs(30)).send().await?.error_for_status()?.bytes().await?;
        copies.push(CreateAttachment::bytes(bytes.to_vec(), file.filename.clone()));
    }
    Ok(copies)
}

/// Mesaj bir karakter öneki ile başlıyorsa karakter adıyla yeniden gönderir; gönderildiyse `true`.
pub async fn handle(ctx: &serenity::Context, data: &Data, guild_id: GuildId, msg: &Message) -> bool {
    if !msg.content.contains(':') {
        return false;
    }
    let Ok(list) = characters(&data.db, msg.author.id).await else { return false };
    let Some((character, text)) = match_prefix(&list, &msg.content) else { return false };
    if crate::commands::modules_of(&data.db, &data.settings, guild_id).await.disabled.iter().any(|m| m == MODULE) {
        return false;
    }
    // Alt başlıkta webhook üst kanalda açılır, mesaj alt başlığa gönderilir.
    let (parent, thread) = match msg.channel(ctx).await {
        Ok(serenity::Channel::Guild(c)) if c.thread_metadata.is_some() => (c.parent_id.unwrap_or(c.id), Some(c.id)),
        Ok(serenity::Channel::Guild(c)) => (c.id, None),
        _ => return false,
    };
    let bot = ctx.cache.current_user().id;
    let hook = match webhook(&ctx.http, parent, bot).await {
        Ok(hook) => hook,
        Err(e) => {
            debug!(channel = %parent, error = %e, "RP webhook'u açılamadı (Webhook'ları Yönet izni?)");
            return false;
        }
    };
    // İşaretli medya karakter adına yeniden paylaşılmaz.
    let files: Vec<_> = msg.attachments.iter().filter(|a| !crate::automod::rules::scan::flagged(a.flags)).collect();
    let files = match copy_files(&data.http_client, &files).await {
        Ok(files) => files,
        Err(e) => {
            // Dosyası taşınamayan mesaj silinmez; olduğu gibi kalır.
            debug!(channel = %parent, error = %e, "RP mesajının dosyaları kopyalanamadı");
            return false;
        }
    };
    let content: String = replace_dice(text).chars().take(2000).collect();
    let mut builder = ExecuteWebhook::new()
        .content(content)
        .add_files(files)
        .username(character.name.chars().take(80).collect::<String>())
        // Rol / @everyone etiketi webhook üzerinden kimseyi bildirmez; üye etiketleri bildirir.
        .allowed_mentions(CreateAllowedMentions::new().all_users(true));
    if let Some(avatar) = &character.avatar_url {
        builder = builder.avatar_url(avatar);
    }
    if let Some(thread) = thread {
        builder = builder.in_thread(thread);
    }
    if let Err(e) = hook.execute(&ctx.http, false, builder).await {
        // Webhook silinmiş olabilir; bir dahakine yeniden aranır.
        WEBHOOKS.remove(&parent);
        warn!(channel = %parent, error = %e, "RP mesajı gönderilemedi");
        return false;
    }
    if let Err(e) = crate::net::twice(|| msg.delete(&ctx.http)).await {
        debug!(error = %e, "RP: asıl mesaj silinemedi (Mesajları Yönet izni?)");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<Character> {
        vec![Character { name: "Ezio".to_owned(), prefix: "e".to_owned(), avatar_url: None }]
    }

    #[test]
    fn prefixes_are_matched_exactly() {
        let list = list();
        assert_eq!(match_prefix(&list, "e: Selam").map(|(c, t)| (c.name.as_str(), t)), Some(("Ezio", "Selam")));
        assert!(match_prefix(&list, "e:").is_none());
        assert!(match_prefix(&list, "ez: Selam").is_none());
        assert!(match_prefix(&list, "saat 10:30").is_none());
        assert!(valid_prefix("ez") && !valid_prefix("e z") && !valid_prefix("a:b") && !valid_prefix("") && !valid_prefix("çokuzunönek1"));
    }

    #[test]
    fn dice_are_rolled_within_bounds() -> Result<(), &'static str> {
        for _ in 0..200 {
            let (rolls, total) = roll("2d6+3").ok_or("2d6+3 atılamadı")?;
            assert_eq!(rolls.len(), 2);
            assert!((5..=15).contains(&total));
            assert!(rolls.iter().all(|r| (1..=6).contains(r)));
        }
        assert_eq!(roll("d20").ok_or("d20 atılamadı")?.0.len(), 1);
        assert!(roll("1d20-2").ok_or("1d20-2 atılamadı")?.1 >= -1);
        assert!(roll("0d6").is_none() && roll("21d6").is_none() && roll("2d1").is_none() && roll("abc").is_none() && roll("2d6+5000").is_none());
        assert!(roll_text("2d6 + 1").is_some_and(|t| t.starts_with("🎲 2d6+1: ")));
        Ok(())
    }

    #[test]
    fn dice_inside_text_are_replaced() {
        let text = replace_dice("Kılıcı savurur [[1d2+1]] ve [[yok]] kalır");
        assert!(text.contains("🎲 1d2+1: "), "{text}");
        assert!(text.contains("[[yok]] kalır"));
        assert_eq!(replace_dice("düz [[ metin"), "düz [[ metin");
    }
}
