//! Panel: sunucu eklentileri. Her eklentinin kendi sayfası ve ayar formu vardır; kaydedilen ayar
//! botla paylaşılan önbelleğe (`GuildConfigs`) yazıldığı için anında geçerli olur.
//!
//! Güvenlik: her istek oturum + 'Sunucuyu Yönet' yetkisi + CSRF anahtarı ile doğrulanır. Formdan
//! gelen kanal ve rol kimlikleri, o sunucunun seçilebilir kanal/rol listesinde yoksa reddedilir
//! (başka sunucunun kanalı ya da yetkili bir rol gönderilemez).

use std::fmt::Write as _;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use poise::serenity_prelude::{ChannelId, ChannelType, GuildId, RoleId};
use serde::Deserialize;
use tracing::{info, warn};

use super::auth;
use super::can_manage;
use super::pages::{forbidden, layout, GuildNav, Nav, Page};
use crate::guild_config::{GuildConfig, Setting};
use crate::web::{escape, WebState};

pub const MESSAGE_MAX: usize = 1500;

pub(super) use crate::modules::{Module as Plugin, MODULES as PLUGINS};

pub(super) fn find(slug: &str) -> Option<&'static Plugin> {
    PLUGINS.iter().find(|p| p.slug == slug)
}

/// Ayarı `GuildConfig` dışında duran eklentilerin açık/kapalı durumu.
#[derive(Clone, Copy, Default)]
pub struct Extra {
    pub levels: bool,
    pub moderation: bool,
    pub role_menus: bool,
    pub commands: bool,
    pub timers: bool,
    pub embeds: bool,
    pub automations: bool,
    pub achievements: bool,
    pub tickets: bool,
    pub feeds: bool,
    pub ai: bool,
    pub profile: bool,
    pub community: bool,
    pub managers: bool,
    pub subscriptions: bool,
    pub replies: bool,
    pub invites: bool,
    pub modmail: bool,
    pub antinuke: bool,
    pub native_automod: bool,
    pub tags: bool,
    pub economy: bool,
    pub stats: bool,
    pub forms: bool,
    pub boards: bool,
    pub gate: bool,
    pub registration: bool,
    pub server_tag: bool,
    pub music: bool,
    pub news: bool,
}

impl Extra {
    /// Ayarı ayrı depolarda duran eklentilerin durumunu okur (okunamayan kapalı sayılır).
    pub async fn load(state: &WebState, guild_id: GuildId) -> Self {
        let (db, settings) = (&state.db, &state.settings);
        Self {
            levels: settings.get::<crate::leveling::settings::LevelSettings>(db, guild_id).await.is_ok_and(|s| s.enabled),
            moderation: crate::automod::config::load_settings(db, guild_id).await.is_ok_and(|s| s.enabled),
            role_menus: settings.get::<crate::reaction_roles::ReactionRoleSettings>(db, guild_id).await.is_ok_and(|s| !s.menus.is_empty()),
            commands: settings.get::<crate::customcmd::CustomCommandSettings>(db, guild_id).await.is_ok_and(|s| !s.commands.is_empty()),
            timers: settings.get::<crate::scheduler::recurring::TimerSettings>(db, guild_id).await.is_ok_and(|s| !s.timers.is_empty()),
            embeds: settings.get::<crate::embeds::EmbedSettings>(db, guild_id).await.is_ok_and(|s| !s.embeds.is_empty()),
            automations: settings.get::<crate::automations::AutomationSettings>(db, guild_id).await.is_ok_and(|s| s.automations.iter().any(|a| a.enabled)),
            achievements: settings.get::<crate::achievements::AchievementSettings>(db, guild_id).await.is_ok_and(|s| s.enabled),
            tickets: crate::tickets::load_settings(db, guild_id).await.is_ok_and(|s| s.is_some()),
            feeds: settings.get::<crate::feeds::FeedSettings>(db, guild_id).await.is_ok_and(|s| !s.feeds.is_empty()),
            news: settings.get::<crate::news::NewsSettings>(db, guild_id).await.is_ok_and(|s| s.is_active()),
            ai: state.ai.channels(db, guild_id).await.is_ok_and(|c| !c.is_empty()),
            profile: settings.get::<crate::presence::BotProfile>(db, guild_id).await.is_ok_and(|p| p.is_custom()),
            community: settings.get::<crate::community::CommunitySettings>(db, guild_id).await.is_ok_and(|s| s.is_active()),
            managers: settings.get::<crate::community::CommunitySettings>(db, guild_id).await.is_ok_and(|s| !s.manager_roles.is_empty()),
            subscriptions: crate::youtube::count(db, guild_id).await.is_ok_and(|n| n > 0) || crate::streams::count(db, guild_id).await.is_ok_and(|n| n > 0),
            replies: state.autoresponder.rules(db, guild_id).await.is_ok_and(|r| !r.is_empty()),
            invites: crate::invites::leaderboard(db, guild_id, 1).await.is_ok_and(|top| !top.is_empty()),
            modmail: settings.get::<crate::modmail::ModmailSettings>(db, guild_id).await.is_ok_and(|s| s.channel.is_some()),
            antinuke: settings.get::<crate::antinuke::AntiNukeSettings>(db, guild_id).await.is_ok_and(|s| s.enabled),
            native_automod: settings.get::<crate::nativeautomod::NativeAutomodSettings>(db, guild_id).await.is_ok_and(|s| s.is_active()),
            tags: state.tags.all(db, guild_id).await.is_ok_and(|t| !t.is_empty()),
            economy: crate::economy::shop(db, guild_id).await.is_ok_and(|items| !items.is_empty()),
            stats: crate::statchannels::count(db, guild_id).await.is_ok_and(|n| n > 0),
            forms: crate::applications::forms(db, guild_id).await.is_ok_and(|f| !f.is_empty()),
            boards: settings.get::<crate::starboard::StarboardSettings>(db, guild_id).await.is_ok_and(|s| !s.boards.is_empty()),
            gate: settings.get::<crate::gate::GateSettings>(db, guild_id).await.is_ok_and(|s| s.enabled),
            registration: settings.get::<crate::registration::RegistrationSettings>(db, guild_id).await.is_ok_and(|s| s.enabled),
            server_tag: settings.get::<crate::servertag::ServerTagSettings>(db, guild_id).await.is_ok_and(|s| s.enabled),
            music: {
                let music = state.music.settings(guild_id);
                music.always_on || music.autoplay || settings.get::<crate::music::playlists::MusicExtras>(db, guild_id).await.is_ok_and(|m| m.dj_role.is_some())
            },
        }
    }
}

pub(super) fn is_enabled(slug: &str, cfg: &GuildConfig, extra: Extra) -> bool {
    match slug {
        "seviye" => extra.levels,
        "moderasyon" => extra.moderation,
        "tepki-rol" => extra.role_menus,
        "ozel-komutlar" => extra.commands,
        "zamanlayici" => extra.timers,
        "gomulu-mesaj" => extra.embeds,
        "otomasyon" => extra.automations,
        "basarimlar" => extra.achievements,
        "biletler" => extra.tickets,
        "sosyal" => extra.feeds,
        "haberler" => extra.news,
        "yz" => extra.ai,
        "bot" => extra.profile,
        "topluluk" => extra.community,
        "ayarlar" => extra.managers,
        "yayinlar" => extra.subscriptions,
        "otocevap" => extra.replies,
        "davetler" => extra.invites,
        "modmail" => extra.modmail,
        "yikim-korumasi" => extra.antinuke,
        "discord-automod" => extra.native_automod,
        "etiketler" => extra.tags,
        "ekonomi" => extra.economy,
        "sayaclar" => extra.stats,
        "basvurular" => extra.forms,
        "ek-starboard" => extra.boards,
        "giris-kapisi" => extra.gate,
        "uye-kayit" => extra.registration,
        "sunucu-etiketi" => extra.server_tag,
        "muzik" => extra.music,
        "gecici-odalar" => cfg.tempvoice_hub.is_some(),
        "karsilama" => cfg.welcome_channel.is_some() || cfg.goodbye_channel.is_some() || cfg.autorole.is_some(),
        "dogrulama" => cfg.verify_role.is_some(),
        "koruma" => cfg.min_account_age_days > 0 || cfg.raid_join_threshold > 0,
        "kayitlar" => cfg.event_log_channel.is_some(),
        "starboard" => cfg.starboard_channel.is_some(),
        "oneriler" => cfg.suggestion_channel.is_some(),
        "dogum-gunu" => cfg.birthday_channel.is_some(),
        "hayvanlar" => cfg.animal_channel.is_some(),
        _ => false,
    }
}

