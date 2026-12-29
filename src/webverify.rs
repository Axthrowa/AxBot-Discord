//! Web doğrulama: Discord'daki Doğrula butonu kişiye özel, 10 dakikalık bir bağlantı verir; doğrulama web
//! sayfasında biter. Sayfa tarayıcıya rastgele bir tanıtıcı çerez koyar. Çerezin ve IP'nin sunucuya özel, tuzlu
//! SHA-256 özeti 30 gün tutulur (ham değer saklanmaz); aynı özet başka bir hesapta görülürse olay kayıt kanalına
//! "olası alt hesap" uyarısı gider. Karar yetkilinindir: rol yine verilir.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::{self as serenity, CreateAllowedMentions, CreateEmbed, CreateMessage, GuildId, UserId};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::config::TrustedProxy;
use crate::data::Data;
use crate::db::snowflake;
use crate::web::{escape, page, WebState};

const TOKEN_TTL_SECS: u64 = 600;
const COOKIE: &str = "axv";
const KEEP_DAYS: u32 = 30;

fn token_key(token: &str) -> String {
    format!("verify:web:{token}")
}

/// Web doğrulama açıksa ve panelin internetten erişilen adresi varsa kişiye özel bağlantı; yoksa `None`
/// (o zaman Discord içindeki buton doğrulaması kullanılır).
pub async fn link_for(data: &Data, guild_id: GuildId, user: UserId) -> Option<String> {
    let on = data.settings.get::<crate::cards::WelcomeSettings>(&data.db, guild_id).await.is_ok_and(|s| s.web_verify);
    let base = data.public_url.public().filter(|_| on)?;
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let mut conn = data.redis.clone();
    let stored: redis::RedisResult<()> =
        redis::cmd("SET").arg(token_key(&token)).arg(format!("{guild_id}:{user}")).arg("EX").arg(TOKEN_TTL_SECS).query_async(&mut conn).await;
    match stored {
        Ok(()) => Some(format!("{base}/dogrula/{token}")),
        Err(e) => {
            warn!(error = %e, "Web doğrulama bağlantısı oluşturulamadı");
            None
        }
    }
}

/// Anahtarın sahibi. `take`: tek kullanımlık; okununca silinir.
async fn owner(state: &WebState, token: &str, take: bool) -> Option<(GuildId, UserId)> {
    if token.len() != 64 || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut conn = state.redis.clone();
    let raw: Option<String> = redis::cmd(if take { "GETDEL" } else { "GET" }).arg(token_key(token)).query_async(&mut conn).await.ok()?;
    let (guild, user) = raw?.split_once(':').and_then(|(g, u)| Some((g.parse::<u64>().ok()?, u.parse::<u64>().ok()?)))?;
    Some((GuildId::new(guild), UserId::new(user)))
}

