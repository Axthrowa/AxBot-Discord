//! Panel sayfaları: genel bakış, sunucu, loglar, sistem. Sunucu tarafında üretilen sade HTML;
//! tek JavaScript dosyası canlı loglar için (`/panel/panel.js`). Tüm dinamik metinler kaçışlanır.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::{Form, Json};
use poise::serenity_prelude::{GuildId, UserId};
use serde::Deserialize;
use tracing::{info, warn};

use super::auth::{self, CsrfForm, Session};
use super::can_manage;
use crate::logbuffer;
use crate::setup_report::{self, State as FeatureState, Target};
use crate::web::{escape, WebState};

pub struct Page<'a> {
    pub title: &'a str,
    pub body: String,
}

/// Sunucu sayfalarında yan menüde eklenti listesi de gösterilir.
pub struct GuildNav<'a> {
    pub id: GuildId,
    pub name: &'a str,
    /// Açık olan eklentinin adresi; sunucu ana sayfasında boş.
    pub active: &'a str,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Nav {
    Home,
    Logs,
    System,
    Look,
}

const CSS: &str = concat!(include_str!("tokens.css"), include_str!("panel.css"));

fn document(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"tr\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"robots\" content=\"noindex\">\
         <title>{} · AxBot Panel</title><link rel=\"stylesheet\" href=\"/panel/pico.css\"><style>{CSS}</style><script src=\"/panel/theme.js\"></script><script src=\"/panel/shell.js\" defer></script></head><body>{body}</body></html>",
        escape(title)
    )
}

/// Giriş gerektirmeyen geniş sayfalar (herkese açık sıralama).
pub fn layout_public(title: &str, body: &str) -> String {
    document(
        title,
        &format!("<main style=\"margin:0 auto\"><div class=\"brand\" style=\"margin-left:0\">AX<span>BOT</span></div>{body}</main>"),
    )
}

/// Oturumsuz sayfalar (giriş, hata): ortada tek kart.
pub fn layout_bare(page: Page<'_>) -> String {
    document(
        page.title,
        &format!("<div class=\"center\"><div class=\"box\"><div class=\"brand\">AX<span>BOT</span> PANEL</div><h1>{}</h1>{}</div></div>", escape(page.title), page.body),
    )
}

