//! Yetkili gelen kutusu: bekleyen başvurular, yasak itirazları, "Yetkiliye bildir" bildirimleri ve otomatik
//! moderasyonun son yakalamaları tek sayfada. Başvuru ve itiraz kendi tablosundan okunur ve Discord'daki
//! düğmelerle aynı `decide` ile sonuçlanır; bildirim ve yakalamalar `inbox_items` tablosundadır.
//! Yeni kayıt gelince `Inbox` olayı yayınlanır, açık sayfa listeyi yeniden okur (bkz. shell.js).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use axum::extract::{Form, Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use chrono::{DateTime, Utc};
use poise::serenity_prelude::{ChannelId, GuildId, Http, HttpError, MessageId, Permissions, UserId};
use sqlx::PgPool;
use tracing::{info, warn};

use super::auth::{self, Session};
use super::pages::{forbidden, layout, GuildNav, Nav, Page};
use super::{can_manage, fetch_member};
use crate::db::snowflake;
use crate::web::{escape, WebState};
use crate::{appeals, applications};

/// Her türden gösterilen en fazla kayıt.
pub const SHOWN: i64 = 50;
const REASON_MAX: usize = 500;
/// Çok kişinin adı birden sorulunca Discord'un hız sınırı beklenir; sayfa o kadar beklemez, ad yerine kimlik görünür.
const NAME_LIMIT: Duration = Duration::from_secs(2);
const REPORT: &str = "bildirim";
const CATCH: &str = "yakalama";

/// Kutuya düşen mesaj.
pub struct Item<'a> {
    pub author: UserId,
    /// Üye bildirimi: (bildiren, bildirilen mesaj). Yoksa otomatik moderasyon yakalamasıdır.
    pub report: Option<(UserId, MessageId)>,
    pub channel: ChannelId,
    /// Bildirimin önemi ya da tetiklenen kural.
    pub reason: &'a str,
    pub content: &'a str,
}

/// Kaydı ekler ve açık sayfalara haber verir. Hata yalnız loglanır: Discord'daki kayıt zaten gitmiştir.
pub async fn add(db: &PgPool, guild_id: GuildId, item: Item<'_>) {
    match insert(db, guild_id, &item).await {
        Ok(true) => changed(guild_id),
        Ok(false) => {}
        Err(e) => warn!(guild = %guild_id, error = ?e, "Gelen kutusuna yazılamadı"),
    }
}

pub fn changed(guild_id: GuildId) {
    super::publish(super::RealtimeEvent::Inbox { guild_id: guild_id.get() });
}

/// Aynı mesajın aynı önemle ikinci bildirimi ve aynı üyenin 10 dakika içinde aynı kurala takılması yeni satır açmaz.
async fn insert(db: &PgPool, guild_id: GuildId, item: &Item<'_>) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "INSERT INTO inbox_items (guild_id, kind, user_id, reporter_id, channel_id, message_id, reason, content)
         SELECT $1, $2, $3, $4, $5, $6, $7, $8 WHERE NOT EXISTS (
             SELECT 1 FROM inbox_items WHERE guild_id = $1 AND kind = $2 AND user_id = $3 AND reason = $7
             AND CASE WHEN $6::bigint IS NULL THEN created_at > now() - interval '10 minutes' ELSE message_id = $6 END)",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(if item.report.is_some() { REPORT } else { CATCH })
    .bind(snowflake(item.author.get())?)
    .bind(item.report.map(|(by, _)| snowflake(by.get())).transpose()?)
    .bind(snowflake(item.channel.get())?)
    .bind(item.report.map(|(_, message)| snowflake(message.get())).transpose()?)
    .bind(item.reason)
    // PostgreSQL metni NUL baytı alamaz.
    .bind(item.content.chars().filter(|c| *c != '\0').take(1000).collect::<String>())
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Günlük temizlik: işlenmemiş eski kayıtlar (gizlilik metnindeki süreler).
pub async fn purge(db: &PgPool) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM inbox_items WHERE created_at < now() - CASE WHEN kind = 'yakalama' THEN interval '7 days' ELSE interval '90 days' END")
        .execute(db)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    kind: String,
    user_id: i64,
    reporter_id: Option<i64>,
    channel_id: i64,
    message_id: Option<i64>,
    reason: String,
    content: String,
    created_at: DateTime<Utc>,
}

