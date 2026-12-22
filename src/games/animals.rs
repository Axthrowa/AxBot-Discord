//! Hayvan yakalama: ayarlanan kanalda her 10-20 mesajda bir hayvan belirir; butona ilk basan
//! yakalar, koleksiyonuna eklenir ve nadirliğine göre para kazanır. Üyeler hayvanlarını takas
//! eder, sunucu pazarında satar ve düelloya sokar.
//!
//! Mesaj sayaçları ve aktif hayvanlar bellektedir (mesaj başına veritabanı yok); sadece
//! yakalama anında veritabanına yazılır. Aynı hayvanı iki kişi yakalayamaz (DashMap'ten
//! tek seferlik çıkarma).

use std::time::{Duration, Instant};

use dashmap::DashMap;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow, CreateButton,
    CreateEmbed, CreateEmbedFooter, CreateInteractionResponse, CreateInteractionResponseMessage,
    CreateMessage, EditMessage, GuildId, Mentionable, MessageId, UserId,
};
use sqlx::PgPool;
use tracing::{debug, info};

use super::content::{self, Animal};
use crate::data::Data;
use crate::db::snowflake;
use crate::guild_config::to_id;
use crate::{economy, rand_util};

pub const PREFIX: &str = "animal:";
const MIN_MESSAGES: u64 = 10;
const MAX_MESSAGES: u64 = 20;
/// Yakalanmayan hayvan bu süre sonra kaçar.
const ESCAPE_AFTER: Duration = Duration::from_secs(5 * 60);
/// İki hayvan arasında en az bu kadar süre geçer.
const MIN_GAP: Duration = Duration::from_secs(60);

struct Counter {
    count: u64,
    target: u64,
    last_spawn: Option<Instant>,
}

struct Spawn {
    id: u64,
    animal: &'static Animal,
    message: MessageId,
    appeared: Instant,
}

/// Karşı tarafın onayını bekleyen teklif.
pub enum Offer {
    /// `from`, `give`i verir; `want` varsa karşılığında `to`dan onu alır.
    Trade { from: UserId, to: UserId, give: &'static Animal, want: Option<&'static Animal> },
    /// `from`, `animal` ile `to`ya meydan okur; ikisi de `bet` koyar, kazanan hepsini alır.
    Duel { from: UserId, to: UserId, animal: &'static Animal, bet: i64 },
}

impl Offer {
    fn target(&self) -> UserId {
        match self {
            Self::Trade { to, .. } | Self::Duel { to, .. } => *to,
        }
    }
    fn sender(&self) -> UserId {
        match self {
            Self::Trade { from, .. } | Self::Duel { from, .. } => *from,
        }
    }
}

/// Cevaplanmayan teklif bu süre sonra geçersiz olur.
const OFFER_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct Animals {
    counters: DashMap<ChannelId, Counter>,
    active: DashMap<ChannelId, Spawn>,
    offers: DashMap<u64, (Offer, Instant)>,
}

fn new_target() -> u64 {
    MIN_MESSAGES + rand_util::below(MAX_MESSAGES - MIN_MESSAGES + 1)
}

impl Animals {
    /// Oyun kanalındaki her insan mesajında çağrılır.
    pub async fn on_message(&self, ctx: &serenity::Context, channel: ChannelId) {
        let due = {
            let mut counter = self.counters.entry(channel).or_insert_with(|| Counter { count: 0, target: new_target(), last_spawn: None });
            counter.count += 1;
            let gap_ok = counter.last_spawn.is_none_or(|t| t.elapsed() >= MIN_GAP);
            if counter.count >= counter.target && gap_ok {
                counter.count = 0;
                counter.target = new_target();
                counter.last_spawn = Some(Instant::now());
                true
            } else {
                false
            }
        };
        if !due {
            return;
        }
        // Önceki hayvan hâlâ bekliyorsa yenisi çıkmaz; süresi dolduysa kaçar.
        if let Some(old) = self.active.get(&channel).map(|s| (s.message, s.appeared, s.animal)) {
            if old.1.elapsed() < ESCAPE_AFTER {
                return;
            }
            self.active.remove(&channel);
            escaped(ctx, channel, old.0, old.2).await;
        }
        self.spawn(ctx, channel).await;
    }