/// Rol yapmanın ayarı yok: üyeler karakterlerini komutla açar; modül yukarıdaki anahtarla kapatılır.
fn recording_note(guild: u64) -> String {
    section(
        "Nasıl kullanılır",
        format!(
            "<p class=\"note\">Sunucuyu Yönet izni olan biri ses kanalındayken <code>/kayıt başlat</code> der; bot kanala girer ve              yazılan kanala onay mesajı atar. Yalnızca <b>Kayda katıl</b>'a basan üyelerin sesi kaydedilir, her konuşmacı ayrı dosyadır.              <code>/kayıt durdur</code> ile biter (en fazla 6 saat). Dosyalar 7 gün sonra kendiliğinden silinir.</p>             <p><a class=\"btn sm on\" href=\"/panel/sunucu/{guild}/ses-kayitlari\">Kayıtları aç</a></p>"
        ),
    )
}

fn rp_note() -> String {
    section(
        "Nasıl kullanılır",
        "<p class=\"note\">Üye <code>/rp oluştur ad:Ezio önek:e avatar:https://…</code> ile karakter açar, sonra          <code>e: Merhaba!</code> diye yazar; bot mesajı siler ve karakterin adı ve avatarıyla yeniden gönderir.          Mesajdaki <code>[[2d6+3]]</code> zar atar. Botun bu kanallarda <b>Webhook'ları Yönet</b> ve          <b>Mesajları Yönet</b> izni olmalı. Kapatmak için yukarıdaki Komutlar anahtarını kullan.</p>"
            .to_owned(),
    )
}

fn badge(on: bool) -> &'static str {
    if on {
        "<span class=\"badge b-ok\">AÇIK</span>"
    } else {
        "<span class=\"badge b-off\">KAPALI</span>"
    }
}

/// Modülün komutlarını açıp kapatan anahtar (komutu olmayan modülde boş). shell.js sayfayı yenilemeden gönderir.
fn command_switch(guild_id: GuildId, slug: &str, active: bool, csrf: &str, extra: &str) -> String {
    if !crate::modules::has_commands(slug) {
        return String::new();
    }
    format!(
        "<form class=\"swf\" method=\"post\" action=\"/panel/sunucu/{guild_id}/modul/{slug}\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\"><input type=\"hidden\" name=\"acik\" value=\"{next}\">{extra}\
         <button class=\"sw{on}\" role=\"switch\" aria-checked=\"{active}\" title=\"{title}\" aria-label=\"{title}\"></button></form>",
        csrf = escape(csrf),
        next = if active { "0" } else { "1" },
        on = if active { " on" } else { "" },
        title = if active { "Komutları kapat" } else { "Komutları aç" },
    )
}

/// Sunucu sayfasındaki eklenti kartları (gruplara ayrılmış).
/// Sağ üstteki anahtar modülü (komutlarıyla) açar/kapatır; komutu olmayan modülde anahtar yoktur.
pub fn cards(guild_id: GuildId, cfg: &GuildConfig, extra: Extra, modules: &crate::modules::ModuleSettings, csrf: &str) -> String {
    let mut out = String::new();
    let mut group = "";
    for plugin in PLUGINS {
        if plugin.group != group {
            if !group.is_empty() {
                out.push_str("</div></section>");
            }
            group = plugin.group;
            let (_, name) = crate::modules::area(group).unwrap_or(("", group));
            let _ = write!(
                out,
                "<section class=\"pgsec\" data-alan=\"{group}\"><h2 class=\"pgroup\" id=\"alan-{group}\">{}{}</h2><div class=\"pcards\">",
                super::icons::icon(super::icons::area(group)),
                escape(name)
            );
        }
        let active = !modules.is_disabled(plugin.slug);
        let switch = command_switch(guild_id, plugin.slug, active, csrf, "<input type=\"hidden\" name=\"geri\" value=\"kartlar\">");
        let _ = write!(
            out,
            "<div class=\"pcard{on}{off}\" data-ara=\"{search}\"><div class=\"ptop\"><div class=\"pico\">{icon}</div>{switch}</div>\
             <a class=\"ptitle cover\" href=\"/panel/sunucu/{guild_id}/eklenti/{slug}\">{name}</a><div class=\"note pabout\">{about}</div>\
             <div class=\"pfoot\">{badge}<span class=\"plink\">{action} →</span></div></div>",
            on = if is_enabled(plugin.slug, cfg, extra) { " on" } else { "" },
            off = if active { "" } else { " moff" },
            action = if is_enabled(plugin.slug, cfg, extra) { "Ayarla" } else { "Etkinleştir" },
            search = escape(&format!("{} {}", plugin.name, plugin.about).to_lowercase()),
            slug = plugin.slug,
            icon = super::icons::icon(super::icons::module(plugin.slug)),
            name = escape(plugin.name),
            badge = badge(is_enabled(plugin.slug, cfg, extra)),
            about = escape(plugin.about),
        );
    }
    if !group.is_empty() {
        out.push_str("</div></section>");
    }
    out
}

/// Kartların üstündeki alan sekmeleri. JS yoksa alana atlayan bağlantıdır; JS varsa sayfayı yenilemeden süzer.
pub fn category_tabs() -> String {
    let mut out = String::from("<nav class=\"ctabs\" aria-label=\"Alanlar\"><a class=\"ctab on\" href=\"#\" data-alan=\"\" aria-current=\"true\">Tümü</a>");
    let mut group = "";
    for plugin in PLUGINS {
        if plugin.group != group {
            group = plugin.group;
            let (_, name) = crate::modules::area(group).unwrap_or(("", group));
            let _ = write!(out, "<a class=\"ctab\" href=\"#alan-{group}\" data-alan=\"{group}\">{}</a>", escape(name));
        }
    }
    out.push_str("</nav>");
    out
}

/// Formlarda seçilebilecek kanal ve roller (önbellekten; kilit hemen bırakılır).
pub struct Options {
    pub guild_name: String,
    pub channels: Vec<(u64, String)>,
    /// Kategoriler (XP listesi gibi kanal gruplarını hedefleyen ayarlar için).
    pub categories: Vec<(u64, String)>,
    /// Botun verebileceği, yetki içermeyen roller.
    pub roles: Vec<(u64, String)>,
    /// @everyone ve bot rolleri dışındaki tüm roller (sadece okuma amaçlı listeler için).
    pub all_roles: Vec<(u64, String)>,
}

impl Options {
    pub fn load(state: &WebState, guild_id: GuildId) -> Option<Self> {
        let bot = state.cache.current_user().id;
        let guild = state.cache.guild(guild_id)?;
        let top = guild.members.get(&bot).map_or(0, |me| {
            me.roles.iter().filter_map(|r| guild.roles.get(r)).map(|r| r.position).max().unwrap_or(0)
        });

        // Botun göremediği kanallar da listelenir (sonda): yoksa onu seçmiş ayar "Kapalı" görünür, sayfa kaydedilince silinirdi.
        let mut channels: Vec<(bool, u16, u64, String)> = guild
            .channels
            .values()
            .filter(|c| matches!(c.kind, ChannelType::Text | ChannelType::News))
            .map(|c| (crate::backup::is_hidden(c), c.position, c.id.get(), crate::backup::shown_name(c)))
            .collect();
        channels.sort();

        let mut roles: Vec<(u16, u64, String)> = guild
            .roles
            .values()
            .filter(|r| {
                r.id != guild_id.everyone_role()
                    && !r.managed
                    && !r.permissions.intersects(crate::reaction_roles::dangerous())
                    && r.position < top
            })
            .map(|r| (r.position, r.id.get(), r.name.clone()))
            .collect();
        // Discord'daki gibi: en üstteki rol en başta.
        roles.sort_by(|a, b| b.cmp(a));

        let mut categories: Vec<(u16, u64, String)> = guild
            .channels
            .values()
            .filter(|c| c.kind == ChannelType::Category)
            .map(|c| (c.position, c.id.get(), crate::backup::shown_name(c)))
            .collect();
        categories.sort();
        let mut all_roles: Vec<(u16, u64, String)> = guild
            .roles
            .values()
            .filter(|r| r.id != guild_id.everyone_role() && !r.managed)
            .map(|r| (r.position, r.id.get(), r.name.clone()))
            .collect();
        all_roles.sort_by(|a, b| b.cmp(a));

        Some(Self {
            guild_name: guild.name.clone(),
            channels: channels.into_iter().map(|(_, _, id, name)| (id, name)).collect(),
            categories: categories.into_iter().map(|(_, id, name)| (id, name)).collect(),
            roles: roles.into_iter().map(|(_, id, name)| (id, name)).collect(),
            all_roles: all_roles.into_iter().map(|(_, id, name)| (id, name)).collect(),
        })
    }

    pub fn select(name: &str, items: &[(u64, String)], prefix: &str, selected: Option<u64>, none: &str) -> String {
        // `data-pick`: shell.js bunu aramalı seçiciye çevirir (kanal türü ikonu, rol rengi).
        let kind = match prefix {
            "# " => "kanal",
            "@ " => "rol",
            _ => "kategori",
        };
        let mut out = format!("<select name=\"{name}\" data-pick=\"{kind}\"><option value=\"\">{}</option>", escape(none));
        for (id, label) in items {
            let _ = write!(
                out,
                "<option value=\"{id}\"{}>{prefix}{}</option>",
                if selected == Some(*id) { " selected" } else { "" },
                escape(label)
            );
        }
        out.push_str("</select>");
        out
    }

