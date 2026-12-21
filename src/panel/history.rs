//! Ayar geçmişi: panelden yapılan her kayıtta değişen alanların eski ve yeni değeri saklanır; "Geri al"
//! yalnızca o kayıtta değişen alanları eski hâline döndürür (sonraki başka değişiklikler kalır).
//! Kayıt tek yerde, panelin POST isteklerini saran `record` katmanında yapılır: istekten önceki ve sonraki
//! ayarlar karşılaştırılır. Botun kendi yazdıkları (ör. son yedek zamanı) bu yüzden geçmişe girmez.
//!
//! Kapsam: `plugin_settings`, `guild_settings`, `automod_settings`. Kendi tablosu olan listeler (etiketler,
//! otomatik cevaplar, yasaklı kelimeler, seviye ödülleri, yayın takipleri) geçmişte yoktur.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use axum::extract::{Form, Path, Query, Request, State};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use poise::serenity_prelude::{GuildId, UserId};
use serde_json::{Map, Value};
use tracing::{info, warn};

use super::pages::{forbidden, layout, module_name, GuildNav, Nav, Page};
use super::{auth, can_manage, is_guild_admin};
use crate::db::snowflake;
use crate::web::{escape, WebState};

/// Sunucu başına tutulan kayıt sayısı.
const KEEP: i64 = 100;
const GUILD: &str = "guild_settings";
const AUTOMOD: &str = "automod_settings";

/// Geri alınamayanlar: Discord'daki bir mesaja, profile ya da kurala bağlı olanlar ile kaldığı yeri içinde tutanlar
/// (akışlar ve zamanlayıcılar eski hâline dönerse eski gönderileri yeniden atar).
const STUCK: [&str; 9] =
    ["reaction_roles", "embeds", "events", "verify_setup", "welcome_channel", "bot_profile", "discord_automod", "feeds", "timers"];

/// Tablo sütunlarının paneldeki adları.
const COLUMNS: [(&str, &str); 29] = [
    ("log_channel_id", "Mod-log kanalı"),
    ("event_log_channel_id", "Olay kaydı kanalı"),
    ("welcome_channel_id", "Karşılama kanalı"),
    ("welcome_message", "Karşılama mesajı"),
    ("goodbye_channel_id", "Uğurlama kanalı"),
    ("goodbye_message", "Uğurlama mesajı"),
    ("autorole_id", "Otomatik rol"),
    ("min_account_age_days", "En az hesap yaşı (gün)"),
    ("raid_join_threshold", "Raid sınırı (dakikada katılım)"),
    ("starboard_channel_id", "Starboard kanalı"),
    ("starboard_threshold", "Starboard yıldız sınırı"),
    ("suggestion_channel_id", "Öneri kanalı"),
    ("birthday_channel_id", "Doğum günü kanalı"),
    ("birthday_role_id", "Doğum günü rolü"),
    ("tempvoice_hub_id", "Geçici oda kanalı"),
    ("verify_role_id", "Doğrulama rolü"),
    ("verify_math", "Doğrulamada işlem sorusu"),
    ("appeal_channel_id", "İtiraz kanalı"),
    ("appeal_invite", "İtiraz daveti"),
    ("appeal_guild_id", "İtiraz sunucusu"),
    ("animal_channel_id", "Hayvan kanalı"),
    ("enabled", "Otomatik moderasyon"),
    ("block_invites", "Davet engeli"),
    ("block_links", "Bağlantı engeli"),
    ("filter_profanity", "Küfür filtresi"),
    ("anti_spam", "Spam koruması"),
    ("spam_max_messages", "Spam: mesaj sayısı"),
    ("spam_window_secs", "Spam: süre (sn)"),
    ("exempt_staff", "Yetkililer muaf"),
];

/// Ayar anahtarı → alanları.
type Settings = BTreeMap<String, Map<String, Value>>;

async fn snapshot(db: &sqlx::PgPool, guild_id: GuildId) -> anyhow::Result<Settings> {
    // Sayaç ve tarihler ayar değildir; müzik bayrakları `music` kaydında da var (geri alırken ikisi birlikte yazılır).
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT plugin, data FROM plugin_settings WHERE guild_id = $1
         UNION ALL
         SELECT 'guild_settings', (to_jsonb(g) - '{guild_id,created_at,updated_at,case_counter,music_247,music_autoplay}'::text[])::text
         FROM guild_settings g WHERE guild_id = $1
         UNION ALL
         SELECT 'automod_settings', (to_jsonb(a) - '{guild_id,updated_at}'::text[])::text FROM automod_settings a WHERE guild_id = $1",
    )
    .bind(snowflake(guild_id.get())?)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().filter_map(|(key, data)| Some((key, serde_json::from_str(&data).ok()?))).collect())
}

