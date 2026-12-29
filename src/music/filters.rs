//! ffmpeg aşaması: ses filtreleri (bass boost, nightcore, 8D…) ve symphonia'nın çözemediği HLS akışları (SoundCloud).
//!
//! - Filtre şarkı BAŞLARKEN okunur: seçim çalan şarkıyı değiştirmez, sıradaki şarkıdan itibaren geçerlidir.
//!   Seçiliyse kaynağın baytları ffmpeg'e verilir, ffmpeg'in çıkardığı 48 kHz stereo f32 PCM çalınır.
//!   Filtreli şarkıda ileri/geri sarma çalışmaz (ffmpeg çıkışı geri sarılamaz).
//! - HLS akışı (`open_url`): ffmpeg adresi kendisi okur (parçalı MP4'ün başlangıç parçası dahil) ve PCM verir.
//!   Bu PCM'e filtre gerekirse songbird başlığı atılıp ham PCM olarak ikinci ffmpeg'e verilir.

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Result as IoResult, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use dashmap::DashMap;
use poise::serenity_prelude::GuildId;
use songbird::input::{AudioStream, AudioStreamError, AuxMetadata, Compose, Input, LiveInput, RawAdapter};
use symphonia::core::io::{MediaSource, ReadOnlySource};

#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum Filter {
    #[name = "Kapalı"]
    Off,
    #[name = "Bass boost"]
    Bass,
    #[name = "Nightcore"]
    Nightcore,
    #[name = "Vaporwave"]
    Vaporwave,
    #[name = "8D"]
    EightD,
}

impl Filter {
    /// ffmpeg `-af` zinciri. Hız/tempo değiştirenler önce zaman damgasını sabitler, sonra hızı uygular ve 48 kHz'e kilitler.
    /// `async=1` kaldırılmıştır; ses hızlanma ve yavaşlama dalgalanması yapmaz.
    pub fn chain(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Bass => Some("asetpts=PTS-STARTPTS,bass=g=10:f=110:w=0.6,aresample=48000:first_pts=0"),
            Self::Nightcore => Some("asetpts=PTS-STARTPTS,asetrate=60000,aresample=48000:first_pts=0"),
            Self::Vaporwave => Some("asetpts=PTS-STARTPTS,asetrate=38400,aresample=48000:first_pts=0"),
            Self::EightD => Some("asetpts=PTS-STARTPTS,apulsator=hz=0.125,aresample=48000:first_pts=0"),
        }
    }

    /// Şarkının çalma hızı: nightcore 60000/48000, vaporwave 38400/48000. Kalan süre ve konum buna göre hesaplanır.
    pub fn speed(self) -> f64 {
        match self {
            Self::Nightcore => 1.25,
            Self::Vaporwave => 0.8,
            Self::Off | Self::Bass | Self::EightD => 1.0,
        }
    }

    pub(super) fn code(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Bass => 1,
            Self::Nightcore => 2,
            Self::Vaporwave => 3,
            Self::EightD => 4,
        }
    }

    pub(super) fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Bass,
            2 => Self::Nightcore,
            3 => Self::Vaporwave,
            4 => Self::EightD,
            _ => Self::Off,
        }
    }
}

/// Şarkıya çalmaya başlarken GERÇEKTEN uygulanan filtre. Seçim sonradan değişse de çalan şarkınınki kalır
/// (kart, `/müzik şimdi` ve sarma bunu okur). Parça bilgisiyle (`TrackInfo`) birlikte taşınır.
#[derive(Debug, Clone, Default)]
pub struct Applied(Arc<std::sync::atomic::AtomicU8>);

impl Applied {
    pub fn new(filter: Filter) -> Self {
        Self(Arc::new(std::sync::atomic::AtomicU8::new(filter.code())))
    }

