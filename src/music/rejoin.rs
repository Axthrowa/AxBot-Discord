//! Kopan ses bağlantısını yeniden kurar; müzik kaldığı yerden sürer.
//!
//! İnternet kısa süre kesilince songbird aynı oturumla birkaç kez (~10 sn) dener ve vazgeçer: bot kanalda sessiz kalırdı.
//! Sıra songbird'ün `Call`'ında durduğundan kanaldan çıkıp yeniden girmek yeter: bağlantı yokken parçalar ilerlemez.

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId};
use songbird::events::context_data::{DisconnectKind, DisconnectReason};
use songbird::model::CloseCode;
use songbird::{Call, CoreEvent, Event, EventContext, EventHandler};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use super::{Music, Shared};

/// Denemeler arası bekleme (sn); toplam ~10 dakika, sonra kanaldan çıkılır.
const WAITS: [u64; 14] = [3, 3, 5, 10, 20, 30, 60, 60, 60, 60, 60, 60, 60, 60];

struct Watcher {
    music: Weak<Shared>,
    guild: GuildId,
}

/// Kanala ilk girerken çağrılır.
pub fn watch(call: &mut Call, music: &Music, guild: GuildId) {
    for event in [CoreEvent::DriverConnect, CoreEvent::DriverReconnect, CoreEvent::DriverDisconnect] {
        call.add_global_event(event.into(), Watcher { music: Arc::downgrade(&music.0), guild });
    }
}

/// Bağlantı kendiliğinden mi koptu? Bot atıldıysa, taşındıysa ya da kendi çıktıysa hayır.
fn lost(reason: Option<DisconnectReason>) -> bool {
    !matches!(
        reason,
        None | Some(
            DisconnectReason::Requested
                | DisconnectReason::AttemptDiscarded
                | DisconnectReason::WsClosed(Some(CloseCode::Disconnected | CloseCode::CallTerminated | CloseCode::RateLimited))
        )
    )
}

#[async_trait]
impl EventHandler for Watcher {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(music) = self.music.upgrade().map(Music) else { return Some(Event::Cancel) };
        match ctx {
            EventContext::DriverConnect(_) | EventContext::DriverReconnect(_) => {
                if music.rejoining.remove(&self.guild).is_some() {
                    info!(guild = %self.guild, "Ses bağlantısı yeniden kuruldu");
                }
            }
            // `Connect`: ilk katılım ya da buradaki deneme; sonucuna çağıran bakar.
            EventContext::DriverDisconnect(d)
                if d.kind != DisconnectKind::Connect && lost(d.reason) && music.rejoining.insert(self.guild, false).is_none() =>
            {
                warn!(guild = %self.guild, reason = ?d.reason, "Ses bağlantısı koptu, yeniden bağlanılıyor");
                tokio::spawn(rejoin(music, self.guild, ChannelId::new(d.channel_id.0.get()), &WAITS));
            }
            _ => {}
        }
        None
    }
}

async fn rejoin(music: Music, guild: GuildId, channel: ChannelId, waits: &[u64]) {
    let Some(call) = music.songbird.get(guild) else {
        music.rejoining.remove(&guild);
        return;
    };
    // Bu arada bağlantı kendiliğinden düzeldiyse ya da müzik durdurulduysa bırakılır.
    let wanted = || music.rejoining.contains_key(&guild) && music.songbird.get(guild).is_some_and(|now| Arc::ptr_eq(&now, &call));
    for wait in waits {
        tokio::time::sleep(Duration::from_secs(*wait)).await;
        if !wanted() {
            return;
        }
        // Eski oturum geçersizdir; çıkmadan aynı kanala girilirse songbird yine onu dener.
        let left = call.lock().await.leave().await;
        // Çıkış bildirimi yeni katılımdan sonra gelirse songbird onu yeni bağlantının kopması sayar.
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !wanted() {
            return;
        }
        let result = match left {
            Ok(()) => join(&call, channel).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => {
                music.rejoining.remove(&guild);
                return;
            }
            Err(e) => debug!(guild = %guild, error = %e, "Ses kanalına yeniden bağlanılamadı"),
        }
    }
    if wanted() {
        warn!(guild = %guild, "Ses bağlantısı kurulamadı, müzik durduruldu");
        music.stop_and_leave(guild).await;
    }
}

async fn join(call: &Mutex<Call>, channel: ChannelId) -> songbird::error::JoinResult<()> {
    // Kilit bırakılmadan beklenirse bağlantı bilgisi `Call`'a yazılamaz.
    let joining = call.lock().await.join(channel).await?;
    joining.await
}

impl Music {
    /// Yeniden bağlanma sürerken gelen ses değişikliği: bot kanalda görünmese de müzik silinmez, bitince yeniden bakılır.
    pub(super) fn postpone_if_rejoining(&self, ctx: &serenity::Context, guild: GuildId) -> bool {
        let first = match self.rejoining.get_mut(&guild) {
            None => return false,
            Some(mut waiting) => !std::mem::replace(&mut *waiting, true),
        };
        if first {
            let (music, ctx) = (self.clone(), ctx.clone());
            tokio::spawn(async move {
                while music.rejoining.contains_key(&guild) {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                music.check_listeners(&ctx, guild).await;
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lost_connection_is_restored() {
        for reason in [DisconnectReason::Io, DisconnectReason::TimedOut, DisconnectReason::WsClosed(None), DisconnectReason::WsClosed(Some(CloseCode::SessionInvalid))] {
            assert!(lost(Some(reason)), "{reason:?}");
        }
        for reason in [None, Some(DisconnectReason::Requested), Some(DisconnectReason::WsClosed(Some(CloseCode::Disconnected)))] {
            assert!(!lost(reason), "{reason:?}");
        }
    }

    /// Discord'a hiç ulaşılamıyor (bağlantısız `Call`): denemeler sürerken sıra durur, sonunda temizlenir.
    #[tokio::test]
    async fn queue_waits_for_the_connection() -> anyhow::Result<()> {
        let guild = GuildId::new(9);
        let music = Music::test_queue(guild, &["bir", "iki"]).await?;
        music.rejoining.insert(guild, false);
        let task = tokio::spawn(rejoin(music.clone(), guild, ChannelId::new(3), &[0, 1]));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(music.queued(guild).await.len(), 2, "sıra silinmez");
        assert!(music.rejoining.contains_key(&guild));
        task.await?;
        assert!(!music.rejoining.contains_key(&guild) && music.queued(guild).await.is_empty());

        // Bu arada düzelirse kanala dokunulmaz.
        let music = Music::test_queue(guild, &["bir"]).await?;
        rejoin(music.clone(), guild, ChannelId::new(3), &[0]).await;
        assert_eq!(music.queued(guild).await.len(), 1);
        Ok(())
    }
}
