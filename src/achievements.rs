//! Başarımlar: üyeler mesaj yazdıkça, tepki verdikçe, seste zaman geçirdikçe, alt başlık açıp katıldıkça,
//! çekilişe katıldıkça, mağazadan ürün aldıkça, rol aldıkça, takviye yaptıkça ve doğum gününü girince rozet kazanır.
//!
//! Sayaçlar Redis'te bir hash'te tutulur (`ach:{sunucu}:{üye}`); olay başına tek `HINCRBY`.
//! PostgreSQL'e yalnızca bir başarım (ya da kademesi) kazanıldığında yazılır. Eşik "tam geçildiği anda"
//! yakalandığı için kazanılmış başarımları olay başına okumak gerekmez.
//! Kademeli başarımda her kademe ayrı kayıttır: ilk kademe `anahtar`, sonrakiler `anahtar:1`, `anahtar:2`…

use std::collections::HashMap;
use std::sync::Arc;

use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateActionRow, CreateAllowedMentions, CreateAttachment, CreateButton, CreateMessage, GuildId, Mentionable, RoleId, User,
    UserId, VoiceState,
};
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, warn};

use crate::data::Data;
use crate::db::snowflake;
use crate::reaction_roles;
use crate::settings::PluginConfig;

pub const MAX_CUSTOM: usize = 30;
pub const MAX_REWARD_XP: u32 = 100_000;
pub const MAX_REWARD_MONEY: u32 = 1_000_000;
pub const MAX_TIERS: usize = 10;
/// "Az kaldı" duyurusu yalnızca bu eşikten büyük kademelerde (küçük eşiklerde gürültü olmasın).
const NEAR_MIN_THRESHOLD: u64 = 8;

pub const DEFAULT_MESSAGE: &str = "🏅 {kullanıcı} **{başarım}** başarımını kazandı! ({eşik} {tür})";
pub const NEAR_MESSAGE: &str = "⏳ {kullanıcı}, **{başarım}** başarımına az kaldı: {sayaç} / {eşik} {tür}.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Messages,
    Reactions,
    Voice,
    Threads,
    ThreadJoins,
    Giveaways,
    Purchases,
    RolesGained,
    Boosts,
    Birthday,
}

impl Kind {
    pub const ALL: [(Self, &'static str, &'static str); 10] = [
        (Self::Messages, "messages", "gönderilen mesaj"),
        (Self::Reactions, "reactions", "eklenen tepki"),
        (Self::Voice, "voice", "seste geçirilen dakika"),
        (Self::Threads, "threads", "açılan alt başlık"),
        (Self::ThreadJoins, "thread_joins", "katılınan alt başlık"),
        (Self::Giveaways, "giveaways", "katılınan çekiliş"),
        (Self::Purchases, "purchases", "mağazadan alınan ürün"),
        (Self::RolesGained, "roles_gained", "alınan rol"),
        (Self::Boosts, "boosts", "sunucu takviyesi"),
        (Self::Birthday, "birthday", "doğum günü kaydı"),
    ];

    pub fn code(self) -> &'static str {
        Self::ALL.iter().find(|(k, _, _)| *k == self).map_or("messages", |(_, code, _)| code)
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, c, _)| *c == code).map(|(k, _, _)| *k)
    }

    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|(k, _, _)| *k == self).map_or("", |(_, _, label)| label)
    }
}

/// Rozet görünümü (`cards::render_badge`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Badge {
    /// `daire`, `kalkan`, `altigen`, `yildiz`
    pub shape: String,
    /// `#RRGGBB`
    pub colour: String,
    /// Rozetin ortasındaki en fazla 3 karakter (boşsa başarım adının baş harfi).
    pub label: String,
    /// Rozetin içine konan resim (https adresi; boşsa renk + yazı). Kademe rengi çerçevede kalır.
    pub image: String,
}

/// Rozet resmi adresinin en fazla uzunluğu.
pub const MAX_BADGE_IMAGE_URL: usize = 400;

impl Default for Badge {
    fn default() -> Self {
        Self { shape: "daire".to_owned(), colour: "#F1C40F".to_owned(), label: String::new(), image: String::new() }
    }
}

pub const SHAPES: [(&str, &str); 4] = [("daire", "Daire"), ("kalkan", "Kalkan"), ("altigen", "Altıgen"), ("yildiz", "Yıldız")];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier {
    pub name: String,
    pub threshold: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    /// Kalıcı kimlik (kazanılan başarımlar bununla saklanır).
    pub key: String,
    /// İlk kademenin (tek kademeli başarımda başarımın) adı.
    pub name: String,
    pub kind: Kind,
    /// İlk kademenin eşiği.
    pub threshold: u64,
    #[serde(default)]
    pub reward_role: Option<u64>,
    #[serde(default)]
    pub reward_xp: u32,
    #[serde(default)]
    pub reward_money: u32,
    /// Ödül olarak üyeden alınan rol (ör. "Yeni üye").
    #[serde(default)]
    pub remove_role: Option<u64>,
    /// İlk kademeden sonraki kademeler; eşikler artan sırada. Ödüller son kademede verilir.
    #[serde(default)]
    pub tiers: Vec<Tier>,
    /// Bu andan (unix saniye) sonra kazanılamaz.
    #[serde(default)]
    pub deadline: Option<i64>,
    /// Bu başarıma özel duyuru (boşsa sunucunun duyuru metni).
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub badge: Badge,
}

/// Bir kademe: sıra (0'dan), ad, eşik.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub index: usize,
    pub name: String,
    pub threshold: u64,
}

impl Definition {
    pub fn steps(&self) -> Vec<Step> {
        std::iter::once(Step { index: 0, name: self.name.clone(), threshold: self.threshold })
            .chain(self.tiers.iter().enumerate().map(|(i, t)| Step { index: i + 1, name: t.name.clone(), threshold: t.threshold }))
            .collect()
    }

    /// Kademenin kayıt anahtarı.
    pub fn step_key(&self, index: usize) -> String {
        if index == 0 {
            self.key.clone()
        } else {
            format!("{}:{index}", self.key)
        }
    }

