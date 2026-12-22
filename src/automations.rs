//! Otomasyonlar: "şu olunca şunu yap" kuralları. Tetikleyiciler: mesaj, üye girişi/çıkışı, rol
//! verilmesi/alınması, tepki, alt başlık açılması. Eylemler: mesaj gönder, özelden yaz, rol ver/al,
//! tepki ekle, mesajı sil, alt başlık aç.
//!
//! Kurallar bellekte durur (`PluginSettings`); olay başına veritabanına gidilmez.
//! Güvenlik: roller her seferinde `rolepanel::check_role` ile denetlenir; bir üye için kısa sürede
//! çalışabilecek otomasyon sayısı sınırlıdır (birbirini tetikleyen kurallar sonsuz döngüye giremez).

use std::net::IpAddr;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAllowedMentions, CreateMessage, CreateThread, GuildId, Mentionable, Message,
    ReactionType, RoleId, User, UserId,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use sqlx::PgPool;

use crate::data::Data;
use crate::reaction_roles;
use crate::settings::PluginConfig;

pub const MAX_AUTOMATIONS: usize = 20;
/// Bir üye için bu sürede en fazla bu kadar otomasyon çalışır.
const BURST_WINDOW: Duration = Duration::from_secs(10);
const BURST_LIMIT: u8 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    #[default]
    Message,
    MemberJoin,
    MemberLeave,
    RoleAdded,
    RoleRemoved,
    Reaction,
    ThreadCreated,
    StreamWentLive,
    StreamWentOffline,
    /// Bir otomasyonun gönderdiği düğmeye basıldı (`custom_id` = `auto:` + düğme yazısı).
    ButtonPress,
    MessageEdited,
    MessageDeleted,
    VoiceJoin,
    VoiceLeave,
    /// Her gün / seçili günlerde belirli saatte (Türkiye saati).
    Scheduled,
    LevelUp,
    AchievementUnlocked,
}

impl Trigger {
    pub const ALL: [(Self, &'static str, &'static str); 17] = [
        (Self::Message, "message", "Mesaj gönderildiğinde"),
        (Self::MemberJoin, "member_join", "Üye sunucuya katıldığında"),
        (Self::MemberLeave, "member_leave", "Üye sunucudan ayrıldığında"),
        (Self::RoleAdded, "role_added", "Üyeye rol verildiğinde"),
        (Self::RoleRemoved, "role_removed", "Üyeden rol alındığında"),
        (Self::Reaction, "reaction", "Mesaja tepki eklendiğinde"),
        (Self::ThreadCreated, "thread_created", "Alt başlık açıldığında"),
        (Self::StreamWentLive, "stream_went_live", "Yayın açıldığında"),
        (Self::StreamWentOffline, "stream_went_offline", "Yayın kapandığında"),
        (Self::ButtonPress, "button_press", "Otomasyon düğmesine basıldığında"),
        (Self::MessageEdited, "message_edited", "Mesaj düzenlendiğinde"),
        (Self::MessageDeleted, "message_deleted", "Mesaj silindiğinde"),
        (Self::VoiceJoin, "voice_join", "Üye ses kanalına girdiğinde"),
        (Self::VoiceLeave, "voice_leave", "Üye ses kanalından çıktığında"),
        (Self::Scheduled, "scheduled", "Belirli saatte (zamanlı)"),
        (Self::LevelUp, "level_up", "Üye seviye atladığında"),
        (Self::AchievementUnlocked, "achievement_unlocked", "Üye başarım açtığında"),
    ];

    /// Metin koşulunun (anahtar kelime) baktığı içerik bu tetikleyicide var mı?
    /// Seviye atlamada içerik yeni seviye, başarımda başarım adı, düğmede düğme yazısıdır.
    pub fn has_text(self) -> bool {
        matches!(self, Self::Message | Self::MessageEdited | Self::MessageDeleted | Self::ButtonPress | Self::LevelUp | Self::AchievementUnlocked)
    }

    /// Mesaj gönderilecekse hedef kanal seçilmesi gereken (olayın kanalı olmayan) tetikleyiciler.
    pub fn channelless(self) -> bool {
        matches!(
            self,
            Self::MemberJoin
                | Self::MemberLeave
                | Self::RoleAdded
                | Self::RoleRemoved
                | Self::StreamWentLive
                | Self::StreamWentOffline
                | Self::Scheduled
                | Self::AchievementUnlocked
        )
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, c, _)| *c == code).map(|(t, _, _)| *t)
    }

    pub fn code(self) -> &'static str {
        Self::ALL.iter().find(|(t, _, _)| *t == self).map_or("", |(_, c, _)| c)
    }

    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|(t, _, _)| *t == self).map_or("", |(_, _, label)| label)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automation {
    pub id: u32,
    pub name: String,
    pub enabled: bool,
    pub trigger: Trigger,
    // --- Koşullar (boş olan koşul aranmaz)
    /// Mesaj tetikleyicisi: mesaj bu metni içermeli (büyük/küçük harf fark etmez).
    pub keyword: Option<String>,
    /// Olay bu kanalda olmalı.
    pub channel: Option<u64>,
    /// Mesaj/tepki: üyede bu rol olmalı. Rol tetikleyicileri: verilen/alınan rol bu olmalı.
    pub role: Option<u64>,
    /// Tepki tetikleyicisi: eklenen emoji bu olmalı.
    pub emoji: Option<String>,
    /// Yayın tetikleyicisi: yayıncı adı/login ("elraenn") veya platform ("twitch", "kick").
    pub streamer: Option<String>,
    // --- Eylemler
    pub message: Option<String>,
    /// Mesajın gideceği kanal; boşsa olayın olduğu kanal.
    pub message_channel: Option<u64>,
    pub dm: Option<String>,
    pub add_roles: Vec<u64>,
    pub remove_roles: Vec<u64>,
    /// Tetikleyen mesaja eklenecek tepki.
    pub react: Option<String>,
    pub delete_message: bool,
    /// Tetikleyen mesajdan bu adla alt başlık açılır.
    pub thread_name: Option<String>,
    /// Gönderilen mesajdaki rol etiketleri bildirim göndersin.
    pub ping_roles: bool,
    // --- Webhook / Yerel Tetikleyici Eylemi
    /// Tetiklendiğinde HTTP POST isteği gönderilecek hedef URL.
    pub webhook_url: Option<String>,
    /// İsteğe bağlı Authorization veya x-api-key başlığı / gizli anahtar.
    pub webhook_secret: Option<String>,
    /// Gönderilecek özel JSON payload şablonu (boşsa varsayılan olay JSON'u gider).
    pub webhook_payload: Option<String>,
    /// `127.0.0.1` ve `localhost` adreslerine istek atılmasına açıkça izin verilsin mi?
    pub allow_localhost: bool,

    // --- Otomasyon 2.0 (G8): ek koşullar
    /// Koşullar "ve" yerine "veya" ile birleşir (en az biri yeterli).
    pub any: bool,
    pub keyword_mode: KeywordMode,
    pub attachment: Option<Attach>,
    /// `Some(true)`: yalnız cevap mesajları, `Some(false)`: cevap olmayanlar.
    pub is_reply: Option<bool>,
    /// Tepki sayısı koşulu (tepki tetikleyicisi): `reaction_cmp` + `reaction_count`.
    pub reaction_cmp: Option<Cmp>,
    pub reaction_count: u32,
    /// Üyede bu rollerin hepsi olmalı / hiçbiri olmamalı.
    pub roles_all: Vec<u64>,
    pub roles_none: Vec<u64>,
    /// Yalnız bu üyeler (boşsa herkes).
    pub users: Vec<u64>,
    /// Olay bu kategorideki bir kanalda olmalı.
    pub category: Option<u64>,
    pub min_account_days: Option<u32>,
    pub min_member_days: Option<u32>,
    /// Zamanlı tetikleyici: "SS:DD" (Türkiye saati) ve günler (1 = Pazartesi … 7 = Pazar; boşsa her gün).
    pub schedule_time: Option<String>,
    pub schedule_days: Vec<u8>,

    // --- Otomasyon 2.0 (G8): ek eylemler
    /// Gönderilen mesaja düğme ekler; basılınca "Otomasyon düğmesine basıldığında" kuralları çalışır.
    pub button_label: Option<String>,
    pub reply: Option<String>,
    /// Düğme tetikleyicisinde yalnız tıklayana görünen cevap.
    pub ephemeral: Option<String>,
    /// XP / para ver (eksi: al).
    pub xp: i64,
    pub money: i64,
    /// Tepki tetikleyicisinde XP / para tepkiyi ekleyene değil tepki alan mesajın sahibine verilir.
    pub reward_author: bool,
    pub pin: bool,
    /// Tetikleyen mesajı alıntı embed'iyle bu kanala kopyalar.
    pub copy_to: Option<u64>,
    /// Tepki tetikleyicisinde eklenen tepkiyi kaldırır.
    pub remove_reaction: bool,
    /// Üyeyi bu alt başlığa ekler.
    pub thread_add: Option<u64>,
    pub nick_add: Option<String>,
    pub nick_remove: Option<String>,
    /// Üyeyi bu kadar dakika susturur (en fazla 28 gün).
    pub timeout_minutes: u32,
    /// Eylemler bu kadar dakika sonra yapılır (en fazla 24 saat).
    pub delay_minutes: u32,
}

/// Metin koşulunun karşılaştırma biçimi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeywordMode {
    #[default]
    Contains,
    Exact,
    NotContains,
    StartsWith,
}

impl KeywordMode {
    pub const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Contains, "contains", "içersin"),
        (Self::Exact, "exact", "tam olarak şu olsun"),
        (Self::NotContains, "not_contains", "içermesin"),
        (Self::StartsWith, "starts_with", "şununla başlasın"),
    ];

    pub fn test(self, content: &str, keyword: &str) -> bool {
        let (content, keyword) = (fold(content.trim()), fold(keyword.trim()));
        match self {
            Self::Contains => content.contains(&keyword),
            Self::Exact => content == keyword,
            Self::NotContains => !content.contains(&keyword),
            Self::StartsWith => content.starts_with(&keyword),
        }
    }
}

/// Mesaj eki koşulu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attach {
    /// Herhangi bir ek.
    Any,
    Image,
    Video,
    Audio,
    /// Eksiz, yalnız metin.
    Text,
}

impl Attach {
    pub const ALL: [(Self, &'static str, &'static str); 5] = [
        (Self::Any, "any", "Herhangi bir ek"),
        (Self::Image, "image", "Resim"),
        (Self::Video, "video", "Video"),
        (Self::Audio, "audio", "Ses"),
        (Self::Text, "text", "Eksiz (yalnız metin)"),
    ];

    fn test(self, bits: u8) -> bool {
        match self {
            Self::Any => bits != 0,
            Self::Image => bits & ATT_IMAGE != 0,
            Self::Video => bits & ATT_VIDEO != 0,
            Self::Audio => bits & ATT_AUDIO != 0,
            Self::Text => bits == 0,
        }
    }
}

pub const ATT_IMAGE: u8 = 1;
pub const ATT_VIDEO: u8 = 2;
pub const ATT_AUDIO: u8 = 4;
pub const ATT_OTHER: u8 = 8;

/// Mesaj eklerinin türleri (bit maskesi).
pub fn attachment_bits(attachments: &[serenity::Attachment]) -> u8 {
    attachments.iter().fold(0, |bits, a| {
        let kind = a.content_type.as_deref().unwrap_or_default();
        bits | if kind.starts_with("image/") {
            ATT_IMAGE
        } else if kind.starts_with("video/") {
            ATT_VIDEO
        } else if kind.starts_with("audio/") {
            ATT_AUDIO
        } else {
            ATT_OTHER
        }
    })
}

/// Sayı karşılaştırması.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cmp {
    Eq,
    Gt,
    Lt,
}

impl Cmp {
    pub const ALL: [(Self, &'static str, &'static str); 3] = [(Self::Eq, "eq", "="), (Self::Gt, "gt", ">"), (Self::Lt, "lt", "<")];

    pub fn test(self, value: u32, wanted: u32) -> bool {
        match self {
            Self::Eq => value == wanted,
            Self::Gt => value > wanted,
            Self::Lt => value < wanted,
        }
    }
}