    pub fn channel_select(&self, name: &str, selected: Option<ChannelId>) -> String {
        Self::select(name, &self.channels, "# ", selected.map(ChannelId::get), "— Kapalı —")
    }

    pub fn role_select(&self, name: &str, selected: Option<RoleId>) -> String {
        // Yalnızca verilebilir roller listelenir; seçici verilemeyenleri soluk ve nedeniyle gösterir.
        Self::select(name, &self.roles, "@ ", selected.map(RoleId::get), "— Yok —").replacen("<select ", "<select data-kilitli ", 1)
    }
}

/// Script motorunun kısa özeti (özel komut, otomatik cevap ve otomasyon metinlerinin altında).
pub const SCRIPT_HINT: &str = "<b>Script:</b> <code>{eğer:{1}==evet|tamam|olmaz}</code> koşul · <code>{sayı:1-100}</code> rastgele sayı ·      <code>{sayaç:ad}</code> kalıcı sayaç (<code>{sayaç-oku:ad}</code>, <code>{sayaç-sıfırla:ad}</code>) · <code>{ata:ad=değer}</code> ve      <code>{$ad}</code> geçici değişken · <code>{küçük:…}</code> <code>{büyük:…}</code>";

/// Ayar bölümü: başlığa basınca katlanan akordeon satırı (`<details>`, JS'siz çalışır; varsayılan açık).
/// Katlı bölümdeki alanlar da formla gönderilir.
pub fn section(title: &str, body: String) -> String {
    format!(
        "<details class=\"box sect acc\" open><summary><h3>{}</h3>{}</summary><div class=\"sbody\">{body}</div></details>",
        escape(title),
        super::icons::icon("chevron-down")
    )
}

/// Onay kutusu (`value="1"`).
pub fn checkbox(name: &str, checked: bool, label: &str) -> String {
    format!(
        "<label class=\"check\"><input type=\"checkbox\" role=\"switch\" name=\"{name}\" value=\"1\"{}> {}</label>",
        if checked { " checked" } else { "" },
        escape(label)
    )
}

/// Çoklu seçim: her öğe aynı adla bir onay kutusu.
pub fn checklist(name: &str, items: &[(u64, String)], prefix: &str, selected: &[u64]) -> String {
    if items.is_empty() {
        return "<p class=\"note\">Seçilebilecek öğe yok.</p>".to_owned();
    }
    let mut out = String::from("<div class=\"checks\">");
    for (id, label) in items {
        let _ = write!(
            out,
            "<label class=\"check\"><input type=\"checkbox\" name=\"{name}\" value=\"{id}\"{}> {prefix}{}</label>",
            if selected.contains(id) { " checked" } else { "" },
            escape(label)
        );
    }
    out.push_str("</div>");
    out
}

/// Tek seçim (radyo düğmeleri): `(değer, etiket)`.
pub fn radios(name: &str, choices: &[(&str, &str)], selected: &str) -> String {
    let mut out = String::from("<div class=\"checks col\">");
    for (value, label) in choices {
        let _ = write!(
            out,
            "<label class=\"check\"><input type=\"radio\" name=\"{name}\" value=\"{value}\"{}> {}</label>",
            if *value == selected { " checked" } else { "" },
            escape(label)
        );
    }
    out.push_str("</div>");
    out
}

pub fn field(label: &str, control: &str, hint: &str) -> String {
    format!(
        "<label class=\"field\"><span>{}</span>{control}{}</label>",
        escape(label),
        if hint.is_empty() { String::new() } else { format!("<small>{hint}</small>") }
    )
}

pub fn textarea(name: &str, value: Option<&str>, placeholder: &str) -> String {
    format!(
        "<textarea name=\"{name}\" rows=\"4\" maxlength=\"{MESSAGE_MAX}\" placeholder=\"{}\">{}</textarea>",
        escape(placeholder),
        escape(value.unwrap_or_default())
    )
}

/// Önizlemenin mesajı nasıl çizeceği: bot o metni gerçekte nasıl gönderiyorsa (çizici `discord.js`).
#[derive(Clone, Copy, Default)]
pub enum Preview {
    /// Düz metin mesajı.
    #[default]
    Text,
    /// Üyeye özel mesaj.
    Dm,
    /// Metin bir embed'in açıklamasıdır.
    Embed(Embed),
}

/// Embed önizlemesinin metin dışındaki sabit parçaları (başlık ve alt yazıdaki değişkenler de örnekle dolar).
#[derive(Clone, Copy, Default)]
pub struct Embed {
    pub title: &'static str,
    /// `#rrggbb`; boşsa sunucunun embed rengi (Bot profili sayfası).
    pub colour: &'static str,
    pub footer: &'static str,
    /// Embed'in üstünde üye etiketi.
    pub mention: bool,
    /// Sağda üyenin avatarı.
    pub avatar: bool,
    /// Altta görsel (GIF / resim) yeri.
    pub image: bool,
    /// Butonlar: `Etiket:stil|…` (stil: primary, secondary, success, danger, link).
    pub buttons: &'static str,
    /// Embed yalnızca bu onay kutusu işaretliyse; değilse düz metin.
    pub when: &'static str,
    /// Başlık formdaki bu alandan okunur (`title` yerine).
    pub title_from: &'static str,
}

impl Embed {
    pub const DEFAULT: Embed = Embed { title: "", colour: "", footer: "", mention: false, avatar: false, image: false, buttons: "", when: "", title_from: "" };
}

impl Preview {
    /// Metin kutusuna eklenen `data-pv-*` öznitelikleri.
    fn attrs(&self) -> String {
        let Preview::Embed(e) = self else {
            return if matches!(self, Preview::Dm) { " data-pv-kind=\"dm\"".to_owned() } else { String::new() };
        };
        let mut out = String::from(" data-pv-kind=\"embed\"");
        for (key, value) in [("title", e.title), ("colour", e.colour), ("footer", e.footer), ("buttons", e.buttons), ("when", e.when), ("title-from", e.title_from)] {
            if !value.is_empty() {
                out.push_str(&format!(" data-pv-{key}=\"{}\"", escape(value)));
            }
        }
        for (key, on) in [("mention", e.mention), ("avatar", e.avatar), ("image", e.image)] {
            if on {
                out.push_str(&format!(" data-pv-{key}=\"1\""));
            }
        }
        out
    }
}

/// Formun tamamından kurulan önizleme (anket, çekiliş, gömülü mesaj): sayfa sağdaki önizlemeyi açar,
/// shell.js modeli `kind`e göre form alanlarından kurar.
pub fn form_preview(kind: &str) -> String {
    format!("<span hidden data-pv-form=\"{}\"></span>", escape(kind))
}

/// Mesaj oluşturucu: metin kutusu + altında değişken düğmeleri. Sayfadaki Discord önizlemesi
/// (`page` ekler) son seçilen kutuyu yazdıkça gösterir. Düğmeler metin kutusundan SONRA durur:
/// `<label>` içinde ilk denetim metin kutusu olmalı, yoksa etikete tıklamak değişken ekler.
pub fn message_editor(name: &str, value: Option<&str>, placeholder: &str, max: usize, vars: &[&str]) -> String {
    message_editor_as(Preview::Text, name, value, placeholder, max, vars)
}

/// `message_editor`, önizleme botun gerçek gönderim biçimiyle (embed / DM) çizilir.
pub fn message_editor_as(preview: Preview, name: &str, value: Option<&str>, placeholder: &str, max: usize, vars: &[&str]) -> String {
    let chips: String = vars.iter().map(|v| format!("<button type=\"button\" class=\"chip\" data-var=\"{v}\">{v}</button>")).collect();
    format!(
        "<span class=\"msged\"><textarea name=\"{name}\" rows=\"4\" maxlength=\"{max}\" placeholder=\"{}\" data-msg{}>{}</textarea>\
         <span class=\"vars\">{chips}</span></span>",
        escape(placeholder),
        preview.attrs(),
        escape(value.unwrap_or_default())
    )
}

