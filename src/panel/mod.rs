//! Web yönetim paneli (`/panel`).
//!
//! - Giriş Discord üzerinden: `/panel` komutu tek kullanımlık, 10 dakika geçerli bir bağlantı verir.
//!   Bağlantı açılınca "Giriş yap"a basılır (bağlantı önizleyicileri anahtarı harcamasın diye POST),
//!   tarayıcıya 7 günlük bir oturum çerezi verilir. Oturumlar Redis'te tutulur (bot yeniden başlasa da
//!   düşmez).
//! - Bot sahibi her şeyi görür (durum, loglar, yeniden başlatma); diğer kullanıcılar sadece
//!   'Sunucuyu Yönet' izni olduğu sunucuları görür.
//! - Panel adresi: `WEB_PUBLIC_URL` verildiyse o; yoksa Cloudflare hızlı tüneli (sunucuda, hesapsız,
//!   port açmadan `https://….trycloudflare.com`); o da yoksa sadece bu bilgisayar (`http://127.0.0.1`).

mod analytics;
pub mod assets;
mod auth;
mod automation;
mod botpage;
mod emoji;
pub(crate) mod community;
mod components;
mod extras;
mod health;
pub mod history;
mod icons;
pub mod inbox;
mod levels;
pub(crate) mod manage;
pub(crate) mod media;
mod moderation;
mod pages;
mod player;
mod plugins;
pub(crate) mod schema;

mod welcome;
mod templates;
mod translate;
mod recordings;
mod achievements_page;
mod board_admin;
mod notices;
mod role_invite;
mod welcome_channel;
mod verify_wizard;
mod slash;
mod transcripts;
pub mod transfer;
mod wizard;
pub mod ws;

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::routing::{get, post};
use axum::Router;
use dashmap::DashMap;
use poise::serenity_prelude::{GuildId, ShardManager, UserId};
use serde::Deserialize;
use tracing::{debug, info};

pub use auth::create_login;
pub use ws::{publish, RealtimeEvent};

use crate::web::WebState;

/// Panelin dışarıdan erişilen adresi (tünel adresi çalışırken değişebilir).
#[derive(Clone, Default)]
pub struct PublicUrl(Arc<RwLock<Option<String>>>);

impl PublicUrl {
    pub fn new(initial: Option<String>) -> Self {
        Self(Arc::new(RwLock::new(initial)))
    }

    /// Bilinen adres (yerel olabilir).
    pub fn get(&self) -> Option<String> {
        self.0.read().ok().and_then(|u| u.clone())
    }

    /// Sadece internetten erişilebilir (https) adres; ban itirazı bağlantıları bunu kullanır.
    pub fn public(&self) -> Option<String> {
        self.get().filter(|u| u.starts_with("https://"))
    }

    fn set(&self, url: String) {
        if let Ok(mut guard) = self.0.write() {
            *guard = Some(url);
        }
    }
}

/// Panelin bot hakkında bildiği, komutlardan bağımsız bilgiler.
/// Panelden yeniden başlatma istendi mi? `main` buna bakıp 3 koduyla çıkar (bekçi hemen yeniden açar).
pub static RESTART_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct PanelInfo {
    pub owners: HashSet<UserId>,
    pub public_url: PublicUrl,
    /// Discord istemcisi kurulduktan sonra doldurulur (gecikme + yeniden başlatma için).
    pub shards: OnceLock<Arc<ShardManager>>,
    pub started_at: Instant,
    /// Docker'da mı çalışıyor?
    pub in_docker: bool,
    /// Kapanınca biri botu yeniden açar mı? (Docker ya da Windows bekçisi `scripts/run-bot.cmd`)
    pub restartable: bool,
    pub songbird: Arc<songbird::Songbird>,
    pub ai: Option<String>,
    pub members_intent: bool,
    /// (kullanıcı, sunucu) → (yönetebilir mi, ne zaman bakıldı); her sayfada Discord'a gitmemek için.
    perm_cache: DashMap<(UserId, GuildId), (bool, Instant)>,
    /// Kullanıcı → (görünen ad, avatar adresi, ne zaman bakıldı); üst köşede her sayfada yazar.
    names: DashMap<UserId, (String, String, Instant)>,
}

impl PanelInfo {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owners: HashSet<UserId>,
        public_url: PublicUrl,
        in_docker: bool,
        songbird: Arc<songbird::Songbird>,
        ai: Option<String>,
        members_intent: bool,
    ) -> Self {
        Self {
            owners,
            public_url,
            shards: OnceLock::new(),
            started_at: Instant::now(),
            in_docker,
            restartable: in_docker || std::env::var("AXBOT_WATCHDOG").is_ok_and(|v| v == "1"),
            songbird,
            ai,
            members_intent,
            perm_cache: DashMap::new(),
            names: DashMap::new(),
        }
    }

    pub fn is_owner(&self, user: UserId) -> bool {
        self.owners.contains(&user)
    }
}