/// Eylemlerin en uzun bekleme süresi (dakika).
pub const MAX_DELAY_MINUTES: u32 = 24 * 60;
/// Discord'un en uzun susturma süresi (dakika).
pub const MAX_TIMEOUT_MINUTES: u32 = 28 * 24 * 60;
pub const BUTTON_PREFIX: &str = "auto:";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DryRunInput {
    pub trigger: Trigger,
    pub channel_id: Option<u64>,
    pub role_id: Option<u64>,
    pub member_roles: Vec<u64>,
    pub user_id: Option<u64>,
    pub user_name: Option<String>,
    pub content: Option<String>,
    pub emoji: Option<String>,
    pub platform: Option<String>,
    pub streamer: Option<String>,
    pub title: Option<String>,
    pub game: Option<String>,
    pub viewers: Option<u64>,
    pub guild_name: Option<String>,
    pub probe_webhook: bool,
    pub attachments: u8,
    pub is_reply: bool,
    pub reactions: Option<u32>,
    pub category_id: Option<u64>,
    pub account_days: Option<u64>,
    pub member_days: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConditionCheck {
    pub name: String,
    pub passed: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedAction {
    /// Simülatörün çizimi için sabit tür: message, dm, add_roles, remove_roles, react, thread, delete, webhook.
    #[serde(default)]
    pub kind: String,
    pub action_type: String,
    pub target: String,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookDryRunResult {
    pub url_valid: bool,
    pub target_url: Option<String>,
    pub allow_localhost: bool,
    pub ssrf_status: String,
    pub headers_preview: Vec<String>,
    pub payload_preview: Option<String>,
    pub probe_attempted: bool,
    pub probe_status_code: Option<u16>,
    pub probe_latency_ms: Option<u64>,
    pub probe_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DryRunReport {
    pub matched: bool,
    pub condition_results: Vec<ConditionCheck>,
    pub rendered_message: Option<String>,
    pub rendered_dm: Option<String>,
    pub rendered_payload: Option<String>,
    pub planned_actions: Vec<PlannedAction>,
    pub webhook_check: Option<WebhookDryRunResult>,
}

impl Automation {
    /// G8 eylemlerinin özeti: (tür, ad, hedef, önizleme). Simülatör ve liste özeti kullanır.
    pub fn extra_actions(&self) -> Vec<(&'static str, &'static str, String, String)> {
        let mut out = Vec::new();
        let signed = |n: i64| if n > 0 { format!("+{n}") } else { n.to_string() };
        if self.delay_minutes > 0 {
            out.push(("wait", "Bekle", String::new(), format!("Eylemler {} dakika sonra yapılır.", self.delay_minutes)));
        }
        if let Some(label) = self.button_label.as_deref() {
            out.push(("button", "Düğme ekle", "Gönderilen mesaj".to_owned(), format!("[{label}]")));
        }
        if let Some(text) = self.reply.as_deref() {
            out.push(("reply", "Cevap ver", "Tetikleyen mesaj".to_owned(), text.to_owned()));
        }
        if let Some(text) = self.ephemeral.as_deref() {
            out.push(("ephemeral", "Yalnız tıklayana cevap", "Düğmeye basan".to_owned(), text.to_owned()));
        }
        if self.xp != 0 {
            out.push(("xp", "XP", if self.reward_author { "Mesaj sahibi" } else { "Üye" }.to_owned(), format!("{} XP", signed(self.xp))));
        }
        let to = if self.reward_author { "Mesaj sahibi" } else { "Üye" };
        if self.money != 0 {
            out.push(("money", "Para", to.to_owned(), signed(self.money)));
        }
        if self.pin {
            out.push(("pin", "Sabitle", "Tetikleyen mesaj".to_owned(), "Mesaj sabitlenir.".to_owned()));
        }
        if let Some(channel) = self.copy_to {
            out.push(("copy", "Kopyala", format!("<#{channel}>"), "Mesaj alıntı olarak kopyalanır.".to_owned()));
        }
        if self.remove_reaction {
            out.push(("unreact", "Tepkiyi kaldır", "Tepki".to_owned(), "Eklenen tepki kaldırılır.".to_owned()));
        }
        if let Some(thread) = self.thread_add {
            out.push(("thread_add", "Alt başlığa ekle", format!("<#{thread}>"), "Üye alt başlığa eklenir.".to_owned()));
        }
        if let Some(prefix) = self.nick_add.as_deref() {
            out.push(("nick", "Takma ad öneki", "Üye".to_owned(), format!("{prefix}{{isim}}")));
        }
        if let Some(prefix) = self.nick_remove.as_deref() {
            out.push(("nick", "Öneki kaldır", "Üye".to_owned(), format!("\"{prefix}\" kaldırılır.")));
        }
        if self.timeout_minutes > 0 {
            out.push(("timeout", "Sustur", "Üye".to_owned(), format!("{} dakika", self.timeout_minutes)));
        }
        out
    }

    /// En az bir eylemi var mı?
    pub fn has_action(&self) -> bool {
        self.message.is_some()
            || self.dm.is_some()
            || !self.add_roles.is_empty()
            || !self.remove_roles.is_empty()
            || self.react.is_some()
            || self.delete_message
            || self.thread_name.is_some()
            || self.webhook_url.is_some()
            || self.extra_actions().iter().any(|(kind, ..)| *kind != "wait" && *kind != "button")
    }

    pub async fn evaluate_dry_run(&self, input: &DryRunInput, client: Option<&reqwest::Client>) -> DryRunReport {
        let mut conditions = Vec::new();

        // 1. Durum / Aktiflik
        conditions.push(ConditionCheck {
            name: "Kural Durumu".to_owned(),
            passed: self.enabled,
            reason: if self.enabled {
                "Otomasyon kuralı aktif.".to_owned()
            } else {
                "Otomasyon kuralı devre dışı bırakılmış (kapalı).".to_owned()
            },
        });

        // 2. Tetikleyici Türü
        let trigger_passed = self.trigger == input.trigger;
        conditions.push(ConditionCheck {
            name: "Tetikleyici Türü".to_owned(),
            passed: trigger_passed,
            reason: if trigger_passed {
                format!("Tetikleyici eşleşti: {}", self.trigger.label())
            } else {
                format!(
                    "Tetikleyici uyuşmuyor (Kural: {}, Gelen Olay: {})",
                    self.trigger.label(),
                    input.trigger.label()
                )
            },
        });

        // 3. Kural koşulları (gerçek çalışmayla aynı liste: `checks`)
        let member_roles: Vec<RoleId> = input.member_roles.iter().filter(|r| **r != 0).map(|r| RoleId::new(*r)).collect();
        let emoji_key = input.emoji.as_deref().and_then(crate::reaction_roles::emoji_key);
        let facts = Facts {
            trigger: input.trigger,
            channel: input.channel_id,
            content: input.content.as_deref().unwrap_or_default(),
            role: input.role_id,
            emoji: emoji_key.as_deref(),
            member_roles: &member_roles,
            streamer: input.streamer.as_deref(),
            platform: input.platform.as_deref(),
            attachments: input.attachments,
            is_reply: input.is_reply,
            reactions: input.reactions,
            user: input.user_id,
            category: input.category_id,
            // Simülasyonda hesap / üyelik süresi verilmezse koşul sağlanmış sayılır.
            account_days: Some(input.account_days.unwrap_or(u64::MAX)),
            member_days: Some(input.member_days.unwrap_or(u64::MAX)),
        };
        let checks = checks(self, &facts);
        if checks.is_empty() {
            conditions.push(ConditionCheck { name: "Koşullar".to_owned(), passed: true, reason: "Ek koşul yok: her olayda çalışır.".to_owned() });
        }
        for (name, passed) in &checks {
            let reason = if *passed { "Koşul sağlandı." } else { "Koşul sağlanmadı." };
            conditions.push(ConditionCheck { name: (*name).to_owned(), passed: *passed, reason: reason.to_owned() });
        }

        let base_ok = conditions.iter().take(2).all(|c| c.passed);
        let matched = base_ok
            && if self.any {
                checks.is_empty() || checks.iter().any(|(_, ok)| *ok)
            } else {
                checks.iter().all(|(_, ok)| *ok)
            };

        // Şablon Çözümleme (Render)
        let guild = input.guild_name.as_deref().unwrap_or("Örnek Sunucu");
        let content_text = input.content.as_deref().unwrap_or_default();
        let is_stream = matches!(self.trigger, Trigger::StreamWentLive | Trigger::StreamWentOffline);

        let mut mock_user = User::default();
        mock_user.id = UserId::new(input.user_id.unwrap_or(1001));
        mock_user.name = input.user_name.clone().unwrap_or_else(|| "OrnekUye".to_owned());

        let fill_text = |tpl: &str| -> String {
            if is_stream {
                render_stream(
                    tpl,
                    guild,
                    self.message_channel.or(input.channel_id),
                    input.streamer.as_deref().unwrap_or("Yayinci"),
                    input.platform.as_deref().unwrap_or("twitch"),
                    input.title.as_deref().unwrap_or("Yayın Başlığı"),
                )
            } else {
                render(
                    tpl,
                    &mock_user,
                    guild,
                    self.message_channel.or(input.channel_id),
                    self.role.or(input.role_id),
                    content_text,
                )
            }
        };

        let rendered_message = self.message.as_deref().map(fill_text);
        let rendered_dm = self.dm.as_deref().map(fill_text);

        // Planlanan Aksiyonlar
        let mut planned_actions = Vec::new();
        if let Some(ref msg) = rendered_message {
            let target_ch = self.message_channel.or(input.channel_id);
            planned_actions.push(PlannedAction {
                kind: "message".to_owned(),
                action_type: "Mesaj Gönder".to_owned(),
                target: target_ch.map(|c| format!("<#{c}>")).unwrap_or_else(|| "Olayın olduğu kanal".to_owned()),
                preview: msg.clone(),
            });
        }
        if let Some(ref dm) = rendered_dm {
            planned_actions.push(PlannedAction {
                kind: "dm".to_owned(),
                action_type: "Özel Mesaj (DM)".to_owned(),
                target: format!("@{}", mock_user.name),
                preview: dm.clone(),
            });
        }
        if !self.add_roles.is_empty() {
            let roles_str = self.add_roles.iter().map(|r| format!("<@&{r}>")).collect::<Vec<_>>().join(", ");
            planned_actions.push(PlannedAction {
                kind: "add_roles".to_owned(),
                action_type: "Rol Ver".to_owned(),
                target: format!("@{}", mock_user.name),
                preview: format!("Verilecek roller: {roles_str}"),
            });
        }
        if !self.remove_roles.is_empty() {
            let roles_str = self.remove_roles.iter().map(|r| format!("<@&{r}>")).collect::<Vec<_>>().join(", ");
            planned_actions.push(PlannedAction {
                kind: "remove_roles".to_owned(),
                action_type: "Rol Al".to_owned(),
                target: format!("@{}", mock_user.name),
                preview: format!("Alınacak roller: {roles_str}"),
            });
        }
        if let Some(ref emoji) = self.react {
            planned_actions.push(PlannedAction {
                kind: "react".to_owned(),
                action_type: "Tepki Ekle".to_owned(),
                target: "Tetikleyen Mesaj".to_owned(),
                preview: format!("Emoji: {emoji}"),
            });
        }
        if let Some(ref thread) = self.thread_name {
            planned_actions.push(PlannedAction {
                kind: "thread".to_owned(),
                action_type: "Alt Başlık Aç".to_owned(),
                target: "Tetikleyen Mesaj".to_owned(),
                preview: format!("Başlık: {}", fill_text(thread)),
            });
        }
        if self.delete_message {
            planned_actions.push(PlannedAction {
                kind: "delete".to_owned(),
                action_type: "Mesajı Sil".to_owned(),
                target: "Tetikleyen Mesaj".to_owned(),
                preview: "Tetikleyen mesaj sohbet kanalından silinir.".to_owned(),
            });
        }
        for (kind, label, target, preview) in self.extra_actions() {
            planned_actions.push(PlannedAction { kind: kind.to_owned(), action_type: label.to_owned(), target, preview: fill_text(&preview) });
        }

        // Webhook Kontrolü ve Probe
        let mut webhook_check = None;
        let mut rendered_payload = None;

        if let Some(ref raw_url) = self.webhook_url.as_deref().filter(|u| !u.trim().is_empty()) {
            let val_res = match validate_webhook_url(raw_url, self.allow_localhost) {
                Ok(url) => check_webhook_target(&url, self.allow_localhost).await.map(|()| url),
                Err(e) => Err(e),
            };
            let url_valid = val_res.is_ok();
            let ssrf_status = match val_res {
                Ok(ref u) => {
                    let host = u.host_str().unwrap_or_default();
                    if host == "localhost" || host == "127.0.0.1" || host == "::1" {
                        "Yerel Hedef (allow_localhost açık, izin verildi)".to_owned()
                    } else {
                        "SSRF Güvenli (Genel Webhook Uç Noktası)".to_owned()
                    }
                }
                Err(err) => format!("SSRF Engeli: {err}"),
            };

            let mut headers_preview = vec!["content-type: application/json".to_owned()];
            if self.webhook_secret.is_some() {
                headers_preview.push("Authorization: Bearer <GİZLİ_ANAHTAR>".to_owned());
                headers_preview.push("x-webhook-secret: <GİZLİ_ANAHTAR>".to_owned());
            }

            let default_payload = if is_stream {
                serde_json::json!({
                    "event": self.trigger.label(),
                    "trigger": self.trigger,
                    "platform": input.platform.as_deref().unwrap_or("twitch"),
                    "streamer": input.streamer.as_deref().unwrap_or("Yayinci"),
                    "title": input.title,
                    "game": input.game,
                    "viewers": input.viewers,
                })
            } else {
                serde_json::json!({
                    "event": self.trigger.label(),
                    "trigger": self.trigger,
                    "user_id": input.user_id.unwrap_or(1001),
                    "user_name": mock_user.name,
                    "channel_id": input.channel_id,
                    "content": input.content,
                })
            };

            let payload_str = if let Some(custom) = self.webhook_payload.as_deref().filter(|p| !p.trim().is_empty()) {
                fill_text(custom)
            } else {
                default_payload.to_string()
            };
            rendered_payload = Some(payload_str.clone());

            planned_actions.push(PlannedAction {
                kind: "webhook".to_owned(),
                action_type: "Webhook İsteği".to_owned(),
                target: raw_url.to_string(),
                preview: format!("Payload ({})", if self.webhook_payload.is_some() { "özel şablon" } else { "varsayılan JSON" }),
            });

            let mut probe_attempted = false;
            let mut probe_status_code = None;
            let mut probe_latency_ms = None;
            let mut probe_error = None;

            if input.probe_webhook && url_valid {
                // Yönlendirme izlemeyen istemci: deneme isteği de iç ağa yönlendirilemez.
                let client = client.and_then(|_| crate::net::fetch_client().ok());
                if let (Some(client), Ok(target_url)) = (client, val_res) {
                    probe_attempted = true;
                    let start_t = Instant::now();
                    let mut req = client
                        .post(target_url.as_str())
                        .timeout(Duration::from_secs(4))
                        .header("X-AxBot-Dry-Run", "true")
                        .header("content-type", "application/json");

                    if let Some(ref secret) = self.webhook_secret {
                        req = req.header("x-webhook-secret", secret)
                            .header("Authorization", format!("Bearer {secret}"));
                    }

                    match req.body(payload_str.clone()).send().await {
                        Ok(resp) => {
                            probe_latency_ms = u64::try_from(start_t.elapsed().as_millis()).ok();
                            probe_status_code = Some(resp.status().as_u16());
                        }
                        Err(err) => {
                            probe_latency_ms = u64::try_from(start_t.elapsed().as_millis()).ok();
                            probe_error = Some(err.to_string());
                        }
                    }
                }
            }

            webhook_check = Some(WebhookDryRunResult {
                url_valid,
                target_url: Some(raw_url.to_string()),
                allow_localhost: self.allow_localhost,
                ssrf_status,
                headers_preview,
                payload_preview: Some(payload_str),
                probe_attempted,
                probe_status_code,
                probe_latency_ms,
                probe_error,
            });
        }

        DryRunReport {
            matched,
            condition_results: conditions,
            rendered_message,
            rendered_dm,
            rendered_payload,
            planned_actions,
            webhook_check,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationSettings {
    pub automations: Vec<Automation>,
}

impl PluginConfig for AutomationSettings {
    const KEY: &'static str = "automations";
}

impl AutomationSettings {
    pub fn next_id(&self) -> u32 {
        self.automations.iter().map(|a| a.id).max().unwrap_or(0) + 1
    }
}

/// Bir olayın koşullarla karşılaştırılan özeti.
#[derive(Debug, Clone, Copy, Default)]
pub struct Facts<'a> {
    pub trigger: Trigger,
    pub channel: Option<u64>,
    pub content: &'a str,
    /// Rol tetikleyicilerinde verilen/alınan rol.
    pub role: Option<u64>,
    /// `reactionroles::emoji_key` biçiminde.
    pub emoji: Option<&'a str>,
    pub member_roles: &'a [RoleId],
    pub streamer: Option<&'a str>,
    pub platform: Option<&'a str>,
    /// Ek türleri, bkz. `attachment_bits`.
    pub attachments: u8,
    pub is_reply: bool,
    /// Tepki tetikleyicisinde o emojinin sayısı (biliniyorsa).
    pub reactions: Option<u32>,
    // Aşağıdakileri `run_with_target` doldurur.
    pub user: Option<u64>,
    pub category: Option<u64>,
    pub account_days: Option<u64>,
    pub member_days: Option<u64>,
}

/// Büyük/küçük harf ve Türkçe noktalı-noktasız i farkını yok sayan karşılaştırma biçimi:
/// "NASIL", "nasıl" ve "nasil" aynı sayılır (İngilizce klavyeyle yazanlar da eşleşsin).
pub(crate) fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| *c != '\u{0307}')
        .map(|c| if c == 'ı' { 'i' } else { c })
        .collect()
}

/// Otomasyon bu olayda çalışmalı mı?
pub fn matches(automation: &Automation, facts: &Facts<'_>) -> bool {
    if !automation.enabled || automation.trigger != facts.trigger {
        return false;
    }
    let checks = checks(automation, facts);
    if automation.any {
        checks.is_empty() || checks.iter().any(|(_, ok)| *ok)
    } else {
        checks.iter().all(|(_, ok)| *ok)
    }
}

/// Kuralda dolu olan koşullar ve olayın her birini sağlayıp sağlamadığı (boş koşul listede yer almaz).
pub fn checks(a: &Automation, f: &Facts<'_>) -> Vec<(&'static str, bool)> {
    let mut out = Vec::new();
    let has = |list: &[u64], id: u64| list.contains(&id);
    let member_roles: Vec<u64> = f.member_roles.iter().map(|r| r.get()).collect();
    if let Some(channel) = a.channel {
        out.push(("Kanal", f.channel == Some(channel)));
    }
    if let Some(role) = a.role {
        let ok = match f.trigger {
            Trigger::RoleAdded | Trigger::RoleRemoved => f.role == Some(role),
            _ => has(&member_roles, role),
        };
        out.push(("Rol", ok));
    }
    if let Some(keyword) = a.keyword.as_deref().filter(|k| !k.trim().is_empty() && f.trigger.has_text()) {
        out.push(("Metin", a.keyword_mode.test(f.content, keyword)));
    }
    if f.trigger == Trigger::Reaction {
        if let Some(emoji) = a.emoji.as_deref() {
            let wanted = crate::reaction_roles::emoji_key(emoji);
            out.push(("Tepki emojisi", wanted.is_some() && wanted.as_deref() == f.emoji));
        }
        if let Some(cmp) = a.reaction_cmp {
            out.push(("Tepki sayısı", f.reactions.is_some_and(|n| cmp.test(n, a.reaction_count))));
        }
    }
    if matches!(f.trigger, Trigger::StreamWentLive | Trigger::StreamWentOffline) {
        if let Some(wanted) = a.streamer.as_deref().filter(|s| !s.trim().is_empty()) {
            let ws = fold(wanted.trim());
            let ok = f.streamer.is_some_and(|s| fold(s) == ws) || f.platform.is_some_and(|p| fold(p) == ws);
            out.push(("Yayıncı / Platform", ok));
        }
    }
    if let Some(kind) = a.attachment {
        out.push(("Ek türü", kind.test(f.attachments)));
    }
    if let Some(reply) = a.is_reply {
        out.push(("Cevap", f.is_reply == reply));
    }
    if !a.roles_all.is_empty() {
        out.push(("Rollerin hepsi", a.roles_all.iter().all(|r| has(&member_roles, *r))));
    }
    if !a.roles_none.is_empty() {
        out.push(("Rollerin hiçbiri", !a.roles_none.iter().any(|r| has(&member_roles, *r))));
    }
    if !a.users.is_empty() {
        out.push(("Belirli üyeler", f.user.is_some_and(|u| a.users.contains(&u))));
    }
    if let Some(category) = a.category {
        out.push(("Kategori", f.category == Some(category)));
    }
    if let Some(days) = a.min_account_days {
        out.push(("Hesap yaşı", f.account_days.is_some_and(|d| d >= u64::from(days))));
    }
    if let Some(days) = a.min_member_days {
        out.push(("Sunucudaki süre", f.member_days.is_some_and(|d| d >= u64::from(days))));
    }
    out
}

/// "SS:DD" → (saat, dakika).
pub fn parse_time(raw: &str) -> Option<(u32, u32)> {
    let (h, m) = raw.trim().split_once(':')?;
    let (h, m) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

/// Zamanlı kural bu dakikada çalışmalı mı? `weekday`: 1 = Pazartesi … 7 = Pazar.
pub fn due(automation: &Automation, weekday: u8, hour: u32, minute: u32) -> bool {
    automation.enabled
        && automation.trigger == Trigger::Scheduled
        && automation.schedule_time.as_deref().and_then(parse_time) == Some((hour, minute))
        && (automation.schedule_days.is_empty() || automation.schedule_days.contains(&weekday))
}

/// Şablon: `{kullanıcı}` (etiket), `{isim}`, `{sunucu}`, `{kanal}`, `{rol}`, `{mesaj}`, `{yayinci}`, `{baslik}`.
/// Script motoru da kullanılabilir (`{eğer:…}`, `{sayaç:…}`…); bkz. `crate::script`.
pub fn render(template: &str, user: &User, guild: &str, channel: Option<u64>, role: Option<u64>, content: &str) -> String {
    let pick = |n: usize| usize::try_from(crate::rand_util::below(n as u64)).unwrap_or(0);
    crate::script::Script::new(&vars(user, guild, channel, role, content), &[], &pick).render(template)
}

pub fn vars(user: &User, guild: &str, channel: Option<u64>, role: Option<u64>, content: &str) -> Vec<(&'static str, String)> {
    let name = user.global_name.clone().unwrap_or_else(|| user.name.clone());
    let quoted: String = content.chars().take(300).collect();
    let mention = user.id.mention().to_string();
    vec![
        ("kullanıcı", mention.clone()),
        ("kullanici", mention),
        ("isim", name),
        ("sunucu", guild.to_owned()),
        ("kanal", channel.map(|c| format!("<#{c}>")).unwrap_or_default()),
        ("rol", role.map(|r| format!("<@&{r}>")).unwrap_or_default()),
        ("mesaj", quoted.clone()),
        ("yayinci", quoted.clone()),
        ("yayıncı", quoted.clone()),
        ("baslik", quoted.clone()),
        ("başlık", quoted),
    ]
}

/// Yayın bildirimleri için şablon: `{sunucu}`, `{kanal}`, `{yayinci}`, `{platform}`, `{baslik}`.
pub fn render_stream(template: &str, guild: &str, channel: Option<u64>, streamer: &str, platform: &str, title: &str) -> String {
    template
        .replace("{sunucu}", guild)
        .replace("{kanal}", &channel.map(|c| format!("<#{c}>")).unwrap_or_default())
        .replace("{yayinci}", streamer)
        .replace("{yayıncı}", streamer)
        .replace("{platform}", platform)
        .replace("{baslik}", title)
        .replace("{başlık}", title)
        .replace("{mesaj}", title)
}

fn is_private_or_restricted_ip(ip: IpAddr, allow_localhost: bool) -> Result<(), &'static str> {
    match ip {
        IpAddr::V4(ipv4) => {
            if ipv4.is_loopback() {
                if allow_localhost {
                    return Ok(());
                }
                return Err("Yerel loopback (127.0.0.1) adresi için yerel izin verilmelidir");
            }
            if ipv4.is_unspecified() || ipv4.is_broadcast() {
                return Err("Geçersiz veya broadcast IP adresi");
            }
            let octets = ipv4.octets();
            // 10.0.0.0/8
            if octets[0] == 10 {
                return Err("Özel IP adresi (RFC 1918 10.0.0.0/8) engellendi");
            }
            // 172.16.0.0/12 -> 172.16.0.0 - 172.31.255.255
            if octets[0] == 172 && (16..=31).contains(&octets[1]) {
                return Err("Özel IP adresi (RFC 1918 172.16.0.0/12) engellendi");
            }
            // 192.168.0.0/16
            if octets[0] == 192 && octets[1] == 168 {
                return Err("Özel IP adresi (RFC 1918 192.168.0.0/16) engellendi");
            }
            // 169.254.0.0/16 (link-local, cloud metadata 169.254.169.254)
            if octets[0] == 169 && octets[1] == 254 {
                return Err("Link-local/metadata IP adresi engellendi");
            }
            // 100.64.0.0/10 (CGNAT)
            if octets[0] == 100 && (64..=127).contains(&octets[1]) {
                return Err("CGNAT IP adresi engellendi");
            }
            // 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24 (TEST-NET)
            if (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
                || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
                || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
            {
                return Err("Test/dokümantasyon IP adresi engellendi");
            }
            Ok(())
        }
        IpAddr::V6(ipv6) => {
            if ipv6.is_loopback() {
                if allow_localhost {
                    return Ok(());
                }
                return Err("Yerel loopback (::1) adresi için yerel izin verilmelidir");
            }
            if ipv6.is_unspecified() {
                return Err("Geçersiz IPv6 adresi");
            }
            let segments = ipv6.segments();
            // fc00::/7 (ULA)
            if (segments[0] & 0xfe00) == 0xfc00 {
                return Err("Özel IPv6 adresi engellendi");
            }
            // fe80::/10 (Link-local)
            if (segments[0] & 0xffc0) == 0xfe80 {
                return Err("Link-local IPv6 adresi engellendi");
            }
            Ok(())
        }
    }
}

pub fn validate_webhook_url(raw_url: &str, allow_localhost: bool) -> Result<url::Url, &'static str> {
    let parsed = url::Url::parse(raw_url).map_err(|_| "Geçersiz URL biçimi")?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err("Yalnızca http veya https şeması desteklenir");
    }
    let host = parsed.host().ok_or("URL bir ana makine (host) içermelidir")?;
    match host {
        url::Host::Ipv4(ipv4) => {
            is_private_or_restricted_ip(IpAddr::V4(ipv4), allow_localhost)?;
        }
        url::Host::Ipv6(ipv6) => {
            is_private_or_restricted_ip(IpAddr::V6(ipv6), allow_localhost)?;
        }
        url::Host::Domain(domain) => {
            let d = domain.to_lowercase();
            if (d == "localhost" || d.ends_with(".localhost")) && !allow_localhost {
                return Err("localhost hedefi için 'Yerel hedeflere izin ver' seçeneği işaretlenmelidir");
            }
        }
    }
    Ok(parsed)
}

/// Alan adı DNS'te nereye çözülüyorsa o adresler de denetlenir (ör. `127.0.0.1.nip.io` ya da iç ağa çözülen
/// bir ad reddedilir). İstekler yönlendirme izlemeyen istemciyle (`net::fetch_client`) gider; böylece açık bir
/// adres `302` ile iç ağa yönlendiremez.
/// shortcut: DNS denetimle istek arasında yeniden çözülür (DNS rebinding), çözülen IP'ye bağlanmak gerekirse buraya.
async fn check_webhook_target(url: &url::Url, allow_localhost: bool) -> Result<(), &'static str> {
    let Some(url::Host::Domain(domain)) = url.host() else {
        return Ok(());
    };
    let ips = crate::net::lookup_ips(domain.trim_end_matches('.')).await.map_err(|_| "Alan adı çözülemedi")?;
    resolved_ok(&ips, allow_localhost)
}

/// Alan adının çözüldüğü adreslerin hepsi izinli olmalı (biri bile iç ağdaysa reddedilir).
fn resolved_ok(ips: &[IpAddr], allow_localhost: bool) -> Result<(), &'static str> {
    if ips.is_empty() {
        return Err("Alan adı çözülemedi");
    }
    ips.iter().try_for_each(|ip| is_private_or_restricted_ip(*ip, allow_localhost))
}

pub async fn send_webhook(
    // Kullanılmaz: istek yönlendirme izlemeyen `net::fetch_client` ile gider (çağıranlar paylaşılan istemciyi verir).
    _client: &reqwest::Client,
    automation: &Automation,
    default_payload: &serde_json::Value,
) {
    let Some(raw_url) = automation.webhook_url.as_deref().filter(|u| !u.trim().is_empty()) else {
        return;
    };
    let target_url = match validate_webhook_url(raw_url, automation.allow_localhost) {
        Ok(u) => u,
        Err(err) => {
            warn!(automation_id = automation.id, url = raw_url, error = err, "Otomasyon webhook URL doğrulaması başarısız");
            return;
        }
    };
    if let Err(err) = check_webhook_target(&target_url, automation.allow_localhost).await {
        warn!(automation_id = automation.id, url = raw_url, error = err, "Otomasyon webhook hedefi engellendi");
        return;
    }
    let client = match crate::net::fetch_client() {
        Ok(client) => client,
        Err(e) => {
            warn!(error = ?e, "Webhook istemcisi oluşturulamadı");
            return;
        }
    };

    let mut req = client
        .post(target_url.as_str())
        .timeout(Duration::from_secs(5));

    if let Some(secret) = automation.webhook_secret.as_deref().filter(|s| !s.trim().is_empty()) {
        req = req.header("x-webhook-secret", secret)
            .header("Authorization", format!("Bearer {secret}"));
    }

    let req = if let Some(custom) = automation.webhook_payload.as_deref().filter(|p| !p.trim().is_empty()) {
        req.header("content-type", "application/json").body(custom.to_owned())
    } else {
        req.json(default_payload)
    };

    match req.send().await {
        Ok(resp) => {
            debug!(automation_id = automation.id, status = %resp.status(), "Otomasyon webhook başarıyla gönderildi");
        }
        Err(err) => {
            // Webhook adresi (Slack, Discord) kendisi gizlidir; günlüğe yazılmaz.
            warn!(automation_id = automation.id, error = %err.without_url(), "Otomasyon webhook gönderilemedi");
        }
    }
}

pub struct StreamEventContext<'a> {
    pub guild_id: GuildId,
    pub platform: &'a str,
    pub streamer: &'a str,
    pub live: bool,
    pub title: Option<&'a str>,
    pub game: Option<&'a str>,
    pub viewers: Option<u64>,
}

