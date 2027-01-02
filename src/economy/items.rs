//! Ürün etkileri ve üretim: XP iksiri, asma kilit, ganimet kutusu, para kesesi; tarifle ürün üretme.
//!
//! İksir etkisi bellekten okunur (mesaj başına ağ / veritabanı yok), Redis kopyası açılışta geri yüklenir; asma kilit Redis'te (soygun komutunda okunur).

use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{GuildId, UserId};
use sqlx::PgPool;

use super::{ids, ShopItem};
use crate::db::snowflake;
use crate::rand_util;

/// Kullanılabilir ürünün etkisi (`shop_items.effect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// `effect_value` yüzde ek XP, `effect_hours` saat.
    XpPotion,
    /// Soyguna karşı `effect_hours` saat koruma (ilk denemede kırılır).
    Padlock,
    /// Açınca rastgele para (≈ `effect_value`) ya da mağazadan rastgele kullanılabilir ürün.
    Lootbox,
    /// Açınca tam `effect_value` para.
    Money,
}

impl Effect {
    pub const ALL: [Self; 4] = [Self::XpPotion, Self::Padlock, Self::Lootbox, Self::Money];

    pub fn key(self) -> &'static str {
        match self {
            Self::XpPotion => "xp_potion",
            Self::Padlock => "padlock",
            Self::Lootbox => "lootbox",
            Self::Money => "money",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::XpPotion => "XP iksiri",
            Self::Padlock => "Asma kilit",
            Self::Lootbox => "Ganimet kutusu",
            Self::Money => "Para kesesi",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.key() == key)
    }
}

pub const MAX_POTION_PERCENT: i64 = 300;
pub const MAX_EFFECT_HOURS: i32 = 168;

/// Etkin XP iksirleri: (sunucu, üye) → (ek yüzde, bitiş).
static POTIONS: std::sync::LazyLock<DashMap<(GuildId, UserId), (u16, Instant)>> = std::sync::LazyLock::new(DashMap::new);

/// Mesaj XP oranına uygulanacak çarpan (100 = iksir yok).
pub fn xp_percent(guild_id: GuildId, user: UserId) -> u32 {
    let key = (guild_id, user);
    match POTIONS.get(&key).map(|p| *p) {
        Some((extra, until)) if until > Instant::now() => 100 + u32::from(extra),
        Some(_) => {
            POTIONS.remove(&key);
            100
        }
        None => 100,
    }
}

/// Oranı iksire göre artırır.
pub fn boosted_rate(guild_id: GuildId, user: UserId, rate: u16) -> u16 {
    u16::try_from(u32::from(rate) * xp_percent(guild_id, user) / 100).unwrap_or(u16::MAX)
}

fn potion_key(guild_id: GuildId, user: UserId) -> String {
    format!("eko:iksir:{guild_id}:{user}")
}

/// Etkin iksirleri Redis'ten geri yükler (açılışta).
pub async fn load_potions(redis: &redis::aio::ConnectionManager) -> redis::RedisResult<()> {
    let mut conn = redis.clone();
    let keys: Vec<String> = redis::cmd("KEYS").arg("eko:iksir:*").query_async(&mut conn).await?;
    for key in keys {
        let mut ids = key.rsplit(':').map(|id| id.parse::<u64>().ok().filter(|id| *id != 0));
        let (Some(Some(user)), Some(Some(guild))) = (ids.next(), ids.next()) else { continue };
        let (percent, left): (Option<u16>, i64) = redis::pipe().cmd("GET").arg(&key).cmd("TTL").arg(&key).query_async(&mut conn).await?;
        if let (Some(percent), Ok(left)) = (percent, u64::try_from(left)) {
            POTIONS.entry((GuildId::new(guild), UserId::new(user))).or_insert((percent, Instant::now() + Duration::from_secs(left)));
        }
    }
    Ok(())
}

/// Üyenin iksir etkisini siler (veri silme isteği).
pub fn forget_potion(guild_id: GuildId, user: UserId) -> String {
    POTIONS.remove(&(guild_id, user));
    potion_key(guild_id, user)
}

