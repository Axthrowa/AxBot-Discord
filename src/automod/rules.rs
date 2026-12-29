//! Otomatik moderasyon kuralları: kural başına eylem, eşikler, muaf roller, kısıtlı kanallar ve
//! denetim kaydı seçenekleri. Ayarlar `PluginSettings` deposunda tek kayıt olarak durur.
//!
//! Buradaki denetimler senkron ve I/O'suzdur (tekrarlanan yazı sayacı hariç; o Redis'te).

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::config::AutoModSettings;
use crate::settings::PluginConfig;

/// Bir kural tetiklenince yapılacak iş.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    #[default]
    Off,
    Delete,
    Warn,
    DeleteWarn,
}

impl RuleAction {
    pub const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Off, "off", "Devre dışı"),
        (Self::Delete, "delete", "Mesajı sil"),
        (Self::Warn, "warn", "Üyeyi uyar"),
        (Self::DeleteWarn, "delete_warn", "Mesajı sil + üyeyi uyar"),
    ];

    pub fn code(self) -> &'static str {
        Self::ALL.iter().find(|(a, _, _)| *a == self).map_or("off", |(_, code, _)| code)
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, c, _)| *c == code).map(|(a, _, _)| *a)
    }

    pub fn deletes(self) -> bool {
        matches!(self, Self::Delete | Self::DeleteWarn)
    }

    pub fn warns(self) -> bool {
        matches!(self, Self::Warn | Self::DeleteWarn)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    BadWords,
    Repeated,
    Invites,
    Links,
    Caps,
    Emojis,
    Spoilers,
    Mentions,
    Zalgo,
    Spam,
    Phishing,
    FlaggedMedia,
    CrossChannel,
    Attachments,
    Regex,
    BlockedImages,
}