    async fn spawn(&self, ctx: &serenity::Context, channel: ChannelId) {
        let animal = content::random_animal(chrono::Datelike::month(&chrono::Utc::now()));
        let id = rand_util::random_u64();
        let (r, g, b) = animal.rarity.colour();
        let embed = CreateEmbed::new()
            .title(format!("{} Vahşi bir {} belirdi!", animal.emoji, animal.name))
            .description(format!("**{}** · Yakalayana **{}**\nİlk basan kapar!", animal.rarity.label(), economy::money(animal.rarity.reward())))
            .colour(serenity::Colour::from_rgb(r, g, b))
            .footer(CreateEmbedFooter::new("5 dakika içinde yakalanmazsa kaçar."));
        let button = CreateButton::new(format!("{PREFIX}catch:{id}")).label("Yakala!").emoji('🫳').style(ButtonStyle::Success);
        match channel
            .send_message(ctx, CreateMessage::new().embed(embed).components(vec![CreateActionRow::Buttons(vec![button])]))
            .await
        {
            Ok(message) => {
                self.active.insert(channel, Spawn { id, animal, message: message.id, appeared: Instant::now() });
            }
            Err(e) => debug!(channel = %channel, error = %e, "Hayvan gönderilemedi"),
        }
    }

    /// Teklifi saklar; düğme kimliklerinde kullanılacak numarayı döner.
    pub fn offer(&self, offer: Offer) -> u64 {
        self.offers.retain(|_, (_, at)| at.elapsed() < OFFER_TTL);
        let id = rand_util::random_u64();
        self.offers.insert(id, (offer, Instant::now()));
        id
    }

    async fn answer_offer(&self, ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction, guild_id: GuildId, rest: &str) -> anyhow::Result<()> {
        let reply = |text: String| CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content(text).ephemeral(true));
        let Some((id, accept)) = rest.split_once(':').and_then(|(id, a)| Some((id.parse::<u64>().ok()?, a == "ok"))) else {
            return Ok(());
        };
        let user = interaction.user.id;
        // Teklifi yalnızca hedefi cevaplar; gönderen geri çekebilir.
        let allowed = self.offers.get(&id).map(|o| o.0.target() == user || (!accept && o.0.sender() == user));
        match allowed {
            None => {
                interaction.create_response(ctx, reply("⌛ Bu teklifin süresi doldu ya da cevaplandı.".to_owned())).await?;
                return Ok(());
            }
            Some(false) => {
                interaction.create_response(ctx, reply("Bu teklif sana yapılmadı.".to_owned())).await?;
                return Ok(());
            }
            Some(true) => {}
        }
        let Some((_, (offer, at))) = self.offers.remove(&id) else {
            return Ok(());
        };
        let text = if !accept {
            "❌ Teklif reddedildi.".to_owned()
        } else if at.elapsed() >= OFFER_TTL {
            "⌛ Bu teklifin süresi doldu.".to_owned()
        } else {
            match offer {
                Offer::Trade { from, to, give, want } => match trade(&data.db, guild_id, from, give, to, want).await? {
                    true => match want {
                        Some(w) => format!("🤝 Takas tamam: {} {} {} aldı, {} {} {} aldı.", to.mention(), give.emoji, give.name, from.mention(), w.emoji, w.name),
                        None => format!("🎁 {} {} {} hediye etti.", from.mention(), to.mention(), format_args!("{} {}", give.emoji, give.name)),
                    },
                    false => "❌ Takas olmadı: hayvanlardan biri artık koleksiyonda yok.".to_owned(),
                },
                Offer::Duel { from, to, animal, bet } => match duel(&data.db, guild_id, from, animal, to, bet).await? {
                    Duel::NoAnimal => format!("❌ {} koleksiyonunda hayvan yok; düello olmadı.", to.mention()),
                    Duel::Gone => format!("❌ {} artık {} {} sahibi değil; düello olmadı.", from.mention(), animal.emoji, animal.name),
                    Duel::Poor => format!("❌ Bahis ({}) için iki tarafın da cüzdanında yeterli para olmalı.", economy::cash(guild_id, bet)),
                    Duel::Done { rival, rolls, winner } => {
                        let pot = if bet > 0 && winner.is_some() { format!(" · **+{}**", economy::cash(guild_id, bet * 2)) } else { String::new() };
                        let result = match winner {
                            Some(w) => format!("🏆 Kazanan: {}{pot}", w.mention()),
                            None => "🤝 Berabere! Bahisler iade edildi.".to_owned(),
                        };
                        format!(
                            "⚔️ {} {} {} (**{}**) vs {} {} {} (**{}**)\n{result}",
                            from.mention(), animal.emoji, animal.name, rolls.0, to.mention(), rival.emoji, rival.name, rolls.1
                        )
                    }
                },
            }
        };
        interaction
            .create_response(ctx, CreateInteractionResponse::UpdateMessage(CreateInteractionResponseMessage::new().content(text).components(Vec::new())))
            .await?;
        Ok(())
    }

