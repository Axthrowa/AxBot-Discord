//! Etkinlik planlama: tarihli bir etkinlik mesajı ve altında Katılıyorum / Belki / Katılmıyorum butonları.
//!
//! Etkinlikler `PluginSettings` deposunda durur. Başlamadan 15 dakika önce katılacaklar etiketlenerek
//! hatırlatılır; etkinlikten 6 saat sonra kayıt silinir (mesaj kalır). Tekrarlanan etkinlik silinmez, bir sonraki
//! tarihe yeni duyuruyla taşınır. Kontenjan ya da rol slotu doluysa üye bekleme listesine girer; yer açılınca
//! sıradaki otomatik katılımcı olur. Zaman bulucu anketi (`evtp:`) birkaç tarih arasından oyla seçtirir.

use std::time::Duration;

use chrono::{Datelike as _, NaiveDate, NaiveDateTime};
use chrono_tz::Tz;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow, CreateAllowedMentions, CreateButton, CreateEmbed, CreateEmbedFooter,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, CreateScheduledEvent, EditMessage, GuildId, MessageId,
    ScheduledEventId, ScheduledEventType, UserId,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{info, warn};

use crate::data::Data;
use crate::settings::{PluginConfig, PluginSettings};

pub const PREFIX: &str = "evt:";
pub const POLL_PREFIX: &str = "evtp:";
pub const MAX_EVENTS: usize = 20;
pub const MAX_POLLS: usize = 10;
pub const MAX_SLOTS: usize = 5;
pub const MAX_POLL_OPTIONS: usize = 10;
/// Anket bu kadar süre sonra kendiliğinden kapanır.
const POLL_TTL_SECS: i64 = 14 * 86_400;
const REMIND_BEFORE_SECS: i64 = 15 * 60;
const FORGET_AFTER_SECS: i64 = 6 * 3600;
const MAX_AHEAD_SECS: i64 = 366 * 86_400;
const TICK: Duration = Duration::from_secs(60);
/// Hatırlatmada en fazla bu kadar kişi etiketlenir.
const MAX_PINGS: usize = 50;
/// Discord etkinliğinin süresi (harici etkinliklerde bitiş zamanı zorunlu).
const DISCORD_EVENT_LENGTH_SECS: i64 = 2 * 3600;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    pub id: u32,
    pub channel: u64,
    pub message: u64,
    pub title: String,
    pub description: Option<String>,
    /// Başlangıç (Unix saniyesi).
    pub start: i64,
    pub host: u64,
    pub going: Vec<u64>,
    pub maybe: Vec<u64>,
    pub declined: Vec<u64>,
    pub reminded: bool,
    /// Discord'un kendi etkinlik listesinde (sunucu adının altındaki "Etkinlikler") açılan kopyası.
    pub discord_event: Option<u64>,
    pub repeat: Repeat,
    /// Aylık tekrarda ayın günü: 31'inde başlayan etkinlik şubattan sonra yine 31'ine döner (0 = henüz taşınmadı).
    pub month_day: u32,
    /// Tekrar tarihleri bu saat diliminde hesaplanır (yaz saatinde de aynı yerel saat).
    pub tz: String,
    /// Katılımcı sınırı (0 = sınırsız). Rol slotu varsa kullanılmaz.
    pub limit: u32,
    pub waitlist: Vec<u64>,
    pub slots: Vec<Slot>,
    /// Sonraki tarihe taşındı, yeni duyurusu henüz gönderilmedi.
    pub unannounced: bool,
}

/// Rol slotu: "Tank:2" gibi adlandırılmış, sınırlı yer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Slot {
    pub name: String,
    pub max: u32,
    pub users: Vec<u64>,
    pub waitlist: Vec<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, poise::ChoiceParameter)]
pub enum Repeat {
    #[default]
    #[name = "Tekrarlanmaz"]
    Never,
    #[name = "Her gün"]
    Daily,
    #[name = "Her hafta"]
    Weekly,
    #[name = "İki haftada bir"]
    Biweekly,
    #[name = "Her ay"]
    Monthly,
}

impl Repeat {
    fn text(self) -> &'static str {
        match self {
            Self::Never => "",
            Self::Daily => "her gün",
            Self::Weekly => "her hafta",
            Self::Biweekly => "iki haftada bir",
            Self::Monthly => "her ay",
        }
    }

    /// iCal `RRULE` değeri.
    pub fn rrule(self) -> Option<&'static str> {
        match self {
            Self::Never => None,
            Self::Daily => Some("FREQ=DAILY"),
            Self::Weekly => Some("FREQ=WEEKLY"),
            Self::Biweekly => Some("FREQ=WEEKLY;INTERVAL=2"),
            Self::Monthly => Some("FREQ=MONTHLY"),
        }
    }

    /// `start`tan sonraki, `now`dan ileri ilk tarih (yerel saat korunur). Tekrarlanmazsa `None`.
    /// `month_day`: aylık tekrarda istenen gün; o ayda yoksa ayın son günü.
    fn next_after(self, start: i64, month_day: u32, tz: Tz, now: i64) -> Option<i64> {
        let step = |local: NaiveDateTime| match self {
            Self::Never => None,
            Self::Daily => Some(local + chrono::Duration::days(1)),
            Self::Weekly => Some(local + chrono::Duration::days(7)),
            Self::Biweekly => Some(local + chrono::Duration::days(14)),
            Self::Monthly => local.checked_add_months(chrono::Months::new(1)).map(|next| next.with_day(month_day).unwrap_or(next)),
        };
        let mut local = crate::tz::to_local(tz, start)?;
        for _ in 0..1000 {
            local = step(local)?;
            // Yaz saatine geçişte o saat yoksa bir saat sonrası.
            let unix = crate::tz::to_unix(tz, local).or_else(|| crate::tz::to_unix(tz, local + chrono::Duration::hours(1)))?;
            if unix > now {
                return Some(unix);
            }
        }
        None
    }
}

/// Zaman bulucu anketi: üyeler uyan tarihleri işaretler, düzenleyen en çok oyu alanı etkinliğe çevirir.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimePoll {
    pub id: u32,
    pub channel: u64,
    pub message: u64,
    pub title: String,
    pub host: u64,
    pub options: Vec<i64>,
    pub votes: Vec<Vec<u64>>,
    pub created: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventSettings {
    pub events: Vec<Event>,
    pub polls: Vec<TimePoll>,
    /// iCal bağlantısının gizli parçası (boşsa bağlantı kapalı).
    pub ical_token: String,
}

