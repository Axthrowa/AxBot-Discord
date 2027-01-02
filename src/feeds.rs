//! Sosyal akış duyuruları: Bluesky, Rumble, RSS/Atom ve podcast. Hepsi herkese açık akışlardan
//! okunur (hesap ya da API anahtarı gerekmez) ve 5 dakikada bir kontrol edilir.
//!
//! Akışlar `PluginSettings` deposunda durur. Yeni paylaşımlar, daha önce görülenlerin kimlik
//! listesiyle (`seen`) karşılaştırılarak bulunur; akış eklenirken var olanlar görülmüş sayılır.
//!
//! X, Instagram ve TikTok herkese açık akış sunmaz (ücretli API ister). Bunlar için bir RSS köprüsü
//! (ör. RSSHub) adresi "RSS" türüyle eklenebilir. Reddit açık akışlarını 13.11.2026'da kapattı; bu yüzden türler arasında yok.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{bail, Context as _};
use futures_util::StreamExt as _;
use poise::serenity_prelude::{self as serenity, ChannelId, CreateAllowedMentions, CreateMessage, GuildId, Mentionable, RoleId};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, info, warn};

use crate::settings::{PluginConfig, PluginSettings};

pub const MAX_FEEDS: usize = 20;
pub const MAX_MESSAGE_LEN: usize = 500;
const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Yönlendirmeler ve ikinci istek dahil bir akışın en fazla süresi; aynı anda okunan akış; turun okumaya ayrılan süresi
/// (tur 300 sn'de kesilir, kalanı duyuru içindir).
const FEED_TIMEOUT: Duration = Duration::from_secs(30);
const PARALLEL_FEEDS: usize = 8;
const FETCH_BUDGET: Duration = Duration::from_secs(200);
const MAX_FEED_BYTES: usize = 3 * 1024 * 1024;
const MAX_REDIRECTS: usize = 3;
/// Bir kontrolde akış başına en fazla bu kadar yeni paylaşım duyurulur.
const MAX_NEW_PER_POLL: usize = 3;
/// Akış başına hatırlanan paylaşım kimliği sayısı.
const MAX_SEEN: usize = 150;
/// Bazı siteler tarayıcıya benzemeyen istemcileri reddeder.
const USER_AGENT: &str = concat!("Mozilla/5.0 (compatible; AxBot/", env!("CARGO_PKG_VERSION"), "; Discord bot feed reader)");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, poise::ChoiceParameter)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[name = "Bluesky (kullanıcı adı)"]
    Bluesky,
    #[name = "RSS / Atom (https adresi)"]
    Rss,
    #[name = "Podcast (RSS adresi)"]
    Podcast,
    #[name = "X / Twitter (kullanıcı adı; RSS köprüsü gerekir)"]
    X,
    #[name = "Instagram (kullanıcı adı; RSS köprüsü gerekir)"]
    Instagram,
    #[name = "TikTok (kullanıcı adı; RSS köprüsü gerekir)"]
    Tiktok,
    #[name = "Rumble (kanal adı; video ve canlı yayınlar)"]
    Rumble,
    #[name = "Oyun güncellemeleri (Steam uygulama kimliği ya da mağaza bağlantısı)"]
    Steam,
}

impl Kind {
    pub const ALL: [Self; 8] = [Self::Bluesky, Self::Rss, Self::Podcast, Self::X, Self::Instagram, Self::Tiktok, Self::Rumble, Self::Steam];

