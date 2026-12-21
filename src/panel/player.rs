//! Canlı müzik kumandası: müzik modülünün "Şu an çalan" sekmesi. Durum JSON olarak okunur, düğmeler JSON olarak
//! gönderilir; Discord'da bir şey değişince `MusicChange` olayı gelir ve sayfa durumu yeniden okur (bkz. shell.js).

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use poise::serenity_prelude::GuildId;
use serde_json::{json, Value};
use tracing::{info, warn};
use uuid::Uuid;

use super::auth::{self, Session};
use super::can_manage;
use crate::music::Music;
use crate::web::WebState;

/// Sayfada gösterilen en fazla sıradaki şarkı.
const QUEUE_SHOWN: usize = 50;
/// Bot sıraya şarkı eklerken ses kilidi birkaç saniye tutulabilir; istek o kadar beklemez.
const LOCK_LIMIT: Duration = Duration::from_secs(5);

fn players(state: &WebState) -> impl Iterator<Item = &Music> {
    std::iter::once(&state.music).chain(state.music_helper.as_ref())
}

async fn view(state: &WebState, music: &Music, guild_id: GuildId) -> Option<Value> {
    let (_, now) = music.card_state(guild_id).await?;
    let tracks = music.queued(guild_id).await;
    let channel = music.channel_in(guild_id).await;
    let guild = state.cache.guild(guild_id)?;
    let mut rows = tracks.iter().map(|(id, t)| {
        json!({
            "id": id.to_string(),
            "ad": t.title,
            "adres": t.url,
            "sure": t.duration.map(|d| d.as_secs()),
            "isteyen": guild.members.get(&t.requester).map(|m| m.display_name().to_owned()),
        })
    });
    let current = rows.next()?;
    Some(json!({
        "kanal": channel.and_then(|c| guild.channels.get(&c)).map(|c| c.name.clone()),
        "calan": current,
        "konum": now.position.as_secs(),
        "hiz": now.speed,
        "durdu": now.paused,
        "ses": (now.volume * 100.0).round() as u16,
        "sira": rows.take(QUEUE_SHOWN).collect::<Vec<_>>(),
        "toplam": tracks.len() - 1,
    }))
}

/// Sunucudaki çalarlar; `no` düğmelerin hangi çalara gideceğini söyler (0 = ana bot, 1 = yardımcı bot).
async fn status(state: &WebState, guild_id: GuildId) -> Response {
    let read = async {
        let mut out = Vec::new();
        for (no, music) in players(state).enumerate() {
            if let Some(Value::Object(mut player)) = view(state, music, guild_id).await {
                player.insert("no".to_owned(), no.into());
                out.push(player);
            }
        }
        out
    };
    match tokio::time::timeout(LOCK_LIMIT, read).await {
        Ok(found) => Json(json!({ "calarlar": found })).into_response(),
        Err(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "Bot şu an meşgul; birkaç saniye sonra tekrar dene."),
    }
}

fn problem(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "hata": text }))).into_response()
}

async fn allowed(state: &WebState, headers: &HeaderMap, guild: u64) -> Result<(Session, GuildId), Box<Response>> {
    let refused = || Box::new(problem(StatusCode::FORBIDDEN, "Oturum doğrulanamadı; sayfayı yenileyip tekrar dene."));
    let session = auth::session(state, headers).await.ok_or_else(refused)?;
    let guild_id = (guild != 0).then(|| GuildId::new(guild)).ok_or_else(refused)?;
    if !can_manage(state, session.user, guild_id).await {
        return Err(refused());
    }
    Ok((session, guild_id))
}

/// `GET /panel/sunucu/{guild}/calan`
pub async fn show(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    match allowed(&state, &headers, guild).await {
        Ok((_, guild_id)) => status(&state, guild_id).await,
        Err(response) => *response,
    }
}

fn track_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
    let text = <String as serde::Deserialize>::deserialize(d)?;
    Uuid::parse_str(&text).map_err(serde::de::Error::custom)
}

#[derive(serde::Deserialize)]
pub struct Order {
    no: usize,
    /// Ekranda görünen şarkı: bu arada şarkı değiştiyse yanlış şarkı geçilmez.
    #[serde(deserialize_with = "track_id")]
    id: Uuid,
    #[serde(flatten)]
    action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "eylem", content = "deger", rename_all = "snake_case")]
enum Action {
    Duraklat,
    Devam,
    Gec,
    /// Müziği bitirir ve ses kanalından ayrılır.
    Durdur,
    /// Yüzde (en çok 150).
    Ses(u16),
    /// Sıradaki `id` şarkısını hemen çalar.
    Cal,
    /// `id` şarkısını sıradan çıkarır.
    Cikar,
}