/// Karar bekleyen başvuru, itiraz ve bildirim sayısı (kenar çubuğundaki rozet); otomatik yakalamalar sayılmaz.
pub async fn waiting(db: &PgPool, guild_id: GuildId) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM applications WHERE guild_id = $1 AND status = 'pending')
              + (SELECT count(*) FROM ban_appeals WHERE guild_id = $1 AND status = 'pending')
              + (SELECT count(*) FROM inbox_items WHERE guild_id = $1 AND kind = $2)",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(REPORT)
    .fetch_one(db)
    .await?)
}

/// Rozetin yazısı; bekleyen yoksa ya da okunamazsa boştur (rozet görünmez).
pub async fn badge(db: &PgPool, guild_id: GuildId) -> String {
    match waiting(db, guild_id).await {
        Ok(0) => String::new(),
        Ok(n) if n > 99 => "99+".to_owned(),
        Ok(n) => n.to_string(),
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Gelen kutusu sayısı okunamadı");
            String::new()
        }
    }
}

async fn items(db: &PgPool, guild_id: GuildId, kind: &str) -> anyhow::Result<Vec<Row>> {
    Ok(sqlx::query_as(
        "SELECT id, kind, user_id, reporter_id, channel_id, message_id, reason, content, created_at
         FROM inbox_items WHERE guild_id = $1 AND kind = $2 ORDER BY id DESC LIMIT $3",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(kind)
    .bind(SHOWN)
    .fetch_all(db)
    .await?)
}

/// Karar bekleyen başvuru ya da itiraz (bkz. `applications::pending`, `appeals::pending`).
pub struct Pending {
    pub id: i64,
    pub user_id: i64,
    /// Yetkili kanalındaki mesaj: (kanal, mesaj).
    pub message: Option<(i64, i64)>,
    pub title: String,
    /// (soru, cevap)
    pub fields: Vec<(String, String)>,
    pub created_at: DateTime<Utc>,
}

/// Sayfadaki kart: hangi türden olursa olsun aynı görünür.
struct Card {
    kind: &'static str,
    id: i64,
    user: i64,
    title: String,
    /// Başlığın altındaki ayrıntı (kaçışlı HTML).
    detail: String,
    fields: Vec<(String, String)>,
    link: Option<(i64, i64)>,
    at: DateTime<Utc>,
}

fn field_list(fields: &[(String, String)]) -> String {
    fields.iter().fold(String::new(), |mut out, (question, answer)| {
        if !question.is_empty() {
            let _ = write!(out, "<b class=\"gelen-soru\">{}</b>", escape(question));
        }
        let _ = write!(out, "<p class=\"gelen-metin\">{}</p>", if answer.trim().is_empty() { "—".to_owned() } else { escape(answer) });
        out
    })
}

fn card_html(guild_id: GuildId, csrf: &str, card: &Card, names: &HashMap<i64, String>) -> String {
    let name = names.get(&card.user).cloned().unwrap_or_else(|| card.user.to_string());
    let link = card.link.map_or_else(String::new, |(channel, message)| {
        format!(" · <a href=\"https://discord.com/channels/{guild_id}/{channel}/{message}\" target=\"_blank\" rel=\"noopener noreferrer\">Mesaja git</a>")
    });
    let buttons = match card.kind {
        "basvuru" | "itiraz" => {
            "<input type=\"text\" name=\"sebep\" maxlength=\"500\" placeholder=\"Sebep (isteğe bağlı, üyeye DM ile gider)\" aria-label=\"Sebep\">\
             <button name=\"karar\" value=\"onayla\">Onayla</button><button class=\"ghost\" name=\"karar\" value=\"reddet\">Reddet</button>"
        }
        REPORT => "<button name=\"karar\" value=\"sil\">Mesajı sil</button><button class=\"ghost\" name=\"karar\" value=\"kapat\">Kapat</button>",
        _ => "<button class=\"ghost\" name=\"karar\" value=\"kapat\">Gördüm</button>",
    };
    // Türkiye saati (UTC+3, yaz saati yok).
    let at = (card.at + chrono::Duration::hours(3)).format("%d.%m.%Y %H:%M");
    format!(
        "<form method=\"post\" class=\"box gelen\" id=\"gelen-{kind}-{id}\"><input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <input type=\"hidden\" name=\"tur\" value=\"{kind}\"><input type=\"hidden\" name=\"id\" value=\"{id}\">\
         <h3>{title}</h3><p class=\"note\"><b>{name}</b> · <code>{user}</code> · <span>{at}</span>{detail}{link}</p>{fields}<div class=\"gelen-dugme\">{buttons}</div></form>",
        kind = card.kind,
        id = card.id,
        csrf = escape(csrf),
        title = escape(&card.title),
        name = escape(&name),
        user = card.user,
        detail = card.detail,
        fields = field_list(&card.fields),
    )
}

struct Lists {
    /// Karar bekleyenler: başvuru, itiraz, bildirim.
    waiting: Vec<Card>,
    /// Otomatik moderasyon yakalamaları.
    caught: Vec<Card>,
    names: HashMap<i64, String>,
}

async fn lists(state: &WebState, guild_id: GuildId) -> anyhow::Result<Lists> {
    let (apps, bans, reports, catches) = tokio::try_join!(
        applications::pending(&state.db, guild_id),
        appeals::pending(&state.db, guild_id),
        items(&state.db, guild_id, REPORT),
        items(&state.db, guild_id, CATCH),
    )?;
    let people: std::collections::BTreeSet<i64> = apps
        .iter()
        .chain(&bans)
        .map(|p| p.user_id)
        .chain(reports.iter().chain(&catches).flat_map(|r| std::iter::once(r.user_id).chain(r.reporter_id)))
        .collect();
    // Sunucudaki üyenin adı önbellektedir; ayrılmış / yasaklı kişinin adı Discord'a sorulur (10 dk saklanır).
    let names = futures_util::future::join_all(people.into_iter().filter_map(|id| {
        let user = UserId::new(u64::try_from(id).ok().filter(|u| *u != 0)?);
        Some(async move {
            let member = state.cache.guild(guild_id).and_then(|g| g.members.get(&user).map(|m| m.display_name().to_owned()));
            let name = match member {
                Some(name) => Some(name),
                None => tokio::time::timeout(NAME_LIMIT, super::name_and_avatar(state, user)).await.ok().map(|n| n.0),
            };
            (id, name.unwrap_or_else(|| "Kullanıcı".to_owned()))
        })
    }))
    .await
    .into_iter()
    .collect::<HashMap<i64, String>>();
    let channels: HashMap<i64, String> = state.cache.guild(guild_id).map_or_else(HashMap::new, |g| {
        g.channels.values().filter_map(|c| Some((i64::try_from(c.id.get()).ok()?, crate::backup::shown_name(c)))).collect()
    });

    let pending = |kind: &'static str, icon: &str, p: Pending| Card {
        kind,
        id: p.id,
        user: p.user_id,
        title: format!("{icon} {}", p.title),
        detail: String::new(),
        fields: p.fields,
        link: p.message,
        at: p.created_at,
    };
    let item = |r: Row| {
        let report = r.kind == REPORT;
        let mut detail = channels.get(&r.channel_id).map_or_else(String::new, |c| format!(" · <span>#{}</span>", escape(c)));
        if let Some(reporter) = r.reporter_id.and_then(|id| names.get(&id)) {
            let _ = write!(detail, " · <span>Bildiren:</span> {}", escape(reporter));
        }
        if report {
            let _ = write!(detail, " · <span>{}</span>", escape(&r.reason));
        }
        Card {
            kind: if report { REPORT } else { CATCH },
            id: r.id,
            user: r.user_id,
            title: if report { "🚩 Bildirilen mesaj".to_owned() } else { format!("🛡️ {}", r.reason) },
            detail,
            fields: vec![(String::new(), r.content)],
            link: r.message_id.map(|m| (r.channel_id, m)),
            at: r.created_at,
        }
    };
    let mut waiting: Vec<Card> = apps
        .into_iter()
        .map(|p| pending("basvuru", "📝", p))
        .chain(bans.into_iter().map(|p| pending("itiraz", "📨", p)))
        .chain(reports.into_iter().map(item))
        .collect();
    waiting.sort_by_key(|c| std::cmp::Reverse(c.at));
    let caught = catches.into_iter().map(item).collect();
    Ok(Lists { waiting, caught, names })
}

