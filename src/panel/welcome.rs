//! Panel: "Hoş geldin & Veda" (mesajlar, resimli kart, özelden karşılama, roller) ve "Doğrulama"
//! eklentilerinin formları, ayrıca karşılama kartı önizlemesi.

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use poise::serenity_prelude::GuildId;
use tracing::warn;

use super::auth;
use super::can_manage;
use super::pages::forbidden;
use super::plugins::{checkbox, checklist, field, message_editor_as, section, Embed, Preview, Input, Options, Tabs, MESSAGE_MAX, TEMPLATE_HINT};
use crate::cards::{self, WelcomeSettings, DEFAULT_SUBTITLE, DEFAULT_TITLE};
use crate::guild_config::Setting;
use crate::members::DEFAULT_DM;
use crate::web::{escape, WebState};

const CARD_TEXT_MAX: usize = 100;
const URL_MAX: usize = 300;
/// Karşılama mesajı değişkenleri (`members::welcome_message`).
const JOIN_VARS: &[&str] = &["{kullanıcı}", "{isim}", "{sunucu}", "{üye}"];

fn text_input(name: &str, value: Option<&str>, placeholder: &str, max: usize) -> String {
    format!(
        "<input type=\"text\" class=\"wide\" name=\"{name}\" value=\"{}\" maxlength=\"{max}\" placeholder=\"{}\">",
        escape(value.unwrap_or_default()),
        escape(placeholder)
    )
}

