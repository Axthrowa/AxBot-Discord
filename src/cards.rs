//! Resim olarak çizilen kartlar: karşılama kartı, rütbe (seviye) kartı ve doğrulama captcha'sı.
//!
//! Çizim CPU işidir; çağıran taraf `spawn_blocking` ile ayrı iş parçacığında çalıştırır.
//! Yardımcılar şarkı kartıyla (`music::render`) ortaktır.

use std::io::Cursor;
use std::time::Duration;

use ab_glyph::PxScale;
use anyhow::Context as _;
use image::imageops::{self, FilterType};
use image::{Rgba, RgbaImage};
use imageproc::drawing::{draw_line_segment_mut, draw_text_mut, text_size};
use serde::{Deserialize, Serialize};

use crate::music::render::{
    blend, crop_square, fill_circle, fill_circle_alpha, fill_round_rect, fit, gradient_bar, lighten, rgba, stroke_round_rect, BOLD,
    REGULAR, SEMI,
};
use crate::rand_util;
use crate::settings::PluginConfig;

/// Eş zamanlı çoklu kart render isteklerinin threadpool'u boğmasını engelleyen semafor (2–4 paralel işlem).
pub static RENDER_SEMAPHORE: std::sync::LazyLock<tokio::sync::Semaphore> = std::sync::LazyLock::new(|| {
    let permits = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
    tokio::sync::Semaphore::new(permits)
});

const WELCOME_W: u32 = 1000;
const WELCOME_H: u32 = 400;
const RANK_W: u32 = 1000;
const RANK_H: u32 = 280;
const CAPTCHA_W: u32 = 420;
const CAPTCHA_H: u32 = 150;
/// İndirilen resimlerin en fazla boyutu ve bekleme süresi.
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(6);

/// Kartlarda seçilebilen yazı tipleri: (anahtar, görünen ad).
pub const FONTS: &[(&str, &str)] = &[
    ("noto", "Noto Sans (varsayılan)"),
    ("poppins", "Poppins"),
    ("ptserif", "PT Serif"),
    ("pacifico", "Pacifico (el yazısı)"),
];

pub struct FontSet {
    pub bold: &'static ab_glyph::FontRef<'static>,
    pub semi: &'static ab_glyph::FontRef<'static>,
    pub regular: &'static ab_glyph::FontRef<'static>,
}

/// Anahtarın yazı tipi ailesi; bilinmeyen anahtarda varsayılan. Tek kalınlığı olan ailelerde aynı dosya kullanılır.
pub fn font_set(key: &str) -> Option<FontSet> {
    use crate::music::render as r;
    let (bold, semi, regular) = match key {
        "poppins" => (&r::POPPINS_BOLD, &r::POPPINS_SEMI, &r::POPPINS_REGULAR),
        "ptserif" => (&r::PTSERIF_BOLD, &r::PTSERIF_BOLD, &r::PTSERIF_REGULAR),
        "pacifico" => (&r::PACIFICO, &r::PACIFICO, &r::PACIFICO),
        _ => (&BOLD, &SEMI, &REGULAR),
    };
    Some(FontSet { bold: bold.as_ref()?, semi: semi.as_ref()?, regular: regular.as_ref()? })
}

pub const DEFAULT_TITLE: &str = "{isim} sunucuya katıldı";
pub const DEFAULT_SUBTITLE: &str = "{üye}. üye";
/// Karıştırılabilen karakterler (0/O, 1/I/L) çıkarılmış captcha alfabesi.
const CAPTCHA_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
pub const CAPTCHA_LEN: usize = 5;

/// Karşılama eklentisinin ek ayarları (kanal, mesaj ve otorol `guild_settings` tablosundadır).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WelcomeSettings {
    /// Karşılama mesajına resimli kart eklenir (temalı GIF'in yerine).
    pub card: bool,
    pub card_title: Option<String>,
    pub card_subtitle: Option<String>,
    /// `#RRGGBB`
    pub text_color: String,
    pub bg_color: String,
    /// Arka plan resminin üstündeki rengin opaklığı (0-100).
    pub overlay: u8,
    pub background_url: Option<String>,
    /// Yeni üyeye özelden mesaj gönderilir.
    pub dm: bool,
    pub dm_message: Option<String>,
    /// Otomatik role ek olarak verilecek roller.
    pub extra_roles: Vec<u64>,
    /// Doğrulamada işlem sorusu yerine resimli kod (captcha) sorulur.
    pub captcha: bool,
    /// Doğrulama web sayfasında yapılır; aynı tarayıcı / IP ile gelen alt hesaplar yetkililere bildirilir.
    pub web_verify: bool,
    /// Kartın yazı tipi (`FONTS` anahtarı).
    pub font: String,
    /// Otomatik rol ve ek roller katılımdan bu kadar dakika sonra verilir (0 = hemen).
    pub role_delay_mins: u32,
    /// Hazır karşılama / veda mesajlarının temaları (`greetings::THEMES` anahtarları; boşsa hepsi karışık).
    pub themes: Vec<String>,
}

impl Default for WelcomeSettings {
    fn default() -> Self {
        Self {
            card: false,
            card_title: None,
            card_subtitle: None,
            text_color: "#FFFFFF".to_owned(),
            bg_color: "#23272A".to_owned(),
            overlay: 60,
            background_url: None,
            dm: false,
            dm_message: None,
            extra_roles: Vec::new(),
            captcha: false,
            web_verify: false,
            font: "noto".to_owned(),
            role_delay_mins: 0,
            themes: Vec::new(),
        }
    }
}

impl PluginConfig for WelcomeSettings {
    const KEY: &'static str = "welcome";
}

impl WelcomeSettings {
    pub fn title(&self) -> &str {
        self.card_title.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(DEFAULT_TITLE)
    }

    pub fn subtitle(&self) -> &str {
        self.card_subtitle.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(DEFAULT_SUBTITLE)
    }
}