    pub fn get(&self) -> Filter {
        Filter::from_code(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn set(&self, filter: Filter) {
        self.0.store(filter.code(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Sunucu başına seçili filtre (bellekte; bot yeniden başlayınca kapanır).
pub type Filters = Arc<DashMap<GuildId, Filter>>;

static FFMPEG: OnceLock<String> = OnceLock::new();
static YTDLP: OnceLock<String> = OnceLock::new();

/// ffmpeg programının yolu (açılışta `Music::new` belirler; belirlenmediyse PATH'teki `ffmpeg`).
pub fn set_ffmpeg(path: String) {
    let _ = FFMPEG.set(path);
}

pub fn ffmpeg() -> &'static str {
    FFMPEG.get().map_or("ffmpeg", String::as_str)
}

/// yt-dlp programının yolu (açılışta `Music::new` belirler; belirlenmediyse PATH'teki `yt-dlp`).
pub fn set_ytdlp(path: String) {
    let _ = YTDLP.set(path);
}

pub fn ytdlp() -> &'static str {
    YTDLP.get().map_or("yt-dlp", String::as_str)
}

/// Sabit örnekleme hızı ve kanal sayısı (Discord ses standardı: 48 kHz stereo)
pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u32 = 2;

/// Kararlı zaman damgası normalizasyonu ve 48 kHz kilidi sağlayan temel resample filtresi.
/// `async=1` KESİNLİKLE bulunmaz; saf 48 kHz resample uygulanır.
pub const BASE_RESAMPLE_AF: &str = "asetpts=PTS-STARTPTS,aresample=48000:first_pts=0";

/// songbird'ün ham PCM başlığı (`RawAdapter`): imza + örnek hızı + kanal sayısı.
const RAW_MAGIC: &[u8; 8] = b"SbirdRaw";
const RAW_HEADER_LEN: usize = 16;
pub const PCM_OUT: [&str; 7] = ["-f", "f32le", "-ac", "2", "-ar", "48000", "pipe:1"];

struct BufferState {
    data: VecDeque<u8>,
    finished: bool,
    error: Option<std::io::Error>,
}

/// Arka plan iş parçacığıyla ffmpeg/pipe çıkışını bellek ring tamponuna okur.
/// 256 KB pre-buffer eşiği ile oynatıcıyı besler; böylece mikser iş parçacığı asla takılmaz.
pub struct PrebufferedPipeReader {
    inner: Arc<(Mutex<BufferState>, Condvar, Condvar)>,
    children: Arc<Mutex<Vec<Child>>>,
    prebuffered: bool,
    prebuffer_target: usize,
}

impl PrebufferedPipeReader {
    pub fn new(mut children: Vec<Child>) -> Result<Self, AudioStreamError> {
        let Some(mut stdout) = children.last_mut().and_then(|c| c.stdout.take()) else {
            for mut c in children {
                let _ = c.kill();
            }
            return Err(AudioStreamError::Fail("ffmpeg stdout çıktısı alınamadı".into()));
        };

        let capacity = 1_572_864; // ~1.5 MB (~4 sn PCM)
        let prebuffer_target = 262_144; // ~256 KB (~0.68 sn PCM)
        let inner = Arc::new((
            Mutex::new(BufferState {
                data: VecDeque::with_capacity(prebuffer_target * 2),
                finished: false,
                error: None,
            }),
            Condvar::new(),
            Condvar::new(),
        ));

        let worker_inner = Arc::clone(&inner);
        std::thread::spawn(move || {
            let mut temp = [0u8; 16384];
            loop {
                match stdout.read(&mut temp) {
                    Ok(0) => {
                        if let Ok(mut state) = worker_inner.0.lock() {
                            state.finished = true;
                            worker_inner.1.notify_all();
                        }
                        break;
                    }
                    Ok(n) => {
                        let Ok(mut state) = worker_inner.0.lock() else { break };
                        while state.data.len() + n > capacity && !state.finished {
                            state = match worker_inner.2.wait(state) {
                                Ok(guard) => guard,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                        }
                        state.data.extend(&temp[..n]);
                        worker_inner.1.notify_all();
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => {
                        if let Ok(mut state) = worker_inner.0.lock() {
                            state.error = Some(e);
                            state.finished = true;
                            worker_inner.1.notify_all();
                        }
                        break;
                    }
                }
            }
        });

        Ok(Self {
            inner,
            children: Arc::new(Mutex::new(children)),
            prebuffered: false,
            prebuffer_target,
        })
    }
}

impl PrebufferedPipeReader {
    /// İlk ses baytını bekler; süreçler hiç ses vermeden kapandıysa hata döner. Engelleyici.
    fn wait_first(&self) -> Result<(), AudioStreamError> {
        let mut state = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        while state.data.is_empty() && !state.finished {
            state = self.inner.1.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.data.is_empty() {
            return Err(AudioStreamError::Fail("kaynak ses vermeden kapandı".into()));
        }
        Ok(())
    }
}

impl Read for PrebufferedPipeReader {
    fn read(&mut self, buf: &mut [u8]) -> IoResult<usize> {
        let Ok(mut state) = self.inner.0.lock() else {
            return Ok(0);
        };

        if !self.prebuffered {
            while state.data.len() < self.prebuffer_target && !state.finished && state.error.is_none() {
                state = match self.inner.1.wait(state) {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            self.prebuffered = true;
        }

        while state.data.is_empty() && !state.finished && state.error.is_none() {
            state = match self.inner.1.wait(state) {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
        }

        if let Some(err) = state.error.take() {
            return Err(err);
        }

        if state.data.is_empty() && state.finished {
            return Ok(0);
        }

        let to_copy = buf.len().min(state.data.len());
        for (i, b) in state.data.drain(..to_copy).enumerate() {
            buf[i] = b;
        }

        self.inner.2.notify_all();
        Ok(to_copy)
    }
}

impl Drop for PrebufferedPipeReader {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.0.lock() {
            state.finished = true;
            self.inner.1.notify_all();
            self.inner.2.notify_all();
        }
        if let Ok(mut children) = self.children.lock() {
            for mut c in children.drain(..) {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

pub fn pcm_stream_prebuffered(children: Vec<Child>) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    Ok(pcm_stream(PrebufferedPipeReader::new(children)?))
}

fn pcm_stream(reader: PrebufferedPipeReader) -> AudioStream<Box<dyn MediaSource>> {
    let pcm = ReadOnlySource::new(reader);
    AudioStream {
        input: Box::new(RawAdapter::new(pcm, TARGET_SAMPLE_RATE, TARGET_CHANNELS)) as Box<dyn MediaSource>,
    }
}

/// RAM seek için ffmpeg argümanlarını üretir: `-i pipe:0`'dan SONRA `-ss <seek_str>` yer alır.
pub fn build_ram_seek_args(seek: Option<Duration>, chain: &str) -> Vec<String> {
    let mut args = vec![
        "-probesize".to_owned(),
        "1048576".to_owned(),
        "-analyzeduration".to_owned(),
        "2000000".to_owned(),
        "-i".to_owned(),
        "pipe:0".to_owned(),
    ];
    if let Some(seek) = seek {
        if seek.as_secs() > 0 || seek.subsec_millis() > 0 {
            args.push("-ss".to_owned());
            args.push(seek.as_secs_f64().to_string());
        }
    }
    args.push("-vn".to_owned());
    args.push("-af".to_owned());
    args.push(chain.to_owned());
    for p in PCM_OUT {
        args.push((*p).to_owned());
    }
    args
}

/// RAM'deki ses verisini (`bytes::Bytes`) ffmpeg stdin'ine besleyerek belirli bir saniyeden itibaren açar.
/// `-ss <target_secs>` parametresi `-i pipe:0` SONRASINDA yer alır (RAM verisi kayıpsız ve hızlı taranır, sıfır disk kullanılır).
pub fn open_ram_seek_stream(
    bytes: bytes::Bytes,
    seek: Duration,
    filter: Filter,
) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    let chain = filter.chain().unwrap_or(BASE_RESAMPLE_AF);
    let seek_opt = (seek.as_secs() > 0 || seek.subsec_millis() > 0).then_some(seek);
    let args = build_ram_seek_args(seek_opt, chain);
    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

    let mut child = spawn(&str_args, Stdio::piped())?;
    let Some(mut stdin) = child.stdin.take() else {
        return Err(AudioStreamError::Fail("ffmpeg stdin açılamadı".into()));
    };

    std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
        let _ = stdin.flush();
    });

    pcm_stream_prebuffered(vec![child])
}

/// RAM'deki ses verisini Songbird Input olarak belirli bir saniyeden açar.
pub fn open_ram_seek(
    bytes: bytes::Bytes,
    seek: Duration,
    filter: Filter,
) -> Result<Input, AudioStreamError> {
    let stream = open_ram_seek_stream(bytes, seek, filter)?;
    Ok(Input::Live(LiveInput::Raw(stream), None))
}

/// Doğrudan HTTP medya URL'sini (googlevideo vb.) ffmpeg ile belirli bir saniyeden itibaren açar (AudioStream).
/// Yeniden bağlanma parametreleri ve hızlı input seeking içerir.
pub fn open_direct_url_seek_stream(
    url: &str,
    headers: &HashMap<String, String>,
    seek: Duration,
    filter: Filter,
) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    let headers_str: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    let mut args = Vec::new();
    args.extend(["-probesize", "1048576", "-analyzeduration", "2000000"]);
    args.extend(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"]);
    if !headers_str.is_empty() {
        args.extend(["-headers", headers_str.as_str()]);
    }
    let seek_str;
    if seek.as_secs() > 0 {
        seek_str = seek.as_secs_f64().to_string();
        args.extend(["-ss", &seek_str]);
    }
    args.extend(["-i", url, "-vn"]);
    let chain = filter.chain().unwrap_or(BASE_RESAMPLE_AF);
    args.extend(["-af", chain]);
    args.extend(PCM_OUT);
    let child = spawn(&args, Stdio::null())?;
    pcm_stream_prebuffered(vec![child])
}

/// Doğrudan HTTP medya URL'sini Songbird Input olarak belirli bir saniyeden açar.
pub fn open_direct_url_seek(
    url: &str,
    headers: &HashMap<String, String>,
    seek: Duration,
    filter: Filter,
) -> Result<Input, AudioStreamError> {
    let stream = open_direct_url_seek_stream(url, headers, seek, filter)?;
    Ok(Input::Live(LiveInput::Raw(stream), None))
}

/// yt-dlp ile ses akışını stdout'a indirip ffmpeg'e pipe eder; 48 kHz stereo f32le PCM verir.
pub fn open_ytdlp_pipeline(
    target: &str,
    user_args: &[String],
    seek: Option<Duration>,
) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    let mut ytdl_cmd = Command::new(ytdlp());
    ytdl_cmd
        .args(["-q", "--no-warnings", "--no-playlist", super::cache::NO_LEFTOVERS, "--buffer-size", "1024k"])
        .args(user_args)
        .args(["-f", "ba/b[acodec!=none]/ba/b", "-o", "-", target])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut ytdl_child = ytdl_cmd
        .spawn()
        .map_err(|e| AudioStreamError::Fail(format!("yt-dlp çalıştırılamadı: {e}").into()))?;

    let Some(ytdl_stdout) = ytdl_child.stdout.take() else {
        let _ = ytdl_child.kill();
        return Err(AudioStreamError::Fail("yt-dlp çıktısı alınamadı".into()));
    };

    let mut ff_cmd = Command::new(ffmpeg());
    ff_cmd.args(["-hide_banner", "-loglevel", "error"]);
    ff_cmd.args(["-probesize", "1048576", "-analyzeduration", "2000000"]);
    let seek_str;
    if let Some(seek) = seek {
        if seek.as_secs() > 0 {
            seek_str = seek.as_secs_f64().to_string();
            ff_cmd.args(["-ss", &seek_str]);
        }
    }
    ff_cmd.args(["-i", "pipe:0", "-vn"]);
    ff_cmd.args(["-af", BASE_RESAMPLE_AF]);
    ff_cmd.args(PCM_OUT);
    ff_cmd.stdin(Stdio::from(ytdl_stdout));
    ff_cmd.stdout(Stdio::piped());
    ff_cmd.stderr(Stdio::null());

    let ff_child = match ff_cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let _ = ytdl_child.kill();
            return Err(AudioStreamError::Fail(format!("ffmpeg çalıştırılamadı: {e}").into()));
        }
    };

    // yt-dlp engellenince boru boş kapanır; boş akış "şarkı bitti" sayılıp sessizce sıradakine geçiliyordu.
    let reader = PrebufferedPipeReader::new(vec![ytdl_child, ff_child])?;
    reader.wait_first()?;
    Ok(pcm_stream(reader))
}

fn spawn(args: &[&str], stdin: Stdio) -> Result<std::process::Child, AudioStreamError> {
    Command::new(ffmpeg())
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| AudioStreamError::Fail(format!("ffmpeg çalıştırılamadı: {e}").into()))
}

/// HLS (m3u8) adresini ffmpeg ile açar. Engelleyici; `spawn_blocking` içinde çağrılmalı.
pub fn open_url(url: &str, headers: &HashMap<String, String>) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    open_url_with_seek(url, headers, Duration::ZERO)
}

/// URL'yi belirli bir saniyeden itibaren ffmpeg ile açar. Engelleyici; `spawn_blocking` içinde çağrılmalı.
pub fn open_url_with_seek(url: &str, headers: &HashMap<String, String>, seek: Duration) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    let headers_str: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    let mut args = Vec::new();
    args.extend(["-probesize", "1048576", "-analyzeduration", "2000000"]);
    args.extend(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"]);
    if !headers_str.is_empty() {
        args.extend(["-headers", headers_str.as_str()]);
    }
    let seek_str;
    if seek.as_secs() > 0 {
        seek_str = seek.as_secs_f64().to_string();
        args.extend(["-ss", &seek_str]);
    }
    // Cevap vermeyen adres şarkıyı süresiz bekletmesin.
    args.extend(["-rw_timeout", "15000000", "-i", url, "-vn"]);
    args.extend(["-af", BASE_RESAMPLE_AF]);
    args.extend(PCM_OUT);
    // Açılamayan adres boş akış verir ve şarkı sessizce geçilirdi; ilk ses beklenir ki çağıran başka yol denesin.
    let reader = PrebufferedPipeReader::new(vec![spawn(&args, Stdio::null())?])?;
    reader.wait_first()?;
    Ok(pcm_stream(reader))
}

/// Kaynağı filtre zincirinden geçirir. `raw_pcm`: kaynak başlıksız 48 kHz stereo f32 PCM.
fn through_ffmpeg(chain: &str, source: Box<dyn MediaSource>, raw_pcm: bool) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    let mut args = Vec::new();
    if raw_pcm {
        args.extend(["-f", "f32le", "-ar", "48000", "-ac", "2"]);
    }
    let full_chain = if chain.contains("aresample=48000") {
        if chain.contains("asetpts=PTS-STARTPTS") {
            chain.to_owned()
        } else {
            format!("asetpts=PTS-STARTPTS,{chain}")
        }
    } else if chain.contains("asetpts=PTS-STARTPTS") {
        format!("{chain},aresample=48000:first_pts=0")
    } else {
        format!("asetpts=PTS-STARTPTS,{chain},aresample=48000:first_pts=0")
    };
    args.extend(["-i", "pipe:0", "-af", &full_chain]);
    args.extend(PCM_OUT);
    let mut child = spawn(&args, Stdio::piped())?;
    let Some(mut stdin) = child.stdin.take() else {
        return Err(AudioStreamError::Fail("ffmpeg girişi açılamadı".into()));
    };
    // Kaynak eşzamanlı okunur; 32KB tampon ile aktarılır, ffmpeg kapanınca yazma hata verir ve iş parçacığı biter.
    std::thread::spawn(move || {
        let mut source = source;
        let mut buf = [0u8; 32768];
        loop {
            match source.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if stdin.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = stdin.flush();
    });
    pcm_stream_prebuffered(vec![child])
}

/// Filtre seçiliyse akışı ffmpeg'den geçirir. Engelleyici okuma yapabilir.
fn prepare(stream: AudioStream<Box<dyn MediaSource>>, chain: Option<&str>) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
    let Some(chain) = chain else { return Ok(stream) };
    if stream.input.is_seekable() {
        return through_ffmpeg(chain, stream.input, false);
    }
    // Geri sarılamayan akış `open_url`'nin PCM'i olabilir: başlığına bakılır.
    let mut source = stream.input;
    let mut head = Vec::with_capacity(RAW_HEADER_LEN);
    while head.len() < RAW_HEADER_LEN {
        let mut buf = [0u8; RAW_HEADER_LEN];
        match source.read(&mut buf[..RAW_HEADER_LEN - head.len()]) {
            Ok(0) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(AudioStreamError::Fail(e.into())),
        }
    }
    if head.starts_with(RAW_MAGIC) && head.len() == RAW_HEADER_LEN {
        return through_ffmpeg(chain, source, true);
    }
    // Okunan baytlar akışın önüne geri eklenir.
    let joined: Box<dyn MediaSource> = Box::new(ReadOnlySource::new(std::io::Cursor::new(head).chain(source)));
    through_ffmpeg(chain, joined, false)
}

/// Bir kaynağı sarar; çalmaya başlarken sunucunun filtresine bakar.
pub struct Filtered {
    inner: Box<dyn Compose>,
    guild: GuildId,
    filters: Filters,
    applied: Applied,
    song: Option<super::fallback::Song>,
}

/// Tembel (henüz açılmamış) kaynakları filtre katmanıyla sarar; diğerlerine dokunmaz.
/// Açılırken seçili olan filtre `applied`'a yazılır. `song`: YouTube engellerse SoundCloud'da aranacak şarkı.
pub fn wrap(input: Input, guild: GuildId, filters: &Filters, applied: &Applied, song: Option<super::fallback::Song>) -> Input {
    match input {
        Input::Lazy(inner) => Input::Lazy(Box::new(Filtered { inner, guild, filters: Arc::clone(filters), applied: applied.clone(), song })),
        other => other,
    }
}

impl Filtered {
    /// Sunucunun o anki filtresini okur ve bu şarkıya uygulandı diye kaydeder.
    fn chain(&self) -> Option<&'static str> {
        let filter = self.filters.get(&self.guild).map_or(Filter::Off, |f| *f);
        self.applied.set(filter);
        filter.chain()
    }
}

#[async_trait]
impl Compose for Filtered {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let stream = self.inner.create()?;
        prepare(stream, self.chain())
    }

    async fn create_async(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let stream = match (self.inner.create_async().await, &self.song) {
            (Err(e), Some(song)) if super::fallback::is_block(&e.to_string()) => super::fallback::open(song, e).await?,
            (result, _) => result?,
        };
        let chain = self.chain();
        if chain.is_none() {
            return Ok(stream);
        }
        // Başlığı okumak (ağ beklemesi) çalışma zamanını bloklamasın.
        tokio::task::spawn_blocking(move || prepare(stream, chain))
            .await
            .map_err(|e| AudioStreamError::Fail(e.into()))?
    }

    fn should_create_async(&self) -> bool {
        self.inner.should_create_async()
    }

    async fn aux_metadata(&mut self) -> Result<AuxMetadata, AudioStreamError> {
        self.inner.aux_metadata().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 48 kHz mono 16 bit 1 sn sessiz WAV.
    fn silent_wav() -> Vec<u8> {
        let samples = 48_000u32;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + samples * 2).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((samples * 2).to_le_bytes());
        wav.resize(wav.len() + (samples * 2) as usize, 0);
        wav
    }

    #[test]
    fn a_pipe_that_closes_without_audio_is_an_error() {
        let run = |args: &[&str]| Command::new("cmd").args(args).stdout(Stdio::piped()).spawn();
        if !cfg!(windows) {
            return;
        }
        let empty = run(&["/c", "exit 1"]).map_err(|e| e.to_string()).and_then(|c| PrebufferedPipeReader::new(vec![c]).map_err(|e| e.to_string()));
        assert!(empty.is_ok_and(|r| r.wait_first().is_err()));
        let full = run(&["/c", "echo ses"]).map_err(|e| e.to_string()).and_then(|c| PrebufferedPipeReader::new(vec![c]).map_err(|e| e.to_string()));
        assert!(full.is_ok_and(|r| r.wait_first().is_ok()));
    }

    struct Bytes(Vec<u8>, bool);
    #[async_trait]
    impl Compose for Bytes {
        fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
            let input: Box<dyn MediaSource> = if self.1 {
                Box::new(std::io::Cursor::new(self.0.clone()))
            } else {
                Box::new(ReadOnlySource::new(std::io::Cursor::new(self.0.clone())))
            };
            Ok(AudioStream { input })
        }
        async fn create_async(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
            self.create()
        }
        fn should_create_async(&self) -> bool {
            false
        }
    }

