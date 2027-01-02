//! Ses kanalında müzik: YouTube araması/bağlantısı, SoundCloud, çalma listeleri ve doğrudan ses bağlantıları.
//!
//! - Ses bağlantısı: songbird (Discord'un zorunlu uçtan uca ses şifrelemesi DAVE dahil).
//! - Kaynak çözme: `yt-dlp` (proje içindeki `tools/` klasöründen ya da PATH'ten).
//! - Ses çözme: symphonia (saf Rust). ffmpeg yalnızca ses filtresinde ve HLS akışlarında (SoundCloud) kullanılır (`filters`).
//!
//! Şarkı bilgileri songbird'ün tip-güvensiz `TrackHandle::data` alanı yerine burada,
//! parça UUID'si ile anahtarlanan bir tabloda tutulur.
//!
//! Paylaşılan durum (`Shared`) `Arc` içindedir: olay dinleyicileri (otomatik çalma) de kuyruğa
//! şarkı ekleyebilsin diye.

pub mod card;
pub mod lyrics;
pub mod render;
mod events;
pub mod extra;
pub mod filters;
pub mod icons;
pub mod playlists;
pub mod soundboard;
mod prefetch;
pub mod fallback;
pub mod cache;
pub mod meta_cache;
pub mod innertube;
pub mod blocklist;
pub mod tidy;

use std::collections::VecDeque;
use std::future::Future;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, Http, UserId};
use redis::aio::ConnectionManager;
use songbird::input::{Input, YoutubeDl};
use songbird::tracks::{Track, TrackHandle};
use tokio::sync::Mutex;
use songbird::{Call, Event, Songbird, TrackEvent};
use sqlx::PgPool;
use tokio::process::Command;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::db::snowflake;
use crate::guild_config::to_id;

mod bitrate;
mod rejoin;
pub mod resume;
pub use self::bitrate::restore_leftovers;
mod status;

use self::events::{IdleLeaver, TrackNotice, TrackNotifier};
pub use self::events::track_line;

/// Bir sunucunun kuyruğundaki en fazla şarkı.
pub const MAX_QUEUE: usize = 100;
/// Redis'te sunucu başına son ses seviyesi (yüzde; alan = sunucu kimliği). Yeniden başlatmada korunur.
const VOLUME_KEY: &str = "muzik:ses";

/// Ses seviyesini (1.0 = %100) çalara verilen kazanca çevirir. Kulak sesi logaritmik duyar: doğrusal kazançta
/// %60'tan %100'e çıkmak fark edilmiyordu. Karesel eğri %100'de 1.0'ı korur, yarıda kazancı dörtte bire indirir.
pub fn gain(level: f32) -> f32 {
    let level = level.max(0.0);
    level * level
}
/// Çalma listesi okuma süresi sınırı.
const PLAYLIST_TIMEOUT: Duration = Duration::from_secs(60);
/// Seslendirilecek metnin en fazla uzunluğu.
pub const TTS_MAX_CHARS: usize = 200;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(25);
/// Şarkı kartının (ilerleme çubuğu) yenilenme aralığı. Discord REST ve CPU yükünü dengeler.
const CARD_REFRESH: Duration = Duration::from_secs(12);
/// Kart görselinin dosya adı (her düzenlemede değiştirilir).
const CARD_FILE: &str = "kart.jpg";
/// Yeni mesajdan sonra kart en alta taşınmadan önce beklenen süre (arka arkaya mesajlarda bir kez taşınır).
const CARD_BUMP_DELAY: Duration = Duration::from_secs(3);
/// Sohbet hiç durmuyorsa kart en geç bu kadar sonra taşınır.
const CARD_BUMP_LIMIT: Duration = Duration::from_secs(15);
/// Otomatik çalmada tekrar etmesin diye hatırlanan son şarkı sayısı.
const HISTORY_LEN: usize = 200;
/// "Önceki şarkı" için saklanan biten şarkı sayısı.
const PLAYED_LEN: usize = 20;

/// Çözümlenen şarkı metadata ve akış URL önbelleği (15 dk TTL, maks 500 kayıt).
static RESOLVE_CACHE: std::sync::LazyLock<dashmap::DashMap<String, (songbird::input::AuxMetadata, String, std::time::Instant)>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);
const RESOLVE_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const RESOLVE_CACHE_MAX: usize = 500;

/// Sunucu başına birleşik müzik ayarları (veritabanında kalıcı).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct MusicSettings {
    /// 7/24: kanal boşalsa da kuyruk bitse de ayrılma.
    pub always_on: bool,
    /// Kuyruk bitince benzer şarkılarla devam et.
    pub autoplay: bool,
    /// Boşta kalınca ayrılma süresi (saniye; varsayılan 60 = 1 dk, 0 = anında).
    pub idle_disconnect_secs: u32,
    /// Tek bir ses oturumunda kalma üst süresi (dakika; 0 = sınırsız).
    pub max_session_mins: u32,
    /// Varsayılan ses seviyesi (1-100; varsayılan 60).
    pub default_volume: u16,
    /// Maksimum parça süresi (saniye; 0 = sınırsız).
    pub max_length_secs: u32,
    /// DJ rolü (varsa yalnızca bu rol ve yöneticiler yönetir).
    pub dj_role: Option<u64>,
    /// Sıradaki şarkı başlayınca kanala yeni "Şimdi çalıyor" kartı gönder (kapalıysa mevcut kart güncellenir).
    pub track_notices: bool,
    /// Çalan şarkıyı ses kanalının durumuna yaz.
    pub voice_status: bool,
    /// Engelli şarkılar: YouTube bağlantısı / video kimliği ya da başlıkta geçen ifade (`blocklist`).
    pub blocked_songs: Vec<String>,
    /// Engelli şarkıcılar / kanallar.
    pub blocked_artists: Vec<String>,
}

impl Default for MusicSettings {
    fn default() -> Self {
        Self {
            always_on: false,
            autoplay: false,
            idle_disconnect_secs: 60,
            max_session_mins: 0,
            default_volume: 60,
            max_length_secs: 0,
            dj_role: None,
            track_notices: true,
            voice_status: true,
            blocked_songs: Vec::new(),
            blocked_artists: Vec::new(),
        }
    }
}

impl crate::settings::PluginConfig for MusicSettings {
    const KEY: &'static str = "music";
}

#[derive(Debug, Clone)]
pub struct TrackInfo {
    pub guild_id: GuildId,
    pub title: String,
    pub url: Option<String>,
    pub duration: Option<Duration>,
    pub thumbnail: Option<String>,
    pub requester: UserId,
    /// Sıraya eklenen şarkılar çalmaya başlayınca kanala duyurulur
    /// (hemen çalanlar için `/çal` yanıtı yeterli).
    pub announce: bool,
    /// Şarkı Spotify'dan geldiyse orijinal bağlantısı ("Spotify'da aç" butonu).
    pub spotify_url: Option<String>,
    /// Kaynağın bildirdiği sanatçı / kanal adı (biliniyorsa; şarkıcı engeli için).
    pub artist: Option<String>,
    /// Çalmaya başlarken uygulanan filtre (konum ve kalan süre hızına göre hesaplanır).
    pub filter: filters::Applied,
}

impl TrackInfo {
    fn radio(station: &extra::Station, requester: UserId, guild_id: GuildId) -> Self {
        Self {
            guild_id,
            title: format!("📻 {}", station.name),
            url: None,
            duration: None,
            thumbnail: None,
            requester,
            announce: false,
            spotify_url: None,
            artist: None,
            filter: Default::default(),
        }
    }
}

pub struct Shared {
    pub(crate) songbird: Arc<Songbird>,
    http: reqwest::Client,
    pub(crate) redis: Option<ConnectionManager>,
    /// yt-dlp programı; `YoutubeDl` 'static yaşam süresi istediği için açılışta sabitlenir.
    ytdlp: &'static str,
    ytdlp_args: Vec<String>,
    pub(crate) tracks: Arc<DashMap<Uuid, TrackInfo>>,
    volumes: DashMap<GuildId, f32>,
    /// Duyuruların yapılacağı metin kanalı (son `/çal` kullanılan kanal).
    pub(crate) text_channels: Arc<DashMap<GuildId, ChannelId>>,
    pub(crate) settings: Arc<DashMap<GuildId, MusicSettings>>,
    pub(crate) session_started: Arc<DashMap<GuildId, std::time::Instant>>,
    /// Son çalınan YouTube video kimlikleri (otomatik çalma tekrar etmesin).
    history: DashMap<GuildId, VecDeque<String>>,
    /// Sunucudaki son "şimdi çalıyor" kartı; yenisi gelince eskisinin butonları kaldırılır.
    cards: DashMap<GuildId, (ChannelId, serenity::MessageId)>,
    /// Kartı en alta taşıma isteklerinin sayacı: yalnız son istek taşır.
    card_bumps: DashMap<GuildId, CardBump>,
    card_edits: DashMap<GuildId, Arc<CardEdits>>,
    /// Kartını canlı güncelleyen görevi çalışan sunucular (sunucu başına tek görev).
    card_tasks: dashmap::DashSet<GuildId>,
    /// Otomatik çalma sorgusu çalışan sunucular (çift istek/çakışma engeli).
    pub(crate) autoplay_tasks: Arc<dashmap::DashSet<GuildId>>,
    /// Üst üste çalınamayan şarkı sayısı; ses gelince silinir. Sınırda otomatik çalma yeni şarkı eklemez.
    pub(crate) failures: DashMap<GuildId, u32>,
    /// Ses kanalında dinleyici kalmadığında geçen süreyi takip eder.
    pub(crate) empty_channels: Arc<DashMap<GuildId, std::time::Instant>>,
    /// Çözümlenmiş kapak görselleri (adres → görsel; bulunamadıysa `None`).
    covers: DashMap<String, Option<Arc<image::RgbaImage>>>,
    /// Kartta yazan "isteyen" adları.
    names: DashMap<UserId, String>,
    /// Kartın altındaki sunucu adı (her çizimde Discord'a sorulmasın).
    guild_names: DashMap<GuildId, String>,
    /// Sunucu başına ses filtresi (`/müzik filtre`).
    filters: filters::Filters,
    /// Şu an sarılan parçalar: sarma başarısız olursa "çalınamadı" denmez, `seek_to` şarkıyı yeniden açar.
    pub(crate) seeking: dashmap::DashSet<Uuid>,
    /// Çalan şarkının başlangıç noktası (sarma ve döngü sonrası; kart ve panel konumu bununla sayılır).
    pub(crate) position_offsets: Arc<DashMap<GuildId, Offset>>,
    /// Durumu yazılan ses kanalı: (kanal, yazılan metin, istemci); ayrılınca silinir.
    voice_status: DashMap<GuildId, (ChannelId, String, Arc<serenity::Http>)>,
    /// Bit hızı yükseltilen ses kanalı (ayrılınca eski değerine döner).
    boosted: DashMap<GuildId, bitrate::Boost>,
    /// Bit hızı yükseltmesi sürmekte olan sunucular (aynı anda iki katılım çağrısı iki kez yükseltmesin).
    boosting: dashmap::DashSet<GuildId>,
    /// Biten şarkılar (en yenisi sonda): "önceki şarkı" butonu.
    played: DashMap<GuildId, VecDeque<TrackInfo>>,
    /// Bitişi geçmişe yazılmayacak parçalar ("önceki"ye dönerken geçilen şarkı).
    pub(crate) forget_end: dashmap::DashSet<Uuid>,
    /// Otomatik çalmanın eklediği parçalar: üye şarkı ekleyince sıradan çıkarılır.
    pub(crate) autoplayed: dashmap::DashSet<Uuid>,
    /// Otomatik çalmanın benzerini aradığı şarkı: üyenin son eklediği (zincir konudan kaymasın).
    seeds: DashMap<GuildId, String>,
    /// Müzik durdurulup kanaldan çıkıldı (bkz. `resume.rs`).
    stopped: tokio::sync::Notify,
    /// Kopan ses bağlantısı yeniden kurulan sunucular (bkz. `rejoin.rs`); değer: bitince dinleyicilere bakacak görev var.
    rejoining: DashMap<GuildId, bool>,
}

/// Açık panel sayfalarına müziğin değiştiğini bildirir (bkz. `panel/player.rs`).
pub fn announce_change(guild_id: GuildId) {
    crate::panel::publish(crate::panel::RealtimeEvent::MusicChange { guild_id: guild_id.get() });
}

/// Müzik sistemi; ucuzca klonlanır, alanlarına `Deref` ile erişilir.
#[derive(Clone)]
pub struct Music(Arc<Shared>);

impl Shared {
    /// yt-dlp'ye verilen ortak argümanlar + (bulunduysa) engeli aşan YouTube istemcisi.
    fn args(&self) -> Vec<String> {
        let mut args = self.ytdlp_args.clone();
        args.extend(client_args(preferred_client().as_deref()));
        args
    }

    /// Sunucu için geçerli ses seviyesini döner (ayarlanmış seviye veya sunucu varsayılanı).
    pub fn volume_of(&self, guild_id: GuildId) -> f32 {
        self.volumes.get(&guild_id).map_or_else(
            || {
                let def = self.settings.get(&guild_id).map(|s| s.default_volume).unwrap_or(60);
                (f32::from(def)) / 100.0
            },
            |v| *v,
        )
    }

    /// Şarkının içindeki gerçek konum (kart, `/müzik şimdi`, sarma hep bunu kullanır): songbird'ün saydığı
    /// çalma süresi × filtre hızı + sarma ofseti, şarkı süresiyle sınırlı.
    pub fn track_position(&self, guild_id: GuildId, played: Duration, info: &TrackInfo) -> Duration {
        let offset = self.position_offsets.get(&guild_id).map(|o| *o).unwrap_or_default();
        position_in_song(offset.since(played), offset.at, info.filter.get().speed(), info.duration)
    }

    /// Şarkı sunucuda engelliyse üyeye gösterilecek açıklama.
    pub fn blocked(&self, info: &TrackInfo) -> Option<String> {
        // `/müzik söyle` seslendirmesi şarkı değildir.
        if info.url.is_none() && info.title.starts_with("🗣️") {
            return None;
        }
        let settings = self.settings.get(&info.guild_id)?;
        blocklist::check(&settings.blocked_songs, &settings.blocked_artists, &info.title, info.url.as_deref(), info.artist.as_deref())
            .map(|b| b.message(&tidy::tidy(&info.title)))
    }

    /// yt-dlp -g ile taze doğrudan medya URL'sini çözümler (FFmpeg'e web sayfası linki vermemek için).
    pub async fn resolve_direct_stream_url(&self, target: &str) -> Option<String> {
        let mut cmd = Command::new(self.ytdlp);
        cmd.args(["-g", "-f", "bestaudio[ext=webm]/bestaudio[ext=m4a]/ba/b", "--no-warnings", "--no-playlist"]);
        cmd.args(self.args());
        cmd.arg(target);
        let output = tokio::time::timeout(Duration::from_secs(15), cmd.output()).await.ok()?.ok()?;
        if output.status.success() {
            let url = String::from_utf8_lossy(&output.stdout).lines().next()?.trim().to_owned();
            if !url.is_empty() {
                return Some(url);
            }
        }
        None
    }
}

impl Deref for Music {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.0
    }
}

pub struct Enqueued {
    /// İlk eklenen parçanın yeri: 0 = hemen çalıyor, 1+ = kuyruktaki sırası.
    pub position: usize,
    /// Sıraya giren şarkı sayısı.
    pub added: usize,
    /// Engelli ya da çok uzun olduğu için alınmayan şarkıların açıklamaları (üyeye gösterilir).
    pub blocked: Vec<String>,
}

impl Enqueued {
    /// Engellenenler için üyeye eklenecek not (yoksa boş).
    pub fn blocked_note(&self) -> String {
        match self.blocked.as_slice() {
            [] => String::new(),
            [one] => format!("\n{one}"),
            many => format!("\n🚫 {} şarkı bu sunucuda engelli ya da çok uzun olduğu için eklenmedi.", many.len()),
        }
    }
}

/// `add_song` sonucu; metni Discord biçimindedir.
pub enum Added {
    /// `position`: 0 = hemen çalıyor, 1+ = kuyruktaki sırası.
    Song { title: String, position: usize },
    /// `cut`: sırada yer kalmadığı için listenin tamamı girmedi.
    /// `skipped`: engelli ya da çok uzun olduğu için alınmayanlar.
    List { name: String, songs: usize, skipped: usize, cut: bool },
}

impl std::fmt::Display for Added {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Song { title, position: 0 } => write!(f, "🎶 Çalıyor: **{title}**"),
            Self::Song { title, position } => write!(f, "➕ Sıraya eklendi (#{position}): **{title}**"),
            Self::List { name, songs, skipped, cut } => {
                write!(f, "📜 **{name}** listesinden **{songs}** şarkı eklendi.")?;
                if *skipped > 0 {
                    write!(f, " {skipped} şarkı engelli ya da çok uzun olduğu için atlandı.")?;
                }
                if *cut { f.write_str(" Sıra dolduğu için listenin tamamı eklenmedi.") } else { Ok(()) }
            }
        }
    }
}

/// Çalma listesindeki parçalar (henüz çözülmemiş; sırası gelince yt-dlp ile çözülür).
pub struct Playlist {
    pub title: String,
    pub tracks: Vec<(Input, TrackInfo)>,
    /// Listede olup okunamayan (özel/silinmiş) parçalar.
    pub skipped: usize,
    /// Liste `limit`'ten uzundu; fazlası eklenmedi.
    pub truncated: bool,
}

/// YouTube çalma listesi (`list=`) veya SoundCloud seti bağlantısı mı?
pub fn is_playlist_url(query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if !(q.starts_with("http://") || q.starts_with("https://")) {
        return false;
    }
    let youtube = q.contains("youtube.com/") || q.contains("youtu.be/");
    (youtube && q.contains("list=")) || (q.contains("soundcloud.com/") && q.contains("/sets/"))
}

/// "Bot musun" engelinde sırayla denenen YouTube istemcileri. yt-dlp'nin PO Token rehberi `mweb` + PO token
/// önerir; diğerleri farklı uçlar kullandığı için bazı veri merkezi IP'lerinde engele takılmaz.
const FALLBACK_CLIENTS: [&str; 4] = ["mweb", "tv_simply", "web_embedded", "android_vr"];

/// İşe yarayan istemci (bulunduysa); bütün yt-dlp çağrılarında kullanılır. `YTDLP_YOUTUBE_CLIENT` ile başlangıç değeri verilebilir.
static PREFERRED_CLIENT: std::sync::LazyLock<std::sync::RwLock<Option<String>>> = std::sync::LazyLock::new(|| {
    std::sync::RwLock::new(std::env::var("YTDLP_YOUTUBE_CLIENT").ok().map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()))
});

fn preferred_client() -> Option<String> {
    PREFERRED_CLIENT.read().ok().and_then(|c| c.clone())
}

fn set_preferred_client(client: &str) {
    if let Ok(mut current) = PREFERRED_CLIENT.write() {
        *current = Some(client.to_owned());
    }
}

fn client_args(client: Option<&str>) -> Vec<String> {
    client.map(|c| vec!["--extractor-args".to_owned(), format!("youtube:player_client={c}")]).unwrap_or_default()
}

/// Başka bir YouTube istemcisi açabilir mi (bot engeli ya da yaş sınırı)?
fn is_bot_block(error: &str) -> bool {
    error.contains("Sign in to confirm") || error.contains("not a bot")
}