/// `#RRGGBB` ya da `RRGGBB`.
pub fn parse_hex(raw: &str) -> Option<[u8; 3]> {
    let hex = raw.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

/// Kart başlığı / alt yazısı şablonu: etiket yerine görünen ad kullanılır (resimde etiket olmaz).
pub fn card_text(template: &str, name: &str, guild: &str, members: u64) -> String {
    template
        .replace("{kullanıcı}", name)
        .replace("{kullanici}", name)
        .replace("{isim}", name)
        .replace("{sunucu}", guild)
        .replace("{üye}", &members.to_string())
        .replace("{uye}", &members.to_string())
}

const BADGE: u32 = 256;

/// Rozet şeklinin köşeleri (birim çember içinde, merkez 0,0; y aşağı).
fn badge_outline(shape: &str) -> Vec<(f32, f32)> {
    use std::f32::consts::PI;
    // `star`: çift köşeler dış, tek köşeler iç yarıçapta.
    let ring = |n: usize, start: f32, star: bool| {
        (0..n)
            .map(|i| {
                let a = start + i as f32 * 2.0 * PI / n as f32;
                let r = if star && i % 2 == 1 { 0.55 } else { 0.95 };
                (a.cos() * r, a.sin() * r)
            })
            .collect::<Vec<_>>()
    };
    match shape {
        "altigen" => ring(6, -PI / 2.0, false),
        "yildiz" => ring(10, -PI / 2.0, true),
        "kalkan" => vec![(-0.85, -0.9), (0.85, -0.9), (0.85, -0.1), (0.55, 0.5), (0.0, 0.98), (-0.55, 0.5), (-0.85, -0.1)],
        _ => ring(64, 0.0, false),
    }
}

/// Nokta çokgenin içinde mi (ışın yöntemi).
fn inside(points: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut hit = false;
    let mut j = points.len() - 1;
    for i in 0..points.len() {
        let ((xi, yi), (xj, yj)) = (points[i], points[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            hit = !hit;
        }
        j = i;
    }
    hit
}

/// Başarım rozeti (şeffaf zeminli PNG, 256x256): şekil, renk geçişi, ortada en fazla 3 karakter.
/// `picture` verilirse şeklin içi resimle doldurulur (yazı yok), çerçeve rengi kalır.
pub fn render_badge(shape: &str, colour: [u8; 3], label: &str, picture: Option<&RgbaImage>) -> anyhow::Result<Vec<u8>> {
    let img = badge_image(shape, colour, label, picture)?;
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png).context("rozet kodlanamadı")?;
    Ok(out.into_inner())
}

/// Rozet resmi (`BADGE` x `BADGE`, saydam arka plan).
fn badge_image(shape: &str, colour: [u8; 3], label: &str, picture: Option<&RgbaImage>) -> anyhow::Result<RgbaImage> {
    let Some(fonts) = font_set("noto") else {
        anyhow::bail!("yazı tipleri yüklenemedi");
    };
    // 2 kat büyük çizip küçültülür: kenarlar yumuşak olsun.
    let size = BADGE * 2;
    let half = size as f32 / 2.0;
    let outer = badge_outline(shape);
    let inner: Vec<(f32, f32)> = outer.iter().map(|(x, y)| (x * 0.86, y * 0.86)).collect();
    let light = lighten(colour, 0.35);
    let dark = colour.map(|c| (f32::from(c) * 0.6) as u8);
    let fitted = picture.map(|p| cover_fit(p, size, size));
    let img = RgbaImage::from_fn(size, size, |px, py| {
        let (x, y) = ((px as f32 - half) / half, (py as f32 - half) / half);
        if !inside(&outer, x, y) {
            return Rgba([0, 0, 0, 0]);
        }
        if !inside(&inner, x, y) {
            // Çerçeve: kademe rengi, üstten alta açıktan koyuya.
            let t = ((y + 1.0) / 2.0).clamp(0.0, 1.0);
            let c = [0, 1, 2].map(|i| (f32::from(light[i]) + (f32::from(dark[i]) - f32::from(light[i])) * t) as u8);
            return Rgba([c[0], c[1], c[2], 255]);
        }
        if let Some(fitted) = &fitted {
            let mut p = *fitted.get_pixel(px, py);
            // Saydam resimde arkası rozet rengi.
            let a = f32::from(p.0[3]) / 255.0;
            p.0 = [0, 1, 2, 3].map(|i| if i == 3 { 255 } else { (f32::from(p.0[i]) * a + f32::from(dark[i]) * (1.0 - a)) as u8 });
            return p;
        }
        // Yukarıdan aşağı açıktan koyuya.
        let t = ((y + 1.0) / 2.0).clamp(0.0, 1.0);
        let c = [0, 1, 2].map(|i| (f32::from(light[i]) + (f32::from(colour[i]) - f32::from(light[i])) * t) as u8);
        Rgba([c[0], c[1], c[2], 255])
    });
    let mut img = imageops::resize(&img, BADGE, BADGE, FilterType::Triangle);
    let text = crate::games::arcade::tr_upper(&label.chars().filter(|c| !c.is_whitespace()).take(3).collect::<String>());
    if !text.is_empty() && picture.is_none() {
        let scale = PxScale::from(match text.chars().count() { 1 => 120.0, 2 => 96.0, _ => 72.0 });
        let (w, h) = text_size(scale, fonts.bold, &text);
        let (x, y) = ((BADGE as i32 - w as i32) / 2, (BADGE as i32 - h as i32) / 2 - 6);
        draw_text_mut(&mut img, Rgba([0, 0, 0, 90]), x + 3, y + 4, scale, fonts.bold, &text);
        draw_text_mut(&mut img, Rgba([255, 255, 255, 255]), x, y, scale, fonts.bold, &text);
    }
    Ok(img)
}

/// Başarım kazanma kartı.
pub struct AchievementCard {
    /// Rozet: şekil, renk, yazı.
    pub badge: (String, [u8; 3], String),
    /// Rozetin içindeki özel resim.
    pub picture: Option<RgbaImage>,
    /// "GG Ali" gibi üst satır.
    pub who: String,
    /// Başarım (kademe) adı.
    pub title: String,
    /// Koşul ("1.000 gönderilen mesaj").
    pub detail: String,
    /// Nadirlik adı ve rengi.
    pub rarity: (String, [u8; 3]),
    /// "Üyelerin %4'ü"
    pub share: String,
}

const ACH_W: u32 = 1000;
const ACH_H: u32 = 260;

/// Başarım kazanma kartı (JPEG): solda rozet, sağda başlık, koşul ve nadirlik.
pub fn render_achievement(card: &AchievementCard) -> anyhow::Result<Vec<u8>> {
    let Some(FontSet { bold, semi, regular }) = font_set("noto") else {
        anyhow::bail!("yazı tipleri yüklenemedi");
    };
    let (shape, colour, label) = &card.badge;
    let cy = ACH_H as i32 / 2;
    let mut img = glow_background(ACH_W, ACH_H, *colour, 130.0, cy as f32);
    glass_panel(&mut img, 16, 16, ACH_W - 32, ACH_H - 32, false);
    fill_circle_alpha(&mut img, 130, cy, 100, *colour, 0.16);
    let badge = imageops::resize(&badge_image(shape, *colour, label, card.picture.as_ref())?, 176, 176, FilterType::Triangle);
    imageops::overlay(&mut img, &badge, 42, i64::from(cy) - 88);

    let (x, right) = (252, ACH_W as i32 - 48);
    let max = (right - x) as u32;
    let grey = Rgba([168, 174, 188, 255]);
    draw_text_mut(&mut img, rgba(lighten(*colour, 0.4)), x, 40, PxScale::from(22.0), semi, &fit(&format!("BAŞARIM KAZANILDI · {}", card.who), semi, 22.0, max));
    draw_text_mut(&mut img, Rgba([255, 255, 255, 255]), x, 72, PxScale::from(44.0), bold, &fit(&card.title, bold, 44.0, max));
    draw_text_mut(&mut img, grey, x, 130, PxScale::from(24.0), regular, &fit(&card.detail, regular, 24.0, max));

    // Nadirlik hapı + oran.
    let (name, tone) = &card.rarity;
    let scale = PxScale::from(22.0);
    let (w, _) = text_size(scale, semi, name);
    let (pw, ph) = (w + 36, 40);
    fill_round_rect(&mut img, x as u32, 176, pw, ph, ph / 2, *tone, 0.22);
    stroke_round_rect(&mut img, x as u32, 176, pw, ph, ph / 2, *tone, 0.7);
    draw_text_mut(&mut img, rgba(lighten(*tone, 0.35)), x + 18, 183, scale, semi, name);
    draw_text_mut(&mut img, grey, x + pw as i32 + 16, 184, PxScale::from(20.0), regular, &card.share);
    encode_jpeg(img)
}

/// Sıralama afişi: resmi 1200x300'e kırparak sığdırır (JPEG).
pub fn render_banner(img: &RgbaImage) -> anyhow::Result<Vec<u8>> {
    let fitted = image::DynamicImage::ImageRgba8(img.clone()).resize_to_fill(1200, 300, image::imageops::FilterType::Triangle);
    encode_jpeg(fitted.to_rgba8())
}

fn encode_jpeg(img: RgbaImage) -> anyhow::Result<Vec<u8>> {
    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82)
        .encode_image(&rgb)
        .context("kart kodlanamadı")?;
    Ok(out.into_inner())
}

