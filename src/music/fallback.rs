//! YouTube botu engellediğinde ("bot musun", veri merkezi IP'lerinde sık) aynı şarkıyı SoundCloud'da bulup çalar.
//!
//! Engel görülünce bir süre YouTube'a hiç sorulmaz (her şarkıda birkaç başarısız deneme beklenmesin); süre her yeni
//! engelde iki katına çıkar, YouTube'dan bir şarkı çalınınca sıfırlanır.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use dashmap::DashMap;
use songbird::input::{AudioStream, AudioStreamError, YoutubeDl};
use symphonia::core::io::MediaSource;
use tracing::{info, warn};

use super::{filters, prefetch, tidy, TrackInfo};

const FIRST_PAUSE_SECS: i64 = 10 * 60;
const LONGEST_PAUSE_SECS: i64 = 2 * 3600;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(20);
const RESULTS: usize = 8;
const KNOWN_MAX: usize = 2000;
/// Yalnız abonelere açık şarkıların SoundCloud önizlemesi 30 saniyedir.
const PREVIEW_SECS: f64 = 31.0;
/// Aranan adda yoksa sonucu başka bir kayıt yapan sözcükler (`plain` biçiminde).
const VARIANTS: &[&str] = &[
    "remix", "cover", "karaoke", "live", "canli", "konser", "slowed", "reverb", "sped", "speed", "nightcore", "instrumental", "enstrumantal",
    "akustik", "acoustic", "mashup", "8d", "vs", "edit", "parodi", "mix", "bootleg", "preview", "kesit",
];

/// YouTube engelinin süresi.
pub struct Block {
    until: AtomicI64,
    pause: AtomicI64,
}

/// Ses adresi alınamıyor (çalma).
pub static PLAYBACK: Block = Block::new();
/// Bütün yt-dlp istemcileri engelli (bağlantı ve arama çözme).
pub static CLIENTS: Block = Block::new();

fn next_pause(last: i64) -> i64 {
    (last * 2).clamp(FIRST_PAUSE_SECS, LONGEST_PAUSE_SECS)
}

impl Block {
    const fn new() -> Self {
        Self { until: AtomicI64::new(0), pause: AtomicI64::new(0) }
    }

    pub fn active(&self) -> bool {
        chrono::Utc::now().timestamp() < self.until.load(Ordering::Relaxed)
    }

    pub fn note(&self) {
        // Aynı anda engellenen şarkılar süreyi tek engel için birkaç kez katlamasın.
        if self.active() {
            return;
        }
        let pause = next_pause(self.pause.load(Ordering::Relaxed));
        self.pause.store(pause, Ordering::Relaxed);
        self.until.store(chrono::Utc::now().timestamp() + pause, Ordering::Relaxed);
        warn!(dakika = pause / 60, "YouTube botu engelledi; şarkılar bu süre SoundCloud'da aranacak");
    }

    pub fn clear(&self) {
        self.until.store(0, Ordering::Relaxed);
        self.pause.store(0, Ordering::Relaxed);
    }
}

/// Engel sürerken YouTube'a sorulmadan dönen hata; `is_block` bunu da tanır.
pub const BLOCKED: &str = "YouTube engeli sürüyor (not a bot)";

/// Bu IP'ye konmuş bot engeli mi? Yaş sınırı hatası da "Sign in to confirm" ile başlar ama yalnız o videoyu ilgilendirir.
pub fn is_block(error: &str) -> bool {
    error.contains("not a bot")
}

/// Ses YouTube'dan mı gelecek (video bağlantısı ya da arama metni)?
pub fn is_youtube(target: &str) -> bool {
    !target.starts_with("http") || super::extra::youtube_video_id(target).is_some()
}

/// Aranan şarkı.
#[derive(Debug, Clone)]
pub struct Song {
    /// Sıradaki adresi (`TrackInfo::url`): bulunan karşılık bununla hatırlanır.
    pub url: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub duration: Option<Duration>,
}

