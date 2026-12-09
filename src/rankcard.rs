//! Kişisel rütbe kartı: üyenin kendi seçtiği vurgu rengi, arka plan resmi ve yazı tipi (`/kartım`).
//!
//! Yalnızca `/seviye göster` çağrıldığında okunur (mesaj başına değil), bu yüzden doğrudan veritabanındadır.

use poise::serenity_prelude::{GuildId, UserId};
use sqlx::PgPool;

use crate::db::snowflake;

pub const MAX_URL_LEN: usize = 400;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Personal {
    /// `#RRGGBB`
    pub accent: Option<String>,
    /// https resim adresi.
    pub background: Option<String>,
    /// `cards::FONTS` anahtarlarından biri.
    pub font: Option<String>,
}

pub async fn get(db: &PgPool, guild_id: GuildId, user_id: UserId) -> anyhow::Result<Personal> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT accent, background, font FROM rank_cards WHERE guild_id = $1 AND user_id = $2")
            .bind(snowflake(guild_id.get())?)
            .bind(snowflake(user_id.get())?)
            .fetch_optional(db)
            .await?;
    Ok(row.map(|(accent, background, font)| Personal { accent, background, font }).unwrap_or_default())
}

pub async fn set(db: &PgPool, guild_id: GuildId, user_id: UserId, card: &Personal) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO rank_cards (guild_id, user_id, accent, background, font) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (guild_id, user_id) DO UPDATE
             SET accent = EXCLUDED.accent, background = EXCLUDED.background, font = EXCLUDED.font",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user_id.get())?)
    .bind(&card.accent)
    .bind(&card.background)
    .bind(&card.font)
    .execute(db)
    .await?;
    Ok(())
}

/// Kayıt vardıysa `true`.
pub async fn reset(db: &PgPool, guild_id: GuildId, user_id: UserId) -> anyhow::Result<bool> {
    let result = sqlx::query("DELETE FROM rank_cards WHERE guild_id = $1 AND user_id = $2")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user_id.get())?)
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Kartın geçerli görünümü: üyenin kendi ayarı > sunucunun varsayılanı > botun varsayılanı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Style {
    pub accent: [u8; 3],
    pub background: Option<String>,
    pub font: String,
}

pub fn style(personal: &Personal, server: &crate::leveling::settings::LevelSettings) -> Style {
    Style {
        accent: personal
            .accent
            .as_deref()
            .or(server.card_accent.as_deref())
            .and_then(crate::cards::parse_hex)
            .unwrap_or([88, 101, 242]),
        background: personal.background.clone().or_else(|| server.card_background.clone()),
        font: personal.font.clone().or_else(|| server.card_font.clone()).unwrap_or_else(|| "noto".to_owned()),
    }
}

/// Üyenin kartının görünümü (okunamayan ayar varsayılan sayılır).
pub async fn style_for(db: &PgPool, settings: &crate::settings::PluginSettings, guild_id: GuildId, user_id: UserId) -> Style {
    let personal = get(db, guild_id, user_id).await.unwrap_or_default();
    let server = settings.get::<crate::leveling::settings::LevelSettings>(db, guild_id).await.map(|s| (*s).clone()).unwrap_or_default();
    style(&personal, &server)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_beats_server_beats_bot() {
        let server = crate::leveling::settings::LevelSettings {
            card_accent: Some("#FF0000".into()),
            card_background: Some("https://a/b.png".into()),
            card_font: Some("poppins".into()),
            ..Default::default()
        };
        let none = Personal::default();
        assert_eq!(style(&none, &server), Style { accent: [255, 0, 0], background: Some("https://a/b.png".into()), font: "poppins".into() });
        let mine = Personal { accent: Some("#00FF00".into()), background: None, font: Some("ptserif".into()) };
        assert_eq!(style(&mine, &server), Style { accent: [0, 255, 0], background: Some("https://a/b.png".into()), font: "ptserif".into() });
        let bot = style(&none, &crate::leveling::settings::LevelSettings::default());
        assert_eq!((bot.accent, bot.background, bot.font.as_str()), ([88, 101, 242], None, "noto"));
    }
}