/// Modül sayfasının sekmeleri: bölümler sekme adıyla eklenir, sekmeler ilk eklenme sırasıyla dizilir.
/// Tek sekmede çubuk çizilmez; JS yoksa çubuk gizli kalır ve bütün bölümler alt alta görünür.
#[derive(Default)]
pub struct Tabs(Vec<(&'static str, String)>);

impl Tabs {
    pub fn add(&mut self, tab: &'static str, html: &str) {
        match self.0.iter_mut().find(|(name, _)| *name == tab) {
            Some((_, body)) => body.push_str(html),
            None => self.0.push((tab, html.to_owned())),
        }
    }

    pub fn render(self) -> String {
        if self.0.len() < 2 {
            return self.0.into_iter().map(|(_, body)| body).collect();
        }
        let mut bar = String::from("<div class=\"tabs\" role=\"tablist\" hidden>");
        let mut panels = String::new();
        for (i, (name, body)) in self.0.into_iter().enumerate() {
            let _ = write!(
                bar,
                "<button type=\"button\" role=\"tab\" id=\"sekme-{i}\" aria-controls=\"bolum-{i}\" aria-selected=\"{}\">{}</button>",
                i == 0,
                escape(name)
            );
            let _ = write!(panels, "<div class=\"tabpanel\" role=\"tabpanel\" id=\"bolum-{i}\" aria-labelledby=\"sekme-{i}\">{body}</div>");
        }
        bar + "</div>" + &panels
    }
}

fn number(name: &str, value: u32, min: u32, max: u32) -> String {
    format!("<input type=\"number\" name=\"{name}\" value=\"{value}\" min=\"{min}\" max=\"{max}\">")
}

pub const TEMPLATE_HINT: &str = "Değişkenler: <code>{kullanıcı}</code> (etiket), <code>{isim}</code>, <code>{sunucu}</code>, \
     <code>{üye}</code> (üye sayısı). Boş bırakırsan her seferinde Star Wars, Yüzüklerin Efendisi veya Harry Potter \
     temalı, GIF'li hazır mesajlardan biri gönderilir. Birden fazla metin için aralarına <code>|</code> koy.";

fn form_fields(slug: &str, cfg: &GuildConfig, options: &Options) -> String {
    match slug {
        "koruma" => section(
            "Giriş koruması",
            field(
                "En az hesap yaşı (gün)",
                &number("min_age", cfg.min_account_age_days, 0, 365),
                "Bundan yeni hesaplar girince atılır. 0 = kapalı.",
            ) + &field(
                "Baskın eşiği (10 saniyedeki giriş sayısı)",
                &number("raid", cfg.raid_join_threshold, 0, 100),
                "Eşik aşılırsa 10 dakika boyunca 7 günden yeni hesaplar atılır. 0 = kapalı.",
            ),
        ),
        "starboard" => section(
            "Starboard",
            field("Kanal", &options.channel_select("channel", cfg.starboard_channel), "")
                + &field("Gereken ⭐ sayısı", &number("threshold", cfg.starboard_threshold.max(1), 1, 50), ""),
        ),
        "oneriler" => section(
            "Öneriler",
            field("Öneri kanalı", &options.channel_select("channel", cfg.suggestion_channel), "Üyeler <code>/öneri gönder</code> ile gönderir."),
        ),
        "hayvanlar" => section(
            "Hayvan yakalama",
            field("Oyun kanalı", &options.channel_select("channel", cfg.animal_channel), "Bu kanalda 10-20 mesajda bir hayvan belirir."),
        ),
        _ => String::new(),
    }
}

#[derive(Deserialize)]
pub struct Flash {
    durum: Option<String>,
    /// Gömülü mesajlar sayfasında düzenlenecek mesajın kimliği.
    duzenle: Option<u64>,
}

fn flash(code: Option<&str>) -> &'static str {
    match code {
        Some("kaydedildi") => "<div class=\"flash ok\">✅ Kaydedildi. Değişiklik hemen geçerli.</div>",
        Some("kanal") => "<div class=\"flash err\">❌ Kanal seçilmemiş ya da bu sunucuda bulunamadı.</div>",
        Some("rol") => "<div class=\"flash err\">❌ Rol seçilmemiş ya da verilemez (silinmiş, yetkili ya da botun rolünün üstünde).</div>",
        Some("metin") => "<div class=\"flash err\">❌ Metin izin verilenden uzun.</div>",
        Some("sayi") => "<div class=\"flash err\">❌ Sayı izin verilen aralıkta değil.</div>",
        Some("webhook_url") => "<div class=\"flash err\">❌ Webhook adresi kabul edilmedi: http ya da https ile başlayan, herkese açık bir adres olmalı.</div>",
        Some("tarih") => "<div class=\"flash err\">❌ Tarih okunamadı ya da bitiş başlangıçtan önce.</div>",
        Some("deneme") => "<div class=\"flash err\">❌ Deneme mesajı gönderilemedi; nedeni listede zamanlayıcının altında yazıyor.</div>",
        Some("artis") => "<div class=\"flash err\">❌ Kazanç artışlarından biri okunamadı. Biçim: <code>cmt,paz 0-24 100</code> (günler, saat aralığı, yüzde 1-500).</div>",
        Some("onay") => "<div class=\"flash err\">❌ Ekonomiyi sıfırlamak için onay kutusuna <code>SIFIRLA</code> yazmalısın. Hiçbir şey kaydedilmedi.</div>",
        Some("tarif") => "<div class=\"flash err\">❌ Üretim tarifi okunamadı ya da malzemelerden biri mağazada yok. Biçim: <code>Odun×3, Çivi×2</code>.</div>",
        Some("ikon") => "<div class=\"flash err\">❌ Para ikonu yüklenemedi: PNG / JPEG / GIF / WEBP ve en fazla 96 KB olmalı; botun 'İfadeleri Yönet' izni ve boş emoji yeri gerekir.</div>",
        Some("emoji_ad") => "<div class=\"flash err\">❌ Emoji adı 2-32 karakter olmalı ve yalnız harf, rakam, alt çizgi içermeli (Türkçe harf olmaz). Hiçbir şey değişmedi.</div>",
        Some("emoji_yukle") => "<div class=\"flash err\">❌ Emoji yüklenemedi ya da düzenlenemedi: PNG / JPEG / GIF / WEBP ve en fazla 256 KB olmalı; botun 'İfadeleri Yönet' izni gerekir.</div>",
        Some("emoji_onay") => "<div class=\"flash err\">❌ Silmek için \"kalıcı olarak sil\" kutusunu da işaretlemelisin. Hiçbir şey değişmedi.</div>",
        Some("emoji_yer") => "<div class=\"flash err\">❌ Sunucuda bu türde boş emoji yeri yok. Birini sil ya da takviye seviyesini yükselt.</div>",
        Some("kalip") => "<div class=\"flash err\">❌ Özel kalıplardan biri geçersiz ya da çok büyük; kaydedilmedi.</div>",
        Some("saat") => "<div class=\"flash err\">❌ Saat okunamadı: <code>SS:DD</code> biçiminde yaz (ör. 09:00).</div>",
        Some("uye") => "<div class=\"flash err\">❌ Üye listesi okunamadı: kullanıcı kimliklerini ya da etiketlerini virgülle ayır.</div>",
        Some("ice") => "<div class=\"flash err\">❌ İçe aktarılan dosya okunamadı: AxBot'un ayar dosyası değil ya da içinde geçersiz bir ayar var. Hiçbir şey değiştirilmedi.</div>",
        Some("regex") => "<div class=\"flash err\">❌ Düzenli ifade (regex) geçersiz ya da çok uzun (en fazla 200 karakter).</div>",
        Some("ters") => "<div class=\"flash err\">❌ Ters davranış yalnızca emoji tepkili menülerde kullanılabilir.</div>",
        Some("kisayol") => "<div class=\"flash err\">❌ Sebep kısayolları \"kısa = tam metin\" biçiminde olmalı (kısa ad en fazla 20, metin 512 karakter, en fazla 25 satır).</div>",
        Some("emoji") => "<div class=\"flash err\">❌ Emoji geçersiz ya da eksik. Tepki türünde her rol için bir emoji gerekir; sunucu emojisi &lt;:ad:kimlik&gt; biçiminde olmalı.</div>",
        Some("tekrar") => "<div class=\"flash err\">❌ Bu kayıt zaten var (aynı rol ya da emoji iki kez kullanılamaz).</div>",
        Some("davet") => "<div class=\"flash err\">❌ Bu davet sunucuda bulunamadı. Discord'da bu sunucu için oluşturulmuş, süresi dolmamış bir davet bağlantısı yaz.</div>",
        Some("davet_izin") => "<div class=\"flash err\">❌ Sunucunun davetleri okunamadı. Botun 'Sunucuyu Yönet' izni olmalı.</div>",
        Some("soru_metin") => "<div class=\"flash err\">❌ Bir soru çok uzun: yazılı soru en fazla 45, seçim başlığı 150, seçenek / onay / dosya metni 100 karakter olabilir.</div>",
        Some("secenek") => "<div class=\"flash err\">❌ Seçim sorusunda 2 ile 25 arası seçenek olmalı: <code>[seç] Soru | A | B</code>.</div>",
        Some("bos") => "<div class=\"flash err\">❌ Zorunlu bir alan boş (başlık, cevap, mesaj ya da en az bir rol).</div>",
        Some("ad_bos") => "<div class=\"flash err\">❌ Komut adı boş. Regex kullansan da bir ad ver (listede ve silerken bu ad görünür).</div>",
        Some("ad") => "<div class=\"flash err\">❌ Komut adı geçersiz: en fazla 32 karakter; harf, rakam, - ve _ (boşluk olmaz).</div>",
        Some("gonder") => "<div class=\"flash err\">❌ Mesaj Discord'a gönderilemedi. Botun o kanalda 'Mesaj Gönder', 'Bağlantı Yerleştir' ve 'Tepki Ekle' izni var mı?</div>",
        Some("resim") => "<div class=\"flash err\">❌ Rozet resmi https:// ile başlayan bir resim adresi olmalı.</div>",
        Some("renk") => "<div class=\"flash err\">❌ Renk geçersiz; #RRGGBB biçiminde olmalı.</div>",
        Some("adres") => "<div class=\"flash err\">❌ Adres kabul edilmedi: https ile başlamalı ve herkese açık olmalı.</div>",
        Some("kelime") => "<div class=\"flash err\">❌ Kelimelerden biri geçersiz: 2-32 karakter olmalı; sadece harf, rakam, boşluk ve * içerebilir.</div>",
        Some("sure") => "<div class=\"flash err\">❌ Süre anlaşılamadı. Örnek: 30dk, 1sa, 7g (susturma en fazla 28 gün).</div>",
        Some("discord") => "<div class=\"flash err\">❌ Discord değişikliği kabul etmedi. Avatar/afiş çok sık değiştirilmiş olabilir ya da botun 'Takma Adı Değiştir' izni yok.</div>",
        Some("presence") => "<div class=\"flash err\">❌ Çevrimiçi sayaçları için Presence Intent açık olmalı: Developer Portal → Bot → Presence Intent, sonra botu yeniden başlat.</div>",
        Some("kaynak") => "<div class=\"flash err\">❌ Kanal bulunamadı. Adı ya da bağlantıyı kontrol et.</div>",
        Some("anahtar") => "<div class=\"flash err\">❌ Bu platformun anahtarları tanımlı değil. Bot sahibi .env dosyasına Twitch / Kick anahtarlarını yazmalı.</div>",
        Some("kopru") => "<div class=\"flash err\">❌ X, Instagram ve TikTok için RSS köprüsü tanımlı değil. Bot sahibi .env dosyasına RSS_BRIDGE_URL yazıp botu yeniden başlatmalı.</div>",
        Some("akis") => "<div class=\"flash err\">❌ Kaynak okunamadı. Ad ya da adres doğru mu, herkese açık bir RSS/Atom akışı mı?</div>",
        Some("automod") => "<div class=\"flash err\">❌ Discord AutoMod kurallarından biri uygulanamadı (ayrıntı Loglar sayfasında). Botun 'Sunucuyu Yönet' izni var mı? Sunucuda zaten Discord'un kendi hazır filtre ya da spam kuralı varsa önce onu kapat.</div>",
        Some("limit") => "<div class=\"flash err\">❌ Liste çok uzun; bazı öğeleri kaldır.</div>",
        Some("degisti") => "<div class=\"flash err\">❌ Bu liste sen sayfadayken değişti. Sayfayı yenileyip tekrar dene.</div>",
        Some("oturum") => "<div class=\"flash err\">❌ Oturum doğrulanamadı; sayfayı yenileyip tekrar dene.</div>",
        Some("sz_ok") => "<div class=\"flash ok\">✅ Sihirbaz tamamlandı. Doğrulama kuruldu; aşağıdaki adımlarda neyin yapıldığı görünüyor.</div>",
        Some("sz_ok_arka") => "<div class=\"flash ok\">✅ Sihirbaz tamamlandı. Mevcut üyelere rol arka planda veriliyor; büyük sunucularda birkaç dakika sürebilir.</div>",
        Some("sz_geri") => "<div class=\"flash ok\">↩️ Sihirbazın yaptıkları geri alındı: oluşturulan rol ve kanal silindi, izinler eski hâline getirildi.</div>",
        Some("sz_kapat") => "<div class=\"flash ok\">✅ Doğrulama kapatıldı. Rol, kanal ve izinler olduğu gibi bırakıldı.</div>",
        Some("sz_onay") => "<div class=\"flash err\">❌ Sihirbazı çalıştırmak için onay kutusunu işaretle.</div>",
        Some("sz_kanal") => "<div class=\"flash err\">❌ Doğrulama mesajı için bir kanal seç ya da yeni kanal oluşturmayı işaretle.</div>",
        Some("sz_izin") => "<div class=\"flash err\">❌ Discord izin vermedi. Botun rolü doğrulanmış rolünün üstünde olmalı; botta 'Rolleri Yönet' ve 'Kanalları Yönet' izni bulunmalı. Yarıda kalan adımlar kaydedildi; Geri al ile kaldırabilirsin.</div>",
        Some("kademe") => "<div class=\"flash err\">❌ Kademeler okunamadı: her satır <code>Ad | eşik</code> olmalı, eşikler ilk eşikten büyük ve artarak (en fazla 10 kademe).</div>",
        Some("sifirla") => "<div class=\"flash err\">❌ Sıfırlamak için onay kutusuna SIFIRLA yaz. Hiçbir şey kaydedilmedi.</div>",
        Some("hata") => "<div class=\"flash err\">❌ Kaydedilemedi; biraz sonra tekrar dene.</div>",
        _ => "",
    }
}

fn parse_guild(raw: u64) -> Option<GuildId> {
    (raw != 0).then(|| GuildId::new(raw))
}

pub async fn page(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((guild, slug)): Path<(u64, String)>,
    Query(query): Query<Flash>,
) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let (Some(guild_id), Some(plugin)) = (parse_guild(guild), find(&slug)) else {
        return forbidden();
    };
    if !can_manage(&state, session.user, guild_id).await
        || (super::ADMIN_ONLY_PLUGINS.contains(&plugin.slug) && !super::is_guild_admin(&state, session.user, guild_id).await)
    {
        return forbidden();
    }
    let Some(options) = Options::load(&state, guild_id) else {
        return forbidden();
    };
    let cfg = match state.configs.get(&state.db, guild_id).await {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: sunucu ayarları okunamadı");
            return forbidden();
        }
    };
    let custom = match (plugin.schema, plugin.slug) {
        (Some(schema), _) => Some(super::schema::fields(schema, &state, guild_id, &options).await),
        (_, "karsilama") => Some(super::welcome::fields(&state, guild_id, &options).await.map(|(html, on)| (html + &super::welcome_channel::link(guild_id), on))),
        (_, "dogrulama") => Some(super::welcome::verify_fields(&state, guild_id, &options).await),
        (_, "seviye") => Some(super::levels::fields(&state, guild_id, &options).await),
        (_, "moderasyon") => Some(super::moderation::fields(&state, guild_id, &options).await),
        (_, "kayitlar") => Some(super::moderation::log_fields(&state, guild_id, &options).await),
        (_, "tepki-rol") => Some(super::extras::role_menu_fields(&state, guild_id, &options).await.map(|(html, on)| (super::media::role_menu_templates() + &html, on))),
        (_, "muzik") => Some(super::media::music_fields(&state, guild_id, &options).await),
        (_, "ozel-komutlar") => Some(super::extras::command_fields(&state, guild_id, &options).await),
        (_, "zamanlayici") => Some(super::extras::timer_fields(&state, guild_id, &options).await),
        (_, "gomulu-mesaj") => Some(super::extras::embed_fields(&state, guild_id, &options, query.duzenle).await),
        (_, "otomasyon") => Some(super::automation::automation_fields(&state, guild_id, &options).await.map(|(html, on)| (super::media::automation_templates() + &html, on))),
        (_, "dogum-gunu") => Some(super::extras::birthday_fields(&state, guild_id, &options).await),
        (_, "biletler") => Some(super::extras::ticket_fields(&state, guild_id, &options).await),
        (_, "sosyal") => Some(super::extras::feed_fields(&state, guild_id, &options).await),
        (_, "haberler") => Some(super::extras::news_fields(&state, guild_id, &options).await),
        (_, "yz") => Some(super::botpage::ai_fields(&state, guild_id, &options).await),
        (_, "emoji") => Some(super::emoji::emoji_fields(&state, guild_id, &options).await),
        (_, "bot") => Some(super::botpage::profile_fields(&state, guild_id).await),
        (_, "topluluk") => Some(super::community::community_fields(&state, guild_id, &options).await),
        (_, "ayarlar") => Some(super::community::settings_fields(&state, guild_id, &options).await),
        (_, "yayinlar") => Some(super::community::stream_fields(&state, guild_id, &options).await),
        (_, "otocevap") => Some(super::community::reply_fields(&state, guild_id).await),
        (_, "discord-automod") => Some(super::moderation::native_fields(&state, guild_id, &options).await),
        (_, "etiketler") => Some(super::manage::tag_fields(&state, guild_id).await),
        (_, "ekonomi") => Some(super::manage::economy_fields(&state, guild_id, &options).await),
        (_, "sayaclar") => Some(super::manage::stat_fields(&state, guild_id, &options).await),
        (_, "basvurular") => Some(super::manage::application_fields(&state, guild_id, &options).await),
        (_, "gecici-odalar") => Some(super::manage::tempvoice_fields(&state, guild_id).await),
        (_, "anket") => Some(Ok(super::manage::poll_fields(&options))),
        (_, "rol-yapma") => Some(Ok((rp_note(), true))),
        (_, "ses-kaydi") => Some(Ok((recording_note(guild_id.get()), true))),
        (_, "cekilis") => Some(Ok(super::manage::giveaway_fields(&options))),
        (_, "basarimlar") => Some(super::automation::achievement_fields(&state, guild_id, &options).await),
        _ => None,
    };
    let (fields, enabled) = match custom {
        Some(Ok(found)) => found,
        Some(Err(e)) => {
            warn!(guild = %guild_id, plugin = plugin.slug, error = ?e, "Panel: eklenti ayarları okunamadı");
            return forbidden();
        }
        None => (form_fields(plugin.slug, &cfg, &options), is_enabled(plugin.slug, &cfg, Extra::default())),
    };

    let active = !crate::commands::modules_of(&state.db, &state.settings, guild_id).await.is_disabled(plugin.slug);
    let switch = command_switch(guild_id, plugin.slug, active, &session.csrf, "");
    let form = format!(
        "<form method=\"post\" data-yerinde action=\"/panel/sunucu/{guild_id}/eklenti/{slug}\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">{fields}\
         <div class=\"savebar\"><button>Kaydet</button><a class=\"btn ghost\" href=\"/panel/sunucu/{guild_id}\">Vazgeç</a></div></form>",
        slug = plugin.slug,
        csrf = escape(&session.csrf),
    );
    // Mesaj oluşturucusu olan sayfada sağda canlı Discord önizlemesi (dar ekranda sekme olur).
    let main = if form.contains("data-msg") || form.contains("data-pv-form") {
        format!("<div class=\"mgrid\"><div class=\"mform\">{form}</div>{}</div>", message_preview(&state, &session, &options.guild_name, guild_id, plugin.slug).await)
    } else {
        form
    };
    let body = format!(
        "<div class=\"mhead\"><span class=\"mico\">{icon}</span><div class=\"mtitle\"><h1>{name} {badge}</h1><p class=\"sub\">{about}</p></div>\
         {switch_label}{switch}</div>{perms}{flash}{main}{meta}<script src=\"{panel_js}\"></script>",
        panel_js = super::assets::url("/panel/panel.js"),
        meta = picker_meta(&state, guild_id, session.lang == crate::i18n::Lang::En),
        icon = super::icons::icon(super::icons::module(plugin.slug)),
        name = escape(plugin.name),
        about = escape(plugin.about),
        badge = badge(enabled),
        switch_label = if switch.is_empty() { "" } else { "<span class=\"swl\">Komutlar</span>" },
        perms = missing_permissions(&state, guild_id, plugin.slug, session.lang == crate::i18n::Lang::En),
        flash = flash(query.durum.as_deref()),
    );
    let nav = GuildNav { id: guild_id, name: &options.guild_name, active: plugin.slug };
    Html(layout(&state, &session, Nav::Home, Some(nav), Page { title: plugin.name, body }).await).into_response()
}

