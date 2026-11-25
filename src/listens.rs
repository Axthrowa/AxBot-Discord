//! Müzik istatistiği: AxBot'un çaldığı şarkılar ses kanalındaki dinleyiciler adına kaydedilir
//! (`/fm kim-dinliyor`, `taçlar`, `haftalık`) ve ListenBrainz hesabını bağlayanlar adına oraya da gönderilir.
//!
//! Scrobble kuralı uygulanır (Last.fm / ListenBrainz): 30 saniyeden kısa parça sayılmaz; parçanın yarısı ya da 4 dakikası
//! (hangisi önce) çalınca dinlenmiş sayılır. O ana kadar atlanan parça kaydedilmez.

use std::sync::{OnceLock, Weak};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{self as serenity, GuildId, UserId};
use sqlx::PgPool;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::db::snowflake;
use crate::guild_config::to_id;
use crate::music::{Shared, TrackInfo};

const API: &str = "https://api.listenbrainz.org/1";
const MIN_TRACK: Duration = Duration::from_secs(30);
const MAX_WAIT: Duration = Duration::from_secs(4 * 60);
/// Taç için sunucuda en az bu kadar dinleme gerekir.
pub const CROWN_MIN: i64 = 3;

static CTX: OnceLock<(serenity::Context, PgPool)> = OnceLock::new();
/// Duraklatıp devam edince parça yeniden "başladı" olayı verir; aynı parça bir kez sayılsın.
static SEEN: OnceLock<DashMap<Uuid, Instant>> = OnceLock::new();

/// Açılışta bir kez (önbellek ve veritabanı hazır olunca).
pub fn init(ctx: serenity::Context, db: PgPool) {
    let _ = CTX.set((ctx, db));
}

/// Parça ne kadar çalınca dinlenmiş sayılır; sayılmayacaksa `None` (kısa parça, canlı yayın/radyo).
pub fn threshold(duration: Option<Duration>) -> Option<Duration> {
    let duration = duration.filter(|d| *d >= MIN_TRACK)?;
    Some((duration / 2).min(MAX_WAIT))
}

/// Şarkı çalmaya başlayınca müzik olay dinleyicisinden çağrılır.
// shortcut: duraklatılan süre de sayılır (duvar saati); dinleme süresi gerekirse songbird konumundan okunmalı.
pub fn on_track_start(music: Weak<Shared>, id: Uuid, info: TrackInfo) {
    let Some((ctx, db)) = CTX.get() else {
        return;
    };
    let Some(wait) = threshold(info.duration) else {
        return;
    };
    if info.title.starts_with("📻") {
        return;
    }
    let seen = SEEN.get_or_init(DashMap::new);
    seen.retain(|_, at| at.elapsed() < Duration::from_secs(3 * 60 * 60));
    if seen.insert(id, Instant::now()).is_some() {
        return;
    }
    let (ctx, db) = (ctx.clone(), db.clone());
    let started = chrono::Utc::now().timestamp();
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        // Atlandıysa ya da durdurulduysa parça artık tabloda değildir.
        if !music.upgrade().is_some_and(|m| m.tracks.contains_key(&id)) {
            return;
        }
        let listeners = listeners(&ctx.cache, info.guild_id);
        if listeners.is_empty() {
            return;
        }
        let (artist, title) = crate::music::card::split_title(&info.title);
        let (artist, title) = (artist.map(|a| tidy_caps(&a)), tidy_caps(&title));
        if let Err(e) = record(&db, info.guild_id, &listeners, artist.as_deref(), &title).await {
            warn!(error = ?e, "Dinleme kaydedilemedi");
            return;
        }
        if let Some(artist) = artist {
            scrobble_all(&db, &listeners, &artist, &title, started).await;
        }
    });
}