impl Rule {
    /// `(kural, form anahtarı, ad, açıklama)` — paneldeki sırayla.
    pub const ALL: [(Self, &'static str, &'static str, &'static str); 16] = [
        (
            Self::Phishing,
            "phishing",
            "Dolandırıcı bağlantılar",
            "Bilinen oltalama (sahte Nitro, Steam vb.) sitelerinin bağlantıları; alt alan adları dahil. Tetikleyen üye ayrıca süreli susturulur.",
        ),
        (
            Self::FlaggedMedia,
            "flagged_media",
            "İşaretli medya",
            "Discord'un içerik taramasının açık, şiddet ya da kendine zarar içerikli diye işaretlediği resim ve videolar. Yaş sınırlı kanallarda çalışmaz.",
        ),
        (Self::BadWords, "bad_words", "Yasaklı kelimeler", "Küfür ve hakaret listesi ile sunucunun eklediği kelimeler."),
        (Self::Repeated, "repeated", "Tekrarlanan yazı", "Aynı mesajın kısa sürede art arda gönderilmesi."),
        (Self::Invites, "invites", "Sunucu davetleri", "Başka Discord sunucularına davet bağlantıları."),
        (Self::Links, "links", "Harici bağlantılar", "İzin verilen alan adları dışındaki tüm bağlantılar."),
        (Self::Caps, "caps", "Aşırı büyük harf", "Mesajın büyük bölümü BÜYÜK HARFLE yazılmışsa."),
        (Self::Emojis, "emojis", "Aşırı emoji", "Tek mesajda çok fazla emoji."),
        (Self::Spoilers, "spoilers", "Aşırı spoiler", "Tek mesajda çok fazla ||spoiler||."),
        (Self::Mentions, "mentions", "Aşırı bahsetme", "Tek mesajda çok fazla @etiket."),
        (Self::Zalgo, "zalgo", "Zalgo", "Üst üste binmiş işaretlerle bozulmuş (z̷a̷l̷g̷o̷) yazı."),
        (Self::Spam, "spam", "Spam koruması", "Kısa sürede çok fazla mesaj."),
        (Self::CrossChannel, "cross_channel", "Kanallar arası spam", "Aynı mesajın kısa sürede birden çok kanala gönderilmesi (ele geçirilmiş hesapların tipik davranışı)."),
        (Self::Attachments, "attachments", "Aşırı ek", "Tek mesajda çok fazla dosya / resim."),
        (Self::Regex, "regex", "Özel kalıplar (regex)", "Aşağıya yazdığın düzenli ifadelerden biriyle eşleşen mesajlar."),
        (Self::BlockedImages, "blocked_images", "Kara listedeki resimler", "Yetkililerin sağ tık → \"Resmi kara listeye al\" ile işaretlediği resimlerin yeniden yüklenmesi."),
    ];

    /// Eski ayar tablosunda (`automod_settings`) açma/kapama anahtarı olan kurallar.
    pub fn is_legacy(self) -> bool {
        matches!(self, Self::BadWords | Self::Invites | Self::Links | Self::Spam)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleActions {
    pub bad_words: RuleAction,
    pub repeated: RuleAction,
    pub invites: RuleAction,
    pub links: RuleAction,
    pub caps: RuleAction,
    pub emojis: RuleAction,
    pub spoilers: RuleAction,
    pub mentions: RuleAction,
    pub zalgo: RuleAction,
    pub spam: RuleAction,
    pub phishing: RuleAction,
    pub flagged_media: RuleAction,
    pub cross_channel: RuleAction,
    pub attachments: RuleAction,
    pub regex: RuleAction,
    pub blocked_images: RuleAction,
}

impl RuleActions {
    pub fn get(&self, rule: Rule) -> RuleAction {
        match rule {
            Rule::BadWords => self.bad_words,
            Rule::Repeated => self.repeated,
            Rule::Invites => self.invites,
            Rule::Links => self.links,
            Rule::Caps => self.caps,
            Rule::Emojis => self.emojis,
            Rule::Spoilers => self.spoilers,
            Rule::Mentions => self.mentions,
            Rule::Zalgo => self.zalgo,
            Rule::Spam => self.spam,
            Rule::Phishing => self.phishing,
            Rule::FlaggedMedia => self.flagged_media,
            Rule::CrossChannel => self.cross_channel,
            Rule::Attachments => self.attachments,
            Rule::Regex => self.regex,
            Rule::BlockedImages => self.blocked_images,
        }
    }

    pub fn set(&mut self, rule: Rule, action: RuleAction) {
        let slot = match rule {
            Rule::BadWords => &mut self.bad_words,
            Rule::Repeated => &mut self.repeated,
            Rule::Invites => &mut self.invites,
            Rule::Links => &mut self.links,
            Rule::Caps => &mut self.caps,
            Rule::Emojis => &mut self.emojis,
            Rule::Spoilers => &mut self.spoilers,
            Rule::Mentions => &mut self.mentions,
            Rule::Zalgo => &mut self.zalgo,
            Rule::Spam => &mut self.spam,
            Rule::Phishing => &mut self.phishing,
            Rule::FlaggedMedia => &mut self.flagged_media,
            Rule::CrossChannel => &mut self.cross_channel,
            Rule::Attachments => &mut self.attachments,
            Rule::Regex => &mut self.regex,
            Rule::BlockedImages => &mut self.blocked_images,
        };
        *slot = action;
    }
}

/// Kısıtlı kanalda izin verilen tek içerik türü.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestrictKind {
    Commands,
    Images,
    Videos,
}

impl RestrictKind {
    pub const ALL: [(Self, &'static str, &'static str); 3] = [
        (Self::Commands, "commands", "Sadece komutlar"),
        (Self::Images, "images", "Sadece resimler"),
        (Self::Videos, "videos", "Sadece videolar"),
    ];

    pub fn code(self) -> &'static str {
        Self::ALL.iter().find(|(k, _, _)| *k == self).map_or("commands", |(_, code, _)| code)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restricted {
    pub channel: u64,
    pub kind: RestrictKind,
}

/// Denetim kaydına yazılabilen olaylar: `(anahtar, grup, ad)`.
pub const LOG_EVENTS: [(&str, &str, &str); 27] = [
    ("mod_mute", "Moderatör olayları", "Üye susturuldu"),
    ("mod_unmute", "Moderatör olayları", "Üyenin susturması kaldırıldı"),
    ("mod_ban", "Moderatör olayları", "Moderatör yasakladı / attı / uyardı"),
    ("mod_unban", "Moderatör olayları", "Moderatör yasağı kaldırdı"),
    ("message_edit", "Mesaj olayları", "Mesaj düzenlendi"),
    ("message_delete", "Mesaj olayları", "Mesaj silindi"),
    ("invite_posted", "Mesaj olayları", "Davet bağlantısı paylaşıldı"),
    ("invite_create", "Mesaj olayları", "Davet oluşturuldu / silindi"),
    ("nickname", "Üye olayları", "Takma ad değişti"),
    ("member_ban", "Üye olayları", "Üye yasaklandı"),
    ("member_join", "Üye olayları", "Üye sunucuya katıldı"),
    ("member_leave", "Üye olayları", "Üye sunucudan ayrıldı"),
    ("member_unban", "Üye olayları", "Üyenin yasağı kaldırıldı"),
    ("member_roles", "Rol olayları", "Üyenin rolleri değişti"),
    ("role_create", "Rol olayları", "Rol oluşturuldu"),
    ("role_update", "Rol olayları", "Rol güncellendi"),
    ("role_delete", "Rol olayları", "Rol silindi"),
    ("voice", "Ses olayları", "Sesli kanala katılma / ayrılma / geçiş"),
    ("voice_mod", "Ses olayları", "Yetkili sesini kapattı / sağırlaştırdı"),
    ("guild_update", "Sunucu olayları", "Sunucu düzenlendi"),
    ("emoji_update", "Sunucu olayları", "Emojiler güncellendi"),
    ("sticker_update", "Sunucu olayları", "Çıkartmalar güncellendi"),
    ("webhook_update", "Sunucu olayları", "Webhook eklendi / değişti / silindi"),
    ("channel_create", "Kanal olayları", "Kanal oluşturuldu / silindi"),
    ("channel_update", "Kanal olayları", "Kanal güncellendi"),
    ("thread_create", "Kanal olayları", "Alt başlık açıldı / silindi"),
    ("thread_update", "Kanal olayları", "Alt başlık güncellendi (ad, arşiv, kilit)"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogSettings {
    /// Kapatılmış olay anahtarları (yeni eklenen olaylar varsayılan olarak açık gelsin diye "kapalılar" tutulur).
    pub disabled: Vec<String>,
    /// Bu kanallardaki mesaj düzenleme/silme olayları yazılmaz.
    pub ignored_channels: Vec<u64>,
    /// Botların yaptığı işlemler yazılmaz.
    pub skip_bots: bool,
    /// Kayıtlarda profil resmi gösterilmez.
    pub hide_avatars: bool,
    /// Olay grubu anahtarı (`LOG_GROUPS`) → ayrı kayıt kanalı; olmayan grup genel olay kanalına gider.
    pub group_channels: std::collections::BTreeMap<String, u64>,
}

/// Ayrı kanala yönlendirilebilen olay grupları: (anahtar, `LOG_EVENTS`'teki grup adı).
/// Moderatör olayları burada yok: onlar moderasyon kayıt kanalına gider.
pub const LOG_GROUPS: [(&str, &str); 6] = [
    ("message", "Mesaj olayları"),
    ("member", "Üye olayları"),
    ("role", "Rol olayları"),
    ("voice", "Ses olayları"),
    ("server", "Sunucu olayları"),
    ("channel", "Kanal olayları"),
];

impl Default for LogSettings {
    fn default() -> Self {
        Self { disabled: Vec::new(), ignored_channels: Vec::new(), skip_bots: true, hide_avatars: false, group_channels: Default::default() }
    }
}

impl LogSettings {
    /// Olayın grubuna ayrı kanal seçildiyse o kanal.
    pub fn channel_for(&self, event: &str) -> Option<u64> {
        let group_name = LOG_EVENTS.iter().find(|(key, _, _)| *key == event).map(|(_, group, _)| *group)?;
        let group = LOG_GROUPS.iter().find(|(_, name)| *name == group_name).map(|(key, _)| *key)?;
        self.group_channels.get(group).copied().filter(|id| *id != 0)
    }

    pub fn logs(&self, event: &str) -> bool {
        !self.disabled.iter().any(|d| d == event)
    }

    pub fn ignores(&self, channel: u64) -> bool {
        self.ignored_channels.contains(&channel)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModSettings {
    pub actions: RuleActions,
    /// Büyük harf oranı (yüzde) ve en az harf sayısı.
    pub caps_percent: u8,
    pub caps_min_letters: u16,
    pub emoji_limit: u16,
    pub spoiler_limit: u16,
    pub mention_limit: u16,
    /// Aynı mesaj bir dakikada bu kadar kez gönderilirse "tekrarlanan yazı".
    pub repeat_limit: u16,
    /// Harici bağlantı kuralında izin verilen alan adları (alt alan adları dahil).
    pub allowed_domains: Vec<String>,
    /// Otomatik moderasyondan etkilenmeyen roller.
    pub exempt_roles: Vec<u64>,
    pub restricted: Vec<Restricted>,
    /// Kısıtlı kanalda mesaj silinince yazara özelden haber ver.
    pub restricted_dm: bool,
    /// Kısıtlı kanalda mesaj silinince kanalda kısa bir uyarı göster.
    pub restricted_reply: bool,
    pub log: LogSettings,
    /// Yasaklı kelime içeren takma adları değiştir.
    pub nick_filter: bool,
    /// Listede üste çıkmak için başa konan işaretleri (!, ., 0…) temizle.
    pub dehoist: bool,
    /// Ad tamamen temizlenirse ya da küfürlüyse verilecek takma ad.
    pub nick_replacement: String,
    /// `/mod karantina` ile verilen rol (kanalları görmemesi rolün izinleriyle ayarlanır).
    pub quarantine_role: Option<u64>,
    /// Sebep kısayolları (kısa ad, tam metin): moderasyon komutunda sebep yalnızca kısa adsa tam metin yazılır.
    pub reason_shortcuts: Vec<(String, String)>,
    /// Dolandırıcı bağlantı paylaşan üyenin susturulma süresi (dakika, 0 = susturma yok).
    pub phishing_timeout_mins: u32,
    /// Kendine zarar içerikli işaretli medyada üyeye destek kaynaklarını içeren nazik bir DM gönder.
    pub self_harm_dm: bool,
    /// Küfür kumbarası: küfür kuralına takılan üyenin cüzdanından kesilen para (0 = kapalı).
    pub swear_fine: u32,

    // --- G9
    /// Tuzak kanallar: buraya yazan (yetkili olmayan) üyeye `honeypot_action` uygulanır.
    pub honeypot_channels: Vec<u64>,
    pub honeypot_action: HoneypotAction,
    /// Ele geçirilmiş hesap kalkanı: müstehcen medya, kanallara yayılan aynı resimler ve dolandırıcı
    /// ekran görüntüsü paylaşımı anında silinir, üyeye `hijack_action` uygulanır.
    pub hijack_shield: bool,
    pub hijack_action: HoneypotAction,
    /// Aynı resimler bu kadar farklı kanala 2 dakika içinde gönderilirse ele geçirilmiş hesap sayılır.
    pub hijack_channels: u16,
    /// Aynı metin `cross_channel_limit` farklı kanala `cross_channel_secs` içinde gönderilirse ihlal.
    pub cross_channel_limit: u16,
    pub cross_channel_secs: u16,
    /// Tek mesajdaki en fazla ek sayısı.
    pub attachment_limit: u16,
    /// Özel süzgeç kalıpları (Rust regex; büyük/küçük harf duyarsız).
    pub regex_patterns: Vec<String>,
    /// Kelime içinde de aranan yasaklı parçalar ("kelime içi" liste; tam kelime listesi `automod_words`).
    pub substring_words: Vec<String>,
    /// Kara listedeki resimler.
    pub blocked_images: Vec<BlockedImage>,
    /// Önemi "yüksek" bildirimde etiketlenecek yetkili rolü.
    pub report_role: Option<u64>,
    /// Acil kilitte dokunulmayacak kanallar.
    pub lockdown_exempt: Vec<u64>,
}

/// Tuzak kanala yazana yapılacak iş.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoneypotAction {
    #[default]
    Kick,
    Ban,
    Quarantine,
    /// Yalnız mesajı sil ve kaydet.
    Delete,
}

impl HoneypotAction {
    pub const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Kick, "kick", "Sunucudan at"),
        (Self::Ban, "ban", "Yasakla (son 1 günün mesajları silinir)"),
        (Self::Quarantine, "quarantine", "Karantinaya al"),
        (Self::Delete, "delete", "Yalnız mesajı sil"),
    ];

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, c, _)| *c == code).map(|(a, _, _)| *a)
    }

    pub fn code(self) -> &'static str {
        Self::ALL.iter().find(|(a, _, _)| *a == self).map_or("kick", |(_, c, _)| c)
    }

    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|(a, ..)| *a == self).map_or("", |(_, _, label)| label)
    }
}

