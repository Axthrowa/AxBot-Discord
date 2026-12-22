//! Düğmeli topluluk panoları: takım arama (LFG), sıra, geri sayım ve rol etiketleme paneli.
//!
//! Pano durumu Redis'te mesaj kimliğiyle tutulur (`tu:{mesaj}`), süre dolunca kendiliğinden silinir.
//! Düğme kimlikleri `tu:` ile başlar.

use std::time::Duration;

use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow, CreateAllowedMentions, CreateButton, CreateEmbed, CreateEmbedFooter,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, EditMessage, Mentionable, MessageId, RoleId, UserId,
};
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};

pub const PREFIX: &str = "tu:";
const LFG_TTL_SECS: u64 = 6 * 3600;
const QUEUE_TTL_SECS: u64 = 24 * 3600;
pub const MAX_QUEUE: usize = 50;
pub const MAX_COUNTDOWN: Duration = Duration::from_secs(30 * 86_400);

/// shortcut: pano güncellemeleri tek süreç içinde sıraya sokulur; bot birden çok süreçte çalışırsa Redis WATCH gerekir.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Lfg,
    Queue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub kind: Kind,
    pub owner: u64,
    pub title: String,
    pub note: String,
    /// Takım büyüklüğü (sıra için 0 = sınırsız).
    pub size: u32,
    pub members: Vec<u64>,
    #[serde(default)]
    pub closed: bool,
}

pub enum Joined {
    Added,
    Already,
    Full,
}

impl Board {
    pub fn join(&mut self, user: u64) -> Joined {
        if self.members.contains(&user) {
            return Joined::Already;
        }
        let limit = if self.size == 0 { MAX_QUEUE } else { usize::try_from(self.size).unwrap_or(MAX_QUEUE) };
        if self.members.len() >= limit {
            return Joined::Full;
        }
        self.members.push(user);
        Joined::Added
    }

    pub fn leave(&mut self, user: u64) -> bool {
        let before = self.members.len();
        self.members.retain(|m| *m != user);
        before != self.members.len()
    }

    /// Takım doldu mu? (Sırada dolma yok.)
    pub fn is_full(&self) -> bool {
        self.kind == Kind::Lfg && self.size > 0 && self.members.len() >= usize::try_from(self.size).unwrap_or(usize::MAX)
    }

    pub fn embed(&self) -> CreateEmbed {
        let list = if self.members.is_empty() {
            "_Henüz kimse yok._".to_owned()
        } else {
            self.members.iter().enumerate().map(|(i, m)| format!("{}. <@{m}>", i + 1)).collect::<Vec<_>>().join("\n")
        };
        let embed = match self.kind {
            Kind::Lfg => {
                let status = if self.is_full() { "✅ Takım tamam!" } else if self.closed { "🔒 Kapandı" } else { "Katılmak için **Katıl**'a bas." };
                CreateEmbed::new()
                    .title(format!("🎮 {} — takım arıyor", self.title))
                    .description(if self.note.is_empty() { status.to_owned() } else { format!("{}\n\n{status}", self.note) })
                    .field(format!("Oyuncular ({}/{})", self.members.len(), self.size), list, false)
                    .colour(if self.is_full() { serenity::Colour::from_rgb(87, 242, 135) } else { serenity::Colour::BLURPLE })
            }
            Kind::Queue => CreateEmbed::new()
                .title(format!("📋 {}", self.title))
                .description(if self.closed { "🔒 Sıra kapandı." } else { "**Katıl** ile sıraya gir; kuran ya da yetkili **Sıradaki**'ni çağırır." })
                .field(format!("Sırada ({})", self.members.len()), list, false)
                .colour(serenity::Colour::TEAL),
        };
        embed.footer(CreateEmbedFooter::new("Kuran kişi panoyu kapatabilir."))
    }