impl PluginConfig for EventSettings {
    const KEY: &'static str = "events";
}

impl EventSettings {
    pub fn next_id(&self) -> u32 {
        self.events.iter().map(|e| e.id).max().unwrap_or(0) + 1
    }

    /// Düğmesine basılan etkinlik. Numaralar yeniden kullanılır: süresi dolmuş etkinliğin eski mesajı, aynı numarayı
    /// alan yeni etkinliğe cevap yazmasın. (Daha yeni mesaj: taşınan etkinliğin henüz kaydedilmemiş duyurusu.)
    fn event_mut(&mut self, id: u32, message: MessageId) -> Option<&mut Event> {
        self.events.iter_mut().find(|e| e.id == id && e.message <= message.get())
    }

    fn poll_mut(&mut self, id: u32, message: MessageId) -> Option<&mut TimePoll> {
        self.polls.iter_mut().find(|p| p.id == id && p.message <= message.get())
    }

    pub fn next_poll_id(&self) -> u32 {
        self.polls.iter().map(|p| p.id).max().unwrap_or(0) + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Going,
    Maybe,
    Declined,
    Slot(usize),
}

impl Answer {
    fn code(self) -> String {
        match self {
            Self::Going => "g".to_owned(),
            Self::Maybe => "m".to_owned(),
            Self::Declined => "d".to_owned(),
            Self::Slot(i) => format!("s{i}"),
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        match code {
            "g" => Some(Self::Going),
            "m" => Some(Self::Maybe),
            "d" => Some(Self::Declined),
            _ => code.strip_prefix('s')?.parse().ok().filter(|i| *i < MAX_SLOTS).map(Self::Slot),
        }
    }
}

/// Butona basmanın sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Cevap kaydedildi.
    Saved,
    /// Yer yok: bekleme listesine girdi.
    Waitlisted,
    /// Aynı butona yeniden bastı: cevabı kalktı.
    Removed,
}

/// "Tank:2, Healer:2, DPS:6" → slotlar. Biçim bozuksa `None`.
pub fn parse_slots(raw: &str) -> Option<Vec<Slot>> {
    let mut slots: Vec<Slot> = Vec::new();
    for part in raw.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let (name, max) = part.rsplit_once(':')?;
        let name: String = name.trim().chars().take(30).collect();
        let max: u32 = max.trim().parse().ok().filter(|m| (1..=100).contains(m))?;
        if name.is_empty() || slots.iter().any(|s| s.name.to_lowercase() == name.to_lowercase()) {
            return None;
        }
        slots.push(Slot { name, max, ..Slot::default() });
    }
    (1..=MAX_SLOTS).contains(&slots.len()).then_some(slots)
}

impl Event {
    /// Üyenin cevabını kaydeder (önceki cevabı silinir). Aynı cevaba yeniden basarsa cevabı kalkar.
    /// İkinci değer: boşalan yere bekleme listesinden geçen üyeler.
    pub fn answer(&mut self, user: u64, answer: Answer) -> (Outcome, Vec<u64>) {
        // Eski düzene ait buton (slot kaldırılmış / eklenmiş): yok sayılır.
        if matches!(answer, Answer::Slot(i) if i >= self.slots.len()) || (answer == Answer::Going && !self.slots.is_empty()) {
            return (Outcome::Removed, Vec::new());
        }
        let had_same = match answer {
            Answer::Going => self.going.contains(&user) || self.waitlist.contains(&user),
            Answer::Maybe => self.maybe.contains(&user),
            Answer::Declined => self.declined.contains(&user),
            Answer::Slot(i) => self.slots[i].users.contains(&user) || self.slots[i].waitlist.contains(&user),
        };
        for list in [&mut self.going, &mut self.maybe, &mut self.declined, &mut self.waitlist] {
            list.retain(|u| *u != user);
        }
        for slot in &mut self.slots {
            slot.users.retain(|u| *u != user);
            slot.waitlist.retain(|u| *u != user);
        }
        let outcome = if had_same {
            Outcome::Removed
        } else {
            match answer {
                Answer::Going if self.limit > 0 && self.going.len() >= self.limit as usize => {
                    self.waitlist.push(user);
                    Outcome::Waitlisted
                }
                Answer::Going => {
                    self.going.push(user);
                    Outcome::Saved
                }
                Answer::Maybe => {
                    self.maybe.push(user);
                    Outcome::Saved
                }
                Answer::Declined => {
                    self.declined.push(user);
                    Outcome::Saved
                }
                Answer::Slot(i) if self.slots[i].users.len() >= self.slots[i].max as usize => {
                    self.slots[i].waitlist.push(user);
                    Outcome::Waitlisted
                }
                Answer::Slot(i) => {
                    self.slots[i].users.push(user);
                    Outcome::Saved
                }
            }
        };
        (outcome, self.promote())
    }

    /// Boş yerlere bekleme listesinin başındakileri alır.
    fn promote(&mut self) -> Vec<u64> {
        let mut promoted = Vec::new();
        while self.limit > 0 && self.going.len() < self.limit as usize && !self.waitlist.is_empty() {
            let user = self.waitlist.remove(0);
            self.going.push(user);
            promoted.push(user);
        }
        for slot in &mut self.slots {
            while slot.users.len() < slot.max as usize && !slot.waitlist.is_empty() {
                let user = slot.waitlist.remove(0);
                slot.users.push(user);
                promoted.push(user);
            }
        }
        promoted
    }

    /// Hatırlatma zamanı geldi mi?
    fn due(&self, now: i64) -> bool {
        !self.reminded && self.start > now && self.start - now <= REMIND_BEFORE_SECS
    }

    fn old(&self, now: i64) -> bool {
        now - self.start > FORGET_AFTER_SECS
    }

    /// Katılanlar (slotlar dahil).
    pub fn attendees(&self) -> Vec<u64> {
        let mut all = self.going.clone();
        for slot in &self.slots {
            all.extend(&slot.users);
        }
        all
    }