/// Kara listedeki bir resim: önce boyut + içerik türüyle elenir, yalnız eşleşmede indirilip özet karşılaştırılır.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedImage {
    pub size: u32,
    pub content_type: String,
    /// SHA-256 (onaltılık).
    pub hash: String,
    pub name: String,
}

pub const MAX_BLOCKED_IMAGES: usize = 100;
pub const MAX_REGEX_PATTERNS: usize = 20;

impl Default for ModSettings {
    fn default() -> Self {
        Self {
            actions: RuleActions::default(),
            caps_percent: 70,
            caps_min_letters: 10,
            emoji_limit: 6,
            spoiler_limit: 3,
            mention_limit: 5,
            repeat_limit: 3,
            allowed_domains: Vec::new(),
            exempt_roles: Vec::new(),
            restricted: Vec::new(),
            restricted_dm: false,
            restricted_reply: true,
            log: LogSettings::default(),
            nick_filter: false,
            dehoist: false,
            nick_replacement: "Üye".to_owned(),
            quarantine_role: None,
            reason_shortcuts: Vec::new(),
            phishing_timeout_mins: 60,
            self_harm_dm: false,
            swear_fine: 0,
            honeypot_channels: Vec::new(),
            honeypot_action: HoneypotAction::Kick,
            hijack_shield: true,
            // Karantina: yanlış alarmda üye geri alınabilir; yasak yöneticinin bilerek seçeceği seçenek.
            hijack_action: HoneypotAction::Quarantine,
            hijack_channels: 4,
            cross_channel_limit: 3,
            cross_channel_secs: 30,
            attachment_limit: 5,
            regex_patterns: Vec::new(),
            substring_words: Vec::new(),
            blocked_images: Vec::new(),
            report_role: None,
            lockdown_exempt: Vec::new(),
        }
    }
}