/// Sunucu kurulumundaki yt-dlp ayarları (ortam değişkenleriyle; ev bilgisayarında hiçbiri gerekmez):
/// - `YTDLP_PLUGIN_DIRS`: eklenti klasörü (PO token sağlayıcısı bgutil burada),
/// - `YTDLP_POT_URL`: PO token sunucusu (ör. `http://pot:4416`),
/// - `YTDLP_COOKIES`: isteğe bağlı YouTube çerez dosyası (Netscape biçimi). yt-dlp çerezleri geri yazdığı için
///   yazılabilir bir kopyası kullanılır.
fn server_ytdlp_args() -> Vec<String> {
    let mut args = Vec::new();
    let var = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    if let Some(dirs) = var("YTDLP_PLUGIN_DIRS") {
        args.extend(["--plugin-dirs".to_owned(), dirs]);
    }
    if let Some(url) = var("YTDLP_POT_URL") {
        args.extend(["--extractor-args".to_owned(), format!("youtubepot-bgutilhttp:base_url={url}")]);
    }
    // YouTube ev bağlantılarının IPv6 adresini de "bot" sayabiliyor (2026-12-21); yt-dlp ikisinden birini kendi seçtiği
    // için IPv4 sabitlenir. Sunucunun IPv4'ü engelliyse `YTDLP_FORCE_IPV6=1` (kapsayıcıda IPv6 açık olmalı).
    let ipv6 = var("YTDLP_FORCE_IPV6").is_some_and(|v| v == "1");
    args.push(if ipv6 { "--force-ipv6" } else { "--force-ipv4" }.to_owned());
    // Dosya konmadıysa sessizce geçilir (çerez isteğe bağlı).
    if let Some(path) = var("YTDLP_COOKIES").filter(|p| Path::new(p).is_file()) {
        let copy = std::env::temp_dir().join("axbot-yt-cookies.txt");
        match std::fs::copy(&path, &copy) {
            Ok(_) => {
                info!("YouTube çerez dosyası kullanılıyor");
                args.extend(["--cookies".to_owned(), copy.to_string_lossy().into_owned()]);
            }
            Err(e) => warn!(path, error = %e, "YTDLP_COOKIES dosyası okunamadı; çerezsiz devam ediliyor"),
        }
    }
    args
}

impl Music {
    pub fn new(songbird: Arc<Songbird>, http: reqwest::Client) -> Self {
        Self::with_options(songbird, http, None)
    }

    pub fn with_options(
        songbird: Arc<Songbird>,
        http: reqwest::Client,
        redis: Option<ConnectionManager>,
    ) -> Self {
        let tools = Path::new("tools");
        let ytdlp = find_tool(tools, "yt-dlp").unwrap_or_else(|| "yt-dlp".to_owned());
        filters::set_ytdlp(ytdlp.clone());
        filters::set_ffmpeg(find_tool(tools, "ffmpeg").unwrap_or_else(|| "ffmpeg".to_owned()));

        // YouTube'un bot korumasını çözmek için yt-dlp bir JavaScript motoru (deno) kullanır.
        let mut ytdlp_args = Vec::new();
        ytdlp_args.push("--no-warnings".to_owned());
        if let Some(deno) = find_tool(tools, "deno") {
            ytdlp_args.push("--js-runtimes".to_owned());
            ytdlp_args.push(format!("deno:{deno}"));
        }
        ytdlp_args.extend(server_ytdlp_args());

        cache::cleanup_legacy_disk_cache();
        Self(Arc::new(Shared {
            songbird,
            http,
            redis,
            ytdlp: Box::leak(ytdlp.into_boxed_str()),
            ytdlp_args,
            tracks: Arc::new(DashMap::new()),
            volumes: DashMap::new(),
            text_channels: Arc::new(DashMap::new()),
            settings: Arc::new(DashMap::new()),
            session_started: Arc::new(DashMap::new()),
            history: DashMap::new(),
            cards: DashMap::new(),
            card_bumps: DashMap::new(),
            card_edits: DashMap::new(),
            card_tasks: dashmap::DashSet::new(),
            autoplay_tasks: Arc::new(dashmap::DashSet::new()),
            failures: DashMap::new(),
            empty_channels: Arc::new(DashMap::new()),
            covers: DashMap::new(),
            names: DashMap::new(),
            guild_names: DashMap::new(),
            filters: Arc::new(DashMap::new()),
            seeking: dashmap::DashSet::new(),
            position_offsets: Arc::new(DashMap::new()),
            voice_status: DashMap::new(),
            boosted: DashMap::new(),
            boosting: dashmap::DashSet::new(),
            played: DashMap::new(),
            forget_end: dashmap::DashSet::new(),
            autoplayed: dashmap::DashSet::new(),
            seeds: DashMap::new(),
            stopped: tokio::sync::Notify::new(),
            rejoining: DashMap::new(),
        }))
    }

    /// Yardımcı bot hesabı için ikinci çalar: ayarlar ve araçlar ortak, ses bağlantısı ve
    /// sunucu başına çalma durumu (kuyruk, kart, ses seviyesi) ayrı.
    pub fn helper(&self, songbird: Arc<Songbird>) -> Self {
        Self(Arc::new(Shared {
            songbird,
            http: self.http.clone(),
            redis: self.redis.clone(),
            ytdlp: self.ytdlp,
            ytdlp_args: self.ytdlp_args.clone(),
            // Ortak olamaz: `stop_and_leave` sunucunun tüm parçalarını siler.
            tracks: Arc::new(DashMap::new()),
            volumes: DashMap::new(),
            text_channels: Arc::new(DashMap::new()),
            settings: Arc::clone(&self.settings),
            session_started: Arc::new(DashMap::new()),
            history: DashMap::new(),
            cards: DashMap::new(),
            card_bumps: DashMap::new(),
            card_edits: DashMap::new(),
            card_tasks: dashmap::DashSet::new(),
            autoplay_tasks: Arc::new(dashmap::DashSet::new()),
            failures: DashMap::new(),
            empty_channels: Arc::new(DashMap::new()),
            covers: DashMap::new(),
            names: DashMap::new(),
            guild_names: DashMap::new(),
            filters: Arc::new(DashMap::new()),
            seeking: dashmap::DashSet::new(),
            position_offsets: Arc::new(DashMap::new()),
            voice_status: DashMap::new(),
            boosted: DashMap::new(),
            boosting: dashmap::DashSet::new(),
            played: DashMap::new(),
            forget_end: dashmap::DashSet::new(),
            autoplayed: dashmap::DashSet::new(),
            seeds: DashMap::new(),
            stopped: tokio::sync::Notify::new(),
            rejoining: DashMap::new(),
        }))
    }

    /// Bu mesaj bu çaların son "şimdi çalıyor" kartı mı?
    pub fn owns_card(&self, guild_id: GuildId, message: serenity::MessageId) -> bool {
        self.cards.get(&guild_id).is_some_and(|c| c.1 == message)
    }

    /// Bu çaların sunucuda bağlı olduğu ses kanalı.
    pub async fn channel_in(&self, guild_id: GuildId) -> Option<ChannelId> {
        let call = self.songbird.get(guild_id)?;
        let channel = call.lock().await.current_channel();
        channel.map(|c| ChannelId::new(c.0.get()))
    }

    /// Sunucunun ses filtresi; sıradaki şarkıdan itibaren geçerli olur.
    pub fn set_filter(&self, guild_id: GuildId, filter: filters::Filter) {
        if filter == filters::Filter::Off {
            self.filters.remove(&guild_id);
        } else {
            self.filters.insert(guild_id, filter);
        }
    }

    /// Müzik yönetim yetkisi denetimi:
    /// - DJ rolü ayarlanmamışsa herkes yönetebilir.
    /// - Sunucu sahibi veya Yönetici/Sunucuyu Yönet iznine sahip olanlar.
    /// - DJ rolüne sahip üyeler.
    /// - Çalan parçayı veya kuyruktaki ilgili parçayı ekleyen üye (requester).
    /// - Kanalda bot dışında yalnızca 1 dinleyici varsa (baş başa kalındıysa).
    pub fn can_manage(
        &self,
        cache: &serenity::Cache,
        guild_id: GuildId,
        user_id: UserId,
        channel_id: ChannelId,
        requester: Option<UserId>,
    ) -> bool {
        let settings = self.settings(guild_id);
        let Some(dj_role) = settings.dj_role else {
            return true;
        };

        if Some(user_id) == requester {
            return true;
        }

        cache.guild(guild_id).is_none_or(|guild| {
            let Some(member) = guild.members.get(&user_id) else {
                return false;
            };
            let manages = guild.owner_id == user_id
                || guild.member_permissions(member).intersects(
                    serenity::Permissions::ADMINISTRATOR | serenity::Permissions::MANAGE_GUILD,
                );
            let listeners = guild
                .voice_states
                .values()
                .filter(|v| v.channel_id == Some(channel_id) && guild.members.get(&v.user_id).is_some_and(|m| !m.user.bot))
                .count();

            manages || member.roles.iter().any(|r| r.get() == dj_role) || listeners <= 1
        })
    }

