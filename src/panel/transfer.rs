//! Ayar dışa / içe aktarma: sunucunun eklenti ayarları (`plugin_settings`) tek JSON dosyası olarak indirilir ve
//! başka bir sunucuya (ya da aynısına) yüklenebilir. Yükleme önce bütün kayıtları doğrular, sonra yazar.
//! Belirli mesajlara bağlı ayarlar (rol menüleri, gömülü mesajlar, etkinlikler) ve sunucu profili taşınmaz.
//! Temel ayarlar (`guild_settings`: kayıt / karşılama kanalı vb.) bu dosyada YOK; kanal ve rol kimlikleri
//! başka sunucuda geçersiz kalır ve Sağlık kontrolü sayfasında görünür.

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Redirect, Response};
use poise::serenity_prelude::GuildId;
use serde_json::{Map, Value};


use super::pages::forbidden;
use super::{auth, is_guild_admin};
use crate::db::snowflake;
use crate::settings::PluginConfig;
use crate::web::WebState;

const FORMAT: &str = "axbot-ayarlar";
/// Mesaj kimliğine ya da sunucunun kendi görünümüne bağlı ayarlar başka yere taşınmaz.
const SKIP: [&str; 6] = ["reaction_roles", "embeds", "events", "bot_profile", "verify_setup", "welcome_channel"];

/// Anahtarı bilinen ayar türüyle doğrular; `write` ise kaydeder. Bilinmeyen anahtar `Ok(false)`.
macro_rules! typed {
    ($state:expr, $guild:expr, $key:expr, $value:expr, $write:expr, [$($t:ty),* $(,)?]) => {{
        let mut known = false;
        $(
            if !known && $key == <$t as PluginConfig>::KEY {
                known = true;
                let parsed: $t = serde_json::from_value($value.clone()).map_err(|_| "ice")?;
                if $write {
                    let now = chrono::Utc::now().timestamp();
                    let saved = $state.settings.try_update(&$state.db, $guild, |s: &mut $t| {
                        *s = serde_json::from_value(keep_running($key, serde_json::to_value(&parsed)?, &serde_json::to_value(&*s)?, now))?;
                        Ok::<_, serde_json::Error>(())
                    });
                    saved.await.and_then(|r| r.map_err(Into::into)).map_err(|e| {
                        tracing::warn!(guild = %$guild, error = ?e, "Panel: içe aktarılan ayar kaydedilemedi");
                        "hata"
                    })?;
                }
            }
        )*
        Ok::<bool, &'static str>(known)
    }};
}

/// Botun ayarın içinde tuttuğu "nerede kaldım" bilgisi dosyadan alınmaz: eski hâli yazılsaydı bot aynı mesajları yeniden
/// atar, başka sunucunun AutoMod kurallarını düzenlemeye çalışırdı.
fn keep_running(key: &str, mut value: Value, current: &Value, now: i64) -> Value {
    let kept = match key {
        "backup" => "last_unix",
        "birthdays" => "anniversary_done",
        "discord_automod" => "rule_ids",
        "feeds" => {
            for feed in value["feeds"].as_array_mut().into_iter().flatten() {
                let known = current["feeds"].as_array().into_iter().flatten().find(|f| f["url"] == feed["url"]);
                // Yeni akışta boş liste: ilk okumada var olanlar duyurulmadan görülmüş sayılır.
                feed["seen"] = known.map_or_else(|| Value::Array(Vec::new()), |f| f["seen"].clone());
            }
            return value;
        }
        "timers" => {
            for timer in value["timers"].as_array_mut().into_iter().flatten() {
                if let Ok(parsed) = serde_json::from_value::<crate::scheduler::recurring::Timer>(timer.clone()) {
                    timer["next_unix"] = parsed.next_after(now).into();
                }
            }
            return value;
        }
        _ => return value,
    };
    value[kept] = current[kept].clone();
    value
}

