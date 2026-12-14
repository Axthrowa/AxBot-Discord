//! Panel ikonları: tek SVG sprite (`icons.svg`, Lucide), `<use>` ile çağrılır.
//! Discord tarafı emoji kullanmaya devam eder; burası yalnızca panelin görünümü.

use axum::{
    http::header,
    response::{IntoResponse, Response},
};

const SPRITE: &str = include_str!("icons.svg");

pub async fn sprite() -> Response {
    ([(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")], SPRITE).into_response()
}

/// Satır içi ikon; yanındaki yazı adı taşır, ekran okuyucu ikonu atlar.
pub fn icon(name: &str) -> String {
    format!("<svg class=\"i\" aria-hidden=\"true\"><use href=\"/panel/icons.svg#{name}\"/></svg>")
}

/// Modülün panel ikonu.
pub fn module(slug: &str) -> &'static str {
    match slug {
        "moderasyon" => "gavel",
        "discord-automod" => "shield-alert",
        "koruma" => "shield-check",
        "yikim-korumasi" => "shield-ban",
        "giris-kapisi" => "key-round",
        "dogrulama" => "badge-check",
        "uye-kayit" => "clipboard-list",
        "sunucu-etiketi" => "tag",
        "kayitlar" => "scroll-text",
        "karsilama" => "hand",
        "tepki-rol" => "list-checks",
        "davetler" => "user-plus",
        "seviye" => "trending-up",
        "basarimlar" => "award",
        "starboard" => "star",
        "ek-starboard" => "sparkle",
        "oneriler" => "lightbulb",
        "dogum-gunu" => "cake",
        "anket" => "vote",
        "cekilis" => "gift",
        "gecici-odalar" => "mic",
        "topluluk" => "users",
        "biletler" => "ticket",
        "modmail" => "mail",
        "basvurular" => "clipboard-list",
        "yayinlar" => "radio",
        "sosyal" => "rss",
        "haberler" => "newspaper",
        "sayaclar" => "hash",
        "muzik" => "music",
        "ekonomi" => "coins",
        "hayvanlar" => "paw-print",
        "rol-yapma" => "sparkle",
        "ses-kaydi" => "mic",
        "ozel-komutlar" => "square-terminal",
        "otocevap" => "message-square-reply",
        "otomasyon" => "workflow",
        "zamanlayici" => "repeat",
        "gomulu-mesaj" => "message-square-text",
        "etiketler" => "tag",
        "yz" => "sparkles",
        "bot" => "bot",
        "emoji" => "palette",
        "ayarlar" => "key-round",
        _ => "blocks",
    }
}

/// Alanın panel ikonu.
pub fn area(key: &str) -> &'static str {
    match key {
        "guvenlik" => "shield",
        "karsilama" => "hand",
        "topluluk" => "users",
        "destek" => "life-buoy",
        "bildirim" => "megaphone",
        "eglence" => "music",
        "otomasyon" => "bot",
        "ayarlar" => "settings",
        _ => "blocks",
    }
}

#[cfg(test)]
mod tests {
    fn in_sprite(name: &str) -> bool {
        super::SPRITE.contains(&format!("<symbol id=\"{name}\""))
    }

    #[test]
    fn every_module_and_area_has_an_icon_in_the_sprite() {
        for m in crate::modules::MODULES {
            let name = super::module(m.slug);
            assert!(name != "blocks" && in_sprite(name), "{}: {name}", m.slug);
        }
        for (key, ..) in crate::modules::AREAS {
            let name = super::area(key);
            assert!(name != "blocks" && in_sprite(name), "{key}: {name}");
        }
    }

    #[test]
    fn shell_icons_exist() {
        for name in [
            "blocks", "house", "layout-dashboard", "palette", "scroll-text", "server", "search", "settings", "bot", "key-round",
            "sparkles", "trophy", "wand-sparkles", "chart-column", "file-text", "layout-template", "heart-pulse",
            "menu", "chevrons-up-down", "chevron-down", "check",
        ] {
            assert!(in_sprite(name), "{name}");
        }
    }
}
