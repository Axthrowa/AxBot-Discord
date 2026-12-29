//! Panelin durağan dosyaları (CSS, JS, ikonlar, telefona kurulum bilgisi): açılışta bir kez sıkıştırılır, adresleri içerik özeti taşır
//! (`/panel/panel.css?v=…`). Tarayıcı bir kez indirir; dosya değişince adres de değişir.

use std::io::Write as _;
use std::sync::LazyLock;

use axum::body::Bytes;
use axum::extract::Query;
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use sha2::{Digest as _, Sha256};

const ICONS: &str = "/panel/icons.svg";
const PNG: &str = "image/png";

struct Asset {
    path: &'static str,
    kind: &'static str,
    body: Vec<u8>,
    /// PNG'de (zaten sıkışık) ve sıkıştırılamadıysa boş; o zaman düz hâli gönderilir.
    gzip: Option<Vec<u8>>,
    url: String,
}

impl Asset {
    fn new(path: &'static str, kind: &'static str, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        let version: String = Sha256::digest(&body).iter().take(6).map(|b| format!("{b:02x}")).collect();
        let gzip = if kind == PNG { None } else { gzip(&body, flate2::Compression::best()) };
        Self { path, kind, gzip, url: format!("{path}?v={version}"), body }
    }
}

/// Telefona / masaüstüne kurulum bilgisi. İkon kenara kadar dolu ve işaret ortada: maske onu kesmez.
fn manifest(small: &Asset, large: &Asset) -> String {
    let icon = |asset: &Asset, sizes: &str, purpose: &str| serde_json::json!({ "src": asset.url, "sizes": sizes, "type": PNG, "purpose": purpose });
    serde_json::json!({
        "id": "/panel",
        "name": "AxBot Panel",
        "short_name": "AxBot",
        "lang": "tr",
        "start_url": "/panel",
        "scope": "/",
        "display": "standalone",
        "background_color": "#24262F",
        "theme_color": "#24262F",
        "icons": [icon(small, "192x192", "any"), icon(large, "512x512", "any"), icon(large, "512x512", "maskable")],
    })
    .to_string()
}

static ASSETS: LazyLock<Vec<Asset>> = LazyLock::new(|| {
    const JS: &str = "application/javascript; charset=utf-8";
    const CSS: &str = "text/css; charset=utf-8";
    let icons = Asset::new(ICONS, "image/svg+xml; charset=utf-8", super::icons::SPRITE.to_owned());
    // Betiğin çizdiği ikonlar da sayfadakilerle aynı adresi kullanır (dosya iki kez inmesin).
    let shell = concat!(include_str!("discord.js"), "\n", include_str!("shell.js")).replace(&format!("{ICONS}#"), &format!("{}#", icons.url));
    // `app.svg`den: `chrome --headless --hide-scrollbars --window-size=512,512 --screenshot=app-512.png app.svg` (192 için de aynısı).
    let small = Asset::new("/panel/app-192.png", PNG, *include_bytes!("app-192.png"));
    let large = Asset::new("/panel/app-512.png", PNG, *include_bytes!("app-512.png"));
    vec![
        Asset::new("/panel/app.webmanifest", "application/manifest+json", manifest(&small, &large)),
        small,
        large,
        icons,
        Asset::new("/panel/shell.js", JS, shell),
        Asset::new("/panel/theme.js", JS, include_str!("theme.js").to_owned()),
        Asset::new("/panel/panel.js", JS, super::pages::SCRIPT.to_owned()),
        // Pico CSS (v2.0.6, MIT): panelin temel öğe stilleri. Renkleri `tokens.css` panel temalarına bağlar.
        Asset::new("/panel/pico.css", CSS, include_str!("pico.min.css").to_owned()),
        Asset::new("/panel/panel.css", CSS, concat!(include_str!("tokens.css"), include_str!("panel.css")).to_owned()),
        Asset::new("/basarimlar/ara.js", JS, include_str!("achievements.js").to_owned()),
    ]
});

/// Dosyanın içerik özetli adresi.
pub fn url(path: &'static str) -> &'static str {
    ASSETS.iter().find(|a| a.path == path).map_or(path, |a| a.url.as_str())
}

pub fn gzip(data: &[u8], level: flate2::Compression) -> Option<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::with_capacity(data.len() / 4), level);
    encoder.write_all(data).ok()?;
    encoder.finish().ok()
}

/// Tarayıcı gzip kabul ediyor mu? (`gzip;q=0` açıkça istemiyor demektir.)
pub fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).is_some_and(|v| {
        v.split(',').any(|part| {
            let mut pieces = part.split(';').map(str::trim);
            pieces.next() == Some("gzip") && !pieces.any(|p| p.strip_prefix("q=").is_some_and(|q| q.parse::<f32>().is_ok_and(|q| q <= 0.0)))
        })
    })
}

