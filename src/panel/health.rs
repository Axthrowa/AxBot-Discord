//! Sağlık kontrolü: sunucunun bütün eklenti ayarlarını tarar; silinmiş kanal / rol, eksik izin
//! (sunucu düzeyinde ve ayarlı kanalların kendi izin üzerine yazmalarında) ve eksik anahtar gibi
//! sorunları tek sayfada listeler. Botun kendi durumu: `/saglik` (dış izleyici için) ve herkese açık `/durum` sayfası.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::{ChannelType, GuildId, Permissions};
use tracing::warn;

use super::pages::{card, forbidden, human_duration, layout, layout_public, upper_ms, GuildNav, Nav, Page};
use super::{auth, can_manage};
use crate::setup_report::{self, State as FeatureState};
use crate::web::{escape, WebState};

/// Bir ayarın işaret ettiği kanal ya da rol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Channel(u64),
    Role(u64),
}

/// Taranan bir bağlantı: hangi eklentide, ne için, neyi gösteriyor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub slug: &'static str,
    pub what: String,
    pub target: Target,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Problem {
    pub slug: &'static str,
    /// Sorunlu kanal: satırda Discord'daki yerine bağlantı verilir.
    pub channel: Option<u64>,
    pub text: String,
    pub fix: String,
}

fn link(slug: &'static str, what: impl Into<String>, target: Target) -> Link {
    Link { slug, what: what.into(), target }
}

/// Sunucuda artık bulunmayan kanal / rollere işaret eden bağlantılar (0 kimlikleri yok sayılır).
pub fn dangling(links: &[Link], channels: &HashSet<u64>, roles: &HashSet<u64>) -> Vec<Problem> {
    links
        .iter()
        .filter_map(|l| {
            let (missing, kind) = match l.target {
                Target::Channel(id) => (id != 0 && !channels.contains(&id), "kanal"),
                Target::Role(id) => (id != 0 && !roles.contains(&id), "rol"),
            };
            missing.then(|| Problem {
                slug: l.slug,
                text: format!("{}: ayarlı {kind} silinmiş.", l.what),
                fix: format!("Eklenti sayfasından yeni bir {kind} seç ya da ayarı kapat."),
                ..Problem::default()
            })
        })
        .collect()
}

/// Botun bir kanaldaki durumu (önbellekten): ad, tür ve kanal izinleri işlenmiş etkin izinler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelAccess {
    pub name: String,
    /// Discord adını gizledi (bot kanalı göremiyor).
    pub hidden: bool,
    pub kind: ChannelType,
    pub perms: Permissions,
}

/// Botun bir kanalda işini yapabilmesi için gereken izinler (türüne göre).
pub fn needed_in(kind: ChannelType) -> Permissions {
    match kind {
        // Bilet / geçici oda kategorileri: içinde kanal açılır.
        ChannelType::Category => Permissions::VIEW_CHANNEL | Permissions::MANAGE_CHANNELS,
        ChannelType::Voice | ChannelType::Stage => Permissions::VIEW_CHANNEL | Permissions::CONNECT,
        // Yazı kanalları: kayıtlar ve kartlar embed ve dosya ile gönderilir.
        _ => Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS | Permissions::ATTACH_FILES,
    }
}