    pub async fn handle_button(&self, ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction) -> anyhow::Result<()> {
        let Some(guild_id) = interaction.guild_id else {
            return Ok(());
        };
        if let Some(rest) = interaction.data.custom_id.strip_prefix(PREFIX).and_then(|s| s.strip_prefix("offer:")) {
            return self.answer_offer(ctx, data, interaction, guild_id, rest).await;
        }
        let Some(id) = interaction
            .data
            .custom_id
            .strip_prefix(PREFIX)
            .and_then(|s| s.strip_prefix("catch:"))
            .and_then(|s| s.parse::<u64>().ok())
        else {
            return Ok(());
        };
        let channel = interaction.channel_id;
        // Tek seferlik: sadece ilk tıklayan çıkarabilir.
        let caught = self
            .active
            .remove_if(&channel, |_, s| s.id == id && s.appeared.elapsed() < ESCAPE_AFTER)
            .map(|(_, s)| s);
        let Some(spawn) = caught else {
            interaction
                .create_response(
                    ctx,
                    CreateInteractionResponse::Message(
                        CreateInteractionResponseMessage::new().content("💨 Geç kaldın, bu hayvan yakalandı ya da kaçtı.").ephemeral(true),
                    ),
                )
                .await?;
            return Ok(());
        };

        let user = interaction.user.id;
        let animal = spawn.animal;
        let reward = animal.rarity.reward();
        // Hayvan ve para tek işlemde; yazılamazsa hayvan kaçmaz, düğmeye yeniden basılabilir.
        let saved = async {
            let mut tx = data.db.begin().await?;
            let count = record_catch(&mut *tx, guild_id, user, animal.id).await?;
            economy::add(&mut *tx, guild_id, user, reward).await?;
            tx.commit().await?;
            anyhow::Ok(count)
        };
        let count = match saved.await {
            Ok(count) => count,
            Err(e) => {
                self.active.entry(channel).or_insert(spawn);
                return Err(e);
            }
        };
        let (r, g, b) = animal.rarity.colour();
        let embed = CreateEmbed::new()
            .title(format!("{} {} yakalandı!", animal.emoji, animal.name))
            .description(format!(
                "{} yakaladı! **+{}**\nKoleksiyonunda {} tane {} var.",
                user.mention(),
                economy::cash(guild_id, reward),
                count,
                animal.name
            ))
            .colour(serenity::Colour::from_rgb(r, g, b));
        interaction
            .create_response(
                ctx,
                CreateInteractionResponse::UpdateMessage(CreateInteractionResponseMessage::new().embed(embed).components(Vec::new())),
            )
            .await?;
        info!(guild = %guild_id, user = %user, animal = animal.id, "Hayvan yakalandı");
        Ok(())
    }
}

