//! Emoji stüdyosu (G14): sunucu emojileri ve çıkartmaları, yükleme, oluşturucu ve galeri.
//!
//! Emojiler Discord'dan her açılışta taze okunur (önbellek yok); değişiklikler doğrudan Discord'a yazılır.
//! Oluşturucu ve galeri tarayıcıda SVG → PNG çevirir; sunucuya yalnız PNG data URL'si gelir.

use std::fmt::Write as _;

use poise::serenity_prelude::{EmojiId, GuildId, PremiumTier, RoleId, StickerId};
use tracing::{info, warn};

use super::plugins::{field, section, Input, Options, Tabs};
use crate::web::{escape, WebState};

/// Yüklenecek emoji en fazla 256 KB (Discord sınırı); data URL base64 olduğu için ~4/3 büyür.
pub const MAX_BYTES: usize = 256 * 1024;
const MAX_DATA: usize = MAX_BYTES * 4 / 3 + 64;
const REASON: &str = "AxBot paneli: emoji stüdyosu";

/// (durağan, hareketli) emoji yeri ve çıkartma yeri.
pub fn limits(tier: PremiumTier) -> (usize, usize) {
    match tier {
        PremiumTier::Tier1 => (100, 15),
        PremiumTier::Tier2 => (150, 30),
        PremiumTier::Tier3 => (250, 60),
        _ => (50, 5),
    }
}