pub async fn run_stream(
    http: &serenity::all::Http,
    cache: &serenity::all::Cache,
    db: &PgPool,
    settings_cache: &crate::settings::PluginSettings,
    http_client: &reqwest::Client,
    stream_ctx: StreamEventContext<'_>,
) {
    let settings: Arc<AutomationSettings> = match settings_cache.get(db, stream_ctx.guild_id).await {
        Ok(s) => s,
        Err(e) => {
            warn!(guild = %stream_ctx.guild_id, error = ?e, "Yayın otomasyon ayarları okunamadı");
            return;
        }
    };

    let facts = Facts {
        trigger: if stream_ctx.live {
            Trigger::StreamWentLive
        } else {
            Trigger::StreamWentOffline
        },
        channel: None,
        content: stream_ctx.title.unwrap_or_default(),
        role: None,
        emoji: None,
        member_roles: &[],
        streamer: Some(stream_ctx.streamer),
        platform: Some(stream_ctx.platform),
        ..Facts::default()
    };

    let guild_name = cache.guild(stream_ctx.guild_id).map(|g| g.name.clone()).unwrap_or_default();

    for automation in settings.automations.iter().filter(|a| matches(a, &facts)) {
        // 1. Mesaj gönderimi
        if let Some(template) = automation.message.as_deref().filter(|m| !m.trim().is_empty()) {
            if let Some(channel_id) = automation.message_channel.filter(|c| *c != 0) {
                let text = render_stream(
                    template,
                    &guild_name,
                    Some(channel_id),
                    stream_ctx.streamer,
                    stream_ctx.platform,
                    stream_ctx.title.unwrap_or_default(),
                );
                let mentions = CreateAllowedMentions::new().all_roles(automation.ping_roles);
                let msg = CreateMessage::new().content(text).allowed_mentions(mentions);
                if let Err(e) = ChannelId::new(channel_id).send_message(http, msg).await {
                    warn!(guild = %stream_ctx.guild_id, automation = automation.id, error = %e, "Yayın otomasyon mesajı gönderilemedi");
                }
            }
        }

        // 2. Webhook tetikleyici
        if automation.webhook_url.is_some() {
            let default_payload = serde_json::json!({
                "event": if stream_ctx.live { "stream_went_live" } else { "stream_went_offline" },
                "trigger": if stream_ctx.live { "stream_went_live" } else { "stream_went_offline" },
                "guild_id": stream_ctx.guild_id.get(),
                "platform": stream_ctx.platform,
                "streamer": stream_ctx.streamer,
                "live": stream_ctx.live,
                "title": stream_ctx.title,
                "game": stream_ctx.game,
                "viewers": stream_ctx.viewers,
            });
            send_webhook(http_client, automation, &default_payload).await;
        }
    }
}

