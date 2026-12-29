//! Ekonomi ilerlemesi: saatlik piyango, sohbet sandığı, günlük görevler, prestij, meslekler ve boşta kazanan işletme.

use std::time::{Duration, Instant};

use chrono::Utc;
use dashmap::DashMap;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow, CreateButton, CreateEmbed,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, GuildId, Mentionable, UserId,
};
use sqlx::PgPool;
use tracing::{info, warn};

use super::{ensure, ids, EconomySettings};
use crate::db::snowflake;
use crate::guild_config::to_id;
use crate::rand_util;

// ---------------------------------------------------------------- Piyango

pub const MAX_TICKETS: i32 = 1000;

/// (toplam bilet, üyenin bileti, ikramiye). `price` yalnız ödenen tutarı yazılmamış eski biletler içindir.
pub async fn lottery_state(db: &PgPool, guild_id: GuildId, user: UserId, price: i64) -> anyhow::Result<(i64, i64, i64)> {
    let (g, u) = ids(guild_id, user)?;
    Ok(sqlx::query_as(
        "SELECT COALESCE(SUM(tickets), 0)::BIGINT, COALESCE(SUM(tickets) FILTER (WHERE user_id = $2), 0)::BIGINT,
                COALESCE(SUM(COALESCE(paid, tickets * $3::BIGINT)), 0)::BIGINT FROM economy_lottery WHERE guild_id = $1",
    )
    .bind(g)
    .bind(u)
    .bind(price)
    .fetch_one(db)
    .await?)
}

pub enum Ticket {
    Ok,
    NoMoney { wallet: i64 },
    Limit,
}

/// Bilet alır: para ve bilet tek işlemde.
pub async fn buy_tickets(db: &PgPool, guild_id: GuildId, user: UserId, count: i32, price: i64) -> anyhow::Result<Ticket> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    let mut tx = db.begin().await?;
    let cost = price.saturating_mul(i64::from(count));
    let Some(_) = super::spend(&mut *tx, guild_id, user, cost).await? else {
        let wallet = sqlx::query_scalar("SELECT wallet FROM economy_accounts WHERE guild_id = $1 AND user_id = $2").bind(g).bind(u).fetch_one(&mut *tx).await?;
        return Ok(Ticket::NoMoney { wallet });
    };
    let have: i32 = sqlx::query_scalar(
        "INSERT INTO economy_lottery (guild_id, user_id, tickets, paid) VALUES ($1, $2, $3, $4)
         ON CONFLICT (guild_id, user_id) DO UPDATE SET tickets = economy_lottery.tickets + EXCLUDED.tickets,
             paid = COALESCE(economy_lottery.paid, economy_lottery.tickets * $5::BIGINT) + EXCLUDED.paid RETURNING tickets",
    )
    .bind(g)
    .bind(u)
    .bind(count)
    .bind(cost)
    .bind(price)
    .fetch_one(&mut *tx)
    .await?;
    // Sınıra yazdıktan sonra bakılır: aynı anda iki alım sınırı aşamaz. Aşan alım geri alınır.
    if have > MAX_TICKETS {
        return Ok(Ticket::Limit);
    }
    tx.commit().await?;
    Ok(Ticket::Ok)
}

/// Ağırlıklı çekiliş: `roll` 0..toplam arası.
pub fn pick_weighted(entries: &[(i64, i64)], roll: u64) -> Option<i64> {
    let mut acc: u64 = 0;
    for (user, tickets) in entries {
        acc += u64::try_from(*tickets).unwrap_or(0);
        if roll < acc {
            return Some(*user);
        }
    }
    None
}

/// Biletleri siler, biletlere ödenen paranın tamamını kazanana verir: (kazanan, toplam bilet, ikramiye). Bilet yoksa `None`.
async fn pay_lottery(db: &PgPool, guild_id: GuildId, price: i64) -> anyhow::Result<Option<(UserId, i64, i64)>> {
    let mut tx = db.begin().await?;
    let sold: Vec<(i64, i64, i64)> =
        sqlx::query_as("DELETE FROM economy_lottery WHERE guild_id = $1 RETURNING user_id, tickets::BIGINT, COALESCE(paid, tickets * $2::BIGINT)")
            .bind(snowflake(guild_id.get())?)
            .bind(price)
            .fetch_all(&mut *tx)
            .await?;
    let entries: Vec<(i64, i64)> = sold.iter().map(|(user, tickets, _)| (*user, *tickets)).collect();
    let total: i64 = entries.iter().map(|(_, t)| *t).sum();
    let Some(winner) = pick_weighted(&entries, rand_util::below(u64::try_from(total)?)).and_then(|w| to_id(Some(w))).map(UserId::new) else {
        return Ok(None);
    };
    let pot = sold.iter().map(|(_, _, paid)| *paid).sum();
    super::add(&mut *tx, guild_id, winner, pot).await?;
    tx.commit().await?;
    Ok(Some((winner, total, pot)))
}