/// Resmi hedef boyutu tamamen dolduracak şekilde ölçekleyip ortadan kırpar.
fn cover_fit(src: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    let (sw, sh) = src.dimensions();
    if sw == 0 || sh == 0 {
        return RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
    }
    let scale = (w as f32 / sw as f32).max(h as f32 / sh as f32);
    let (rw, rh) = (((sw as f32 * scale).ceil() as u32).max(w), ((sh as f32 * scale).ceil() as u32).max(h));
    let resized = imageops::resize(src, rw, rh, FilterType::Triangle);
    imageops::crop_imm(&resized, (rw - w) / 2, (rh - h) / 2, w, h).to_image()
}

/// Yuvarlak avatar (çevresinde halka). Avatar yoksa düz renkli daire.
fn draw_avatar(img: &mut RgbaImage, avatar: Option<&RgbaImage>, cx: i32, cy: i32, radius: i32, ring: [u8; 3]) {
    fill_circle(img, cx, cy, radius + 6, ring);
    let Some(avatar) = avatar else {
        fill_circle(img, cx, cy, radius, [88, 101, 242]);
        return;
    };
    let side = (radius * 2) as u32;
    let small = imageops::resize(&crop_square(avatar), side, side, FilterType::Triangle);
    for (dx, dy, p) in small.enumerate_pixels() {
        let (fx, fy) = (dx as f32 + 0.5 - radius as f32, dy as f32 + 0.5 - radius as f32);
        let cov = (radius as f32 - (fx * fx + fy * fy).sqrt() + 0.5).clamp(0.0, 1.0);
        let (px, py) = (cx - radius + dx as i32, cy - radius + dy as i32);
        if cov > 0.0 && px >= 0 && py >= 0 && (px as u32) < img.width() && (py as u32) < img.height() {
            blend(img.get_pixel_mut(px as u32, py as u32), [p.0[0], p.0[1], p.0[2]], cov * f32::from(p.0[3]) / 255.0);
        }
    }
}

pub struct WelcomeCard {
    pub title: String,
    pub subtitle: String,
    pub text: [u8; 3],
    pub background: [u8; 3],
    /// 0-100
    pub overlay: u8,
    /// `FONTS` anahtarı.
    pub font: String,
}

/// Karşılama kartını JPEG olarak çizer.
pub fn render_welcome(card: &WelcomeCard, avatar: Option<&RgbaImage>, backdrop: Option<&RgbaImage>) -> anyhow::Result<Vec<u8>> {
    let Some(FontSet { bold, regular, .. }) = font_set(&card.font) else {
        anyhow::bail!("yazı tipleri yüklenemedi");
    };
    let mut img = match backdrop {
        Some(backdrop) => {
            let mut img = cover_fit(backdrop, WELCOME_W, WELCOME_H);
            let alpha = f32::from(card.overlay.min(100)) / 100.0;
            for px in img.pixels_mut() {
                blend(px, card.background, alpha);
                px.0[3] = 255;
            }
            img
        }
        None => RgbaImage::from_pixel(WELCOME_W, WELCOME_H, rgba(card.background)),
    };

    let center = WELCOME_W as i32 / 2;
    draw_avatar(&mut img, avatar, center, 130, 90, card.text);

    let max_w = WELCOME_W - 80;
    let title = fit(&card.title, bold, 50.0, max_w);
    let (tw, _) = text_size(PxScale::from(50.0), bold, &title);
    draw_text_mut(&mut img, rgba(card.text), center - tw as i32 / 2, 248, PxScale::from(50.0), bold, &title);

    let subtitle = fit(&card.subtitle, regular, 32.0, max_w);
    let (sw, _) = text_size(PxScale::from(32.0), regular, &subtitle);
    // Alt yazı biraz soluk: metin rengi arka plana %25 karıştırılır.
    let mut soft = rgba(card.text);
    blend(&mut soft, card.background, 0.25);
    draw_text_mut(&mut img, soft, center - sw as i32 / 2, 316, PxScale::from(32.0), regular, &subtitle);
    encode_jpeg(img)
}