/// Tamamı büyük harfli Türkçe ad ("GİT") Türkçe kurallarla düzeltilir ("Git"): ListenBrainz eşleştiricisi
/// "İ" harfini küçültünce bozuluyor ve yanlış şarkıyla eşleştiriyor.
// shortcut: yalnızca İ/Ş/Ğ içeren adlar Türkçe sayılır; "IŞIK" gibi bunları içermeyen başlıklar olduğu gibi kalır.
fn tidy_caps(text: &str) -> String {
    let turkish = text.contains(['İ', 'Ş', 'Ğ']);
    if !turkish || text.chars().any(char::is_lowercase) {
        return text.to_owned();
    }
    let lower = crate::games::hangman::tr_lower(text);
    let mut out = String::with_capacity(lower.len());
    let mut start = true;
    for c in lower.chars() {
        if start && c.is_alphabetic() {
            out.push_str(&crate::games::hangman::tr_upper_char(c));
        } else {
            out.push(c);
        }
        start = c.is_whitespace() || c == '(' || c == '-';
    }
    out
}

/// Botun ses kanalında, sesi kapalı olmayan (sağırlaştırılmamış) insan üyeler.
fn listeners(cache: &serenity::Cache, guild_id: GuildId) -> Vec<UserId> {
    let me = cache.current_user().id;
    let Some(guild) = cache.guild(guild_id) else {
        return Vec::new();
    };
    let Some(channel) = guild.voice_states.get(&me).and_then(|v| v.channel_id) else {
        return Vec::new();
    };
    guild
        .voice_states
        .values()
        .filter(|v| v.channel_id == Some(channel) && v.user_id != me && !v.self_deaf && !v.deaf)
        .filter(|v| guild.members.get(&v.user_id).is_none_or(|m| !m.user.bot))
        .map(|v| v.user_id)
        .collect()
}

pub async fn record(db: &PgPool, guild_id: GuildId, users: &[UserId], artist: Option<&str>, title: &str) -> anyhow::Result<()> {
    let ids: Vec<i64> = users.iter().map(|u| snowflake(u.get())).collect::<Result<_, _>>()?;
    sqlx::query("INSERT INTO music_listens (guild_id, user_id, artist, title) SELECT $1, u, $3, $4 FROM UNNEST($2::BIGINT[]) AS u")
        .bind(snowflake(guild_id.get())?)
        .bind(&ids)
        .bind(artist)
        .bind(title)
        .execute(db)
        .await?;
    debug!(guild = %guild_id, listeners = users.len(), title, "Dinleme kaydedildi");
    Ok(())
}

/// Sanatçıyı sunucuda en çok dinleyenler: (üye, dinleme).
pub async fn who_listens(db: &PgPool, guild_id: GuildId, artist: &str) -> anyhow::Result<Vec<(UserId, i64)>> {
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT user_id, COUNT(*) FROM music_listens WHERE guild_id = $1 AND lower(artist) = lower($2)
         GROUP BY user_id ORDER BY 2 DESC, MIN(played_at) LIMIT 15",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(artist.trim())
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().filter_map(|(u, n)| Some((UserId::new(to_id(Some(u))?), n))).collect())
}

/// Sunucuda dinlenen sanatçılar (autocomplete için), en çok dinlenen önce.
pub async fn artists(db: &PgPool, guild_id: GuildId, partial: &str) -> anyhow::Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT MAX(artist) FROM music_listens WHERE guild_id = $1 AND artist IS NOT NULL AND artist ILIKE '%' || $2 || '%'
         GROUP BY lower(artist) ORDER BY COUNT(*) DESC LIMIT 25",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(partial.replace(['%', '_'], ""))
    .fetch_all(db)
    .await?)
}

/// Üyenin taçları: sunucuda en çok onun dinlediği sanatçılar (eşitlikte o sayıya önce ulaşan). (sanatçı, dinleme)
pub async fn crowns(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT artist, plays FROM (
             SELECT MAX(artist) AS artist, user_id, COUNT(*) AS plays,
                    ROW_NUMBER() OVER (PARTITION BY lower(artist) ORDER BY COUNT(*) DESC, MAX(played_at)) AS place
             FROM music_listens WHERE guild_id = $1 AND artist IS NOT NULL
             GROUP BY lower(artist), user_id
         ) t WHERE user_id = $2 AND place = 1 AND plays >= $3 ORDER BY plays DESC, artist LIMIT 25",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user.get())?)
    .bind(CROWN_MIN)
    .fetch_all(db)
    .await?)
}

