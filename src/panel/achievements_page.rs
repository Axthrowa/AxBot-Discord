//! Herkese açık başarım sayfaları (G7.1): `/basarimlar/{sunucu}` (genel ilerleme, en nadir başarımlar, son
//! kazananlar) ve `/basarimlar/{sunucu}/{üye}` (tamamlanan / devam eden / başlanmamış). Yalnızca ayarda açıldıysa.
//! Rozet resmi `/basarimlar/{sunucu}/rozet/{anahtar}.png` her zaman açıktır (panel listesi de kullanır).
//! "Üyelerin %X'i açtı" oranları günde bir hesaplanıp Redis'te tutulur.

use std::collections::HashMap;
use std::fmt::Write as _;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::{GuildId, UserId};

use super::pages::layout_public;
use crate::achievements::{AchievementSettings, Definition, Kind, Step};
use crate::db::snowflake;
use crate::web::{escape, WebState};

const RATE_TTL_SECS: u64 = 86_400;

/// Hazır başarımların rozet rengi (türe göre).
fn kind_colour(kind: Kind) -> [u8; 3] {
    match kind {
        Kind::Messages => [88, 101, 242],
        Kind::Reactions => [241, 196, 15],
        Kind::Voice => [46, 204, 113],
        Kind::Threads | Kind::ThreadJoins => [26, 188, 156],
        Kind::Giveaways => [231, 76, 60],
        Kind::Purchases => [230, 126, 34],
        Kind::RolesGained => [155, 89, 182],
        Kind::Boosts => [255, 115, 250],
        Kind::Birthday => [236, 64, 122],
    }
}

/// Rozetin (şekil, renk, yazı) değerleri; özel rozeti yoksa türün rengi ve adın baş harfi.
fn badge_of(definition: &Definition) -> (String, [u8; 3], String) {
    let custom = definition.badge != crate::achievements::Badge::default();
    let colour = if custom { crate::cards::parse_hex(&definition.badge.colour).unwrap_or([241, 196, 15]) } else { kind_colour(definition.kind) };
    let label = if definition.badge.label.is_empty() { definition.name.chars().next().map(String::from).unwrap_or_default() } else { definition.badge.label.clone() };
    (definition.badge.shape.clone(), colour, label)
}

/// `GET /basarimlar/{guild}/rozet/{key}.png`
pub async fn badge(State(state): State<WebState>, Path((guild, file)): Path<(u64, String)>) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    let Some(key) = file.strip_suffix(".png") else { return not_found() };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)).filter(|g| state.cache.guild(*g).is_some()) else { return not_found() };
    let Ok(settings) = state.settings.get::<AchievementSettings>(&state.db, guild_id).await else { return not_found() };
    let Some(definition) = settings.definitions().into_iter().find(|d| d.key == key) else { return not_found() };
    let (shape, colour, label) = badge_of(&definition);
    let _permit = crate::cards::RENDER_SEMAPHORE.acquire().await.ok();
    match tokio::task::spawn_blocking(move || crate::cards::render_badge(&shape, colour, &label)).await {
        Ok(Ok(png)) => ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=3600")], png).into_response(),
        _ => not_found(),
    }
}

/// Kademe anahtarı → onu kazanan üye sayısı (günde bir hesaplanır).
async fn unlock_counts(state: &WebState, guild_id: GuildId) -> HashMap<String, i64> {
    let key = format!("ach:oran:{guild_id}");
    let mut conn = state.redis.clone();
    let cached: Option<String> = redis::cmd("GET").arg(&key).query_async(&mut conn).await.ok().flatten();
    if let Some(counts) = cached.and_then(|raw| serde_json::from_str(&raw).ok()) {
        return counts;
    }
    let Ok(id) = snowflake(guild_id.get()) else { return HashMap::new() };
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT key, COUNT(*) FROM member_achievements WHERE guild_id = $1 GROUP BY key")
        .bind(id)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();
    let counts: HashMap<String, i64> = rows.into_iter().collect();
    if let Ok(raw) = serde_json::to_string(&counts) {
        let _: redis::RedisResult<()> = redis::cmd("SET").arg(&key).arg(raw).arg("EX").arg(RATE_TTL_SECS).query_async(&mut conn).await;
    }
    counts
}

