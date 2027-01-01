//! Gizlilik: herkese açık gizlilik metni (`/gizlilik`), üyenin kendi verisini silmesi, sunucu verisinin
//! silinmesi (sahip komutu ya da bot sunucudan çıkarıldıktan `PURGE_AFTER_DAYS` gün sonra otomatik).
//!
//! Silinmeyenler (bilerek): moderasyon kayıtları, yetkili gelen kutusu, notlar, karantina, biletler, itirazlar, başvurular,
//! öneriler — sunucunun güvenliği için tutulur; sunucu verisi silinince onlar da gider.

use std::time::Duration;

use poise::serenity_prelude::{self as serenity, GuildId, UserId};
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use tracing::{info, warn};

use crate::db::snowflake;

/// Bot sunucudan çıkarıldıktan sonra verinin silineceği gün.
pub const PURGE_AFTER_DAYS: i64 = 30;

/// Üyenin kişisel verisi (bütün sunucularda). `$1` = kullanıcı kimliği.
const USER_SQL: &[&str] = &[
    "DELETE FROM member_registrations WHERE user_id = $1",
    "UPDATE member_registrations SET staff_id = NULL WHERE staff_id = $1",
    "DELETE FROM animal_catches WHERE user_id = $1",
    "DELETE FROM animal_market WHERE seller_id = $1",
    "DELETE FROM music_listens WHERE user_id = $1",
    "DELETE FROM listenbrainz_links WHERE user_id = $1",
    "DELETE FROM rp_characters WHERE user_id = $1",
    "DELETE FROM appeal_tokens WHERE user_id = $1",
    "DELETE FROM birthdays WHERE user_id = $1",
    "DELETE FROM economy_inventory WHERE user_id = $1",
    "DELETE FROM economy_lottery WHERE user_id = $1",
    "DELETE FROM member_vouches WHERE user_id = $1 OR author_id = $1",
    "DELETE FROM staff_shifts WHERE user_id = $1",
    "DELETE FROM game_pets WHERE user_id = $1",
    "DELETE FROM game_farm_plots WHERE user_id = $1",
    "DELETE FROM game_gacha_cards WHERE user_id = $1",
    "DELETE FROM game_gacha_wishlist WHERE user_id = $1",
    "DELETE FROM game_clan_members WHERE user_id = $1",
    // Kurucunun klanı dağıtılır (üyelikler zincirleme silinir).
    "DELETE FROM game_clans WHERE owner_id = $1",
    "DELETE FROM economy_gamble_stats WHERE user_id = $1",
    "DELETE FROM economy_accounts WHERE user_id = $1",
    "DELETE FROM giveaway_entries WHERE user_id = $1",
    "DELETE FROM highlights WHERE user_id = $1",
    "DELETE FROM invite_joins WHERE user_id = $1",
    "DELETE FROM marriages WHERE user_a = $1 OR user_b = $1",
    "DELETE FROM user_timezones WHERE user_id = $1",
    "DELETE FROM member_achievements WHERE user_id = $1",
    "DELETE FROM member_prestige WHERE user_id = $1",
    "DELETE FROM member_profiles WHERE user_id = $1",
    "DELETE FROM member_xp WHERE user_id = $1",
    "DELETE FROM news_prefs WHERE user_id = $1",
    "DELETE FROM rank_cards WHERE user_id = $1",
    "DELETE FROM stock_holdings WHERE user_id = $1",
    "DELETE FROM suggestion_votes WHERE user_id = $1",
    "DELETE FROM user_playlists WHERE user_id = $1",
    "DELETE FROM member_daily_stats WHERE user_id = $1",
    "DELETE FROM member_voice_stats WHERE user_id = $1",
    "DELETE FROM verify_marks WHERE user_id = $1",
    // Şablon sunucunun yapısıdır, sunucuya kalır; yalnızca oluşturanın kimliği silinir.
    "UPDATE server_templates SET creator_id = NULL WHERE creator_id = $1",
    "UPDATE settings_history SET user_id = NULL WHERE user_id = $1",
    // Bekletilen otomasyon üyenin mesajını, hatırlatıcılar kendi yazdığı metni taşır.
    "DELETE FROM scheduled_tasks WHERE payload->>'kind' IN ('automation', 'reminder', 'direct_message') AND (payload->>'user_id')::BIGINT = $1",
];

