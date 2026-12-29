//! Süre ölçümleri: komutlar, düğmeler / formlar, `/çal` adımları ve panel istekleri.
//!
//! Her ölçüm bir süre aralığına (`BOUNDS`) sayılır; sayaçlar bellekte birikir ve dakikada bir Redis'teki
//! günlük özete (`sure:{gün}`, 30 gün) eklenir. Panelin Sistem sayfası son 7 günü gösterir.

use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude as serenity;
use redis::aio::ConnectionManager;

/// Süre aralıklarının üst sınırları (ms); sonuncudan uzunlar ayrı aralıkta sayılır.
const BOUNDS: [u32; 17] = [25, 50, 75, 100, 150, 200, 250, 300, 400, 500, 750, 1000, 1500, 2000, 3000, 5000, 10_000];
const KEEP_DAYS: i64 = 30;
const SHOWN_DAYS: i64 = 7;
const FLUSH_EVERY: Duration = Duration::from_secs(60);
/// Kullanıcının "yavaş" hissettiği eşik: bundan geç gelen ilk cevap loglanır.
const SLOW_FIRST_REPLY_MS: u32 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Komut ya da düğme → Discord'un ilk cevabı (erteleme dahil) kabul etmesi.
    FirstReply,
    /// İlk cevabın yalnızca Discord'da geçen kısmı (istek → kabul), cevap türüne göre.
    Discord,
    /// Komutun başından sonuna.
    Command,
    /// `/çal` içindeki adımlar.
    Play,
    /// Panel ve web isteği.
    Web,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Self::FirstReply => "ilk",
            Self::Discord => "discord",
            Self::Command => "komut",
            Self::Play => "cal",
            Self::Web => "web",
        }
    }

    /// En yavaş %5 için hedef (ms); `None` = hedef yok (ses bağlantısı, dış site bekleyen işler).
    pub fn target(self, name: &str) -> Option<u32> {
        match (self, name) {
            (Self::FirstReply, _) => Some(SLOW_FIRST_REPLY_MS),
            (Self::Web, _) => Some(100),
            (Self::Play, STEP_SEARCH) => Some(500),
            (Self::Play, STEP_FIRST_SOUND) => Some(1500),
            _ => None,
        }
    }
}

pub const STEP_SEARCH: &str = "Şarkıyı bulma";
pub const STEP_JOIN: &str = "Ses kanalına giriş";
pub const STEP_AUDIO: &str = "Sesi hazırlama";
pub const STEP_FIRST_SOUND: &str = "Komuttan ilk sese";

type Counts = HashMap<(String, String), u32>;

/// Henüz Redis'e yazılmamış sayaçlar: (Redis anahtarı, alan) → adet.
static PENDING: LazyLock<Mutex<Counts>> = LazyLock::new(Mutex::default);

/// Oyun, anket ve soygun komutları oyuncuları bekler (dakikalar sürer); süreleri hız ölçümüne girmez.
pub fn is_interactive(command: &str) -> bool {
    command.starts_with("oyun ") || matches!(command, "ekonomi blackjack" | "ekonomi soy" | "eğlence anket")
}

fn day_key(days_ago: i64) -> String {
    format!("sure:{}", crate::analytics::today() - chrono::Duration::days(days_ago))
}

fn bucket(ms: u32) -> usize {
    BOUNDS.partition_point(|bound| *bound < ms)
}

pub fn record(kind: Kind, name: &str, elapsed: Duration) {
    let ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
    let field = format!("{}|{name}|{}", kind.key(), bucket(ms));
    *PENDING.lock().unwrap_or_else(PoisonError::into_inner).entry((day_key(0), field)).or_default() += 1;
}

/// Cevap bekleyen komut ve düğmeler (etkileşim kimliği → ad, an).
static STARTED: LazyLock<DashMap<u64, (String, Instant)>> = LazyLock::new(DashMap::new);

/// Komut kontrolden geçmeden önce çağrılır (kontrolün süresi de ölçüme girer).
pub fn start(id: u64, name: String) {
    // Cevapsız kalan düğmeler (ör. süresi geçmiş oyun) birikmesin.
    if STARTED.len() > 1000 {
        STARTED.retain(|_, (_, t)| t.elapsed().as_secs() < 900);
    }
    STARTED.insert(id, (name, Instant::now()));
}

