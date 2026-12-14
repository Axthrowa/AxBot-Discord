//! Başarım sayfaları (G7.1): `/basarimlar/{sunucu}` (sunucunun başarım listesi: kademeler, nadirlik, en nadir
//! başarımlar, son kazananlar) ve `/basarimlar/{sunucu}/{üye}` (üyenin ilerlemesi). Herkese açık sayfalar yalnızca
//! ayarda açıldıysa görünür; aynı liste panelin başarım ayarlarında "Görünüm" sekmesinde her zaman vardır.
//! Rozet resmi `/basarimlar/{sunucu}/rozet/{anahtar}.png?k={kademe}` her zaman açıktır.
//! "Üyelerin %X'i açtı" oranları ve nadirlik günde bir hesaplanır (`achievements::unlock_counts`).

use std::collections::HashMap;
use std::fmt::Write as _;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::{GuildId, UserId};

use super::pages::layout_public;
use crate::achievements::{self, AchievementSettings, Definition, Rarity, Step, MEDALS};
use crate::db::snowflake;
use crate::web::{escape, WebState};

/// Sayfaların kendi biçimi (panelin ortak CSS'ine dokunmadan; panel sekmesi de kullanır).
const STYLE: &str = "<style>\
.mx-head{display:flex;gap:16px;align-items:center;margin:8px 0 18px}\
.mx-head img{width:64px;height:64px;border-radius:50%}\
.mx-head h1{margin:0;font-size:1.5rem}\
.mx-stats{display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:10px;margin:0 0 22px}\
.mx-stat{padding:12px 16px;border:1px solid var(--line,#2a2d31);border-radius:14px;background:var(--surface,rgba(255,255,255,.02))}\
.mx-stat b{display:block;font-size:1.35rem;font-variant-numeric:tabular-nums}.mx-stat small{color:var(--muted,#9aa0a6)}\
.mx-tools{display:flex;gap:10px;flex-wrap:wrap;margin:0 0 14px}.mx-tools input{flex:1;min-width:200px;margin:0}.mx-tools select{width:auto;margin:0}\
.mx-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(280px,1fr));grid-auto-rows:1fr;gap:14px;margin:0 0 22px}\
.mx-card{--tone:#5865f2;position:relative;display:flex;flex-direction:column;gap:12px;min-width:0;padding:16px;border-radius:16px;\
border:1px solid color-mix(in srgb,var(--tone) 40%,var(--line,#2a2d31));\
background:radial-gradient(120% 90% at 0% 0%,color-mix(in srgb,var(--tone) 24%,transparent),transparent 62%),\
linear-gradient(180deg,color-mix(in srgb,var(--tone) 7%,var(--surface,#16171b)),var(--surface,#16171b));\
box-shadow:inset 0 1px 0 rgba(255,255,255,.05),0 10px 28px -20px var(--tone);transition:transform .15s ease,box-shadow .15s ease}\
.mx-card:hover{transform:translateY(-2px);box-shadow:inset 0 1px 0 rgba(255,255,255,.06),0 16px 34px -18px var(--tone)}\
.mx-card[hidden]{display:none}\
.mx-card.locked{--tone:#6b7280}.mx-card.locked .mx-badge{filter:grayscale(1);opacity:.45}.mx-card.locked .mx-title b{opacity:.75}\
.mx-top{display:flex;gap:12px;align-items:center;min-width:0}\
.mx-badge{width:60px;height:60px;flex:none;filter:drop-shadow(0 4px 12px color-mix(in srgb,var(--tone) 55%,transparent))}\
.mx-title{flex:1;min-width:0}.mx-title b{display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden;font-size:1.02rem;line-height:1.25}\
.mx-title small{display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden;color:var(--muted,#9aa0a6);font-size:.8rem;margin-top:2px}\
.mx-chip{flex:none;align-self:flex-start;font-size:.64rem;font-weight:700;letter-spacing:.06em;text-transform:uppercase;padding:3px 9px;border-radius:99px;\
color:var(--rc);background:color-mix(in srgb,var(--rc) 15%,transparent);border:1px solid color-mix(in srgb,var(--rc) 45%,transparent)}\
.r-yaygin{--rc:#a3aab3}.r-nadir{--rc:#4aa3ff}.r-destansi{--rc:#b77dff}.r-efsanevi{--rc:#f5c542}\
.mx-tiers{display:grid;grid-template-columns:repeat(auto-fit,minmax(54px,1fr));gap:6px}\
.mx-tier{display:flex;flex-direction:column;align-items:center;gap:1px;padding:7px 4px;border-radius:10px;text-align:center;line-height:1.25;font-size:.74rem;\
background:color-mix(in srgb,var(--text,#fff) 4%,transparent);border:1px solid color-mix(in srgb,var(--text,#fff) 6%,transparent)}\
.mx-tier img{width:28px;height:28px;margin-bottom:2px}.mx-tier small{color:var(--muted,#9aa0a6);font-size:.68rem;font-variant-numeric:tabular-nums}\
.mx-tier.off img{filter:grayscale(1);opacity:.4}.mx-tier.off b{opacity:.55}\
.mx-tier.now{border-color:color-mix(in srgb,var(--tone) 55%,transparent)}\
.mx-foot{margin-top:auto}\
.mx-foot small{display:block;color:var(--muted,#9aa0a6);font-size:.78rem;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}\
.mx-bar{display:flex;gap:4px;height:8px;margin:0 0 6px}\
.mx-bar span{flex:1;border-radius:99px;background:color-mix(in srgb,var(--text,#fff) 9%,transparent);overflow:hidden}\
.mx-bar i{display:block;height:100%;border-radius:99px;background:linear-gradient(90deg,var(--tone),color-mix(in srgb,var(--tone) 55%,#fff))}\
.mx-rare{display:grid;grid-template-columns:repeat(auto-fill,minmax(230px,1fr));grid-auto-rows:1fr;gap:10px;margin:0 0 22px}\
.mx-rare>div{--tone:#f5c542;display:flex;gap:12px;align-items:center;min-width:0;padding:12px;border-radius:14px;\
border:1px solid color-mix(in srgb,var(--tone) 40%,var(--line,#2a2d31));background:radial-gradient(120% 120% at 0% 0%,color-mix(in srgb,var(--tone) 20%,transparent),transparent 65%)}\
.mx-rare img{width:46px;height:46px;flex:none}.mx-rare span{min-width:0}\
.mx-rare b{display:block;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.mx-rare small{color:var(--muted,#9aa0a6)}\
</style>";