/// Botun bu modül için sunucu genelinde eksik izinleri + izni tek tıkla veren davet bağlantısı (eksik yoksa boş).
fn missing_permissions(state: &WebState, guild_id: GuildId, slug: &str, en: bool) -> String {
    use poise::serenity_prelude::Permissions;
    let need = crate::modules::permissions(slug);
    let bot = state.cache.current_user().id;
    let Some(have) = state.cache.guild(guild_id).and_then(|g| g.members.get(&bot).map(|me| g.member_permissions(me))) else {
        return String::new();
    };
    let missing = need - have;
    if need.is_empty() || have.contains(Permissions::ADMINISTRATOR) || missing.is_empty() {
        return String::new();
    }
    // Bot zaten sunucudaysa aynı bağlantı yalnızca rolünün izinlerini günceller; mevcut izinler de seçili gelir.
    format!(
        "<div class=\"box warn mperm\"><span>⚠️ Botun bu modül için eksik izinleri:</span> <b>{names}</b>\
         <a class=\"btn\" href=\"https://discord.com/oauth2/authorize?client_id={bot}&amp;scope=bot+applications.commands&amp;permissions={bits}&amp;guild_id={guild_id}&amp;disable_guild_select=true\" \
         target=\"_blank\" rel=\"noopener\">İzni ver</a></div>",
        names = escape(&if en { missing.get_permission_names().join(", ") } else { crate::error::permission_names(missing) }),
        bits = (have | need).bits(),
    )
}