/// Kullanıcı bu sunucuyu panelden yönetebilir mi? (bot sahibi, sunucu sahibi, Yönetici veya Sunucuyu Yönet)
pub async fn can_manage(state: &WebState, user: UserId, guild_id: GuildId) -> bool {
    const TTL: Duration = Duration::from_secs(60);
    if state.panel.is_owner(user) {
        return state.cache.guild(guild_id).is_some();
    }
    if let Some(entry) = state.panel.perm_cache.get(&(user, guild_id)) {
        if entry.1.elapsed() < TTL {
            return entry.0;
        }
    }
    let member = fetch_member(state, user, guild_id).await;
    let mut allowed = member.as_ref().is_some_and(|m| is_admin_member(state, user, guild_id, m));
    // Panelden tanımlanan "bot yöneticisi" rolleri.
    if !allowed {
        if let (Some(member), Ok(settings)) = (&member, state.settings.get::<crate::community::CommunitySettings>(&state.db, guild_id).await) {
            allowed = member.roles.iter().any(|role| settings.manager_roles.contains(&role.get()));
        }
    }
    state.panel.perm_cache.insert((user, guild_id), (allowed, Instant::now()));
    allowed
}

/// Giriş yapanın adı ve avatarı. Discord'a sormak sayfa başına 100 ms'den uzun sürüyor; cevap 10 dk saklanır.
async fn name_and_avatar(state: &WebState, user: UserId) -> (String, String) {
    const TTL: Duration = Duration::from_secs(600);
    if let Some(entry) = state.panel.names.get(&user).filter(|e| e.2.elapsed() < TTL) {
        return (entry.0.clone(), entry.1.clone());
    }
    match user.to_user((&state.cache, &*state.http)).await {
        Ok(u) => {
            let (name, avatar) = (u.global_name.clone().unwrap_or_else(|| u.name.clone()), u.face());
            state.panel.names.insert(user, (name.clone(), avatar.clone(), Instant::now()));
            (name, avatar)
        }
        Err(_) => ("Kullanıcı".to_owned(), String::new()),
    }
}

async fn fetch_member(state: &WebState, user: UserId, guild_id: GuildId) -> Option<poise::serenity_prelude::Member> {
    match state.cache.guild(guild_id).and_then(|g| g.members.get(&user).cloned()) {
        Some(m) => Some(m),
        None => guild_id.member(&state.http, user).await.ok(),
    }
}

fn is_admin_member(state: &WebState, user: UserId, guild_id: GuildId, member: &poise::serenity_prelude::Member) -> bool {
    use poise::serenity_prelude::Permissions;
    state.cache.guild(guild_id).is_some_and(|g| {
        g.owner_id == user || g.member_permissions(member).intersects(Permissions::ADMINISTRATOR | Permissions::MANAGE_GUILD)
    })
}

/// Yalnızca gerçek yöneticiler (bot sahibi, sunucu sahibi, Yönetici / Sunucuyu Yönet). "Bot yöneticisi" rolleri
/// burada sayılmaz: kendi yetkilerini genişletebilecekleri ayarlar (yönetici rolleri, yıkım koruması) bunu kullanır.
/// Önbelleğe alınmaz; bu sayfalar seyrek açılır ve yetki alındığında hemen etkili olmalı.
pub async fn is_guild_admin(state: &WebState, user: UserId, guild_id: GuildId) -> bool {
    if state.panel.is_owner(user) {
        return state.cache.guild(guild_id).is_some();
    }
    fetch_member(state, user, guild_id).await.is_some_and(|m| is_admin_member(state, user, guild_id, &m))
}

/// Yalnızca gerçek yöneticilerin açabileceği eklenti sayfaları.
pub const ADMIN_ONLY_PLUGINS: &[&str] = &["ayarlar", "yikim-korumasi"];