impl PluginConfig for ModSettings {
    const KEY: &'static str = "moderation";
}

impl ModSettings {
    /// Kuralın geçerli eylemi. Eski dört kuralın açık/kapalı anahtarı `automod_settings`
    /// tablosundadır (`/automod ayarla`); açıkken eylem seçilmemişse "mesajı sil" uygulanır.
    pub fn action(&self, rule: Rule, legacy: &AutoModSettings) -> RuleAction {
        let stored = self.actions.get(rule);
        let legacy_on = match rule {
            Rule::BadWords => legacy.filter_profanity,
            Rule::Invites => legacy.block_invites,
            Rule::Links => legacy.block_links,
            Rule::Spam => legacy.anti_spam,
            _ => return stored,
        };
        match (legacy_on, stored) {
            (false, _) => RuleAction::Off,
            (true, RuleAction::Off) => RuleAction::Delete,
            (true, action) => action,
        }
    }

    pub fn restriction(&self, channel: u64) -> Option<RestrictKind> {
        self.restricted.iter().find(|r| r.channel == channel).map(|r| r.kind)
    }
}

/// Açılışta bir kez derlenen kalıplar.
pub struct RulePatterns {
    custom_emoji: Regex,
    mention: Regex,
    link_host: Regex,
    image_link: Regex,
    video_link: Regex,
}