static RECENT: LazyLock<DashMap<(GuildId, UserId), (Instant, u8)>> = LazyLock::new(DashMap::new);

/// Üyenin bu pencerede çalıştırma hakkı varsa bir hak düşer ve `true` döner.
fn claim_run(guild_id: GuildId, user: UserId) -> bool {
    if RECENT.len() > 5_000 {
        RECENT.retain(|_, (at, _)| at.elapsed() < BURST_WINDOW);
    }
    let mut entry = RECENT.entry((guild_id, user)).or_insert((Instant::now(), 0));
    if entry.0.elapsed() >= BURST_WINDOW {
        *entry = (Instant::now(), 0);
    }
    if entry.1 >= BURST_LIMIT {
        return false;
    }
    entry.1 += 1;
    true
}

/// Bir olay: koşullar için `facts`, eylemler için ilgili nesneler.
pub struct Event<'a> {
    pub guild_id: GuildId,
    pub user: &'a User,
    pub facts: Facts<'a>,
    /// Tetikleyen mesaj (mesaj ve tepki tetikleyicilerinde); tepki ekleme, silme ve alt başlık bunu gerektirir.
    pub message: Option<&'a Message>,
    /// Düğme tetikleyicisinde etkileşimin anahtarı (yalnız tıklayana cevap için; Discord'da 15 dk geçerli).
    pub token: Option<&'a str>,
    /// Tepki tetikleyicisinde eklenen tepki (kaldırmak için).
    pub reaction: Option<&'a serenity::Reaction>,
}

impl<'a> Event<'a> {
    pub fn new(guild_id: GuildId, user: &'a User, facts: Facts<'a>) -> Self {
        Self { guild_id, user, facts, message: None, token: None, reaction: None }
    }
}

/// Eylemlerin kullandığı ortak nesneler (olay işleyicisinde `Data`dan, bekleyen eylemde zamanlayıcıdan gelir).
#[derive(Clone, Copy)]
pub struct Tools<'a> {
    pub db: &'a PgPool,
    pub redis: &'a redis::aio::ConnectionManager,
    pub leveling: &'a crate::leveling::Leveling,
    pub http_client: &'a reqwest::Client,
}

/// Bekletilen otomasyon (`delay_minutes`): zamanı gelince yeniden kurulacak olay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delayed {
    guild_id: GuildId,
    user_id: UserId,
    automation: u32,
    trigger: Trigger,
    target: Option<ChannelId>,
    channel: Option<u64>,
    role: Option<u64>,
    content: String,
    message: Option<(ChannelId, serenity::MessageId)>,
    reaction: Option<serenity::Reaction>,
    token: Option<String>,
}

