//! Ses kaydı: `/kayıt başlat` ile bot ses kanalını kaydeder. Yalnızca "Kayda katıl" butonuna basan
//! üyelerin sesi yazılır; her konuşmacı ayrı dosyadır (`recordings/{sunucu}/{başlangıç}/{üye}.ogg`,
//! 48 kHz mono Opus). Ayrıca onaylayanların hepsi tek dosyada karışık kaydedilir (`0.ogg`, karşılıklı
//! konuşma). Her dosya o dosyadaki ilk sesle başlar; aradaki konuşulmayan anlar sessizlikle doldurulur.
//! En fazla 6 saat sürer, dosyalar 7 gün sonra silinir. Panelden indirilir.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dashmap::{DashMap, DashSet};
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, Http, MessageId, UserId};
use songbird::driver::{Channels, DecodeConfig, DecodeMode, SampleRate};
use songbird::{Call, CoreEvent, Event, EventContext, EventHandler};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex};
use tracing::{info, warn};

pub const PREFIX: &str = "kayit:";
pub const MAX_DURATION: Duration = Duration::from_secs(6 * 3600);
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);
const DIR: &str = "recordings";
/// 20 ms, 48 kHz mono.
const TICK_SAMPLES: usize = 960;
const TICK_BYTES: usize = TICK_SAMPLES * 2;
/// Herkesin sesinin karıştırıldığı dosya (adı sayı: panel yolu denetimi aynı kalır, 0 üye kimliği olamaz).
pub const MIX_FILE: &str = "0.ogg";

enum Chunk {
    Voice(Vec<i16>),
    Silence(u64),
}

struct Track {
    tx: mpsc::UnboundedSender<Chunk>,
    /// İlk sesin geldiği tık; dosya buradan başlar (baştaki sessizlik yazılmaz).
    start: OnceLock<u64>,
    /// Dosyaya yazılmış (sırada bekleyen dahil) 20 ms'lik dilim sayısı.
    written: AtomicU64,
}

impl Track {
    fn new(tx: mpsc::UnboundedSender<Chunk>) -> Self {
        Self { tx, start: OnceLock::new(), written: AtomicU64::new(0) }
    }

    /// `tick` anındaki 20 ms sesi yazar; önceki boşluğu sessizlikle doldurur.
    fn voice(&self, tick: u64, mut pcm: Vec<i16>) {
        let at = tick - *self.start.get_or_init(|| tick);
        let written = self.written.load(Ordering::Relaxed);
        if at > written {
            let _ = self.tx.send(Chunk::Silence(at - written));
        }
        self.written.store(at.max(written) + 1, Ordering::Relaxed);
        // songbird 0.6.1 kayıp paketi mono'da 2 kat uzun (yarısı sıfır) çözer: patlama ve kayma yapar.
        pcm.truncate(TICK_SAMPLES);
        let _ = self.tx.send(Chunk::Voice(pcm));
    }
}

struct Session {
    /// Başlangıç (unix saniyesi); klasör adı.
    id: String,
    channel: ChannelId,
    text_channel: ChannelId,
    message: OnceLock<MessageId>,
    started: Instant,
    /// songbird'ün 20 ms'lik VoiceTick sayısı: zaman çizgisi saatle değil bununla tutulur
    /// (olay gecikince konuşmanın ortasına sessizlik girmesin).
    ticks: AtomicU64,
    http: Arc<Http>,
    call: Arc<Mutex<Call>>,
    consented: DashSet<UserId>,
    tracks: DashMap<UserId, Arc<Track>>,
    /// Karışık kayıt (ilk onayla açılır; kapanırken alınır ki yazıcısı dosyayı kapatsın).
    mix: std::sync::Mutex<Option<Arc<Track>>>,
    writers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Tanı için: yazılan ses dilimi, sahibi bilinmeyen (eşlenmemiş) ses kaynağı ve kayıp paketin
    /// tahminle doldurulduğu dilim sayısı.
    voices: AtomicU64,
    unmapped: AtomicU64,
    lost: AtomicU64,
}