    pub fn is_last(&self, step: &Step) -> bool {
        step.index == self.tiers.len()
    }

    /// Kademeli başarımda "Ad — Kademe", tekte yalnız ad.
    pub fn title(&self, step: &Step) -> String {
        if self.tiers.is_empty() {
            step.name.clone()
        } else if step.index == 0 {
            // Hazır başarımlarda ilk kademe "Bronz"dur; özel başarımda ilk kademe adı başarımın adıdır.
            if self.medals() { format!("{} — {}", self.name, MEDALS[0]) } else { step.name.clone() }
        } else {
            format!("{} — {}", self.name, step.name)
        }
    }

    /// Kademeleri Bronz/Gümüş/Altın/Elmas diye mi adlanmış (hazır başarımlar)?
    pub fn medals(&self) -> bool {
        self.tiers.first().is_some_and(|t| t.name == MEDALS[1])
    }

    pub fn open(&self, now: i64) -> bool {
        self.deadline.is_none_or(|d| now <= d)
    }
}

/// Kademe eşikleri artan sırada mı (ilk eşik dahil)?
pub fn tiers_valid(first: u64, tiers: &[Tier]) -> bool {
    tiers.len() <= MAX_TIERS
        && std::iter::once(first).chain(tiers.iter().map(|t| t.threshold)).collect::<Vec<_>>().windows(2).all(|w| w[0] < w[1])
}

/// Hazır başarımların kademe adları (ilk kademe başarımın kendisi: Bronz).
pub const MEDALS: [&str; 4] = ["Bronz", "Gümüş", "Altın", "Elmas"];

/// Hazır başarımlar: `(kimlik, ad, tür, kademe eşikleri)`. Kademeler `MEDALS` sırasıyla adlanır.
/// Kimlikler eski tek kademeli başarımların ilkidir; eski kayıtlar göçle (`…_achievement_tiers.sql`) kademeye çevrildi.
pub const DEFAULTS: &[(&str, &str, Kind, &[u64])] = &[
    ("msg_100", "Geveze", Kind::Messages, &[100, 1_000, 10_000, 100_000]),
    ("react_10", "Tepki Ustası", Kind::Reactions, &[10, 100, 500, 1_000]),
    ("voice_20", "Ses Müdavimi", Kind::Voice, &[20, 180, 720, 1_440]),
    ("thread_5", "Konu Açan", Kind::Threads, &[5, 10, 25, 50]),
    ("tjoin_10", "Konu Gezgini", Kind::ThreadJoins, &[10, 25, 50, 100]),
    ("gw_5", "Şans Avcısı", Kind::Giveaways, &[5, 25, 50, 100]),
    ("buy_1", "Müdavim Müşteri", Kind::Purchases, &[1, 10, 25, 50]),
    ("role_5", "Rol Koleksiyoncusu", Kind::RolesGained, &[5, 10, 20, 30]),
    ("boost_1", "Destekçi", Kind::Boosts, &[1, 2, 5, 10]),
    ("bday_1", "Pastayı Kim Getirdi", Kind::Birthday, &[1]),
];

/// Hazır başarımın tanımı: ilk eşik başarımın kendisi, sonrakiler Gümüş/Altın/Elmas kademeleri.
pub fn default_definition(key: &str, name: &str, kind: Kind, thresholds: &[u64]) -> Definition {
    Definition {
        key: key.to_owned(),
        name: name.to_owned(),
        kind,
        threshold: thresholds.first().copied().unwrap_or(1),
        tiers: thresholds.iter().skip(1).zip(MEDALS.iter().skip(1)).map(|(t, m)| Tier { name: (*m).to_owned(), threshold: *t }).collect(),
        ..Definition::default()
    }
}

/// Kademe renkleri: bronz, gümüş, altın, elmas.
pub const MEDAL_COLOURS: [[u8; 3]; 4] = [[205, 127, 50], [192, 199, 208], [241, 196, 15], [93, 220, 255]];

/// Kademesiz hazır/özel başarımın rozet rengi (türe göre).
pub fn kind_colour(kind: Kind) -> [u8; 3] {
    match kind {
        Kind::Messages => [88, 101, 242],
        Kind::Reactions => [241, 196, 15],
        Kind::Voice => [46, 204, 113],
        Kind::Threads | Kind::ThreadJoins => [26, 188, 156],
        Kind::Giveaways => [231, 76, 60],
        Kind::Purchases => [230, 126, 34],
        Kind::RolesGained => [155, 89, 182],
        Kind::Boosts => [255, 115, 250],
        Kind::Birthday => [236, 64, 122],
    }
}

/// Özel rozeti olmayan başarımın şekli (türe göre; renkler kademeyi gösterdiği için şekil türü ayırır).
pub fn kind_shape(kind: Kind) -> &'static str {
    match kind {
        Kind::Messages | Kind::Birthday => "daire",
        Kind::Reactions | Kind::Giveaways | Kind::Boosts => "yildiz",
        Kind::Voice | Kind::RolesGained => "altigen",
        Kind::Threads | Kind::ThreadJoins | Kind::Purchases => "kalkan",
    }
}

/// Kademenin rozeti: (şekil, renk, yazı). Kademeli başarımda renk her zaman kademenin rengidir (bronz, gümüş…);
/// tek kademelide özel renk ya da türün rengi. Şekil ve yazı özel rozetten, yoksa türden ve adın baş harfinden.
/// Rozet resmi (`badge.image`) ayrıca çizilir.
pub fn badge_look(definition: &Definition, index: usize) -> (String, [u8; 3], String) {
    let custom = definition.badge != Badge::default();
    let label = if definition.badge.label.is_empty() { definition.name.chars().next().map(String::from).unwrap_or_default() } else { definition.badge.label.clone() };
    let colour = if !definition.tiers.is_empty() {
        MEDAL_COLOURS[index.min(MEDAL_COLOURS.len() - 1)]
    } else if custom {
        crate::cards::parse_hex(&definition.badge.colour).unwrap_or([241, 196, 15])
    } else {
        kind_colour(definition.kind)
    };
    let shape = if custom { definition.badge.shape.clone() } else { kind_shape(definition.kind).to_owned() };
    (shape, colour, label)
}