pub fn router() -> Router<WebState> {
    Router::new()
        .route("/saglik", get(health::probe))
        .route("/durum", get(health::public_status))
        .route("/gizlilik", get(crate::privacy::page_tr))
        .route("/privacy", get(crate::privacy::page_en))
        .route("/panel", get(pages::home))
        .route("/panel/giris/{token}", get(auth::login_page).post(auth::login))
        .route("/panel/cikis", post(auth::logout))
        .route("/panel/giris", get(auth::oauth_start))
        .route("/panel/oauth", get(auth::oauth_callback))
        .route("/panel/sunucu/{guild}", get(pages::guild))
        .route("/panel/sunucu/{guild}/eklenti/{slug}", get(plugins::page).post(plugins::save))
        .route("/panel/sunucu/{guild}/modul/{slug}", post(plugins::toggle_module))
        .route("/panel/sunucu/{guild}/siralama", get(levels::leaderboard).post(board_admin::action))
        .route("/panel/sunucu/{guild}/kart-onizleme", get(welcome::card_preview))
        .route("/panel/sunucu/{guild}/davet-olustur", get(role_invite::page).post(role_invite::create))
        .route("/panel/sunucu/{guild}/dogrulama-sihirbazi", post(verify_wizard::run))
        .route("/panel/sunucu/{guild}/komutlar", get(slash::page).post(slash::resync))
        .route("/siralama/{guild}", get(levels::public_leaderboard))
        .route("/siralama/{guild}/afis.jpg", get(board_admin::banner))
        .route("/davet/{code}", get(board_admin::invite_page))
        .route("/basarimlar/ara.js", get(assets::serve))
        .route("/basarimlar/{guild}", get(achievements_page::page))
        .route("/basarimlar/{guild}/{user}", get(achievements_page::member))
        .route("/basarimlar/{guild}/rozet/{file}", get(achievements_page::badge))
        .route("/panel/loglar", get(pages::logs))
        .route("/panel/api/loglar", get(pages::logs_api))
        .route("/panel/sistem", get(pages::system))
        .route("/panel/sistem/yeniden-baslat", post(pages::restart))
        .route("/panel/sistem/durum", post(botpage::presence_save))
        .route("/panel/sunucu/{guild}/istatistik", get(analytics::page))
        .route("/panel/sunucu/{guild}/transkriptler", get(transcripts::list_page))
        .route("/panel/sunucu/{guild}/ses-kayitlari", get(recordings::list_page))
        .route("/panel/sunucu/{guild}/ses-kaydi/{id}/{file}", get(recordings::download))
        .route("/panel/sunucu/{guild}/ses-kaydi/{id}/sil", post(recordings::delete))
        .route("/panel/sunucu/{guild}/transkript/{number}", get(transcripts::view_html))
        .route("/panel/sunucu/{guild}/sablonlar", get(templates::list_page))
        .route("/panel/sunucu/{guild}/sablon-olustur", post(templates::create_template))
        .route("/panel/sunucu/{guild}/sablon-disa-aktar", get(templates::export_json))
        .route("/panel/sunucu/{guild}/saglik", get(health::page))
        .route("/panel/sunucu/{guild}/gecmis", get(history::page).post(history::undo))
        .route("/panel/sunucu/{guild}/calan", get(player::show).post(player::act))
        .route("/panel/sunucu/{guild}/gelen-kutusu", get(inbox::page).post(inbox::act))
        .route("/panel/sunucu/{guild}/gelen-kutusu/sayi", get(inbox::count))
        .route("/panel/bildirimler", get(notices::page))
        .route("/panel/sunucu/{guild}/karsilama-kanali", get(welcome_channel::page).post(welcome_channel::save))
        .route("/panel/sunucu/{guild}/kurulum", get(wizard::page))
        .route("/panel/sunucu/{guild}/ayarlar-disa-aktar", get(transfer::export))
        .route("/panel/sunucu/{guild}/otomasyon/test", post(automation::dry_run_handler))
        .route("/panel/sunucu/{guild}/yz/dene", post(botpage::test_chat_handler))
        .route("/panel/panel.js", get(assets::serve))
        .route("/panel/theme.js", get(assets::serve))
        .route("/panel/pico.css", get(assets::serve))
        .route("/panel/panel.css", get(assets::serve))
        .route("/panel/shell.js", get(assets::serve))
        .route("/panel/icons.svg", get(assets::serve))
        .route("/panel/app.webmanifest", get(assets::serve))
        .route("/panel/app-192.png", get(assets::serve))
        .route("/panel/app-512.png", get(assets::serve))
        .route("/panel/gorunum", get(components::page))
        // Eski ve elle yazılabilecek adresler aynı sayfaya gider.
        .route("/panel/g%C3%B6r%C3%BCn%C3%BCm", get(components::page))
        .route("/panel/_bilesenler", get(components::page))
        .route("/panel/bilesenler", get(components::page))
        .route("/panel/bile%C5%9Fenler", get(components::page))
        .route("/panel/ws", get(ws::ws_handler))
}

#[derive(Deserialize)]
struct QuickTunnel {
    hostname: String,
}

/// Cloudflare hızlı tünelinin (cloudflared `--metrics`) verdiği adresi izler; değişince günceller.
pub fn spawn_tunnel_watcher(client: reqwest::Client, metrics_url: String, public_url: PublicUrl) {
    tokio::spawn(async move {
        let mut last: Option<String> = None;
        loop {
            let found = client
                .get(format!("{metrics_url}/quicktunnel"))
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            match found {
                Ok(response) => match response.json::<QuickTunnel>().await {
                    Ok(t) if !t.hostname.is_empty() => {
                        let url = format!("https://{}", t.hostname);
                        if last.as_deref() != Some(url.as_str()) {
                            info!(url = %url, "Panel adresi (Cloudflare tüneli) hazır — giriş için Discord'da /panel");
                            public_url.set(url.clone());
                            last = Some(url);
                        }
                    }
                    Ok(_) => debug!("Tünel henüz adres almadı"),
                    Err(e) => debug!(error = %e, "Tünel cevabı okunamadı"),
                },
                Err(e) => debug!(error = %e, "Tünel servisine ulaşılamadı"),
            }
            // Adres bulunana kadar sık, sonra seyrek bakılır.
            let wait = if last.is_some() { 30 } else { 3 };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    });
}
