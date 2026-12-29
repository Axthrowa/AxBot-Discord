//! Kalıcı zamanlanmış görevler: çekiliş bitişi, hatırlatma, süreli ban kaldırma, süreli rol.
//!
//! Görevler PostgreSQL'de tutulur (bot kapalıyken zamanı gelenler açılışta çalışır).
//! Çalıştırıcı periyodik sorgulamaz: bir sonraki görevin zamanına kadar uyur, daha yakın
//! bir görev eklenirse `Notify` ile anında uyanır.

pub mod recurring;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context as _};
use chrono::{DateTime, Utc};
use poise::serenity_prelude::{self as serenity, ChannelId, CreateAllowedMentions, CreateMessage, GuildId, Http, Mentionable, RoleId, UserId};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::PgPool;
use tokio::sync::Notify;
use tracing::{debug, info, warn};

pub use recurring::spawn as spawn_recurring;

use crate::modlog::{CaseLog, ModLog};
use crate::moderation::{self, ModAction};

/// Uyku en fazla bu kadar sürer (saat değişimi vb. durumlara karşı emniyet).
const MAX_SLEEP: Duration = Duration::from_secs(60);
const BATCH: i64 = 50;
/// Discord'un reddettiği görev (yetki yok, kanal silinmiş) bu kadar denenir.
const MAX_REFUSED_ATTEMPTS: i32 = 5;
/// Ağ ya da veritabanı kesintisinde görev bırakılmaz: 5 dakikada bir, yaklaşık 3 gün denenir.
const MAX_OUTAGE_ATTEMPTS: i32 = 860;
const RETRY_AFTER_SECS: i64 = 60;
const MAX_RETRY_SECS: i64 = 5 * 60;
/// Çalıştırılmak üzere alınan görev bu kadar ileri ertelenir (yarıda kalırsa o zaman tekrar çalışır).
const CLAIM_SECS: i64 = 5 * 60;
/// Tutulan bahis en geç bu kadar sonra iade edilir (en uzun oyundan uzun olmalı).
const BET_HOLD_SECS: i64 = 30 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Task {
    GiveawayEnd {
        giveaway_id: i64,
    },
    Reminder {
        user_id: u64,
        channel_id: u64,
        text: String,
        created_unix: i64,
    },
    Unban {
        guild_id: u64,
        user_id: u64,
    },
    /// `/rol süreli-ver` ile verilen rolün süresi doldu.
    TempRoleEnd {
        guild_id: u64,
        user_id: u64,
        role_id: u64,
    },
    /// `/eğlence geri-sayım` bitti.
    CountdownEnd {
        channel_id: u64,
        message_id: u64,
        title: String,
    },
    /// Butonlu anketin süresi doldu.
    PollEnd {
        poll_id: u64,
        channel_id: u64,
        message_id: u64,
    },
    /// Üyeye DM (bekleme hatırlatıcısı).
    DirectMessage {
        user_id: u64,
        text: String,
    },
    /// DISBOARD öne çıkarma bekleme süresi doldu.
    BumpReminder {
        guild_id: u64,
        channel_id: u64,
        role_id: Option<u64>,
    },
    /// Gecikmeli otomatik rol (sunucuya girişten sonra).
    JoinRoles {
        guild_id: u64,
        user_id: u64,
        role_ids: Vec<u64>,
    },
    /// Süren oyunun bahsi: oyun bitince görev silinir, bot oyun ortasında kapanırsa para geri verilir.
    BetRefund {
        guild_id: u64,
        user_id: u64,
        amount: i64,
    },
    /// Eylemleri bekletilen otomasyon.
    Automation(Box<crate::automations::Delayed>),
}

pub struct Scheduler {
    db: PgPool,
    wake: Notify,
}

/// Görevleri çalıştırmak için gereken paylaşılan nesneler.
#[derive(Clone)]
pub struct Executor {
    pub ctx: poise::serenity_prelude::Context,
    pub settings: crate::settings::PluginSettings,
    pub http: Arc<Http>,
    pub modlog: Arc<ModLog>,
    pub bot_id: UserId,
    pub leveling: Arc<crate::leveling::Leveling>,
    pub redis: redis::aio::ConnectionManager,
}

