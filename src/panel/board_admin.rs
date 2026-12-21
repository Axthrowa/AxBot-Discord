//! Sıralama sayfasının yönetici araçları (G6.4): afiş, XP sıfırlama / düzeltme, "Sunucuya katıl" daveti.
//! Ayrıca herkese açık afiş adresi ve davet karşılama sayfası `/davet/{kod}`.

use axum::extract::{Form, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use poise::serenity_prelude::{CreateInvite, GuildId, UserId};
use tracing::{info, warn};

use super::auth;
use super::is_guild_admin;
use super::pages::{forbidden, layout_public};
use super::plugins::{checkbox, field, section, Options};
use crate::db::snowflake;
use crate::leveling::settings::LevelSettings;
use crate::web::{escape, WebState};

/// Elle verilebilecek en yüksek XP.
const MAX_XP: u64 = 100_000_000;
const RESET_WORD: &str = "SIFIRLA";
const INVITE_CACHE_SECS: u64 = 300;

pub fn flash(code: &str) -> &'static str {
    match code {
        "afis" => "<div class=\"flash ok\">✅ Afiş kaydedildi.</div>",
        "afis_sil" => "<div class=\"flash ok\">✅ Afiş kaldırıldı.</div>",
        "afis_hata" => "<div class=\"flash err\">❌ Resim indirilemedi: https ile başlayan, herkese açık, en fazla 8 MB bir resim adresi olmalı.</div>",
        "sifir" => "<div class=\"flash ok\">✅ Herkesin XP'si sıfırlandı.</div>",
        "sifir_onay" => "<div class=\"flash err\">❌ Herkesin XP'sini sıfırlamak için kutuya SIFIRLA yaz.</div>",
        "uye" => "<div class=\"flash ok\">✅ Üyenin XP'si güncellendi. Ödül rolleri değişmedi; gerekirse Discord'da düzelt.</div>",
        "uye_hata" => "<div class=\"flash err\">❌ Üye kimliği okunamadı. Kimliği ya da @etiketini yaz.</div>",
        "xp_onay" => "<div class=\"flash err\">❌ XP'yi değiştirmek için onay kutusunu işaretle.</div>",
        "sayi" => "<div class=\"flash err\">❌ XP 0 ile 100.000.000 arasında olmalı.</div>",
        "davet" => "<div class=\"flash ok\">✅ Davet oluşturuldu; sıralama sayfasında \"Sunucuya katıl\" düğmesi görünüyor.</div>",
        "davet_sil" => "<div class=\"flash ok\">✅ \"Sunucuya katıl\" düğmesi kaldırıldı.</div>",
        "davet_hata" => "<div class=\"flash err\">❌ Davet oluşturulamadı. Botun o kanalda 'Davet Oluştur' izni var mı?</div>",
        "oturum" => "<div class=\"flash err\">❌ Oturum doğrulanamadı; sayfayı yenileyip tekrar dene.</div>",
        "hata" => "<div class=\"flash err\">❌ İşlem yapılamadı; biraz sonra tekrar dene.</div>",
        _ => "",
    }
}

pub async fn has_banner(state: &WebState, guild_id: GuildId) -> bool {
    let Ok(id) = snowflake(guild_id.get()) else { return false };
    sqlx::query_scalar::<_, i32>("SELECT 1 FROM guild_banners WHERE guild_id = $1").bind(id).fetch_optional(&state.db).await.is_ok_and(|r| r.is_some())
}

/// Afiş ve "Sunucuya katıl" düğmesi (hem panel hem herkese açık sayfa).
pub fn header_html(guild_id: GuildId, banner: bool, invite: Option<&str>) -> String {
    let mut out = String::new();
    if banner {
        out.push_str(&format!("<img class=\"lbanner\" src=\"/siralama/{guild_id}/afis.jpg\" alt=\"\">"));
    }
    if let Some(code) = invite {
        out.push_str(&format!("<p><a class=\"btn\" href=\"/davet/{}\">Sunucuya katıl</a></p>", escape(code)));
    }
    out
}