impl Session {
    fn dir(&self, guild: GuildId) -> PathBuf {
        guild_dir(guild).join(&self.id)
    }
}

static SESSIONS: LazyLock<DashMap<GuildId, Arc<Session>>> = LazyLock::new(DashMap::new);
/// Ses kaynağı (SSRC) → üye. Discord bunu bağlanınca bir kez bildirir; kayıt başlamadan önce de tutulmalı.
static SSRCS: LazyLock<DashMap<GuildId, DashMap<u32, UserId>>> = LazyLock::new(DashMap::new);

/// Bağlanmadan önce çağrılır: konuşan üyelerin SSRC'lerini kayıt için not eder.
pub fn watch_speakers(call: &mut Call, guild: GuildId) {
    SSRCS.remove(&guild);
    call.add_global_event(CoreEvent::SpeakingStateUpdate.into(), SpeakerMap { guild });
}

/// Ses kaynağının sahibi (sesli komut da kullanır).
pub fn speaker(guild: GuildId, ssrc: u32) -> Option<UserId> {
    SSRCS.get(&guild).and_then(|m| m.get(&ssrc).map(|u| *u))
}

struct SpeakerMap {
    guild: GuildId,
}

#[async_trait]
impl EventHandler for SpeakerMap {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        if let EventContext::SpeakingStateUpdate(speaking) = ctx {
            if let Some(user) = speaking.user_id.filter(|u| u.0 != 0) {
                SSRCS.entry(self.guild).or_default().insert(speaking.ssrc, UserId::new(user.0));
            }
        }
        None
    }
}

pub fn guild_dir(guild: GuildId) -> PathBuf {
    Path::new(DIR).join(guild.to_string())
}

/// Sunucuda süren kayıt var mı (bot boşta diye kanaldan ayrılmasın).
pub fn is_active(guild: GuildId) -> bool {
    SESSIONS.contains_key(&guild)
}

/// Süren kaydın başlangıç kimliği (panelde yarım dosyalar indirilmesin).
pub fn active_id(guild: GuildId) -> Option<String> {
    SESSIONS.get(&guild).map(|s| s.id.clone())
}

pub fn active_channel(guild: GuildId) -> Option<ChannelId> {
    SESSIONS.get(&guild).map(|s| s.channel)
}

/// Ses bağlantısı ayarı: gelen ses baştan çözülür, çünkü songbird bağlantı kurulduktan sonra
/// çözmeyi açmayı yok sayar. Bot kayıt dışında sağır olduğu için Discord ses göndermez, maliyeti yoktur.
pub fn voice_config() -> songbird::Config {
    songbird::Config::default()
        .decode_mode(DecodeMode::Decode(DecodeConfig::new(Channels::Mono, SampleRate::Hz48000)))
        // Varsayılan 100 ms tampon tarayıcı istemcisinin titrek paketlerine yetmiyor: geç paket
        // kayıp sayılıp tahminle doldurulur (bozuk ses). Kayıtta gecikme önemsiz → 300 ms.
        .playout_buffer_length(std::num::NonZeroU8::new(15).unwrap_or(std::num::NonZeroU8::MIN))
        .playout_spike_length(10)
}

