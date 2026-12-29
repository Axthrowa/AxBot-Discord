//! Bot yeniden başlayınca müzik kaldığı yerden sürer.
//!
//! Bot çoğunlukla doğrudan sonlandırılarak kapanır, bu yüzden kapanışta değil çalarken saklanır: 10 saniyede bir
//! şarkının konumu (birkaç bayt), sıra ise yalnız değişince Redis'e yazılır. Açılışta kayıt 10 dakikadan yeniyse ve ses
//! kanalında hâlâ dinleyen varsa bot kanala girer, sırayı kurar ve şarkıyı kaldığı yere sarar.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::{Cache, ChannelId, GuildId, Http, MessageId, UserId};
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use songbird::input::Input;
use songbird::tracks::{LoopState, PlayMode};
use tracing::{debug, info, warn};

use super::{extra, filters, humans_in, playlists, Music, Shared, TrackInfo};

const EVERY: Duration = Duration::from_secs(10);
/// Bundan eski kayıt sürdürülmez.
const KEEP_SECS: i64 = 600;
/// Şarkının başında kalındıysa sarmaya gerek yok.
const MIN_SEEK: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Song {
    title: String,
    url: Option<String>,
    secs: Option<u64>,
    thumbnail: Option<String>,
    requester: u64,
    spotify_url: Option<String>,
    artist: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    voice: u64,
    text: Option<u64>,
    /// Son şarkı kartı (kanal, mesaj): yenisi gelince silinir.
    card: Option<(u64, u64)>,
    filter: u8,
    looping: bool,
    paused: bool,
    /// İlki çalan şarkıdır.
    songs: Vec<Song>,
}

enum State {
    /// Müzik yok: kayıt silinir.
    Gone,
    /// Şu an okunamadı: kayda dokunulmaz.
    Unknown,
    Playing(Saved, Duration),
}

fn key(who: &str, guild: GuildId) -> String {
    format!("muzik:devam:{who}:{guild}")
}

/// `who`: çaların kalıcı adı (ana / yardımcı bot). `members`: ana botun önbelleği (üyelerin bot olup olmadığını bilir).
pub fn spawn(music: Music, who: &'static str, http: Arc<Http>, cache: Arc<Cache>, members: Arc<Cache>) {
    let Some(redis) = music.redis.clone() else { return };
    tokio::spawn(async move {
        crate::supervise::round("müziği sürdürme", Duration::from_secs(180), restore_all(&music, who, &http, &cache, &members, &redis)).await;
        let mut known = HashMap::new();
        let mut ticker = tokio::time::interval(EVERY);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                // Durdurulan müziğin kaydı hemen silinir: bot o anda kapanırsa açılışta yeniden başlamasın.
                () = music.stopped.notified() => {}
            }
            crate::supervise::round("müzik sırasını saklama", Duration::from_secs(60), save_round(&music, who, &redis, &mut known)).await;
        }
    });
}

// ===================== Saklama =====================

async fn save_round(music: &Music, who: &str, redis: &ConnectionManager, known: &mut HashMap<GuildId, Saved>) {
    let guilds: HashSet<GuildId> = music.tracks.iter().map(|t| t.guild_id).chain(known.keys().copied()).collect();
    for guild in guilds {
        let mut conn = redis.clone();
        let key = key(who, guild);
        let result: redis::RedisResult<()> = match state(music, guild).await {
            State::Unknown => continue,
            State::Gone => {
                known.remove(&guild);
                redis::cmd("DEL").arg(&key).query_async(&mut conn).await
            }
            State::Playing(saved, at) => {
                let mut pipe = redis::pipe();
                if known.get(&guild) != Some(&saved) {
                    let Ok(json) = serde_json::to_string(&saved) else { continue };
                    pipe.hset(&key, "sira", json).ignore();
                }
                pipe.hset(&key, "konum", at.as_secs()).ignore().expire(&key, KEEP_SECS).ignore();
                let result = pipe.query_async(&mut conn).await;
                if result.is_ok() {
                    known.insert(guild, saved);
                }
                result
            }
        };
        if let Err(e) = result {
            debug!(guild = %guild, error = %e, "Müzik sırası saklanamadı");
        }
    }
}