    /// Üye çalan şarkıyı yönetemiyorsa (`can_manage`) gösterilecek açıklama. Komut, kart düğmesi ve sesli komut bunu kullanır.
    pub fn dj_problem(
        &self,
        cache: &serenity::Cache,
        guild_id: GuildId,
        user_id: UserId,
        channel_id: ChannelId,
        current: Option<&TrackHandle>,
    ) -> Option<&'static str> {
        let requester = current.and_then(|t| self.tracks.get(&t.uuid()).map(|i| i.requester));
        (!self.can_manage(cache, guild_id, user_id, channel_id, requester))
            .then_some("🎧 Bu sunucuda müziği yalnızca DJ rolündekiler yönetebilir. (Kanalda tek başınaysan sen de yönetebilirsin.)")
    }

    /// Kalıcı birleşik müzik ayarlarını yükler.
    pub async fn load_settings(&self, db: &PgPool) -> anyhow::Result<()> {
        let rows: Vec<(i64, bool, bool)> = sqlx::query_as(
            "SELECT guild_id, music_247, music_autoplay FROM guild_settings WHERE music_247 OR music_autoplay",
        )
        .fetch_all(db)
        .await?;
        for (guild, always_on, autoplay) in rows {
            if let Some(guild_id) = to_id(Some(guild)).map(GuildId::new) {
                self.settings.insert(
                    guild_id,
                    MusicSettings {
                        always_on,
                        autoplay,
                        ..Default::default()
                    },
                );
            }
        }

        let extras: Vec<(i64, String)> = sqlx::query_as(
            "SELECT guild_id, data FROM plugin_settings WHERE plugin = 'music'",
        )
        .fetch_all(db)
        .await
        .unwrap_or_default();

        for (guild, data) in extras {
            if let (Some(guild_id), Ok(cfg)) = (to_id(Some(guild)).map(GuildId::new), serde_json::from_str::<MusicSettings>(&data)) {
                self.settings
                    .entry(guild_id)
                    .and_modify(|s| {
                        // 7/24 ve otomatik çalma iki tabloda da tutulur: biri açıksa açık sayılır.
                        let (always_on, autoplay) = (s.always_on || cfg.always_on, s.autoplay || cfg.autoplay);
                        *s = cfg.clone();
                        s.always_on = always_on;
                        s.autoplay = autoplay;
                    })
                    .or_insert(cfg);
            }
        }
        self.load_volumes().await;
        Ok(())
    }

    /// Son kullanılan ses seviyelerini Redis'ten okur (yoksa sunucu varsayılanı geçerli).
    async fn load_volumes(&self) {
        let Some(mut redis) = self.redis.clone() else {
            return;
        };
        let saved: Vec<(u64, u16)> = redis::cmd("HGETALL").arg(VOLUME_KEY).query_async(&mut redis).await.unwrap_or_default();
        for (guild, percent) in saved {
            if guild != 0 {
                self.volumes.insert(GuildId::new(guild), f32::from(percent.min(150)) / 100.0);
            }
        }
    }

    pub fn settings(&self, guild_id: GuildId) -> MusicSettings {
        self.settings.get(&guild_id).map(|s| s.clone()).unwrap_or_default()
    }

    pub async fn save_settings(&self, db: &PgPool, guild_id: GuildId, settings: MusicSettings) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO guild_settings (guild_id, music_247, music_autoplay) VALUES ($1, $2, $3)
             ON CONFLICT (guild_id) DO UPDATE
                 SET music_247 = EXCLUDED.music_247, music_autoplay = EXCLUDED.music_autoplay, updated_at = now()",
        )
        .bind(snowflake(guild_id.get())?)
        .bind(settings.always_on)
        .bind(settings.autoplay)
        .execute(db)
        .await?;

        if let Ok(json) = serde_json::to_string(&settings) {
            // Bot açılışta ayarları buradan okur; hata yutulursa ayar "kaydedildi" görünüp yeniden başlatınca kaybolur.
            sqlx::query(
                "INSERT INTO plugin_settings (guild_id, plugin, data) VALUES ($1, 'music', $2)
                 ON CONFLICT (guild_id, plugin) DO UPDATE SET data = EXCLUDED.data",
            )
            .bind(snowflake(guild_id.get())?)
            .bind(json)
            .execute(db)
            .await?;
        }

        self.settings.insert(guild_id, settings);
        Ok(())
    }

    /// Engel listeleri değişince sıradaki engelli şarkılar çıkarılır; çalan şarkı engelliyse atlanır.
    pub async fn drop_blocked(&self, guild_id: GuildId) -> usize {
        let Some(call) = self.songbird.get(guild_id) else {
            return 0;
        };
        let queue = call.lock().await.queue().clone();
        let removed = queue.modify_queue(|q| {
            let mut out = Vec::new();
            let mut i = 1;
            while i < q.len() {
                if self.tracks.get(&q[i].uuid()).is_some_and(|t| self.blocked(&t).is_some()) {
                    out.extend(q.remove(i));
                } else {
                    i += 1;
                }
            }
            out
        });
        for track in &removed {
            let _ = track.stop();
            self.tracks.remove(&track.uuid());
        }
        if !removed.is_empty() {
            announce_change(guild_id);
        }
        let playing_blocked = queue.current().is_some_and(|t| self.tracks.get(&t.uuid()).is_some_and(|info| self.blocked(&info).is_some()));
        if playing_blocked && queue.skip().is_ok() {
            return removed.len() + 1;
        }
        removed.len()
    }


    /// Çalan şarkıyı belirli bir zamana sarar.
    pub async fn seek_to(&self, http: &Arc<Http>, guild_id: GuildId, target: Duration) -> Result<(), String> {
        let Some(call) = self.songbird.get(guild_id) else {
            return Err("Şu an çalan bir şarkı yok.".to_owned());
        };

        let (current, uuid, mut info) = {
            let handler = call.lock().await;
            let queue = handler.queue().clone();
            let Some(current) = queue.current() else {
                return Err("Şu an çalan bir şarkı yok.".to_owned());
            };
            let uuid = current.uuid();
            let Some(info) = self.tracks.get(&uuid).map(|t| t.value().clone()) else {
                return Err("Şarkı bilgisi bulunamadı.".to_owned());
            };
            (current, uuid, info)
        };

        if let Some(total) = info.duration {
            if target >= total {
                return Err(format!(
                    "Şarkı {} uzunluğunda; daha ileri sarılamaz.",
                    format_duration(total)
                ));
            }
        }

        let current_filter = self.filters.get(&guild_id).map(|f| *f).unwrap_or(filters::Filter::Off);

        let Ok(state) = track_state(&current).await else {
            return Err(SONG_CHANGED.to_owned());
        };

        // Yol A: songbird'ün kendi sarması. Başarısız olursa songbird şarkıyı DÜŞÜRÜR; bu yüzden yalnızca kaynak
        // geri sarılabilirken (RAM'de, adressiz ya da daha açılmamış) ve filtre yokken denenir. Yeniden açılan
        // şarkı ffmpeg akışıdır: baştan değil sarıldığı yerden başlar, songbird onu yanlış yere sarar.
        let seekable = info.url.as_deref().is_none_or(|url| cache::get_cached_audio(url).is_some())
            || state.ready != songbird::tracks::ReadyState::Playable;
        let plain = current_filter == filters::Filter::Off && info.filter.get() == filters::Filter::Off;
        let mut died = false;
        if plain && seekable && !self.position_offsets.get(&guild_id).is_some_and(|o| o.reopened) {
            let result = {
                let _held = SeekHold::new(&self.seeking, uuid);
                current.seek_async(target).await
            };
            match result {
                // Dropped: hemen ardından gelen yeni sarma bunun yerine geçti.
                Ok(_) | Err(songbird::tracks::ControlError::Dropped) => {
                    self.refresh_card_now(http, guild_id).await;
                    return Ok(());
                }
                Err(songbird::tracks::ControlError::Play(e)) => {
                    debug!(guild = %guild_id, error = %e, "Şarkı yerinde sarılamadı, yeniden açılıyor");
                    // Bitiş olayı daha gelmediyse de "çalınamadı" denmesin.
                    self.tracks.remove(&uuid);
                    died = true;
                }
                Err(_) => return Err(SONG_CHANGED.to_owned()),
            }
        }

        // Yol B: RAM veya doğrudan akış üzerinden FFmpeg input seeking ile taze akış başlatma
        let input = match self.open_at(info.url.as_deref(), target, current_filter).await {
            Ok(input) => input,
            Err(e) => {
                // Şarkı düştü ve geri açılamadı: sıra boşsa otomatik çalma sürdürür.
                if died && self.settings.get(&guild_id).is_some_and(|s| s.autoplay) {
                    tokio::spawn(Shared::autoplay_after(Arc::clone(&self.0), Arc::clone(http), info, false));
                }
                return Err(e);
            }
        };

        let mut handler = call.lock().await;
        // Yeni akış seçili filtreyle açıldı: konum bu filtrenin hızıyla sayılır.
        info.filter = filters::Applied::new(current_filter);
        // Akış geri sarılamaz: döngü şarkıyı baştan bu kaynakla açar.
        let again = info.url.clone().map(|url| self.lazy_track(url, String::new(), None, None, info.requester, guild_id).0);
        let input = match (input, again.map(|again| filters::wrap(again, guild_id, &self.filters, &info.filter, Some(fallback::Song::of(&info))))) {
            (Input::Live(live, _), Some(Input::Lazy(again))) => Input::Live(live, Some(again)),
            (input, _) => input,
        };
        let Some(handle) = self.replace_current(&mut handler, http, uuid, died, input, info) else {
            return Err(SONG_CHANGED.to_owned());
        };
        self.position_offsets.insert(guild_id, Offset { at: target, played: Duration::ZERO, reopened: true });
        if state.loops != songbird::tracks::LoopState::default() {
            let _ = handle.enable_loop();
        }
        // Sıraya eklenen parça duraklatılmış gelir ve öne alınanı songbird başlatmaz.
        if state.playing != songbird::tracks::PlayMode::Pause {
            let _ = handle.play();
        }
        drop(handler);
        self.refresh_card_now(http, guild_id).await;
        Ok(())
    }

    /// Şarkının sesini `target` anından başlayarak açar.
    async fn open_at(&self, url: Option<&str>, target: Duration, filter: filters::Filter) -> Result<Input, String> {
        let url = url.ok_or("Bu yayın/şarkı sarılamıyor.")?;
        if let Some(bytes) = cache::get_cached_audio(url) {
            return filters::open_ram_seek(bytes, target, filter).map_err(|e| format!("RAM önbellek akışı açılamadı: {e}"));
        }
        // YouTube engellediği için SoundCloud'dan çalınan şarkı oradan sarılır.
        let url = &fallback::playing(url).map(|hit| hit.url).unwrap_or_else(|| url.to_owned());
        let direct_url = self.resolve_direct_stream_url(url).await.unwrap_or_else(|| url.to_owned());
        filters::open_direct_url_seek(&direct_url, &std::collections::HashMap::new(), target, filter)
            .map_err(|e| format!("Doğrudan akış açılamadı: {e}"))
    }

    /// Çalan `old` parçasının yerine aynı şarkının yeni akışını sıranın başına koyar (duraklatılmış).
    /// `died`: eski parça sarılırken düştü ve sıradaki başladı; sıradaki duraklatılıp bekletilir.
    /// Şarkı bu arada geçildiyse ya da bittiyse `None`, sıraya dokunulmaz.
    fn replace_current(&self, handler: &mut Call, http: &Arc<Http>, old: Uuid, died: bool, input: Input, info: TrackInfo) -> Option<TrackHandle> {
        let queue = handler.queue().clone();
        let front = queue.current();
        let still_playing = front.as_ref().is_some_and(|t| t.uuid() == old);
        if !still_playing && !died {
            return None;
        }
        // Önce unutulur: eski parçanın bitiş olayı otomatik çalmayı ve "önceki şarkı" geçmişini etkilemesin.
        self.tracks.remove(&old);
        let volume = gain(self.volume_of(info.guild_id));
        let handle = queue.add_with_preload(Track::new(input).volume(volume), handler, None);
        queue.modify_queue(|q| {
            let new = q.pop_back();
            q.retain(|t| t.uuid() != old);
            if let Some(new) = new {
                q.push_front(new);
            }
        });
        if let Some(front) = front {
            let _ = if still_playing { front.stop() } else { front.pause() };
        }
        self.tracks.insert(handle.uuid(), info);
        if self.autoplayed.remove(&old).is_some() {
            self.autoplayed.insert(handle.uuid());
        }
        for (event, notice) in [
            (TrackEvent::Play, TrackNotice::Started),
            (TrackEvent::Loop, TrackNotice::Looped),
            (TrackEvent::End, TrackNotice::Ended),
            (TrackEvent::Error, TrackNotice::Failed),
        ] {
            let notifier = TrackNotifier {
                http: Arc::clone(http),
                music: Arc::downgrade(&self.0),
                notice,
            };
            let _ = handle.add_event(Event::Track(event), notifier);
        }
        Some(handle)
    }

    /// Kuyruktan bir şarkıyı çıkarır (1 = sıradaki). Çıkarılanın bilgisini döner.
    pub async fn remove_at(&self, guild_id: GuildId, index: usize) -> Option<TrackInfo> {
        let call = self.songbird.get(guild_id)?;
        let removed = call.lock().await.queue().dequeue(index)?;
        let _ = removed.stop();
        self.tracks.remove(&removed.uuid()).map(|(_, info)| info)
    }

    /// Çalan şarkı ve sıradakiler, parça kimlikleriyle.
    pub async fn queued(&self, guild_id: GuildId) -> Vec<(Uuid, TrackInfo)> {
        let Some(call) = self.songbird.get(guild_id) else {
            return Vec::new();
        };
        let queue = call.lock().await.queue().current_queue();
        queue.iter().filter_map(|h| Some((h.uuid(), self.track_info(h.uuid())?))).collect()
    }

    /// Sırada bekleyen şarkıyı parça kimliğiyle çıkarır (çalan şarkıya dokunmaz).
    pub async fn remove_upcoming(&self, guild_id: GuildId, id: Uuid) -> Option<TrackInfo> {
        let call = self.songbird.get(guild_id)?;
        let removed = call.lock().await.queue().modify_queue(|q| {
            let index = q.iter().position(|t| t.uuid() == id).filter(|i| *i > 0)?;
            q.remove(index)
        })?;
        let _ = removed.stop();
        self.tracks.remove(&id).map(|(_, info)| info)
    }

    /// Sıradaki bir şarkının yerini değiştirir (1 = sıradaki). Başarılıysa taşınanın adı.
    pub async fn move_track(&self, guild_id: GuildId, from: usize, to: usize) -> Option<String> {
        let call = self.songbird.get(guild_id)?;
        let handler = call.lock().await;
        let moved = handler.queue().modify_queue(|queue| reorder(queue, from, to).map(|track| track.uuid()))?;
        drop(handler);
        Some(self.track_info(moved).map_or_else(|| "Şarkı".to_owned(), |i| i.title))
    }

    /// Radyo yayınını çalar: kuyruk temizlenir ve sadece radyo kalır.
    pub async fn play_radio(
        &self,
        http: Arc<Http>,
        guild_id: GuildId,
        voice_channel: ChannelId,
        text_channel: ChannelId,
        station: &extra::Station,
        requester: UserId,
    ) -> anyhow::Result<()> {
        if let Some(call) = self.songbird.get(guild_id) {
            call.lock().await.queue().stop();
            self.tracks.retain(|_, t| t.guild_id != guild_id);
        }
        let item = (self.radio_input(station), TrackInfo::radio(station, requester, guild_id));
        self.enqueue_many(http, guild_id, voice_channel, text_channel, vec![item]).await?;
        Ok(())
    }

    fn radio_input(&self, station: &extra::Station) -> Input {
        songbird::input::HttpRequest::new(self.http.clone(), station.url.to_owned()).into()
    }

    /// Spotify şarkı/liste/albümünü YouTube araması olarak sıraya hazırlar (sırası gelince aranır).
    pub fn spotify_inputs(&self, tracks: Vec<extra::SpotifyTrack>, requester: UserId, guild_id: GuildId) -> Vec<(Input, TrackInfo)> {
        tracks
            .into_iter()
            .map(|t| {
                let query = format!("{} - {}", t.artists, t.title);
                let target = format!("ytsearch1:{query}");
                let source = YoutubeDl::new_search_ytdl_like(self.ytdlp, self.http.clone(), query.clone()).user_args(self.args());
                let input = prefetch::Prefetched::lazy(target.clone(), source, self.args(), Some(self.http.clone()));
                let info = TrackInfo {
                    guild_id,
                    title: query,
                    url: Some(target),
                    duration: t.duration,
                    thumbnail: t.cover,
                    requester,
                    announce: false,
                    spotify_url: t.url,
                    artist: Some(t.artists.clone()).filter(|a| !a.is_empty()),
                    filter: Default::default(),
                };
                (input, info)
            })
            .collect()
    }

    /// Metni sese çeviren girdi (Türkçe). Ücretsiz, resmî olmayan bir uç nokta kullanılır: en fazla 200 karakter.
    pub fn tts_input(&self, text: &str) -> Option<Input> {
        let text: String = text.trim().chars().take(TTS_MAX_CHARS).collect();
        if text.is_empty() {
            return None;
        }
        let url = url::Url::parse_with_params("https://translate.google.com/translate_tts", &[("ie", "UTF-8"), ("tl", "tr"), ("client", "tw-ob"), ("q", text.as_str())]).ok()?;
        // Google'ın bu ucu HTTP/2 isteklerini otomatik trafik sayıp reddedebiliyor: tarayıcı gibi istemci.
        let client = crate::net::plain_client().map_or_else(|_| self.http.clone(), Clone::clone);
        Some(songbird::input::HttpRequest::new(client, url.to_string()).into())
    }

    /// Kayıtlı çalma listesinin parçaları: bağlantısı olan doğrudan, olmayan başlığıyla aranarak çalınır.
    pub fn saved_inputs(&self, tracks: Vec<playlists::SavedTrack>, requester: UserId, guild_id: GuildId) -> Vec<(Input, TrackInfo)> {
        tracks
            .into_iter()
            .map(|t| {
                // Yalnızca http(s) bağlantıları yt-dlp'ye bağlantı olarak verilir; gerisi arama metnidir.
                let url = t.url.filter(|u| u.starts_with("https://") || u.starts_with("http://"));
                let (target, source) = match &url {
                    Some(url) => (url.clone(), YoutubeDl::new_ytdl_like(self.ytdlp, self.http.clone(), url.clone())),
                    None => (format!("ytsearch1:{}", t.title), YoutubeDl::new_search_ytdl_like(self.ytdlp, self.http.clone(), t.title.clone())),
                };
                let input = prefetch::Prefetched::lazy(target, source.user_args(self.args()), self.args(), Some(self.http.clone()));
                let duration = t.secs.map(Duration::from_secs);
                let info = TrackInfo { guild_id, title: t.title, url, duration, thumbnail: None, requester, announce: false, spotify_url: None, artist: None, filter: Default::default() };
                (input, info)
            })
            .collect()
    }

    /// yt-dlp kurulu mu? Açılışta loglanır; `/çal` da kurulu değilse bunu söyler.
    pub async fn ytdlp_version(&self) -> Option<String> {
        let output = Command::new(self.ytdlp).arg("--version").output().await.ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    pub fn songbird(&self) -> &Arc<Songbird> {
        &self.songbird
    }

    pub fn track_info(&self, id: Uuid) -> Option<TrackInfo> {
        self.tracks.get(&id).map(|t| t.value().clone())
    }

    /// Seviyeyi kaydeder (bellek + Redis): şarkılar, filtre değişimi, otomatik çalma ve yeniden başlatma boyunca aynı kalır.
    pub fn set_volume(&self, guild_id: GuildId, volume: f32) {
        self.volumes.insert(guild_id, volume);
        if let Some(mut redis) = self.redis.clone() {
            let percent = (volume * 100.0).round().clamp(0.0, 150.0) as u16;
            tokio::spawn(async move {
                let saved: redis::RedisResult<()> = redis::cmd("HSET").arg(VOLUME_KEY).arg(guild_id.get()).arg(percent).query_async(&mut redis).await;
                if let Err(e) = saved {
                    tracing::debug!(error = %e, "Ses seviyesi Redis'e yazılamadı");
                }
            });
        }
    }

    pub fn volume_of(&self, guild_id: GuildId) -> f32 {
        self.0.volume_of(guild_id)
    }

    /// Ses seviyesini kaydeder ve çalan + sıradaki tüm şarkılara uygular.
    pub async fn apply_volume(&self, guild_id: GuildId, volume: f32) {
        self.set_volume(guild_id, volume);
        if let Some(call) = self.songbird.get(guild_id) {
            for handle in call.lock().await.queue().current_queue() {
                let _ = handle.set_volume(gain(volume));
            }
        }
    }

    /// Önceki şarkıya döner: önceki ve çalan şarkı sıranın başına konur, çalan geçilir.
    /// Geçmiş boşsa `None` (çağıran şarkıyı baştan başlatır).
    pub async fn play_previous(&self, http: &Arc<Http>, guild_id: GuildId) -> Option<String> {
        let call = self.songbird.get(guild_id)?;
        let mut handler = call.lock().await;
        let prev = self.played.get_mut(&guild_id)?.pop_back()?;
        let current = handler.queue().current();
        let mut items = vec![self.lazy_track(prev.url.clone()?, prev.title.clone(), prev.duration, prev.thumbnail.clone(), prev.requester, guild_id)];
        if let Some(info) = current.as_ref().and_then(|c| self.track_info(c.uuid())) {
            if let Some(url) = info.url {
                items.push(self.lazy_track(url, info.title, info.duration, info.thumbnail, info.requester, guild_id));
            }
        }
        let added = Shared::push(&self.0, &mut handler, http, items).len();
        handler.queue().modify_queue(|q| move_tail_to_front(q, added));
        if let Some(current) = current {
            self.forget_end.insert(current.uuid());
            let _ = handler.queue().skip();
        }
        Some(prev.title)
    }

    /// Sıradaki bir şarkıyı (parça kimliğiyle) hemen çalar: sıranın başına alınır, çalan geçilir.
    pub async fn jump_to(&self, guild_id: GuildId, id: Uuid) -> Option<String> {
        let call = self.songbird.get(guild_id)?;
        let handler = call.lock().await;
        let queue = handler.queue();
        let from = queue.current_queue().iter().position(|h| h.uuid() == id)?;
        if from > 1 {
            queue.modify_queue(|q| reorder(q, from, 1).map(|_| ()))?;
        }
        if from > 0 {
            let _ = queue.skip();
        }
        self.track_info(id).map(|i| i.title)
    }

    /// Sıradaki `index`. şarkıyı hemen çalar (bkz. `jump_to`).
    pub async fn jump_to_index(&self, guild_id: GuildId, index: usize) -> Option<String> {
        let id = self.songbird.get(guild_id)?.lock().await.queue().current_queue().get(index)?.uuid();
        self.jump_to(guild_id, id).await
    }

    /// Çalan hariç sıradaki tüm şarkıları siler; silinen sayısı.
    pub async fn clear_upcoming(&self, guild_id: GuildId) -> usize {
        let Some(call) = self.songbird.get(guild_id) else {
            return 0;
        };
        let removed = call.lock().await.queue().modify_queue(|q| q.drain(1..).collect::<Vec<_>>());
        for track in &removed {
            let _ = track.stop();
            self.tracks.remove(&track.uuid());
        }
        removed.len()
    }

    pub async fn refresh_card_now(&self, http: &Arc<Http>, guild_id: GuildId) {
        self.0.refresh_card_now(http, guild_id).await;
    }

    /// Kartı müzik kanalına (yeni mesaj olarak) gönderir; önceki kart silinir.
    pub async fn post_card(&self, http: &Arc<Http>, guild_id: GuildId, channel: ChannelId) -> bool {
        self.text_channels.insert(guild_id, channel);
        Shared::post_card(Arc::clone(&self.0), Arc::clone(http), guild_id).await
    }

    /// Kartın kanalına mesaj yazıldı: kart en altta kalsın. Kartın kendi mesajı (iki çalarınki de) sayılmaz.
    pub fn on_chat_message(&self, http: &Arc<Http>, guild_id: GuildId, msg: &serenity::Message) {
        if !msg.attachments.iter().any(|a| a.filename == CARD_FILE) {
            self.bump_card(http, guild_id, msg.channel_id);
        }
    }

    /// Kart bu kanaldaysa kısa bir beklemeden sonra en alta yeniden gönderilir (sohbet kartı yukarı itmesin).
    /// Bekleme içinde yeni istek gelirse yalnız sonuncusu taşır.
    pub fn bump_card(&self, http: &Arc<Http>, guild_id: GuildId, channel: ChannelId) {
        let Some(card) = self.cards.get(&guild_id).map(|c| *c).filter(|c| c.0 == channel) else {
            return;
        };
        let ticket = self.card_bumps.entry(guild_id).or_default().ask(std::time::Instant::now());
        let (shared, http) = (Arc::clone(&self.0), Arc::clone(http));
        tokio::spawn(async move {
            tokio::time::sleep(CARD_BUMP_DELAY).await;
            let due = shared.card_bumps.get_mut(&guild_id).is_some_and(|mut b| b.take(ticket, std::time::Instant::now()));
            // Kart bu arada yeniden gönderildiyse zaten en alttadır.
            if due && shared.cards.get(&guild_id).is_some_and(|c| *c == card) {
                Shared::move_card(&shared, &http, guild_id, card).await;
            }
        });
    }

    /// Yeni kartı kaydeder, öncekinin butonlarını kaldırır ve canlı güncellemeyi başlatır.
    pub async fn set_card(&self, http: &Arc<Http>, guild_id: GuildId, channel: ChannelId, message: serenity::MessageId) {
        Shared::replace_card(&self.0, http, guild_id, channel, message).await;
    }

    /// Bulunan şarkı engelliyse hata (üyeye nedeniyle gösterilir).
    fn unless_blocked(&self, found: Result<(Input, TrackInfo), String>) -> Result<(Input, TrackInfo), String> {
        let (input, mut info) = found?;
        if let Some(reason) = self.blocked(&info) {
            return Err(reason);
        }
        info.title = tidy::tidy(&info.title);
        Ok((input, info))
    }

    /// Arama sorgusunu veya bağlantıyı çalınabilir bir kaynağa çevirir (engelli şarkı hata döner).
    /// Hata mesajı doğrudan kullanıcıya gösterilir.
    pub async fn resolve(&self, query: &str, requester: UserId, guild_id: GuildId) -> Result<(Input, TrackInfo), String> {
        self.unless_blocked(self.resolve_unchecked(query, requester, guild_id).await)
    }

    /// `resolve` + Redis/RAM önbelleği (bkz. `resolve_with_cache_unchecked`); engelli şarkı hata döner.
    pub async fn resolve_with_cache(&self, query: &str, requester: UserId, guild_id: GuildId) -> Result<(Input, TrackInfo), String> {
        self.unless_blocked(self.resolve_with_cache_unchecked(query, requester, guild_id).await)
    }

    /// Spotify şarkısını YouTube'da bulur (bkz. `resolve_spotify_unchecked`); engelli şarkı hata döner.
    pub async fn resolve_spotify_track(&self, track: &extra::SpotifyTrack, requester: UserId, guild_id: GuildId) -> Result<(Input, TrackInfo), String> {
        self.unless_blocked(self.resolve_spotify_unchecked(track, requester, guild_id).await)
    }

    async fn resolve_unchecked(&self, query: &str, requester: UserId, guild_id: GuildId) -> Result<(Input, TrackInfo), String> {
        let query = query.trim();
        let is_url = query.starts_with("http://") || query.starts_with("https://");
        if is_url && !(extra::is_media_site(query) && extra::is_public_url(query).await) {
            warn!(query, "Desteklenmeyen / yerel ağ bağlantısı reddedildi");
            return Err("❌ Bu bağlantı çalınamaz. YouTube, Spotify, SoundCloud, Bandcamp, Twitch gibi bilinen bir müzik/video sitesinin bağlantısını ver ya da şarkının adını yaz.".to_owned());
        }

        if is_url {
            // Öneri listesinden seçilmiş (bilgisi bilinen) video: aramasız, anında.
            if let Some(hit) = extra::youtube_video_id(query).and_then(|id| innertube::known(&id)) {
                return Ok(self.lazy_hit(&hit, requester, guild_id));
            }
        } else if let Some(hit) = self.quick_search(query).await {
            return Ok(self.lazy_hit(&hit, requester, guild_id));
        }

        let result = self.fetch(query, !is_url).await;
        if result.as_ref().is_err_and(|e| fallback::is_block(e)) {
            if let Some(found) = self.resolve_blocked(query, is_url, requester, guild_id).await {
                return Ok(found);
            }
        }
        let (input, meta) = result.map_err(|text| {
            warn!(query, error = %text, "Şarkı çözülemedi");
            if text.contains("could not find executable") {
                "❌ Müzik için gereken **yt-dlp** programı bulunamadı. Bot yöneticisinin `tools` klasörüne kurması gerekiyor."
                    .to_owned()
            } else if fallback::is_block(&text) {
                "❌ YouTube şu an botu engelliyor ve şarkı SoundCloud'da da bulunamadı. Şarkıyı \"sanatçı - şarkı\" diye yaz ya da \
                 SoundCloud bağlantısını ver."
                    .to_owned()
            } else {
                format!("❌ **{query}** için çalınabilir bir sonuç bulunamadı.")
            }
        })?;

        let info = TrackInfo {
            guild_id,
            title: meta
                .title
                .or(meta.track)
                .unwrap_or_else(|| "Bilinmeyen parça".to_owned()),
            url: meta.source_url,
            duration: meta.duration,
            thumbnail: meta.thumbnail,
            requester,
            announce: false,
            spotify_url: None,
            artist: meta.artist.or(meta.channel),
            filter: Default::default(),
        };
        Ok((input, info))
    }

    /// YouTube engelliyken: adıyla aranan şarkı SoundCloud'dan gelir; YouTube bağlantısının yalnız adı öğrenilir,
    /// sesi çalarken aranır (`fallback::open`).
    async fn resolve_blocked(&self, query: &str, is_url: bool, requester: UserId, guild_id: GuildId) -> Option<(Input, TrackInfo)> {
        let (url, title, artist, duration) = if is_url {
            let (title, channel) = fallback::video_name(&self.http, query).await?;
            (query.to_owned(), title, channel, None)
        } else {
            let hit = fallback::find(&fallback::Song { url: None, title: query.to_owned(), artist: None, duration: None }).await?;
            (hit.url, hit.title, hit.uploader, hit.duration)
        };
        let (input, mut info) = self.lazy_track(url, title, duration, None, requester, guild_id);
        info.artist = artist;
        Some((input, info))
    }

    /// Bilgisi zaten bilinen bir YouTube videosu: yt-dlp ŞİMDİ çalıştırılmaz, şarkı çalmaya başlarken
    /// (sıradaysa bitişe 30 sn kala) arka planda çalışır. `/çal` böylece aramadan hemen sonra cevap verir.
    fn lazy_track(&self, url: String, title: String, duration: Option<Duration>, thumbnail: Option<String>, requester: UserId, guild_id: GuildId) -> (Input, TrackInfo) {
        let mut args = self.args();
        args.push("--no-playlist".to_owned());
        let source = YoutubeDl::new_ytdl_like(self.ytdlp, self.http.clone(), url.clone()).user_args(args.clone());
        let input = prefetch::Prefetched::lazy(url.clone(), source, args, Some(self.http.clone()));
        let info = TrackInfo {
            guild_id,
            title,
            url: Some(url),
            duration,
            thumbnail,
            requester,
            announce: false,
            spotify_url: None,
            artist: None,
            filter: Default::default(),
        };
        (input, info)
    }

    fn lazy_hit(&self, hit: &innertube::Hit, requester: UserId, guild_id: GuildId) -> (Input, TrackInfo) {
        let (input, mut info) = self.lazy_track(hit.url(), hit.title.clone(), hit.duration, Some(hit.thumbnail()), requester, guild_id);
        info.artist = hit.channel.clone();
        (input, info)
    }

    /// YouTube'un kendi aramasıyla ilk sonuç (bulunamazsa ya da uç nokta cevap vermezse `None`).
    async fn quick_search(&self, query: &str) -> Option<innertube::Hit> {
        self.warm_download();
        match innertube::search(&self.http, query, 1).await {
            Ok(hits) => hits.into_iter().next(),
            Err(e) => {
                warn!(error = %e, "Hızlı YouTube araması başarısız, yt-dlp ile aranıyor");
                None
            }
        }
    }

    fn check_cached_resolve(&self, target: &str, search: bool) -> Option<(Input, songbird::input::AuxMetadata)> {
        let key = format!("{search}:{target}");
        let entry = RESOLVE_CACHE.get(&key)?;
        let (ref meta, ref resolved_target, cached_at) = *entry;
        if cached_at.elapsed() < RESOLVE_CACHE_TTL {
            let source = if search {
                YoutubeDl::new_search_ytdl_like(self.ytdlp, self.http.clone(), resolved_target.clone())
            } else {
                YoutubeDl::new_ytdl_like(self.ytdlp, self.http.clone(), resolved_target.clone())
            }
            .user_args(self.args());
            return Some(prefetch::Prefetched::from_cached(
                resolved_target.clone(),
                source,
                self.args(),
                meta.clone(),
                Some(self.http.clone()),
            ));
        }
        None
    }

    /// Şarkı aranırken yt-dlp'yi açar: bulunan şarkı açılışı beklemeden iner.
    pub fn warm_download(&self) {
        cache::warm_ytdlp(self.ytdlp, &self.args());
    }

    fn cache_resolved(target: &str, search: bool, meta: &songbird::input::AuxMetadata) {
        let resolved_target = meta.source_url.clone().unwrap_or_else(|| target.to_owned());
        if RESOLVE_CACHE.len() >= RESOLVE_CACHE_MAX {
            let now = std::time::Instant::now();
            RESOLVE_CACHE.retain(|_, (_, _, at)| now.duration_since(*at) < RESOLVE_CACHE_TTL);
        }
        if RESOLVE_CACHE.len() >= RESOLVE_CACHE_MAX {
            RESOLVE_CACHE.clear();
        }
        RESOLVE_CACHE.insert(
            format!("{search}:{target}"),
            (meta.clone(), resolved_target, std::time::Instant::now()),
        );
    }

    /// yt-dlp'yi bir kez çalıştırır (sonuç çalarken de kullanılır, bkz. `prefetch`). Hata metni yt-dlp'ninkidir.
    /// YouTube "bot musun" engeli verirse diğer istemciler sırayla denenir; işe yarayan hatırlanır.
    async fn fetch(&self, target: &str, search: bool) -> Result<(Input, songbird::input::AuxMetadata), String> {
        if let Some(cached) = self.check_cached_resolve(target, search) {
            return Ok(cached);
        }
        // Az önce bütün istemciler engellendiyse kullanıcı her şarkıda beş denemeyi beklemesin.
        if fallback::is_youtube(target) && fallback::CLIENTS.active() {
            return Err(fallback::BLOCKED.to_owned());
        }
        let first = self.fetch_with(target, search, self.args()).await;
        let Err(first_error) = first else {
            if let Ok((_, ref meta)) = first {
                Self::cache_resolved(target, search, meta);
            }
            if fallback::is_youtube(target) {
                fallback::PLAYBACK.clear();
                fallback::CLIENTS.clear();
            }
            return first;
        };
        let blocked = is_bot_block(&first_error);
        let current = preferred_client();
        // Varsayılan istemcide engel dışı hata (bulunamadı vb.) gerçek sonuçtur. Tercih edilen istemci ise
        // bazı videoları açamayabilir (ör. `web_embedded` gömülemeyenleri): o zaman diğerleri de denenir.
        if !blocked && current.is_none() {
            return Err(first_error);
        }
        let mut other_error = (!blocked).then(|| first_error.clone());
        for client in FALLBACK_CLIENTS.iter().filter(|c| current.as_deref() != Some(**c)) {
            let mut args = self.ytdlp_args.clone();
            args.extend(client_args(Some(client)));
            match self.fetch_with(target, search, args).await {
                Ok(found) => {
                    info!(client, "YouTube bu istemciyle açıldı; bundan sonra o kullanılacak");
                    set_preferred_client(client);
                    fallback::PLAYBACK.clear();
                    fallback::CLIENTS.clear();
                    Self::cache_resolved(target, search, &found.1);
                    return Ok(found);
                }
                Err(e) if is_bot_block(&e) => warn!(client, "YouTube istemcisi de engellendi"),
                // Bu istemci bu videoyu açamadı; sıradaki denenir, hata sonda gösterilir.
                Err(e) => {
                    other_error.get_or_insert(e);
                }
            }
        }
        match other_error {
            Some(e) => Err(e),
            None => {
                // Yaş sınırı yalnız bu videoyu ilgilendirir.
                if fallback::is_block(&first_error) {
                    fallback::CLIENTS.note();
                }
                Err(first_error)
            }
        }
    }

    async fn fetch_with(&self, target: &str, search: bool, mut args: Vec<String>) -> Result<(Input, songbird::input::AuxMetadata), String> {
        // Tekil şarkı ve aramalarda YouTube çalma listesi ayrıştırmasını atlayarak hızı artırır.
        if !args.iter().any(|a| a == "--no-playlist") {
            args.push("--no-playlist".to_owned());
        }
        let source = if search {
            YoutubeDl::new_search_ytdl_like(self.ytdlp, self.http.clone(), target.to_owned())
        } else {
            YoutubeDl::new_ytdl_like(self.ytdlp, self.http.clone(), target.to_owned())
        }
        .user_args(args.clone());
        prefetch::Prefetched::resolve(source, args, Some(self.http.clone())).await.map_err(|e| e.to_string())
    }

    /// Arama sorgusunu veya bağlantıyı, önce Redis metaveri ve RAM ses önbelleğini denetleyerek
    /// çalınabilir bir kaynağa çevirir.
    ///
    /// - Durum A (Redis + RAM İsabeti — Sıfır yt-dlp): Şarkı daha önce dinlenmiş ve RAM önbelleğinde
    ///   (`bytes::Bytes`) hazırsa, yt-dlp ve Deno HİÇ çalıştırılmadan doğrudan RAM'den `<10 ms` içinde başlatılır.
    /// - Durum B (Redis Var, RAM Yok — restart/LRU sonrası): yt-dlp beklenmez;
    ///   bilgi hazır olduğundan anında sıraya eklenir; ses çalarken çözülür ve arka planda RAM önbelleğine alınır.
    /// - Durum C (Soğuk İstek): Normal `resolve_preferring_spotify` akışına devam edilir. Başarılı sonuç alındığında
    ///   arkaplanda hem Redis'e kaydedilir hem de RAM önbelleğine indirilir.
    async fn resolve_with_cache_unchecked(
        &self,
        query: &str,
        requester: UserId,
        guild_id: GuildId,
    ) -> Result<(Input, TrackInfo), String> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err("❌ Şarkı adı veya bağlantısı boş olamaz.".to_owned());
        }

        // 1. Redis'te metaveri kontrolü (fail-open)
        if let Some(ref redis) = self.redis {
            if let Some(meta) = meta_cache::get_cached_meta(redis, trimmed).await {
                // RAM önbelleğinde ses verisi hazır mı?
                if let Some(bytes) = cache::get_cached_audio(&meta.webpage_url) {
                    cache::touch_cached_audio(&meta.webpage_url);
                    let input = cache::memory_input(bytes);
                    let info = TrackInfo {
                        guild_id,
                        title: meta.title,
                        url: Some(meta.webpage_url),
                        duration: meta.duration_secs.map(Duration::from_secs),
                        thumbnail: meta.thumbnail,
                        requester,
                        announce: false,
                        spotify_url: None,
                        artist: None,
                        filter: Default::default(),
                    };
                    info!(
                        source = "redis+ram",
                        title = %info.title,
                        "Şarkı Redis metaveri + RAM önbelleğinden anında (<10ms) başlatıldı"
                    );
                    return Ok((input, info));
                }

                // Durum B: Redis'te meta var ama RAM'de yok -> bilgi hazır, ses çalarken çözülür
                let (input, info) = self.lazy_track(
                    meta.webpage_url.clone(),
                    meta.title.clone(),
                    meta.duration_secs.map(Duration::from_secs),
                    meta.thumbnail.clone(),
                    requester,
                    guild_id,
                );
                let http_clone = self.http.clone();
                let ytdlp_str = self.ytdlp.to_owned();
                let args_clone = self.args();
                let target_url = meta.webpage_url.clone();
                let dur = info.duration;
                tokio::spawn(async move {
                    let _ = cache::download_to_ram_cache(Some(&http_clone), &ytdlp_str, &args_clone, &target_url, None, None, dur).await;
                });
                return Ok((input, info));
            }
        }

        // Durum C: Standart Spotify/YouTube çözümlemesi
        let (input, info) = self.resolve_preferring_spotify(trimmed, requester, guild_id).await?;

        // Başarılı çözümleme sonrası arkaplanda hem Redis'e kaydet hem de RAM önbelleğine indir
        if info.url.is_some() && info.duration.is_some() {
            if let Some(ref redis) = self.redis {
                let redis_clone = redis.clone();
                let query_owned = trimmed.to_owned();
                let info_clone = info.clone();
                tokio::spawn(async move {
                    meta_cache::save_track_info(&redis_clone, &query_owned, &info_clone).await;
                });
            }

            if let Some(ref target_url) = info.url {
                let http_clone = self.http.clone();
                let ytdlp_str = self.ytdlp.to_owned();
                let args_clone = self.args();
                let target_clone = target_url.clone();
                let dur = info.duration;
                tokio::spawn(async move {
                    let _ = cache::download_to_ram_cache(
                        Some(&http_clone),
                        &ytdlp_str,
                        &args_clone,
                        &target_clone,
                        None,
                        None,
                        dur,
                    ).await;
                });
            }
        }

        Ok((input, info))
    }

    /// Şarkı adıysa ve Spotify anahtarı varsa önce Spotify'da arar: kart, kapak ve bağlantı Spotify'ın
    /// (resmî ad ve sanatçı), ses aynı şarkının YouTube kaydından çalınır (Spotify sesi DRM'li; hiçbir bot
    /// doğrudan çalamaz). Spotify'da bulunamazsa ya da anahtar yoksa doğrudan YouTube'da aranır.
    pub async fn resolve_preferring_spotify(&self, query: &str, requester: UserId, guild_id: GuildId) -> Result<(Input, TrackInfo), String> {
        let trimmed = query.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return self.resolve(trimmed, requester, guild_id).await;
        }
        // İkisi aynı anda: Spotify bulamazsa YouTube sonucu zaten hazırdır.
        let (spotify, youtube) = tokio::join!(extra::spotify_search(&self.http, trimmed), self.quick_search(trimmed));
        match spotify {
            Ok(Some(track)) => return self.resolve_spotify_track(&track, requester, guild_id).await,
            Ok(None) => {}
            Err(e) => warn!(error = ?e, "Spotify araması başarısız, YouTube'da aranıyor"),
        }
        match youtube {
            Some(hit) => Ok(self.lazy_hit(&hit, requester, guild_id)),
            None => self.resolve(trimmed, requester, guild_id).await,
        }
    }

    /// Spotify'daki bir şarkıyı YouTube'da bulup çalınabilir hâle getirir; kartta Spotify bilgileri görünür.
    async fn resolve_spotify_unchecked(&self, track: &extra::SpotifyTrack, requester: UserId, guild_id: GuildId) -> Result<(Input, TrackInfo), String> {
        let query = format!("{} - {}", track.artists, track.title);

        // Fast-path: Redis meta + RAM cache
        if let Some(ref redis) = self.redis {
            if let Some(meta) = meta_cache::get_cached_meta(redis, &query).await {
                if let Some(bytes) = cache::get_cached_audio(&meta.webpage_url) {
                    cache::touch_cached_audio(&meta.webpage_url);
                    let input = cache::memory_input(bytes);
                    let info = TrackInfo {
                        guild_id,
                        title: if track.artists.is_empty() { track.title.clone() } else { query },
                        url: Some(meta.webpage_url),
                        duration: meta.duration_secs.map(Duration::from_secs),
                        thumbnail: track.cover.clone().or(meta.thumbnail),
                        requester,
                        announce: false,
                        spotify_url: track.url.clone(),
                        artist: Some(track.artists.clone()).filter(|a| !a.is_empty()),
                        filter: Default::default(),
                    };
                    info!(
                        source = "redis+ram(spotify)",
                        title = %info.title,
                        "Spotify parçası Redis metaveri + RAM önbelleğinden anında (<10ms) başlatıldı"
                    );
                    return Ok((input, info));
                }
            }
        }

        let (input, mut info) = self.resolve(&query, requester, guild_id).await?;
        info.title = if track.artists.is_empty() { track.title.clone() } else { query.clone() };
        info.spotify_url = track.url.clone();
        if !track.artists.is_empty() {
            info.artist = Some(track.artists.clone());
        }
        if track.cover.is_some() {
            info.thumbnail = track.cover.clone();
        }

        if info.url.is_some() && info.duration.is_some() {
            if let Some(ref redis) = self.redis {
                let redis_clone = redis.clone();
                let query_clone = query.clone();
                let info_clone = info.clone();
                tokio::spawn(async move {
                    meta_cache::save_track_info(&redis_clone, &query_clone, &info_clone).await;
                });
            }

            if let Some(ref target_url) = info.url {
                let http_clone = self.http.clone();
                let ytdlp_str = self.ytdlp.to_owned();
                let args_clone = self.args();
                let target_clone = target_url.clone();
                let dur = info.duration;
                tokio::spawn(async move {
                    let _ = cache::download_to_ram_cache(
                        Some(&http_clone),
                        &ytdlp_str,
                        &args_clone,
                        &target_clone,
                        None,
                        None,
                        dur,
                    ).await;
                });
            }
        }

        Ok((input, info))
    }

    /// Çalma listesindeki parçaları okur (en fazla `limit` tane). Hata mesajı kullanıcıya gösterilir.
    pub async fn playlist(&self, url: &str, requester: UserId, guild_id: GuildId, limit: usize) -> Result<Playlist, String> {
        if !(extra::is_media_site(url) && extra::is_public_url(url).await) {
            return Err("❌ Bu bağlantı okunamaz. Herkese açık bir YouTube / SoundCloud listesi ver.".to_owned());
        }
        let output = tokio::time::timeout(
            PLAYLIST_TIMEOUT,
            Command::new(self.ytdlp)
                .args(self.args())
                // Bir fazlası istenir: liste sınırdan uzun mu anlamak için.
                .args(["--flat-playlist", "-J", "--no-warnings", "--playlist-end", &(limit + 1).to_string()])
                .arg(url.trim())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| "❌ Çalma listesi çok uzun sürede okunamadı, tekrar dene.".to_owned())?
        .map_err(|e| {
            warn!(error = %e, "yt-dlp çalıştırılamadı");
            "❌ Müzik için gereken **yt-dlp** programı çalıştırılamadı.".to_owned()
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(url, error = %stderr.trim(), "Çalma listesi okunamadı");
            return Err("❌ Çalma listesi okunamadı. Bağlantının herkese açık bir liste olduğundan emin ol.".to_owned());
        }
        let json: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|_| "❌ Çalma listesi bilgisi anlaşılamadı.".to_owned())?;
        let (title, mut entries, skipped) = parse_playlist(&json, limit + 1);
        let truncated = entries.len() > limit;
        entries.truncate(limit);

        let tracks = entries
            .into_iter()
            .map(|entry| {
                let input = prefetch::Prefetched::lazy(
                    entry.url.clone(),
                    YoutubeDl::new_ytdl_like(self.ytdlp, self.http.clone(), entry.url.clone()).user_args(self.args()),
                    self.args(),
                    Some(self.http.clone()),
                );
                let info = TrackInfo {
                    guild_id,
                    title: entry.title,
                    url: Some(entry.url),
                    duration: entry.duration,
                    thumbnail: None,
                    requester,
                    announce: false,
                    spotify_url: None,
                    artist: None,
                    filter: Default::default(),
                };
                (input, info)
            })
            .collect();
        Ok(Playlist { title, tracks, skipped, truncated })
    }

    /// YouTube'da arama yapar (`/ara youtube`). Hata mesajı kullanıcıya gösterilir.
    pub async fn search_youtube(&self, query: &str, limit: usize) -> Result<Vec<SearchResult>, String> {
        self.warm_download();
        match innertube::search(&self.http, query, limit).await {
            Ok(hits) if !hits.is_empty() => {
                return Ok(hits
                    .into_iter()
                    .map(|h| SearchResult { url: h.url(), title: h.title, channel: h.channel, duration: h.duration })
                    .collect());
            }
            Ok(_) => {}
            Err(e) => warn!(error = %e, "Hızlı YouTube araması başarısız, yt-dlp ile aranıyor"),
        }
        // Sorgu yt-dlp'ye tek argüman olarak gider; baştaki "-" seçenek sanılmasın diye önek hep var.
        let target = format!("ytsearch{limit}:{}", query.trim());
        let output = tokio::time::timeout(
            SEARCH_TIMEOUT,
            Command::new(self.ytdlp)
                .args(self.args())
                .args(["--flat-playlist", "-J", "--no-warnings"])
                .arg(target)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| "❌ Arama çok uzun sürdü, tekrar dene.".to_owned())?
        .map_err(|e| {
            warn!(error = %e, "yt-dlp çalıştırılamadı");
            "❌ Arama için gereken **yt-dlp** programı çalıştırılamadı.".to_owned()
        })?;
        if !output.status.success() {
            warn!(error = %String::from_utf8_lossy(&output.stderr).trim(), "YouTube araması yapılamadı");
            return Err("❌ YouTube araması şu an yapılamıyor.".to_owned());
        }
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|_| "❌ Arama sonucu anlaşılamadı.".to_owned())?;
        Ok(parse_search(&json, limit))
    }

    /// Botun ses kanalına bağlı olduğundan emin olur; henüz bağlı değilse anında bağlanır ve sağırlaştırır.
    pub async fn ensure_connected(
        &self,
        http: &Arc<Http>,
        guild_id: GuildId,
        voice_channel: ChannelId,
    ) -> anyhow::Result<Arc<Mutex<Call>>> {
        let first_join = self.songbird.get(guild_id).is_none();
        if first_join {
            // Discord konuşmacıların ses kaynaklarını bağlanır bağlanmaz bildirir; dinleyici önceden kurulur.
            let call = self.songbird.get_or_insert(guild_id);
            let mut call = call.lock().await;
            crate::recording::watch_speakers(&mut call, guild_id);
            rejoin::watch(&mut call, self, guild_id);
        }
        let call = self.songbird.join(guild_id, voice_channel).await?;
        if first_join {
            self.session_started.insert(guild_id, std::time::Instant::now());
            let mut handler = call.lock().await;
            if let Err(e) = handler.deafen(true).await {
                warn!(guild = %guild_id, error = %e, "Bot kendini sağırlaştıramadı");
            }
            handler.add_global_event(
                Event::Periodic(Duration::from_secs(60), None),
                IdleLeaver::new(Arc::downgrade(&self.0), Arc::clone(http), guild_id),
            );
            info!(guild = %guild_id, channel = %voice_channel, "Ses kanalına katılındı");
        }
        // Kanal sunucunun izin verdiği en yüksek bit hızına çekilir; kodlayıcı da kanalın değerinde
        // kodlar (songbird varsayılanı 128 kbps).
        Shared::boost_bitrate_later(&self.0, http, guild_id, voice_channel, Arc::clone(&call));
        Ok(call)
    }

    /// Şarkı sunucunun süre sınırını aşıyorsa üyeye gösterilecek açıklama.
    pub fn too_long(&self, info: &TrackInfo) -> Option<String> {
        let limit = self.settings(info.guild_id).max_length_secs;
        let length = info.duration.filter(|d| limit > 0 && d.as_secs() > u64::from(limit))?;
        Some(format!("⏱️ **{}** çok uzun ({}). Bu sunucuda en fazla {limit} saniyelik şarkılara izin veriliyor.", tidy::tidy(&info.title), format_duration(length)))
    }

    /// Şarkı bu sunucuda sıraya alınmıyorsa (engelli ya da çok uzun) üyeye gösterilecek neden.
    pub fn refused(&self, info: &TrackInfo) -> Option<String> {
        self.blocked(info).or_else(|| self.too_long(info))
    }

    /// Şarkı adı, bağlantı, çalma listesi ya da Spotify bağlantısı: çalınacaklar (en fazla `room`) ve listeyse adı ile sığmayan var mı.
    async fn find_songs(&self, query: &str, requester: UserId, guild_id: GuildId, room: usize) -> Result<(Vec<(Input, TrackInfo)>, Option<(String, bool)>), String> {
        if let Some((kind, id)) = extra::spotify_link(query) {
            let found = extra::spotify(&self.http, &kind, &id).await.map_err(|e| {
                warn!(error = ?e, "Spotify okunamadı");
                format!("❌ Spotify bağlantısı okunamadı: {e}")
            })?;
            if kind != extra::SpotifyKind::Track {
                let cut = found.tracks.len() > room;
                let tracks = found.tracks.into_iter().take(room).collect();
                return Ok((self.spotify_inputs(tracks, requester, guild_id), Some((found.name, cut))));
            }
            let track = found.tracks.first().ok_or("❌ Spotify'da şarkı bulunamadı.")?;
            return Ok((vec![self.resolve_spotify_track(track, requester, guild_id).await?], None));
        }
        if is_playlist_url(query) {
            let list = self.playlist(query, requester, guild_id, room).await?;
            return Ok((list.tracks, Some((list.title, list.truncated))));
        }
        Ok((vec![self.resolve_with_cache(query, requester, guild_id).await?], None))
    }

    /// Kartın "Ekle" formu ve panel: şarkıyı ya da listeyi bulup sıraya ekler. `Err`: üyeye gösterilecek neden.
    /// `text_channel` yoksa kart eski kanalında, o da yoksa ses kanalının sohbetinde.
    pub async fn add_song(
        &self,
        http: &Arc<Http>,
        guild_id: GuildId,
        voice_channel: ChannelId,
        text_channel: Option<ChannelId>,
        requester: UserId,
        query: &str,
    ) -> Result<Added, String> {
        let queued = match self.songbird.get(guild_id) {
            Some(call) => call.lock().await.queue().len(),
            None => 0,
        };
        if queued >= MAX_QUEUE {
            return Err(format!("📜 Kuyruk dolu (en fazla {MAX_QUEUE} şarkı)."));
        }
        let (items, list) = self.find_songs(query, requester, guild_id, MAX_QUEUE - queued).await?;
        let Some((_, first)) = items.first() else {
            return Err("❌ Çalma listesinde çalınabilir şarkı bulunamadı.".to_owned());
        };
        let title = first.title.clone();
        let text_channel = text_channel.or_else(|| self.text_channels.get(&guild_id).map(|c| *c)).unwrap_or(voice_channel);
        let done = self.enqueue_many(Arc::clone(http), guild_id, voice_channel, text_channel, items).await.map_err(|e| {
            warn!(guild = %guild_id, error = ?e, "Şarkı eklenemedi");
            "❌ Ses kanalına katılamadım. Kanalda **Bağlan** ve **Konuş** iznim olduğundan emin ol.".to_owned()
        })?;
        if done.added == 0 {
            return Err(match done.blocked.into_iter().next() {
                Some(reason) if list.is_none() => reason,
                _ => "🚫 Listedeki şarkıların hepsi bu sunucuda engelli ya da çok uzun.".to_owned(),
            });
        }
        // Boş sırada başlayan ilk şarkı kendiliğinden duyurulmaz (`/çal` kartını kendi gönderir).
        if done.position == 0 {
            tokio::spawn(Shared::post_card(Arc::clone(&self.0), Arc::clone(http), guild_id));
        }
        Ok(match list {
            Some((name, cut)) => Added::List { name, songs: done.added, skipped: done.blocked.len(), cut },
            None => Added::Song { title, position: done.position },
        })
    }

    /// Gerekirse ses kanalına katılır ve parçayı kuyruğa ekler.
    pub async fn enqueue(
        &self,
        http: Arc<Http>,
        guild_id: GuildId,
        voice_channel: ChannelId,
        text_channel: ChannelId,
        input: Input,
        info: TrackInfo,
    ) -> anyhow::Result<Enqueued> {
        self.enqueue_many(http, guild_id, voice_channel, text_channel, vec![(input, info)])
            .await
    }

    /// Gerekirse ses kanalına (bir kez) katılır ve parçaları sırayla kuyruğa ekler.
    pub async fn enqueue_many(
        &self,
        http: Arc<Http>,
        guild_id: GuildId,
        voice_channel: ChannelId,
        text_channel: ChannelId,
        items: Vec<(Input, TrackInfo)>,
    ) -> anyhow::Result<Enqueued> {
        self.text_channels.insert(guild_id, text_channel);

        // Engelliler ve çok uzunlar ayıklanır; üyeye nedeni söylenir (`Enqueued::blocked`). Hepsi ayıklanırsa kanala girilmez.
        let (items, blocked): (Vec<_>, Vec<_>) = items.into_iter().partition(|(_, info)| self.refused(info).is_none());
        let blocked: Vec<String> = blocked.iter().filter_map(|(_, info)| self.refused(info)).collect();
        if items.is_empty() {
            return Ok(Enqueued { position: 0, added: 0, blocked });
        }
        if let Some(seed) = items.last().and_then(|(_, i)| i.url.as_deref()).and_then(extra::youtube_video_id) {
            self.seeds.insert(guild_id, seed);
        }
        let call = self.ensure_connected(&http, guild_id, voice_channel).await?;
        let mut handler = call.lock().await;

        // Otomatik çalmanın sıraya koyduğu dolgu şarkılar çıkarılır: üyenin şarkısı hemen sıradadır.
        let fillers = handler.queue().modify_queue(|q| {
            let mut out = Vec::new();
            let mut i = 1;
            while i < q.len() {
                if self.autoplayed.contains(&q[i].uuid()) {
                    out.extend(q.remove(i));
                } else {
                    i += 1;
                }
            }
            out
        });
        for track in &fillers {
            self.autoplayed.remove(&track.uuid());
            self.tracks.remove(&track.uuid());
            let _ = track.stop();
        }

        let position = handler.queue().len();
        let added = Shared::push(&self.0, &mut handler, &http, items).len();
        drop(handler);

        Ok(Enqueued { position, added, blocked })
    }

    /// Müziği durdurur, kuyruğu temizler ve kanaldan ayrılır.
    pub async fn stop_and_leave(&self, guild_id: GuildId) {
        self.session_started.remove(&guild_id);
        self.autoplay_tasks.remove(&guild_id);
        self.failures.remove(&guild_id);
        self.empty_channels.remove(&guild_id);
        self.card_tasks.remove(&guild_id);
        self.rejoining.remove(&guild_id);
        self.position_offsets.remove(&guild_id);
        self.played.remove(&guild_id);
        self.seeds.remove(&guild_id);
        if let Some(call) = self.songbird.get(guild_id) {
            call.lock().await.queue().stop();
        }
        if let Err(e) = self.songbird.remove(guild_id).await {
            warn!(guild = %guild_id, error = %e, "Ses kanalından ayrılırken hata");
        }
        self.restore_bitrate_later(guild_id);
        self.tracks.retain(|_, t| t.guild_id != guild_id);
        self.stopped.notify_one();
        announce_change(guild_id);
    }

    /// Ses kanalı değişikliklerinde: bot yalnız kaldıysa (7/24 kapalıysa) veya kanaldan atıldıysa ayrılır.
    pub async fn on_voice_state_update(&self, ctx: &serenity::Context, guild_id: GuildId) {
        if !self.postpone_if_rejoining(ctx, guild_id) {
            self.check_listeners(ctx, guild_id).await;
        }
    }

    async fn check_listeners(&self, ctx: &serenity::Context, guild_id: GuildId) {
        let Some(call) = self.songbird.get(guild_id) else {
            return;
        };
        let bot_channel = call.lock().await.current_channel().map(|c| ChannelId::new(c.0.get()));
        let humans_left = bot_channel.map_or(0, |channel| humans_in(&ctx.cache, guild_id, channel));

        if humans_left > 0 {
            self.empty_channels.remove(&guild_id);
            return;
        }
        // 7/24 modunda kanal boşalsa da kalınır (bot kanaldan atıldıysa yine temizlenir).
        let settings = self.settings(guild_id);
        if bot_channel.is_some() && settings.always_on {
            return;
        }
        if bot_channel.is_none() || settings.idle_disconnect_secs == 0 {
            info!(guild = %guild_id, "Ses kanalında kimse kalmadı, ayrılınıyor");
            self.leave_empty(ctx, guild_id, bot_channel.is_some()).await;
            return;
        }
        // Zaten bekleme sayacı varsa yenisini kurma.
        if self.empty_channels.contains_key(&guild_id) {
            return;
        }
        let since = std::time::Instant::now();
        self.empty_channels.insert(guild_id, since);
        info!(guild = %guild_id, wait = settings.idle_disconnect_secs, "Ses kanalında kimse kalmadı, boşta bekleme devrede");

        // Songbird'ün periyodik olayına güvenmeden (çalma yokken tetiklenmeyebilir) kendi zamanlayıcımız.
        let music = self.clone();
        let ctx = ctx.clone();
        let wait = Duration::from_secs(u64::from(settings.idle_disconnect_secs));
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            // Bu arada biri geldi ya da yeni bir bekleme başladıysa vazgeç.
            if music.empty_channels.get(&guild_id).map(|t| *t) != Some(since) {
                return;
            }
            let Some(call) = music.songbird.get(guild_id) else {
                music.empty_channels.remove(&guild_id);
                return;
            };
            let channel = call.lock().await.current_channel().map(|c| ChannelId::new(c.0.get()));
            if music.settings(guild_id).always_on && channel.is_some() {
                music.empty_channels.remove(&guild_id);
                return;
            }
            if channel.is_some_and(|c| humans_in(&ctx.cache, guild_id, c) > 0) {
                music.empty_channels.remove(&guild_id);
                return;
            }
            info!(guild = %guild_id, "Ses kanalında kimse kalmadı (süre doldu), ayrılınıyor");
            music.leave_empty(&ctx, guild_id, true).await;
        });
    }

    async fn leave_empty(&self, ctx: &serenity::Context, guild_id: GuildId, announce: bool) {
        let text_channel = self.text_channels.get(&guild_id).map(|c| *c);
        self.stop_and_leave(guild_id).await;
        if let (Some(channel), true) = (text_channel, announce) {
            let _ = channel.say(&ctx.http, "👋 Ses kanalında kimse kalmadığı için ayrıldım.").await;
        }
    }
}