pub struct RankCard {
    pub name: String,
    pub level: u32,
    /// 1'den başlayan sıra; hiç XP'si yoksa `None`.
    pub rank: Option<u64>,
    pub current: u64,
    pub needed: u64,
    pub total: u64,
    pub accent: [u8; 3],
    /// `FONTS` anahtarı.
    pub font: String,
}

/// Kartların ortak zemini: koyu zemin, `(gx, gy)` çevresinde vurgu renginde yumuşak ışık.
fn glow_background(w: u32, h: u32, accent: [u8; 3], gx: f32, gy: f32) -> RgbaImage {
    const BASE: [f32; 3] = [13.0, 14.0, 19.0];
    RgbaImage::from_fn(w, h, |x, y| {
        let dx = (x as f32 - gx) / w as f32;
        let dy = (y as f32 - gy) / h as f32 * 0.45;
        let near = (1.0 - (dx * dx + dy * dy).sqrt() * 1.5).clamp(0.0, 1.0);
        // Sağa doğru hafif ikinci ton: düz siyah yerine derinlik.
        let far = (x as f32 / w as f32) * 0.06;
        let g = near * near * 0.5 + far;
        let c = [0, 1, 2].map(|i| (BASE[i] + (f32::from(accent[i]) - BASE[i]) * g).round() as u8);
        Rgba([c[0], c[1], c[2], 255])
    })
}

/// Kişisel arka plan resmi: kartı doldurur ve yazılar okunsun diye koyulaştırılır.
fn photo_background(backdrop: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    let mut img = cover_fit(backdrop, w, h);
    for px in img.pixels_mut() {
        blend(px, [10, 11, 15], 0.45);
        px.0[3] = 255;
    }
    img
}

/// Cam görünümlü panel: yarı saydam dolgu + ince açık kenar.
fn glass_panel(img: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, photo: bool) {
    if photo {
        fill_round_rect(img, x, y, w, h, 28, [16, 17, 22], 0.62);
    }
    fill_round_rect(img, x, y, w, h, 28, [255, 255, 255], 0.045);
    stroke_round_rect(img, x, y, w, h, 28, [255, 255, 255], 0.12);
}

/// Sağa yaslı hap etiket ("SIRA #1"); sol kenarının x'ini döndürür.
fn pill(img: &mut RgbaImage, right: i32, y: i32, label: &str, value: &str, accent: [u8; 3], fonts: &FontSet) -> i32 {
    let (lw, _) = text_size(PxScale::from(20.0), fonts.semi, label);
    let (vw, _) = text_size(PxScale::from(30.0), fonts.bold, value);
    let (h, pad, gap) = (50i32, 20i32, 10i32);
    let w = pad + lw as i32 + gap + vw as i32 + pad;
    let x = right - w;
    fill_round_rect(img, x as u32, y as u32, w as u32, h as u32, h as u32 / 2, accent, 0.16);
    stroke_round_rect(img, x as u32, y as u32, w as u32, h as u32, h as u32 / 2, accent, 0.45);
    draw_text_mut(img, rgba(lighten(accent, 0.35)), x + pad, y + 15, PxScale::from(20.0), fonts.semi, label);
    draw_text_mut(img, Rgba([255, 255, 255, 255]), x + pad + lw as i32 + gap, y + 8, PxScale::from(30.0), fonts.bold, value);
    x
}

/// Rütbe kartını JPEG olarak çizer.
pub fn render_rank(card: &RankCard, avatar: Option<&RgbaImage>, backdrop: Option<&RgbaImage>) -> anyhow::Result<Vec<u8>> {
    let Some(fonts) = font_set(&card.font) else {
        anyhow::bail!("yazı tipleri yüklenemedi");
    };
    let FontSet { bold, semi, regular } = fonts;
    let white = Rgba([255, 255, 255, 255]);
    let grey = Rgba([168, 174, 188, 255]);
    let accent = card.accent;
    let cy = RANK_H as i32 / 2;
    let mut img = match backdrop {
        Some(backdrop) => photo_background(backdrop, RANK_W, RANK_H),
        None => glow_background(RANK_W, RANK_H, accent, 140.0, cy as f32),
    };
    glass_panel(&mut img, 16, 16, RANK_W - 32, RANK_H - 32, backdrop.is_some());

    // Avatar: vurgu renginde hale + halka.
    fill_circle_alpha(&mut img, 140, cy, 110, accent, 0.14);
    fill_circle_alpha(&mut img, 140, cy, 99, accent, 0.18);
    draw_avatar(&mut img, avatar, 140, cy, 86, accent);

    let text_x = 264;
    let right = RANK_W as i32 - 48;
    // Sağ üst: SEVİYE ve SIRA etiketleri.
    let level_x = pill(&mut img, right, 40, "SEVİYE", &card.level.to_string(), accent, &fonts);
    let rank = card.rank.map_or_else(|| "—".to_owned(), |r| format!("#{r}"));
    let rank_x = pill(&mut img, level_x - 12, 40, "SIRA", &rank, accent, &fonts);

    // İsim (etiketlere taşmadan) ve toplam XP.
    let name_w = (rank_x - text_x - 20).max(120) as u32;
    let name = fit(&card.name, bold, 44.0, name_w);
    draw_text_mut(&mut img, white, text_x, 44, PxScale::from(44.0), bold, &name);
    let total = format!("Toplam {} XP", compact(card.total));
    draw_text_mut(&mut img, grey, text_x, 100, PxScale::from(24.0), regular, &total);

    // İlerleme: üstte "İLERLEME" ve "x / y XP · %z", altta geçişli çubuk.
    let ratio = if card.needed == 0 { 0.0 } else { (card.current as f32 / card.needed as f32).clamp(0.0, 1.0) };
    let (bar_x, bar_y, bar_h) = (text_x, 190, 32);
    let bar_w = right - bar_x;
    draw_text_mut(&mut img, rgba(lighten(accent, 0.35)), text_x, 152, PxScale::from(20.0), semi, "İLERLEME");
    let xp = format!("{} / {} XP  ·  %{}", compact(card.current), compact(card.needed), (ratio * 100.0).round() as u32);
    let (xw, _) = text_size(PxScale::from(24.0), semi, &xp);
    draw_text_mut(&mut img, white, right - xw as i32, 149, PxScale::from(24.0), semi, &xp);
    fill_round_rect(&mut img, bar_x as u32, bar_y as u32, bar_w as u32, bar_h as u32, bar_h as u32 / 2, [255, 255, 255], 0.08);
    let filled = ((bar_w as f32 * ratio) as i32).max(if card.current > 0 { bar_h } else { 0 });
    if filled > 0 {
        gradient_bar(&mut img, bar_x, bar_y, filled.min(bar_w), bar_h, accent, lighten(accent, 0.4));
    }
    encode_jpeg(img)
}

