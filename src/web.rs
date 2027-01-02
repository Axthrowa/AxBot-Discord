//! Botun web sunucusu: yönetim paneli (`/panel`, bkz. `panel` modülü) ve ban itirazı formu.
//! Dışarıdan erişim `WEB_PUBLIC_URL` ya da Cloudflare tüneliyle (https) olur.
//!
//! Yasaklıyken botla ortak sunucusu kalmayan kişi Discord butonlarını kullanamaz; bu yüzden yasak
//! DM'inde kişiye özel, tek kullanımlık bir bağlantı (`/itiraz/<anahtar>`) verilir. Anahtar 244 bit
//! rastgeledir, 30 gün geçerlidir ve itiraz gönderilince kullanılmış sayılır.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, HttpBody as _};
use axum::extract::{DefaultBodyLimit, MatchedPath, Path, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Form, Router};
use poise::serenity_prelude::{Cache, Http};
use serde::Deserialize;
use sqlx::PgPool;
use tracing::{info, warn};

use crate::appeals::{self, Filed, TokenState};

const MAX_ANSWER: usize = 1000;

#[derive(Clone)]
pub struct WebState {
    pub http: Arc<Http>,
    pub cache: Arc<Cache>,
    pub db: PgPool,
    pub redis: redis::aio::ConnectionManager,
    pub configs: crate::guild_config::GuildConfigs,
    pub panel: Arc<crate::panel::PanelInfo>,
    pub leveling: Arc<crate::leveling::Leveling>,
    pub settings: crate::settings::PluginSettings,
    pub automod: Arc<crate::automod::AutoMod>,
    pub modlog: Arc<crate::modlog::ModLog>,
    pub ai: Arc<crate::ai::Ai>,
    pub streams: Arc<crate::streams::Streams>,
    pub autoresponder: Arc<crate::autoresponder::AutoResponder>,
    /// Dış istekler (YouTube kanalı doğrulama) için ortak istemci.
    pub http_client: reqwest::Client,
    pub tags: Arc<crate::tags::Tags>,
    pub scheduler: Arc<crate::scheduler::Scheduler>,
    pub music: crate::music::Music,
    /// Yardımcı müzik botu (varsa).
    pub music_helper: Option<crate::music::Music>,
    pub event_bus: tokio::sync::broadcast::Sender<crate::panel::RealtimeEvent>,
    /// Web doğrulamada istemci IP'si hangi kaynaktan okunur.
    pub trusted_proxy: crate::config::TrustedProxy,
}

pub fn router(state: WebState) -> Router {
    Router::new()
        .route("/", get(|| async { "AxBot çalışıyor ✅" }))
        .route("/itiraz/{token}", get(show_form).post(submit_form))
        .route("/dogrula/{token}", get(crate::webverify::show).post(crate::webverify::submit))
        .route("/takvim/{guild}/{file}", get(calendar))
        .merge(crate::panel::router())
        .layer(axum::middleware::from_fn_with_state(state.clone(), crate::panel::history::record))
        // En büyük form (moderasyon sayfasındaki 500 kelimelik listeler; Türkçe harfler adres kodlamasında
        // 6 bayta çıkar) için yeterli; daha büyük istekler reddedilir.
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(axum::middleware::map_response(security_headers))
        .layer(axum::middleware::from_fn(compress_html))
        .layer(axum::middleware::from_fn(time_request))
        .with_state(state)
}

/// Sunucu tarafı istek süresi, rota kalıbı başına (adresin kendisi değil: anahtar ve kimlik içerir).
async fn time_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    // Yalnız GET ve POST: uydurma yöntem adları ölçüm tablosunu şişiremesin.
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .filter(|_| method == Method::GET || method == Method::POST)
        .map(|path| format!("{method} {}", path.as_str()));
    let started = std::time::Instant::now();
    let response = next.run(request).await;
    if let Some(route) = route {
        crate::timings::record(crate::timings::Kind::Web, &route, started.elapsed());
    }
    response
}

