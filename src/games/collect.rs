//! Kalıcı oyunların kuralları (G15 2. kısım): evcil hayvan, çiftlik ve gacha kartları. Veritabanı işi komutlarda.

// ---------------------------------------------------------------- Evcil hayvan

/// (ad, emoji)
pub const PET_KINDS: [(&str, &str); 6] = [("Kedi", "🐱"), ("Köpek", "🐶"), ("Tavşan", "🐰"), ("Ejderha", "🐲"), ("Kaplumbağa", "🐢"), ("Baykuş", "🦉")];
pub const FEED_COST: i64 = 20;
pub const PLAY_COOLDOWN_SECS: i64 = 3600;

pub fn pet_emoji(kind: &str) -> &'static str {
    PET_KINDS.iter().find(|(k, _)| *k == kind).map_or("🐾", |(_, e)| *e)
}

/// Zamanla azalan 0-100 değer (`per_hour` puan / saat).
pub fn decay(since_secs: i64, per_hour: i64) -> i64 {
    (100 - since_secs.max(0) / 3600 * per_hour).clamp(0, 100)
}

pub fn fullness(since_fed: i64) -> i64 {
    decay(since_fed, 4)
}

pub fn joy(since_played: i64) -> i64 {
    decay(since_played, 3)
}

pub fn pet_level(xp: i32) -> i32 {
    1 + xp.max(0) / 100
}

pub fn mood(full: i64, joy: i64) -> &'static str {
    match full.min(joy) {
        80.. => "çok mutlu 😄",
        50..=79 => "keyifli 🙂",
        20..=49 => "biraz huysuz 😕",
        _ => "mutsuz, ilgi bekliyor 😢",
    }
}

pub fn bar(value: i64) -> String {
    let full = usize::try_from(value.clamp(0, 100) / 10).unwrap_or(0);
    format!("{}{} {value}", "🟩".repeat(full), "⬜".repeat(10 - full))
}

// ---------------------------------------------------------------- Çiftlik

pub struct Crop {
    pub name: &'static str,
    pub emoji: &'static str,
    pub seed: i64,
    pub hours: i64,
    pub price: i64,
}

pub const PLOTS: i16 = 4;
pub const CROPS: [Crop; 5] = [
    Crop { name: "Buğday", emoji: "🌾", seed: 10, hours: 1, price: 30 },
    Crop { name: "Domates", emoji: "🍅", seed: 40, hours: 3, price: 100 },
    Crop { name: "Mısır", emoji: "🌽", seed: 90, hours: 6, price: 220 },
    Crop { name: "Çilek", emoji: "🍓", seed: 200, hours: 12, price: 500 },
    Crop { name: "Balkabağı", emoji: "🎃", seed: 400, hours: 24, price: 1_000 },
];

pub fn crop(name: &str) -> Option<&'static Crop> {
    CROPS.iter().find(|c| c.name == name)
}

/// Hasada kalan saniye (0 = hazır).
pub fn ripe_in(crop: &Crop, since_planted: i64) -> i64 {
    (crop.hours * 3600 - since_planted).max(0)
}

// ---------------------------------------------------------------- Gacha

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rarity {
    Common,
    Rare,
    Epic,
    Legendary,
}

impl Rarity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Common => "⚪ Yaygın",
            Self::Rare => "🔵 Nadir",
            Self::Epic => "🟣 Destansı",
            Self::Legendary => "🟡 Efsanevi",
        }
    }

    /// Yüzde 70 / 22 / 7 / 1.
    pub fn roll(n: u64) -> Self {
        match n % 100 {
            0 => Self::Legendary,
            1..=7 => Self::Epic,
            8..=29 => Self::Rare,
            _ => Self::Common,
        }
    }
}

pub struct Card {
    pub name: &'static str,
    pub emoji: &'static str,
    pub rarity: Rarity,
}