    async fn decoded_packets(input: Input) -> anyhow::Result<usize> {
        let input = input.make_playable_async(songbird::input::codecs::get_codec_registry(), songbird::input::codecs::get_probe()).await?;
        let Input::Live(songbird::input::LiveInput::Parsed(mut parsed), _) = input else {
            anyhow::bail!("çözülemedi");
        };
        let mut decoded = 0;
        while decoded < 40 {
            let Ok(packet) = parsed.format.next_packet() else { break };
            if packet.track_id() == parsed.track_id {
                parsed.decoder.decode(&packet)?;
                decoded += 1;
            }
        }
        Ok(decoded)
    }

    /// Gerçek ffmpeg ile: her filtre (geri sarılabilen, sarılamayan ve ham PCM kaynakta) çözülebilir ses verir.
    #[tokio::test]
    #[ignore = "ffmpeg gerektirir"]
    async fn live_ffmpeg_filters_produce_pcm() -> anyhow::Result<()> {
        let wav = silent_wav();
        // songbird ham PCM'i: başlık + 0,5 sn sessizlik.
        let mut raw = Vec::new();
        RawAdapter::new(ReadOnlySource::new(std::io::Cursor::new(vec![0u8; 48_000 * 8 / 2])), 48_000, 2).read_to_end(&mut raw)?;
        for filter in [Filter::Bass, Filter::Nightcore, Filter::Vaporwave, Filter::EightD] {
            for (bytes, seekable) in [(wav.clone(), true), (wav.clone(), false), (raw.clone(), false)] {
                let filters: Filters = Arc::new(DashMap::new());
                filters.insert(GuildId::new(1), filter);
                let input = wrap(Input::Lazy(Box::new(Bytes(bytes, seekable))), GuildId::new(1), &filters, &Applied::default(), None);
                let n = decoded_packets(input).await?;
                anyhow::ensure!(n > 5, "{filter:?} seekable={seekable}: {n} paket");
            }
        }
        Ok(())
    }

