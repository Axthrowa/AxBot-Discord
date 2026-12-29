//! Panel: Seviye eklentisinin ayar formu ve sıralama sayfaları.

use std::fmt::Write as _;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::{ChannelId, GuildId, UserId};
use tracing::warn;

use super::auth;
use super::{can_manage, is_guild_admin};
use super::pages::{forbidden, layout, layout_public, GuildNav, Nav, Page};
use super::plugins::{checkbox, checklist, field, message_editor, radios, section, Input, Options, Tabs, MESSAGE_MAX};
use super::schema::{self, Field, Kind};
use crate::leveling::settings::{Announce, LevelSettings, RoleBoost, DEFAULT_MESSAGE, MAX_ROLE_BOOSTS, RATES};
#[cfg(test)]
use crate::leveling::settings::BOOSTS;
use crate::leveling::{formula, ExclusionKind};
use crate::web::{escape, WebState};

/// `BOOSTS` ile aynı sırada; test eşleştiğini denetler.
fn boost_choices() -> Vec<(&'static str, &'static str)> {
    vec![("125", "x1.25"), ("150", "x1.5"), ("200", "x2"), ("250", "x2.5"), ("300", "x3"), ("400", "x4")]
}

static ROLE_BOOSTS: Field = Field {
    key: "role_boosts",
    label: "Role göre XP çarpanı",
    hint: "",
    kind: Kind::List {
        item: &[
            Field { key: "role", label: "Rol", hint: "Boş bırakırsan yeni çarpan eklenmez. Rol zaten listedeyse çarpanı değişir.", kind: Kind::Role { give: false } },
            Field {
                key: "percent",
                label: "Çarpan",
                hint: "Ör. takviyecilere 2 kat. Üye birden çok roldeyse en yüksek çarpan geçerlidir; genel TP oranıyla çarpılır.",
                kind: Kind::Choice(boost_choices),
            },
        ],
        max: MAX_ROLE_BOOSTS,
        unique: &["role"],
        replace: true,
        empty: "Henüz rol çarpanı yok.",
        add: "Yeni çarpan",
    },
};

/// Sıralama sayfasında gösterilen üye sayısı.
const BOARD_SIZE: usize = 100;
const MAX_REWARD_LEVEL: u32 = 500;

fn rate_label(rate: u16) -> String {
    let value = f64::from(rate) / 100.0;
    format!("x{value}")
}