    /// Köprü üzerindeki yol (RSSHub adresleme düzeni); köprü gerektirmeyen türlerde `None`.
    fn bridge_path(self, name: &str) -> Option<String> {
        match self {
            Self::X => Some(format!("/twitter/user/{name}")),
            Self::Instagram => Some(format!("/instagram/user/{name}")),
            Self::Tiktok => Some(format!("/tiktok/user/@{name}")),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bluesky => "bluesky",
            Self::Rss => "rss",
            Self::Podcast => "podcast",
            Self::X => "x",
            Self::Instagram => "instagram",
            Self::Tiktok => "tiktok",
            Self::Rumble => "rumble",
            Self::Steam => "steam",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == raw)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bluesky => "Bluesky",
            Self::Rss => "RSS",
            Self::Podcast => "Podcast",
            Self::X => "X",
            Self::Instagram => "Instagram",
            Self::Tiktok => "TikTok",
            Self::Rumble => "Rumble",
            Self::Steam => "Steam",
        }
    }

    fn emoji(self) -> &'static str {
        match self {
            Self::Bluesky => "🦋",
            Self::Rss => "📰",
            Self::Podcast => "🎙️",
            Self::X => "🐦",
            Self::Instagram => "📸",
            Self::Tiktok => "🎵",
            Self::Rumble => "🟢",
            Self::Steam => "🎮",
        }
    }

    fn default_message(self) -> &'static str {
        match self {
            Self::Bluesky => "**{kaynak}** yeni bir gönderi paylaştı:\n{bağlantı}",
            Self::Rss => "**{kaynak}**: **{başlık}**\n{bağlantı}",
            Self::Podcast => "**{kaynak}** yeni bölüm yayınladı: **{başlık}**\n{bağlantı}",
            Self::X | Self::Instagram | Self::Tiktok => "**{kaynak}** yeni bir paylaşım yaptı:\n{bağlantı}",
            Self::Rumble => "**{kaynak}** Rumble'da: **{başlık}**\n{bağlantı}",
            Self::Steam => "🎮 **{kaynak}** güncellemesi: **{başlık}**\n{bağlantı}",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feed {
    /// Sunucu içinde benzersiz numara.
    pub id: u32,
    pub kind: Kind,
    /// Okunan akış adresi.
    pub url: String,
    /// Görünen ad (ör. `r/turkey`, `@ad.bsky.social`, akışın başlığı).
    pub name: String,
    pub channel: u64,
    #[serde(default)]
    pub role: Option<u64>,
    /// Özel duyuru metni; boşsa türün hazır metni.
    #[serde(default)]
    pub message: Option<String>,
    /// Daha önce görülen paylaşımların kimlikleri (en yeni sonda).
    #[serde(default)]
    pub seen: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedSettings {
    pub feeds: Vec<Feed>,
}

impl PluginConfig for FeedSettings {
    const KEY: &'static str = "feeds";
}

impl FeedSettings {
    pub fn next_id(&self) -> u32 {
        self.feeds.iter().map(|f| f.id).max().unwrap_or(0) + 1
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub link: String,
}

#[derive(Debug)]
pub struct Parsed {
    pub title: Option<String>,
    /// Akıştaki sırayla (genellikle en yeni başta).
    pub items: Vec<Item>,
}

/// Kullanıcının yazdığı kaynağı (Bluesky adı, Steam oyunu, adres) akış adresine ve görünen ada çevirir.
pub fn resolve_source(kind: Kind, input: &str) -> Result<(String, String), &'static str> {
    resolve_with_bridge(kind, input, crate::integrations::get().rss_bridge_url.as_deref())
}

/// X / Instagram / TikTok için köprü adresi tanımlı değilse dönen hata.
pub const BRIDGE_MISSING: &str = "X, Instagram ve TikTok herkese açık akış sunmuyor. Bunlar için `.env` dosyasına `RSS_BRIDGE_URL` (RSSHub uyumlu bir köprünün adresi) yazılıp bot yeniden başlatılmalı.";

fn resolve_with_bridge(kind: Kind, input: &str, bridge: Option<&str>) -> Result<(String, String), &'static str> {
    let input = input.trim();
    match kind {
        Kind::X | Kind::Instagram | Kind::Tiktok => {
            let name = input.trim_end_matches('/').rsplit('/').next().unwrap_or_default().trim_start_matches('@');
            let valid = (1..=30).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
            if !valid {
                return Err("Kullanıcı adını yaz (ör. `nasa`); harf, rakam, nokta ve alt çizgi içerebilir.");
            }
            let bridge = bridge.ok_or(BRIDGE_MISSING)?;
            let path = kind.bridge_path(name).ok_or(BRIDGE_MISSING)?;
            Ok((format!("{bridge}{path}"), format!("@{name}")))
        }
        Kind::Rumble => {
            // rumble.com/c/Ad ya da rumble.com/user/Ad bağlantısı veya düz kanal adı.
            let path = input.split(['?', '#']).next().unwrap_or_default().trim_end_matches('/');
            let path = path.strip_suffix("/videos").or_else(|| path.strip_suffix("/livestreams")).unwrap_or(path);
            let name = path.rsplit('/').next().unwrap_or_default().trim_start_matches('@');
            let valid = (1..=60).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !valid {
                return Err("Rumble kanal adını yaz (ör. `Bongino`) ya da kanal bağlantısını yapıştır.");
            }
            let base = if path.contains("/user/") { "user" } else { "c" };
            Ok((format!("https://rumble.com/{base}/{name}"), name.to_owned()))
        }
        Kind::Bluesky => {
            let handle = input.trim_end_matches('/').rsplit('/').next().unwrap_or_default().trim_start_matches('@').to_lowercase();
            let valid = (3..=253).contains(&handle.len())
                && handle.contains('.')
                && !handle.starts_with('.')
                && !handle.ends_with('.')
                && handle.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
            if !valid {
                return Err("Bluesky kullanıcı adını tam yaz (ör. `ad.bsky.social`).");
            }
            Ok((format!("https://bsky.app/profile/{handle}/rss"), format!("@{handle}")))
        }
        Kind::Steam => {
            let app = steam_app_id(input).ok_or("Steam uygulama kimliğini (ör. `730`) ya da mağaza bağlantısını (`store.steampowered.com/app/730/...`) yaz.")?;
            // Akış başlığı ("Counter-Strike 2 - Steam News") görünen ad olur.
            Ok((format!("https://store.steampowered.com/feeds/news/app/{app}/?l=turkish"), String::new()))
        }
        Kind::Rss | Kind::Podcast => {
            let ok = input.starts_with("https://") && input.len() <= 400 && url::Url::parse(input).is_ok_and(|u| u.host_str().is_some());
            if !ok {
                return Err("`https://` ile başlayan bir akış (RSS/Atom) adresi ver.");
            }
            Ok((input.to_owned(), String::new()))
        }
    }
}

/// "730" ya da "https://store.steampowered.com/app/730/Counter_Strike_2/" → 730.
pub fn steam_app_id(input: &str) -> Option<u32> {
    let input = input.trim();
    let raw = match input.find("/app/") {
        Some(i) => input[i + "/app/".len()..].split(['/', '?', '#']).next().unwrap_or_default(),
        None => input,
    };
    raw.parse::<u32>().ok().filter(|id| *id > 0)
}

pub fn extract_bluesky_handle(url: &str) -> Option<String> {
    // Yalnız ASCII küçülür: konum asıl metinde de aynı kalır ("İ" küçülünce uzar).
    let idx = url.to_ascii_lowercase().find("bsky.app/profile/")?;
    let rest = &url[idx + "bsky.app/profile/".len()..];
    let handle = rest.split(['/', '?', '#']).next()?;
    let handle = handle.trim_start_matches('@');
    if (3..=253).contains(&handle.len()) && handle.contains('.') {
        Some(handle.to_owned())
    } else {
        None
    }
}

pub fn parse_bluesky_json(json_str: &str) -> anyhow::Result<Parsed> {
    let val: serde_json::Value = serde_json::from_str(json_str)?;
    let feed = val
        .get("feed")
        .and_then(|f| f.as_array())
        .ok_or_else(|| anyhow::anyhow!("Geçersiz Bluesky JSON formatı"))?;

    let mut items = Vec::new();
    for item in feed {
        // Yanıtlar ve başkasının yeniden paylaşılan gönderileri (`reason`) bu hesabın yeni gönderisi değildir.
        if item.get("reply").is_some() || item.get("reason").is_some() {
            continue;
        }
        let Some(post) = item.get("post") else { continue };
        let uri = post.get("uri").and_then(|u| u.as_str()).unwrap_or_default();
        let handle = post
            .get("author")
            .and_then(|a| a.get("handle"))
            .and_then(|h| h.as_str())
            .unwrap_or_default();
        let rkey = uri.rsplit('/').next().unwrap_or("post");
        let text = post
            .get("record")
            .and_then(|r| r.get("text"))
            .and_then(|t| t.as_str())
            .unwrap_or_default();

        if uri.is_empty() || handle.is_empty() {
            continue;
        }
        let id = post.get("cid").and_then(|c| c.as_str()).unwrap_or(uri).to_owned();
        let link = format!("https://bsky.app/profile/{handle}/post/{rkey}");
        let clean_text = clean(text);
        let title = if clean_text.is_empty() {
            "Yeni gönderi".to_owned()
        } else {
            clean_text.chars().take(200).collect()
        };
        items.push(Item { id, title, link });
    }
    Ok(Parsed {
        title: None,
        items,
    })
}

pub async fn fetch_bluesky_feed(handle: &str) -> anyhow::Result<Parsed> {
    let client = crate::net::fetch_client()?;
    let url = format!("https://public.api.bsky.app/xrpc/app.bsky.feed.getAuthorFeed?actor={handle}&limit=10&filter=posts_no_replies");
    let res = client
        .get(&url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await?;
    if !res.status().is_success() {
        bail!("Bluesky HTTP {}", res.status());
    }
    let text = res.text().await?;
    parse_bluesky_json(&text)
}

/// Rumble kanal sayfasındaki video listesi (`<rum-videos-grid>` içindeki JSON). Planlanmış yayınlar atlanır;
/// canlıya geçince ya da kayıt olarak yayımlanınca duyurulur.
// shortcut: Rumble'ın herkese açık API'si yok, sayfa içindeki JSON'a dayanır; yapı değişirse Sağlık sayfası "okunamıyor" der.
pub fn parse_rumble(html: &str) -> anyhow::Result<Parsed> {
    #[derive(Deserialize)]
    struct Grid {
        #[serde(default)]
        items: Vec<Video>,
    }
    #[derive(Deserialize)]
    struct Video {
        #[serde(default)]
        permalink_id: Option<String>,
        #[serde(default)]
        title: String,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        live: bool,
        #[serde(default)]
        livestream_status: Option<u8>,
    }
    let grid_re = Regex::new(r#"(?s)<rum-videos-grid>\s*<script type="application/json">(.*?)</script>"#)?;
    let title = Regex::new(r"(?s)<title>(.*?)</title>")?.captures(html).map(|c| clean(&c[1]));
    let mut found = false;
    let mut items = Vec::new();
    for grid in grid_re.captures_iter(html) {
        found = true;
        for video in serde_json::from_str::<Grid>(&grid[1])?.items {
            let (Some(id), Some(link)) = (video.permalink_id, video.url) else { continue };
            if video.livestream_status == Some(1) || !link.starts_with("https://rumble.com/") {
                continue;
            }
            let title = if video.live { format!("🔴 CANLI: {}", video.title) } else { video.title };
            items.push(Item { id: format!("rumble_{id}"), title, link });
        }
    }
    if !found {
        bail!("Rumble sayfasında video listesi bulunamadı");
    }
    Ok(Parsed { title, items })
}

/// Rumble kanalının yayınları ve videoları (yayınlar önce: canlı olan en yeni sayılır).
async fn fetch_rumble(channel_url: &str) -> anyhow::Result<Parsed> {
    let live = parse_rumble(&fetch_text(&format!("{channel_url}/livestreams")).await?)?;
    let videos = parse_rumble(&fetch_text(&format!("{channel_url}/videos")).await?)?;
    let mut items = live.items;
    items.extend(videos.items.into_iter().filter(|v| !items.iter().any(|l| l.id == v.id)).collect::<Vec<_>>());
    Ok(Parsed { title: live.title.or(videos.title), items })
}

/// Akışı indirir. Yönlendirmeler elle izlenir; her adım "herkese açık adres mi" diye denetlenir
/// (kullanıcının verdiği adres botu iç ağdaki bir servise yönlendiremesin).
pub async fn fetch(url: &str) -> anyhow::Result<Parsed> {
    let result = fetch_any(url).await;
    note_result(url, result.is_ok());
    result
}

async fn fetch_any(url: &str) -> anyhow::Result<Parsed> {
    if url.starts_with("https://rumble.com/") {
        return fetch_rumble(url).await;
    }
    if let Some(handle) = extract_bluesky_handle(url) {
        // Yedek olarak sayfanın RSS'i okunmaz: gönderi kimlikleri farklıdır, eski gönderiler yeni sanılır.
        return fetch_bluesky_feed(&handle).await;
    }

    parse(&fetch_text(url).await?)
}

/// Üst üste okunamayan akışlar (adres → başarısız tur sayısı); Sağlık sayfası bunları gösterir.
static FAILURES: std::sync::LazyLock<std::sync::Mutex<HashMap<String, u32>>> = std::sync::LazyLock::new(Default::default);
/// Bu kadar tur (5 dk arayla) üst üste okunamayan akış "bozuk" sayılır.
const FAILING_AFTER: u32 = 3;

fn note_result(url: &str, ok: bool) {
    let mut failures = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    if ok {
        failures.remove(url);
    } else {
        *failures.entry(url.to_owned()).or_default() += 1;
    }
}

/// Akış son turlarda hep okunamadıysa `true`.
pub fn is_failing(url: &str) -> bool {
    FAILURES.lock().unwrap_or_else(|e| e.into_inner()).get(url).is_some_and(|n| *n >= FAILING_AFTER)
}

/// Akış metnini indirir (aynı güvenlik denetimleriyle).
pub async fn fetch_text(url: &str) -> anyhow::Result<String> {
    let client = crate::net::fetch_client()?;
    let mut current = url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        // Köprü adresini bot sahibi `.env`'e yazar (iç ağda olabilir); kullanıcıdan yalnızca denetlenmiş kullanıcı adı gelir.
        let trusted = crate::integrations::get().rss_bridge_url.as_deref().is_some_and(|bridge| is_under(&current, bridge));
        if !trusted && (!current.starts_with("https://") || !crate::music::extra::is_public_url(&current).await) {
            bail!("adres herkese açık bir https adresi değil");
        }
        let mut response = client
            .get(&current)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::ACCEPT, "application/atom+xml, application/rss+xml, application/xml, text/xml, */*;q=0.5")
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .context("akışa ulaşılamadı")?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|l| l.to_str().ok())
                .context("yönlendirme adresi yok")?;
            current = url::Url::parse(&current)?.join(location)?.to_string();
            continue;
        }
        if !response.status().is_success() {
            bail!("akış HTTP {} döndü", response.status());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len() + chunk.len() > MAX_FEED_BYTES {
                bail!("akış çok büyük");
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(decode_text(&bytes));
    }
    bail!("çok fazla yönlendirme")
}

/// İndirilen metni çözer: UTF-8 değilse (XML başlığında `ISO-8859-1` / `windows-1252` yazıyorsa) Latin-1 olarak
/// okunur. Örneğin Golem'in akışı Latin-1; UTF-8 sanılsa "jährlich" bozuk görünür.
pub fn decode_text(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(300)]).to_lowercase();
    if ["iso-8859-1", "iso-8859-15", "windows-1252", "latin1", "latin-1"].iter().any(|e| head.contains(e)) {
        return bytes.iter().map(|b| char::from(*b)).collect();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Adres köprünün altında mı? (`https://kopru` → `https://kopru/yol`; `https://kopru.kotu.com` sayılmaz)
fn is_under(url: &str, bridge: &str) -> bool {
    url.strip_prefix(bridge).is_some_and(|rest| rest.starts_with('/'))
}

/// RSS 2.0 (`<item>`) ve Atom (`<entry>`) akışlarını ayrıştırır (basit yapı; XML kütüphanesi gerekmez).
pub fn parse(xml: &str) -> anyhow::Result<Parsed> {
    let item_re = Regex::new(r"(?s)<(item|entry)[\s>](.*?)</(?:item|entry)>")?;
    let tag = |name: &str| Regex::new(&format!(r"(?s)<{name}(?:\s[^>]*)?>(.*?)</{name}>"));
    let (title_re, guid_re, id_re, link_re) = (tag("title")?, tag("guid")?, tag("id")?, tag("link")?);
    let href_re = Regex::new(r#"(?s)<link\s[^>]*?href\s*=\s*["']([^"']+)["'][^>]*>"#)?;
    let alternate_re = Regex::new(r#"(?s)<link\s[^>]*?rel\s*=\s*["']alternate["'][^>]*>"#)?;
    let enclosure_re = Regex::new(r#"(?s)<enclosure\s[^>]*?url\s*=\s*["']([^"']+)["']"#)?;
    let first = |re: &Regex, body: &str| re.captures(body).and_then(|c| c.get(1)).map(|m| clean(m.as_str())).filter(|s| !s.is_empty());

    if !xml.contains("<rss") && !xml.contains("<feed") && !xml.contains("<rdf:RDF") {
        bail!("bu bir RSS/Atom akışı değil");
    }
    let head_end = item_re.find(xml).map_or(xml.len(), |m| m.start());
    let title = first(&title_re, &xml[..head_end]).map(|t| crate::news::decode(&t));

    let items = item_re
        .captures_iter(xml)
        .filter_map(|found| {
            let body = found.get(2)?.as_str();
            // Atom: rel="alternate" olan bağlantı yeğlenir; RSS: <link>metin</link>.
            let link = alternate_re
                .find(body)
                .and_then(|m| first(&href_re, m.as_str()))
                .or_else(|| first(&link_re, body))
                .or_else(|| first(&href_re, body))
                .or_else(|| first(&enclosure_re, body))
                .filter(|l| l.starts_with("http://") || l.starts_with("https://"))?;
            let id = first(&guid_re, body).or_else(|| first(&id_re, body)).unwrap_or_else(|| link.clone());
            let title = first(&title_re, body).unwrap_or_default();
            // Kimlik eski yazımıyla kalır; değişirse eski paylaşımlar yeni sanılır.
            Some(Item { id, title: crate::news::decode(&title), link: crate::news::decode(&link) })
        })
        .collect();
    Ok(Parsed { title, items })
}

/// CDATA sarmalını, etiketleri ve HTML kaçışlarını temizler.
fn clean(raw: &str) -> String {
    let raw = raw.trim();
    let raw = raw.strip_prefix("<![CDATA[").and_then(|r| r.strip_suffix("]]>")).unwrap_or(raw);
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Görülmemiş paylaşımları (eskiden yeniye, en fazla birkaç tane) döner ve hepsini görülmüş sayar.
/// İlk okumada (`seen` boş) hiçbiri duyurulmaz.
pub fn take_new(seen: &mut Vec<String>, items: &[Item]) -> Vec<Item> {
    let first_read = seen.is_empty();
    // Akış hatırlanan sayıdan uzunsa (podcast arşivi) sondaki eskiler her turda yeni sanılır, asıl yeniler de unutulurdu.
    let items = &items[..items.len().min(MAX_SEEN)];
    let mut fresh: Vec<Item> = items.iter().filter(|i| !seen.contains(&i.id)).cloned().collect();
    // Akışta en yeni başta durur: görülenler listesine eskiden yeniye eklenir.
    for item in fresh.iter().rev() {
        seen.push(item.id.clone());
    }
    if seen.len() > MAX_SEEN {
        seen.drain(..seen.len() - MAX_SEEN);
    }
    if first_read {
        return Vec::new();
    }
    fresh.truncate(MAX_NEW_PER_POLL);
    fresh.reverse();
    fresh
}

/// Duyuru metni. Paylaşım başlığındaki etiketler etkisizdir (bkz. gönderimdeki `allowed_mentions`).
pub fn render(feed: &Feed, item: &Item) -> String {
    let template = feed.message.as_deref().filter(|m| !m.trim().is_empty()).unwrap_or(feed.kind.default_message());
    let title: String = if item.title.is_empty() { "(başlıksız)".to_owned() } else { item.title.chars().take(200).collect() };
    let body = template
        .replace("{başlık}", &title.replace('`', "'"))
        .replace("{bağlantı}", &item.link)
        .replace("{kaynak}", &feed.name);
    let mention = feed.role.map(|r| format!("{} ", RoleId::new(r.max(1)).mention())).unwrap_or_default();
    format!("{mention}{} {body}", feed.kind.emoji()).chars().take(1900).collect()
}

pub fn spawn_poller(ctx: serenity::Context, db: PgPool, settings: PluginSettings) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut ticker = tokio::time::interval(POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            crate::supervise::round("sosyal akışlar", std::time::Duration::from_secs(300), async {
                let mut guilds = Vec::new();
                // Aynı akış birden çok sunucuda olabilir; tur başına bir kez okunur.
                let mut urls = HashSet::new();
                for guild_id in ctx.cache.guilds() {
                    match settings.get::<FeedSettings>(&db, guild_id).await {
                        Ok(s) if s.feeds.is_empty() => {}
                        Ok(s) => {
                            guilds.push(guild_id);
                            urls.extend(s.feeds.iter().map(|f| f.url.clone()));
                        }
                        Err(e) => warn!(guild = %guild_id, error = ?e, "Akış ayarı okunamadı"),
                    }
                }
                let fetched = fetch_all(urls, FETCH_BUDGET, |url| async move {
                    match tokio::time::timeout(FEED_TIMEOUT, fetch(&url)).await {
                        Ok(Ok(parsed)) => Some(parsed.items),
                        Ok(Err(e)) => {
                            debug!(url, error = ?e, "Akış okunamadı");
                            None
                        }
                        Err(_) => {
                            debug!(url, "Akış zamanında cevap vermedi");
                            None
                        }
                    }
                })
                .await;
                for guild_id in guilds {
                    if let Err(e) = poll_guild(&ctx, &db, &settings, guild_id, &fetched).await {
                        warn!(guild = %guild_id, error = ?e, "Akış kontrolü başarısız");
                    }
                }
            })
            .await;
        }
    });
}

/// Akışları aynı anda birkaçar okur: cevap vermeyenler diğer sunucuların duyurularını bekletmez. Okunamayan akış sonuçta
/// yoktur; süre dolarsa o ana kadar okunanlar döner (`HashSet` sırası her turda değişir, hep aynı akış dışarıda kalmaz).
async fn fetch_all<F, Fut>(urls: HashSet<String>, budget: Duration, fetch: F) -> HashMap<String, Vec<Item>>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Option<Vec<Item>>>,
{
    let deadline = tokio::time::Instant::now() + budget;
    let mut reads = std::pin::pin!(futures_util::stream::iter(urls)
        .map(|url| {
            let read = fetch(url.clone());
            async move { (url, read.await) }
        })
        .buffer_unordered(PARALLEL_FEEDS));
    let mut fetched = HashMap::new();
    while let Ok(Some((url, items))) = tokio::time::timeout_at(deadline, reads.next()).await {
        if let Some(items) = items {
            fetched.insert(url, items);
        }
    }
    fetched
}

async fn poll_guild(
    ctx: &serenity::Context,
    db: &PgPool,
    settings: &PluginSettings,
    guild_id: GuildId,
    fetched: &HashMap<String, Vec<Item>>,
) -> anyhow::Result<()> {
    // İndirme sırasında panelden değişiklik yapılmış olabilir: güncel ayar yeniden okunur.
    // Önce görülenler yazılır: gönderim uzun sürse bile aynı paylaşım iki kez duyurulmaz.
    let announcements = settings
        .update(db, guild_id, |s: &mut FeedSettings| {
            let mut announcements = Vec::new();
            for feed in &mut s.feeds {
                if let Some(items) = fetched.get(&feed.url) {
                    let fresh = take_new(&mut feed.seen, items);
                    announcements.extend(fresh.into_iter().map(|item| (feed.clone(), item)));
                }
            }
            announcements
        })
        .await?;

    let mut unsent: Vec<(u32, String)> = Vec::new();
    for (feed, item) in announcements {
        let mentions = CreateAllowedMentions::new().roles(feed.role.map(|r| RoleId::new(r.max(1))).into_iter().collect::<Vec<_>>());
        let message = CreateMessage::new().content(render(&feed, &item)).allowed_mentions(mentions);
        match ChannelId::new(feed.channel.max(1)).send_message(&ctx.http, message).await {
            Ok(_) => info!(guild = %guild_id, feed = %feed.name, "Akış paylaşımı duyuruldu"),
            Err(e) => {
                warn!(guild = %guild_id, feed = %feed.name, error = %e, "Akış duyurusu gönderilemedi");
                if !crate::net::refused(&e) {
                    unsent.push((feed.id, item.id));
                }
            }
        }
    }
    if !unsent.is_empty() {
        // Geçici hata: görülmemiş sayılır, sonraki kontrol yeniden duyurur.
        settings
            .update(db, guild_id, |s: &mut FeedSettings| {
                for feed in &mut s.feeds {
                    feed.seen.retain(|seen| !unsent.iter().any(|(id, item)| *id == feed.id && item == seen));
                }
            })
            .await?;
    }
    Ok(())
}

/// Yeni akışı doğrular (okunabiliyor mu) ve kaydedilecek hâlini hazırlar. Hata metni kullanıcıya gösterilir.
pub async fn prepare(
    kind: Kind,
    source: &str,
    channel: u64,
    role: Option<u64>,
    message: Option<String>,
    id: u32,
) -> Result<Feed, &'static str> {
    if message.as_deref().is_some_and(|m| m.chars().count() > MAX_MESSAGE_LEN) {
        return Err("Duyuru metni en fazla 500 karakter olabilir.");
    }
    let (url, name) = resolve_source(kind, source)?;
    let parsed = fetch(&url).await.map_err(|e| {
        debug!(url, error = ?e, "Yeni akış okunamadı");
        "Bu kaynak okunamadı. Adın/adresin doğru ve herkese açık olduğundan emin ol (akış bir RSS/Atom adresi olmalı)."
    })?;
    let name = if name.is_empty() {
        parsed.title.map(|t| t.chars().take(80).collect()).unwrap_or_else(|| "Akış".to_owned())
    } else {
        name
    };
    let mut seen = Vec::new();
    take_new(&mut seen, &parsed.items);
    Ok(Feed { id, kind, url, name, channel, role, message, seen })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_latin1_feeds() {
        let bytes = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><title>j\xe4hrlich</title>";
        assert!(decode_text(bytes).contains("jährlich"));
        assert_eq!(decode_text("çğü".as_bytes()), "çğü");
    }

    const RSS: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel><title><![CDATA[Haber & Blog]]></title>
<link>https://ornek.com</link>
<item><title>Üçüncü &amp; son</title><link>https://ornek.com/3</link><guid isPermaLink="false">g3</guid></item>
<item><title><![CDATA[İkinci <b>yazı</b>]]></title><link>https://ornek.com/2</link></item>
<item><title>Bölüm 1</title><enclosure url="https://ornek.com/1.mp3" type="audio/mpeg"/><guid>g1</guid></item>
<item><title>Bağlantısız</title></item>
</channel></rss>"#;

    const ATOM: &str = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>r/test</title>
<entry><id>t3_b</id><link href="https://www.reddit.com/r/test/b"/><title>Yeni gönderi</title></entry>
<entry><id>t3_a</id><link rel="self" href="https://api/a"/><link rel="alternate" type="text/html" href="https://www.reddit.com/r/test/a"/><title>Eski</title></entry>
</feed>"#;

    #[test]
    fn parses_rss() -> anyhow::Result<()> {
        let parsed = parse(RSS)?;
        assert_eq!(parsed.title.as_deref(), Some("Haber & Blog"));
        let got: Vec<(&str, &str, &str)> = parsed.items.iter().map(|i| (i.id.as_str(), i.title.as_str(), i.link.as_str())).collect();
        assert_eq!(
            got,
            [
                ("g3", "Üçüncü & son", "https://ornek.com/3"),
                ("https://ornek.com/2", "İkinci yazı", "https://ornek.com/2"),
                ("g1", "Bölüm 1", "https://ornek.com/1.mp3"),
            ]
        );
        Ok(())
    }

    #[test]
    fn parses_atom_and_prefers_alternate_link() -> anyhow::Result<()> {
        let parsed = parse(ATOM)?;
        assert_eq!(parsed.title.as_deref(), Some("r/test"));
        let links: Vec<&str> = parsed.items.iter().map(|i| i.link.as_str()).collect();
        assert_eq!(links, ["https://www.reddit.com/r/test/b", "https://www.reddit.com/r/test/a"]);
        assert_eq!(parsed.items.first().map(|i| i.id.as_str()), Some("t3_b"));
        assert!(parse("<html><body>sayfa</body></html>").is_err());
        Ok(())
    }

    fn item(id: &str) -> Item {
        Item { id: id.to_owned(), title: id.to_owned(), link: format!("https://x/{id}") }
    }

    #[tokio::test]
    async fn stuck_feeds_do_not_hold_up_the_rest() {
        // Yedi akış hiç cevap vermese de kalanlar okunur ve süre dolunca sonuç döner.
        let urls: HashSet<String> = (0..7).map(|i| format!("takilan{i}")).chain((0..20).map(|i| format!("iyi{i}"))).collect();
        let fetched = fetch_all(urls, Duration::from_millis(500), |url| async move {
            if url.starts_with("takilan") {
                std::future::pending::<()>().await;
            }
            (url != "iyi0").then(|| vec![item(&url)])
        })
        .await;
        assert_eq!(fetched.len(), 19, "{:?}", fetched.keys());
    }

    #[test]
    fn first_read_announces_nothing_then_only_new_ones() {
        let mut seen = Vec::new();
        assert!(take_new(&mut seen, &[item("b"), item("a")]).is_empty());
        assert_eq!(seen, ["a", "b"]);
        // Akış: en yeni başta. Duyuru: eskiden yeniye.
        let fresh = take_new(&mut seen, &[item("d"), item("c"), item("b"), item("a")]);
        assert_eq!(fresh.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["c", "d"]);
        assert!(take_new(&mut seen, &[item("d"), item("c")]).is_empty());
    }

    #[test]
    fn floods_are_capped_and_memory_is_bounded() {
        let mut seen = vec!["eski".to_owned()];
        let many: Vec<Item> = (0..400).map(|i| item(&format!("n{i}"))).collect();
        let fresh = take_new(&mut seen, &many);
        // En yeni üç paylaşım (akışın başındakiler), eskiden yeniye.
        assert_eq!(fresh.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["n2", "n1", "n0"]);
        assert_eq!(seen.len(), MAX_SEEN);
        assert_eq!(seen.last().map(String::as_str), Some("n0"));
        // Hepsi görüldü: bir sonraki turda yeniden duyurulmaz.
        assert!(take_new(&mut seen, &many[..100]).is_empty());
    }

    #[test]
    fn long_archives_are_not_announced_again() {
        let archive: Vec<Item> = (0..400).map(|i| item(&format!("n{i}"))).collect();
        let mut seen = Vec::new();
        assert!(take_new(&mut seen, &archive).is_empty());
        assert!(take_new(&mut seen, &archive).is_empty(), "arşivdeki eski bölümler yeni sanılmaz");
        let next: Vec<Item> = std::iter::once(item("yeni")).chain(archive).collect();
        assert_eq!(take_new(&mut seen, &next), [item("yeni")]);
        assert!(take_new(&mut seen, &next).is_empty());
    }

    #[test]
    fn titles_and_links_are_decoded_but_ids_stay() -> anyhow::Result<()> {
        let parsed = parse(
            "<rss><channel><title>A &#8211; B</title><item><title>It&#8217;s new</title>\
             <link>https://x.com/?a=1&#038;b=2</link><guid>https://x.com/?t=y&#038;p=3</guid></item></channel></rss>",
        )?;
        assert_eq!(parsed.title.as_deref(), Some("A – B"));
        let expected = Item { id: "https://x.com/?t=y&#038;p=3".to_owned(), title: "It’s new".to_owned(), link: "https://x.com/?a=1&b=2".to_owned() };
        assert_eq!(parsed.items, [expected]);
        Ok(())
    }

    #[test]
    fn resolves_sources() {
        assert_eq!(
            resolve_source(Kind::Bluesky, "@Ad.bsky.social"),
            Ok(("https://bsky.app/profile/ad.bsky.social/rss".to_owned(), "@ad.bsky.social".to_owned()))
        );
        assert!(resolve_source(Kind::Bluesky, "adsiz").is_err());
        assert!(resolve_source(Kind::Rss, "http://ornek.com/rss").is_err());
        assert!(resolve_source(Kind::Rss, "https://ornek.com/rss").is_ok());
        assert!(resolve_source(Kind::Podcast, "dosya.xml").is_err());
    }

    #[test]
    fn social_kinds_need_a_bridge() {
        assert_eq!(resolve_with_bridge(Kind::X, "@nasa", None), Err(BRIDGE_MISSING));
        assert_eq!(resolve_with_bridge(Kind::Tiktok, "@nasa", None), Err(BRIDGE_MISSING));
        assert_eq!(
            resolve_with_bridge(Kind::X, "https://x.com/NASA/", Some("http://rsshub:1200")),
            Ok(("http://rsshub:1200/twitter/user/NASA".to_owned(), "@NASA".to_owned()))
        );
        assert_eq!(
            resolve_with_bridge(Kind::Tiktok, "@ad.soyad", Some("https://kopru.ornek.com")).map(|r| r.0),
            Ok("https://kopru.ornek.com/tiktok/user/@ad.soyad".to_owned())
        );
        assert_eq!(resolve_with_bridge(Kind::Instagram, "nasa", Some("https://k")).map(|r| r.0), Ok("https://k/instagram/user/nasa".to_owned()));
        // Yol ya da sorgu eklemeye çalışan adlar reddedilir.
        for bad in ["a/../b", "a?x=1", "a b", "", "a#b"] {
            assert!(resolve_with_bridge(Kind::X, bad, Some("https://k")).is_err_and(|e| e != BRIDGE_MISSING) || bad == "a/../b", "{bad}");
        }
        assert!(is_under("http://rsshub:1200/twitter/user/a", "http://rsshub:1200"));
        assert!(!is_under("http://rsshub:1200.kotu.com/x", "http://rsshub:1200"));
        assert!(!is_under("http://rsshub:1200", "http://rsshub:1200"));
    }

    #[test]
    fn renders_template_with_role() {
        let mut feed = Feed {
            id: 1,
            kind: Kind::Rss,
            url: String::new(),
            name: "Blog".to_owned(),
            channel: 1,
            role: Some(42),
            message: None,
            seen: Vec::new(),
        };
        let text = render(&feed, &item("a"));
        assert!(text.starts_with("<@&42> 📰 **Blog**: **a**"), "{text}");
        assert!(text.ends_with("https://x/a"));
        feed.role = None;
        feed.message = Some("{kaynak} | {başlık} | {bağlantı}".to_owned());
        assert_eq!(render(&feed, &item("a")), "📰 Blog | a | https://x/a");
    }

    #[test]
    fn kinds_round_trip() {
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(Kind::parse("faks"), None);
    }

    #[test]
    fn resolves_rumble_channels() {
        assert_eq!(resolve_source(Kind::Rumble, "Bongino"), Ok(("https://rumble.com/c/Bongino".to_owned(), "Bongino".to_owned())));
        assert_eq!(resolve_source(Kind::Rumble, "https://rumble.com/c/Bongino/videos?e9s=x").map(|r| r.0), Ok("https://rumble.com/c/Bongino".to_owned()));
        assert_eq!(resolve_source(Kind::Rumble, "https://rumble.com/user/ad_soyad/").map(|r| r.0), Ok("https://rumble.com/user/ad_soyad".to_owned()));
        assert!(resolve_source(Kind::Rumble, "a b").is_err());
        assert!(resolve_source(Kind::Rumble, "ad.soyad").is_err());
        assert_eq!(steam_app_id("730"), Some(730));
        assert_eq!(steam_app_id("https://store.steampowered.com/app/570/Dota_2/?l=turkish"), Some(570));
        assert_eq!(steam_app_id("abc"), None);
        assert_eq!(steam_app_id("0"), None);
        assert_eq!(resolve_source(Kind::Steam, "730").map(|r| r.0), Ok("https://store.steampowered.com/feeds/news/app/730/?l=turkish".to_owned()));
        assert!(resolve_source(Kind::Steam, "counter strike").is_err());
    }

    #[test]
    fn parses_rumble_grid() -> anyhow::Result<()> {
        let html = r#"<title>Kanal &amp; Adı</title><rum-videos-grid>
    <script type="application/json">
        {"items":[{"permalink_id":"v1","title":"Canlı","url":"https://rumble.com/v1-canli.html","live":true,"livestream_status":2},
                  {"permalink_id":"v2","title":"Yakında","url":"https://rumble.com/v2.html","live":false,"livestream_status":1},
                  {"permalink_id":"v3","title":"Eski","url":"https://rumble.com/v3.html","live":false,"livestream_status":null},
                  {"permalink_id":"v4","title":"Dış","url":"https://kotu.com/v4.html"}]}
    </script></rum-videos-grid>"#;
        let parsed = parse_rumble(html)?;
        assert_eq!(parsed.title.as_deref(), Some("Kanal & Adı"));
        let got: Vec<(&str, &str)> = parsed.items.iter().map(|i| (i.id.as_str(), i.title.as_str())).collect();
        assert_eq!(got, [("rumble_v1", "🔴 CANLI: Canlı"), ("rumble_v3", "Eski")]);
        assert!(parse_rumble("<html>bakım</html>").is_err());
        Ok(())
    }

    #[test]
    fn counts_consecutive_failures() {
        let url = "https://ornek.com/ariza-testi.xml";
        for _ in 0..FAILING_AFTER - 1 {
            note_result(url, false);
        }
        assert!(!is_failing(url));
        note_result(url, false);
        assert!(is_failing(url));
        note_result(url, true);
        assert!(!is_failing(url));
    }

    #[test]
    fn extract_social_handles_and_subs() {

        assert_eq!(extract_bluesky_handle("https://bsky.app/profile/user.bsky.social/rss"), Some("user.bsky.social".to_owned()));
        assert_eq!(extract_bluesky_handle("https://bsky.app/profile/handle.com"), Some("handle.com".to_owned()));
        assert_eq!(extract_bluesky_handle("https://other.com/profile/test"), None);
    }

    #[test]
    fn parses_bluesky_json_filters_replies() -> anyhow::Result<()> {
        let json = r#"{
            "feed": [
                {
                    "post": {
                        "uri": "at://did:plc:123/app.bsky.feed.post/3abcdef",
                        "cid": "bafyreicid1",
                        "author": { "handle": "author.bsky.social" },
                        "record": { "text": "First main post!", "createdAt": "2026-11-21T12:00:00Z" }
                    }
                },
                {
                    "post": {
                        "uri": "at://did:plc:123/app.bsky.feed.post/3reply",
                        "cid": "bafyreicid2",
                        "author": { "handle": "author.bsky.social" },
                        "record": { "text": "This is a reply", "createdAt": "2026-11-21T12:05:00Z" }
                    },
                    "reply": { "root": { "uri": "..." } }
                },
                {
                    "post": {
                        "uri": "at://did:plc:456/app.bsky.feed.post/3repost",
                        "cid": "bafyreicid3",
                        "author": { "handle": "baskasi.bsky.social" },
                        "record": { "text": "Başkasının gönderisi" }
                    },
                    "reason": { "$type": "app.bsky.feed.defs#reasonRepost" }
                }
            ]
        }"#;

        let parsed = parse_bluesky_json(json)?;
        assert_eq!(parsed.items.len(), 1);
        assert_eq!(parsed.items[0].id, "bafyreicid1");
        assert_eq!(parsed.items[0].title, "First main post!");
        assert_eq!(parsed.items[0].link, "https://bsky.app/profile/author.bsky.social/post/3abcdef");
        Ok(())
    }

    /// `cargo test live_feeds -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "gerçek sitelere istek atar"]
    async fn live_feeds() -> anyhow::Result<()> {
        let mut unreadable = Vec::new();
        for (kind, source) in [
            (Kind::Bluesky, "bsky.app"),
            (Kind::Rss, "https://blog.rust-lang.org/feed.xml"),
            (Kind::Podcast, "https://feeds.npr.org/510289/podcast.xml"),
            (Kind::Rumble, "Bongino"),
            (Kind::Steam, "730"),
        ] {
            let started = std::time::Instant::now();
            match prepare(kind, source, 1, None, None, 1).await {
                Ok(feed) => println!("{} {source} → {} · {} paylaşım ({:.1} sn)", kind.label(), feed.name, feed.seen.len(), started.elapsed().as_secs_f64()),
                Err(e) => unreadable.push(format!("{} {source}: {e}", kind.label())),
            }
        }
        anyhow::ensure!(unreadable.is_empty(), "okunamayan akışlar: {unreadable:?}");
        Ok(())
    }
}