impl Scheduler {
    pub fn new(db: PgPool) -> Arc<Self> {
        Arc::new(Self {
            db,
            wake: Notify::new(),
        })
    }

    pub async fn schedule(&self, run_at_unix: i64, task: &Task) -> anyhow::Result<i64> {
        let run_at = DateTime::<Utc>::from_timestamp(run_at_unix, 0)
            .ok_or_else(|| anyhow!("geçersiz zaman: {run_at_unix}"))?;
        let id: i64 =
            sqlx::query_scalar("INSERT INTO scheduled_tasks (run_at, payload) VALUES ($1, $2) RETURNING id")
                .bind(run_at)
                .bind(Json(task))
                .fetch_one(&self.db)
                .await?;
        // Çalıştırıcı daha geç bir zamana kadar uyuyor olabilir.
        self.wake.notify_one();
        Ok(id)
    }

    /// Yasağı (`ban`) uygular ve bitişini kaydeder; `until` boşsa yasak kalıcıdır. Üyenin önceki yasağından kalan
    /// "yasağı kaldır" görevi silinir, yoksa yeni yasağı erken kaldırırdı. Bitiş kaydedilemiyorsa süreli yasak uygulanmaz.
    pub async fn ban_until(&self, guild: GuildId, user: UserId, until: Option<i64>, ban: impl Future<Output = serenity::Result<()>>) -> anyhow::Result<serenity::Result<()>> {
        let Some(until) = until else {
            // Kalıcı yasak veritabanını beklemez.
            let banned = ban.await;
            if banned.is_ok() {
                // Yasak uygulandı; hata dönmek "yasaklanamadı" anlamına gelirdi.
                if let Err(e) = self.cancel_unban(guild, user).await {
                    warn!(guild = %guild, user = %user, error = ?e, "Eski süreli yasağın bitişi silinemedi; o tarihte yasak kalkabilir");
                }
            }
            return Ok(banned);
        };
        let run_at = DateTime::<Utc>::from_timestamp(until, 0).ok_or_else(|| anyhow!("geçersiz zaman: {until}"))?;
        let mut tx = self.db.begin().await?;
        delete_unbans(&mut *tx, guild, user).await?;
        sqlx::query("INSERT INTO scheduled_tasks (run_at, payload) VALUES ($1, $2)")
            .bind(run_at)
            .bind(Json(&Task::Unban { guild_id: guild.get(), user_id: user.get() }))
            .execute(&mut *tx)
            .await?;
        if let Err(e) = ban.await {
            return Ok(Err(e));
        }
        tx.commit().await?;
        self.wake.notify_one();
        Ok(Ok(()))
    }

    /// Rolü (`give`) verir ve bitişini kaydeder; önceki bitişin yerini alır. Bitiş kaydedilemiyorsa rol verilmez, yoksa kalıcı olurdu.
    pub async fn role_until(
        &self,
        guild: GuildId,
        user: UserId,
        role: RoleId,
        until: i64,
        give: impl Future<Output = serenity::Result<()>>,
    ) -> anyhow::Result<serenity::Result<()>> {
        let run_at = DateTime::<Utc>::from_timestamp(until, 0).ok_or_else(|| anyhow!("geçersiz zaman: {until}"))?;
        let mut tx = self.db.begin().await?;
        delete_temp_roles(&mut *tx, guild, user, role).await?;
        sqlx::query("INSERT INTO scheduled_tasks (run_at, payload) VALUES ($1, $2)")
            .bind(run_at)
            .bind(Json(&Task::TempRoleEnd { guild_id: guild.get(), user_id: user.get(), role_id: role.get() }))
            .execute(&mut *tx)
            .await?;
        if let Err(e) = give.await {
            return Ok(Err(e));
        }
        tx.commit().await?;
        self.wake.notify_one();
        Ok(Ok(()))
    }