async fn render(state: &WebState, session: &Session, guild_id: GuildId, result: Option<Result<String, String>>) -> Response {
    let found = match lists(state, guild_id).await {
        Ok(found) => found,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: gelen kutusu okunamadı");
            return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Gelen kutusu şu an okunamıyor; biraz sonra tekrar dene.").into_response();
        }
    };
    let list = |cards: &[Card]| cards.iter().map(|c| card_html(guild_id, &session.csrf, c, &found.names)).collect::<String>();
    let flash = match result {
        Some(Ok(text)) => format!("<div class=\"flash ok\">{}</div>", escape(&text)),
        Some(Err(text)) => format!("<div class=\"flash err\">❌ {}</div>", escape(&text)),
        None => String::new(),
    };
    let waiting = if found.waiting.is_empty() { "<div class=\"box\">Bekleyen iş yok. 🎉</div>".to_owned() } else { list(&found.waiting) };
    let caught = match found.caught.first() {
        None => "<div class=\"box\">Son 7 günde görülmemiş yakalama yok.</div>".to_owned(),
        // Kimlik ekrandaki en yeni kayıt: sayfa açıkken gelen yenileri görülmüş sayılmaz.
        Some(newest) => format!(
            "<form method=\"post\"><input type=\"hidden\" name=\"csrf\" value=\"{}\"><input type=\"hidden\" name=\"tur\" value=\"{CATCH}\">\
             <input type=\"hidden\" name=\"id\" value=\"{}\"><div class=\"gelen-dugme gelen-hepsi\"><button class=\"ghost\" name=\"karar\" value=\"hepsi\">Hepsini gördüm</button></div></form>{}",
            escape(&session.csrf),
            newest.id,
            list(&found.caught)
        ),
    };
    let body = format!(
        "<h1>Gelen kutusu</h1><p class=\"sub\">Yetkili kararı bekleyenler tek yerde. Yeni kayıt sayfa yenilenmeden gelir; her türden en yeni {SHOWN} kayıt gösterilir.</p>\
         <div id=\"gelen-sonuc\" role=\"status\">{flash}</div>\
         <div id=\"gelen\" data-guild=\"{guild_id}\"><h2>Karar bekleyenler</h2>{waiting}<h2>Otomatik moderasyon yakalamaları</h2>{caught}</div>"
    );
    let name = state.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    let nav = GuildNav { id: guild_id, name: &name, active: "gelen-kutusu" };
    Html(layout(state, session, Nav::Home, Some(nav), Page { title: "Gelen kutusu", body }).await).into_response()
}