/// Eskiden kaydı ya da alanı olmayan ayarları varsayılanlarıyla tamamlar: ilk kayıtta yalnızca gerçekten
/// değişen alanlar görünür.
fn with_defaults(mut before: Settings, after: &Settings) -> Settings {
    for key in after.keys() {
        let defaults = match key.as_str() {
            AUTOMOD => serde_json::to_value(crate::automod::config::AutoModSettings::default()).ok(),
            key => super::transfer::defaults(key),
        };
        if let Some(Value::Object(defaults)) = defaults {
            let fields = before.entry(key.clone()).or_default();
            for (name, value) in defaults {
                fields.entry(name).or_insert(value);
            }
        }
    }
    before
}

/// Değişen alanların (eski, yeni) değerleri; değişiklik yoksa `None`.
fn diff(before: &Settings, after: &Settings) -> Option<(Settings, Settings)> {
    /// `from` içinde olup `to`dakiyle aynı olmayan alanlar.
    fn changed(from: &Settings, to: &Settings) -> Settings {
        from.iter()
            .filter_map(|(key, fields)| {
                let other = to.get(key);
                let fields: Map<String, Value> =
                    fields.iter().filter(|(name, value)| other.and_then(|o| o.get(*name)) != Some(*value)).map(|(n, v)| (n.clone(), v.clone())).collect();
                (!fields.is_empty()).then(|| (key.clone(), fields))
            })
            .collect()
    }
    let (old, new) = (changed(before, after), changed(after, before));
    (!old.is_empty() || !new.is_empty()).then_some((old, new))
}

/// `current` üzerinde yalnızca bu kayıtta değişen alanları eski hâline getirir. Eskiden hiç olmayan alan silinir
/// (okunurken varsayılan değerini alır).
fn reverted(mut current: Map<String, Value>, old: Option<&Map<String, Value>>, new: Option<&Map<String, Value>>) -> Map<String, Value> {
    for name in new.into_iter().flat_map(Map::keys) {
        current.remove(name);
    }
    for (name, value) in old.into_iter().flatten() {
        current.insert(name.clone(), value.clone());
    }
    current
}

/// Ayar değiştirebilecek istek mi: (sunucu, değişikliğin yapıldığı sayfa).
fn target(method: &Method, path: &str) -> Option<(GuildId, String)> {
    if method != Method::POST {
        return None;
    }
    let (guild, rest) = path.strip_prefix("/panel/sunucu/")?.split_once('/')?;
    let guild = guild.parse::<u64>().ok().filter(|g| *g != 0)?;
    let page = rest.strip_prefix("eklenti/").or_else(|| rest.strip_prefix("modul/")).unwrap_or(rest);
    Some((GuildId::new(guild), page.chars().take(40).collect()))
}

/// Panelin POST isteklerini saran katman.
pub async fn record(State(state): State<WebState>, request: Request, next: Next) -> Response {
    let Some((guild_id, page)) = target(request.method(), request.uri().path()) else {
        return next.run(request).await;
    };
    let Some(session) = auth::session(&state, request.headers()).await else {
        return next.run(request).await;
    };
    if !can_manage(&state, session.user, guild_id).await {
        return next.run(request).await;
    }
    let before = before_save(&state.db, guild_id).await;
    let response = next.run(request).await;
    // Geçmiş yazılamasa da ayar kaydedilmiştir; kullanıcıya hata gösterilmez.
    let saved = match before {
        Ok(before) => save(&state.db, guild_id, session.user, &page, before).await,
        Err(e) => Err(e),
    };
    if let Err(e) = saved {
        warn!(guild = %guild_id, error = ?e, "Panel: ayar geçmişi yazılamadı");
    }
    response
}

async fn before_save(db: &sqlx::PgPool, guild_id: GuildId) -> anyhow::Result<Settings> {
    // Satır yoksa varsayılanlarla açılır: ilk ayarın eski değeri de bilinsin.
    sqlx::query("INSERT INTO guild_settings (guild_id) VALUES ($1) ON CONFLICT DO NOTHING").bind(snowflake(guild_id.get())?).execute(db).await?;
    snapshot(db, guild_id).await
}