async fn state(music: &Music, guild: GuildId) -> State {
    let Some(call) = music.songbird.get(guild) else { return State::Gone };
    // Yeniden bağlanırken kısa süre kanalda görünmez.
    if music.rejoining.contains_key(&guild) {
        return State::Unknown;
    }
    let (queue, voice) = {
        let call = call.lock().await;
        (call.queue().clone(), call.current_channel())
    };
    let (Some(current), Some(voice)) = (queue.current(), voice) else { return State::Gone };
    let Ok(now) = super::track_state(&current).await else { return State::Unknown };
    let Some(playing) = music.track_info(current.uuid()) else { return State::Unknown };
    // Otomatik çalmanın sıraya koyduğu dolgu saklanmaz; açılışta yenisi seçilir.
    let upcoming = queue.current_queue().into_iter().skip(1).filter(|t| !music.autoplayed.contains(&t.uuid()));
    let songs: Vec<Song> = std::iter::once(playing.clone()).chain(upcoming.filter_map(|t| music.track_info(t.uuid()))).filter_map(|t| song(&t)).collect();
    // Çalan şey saklanamıyorsa (seslendirme) kısadır; önceki kayıt kalır.
    if song(&playing).is_none() {
        return State::Unknown;
    }
    let at = music.track_position(guild, now.position, &playing);
    let saved = Saved {
        voice: voice.0.get(),
        text: music.text_channels.get(&guild).map(|c| c.get()),
        card: music.cards.get(&guild).map(|c| (c.0.get(), c.1.get())),
        filter: music.filters.get(&guild).map_or(0, |f| f.code()),
        looping: now.loops != LoopState::default(),
        paused: matches!(now.playing, PlayMode::Pause),
        songs,
    };
    State::Playing(saved, at)
}

/// Yeniden açılabilen şarkı: bağlantısı (ya da arama metni) olan ya da bilinen bir radyo.
fn song(info: &TrackInfo) -> Option<Song> {
    if info.url.is_none() && extra::Station::by_title(&info.title).is_none() {
        return None;
    }
    Some(Song {
        title: info.title.clone(),
        url: info.url.clone(),
        secs: info.duration.map(|d| d.as_secs()),
        thumbnail: info.thumbnail.clone(),
        requester: info.requester.get(),
        spotify_url: info.spotify_url.clone(),
        artist: info.artist.clone(),
    })
}

// ===================== Sürdürme =====================

async fn restore_all(music: &Music, who: &str, http: &Arc<Http>, cache: &Cache, members: &Cache, redis: &ConnectionManager) {
    let mut conn = redis.clone();
    let prefix = format!("muzik:devam:{who}:");
    let keys: Vec<String> = redis::cmd("KEYS").arg(format!("{prefix}*")).query_async(&mut conn).await.unwrap_or_default();
    let guilds = keys.iter().filter_map(|k| k.strip_prefix(&prefix)?.parse::<u64>().ok().filter(|id| *id != 0)).map(GuildId::new);
    futures_util::future::join_all(guilds.map(|guild| async move {
        if let Err(e) = restore(music, who, http, cache, members, redis, guild).await {
            warn!(guild = %guild, error = ?e, "Müzik kaldığı yerden sürdürülemedi");
        }
    }))
    .await;
}