    pub fn buttons(&self) -> Vec<CreateActionRow> {
        if self.closed || self.is_full() {
            return Vec::new();
        }
        let mut row = vec![
            CreateButton::new(format!("{PREFIX}katil")).label("Katıl").style(ButtonStyle::Success),
            CreateButton::new(format!("{PREFIX}ayril")).label("Ayrıl").style(ButtonStyle::Secondary),
        ];
        if self.kind == Kind::Queue {
            row.push(CreateButton::new(format!("{PREFIX}sonraki")).label("Sıradaki").style(ButtonStyle::Primary));
        }
        row.push(CreateButton::new(format!("{PREFIX}kapat")).label("Kapat").style(ButtonStyle::Danger));
        vec![CreateActionRow::Buttons(row)]
    }

    fn ttl(&self) -> u64 {
        if self.kind == Kind::Lfg { LFG_TTL_SECS } else { QUEUE_TTL_SECS }
    }
}

fn key(message: MessageId) -> String {
    format!("tu:{message}")
}

pub async fn save(redis: &ConnectionManager, message: MessageId, board: &Board) -> anyhow::Result<()> {
    let mut conn = redis.clone();
    redis::cmd("SET").arg(key(message)).arg(serde_json::to_string(board)?).arg("EX").arg(board.ttl()).query_async::<()>(&mut conn).await?;
    Ok(())
}

async fn load(redis: &ConnectionManager, message: MessageId) -> anyhow::Result<Option<Board>> {
    let mut conn = redis.clone();
    let raw: Option<String> = redis::cmd("GET").arg(key(message)).query_async(&mut conn).await?;
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()))
}

async fn ephemeral(ctx: &serenity::Context, interaction: &ComponentInteraction, text: impl Into<String>) -> anyhow::Result<()> {
    let reply = CreateInteractionResponseMessage::new().content(text).ephemeral(true);
    interaction.create_response(ctx, CreateInteractionResponse::Message(reply)).await?;
    Ok(())
}

fn can_manage(interaction: &ComponentInteraction, owner: u64) -> bool {
    interaction.user.id.get() == owner || interaction.member.as_ref().and_then(|m| m.permissions).is_some_and(|p| p.manage_messages())
}

/// `tu:` düğmeleri.
pub async fn handle_button(ctx: &serenity::Context, redis: &ConnectionManager, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let action = interaction.data.custom_id.trim_start_matches(PREFIX);
    if let Some(rest) = action.strip_prefix("rp:") {
        return role_ping(ctx, redis, interaction, rest).await;
    }
    if action == "iptal" {
        return cancel_countdown(ctx, redis, interaction).await;
    }
    let _guard = LOCK.lock().await;
    let message = interaction.message.id;
    let Some(mut board) = load(redis, message).await? else {
        return ephemeral(ctx, interaction, "⌛ Bu pano artık geçerli değil.").await;
    };
    let user = interaction.user.id.get();
    // Duyuru metni ve etiketlenecekler.
    let mut announce: Option<(String, Vec<UserId>)> = None;
    match action {
        "katil" => match board.join(user) {
            Joined::Added => {}
            Joined::Already => return ephemeral(ctx, interaction, "Zaten listedesin.").await,
            Joined::Full => return ephemeral(ctx, interaction, "Liste dolu.").await,
        },
        "ayril" => {
            if !board.leave(user) {
                return ephemeral(ctx, interaction, "Listede değilsin.").await;
            }
        }
        "sonraki" => {
            if !can_manage(interaction, board.owner) {
                return ephemeral(ctx, interaction, "Sıradakini yalnız kuran kişi ya da yetkili çağırabilir.").await;
            }
            if board.members.is_empty() {
                return ephemeral(ctx, interaction, "Sırada kimse yok.").await;
            }
            let next = board.members.remove(0);
            announce = Some((format!("📣 <@{next}>, sıra sende! ({})", board.title), vec![UserId::new(next.max(1))]));
        }
        "kapat" => {
            if !can_manage(interaction, board.owner) {
                return ephemeral(ctx, interaction, "Panoyu yalnız kuran kişi ya da yetkili kapatabilir.").await;
            }
            board.closed = true;
        }
        _ => return Ok(()),
    }
    if board.is_full() {
        let mentions = board.members.iter().map(|m| format!("<@{m}>")).collect::<Vec<_>>().join(" ");
        let users = board.members.iter().filter(|m| **m != 0).map(|m| UserId::new(*m)).collect();
        announce = Some((format!("✅ **{}** takımı tamam: {mentions} — iyi oyunlar!", board.title), users));
    }
    save(redis, message, &board).await?;
    let update = CreateInteractionResponseMessage::new().embed(board.embed()).components(board.buttons());
    interaction.create_response(ctx, CreateInteractionResponse::UpdateMessage(update)).await?;
    if let Some((text, users)) = announce {
        let _ = interaction.channel_id.send_message(ctx, CreateMessage::new().content(text).allowed_mentions(CreateAllowedMentions::new().users(users))).await;
    }
    Ok(())
}