async fn escaped(ctx: &serenity::Context, channel: ChannelId, message: MessageId, animal: &Animal) {
    let embed = CreateEmbed::new()
        .title(format!("{} {} kaçtı…", animal.emoji, animal.name))
        .description("Kimse yakalayamadı. Bir dahakine daha hızlı ol!")
        .colour(serenity::Colour::DARK_GREY);
    if let Err(e) = channel
        .edit_message(ctx, message, EditMessage::new().embed(embed).components(Vec::new()))
        .await
    {
        debug!(error = %e, "Kaçan hayvan mesajı güncellenemedi");
    }
}

/// Yakalamayı kaydeder; o hayvandan kaç tane olduğunu döner.
pub async fn record_catch(db: impl sqlx::PgExecutor<'_>, guild_id: GuildId, user: UserId, animal: &str) -> anyhow::Result<i32> {
    Ok(sqlx::query_scalar(
        "INSERT INTO animal_catches (guild_id, user_id, animal, count) VALUES ($1, $2, $3, 1)
         ON CONFLICT (guild_id, user_id, animal) DO UPDATE SET count = animal_catches.count + 1
         RETURNING count",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user.get())?)
    .bind(animal)
    .fetch_one(db)
    .await?)
}

/// Koleksiyondan bir tane düşer; yoksa `false`.
async fn take(tx: &mut sqlx::PgConnection, g: i64, user: UserId, animal: &str) -> anyhow::Result<bool> {
    let u = snowflake(user.get())?;
    let left: Option<i32> = sqlx::query_scalar(
        "UPDATE animal_catches SET count = count - 1 WHERE guild_id = $1 AND user_id = $2 AND animal = $3 AND count >= 1 RETURNING count",
    )
    .bind(g)
    .bind(u)
    .bind(animal)
    .fetch_optional(&mut *tx)
    .await?;
    if left == Some(0) {
        sqlx::query("DELETE FROM animal_catches WHERE guild_id = $1 AND user_id = $2 AND animal = $3 AND count = 0")
            .bind(g)
            .bind(u)
            .bind(animal)
            .execute(&mut *tx)
            .await?;
    }
    Ok(left.is_some())
}

async fn give(tx: &mut sqlx::PgConnection, g: i64, user: UserId, animal: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO animal_catches (guild_id, user_id, animal, count) VALUES ($1, $2, $3, 1)
         ON CONFLICT (guild_id, user_id, animal) DO UPDATE SET count = animal_catches.count + 1",
    )
    .bind(g)
    .bind(snowflake(user.get())?)
    .bind(animal)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Takası tek işlemde yapar; taraflardan birinde hayvan kalmadıysa hiçbir şey değişmez.
pub async fn trade(db: &PgPool, guild_id: GuildId, from: UserId, give_animal: &Animal, to: UserId, want: Option<&Animal>) -> anyhow::Result<bool> {
    let g = snowflake(guild_id.get())?;
    let mut tx = db.begin().await?;
    if !take(&mut tx, g, from, give_animal.id).await? {
        return Ok(false);
    }
    if let Some(want) = want {
        if !take(&mut tx, g, to, want.id).await? {
            return Ok(false);
        }
        give(&mut tx, g, from, want.id).await?;
    }
    give(&mut tx, g, to, give_animal.id).await?;
    tx.commit().await?;
    Ok(true)
}

pub enum Duel {
    /// Rakibin koleksiyonu boş.
    NoAnimal,
    /// Meydan okuyanın hayvanı artık yok.
    Gone,
    /// Bahsi biri karşılayamıyor.
    Poor,
    Done { rival: &'static Animal, rolls: (u64, u64), winner: Option<UserId> },
}

/// Güç = nadirlik tabanı + 0–24 zar. Rakip en güçlü hayvanıyla girer.
pub fn duel_roll(animal: &Animal) -> u64 {
    animal.rarity.power() + rand_util::below(25)
}

/// Düelloyu oynar: bahisler önce iki cüzdandan alınır, kazanana ikisi birden verilir (berabere ise iade).
pub async fn duel(db: &PgPool, guild_id: GuildId, from: UserId, animal: &'static Animal, to: UserId, bet: i64) -> anyhow::Result<Duel> {
    let owned: std::collections::HashMap<String, i32> = collection(db, guild_id, from).await?.into_iter().collect();
    if !owned.contains_key(animal.id) {
        return Ok(Duel::Gone);
    }
    let rival_owned = collection(db, guild_id, to).await?;
    let Some(rival) = rival_owned.iter().filter_map(|(id, _)| content::find_animal(id)).max_by_key(|a| a.rarity.power()) else {
        return Ok(Duel::NoAnimal);
    };
    let rolls = (duel_roll(animal), duel_roll(rival));
    let winner = match rolls.0.cmp(&rolls.1) {
        std::cmp::Ordering::Greater => Some(from),
        std::cmp::Ordering::Less => Some(to),
        std::cmp::Ordering::Equal => None,
    };
    if bet > 0 {
        let mut tx = db.begin().await?;
        if economy::spend(&mut *tx, guild_id, from, bet).await?.is_none() || economy::spend(&mut *tx, guild_id, to, bet).await?.is_none() {
            return Ok(Duel::Poor);
        }
        match winner {
            Some(w) => {
                economy::add(&mut *tx, guild_id, w, bet * 2).await?;
            }
            None => {
                economy::add(&mut *tx, guild_id, from, bet).await?;
                economy::add(&mut *tx, guild_id, to, bet).await?;
            }
        }
        tx.commit().await?;
    }
    Ok(Duel::Done { rival, rolls, winner })
}

/// Üye başına açık ilan sınırı.
pub const MAX_LISTINGS: i64 = 10;

pub struct Listing {
    pub id: i64,
    pub seller: UserId,
    pub animal: &'static Animal,
    pub price: i64,
}

pub enum Sell {
    Listed(i64),
    NotOwned,
    TooMany,
}

/// Hayvanı koleksiyondan alıp pazara koyar.
pub async fn sell(db: &PgPool, guild_id: GuildId, seller: UserId, animal: &Animal, price: i64) -> anyhow::Result<Sell> {
    let g = snowflake(guild_id.get())?;
    let mut tx = db.begin().await?;
    let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM animal_market WHERE guild_id = $1 AND seller_id = $2")
        .bind(g)
        .bind(snowflake(seller.get())?)
        .fetch_one(&mut *tx)
        .await?;
    if open >= MAX_LISTINGS {
        return Ok(Sell::TooMany);
    }
    if !take(&mut tx, g, seller, animal.id).await? {
        return Ok(Sell::NotOwned);
    }
    let id = sqlx::query_scalar("INSERT INTO animal_market (guild_id, seller_id, animal, price) VALUES ($1, $2, $3, $4) RETURNING id")
        .bind(g)
        .bind(snowflake(seller.get())?)
        .bind(animal.id)
        .bind(price)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Sell::Listed(id))
}

/// En ucuzdan pahalıya ilanlar.
pub async fn market(db: &PgPool, guild_id: GuildId, limit: i64) -> anyhow::Result<Vec<Listing>> {
    let rows: Vec<(i64, i64, String, i64)> =
        sqlx::query_as("SELECT id, seller_id, animal, price FROM animal_market WHERE guild_id = $1 ORDER BY price, id LIMIT $2")
            .bind(snowflake(guild_id.get())?)
            .bind(limit)
            .fetch_all(db)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, seller, animal, price)| {
            Some(Listing { id, seller: UserId::new(to_id(Some(seller))?), animal: content::find_animal(&animal)?, price })
        })
        .collect())
}