async fn restore(music: &Music, who: &str, http: &Arc<Http>, cache: &Cache, members: &Cache, redis: &ConnectionManager, guild: GuildId) -> anyhow::Result<()> {
    let ready = || cache.guild(guild).is_some() && members.guild(guild).is_some();
    for _ in 0..60 {
        if ready() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let mut conn = redis.clone();
    let key = key(who, guild);
    let (saved, at): (Option<String>, Option<u64>) = redis::cmd("HMGET").arg(&key).arg("sira").arg("konum").query_async(&mut conn).await?;
    // Önce silinir: botu düşüren bir şarkı her açılışta yeniden denenmesin.
    let _: () = redis::cmd("DEL").arg(&key).query_async(&mut conn).await?;
    let Some(saved) = saved.filter(|_| ready()) else { return Ok(()) };
    let saved: Saved = serde_json::from_str(&saved)?;
    let voice = ChannelId::new(saved.voice.max(1));
    let mut items = items(music, guild, &saved.songs);
    let listened = humans_in(members, guild, voice) > 0 || music.settings(guild).always_on;
    // Bu arada biri şarkı açtıysa ona karışılmaz.
    if !listened || items.is_empty() || music.songbird.get(guild).is_some() {
        info!(guild = %guild, listened, "Önceki müzik sürdürülmedi");
        return Ok(());
    }
    items.truncate(super::MAX_QUEUE);
    let count = items.len();
    let at = Duration::from_secs(at.unwrap_or(0));
    let seek = at >= MIN_SEEK && items.first().is_some_and(|(_, first)| first.url.is_some() && music.refused(first).is_none());
    music.set_filter(guild, filters::Filter::from_code(saved.filter));
    let text = ChannelId::new(saved.text.unwrap_or(saved.voice).max(1));
    if music.enqueue_many(Arc::clone(http), guild, voice, text, items).await?.added == 0 {
        return Ok(());
    }
    if seek {
        if let Err(e) = music.seek_to(http, guild, at).await {
            debug!(guild = %guild, error = %e, "Şarkı kaldığı yere sarılamadı, baştan çalıyor");
        }
    }
    if let Some(call) = music.songbird.get(guild) {
        let current = call.lock().await.queue().current();
        if let Some(current) = current {
            if saved.looping {
                current.enable_loop()?;
            }
            if saved.paused {
                current.pause()?;
            }
        }
    }
    info!(guild = %guild, songs = count, at = at.as_secs(), "Müzik kaldığı yerden sürüyor");
    if let Some((channel, message)) = saved.card.filter(|c| c.0 != 0 && c.1 != 0) {
        music.cards.insert(guild, (ChannelId::new(channel), MessageId::new(message)));
    }
    Shared::post_card(Arc::clone(&music.0), Arc::clone(http), guild).await;
    Ok(())
}

fn items(music: &Music, guild: GuildId, songs: &[Song]) -> Vec<(Input, TrackInfo)> {
    songs
        .iter()
        .filter_map(|song| {
            let requester = UserId::new(song.requester.max(1));
            let (input, info) = match song.url.as_deref() {
                Some(url) => {
                    let search = url.strip_prefix("ytsearch1:");
                    let track = playlists::SavedTrack { title: search.unwrap_or(&song.title).to_owned(), url: search.is_none().then(|| url.to_owned()), secs: song.secs };
                    music.saved_inputs(vec![track], requester, guild).pop()?
                }
                None => {
                    let station = extra::Station::by_title(&song.title)?;
                    (music.radio_input(&station), TrackInfo::radio(&station, requester, guild))
                }
            };
            let info = TrackInfo {
                title: song.title.clone(),
                url: song.url.clone(),
                duration: song.secs.map(Duration::from_secs),
                thumbnail: song.thumbnail.clone(),
                spotify_url: song.spotify_url.clone(),
                artist: song.artist.clone(),
                ..info
            };
            Some((input, info))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queue_survives_a_restart() -> anyhow::Result<()> {
        let guild = GuildId::new(5);
        let music = Music::new(songbird::Songbird::serenity(), reqwest::Client::new());
        let info = |title: &str, url: Option<&str>| TrackInfo {
            guild_id: guild,
            title: title.to_owned(),
            url: url.map(str::to_owned),
            duration: Some(Duration::from_secs(200)),
            thumbnail: Some("https://i.ytimg.com/x.jpg".to_owned()),
            requester: UserId::new(7),
            announce: true,
            spotify_url: None,
            artist: Some("Tarkan".to_owned()),
            filter: Default::default(),
        };
        let playing = [
            info("Şımarık", Some("https://youtu.be/cpp69ghR1IM")),
            info("Dudu", Some("ytsearch1:Tarkan - Dudu")),
            info("📻 Metro FM", None),
            info("🗣️ Ali: merhaba", None),
        ];
        let songs: Vec<Song> = playing.iter().filter_map(song).collect();
        assert_eq!(songs.len(), 3, "seslendirme saklanmaz");
        let songs: Vec<Song> = serde_json::from_str(&serde_json::to_string(&songs)?)?;
        let restored: Vec<TrackInfo> = items(&music, guild, &songs).into_iter().map(|(_, info)| info).collect();
        for (before, after) in playing.iter().zip(&restored) {
            assert_eq!((&before.title, &before.url, before.duration, before.requester), (&after.title, &after.url, after.duration, after.requester));
            assert_eq!((&before.thumbnail, &before.artist, after.announce), (&after.thumbnail, &after.artist, false));
        }
        assert_eq!(restored.len(), 3);
        // Bağlantı kapanınca kayıt silinir; ses kanalı yokken kayıt yazılmaz.
        assert!(matches!(state(&music, guild).await, State::Gone));
        Ok(())
    }

    #[test]
    fn filters_keep_their_code() {
        use filters::Filter;
        for filter in [Filter::Off, Filter::Bass, Filter::Nightcore, Filter::Vaporwave, Filter::EightD] {
            assert_eq!(Filter::from_code(filter.code()), filter);
        }
    }
}