/// Discord emoji adı: 2-32 karakter, harf / rakam / alt çizgi.
pub fn valid_name(name: &str) -> bool {
    (2..=32).contains(&name.chars().count()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn image_data_ok(data: &str) -> bool {
    ["data:image/png;base64,", "data:image/jpeg;base64,", "data:image/gif;base64,", "data:image/webp;base64,"].iter().any(|p| data.starts_with(p))
        && data.len() <= MAX_DATA
}

pub async fn emoji_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let emojis = guild_id.emojis(&state.http).await?;
    let stickers = guild_id.stickers(&state.http).await.unwrap_or_default();
    let tier = state.cache.guild(guild_id).map_or(PremiumTier::Tier0, |g| g.premium_tier);
    let (slots, sticker_slots) = limits(tier);
    let animated = emojis.iter().filter(|e| e.animated).count();
    let still = emojis.len() - animated;

    let mut tabs = Tabs::default();
    let summary = format!(
        "<p class=\"note\">Durağan: <b>{still}/{slots}</b> · Hareketli: <b>{animated}/{slots}</b> · Çıkartma: <b>{}/{sticker_slots}</b>. \
         Botun <b>İfadeleri Yönet</b> izni gerekir. Silme için alttaki onay kutusu işaretlenmeli.</p>",
        stickers.len()
    );
    let mut rows = String::new();
    for e in &emojis {
        let current = match e.roles.as_slice() {
            [] => None,
            [one] => Some(one.get()),
            _ => Some(0),
        };
        let mut select = format!("<select name=\"rol_{}\"><option value=\"\">Herkes</option>", e.id);
        if current == Some(0) {
            select.push_str("<option value=\"keep\" selected>Birden çok rol (değiştirme)</option>");
        }
        for (id, name) in &options.all_roles {
            let _ = write!(select, "<option value=\"{id}\"{}>@ {}</option>", if current == Some(*id) { " selected" } else { "" }, escape(name));
        }
        select.push_str("</select>");
        let _ = write!(
            rows,
            "<tr><td><img src=\"{}\" alt=\"\" width=\"32\" height=\"32\" loading=\"lazy\"></td>\
             <td><input type=\"text\" name=\"ad_{}\" value=\"{}\" maxlength=\"32\" pattern=\"[A-Za-z0-9_]{{2,32}}\"{}></td><td>{select}</td>\
             <td><input type=\"checkbox\" name=\"sil\" value=\"{}\"{}></td></tr>",
            escape(&e.url()),
            e.id,
            escape(&e.name),
            if e.managed { " disabled" } else { "" },
            e.id,
            if e.managed { " disabled" } else { "" },
        );
    }
    let table = if rows.is_empty() {
        "<p class=\"note\">Sunucuda henüz emoji yok.</p>".to_owned()
    } else {
        format!(
            "<div style=\"overflow:auto\"><table><tr><th></th><th>Ad</th><th>Kimler kullanabilir</th><th>Sil</th></tr>{rows}</table></div>\
             <p class=\"note\">Rol seçilirse emojiyi yalnız o roldekiler kullanabilir. Entegrasyon (Twitch vb.) emojileri düzenlenemez.</p>"
        )
    };
    tabs.add("Emojiler", &section("Sunucu emojileri", summary + &table + &danger()));

    let upload = field("Emoji adı", "<input type=\"text\" name=\"yeni_ad\" maxlength=\"32\" placeholder=\"selam_el\" data-emoji-ad>", "2-32 karakter: harf, rakam, alt çizgi.")
        + &field(
            "Resim",
            &format!(
                "<input type=\"file\" accept=\"image/png,image/jpeg,image/gif,image/webp\" data-into=\"yeni_veri\" data-max=\"{MAX_BYTES}\" data-emoji-kirp>\
                 <input type=\"hidden\" name=\"yeni_veri\"> <img data-emoji-onizleme alt=\"\" width=\"64\" height=\"64\" hidden \
                 style=\"vertical-align:middle;border-radius:6px;background:var(--sunken)\">"
            ),
            "PNG / JPEG / GIF / WEBP, en fazla 256 KB. Durağan resimler kareye kırpılıp 128×128'e küçültülür (önizleme yandadır); GIF olduğu gibi yüklenir.",
        );
    tabs.add("Yükle", &section("Emoji yükle", upload));
    tabs.add("Oluşturucu", &section(
        "Emoji oluşturucu",
        "<div data-emoji-studio></div><p class=\"note\">Parçaları seç, <b>Yükleme alanına koy</b> de; ad ve resim Yükle sekmesine yazılır, Kaydet ile sunucuya eklenir. \
         Parçalar AxBot'un kendi çizimidir.</p>"
            .to_owned(),
    ));
    tabs.add("Galeri", &section(
        "Emoji galerisi",
        "<input type=\"search\" placeholder=\"Ara: kedi, kalp, onay…\" data-emoji-ara> <div data-emoji-galeri style=\"display:flex;flex-wrap:wrap;gap:8px;margin-top:8px\"></div>\
         <p class=\"note\">Bir emojiye tıklayınca Yükle sekmesine konur; Kaydet ile eklenir. Hepsi AxBot'un kendi çizimidir, serbestçe kullanılabilir.</p>"
            .to_owned(),
    ));

    let mut sticker_rows = String::new();
    for s in &stickers {
        let _ = write!(
            sticker_rows,
            "<tr><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"sil_cikartma\" value=\"{}\"></td></tr>",
            s.image_url().map_or_else(String::new, |u| format!("<img src=\"{}\" alt=\"\" width=\"48\" height=\"48\" loading=\"lazy\">", escape(&u))),
            escape(&s.name),
            s.id
        );
    }
    let sticker_table = if sticker_rows.is_empty() {
        "<p class=\"note\">Sunucuda çıkartma yok. Çıkartma yüklemek için Discord'un Sunucu Ayarları → Çıkartmalar sayfasını kullan.</p>".to_owned()
    } else {
        format!("<table><tr><th></th><th>Ad</th><th>Sil</th></tr>{sticker_rows}</table>{}", danger())
    };
    tabs.add("Çıkartmalar", &section("Sunucu çıkartmaları", sticker_table));
    Ok((tabs.render(), !emojis.is_empty()))
}

fn danger() -> String {
    "<p><label><input type=\"checkbox\" name=\"sil_onay\" value=\"1\"> İşaretlediklerimi kalıcı olarak sil (geri alınamaz)</label></p>".to_owned()
}

pub async fn emoji_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let emojis = guild_id.emojis(&state.http).await.map_err(|e| {
        warn!(guild = %guild_id, error = %e, "Panel: emojiler okunamadı");
        "hata"
    })?;
    let deletions: Vec<u64> = input.all("sil").into_iter().filter_map(|r| r.parse().ok()).collect();
    let sticker_deletions: Vec<u64> = input.all("sil_cikartma").into_iter().filter_map(|r| r.parse().ok()).collect();
    let confirmed = input.checked("sil_onay");
    if (!deletions.is_empty() || !sticker_deletions.is_empty()) && !confirmed {
        return Err("emoji_onay");
    }

    // Önce doğrula: tek bir hatalı ad hiçbir şeyi değiştirmesin.
    let mut edits = Vec::new();
    for e in emojis.iter().filter(|e| !e.managed && !deletions.contains(&e.id.get())) {
        let name = input.raw(&format!("ad_{}", e.id));
        let name = if name.is_empty() { e.name.as_str() } else { name };
        if !valid_name(name) {
            return Err("emoji_ad");
        }
        let roles: Vec<RoleId> = match input.raw(&format!("rol_{}", e.id)) {
            "keep" => e.roles.clone(),
            "" => Vec::new(),
            _ => vec![RoleId::new(input.id(&format!("rol_{}", e.id), &input.options.all_roles, "rol")?.ok_or("rol")?)],
        };
        if name != e.name || roles != e.roles {
            edits.push((e.id, name.to_owned(), roles));
        }
    }
    let upload = match (input.raw("yeni_ad"), input.raw("yeni_veri")) {
        ("", "") => None,
        (name, data) if valid_name(name) && image_data_ok(data) => Some((name.to_owned(), data.to_owned())),
        (name, _) if !valid_name(name) => return Err(input.at("yeni_ad", "emoji_ad")),
        _ => return Err("emoji_yukle"),
    };
    if let Some((_, data)) = &upload {
        let tier = state.cache.guild(guild_id).map_or(PremiumTier::Tier0, |g| g.premium_tier);
        let gif = data.starts_with("data:image/gif");
        let used = emojis.iter().filter(|e| e.animated == gif && !deletions.contains(&e.id.get())).count();
        if used >= limits(tier).0 {
            return Err("emoji_yer");
        }
    }

    let http = &state.http;
    for (id, name, roles) in edits {
        let map = serde_json::json!({ "name": name, "roles": roles });
        if let Err(e) = http.edit_emoji(guild_id, id, &map, Some(REASON)).await {
            warn!(guild = %guild_id, emoji = %id, error = %e, "Panel: emoji düzenlenemedi");
            return Err("emoji_yukle");
        }
    }
    for id in deletions {
        if let Err(e) = http.delete_emoji(guild_id, EmojiId::new(id.max(1)), Some(REASON)).await {
            warn!(guild = %guild_id, emoji = id, error = %e, "Panel: emoji silinemedi");
        }
    }
    for id in sticker_deletions {
        if let Err(e) = http.delete_sticker(guild_id, StickerId::new(id.max(1)), Some(REASON)).await {
            warn!(guild = %guild_id, sticker = id, error = %e, "Panel: çıkartma silinemedi");
        }
    }
    if let Some((name, data)) = upload {
        guild_id.create_emoji(http, &name, &data).await.map_err(|e| {
            warn!(guild = %guild_id, error = %e, "Panel: emoji yüklenemedi");
            "emoji_yukle"
        })?;
        info!(guild = %guild_id, name, "Panel: emoji yüklendi");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_slots() {
        assert!(valid_name("selam_el"));
        assert!(!valid_name("a"));
        assert!(!valid_name("şeker"));
        assert!(!valid_name("iki kelime"));
        assert_eq!(limits(PremiumTier::Tier0), (50, 5));
        assert_eq!(limits(PremiumTier::Tier3), (250, 60));
        assert!(image_data_ok("data:image/png;base64,AAAA"));
        assert!(!image_data_ok("data:text/html;base64,AAAA"));
    }
}