/// Kaydı başlatır; onay mesajı gönderildikten sonra `set_message` ile bağlanır.
pub async fn start(
    http: Arc<Http>,
    guild: GuildId,
    channel: ChannelId,
    text_channel: ChannelId,
    call: Arc<Mutex<Call>>,
) -> anyhow::Result<()> {
    if is_active(guild) {
        anyhow::bail!("bu sunucuda zaten kayıt sürüyor");
    }
    let id = serenity::Timestamp::now().unix_timestamp().to_string();
    let session = Arc::new(Session {
        id: id.clone(),
        channel,
        text_channel,
        message: OnceLock::new(),
        started: Instant::now(),
        ticks: AtomicU64::new(0),
        http,
        call: Arc::clone(&call),
        consented: DashSet::new(),
        tracks: DashMap::new(),
        mix: std::sync::Mutex::new(None),
        writers: Mutex::new(Vec::new()),
        voices: AtomicU64::new(0),
        unmapped: AtomicU64::new(0),
        lost: AtomicU64::new(0),
    });
    tokio::fs::create_dir_all(session.dir(guild)).await?;
    // Aynı anda iki yetkili başlatırsa ikincisi ilkinin kaydını ezmesin.
    match SESSIONS.entry(guild) {
        dashmap::Entry::Occupied(_) => anyhow::bail!("bu sunucuda zaten kayıt sürüyor"),
        dashmap::Entry::Vacant(free) => free.insert(Arc::clone(&session)),
    };
    {
        let mut handler = call.lock().await;
        // Sağırken Discord ses göndermez.
        if let Err(e) = handler.deafen(false).await {
            warn!(guild = %guild, error = %e, "Kayıt için sağırlık kapatılamadı");
        }
        for event in [CoreEvent::VoiceTick, CoreEvent::DriverDisconnect] {
            handler.add_global_event(event.into(), Receiver { guild, id: id.clone() });
        }
    }
    tokio::spawn(async move {
        tokio::time::sleep(MAX_DURATION).await;
        stop(guild, Some(&id), "6 saat sınırı doldu").await;
    });
    info!(guild = %guild, channel = %channel, "Ses kaydı başladı");
    Ok(())
}

pub fn set_message(guild: GuildId, message: MessageId) {
    if let Some(session) = SESSIONS.get(&guild) {
        let _ = session.message.set(message);
    }
}

pub struct Summary {
    pub duration: Duration,
    pub speakers: usize,
}

/// Kaydı bitirir ve dosyaları kapatır. `id` verilirse yalnızca o kayıt durdurulur.
pub async fn stop(guild: GuildId, id: Option<&str>, reason: &str) -> Option<Summary> {
    let (_, session) = SESSIONS.remove_if(&guild, |_, s| id.is_none_or(|id| s.id == id))?;
    let speakers = session.tracks.iter().filter(|t| t.start.get().is_some()).count();
    // Göndericiler düşünce yazıcılar dosyayı kapatır.
    session.tracks.clear();
    drop(session.mix.lock().ok().and_then(|mut m| m.take()));
    for writer in session.writers.lock().await.drain(..) {
        let _ = writer.await;
    }
    // Sesli komut açıksa kulak açık kalmalı.
    if !crate::voice_command::is_active(guild) {
        let mut handler = session.call.lock().await;
        if handler.current_channel().is_some() {
            let _ = handler.deafen(true).await;
        }
    }
    if speakers == 0 {
        // Kimse konuşmadıysa dosya açılmadı; boş klasör kalmasın.
        let _ = tokio::fs::remove_dir(session.dir(guild)).await;
    }
    let duration = session.started.elapsed();
    let (voices, unmapped, lost) =
        (session.voices.load(Ordering::Relaxed), session.unmapped.load(Ordering::Relaxed), session.lost.load(Ordering::Relaxed));
    info!(guild = %guild, speakers, secs = duration.as_secs(), voices, unmapped, lost, reason, "Ses kaydı bitti");
    if let Some(message) = session.message.get() {
        let text = format!(
            "⏹️ **Kayıt bitti** ({reason}): {}, {speakers} konuşmacı. Dosyalar panelde **7 gün** saklanır.",
            crate::music::format_duration(duration)
        );
        let edit = serenity::EditMessage::new().content(text).components(Vec::new());
        if let Err(e) = session.text_channel.edit_message(&session.http, *message, edit).await {
            warn!(guild = %guild, error = %e, "Kayıt mesajı güncellenemedi");
        }
    }
    Some(Summary { duration, speakers })
}