impl RulePatterns {
    pub fn new() -> Result<Self, regex::Error> {
        Ok(Self {
            custom_emoji: Regex::new(r"<a?:\w{2,32}:\d{15,21}>")?,
            mention: Regex::new(r"<@[!&]?\d{15,21}>|@everyone|@here")?,
            link_host: Regex::new(r"(?i)\b(?:https?://|www\.)([^\s/?#<>\\]+)")?,
            image_link: Regex::new(r"(?i)https?://\S+\.(?:png|jpe?g|gif|webp)(?:\?\S*)?(?:\s|$)|https?://(?:tenor\.com|giphy\.com|media\.giphy\.com|i\.imgur\.com)/\S+")?,
            video_link: Regex::new(
                r"(?i)https?://\S+\.(?:mp4|mov|webm|mkv)(?:\?\S*)?(?:\s|$)|https?://(?:www\.)?(?:youtube\.com/(?:watch|shorts)|youtu\.be/|clips\.twitch\.tv/|(?:www\.)?twitch\.tv/\S+/clip/|medal\.tv/|streamable\.com/)\S*",
            )?,
        })
    }

    /// Unicode ve sunucu emojilerinin toplam sayısı.
    pub fn count_emojis(&self, content: &str) -> usize {
        let custom = self.custom_emoji.find_iter(content).count();
        let stripped = self.custom_emoji.replace_all(content, "");
        custom + stripped.chars().filter(|c| is_emoji(*c)).count()
    }

    pub fn count_mentions(&self, content: &str) -> usize {
        self.mention.find_iter(content).count()
    }