async fn allowed(state: &WebState, headers: &HeaderMap, guild: u64) -> Result<(Session, GuildId), Box<Response>> {
    let session = auth::session(state, headers).await.ok_or_else(|| Box::new(auth::login_required()))?;
    let guild_id = (guild != 0).then(|| GuildId::new(guild)).ok_or_else(|| Box::new(forbidden()))?;
    if !can_manage(state, session.user, guild_id).await {
        return Err(Box::new(forbidden()));
    }
    Ok((session, guild_id))
}

/// `GET /panel/sunucu/{guild}/gelen-kutusu`
pub async fn page(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    match allowed(&state, &headers, guild).await {
        Ok((session, guild_id)) => render(&state, &session, guild_id, None).await,
        Err(response) => *response,
    }
}

/// `GET /panel/sunucu/{guild}/gelen-kutusu/sayi`: rozetin güncel yazısı (bkz. shell.js).
pub async fn count(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    match allowed(&state, &headers, guild).await {
        Ok((_, guild_id)) => badge(&state.db, guild_id).await.into_response(),
        Err(response) => *response,
    }
}

#[derive(serde::Deserialize)]
pub struct Decision {
    csrf: String,
    tur: String,
    id: i64,
    karar: String,
    #[serde(default)]
    sebep: String,
}