// ---------------------------------------------------------------- Geri sayım

fn countdown_key(message: MessageId) -> String {
    format!("tu:gs:{message}")
}

pub fn countdown_embed(title: &str, end: i64, state: &str) -> CreateEmbed {
    CreateEmbed::new().title(format!("⏳ {title}")).description(format!("{state}\n\nBitiş: <t:{end}:R> (<t:{end}:f>)")).colour(serenity::Colour::ORANGE)
}

pub fn cancel_button() -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![CreateButton::new(format!("{PREFIX}iptal")).label("İptal et").style(ButtonStyle::Danger)])]
}

/// Geri sayımı kaydeder (iptal için kuran kişi).
pub async fn start_countdown(redis: &ConnectionManager, message: MessageId, owner: UserId, seconds: u64) -> anyhow::Result<()> {
    let mut conn = redis.clone();
    redis::cmd("SET").arg(countdown_key(message)).arg(owner.get()).arg("EX").arg(seconds + 86_400).query_async::<()>(&mut conn).await?;
    Ok(())
}

async fn cancel_countdown(ctx: &serenity::Context, redis: &ConnectionManager, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let mut conn = redis.clone();
    let key = countdown_key(interaction.message.id);
    let owner: Option<u64> = redis::cmd("GET").arg(&key).query_async(&mut conn).await?;
    let Some(owner) = owner else {
        return ephemeral(ctx, interaction, "Bu geri sayım zaten bitti ya da iptal edildi.").await;
    };
    if !can_manage(interaction, owner) {
        return ephemeral(ctx, interaction, "Yalnız kuran kişi ya da yetkili iptal edebilir.").await;
    }
    let deleted: i64 = redis::cmd("DEL").arg(&key).query_async(&mut conn).await?;
    if deleted == 0 {
        return ephemeral(ctx, interaction, "Bu geri sayım zaten bitti.").await;
    }
    let title = interaction.message.embeds.first().and_then(|e| e.title.clone()).unwrap_or_default();
    let embed = CreateEmbed::new().title(title).description(format!("❌ {} iptal etti.", interaction.user.id.mention())).colour(serenity::Colour::DARK_GREY);
    let update = CreateInteractionResponseMessage::new().embed(embed).components(Vec::new());
    interaction.create_response(ctx, CreateInteractionResponse::UpdateMessage(update)).await?;
    Ok(())
}