/// `GET /basarimlar/ara.js`
pub async fn script() -> Response {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=3600")], include_str!("achievements.js")).into_response()
}

#[derive(serde::Deserialize)]
pub struct BadgeQuery {
    k: Option<usize>,
}

/// `GET /basarimlar/{guild}/rozet/{key}.png?k={kademe}`
pub async fn badge(State(state): State<WebState>, Path((guild, file)): Path<(u64, String)>, Query(query): Query<BadgeQuery>) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    let Some(key) = file.strip_suffix(".png") else { return not_found() };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)).filter(|g| state.cache.guild(*g).is_some()) else { return not_found() };
    let Ok(settings) = state.settings.get::<AchievementSettings>(&state.db, guild_id).await else { return not_found() };
    let Some(definition) = settings.definitions().into_iter().find(|d| d.key == key) else { return not_found() };
    let (shape, colour, label) = achievements::badge_look(&definition, query.k.unwrap_or(0).min(definition.tiers.len()));
    let picture = match definition.badge.image.as_str() {
        "" => None,
        url => crate::cards::fetch_image_cached(url).await,
    };
    let _permit = crate::cards::RENDER_SEMAPHORE.acquire().await.ok();
    match tokio::task::spawn_blocking(move || crate::cards::render_badge(&shape, colour, &label, picture.as_ref())).await {
        Ok(Ok(png)) => ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=3600")], png).into_response(),
        _ => not_found(),
    }
}

