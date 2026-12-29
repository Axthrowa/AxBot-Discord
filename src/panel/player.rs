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
use super::{can_manage, translate};
use crate::i18n::Lang;
use crate::music::Music;
use crate::web::WebState;

/// Sayfada gösterilen en fazla sıradaki şarkı.
const QUEUE_SHOWN: usize = 50;
/// Bot sıraya şarkı eklerken ses kilidi birkaç saniye tutulabilir; istek o kadar beklemez.
const LOCK_LIMIT: Duration = Duration::from_secs(5);
/// Şarkıyı bulmak ve bazı şarkıları sarmak yt-dlp'yi bekler (çalma listesi okumanın kendi sınırı 60 sn).
const SLOW_LIMIT: Duration = Duration::from_secs(70);
const BUSY: &str = "Bot şu an meşgul; birkaç saniye sonra tekrar dene.";
const GONE: &str = "Bu şarkı artık çalmıyor ya da sırada değil.";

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
        "dongu": now.looping,
        "ses": (now.volume * 100.0).round() as u16,
        "sira": rows.take(QUEUE_SHOWN).collect::<Vec<_>>(),
        "toplam": tracks.len() - 1,
    }))
}

/// Sunucudaki çalarlar; `no` düğmelerin hangi çalara gideceğini söyler (0 = ana bot, 1 = yardımcı bot).
/// `note`: yapılan işin sonucu (ör. eklenen şarkı).
async fn status(state: &WebState, lang: Lang, guild_id: GuildId, note: Option<String>) -> Response {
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
        Ok(found) => Json(json!({ "calarlar": found, "mesaj": note.map(|n| translate::line(lang, &n)) })).into_response(),
        Err(_) => problem(lang, StatusCode::SERVICE_UNAVAILABLE, BUSY),
    }
}

fn problem(lang: Lang, status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "hata": translate::line(lang, text) }))).into_response()
}

async fn allowed(state: &WebState, headers: &HeaderMap, guild: u64) -> Result<(Session, GuildId), Box<Response>> {
    let refused = || Box::new(problem(Lang::Tr, StatusCode::FORBIDDEN, "Oturum doğrulanamadı; sayfayı yenileyip tekrar dene."));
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
        Ok((session, guild_id)) => status(&state, session.lang, guild_id, None).await,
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
    /// Ekranda görünen şarkı: bu arada şarkı değiştiyse yanlış şarkı geçilmez. `Ekle` için gerekmez (boş kimlik).
    #[serde(default, deserialize_with = "track_id")]
    id: Uuid,
    #[serde(flatten)]
    action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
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
    /// Çalan şarkıyı tekrarlar / tekrarı kapatır.
    Dongu(bool),
    /// Sıradakileri karıştırır (çalan yerinde kalır).
    Karistir,
    /// Çalan şarkıyı verilen saniyeye sarar.
    Sar(u64),
    /// Şarkı adı ya da bağlantı.
    Ekle(String),
}

/// `POST /panel/sunucu/{guild}/calan`: düğmeyi uygular ve yeni durumu döner.
pub async fn act(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Json(order): Json<Order>) -> Response {
    let (session, guild_id) = match allowed(&state, &headers, guild).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    if headers.get("X-CSRF").and_then(|v| v.to_str().ok()) != Some(session.csrf.as_str()) {
        return problem(session.lang, StatusCode::FORBIDDEN, "Oturum doğrulanamadı; sayfayı yenileyip tekrar dene.");
    }
    let Some(music) = players(&state).nth(order.no) else {
        return problem(session.lang, StatusCode::NOT_FOUND, "Şu an müzik çalmıyor.");
    };
    let mut note = None;
    if order.action == Action::Durdur {
        music.stop_and_leave(guild_id).await;
    } else {
        let limit = if matches!(order.action, Action::Sar(_) | Action::Ekle(_)) { SLOW_LIMIT } else { LOCK_LIMIT };
        let run = async {
            match &order.action {
                Action::Ekle(query) => add(&state, music, guild_id, &session, query).await.map(Some),
                Action::Sar(_) if !is_playing(music, guild_id, order.id).await => Err(GONE.to_owned()),
                Action::Sar(second) => music.seek_to(&state.http, guild_id, Duration::from_secs(*second)).await.map(|()| None),
                _ => match apply(music, guild_id, &order).await {
                    Ok(true) => Ok(None),
                    Ok(false) => Err(GONE.to_owned()),
                    Err(e) => {
                        warn!(guild = %guild_id, error = ?e, "Panel: müzik düğmesi uygulanamadı");
                        Err("Uygulanamadı; biraz sonra tekrar dene.".to_owned())
                    }
                },
            }
        };
        match tokio::time::timeout(limit, run).await {
            Ok(Ok(done)) => note = done.map(|n| plain(&n)),
            Ok(Err(reason)) => return problem(session.lang, StatusCode::CONFLICT, &plain(&reason)),
            Err(_) => return problem(session.lang, StatusCode::SERVICE_UNAVAILABLE, BUSY),
        }
        // Discord'daki kart da hemen değişsin; panel bunun için beklemez.
        let (music, http) = (music.clone(), std::sync::Arc::clone(&state.http));
        tokio::spawn(async move { music.refresh_card_now(&http, guild_id).await });
    }
    info!(user = %session.user, guild = %guild_id, action = ?order.action, "Panelden müzik yönetildi");
    status(&state, session.lang, guild_id, note).await
}

/// Müzik metinleri Discord biçimindedir (baştaki emoji, kalın yazı); panel düz yazı gösterir.
fn plain(text: &str) -> String {
    text.trim_start_matches(|c: char| !c.is_alphanumeric()).replace(['*', '`'], "")
}