impl Delayed {
    fn new(event: &Event<'_>, automation: &Automation, target: Option<ChannelId>) -> Self {
        Self {
            guild_id: event.guild_id,
            user_id: event.user.id,
            automation: automation.id,
            trigger: automation.trigger,
            target,
            channel: event.facts.channel,
            role: event.facts.role,
            content: event.facts.content.to_owned(),
            message: event.message.map(|m| (m.channel_id, m.id)),
            reaction: event.reaction.map(|r| {
                let mut reaction = r.clone();
                reaction.member = None;
                reaction
            }),
            token: event.token.map(str::to_owned),
        }
    }

    /// Kural bu arada silindi, kapatıldı ya da başka bir kurala dönüştüyse `None`.
    fn rule<'a>(&self, settings: &'a AutomationSettings) -> Option<&'a Automation> {
        settings.automations.iter().find(|a| a.id == self.automation && a.enabled && a.trigger == self.trigger)
    }
}

/// Bekleme süresi doldu: olay yeniden kurulur ve eylemler yapılır. `true`: geçici hata, eylemler sonra yeniden denenmeli.
pub async fn run_delayed(ctx: &serenity::Context, tools: Tools<'_>, settings: &crate::settings::PluginSettings, delayed: &Delayed) -> bool {
    let guild_id = delayed.guild_id;
    // Açılışta süresi geçmiş görevler sunucu bilgisi gelmeden çalışabilir; roller önbellekten denetlenir.
    for _ in 0..60 {
        if ctx.cache.guild(guild_id).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let settings: Arc<AutomationSettings> = match settings.get(tools.db, guild_id).await {
        Ok(settings) => settings,
        Err(e) => {
            warn!(guild = %guild_id, error = ?e, "Otomasyonlar okunamadı");
            return true;
        }
    };
    let Some(automation) = delayed.rule(&settings) else { return false };
    let user = match delayed.user_id.to_user(ctx).await {
        Ok(user) => user,
        Err(e) => {
            debug!(guild = %guild_id, user = %delayed.user_id, error = %e, "Bekleyen otomasyonun üyesi okunamadı");
            return !crate::net::refused(&e);
        }
    };
    // Mesaj bu arada silindiyse yalnız mesaj gerektirmeyen eylemler yapılır.
    let message = match delayed.message {
        Some((channel, id)) => match fetch_message(ctx, guild_id, channel, id).await {
            Err(e) if !e.downcast_ref::<serenity::Error>().is_some_and(crate::net::refused) => return true,
            message => message.ok(),
        },
        None => None,
    };
    let facts = Facts { trigger: delayed.trigger, channel: delayed.channel, role: delayed.role, content: &delayed.content, ..Facts::default() };
    let event = Event { message: message.as_ref(), token: delayed.token.as_deref(), reaction: delayed.reaction.as_ref(), ..Event::new(guild_id, &user, facts) };
    execute(ctx, tools, &event, automation, delayed.target).await;
    false
}

/// Mesajı Discord'dan okur (oradan gelen mesajda sunucu kimliği yoktur; bağlantısı için eklenir).
async fn fetch_message(ctx: &serenity::Context, guild_id: GuildId, channel: ChannelId, id: serenity::MessageId) -> anyhow::Result<Message> {
    let mut message = ctx.http.get_message(channel, id).await?;
    message.guild_id = Some(guild_id);
    Ok(message)
}

/// Olaya uyan otomasyonları çalıştırır.
/// Sunucuda bu tetikleyiciyle açık bir kural var mı?
pub async fn listens(data: &Data, guild_id: GuildId, trigger: Trigger) -> bool {
    data.settings.get::<AutomationSettings>(&data.db, guild_id).await.is_ok_and(|s| s.automations.iter().any(|a| a.enabled && a.trigger == trigger))
}

pub async fn run(ctx: &serenity::Context, data: &Data, event: Event<'_>) {
    run_with_target(ctx, data, event, None).await;
}

/// `target`: kuralda kanal seçilmemişse mesajın gideceği kanal (alt başlıkta: alt başlığın kendisi).
pub async fn run_with_target(ctx: &serenity::Context, data: &Data, mut event: Event<'_>, target: Option<ChannelId>) {
    if event.user.bot {
        return;
    }
    let settings: Arc<AutomationSettings> = match data.settings.get(&data.db, event.guild_id).await {
        Ok(settings) => settings,
        Err(e) => {
            warn!(guild = %event.guild_id, error = ?e, "Otomasyonlar okunamadı");
            return;
        }
    };
    if !settings.automations.iter().any(|a| a.enabled && a.trigger == event.facts.trigger) {
        return;
    }
    fill_member_facts(ctx, &mut event);
    let tools = Tools { db: &data.db, redis: &data.redis, leveling: &data.leveling, http_client: &data.http_client };
    for automation in settings.automations.iter().filter(|a| matches(a, &event.facts)) {
        if !claim_run(event.guild_id, event.user.id) {
            debug!(guild = %event.guild_id, user = %event.user.id, "Otomasyon sınırı aşıldı, atlandı");
            return;
        }
        if automation.delay_minutes == 0 {
            execute(ctx, tools, &event, automation, target).await;
            continue;
        }
        // Burada beklenmez: aynı olayın kalan işleri (seviye ödülü, silme günlüğü) gecikirdi, bot kapanınca da eylem kaybolurdu.
        let run_at = chrono::Utc::now().timestamp() + i64::from(automation.delay_minutes.min(MAX_DELAY_MINUTES)) * 60;
        let task = crate::scheduler::Task::Automation(Box::new(Delayed::new(&event, automation, target)));
        if let Err(e) = data.scheduler.schedule(run_at, &task).await {
            warn!(guild = %event.guild_id, automation = automation.id, error = ?e, "Bekleyen otomasyon kaydedilemedi");
        }
    }
}

/// Üyeye bağlı koşul bilgileri (hesap yaşı, sunucudaki süre, kategori).
fn fill_member_facts(ctx: &serenity::Context, event: &mut Event<'_>) {
    let now = chrono::Utc::now().timestamp();
    let days = |at: i64| u64::try_from((now - at) / 86_400).unwrap_or(0);
    event.facts.user = Some(event.user.id.get());
    event.facts.account_days = Some(days(event.user.id.created_at().unix_timestamp()));
    if let Some(guild) = ctx.cache.guild(event.guild_id) {
        event.facts.member_days = guild.members.get(&event.user.id).and_then(|m| m.joined_at).map(|at| days(at.unix_timestamp()));
        let parent_of = |id: ChannelId| {
            guild.channels.get(&id).and_then(|ch| ch.parent_id).or_else(|| guild.threads.iter().find(|t| t.id == id).and_then(|t| t.parent_id))
        };
        event.facts.category = event.facts.channel.and_then(|c| {
            let mut id = parent_of(ChannelId::new(c))?;
            // Alt başlığın üstü bir kanaldır; kategori onun da üstüdür.
            if guild.channels.get(&id).is_some_and(|ch| ch.kind != serenity::ChannelType::Category) {
                id = parent_of(id)?;
            }
            Some(id.get())
        });
    }
}

async fn execute(
    ctx: &serenity::Context,
    tools: Tools<'_>,
    event: &Event<'_>,
    automation: &Automation,
    target: Option<ChannelId>,
) {
    let guild = ctx.cache.guild(event.guild_id).map(|g| g.name.clone()).unwrap_or_default();
    let vars = vars(event.user, &guild, event.facts.channel, event.facts.role, event.facts.content);
    let fill = |template: &str| render(template, event.user, &guild, event.facts.channel, event.facts.role, event.facts.content);
    let failed = |what: &str, e: serenity::Error| {
        debug!(guild = %event.guild_id, automation = automation.id, error = %e, "Otomasyon eylemi başarısız: {what}");
    };

    if let Some(template) = automation.message.as_deref().filter(|m| !m.trim().is_empty()) {
        if let Some(channel) = automation.message_channel.or(target.map(ChannelId::get)).or(event.facts.channel).filter(|c| *c != 0) {
            // Üye her zaman etiketlenebilir; rol etiketleri yalnızca kural izin veriyorsa bildirim gönderir.
            let mentions = CreateAllowedMentions::new().users(vec![event.user.id]).all_roles(automation.ping_roles);
            let mut message = CreateMessage::new().content(crate::script::run(tools.redis, event.guild_id, template, &vars, &[]).await).allowed_mentions(mentions);
            if let Some(button) = automation.button_label.as_deref().map(button) {
                message = message.components(vec![serenity::CreateActionRow::Buttons(vec![button])]);
            }
            if let Err(e) = ChannelId::new(channel).send_message(&ctx.http, message).await {
                failed("mesaj", e);
            }
        }
    }
    if let Some(template) = automation.dm.as_deref().filter(|m| !m.trim().is_empty()) {
        if let Err(e) = event.user.direct_message(ctx, CreateMessage::new().content(crate::script::run(tools.redis, event.guild_id, template, &vars, &[]).await)).await {
            failed("özel mesaj", e);
        }
    }
    member_actions(ctx, tools, event, automation).await;
    for (list, add) in [(&automation.add_roles, true), (&automation.remove_roles, false)] {
        for role_id in list.iter().filter(|id| **id != 0).map(|id| RoleId::new(*id)) {
            let role = ctx.cache.guild(event.guild_id).and_then(|g| g.roles.get(&role_id).cloned());
            let Some(role) = role else { continue };
            if reaction_roles::check_role(ctx, event.guild_id, &role).is_err() {
                continue;
            }
            let result = if add {
                crate::net::twice(|| ctx.http.add_member_role(event.guild_id, event.user.id, role_id, Some("Otomasyon"))).await
            } else {
                crate::net::twice(|| ctx.http.remove_member_role(event.guild_id, event.user.id, role_id, Some("Otomasyon"))).await
            };
            if let Err(e) = result {
                failed("rol", e);
            }
        }
    }
    if automation.webhook_url.is_some() {
        let default_payload = serde_json::json!({
            "event": automation.trigger.label(),
            "trigger": automation.trigger,
            "guild_id": event.guild_id.get(),
            "user_id": event.user.id.get(),
            "user_name": event.user.name,
            "channel_id": event.facts.channel,
            "content": event.facts.content,
            "role_id": event.facts.role,
        });
        send_webhook(tools.http_client, automation, &default_payload).await;
    }
    let Some(message) = event.message else { return };
    if let Some(emoji) = automation.react.as_deref().and_then(|raw| ReactionType::try_from(raw.trim()).ok()) {
        if let Err(e) = message.react(&ctx.http, emoji).await {
            failed("tepki", e);
        }
    }
    if let Some(name) = automation.thread_name.as_deref().filter(|n| !n.trim().is_empty()) {
        let name: String = fill(name).chars().take(100).collect();
        if let Err(e) = message.channel_id.create_thread_from_message(&ctx.http, message.id, CreateThread::new(name)).await {
            failed("alt başlık", e);
        }
    }
    if automation.pin {
        if let Err(e) = message.pin(&ctx.http).await {
            failed("sabitleme", e);
        }
    }
    if let Some(template) = automation.reply.as_deref().filter(|m| !m.trim().is_empty()) {
        let text = crate::script::run(tools.redis, event.guild_id, template, &vars, &[]).await;
        let mentions = CreateAllowedMentions::new().users(vec![event.user.id]).all_roles(automation.ping_roles);
        if let Err(e) = message.channel_id.send_message(&ctx.http, CreateMessage::new().content(text).reference_message(message).allowed_mentions(mentions)).await {
            failed("cevap", e);
        }
    }
    if let Some(channel) = automation.copy_to.filter(|c| *c != 0) {
        if let Err(e) = ChannelId::new(channel).send_message(&ctx.http, CreateMessage::new().embed(quote(message))).await {
            failed("kopyalama", e);
        }
    }
    if automation.delete_message {
        if let Err(e) = message.delete(&ctx.http).await {
            failed("mesaj silme", e);
        }
    }
}

/// Tepki tetikleyicisi için tepki eklenen mesaj (içerik, güncel tepki sayısı). Yalnız sunucuda açık bir tepki
/// otomasyonu varsa Discord'dan çekilir (önbellekteki tepki sayıları güncel değildir).
pub async fn reaction_message(ctx: &serenity::Context, data: &Data, guild_id: GuildId, reaction: &serenity::Reaction) -> Option<Message> {
    let settings: Arc<AutomationSettings> = data.settings.get(&data.db, guild_id).await.ok()?;
    if !settings.automations.iter().any(|a| a.enabled && a.trigger == Trigger::Reaction) {
        return None;
    }
    fetch_message(ctx, guild_id, reaction.channel_id, reaction.message_id).await.ok()
}

/// Otomasyon düğmesine basıldı: önce etkileşim onaylanır (Discord 3 sn bekler), sonra kurallar çalışır.
pub async fn on_button(ctx: &serenity::Context, data: &Data, component: &serenity::ComponentInteraction) {
    if let Err(e) = component.create_response(&ctx.http, serenity::CreateInteractionResponse::Acknowledge).await {
        debug!(error = %e, "Otomasyon düğmesi onaylanamadı");
        return;
    }
    let Some(guild_id) = component.guild_id else { return };
    let label = component.data.custom_id.strip_prefix(BUTTON_PREFIX).unwrap_or_default();
    let roles = component.member.as_ref().map_or(&[][..], |m| m.roles.as_slice());
    let facts = Facts { trigger: Trigger::ButtonPress, channel: Some(component.channel_id.get()), content: label, member_roles: roles, ..Facts::default() };
    let event = Event { message: Some(&component.message), token: Some(&component.token), ..Event::new(guild_id, &component.user, facts) };
    run(ctx, data, event).await;
}

/// Ses kanalına giriş / çıkış (kanal değişimi ikisini birden tetikler).
pub async fn on_voice(ctx: &serenity::Context, data: &Data, old: Option<&serenity::VoiceState>, new: &serenity::VoiceState) {
    let (Some(guild_id), Some(member)) = (new.guild_id, new.member.as_ref()) else { return };
    let (before, after) = (old.and_then(|o| o.channel_id), new.channel_id);
    if before == after {
        return;
    }
    for (trigger, channel) in [(Trigger::VoiceLeave, before), (Trigger::VoiceJoin, after)] {
        let Some(channel) = channel else { continue };
        let facts = Facts { trigger, channel: Some(channel.get()), member_roles: &member.roles, ..Facts::default() };
        run(ctx, data, Event::new(guild_id, &member.user, facts)).await;
    }
}

/// Zamanlı otomasyonlar: 20 sn'de bir bakılır; aynı dakikada iki kez çalışmasın diye Redis kilidi tutulur.
pub fn spawn_scheduler(ctx: serenity::Context, db: PgPool, redis: redis::aio::ConnectionManager, settings: crate::settings::PluginSettings, http_client: reqwest::Client) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(20));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            crate::supervise::round("zamanlı otomasyonlar", Duration::from_secs(120), scheduled_round(&ctx, &db, &redis, &settings, &http_client)).await;
        }
    });
}