/// Hazır başarımın panelde değiştirilmemiş rozeti (rozet sekmesi bununla karşılaştırır).
pub fn default_badge(kind: Kind) -> Badge {
    Badge { shape: kind_shape(kind).to_owned(), ..Badge::default() }
}

/// Kazanan üye oranına göre nadirlik.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rarity {
    Common,
    Rare,
    Epic,
    Legendary,
}

impl Rarity {
    /// %50+ yaygın, %10-50 nadir, %1-10 destansı, %1 altı (ya da henüz kimse) efsanevi.
    pub fn of(count: i64, members: u64) -> Self {
        let Ok(count) = u64::try_from(count) else { return Self::Legendary };
        if members == 0 || count == 0 {
            return Self::Legendary;
        }
        match count.saturating_mul(1000) / members {
            500.. => Self::Common,
            100.. => Self::Rare,
            10.. => Self::Epic,
            _ => Self::Legendary,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Common => "Yaygın",
            Self::Rare => "Nadir",
            Self::Epic => "Destansı",
            Self::Legendary => "Efsanevi",
        }
    }

    /// CSS sınıfı.
    pub fn css(self) -> &'static str {
        match self {
            Self::Common => "yaygin",
            Self::Rare => "nadir",
            Self::Epic => "destansi",
            Self::Legendary => "efsanevi",
        }
    }

    pub fn colour(self) -> [u8; 3] {
        match self {
            Self::Common => [149, 165, 166],
            Self::Rare => [52, 152, 219],
            Self::Epic => [155, 89, 182],
            Self::Legendary => [241, 196, 15],
        }
    }
}

/// Yüzde (tam sayı; 0 olmayan çok küçük oranlar "<1").
pub fn percent(count: i64, members: u64) -> String {
    if members == 0 || count <= 0 {
        return "0".to_owned();
    }
    let p = (count as f64 * 100.0 / members as f64).min(100.0);
    if p < 1.0 { "<1".to_owned() } else { format!("{}", p.round() as u64) }
}

const RATE_TTL_SECS: u64 = 86_400;

/// Kademe anahtarı → onu kazanan üye sayısı. Günde bir hesaplanıp Redis'te tutulur (sayfalar ve duyuru kullanır).
pub async fn unlock_counts(db: &PgPool, redis: &ConnectionManager, guild_id: GuildId) -> HashMap<String, i64> {
    let key = format!("ach:oran2:{guild_id}");
    let mut conn = redis.clone();
    let cached: Option<String> = redis::cmd("GET").arg(&key).query_async(&mut conn).await.ok().flatten();
    if let Some(counts) = cached.and_then(|raw| serde_json::from_str(&raw).ok()) {
        return counts;
    }
    let Ok(id) = snowflake(guild_id.get()) else { return HashMap::new() };
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT key, COUNT(*) FROM member_achievements WHERE guild_id = $1 GROUP BY key").bind(id).fetch_all(db).await.unwrap_or_default();
    let counts: HashMap<String, i64> = rows.into_iter().collect();
    if let Ok(raw) = serde_json::to_string(&counts) {
        let _: redis::RedisResult<()> = redis::cmd("SET").arg(&key).arg(raw).arg("EX").arg(RATE_TTL_SECS).query_async(&mut conn).await;
    }
    counts
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AchievementSettings {
    pub enabled: bool,
    /// Kazanılan başarım duyurulur.
    pub announce: bool,
    /// Duyuru kanalı; boşsa başarımın kazanıldığı kanal.
    pub channel: Option<u64>,
    /// Duyuru özelden (DM) gönderilir; DM kapalıysa yedek kanala.
    pub dm: bool,
    /// Asıl yere gönderilemezse (DM kapalı, seste kazanıldı, kanal yok) buraya.
    pub fallback_channel: Option<u64>,
    /// Sunucunun duyuru metni (boşsa `DEFAULT_MESSAGE`).
    pub message: Option<String>,
    /// Kademenin %75'ine gelince "az kaldı" duyurusu.
    pub near_notice: bool,
    /// `/basarimlar/{sunucu}` sayfası giriş yapmadan görülebilir.
    pub public_page: bool,
    /// Kapatılmış hazır başarımların kimlikleri.
    pub disabled_defaults: Vec<String>,
    /// Hazır başarımların panelden değiştirilmiş rozetleri (kimlik → rozet). Özel başarımın rozeti kendi tanımında.
    pub badges: HashMap<String, Badge>,
    pub custom: Vec<Definition>,
}

impl Default for AchievementSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            announce: true,
            channel: None,
            dm: false,
            fallback_channel: None,
            message: None,
            near_notice: false,
            public_page: false,
            disabled_defaults: Vec::new(),
            badges: HashMap::new(),
            custom: Vec::new(),
        }
    }
}

impl PluginConfig for AchievementSettings {
    const KEY: &'static str = "achievements";
}

impl AchievementSettings {
    /// Açık hazır başarımlar + sunucunun kendi başarımları.
    pub fn definitions(&self) -> Vec<Definition> {
        DEFAULTS
            .iter()
            .filter(|(key, ..)| !self.disabled_defaults.iter().any(|d| d == key))
            .map(|(key, name, kind, thresholds)| {
                let mut definition = default_definition(key, name, *kind, thresholds);
                if let Some(badge) = self.badges.get(*key) {
                    definition.badge = badge.clone();
                }
                definition
            })
            .chain(self.custom.iter().cloned())
            .collect()
    }
}