    /// Üyenin yasağı kalktı ya da kalıcı oldu: bekleyen "yasağı kaldır" görevini siler.
    pub async fn cancel_unban(&self, guild: GuildId, user: UserId) -> anyhow::Result<u64> {
        delete_unbans(&self.db, guild, user).await
    }

    /// Bahsi cüzdandan alır ve aynı işlemde güvenceye yazar: oyun yarıda kalırsa para geri döner.
    /// Dönen kimlik oyun sonunda `settle_bets`e verilir; para yetmiyorsa `None`.
    pub async fn place_bet(&self, guild: GuildId, user: UserId, amount: i64) -> anyhow::Result<Option<i64>> {
        let task = Task::BetRefund { guild_id: guild.get(), user_id: user.get(), amount };
        let mut tx = self.db.begin().await?;
        if crate::economy::spend(&mut *tx, guild, user, amount).await?.is_none() {
            return Ok(None);
        }
        let id: i64 = sqlx::query_scalar("INSERT INTO scheduled_tasks (run_at, payload) VALUES (now() + make_interval(secs => $1), $2) RETURNING id")
            .bind(BET_HOLD_SECS as f64)
            .bind(Json(&task))
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(id))
    }

    /// Oyun bitti: güvenceler silinir ve her oyuncuya `payout` eklenir (tek işlem; kaybedildiyse 0).
    /// Son oyuncunun cüzdanını döner. Hata olursa bahisler süreleri dolunca iade edilir.
    pub async fn settle_bets(&self, holds: &[i64], guild: GuildId, users: &[UserId], payout: i64) -> anyhow::Result<i64> {
        let mut tx = self.db.begin().await?;
        let held = sqlx::query("DELETE FROM scheduled_tasks WHERE id = ANY($1)").bind(holds).execute(&mut *tx).await?.rows_affected();
        // İade edilmiş bahis bir de kazanç almasın.
        anyhow::ensure!(usize::try_from(held)? == holds.len(), "bahis daha önce iade edilmiş");
        let mut wallet = 0;
        for user in users {
            wallet = crate::economy::add(&mut *tx, guild, *user, payout).await?;
        }
        tx.commit().await?;
        Ok(wallet)
    }

    /// Açılışta: bekleyen iadelerin oyunları önceki süreçle birlikte bitti, hemen ödenir.
    async fn refund_lost_games(&self) -> anyhow::Result<u64> {
        let done = sqlx::query("UPDATE scheduled_tasks SET run_at = now() WHERE payload->>'kind' = 'bet_refund'").execute(&self.db).await?;
        Ok(done.rows_affected())
    }

    /// Kullanıcının bekleyen hatırlatma sayısı (kötüye kullanım sınırı için).
    pub async fn pending_reminders(&self, user_id: UserId) -> anyhow::Result<i64> {
        let n = sqlx::query_scalar(
            "SELECT COUNT(*) FROM scheduled_tasks
             WHERE payload->>'kind' = 'reminder' AND (payload->>'user_id')::BIGINT = $1",
        )
        .bind(crate::db::snowflake(user_id.get())?)
        .fetch_one(&self.db)
        .await?;
        Ok(n)
    }

    /// Sunucuda bekleyen süreli rol sayısı.
    pub async fn pending_temp_roles(&self, guild: GuildId) -> anyhow::Result<i64> {
        let n = sqlx::query_scalar(
            "SELECT COUNT(*) FROM scheduled_tasks
             WHERE payload->>'kind' = 'temp_role_end' AND (payload->>'guild_id')::BIGINT = $1",
        )
        .bind(crate::db::snowflake(guild.get())?)
        .fetch_one(&self.db)
        .await?;
        Ok(n)
    }

    /// Bir üyedeki süreli rol görevini siler; silinen görev sayısını döndürür.
    pub async fn cancel_temp_role(&self, guild: GuildId, user: UserId, role: RoleId) -> anyhow::Result<u64> {
        delete_temp_roles(&self.db, guild, user, role).await
    }

    /// Bekleyen süreli roller: (üye, rol, bitiş unix), en yakın biten önce.
    pub async fn temp_roles(&self, guild: GuildId, limit: i64) -> anyhow::Result<Vec<(i64, i64, i64)>> {
        let rows = sqlx::query_as(
            "SELECT (payload->>'user_id')::BIGINT, (payload->>'role_id')::BIGINT, EXTRACT(EPOCH FROM run_at)::BIGINT
             FROM scheduled_tasks
             WHERE payload->>'kind' = 'temp_role_end' AND (payload->>'guild_id')::BIGINT = $1
             ORDER BY run_at LIMIT $2",
        )
        .bind(crate::db::snowflake(guild.get())?)
        .bind(limit)
        .fetch_all(&self.db)
        .await?;
        Ok(rows)
    }

    pub fn spawn(self: &Arc<Self>, executor: Executor) {
        let scheduler = Arc::clone(self);
        tokio::spawn(async move {
            info!("Zamanlayıcı başladı");
            match scheduler.refund_lost_games().await {
                Ok(0) => {}
                Ok(count) => info!(count, "Yarım kalan oyunların bahisleri iade ediliyor"),
                Err(e) => warn!(error = ?e, "Yarım kalan oyunların bahisleri okunamadı"),
            }
            loop {
                crate::supervise::round("zamanlayıcı", Duration::from_secs(300), async {
                    if let Err(e) = scheduler.run_due(&executor).await {
                        warn!(error = ?e, "Zamanlanmış görevler çalıştırılamadı");
                    }
                })
                .await;
                let sleep = match scheduler.next_due_in().await {
                    Ok(Some(d)) => d.min(MAX_SLEEP),
                    Ok(None) => MAX_SLEEP,
                    Err(e) => {
                        warn!(error = ?e, "Sıradaki görev zamanı okunamadı");
                        MAX_SLEEP
                    }
                };
                tokio::select! {
                    () = tokio::time::sleep(sleep) => {}
                    () = scheduler.wake.notified() => {}
                }
            }
        });
    }

    async fn next_due_in(&self) -> anyhow::Result<Option<Duration>> {
        let secs: Option<f64> = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM (MIN(run_at) - now()))::FLOAT8 FROM scheduled_tasks",
        )
        .fetch_one(&self.db)
        .await?;
        Ok(secs.map(|s| Duration::from_secs_f64(s.max(0.0))))
    }

    async fn run_due(&self, executor: &Executor) -> anyhow::Result<()> {
        loop {
            // Zamanı gelenler silinmez, ileri ertelenerek "ayrılır": bot görevi çalıştırırken kapanırsa görev
            // kaybolmaz, CLAIM_SECS sonra yeniden çalışır (görevler iki kez çalışsa da zarar vermez).
            let due: Vec<(i64, Json<serde_json::Value>, i32)> = sqlx::query_as(
                "UPDATE scheduled_tasks SET run_at = now() + make_interval(secs => $2) WHERE id IN (
                     SELECT id FROM scheduled_tasks WHERE run_at <= now()
                     ORDER BY run_at LIMIT $1 FOR UPDATE SKIP LOCKED)
                 RETURNING id, payload, attempts",
            )
            .bind(BATCH)
            .bind(CLAIM_SECS as f64)
            .fetch_all(&self.db)
            .await?;
            if due.is_empty() {
                return Ok(());
            }

            for (id, Json(payload), attempts) in due {
                debug!(id, kind = %payload["kind"], "Zamanlanmış görev çalışıyor");
                // Okunamayan görev (başka sürümün yazdığı) yalnız kendini etkiler, birlikte alınan öbür görevleri değil.
                let task = serde_json::from_value::<Task>(payload);
                let result = match &task {
                    Ok(task) => execute(&self.db, executor, id, task).await,
                    Err(e) => Err(anyhow!("görev okunamadı: {e}")),
                };
                let retry = match result {
                    Ok(()) => None,
                    Err(e) => {
                        let refused = e.downcast_ref::<serenity::Error>().is_some_and(crate::net::refused);
                        let retry = retry_in(attempts, refused);
                        match retry {
                            None => warn!(id, ?task, error = ?e, "Görev {} denemede başarısız, vazgeçildi", attempts + 1),
                            Some(secs) if attempts < 3 => warn!(id, ?task, error = ?e, "Görev başarısız, {secs} sn sonra tekrar denenecek"),
                            // Uzun kesintide günlük dolmasın.
                            Some(secs) => debug!(id, attempts, error = ?e, "Görev hâlâ başarısız, {secs} sn sonra tekrar denenecek"),
                        }
                        retry
                    }
                };
                match retry {
                    None => sqlx::query("DELETE FROM scheduled_tasks WHERE id = $1").bind(id).execute(&self.db).await?,
                    Some(secs) => {
                        sqlx::query("UPDATE scheduled_tasks SET run_at = now() + make_interval(secs => $2), attempts = attempts + 1 WHERE id = $1")
                            .bind(id)
                            .bind(secs as f64)
                            .execute(&self.db)
                            .await?
                    }
                };
            }
        }
    }
}