/// HTML sayfaları sıkıştırılmış gider (durağan dosyalar zaten sıkıştırılmış durur, `panel::assets`).
async fn compress_html(request: Request, next: Next) -> Response {
    let accepted = crate::panel::assets::accepts_gzip(request.headers());
    let response = next.run(request).await;
    let html = response.headers().get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes().starts_with(b"text/html"));
    // Küçük gövdede kazanç yok; HEAD cevabının gövdesi de boştur.
    let large = response.body().size_hint().exact().is_some_and(|size| size > 1024);
    if !(accepted && html && large) {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(plain) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some(gzip) = crate::panel::assets::gzip(&plain, flate2::Compression::fast()) else {
        return Response::from_parts(parts, Body::from(plain));
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts.headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    Response::from_parts(parts, Body::from(gzip))
}

/// Tarayıcı güvenlik başlıkları: sayfa başka sitede çerçevelenemez, dış kaynak yüklenmez,
/// bağlantıdaki gizli anahtar Referer ile sızmaz ve sayfa önbelleğe alınmaz.
async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    // Kendi kuralını yazan cevaplar (durağan dosyalar, rozet resimleri) dışında hiçbir şey saklanmaz.
    headers.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        // Panel: kendi betiği, Discord avatarları ve kendi adresine istekler dışında hiçbir şey yüklenmez.
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https://cdn.discordapp.com;              connect-src 'self'; form-action 'self'; manifest-src 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
}

/// Web sunucusunu arka planda başlatır.
pub fn spawn(bind: SocketAddr, state: WebState) {
    tokio::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(bind).await {
            Ok(l) => l,
            Err(e) => {
                warn!(%bind, error = %e, "Web sunucusu başlatılamadı (port kullanımda olabilir; WEB_BIND ile değiştir)");
                return;
            }
        };
        info!(%bind, "Web sunucusu (panel + itiraz formu) dinliyor");
        // Bağlantı adresi web doğrulamada gerçek IP olarak kullanılır (`ConnectInfo`).
        if let Err(e) = axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>()).await {
            warn!(error = %e, "Web formu sunucusu durdu");
        }
    });
}

#[derive(Deserialize)]
struct AppealForm {
    why: String,
    plea: String,
}

async fn show_form(State(state): State<WebState>, Path(token): Path<String>) -> Response {
    match appeals::token_state(&state.db, &token).await {
        Ok(TokenState::Valid { guild_id, user }) => {
            let guild = guild_name(&state, guild_id);
            let user_name = state
                .http
                .get_user(user)
                .await
                .map(|u| u.global_name.unwrap_or(u.name))
                .unwrap_or_else(|_| "kullanıcı".to_owned());
            Html(page(
                "Yasak itirazı",
                &format!(
                    r#"<p class="lead">Merhaba <b>{user}</b>, <b>{guild}</b> sunucusundaki yasağına itiraz ediyorsun.
                    İtirazın sunucu yetkililerine iletilecek; sonuç sana <b>Discord DM'i</b> ile bildirilecek.</p>
                    <form method="post">
                      <label for="why">Neden yasaklandığını düşünüyorsun?</label>
                      <textarea id="why" name="why" maxlength="{max}" required rows="4"></textarea>
                      <label for="plea">Yasağın neden kaldırılmalı?</label>
                      <textarea id="plea" name="plea" maxlength="{max}" required rows="5"></textarea>
                      <button type="submit">İtirazı gönder</button>
                    </form>
                    <p class="note">Bu bağlantı sadece sana özel ve tek kullanımlık; kimseyle paylaşma.</p>"#,
                    user = escape(&user_name),
                    guild = escape(&guild),
                    max = MAX_ANSWER,
                ),
            ))
            .into_response()
        }
        Ok(other) => token_problem(&other).into_response(),
        Err(e) => server_error(&e),
    }
}