/// Sunucunun bütün verisi. `$1` = sunucu kimliği. Sıra önemli: önce bağlı (alt) tablolar.
const GUILD_SQL: &[&str] = &[
    "DELETE FROM member_registrations WHERE guild_id = $1",
    "DELETE FROM guild_banners WHERE guild_id = $1",
    "DELETE FROM game_pets WHERE guild_id = $1",
    "DELETE FROM game_farm_plots WHERE guild_id = $1",
    "DELETE FROM game_gacha_cards WHERE guild_id = $1",
    "DELETE FROM game_gacha_wishlist WHERE guild_id = $1",
    "DELETE FROM game_clan_members WHERE guild_id = $1",
    "DELETE FROM game_clans WHERE guild_id = $1",
    "DELETE FROM economy_gamble_stats WHERE guild_id = $1",
    "DELETE FROM server_daily_stats WHERE guild_id = $1",
    "DELETE FROM channel_daily_stats WHERE guild_id = $1",
    "DELETE FROM member_daily_stats WHERE guild_id = $1",
    "DELETE FROM member_voice_stats WHERE guild_id = $1",
    "DELETE FROM giveaway_entries WHERE giveaway_id IN (SELECT id FROM giveaways WHERE guild_id = $1)",
    "DELETE FROM suggestion_votes WHERE suggestion_id IN (SELECT id FROM suggestions WHERE guild_id = $1)",
    "DELETE FROM applications WHERE guild_id = $1",
    "DELETE FROM economy_inventory WHERE guild_id = $1",
    "DELETE FROM economy_lottery WHERE guild_id = $1",
    "DELETE FROM shop_recipes WHERE guild_id = $1",
    "DELETE FROM member_vouches WHERE guild_id = $1",
    "DELETE FROM staff_shifts WHERE guild_id = $1",
    "DELETE FROM ai_channels WHERE guild_id = $1",
    "DELETE FROM animal_catches WHERE guild_id = $1",
    "DELETE FROM animal_market WHERE guild_id = $1",
    "DELETE FROM music_listens WHERE guild_id = $1",
    "DELETE FROM appeal_tokens WHERE guild_id = $1",
    "DELETE FROM automod_allowed_words WHERE guild_id = $1",
    "DELETE FROM automod_settings WHERE guild_id = $1",
    "DELETE FROM automod_words WHERE guild_id = $1",
    "DELETE FROM autoresponses WHERE guild_id = $1",
    "DELETE FROM ban_appeals WHERE guild_id = $1",
    "DELETE FROM birthdays WHERE guild_id = $1",
    "DELETE FROM economy_accounts WHERE guild_id = $1",
    "DELETE FROM guild_backups WHERE guild_id = $1",
    "DELETE FROM highlights WHERE guild_id = $1",
    "DELETE FROM invite_joins WHERE guild_id = $1",
    "DELETE FROM level_rewards WHERE guild_id = $1",
    "DELETE FROM marriages WHERE guild_id = $1",
    "DELETE FROM member_achievements WHERE guild_id = $1",
    "DELETE FROM member_prestige WHERE guild_id = $1",
    "DELETE FROM member_profiles WHERE guild_id = $1",
    "DELETE FROM member_xp WHERE guild_id = $1",
    "DELETE FROM mod_cases WHERE guild_id = $1",
    "DELETE FROM mod_notes WHERE guild_id = $1",
    "DELETE FROM news_prefs WHERE guild_id = $1",
    "DELETE FROM plugin_settings WHERE guild_id = $1",
    "DELETE FROM settings_history WHERE guild_id = $1",
    "DELETE FROM inbox_items WHERE guild_id = $1",
    "DELETE FROM quarantines WHERE guild_id = $1",
    "DELETE FROM rank_cards WHERE guild_id = $1",
    "DELETE FROM starboard_extra_posts WHERE guild_id = $1",
    "DELETE FROM starboard_posts WHERE guild_id = $1",
    "DELETE FROM stat_channels WHERE guild_id = $1",
    "DELETE FROM stock_holdings WHERE guild_id = $1",
    "DELETE FROM stream_subscriptions WHERE guild_id = $1",
    "DELETE FROM tags WHERE guild_id = $1",
    "DELETE FROM temp_voice_channels WHERE guild_id = $1",
    "DELETE FROM verify_marks WHERE guild_id = $1",
    "DELETE FROM ticket_settings WHERE guild_id = $1",
    "DELETE FROM tickets WHERE guild_id = $1",
    "DELETE FROM ticket_panels WHERE guild_id = $1",
    "DELETE FROM server_templates WHERE guild_id = $1",
    "DELETE FROM warn_punishments WHERE guild_id = $1",
    "DELETE FROM xp_exclusions WHERE guild_id = $1",
    "DELETE FROM youtube_subscriptions WHERE guild_id = $1",
    "DELETE FROM application_forms WHERE guild_id = $1",
    "DELETE FROM shop_items WHERE guild_id = $1",
    "DELETE FROM giveaways WHERE guild_id = $1",
    "DELETE FROM suggestions WHERE guild_id = $1",
    "DELETE FROM guild_settings WHERE guild_id = $1",
    "DELETE FROM scheduled_tasks WHERE payload->>'kind' = 'automation' AND (payload->>'guild_id')::BIGINT = $1",
];