/// `POST /panel/sunucu/{guild}/gelen-kutusu`: kararı uygular ve güncel listeyi döner.
pub async fn act(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Form(form): Form<Decision>) -> Response {
    let (session, guild_id) = match allowed(&state, &headers, guild).await {
        Ok(found) => found,
        Err(response) => return *response,
    };
    let result = if form.csrf != session.csrf {
        Err("Oturum doğrulanamadı; sayfayı yenileyip tekrar dene.".to_owned())
    } else {
        match apply(&state, session.user, guild_id, &form).await {
            Ok(result) => {
                info!(user = %session.user, guild = %guild_id, kind = %form.tur, id = form.id, decision = %form.karar, ok = result.is_ok(), "Panel: gelen kutusu kararı");
                result
            }
            Err(e) => {
                warn!(guild = %guild_id, kind = %form.tur, id = form.id, error = ?e, "Panel: gelen kutusu kararı uygulanamadı");
                Err("Uygulanamadı; biraz sonra tekrar dene.".to_owned())
            }
        }
    };
    render(&state, &session, guild_id, Some(result)).await
}

/// Panel yöneticisi rolü bu işlemlere yetmez: Discord'daki düğmelerin istediği izin burada da aranır.
async fn may(state: &WebState, user: UserId, guild_id: GuildId, any_of: Permissions) -> bool {
    if state.panel.is_owner(user) {
        return true;
    }
    let Some(member) = fetch_member(state, user, guild_id).await else {
        return false;
    };
    state.cache.guild(guild_id).is_some_and(|g| g.member_permissions(&member).intersects(any_of | Permissions::ADMINISTRATOR))
}