/// Üye kayda katılır (`true`) ya da çıkar.
pub fn consent(guild: GuildId, user: UserId, join: bool) -> Result<(), &'static str> {
    let session = SESSIONS.get(&guild).map(|s| Arc::clone(&s)).ok_or("Şu an kayıt yok.")?;
    if !join {
        session.consented.remove(&user);
        return Ok(());
    }
    session.consented.insert(user);
    if !session.tracks.contains_key(&user) {
        session.tracks.insert(user, open_track(&session, guild, &format!("{user}.ogg")));
    }
    if let Ok(mut mix) = session.mix.lock() {
        if mix.is_none() {
            *mix = Some(open_track(&session, guild, MIX_FILE));
        }
    }
    Ok(())
}

/// Yeni dosya ve yazıcısı; dosya ilk ses gelince açılır.
fn open_track(session: &Arc<Session>, guild: GuildId, file: &str) -> Arc<Track> {
    let (tx, rx) = mpsc::unbounded_channel();
    let track = Arc::new(Track::new(tx));
    let writer = tokio::spawn(write_track(session.dir(guild).join(file), rx));
    if let Ok(mut writers) = session.writers.try_lock() {
        writers.push(writer);
    } else {
        let session = Arc::clone(session);
        tokio::spawn(async move { session.writers.lock().await.push(writer) });
    }
    track
}

/// Aynı 20 ms'deki sesleri toplar (taşma kırpılır).
fn mix_frames(frames: &[&Vec<i16>]) -> Vec<i16> {
    let len = frames.iter().map(|f| f.len()).max().unwrap_or(0);
    (0..len)
        .map(|i| {
            let sum: i32 = frames.iter().filter_map(|f| f.get(i)).map(|s| i32::from(*s)).sum();
            i16::try_from(sum.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
        })
        .collect()
}

/// Bir konuşmacının sesini ffmpeg ile Opus'a (Ogg) yazar.
async fn write_track(path: PathBuf, mut rx: mpsc::UnboundedReceiver<Chunk>) {
    // Hiç ses gelmezse dosya da açılmaz.
    let Some(first) = rx.recv().await else { return };
    let child = tokio::process::Command::new(crate::music::filters::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-f", "s16le", "-ar", "48000", "-ac", "1", "-i", "pipe:0", "-c:a", "libopus", "-b:a", "64k", "-y"])
        .arg(&path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "Kayıt dosyası açılamadı (ffmpeg)");
            return;
        }
    };
    let Some(mut stdin) = child.stdin.take() else { return };
    let silence = vec![0u8; TICK_BYTES * 50];
    let mut next = Some(first);
    'chunks: while let Some(chunk) = next.take() {
        next = rx.recv().await;
        let result = match chunk {
            Chunk::Voice(pcm) => {
                let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                stdin.write_all(&bytes).await
            }
            Chunk::Silence(ticks) => {
                let mut left = usize::try_from(ticks).unwrap_or(usize::MAX).saturating_mul(TICK_BYTES);
                let mut result = Ok(());
                while left > 0 && result.is_ok() {
                    let n = left.min(silence.len());
                    result = stdin.write_all(&silence[..n]).await;
                    left -= n;
                }
                result
            }
        };
        if let Err(e) = result {
            warn!(path = %path.display(), error = %e, "Kayıt dosyasına yazılamadı");
            break 'chunks;
        }
    }
    drop(stdin);
    let _ = child.wait().await;
}

struct Receiver {
    guild: GuildId,
    id: String,
}