async fn submit_form(State(state): State<WebState>, Path(token): Path<String>, Form(form): Form<AppealForm>) -> Response {
    let (guild_id, user_id) = match appeals::token_state(&state.db, &token).await {
        Ok(TokenState::Valid { guild_id, user }) => (guild_id, user),
        Ok(other) => return token_problem(&other).into_response(),
        Err(e) => return server_error(&e),
    };
    let (why, plea) = (form.why.trim(), form.plea.trim());
    if why.is_empty() || plea.is_empty() {
        return (StatusCode::BAD_REQUEST, Html(page("Eksik bilgi", "<p>İki soruyu da cevaplamalısın. Geri dönüp formu tamamla.</p>"))).into_response();
    }
    if why.chars().count() > MAX_ANSWER || plea.chars().count() > MAX_ANSWER {
        return (StatusCode::BAD_REQUEST, Html(page("Çok uzun", &format!("<p>Cevaplar en fazla {MAX_ANSWER} karakter olabilir.</p>")))).into_response();
    }
    // Önce bağlantı sahiplenilir: çift tıklamada ikinci istek itiraz açamaz.
    match appeals::claim_token(&state.db, &token).await {
        Ok(true) => {}
        Ok(false) => return token_problem(&TokenState::Used).into_response(),
        Err(e) => return server_error(&e),
    }
    let filed = file(&state, guild_id, user_id, why, plea).await;
    // Gönderilen ya da artık gerekmeyen (yasak kalkmış) itirazlarda bağlantı bir daha kullanılamaz.
    if !matches!(filed, Ok(Filed::Sent | Filed::NotBanned)) {
        if let Err(e) = appeals::release_token(&state.db, &token).await {
            warn!(error = ?e, "İtiraz anahtarı yeniden açılamadı");
        }
    }
    let filed = match filed {
        Ok(f) => f,
        Err(e) => return server_error(&e),
    };
    let (title, status) = match &filed {
        Filed::Sent => ("İtirazın gönderildi ✅", StatusCode::OK),
        Filed::Failed => ("Bir sorun oluştu", StatusCode::BAD_GATEWAY),
        _ => ("İtiraz gönderilemedi", StatusCode::OK),
    };
    (status, Html(page(title, &format!("<p>{}</p>", escape(&strip_markdown(&filed.message())))))).into_response()
}

async fn file(state: &WebState, guild_id: poise::serenity_prelude::GuildId, user_id: poise::serenity_prelude::UserId, why: &str, plea: &str) -> anyhow::Result<Filed> {
    let channel = appeals::appeal_channel(&state.db, guild_id).await?;
    if channel.is_none() {
        return Ok(Filed::Closed);
    }
    let user = state.http.get_user(user_id).await?;
    appeals::file_appeal(&state.http, &state.db, guild_id, channel, &user, why, plea).await
}

fn guild_name(state: &WebState, guild_id: poise::serenity_prelude::GuildId) -> String {
    state.cache.guild(guild_id).map_or_else(|| "sunucu".to_owned(), |g| g.name.clone())
}

fn token_problem(state: &TokenState) -> (StatusCode, Html<String>) {
    let (title, text) = match state {
        TokenState::Used => ("Bu bağlantı kullanıldı", "Bu bağlantıyla zaten bir itiraz gönderildi. Sonuç sana Discord DM'i ile bildirilecek."),
        TokenState::Expired => ("Bağlantının süresi doldu", "İtiraz bağlantıları 30 gün geçerlidir."),
        _ => ("Geçersiz bağlantı", "Bu itiraz bağlantısı geçersiz. Yasak DM'indeki bağlantıyı eksiksiz açtığından emin ol."),
    };
    (StatusCode::NOT_FOUND, Html(page(title, &format!("<p>{text}</p>"))))
}

fn server_error(e: &anyhow::Error) -> Response {
    warn!(error = ?e, "Web formu hatası");
    (StatusCode::INTERNAL_SERVER_ERROR, Html(page("Bir sorun oluştu", "<p>Lütfen biraz sonra tekrar dene.</p>"))).into_response()
}