    /// Tekrarlanan etkinliği bir sonraki tarihe taşır: cevaplar sıfırlanır, slot adları kalır. Tekrarlanmazsa `false`.
    pub fn roll_forward(&mut self, now: i64) -> bool {
        let tz = crate::tz::parse(&self.tz).unwrap_or(crate::tz::DEFAULT);
        if self.month_day == 0 {
            self.month_day = crate::tz::to_local(tz, self.start).map_or(0, |local| local.day());
        }
        let Some(next) = self.repeat.next_after(self.start, self.month_day, tz, now) else {
            return false;
        };
        self.start = next;
        self.reminded = false;
        self.unannounced = true;
        self.going.clear();
        self.maybe.clear();
        self.declined.clear();
        self.waitlist.clear();
        for slot in &mut self.slots {
            slot.users.clear();
            slot.waitlist.clear();
        }
        true
    }

    pub fn embed(&self) -> CreateEmbed {
        let names = |list: &[u64]| {
            if list.is_empty() {
                "—".to_owned()
            } else {
                let shown: Vec<String> = list.iter().take(20).map(|u| format!("<@{u}>")).collect();
                let more = list.len().saturating_sub(20);
                shown.join(" ") + &if more > 0 { format!(" +{more}") } else { String::new() }
            }
        };
        let mut text = format!("🗓️ <t:{0}:F> (<t:{0}:R>)", self.start);
        if self.repeat != Repeat::Never {
            text.push_str(&format!("\n🔁 Tekrar: **{}**", self.repeat.text()));
        }
        if let Some(description) = self.description.as_deref().filter(|d| !d.trim().is_empty()) {
            text.push_str("\n\n");
            text.push_str(description);
        }
        let mut embed = CreateEmbed::new().title(format!("📅 {}", self.title)).description(text).colour(serenity::Colour::from_rgb(88, 101, 242));
        if self.slots.is_empty() {
            let count = if self.limit > 0 { format!("{}/{}", self.going.len(), self.limit) } else { self.going.len().to_string() };
            embed = embed.field(format!("✅ Katılıyor ({count})"), names(&self.going), false);
            if !self.waitlist.is_empty() {
                embed = embed.field(format!("⏳ Bekleme listesi ({})", self.waitlist.len()), names(&self.waitlist), false);
            }
        } else {
            for slot in &self.slots {
                let mut value = names(&slot.users);
                if !slot.waitlist.is_empty() {
                    value.push_str(&format!("\n⏳ Sırada: {}", names(&slot.waitlist)));
                }
                embed = embed.field(format!("🎯 {} ({}/{})", slot.name, slot.users.len(), slot.max), value, true);
            }
        }
        embed
            .field(format!("🤔 Belki ({})", self.maybe.len()), names(&self.maybe), true)
            .field(format!("❌ Katılmıyor ({})", self.declined.len()), names(&self.declined), true)
            .footer(CreateEmbedFooter::new(format!("Etkinlik #{} · Başlamadan 15 dk önce katılacaklara hatırlatılır", self.id)))
    }

    pub fn buttons(&self) -> Vec<CreateActionRow> {
        let button = |answer: Answer, label: &str, style: ButtonStyle| CreateButton::new(format!("{PREFIX}{}:{}", self.id, answer.code())).label(label).style(style);
        let others = [button(Answer::Maybe, "Belki", ButtonStyle::Secondary), button(Answer::Declined, "Katılmıyorum", ButtonStyle::Danger)];
        if self.slots.is_empty() {
            let mut row = vec![button(Answer::Going, "Katılıyorum", ButtonStyle::Success)];
            row.extend(others);
            return vec![CreateActionRow::Buttons(row)];
        }
        let slots = self.slots.iter().enumerate().map(|(i, s)| button(Answer::Slot(i), &s.name, ButtonStyle::Success)).collect();
        vec![CreateActionRow::Buttons(slots), CreateActionRow::Buttons(others.to_vec())]
    }
}

/// "25.12.2026 21:30" ya da "25.12 21:30" (`tz` saatiyle) → Unix saniyesi. `today`: yılsız yazımda kullanılacak tarih.
pub fn parse_time(raw: &str, today: NaiveDate, tz: Tz) -> Option<i64> {
    let raw = raw.trim().replace(['/', '-'], ".");
    let local = NaiveDateTime::parse_from_str(&raw, "%d.%m.%Y %H:%M").ok().or_else(|| {
        // Yıl yazılmadıysa: bu yıl; tarih geçmişse gelecek yıl.
        let this_year = NaiveDateTime::parse_from_str(&format!("{raw} {}", today.year()), "%d.%m %H:%M %Y").ok()?;
        if this_year.date() >= today {
            Some(this_year)
        } else {
            NaiveDateTime::parse_from_str(&format!("{raw} {}", today.year() + 1), "%d.%m %H:%M %Y").ok()
        }
    })?;
    crate::tz::to_unix(tz, local)
}

/// Başlangıç zamanı kabul edilebilir mi? (gelecekte ve en fazla bir yıl sonra)
pub fn valid_start(start: i64, now: i64) -> bool {
    start > now + 60 && start - now <= MAX_AHEAD_SECS
}

/// "25.12 20:00, 26.12 21:00" → zamanlar (sıralı, tekrarsız). Biri okunamaz ya da geçersizse o metin `Err` olur.
pub fn parse_options(raw: &str, today: NaiveDate, tz: Tz, now: i64) -> Result<Vec<i64>, String> {
    let mut options = Vec::new();
    for part in raw.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        match parse_time(part, today, tz).filter(|t| valid_start(*t, now)) {
            Some(t) => options.push(t),
            None => return Err(part.chars().take(30).collect()),
        }
    }
    options.sort_unstable();
    options.dedup();
    Ok(options)
}