/// Zamanlayıcıdan: süre doldu. İptal edildiyse hiçbir şey yapılmaz.
pub async fn finish_countdown(http: &serenity::Http, redis: &ConnectionManager, channel_id: u64, message_id: u64, title: &str) -> anyhow::Result<()> {
    let (Some(channel), Some(message)) = (std::num::NonZeroU64::new(channel_id), std::num::NonZeroU64::new(message_id)) else {
        return Ok(());
    };
    let (channel, message) = (ChannelId::from(channel), MessageId::from(message));
    let mut conn = redis.clone();
    let active: bool = redis::cmd("EXISTS").arg(countdown_key(message)).query_async(&mut conn).await?;
    if !active {
        return Ok(()); // İptal edilmiş.
    }
    let embed = CreateEmbed::new().title(format!("⌛ {title}")).description("Süre doldu!").colour(serenity::Colour::from_rgb(87, 242, 135));
    let _ = channel.edit_message(http, message, EditMessage::new().embed(embed).components(Vec::new())).await;
    channel.send_message(http, CreateMessage::new().content(format!("⌛ **{title}** — süre doldu!")).reference_message((channel, message))).await?;
    // Ancak duyurulunca silinir: gönderilemezse görev yeniden denenir.
    crate::cache::forget(redis, &countdown_key(message)).await;
    Ok(())
}

// ---------------------------------------------------------------- Rol etiketleme paneli

pub fn role_ping_button(role: RoleId, minutes: u32, label: &str) -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![CreateButton::new(format!("{PREFIX}rp:{role}:{minutes}")).label(label.chars().take(80).collect::<String>()).style(ButtonStyle::Primary)])]
}

async fn role_ping(ctx: &serenity::Context, redis: &ConnectionManager, interaction: &ComponentInteraction, rest: &str) -> anyhow::Result<()> {
    let mut parts = rest.split(':');
    let (Some(role), Some(minutes)) = (parts.next().and_then(|r| r.parse::<u64>().ok()).filter(|r| *r != 0), parts.next().and_then(|m| m.parse::<u64>().ok())) else {
        return Ok(());
    };
    let Some(guild_id) = interaction.guild_id else { return Ok(()) };
    let role = RoleId::new(role);
    if role.get() == guild_id.get() {
        return ephemeral(ctx, interaction, "@everyone etiketlenemez.").await;
    }
    let mut conn = redis.clone();
    let key = format!("tu:rp:{}", interaction.message.id);
    let ttl = minutes.clamp(1, 1440) * 60;
    let claimed: Option<String> = redis::cmd("SET").arg(&key).arg(interaction.user.id.get()).arg("EX").arg(ttl).arg("NX").query_async(&mut conn).await?;
    if claimed.is_none() {
        let left: i64 = redis::cmd("TTL").arg(&key).query_async(&mut conn).await.unwrap_or(0);
        let at = serenity::Timestamp::now().unix_timestamp() + left.max(0);
        return ephemeral(ctx, interaction, format!("⏳ Bu rol yakın zamanda etiketlendi; tekrar <t:{at}:R>.")).await;
    }
    let text = format!("📣 {} — {} çağırıyor!", role.mention(), interaction.user.id.mention());
    interaction.channel_id.send_message(ctx, CreateMessage::new().content(text).allowed_mentions(CreateAllowedMentions::new().roles(vec![role]))).await?;
    ephemeral(ctx, interaction, "✅ Etiketlendi.").await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(kind: Kind, size: u32) -> Board {
        Board { kind, owner: 1, title: "x".to_owned(), note: String::new(), size, members: vec![1], closed: false }
    }

    #[test]
    fn lfg_fills_up() {
        let mut lfg = board(Kind::Lfg, 2);
        assert!(matches!(lfg.join(1), Joined::Already));
        assert!(!lfg.is_full());
        assert!(matches!(lfg.join(2), Joined::Added));
        assert!(lfg.is_full());
        assert!(matches!(lfg.join(3), Joined::Full));
        assert!(lfg.buttons().is_empty());
        assert!(lfg.leave(2) && !lfg.leave(2));
    }

    #[test]
    fn queue_never_full() {
        let mut queue = board(Kind::Queue, 0);
        for user in 2..=10 {
            assert!(matches!(queue.join(user), Joined::Added));
        }
        assert!(!queue.is_full());
        assert_eq!(queue.members.len(), 10);
    }
}