/// Panel sıralama sayfasının altındaki yönetici araçları.
pub fn tools_html(guild_id: GuildId, csrf: &str, options: &Options, banner: bool, invite: Option<&str>) -> String {
    let form = |action: &str, body: String, button: &str, danger: bool| {
        format!(
            "<form method=\"post\" action=\"/panel/sunucu/{guild_id}/siralama\" class=\"ltool\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{}\"><input type=\"hidden\" name=\"islem\" value=\"{action}\">{body}\
             <button class=\"btn{}\">{button}</button></form>",
            escape(csrf),
            if danger { " danger" } else { "" }
        )
    };
    let banner_remove = if banner { form("afis_sil", String::new(), "Afişi kaldır", false) } else { String::new() };
    let invite_remove = if invite.is_some() { form("davet_sil", String::new(), "Düğmeyi kaldır", false) } else { String::new() };
    let body = form(
        "afis",
        field(
            "Afiş resmi adresi",
            "<input name=\"adres\" type=\"url\" placeholder=\"https://…\" required maxlength=\"400\">",
            "Resim bir kez indirilir, 1200×300 boyutuna kırpılıp saklanır (hareketli GIF'ler ilk karesiyle kalır).",
        ),
        "Afişi kaydet",
        false,
    ) + &banner_remove
        + &form(
            "davet",
            field("Davetin açılacağı kanal", &options.channel_select("kanal", None), "Süresiz, sınırsız bir davet üretilir."),
            "\"Sunucuya katıl\" düğmesi ekle",
            false,
        )
        + &invite_remove
        + &form(
            "uye",
            field("Üye (kimlik ya da @etiket)", "<input name=\"uye\" required maxlength=\"40\">", "")
                + &field("Yeni toplam XP", "<input name=\"xp\" type=\"number\" min=\"0\" max=\"100000000\" value=\"0\" required>", "0 yazarsan üyenin XP'si sıfırlanır.")
                + &checkbox("onay", false, "Bu üyenin XP'sini değiştirmek istiyorum"),
            "XP'yi ayarla",
            false,
        )
        + &form(
            "sifirla",
            field(
                "Herkesin XP'sini sıfırla",
                &format!("<input name=\"onay_metin\" placeholder=\"{RESET_WORD}\" autocomplete=\"off\" required>"),
                "Geri alınamaz. Bu hafta / ay sıralaması da silinir; ödül rolleri üyelerde kalır.",
            ),
            "Herkesi sıfırla",
            true,
        );
    section("Yönetici araçları", body)
}

/// `POST /panel/sunucu/{guild}/siralama`
pub async fn action(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Form(form): Form<Vec<(String, String)>>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !is_guild_admin(&state, session.user, guild_id).await {
        return forbidden();
    }
    let code = if value(&form, "csrf") == session.csrf {
        let code = run(&state, guild_id, &form).await;
        info!(guild = %guild_id, user = %session.user, action = value(&form, "islem"), code, "Panel: sıralama yönetici işlemi");
        code
    } else {
        "oturum"
    };
    Redirect::to(&format!("/panel/sunucu/{guild_id}/siralama?durum={code}")).into_response()
}

fn value<'a>(form: &'a [(String, String)], key: &str) -> &'a str {
    form.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.trim())
}

async fn run(state: &WebState, guild_id: GuildId, form: &[(String, String)]) -> &'static str {
    let get = |key: &str| value(form, key);
    let Ok(id) = snowflake(guild_id.get()) else { return "hata" };
    match get("islem") {
        "afis" => {
            let Some(img) = crate::cards::fetch_image(get("adres")).await else { return "afis_hata" };
            let Ok(Ok(jpeg)) = tokio::task::spawn_blocking(move || crate::cards::render_banner(&img)).await else { return "hata" };
            let saved = sqlx::query(
                "INSERT INTO guild_banners (guild_id, image) VALUES ($1, $2) \
                 ON CONFLICT (guild_id) DO UPDATE SET image = EXCLUDED.image, updated_at = now()",
            )
            .bind(id)
            .bind(jpeg)
            .execute(&state.db)
            .await;
            ok(saved.map(|_| ()), guild_id, "afis")
        }
        "afis_sil" => ok(sqlx::query("DELETE FROM guild_banners WHERE guild_id = $1").bind(id).execute(&state.db).await.map(|_| ()), guild_id, "afis_sil"),
        "sifirla" if get("onay_metin") != RESET_WORD => "sifir_onay",
        "sifirla" => ok(state.leveling.reset_all(&state.db, &state.redis, guild_id).await.map(|_| ()), guild_id, "sifir"),
        "uye" => {
            let Some(user) = parse_user(get("uye")) else { return "uye_hata" };
            let Some(target) = get("xp").parse::<u64>().ok().filter(|x| *x <= MAX_XP) else { return "sayi" };
            if get("onay").is_empty() {
                return "xp_onay";
            }
            let changed = async {
                let current = state.leveling.rank(&state.db, &state.redis, guild_id, user).await?.total_xp;
                let delta = i64::try_from(target)? - i64::try_from(current)?;
                state.leveling.add_xp(&state.db, &state.redis, guild_id, user, delta).await.map(|_| ())
            }
            .await;
            ok(changed, guild_id, "uye")
        }
        "davet" => {
            let Some(options) = Options::load(state, guild_id) else { return "hata" };
            let chosen = [("kanal".to_owned(), get("kanal").to_owned())];
            let input = super::plugins::Input::new(&chosen, &options);
            let Ok(Some(channel)) = input.channel("kanal") else { return "davet_hata" };
            let builder = CreateInvite::new().max_age(0).max_uses(0).unique(false).audit_log_reason("Panel: sıralama sayfası daveti");
            let Ok(invite) = channel.create_invite(&state.http, builder).await else { return "davet_hata" };
            set_invite(state, guild_id, Some(invite.code), "davet").await
        }
        "davet_sil" => set_invite(state, guild_id, None, "davet_sil").await,
        _ => "hata",
    }
}

