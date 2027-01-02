//! Sesli komut: `/sesli-komut aç` ile bot bulunduğu ses kanalını dinler. Yalnızca "Sesli komuta katıl"a
//! basan üyelerin (ve komutu açanın) sesi işlenir. Her konuşma (sessizlikle biten, en fazla 8 sn)
//! `STT_URL`'deki OpenAI uyumlu `/audio/transcriptions` servisiyle yazıya çevrilir (varsayılanı
//! docker-compose'daki yerel Whisper; ses bilgisayardan çıkmaz). Cümle "Ax" ya da "bot" ile başlıyorsa
//! komut olarak çalışır: "Ax geç", "bot sesi kıs", "Ax tarkan çal". En fazla 3 saat açık kalır.
//!
//! Yeni komut eklemek: `Fixed`'e bir durum + `FIXED`'e söyleniş satırları + `run_fixed`'e bir kol
//! (sözcük alan komutlar için `Intent` ve `intent`).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use dashmap::{DashMap, DashSet};
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, Mentionable, MessageId, UserId};
use songbird::tracks::LoopState;
use songbird::{Call, CoreEvent, Event, EventContext, EventHandler};
use tokio::sync::{Mutex, Semaphore};
use tracing::{debug, info, warn};

use crate::ai::Ai;
use crate::config::SttConfig;
use crate::music::Music;

pub const PREFIX: &str = "seslikomut:";
const MAX_DURATION: Duration = Duration::from_secs(3 * 3600);
/// 20 ms'lik tık: 30 tık (0,6 sn) sessizlik konuşmayı bitirir.
const END_SILENCE_TICKS: u32 = 30;
const SAMPLE_RATE: usize = 48_000;
const MIN_SAMPLES: usize = SAMPLE_RATE * 3 / 10;
/// Komutlar kısa; mikrofon susmasa da en geç 6 sn'de çözülür.
const MAX_SAMPLES: usize = SAMPLE_RATE * 6;
/// Ortalama genliği bunun altındaki dilim sessiz sayılır: mikrofon gürültüsü paket göndermeye devam
/// etse de konuşmanın bittiği anlaşılır (yoksa her konuşma 6 sn'yi bekler).
/// shortcut: sabit eşik; kısık mikrofonlu üye kesik duyulursa kişiye göre (gürültü tabanı) ayarlanmalı.
const LOUD_LEVEL: i64 = 200;
/// Sunucu başına aynı anda çözülen konuşma; fazlası atılır (kuyruk birikip komutlar gecikmesin).
const MAX_PARALLEL: usize = 2;
const STT_TIMEOUT: Duration = Duration::from_secs(20);
/// Whisper'a örnek: çağrı sözcüğünü ve komutları doğru yazsın.
const STT_PROMPT: &str = "Ax, geç. Ax, durdur. Ax, devam et. Ax, sesi kıs. Ax, sesi aç. Ax, tarkan çal.";
/// Whisper "Ax"ı farklı yazabiliyor (küçük modelde "X.", "Eks", "Bat").
const WAKE_WORDS: [&str; 8] = ["ax", "aks", "axe", "eks", "ex", "x", "bot", "bat"];
const VOLUME_STEP: f32 = 0.1;
const MAX_VOLUME: f32 = 1.5;

struct Engine {
    stt: SttConfig,
    client: reqwest::Client,
    ai: Arc<Ai>,
}

static ENGINE: OnceLock<Engine> = OnceLock::new();
static SESSIONS: LazyLock<DashMap<GuildId, Arc<Session>>> = LazyLock::new(DashMap::new);

/// Açılışta bir kez: `STT_URL` boşsa özellik kapalı kalır.
pub fn configure(stt: Option<SttConfig>, client: reqwest::Client, ai: Arc<Ai>) {
    if let Some(stt) = stt {
        info!(url = %stt.url, model = %stt.model, "Sesli komut etkin");
        let _ = ENGINE.set(Engine { stt, client, ai });
    }
}

pub fn available() -> bool {
    ENGINE.get().is_some()
}

struct Session {
    id: u64,
    channel: ChannelId,
    text_channel: ChannelId,
    message: OnceLock<MessageId>,
    ctx: serenity::Context,
    call: Arc<Mutex<Call>>,
    music: Music,
    consented: DashSet<UserId>,
    speech: std::sync::Mutex<HashMap<UserId, Speech>>,
    busy: Semaphore,
}

#[derive(Default)]
struct Speech {
    pcm: Vec<i16>,
    quiet: u32,
}

/// Sunucuda sesli komut açık mı (bot boşta diye kanaldan ayrılmasın).
pub fn is_active(guild: GuildId) -> bool {
    SESSIONS.contains_key(&guild)
}