/// İstek yardımcı bota mı gitmeli? Üyenin kanalında olan çalar seçilir; ikisi de orada değilse
/// boştaki (önce ana bot); ikisi de başka kanaldaysa ana bot (komut "başka kanalda çalıyorum" der).
pub fn use_helper(main_at: Option<ChannelId>, helper_at: Option<ChannelId>, user: Option<ChannelId>) -> bool {
    if user.is_none() || main_at == user {
        return false;
    }
    helper_at == user || (main_at.is_some() && helper_at.is_none())
}

/// Kanaldaki bot olmayan üye sayısı. Önbellekteki ses durumlarında `member` her zaman dolu
/// gelmediği için bot kontrolü üye önbelleğinden de yapılır.
fn humans_in(cache: &serenity::Cache, guild_id: GuildId, channel: ChannelId) -> usize {
    let bot_id = cache.current_user().id;
    cache.guild(guild_id).map_or(1, |guild| {
        guild
            .voice_states
            .values()
            .filter(|vs| vs.channel_id == Some(channel) && vs.user_id != bot_id)
            .filter(|vs| {
                let is_bot = vs.member.as_ref().map(|m| m.user.bot).or_else(|| guild.members.get(&vs.user_id).map(|m| m.user.bot));
                is_bot != Some(true)
            })
            .count()
    })
}