/// Bir başarım ve kademeleri (kayıt anahtarı, kazanan üye sayısı).
struct Entry {
    definition: Definition,
    steps: Vec<(Step, String, i64)>,
}

fn entries(settings: &AchievementSettings, counts: &HashMap<String, i64>) -> Vec<Entry> {
    settings
        .definitions()
        .into_iter()
        .map(|definition| {
            let steps = definition
                .steps()
                .into_iter()
                .map(|s| {
                    let key = definition.step_key(s.index);
                    let count = counts.get(&key).copied().unwrap_or(0);
                    (s, key, count)
                })
                .collect();
            Entry { definition, steps }
        })
        .collect()
}

/// Kademenin kısa adı: hazır başarımda Bronz/Gümüş/…, özelde kademe adı.
fn tier_name(definition: &Definition, step: &Step) -> String {
    if definition.medals() {
        MEDALS.get(step.index).map_or_else(|| step.name.clone(), |m| (*m).to_owned())
    } else {
        step.name.clone()
    }
}

fn badge_url(guild_id: GuildId, definition: &Definition, index: usize) -> String {
    format!("/basarimlar/{guild_id}/rozet/{}.png?k={index}", escape(&definition.key))
}

/// Binde oran (sıralama için).
fn per_mille(count: i64, members: u64) -> u64 {
    u64::try_from(count).unwrap_or(0).saturating_mul(1000) / members.max(1)
}

