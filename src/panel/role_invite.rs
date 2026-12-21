//! Panel: Discord'un yerel "davetle rol" özelliğiyle davet oluşturma.
//! Seçilen rolleri davetle girene Discord kendisi verir; süre, kullanım sınırı ve isteğe bağlı hedef kullanıcılar.
//! Yetkili alımı ve partner girişleri için. Yalnızca sunucu yöneticileri kullanabilir.

use axum::extract::{Form, Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::GuildId;

use super::auth::{self, Session};
use super::is_guild_admin;
use super::pages::{forbidden, layout, GuildNav, Nav, Page};
use super::plugins::{checklist, field, radios, Input, Options};
use crate::invites::{self, RoleInvite};
use crate::web::{escape, WebState};

const AGES: [(&str, &str); 5] = [("1800", "30 dakika"), ("3600", "1 saat"), ("86400", "1 gün"), ("604800", "7 gün"), ("0", "Süresiz")];

/// Oturum + yönetici denetimi; geçerse oturum ve sunucu döner.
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

/// `GET /panel/sunucu/{guild}/davet-olustur`
pub async fn page(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    match admin(&state, &headers, guild).await {
        Ok((session, guild_id)) => render(&state, &session, guild_id, None).await,
        Err(response) => *response,
    }
}

/// `POST /panel/sunucu/{guild}/davet-olustur`
pub async fn create(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Form(form): Form<Vec<(String, String)>>) -> Response {
    let (session, guild_id) = match admin(&state, &headers, guild).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    let result = if form.iter().any(|(k, v)| k == "csrf" && *v == session.csrf) {
        match Options::load(&state, guild_id) {
            Some(options) => make(&state, &Input::new(&form, &options), &session).await,
            None => return forbidden(),
        }
    } else {
        Err("Oturum süresi doldu; sayfayı yenileyip tekrar dene.".to_owned())
    };
    render(&state, &session, guild_id, Some(result)).await
}

async fn make(state: &WebState, input: &Input<'_>, session: &Session) -> Result<String, String> {
    let channel = input.channel("kanal").map_err(|_| "Seçilen kanal bulunamadı.".to_owned())?.ok_or("Bir kanal seç.")?;
    // `options.roles` yalnızca botun verebileceği, yetki içermeyen rollerdir.
    let roles = input.ids("roller", &input.options.roles, "rol").map_err(|_| "Seçilen rollerden biri verilemez (yetki içeriyor ya da botun rolünün üstünde).".to_owned())?;
    if roles.is_empty() {
        return Err("En az bir rol seç.".to_owned());
    }
    let max_age = AGES.iter().find(|(k, _)| *k == input.raw("sure")).and_then(|(k, _)| k.parse().ok()).ok_or("Süre seç.")?;
    let max_uses = input.number("kullanim", 0, 100).ok().and_then(|n| u8::try_from(n).ok()).ok_or("Kullanım sınırı 0-100 arasında olmalı.")?;
    let targets = invites::parse_targets(input.raw("hedefler")).map_err(|bad| format!("Hedef kullanıcılar okunamadı: {bad}"))?;
    let invite = RoleInvite { roles, max_age, max_uses, targets };
    let reason = format!("Panelden rol veren davet ({})", session.user);
    invites::create_role_invite(&state.http, channel, &invite, &reason).await.map_err(|e| {
        tracing::warn!(channel = %channel, error = %e, "Panel: rol veren davet oluşturulamadı");
        format!("Discord daveti oluşturmadı: {e}. Botun 'Davet Oluştur' ve 'Rolleri Yönet' izni olmalı.")
    })
}

async fn render(state: &WebState, session: &Session, guild_id: GuildId, result: Option<Result<String, String>>) -> Response {
    let Some(options) = Options::load(state, guild_id) else {
        return forbidden();
    };
    let flash = match result {
        Some(Ok(url)) => format!(
            "<div class=\"flash ok\">✅ Davet oluşturuldu: <a href=\"{u}\" target=\"_blank\" rel=\"noopener\"><code>{u}</code></a></div>",
            u = escape(&url)
        ),
        Some(Err(e)) => format!("<div class=\"flash err\">❌ {}</div>", escape(&e)),
        None => String::new(),
    };
    let fields = field("Kanal", &Options::select("kanal", &options.channels, "# ", None, "— Seç —"), "Davet bu kanala açılır.")
        + &field(
            "Verilecek roller",
            &checklist("roller", &options.roles, "@ ", &[]),
            "Davetle girene rolleri Discord kendisi verir. Yalnızca yetki içermeyen ve botun rolünün altındaki roller listelenir.",
        )
        + &field("Süre", &radios("sure", &AGES, "86400"), "")
        + &field("Kullanım sınırı", "<input type=\"number\" name=\"kullanim\" value=\"1\" min=\"0\" max=\"100\">", "0 = sınırsız.")
        + &field(
            "Hedef kullanıcılar (isteğe bağlı)",
            "<textarea name=\"hedefler\" rows=\"3\" placeholder=\"123456789012345678, @kişi\"></textarea>",
            "Kullanıcı kimlikleri; boşluk, virgül ya da satırla ayır (en fazla 100). Yazılırsa davet yalnızca onlar için geçerli olur.",
        );
    let body = format!(
        "<div class=\"mhead\"><div class=\"mtitle\"><h1>Rol veren davet</h1>\
         <p class=\"sub\">Yetkili alımı ya da partner girişi için: bu davetle girene seçilen roller verilir.</p></div></div>{flash}\
         <form method=\"post\" data-yerinde=\"tek\" action=\"/panel/sunucu/{guild_id}/davet-olustur\"><input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">{fields}\
         <div class=\"savebar\"><button>Davet oluştur</button><a class=\"btn ghost\" href=\"/panel/sunucu/{guild_id}/eklenti/davetler\">Geri</a></div></form>",
        csrf = escape(&session.csrf),
    );
    let nav = GuildNav { id: guild_id, name: &options.guild_name, active: "davetler" };
    Html(layout(state, session, Nav::Home, Some(nav), Page { title: "Rol veren davet", body }).await).into_response()
}