/// Üyenin verisini siler; silinen satır sayısını döner. `guilds`: Redis'teki sunucu başına kayıtlar için.
pub async fn delete_user(db: &PgPool, redis: &ConnectionManager, guilds: &[GuildId], user: UserId) -> anyhow::Result<u64> {
    let id = snowflake(user.get())?;
    // Redis'te bekleyen sayaçlar silmeden sonra geri yazılmasın: önce tabloya iner, sonra hepsi silinir.
    crate::analytics::flush(db, redis).await?;
    let mut tx = db.begin().await?;
    let mut rows = 0;
    for sql in USER_SQL {
        rows += sqlx::query(*sql).bind(id).execute(&mut *tx).await?.rows_affected();
    }
    tx.commit().await?;
    rows += crate::backup::forget_author(db, user.get()).await?;
    crate::recording::forget_user(user).await;

    let now = serenity::Timestamp::now().unix_timestamp();
    let mut pipe = redis::pipe();
    for guild in guilds {
        let u = user.get();
        pipe.cmd("ZREM").arg(format!("xp:{guild}")).arg(u).ignore();
        for period in [crate::leveling::Period::Week, crate::leveling::Period::Month] {
            pipe.cmd("ZREM").arg(crate::leveling::period_key(*guild, period, now)).arg(u).ignore();
        }
        pipe.cmd("DEL").arg(format!("ach:{guild}:{u}")).arg(format!("rep:{guild}:{u}")).arg(format!("kalici-roller:{guild}:{u}")).ignore();
        pipe.cmd("HDEL").arg(format!("afk:{guild}")).arg(u).ignore();
        pipe.cmd("ZREM").arg(format!("katilim:{guild}")).arg(u).ignore();
        pipe.cmd("ZREM").arg(format!("klip:{guild}")).arg(format!("u:{u}")).ignore();
        crate::community::forget_afk(*guild, user);
        pipe.cmd("DEL").arg(crate::economy::items::forget_potion(*guild, user)).ignore();
    }
    let mut conn = redis.clone();
    pipe.query_async::<()>(&mut conn).await?;
    info!(user = %user, rows, "Üye verisi isteği üzerine silindi");
    Ok(rows)
}

/// Sunucunun bütün verisini siler (veritabanı + adında sunucu kimliği geçen Redis anahtarları).
pub async fn delete_guild(db: &PgPool, redis: &ConnectionManager, settings: &crate::settings::PluginSettings, guild: GuildId) -> anyhow::Result<u64> {
    let id = snowflake(guild.get())?;
    let mut tx = db.begin().await?;
    let mut rows = 0;
    for sql in GUILD_SQL {
        rows += sqlx::query(*sql).bind(id).execute(&mut *tx).await?.rows_affected();
    }
    crate::recording::forget_guild(guild).await;
    tx.commit().await?;
    settings.forget_guild(guild);
    crate::cache::guild_purged();

    // Sunucu kimliği 17-20 haneli; başka bir kimliğin parçası olarak geçme ihtimali yok sayılır.
    let mut conn = redis.clone();
    let mut cursor: u64 = 0;
    loop {
        let (next, keys): (u64, Vec<String>) =
            redis::cmd("SCAN").arg(cursor).arg("MATCH").arg(format!("*{guild}*")).arg("COUNT").arg(1000).query_async(&mut conn).await?;
        if !keys.is_empty() {
            redis::cmd("DEL").arg(&keys).query_async::<()>(&mut conn).await?;
        }
        if next == 0 {
            break;
        }
        cursor = next;
    }
    info!(guild = %guild, rows, "Sunucu verisi silindi");
    Ok(rows)
}