/// Etkinlik mesajını gönderir ve kaydeder (`id`, `channel`, `message` burada doldurulur). Hata metni kullanıcıya gösterilir.
pub async fn create(
    http: &serenity::Http,
    db: &PgPool,
    settings: &PluginSettings,
    guild_id: GuildId,
    channel: ChannelId,
    mut event: Event,
    discord_event: bool,
) -> Result<(u32, Option<String>), &'static str> {
    let current = settings.get::<EventSettings>(db, guild_id).await.map_err(|_| "Etkinlikler okunamadı.")?;
    if current.events.len() >= MAX_EVENTS {
        return Err("Aynı anda en fazla 20 etkinlik olabilir; eskilerden iptal et.");
    }
    event.id = current.next_id();
    event.channel = channel.get();
    // Açıklamadaki etiketler kimseyi bildirmez.
    let message = CreateMessage::new().embed(event.embed()).components(event.buttons()).allowed_mentions(CreateAllowedMentions::new());
    let sent = channel.send_message(http, message).await.map_err(|_| "Etkinlik mesajı gönderilemedi; botun o kanalda mesaj gönderme ve bağlantı yerleştirme izni olmalı.")?;
    event.message = sent.id.get();
    let id = event.id;
    // Discord'un kendi etkinlik listesine de eklenir (üyeler "İlgileniyorum" der, Discord kendisi hatırlatır).
    let mut note = None;
    if discord_event {
        match create_discord_event(http, guild_id, &event, &sent.link()).await {
            Ok(created) => event.discord_event = Some(created.get()),
            Err(e) => {
                warn!(guild = %guild_id, error = %e, "Discord etkinliği oluşturulamadı");
                note = Some("Discord etkinlik listesine eklenemedi; botun 'Etkinlik Oluştur' izni olmalı.".to_owned());
            }
        }
    }
    let discord = event.discord_event;
    if let Err(e) = settings.update(db, guild_id, |s: &mut EventSettings| s.events.push(event)).await {
        warn!(guild = %guild_id, error = ?e, "Etkinlik kaydedilemedi, duyurusu siliniyor");
        // Kaydı olmayan duyurunun düğmeleri çalışmazdı.
        crate::net::twice(|| sent.delete(http)).await.unwrap_or_else(|e| warn!(guild = %guild_id, error = %e, "Etkinlik duyurusu silinemedi"));
        delete_discord_event(http, guild_id, discord).await;
        return Err("Etkinlik kaydedilemedi; biraz sonra tekrar dene.");
    }
    Ok((id, note))
}

async fn create_discord_event(http: &serenity::Http, guild_id: GuildId, event: &Event, link: &str) -> anyhow::Result<ScheduledEventId> {
    let start = serenity::Timestamp::from_unix_timestamp(event.start)?;
    let end = serenity::Timestamp::from_unix_timestamp(event.start + DISCORD_EVENT_LENGTH_SECS)?;
    let mut builder = CreateScheduledEvent::new(ScheduledEventType::External, event.title.chars().take(100).collect::<String>(), start)
        .end_time(end)
        .location(link.chars().take(100).collect::<String>())
        .audit_log_reason("/etkinlik oluştur");
    if let Some(description) = event.description.as_deref().filter(|d| !d.trim().is_empty()) {
        builder = builder.description(description.chars().take(1000).collect::<String>());
    }
    Ok(guild_id.create_scheduled_event(http, builder).await?.id)
}

async fn delete_discord_event(http: &serenity::Http, guild_id: GuildId, event: Option<u64>) {
    let Some(id) = event.filter(|id| *id != 0).map(ScheduledEventId::new) else { return };
    if let Err(e) = crate::net::twice(|| guild_id.delete_scheduled_event(http, id)).await {
        warn!(guild = %guild_id, error = %e, "Discord etkinliği silinemedi (elle silinmiş olabilir)");
    }
}

/// Etkinliği iptal eder: kaydı siler, mesajı "iptal edildi" olarak günceller.
pub async fn cancel(http: &serenity::Http, db: &PgPool, settings: &PluginSettings, guild_id: GuildId, id: u32) -> anyhow::Result<bool> {
    let removed = settings
        .update(db, guild_id, |s: &mut EventSettings| s.events.iter().position(|e| e.id == id).map(|position| s.events.remove(position)))
        .await?;
    let Some(event) = removed else { return Ok(false) };
    delete_discord_event(http, guild_id, event.discord_event).await;
    let embed = CreateEmbed::new().title(format!("🚫 İptal edildi: {}", event.title)).colour(serenity::Colour::DARK_GREY);
    let edit = EditMessage::new().embed(embed).components(Vec::new());
    let (channel, message) = (ChannelId::new(event.channel.max(1)), MessageId::new(event.message.max(1)));
    if let Err(e) = crate::net::twice(|| channel.edit_message(http, message, edit.clone())).await {
        warn!(guild = %guild_id, error = %e, "Etkinlik mesajı güncellenemedi (silinmiş olabilir)");
    }
    Ok(true)
}

pub async fn handle_component(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let reply = |text: &'static str| CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content(text).ephemeral(true));
    let parsed = interaction.data.custom_id.strip_prefix(PREFIX).and_then(|rest| rest.split_once(':')).and_then(|(id, code)| Some((id.parse::<u32>().ok()?, Answer::from_code(code)?)));
    let (Some(guild_id), Some((id, answer))) = (interaction.guild_id, parsed) else {
        return Ok(());
    };
    let saved = data
        .settings
        .update(&data.db, guild_id, |s: &mut EventSettings| {
            let event = s.event_mut(id, interaction.message.id)?;
            Some((event.answer(interaction.user.id.get(), answer), event.clone()))
        })
        .await?;
    let Some(((outcome, promoted), event)) = saved else {
        interaction.create_response(&ctx.http, reply("Bu etkinlik sona ermiş ya da iptal edilmiş.")).await?;
        return Ok(());
    };
    let (embed, buttons, title) = (event.embed(), event.buttons(), event.title);
    // Mesaj yerinde güncellenir; bekleme listesine girene ayrıca yalnızca ona görünen not gider.
    let update = CreateInteractionResponseMessage::new().embed(embed).components(buttons);
    interaction.create_response(&ctx.http, CreateInteractionResponse::UpdateMessage(update)).await?;
    if outcome == Outcome::Waitlisted {
        let note = serenity::CreateInteractionResponseFollowup::new().content("⏳ Yer dolu; bekleme listesine alındın. Yer açılınca otomatik katılımcı olursun.").ephemeral(true);
        // Not gönderilemese de aşağıdaki "yer açıldı" bildirimi gitmeli.
        if let Err(e) = interaction.create_followup(&ctx.http, note).await {
            warn!(guild = %guild_id, error = %e, "Bekleme listesi notu gönderilemedi");
        }
    }
    if !promoted.is_empty() {
        let users: Vec<UserId> = promoted.iter().map(|u| UserId::new(*u)).collect();
        let mentions: Vec<String> = users.iter().map(|u| format!("<@{u}>")).collect();
        let text = format!("🎟️ {}: yer açıldı, **{title}** etkinliğine katılımcı olarak geçtin.", mentions.join(" "));
        let message = CreateMessage::new().content(text).allowed_mentions(CreateAllowedMentions::new().users(users));
        if let Err(e) = interaction.channel_id.send_message(&ctx.http, message).await {
            warn!(guild = %guild_id, error = %e, "Bekleme listesi bildirimi gönderilemedi");
        }
    }
    Ok(())
}

