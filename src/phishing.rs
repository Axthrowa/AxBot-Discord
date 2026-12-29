//! Bilinen oltalama (phishing) alan adları: sahte Nitro, Steam hediyesi, "hesabın kapanacak" siteleri.
//!
//! Liste topluluk tarafından tutulan `discord-phishing-links` deposundan 6 saatte bir indirilir ve
//! bütün sunucular için tek kopya olarak bellekte tutulur. Hiçbir sunucuda "Dolandırıcı bağlantılar"
//! kuralı açık değilse liste indirilmez ve bellek boşaltılır (kapalı modül kaynak harcamaz).
//! İndirme başarısız olursa eski liste kullanılmaya devam eder.
//!
//! Mesaj başına denetim tamamen bellekte: `a.b.scam.com` için sırayla `a.b.scam.com`, `b.scam.com`,
//! `scam.com` aranır. Kısaltılmış bağlantılar (bit.ly vb.) asla açılmaz; yalnızca kanalda dikkat notu çıkar.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _};
use serde::Deserialize;
use sqlx::PgPool;
use tracing::{info, warn};

const LIST_URL: &str = "https://raw.githubusercontent.com/nikolaischunk/discord-phishing-links/main/domain-list.json";
const REFRESH: Duration = Duration::from_secs(6 * 3600);
/// İndirilemeyen liste bu kadar sonra yeniden denenir (açılışta ağ yoksa kural saatlerce boş listeyle kalmasın).
const RETRY: Duration = Duration::from_secs(5 * 60);
/// Bu süredir güncellenemeyen liste panelde "eski" diye gösterilir.
const STALE_AFTER: Duration = Duration::from_secs(24 * 3600);
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Bugünkü liste ~600 KB / ~22 bin alan adı; sınırlar beklenmedik büyümeye karşı.
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_DOMAINS: usize = 200_000;

/// Takip edilmeyen, yalnızca uyarı verilen bağlantı kısaltıcılar.
const SHORTENERS: [&str; 12] = [
    "bit.ly", "tinyurl.com", "t.co", "goo.gl", "is.gd", "cutt.ly", "rb.gy", "shorturl.at", "t.ly", "ow.ly", "tiny.cc", "s.id",
];

#[derive(Default)]
struct List {
    domains: Arc<HashSet<Box<str>>>,
    updated: Option<Instant>,
}

static LIST: LazyLock<RwLock<List>> = LazyLock::new(|| RwLock::new(List::default()));

fn domains() -> Arc<HashSet<Box<str>>> {
    match LIST.read() {
        Ok(list) => Arc::clone(&list.domains),
        Err(poisoned) => Arc::clone(&poisoned.into_inner().domains),
    }
}

fn store(domains: HashSet<Box<str>>, updated: Option<Instant>) {
    let list = List { domains: Arc::new(domains), updated };
    match LIST.write() {
        Ok(mut guard) => *guard = list,
        Err(poisoned) => *poisoned.into_inner() = list,
    }
}

/// Alan adı (ya da üst alan adlarından biri) listede mi?
fn listed(set: &HashSet<Box<str>>, host: &str) -> bool {
    let mut rest = host;
    loop {
        if set.contains(rest) {
            return true;
        }
        // Tek parçalı ada ("com") inilmez.
        match rest.split_once('.') {
            Some((_, parent)) if parent.contains('.') => rest = parent,
            _ => return false,
        }
    }
}

/// Bilinen oltalama alan adı mı? `host` küçük harf ve `www.` atılmış olmalı.
pub fn is_phishing(host: &str) -> bool {
    let set = domains();
    !set.is_empty() && listed(&set, host)
}

/// Bağlantı kısaltıcı mı?
pub fn is_shortener(host: &str) -> bool {
    SHORTENERS.contains(&host)
}

/// Liste hiç yüklenmediyse ya da bir günden uzun süredir güncellenemiyorsa `true`.
pub fn is_stale() -> bool {
    let updated = match LIST.read() {
        Ok(list) => list.updated,
        Err(poisoned) => poisoned.into_inner().updated,
    };
    updated.is_none_or(|at| at.elapsed() > STALE_AFTER)
}

#[derive(Deserialize)]
struct Payload {
    domains: Vec<String>,
}

fn parse(body: &[u8]) -> anyhow::Result<HashSet<Box<str>>> {
    let payload: Payload = serde_json::from_slice(body).context("oltalama listesi çözümlenemedi")?;
    if payload.domains.len() > MAX_DOMAINS {
        bail!("oltalama listesi çok büyük: {} alan adı", payload.domains.len());
    }
    Ok(payload
        .domains
        .into_iter()
        .map(|d| d.trim().trim_end_matches('.').to_lowercase())
        .filter(|d| d.contains('.') && !d.contains(char::is_whitespace))
        .map(String::into_boxed_str)
        .collect())
}

