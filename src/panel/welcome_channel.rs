//! Karşılama kanalı (G6.2): salt okunur bir `#hoş-geldin` kanalına sıralı bilgi mesajları (karşılama, kurallar,
//! yetkililer, bağlantılar, davet, serbest). "Yayınla" mesajları sırayla gönderir; sonraki yayınlarda aynı mesajları
//! düzenler (sıra ya da sayı değiştiyse eskileri silip baştan gönderir). Gönderilen mesaj kimlikleri ayarda tutulur.

use std::fmt::Write as _;

use axum::extract::{Form, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use poise::serenity_prelude::{
    ChannelId, ChannelType, CreateActionRow, CreateButton, CreateChannel, CreateEmbed, CreateInvite, CreateMessage, EditMessage,
    GuildId, MessageId, PermissionOverwrite, PermissionOverwriteType, Permissions, RoleId,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::auth;
use super::is_guild_admin;
use super::pages::{forbidden, layout, GuildNav, Nav, Page};
use super::plugins::{checkbox, field, form_preview, section, Input, Options};
use crate::settings::PluginConfig;
use crate::web::{escape, WebState};

pub const ROWS: usize = 6;
const TEXT_MAX: usize = 3000;
const MAX_LINKS: usize = 5;
const MAX_STAFF: usize = 40;

/// Öğe türleri: (kod, ad, varsayılan başlık).
pub const KINDS: [(&str, &str, &str); 6] = [
    ("karsilama", "👋 Karşılama", "👋 Hoş geldin!"),
    ("kurallar", "📜 Kurallar", "📜 Sunucu kuralları"),
    ("yetkililer", "🛡️ Yetkililer", "🛡️ Yetkili ekibi"),
    ("baglantilar", "🔗 Bağlantılar", "🔗 Bağlantılarımız"),
    ("davet", "✉️ Davet", "✉️ Arkadaşlarını davet et"),
    ("serbest", "📝 Serbest", ""),
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub kind: String,
    pub title: String,
    pub text: String,
    pub image: Option<String>,
    /// Yetkililer öğesi: üyeleri listelenecek rol.
    pub role: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WelcomeChannel {
    pub channel: Option<u64>,
    pub items: Vec<Item>,
    /// Son yayının mesajları (öğe sırasıyla).
    pub messages: Vec<u64>,
    /// Davet öğesinin kalıcı davet kodu (bir kez üretilir).
    pub invite: Option<String>,
}

impl PluginConfig for WelcomeChannel {
    const KEY: &'static str = "welcome_channel";
}

fn kind_name(kind: &str) -> &'static str {
    KINDS.iter().find(|(k, ..)| *k == kind).map_or("", |(_, name, _)| name)
}

fn default_title(kind: &str) -> &'static str {
    KINDS.iter().find(|(k, ..)| *k == kind).map_or("", |(.., title)| title)
}

/// `Ad | https://…` satırları; geçersiz satırlar atlanır.
fn links(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (label, url) = line.split_once('|')?;
            let (label, url) = (label.trim(), url.trim());
            (!label.is_empty() && url.starts_with("https://") && !url.contains(char::is_whitespace)).then(|| (label.chars().take(80).collect(), url.to_owned()))
        })
        .take(MAX_LINKS)
        .collect()
}

/// Bir öğenin Discord mesajı. `staff`: yetkililer öğesinde rolün üyeleri; `invite`: davet adresi.
fn build(item: &Item, colour: u32, guild_name: &str, staff: &[u64], invite: Option<&str>) -> (CreateEmbed, Vec<CreateActionRow>) {
    let title = if item.title.is_empty() { default_title(&item.kind).to_owned() } else { item.title.clone() };
    let mut description = item.text.replace("{sunucu}", guild_name);
    let mut buttons = Vec::new();
    match item.kind.as_str() {
        "yetkililer" => {
            let list: Vec<String> = staff.iter().take(MAX_STAFF).map(|id| format!("• <@{id}>")).collect();
            if !list.is_empty() {
                if !description.is_empty() {
                    description.push_str("\n\n");
                }
                description.push_str(&list.join("\n"));
            }
        }
        "baglantilar" => {
            // Bağlantı satırları butona dönüşür; diğer satırlar metin olarak kalır.
            let found = links(&item.text);
            description = item.text.lines().filter(|l| links(l).is_empty()).collect::<Vec<_>>().join("\n").replace("{sunucu}", guild_name);
            buttons = found.into_iter().map(|(label, url)| CreateButton::new_link(url).label(label)).collect();
        }
        "davet" => {
            if let Some(url) = invite {
                if !description.is_empty() {
                    description.push_str("\n\n");
                }
                description.push_str(url);
                buttons.push(CreateButton::new_link(url).label("Davet bağlantısı").emoji('✉'));
            }
        }
        _ => {}
    }
    let mut embed = CreateEmbed::new().colour(colour);
    if !title.is_empty() {
        embed = embed.title(title.replace("{sunucu}", guild_name));
    }
    if !description.trim().is_empty() {
        embed = embed.description(description);
    }
    if let Some(image) = &item.image {
        embed = embed.image(image);
    }
    let rows = if buttons.is_empty() { Vec::new() } else { vec![CreateActionRow::Buttons(buttons)] };
    (embed, rows)
}

