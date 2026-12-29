//! Doğrulama sihirbazı (G6.1): tek tıkla doğrulanmış rolü ve doğrulama kanalını oluşturur, @everyone'ın
//! "Kanalları Görüntüle" iznini kaldırır (rol eski izinleri alır), mevcut üyelere rolü arka planda verir ve
//! doğrulama mesajını yayınlar. Yaptıkları `VerifySetup`'a yazılır; "Geri al" hepsini eski hâline getirir.
//! Sunucuda gerçek değişiklik yaptığı için yalnızca yöneticiler ve onay kutusu işaretliyken çalışır.

use std::fmt::Write as _;

use axum::extract::{Form, Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use futures_util::StreamExt;
use poise::serenity_prelude::{
    self as serenity, ChannelId, ChannelType, CreateChannel, EditRole, GuildId, MessageId, PermissionOverwrite,
    PermissionOverwriteType, Permissions, RoleId,
};
use tracing::{info, warn};

use super::plugins::{checkbox, field, Input, Options};
use super::{auth, is_guild_admin};
use crate::guild_config::Setting;
use crate::verification::VerifySetup;
use crate::web::{escape, WebState};

const REASON: &str = "Panel: doğrulama sihirbazı";
/// Mevcut üyelere rol verme hızı tahmini (Discord rol ekleme sınırı kabaca dakikada ~50).
const PER_MINUTE: u64 = 50;

/// Discord hatasını sayfadaki uyarı koduna çevirir: izin / rol sırası hataları ayrı anlatılır.
fn code(e: &serenity::Error) -> &'static str {
    match e {
        serenity::Error::Http(serenity::HttpError::UnsuccessfulRequest(resp)) if matches!(resp.error.code, 50013 | 50001) => "sz_izin",
        _ => "sz_hata",
    }
}

/// Doğrulama sayfasındaki sihirbaz bölümü (modül formunun içinde; düğmeler `formaction` ile ayrı adrese gider).
pub async fn section(state: &WebState, guild_id: GuildId, options: &Options, verify_role: Option<RoleId>) -> String {
    let record = state.settings.get::<VerifySetup>(&state.db, guild_id).await.map(|r| (*r).clone()).unwrap_or_default();
    let (members, role_name) = state.cache.guild(guild_id).map_or((0, None), |g| {
        (g.member_count, verify_role.and_then(|r| g.roles.get(&r).map(|r| r.name.clone())))
    });
    let minutes = members.div_ceil(PER_MINUTE).max(1);
    let mut steps = String::from("<ol class=\"wz\">");
    let mut step = |done: bool, text: String| {
        let _ = write!(steps, "<li class=\"{}\">{} {}</li>", if done { "ok" } else { "" }, if done { "✅" } else { "⬜" }, text);
    };
    step(
        verify_role.is_some(),
        role_name.map_or_else(|| "Doğrulanmış rolü: yoksa <b>Doğrulanmış</b> adıyla oluşturulur.".to_owned(), |n| format!("Doğrulanmış rolü: <b>@{}</b>", escape(&n))),
    );
    step(record.created_channel.is_some(), "Doğrulama kanalı (herkes görür, yalnızca okur)".to_owned());
    step(record.everyone_before.is_some(), "@everyone'dan <b>Kanalları Görüntüle</b> kaldırıldı; doğrulanmış rolü eski izinleri aldı".to_owned());
    step(record.panel.is_some(), "Doğrula butonlu mesaj yayınlandı".to_owned());
    steps.push_str("</ol>");

    let panel_channel = if record.created_channel.is_some() {
        String::new()
    } else {
        field("Mesajın gideceği kanal (yeni kanal oluşturulmuyorsa)", &options.channel_select("wz_panel_kanal", None), "")
    };
    let undo = if record.is_empty() {
        String::new()
    } else {
        format!(
            "<button class=\"btn ghost\" formaction=\"/panel/sunucu/{guild_id}/dogrulama-sihirbazi\" formmethod=\"post\" name=\"wizard\" value=\"revert\" formnovalidate>\
             Geri al (oluşturulanları sil, izinleri eski hâline getir)</button> "
        )
    };
    let close = if verify_role.is_some() {
        format!(
            "<button class=\"btn ghost\" formaction=\"/panel/sunucu/{guild_id}/dogrulama-sihirbazi\" formmethod=\"post\" name=\"wizard\" value=\"close\" formnovalidate>\
             Yalnızca kapat (hiçbir şeyi silme)</button>"
        )
    } else {
        String::new()
    };
    super::plugins::section(
        "Kurulum sihirbazı",
        format!(
            "<p class=\"note\">Seçtiklerini sırayla sunucuda yapar. Yaptıkları kaydedilir; <b>Geri al</b> hepsini eski hâline getirir \
             (eski izinler saklanır).</p>{steps}"
        ) + &checkbox("wz_kanal", record.created_channel.is_none(), "Doğrulama kanalı oluştur (#doğrulama)")
            + &checkbox("wz_gizle", record.everyone_before.is_none(), "@everyone'ın kanalları görmesini kapat; doğrulanmış rolü bugünkü @everyone izinlerini alsın")
            + &checkbox("wz_ver", false, &format!("Mevcut üyelere rolü ver (~{members} üye, tahmini {minutes} dakika, arka planda)"))
            + &checkbox("wz_yayinla", record.panel.is_none(), "Doğrula butonlu mesajı yayınla")
            + &panel_channel
            + &checkbox("wz_onay", false, "Bu işlemlerin sunucumda rol, kanal ve izin değiştireceğini anlıyorum")
            + &format!(
                "<div class=\"wzbar\"><button formaction=\"/panel/sunucu/{guild_id}/dogrulama-sihirbazi\" formmethod=\"post\" name=\"wizard\" value=\"setup\" formnovalidate>\
                 Sihirbazı çalıştır</button> {undo}{close}</div>\
                 <p class=\"note\">Botun rolü, verilecek rolün üstünde olmalı ve 'Rolleri Yönet', 'Kanalları Yönet' izinleri bulunmalı. \
                 Kendi izinlerine sahip olmadığı bir izni role veremez.</p>"
            ),
    )
}