pub(super) fn padlock_key(guild_id: GuildId, user: UserId) -> String {
    format!("eko:kilit:{guild_id}:{user}")
}

/// Hedefin asma kilidi varsa kırar ve `true` döner (soygun engellenir).
pub async fn break_padlock(redis: &redis::aio::ConnectionManager, guild_id: GuildId, user: UserId) -> anyhow::Result<bool> {
    let mut conn = redis.clone();
    let removed: i64 = redis::cmd("DEL").arg(padlock_key(guild_id, user)).query_async(&mut conn).await?;
    Ok(removed > 0)
}

/// Kullanımın sonucu (kanala yazılacak ek metin).
pub enum Applied {
    Potion { percent: i64, hours: i32 },
    Padlock { hours: i32 },
    Money(i64),
    Item(String),
}

/// Etkiyi uygular. Para ödülü cüzdana eklenir. Ürünü envanterden düşen işlemin içinde çağrılır.
pub async fn apply(db: &mut sqlx::PgConnection, redis: &redis::aio::ConnectionManager, guild_id: GuildId, user: UserId, item: &ShopItem) -> anyhow::Result<Option<Applied>> {
    let Some(effect) = item.effect.as_deref().and_then(Effect::from_key) else {
        return Ok(None);
    };
    let hours = item.effect_hours.clamp(1, MAX_EFFECT_HOURS);
    Ok(Some(match effect {
        Effect::XpPotion => {
            let percent = item.effect_value.clamp(1, MAX_POTION_PERCENT);
            let secs = u64::try_from(hours)? * 3600;
            POTIONS.insert((guild_id, user), (u16::try_from(percent)?, Instant::now() + Duration::from_secs(secs)));
            let mut conn = redis.clone();
            let saved: redis::RedisResult<()> = redis::cmd("SET").arg(potion_key(guild_id, user)).arg(percent).arg("EX").arg(secs).query_async(&mut conn).await;
            if let Err(e) = saved {
                tracing::warn!(guild = %guild_id, error = %e, "XP iksiri saklanamadı; bot yeniden başlarsa etkisi biter");
            }
            Applied::Potion { percent, hours }
        }
        Effect::Padlock => {
            let mut conn = redis.clone();
            let _: () = redis::cmd("SET").arg(padlock_key(guild_id, user)).arg(1).arg("EX").arg(i64::from(hours) * 3600).query_async(&mut conn).await?;
            Applied::Padlock { hours }
        }
        Effect::Money => {
            let amount = item.effect_value.max(0);
            super::add(&mut *db, guild_id, user, amount).await?;
            Applied::Money(amount)
        }
        Effect::Lootbox => {
            // %30 ihtimalle (varsa) mağazadan rastgele kullanılabilir ürün, yoksa değerin yarısı ile iki katı arası para.
            let prizes: Vec<ShopItem> = super::shop(&mut *db, guild_id).await?.into_iter().filter(|i| i.usable && i.id != item.id && i.effect.as_deref() != Some("lootbox")).collect();
            let pick = usize::try_from(rand_util::below(prizes.len() as u64)).unwrap_or(0);
            match prizes.get(pick).filter(|_| rand_util::below(100) < 30) {
                Some(prize) => {
                    super::give_items(&mut *db, guild_id, user, prize.id, 1).await?;
                    Applied::Item(prize.name.clone())
                }
                None => {
                    let base = item.effect_value.max(2);
                    let amount = base / 2 + i64::try_from(rand_util::below(u64::try_from(base * 2 - base / 2 + 1)?))?;
                    super::add(&mut *db, guild_id, user, amount).await?;
                    Applied::Money(amount)
                }
            }
        }
    }))
}

// ---------------------------------------------------------------- Üretim

pub const MAX_INGREDIENTS: usize = 5;