impl Shared {
    /// Çalan şarkı ve kartta gösterilecek anlık durum (kapak adresi yoksa burada tamamlanır).
    pub async fn card_state(&self, guild_id: GuildId) -> Option<(TrackInfo, card::CardState)> {
        let call = self.songbird.get(guild_id)?;
        let queue = call.lock().await.queue().clone();
        let current = queue.current()?;
        let mut info = self.tracks.get(&current.uuid()).map(|t| t.value().clone())?;
        self.ensure_cover(current.uuid(), &mut info).await;
        let state = track_state(&current).await.ok()?;
        let next = queue
            .current_queue()
            .get(1)
            .and_then(|h| self.tracks.get(&h.uuid()).map(|t| t.title.clone()))
            .map(|title| card::split_title(&title))
            .map(|(artist, song)| artist.map_or_else(|| song.clone(), |a| format!("{a} - {song}")));
        let effective_position = self.track_position(guild_id, state.position, &info);
        let speed = info.filter.get().speed();
        Some((
            info,
            card::CardState {
                speed,
                volume: self.volume_of(guild_id),
                paused: matches!(state.playing, songbird::tracks::PlayMode::Pause),
                looping: state.loops != songbird::tracks::LoopState::default(),
                upcoming: queue.len().saturating_sub(1),
                position: effective_position,
                next,
            },
        ))
    }

    /// Kapak adresi yoksa bulur: YouTube'da video kimliğinden, Spotify'da Spotify'ın oEmbed
    /// servisinden. Sonuç parça bilgisine yazılır (bir kez denenir; bulunamazsa boş kalır).
    pub(crate) async fn ensure_cover(&self, id: Uuid, info: &mut TrackInfo) {
        if info.thumbnail.is_some() {
            return;
        }
        let cover = match (&info.spotify_url, info.url.as_deref().and_then(extra::youtube_video_id)) {
            (_, Some(video)) => Some(extra::youtube_cover(&video)),
            (Some(spotify), None) => extra::spotify_cover(&self.http, spotify).await,
            (None, None) => None,
        };
        // Boş dizgi = denendi ama yok (her güncellemede tekrar sorulmasın).
        info.thumbnail = Some(cover.unwrap_or_default());
        if let Some(mut stored) = self.tracks.get_mut(&id) {
            stored.thumbnail = info.thumbnail.clone();
        }
    }

    /// Kapak görselini indirip çözümler (son kapaklar bellekte tutulur).
    async fn cover_image(&self, url: &str) -> Option<Arc<image::RgbaImage>> {
        if !url.starts_with("http") {
            return None;
        }
        if let Some(cached) = self.covers.get(url) {
            return cached.clone();
        }
        let bytes = async {
            self.http.get(url).timeout(Duration::from_secs(6)).send().await.ok()?.bytes().await.ok()
        }
        .await;
        let decoded = match bytes {
            Some(bytes) => tokio::task::spawn_blocking(move || render::decode_image(&bytes)).await.ok().flatten().map(Arc::new),
            None => None,
        };
        if self.covers.len() > 40 {
            self.covers.clear();
        }
        self.covers.insert(url.to_owned(), decoded.clone());
        decoded
    }

    /// İsteyen kişinin görünen adı (önbellekli).
    async fn requester_name(&self, http: &Http, user: UserId) -> String {
        if let Some(name) = self.names.get(&user) {
            return name.clone();
        }
        let name = match user.to_user(http).await {
            Ok(u) => u.global_name.unwrap_or(u.name),
            Err(_) => "?".to_owned(),
        };
        self.names.insert(user, name.clone());
        name
    }

    async fn guild_name(&self, http: &Http, guild_id: GuildId) -> String {
        if let Some(name) = self.guild_names.get(&guild_id) {
            return name.clone();
        }
        let name = match guild_id.to_partial_guild(http).await {
            Ok(g) => g.name,
            Err(_) => "AxBot".to_owned(),
        };
        self.guild_names.insert(guild_id, name.clone());
        name
    }

    /// Kartı çizer: (JPEG, üst satır, butonlar).
    pub(crate) async fn render_card(&self, http: &Http, guild_id: GuildId) -> Option<(Vec<u8>, String, Vec<serenity::CreateActionRow>)> {
        let (info, state) = self.card_state(guild_id).await?;
        let cover = match info.thumbnail.as_deref() {
            Some(url) => self.cover_image(url).await,
            None => None,
        };
        let source = card::source_of(&info);
        let (artist, title) = card::split_title(&info.title);
        let data = render::CardData {
            title,
            artist,
            source: source.name.to_owned(),
            accent: source.accent,
            position: state.position,
            duration: info.duration,
            paused: state.paused,
            looping: state.looping,
            volume_percent: (state.volume * 100.0).round() as u32,
            upcoming: state.upcoming,
            requester: self.requester_name(http, info.requester).await,
            next: state.next.clone(),
            brand: self.guild_name(http, guild_id).await,
        };
        let _permit = crate::cards::RENDER_SEMAPHORE.acquire().await.ok();
        let jpeg = tokio::task::spawn_blocking(move || render::render(&data, cover.as_deref()))
            .await
            .ok()?
            .map_err(|e| warn!(error = ?e, "Şarkı kartı çizilemedi"))
            .ok()?;
        Some((jpeg, card::content(&info, &state), card::buttons(&info, &state)))
    }