fn colour_input(name: &str, value: &str) -> String {
    let value = cards::parse_hex(value).map_or_else(|| "#ffffff".to_owned(), |[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}"));
    format!("<input type=\"color\" name=\"{name}\" value=\"{value}\">")
}

/// "Hoş geldin & Veda" sayfasının alanları ve eklentinin açık olup olmadığı.
pub async fn fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let cfg = state.configs.get(&state.db, guild_id).await?;
    let settings = state.settings.get::<WelcomeSettings>(&state.db, guild_id).await?;

    let mut themes = String::from("<div class=\"checks\">");
    for (key, name) in crate::greetings::THEMES {
        themes.push_str(&format!(
            "<label class=\"check\"><input type=\"checkbox\" name=\"theme\" value=\"{key}\"{}> {name}</label>",
            if settings.themes.iter().any(|t| t == key) { " checked" } else { "" },
        ));
    }
    themes.push_str("</div>");

    let mut tabs = Tabs::default();
    tabs.add(
        "Mesajlar",
        &section(
            "Hoş geldin mesajı",
            field("Kanal", &options.channel_select("welcome_channel", cfg.welcome_channel), "")
                + &field(
                    "Mesaj",
                    &message_editor_as(
                        Preview::Embed(Embed { colour: "#57f287", mention: true, avatar: true, ..Embed::DEFAULT }),
                        "welcome_message", cfg.welcome_message.as_deref(), "Boş: temalı hazır mesajlar", MESSAGE_MAX, JOIN_VARS),
                    TEMPLATE_HINT,
                ),
        ),
    );
    tabs.add(
        "Mesajlar",
        &section(
            "Veda mesajı",
            field("Kanal", &options.channel_select("goodbye_channel", cfg.goodbye_channel), "")
                + &field(
                    "Mesaj",
                    &message_editor_as(
                        Preview::Embed(Embed { colour: "#ed4245", avatar: true, ..Embed::DEFAULT }),
                        "goodbye_message", cfg.goodbye_message.as_deref(), "Boş: temalı hazır mesajlar", MESSAGE_MAX, &["{isim}", "{sunucu}", "{üye}"]),
                    "Ayrılan kişi etiketlenmez; <code>{isim}</code> kullan.",
                ),
        ),
    );
    tabs.add(
        "Mesajlar",
        &section(
            "Özelden karşılama",
            checkbox("dm", settings.dm, "Yeni üyeye özel mesaj gönder")
                + &field(
                    "Özel mesaj",
                    &message_editor_as(Preview::Dm, "dm_message", settings.dm_message.as_deref(), DEFAULT_DM, MESSAGE_MAX, &["{isim}", "{sunucu}", "{üye}"]),
                    "Değişkenler: <code>{isim}</code>, <code>{sunucu}</code>, <code>{üye}</code>. Üyenin özel mesajları kapalıysa gönderilemez.",
                ),
        ),
    );
    tabs.add(
        "Mesajlar",
        &section(
            "Hazır mesaj temaları",
            themes + "<p class=\"note\">Mesaj kutuları boşken karşılama ve vedalar bu temaların GIF'li hazır mesajlarından seçilir. \
                       Hiçbiri seçili değilse hepsi karışık kullanılır.</p>",
        ),
    );

    tabs.add("Kart", &section(
        "Karşılama kartı",
        checkbox("card", settings.card, "Karşılama mesajına resimli kart ekle (temalı GIF'in yerine geçer)")
            + &format!(
                "<img class=\"preview\" src=\"/panel/sunucu/{guild_id}/kart-onizleme\" data-canli=\"{CARD_FIELDS}\" alt=\"Kart önizlemesi\" loading=\"lazy\">"
            )
            + &field("Başlık", &text_input("card_title", settings.card_title.as_deref(), DEFAULT_TITLE, CARD_TEXT_MAX), "")
            + &field(
                "Alt yazı",
                &text_input("card_subtitle", settings.card_subtitle.as_deref(), DEFAULT_SUBTITLE, CARD_TEXT_MAX),
                "Değişkenler: <code>{isim}</code>, <code>{sunucu}</code>, <code>{üye}</code>.",
            )
            + &field(
                "Yazı tipi",
                &{
                    let mut select = String::from("<select name=\"font\">");
                    for (key, label) in cards::FONTS {
                        select.push_str(&format!("<option value=\"{key}\"{}>{label}</option>", if *key == settings.font { " selected" } else { "" }));
                    }
                    select + "</select>"
                },
                "",
            )
            + &field("Metin rengi", &colour_input("text_color", &settings.text_color), "")
            + &field("Arka plan rengi", &colour_input("bg_color", &settings.bg_color), "")
            + &field(
                "Arka plan resmi (https bağlantısı)",
                &text_input("background_url", settings.background_url.as_deref(), "https://…/resim.jpg", URL_MAX),
                "Boşsa düz arka plan rengi kullanılır. PNG, JPEG ya da WebP; en fazla 8 MB.",
            )
            + &field(
                "Kaplama opaklığı (%)",
                &format!("<input type=\"number\" name=\"overlay\" value=\"{}\" min=\"0\" max=\"100\">", settings.overlay),
                "Arka plan resminin üstüne arka plan rengi bu oranda bindirilir; yazı okunaklı kalsın diye.",
            ),
    ));

    tabs.add("Roller", &section(
        "Yeni üyelere verilecek roller",
        field(
            "Otomatik rol",
            &options.role_select("autorole", cfg.autorole),
            "Listede sadece botun verebileceği, yönetim yetkisi içermeyen roller görünür.",
        ) + "<p class=\"note\" style=\"margin:0 0 8px\">Ek roller:</p>"
            + &checklist("extra_role", &options.roles, "@ ", &settings.extra_roles)
            + &field(
                "Rolleri kaç dakika sonra ver",
                &format!("<input type=\"number\" name=\"role_delay\" value=\"{}\" min=\"0\" max=\"{}\">", settings.role_delay_mins, crate::members::MAX_ROLE_DELAY_MINS),
                "0 = katılır katılmaz. Gecikme, hemen yazıp çıkan hesaplara karşı işe yarar; bot bu sürede yeniden başlarsa bekleyen roller verilmez.",
            ),
    ));

    let enabled = cfg.welcome_channel.is_some() || cfg.goodbye_channel.is_some() || cfg.autorole.is_some() || settings.dm;
    Ok((tabs.render(), enabled))
}