fn left_key(guild: GuildId) -> String {
    format!("ayrildi:{guild}")
}

/// Bot sunucudan çıkarıldı (sunucu çökmesi değil): silme sayacı başlar.
pub async fn on_removed(redis: &ConnectionManager, guild: GuildId) {
    let mut conn = redis.clone();
    let now = serenity::Timestamp::now().unix_timestamp();
    let _: redis::RedisResult<()> = redis::cmd("SET").arg(left_key(guild)).arg(now).arg("NX").query_async(&mut conn).await;
    info!(guild = %guild, days = PURGE_AFTER_DAYS, "Bot sunucudan çıkarıldı; geri eklenmezse veri silinecek");
}

/// Bot sunucuya (yeniden) girdi: silme iptal.
pub async fn on_present(redis: &ConnectionManager, guild: GuildId) {
    let mut conn = redis.clone();
    let _: redis::RedisResult<()> = redis::cmd("DEL").arg(left_key(guild)).query_async(&mut conn).await;
}

/// Günde bir, çıkarılalı `PURGE_AFTER_DAYS` gün olan sunucuların verisini siler.
pub fn spawn_purge(ctx: serenity::Context, db: PgPool, redis: ConnectionManager, settings: crate::settings::PluginSettings) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(24 * 3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            crate::supervise::round("çıkarılan sunucu verisi", Duration::from_secs(600), async {
                let mut conn = redis.clone();
                let keys: Vec<String> = redis::cmd("KEYS").arg("ayrildi:*").query_async(&mut conn).await.unwrap_or_default();
                let now = serenity::Timestamp::now().unix_timestamp();
                for key in keys {
                    let Some(guild) = key.strip_prefix("ayrildi:").and_then(|g| g.parse::<u64>().ok()).filter(|g| *g != 0).map(GuildId::new) else { continue };
                    let since: i64 = redis::cmd("GET").arg(&key).query_async(&mut conn).await.unwrap_or(now);
                    if now - since < PURGE_AFTER_DAYS * 86_400 || ctx.cache.guild(guild).is_some() {
                        continue;
                    }
                    // Anahtar adında sunucu kimliği geçtiği için `delete_guild` onu da siler.
                    if let Err(e) = delete_guild(&db, &redis, &settings, guild).await {
                        warn!(guild = %guild, error = ?e, "Çıkarılan sunucunun verisi silinemedi");
                    }
                }
                if let Err(e) = crate::panel::inbox::purge(&db).await {
                    warn!(error = ?e, "Gelen kutusunun eski kayıtları silinemedi");
                }
                if let Err(e) = crate::analytics::purge_old_stats(&db).await {
                    warn!(error = ?e, "Eski analitik verileri temizlenemedi");
                }
            })
            .await;
        }
    });
}

// ---------------------------------------------------------------- Gizlilik metni

pub const POLICY_TR: &str = "\
# AxBot Gizlilik Bildirimi

