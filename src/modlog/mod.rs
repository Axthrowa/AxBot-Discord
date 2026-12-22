//! Log kanalına (audit log) embed gönderimi.
//!
//! Log kanalı ayarı her auto-mod silmesinde okunur; bu yüzden bellekte önbelleklenir
//! ve sadece ilk okumada / ayar değişince PostgreSQL'e gidilir.

use std::time::Duration;

use dashmap::DashMap;
use poise::serenity_prelude::{
    self as serenity, ChannelId, ChannelType, CreateAttachment, CreateEmbed, CreateEmbedFooter,
    CreateForumPost, CreateMessage, GuildId, Http,
    Mentionable, User, UserId,
};
use sqlx::PgPool;
use tracing::warn;

use crate::cache::GuildCache;
use crate::db::snowflake;
use crate::net::twice;
use crate::moderation::{case_label, duration, ModAction};

pub struct ModLog {
    channels: GuildCache<Option<ChannelId>>,
    /// Kanal forum mu (forumda her kayıt ayrı gönderi açar). Kanal türü değişmediği için bir kez sorulur.
    forums: DashMap<ChannelId, bool>,
    /// Hangi moderatör olaylarının yazılacağı (denetim kaydı ayarları).
    settings: crate::settings::PluginSettings,
}

/// Log embed'inde gösterilecek vaka bilgisi.
pub struct CaseLog<'a> {
    pub action: ModAction,
    /// `None`: işlem uygulandı ama vaka kaydedilemedi.
    pub case_number: Option<i32>,
    pub target: &'a User,
    pub moderator: UserId,
    pub reason: Option<&'a str>,
    pub duration: Option<Duration>,
}

/// Auto-mod'un sildiği bir mesajın log bilgisi.
pub struct AutoModLog<'a> {
    pub channel_id: ChannelId,
    pub author: &'a User,
    pub reason: &'a str,
    pub content: &'a str,
    /// Mesaj silindi mi (yalnızca uyarı verilen kurallarda silinmez).
    pub deleted: bool,
}

impl ModLog {
    pub fn new(settings: crate::settings::PluginSettings) -> Self {
        Self { channels: GuildCache::default(), forums: DashMap::new(), settings }
    }

    pub async fn channel(&self, db: &PgPool, guild_id: GuildId) -> anyhow::Result<Option<ChannelId>> {
        let load = async {
            let id: Option<i64> =
                sqlx::query_scalar("SELECT log_channel_id FROM guild_settings WHERE guild_id = $1")
                    .bind(snowflake(guild_id.get())?)
                    .fetch_optional(db)
                    .await?
                    .flatten();
            Ok(id
                .and_then(|id| u64::try_from(id).ok())
                .filter(|id| *id != 0)
                .map(ChannelId::new))
        };
        self.channels.get_or_load(guild_id, load).await
    }

    /// Kanal veritabanında doğrudan değiştirildiğinde bellekteki kopyayı düşürür.
    pub fn forget(&self, guild_id: GuildId) {
        self.channels.forget(guild_id);
    }

    pub async fn set_channel(
        &self,
        db: &PgPool,
        guild_id: GuildId,
        channel: Option<ChannelId>,
    ) -> anyhow::Result<()> {
        let channel_id = channel.map(|c| snowflake(c.get())).transpose()?;
        sqlx::query(
            "INSERT INTO guild_settings (guild_id, log_channel_id) VALUES ($1, $2)
             ON CONFLICT (guild_id) DO UPDATE SET log_channel_id = EXCLUDED.log_channel_id,
                                                  updated_at = now()",
        )
        .bind(snowflake(guild_id.get())?)
        .bind(channel_id)
        .execute(db)
        .await?;

        self.channels.forget(guild_id);
        Ok(())
    }

    pub async fn case(&self, http: &Http, db: &PgPool, guild_id: GuildId, log: CaseLog<'_>) {
        crate::panel::publish(crate::panel::RealtimeEvent::Moderation {
            guild_id: guild_id.get(),
            action: log.action.title().to_owned(),
            target: log.target.tag(),
        });
        let event = match log.action {
            ModAction::Timeout | ModAction::Quarantine => "mod_mute",
            ModAction::Untimeout | ModAction::Unquarantine => "mod_unmute",
            ModAction::Unban => "mod_unban",
            ModAction::Ban | ModAction::Kick | ModAction::Warn => "mod_ban",
        };
        let enabled = self
            .settings
            .get::<crate::automod::rules::ModSettings>(db, guild_id)
            .await
            .map_or(true, |s| s.log.logs(event));
        if !enabled {
            return;
        }
        let mut embed = CreateEmbed::new()
            .title(format!("{} | {}", log.action.title(), case_label(log.case_number)))
            .colour(log.action.colour())
            .field("Üye", user_line(log.target), true)
            .field("Yetkili", log.moderator.mention().to_string(), true);
        if let Some(d) = log.duration {
            embed = embed.field("Süre", duration::format(d), true);
        }
        embed = embed
            .field("Sebep", log.reason.unwrap_or("Sebep belirtilmedi"), false)
            .footer(CreateEmbedFooter::new(format!("Kullanıcı ID: {}", log.target.id)))
            .timestamp(serenity::Timestamp::now());

        let title = format!("{} | {} | {}", case_label(log.case_number), log.action.title(), log.target.tag());
        self.send(http, db, guild_id, &title, CreateMessage::new().embed(embed)).await;
    }