async fn scheduled_round(ctx: &serenity::Context, db: &PgPool, redis: &redis::aio::ConnectionManager, settings: &crate::settings::PluginSettings, http_client: &reqwest::Client) {
    use chrono::{Datelike, Timelike};
    // Türkiye saati (UTC+3, yaz saati yok).
    let now = chrono::Utc::now() + chrono::Duration::hours(3);
    let weekday = u8::try_from(now.weekday().number_from_monday()).unwrap_or(1);
    for guild_id in ctx.cache.guilds() {
        let Ok(rules) = settings.get::<AutomationSettings>(db, guild_id).await else { continue };
        for automation in rules.automations.iter().filter(|a| due(a, weekday, now.hour(), now.minute())) {
            let lock = format!("auto:zaman:{guild_id}:{}:{}", automation.id, now.format("%Y%m%d%H%M"));
            let mut conn = redis.clone();
            let first: Option<String> = redis::cmd("SET").arg(&lock).arg(1).arg("NX").arg("EX").arg(180).query_async(&mut conn).await.unwrap_or(None);
            // Geçici hatada kilit açılır: aynı dakika içindeki sonraki tur yeniden dener.
            if first.is_some() && !run_scheduled(ctx, redis, http_client, guild_id, automation).await {
                crate::cache::forget(redis, &lock).await;
            }
        }
    }
}

/// Zamanlı kuralda üye yoktur: yalnız kanal mesajı (düğmesiyle) ve webhook yapılır. `false`: geçici hata, yeniden denenmeli.
async fn run_scheduled(ctx: &serenity::Context, redis: &redis::aio::ConnectionManager, http_client: &reqwest::Client, guild_id: GuildId, automation: &Automation) -> bool {
    let me = User::from(ctx.cache.current_user().clone());
    let guild = ctx.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    let vars = vars(&me, &guild, automation.message_channel, None, "");
    if let (Some(template), Some(channel)) = (automation.message.as_deref().filter(|m| !m.trim().is_empty()), automation.message_channel.filter(|c| *c != 0)) {
        let content = crate::script::run(redis, guild_id, template, &vars, &[]).await;
        let mut message = CreateMessage::new().content(content).allowed_mentions(CreateAllowedMentions::new().all_roles(automation.ping_roles));
        if let Some(button) = automation.button_label.as_deref().map(button) {
            message = message.components(vec![serenity::CreateActionRow::Buttons(vec![button])]);
        }
        if let Err(e) = ChannelId::new(channel).send_message(&ctx.http, message).await {
            warn!(guild = %guild_id, automation = automation.id, error = %e, "Zamanlı otomasyon mesajı gönderilemedi");
            if !crate::net::refused(&e) {
                return false;
            }
        }
    }
    if automation.webhook_url.is_some() {
        let payload = serde_json::json!({ "event": automation.trigger.label(), "trigger": automation.trigger, "guild_id": guild_id.get() });
        send_webhook(http_client, automation, &payload).await;
    }
    true
}

/// Otomasyon düğmesi: `custom_id` düğme yazısından türetilir; aynı yazılı düğmeler aynı kuralları tetikler.
pub fn button(label: &str) -> serenity::CreateButton {
    let label: String = label.trim().chars().take(80).collect();
    serenity::CreateButton::new(format!("{BUTTON_PREFIX}{label}")).label(label).style(serenity::ButtonStyle::Primary)
}

/// Mesajın alıntı embed'i (kopyalama eylemi).
fn quote(message: &Message) -> serenity::CreateEmbed {
    let author = serenity::CreateEmbedAuthor::new(message.author.global_name.clone().unwrap_or_else(|| message.author.name.clone())).icon_url(message.author.face());
    let mut embed = serenity::CreateEmbed::new()
        .author(author)
        .description(message.content.chars().take(4000).collect::<String>())
        .field("Kaynak", format!("[Mesaja git]({})", message.link()), true)
        .timestamp(message.timestamp);
    if let Some(image) = message.attachments.iter().find(|a| a.content_type.as_deref().is_some_and(|t| t.starts_with("image/"))) {
        embed = embed.image(image.url.clone());
    }
    embed
}

/// Üyeye ve olaya yönelik eylemler (mesaj gerektirmeyen).
async fn member_actions(ctx: &serenity::Context, tools: Tools<'_>, event: &Event<'_>, automation: &Automation) {
    let (guild_id, user) = (event.guild_id, event.user.id);
    let quiet = |what: &str, e: &dyn std::fmt::Display| debug!(guild = %guild_id, automation = automation.id, error = %e, "Otomasyon eylemi başarısız: {what}");
    if let (Some(text), Some(token)) = (automation.ephemeral.as_deref().filter(|t| !t.trim().is_empty()), event.token) {
        let guild = ctx.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
        let text = render(text, event.user, &guild, event.facts.channel, event.facts.role, event.facts.content);
        let reply = serenity::CreateInteractionResponseFollowup::new().content(text).ephemeral(true);
        if let Err(e) = ctx.http.create_followup_message(token, &reply, Vec::new()).await {
            quiet("gizli cevap", &e);
        }
    }
    if let (true, Some(reaction)) = (automation.remove_reaction, event.reaction) {
        if let Err(e) = reaction.delete(&ctx.http).await {
            quiet("tepki kaldırma", &e);
        }
    }
    let author = event.message.map(|m| (m.author.id, m.author.bot));
    let rewards = automation.xp != 0 || automation.money != 0;
    // Tepkiyi kaldırıp yeniden ekleyerek ödül toplanmasın: aynı mesaja aynı üyenin tepkisi bir kez ödüllenir.
    let once = match (rewards, event.reaction, event.message) {
        (true, Some(_), Some(message)) => first_reaction_reward(tools.redis, automation.id, message.id, user).await,
        _ => true,
    };
    if let Some(target) = reward_target(automation.reward_author && event.reaction.is_some(), author, user).filter(|_| once) {
        if automation.xp != 0 {
            if let Err(e) = tools.leveling.add_xp(tools.db, tools.redis, guild_id, target, automation.xp).await {
                quiet("XP", &e);
            }
        }
        if automation.money != 0 {
            if let Err(e) = crate::economy::add(tools.db, guild_id, target, automation.money).await {
                quiet("para", &e);
            }
        }
    }
    if let Some(thread) = automation.thread_add.filter(|t| *t != 0) {
        if let Err(e) = ChannelId::new(thread).add_thread_member(&ctx.http, user).await {
            quiet("alt başlığa ekleme", &e);
        }
    }
    let current = ctx.cache.guild(guild_id).and_then(|g| g.members.get(&user).and_then(|m| m.nick.clone()));
    if let Some(nick) = nickname(current.as_deref(), event.user.global_name.as_deref().unwrap_or(&event.user.name), automation.nick_add.as_deref(), automation.nick_remove.as_deref()) {
        let edit = || guild_id.edit_member(&ctx.http, user, serenity::EditMember::new().nickname(&nick).audit_log_reason("Otomasyon"));
        if let Err(e) = crate::net::twice(edit).await {
            quiet("takma ad", &e);
        }
    }
    if automation.timeout_minutes > 0 {
        let minutes = i64::from(automation.timeout_minutes.min(MAX_TIMEOUT_MINUTES));
        let until = chrono::Utc::now() + chrono::Duration::minutes(minutes);
        if let Ok(until) = serenity::Timestamp::from_unix_timestamp(until.timestamp()) {
            let edit = || guild_id.edit_member(&ctx.http, user, serenity::EditMember::new().disable_communication_until_datetime(until).audit_log_reason("Otomasyon"));
            if let Err(e) = crate::net::twice(edit).await {
                quiet("susturma", &e);
            }
        }
    }
}

/// Önek eklenip / kaldırılınca yeni takma ad; değişiklik yoksa `None`. Boş dize takma adı sıfırlar.
/// Bu üye bu mesaja tepkiyle bu kuraldan ilk kez mi ödül alıyor? (7 gün hatırlanır; Redis yoksa ödül verilmez.)
async fn first_reaction_reward(redis: &redis::aio::ConnectionManager, automation: u32, message: serenity::MessageId, user: UserId) -> bool {
    let mut conn = redis.clone();
    let set: redis::RedisResult<Option<String>> = redis::cmd("SET")
        .arg(format!("auto:odul:{automation}:{message}:{user}"))
        .arg(1)
        .arg("NX")
        .arg("EX")
        .arg(7 * 24 * 3600)
        .query_async(&mut conn)
        .await;
    matches!(set, Ok(Some(_)))
}

/// XP / para kime gider? Mesaj sahibine verilecekse: bot mesajı ve kendi mesajına tepki ödül almaz.
fn reward_target(to_author: bool, author: Option<(UserId, bool)>, user: UserId) -> Option<UserId> {
    if !to_author {
        return Some(user);
    }
    author.filter(|(id, bot)| !bot && *id != user).map(|(id, _)| id)
}