fn short_text(input: &Input<'_>, key: &str, max: usize) -> Result<Option<String>, &'static str> {
    let raw = input.raw(key);
    if raw.chars().count() > max {
        return Err("metin");
    }
    Ok((!raw.is_empty()).then(|| raw.to_owned()))
}

fn colour(input: &Input<'_>, key: &str) -> Result<String, &'static str> {
    let [r, g, b] = cards::parse_hex(input.raw(key)).ok_or("renk")?;
    Ok(format!("#{r:02X}{g:02X}{b:02X}"))
}

/// Kart önizlemesini etkileyen form alanları (`shell.js` bunları önizleme adresine ekler).
const CARD_FIELDS: &str = "card_title card_subtitle font text_color bg_color background_url overlay";

/// Kart alanları; kaydetme ve kaydetmeden önizleme aynı kuralları kullanır.
fn card_fields(input: &Input<'_>, settings: &mut WelcomeSettings) -> Result<(), &'static str> {
    settings.card_title = short_text(input, "card_title", CARD_TEXT_MAX)?;
    settings.card_subtitle = short_text(input, "card_subtitle", CARD_TEXT_MAX)?;
    settings.text_color = colour(input, "text_color")?;
    settings.bg_color = colour(input, "bg_color")?;
    settings.overlay = u8::try_from(input.number("overlay", 0, 100)?).map_err(|_| "sayi")?;
    settings.font = match input.raw("font") {
        "" => "noto".to_owned(),
        key if cards::FONTS.iter().any(|(known, _)| *known == key) => key.to_owned(),
        _ => return Err("hata"),
    };
    settings.background_url = short_text(input, "background_url", URL_MAX)?;
    Ok(())
}

pub async fn save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Panel: karşılama ayarı kaydedilemedi");
        "hata"
    };
    // 1) Doğrula.
    let welcome = Setting::Welcome(input.channel("welcome_channel")?, input.text("welcome_message")?);
    let goodbye = Setting::Goodbye(input.channel("goodbye_channel")?, input.text("goodbye_message")?);
    let autorole = Setting::Autorole(input.role("autorole")?);

    let current = state.settings.get::<WelcomeSettings>(&state.db, guild_id).await.map_err(failed)?;
    let mut settings = WelcomeSettings {
        card: input.checked("card"),
        dm: input.checked("dm"),
        dm_message: input.text("dm_message")?,
        extra_roles: input.ids("extra_role", &input.options.roles, "rol")?,
        role_delay_mins: if input.raw("role_delay").is_empty() { 0 } else { input.number("role_delay", 0, crate::members::MAX_ROLE_DELAY_MINS)? },
        themes: {
            let picked: Vec<String> = input.all("theme").into_iter().map(str::to_owned).collect();
            if picked.iter().any(|t| !crate::greetings::is_theme(t)) {
                return Err("hata");
            }
            picked
        },
        // Captcha ayarı Doğrulama sayfasındadır.
        captcha: current.captcha,
        web_verify: current.web_verify,
        ..WelcomeSettings::default()
    };
    card_fields(input, &mut settings)?;
    if let Some(url) = &settings.background_url {
        // Bot bu adresten dosya indirecek: yalnızca https ve herkese açık adresler kabul edilir.
        if !url.starts_with("https://") || !crate::music::extra::is_public_url(url).await {
            return Err(input.at("background_url", "adres"));
        }
    }

    // 2) Kaydet.
    for setting in [welcome, goodbye, autorole] {
        state.configs.set(&state.db, guild_id, setting).await.map_err(failed)?;
    }
    state.settings.set(&state.db, guild_id, settings).await.map_err(failed)?;
    Ok(())
}

/// "Doğrulama" sayfasının alanları.
pub async fn verify_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let cfg = state.configs.get(&state.db, guild_id).await?;
    let settings = state.settings.get::<WelcomeSettings>(&state.db, guild_id).await?;
    let out = section(
        "Doğrulama",
        field(
            "Doğrulanan üyeye verilecek rol",
            &options.role_select("verify_role", cfg.verify_role),
            "Rol seçilmezse doğrulama kapalıdır. Kanalların @everyone için gizli, bu rol için görünür olmalı.",
        ) + &checkbox("captcha", settings.captcha, "Resimli kod (captcha) sor — botların otomatik geçmesini zorlaştırır")
            + &checkbox("math", cfg.verify_math, "Basit bir toplama sorusu sor (captcha açıksa onun yerine captcha sorulur)")
            + &checkbox("web_verify", settings.web_verify, "Web doğrulama: üye butona basınca kişiye özel bir bağlantı açar, doğrulama web sayfasında yapılır")
            + "<p class=\"note\">Web doğrulamada aynı tarayıcıdan ya da aynı IP'den başka bir hesap doğrulanırsa olay kayıt kanalına                “olası alt hesap” uyarısı gider (rol yine verilir). Çerez ve IP'nin yalnızca tuzlu özeti 30 gün tutulur. Panelin internetten                erişilebilir (https) bir adresi yoksa normal buton doğrulaması kullanılır.</p>"
            + "<p class=\"note\">Üyelerin basacağı <b>Doğrula</b> butonlu mesajı Discord'da <code>/doğrulama kur</code> ile gönderirsin; \
               buradaki ayarlar o mesaja anında yansır.</p>",
    ) + &super::verify_wizard::section(state, guild_id, options, cfg.verify_role).await;
    Ok((out, cfg.verify_role.is_some()))
}