/// Dinlemeyi başlatır; `starter` onay vermiş sayılır (komutu kendisi açtı).
pub async fn start(
    ctx: &serenity::Context,
    guild: GuildId,
    channel: ChannelId,
    text_channel: ChannelId,
    call: Arc<Mutex<Call>>,
    music: Music,
    starter: UserId,
) -> anyhow::Result<()> {
    if is_active(guild) {
        anyhow::bail!("bu sunucuda sesli komut zaten açık");
    }
    let id = crate::rand_util::random_u64();
    let session = Arc::new(Session {
        id,
        channel,
        text_channel,
        message: OnceLock::new(),
        ctx: ctx.clone(),
        call: Arc::clone(&call),
        music,
        consented: DashSet::new(),
        speech: std::sync::Mutex::new(HashMap::new()),
        busy: Semaphore::new(MAX_PARALLEL),
    });
    session.consented.insert(starter);
    SESSIONS.insert(guild, session);
    {
        let mut handler = call.lock().await;
        // Sağırken Discord ses göndermez.
        if let Err(e) = handler.deafen(false).await {
            warn!(guild = %guild, error = %e, "Sesli komut için sağırlık kapatılamadı");
        }
        for event in [CoreEvent::VoiceTick, CoreEvent::DriverDisconnect] {
            handler.add_global_event(event.into(), Listener { guild, id });
        }
    }
    tokio::spawn(async move {
        tokio::time::sleep(MAX_DURATION).await;
        stop(guild, Some(id), "3 saat doldu").await;
    });
    info!(guild = %guild, channel = %channel, "Sesli komut açıldı");
    Ok(())
}

pub fn set_message(guild: GuildId, message: MessageId) {
    if let Some(session) = SESSIONS.get(&guild) {
        let _ = session.message.set(message);
    }
}

/// Dinlemeyi bitirir. `id` verilirse yalnızca o oturum kapatılır.
pub async fn stop(guild: GuildId, id: Option<u64>, reason: &str) -> bool {
    let Some((_, session)) = SESSIONS.remove_if(&guild, |_, s| id.is_none_or(|id| s.id == id)) else {
        return false;
    };
    // Kayıt sürüyorsa kulak açık kalmalı.
    if !crate::recording::is_active(guild) {
        let mut handler = session.call.lock().await;
        if handler.current_channel().is_some() {
            let _ = handler.deafen(true).await;
        }
    }
    info!(guild = %guild, reason, "Sesli komut kapandı");
    if let Some(message) = session.message.get() {
        let edit = serenity::EditMessage::new().content(format!("🎙️ **Sesli komut kapandı** ({reason}).")).components(Vec::new());
        if let Err(e) = session.text_channel.edit_message(&session.ctx.http, *message, edit).await {
            warn!(guild = %guild, error = %e, "Sesli komut mesajı güncellenemedi");
        }
    }
    true
}

/// Üye katılır (`true`) ya da çıkar.
pub fn consent(guild: GuildId, user: UserId, join: bool) -> Result<(), &'static str> {
    let session = SESSIONS.get(&guild).map(|s| Arc::clone(&s)).ok_or("Şu an sesli komut açık değil.")?;
    if join {
        session.consented.insert(user);
    } else {
        session.consented.remove(&user);
        if let Ok(mut speech) = session.speech.lock() {
            speech.remove(&user);
        }
    }
    Ok(())
}

/// Bir tıktaki sesler eklenir; biten (sessizlik ya da süre sınırı) ve yeterince uzun konuşmalar döner.
fn is_loud(pcm: &[i16]) -> bool {
    let sum: i64 = pcm.iter().map(|&s| i64::from(s).abs()).sum();
    !pcm.is_empty() && sum / pcm.len() as i64 >= LOUD_LEVEL
}

fn step(speech: &mut HashMap<UserId, Speech>, heard: &HashMap<UserId, &[i16]>) -> Vec<(UserId, Vec<i16>)> {
    for (user, pcm) in heard {
        let loud = is_loud(pcm);
        match speech.get_mut(user) {
            Some(entry) => {
                entry.pcm.extend_from_slice(pcm);
                entry.quiet = if loud { 0 } else { entry.quiet + 1 };
            }
            // Konuşma yalnızca gerçek sesle başlar (gürültü dilimi yeni konuşma açmaz).
            None if loud => {
                speech.insert(*user, Speech { pcm: pcm.to_vec(), quiet: 0 });
            }
            None => {}
        }
    }
    for (user, entry) in speech.iter_mut() {
        if !heard.contains_key(user) {
            entry.quiet += 1;
        }
    }
    let finished: Vec<UserId> = speech
        .iter()
        .filter(|(_, s)| s.quiet >= END_SILENCE_TICKS || s.pcm.len() >= MAX_SAMPLES)
        .map(|(user, _)| *user)
        .collect();
    finished
        .into_iter()
        .filter_map(|user| speech.remove(&user).map(|s| (user, s.pcm)))
        .filter(|(_, pcm)| pcm.len() >= MIN_SAMPLES)
        .collect()
}