    /// Metindeki bağlantıların alan adları (küçük harf; port, `www.` ve sondaki nokta atılmış). Baştaki `youtube.com@` gibi
    /// kullanıcı adı ve bağlantıya yapışan `)`, `||`, `**` işaretleri ad sayılmaz: tarayıcı da öyle açar.
    pub fn hosts<'a>(&'a self, content: &'a str) -> impl Iterator<Item = String> + 'a {
        self.link_host.captures_iter(content).map(|capture| {
            let host = capture.get(1).map_or("", |m| m.as_str()).to_lowercase();
            let host = host.rsplit('@').next().unwrap_or_default();
            let end = host.find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))).unwrap_or(host.len());
            host[..end].trim_start_matches("www.").trim_end_matches('.').to_owned()
        })
    }

    /// İzin verilmeyen bir bağlantı varsa `true`.
    pub fn has_blocked_link(&self, content: &str, allowed_domains: &[String]) -> bool {
        self.hosts(content).any(|host| !is_allowed(&host, allowed_domains))
    }

    pub fn has_image_link(&self, content: &str) -> bool {
        self.image_link.is_match(content)
    }

    pub fn has_video_link(&self, content: &str) -> bool {
        self.video_link.is_match(content)
    }
}

/// Alan adı izinli listede mi (alt alan adları dahil)?
pub fn is_allowed(host: &str, allowed_domains: &[String]) -> bool {
    allowed_domains.iter().any(|domain| host == domain || host.strip_suffix(domain.as_str()).is_some_and(|rest| rest.ends_with('.')))
}

/// Discord'un içerik taraması bayrakları (ek ve gömülü içeriklerin `flags` alanı).
pub mod scan {
    pub const EXPLICIT: u64 = 1 << 4;
    pub const GORE: u64 = 1 << 6;
    pub const SELF_HARM: u64 = 1 << 7;
    /// Bu kural için anlamlı bayraklar.
    pub const ANY: u64 = EXPLICIT | GORE | SELF_HARM;

    /// Discord bu eki / gömülü içeriği işaretlemiş mi? İşaretli medya hiçbir yere kopyalanmaz.
    pub fn flagged(flags: u64) -> bool {
        flags & ANY != 0
    }
}

/// Mesajın eklerinden çıkarılan özet (kısıtlı kanal ve işaretli medya denetimi için).
#[derive(Debug, Clone, Copy, Default)]
pub struct Media {
    pub images: usize,
    pub videos: usize,
    /// Eklerin ve gömülü içeriklerin içerik taraması bayraklarının birleşimi (`scan::*`).
    pub scan: u64,
}

impl Media {
    /// Ek dosyasının türünü içerik türünden, yoksa uzantısından anlar.
    pub fn add(&mut self, content_type: Option<&str>, filename: &str) {
        let name = filename.to_lowercase();
        let ext = name.rsplit('.').next().unwrap_or_default();
        let kind = content_type.unwrap_or_default();
        if kind.starts_with("image/") || matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp") {
            self.images += 1;
        } else if kind.starts_with("video/") || matches!(ext, "mp4" | "mov" | "webm" | "mkv") {
            self.videos += 1;
        }
    }
}

/// Kısıtlı kanalda bu mesaja izin var mı?
pub fn allowed_in_restricted(patterns: &RulePatterns, kind: RestrictKind, content: &str, media: Media, command_prefix: char) -> bool {
    match kind {
        // Eğik çizgi komutları mesaj üretmez; burada yalnızca önekli komutlar (etiketler) kalır.
        RestrictKind::Commands => content.trim_start().starts_with(command_prefix),
        RestrictKind::Images => media.images > 0 || patterns.has_image_link(content),
        RestrictKind::Videos => media.videos > 0 || patterns.has_video_link(content),
    }
}

/// Büyük harf oranı eşiği aşıyor mu? Kısa mesajlar ("TAMAM") sayılmaz.
pub fn too_many_caps(content: &str, percent: u8, min_letters: u16) -> bool {
    let (mut letters, mut upper) = (0usize, 0usize);
    for c in content.chars().filter(|c| c.is_alphabetic()) {
        letters += 1;
        if c.is_uppercase() {
            upper += 1;
        }
    }
    letters >= usize::from(min_letters) && upper * 100 >= letters * usize::from(percent)
}

pub fn count_spoilers(content: &str) -> usize {
    content.matches("||").count() / 2
}

