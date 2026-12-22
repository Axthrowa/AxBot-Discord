//! Ekonomi 2.0 eklentileri: kazanç artışları, haftalık maaş, servete göre rol, suç / dilen.
//!
//! Maaş ve servet rolleri faiz döngüsüyle (saatte bir) çalışır; maaş Redis `SET NX` ile haftada bir kez verilir.

use chrono::{Datelike, Timelike, Utc};
use poise::serenity_prelude::{self as serenity, GuildId, RoleId, UserId};
use sqlx::PgPool;
use tracing::{info, warn};

use super::{ensure, ids, EconomySettings};
use crate::db::snowflake;
use crate::rand_util;

pub const MAX_BOOSTS: usize = 10;
pub const MAX_BOOST_PERCENT: u32 = 500;
pub const MAX_ROLE_RULES: usize = 15;
pub const MAX_SALARY: i64 = 1_000_000;
const DAY_NAMES: [&str; 7] = ["pzt", "sal", "çar", "per", "cum", "cmt", "paz"];

/// Belli gün ve saatlerde kazanca yüzde ekleme (ör. hafta sonu %100).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EarnBoost {
    /// 1 = Pazartesi … 7 = Pazar; boşsa her gün.
    pub days: Vec<u8>,
    /// Türkiye saati, [başlangıç, bitiş). 0-24 = bütün gün.
    pub start_hour: u8,
    pub end_hour: u8,
    pub percent: u32,
    /// `true`: kazanca değil kayba uygulanır (kaybedilen bahsin / cezanın yüzdesi geri verilir, en fazla %100).
    pub losses: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RoleAmount {
    pub role: u64,
    pub amount: i64,
}

/// Türkiye saatiyle (hafta günü 1-7, saat).
fn local_now() -> (u8, u8) {
    let now = Utc::now() + chrono::Duration::hours(3);
    (u8::try_from(now.weekday().number_from_monday()).unwrap_or(1), u8::try_from(now.hour()).unwrap_or(0))
}

/// O anda geçerli en yüksek artış yüzdesi (artışlar toplanmaz).
pub fn active_percent(boosts: &[EarnBoost], weekday: u8, hour: u8, losses: bool) -> u32 {
    boosts
        .iter()
        .filter(|b| b.losses == losses)
        .filter(|b| b.days.is_empty() || b.days.contains(&weekday))
        .filter(|b| b.start_hour <= hour && hour < b.end_hour)
        .map(|b| b.percent.min(MAX_BOOST_PERCENT))
        .max()
        .unwrap_or(0)
}

/// Kazanca eklenecek miktar (şu an için).
pub fn boost_extra(settings: &EconomySettings, amount: i64) -> (i64, u32) {
    let (weekday, hour) = local_now();
    let percent = active_percent(&settings.boosts, weekday, hour, false);
    (amount.max(0).saturating_mul(i64::from(percent)) / 100, percent)
}

/// Kayıp artışı: kaybedilen miktarın geri verilecek kısmı (en fazla tamamı).
pub fn loss_refund(settings: &EconomySettings, lost: i64) -> i64 {
    let (weekday, hour) = local_now();
    let percent = active_percent(&settings.boosts, weekday, hour, true).min(100);
    lost.max(0).saturating_mul(i64::from(percent)) / 100
}

/// Panel metni: her satır `günler saat yüzde`, ör. `cmt,paz 0-24 100` ya da `her 20-22 50`.
pub fn parse_boosts(text: &str) -> Result<Vec<EarnBoost>, String> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mut parts: Vec<&str> = line.split_whitespace().collect();
        let losses = parts.last().is_some_and(|p| p.to_lowercase() == "kayıp" || p.to_lowercase() == "kayip");
        if losses {
            parts.pop();
        }
        let [days, hours, percent] = parts.as_slice() else {
            return Err(format!("“{line}”: üç parça olmalı (günler, saat aralığı, yüzde; kayba uygulanacaksa sona `kayıp`)."));
        };
        let days: Vec<u8> = if days.eq_ignore_ascii_case("her") {
            Vec::new()
        } else {
            days.to_lowercase()
                .split(',')
                .map(|d| DAY_NAMES.iter().position(|n| *n == d.trim()).and_then(|i| u8::try_from(i + 1).ok()).ok_or_else(|| format!("“{d}” gün adı değil (pzt, sal, çar, per, cum, cmt, paz).")))
                .collect::<Result<_, _>>()?
        };
        let (start, end) = hours.split_once('-').ok_or_else(|| format!("“{hours}”: saat aralığı 20-23 biçiminde olmalı."))?;
        let (start_hour, end_hour): (u8, u8) = (start.parse().map_err(|_| format!("“{start}” saat değil."))?, end.parse().map_err(|_| format!("“{end}” saat değil."))?);
        if start_hour >= end_hour || end_hour > 24 {
            return Err(format!("“{hours}”: başlangıç bitişten küçük, bitiş en fazla 24 olmalı."));
        }
        let percent: u32 = percent.trim_start_matches('%').parse().map_err(|_| format!("“{percent}” yüzde değil."))?;
        if !(1..=MAX_BOOST_PERCENT).contains(&percent) {
            return Err(format!("Yüzde 1 ile {MAX_BOOST_PERCENT} arasında olmalı."));
        }
        out.push(EarnBoost { days, start_hour, end_hour, percent, losses });
    }
    if out.len() > MAX_BOOSTS {
        return Err(format!("En fazla {MAX_BOOSTS} artış."));
    }
    Ok(out)
}