pub struct LevelUpCard {
    pub name: String,
    pub old: u32,
    pub new: u32,
    /// Kazanılan rol(ler)in adı.
    pub role: Option<String>,
    pub current: u64,
    pub needed: u64,
    pub accent: [u8; 3],
    pub font: String,
}

/// Seviye atlama kartı (JPEG): avatar, "eski → yeni" seviye, kazanılan rol, sonraki seviyeye ilerleme.
pub fn render_levelup(card: &LevelUpCard, avatar: Option<&RgbaImage>, backdrop: Option<&RgbaImage>) -> anyhow::Result<Vec<u8>> {
    let Some(fonts) = font_set(&card.font) else {
        anyhow::bail!("yazı tipleri yüklenemedi");
    };
    let FontSet { bold, semi, regular } = fonts;
    let white = Rgba([255, 255, 255, 255]);
    let grey = Rgba([168, 174, 188, 255]);
    let accent = card.accent;
    let cy = RANK_H as i32 / 2;
    let mut img = match backdrop {
        Some(backdrop) => photo_background(backdrop, RANK_W, RANK_H),
        None => glow_background(RANK_W, RANK_H, accent, 140.0, cy as f32),
    };
    glass_panel(&mut img, 16, 16, RANK_W - 32, RANK_H - 32, backdrop.is_some());
    fill_circle_alpha(&mut img, 140, cy, 110, accent, 0.14);
    draw_avatar(&mut img, avatar, 140, cy, 86, accent);

    let text_x = 264;
    let right = RANK_W as i32 - 48;
    draw_text_mut(&mut img, rgba(lighten(accent, 0.35)), text_x, 40, PxScale::from(22.0), semi, "SEVİYE ATLADI");
    let name = fit(&card.name, bold, 40.0, (right - text_x) as u32);
    draw_text_mut(&mut img, white, text_x, 70, PxScale::from(40.0), bold, &name);

    // "11 → 12": eski seviye soluk, yeni seviye büyük ve vurgu renginde.
    let old = card.old.to_string();
    let (ow, _) = text_size(PxScale::from(46.0), semi, &old);
    draw_text_mut(&mut img, grey, text_x, 124, PxScale::from(46.0), semi, &old);
    let arrow_x = text_x + ow as i32 + 18;
    draw_line_segment_mut(&mut img, (arrow_x as f32, 152.0), ((arrow_x + 40) as f32, 152.0), rgba(lighten(accent, 0.3)));
    draw_line_segment_mut(&mut img, ((arrow_x + 28) as f32, 140.0), ((arrow_x + 40) as f32, 152.0), rgba(lighten(accent, 0.3)));
    draw_line_segment_mut(&mut img, ((arrow_x + 28) as f32, 164.0), ((arrow_x + 40) as f32, 152.0), rgba(lighten(accent, 0.3)));
    draw_text_mut(&mut img, rgba(lighten(accent, 0.45)), arrow_x + 58, 116, PxScale::from(58.0), bold, &card.new.to_string());
    if let Some(role) = &card.role {
        let label = fit(&format!("Yeni rol: {role}"), regular, 24.0, (right - text_x - 260).max(120) as u32);
        let (lw, _) = text_size(PxScale::from(24.0), regular, &label);
        draw_text_mut(&mut img, white, right - lw as i32, 136, PxScale::from(24.0), regular, &label);
    }

    let ratio = if card.needed == 0 { 0.0 } else { (card.current as f32 / card.needed as f32).clamp(0.0, 1.0) };
    let (bar_x, bar_y, bar_h) = (text_x, 206, 24);
    let bar_w = right - bar_x;
    fill_round_rect(&mut img, bar_x as u32, bar_y as u32, bar_w as u32, bar_h as u32, bar_h as u32 / 2, [255, 255, 255], 0.08);
    let filled = ((bar_w as f32 * ratio) as i32).max(if card.current > 0 { bar_h } else { 0 });
    if filled > 0 {
        gradient_bar(&mut img, bar_x, bar_y, filled.min(bar_w), bar_h, accent, lighten(accent, 0.4));
    }
    let next = format!("Seviye {}: {} / {} XP", card.new + 1, compact(card.current), compact(card.needed));
    draw_text_mut(&mut img, grey, text_x, 238, PxScale::from(18.0), regular, &next);
    encode_jpeg(img)
}

pub struct ChartCard {
    pub title: String,
    pub subtitle: String,
    pub artists: Vec<(String, i64)>,
    pub tracks: Vec<(String, i64)>,
    pub accent: [u8; 3],
}

const CHART_W: u32 = 1000;
const CHART_H: u32 = 520;