pub struct Week {
    pub artists: Vec<(String, i64)>,
    pub tracks: Vec<(String, i64)>,
    pub total: i64,
}

macro_rules! week_filter {
    () => {
        "guild_id = $1 AND ($2::BIGINT IS NULL OR user_id = $2) AND played_at > now() - INTERVAL '7 days'"
    };
}

/// Son 7 günün en çok dinlenenleri (üye ya da `None` ise bütün sunucu).
pub async fn week(db: &PgPool, guild_id: GuildId, user: Option<UserId>) -> anyhow::Result<Week> {
    let g = snowflake(guild_id.get())?;
    let u = user.map(|u| snowflake(u.get())).transpose()?;
    let artists = sqlx::query_as(concat!(
        "SELECT MAX(artist), COUNT(*) FROM music_listens WHERE ",
        week_filter!(),
        " AND artist IS NOT NULL GROUP BY lower(artist) ORDER BY 2 DESC, 1 LIMIT 5"
    ))
    .bind(g)
    .bind(u)
    .fetch_all(db)
    .await?;
    let tracks = sqlx::query_as(concat!(
        "SELECT CASE WHEN MAX(artist) IS NULL THEN MAX(title) ELSE MAX(artist) || ' - ' || MAX(title) END, COUNT(*)
         FROM music_listens WHERE ",
        week_filter!(),
        " GROUP BY lower(coalesce(artist, '')), lower(title) ORDER BY 2 DESC, 1 LIMIT 5"
    ))
    .bind(g)
    .bind(u)
    .fetch_all(db)
    .await?;
    let total = sqlx::query_scalar(concat!("SELECT COUNT(*) FROM music_listens WHERE ", week_filter!())).bind(g).bind(u).fetch_one(db).await?;
    Ok(Week { artists, tracks, total })
}

// ===================== ListenBrainz =====================

/// Bağlı üyenin ListenBrainz hesabı (kullanıcı adı).
async fn validate(token: &str) -> anyhow::Result<Option<String>> {
    let body: serde_json::Value = crate::net::fetch_client()?
        .get(format!("{API}/validate-token"))
        .header("Authorization", format!("Token {token}"))
        .timeout(Duration::from_secs(10))
        .send()
        .await?
        .json()
        .await?;
    Ok(body
        .get("valid")
        .and_then(|v| v.as_bool())
        .filter(|v| *v)
        .and_then(|_| body.get("user_name")?.as_str().map(str::to_owned)))
}

/// Token geçerliyse kaydeder ve ListenBrainz kullanıcı adını döner; geçersizse `None`.
pub async fn link(db: &PgPool, user: UserId, token: &str) -> anyhow::Result<Option<String>> {
    let token = token.trim();
    let Some(name) = validate(token).await? else {
        return Ok(None);
    };
    sqlx::query(
        "INSERT INTO listenbrainz_links (user_id, username, token) VALUES ($1, $2, $3)
         ON CONFLICT (user_id) DO UPDATE SET username = EXCLUDED.username, token = EXCLUDED.token, linked_at = now()",
    )
    .bind(snowflake(user.get())?)
    .bind(&name)
    .bind(token)
    .execute(db)
    .await?;
    info!(user = %user, "ListenBrainz bağlandı");
    Ok(Some(name))
}

pub async fn unlink(db: &PgPool, user: UserId) -> anyhow::Result<bool> {
    Ok(sqlx::query("DELETE FROM listenbrainz_links WHERE user_id = $1").bind(snowflake(user.get())?).execute(db).await?.rows_affected() > 0)
}