#[derive(Deserialize)]
pub struct Durum {
    durum: Option<String>,
}

fn flash(code: &str) -> &'static str {
    match code {
        "kaydedildi" => "<div class=\"flash ok\">✅ Kaydedildi. Discord'a göndermek için Yayınla'ya bas.</div>",
        "yayinlandi" => "<div class=\"flash ok\">✅ Yayınlandı. Değiştirince tekrar Yayınla: aynı mesajlar güncellenir.</div>",
        "kanal" => "<div class=\"flash err\">❌ Bir kanal seç ya da \"benim için oluştur\"u işaretle.</div>",
        "bos" => "<div class=\"flash err\">❌ En az bir öğe ekle.</div>",
        "adres" => "<div class=\"flash err\">❌ Resim adresi https ile başlamalı.</div>",
        "metin" => "<div class=\"flash err\">❌ Bir öğenin metni çok uzun (en fazla 3000 karakter).</div>",
        "rol" => "<div class=\"flash err\">❌ Yetkililer öğesi için bir rol seç.</div>",
        "gonder" => "<div class=\"flash err\">❌ Discord'a gönderilemedi. Botun o kanalda 'Mesaj Gönder', 'Bağlantı Yerleştir' ve 'Kanalları Yönet' izni var mı?</div>",
        "oturum" => "<div class=\"flash err\">❌ Oturum doğrulanamadı; sayfayı yenileyip tekrar dene.</div>",
        "hata" => "<div class=\"flash err\">❌ Kaydedilemedi; biraz sonra tekrar dene.</div>",
        _ => "",
    }
}

fn row_html(i: usize, item: &Item, options: &Options) -> String {
    let mut kinds = String::from("<option value=\"\">— Boş —</option>");
    for (code, name, _) in KINDS {
        let _ = write!(kinds, "<option value=\"{code}\"{}>{name}</option>", if item.kind == code { " selected" } else { "" });
    }
    let role = Options::select(&format!("wc_role_{i}"), &options.all_roles, "@ ", item.role, "— Rol seç —");
    format!(
        "<fieldset class=\"wcrow\"><legend>{n}. öğe</legend>\
         <div class=\"grid\">{kind}{title}</div>{text}<div class=\"grid\">{image}{role}</div></fieldset>",
        n = i + 1,
        kind = field("Tür", &format!("<select name=\"wc_kind_{i}\">{kinds}</select>"), ""),
        title = field("Başlık", &format!("<input name=\"wc_title_{i}\" maxlength=\"200\" value=\"{}\" placeholder=\"Boşsa türün başlığı\">", escape(&item.title)), ""),
        text = field(
            "Metin",
            &format!("<textarea name=\"wc_text_{i}\" rows=\"4\" maxlength=\"{TEXT_MAX}\">{}</textarea>", escape(&item.text)),
            "{sunucu} sunucu adıyla değişir. Bağlantılar türünde her satır: <code>Ad | https://…</code> (en fazla 5 buton).",
        ),
        image = field("Afiş / resim adresi", &format!("<input name=\"wc_image_{i}\" type=\"url\" maxlength=\"300\" value=\"{}\" placeholder=\"https://…\">", escape(item.image.as_deref().unwrap_or_default())), "GIF de olur; Discord gösterir."),
        role = field("Yetkili rolü (yalnız Yetkililer)", &role, "Rolün üyeleri yayın anında listelenir."),
    )
}