/// Yüzde (tam sayı; 0 olmayan çok küçük oranlar "<1").
fn percent(count: i64, members: u64) -> String {
    if members == 0 || count <= 0 {
        return "0".to_owned();
    }
    let p = (count as f64 * 100.0 / members as f64).min(100.0);
    if p < 1.0 { "<1".to_owned() } else { format!("{}", p.round() as u64) }
}

struct Row {
    definition: Definition,
    step: Step,
    key: String,
    count: i64,
}

fn rows(settings: &AchievementSettings, counts: &HashMap<String, i64>) -> Vec<Row> {
    settings
        .definitions()
        .into_iter()
        .flat_map(|d| {
            d.steps().into_iter().map(move |s| {
                let key = d.step_key(s.index);
                Row { definition: d.clone(), step: s, key, count: 0 }
            })
        })
        .map(|mut r| {
            r.count = counts.get(&r.key).copied().unwrap_or(0);
            r
        })
        .collect()
}

#[derive(serde::Deserialize)]
pub struct Sort {
    sira: Option<String>,
}

fn sort_rows(rows: &mut [Row], by: &str) {
    match by {
        "ad" => rows.sort_by_cached_key(|r| r.definition.title(&r.step).to_lowercase()),
        // En nadir önce; hiç açılmamışlar en sonda.
        "nadir" => rows.sort_by_key(|r| (r.count == 0, r.count)),
        _ => {}
    }
}