/// Sayaç `old` → `new` olunca eşiği geçilen kademeler (son tarihi geçmiş olanlar hariç).
pub fn crossed(definitions: &[Definition], kind: Kind, old: u64, new: u64, now: i64) -> Vec<(&Definition, Step)> {
    definitions
        .iter()
        .filter(|d| d.kind == kind && d.open(now))
        .flat_map(|d| d.steps().into_iter().filter(|s| s.threshold > old && s.threshold <= new).map(move |s| (d, s)))
        .collect()
}

/// Sayaç `old` → `new` olunca %75'i geçilen (ama henüz kazanılmamış) kademeler.
pub fn near(definitions: &[Definition], kind: Kind, old: u64, new: u64, now: i64) -> Vec<(&Definition, Step)> {
    let mark = |t: u64| t.saturating_mul(3).div_ceil(4);
    definitions
        .iter()
        .filter(|d| d.kind == kind && d.open(now))
        .flat_map(|d| {
            d.steps()
                .into_iter()
                .filter(|s| s.threshold >= NEAR_MIN_THRESHOLD && old < mark(s.threshold) && mark(s.threshold) <= new && new < s.threshold)
                .map(move |s| (d, s))
        })
        .collect()
}

/// Duyuru metni: `{kullanıcı}`, `{isim}`, `{başarım}`, `{eşik}`, `{tür}`, `{sayaç}`, `{ödül}`.
/// `who`: (etiket, görünen ad).
pub fn render_message(template: &str, who: (&str, &str), title: &str, step: &Step, kind: Kind, count: u64, rewards: &[String]) -> String {
    let reward = if rewards.is_empty() { String::new() } else { rewards.join(", ") };
    let mut text = template
        .replace("{kullanıcı}", who.0)
        .replace("{isim}", who.1)
        .replace("{başarım}", title)
        .replace("{eşik}", &step.threshold.to_string())
        .replace("{tür}", kind.label())
        .replace("{sayaç}", &count.to_string())
        .replace("{ödül}", &reward);
    if !rewards.is_empty() && !template.contains("{ödül}") {
        text.push_str(&format!(" Ödül: {reward}"));
    }
    text
}

fn counter_key(guild_id: GuildId, user: UserId) -> String {
    format!("ach:{guild_id}:{user}")
}

/// Başarım kontrolleri için gereken bağımlılıklar.
pub struct AchievementContext<'a> {
    pub ctx: &'a serenity::Context,
    pub db: &'a PgPool,
    pub redis: &'a ConnectionManager,
    pub settings: &'a crate::settings::PluginSettings,
    pub leveling: &'a crate::leveling::Leveling,
    /// Panelin internetten erişilen (https) adresi; duyurudaki "Başarımlarını gör" butonları için.
    pub public_url: Option<String>,
}

/// Sayacı artırır; bir eşik geçildiyse başarımı kazandırır. `channel`: olayın olduğu kanal (duyuru için).
pub async fn bump(ctx: &serenity::Context, data: &Data, guild_id: GuildId, user: &User, kind: Kind, amount: u64, channel: Option<ChannelId>) {
    let actx = AchievementContext {
        ctx,
        db: &data.db,
        redis: &data.redis,
        settings: &data.settings,
        leveling: &data.leveling,
        public_url: data.public_url.public(),
    };
    let unlocked = bump_with(actx, guild_id, user, kind, amount, channel).await;
    for title in unlocked {
        let facts = crate::automations::Facts {
            trigger: crate::automations::Trigger::AchievementUnlocked,
            channel: channel.map(ChannelId::get),
            content: &title,
            ..crate::automations::Facts::default()
        };
        crate::automations::run(ctx, data, crate::automations::Event::new(guild_id, user, facts)).await;
    }
}

/// Arka plan görevleri veya kısmi durumlar için `Data` referansı olmadan başarım sayacını artıran yardımcı.
pub async fn bump_with(
    actx: AchievementContext<'_>,
    guild_id: GuildId,
    user: &User,
    kind: Kind,
    amount: u64,
    channel: Option<ChannelId>,
) -> Vec<String> {
    let mut unlocked = Vec::new();
    if user.bot || amount == 0 {
        return unlocked;
    }
    let settings: Arc<AchievementSettings> = match actx.settings.get(actx.db, guild_id).await {
        Ok(settings) => settings,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Başarım ayarları okunamadı");
            return unlocked;
        }
    };
    if !settings.enabled {
        return unlocked;
    }
    let mut conn = actx.redis.clone();
    let new: redis::RedisResult<i64> = redis::cmd("HINCRBY")
        .arg(counter_key(guild_id, user.id))
        .arg(kind.code())
        .arg(amount)
        .query_async(&mut conn)
        .await;
    let new = match new {
        Ok(new) => u64::try_from(new).unwrap_or(0),
        Err(e) => {
            debug!(error = %e, "Başarım sayacı güncellenemedi");
            return unlocked;
        }
    };
    let old = new.saturating_sub(amount);
    let now = serenity::Timestamp::now().unix_timestamp();
    let definitions = settings.definitions();
    let mut failed = false;
    for (definition, step) in crossed(&definitions, kind, old, new, now) {
        match unlock_with(&actx, guild_id, user, definition, &step, &settings, channel).await {
            Ok(true) => unlocked.push(definition.title(&step)),
            Ok(false) => {}
            Err(e) => {
                warn!(guild = %guild_id, user = %user.id, key = definition.key, error = ?e, "Başarım kaydedilemedi; üyenin sonraki olayında yeniden denenecek");
                failed = true;
            }
        }
    }
    if failed {
        // Eşik bir kez geçilir: sayaç geri alınmazsa başarım sonsuza dek kaybolurdu. Verilmiş olanlar ikinci kez verilmez.
        let undone: redis::RedisResult<()> = redis::cmd("HINCRBY").arg(counter_key(guild_id, user.id)).arg(kind.code()).arg(-new.saturating_sub(old).cast_signed()).query_async(&mut conn).await;
        if let Err(e) = undone {
            warn!(guild = %guild_id, user = %user.id, error = %e, "Başarım sayacı geri alınamadı");
        }
    }
    if settings.near_notice && settings.announce {
        for (definition, step) in near(&definitions, kind, old, new, now) {
            let text = render_message(NEAR_MESSAGE, (&user.id.mention().to_string(), &user.name), &definition.title(&step), &step, kind, new, &[]);
            deliver(&actx, user, &settings, channel, text, None).await;
        }
    }
    unlocked
}

