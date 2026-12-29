//! Panel: Otomasyon ve Başarımlar eklentilerinin formları.

use std::fmt::Write as _;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use poise::serenity_prelude::{ChannelId, GuildId, RoleId};
use serde::Deserialize;
use tracing::warn;

use super::auth;
use super::can_manage;
use super::plugins::{checkbox, checklist, field, message_editor, message_editor_as, section, Preview, textarea, Input, Options, Tabs};
use crate::achievements::{self, AchievementSettings, Definition, Kind, DEFAULTS};
use crate::automations::{self, Attach, Automation, AutomationSettings, Cmp, KeywordMode, Trigger};
use crate::reaction_roles::emoji_key;
use crate::web::{escape, WebState};

fn text_input(name: &str, placeholder: &str, max: usize) -> String {
    format!("<input type=\"text\" class=\"wide\" name=\"{name}\" maxlength=\"{max}\" placeholder=\"{}\">", escape(placeholder))
}

fn short(input: &Input<'_>, key: &str, max: usize) -> Result<Option<String>, &'static str> {
    let raw = input.raw(key);
    if raw.chars().count() > max {
        return Err("metin");
    }
    Ok((!raw.is_empty()).then(|| raw.to_owned()))
}

/// İsteğe bağlı emoji alanı: doluysa geçerli olmalı.
fn emoji(input: &Input<'_>, key: &str) -> Result<Option<String>, &'static str> {
    match short(input, key, 64)? {
        Some(raw) if emoji_key(&raw).is_none() => Err("emoji"),
        other => Ok(other),
    }
}

/// Kimliği `allowed` listesinde olan isteğe bağlı seçim.
fn pick(input: &Input<'_>, key: &str, allowed: &[(u64, String)], error: &'static str) -> Result<Option<u64>, &'static str> {
    input.id(key, allowed, error)
}

// ---------------------------------------------------------------- Otomasyon

/// Kuralın ne yaptığının kısa özeti (liste için).
fn summary(a: &Automation, options: &Options) -> String {
    let mut parts = Vec::new();
    if a.message.is_some() {
        parts.push("mesaj gönderir".to_owned());
    }
    if a.dm.is_some() {
        parts.push("özelden yazar".to_owned());
    }
    if !a.add_roles.is_empty() {
        parts.push(format!("{} rol verir", a.add_roles.len()));
    }
    if !a.remove_roles.is_empty() {
        parts.push(format!("{} rol alır", a.remove_roles.len()));
    }
    if a.react.is_some() {
        parts.push("tepki ekler".to_owned());
    }
    if a.thread_name.is_some() {
        parts.push("alt başlık açar".to_owned());
    }
    if a.delete_message {
        parts.push("mesajı siler".to_owned());
    }
    if a.webhook_url.is_some() {
        parts.push("webhook tetikler".to_owned());
    }
    for (kind, label, _, preview) in a.extra_actions() {
        parts.push(if kind == "wait" { preview.to_lowercase() } else { label.to_lowercase() });
    }
    let mut conditions = Vec::new();
    if let Some(time) = &a.schedule_time {
        conditions.push(format!("saat {time}"));
    }
    if a.any {
        conditions.push("koşullardan biri yeter".to_owned());
    }
    if let Some(keyword) = &a.keyword {
        conditions.push(format!("\"{keyword}\" geçerse"));
    }
    if let Some(streamer) = &a.streamer {
        conditions.push(format!("yayıncı/platform: \"{streamer}\""));
    }
    if let Some(channel) = a.channel {
        let name = options.channels.iter().find(|(id, _)| *id == channel).map_or("silinmiş kanal", |(_, name)| name.as_str());
        conditions.push(format!("#{name} kanalında"));
    }
    if let Some(role) = a.role {
        let name = options.all_roles.iter().find(|(id, _)| *id == role).map_or("silinmiş rol", |(_, name)| name.as_str());
        conditions.push(format!("@{name} rolüyle"));
    }
    if let Some(emoji) = &a.emoji {
        conditions.push(format!("{emoji} tepkisiyle"));
    }
    if conditions.is_empty() {
        parts.join(", ")
    } else {
        format!("{} → {}", conditions.join(", "), parts.join(", "))
    }
}

pub async fn automation_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let settings = state.settings.get::<AutomationSettings>(&state.db, guild_id).await?;
    let mut list = String::new();
    if settings.automations.is_empty() {
        list.push_str("<p class=\"note\">Henüz otomasyon kuralı oluşturulmadı. Aşağıdaki formdan yeni bir kural ekleyebilirsin.</p>");
    } else {
        list.push_str("<div class=\"auto-cards\" style=\"display:grid;gap:12px;margin-bottom:18px;\">");
        for a in &settings.automations {
            let status_badge = if a.enabled {
                "<span style=\"display:inline-block;padding:2px 8px;border-radius:10px;font-size:0.75em;background:var(--ok);color:var(--on-accent);font-weight:600;\">Açık</span>"
            } else {
                "<span style=\"display:inline-block;padding:2px 8px;border-radius:10px;font-size:0.75em;background:var(--chip);color:var(--text);font-weight:600;\">Kapalı</span>"
            };
            let _ = write!(
                list,
                "<div class=\"auto-card\" style=\"background:color-mix(in srgb, var(--text) 2%, transparent);border:1px solid color-mix(in srgb, var(--text) 8%, transparent);border-radius:8px;padding:12px 16px;\">\
                   <div style=\"display:flex;justify-content:space-between;align-items:center;margin-bottom:8px;\">\
                     <div style=\"display:flex;align-items:center;gap:8px;\">\
                       {status_badge}\
                       <strong style=\"font-size:1.05em;\">{}</strong>\
                     </div>\
                     <div style=\"display:flex;gap:12px;align-items:center;\">\
                       <button type=\"button\" data-dryrun-toggle=\"{id}\" aria-expanded=\"false\" aria-controls=\"dryrun-box-{id}\" style=\"background:color-mix(in srgb, var(--accent) 15%, transparent);border:1px solid color-mix(in srgb, var(--accent) 40%, transparent);color:var(--accent);padding:3px 10px;border-radius:6px;font-size:0.85em;cursor:pointer;font-weight:600;\">🧪 Test Et (Dry-Run)</button>\
                       <label style=\"display:flex;align-items:center;gap:6px;cursor:pointer;font-size:0.9em;\">\
                         <input type=\"checkbox\" name=\"auto_on\" value=\"{id}\"{}>\
                         <span>Aktif</span>\
                       </label>\
                       <label style=\"display:flex;align-items:center;gap:6px;cursor:pointer;color:var(--err);font-size:0.9em;\">\
                         <input type=\"checkbox\" name=\"auto_del\" value=\"{id}\">\
                         <span>Sil</span>\
                       </label>\
                     </div>\
                   </div>\
                   <div style=\"display:flex;flex-wrap:wrap;gap:6px;font-size:0.85em;color:var(--muted);\">\
                     <span style=\"background:color-mix(in srgb, var(--accent) 20%, transparent);color:var(--accent);padding:2px 8px;border-radius:4px;font-weight:600;\">⚡ {}</span>\
                     <span>➔</span>\
                     <span>{}</span>\
                   </div>\
                   <div id=\"dryrun-box-{id}\" hidden style=\"margin-top:12px;padding:12px;background:var(--sunken);border:1px solid color-mix(in srgb, var(--text) 8%, transparent);border-radius:6px;\">\
                     <div style=\"display:flex;justify-content:space-between;align-items:center;margin-bottom:8px;\">\
                       <strong style=\"font-size:0.95em;\">Simülasyon Girdileri (Canlı Yan Etki Yoktur)</strong>\
                       <button type=\"button\" data-dryrun=\"{id}\" data-trigger=\"{trigger_code}\" data-guild=\"{guild_id}\" style=\"background:var(--accent);color:var(--on-accent);border:none;padding:4px 12px;border-radius:4px;cursor:pointer;font-size:0.85em;font-weight:600;\">Simülasyonu Çalıştır</button>\
                     </div>\
                     <div style=\"display:grid;grid-template-columns:repeat(auto-fit, minmax(180px, 1fr));gap:8px;font-size:0.85em;\">\
                       <div>\
                         <label for=\"dr-content-{id}\" style=\"display:block;color:var(--muted);margin-bottom:2px;\">Mesaj / İsim</label>\
                         <input type=\"text\" id=\"dr-content-{id}\" placeholder=\"Örnek mesaj veya içerik\" style=\"width:100%;box-sizing:border-box;padding:4px 8px;background:color-mix(in srgb, var(--text) 5%, transparent);border:1px solid color-mix(in srgb, var(--text) 10%, transparent);color:var(--text-strong);border-radius:4px;\">\
                       </div>\
                       <div>\
                         <label for=\"dr-streamer-{id}\" style=\"display:block;color:var(--muted);margin-bottom:2px;\">Yayıncı / Platform</label>\
                         <input type=\"text\" id=\"dr-streamer-{id}\" placeholder=\"elraenn veya twitch\" style=\"width:100%;box-sizing:border-box;padding:4px 8px;background:color-mix(in srgb, var(--text) 5%, transparent);border:1px solid color-mix(in srgb, var(--text) 10%, transparent);color:var(--text-strong);border-radius:4px;\">\
                       </div>\
                       <div>\
                         <label for=\"dr-title-{id}\" style=\"display:block;color:var(--muted);margin-bottom:2px;\">Yayın Başlığı</label>\
                         <input type=\"text\" id=\"dr-title-{id}\" placeholder=\"Canlı Yayın Başlığı\" style=\"width:100%;box-sizing:border-box;padding:4px 8px;background:color-mix(in srgb, var(--text) 5%, transparent);border:1px solid color-mix(in srgb, var(--text) 10%, transparent);color:var(--text-strong);border-radius:4px;\">\
                       </div>\
                     </div>\
                     <div style=\"margin-top:8px;display:flex;align-items:center;gap:6px;font-size:0.85em;color:var(--muted);\">\
                       <input type=\"checkbox\" id=\"dr-probe-{id}\">\
                       <label for=\"dr-probe-{id}\" style=\"cursor:pointer;\">Webhook uç noktasını canlı yokla (Probe POST, 4sn timeout)</label>\
                     </div>\
                     <div id=\"dr-res-{id}\" role=\"status\" aria-live=\"polite\" hidden style=\"margin-top:10px;\"></div>\
                   </div>\
                 </div>",
                escape(&a.name),
                if a.enabled { " checked" } else { "" },
                a.trigger.label(),
                escape(&summary(a, options)),
                id = a.id,
                trigger_code = a.trigger.code(),
                guild_id = guild_id.get()
            );
        }
        list.push_str("</div>");
    }
    let mut out = section("Otomasyonlar", list);

    let mut triggers = String::from("<select name=\"a_trigger\">");
    for (_, code, label) in Trigger::ALL {
        let _ = write!(triggers, "<option value=\"{code}\">{label}</option>");
    }
    triggers.push_str("</select>");
    out.push_str(&section(
        "Yeni otomasyon",
        field("Ad", &text_input("a_name", "Soru kanalında alt başlık aç", 60), "Boş bırakırsan yeni otomasyon oluşturulmaz.")
            + &field("Ne zaman çalışsın?", &triggers, "")
            + "<h4>Koşullar (boş bıraktığın aranmaz)</h4>"
            + &field("Mesaj şunu içersin", &text_input("a_keyword", "örn. nasıl", 100), "Sadece \"Mesaj gönderildiğinde\" için. Büyük/küçük harf fark etmez.")
            + &field("Sadece bu kanalda", &options.channel_select("a_channel", None), "")
            + &field(
                "Rol",
                &Options::select("a_role", &options.all_roles, "@ ", None, "— Fark etmez —"),
                "Mesaj ve tepkide: üyede bu rol olmalı. Rol verildiğinde/alındığında: verilen ya da alınan rol bu olmalı.",
            )
            + &field("Tepki emojisi", "<input type=\"text\" name=\"a_emoji\" maxlength=\"64\" placeholder=\"⭐\">", "Sadece \"Mesaja tepki eklendiğinde\" için.")
            + &field("Yayıncı veya Platform", &text_input("a_streamer", "örn. elraenn veya twitch", 100), "Yayın açıldığında/kapandığında için yayıncı adı veya platform (twitch, kick). Boş bırakılırsa tüm yayınlar.")
            + "<h4>Eylemler (en az biri)</h4>"
            + &field(
                "Mesaj gönder",
                &message_editor("a_message", None, "Hoş geldin {kullanıcı}!", super::plugins::MESSAGE_MAX, &["{kullanıcı}", "{isim}", "{sunucu}", "{kanal}", "{rol}", "{mesaj}"]),
                &format!("Değişkenler: <code>{{kullanıcı}}</code>, <code>{{isim}}</code>, <code>{{sunucu}}</code>, <code>{{kanal}}</code>, <code>{{rol}}</code>, <code>{{mesaj}}</code>, <code>{{yayinci}}</code>, <code>{{baslik}}</code>.<br>{}", super::plugins::SCRIPT_HINT),
            )
            + &field(
                "Mesajın gideceği kanal",
                &Options::select("a_message_channel", &options.channels, "# ", None, "— Olayın olduğu kanal —"),
                "Üye girişi/çıkışı, rol ve yayın olaylarında bir kanal seçmelisin.",
            )
            + &checkbox("a_ping", false, "Mesajdaki rol etiketleri bildirim göndersin")
            + &field("Üyeye özelden yaz", &message_editor_as(Preview::Dm, "a_dm", None, "", super::plugins::MESSAGE_MAX, &["{kullanıcı}", "{isim}", "{sunucu}"]), "")
            + "<h4>Verilecek roller</h4>"
            + &checklist("a_add_role", &options.roles, "@ ", &[])
            + "<h4>Alınacak roller</h4>"
            + &checklist("a_remove_role", &options.roles, "@ ", &[])
            + "<h4>Tetikleyen mesaja (sadece mesaj tetikleyicisinde)</h4>"
            + &field("Tepki ekle", "<input type=\"text\" name=\"a_react\" maxlength=\"64\" placeholder=\"👀\">", "")
            + &field("Alt başlık aç (başlık adı)", &text_input("a_thread", "{isim} sorusu", 100), "")
            + &checkbox("a_delete", false, "Mesajı sil")
            + "<details class=\"box\"><summary><b>Ek koşullar</b> (Otomasyon 2.0)</summary>"
            + &field("Metin karşılaştırması", &mode_select(), "Mesaj, düzenleme, silme, düğme (düğme yazısı), seviye (yeni seviye, örn. <code>10</code>) ve başarım (başarım adı) tetikleyicilerinde metin koşulu böyle karşılaştırılır.")
            + &checkbox("a_any", false, "Koşullardan biri yeterli olsun (\"veya\"; varsayılan: hepsi sağlanmalı)")
            + &field("Mesaj eki", &code_select("a_attachment", &Attach::ALL.map(|(_, c, l)| (c, l)), "— Fark etmez —"), "")
            + &field("Cevap mesajı", &code_select("a_reply_only", &[("yes", "Yalnız cevaplar"), ("no", "Cevap olmayanlar")], "— Fark etmez —"), "")
            + &field(
                "Tepki sayısı",
                &format!("{} <input type=\"number\" name=\"a_reaction_count\" min=\"0\" max=\"1000\" style=\"width:90px\">", code_select("a_reaction_cmp", &Cmp::ALL.map(|(_, c, l)| (c, l)), "— Yok —")),
                "Tepki tetikleyicisinde o emojinin mesajdaki toplam sayısı (örn. 📌 &gt; 4 → sabitle).",
            )
            + &field("Kategori", &Options::select("a_category", &options.categories, "", None, "— Fark etmez —"), "Olay bu kategorideki bir kanalda olmalı.")
            + "<h4>Üyede bu rollerin hepsi olsun</h4>"
            + &checklist("a_roles_all", &options.all_roles, "@ ", &[])
            + "<h4>Üyede bu rollerin hiçbiri olmasın</h4>"
            + &checklist("a_roles_none", &options.all_roles, "@ ", &[])
            + &field("Yalnız bu üyeler", &text_input("a_users", "kullanıcı kimlikleri, virgülle", 400), "Kimlik ya da &lt;@etiket&gt;; boşsa herkes.")
            + &field("En az hesap yaşı (gün)", "<input type=\"number\" name=\"a_account_days\" min=\"0\" max=\"3650\">", "")
            + &field("Sunucuda en az (gün)", "<input type=\"number\" name=\"a_member_days\" min=\"0\" max=\"3650\">", "")
            + "<h4>Zamanlı tetikleyici</h4>"
            + &field("Saat (Türkiye)", "<input type=\"time\" name=\"a_time\">", "Sadece \"Belirli saatte\" için. Mesajın gideceği kanalı seçmelisin.")
            + &checklist("a_days", &weekdays(), "", &[])
            + "<p class=\"note\">Gün seçmezsen her gün çalışır.</p></details>"
            + "<details class=\"box\"><summary><b>Ek eylemler</b> (Otomasyon 2.0)</summary>"
            + &field("Mesaja düğme ekle", &text_input("a_button", "Rolü al", 80), "Gönderilen mesajın altına düğme koyar. Basılınca \"Otomasyon düğmesine basıldığında\" kuralları çalışır; metin koşuluna düğme yazısını yaz.")
            + &field("Tetikleyen mesaja cevap ver", &textarea("a_reply", None, "Teşekkürler {kullanıcı}!"), "")
            + &field("Yalnız tıklayana görünen cevap", &textarea("a_ephemeral", None, "Rolün verildi."), "Sadece düğme tetikleyicisinde.")
            + &field("XP ver (eksi: al)", "<input type=\"number\" name=\"a_xp\" min=\"-100000\" max=\"100000\">", "")
            + &field("Para ver (eksi: al)", "<input type=\"number\" name=\"a_money\" min=\"-1000000\" max=\"1000000\">", "")
            + &checkbox("a_reward_author", false, "XP / parayı tepki alan mesajın sahibine ver (tepki tetikleyicisi; kendi mesajına tepki sayılmaz)")
            + &checkbox("a_pin", false, "Tetikleyen mesajı sabitle")
            + &field("Mesajı şu kanala kopyala", &Options::select("a_copy_to", &options.channels, "# ", None, "— Kopyalama —"), "Alıntı embed'i olarak (yazar, içerik, bağlantı).")
            + &checkbox("a_unreact", false, "Eklenen tepkiyi kaldır (tepki tetikleyicisi)")
            + &field("Üyeyi alt başlığa ekle", &text_input("a_thread_add", "alt başlık kimliği", 20), "")
            + &field("Takma ada önek ekle", &text_input("a_nick_add", "[VIP] ", 16), "")
            + &field("Takma addan önek kaldır", &text_input("a_nick_remove", "[VIP] ", 16), "")
            + &field("Sustur (dakika)", "<input type=\"number\" name=\"a_timeout\" min=\"0\" max=\"40320\">", "En fazla 28 gün.")
            + &field("Eylemleri beklet (dakika)", "<input type=\"number\" name=\"a_delay\" min=\"0\" max=\"1440\">", "En fazla 24 saat. Bot yeniden başlasa da yapılır.")
            + "</details>"
            + "<h4>Dış Ağ / Yerel Webhook Eylemi</h4>"
            + &field("Webhook Hedef URL", &text_input("a_webhook_url", "https://api.ornek.com/webhook veya http://127.0.0.1:8080/hook", 300), "Tetiklendiğinde HTTP POST isteği gönderilecek hedef uç nokta.")
            + &field("Webhook Gizli Anahtarı / Token", &text_input("a_webhook_secret", "opsiyonel token veya secret", 120), "Authorization: Bearer &lt;secret&gt; ve x-webhook-secret başlıklarına eklenir.")
            + &field("Özel JSON Payload (Opsiyonel)", &textarea("a_webhook_payload", None, ""), "Boş bırakılırsa standart olay özeti JSON olarak gönderilir.")
            + &checkbox("a_allow_localhost", false, "Yerel hedeflere (127.0.0.1 / localhost) izin ver (yalnız bot sahibi)")
            + "<p class=\"note\">Örnekler: <b>Karşılayıcı</b> — \"Üye sunucuya katıldığında\" + mesaj. <b>Alt başlık</b> — \"Mesaj gönderildiğinde\" + kanal + \
               \"Alt başlık aç\". <b>Rol duyurusu</b> — \"Üyeye rol verildiğinde\" + rol + mesaj. <b>Yayın Bildirimi / Webhook</b> — \"Yayın açıldığında\" + webhook veya mesaj.</p>",
    ));
    Ok((out, settings.automations.iter().any(|a| a.enabled)))
}