/// 48 kHz mono → 16 kHz mono WAV (Whisper'ın beklediği; 3 örneğin ortalaması).
fn wav_16k(pcm: &[i16]) -> Vec<u8> {
    let samples: Vec<i16> = pcm
        .chunks(3)
        .map(|c| (c.iter().map(|&s| i32::from(s)).sum::<i32>() / c.len().max(1) as i32) as i16)
        .collect();
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes()); // bayt/sn
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Küçük harf (Türkçe), noktalama boşluk olur, boşluklar teke iner.
fn normalize(text: &str) -> String {
    let lower = crate::games::hangman::tr_lower(text);
    let cleaned: String = lower.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Çağrı sözcüğünden sonra gelen parçalar ("tamam ax sesi kıs" → ["sesi kıs"]); her çağrı sözcüğü yeni
/// parça başlatır ("ax geç ax geç" → iki "geç"). Mikrofon susmazsa konuşma 8 sn'lik tek parça gelir;
/// komut cümlenin ortasında da kalabilir. İkinci değer: cümle çağrı sözcüğüyle mi başladı (yalnız o
/// zaman "anlamadım" denir; sohbette geçen "bot" sözcüğüne cevap verilmez).
fn commands(text: &str) -> (Vec<String>, bool) {
    let normalized = normalize(text);
    // Dolgu sözcükleri ("sesi biraz kıs", "hadi şunu geç") komutu bozmasın.
    let words: Vec<&str> = normalized.split(' ').filter(|w| !matches!(*w, "" | "lütfen" | "biraz" | "şunu" | "hadi")).collect();
    let starts = words.iter().find(|w| !matches!(**w, "hey" | "hadi" | "ey" | "tamam")).is_some_and(|w| WAKE_WORDS.contains(w));
    let mut parts: Vec<Vec<String>> = Vec::new();
    for word in words {
        if WAKE_WORDS.contains(&word) {
            parts.push(Vec::new());
        } else if let Some(rest) = glued(word) {
            parts.push(vec![rest]);
        } else if let Some(part) = parts.last_mut() {
            part.push(word.to_owned());
        }
    }
    (parts.into_iter().map(|p| p.join(" ")).collect(), starts)
}

/// Bitişik duyulan "Ax sesi aç": Whisper "aksesi" / "axesi" yazar. "Ax"ın "s"si sonraki sözcüğe geçer.
fn glued(word: &str) -> Option<String> {
    if let Some(rest) = word.strip_prefix("aks").filter(|r| r.chars().count() >= 2) {
        return Some(format!("s{rest}"));
    }
    word.strip_prefix("ax").filter(|r| r.chars().count() >= 2).map(|rest| format!("s{rest}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fixed {
    Pause,
    Resume,
    Skip,
    Previous,
    VolumeUp,
    VolumeDown,
    Shuffle,
    Loop,
    Stop,
    Dice,
    Coin,
    Time,
}

/// Söyleniş → komut (normalize edilmiş, tam eşleşme).
const FIXED: &[(Fixed, &[&str])] = &[
    (Fixed::Pause, &["durdur", "duraklat", "dur", "bekle", "müziği durdur", "şarkıyı durdur"]),
    // "sürdür" yok: hata payıyla "durdur"a karışır (zıt anlam).
    (Fixed::Resume, &["devam", "devam et", "devam ettir", "oynat", "müziğe devam"]),
    (Fixed::Skip, &["geç", "atla", "sonraki", "sıradaki", "sonraki şarkı", "şarkıyı geç", "şarkıyı atla", "diğer şarkı"]),
    (Fixed::Previous, &["önceki", "önceki şarkı", "geri", "geri dön", "öncekine dön"]),
    (Fixed::VolumeUp, &["sesi aç", "sesi yükselt", "sesi artır", "sesi arttır", "yükselt", "daha yüksek"]),
    (Fixed::VolumeDown, &["sesi kıs", "sesi azalt", "sesi düşür", "kıs", "azalt", "daha alçak"]),
    (Fixed::Shuffle, &["karıştır", "karışık çal", "sırayı karıştır"]),
    (Fixed::Loop, &["tekrarla", "tekrar et", "döngü", "döngüye al", "bu şarkıyı tekrarla"]),
    (Fixed::Stop, &["kapat", "müziği kapat", "bitir", "müziği bitir", "çık", "ayrıl"]),
    (Fixed::Dice, &["zar at", "zar", "zar atar mısın"]),
    (Fixed::Coin, &["yazı tura", "yazı mı tura mı", "para at", "yazı tura at"]),
    (Fixed::Time, &["saat kaç", "saat"]),
];

const PLAY_WORDS: [&str; 3] = ["çal", "oynat", "aç"];

#[derive(Debug, PartialEq, Eq)]
enum Intent {
    Fixed(Fixed),
    /// "çal tarkan" ya da "tarkan çal".
    Play(String),
    /// "sor ..." → yapay zekâ.
    Ask(String),
}

/// Türkçe harfler sadeleşir, boşluk atılır ("Devam eti" ile "devam et" karşılaştırılabilsin).
fn fold(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            'ç' => 'c',
            'ğ' => 'g',
            'ı' => 'i',
            'ö' => 'o',
            'ş' => 's',
            'ü' => 'u',
            // Whisper bazen "ı" yerine "ý" yazıyor ("sesi kýs").
            'ý' => 'i',
            c => c,
        })
        .collect()
}

/// Harf düzeyinde düzenleme uzaklığı (Levenshtein).
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (row[j + 1] + 1).min(row[j] + 1).min(prev + usize::from(ca != *cb));
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// Duyulanın söylenişe uzaklığı, hata payı içindeyse. Pay: 3 harfe kadar yalnız Türkçe harf farkı
/// ("gec" = "geç"), 4-6 harfte 1, daha uzunda 2 harf (küçük model "devam eti", "zaret", "sesekos" yazabiliyor).
fn closeness(heard: &str, phrase: &str) -> Option<usize> {
    let phrase = fold(phrase);
    let allowed = match phrase.chars().count() {
        0..=3 => 0,
        4..=6 => 1,
        _ => 2,
    };
    Some(distance(&fold(heard), &phrase)).filter(|d| *d <= allowed)
}

fn intent(command: &str) -> Option<Intent> {
    let fixed = FIXED
        .iter()
        .flat_map(|(fixed, phrases)| phrases.iter().filter_map(move |p| closeness(command, p).map(|d| (d, *fixed))))
        .min_by_key(|(d, _)| *d);
    if let Some((_, fixed)) = fixed {
        return Some(Intent::Fixed(fixed));
    }
    let words: Vec<&str> = command.split(' ').filter(|w| !w.is_empty()).collect();
    let (first, last) = (words.first()?, words.last()?);
    let is_play = |w: &str| PLAY_WORDS.iter().any(|p| fold(p) == fold(w));
    if words.len() >= 2 {
        if fold(first) == "sor" {
            return Some(Intent::Ask(words[1..].join(" ")));
        }
        if is_play(first) {
            return Some(Intent::Play(words[1..].join(" ")));
        }
        if is_play(last) {
            return Some(Intent::Play(words[..words.len() - 1].join(" ")));
        }
    }
    None
}

struct Listener {
    guild: GuildId,
    id: u64,
}

#[async_trait]
impl EventHandler for Listener {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(session) = SESSIONS.get(&self.guild).map(|s| Arc::clone(&s)) else {
            return Some(Event::Cancel);
        };
        if session.id != self.id {
            return Some(Event::Cancel);
        }
        match ctx {
            EventContext::VoiceTick(tick) => {
                let mut heard: HashMap<UserId, &[i16]> = HashMap::new();
                for (ssrc, data) in &tick.speaking {
                    let user = crate::recording::speaker(self.guild, *ssrc);
                    if let (Some(user), Some(pcm)) = (user, data.decoded_voice.as_ref()) {
                        if session.consented.contains(&user) {
                            heard.insert(user, pcm.as_slice());
                        }
                    }
                }
                let done = match session.speech.lock() {
                    Ok(mut speech) if !(heard.is_empty() && speech.is_empty()) => step(&mut speech, &heard),
                    _ => Vec::new(),
                };
                for (user, pcm) in done {
                    tokio::spawn(handle(Arc::clone(&session), self.guild, user, pcm, std::time::Instant::now()));
                }
            }
            EventContext::DriverDisconnect(_) => {
                let (guild, id) = (self.guild, self.id);
                tokio::spawn(async move { stop(guild, Some(id), "bot ses kanalından ayrıldı").await });
                return Some(Event::Cancel);
            }
            _ => {}
        }
        None
    }
}