async fn is_playing(music: &Music, guild_id: GuildId, id: Uuid) -> bool {
    match music.songbird().get(guild_id) {
        Some(call) => call.lock().await.queue().current().is_some_and(|c| c.uuid() == id),
        None => false,
    }
}

/// Şarkıyı botun bulunduğu ses kanalına ekler; bot seste değilse paneldeki kişinin kanalına girer.
async fn add(state: &WebState, music: &Music, guild_id: GuildId, session: &Session, query: &str) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() || query.chars().count() > 300 {
        return Err("Şarkı adı ya da bağlantı yaz (en fazla 300 karakter).".to_owned());
    }
    let own = || state.cache.guild(guild_id).and_then(|g| g.voice_states.get(&session.user)?.channel_id);
    let voice = music.channel_in(guild_id).await.or_else(own).ok_or("Önce Discord'da bir ses kanalına gir.")?;
    music.add_song(&state.http, guild_id, voice, None, session.user, query).await.map(|added| added.to_string())
}

/// `Ok(false)`: istenen şarkı artık orada değil.
async fn apply(music: &Music, guild_id: GuildId, order: &Order) -> anyhow::Result<bool> {
    match &order.action {
        Action::Cal => return Ok(music.jump_to(guild_id, order.id).await.is_some()),
        Action::Cikar => return Ok(music.remove_upcoming(guild_id, order.id).await.is_some()),
        Action::Ses(level) => {
            music.apply_volume(guild_id, f32::from((*level).min(150)) / 100.0).await;
            return Ok(true);
        }
        _ => {}
    }
    let Some(call) = music.songbird().get(guild_id) else {
        return Ok(false);
    };
    let handler = call.lock().await;
    let queue = handler.queue();
    let Some(current) = queue.current().filter(|c| c.uuid() == order.id) else {
        return Ok(false);
    };
    match order.action {
        Action::Duraklat => queue.pause()?,
        Action::Devam => queue.resume()?,
        Action::Gec => queue.skip()?,
        Action::Dongu(true) => current.enable_loop()?,
        Action::Dongu(false) => current.disable_loop()?,
        Action::Karistir => return Ok(crate::music::card::shuffle_upcoming(queue) > 0),
        // Bunlar yukarıda ya da `act` içinde uygulanır.
        Action::Durdur | Action::Ses(_) | Action::Cal | Action::Cikar | Action::Sar(_) | Action::Ekle(_) => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::Added;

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
        // Karıştırınca çalan yerinde kalır, şarkı kaybolmaz; eski ekrandan gelen istek karıştırmaz.
        assert!(!apply(&music, guild, &press(1, Action::Karistir)).await?);
        assert!(apply(&music, guild, &press(0, Action::Karistir)).await?);
        let mut mixed = titles().await;
        assert_eq!(mixed.remove(0), "bir");
        mixed.sort();
        assert_eq!(mixed, ["dört", "iki"]);
        assert!(is_playing(&music, guild, ids[0]).await && !is_playing(&music, guild, ids[1]).await);
        Ok(())
    }

    #[test]
    fn answers_in_the_session_language() {
        let english = |added: Added| translate::line(Lang::En, &plain(&added.to_string()));
        assert_eq!(english(Added::Song { title: "Tarkan - Şımarık".into(), position: 3 }), "Added to the queue (#3): Tarkan - Şımarık");
        assert_eq!(english(Added::Song { title: "Tarkan".into(), position: 0 }), "Playing: Tarkan");
        let list = |skipped, cut| Added::List { name: "Yaz 2026".into(), songs: 12, skipped, cut };
        assert_eq!(plain(&list(0, false).to_string()), "Yaz 2026 listesinden 12 şarkı eklendi.");
        assert_eq!(english(list(0, true)), "Yaz 2026: 12 songs added. The queue filled up, so not the whole list was added.");
        assert_eq!(english(list(3, false)), "Yaz 2026: 12 songs added. 3 were skipped (blocked or too long).");
        assert_eq!(english(list(3, true)), "Yaz 2026: 12 songs added. 3 were skipped (blocked or too long). The queue filled up, so not the whole list was added.");
        assert_eq!(translate::line(Lang::En, GONE), "This song is no longer playing or in the queue.");
        assert_eq!(translate::line(Lang::Tr, GONE), GONE);
    }

    #[test]
    fn reads_the_buttons() -> anyhow::Result<()> {
        let id = "67e55044-10b1-426f-9247-bb680e5fe0c8";
        let read = |rest: &str| serde_json::from_str::<Order>(&format!("{{\"no\":0,\"id\":\"{id}\",{rest}}}")).map(|o| o.action);
        assert_eq!(read("\"eylem\":\"gec\"")?, Action::Gec);
        assert_eq!(read("\"eylem\":\"ses\",\"deger\":80")?, Action::Ses(80));
        assert_eq!(read("\"eylem\":\"dongu\",\"deger\":true")?, Action::Dongu(true));
        assert_eq!(read("\"eylem\":\"sar\",\"deger\":95")?, Action::Sar(95));
        // Müzik çalmıyorken eklemede şarkı kimliği yoktur.
        let add: Order = serde_json::from_str("{\"no\":0,\"eylem\":\"ekle\",\"deger\":\"tarkan\"}")?;
        assert_eq!((add.action, add.id), (Action::Ekle("tarkan".to_owned()), Uuid::nil()));
        assert!(read("\"eylem\":\"ses\"").is_err());
        assert!(read("\"eylem\":\"baska\"").is_err());
        Ok(())
    }
}
