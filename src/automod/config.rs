//! Auto-mod ayarlarının PostgreSQL'den okunup yazılması. Bellekteki derlenmiş kopya `AutoMod` içindedir.

use poise::serenity_prelude::GuildId;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::db::snowflake;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct AutoModSettings {
    pub enabled: bool,
    pub block_invites: bool,
    pub block_links: bool,
    pub filter_profanity: bool,
    pub anti_spam: bool,
    pub spam_max_messages: i32,
    pub spam_window_secs: i32,
    pub exempt_staff: bool,
}

// Migration'daki DEFAULT değerleriyle aynı olmalı.
impl Default for AutoModSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            block_invites: true,
            block_links: false,
            filter_profanity: true,
            anti_spam: true,
            spam_max_messages: 5,
            spam_window_secs: 5,
            exempt_staff: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AutoModConfig {
    pub settings: AutoModSettings,
    pub custom_words: Vec<String>,
    pub allowed_words: Vec<String>,
}

/// Sunucuya özel iki kelime listesi aynı şekilde yönetilir.
#[derive(Debug, Clone, Copy)]
pub enum WordList {
    Blocked,
    Allowed,
}

/// Tablo adını derleme anında SQL'e gömer; sonuç `&'static str` olduğu için sqlx'in
/// SQL enjeksiyonu korumasından (`SqlSafeStr`) geçer.
macro_rules! word_list_sql {
    ($list:expr, $before:literal, $after:literal) => {
        match $list {
            WordList::Blocked => concat!($before, "automod_words", $after),
            WordList::Allowed => concat!($before, "automod_allowed_words", $after),
        }
    };
}

pub async fn load_from_db(db: &PgPool, guild_id: GuildId) -> anyhow::Result<AutoModConfig> {
    let (settings, custom_words, allowed_words) = tokio::try_join!(
        load_settings(db, guild_id),
        load_words(db, guild_id, WordList::Blocked),
        load_words(db, guild_id, WordList::Allowed),
    )?;

    Ok(AutoModConfig {
        settings,
        custom_words,
        allowed_words,
    })
}

async fn load_words(db: &PgPool, guild_id: GuildId, list: WordList) -> anyhow::Result<Vec<String>> {
    let words = sqlx::query_scalar(word_list_sql!(
        list,
        "SELECT word FROM ",
        " WHERE guild_id = $1 ORDER BY word"
    ))
    .bind(snowflake(guild_id.get())?)
    .fetch_all(db)
    .await?;
    Ok(words)
}

pub async fn load_settings(db: &PgPool, guild_id: GuildId) -> anyhow::Result<AutoModSettings> {
    let settings = sqlx::query_as::<_, AutoModSettings>(
        "SELECT enabled, block_invites, block_links, filter_profanity, anti_spam,
                spam_max_messages, spam_window_secs, exempt_staff
         FROM automod_settings WHERE guild_id = $1",
    )
    .bind(snowflake(guild_id.get())?)
    .fetch_optional(db)
    .await?;

    Ok(settings.unwrap_or_default())
}

pub async fn save_settings(
    db: &PgPool,
    guild_id: GuildId,
    s: &AutoModSettings,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO automod_settings (guild_id, enabled, block_invites, block_links,
             filter_profanity, anti_spam, spam_max_messages, spam_window_secs, exempt_staff)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (guild_id) DO UPDATE SET
             enabled = EXCLUDED.enabled,
             block_invites = EXCLUDED.block_invites,
             block_links = EXCLUDED.block_links,
             filter_profanity = EXCLUDED.filter_profanity,
             anti_spam = EXCLUDED.anti_spam,
             spam_max_messages = EXCLUDED.spam_max_messages,
             spam_window_secs = EXCLUDED.spam_window_secs,
             exempt_staff = EXCLUDED.exempt_staff,
             updated_at = now()",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(s.enabled)
    .bind(s.block_invites)
    .bind(s.block_links)
    .bind(s.filter_profanity)
    .bind(s.anti_spam)
    .bind(s.spam_max_messages)
    .bind(s.spam_window_secs)
    .bind(s.exempt_staff)
    .execute(db)
    .await?;

    Ok(())
}

pub async fn count_words(db: &PgPool, guild_id: GuildId, list: WordList) -> anyhow::Result<i64> {
    let count = sqlx::query_scalar(word_list_sql!(
        list,
        "SELECT COUNT(*) FROM ",
        " WHERE guild_id = $1"
    ))
    .bind(snowflake(guild_id.get())?)
    .fetch_one(db)
    .await?;
    Ok(count)
}

/// Kelime eklendiyse `true`, zaten listedeyse `false` döner.
pub async fn add_word(
    db: &PgPool,
    guild_id: GuildId,
    list: WordList,
    word: &str,
) -> anyhow::Result<bool> {
    let result = sqlx::query(word_list_sql!(
        list,
        "INSERT INTO ",
        " (guild_id, word) VALUES ($1, $2) ON CONFLICT DO NOTHING"
    ))
    .bind(snowflake(guild_id.get())?)
    .bind(word)
    .execute(db)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Kelime silindiyse `true`, listede yoksa `false` döner.
pub async fn remove_word(
    db: &PgPool,
    guild_id: GuildId,
    list: WordList,
    word: &str,
) -> anyhow::Result<bool> {
    let result = sqlx::query(word_list_sql!(
        list,
        "DELETE FROM ",
        " WHERE guild_id = $1 AND word = $2"
    ))
    .bind(snowflake(guild_id.get())?)
        .bind(word)
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Sunucu başına her kelime listesinin en fazla uzunluğu.
pub const MAX_CUSTOM_WORDS: i64 = 500;
const WORD_MIN_LEN: usize = 2;
const WORD_MAX_LEN: usize = 32;

/// Kelimeyi küçük harfe çevirip doğrular; hata kullanıcıya gösterilecek kısa açıklamadır.
pub fn validate_word(raw: &str, list: WordList) -> Result<String, &'static str> {
    let word = raw.trim().to_lowercase();
    let len = word.chars().count();

    if !(WORD_MIN_LEN..=WORD_MAX_LEN).contains(&len) {
        return Err("2-32 karakter olmalı");
    }
    if !word
        .chars()
        .all(|c| c.is_alphanumeric() || c == ' ' || c == '*')
    {
        return Err("sadece harf, rakam, boşluk ve * kullanılabilir");
    }
    if word.chars().filter(|c| c.is_alphanumeric()).count() < WORD_MIN_LEN {
        return Err("en az 2 harf/rakam içermeli");
    }
    // İstisnalar tam kelime veya önek olarak eşleşir; `*` sadece sonda olabilir.
    if matches!(list, WordList::Allowed) && word.trim_end_matches('*').contains('*') {
        return Err("istisnalarda * sadece kelimenin sonunda kullanılabilir");
    }
    Ok(word)
}