/// Düğme, menü ve form gönderimi.
pub fn start_click(interaction: &serenity::Interaction) {
    match interaction {
        serenity::Interaction::Component(c) => start(c.id.get(), click_name("düğme", &c.data.custom_id)),
        serenity::Interaction::Modal(m) => start(m.id.get(), click_name("form", &m.data.custom_id)),
        _ => {}
    }
}

/// `music:skip` → "düğme music". Kimliğin başı sayı ya da rastgele ise (oyun düğmeleri) hepsi "diğer" sayılır.
fn click_name(what: &str, custom_id: &str) -> String {
    let prefix = custom_id.split_once(':').map_or("", |(prefix, _)| prefix);
    let known = !prefix.is_empty() && prefix.len() <= 16 && prefix.bytes().all(|b| b.is_ascii_lowercase());
    format!("{what} {}", if known { prefix } else { "diğer" })
}

/// Discord'un cevap türü (`type`) → panelde ve logda görünen ad.
fn reply_name(kind: u8) -> &'static str {
    match kind {
        4 => "Yeni mesaj",
        5 => "Bekletme",
        6 => "Düğme onayı",
        7 => "Mesajı değiştirme",
        9 => "Form açma",
        _ => "Diğer",
    }
}

/// Discord bir etkileşim cevabını kabul edince çağrılır (`serenity::http::INTERACTION_RESPONSE_HOOK`).
/// `sent`: isteğin gönderilmeye başladığı an; öncesi botun, sonrası Discord'un (ve hattın) payıdır.
pub fn first_reply(id: serenity::InteractionId, kind: u8, sent: Instant) {
    let Some((_, (name, started))) = STARTED.remove(&id.get()) else { return };
    let (elapsed, discord) = (started.elapsed(), sent.elapsed());
    record(Kind::FirstReply, &name, elapsed);
    record(Kind::Discord, reply_name(kind), discord);
    if elapsed.as_millis() >= u128::from(SLOW_FIRST_REPLY_MS) {
        tracing::warn!(
            command = name,
            ms = elapsed.as_millis(),
            bot_ms = elapsed.saturating_sub(discord).as_millis(),
            discord_ms = discord.as_millis(),
            cevap = reply_name(kind),
            "Yavaş ilk cevap"
        );
    }
}

/// Komut bitince cevapsız kalan kaydı siler.
pub fn finish(id: u64) {
    STARTED.remove(&id);
}

/// `/çal` ile hemen çalacak şarkının komut anı (sunucu kimliği → an).
static PLAYING: LazyLock<DashMap<u64, Instant>> = LazyLock::new(DashMap::new);

pub fn play_started(guild: serenity::GuildId, at: Instant) {
    PLAYING.insert(guild.get(), at);
}

/// Şarkı hemen çalmıyor (sıraya girdi, engelli, hata).
pub fn play_cancelled(guild: serenity::GuildId) {
    PLAYING.remove(&guild.get());
}

/// Sunucuda bir şarkının sesi çalınabilir oldu.
pub fn play_audible(guild: serenity::GuildId) {
    if let Some((_, at)) = PLAYING.remove(&guild.get()) {
        // Açılamayan şarkıdan kalan kayıt, sonra kendiliğinden çalan şarkıya yazılmasın.
        if at.elapsed() < Duration::from_secs(60) {
            record(Kind::Play, STEP_FIRST_SOUND, at.elapsed());
        }
    }
}

/// Biriken sayaçları Redis'e ekler; yazılamazsa sonraki tura kalır.
pub async fn flush(redis: &ConnectionManager) -> redis::RedisResult<()> {
    let batch = std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner));
    if batch.is_empty() {
        return Ok(());
    }
    let mut pipe = redis::pipe();
    for ((key, field), count) in &batch {
        pipe.hincr(key, field, *count).ignore();
        pipe.expire(key, KEEP_DAYS * 86_400).ignore();
    }
    let result = pipe.query_async::<()>(&mut redis.clone()).await;
    if result.is_err() {
        let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
        for (slot, count) in batch {
            *pending.entry(slot).or_default() += count;
        }
    }
    result
}