pub const GACHA_COST: i64 = 150;
pub const CARDS: &[Card] = &[
    Card { name: "Çaylak Şövalye", emoji: "🛡️", rarity: Rarity::Common },
    Card { name: "Gezgin Ozan", emoji: "🪕", rarity: Rarity::Common },
    Card { name: "Köy Fırıncısı", emoji: "🥖", rarity: Rarity::Common },
    Card { name: "Uykucu Kedi", emoji: "🐈", rarity: Rarity::Common },
    Card { name: "Meraklı Çırak", emoji: "📜", rarity: Rarity::Common },
    Card { name: "Balıkçı Reis", emoji: "🎣", rarity: Rarity::Common },
    Card { name: "Bahçıvan Nine", emoji: "🌻", rarity: Rarity::Common },
    Card { name: "Sokak Çalgıcısı", emoji: "🎻", rarity: Rarity::Common },
    Card { name: "Okçu Elif", emoji: "🏹", rarity: Rarity::Rare },
    Card { name: "Demirci Usta", emoji: "⚒️", rarity: Rarity::Rare },
    Card { name: "Gölge Hırsız", emoji: "🗡️", rarity: Rarity::Rare },
    Card { name: "Bilge Baykuş", emoji: "🦉", rarity: Rarity::Rare },
    Card { name: "Fırtına Büyücüsü", emoji: "🌩️", rarity: Rarity::Rare },
    Card { name: "Korsan Kaptan", emoji: "🏴‍☠️", rarity: Rarity::Rare },
    Card { name: "Ejderha Terbiyecisi", emoji: "🐲", rarity: Rarity::Epic },
    Card { name: "Kristal Golem", emoji: "💎", rarity: Rarity::Epic },
    Card { name: "Ay Prensesi", emoji: "🌙", rarity: Rarity::Epic },
    Card { name: "Ateş Anka", emoji: "🔥", rarity: Rarity::Epic },
    Card { name: "Zaman Bekçisi", emoji: "⏳", rarity: Rarity::Legendary },
    Card { name: "Yıldız Kralı", emoji: "👑", rarity: Rarity::Legendary },
];

/// İki rastgele sayıdan kart: önce nadirlik, sonra o nadirlikteki kart.
pub fn draw(rarity_roll: u64, pick: u64) -> &'static Card {
    let rarity = Rarity::roll(rarity_roll);
    let pool: Vec<&Card> = CARDS.iter().filter(|c| c.rarity == rarity).collect();
    let n = pool.len().max(1) as u64;
    pool.get((pick % n) as usize).copied().unwrap_or(&CARDS[0])
}

pub fn card(name: &str) -> Option<&'static Card> {
    let wanted = crate::games::hangman::tr_lower(name.trim());
    CARDS.iter().find(|c| crate::games::hangman::tr_lower(c.name) == wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pet_needs_decay() {
        assert_eq!(fullness(0), 100);
        assert_eq!(fullness(5 * 3600), 80);
        assert_eq!(fullness(100 * 3600), 0);
        assert_eq!(joy(-10), 100);
        assert_eq!(pet_level(250), 3);
        assert_eq!(mood(90, 85), "çok mutlu 😄");
        assert_eq!(mood(90, 10), "mutsuz, ilgi bekliyor 😢");
    }

    #[test]
    fn crops_ripen() {
        let wheat = crop("Buğday").map_or(0, |c| ripe_in(c, 1800));
        assert_eq!(wheat, 1800);
        assert!(CROPS.iter().all(|c| c.price > c.seed));
        assert!(crop("Patates").is_none());
    }

    #[test]
    fn gacha_rarity_and_pool() {
        assert_eq!(Rarity::roll(100), Rarity::Legendary);
        assert_eq!(Rarity::roll(5), Rarity::Epic);
        assert_eq!(Rarity::roll(20), Rarity::Rare);
        assert_eq!(Rarity::roll(99), Rarity::Common);
        for r in [Rarity::Common, Rarity::Rare, Rarity::Epic, Rarity::Legendary] {
            assert!(CARDS.iter().any(|c| c.rarity == r));
        }
        assert_eq!(draw(0, 1).rarity, Rarity::Legendary);
        assert!(card("yıldız kralı").is_some());
    }
}