## Hangi veriler tutulur
- **Discord kimlikleri:** sunucu, kanal, rol ve kullanıcı kimlikleri (sayılar). Ad ve avatar saklanmaz; gerektiğinde Discord'dan okunur.
- **Etkinlik verileri:** XP ve seviye, ekonomi hesabı (cüzdan, banka, envanter, hisseler), başarımlar, prestij, itibar puanı, rütbe kartı ayarı, doğum günü ve saat dilimi (verirsen), kişisel çalma listeleri, rol yapma karakterlerin (ad, önek, avatar bağlantısı), ses kayıtlarında **Kayda katıl**'a bastıysan sesin (7 gün), AxBot'un çaldığı ve dinlediğin şarkılar (sanatçı, şarkı adı, zaman), haber tercihleri, vurgu kelimeleri, davetle gelme kaydı.
- **Moderasyon ve destek kayıtları:** uyarı, susturma, yasak gibi vakalar ve sebepleri, yetkili notları, karantina, biletler, ban itirazları, başvuru cevapları, öneriler.
- **Sunucu ayarları:** yöneticilerin bot ve panel üzerinden yaptığı ayarlar ve sunucu yapısı yedekleri (roller, kanallar, izinler; mesaj içeriği değil).

## Mesaj içerikleri
Mesajlar kalıcı olarak saklanmaz. İstisnalar:
- Sunucuda kayıt kanalı ve \"mesaj silindi\" kaydı ya da \"mesaj silindiğinde\" otomasyonu açıksa, silinen mesajı kayda yazabilmek ve otomasyonu çalıştırabilmek için mesajların bir kopyası **en fazla 6 saat** bellekte (Redis) tutulur.
- Yapay zekâ sohbetinde kanalın son mesajları, sohbetin devamı için **1 saat** tutulur.
- Otomatik moderasyon, spam ve tekrar tespiti için kısa süreli sayaçlar tutar (dakikalar).
- \"Yetkiliye bildir\" ile bildirilen ve otomatik moderasyona takılan mesajların bir kopyası, yetkililer kaydı kapatana kadar paneldeki gelen kutusunda durur (bildirimler en fazla **90 gün**, otomatik moderasyon kayıtları **7 gün**).
- Sunucu yöneticisi yedek alırken mesaj yedeğini seçerse, her metin kanalının **son 20 mesajı** (yazan, ad, avatar, içerik, ek bağlantıları) yedekte durur; yedek silinene kadar tutulur. `/bilgi verilerimi-sil` senin mesajlarını bütün yedeklerden de çıkarır.

## Web doğrulama
Sunucu web doğrulamayı açtıysa, doğrulama sayfası tarayıcına rastgele bir tanıtıcı çerez koyar. Çerezin ve IP adresinin **sunucuya özel, tuzlu özeti** (ham değer değil) **30 gün** tutulur; aynı tarayıcı ya da IP başka bir hesapla doğrulanırsa sunucu yetkililerine \"olası alt hesap\" uyarısı gider.

## Üçüncü taraflar
- Yapay zekâya yazdığın mesajlar cevap üretilmesi için yapay zekâ sağlayıcısına (NVIDIA NIM, yedek olarak Google Gemini) gönderilir.
- Müzik, arama ve bildirim özellikleri YouTube, Spotify, Twitch, Kick, Bluesky gibi servislerden herkese açık veri okur; bu servislere senin kişisel verin gönderilmez.
- `/fm bağla` ile ListenBrainz hesabını bağlarsan, AxBot'ta dinlediğin şarkıların sanatçı ve adı ListenBrainz'e gönderilir; verdiğin token yalnızca bunun için saklanır. `/fm kopar` ile durdurursun.
- Veriler satılmaz, reklam için kullanılmaz.

## Silme
- **Kendi verin:** `/bilgi verilerimi-sil` bütün sunuculardaki etkinlik verini siler. Moderasyon ve destek kayıtları sunucunun güvenliği için tutulur.
- **Sunucu verisi:** sunucu sahibi `/bilgi sunucu-verisini-sil` ile hepsini siler (bot sunucudan da çıkar). Bot sunucudan çıkarılırsa ve 30 gün içinde geri eklenmezse sunucunun bütün verisi otomatik silinir.
- Günlük veritabanı yedekleri 7 gün sonra silinir; silinen veri en geç bu sürede yedeklerden de kalkar.

## İletişim
Soruların için botun sahibine Discord üzerinden yazabilirsin.
";

pub const POLICY_EN: &str = "\
# AxBot Privacy Notice