pub enum Buy {
    Bought(Listing),
    NotFound,
    Own,
    Poor(i64),
}

/// İlanı satın alır: para alıcıdan satıcıya, hayvan alıcının koleksiyonuna (tek işlem).
pub async fn buy(db: &PgPool, guild_id: GuildId, buyer: UserId, id: i64) -> anyhow::Result<Buy> {
    let g = snowflake(guild_id.get())?;
    let mut tx = db.begin().await?;
    let row: Option<(i64, String, i64)> =
        sqlx::query_as("DELETE FROM animal_market WHERE id = $1 AND guild_id = $2 RETURNING seller_id, animal, price")
            .bind(id)
            .bind(g)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((seller, animal, price)) = row else {
        return Ok(Buy::NotFound);
    };
    let (Some(seller), Some(animal)) = (to_id(Some(seller)).map(UserId::new), content::find_animal(&animal)) else {
        return Ok(Buy::NotFound);
    };
    if seller == buyer {
        return Ok(Buy::Own);
    }
    if economy::spend(&mut *tx, guild_id, buyer, price).await?.is_none() {
        return Ok(Buy::Poor(price));
    }
    economy::add(&mut *tx, guild_id, seller, price).await?;
    give(&mut tx, g, buyer, animal.id).await?;
    tx.commit().await?;
    Ok(Buy::Bought(Listing { id, seller, animal, price }))
}