fn code_select(name: &str, items: &[(&str, &str)], none: &str) -> String {
    let mut out = format!("<select name=\"{name}\"><option value=\"\">{none}</option>");
    for (code, label) in items {
        let _ = write!(out, "<option value=\"{code}\">{}</option>", escape(label));
    }
    out + "</select>"
}

fn mode_select() -> String {
    let mut out = String::from("<select name=\"a_keyword_mode\">");
    for (_, code, label) in KeywordMode::ALL {
        let _ = write!(out, "<option value=\"{code}\">Metin {label}</option>");
    }
    out + "</select>"
}

fn weekdays() -> Vec<(u64, String)> {
    ["Pzt", "Sal", "Çar", "Per", "Cum", "Cmt", "Paz"].iter().zip(1u64..).map(|(name, n)| (n, (*name).to_owned())).collect()
}

/// Eksi olabilen sayı; boşsa 0.
fn signed(input: &Input<'_>, key: &str, max: i64) -> Result<i64, &'static str> {
    let raw = input.raw(key);
    if raw.is_empty() {
        return Ok(0);
    }
    let value: i64 = raw.parse().map_err(|_| "sayi")?;
    (-max..=max).contains(&value).then_some(value).ok_or("sayi")
}

fn optional_days(input: &Input<'_>, key: &str) -> Result<Option<u32>, &'static str> {
    if input.raw(key).is_empty() {
        Ok(None)
    } else {
        input.number(key, 0, 3650).map(Some)
    }
}

/// "123, <@456>" → kimlikler.
fn user_ids(raw: &str) -> Result<Vec<u64>, &'static str> {
    raw.split([',', ' ', '\n'])
        .map(|part| part.trim().trim_start_matches("<@").trim_start_matches('!').trim_end_matches('>'))
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u64>().ok().filter(|id| *id > 0).ok_or("uye"))
        .collect()
}