fn nickname(current: Option<&str>, name: &str, add: Option<&str>, remove: Option<&str>) -> Option<String> {
    let mut nick = current.unwrap_or(name).to_owned();
    if let Some(prefix) = remove.filter(|p| !p.is_empty()) {
        if let Some(rest) = nick.strip_prefix(prefix) {
            nick = rest.to_owned();
        }
    }
    if let Some(prefix) = add.filter(|p| !p.is_empty()) {
        if !nick.starts_with(prefix) {
            nick = format!("{prefix}{nick}");
        }
    }
    let nick: String = nick.chars().take(32).collect();
    let unchanged = nick == current.unwrap_or(name);
    if unchanged {
        return None;
    }
    // Önek kaldırılınca geriye yalnız asıl ad kaldıysa takma ad tamamen sıfırlanır.
    Some(if nick == name { String::new() } else { nick })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(trigger: Trigger) -> Automation {
        Automation { id: 1, name: "t".to_owned(), enabled: true, trigger, ..Automation::default() }
    }

    /// Bekleyen eylem veritabanından okununca aynı olayı ve kuralı bulmalı.
    #[test]
    fn delayed_actions_survive_a_restart() -> anyhow::Result<()> {
        let user = User::default();
        let reaction: serenity::Reaction = serde_json::from_value(serde_json::json!({
            "user_id": "7", "channel_id": "3", "message_id": "4", "guild_id": "5", "emoji": { "id": null, "name": "🎉" }, "burst": false, "type": 0,
        }))?;
        let facts = Facts { trigger: Trigger::Reaction, channel: Some(3), role: Some(9), content: "merhaba", ..Facts::default() };
        let event = Event { reaction: Some(&reaction), token: Some("anahtar"), ..Event::new(GuildId::new(5), &user, facts) };
        let task = crate::scheduler::Task::Automation(Box::new(Delayed::new(&event, &rule(Trigger::Reaction), Some(ChannelId::new(8)))));
        let json = serde_json::to_string(&task)?;
        assert!(json.contains(r#""kind":"automation""#), "{json}");
        let crate::scheduler::Task::Automation(back) = serde_json::from_str(&json)? else { anyhow::bail!("başka görev") };
        assert_eq!((back.guild_id.get(), back.user_id, back.target.map(ChannelId::get)), (5, user.id, Some(8)));
        assert_eq!((back.channel, back.role, back.content.as_str(), back.token.as_deref()), (Some(3), Some(9), "merhaba", Some("anahtar")));
        assert_eq!(back.reaction.as_ref().map(|r| (r.message_id.get(), r.emoji.clone())), Some((4, ReactionType::Unicode("🎉".to_owned()))));

        let rules = |automation| AutomationSettings { automations: vec![automation] };
        assert!(back.rule(&rules(rule(Trigger::Reaction))).is_some());
        assert!(back.rule(&rules(Automation { enabled: false, ..rule(Trigger::Reaction) })).is_none(), "kapatılmış kural");
        assert!(back.rule(&rules(rule(Trigger::Message))).is_none(), "aynı numarayla yeni kural");
        assert!(back.rule(&rules(Automation { id: 2, ..rule(Trigger::Reaction) })).is_none(), "silinmiş kural");
        Ok(())
    }

    #[test]
    fn webhook_domain_must_resolve_only_to_public_addresses() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
        assert!(resolved_ok(&[ip("93.184.216.34")], false).is_ok());
        // Ör. 127.0.0.1.nip.io ya da iç ağa çözülen ad; açık adresin yanında tek bir iç adres bile reddedilir.
        assert!(resolved_ok(&[ip("127.0.0.1")], false).is_err());
        assert!(resolved_ok(&[ip("93.184.216.34"), ip("10.0.0.7")], false).is_err());
        assert!(resolved_ok(&[ip("169.254.169.254")], true).is_err());
        assert!(resolved_ok(&[ip("127.0.0.1")], true).is_ok());
        assert!(resolved_ok(&[], false).is_err());
    }

    #[test]
    fn reward_goes_to_author_only_when_asked() {
        let (reactor, author) = (UserId::new(1), UserId::new(2));
        assert_eq!(reward_target(false, Some((author, false)), reactor), Some(reactor));
        assert_eq!(reward_target(true, Some((author, false)), reactor), Some(author));
        // Kendi mesajına tepki, bot mesajı ve mesajı çekilemeyen tepki ödül almaz.
        assert_eq!(reward_target(true, Some((reactor, false)), reactor), None);
        assert_eq!(reward_target(true, Some((author, true)), reactor), None);
        assert_eq!(reward_target(true, None, reactor), None);
    }

    #[test]
    fn message_conditions() {
        let roles = [RoleId::new(5)];
        let facts = Facts { trigger: Trigger::Message, channel: Some(10), content: "Sunucuya NASIL katılırım?", member_roles: &roles, ..Facts::default() };
        assert!(matches(&rule(Trigger::Message), &facts));
        assert!(matches(&Automation { keyword: Some("nasıl".to_owned()), ..rule(Trigger::Message) }, &facts));
        assert!(!matches(&Automation { keyword: Some("fiyat".to_owned()), ..rule(Trigger::Message) }, &facts));
        // Türkçe i/ı ve İ/I: hangi klavyeyle yazılırsa yazılsın eşleşir.
        for keyword in ["NASIL", "nasil", "Nasıl", "KATILIRIM", "katilirim"] {
            assert!(matches(&Automation { keyword: Some(keyword.to_owned()), ..rule(Trigger::Message) }, &facts), "{keyword}");
        }
        assert_eq!(fold("İSTANBUL ISPARTA"), "istanbul isparta");
        assert!(!matches(&Automation { channel: Some(11), ..rule(Trigger::Message) }, &facts));
        assert!(matches(&Automation { role: Some(5), ..rule(Trigger::Message) }, &facts));
        assert!(!matches(&Automation { role: Some(6), ..rule(Trigger::Message) }, &facts));
        assert!(!matches(&Automation { enabled: false, ..rule(Trigger::Message) }, &facts));
        assert!(!matches(&rule(Trigger::MemberJoin), &facts));
    }

    #[test]
    fn role_and_reaction_conditions() {
        let added = Facts { trigger: Trigger::RoleAdded, role: Some(7), ..Facts::default() };
        assert!(matches(&rule(Trigger::RoleAdded), &added));
        assert!(matches(&Automation { role: Some(7), ..rule(Trigger::RoleAdded) }, &added));
        assert!(!matches(&Automation { role: Some(8), ..rule(Trigger::RoleAdded) }, &added));

        let key = crate::reaction_roles::emoji_key("⭐");
        let reaction = Facts { trigger: Trigger::Reaction, emoji: key.as_deref(), ..Facts::default() };
        assert!(matches(&rule(Trigger::Reaction), &reaction));
        assert!(matches(&Automation { emoji: Some("⭐\u{FE0F}".to_owned()), ..rule(Trigger::Reaction) }, &reaction));
        assert!(!matches(&Automation { emoji: Some("🎮".to_owned()), ..rule(Trigger::Reaction) }, &reaction));
    }

    #[test]
    fn automation2_conditions() {
        let roles = [RoleId::new(5), RoleId::new(6)];
        let facts = Facts {
            trigger: Trigger::Message,
            channel: Some(10),
            content: "gg",
            member_roles: &roles,
            attachments: ATT_IMAGE,
            is_reply: true,
            user: Some(42),
            category: Some(9),
            account_days: Some(30),
            member_days: Some(2),
            ..Facts::default()
        };
        let base = rule(Trigger::Message);
        let exact = |mode| Automation { keyword: Some("GG".to_owned()), keyword_mode: mode, ..base.clone() };
        assert!(matches(&exact(KeywordMode::Exact), &facts));
        assert!(!matches(&exact(KeywordMode::NotContains), &facts));
        assert!(!matches(&Automation { keyword: Some("ggwp".to_owned()), keyword_mode: KeywordMode::Exact, ..base.clone() }, &facts));
        assert!(matches(&Automation { attachment: Some(Attach::Image), ..base.clone() }, &facts));
        assert!(!matches(&Automation { attachment: Some(Attach::Text), ..base.clone() }, &facts));
        assert!(!matches(&Automation { is_reply: Some(false), ..base.clone() }, &facts));
        assert!(matches(&Automation { roles_all: vec![5, 6], ..base.clone() }, &facts));
        assert!(!matches(&Automation { roles_all: vec![5, 7], ..base.clone() }, &facts));
        assert!(!matches(&Automation { roles_none: vec![6], ..base.clone() }, &facts));
        assert!(matches(&Automation { users: vec![42], category: Some(9), ..base.clone() }, &facts));
        assert!(!matches(&Automation { users: vec![43], ..base.clone() }, &facts));
        assert!(matches(&Automation { min_account_days: Some(30), ..base.clone() }, &facts));
        assert!(!matches(&Automation { min_member_days: Some(7), ..base.clone() }, &facts));
        // "veya": biri yeterli; hiçbiri sağlanmazsa çalışmaz.
        let either = Automation { any: true, users: vec![43], min_member_days: Some(1), ..base.clone() };
        assert!(matches(&either, &facts));
        assert!(!matches(&Automation { min_member_days: Some(7), ..either }, &facts));

        let pins = Facts { trigger: Trigger::Reaction, reactions: Some(5), ..Facts::default() };
        let vote = Automation { reaction_cmp: Some(Cmp::Gt), reaction_count: 4, ..rule(Trigger::Reaction) };
        assert!(matches(&vote, &pins));
        assert!(!matches(&vote, &Facts { reactions: Some(4), ..pins }));
        assert!(!matches(&vote, &Facts { reactions: None, ..pins }));
        assert_eq!(attachment_bits(&[]), 0);
    }

    #[test]
    fn schedule_and_nickname() {
        assert_eq!(parse_time("09:05"), Some((9, 5)));
        assert_eq!(parse_time("24:00"), None);
        assert_eq!(parse_time("9"), None);
        let daily = Automation { schedule_time: Some("09:05".to_owned()), ..rule(Trigger::Scheduled) };
        assert!(due(&daily, 3, 9, 5));
        assert!(!due(&daily, 3, 9, 6));
        let weekend = Automation { schedule_days: vec![6, 7], ..daily.clone() };
        assert!(due(&weekend, 7, 9, 5));
        assert!(!due(&weekend, 1, 9, 5));
        assert!(!due(&Automation { enabled: false, ..daily }, 3, 9, 5));

        assert_eq!(nickname(None, "Ali", Some("[VIP] "), None).as_deref(), Some("[VIP] Ali"));
        assert_eq!(nickname(Some("[VIP] Ali"), "Ali", Some("[VIP] "), None), None);
        // Önek kaldırılınca takma ad asıl adla aynıysa sıfırlanır.
        assert_eq!(nickname(Some("[VIP] Ali"), "Ali", None, Some("[VIP] ")).as_deref(), Some(""));
        assert_eq!(nickname(Some("[VIP] Kral"), "Ali", None, Some("[VIP] ")).as_deref(), Some("Kral"));
        assert_eq!(nickname(None, "Ali", None, Some("[VIP] ")), None);
        let long = "x".repeat(40);
        assert_eq!(nickname(None, &long, Some("[VIP] "), None).map(|n| n.chars().count()), Some(32));

        let actions = Automation { xp: 25, pin: true, delay_minutes: 5, ..rule(Trigger::Message) };
        assert!(actions.has_action());
        assert!(!Automation { delay_minutes: 5, button_label: Some("x".to_owned()), ..rule(Trigger::Message) }.has_action());
        for trigger in [Trigger::ButtonPress, Trigger::LevelUp, Trigger::AchievementUnlocked] {
            assert!(trigger.has_text());
        }
    }

    #[test]
    fn burst_limit_stops_loops() {
        let (guild, user) = (GuildId::new(424_242), UserId::new(1));
        let allowed = (0..20).filter(|_| claim_run(guild, user)).count();
        assert_eq!(allowed, usize::from(BURST_LIMIT));
        // Başka bir üye etkilenmez.
        assert!(claim_run(guild, UserId::new(2)));
    }

    #[test]
    fn renders_and_loads_old_records() -> anyhow::Result<()> {
        let mut user = User::default();
        user.name = "ali".to_owned();
        let text = render("{isim} {kanal} {rol} {mesaj}", &user, "S", Some(3), Some(4), "merhaba");
        assert_eq!(text, "ali <#3> <@&4> merhaba");
        let settings: AutomationSettings = serde_json::from_str("{\"automations\":[{\"id\":2,\"trigger\":\"member_join\"}]}")?;
        assert_eq!(settings.automations[0].trigger, Trigger::MemberJoin);
        assert_eq!(settings.next_id(), 3);
        assert_eq!(settings.automations[0].streamer, None);
        assert_eq!(settings.automations[0].webhook_url, None);
        assert!(!settings.automations[0].allow_localhost);
        for (trigger, code, _) in Trigger::ALL {
            assert_eq!(Trigger::from_code(code), Some(trigger));
        }
        Ok(())
    }

    #[test]
    fn webhook_ssrf_validation() {
        // Geçersiz şema
        assert!(validate_webhook_url("ftp://example.com", false).is_err());
        assert!(validate_webhook_url("javascript:alert(1)", false).is_err());

        // Kamu / genel internet hedefleri izinli
        assert!(validate_webhook_url("https://hooks.slack.com/services/xxx", false).is_ok());
        assert!(validate_webhook_url("http://api.example.com:8080/webhook", false).is_ok());

        // Localhost ve loopback koruması
        assert!(validate_webhook_url("http://localhost:5000/hook", false).is_err());
        assert!(validate_webhook_url("http://127.0.0.1:8080/hook", false).is_err());
        assert!(validate_webhook_url("http://[::1]:8080/hook", false).is_err());

        // allow_localhost = true iken loopback serbest
        assert!(validate_webhook_url("http://localhost:5000/hook", true).is_ok());
        assert!(validate_webhook_url("http://127.0.0.1:8080/hook", true).is_ok());
        assert!(validate_webhook_url("http://[::1]:8080/hook", true).is_ok());

        // Özel ve bulut metadata IP'leri her zaman engellenir
        assert!(validate_webhook_url("http://10.0.0.5/api", true).is_err());
        assert!(validate_webhook_url("http://192.168.1.1/admin", true).is_err());
        assert!(validate_webhook_url("http://172.16.0.1/status", true).is_err());
        assert!(validate_webhook_url("http://169.254.169.254/latest/meta-data", true).is_err());
        assert!(validate_webhook_url("http://0.0.0.0:80/hook", true).is_err());
    }

    #[test]
    fn stream_trigger_conditions() {
        let live_facts = Facts {
            trigger: Trigger::StreamWentLive,
            content: "Yeni yayın başladı!",
            streamer: Some("elraenn"),
            platform: Some("twitch"),
            ..Facts::default()
        };

        // Koşulsuz yayın kuralı her yayında çalışır
        assert!(matches(&rule(Trigger::StreamWentLive), &live_facts));

        // Yayıncı adına göre filtre
        let specific_streamer = Automation {
            streamer: Some("Elraenn".to_owned()),
            ..rule(Trigger::StreamWentLive)
        };
        assert!(matches(&specific_streamer, &live_facts));

        // Farklı yayıncı eşleşmez
        let other_streamer = Automation {
            streamer: Some("wtcn".to_owned()),
            ..rule(Trigger::StreamWentLive)
        };
        assert!(!matches(&other_streamer, &live_facts));

        // Platform adına göre filtre
        let twitch_rule = Automation {
            streamer: Some("twitch".to_owned()),
            ..rule(Trigger::StreamWentLive)
        };
        assert!(matches(&twitch_rule, &live_facts));

        let kick_rule = Automation {
            streamer: Some("kick".to_owned()),
            ..rule(Trigger::StreamWentLive)
        };
        assert!(!matches(&kick_rule, &live_facts));

        // Offline tetikleyicisi
        let offline_facts = Facts {
            trigger: Trigger::StreamWentOffline,
            streamer: Some("elraenn"),
            platform: Some("twitch"),
            ..Facts::default()
        };
        assert!(matches(&rule(Trigger::StreamWentOffline), &offline_facts));
        assert!(!matches(&rule(Trigger::StreamWentLive), &offline_facts));
    }

    #[test]
    fn stream_template_rendering() {
        let template = "{sunucu} | {yayinci} ({platform}) yayında: {baslik}! Mesaj: {mesaj}";
        let rendered = render_stream(template, "Oyun Sunucusu", Some(12345), "Elraenn", "twitch", "Valorant Yayını");
        assert_eq!(rendered, "Oyun Sunucusu | Elraenn (twitch) yayında: Valorant Yayını! Mesaj: Valorant Yayını");

        let tr_template = "🔴 {yayıncı} açtı! Kanal: {kanal}, Başlık: {başlık}";
        let tr_rendered = render_stream(tr_template, "Oyun Sunucusu", Some(12345), "wtcN", "kick", "Dereceli Maç");
        assert_eq!(tr_rendered, "🔴 wtcN açtı! Kanal: <#12345>, Başlık: Dereceli Maç");
    }

    #[tokio::test]
    async fn webhook_live_dispatch_and_isolation() {
        let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:0").await else {
            return;
        };
        let Ok(addr) = listener.local_addr() else {
            return;
        };
        let url = format!("http://127.0.0.1:{}/test-webhook", addr.port());

        let client = reqwest::Client::new();
        let automation = Automation {
            id: 42,
            name: "Local Webhook".to_owned(),
            enabled: true,
            trigger: Trigger::StreamWentLive,
            webhook_url: Some(url),
            webhook_secret: Some("secret-token-xyz".to_owned()),
            allow_localhost: true,
            ..Automation::default()
        };

        let server_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let response = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK";
                let _ = stream.write_all(response.as_bytes()).await;
                req_str.to_string()
            } else {
                String::new()
            }
        });

        let payload = serde_json::json!({
            "event": "stream_went_live",
            "streamer": "elraenn",
            "platform": "twitch",
            "live": true
        });

        send_webhook(&client, &automation, &payload).await;
        let received_req = server_task.await.unwrap_or_default();
        assert!(received_req.contains("POST /test-webhook"));
        assert!(received_req.to_lowercase().contains("authorization: bearer secret-token-xyz"));
        assert!(received_req.to_lowercase().contains("x-webhook-secret: secret-token-xyz"));
        assert!(received_req.contains("\"streamer\":\"elraenn\""));

        // Hata yalıtımı: kapalı porta gönderildiğinde çökmez, güvenle döner
        let closed_automation = Automation {
            id: 43,
            webhook_url: Some("http://127.0.0.1:59998/closed".to_owned()),
            allow_localhost: true,
            ..Automation::default()
        };
        send_webhook(&client, &closed_automation, &payload).await;
    }

    #[tokio::test]
    async fn dry_run_stream_trigger_match_and_mismatch() {
        let automation = Automation {
            id: 10,
            name: "Yayın Bildirimi".to_owned(),
            enabled: true,
            trigger: Trigger::StreamWentLive,
            streamer: Some("elraenn".to_owned()),
            message: Some("🔴 {yayinci} {platform}'da yayında: {baslik}".to_owned()),
            message_channel: Some(999),
            ..Automation::default()
        };

        // 1. Eşleşen yayın senaryosu
        let matching_input = DryRunInput {
            trigger: Trigger::StreamWentLive,
            platform: Some("twitch".to_owned()),
            streamer: Some("Elraenn".to_owned()),
            title: Some("Büyük Turnuva".to_owned()),
            guild_name: Some("Test Sunucu".to_owned()),
            ..DryRunInput::default()
        };
        let report = automation.evaluate_dry_run(&matching_input, None).await;
        assert!(report.matched);
        assert_eq!(
            report.rendered_message.as_deref(),
            Some("🔴 Elraenn twitch'da yayında: Büyük Turnuva")
        );
        assert_eq!(report.planned_actions.len(), 1);
        assert_eq!(report.planned_actions[0].action_type, "Mesaj Gönder");
        assert_eq!(report.planned_actions[0].target, "<#999>");

        // 2. Farklı yayıncı senaryosu (koşul reddi)
        let mismatch_input = DryRunInput {
            trigger: Trigger::StreamWentLive,
            platform: Some("twitch".to_owned()),
            streamer: Some("wtcn".to_owned()),
            ..DryRunInput::default()
        };
        let mismatch_report = automation.evaluate_dry_run(&mismatch_input, None).await;
        assert!(!mismatch_report.matched);
        let streamer_check = mismatch_report
            .condition_results
            .iter()
            .find(|c| c.name == "Yayıncı / Platform");
        assert!(streamer_check.is_some_and(|c| !c.passed));

        // 3. Farklı tetikleyici türü (örn. çevrimdışı)
        let offline_input = DryRunInput {
            trigger: Trigger::StreamWentOffline,
            streamer: Some("elraenn".to_owned()),
            ..DryRunInput::default()
        };
        let offline_report = automation.evaluate_dry_run(&offline_input, None).await;
        assert!(!offline_report.matched);
        let trigger_check = offline_report
            .condition_results
            .iter()
            .find(|c| c.name == "Tetikleyici Türü");
        assert!(trigger_check.is_some_and(|c| !c.passed));
    }

    #[tokio::test]
    async fn dry_run_message_keyword_and_roles() {
        let automation = Automation {
            id: 20,
            name: "Soru Cevaplayıcı".to_owned(),
            enabled: true,
            trigger: Trigger::Message,
            keyword: Some("destek".to_owned()),
            channel: Some(101),
            role: Some(501),
            message: Some("Merhaba {kullanıcı}, sorunu aldık.".to_owned()),
            dm: Some("Özel bildirim: {mesaj}".to_owned()),
            add_roles: vec![502],
            react: Some("👍".to_owned()),
            ..Automation::default()
        };

        let valid_input = DryRunInput {
            trigger: Trigger::Message,
            channel_id: Some(101),
            role_id: Some(501),
            member_roles: vec![501],
            user_id: Some(777),
            user_name: Some("Ahmet".to_owned()),
            content: Some("Acil DESTEK talebi".to_owned()),
            guild_name: Some("Topluluk".to_owned()),
            ..DryRunInput::default()
        };

        let report = automation.evaluate_dry_run(&valid_input, None).await;
        assert!(report.matched);
        assert_eq!(
            report.rendered_message.as_deref(),
            Some("Merhaba <@777>, sorunu aldık.")
        );
        assert_eq!(
            report.rendered_dm.as_deref(),
            Some("Özel bildirim: Acil DESTEK talebi")
        );
        assert_eq!(report.planned_actions.len(), 4); // Mesaj, DM, Rol Ver, Tepki
    }

    #[tokio::test]
    async fn dry_run_ssrf_and_webhook_probe() {
        // 1. allow_localhost = false iken yerel adres reddedilmeli
        let ssrf_blocked = Automation {
            id: 30,
            name: "SSRF Test".to_owned(),
            enabled: true,
            trigger: Trigger::MemberJoin,
            webhook_url: Some("http://127.0.0.1:9090/hook".to_owned()),
            allow_localhost: false,
            ..Automation::default()
        };
        let input = DryRunInput {
            trigger: Trigger::MemberJoin,
            probe_webhook: false,
            ..DryRunInput::default()
        };
        let report = ssrf_blocked.evaluate_dry_run(&input, None).await;
        let check = report.webhook_check.as_ref();
        assert!(check.is_some_and(|c| !c.url_valid && c.ssrf_status.contains("SSRF Engeli")));

        // 2. allow_localhost = true ve probe_webhook = true iken yerel sunucuya probe gitmeli
        let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:0").await else {
            return;
        };
        let Ok(addr) = listener.local_addr() else {
            return;
        };
        let url = format!("http://127.0.0.1:{}/probe", addr.port());

        let server_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let response = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
                let _ = stream.write_all(response.as_bytes()).await;
                req_str.to_string()
            } else {
                String::new()
            }
        });

        let allowed = Automation {
            id: 31,
            name: "Probe Test".to_owned(),
            enabled: true,
            trigger: Trigger::MemberJoin,
            webhook_url: Some(url),
            webhook_secret: Some("probe-secret".to_owned()),
            allow_localhost: true,
            ..Automation::default()
        };

        let client = reqwest::Client::new();
        let probe_input = DryRunInput {
            trigger: Trigger::MemberJoin,
            probe_webhook: true,
            ..DryRunInput::default()
        };
        let probe_report = allowed.evaluate_dry_run(&probe_input, Some(&client)).await;
        let req_header = server_task.await.unwrap_or_default();
        assert!(req_header.to_lowercase().contains("x-axbot-dry-run: true"));

        let check = probe_report.webhook_check.as_ref();
        assert!(check.is_some_and(|c| c.url_valid && c.probe_status_code == Some(200)));
    }
}
