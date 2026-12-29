//! Yapay zekâ (kanallar + karakterler), bot profili, bot durumu ve sunucu istatistikleri sayfaları.

use std::fmt::Write as _;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use poise::serenity_prelude::{ChannelId, GuildId};
use tracing::{info, warn};

use super::auth;
use super::pages::forbidden;
use super::plugins::{field, section, Input, Options, Tabs};
use crate::ai::characters::{self, AiSettings, Character, Profile};
use crate::ai::quota;
use crate::presence::{self, BotProfile, Brand, Presence, ProfileError};
use crate::web::{escape, WebState};

fn text_input(name: &str, value: &str, placeholder: &str, max: usize) -> String {
    format!(
        "<input type=\"text\" class=\"wide\" name=\"{name}\" value=\"{}\" maxlength=\"{max}\" placeholder=\"{}\">",
        escape(value),
        escape(placeholder)
    )
}

fn big_textarea(name: &str, value: &str, max: usize, rows: u8, placeholder: &str) -> String {
    format!(
        "<textarea name=\"{name}\" rows=\"{rows}\" maxlength=\"{max}\" placeholder=\"{}\">{}</textarea>",
        escape(placeholder),
        escape(value)
    )
}

/// Boşsa `None`; `max` karakterden uzunsa hata.
fn optional(input: &Input<'_>, key: &str, max: usize) -> Result<Option<String>, &'static str> {
    let raw = input.raw(key);
    if raw.chars().count() > max {
        return Err("metin");
    }
    Ok((!raw.is_empty()).then(|| raw.to_owned()))
}

fn failed(guild_id: GuildId, what: &'static str) -> impl Fn(anyhow::Error) -> &'static str {
    move |e| {
        warn!(guild = %guild_id, error = ?e, "Panel: {what} kaydedilemedi");
        "hata"
    }
}

// ---------------------------------------------------------------- Yapay zekâ

pub async fn ai_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let settings = state.settings.get::<AiSettings>(&state.db, guild_id).await?;
    let channels = state.ai.channels(&state.db, guild_id).await?;
    let selected: Vec<u64> = channels.iter().map(|c| c.get()).collect();

    let provider = match &state.panel.ai {
        Some(description) => format!("<p class=\"note\">Sağlayıcı: {}</p>", escape(&description.replace('`', ""))),
        None => "<p class=\"note\">⚠️ Yapay zekâ anahtarı tanımlı değil: <code>.env</code> dosyasına <code>NVIDIA_API_KEY</code> ya da \
                 <code>GEMINI_API_KEY</code> yazılıp bot yeniden başlatılmalı. Ayarlar yine de kaydedilir.</p>"
            .to_owned(),
    };
    let mut tabs = Tabs::default();
    tabs.add("Ayarlar", &section(
        "Sohbet kanalları",
        provider
            + &field(
                "Botun her mesaja cevap vereceği kanallar",
                &super::plugins::checklist("ai_channel", &options.channels, "# ", &selected),
                "Bu kanallara yazılan her mesaja yapay zekâ cevap verir. Kanaldan çıkarılan kanalın sohbet geçmişi silinir.",
            )
            + &field(
                "Etiketlenince cevap verilecek kanallar",
                &super::plugins::checklist("ai_mention", &options.channels, "# ", &settings.mention_channels),
                "Bu kanallarda bot yalnız @etiketlenince cevap verir (kanalın karakteri geçerlidir). Sohbet kanallarında zaten her mesaja cevap verir.",
            ),
    ));

    tabs.add("Kişilik", &section(
        "Sunucu kişiliği",
        field(
            "Arka plan hikâyesi",
            &big_textarea("persona", settings.persona.as_deref().unwrap_or_default(), characters::MAX_PROMPT_LEN, 4, "Örn: Sen bu sunucunun neşeli maskotu Ax'sın; kısa ve esprili konuşursun."),
            "Boşsa bot yardımsever, sade bir asistandır. Kanala karakter seçilmişse o kanalda karakter geçerli olur. \
             Dil, biçim ve güvenlik kuralları her durumda korunur.",
        ),
    ));

    tabs.add("Bilgi bankası", &section(
        "Bilgi bankası",
        field(
            "Sunucu hakkında bilgiler",
            &big_textarea(
                "knowledge",
                &settings.knowledge,
                characters::MAX_KNOWLEDGE,
                10,
                "Her maddeyi boş bir satırla ayır. Örn:\n\nKurallar: küfür ve reklam yasak; ilk uyarıdan sonra susturma.\n\nYetkili başvurusu her ayın 1'inde #başvuru kanalında açılır.",
            ),
            "Yapay zekâ sunucuyla ilgili sorularda önce buraya bakar ve burada olmayan sunucu bilgisini uydurmaz. Bilet asistanı da SSS ile \
             birlikte bunu kullanır. Uzun bankada soruyla ilgili maddeler seçilir (en fazla ~3000 karakter). Gizli bilgi yazma: üyeler soru sorarak görebilir.",
        ),
    ));

    tabs.add("Gelişmiş", &section(
        "Yapay zekâ moderasyonu",
        super::plugins::checkbox("moderation", settings.moderation, "Gizlenmiş küfürleri yakala (ör. “a.q”, “4mk”, “s*k”)")
            + "<p class=\"note\">Kelime listesinin kaçırdığı, harflerin arasına nokta / yıldız / rakam konmuş yazımlar yapay zekâya sorulur; açıkça küfürse mesaj silinir \
               ve olay kayıt kanalına yazılır. Yalnızca şüpheli görünen mesajlar sorulur (dakikada en fazla 15), emin olunamayan mesaj silinmez. \
               Otomatik moderasyondan muaf roller burada da muaftır.</p>"
            + &super::plugins::field(
                "Sunucu kuralları (isteğe bağlı)",
                &super::plugins::textarea("moderation_rules", Some(&settings.moderation_rules), "1. Hakaret yok\n2. Siyaset konuşulmaz\n3. Reklam yok"),
                "Doluysa şüpheli mesaj bu kurallara göre de değerlendirilir; yalnız açıkça çiğneyen mesaj silinir. En fazla 1500 karakter.",
            ),
    ));

    let choices = settings.choices();
    let mut per_channel = String::new();
    for (id, name) in options.channels.iter().filter(|(id, _)| selected.contains(id)) {
        let current = settings.key_of(*id).unwrap_or_default();
        let mut select = format!("<select name=\"char_{id}\"><option value=\"\">— Sunucu kişiliği —</option>");
        for (key, label) in &choices {
            let _ = write!(select, "<option value=\"{}\"{}>{}</option>", escape(key), if key == current { " selected" } else { "" }, escape(label));
        }
        select.push_str("</select>");
        per_channel.push_str(&field(&format!("# {name}"), &select, ""));
    }
    if per_channel.is_empty() {
        per_channel.push_str("<p class=\"note\">Önce yukarıdan bir sohbet kanalı seçip kaydet; sonra burada o kanalın karakterini seçebilirsin.</p>");
    }
    tabs.add("Karakterler", &section("Kanal karakterleri", per_channel + "<p class=\"note\">Karakter değişince o kanalın sohbet geçmişi sıfırlanır. Discord'dan: <code>/ai karakter</code>.</p>"));

    let mut list = String::new();
    if settings.characters.is_empty() {
        list.push_str("<p class=\"note\">Henüz özel karakter yok. Hazır karakterler her zaman seçilebilir.</p>");
    } else {
        list.push_str("<table><tr><th>Ad</th><th>Tanım</th><th>Sil</th></tr>");
        for character in &settings.characters {
            let short: String = character.prompt.chars().take(110).collect();
            let _ = write!(
                list,
                "<tr><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"char_del\" value=\"{}\"></td></tr>",
                escape(&character.name),
                escape(&short),
                character.id
            );
        }
        list.push_str("</table>");
    }
    tabs.add("Karakterler", &section(
        "Özel karakterler",
        list + &field(
            "Karakterin adı",
            &text_input("new_name", "", "Kaptan Zeki", characters::MAX_NAME_LEN),
            "Boş bırakırsan bir şey değişmez. Var olan özel karakterin adını yazarsan o karakter güncellenir (boş bırakılan alanlar eskisi gibi kalır).",
        )
            + &field(
                "Karakterin tanımı",
                &big_textarea("new_prompt", "", characters::MAX_PROMPT_LEN, 4, "Kim olduğunu, nasıl konuştuğunu ve nelere dikkat ettiğini yaz."),
                "",
            )
            + &profile_inputs()
            + "<p class=\"note\">Alanların hepsi isteğe bağlıdır; doldurulanlar karakter tanımına eklenir. Discord'dan rastgele kişilik: \
               <code>/ai karakter-üret</code>.</p>",
    ));
    tabs.add("Karakterler", &section("Test sohbeti", test_chat(guild_id, &choices)));
    tabs.add("Kota", &quota_section(state, guild_id, &settings, options).await);
    tabs.add("Modüller", &modules_section(&settings, options));
    Ok((tabs.render(), !selected.is_empty()))
}

fn profile_inputs() -> String {
    let mut out = String::new();
    for (key, label) in Profile::FIELDS {
        out.push_str(&field(label, &text_input(&format!("pf_{key}"), "", "", characters::PROFILE_FIELD_MAX), ""));
    }
    out + &field(
        "Cevap uzunluğu",
        "<select name=\"pf_length\"><option value=\"\">— Serbest —</option><option value=\"kisa\">Kısa</option><option value=\"orta\">Orta</option><option value=\"uzun\">Uzun</option></select>",
        "",
    ) + &super::plugins::checkbox("pf_slang", false, "Hafif argo serbest (hakaret ve küfür hiçbir zaman)")
}

fn test_chat(guild_id: GuildId, choices: &[(String, String)]) -> String {
    let mut select = String::from("<select id=\"yz-dene-karakter\"><option value=\"\">— Sunucu kişiliği —</option>");
    for (key, label) in choices {
        let _ = write!(select, "<option value=\"{}\">{}</option>", escape(key), escape(label));
    }
    select.push_str("</select>");
    field("Karakter", &select, "")
        + &field("Mesajın", "<input type=\"text\" class=\"wide\" id=\"yz-dene-mesaj\" maxlength=\"500\" placeholder=\"Selam, bugün nasılsın?\">", "")
        + &format!(
            "<button type=\"button\" class=\"btn\" data-yz-dene=\"{guild_id}\">💬 Dene</button><div id=\"yz-dene-sonuc\" class=\"note\" style=\"white-space:pre-wrap\"></div>\
             <p class=\"note\">Kaydedilmiş karakterle denenir; deneme kotaya sayılmaz ve sohbet geçmişine yazılmaz.</p>"
        )
}

fn modules_section(settings: &AiSettings, options: &Options) -> String {
    use super::plugins::{checkbox, checklist};
    let mut teams = String::new();
    for team in &settings.ticket_teams {
        let role = options.all_roles.iter().find(|(r, _)| *r == team.role).map_or_else(|| team.role.to_string(), |(_, n)| n.clone());
        let _ = write!(
            teams,
            "<tr><td>@{}</td><td>{}</td><td><input type=\"checkbox\" name=\"team_del\" value=\"{}\"></td></tr>",
            escape(&role),
            escape(&team.about),
            team.role
        );
    }
    let teams = if teams.is_empty() { String::new() } else { format!("<table><tr><th>Ekip</th><th>Konular</th><th>Sil</th></tr>{teams}</table>") };
    section(
        "Yapay zekâ modülleri",
        "<p class=\"note\">Hepsi varsayılan kapalıdır ve yalnız seçilen kanallarda çalışır. Her modül sunucu başına dakikada en fazla 6 kez          yapay zekâya sorar; sınır dolunca o dakika sessiz kalır.</p>"
            .to_owned()
            + "<h4>🙈 Spoiler koruması</h4>"
            + &field("Kanallar", &checklist("spoiler_channel", &options.channels, "# ", &settings.spoiler_channels), "")
            + &field(
                "Korunan yapımlar",
                &text_input("spoiler_topics", &settings.spoiler_topics, "One Piece, Dune, The Last of Us", 300),
                "Bu yapımların sonunu / sürprizini açık eden mesaj silinir ve ||gizli|| olarak yeniden yazılır. Zaten || ile gizlenmiş mesajlara bakılmaz.",
            )
            + "<h4>📌 Kanal rehberi</h4>"
            + &field(
                "Kanallar",
                &checklist("guide_channel", &options.channels, "# ", &settings.guide_channels),
                "Konu dışı mesaja daha uygun kanalı önerir (kanal adları ve konu açıklamalarına bakar). Aynı üyeye 10 dakikada en fazla bir öneri.",
            )
            + "<h4>🧭 Bilet yönlendirici</h4>"
            + &teams
            + &field(
                "Ekip ekle",
                &format!(
                    "{} {}",
                    Options::select("team_role", &options.all_roles, "@ ", None, "— Rol seç —"),
                    text_input("team_about", "", "ödeme, bağış, VIP", 200)
                ),
                "Biletin ilk mesajına göre en uygun ekibin rolü etiketlenir. En fazla 10 ekip.",
            )
            + "<h4>Diğer</h4>"
            + &checkbox("welcome_ai", settings.welcome_ai, "👋 Karşılama mesajının altına kısa, kişisel bir YZ selamı ekle")
            + &checkbox("quiz", settings.quiz, "🧠 /oyun yz-yarışma (serbest cevap, yapay zekâ puanlar)")
            + &checkbox("roast", settings.roast, "🔥 /oyun roast (iki üye atışır, yapay zekâ hakem; hakaret eden kaybeder)"),
    )
}

async fn quota_section(state: &WebState, guild_id: GuildId, settings: &AiSettings, options: &Options) -> String {
    let (kinds, top) = quota::usage(&state.redis, guild_id).await;
    let role_name = |id: u64| options.all_roles.iter().find(|(r, _)| *r == id).map_or_else(|| id.to_string(), |(_, n)| n.clone());
    let limit = |n: i32| if n < 0 { "sınırsız".to_owned() } else { n.to_string() };
    let mut rows = String::new();
    for q in &settings.quotas {
        let _ = write!(
            rows,
            "<tr><td>@{}</td><td>{}</td><td><input type=\"checkbox\" name=\"quota_del\" value=\"{}\"></td></tr>",
            escape(&role_name(q.role)),
            limit(q.monthly),
            q.role
        );
    }
    let table = if rows.is_empty() {
        "<p class=\"note\">Rol kotası yok.</p>".to_owned()
    } else {
        format!("<table><tr><th>Rol</th><th>Aylık</th><th>Sil</th></tr>{rows}</table>")
    };
    let mut used = String::from("<ul>");
    for (kind, n) in kinds {
        let _ = write!(used, "<li>{}: <b>{n}</b></li>", escape(kind.label()));
    }
    used.push_str("</ul>");
    if !top.is_empty() {
        used.push_str("<p class=\"note\">En çok kullananlar: ");
        used.push_str(&top.iter().map(|(user, n)| format!("<code>{user}</code> ({n})")).collect::<Vec<_>>().join(", "));
        used.push_str("</p>");
    }
    section(
        "Yapay zekâ kotası",
        field(
            "Varsayılan aylık kota",
            &format!(
                "<input type=\"number\" name=\"default_quota\" min=\"-1\" max=\"100000\" value=\"{}\" placeholder=\"Boş = sınırsız\">",
                settings.default_quota.map_or_else(String::new, |n| n.to_string())
            ),
            "Bir üyenin ayda kaç kez /yaz, /hayal-et ve yapay zekâ sohbeti kullanabileceği. Boş ya da -1 = sınırsız. Kota her ayın 1'inde (Türkiye saati) yenilenir.",
        ) + &table
            + &field(
                "Rol kotası ekle",
                &format!(
                    "{} <input type=\"number\" name=\"quota_amount\" min=\"-1\" max=\"100000\" placeholder=\"Aylık (-1 = sınırsız)\">",
                    Options::select("quota_role", &options.all_roles, "@ ", None, "— Rol seç —")
                ),
                "Üyenin rollerinden en cömert kota geçerli olur; rol kotası yoksa varsayılan kullanılır. Örn: Booster -1, Üye 30.",
            )
            + "<h4>Bu ayın kullanımı</h4>"
            + &used,
    )
}

#[derive(serde::Deserialize)]
pub struct TestChat {
    #[serde(default)]
    character: String,
    message: String,
}

/// Panelden karakter denemesi: kayıtlı karakterle tek cevap (kota ve geçmiş yok).
pub async fn test_chat_handler(
    State(state): State<WebState>,
    axum::extract::Path(guild_str): axum::extract::Path<String>,
    headers: HeaderMap,
    axum::Json(payload): axum::Json<TestChat>,
) -> Result<axum::Json<serde_json::Value>, axum::http::StatusCode> {
    use axum::http::StatusCode;
    let session = auth::session(&state, &headers).await.ok_or(StatusCode::UNAUTHORIZED)?;
    let guild_id = guild_str.parse::<u64>().ok().filter(|g| *g != 0).map(GuildId::new).ok_or(StatusCode::BAD_REQUEST)?;
    if headers.get("x-csrf").and_then(|v| v.to_str().ok()) != Some(session.csrf.as_str()) || !super::can_manage(&state, session.user, guild_id).await {
        return Err(StatusCode::FORBIDDEN);
    }
    let message: String = payload.message.trim().chars().take(500).collect();
    if message.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let settings = state.settings.get::<AiSettings>(&state.db, guild_id).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let persona = if payload.character.is_empty() {
        settings.persona.clone()
    } else {
        Some(settings.resolve(&payload.character).ok_or(StatusCode::NOT_FOUND)?.1.to_owned())
    };
    let guild_name = state.cache.guild(guild_id).map(|g| g.name.clone()).unwrap_or_default();
    let text = match crate::ai::write_once_ai(&state.ai, &guild_name, persona.as_deref(), &message, None).await {
        None => "⚠️ Yapay zekâ anahtarı tanımlı değil.".to_owned(),
        Some(Ok(text)) => text,
        Some(Err(e)) => {
            warn!(guild = %guild_id, error = %e, "Panel: karakter denemesi başarısız");
            "⚠️ Yapay zekâ şu an cevap veremedi, biraz sonra tekrar dene.".to_owned()
        }
    };
    Ok(axum::Json(serde_json::json!({ "text": text })))
}

/// Formu ayara uygular; sohbet geçmişi sıfırlanacak kanalları döner.
fn apply_ai(settings: &mut AiSettings, input: &Input<'_>, wanted: &[u64]) -> Result<Vec<u64>, &'static str> {
    let persona = optional(input, "persona", characters::MAX_PROMPT_LEN)?;
    let removed: Vec<u32> = input.all("char_del").into_iter().map(|raw| raw.parse().map_err(|_| "hata")).collect::<Result<_, _>>()?;
    let new_name = optional(input, "new_name", characters::MAX_NAME_LEN)?;
    let new_prompt = optional(input, "new_prompt", characters::MAX_PROMPT_LEN)?;

    let current = settings.clone();
    settings.persona = persona;
    settings.moderation = input.checked("moderation");
    let rules = input.raw("moderation_rules").replace("\r\n", "\n");
    if rules.chars().count() > 1500 {
        return Err("metin");
    }
    settings.moderation_rules = rules.trim().to_owned();
    let knowledge = input.raw("knowledge").replace("\r\n", "\n");
    if knowledge.chars().count() > characters::MAX_KNOWLEDGE {
        return Err("metin");
    }
    settings.knowledge = knowledge.trim().to_owned();
    settings.characters.retain(|c| !removed.contains(&c.id));
    settings.mention_channels = input.ids("ai_mention", &input.options.channels, "kanal")?;
    settings.default_quota = match input.raw("default_quota") {
        "" => None,
        raw => Some(raw.parse::<i32>().ok().filter(|n| (-1..=100_000).contains(n)).ok_or("sayi")?),
    };
    let dropped: Vec<u64> = input.all("quota_del").into_iter().filter_map(|r| r.parse().ok()).collect();
    settings.quotas.retain(|q| !dropped.contains(&q.role));
    if let Some(role) = input.id("quota_role", &input.options.all_roles, "rol")? {
        let monthly = input.raw("quota_amount").parse::<i32>().ok().filter(|n| (-1..=100_000).contains(n)).ok_or("sayi")?;
        settings.quotas.retain(|q| q.role != role);
        if settings.quotas.len() >= quota::MAX_QUOTAS {
            return Err("limit");
        }
        settings.quotas.push(quota::RoleQuota { role, monthly });
    }

    settings.spoiler_channels = input.ids("spoiler_channel", &input.options.channels, "kanal")?;
    settings.spoiler_topics = optional(input, "spoiler_topics", 300)?.unwrap_or_default();
    settings.guide_channels = input.ids("guide_channel", &input.options.channels, "kanal")?;
    settings.welcome_ai = input.checked("welcome_ai");
    settings.quiz = input.checked("quiz");
    settings.roast = input.checked("roast");
    let dropped: Vec<u64> = input.all("team_del").into_iter().filter_map(|r| r.parse().ok()).collect();
    settings.ticket_teams.retain(|t| !dropped.contains(&t.role));
    if let Some(role) = input.id("team_role", &input.options.all_roles, "rol")? {
        let about = optional(input, "team_about", 200)?.ok_or("bos")?;
        settings.ticket_teams.retain(|t| t.role != role);
        if settings.ticket_teams.len() >= crate::ai::modules::MAX_TEAMS {
            return Err("limit");
        }
        settings.ticket_teams.push(crate::ai::modules::TicketTeam { role, about });
    }

    let mut profile = Profile::default();
    for (key, _) in Profile::FIELDS {
        if let Some(value) = optional(input, &format!("pf_{key}"), characters::PROFILE_FIELD_MAX)? {
            profile.set(key, value);
        }
    }
    profile.length = match input.raw("pf_length") {
        l @ ("kisa" | "orta" | "uzun") => l.to_owned(),
        _ => String::new(),
    };
    profile.slang = input.checked("pf_slang");
    if let Some(name) = new_name {
        let existing = settings.characters.iter().position(|c| characters::same_name(&c.name, &name));
        let character = if let Some(index) = existing {
            let c = &mut settings.characters[index];
            if let Some(prompt) = new_prompt {
                c.prompt = prompt;
            }
            c.profile.merge(profile);
            c
        } else {
            let Some(prompt) = new_prompt.or_else(|| (profile != Profile::default()).then(String::new)) else { return Err(input.at("new_prompt", "bos")) };
            if settings.characters.len() >= characters::MAX_CHARACTERS {
                return Err("limit");
            }
            if settings.find_by_name(&name).is_some() {
                return Err("tekrar");
            }
            let id = current.next_id().max(settings.next_id());
            settings.characters.push(Character { id, name, prompt, profile, full: String::new() });
            let Some(c) = settings.characters.last_mut() else { return Err("hata") };
            c
        };
        character.full = character.full_prompt();
    } else if new_prompt.is_some() {
        return Err(input.at("new_name", "bos"));
    }

    // Kanal karakterleri: yalnızca seçili sohbet kanalları için; anahtar var olan bir karakteri göstermeli.
    let mut reset: Vec<u64> = Vec::new();
    for channel in wanted {
        let key = input.raw(&format!("char_{channel}"));
        let key = if key.is_empty() {
            None
        } else if settings.resolve(key).is_some() {
            Some(key.to_owned())
        } else if removed.iter().any(|id| key == format!("ozel:{id}")) {
            // Aynı kayıtta silinen karakter seçili kalmış: varsayılana döner.
            None
        } else {
            return Err("hata");
        };
        if settings.assign(*channel, key) {
            reset.push(*channel);
        }
    }
    settings.assignments.retain(|a| wanted.contains(&a.channel));
    settings.prune();
    // Sunucu kişiliği değiştiyse karakteri olmayan kanallar da yeni kişilikle başlar.
    if current.persona != settings.persona {
        reset.extend(wanted.iter().copied().filter(|c| settings.key_of(*c).is_none()));
    }
    Ok(reset)
}

pub async fn ai_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "yapay zekâ ayarı");
    let wanted = input.ids("ai_channel", &input.options.channels, "kanal")?;
    let saved = state.settings.try_update(&state.db, guild_id, |settings: &mut AiSettings| apply_ai(settings, input, &wanted));
    let mut reset = saved.await.map_err(&failed)??;

    let before = state.ai.channels(&state.db, guild_id).await.map_err(&failed)?;
    for channel in &wanted {
        if !before.contains(&ChannelId::new(*channel)) {
            state.ai.add_channel(&state.db, guild_id, ChannelId::new(*channel)).await.map_err(&failed)?;
        }
    }
    for channel in before.iter().filter(|c| !wanted.contains(&c.get())) {
        state.ai.remove_channel(&state.db, guild_id, *channel).await.map_err(&failed)?;
        reset.push(channel.get());
    }
    for channel in reset {
        if let Err(e) = crate::ai::clear_history(&state.redis, ChannelId::new(channel.max(1))).await {
            warn!(channel, error = %e, "Panel: sohbet geçmişi silinemedi");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- Bot profili

pub async fn profile_fields(state: &WebState, guild_id: GuildId) -> anyhow::Result<(String, bool)> {
    let profile = state.settings.get::<BotProfile>(&state.db, guild_id).await?;
    let brand = state.settings.get::<Brand>(&state.db, guild_id).await?;
    let mut out = section(
        "Botun bu sunucudaki görünümü",
        field(
            "Takma ad",
            &text_input("nick", profile.nick.as_deref().unwrap_or_default(), "Boşsa botun kendi adı", presence::MAX_NICK_LEN),
            "",
        ) + &field(
            "Hakkında",
            &big_textarea("bio", profile.bio.as_deref().unwrap_or_default(), presence::MAX_BIO_LEN, 3, "Botun bu sunucudaki profil yazısı"),
            "",
        ) + &field(
            "Avatar resmi (https adresi)",
            &text_input("avatar_url", profile.avatar_url.as_deref().unwrap_or_default(), "https://…/avatar.png", 400),
            "PNG, JPEG, GIF ya da WebP; en fazla 6 MB. Boş bırakırsan botun asıl avatarı kullanılır.",
        ) + &field(
            "Afiş resmi (https adresi)",
            &text_input("banner_url", profile.banner_url.as_deref().unwrap_or_default(), "https://…/afis.png", 400),
            "Önerilen boyut 680×240.",
        ) + "<p class=\"note\">Bu ayarlar yalnızca bu sunucuda geçerlidir. Botun çevrimiçi durumu ve etkinlik yazısı bütün \
             sunucularda aynıdır; bot sahibi <a href=\"/panel/sistem\">Sistem</a> sayfasından ayarlar. Discord avatar ve afişi \
             sık değiştirmeye izin vermez; art arda denersen bir süre reddedebilir.</p>",
    );
    out.push_str(&section(
        "Embed rengi",
        field(
            "Varsayılan renk",
            &format!("<input type=\"color\" name=\"embed_colour\" value=\"{}\">", brand.hex()),
            "Özel komut ve bilet mesajları gibi kendi rengi olmayan embed'lerin sol şeridi. Paneldeki önizlemeler de bu rengi gösterir.",
        ),
    ));
    Ok((out, profile.is_custom() || brand.embed_colour.is_some()))
}

/// Renk seçicinin değeri; Discord moru (varsayılan) `None` olarak saklanır.
fn embed_colour(raw: &str) -> Result<Option<u32>, &'static str> {
    if raw.is_empty() {
        return Ok(None);
    }
    let [r, g, b] = crate::cards::parse_hex(raw).ok_or("renk")?;
    let colour = u32::from_be_bytes([0, r, g, b]);
    Ok((colour != poise::serenity_prelude::Colour::BLURPLE.0).then_some(colour))
}

fn image_url(input: &Input<'_>, key: &str) -> Result<Option<String>, &'static str> {
    let raw = input.raw(key);
    if raw.is_empty() {
        return Ok(None);
    }
    let ok = raw.starts_with("https://") && raw.chars().count() <= 400 && url::Url::parse(raw).is_ok_and(|u| u.host_str().is_some());
    ok.then(|| Some(raw.to_owned())).ok_or("adres")
}

pub async fn profile_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "bot profili");
    let brand = Brand { embed_colour: embed_colour(input.raw("embed_colour"))? };
    if *state.settings.get::<Brand>(&state.db, guild_id).await.map_err(&failed)? != brand {
        state.settings.set(&state.db, guild_id, brand).await.map_err(&failed)?;
    }
    let new = BotProfile {
        nick: optional(input, "nick", presence::MAX_NICK_LEN)?,
        bio: optional(input, "bio", presence::MAX_BIO_LEN)?,
        avatar_url: image_url(input, "avatar_url")?,
        banner_url: image_url(input, "banner_url")?,
    };
    let old = state.settings.get::<BotProfile>(&state.db, guild_id).await.map_err(&failed)?;
    if *old == new {
        return Ok(());
    }
    presence::apply_profile(&state.http, guild_id, &old, &new).await.map_err(|e| match e {
        ProfileError::Image => input.at("", "adres"),
        ProfileError::Discord => "discord",
    })?;
    state.settings.set(&state.db, guild_id, new).await.map_err(&failed)
}

// ---------------------------------------------------------------- Bot durumu (bot sahibi)

/// Sistem sayfasındaki durum formu.
pub async fn presence_form(state: &WebState, csrf: &str, flash: Option<&str>) -> String {
    let current = presence::load(&state.redis).await.unwrap_or_default();
    let select = |name: &str, items: &[(&str, &str)], selected: &str| {
        let mut out = format!("<select name=\"{name}\">");
        for (key, label) in items {
            let _ = write!(out, "<option value=\"{key}\"{}>{label}</option>", if *key == selected { " selected" } else { "" });
        }
        out + "</select>"
    };
    let message = match flash {
        Some("kaydedildi") => "<div class=\"flash ok\">✅ Durum güncellendi.</div>",
        Some("gecersiz") => "<div class=\"flash err\">❌ Geçersiz değer: etkinlik seçtiysen metin yazmalısın (en fazla 100 karakter).</div>",
        Some("hata") => "<div class=\"flash err\">❌ Kaydedilemedi; biraz sonra tekrar dene.</div>",
        _ => "",
    };
    format!(
        "{message}<form method=\"post\" data-yerinde action=\"/panel/sistem/durum\"><input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">{status}{activity}{text}\
         <div class=\"savebar\"><button>Durumu kaydet</button></div></form>\
         <p class=\"note\">Bütün sunucularda aynı görünür ve bot yeniden başlasa da korunur.</p>",
        csrf = escape(csrf),
        status = field("Durum", &select("status", presence::STATUSES, &current.status), ""),
        activity = field("Etkinlik türü", &select("activity", presence::ACTIVITIES, &current.activity), ""),
        text = field("Etkinlik metni", &text_input("text", &current.text, "/yardım · axbot", presence::MAX_ACTIVITY_LEN), ""),
    )
}

pub async fn presence_save(State(state): State<WebState>, headers: HeaderMap, Form(form): Form<Vec<(String, String)>>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let get = |key: &str| form.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str());
    if !state.panel.is_owner(session.user) || get("csrf") != session.csrf {
        return forbidden();
    }
    let back = |code: &str| Redirect::to(&format!("/panel/sistem?durum={code}")).into_response();
    let Some(new) = Presence::parse(get("status"), get("activity"), get("text")) else {
        return back("gecersiz&alan=text");
    };
    if let Err(e) = presence::save(&state.redis, &new).await {
        warn!(error = ?e, "Panel: bot durumu kaydedilemedi");
        return back("hata");
    }
    if let Some(shards) = state.panel.shards.get() {
        presence::apply(shards, &new).await;
    }
    info!(user = %session.user, status = %new.status, activity = %new.activity, "Panelden bot durumu değiştirildi");
    back("kaydedildi")
}

#[cfg(test)]
mod tests {
    use super::embed_colour;

    #[test]
    fn embed_colour_parses_and_drops_default() {
        assert_eq!(embed_colour("#ff00aa"), Ok(Some(0xFF00AA)));
        // Varsayılan (serenity `BLURPLE`) saklanmaz.
        assert_eq!(embed_colour("#7289DA"), Ok(None));
        assert_eq!(embed_colour(""), Ok(None));
        assert_eq!(embed_colour("mavi"), Err("renk"));
    }
}