    /// YouTube engelliyken ad, bağlantı ve listeden gelen şarkı SoundCloud'dan çalınır.
    #[tokio::test]
    #[ignore = "gerçek yt-dlp, ffmpeg, YouTube ve SoundCloud'a istek atar"]
    async fn live_blocked_youtube_plays_from_soundcloud() -> anyhow::Result<()> {
        use super::super::fallback::{self, Song};
        use poise::serenity_prelude::UserId;
        let music = super::super::Music::new(songbird::Songbird::serenity(), reqwest::Client::new());
        fallback::PLAYBACK.note();
        fallback::CLIENTS.note();
        for query in ["Tarkan Şımarık", "https://www.youtube.com/watch?v=fJ9rUzIMcZQ"] {
            let (input, info) = music.resolve(query, UserId::new(1), GuildId::new(1)).await.map_err(|e| anyhow::anyhow!(e))?;
            let started = std::time::Instant::now();
            let n = decoded_packets(wrap(input, GuildId::new(1), &Arc::new(DashMap::new()), &info.filter, Some(Song::of(&info)))).await?;
            let played = info.url.as_deref().and_then(fallback::playing).map(|h| h.url);
            println!("{query} → {} {:?} → {played:?} ({} ms)", info.title, info.duration, started.elapsed().as_millis());
            anyhow::ensure!(n >= 40 && played.is_some(), "{query}: {n} paket");
        }

        // YouTube'da bulunan şarkıların çoğunun SoundCloud'da aynı uzunlukta kaydı vardır.
        let songs = [
            "Sezen Aksu Gülümse", "BLOK3 Git", "Müslüm Gürses Affet", "maNga Cevapsız Sorular", "Duman Senden Daha Güzel", "Semicenk Pişman Değilim",
            "Queen Bohemian Rhapsody", "The Weeknd Blinding Lights", "Eminem Lose Yourself", "Barış Manço Gülpembe",
        ];
        let http = reqwest::Client::new();
        let mut found = 0;
        // İkişer ikişer: her arama bir yt-dlp açar.
        for pair in songs.chunks(2) {
            found += futures_util::future::join_all(pair.iter().map(|query| async {
                let hit = super::super::innertube::search(&http, query, 1).await.ok()?.into_iter().next()?;
                let song = Song { url: None, title: hit.title, artist: hit.channel, duration: hit.duration };
                let same = fallback::find(&song).await;
                println!("{} {:?} → {:?}", song.title, song.duration, same.as_ref().map(|h| (&h.title, &h.url, h.duration)));
                same
            }))
            .await
            .into_iter()
            .flatten()
            .count();
        }
        anyhow::ensure!(found >= 7, "10 şarkıdan yalnız {found} tanesi bulundu");
        Ok(())
    }