pub async fn layout(state: &WebState, session: &Session, nav: Nav, guild: Option<GuildNav<'_>>, page: Page<'_>) -> String {
    let (name, avatar) = match state.http.get_user(session.user).await {
        Ok(u) => (u.global_name.clone().unwrap_or_else(|| u.name.clone()), u.face()),
        Err(_) => ("Kullanıcı".to_owned(), String::new()),
    };
    let owner = state.panel.is_owner(session.user);
    let l = session.lang;
    let t_overview = crate::i18n::t(l, "panel.overview", &[]);
    let t_logs = crate::i18n::t(l, "panel.logs", &[]);
    let t_system = crate::i18n::t(l, "panel.system", &[]);
    let t_plugins = crate::i18n::t(l, "panel.plugins", &[]);
    let t_wizard = crate::i18n::t(l, "panel.wizard", &[]);
    let t_stats = crate::i18n::t(l, "panel.stats", &[]);
    let t_transcripts = crate::i18n::t(l, "panel.transcripts", &[]);
    let t_recordings = crate::i18n::t(l, "panel.recordings", &[]);
    let t_templates = crate::i18n::t(l, "panel.templates", &[]);
    let t_health = crate::i18n::t(l, "panel.health", &[]);
    let t_logout = crate::i18n::t(l, "panel.logout", &[]);
    let tr = |key: &str| crate::i18n::t(l, key, &[]);
    let t_general = tr("panel.general");
    let t_board = tr("panel.leaderboard");
    let ic = super::icons::icon;
    let t_connecting = crate::i18n::t(l, "panel.connecting", &[]);

    // Tek kenar çubuğu: marka → sunucu seçici → arama → genel sayfalar → katlanır modül alanları → görünüm / sahip sayfaları.
    // `keys`: Ctrl+K paletinin de aradığı görünmeyen anahtar kelimeler (modül açıklaması, komutlar).
    let row = |href: String, label: &str, on: bool, off: bool, keys: &str| {
        format!(
            "<a class=\"li{}\" href=\"{href}\"{}{}>{}{}</a>",
            if on { " on" } else { "" },
            if on { " aria-current=\"page\"" } else { "" },
            if keys.is_empty() { String::new() } else { format!(" data-k=\"{}\"", escape(keys)) },
            label,
            if off { format!("<span class=\"dot off\" title=\"{}\"></span>", escape(&tr("panel.commands_off"))) } else { String::new() }
        )
    };
    let mut list = String::new();
    if guild.is_none() {
        list.push_str(&row("/panel".to_owned(), &format!("{}{}", ic("house"), escape(&t_overview)), nav == Nav::Home, false, ""));
    }
    if let Some(guild) = &guild {
        let modules = crate::commands::modules_of(&state.db, &state.settings, guild.id).await;
        let general = [
            ("", "blocks", t_plugins.as_str()),
            ("kurulum", "wand-sparkles", t_wizard.as_str()),
            ("siralama", "trophy", t_board.as_str()),
            ("istatistik", "chart-column", t_stats.as_str()),
            ("transkriptler", "file-text", t_transcripts.as_str()),
            ("ses-kayitlari", "mic", t_recordings.as_str()),
            ("sablonlar", "layout-template", t_templates.as_str()),
            ("saglik", "heart-pulse", t_health.as_str()),
        ];
        let _ = write!(list, "<div class=\"sgrp-flat\" aria-label=\"{}\">", escape(&t_general));
        for (path, icon, label) in general {
            let href = if path.is_empty() { format!("/panel/sunucu/{}", guild.id) } else { format!("/panel/sunucu/{}/{path}", guild.id) };
            list.push_str(&row(href, &format!("{}{}", ic(icon), escape(label)), guild.active == path, false, ""));
        }
        list.push_str("</div>");
        // Alanlar katlanır başlıklar; açık/kapalı durumu tarayıcıda saklanır (`shell.js`), JS yokken hepsi açık.
        for (key, _, name) in crate::modules::AREAS {
            let _ = write!(
                list,
                "<details class=\"sgrp\" data-area=\"{key}\" open><summary class=\"lt\">{}<span>{}</span>{}</summary>",
                ic(super::icons::area(key)),
                escape(&area_name(l, key, name)),
                ic("chevron-down")
            );
            for plugin in super::plugins::PLUGINS.iter().filter(|p| p.group == *key) {
                let label = format!("{}{}", ic(super::icons::module(plugin.slug)), escape(&module_name(l, plugin)));
                list.push_str(&row(
                    format!("/panel/sunucu/{}/eklenti/{}", guild.id, plugin.slug),
                    &label,
                    guild.active == plugin.slug,
                    modules.is_disabled(plugin.slug),
                    &format!("{} /{}", plugin.about, plugin.commands.join(" /")),
                ));
            }
            list.push_str("</details>");
        }
    }
    list.push_str("<div class=\"sgrp-flat sfoot\">");
    list.push_str(&row("/panel/gorunum".to_owned(), &format!("{}{}", ic("palette"), escape(&tr("panel.appearance"))), nav == Nav::Look, false, ""));
    if owner {
        list.push_str(&row("/panel/loglar".to_owned(), &format!("{}{}", ic("scroll-text"), escape(&t_logs)), nav == Nav::Logs, false, ""));
        list.push_str(&row("/panel/sistem".to_owned(), &format!("{}{}", ic("server"), escape(&t_system)), nav == Nav::System, false, ""));
    }
    list.push_str("</div>");

    // Sunucu seçici: sunucunun simgesi + adı; tıklayınca sunucu listesine döner.
    let switcher = guild.as_ref().map_or_else(String::new, |g| {
        let icon = state.cache.guild(g.id).and_then(|c| c.icon_url()).unwrap_or_default();
        let initial: String = g.name.chars().next().map(String::from).unwrap_or_default();
        format!(
            "<a class=\"gsel\" href=\"/panel\" title=\"{switch}\">{}<span>{}</span>{}</a>",
            if icon.is_empty() { format!("<i class=\"gav\">{}</i>", escape(&initial)) } else { format!("<img class=\"gav\" src=\"{}\" alt=\"\">", escape(&icon)) },
            escape(g.name),
            ic("chevrons-up-down"),
            switch = escape(&tr("panel.switch_server"))
        )
    });
    let side = format!(
        "<a class=\"sbrand\" href=\"/panel\">AX<span>BOT</span></a>{switcher}\
         <button type=\"button\" class=\"search\" data-palette>{}{}<kbd>Ctrl K</kbd></button><nav class=\"snav\">{list}</nav>",
        ic("search"),
        escape(&tr("panel.search"))
    );

    let lang_link = |code: &str, label: &str, on: bool| {
        format!("<a href=\"#\" data-lang=\"{code}\" class=\"{}\">{label}</a>", if on { "on" } else { "" })
    };
    let lang_switch = format!(
        "<div class=\"langs\">{}{}</div>",
        lang_link("tr", "Türkçe", l == crate::i18n::Lang::Tr),
        lang_link("en", "English", l == crate::i18n::Lang::En)
    );
    // Üst çubuk: arama, sunucu ayarları menüsü, profil.
    let settings_menu = guild.as_ref().map_or_else(String::new, |g| {
        format!(
            "<details class=\"menu\"><summary>{i_settings}{settings}</summary><div class=\"pop\">\
             <a href=\"/panel/sunucu/{id}/eklenti/bot\">{i_bot}{bot}</a><a href=\"/panel/sunucu/{id}/eklenti/ayarlar\">{i_key}{roles}</a>\
             <a href=\"/panel/sunucu/{id}/eklenti/yz\">{i_ai}{ai}</a></div></details>",
            id = g.id,
            i_settings = ic("settings"),
            i_bot = ic("bot"),
            i_key = ic("key-round"),
            i_ai = ic("sparkles"),
            settings = escape(&tr("panel.settings")),
            bot = escape(&tr("panel.bot_profile")),
            roles = escape(&tr("panel.panel_roles")),
            ai = escape(&tr("panel.ai")),
        )
    });
    let profile = format!(
        "<details class=\"menu\"><summary class=\"me\">{}<span>{}</span></summary><div class=\"pop right\">\
         <small>{} · <span id=\"ws-live-badge\" style=\"color:var(--warn);font-weight:bold;\">○ {}</span></small>{lang_switch}\
         <form method=\"post\" action=\"/panel/cikis\"><input type=\"hidden\" name=\"csrf\" value=\"{}\"><button class=\"ghost\" style=\"width:100%\">{}</button></form>\
         </div></details>",
        if avatar.is_empty() { String::new() } else { format!("<img src=\"{}\" alt=\"\">", escape(&avatar)) },
        escape(&name),
        escape(&tr(if owner { "panel.owner" } else { "panel.manager" })),
        escape(&t_connecting),
        escape(&session.csrf),
        escape(&t_logout),
    );
    let bell = super::notices::bell(state, session.user, guild.as_ref().map(|g| g.id)).await;
    // Üst çubuk artık yalnızca sağda araçlar; dar ekranda kenar çubuğunu açan düğme solda.
    let top = format!(
        "<header class=\"top\"><button type=\"button\" class=\"mtoggle ghost\" data-side aria-label=\"{menu}\" aria-expanded=\"false\">{}</button>\
         <span class=\"rfill\"></span><span class=\"dirty\" data-dirty hidden></span>{bell}{settings_menu}{profile}</header>",
        ic("menu"),
        menu = escape(&tr("panel.menu"))
    );
    let html = document(
        page.title,
        &format!(
            "<a class=\"skip\" href=\"#icerik\">İçeriğe geç</a><div class=\"shell\"><aside class=\"side\" aria-label=\"Panel menüsü\">{side}</aside><div class=\"content\">{top}<main id=\"icerik\" tabindex=\"-1\">{}</main></div></div>",
            page.body
        ),
    );
    if l == crate::i18n::Lang::En {
        super::translate::page(&html.replacen("<html lang=\"tr\">", "<html lang=\"en\">", 1))
    } else {
        html
    }
}