/// İç `Err`: kullanıcıya gösterilecek neden.
async fn apply(state: &WebState, user: UserId, guild_id: GuildId, form: &Decision) -> anyhow::Result<Result<String, String>> {
    let no_permission = |name: &str| Ok(Err(format!("Bunun için Discord'da \"{name}\" iznin olmalı.")));
    let gone = || Ok(Err("Bu kayıt zaten sonuçlandırılmış.".to_owned()));
    let guild = snowflake(guild_id.get())?;
    let accept = form.karar == "onayla";
    let reason: String = form.sebep.trim().chars().take(REASON_MAX).collect();
    let reason = (!reason.is_empty()).then_some(reason);
    let discord = (&state.cache, &*state.http);
    match (form.tur.as_str(), form.karar.as_str()) {
        ("basvuru", "onayla" | "reddet") => {
            if !may(state, user, guild_id, applications::REVIEWERS).await {
                return no_permission("Rolleri Yönet");
            }
            let sql = "SELECT EXISTS (SELECT 1 FROM applications WHERE id = $1 AND guild_id = $2 AND status = 'pending')";
            if !pending_here(&state.db, sql, form.id, guild).await? {
                return gone();
            }
            Ok(Ok(applications::decide(discord, &state.db, form.id, accept, reason, user).await?))
        }
        ("itiraz", "onayla" | "reddet") => {
            if !may(state, user, guild_id, Permissions::BAN_MEMBERS).await {
                return no_permission("Üyeleri Yasakla");
            }
            let sql = "SELECT EXISTS (SELECT 1 FROM ban_appeals WHERE id = $1 AND guild_id = $2 AND status = 'pending')";
            if !pending_here(&state.db, sql, form.id, guild).await? {
                return gone();
            }
            Ok(Ok(appeals::decide(discord, &state.db, form.id, accept, reason, user).await?))
        }
        (REPORT, "sil") => {
            if !may(state, user, guild_id, Permissions::MANAGE_MESSAGES).await {
                return no_permission("Mesajları Yönet");
            }
            let row: Option<(i64, i64)> =
                sqlx::query_as("SELECT channel_id, message_id FROM inbox_items WHERE id = $1 AND guild_id = $2 AND kind = $3 AND message_id IS NOT NULL")
                    .bind(form.id)
                    .bind(guild)
                    .bind(REPORT)
                    .fetch_optional(&state.db)
                    .await?;
            let Some((channel, message)) = row else { return gone() };
            let (channel, message) = (ChannelId::new(u64::try_from(channel)?), MessageId::new(u64::try_from(message)?));
            let already = match delete_message(&state.http, channel, message, user).await {
                Ok(already) => already,
                Err(e) => {
                    warn!(guild = %guild_id, error = %e, "Panel: bildirilen mesaj silinemedi");
                    return Ok(Err("Mesaj silinemedi; botun o kanalda \"Mesajları Yönet\" izni olmalı.".to_owned()));
                }
            };
            close(&state.db, guild_id, REPORT, form.id, false).await?;
            Ok(Ok(if already { "✅ Mesaj zaten silinmiş; bildirim kapatıldı." } else { "✅ Mesaj silindi, bildirim kapatıldı." }.to_owned()))
        }
        (REPORT | CATCH, "kapat") => match close(&state.db, guild_id, &form.tur, form.id, false).await? {
            0 => gone(),
            _ => Ok(Ok("✅ Kayıt kapatıldı.".to_owned())),
        },
        (CATCH, "hepsi") => {
            let count = close(&state.db, guild_id, CATCH, form.id, true).await?;
            Ok(Ok(format!("✅ {count} kayıt kapatıldı.")))
        }
        _ => Ok(Err("Bilinmeyen işlem.".to_owned())),
    }
}

/// `decide` yalnız kimliğe bakar; kayıt başka sunucununsa buradan geçemez.
async fn pending_here(db: &PgPool, sql: &'static str, id: i64, guild: i64) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(sql).bind(id).bind(guild).fetch_one(db).await?)
}

/// Mesajı siler; `true`: mesaj zaten yoktu.
async fn delete_message(http: &Http, channel: ChannelId, message: MessageId, by: UserId) -> anyhow::Result<bool> {
    match http.delete_message(channel, message, Some(&format!("Panel: üye bildirimi ({by})"))).await {
        Ok(()) => Ok(false),
        Err(poise::serenity_prelude::Error::Http(HttpError::UnsuccessfulRequest(r))) if r.status_code.as_u16() == 404 => Ok(true),
        Err(e) => Err(e.into()),
    }
}