/// MusicBrainz'te sanatçı + şarkı adı tam tutan kaydın kimliği. ListenBrainz'in kendi eşleştiricisi bazen
/// yanlış şarkıyı seçiyor ("Git" → "WOW"); kimliği biz verince o kayıt kullanılır.
async fn recording_mbid(client: &reqwest::Client, artist: &str, title: &str) -> Option<String> {
    let quote = |s: &str| format!("\"{}\"", s.replace(['"', '\\'], " "));
    let query = format!("artist:{} AND recording:{}", quote(artist), quote(title));
    let body: serde_json::Value = client
        .get("https://musicbrainz.org/ws/2/recording")
        .query(&[("query", query.as_str()), ("fmt", "json"), ("limit", "5")])
        .header("User-Agent", "AxBot/1.0 (Discord bot)")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    pick_recording(&body, artist, title)
}

/// Arama sonuçlarından adı ve sanatçısı (büyük/küçük harf ve Türkçe harf farkı gözetmeden) tutan ilk kayıt.
fn pick_recording(body: &serde_json::Value, artist: &str, title: &str) -> Option<String> {
    let norm = |s: &str| crate::games::hangman::tr_lower(s.trim());
    let (artist, title) = (norm(artist), norm(title));
    body.get("recordings")?.as_array()?.iter().find_map(|r| {
        let same_title = r.get("title")?.as_str().is_some_and(|t| norm(t) == title);
        let same_artist = r.get("artist-credit")?.as_array()?.iter().any(|a| a.get("name").and_then(|n| n.as_str()).is_some_and(|n| norm(n) == artist));
        (same_title && same_artist).then(|| r.get("id")?.as_str().map(str::to_owned)).flatten()
    })
}

fn listen_body(artist: &str, title: &str, listened_at: i64, mbid: Option<&str>) -> serde_json::Value {
    let mut info = serde_json::json!({ "submission_client": "AxBot", "media_player": "Discord" });
    if let Some(mbid) = mbid {
        info["recording_mbid"] = mbid.into();
    }
    serde_json::json!({
        "listen_type": "single",
        "payload": [{
            "listened_at": listened_at,
            "track_metadata": {
                "artist_name": artist,
                "track_name": title,
                "additional_info": info
            }
        }]
    })
}

