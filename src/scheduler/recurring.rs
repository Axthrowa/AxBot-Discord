//! Tekrarlı mesajlar (zamanlayıcılar) ve otomatik kanal temizliği (purge).
//!
//! Zamanlayıcılar `PluginSettings` deposunda `"timers"` anahtarında tutulur.
//! Boş sunucu yükünü önlemek için yalnızca aktif zamanlayıcısı olan sunucular (`ACTIVE_GUILDS`)
//! döngü tarafından taranır.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use dashmap::{DashMap, DashSet};
use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAllowedMentions, CreateMessage, GetMessages, GuildId, MessageId,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, info, warn};

use crate::settings::{PluginConfig, PluginSettings};

pub const MAX_TIMERS: usize = 10;
pub const MIN_INTERVAL_MINS: u32 = 5;
pub const MAX_INTERVAL_MINS: u32 = 7 * 24 * 60;
const TICK: Duration = Duration::from_secs(30);

/// Aktif zamanlayıcısı bulunan sunucuların hızlı bellek içi kümesi.
static ACTIVE_GUILDS: LazyLock<DashSet<GuildId>> = LazyLock::new(DashSet::new);
static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Bir sunucuyu aktif tekrarlı mesaj listesine ekler.
pub fn mark_active(guild_id: GuildId) {
    ACTIVE_GUILDS.insert(guild_id);
}

/// Bir sunucuyu aktif tekrarlı mesaj listesinden çıkarır.
pub fn mark_inactive(guild_id: GuildId) {
    ACTIVE_GUILDS.remove(&guild_id);
}

/// Sunucunun aktif zamanlayıcı kümesinde olup olmadığını döner (testler için).
#[cfg(test)]
pub fn is_active(guild_id: GuildId) -> bool {
    ACTIVE_GUILDS.contains(&guild_id)
}

/// Aktif zamanlayıcısı bulunan sunucu sayısını döner.
pub fn active_guild_count() -> usize {
    ACTIVE_GUILDS.len()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timer {
    /// Sunucu içinde benzersiz numara.
    pub id: u32,
    pub channel: u64,
    pub message: String,
    pub interval_mins: u32,
    /// Bir sonraki gönderim zamanı (Unix saniyesi).
    pub next_unix: i64,
    /// Otomatik temizleme: zamanı gelince önce kanaldaki mesajlar silinir (sabitlenenler kalır), mesaj boş değilse ardından gönderilir.
    #[serde(default)]
    pub purge: bool,
    /// Günün saatleri ("SS:DD", Türkiye saati). Doluysa aralık yerine bu saatlerde gönderilir.
    #[serde(default)]
    pub times: Vec<String>,
    /// Hafta günleri (1 = Pazartesi … 7 = Pazar); boşsa her gün. Yalnız saatli zamanlayıcıda.
    #[serde(default)]
    pub days: Vec<u8>,
    /// Bu zamandan önce gönderilmez / sonra durur (Unix saniyesi).
    #[serde(default)]
    pub start_unix: Option<i64>,
    #[serde(default)]
    pub end_unix: Option<i64>,
}

/// Türkiye saati (UTC+3, yaz saati yok).
const TZ_OFFSET: i64 = 3 * 3600;
/// Bitiş tarihi geçmiş zamanlayıcının "sıradaki zamanı" (hiç gelmez).
pub const NEVER: i64 = i64::MAX;
pub const MAX_TIMES: usize = 12;
const DAY_NAMES: [&str; 7] = ["Pzt", "Sal", "Çar", "Per", "Cum", "Cmt", "Paz"];

/// Son gönderim hataları (panelde gösterilir): (sunucu, zamanlayıcı) → neden.
static ERRORS: LazyLock<DashMap<(GuildId, u32), String>> = LazyLock::new(DashMap::new);

pub fn last_error(guild_id: GuildId, id: u32) -> Option<String> {
    ERRORS.get(&(guild_id, id)).map(|e| e.clone())
}

/// Discord hatasını yöneticinin anlayacağı nedene çevirir.
pub fn explain(error: &serenity::Error) -> String {
    if let serenity::Error::Http(serenity::HttpError::UnsuccessfulRequest(response)) = error {
        return match response.status_code.as_u16() {
            404 => "Kanal silinmiş ya da bot göremiyor.".to_owned(),
            403 => "Botun bu kanalda mesaj gönderme izni yok.".to_owned(),
            _ => format!("Discord hatası: {}", response.error.message),
        };
    }
    format!("Gönderilemedi: {error}")
}

/// "SS:DD" → gün içindeki saniye.
pub fn parse_time(raw: &str) -> Option<i64> {
    let (h, m) = raw.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 3600 + m * 60)
}