async fn transcribe(engine: &Engine, wav: Vec<u8>) -> anyhow::Result<String> {
    #[derive(serde::Deserialize)]
    struct Reply {
        text: String,
    }
    let send = |wav: Vec<u8>| async {
        let part = reqwest::multipart::Part::bytes(wav).file_name("ses.wav").mime_str("audio/wav")?;
        let form = reqwest::multipart::Form::new()
            .part("file", part)
            .text("model", engine.stt.model.clone())
            .text("language", "tr")
            .text("prompt", STT_PROMPT)
            .text("response_format", "json");
        let mut request = engine.client.post(format!("{}/audio/transcriptions", engine.stt.url)).multipart(form).timeout(STT_TIMEOUT);
        if let Some(key) = &engine.stt.api_key {
            request = request.bearer_auth(key);
        }
        anyhow::Ok(request.send().await?)
    };
    let mut response = send(wav.clone()).await?;
    // Yerel Whisper (speaches) modeli kendiliğinden indirmez: "yüklü değil" (404) gelirse bir kez indirtilir.
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        info!(model = %engine.stt.model, "Sesli komut modeli indiriliyor (ilk kullanım, birkaç dakika sürebilir)");
        engine
            .client
            .post(format!("{}/models/{}", engine.stt.url, engine.stt.model))
            .timeout(Duration::from_secs(15 * 60))
            .send()
            .await?
            .error_for_status()?;
        response = send(wav).await?;
    }
    let reply: Reply = response.error_for_status()?.json().await?;
    Ok(reply.text.trim().to_owned())
}

