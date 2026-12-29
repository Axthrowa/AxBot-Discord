//! Üye saat dilimleri: `/saat-dilimi` ile seçilir, etkinlik zamanları buna göre okunur.
//! Seçmeyen üye için Türkiye saati kullanılır.

use chrono::{NaiveDate, NaiveDateTime, TimeZone as _};
use chrono_tz::Tz;
use sqlx::PgPool;

pub const DEFAULT: Tz = chrono_tz::Europe::Istanbul;

/// Türkiye saatinin UTC'den farkı (saniye); yaz saati yok.
pub const TURKEY_OFFSET_SECS: i64 = 3 * 3600;

/// Şu anki Türkiye saati. Tür `Utc` görünür ama gün, saat ve dakika Türkiye'nindir: yalnız takvim bilgisi için.
pub fn turkey_now() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::Duration::seconds(TURKEY_OFFSET_SECS)
}

/// IANA adı (büyük/küçük harf fark etmez) ya da sık kullanılan Türkçe takma ad → saat dilimi.
pub fn parse(name: &str) -> Option<Tz> {
    let name = name.trim();
    let alias = match name.to_lowercase().as_str() {
        "türkiye" | "turkiye" | "istanbul" | "tr" => Some(DEFAULT),
        "utc" | "gmt" => Some(chrono_tz::UTC),
        _ => None,
    };
    alias.or_else(|| chrono_tz::TZ_VARIANTS.iter().copied().find(|tz| tz.name().eq_ignore_ascii_case(name)))
}

/// Otomatik tamamlama: adında aranan metin geçen ilk 25 saat dilimi.
pub fn suggest(partial: &str) -> Vec<String> {
    let needle = partial.trim().to_lowercase().replace(' ', "_");
    chrono_tz::TZ_VARIANTS.iter().map(|tz| tz.name()).filter(|n| n.to_lowercase().contains(&needle)).take(25).map(str::to_owned).collect()
}

pub async fn get(db: &PgPool, user: u64) -> Tz {
    let Ok(id) = crate::db::snowflake(user) else { return DEFAULT };
    let row: Option<(String,)> = sqlx::query_as("SELECT tz FROM user_timezones WHERE user_id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
        .unwrap_or_default();
    row.and_then(|(name,)| parse(&name)).unwrap_or(DEFAULT)
}

pub async fn set(db: &PgPool, user: u64, tz: Tz) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO user_timezones (user_id, tz) VALUES ($1, $2) ON CONFLICT (user_id) DO UPDATE SET tz = EXCLUDED.tz")
        .bind(crate::db::snowflake(user)?)
        .bind(tz.name())
        .execute(db)
        .await?;
    Ok(())
}

/// Bu saat dilimindeki bugünün tarihi.
pub fn today(tz: Tz, now: i64) -> NaiveDate {
    chrono::DateTime::from_timestamp(now, 0).map(|d| d.with_timezone(&tz).date_naive()).unwrap_or_default()
}

/// Yerel saat → Unix saniyesi. Yaz saati geçişinde var olmayan saat `None`, iki kez yaşanan saatte ilki.
pub fn to_unix(tz: Tz, local: NaiveDateTime) -> Option<i64> {
    tz.from_local_datetime(&local).earliest().map(|d| d.timestamp())
}

/// Unix saniyesi → bu saat dilimindeki yerel saat.
pub fn to_local(tz: Tz, unix: i64) -> Option<NaiveDateTime> {
    chrono::DateTime::from_timestamp(unix, 0).map(|d| d.with_timezone(&tz).naive_local())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_and_aliases() {
        assert_eq!(parse("türkiye"), Some(DEFAULT));
        assert_eq!(parse("europe/berlin"), Some(chrono_tz::Europe::Berlin));
        assert_eq!(parse("Mars/Olympus"), None);
        assert!(suggest("berl").contains(&"Europe/Berlin".to_owned()));
        assert!(suggest("new york").contains(&"America/New_York".to_owned()));
    }
}