/// Aramalı seçicinin ek bilgisi (JSON, çalıştırılmaz): rol renkleri, duyuru kanalları ve verilemeyen roller nedeniyle.
fn picker_meta(state: &WebState, guild_id: GuildId, en: bool) -> String {
    let Some(guild) = state.cache.guild(guild_id) else {
        return String::new();
    };
    let bot = state.cache.current_user().id;
    let top = guild.members.get(&bot).map_or(0, |me| me.roles.iter().filter_map(|r| guild.roles.get(r)).map(|r| r.position).max().unwrap_or(0));
    let mut colours = serde_json::Map::new();
    let mut locked: Vec<(u16, serde_json::Value)> = Vec::new();
    for role in guild.roles.values().filter(|r| r.id != guild_id.everyone_role()) {
        let colour = (role.colour.0 != 0).then(|| format!("#{}", role.colour.hex()));
        if let Some(c) = &colour {
            colours.insert(role.id.to_string(), c.clone().into());
        }
        let why = if role.managed {
            Some(if en { "Bot or integration role" } else { "Bot ya da entegrasyon rolü" })
        } else if role.permissions.intersects(crate::reaction_roles::dangerous()) {
            Some(if en { "Has management permissions" } else { "Yönetim yetkisi var" })
        } else if role.position >= top {
            Some(if en { "Above the bot's role" } else { "Botun rolünün üstünde" })
        } else {
            None
        };
        if let Some(why) = why {
            locked.push((role.position, serde_json::json!({ "id": role.id.to_string(), "name": role.name, "c": colour, "why": why })));
        }
    }
    locked.sort_by_key(|(position, _)| std::cmp::Reverse(*position));
    let news: Vec<String> = guild.channels.values().filter(|c| c.kind == ChannelType::News).map(|c| c.id.to_string()).collect();
    let meta = serde_json::json!({ "colours": colours, "locked": locked.into_iter().map(|(_, v)| v).collect::<Vec<_>>(), "news": news });
    // `</` kaçırılır: rol adı `</script>` içerse de etiket kapanmaz.
    format!("<script type=\"application/json\" id=\"secici\">{}</script>", meta.to_string().replace("</", "<\\/"))
}

/// Sağ sütundaki Discord önizlemesi; içeriğini shell.js son seçilen mesaj kutusundan çizer.
pub(super) async fn message_preview(state: &WebState, session: &auth::Session, guild_name: &str, guild_id: GuildId, slug: &str) -> String {
    let user = state.cache.user(session.user).map_or_else(|| "Üye".to_owned(), |u| u.global_name.clone().unwrap_or_else(|| u.name.clone()));
    let members = state.cache.guild(guild_id).map_or(0, |g| g.member_count);
    let colour = state.settings.get::<crate::presence::Brand>(&state.db, guild_id).await.map(|b| b.hex()).unwrap_or_default();
    preview_aside(&user, guild_name, members, &state.cache.current_user().name, &colour, slug)
}

/// Önizleme kutusunun kendisi; mesajı shell.js `AxDiscord` ile çizer (bileşen sayfası örnek verilerle kullanır).
/// `colour`: sunucunun embed rengi (`#rrggbb`); kendi rengi olmayan embed önizlemeleri bunu kullanır.
/// `slug`: modül; shell.js "Dene" simülasyonunun olay akışını buna göre kurar (karşılamada üye girişi gibi).
pub fn preview_aside(user: &str, guild_name: &str, members: u64, bot: &str, colour: &str, slug: &str) -> String {
    format!(
        "<aside class=\"mprev\" id=\"onizleme\" aria-label=\"Discord önizlemesi\" data-user=\"{user}\" data-guild=\"{guild}\" \
         data-members=\"{members}\" data-bot=\"{bot}\" data-colour=\"{colour}\" data-slug=\"{slug}\">\
         <h3>Discord önizlemesi</h3><div class=\"dview\" data-prev></div><p class=\"note\" data-prev-note></p></aside>",
        user = escape(user),
        guild = escape(guild_name),
        bot = escape(bot),
        colour = escape(colour),
        slug = escape(slug),
    )
}

#[derive(serde::Deserialize)]
pub struct ModuleForm {
    csrf: String,
    acik: String,
    /// "kartlar": eklenti kartlarındaki anahtardan geldi, oraya dön.
    #[serde(default)]
    geri: String,
}