/// `POST /panel/sunucu/{guild}/dogrulama-sihirbazi`
pub async fn run(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Form(form): Form<Vec<(String, String)>>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return super::pages::forbidden();
    };
    if !is_guild_admin(&state, session.user, guild_id).await {
        return super::pages::forbidden();
    }
    let back = |code: &str| Redirect::to(&format!("/panel/sunucu/{guild_id}/eklenti/dogrulama?durum={code}")).into_response();
    if !form.iter().any(|(k, v)| k == "csrf" && *v == session.csrf) {
        return back("oturum");
    }
    let Some(options) = Options::load(&state, guild_id) else {
        return super::pages::forbidden();
    };
    let input = Input::new(&form, &options);
    let result = match input.raw("wizard") {
        "setup" => setup(&state, guild_id, &input).await,
        "revert" => revert(&state, guild_id).await,
        "close" => close(&state, guild_id).await,
        _ => Err("hata"),
    };
    info!(guild = %guild_id, user = %session.user, action = input.raw("wizard"), result = ?result, "Panel: doğrulama sihirbazı");
    back(result.unwrap_or_else(|e| e))
}

async fn save(state: &WebState, guild_id: GuildId, record: &VerifySetup) -> Result<(), &'static str> {
    state.settings.set(&state.db, guild_id, record.clone()).await.map_err(|e| {
        warn!(guild = %guild_id, error = ?e, "Panel: sihirbaz kaydı yazılamadı");
        "hata"
    })
}

