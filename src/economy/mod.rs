//! Sunucu ekonomisi: cüzdan + banka, günlük ödül (seri bonuslu), çalışma, soygun, mağaza.
//!
//! Para hareketleri tek bir koşullu SQL ifadesiyle yapılır (`… WHERE wallet >= $n`); böylece
//! aynı anda gelen iki komut parayı eksiye düşüremez veya aynı ödülü iki kez veremez.

pub mod games;
pub mod gather;
pub mod items;
pub mod perks;
pub mod progress;
pub mod stocks;

use std::time::Duration;

use anyhow::bail;
use chrono::{DateTime, Utc};
use poise::serenity_prelude::{self as serenity, GuildId, RoleId, UserId};
use sqlx::PgPool;

use crate::db::snowflake;
use crate::guild_config::to_id;
use crate::rand_util;

pub const CURRENCY: &str = "🪙";
pub const DAILY_COOLDOWN: Duration = Duration::from_secs(24 * 3600);
/// Bu süre içinde alınmazsa günlük seri sıfırlanır.
const STREAK_WINDOW: Duration = Duration::from_secs(48 * 3600);
pub const WORK_COOLDOWN: Duration = Duration::from_secs(3600);
pub const ROB_COOLDOWN: Duration = Duration::from_secs(2 * 3600);
pub const MIN_BET: u64 = 10;
pub const MAX_BET: u64 = 1_000_000;

const DAILY_BASE: i64 = 200;
const DAILY_STREAK_BONUS: i64 = 40;
const DAILY_MAX_STREAK_BONUS_DAYS: i64 = 7;
const WORK_MIN: u64 = 60;
const WORK_MAX: u64 = 180;
/// Soygun başarı ihtimali (%).
const ROB_SUCCESS_PERCENT: u64 = 45;
/// Hedefin cüzdanında en az bu kadar olmalı.
pub const ROB_MIN_TARGET: i64 = 100;

// ---------------------------------------------------------------- Sunucu ayarları

/// Panelden: para biriminin adı/simgesi ve banka faizi.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EconomySettings {
    /// Boşsa 🪙 (ör. "₺", "altın", "<:para:123>").
    pub currency: String,
    /// Günlük banka faizi, binde (10 = %1). 0 = kapalı.
    pub interest_permille: u32,
    /// Bir üyeye günde verilebilecek en fazla faiz.
    pub interest_cap: u32,
    /// En yüksek bahis (0 = `MAX_BET`).
    pub max_bet: u64,
    /// Oyunların oynanabileceği kanallar (boşsa her yer).
    pub game_channels: Vec<u64>,
    /// Kazanç artışları (günlük, çalış, suç, dilen kazancına eklenir).
    pub boosts: Vec<perks::EarnBoost>,
    /// Haftalık maaş: rol → miktar.
    pub salaries: Vec<perks::RoleAmount>,
    /// Servete (cüzdan + banka) göre verilen roller: rol → en az.
    pub wealth_roles: Vec<perks::RoleAmount>,
    /// Piyango bilet fiyatı (0 = kapalı); çekiliş saatte bir.
    pub lottery_ticket: i64,
    pub lottery_channel: Option<u64>,
    /// Sohbet sandığının ortalama içeriği (0 = kapalı) ve düştüğü kanallar.
    pub crate_reward: i64,
    pub crate_channels: Vec<u64>,
    /// Prestij için gereken servet (0 = `progress::DEFAULT_PRESTIGE_COST`).
    pub prestige_cost: i64,
}

impl EconomySettings {
    pub fn prestige_cost(&self) -> i64 {
        if self.prestige_cost <= 0 { progress::DEFAULT_PRESTIGE_COST } else { self.prestige_cost }
    }

    pub fn bet_limit(&self) -> u64 {
        if self.max_bet == 0 { MAX_BET } else { self.max_bet.clamp(MIN_BET, MAX_BET) }
    }
}

impl crate::settings::PluginConfig for EconomySettings {
    const KEY: &'static str = "economy";
}

pub const MAX_CURRENCY: usize = 40;
pub const MAX_INTEREST_PERMILLE: u32 = 50;
pub const MAX_INTEREST_CAP: u32 = 1_000_000;

/// Sunucuların para birimi (senkron `cash` için bellekte; ayar okunduğunda ya da kaydedildiğinde güncellenir).
static CURRENCIES: std::sync::LazyLock<dashmap::DashMap<GuildId, String>> = std::sync::LazyLock::new(dashmap::DashMap::new);

/// Ayarı okur ve para birimini belleğe yazar (komutlardan önce `pre_command` çağırır).
pub async fn load_settings(settings: &crate::settings::PluginSettings, db: &PgPool, guild_id: GuildId) -> anyhow::Result<std::sync::Arc<EconomySettings>> {
    let current = settings.get::<EconomySettings>(db, guild_id).await?;
    remember_currency(guild_id, &current.currency);
    Ok(current)
}

pub fn remember_currency(guild_id: GuildId, currency: &str) {
    if currency.trim().is_empty() {
        CURRENCIES.remove(&guild_id);
    } else {
        CURRENCIES.insert(guild_id, currency.trim().to_owned());
    }
}

/// Sunucunun para birimiyle: 1234567 → "1.234.567 ₺"
pub fn cash(guild_id: GuildId, amount: i64) -> String {
    match CURRENCIES.get(&guild_id) {
        Some(symbol) => format!("{} {}", grouped(amount), symbol.value()),
        None => money(amount),
    }
}