/// Zalgo: bir harfin üstüne yığılmış 4+ birleşen işaret ya da metnin yarısından fazlası işaret.
pub fn is_zalgo(content: &str) -> bool {
    let (mut run, mut longest, mut marks, mut base) = (0usize, 0usize, 0usize, 0usize);
    for c in content.chars() {
        if is_combining(c) {
            run += 1;
            marks += 1;
            longest = longest.max(run);
        } else {
            run = 0;
            if !c.is_whitespace() {
                base += 1;
            }
        }
    }
    longest >= 4 || (marks >= 8 && marks > base)
}

fn is_combining(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{0483}'..='\u{0489}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}'
        | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
}

fn is_emoji(c: char) -> bool {
    matches!(c, '\u{1F300}'..='\u{1FAFF}' | '\u{1F000}'..='\u{1F2FF}' | '\u{2600}'..='\u{27BF}' | '\u{2B00}'..='\u{2BFF}'
        | '\u{2300}'..='\u{23FF}' | '\u{2190}'..='\u{21FF}' | '\u{3030}' | '\u{303D}' | '\u{3297}' | '\u{3299}' | '\u{00A9}' | '\u{00AE}')
}

/// Alan adı listesini temizler: şema, yol ve `www.` atılır; geçersizler elenir.
pub fn clean_domains(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(|entry| {
            let entry = entry.trim().to_lowercase();
            let entry = entry.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
            entry.split(['/', '?', '#']).next().unwrap_or_default().trim_matches('.').to_owned()
        })
        .filter(|d| d.len() >= 3 && d.len() <= 100 && d.contains('.') && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_needs_enough_letters() {
        assert!(too_many_caps("BU MESAJ ÇOK BAĞIRIYOR", 70, 10));
        assert!(!too_many_caps("TAMAM", 70, 10));
        assert!(!too_many_caps("Normal bir cümle yazıyorum burada", 70, 10));
        // Rakam ve noktalama harf sayılmaz.
        assert!(!too_many_caps("12345 67890 !!!! ????", 70, 10));
    }

    #[test]
    fn counts_emojis_spoilers_and_mentions() -> anyhow::Result<()> {
        let patterns = RulePatterns::new()?;
        assert_eq!(patterns.count_emojis("selam 😀😀 <:pepe:123456789012345678> <a:dans:123456789012345678>"), 4);
        assert_eq!(patterns.count_emojis("emoji yok 123"), 0);
        assert_eq!(count_spoilers("||a|| ||b|| düz ||c||"), 3);
        assert_eq!(count_spoilers("tek || çizgi"), 0);
        assert_eq!(patterns.count_mentions("<@123456789012345678> <@!123456789012345678> <@&123456789012345678> @everyone @here"), 5);
        Ok(())
    }

    #[test]
    fn zalgo_is_detected_but_accents_are_not() {
        assert!(is_zalgo("z\u{0335}\u{0321}\u{0322}\u{0327}a\u{0336}lgo"));
        assert!(!is_zalgo("çığ öğüt şükür İstanbul"));
        // Vietnamca gibi iki işaretli harfler zalgo değildir.
        assert!(!is_zalgo("Vie\u{0302}\u{0323}t Nam"));
    }

    #[test]
    fn allowed_domains_cover_subdomains_only() -> anyhow::Result<()> {
        let patterns = RulePatterns::new()?;
        let allowed = clean_domains("https://www.YouTube.com/watch, tenor.com\nbozuk giriş");
        assert_eq!(allowed, vec!["tenor.com".to_owned(), "youtube.com".to_owned()]);
        assert!(!patterns.has_blocked_link("bak https://youtube.com/watch?v=1 ve www.m.youtube.com/x", &allowed));
        assert!(patterns.has_blocked_link("https://kotusite.com/a", &allowed));
        // Sonuna izinli ad eklenmiş sahte alan adı engellenir.
        assert!(patterns.has_blocked_link("https://youtube.com.kotusite.com", &allowed));
        assert!(patterns.has_blocked_link("https://fakeyoutube.com", &allowed));
        assert!(!patterns.has_blocked_link("bağlantı yok", &allowed));
        let hosts: Vec<String> = patterns.hosts("https://WWW.Free-Nitro.gift:443/x ve www.a.b.scam.com.").collect();
        assert_eq!(hosts, vec!["free-nitro.gift".to_owned(), "a.b.scam.com".to_owned()]);
        let hidden = "[ödül](https://kotu.site) ||https://kotu.site|| **https://kotu.site** https://youtube.com:x@kotu.site https://kotu.site\\@youtube.com";
        assert!(patterns.hosts(hidden).all(|h| h == "kotu.site"), "{:?}", patterns.hosts(hidden).collect::<Vec<_>>());
        assert_eq!(patterns.hosts(hidden).count(), 5);
        Ok(())
    }

    #[test]
    fn legacy_switch_decides_on_off_and_stored_action_decides_how() {
        let mut settings = ModSettings::default();
        let mut legacy = AutoModSettings::default();
        // Eski anahtar açık, eylem seçilmemiş: eskisi gibi "mesajı sil".
        assert_eq!(settings.action(Rule::Invites, &legacy), RuleAction::Delete);
        settings.actions.set(Rule::Invites, RuleAction::DeleteWarn);
        assert_eq!(settings.action(Rule::Invites, &legacy), RuleAction::DeleteWarn);
        legacy.block_invites = false;
        assert_eq!(settings.action(Rule::Invites, &legacy), RuleAction::Off);
        // Yeni kurallar yalnızca kendi eylemine bakar.
        assert_eq!(settings.action(Rule::Caps, &legacy), RuleAction::Off);
        settings.actions.set(Rule::Caps, RuleAction::Warn);
        assert_eq!(settings.action(Rule::Caps, &legacy), RuleAction::Warn);
        assert!(RuleAction::DeleteWarn.deletes() && RuleAction::DeleteWarn.warns() && !RuleAction::Warn.deletes());
    }

    #[test]
    fn restricted_channels() -> anyhow::Result<()> {
        let patterns = RulePatterns::new()?;
        let mut image = Media::default();
        image.add(Some("image/png"), "a.png");
        let mut video = Media::default();
        video.add(None, "KLIP.MP4");
        assert!(allowed_in_restricted(&patterns, RestrictKind::Images, "", image, '!'));
        assert!(!allowed_in_restricted(&patterns, RestrictKind::Images, "sadece yazı", Media::default(), '!'));
        assert!(allowed_in_restricted(&patterns, RestrictKind::Images, "https://media.giphy.com/media/x/giphy.gif", Media::default(), '!'));
        assert!(allowed_in_restricted(&patterns, RestrictKind::Videos, "", video, '!'));
        assert!(allowed_in_restricted(&patterns, RestrictKind::Videos, "https://youtu.be/abc", Media::default(), '!'));
        assert!(!allowed_in_restricted(&patterns, RestrictKind::Videos, "", image, '!'));
        assert!(allowed_in_restricted(&patterns, RestrictKind::Commands, "!kurallar", Media::default(), '!'));
        assert!(!allowed_in_restricted(&patterns, RestrictKind::Commands, "sohbet", Media::default(), '!'));
        Ok(())
    }

    #[test]
    fn old_records_load_with_defaults() -> anyhow::Result<()> {
        let settings: ModSettings = serde_json::from_str("{\"emoji_limit\":9,\"actions\":{\"caps\":\"delete_warn\"}}")?;
        assert_eq!(settings.emoji_limit, 9);
        assert_eq!(settings.actions.caps, RuleAction::DeleteWarn);
        assert_eq!(settings.caps_percent, 70);
        // G1 alanları eski kayıtlarda kapalı / varsayılan gelir.
        assert_eq!((settings.actions.phishing, settings.actions.flagged_media), (RuleAction::Off, RuleAction::Off));
        assert_eq!((settings.phishing_timeout_mins, settings.self_harm_dm), (60, false));
        assert!(scan::flagged(scan::GORE) && !scan::flagged(1 << 2));
        assert!(settings.log.logs("message_delete") && settings.restricted_reply);
        assert_eq!(RuleAction::from_code(RuleAction::Warn.code()), Some(RuleAction::Warn));
        // Olay grubu kanalı: grubu seçilmiş olay oraya, diğerleri genel kanala (None).
        let mut log = LogSettings::default();
        log.group_channels.insert("voice".to_owned(), 5);
        assert_eq!((log.channel_for("voice_mod"), log.channel_for("message_edit"), log.channel_for("mod_ban")), (Some(5), None, None));
        for (_, name) in LOG_GROUPS {
            assert!(LOG_EVENTS.iter().any(|(_, group, _)| *group == name), "{name}");
        }
        // Panel seçimi kodu yazar; serde aynı kodu okumalı.
        for (kind, code, _) in RestrictKind::ALL {
            assert_eq!(serde_json::from_value::<RestrictKind>(serde_json::json!(code))?, kind);
            assert_eq!(kind.code(), code);
        }
        Ok(())
    }
}