fn card(guild_id: GuildId, row: &Row, members: u64, extra: &str) -> String {
    format!(
        "<div class=\"acard\"><img src=\"/basarimlar/{guild_id}/rozet/{}.png\" alt=\"\" width=\"56\" height=\"56\" loading=\"lazy\">\
         <div><b>{}</b><small>{} {}</small><small>Üyelerin %{}'i açtı</small>{extra}</div></div>",
        escape(&row.definition.key),
        escape(&row.definition.title(&row.step)),
        row.step.threshold,
        row.definition.kind.label(),
        percent(row.count, members)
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

fn head(guild_id: GuildId, name: &str, icon: Option<&str>, sub: &str) -> String {
    let icon = icon.map_or_else(String::new, |url| format!("<img src=\"{}\" alt=\"\">", escape(url)));
    format!(
        "<div class=\"ghead\">{icon}<div><h1>{}</h1><div class=\"sub\" style=\"margin:0\">{sub} · <a href=\"/basarimlar/{guild_id}\">Başarımlar</a></div></div></div>",
        escape(name)
    )
}

/// `GET /basarimlar/{guild}`
pub async fn page(State(state): State<WebState>, Path(guild): Path<u64>, Query(sort): Query<Sort>) -> Response {
    let Some((guild_id, settings, name, icon, members)) = open(&state, guild).await else { return not_found() };
    let counts = unlock_counts(&state, guild_id).await;
    let mut all = rows(&settings, &counts);
    let unlocked_total: i64 = all.iter().map(|r| r.count).sum();
    let possible = all.len() as u64 * members.max(1);
    let overall = percent(unlocked_total, possible);

    let mut rare: Vec<&Row> = all.iter().filter(|r| r.count > 0).collect();
    rare.sort_by_key(|r| r.count);
    let rare: String = rare.iter().take(3).map(|r| card(guild_id, r, members, "")).collect();

    let by = sort.sira.as_deref().unwrap_or("");
    sort_rows(&mut all, by);
    let link = |key: &str, label: &str| {
        if by == key {
            format!("<b>{label}</b>")
        } else {
            format!("<a href=\"/basarimlar/{guild_id}?sira={key}\">{label}</a>")
        }
    };
    let cards: String = all.iter().map(|r| card(guild_id, r, members, "")).collect();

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
        let Some(row) = all.iter().find(|r| r.key == key) else { continue };
        let Ok(user) = u64::try_from(user) else { continue };
        let who = member_name(&state, guild_id, UserId::new(user));
        let _ = write!(
            latest,
            "<li><a href=\"/basarimlar/{guild_id}/{user}\">{}</a> — {}</li>",
            escape(&who),
            escape(&row.definition.title(&row.step))
        );
    }

    let mut body = head(guild_id, &name, icon.as_deref(), &format!("Genel ilerleme %{overall}"));
    if !rare.is_empty() {
        let _ = write!(body, "<h2>💎 En nadir başarımlar</h2><div class=\"agrid\">{rare}</div>");
    }
    if !latest.is_empty() {
        let _ = write!(body, "<h2>Son kazananlar</h2><ul>{latest}</ul>");
    }
    let _ = write!(
        body,
        "<h2>Bütün başarımlar</h2><p class=\"sub\">Sırala: {} · {} · {}</p><div class=\"agrid\">{cards}</div>\
         <p class=\"note\">Oranlar günde bir güncellenir.</p>",
        link("", "varsayılan"),
        link("ad", "ada göre"),
        link("nadir", "nadirliğe göre")
    );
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
    let Some((guild_id, settings, name, icon, members)) = open(&state, guild).await else { return not_found() };
    let Some(user) = (user != 0).then(|| UserId::new(user)) else { return not_found() };
    let Ok((counters, unlocked)) = crate::achievements::progress_with(&state.db, &state.redis, guild_id, user).await else { return not_found() };
    let counts = unlock_counts(&state, guild_id).await;
    let all = rows(&settings, &counts);
    let (mut done, mut going, mut fresh) = (String::new(), String::new(), String::new());
    let mut finished = 0;
    for row in &all {
        let have = counters.get(&row.definition.kind).copied().unwrap_or(0);
        if unlocked.contains(&row.key) {
            finished += 1;
            done.push_str(&card(guild_id, row, members, ""));
        } else if have > 0 {
            let pct = (have.min(row.step.threshold) * 100) / row.step.threshold.max(1);
            going.push_str(&card(guild_id, row, members, &format!("<div class=\"bbar\"><span style=\"width:{pct}%\"></span></div><small>{have} / {}</small>", row.step.threshold)));
        } else {
            fresh.push_str(&card(guild_id, row, members, ""));
        }
    }
    let who = member_name(&state, guild_id, user);
    let mut body = head(guild_id, &name, icon.as_deref(), &format!("{} · {finished} / {} başarım", escape(&who), all.len()));
    for (title, list) in [("✅ Tamamlanan", done), ("⏳ Devam eden", going), ("▫️ Başlanmamış", fresh)] {
        if !list.is_empty() {
            let _ = write!(body, "<h2>{title}</h2><div class=\"agrid\">{list}</div>");
        }
    }
    Html(layout_public(&format!("{who} · başarımlar"), &body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages() {
        assert_eq!(percent(0, 100), "0");
        assert_eq!(percent(1, 1000), "<1");
        assert_eq!(percent(25, 100), "25");
        assert_eq!(percent(5, 0), "0");
    }

    #[test]
    fn rarest_first_and_unopened_last() {
        let settings = AchievementSettings::default();
        let counts: HashMap<String, i64> = [("msg_100".to_owned(), 50), ("msg_1000".to_owned(), 2)].into_iter().collect();
        let mut list = rows(&settings, &counts);
        sort_rows(&mut list, "nadir");
        assert_eq!(list[0].key, "msg_1000");
        assert_eq!(list[1].key, "msg_100");
        assert_eq!(list.last().map(|r| r.count), Some(0));
    }

    #[test]
    fn default_badges_use_kind_colour_and_initial() {
        let definition = Definition { key: "x".into(), name: "Ödül".into(), kind: Kind::Voice, threshold: 1, ..Definition::default() };
        let (shape, colour, label) = badge_of(&definition);
        assert_eq!((shape.as_str(), colour, label.as_str()), ("daire", kind_colour(Kind::Voice), "Ö"));
    }
}