#[async_trait]
impl EventHandler for Receiver {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(session) = SESSIONS.get(&self.guild).map(|s| Arc::clone(&s)) else {
            return Some(Event::Cancel);
        };
        if session.id != self.id {
            return Some(Event::Cancel);
        }
        match ctx {
            EventContext::VoiceTick(tick) => {
                let now = session.ticks.fetch_add(1, Ordering::Relaxed);
                let mut voices: HashMap<UserId, &Vec<i16>> = HashMap::new();
                for (ssrc, data) in &tick.speaking {
                    let user = speaker(self.guild, *ssrc);
                    match (user, data.decoded_voice.as_ref()) {
                        (Some(user), Some(pcm)) => {
                            if data.packet.is_none() {
                                session.lost.fetch_add(1, Ordering::Relaxed);
                            }
                            voices.insert(user, pcm);
                        }
                        (None, _) => {
                            session.unmapped.fetch_add(1, Ordering::Relaxed);
                        }
                        (Some(_), None) => {}
                    }
                }
                let mut heard = Vec::new();
                for track in session.tracks.iter() {
                    let user = *track.key();
                    let Some(pcm) = voices.get(&user).filter(|_| session.consented.contains(&user)) else { continue };
                    session.voices.fetch_add(1, Ordering::Relaxed);
                    track.voice(now, (*pcm).clone());
                    heard.push(*pcm);
                }
                if !heard.is_empty() {
                    if let Some(mix) = session.mix.lock().ok().and_then(|m| m.clone()) {
                        mix.voice(now, mix_frames(&heard));
                    }
                }
            }
            EventContext::DriverDisconnect(_) => {
                let (guild, id) = (self.guild, self.id.clone());
                tokio::spawn(async move { stop(guild, Some(&id), "bot ses kanalından ayrıldı").await });
                return Some(Event::Cancel);
            }
            _ => {}
        }
        None
    }
}

/// Saklama süresi dolan kayıtları siler (klasör adı başlangıç zamanıdır).
pub async fn cleanup() {
    let now = serenity::Timestamp::now().unix_timestamp();
    let Ok(mut guilds) = tokio::fs::read_dir(DIR).await else { return };
    while let Ok(Some(guild)) = guilds.next_entry().await {
        let Ok(mut sessions) = tokio::fs::read_dir(guild.path()).await else { continue };
        while let Ok(Some(session)) = sessions.next_entry().await {
            let started = session.file_name().to_str().and_then(|n| n.parse::<i64>().ok());
            let expired = started.is_some_and(|t| now - t > i64::try_from(RETENTION.as_secs()).unwrap_or(i64::MAX));
            if expired {
                match tokio::fs::remove_dir_all(session.path()).await {
                    Ok(()) => info!(path = %session.path().display(), "Süresi dolan ses kaydı silindi"),
                    Err(e) => warn!(path = %session.path().display(), error = %e, "Ses kaydı silinemedi"),
                }
            }
        }
    }
}

/// Üyenin bütün kayıt dosyalarını siler (gizlilik silme isteği); sesi karışık dosyada da olduğundan
/// o kayıtların karışık dosyası da silinir.
pub async fn forget_user(user: UserId) {
    let name = format!("{user}.ogg");
    let Ok(mut guilds) = tokio::fs::read_dir(DIR).await else { return };
    while let Ok(Some(guild)) = guilds.next_entry().await {
        let Ok(mut sessions) = tokio::fs::read_dir(guild.path()).await else { continue };
        while let Ok(Some(session)) = sessions.next_entry().await {
            if tokio::fs::remove_file(session.path().join(&name)).await.is_ok() {
                let _ = tokio::fs::remove_file(session.path().join(MIX_FILE)).await;
            }
        }
    }
}

/// Sunucunun bütün kayıtlarını siler.
pub async fn forget_guild(guild: GuildId) {
    let _ = tokio::fs::remove_dir_all(guild_dir(guild)).await;
}

/// Panelden gelen kayıt kimliği / dosya adı güvenli mi (klasör dışına çıkılmasın).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

pub fn valid_file(name: &str) -> bool {
    name.strip_suffix(".ogg").is_some_and(valid_id)
}

/// Kanalda süren kaydın onay butonları.
pub fn buttons() -> Vec<serenity::CreateActionRow> {
    vec![serenity::CreateActionRow::Buttons(vec![
        serenity::CreateButton::new(format!("{PREFIX}katil")).label("Kayda katıl").emoji('🎙').style(serenity::ButtonStyle::Success),
        serenity::CreateButton::new(format!("{PREFIX}cik")).label("Kayıttan çık").style(serenity::ButtonStyle::Secondary),
        serenity::CreateButton::new(format!("{PREFIX}durdur")).label("Kaydı durdur").emoji('⏹').style(serenity::ButtonStyle::Danger),
    ])]
}