#[derive(serde::Deserialize)]
pub struct Version {
    v: Option<String>,
}

pub async fn serve(uri: Uri, Query(version): Query<Version>, headers: HeaderMap) -> Response {
    let Some(asset) = ASSETS.iter().find(|a| a.path == uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Yalnız doğru sürümlü adres kalıcıdır: eski sekme yeni dosyayı eski adresle sonsuza dek saklamasın.
    let current = version.v.is_some_and(|v| asset.url.ends_with(&format!("?v={v}")));
    let cache = if current { "public, max-age=31536000, immutable" } else { "no-cache" };
    let common = [(header::CONTENT_TYPE, asset.kind), (header::CACHE_CONTROL, cache), (header::VARY, "accept-encoding")];
    match &asset.gzip {
        Some(gzip) if accepts_gzip(&headers) => (common, [(header::CONTENT_ENCODING, "gzip")], Bytes::from_static(gzip)).into_response(),
        _ => (common, Bytes::from_static(&asset.body)).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(encoding: &str) -> anyhow::Result<HeaderMap> {
        Ok(HeaderMap::from_iter([(header::ACCEPT_ENCODING, encoding.parse()?)]))
    }

    #[tokio::test]
    async fn only_the_current_address_is_cached_forever() -> anyhow::Result<()> {
        let get = |address: String, encoding: &'static str| async move {
            let uri: Uri = address.parse()?;
            let query = Query::try_from_uri(&uri)?;
            anyhow::Ok(serve(uri, query, headers(encoding)?).await)
        };
        let header_of = |r: &Response, name| r.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        for asset in ASSETS.iter() {
            let fresh = get(url(asset.path).to_owned(), "gzip, br").await?;
            assert!(header_of(&fresh, header::CACHE_CONTROL).contains("immutable"), "{}", asset.path);
            let zipped = asset.kind != PNG;
            assert_eq!(header_of(&fresh, header::CONTENT_ENCODING), if zipped { "gzip" } else { "" });
            let body = axum::body::to_bytes(fresh.into_body(), usize::MAX).await?;
            let mut plain = body.to_vec();
            if zipped {
                plain.clear();
                std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&body[..]), &mut plain)?;
            }
            assert_eq!(plain, asset.body, "{}", asset.path);

            for old in [asset.path.to_owned(), format!("{}?v=eski", asset.path), format!("{}?v=", asset.path)] {
                let stale = get(old, "br").await?;
                assert_eq!(header_of(&stale, header::CACHE_CONTROL), "no-cache");
                assert_eq!(header_of(&stale, header::CONTENT_ENCODING), "");
            }
        }
        Ok(())
    }

    /// Tarayıcı, ikonu bulamazsa ya da boyutu yanlışsa kurulumu hiç önermez.
    #[test]
    fn manifest_icons_exist_with_their_declared_size() -> anyhow::Result<()> {
        let manifest = ASSETS.iter().find(|a| a.path == "/panel/app.webmanifest").ok_or_else(|| anyhow::anyhow!("manifest yok"))?;
        let manifest: serde_json::Value = serde_json::from_slice(&manifest.body)?;
        let icons = manifest["icons"].as_array().cloned().unwrap_or_default();
        assert_eq!(icons.len(), 3);
        for icon in icons {
            let asset = ASSETS.iter().find(|a| icon["src"] == a.url.as_str()).ok_or_else(|| anyhow::anyhow!("ikon yok: {icon}"))?;
            let image = image::load_from_memory(&asset.body)?;
            assert_eq!(icon["sizes"], format!("{}x{}", image.width(), image.height()));
        }
        Ok(())
    }

    #[test]
    fn scripts_use_the_same_icon_address_as_pages() {
        let shell = ASSETS.iter().find(|a| a.path == "/panel/shell.js").map(|a| String::from_utf8_lossy(&a.body)).unwrap_or_default();
        assert!(shell.contains(&format!("{}#", url(ICONS))) && !shell.contains("icons.svg#"));
        assert!(super::super::icons::icon("house").contains(&format!("{}#house", url(ICONS))));
    }

    #[test]
    fn gzip_is_used_only_when_accepted() -> anyhow::Result<()> {
        for (value, want) in [("gzip, deflate, br", true), ("br, gzip;q=0.5", true), ("br", false), ("gzip;q=0", false), ("", false)] {
            assert_eq!(accepts_gzip(&headers(value)?), want, "{value}");
        }
        assert!(!accepts_gzip(&HeaderMap::new()));
        Ok(())
    }
}