/// Sunucu etkinliklerinin iCal akışı: `/takvim/<sunucu>/<gizli anahtar>.ics`.
async fn calendar(State(state): State<WebState>, Path((guild, file)): Path<(u64, String)>) -> Response {
    let not_found = || (StatusCode::NOT_FOUND, "Takvim bulunamadı").into_response();
    let (Some(token), Some(guild_id)) = (file.strip_suffix(".ics"), std::num::NonZeroU64::new(guild).map(|g| poise::serenity_prelude::GuildId::new(g.get()))) else {
        return not_found();
    };
    let Ok(settings) = state.settings.get::<crate::rsvp::EventSettings>(&state.db, guild_id).await else {
        return not_found();
    };
    // Sabit süreli karşılaştırma: anahtar tahmin edilemesin.
    let expected = settings.ical_token.as_bytes();
    let matches = !expected.is_empty() && expected.len() == token.len() && expected.iter().zip(token.as_bytes()).fold(0, |acc, (a, b)| acc | (a ^ b)) == 0;
    if !matches {
        return not_found();
    }
    let name = state.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_else(|| "Sunucu".to_owned());
    let body = crate::rsvp::ical(guild_id, &name, &settings, poise::serenity_prelude::Timestamp::now().unix_timestamp());
    ([(header::CONTENT_TYPE, "text/calendar; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], body).into_response()
}

/// HTML'e güvenle yazmak için özel karakterleri kaçışlar.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Discord biçimlendirmesini (`**`, `_`) düz metne çevirir.
fn strip_markdown(text: &str) -> String {
    text.replace("**", "").replace('_', "")
}

pub fn page(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="tr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>{title} · AxBot</title>
<style>
  :root {{ color-scheme: dark; }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 16px;
         background: radial-gradient(circle at top, #2b2d42, #111216 70%); color: #e8e9ee;
         font-family: "Segoe UI", system-ui, -apple-system, sans-serif; }}
  main {{ width: 100%; max-width: 560px; background: #1d1f26; border: 1px solid #343744;
         border-radius: 18px; padding: 28px; box-shadow: 0 20px 60px rgba(0,0,0,.45); }}
  h1 {{ margin: 0 0 12px; font-size: 1.5rem; }}
  .brand {{ color: #8f93a3; font-size: .85rem; letter-spacing: .08em; margin-bottom: 18px; }}
  .lead {{ line-height: 1.55; color: #c9cbd5; }}
  label {{ display: block; margin: 18px 0 6px; font-weight: 600; }}
  textarea {{ width: 100%; resize: vertical; border-radius: 10px; border: 1px solid #3c4050;
             background: #14151b; color: #e8e9ee; padding: 12px; font: inherit; }}
  textarea:focus {{ outline: 2px solid #5865f2; border-color: transparent; }}
  button {{ margin-top: 22px; width: 100%; padding: 14px; border: 0; border-radius: 10px;
           background: #5865f2; color: white; font-size: 1rem; font-weight: 700; cursor: pointer; }}
  button:hover {{ background: #4752c4; }}
  .note {{ color: #8f93a3; font-size: .85rem; margin-top: 16px; }}
</style>
</head>
<body><main><div class="brand">AXBOT · BAN İTİRAZI</div><h1>{title}</h1>{body}</main></body>
</html>"#,
        title = escape(title),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html() {
        assert_eq!(escape(r#"<script>alert("x")</script> & 'a'"#), "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;a&#39;");
    }

    #[test]
    fn page_escapes_title() {
        let html = page("<b>", "<p>gövde</p>");
        assert!(html.contains("<title>&lt;b&gt; · AxBot</title>"));
        assert!(html.contains("<p>gövde</p>"));
    }
}

/// Gerçek PostgreSQL ve yerel web sunucusuyla uçtan uca deneme (Discord'a mesaj gönderilmez:
/// sahte sunucu ID'si 1'de itiraz kanalı yok). Elle: `cargo test live_web_form -- --ignored --nocapture`
#[cfg(test)]
pub(crate) mod live_tests {
    use super::*;
    use poise::serenity_prelude::{GuildId, UserId};

    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir"]
    async fn live_web_form() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let config = crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 };
        let db = crate::db::connect(&config).await?;
        let token_env = std::env::var("DISCORD_TOKEN")?;
        let http = Arc::new(crate::net::discord_http(&token_env, crate::net::http_client()?));
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        // Sahte bot sahibi: kullanıcı 1 (panel girişi bu kullanıcıyla denenir).
        let panel = Arc::new(crate::panel::PanelInfo::new(
            std::collections::HashSet::from([UserId::new(1)]),
            crate::panel::PublicUrl::new(None),
            false,
            songbird::Songbird::serenity(),
            None,
            false,
        ));
        let (event_bus, _) = tokio::sync::broadcast::channel(16);
        let state = WebState {
            http,
            cache: Arc::new(Cache::new()),
            db: db.clone(),
            redis: redis.clone(),
            configs: crate::guild_config::GuildConfigs::default(),
            panel,
            leveling: Arc::new(crate::leveling::Leveling::new()),
            settings: crate::settings::PluginSettings::default(),
            automod: Arc::new(crate::automod::AutoMod::new()?),
            modlog: Arc::new(crate::modlog::ModLog::new(crate::settings::PluginSettings::default())),
            ai: Arc::new(crate::ai::Ai::new(None, reqwest::Client::new())),
            streams: Arc::new(crate::streams::Streams::new(reqwest::Client::new(), None, None)),
            autoresponder: Arc::new(crate::autoresponder::AutoResponder::default()),
            http_client: reqwest::Client::new(),
            tags: Arc::new(crate::tags::Tags::default()),
            scheduler: crate::scheduler::Scheduler::new(db.clone()),
            music: crate::music::Music::new(songbird::Songbird::serenity(), reqwest::Client::new()),
            music_helper: None,
            event_bus,
            trusted_proxy: crate::config::TrustedProxy::None,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move { axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>()).await });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // Botun kendi kullanıcı kimliği (gerçek bir kullanıcı; sahte sunucuda yasaklı değil).
        let token = appeals::create_token(&db, GuildId::new(1), UserId::new(1557460476525420605)).await?;
        let form_page = client.get(format!("{base}/itiraz/{token}")).send().await?;
        let status = form_page.status();
        let html = form_page.text().await?;
        println!("form: {status} · form var: {}", html.contains("<form"));
        assert!(status.is_success() && html.contains("İtirazı gönder"));

        let bad = client.get(format!("{base}/itiraz/yanlis")).send().await?;
        assert_eq!(bad.status(), 404);

        let empty = client.post(format!("{base}/itiraz/{token}")).form(&[("why", " "), ("plea", "x")]).send().await?;
        assert_eq!(empty.status(), 400);

        let xss = client
            .post(format!("{base}/itiraz/{token}"))
            .form(&[("why", "<script>alert(1)</script>"), ("plea", "lütfen")])
            .send()
            .await?;
        let body = xss.text().await?;
        println!("gönderim sonucu: {}", body.lines().find(|l| l.contains("<p>")).unwrap_or_default().trim());
        // Sahte sunucuda itiraz kanalı olmadığı için "itiraz kabul etmiyor" denmeli; betik çalışmamalı.
        assert!(body.contains("itiraz kabul etmiyor") && !body.contains("<script>alert"));

        // Gövde sınırı 256 KB (`router`): üstü 413 ile reddedilir.
        let huge = "a".repeat(300 * 1024);
        let too_big = client.post(format!("{base}/itiraz/{token}")).form(&[("why", huge.as_str()), ("plea", "x")]).send().await?;
        assert_eq!(too_big.status(), 413);

        sqlx::query("DELETE FROM appeal_tokens WHERE guild_id = 1").execute(&db).await?;

        // ---- Panel ----
        // Oturumsuz: giriş gerekli.
        assert_eq!(client.get(format!("{base}/panel")).send().await?.status(), 401);
        let login = crate::panel::create_login(&redis, UserId::new(1)).await?;
        // GET anahtarı harcamaz (bağlantı önizleyicileri için), POST harcar.
        assert!(client.get(format!("{base}/panel/giris/{login}")).send().await?.status().is_success());
        let no_redirect = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
        let posted = no_redirect.post(format!("{base}/panel/giris/{login}")).send().await?;
        let cookie = posted
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("çerez yok"))?;
        println!("panel çerezi alındı: {}…", &cookie[..20.min(cookie.len())]);
        assert_eq!(posted.status(), 303);
        // Aynı anahtar ikinci kez kullanılamaz.
        assert_eq!(no_redirect.post(format!("{base}/panel/giris/{login}")).send().await?.status(), 404);

        let home = client.get(format!("{base}/panel")).header("cookie", &cookie).send().await?;
        let csp = home.headers().get("content-security-policy").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        let html = home.text().await?;
        assert!(html.contains("Genel bakış") && html.contains("PostgreSQL") && csp.contains("script-src 'self'"));
        let logs = client.get(format!("{base}/panel/api/loglar?after=0")).header("cookie", &cookie).send().await?;
        assert!(logs.status().is_success());
        let sys = client.get(format!("{base}/panel/sistem")).header("cookie", &cookie).send().await?.text().await?;
        // Windows'ta (Docker değil) yeniden başlatma butonu gösterilmez.
        assert!(sys.contains("Sürüm") && !sys.contains("yeniden-baslat\""));
        // CSRF değeri olmadan yeniden başlatma reddedilir.
        let restart = client
            .post(format!("{base}/panel/sistem/yeniden-baslat"))
            .header("cookie", &cookie)
            .form(&[("csrf", "yanlis")])
            .send()
            .await?;
        assert_eq!(restart.status(), 403);
        println!("panel: giriş, ana sayfa, loglar, sistem ve CSRF kontrolü tamam");
        Ok(())
    }

    /// Paneli gözle denemek için: Discord'a BAĞLANMADAN, önbellekte sahte "Önizleme sunucusu" (kimlik 1) ile
    /// 127.0.0.1:8099'da panel açar ve giriş bağlantısını yazar. Süre `PANEL_PREVIEW_SECS` (vars. 1800).
    /// Elle: `cargo test live_panel_preview -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "gerçek PostgreSQL + Redis gerektirir; elle çalıştırılır"]
    async fn live_panel_preview() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        // Ayrı veritabanı: denemede kaydedilen ayarları ve yeni göçleri çalışan bot görmesin.
        let mut url = reqwest::Url::parse(&std::env::var("DATABASE_URL")?)?;
        let main = sqlx::PgPool::connect(url.as_str()).await?;
        // Zaten varsa hata verir; önemli değil, bağlantı aşağıda denenir.
        let _ = sqlx::query("CREATE DATABASE axbot_onizleme").execute(&main).await;
        main.close().await;
        url.set_path("axbot_onizleme");
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: url.into(), max_connections: 2 }).await?;
        let http = Arc::new(crate::net::discord_http(&std::env::var("DISCORD_TOKEN")?, crate::net::http_client()?));
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let panel = Arc::new(crate::panel::PanelInfo::new(
            std::collections::HashSet::from([UserId::new(1)]),
            crate::panel::PublicUrl::new(None),
            false,
            songbird::Songbird::serenity(),
            None,
            false,
        ));
        let cache = Arc::new(Cache::new());
        let mut event: poise::serenity_prelude::GuildCreateEvent = serde_json::from_value(preview_guild(cache.current_user().id.get()))?;
        cache.update(&mut event);
        // Canlı akış denensin diye 1 numaralı sunucuya birkaç saniyede bir örnek olay.
        let event_bus = crate::panel::ws::event_bus();
        tokio::spawn(async {
            use crate::panel::RealtimeEvent as E;
            for i in 0u64..u64::MAX {
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                crate::panel::publish(match i % 4 {
                    0 => E::MemberFlow { guild_id: 1, joined: i % 8 == 0, tag: "deneme_uye".to_owned() },
                    1 => E::TrackChange { guild_id: 1, title: format!("Şarkı {i}"), artist: Some("Sanatçı".to_owned()) },
                    2 => E::Ticket { guild_id: 1, ticket_id: i, status: "open".to_owned() },
                    _ => E::Moderation { guild_id: 1, action: "🔨 Yasaklama".to_owned(), target: "<b>kotu</b>".to_owned() },
                });
            }
        });
        let state = WebState {
            http,
            cache,
            db: db.clone(),
            redis: redis.clone(),
            configs: crate::guild_config::GuildConfigs::default(),
            panel,
            leveling: Arc::new(crate::leveling::Leveling::new()),
            settings: crate::settings::PluginSettings::default(),
            automod: Arc::new(crate::automod::AutoMod::new()?),
            modlog: Arc::new(crate::modlog::ModLog::new(crate::settings::PluginSettings::default())),
            ai: Arc::new(crate::ai::Ai::new(None, reqwest::Client::new())),
            streams: Arc::new(crate::streams::Streams::new(reqwest::Client::new(), None, None)),
            autoresponder: Arc::new(crate::autoresponder::AutoResponder::default()),
            http_client: reqwest::Client::new(),
            tags: Arc::new(crate::tags::Tags::default()),
            scheduler: crate::scheduler::Scheduler::new(db.clone()),
            music: crate::music::Music::new(songbird::Songbird::serenity(), reqwest::Client::new()),
            music_helper: None,
            event_bus,
            trusted_proxy: crate::config::TrustedProxy::None,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:8099").await?;
        let login = crate::panel::create_login(&redis, UserId::new(1)).await?;
        println!("ÖNİZLEME: http://127.0.0.1:8099/panel/giris/{login}  → sonra /panel/sunucu/1");
        let secs = std::env::var("PANEL_PREVIEW_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(1800);
        let server = axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>());
        let _ = tokio::time::timeout(std::time::Duration::from_secs(secs), server).await;
        Ok(())
    }

    /// Önbelleğe konan sahte sunucu: birkaç yazı / ses kanalı, kategori ve rol.
    pub(crate) fn preview_guild(bot_id: u64) -> serde_json::Value {
        let channel = |id: u64, name: &str, kind: u8, parent: Option<u64>, pos: u16| {
            serde_json::json!({ "id": id.to_string(), "type": kind, "name": name, "position": pos, "parent_id": parent.map(|p| p.to_string()), "permission_overwrites": [] })
        };
        let role = |id: u64, name: &str, colour: u32, pos: u16, perms: &str| {
            serde_json::json!({ "id": id.to_string(), "name": name, "color": colour, "hoist": false, "managed": false, "mentionable": false, "permissions": perms, "position": pos, "flags": 0, "colors": { "primary_color": colour, "secondary_color": null, "tertiary_color": null } })
        };
        serde_json::json!({
            "id": "1", "name": "Önizleme sunucusu", "icon": null, "splash": null, "discovery_splash": null, "banner": null,
            "owner_id": "1", "afk_timeout": 300, "verification_level": 1, "default_message_notifications": 0,
            "explicit_content_filter": 0, "features": [], "mfa_level": 0, "system_channel_flags": 0,
            "premium_tier": 0, "preferred_locale": "tr", "nsfw_level": 0, "premium_progress_bar_enabled": false,
            "joined_at": "2026-01-01T00:00:00Z", "large": false, "unavailable": false, "member_count": 42,
            "emojis": [], "stickers": [],
            "members": [{ "user": { "id": bot_id.to_string(), "username": "AxBot", "discriminator": "0000", "avatar": null, "bot": true }, "roles": ["10"], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0 },
                { "user": { "id": "1", "username": "Önizleme", "discriminator": "0000", "avatar": null }, "roles": ["10"], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0 }], "voice_states": [], "presences": [], "threads": [],
            "stage_instances": [], "guild_scheduled_events": [],
            "roles": [role(1, "@everyone", 0, 0, "0"), role(10, "Yönetici", 0xE5534B, 3, "8"), role(11, "Moderatör", 0x4C8DF6, 2, "0"), role(12, "Üye", 0x3FBF6F, 1, "0")],
            "channels": [
                channel(100, "Genel", 4, None, 0),
                channel(101, "genel", 0, Some(100), 1),
                channel(102, "duyurular", 0, Some(100), 2),
                channel(103, "kayıtlar", 0, Some(100), 3),
                channel(104, "Sohbet odası", 2, Some(100), 4),
            ],
        })
    }
}