/// Alan adı oturum dilinde (Türkçe ad `AREAS`'ta, İngilizcesi sözlükte).
fn area_name(l: crate::i18n::Lang, key: &str, turkish: &str) -> String {
    if l == crate::i18n::Lang::En { crate::i18n::t(l, &format!("area.{key}"), &[]) } else { turkish.to_owned() }
}

/// Modül adı oturum dilinde.
pub fn module_name(l: crate::i18n::Lang, module: &crate::modules::Module) -> String {
    if l == crate::i18n::Lang::En { crate::i18n::t(l, &format!("modules.{}", module.slug), &[]) } else { module.name.to_owned() }
}

pub fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Html(layout_bare(Page { title: "Yetkin yok", body: "<p class=\"lead\">Bu sayfayı görme yetkin yok.</p><p><a href=\"/panel\">← Panele dön</a></p>".to_owned() })))
        .into_response()
}

fn human_duration(d: Duration) -> String {
    let s = d.as_secs();
    let (days, hours, mins) = (s / 86_400, (s % 86_400) / 3600, (s % 3600) / 60);
    match (days, hours) {
        (0, 0) => format!("{mins} dk"),
        (0, h) => format!("{h} sa {mins} dk"),
        (d, h) => format!("{d} gün {h} sa"),
    }
}

/// Türkiye saatiyle (UTC+3) tarih.
fn turkish_time(unix: i64) -> String {
    let offset = chrono::FixedOffset::east_opt(3 * 3600);
    match (chrono::DateTime::from_timestamp(unix, 0), offset) {
        (Some(t), Some(o)) => t.with_timezone(&o).format("%d.%m.%Y %H:%M").to_string(),
        _ => "?".to_owned(),
    }
}

pub fn build_time() -> String {
    turkish_time(env!("AXBOT_BUILD_UNIX").parse().unwrap_or(0))
}

fn card(key: &str, value: &str) -> String {
    format!("<div class=\"card\"><div class=\"k\">{}</div><div class=\"v\">{value}</div></div>", escape(key))
}