async fn setup(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<&'static str, &'static str> {
    if !input.checked("wz_onay") {
        return Err("sz_onay");
    }
    let mut record = state.settings.get::<VerifySetup>(&state.db, guild_id).await.map(|r| (*r).clone()).map_err(|_| "hata")?;
    // Adımlar yarıda kalsa da yapılanlar kaydedilir; "Geri al" onları da kaldırır.
    let outcome = steps(state, guild_id, input, &mut record).await;
    save(state, guild_id, &record).await?;
    outcome
}

async fn steps(state: &WebState, guild_id: GuildId, input: &Input<'_>, record: &mut VerifySetup) -> Result<&'static str, &'static str> {
    let http = &state.http;
    let cfg = state.configs.get(&state.db, guild_id).await.map_err(|_| "hata")?;
    // 1. Rol: seçili değilse oluşturulur ve doğrulama ayarına yazılır.
    let role = match cfg.verify_role {
        Some(role) => role,
        None => {
            let created = guild_id
                .create_role(http, EditRole::new().name("Doğrulanmış").permissions(Permissions::empty()).audit_log_reason(REASON))
                .await
                .map_err(|e| code(&e))?;
            record.created_role = Some(created.id.get());
            state.configs.set(&state.db, guild_id, Setting::Verify(Some(created.id), cfg.verify_math)).await.map_err(|_| "hata")?;
            created.id
        }
    };
    // 2. Kanal: herkes görür ve okur, yazamaz; doğrulanan üye artık görmez.
    if input.checked("wz_kanal") && record.created_channel.is_none() {
        let everyone = guild_id.everyone_role();
        let overwrites = vec![
            PermissionOverwrite {
                allow: Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY,
                deny: Permissions::SEND_MESSAGES | Permissions::ADD_REACTIONS | Permissions::CREATE_PUBLIC_THREADS,
                kind: PermissionOverwriteType::Role(everyone),
            },
            PermissionOverwrite { allow: Permissions::empty(), deny: Permissions::VIEW_CHANNEL, kind: PermissionOverwriteType::Role(role) },
            // @everyone yazamaz: botun kendi izni olmazsa doğrulama mesajını o da gönderemezdi.
            PermissionOverwrite {
                allow: Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS,
                deny: Permissions::empty(),
                kind: PermissionOverwriteType::Member(state.cache.current_user().id),
            },
        ];
        let channel = guild_id
            .create_channel(http, CreateChannel::new("doğrulama").kind(ChannelType::Text).permissions(overwrites).audit_log_reason(REASON))
            .await
            .map_err(|e| code(&e))?;
        record.created_channel = Some(channel.id.get());
    }
    // 3. İzinler: önce rol @everyone'ın izinlerini alır, sonra @everyone görmeyi kaybeder (kimse kilitli kalmasın).
    // Eski izinler değiştirmeden ÖNCE kaydedilir: istek yarıda kalsa da "Geri al" onları bilir, sihirbaz da kaldığı yerden sürer.
    if input.checked("wz_gizle") {
        let (now, current) = state
            .cache
            .guild(guild_id)
            .and_then(|g| Some((g.roles.get(&guild_id.everyone_role())?.permissions, g.roles.get(&role)?.permissions)))
            .ok_or("hata")?;
        if record.everyone_before.is_none() || now.contains(Permissions::VIEW_CHANNEL) {
            let everyone = record.everyone_before.map_or(now, Permissions::from_bits_truncate);
            record.everyone_before = Some(everyone.bits());
            record.role_before.get_or_insert(current.bits());
            save(state, guild_id, record).await?;
            guild_id
                .edit_role(http, role, EditRole::new().permissions(current | everyone).audit_log_reason(REASON))
                .await
                .map_err(|e| code(&e))?;
            guild_id
                .edit_role(http, guild_id.everyone_role(), EditRole::new().permissions(everyone - Permissions::VIEW_CHANNEL).audit_log_reason(REASON))
                .await
                .map_err(|e| code(&e))?;
        }
    }
    // 4. Doğrula butonlu mesaj.
    if input.checked("wz_yayinla") && record.panel.is_none() {
        let channel = match record.created_channel {
            Some(id) => ChannelId::new(id),
            None => input.channel("wz_panel_kanal")?.ok_or("sz_kanal")?,
        };
        let message = channel.send_message(http, crate::verification::panel_message(cfg.verify_math)).await.map_err(|e| code(&e))?;
        record.panel = Some((channel.get(), message.id.get()));
    }
    // 5. Mevcut üyeler: arka planda (Discord hız sınırını serenity bekler).
    if input.checked("wz_ver") {
        let http = state.http.clone();
        tokio::spawn(async move {
            let (mut given, mut failed, mut unread) = (0u32, 0u32, 0u32);
            let mut members = std::pin::pin!(guild_id.members_iter(&http));
            while let Some(member) = members.next().await {
                // Rolü almayan üye kanalları göremez: okunamayan sayfa yeniden istenir.
                let member = match member {
                    Ok(member) => member,
                    Err(_) if unread < 10 => {
                        unread += 1;
                        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                        continue;
                    }
                    Err(e) => {
                        warn!(guild = %guild_id, given, error = %e, "Doğrulama sihirbazı: üye listesi okunamadı; kalan üyelere rol verilmedi");
                        return;
                    }
                };
                if member.user.bot || member.roles.contains(&role) {
                    continue;
                }
                match crate::net::twice(|| http.add_member_role(guild_id, member.user.id, role, Some(REASON))).await {
                    Ok(()) => given += 1,
                    Err(_) => failed += 1,
                }
            }
            info!(guild = %guild_id, given, failed, "Doğrulama sihirbazı: mevcut üyelere rol verildi");
        });
    }
    Ok(if input.checked("wz_ver") { "sz_ok_arka" } else { "sz_ok" })
}

/// Silme sonucu: zaten yoksa da tamamdır.
fn removed<T>(result: serenity::Result<T>) -> Result<(), &'static str> {
    match result {
        Err(e) if !crate::net::missing(&e) => Err(code(&e)),
        _ => Ok(()),
    }
}