/// `ended`: konuşmanın bittiği an (süre ölçümü için).
async fn handle(session: Arc<Session>, guild: GuildId, user: UserId, pcm: Vec<i16>, ended: std::time::Instant) {
    let (Some(engine), Ok(_permit)) = (ENGINE.get(), session.busy.try_acquire()) else {
        debug!(guild = %guild, "Sesli komut meşgul; konuşma atlandı");
        return;
    };
    let text = match transcribe(engine, wav_16k(&pcm)).await {
        Ok(text) => text,
        Err(e) => {
            warn!(guild = %guild, error = ?e, "Konuşma yazıya çevrilemedi (STT_URL)");
            return;
        }
    };
    let stt_ms = ended.elapsed().as_millis();
    let (parts, starts) = commands(&text);
    if parts.is_empty() {
        return;
    }
    let result = match parts.iter().find_map(|p| intent(p)) {
        Some(intent) => run(&session, engine, guild, user, intent).await.unwrap_or_else(|e| {
            warn!(guild = %guild, error = ?e, "Sesli komut çalıştırılamadı");
            "❌ Komut çalıştırılamadı.".to_owned()
        }),
        None => {
            // Söyleniş listesini gerçek hatalara göre genişletmek için.
            info!(guild = %guild, heard = %text, "Sesli komut anlaşılamadı");
            if !starts {
                return;
            }
            "❓ Anlamadım. Örnek: *Ax geç*, *Ax durdur*, *Ax sesi kıs*, *Ax tarkan çal*, *Ax sor …*".to_owned()
        }
    };
    let heard: String = text.chars().take(200).collect();
    let message = serenity::CreateMessage::new()
        .content(format!("🎙️ {} *“{heard}”*\n{result}", user.mention()))
        .allowed_mentions(serenity::CreateAllowedMentions::new());
    if let Err(e) = session.text_channel.send_message(&session.ctx.http, message).await {
        warn!(guild = %guild, error = %e, "Sesli komut cevabı gönderilemedi");
    }
    // Hız ölçümü: konuşma sonundan yazıya çevrilene ve cevap gönderilene kadar (öncesinde 0,6 sn sessizlik beklenir).
    let audio_ms = pcm.len() * 1000 / SAMPLE_RATE;
    info!(guild = %guild, heard = %text, audio_ms, stt_ms, total_ms = ended.elapsed().as_millis(), "Sesli komut");
}

async fn run(session: &Session, engine: &Engine, guild: GuildId, user: UserId, intent: Intent) -> anyhow::Result<String> {
    match intent {
        Intent::Fixed(fixed) => run_fixed(session, guild, user, fixed).await,
        Intent::Play(query) => play(session, guild, user, &query).await,
        Intent::Ask(question) => Ok(match crate::ai::complete_once(&engine.ai, "Sesli komutla sorulan soruyu kısaca (en fazla 3 cümle) cevapla.", &question).await {
            Some(Ok(answer)) => answer.chars().take(1500).collect(),
            Some(Err(e)) => {
                warn!(guild = %guild, error = ?e, "Sesli soru cevaplanamadı");
                "❌ Yapay zekâ şu an cevap veremedi.".to_owned()
            }
            None => "🤖 Yapay zekâ bu botta kapalı.".to_owned(),
        }),
    }
}