async fn status_cards(state: &WebState) -> String {
    let (online, latency) = match state.panel.shards.get() {
        Some(manager) => {
            let runners = manager.runners.lock().await;
            let online = !runners.is_empty() && runners.values().all(|r| r.stage == poise::serenity_prelude::ConnectionStage::Connected);
            let latency = runners.values().filter_map(|r| r.latency).max();
            (online, latency)
        }
        None => (false, None),
    };
    let guilds = state.cache.guilds();
    let members: u64 = guilds.iter().filter_map(|g| state.cache.guild(*g).map(|g| g.member_count)).sum();

    let started = Instant::now();
    let db_ok = sqlx::query("SELECT 1").execute(&state.db).await.is_ok();
    let db_ms = started.elapsed().as_millis();
    let started = Instant::now();
    let mut conn = state.redis.clone();
    let redis_ok = redis::cmd("PING").query_async::<String>(&mut conn).await.is_ok();
    let redis_ms = started.elapsed().as_millis();

    let memory = memory_stats::memory_stats().map_or_else(|| "?".to_owned(), |m| format!("{} MB", m.physical_mem / 1_048_576));
    let (warns, errors) = logbuffer::counts();
    let health = |ok: bool, ms: u128| if ok { format!("{ms} ms") } else { "<span class=\"badge b-err\">KAPALI</span>".to_owned() };

    let mut out = String::from("<div class=\"cards\">");
    out.push_str(&card(
        "Durum",
        if online { "<span class=\"badge b-ok\">ÇEVRİMİÇİ</span>" } else { "<span class=\"badge b-warn\">BAĞLANIYOR</span>" },
    ));
    out.push_str(&card("Sunucular", &guilds.len().to_string()));
    out.push_str(&card("Toplam üye", &members.to_string()));
    out.push_str(&card("Çalışma süresi", &human_duration(state.panel.started_at.elapsed())));
    out.push_str(&card("Discord gecikmesi", &latency.map_or_else(|| "?".to_owned(), |l| format!("{} ms", l.as_millis()))));
    out.push_str(&card("Bellek", &memory));
    out.push_str(&card("PostgreSQL", &health(db_ok, db_ms)));
    out.push_str(&card("Redis", &health(redis_ok, redis_ms)));
    out.push_str(&card("Ses bağlantıları", &state.panel.songbird.iter().count().to_string()));
    out.push_str(&card(
        "Uyarı / hata",
        &format!(
            "<a href=\"/panel/loglar\"><span class=\"badge {}\">{warns}</span> <span class=\"badge {}\">{errors}</span></a>",
            if warns > 0 { "b-warn" } else { "b-off" },
            if errors > 0 { "b-err" } else { "b-off" }
        ),
    ));
    out.push_str("</div>");
    out
}

struct GuildCard {
    id: GuildId,
    name: String,
    icon: Option<String>,
    members: u64,
}

async fn manageable_guilds(state: &WebState, user: UserId) -> Vec<GuildCard> {
    let mut list = Vec::new();
    for gid in state.cache.guilds() {
        if !can_manage(state, user, gid).await {
            continue;
        }
        if let Some(g) = state.cache.guild(gid) {
            list.push(GuildCard { id: gid, name: g.name.clone(), icon: g.icon_url(), members: g.member_count });
        }
    }
    list.sort_by_key(|g| g.name.to_lowercase());
    list
}

fn guild_icon(name: &str, icon: Option<&str>) -> String {
    match icon {
        Some(url) => format!("<img src=\"{}\" alt=\"\">", escape(url)),
        None => format!("<div class=\"gicon\">{}</div>", escape(&name.chars().take(2).collect::<String>())),
    }
}

pub async fn home(State(state): State<WebState>, headers: HeaderMap) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let owner = state.panel.is_owner(session.user);
    let mut body = String::from("<h1>Genel bakış</h1>");
    if owner {
        let _ = write!(body, "<p class=\"sub\">Sürüm {} · derleme {}</p>", env!("CARGO_PKG_VERSION"), build_time());
        body.push_str(&status_cards(&state).await);
        body.push_str("<h2>Sunucular</h2>");
    } else {
        body.push_str("<p class=\"sub\">Yönetebildiğin sunucular</p>");
    }
    let guilds = manageable_guilds(&state, session.user).await;
    if guilds.is_empty() {
        body.push_str("<div class=\"box\">Botun bulunduğu ve 'Sunucuyu Yönet' iznin olan bir sunucu yok.</div>");
    } else {
        body.push_str("<div class=\"guilds\">");
        for g in &guilds {
            let _ = write!(
                body,
                "<a class=\"guild\" href=\"/panel/sunucu/{}\">{}<div><b>{}</b><div class=\"note\">{} üye</div></div></a>",
                g.id,
                guild_icon(&g.name, g.icon.as_deref()),
                escape(&g.name),
                g.members
            );
        }
        body.push_str("</div>");
    }
    Html(layout(&state, &session, Nav::Home, None, Page { title: "Genel bakış", body }).await).into_response()
}