/// G8 alanları formdan.
fn parse_extras(input: &Input<'_>, a: &mut Automation) -> Result<(), &'static str> {
    let code = |key: &str| input.raw(key);
    a.any = input.checked("a_any");
    a.keyword_mode = KeywordMode::ALL.iter().find(|(_, c, _)| *c == code("a_keyword_mode")).map_or(KeywordMode::Contains, |(m, ..)| *m);
    a.attachment = Attach::ALL.iter().find(|(_, c, _)| *c == code("a_attachment")).map(|(k, ..)| *k);
    a.is_reply = match code("a_reply_only") {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    };
    a.reaction_cmp = Cmp::ALL.iter().find(|(_, c, _)| *c == code("a_reaction_cmp")).map(|(k, ..)| *k);
    a.reaction_count = optional_number(input, "a_reaction_count", 1000)?;
    a.category = pick(input, "a_category", &input.options.categories, "kanal")?;
    a.roles_all = input.ids("a_roles_all", &input.options.all_roles, "rol")?;
    a.roles_none = input.ids("a_roles_none", &input.options.all_roles, "rol")?;
    a.users = user_ids(code("a_users"))?;
    a.min_account_days = optional_days(input, "a_account_days")?;
    a.min_member_days = optional_days(input, "a_member_days")?;
    a.schedule_time = short(input, "a_time", 5)?;
    if a.schedule_time.as_deref().is_some_and(|t| automations::parse_time(t).is_none()) {
        return Err("saat");
    }
    a.schedule_days = input.ids("a_days", &weekdays(), "hata")?.into_iter().filter_map(|d| u8::try_from(d).ok()).collect();
    if a.trigger == Trigger::Scheduled && a.schedule_time.is_none() {
        return Err(input.at("a_time", "saat"));
    }
    a.button_label = short(input, "a_button", 80)?;
    a.reply = input.text("a_reply")?;
    a.ephemeral = input.text("a_ephemeral")?;
    a.xp = signed(input, "a_xp", 100_000)?;
    a.money = signed(input, "a_money", 1_000_000)?;
    a.reward_author = input.checked("a_reward_author");
    a.pin = input.checked("a_pin");
    a.copy_to = pick(input, "a_copy_to", &input.options.channels, "kanal")?;
    a.remove_reaction = input.checked("a_unreact");
    a.thread_add = match short(input, "a_thread_add", 20)? {
        Some(raw) => Some(raw.parse::<u64>().ok().filter(|id| *id > 0).ok_or("kanal")?),
        None => None,
    };
    a.nick_add = short(input, "a_nick_add", 16)?;
    a.nick_remove = short(input, "a_nick_remove", 16)?;
    a.timeout_minutes = optional_number(input, "a_timeout", automations::MAX_TIMEOUT_MINUTES)?;
    a.delay_minutes = optional_number(input, "a_delay", automations::MAX_DELAY_MINUTES)?;
    Ok(())
}

/// Formdaki yeni otomasyon (ad boşsa `None`).
fn parse_automation(input: &Input<'_>, id: u32) -> Result<Option<Automation>, &'static str> {
    let Some(name) = short(input, "a_name", 60)? else {
        return Ok(None);
    };
    let trigger = Trigger::from_code(input.raw("a_trigger")).ok_or("hata")?;
    // Yerel adres botun çalıştığı makinedir: sunucu yöneticisi oradaki servislere istek attıramaz.
    let allow_localhost = input.bot_owner && input.checked("a_allow_localhost");
    let webhook_url = short(input, "a_webhook_url", 300)?;
    if let Some(ref raw_url) = webhook_url {
        automations::validate_webhook_url(raw_url, allow_localhost).map_err(|_| "webhook_url")?;
    }
    let webhook_secret = short(input, "a_webhook_secret", 120)?;
    let webhook_payload = input.text("a_webhook_payload")?;
    let streamer = short(input, "a_streamer", 100)?;

    let automation = Automation {
        id,
        name,
        enabled: true,
        trigger,
        keyword: short(input, "a_keyword", 100)?,
        channel: input.channel("a_channel")?.map(ChannelId::get),
        role: pick(input, "a_role", &input.options.all_roles, "rol")?,
        emoji: emoji(input, "a_emoji")?,
        streamer,
        message: input.text("a_message")?,
        message_channel: pick(input, "a_message_channel", &input.options.channels, "kanal")?,
        dm: input.text("a_dm")?,
        add_roles: input.ids("a_add_role", &input.options.roles, "rol")?,
        remove_roles: input.ids("a_remove_role", &input.options.roles, "rol")?,
        react: emoji(input, "a_react")?,
        delete_message: input.checked("a_delete"),
        thread_name: short(input, "a_thread", 100)?,
        ping_roles: input.checked("a_ping"),
        webhook_url,
        webhook_secret,
        webhook_payload,
        allow_localhost,
        ..Automation::default()
    };
    let mut automation = automation;
    parse_extras(input, &mut automation)?;
    if !automation.has_action() {
        return Err(input.at("", "bos"));
    }
    // Kanalsız olaylarda (giriş, çıkış, rol, yayın, zamanlı) mesaj gönderilecekse hedef kanal belli olmalı.
    if (trigger.channelless() && automation.message.is_some() || trigger == Trigger::Scheduled) && automation.message_channel.is_none() {
        return Err(input.at("a_message_channel", "kanal"));
    }
    Ok(Some(automation))
}

pub async fn automation_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Panel: otomasyon kaydedilemedi");
        "hata"
    };
    let numbers = |key: &str| -> Result<Vec<u32>, &'static str> { input.all(key).into_iter().map(|raw| raw.parse().map_err(|_| "hata")).collect() };
    let (removed, on) = (numbers("auto_del")?, numbers("auto_on")?);
    let new = parse_automation(input, 0)?;
    let saved = state.settings.try_update(&state.db, guild_id, |settings: &mut AutomationSettings| {
        let id = settings.next_id();
        settings.automations.retain(|a| !removed.contains(&a.id));
        for automation in &mut settings.automations {
            automation.enabled = on.contains(&automation.id);
        }
        if let Some(automation) = new {
            if settings.automations.len() >= automations::MAX_AUTOMATIONS {
                return Err("limit");
            }
            settings.automations.push(Automation { id, ..automation });
        }
        Ok(())
    });
    saved.await.map_err(failed)?
}