async fn save(db: &sqlx::PgPool, guild_id: GuildId, user: UserId, page: &str, before: Settings) -> anyhow::Result<()> {
    let after = snapshot(db, guild_id).await?;
    let Some((old, new)) = diff(&with_defaults(before, &after), &after) else {
        return Ok(());
    };
    let guild = snowflake(guild_id.get())?;
    sqlx::query("INSERT INTO settings_history (guild_id, user_id, page, old, new) VALUES ($1, $2, $3, $4::jsonb, $5::jsonb)")
        .bind(guild)
        .bind(snowflake(user.get())?)
        .bind(page)
        .bind(serde_json::to_string(&old)?)
        .bind(serde_json::to_string(&new)?)
        .execute(db)
        .await?;
    sqlx::query(
        "DELETE FROM settings_history WHERE guild_id = $1
         AND id <= (SELECT id FROM settings_history WHERE guild_id = $1 ORDER BY id DESC OFFSET $2 LIMIT 1)",
    )
    .bind(guild)
    .bind(KEEP)
    .execute(db)
    .await?;
    Ok(())
}

/// Bir kaydı geri alır. Önce hepsi doğrulanır, sonra yazılır.
async fn revert(state: &WebState, guild_id: GuildId, id: i64) -> Result<(), &'static str> {
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Panel: ayar geri alınamadı");
        "hata"
    };
    let guild = snowflake(guild_id.get()).map_err(failed)?;
    let row: Option<(String, String)> = sqlx::query_as("SELECT old::text, new::text FROM settings_history WHERE guild_id = $1 AND id = $2")
        .bind(guild)
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| failed(e.into()))?;
    let (old, new) = row.ok_or("yok")?;
    let old: Settings = serde_json::from_str(&old).map_err(|e| failed(e.into()))?;
    let new: Settings = serde_json::from_str(&new).map_err(|e| failed(e.into()))?;
    if !revertible(&old, &new) {
        return Err("yok");
    }
    let mut current = snapshot(&state.db, guild_id).await.map_err(failed)?;
    let mut automod = None;
    let mut plugins = Vec::new();
    for key in keys(&old, &new).into_iter().filter(|key| *key != GUILD) {
        let mut value = reverted(current.remove(key).unwrap_or_default(), old.get(key), new.get(key));
        if key == AUTOMOD {
            // Bu türün alanlarında serde varsayılanı yok: eksikler burada tamamlanır.
            let defaults = serde_json::to_value(crate::automod::config::AutoModSettings::default()).map_err(|e| failed(e.into()))?;
            for (name, default) in defaults.as_object().into_iter().flatten() {
                value.entry(name).or_insert_with(|| default.clone());
            }
            automod = Some(serde_json::from_value(Value::Object(value)).map_err(|e| failed(e.into()))?);
            continue;
        }
        let value = Value::Object(value);
        if !super::transfer::apply(state, guild_id, key, &value, false).await? {
            return Err("yok");
        }
        plugins.push((key, value));
    }
    if let Some(fields) = old.get(GUILD) {
        restore_guild(&state.db, guild, fields).await.map_err(failed)?;
        state.configs.forget(guild_id);
        state.modlog.forget(guild_id);
    }
    if let Some(settings) = automod {
        crate::automod::config::save_settings(&state.db, guild_id, &settings).await.map_err(failed)?;
        state.automod.refresh(&state.db, &state.redis, guild_id).await.map_err(failed)?;
    }
    for (key, value) in &plugins {
        super::transfer::apply(state, guild_id, key, value, true).await?;
    }
    if plugins.iter().any(|(key, _)| *key == "modules") {
        let modules = crate::commands::modules_of(&state.db, &state.settings, guild_id).await;
        let http = std::sync::Arc::clone(&state.http);
        tokio::spawn(async move { crate::commands::register_guild(http, &crate::commands::all(), guild_id, &modules).await });
    }
    Ok(())
}

/// `guild_settings` satırında yalnızca verilen sütunları değiştirir (sayaç gibi diğerleri olduğu gibi kalır).
async fn restore_guild(db: &sqlx::PgPool, guild: i64, fields: &Map<String, Value>) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let row: String = sqlx::query_scalar(
        "SELECT to_jsonb(jsonb_populate_record(g, $2::jsonb))::text FROM guild_settings g WHERE guild_id = $1 FOR UPDATE",
    )
    .bind(guild)
    .bind(serde_json::to_string(fields)?)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM guild_settings WHERE guild_id = $1").bind(guild).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO guild_settings SELECT * FROM jsonb_populate_record(NULL::guild_settings, $1::jsonb)").bind(row).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Ayarın paneldeki adı; bilinmiyorsa kayıtlı adı.
