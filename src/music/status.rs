//! Ses kanalı durumu: çalan şarkı "🎵 Başlık" olarak kanalın durumuna yazılır, müzik bitince temizlenir.
//! `PUT /channels/{id}/voice-status` (en fazla 500 karakter); botun `SET_VOICE_CHANNEL_STATUS` izni olmalı.
//! Panelden kapatılabilir (`MusicSettings::voice_status`).

use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::{ChannelId, GuildId, Http};
use serde_json::json;
use tracing::debug;

use super::Shared;

/// Şarkı bitince bu kadar beklenir; sıradaki başlarsa durum silinmez (titreme olmasın).
const CLEAR_DELAY: Duration = Duration::from_secs(4);
const MAX_LEN: usize = 500;

/// Yalnız "Şarkıcı - Şarkı" yazılır; "(Official Music Video)" gibi ekler kartla aynı kuralla atılır.
pub(crate) fn text_for(title: &str) -> String {
    let name = match super::card::split_title(title) {
        (Some(artist), song) => format!("{artist} - {song}"),
        (None, song) => song,
    };
    format!("🎵 {name}").chars().take(MAX_LEN).collect()
}

async fn put(http: &Http, channel: ChannelId, status: Option<&str>) {
    if let Err(e) = http.edit_voice_status(channel, &json!({ "status": status }), None).await {
        // İzin yoksa her şarkıda uyarı basılmasın.
        debug!(channel = %channel, error = %e, "Ses kanalı durumu yazılamadı (Ses Kanalı Durumunu Ayarla izni?)");
    }
}

impl Shared {
    fn status_enabled(&self, guild_id: GuildId) -> bool {
        self.settings.get(&guild_id).is_none_or(|s| s.voice_status)
    }

    /// Şarkı başladı: botun bulunduğu ses kanalının durumunu yazar (aynıysa istek atılmaz).
    pub(crate) fn show_status(this: &Arc<Self>, http: &Arc<Http>, guild_id: GuildId, title: &str) {
        if !this.status_enabled(guild_id) {
            return;
        }
        let (this, http, text) = (Arc::clone(this), Arc::clone(http), text_for(title));
        tokio::spawn(async move {
            let Some(call) = this.songbird.get(guild_id) else { return };
            let Some(channel) = call.lock().await.current_channel().map(|c| ChannelId::new(c.0.get())) else { return };
            let same = this.voice_status.get(&guild_id).is_some_and(|s| s.0 == channel && s.1 == text);
            if same {
                return;
            }
            put(&http, channel, Some(&text)).await;
            this.voice_status.insert(guild_id, (channel, text, http));
        });
    }

    /// Şarkı bitti: kısa süre sonra hâlâ bir şey çalmıyorsa durumu siler.
    pub(crate) fn clear_status_if_idle(this: &Arc<Self>, guild_id: GuildId) {
        if !this.voice_status.contains_key(&guild_id) {
            return;
        }
        let this = Arc::clone(this);
        tokio::spawn(async move {
            tokio::time::sleep(CLEAR_DELAY).await;
            if this.tracks.iter().any(|t| t.guild_id == guild_id) {
                return;
            }
            this.clear_status(guild_id);
        });
    }

    /// Bot ayrıldı ya da müzik bitti: yazılan durumu arka planda siler.
    pub(crate) fn clear_status(&self, guild_id: GuildId) {
        if let Some((_, (channel, _, http))) = self.voice_status.remove(&guild_id) {
            tokio::spawn(async move { put(&http, channel, None).await });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn status_is_bounded() {
        assert_eq!(super::text_for("Şarkı"), "🎵 Şarkı");
        assert_eq!(super::text_for("BLOK3 - GİT (Official Music Video)"), "🎵 BLOK3 - GİT");
        assert_eq!(super::text_for(&"a".repeat(600)).chars().count(), 500);
    }
}