    /// Yeni şarkı başladı: kartı metin kanalına gönderir (olay dinleyicisinden ayrı görevde çağrılır).
    /// Kartı metin kanalına normal mesaj olarak gönderir (önceki kart silinir). Gönderildiyse `true`.
    pub(crate) async fn post_card(this: Arc<Self>, http: Arc<Http>, guild_id: GuildId) -> bool {
        // Önceki şarkının kartı hemen kaldırılır: yoksa canlı güncelleme onu da yeni şarkıyla
        // yeniden çizer ve sohbette aynı şarkının iki kartı görünür.
        if let Some((_, (old_channel, old_message))) = this.cards.remove(&guild_id) {
            delete_card(&http, old_channel, old_message).await;
        }
        // Parça bilgisinin oturması için kısa bekleme (sıradaki şarkı yeni başladı).
        tokio::time::sleep(Duration::from_millis(300)).await;
        let Some(channel) = this.text_channels.get(&guild_id).map(|c| *c) else {
            return false;
        };
        let Some(message) = this.card_message(&http, guild_id).await else {
            return false;
        };
        match channel.send_message(&http, message).await {
            Ok(sent) => {
                Self::replace_card(&this, &http, guild_id, channel, sent.id).await;
                true
            }
            Err(e) => {
                warn!(channel = %channel, error = %e, "Şarkı kartı gönderilemedi");
                false
            }
        }
    }

    async fn card_message(&self, http: &Http, guild_id: GuildId) -> Option<serenity::CreateMessage> {
        let (jpeg, content, buttons) = self.render_card(http, guild_id).await?;
        Some(
            serenity::CreateMessage::new()
                .content(content)
                // Şarkı adları yükleyenin elinde: içindeki @everyone / rol etiketleri kimseyi çağırmasın.
                .allowed_mentions(serenity::CreateAllowedMentions::new())
                .add_file(serenity::CreateAttachment::bytes(jpeg, CARD_FILE))
                .components(buttons),
        )
    }

    /// Kartı kanalın en altına taşır: yenisi (bildirimsiz) gönderilir, sonra eskisi silinir. Gönderilemezse eskisi kalır.
    async fn move_card(this: &Arc<Self>, http: &Http, guild_id: GuildId, old: (ChannelId, serenity::MessageId)) {
        let Some(message) = this.card_message(http, guild_id).await else { return };
        let sent = match old.0.send_message(http, message.flags(serenity::MessageFlags::SUPPRESS_NOTIFICATIONS)).await {
            Ok(sent) => sent.id,
            Err(e) => {
                debug!(channel = %old.0, error = %e, "Şarkı kartı en alta taşınamadı");
                return;
            }
        };
        // Gönderilirken yeni şarkının kartı geldiyse o kalır, bu silinir.
        let moved = this.cards.get_mut(&guild_id).is_some_and(|mut card| {
            let same = *card == old;
            if same {
                card.1 = sent;
            }
            same
        });
        delete_card(http, old.0, if moved { old.1 } else { sent }).await;
    }

    /// Sıradaki parçayı arka planda önceden çözümler ve RAM önbelleğine indirir (şarkı geçişini anında ve sıfır gecikmeli yapar).
    pub(crate) async fn prefetch_next(this: Arc<Self>, guild_id: GuildId) {
        let Some(call) = this.songbird.get(guild_id) else { return; };
        let next_track = {
            let handler = call.lock().await;
            let queue = handler.queue().current_queue();
            queue.get(1).and_then(|h| this.tracks.get(&h.uuid()).map(|t| (t.url.clone(), t.duration, t.title.clone(), fallback::Song::of(&t))))
        };
        let Some((Some(target), duration, title, song)) = next_track else { return; };
        if !target.is_empty() {
            if cache::has_cached_audio(&target) {
                cache::touch_cached_audio(&target);
                return;
            }
            let _ = Music(Arc::clone(&this)).fetch(&target, false).await;
            if fallback::is_youtube(&target) && fallback::PLAYBACK.active() {
                // Şarkı değişince arama beklenmesin.
                let _ = fallback::find(&song).await;
                return;
            }
            let res = cache::download_to_ram_cache(
                Some(&this.http),
                this.ytdlp,
                &this.args(),
                &target,
                None,
                None,
                duration,
            )
            .await;
            if res.is_ok() {
                if let Some(ref redis) = this.redis {
                    let redis_clone = redis.clone();
                    let target_clone = target.clone();
                    let info = TrackInfo {
                        guild_id,
                        title,
                        url: Some(target.clone()),
                        duration,
                        thumbnail: None,
                        requester: UserId::new(1),
                        announce: false,
                        spotify_url: None,
                        artist: None,
                        filter: Default::default(),
                    };
                    tokio::spawn(async move {
                        meta_cache::save_track_info(&redis_clone, &target_clone, &info).await;
                    });
                }
            }
        }
    }

    /// Süresi bilinmeyen çalan şarkının süresini yt-dlp'den öğrenir (çoğunlukla önbellekten) ve kartı yeniler:
    /// kalan süre ve atlama menüsü böylece listeden / otomatik çalmadan gelen şarkıda da görünür.
    /// Üyenin eklediği şarkı süre sınırını aşıyorsa geçilir.
    pub(crate) async fn fill_duration(this: Arc<Self>, http: Arc<Http>, id: Uuid) {
        let Some((Some(url), guild_id)) = this.tracks.get(&id).map(|t| (t.url.clone(), t.guild_id)) else {
            return;
        };
        let Ok((_, meta)) = Music(Arc::clone(&this)).fetch(&url, false).await else {
            return;
        };
        let Some(duration) = meta.duration.filter(|d| !d.is_zero()) else {
            return;
        };
        let filled = this.tracks.get_mut(&id).is_some_and(|mut t| t.duration.is_none() && {
            t.duration = Some(duration);
            true
        });
        if !filled {
            return;
        }
        if let Some(reason) = Self::skip_too_long(&this, id, guild_id).await {
            let channel = this.text_channels.get(&guild_id).map(|c| *c);
            if let Some(channel) = channel {
                let message = serenity::CreateMessage::new().content(reason).allowed_mentions(serenity::CreateAllowedMentions::new());
                let _ = channel.send_message(&http, message).await;
            }
            return;
        }
        this.refresh_card_now(&http, guild_id).await;
    }

    /// Çalan şarkı süre sınırını aşıyorsa geçer ve nedenini döner.
    async fn skip_too_long(this: &Arc<Self>, id: Uuid, guild_id: GuildId) -> Option<String> {
        // Otomatik çalmanın seçtiği geçilmez: sınır çok kısaysa her seçilen geçilir, döngü hiç bitmez.
        if this.autoplayed.contains(&id) {
            return None;
        }
        let info = this.tracks.get(&id).map(|t| t.clone())?;
        let reason = Music(Arc::clone(this)).too_long(&info)?;
        let queue = this.songbird.get(guild_id)?.lock().await.queue().clone();
        if queue.current()?.uuid() != id {
            return None;
        }
        this.forget_end.insert(id);
        if queue.skip().is_err() {
            this.forget_end.remove(&id);
            return None;
        }
        Some(reason)
    }

    /// Kartı hemen yeniden çizer (buton/ses değişikliğinden sonra).
    pub(crate) async fn refresh_card_now(&self, http: &Http, guild_id: GuildId) {
        announce_change(guild_id);
        let edits = self.card_edits(guild_id);
        // Takılan istek kilidi bırakmasaydı kart bir daha güncellenmezdi.
        if tokio::time::timeout(CARD_ROUND_LIMIT, edits.latest(self.edit_card(http, guild_id))).await.is_err() {
            warn!(guild = %guild_id, "Şarkı kartı güncellemesi takıldı");
        }
    }

    fn card_edits(&self, guild_id: GuildId) -> Arc<CardEdits> {
        Arc::clone(&self.card_edits.entry(guild_id).or_default())
    }

    async fn edit_card(&self, http: &Http, guild_id: GuildId) {
        let Some((channel, message)) = self.cards.get(&guild_id).map(|c| *c) else {
            return;
        };
        if let Some((jpeg, content, buttons)) = self.render_card(http, guild_id).await {
            let edit = serenity::EditMessage::new()
                .content(content)
                .allowed_mentions(serenity::CreateAllowedMentions::new())
                .new_attachment(serenity::CreateAttachment::bytes(jpeg, CARD_FILE))
                .components(buttons);
            if let Err(e) = channel.edit_message(http, message, edit).await {
                tracing::debug!(error = %e, "Şarkı kartı güncellenemedi");
            }
        }
    }

    pub(crate) async fn replace_card(this: &Arc<Self>, http: &Arc<Http>, guild_id: GuildId, channel: ChannelId, message: serenity::MessageId) {
        if let Some((old_channel, old_message)) = this.cards.insert(guild_id, (channel, message)) {
            if old_message != message {
                delete_card(http, old_channel, old_message).await;
            }
        }
        // Sunucu başına tek güncelleme görevi.
        if this.card_tasks.insert(guild_id) {
            tokio::spawn(Self::live_card(Arc::clone(this), Arc::clone(http), guild_id));
        }
    }

    /// Kartı şarkıyla birlikte günceller (ilerleme çubuğu, duraklatma, sıra). Müzik bitince
    /// son kartı kaldırıp kapanır.
    async fn live_card(this: Arc<Self>, http: Arc<Http>, guild_id: GuildId) {
        loop {
            let mut live = LiveCard::default();
            loop {
                tokio::time::sleep(CARD_REFRESH).await;
                let mut stop = false;
                // Tur takılırsa (ses kilidi, Discord isteği) görev ölmez: zaman aşımında sonraki tura geçilir.
                crate::supervise::round("muzik-karti", CARD_ROUND_LIMIT, async {
                    stop = Self::card_round(&this, &http, guild_id, &mut live).await;
                })
                .await;
                if stop {
                    break;
                }
            }
            this.card_tasks.remove(&guild_id);
            // Görev kapanırken yeni şarkının kartı kaydedildiyse `replace_card` görevi hâlâ açık sanıp yenisini
            // başlatmamış olabilir (kart eski şarkıda takılı kalıyordu): o zaman bu görev devam eder.
            if this.cards.contains_key(&guild_id) && this.songbird.get(guild_id).is_some() && this.card_tasks.insert(guild_id) {
                continue;
            }
            break;
        }
    }

    /// Canlı kartın bir turu; görev bitmeliyse `true`.
    async fn card_round(this: &Arc<Self>, http: &Arc<Http>, guild_id: GuildId, live: &mut LiveCard) -> bool {
        // Yalnızca bu kart hâlâ kayıtlıysa unutulur: arada yeni şarkının kartı gelmiş olabilir.
        let forget = |message: serenity::MessageId| {
            this.cards.remove_if(&guild_id, |_, c| c.1 == message);
        };
        let Some((channel, message)) = this.cards.get(&guild_id).map(|c| *c) else {
            // Yeni şarkının kartı gönderiliyor olabilir; müzik tamamen bittiyse görev kapanır.
            return this.songbird.get(guild_id).is_none();
        };
        let Some(call) = this.songbird.get(guild_id) else {
            delete_card(http, channel, message).await;
            forget(message);
            return true;
        };
        let in_vc = call.lock().await.current_channel().is_some();
        if !in_vc {
            delete_card(http, channel, message).await;
            forget(message);
            return true;
        }
        let Some((info, state)) = this.card_state(guild_id).await else {
            // Şarkı geçişlerinde (otomatik çalma şarkı ararken) kısa süre çalan olmaz; kart hemen silinmez.
            live.idle_rounds += 1;
            if live.idle_rounds < 3 {
                return false;
            }
            // Müzik bitti: son kart da sohbette kalmasın.
            delete_card(http, channel, message).await;
            forget(message);
            return true;
        };
        live.idle_rounds = 0;
        // Değişen bir şey yoksa Discord'a istek atılmaz.
        let key = (message, info.title.clone(), state.position.as_secs() / CARD_REFRESH.as_secs(), state.paused, state.looping, state.upcoming);
        if live.last_key.as_ref() == Some(&key) {
            return false;
        }
        // Kart şu an başka yerden güncelleniyorsa (düğme, panel) arkasında beklenmez; sonraki tur bakar.
        let edits = this.card_edits(guild_id);
        let Ok(_busy) = edits.busy.try_lock() else {
            return false;
        };
        let Some((jpeg, content, buttons)) = this.render_card(http, guild_id).await else {
            return false;
        };
        let edit = serenity::EditMessage::new()
            .content(content)
            .allowed_mentions(serenity::CreateAllowedMentions::new())
            .new_attachment(serenity::CreateAttachment::bytes(jpeg, CARD_FILE))
            .components(buttons);
        match channel.edit_message(http, message, edit).await {
            Ok(_) => live.last_key = Some(key),
            // Kart silinmiş: unutulur; yeni şarkının kartı geldiyse onunla devam edilir.
            Err(e) if is_unknown_message(&e) => {
                forget(message);
                return !this.cards.contains_key(&guild_id) && this.songbird.get(guild_id).is_none();
            }
            // Geçici hata (hız sınırı, ağ): kart bırakılmaz, sonraki turda yeniden denenir.
            Err(e) => tracing::debug!(error = %e, "Şarkı kartı güncellenemedi; sonraki turda yeniden denenecek"),
        }
        false
    }

    /// Parçaları kuyruğa ekler ve olay dinleyicilerini bağlar. `Call` kilidi çağıranda tutulur.
    fn push(this: &Arc<Self>, handler: &mut Call, http: &Arc<Http>, items: Vec<(Input, TrackInfo)>) -> Vec<Uuid> {
        let Some(guild_id) = items.first().map(|(_, info)| info.guild_id) else {
            return Vec::new();
        };
        let mut added = Vec::with_capacity(items.len());
        let volume = gain(this.volume_of(guild_id));
        for (input, mut info) in items {
            // Engelli şarkı hiçbir yoldan (otomatik çalma, önceki, radyo dahil) sıraya girmez.
            if let Some(reason) = this.blocked(&info) {
                info!(guild = %guild_id, title = %info.title, reason, "Engelli şarkı sıraya alınmadı");
                continue;
            }
            // Kart, sıra, duyuru ve ses kanalı durumu temiz adı gösterir.
            info.title = tidy::tidy(&info.title);
            let input = filters::wrap(input, guild_id, &this.filters, &info.filter, Some(fallback::Song::of(&info)));
            // Sıraya eklenenler (veya otomatik çalınanlar) başlayınca duyurulur.
            info.announce = info.announce || !handler.queue().is_empty();
            // `Call::enqueue` her parça için süreyi öğrenmek üzere yt-dlp çalıştırır (parça başına
            // birkaç saniye; 100 şarkılık listede dakikalarca kilit). Süre zaten bilindiği için
            // doğrudan eklenir; sonraki parça bitişe 30 sn kala hazırlanır (ses adresi önceden çözülür).
            let preload = info.duration.map(|d| d.saturating_sub(Duration::from_secs(30)));
            let queue = handler.queue().clone();
            let handle = queue.add_with_preload(Track::new(input).volume(volume), handler, preload);
            this.tracks.insert(handle.uuid(), info);
            added.push(handle.uuid());
            for (event, notice) in [
                (TrackEvent::Playable, TrackNotice::Audible),
                (TrackEvent::Play, TrackNotice::Started),
                (TrackEvent::Loop, TrackNotice::Looped),
                (TrackEvent::End, TrackNotice::Ended),
                (TrackEvent::Error, TrackNotice::Failed),
            ] {
                let notifier = TrackNotifier {
                    http: Arc::clone(http),
                    music: Arc::downgrade(this),
                    notice,
                };
                if let Err(e) = handle.add_event(Event::Track(event), notifier) {
                    warn!(error = %e, "Parça olayı eklenemedi");
                }
            }
        }
        announce_change(guild_id);
        added
    }

    /// Biten şarkıyı "önceki şarkı" geçmişine ekler.
    pub(crate) fn remember_played(&self, info: TrackInfo) {
        if info.url.is_none() {
            return;
        }
        let mut played = self.played.entry(info.guild_id).or_default();
        played.push_back(info);
        while played.len() > PLAYED_LEN {
            played.pop_front();
        }
    }

    /// Çalan YouTube şarkısını (kimliği ve adı) geçmişe ekler; otomatik çalma ikisini de tekrar seçmez.
    fn remember(&self, guild_id: GuildId, video_id: String, title: &str) {
        let mut history = self.history.entry(guild_id).or_default();
        for entry in [video_id, extra::song_key(title)] {
            history.retain(|id| *id != entry);
            history.push_back(entry);
        }
        while history.len() > HISTORY_LEN {
            history.pop_front();
        }
    }

    /// Son şarkıya benzer bir şarkıyı (YouTube Mix) sıraya ekler. `ahead`: şarkı BAŞLARKEN çağrılır ve
    /// yalnızca sırada başka şarkı yoksa ekler; böylece sıradaki şarkı bitişe 30 sn kala hazırlanır ve
    /// geçiş beklemesiz olur. `ahead` değilse şarkı bittikten sonra kuyruk boşsa ekler (yedek yol).
    async fn autoplay_after(this: Arc<Self>, http: Arc<Http>, finished: TrackInfo, ahead: bool) {
        let guild_id = finished.guild_id;
        if this.failures.get(&guild_id).is_some_and(|n| *n >= MAX_FAILURES) {
            return;
        }
        // Bitişten hemen sonra sıradaki şarkı başlamış olabilir; kısa bekleyip bakılır. Bekleme kilitten
        // ÖNCE: yoksa yeni başlayan şarkının önceden eklemesi kilide takılıp atlanıyordu.
        if !ahead {
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
        if !this.autoplay_tasks.insert(guild_id) {
            return;
        }
        struct AutoplayGuard<'a>(&'a dashmap::DashSet<GuildId>, GuildId);
        impl Drop for AutoplayGuard<'_> {
            fn drop(&mut self) {
                self.0.remove(&self.1);
            }
        }
        let _guard = AutoplayGuard(&this.autoplay_tasks, guild_id);
        let Some(call) = this.songbird.get(guild_id) else {
            return;
        };
        // Önceden eklemede sırada en fazla çalan şarkı olmalı; bitişte kuyruk boş olmalı. Arama sürerken
        // şarkı geçildiyse (kuyruk boş) yine eklenir: bitiş yolu bu görev sürerken çalışmaz.
        let wanted_len = usize::from(ahead);
        if call.lock().await.queue().len() > wanted_len {
            return;
        }
        // Önce üyenin son eklediği şarkının benzerleri (otomatik şarkıdan otomatik şarkıya zincir konudan
        // kayıyordu); hepsi çalındıysa biten şarkınınkiler.
        let mut seeds: Vec<String> = this.seeds.get(&guild_id).map(|s| s.clone()).into_iter().collect();
        seeds.extend(finished.url.as_deref().and_then(extra::youtube_video_id));
        seeds.dedup();
        let recent: Vec<String> = this.history.get(&guild_id).map(|h| h.iter().cloned().collect()).unwrap_or_default();
        let mut next = None;
        // Engelli şarkı / şarkıcı Mix listesinde atlanır.
        let (songs, artists) = this.settings.get(&guild_id).map(|s| (s.blocked_songs.clone(), s.blocked_artists.clone())).unwrap_or_default();
        let skip = move |title: &str, url: &str, channel: Option<&str>| blocklist::check(&songs, &artists, title, Some(url), channel).is_some();
        for seed in &seeds {
            match extra::related_track(this.ytdlp, &this.args(), seed, &recent, &skip).await {
                Ok(Some(found)) => {
                    next = Some(found);
                    break;
                }
                Ok(None) => {}
                Err(e) => warn!(guild = %guild_id, error = ?e, "Otomatik çalma için şarkı bulunamadı"),
            }
        }
        let Some(next) = next else { return };
        let input = prefetch::Prefetched::lazy(
            next.url.clone(),
            YoutubeDl::new_ytdl_like(this.ytdlp, this.http.clone(), next.url.clone()).user_args(this.args()),
            this.args(),
            Some(this.http.clone()),
        );
        let info = TrackInfo {
            guild_id,
            title: next.title,
            url: Some(next.url),
            duration: next.duration,
            thumbnail: None,
            requester: finished.requester,
            announce: true,
            spotify_url: None,
            artist: next.channel,
            filter: Default::default(),
        };
        let mut handler = call.lock().await;
        if handler.queue().len() > wanted_len || handler.current_channel().is_none() {
            return;
        }
        for id in Shared::push(&this, &mut handler, &http, vec![(input, info)]) {
            this.autoplayed.insert(id);
        }
        info!(guild = %guild_id, "Otomatik çalma: benzer şarkı eklendi");
    }
}