fn label(key: &str, field: &str) -> String {
    let mut schemas = crate::modules::MODULES.iter().filter_map(|m| m.schema).filter(|s| s.store.key == key);
    let name = match key {
        GUILD | AUTOMOD => COLUMNS.iter().find(|(column, _)| *column == field).map(|(_, name)| *name),
        _ => schemas.find_map(|s| s.fields.iter().find(|f| f.key == field)).map(|f| f.label),
    };
    name.map_or_else(|| format!("<code>{}</code>", escape(field)), escape)
}

fn keys<'a>(old: &'a Settings, new: &'a Settings) -> std::collections::BTreeSet<&'a str> {
    old.keys().chain(new.keys()).map(String::as_str).collect()
}

fn revertible(old: &Settings, new: &Settings) -> bool {
    !keys(old, new).iter().any(|key| STUCK.contains(key))
}

/// İç içe ayarlarda (ör. kural → eylem) yalnızca değişen parçaları bırakır.
fn narrowed(old: Option<&Value>, new: Option<&Value>) -> (Option<Value>, Option<Value>) {
    let only = |from: &Map<String, Value>, to: &Map<String, Value>| {
        Some(Value::Object(from.iter().filter(|(k, v)| to.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect()))
    };
    match (old, new) {
        (Some(Value::Object(a)), Some(Value::Object(b))) => (only(a, b), only(b, a)),
        _ => (old.cloned(), new.cloned()),
    }
}

/// Değeri okunur yazar; kanal ve rol kimlikleri adıyla görünür. Uzun değer kısaltılır.
fn show(value: Option<&Value>, names: &HashMap<u64, String>) -> String {
    const MAX: usize = 300;
    fn plain(value: &Value, names: &HashMap<u64, String>) -> String {
        match value {
            Value::Null => "—".to_owned(),
            Value::Bool(on) => if *on { "Açık" } else { "Kapalı" }.to_owned(),
            Value::Number(n) => n.as_u64().and_then(|id| names.get(&id).cloned()).unwrap_or_else(|| n.to_string()),
            Value::String(s) if s.is_empty() => "—".to_owned(),
            Value::String(s) => s.clone(),
            Value::Array(items) if items.is_empty() => "—".to_owned(),
            Value::Array(items) => items.iter().map(|v| plain(v, names)).collect::<Vec<_>>().join(", "),
            Value::Object(map) => format!("{{{}}}", map.iter().map(|(k, v)| format!("{k}: {}", plain(v, names))).collect::<Vec<_>>().join(", ")),
        }
    }
    let text = value.map_or_else(|| "varsayılan".to_owned(), |v| plain(v, names));
    if text.chars().count() > MAX {
        return escape(&(text.chars().take(MAX).collect::<String>() + "…"));
    }
    escape(&text)
}

/// Kanal ve rol adları (`#genel`, `@Üye`).
fn names(state: &WebState, guild_id: GuildId) -> HashMap<u64, String> {
    state.cache.guild(guild_id).map_or_else(HashMap::new, |g| {
        let channels = g.channels.values().map(|c| (c.id.get(), format!("#{}", c.name)));
        channels.chain(g.roles.values().map(|r| (r.id.get(), format!("@{}", r.name.trim_start_matches('@'))))).collect()
    })
}

#[derive(serde::Deserialize)]
pub struct Flash {
    durum: Option<String>,
}

type Row = (i64, Option<i64>, String, String, String, chrono::DateTime<chrono::Utc>);

/// `GET /panel/sunucu/{guild}/gecmis`: yönetici rolleri ve yıkım koruması da göründüğü için yalnızca gerçek yöneticiler.
pub async fn page(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Query(query): Query<Flash>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !is_guild_admin(&state, session.user, guild_id).await {
        return forbidden();
    }
    let rows: Vec<Row> = match sqlx::query_as(
        "SELECT id, user_id, page, old::text, new::text, created_at FROM settings_history WHERE guild_id = $1 ORDER BY id DESC",
    )
    .bind(i64::try_from(guild).unwrap_or_default())
    .fetch_all(&state.db)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: ayar geçmişi okunamadı");
            return forbidden();
        }
    };
    let names = names(&state, guild_id);
    let mut list = String::new();
    for (id, user, page, old, new, at) in &rows {
        let (Ok(old), Ok(new)) = (serde_json::from_str::<Settings>(old), serde_json::from_str::<Settings>(new)) else {
            continue;
        };
        let who = match user.and_then(|u| u64::try_from(u).ok()).filter(|u| *u != 0) {
            Some(user) => super::name_and_avatar(&state, UserId::new(user)).await.0,
            None => "Silinmiş kullanıcı".to_owned(),
        };
        let module = crate::modules::MODULES.iter().find(|m| m.slug == page);
        let title = match (module, page.as_str()) {
            (Some(module), _) => module_name(session.lang, module),
            (None, "gecmis") => "Geri alma".to_owned(),
            (None, "karsilama-kanali") => "Karşılama kanalı".to_owned(),
            (None, "dogrulama-sihirbazi") => "Doğrulama sihirbazı".to_owned(),
            (None, "siralama") => "Sıralama".to_owned(),
            (None, other) => other.to_owned(),
        };
        let mut changes = String::new();
        for key in keys(&old, &new) {
            let (old, new) = (old.get(key), new.get(key));
            let fields: std::collections::BTreeSet<&String> = old.into_iter().chain(new).flat_map(Map::keys).collect();
            for field in fields {
                let label = label(key, field);
                let (old, new) = narrowed(old.and_then(|o| o.get(field)), new.and_then(|n| n.get(field)));
                let _ = write!(changes, "<tr><td>{label}</td><td>{}</td><td>{}</td></tr>", show(old.as_ref(), &names), show(new.as_ref(), &names));
            }
        }
        let undo = if revertible(&old, &new) {
            format!(
                "<form method=\"post\"><input type=\"hidden\" name=\"csrf\" value=\"{}\"><input type=\"hidden\" name=\"id\" value=\"{id}\">\
                 <button class=\"ghost\">Bu değişikliği geri al</button></form>",
                escape(&session.csrf)
            )
        } else {
            "<p class=\"note\">Bu değişiklik Discord'daki bir mesaja ya da kaldığı yere bağlı; kendi sayfasından elle düzelt.</p>".to_owned()
        };
        // Türkiye saati (UTC+3, yaz saati yok).
        let at = *at + chrono::Duration::hours(3);
        let _ = write!(
            list,
            "<details class=\"box hist\"><summary><b>{}</b> <span class=\"note\">{} · {}</span></summary>\
             <div style=\"overflow:auto\"><table><tr><th>Ayar</th><th>Eski</th><th>Yeni</th></tr>{changes}</table></div>{undo}</details>",
            escape(&title),
            escape(&who),
            at.format("%d.%m.%Y %H:%M"),
        );
    }
    if list.is_empty() {
        list.push_str("<div class=\"box\">Henüz kayıt yok. Panelden bir ayar değiştirince burada görünür.</div>");
    }
    let flash = match query.durum.as_deref() {
        Some("geri") => "<div class=\"flash ok\">✅ Değişiklik geri alındı. Fikrini değiştirirsen en üstteki kaydı geri al.</div>",
        Some("oturum") => "<div class=\"flash err\">❌ Oturum doğrulanamadı; sayfayı yenileyip tekrar dene.</div>",
        Some("yok") => "<div class=\"flash err\">❌ Bu kayıt geri alınamıyor ya da artık yok.</div>",
        Some(_) => "<div class=\"flash err\">❌ Geri alınamadı; biraz sonra tekrar dene.</div>",
        None => "",
    };
    let body = format!(
        "<h1>Ayar geçmişi</h1><p class=\"sub\">Panelden yapılan son 100 ayar değişikliği. Geri almak yalnızca o kayıtta değişen ayarları eski hâline döndürür.</p>\
         {flash}{list}<p class=\"note\">Discord komutlarıyla yapılan değişiklikler ile etiketler, otomatik cevaplar, yasaklı kelimeler, seviye ödülleri ve yayın takipleri burada görünmez.</p>"
    );
    let name = state.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    let nav = GuildNav { id: guild_id, name: &name, active: "gecmis" };
    Html(layout(&state, &session, Nav::Home, Some(nav), Page { title: "Ayar geçmişi", body }).await).into_response()
}

