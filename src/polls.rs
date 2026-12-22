//! Butonlu anketler: Discord'un yerleşik anketi yalnız tam saat kabul ettiği için dakikalı süreler burada yürür.
//!
//! Soru, şıklar ve oylar Redis'te (`anket:{kimlik}`) tutulur, sonucu zamanlayıcı yazar; bot yeniden başlasa da anket sürer.

use std::collections::HashMap;

use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow, CreateButton, CreateEmbed, CreateEmbedFooter, CreateInteractionResponse,
    CreateInteractionResponseMessage, EditMessage, MessageId, ReactionType, UserId,
};
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};

pub const PREFIX: &str = "poll:";
const NUMBER_EMOJIS: [&str; 10] = ["1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣", "9️⃣", "🔟"];
/// Anketin kendisinin durduğu alan; öbür alanlar üye kimliği → şık.
const POLL_FIELD: &str = "anket";

/// Oyu yazar (aynı şıkka ikinci kez basınca siler) ve anketin son hâlini döner. Anket bitip silindiyse hiçbir şey yazmaz.
const VOTE_SCRIPT: &str = r"
if redis.call('EXISTS', KEYS[1]) == 0 then return {} end
if redis.call('HGET', KEYS[1], ARGV[1]) == ARGV[2] then
    redis.call('HDEL', KEYS[1], ARGV[1])
else
    redis.call('HSET', KEYS[1], ARGV[1], ARGV[2])
end
return redis.call('HGETALL', KEYS[1])
";

type Votes = HashMap<UserId, usize>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Poll {
    pub question: String,
    pub options: Vec<String>,
    /// Bitiş (unix saniyesi).
    pub ends: i64,
}

impl Poll {
    pub fn embed(&self, votes: &Votes, closed: bool) -> CreateEmbed {
        let footer = if closed { format!("Toplam {} oy · Anket sona erdi", votes.len()) } else { format!("{} oy · Oyunu değiştirmek için başka şıkka bas", votes.len()) };
        // Soru 300 karakter olabilir; embed başlığı en fazla 256 alır.
        CreateEmbed::new()
            .description(format!("### 📊 {}\n{}", self.question, results(&self.options, votes)))
            .colour(serenity::Colour::BLURPLE)
            .footer(CreateEmbedFooter::new(footer))
    }

    pub fn buttons(&self, id: u64, closed: bool) -> Vec<CreateActionRow> {
        let buttons: Vec<CreateButton> = self
            .options
            .iter()
            .zip(NUMBER_EMOJIS)
            .enumerate()
            .map(|(i, (option, emoji))| {
                CreateButton::new(format!("{PREFIX}{id}:{i}"))
                    .label(option.chars().take(70).collect::<String>())
                    .emoji(ReactionType::Unicode(emoji.to_owned()))
                    .style(ButtonStyle::Secondary)
                    .disabled(closed)
            })
            .collect();
        buttons.chunks(5).map(|row| CreateActionRow::Buttons(row.to_vec())).collect()
    }

    /// En çok oy alan(lar).
    fn summary(&self, votes: &Votes) -> String {
        let counts: Vec<usize> = (0..self.options.len()).map(|i| count(votes, i)).collect();
        let best = counts.iter().copied().max().unwrap_or(0);
        if best == 0 {
            return "Kimse oy vermedi.".to_owned();
        }
        let winners: Vec<&str> = self.options.iter().zip(&counts).filter(|(_, c)| **c == best).map(|(o, _)| o.as_str()).collect();
        match winners[..] {
            [winner] => format!("🏆 Kazanan: **{winner}** ({best} oy)"),
            _ => format!("🤝 Berabere: **{}** ({best}'er oy)", winners.join("**, **")),
        }
    }
}

fn count(votes: &Votes, option: usize) -> usize {
    votes.values().filter(|v| **v == option).count()
}