/// Form alanları ve eklentinin açık olup olmadığı.
pub async fn fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let settings = state.settings.get::<LevelSettings>(&state.db, guild_id).await?;
    let rewards = state.leveling.rewards(&state.db, guild_id).await?;
    let exclusions = state.leveling.exclusions(&state.db, guild_id).await?;
    let listed = |kind: ExclusionKind| -> Vec<u64> { exclusions.iter().filter(|(_, k)| **k == kind).map(|(id, _)| *id).collect() };

    let mut tabs = Tabs::default();
    tabs.add("Ayarlar", &section(
        "Genel",
        checkbox("enabled", settings.enabled, "Seviye sistemi açık (kapalıyken kimse XP kazanmaz)")
            + &format!(
                "<p class=\"note\">Her üye dakikada en fazla bir kez, yazdığı ilk mesajla 15-25 XP kazanır. \
                 <a href=\"/panel/sunucu/{guild_id}/siralama\">Sıralamayı gör →</a></p>"
            ),
    ));

    // Seviye atlama duyurusu.
    let mut announce = String::from("<select name=\"announce\">");
    for (kind, code, label) in Announce::ALL {
        let _ = write!(announce, "<option value=\"{code}\"{}>{label}</option>", if settings.announce == kind { " selected" } else { "" });
    }
    announce.push_str("</select>");
    tabs.add("Mesajlar", &section(
        "Seviye atlama duyurusu",
        field("Duyurunun gideceği yer", &announce, "")
            + &field(
                "Kanal (\"Belirli bir kanal\" seçiliyse)",
                &options.channel_select("announce_channel", settings.announce_channel.filter(|id| *id != 0).map(ChannelId::new)),
                "",
            )
            + &field(
                "Duyuru mesajı",
                &message_editor("message", settings.message.as_deref(), DEFAULT_MESSAGE, MESSAGE_MAX, &["{kullanıcı}", "{isim}", "{seviye}", "{sunucu}"]),
                "Değişkenler: <code>{kullanıcı}</code> (etiket), <code>{isim}</code>, <code>{seviye}</code>, <code>{sunucu}</code>. \
                 Boş bırakırsan varsayılan mesaj kullanılır.",
            ),
    ));

    // Ödül rolleri.
    let mut table = String::new();
    if rewards.is_empty() {
        table.push_str("<p class=\"note\">Henüz ödül rolü yok.</p>");
    } else {
        table.push_str("<table><tr><th>Seviye</th><th>Rol</th><th>Sil</th></tr>");
        for reward in rewards.iter() {
            let name = options
                .all_roles
                .iter()
                .find(|(id, _)| *id == reward.role_id.get())
                .map_or_else(|| "(silinmiş rol)".to_owned(), |(_, name)| format!("@ {name}"));
            let _ = write!(
                table,
                "<tr><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"reward_del\" value=\"{}\"></td></tr>",
                reward.level,
                escape(&name),
                reward.level
            );
        }
        table.push_str("</table>");
    }
    tabs.add("Ödüller", &section(
        "Ödül rolleri",
        table
            + "<div style=\"height:14px\"></div>"
            + &field(
                "Yeni ödül: seviye",
                &format!("<input type=\"number\" name=\"reward_level\" min=\"1\" max=\"{MAX_REWARD_LEVEL}\" placeholder=\"örn. 10\">"),
                "",
            )
            + &field(
                "Yeni ödül: rol",
                &options.role_select("reward_role", None),
                "Aynı seviyeye ikinci rol verilirse eskisinin yerine geçer.",
            )
            + &field(
                "Ödül türü",
                &radios(
                    "stack_rewards",
                    &[
                        ("1", "Önceki ödülleri tut (üye kazandığı tüm rolleri taşır)"),
                        ("0", "Önceki ödülleri kaldır (üyede sadece en yüksek ödül kalır)"),
                    ],
                    if settings.stack_rewards { "1" } else { "0" },
                ),
                "",
            )
            + &checkbox("remove_on_loss", settings.remove_on_loss, "Üye XP kaybedip seviyesi düşerse ödül rolünü geri al (/seviye xp al sonrası)")
            + &checkbox("reset_on_leave", settings.reset_on_leave, "Sunucudan ayrılan üyenin XP'sini sil (kapalıyken saklanır, dönünce kaldığı yerden devam eder)"),
    ));

    // TP oranı.
    let mut rates = String::from("<select name=\"xp_rate\">");
    for rate in RATES {
        let _ = write!(rates, "<option value=\"{rate}\"{}>{}</option>", if settings.xp_rate == rate { " selected" } else { "" }, rate_label(rate));
    }
    rates.push_str("</select>");
    let mut weekend = String::from("<select name=\"weekend_percent\">");
    for (percent, label) in [(100u16, "Kapalı"), (150, "1,5 kat"), (200, "2 kat (çift XP)"), (300, "3 kat")] {
        let _ = write!(weekend, "<option value=\"{percent}\"{}>{label}</option>", if settings.weekend_percent == percent { " selected" } else { "" });
    }
    weekend.push_str("</select>");
    tabs.add("Ayarlar", &section(
        "TP oranı",
        field("Kazanılan XP çarpanı", &rates, "Seviye atlamayı zorlaştırmak ya da kolaylaştırmak için.")
            + &field("Hafta sonu XP", &weekend, "Cumartesi ve Pazar (Türkiye saati) kazanılan XP bu kadar artar; diğer çarpanlarla çarpılır."),
    ));
    tabs.add("Ayarlar", &section(
        "Ses XP Sistemi",
        checkbox("voice_xp_enabled", settings.voice_xp_enabled, "Ses kanallarında bulunarak XP kazanımı açık")
            + &field(
                "Dakika başına Ses XP",
                &format!("<input type=\"number\" name=\"voice_xp_per_minute\" value=\"{}\" min=\"1\" max=\"100\">", settings.voice_xp_per_minute),
                "Her uygun dakika için verilecek temel XP miktarı (varsayılan: 10).",
            )
            + &field(
                "Kanalda gereken en az üye sayısı",
                &format!("<input type=\"number\" name=\"voice_min_members\" value=\"{}\" min=\"1\" max=\"50\">", settings.voice_min_members),
                "Kanalda en az bu kadar üye varken XP kazanılır (yalnız oturarak XP kasmayı engeller; varsayılan: 2).",
            )
            + &checkbox("voice_ignore_muted", settings.voice_ignore_muted, "Susturulmuş (mute) üyeler XP kazanmasın")
            + &checkbox("voice_ignore_deafened", settings.voice_ignore_deafened, "Sağırlaştırılmış (deaf) üyeler XP kazanmasın")
            + &checkbox("voice_ignore_afk", settings.voice_ignore_afk, "AFK kanalındaki üyeler XP kazanmasın"),
    ));
    tabs.add("Ayarlar", &section(
        "Prestij",
        field(
            "Prestij seviyesi",
            &format!("<input type=\"number\" name=\"prestige_level\" value=\"{}\" min=\"0\" max=\"500\">", settings.prestige_level),
            "Bu seviyeye ulaşan üye /seviye prestij ile XP'sini sıfırlar ve bir prestij yıldızı kazanır. 0 = kapalı.",
        ),
    ));

    // Role göre ek XP.
    tabs.add("Ödüller", &schema::list_section(&ROLE_BOOSTS, &serde_json::to_value(&settings.role_boosts)?, options));

    // XP listeleri.
    let mut channel_items = options.channels.clone();
    channel_items.extend(options.categories.iter().map(|(id, name)| (*id, format!("{name} (kategori)"))));
    tabs.add("Gelişmiş", &section(
        "XP kazanamayan roller",
        radios(
            "roles_mode",
            &[("deny", "Seçilen roller XP kazanamaz"), ("allow", "Sadece seçilen roller XP kazanır")],
            if settings.roles_allow_only { "allow" } else { "deny" },
        ) + &checklist("xp_role", &options.all_roles, "@ ", &listed(ExclusionKind::Role)),
    ));
    tabs.add("Gelişmiş", &section(
        "XP kazanılmayan kanallar",
        radios(
            "channels_mode",
            &[("deny", "Seçilen kanallarda XP kazanılmaz"), ("allow", "Sadece seçilen kanallarda XP kazanılır")],
            if settings.channels_allow_only { "allow" } else { "deny" },
        ) + &checklist("xp_channel", &channel_items, "# ", &listed(ExclusionKind::Channel))
            + "<p class=\"note\">Kategori seçilirse içindeki tüm kanallar için geçerlidir.</p>",
    ));

    // Sıralama sayfası.
    let public_link = state
        .panel
        .public_url
        .get()
        .map(|base| format!("{base}/siralama/{guild_id}"))
        .map_or_else(String::new, |url| format!("<p class=\"note\">Adres: <a href=\"{0}\" target=\"_blank\" rel=\"noopener\">{0}</a></p>", escape(&url)));
    tabs.add("Ayarlar", &section(
        "Sıralama sayfası",
        checkbox("public_leaderboard", settings.public_leaderboard, "Sıralama sayfası herkese açık olsun (bağlantıyı bilen giriş yapmadan görür)")
            + &public_link,
    ));

    // Sunucunun varsayılan rütbe kartı ve seviye atlama kartı.
    let mut fonts = String::from("<select name=\"card_font\">");
    for (key, label) in crate::cards::FONTS {
        let on = settings.card_font.as_deref().unwrap_or("noto") == *key;
        let _ = write!(fonts, "<option value=\"{key}\"{}>{label}</option>", if on { " selected" } else { "" });
    }
    fonts.push_str("</select>");
    tabs.add("Kartlar", &section(
        "Sunucu rütbe kartı",
        "<p class=\"note\">Kendi kartını <code>/kartım</code> ile ayarlamamış üyeler bu görünümü alır. Öncelik: üye → sunucu → bot.</p>".to_owned()
            + &format!("<img class=\"preview\" src=\"/panel/sunucu/{guild_id}/kart-onizleme?tur=rutbe\" data-canli=\"{CARD_FIELDS}\" alt=\"Rütbe kartı önizlemesi\" loading=\"lazy\">")
            + &field("Vurgu rengi", &format!("<input type=\"color\" name=\"card_accent\" value=\"{}\">", escape(settings.card_accent.as_deref().unwrap_or("#5865F2"))), "")
            + &field(
                "Arka plan resmi",
                &format!("<input type=\"url\" name=\"card_background\" maxlength=\"{}\" placeholder=\"https://…\" value=\"{}\">", crate::rankcard::MAX_URL_LEN, escape(settings.card_background.as_deref().unwrap_or_default())),
                "Boşsa vurgu renginde ışıklı zemin. Resim koyulaştırılır ki yazılar okunsun.",
            )
            + &field("Yazı tipi", &fonts, ""),
    ));
    tabs.add("Kartlar", &section(
        "Seviye atlama kartı",
        checkbox("levelup_card", settings.levelup_card, "Seviye atlama duyurusuna resimli kart ekle (avatar, eski → yeni seviye, kazanılan rol)")
            + &format!("<img class=\"preview\" src=\"/panel/sunucu/{guild_id}/kart-onizleme?tur=seviye-atladi\" data-canli=\"{CARD_FIELDS}\" alt=\"Seviye atlama kartı önizlemesi\" loading=\"lazy\">"),
    ));
    Ok((tabs.render(), settings.enabled))
}