/// "Çay×2, Şeker" → [("Çay", 2), ("Şeker", 1)]
pub fn parse_recipe(text: &str) -> Result<Vec<(String, i32)>, String> {
    let mut out: Vec<(String, i32)> = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, n) = match part.rsplit_once(['×', 'x', '*']) {
            Some((name, n)) if n.trim().parse::<i32>().is_ok() => (name.trim(), n.trim().parse::<i32>().unwrap_or(1)),
            _ => (part, 1),
        };
        if name.is_empty() || !(1..=100).contains(&n) {
            return Err(format!("“{part}” okunamadı (ör. Çay×2)."));
        }
        if out.iter().any(|(known, _)| known.to_lowercase() == name.to_lowercase()) {
            return Err(format!("“{name}” iki kez yazılmış."));
        }
        out.push((name.to_owned(), n));
    }
    if out.len() > MAX_INGREDIENTS {
        return Err(format!("En fazla {MAX_INGREDIENTS} malzeme."));
    }
    Ok(out)
}

/// Ürünün tarifini yazar (boşsa siler). Malzemeler bu sunucunun ürünü olmalı.
pub async fn set_recipe(db: &PgPool, guild_id: GuildId, item_id: i64, ingredients: &[(i64, i32)]) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM shop_recipes WHERE item_id = $1").bind(item_id).execute(&mut *tx).await?;
    for (ingredient, quantity) in ingredients {
        sqlx::query("INSERT INTO shop_recipes (guild_id, item_id, ingredient_id, quantity) VALUES ($1, $2, $3, $4)")
            .bind(snowflake(guild_id.get())?)
            .bind(item_id)
            .bind(ingredient)
            .bind(quantity)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// (malzeme kimliği, adı, adet)
pub async fn recipe(db: &PgPool, item_id: i64) -> anyhow::Result<Vec<(i64, String, i32)>> {
    Ok(sqlx::query_as(
        "SELECT r.ingredient_id, s.name, r.quantity FROM shop_recipes r JOIN shop_items s ON s.id = r.ingredient_id
         WHERE r.item_id = $1 ORDER BY s.name",
    )
    .bind(item_id)
    .fetch_all(db)
    .await?)
}

/// Bütün tarifler: ürün kimliği → "Çay×2, Şeker×1" (panel ve mağaza listesi için).
pub async fn recipes_text(db: &PgPool, guild_id: GuildId) -> anyhow::Result<std::collections::HashMap<i64, String>> {
    let rows: Vec<(i64, String, i32)> = sqlx::query_as(
        "SELECT r.item_id, s.name, r.quantity FROM shop_recipes r JOIN shop_items s ON s.id = r.ingredient_id
         WHERE r.guild_id = $1 ORDER BY r.item_id, s.name",
    )
    .bind(snowflake(guild_id.get())?)
    .fetch_all(db)
    .await?;
    let mut out: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
    for (item, name, n) in rows {
        let entry = out.entry(item).or_default();
        if !entry.is_empty() {
            entry.push_str(", ");
        }
        entry.push_str(&format!("{name}×{n}"));
    }
    Ok(out)
}

pub enum Craft {
    Done,
    NoRecipe,
    /// (eksik malzeme, gereken, olan)
    Missing(String, i32, i32),
}

/// Malzemeleri düşer, ürünü verir (tek işlem; bir malzeme yetmezse hiçbir şey değişmez).
pub async fn craft(db: &PgPool, guild_id: GuildId, user: UserId, item_id: i64) -> anyhow::Result<Craft> {
    let needs = recipe(db, item_id).await?;
    if needs.is_empty() {
        return Ok(Craft::NoRecipe);
    }
    let (g, u) = ids(guild_id, user)?;
    let mut tx = db.begin().await?;
    for (ingredient, name, quantity) in &needs {
        let left: Option<i32> = sqlx::query_scalar(
            "UPDATE economy_inventory SET quantity = quantity - $4
             WHERE guild_id = $1 AND user_id = $2 AND item_id = $3 AND quantity >= $4 RETURNING quantity",
        )
        .bind(g)
        .bind(u)
        .bind(ingredient)
        .bind(quantity)
        .fetch_optional(&mut *tx)
        .await?;
        if left.is_none() {
            let have: i32 = sqlx::query_scalar("SELECT COALESCE((SELECT quantity FROM economy_inventory WHERE guild_id = $1 AND user_id = $2 AND item_id = $3), 0)")
                .bind(g)
                .bind(u)
                .bind(ingredient)
                .fetch_one(&mut *tx)
                .await?;
            return Ok(Craft::Missing(name.clone(), *quantity, have));
        }
    }
    sqlx::query("DELETE FROM economy_inventory WHERE guild_id = $1 AND user_id = $2 AND quantity = 0").bind(g).bind(u).execute(&mut *tx).await?;
    super::give_items(&mut *tx, guild_id, user, item_id, 1).await?;
    tx.commit().await?;
    Ok(Craft::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test live_potion_survives_a_restart -- --ignored` (`REDIS_URL` ve `DATABASE_URL` gerekir; yalnız kendi deneme anahtarını yazar ve siler).
    #[tokio::test]
    #[ignore = "gerçek Redis gerekir"]
    async fn live_potion_survives_a_restart() -> anyhow::Result<()> {
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let db = PgPool::connect(&std::env::var("DATABASE_URL")?).await?;
        let (guild, user) = (GuildId::new(1), UserId::new(1));
        let item = ShopItem {
            id: 1,
            name: "İksir".to_owned(),
            price: 1,
            role_id: None,
            description: None,
            usable: true,
            consume: true,
            auto_use: false,
            stock: None,
            max_per_user: None,
            buy_message: None,
            use_message: None,
            effect: Some("xp_potion".to_owned()),
            effect_value: 50,
            effect_hours: 2,
        };
        apply(&mut *db.acquire().await?, &redis, guild, user, &item).await?;
        assert_eq!(xp_percent(guild, user), 150);
        POTIONS.clear();
        assert_eq!(xp_percent(guild, user), 100);
        load_potions(&redis).await?;
        let (percent, left) = (xp_percent(guild, user), POTIONS.get(&(guild, user)).map(|p| p.1.saturating_duration_since(Instant::now())));
        let key = forget_potion(guild, user);
        let _: () = redis::cmd("DEL").arg(key).query_async(&mut redis.clone()).await?;
        assert_eq!(percent, 150);
        assert!(left.is_some_and(|d| (7100..=7200).contains(&d.as_secs())), "{left:?}");
        assert_eq!(xp_percent(guild, user), 100);
        Ok(())
    }

    #[test]
    fn money_items_are_always_used_up() {
        let item = |effect: Option<Effect>| ShopItem { consume: false, effect: effect.map(|e| e.key().to_owned()), ..ShopItem::default() };
        assert!(item(Some(Effect::Money)).used_up() && item(Some(Effect::Lootbox)).used_up());
        assert!(!item(Some(Effect::Padlock)).used_up() && !item(None).used_up());
        assert!(ShopItem { consume: true, ..ShopItem::default() }.used_up());
    }

    #[test]
    fn recipes_parse() {
        assert_eq!(parse_recipe("Çay×2, Şeker"), Ok(vec![("Çay".to_owned(), 2), ("Şeker".to_owned(), 1)]));
        assert_eq!(parse_recipe("Odun x3"), Ok(vec![("Odun".to_owned(), 3)]));
        assert_eq!(parse_recipe(""), Ok(vec![]));
        assert!(parse_recipe("Çay×2, çay").is_err());
        assert!(parse_recipe("Çay×0").is_err());
        assert!(parse_recipe("a,b,c,d,e,f").is_err());
    }

    #[test]
    fn potion_multiplies_rate() {
        let (guild, user) = (GuildId::new(9), UserId::new(9));
        assert_eq!(boosted_rate(guild, user, 100), 100);
        POTIONS.insert((guild, user), (50, Instant::now() + Duration::from_secs(60)));
        assert_eq!(boosted_rate(guild, user, 100), 150);
        POTIONS.insert((guild, user), (50, Instant::now()));
        assert_eq!(boosted_rate(guild, user, 100), 100);
        assert!(Effect::from_key("padlock") == Some(Effect::Padlock));
    }
}