async fn revert(state: &WebState, guild_id: GuildId) -> Result<&'static str, &'static str> {
    let http = &state.http;
    let mut record = state.settings.get::<VerifySetup>(&state.db, guild_id).await.map(|r| (*r).clone()).map_err(|_| "hata")?;
    let result = async {
        if let Some(bits) = record.everyone_before {
            guild_id
                .edit_role(http, guild_id.everyone_role(), EditRole::new().permissions(Permissions::from_bits_truncate(bits)).audit_log_reason(REASON))
                .await
                .map_err(|e| code(&e))?;
            record.everyone_before = None;
        }
        if let Some(role) = record.created_role {
            // Silinemeyen rol kayıtta kalır; "Geri al" yeniden kullanılabilir.
            removed(guild_id.delete_role(http, RoleId::new(role)).await)?;
            let math = state.configs.get(&state.db, guild_id).await.map(|c| c.verify_math).unwrap_or(false);
            state.configs.set(&state.db, guild_id, Setting::Verify(None, math)).await.map_err(|_| "hata")?;
            record.created_role = None;
            record.role_before = None;
        } else if let Some(bits) = record.role_before {
            if let Some(role) = state.configs.get(&state.db, guild_id).await.ok().and_then(|c| c.verify_role) {
                guild_id
                    .edit_role(http, role, EditRole::new().permissions(Permissions::from_bits_truncate(bits)).audit_log_reason(REASON))
                    .await
                    .map_err(|e| code(&e))?;
            }
            record.role_before = None;
        }
        if let Some((channel, message)) = record.panel {
            removed(ChannelId::new(channel).delete_message(http, MessageId::new(message)).await)?;
            record.panel = None;
        }
        if let Some(channel) = record.created_channel {
            removed(ChannelId::new(channel).delete(http).await)?;
            record.created_channel = None;
        }
        Ok("sz_geri")
    }
    .await;
    save(state, guild_id, &record).await?;
    result
}

async fn close(state: &WebState, guild_id: GuildId) -> Result<&'static str, &'static str> {
    let math = state.configs.get(&state.db, guild_id).await.map(|c| c.verify_math).map_err(|_| "hata")?;
    state.configs.set(&state.db, guild_id, Setting::Verify(None, math)).await.map_err(|_| "hata")?;
    Ok("sz_kapat")
}