/// Yazılan ayarın bot tarafındaki karşılığı (yoksa bot yeniden başlayana ya da sayfa kaydedilene kadar etkisiz kalırdı).
async fn after_write(state: &WebState, guild_id: GuildId, key: &str) {
    match key {
        "timers" => crate::scheduler::recurring::mark_active(guild_id),
        "modules" => {
            let modules = crate::commands::modules_of(&state.db, &state.settings, guild_id).await;
            let http = std::sync::Arc::clone(&state.http);
            tokio::spawn(async move { crate::commands::register_guild(http, &crate::commands::all(), guild_id, &modules).await });
        }
        "discord_automod" => {
            use crate::nativeautomod::{self, NativeAutomodSettings};
            let applied = async {
                let mut rules = (*state.settings.get::<NativeAutomodSettings>(&state.db, guild_id).await?).clone();
                nativeautomod::apply(&state.http, guild_id, &mut rules).await;
                state.settings.update(&state.db, guild_id, |s: &mut NativeAutomodSettings| s.rule_ids = rules.rule_ids).await
            };
            if let Err(e) = applied.await {
                tracing::warn!(guild = %guild_id, error = ?e, "Panel: içe aktarılan Discord AutoMod kuralları uygulanamadı");
            }
        }
        _ => {}
    }
}

/// Panelin tanıdığı ayar türleri; verilen makroyu bu listeyle çağırır.
macro_rules! known_settings {
    ($m:ident!($($arg:expr),*)) => {
        $m!($($arg,)* [
            achievements::AchievementSettings,
            ai::characters::AiSettings,
            antinuke::AntiNukeSettings,
            automations::AutomationSettings,
            automod::rules::ModSettings,
            birthdays::BirthdaySettings,
            cards::WelcomeSettings,
            community::CommunitySettings,
            customcmd::CustomCommandSettings,
            economy::EconomySettings,
            feeds::FeedSettings,
            gate::GateSettings,
            leveling::settings::LevelSettings,
            modmail::ModmailSettings,
            music::playlists::MusicExtras,
            nativeautomod::NativeAutomodSettings,
            news::NewsSettings,
            crate::starboard::StarboardSettings,
            tickets::TicketExtras,
            crate::scheduler::recurring::TimerSettings,
            backup::BackupSettings,
            invites::InviteSettings,
            modules::ModuleSettings,
            tempvoice::TempVoiceSettings,
            presence::Brand,
            registration::RegistrationSettings,
            servertag::ServerTagSettings,
        ])
    };
}

/// Bilinen bir ayarı doğrular / yazar (içe aktarma ve ayar geçmişi).
pub(super) async fn apply(state: &WebState, guild_id: GuildId, key: &str, value: &Value, write: bool) -> Result<bool, &'static str> {
    use crate::*;
    if write && key == <music::MusicSettings as PluginConfig>::KEY {
        // Müzik ayarlarının çalışan kopyası ayrıdır; doğrudan yazılırsa bot yeniden başlayana kadar etkisiz kalır.
        let parsed = serde_json::from_value(value.clone()).map_err(|_| "ice")?;
        state.music.save_settings(&state.db, guild_id, parsed).await.map_err(|e| {
            tracing::warn!(guild = %guild_id, error = ?e, "Panel: müzik ayarı kaydedilemedi");
            "hata"
        })?;
        return Ok(true);
    }
    let known = known_settings!(typed!(state, guild_id, key, value, write))?;
    if write {
        after_write(state, guild_id, key).await;
    }
    Ok(known)
}

/// Bilinen bir ayarın varsayılan değeri (ayar geçmişi, henüz kaydı olmayan ayarın eski hâlini bununla gösterir).
pub(super) fn defaults(key: &str) -> Option<Value> {
    use crate::*;
    macro_rules! default_of {
        ([$($t:ty),* $(,)?]) => {
            $(
                if key == <$t as PluginConfig>::KEY {
                    return serde_json::to_value(<$t>::default()).ok();
                }
            )*
        };
    }
    known_settings!(default_of!());
    None
}

/// Dosyadaki kurallardan yerel webhook iznini kaldırır (yalnız bot sahibi verebilir).
fn drop_localhost(root: &mut Value) {
    for rule in root.pointer_mut("/plugins/automations/automations").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
        rule.remove("allow_localhost");
    }
}

/// İçe aktarır; yazılan ayar sayısını döner. Hatalı dosyada hiçbir şey yazılmaz.
pub async fn import(state: &WebState, guild_id: GuildId, raw: &str, bot_owner: bool) -> Result<usize, &'static str> {
    let mut root: Value = serde_json::from_str(raw.trim()).map_err(|_| "ice")?;
    if !bot_owner {
        drop_localhost(&mut root);
    }
    if root.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err("ice");
    }
    let plugins = root.get("plugins").and_then(Value::as_object).ok_or("ice")?;
    let wanted: Vec<(&String, &Value)> = plugins.iter().filter(|(key, _)| !SKIP.contains(&key.as_str())).collect();
    // 1) Hepsi doğrulanır; bilinmeyen anahtar da hata sayılır (yanlış dosya).
    for (key, value) in &wanted {
        if !apply(state, guild_id, key, value, false).await? {
            return Err("ice");
        }
    }
    // 2) Yazılır.
    for (key, value) in &wanted {
        apply(state, guild_id, key, value, true).await?;
    }
    Ok(wanted.len())
}

