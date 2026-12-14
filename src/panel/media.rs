//! Ek starboard'lar ve müzik sayfaları; rol menüsü ile otomasyon sayfalarındaki hazır şablonlar.

use std::fmt::Write as _;

use poise::serenity_prelude::GuildId;
use tracing::warn;

use super::plugins::{checkbox, field, section, Input, Options, Tabs};
use crate::music::MusicSettings;
use super::schema::{store, Field, Kind, Schema};
use crate::starboard::{self, StarboardSettings};
use crate::web::{escape, WebState};

fn failed(guild_id: GuildId, what: &'static str) -> impl Fn(anyhow::Error) -> &'static str {
    move |e| {
        warn!(guild = %guild_id, error = ?e, "Panel: {what} kaydedilemedi");
        "hata"
    }
}

// ---------------------------------------------------------------- Ek starboard'lar

fn board_emoji(raw: &str) -> Result<String, &'static str> {
    if starboard::valid_emoji(raw) { Ok(starboard::normalize_emoji(raw)) } else { Err("emoji") }
}

pub static STARBOARDS: Schema = Schema {
    title: "Ek panolar",
    fields: &[Field {
        key: "boards",
        label: "Ek panolar",
        hint: "",
        kind: Kind::List {
            item: &[
                Field {
                    key: "emoji",
                    label: "Emoji",
                    hint: "Standart bir emoji. Boş bırakırsan yeni pano eklenmez. ⭐ asıl Starboard'a ayrılmıştır.",
                    kind: Kind::Line { max: 16, placeholder: "😂", check: Some(board_emoji) },
                },
                Field { key: "channel", label: "Pano kanalı", hint: "", kind: Kind::Channel },
                Field { key: "threshold", label: "Gereken tepki", hint: "", kind: Kind::Number { min: 1, max: 50 } },
                Field { key: "images_only", label: "Galeri: yalnız resimli mesajlar", hint: "", kind: Kind::Bool },
                Field {
                    key: "",
                    label: "Bir mesaj seçtiğin emojiden yeterince alınca bu kanala kopyalanır; sayı düşerse kopya silinir. Mesaj sahibinin ve botların \
                            tepkisi sayılmaz. Asıl ⭐ panosu “Starboard” sayfasından ayarlanır; onunla birlikte en fazla 10 pano olabilir.",
                    hint: "",
                    kind: Kind::Note,
                },
            ],
            max: starboard::MAX_EXTRA,
            unique: &["emoji", "channel"],
            replace: false,
            empty: "Henüz ek pano yok.",
            add: "Yeni pano",
        },
    }],
    store: store::<StarboardSettings>(),
    enabled_by: Some("boards"),
    extra: None,
    verify: None,
};

// ---------------------------------------------------------------- Müzik