/// Oy dağılımı çubukları: "1️⃣ Kedi ▰▰▰▱▱▱▱▱▱▱ %30 (3)"
fn results(options: &[String], votes: &Votes) -> String {
    options
        .iter()
        .zip(NUMBER_EMOJIS)
        .enumerate()
        .map(|(i, (option, emoji))| {
            let count = count(votes, i);
            let percent = (count * 100).checked_div(votes.len()).unwrap_or(0);
            let filled = percent / 10;
            format!("{emoji} **{option}**\n{}{} %{percent} ({count})", "▰".repeat(filled), "▱".repeat(10 - filled))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(id: u64) -> String {
    format!("anket:{id}")
}

pub async fn save(redis: &ConnectionManager, id: u64, poll: &Poll) -> anyhow::Result<()> {
    let mut conn = redis.clone();
    redis::pipe()
        .atomic()
        .hset(key(id), POLL_FIELD, serde_json::to_string(poll)?)
        .ignore()
        // Bot bitişte kapalıysa sonuç bir gün içinde yazılabilir.
        .expire_at(key(id), poll.ends + 86_400)
        .ignore()
        .query_async::<()>(&mut conn)
        .await?;
    Ok(())
}

fn parse(mut fields: HashMap<String, String>) -> Option<(Poll, Votes)> {
    let poll = serde_json::from_str(&fields.remove(POLL_FIELD)?).ok()?;
    let votes = fields.into_iter().filter_map(|(user, choice)| Some((UserId::from(user.parse::<std::num::NonZeroU64>().ok()?), choice.parse().ok()?))).collect();
    Some((poll, votes))
}

async fn load(redis: &ConnectionManager, id: u64) -> anyhow::Result<Option<(Poll, Votes)>> {
    Ok(parse(redis::cmd("HGETALL").arg(key(id)).query_async(&mut redis.clone()).await?))
}

/// Oyu işler; anket yoksa, süresi dolduysa ya da böyle bir şık yoksa `None`.
async fn vote(redis: &ConnectionManager, id: u64, user: UserId, choice: usize, now: i64) -> anyhow::Result<Option<(Poll, Votes)>> {
    if !load(redis, id).await?.is_some_and(|(poll, _)| now < poll.ends && choice < poll.options.len()) {
        return Ok(None);
    }
    let fields = redis::Script::new(VOTE_SCRIPT).key(key(id)).arg(user.get()).arg(choice).invoke_async(&mut redis.clone()).await?;
    Ok(parse(fields))
}

/// `poll:` düğmeleri: her üye bir oy verir (başka şıkka basarak değiştirir, aynısına basarak geri alır).
pub async fn handle_button(ctx: &serenity::Context, redis: &ConnectionManager, press: &ComponentInteraction) -> anyhow::Result<()> {
    let parsed = press.data.custom_id.strip_prefix(PREFIX).and_then(|rest| rest.split_once(':'));
    let Some((id, choice)) = parsed.and_then(|(id, choice)| Some((id.parse::<u64>().ok()?, choice.parse::<usize>().ok()?))) else { return Ok(()) };
    let response = match vote(redis, id, press.user.id, choice, serenity::Timestamp::now().unix_timestamp()).await? {
        Some((poll, votes)) => CreateInteractionResponse::UpdateMessage(CreateInteractionResponseMessage::new().embed(poll.embed(&votes, false)).components(poll.buttons(id, false))),
        None => CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content("⌛ Bu anket artık oy almıyor.").ephemeral(true)),
    };
    press.create_response(ctx, response).await?;
    Ok(())
}

/// Zamanlayıcıdan: süre doldu, sonuç yazılır. Yazılamazsa anket durur, görev yeniden denenir.
pub async fn finish(http: &serenity::Http, redis: &ConnectionManager, id: u64, channel: ChannelId, message: MessageId) -> anyhow::Result<()> {
    let Some((poll, votes)) = load(redis, id).await? else { return Ok(()) };
    let edit = EditMessage::new()
        .content(format!("✅ Anket bitti. {}", poll.summary(&votes)))
        .embed(poll.embed(&votes, true))
        .components(poll.buttons(id, true));
    match channel.edit_message(http, message, edit).await {
        Err(e) if !crate::net::missing(&e) => return Err(e.into()),
        // Mesaj silindiyse yazılacak yer kalmadı.
        _ => crate::cache::forget(redis, &key(id)).await,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll() -> Poll {
        Poll { question: "Hangisi?".to_owned(), options: vec!["Kedi".to_owned(), "Köpek".to_owned()], ends: 4_000_000_000 }
    }

    fn votes(choices: &[usize]) -> Votes {
        (1..).map(UserId::new).zip(choices.iter().copied()).collect()
    }

    #[test]
    fn bars_show_percentages() {
        let text = results(&poll().options, &votes(&[0, 0, 1, 0]));
        assert!(text.contains("▰▰▰▰▰▰▰▱▱▱ %75 (3)"), "{text}");
        assert!(text.contains("▰▰▱▱▱▱▱▱▱▱ %25 (1)"), "{text}");
        assert!(results(&poll().options, &Votes::new()).contains("%0 (0)"));
    }

    #[test]
    fn summary_names_the_winner_or_the_tie() {
        assert_eq!(poll().summary(&votes(&[1, 1, 0])), "🏆 Kazanan: **Köpek** (2 oy)");
        assert_eq!(poll().summary(&votes(&[1, 0])), "🤝 Berabere: **Kedi**, **Köpek** (1'er oy)");
        assert_eq!(poll().summary(&Votes::new()), "Kimse oy vermedi.");
    }

    /// Oylar bellekte değil Redis'te; sonuç yazılamazsa anket kaybolmaz.
    #[tokio::test]
    #[ignore = "gerçek Redis gerektirir (docker compose up)"]
    async fn live_poll_survives() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let (id, now) = (1, 1_000);
        crate::cache::forget(&redis, &key(id)).await;
        save(&redis, id, &poll()).await?;
        // İlk üye oyunu geri alır, ikincisi değiştirir.
        for (user, choice) in [(1, 0), (2, 0), (3, 1), (1, 0), (2, 1)] {
            assert!(vote(&redis, id, UserId::new(user), choice, now).await?.is_some());
        }
        assert!(vote(&redis, id, UserId::new(4), 2, now).await?.is_none(), "olmayan şık");
        assert!(vote(&redis, id, UserId::new(4), 0, poll().ends).await?.is_none(), "süre doldu");
        let expected = HashMap::from([(UserId::new(2), 1), (UserId::new(3), 1)]);
        assert_eq!(load(&redis, id).await?, Some((poll(), expected.clone())));

        let (channel, message) = (ChannelId::new(1), MessageId::new(1));
        assert!(finish(&crate::net::tests::fake_discord(None).await?, &redis, id, channel, message).await.is_err());
        assert_eq!(load(&redis, id).await?.map(|(_, votes)| votes), Some(expected), "ağ hatasında oylar durmalı");
        finish(&crate::net::tests::fake_discord(Some("404 Not Found")).await?, &redis, id, channel, message).await?;
        assert!(load(&redis, id).await?.is_none());
        assert!(vote(&redis, id, UserId::new(5), 0, now).await?.is_none(), "biten anket yeniden oluşmamalı");
        assert!(load(&redis, id).await?.is_none());
        Ok(())
    }
}