async fn delete_temp_roles(db: impl sqlx::PgExecutor<'_>, guild: GuildId, user: UserId, role: RoleId) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM scheduled_tasks
         WHERE payload->>'kind' = 'temp_role_end' AND (payload->>'guild_id')::BIGINT = $1
           AND (payload->>'user_id')::BIGINT = $2 AND (payload->>'role_id')::BIGINT = $3",
    )
    .bind(crate::db::snowflake(guild.get())?)
    .bind(crate::db::snowflake(user.get())?)
    .bind(crate::db::snowflake(role.get())?)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

async fn delete_unbans(db: impl sqlx::PgExecutor<'_>, guild: GuildId, user: UserId) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM scheduled_tasks
         WHERE payload->>'kind' = 'unban' AND (payload->>'guild_id')::BIGINT = $1 AND (payload->>'user_id')::BIGINT = $2",
    )
    .bind(crate::db::snowflake(guild.get())?)
    .bind(crate::db::snowflake(user.get())?)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

/// Başarısız görev kaç saniye sonra yeniden denenir (1, 2, 4, 5, 5… dk)? `None`: vazgeçilir.
fn retry_in(attempts: i32, refused: bool) -> Option<i64> {
    let limit = if refused { MAX_REFUSED_ATTEMPTS } else { MAX_OUTAGE_ATTEMPTS };
    (attempts + 1 < limit).then(|| (RETRY_AFTER_SECS << attempts.clamp(0, 3)).min(MAX_RETRY_SECS))
}