/// Saatlik çekiliş: ikramiyeyi verir, kanala duyurur. Piyango kapatılmış olsa da satılmış biletler çekilir.
pub async fn draw_lottery(ctx: &serenity::Context, db: &PgPool, guild_id: GuildId, settings: &EconomySettings) -> anyhow::Result<()> {
    let Some((winner, total, pot)) = pay_lottery(db, guild_id, settings.lottery_ticket).await? else {
        return Ok(());
    };
    info!(guild = %guild_id, pot, tickets = total, "Piyango çekildi");
    if let Some(channel) = settings.lottery_channel {
        let text = format!(
            "🎟️ Piyango çekildi! {} **{}** bilet arasından kazandı ve **{}** aldı. Yeni biletler: `/ekonomi piyango`",
            winner.mention(),
            total,
            super::cash(guild_id, pot)
        );
        let message = CreateMessage::new().content(text).allowed_mentions(serenity::CreateAllowedMentions::new().users([winner]));
        if let Err(e) = ChannelId::new(channel.max(1)).send_message(&ctx.http, message).await {
            warn!(guild = %guild_id, error = %e, "Piyango duyurusu gönderilemedi");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- Sohbet sandığı

pub const CRATE_PREFIX: &str = "eko:sandik:";
const CRATE_MIN_MESSAGES: u64 = 25;
const CRATE_MAX_MESSAGES: u64 = 50;
const CRATE_GAP: Duration = Duration::from_secs(10 * 60);

struct CrateCounter {
    count: u64,
    target: u64,
    last: Option<Instant>,
}

/// Açılmayan sandık bu kadar sonra boşalır.
const CRATE_KEEP_SECS: u64 = 7 * 86_400;

/// Kanal sayaçları (bellekte; mesaj başına ağ yok).
static CRATE_COUNTERS: std::sync::LazyLock<DashMap<ChannelId, CrateCounter>> = std::sync::LazyLock::new(DashMap::new);

/// Açılmayı bekleyen sandığın parası (Redis: bot yeniden başlasa da sandık açılır).
fn crate_key(guild_id: GuildId, id: u64) -> String {
    format!("eko:sandik:{guild_id}:{id}")
}

/// Sandığı alır; yalnız ilk çağıran parayı görür.
async fn take_crate(redis: &redis::aio::ConnectionManager, guild_id: GuildId, id: u64) -> redis::RedisResult<Option<i64>> {
    let key = crate_key(guild_id, id);
    let (amount,): (Option<i64>,) = redis::pipe().atomic().cmd("GET").arg(&key).cmd("DEL").arg(&key).ignore().query_async(&mut redis.clone()).await?;
    Ok(amount)
}

fn crate_target() -> u64 {
    CRATE_MIN_MESSAGES + rand_util::below(CRATE_MAX_MESSAGES - CRATE_MIN_MESSAGES + 1)
}

/// Sandık kanallarındaki her insan mesajında çağrılır; sırası gelince sandık bırakır.
pub async fn on_message(ctx: &serenity::Context, redis: &redis::aio::ConnectionManager, guild_id: GuildId, channel: ChannelId, settings: &EconomySettings) {
    if settings.crate_reward <= 0 || !settings.crate_channels.contains(&channel.get()) {
        return;
    }
    let due = {
        let mut counter = CRATE_COUNTERS.entry(channel).or_insert_with(|| CrateCounter { count: 0, target: crate_target(), last: None });
        counter.count += 1;
        if counter.count >= counter.target && counter.last.is_none_or(|t| t.elapsed() >= CRATE_GAP) {
            counter.count = 0;
            counter.target = crate_target();
            counter.last = Some(Instant::now());
            true
        } else {
            false
        }
    };
    if !due {
        return;
    }
    let base = settings.crate_reward;
    let amount = base / 2 + i64::try_from(rand_util::below(u64::try_from(base + base / 2).unwrap_or(1) + 1)).unwrap_or(0);
    let id = rand_util::random_u64();
    let embed = CreateEmbed::new()
        .title("📦 Bir sandık düştü!")
        .description(format!("İçinde **{}** var. İlk basan kapar!", super::cash(guild_id, amount)))
        .colour(serenity::Colour::from_rgb(241, 196, 15));
    let button = CreateButton::new(format!("{CRATE_PREFIX}{id}")).label("Kap!").emoji('🫳').style(ButtonStyle::Success);
    let saved: redis::RedisResult<()> = redis::cmd("SET").arg(crate_key(guild_id, id)).arg(amount).arg("EX").arg(CRATE_KEEP_SECS).query_async(&mut redis.clone()).await;
    if let Err(e) = saved {
        warn!(channel = %channel, error = %e, "Sandık saklanamadı, bırakılmadı");
        return;
    }
    if let Err(e) = channel.send_message(ctx, CreateMessage::new().embed(embed).components(vec![CreateActionRow::Buttons(vec![button])])).await {
        let _ = take_crate(redis, guild_id, id).await;
        warn!(channel = %channel, error = %e, "Sandık gönderilemedi");
    }
}

/// "Kap!" düğmesi: ilk basan alır.
pub async fn on_button(ctx: &serenity::Context, db: &PgPool, redis: &redis::aio::ConnectionManager, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let id: u64 = interaction.data.custom_id.trim_start_matches(CRATE_PREFIX).parse().unwrap_or(0);
    let Some(guild_id) = interaction.guild_id else { return Ok(()) };
    let Some(amount) = take_crate(redis, guild_id, id).await? else {
        let reply = CreateInteractionResponseMessage::new().content("😅 Geç kaldın, sandık açılmış ya da süresi dolmuş.").ephemeral(true);
        interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
        return Ok(());
    };
    let user = interaction.user.id;
    let wallet = match super::add(db, guild_id, user, amount).await {
        Ok(wallet) => wallet,
        Err(e) => {
            // Para verilemedi: sandık yeniden açılabilir kalır.
            let _: redis::RedisResult<()> = redis::cmd("SET").arg(crate_key(guild_id, id)).arg(amount).arg("EX").arg(CRATE_KEEP_SECS).query_async(&mut redis.clone()).await;
            return Err(e);
        }
    };
    let embed = CreateEmbed::new()
        .title("📦 Sandık açıldı")
        .description(format!("{} kaptı ve **{}** kazandı! Cüzdan: {}", user.mention(), super::cash(guild_id, amount), super::cash(guild_id, wallet)))
        .colour(serenity::Colour::from_rgb(87, 242, 135));
    let update = CreateInteractionResponseMessage::new().embed(embed).components(Vec::new());
    interaction.create_response(ctx, CreateInteractionResponse::UpdateMessage(update)).await?;
    Ok(())
}

// ---------------------------------------------------------------- Günlük görevler

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quest {
    Daily,
    Work,
    Gamble,
    Buy,
    Give,
    Rob,
    Use,
}

impl Quest {
    const ALL: [Self; 7] = [Self::Daily, Self::Work, Self::Gamble, Self::Buy, Self::Give, Self::Rob, Self::Use];

    fn key(self) -> &'static str {
        match self {
            Self::Daily => "gunluk",
            Self::Work => "calis",
            Self::Gamble => "oyun",
            Self::Buy => "satin",
            Self::Give => "gonder",
            Self::Rob => "soy",
            Self::Use => "kullan",
        }
    }

    /// (açıklama, hedef, ödül)
    pub fn spec(self) -> (&'static str, i64, i64) {
        match self {
            Self::Daily => ("Günlük ödülünü al", 1, 150),
            Self::Work => ("3 kez çalış (mesai, balık, maden, suç ya da dilen)", 3, 300),
            Self::Gamble => ("5 şans oyunu oyna", 5, 350),
            Self::Buy => ("Mağazadan bir şey al", 1, 200),
            Self::Give => ("Birine para gönder", 1, 150),
            Self::Rob => ("Bir soygun dene", 1, 250),
            Self::Use => ("Bir ürün kullan", 1, 200),
        }
    }
}

fn quest_day() -> String {
    crate::tz::turkey_now().format("%Y-%m-%d").to_string()
}

/// Bugünün 3 görevi: üye + gün ile belirlenir (gece yarısı Türkiye saatiyle yenilenir).
pub fn todays_quests(guild_id: GuildId, user: UserId, day: &str) -> [Quest; 3] {
    let mut seed = guild_id.get() ^ user.get().rotate_left(17);
    for b in day.bytes() {
        seed = seed.wrapping_mul(1_099_511_628_211).wrapping_add(u64::from(b));
    }
    let mut pool = Quest::ALL.to_vec();
    let mut out = [Quest::Daily; 3];
    for slot in &mut out {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let i = usize::try_from(seed % pool.len() as u64).unwrap_or(0);
        *slot = pool.remove(i);
    }
    out
}

/// İlerleme kaydeder; görev bu adımda tamamlandıysa ödülü verip metnini döner.
pub async fn quest_step(db: &PgPool, redis: &redis::aio::ConnectionManager, guild_id: GuildId, user: UserId, quest: Quest) -> Option<String> {
    let day = quest_day();
    if !todays_quests(guild_id, user, &day).contains(&quest) {
        return None;
    }
    let key = format!("eko:gorev:{guild_id}:{user}:{day}");
    let mut conn = redis.clone();
    let count: i64 = redis::cmd("HINCRBY").arg(&key).arg(quest.key()).arg(1).query_async(&mut conn).await.ok()?;
    let _: Result<(), _> = redis::cmd("EXPIRE").arg(&key).arg(2 * 86_400).query_async(&mut conn).await;
    let (label, target, reward) = quest.spec();
    if count != target {
        return None;
    }
    if let Err(e) = super::add(db, guild_id, user, reward).await {
        // Son adım geri alınır: üye bir kez daha yapınca ödülünü alır.
        warn!(guild = %guild_id, user = %user, error = ?e, "Görev ödülü verilemedi");
        let _: redis::RedisResult<()> = redis::cmd("HINCRBY").arg(&key).arg(quest.key()).arg(-1).query_async(&mut conn).await;
        return None;
    }
    Some(format!("\n📜 Görev tamamlandı: **{label}** · +{}", super::cash(guild_id, reward)))
}

/// (görev, ilerleme) listesi.
pub async fn quest_status(redis: &redis::aio::ConnectionManager, guild_id: GuildId, user: UserId) -> anyhow::Result<Vec<(Quest, i64)>> {
    let day = quest_day();
    let key = format!("eko:gorev:{guild_id}:{user}:{day}");
    let mut conn = redis.clone();
    let mut out = Vec::new();
    for quest in todays_quests(guild_id, user, &day) {
        let n: Option<i64> = redis::cmd("HGET").arg(&key).arg(quest.key()).query_async(&mut conn).await?;
        out.push((quest, n.unwrap_or(0)));
    }
    Ok(out)
}

// ---------------------------------------------------------------- Prestij

pub const DEFAULT_PRESTIGE_COST: i64 = 1_000_000;
pub const PRESTIGE_BONUS_PERCENT: i64 = 10;
pub const MAX_PRESTIGE: i32 = 20;

pub enum Prestige {
    Done(i32),
    NotEnough { total: i64, cost: i64 },
    Max,
}

/// Cüzdan + banka sıfırlanır, prestij bir artar (her seviye kazançlara %10 ekler).
pub async fn prestige(db: &PgPool, guild_id: GuildId, user: UserId, cost: i64) -> anyhow::Result<Prestige> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    let acc = super::account(db, guild_id, user).await?;
    if acc.prestige >= MAX_PRESTIGE {
        return Ok(Prestige::Max);
    }
    let total = acc.wallet + acc.bank;
    if total < cost {
        return Ok(Prestige::NotEnough { total, cost });
    }
    let level: Option<i32> = sqlx::query_scalar(
        "UPDATE economy_accounts SET wallet = 0, bank = 0, prestige = prestige + 1
         WHERE guild_id = $1 AND user_id = $2 AND wallet + bank >= $3 RETURNING prestige",
    )
    .bind(g)
    .bind(u)
    .bind(cost)
    .fetch_optional(db)
    .await?;
    Ok(level.map_or(Prestige::NotEnough { total, cost }, Prestige::Done))
}

// ---------------------------------------------------------------- Meslekler

pub struct Career {
    pub key: &'static str,
    pub emoji: &'static str,
    pub name: &'static str,
    /// Açılması için gereken toplam vardiya.
    pub shifts: i32,
    pub min: u64,
    pub max: u64,
}

pub const CAREERS: &[Career] = &[
    Career { key: "caycı", emoji: "🫖", name: "Çaycı", shifts: 0, min: 60, max: 180 },
    Career { key: "kurye", emoji: "🛵", name: "Kurye", shifts: 10, min: 120, max: 260 },
    Career { key: "barista", emoji: "☕", name: "Barista", shifts: 25, min: 180, max: 360 },
    Career { key: "yazilimci", emoji: "💻", name: "Yazılımcı", shifts: 50, min: 300, max: 600 },
    Career { key: "doktor", emoji: "🩺", name: "Doktor", shifts: 100, min: 450, max: 900 },
    Career { key: "pilot", emoji: "✈️", name: "Pilot", shifts: 200, min: 700, max: 1300 },
];

pub fn career(key: Option<&str>) -> Option<&'static Career> {
    key.and_then(|k| CAREERS.iter().find(|c| c.key == k))
}