fn chip(rarity: Rarity) -> String {
    format!("<span class=\"mx-chip r-{}\">{}</span>", rarity.css(), rarity.name())
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn tools(with_progress: bool) -> String {
    format!(
        "<div class=\"mx-tools\"><input id=\"mx-q\" type=\"search\" placeholder=\"Başarım ara\" aria-label=\"Başarım ara\">\
         <select id=\"mx-sort\" aria-label=\"Sırala\"><option value=\"\">Varsayılan sıra</option>{}<option value=\"ad\">Ada göre</option>\
         <option value=\"nadir\">En nadir önce</option><option value=\"yaygin\">En yaygın önce</option></select></div>",
        if with_progress { "<option value=\"ilerleme\">İlerlemeye göre</option>" } else { "" }
    )
}

/// Sunucu listesindeki kart: rozet, ad, nadirlik; kademe kutuları (eşik, kazanan oranı); açan üye oranı.
/// Kartın rengi nadirliğe göre.
fn server_card(guild_id: GuildId, order: usize, entry: &Entry, members: u64) -> String {
    let d = &entry.definition;
    let first = entry.steps.first().map_or(0, |(_, _, c)| *c);
    let rarity = Rarity::of(first, members);
    let mut tiers = String::new();
    if entry.steps.len() > 1 {
        for (step, _, count) in &entry.steps {
            let _ = write!(
                tiers,
                "<div class=\"mx-tier\"><img src=\"{}\" alt=\"\" loading=\"lazy\"><b>{}</b><small>{}</small><small>%{}</small></div>",
                badge_url(guild_id, d, step.index),
                escape(&tier_name(d, step)),
                step.threshold,
                achievements::percent(*count, members),
            );
        }
        tiers = format!("<div class=\"mx-tiers\">{tiers}</div>");
    }
    let share = achievements::percent(first, members);
    let width = per_mille(first, members).min(1000) as f64 / 10.0;
    format!(
        "<article class=\"mx-card\" style=\"--tone:{}\" data-name=\"{}\" data-rate=\"{}\" data-order=\"{order}\">\
         <div class=\"mx-top\"><img class=\"mx-badge\" src=\"{}\" alt=\"\" loading=\"lazy\"><div class=\"mx-title\"><b>{}</b><small>{} {}</small></div>{}</div>\
         {tiers}<div class=\"mx-foot\"><div class=\"mx-bar\"><span><i style=\"width:{width}%\"></i></span></div><small>Üyelerin %{share}'i açtı</small></div></article>",
        hex(rarity.colour()),
        escape(&d.name.to_lowercase()),
        per_mille(first, members),
        badge_url(guild_id, d, 0),
        escape(&d.name),
        entry.steps.first().map_or(0, |(s, _, _)| s.threshold),
        d.kind.label(),
        chip(rarity),
    )
}

/// Sunucunun başarım listesi (panel sekmesi ve herkese açık sayfa ortak). `public`: üye adları sayfasına bağlanır.
pub async fn server_view(state: &WebState, guild_id: GuildId, settings: &AchievementSettings, members: u64, public: bool) -> String {
    let counts = achievements::unlock_counts(&state.db, &state.redis, guild_id).await;
    let all = entries(settings, &counts);
    let tier_total: usize = all.iter().map(|e| e.steps.len()).sum();
    let unlocked_total: i64 = all.iter().flat_map(|e| e.steps.iter().map(|(_, _, c)| *c)).sum();
    let overall = achievements::percent(unlocked_total, tier_total as u64 * members.max(1));

    let mut rare: Vec<(&Entry, &(Step, String, i64))> = all.iter().flat_map(|e| e.steps.iter().map(move |s| (e, s))).filter(|(_, s)| s.2 > 0).collect();
    rare.sort_by_key(|(_, s)| s.2);
    let mut rarest = String::new();
    for (entry, (step, _, count)) in rare.into_iter().take(4) {
        let rarity = Rarity::of(*count, members);
        let _ = write!(
            rarest,
            "<div style=\"--tone:{}\"><img src=\"{}\" alt=\"\" loading=\"lazy\"><span><b>{}</b><small>{} · üyelerin %{}'i</small></span></div>",
            hex(rarity.colour()),
            badge_url(guild_id, &entry.definition, step.index),
            escape(&entry.definition.title(step)),
            rarity.name(),
            achievements::percent(*count, members)
        );
    }

    let recent: Vec<(i64, String)> = match snowflake(guild_id.get()) {
        Ok(id) => sqlx::query_as("SELECT user_id, key FROM member_achievements WHERE guild_id = $1 ORDER BY unlocked_at DESC LIMIT 10")
            .bind(id)
            .fetch_all(&state.db)
            .await
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let mut latest = String::new();
    for (user, key) in recent {
        let Some((entry, step)) = all.iter().find_map(|e| e.steps.iter().find(|s| s.1 == key).map(|s| (e, &s.0))) else { continue };
        let Ok(user) = u64::try_from(user) else { continue };
        let who = escape(&member_name(state, guild_id, UserId::new(user)));
        let who = if public { format!("<a href=\"/basarimlar/{guild_id}/{user}\">{who}</a>") } else { who };
        let _ = write!(latest, "<li>{who} — {}</li>", escape(&entry.definition.title(step)));
    }

    let mut body = format!(
        "{STYLE}<div class=\"mx-stats\"><div class=\"mx-stat\"><b>%{overall}</b><small>Genel ilerleme</small></div>\
         <div class=\"mx-stat\"><b>{}</b><small>Başarım</small></div><div class=\"mx-stat\"><b>{tier_total}</b><small>Kademe</small></div>\
         <div class=\"mx-stat\"><b>{members}</b><small>Üye</small></div></div>",
        all.len()
    );
    if !rarest.is_empty() {
        let _ = write!(body, "<h2>💎 En nadir başarımlar</h2><div class=\"mx-rare\">{rarest}</div>");
    }
    let cards: String = all.iter().enumerate().map(|(i, e)| server_card(guild_id, i, e, members)).collect();
    let _ = write!(
        body,
        "<h2>Bütün başarımlar</h2>{}<div class=\"mx-grid\">{cards}</div><script src=\"/basarimlar/ara.js\" defer></script>",
        tools(false)
    );
    if !latest.is_empty() {
        let _ = write!(body, "<h2>Son kazananlar</h2><ul>{latest}</ul>");
    }
    body.push_str("<p class=\"note\">Oranlar ve nadirlik günde bir güncellenir: %50+ Yaygın, %10-50 Nadir, %1-10 Destansı, %1 altı Efsanevi.</p>");
    body
}

/// Üyenin bir başarımdaki durumu.
struct Standing {
    /// Kazanılan kademe sayısı.
    earned: usize,
    /// Her kademenin doluluğu (0-1).
    fill: Vec<f64>,
    /// Sonraki kademe: (sıra, eşik).
    next: Option<(usize, u64)>,
}

/// Kazanılan kademeler kayıttan (sayaç sıfırlanmış olabilir), ara doluluk sayaçtan.
fn standing(entry: &Entry, have: u64, unlocked: &[String]) -> Standing {
    let earned = entry.steps.iter().take_while(|(_, key, _)| unlocked.contains(key)).count();
    let mut fill = Vec::with_capacity(entry.steps.len());
    let mut previous = 0;
    for (i, (step, _, _)) in entry.steps.iter().enumerate() {
        let part = if i < earned {
            1.0
        } else if i == earned && step.threshold > previous {
            (have.saturating_sub(previous) as f64 / (step.threshold - previous) as f64).clamp(0.0, 0.99)
        } else {
            0.0
        };
        fill.push(part);
        previous = step.threshold;
    }
    let next = entry.steps.get(earned).map(|(s, _, _)| (s.index, s.threshold));
    Standing { earned, fill, next }
}

/// Üye sayfasındaki kart: kazanılan en yüksek kademenin rozeti ve rengi; kilitliyse gri.
fn member_card(guild_id: GuildId, order: usize, entry: &Entry, standing: &Standing, have: u64, members: u64) -> String {
    let d = &entry.definition;
    let shown = standing.earned.saturating_sub(1);
    let count = entry.steps.get(shown).map_or(0, |(_, _, c)| *c);
    let segments: String = standing.fill.iter().map(|f| format!("<span><i style=\"width:{:.0}%\"></i></span>", f * 100.0)).collect();
    let status = match standing.next.and_then(|(i, threshold)| entry.steps.get(i).map(|(s, _, _)| (s, threshold))) {
        Some((step, threshold)) if entry.steps.len() > 1 => format!("Sonraki: {} — {} / {threshold}", escape(&tier_name(d, step)), have.min(threshold)),
        Some((_, threshold)) => format!("{} / {threshold} {}", have.min(threshold), d.kind.label()),
        None => "✅ Tamamlandı".to_owned(),
    };
    let reached = match standing.earned {
        0 => String::new(),
        n => entry.steps.get(n - 1).map_or_else(String::new, |(s, _, _)| format!(" · {}", escape(&tier_name(d, s)))),
    };
    let mut tiers = String::new();
    if entry.steps.len() > 1 {
        for (i, (step, _, _)) in entry.steps.iter().enumerate() {
            let class = if i < standing.earned { "" } else if i == standing.earned { " off now" } else { " off" };
            let _ = write!(
                tiers,
                "<div class=\"mx-tier{class}\"><img src=\"{}\" alt=\"\" loading=\"lazy\"><b>{}</b><small>{}</small></div>",
                badge_url(guild_id, d, step.index),
                escape(&tier_name(d, step)),
                step.threshold,
            );
        }
        tiers = format!("<div class=\"mx-tiers\">{tiers}</div>");
    }
    let progress: f64 = standing.fill.iter().sum::<f64>() / standing.fill.len().max(1) as f64;
    // Kazanılmışsa kademenin rengi (bronz, gümüş…); kilitliyse CSS gri yapar.
    let tone = if standing.earned == 0 { String::new() } else { format!(" style=\"--tone:{}\"", hex(achievements::badge_look(d, shown).1)) };
    format!(
        "<article class=\"mx-card{}\"{tone} data-name=\"{}\" data-rate=\"{}\" data-progress=\"{progress:.3}\" data-order=\"{order}\">\
         <div class=\"mx-top\"><img class=\"mx-badge\" src=\"{}\" alt=\"\" loading=\"lazy\"><div class=\"mx-title\"><b>{}{reached}</b><small>{} {}</small></div>{}</div>\
         {tiers}<div class=\"mx-foot\"><div class=\"mx-bar\">{segments}</div><small>{status}</small></div></article>",
        if standing.earned == 0 { " locked" } else { "" },
        escape(&d.name.to_lowercase()),
        per_mille(count, members),
        badge_url(guild_id, d, shown),
        escape(&d.name),
        entry.steps.first().map_or(0, |(s, _, _)| s.threshold),
        d.kind.label(),
        chip(Rarity::of(count, members)),
    )
}

/// Sayfa açık mı; açıksa ayarlar, sunucu adı, simgesi ve üye sayısı.
async fn open(state: &WebState, guild: u64) -> Option<(GuildId, AchievementSettings, String, Option<String>, u64)> {
    let guild_id = (guild != 0).then(|| GuildId::new(guild))?;
    let (name, icon, members) = state.cache.guild(guild_id).map(|g| (g.name.clone(), g.icon_url(), g.member_count))?;
    let settings = state.settings.get::<AchievementSettings>(&state.db, guild_id).await.ok()?;
    (settings.enabled && settings.public_page).then(|| (guild_id, (*settings).clone(), name, icon, members))
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Html(layout_public("Başarımlar bulunamadı", "<div class=\"box\">Bu sunucunun başarım sayfası herkese açık değil.</div>"))).into_response()
}

fn head(guild_id: GuildId, title: &str, image: Option<&str>, sub: &str) -> String {
    let image = image.map_or_else(String::new, |url| format!("<img src=\"{}\" alt=\"\">", escape(url)));
    format!(
        "<div class=\"mx-head\">{image}<div><h1>{}</h1><div class=\"sub\" style=\"margin:0\">{sub} · <a href=\"/basarimlar/{guild_id}\">Başarım listesi</a></div></div></div>",
        escape(title)
    )
}

/// `GET /basarimlar/{guild}`
pub async fn page(State(state): State<WebState>, Path(guild): Path<u64>) -> Response {
    let Some((guild_id, settings, name, icon, members)) = open(&state, guild).await else { return not_found() };
    let body = head(guild_id, &name, icon.as_deref(), "Başarımlar") + &server_view(&state, guild_id, &settings, members, true).await;
    Html(layout_public(&format!("{name} başarımları"), &body)).into_response()
}

fn member_name(state: &WebState, guild_id: GuildId, user: UserId) -> String {
    state
        .cache
        .guild(guild_id)
        .and_then(|g| g.members.get(&user).map(|m| m.display_name().to_owned()))
        .or_else(|| state.cache.user(user).map(|u| u.global_name.clone().unwrap_or_else(|| u.name.clone())))
        .unwrap_or_else(|| format!("Üye {}", user.get() % 10_000))
}

/// `GET /basarimlar/{guild}/{user}`
pub async fn member(State(state): State<WebState>, Path((guild, user)): Path<(u64, u64)>) -> Response {
    let Some((guild_id, settings, name, _, members)) = open(&state, guild).await else { return not_found() };
    let Some(user) = (user != 0).then(|| UserId::new(user)) else { return not_found() };
    let Ok((counters, unlocked)) = achievements::progress_with(&state.db, &state.redis, guild_id, user).await else { return not_found() };
    let counts = achievements::unlock_counts(&state.db, &state.redis, guild_id).await;
    let all = entries(&settings, &counts);

    let (mut cards, mut progress, mut earned, mut completed) = (String::new(), 0.0, 0, 0);
    let tier_total: usize = all.iter().map(|e| e.steps.len()).sum();
    for (i, entry) in all.iter().enumerate() {
        let have = counters.get(&entry.definition.kind).copied().unwrap_or(0);
        let standing = standing(entry, have, &unlocked);
        progress += standing.fill.iter().sum::<f64>() / standing.fill.len().max(1) as f64;
        earned += standing.earned;
        completed += usize::from(standing.next.is_none());
        cards.push_str(&member_card(guild_id, i, entry, &standing, have, members));
    }
    let percent = (progress * 100.0 / all.len().max(1) as f64).round();

    let who = member_name(&state, guild_id, user);
    let avatar = state.cache.guild(guild_id).and_then(|g| g.members.get(&user).map(|m| m.face())).or_else(|| state.cache.user(user).map(|u| u.face()));
    let mut body = head(guild_id, &who, avatar.as_deref(), &escape(&name));
    let _ = write!(
        body,
        "{STYLE}<div class=\"mx-stats\"><div class=\"mx-stat\"><b>%{percent}</b><small>İlerleme</small></div>\
         <div class=\"mx-stat\"><b>{earned} / {tier_total}</b><small>Kazanılan kademe</small></div>\
         <div class=\"mx-stat\"><b>{completed} / {}</b><small>Tamamlanan başarım</small></div>\
         <div class=\"mx-stat\"><b>{}</b><small>Eksik kademe</small></div></div>\
         {}<div class=\"mx-grid\">{cards}</div><script src=\"/basarimlar/ara.js\" defer></script>",
        all.len(),
        tier_total - earned.min(tier_total),
        tools(true)
    );
    Html(layout_public(&format!("{who} · başarımlar"), &body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat() -> Entry {
        let settings = AchievementSettings::default();
        let counts: HashMap<String, i64> = [("msg_100".to_owned(), 50), ("msg_100:1".to_owned(), 2)].into_iter().collect();
        entries(&settings, &counts).into_iter().find(|e| e.definition.key == "msg_100").unwrap_or(Entry { definition: Definition::default(), steps: Vec::new() })
    }

    #[test]
    fn entries_group_tiers_with_counts() {
        let entry = chat();
        assert_eq!(entry.steps.len(), 4);
        assert_eq!(entry.steps.iter().map(|(_, _, c)| *c).collect::<Vec<_>>(), vec![50, 2, 0, 0]);
        assert_eq!(tier_name(&entry.definition, &entry.steps[1].0), "Gümüş");
        assert_eq!(per_mille(50, 100), 500);
        assert_eq!(per_mille(5, 0), 5000);
    }

    #[test]
    fn standing_counts_earned_tiers_and_partial_fill() {
        let entry = chat();
        // Bronz (100) kazanıldı, Gümüş (1000) yolunda: (550-100)/(1000-100) = %50.
        let s = standing(&entry, 550, &["msg_100".to_owned()]);
        assert_eq!(s.earned, 1);
        assert_eq!(s.next, Some((1, 1_000)));
        assert!((s.fill[1] - 0.5).abs() < 1e-9 && s.fill[0] == 1.0 && s.fill[2] == 0.0);
        // Sayaç sıfırlanmış ama kayıt duruyor: kazanılan kademe kayıttan.
        let s = standing(&entry, 0, &["msg_100".to_owned(), "msg_100:1".to_owned()]);
        assert_eq!(s.earned, 2);
        // Kayıt yok ama sayaç eşikte: bir sonraki kazanımda yazılacak, şimdilik %99.
        let s = standing(&entry, 100, &[]);
        assert_eq!((s.earned, s.fill[0]), (0, 0.99));
        let all: Vec<String> = entry.steps.iter().map(|(_, k, _)| k.clone()).collect();
        assert_eq!(standing(&entry, 0, &all).next, None);
    }
}