pub async fn guild(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !can_manage(&state, session.user, guild_id).await {
        return forbidden();
    }
    let report = match setup_report::build(&state.http, &state.cache, &state.db, &state.configs, guild_id).await {
        Ok(r) => r,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: sunucu raporu alınamadı");
            return (StatusCode::INTERNAL_SERVER_ERROR, Html(layout_bare(Page { title: "Bir sorun oluştu", body: "<p>Sunucu bilgisi alınamadı.</p>".to_owned() })))
                .into_response();
        }
    };

    // Kanal / rol adları önbellekten (await yok; önbellek kilidi hemen bırakılır).
    let rows: String = {
        let g = state.cache.guild(guild_id);
        report
            .features
            .iter()
            .map(|f| {
                let state_html = match &f.state {
                    FeatureState::On(Target::Channel(c)) => {
                        let name = g.as_ref().and_then(|g| g.channels.get(c).map(|c| c.name.clone())).unwrap_or_default();
                        format!("<span class=\"badge b-ok\">AÇIK</span> #{}", escape(&name))
                    }
                    FeatureState::On(Target::Role(r)) => {
                        let name = g.as_ref().and_then(|g| g.roles.get(r).map(|r| r.name.clone())).unwrap_or_default();
                        format!("<span class=\"badge b-ok\">AÇIK</span> @{}", escape(&name))
                    }
                    FeatureState::On(Target::Text(t)) => format!("<span class=\"badge b-ok\">AÇIK</span> {}", escape(t)),
                    FeatureState::Broken => "<span class=\"badge b-warn\">SİLİNMİŞ</span>".to_owned(),
                    FeatureState::Off => "<span class=\"badge b-off\">KAPALI</span>".to_owned(),
                };
                format!("<tr><td>{}</td><td>{state_html}</td><td><code>{}</code></td></tr>", escape(f.name), escape(f.command))
            })
            .collect()
    };

    let plugins = match state.configs.get(&state.db, guild_id).await {
        Ok(cfg) => {
            let modules = crate::commands::modules_of(&state.db, &state.settings, guild_id).await;
            super::plugins::cards(guild_id, &cfg, super::plugins::Extra::load(&state, guild_id).await, &modules, &session.csrf)
        }
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: sunucu ayarları okunamadı");
            String::new()
        }
    };
    let perms = if report.missing.is_empty() {
        "<div class=\"box\">✅ Botun tüm gerekli izinleri var.</div>".to_owned()
    } else {
        format!(
            "<div class=\"box err\">❌ Eksik izinler: <b>{}</b><br><span class=\"note\">Sunucu Ayarları → Roller → botun rolü → izinleri aç.</span></div>",
            escape(&crate::error::permission_names(report.missing))
        )
    };
    let role = if report.role_on_top {
        "<div class=\"box\">✅ Botun rolü en üstte.</div>"
    } else {
        "<div class=\"box warn\">⚠️ Botun rolü en üstte değil: altındaki rolleri veremez, o rollerdeki üyeleri susturamaz/atamaz. \
         Sunucu Ayarları → Roller → botun rolünü en üste sürükle.</div>"
    };
    let body = format!(
        "<p><a href=\"/panel\">← Sunucular</a></p>\
         <div class=\"ghead\">{icon}<div><h1>{name}</h1>\
         <div class=\"sub\" style=\"margin:0\">{members} üye · <a href=\"https://discord.com/channels/{id}\" target=\"_blank\" rel=\"noopener\">Discord'da aç</a></div></div></div>\
         <h2 class=\"phead\">Modüller</h2><div class=\"ptools\">{tabs}\
         <input type=\"search\" id=\"pfilter\" class=\"psearch\" placeholder=\"🔎 Eklenti ara…\" autocomplete=\"off\"></div>\
         {plugins}<script src=\"/panel/panel.js\"></script><h2>Bot izinleri</h2>{perms}<div style=\"height:10px\"></div>{role}\
         <h2>Tüm özelliklerin durumu</h2><table><tr><th>Özellik</th><th>Durum</th><th>Discord'dan açmak / değiştirmek için</th></tr>{rows}</table>",
        icon = guild_icon(&report.guild_name, report.icon_url.as_deref()),
        tabs = super::plugins::category_tabs(),
        name = escape(&report.guild_name),
        members = report.member_count,
        id = guild_id,
    );
    let nav = GuildNav { id: guild_id, name: &report.guild_name, active: "" };
    Html(layout(&state, &session, Nav::Home, Some(nav), Page { title: &report.guild_name, body }).await).into_response()
}