/// Kart önizlemesini etkileyen form alanları (`shell.js` bunları önizleme adresine ekler).
const CARD_FIELDS: &str = "card_accent card_background card_font";

/// Sunucu kartının görünümü; kaydetme ve kaydetmeden önizleme (`welcome::card_preview`) aynı kuralları kullanır.
pub(super) fn card_fields(input: &Input<'_>, settings: &mut LevelSettings) -> Result<(), &'static str> {
    settings.card_accent = match input.raw("card_accent") {
        "" | "#5865F2" | "#5865f2" => None,
        raw => Some(crate::cards::parse_hex(raw).map(|[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}")).ok_or("renk")?),
    };
    settings.card_background = match input.raw("card_background").trim() {
        "" => None,
        url if url.starts_with("https://") && url.len() <= crate::rankcard::MAX_URL_LEN && !url.contains(char::is_whitespace) => Some(url.to_owned()),
        _ => return Err("adres"),
    };
    settings.card_font = match input.raw("card_font") {
        "" | "noto" => None,
        key if crate::cards::FONTS.iter().any(|(k, _)| *k == key) => Some(key.to_owned()),
        _ => return Err("hata"),
    };
    Ok(())
}

/// Formu doğrular ve kaydeder; hata kodu `plugins::flash` anahtarlarından biridir.
pub async fn save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    // 1) Önce her şeyi doğrula (yarım kayıt olmasın).
    let announce = Announce::from_code(input.raw("announce")).ok_or("hata")?;
    let announce_channel = input.channel("announce_channel")?.map(ChannelId::get);
    if announce == Announce::Channel && announce_channel.is_none() {
        return Err("kanal");
    }
    let xp_rate: u16 = input.raw("xp_rate").parse().ok().filter(|rate| RATES.contains(rate)).ok_or("sayi")?;
    let mode = |key: &str| match input.raw(key) {
        "allow" => Ok(true),
        "deny" | "" => Ok(false),
        _ => Err("hata"),
    };
    let current = state.settings.get::<LevelSettings>(&state.db, guild_id).await.map_err(|e| {
        warn!(guild = %guild_id, error = ?e, "Panel: seviye ayarı okunamadı");
        "hata"
    })?;
    let role_boosts = schema::list_apply(&ROLE_BOOSTS, input, &serde_json::to_value(&current.role_boosts).map_err(|_| "hata")?)?;
    let role_boosts: Vec<RoleBoost> = serde_json::from_value(role_boosts).map_err(|_| "hata")?;
    let mut settings = LevelSettings {
        role_boosts,
        enabled: input.checked("enabled"),
        announce,
        announce_channel,
        message: input.text("message")?,
        stack_rewards: input.raw("stack_rewards") != "0",
        remove_on_loss: input.checked("remove_on_loss"),
        reset_on_leave: input.checked("reset_on_leave"),
        xp_rate,
        weekend_percent: match input.raw("weekend_percent") {
            "" => current.weekend_percent,
            raw => raw.parse().ok().filter(|p| [100u16, 150, 200, 300].contains(p)).ok_or("sayi")?,
        },
        roles_allow_only: mode("roles_mode")?,
        channels_allow_only: mode("channels_mode")?,
        public_leaderboard: input.checked("public_leaderboard"),
        // Eski formlarda alan yoktur: kapalı sayılır.
        prestige_level: if input.raw("prestige_level").is_empty() { 0 } else { input.number("prestige_level", 0, 500)? },
        voice_xp_enabled: input.checked("voice_xp_enabled"),
        voice_xp_per_minute: if input.raw("voice_xp_per_minute").is_empty() {
            current.voice_xp_per_minute
        } else {
            u16::try_from(input.number("voice_xp_per_minute", 1, 100)?).map_err(|_| "sayi")?
        },
        voice_min_members: if input.raw("voice_min_members").is_empty() {
            current.voice_min_members
        } else {
            input.number("voice_min_members", 1, 50)? as usize
        },
        voice_ignore_muted: input.checked("voice_ignore_muted"),
        voice_ignore_deafened: input.checked("voice_ignore_deafened"),
        voice_ignore_afk: input.checked("voice_ignore_afk"),
        levelup_card: input.checked("levelup_card"),
        ..LevelSettings::default()
    };
    card_fields(input, &mut settings)?;

    let mut channel_items = input.options.channels.clone();
    channel_items.extend(input.options.categories.iter().cloned());
    let xp_channels = input.ids("xp_channel", &channel_items, "kanal")?;
    let xp_roles = input.ids("xp_role", &input.options.all_roles, "rol")?;

    let deletions: Vec<u32> = input.all("reward_del").into_iter().map(|raw| raw.parse().map_err(|_| "sayi")).collect::<Result<_, _>>()?;
    let new_reward = match (input.raw("reward_level"), input.role("reward_role")?) {
        ("", None) => None,
        (level, Some(role)) if !level.is_empty() => {
            let level: u32 = level.parse().ok().filter(|l| (1..=MAX_REWARD_LEVEL).contains(l)).ok_or_else(|| input.at("reward_level", "sayi"))?;
            Some((level, role))
        }
        // Sadece seviye ya da sadece rol girilmiş.
        (_, None) => return Err("rol"),
        (_, Some(_)) => return Err(input.at("reward_level", "sayi")),
    };

    // 2) Kaydet.
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Panel: seviye ayarı kaydedilemedi");
        "hata"
    };
    // Davet, sıralama sayfasındaki yönetici araçlarından ayarlanır.
    let save = |s: &mut LevelSettings| *s = LevelSettings { join_invite: s.join_invite.take(), ..settings };
    state.settings.update(&state.db, guild_id, save).await.map_err(failed)?;
    state.leveling.set_exclusions(&state.db, guild_id, &xp_channels, &xp_roles).await.map_err(failed)?;
    for level in deletions {
        state.leveling.remove_reward(&state.db, guild_id, level).await.map_err(failed)?;
    }
    if let Some((level, role)) = new_reward {
        state.leveling.set_reward(&state.db, guild_id, level, role).await.map_err(failed)?;
    }
    Ok(())
}

struct Row {
    name: String,
    avatar: Option<String>,
    xp: u64,
}

/// En çok XP'si olan üyeler; adlar önbellekten (Discord'a istek atılmaz).
async fn board(state: &WebState, guild_id: GuildId) -> anyhow::Result<Vec<Row>> {
    let top = state.leveling.top(&state.db, &state.redis, guild_id, BOARD_SIZE).await?;
    let guild = state.cache.guild(guild_id);
    Ok(top
        .into_iter()
        .map(|(user, xp)| {
            let member = guild.as_ref().and_then(|g| g.members.get(&user));
            let cached = member.map(|m| (m.display_name().to_owned(), m.face())).or_else(|| cached_user(state, user));
            let (name, avatar) = cached.map_or_else(|| (format!("Üye {}", user.get() % 10_000), None), |(name, avatar)| (name, Some(avatar)));
            Row { name, avatar, xp }
        })
        .collect())
}

fn cached_user(state: &WebState, user: UserId) -> Option<(String, String)> {
    let user = state.cache.user(user)?;
    Some((user.global_name.clone().unwrap_or_else(|| user.name.clone()), user.face()))
}

fn board_html(rows: &[Row]) -> String {
    if rows.is_empty() {
        return "<div class=\"box\">Henüz kimse XP kazanmadı.</div>".to_owned();
    }
    let mut out = String::from("<div class=\"board\">");
    for (index, row) in rows.iter().enumerate() {
        let progress = formula::progress(row.xp);
        let percent = (progress.current * 100).checked_div(progress.needed).unwrap_or(0).min(100);
        let medal = match index {
            0 => "🥇".to_owned(),
            1 => "🥈".to_owned(),
            2 => "🥉".to_owned(),
            n => format!("#{}", n + 1),
        };
        let avatar = row
            .avatar
            .as_deref()
            .map_or_else(|| "<div class=\"bava\"></div>".to_owned(), |url| format!("<img class=\"bava\" src=\"{}\" alt=\"\" loading=\"lazy\">", escape(url)));
        let _ = write!(
            out,
            "<div class=\"brow\"><div class=\"brank\">{medal}</div>{avatar}<div class=\"bmain\"><b>{}</b>\
             <div class=\"bbar\"><span style=\"width:{percent}%\"></span></div>\
             <small>{} / {} XP</small></div><div class=\"blevel\"><small>SEVİYE</small><b>{}</b></div>\
             <div class=\"bxp\"><small>TOPLAM XP</small><b>{}</b></div></div>",
            escape(&row.name),
            progress.current,
            progress.needed,
            progress.level,
            row.xp
        );
    }
    out.push_str("</div>");
    out
}

/// Yöneticilerin panel içinden gördüğü sıralama.
#[derive(serde::Deserialize)]
pub struct Durum {
    durum: Option<String>,
}

pub async fn leaderboard(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>, Query(durum): Query<Durum>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !can_manage(&state, session.user, guild_id).await {
        return forbidden();
    }
    let name = state.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    let rows = match board(&state, guild_id).await {
        Ok(rows) => rows,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: sıralama okunamadı");
            return forbidden();
        }
    };
    let banner = super::board_admin::has_banner(&state, guild_id).await;
    let invite = state.settings.get::<LevelSettings>(&state.db, guild_id).await.ok().and_then(|s| s.join_invite.clone());
    let tools = match (is_guild_admin(&state, session.user, guild_id).await, Options::load(&state, guild_id)) {
        (true, Some(options)) => super::board_admin::tools_html(guild_id, &session.csrf, &options, banner, invite.as_deref()),
        _ => String::new(),
    };
    let body = format!(
        "<h1>🏆 Sıralama</h1><p class=\"sub\">En çok XP'si olan {BOARD_SIZE} üye · \
         <a href=\"/panel/sunucu/{guild_id}/eklenti/seviye\">Seviye ayarları</a></p>{}{}{}{tools}",
        super::board_admin::flash(durum.durum.as_deref().unwrap_or_default()),
        super::board_admin::header_html(guild_id, banner, invite.as_deref()),
        board_html(&rows)
    );
    let nav = GuildNav { id: guild_id, name: &name, active: "siralama" };
    Html(layout(&state, &session, Nav::Home, Some(nav), Page { title: "Sıralama", body }).await).into_response()
}