async fn scrobble_all(db: &PgPool, users: &[UserId], artist: &str, title: &str, started: i64) {
    let Ok(ids) = users.iter().map(|u| snowflake(u.get())).collect::<Result<Vec<i64>, _>>() else {
        return;
    };
    let links: Vec<(i64, String)> = match sqlx::query_as("SELECT user_id, token FROM listenbrainz_links WHERE user_id = ANY($1)").bind(&ids).fetch_all(db).await {
        Ok(rows) => rows,
        Err(e) => {
            warn!(error = ?e, "ListenBrainz bağlantıları okunamadı");
            return;
        }
    };
    let Ok(client) = crate::net::fetch_client() else {
        return;
    };
    if links.is_empty() {
        return;
    }
    let mbid = recording_mbid(client, artist, title).await;
    let body = listen_body(artist, title, started, mbid.as_deref());
    for (user, token) in links {
        let sent = client
            .post(format!("{API}/submit-listens"))
            .header("Authorization", format!("Token {token}"))
            .json(&body)
            .timeout(Duration::from_secs(10))
            .send()
            .await;
        match sent.map(|r| r.status()) {
            Ok(status) if status.is_success() => debug!(user, "Dinleme ListenBrainz'e gönderildi"),
            // Token sıfırlandı ya da silindi: bağlantı kaldırılır.
            Ok(reqwest::StatusCode::UNAUTHORIZED) => {
                let _ = sqlx::query("DELETE FROM listenbrainz_links WHERE user_id = $1").bind(user).execute(db).await;
            }
            Ok(status) => debug!(user, %status, "ListenBrainz dinlemeyi almadı"),
            Err(e) => debug!(user, error = %e, "ListenBrainz'e ulaşılamadı"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_like_a_scrobbler() {
        assert_eq!(threshold(None), None);
        assert_eq!(threshold(Some(Duration::from_secs(29))), None);
        assert_eq!(threshold(Some(Duration::from_secs(60))), Some(Duration::from_secs(30)));
        assert_eq!(threshold(Some(Duration::from_secs(20 * 60))), Some(MAX_WAIT));
    }

    #[test]
    fn picks_only_an_exact_recording() {
        let body = serde_json::json!({ "recordings": [
            { "id": "wow", "title": "WOW", "artist-credit": [{ "name": "BLOK3" }] },
            { "id": "git", "title": "git", "artist-credit": [{ "name": "BLOK3" }] }
        ]});
        assert_eq!(pick_recording(&body, "BLOK3", "Git").as_deref(), Some("git"));
        assert_eq!(pick_recording(&body, "Blok3", "GİT").as_deref(), Some("git"));
        assert_eq!(pick_recording(&body, "Başkası", "Git"), None);
        assert_eq!(pick_recording(&body, "BLOK3", "Gel"), None);
    }

    #[test]
    fn turkish_caps_are_tidied() {
        assert_eq!(tidy_caps("GİT"), "Git");
        assert_eq!(tidy_caps("BİR DERDİM VAR"), "Bir Derdim Var");
        assert_eq!(tidy_caps("ŞIMARIK"), "Şımarık");
        assert_eq!(tidy_caps("BLOK3"), "BLOK3");
        assert_eq!(tidy_caps("I LOVE IT"), "I LOVE IT");
        assert_eq!(tidy_caps("Gidiyorum"), "Gidiyorum");
    }

    #[test]
    fn listen_matches_the_listenbrainz_format() {
        let body = listen_body("Tarkan", "Şımarık", 1_700_000_000, Some("abc"));
        assert_eq!(body["payload"][0]["track_metadata"]["additional_info"]["recording_mbid"], "abc");
        assert!(listen_body("a", "b", 1, None)["payload"][0]["track_metadata"]["additional_info"].get("recording_mbid").is_none());
        assert_eq!(body["listen_type"], "single");
        assert_eq!(body["payload"][0]["listened_at"], 1_700_000_000);
        assert_eq!(body["payload"][0]["track_metadata"]["artist_name"], "Tarkan");
        assert_eq!(body["payload"][0]["track_metadata"]["track_name"], "Şımarık");
    }
}

/// Gerçek PostgreSQL (sahte sunucu 1). Elle: `cargo test live_listens_sql -- --ignored --nocapture`
#[cfg(test)]
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir"]
    async fn live_listens_sql() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let config = crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 };
        let db = crate::db::connect(&config).await?;
        let guild = GuildId::new(1);
        let (a, b) = (UserId::new(1), UserId::new(2));
        sqlx::query("DELETE FROM music_listens WHERE guild_id = 1").execute(&db).await?;
        for _ in 0..3 {
            record(&db, guild, &[a, b], Some("Tarkan"), "Şımarık").await?;
        }
        record(&db, guild, &[a], Some("tarkan"), "Kuzu Kuzu").await?;
        record(&db, guild, &[b], Some("Sezen Aksu"), "Gülümse").await?;
        record(&db, guild, &[b], None, "Bilinmeyen Kayıt").await?;

        assert_eq!(who_listens(&db, guild, "TARKAN").await?, vec![(a, 4), (b, 3)]);
        assert_eq!(artists(&db, guild, "tar").await?.len(), 1);
        let mine = crowns(&db, guild, a).await?;
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].1, 4);
        // Sezen Aksu'yu 1 kez dinledi: taç için en az 3 gerekir.
        assert!(crowns(&db, guild, b).await?.is_empty());

        let w = week(&db, guild, Some(b)).await?;
        assert_eq!(w.total, 5);
        assert_eq!(w.artists.first().map(|x| x.1), Some(3));
        assert!(w.tracks.iter().any(|(t, _)| t == "Bilinmeyen Kayıt"));
        assert_eq!(week(&db, guild, None).await?.total, 9);
        sqlx::query("DELETE FROM music_listens WHERE guild_id = 1").execute(&db).await?;
        Ok(())
    }
}