/// `GET /panel/sunucu/{guild}/karsilama-kanali`
pub async fn page(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Query(durum): Query<Durum>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !is_guild_admin(&state, session.user, guild_id).await {
        return forbidden();
    }
    let Some(options) = Options::load(&state, guild_id) else {
        return forbidden();
    };
    let settings = state.settings.get::<WelcomeChannel>(&state.db, guild_id).await.map(|s| (*s).clone()).unwrap_or_default();
    let mut items = settings.items.clone();
    if items.is_empty() {
        // İlk açılışta önerilen düzen.
        items = vec![
            Item { kind: "karsilama".into(), text: "**{sunucu}** sunucusuna hoş geldin! Aşağıda kuralları ve bağlantıları bulabilirsin.".into(), ..Item::default() },
            Item { kind: "kurallar".into(), text: "1. Saygılı ol.\n2. Spam yapma.\n3. Reklam yasak.".into(), ..Item::default() },
            Item { kind: "davet".into(), text: "Arkadaşlarını da çağır:".into(), ..Item::default() },
        ];
    }
    items.resize(ROWS, Item::default());
    let rows: String = items.iter().enumerate().map(|(i, item)| row_html(i, item, &options)).collect();
    let published = if settings.messages.is_empty() {
        "<span class=\"badge b-off\">YAYINLANMADI</span>".to_owned()
    } else {
        format!("<span class=\"badge\">YAYINDA · {} mesaj</span>", settings.messages.len())
    };
    let form = format!(
        "<form method=\"post\" data-yerinde action=\"/panel/sunucu/{guild_id}/karsilama-kanali\"><input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">{pv}{kanal}{rows}\
         <div class=\"savebar\"><button class=\"ghost\">Kaydet</button> <button name=\"yayinla\" value=\"1\" data-yerinde>Kaydet ve yayınla</button></div></form>",
        csrf = escape(&session.csrf),
        pv = form_preview("karsilama-kanali"),
        kanal = section(
            "Kanal",
            field("Mesajların gideceği kanal", &options.channel_select("wc_channel", settings.channel.map(ChannelId::new)), "Kanal salt okunur olmalı: üyeler görür, yazamaz.")
                + &checkbox("wc_create", settings.channel.is_none(), "Benim için oluştur: #hoş-geldin (herkes görür, yalnız bot yazar)")
                + &format!("<p class=\"note\">Durum: {published}. Öğeler yukarıdan aşağı bu sırayla gönderilir; boş türdeki satırlar atlanır.</p>"),
        ),
    );
    let preview = super::plugins::message_preview(&state, &session, &options.guild_name, guild_id, "karsilama-kanali").await;
    let body = format!(
        "<p><a href=\"/panel/sunucu/{guild_id}/eklenti/karsilama\">← Karşılama</a></p><h1>Karşılama kanalı</h1>\
         <p class=\"sub\">Yeni üyelerin ilk gördüğü kanal: karşılama, kurallar, yetkililer, bağlantılar ve davet.</p>{}\
         <div class=\"mgrid\"><div class=\"mform\">{form}</div>{preview}</div>",
        flash(durum.durum.as_deref().unwrap_or_default())
    );
    let nav = GuildNav { id: guild_id, name: &options.guild_name, active: "karsilama" };
    Html(layout(&state, &session, Nav::Home, Some(nav), Page { title: "Karşılama kanalı", body }).await).into_response()
}