pub fn spawn_flusher(redis: ConnectionManager) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(FLUSH_EVERY).await;
            crate::supervise::round("Süre ölçümü yazıcısı", Duration::from_secs(30), async {
                if let Err(e) = flush(&redis).await {
                    tracing::warn!(error = %e, "Süre ölçümleri yazılamadı, sonraki turda tekrar denenecek");
                }
            })
            .await;
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub name: String,
    pub count: u32,
    /// Ölçümün düştüğü aralığın üst sınırı (ms); `None` = son sınırdan uzun.
    pub p50: Option<u32>,
    pub p95: Option<u32>,
}

impl Summary {
    pub fn over(&self, target: u32) -> bool {
        self.p95.is_none_or(|ms| ms > target)
    }
}

/// Yüzdeliğin (en yakın sıra) düştüğü aralığın üst sınırı.
fn percentile(counts: &[u32; BOUNDS.len() + 1], pct: u64) -> Option<u32> {
    let total: u64 = counts.iter().map(|c| u64::from(*c)).sum();
    let rank = (total * pct).div_ceil(100).max(1);
    let mut seen = 0;
    let index = counts.iter().position(|c| {
        seen += u64::from(*c);
        seen >= rank
    })?;
    BOUNDS.get(index).copied()
}

fn summarize<'a>(kind: Kind, fields: impl Iterator<Item = (&'a str, u32)>) -> Vec<Summary> {
    let mut by_name: BTreeMap<&str, [u32; BOUNDS.len() + 1]> = BTreeMap::new();
    for (field, count) in fields {
        let Some((name, index)) = field.strip_prefix(kind.key()).and_then(|f| f.strip_prefix('|')).and_then(|f| f.rsplit_once('|')) else {
            continue;
        };
        if let Some(slot) = index.parse::<usize>().ok().and_then(|i| by_name.entry(name).or_default().get_mut(i)) {
            *slot += count;
        }
    }
    let mut rows: Vec<Summary> = by_name
        .into_iter()
        .map(|(name, counts)| Summary {
            name: name.to_owned(),
            count: counts.iter().sum(),
            p50: percentile(&counts, 50),
            p95: percentile(&counts, 95),
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.p95.unwrap_or(u32::MAX)));
    rows
}

/// Son 7 günün bütün sayaçları; `rows` ile türlere ayrılır.
pub struct Week(Vec<(String, u32)>);

impl Week {
    pub async fn load(redis: &ConnectionManager) -> redis::RedisResult<Self> {
        // Son dakikanın ölçümleri de görünsün.
        flush(redis).await?;
        let mut pipe = redis::pipe();
        for day in 0..SHOWN_DAYS {
            pipe.hgetall(day_key(day));
        }
        let days: Vec<HashMap<String, u32>> = pipe.query_async(&mut redis.clone()).await?;
        Ok(Self(days.into_iter().flatten().collect()))
    }

    /// Türün bütün ölçümleri tek özette; ölçüm yoksa `None`.
    pub fn total(&self, kind: Kind) -> Option<Summary> {
        let merged: Vec<(String, u32)> = self
            .0
            .iter()
            .filter_map(|(field, count)| {
                let (head, index) = field.rsplit_once('|')?;
                (head.split_once('|')?.0 == kind.key()).then(|| (format!("{}||{index}", kind.key()), *count))
            })
            .collect();
        summarize(kind, merged.iter().map(|(field, count)| (field.as_str(), *count))).pop()
    }