fn device_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(&format!("{COOKIE}=")).map(str::to_owned))
        .find(|id| id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Yerel ya da özel ağ adresi mi (tünel/vekil konteyneri, aynı bilgisayar)?
fn is_internal(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// İstemcinin gerçek IP'si. `x-forwarded-for` hiçbir zaman okunmaz (istemci kendisi yazabilir).
/// - Cloudflare: `cf-connecting-ip`, yalnızca bağlantı yerel/özel ağdan (tünel konteyneri) geliyorsa;
///   doğrudan internetten gelen istekteki başlık sahtedir, yok sayılır.
/// - Vekil yok: bağlantının kendi adresi. Yerel/özel adres (önde ters vekil) iz sayılmaz; yoksa herkes aynı
///   IP'yi paylaşır ve sahte "alt hesap" uyarısı çıkar.
fn client_ip(headers: &HeaderMap, peer: SocketAddr, proxy: TrustedProxy) -> Option<String> {
    let peer = peer.ip().to_canonical();
    let ip = match proxy {
        TrustedProxy::Cloudflare if is_internal(peer) => {
            headers.get("cf-connecting-ip")?.to_str().ok()?.trim().parse::<IpAddr>().ok()?.to_canonical()
        }
        TrustedProxy::Cloudflare => return None,
        TrustedProxy::None => peer,
    };
    (!is_internal(ip)).then(|| ip.to_string())
}

/// Özetlerin tuzu: ilk kullanımda rastgele üretilir, Redis'te kalıcı tutulur.
async fn salt(state: &WebState) -> anyhow::Result<String> {
    let mut conn = state.redis.clone();
    let _: Option<String> = redis::cmd("SET").arg("verify:salt").arg(uuid::Uuid::new_v4().simple().to_string()).arg("NX").query_async(&mut conn).await?;
    Ok(redis::cmd("GET").arg("verify:salt").query_async(&mut conn).await?)
}

fn digest(salt: &str, guild_id: GuildId, value: &str) -> String {
    let hash = Sha256::digest(format!("{salt}:{guild_id}:{value}").as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// İzleri kaydeder; aynı izi taşıyan diğer üyeleri ve eşleşen iz türlerini döner.
async fn record(state: &WebState, guild_id: GuildId, user: UserId, marks: &[(&'static str, String)]) -> anyhow::Result<BTreeMap<u64, Vec<&'static str>>> {
    let (guild, member) = (snowflake(guild_id.get())?, snowflake(user.get())?);
    sqlx::query("DELETE FROM verify_marks WHERE created_at < now() - make_interval(days => $1)").bind(i32::try_from(KEEP_DAYS)?).execute(&state.db).await?;
    let mut others: BTreeMap<u64, Vec<&'static str>> = BTreeMap::new();
    for (kind, hash) in marks {
        let found: Vec<i64> = sqlx::query_scalar("SELECT DISTINCT user_id FROM verify_marks WHERE guild_id = $1 AND kind = $2 AND hash = $3 AND user_id <> $4")
            .bind(guild)
            .bind(kind)
            .bind(hash)
            .bind(member)
            .fetch_all(&state.db)
            .await?;
        for id in found {
            others.entry(id.unsigned_abs()).or_default().push(kind);
        }
        sqlx::query(
            "INSERT INTO verify_marks (guild_id, user_id, kind, hash) VALUES ($1, $2, $3, $4)
             ON CONFLICT (guild_id, user_id, kind, hash) DO UPDATE SET created_at = now()",
        )
        .bind(guild)
        .bind(member)
        .bind(kind)
        .bind(hash)
        .execute(&state.db)
        .await?;
    }
    Ok(others)
}

fn kind_label(kind: &str) -> &'static str {
    if kind == "cihaz" { "aynı tarayıcı" } else { "aynı IP" }
}

async fn warn_staff(state: &WebState, guild_id: GuildId, user: UserId, others: &BTreeMap<u64, Vec<&'static str>>) {
    let Some(channel) = state.configs.get(&state.db, guild_id).await.ok().and_then(|cfg| cfg.event_log_channel) else { return };
    let lines: Vec<String> = others
        .iter()
        .take(10)
        .map(|(id, kinds)| format!("<@{id}> — {}", kinds.iter().map(|k| kind_label(k)).collect::<Vec<_>>().join(", ")))
        .collect();
    let embed = CreateEmbed::new()
        .title("⚠️ Olası alt hesap")
        .description(format!(
            "<@{user}> web doğrulamasını geçti; şu hesaplarla iz paylaşıyor:\n{}\n\nAynı IP aile, okul ya da mobil ağ da olabilir; aynı tarayıcı daha güçlü bir işarettir.",
            lines.join("\n")
        ))
        .colour(serenity::Colour::ORANGE)
        .footer(serenity::CreateEmbedFooter::new(format!("Kullanıcı ID: {user}")))
        .timestamp(serenity::Timestamp::now());
    let message = CreateMessage::new().embed(embed).allowed_mentions(CreateAllowedMentions::new());
    if let Err(e) = channel.send_message(&state.http, message).await {
        warn!(guild = %guild_id, error = %e, "Alt hesap uyarısı gönderilemedi");
    }
}

fn expired() -> Response {
    let body = "<p>Bu doğrulama bağlantısı geçersiz ya da süresi dolmuş (10 dakika geçerli, tek kullanımlık). Discord'da <b>Doğrula</b> butonuna tekrar bas.</p>";
    (StatusCode::NOT_FOUND, Html(page("Bağlantı geçersiz", body))).into_response()
}

fn guild_name(state: &WebState, guild_id: GuildId) -> String {
    state.cache.guild(guild_id).map_or_else(|| "sunucu".to_owned(), |g| g.name.clone())
}

/// `GET /dogrula/{anahtar}`: onay sayfası; tarayıcıda tanıtıcı çerez yoksa koyar. Anahtarı harcamaz.
pub async fn show(State(state): State<WebState>, Path(token): Path<String>, headers: HeaderMap) -> Response {
    let Some((guild_id, _)) = owner(&state, &token, false).await else { return expired() };
    let body = format!(
        r#"<p class="lead"><b>{guild}</b> sunucusuna erişmek için doğrulamayı tamamla.</p>
        <form method="post"><button type="submit">✅ Doğrula</button></form>
        <p class="note">Bu bağlantı sana özel ve tek kullanımlık; kimseyle paylaşma. Sahte hesaplara karşı tarayıcına bir tanıtıcı çerez
        konur; çerezin ve IP adresinin yalnızca özeti 30 gün tutulur. <a href="/gizlilik">Gizlilik</a></p>"#,
        guild = escape(&guild_name(&state, guild_id)),
    );
    let mut response = Html(page("Doğrulama", &body)).into_response();
    if device_id(&headers).is_none() {
        let cookie = format!(
            "{COOKIE}={}; Max-Age={}; Path=/dogrula; HttpOnly; Secure; SameSite=Lax",
            uuid::Uuid::new_v4().simple(),
            u64::from(KEEP_DAYS) * 86_400
        );
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
    }
    response
}

/// `POST /dogrula/{anahtar}`: anahtarı harcar, izleri kaydeder, rolü verir ve eşleşme varsa yetkiliye bildirir.
pub async fn submit(
    State(state): State<WebState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some((guild_id, user)) = owner(&state, &token, true).await else { return expired() };
    let role = match state.configs.get(&state.db, guild_id).await {
        Ok(cfg) => cfg.verify_role,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Web doğrulama: ayar okunamadı");
            let body = "<p>Şu an doğrulanamadı. Biraz sonra Discord'da <b>Doğrula</b> butonuna tekrar bas.</p>";
            return (StatusCode::SERVICE_UNAVAILABLE, Html(page("Doğrulanamadı", body))).into_response();
        }
    };
    let Some(role) = role else {
        return Html(page("Doğrulama kapalı", "<p>Bu sunucuda doğrulama şu an kapalı.</p>")).into_response();
    };

    let mut marks = Vec::new();
    match salt(&state).await {
        Ok(salt) => {
            if let Some(id) = device_id(&headers) {
                marks.push(("cihaz", digest(&salt, guild_id, &id)));
            }
            if let Some(ip) = client_ip(&headers, peer, state.trusted_proxy) {
                marks.push(("ip", digest(&salt, guild_id, &ip)));
            }
        }
        Err(e) => warn!(error = %e, "Web doğrulama: tuz okunamadı; iz kaydedilmedi"),
    }
    let others = match record(&state, guild_id, user, &marks).await {
        Ok(others) => others,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Web doğrulama: iz kaydedilemedi");
            BTreeMap::new()
        }
    };

    let result = crate::verification::grant(&state.cache, &state.http, guild_id, user, role).await;
    let ok = result.starts_with('✅');
    if ok && !others.is_empty() {
        warn_staff(&state, guild_id, user, &others).await;
    }
    let body = if ok {
        "<p class=\"lead\">✅ Doğrulandın! Discord'a dönebilirsin; kanallar şimdi görünür.</p>".to_owned()
    } else {
        // Sonuç metni Discord biçiminde; rol etiketi gibi parçalar sayfada anlamsız, yalnızca nedeni gösterilir.
        format!("<p>{}</p>", escape(&result.replace("**", "")))
    };
    Html(page(if ok { "Doğrulandı" } else { "Doğrulanamadı" }, &body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cookie_and_hashes_per_guild() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_static("a=1; axv=0123456789abcdef0123456789abcdef"));
        assert_eq!(device_id(&headers).as_deref(), Some("0123456789abcdef0123456789abcdef"));
        headers.insert(header::COOKIE, HeaderValue::from_static("axv=<script>"));
        assert_eq!(device_id(&headers), None);

        let (a, b) = (GuildId::new(1), GuildId::new(2));
        assert_eq!(digest("s", a, "x"), digest("s", a, "x"));
        assert_ne!(digest("s", a, "x"), digest("s", b, "x"));
        assert_eq!(digest("s", a, "x").len(), 64);
    }

    #[test]
    fn spoofed_ip_headers_are_ignored() -> Result<(), Box<dyn std::error::Error>> {
        let tunnel: SocketAddr = "172.18.0.5:41000".parse()?;
        let public: SocketAddr = "198.51.100.9:52000".parse()?;
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.7"));
        headers.insert("cf-connecting-ip", HeaderValue::from_static("203.0.113.8"));

        // Tünel konteynerinden gelen istekte Cloudflare'in başlığı geçerli; x-forwarded-for hiç okunmaz.
        assert_eq!(client_ip(&headers, tunnel, TrustedProxy::Cloudflare).as_deref(), Some("203.0.113.8"));
        // İnternetten doğrudan gelen istek başlığı kendisi yazmış: yok sayılır.
        assert_eq!(client_ip(&headers, public, TrustedProxy::Cloudflare), None);
        // Vekil yok: başlıklar ne olursa olsun bağlantının kendi adresi.
        assert_eq!(client_ip(&headers, public, TrustedProxy::None).as_deref(), Some("198.51.100.9"));
        // Önde ters vekil varken bütün istekler yerelden gelir: ortak IP iz sayılmaz.
        assert_eq!(client_ip(&headers, tunnel, TrustedProxy::None), None);

        // Bozuk ya da özel ağ adresi taşıyan Cloudflare başlığı iz sayılmaz.
        headers.insert("cf-connecting-ip", HeaderValue::from_static("yanlis"));
        assert_eq!(client_ip(&headers, tunnel, TrustedProxy::Cloudflare), None);
        headers.insert("cf-connecting-ip", HeaderValue::from_static("10.1.2.3"));
        assert_eq!(client_ip(&headers, tunnel, TrustedProxy::Cloudflare), None);
        Ok(())
    }

    #[test]
    fn trusted_proxy_defaults_follow_tunnel() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(TrustedProxy::parse(None, true)?, TrustedProxy::Cloudflare);
        assert_eq!(TrustedProxy::parse(None, false)?, TrustedProxy::None);
        assert_eq!(TrustedProxy::parse(Some("NONE"), true)?, TrustedProxy::None);
        assert!(TrustedProxy::parse(Some("caddy"), false).is_err());
        Ok(())
    }
}