/// Ayarlı kanallarda botun eksik izinleri; kanal başına tek satır (o kanalı kullanan ayarlar birlikte yazılır).
/// Önbellekte olmayan kanal (silinmiş ya da alt başlık) atlanır; silinmişler `dangling` ile ayrıca bulunur.
pub fn access_gaps(links: &[Link], access: &HashMap<u64, ChannelAccess>) -> Vec<Problem> {
    let mut order: Vec<u64> = Vec::new();
    let mut uses: HashMap<u64, (&'static str, Vec<&str>)> = HashMap::new();
    for l in links {
        let Target::Channel(id) = l.target else { continue };
        let Some(channel) = access.get(&id) else { continue };
        if channel.perms.contains(needed_in(channel.kind)) {
            continue;
        }
        let entry = uses.entry(id).or_insert_with(|| {
            order.push(id);
            (l.slug, Vec::new())
        });
        if !entry.1.contains(&l.what.as_str()) {
            entry.1.push(&l.what);
        }
    }
    order
        .into_iter()
        .filter_map(|id| {
            let channel = access.get(&id)?;
            let (slug, whats) = uses.get(&id)?;
            let missing = needed_in(channel.kind) - channel.perms;
            let mut fix = "Kanalı düzenle → İzinler: botun rolüne bu izinleri ver ya da bota engel koyan izin üzerine yazmasını kaldır. Yoksa bu kanala yazılanlar sessizce kaybolur.".to_owned();
            if channel.hidden {
                fix.insert_str(0, "Discord, botun göremediği kanalın adını gizler; hangisi olduğunu “Kanala git” gösterir. ");
            }
            Some(Problem {
                slug,
                channel: Some(id),
                text: format!("#{} kanalında botun izni eksik ({}): {}.", channel.name, whats.join(", "), crate::error::permission_names(missing)),
                fix,
            })
        })
        .collect()
}

/// Bütün eklenti ayarlarındaki kanal / rol bağlantılarını toplar. Okunamayan ayar atlanır.
async fn collect_links(state: &WebState, guild_id: GuildId) -> Vec<Link> {
    use Target::{Channel, Role};
    let (db, settings) = (&state.db, &state.settings);
    let mut links = Vec::new();

    if let Ok(cfg) = state.configs.get(db, guild_id).await {
        let channels = [
            ("karsilama", "Karşılama kanalı", cfg.welcome_channel),
            ("karsilama", "Veda kanalı", cfg.goodbye_channel),
            ("kayitlar", "Olay kayıt kanalı", cfg.event_log_channel),
            ("starboard", "Starboard kanalı", cfg.starboard_channel),
            ("oneriler", "Öneri kanalı", cfg.suggestion_channel),
            ("dogum-gunu", "Doğum günü kanalı", cfg.birthday_channel),
            ("gecici-odalar", "Oda oluşturma kanalı", cfg.tempvoice_hub),
            ("hayvanlar", "Hayvan yakalama kanalı", cfg.animal_channel),
        ];
        links.extend(channels.into_iter().filter_map(|(slug, what, id)| Some(link(slug, what, Channel(id?.get())))));
        let roles = [("karsilama", "Otomatik rol", cfg.autorole), ("dogrulama", "Doğrulama rolü", cfg.verify_role), ("dogum-gunu", "Doğum günü rolü", cfg.birthday_role)];
        links.extend(roles.into_iter().filter_map(|(slug, what, id)| Some(link(slug, what, Role(id?.get())))));
    }
    if let Ok(Some(c)) = state.modlog.channel(db, guild_id).await {
        links.push(link("kayitlar", "Mod kayıt kanalı", Channel(c.get())));
    }
    if let Ok(s) = settings.get::<crate::cards::WelcomeSettings>(db, guild_id).await {
        links.extend(s.extra_roles.iter().map(|r| link("karsilama", "Karşılamadaki ek rol", Role(*r))));
    }
    if let Ok(s) = settings.get::<crate::leveling::settings::LevelSettings>(db, guild_id).await {
        links.extend(s.announce_channel.map(|c| link("seviye", "Seviye duyuru kanalı", Channel(c))));
        links.extend(s.role_boosts.iter().map(|b| link("seviye", "XP çarpanı rolü", Role(b.role))));
    }
    if let Ok(s) = settings.get::<crate::automod::rules::ModSettings>(db, guild_id).await {
        links.extend(s.exempt_roles.iter().map(|r| link("moderasyon", "Otomatik moderasyondan muaf rol", Role(*r))));
        links.extend(s.log.group_channels.iter().map(|(group, id)| link("kayitlar", format!("Olay grubu kanalı ({group})"), Channel(*id))));
    }
    if let Ok(s) = settings.get::<crate::reaction_roles::ReactionRoleSettings>(db, guild_id).await {
        for menu in &s.menus {
            links.push(link("tepki-rol", format!("Rol menüsü “{}”", menu.title), Channel(menu.channel_id)));
            links.extend(menu.pairs.iter().map(|p| link("tepki-rol", format!("Rol menüsü “{}” içindeki rol", menu.title), Role(p.role))));
        }
    }
    if let Ok(s) = settings.get::<crate::customcmd::CustomCommandSettings>(db, guild_id).await {
        for command in &s.commands {
            let what = format!("Özel komut “!{}”", command.name);
            links.extend(command.add_roles.iter().chain(&command.remove_roles).chain(&command.required_roles).map(|r| link("ozel-komutlar", format!("{what}: rol"), Role(*r))));
            links.extend(command.channels.iter().map(|c| link("ozel-komutlar", format!("{what}: kanal"), Channel(*c))));
        }
    }
    if let Ok(s) = settings.get::<crate::automations::AutomationSettings>(db, guild_id).await {
        for automation in &s.automations {
            let what = format!("Otomasyon “{}”", automation.name);
            links.extend(automation.channel.iter().chain(&automation.message_channel).map(|c| link("otomasyon", format!("{what}: kanal"), Channel(*c))));
            links.extend(automation.role.iter().chain(&automation.add_roles).chain(&automation.remove_roles).map(|r| link("otomasyon", format!("{what}: rol"), Role(*r))));
        }
    }
    if let Ok(s) = settings.get::<crate::scheduler::recurring::TimerSettings>(db, guild_id).await {
        links.extend(s.timers.iter().map(|t| link("zamanlayici", "Tekrarlı mesajın kanalı", Channel(t.channel))));
    }
    if let Ok(s) = settings.get::<crate::feeds::FeedSettings>(db, guild_id).await {
        for feed in &s.feeds {
            links.push(link("sosyal", format!("Akış “{}”: duyuru kanalı", feed.name), Channel(feed.channel)));
            links.extend(feed.role.map(|r| link("sosyal", format!("Akış “{}”: etiketlenen rol", feed.name), Role(r))));
        }
    }
    if let Ok(s) = settings.get::<crate::news::NewsSettings>(db, guild_id).await {
        if s.enabled {
            links.extend(s.channel.map(|c| link("haberler", "Haber kanalı", Channel(c))));
            links.extend(s.channels.iter().map(|(k, c)| link("haberler", format!("Haber kanalı ({k})"), Channel(*c))));
            links.extend(s.role.map(|r| link("haberler", "Haberlerde etiketlenen rol", Role(r))));
            links.extend(s.roles.iter().map(|(k, r)| link("haberler", format!("Haberlerde etiketlenen rol ({k})"), Role(*r))));
        }
    }
    if let Ok(s) = settings.get::<crate::community::CommunitySettings>(db, guild_id).await {
        links.extend(s.sticky.iter().map(|x| link("topluluk", "Sabit mesajın kanalı", Channel(x.channel))));
        links.extend(s.counting_channel.map(|c| link("topluluk", "Sayma kanalı", Channel(c))));
        links.extend(s.confession_channel.map(|c| link("topluluk", "İtiraf kanalı", Channel(c))));
        links.extend(s.word_chain_channel.map(|c| link("topluluk", "Kelime zinciri kanalı", Channel(c))));
        links.extend(s.season_channel.map(|c| link("topluluk", "Sezon duyuru kanalı", Channel(c))));
        links.extend(s.clip_channel.map(|c| link("topluluk", "Klip kanalı", Channel(c))));
        links.extend(s.confession_log_channel.map(|c| link("topluluk", "İtiraf yazarının bildirildiği kanal", Channel(c))));
        links.extend(s.manager_roles.iter().map(|r| link("ayarlar", "Bot yöneticisi rolü", Role(*r))));
        links.extend(s.boost_channel.map(|c| link("topluluk", "Takviye teşekkür kanalı", Channel(c))));
        links.extend(s.boost_role.map(|r| link("topluluk", "Takviye ödül rolü", Role(r))));
    }
    if let Ok(s) = settings.get::<crate::music::playlists::MusicExtras>(db, guild_id).await {
        links.extend(s.dj_role.map(|r| link("muzik", "DJ rolü", Role(r))));
    }
    if let Ok(s) = settings.get::<crate::modmail::ModmailSettings>(db, guild_id).await {
        links.extend(s.channel.map(|c| link("modmail", "ModMail yetkili kanalı", Channel(c))));
    }
    if let Ok(s) = settings.get::<crate::starboard::StarboardSettings>(db, guild_id).await {
        links.extend(s.boards.iter().map(|b| link("ek-starboard", format!("{} panosunun kanalı", b.emoji), Channel(b.channel))));
    }
    if let Ok(s) = settings.get::<crate::invites::InviteSettings>(db, guild_id).await {
        links.extend(s.invite_roles.iter().map(|r| link("davetler", format!("“{}” davetiyle verilen rol", r.code), Role(r.role))));
    }
    if let Ok(s) = settings.get::<crate::antinuke::AntiNukeSettings>(db, guild_id).await {
        links.extend(s.trusted_roles.iter().map(|r| link("yikim-korumasi", "Güvenilen rol", Role(*r))));
    }
    if let Ok(s) = settings.get::<crate::nativeautomod::NativeAutomodSettings>(db, guild_id).await {
        links.extend(s.alert_channel.map(|c| link("discord-automod", "Discord AutoMod bildirim kanalı", Channel(c))));
        links.extend(s.exempt_roles.iter().map(|r| link("discord-automod", "Discord AutoMod muaf rolü", Role(*r))));
    }
    if let Ok(s) = settings.get::<crate::ai::characters::AiSettings>(db, guild_id).await {
        links.extend(s.assignments.iter().map(|a| link("yz", "Karakter atanmış kanal", Channel(a.channel))));
    }
    if let Ok(channels) = state.ai.channels(db, guild_id).await {
        links.extend(channels.iter().map(|c| link("yz", "Yapay zekâ sohbet kanalı", Channel(c.get()))));
    }
    if let Ok(Some(t)) = crate::tickets::load_settings(db, guild_id).await {
        links.extend(t.category_id.map(|c| link("biletler", "Bilet kategorisi", Channel(c.get()))));
        links.extend(t.support_role_id.map(|r| link("biletler", "Destek ekibi rolü", Role(r.get()))));
    }
    if let Ok(s) = settings.get::<crate::tickets::TicketExtras>(db, guild_id).await {
        links.extend(s.closed_category.map(|c| link("biletler", "Kapatılan biletlerin kategorisi", Channel(c))));
    }
    if let Ok(list) = crate::youtube::list(db, guild_id).await {
        for sub in list {
            links.push(link("yayinlar", format!("YouTube “{}”: duyuru kanalı", sub.name), Channel(sub.channel_id.get())));
            links.extend(sub.role_id.map(|r| link("yayinlar", format!("YouTube “{}”: etiketlenen rol", sub.name), Role(r.get()))));
        }
    }
    if let Ok(list) = crate::streams::list(db, guild_id).await {
        for sub in list {
            links.push(link("yayinlar", format!("{} “{}”: duyuru kanalı", sub.platform.label(), sub.login), Channel(sub.channel_id.get())));
            links.extend(sub.role_id.map(|r| link("yayinlar", format!("{} “{}”: etiketlenen rol", sub.platform.label(), sub.login), Role(r.get()))));
        }
    }
    links
}

/// Kanal / rol dışındaki sorunlar: eksik anahtar, kapalı izin gibi.
async fn other_problems(state: &WebState, guild_id: GuildId) -> Vec<Problem> {
    let db = &state.db;
    let mut problems = Vec::new();
    let mut add = |slug: &'static str, text: &str, fix: &str| problems.push(Problem { slug, text: text.to_owned(), fix: fix.to_owned(), ..Problem::default() });

    if state.panel.ai.is_none() && state.ai.channels(db, guild_id).await.is_ok_and(|c| !c.is_empty()) {
        add("yz", "Yapay zekâ kanalı ayarlı ama yapay zekâ anahtarı yok; bot bu kanallarda cevap vermez.", "Bot sahibi .env dosyasına NVIDIA_API_KEY ya da GEMINI_API_KEY yazıp botu yeniden başlatmalı.");
    }
    if let Ok(list) = crate::streams::list(db, guild_id).await {
        if list.iter().any(|s| !state.streams.is_configured(s.platform)) {
            add("yayinlar", "Twitch / Kick kanalı takip ediliyor ama o platformun anahtarları yok; duyuru gelmez.", "Bot sahibi .env dosyasına platformun Client ID ve Secret değerlerini yazmalı.");
        }
    }
    if let Ok(feeds) = state.settings.get::<crate::feeds::FeedSettings>(db, guild_id).await {
        let needs_bridge = feeds.feeds.iter().any(|f| matches!(f.kind, crate::feeds::Kind::X | crate::feeds::Kind::Instagram | crate::feeds::Kind::Tiktok));
        if needs_bridge && crate::integrations::get().rss_bridge_url.is_none() {
            add("sosyal", "X / Instagram / TikTok akışı var ama RSS köprüsü tanımlı değil; duyuru gelmez.", "Bot sahibi .env dosyasına RSS_BRIDGE_URL yazmalı.");
        }
        let failing: Vec<&str> = feeds.feeds.iter().filter(|f| crate::feeds::is_failing(&f.url)).map(|f| f.name.as_str()).collect();
        if !failing.is_empty() {
            add(
                "sosyal",
                &format!("Şu akışlar son 15 dakikadır okunamıyor: {}.", failing.join(", ")),
                "Kaynağın hâlâ herkese açık olduğunu kontrol et. X / Instagram / TikTok ise RSS köprüsü (RSSHub) çalışıyor mu ve oturum bilgisi güncel mi, bot sahibine sor.",
            );
        }
    }
    if !state.panel.members_intent {
        add("karsilama", "Server Members Intent kapalı: karşılama, otorol, giriş koruması ve üye kayıtları çalışmaz.", "Developer Portal → Bot → Server Members Intent'i aç, botu yeniden başlat.");
    }
    if let Ok(s) = state.settings.get::<crate::automod::rules::ModSettings>(db, guild_id).await {
        if s.actions.get(crate::automod::rules::Rule::Phishing) != crate::automod::rules::RuleAction::Off && crate::phishing::is_stale() {
            add(
                "moderasyon",
                "Dolandırıcı bağlantı kuralı açık ama oltalama listesi bir gündür güncellenemedi (ya da hiç indirilemedi); yeni siteler yakalanmayabilir.",
                "Botun GitHub'a (raw.githubusercontent.com) erişebildiğini kontrol et. Liste 6 saatte bir yeniden denenir.",
            );
        }
    }
    if let Ok(s) = state.settings.get::<crate::antinuke::AntiNukeSettings>(db, guild_id).await {
        if s.enabled && state.configs.get(db, guild_id).await.is_ok_and(|cfg| cfg.event_log_channel.is_none()) {
            add("yikim-korumasi", "Yıkım koruması açık ama olay kayıt kanalı yok; tetiklenince uyarı yazılacak yer bulunamaz.", "“Olay kayıtları” sayfasından bir kayıt kanalı seç.");
        }
    }
    problems
}

pub async fn page(State(state): State<WebState>, headers: HeaderMap, Path(guild): Path<u64>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let Some(guild_id) = (guild != 0).then(|| GuildId::new(guild)) else {
        return forbidden();
    };
    if !can_manage(&state, session.user, guild_id).await {
        return forbidden();
    }
    // Sunucunun kanal ve rolleri (önbellekten; kilit hemen bırakılır). Alt başlıklar da kanal sayılır.
    let bot_id = state.cache.current_user().id;
    let Some((name, channels, roles, access)) = state.cache.guild(guild_id).map(|g| {
        let channels: HashSet<u64> = g.channels.keys().map(|c| c.get()).chain(g.threads.iter().map(|t| t.id.get())).collect();
        let roles: HashSet<u64> = g.roles.keys().map(|r| r.get()).collect();
        // Botun üyeliği önbellekte yoksa kanal izinleri denetlenemez (boş harita).
        let access: HashMap<u64, ChannelAccess> = g.members.get(&bot_id).map_or_else(HashMap::new, |me| {
            g.channels
                .values()
                .map(|c| (c.id.get(), ChannelAccess { name: crate::backup::shown_name(c), hidden: crate::backup::is_hidden(c), kind: c.kind, perms: g.user_permissions_in(c, me) }))
                .collect()
        });
        (g.name.clone(), channels, roles, access)
    }) else {
        return forbidden();
    };

    let mut problems = Vec::new();
    if let Some(count) = super::slash::problem_count(&state, guild_id).await.filter(|n| *n > 0) {
        problems.push(Problem {
            slug: "ayarlar",
            text: format!("Discord'daki slash komutlarından {count} tanesi olması gerekenden farklı ya da eksik / fazladan."),
            fix: "Panel ayarları → Slash komut tanısı sayfasından yeniden eşitle.".to_owned(),
            ..Problem::default()
        });
    }
    match setup_report::build(&state.http, &state.cache, &state.db, &state.configs, guild_id).await {
        Ok(report) => {
            if !report.missing.is_empty() {
                problems.push(Problem {
                    slug: "",
                    text: format!("Botun eksik izinleri: {}.", crate::error::permission_names(report.missing)),
                    fix: "Sunucu Ayarları → Roller → botun rolü → bu izinleri aç. Sayaç kanalları, geçici odalar ve moderasyon bu izinler olmadan sessizce çalışmaz.".to_owned(),
                    ..Problem::default()
                });
            }
            if !report.role_on_top {
                problems.push(Problem {
                    slug: "",
                    text: "Botun rolü en üstte değil.".to_owned(),
                    fix: "Sunucu Ayarları → Roller → botun rolünü en üste sürükle; yoksa altındaki rolleri veremez, üstündekileri cezalandıramaz.".to_owned(),
                    ..Problem::default()
                });
            }
            for feature in report.features.iter().filter(|f| matches!(f.state, FeatureState::Broken)) {
                problems.push(Problem { slug: "", text: format!("{}: ayarlı kanal ya da rol silinmiş.", feature.name), fix: format!("Yeniden ayarla: {}", feature.command), ..Problem::default() });
            }
        }
        Err(e) => warn!(guild = %guild_id, error = ?e, "Sağlık kontrolü: sunucu raporu alınamadı"),
    }
    let links = collect_links(&state, guild_id).await;
    let scanned = links.len();
    problems.extend(dangling(&links, &channels, &roles));
    problems.extend(access_gaps(&links, &access));
    problems.extend(other_problems(&state, guild_id).await);
    // Aynı sorun iki kaynaktan gelebilir (kurulum raporu + tarama).
    let mut seen = HashSet::new();
    problems.retain(|p| seen.insert(p.text.clone()));
    super::notices::remember_health(&state, guild_id, problems.len()).await;

    let mut body = format!(
        "<p><a href=\"/panel/sunucu/{guild_id}\">← {}</a></p><h1>🩺 Sağlık kontrolü</h1>\
         <p class=\"sub\">Eklenti ayarlarındaki {scanned} kanal / rol bağlantısı, botun sunucu ve kanal izinleri ve gerekli anahtarlar tarandı.</p>",
        escape(&name)
    );
    if problems.is_empty() {
        body.push_str("<div class=\"box\">✅ Sorun bulunamadı. Bütün ayarlar var olan kanal ve rollere işaret ediyor, botun izinleri tam.</div>");
    } else {
        let _ = write!(body, "<div class=\"box warn\">⚠️ <b>{}</b> sorun bulundu. Düzelttikten sonra bu sayfayı yenile.</div><div style=\"height:14px\"></div>", problems.len());
        body.push_str("<table><tr><th>Sorun</th><th>Ne yapmalı</th><th></th></tr>");
        for problem in &problems {
            let mut open = if problem.slug.is_empty() { String::new() } else { format!("<a href=\"/panel/sunucu/{guild_id}/eklenti/{}\">Aç →</a>", problem.slug) };
            if let Some(channel) = problem.channel {
                let _ = write!(open, "<br><a href=\"https://discord.com/channels/{guild_id}/{channel}\" target=\"_blank\" rel=\"noopener\">Kanala git</a>");
            }
            let _ = write!(body, "<tr><td>{}</td><td>{}</td><td style=\"white-space:nowrap\">{open}</td></tr>", escape(&problem.text), escape(&problem.fix));
        }
        body.push_str("</table>");
    }
    body.push_str(
        "<p class=\"note\">Bir kanal ya da rol silindiğinde karşılama, otorol, kayıt kanalı gibi temel ayarlar kendiliğinden kapatılır ve olay kayıt kanalına \
         not düşülür; diğer eklentilerdeki kopuk bağlantılar burada görünür.</p>",
    );
    let nav = GuildNav { id: guild_id, name: &name, active: "saglik" };
    Html(layout(&state, &session, Nav::Home, Some(nav), Page { title: "Sağlık kontrolü", body }).await).into_response()
}

/// Botun bağlantıları şu an çalışıyor mu?
struct Vitals {
    discord: bool,
    database: bool,
    redis: bool,
    /// Discord'a gidiş dönüş süresi (bağlandıktan sonraki ilk yoklamaya kadar bilinmez).
    latency: Option<Duration>,
}

async fn vitals(state: &WebState) -> Vitals {
    let (discord, latency) = match state.panel.shards.get() {
        Some(manager) => {
            let runners = manager.runners.lock().await;
            let connected = !runners.is_empty() && runners.values().all(|r| r.stage == poise::serenity_prelude::ConnectionStage::Connected);
            (connected, runners.values().filter_map(|r| r.latency).max())
        }
        None => (false, None),
    };
    let database = sqlx::query("SELECT 1").execute(&state.db).await.is_ok();
    let mut conn = state.redis.clone();
    let redis = redis::cmd("PING").query_async::<String>(&mut conn).await.is_ok();
    Vitals { discord, database, redis, latency }
}

/// Herkese açık sayfa bu kadar süre yeniden hesaplanmaz: çok istek veritabanını ve Redis'i yormasın.
const STATUS_FOR: Duration = Duration::from_secs(20);
static STATUS: tokio::sync::Mutex<Option<(Instant, String)>> = tokio::sync::Mutex::const_new(None);

/// `GET /durum`: herkese açık durum sayfası. Komut ve sunucu adı içermez (özel komut adları sunucuya aittir).
pub async fn public_status(State(state): State<WebState>) -> Response {
    let mut saved = STATUS.lock().await;
    if let Some((_, page)) = saved.as_ref().filter(|(at, _)| at.elapsed() < STATUS_FOR) {
        return Html(page.clone()).into_response();
    }
    let vitals = vitals(&state).await;
    let week = crate::timings::Week::load(&state.redis).await.inspect_err(|e| warn!(error = %e, "Durum sayfası: süreler okunamadı")).ok();
    let page = layout_public("Durum", &status_html(&vitals, state.panel.started_at.elapsed(), week.as_ref()));
    *saved = Some((Instant::now(), page.clone()));
    Html(page).into_response()
}

fn status_html(vitals: &Vitals, uptime: Duration, week: Option<&crate::timings::Week>) -> String {
    use crate::timings::{Kind, STEP_FIRST_SOUND};
    let badge = |ok: bool| if ok { "<span class=\"badge b-ok\">ÇALIŞIYOR</span>" } else { "<span class=\"badge b-err\">SORUN VAR</span>" };
    let latency = vitals.latency.map_or_else(|| "—".to_owned(), |l| format!("{} ms", l.as_millis()));
    let mut out = format!(
        "<h1>AxBot durumu</h1><p class=\"sub\">Botun şu anki hâli ve son 7 günün hızı</p><div class=\"cards\">{}{}{}{}</div><h2>Hız</h2>",
        card("Discord bağlantısı", badge(vitals.discord)),
        card("Veri kaydı", badge(vitals.database && vitals.redis)),
        card("Çalışma süresi", &human_duration(uptime)),
        card("Discord gecikmesi", &latency),
    );
    let rows = [
        ("Komut ve düğmelere ilk cevap", week.and_then(|w| w.total(Kind::FirstReply))),
        ("/çal komutundan ilk sese", week.and_then(|w| w.rows(Kind::Play).into_iter().find(|r| r.name == STEP_FIRST_SOUND))),
    ];
    let rows: String = rows
        .into_iter()
        .filter_map(|(title, row)| {
            let row = row?;
            Some(format!("<tr><td>{title}</td><td>{}</td><td>{}</td><td>{}</td></tr>", row.count, upper_ms(row.p50), upper_ms(row.p95)))
        })
        .collect();
    if rows.is_empty() {
        out.push_str("<div class=\"box\">Son 7 günde ölçüm yok.</div>");
    } else {
        let _ = write!(
            out,
            "<div class=\"overflow-auto\"><table><tr><th>Ne</th><th>Ölçüm</th><th>Tipik</th><th>En yavaş %5</th></tr>{rows}</table></div>\
             <p class=\"note\">Gerçek kullanımdan ölçülür; süreler üst sınırdır (≤ 300 ms: 250 ile 300 ms arasında).</p>"
        );
    }
    out
}

/// Dışarıdan "bot çalışıyor mu" yoklaması: her şey yolundaysa 200, değilse 503. Gizli bilgi içermez.
pub async fn probe(State(state): State<WebState>) -> Response {
    let Vitals { discord, database, redis, .. } = vitals(&state).await;
    let ok = discord && database && redis;
    let body = serde_json::json!({ "durum": if ok { "calisiyor" } else { "sorun" }, "discord": discord, "veritabani": database, "redis": redis, "calisma_suresi_sn": state.panel.started_at.elapsed().as_secs() });
    let status = if ok { axum::http::StatusCode::OK } else { axum::http::StatusCode::SERVICE_UNAVAILABLE };
    (status, axum::Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_page_shows_problems_and_missing_data() {
        let mut vitals = Vitals { discord: true, database: true, redis: true, latency: Some(Duration::from_millis(42)) };
        let html = status_html(&vitals, Duration::from_secs(90 * 60), None);
        assert!(html.contains("42 ms") && html.contains("1 sa 30 dk") && html.contains("ölçüm yok") && !html.contains("SORUN VAR"));
        vitals.redis = false;
        assert_eq!(status_html(&vitals, Duration::ZERO, None).matches("SORUN VAR").count(), 1);
    }

    #[test]
    fn finds_only_missing_targets() {
        let links = vec![
            link("karsilama", "Karşılama kanalı", Target::Channel(10)),
            link("karsilama", "Otomatik rol", Target::Role(20)),
            link("sosyal", "Akış", Target::Channel(11)),
            link("ayarlar", "Rol", Target::Role(21)),
            // 0 = "ayarlanmamış" artıkları; sorun sayılmaz.
            link("topluluk", "Sabit mesaj", Target::Channel(0)),
        ];
        let channels: HashSet<u64> = [10].into();
        let roles: HashSet<u64> = [21].into();
        let found = dangling(&links, &channels, &roles);
        assert_eq!(found.iter().map(|p| (p.slug, p.text.as_str())).collect::<Vec<_>>(), [("karsilama", "Otomatik rol: ayarlı rol silinmiş."), ("sosyal", "Akış: ayarlı kanal silinmiş.")]);
        assert!(dangling(&[], &channels, &roles).is_empty());
    }

    #[test]
    fn finds_channels_the_bot_cannot_use() {
        let text = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS | Permissions::ATTACH_FILES;
        let access: HashMap<u64, ChannelAccess> = [
            (1, ChannelAccess { name: "mod-log".into(), hidden: true, kind: ChannelType::Text, perms: Permissions::empty() }),
            (2, ChannelAccess { name: "genel".into(), hidden: false, kind: ChannelType::Text, perms: text }),
            (3, ChannelAccess { name: "Biletler".into(), hidden: false, kind: ChannelType::Category, perms: Permissions::VIEW_CHANNEL }),
            (4, ChannelAccess { name: "Sohbet".into(), hidden: false, kind: ChannelType::Voice, perms: Permissions::VIEW_CHANNEL | Permissions::CONNECT }),
        ]
        .into();
        let links = vec![
            link("moderasyon", "Mod log kanalı", Target::Channel(1)),
            link("biletler", "Bilet kayıt kanalı", Target::Channel(1)),
            link("karsilama", "Karşılama kanalı", Target::Channel(2)),
            link("biletler", "Bilet kategorisi", Target::Channel(3)),
            link("gecici-oda", "Oda oluştur", Target::Channel(4)),
            // Önbellekte yok (silinmiş): burada sayılmaz.
            link("sosyal", "Akış", Target::Channel(9)),
            link("ayarlar", "Rol", Target::Role(1)),
        ];
        let found = access_gaps(&links, &access);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].slug, "moderasyon");
        assert!(found[0].text.starts_with("#mod-log kanalında botun izni eksik (Mod log kanalı, Bilet kayıt kanalı): "), "{}", found[0].text);
        assert!(found[0].text.contains("Kanalı Görüntüle") && found[0].text.contains("Mesaj Gönder"), "{}", found[0].text);
        assert!(found[1].text.starts_with("#Biletler") && found[1].text.contains("Kanalları Yönet") && !found[1].text.contains("Kanalı Görüntüle"), "{}", found[1].text);
        // Adı gizlenen kanalda ad işe yaramaz: hangisi olduğu bağlantıyla bulunur.
        assert_eq!(found[0].channel, Some(1));
        assert!(found[0].fix.contains("Kanala git") && !found[1].fix.contains("Kanala git"));
        // Bağlantı yoksa sorun yok.
        assert!(access_gaps(&[], &access).is_empty());
    }
}