/// Modülü açar/kapatır ve komutları o sunucuya yeniden kaydeder (birkaç saniyede görünür/kaybolur).
pub async fn toggle_module(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((guild, slug)): Path<(u64, String)>,
    Form(form): Form<ModuleForm>,
) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let (Some(guild_id), Some(plugin)) = (parse_guild(guild), find(&slug)) else {
        return forbidden();
    };
    if !crate::modules::has_commands(plugin.slug) || !can_manage(&state, session.user, guild_id).await {
        return forbidden();
    }
    let back = |code: &str| {
        let to = if form.geri == "kartlar" {
            format!("/panel/sunucu/{guild_id}?durum={code}#alan-{}", plugin.group)
        } else {
            format!("/panel/sunucu/{guild_id}/eklenti/{}?durum={code}", plugin.slug)
        };
        Redirect::to(&to).into_response()
    };
    if form.csrf != session.csrf {
        return back("oturum");
    }
    let toggled = state.settings.update(&state.db, guild_id, |modules: &mut crate::modules::ModuleSettings| {
        modules.set(plugin.slug, form.acik == "1");
        modules.clone()
    });
    let modules = match toggled.await {
        Ok(modules) => modules,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Panel: modül ayarı kaydedilemedi");
            return back("hata");
        }
    };
    info!(user = %session.user, guild = %guild_id, module = plugin.slug, on = form.acik == "1", "Panelden modül açıldı/kapandı");
    let http = std::sync::Arc::clone(&state.http);
    tokio::spawn(async move {
        crate::commands::register_guild(http, &crate::commands::all(), guild_id, &modules).await;
    });
    back("kaydedildi")
}

/// Form alanlarını doğrulayan yardımcı; hata kodu `flash`'taki anahtarlardan biridir.
pub struct Input<'a> {
    /// Sıralı alan listesi: onay kutusu listeleri aynı adı birden çok kez gönderir.
    form: &'a [(String, String)],
    pub options: &'a Options,
    /// Formu bot sahibi mi gönderdi? Sunucu yöneticisine kapalı alanlar (yerel webhook) buna bakar.
    pub bot_owner: bool,
    /// Son okunan alan: doğrulama hatası hemen okumadan sonra verildiği için hatalı alan budur.
    last: std::sync::Mutex<String>,
}

/// Tek bir alanın değerinden doğan hatalar; panel bunları o alanın altında gösterir.
const FIELD_ERRORS: [&str; 30] = [
    "kanal", "rol", "metin", "sayi", "tarih", "artis", "onay", "tarif", "emoji_ad", "emoji_onay", "kalip", "saat", "uye", "regex", "kisayol",
    "emoji", "soru_metin", "secenek", "bos", "ad_bos", "ad", "resim", "renk", "adres", "kelime", "sure", "kaynak", "akis", "kademe", "webhook_url",
];

impl<'a> Input<'a> {
    pub fn new(form: &'a [(String, String)], options: &'a Options) -> Self {
        Self { form, options, bot_owner: false, last: std::sync::Mutex::default() }
    }

    /// Hata son okunan alanda değilse (birkaç alanı birlikte denetleyen kurallar) alanı belirtir; `code`u geri verir.
    /// Boş ad: hata tek bir alana ait değil.
    pub fn at(&self, key: &str, code: &'static str) -> &'static str {
        key.clone_into(&mut self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        code
    }

    /// Hatanın gösterileceği alan.
    pub(super) fn culprit(&self, code: &str) -> Option<String> {
        let name = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        // Ad yönlendirme adresine yazılır.
        let safe = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        (safe && FIELD_ERRORS.contains(&code)).then_some(name)
    }

    pub fn raw(&self, key: &str) -> &str {
        self.at(key, "");
        self.form.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.trim())
    }

    /// Aynı adla gönderilen tüm değerler.
    pub fn all(&self, key: &str) -> Vec<&str> {
        self.at(key, "");
        self.form.iter().filter(|(k, _)| k == key).map(|(_, v)| v.trim()).collect()
    }

    pub fn checked(&self, key: &str) -> bool {
        self.raw(key) == "1"
    }

    /// Çoklu seçimdeki kimlikler; listede olmayan tek bir değer bile hatadır.
    pub fn ids(&self, key: &str, allowed: &[(u64, String)], error: &'static str) -> Result<Vec<u64>, &'static str> {
        self.all(key)
            .into_iter()
            .map(|raw| {
                let id: u64 = raw.parse().map_err(|_| error)?;
                allowed.iter().any(|(known, _)| *known == id).then_some(id).ok_or(error)
            })
            .collect()
    }

    pub fn id(&self, key: &str, allowed: &[(u64, String)], error: &'static str) -> Result<Option<u64>, &'static str> {
        let raw = self.raw(key);
        if raw.is_empty() {
            return Ok(None);
        }
        let id: u64 = raw.parse().map_err(|_| error)?;
        allowed.iter().any(|(known, _)| *known == id).then_some(Some(id)).ok_or(error)
    }

    pub fn channel(&self, key: &str) -> Result<Option<ChannelId>, &'static str> {
        Ok(self.id(key, &self.options.channels, "kanal")?.map(ChannelId::new))
    }

    pub fn role(&self, key: &str) -> Result<Option<RoleId>, &'static str> {
        Ok(self.id(key, &self.options.roles, "rol")?.map(RoleId::new))
    }

    pub fn text(&self, key: &str) -> Result<Option<String>, &'static str> {
        let raw = self.raw(key);
        if raw.chars().count() > MESSAGE_MAX {
            return Err("metin");
        }
        Ok((!raw.is_empty()).then(|| raw.to_owned()))
    }

    pub fn number(&self, key: &str, min: u32, max: u32) -> Result<u32, &'static str> {
        let value: u32 = self.raw(key).parse().map_err(|_| "sayi")?;
        (min..=max).contains(&value).then_some(value).ok_or("sayi")
    }
}