pub async fn logs(State(state): State<WebState>, headers: HeaderMap) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    if !state.panel.is_owner(session.user) {
        return forbidden();
    }
    let body = "<h1>Loglar</h1><p class=\"sub\">Canlı: yeni satırlar 2 saniyede bir eklenir (bot açıldığından beri son 1000 satır).</p>\
                <div class=\"toolbar\"><label><input type=\"checkbox\" id=\"onlywarn\"> Sadece uyarı ve hatalar</label>\
                <label><input type=\"checkbox\" id=\"follow\" checked> Otomatik kaydır</label></div>\
                <pre id=\"log\"></pre><script src=\"/panel/panel.js\"></script>"
        .to_owned();
    Html(layout(&state, &session, Nav::Logs, None, Page { title: "Loglar", body }).await).into_response()
}

#[derive(Deserialize)]
pub struct LogQuery {
    after: Option<u64>,
    uyari: Option<u8>,
}

pub async fn logs_api(State(state): State<WebState>, headers: HeaderMap, Query(q): Query<LogQuery>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !state.panel.is_owner(session.user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(logbuffer::recent(q.after.unwrap_or(0), 400, q.uyari == Some(1))).into_response()
}

#[derive(Deserialize)]
pub struct SystemQuery {
    durum: Option<String>,
}

pub async fn system(State(state): State<WebState>, headers: HeaderMap, Query(query): Query<SystemQuery>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    if !state.panel.is_owner(session.user) {
        return forbidden();
    }
    let timings = timings_tables(&state.redis).await;
    let url = state.panel.public_url.get().unwrap_or_else(|| "—".to_owned());
    let invite = crate::commands::invite_url(state.cache.current_user().id);
    let restart = if state.panel.restartable {
        format!(
            "<form method=\"post\" action=\"/panel/sistem/yeniden-baslat\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">\
             <button class=\"danger\">Botu yeniden başlat</button></form>\
             <p class=\"note\">Bot ~20 saniye çevrimdışı olur, sonra kendiliğinden açılır. Çalan müzik durur.</p>",
            escape(&session.csrf)
        )
    } else {
        "<p class=\"note\">Bot bekçisiz çalışıyor; panelden yeniden başlatılamaz.\
         <code>Botu Durdur.cmd</code> → <code>Botu Başlat.cmd</code> ile aç (bekçiyle açılır).</p>"
            .to_owned()
    };
    let presence = super::botpage::presence_form(&state, &session.csrf, query.durum.as_deref()).await;
    let body = format!(
        "<h1>Sistem</h1><p class=\"sub\">Sürüm, yeniden başlatma ve güncelleme</p>\
         <table><tr><th style=\"width:220px\">Sürüm</th><td>{version}</td></tr>\
         <tr><th>Derleme</th><td>{build}</td></tr>\
         <tr><th>Çalıştığı yer</th><td>{place}</td></tr>\
         <tr><th>Panel adresi</th><td><code>{url}</code></td></tr>\
         <tr><th>Yapay zekâ</th><td>{ai}</td></tr>\
         <tr><th>Üye olayları (intent)</th><td>{intent}</td></tr>\
         <tr><th>Discord ile giriş</th><td>{oauth}</td></tr>\
         <tr><th>Botu sunucuya ekle</th><td><a href=\"{invite}\" target=\"_blank\" rel=\"noopener\">Davet bağlantısı</a></td></tr></table>\
         <h2>Süreler</h2><div class=\"box\">{timings}</div>\
         <h2>Bot durumu</h2><div class=\"box\">{presence}</div>\
         <h2>Yeniden başlat</h2><div class=\"box\">{restart}</div>\
         <h2>Güncelleme</h2><div class=\"box\">1. Bilgisayarında <code>Sunucu Güncellemesi Hazırla.cmd</code>'ye çift tıkla → \
         <code>dist\\AxBot-guncelleme.tar.gz</code> oluşur.<br>2. Dosyayı arkadaşına gönder.<br>\
         3. Arkadaşın sunucuda: <code>tar -xzf AxBot-guncelleme.tar.gz &amp;&amp; cd AxBot-sunucu &amp;&amp; sudo bash kur.sh</code><br>\
         Veriler korunur; güncelleme sonrası bu sayfadaki <b>Derleme</b> tarihi değişir.</div>",
        version = env!("CARGO_PKG_VERSION"),
        build = build_time(),
        place = if state.panel.in_docker { "Sunucu (Docker)" } else { "Bu bilgisayar (Windows)" },
        url = escape(&url),
        ai = escape(&state.panel.ai.as_deref().unwrap_or("kapalı").replace('`', "")),
        intent = if state.panel.members_intent { "açık" } else { "kapalı" },
        oauth = format_args!(
            "{} · Developer Portal → OAuth2 → Redirects'e eklenecek adres: <code>{}</code>",
            if auth::oauth_enabled() { "açık" } else { "kapalı (<code>.env</code>: <code>DISCORD_CLIENT_SECRET</code>)" },
            escape(&auth::oauth_redirect_uri(&state))
        ),
        invite = escape(&invite),
    );
    Html(layout(&state, &session, Nav::System, None, Page { title: "Sistem", body }).await).into_response()
}

/// Son 7 günün süreleri: ilk cevaplar, komutların tamamı, `/çal` adımları ve panel sayfaları.
async fn timings_tables(redis: &redis::aio::ConnectionManager) -> String {
    use crate::timings::Kind;
    let week = match crate::timings::Week::load(redis).await {
        Ok(week) => week,
        Err(e) => {
            tracing::warn!(error = %e, "Süre ölçümleri okunamadı");
            return "<p class=\"note\">Süreler şu an okunamadı.</p>".to_owned();
        }
    };
    let mut out = String::new();
    for (kind, title) in [
        (Kind::FirstReply, "İlk cevap (komut ve düğmeler)"),
        (Kind::Play, "Şarkı çalma adımları"),
        (Kind::Command, "Komutun tamamı"),
        (Kind::Web, "Panel sayfaları"),
    ] {
        let rows = week.rows(kind);
        if rows.is_empty() {
            continue;
        }
        let _ = write!(
            out,
            "<h3>{title}</h3><div class=\"overflow-auto\"><table><tr><th>Ad</th><th>Kullanım</th><th>Tipik</th><th>En yavaş %5</th><th>Hedef</th></tr>"
        );
        for row in rows {
            let target = kind.target(&row.name);
            let _ = write!(
                out,
                "<tr{}><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                if target.is_some_and(|t| row.over(t)) { " class=\"over\"" } else { "" },
                escape(&row.name),
                row.count,
                upper_ms(row.p50),
                upper_ms(row.p95),
                target.map_or_else(|| "—".to_owned(), |t| format!("{t} ms")),
            );
        }
        out.push_str("</table></div>");
    }
    if out.is_empty() {
        return "<p class=\"note\">Son 7 günde ölçüm yok.</p>".to_owned();
    }
    out.push_str(
        "<p class=\"note\">Son 7 gün. Süreler üst sınırdır: ≤ 300 ms, ölçümün 250 ile 300 ms arasında olduğunu gösterir. \
         Hedefi aşan satırlar kırmızıdır. Oyunlar ve anketler oyuncu beklediği için komutun tamamında sayılmaz.</p>",
    );
    out
}