/// Otomatik çalma bu kadar şarkı üst üste çalınamayınca durur (YouTube engelinde sonsuza kadar şarkı değiştiriyordu).
pub(crate) const MAX_FAILURES: u32 = 3;

/// Sarma sürerken şarkı değişti (geçildi, bitti ya da başka biri sardı).
const SONG_CHANGED: &str = "Şarkı bu arada değişti.";

/// Parça sarılırken `seeking` içinde tutulur; sarma yarıda kesilse de çıkarılır.
struct SeekHold<'a>(&'a dashmap::DashSet<Uuid>, Uuid);

impl<'a> SeekHold<'a> {
    fn new(seeking: &'a dashmap::DashSet<Uuid>, id: Uuid) -> Self {
        seeking.insert(id);
        Self(seeking, id)
    }
}

impl Drop for SeekHold<'_> {
    fn drop(&mut self) {
        self.0.remove(&self.1);
    }
}

/// Kartı en alta taşıma isteği bekleyenler.
#[derive(Default)]
struct CardBump {
    last: u64,
    since: Option<std::time::Instant>,
}

impl CardBump {
    fn ask(&mut self, now: std::time::Instant) -> u64 {
        self.last += 1;
        self.since.get_or_insert(now);
        self.last
    }

    /// Beklemesi biten istek kartı taşımalı mı: ardından başka mesaj gelmediyse ya da ilk mesajdan beri çok beklendiyse.
    fn take(&mut self, ticket: u64, now: std::time::Instant) -> bool {
        let due = self.since.is_some_and(|since| ticket == self.last || now.duration_since(since) >= CARD_BUMP_LIMIT);
        if due {
            self.since = None;
        }
        due
    }
}

/// Kart düzenlemelerinin sırası. Discord kanal başına düzenlemeyi sınırlar: her tık ayrı istek atsaydı (ses çubuğu)
/// istekler dizilir, kart dakikaya yakın geride kalırdı.
#[derive(Default)]
struct CardEdits {
    asked: AtomicU64,
    busy: Mutex<()>,
}

impl CardEdits {
    /// Süren düzenleme bitince `edit`'i çalıştırır; beklerken yenisi istendiyse yalnız sonuncusu çalışır (güncel hâli o çizer).
    async fn latest(&self, edit: impl Future<Output = ()>) {
        let ticket = self.asked.fetch_add(1, Ordering::Relaxed) + 1;
        let _busy = self.busy.lock().await;
        if self.asked.load(Ordering::Relaxed) == ticket {
            edit.await;
        }
    }
}

/// Parçanın anlık durumu. Ses bağlantısı kopukken songbird hiç cevap vermez; süresiz beklenirse düğmeler ve kart takılır.
pub async fn track_state(track: &TrackHandle) -> anyhow::Result<songbird::tracks::TrackState> {
    match tokio::time::timeout(Duration::from_secs(2), track.get_info()).await {
        Ok(state) => Ok(state?),
        Err(_) => anyhow::bail!("ses motoru cevap vermedi"),
    }
}

/// Canlı kart görevinin turlar arası durumu.
#[derive(Default)]
struct LiveCard {
    last_key: Option<(serenity::MessageId, String, u64, bool, bool, usize)>,
    idle_rounds: u32,
}

/// Bir kart turunun en uzun süresi (çizim + Discord isteği).
const CARD_ROUND_LIMIT: Duration = Duration::from_secs(40);

/// Discord "mesaj yok" (silinmiş / erişilemez) dedi mi? Bu durumda kart bırakılır; diğer hatalarda denenmeye devam edilir.
fn is_unknown_message(error: &serenity::Error) -> bool {
    let text = error.to_string();
    text.contains("Unknown Message") || text.contains("Unknown Channel") || text.contains("Missing Access")
}

/// Çalan şarkının nereden sayılacağı.
#[derive(Clone, Copy, Default)]
pub(crate) struct Offset {
    /// Şarkının içindeki başlangıç noktası.
    at: Duration,
    /// Başlangıçta songbird'ün sayacı: yeniden açılarak başa dönen döngüde sayaç sıfırlanmaz.
    played: Duration,
    /// Şarkı sarılırken ffmpeg ile yeniden açıldı.
    reopened: bool,
}

impl Offset {
    /// Döngü: şarkı baştan başladı.
    pub(crate) fn restart(&mut self, played: Duration) {
        self.at = Duration::ZERO;
        self.played = played;
    }

    /// Başlangıçtan beri çalınan süre. Sayaç geriye gittiyse songbird onu kendisi sıfırlamıştır.
    fn since(&self, played: Duration) -> Duration {
        played.checked_sub(self.played).unwrap_or(played)
    }
}

/// Şarkının içindeki konum: çalınan süre × hız + sarma ofseti; süresi biliniyorsa onunla sınırlı.
pub fn position_in_song(played: Duration, offset: Duration, speed: f64, total: Option<Duration>) -> Duration {
    let position = offset + played.mul_f64(speed.max(0.0));
    total.map_or(position, |t| position.min(t))
}

/// Şarkı kartını siler; silinemezse (izin yok vb.) loglanır.
async fn delete_card(http: &Http, channel: ChannelId, message: serenity::MessageId) {
    if let Err(e) = channel.delete_message(http, message).await {
        // Kart zaten silinmişse (Unknown Message) sorun değil.
        if !e.to_string().contains("Unknown Message") {
            warn!(channel = %channel, error = %e, "Eski şarkı kartı silinemedi");
        }
    }
}

/// `tools/<ad>.exe` (Windows) veya `tools/<ad>` varsa tam yolunu döner.
fn find_tool(dir: &Path, name: &str) -> Option<String> {
    let candidates = [dir.join(format!("{name}.exe")), dir.join(name)];
    candidates
        .iter()
        .find(|p| p.is_file())
        .and_then(|p| std::fs::canonicalize(p).ok())
        .map(|p: PathBuf| {
            // Windows'un `\\?\` önekini kaldır; bazı programlar bu biçimi anlamaz.
            let s = p.to_string_lossy().into_owned();
            s.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(s)
        })
}

/// `/ara youtube` sonucu.
pub struct SearchResult {
    pub url: String,
    pub title: String,
    pub channel: Option<String>,
    pub duration: Option<Duration>,
}

/// yt-dlp `ytsearchN: --flat-playlist -J` çıktısı → sonuçlar.
fn parse_search(json: &serde_json::Value, limit: usize) -> Vec<SearchResult> {
    let (_, entries, _) = parse_playlist(json, limit);
    let channels: std::collections::HashMap<&str, &str> = json
        .get("entries")
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| {
                    let url = e.get("webpage_url").or_else(|| e.get("url")).and_then(serde_json::Value::as_str)?;
                    let channel = e.get("channel").or_else(|| e.get("uploader")).and_then(serde_json::Value::as_str)?;
                    Some((url, channel))
                })
                .collect()
        })
        .unwrap_or_default();
    entries
        .into_iter()
        .map(|entry| SearchResult {
            channel: channels.get(entry.url.as_str()).map(|c| (*c).to_owned()),
            url: entry.url,
            title: entry.title,
            duration: entry.duration,
        })
        .collect()
}

struct PlaylistEntry {
    url: String,
    title: String,
    duration: Option<Duration>,
}

/// yt-dlp `--flat-playlist -J` çıktısı → (liste adı, parçalar, atlanan sayısı).
fn parse_playlist(json: &serde_json::Value, limit: usize) -> (String, Vec<PlaylistEntry>, usize) {
    let title = json
        .get("title")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Çalma listesi")
        .to_owned();
    let mut skipped = 0;
    let entries = json
        .get("entries")
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| {
                    let entry_title = e.get("title").and_then(serde_json::Value::as_str).unwrap_or_default();
                    let url = e
                        .get("webpage_url")
                        .or_else(|| e.get("url"))
                        .and_then(serde_json::Value::as_str)
                        .filter(|u| u.starts_with("http"));
                    // Özel/silinmiş videolar çalınamaz.
                    let unavailable = entry_title.starts_with("[Private") || entry_title.starts_with("[Deleted");
                    match url {
                        Some(url) if !unavailable => Some(PlaylistEntry {
                            url: url.to_owned(),
                            title: if entry_title.is_empty() { "Bilinmeyen parça".to_owned() } else { entry_title.to_owned() },
                            duration: e
                                .get("duration")
                                .and_then(serde_json::Value::as_f64)
                                .filter(|d| d.is_finite() && *d > 0.0)
                                .map(Duration::from_secs_f64),
                        }),
                        _ => {
                            skipped += 1;
                            None
                        }
                    }
                })
                .take(limit)
                .collect()
        })
        .unwrap_or_default();
    (title, entries, skipped)
}

/// "3:45" veya "1:02:03".
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Kuyrukta `from`'daki parçayı `to`'ya taşır (0 = çalan parça; ona dokunulmaz). Taşınan parçayı döner.
/// Sona eklenen `count` parçayı çalanın hemen arkasına taşır (çalan yoksa en başa).
fn move_tail_to_front<T>(queue: &mut VecDeque<T>, count: usize) {
    let tail: Vec<T> = queue.drain(queue.len().saturating_sub(count)..).collect();
    let at = usize::from(!queue.is_empty());
    for (k, item) in tail.into_iter().enumerate() {
        queue.insert(at + k, item);
    }
}

fn reorder<T>(queue: &mut VecDeque<T>, from: usize, to: usize) -> Option<&T> {
    if from == 0 || to == 0 || from >= queue.len() || to >= queue.len() {
        return None;
    }
    let item = queue.remove(from)?;
    queue.insert(to, item);
    queue.get(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn burst_of_clicks_edits_the_card_twice() {
        let (edits, done) = (CardEdits::default(), AtomicU64::new(0));
        let edit = || {
            edits.latest(async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                done.fetch_add(1, Ordering::Relaxed);
            })
        };
        tokio::join!(edit(), edit(), edit(), edit(), edit(), edit());
        assert_eq!(done.load(Ordering::Relaxed), 2, "ilk tık hemen, sonuncusu en güncel hâliyle");
        edit().await;
        assert_eq!(done.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn previous_tracks_go_right_after_current() {
        let mut q: VecDeque<u8> = [1, 2, 3, 8, 9].into_iter().collect();
        move_tail_to_front(&mut q, 2);
        assert_eq!(q, [1, 8, 9, 2, 3]);
        let mut single: VecDeque<u8> = [8].into_iter().collect();
        move_tail_to_front(&mut single, 1);
        assert_eq!(single, [8]);
    }

    #[test]
    fn helper_takes_the_second_channel() {
        let (a, b, c) = (Some(ChannelId::new(1)), Some(ChannelId::new(2)), Some(ChannelId::new(3)));
        assert!(!use_helper(None, None, a), "ikisi boşsa ana bot");
        assert!(!use_helper(a, b, a), "üyenin kanalındaki ana bot");
        assert!(use_helper(a, b, b), "üyenin kanalındaki yardımcı");
        assert!(use_helper(a, None, b), "ana bot meşgulse yardımcı");
        assert!(!use_helper(None, a, b), "yardımcı meşgulse ana bot");
        assert!(!use_helper(a, b, c), "ikisi de meşgulse ana bot");
        assert!(!use_helper(a, None, None), "ses kanalında olmayan üye");
    }

    #[test]
    fn reorders_queue_without_touching_current() {
        let mut q: VecDeque<char> = "çabcd".chars().collect();
        assert_eq!(reorder(&mut q, 4, 1), Some(&'d'));
        assert_eq!(q.iter().collect::<String>(), "çdabc");
        assert_eq!(reorder(&mut q, 1, 4), Some(&'d'));
        assert_eq!(q.iter().collect::<String>(), "çabcd");
        // Çalan parça (0) taşınamaz, yerine de bir şey konamaz; sınır dışı numaralar reddedilir.
        assert_eq!(reorder(&mut q, 0, 2), None);
        assert_eq!(reorder(&mut q, 2, 0), None);
        assert_eq!(reorder(&mut q, 5, 1), None);
        assert_eq!(reorder(&mut q, 1, 5), None);
        assert_eq!(q.iter().collect::<String>(), "çabcd");
        assert_eq!(reorder(&mut q, 2, 2), Some(&'b'));
    }

    #[test]
    fn detects_playlist_links() {
        assert!(is_playlist_url("https://www.youtube.com/playlist?list=PL123"));
        assert!(is_playlist_url("https://youtube.com/watch?v=abc&list=PL123"));
        assert!(is_playlist_url("https://soundcloud.com/artist/sets/album"));
        assert!(!is_playlist_url("https://www.youtube.com/watch?v=abc"));
        assert!(!is_playlist_url("tarkan list= şarkı"));
    }

    #[test]
    fn parses_flat_playlist() {
        let json = serde_json::json!({
            "title": "Favoriler",
            "entries": [
                { "url": "https://www.youtube.com/watch?v=a", "title": "Bir", "duration": 200.0 },
                { "url": "https://www.youtube.com/watch?v=b", "title": "[Private video]", "duration": null },
                { "url": "https://www.youtube.com/watch?v=c", "title": "Üç", "duration": null },
                { "url": "https://www.youtube.com/watch?v=d", "title": "Dört" }
            ]
        });
        let (title, entries, skipped) = parse_playlist(&json, 2);
        assert_eq!(title, "Favoriler");
        assert_eq!(skipped, 1);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].title, "Bir");
        assert_eq!(entries[0].duration, Some(Duration::from_secs(200)));
        assert_eq!(entries[1].title, "Üç");
        assert_eq!(entries[1].duration, None);
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(Duration::from_secs(5)), "0:05");
        assert_eq!(format_duration(Duration::from_secs(225)), "3:45");
        assert_eq!(format_duration(Duration::from_secs(3723)), "1:02:03");
    }

    /// Sarılan şarkı sıranın başına geçer, sıradakiler kaybolmaz; bu arada geçilen şarkı geri gelmez.
    #[tokio::test]
    async fn a_seeked_song_takes_the_place_of_the_old_one() -> anyhow::Result<()> {
        let guild = GuildId::new(6);
        let music = Music::test_queue(guild, &["bir", "iki", "üç"]).await?;
        let http = Arc::new(Http::new(""));
        let call = music.songbird.get(guild).ok_or_else(|| anyhow::anyhow!("ses bağlantısı yok"))?;
        let titles = || async { music.queued(guild).await.into_iter().map(|(_, t)| t.title).collect::<Vec<_>>() };
        let fresh = || music.lazy_track("https://youtu.be/dQw4w9WgXcQ".to_owned(), String::new(), None, None, UserId::new(1), guild).0;
        let (old, info) = music.queued(guild).await.swap_remove(0);
        music.autoplayed.insert(old);

        let new = music.replace_current(&mut *call.lock().await, &http, old, false, fresh(), info.clone()).map(|h| h.uuid());
        let new = new.ok_or_else(|| anyhow::anyhow!("yerine konmadı"))?;
        assert_eq!(titles().await, ["bir", "iki", "üç"]);
        assert_eq!(music.queued(guild).await[0].0, new);
        assert!(music.track_info(old).is_none() && music.autoplayed.contains(&new));

        // Eski parça artık çalmıyor: ikinci sarma onu geri getirmez.
        assert!(music.replace_current(&mut *call.lock().await, &http, old, false, fresh(), info.clone()).is_none());
        assert_eq!(titles().await, ["bir", "iki", "üç"]);

        // Şarkı sarılırken düştü, "iki" başladı: şarkı yine başa gelir, "iki" sırada bekler.
        let dead = call.lock().await.queue().dequeue(0).ok_or_else(|| anyhow::anyhow!("sıra boş"))?;
        music.tracks.remove(&dead.uuid());
        assert_eq!(titles().await, ["iki", "üç"]);
        assert!(music.replace_current(&mut *call.lock().await, &http, dead.uuid(), true, fresh(), info).is_some());
        assert_eq!(titles().await, ["bir", "iki", "üç"]);
        Ok(())
    }

    /// Art arda mesajlarda kart bir kez taşınır; sohbet hiç durmazsa da yukarıda kalmaz.
    #[test]
    fn a_busy_chat_moves_the_card_once_in_a_while() {
        let start = std::time::Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut bump = CardBump::default();
        let (first, second) = (bump.ask(at(0)), bump.ask(at(1)));
        assert!(!bump.take(first, at(3)));
        assert!(bump.take(second, at(4)));
        // Saniyede bir mesaj: 15. saniyede taşınır, sonra sayım yeniden başlar.
        let tickets: Vec<u64> = (10..40).map(|s| bump.ask(at(s))).collect();
        assert!(!bump.take(tickets[0], at(13)));
        assert!(bump.take(tickets[12], at(25)));
        assert!(!bump.take(tickets[13], at(26)));
        let next = bump.ask(at(41));
        assert!(!bump.take(tickets[14], at(42)));
        assert!(bump.take(next, at(44)));
    }

    /// Sarılan şarkı döngüde başa dönünce konum da sıfırdan sayılır (songbird'ün sayacı sıfırlansa da sürse de).
    #[tokio::test]
    async fn position_follows_seek_and_loop() -> anyhow::Result<()> {
        let guild = GuildId::new(42);
        let music = Music::test_queue(guild, &["bir"]).await?;
        let (_, mut info) = music.queued(guild).await.swap_remove(0);
        let s = Duration::from_secs;
        info.duration = Some(s(180));
        assert_eq!(music.track_position(guild, s(12), &info), s(12));
        music.position_offsets.insert(guild, Offset { at: s(90), played: Duration::ZERO, reopened: true });
        assert_eq!(music.track_position(guild, s(12), &info), s(102));

        music.position_offsets.entry(guild).or_default().restart(s(90));
        assert_eq!(music.track_position(guild, s(95), &info), s(5));
        assert_eq!(music.track_position(guild, s(3), &info), s(3));
        info.filter = filters::Applied::new(filters::Filter::Nightcore);
        assert_eq!(music.track_position(guild, s(98), &info), s(10));
        Ok(())
    }
}