/// Haftalık müzik grafiği: solda en çok dinlenen sanatçılar, sağda şarkılar (en fazla 5'er çubuk).
pub fn render_chart(card: &ChartCard) -> anyhow::Result<Vec<u8>> {
    let Some(FontSet { bold, semi, regular }) = font_set("noto") else {
        anyhow::bail!("yazı tipleri yüklenemedi");
    };
    let white = Rgba([255, 255, 255, 255]);
    let grey = Rgba([168, 174, 188, 255]);
    let accent = card.accent;
    let mut img = glow_background(CHART_W, CHART_H, accent, 120.0, 40.0);
    glass_panel(&mut img, 16, 16, CHART_W - 32, CHART_H - 32, false);
    draw_text_mut(&mut img, white, 48, 36, PxScale::from(40.0), bold, &fit(&card.title, bold, 40.0, CHART_W - 96));
    draw_text_mut(&mut img, grey, 48, 86, PxScale::from(24.0), regular, &fit(&card.subtitle, regular, 24.0, CHART_W - 96));

    let col_w = (CHART_W - 96 - 32) / 2;
    for (i, (label, rows)) in [("SANATÇILAR", &card.artists), ("ŞARKILAR", &card.tracks)].into_iter().enumerate() {
        let x = 48 + i as u32 * (col_w + 32);
        draw_text_mut(&mut img, rgba(lighten(accent, 0.3)), x as i32, 136, PxScale::from(22.0), semi, label);
        let max = rows.iter().map(|(_, n)| *n).max().unwrap_or(1).max(1);
        for (row, (name, count)) in rows.iter().take(5).enumerate() {
            let y = 176 + row as u32 * 62;
            fill_round_rect(&mut img, x, y, col_w, 50, 25, [255, 255, 255], 0.06);
            let filled = ((col_w as f32 * *count as f32 / max as f32) as u32).clamp(50, col_w);
            // İlk sıra tam renk, sonrakiler giderek soluk.
            let fade = 0.35 + 0.65 * (1.0 - row as f32 / 5.0);
            let mut from = [0u8; 3];
            for (c, (a, b)) in from.iter_mut().zip(accent.iter().zip([22u8, 23, 30])) {
                *c = (f32::from(*a) * fade + f32::from(b) * (1.0 - fade)).round() as u8;
            }
            gradient_bar(&mut img, x as i32, y as i32, filled as i32, 50, from, lighten(from, 0.25));
            let n = compact(*count as u64);
            let (nw, _) = text_size(PxScale::from(24.0), semi, &n);
            draw_text_mut(&mut img, white, (x + col_w) as i32 - 20 - nw as i32, y as i32 + 12, PxScale::from(24.0), semi, &n);
            let text = fit(&format!("{}. {name}", row + 1), regular, 24.0, col_w - nw - 54);
            draw_text_mut(&mut img, white, x as i32 + 20, y as i32 + 12, PxScale::from(24.0), regular, &text);
        }
        if rows.is_empty() {
            draw_text_mut(&mut img, grey, x as i32, 186, PxScale::from(24.0), regular, "Kayıt yok");
        }
    }
    encode_jpeg(img)
}

/// 12345 → "12.3B", 1500000 → "1.5M" (kart dar olduğu için büyük sayılar kısaltılır).
fn compact(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}B", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// Rastgele captcha kodu.
pub fn captcha_code() -> String {
    (0..CAPTCHA_LEN)
        .filter_map(|_| CAPTCHA_ALPHABET.get(rand_util::below(CAPTCHA_ALPHABET.len() as u64) as usize))
        .map(|b| char::from(*b))
        .collect()
}

/// Kodu, botların okumasını zorlaştıran çizgi ve kaymalarla resme çizer.
pub fn render_captcha(code: &str) -> anyhow::Result<Vec<u8>> {
    let Some(bold) = BOLD.as_ref() else {
        anyhow::bail!("yazı tipleri yüklenemedi");
    };
    let mut img = RgbaImage::from_pixel(CAPTCHA_W, CAPTCHA_H, Rgba([28, 30, 38, 255]));
    let tone = || 90 + rand_util::below(140) as u8;
    let point = |max: u32| rand_util::below(u64::from(max)) as f32;
    for _ in 0..7 {
        let colour = Rgba([tone(), tone(), tone(), 255]);
        draw_line_segment_mut(&mut img, (point(CAPTCHA_W), point(CAPTCHA_H)), (point(CAPTCHA_W), point(CAPTCHA_H)), colour);
    }
    for _ in 0..260 {
        let (x, y) = (rand_util::below(u64::from(CAPTCHA_W)) as u32, rand_util::below(u64::from(CAPTCHA_H)) as u32);
        img.put_pixel(x, y, Rgba([tone(), tone(), tone(), 255]));
    }
    let step = (CAPTCHA_W as i32 - 60) / code.chars().count().max(1) as i32;
    for (i, c) in code.chars().enumerate() {
        let size = 62.0 + rand_util::below(22) as f32;
        let x = 34 + i as i32 * step + rand_util::below(14) as i32;
        let y = 22 + rand_util::below(36) as i32;
        let colour = Rgba([170 + rand_util::below(85) as u8, 170 + rand_util::below(85) as u8, 170 + rand_util::below(85) as u8, 255]);
        draw_text_mut(&mut img, colour, x, y, PxScale::from(size), bold, &c.to_string());
    }
    for _ in 0..3 {
        let colour = Rgba([tone(), tone(), tone(), 255]);
        draw_line_segment_mut(&mut img, (0.0, point(CAPTCHA_H)), (CAPTCHA_W as f32, point(CAPTCHA_H)), colour);
    }
    encode_jpeg(img)
}