async fn unlock_with(
    actx: &AchievementContext<'_>,
    guild_id: GuildId,
    user: &User,
    definition: &Definition,
    step: &Step,
    settings: &AchievementSettings,
    channel: Option<ChannelId>,
) -> anyhow::Result<bool> {
    let Some(mut rewards) = record(actx.db, actx.redis, actx.leveling, guild_id, user.id, definition, step).await? else {
        return Ok(false);
    };
    if definition.is_last(step) {
        rewards.extend(role_rewards(actx, guild_id, user.id, definition).await);
    }
    if settings.announce {
        let template = definition.message.as_deref().or(settings.message.as_deref()).filter(|t| !t.trim().is_empty()).unwrap_or(DEFAULT_MESSAGE);
        let name = user.global_name.clone().unwrap_or_else(|| user.name.clone());
        let text = render_message(template, (&user.id.mention().to_string(), &name), &definition.title(step), step, definition.kind, step.threshold, &rewards);
        let extra = Extra { image: unlock_card(actx, guild_id, &name, definition, step).await, buttons: buttons(actx, guild_id, user.id, settings) };
        deliver(actx, user, settings, channel, text, Some(&extra)).await;
    }
    Ok(true)
}

/// Başarımı kaydeder, son kademedeyse para ve XP ödülünü verir; duyuruda gösterilecek açıklamaları döner. Tek işlem: ödül
/// verilemezse başarım da kazanılmış sayılmaz. Üyede zaten varsa (sayaç sıfırlanıp yeniden geçildi) `None`.
async fn record(
    db: &PgPool,
    redis: &ConnectionManager,
    leveling: &crate::leveling::Leveling,
    guild_id: GuildId,
    user: UserId,
    definition: &Definition,
    step: &Step,
) -> anyhow::Result<Option<Vec<String>>> {
    let mut tx = db.begin().await?;
    let inserted = sqlx::query("INSERT INTO member_achievements (guild_id, user_id, key) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user.get())?)
        .bind(definition.step_key(step.index))
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if inserted == 0 {
        return Ok(None);
    }
    let mut rewards = Vec::new();
    if definition.is_last(step) {
        if definition.reward_money > 0 {
            crate::economy::add(&mut *tx, guild_id, user, i64::from(definition.reward_money)).await?;
            rewards.push(format!("+{} para", definition.reward_money));
        }
        // XP Redis'te ve geri alınmaz: en sonda.
        if definition.reward_xp > 0 {
            leveling.add_xp(db, redis, guild_id, user, i64::from(definition.reward_xp)).await?;
            rewards.push(format!("+{} XP", definition.reward_xp));
        }
    }
    tx.commit().await?;
    Ok(Some(rewards))
}

/// Rol ödüllerini verir; duyuruda gösterilecek açıklamaları döner.
async fn role_rewards(actx: &AchievementContext<'_>, guild_id: GuildId, user: UserId, definition: &Definition) -> Vec<String> {
    let mut rewards = Vec::new();
    let usable = |role_id: RoleId| {
        let role = actx.ctx.cache.guild(guild_id).and_then(|g| g.roles.get(&role_id).cloned());
        // Yetkili roller ödül olarak verilmez / alınmaz.
        role.is_some_and(|role| reaction_roles::check_role(actx.ctx, guild_id, &role).is_ok())
    };
    if let Some(role_id) = definition.reward_role.filter(|id| *id != 0).map(RoleId::new).filter(|r| usable(*r)) {
        if crate::members::reward_role(&actx.ctx.http, actx.db, guild_id, user, role_id, "Başarım ödülü").await {
            rewards.push(role_id.mention().to_string());
        }
    }
    if let Some(role_id) = definition.remove_role.filter(|id| *id != 0).map(RoleId::new).filter(|r| usable(*r)) {
        if crate::members::take_role(&actx.ctx.http, actx.db, guild_id, user, role_id, "Başarım ödülü (rol alındı)").await {
            rewards.push(format!("{} kaldırıldı", role_id.mention()));
        }
    }
    rewards
}

/// Kazanma duyurusunun resmi ve butonları.
struct Extra {
    image: Option<Vec<u8>>,
    buttons: Option<CreateActionRow>,
}

/// Kazanma kartı: rozet, başarım adı, koşul, nadirlik (oranlar günlük önbellekten).
async fn unlock_card(actx: &AchievementContext<'_>, guild_id: GuildId, name: &str, definition: &Definition, step: &Step) -> Option<Vec<u8>> {
    let members = actx.ctx.cache.guild(guild_id).map_or(0, |g| g.member_count);
    let counts = unlock_counts(actx.db, actx.redis, guild_id).await;
    // Önbellek bu kazanımı henüz saymıyor olabilir: en az 1.
    let count = counts.get(&definition.step_key(step.index)).copied().unwrap_or(0).max(1);
    let rarity = Rarity::of(count, members);
    let picture = match definition.badge.image.as_str() {
        "" => None,
        url => crate::cards::fetch_image_cached(url).await,
    };
    let card = crate::cards::AchievementCard {
        badge: badge_look(definition, step.index),
        picture,
        who: format!("GG {name}"),
        title: definition.title(step),
        detail: format!("{} {}", step.threshold, definition.kind.label()),
        rarity: (rarity.name().to_owned(), rarity.colour()),
        share: format!("Üyelerin %{}'i kazandı", percent(count, members)),
    };
    let _permit = crate::cards::RENDER_SEMAPHORE.acquire().await.ok();
    match tokio::task::spawn_blocking(move || crate::cards::render_achievement(&card)).await {
        Ok(Ok(png)) => Some(png),
        Ok(Err(e)) => {
            debug!(error = ?e, "Başarım kartı çizilemedi");
            None
        }
        Err(_) => None,
    }
}

/// "Başarımlarını gör" / "Başarım listesi": sayfa herkese açıksa ve panelin https adresi varsa.
fn buttons(actx: &AchievementContext<'_>, guild_id: GuildId, user: UserId, settings: &AchievementSettings) -> Option<CreateActionRow> {
    let base = actx.public_url.as_deref().filter(|_| settings.public_page)?.trim_end_matches('/');
    Some(CreateActionRow::Buttons(vec![
        CreateButton::new_link(format!("{base}/basarimlar/{guild_id}/{user}")).label("Başarımlarını gör").emoji('🏅'),
        CreateButton::new_link(format!("{base}/basarimlar/{guild_id}")).label("Başarım listesi"),
    ]))
}

/// Duyuruyu ayarlanan yere, olmazsa yedek kanala gönderir.
async fn deliver(actx: &AchievementContext<'_>, user: &User, settings: &AchievementSettings, channel: Option<ChannelId>, text: String, extra: Option<&Extra>) {
    let message = || {
        let mut message = CreateMessage::new().content(text.clone()).allowed_mentions(CreateAllowedMentions::new().users(vec![user.id]));
        if let Some(png) = extra.and_then(|e| e.image.clone()) {
            message = message.add_file(CreateAttachment::bytes(png, "basarim.jpg"));
        }
        if let Some(row) = extra.and_then(|e| e.buttons.clone()) {
            message = message.components(vec![row]);
        }
        message
    };
    let fallback = settings.fallback_channel.filter(|id| *id != 0).map(ChannelId::new);
    let primary = if settings.dm {
        if user.direct_message(actx.ctx, message()).await.is_ok() {
            return;
        }
        None
    } else {
        settings.channel.filter(|id| *id != 0).map(ChannelId::new).or(channel)
    };
    for target in [primary, fallback.filter(|f| Some(*f) != primary)].into_iter().flatten() {
        match target.send_message(&actx.ctx.http, message()).await {
            Ok(_) => return,
            Err(e) => debug!(channel = %target, error = %e, "Başarım duyurusu gönderilemedi"),
        }
    }
}

/// Üyenin sayaçları ve kazandığı başarım (kademe) anahtarları.
pub async fn progress(data: &Data, guild_id: GuildId, user: UserId) -> anyhow::Result<(HashMap<Kind, u64>, Vec<String>)> {
    progress_with(&data.db, &data.redis, guild_id, user).await
}

pub async fn progress_with(db: &PgPool, redis: &ConnectionManager, guild_id: GuildId, user: UserId) -> anyhow::Result<(HashMap<Kind, u64>, Vec<String>)> {
    let mut conn = redis.clone();
    let raw: HashMap<String, i64> = redis::cmd("HGETALL").arg(counter_key(guild_id, user)).query_async(&mut conn).await?;
    let counters = raw
        .into_iter()
        .filter_map(|(code, value)| Some((Kind::from_code(&code)?, u64::try_from(value).unwrap_or(0))))
        .collect();
    let unlocked: Vec<String> = sqlx::query_scalar("SELECT key FROM member_achievements WHERE guild_id = $1 AND user_id = $2")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user.get())?)
        .fetch_all(db)
        .await?;
    Ok((counters, unlocked))
}