/// Kendi ilanını kaldırır, hayvan koleksiyona döner. Ne kaldırıldı?
pub async fn unlist(db: &PgPool, guild_id: GuildId, seller: UserId, id: i64) -> anyhow::Result<Option<&'static Animal>> {
    let g = snowflake(guild_id.get())?;
    let mut tx = db.begin().await?;
    let animal: Option<String> = sqlx::query_scalar("DELETE FROM animal_market WHERE id = $1 AND guild_id = $2 AND seller_id = $3 RETURNING animal")
        .bind(id)
        .bind(g)
        .bind(snowflake(seller.get())?)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(animal) = animal.as_deref().and_then(content::find_animal) else {
        return Ok(None);
    };
    give(&mut tx, g, seller, animal.id).await?;
    tx.commit().await?;
    Ok(Some(animal))
}

/// (hayvan kimliği, adet)
pub async fn collection(db: &PgPool, guild_id: GuildId, user: UserId) -> anyhow::Result<Vec<(String, i32)>> {
    Ok(sqlx::query_as("SELECT animal, count FROM animal_catches WHERE guild_id = $1 AND user_id = $2")
        .bind(snowflake(guild_id.get())?)
        .bind(snowflake(user.get())?)
        .fetch_all(db)
        .await?)
}

/// (üye, toplam yakalama, farklı tür sayısı)
pub async fn leaderboard(db: &PgPool, guild_id: GuildId, limit: i64) -> anyhow::Result<Vec<(UserId, i64, i64)>> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT user_id, SUM(count)::BIGINT, COUNT(*) FROM animal_catches WHERE guild_id = $1
         GROUP BY user_id ORDER BY COUNT(*) DESC, SUM(count) DESC LIMIT $2",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(limit)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().filter_map(|(u, total, unique)| to_id(Some(u)).map(|u| (UserId::new(u), total, unique))).collect())
}