/// Bahsi geri öder; görev aynı işlemde silinir. Görev yoksa oyun sonuçlanmış ya da iade yapılmıştır: ödenmez.
async fn refund_bet(db: &PgPool, id: i64, guild: GuildId, user: UserId, amount: i64) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    if sqlx::query("DELETE FROM scheduled_tasks WHERE id = $1").bind(id).execute(&mut *tx).await?.rows_affected() == 1 {
        crate::economy::add(&mut *tx, guild, user, amount).await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn execute(db: &PgPool, ex: &Executor, id: i64, task: &Task) -> anyhow::Result<()> {
    match task {
        Task::GiveawayEnd { giveaway_id } => {
            let payout = crate::giveaway::Payout { leveling: &ex.leveling, redis: &ex.redis };
            crate::giveaway::end(&ex.http, db, &payout, *giveaway_id).await
        }
        Task::Reminder {
            user_id,
            channel_id,
            text,
            created_unix,
        } => {
            let user = UserId::new(nonzero(*user_id)?);
            let content = format!(
                "⏰ {} hatırlatma (<t:{created_unix}:R> istemiştin):\n> {text}",
                user.mention()
            );
            let message = CreateMessage::new()
                .content(&content)
                .allowed_mentions(CreateAllowedMentions::new().users(vec![user]));
            // Önce istendiği kanala; yazılamıyorsa DM.
            let channel = ChannelId::new(nonzero(*channel_id)?);
            if channel.send_message(&ex.http, message).await.is_err() {
                let dm = user.create_dm_channel(&ex.http).await.context("DM açılamadı")?;
                dm.id
                    .send_message(&ex.http, CreateMessage::new().content(content))
                    .await
                    .context("hatırlatma gönderilemedi")?;
            }
            Ok(())
        }
        Task::CountdownEnd { channel_id, message_id, title } => crate::teamup::finish_countdown(&ex.http, &ex.redis, *channel_id, *message_id, title).await,
        Task::PollEnd { poll_id, channel_id, message_id } => {
            crate::polls::finish(&ex.http, &ex.redis, *poll_id, nonzero(*channel_id)?.into(), nonzero(*message_id)?.into()).await
        }
        Task::DirectMessage { user_id, text } => {
            let user = UserId::new(nonzero(*user_id)?);
            let dm = user.create_dm_channel(&ex.http).await.context("DM açılamadı")?;
            dm.send_message(&ex.http, CreateMessage::new().content(text)).await?;
            Ok(())
        }
        Task::BumpReminder { channel_id, role_id, .. } => crate::engage::remind_bump(&ex.http, *channel_id, *role_id).await,
        Task::BetRefund { guild_id, user_id, amount } => {
            refund_bet(db, id, GuildId::new(nonzero(*guild_id)?), UserId::new(nonzero(*user_id)?), *amount).await
        }
        Task::JoinRoles { guild_id, user_id, role_ids } => {
            let guild = GuildId::new(nonzero(*guild_id)?);
            let user = UserId::new(nonzero(*user_id)?);
            match ex.http.get_member(guild, user).await {
                Ok(_) => {}
                // Üye bu arada ayrıldıysa rol verilmez.
                Err(e) if ["Unknown Member", "Unknown Guild", "Missing Access"].iter().any(|m| e.to_string().contains(m)) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let roles: Vec<RoleId> = role_ids.iter().filter(|r| **r != 0).map(|r| RoleId::new(*r)).collect();
            let left = crate::members::give_roles(&ex.http, guild, user, &roles).await;
            anyhow::ensure!(left.is_empty(), "{} rol verilemedi", left.len());
            Ok(())
        }
        Task::Automation(delayed) => {
            // Ayrı görevde: yavaş bir webhook öbür görevleri (süreli yasak, çekiliş) bekletmesin.
            let (ex, db, delayed) = (ex.clone(), db.clone(), (**delayed).clone());
            tokio::spawn(async move {
                let tools = crate::automations::Tools { db: &db, redis: &ex.redis, leveling: &ex.leveling };
                if crate::automations::run_delayed(&ex.ctx, tools, &ex.settings, &delayed).await {
                    let at = Utc::now().timestamp() + RETRY_AFTER_SECS;
                    if let Err(e) = Scheduler::new(db.clone()).schedule(at, &Task::Automation(Box::new(delayed))).await {
                        warn!(error = ?e, "Bekleyen otomasyon yeniden denenmek üzere kaydedilemedi");
                    }
                }
            });
            Ok(())
        }
        Task::TempRoleEnd { guild_id, user_id, role_id } => {
            let guild = GuildId::new(nonzero(*guild_id)?);
            let user = UserId::new(nonzero(*user_id)?);
            let role = RoleId::new(nonzero(*role_id)?);
            match ex.http.remove_member_role(guild, user, role, Some("Süreli rolün süresi doldu")).await {
                Ok(()) => Ok(()),
                // Üye ayrılmış ya da rol silinmişse yapılacak bir şey yok.
                Err(e) if ["Unknown Member", "Unknown Role", "Unknown Guild"].iter().any(|m| e.to_string().contains(m)) => Ok(()),
                Err(e) => Err(e.into()),
            }
        }
        Task::Unban { guild_id, user_id } => {
            let guild = GuildId::new(nonzero(*guild_id)?);
            let user = UserId::new(nonzero(*user_id)?);
            let reason = "Süreli yasağın süresi doldu";
            if let Err(e) = ex.http.remove_ban(guild, user, Some(reason)).await {
                // Elle kaldırılmışsa sorun değil.
                if !e.to_string().contains("Unknown Ban") {
                    return Err(e.into());
                }
                return Ok(());
            }
            let new = moderation::NewCase { action: ModAction::Unban, target: user, moderator: ex.bot_id, reason: Some(reason), duration: None, points: 1 };
            let case_number = moderation::record_applied(db, guild, new).await;
            if let Ok(target) = user.to_user(&ex.http).await {
                ex.modlog
                    .case(
                        &ex.http,
                        db,
                        guild,
                        CaseLog {
                            action: ModAction::Unban,
                            case_number,
                            target: &target,
                            moderator: ex.bot_id,
                            reason: Some(reason),
                            duration: None,
                        },
                    )
                    .await;
            }
            Ok(())
        }
    }
}

fn nonzero(id: u64) -> anyhow::Result<u64> {
    if id == 0 {
        Err(anyhow!("sıfır Discord ID"))
    } else {
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_json_roundtrip_is_tagged() -> anyhow::Result<()> {
        let task = Task::Unban { guild_id: 1, user_id: 2 };
        let json = serde_json::to_string(&task)?;
        assert_eq!(json, r#"{"kind":"unban","guild_id":1,"user_id":2}"#);
        let back: Task = serde_json::from_str(&json)?;
        assert!(matches!(back, Task::Unban { guild_id: 1, user_id: 2 }));
        Ok(())
    }

    #[test]
    fn outages_are_retried_for_days_but_refusals_are_not() {
        assert_eq!((0..5).map(|n| retry_in(n, false)).collect::<Vec<_>>(), [Some(60), Some(120), Some(240), Some(300), Some(300)]);
        assert_eq!((0..5).map(|n| retry_in(n, true)).collect::<Vec<_>>(), [Some(60), Some(120), Some(240), Some(300), None]);
        let total: i64 = (0..).map_while(|n| retry_in(n, false)).sum();
        assert!((2 * 86_400..4 * 86_400).contains(&total), "{total}");
    }

    /// `cargo test live_timed_bans_keep_one_end -- --ignored` (önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_timed_bans_keep_one_end() -> anyhow::Result<()> {
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let scheduler = Scheduler::new(db.clone());
        let (guild, user, other) = (GuildId::new(1), UserId::new(41), UserId::new(42));
        let ends = |user: UserId| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT EXTRACT(EPOCH FROM run_at)::BIGINT FROM scheduled_tasks WHERE payload->>'kind' = 'unban' AND payload->>'guild_id' = '1' AND payload->>'user_id' = $1",
                )
                .bind(user.get().to_string())
                .fetch_all(&db)
                .await
            }
        };
        let far = Utc::now().timestamp() + 86_400;
        let refused = || async { Err(serenity::Error::Other("yetki yok")) };

        scheduler.ban_until(guild, user, Some(far), async { Ok(()) }).await??;
        scheduler.ban_until(guild, other, Some(far), async { Ok(()) }).await??;
        scheduler.ban_until(guild, user, Some(far + 60), async { Ok(()) }).await??;
        assert_eq!(ends(user).await?, [far + 60], "yeni süre eskisinin yerini alır");

        assert!(scheduler.ban_until(guild, user, Some(far + 120), refused()).await?.is_err());
        assert!(scheduler.ban_until(guild, user, None, refused()).await?.is_err());
        assert_eq!(ends(user).await?, [far + 60], "uygulanamayan yasak eski bitişe dokunmaz");

        scheduler.ban_until(guild, user, None, async { Ok(()) }).await??;
        assert!(ends(user).await?.is_empty(), "kalıcı yasak kendiliğinden kalkmaz");
        assert_eq!(scheduler.cancel_unban(guild, other).await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn unsaved_timed_ban_is_never_started() -> anyhow::Result<()> {
        let db = PgPool::connect_lazy("postgres://x@127.0.0.1:1/x")?;
        db.close().await;
        let started = std::sync::atomic::AtomicBool::new(false);
        let ban = async {
            started.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        };
        let until = Utc::now().timestamp() + 60;
        assert!(Scheduler::new(db).ban_until(GuildId::new(1), UserId::new(1), Some(until), ban).await.is_err());
        assert!(!started.into_inner(), "üyeye haber de gitmez");
        Ok(())
    }

    /// `cargo test live_temp_roles_always_end -- --ignored` (önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_temp_roles_always_end() -> anyhow::Result<()> {
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let scheduler = Scheduler::new(db.clone());
        // Başka testlerin süreli rolleriyle karışmasın diye ayrı sunucu.
        let (guild, user, role) = (GuildId::new(9301), UserId::new(51), RoleId::new(61));
        let far = Utc::now().timestamp() + 86_400;
        scheduler.cancel_temp_role(guild, user, role).await?;
        scheduler.role_until(guild, user, role, far, async { Ok(()) }).await??;
        scheduler.role_until(guild, user, role, far + 60, async { Ok(()) }).await??;
        let refused = scheduler.role_until(guild, user, role, far + 120, async { Err(serenity::Error::Other("yetki yok")) }).await?;
        assert!(refused.is_err());
        assert_eq!(scheduler.temp_roles(guild, 10).await?, [(51, 61, far + 60)], "verilemeyen rol eski bitişe dokunmaz");
        assert_eq!(scheduler.cancel_temp_role(guild, user, role).await?, 1);
        Ok(())
    }

    /// `cargo test live_bets_are_held_until_the_game_ends -- --ignored` (önizleme veritabanında).
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_bets_are_held_until_the_game_ends() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let url = std::env::var("DATABASE_URL")?;
        let db = crate::db::connect(&crate::config::DatabaseConfig { url, max_connections: 2 }).await?;
        let scheduler = Scheduler::new(db.clone());
        let (guild, player) = (GuildId::new(1), UserId::new(11));
        let wallet = || async { anyhow::Ok(crate::economy::account(&db, guild, player).await?.wallet) };
        crate::economy::add(&db, guild, player, 1000).await?;
        let start = wallet().await?;
        assert_eq!(scheduler.place_bet(guild, player, start + 1).await?, None, "para yetmiyorsa bahis alınmaz");
        let (Some(finished), Some(lost)) = (scheduler.place_bet(guild, player, 100).await?, scheduler.place_bet(guild, player, 250).await?) else {
            anyhow::bail!("bahis alınamadı")
        };
        assert_eq!(wallet().await?, start - 350);
        let due = |id: i64| sqlx::query_scalar::<_, bool>("SELECT run_at <= now() FROM scheduled_tasks WHERE id = $1").bind(id).fetch_optional(&db);

        assert_eq!(due(finished).await?, Some(false), "süren oyunun bahsi iade edilmez");
        assert_eq!(scheduler.settle_bets(&[finished], guild, &[player], 200).await?, start - 150);
        assert!(scheduler.settle_bets(&[finished], guild, &[player], 200).await.is_err(), "aynı oyun iki kez ödenmez");
        assert_eq!(wallet().await?, start - 150);
        assert_eq!(due(finished).await?, None);

        assert!(scheduler.refund_lost_games().await? >= 1);
        assert_eq!(due(lost).await?, Some(true), "yarım kalan oyunun bahsi açılışta ödenir");
        let Json(payload): Json<serde_json::Value> = sqlx::query_scalar("SELECT payload FROM scheduled_tasks WHERE id = $1").bind(lost).fetch_one(&db).await?;
        assert!(matches!(serde_json::from_value(payload)?, Task::BetRefund { guild_id: 1, user_id: 11, amount: 250 }));
        for _ in 0..2 {
            refund_bet(&db, lost, guild, player, 250).await?;
            assert_eq!(wallet().await?, start + 100, "görev iki kez çalışsa da bahis bir kez iade edilir");
        }
        assert!(scheduler.settle_bets(&[lost], guild, &[player], 500).await.is_err(), "iade edilmiş bahis kazanç almaz");
        Ok(())
    }
}