/// "Kaydı durdur": `/kayıt durdur` ile aynı yetki (Sunucuyu Yönet).
async fn stop_button(ctx: &serenity::Context, component: &serenity::ComponentInteraction, guild: GuildId) -> anyhow::Result<()> {
    let allowed = component.member.as_ref().and_then(|m| m.permissions).is_some_and(|p| p.manage_guild());
    if !allowed {
        let reply = serenity::CreateInteractionResponseMessage::new().content("⛔ Kaydı yalnızca **Sunucuyu Yönet** yetkisi olanlar durdurabilir.").ephemeral(true);
        component.create_response(ctx, serenity::CreateInteractionResponse::Message(reply)).await?;
        return Ok(());
    }
    // Dosyaların kapanması birkaç saniye sürebilir; Discord 3 sn içinde cevap ister.
    component.defer_ephemeral(ctx).await?;
    let text = match stop(guild, None, &format!("{} durdurdu", component.user.name)).await {
        Some(summary) => format!(
            "⏹️ Kayıt bitti: {}, {} konuşmacı. Dosyalar: Panel → Ses kayıtları.",
            crate::music::format_duration(summary.duration),
            summary.speakers
        ),
        None => "Bu kayıt zaten bitti.".to_owned(),
    };
    component.edit_response(ctx, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

/// "Kayda katıl" / "Kayıttan çık" butonları.
pub async fn handle_button(ctx: &serenity::Context, component: &serenity::ComponentInteraction) -> anyhow::Result<()> {
    let Some(guild) = component.guild_id else { return Ok(()) };
    if component.data.custom_id.ends_with("durdur") {
        return stop_button(ctx, component, guild).await;
    }
    let join = component.data.custom_id.ends_with("katil");
    let user = component.user.id;
    let text = match active_channel(guild) {
        None => "Bu kayıt bitti.".to_owned(),
        Some(channel) if join && ctx.cache.guild(guild).and_then(|g| g.voice_states.get(&user).and_then(|v| v.channel_id)) != Some(channel) => {
            format!("🎧 Kayda katılmak için <#{channel}> ses kanalında olmalısın.")
        }
        Some(_) => match consent(guild, user, join) {
            Ok(()) if join => "🔴 Sesin artık kaydediliyor. İstediğin an **Kayıttan çık**'a basabilirsin.".to_owned(),
            Ok(()) => "⚪ Sesin artık kaydedilmiyor. Şimdiye kadar kaydedilen kısım dosyada kalır.".to_owned(),
            Err(e) => e.to_owned(),
        },
    };
    component
        .create_response(
            ctx,
            serenity::CreateInteractionResponse::Message(serenity::CreateInteractionResponseMessage::new().content(text).ephemeral(true)),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_paths_stay_inside_the_folder() {
        assert!(valid_id("1795635908") && valid_file("341923883617878017.ogg"));
        assert!(!valid_id("..") && !valid_id("") && !valid_id("12/34") && !valid_file("../x.ogg") && !valid_file("12.wav"));
    }

    #[test]
    fn mixes_voices_and_clips() {
        let (a, b) = (vec![100, i16::MAX, -5], vec![50, 10]);
        assert_eq!(mix_frames(&[&a, &b]), vec![150, i16::MAX, -5]);
        assert!(valid_file(MIX_FILE));
    }

    #[test]
    fn tracks_start_at_first_voice_and_keep_frames_20ms() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let track = Track::new(tx);
        track.voice(50, vec![1; TICK_SAMPLES * 2]); // songbird'ün iki kat uzun kayıp paketi
        track.voice(51, vec![2; TICK_SAMPLES]);
        track.voice(54, vec![3; TICK_SAMPLES]);
        assert!(matches!(rx.try_recv(), Ok(Chunk::Voice(p)) if p.len() == TICK_SAMPLES));
        assert!(matches!(rx.try_recv(), Ok(Chunk::Voice(_))));
        assert!(matches!(rx.try_recv(), Ok(Chunk::Silence(2))));
        assert!(matches!(rx.try_recv(), Ok(Chunk::Voice(_))));
        assert!(rx.try_recv().is_err());
    }
}