async fn run_fixed(session: &Session, guild: GuildId, user: UserId, fixed: Fixed) -> anyhow::Result<String> {
    match fixed {
        Fixed::Dice => return Ok(format!("🎲 Zar: **{}**", crate::rand_util::below(6) + 1)),
        Fixed::Coin => return Ok(if crate::rand_util::below(2) == 0 { "🪙 **Yazı**" } else { "🪙 **Tura**" }.to_owned()),
        Fixed::Time => {
            let now = chrono::Utc::now().with_timezone(&crate::tz::DEFAULT);
            return Ok(format!("🕒 Saat **{}** (Türkiye)", now.format("%H:%M")));
        }
        _ => {}
    }
    let music = &session.music;
    let http = &session.ctx.http;
    let Some(call) = music.songbird().get(guild) else {
        return Ok("Şu an müzik çalmıyor.".to_owned());
    };
    let queue = call.lock().await.queue().clone();
    if let Some(problem) = music.dj_problem(&session.ctx.cache, guild, user, session.channel, queue.current().as_ref()) {
        return Ok(problem.to_owned());
    }
    if fixed == Fixed::Stop {
        music.stop_and_leave(guild).await;
        return Ok("⏹️ Müzik kapatıldı.".to_owned());
    }
    if fixed == Fixed::Previous {
        return Ok(match music.play_previous(http, guild).await {
            Some(title) => format!("⏮️ Önceki şarkı: **{title}**"),
            None => "Geçmişte şarkı yok.".to_owned(),
        });
    }
    let Some(current) = queue.current() else {
        return Ok("Şu an çalan bir şarkı yok.".to_owned());
    };
    let reply = match fixed {
        Fixed::Pause => {
            queue.pause()?;
            "⏸️ Durduruldu."
        }
        Fixed::Resume => {
            queue.resume()?;
            "▶️ Devam ediyor."
        }
        Fixed::Skip => {
            // Yeni şarkının kartı kendisi gelir.
            queue.skip()?;
            return Ok("⏭️ Geçildi.".to_owned());
        }
        Fixed::VolumeUp | Fixed::VolumeDown => {
            let step = if fixed == Fixed::VolumeUp { VOLUME_STEP } else { -VOLUME_STEP };
            let level = (((music.volume_of(guild) + step) * 10.0).round() / 10.0).clamp(0.0, MAX_VOLUME);
            music.apply_volume(guild, level).await;
            music.refresh_card_now(http, guild).await;
            return Ok(format!("🔊 Ses %{}", (level * 100.0).round()));
        }
        Fixed::Shuffle => {
            if crate::music::card::shuffle_upcoming(&queue) == 0 {
                return Ok("Karıştırmak için sırada en az 2 şarkı olmalı.".to_owned());
            }
            "🔀 Sıra karıştırıldı."
        }
        Fixed::Loop => {
            if crate::music::track_state(&current).await?.loops != LoopState::default() {
                current.disable_loop()?;
                "🔁 Tekrar kapandı."
            } else {
                current.enable_loop()?;
                "🔁 Bu şarkı tekrarlanacak."
            }
        }
        Fixed::Stop | Fixed::Previous | Fixed::Dice | Fixed::Coin | Fixed::Time => return Ok(String::new()),
    };
    music.refresh_card_now(http, guild).await;
    Ok(reply.to_owned())
}

async fn play(session: &Session, guild: GuildId, user: UserId, query: &str) -> anyhow::Result<String> {
    let music = &session.music;
    let (input, info) = match music.resolve_with_cache(query, user, guild).await {
        Ok(resolved) => resolved,
        Err(message) => return Ok(message),
    };
    let max_len = music.settings(guild).max_length_secs;
    if max_len > 0 && info.duration.is_some_and(|d| d.as_secs() > u64::from(max_len)) {
        return Ok(format!("⏱️ **{}** çok uzun; bu sunucuda en fazla {max_len} saniyelik şarkılar çalınabilir.", info.title));
    }
    let title = info.title.clone();
    music.enqueue(Arc::clone(&session.ctx.http), guild, session.channel, session.text_channel, input, info).await?;
    Ok(format!("🎵 **{title}** sıraya eklendi."))
}

pub fn buttons() -> Vec<serenity::CreateActionRow> {
    vec![serenity::CreateActionRow::Buttons(vec![
        serenity::CreateButton::new(format!("{PREFIX}katil")).label("Sesli komuta katıl").style(serenity::ButtonStyle::Success).emoji('🎙'),
        serenity::CreateButton::new(format!("{PREFIX}ayril")).label("Ayrıl").style(serenity::ButtonStyle::Secondary),
        serenity::CreateButton::new(format!("{PREFIX}kapat")).label("Kapat").style(serenity::ButtonStyle::Danger),
    ])]
}