#[derive(Debug, Deserialize)]
pub struct DryRunRequest {
    pub automation_id: Option<u32>,
    pub draft: Option<Automation>,
    #[serde(default)]
    pub input: automations::DryRunInput,
}

pub async fn dry_run_handler(
    State(state): State<WebState>,
    Path(guild_str): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<DryRunRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    let Some(session) = auth::session(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let Some(guild_id) = guild_str.parse::<u64>().ok().filter(|g| *g != 0).map(GuildId::new) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    // Webhook yoklaması dışarıya istek atar: oturumun CSRF anahtarı başlıkta olmalı.
    if headers.get("x-csrf").and_then(|v| v.to_str().ok()) != Some(session.csrf.as_str()) || !can_manage(&state, session.user, guild_id).await {
        return Err(StatusCode::FORBIDDEN);
    }

    let automation = if let Some(mut draft) = payload.draft {
        draft.allow_localhost &= state.panel.is_owner(session.user);
        draft
    } else if let Some(id) = payload.automation_id {
        let Ok(settings) = state.settings.get::<AutomationSettings>(&state.db, guild_id).await else {
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let Some(found) = settings.automations.iter().find(|a| a.id == id).cloned() else {
            return Err(StatusCode::NOT_FOUND);
        };
        found
    } else {
        return Err(StatusCode::BAD_REQUEST);
    };

    let mut input = payload.input;
    if input.guild_name.is_none() {
        input.guild_name = state.cache.guild(guild_id).map(|g| g.name.clone());
    }

    let report = automation.evaluate_dry_run(&input, Some(&state.http_client)).await;
    Ok(Json(report))
}

// ---------------------------------------------------------------- Başarımlar

pub async fn achievement_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let settings = state.settings.get::<AchievementSettings>(&state.db, guild_id).await?;
    let mut tabs = Tabs::default();
    let public = format!(
        "Herkese açık başarım sayfası (<a href=\"/basarimlar/{guild_id}\" target=\"_blank\" rel=\"noopener\">/basarimlar/{guild_id}</a>): genel ilerleme, en nadir başarımlar, üye sayfaları"
    );
    tabs.add("Ayarlar", &section(
        "Genel",
        checkbox("enabled", settings.enabled, "Başarımlar açık")
            + &checkbox("announce", settings.announce, "Başarım bildirimleri — kapalıyken kimseye kanal mesajı, DM ya da \"az kaldı\" gitmez; başarımlar sessizce kazanılır")
            + &checkbox("dm", settings.dm, "Duyuruyu özelden (DM) gönder")
            + &field(
                "Duyuru kanalı",
                &Options::select("channel", &options.channels, "# ", settings.channel, "— Başarımın kazanıldığı kanal —"),
                "DM kapalıysa kullanılmaz. Kanal seçilmezse başarımın kazanıldığı kanala gider.",
            )
            + &field(
                "Yedek kanal",
                &Options::select("fallback_channel", &options.channels, "# ", settings.fallback_channel, "— Yok —"),
                "Asıl yere gönderilemezse (DM kapalı, seste ya da rol alarak kazanıldı) buraya gönderilir.",
            )
            + &field(
                "Duyuru metni",
                &format!(
                    "<textarea name=\"message\" rows=\"2\" maxlength=\"300\" placeholder=\"{}\">{}</textarea>",
                    escape(achievements::DEFAULT_MESSAGE),
                    escape(settings.message.as_deref().unwrap_or_default())
                ),
                "Boşsa hazır metin. Değişkenler: {kullanıcı} {isim} {başarım} {eşik} {tür} {ödül}. {ödül} yazmazsan ödül sona eklenir.",
            )
            + &checkbox("near_notice", settings.near_notice, "Kademenin %75'ine gelen üyeye \"az kaldı\" duyurusu (eşiği 8 ve üstü olanlarda)")
            + &format!("<label class=\"check\"><input type=\"checkbox\" role=\"switch\" name=\"public_page\" value=\"1\"{}> {public}</label>", if settings.public_page { " checked" } else { "" })
            + "<p class=\"note\">Üyeler ilerlemelerini Discord'da <code>/seviye başarımlar</code> ile görür. Sayaçlar başarımlar açıkken işler.</p>",
    ));

    let mut defaults = String::from("<div class=\"checks\" style=\"max-height:none\">");
    for (key, name, kind, thresholds) in DEFAULTS {
        let steps: Vec<String> = thresholds.iter().zip(achievements::MEDALS).map(|(t, m)| format!("{m} {t}")).collect();
        let _ = write!(
            defaults,
            "<label class=\"check\"><input type=\"checkbox\" name=\"default_on\" value=\"{key}\"{}> <span><b>{}</b> — {}: {}</span></label>",
            if settings.disabled_defaults.iter().any(|d| d == key) { "" } else { " checked" },
            escape(name),
            kind.label(),
            if steps.len() == 1 { thresholds.first().map(u64::to_string).unwrap_or_default() } else { steps.join(" · ") }
        );
    }
    defaults.push_str("</div>");
    tabs.add("Hazır başarımlar", &section("Hazır başarımlar", defaults));

    let mut badges = String::from("<table><tr><th>Rozet</th><th>Başarım</th><th>Şekil</th><th>Renk</th><th>Yazı</th><th>Resim adresi (https)</th></tr>");
    for definition in settings.definitions() {
        let key = escape(&definition.key);
        let (shape, colour, label) = achievements::badge_look(&definition, 0);
        let previews: String = (0..=definition.tiers.len())
            .map(|i| format!("<img class=\"abadge\" src=\"/panel/sunucu/{guild_id}/kart-onizleme?tur=rozet&amp;anahtar={key}&amp;k={i}\" \
                 data-canli=\"b_shape_{key} b_colour_{key} b_label_{key} b_image_{key}\" alt=\"\" width=\"32\" height=\"32\" loading=\"lazy\">"))
            .collect();
        let mut shapes = format!("<select name=\"b_shape_{key}\">");
        for (code, name) in achievements::SHAPES {
            let _ = write!(shapes, "<option value=\"{code}\"{}>{name}</option>", if code == shape { " selected" } else { "" });
        }
        shapes.push_str("</select>");
        let [r, g, b] = colour;
        let colour = if definition.tiers.is_empty() {
            format!("<input type=\"color\" name=\"b_colour_{key}\" value=\"#{r:02X}{g:02X}{b:02X}\">")
        } else {
            "<small>kademe rengi</small>".to_owned()
        };
        let _ = write!(
            badges,
            "<tr><td>{previews}</td><td>{}</td><td>{shapes}</td><td>{colour}</td>\
             <td><input name=\"b_label_{key}\" maxlength=\"3\" value=\"{}\" placeholder=\"{}\" style=\"width:5em\"></td>\
             <td><input type=\"url\" name=\"b_image_{key}\" maxlength=\"{}\" value=\"{}\" placeholder=\"https://…/rozet.png\"></td></tr>",
            escape(&definition.name),
            escape(&definition.badge.label),
            escape(&label),
            achievements::MAX_BADGE_IMAGE_URL,
            escape(&definition.badge.image),
        );
    }
    badges.push_str("</table><p class=\"note\">Resim verilirse rozetin içine konur; kademeli başarımlarda çerçeve kademenin rengidir (bronz, gümüş, altın, elmas). Resimler bir saat önbellekte tutulur.</p>");
    tabs.add("Rozetler", &section("Rozet görünümü", badges));
    let members = state.cache.guild(guild_id).map_or(0, |g| g.member_count);
    let view = super::achievements_page::server_view(state, guild_id, &settings, members, settings.enabled && settings.public_page).await;
    tabs.add("Görünüm", &section("Sunucunun başarımları", view));

    let mut custom = String::new();
    if settings.custom.is_empty() {
        custom.push_str("<p class=\"note\">Henüz özel başarım yok.</p>");
    } else {
        custom.push_str("<table><tr><th></th><th>Ad</th><th>Koşul</th><th>Ödül</th><th>Sil</th></tr>");
        for definition in &settings.custom {
            let role_name = |role: u64| options.all_roles.iter().find(|(id, _)| *id == role).map_or("silinmiş rol", |(_, name)| name.as_str()).to_owned();
            let mut rewards = Vec::new();
            if definition.reward_xp > 0 {
                rewards.push(format!("{} XP", definition.reward_xp));
            }
            if definition.reward_money > 0 {
                rewards.push(format!("{} para", definition.reward_money));
            }
            if let Some(role) = definition.reward_role {
                rewards.push(format!("+@{}", role_name(role)));
            }
            if let Some(role) = definition.remove_role {
                rewards.push(format!("−@{}", role_name(role)));
            }
            let steps: Vec<String> = definition.steps().iter().map(|s| format!("{} ({})", s.name, s.threshold)).collect();
            let mut condition = format!("{} · {}", definition.kind.label(), steps.join(" → "));
            if let Some(deadline) = definition.deadline.and_then(|d| chrono::DateTime::from_timestamp(d, 0)) {
                let _ = write!(condition, " · son gün {}", deadline.format("%d.%m.%Y"));
            }
            let _ = write!(
                custom,
                "<tr><td><img class=\"abadge\" src=\"/basarimlar/{guild_id}/rozet/{key}.png\" alt=\"\" width=\"40\" height=\"40\" loading=\"lazy\"></td>\
                 <td>{}</td><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"custom_del\" value=\"{key}\"></td></tr>",
                escape(&definition.name),
                escape(&condition),
                escape(&if rewards.is_empty() { "—".to_owned() } else { rewards.join(", ") }),
                key = escape(&definition.key)
            );
        }
        custom.push_str("</table>");
    }
    let mut kinds = String::from("<select name=\"c_kind\">");
    for (_, code, label) in Kind::ALL {
        let _ = write!(kinds, "<option value=\"{code}\">{label}</option>");
    }
    kinds.push_str("</select>");
    let mut shapes = String::from("<select name=\"c_shape\">");
    for (code, label) in achievements::SHAPES {
        let _ = write!(shapes, "<option value=\"{code}\">{label}</option>");
    }
    shapes.push_str("</select>");
    tabs.add("Özel başarımlar", &section(
        "Özel başarımlar",
        custom
            + "<div style=\"height:14px\"></div>"
            + &field("Yeni başarım: ad", &text_input("c_name", "Gece Kuşu", 50), "Boş bırakırsan yeni başarım oluşturulmaz. Kademeli başarımda ilk kademenin adı.")
            + &field("Sayılan şey", &kinds, "Alt başlığa katılma için Developer Portal'da Server Members Intent açık olmalı.")
            + &field("Eşik", "<input type=\"number\" name=\"c_threshold\" min=\"1\" max=\"10000000\" placeholder=\"örn. 500\">", "")
            + &field(
                "Sonraki kademeler",
                "<textarea name=\"c_tiers\" rows=\"3\" maxlength=\"600\" placeholder=\"Gümüş | 1000&#10;Altın | 5000\"></textarea>",
                "İsteğe bağlı; her satır <code>Ad | eşik</code>, eşikler artarak (en fazla 10). Ödüller son kademede verilir.",
            )
            + &field("Ödül rolü", &options.role_select("c_role", None), "İsteğe bağlı.")
            + &field("Ödül olarak alınacak rol", &options.role_select("c_remove_role", None), "İsteğe bağlı (ör. \"Yeni üye\").")
            + &field(
                "Ödül XP",
                &format!("<input type=\"number\" name=\"c_xp\" value=\"0\" min=\"0\" max=\"{}\">", achievements::MAX_REWARD_XP),
                "",
            )
            + &field(
                "Ödül para",
                &format!("<input type=\"number\" name=\"c_money\" value=\"0\" min=\"0\" max=\"{}\">", achievements::MAX_REWARD_MONEY),
                "Ekonomi eklentisinin cüzdanına eklenir.",
            )
            + &field("Son tarih", "<input type=\"date\" name=\"c_deadline\">", "İsteğe bağlı; o günden sonra (Türkiye saatiyle) kazanılamaz.")
            + &field("Bu başarımın duyurusu", &text_input("c_message", "Boşsa genel duyuru metni", 300), "")
            + &field("Rozet şekli", &shapes, "")
            + &field("Rozet rengi", "<input type=\"color\" name=\"c_colour\" value=\"#F1C40F\">", "")
            + &field("Rozet yazısı", &text_input("c_label", "En fazla 3 karakter; boşsa adın baş harfi", 3), "")
            + &checkbox("c_past", false, "Geçmiş etkinliği say: eşiği zaten geçmiş üyelere başarım sessizce (duyurusuz, ödülsüz) yazılır"),
    ));

    let mut targets = String::from("<select name=\"reset_target\"><option value=\"\">— Sıfırlama yok —</option><option value=\"*\">Bütün başarımlar (herkes)</option>");
    for definition in settings.definitions() {
        let _ = write!(targets, "<option value=\"{}\">{}</option>", escape(&definition.key), escape(&definition.name));
    }
    targets.push_str("</select>");
    tabs.add("Sıfırla", &section(
        "İlerlemeyi sıfırla",
        field("Ne sıfırlansın?", &targets, "Tek başarım seçilirse onu kazananların kaydı silinir ve <b>o türün sayacı herkes için sıfırlanır</b> (aynı türdeki diğer başarımların ilerlemesi de baştan başlar; kazanılmışlar kalır).")
            + &field("Onay", "<input name=\"reset_confirm\" placeholder=\"SIFIRLA\" autocomplete=\"off\">", "Geri alınamaz; kaydetmeden önce SIFIRLA yaz.")
            + "<p class=\"note\">Bir üyenin başarımlarını sıfırlamak için Discord'da <code>/seviye başarım-sıfırla</code>.</p>",
    ));
    Ok((tabs.render(), settings.enabled))
}

/// `Ad | eşik` satırları.
fn parse_tiers(raw: &str) -> Result<Vec<achievements::Tier>, &'static str> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|line| {
            let (name, threshold) = line.rsplit_once('|').ok_or("kademe")?;
            let name = name.trim();
            let threshold: u64 = threshold.trim().parse().ok().filter(|t| (1..=10_000_000).contains(t)).ok_or("kademe")?;
            if name.is_empty() || name.chars().count() > 50 {
                return Err("kademe");
            }
            Ok(achievements::Tier { name: name.to_owned(), threshold })
        })
        .collect()
}