/// Kaydı kapatır (siler); `older`: `id` ve öncesindeki hepsi. Kapatılan sayısını döner.
async fn close(db: &PgPool, guild_id: GuildId, kind: &str, id: i64, older: bool) -> anyhow::Result<u64> {
    let count = sqlx::query("DELETE FROM inbox_items WHERE guild_id = $1 AND kind = $2 AND (id = $3 OR ($4 AND id < $3))")
        .bind(snowflake(guild_id.get())?)
        .bind(kind)
        .bind(id)
        .bind(older)
        .execute(db)
        .await?
        .rows_affected();
    if count > 0 {
        changed(guild_id);
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_escape_member_text() {
        let card = Card {
            kind: "basvuru",
            id: 7,
            user: 5,
            title: "📝 <i>Form</i>".to_owned(),
            detail: String::new(),
            fields: vec![("Neden?".to_owned(), "<script>x</script>".to_owned()), (String::new(), " ".to_owned())],
            link: Some((8, 9)),
            at: Utc::now(),
        };
        let html = card_html(GuildId::new(1), "anahtar", &card, &HashMap::from([(5, "<u>ad".to_owned())]));
        assert!(!html.contains("<script>") && !html.contains("<i>") && !html.contains("<u>"));
        assert!(html.contains("https://discord.com/channels/1/8/9") && html.contains("value=\"onayla\""));
        assert!(html.contains("<p class=\"gelen-metin\">—</p>"));
    }

    /// Önizleme veritabanında çalışır: `cargo test live_inbox_items -- --ignored`
    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir"]
    async fn live_inbox_items() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let mut url = reqwest::Url::parse(&std::env::var("DATABASE_URL")?)?;
        url.set_path("axbot_onizleme");
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: url.into(), max_connections: 2 }).await?;
        let (guild, other) = (GuildId::new(77), GuildId::new(78));
        sqlx::query("DELETE FROM inbox_items WHERE guild_id IN (77, 78)").execute(&db).await?;
        let report = |by: u64, message: u64, reason: &'static str| Item {
            author: UserId::new(5),
            report: Some((UserId::new(by), MessageId::new(message))),
            channel: ChannelId::new(9),
            reason,
            content: "kötü\0 söz",
        };
        let catch = |author: u64| Item { author: UserId::new(author), report: None, channel: ChannelId::new(9), reason: "spam", content: "x" };
        assert!(insert(&db, guild, &report(6, 1, "Orta")).await?);
        assert!(!insert(&db, guild, &report(7, 1, "Orta")).await?, "aynı mesaj iki kez");
        assert!(insert(&db, guild, &report(7, 1, "Yüksek")).await?);
        assert!(insert(&db, guild, &report(6, 2, "Orta")).await?);
        assert!(insert(&db, guild, &catch(5)).await?);
        assert!(!insert(&db, guild, &catch(5)).await?, "10 dakika içinde aynı kural");
        assert!(insert(&db, guild, &catch(6)).await?);

        assert_eq!((waiting(&db, guild).await?, waiting(&db, other).await?), (3, 0), "yakalama ve başka sunucu sayılmaz");
        assert_eq!((badge(&db, guild).await, badge(&db, other).await), ("3".to_owned(), String::new()));

        let caught = items(&db, guild, CATCH).await?;
        assert_eq!(caught.len(), 2);
        assert_eq!(close(&db, other, CATCH, caught[0].id, true).await?, 0, "başka sunucu kapatamaz");
        assert_eq!(close(&db, guild, REPORT, caught[0].id, false).await?, 0, "tür uymalı");
        assert!(insert(&db, guild, &catch(8)).await?);
        assert_eq!(close(&db, guild, CATCH, caught[0].id, true).await?, 2, "sonradan gelen kalır");
        assert_eq!(items(&db, guild, CATCH).await?.len(), 1);

        sqlx::query("UPDATE inbox_items SET created_at = now() - interval '8 days' WHERE guild_id = 77").execute(&db).await?;
        purge(&db).await?;
        assert_eq!((items(&db, guild, CATCH).await?.len(), items(&db, guild, REPORT).await?.len()), (0, 3));
        sqlx::query("DELETE FROM inbox_items WHERE guild_id = 77").execute(&db).await?;
        Ok(())
    }
}