## What is stored
- **Discord IDs:** server, channel, role and user IDs (numbers). Names and avatars are not stored; they are read from Discord when needed.
- **Activity data:** XP and levels, economy account (wallet, bank, inventory, shares), achievements, prestige, reputation, rank card style, birthday and time zone (if you set them), personal playlists, role-play characters (name, prefix, avatar link), songs AxBot played while you listened (artist, title, time), news preferences, highlight words, invite joins.
- **Moderation and support records:** cases such as warnings, timeouts and bans with their reasons, staff notes, quarantines, tickets, ban appeals, application answers, suggestions.
- **Server settings:** settings made by admins in the bot and the dashboard, and server structure backups (roles, channels, permissions; no message content).

## Message content
Messages are not stored permanently. Exceptions:
- If a server has a log channel with \"message deleted\" logging on or a \"message deleted\" automation, a copy of messages is kept in memory (Redis) for **at most 6 hours** so deleted messages can be logged and the automation can run.
- If a server admin includes messages when taking a backup, the **last 20 messages** of each text channel (author, name, avatar, content, attachment links) stay in the backup until it is deleted. `/info delete-my-data` also removes your messages from every backup.
- In AI chat, the channel's recent messages are kept for **1 hour** to continue the conversation.
- Auto-moderation keeps short-lived counters (minutes) for spam and repetition checks.
- A copy of messages reported to staff or caught by auto-moderation stays in the dashboard inbox until staff close the entry (reports for at most **90 days**, auto-moderation entries **7 days**).

## Web verification
If a server turns on web verification, the verification page sets a random ID cookie in your browser. A **salted, server-specific hash** of that cookie and of your IP address (not the raw values) is kept for **30 days**; if the same browser or IP verifies another account, the server's staff get a \"possible alt account\" alert.

## Third parties
- Messages you send to the AI are sent to the AI provider (NVIDIA NIM, Google Gemini as a fallback) to generate a reply.
- Music, search and notification features read public data from services such as YouTube, Spotify, Twitch, Kick and Bluesky; your personal data is not sent to them.
- If you link ListenBrainz with `/fm bağla`, the artist and title of songs you listen to on AxBot are sent to ListenBrainz; your token is stored only for this. `/fm kopar` stops it.
- Data is never sold or used for advertising.

## Deletion
- **Your data:** `/bilgi verilerimi-sil` deletes your activity data in every server. Moderation and support records are kept for server safety.
- **Server data:** the server owner can delete everything with `/bilgi sunucu-verisini-sil` (the bot also leaves). If the bot is removed and not re-added within 30 days, all server data is deleted automatically.
- Daily database backups are deleted after 7 days; deleted data leaves the backups within that time.

## Contact
For questions, message the bot owner on Discord.
";

/// Basit markdown (`#`, `##`, `- `, `**…**`, `` `…` ``) → HTML. Metin bizim sabitimiz; yine de kaçırılır.
pub fn policy_html(markdown: &str) -> String {
    let inline = |line: &str| {
        let mut out = String::new();
        let escaped = crate::web::escape(line);
        let mut bold = false;
        let mut code = false;
        let mut rest = escaped.as_str();
        while let Some(i) = rest.find(['*', '`']) {
            out.push_str(&rest[..i]);
            if rest[i..].starts_with("**") {
                out.push_str(if bold { "</b>" } else { "<b>" });
                bold = !bold;
                rest = &rest[i + 2..];
            } else if rest[i..].starts_with('`') {
                out.push_str(if code { "</code>" } else { "<code>" });
                code = !code;
                rest = &rest[i + 1..];
            } else {
                out.push('*');
                rest = &rest[i + 1..];
            }
        }
        out.push_str(rest);
        out
    };
    let mut html = String::new();
    let mut in_list = false;
    for line in markdown.lines() {
        let is_item = line.starts_with("- ");
        if in_list && !is_item {
            html.push_str("</ul>");
            in_list = false;
        }
        if let Some(h) = line.strip_prefix("## ") {
            html.push_str(&format!("<h2>{}</h2>", inline(h)));
        } else if let Some(h) = line.strip_prefix("# ") {
            html.push_str(&format!("<h1>{}</h1>", inline(h)));
        } else if let Some(item) = line.strip_prefix("- ") {
            if !in_list {
                html.push_str("<ul>");
                in_list = true;
            }
            html.push_str(&format!("<li>{}</li>", inline(item)));
        } else if !line.trim().is_empty() {
            html.push_str(&format!("<p>{}</p>", inline(line)));
        }
    }
    if in_list {
        html.push_str("</ul>");
    }
    html
}