impl Song {
    pub fn of(info: &TrackInfo) -> Self {
        Self { url: info.url.clone(), title: info.title.clone(), artist: info.artist.clone(), duration: info.duration }
    }

    /// (sanatçı kısmı, şarkı kısmı); ad "Sanatçı - Şarkı" biçiminde değilse kanal adı sanatçı sayılır.
    fn parts(&self) -> (String, String) {
        let title = without_brackets(&tidy::tidy(&self.title));
        match title.split_once(" - ") {
            Some((artist, song)) if !words(artist).is_empty() && !words(song).is_empty() => (artist.trim().to_owned(), song.trim().to_owned()),
            _ => {
                let channel = self.artist.as_deref().unwrap_or_default();
                (channel.trim_end_matches(" - Topic").trim_end_matches("VEVO").trim().to_owned(), title)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub url: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration: Option<Duration>,
}

/// "(feat. X)", "[2004]" gibi ekler SoundCloud'daki adda çoğunlukla yoktur.
fn without_brackets(title: &str) -> String {
    let mut depth = 0u32;
    let kept: String = title
        .chars()
        .filter(|c| match c {
            '(' | '[' => {
                depth += 1;
                false
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect();
    if words(&kept).is_empty() { title.to_owned() } else { kept.split_whitespace().collect::<Vec<_>>().join(" ") }
}

/// SoundCloud'da adlar çoğu kez Türkçe harfsiz yazılır: "Şımarık" = "simarik".
fn words(text: &str) -> Vec<String> {
    let plain: String = tidy::fold(text)
        .chars()
        .map(|c| match c {
            'ş' => 's',
            'ç' => 'c',
            'ğ' => 'g',
            'ö' => 'o',
            'ü' => 'u',
            'â' => 'a',
            other => other,
        })
        .filter(|c| !matches!(c, '\'' | '’'))
        .collect();
    plain.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// Sonuçlardan aynı şarkı olanı seçer: ad tutmalı, başka bir sürüm ya da önizleme olmamalı, süresi yakın olmalı.
fn pick(song: &Song, hits: Vec<Hit>) -> Option<Hit> {
    let (artist, name) = song.parts();
    let (artist, name, asked) = (words(&artist), words(&name), words(&song.title));
    let far = |hit: &Hit| -> f64 {
        match (song.duration, hit.duration) {
            (Some(want), Some(got)) => (want.as_secs_f64() - got.as_secs_f64()).abs(),
            _ => 0.0,
        }
    };
    let fits = |hit: &Hit| {
        let title = words(&hit.title);
        let uploader = hit.uploader.as_deref().map(words).unwrap_or_default();
        let missing = name.iter().filter(|w| !title.contains(w)).count();
        let known_artist = artist.is_empty() || artist.iter().any(|w| title.contains(w) || uploader.contains(w));
        let variant = title.iter().any(|w| VARIANTS.contains(&w.as_str()) && !asked.contains(w));
        let Some(length) = hit.duration.map(|d| d.as_secs_f64()) else { return false };
        let length_ok = match song.duration.map(|d| d.as_secs_f64()) {
            // Klip ile albüm kaydı farklı uzunlukta olabilir (Şımarık: 192 / 235 sn); önizleme ve uzun karışım elenir.
            Some(want) => (0.65..=1.5).contains(&(length / want)),
            None => length > PREVIEW_SECS,
        };
        missing <= name.len() / 4 && known_artist && !variant && length_ok
    };
    // `min_by` eşitlikte ilkini seçer: süre bilinmiyorsa SoundCloud'un sırası geçerlidir.
    hits.into_iter().filter(fits).min_by(|a, b| far(a).total_cmp(&far(b)))
}

fn parse(output: &str) -> Vec<Hit> {
    output
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|v| {
            Some(Hit {
                url: v["webpage_url"].as_str().filter(|u| u.starts_with("https://soundcloud.com/"))?.to_owned(),
                title: v["title"].as_str()?.to_owned(),
                uploader: v["uploader"].as_str().map(str::to_owned),
                duration: v["duration"].as_f64().and_then(|d| Duration::try_from_secs_f64(d).ok()),
            })
        })
        .collect()
}

/// Sıradaki adres → SoundCloud karşılığı (sarma, döngü ve yeniden çalma yeniden aramasın).
static KNOWN: LazyLock<DashMap<String, Hit>> = LazyLock::new(DashMap::new);

/// Engel sürerken bu adresin yerine çalınan SoundCloud kaydı.
pub fn playing(url: &str) -> Option<Hit> {
    if !PLAYBACK.active() {
        return None;
    }
    KNOWN.get(url).map(|hit| hit.clone())
}

/// Şarkıyı SoundCloud'da arar.
pub async fn find(song: &Song) -> Option<Hit> {
    if let Some(hit) = song.url.as_deref().and_then(|url| KNOWN.get(url)) {
        return Some(hit.clone());
    }
    let (artist, name) = song.parts();
    let query = format!("{artist} {name}").replace(['\n', '\r'], " ");
    let output = tokio::time::timeout(
        SEARCH_TIMEOUT,
        tokio::process::Command::new(filters::ytdlp())
            .args(["-q", "--no-warnings", "--flat-playlist", "-j"])
            .arg(format!("scsearch{RESULTS}:{}", query.trim()))
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let hits = match output {
        Ok(Ok(out)) if out.status.success() => parse(&String::from_utf8_lossy(&out.stdout)),
        Ok(Ok(out)) => {
            warn!(error = %String::from_utf8_lossy(&out.stderr).trim(), "SoundCloud araması başarısız");
            return None;
        }
        Ok(Err(e)) => {
            warn!(error = %e, "yt-dlp çalıştırılamadı");
            return None;
        }
        Err(_) => {
            warn!("SoundCloud araması zaman aşımına uğradı");
            return None;
        }
    };
    let found = pick(song, hits);
    match &found {
        Some(hit) => info!(title = %song.title, soundcloud = %hit.url, "Şarkı SoundCloud'da bulundu"),
        None => warn!(title = %song.title, "Şarkının SoundCloud'da uygun kaydı yok"),
    }
    if let (Some(url), Some(hit)) = (&song.url, &found) {
        // shortcut: dolunca hepsi silinir; çok sunucuda LRU'ya geçilmeli.
        if KNOWN.len() >= KNOWN_MAX {
            KNOWN.clear();
        }
        KNOWN.insert(url.clone(), hit.clone());
    }
    found
}

/// Engellenen şarkının sesini SoundCloud'dan açar; bulunamazsa YouTube'un hatası döner.
pub async fn open(song: &Song, blocked: AudioStreamError) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    let Some(hit) = find(song).await else { return Err(blocked) };
    let http = crate::net::plain_client().map_err(|e| AudioStreamError::Fail(e.into()))?.clone();
    let source = YoutubeDl::new_ytdl_like(filters::ytdlp(), http.clone(), hit.url.clone());
    match prefetch::Prefetched::lazy(hit.url, source, Vec::new(), Some(http)) {
        songbird::input::Input::Lazy(mut source) => source.create_async().await,
        songbird::input::Input::Live(..) => Err(blocked),
    }
}

/// YouTube bağlantısının adı ve kanalı (herkese açık oEmbed): yt-dlp engelliyken bağlantının hangi şarkı olduğu buradan anlaşılır.
pub async fn video_name(http: &reqwest::Client, url: &str) -> Option<(String, Option<String>)> {
    let id = super::extra::youtube_video_id(url)?;
    let video = format!("https://www.youtube.com/watch?v={id}");
    let answer: serde_json::Value = http
        .get("https://www.youtube.com/oembed")
        .query(&[("format", "json"), ("url", video.as_str())])
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    Some((answer["title"].as_str()?.to_owned(), answer["author_name"].as_str().map(str::to_owned)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artist: Option<&str>, secs: Option<u64>) -> Song {
        Song { url: None, title: title.to_owned(), artist: artist.map(str::to_owned), duration: secs.map(Duration::from_secs) }
    }

    fn hit(title: &str, uploader: &str, secs: u64) -> Hit {
        Hit { url: format!("https://soundcloud.com/{uploader}/{secs}"), title: title.to_owned(), uploader: Some(uploader.to_owned()), duration: Some(Duration::from_secs(secs)) }
    }

    fn picked(song: &Song, hits: Vec<Hit>) -> Option<u64> {
        pick(song, hits).and_then(|h| h.duration).map(|d| d.as_secs())
    }

    #[test]
    fn same_song_is_picked() {
        // Türkçe harfsiz yazım ve süs ekleri.
        assert_eq!(picked(&song("Tarkan - Şımarık (Official Music Video)", None, Some(238)), vec![hit("Tarkan - Simarik", "x", 235)]), Some(235));
        assert_eq!(picked(&song("TARKAN - Şımarık (Official Music Video)", None, Some(192)), vec![hit("Tarkan - Simarik (Guztav Edit)", "x", 208), hit("Tarkan - Şımarık", "y", 235)]), Some(235));
        // Aynı sanatçının başka şarkısı değil.
        assert_eq!(picked(&song("Sezen Aksu - Gülümse", None, Some(290)), vec![hit("Sezen Aksu - Geri Dön", "x", 288), hit("Sezen Aksu - Gülümse", "y", 291)]), Some(291));
        // Önizleme ve kesilmiş kayıt değil.
        assert_eq!(picked(&song("Eminem - Lose Yourself", None, Some(326)), vec![hit("Lose Yourself", "Eminem", 30), hit("Eminem - Lose Yourself Original Ver", "x", 171)]), None);
        // Başka sürüm yalnız istenirse.
        let remix = || vec![hit("Müslüm Gürses - Affet (Trap Remix)", "x", 252), hit("Müslüm Gürses - Affet", "y", 279)];
        assert_eq!(picked(&song("Müslüm Gürses - Affet", None, None), remix()), Some(279));
        assert_eq!(picked(&song("Müslüm Gürses - Affet Trap Remix", None, Some(252)), remix()), Some(252));
        // Adda sanatçı yoksa kanal adından.
        assert_eq!(picked(&song("Cevapsız Sorular", Some("maNga - Topic"), None), vec![hit("Cevapsiz Sorular", "baska", 200), hit("Manga - Cevapsız Sorular", "x", 266)]), Some(266));
        // Üyenin yazdığı düz metin; süre bilinmezken önizleme alınmaz.
        assert_eq!(picked(&song("tarkan şımarık", None, None), vec![hit("Tarkan Şımarık", "a", 30), hit("Tarkan - Simarik", "b", 235)]), Some(235));
    }

    #[test]
    fn block_pause_grows_and_resets() {
        assert_eq!([0, 600, 1200, 7200].map(next_pause), [600, 1200, 2400, 7200]);
        let block = Block::new();
        assert!(!block.active());
        block.note();
        block.note();
        assert!(block.active());
        assert_eq!(block.pause.load(Ordering::Relaxed), 600);
        block.clear();
        assert!(!block.active());
    }

    #[test]
    fn age_limit_is_not_a_block() {
        assert!(is_block("ERROR: [youtube] x: Sign in to confirm you’re not a bot. Use --cookies"));
        assert!(is_block(BLOCKED));
        assert!(!is_block("ERROR: [youtube] x: Sign in to confirm your age. This video may be inappropriate"));
        assert!(is_youtube("ytsearch1:Tarkan") && is_youtube("https://youtu.be/dQw4w9WgXcQ") && !is_youtube("https://soundcloud.com/a/b"));
    }
}