pub async fn music_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let settings = state.music.settings(guild_id);
    let now = match state.music.card_state(guild_id).await {
        Some((track, card)) => format!(
            "<p>▶️ <b>{}</b>{}<br><span class=\"note\">Sırada {} şarkı · ses %{:.0}{}</span></p>{}",
            escape(&track.title),
            if card.paused { " (duraklatıldı)" } else { "" },
            card.upcoming,
            card.volume * 100.0,
            card.next.as_deref().map(|next| format!(" · sıradaki: {}", escape(next))).unwrap_or_default(),
            checkbox("stop", false, "Müziği durdur, sırayı temizle ve ses kanalından ayrıl"),
        ),
        None => "<p class=\"note\">Şu an müzik çalmıyor. Bir ses kanalına girip Discord'da <code>/çal</code> yaz.</p>".to_owned(),
    };
    let mut tabs = Tabs::default();
    tabs.add(
        "Ayarlar",
        &section(
            "Müzik Ayarları",
            checkbox("always_on", settings.always_on, "7/24 modu: kanal boşalsa da sıra bitse de ses kanalından ayrılma")
                + &checkbox("autoplay", settings.autoplay, "Otomatik çalma: sıra bitince benzer şarkılarla devam et")
                + &checkbox("track_notices", settings.track_notices, "Şarkı değişince kanala yeni \"Şimdi çalıyor\" kartı gönder (kapalıysa mevcut kart sessizce güncellenir)")
                + &checkbox("voice_status", settings.voice_status, "Çalan şarkıyı ses kanalının durumuna yaz (botun 'Ses Kanalı Durumunu Ayarla' izni olmalı)")
                + &field(
                    "DJ rolü",
                    &Options::select("dj_role", &options.all_roles, "@ ", settings.dj_role, "— Herkes yönetebilir —"),
                    "Seçersen geç / durdur / ses gibi komutları yalnızca bu roldekiler, yöneticiler ve kanalda tek başına olan üye kullanır. Şarkı eklemek herkese açık kalır.",
                )
                + &field(
                    "Boşta ayrılma süresi (saniye)",
                    &format!("<input type=\"number\" name=\"idle_disconnect_secs\" value=\"{}\" min=\"0\" max=\"3600\">", settings.idle_disconnect_secs),
                    "7/24 kapalıyken kanal boşalınca veya şarkı bitince ayrılmadan önce bekleme süresi (0 = hemen ayrıl, varsayılan 60 = 1 dakika)",
                )
                + &field(
                    "Maksimum oturum süresi (dakika)",
                    &format!("<input type=\"number\" name=\"max_session_mins\" value=\"{}\" min=\"0\" max=\"1440\">", settings.max_session_mins),
                    "Tek bir oturumda botun ses kanalında kesintisiz kalabileceği süre (0 = sınırsız)",
                )
                + &field(
                    "Varsayılan ses seviyesi (%)",
                    &format!("<input type=\"number\" name=\"default_volume\" value=\"{}\" min=\"1\" max=\"100\">", settings.default_volume),
                    "Yeni başlatılan müziklerde uygulanacak varsayılan ses yüzdesi (varsayılan 60)",
                )
                + &field(
                    "Maksimum şarkı süresi (saniye)",
                    &format!("<input type=\"number\" name=\"max_length_secs\" value=\"{}\" min=\"0\" max=\"86400\">", settings.max_length_secs),
                    "Bu süreden daha uzun şarkıların sıraya eklenmesini engeller (0 = sınırsız)",
                )
                + "<p class=\"note\">Komutlar: <code>/çal · geç · durdur · duraklat · devam · sıra · ses · döngü · karıştır · ayrıl</code> ve \
                   <code>/müzik radyo · sözler · sar · sil · taşı · liste-kaydet · liste-çal · listelerim · liste-sil</code>. Müzik yarışması: <code>/oyun müzik-yarışması</code>. \
                   Şarkı kartındaki butonlarla da yönetilir.</p>",
        ),
    );
    let list = |name: &str, entries: &[String], placeholder: &str| {
        format!(
            "<textarea name=\"{name}\" rows=\"6\" maxlength=\"21000\" placeholder=\"{}\">{}</textarea>",
            escape(placeholder),
            escape(&entries.join("\n"))
        )
    };
    tabs.add(
        "Engeller",
        &section(
            "Engelli şarkılar ve şarkıcılar",
            field(
                "Engelli şarkılar",
                &list("blocked_songs", &settings.blocked_songs, "https://youtu.be/dQw4w9WgXcQ\nŞımarık"),
                "Her satıra bir tane: YouTube bağlantısı, video kimliği ya da şarkı adında geçen ifade (tam sözcük olarak aranır).",
            ) + &field(
                "Engelli şarkıcılar",
                &list("blocked_artists", &settings.blocked_artists, "Tarkan"),
                "Her satıra bir şarkıcı / kanal adı. Şarkı adında ya da yükleyen kanalda geçerse çalınmaz.",
            ) + "<p class=\"note\">Engelli şarkı /çal, liste, otomatik çalma ve radyo dahil hiçbir yoldan sıraya girmez; isteyen üyeye nedeni söylenir. \
                 Kaydedince sırada bekleyen engelli şarkılar çıkarılır (çalan şarkı biter).</p>",
        ),
    );
    tabs.add("Şu an çalan", &section("Şu an", now));
    Ok((tabs.render(),settings.always_on || settings.autoplay || settings.dj_role.is_some()))
}