fn upper_ms(bound: Option<u32>) -> String {
    bound.map_or_else(|| "&gt; 10 sn".to_owned(), |ms| format!("≤ {ms} ms"))
}

pub async fn restart(State(state): State<WebState>, headers: HeaderMap, Form(form): Form<CsrfForm>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    if !state.panel.is_owner(session.user) || form.csrf != session.csrf || !state.panel.restartable {
        return forbidden();
    }
    let Some(manager) = state.panel.shards.get().cloned() else {
        return forbidden();
    };
    info!(user = %session.user, "Panelden yeniden başlatma istendi");
    // Cevap tarayıcıya ulaşsın diye kısa bir bekleme; kapanınca Docker botu yeniden açar.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        super::RESTART_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
        manager.shutdown_all().await;
    });
    Html(layout_bare(Page {
        title: "Yeniden başlatılıyor",
        body: "<p class=\"lead\">Bot kapanıp yeniden açılıyor. Bu sayfa 30 saniye sonra panele döner.</p>\
               <meta http-equiv=\"refresh\" content=\"30;url=/panel\">"
            .to_owned(),
    }))
    .into_response()
}

const SCRIPT: &str = r#"(() => {
  const filter = document.getElementById('pfilter');
  if (!filter) return;
  window.addEventListener('keydown', (e) => {
    if ((e.key === '/' || (e.ctrlKey && e.key === 'k')) && document.activeElement.tagName !== 'INPUT' && document.activeElement.tagName !== 'TEXTAREA') {
      e.preventDefault(); filter.focus();
    }
  });
  // Arama ve alan sekmesi birlikte süzer; seçili sekme adreste (#alan-x) kalır.
  let area = '';
  const apply = () => {
    const q = filter.value.trim().toLocaleLowerCase('tr');
    document.querySelectorAll('.pgsec').forEach(sec => {
      let any = false;
      sec.querySelectorAll('.pcard').forEach(card => {
        const show = !q || (card.dataset.ara || '').includes(q);
        card.style.display = show ? '' : 'none';
        any = any || show;
      });
      sec.style.display = any && (!area || sec.dataset.alan === area) ? '' : 'none';
    });
  };
  const tabs = document.querySelectorAll('.ctab');
  const pick = (key) => {
    area = key;
    tabs.forEach(t => { const on = t.dataset.alan === key; t.classList.toggle('on', on); if (on) t.setAttribute('aria-current', 'true'); else t.removeAttribute('aria-current'); });
    apply();
  };
  tabs.forEach(t => t.addEventListener('click', (e) => {
    e.preventDefault();
    pick(t.dataset.alan);
    history.replaceState(null, '', t.dataset.alan ? '#alan-' + t.dataset.alan : location.pathname + location.search);
  }));
  const start = location.hash.startsWith('#alan-') ? location.hash.slice(6) : '';
  if (start && document.querySelector('.pgsec[data-alan="' + start + '"]')) pick(start);
  filter.addEventListener('input', apply);
})();
(() => {
  document.querySelectorAll('.tpl').forEach(button => button.addEventListener('click', () => {
    let fields;
    try { fields = JSON.parse(button.dataset.doldur); } catch (e) { return; }
    let first = null;
    for (const [name, value] of Object.entries(fields)) {
      document.querySelectorAll('[name="' + name + '"]').forEach(el => {
        if (el.type === 'checkbox') el.checked = value === '1'; else el.value = value;
        first = first || el;
      });
    }
    if (first) first.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }));
})();
(() => {
  const box = document.getElementById('log');
  if (!box) return;
  const onlyWarn = document.getElementById('onlywarn');
  const follow = document.getElementById('follow');
  let after = 0, busy = false;
  async function tick() {
    if (busy) return; busy = true;
    try {
      const r = await fetch('/panel/api/loglar?after=' + after + '&uyari=' + (onlyWarn.checked ? 1 : 0), { credentials: 'same-origin' });
      if (r.ok) {
        const lines = await r.json();
        for (const l of lines) {
          after = Math.max(after, l.id);
          const row = document.createElement('div');
          row.className = 'l-' + l.level;
          const t = document.createElement('span'); t.className = 't'; t.textContent = l.time + ' ';
          row.appendChild(t);
          row.appendChild(document.createTextNode(l.level.padEnd(5) + ' ' + l.target + ': ' + l.text));
          box.appendChild(row);
        }
        while (box.childNodes.length > 1500) box.removeChild(box.firstChild);
        if (lines.length && follow.checked) box.scrollTop = box.scrollHeight;
      } else if (r.status === 401) { location.href = '/panel'; }
    } catch (e) {}
    busy = false;
  }
  onlyWarn.addEventListener('change', () => { box.textContent = ''; after = 0; tick(); });
  tick(); setInterval(tick, 2000);
})();
(() => {
  if (!location.pathname.startsWith('/panel')) return;
  let ws, timer;
  function connect() {
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    ws = new WebSocket(proto + '//' + location.host + '/panel/ws');
    ws.onopen = () => {
      const badge = document.getElementById('ws-live-badge');
      if (badge) { badge.textContent = '● Canlı'; badge.style.color = '#57f287'; }
    };
    ws.onmessage = (e) => {
      try {
        const ev = JSON.parse(e.data);
        if (window.onRealtimeEvent) window.onRealtimeEvent(ev);
        if (ev.type === 'track_change' && ev.data) {
          const trackEl = document.getElementById('now-track-title');
          if (trackEl) trackEl.textContent = ev.data.title;
        }
      } catch (err) {}
    };
    ws.onclose = () => {
      const badge = document.getElementById('ws-live-badge');
      if (badge) { badge.textContent = '○ Bağlanıyor'; badge.style.color = '#faa81a'; }
      clearTimeout(timer);
      timer = setTimeout(connect, 3000);
    };
  }
  connect();
})();"#;