impl Timer {
    /// `after` anından sonraki gönderim zamanı (başlangıç ve bitişe göre). Bitiş geçtiyse `NEVER`.
    pub fn next_after(&self, after: i64) -> i64 {
        let after = after.max(self.start_unix.map_or(i64::MIN, |s| s - 1));
        let next = if self.times.is_empty() {
            let step = i64::from(self.interval_mins.max(MIN_INTERVAL_MINS)) * 60;
            if self.next_unix > after {
                self.next_unix
            } else {
                let missed = (after - self.next_unix) / step;
                self.next_unix + (missed + 1) * step
            }
        } else {
            let mut seconds: Vec<i64> = self.times.iter().filter_map(|t| parse_time(t)).collect();
            seconds.sort_unstable();
            let local = after + TZ_OFFSET;
            let day_start = local - local.rem_euclid(86_400);
            // 1970-01-01 Perşembe (4).
            let weekday = |day: i64| u8::try_from((day / 86_400 + 3).rem_euclid(7) + 1).unwrap_or(1);
            (0..=7)
                .map(|d| day_start + d * 86_400)
                .filter(|day| self.days.is_empty() || self.days.contains(&weekday(*day)))
                .flat_map(|day| seconds.iter().map(move |s| day + s - TZ_OFFSET))
                .find(|at| *at > after)
                .unwrap_or(NEVER)
        };
        if self.end_unix.is_some_and(|end| next > end) {
            NEVER
        } else {
            next
        }
    }