pub async fn music_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let dj_role = input.id("dj_role", &input.options.all_roles, "rol")?;
    let idle_disconnect_secs = input.raw("idle_disconnect_secs").parse::<u32>().unwrap_or(60);
    let max_session_mins = input.raw("max_session_mins").parse::<u32>().unwrap_or(0);
    let default_volume = input.raw("default_volume").parse::<u16>().unwrap_or(60).clamp(1, 100);
    let max_length_secs = input.raw("max_length_secs").parse::<u32>().unwrap_or(0);

    let blocked_songs = crate::music::blocklist::parse_entries(input.raw("blocked_songs"));
    let blocked_artists = crate::music::blocklist::parse_entries(input.raw("blocked_artists"));
    let settings = MusicSettings {
        always_on: input.checked("always_on"),
        autoplay: input.checked("autoplay"),
        track_notices: input.checked("track_notices"),
        voice_status: input.checked("voice_status"),
        dj_role,
        idle_disconnect_secs,
        max_session_mins,
        default_volume,
        max_length_secs,
        blocked_songs,
        blocked_artists,
    };
    state.music.save_settings(&state.db, guild_id, settings).await.map_err(failed(guild_id, "müzik ayarı"))?;
    state.music.drop_blocked(guild_id).await;
    if input.checked("stop") {
        state.music.stop_and_leave(guild_id).await;
    }
    Ok(())
}

// ---------------------------------------------------------------- Hazır şablonlar

type Template = (&'static str, &'static [(&'static str, &'static str)]);

/// Şablon düğmeleri: tıklanınca sayfadaki "yeni …" formunu doldurur (`panel.js`); hiçbir şey kaydetmez.
/// `demo`: her şablonun yanında kayıtlı demo düğmesi (shell.js `data-demo`, sunucuya gitmeden oynatılır).
fn templates(intro: &str, items: &[Template], demo: bool) -> String {
    let mut buttons = String::new();
    for (label, fields) in items {
        let map: serde_json::Map<String, serde_json::Value> = fields.iter().map(|(k, v)| ((*k).to_owned(), serde_json::Value::from(*v))).collect();
        let json = serde_json::Value::Object(map).to_string();
        let _ = write!(buttons, "<button type=\"button\" class=\"btn ghost tpl\" data-doldur=\"{}\">{}</button> ", escape(&json), escape(label));
        if demo {
            let _ = write!(buttons, "<button type=\"button\" class=\"btn ghost tpl demo\" data-demo=\"{}\" title=\"Kayıtlı demo\">▶ {}</button> ", escape(&json), escape(label));
        }
    }
    let demo_box = if demo { "<div id=\"demo-box\" class=\"demo-box\" hidden></div>" } else { "" };
    section("Hazır şablonlar", format!("<div class=\"note\" style=\"margin:0 0 10px\">{intro}</div><div class=\"tpls\">{buttons}</div>{demo_box}"))
}