/// Saatte bir bakar; faizi açık sunucularda günde bir kez (Türkiye günü) bankadaki paraya faiz ekler.
pub fn spawn_interest(ctx: poise::serenity_prelude::Context, db: PgPool, redis: redis::aio::ConnectionManager, settings: crate::settings::PluginSettings) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            crate::supervise::round("banka faizi", Duration::from_secs(300), async {
                let day = crate::tz::turkey_now().format("%Y-%m-%d").to_string();
                for guild_id in ctx.cache.guilds() {
                    let Ok(current) = load_settings(&settings, &db, guild_id).await else { continue };
                    perks::hourly(&ctx, &db, &redis, guild_id, &current).await;
                    if let Err(e) = progress::draw_lottery(&ctx, &db, guild_id, &current).await {
                        tracing::warn!(guild = %guild_id, error = ?e, "Piyango çekilemedi");
                    }
                    if current.interest_permille == 0 || current.interest_cap == 0 {
                        continue;
                    }
                    // Aynı gün iki kez faiz verilmez (yeniden başlatmada da).
                    let mark = format!("eko:faiz:{guild_id}:{day}");
                    if !crate::cache::first_time(&redis, &mark, 3 * 86_400).await {
                        continue;
                    }
                    let paid = async {
                        let done = sqlx::query(
                            "UPDATE economy_accounts SET bank = bank + LEAST(bank::numeric * $2 / 1000, $3)::bigint
                             WHERE guild_id = $1 AND bank > 0",
                        )
                        .bind(snowflake(guild_id.get())?)
                        .bind(i64::from(current.interest_permille.min(MAX_INTEREST_PERMILLE)))
                        .bind(i64::from(current.interest_cap.min(MAX_INTEREST_CAP)))
                        .execute(&db)
                        .await?;
                        anyhow::Ok(done.rows_affected())
                    };
                    match paid.await {
                        Ok(rows) => tracing::info!(guild = %guild_id, rows, "Banka faizi verildi"),
                        Err(e) => {
                            tracing::warn!(guild = %guild_id, error = ?e, "Banka faizi verilemedi; sonraki saatte yeniden denenecek");
                            crate::cache::forget(&redis, &mark).await;
                        }
                    }
                }
            })
            .await;
        }
    });
}