#[derive(serde::Deserialize)]
pub struct RevertForm {
    csrf: String,
    id: i64,
}

/// `POST /panel/sunucu/{guild}/gecmis`: bir kaydı geri al. Bu da `record` ile geçmişe yazılır.
pub async fn undo(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Form(form): Form<RevertForm>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !is_guild_admin(&state, session.user, guild_id).await {
        return forbidden();
    }
    let code = if form.csrf != session.csrf {
        "oturum"
    } else if let Err(code) = revert(&state, guild_id, form.id).await {
        code
    } else {
        info!(user = %session.user, guild = %guild_id, id = form.id, "Panelden ayar geri alındı");
        "geri"
    };
    Redirect::to(&format!("/panel/sunucu/{guild_id}/gecmis?durum={code}")).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(value: Value) -> Settings {
        serde_json::from_value(value).unwrap_or_default()
    }

    #[test]
    fn undo_restores_only_the_fields_of_that_save() {
        let before = settings(json!({ "a": { "x": 1, "y": 1 }, "b": { "k": true } }));
        let after = settings(json!({ "a": { "x": 2, "y": 1, "z": 5 }, "b": { "k": true } }));
        assert_eq!(diff(&before, &before), None);
        let Some((old, new)) = diff(&before, &after) else { panic!("fark bulunmalı") };
        assert_eq!(old, settings(json!({ "a": { "x": 1 } })));
        assert_eq!(new, settings(json!({ "a": { "x": 2, "z": 5 } })));
        // Sonradan `y` değişmiş: geri alma ona dokunmaz, sonradan eklenen `z` ise kalkar.
        let later = settings(json!({ "a": { "x": 2, "y": 9, "z": 5 } })).remove("a").unwrap_or_default();
        assert_eq!(Value::Object(reverted(later, old.get("a"), new.get("a"))), json!({ "x": 1, "y": 9 }));
    }

    #[test]
    fn first_save_is_compared_with_defaults() {
        // Kaydı hiç olmayan ayar: yalnızca varsayılandan farklı olan alan değişmiş sayılır.
        let after = settings(json!({ "music": { "default_volume": 35, "autoplay": false } }));
        let Some((old, new)) = diff(&with_defaults(Settings::new(), &after), &after) else { panic!("fark bulunmalı") };
        assert_eq!(new, settings(json!({ "music": { "default_volume": 35 } })));
        assert!(old.get("music").is_some_and(|m| m.contains_key("default_volume") && !m.contains_key("autoplay")));
        assert_eq!(label("music", "yok"), "<code>yok</code>");
        assert_eq!(label(GUILD, "raid_join_threshold"), "Raid sınırı (dakikada katılım)");
    }

    #[test]
    fn nested_values_show_only_the_changed_parts() {
        let (old, new) = (json!({ "spam": "off", "caps": "off" }), json!({ "spam": "delete", "caps": "off" }));
        assert_eq!(narrowed(Some(&old), Some(&new)), (Some(json!({ "spam": "off" })), Some(json!({ "spam": "delete" }))));
        assert_eq!(narrowed(None, Some(&json!(3))), (None, Some(json!(3))));
    }

    #[test]
    fn records_only_guild_posts() {
        let post = |path: &str| target(&Method::POST, path).map(|(g, p)| (g.get(), p));
        assert_eq!(post("/panel/sunucu/5/eklenti/koruma"), Some((5, "koruma".to_owned())));
        assert_eq!(post("/panel/sunucu/5/modul/muzik"), Some((5, "muzik".to_owned())));
        assert_eq!(post("/panel/sunucu/5/karsilama-kanali"), Some((5, "karsilama-kanali".to_owned())));
        assert_eq!(post("/panel/sunucu/0/eklenti/koruma"), None);
        assert_eq!(post("/panel/cikis"), None);
        assert_eq!(target(&Method::GET, "/panel/sunucu/5/eklenti/koruma"), None);
    }

    #[test]
    fn shows_names_and_escapes_values() {
        let names = HashMap::from([(10, "#genel".to_owned())]);
        assert_eq!(show(Some(&json!([10, 11])), &names), "#genel, 11");
        assert_eq!(show(Some(&json!(false)), &names), "Kapalı");
        assert_eq!(show(Some(&json!("<b>")), &names), "&lt;b&gt;");
        assert_eq!(show(None, &names), "varsayılan");
        assert!(show(Some(&json!("a".repeat(400))), &names).ends_with('…'));
        // Mesaja bağlı ayar geri alınamaz.
        assert!(!revertible(&settings(json!({ "embeds": { "x": 1 } })), &Settings::new()));
        assert!(revertible(&settings(json!({ "levels": { "x": 1 } })), &Settings::new()));
    }
}