pub fn boosts_text(boosts: &[EarnBoost]) -> String {
    boosts
        .iter()
        .map(|b| {
            let days = if b.days.is_empty() {
                "her".to_owned()
            } else {
                b.days.iter().filter_map(|d| DAY_NAMES.get(usize::from(*d).wrapping_sub(1))).copied().collect::<Vec<_>>().join(",")
            };
            format!("{days} {}-{} {}{}", b.start_hour, b.end_hour, b.percent, if b.losses { " kayıp" } else { "" })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Hangi servet rolleri hak edilmiş (cüzdan + banka ≥ eşik).
pub fn earned_roles(rules: &[RoleAmount], total: i64) -> Vec<u64> {
    rules.iter().filter(|r| total >= r.amount).map(|r| r.role).collect()
}

/// Saatlik ekonomi turu: haftalık maaş ve servet rolleri.
pub async fn hourly(ctx: &serenity::Context, db: &PgPool, redis: &redis::aio::ConnectionManager, guild_id: GuildId, settings: &EconomySettings) {
    if !settings.salaries.is_empty() {
        if let Err(e) = pay_salaries(ctx, db, redis, guild_id, settings).await {
            warn!(guild = %guild_id, error = ?e, "Maaş verilemedi");
        }
    }
    if !settings.wealth_roles.is_empty() {
        if let Err(e) = sync_wealth_roles(ctx, db, guild_id, settings).await {
            warn!(guild = %guild_id, error = ?e, "Servet rolleri eşitlenemedi");
        }
    }
}

async fn pay_salaries(ctx: &serenity::Context, db: &PgPool, redis: &redis::aio::ConnectionManager, guild_id: GuildId, settings: &EconomySettings) -> anyhow::Result<()> {
    let now = Utc::now() + chrono::Duration::hours(3);
    let week = now.iso_week();
    // Üye birden çok maaşlı role sahipse hepsi toplanır.
    let pay: Vec<(UserId, i64)> = match ctx.cache.guild(guild_id) {
        Some(g) => g
            .members
            .values()
            .filter(|m| !m.user.bot)
            .map(|m| (m.user.id, settings.salaries.iter().filter(|s| m.roles.contains(&RoleId::new(s.role.max(1)))).map(|s| s.amount.clamp(0, MAX_SALARY)).sum::<i64>()))
            .filter(|(_, amount)| *amount > 0)
            .collect(),
        None => return Ok(()),
    };
    let mark = format!("eko:maas:{guild_id}:{}-{}", week.year(), week.week());
    if !crate::cache::first_time(redis, &mark, 10 * 86_400).await {
        return Ok(());
    }
    // Ya hepsi ödenir ya hiçbiri: yarıda kalırsa sonraki saatte baştan denenir, kimse iki kez almaz.
    let paid = async {
        let mut tx = db.begin().await?;
        for (user, amount) in &pay {
            super::add(&mut *tx, guild_id, *user, *amount).await?;
        }
        tx.commit().await?;
        anyhow::Ok(())
    };
    if let Err(e) = paid.await {
        crate::cache::forget(redis, &mark).await;
        return Err(e);
    }
    info!(guild = %guild_id, members = pay.len(), "Haftalık maaş verildi");
    Ok(())
}

async fn sync_wealth_roles(ctx: &serenity::Context, db: &PgPool, guild_id: GuildId, settings: &EconomySettings) -> anyhow::Result<()> {
    let totals: std::collections::HashMap<i64, i64> = sqlx::query_as::<_, (i64, i64)>("SELECT user_id, wallet + bank FROM economy_accounts WHERE guild_id = $1")
        .bind(snowflake(guild_id.get())?)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect();
    let managed: Vec<u64> = settings.wealth_roles.iter().map(|r| r.role).collect();
    // (üye, eklenecek, alınacak) önbellekten hesaplanır; kilit await öncesi bırakılır.
    let changes: Vec<(UserId, Vec<u64>, Vec<u64>)> = match ctx.cache.guild(guild_id) {
        Some(g) => g
            .members
            .values()
            .filter(|m| !m.user.bot)
            .filter_map(|m| {
                let total = i64::try_from(m.user.id.get()).ok().and_then(|id| totals.get(&id)).copied().unwrap_or(0);
                let want = earned_roles(&settings.wealth_roles, total);
                let has: Vec<u64> = m.roles.iter().map(|r| r.get()).filter(|r| managed.contains(r)).collect();
                let add: Vec<u64> = want.iter().copied().filter(|r| !has.contains(r)).collect();
                let remove: Vec<u64> = has.iter().copied().filter(|r| !want.contains(r)).collect();
                (!add.is_empty() || !remove.is_empty()).then_some((m.user.id, add, remove))
            })
            .collect(),
        None => return Ok(()),
    };
    let safe = crate::reaction_roles::safe_roles(ctx, guild_id, managed.iter().map(|r| RoleId::new((*r).max(1))).collect());
    let mut failed = None;
    for (user, add, remove) in changes {
        for role in add.into_iter().map(|r| RoleId::new(r.max(1))).filter(|r| safe.contains(r)) {
            failed = ctx.http.add_member_role(guild_id, user, role, Some("Servet rolü")).await.err().or(failed);
        }
        for role in remove {
            failed = ctx.http.remove_member_role(guild_id, user, RoleId::new(role.max(1)), Some("Servet rolü")).await.err().or(failed);
        }
    }
    if let Some(e) = failed {
        warn!(guild = %guild_id, error = %e, "Bazı servet rolleri güncellenemedi; sonraki turda yeniden denenecek");
    }
    Ok(())
}

// ---------------------------------------------------------------- Suç / dilen

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grind {
    Crime,
    Beg,
}

impl Grind {
    fn cooldown_secs(self) -> u64 {
        match self {
            Self::Crime => 2 * 3600,
            Self::Beg => 600,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Crime => "suc",
            Self::Beg => "dilen",
        }
    }
}

const CRIMES: &[&str] = &[
    "Bir dükkânın vitrinindeki saati araktın",
    "Gece yarısı sahte konser bileti sattın",
    "Komşunun Wi-Fi şifresini kırıp sattın",
    "Pazarda kalpazan para bozdurdun",
];
const BEGS: &[&str] = &["Bir yolcu acıdı", "Köşedeki simitçi halini gördü", "Teyzenin biri cebine sıkıştırdı", "Turist bir grup bozukluk attı"];

pub enum GrindResult {
    /// (metin, değişim; eksi = ceza, yeni cüzdan)
    Done(&'static str, i64, i64),
    Wait(u64),
}

fn pick(list: &'static [&'static str]) -> &'static str {
    list.get(usize::try_from(rand_util::below(list.len() as u64)).unwrap_or(0)).copied().unwrap_or("")
}

/// Suç: %55 başarı 200-800 kazanç, değilse 100-400 ceza. Dilen: 0-60 (her zaman kazanç).
pub async fn grind(db: &PgPool, redis: &redis::aio::ConnectionManager, guild_id: GuildId, user: UserId, kind: Grind, settings: &EconomySettings) -> anyhow::Result<GrindResult> {
    let (g, u) = ids(guild_id, user)?;
    ensure(db, g, u).await?;
    let mut conn = redis.clone();
    let key = format!("eko:{}:{guild_id}:{user}", kind.key());
    let first: Option<String> = redis::cmd("SET").arg(&key).arg(1).arg("EX").arg(kind.cooldown_secs()).arg("NX").query_async(&mut conn).await?;
    if first.is_none() {
        let ttl: i64 = redis::cmd("TTL").arg(&key).query_async(&mut conn).await.unwrap_or(0);
        return Ok(GrindResult::Wait(u64::try_from(ttl).unwrap_or(1).max(1)));
    }
    let (text, change) = match kind {
        Grind::Crime if rand_util::below(100) < 55 => (pick(CRIMES), i64::try_from(200 + rand_util::below(601))?),
        Grind::Crime => {
            let fine = i64::try_from(100 + rand_util::below(301))?;
            ("Polis seni suçüstü yakaladı, ceza ödedin", -(fine - loss_refund(settings, fine)))
        }
        Grind::Beg => (pick(BEGS), i64::try_from(rand_util::below(61))?),
    };
    let change = if change > 0 { change + boost_extra(settings, change).0 } else { change };
    let wallet = crate::cache::or_forget(redis, &key, super::add(db, guild_id, user, change).await).await?;
    Ok(GrindResult::Done(text, change, wallet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boosts_parse_and_apply() {
        let boosts = parse_boosts("cmt,paz 0-24 100\nher 20-22 50\nher 0-24 25 kayıp").unwrap_or_default();
        assert_eq!(boosts.len(), 3);
        assert_eq!(active_percent(&boosts, 6, 10, false), 100);
        assert_eq!(active_percent(&boosts, 1, 21, false), 50);
        assert_eq!(active_percent(&boosts, 1, 22, false), 0);
        assert_eq!(active_percent(&boosts, 1, 22, true), 25);
        assert_eq!(boosts_text(&boosts), "cmt,paz 0-24 100\nher 20-22 50\nher 0-24 25 kayıp");
        assert!(parse_boosts("cuma 0-24 10").is_err());
        assert!(parse_boosts("her 22-20 10").is_err());
        assert!(parse_boosts("her 0-24 900").is_err());
        assert!(parse_boosts("her 0-24").is_err());
    }

    #[test]
    fn wealth_roles_by_threshold() {
        let rules = [RoleAmount { role: 1, amount: 1_000 }, RoleAmount { role: 2, amount: 10_000 }];
        assert_eq!(earned_roles(&rules, 5_000), vec![1]);
        assert_eq!(earned_roles(&rules, 10_000), vec![1, 2]);
        assert!(earned_roles(&rules, 10).is_empty());
    }
}