pub async fn handle_button(ctx: &serenity::Context, component: &serenity::ComponentInteraction) -> anyhow::Result<()> {
    let Some(guild) = component.guild_id else { return Ok(()) };
    let action = component.data.custom_id.strip_prefix(PREFIX).unwrap_or_default();
    let text = match action {
        "katil" | "ayril" => match consent(guild, component.user.id, action == "katil") {
            Ok(()) if action == "katil" => "🎙️ Artık sesin dinleniyor. *Ax geç*, *Ax durdur*, *Ax sesi kıs*, *Ax tarkan çal* gibi konuş.",
            Ok(()) => "🔇 Sesin artık işlenmiyor.",
            Err(problem) => problem,
        },
        "kapat" => {
            let reason = format!("{} kapattı", component.user.name);
            if stop(guild, None, &reason).await { "🎙️ Sesli komut kapatıldı." } else { "Şu an sesli komut açık değil." }
        }
        _ => return Ok(()),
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
    fn needs_the_wake_word() {
        let first = |text: &str| commands(text).0.into_iter().next();
        assert_eq!(first("Ax, geç."), Some("geç".to_owned()));
        assert_eq!(first("Hey AKS sesi KIS lütfen!"), Some("sesi kıs".to_owned()));
        assert_eq!(first("Bot durdur"), Some("durdur".to_owned()));
        assert_eq!(first("Ax geç. Ax geç. Ax geç geç geç"), Some("geç".to_owned()));
        assert_eq!(first("şarkıyı geç"), None);
        assert_eq!(first("Altyazı M.K."), None);
        assert_eq!(first(""), None);
        // Bitişik: "Aksesi aç", "Axesi kıs".
        assert_eq!(first("Aksesi aç."), Some("sesi aç".to_owned()));
        assert_eq!(first("Axesi kıs"), Some("sesi kıs".to_owned()));
        // Mikrofon susmayınca komut uzun konuşmanın ortasında kalır.
        let (parts, starts) = commands("tamam şimdi şarkı güzel ax sesi biraz kıs lütfen");
        assert_eq!(parts, vec!["sesi kıs".to_owned()]);
        assert!(!starts);
        assert_eq!(commands("Ax hadi şunu geç").0, vec!["geç".to_owned()]);
        let (parts, _) = commands("bu şarkı güzel ax sesi kıs");
        assert_eq!(parts.iter().find_map(|p| intent(p)), Some(Intent::Fixed(Fixed::VolumeDown)));
    }

    #[test]
    fn understands_commands() {
        assert_eq!(intent("geç"), Some(Intent::Fixed(Fixed::Skip)));
        assert_eq!(intent("sesi aç"), Some(Intent::Fixed(Fixed::VolumeUp)));
        assert_eq!(intent("devam et"), Some(Intent::Fixed(Fixed::Resume)));
        assert_eq!(intent("yazı tura"), Some(Intent::Fixed(Fixed::Coin)));
        assert_eq!(intent("çal tarkan şımarık"), Some(Intent::Play("tarkan şımarık".to_owned())));
        assert_eq!(intent("tarkan şımarık çal"), Some(Intent::Play("tarkan şımarık".to_owned())));
        assert_eq!(intent("sor dünyanın en yüksek dağı"), Some(Intent::Ask("dünyanın en yüksek dağı".to_owned())));
        assert_eq!(intent("çal"), None);
        assert_eq!(intent("nasılsın"), None);
        assert_eq!(intent(""), None);
    }

    #[test]
    fn tolerates_small_model_mistakes() {
        // base modelinin gerçek çıktıları.
        let understood = |text: &str| commands(text).0.iter().find_map(|p| intent(p));
        assert_eq!(understood("Ax. Devam eti."), Some(Intent::Fixed(Fixed::Resume)));
        assert_eq!(understood("Bot. Zaret."), Some(Intent::Fixed(Fixed::Dice)));
        assert_eq!(understood("x. Durdur"), Some(Intent::Fixed(Fixed::Pause)));
        assert_eq!(understood("Ax sesi kız."), Some(Intent::Fixed(Fixed::VolumeDown)));
        // Canlı denemede duyulanlar (2026-12-16).
        assert_eq!(understood("Ax sesekos."), Some(Intent::Fixed(Fixed::VolumeDown)));
        assert_eq!(understood("Ax. Sesi kýs."), Some(Intent::Fixed(Fixed::VolumeDown)));
        assert_eq!(intent("sesi kis"), Some(Intent::Fixed(Fixed::VolumeDown)));
        assert_eq!(intent("gec"), Some(Intent::Fixed(Fixed::Skip)));
        assert_eq!(intent("tarkan cal"), Some(Intent::Play("tarkan".to_owned())));
        // Pay kısa sözcükte sıfır: "kick" ≠ "geç", "dar" ≠ "dur".
        assert_eq!(intent("kick"), None);
        assert_eq!(intent("dar"), None);
        assert_eq!(distance("kitten", "sitting"), 3);
    }

    #[test]
    fn no_two_commands_are_within_the_error_margin() {
        for (a, phrases_a) in FIXED {
            for (b, phrases_b) in FIXED {
                if a == b {
                    continue;
                }
                for pa in *phrases_a {
                    for pb in *phrases_b {
                        assert!(closeness(pa, pb).is_none(), "{pa:?} ({a:?}) ile {pb:?} ({b:?}) birbirine çok yakın");
                    }
                }
            }
        }
    }

    #[test]
    fn every_phrase_is_normalized_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for (_, phrases) in FIXED {
            for phrase in *phrases {
                assert_eq!(normalize(phrase), *phrase, "normalize edilmemiş söyleniş: {phrase}");
                assert!(seen.insert(*phrase), "iki komutta aynı söyleniş: {phrase}");
            }
        }
    }

    #[test]
    fn speech_ends_after_silence_and_short_noise_is_dropped() {
        let (a, b) = (UserId::new(1), UserId::new(2));
        let frame = vec![1000i16; 960];
        let mut speech = HashMap::new();
        // a: 0,4 sn konuşur; b: tek tık (öksürük).
        for i in 0..20 {
            let mut heard: HashMap<UserId, &[i16]> = HashMap::from([(a, frame.as_slice())]);
            if i == 0 {
                heard.insert(b, frame.as_slice());
            }
            assert!(step(&mut speech, &heard).is_empty());
        }
        let quiet = HashMap::new();
        let mut done = Vec::new();
        for _ in 0..END_SILENCE_TICKS {
            done.extend(step(&mut speech, &quiet));
        }
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, a);
        assert_eq!(done[0].1.len(), 20 * 960);
        assert!(speech.is_empty());
    }

    #[test]
    fn speech_ends_when_only_mic_noise_keeps_coming() {
        let user = UserId::new(1);
        let (voice, noise) = (vec![1000i16; 960], vec![-30i16; 960]);
        let mut speech = HashMap::new();
        // Yalnız gürültüyle konuşma başlamaz.
        assert!(step(&mut speech, &HashMap::from([(user, noise.as_slice())])).is_empty());
        assert!(speech.is_empty());
        for _ in 0..20 {
            assert!(step(&mut speech, &HashMap::from([(user, voice.as_slice())])).is_empty());
        }
        // Paket gelmeye devam etse de sessizlik süresi dolunca konuşma biter (6 sn beklenmez).
        let mut done = Vec::new();
        for _ in 0..END_SILENCE_TICKS {
            done.extend(step(&mut speech, &HashMap::from([(user, noise.as_slice())])));
        }
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].1.len(), (20 + END_SILENCE_TICKS as usize) * 960);
    }

    #[test]
    fn long_speech_is_cut_at_the_limit() {
        let frame = vec![1000i16; 960];
        let user = UserId::new(1);
        let mut speech = HashMap::new();
        let mut done = Vec::new();
        for _ in 0..(MAX_SAMPLES / 960) {
            done.extend(step(&mut speech, &HashMap::from([(user, frame.as_slice())])));
        }
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].1.len(), MAX_SAMPLES);
    }

    /// Gerçek servisle: `STT_TEST_WAV=durdur.wav STT_URL=http://127.0.0.1:8000/v1 cargo test voice_command -- --ignored --nocapture`
    /// (16 kHz mono 16 bit WAV; bot gibi 48 kHz'e açılıp yeniden çevrilir).
    #[tokio::test]
    #[ignore = "yerel Whisper servisi ve ses dosyası ister"]
    async fn transcribes_with_the_real_service() -> anyhow::Result<()> {
        let bytes = std::fs::read(std::env::var("STT_TEST_WAV")?)?;
        let pcm48: Vec<i16> = bytes[44..].as_chunks::<2>().0.iter().flat_map(|b| [i16::from_le_bytes(*b); 3]).collect();
        let engine = Engine {
            stt: SttConfig { url: std::env::var("STT_URL")?, model: "Systran/faster-whisper-small".to_owned(), api_key: None },
            client: reqwest::Client::new(),
            ai: Arc::new(Ai::new(None, reqwest::Client::new())),
        };
        let text = transcribe(&engine, wav_16k(&pcm48)).await?;
        let (parts, _) = commands(&text);
        let understood = parts.iter().find_map(|p| intent(p));
        println!("duyulan: {text:?} → parçalar: {parts:?} → {understood:?}");
        assert!(understood.is_some());
        Ok(())
    }

    #[test]
    fn wav_is_16k_mono() {
        let wav = wav_16k(&[300, 300, 300, -3, -3, -3]);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]), 16_000);
        assert_eq!(wav.len(), 44 + 4);
        assert_eq!(i16::from_le_bytes([wav[44], wav[45]]), 300);
        assert_eq!(i16::from_le_bytes([wav[46], wav[47]]), -3);
    }
}