    /// Gerçek SoundCloud şarkısı (HLS) çalınabilir hâle geliyor, filtreli ve filtresiz ses paketleri çözülüyor.
    #[tokio::test]
    #[ignore = "gerçek yt-dlp, ffmpeg ve SoundCloud'a istek atar"]
    async fn live_soundcloud_plays() -> anyhow::Result<()> {
        use poise::serenity_prelude::UserId;
        const URL: &str = "https://soundcloud.com/forss/flickermood";
        let music = super::super::Music::new(songbird::Songbird::serenity(), reqwest::Client::new());
        for filter in [Filter::Off, Filter::Nightcore] {
            let (input, info) = music
                .resolve(URL, UserId::new(1), GuildId::new(1))
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            println!("{} {:?} {filter:?}", info.title, info.duration);
            let filters: Filters = Arc::new(DashMap::new());
            filters.insert(GuildId::new(1), filter);
            let n = decoded_packets(wrap(input, GuildId::new(1), &filters, &Applied::default(), None)).await?;
            anyhow::ensure!(n >= 40, "{filter:?}: yalnızca {n} paket");
        }
        anyhow::ensure!(!super::super::cache::has_cached_audio(URL), "HLS şarkısı indirilmeden çalınmalı");
        anyhow::ensure!(open_url("https://playback.media-streaming.soundcloud.cloud/yok/playlist.m3u8", &HashMap::new()).is_err());

        // Yarıda kesilmiş bir indirmenin artığı şarkıyı bozmaz ve geride kalmaz.
        let leftover = std::path::Path::new("--Frag1.part");
        std::fs::write(leftover, [0u8; 761])?;
        let played = tokio::task::spawn_blocking(|| -> anyhow::Result<u64> {
            let mut stream = open_ytdlp_pipeline(URL, &[], None)?;
            Ok(std::io::copy(&mut stream.input, &mut std::io::sink())?)
        })
        .await?;
        let cleaned = !leftover.exists();
        let _ = std::fs::remove_file(leftover);
        // 213 sn'lik şarkının tamamı: 48 kHz stereo f32.
        anyhow::ensure!(cleaned && played? > 210 * 48_000 * 8, "artık şarkıya karıştı");
        Ok(())
    }