    /// Panelde gösterilen sıklık özeti.
    pub fn summary(&self) -> String {
        let mut out = if self.times.is_empty() {
            let mins = self.interval_mins;
            if mins.is_multiple_of(1440) {
                format!("{} günde bir", mins / 1440)
            } else if mins.is_multiple_of(60) {
                format!("{} saatte bir", mins / 60)
            } else {
                format!("{mins} dakikada bir")
            }
        } else {
            let days = if self.days.is_empty() || self.days.len() == 7 {
                "her gün".to_owned()
            } else {
                self.days.iter().filter_map(|d| DAY_NAMES.get(usize::from(*d).wrapping_sub(1))).copied().collect::<Vec<_>>().join(", ")
            };
            format!("Günde {} kez ({}): {}", self.times.len(), days, self.times.join(", "))
        };
        if self.next_unix == NEVER {
            out.push_str(" · bitti");
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimerSettings {
    pub timers: Vec<Timer>,
}

impl PluginConfig for TimerSettings {
    const KEY: &'static str = "timers";
}

impl TimerSettings {
    pub fn next_id(&self) -> u32 {
        self.timers.iter().map(|t| t.id).max().unwrap_or(0) + 1
    }
}

/// Zamanı gelen zamanlayıcılar için sıradaki zamanı ilerletir ve gönderilecekleri döner.
/// Bot kapalıyken kaçan turlar tek tek gönderilmez; sıradaki zaman şimdiden sonraya atlar.
pub fn take_due(settings: &mut TimerSettings, now: i64) -> Vec<Timer> {
    let mut due = Vec::new();
    for timer in &mut settings.timers {
        if timer.next_unix <= now {
            if timer.start_unix.is_none_or(|start| now >= start) {
                due.push(timer.clone());
            }
            timer.next_unix = timer.next_after(now);
        }
    }
    due
}

/// Geçici hatayla gidemeyen saatli mesajlar `at` anında yeniden denenir. Aralıklı olanlar beklemez: sırası zaten yakındır,
/// düzeni de kaymasın.
fn postpone(settings: &mut TimerSettings, ids: &[u32], at: i64) {
    for timer in settings.timers.iter_mut().filter(|t| ids.contains(&t.id) && !t.times.is_empty()) {
        timer.next_unix = timer.next_unix.min(at);
    }
}

/// Uygulama kapanana kadar periyodik zamanlayıcıları çalıştırır.
pub fn spawn(ctx: serenity::Context, db: PgPool, settings: PluginSettings) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            crate::supervise::round("tekrarlı mesajlar", Duration::from_secs(300), async {
                let now = serenity::Timestamp::now().unix_timestamp();

                // İlk turda mevcut tüm sunucular taranarak aktif zamanlayıcısı olanlar indekse alınır.
                if !INITIALIZED.load(Ordering::Relaxed) {
                    for guild_id in ctx.cache.guilds() {
                        if let Ok(current) = settings.get::<TimerSettings>(&db, guild_id).await {
                            if !current.timers.is_empty() {
                                mark_active(guild_id);
                            }
                        }
                    }
                    INITIALIZED.store(true, Ordering::SeqCst);
                    debug!(active_guilds = active_guild_count(), "Tekrarlı mesaj sunucu indeksi hazırlandı");
                }

                // Sadece aktif zamanlayıcısı bulunan sunucular işlenir.
                let guilds_to_process: Vec<GuildId> = ACTIVE_GUILDS.iter().map(|g| *g).collect();

                for guild_id in guilds_to_process {
                    let current: Arc<TimerSettings> = match settings.get(&db, guild_id).await {
                        Ok(current) => current,
                        Err(e) => {
                            warn!(guild = %guild_id, error = ?e, "Zamanlayıcılar okunamadı");
                            continue;
                        }
                    };

                    if current.timers.is_empty() {
                        mark_inactive(guild_id);
                        continue;
                    }

                    if !current.timers.iter().any(|t| t.next_unix <= now) {
                        continue;
                    }

                    let mut updated = (*current).clone();
                    let due = take_due(&mut updated, now);

                    // Önce yeni zaman yazılır: gönderim uzun sürse bile aynı mesaj iki kez gitmez.
                    if let Err(e) = settings.set(&db, guild_id, updated).await {
                        warn!(guild = %guild_id, error = ?e, "Zamanlayıcı zamanı kaydedilemedi");
                        continue;
                    }

                    let mut unsent = Vec::new();
                    for timer in due {
                        let (channel, text) = (timer.channel, timer.message);
                        if timer.purge {
                            let count = purge(&ctx.http, ChannelId::new(channel.max(1))).await;
                            info!(guild = %guild_id, channel, count, "Kanal otomatik temizlendi");
                            if text.trim().is_empty() {
                                continue;
                            }
                        }
                        if send(&ctx.http, guild_id, timer.id, channel, text).await == Err(true) {
                            unsent.push(timer.id);
                        }
                    }
                    if !unsent.is_empty() {
                        let postponed = async {
                            let mut updated = (*settings.get::<TimerSettings>(&db, guild_id).await?).clone();
                            postpone(&mut updated, &unsent, now + 60);
                            settings.set(&db, guild_id, updated).await
                        };
                        if let Err(e) = postponed.await {
                            warn!(guild = %guild_id, error = ?e, "Tekrarlı mesajın yeniden denemesi kaydedilemedi");
                        }
                    }
                }
            })
            .await;
        }
    });
}

/// Tekrarlı mesajı gönderir; hata nedenini panel için saklar (başarıda siler). `Err(true)`: geçici hata.
pub async fn send(http: &serenity::Http, guild_id: GuildId, id: u32, channel: u64, text: String) -> Result<(), bool> {
    // Tekrarlı mesajlar kimseyi etiketlemez (@everyone dahil).
    let message = CreateMessage::new().content(text).allowed_mentions(CreateAllowedMentions::new());
    match ChannelId::new(channel.max(1)).send_message(http, message).await {
        Ok(_) => {
            info!(guild = %guild_id, channel, "Tekrarlı mesaj gönderildi");
            ERRORS.remove(&(guild_id, id));
            Ok(())
        }
        Err(e) => {
            warn!(guild = %guild_id, channel, error = %e, "Tekrarlı mesaj gönderilemedi");
            ERRORS.insert((guild_id, id), explain(&e));
            Err(!crate::net::refused(&e))
        }
    }
}