/// Formu doğrular; hepsi geçerliyse yazılacak ayarları döner (yarım kayıt olmasın diye önce doğrulama).
fn settings_from(slug: &str, input: &Input<'_>) -> Result<Vec<Setting>, &'static str> {
    Ok(match slug {
        "koruma" => vec![
            Setting::MinAccountAge(input.number("min_age", 0, 365)?),
            Setting::RaidThreshold(input.number("raid", 0, 100)?),
        ],
        "starboard" => vec![Setting::Starboard(input.channel("channel")?, input.number("threshold", 1, 50)?)],
        "oneriler" => vec![Setting::SuggestionChannel(input.channel("channel")?)],
        "hayvanlar" => vec![Setting::AnimalChannel(input.channel("channel")?)],
        _ => return Err("hata"),
    })
}

pub async fn save(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((guild, slug)): Path<(u64, String)>,
    Form(form): Form<Vec<(String, String)>>,
) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let (Some(guild_id), Some(plugin)) = (parse_guild(guild), find(&slug)) else {
        return forbidden();
    };
    if !can_manage(&state, session.user, guild_id).await
        || (super::ADMIN_ONLY_PLUGINS.contains(&plugin.slug) && !super::is_guild_admin(&state, session.user, guild_id).await)
    {
        return forbidden();
    }
    let back = |code: &str| Redirect::to(&format!("/panel/sunucu/{guild_id}/eklenti/{}?durum={code}", plugin.slug)).into_response();
    if form.iter().find(|(k, _)| k == "csrf").map(|(_, v)| v.as_str()) != Some(session.csrf.as_str()) {
        return back("oturum");
    }
    let Some(options) = Options::load(&state, guild_id) else {
        return forbidden();
    };
    let input = Input { bot_owner: state.panel.is_owner(session.user), ..Input::new(&form, &options) };
    let refused = |code: &str| input.culprit(code).map_or_else(|| back(code), |field| back(&format!("{code}&alan={field}")));
    let custom = match (plugin.schema, plugin.slug) {
        (Some(schema), _) => Some(super::schema::save(schema, &state, guild_id, &input).await),
        (_, "karsilama") => Some(super::welcome::save(&state, guild_id, &input).await),
        (_, "dogrulama") => Some(super::welcome::verify_save(&state, guild_id, &input).await),
        (_, "seviye") => Some(super::levels::save(&state, guild_id, &input).await),
        (_, "moderasyon") => Some(super::moderation::save(&state, guild_id, &input).await),
        (_, "kayitlar") => Some(super::moderation::log_save(&state, guild_id, &input).await),
        (_, "tepki-rol") => Some(super::extras::role_menu_save(&state, guild_id, &input).await),
        (_, "muzik") => Some(super::media::music_save(&state, guild_id, &input).await),
        (_, "ozel-komutlar") => Some(super::extras::command_save(&state, guild_id, &input).await),
        (_, "zamanlayici") => Some(super::extras::timer_save(&state, guild_id, &input).await),
        (_, "gomulu-mesaj") => Some(super::extras::embed_save(&state, guild_id, &input).await),
        (_, "otomasyon") => Some(super::automation::automation_save(&state, guild_id, &input).await),
        (_, "dogum-gunu") => Some(super::extras::birthday_save(&state, guild_id, &input).await),
        (_, "biletler") => Some(super::extras::ticket_save(&state, guild_id, &input).await),
        (_, "sosyal") => Some(super::extras::feed_save(&state, guild_id, &input).await),
        (_, "haberler") => Some(super::extras::news_save(&state, guild_id, &input).await),
        (_, "yz") => Some(super::botpage::ai_save(&state, guild_id, &input).await),
        (_, "emoji") => Some(super::emoji::emoji_save(&state, guild_id, &input).await),
        (_, "bot") => Some(super::botpage::profile_save(&state, guild_id, &input).await),
        (_, "topluluk") => Some(super::community::community_save(&state, guild_id, &input).await),
        (_, "ayarlar") => Some(super::community::settings_save(&state, guild_id, &input).await),
        (_, "yayinlar") => Some(super::community::stream_save(&state, guild_id, &input).await),
        (_, "otocevap") => Some(super::community::reply_save(&state, guild_id, &input).await),
        (_, "discord-automod") => Some(super::moderation::native_save(&state, guild_id, &input).await),
        (_, "etiketler") => Some(super::manage::tag_save(&state, guild_id, &input).await),
        (_, "ekonomi") => Some(super::manage::economy_save(&state, guild_id, &input).await),
        (_, "sayaclar") => Some(super::manage::stat_save(&state, guild_id, &input).await),
        (_, "basvurular") => Some(super::manage::application_save(&state, guild_id, &input).await),
        (_, "gecici-odalar") => Some(super::manage::tempvoice_save(&state, guild_id, &input).await),
        (_, "anket") => Some(super::manage::poll_save(&state, guild_id, &input).await),
        (_, "rol-yapma") | (_, "ses-kaydi") => Some(Ok(())),
        (_, "cekilis") => Some(super::manage::giveaway_save(&state, guild_id, &input).await),
        (_, "basarimlar") => Some(super::automation::achievement_save(&state, guild_id, &input).await),
        _ => None,
    };
    if let Some(result) = custom {
        return match result {
            Ok(()) => {
                info!(user = %session.user, guild = %guild_id, plugin = plugin.slug, "Panelden ayar değiştirildi");
                back("kaydedildi")
            }
            Err(code) => refused(code),
        };
    }

    let settings = match settings_from(plugin.slug, &input) {
        Ok(settings) => settings,
        Err(code) => return refused(code),
    };
    for setting in settings {
        if let Err(e) = state.configs.set(&state.db, guild_id, setting).await {
            warn!(guild = %guild_id, plugin = plugin.slug, error = ?e, "Panel: ayar kaydedilemedi");
            return back("hata");
        }
    }
    info!(user = %session.user, guild = %guild_id, plugin = plugin.slug, "Panelden ayar değiştirildi");
    back("kaydedildi")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Options {
        Options {
            guild_name: "Test".to_owned(),
            channels: vec![(10, "genel".to_owned())],
            categories: vec![(11, "Sohbet".to_owned())],
            roles: vec![(20, "Üye".to_owned())],
            all_roles: vec![(20, "Üye".to_owned()), (21, "Yönetici".to_owned())],
        }
    }

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn tabs_group_sections_in_first_seen_order() {
        let mut tabs = Tabs::default();
        tabs.add("A", "<p>1</p>");
        tabs.add("B", "<p>2</p>");
        tabs.add("A", "<p>3</p>");
        let html = tabs.render();
        assert!(html.contains("role=\"tablist\" hidden"));
        assert!(html.find(">A</button>") < html.find(">B</button>"));
        assert!(html.contains("id=\"bolum-0\" aria-labelledby=\"sekme-0\"><p>1</p><p>3</p></div>"));
        // Tek sekmede çubuk yok, bölümler olduğu gibi.
        let mut single = Tabs::default();
        single.add("A", "<p>1</p>");
        assert_eq!(single.render(), "<p>1</p>");
    }

    #[test]
    fn message_editor_escapes_and_keeps_textarea_first() {
        let html = message_editor("m", Some("</textarea><b>"), "\"x\"", 100, &["{isim}"]);
        assert!(html.contains("&lt;/textarea&gt;&lt;b&gt;"));
        assert!(html.contains("placeholder=\"&quot;x&quot;\""));
        // `<label>` içinde ilk denetim metin kutusu olmalı.
        assert!(html.find("<textarea") < html.find("<button"));
        assert!(!html.contains("data-pv-"));
        // Önizleme biçimi öznitelik olarak; değerler kaçırılır, kapalı bayraklar yazılmaz.
        let embed = Preview::Embed(Embed { title: "\"<b>", mention: true, when: "cb", ..Embed::DEFAULT });
        let html = message_editor_as(embed, "m", None, "", 100, &[]);
        assert!(html.contains("data-msg data-pv-kind=\"embed\" data-pv-title=\"&quot;&lt;b&gt;\" data-pv-when=\"cb\" data-pv-mention=\"1\">"));
        assert!(!html.contains("data-pv-avatar"));
        assert!(message_editor_as(Preview::Dm, "m", None, "", 1, &[]).contains("data-pv-kind=\"dm\""));
        let select = options().role_select("r", None);
        assert!(select.starts_with("<select data-kilitli name=\"r\" data-pick=\"rol\">"));
    }

    #[test]
    fn multi_value_fields_are_all_validated() {
        let options = options();
        let picked = form(&[("xp_role", "20"), ("xp_role", "21"), ("enabled", "1")]);
        let input = Input::new(&picked, &options);
        assert_eq!(input.ids("xp_role", &options.all_roles, "rol"), Ok(vec![20, 21]));
        // Listede olmayan tek bir değer bütün seçimi geçersiz kılar.
        assert_eq!(input.ids("xp_role", &options.roles, "rol"), Err("rol"));
        assert!(input.checked("enabled") && !input.checked("yok"));
        assert!(input.ids("bos", &options.roles, "rol").is_ok_and(|ids| ids.is_empty()));
    }

    #[test]
    fn rejects_channels_outside_the_guild() {
        let options = options();
        let foreign = form(&[("channel", "999"), ("threshold", "3")]);
        assert_eq!(settings_from("starboard", &Input::new(&foreign, &options)).err(), Some("kanal"));
        let valid = form(&[("channel", "10"), ("threshold", "3")]);
        assert!(matches!(
            settings_from("starboard", &Input::new(&valid, &options)).as_deref(),
            Ok([Setting::Starboard(Some(_), 3)])
        ));
    }

    #[test]
    fn validates_numbers_and_message_length() {
        let options = options();
        let too_big = form(&[("min_age", "9999"), ("raid", "0")]);
        assert_eq!(settings_from("koruma", &Input::new(&too_big, &options)).err(), Some("sayi"));
        let long = "a".repeat(MESSAGE_MAX + 1);
        let long_message = form(&[("mesaj", long.as_str())]);
        assert_eq!(Input::new(&long_message, &options).text("mesaj"), Err("metin"));
        assert_eq!(settings_from("yok", &Input::new(&[], &options)).err(), Some("hata"));
    }

    #[test]
    fn errors_point_at_the_field_that_caused_them() {
        let options = options();
        let form = vec![("min_age".to_owned(), "5".to_owned()), ("raid".to_owned(), "999".to_owned())];
        let input = Input::new(&form, &options);
        assert_eq!(settings_from("koruma", &input).err(), Some("sayi"));
        assert_eq!(input.culprit("sayi").as_deref(), Some("raid"));
        // Alana ait olmayan hata ve elle belirtilen alan.
        assert_eq!(input.culprit("hata"), None);
        assert_eq!(input.at("min_age", "bos"), "bos");
        assert_eq!(input.culprit("bos").as_deref(), Some("min_age"));
        input.at("", "bos");
        assert_eq!(input.culprit("bos"), None);
        input.at("a&durum=x", "bos");
        assert_eq!(input.culprit("bos"), None);
    }

    #[test]
    fn every_plugin_has_fields_and_unique_slug() {
        let options = options();
        let cfg = GuildConfig::default();
        let mut seen = std::collections::HashSet::new();
        for plugin in PLUGINS {
            assert!(seen.insert(plugin.slug));
            assert!(!is_enabled(plugin.slug, &cfg, Extra::default()));
            // Bu eklentilerin formu kendi modülünde (veritabanı okur).
            let own_module = ["karsilama", "dogrulama", "seviye", "moderasyon", "kayitlar", "tepki-rol", "ozel-komutlar", "zamanlayici", "gomulu-mesaj", "otomasyon", "basarimlar", "dogum-gunu", "biletler", "sosyal", "haberler", "yz", "bot", "topluluk", "ayarlar", "yayinlar", "otocevap", "davetler", "modmail", "yikim-korumasi", "discord-automod", "etiketler", "ekonomi", "sayaclar", "basvurular", "gecici-odalar", "anket", "cekilis", "ek-starboard", "muzik", "giris-kapisi", "rol-yapma", "ses-kaydi", "uye-kayit", "sunucu-etiketi", "emoji"];
            if !own_module.contains(&plugin.slug) {
                assert!(!form_fields(plugin.slug, &cfg, &options).is_empty(), "form yok: {}", plugin.slug);
            }
        }
    }
}