pub async fn set_career(db: &PgPool, guild_id: GuildId, user: UserId, key: &str) -> anyhow::Result<()> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    sqlx::query("UPDATE economy_accounts SET job = $3 WHERE guild_id = $1 AND user_id = $2").bind(g).bind(u).bind(key).execute(db).await?;
    Ok(())
}

// ---------------------------------------------------------------- İşletme

pub const MAX_BUSINESS_LEVEL: i32 = 10;
/// Biriken kazanç en fazla bu kadar saatlik olur.
pub const BUSINESS_CAP_HOURS: i64 = 8;

/// Seviyeye çıkma bedeli: 5.000 × 2^(seviye).
pub fn business_cost(level: i32) -> i64 {
    5_000_i64.saturating_mul(1_i64 << level.clamp(0, 30))
}

/// Saatlik gelir: seviye × 150.
pub fn business_rate(level: i32) -> i64 {
    i64::from(level.max(0)) * 150
}

/// Toplanabilir kazanç (tavanlı).
pub fn business_pending(level: i32, since: Option<chrono::DateTime<Utc>>, now: chrono::DateTime<Utc>) -> i64 {
    let Some(since) = since else { return 0 };
    let minutes = (now - since).num_minutes().clamp(0, BUSINESS_CAP_HOURS * 60);
    business_rate(level) * minutes / 60
}