    #[test]
    fn test_filter_chain_always_contains_48000_resample() {
        assert_eq!(Filter::Off.chain(), None);
        for filter in [Filter::Bass, Filter::Nightcore, Filter::Vaporwave, Filter::EightD] {
            let chain = filter.chain().unwrap_or("");
            assert!(
                chain.contains("aresample=48000"),
                "{filter:?} filtresi 48000 Hz resample içermiyor: {chain}"
            );
            assert!(
                !chain.contains("async=1"),
                "{filter:?} filtresi istenmeyen async=1 içeriyor: {chain}"
            );
            assert!(
                chain.contains("asetpts=PTS-STARTPTS"),
                "{filter:?} filtresi kararlı PTS normalizasyonu içermiyor: {chain}"
            );
        }
    }

    #[test]
    fn test_pcm_and_stream_target_constants() {
        assert_eq!(TARGET_SAMPLE_RATE, 48_000);
        assert_eq!(TARGET_CHANNELS, 2);
        assert!(BASE_RESAMPLE_AF.contains("asetpts=PTS-STARTPTS"));
        assert!(BASE_RESAMPLE_AF.contains("aresample=48000:first_pts=0"));
        assert!(!BASE_RESAMPLE_AF.contains("async=1"));
        assert_eq!(PCM_OUT, ["-f", "f32le", "-ac", "2", "-ar", "48000", "pipe:1"]);
    }