fn parse(input: &Input<'_>) -> Result<Vec<Item>, &'static str> {
    let mut items = Vec::new();
    for i in 0..ROWS {
        let kind = input.raw(&format!("wc_kind_{i}"));
        if kind.is_empty() {
            continue;
        }
        if kind_name(kind).is_empty() {
            return Err("hata");
        }
        let text = input.raw(&format!("wc_text_{i}")).trim().to_owned();
        if text.chars().count() > TEXT_MAX {
            return Err("metin");
        }
        let image = input.raw(&format!("wc_image_{i}")).trim();
        if !image.is_empty() && (!image.starts_with("https://") || image.contains(char::is_whitespace) || image.len() > 300) {
            return Err("adres");
        }
        let role = input.id(&format!("wc_role_{i}"), &input.options.all_roles, "rol")?;
        if kind == "yetkililer" && role.is_none() {
            return Err("rol");
        }
        items.push(Item {
            kind: kind.to_owned(),
            title: input.raw(&format!("wc_title_{i}")).trim().chars().take(200).collect(),
            text,
            image: (!image.is_empty()).then(|| image.to_owned()),
            role,
        });
    }
    if items.is_empty() {
        return Err(input.at("wc_kind_0", "bos"));
    }
    Ok(items)
}

/// `POST /panel/sunucu/{guild}/karsilama-kanali`
pub async fn save(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Form(form): Form<Vec<(String, String)>>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !is_guild_admin(&state, session.user, guild_id).await {
        return forbidden();
    }
    let Some(options) = Options::load(&state, guild_id) else {
        return forbidden();
    };
    let input = Input::new(&form, &options);
    let code = if input.raw("csrf") == session.csrf { apply(&state, guild_id, &input).await.unwrap_or_else(|e| e) } else { "oturum" };
    info!(guild = %guild_id, user = %session.user, code, "Panel: karşılama kanalı");
    let field = input.culprit(code).map_or_else(String::new, |f| format!("&alan={f}"));
    Redirect::to(&format!("/panel/sunucu/{guild_id}/karsilama-kanali?durum={code}{field}")).into_response()
}

async fn apply(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<&'static str, &'static str> {
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Panel: karşılama kanalı kaydedilemedi");
        "hata"
    };
    let mut settings = state.settings.get::<WelcomeChannel>(&state.db, guild_id).await.map_err(failed)?.as_ref().clone();
    settings.items = parse(input)?;
    let publish = input.raw("yayinla") == "1";
    match input.channel("wc_channel")? {
        Some(channel) => {
            if settings.channel != Some(channel.get()) {
                // Kanal değişti: eski mesajlar eski kanalda kalır, yeni kanala baştan gönderilir.
                settings.messages.clear();
            }
            settings.channel = Some(channel.get());
        }
        None if input.checked("wc_create") && publish => {
            let channel = create_channel(state, guild_id).await.map_err(|e| {
                warn!(guild = %guild_id, error = %e, "Panel: karşılama kanalı oluşturulamadı");
                "gonder"
            })?;
            settings.channel = Some(channel.get());
            settings.messages.clear();
        }
        None if publish => return Err(input.at("wc_channel", "kanal")),
        None => {}
    }
    let outcome = if publish { publish_items(state, guild_id, &mut settings).await } else { Ok("kaydedildi") };
    state.settings.set(&state.db, guild_id, settings).await.map_err(failed)?;
    outcome
}

async fn create_channel(state: &WebState, guild_id: GuildId) -> anyhow::Result<ChannelId> {
    let bot = state.cache.current_user().id;
    let overwrites = vec![
        PermissionOverwrite {
            allow: Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY,
            deny: Permissions::SEND_MESSAGES | Permissions::ADD_REACTIONS | Permissions::CREATE_PUBLIC_THREADS | Permissions::CREATE_PRIVATE_THREADS,
            kind: PermissionOverwriteType::Role(guild_id.everyone_role()),
        },
        PermissionOverwrite {
            allow: Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS,
            deny: Permissions::empty(),
            kind: PermissionOverwriteType::Member(bot),
        },
    ];
    let channel = guild_id
        .create_channel(&state.http, CreateChannel::new("hoş-geldin").kind(ChannelType::Text).permissions(overwrites).audit_log_reason("Panel: karşılama kanalı"))
        .await?;
    Ok(channel.id)
}

async fn publish_items(state: &WebState, guild_id: GuildId, settings: &mut WelcomeChannel) -> Result<&'static str, &'static str> {
    let channel = ChannelId::new(settings.channel.ok_or("kanal")?);
    let colour = state.settings.get::<crate::presence::Brand>(&state.db, guild_id).await.map_or(0x7289DA, |b| b.colour().0);
    let guild_name = state.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    if settings.items.iter().any(|i| i.kind == "davet") && settings.invite.is_none() {
        let builder = CreateInvite::new().max_age(0).max_uses(0).unique(false).audit_log_reason("Panel: karşılama kanalı daveti");
        settings.invite = channel.create_invite(&state.http, builder).await.ok().map(|i| i.code);
    }
    let invite = settings.invite.as_ref().map(|c| format!("https://discord.gg/{c}"));
    let messages: Vec<(CreateEmbed, Vec<CreateActionRow>)> = settings
        .items
        .iter()
        .map(|item| {
            let staff: Vec<u64> = item
                .role
                .and_then(|role| {
                    state.cache.guild(guild_id).map(|g| g.members.values().filter(|m| m.roles.contains(&RoleId::new(role))).map(|m| m.user.id.get()).collect())
                })
                .unwrap_or_default();
            build(item, colour, &guild_name, &staff, invite.as_deref())
        })
        .collect();

    // Aynı sayıda mesaj varsa yerinde düzenlenir; biri düzenlenemezse (silinmiş) hepsi baştan gönderilir.
    if settings.messages.len() == messages.len() {
        let mut all = true;
        for (id, (embed, rows)) in settings.messages.iter().zip(&messages) {
            let edit = EditMessage::new().content("").embed(embed.clone()).components(rows.clone());
            if channel.edit_message(&state.http, MessageId::new(*id), edit).await.is_err() {
                all = false;
                break;
            }
        }
        if all {
            return Ok("yayinlandi");
        }
    }
    for id in settings.messages.drain(..) {
        let _ = channel.delete_message(&state.http, MessageId::new(id)).await;
    }
    for (embed, rows) in messages {
        let sent = channel.send_message(&state.http, CreateMessage::new().embed(embed).components(rows)).await.map_err(|e| {
            warn!(guild = %guild_id, error = %e, "Panel: karşılama kanalı mesajı gönderilemedi");
            "gonder"
        })?;
        settings.messages.push(sent.id.get());
    }
    Ok("yayinlandi")
}

/// Karşılama modülü sayfasındaki bağlantı.
pub fn link(guild_id: GuildId) -> String {
    section(
        "Karşılama kanalı",
        format!(
            "<p class=\"note\">Kurallar, yetkililer, bağlantılar ve davetle salt okunur bir #hoş-geldin kanalı kur. \
             <a href=\"/panel/sunucu/{guild_id}/karsilama-kanali\">Karşılama kanalını düzenle →</a></p>"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_the_item_that_caused_them() {
        let options = Options { guild_name: "T".to_owned(), channels: Vec::new(), categories: Vec::new(), roles: Vec::new(), all_roles: Vec::new() };
        let failed = |pairs: &[(&str, &str)]| {
            let form: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            let input = Input::new(&form, &options);
            let code = parse(&input).err().unwrap_or("tamam");
            (code, input.culprit(code))
        };
        assert_eq!(failed(&[]), ("bos", Some("wc_kind_0".to_owned())));
        assert_eq!(failed(&[("wc_kind_0", "kurallar"), ("wc_kind_2", "serbest"), ("wc_image_2", "http://x/a.png")]), ("adres", Some("wc_image_2".to_owned())));
        assert_eq!(failed(&[("wc_kind_1", "yetkililer")]), ("rol", Some("wc_role_1".to_owned())));
        assert_eq!(failed(&[("wc_kind_0", "kurallar")]), ("tamam", None));
    }

    #[test]
    fn parses_link_lines() {
        let found = links("Site | https://ornek.com\nbozuk satır\nX | http://olmaz.com\nYT|https://youtube.com/@a");
        assert_eq!(found, vec![("Site".to_owned(), "https://ornek.com".to_owned()), ("YT".to_owned(), "https://youtube.com/@a".to_owned())]);
    }

    #[test]
    fn kinds_have_names() {
        assert_eq!(kind_name("kurallar"), "📜 Kurallar");
        assert_eq!(kind_name("yok"), "");
        assert_eq!(default_title("serbest"), "");
    }

    #[test]
    fn staff_and_invite_are_appended() {
        let item = Item { kind: "yetkililer".into(), text: "Ekip:".into(), ..Item::default() };
        let (embed, rows) = build(&item, 0, "S", &[1, 2], None);
        let json = serde_json::to_string(&embed).unwrap_or_default();
        assert!(json.contains("<@1>") && json.contains("<@2>") && json.contains("Ekip:"), "{json}");
        assert!(rows.is_empty());
        let item = Item { kind: "davet".into(), ..Item::default() };
        let (embed, rows) = build(&item, 0, "S", &[], Some("https://discord.gg/abc"));
        assert!(serde_json::to_string(&embed).unwrap_or_default().contains("discord.gg/abc"));
        assert_eq!(rows.len(), 1);
    }
}