    pub async fn automod(&self, http: &Http, db: &PgPool, guild_id: GuildId, log: AutoModLog<'_>) {
        crate::panel::publish(crate::panel::RealtimeEvent::Moderation {
            guild_id: guild_id.get(),
            action: format!("🛡️ Auto-mod: {}", log.reason),
            target: log.author.tag(),
        });
        let embed = CreateEmbed::new()
            .title(if log.deleted { "🛡️ Auto-mod | Mesaj silindi" } else { "🛡️ Auto-mod | Kural ihlali" })
            .colour(serenity::Colour::DARK_GREY)
            .field("Üye", user_line(log.author), true)
            .field("Kanal", log.channel_id.mention().to_string(), true)
            .field("Sebep", log.reason, true)
            .field("İçerik", quote_content(log.content), false)
            .footer(CreateEmbedFooter::new(format!("Kullanıcı ID: {}", log.author.id)))
            .timestamp(serenity::Timestamp::now());

        let title = format!("Auto-mod | {}", log.author.tag());
        self.send(http, db, guild_id, &title, CreateMessage::new().embed(embed)).await;
        let item = crate::panel::inbox::Item { author: log.author.id, report: None, channel: log.channel_id, reason: log.reason, content: log.content };
        crate::panel::inbox::add(db, guild_id, item).await;
    }

    /// Kapanan destek biletinin özetini ve konuşma kaydını (transcript) gönderir.
    #[allow(dead_code)]
    pub async fn ticket_closed(
        &self,
        http: &Http,
        db: &PgPool,
        guild_id: GuildId,
        embed: CreateEmbed,
        transcript: CreateAttachment,
    ) {
        self.ticket_closed_with_files(http, db, guild_id, embed, vec![transcript]).await;
    }

    /// Kapanan destek biletinin özetini ve birden çok konuşma kaydı dosyasını (.txt, .html) gönderir.
    pub async fn ticket_closed_with_files(
        &self,
        http: &Http,
        db: &PgPool,
        guild_id: GuildId,
        embed: CreateEmbed,
        files: Vec<CreateAttachment>,
    ) {
        let mut message = CreateMessage::new().embed(embed);
        for file in files {
            message = message.add_file(file);
        }
        self.send(http, db, guild_id, "Bilet kapandı", message).await;
    }

    /// Bilete verilen memnuniyet puanı (bilet kayıtlarının gittiği kanala).
    pub async fn ticket_rated(&self, http: &Http, db: &PgPool, guild_id: GuildId, embed: CreateEmbed) {
        self.send(http, db, guild_id, "Bilet puanı", CreateMessage::new().embed(embed)).await;
    }

    async fn is_forum(&self, http: &Http, channel: ChannelId) -> bool {
        if let Some(known) = self.forums.get(&channel) {
            return *known;
        }
        let Ok(serenity::Channel::Guild(c)) = twice(|| http.get_channel(channel)).await else {
            return false;
        };
        let forum = c.kind == ChannelType::Forum;
        self.forums.insert(channel, forum);
        forum
    }

    /// Log gönderilemezse moderasyon işlemi başarısız sayılmaz; sadece loglanır. Geçici hatada bir kez daha denenir:
    /// kaydın iki kez düşmesi, hiç düşmemesinden iyidir.
    /// Kanal forumsa kayıt `title` adlı yeni bir gönderi olarak açılır.
    async fn send(&self, http: &Http, db: &PgPool, guild_id: GuildId, title: &str, message: CreateMessage) {
        let channel = match self.channel(db, guild_id).await {
            Ok(Some(channel)) => channel,
            Ok(None) => return,
            Err(e) => {
                warn!(guild = %guild_id, error = ?e, "Log kanalı ayarı okunamadı");
                return;
            }
        };

        let sent = if self.is_forum(http, channel).await {
            let name: String = title.chars().take(100).collect();
            twice(|| channel.create_forum_post(http, CreateForumPost::new(name.clone(), message.clone()))).await.map(|_| ())
        } else {
            twice(|| channel.send_message(http, message.clone())).await.map(|_| ())
        };
        if let Err(e) = sent {
            warn!(
                guild = %guild_id,
                channel = %channel,
                error = %e,
                "Log kanalına yazılamadı (botun o kanalda 'Mesaj Gönder', 'Bağlantı Yerleştir' ve 'Dosya Ekle' izni var mı?)"
            );
        }
    }
}

pub fn user_line(user: &User) -> String {
    format!("{} (`{}`)", user.id.mention(), user.tag())
}

/// Kod bloğu içinde, Discord'un alan sınırına (1024) sığacak şekilde gösterir.
fn quote_content(content: &str) -> String {
    const MAX: usize = 1000;
    let safe = content.replace("```", "ʼʼʼ");
    let mut text: String = safe.chars().take(MAX).collect();
    if safe.chars().count() > MAX {
        text.push('…');
    }
    format!("```\n{text}\n```")
}