/// Sunucudaki bütün sayaç anahtarları (SCAN; KEYS gibi Redis'i kilitlemez).
async fn counter_keys(redis: &ConnectionManager, guild_id: GuildId) -> anyhow::Result<Vec<String>> {
    let mut conn = redis.clone();
    let mut cursor: u64 = 0;
    let mut keys = Vec::new();
    loop {
        let (next, batch): (u64, Vec<String>) =
            redis::cmd("SCAN").arg(cursor).arg("MATCH").arg(format!("ach:{guild_id}:*")).arg("COUNT").arg(500).query_async(&mut conn).await?;
        keys.extend(batch);
        if next == 0 {
            return Ok(keys);
        }
        cursor = next;
    }
}

/// Neyin sıfırlanacağı.
pub enum Reset<'a> {
    /// Herkesin bütün başarımları ve sayaçları.
    All,
    /// Bir üyenin bütün başarımları ve sayaçları.
    Member(UserId),
    /// Bir başarımın kayıtları (bütün kademeleri) ve o türün sayacı (herkes için).
    Achievement(&'a Definition),
}

/// Sıfırlar; silinen kazanım kaydı sayısını döner.
pub async fn reset(db: &PgPool, redis: &ConnectionManager, guild_id: GuildId, what: Reset<'_>) -> anyhow::Result<u64> {
    let guild = snowflake(guild_id.get())?;
    let mut conn = redis.clone();
    let deleted = match what {
        Reset::All => {
            for chunk in counter_keys(redis, guild_id).await?.chunks(500) {
                let _: () = redis::cmd("DEL").arg(chunk).query_async(&mut conn).await?;
            }
            sqlx::query("DELETE FROM member_achievements WHERE guild_id = $1").bind(guild).execute(db).await?.rows_affected()
        }
        Reset::Member(user) => {
            let _: () = redis::cmd("DEL").arg(counter_key(guild_id, user)).query_async(&mut conn).await?;
            sqlx::query("DELETE FROM member_achievements WHERE guild_id = $1 AND user_id = $2")
                .bind(guild)
                .bind(snowflake(user.get())?)
                .execute(db)
                .await?
                .rows_affected()
        }
        Reset::Achievement(definition) => {
            for key in counter_keys(redis, guild_id).await? {
                let _: () = redis::cmd("HDEL").arg(&key).arg(definition.kind.code()).query_async(&mut conn).await?;
            }
            sqlx::query("DELETE FROM member_achievements WHERE guild_id = $1 AND (key = $2 OR key LIKE $3)")
                .bind(guild)
                .bind(&definition.key)
                .bind(format!("{}:%", definition.key))
                .execute(db)
                .await?
                .rows_affected()
        }
    };
    Ok(deleted)
}