async fn set_invite(state: &WebState, guild_id: GuildId, code: Option<String>, done: &'static str) -> &'static str {
    let saved = async {
        let mut settings: LevelSettings = (*state.settings.get::<LevelSettings>(&state.db, guild_id).await?).clone();
        settings.join_invite = code;
        state.settings.set(&state.db, guild_id, settings).await
    }
    .await;
    ok(saved, guild_id, done)
}

fn ok<E: std::fmt::Debug>(result: Result<(), E>, guild_id: GuildId, code: &'static str) -> &'static str {
    match result {
        Ok(()) => code,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: sıralama yönetici işlemi başarısız");
            "hata"
        }
    }
}

/// `123`, `<@123>` ya da `<@!123>` biçiminden kullanıcı kimliği.
fn parse_user(raw: &str) -> Option<UserId> {
    let digits = raw.trim().trim_start_matches("<@").trim_start_matches('!').trim_end_matches('>');
    digits.parse::<u64>().ok().filter(|id| *id != 0).map(UserId::new)
}

/// `GET /siralama/{guild}/afis.jpg`
pub async fn banner(State(state): State<WebState>, Path(guild): Path<u64>) -> Response {
    let Ok(id) = snowflake(guild) else { return StatusCode::NOT_FOUND.into_response() };
    match sqlx::query_scalar::<_, Vec<u8>>("SELECT image FROM guild_banners WHERE guild_id = $1").bind(id).fetch_optional(&state.db).await {
        Ok(Some(bytes)) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "public, max-age=300")], bytes).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct InviteInfo {
    name: String,
    icon: Option<String>,
    members: u64,
    online: u64,
}

fn valid_code(code: &str) -> bool {
    (2..=32).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `GET /davet/{kod}`: yalnızca botun bulunduğu sunucuların davetleri gösterilir; bilgi 5 dakika önbellekte tutulur.
pub async fn invite_page(State(state): State<WebState>, Path(code): Path<String>) -> Response {
    let not_found = || (StatusCode::NOT_FOUND, Html(layout_public("Davet bulunamadı", "<div class=\"box\">Bu davet geçersiz ya da süresi dolmuş.</div>"))).into_response();
    if !valid_code(&code) {
        return not_found();
    }
    let key = format!("davet:bilgi:{code}");
    let mut conn = state.redis.clone();
    let cached: Option<String> = redis::cmd("GET").arg(&key).query_async(&mut conn).await.ok().flatten();
    let info = match cached.and_then(|raw| serde_json::from_str::<Option<InviteInfo>>(&raw).ok()) {
        Some(info) => info,
        None => {
            let invite = state.http.get_invite(&code, true, false, None).await.ok();
            let info = invite.and_then(|i| {
                let guild = i.guild?;
                // Bot o sunucuda değilse sayfa açılmaz (başka sunucuların vitrini olmasın).
                let icon = state.cache.guild(guild.id).map(|g| g.icon_url())?;
                Some(InviteInfo { name: guild.name, icon, members: i.approximate_member_count.unwrap_or(0), online: i.approximate_presence_count.unwrap_or(0) })
            });
            if let Ok(raw) = serde_json::to_string(&info) {
                let _: redis::RedisResult<()> = redis::cmd("SET").arg(&key).arg(raw).arg("EX").arg(INVITE_CACHE_SECS).query_async(&mut conn).await;
            }
            info
        }
    };
    let Some(info) = info else { return not_found() };
    let icon = info.icon.map_or_else(String::new, |url| format!("<img src=\"{}\" alt=\"\">", escape(&url)));
    let body = format!(
        "<div class=\"box invite\"><div class=\"ghead\">{icon}<div><small>Davet edildin</small><h1>{}</h1>\
         <div class=\"sub\" style=\"margin:0\">🟢 {} çevrimiçi · 👥 {} üye</div></div></div>\
         <p><a class=\"btn\" href=\"https://discord.gg/{code}\" rel=\"noopener\">Discord'da katıl</a></p></div>",
        escape(&info.name),
        info.online,
        info.members
    );
    Html(layout_public(&format!("{} sunucusuna katıl", info.name), &body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_user_forms() {
        assert_eq!(parse_user("123"), Some(UserId::new(123)));
        assert_eq!(parse_user("<@123>"), Some(UserId::new(123)));
        assert_eq!(parse_user(" <@!123> "), Some(UserId::new(123)));
        assert_eq!(parse_user("ali"), None);
        assert_eq!(parse_user("0"), None);
    }

    #[test]
    fn invite_codes() {
        assert!(valid_code("abcDEF12"));
        assert!(valid_code("my-server"));
        assert!(!valid_code("a"));
        assert!(!valid_code("../x"));
        assert!(!valid_code("a b"));
    }

    #[test]
    fn header_escapes_invite() {
        let html = header_html(GuildId::new(5), true, Some("ab\"c"));
        assert!(html.contains("/siralama/5/afis.jpg"));
        assert!(html.contains("ab&quot;c"));
    }
}