/// Gerçek PostgreSQL (sahte sunucu ID'si 1). Elle: `cargo test live_animals_sql -- --ignored --nocapture`
#[cfg(test)]
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir"]
    async fn live_animals_sql() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let config = crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 };
        let db = crate::db::connect(&config).await?;
        let guild = GuildId::new(1);
        sqlx::query("DELETE FROM animal_catches WHERE guild_id = 1").execute(&db).await?;
        assert_eq!(record_catch(&db, guild, UserId::new(1), "kedi").await?, 1);
        assert_eq!(record_catch(&db, guild, UserId::new(1), "kedi").await?, 2);
        record_catch(&db, guild, UserId::new(1), "tilki").await?;
        record_catch(&db, guild, UserId::new(2), "ejderha").await?;
        let mut mine = collection(&db, guild, UserId::new(1)).await?;
        mine.sort();
        assert_eq!(mine, vec![("kedi".to_owned(), 2), ("tilki".to_owned(), 1)]);
        let top = leaderboard(&db, guild, 10).await?;
        assert_eq!(top.first().map(|(u, total, unique)| (u.get(), *total, *unique)), Some((1, 3, 2)));

        let animal = |name: &str| content::find_animal(name).ok_or_else(|| anyhow::anyhow!("{name} yok"));
        let (kedi, tilki, ejderha) = (animal("kedi")?, animal("tilki")?, animal("ejderha")?);
        let (a, b) = (UserId::new(1), UserId::new(2));
        // Takas: 1 kedi verir, ejderha alır. 2'de kedi yokken tekrar → olmaz, hiçbir şey değişmez.
        assert!(trade(&db, guild, a, kedi, b, Some(ejderha)).await?);
        assert!(!trade(&db, guild, a, tilki, b, Some(ejderha)).await?);
        let mut mine = collection(&db, guild, a).await?;
        mine.sort();
        assert_eq!(mine, vec![("ejderha".to_owned(), 1), ("kedi".to_owned(), 1), ("tilki".to_owned(), 1)]);
        assert_eq!(collection(&db, guild, b).await?, vec![("kedi".to_owned(), 1)]);

        // Pazar: tilki satılır (koleksiyondan çıkar), kendi ilanını alamaz, parasız alamaz, parayla alır.
        sqlx::query("DELETE FROM animal_market WHERE guild_id = 1").execute(&db).await?;
        sqlx::query("DELETE FROM economy_accounts WHERE guild_id = 1").execute(&db).await?;
        let Sell::Listed(id) = sell(&db, guild, a, tilki, 30).await? else { panic!("ilan açılmadı") };
        assert!(matches!(sell(&db, guild, a, tilki, 30).await?, Sell::NotOwned));
        assert!(matches!(buy(&db, guild, a, id).await?, Buy::Own));
        let Sell::Listed(id) = sell(&db, guild, b, kedi, 30).await? else { panic!("ilan açılmadı") };
        assert!(matches!(buy(&db, guild, a, id).await?, Buy::Poor(30)));
        // Başarısız alımda ilan geri gelmeli (işlem geri alındı).
        assert_eq!(market(&db, guild, 10).await?.len(), 2);
        economy::add(&db, guild, a, 50).await?;
        assert!(matches!(buy(&db, guild, a, id).await?, Buy::Bought(_)));
        assert_eq!(economy::account(&db, guild, b).await?.wallet, 30);
        let first = market(&db, guild, 10).await?.remove(0);
        assert_eq!(unlist(&db, guild, b, first.id).await?.map(|x| x.id), None);
        assert_eq!(unlist(&db, guild, a, first.id).await?.map(|x| x.id), Some("tilki"));

        // Düello: bahis iki cüzdandan alınır, kazanan 2 katını alır; toplam para değişmez.
        economy::add(&db, guild, b, 100).await?;
        assert!(matches!(duel(&db, guild, a, ejderha, b, 10).await?, Duel::NoAnimal));
        record_catch(&db, guild, b, "kedi").await?;
        let before = economy::account(&db, guild, a).await?.wallet + economy::account(&db, guild, b).await?.wallet;
        assert!(matches!(duel(&db, guild, a, ejderha, b, 10).await?, Duel::Done { .. }));
        let after = economy::account(&db, guild, a).await?.wallet + economy::account(&db, guild, b).await?.wallet;
        assert_eq!(before, after);
        assert!(matches!(duel(&db, guild, a, ejderha, b, 1_000_000).await?, Duel::Poor));
        assert!(matches!(duel(&db, guild, b, ejderha, a, 0).await?, Duel::Gone));

        sqlx::query("DELETE FROM animal_market WHERE guild_id = 1").execute(&db).await?;
        sqlx::query("DELETE FROM economy_accounts WHERE guild_id = 1").execute(&db).await?;
        sqlx::query("DELETE FROM animal_catches WHERE guild_id = 1").execute(&db).await?;
        Ok(())
    }
}