pub enum Business {
    Collected(i64, i64),
    Upgraded { level: i32, cost: i64, collected: i64 },
    NoMoney { cost: i64 },
    Max,
    None,
}

/// Biriken kazancı toplar.
pub async fn collect(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Business> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    let acc = super::account(db, guild_id, user).await?;
    if acc.business_level == 0 {
        return Ok(Business::None);
    }
    let now = Utc::now();
    let amount = business_pending(acc.business_level, acc.business_since, now);
    let wallet: Option<i64> = sqlx::query_scalar(
        "UPDATE economy_accounts SET wallet = wallet + $3, business_since = $4
         WHERE guild_id = $1 AND user_id = $2 AND business_since IS NOT DISTINCT FROM $5 RETURNING wallet",
    )
    .bind(g)
    .bind(u)
    .bind(amount)
    .bind(now)
    .bind(acc.business_since)
    .fetch_optional(db)
    .await?;
    Ok(wallet.map_or(Business::Collected(0, acc.wallet), |w| Business::Collected(amount, w)))
}

/// Önce biriken toplanır, sonra bir seviye yükseltilir (ilk seviye = kuruluş).
pub async fn upgrade(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Business> {
    let collected = match collect(db, guild_id, user).await? {
        Business::Collected(n, _) => n,
        _ => 0,
    };
    let (g, u) = ids(guild_id, user)?;
    let acc = super::account(db, guild_id, user).await?;
    if acc.business_level >= MAX_BUSINESS_LEVEL {
        return Ok(Business::Max);
    }
    let cost = business_cost(acc.business_level);
    let level: Option<i32> = sqlx::query_scalar(
        "UPDATE economy_accounts SET wallet = wallet - $3, business_level = business_level + 1, business_since = COALESCE(business_since, now())
         WHERE guild_id = $1 AND user_id = $2 AND wallet >= $3 AND business_level = $4 RETURNING business_level",
    )
    .bind(g)
    .bind(u)
    .bind(cost)
    .bind(acc.business_level)
    .fetch_optional(db)
    .await?;
    Ok(level.map_or(Business::NoMoney { cost }, |level| Business::Upgraded { level, cost, collected }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test live_unpaid_quest_can_be_finished_again -- --ignored` (`REDIS_URL` gerekir; veritabanı bilerek kapalı).
    #[tokio::test]
    #[ignore = "gerçek Redis gerekir"]
    async fn live_unpaid_quest_can_be_finished_again() -> anyhow::Result<()> {
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let db = sqlx::postgres::PgPoolOptions::new().acquire_timeout(Duration::from_millis(200)).connect_lazy("postgres://yok@127.0.0.1:1/yok")?;
        let (guild, user) = (GuildId::new(1), UserId::new(rand_util::random_u64().max(1)));
        let Some(quest) = todays_quests(guild, user, &quest_day()).first().copied() else { anyhow::bail!("görev yok") };
        let target = quest.spec().1;
        for _ in 0..target {
            assert_eq!(quest_step(&db, &redis, guild, user, quest).await, None);
        }
        let done = quest_status(&redis, guild, user).await?.into_iter().find(|(q, _)| *q == quest).map(|(_, n)| n);
        let _: () = redis::cmd("DEL").arg(format!("eko:gorev:{guild}:{user}:{}", quest_day())).query_async(&mut redis.clone()).await?;
        assert_eq!(done, Some(target - 1), "ödenmeyen görev tamamlanmış sayılmaz");
        Ok(())
    }

    /// `cargo test live_lottery_pays_what_was_paid -- --ignored` (sahte sunucu 9402).
    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir (docker compose up)"]
    async fn live_lottery_pays_what_was_paid() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let (guild, user) = (GuildId::new(9402), UserId::new(11));
        crate::economy::reset_guild(&db, guild).await?;
        crate::economy::add(&db, guild, user, 1_000_000).await?;
        assert!(matches!(buy_tickets(&db, guild, user, 10, 100).await?, Ticket::Ok));
        assert!(matches!(buy_tickets(&db, guild, user, 1, 5).await?, Ticket::Ok));
        // Fiyat sonradan 0 yapıldı: satılan biletler yine ödenen parayla çekilir.
        assert_eq!(pay_lottery(&db, guild, 0).await?, Some((user, 11, 1_005)));
        assert_eq!(crate::economy::account(&db, guild, user).await?.wallet, 1_000_000, "tek oyuncu parasını geri alır");
        assert_eq!(pay_lottery(&db, guild, 100).await?, None);

        let (a, b) = tokio::join!(buy_tickets(&db, guild, user, 600, 1), buy_tickets(&db, guild, user, 600, 1));
        let bought = [a?, b?].iter().filter(|t| matches!(t, Ticket::Ok)).count();
        assert_eq!(bought, 1, "aynı anda iki alım sınırı aşamaz");
        assert_eq!(crate::economy::account(&db, guild, user).await?.wallet, 999_400);
        crate::economy::reset_guild(&db, guild).await?;
        Ok(())
    }

    /// `cargo test live_crate_opens_once -- --ignored` (`REDIS_URL` gerekir; yalnız kendi deneme anahtarını kullanır).
    #[tokio::test]
    #[ignore = "gerçek Redis gerekir"]
    async fn live_crate_opens_once() -> anyhow::Result<()> {
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let (guild, id) = (GuildId::new(1), rand_util::random_u64());
        let _: () = redis::cmd("SET").arg(crate_key(guild, id)).arg(500).arg("EX").arg(60).query_async(&mut redis.clone()).await?;
        let (a, b) = tokio::join!(take_crate(&redis, guild, id), take_crate(&redis, guild, id));
        let mut taken = [a?, b?];
        taken.sort();
        assert_eq!(taken, [None, Some(500)], "sandığı tek kişi açar");
        Ok(())
    }

    #[test]
    fn weighted_pick() {
        let entries = [(1, 2), (2, 1)];
        assert_eq!(pick_weighted(&entries, 0), Some(1));
        assert_eq!(pick_weighted(&entries, 1), Some(1));
        assert_eq!(pick_weighted(&entries, 2), Some(2));
        assert_eq!(pick_weighted(&entries, 3), None);
    }

    #[test]
    fn quests_are_three_distinct_and_stable() {
        let (g, u) = (GuildId::new(5), UserId::new(7));
        let a = todays_quests(g, u, "2026-12-08");
        assert_eq!(a, todays_quests(g, u, "2026-12-08"));
        assert!(a[0] != a[1] && a[1] != a[2] && a[0] != a[2]);
    }

    #[test]
    fn business_math() {
        assert_eq!(business_cost(0), 5_000);
        assert_eq!(business_cost(3), 40_000);
        let now = Utc::now();
        assert_eq!(business_pending(2, Some(now - chrono::Duration::hours(2)), now), 600);
        // 8 saat tavanı.
        assert_eq!(business_pending(1, Some(now - chrono::Duration::hours(30)), now), 1_200);
        assert_eq!(business_pending(1, None, now), 0);
        assert!(career(Some("pilot")).is_some_and(|c| c.shifts == 200));
    }
}