/// Herkese açık sıralama: yalnızca sunucu ayarında açıldıysa görünür.
pub async fn public_leaderboard(State(state): State<WebState>, Path(guild): Path<u64>) -> Response {
    let not_found = || {
        (StatusCode::NOT_FOUND, Html(layout_public("Sıralama bulunamadı", "<div class=\"box\">Bu sunucunun sıralaması herkese açık değil.</div>")))
            .into_response()
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return not_found();
    };
    let Some((name, icon)) = state.cache.guild(guild_id).map(|g| (g.name.clone(), g.icon_url())) else {
        return not_found();
    };
    let settings = state.settings.get::<LevelSettings>(&state.db, guild_id).await.ok();
    let Some(settings) = settings.filter(|s| s.enabled && s.public_leaderboard) else {
        return not_found();
    };
    let header = super::board_admin::header_html(guild_id, super::board_admin::has_banner(&state, guild_id).await, settings.join_invite.as_deref());
    let Ok(rows) = board(&state, guild_id).await else {
        return not_found();
    };
    let icon = icon.map_or_else(String::new, |url| format!("<img src=\"{}\" alt=\"\">", escape(&url)));
    let body = format!(
        "{header}<div class=\"ghead\">{icon}<div><h1>{}</h1><div class=\"sub\" style=\"margin:0\">Seviye sıralaması · ilk {BOARD_SIZE} üye</div></div></div>{}",
        escape(&name),
        board_html(&rows)
    );
    Html(layout_public(&format!("{name} sıralaması"), &body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_escapes_names_and_shows_progress() {
        let rows = [Row { name: "<b>Ali</b>".to_owned(), avatar: None, xp: 150 }];
        let html = board_html(&rows);
        assert!(html.contains("&lt;b&gt;Ali&lt;/b&gt;"));
        assert!(html.contains("🥇"));
        assert!(!html.contains("<b>Ali</b>"));
        assert!(board_html(&[]).contains("Henüz kimse"));
    }

    #[test]
    fn rate_labels() {
        assert_eq!(rate_label(25), "x0.25");
        assert_eq!(rate_label(100), "x1");
        assert_eq!(rate_label(250), "x2.5");
    }

    #[test]
    fn boost_choices_match_boosts() {
        let choices = boost_choices();
        assert_eq!(choices.len(), BOOSTS.len());
        for ((key, label), percent) in choices.into_iter().zip(BOOSTS) {
            assert_eq!((key, label.to_owned()), (percent.to_string().as_str(), rate_label(percent)));
        }
    }
}