const AUTOMATION_TEMPLATES: &[Template] = &[
    ("❓ Sorulara alt başlık aç", &[("a_name", "Sorulara alt başlık"), ("a_trigger", "message"), ("a_keyword", "?"), ("a_thread", "{isim} sorusu")]),
    ("👋 Karşılayıcı", &[("a_name", "Karşılayıcı"), ("a_trigger", "member_join"), ("a_message", "Aramıza hoş geldin {kullanıcı}! 🎉 Kurallara göz atmayı unutma.")]),
    ("🚪 Veda mesajı", &[("a_name", "Veda"), ("a_trigger", "member_leave"), ("a_message", "{isim} aramızdan ayrıldı. Yolu açık olsun! 👋")]),
    ("👍 Mesajlara otomatik tepki", &[("a_name", "Otomatik tepki"), ("a_trigger", "message"), ("a_react", "👍")]),
    ("🏅 Rol alana tebrik", &[("a_name", "Rol tebriği"), ("a_trigger", "role_added"), ("a_dm", "Tebrikler {isim}! {sunucu} sunucusunda yeni bir rol kazandın. 🎉")]),
    ("⭐ Tepkiye teşekkür", &[("a_name", "Tepki teşekkürü"), ("a_trigger", "reaction"), ("a_emoji", "⭐"), ("a_message", "{kullanıcı} bir mesajı yıldızladı! ⭐")]),
    ("✉️ Katılana özel mesaj", &[("a_name", "Katılana DM"), ("a_trigger", "member_join"), ("a_dm", "{sunucu} sunucusuna hoş geldin {isim}! Kurallar kanalına göz atıp rollerini seçmeyi unutma.")]),
    (
        "🚫 Davet bağlantısını sil",
        &[("a_name", "Davet engeli"), ("a_trigger", "message"), ("a_keyword", "discord.gg/"), ("a_delete", "1"), ("a_dm", "{isim}, bu sunucuda başka sunucuların davet bağlantısını paylaşmak yasak.")],
    ),
    ("💬 Yeni konuya selam", &[("a_name", "Konu karşılama"), ("a_trigger", "thread_created"), ("a_message", "Yeni konu açıldı, iyi sohbetler! 💬")]),
    ("🔴 Yayın duyurusu", &[("a_name", "Yayın duyurusu"), ("a_trigger", "stream_went_live"), ("a_message", "Yayın başladı! 🔴 Kaçırma.")]),
    ("👋 Rol bırakana veda", &[("a_name", "Rol bırakıldı"), ("a_trigger", "role_removed"), ("a_dm", "{isim}, {sunucu} sunucusunda bir rolün kaldırıldı. İstersen rol menüsünden tekrar alabilirsin.")]),
    // Otomasyon 2.0 (G8.4): çok kullanılan hazır modüller.
    ("🎉 gg yazana XP", &[("a_name", "gg XP"), ("a_trigger", "message"), ("a_keyword", "gg"), ("a_keyword_mode", "exact"), ("a_xp", "25"), ("a_react", "🎉")]),
    ("🧵 Her mesaja alt başlık", &[("a_name", "Otomatik alt başlık"), ("a_trigger", "message"), ("a_thread", "{isim} — sohbet")]),
    ("🖼️ Yalnız medya kanalı", &[("a_name", "Yalnız medya"), ("a_trigger", "message"), ("a_attachment", "text"), ("a_delete", "1"), ("a_dm", "{isim}, bu kanala yalnız resim / video gönderilebilir; sohbet için diğer kanalları kullan.")]),
    ("⏰ Ertesi gün hatırlatma", &[("a_name", "Gecikmeli karşılama"), ("a_trigger", "member_join"), ("a_delay", "1440"), ("a_dm", "{isim}, {sunucu} sunucusunda ilk günün nasıl geçti? Sorun olursa yetkililere yazabilirsin.")]),
    ("🎙️ Seste rol ver", &[("a_name", "Seste rolü"), ("a_trigger", "voice_join")]),
    ("🔇 Sesten çıkınca rolü al", &[("a_name", "Sesten çıkınca"), ("a_trigger", "voice_leave")]),
    ("🏷️ Rol alana takma ad öneki", &[("a_name", "Rol öneki"), ("a_trigger", "role_added"), ("a_nick_add", "[VIP] ")]),
    ("📌 Oyla sabitle", &[("a_name", "Sabitleme oylaması"), ("a_trigger", "reaction"), ("a_emoji", "📌"), ("a_reaction_cmp", "gt"), ("a_reaction_count", "4"), ("a_pin", "1")]),
    ("💎 Tepki alana ödül", &[("a_name", "Tepki ödülü"), ("a_trigger", "reaction"), ("a_emoji", "💎"), ("a_money", "10"), ("a_xp", "5"), ("a_reward_author", "1")]),
    ("🔖 Yer imi (mesajı DM'e)", &[("a_name", "Yer imi"), ("a_trigger", "reaction"), ("a_emoji", "🔖"), ("a_unreact", "1"), ("a_dm", "🔖 Kaydettiğin mesaj:\n{mesaj}")]),
    ("🔘 Düğmeyle rol al", &[("a_name", "Düğme rolü"), ("a_trigger", "button_press"), ("a_keyword", "Rolü al"), ("a_keyword_mode", "exact"), ("a_ephemeral", "Rolün verildi! 🎉")]),
    ("📅 Her sabah duyuru", &[("a_name", "Günaydın"), ("a_trigger", "scheduled"), ("a_time", "09:00"), ("a_message", "Günaydın {sunucu}! ☀️ Bugün ne yapıyoruz?"), ("a_button", "Rolü al")]),
    ("🆙 Seviye tebriği", &[("a_name", "Seviye tebriği"), ("a_trigger", "level_up"), ("a_reply", "Tebrikler {kullanıcı}, {mesaj}. seviyeye ulaştın! 🆙")]),
    ("✏️ Düzenlenen mesaja uyarı", &[("a_name", "Düzenleme uyarısı"), ("a_trigger", "message_edited"), ("a_keyword", "discord.gg/"), ("a_delete", "1")]),
];