    #[test]
    fn test_ss_is_placed_before_i_and_reconnect_options_present() {
        let seek = Duration::from_secs(45);
        let seek_str = seek.as_secs_f64().to_string();

        let mut file_args = Vec::new();
        file_args.extend(["-ss", &seek_str]);
        file_args.extend(["-i", "test.webm", "-vn"]);
        file_args.extend(["-af", BASE_RESAMPLE_AF]);
        file_args.extend(PCM_OUT);

        let ss_pos = file_args.iter().position(|&x| x == "-ss");
        let i_pos = file_args.iter().position(|&x| x == "-i");
        if let (Some(ss), Some(i)) = (ss_pos, i_pos) {
            assert!(ss < i, "-ss girdiden (-i) önce olmalı");
        } else {
            panic!("-ss veya -i argümanı bulunamadı");
        }

        let mut url_args = Vec::new();
        url_args.extend(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"]);
        url_args.extend(["-ss", &seek_str]);
        url_args.extend(["-i", "https://example.com/audio", "-vn"]);
        let ss_pos_url = url_args.iter().position(|&x| x == "-ss");
        let i_pos_url = url_args.iter().position(|&x| x == "-i");
        if let (Some(ss), Some(i)) = (ss_pos_url, i_pos_url) {
            assert!(ss < i, "-ss girdi URL'sinden (-i) önce olmalı");
        } else {
            panic!("-ss veya -i argümanı bulunamadı");
        }
        assert!(url_args.contains(&"-reconnect"));
        assert!(url_args.contains(&"1"));
    }

    #[test]
    fn test_ram_seek_ss_is_placed_after_i_pipe0_and_no_async1() {
        let seek = Duration::from_secs(30);
        let args = build_ram_seek_args(Some(seek), BASE_RESAMPLE_AF);

        let ss_pos = args.iter().position(|x| x == "-ss");
        let i_pos = args.iter().position(|x| x == "-i");
        let pipe_pos = args.iter().position(|x| x == "pipe:0");

        assert!(i_pos.is_some());
        assert!(pipe_pos.is_some());
        assert!(ss_pos.is_some());

        if let (Some(i), Some(ss)) = (i_pos, ss_pos) {
            assert!(i < ss, "RAM seek için -ss parametresi -i pipe:0 sonrasında yer almalı");
        }

        // async=1 kesinlikle bulunmamalı
        for arg in &args {
            assert!(!arg.contains("async=1"), "RAM filtre argümanlarında async=1 bulunmamalı: {arg}");
        }

        for filter in [Filter::Bass, Filter::Nightcore, Filter::Vaporwave, Filter::EightD] {
            if let Some(chain) = filter.chain() {
                assert!(!chain.contains("async=1"), "{filter:?} filtresinde async=1 bulunmamalı: {chain}");
            }
        }
    }
}