/// `YYYY-AA-GG` → o günün sonu (Türkiye saati, UTC+3) unix saniye.
fn parse_deadline(raw: &str) -> Result<Option<i64>, &'static str> {
    if raw.is_empty() {
        return Ok(None);
    }
    let date = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| "sure")?;
    let end = date.and_hms_opt(23, 59, 59).ok_or("sure")?;
    Ok(Some(end.and_utc().timestamp() - crate::tz::TURKEY_OFFSET_SECS))
}

/// Boşsa 0.
fn optional_number(input: &Input<'_>, key: &str, max: u32) -> Result<u32, &'static str> {
    if input.raw(key).is_empty() {
        Ok(0)
    } else {
        input.number(key, 0, max)
    }
}

/// Formdaki yeni özel başarım (ad boşsa `None`).
fn parse_achievement(input: &Input<'_>, key: String) -> Result<Option<Definition>, &'static str> {
    let Some(name) = short(input, "c_name", 50)? else {
        return Ok(None);
    };
    let kind = Kind::from_code(input.raw("c_kind")).ok_or("hata")?;
    let threshold: u64 = input.raw("c_threshold").parse().ok().filter(|t| (1..=10_000_000).contains(t)).ok_or("sayi")?;
    let tiers = parse_tiers(input.raw("c_tiers"))?;
    if !achievements::tiers_valid(threshold, &tiers) {
        return Err("kademe");
    }
    let shape = input.raw("c_shape");
    let colour = input.raw("c_colour");
    let badge = achievements::Badge {
        shape: if shape.is_empty() { "daire".to_owned() } else { achievements::SHAPES.iter().find(|(c, _)| *c == shape).map(|(c, _)| (*c).to_owned()).ok_or("hata")? },
        colour: if colour.is_empty() { "#F1C40F".to_owned() } else { crate::cards::parse_hex(colour).map(|[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}")).ok_or("renk")? },
        label: short(input, "c_label", 3)?.unwrap_or_default(),
        image: String::new(),
    };
    Ok(Some(Definition {
        key,
        name,
        kind,
        threshold,
        reward_role: input.role("c_role")?.map(RoleId::get),
        reward_xp: optional_number(input, "c_xp", achievements::MAX_REWARD_XP)?,
        reward_money: optional_number(input, "c_money", achievements::MAX_REWARD_MONEY)?,
        remove_role: input.role("c_remove_role")?.map(RoleId::get),
        tiers,
        deadline: parse_deadline(input.raw("c_deadline"))?,
        message: short(input, "c_message", 300)?,
        badge,
    }))
}

/// "Rozetler" sekmesi: formda alanı olan her başarımın rozeti. Hazır başarımda değişmemiş rozet kaydedilmez.
pub(super) fn apply_badges(input: &Input<'_>, settings: &mut AchievementSettings) -> Result<(), &'static str> {
    let mut badges = std::collections::HashMap::new();
    for definition in settings.definitions() {
        let key = &definition.key;
        let shape = input.raw(&format!("b_shape_{key}"));
        if shape.is_empty() {
            // Sekme gönderilmediyse eski rozet kalır.
            if let Some(old) = settings.badges.get(key) {
                badges.insert(key.clone(), old.clone());
            }
            continue;
        }
        let shape = achievements::SHAPES.iter().find(|(c, _)| *c == shape).map(|(c, _)| (*c).to_owned()).ok_or("hata")?;
        let colour = match input.raw(&format!("b_colour_{key}")) {
            "" => definition.badge.colour.clone(),
            raw => crate::cards::parse_hex(raw).map(|[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}")).ok_or("renk")?,
        };
        let image = input.raw(&format!("b_image_{key}")).trim().to_owned();
        if !image.is_empty() && (!image.starts_with("https://") || image.len() > achievements::MAX_BADGE_IMAGE_URL || image.contains(char::is_whitespace)) {
            return Err("resim");
        }
        let badge = achievements::Badge { shape, colour, label: short(input, &format!("b_label_{key}"), 3)?.unwrap_or_default(), image };
        if let Some(custom) = settings.custom.iter_mut().find(|d| d.key == *key) {
            custom.badge = badge;
        } else {
            let [r, g, b] = achievements::kind_colour(definition.kind);
            let untouched = achievements::Badge { colour: format!("#{r:02X}{g:02X}{b:02X}"), ..achievements::default_badge(definition.kind) };
            let tiered_untouched = !definition.tiers.is_empty() && achievements::Badge { colour: untouched.colour.clone(), ..badge.clone() } == untouched;
            if badge != untouched && !tiered_untouched {
                badges.insert(key.clone(), badge);
            }
        }
    }
    settings.badges = badges;
    Ok(())
}

/// Daha önce kullanılmamış özel başarım kimliği (`c1`, `c2`…).
fn next_key(settings: &AchievementSettings) -> String {
    let highest = settings.custom.iter().filter_map(|d| d.key.strip_prefix('c')?.parse::<u32>().ok()).max().unwrap_or(0);
    format!("c{}", highest + 1)
}

pub async fn achievement_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = |e: anyhow::Error| {
        warn!(guild = %guild_id, error = ?e, "Panel: başarım ayarı kaydedilemedi");
        "hata"
    };
    let on = input.all("default_on");
    if on.iter().any(|key| !DEFAULTS.iter().any(|(known, ..)| known == key)) {
        return Err("hata");
    }
    let removed = input.all("custom_del");
    let reset_target = input.raw("reset_target");
    if !reset_target.is_empty() && input.raw("reset_confirm") != "SIFIRLA" {
        return Err("sifirla");
    }

    let saved = state.settings.try_update(&state.db, guild_id, |settings: &mut AchievementSettings| {
        let new = parse_achievement(input, next_key(settings))?;
        settings.enabled = input.checked("enabled");
        settings.announce = input.checked("announce");
        settings.dm = input.checked("dm");
        settings.near_notice = input.checked("near_notice");
        settings.public_page = input.checked("public_page");
        settings.message = short(input, "message", 300)?;
        settings.channel = pick(input, "channel", &input.options.channels, "kanal")?;
        settings.fallback_channel = pick(input, "fallback_channel", &input.options.channels, "kanal")?;
        settings.disabled_defaults = DEFAULTS.iter().map(|(key, ..)| *key).filter(|key| !on.contains(key)).map(str::to_owned).collect();
        settings.custom.retain(|d| !removed.contains(&d.key.as_str()));
        apply_badges(input, settings)?;
        let mut backfill = None;
        if let Some(definition) = new {
            if settings.custom.len() >= achievements::MAX_CUSTOM {
                return Err("limit");
            }
            if input.checked("c_past") {
                backfill = Some(definition.clone());
            }
            settings.custom.push(definition);
        }
        Ok((backfill, settings.definitions().into_iter().find(|d| d.key == reset_target)))
    });
    let (backfill, reset_definition) = saved.await.map_err(failed)??;
    if let Some(definition) = backfill {
        achievements::backfill(&state.db, &state.redis, guild_id, &definition).await.map_err(failed)?;
    }
    match (reset_target, reset_definition) {
        ("", _) => {}
        ("*", _) => {
            achievements::reset(&state.db, &state.redis, guild_id, achievements::Reset::All).await.map_err(failed)?;
        }
        (_, Some(definition)) => {
            achievements::reset(&state.db, &state.redis, guild_id, achievements::Reset::Achievement(&definition)).await.map_err(failed)?;
        }
        (_, None) => return Err("hata"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Options {
        Options {
            guild_name: "T".to_owned(),
            channels: vec![(10, "genel".to_owned())],
            categories: Vec::new(),
            roles: vec![(20, "Üye".to_owned())],
            all_roles: vec![(20, "Üye".to_owned()), (30, "Yönetici".to_owned())],
        }
    }

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn automation_validation() {
        let options = options();
        let parse = |pairs: &[(&str, &str)]| {
            let form = form(pairs);
            parse_automation(&Input::new(&form, &options), 4).map(|a| a.map(|a| (a.id, a.trigger, a.message_channel, a.add_roles)))
        };
        assert_eq!(parse(&[("a_trigger", "message")]), Ok(None));
        // Yerel webhook'u yalnız bot sahibi açabilir.
        let local = form(&[("a_name", "x"), ("a_trigger", "member_join"), ("a_webhook_url", "http://127.0.0.1:6379/"), ("a_allow_localhost", "1")]);
        let local_as = |bot_owner| {
            let mut input = Input::new(&local, &options);
            input.bot_owner = bot_owner;
            parse_automation(&input, 4).map(|a| a.map(|a| a.allow_localhost))
        };
        assert_eq!(local_as(false), Err("webhook_url"));
        assert_eq!(local_as(true), Ok(Some(true)));
        assert_eq!(
            parse(&[("a_name", "x"), ("a_trigger", "member_join"), ("a_message", "selam"), ("a_message_channel", "10"), ("a_add_role", "20")]),
            Ok(Some((4, Trigger::MemberJoin, Some(10), vec![20])))
        );
        // Eylemsiz kural, kanalsız olayda kanalsız mesaj, yetkili rol ve bozuk emoji reddedilir.
        assert_eq!(parse(&[("a_name", "x"), ("a_trigger", "message"), ("a_keyword", "a")]), Err("bos"));
        assert_eq!(parse(&[("a_name", "x"), ("a_trigger", "member_join"), ("a_message", "selam")]), Err("kanal"));
        assert_eq!(parse(&[("a_name", "x"), ("a_trigger", "message"), ("a_add_role", "30")]), Err("rol"));
        assert_eq!(parse(&[("a_name", "x"), ("a_trigger", "message"), ("a_react", "yazı")]), Err("emoji"));
        assert_eq!(parse(&[("a_name", "x"), ("a_trigger", "bilinmeyen"), ("a_delete", "1")]), Err("hata"));
        assert!(parse(&[("a_name", "x"), ("a_trigger", "message"), ("a_react", "👀")]).is_ok_and(|a| a.is_some()));

        let auto = Automation {
            id: 1,
            name: "Test".to_owned(),
            enabled: true,
            trigger: Trigger::Message,
            keyword: Some("yardım".to_owned()),
            channel: Some(10),
            role: None,
            emoji: None,
            message: Some("Cevap".to_owned()),
            message_channel: None,
            dm: None,
            add_roles: Vec::new(),
            remove_roles: Vec::new(),
            react: None,
            delete_message: false,
            thread_name: None,
            ping_roles: false,
            ..Automation::default()
        };
        let s = summary(&auto, &options);
        assert!(s.contains("\"yardım\" geçerse"));
        assert!(s.contains("#genel kanalında"));
        assert!(s.contains("mesaj gönderir"));
    }

    #[test]
    fn achievement_validation_and_keys() {
        let options = options();
        let parse = |pairs: &[(&str, &str)]| {
            let form = form(pairs);
            parse_achievement(&Input::new(&form, &options), "c9".to_owned()).map(|d| d.map(|d| (d.key, d.kind, d.threshold, d.reward_role, d.reward_xp)))
        };
        assert_eq!(parse(&[("c_kind", "voice")]), Ok(None));
        assert_eq!(
            parse(&[("c_name", "Gece Kuşu"), ("c_kind", "voice"), ("c_threshold", "300"), ("c_role", "20"), ("c_xp", "50")]),
            Ok(Some(("c9".to_owned(), Kind::Voice, 300, Some(20), 50)))
        );
        assert_eq!(parse(&[("c_name", "x"), ("c_kind", "voice"), ("c_threshold", "0"), ("c_xp", "0")]), Err("sayi"));
        assert_eq!(parse(&[("c_name", "x"), ("c_kind", "uyku"), ("c_threshold", "5"), ("c_xp", "0")]), Err("hata"));
        assert_eq!(parse(&[("c_name", "x"), ("c_kind", "voice"), ("c_threshold", "5"), ("c_role", "30"), ("c_xp", "0")]), Err("rol"));

        let mut settings = AchievementSettings::default();
        assert_eq!(next_key(&settings), "c1");
        settings.custom.push(Definition { key: "c7".to_owned(), name: "a".to_owned(), kind: Kind::Voice, threshold: 1, ..Definition::default() });
        assert_eq!(next_key(&settings), "c8");
    }
}