/// `GET /gizlilik` (Türkçe) ve `GET /privacy` (İngilizce): oturumsuz, herkese açık.
pub async fn page_tr() -> axum::response::Html<String> {
    page(POLICY_TR, "tr", "<a href=\"/privacy\">English</a>")
}

pub async fn page_en() -> axum::response::Html<String> {
    page(POLICY_EN, "en", "<a href=\"/gizlilik\">Türkçe</a>")
}

fn page(markdown: &str, lang: &str, switch: &str) -> axum::response::Html<String> {
    axum::response::Html(format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>AxBot</title><style>body{{font-family:system-ui,sans-serif;max-width:760px;margin:0 auto;padding:16px;line-height:1.55;\
         background:#fff;color:#1d1d1f}}code{{background:#0001;padding:1px 4px;border-radius:4px}}\
         @media(prefers-color-scheme:dark){{body{{background:#17181c;color:#e6e6e6}}code{{background:#fff2}}a{{color:#8ab4ff}}}}</style></head>\
         <body><p style=\"text-align:right\">{switch}</p>{}</body></html>",
        policy_html(markdown)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_renders_without_raw_markup() {
        let html = policy_html("# Başlık\n- **kalın** ve `kod` <b>\nmetin");
        assert_eq!(html, "<h1>Başlık</h1><ul><li><b>kalın</b> ve <code>kod</code> &lt;b&gt;</li></ul><p>metin</p>");
        for text in [POLICY_TR, POLICY_EN] {
            let html = policy_html(text);
            assert!(!html.contains("**") && !html.contains('`'), "biçim işareti kaldı");
        }
    }

    /// Veritabanındaki her `guild_id` sütunlu tablo silme listesinde mi? (yeni tablo eklenince unutulmasın)
    #[tokio::test]
    #[ignore = "canlı veritabanı gerekir"]
    async fn live_guild_purge_covers_every_table() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let url = std::env::var("DATABASE_URL")?;
        let db = crate::db::connect(&crate::config::DatabaseConfig { url, max_connections: 2 }).await?;
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT table_name::text FROM information_schema.columns WHERE table_schema = 'public' AND column_name = 'guild_id' AND table_name NOT LIKE '\\_%'",
        )
        .fetch_all(&db)
        .await?;
        for table in tables {
            assert!(GUILD_SQL.iter().any(|sql| sql.contains(&format!("FROM {table} "))), "{table} silme listesinde yok");
        }
        // Silme SQL'i gerçekten çalışıyor mu: var olmayan sunucuda, geri alınan işlemde.
        let mut tx = db.begin().await?;
        for sql in GUILD_SQL {
            sqlx::query(*sql).bind(1_i64).execute(&mut *tx).await?;
        }
        for sql in USER_SQL {
            sqlx::query(*sql).bind(1_i64).execute(&mut *tx).await?;
        }
        tx.rollback().await?;
        Ok(())
    }

    /// Redis'te bekleyen sayaçlar, üye silindikten sonra tabloya geri yazılmaz (sahte sunucu 9404).
    #[tokio::test]
    #[ignore = "canlı veritabanı ve Redis gerekir"]
    async fn live_user_purge_covers_pending_counters() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let db = crate::db::connect(&crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 }).await?;
        let redis = crate::cache::connect(&std::env::var("REDIS_URL")?).await?;
        let (guild, user) = (GuildId::new(9404), UserId::new(94_041));
        crate::analytics::record_voice_minute(&redis, guild, serenity::ChannelId::new(1), user, 5).await;
        delete_user(&db, &redis, &[guild], user).await?;
        crate::analytics::flush(&db, &redis).await?;
        for table in ["member_daily_stats", "member_voice_stats"] {
            let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table} WHERE user_id = 94041"))).fetch_one(&db).await?;
            assert_eq!(left, 0, "{table}");
        }
        for table in ["server_daily_stats", "channel_daily_stats"] {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE guild_id = 9404"))).execute(&db).await?;
        }
        Ok(())
    }
}