/// Taşınabilir eklenti ayarları. Gizli anahtar içerebilir (webhook); yalnız sunucunun kendi yöneticisine verilir.
async fn exported(db: &sqlx::PgPool, guild_id: GuildId) -> anyhow::Result<Map<String, Value>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT plugin, data FROM plugin_settings WHERE guild_id = $1 ORDER BY plugin",
    )
    .bind(snowflake(guild_id.get())?)
    .fetch_all(db)
    .await?;
    let mut plugins = Map::new();
    for (key, data) in rows {
        if SKIP.contains(&key.as_str()) {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(&data) {
            plugins.insert(key, value);
        }
    }
    Ok(plugins)
}

/// `GET /panel/sunucu/{id}/ayarlar-disa-aktar`: yalnızca gerçek sunucu yöneticileri.
pub async fn export(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !is_guild_admin(&state, session.user, guild_id).await {
        return forbidden();
    }
    let plugins = match exported(&state.db, guild_id).await {
        Ok(plugins) => plugins,
        // Boş dosya verilmez: yönetici ayarlarını yedeklediğini sanırdı.
        Err(e) => {
            tracing::warn!(guild = %guild_id, error = ?e, "Panel: ayarlar dışa aktarılamadı");
            return Redirect::to(&format!("/panel/sunucu/{guild_id}/eklenti/ayarlar?durum=hata")).into_response();
        }
    };
    let body = serde_json::json!({ "format": FORMAT, "version": 1, "guild": guild_id.get().to_string(), "plugins": plugins });
    let text = serde_json::to_string_pretty(&body).unwrap_or_default();
    (
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8".to_owned()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"axbot-ayarlar-{guild_id}.json\"")),
        ],
        text,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn imported_rules_cannot_reach_the_bot_machine() -> anyhow::Result<()> {
        use crate::automations::{Automation, AutomationSettings};
        let rules = AutomationSettings { automations: vec![Automation { allow_localhost: true, ..Automation::default() }] };
        let mut root = json!({ "plugins": { <AutomationSettings as PluginConfig>::KEY: rules } });
        drop_localhost(&mut root);
        let parsed: AutomationSettings = serde_json::from_value(root["plugins"][<AutomationSettings as PluginConfig>::KEY].clone())?;
        assert!(parsed.automations.len() == 1 && !parsed.automations[0].allow_localhost);
        Ok(())
    }

    #[test]
    fn import_keeps_where_the_bot_left_off() {
        let feeds = keep_running(
            "feeds",
            json!({ "feeds": [{ "url": "a", "seen": ["eski"] }, { "url": "b", "seen": ["eski"] }] }),
            &json!({ "feeds": [{ "url": "a", "seen": ["eski", "yeni"] }] }),
            0,
        );
        assert_eq!(feeds, json!({ "feeds": [{ "url": "a", "seen": ["eski", "yeni"] }, { "url": "b", "seen": [] }] }));

        let timer = json!({ "id": 1, "channel": 5, "message": "m", "interval_mins": 60, "next_unix": 100 });
        let timers = keep_running("timers", json!({ "timers": [timer] }), &json!({}), 10_000);
        assert_eq!(timers["timers"][0]["next_unix"], 100 + 3 * 3600, "kaçan turlar hemen gönderilmez, düzen korunur");

        let backup = keep_running("backup", json!({ "every_days": 7, "last_unix": 1 }), &json!({ "every_days": 0, "last_unix": 9 }), 0);
        assert_eq!(backup, json!({ "every_days": 7, "last_unix": 9 }));
        let rules = keep_running("discord_automod", json!({ "spam": true, "rule_ids": { "spam": 7 } }), &json!({ "rule_ids": { "spam": null } }), 0);
        assert_eq!(rules, json!({ "spam": true, "rule_ids": { "spam": null } }));
        assert_eq!(keep_running("music", json!({ "autoplay": true }), &json!({}), 0), json!({ "autoplay": true }));
    }
}