pub async fn shell_script() -> Response {
    ([(header::CONTENT_TYPE, "application/javascript; charset=utf-8")], concat!(include_str!("discord.js"), "\n", include_str!("shell.js"))).into_response()
}

/// Pico CSS (v2.0.6, MIT): panelin temel öğe stilleri. Renkleri `tokens.css` panel temalarına bağlar.
pub async fn pico_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=86400")],
        include_str!("pico.min.css"),
    )
        .into_response()
}

pub async fn theme_script() -> Response {
    ([(header::CONTENT_TYPE, "application/javascript; charset=utf-8")], include_str!("theme.js")).into_response()
}

pub async fn script() -> Response {
    ([(header::CONTENT_TYPE, "application/javascript; charset=utf-8")], SCRIPT).into_response()
}

#[cfg(test)]
mod shell_tests {
    use crate::i18n::Lang;

    /// Her modülün ve alanın İngilizce adı sözlükte olmalı (yoksa anahtar görünür).
    #[test]
    fn every_module_and_area_has_an_english_name() {
        for m in crate::modules::MODULES {
            assert_ne!(super::module_name(Lang::En, m), format!("modules.{}", m.slug));
        }
        for (key, _, name) in crate::modules::AREAS {
            assert_ne!(super::area_name(Lang::En, key, name), format!("area.{key}"));
        }
    }
}