impl TimePoll {
    fn stale(&self, now: i64) -> bool {
        now - self.created > POLL_TTL_SECS
    }

    pub fn embed(&self) -> CreateEmbed {
        let lines: Vec<String> = self
            .options
            .iter()
            .enumerate()
            .map(|(i, t)| format!("**{}.** <t:{t}:F> — {} oy", i + 1, self.votes.get(i).map_or(0, Vec::len)))
            .collect();
        CreateEmbed::new()
            .title(format!("🗳️ Zaman seçimi: {}", self.title))
            .description(format!("Sana uyan bütün zamanları işaretle (saatler senin saat diliminde görünür).\n\n{}", lines.join("\n")))
            .colour(serenity::Colour::from_rgb(88, 101, 242))
            .footer(CreateEmbedFooter::new(format!("Anket #{} · Düzenleyen en çok oyu alanı etkinliğe çevirir · 14 gün açık", self.id)))
    }

    pub fn buttons(&self) -> Vec<CreateActionRow> {
        let buttons: Vec<CreateButton> = (0..self.options.len())
            .map(|i| CreateButton::new(format!("{POLL_PREFIX}{}:{i}", self.id)).label((i + 1).to_string()).style(ButtonStyle::Secondary))
            .collect();
        let mut rows: Vec<CreateActionRow> = buttons.chunks(5).map(|c| CreateActionRow::Buttons(c.to_vec())).collect();
        rows.push(CreateActionRow::Buttons(vec![CreateButton::new(format!("{POLL_PREFIX}{}:ok", self.id)).label("📅 Etkinliğe çevir").style(ButtonStyle::Primary)]));
        rows
    }

    /// Oyu açar/kapatır. Seçenek yoksa `false`.
    pub fn toggle(&mut self, option: usize, user: u64) -> bool {
        self.votes.resize(self.options.len(), Vec::new());
        let Some(votes) = self.votes.get_mut(option) else { return false };
        if let Some(position) = votes.iter().position(|u| *u == user) {
            votes.remove(position);
        } else {
            votes.push(user);
        }
        true
    }

    /// En çok oy alan seçenek (eşitlikte en erken); hiç oy yoksa `None`.
    pub fn winner(&self) -> Option<usize> {
        let count = |i: usize| self.votes.get(i).map_or(0, Vec::len);
        let best = (0..self.options.len()).max_by_key(|i| (count(*i), std::cmp::Reverse(*i)))?;
        (count(best) > 0).then_some(best)
    }
}

/// Anketi bu kanala gönderir ve kaydeder.
pub async fn create_poll(http: &serenity::Http, db: &PgPool, settings: &PluginSettings, guild_id: GuildId, channel: ChannelId, mut poll: TimePoll) -> Result<u32, &'static str> {
    let current = settings.get::<EventSettings>(db, guild_id).await.map_err(|_| "Anketler okunamadı.")?;
    if current.polls.len() >= MAX_POLLS {
        return Err("Aynı anda en fazla 10 zaman anketi olabilir.");
    }
    poll.id = current.next_poll_id();
    poll.channel = channel.get();
    poll.votes = vec![Vec::new(); poll.options.len()];
    let message = CreateMessage::new().embed(poll.embed()).components(poll.buttons()).allowed_mentions(CreateAllowedMentions::new());
    let sent = channel.send_message(http, message).await.map_err(|_| "Anket gönderilemedi; botun bu kanalda mesaj gönderme izni olmalı.")?;
    poll.message = sent.id.get();
    let id = poll.id;
    if let Err(e) = settings.update(db, guild_id, |s: &mut EventSettings| s.polls.push(poll)).await {
        warn!(guild = %guild_id, error = ?e, "Zaman anketi kaydedilemedi, mesajı siliniyor");
        crate::net::twice(|| sent.delete(http)).await.unwrap_or_else(|e| warn!(guild = %guild_id, error = %e, "Anket mesajı silinemedi"));
        return Err("Anket kaydedilemedi; biraz sonra tekrar dene.");
    }
    Ok(id)
}