/// "Geçmiş etkinliği say": sayacı zaten eşiği geçmiş üyelere kademeleri sessizce (duyurusuz, ödülsüz) yazar.
pub async fn backfill(db: &PgPool, redis: &ConnectionManager, guild_id: GuildId, definition: &Definition) -> anyhow::Result<u64> {
    let mut conn = redis.clone();
    let guild = snowflake(guild_id.get())?;
    let mut written = 0;
    for key in counter_keys(redis, guild_id).await? {
        let Some(user) = key.rsplit(':').next().and_then(|u| u.parse::<u64>().ok()) else { continue };
        let count: Option<i64> = redis::cmd("HGET").arg(&key).arg(definition.kind.code()).query_async(&mut conn).await?;
        let count = count.and_then(|c| u64::try_from(c).ok()).unwrap_or(0);
        for step in definition.steps().iter().filter(|s| s.threshold <= count) {
            written += sqlx::query("INSERT INTO member_achievements (guild_id, user_id, key) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(guild)
                .bind(snowflake(user)?)
                .bind(definition.step_key(step.index))
                .execute(db)
                .await?
                .rows_affected();
        }
    }
    Ok(written)
}

/// Ses kanalına giriş/çıkışı izler.
/// Ses dakikaları ve ses XP'si `analytics::spawn_voice_tracker` tarafından periyodik sayılır.
pub async fn on_voice(_ctx: &serenity::Context, _data: &Data, _new: &VoiceState) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: Vec<(&Definition, Step)>) -> Vec<String> {
        list.into_iter().map(|(d, s)| d.step_key(s.index)).collect()
    }

    /// `cargo test live_unpaid_achievement -- --ignored` (`DATABASE_URL` ve `REDIS_URL`; önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı ve Redis gerekir"]
    async fn live_unpaid_achievement_is_not_unlocked() -> anyhow::Result<()> {
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let leveling = crate::leveling::Leveling::new();
        let (guild, user) = (GuildId::new(9303), UserId::new(91));
        let definition = Definition { key: "deneme".into(), threshold: 1, reward_money: 50, reward_xp: 20, ..Definition::default() };
        let steps = definition.steps();
        let step = steps.first().ok_or_else(|| anyhow::anyhow!("kademe yok"))?;
        let try_record = || record(&db, &redis, &leveling, guild, user, &definition, step);
        let clean = || async {
            sqlx::query("DELETE FROM member_achievements WHERE guild_id = 9303").execute(&db).await?;
            sqlx::query("DELETE FROM economy_accounts WHERE guild_id = 9303").execute(&db).await?;
            leveling.reset_member(&db, &redis, guild, user).await
        };
        clean().await?;
        // Cüzdan taşar: para verilemez.
        crate::economy::add(&db, guild, user, i64::MAX).await?;
        assert!(try_record().await.is_err());
        sqlx::query("UPDATE economy_accounts SET wallet = 0 WHERE guild_id = 9303").execute(&db).await?;
        // Sonraki denemede ikisi de verilir, üçüncüde hiçbiri.
        assert_eq!(try_record().await?, Some(vec!["+50 para".to_owned(), "+20 XP".to_owned()]));
        assert_eq!(try_record().await?, None);
        assert_eq!(crate::economy::account(&db, guild, user).await?.wallet, 50);
        clean().await
    }

    #[test]
    fn thresholds_are_crossed_once() {
        let definitions = AchievementSettings::default().definitions();
        assert_eq!(keys(crossed(&definitions, Kind::Messages, 99, 100, 0)), vec!["msg_100"]);
        assert!(crossed(&definitions, Kind::Messages, 100, 101, 0).is_empty());
        assert!(crossed(&definitions, Kind::Reactions, 99, 100, 0).iter().all(|(d, _)| d.kind == Kind::Reactions));
        // Seste tek seferde birden fazla eşik geçilebilir.
        assert_eq!(keys(crossed(&definitions, Kind::Voice, 10, 200, 0)), vec!["voice_20", "voice_20:1"]);
        assert_eq!(keys(crossed(&definitions, Kind::Messages, 9_999, 10_000, 0)), vec!["msg_100:2"]);
    }

    #[test]
    fn defaults_are_medal_tiers() -> anyhow::Result<()> {
        let definitions = AchievementSettings::default().definitions();
        let chat = definitions.iter().find(|d| d.key == "msg_100").ok_or_else(|| anyhow::anyhow!("msg_100 yok"))?;
        let steps = chat.steps();
        assert_eq!(steps.len(), 4);
        assert!(chat.medals());
        assert_eq!(chat.title(&steps[0]), "Geveze — Bronz");
        assert_eq!(chat.title(&steps[3]), "Geveze — Elmas");
        assert!(tiers_valid(chat.threshold, &chat.tiers));
        // Tek kademeli hazır başarımda kademe adı yok.
        let cake = definitions.iter().find(|d| d.key == "bday_1").map(|d| d.title(&d.steps()[0]));
        assert_eq!(cake.as_deref(), Some("Pastayı Kim Getirdi"));
        assert!(definitions.iter().all(|d| tiers_valid(d.threshold, &d.tiers)));
        Ok(())
    }

    #[test]
    fn rarity_follows_member_share() {
        assert_eq!(Rarity::of(60, 100), Rarity::Common);
        assert_eq!(Rarity::of(50, 100), Rarity::Common);
        assert_eq!(Rarity::of(49, 100), Rarity::Rare);
        assert_eq!(Rarity::of(10, 100), Rarity::Rare);
        assert_eq!(Rarity::of(9, 100), Rarity::Epic);
        assert_eq!(Rarity::of(1, 100), Rarity::Epic);
        assert_eq!(Rarity::of(1, 1000), Rarity::Legendary);
        assert_eq!(Rarity::of(0, 100), Rarity::Legendary);
        assert_eq!(Rarity::of(5, 0), Rarity::Legendary);
        assert_eq!(percent(0, 100), "0");
        assert_eq!(percent(1, 1000), "<1");
        assert_eq!(percent(25, 100), "25");
        assert_eq!(percent(5, 0), "0");
    }

    #[test]
    fn badges_use_medal_colour_per_tier_and_custom_look_when_set() {
        let definitions = AchievementSettings::default().definitions();
        let chat = definitions.iter().find(|d| d.key == "msg_100").cloned().unwrap_or_default();
        assert_eq!(badge_look(&chat, 0), ("daire".to_owned(), MEDAL_COLOURS[0], "G".to_owned()));
        assert_eq!(badge_look(&chat, 3).1, MEDAL_COLOURS[3]);
        let single = Definition { key: "x".into(), name: "Ödül".into(), kind: Kind::Voice, threshold: 1, ..Definition::default() };
        assert_eq!(badge_look(&single, 0), ("altigen".to_owned(), kind_colour(Kind::Voice), "Ö".to_owned()));
        let custom = Definition { badge: Badge { shape: "kalkan".into(), colour: "#112233".into(), label: "AB".into(), image: String::new() }, ..single };
        assert_eq!(badge_look(&custom, 0), ("kalkan".to_owned(), [0x11, 0x22, 0x33], "AB".to_owned()));
        // Kademeli başarımda özel rozet olsa da renk kademenin rengi.
        let tiered = Definition { tiers: vec![Tier { name: "İki".into(), threshold: 5 }], ..custom };
        assert_eq!(badge_look(&tiered, 1), ("kalkan".to_owned(), MEDAL_COLOURS[1], "AB".to_owned()));
        // Hazır başarımın panelden değişen rozeti uygulanır.
        let mut settings = AchievementSettings::default();
        settings.badges.insert("msg_100".into(), Badge { image: "https://ornek.com/a.png".into(), ..default_badge(Kind::Messages) });
        let chat = settings.definitions().into_iter().find(|d| d.key == "msg_100").unwrap_or_default();
        assert_eq!(chat.badge.image, "https://ornek.com/a.png");
        assert_eq!(badge_look(&chat, 2).1, MEDAL_COLOURS[2]);
    }

    #[test]
    fn tiers_unlock_step_by_step_and_respect_deadline() {
        let tiered = Definition {
            key: "c1".into(),
            name: "Bronz".into(),
            kind: Kind::Giveaways,
            threshold: 1,
            tiers: vec![Tier { name: "Gümüş".into(), threshold: 5 }, Tier { name: "Altın".into(), threshold: 10 }],
            deadline: Some(1_000),
            ..Definition::default()
        };
        let list = vec![tiered.clone()];
        assert_eq!(keys(crossed(&list, Kind::Giveaways, 0, 5, 0)), vec!["c1", "c1:1"]);
        assert_eq!(keys(crossed(&list, Kind::Giveaways, 9, 10, 0)), vec!["c1:2"]);
        assert!(crossed(&list, Kind::Giveaways, 9, 10, 1_001).is_empty());
        let steps = tiered.steps();
        assert!(tiered.is_last(&steps[2]) && !tiered.is_last(&steps[0]));
        assert_eq!(tiered.title(&steps[1]), "Bronz — Gümüş");
        assert!(tiers_valid(1, &tiered.tiers));
        assert!(!tiers_valid(5, &tiered.tiers));
    }

    #[test]
    fn near_fires_once_at_three_quarters() {
        let definitions = AchievementSettings::default().definitions();
        assert_eq!(keys(near(&definitions, Kind::Messages, 74, 75, 0)), vec!["msg_100"]);
        assert!(near(&definitions, Kind::Messages, 75, 76, 0).is_empty());
        // Küçük eşiklerde uyarı yok.
        assert!(near(&definitions, Kind::Boosts, 0, 1, 0).is_empty());
    }

    #[test]
    fn messages_fill_variables_and_append_rewards() {
        let step = Step { index: 0, name: "A".into(), threshold: 10 };
        let text = render_message(DEFAULT_MESSAGE, ("<@1>", "Ali"), "A", &step, Kind::Purchases, 10, &["+5 XP".to_owned()]);
        assert_eq!(text, "🏅 <@1> **A** başarımını kazandı! (10 mağazadan alınan ürün) Ödül: +5 XP");
        let text = render_message("{isim}: {başarım} ({ödül})", ("<@1>", "Ali"), "A", &step, Kind::Purchases, 10, &["+5 XP".to_owned()]);
        assert_eq!(text, "Ali: A (+5 XP)");
    }

    #[test]
    fn defaults_have_unique_keys_and_can_be_disabled() {
        let mut keys: Vec<&str> = DEFAULTS.iter().map(|(key, ..)| *key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), DEFAULTS.len());
        assert!(DEFAULTS.iter().all(|(key, ..)| !key.contains(':')));

        let custom = Definition { key: "c1".to_owned(), name: "Özel".to_owned(), kind: Kind::Threads, threshold: 2, reward_xp: 50, ..Definition::default() };
        let settings = AchievementSettings { disabled_defaults: vec!["msg_100".to_owned()], custom: vec![custom], ..AchievementSettings::default() };
        let definitions = settings.definitions();
        assert_eq!(definitions.len(), DEFAULTS.len());
        assert!(!definitions.iter().any(|d| d.key == "msg_100"));
        assert!(definitions.iter().any(|d| d.key == "c1" && d.reward_xp == 50));
    }

    #[test]
    fn kinds_round_trip_and_old_records_load() -> anyhow::Result<()> {
        for (kind, code, _) in Kind::ALL {
            assert_eq!(Kind::from_code(code), Some(kind));
            assert_eq!(kind.code(), code);
        }
        let settings: AchievementSettings = serde_json::from_str("{\"enabled\":true,\"custom\":[{\"key\":\"a\",\"name\":\"A\",\"kind\":\"voice\",\"threshold\":5}]}")?;
        assert!(settings.enabled && settings.announce && !settings.dm);
        assert_eq!(settings.custom[0].reward_xp, 0);
        assert!(settings.custom[0].tiers.is_empty());
        assert_eq!(settings.custom[0].badge, Badge::default());
        Ok(())
    }
}