pub async fn verify_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Panel: doğrulama ayarı kaydedilemedi");
        "hata"
    };
    let role = input.role("verify_role")?;
    let current = state.settings.get::<WelcomeSettings>(&state.db, guild_id).await.map_err(failed)?;
    let mut settings = (*current).clone();
    settings.captcha = input.checked("captcha");
    settings.web_verify = input.checked("web_verify");
    state.configs.set(&state.db, guild_id, Setting::Verify(role, input.checked("math"))).await.map_err(failed)?;
    state.settings.set(&state.db, guild_id, settings).await.map_err(failed)?;
    Ok(())
}

/// Panele giren kişinin profiliyle çizilmiş kart (JPEG): karşılama (varsayılan), `tur=rutbe` (sunucunun varsayılan
/// rütbe kartı), `tur=seviye-atladi`; ya da `tur=rozet&anahtar=…&k=…` (PNG). Formdaki kaydedilmemiş değerler sorguda
/// gelir; yoksa ya da geçersizse kayıtlı ayarlar çizilir. Hiçbir şey kaydedilmez.
pub async fn card_preview(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Query(form): Query<Vec<(String, String)>>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !can_manage(&state, session.user, guild_id).await {
        return forbidden();
    }
    let Some((name, members)) = state.cache.guild(guild_id).map(|g| (g.name.clone(), g.member_count)) else {
        return forbidden();
    };
    let Some(options) = Options::load(&state, guild_id) else {
        return forbidden();
    };
    let input = Input::new(&form, &options);
    let kind = input.raw("tur");
    if kind == "rozet" {
        return match badge_preview(&state, guild_id, &input).await {
            Some(bytes) => ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-store")], bytes).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    // Yazarken art arda istenir: profil önce bellekten.
    let cached = state.cache.user(session.user).map(|u| u.clone());
    let user = match cached {
        Some(user) => user,
        None => match state.http.get_user(session.user).await {
            Ok(user) => user,
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
    };
    let drawn = if kind == "rutbe" || kind == "seviye-atladi" {
        rank_preview(&state, guild_id, &user, kind == "rutbe", &input).await
    } else {
        match state.settings.get::<WelcomeSettings>(&state.db, guild_id).await {
            Ok(saved) => crate::members::welcome_card(&welcome_draft(&saved, &input), &user, &name, members).await,
            Err(_) => None,
        }
    };
    match drawn {
        Some(bytes) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-store")], bytes).into_response(),
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Kayıtlı ayarların üstüne formdaki kart alanları; alanlardan biri geçersizse kayıtlı ayarlar.
fn welcome_draft(saved: &WelcomeSettings, input: &Input<'_>) -> WelcomeSettings {
    let mut draft = saved.clone();
    if card_fields(input, &mut draft).is_ok() { draft } else { saved.clone() }
}

async fn badge_preview(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Option<Vec<u8>> {
    let mut settings = (*state.settings.get::<crate::achievements::AchievementSettings>(&state.db, guild_id).await.ok()?).clone();
    // Geçersiz değerde ayarlar değişmeden kalır.
    let _ = super::automation::apply_badges(input, &mut settings);
    super::achievements_page::draw_badge(&settings, input.raw("anahtar"), input.raw("k").parse().unwrap_or(0)).await
}

/// Sunucunun varsayılan kart görünümüyle (üyenin kendi ayarı yok sayılır) örnek rütbe / seviye atlama kartı.
async fn rank_preview(state: &WebState, guild_id: GuildId, user: &poise::serenity_prelude::User, rank: bool, input: &Input<'_>) -> Option<Vec<u8>> {
    let saved = state.settings.get::<crate::leveling::settings::LevelSettings>(&state.db, guild_id).await.ok()?;
    let mut server = (*saved).clone();
    // Alanların boş olması geçerlidir (varsayılan görünüm); hiç gönderilmediyse kayıtlı ayarlar çizilir.
    if !input.raw("card_font").is_empty() && super::levels::card_fields(input, &mut server).is_err() {
        server = (*saved).clone();
    }
    let style = crate::rankcard::style(&crate::rankcard::Personal::default(), &server);
    let name = user.global_name.clone().unwrap_or_else(|| user.name.clone());
    let backdrop = async {
        match style.background.as_deref() {
            Some(url) => crate::cards::fetch_backdrop(url).await,
            None => None,
        }
    };
    let (avatar, backdrop) = tokio::join!(crate::members::avatar_image(user), backdrop);
    let _permit = crate::cards::RENDER_SEMAPHORE.acquire().await.ok();
    let drawn = if rank {
        let card = crate::cards::RankCard { name, level: 12, rank: Some(3), current: 429, needed: 1337, total: 15_000, accent: style.accent, font: style.font };
        tokio::task::spawn_blocking(move || crate::cards::render_rank(&card, avatar.as_ref(), backdrop.as_ref())).await
    } else {
        let card = crate::cards::LevelUpCard { name, old: 11, new: 12, role: Some("Aktif Üye".to_owned()), current: 40, needed: 1400, accent: style.accent, font: style.font };
        tokio::task::spawn_blocking(move || crate::cards::render_levelup(&card, avatar.as_ref(), backdrop.as_ref())).await
    };
    drawn.ok()?.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Options {
        Options { guild_name: "T".to_owned(), channels: Vec::new(), categories: Vec::new(), roles: Vec::new(), all_roles: Vec::new() }
    }

    #[test]
    fn unsaved_card_fields_are_previewed() {
        let options = options();
        let saved = WelcomeSettings { card_title: Some("Eski".to_owned()), ..WelcomeSettings::default() };
        let draft = |pairs: &[(&str, &str)]| {
            let form: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            welcome_draft(&saved, &Input::new(&form, &options))
        };
        let fields = [("card_title", "Yeni"), ("text_color", "#112233"), ("bg_color", "#445566"), ("overlay", "70")];
        let shown = draft(&fields);
        assert_eq!((shown.card_title.as_deref(), shown.text_color.as_str(), shown.overlay), (Some("Yeni"), "#112233", 70));
        // Alan yoksa ya da geçersizse kayıtlı kart.
        assert_eq!(draft(&[]), saved);
        assert_eq!(draft(&[fields[0], fields[1], fields[2], ("overlay", "900")]), saved);
    }

    #[test]
    fn colours_and_short_texts_are_validated() {
        let options = options();
        let form: Vec<(String, String)> = [("text_color", "#12abEF"), ("bg_color", "kırmızı"), ("card_title", "  Merhaba  ")]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let input = Input::new(&form, &options);
        assert_eq!(colour(&input, "text_color"), Ok("#12ABEF".to_owned()));
        assert_eq!(colour(&input, "bg_color"), Err("renk"));
        assert_eq!(short_text(&input, "card_title", 100), Ok(Some("Merhaba".to_owned())));
        assert_eq!(short_text(&input, "card_title", 3), Err("metin"));
        assert_eq!(short_text(&input, "yok", 3), Ok(None));
        // Renk kutusu tarayıcıya her zaman geçerli bir değer verir.
        assert!(colour_input("x", "bozuk").contains("#ffffff"));
        assert!(text_input("x", Some("\"><script>"), "", 10).contains("&quot;&gt;&lt;script&gt;"));
    }
}