pub async fn handle_poll(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let private = |text: &str| CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content(text).ephemeral(true));
    let parsed = interaction.data.custom_id.strip_prefix(POLL_PREFIX).and_then(|rest| rest.split_once(':')).and_then(|(id, rest)| Some((id.parse::<u32>().ok()?, rest.to_owned())));
    let (Some(guild_id), Some((id, action))) = (interaction.guild_id, parsed) else {
        return Ok(());
    };
    let user = interaction.user.id.get();
    let option = action.parse::<usize>().ok();
    let saved = data
        .settings
        .update(&data.db, guild_id, |s: &mut EventSettings| {
            let poll = s.poll_mut(id, interaction.message.id)?;
            if let Some(option) = option {
                poll.toggle(option, user);
            }
            Some(poll.clone())
        })
        .await?;
    let Some(poll) = saved else {
        interaction.create_response(&ctx.http, private("Bu anket kapanmış.")).await?;
        return Ok(());
    };
    if action != "ok" {
        let update = CreateInteractionResponseMessage::new().embed(poll.embed()).components(poll.buttons());
        interaction.create_response(&ctx.http, CreateInteractionResponse::UpdateMessage(update)).await?;
        return Ok(());
    }
    let manager = interaction.member.as_ref().and_then(|m| m.permissions).is_some_and(|p| p.manage_events());
    if poll.host != user && !manager {
        interaction.create_response(&ctx.http, private("Anketi yalnızca açan kişi ya da etkinlik yöneticileri etkinliğe çevirebilir.")).await?;
        return Ok(());
    }
    let Some(best) = poll.winner() else {
        interaction.create_response(&ctx.http, private("Henüz kimse oy vermedi.")).await?;
        return Ok(());
    };
    let start = poll.options[best];
    if !valid_start(start, serenity::Timestamp::now().unix_timestamp()) {
        interaction.create_response(&ctx.http, private("En çok oyu alan zaman geçmiş; yeni bir anket aç.")).await?;
        return Ok(());
    }
    interaction.defer_ephemeral(&ctx.http).await?;
    // Kazanan zamana oy verenler doğrudan katılımcı olur.
    let going = poll.votes.get(best).cloned().unwrap_or_default();
    let event = Event { title: poll.title.clone(), start, host: poll.host, going, tz: crate::tz::DEFAULT.name().to_owned(), ..Event::default() };
    let text = match create(&ctx.http, &data.db, &data.settings, guild_id, ChannelId::new(poll.channel.max(1)), event, true).await {
        Ok((event_id, _)) => {
            data.settings.update(&data.db, guild_id, |s: &mut EventSettings| s.polls.retain(|p| p.id != id)).await?;
            let embed = poll.embed().title(format!("✅ Etkinliğe çevrildi: {}", poll.title)).colour(serenity::Colour::DARK_GREEN);
            let edit = EditMessage::new().embed(embed).components(Vec::new());
            if let Err(e) = ChannelId::new(poll.channel.max(1)).edit_message(&ctx.http, MessageId::new(poll.message.max(1)), edit).await {
                warn!(guild = %guild_id, error = %e, "Anket mesajı güncellenemedi");
            }
            format!("✅ Etkinlik #{event_id} oluşturuldu: <t:{start}:F>. Bu zamana oy verenler katılımcı olarak eklendi.")
        }
        Err(problem) => format!("❌ {problem}"),
    };
    interaction.edit_response(&ctx.http, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

/// Sonraki tarihe taşınan etkinliğin yeni duyurusunu gönderir, eskisini kapatır; Discord kopyası varsa yenisini açar.
/// Geçici hatada etkinlik yeniden "duyurulmadı" sayılır ve sonraki turda denenir.
async fn repost(http: &serenity::Http, db: &PgPool, settings: &PluginSettings, guild_id: GuildId, event: &Event) {
    let channel = ChannelId::new(event.channel.max(1));
    let message = CreateMessage::new().embed(event.embed()).components(event.buttons()).allowed_mentions(CreateAllowedMentions::new());
    let sent = channel.send_message(http, message).await;
    if let Err(e) = &sent {
        warn!(guild = %guild_id, event = event.id, error = %e, "Tekrarlanan etkinlik duyurusu gönderilemedi");
        if !crate::net::refused(e) {
            change_event(db, settings, guild_id, event.id, |e| e.unannounced = true).await;
            return;
        }
    }
    let closed = EditMessage::new().components(Vec::new());
    if let Err(e) = crate::net::twice(|| channel.edit_message(http, MessageId::new(event.message.max(1)), closed.clone())).await {
        warn!(guild = %guild_id, error = %e, "Eski etkinlik duyurusu kapatılamadı");
    }
    let Ok(sent) = sent else { return };
    let mut copy = None;
    if event.discord_event.is_some() {
        match create_discord_event(http, guild_id, event, &sent.link()).await {
            Ok(id) => copy = Some(id.get()),
            Err(e) => warn!(guild = %guild_id, event = event.id, error = %e, "Tekrarlanan etkinliğin Discord kopyası açılamadı"),
        }
    }
    change_event(db, settings, guild_id, event.id, |e| {
        e.message = sent.id.get();
        e.discord_event = copy;
    })
    .await;
}

async fn change_event(db: &PgPool, settings: &PluginSettings, guild_id: GuildId, id: u32, change: impl FnOnce(&mut Event)) {
    let done = settings.update(db, guild_id, |s: &mut EventSettings| s.events.iter_mut().find(|e| e.id == id).map(change)).await;
    if let Err(e) = done {
        warn!(guild = %guild_id, event = id, error = ?e, "Etkinlik kaydedilemedi");
    }
}

/// Hatırlatması ve yeni duyurusu gönderilecek etkinlikler; ikisi de gönderilmiş sayılır. Eskiler silinir, tekrarlananlar
/// sonraki tarihe taşınır.
fn take_due(settings: &mut EventSettings, now: i64) -> (Vec<Event>, Vec<Event>) {
    settings.polls.retain(|p| !p.stale(now));
    settings.events.retain_mut(|e| !e.old(now) || e.roll_forward(now));
    let (mut reminders, mut fresh) = (Vec::new(), Vec::new());
    for event in &mut settings.events {
        if event.due(now) {
            event.reminded = true;
            reminders.push(event.clone());
        }
        if std::mem::take(&mut event.unannounced) {
            fresh.push(event.clone());
        }
    }
    (reminders, fresh)
}

/// Hatırlatmaları gönderir ve geçmiş etkinlikleri temizler.
pub fn spawn(ctx: serenity::Context, db: PgPool, settings: PluginSettings) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            crate::supervise::round("etkinlik hatırlatmaları", std::time::Duration::from_secs(300), async {
                let now = serenity::Timestamp::now().unix_timestamp();
                for guild_id in ctx.cache.guilds() {
                    let Ok(current) = settings.get::<EventSettings>(&db, guild_id).await else { continue };
                    if !current.events.iter().any(|e| e.due(now) || e.old(now) || e.unannounced) && !current.polls.iter().any(|p| p.stale(now)) {
                        continue;
                    }
                    // Önce "gönderildi" yazılır: gönderim uzun sürse bile iki kez hatırlatılmaz.
                    let (reminders, fresh) = match settings.update(&db, guild_id, |s: &mut EventSettings| take_due(s, now)).await {
                        Ok(taken) => taken,
                        Err(e) => {
                            warn!(guild = %guild_id, error = ?e, "Etkinlik durumu kaydedilemedi");
                            continue;
                        }
                    };
                    for event in fresh {
                        repost(&ctx.http, &db, &settings, guild_id, &event).await;
                    }
                    for event in reminders {
                        let users: Vec<UserId> = event.attendees().iter().take(MAX_PINGS).filter(|u| **u != 0).map(|u| UserId::new(*u)).collect();
                        let mentions: Vec<String> = users.iter().map(|u| format!("<@{u}>")).collect();
                        let text = format!("⏰ **{}** <t:{}:R> başlıyor! {}", event.title, event.start, mentions.join(" "));
                        let message = CreateMessage::new().content(text.chars().take(1900).collect::<String>()).allowed_mentions(CreateAllowedMentions::new().users(users));
                        match ChannelId::new(event.channel.max(1)).send_message(&ctx.http, message).await {
                            Ok(_) => info!(guild = %guild_id, event = event.id, "Etkinlik hatırlatıldı"),
                            Err(e) => {
                                warn!(guild = %guild_id, event = event.id, error = %e, "Etkinlik hatırlatması gönderilemedi");
                                if !crate::net::refused(&e) {
                                    change_event(&db, &settings, guild_id, event.id, |e| e.reminded = false).await;
                                }
                            }
                        }
                    }
                }
            })
            .await;
        }
    });
}