const ROLE_MENU_TEMPLATES: &[Template] = &[
    (
        "🔔 Bildirimler",
        &[
            ("title", "Bildirim rolleri"),
            ("description", "Hangi bildirimleri almak istiyorsan onu seç; istediğin zaman bırakabilirsin."),
            ("mode", "buttons"),
            ("unique", "0"),
            ("pair_emoji_0", "📢"),
            ("pair_label_0", "Duyurular"),
            ("pair_emoji_1", "🎉"),
            ("pair_label_1", "Etkinlikler"),
            ("pair_emoji_2", "🎁"),
            ("pair_label_2", "Çekilişler"),
        ],
    ),
    (
        "🎨 Renkler",
        &[
            ("title", "Renk rolleri"),
            ("description", "İsminin rengini seç. Aynı anda tek renk taşıyabilirsin."),
            ("mode", "dropdown"),
            ("unique", "1"),
            ("pair_emoji_0", "🔴"),
            ("pair_label_0", "Kırmızı"),
            ("pair_emoji_1", "🟠"),
            ("pair_label_1", "Turuncu"),
            ("pair_emoji_2", "🟡"),
            ("pair_label_2", "Sarı"),
            ("pair_emoji_3", "🟢"),
            ("pair_label_3", "Yeşil"),
            ("pair_emoji_4", "🔵"),
            ("pair_label_4", "Mavi"),
            ("pair_emoji_5", "🟣"),
            ("pair_label_5", "Mor"),
        ],
    ),
    (
        "✅ Doğrula",
        &[
            ("title", "Kuralları kabul et"),
            ("description", "Kuralları okuduysan aşağıdaki butona basarak sunucuya erişim kazan."),
            ("mode", "buttons"),
            ("unique", "0"),
            ("pair_emoji_0", "✅"),
            ("pair_label_0", "Kuralları okudum, kabul ediyorum"),
        ],
    ),
    (
        "🎮 Oyunlar",
        &[
            ("title", "Oyun rolleri"),
            ("description", "Oynadığın oyunları seç; o oyunun duyurularında etiketlenirsin."),
            ("mode", "reactions"),
            ("unique", "0"),
            ("pair_emoji_0", "🔫"),
            ("pair_label_0", "Valorant"),
            ("pair_emoji_1", "⛏️"),
            ("pair_label_1", "Minecraft"),
            ("pair_emoji_2", "⚽"),
            ("pair_label_2", "FC / FIFA"),
            ("pair_emoji_3", "🏆"),
            ("pair_label_3", "League of Legends"),
        ],
    ),
    (
        "🗺️ Bölgeler",
        &[
            ("title", "Hangi bölgedensin?"),
            ("description", "Yaşadığın bölgeyi seç; yakınındaki üyelerle tanış. Tek bölge seçilebilir."),
            ("mode", "dropdown"),
            ("unique", "1"),
            ("pair_emoji_0", "🌊"),
            ("pair_label_0", "Marmara"),
            ("pair_emoji_1", "🏛️"),
            ("pair_label_1", "Ege"),
            ("pair_emoji_2", "🌴"),
            ("pair_label_2", "Akdeniz"),
            ("pair_emoji_3", "🌾"),
            ("pair_label_3", "İç Anadolu"),
            ("pair_emoji_4", "🌲"),
            ("pair_label_4", "Karadeniz"),
            ("pair_emoji_5", "⛰️"),
            ("pair_label_5", "Doğu Anadolu"),
            ("pair_emoji_6", "☀️"),
            ("pair_label_6", "Güneydoğu Anadolu"),
            ("pair_emoji_7", "✈️"),
            ("pair_label_7", "Yurt dışı"),
        ],
    ),
    (
        "♈ Burçlar",
        &[
            ("title", "Burcun ne?"),
            ("description", "Burcunu seç; profilinde rolü görünsün. Tek burç seçilebilir."),
            ("mode", "dropdown"),
            ("unique", "1"),
            ("pair_emoji_0", "♈"),
            ("pair_label_0", "Koç"),
            ("pair_emoji_1", "♉"),
            ("pair_label_1", "Boğa"),
            ("pair_emoji_2", "♊"),
            ("pair_label_2", "İkizler"),
            ("pair_emoji_3", "♋"),
            ("pair_label_3", "Yengeç"),
            ("pair_emoji_4", "♌"),
            ("pair_label_4", "Aslan"),
            ("pair_emoji_5", "♍"),
            ("pair_label_5", "Başak"),
            ("pair_emoji_6", "♎"),
            ("pair_label_6", "Terazi"),
            ("pair_emoji_7", "♏"),
            ("pair_label_7", "Akrep"),
            ("pair_emoji_8", "♐"),
            ("pair_label_8", "Yay"),
            ("pair_emoji_9", "♑"),
            ("pair_label_9", "Oğlak"),
            ("pair_emoji_10", "♒"),
            ("pair_label_10", "Kova"),
            ("pair_emoji_11", "♓"),
            ("pair_label_11", "Balık"),
        ],
    ),
    (
        "🔓 Erişim",
        &[
            ("title", "Kanal erişimi"),
            ("description", "Görmek istediğin kanal gruplarını aç; istemediklerini kapatıp sunucuyu sadeleştir."),
            ("mode", "buttons"),
            ("unique", "0"),
            ("pair_emoji_0", "🎮"),
            ("pair_label_0", "Oyun kanalları"),
            ("pair_emoji_1", "🎵"),
            ("pair_label_1", "Müzik kanalları"),
            ("pair_emoji_2", "🎨"),
            ("pair_label_2", "Sanat kanalları"),
            ("pair_emoji_3", "💻"),
            ("pair_label_3", "Yazılım kanalları"),
            ("pair_emoji_4", "🔞"),
            ("pair_label_4", "Serbest sohbet (+18)"),
        ],
    ),
];