    /// Ada göre özet, yavaştan hızlıya.
    pub fn rows(&self, kind: Kind) -> Vec<Summary> {
        summarize(kind, self.0.iter().map(|(field, count)| (field.as_str(), *count)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_include_their_upper_bound() {
        assert_eq!(bucket(0), 0);
        assert_eq!(BOUNDS.get(bucket(300)), Some(&300));
        assert_eq!(BOUNDS.get(bucket(301)), Some(&400));
        assert_eq!(BOUNDS.get(bucket(10_001)), None);
    }

    #[test]
    fn summary_merges_days_and_separates_kinds() {
        let fast = format!("ilk|çal|{}", bucket(90));
        let slow = format!("ilk|çal|{}", bucket(700));
        let over = format!("ilk|düğme music|{}", BOUNDS.len());
        let fields = [(fast.as_str(), 50), (fast.as_str(), 40), (slow.as_str(), 10), (over.as_str(), 1), ("komut|çal|3", 5), ("ilk|bozuk", 1)];
        let rows = summarize(Kind::FirstReply, fields.into_iter());
        assert_eq!(
            rows,
            [
                Summary { name: "düğme music".to_owned(), count: 1, p50: None, p95: None },
                Summary { name: "çal".to_owned(), count: 100, p50: Some(100), p95: Some(750) },
            ]
        );
        assert!(rows.iter().all(|r| r.over(300)));
        assert!(!Summary { name: String::new(), count: 1, p50: Some(300), p95: Some(300) }.over(300));
    }

    #[test]
    fn total_joins_every_name_of_one_kind() {
        let field = |name: &str, ms| format!("ilk|{name}|{}", bucket(ms));
        let week = Week(vec![(field("çal", 90), 90), (field("düğme music", 700), 10), ("komut|çal|3".to_owned(), 50)]);
        assert_eq!(week.total(Kind::FirstReply), Some(Summary { name: String::new(), count: 100, p50: Some(100), p95: Some(750) }));
        assert_eq!(week.total(Kind::Web), None);
    }

    #[test]
    fn click_names_stay_few() {
        assert_eq!(click_name("düğme", "music:skip"), "düğme music");
        assert_eq!(click_name("form", "ticket:form:3"), "form ticket");
        assert_eq!(click_name("düğme", "1450123456789:a1"), "düğme diğer");
        assert_eq!(click_name("düğme", "devam"), "düğme diğer");
    }

    /// Yerel sahte Discord'a giden cevap, botun ve Discord'un payına ayrılır (yamalı serenity'nin kancasıyla).
    #[tokio::test]
    async fn first_reply_separates_discord_from_the_bot() -> anyhow::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let proxy = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let _ = socket.read(&mut [0; 4096]).await?;
            tokio::time::sleep(Duration::from_millis(1100)).await;
            socket.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await
        });
        let _ = serenity::http::INTERACTION_RESPONSE_HOOK.set(first_reply);
        let http = serenity::HttpBuilder::new("deneme").proxy(proxy).ratelimiter_disabled(true).build();
        let id = serenity::InteractionId::new(77);
        start(id.get(), "deneme-pay".to_owned());
        tokio::time::sleep(Duration::from_millis(500)).await;
        let message = serenity::CreateInteractionResponseMessage::new().content("merhaba");
        http.create_interaction_response(id, "x", &serenity::CreateInteractionResponse::Message(message), Vec::new()).await?;

        let pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
        let counted = |field: String| pending.contains_key(&(day_key(0), field));
        assert!(counted(format!("discord|Yeni mesaj|{}", bucket(1100))));
        assert!(counted(format!("ilk|deneme-pay|{}", bucket(1600))));
        Ok(())
    }

    #[test]
    fn games_are_not_timed() {
        assert!(is_interactive("oyun adam-asmaca"));
        assert!(is_interactive("ekonomi blackjack"));
        assert!(!is_interactive("ekonomi bakiye"));
    }

    /// Yazılan ölçüm Redis'ten geri okunur (bot yeniden başlasa da durur).
    #[tokio::test]
    #[ignore = "Redis gerekir"]
    async fn live_timings_survive_in_redis() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let name = format!("deneme-{}", crate::rand_util::random_u64());
        record(Kind::Command, &name, Duration::from_millis(120));
        record(Kind::Command, &name, Duration::from_millis(120));
        flush(&redis).await?;
        assert!(PENDING.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
        let row = Week::load(&redis).await?.rows(Kind::Command).into_iter().find(|r| r.name == name);
        let mut conn = redis.clone();
        let _: () = redis::cmd("HDEL").arg(day_key(0)).arg(format!("komut|{name}|{}", bucket(120))).query_async(&mut conn).await?;
        assert_eq!(row.map(|r| (r.count, r.p50)), Some((2, Some(150))));
        Ok(())
    }
}