fn grouped(amount: i64) -> String {
    let digits = amount.unsigned_abs().to_string();
    let mut out = String::new();
    if amount < 0 {
        out.push('-');
    }
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

/// 1234567 → "1.234.567 🪙" (sunucu bilinmiyorsa; bilinen yerde `cash`).
pub fn money(amount: i64) -> String {
    format!("{} {CURRENCY}", grouped(amount))
}

/// "500", "1.5k", "2m", "hepsi", "yarısı" → miktar. `available` "hepsi"/"yarısı" için kullanılır.
pub fn parse_amount(input: &str, available: i64) -> Result<i64, String> {
    let text = input.trim().to_lowercase().replace(' ', "");
    let invalid = || format!("`{input}` geçerli bir miktar değil (örn. 500, 1.5k, hepsi).");
    let amount = match text.as_str() {
        "hepsi" | "tümü" | "tamamı" | "all" => available,
        "yarısı" | "yarisi" | "half" => available / 2,
        _ => {
            // "1.5k" / "1,5k" → ondalık; "1.500" → binlik ayracı.
            let (number, multiplier) = match text.strip_suffix('k') {
                Some(n) => (n.replace(',', "."), 1_000.0),
                None => match text.strip_suffix('m') {
                    Some(n) => (n.replace(',', "."), 1_000_000.0),
                    None => (text.replace(['.', ','], ""), 1.0),
                },
            };
            let value: f64 = number.parse().map_err(|_| invalid())?;
            let value = (value * multiplier).floor();
            // NaN ve sonsuz da aralık dışında kalır.
            if !(0.0..=1e15).contains(&value) {
                return Err("Bu miktar geçerli değil.".to_owned());
            }
            value as i64
        }
    };
    if amount <= 0 {
        return Err("Miktar 0'dan büyük olmalı.".to_owned());
    }
    Ok(amount)
}

#[derive(Debug, Clone, Default)]
pub struct Account {
    pub wallet: i64,
    pub bank: i64,
    pub last_daily: Option<DateTime<Utc>>,
    pub daily_streak: i32,
    pub last_work: Option<DateTime<Utc>>,
    pub last_rob: Option<DateTime<Utc>>,
    pub prestige: i32,
    /// Seçilen meslek (`progress::CAREERS` anahtarı) ve toplam vardiya.
    pub job: Option<String>,
    pub shifts: i32,
    pub business_level: i32,
    pub business_since: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct AccountRow {
    wallet: i64,
    bank: i64,
    last_daily: Option<DateTime<Utc>>,
    daily_streak: i32,
    last_work: Option<DateTime<Utc>>,
    last_rob: Option<DateTime<Utc>>,
    prestige: i32,
    job: Option<String>,
    shifts: i32,
    business_level: i32,
    business_since: Option<DateTime<Utc>>,
}

fn ids(guild_id: GuildId, user: UserId) -> anyhow::Result<(i64, i64)> {
    Ok((snowflake(guild_id.get())?, snowflake(user.get())?))
}

pub async fn account(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Account> {
    let (g, u) = ids(guild_id, user)?;
    let row: Option<AccountRow> = sqlx::query_as(
        "SELECT wallet, bank, last_daily, daily_streak, last_work, last_rob, prestige, job, shifts, business_level, business_since
         FROM economy_accounts WHERE guild_id = $1 AND user_id = $2",
    )
    .bind(g)
    .bind(u)
    .fetch_optional(db)
    .await?;
    Ok(row.map_or_else(Account::default, |r| Account {
        wallet: r.wallet,
        bank: r.bank,
        last_daily: r.last_daily,
        daily_streak: r.daily_streak,
        last_work: r.last_work,
        prestige: r.prestige,
        job: r.job,
        shifts: r.shifts,
        business_level: r.business_level,
        business_since: r.business_since,
        last_rob: r.last_rob,
    }))
}

async fn ensure(db: &PgPool, g: i64, u: i64) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO economy_accounts (guild_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(g)
        .bind(u)
        .execute(db)
        .await?;
    Ok(())
}

/// Cüzdana para ekler; yeni bakiyeyi döner.
pub async fn add(db: impl sqlx::PgExecutor<'_>, guild_id: GuildId, user: UserId, amount: i64) -> anyhow::Result<i64> {
    let (g, u) = ids(guild_id, user)?;
    let wallet: i64 = sqlx::query_scalar(
        "INSERT INTO economy_accounts (guild_id, user_id, wallet) VALUES ($1, $2, GREATEST($3, 0))
         ON CONFLICT (guild_id, user_id) DO UPDATE SET wallet = GREATEST(economy_accounts.wallet + $3, 0)
         RETURNING wallet",
    )
    .bind(g)
    .bind(u)
    .bind(amount)
    .fetch_one(db)
    .await?;
    Ok(wallet)
}

/// Cüzdandan en fazla `amount` keser (cüzdan yetmezse kalanı); kesilen tutarı döner. Hesap yoksa 0, satır açılmaz.
pub async fn take_up_to(db: impl sqlx::PgExecutor<'_>, guild_id: GuildId, user: UserId, amount: i64) -> anyhow::Result<i64> {
    let (g, u) = ids(guild_id, user)?;
    // Tek ifade: satır kilitlenir, eski ve yeni değer aynı anda okunur (arada gelen para hesabı bozmaz).
    let taken: Option<i64> = sqlx::query_scalar(
        "WITH old AS (SELECT wallet FROM economy_accounts WHERE guild_id = $1 AND user_id = $2 FOR UPDATE)
         UPDATE economy_accounts a SET wallet = a.wallet - LEAST(old.wallet, $3)
         FROM old WHERE a.guild_id = $1 AND a.user_id = $2 RETURNING LEAST(old.wallet, $3)",
    )
    .bind(g)
    .bind(u)
    .bind(amount.max(0))
    .fetch_optional(db)
    .await?;
    Ok(taken.unwrap_or(0).max(0))
}

/// Cüzdandan harcar; yetmiyorsa `None`.
pub async fn spend(db: impl sqlx::PgExecutor<'_>, guild_id: GuildId, user: UserId, amount: i64) -> anyhow::Result<Option<i64>> {
    let (g, u) = ids(guild_id, user)?;
    Ok(sqlx::query_scalar(
        "UPDATE economy_accounts SET wallet = wallet - $3
         WHERE guild_id = $1 AND user_id = $2 AND wallet >= $3 RETURNING wallet",
    )
    .bind(g)
    .bind(u)
    .bind(amount)
    .fetch_optional(db)
    .await?)
}

/// Cüzdan ↔ banka. `to_bank` ise yatırır, değilse çeker. Yetmiyorsa `None`.
pub async fn move_bank(db: &PgPool, guild_id: GuildId, user: UserId, amount: i64, to_bank: bool) -> anyhow::Result<Option<(i64, i64)>> {
    let (g, u) = ids(guild_id, user)?;
    let sql = if to_bank {
        "UPDATE economy_accounts SET wallet = wallet - $3, bank = bank + $3
         WHERE guild_id = $1 AND user_id = $2 AND wallet >= $3 RETURNING wallet, bank"
    } else {
        "UPDATE economy_accounts SET wallet = wallet + $3, bank = bank - $3
         WHERE guild_id = $1 AND user_id = $2 AND bank >= $3 RETURNING wallet, bank"
    };
    Ok(sqlx::query_as(sql).bind(g).bind(u).bind(amount).fetch_optional(db).await?)
}

/// Bir üyeden diğerine para gönderir (tek işlem). Yetmiyorsa `false`.
pub async fn transfer(db: &PgPool, guild_id: GuildId, from: UserId, to: UserId, amount: i64) -> anyhow::Result<bool> {
    let (g, f) = ids(guild_id, from)?;
    let t = snowflake(to.get())?;
    let mut tx = db.begin().await?;
    let taken = sqlx::query(
        "UPDATE economy_accounts SET wallet = wallet - $3 WHERE guild_id = $1 AND user_id = $2 AND wallet >= $3",
    )
    .bind(g)
    .bind(f)
    .bind(amount)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if !taken {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO economy_accounts (guild_id, user_id, wallet) VALUES ($1, $2, $3)
         ON CONFLICT (guild_id, user_id) DO UPDATE SET wallet = economy_accounts.wallet + $3",
    )
    .bind(g)
    .bind(t)
    .bind(amount)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Bekleme süresi bittiyse `None`, bitmediyse kalan süre.
pub fn remaining(last: Option<DateTime<Utc>>, cooldown: Duration, now: DateTime<Utc>) -> Option<Duration> {
    let last = last?;
    let elapsed = (now - last).to_std().unwrap_or(Duration::ZERO);
    (elapsed < cooldown).then(|| cooldown.saturating_sub(elapsed))
}

/// "3 sa 12 dk", "45 dk", "20 sn"
pub fn format_wait(d: Duration) -> String {
    let secs = d.as_secs();
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s} sn"),
        (0, m) => format!("{m} dk"),
        (h, 0) => format!("{h} sa"),
        (h, m) => format!("{h} sa {m} dk"),
    }
}

pub enum Claim {
    Ok { amount: i64, wallet: i64, streak: i32 },
    Wait(Duration),
}

/// Günlük ödül: seri her gün artar (7 güne kadar bonus), 48 saat alınmazsa sıfırlanır.
pub async fn claim_daily(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Claim> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    let acc = account(db, guild_id, user).await?;
    let now = Utc::now();
    if let Some(wait) = remaining(acc.last_daily, DAILY_COOLDOWN, now) {
        return Ok(Claim::Wait(wait));
    }
    let streak = if remaining(acc.last_daily, STREAK_WINDOW, now).is_some() { acc.daily_streak + 1 } else { 1 };
    let amount = DAILY_BASE + DAILY_STREAK_BONUS * i64::from(streak - 1).min(DAILY_MAX_STREAK_BONUS_DAYS);
    // Aynı anda iki istek gelirse sadece biri geçer (last_daily değişmemiş olmalı).
    let wallet: Option<i64> = sqlx::query_scalar(
        "UPDATE economy_accounts SET wallet = wallet + $3, last_daily = $4, daily_streak = $5
         WHERE guild_id = $1 AND user_id = $2 AND last_daily IS NOT DISTINCT FROM $6 RETURNING wallet",
    )
    .bind(g)
    .bind(u)
    .bind(amount)
    .bind(now)
    .bind(streak)
    .bind(acc.last_daily)
    .fetch_optional(db)
    .await?;
    match wallet {
        Some(wallet) => Ok(Claim::Ok { amount, wallet, streak }),
        None => Ok(Claim::Wait(DAILY_COOLDOWN)),
    }
}

const JOBS: &[&str] = &[
    "Kafede garsonluk yaptın",
    "Komşunun bilgisayarını tamir ettin",
    "Kurye olarak paket dağıttın",
    "Bir Discord sunucusunda moderatörlük yaptın",
    "Pazarda domates sattın",
    "Bir web sitesi kodladın",
    "Simit sattın",
    "Köpek gezdirdin",
    "Düğünde DJ'lik yaptın",
    "Bir YouTube videosunun kurgusunu yaptın",
    "Taksi şoförlüğü yaptın",
    "Matematik özel dersi verdin",
];

pub enum Work {
    Ok { job: &'static str, amount: i64, wallet: i64 },
    Wait(Duration),
}

pub async fn work(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Work> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    let acc = account(db, guild_id, user).await?;
    let now = Utc::now();
    if let Some(wait) = remaining(acc.last_work, WORK_COOLDOWN, now) {
        return Ok(Work::Wait(wait));
    }
    // Meslek seçildiyse ücret aralığı meslekten gelir; her mesai bir vardiya sayılır.
    let (min, max, job) = match progress::career(acc.job.as_deref()) {
        Some(c) => (c.min, c.max, c.name),
        None => (
            WORK_MIN,
            WORK_MAX,
            JOBS.get(usize::try_from(rand_util::below(JOBS.len() as u64)).unwrap_or(0)).copied().unwrap_or("Çalıştın"),
        ),
    };
    let amount = i64::try_from(min + rand_util::below(max - min + 1))?;
    let wallet: Option<i64> = sqlx::query_scalar(
        "UPDATE economy_accounts SET wallet = wallet + $3, last_work = $4, shifts = shifts + 1
         WHERE guild_id = $1 AND user_id = $2 AND last_work IS NOT DISTINCT FROM $5 RETURNING wallet",
    )
    .bind(g)
    .bind(u)
    .bind(amount)
    .bind(now)
    .bind(acc.last_work)
    .fetch_optional(db)
    .await?;
    match wallet {
        Some(wallet) => Ok(Work::Ok { job, amount, wallet }),
        None => Ok(Work::Wait(WORK_COOLDOWN)),
    }
}

pub enum Rob {
    Success(i64),
    /// Yakalandı; ödenen ceza.
    Caught(i64),
    Wait(Duration),
    TargetTooPoor,
    /// Soyan kişinin cezayı ödeyecek parası yok.
    RobberTooPoor,
    /// Hedefin asma kilidi vardı: kilit kırıldı, soygun hakkı harcandı.
    Padlock,
}

/// Soygun: başarılıysa hedefin cüzdanının %10-30'u alınır; yakalanırsa kendi cüzdanından ceza ödenir.
pub async fn rob(db: &PgPool, redis: &redis::aio::ConnectionManager, guild_id: GuildId, robber: UserId, target: UserId) -> anyhow::Result<Rob> {
    let (g, r) = ids(guild_id, robber)?;
    let t = snowflake(target.get())?;
    ensure(db, g, r).await?;
    let me = account(db, guild_id, robber).await?;
    let now = Utc::now();
    if let Some(wait) = remaining(me.last_rob, ROB_COOLDOWN, now) {
        return Ok(Rob::Wait(wait));
    }
    if me.wallet < ROB_MIN_TARGET / 2 {
        return Ok(Rob::RobberTooPoor);
    }
    let victim = account(db, guild_id, target).await?;
    if victim.wallet < ROB_MIN_TARGET {
        return Ok(Rob::TargetTooPoor);
    }

    let mut tx = db.begin().await?;
    let started = sqlx::query(
        "UPDATE economy_accounts SET last_rob = $3 WHERE guild_id = $1 AND user_id = $2 AND last_rob IS NOT DISTINCT FROM $4",
    )
    .bind(g)
    .bind(r)
    .bind(now)
    .bind(me.last_rob)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if !started {
        return Ok(Rob::Wait(ROB_COOLDOWN));
    }
    // Kilit ancak soygun gerçekten başlayınca kırılır: beklemedeki ya da parasız üye kilit kıramaz.
    if items::break_padlock(redis, guild_id, target).await? {
        tx.commit().await?;
        return Ok(Rob::Padlock);
    }

    let result = if rand_util::below(100) < ROB_SUCCESS_PERCENT {
        let percent = i64::try_from(10 + rand_util::below(21))?; // %10-30
        // Hedefin satırı kilitlenir; bu arada başka bir işlem cüzdanı değiştiremez.
        let victim_wallet: Option<i64> =
            sqlx::query_scalar("SELECT wallet FROM economy_accounts WHERE guild_id = $1 AND user_id = $2 FOR UPDATE")
                .bind(g)
                .bind(t)
                .fetch_optional(&mut *tx)
                .await?;
        let stolen = victim_wallet.filter(|w| *w >= ROB_MIN_TARGET).map(|w| w * percent / 100);
        match stolen {
            Some(stolen) if stolen > 0 => {
                sqlx::query("UPDATE economy_accounts SET wallet = wallet - $3 WHERE guild_id = $1 AND user_id = $2")
                    .bind(g)
                    .bind(t)
                    .bind(stolen)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE economy_accounts SET wallet = wallet + $3 WHERE guild_id = $1 AND user_id = $2")
                    .bind(g)
                    .bind(r)
                    .bind(stolen)
                    .execute(&mut *tx)
                    .await?;
                Rob::Success(stolen)
            }
            _ => Rob::TargetTooPoor,
        }
    } else {
        // Ceza: kendi cüzdanının %10-20'si (en az 50), cüzdandan fazla olamaz.
        let percent = i64::try_from(10 + rand_util::below(11))?;
        let fine = (me.wallet * percent / 100).max(50).min(me.wallet);
        // Kurban yalnız gerçekten kesileni alır (arada harcanan para yoktan var edilmez).
        let fine = take_up_to(&mut *tx, guild_id, robber, fine).await?;
        sqlx::query(
            "INSERT INTO economy_accounts (guild_id, user_id, wallet) VALUES ($1, $2, $3)
             ON CONFLICT (guild_id, user_id) DO UPDATE SET wallet = economy_accounts.wallet + $3",
        )
        .bind(g)
        .bind(t)
        .bind(fine)
        .execute(&mut *tx)
        .await?;
        Rob::Caught(fine)
    };
    tx.commit().await?;
    Ok(result)
}

/// (üye, toplam) — cüzdan + banka.
pub async fn leaderboard(db: &PgPool, guild_id: GuildId, limit: i64) -> anyhow::Result<Vec<(UserId, i64)>> {
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT user_id, wallet + bank AS total FROM economy_accounts
         WHERE guild_id = $1 AND wallet + bank > 0 ORDER BY total DESC LIMIT $2",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(u, total)| to_id(Some(u)).map(|u| (UserId::new(u), total)))
        .collect())
}

/// Yöneticinin bir üyeyi sıfırlaması: cüzdan, banka, envanter, piyango biletleri ve hisseler (kalan hisse satılıp paraya dönerdi).
pub async fn reset(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<()> {
    let (g, u) = ids(guild_id, user)?;
    let mut tx = db.begin().await?;
    for sql in [
        "UPDATE economy_accounts SET wallet = 0, bank = 0 WHERE guild_id = $1 AND user_id = $2",
        "DELETE FROM economy_inventory WHERE guild_id = $1 AND user_id = $2",
        "DELETE FROM economy_lottery WHERE guild_id = $1 AND user_id = $2",
        "DELETE FROM stock_holdings WHERE guild_id = $1 AND user_id = $2",
    ] {
        sqlx::query(sql).bind(g).bind(u).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

// ===================== Mağaza =====================

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct ShopItem {
    pub id: i64,
    pub name: String,
    pub price: i64,
    pub role_id: Option<i64>,
    pub description: Option<String>,
    /// Kullanılabilir ürün: envantere girer, `/ekonomi kullan` ile kullanılır (rolü varsa o zaman verilir).
    pub usable: bool,
    /// Kullanınca envanterden düşer.
    pub consume: bool,
    /// Alınca hemen kullanılır.
    pub auto_use: bool,
    /// Kalan stok (`None` = sınırsız).
    pub stock: Option<i32>,
    /// Envanterde kişi başına en fazla.
    pub max_per_user: Option<i32>,
    pub buy_message: Option<String>,
    pub use_message: Option<String>,
    /// `items::Effect` anahtarı (XP iksiri, asma kilit, ganimet kutusu, para kesesi).
    pub effect: Option<String>,
    pub effect_value: i64,
    pub effect_hours: i32,
}

impl ShopItem {
    /// Kullanınca envanterden düşer mi? Para veren ürün "yok olmasın" işaretli olsa da düşer; yoksa bir kez alan sınırsız para çekerdi.
    pub fn used_up(&self) -> bool {
        let effect = self.effect.as_deref().and_then(items::Effect::from_key);
        self.consume || matches!(effect, Some(items::Effect::Money | items::Effect::Lootbox))
    }
}

/// Ürün sorgusu: sütunlar sabit, yalnız WHERE kısmı eklenir.
macro_rules! item_sql {
    ($tail:literal) => {
        concat!("SELECT id, name, price, role_id, description, usable, consume, auto_use, stock, max_per_user, buy_message, use_message, effect, effect_value, effect_hours FROM shop_items ", $tail)
    };
}

/// Ürün ekleme / güncelleme girdisi.
#[derive(Debug, Clone, Default)]
pub struct NewItem<'a> {
    pub name: &'a str,
    pub price: i64,
    pub role: Option<RoleId>,
    pub description: Option<&'a str>,
    pub usable: bool,
    pub consume: bool,
    pub auto_use: bool,
    pub stock: Option<i32>,
    pub max_per_user: Option<i32>,
    pub buy_message: Option<&'a str>,
    pub use_message: Option<&'a str>,
    pub effect: Option<items::Effect>,
    pub effect_value: i64,
    pub effect_hours: i32,
}

/// Satın alma / kullanma mesajındaki değişkenler.
pub fn item_message(template: &str, user: UserId, item: &str, amount: i64) -> String {
    let mention = format!("<@{user}>");
    template
        .replace("{kullanıcı}", &mention)
        .replace("{kullanici}", &mention)
        .replace("{ürün}", item)
        .replace("{urun}", item)
        .replace("{adet}", &amount.to_string())
}

pub enum Buy {
    Ok { wallet: i64 },
    NoMoney { wallet: i64 },
    NoStock { left: i32 },
    Limit { max: i32, have: i32 },
    /// Rol verilemedi; para çekilmedi, stok düşmedi.
    NoRole(serenity::Error),
}

/// Satın alma tek işlemde: stok düşer, kişi başı sınıra bakılır, para çekilir, envantere eklenir.
/// Rol ürünü (kullanılamaz) envantere girmez: rolü `give` verir, veremezse satın alma geri alınır.
pub async fn buy(
    db: &PgPool,
    guild_id: GuildId,
    user: UserId,
    item: &ShopItem,
    quantity: i32,
    give: impl std::future::Future<Output = serenity::Result<()>>,
) -> anyhow::Result<Buy> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    let mut tx = db.begin().await?;
    if let Some(max) = item.max_per_user {
        // Hesap satırı kilitlenir: aynı üyenin eşzamanlı iki alımı sırayla sayılır (sınır delinmez).
        sqlx::query("SELECT 1 FROM economy_accounts WHERE guild_id = $1 AND user_id = $2 FOR UPDATE").bind(g).bind(u).execute(&mut *tx).await?;
        let have: i32 = sqlx::query_scalar("SELECT COALESCE((SELECT quantity FROM economy_inventory WHERE guild_id = $1 AND user_id = $2 AND item_id = $3), 0)")
            .bind(g)
            .bind(u)
            .bind(item.id)
            .fetch_one(&mut *tx)
            .await?;
        if have + quantity > max {
            return Ok(Buy::Limit { max, have });
        }
    }
    let stocked: Option<Option<i32>> = sqlx::query_scalar(
        "UPDATE shop_items SET stock = stock - $2 WHERE id = $1 AND (stock IS NULL OR stock >= $2) RETURNING stock",
    )
    .bind(item.id)
    .bind(quantity)
    .fetch_optional(&mut *tx)
    .await?;
    if stocked.is_none() {
        let left: Option<i32> = sqlx::query_scalar("SELECT stock FROM shop_items WHERE id = $1").bind(item.id).fetch_optional(&mut *tx).await?.flatten();
        return Ok(Buy::NoStock { left: left.unwrap_or(0) });
    }
    let total = item.price.saturating_mul(i64::from(quantity));
    let Some(wallet) = spend(&mut *tx, guild_id, user, total).await? else {
        let wallet = sqlx::query_scalar("SELECT wallet FROM economy_accounts WHERE guild_id = $1 AND user_id = $2").bind(g).bind(u).fetch_one(&mut *tx).await?;
        return Ok(Buy::NoMoney { wallet });
    };
    if item.usable || item.role_id.is_none() {
        give_items(&mut *tx, guild_id, user, item.id, quantity).await?;
    }
    if let Err(e) = give.await {
        return Ok(Buy::NoRole(e));
    }
    tx.commit().await?;
    Ok(Buy::Ok { wallet })
}

/// Envantere `n` adet ekler.
pub async fn give_items(db: impl sqlx::PgExecutor<'_>, guild_id: GuildId, user: UserId, item_id: i64, n: i32) -> anyhow::Result<()> {
    let (g, u) = ids(guild_id, user)?;
    sqlx::query(
        "INSERT INTO economy_inventory (guild_id, user_id, item_id, quantity) VALUES ($1, $2, $3, $4)
         ON CONFLICT (guild_id, user_id, item_id) DO UPDATE SET quantity = economy_inventory.quantity + EXCLUDED.quantity",
    )
    .bind(g)
    .bind(u)
    .bind(item_id)
    .bind(n)
    .execute(db)
    .await?;
    Ok(())
}

/// Envanterden `n` adet düşer (yetmezse hiçbir şey yapmaz). Kalan adedi döner.
pub async fn take_items(db: &mut sqlx::PgConnection, guild_id: GuildId, user: UserId, item_id: i64, n: i32) -> anyhow::Result<Option<i32>> {
    let (g, u) = ids(guild_id, user)?;
    let left: Option<i32> = sqlx::query_scalar(
        "UPDATE economy_inventory SET quantity = quantity - $4
         WHERE guild_id = $1 AND user_id = $2 AND item_id = $3 AND quantity >= $4 RETURNING quantity",
    )
    .bind(g)
    .bind(u)
    .bind(item_id)
    .bind(n)
    .fetch_optional(&mut *db)
    .await?;
    if left == Some(0) {
        sqlx::query("DELETE FROM economy_inventory WHERE guild_id = $1 AND user_id = $2 AND item_id = $3 AND quantity = 0")
            .bind(g)
            .bind(u)
            .bind(item_id)
            .execute(db)
            .await?;
    }
    Ok(left)
}

/// Üyenin bu üründen kaç adedi var.
pub async fn owned(db: &PgPool, guild_id: GuildId, user: UserId, item_id: i64) -> anyhow::Result<i32> {
    let (g, u) = ids(guild_id, user)?;
    Ok(sqlx::query_scalar("SELECT quantity FROM economy_inventory WHERE guild_id = $1 AND user_id = $2 AND item_id = $3")
        .bind(g)
        .bind(u)
        .bind(item_id)
        .fetch_optional(db)
        .await?
        .unwrap_or(0))
}

/// Hediye: bir adedi başka üyeye taşır (tek işlem).
pub async fn gift(db: &PgPool, guild_id: GuildId, from: UserId, to: UserId, item_id: i64) -> anyhow::Result<bool> {
    let (g, f) = ids(guild_id, from)?;
    let t = snowflake(to.get())?;
    let mut tx = db.begin().await?;
    let taken = sqlx::query("UPDATE economy_inventory SET quantity = quantity - 1 WHERE guild_id = $1 AND user_id = $2 AND item_id = $3 AND quantity >= 1")
        .bind(g)
        .bind(f)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;
    if taken.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query("DELETE FROM economy_inventory WHERE guild_id = $1 AND user_id = $2 AND item_id = $3 AND quantity = 0")
        .bind(g)
        .bind(f)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO economy_inventory (guild_id, user_id, item_id, quantity) VALUES ($1, $2, $3, 1)
         ON CONFLICT (guild_id, user_id, item_id) DO UPDATE SET quantity = economy_inventory.quantity + 1",
    )
    .bind(g)
    .bind(t)
    .bind(item_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Sunucunun bütün ekonomisini sıfırlar (cüzdan, banka, envanter, piyango, hisseler). Mağaza kalır.
pub async fn reset_guild(db: &PgPool, guild_id: GuildId) -> anyhow::Result<u64> {
    let g = snowflake(guild_id.get())?;
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM economy_inventory WHERE guild_id = $1").bind(g).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM economy_lottery WHERE guild_id = $1").bind(g).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM stock_holdings WHERE guild_id = $1").bind(g).execute(&mut *tx).await?;
    let done = sqlx::query("DELETE FROM economy_accounts WHERE guild_id = $1").bind(g).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(done.rows_affected())
}

impl ShopItem {
    pub fn role(&self) -> Option<RoleId> {
        to_id(self.role_id).map(RoleId::new)
    }
}

pub const MAX_SHOP_ITEMS: i64 = 25;

pub async fn shop(db: impl sqlx::PgExecutor<'_>, guild_id: GuildId) -> anyhow::Result<Vec<ShopItem>> {
    Ok(sqlx::query_as(item_sql!("WHERE guild_id = $1 ORDER BY price, name"))
        .bind(snowflake(guild_id.get())?)
        .fetch_all(db)
        .await?)
}

pub async fn find_item(db: &PgPool, guild_id: GuildId, name: &str) -> anyhow::Result<Option<ShopItem>> {
    Ok(sqlx::query_as(item_sql!("WHERE guild_id = $1 AND lower(name) = lower($2)"))
    .bind(snowflake(guild_id.get())?)
    .bind(name.trim())
    .fetch_optional(db)
    .await?)
}

pub async fn add_item(db: &PgPool, guild_id: GuildId, item: &NewItem<'_>) -> anyhow::Result<()> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM shop_items WHERE guild_id = $1 AND lower(name) <> lower($2)")
        .bind(snowflake(guild_id.get())?)
        .bind(item.name.trim())
        .fetch_one(db)
        .await?;
    if count >= MAX_SHOP_ITEMS {
        bail!("mağazada en fazla {MAX_SHOP_ITEMS} ürün olabilir");
    }
    sqlx::query(
        "INSERT INTO shop_items (guild_id, name, price, role_id, description, usable, consume, auto_use, stock, max_per_user, buy_message, use_message, effect, effect_value, effect_hours)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (guild_id, lower(name)) DO UPDATE
             SET price = EXCLUDED.price, role_id = EXCLUDED.role_id, description = EXCLUDED.description,
                 usable = EXCLUDED.usable, consume = EXCLUDED.consume, auto_use = EXCLUDED.auto_use, stock = EXCLUDED.stock,
                 max_per_user = EXCLUDED.max_per_user, buy_message = EXCLUDED.buy_message, use_message = EXCLUDED.use_message,
                 effect = EXCLUDED.effect, effect_value = EXCLUDED.effect_value, effect_hours = EXCLUDED.effect_hours",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(item.name.trim())
    .bind(item.price)
    .bind(item.role.map(|r| snowflake(r.get())).transpose()?)
    .bind(item.description)
    .bind(item.usable)
    .bind(item.consume)
    .bind(item.auto_use && item.usable)
    .bind(item.stock)
    .bind(item.max_per_user)
    .bind(item.buy_message)
    .bind(item.use_message)
    .bind(item.effect.map(items::Effect::key))
    .bind(item.effect_value)
    .bind(item.effect_hours)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn remove_item(db: &PgPool, guild_id: GuildId, name: &str) -> anyhow::Result<bool> {
    let result = sqlx::query("DELETE FROM shop_items WHERE guild_id = $1 AND lower(name) = lower($2)")
        .bind(snowflake(guild_id.get())?)
        .bind(name.trim())
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// (ürün adı, adet)
pub async fn inventory(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Vec<(String, i32)>> {
    let (g, u) = ids(guild_id, user)?;
    Ok(sqlx::query_as(
        "SELECT s.name, i.quantity FROM economy_inventory i JOIN shop_items s ON s.id = i.item_id
         WHERE i.guild_id = $1 AND i.user_id = $2 ORDER BY s.name",
    )
    .bind(g)
    .bind(u)
    .fetch_all(db)
    .await?)
}

/// Gerçek PostgreSQL ile para akışı (Discord'a bağlanmaz; sahte sunucu ID'si 1 kullanılır). Elle:
/// `cargo test live_economy_flow -- --ignored --nocapture`
#[cfg(test)]
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir (docker compose up)"]
    async fn live_reset_leaves_nothing_to_sell() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let (guild, user, other) = (GuildId::new(9401), UserId::new(11), UserId::new(12));
        let stock = stocks::STOCKS.first().ok_or_else(|| anyhow::anyhow!("hisse yok"))?;
        for member in [user, other] {
            add(&db, guild, member, 1_000_000).await?;
            assert!(matches!(stocks::buy(&db, guild, member, stock, 2, 0).await?, stocks::Trade::Done { .. }));
            assert!(matches!(progress::buy_tickets(&db, guild, member, 3, 10).await?, progress::Ticket::Ok));
        }
        reset(&db, guild, user).await?;
        assert!(stocks::holdings(&db, guild, user).await?.is_empty());
        assert_eq!(progress::lottery_state(&db, guild, user, 10).await?, (3, 0, 30), "öbür üyeye dokunulmaz");
        assert_eq!(account(&db, guild, user).await?.wallet, 0);
        reset_guild(&db, guild).await?;
        assert!(stocks::holdings(&db, guild, other).await?.is_empty());
        assert_eq!(progress::lottery_state(&db, guild, other, 10).await?, (0, 0, 0));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir (docker compose up)"]
    async fn live_economy_flow() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let url = std::env::var("DATABASE_URL")?;
        let config = crate::config::DatabaseConfig { url, max_connections: 2 };
        let db = crate::db::connect(&config).await?;
        let guild = GuildId::new(1);
        let (a, b) = (UserId::new(11), UserId::new(22));
        let clean = || async {
            sqlx::query("DELETE FROM economy_accounts WHERE guild_id = 1").execute(&db).await?;
            sqlx::query("DELETE FROM shop_items WHERE guild_id = 1").execute(&db).await?;
            anyhow::Ok(())
        };
        clean().await?;

        // Günlük: ilk alım 200, hemen tekrar alınamaz.
        let Claim::Ok { amount, wallet, streak } = claim_daily(&db, guild, a).await? else {
            anyhow::bail!("ilk günlük alınamadı");
        };
        assert_eq!((amount, wallet, streak), (DAILY_BASE, DAILY_BASE, 1));
        assert!(matches!(claim_daily(&db, guild, a).await?, Claim::Wait(_)));

        // Aynı anda iki günlük isteği: sadece biri geçmeli.
        sqlx::query("UPDATE economy_accounts SET last_daily = now() - interval '25 hours' WHERE guild_id = 1 AND user_id = 11")
            .execute(&db)
            .await?;
        let (x, y) = tokio::join!(claim_daily(&db, guild, a), claim_daily(&db, guild, a));
        let granted = [x?, y?].iter().filter(|c| matches!(c, Claim::Ok { .. })).count();
        assert_eq!(granted, 1, "günlük iki kez verildi");
        let acc = account(&db, guild, a).await?;
        assert_eq!(acc.daily_streak, 2);
        assert_eq!(acc.wallet, DAILY_BASE * 2 + DAILY_STREAK_BONUS);

        // Banka ve harcama sınırları.
        assert_eq!(move_bank(&db, guild, a, 100, true).await?, Some((acc.wallet - 100, 100)));
        assert_eq!(move_bank(&db, guild, a, 1_000_000, true).await?, None);
        assert_eq!(spend(&db, guild, a, 1_000_000).await?, None);

        // Transfer: yeni hesaba gider, fazlası reddedilir.
        assert!(transfer(&db, guild, a, b, 50).await?);
        assert!(!transfer(&db, guild, a, b, 1_000_000).await?);
        assert_eq!(account(&db, guild, b).await?.wallet, 50);

        // Çalış: bir kez, sonra bekleme.
        assert!(matches!(work(&db, guild, b).await?, Work::Ok { .. }));
        assert!(matches!(work(&db, guild, b).await?, Work::Wait(_)));

        // Soygun: toplam para korunur (sadece el değiştirir).
        add(&db, guild, b, 1000).await?;
        let before = account(&db, guild, a).await?.wallet + account(&db, guild, b).await?.wallet;
        // Kilit: parasız soyguncu kıramaz; kırılınca bekleme başlar, beklemedeki ikinci kilidi kıramaz.
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let lock = || async {
            redis::cmd("SET").arg(items::padlock_key(guild, b)).arg(1).arg("EX").arg(60).query_async::<()>(&mut redis.clone()).await
        };
        lock().await?;
        assert!(matches!(rob(&db, &redis, guild, UserId::new(33), b).await?, Rob::RobberTooPoor));
        assert!(matches!(rob(&db, &redis, guild, a, b).await?, Rob::Padlock));
        lock().await?;
        assert!(matches!(rob(&db, &redis, guild, a, b).await?, Rob::Wait(_)));
        assert!(items::break_padlock(&redis, guild, b).await?, "beklemedeki üye kilidi kırdı");
        sqlx::query("UPDATE economy_accounts SET last_rob = NULL WHERE guild_id = 1").execute(&db).await?;
        let result = rob(&db, &redis, guild, a, b).await?;
        let after = account(&db, guild, a).await?.wallet + account(&db, guild, b).await?.wallet;
        assert_eq!(before, after, "soygunda para yoktan var oldu veya kayboldu");
        println!("soygun sonucu: {}", match result {
            Rob::Success(n) => format!("başarılı +{n}"),
            Rob::Caught(n) => format!("yakalandı -{n}"),
            _ => "başka".to_owned(),
        });
        assert!(matches!(rob(&db, &redis, guild, a, b).await?, Rob::Wait(_)));

        // Cüzdan eksiye düşmez.
        assert_eq!(add(&db, guild, b, -1_000_000).await?, 0);

        // Mağaza: aynı adla ekleme günceller, envantere eklenir.
        add_item(&db, guild, &NewItem { name: "Çay", price: 25, description: Some("Demli"), ..NewItem::default() }).await?;
        add_item(&db, guild, &NewItem { name: "çay", price: 30, stock: Some(2), max_per_user: Some(3), usable: true, ..NewItem::default() }).await?;
        let items = shop(&db, guild).await?;
        assert_eq!(items.len(), 1);
        let tea = find_item(&db, guild, "ÇAY").await?;
        let tea_id = tea.as_ref().map(|t| t.id).ok_or_else(|| anyhow::anyhow!("ürün yok"))?;
        assert_eq!(tea.map(|t| t.price), Some(30));
        give_items(&db, guild, a, tea_id, 1).await?;
        give_items(&db, guild, a, tea_id, 1).await?;
        assert_eq!(inventory(&db, guild, a).await?, vec![("Çay".to_owned(), 2)]);
        // Stok 2, kişi başı 3: 2 tane varken 2 daha alınamaz; hediye ve kullanma.
        let tea = find_item(&db, guild, "çay").await?.ok_or_else(|| anyhow::anyhow!("ürün yok"))?;
        add(&db, guild, a, 1_000).await?;
        assert!(matches!(buy(&db, guild, a, &tea, 2, async { Ok(()) }).await?, Buy::Limit { max: 3, have: 2 }));
        assert!(matches!(buy(&db, guild, b, &tea, 3, async { Ok(()) }).await?, Buy::NoStock { left: 2 }));
        // Rol verilemezse para ve stok yerinde kalır.
        let wallet = account(&db, guild, a).await?.wallet;
        assert!(matches!(buy(&db, guild, a, &tea, 1, async { Err(serenity::Error::Other("yetki yok")) }).await?, Buy::NoRole(_)));
        assert_eq!(account(&db, guild, a).await?.wallet, wallet);
        assert_eq!(find_item(&db, guild, "çay").await?.and_then(|t| t.stock), Some(2));
        assert_eq!(owned(&db, guild, a, tea_id).await?, 2);
        assert!(gift(&db, guild, a, b, tea_id).await?);
        assert_eq!(owned(&db, guild, b, tea_id).await?, 1);
        assert_eq!(take_items(&mut *db.acquire().await?, guild, b, tea_id, 1).await?, Some(0));
        assert_eq!(owned(&db, guild, b, tea_id).await?, 0);
        // Son adet de hediye edilir ve üretimde harcanır.
        assert!(gift(&db, guild, a, b, tea_id).await?);
        assert_eq!((owned(&db, guild, a, tea_id).await?, owned(&db, guild, b, tea_id).await?), (0, 1));
        add_item(&db, guild, &NewItem { name: "Demlik", price: 1, ..NewItem::default() }).await?;
        let pot = find_item(&db, guild, "demlik").await?.ok_or_else(|| anyhow::anyhow!("ürün yok"))?.id;
        items::set_recipe(&db, guild, pot, &[(tea_id, 1)]).await?;
        assert!(matches!(items::craft(&db, guild, b, pot).await?, items::Craft::Done));
        assert_eq!((owned(&db, guild, b, tea_id).await?, owned(&db, guild, b, pot).await?), (0, 1));

        let top = leaderboard(&db, guild, 10).await?;
        assert_eq!(top.first().map(|(u, _)| *u), Some(a));

        clean().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_money_turkish_style() {
        assert_eq!(money(0), "0 🪙");
        assert_eq!(money(999), "999 🪙");
        assert_eq!(money(1_000), "1.000 🪙");
        assert_eq!(money(1_234_567), "1.234.567 🪙");
        assert_eq!(money(-1_500), "-1.500 🪙");
    }

    #[test]
    fn parses_amounts() {
        assert_eq!(parse_amount("500", 0), Ok(500));
        assert_eq!(parse_amount("1.500", 0), Ok(1500));
        assert_eq!(parse_amount("1,5k", 0), Ok(1500));
        assert_eq!(parse_amount("2m", 0), Ok(2_000_000));
        assert_eq!(parse_amount("hepsi", 750), Ok(750));
        assert_eq!(parse_amount("yarısı", 751), Ok(375));
        assert!(parse_amount("0", 0).is_err());
        assert!(parse_amount("hepsi", 0).is_err());
        assert!(parse_amount("-5", 0).is_err());
        assert!(parse_amount("elma", 0).is_err());
    }

    #[test]
    fn cooldowns() {
        let now = Utc::now();
        assert_eq!(remaining(None, WORK_COOLDOWN, now), None);
        let recent = now - chrono::Duration::minutes(20);
        let left = remaining(Some(recent), WORK_COOLDOWN, now).map(|d| d.as_secs() / 60);
        assert_eq!(left, Some(40));
        let old = now - chrono::Duration::hours(2);
        assert_eq!(remaining(Some(old), WORK_COOLDOWN, now), None);
    }

    #[test]
    fn formats_waits() {
        assert_eq!(format_wait(Duration::from_secs(20)), "20 sn");
        assert_eq!(format_wait(Duration::from_secs(45 * 60)), "45 dk");
        assert_eq!(format_wait(Duration::from_secs(3 * 3600)), "3 sa");
        assert_eq!(format_wait(Duration::from_secs(3 * 3600 + 12 * 60)), "3 sa 12 dk");
    }
}
