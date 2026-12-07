//! Slash komut tanısı (G6.5): Discord'da bu sunucuya kayıtlı komutlar ile botun kaydetmesi gerekenleri
//! karşılaştırır (uyumlu / farklı / eksik / fazladan) ve Discord'da elle izin ayarlanmış komutları gösterir.
//! "Yeniden eşitle" komutları yeniden kaydeder (sunucu başına 5 dakikada bir).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use axum::extract::{Form, Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::GuildId;
use redis::AsyncCommands;
use serde_json::Value;
use tracing::warn;

use super::auth::{self, Session};
use super::is_guild_admin;
use super::pages::{forbidden, layout, GuildNav, Nav, Page};
use crate::web::{escape, WebState};

/// Yeniden eşitleme sıklığı sınırı (Discord komut kaydı hız sınırlıdır).
const RESYNC_COOLDOWN_SECS: u64 = 300;

/// Bir komutun karşılaştırılan özü: tür, açıklama ve seçenek ağacı (ad + tür + açıklama, iç içe).
/// Yerelleştirme, kimlikler ve varsayılan izinler karşılaştırılmaz.
fn shape(command: &Value) -> Value {
    fn options(list: Option<&Value>) -> Vec<Value> {
        list.and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|o| {
                        serde_json::json!({
                            "name": o.get("name"),
                            "type": o.get("type"),
                            "description": o.get("description"),
                            "required": o.get("required").and_then(Value::as_bool).unwrap_or(false),
                            "options": options(o.get("options")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    serde_json::json!({
        // Slash komutunda tür alanı yazılmayabilir (varsayılan 1).
        "type": command.get("type").and_then(Value::as_u64).unwrap_or(1),
        "description": command.get("description").and_then(Value::as_str).unwrap_or_default(),
        "options": options(command.get("options")),
    })
}

/// Komutun anahtarı: ad + tür (aynı adlı slash komutu ile sağ tık komutu ayrı sayılır).
fn key(command: &Value) -> Option<(String, u64)> {
    Some((command.get("name")?.as_str()?.to_owned(), command.get("type").and_then(Value::as_u64).unwrap_or(1)))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Diagnosis {
    pub ok: Vec<String>,
    pub different: Vec<String>,
    pub missing: Vec<String>,
    pub extra: Vec<String>,
}

impl Diagnosis {
    pub fn healthy(&self) -> bool {
        self.different.is_empty() && self.missing.is_empty() && self.extra.is_empty()
    }
}

fn label((name, kind): &(String, u64)) -> String {
    match kind {
        2 => format!("{name} (üye sağ tık)"),
        3 => format!("{name} (mesaj sağ tık)"),
        _ => format!("/{name}"),
    }
}

/// Beklenen ve kayıtlı komut listelerini (Discord JSON'u) karşılaştırır.
pub fn compare(expected: &[Value], registered: &[Value]) -> Diagnosis {
    let index = |list: &[Value]| -> BTreeMap<(String, u64), Value> { list.iter().filter_map(|c| Some((key(c)?, shape(c)))).collect() };
    let (want, have) = (index(expected), index(registered));
    let mut out = Diagnosis::default();
    for (k, shape) in &want {
        match have.get(k) {
            Some(found) if found == shape => out.ok.push(label(k)),
            Some(_) => out.different.push(label(k)),
            None => out.missing.push(label(k)),
        }
    }
    out.extra = have.keys().filter(|k| !want.contains_key(*k)).map(label).collect();
    out
}

/// Sunucunun tanısı (Discord'a iki istek: kayıtlı komutlar ve elle verilmiş izinler).
async fn diagnose(state: &WebState, guild_id: GuildId) -> anyhow::Result<(Diagnosis, Vec<String>)> {
    let modules = crate::commands::modules_of(&state.db, &state.settings, guild_id).await;
    let expected: Vec<Value> = crate::commands::guild_builders(&crate::commands::all(), &modules)
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<_, _>>()?;
    let registered = guild_id.get_commands(&state.http).await?;
    let names: BTreeMap<String, String> = registered.iter().map(|c| (c.id.to_string(), c.name.clone())).collect();
    let registered: Vec<Value> = registered.iter().map(serde_json::to_value).collect::<Result<_, _>>()?;
    // Kimliği uygulama kimliği olan kayıt bütün komutlar için geçerli varsayılan izindir.
    let overrides = match guild_id.get_commands_permissions(&state.http).await {
        Ok(list) => list
            .iter()
            .map(|p| names.get(&p.id.to_string()).map_or_else(|| "Bütün komutlar (varsayılan)".to_owned(), |n| format!("/{n}")))
            .collect(),
        Err(e) => {
            warn!(guild = %guild_id, error = %e, "Panel: komut izinleri okunamadı");
            Vec::new()
        }
    };
    Ok((compare(&expected, &registered), overrides))
}

/// Ayarlar ve sağlık sayfasındaki kısa özet satırı için: sorun sayısı (okunamazsa `None`).
pub async fn problem_count(state: &WebState, guild_id: GuildId) -> Option<usize> {
    let (d, _) = diagnose(state, guild_id).await.ok()?;
    Some(d.different.len() + d.missing.len() + d.extra.len())
}

async fn admin(state: &WebState, headers: &HeaderMap, guild: u64) -> Result<(Session, GuildId), Box<Response>> {
    let Some(session) = auth::session(state, headers).await else {
        return Err(Box::new(auth::login_required()));
    };
    let guild_id = (guild != 0).then(|| GuildId::new(guild)).ok_or_else(|| Box::new(forbidden()))?;
    if !is_guild_admin(state, session.user, guild_id).await {
        return Err(Box::new(forbidden()));
    }
    Ok((session, guild_id))
}

/// `GET /panel/sunucu/{guild}/komutlar`
pub async fn page(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    match admin(&state, &headers, guild).await {
        Ok((session, guild_id)) => render(&state, &session, guild_id, None).await,
        Err(response) => *response,
    }
}

/// `POST /panel/sunucu/{guild}/komutlar`: yeniden eşitle.
pub async fn resync(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Form(form): Form<Vec<(String, String)>>) -> Response {
    let (session, guild_id) = match admin(&state, &headers, guild).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    let flash = if !form.iter().any(|(k, v)| k == "csrf" && *v == session.csrf) {
        Err("Oturum süresi doldu; sayfayı yenileyip tekrar dene.".to_owned())
    } else {
        let mut redis = state.redis.clone();
        // NX + EX: süre dolmadan ikinci istek kayıt yapmaz.
        let fresh: Option<String> = redis::cmd("SET")
            .arg(format!("panel:komut-esitle:{guild_id}"))
            .arg(1)
            .arg("NX")
            .arg("EX")
            .arg(RESYNC_COOLDOWN_SECS)
            .query_async(&mut redis)
            .await
            .unwrap_or(None);
        if fresh.is_none() {
            let left: i64 = redis.ttl(format!("panel:komut-esitle:{guild_id}")).await.unwrap_or(0);
            Err(format!("Komutlar az önce eşitlendi; {} sonra tekrar deneyebilirsin.", wait_text(left)))
        } else {
            let modules = crate::commands::modules_of(&state.db, &state.settings, guild_id).await;
            crate::commands::register_guild(&state.http, &crate::commands::all(), guild_id, &modules).await;
            tracing::info!(guild = %guild_id, user = %session.user, "Panelden slash komutları yeniden eşitlendi");
            Ok("Komutlar yeniden kaydedildi. Discord istemcisinde görünmesi birkaç saniye sürebilir.".to_owned())
        }
    };
    render(&state, &session, guild_id, Some(flash)).await
}

fn wait_text(secs: i64) -> String {
    if secs >= 60 {
        format!("{} dakika", (secs + 59) / 60)
    } else {
        format!("{} saniye", secs.max(1))
    }
}

fn list(title: &str, items: &[String], class: &str) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut out = format!("<h4 class=\"{class}\">{} ({})</h4><p class=\"cmds\">", escape(title), items.len());
    for item in items {
        let _ = write!(out, "<code>{}</code> ", escape(item));
    }
    out + "</p>"
}

async fn render(state: &WebState, session: &Session, guild_id: GuildId, flash: Option<Result<String, String>>) -> Response {
    let Some(guild_name) = state.cache.guild(guild_id).map(|g| g.name.clone()) else {
        return forbidden();
    };
    let flash = match flash {
        Some(Ok(text)) => format!("<div class=\"flash ok\">✅ {}</div>", escape(&text)),
        Some(Err(text)) => format!("<div class=\"flash err\">❌ {}</div>", escape(&text)),
        None => String::new(),
    };
    let report = match diagnose(state, guild_id).await {
        Ok((d, overrides)) => {
            let summary = if d.healthy() {
                format!("<div class=\"flash ok\">✅ Discord'daki {} komut, olması gerekenlerle aynı.</div>", d.ok.len())
            } else {
                "<div class=\"flash err\">⚠️ Discord'daki komutlar botun kaydetmesi gerekenlerden farklı. \
                 Aşağıdaki <b>Yeniden eşitle</b> düğmesi düzeltir.</div>"
                    .to_owned()
            };
            let perms = if overrides.is_empty() {
                "<p class=\"note\">Discord'da elle değiştirilmiş komut izni yok.</p>".to_owned()
            } else {
                list("Discord'da elle izin ayarlanmış", &overrides, "")
                    + "<p class=\"note\">Bu komutların kimlerce kullanılabileceği Sunucu Ayarları → Entegrasyonlar → AxBot'tan değiştirilmiş. \
                       Bilerek yapılmadıysa oradan sıfırla; yeniden eşitlemek bu izinleri değiştirmez.</p>"
            };
            summary
                + &list("Eksik (Discord'da yok)", &d.missing, "bad")
                + &list("Farklı (açıklama ya da seçenekler eski)", &d.different, "bad")
                + &list("Fazladan (artık olmaması gereken)", &d.extra, "bad")
                + &list("Uyumlu", &d.ok, "")
                + &perms
        }
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: slash komut tanısı yapılamadı");
            "<div class=\"flash err\">❌ Discord'dan komut listesi alınamadı; biraz sonra tekrar dene.</div>".to_owned()
        }
    };
    let body = format!(
        "<h1>Slash komut tanısı</h1><p class=\"sub\">Discord'da bu sunucuya kayıtlı komutlar ile botun kaydetmesi gerekenler. \
         Kapalı modüllerin komutları bilerek kaydedilmez.</p>{flash}<div class=\"box sect\">{report}</div>\
         <form method=\"post\" action=\"/panel/sunucu/{guild_id}/komutlar\"><input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button>Yeniden eşitle</button> <span class=\"note\">Komutları baştan kaydeder; 5 dakikada bir yapılabilir.</span></form>",
        csrf = escape(&session.csrf),
    );
    let nav = GuildNav { id: guild_id, name: &guild_name, active: "komutlar" };
    Html(layout(state, session, Nav::Home, Some(nav), Page { title: "Slash komut tanısı", body }).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compare_finds_missing_extra_and_changed() {
        let expected = [
            json!({ "name": "ping", "description": "Gecikme", "options": [] }),
            json!({ "name": "mod", "description": "Moderasyon", "options": [{ "name": "uyar", "type": 1, "description": "Uyar" }] }),
            json!({ "name": "Hızlı ceza", "type": 2, "description": "" }),
        ];
        let registered = [
            // Discord kimlik, sürüm ve yerelleştirme ekler; karşılaştırmayı etkilememeli.
            json!({ "id": "1", "name": "ping", "type": 1, "description": "Gecikme", "version": "9", "name_localized": "ping" }),
            json!({ "id": "2", "name": "mod", "type": 1, "description": "Moderasyon", "options": [{ "name": "at", "type": 1, "description": "At" }] }),
            json!({ "id": "3", "name": "eski", "type": 1, "description": "Kaldırıldı" }),
        ];
        let d = compare(&expected, &registered);
        assert_eq!(d.ok, ["/ping"]);
        assert_eq!(d.different, ["/mod"]);
        assert_eq!(d.missing, ["Hızlı ceza (üye sağ tık)"]);
        assert_eq!(d.extra, ["/eski"]);
        assert!(!d.healthy());
        assert!(compare(&expected[..1], &registered[..1]).healthy());
    }

    #[test]
    fn wait_text_rounds_up_minutes() {
        assert_eq!(wait_text(61), "2 dakika");
        assert_eq!(wait_text(5), "5 saniye");
        assert_eq!(wait_text(0), "1 saniye");
    }
}