/// `POST /panel/sunucu/{guild}/calan`: düğmeyi uygular ve yeni durumu döner.
pub async fn act(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Json(order): Json<Order>) -> Response {
    let (session, guild_id) = match allowed(&state, &headers, guild).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    if headers.get("X-CSRF").and_then(|v| v.to_str().ok()) != Some(session.csrf.as_str()) {
        return problem(StatusCode::FORBIDDEN, "Oturum doğrulanamadı; sayfayı yenileyip tekrar dene.");
    }
    let Some(music) = players(&state).nth(order.no) else {
        return problem(StatusCode::NOT_FOUND, "Şu an müzik çalmıyor.");
    };
    if order.action == Action::Durdur {
        music.stop_and_leave(guild_id).await;
    } else {
        match tokio::time::timeout(LOCK_LIMIT, apply(music, guild_id, &order)).await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return problem(StatusCode::CONFLICT, "Bu şarkı artık çalmıyor ya da sırada değil."),
            Ok(Err(e)) => {
                warn!(guild = %guild_id, error = ?e, "Panel: müzik düğmesi uygulanamadı");
                return problem(StatusCode::INTERNAL_SERVER_ERROR, "Uygulanamadı; biraz sonra tekrar dene.");
            }
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "Bot şu an meşgul; birkaç saniye sonra tekrar dene."),
        }
        // Discord'daki kart da hemen değişsin; panel bunun için beklemez.
        let (music, http) = (music.clone(), std::sync::Arc::clone(&state.http));
        tokio::spawn(async move { music.refresh_card_now(&http, guild_id).await });
    }
    info!(user = %session.user, guild = %guild_id, action = ?order.action, "Panelden müzik yönetildi");
    status(&state, guild_id).await
}

/// `Ok(false)`: istenen şarkı artık orada değil.
async fn apply(music: &Music, guild_id: GuildId, order: &Order) -> anyhow::Result<bool> {
    match order.action {
        Action::Cal => return Ok(music.jump_to(guild_id, order.id).await.is_some()),
        Action::Cikar => return Ok(music.remove_upcoming(guild_id, order.id).await.is_some()),
        Action::Ses(level) => {
            music.apply_volume(guild_id, f32::from(level.min(150)) / 100.0).await;
            return Ok(true);
        }
        Action::Duraklat | Action::Devam | Action::Gec | Action::Durdur => {}
    }
    let Some(call) = music.songbird().get(guild_id) else {
        return Ok(false);
    };
    let handler = call.lock().await;
    let queue = handler.queue();
    if queue.current().is_none_or(|c| c.uuid() != order.id) {
        return Ok(false);
    }
    match order.action {
        Action::Duraklat => queue.pause()?,
        Action::Devam => queue.resume()?,
        _ => queue.skip()?,
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn buttons_only_touch_the_song_on_screen() -> anyhow::Result<()> {
        let guild = GuildId::new(5);
        let music = Music::test_queue(guild, &["bir", "iki", "üç", "dört"]).await?;
        let titles = || async { music.queued(guild).await.into_iter().map(|(_, t)| t.title).collect::<Vec<_>>() };
        let ids: Vec<Uuid> = music.queued(guild).await.into_iter().map(|(id, _)| id).collect();
        let press = |index: usize, action| Order { no: 0, id: ids[index], action };

        assert!(apply(&music, guild, &press(2, Action::Cikar)).await?);
        assert_eq!(titles().await, ["bir", "iki", "dört"]);
        // Çalan şarkı sıradan çıkarılamaz; çıkarılmış şarkı ikinci kez bulunmaz.
        assert!(!apply(&music, guild, &press(0, Action::Cikar)).await?);
        assert!(!apply(&music, guild, &press(2, Action::Cal)).await?);
        // Ekranda eski şarkı görünüyorsa geç / duraklat uygulanmaz.
        assert!(!apply(&music, guild, &press(1, Action::Gec)).await?);
        assert!(!apply(&music, guild, &press(1, Action::Duraklat)).await?);
        assert!(apply(&music, guild, &press(0, Action::Ses(400))).await?);
        assert_eq!(music.volume_of(guild), 1.5);
        assert_eq!(titles().await, ["bir", "iki", "dört"]);
        Ok(())
    }

    #[test]
    fn reads_the_buttons() -> anyhow::Result<()> {
        let id = "67e55044-10b1-426f-9247-bb680e5fe0c8";
        let read = |rest: &str| serde_json::from_str::<Order>(&format!("{{\"no\":0,\"id\":\"{id}\",{rest}}}")).map(|o| o.action);
        assert_eq!(read("\"eylem\":\"gec\"")?, Action::Gec);
        assert_eq!(read("\"eylem\":\"ses\",\"deger\":80")?, Action::Ses(80));
        assert!(read("\"eylem\":\"ses\"").is_err());
        assert!(read("\"eylem\":\"baska\"").is_err());
        Ok(())
    }
}