/// Bir dosyayı indirir. Adres https değilse, herkese açık değilse ya da dosya `max` bayttan büyükse `None`.
/// Yönlendirmeler izlenmez (bkz. `net::fetch_client`).
pub async fn fetch_bytes(url: &str, max: usize) -> Option<Vec<u8>> {
    if !url.starts_with("https://") || !crate::music::extra::is_public_url(url).await {
        return None;
    }
    let client = crate::net::fetch_client().ok()?;
    let mut response = client.get(url).timeout(FETCH_TIMEOUT).send().await.ok()?;
    if !response.status().is_success() || response.content_length().is_some_and(|len| len > max as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > max {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

/// Rozet resimleri: aynı adres bir saat içinde tekrar indirilmez (sayfada bir başarımın 4 kademesi aynı resmi ister).
type PictureCache = std::collections::HashMap<String, (std::time::Instant, Option<std::sync::Arc<RgbaImage>>)>;
static PICTURES: std::sync::LazyLock<std::sync::Mutex<PictureCache>> =
    std::sync::LazyLock::new(Default::default);
const PICTURE_TTL: Duration = Duration::from_secs(3600);
const PICTURE_CACHE_MAX: usize = 128;

/// `fetch_image`, bir saatlik bellek önbelleğiyle (indirilemeyen adres de bir saat denenmez).
pub async fn fetch_image_cached(url: &str) -> Option<RgbaImage> {
    let cached = PICTURES.lock().ok().and_then(|map| map.get(url).filter(|(at, _)| at.elapsed() < PICTURE_TTL).map(|(_, img)| img.clone()));
    if let Some(img) = cached {
        return img.map(|i| (*i).clone());
    }
    let img = fetch_image(url).await.map(|i| {
        // Rozet 512 pikselden büyük çizilmez; önbellekte küçük tut.
        let side = i.width().min(i.height()).min(512);
        std::sync::Arc::new(cover_fit(&i, side.max(1), side.max(1)))
    });
    if let Ok(mut map) = PICTURES.lock() {
        if map.len() >= PICTURE_CACHE_MAX {
            map.retain(|_, (at, _)| at.elapsed() < PICTURE_TTL);
            if map.len() >= PICTURE_CACHE_MAX {
                map.clear();
            }
        }
        map.insert(url.to_owned(), (std::time::Instant::now(), img.clone()));
    }
    img.map(|i| (*i).clone())
}

/// Son kullanılan kart arka planları: panel önizlemesi her değişiklikte, toplu girişte her üye aynı resmi ister.
type BackdropCache = Vec<(String, std::time::Instant, std::sync::Arc<RgbaImage>)>;
static BACKDROPS: std::sync::Mutex<BackdropCache> = std::sync::Mutex::new(Vec::new());
const BACKDROP_TTL: Duration = Duration::from_secs(300);
const BACKDROP_CACHE_MAX: usize = 8;

/// `fetch_image`, beş dakikalık bellek önbelleğiyle; resim kartı dolduracak kadar küçültülür.
pub async fn fetch_backdrop(url: &str) -> Option<RgbaImage> {
    let cached = BACKDROPS.lock().ok().and_then(|list| list.iter().find(|(u, at, _)| u == url && at.elapsed() < BACKDROP_TTL).map(|(_, _, img)| img.clone()));
    if let Some(img) = cached {
        return Some((*img).clone());
    }
    let img = fetch_image(url).await?;
    let img = tokio::task::spawn_blocking(move || shrink_to_cover(img, WELCOME_W, WELCOME_H)).await.ok()?;
    if let Ok(mut list) = BACKDROPS.lock() {
        list.retain(|(u, at, _)| u != url && at.elapsed() < BACKDROP_TTL);
        if list.len() >= BACKDROP_CACHE_MAX {
            list.remove(0);
        }
        list.push((url.to_owned(), std::time::Instant::now(), std::sync::Arc::new(img.clone())));
    }
    Some(img)
}

/// Oranı bozmadan, w×h alanı hâlâ dolduracak en küçük boya indirir; küçük resme dokunmaz.
fn shrink_to_cover(img: RgbaImage, w: u32, h: u32) -> RgbaImage {
    let (sw, sh) = img.dimensions();
    let scale = (w as f32 / sw.max(1) as f32).max(h as f32 / sh.max(1) as f32);
    if scale >= 1.0 {
        return img;
    }
    imageops::resize(&img, ((sw as f32 * scale).ceil() as u32).max(w), ((sh as f32 * scale).ceil() as u32).max(h), FilterType::Triangle)
}

/// Bir resmi indirip çözer. Adres herkese açık değilse, çok büyükse ya da resim değilse `None`.
pub async fn fetch_image(url: &str) -> Option<RgbaImage> {
    let bytes = fetch_bytes(url, MAX_IMAGE_BYTES).await?;
    // Çözme CPU işidir; büyük resimlerde async iş parçacığını bekletmesin.
    tokio::task::spawn_blocking(move || crate::music::render::decode_image(&bytes)).await.ok()?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_jpeg(bytes: &[u8]) -> bool {
        bytes.starts_with(&[0xFF, 0xD8]) && bytes.len() > 1000
    }

    #[test]
    fn achievement_card_renders() -> anyhow::Result<()> {
        let card = AchievementCard {
            badge: ("daire".to_owned(), [241, 196, 15], "G".to_owned()),
            picture: None,
            who: "GG Ali".to_owned(),
            title: "Geveze — Altın".to_owned(),
            detail: "10000 gönderilen mesaj".to_owned(),
            rarity: ("Destansı".to_owned(), [155, 89, 182]),
            share: "Üyelerin %4'ü kazandı".to_owned(),
        };
        let jpeg = render_achievement(&card)?;
        assert!(is_jpeg(&jpeg));
        Ok(())
    }

    #[test]
    fn backdrops_shrink_but_still_cover_the_card() {
        let size = |w, h| shrink_to_cover(RgbaImage::new(w, h), 1000, 400).dimensions();
        assert_eq!(size(4000, 2000), (1000, 500));
        assert_eq!(size(1000, 4000), (1000, 4000));
        assert_eq!(size(5000, 800), (2500, 400));
        assert_eq!(size(300, 200), (300, 200));
    }

    #[test]
    fn badges_render_every_shape() -> anyhow::Result<()> {
        for (shape, _) in crate::achievements::SHAPES {
            let png = render_badge(shape, [241, 196, 15], "Aİ", None)?;
            assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "{shape}");
        }
        // Resimli rozet: ortası resmin rengi, çerçeve kademe rengi.
        let picture = RgbaImage::from_pixel(40, 30, Rgba([10, 200, 30, 255]));
        let img = badge_image("daire", [205, 127, 50], "X", Some(&picture))?;
        let centre = img.get_pixel(BADGE / 2, BADGE / 2).0;
        assert!(centre[1] > 180 && centre[0] < 40, "{centre:?}");
        assert!(inside(&badge_outline("kalkan"), 0.0, 0.0));
        assert!(!inside(&badge_outline("daire"), 0.99, 0.99));
        Ok(())
    }

    #[test]
    fn parses_hex_colours() {
        assert_eq!(parse_hex("#FFffff"), Some([255, 255, 255]));
        assert_eq!(parse_hex("23272A"), Some([0x23, 0x27, 0x2A]));
        assert_eq!(parse_hex("#FFF"), None);
        assert_eq!(parse_hex("#GGGGGG"), None);
        assert_eq!(parse_hex("#ççç"), None);
    }

    #[test]
    fn card_text_uses_names_not_mentions() {
        assert_eq!(card_text(DEFAULT_TITLE, "Ali", "S", 7), "Ali sunucuya katıldı");
        assert_eq!(card_text("{kullanıcı} · {sunucu} · {üye}", "Ali", "Sunucu", 42), "Ali · Sunucu · 42");
    }

    /// Çizim süresi: `cargo test --release card_render_time -- --ignored --nocapture`
    #[test]
    #[ignore = "süre ölçümü"]
    fn card_render_time() -> anyhow::Result<()> {
        let avatar = RgbaImage::from_pixel(256, 256, Rgba([200, 50, 50, 255]));
        let backdrop = RgbaImage::from_pixel(1200, 400, Rgba([10, 120, 200, 255]));
        let rank = RankCard { name: "Şükrü Öğüt".to_owned(), level: 12, rank: Some(3), current: 429, needed: 1337, total: 15_000, accent: [88, 101, 242], font: "poppins".to_owned() };
        render_rank(&rank, Some(&avatar), Some(&backdrop))?;
        let started = std::time::Instant::now();
        for _ in 0..10 {
            render_rank(&rank, Some(&avatar), Some(&backdrop))?;
        }
        println!("rütbe kartı: {} ms", started.elapsed().as_millis() / 10);
        Ok(())
    }

    #[test]
    fn renders_cards_with_and_without_images() -> anyhow::Result<()> {
        let avatar = RgbaImage::from_pixel(64, 48, Rgba([200, 50, 50, 255]));
        let backdrop = RgbaImage::from_pixel(300, 500, Rgba([10, 120, 200, 255]));
        let welcome = WelcomeCard {
            title: "Çok uzun bir isim sunucuya katıldı ".repeat(4),
            subtitle: "42. üye".to_owned(),
            text: [255, 255, 255],
            background: [35, 39, 42],
            overlay: 60,
            font: "noto".to_owned(),
        };
        assert!(is_jpeg(&render_welcome(&welcome, Some(&avatar), Some(&backdrop))?));
        assert!(is_jpeg(&render_welcome(&welcome, None, None)?));

        let rank = RankCard { name: "Şükrü Öğüt".to_owned(), level: 12, rank: Some(3), current: 429, needed: 1337, total: 15_000, accent: [88, 101, 242], font: "poppins".to_owned() };
        assert!(is_jpeg(&render_rank(&rank, Some(&avatar), None)?));
        assert!(is_jpeg(&render_rank(&rank, Some(&avatar), Some(&backdrop))?));
        let empty = RankCard { name: "Y".to_owned(), level: 0, rank: None, current: 0, needed: 0, total: 0, accent: [255, 0, 0], font: "yok-boyle-bir-tip".to_owned() };
        assert!(is_jpeg(&render_rank(&empty, None, None)?));
        // Her yazı tipi ailesi yüklenebilmeli ve Türkçe harfleri çizebilmeli.
        for (key, _) in FONTS {
            let styled = WelcomeCard { font: (*key).to_owned(), title: "Şükrü Öğüt İçin Güneş".to_owned(), ..WelcomeCard { title: String::new(), subtitle: "42. üye".to_owned(), text: [255, 255, 255], background: [35, 39, 42], overlay: 60, font: String::new() } };
            assert!(is_jpeg(&render_welcome(&styled, None, None)?), "{key}");
        }

        // Göz kontrolü: CARD_PREVIEW_DIR verilirse kartlar o klasöre yazılır.
        if let Ok(dir) = std::env::var("CARD_PREVIEW_DIR") {
            let dir = std::path::Path::new(&dir);
            std::fs::write(dir.join("hosgeldin.jpg"), render_welcome(&welcome, Some(&avatar), Some(&backdrop))?)?;
            std::fs::write(dir.join("hosgeldin-duz.jpg"), render_welcome(&welcome, None, None)?)?;
            std::fs::write(dir.join("seviye.jpg"), render_rank(&rank, Some(&avatar), None)?)?;
            let up = LevelUpCard { name: "Şükrü Öğüt".to_owned(), old: 11, new: 12, role: Some("Aktif Üye".to_owned()), current: 40, needed: 1400, accent: [88, 101, 242], font: "noto".to_owned() };
            std::fs::write(dir.join("seviye-atladi.jpg"), render_levelup(&up, Some(&avatar), None)?)?;
            for (shape, _) in crate::achievements::SHAPES {
                std::fs::write(dir.join(format!("rozet-{shape}.png")), render_badge(shape, [52, 152, 219], "Aİ", None)?)?;
            }
            std::fs::write(dir.join("seviye-arkaplan.jpg"), render_rank(&rank, Some(&avatar), Some(&backdrop))?)?;
            for (key, _) in FONTS {
                let styled = WelcomeCard { font: (*key).to_owned(), title: "Şükrü Öğüt sunucuya katıldı".to_owned(), subtitle: "42. üye · İyi eğlenceler".to_owned(), text: [255, 255, 255], background: [35, 39, 42], overlay: 60 };
                std::fs::write(dir.join(format!("yazi-{key}.jpg")), render_welcome(&styled, Some(&avatar), None)?)?;
            }
            std::fs::write(dir.join("captcha.jpg"), render_captcha("AB7KX")?)?;
            let rows = |names: &[&str]| names.iter().enumerate().map(|(i, n)| ((*n).to_owned(), 40 - i as i64 * 7)).collect();
            let chart = ChartCard { title: "Haftalık müzik grafiği".to_owned(), subtitle: "Son 7 gün · 128 dinleme".to_owned(), artists: rows(&["Sezen Aksu", "Tarkan", "Duman", "Mor ve Ötesi", "Athena"]), tracks: rows(&["Gidiyorum", "Kuzu Kuzu", "Bu Akşam", "Bir Derdim Var", "Yalan"]), accent: [88, 101, 242] };
            std::fs::write(dir.join("grafik.jpg"), render_chart(&chart)?)?;
        }
        Ok(())
    }

    #[test]
    fn captcha_codes_avoid_ambiguous_characters() -> anyhow::Result<()> {
        for _ in 0..200 {
            let code = captcha_code();
            assert_eq!(code.chars().count(), CAPTCHA_LEN);
            assert!(code.chars().all(|c| !"0O1IL".contains(c)), "{code}");
        }
        assert!(is_jpeg(&render_captcha("AB7KX")?));
        Ok(())
    }

    #[test]
    fn compact_numbers() {
        assert_eq!(compact(950), "950");
        assert_eq!(compact(12_340), "12.3B");
        assert_eq!(compact(1_500_000), "1.5M");
    }

    #[test]
    fn refuses_images_with_too_many_pixels() -> anyhow::Result<()> {
        use crate::music::render::{decode_image, MAX_IMAGE_SIDE};
        // Dosya küçük, açılmışı büyük: boyut sınırı bunu yakalamaz.
        for (width, fits) in [(MAX_IMAGE_SIDE, true), (MAX_IMAGE_SIDE + 1, false)] {
            for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg, image::ImageFormat::WebP] {
                let mut bytes = Vec::new();
                image::RgbImage::new(width, 2).write_to(&mut Cursor::new(&mut bytes), format)?;
                assert_eq!(decode_image(&bytes).is_some(), fits, "{format:?} {width}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn refuses_non_https_and_local_addresses() {
        assert!(fetch_image("http://example.com/a.png").await.is_none());
        assert!(fetch_image("https://127.0.0.1/a.png").await.is_none());
        assert!(fetch_image("https://localhost/a.png").await.is_none());
        assert!(fetch_image("dosya.png").await.is_none());
    }
}