pub fn automation_templates() -> String {
    templates(
        "Bir şablona tıkla: aşağıdaki “yeni otomasyon” formu dolar. Kanal ve rol seçimlerini kendin yapıp Kaydet'e bas; tıklamak hiçbir şeyi kaydetmez. ▶ düğmesi şablonun nasıl çalışacağını kaydedilmiş bir demoyla gösterir.",
        AUTOMATION_TEMPLATES,
        true,
    )
}

pub fn role_menu_templates() -> String {
    templates(
        "Bir şablona tıkla: aşağıdaki “yeni rol menüsü” formu dolar. Kanalı ve her satırın rolünü kendin seçip Kaydet'e bas; tıklamak hiçbir şeyi göndermez.\
         <details><summary>Discord'da önce şunları ayarla</summary><ol>\
         <li>Sunucu Ayarları → Roller'de şablondaki her seçenek için bir rol oluştur (ör. Marmara, Koç). Rollere yetki verme.</li>\
         <li>Botun rolünü bu rollerin <b>üstüne</b> sürükle; bot yalnızca kendinden aşağıdaki rolleri verebilir.</li>\
         <li>Erişim menüsünde: her kanal grubunu (kategori) @everyone için gizle, ilgili role “Kanalı Görüntüle” izni ver.</li>\
         <li>Menünün gideceği kanalda botun 'Mesaj Gönder' ve 'Bağlantı Yerleştir' izni olsun.</li></ol></details>",
        ROLE_MENU_TEMPLATES,
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_use_known_fields_and_codes() {
        for (label, fields) in AUTOMATION_TEMPLATES {
            let get = |key: &str| fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            assert!(get("a_name").is_some(), "{label}");
            assert!(get("a_trigger").and_then(crate::automations::Trigger::from_code).is_some(), "{label}");
            assert!(fields.iter().all(|(k, _)| k.starts_with("a_")), "{label}");
        }
        for (label, fields) in ROLE_MENU_TEMPLATES {
            let get = |key: &str| fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            assert!(get("mode").and_then(crate::reaction_roles::Mode::from_code).is_some(), "{label}");
            let pairs = fields.iter().filter(|(k, _)| k.starts_with("pair_emoji_")).count();
            assert!((1..=crate::reaction_roles::MAX_PAIRS).contains(&pairs), "{label}");
        }
    }

    #[test]
    fn template_json_is_escaped_for_html() {
        let html = automation_templates();
        assert!(html.contains("data-doldur=\"{&quot;a_"), "{html}");
        assert!(!html.contains("data-doldur=\"{\""));
    }
}