/// iCal metninde özel karakterler kaçırılır.
fn ical_text(text: &str) -> String {
    text.replace('\\', "\\\\").replace(';', "\\;").replace(',', "\\,").replace('\r', "").replace('\n', "\\n")
}

/// RFC 5545: satırlar 75 baytı geçmez, devamı boşlukla başlayan satıra geçer.
fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in line.chars() {
        if used + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            used = 1;
        }
        out.push(c);
        used += c.len_utf8();
    }
    out.push_str("\r\n");
    out
}

fn ical_time(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0).map(|d| d.format("%Y%m%dT%H%M%SZ").to_string()).unwrap_or_default()
}

/// Sunucunun etkinlik takvimi (iCal). Google Takvim, Outlook ve Apple Takvim bu bağlantıya abone olabilir.
pub fn ical(guild_id: GuildId, guild_name: &str, settings: &EventSettings, now: i64) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        "PRODID:-//AxBot//Etkinlikler//TR".to_owned(),
        "CALSCALE:GREGORIAN".to_owned(),
        format!("X-WR-CALNAME:{}", ical_text(&format!("{guild_name} etkinlikleri"))),
    ];
    for event in &settings.events {
        lines.push("BEGIN:VEVENT".to_owned());
        lines.push(format!("UID:axbot-{guild_id}-{}@axbot", event.id));
        lines.push(format!("DTSTAMP:{}", ical_time(now)));
        lines.push(format!("DTSTART:{}", ical_time(event.start)));
        lines.push(format!("DTEND:{}", ical_time(event.start + DISCORD_EVENT_LENGTH_SECS)));
        lines.push(format!("SUMMARY:{}", ical_text(&event.title)));
        if let Some(description) = event.description.as_deref().filter(|d| !d.trim().is_empty()) {
            lines.push(format!("DESCRIPTION:{}", ical_text(description)));
        }
        lines.push(format!("URL:https://discord.com/channels/{guild_id}/{}/{}", event.channel, event.message));
        if let Some(rule) = event.repeat.rrule() {
            lines.push(format!("RRULE:{rule}"));
        }
        lines.push("END:VEVENT".to_owned());
    }
    lines.push("END:VCALENDAR".to_owned());
    lines.iter().map(|l| fold(l)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> anyhow::Result<NaiveDate> {
        NaiveDate::from_ymd_opt(y, m, d).ok_or_else(|| anyhow::anyhow!("geçersiz tarih"))
    }

    const TR: Tz = crate::tz::DEFAULT;

    #[test]
    fn parses_turkish_times() -> anyhow::Result<()> {
        let today = day(2026, 10, 11)?;
        // 25.12.2026 21:30 Türkiye = 18:30 UTC.
        let expected = day(2026, 12, 25)?.and_hms_opt(18, 30, 0).map(|t| t.and_utc().timestamp());
        assert_eq!(parse_time("25.12.2026 21:30", today, TR), expected);
        assert_eq!(parse_time(" 25/12/2026 21:30 ", today, TR), expected);
        assert_eq!(parse_time("25.12 21:30", today, TR), expected);
        // Yılsız ve tarihi geçmiş: gelecek yıl.
        let next_year = day(2027, 1, 5)?.and_hms_opt(17, 0, 0).map(|t| t.and_utc().timestamp());
        assert_eq!(parse_time("05.01 20:00", today, TR), next_year);
        for bad in ["yarın akşam", "32.01.2027 10:00", "25.12.2026", "25.12.2026 25:00", ""] {
            assert_eq!(parse_time(bad, today, TR), None, "{bad}");
        }
        // Berlin kışın UTC+1: 21:30 → 20:30 UTC.
        let berlin = day(2026, 12, 25)?.and_hms_opt(20, 30, 0).map(|t| t.and_utc().timestamp());
        assert_eq!(parse_time("25.12.2026 21:30", today, chrono_tz::Europe::Berlin), berlin);
        Ok(())
    }

    #[test]
    fn start_must_be_in_the_near_future() {
        assert!(valid_start(1_000_000, 0));
        assert!(!valid_start(30, 0));
        assert!(!valid_start(-5, 0));
        assert!(!valid_start(MAX_AHEAD_SECS + 100, 0));
    }

    #[test]
    fn one_answer_per_member_and_toggle() {
        let mut event = Event::default();
        assert_eq!(event.answer(1, Answer::Going).0, Outcome::Saved);
        assert_eq!(event.answer(2, Answer::Going).0, Outcome::Saved);
        assert_eq!(event.answer(1, Answer::Maybe).0, Outcome::Saved);
        assert_eq!((event.going.clone(), event.maybe.clone()), (vec![2], vec![1]));
        // Aynı butona yeniden basmak cevabı kaldırır.
        assert_eq!(event.answer(1, Answer::Maybe).0, Outcome::Removed);
        assert!(event.maybe.is_empty());
        assert_eq!(event.answer(2, Answer::Declined).0, Outcome::Saved);
        assert_eq!((event.going.len(), event.declined.clone()), (0, vec![2]));
        assert_eq!(EventSettings { events: vec![Event { id: 4, ..Event::default() }], ..EventSettings::default() }.next_id(), 5);
        assert_eq!(Answer::from_code(&Answer::Slot(3).code()), Some(Answer::Slot(3)));
        assert_eq!(Answer::from_code("s9"), None);
    }

    #[test]
    fn limit_and_waitlist_promote_in_order() {
        let mut event = Event { limit: 2, ..Event::default() };
        event.answer(1, Answer::Going);
        event.answer(2, Answer::Going);
        assert_eq!(event.answer(3, Answer::Going), (Outcome::Waitlisted, vec![]));
        assert_eq!(event.answer(4, Answer::Going).0, Outcome::Waitlisted);
        // 1 vazgeçer: sıradaki 3 katılımcı olur.
        assert_eq!(event.answer(1, Answer::Declined), (Outcome::Saved, vec![3]));
        assert_eq!((event.going.clone(), event.waitlist.clone()), (vec![2, 3], vec![4]));
        // Bekleyen kendi butonuna yeniden basarsa listeden çıkar.
        assert_eq!(event.answer(4, Answer::Going).0, Outcome::Removed);
        assert!(event.waitlist.is_empty());
    }

    #[test]
    fn role_slots() {
        assert_eq!(parse_slots("Tank:1, Şifacı:2").map(|s| s.len()), Some(2));
        for bad in ["", "Tank", "Tank:0", "Tank:1,tank:2", "a:1,b:1,c:1,d:1,e:1,f:1"] {
            assert!(parse_slots(bad).is_none(), "{bad}");
        }
        let mut event = Event { slots: parse_slots("Tank:1, DPS:2").unwrap_or_default(), ..Event::default() };
        assert_eq!(event.answer(1, Answer::Slot(0)).0, Outcome::Saved);
        assert_eq!(event.answer(2, Answer::Slot(0)).0, Outcome::Waitlisted);
        // Slotlu etkinlikte düz "Katılıyorum" yok sayılır.
        assert_eq!(event.answer(3, Answer::Going).0, Outcome::Removed);
        assert_eq!(event.answer(1, Answer::Slot(1)), (Outcome::Saved, vec![2]));
        assert_eq!(event.attendees(), vec![2, 1]);
        assert_eq!(event.buttons().len(), 2);
    }

    #[test]
    fn repeats_keep_local_time_across_dst() -> anyhow::Result<()> {
        let berlin = chrono_tz::Europe::Berlin;
        // 21.03.2027 20:00 Berlin (kış) → bir hafta sonra yaz saati, yine 20:00 yerel.
        let start = crate::tz::to_unix(berlin, day(2027, 3, 21)?.and_hms_opt(20, 0, 0).unwrap_or_default()).unwrap_or_default();
        let next = Repeat::Weekly.next_after(start, 0, berlin, start).unwrap_or_default();
        assert_eq!(crate::tz::to_local(berlin, next).map(|t| t.format("%d.%m %H:%M").to_string()), Some("28.03 20:00".to_owned()));
        // Birkaç tekrar kaçırılmışsa doğrudan şimdiden sonraki ilk tarihe atlanır.
        let late = Repeat::Daily.next_after(start, 0, berlin, start + 3 * 86_400 + 60).unwrap_or_default();
        assert_eq!(late - start, 4 * 86_400);
        assert_eq!(Repeat::Never.next_after(start, 0, berlin, start), None);
        let mut event = Event { start, repeat: Repeat::Monthly, tz: "Europe/Berlin".to_owned(), going: vec![1], reminded: true, ..Event::default() };
        assert!(event.roll_forward(start + 10));
        assert!(event.going.is_empty() && !event.reminded);
        Ok(())
    }

    #[test]
    fn monthly_event_returns_to_its_day() -> anyhow::Result<()> {
        let at = |y, m, d| anyhow::Ok(crate::tz::to_unix(TR, day(y, m, d)?.and_hms_opt(20, 0, 0).unwrap_or_default()).unwrap_or_default());
        let mut event = Event { start: at(2027, 1, 31)?, repeat: Repeat::Monthly, tz: TR.name().to_owned(), ..Event::default() };
        for expected in [at(2027, 2, 28)?, at(2027, 3, 31)?, at(2027, 4, 30)?, at(2027, 5, 31)?] {
            assert!(event.roll_forward(event.start + 10));
            assert_eq!(event.start, expected);
        }
        Ok(())
    }

    #[test]
    fn old_message_does_not_answer_a_new_event() {
        let mut settings = EventSettings {
            events: vec![Event { id: 5, message: 900, ..Event::default() }],
            polls: vec![TimePoll { id: 2, message: 900, ..TimePoll::default() }],
            ..EventSettings::default()
        };
        // 5 numaralı önceki etkinliğin ve 2 numaralı önceki anketin mesajı.
        assert!(settings.event_mut(5, MessageId::new(100)).is_none());
        assert!(settings.poll_mut(2, MessageId::new(100)).is_none());
        assert!(settings.event_mut(5, MessageId::new(900)).is_some());
        assert!(settings.poll_mut(2, MessageId::new(900)).is_some());
    }

    #[test]
    fn due_events_are_taken_once() {
        let now = 1_800_000_000;
        let event = |id, start, repeat| Event { id, start, repeat, tz: "Europe/Istanbul".to_owned(), going: vec![5], ..Event::default() };
        let old = now - FORGET_AFTER_SECS - 1;
        let mut settings = EventSettings { events: vec![event(1, now + 60, Repeat::Never), event(2, old, Repeat::Never), event(3, old, Repeat::Daily)], ..EventSettings::default() };
        let ids = |events: &[Event]| events.iter().map(|e| e.id).collect::<Vec<_>>();
        let (reminders, fresh) = take_due(&mut settings, now);
        assert_eq!((ids(&reminders), ids(&fresh), ids(&settings.events)), (vec![1], vec![3], vec![1, 3]));
        assert!(settings.events[1].start > now && settings.events[1].going.is_empty());
        let (reminders, fresh) = take_due(&mut settings, now);
        assert!(reminders.is_empty() && fresh.is_empty());
        // Gönderilemeyen duyuru sonraki turda yeniden alınır.
        settings.events[1].unannounced = true;
        assert_eq!(ids(&take_due(&mut settings, now).1), [3]);
    }

    #[test]
    fn time_poll_votes_and_winner() {
        let mut poll = TimePoll { options: vec![100, 200, 300], ..TimePoll::default() };
        assert_eq!(poll.winner(), None);
        assert!(poll.toggle(2, 1));
        assert!(poll.toggle(1, 2));
        // Eşitlikte en erken seçenek kazanır.
        assert_eq!(poll.winner(), Some(1));
        assert!(poll.toggle(2, 3));
        assert_eq!(poll.winner(), Some(2));
        assert!(poll.toggle(2, 3));
        assert!(!poll.toggle(9, 1));
        assert_eq!(poll.buttons().len(), 2);
    }

    #[test]
    fn ical_feed_is_valid_text() {
        let settings = EventSettings {
            events: vec![Event { id: 3, title: "Oyun gecesi; herkes, gelsin".to_owned(), start: 1_800_000_000, repeat: Repeat::Weekly, ..Event::default() }],
            ..EventSettings::default()
        };
        let text = ical(GuildId::new(5), "Sunucu", &settings, 1_700_000_000);
        assert!(text.contains("SUMMARY:Oyun gecesi\\; herkes\\, gelsin\r\n"));
        assert!(text.contains("RRULE:FREQ=WEEKLY\r\n"));
        assert!(text.contains("DTSTART:20270115T080000Z\r\n"));
        assert!(text.lines().all(|l| l.len() <= 75));
        assert!(fold(&"ş".repeat(60)).lines().all(|l| l.len() <= 75));
    }
}