async fn fetch(client: &reqwest::Client) -> anyhow::Result<HashSet<Box<str>>> {
    let response = client.get(LIST_URL).timeout(FETCH_TIMEOUT).send().await?.error_for_status()?;
    if response.content_length().is_some_and(|len| len > MAX_BYTES as u64) {
        bail!("oltalama listesi çok büyük");
    }
    let body = response.bytes().await?;
    if body.len() > MAX_BYTES {
        bail!("oltalama listesi çok büyük");
    }
    let set = parse(&body)?;
    if set.is_empty() {
        bail!("oltalama listesi boş geldi");
    }
    Ok(set)
}

/// En az bir sunucuda kural açık mı?
async fn any_guild_enabled(db: &PgPool) -> anyhow::Result<bool> {
    let enabled: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM plugin_settings WHERE plugin = 'moderation' \
         AND COALESCE(data::jsonb -> 'actions' ->> 'phishing', 'off') <> 'off')",
    )
    .fetch_one(db)
    .await?;
    Ok(enabled)
}

/// Liste güncelse (ya da gerekmiyorsa) `true`; `false` ise kısa süre sonra yeniden denenir.
async fn refresh(db: &PgPool, client: &reqwest::Client) -> bool {
    match any_guild_enabled(db).await {
        Ok(true) => {}
        Ok(false) => {
            if !domains().is_empty() {
                info!("Hiçbir sunucuda dolandırıcı bağlantı kuralı açık değil; liste bellekten atıldı");
            }
            store(HashSet::new(), None);
            return true;
        }
        Err(e) => {
            warn!(error = ?e, "Dolandırıcı bağlantı kuralı sorgulanamadı; liste olduğu gibi kalıyor");
            return false;
        }
    }
    match fetch(client).await {
        Ok(set) => {
            info!(domains = set.len(), "Oltalama alan adı listesi güncellendi");
            store(set, Some(Instant::now()));
            true
        }
        Err(e) => {
            warn!(error = ?e, "Oltalama listesi indirilemedi; eski liste kullanılmaya devam ediyor");
            false
        }
    }
}

/// 6 saatte bir listeyi tazeler. Panelden kural açılınca `refresh_soon` ile hemen indirilir.
pub fn spawn(db: PgPool, client: reqwest::Client) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(REFRESH);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                () = WAKE.notified() => {}
            }
            let mut done = false;
            crate::supervise::round("oltalama listesi", Duration::from_secs(120), async { done = refresh(&db, &client).await }).await;
            if !done {
                ticker.reset_after(RETRY);
            }
        }
    });
}

static WAKE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

/// Kural yeni açıldıysa ve liste boşsa döngüyü hemen uyandırır.
pub fn refresh_soon() {
    if domains().is_empty() {
        WAKE.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_domain_and_subdomains_only() -> anyhow::Result<()> {
        let set = parse(br#"{"domains":["scam.com","Free-Nitro.GIFT.", "bad entry", "com"]}"#)?;
        assert!(listed(&set, "scam.com"));
        assert!(listed(&set, "a.b.scam.com"));
        assert!(listed(&set, "free-nitro.gift"));
        assert!(!listed(&set, "notscam.com"));
        assert!(!listed(&set, "scam.com.tr"));
        assert!(!listed(&set, "com"));
        assert_eq!(set.len(), 2);
        Ok(())
    }

    #[test]
    fn rejects_bad_payload() {
        assert!(parse(b"[]").is_err());
        assert!(parse(b"not json").is_err());
    }

    #[tokio::test]
    #[ignore = "gerçek sitelere istek atar"]
    async fn live_phishing_list() -> anyhow::Result<()> {
        let set = fetch(&reqwest::Client::new()).await?;
        assert!(set.len() > 1_000, "liste beklenenden küçük: {}", set.len());
        // Yaklaşık bellek (G4): metin baytları + tablo yuvası başına işaretçi (16) ve denetim baytı.
        let bytes = set.iter().map(|d| d.len()).sum::<usize>() + set.capacity() * 17;
        eprintln!("oltalama listesi: {} alan adı, ~{:.1} MB", set.len(), bytes as f64 / 1_048_576.0);
        assert!(bytes < 16 * 1_048_576, "liste bellekte çok yer tutuyor: {bytes} bayt");
        Ok(())
    }

    #[test]
    fn shorteners_are_exact() {
        assert!(is_shortener("bit.ly"));
        assert!(!is_shortener("notbit.ly"));
    }
}