/// Gerçek YouTube araması + ses çözme testi (Discord'a bağlanmaz). Elle:
/// `cargo test live_resolves_and_decodes_youtube -- --ignored --nocapture`
#[cfg(test)]
impl Music {
    /// Ses kanalına bağlanmadan dolu bir sıra (songbird bağlantısızken çalmaz; yalnızca sıra işlemleri denenebilir).
    pub async fn test_queue(guild_id: GuildId, titles: &[&str]) -> anyhow::Result<Self> {
        let music = Self::new(Songbird::serenity(), reqwest::Client::new());
        music.songbird.initialise_client_data(1, UserId::new(1));
        let call = music.songbird.get_or_insert(guild_id);
        let items = titles
            .iter()
            .map(|title| music.lazy_track("https://youtu.be/dQw4w9WgXcQ".to_owned(), (*title).to_owned(), None, None, UserId::new(1), guild_id))
            .collect();
        Shared::push(&music.0, &mut *call.lock().await, &Arc::new(Http::new("")), items);
        Ok(music)
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use songbird::input::codecs::{get_codec_registry, get_probe};

    #[tokio::test]
    #[ignore = "gerçek yt-dlp ve YouTube'a istek atar"]
    async fn live_resolves_and_decodes_youtube() -> anyhow::Result<()> {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let version = music.ytdlp_version().await;
        println!("yt-dlp: {version:?} · program: {} · ek argümanlar: {:?}", music.ytdlp, music.ytdlp_args);

        let started = std::time::Instant::now();
        let (input, info) = music
            .resolve("Tarkan Şımarık", UserId::new(1), GuildId::new(1))
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        println!("çözüldü ({:.1} sn): {} · {:?} · {:?}", started.elapsed().as_secs_f64(), info.title, info.duration, info.url);

        let playable = input
            .make_playable_async(get_codec_registry(), get_probe())
            .await?;
        assert!(playable.is_playable(), "ses çözülemedi");
        println!("çalınabilir ses akışı hazır ({:.1} sn)", started.elapsed().as_secs_f64());
        Ok(())
    }

    /// Panelden eklenebilen bağlantı türleri: YouTube listesi, Spotify albümü ve tek Spotify şarkısı.
    /// `cargo test live_finds_lists_and_spotify -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "gerçek yt-dlp, YouTube ve Spotify'a istek atar"]
    async fn live_finds_lists_and_spotify() -> anyhow::Result<()> {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let find = |query: &'static str| {
            let music = music.clone();
            async move { music.find_songs(query, UserId::new(1), GuildId::new(1), 3).await.map_err(|e| anyhow::anyhow!(e)) }
        };
        let (youtube, album, track) = tokio::join!(
            find("https://www.youtube.com/playlist?list=PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf"),
            find("https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy"),
            find("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC"),
        );
        for (name, found) in [("youtube", youtube), ("albüm", album), ("şarkı", track)] {
            match found {
                Ok((items, list)) => println!("{name}: {} şarkı, ilk: {:?}, liste: {list:?}", items.len(), items.first().map(|(_, i)| &i.title)),
                Err(e) => println!("{name}: HATA {e}"),
            }
        }
        Ok(())
    }

    /// Çalma listesini kuyruğa eklemek beklemeden olmalı (eski `enqueue` parça başına yt-dlp çalıştırıyordu).
    /// `cargo test live_playlist_enqueue_is_instant -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "gerçek yt-dlp ve YouTube'a istek atar"]
    async fn live_playlist_enqueue_is_instant() -> anyhow::Result<()> {
        use songbird::tracks::TrackQueue;
        use songbird::{Config, Driver};

        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let search = "https://www.youtube.com/results?search_query=t%C3%BCrk%C3%A7e+pop&sp=EgIQAw%253D%253D";
        let found = music.playlist(search, UserId::new(1), GuildId::new(1), 1).await.map_err(|e| anyhow::anyhow!(e))?;
        let url = found.tracks.first().and_then(|(_, i)| i.url.clone()).ok_or_else(|| anyhow::anyhow!("liste yok"))?;

        // Eski yöntem: 3 parça.
        let old = music.playlist(&url, UserId::new(1), GuildId::new(1), 3).await.map_err(|e| anyhow::anyhow!(e))?;
        let mut driver = Driver::new(Config::default());
        let queue = TrackQueue::new();
        let started = std::time::Instant::now();
        for (input, _) in old.tracks {
            queue.add(Track::new(input), &mut driver).await;
        }
        let old_secs = started.elapsed().as_secs_f64();
        queue.stop();

        // Yeni yöntem: 25 parça.
        let new = music.playlist(&url, UserId::new(1), GuildId::new(1), 25).await.map_err(|e| anyhow::anyhow!(e))?;
        let count = new.tracks.len();
        let queue = TrackQueue::new();
        let started = std::time::Instant::now();
        for (input, info) in new.tracks {
            let preload = info.duration.map(|d| d.saturating_sub(Duration::from_secs(5)));
            queue.add_with_preload(Track::new(input), &mut driver, preload);
        }
        let new_secs = started.elapsed().as_secs_f64();
        queue.stop();
        println!("eski yöntem: 3 parça {old_secs:.1} sn · yeni yöntem: {count} parça {new_secs:.3} sn");
        assert!(new_secs < 1.0, "liste ekleme yavaş: {new_secs} sn");
        Ok(())
    }

    /// `cargo test live_reads_youtube_playlist -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "gerçek yt-dlp ve YouTube'a istek atar"]
    async fn live_reads_youtube_playlist() -> anyhow::Result<()> {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        // Sabit bir liste silinebilir; bu yüzden aramayla herkese açık bir liste bulunur.
        let search = "https://www.youtube.com/results?search_query=t%C3%BCrk%C3%A7e+pop&sp=EgIQAw%253D%253D";
        let found = music.playlist(search, UserId::new(1), GuildId::new(1), 1).await.map_err(|e| anyhow::anyhow!(e))?;
        let url = found
            .tracks
            .first()
            .and_then(|(_, info)| info.url.clone())
            .ok_or_else(|| anyhow::anyhow!("çalma listesi bulunamadı"))?;
        assert!(is_playlist_url(&url), "arama liste döndürmedi: {url}");

        let started = std::time::Instant::now();
        let playlist = music.playlist(&url, UserId::new(1), GuildId::new(1), 5).await.map_err(|e| anyhow::anyhow!(e))?;
        println!(
            "{} → {} şarkı (atlanan {}, kesildi {}) {:.1} sn",
            playlist.title,
            playlist.tracks.len(),
            playlist.skipped,
            playlist.truncated,
            started.elapsed().as_secs_f64()
        );
        for (_, info) in &playlist.tracks {
            println!("  • {} {:?}", info.title, info.duration);
        }
        assert!(!playlist.tracks.is_empty() && playlist.tracks.len() <= 5);

        let (input, _) = playlist.tracks.into_iter().next().ok_or_else(|| anyhow::anyhow!("boş liste"))?;
        let playable = input.make_playable_async(get_codec_registry(), get_probe()).await?;
        assert!(playable.is_playable(), "listedeki ilk şarkı çözülemedi");
        println!("ilk şarkı çalınabilir ({:.1} sn)", started.elapsed().as_secs_f64());
        Ok(())
    }

    #[test]
    fn test_music_settings_default_values_and_serde_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let defaults = MusicSettings::default();
        assert!(!defaults.always_on);
        assert!(!defaults.autoplay);
        assert_eq!(defaults.idle_disconnect_secs, 60);
        assert_eq!(defaults.max_session_mins, 0);
        assert_eq!(defaults.default_volume, 60);
        assert_eq!(defaults.max_length_secs, 0);
        assert_eq!(defaults.dj_role, None);

        let custom = MusicSettings {
            always_on: true,
            autoplay: true,
            idle_disconnect_secs: 120,
            max_session_mins: 60,
            default_volume: 80,
            max_length_secs: 600,
            dj_role: Some(999988887777),
            track_notices: false,
            voice_status: false,
            blocked_songs: vec!["dQw4w9WgXcQ".to_owned()],
            blocked_artists: vec!["Tarkan".to_owned()],
        };
        let json = serde_json::to_string(&custom)?;
        let parsed: MusicSettings = serde_json::from_str(&json)?;
        assert_eq!(parsed, custom);
        Ok(())
    }

    #[test]
    fn test_music_settings_backward_compatibility_with_old_json() -> Result<(), Box<dyn std::error::Error>> {
        let old_extras_json = r#"{"dj_role": 123456789}"#;
        let parsed: MusicSettings = serde_json::from_str(old_extras_json)?;
        assert_eq!(parsed.dj_role, Some(123456789));
        assert_eq!(parsed.idle_disconnect_secs, 60);
        assert_eq!(parsed.default_volume, 60);
        assert!(!parsed.always_on);
        assert!(!parsed.autoplay);
        assert!(parsed.track_notices && parsed.voice_status);

        let old_bool_json = r#"{"always_on": true, "autoplay": false}"#;
        let parsed2: MusicSettings = serde_json::from_str(old_bool_json)?;
        assert!(parsed2.always_on);
        assert!(!parsed2.autoplay);
        assert_eq!(parsed2.idle_disconnect_secs, 60);
        assert_eq!(parsed2.dj_role, None);
        Ok(())
    }

    #[test]
    fn test_can_manage_dj_rules() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let cache = serenity::Cache::new();
        let guild_id = GuildId::new(100);
        let user1 = UserId::new(1);
        let user2 = UserId::new(2);
        let channel = ChannelId::new(50);

        // Default settings: dj_role is None -> everyone can manage
        assert!(music.can_manage(&cache, guild_id, user1, channel, None));
        assert!(music.can_manage(&cache, guild_id, user2, channel, Some(user1)));

        // Set DJ role
        let settings = MusicSettings {
            dj_role: Some(999),
            ..Default::default()
        };
        music.settings.insert(guild_id, settings);

        // Requester can always manage their own song even if DJ role is set
        assert!(music.can_manage(&cache, guild_id, user1, channel, Some(user1)));
    }

    #[test]
    fn only_dj_manager_or_requester_controls_music() -> anyhow::Result<()> {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let (guild, voice) = (GuildId::new(1), ChannelId::new(104));
        let mut json = crate::web::live_tests::preview_guild(9);
        let member = |id: u64, roles: &[&str]| {
            serde_json::json!({ "user": { "id": id.to_string(), "username": "deneme", "discriminator": "0000", "avatar": null }, "roles": roles,
                "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0 })
        };
        let listens = |id: u64| {
            serde_json::json!({ "user_id": id.to_string(), "channel_id": "104", "session_id": "x", "deaf": false, "mute": false,
                "self_deaf": false, "self_mute": false, "self_video": false, "suppress": false, "request_to_speak_timestamp": null })
        };
        json["members"] = serde_json::json!([member(1, &[]), member(2, &["11"]), member(3, &["12"])]);
        json["voice_states"] = serde_json::json!([listens(2), listens(3)]);
        let cache = serenity::Cache::new();
        cache.update(&mut serde_json::from_value::<serenity::GuildCreateEvent>(json)?);
        let refused = |user: u64| music.dj_problem(&cache, guild, UserId::new(user), voice, None).is_some();
        assert!(!refused(3), "DJ rolü seçilmemişse herkes yönetir");
        music.settings.insert(guild, MusicSettings { dj_role: Some(11), ..Default::default() });
        assert!(refused(3));
        assert!(!refused(2), "DJ");
        assert!(!refused(1), "sunucu sahibi");
        assert!(music.can_manage(&cache, guild, UserId::new(3), voice, Some(UserId::new(3))), "şarkıyı ekleyen");
        Ok(())
    }

    #[test]
    fn test_volume_of_and_default_volume() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let guild_id = GuildId::new(42);

        // Varsayılan: 60 -> 0.60
        let v0 = music.volume_of(guild_id);
        assert!((v0 - 0.60).abs() < 0.001);

        // Sunucu ayarlarında default_volume = 80 -> 0.80
        music.settings.insert(guild_id, MusicSettings {
            default_volume: 80,
            ..Default::default()
        });
        let v1 = music.volume_of(guild_id);
        assert!((v1 - 0.80).abs() < 0.001);

        // Komutla özel ses seviyesi atanırsa (ör. %120 -> 1.20)
        music.set_volume(guild_id, 1.20);
        let v2 = music.volume_of(guild_id);
        assert!((v2 - 1.20).abs() < 0.001);
    }

    #[test]
    fn volume_curve_is_perceptual_and_monotonic() {
        assert!((gain(1.0) - 1.0).abs() < 1e-6);
        assert!(gain(0.0).abs() < 1e-6);
        assert!((gain(0.5) - 0.25).abs() < 1e-6);
        assert!(gain(-1.0).abs() < 1e-6);
        let steps: Vec<f32> = (0..=15).map(|i| gain(i as f32 / 10.0)).collect();
        assert!(steps.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn position_follows_offset_speed_and_length() {
        let s = Duration::from_secs;
        assert_eq!(position_in_song(s(10), Duration::ZERO, 1.0, Some(s(200))), s(10));
        // Sarıldıktan sonra: ofset + çalınan.
        assert_eq!(position_in_song(s(10), s(60), 1.0, Some(s(200))), s(70));
        // Nightcore 1.25x: 40 sn çalınca şarkının 50. saniyesi.
        assert_eq!(position_in_song(s(40), Duration::ZERO, 1.25, Some(s(200))), s(50));
        // Süreyi geçmez; süresiz yayında sınır yok.
        assert_eq!(position_in_song(s(300), Duration::ZERO, 1.0, Some(s(200))), s(200));
        assert_eq!(position_in_song(s(300), Duration::ZERO, 1.0, None), s(300));
    }

    #[test]
    fn blocked_tracks_are_refused_but_speech_is_not() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let guild_id = GuildId::new(5);
        music.settings.insert(guild_id, MusicSettings { blocked_artists: vec!["Tarkan".to_owned()], ..Default::default() });
        let mut info = TrackInfo {
            guild_id,
            title: "TARKAN - Şımarık (Official Video)".to_owned(),
            url: Some("https://youtu.be/cpp69ghR1IM".to_owned()),
            duration: None,
            thumbnail: None,
            requester: UserId::new(1),
            announce: false,
            spotify_url: None,
            artist: None,
            filter: Default::default(),
        };
        let reason = music.blocked(&info).unwrap_or_default();
        assert!(reason.contains("Tarkan") && reason.contains("TARKAN - Şımarık") && !reason.contains("Official"));
        info.title = "🗣️ Ali: Tarkan".to_owned();
        info.url = None;
        assert!(music.blocked(&info).is_none());
        assert!(music.blocked(&TrackInfo { guild_id: GuildId::new(6), ..info }).is_none());
    }

    #[tokio::test]
    async fn lists_follow_the_length_limit() -> anyhow::Result<()> {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let guild_id = GuildId::new(5);
        music.settings.insert(guild_id, MusicSettings { max_length_secs: 300, ..Default::default() });
        let song = |title: &str, secs: Option<u64>| extra::SpotifyTrack {
            title: title.to_owned(),
            artists: "Biri".to_owned(),
            duration: secs.map(Duration::from_secs),
            url: None,
            cover: None,
        };
        let items = music.spotify_inputs(vec![song("tam", Some(300)), song("süresiz", None), song("uzun", Some(301))], UserId::new(1), guild_id);
        let refused: Vec<bool> = items.iter().map(|(_, info)| music.refused(info).is_some()).collect();
        assert_eq!(refused, [false, false, true]);
        // Hepsi uzunsa ses kanalına hiç girilmez.
        let items = music.spotify_inputs(vec![song("a", Some(900)), song("b", Some(901))], UserId::new(1), guild_id);
        let done = music.enqueue_many(Arc::new(Http::new("")), guild_id, ChannelId::new(1), ChannelId::new(2), items).await?;
        assert_eq!((done.added, done.blocked.len()), (0, 2));
        assert!(done.blocked[0].contains("Biri - a") && done.blocked[0].contains("300 saniye"), "{}", done.blocked[0]);
        Ok(())
    }

    #[tokio::test]
    async fn late_known_length_follows_the_limit() -> anyhow::Result<()> {
        let guild_id = GuildId::new(5);
        let music = Music::test_queue(guild_id, &["uzun", "sıradaki"]).await?;
        let call = music.songbird.get(guild_id).ok_or_else(|| anyhow::anyhow!("çağrı yok"))?;
        let ids: Vec<Uuid> = call.lock().await.queue().current_queue().iter().map(|t| t.uuid()).collect();
        for id in &ids {
            music.tracks.alter(id, |_, t| TrackInfo { duration: Some(Duration::from_secs(900)), ..t });
        }
        assert_eq!(Shared::skip_too_long(&music.0, ids[0], guild_id).await, None, "sınır yok");
        music.settings.insert(guild_id, MusicSettings { max_length_secs: 300, ..Default::default() });
        assert_eq!(Shared::skip_too_long(&music.0, ids[1], guild_id).await, None, "çalmayan şarkı");
        music.autoplayed.insert(ids[0]);
        assert_eq!(Shared::skip_too_long(&music.0, ids[0], guild_id).await, None, "otomatik çalma");
        music.autoplayed.remove(&ids[0]);
        let reason = Shared::skip_too_long(&music.0, ids[0], guild_id).await.unwrap_or_default();
        assert!(reason.contains("uzun") && reason.contains("300 saniye"), "{reason}");
        assert!(music.forget_end.contains(&ids[0]));
        Ok(())
    }

    #[tokio::test]
    async fn saved_lists_carry_the_length() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let guild_id = GuildId::new(5);
        music.settings.insert(guild_id, MusicSettings { max_length_secs: 300, ..Default::default() });
        let song = |secs| playlists::SavedTrack { title: "a".to_owned(), url: None, secs };
        let items = music.saved_inputs(vec![song(Some(300)), song(None), song(Some(301))], UserId::new(1), guild_id);
        let refused: Vec<bool> = items.iter().map(|(_, info)| music.refused(info).is_some()).collect();
        assert_eq!(refused, [false, false, true]);
    }

    #[tokio::test]
    async fn stopping_wakes_the_saver() -> anyhow::Result<()> {
        let guild_id = GuildId::new(5);
        let music = Music::test_queue(guild_id, &["a"]).await?;
        music.stop_and_leave(guild_id).await;
        tokio::time::timeout(Duration::from_secs(1), music.stopped.notified()).await?;
        Ok(())
    }

    #[test]
    fn test_filter_toggling_in_music() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let guild_id = GuildId::new(77);

        assert!(music.filters.get(&guild_id).is_none());

        music.set_filter(guild_id, filters::Filter::Nightcore);
        assert_eq!(music.filters.get(&guild_id).map(|f| *f), Some(filters::Filter::Nightcore));

        // Kapalı yapılınca haritadan tamamen silinmeli
        music.set_filter(guild_id, filters::Filter::Off);
        assert!(music.filters.get(&guild_id).is_none());
    }

    #[test]
    fn test_autoplay_task_concurrency_lock() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let guild_id = GuildId::new(99);

        assert!(music.autoplay_tasks.insert(guild_id));
        // İkinci eşzamanlı ekleme başarısız olmalı (tekil çalışma garantisi)
        assert!(!music.autoplay_tasks.insert(guild_id));

        music.autoplay_tasks.remove(&guild_id);
        assert!(music.autoplay_tasks.insert(guild_id));
    }

    #[test]
    fn test_empty_channels_lifecycle() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let guild_id = GuildId::new(101);

        assert!(music.empty_channels.get(&guild_id).is_none());
        music.empty_channels.insert(guild_id, std::time::Instant::now());
        assert!(music.empty_channels.get(&guild_id).is_some());

        music.empty_channels.remove(&guild_id);
        assert!(music.empty_channels.get(&guild_id).is_none());
    }

    #[tokio::test]
    async fn test_resolve_with_cache_empty_query_rejected() {
        let music = Music::new(Songbird::serenity(), reqwest::Client::new());
        let res = music.resolve_with_cache("   ", UserId::new(1), GuildId::new(1)).await;
        assert!(res.is_err());
    }

    #[test]
    fn test_music_with_options_initialization() {
        let songbird = Songbird::serenity();
        let client = reqwest::Client::new();
        let music_none = Music::with_options(Arc::clone(&songbird), client.clone(), None);
        assert!(music_none.redis.is_none());
    }

    #[tokio::test]
    async fn test_memory_input_creation_from_bytes() {
        let bytes = bytes::Bytes::from_static(b"test audio pcm or webm data");
        let input = cache::memory_input(bytes.clone());
        let songbird = Songbird::serenity();
        let client = reqwest::Client::new();
        let music = Music::with_options(Arc::clone(&songbird), client, None);
        let wrapped = filters::wrap(input, GuildId::new(1), &music.filters, &filters::Applied::default(), None);
        match wrapped {
            songbird::input::Input::Lazy(_) => {}
            _ => panic!("Expected Input::Lazy"),
        }
    }
}