/// Kanaldaki son 14 gün içindeki mesajları siler (Discord daha eskileri toplu silmez); sabitlenenler kalır.
/// Tur başına en fazla 500 mesaj. Silinen mesaj sayısını döner.
async fn purge(http: &serenity::Http, channel: ChannelId) -> usize {
    let cutoff = serenity::Timestamp::now().unix_timestamp() - 14 * 86_400 + 60;
    let mut deleted = 0;
    let mut before: Option<MessageId> = None;
    for _ in 0..5 {
        let request = before.map_or_else(|| GetMessages::new().limit(100), |b| GetMessages::new().limit(100).before(b));
        let batch = match channel.messages(http, request).await {
            Ok(batch) => batch,
            Err(e) => {
                warn!(channel = %channel, error = %e, "Otomatik temizleme mesajları okuyamadı");
                break;
            }
        };
        before = batch.last().map(|m| m.id);
        let ids: Vec<MessageId> = batch.iter().filter(|m| !m.pinned && m.timestamp.unix_timestamp() > cutoff).map(|m| m.id).collect();
        let result = match ids.as_slice() {
            [] => Ok(()),
            [id] => channel.delete_message(http, *id).await,
            _ => channel.delete_messages(http, &ids).await,
        };
        if let Err(e) = result {
            warn!(channel = %channel, error = %e, "Otomatik temizleme mesajları silemedi");
            break;
        }
        deleted += ids.len();
        if batch.len() < 100 || batch.last().is_some_and(|m| m.timestamp.unix_timestamp() <= cutoff) {
            break;
        }
    }
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timer(id: u32, interval_mins: u32, next_unix: i64) -> Timer {
        Timer { id, channel: 1, message: format!("m{id}"), interval_mins, next_unix, purge: false, ..Timer::default() }
    }

    #[test]
    fn times_of_day_and_weekdays() {
        // 2026-12-07 Pazartesi 00:00 Türkiye = 2026-12-06 21:00 UTC.
        let monday = 1_796_590_800;
        let t = Timer { times: vec!["21:00".to_owned(), "09:00".to_owned()], ..timer(1, 60, 0) };
        assert_eq!(t.next_after(monday), monday + 9 * 3600);
        assert_eq!(t.next_after(monday + 9 * 3600), monday + 21 * 3600);
        assert_eq!(t.next_after(monday + 22 * 3600), monday + 86_400 + 9 * 3600);
        // Yalnız Çarşamba (3).
        let wed = Timer { days: vec![3], ..t.clone() };
        assert_eq!(wed.next_after(monday), monday + 2 * 86_400 + 9 * 3600);
        // Bitiş geçince durur; başlangıçtan önce gönderilmez.
        assert_eq!(Timer { end_unix: Some(monday + 3600), ..t.clone() }.next_after(monday), NEVER);
        assert_eq!(Timer { start_unix: Some(monday + 86_400), ..t.clone() }.next_after(monday), monday + 86_400 + 9 * 3600);
        assert_eq!(t.summary(), "Günde 2 kez (her gün): 21:00, 09:00");
        assert_eq!(wed.summary(), "Günde 2 kez (Çar): 21:00, 09:00");
        assert_eq!(timer(1, 120, 0).summary(), "2 saatte bir");
        assert_eq!(parse_time("24:00"), None);
    }

    #[test]
    fn due_timers_advance_past_now_without_backlog() {
        let mut settings = TimerSettings { timers: vec![timer(1, 10, 1_000), timer(2, 60, 5_000)] };
        let due = take_due(&mut settings, 2_900);
        assert_eq!(due.iter().map(|t| (t.id, t.message.as_str())).collect::<Vec<_>>(), vec![(1, "m1")]);
        assert_eq!(settings.timers[0].next_unix, 3_400);
        assert_eq!(settings.timers[1].next_unix, 5_000);
        assert!(take_due(&mut settings, 2_900).is_empty());
        assert_eq!(settings.next_id(), 3);
        assert_eq!(TimerSettings::default().next_id(), 1);
    }

    #[test]
    fn unsent_daily_messages_are_tried_again() {
        let daily = Timer { times: vec!["09:00".to_owned()], ..timer(1, 60, 90_000) };
        let mut settings = TimerSettings { timers: vec![daily, timer(2, 60, 5_000)] };
        postpone(&mut settings, &[1, 2], 160);
        assert_eq!(settings.timers.iter().map(|t| t.next_unix).collect::<Vec<_>>(), [160, 5_000]);
    }

    #[test]
    fn too_small_intervals_cannot_spam() {
        let mut settings = TimerSettings { timers: vec![timer(1, 0, 100)] };
        take_due(&mut settings, 100);
        assert_eq!(settings.timers[0].next_unix, 100 + 300);
    }

    #[test]
    fn active_guilds_index_tracking() {
        let g1 = GuildId::new(1001);
        let g2 = GuildId::new(1002);

        mark_active(g1);
        mark_active(g2);
        assert!(is_active(g1));
        assert!(is_active(g2));

        mark_inactive(g1);
        assert!(!is_active(g1));
        assert!(is_active(g2));

        mark_inactive(g2);
        assert!(!is_active(g2));
    }
}
