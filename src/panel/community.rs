//! Topluluk araçları, panel ayarları (bot yöneticisi rolleri), yayın / YouTube duyuruları,
//! otomatik cevaplar ve davet sıralaması sayfaları.

use std::fmt::Write as _;

use poise::serenity_prelude::{ChannelId, GuildId, RoleId};
use tracing::warn;

use super::plugins::{checkbox, checklist, field, message_editor, section, Embed, Input, Options, Preview, Tabs};
use crate::autoresponder::{self, MatchMode};
use super::schema::{self, Field, Kind};
use crate::community::{self, CommunitySettings};
use crate::streams::{self, Platform};
use crate::web::{escape, WebState};
use crate::youtube;

fn text_input(name: &str, value: &str, placeholder: &str, max: usize) -> String {
    format!(
        "<input type=\"text\" class=\"wide\" name=\"{name}\" value=\"{}\" maxlength=\"{max}\" placeholder=\"{}\">",
        escape(value),
        escape(placeholder)
    )
}


fn channel_name(options: &Options, id: u64) -> String {
    options.channels.iter().find(|(known, _)| *known == id).map_or_else(|| "(silinmiş kanal)".to_owned(), |(_, name)| format!("# {name}"))
}

fn preview(text: &str, max: usize) -> String {
    let flat = text.replace('\n', " ");
    if flat.chars().count() <= max { flat } else { flat.chars().take(max).collect::<String>() + "…" }
}

fn failed(guild_id: GuildId, what: &'static str) -> impl Fn(anyhow::Error) -> &'static str {
    move |e| {
        warn!(guild = %guild_id, error = ?e, "Panel: {what} kaydedilemedi");
        "hata"
    }
}

fn channel_opt(options: &Options, name: &str, selected: Option<u64>) -> String {
    Options::select(name, &options.channels, "# ", selected, "— Kapalı —")
}

// ---------------------------------------------------------------- Topluluk araçları

static STICKY: Field = Field {
    key: "sticky",
    label: "Sabit mesajlar",
    hint: "",
    kind: Kind::List {
        item: &[
            Field { key: "channel", label: "Kanal", hint: "Boş bırakırsan yeni sabit mesaj eklenmez. Kanalda zaten varsa metni değişir.", kind: Kind::Channel },
            Field {
                key: "text",
                label: "Mesaj",
                hint: "Kanala her birkaç mesajda bir yeniden gönderilir, eskisi silinir; böylece hep en altta kalır. Kimseyi etiketlemez.",
                kind: Kind::Text {
                    max: community::MAX_STICKY_LEN,
                    placeholder: "Kuralları okumadan yazmayın!",
                    preview: Preview::Embed(Embed { colour: "#faa61a", footer: "📌 Sabit mesaj", ..Embed::DEFAULT }),
                },
            },
        ],
        max: community::MAX_STICKY,
        unique: &["channel"],
        replace: true,
        empty: "Henüz sabit mesaj yok.",
        add: "Yeni sabit mesaj",
    },
};

pub async fn community_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let settings = state.settings.get::<CommunitySettings>(&state.db, guild_id).await?;

    let mut tabs = Tabs::default();
    tabs.add("Mesajlar", &schema::list_section(&STICKY, &serde_json::to_value(&settings.sticky)?, options));
    tabs.add("Oyunlar", &section(
        "Sayma oyunu",
        field(
            "Sayma kanalı",
            &channel_opt(options, "counting_channel", settings.counting_channel),
            "Üyeler sırayla 1, 2, 3… yazar. Yanlış sayı ya da aynı kişinin art arda yazması sayımı sıfırlar; rekor tutulur.",
        ),
    ));
    tabs.add("Oyunlar", &section(
        "Kelime zinciri",
        field(
            "Kelime zinciri kanalı",
            &channel_opt(options, "word_chain_channel", settings.word_chain_channel),
            "Her üye, bir öncekinin son harfiyle başlayan tek bir kelime yazar. Aynı kişi art arda yazamaz, kullanılmış kelime tekrar yazılamaz, \
             ğ ile biten kelime kabul edilmez. Kanalı değiştirirsen zincir sıfırlanır. Kelimelerin sözlükte olup olmadığı denetlenmez.",
        ),
    ));
    tabs.add("Kanallar", &section(
        "İtiraflar",
        field("İtiraf kanalı", &channel_opt(options, "confession_channel", settings.confession_channel), "Üyeler <code>/itiraf</code> ile adları görünmeden yazar.")
            + &field(
                "Yazarın bildirileceği yetkili kanalı",
                &channel_opt(options, "confession_log_channel", settings.confession_log_channel),
                "Seçersen her itirafın kimden geldiği bu kanala yazılır (kötüye kullanıma karşı); üyeye de yetkililerin görebildiği söylenir. \
                 Boşsa yazar hiçbir yere kaydedilmez.",
            ),
    ));
    tabs.add("Üyeler", &section(
        "Üyeler",
        checkbox("persist_roles", settings.persist_roles, "Kalıcı roller: sunucudan ayrılıp 30 gün içinde dönen üyeye eski rollerini geri ver")
            + "<p class=\"note\">Yetki içeren, bota ait ya da botun rolünün üstündeki roller geri verilmez.</p>"
            + &field(
                "Ses kanalında dakika başına XP",
                &format!("<input type=\"number\" name=\"voice_xp\" value=\"{}\" min=\"0\" max=\"{}\">", settings.voice_xp_per_min, community::MAX_VOICE_XP),
                "0 = kapalı. XP, üye ses kanalından çıkınca toplu eklenir (tek seferde en fazla 10 saatlik).",
            )
            + &checkbox(
                "voice_xp_idle",
                settings.voice_xp_idle,
                "Süzgeci kapat: AFK kanalındaki, sesi kapalı / sağır ya da kanalda yalnız olan üyeler de ses XP'si alsın",
            )
            + "<p class=\"note\">AFK: üyeler <code>/afk</code> yazar; ayar gerekmez.</p>",
    ));
    tabs.add("Kanallar", &section(
        "Klip kanalı (AxT Capture)",
        field(
            "Klip kanalı",
            &channel_opt(options, "clip_channel", settings.clip_channel),
            "Bu kanala gönderilen her video klip sayılır ve 🎬 ile işaretlenir; sıralama: <code>/eğlence klipler</code>.",
        ) + "<p class=\"note\"><b>AxT Capture'dan tek tıkla göndermek için:</b> Discord'da klip kanalı → Kanalı Düzenle → Entegrasyonlar → Webhook'lar → \
             Yeni Webhook; adını kendi adın yap (sıralamada bu ad görünür), adresini kopyala ve AxT Capture → Ayarlar → Discord webhook alanına yapıştır. \
             Her üye kendi adıyla ayrı bir webhook oluşturursa sıralamada ayrı sayılır. Discord'a elle yüklenen videolar da üyenin kendi adına sayılır.</p>",
    ));
    tabs.add("Ödüller", &section(
        "Sezon ödülleri",
        field(
            "Kazananların duyurulacağı kanal",
            &channel_opt(options, "season_channel", settings.season_channel),
            "Her Pazartesi haftanın, her ayın 1'inde ayın en çok XP kazanan ilk üç üyesi burada duyurulur. Boşsa duyuru yapılmaz.",
        ) + &field(
            "Birincinin ödülü (🪙)",
            &format!("<input type=\"number\" name=\"season_reward\" value=\"{}\" min=\"0\" max=\"{}\">", settings.season_reward, community::MAX_SEASON_REWARD),
            "İkinci yarısını, üçüncü çeyreğini alır. 0 = yalnızca duyuru.",
        ),
    ));
    tabs.add("Mesajlar", &section(
        "Takviye (boost) teşekkürü",
        field(
            "Teşekkür kanalı",
            &channel_opt(options, "boost_channel", settings.boost_channel),
            "Bir üye sunucuya takviye yapınca burada teşekkür edilir. Boşsa kapalı.",
        ) + &field(
            "Mesaj",
            &message_editor("boost_message", Some(&settings.boost_message), "Boşsa hazır metin: 💖 {kullanıcı} sunucumuza takviye yaptı…", community::MAX_BOOST_MESSAGE, &["{kullanıcı}", "{isim}", "{sunucu}", "{sayı}"]),
            "<code>{kullanıcı}</code> etiket, <code>{isim}</code> ad, <code>{sunucu}</code> sunucu adı, <code>{sayı}</code> toplam takviye sayısı.",
        ) + &field(
            "Ek ödül rolü",
            &Options::select("boost_role", &options.roles, "@ ", settings.boost_role, "— Yok —"),
            "Discord'un kendi takviyeci rolüne ek olarak verilir (isteğe bağlı). Takviye bitince Discord kendi rolünü alır; bu rol kalır.",
        ),
    ));
    let mode_options: String = crate::engage::QuestionMode::ALL
        .iter()
        .map(|m| format!("<option value=\"{}\"{}>{}</option>", m.key(), if crate::engage::QuestionMode::from_key(&settings.qotd_mode) == *m { " selected" } else { "" }, m.label()))
        .collect();
    tabs.add("Etkileşim", &section(
        "Günün sorusu",
        field("Kanal", &channel_opt(options, "qotd_channel", settings.qotd_channel), "Her gün bir soru ya da \"hangisini seçerdin?\" anketi gönderilir. Boşsa kapalı.")
            + &field("Tür", &format!("<select name=\"qotd_mode\">{mode_options}</select>"), "")
            + &field(
                "Saat (Türkiye)",
                &format!("<input type=\"number\" name=\"qotd_hour\" value=\"{}\" min=\"0\" max=\"23\">", settings.qotd_hour.unwrap_or(crate::engage::DEFAULT_QOTD_HOUR)),
                "",
            )
            + &checkbox("qotd_thread", settings.qotd_thread, "Her soruya tartışma alt başlığı aç")
            + "<p class=\"note\">Saate göre cevap: otomatik cevap ve özel komutlarda <code>{saat}</code> ve <code>{gün}</code> kullanılabilir,                ör. <code>{eğer:{saat}&lt;12|Günaydın ☀️ https://…/sabah.gif|İyi akşamlar 🌙}</code>.</p>"
            + &field(
                "Kendi soruların",
                &format!("<textarea name=\"qotd_questions\" rows=\"5\" placeholder=\"Satır başına bir soru\">{}</textarea>", escape(&settings.qotd_questions.join("\n"))),
                &format!("Satır başına bir soru (en fazla {}). Önce bunlar sorulur, sonra hazır Türkçe liste.", crate::engage::MAX_CUSTOM_QUESTIONS),
            ),
    ));
    tabs.add("Etkileşim", &section(
        "Haftalık özet ve haftanın üyesi",
        field("Özet kanalı", &channel_opt(options, "recap_channel", settings.recap_channel), "Her Pazartesi geçen haftanın mesaj, ses, giriş / çıkış sayıları ile en aktif kanal ve üyeleri yazılır.")
            + &field(
                "Haftanın üyesi rolü",
                &Options::select("weekly_role", &options.roles, "@ ", settings.weekly_role, "— Yok —"),
                "Haftanın XP birincisine verilir, bir sonraki hafta yeni birinciye geçer. Ödüller sekmesindeki sezon kanalı seçili olmalı.",
            )
            + &checkbox("recap_ai", settings.recap_ai, "Özete yapay zekâ yorumu ekle (modele yalnız sayılar gider)")
            + &checkbox("thanks_rep", settings.thanks_rep, "Teşekkür puanı: \"teşekkürler @üye\" yazılınca ya da teşekkürle yanıt verilince üyeye itibar ver (günde bir, 💖)"),
    ));
    tabs.add("Etkileşim", &section(
        "DISBOARD öne çıkarma hatırlatıcısı",
        checkbox("bump_enabled", settings.bump_enabled, "Açık: <code>/bump</code> yapana teşekkür et, 2 saat sonra hatırlat")
            + &field("Hatırlatmada etiketlenecek rol", &Options::select("bump_role", &options.roles, "@ ", settings.bump_role, "— Etiketleme —"), "")
            + &field("Öne çıkarana para", &format!("<input type=\"number\" name=\"bump_reward\" value=\"{}\" min=\"0\" max=\"{}\">", settings.bump_reward, crate::engage::MAX_BUMP_REWARD), "0 = yok.")
            + &field("Öne çıkarana XP", &format!("<input type=\"number\" name=\"bump_xp\" value=\"{}\" min=\"0\" max=\"{}\">", settings.bump_xp, crate::engage::MAX_BUMP_REWARD), "0 = yok.")
            + "<p class=\"note\">DISBOARD botu sunucuda olmalı. Hatırlatma, öne çıkarmanın yapıldığı kanala gönderilir.</p>",
    ));
    Ok((tabs.render(), settings.is_active()))
}

pub async fn community_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "topluluk ayarı");
    let counting_channel = input.channel("counting_channel")?.map(ChannelId::get);
    let word_chain_channel = input.channel("word_chain_channel")?.map(ChannelId::get);
    let confession_channel = input.channel("confession_channel")?.map(ChannelId::get);
    let confession_log_channel = input.channel("confession_log_channel")?.map(ChannelId::get);
    let voice_xp_per_min = input.number("voice_xp", 0, community::MAX_VOICE_XP)?;
    let season_channel = input.channel("season_channel")?.map(ChannelId::get);
    let clip_channel = input.channel("clip_channel")?.map(ChannelId::get);
    let season_reward = if input.raw("season_reward").is_empty() { 0 } else { input.number("season_reward", 0, community::MAX_SEASON_REWARD)? };
    let boost_channel = input.channel("boost_channel")?.map(ChannelId::get);
    let boost_message = input.raw("boost_message").to_owned();
    if boost_message.chars().count() > community::MAX_BOOST_MESSAGE {
        return Err("metin");
    }
    let boost_role = input.id("boost_role", &input.options.roles, "rol")?;
    let qotd_questions = crate::engage::parse_questions(input.raw("qotd_questions"))?;
    let qotd_hour = u8::try_from(input.number("qotd_hour", 0, 23)?).map_err(|_| "sayi")?;
    let bump_reward = if input.raw("bump_reward").is_empty() { 0 } else { input.number("bump_reward", 0, crate::engage::MAX_BUMP_REWARD)? };
    let bump_xp = if input.raw("bump_xp").is_empty() { 0 } else { input.number("bump_xp", 0, crate::engage::MAX_BUMP_REWARD)? };

    let current = state.settings.get::<CommunitySettings>(&state.db, guild_id).await.map_err(&failed)?;
    let mut settings = (*current).clone();
    let sticky = schema::list_apply(&STICKY, input, &serde_json::to_value(&settings.sticky).map_err(|_| "hata")?)?;
    settings.sticky = serde_json::from_value(sticky).map_err(|_| "hata")?;
    settings.counting_channel = counting_channel;
    if settings.word_chain_channel != word_chain_channel {
        community::reset_word_chain(&state.redis, guild_id).await;
    }
    settings.word_chain_channel = word_chain_channel;
    settings.confession_channel = confession_channel;
    settings.confession_log_channel = confession_log_channel;
    settings.persist_roles = input.checked("persist_roles");
    settings.voice_xp_per_min = voice_xp_per_min;
    settings.voice_xp_idle = input.checked("voice_xp_idle");
    settings.season_channel = season_channel;
    settings.clip_channel = clip_channel;
    settings.season_reward = season_reward;
    settings.boost_channel = boost_channel;
    settings.boost_message = boost_message;
    settings.boost_role = boost_role;
    settings.qotd_channel = input.channel("qotd_channel")?.map(ChannelId::get);
    settings.qotd_mode = crate::engage::QuestionMode::from_key(input.raw("qotd_mode")).key().to_owned();
    settings.qotd_hour = Some(qotd_hour);
    settings.qotd_thread = input.checked("qotd_thread");
    settings.qotd_questions = qotd_questions;
    settings.recap_channel = input.channel("recap_channel")?.map(ChannelId::get);
    settings.weekly_role = input.id("weekly_role", &input.options.roles, "rol")?;
    settings.bump_enabled = input.checked("bump_enabled");
    settings.recap_ai = input.checked("recap_ai");
    settings.thanks_rep = input.checked("thanks_rep");
    settings.bump_role = input.id("bump_role", &input.options.roles, "rol")?;
    settings.bump_reward = bump_reward;
    settings.bump_xp = bump_xp;
    state.settings.set(&state.db, guild_id, settings).await.map_err(&failed)
}

// ---------------------------------------------------------------- Panel ayarları

pub async fn settings_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let settings = state.settings.get::<CommunitySettings>(&state.db, guild_id).await?;
    let out = section(
        "Bot yöneticisi rolleri",
        field(
            "Paneli kullanabilen ek roller",
            &checklist("manager_role", &options.all_roles, "@ ", &settings.manager_roles),
            "Sunucu sahibi ile 'Yönetici' ya da 'Sunucuyu Yönet' izni olanlar paneli zaten kullanabilir. Buradan seçtiğin rollerdeki üyeler de \
             bu sunucunun bütün panel ayarlarını değiştirebilir; yalnızca güvendiğin rolleri seç.",
        ) + "<p class=\"note\">Değişiklik en geç bir dakika içinde geçerli olur. Slash komutların izinleri Discord'dan ayarlanır: \
             Sunucu Ayarları → Entegrasyonlar → AxBot.</p>"
            + &format!(
                "<p class=\"note\">Komutlar Discord'da eksik ya da eski görünüyorsa: <a href=\"/panel/sunucu/{guild_id}/komutlar\">Slash komut tanısı ve yeniden eşitleme</a>.</p>"
            ),
    );
    let mut out = out;
    let backup = state.settings.get::<crate::backup::BackupSettings>(&state.db, guild_id).await?;
    let mut every = String::from("<select name=\"backup_every\">");
    for days in crate::backup::AUTO_DAYS {
        let label = match days {
            0 => "Kapalı".to_owned(),
            1 => "Her gün".to_owned(),
            d => format!("{d} günde bir"),
        };
        let _ = std::fmt::Write::write_fmt(&mut every, format_args!("<option value=\"{days}\"{}>{label}</option>", if backup.every_days == days { " selected" } else { "" }));
    }
    every.push_str("</select>");
    let last = if backup.last_unix > 0 {
        chrono::DateTime::from_timestamp(backup.last_unix, 0).map_or_else(String::new, |t| format!(" Son otomatik yedek: {} (UTC).", t.format("%d.%m.%Y %H:%M")))
    } else {
        String::new()
    };
    out.push_str(&section(
        "Zamanlanmış sunucu yedeği",
        field(
            "Otomatik yedek",
            &every,
            &format!("Roller, kanallar ve izinler yedeklenir (mesajlar değil). Son 3 otomatik yedek tutulur; /yedek liste ile görünür, /yedek yükle ile geri yüklenir.{last}"),
        ) + &format!("<p style=\"margin-top:8px;\"><a href=\"/panel/sunucu/{guild_id}/sablonlar\" class=\"btn sm\">🧩 Sunucu Şablonları Sayfası</a></p>"),
    ));
    out.push_str(&section(
        "Ayarları dışa / içe aktar",
        format!(
            "<p><a href=\"/panel/sunucu/{guild_id}/ayarlar-disa-aktar\">⬇️ Bu sunucunun eklenti ayarlarını indir (JSON)</a></p>"
        ) + &field(
            "İçe aktarılacak dosyanın içeriği",
            "<textarea name=\"import_json\" rows=\"5\" placeholder=\"İndirdiğin dosyanın içeriğini buraya yapıştır; boş bırakırsan bir şey değişmez.\"></textarea>",
            "Eklenti ayarlarının ÜZERİNE yazar. Rol menüleri, gömülü mesajlar, etkinlikler ve bot profili taşınmaz. Başka sunucudan geliyorsa kanal ve rolleri \
             sonra Sağlık kontrolü sayfasından düzelt.",
        ),
    ));
    Ok((out, !settings.manager_roles.is_empty()))
}

pub async fn settings_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "panel ayarı");
    let manager_roles = input.ids("manager_role", &input.options.all_roles, "rol")?;
    if manager_roles.len() > 15 {
        return Err("limit");
    }
    let current = state.settings.get::<CommunitySettings>(&state.db, guild_id).await.map_err(&failed)?;
    let mut settings = (*current).clone();
    settings.manager_roles = manager_roles;
    let every_days: u32 = input.raw("backup_every").parse().ok().filter(|d| crate::backup::AUTO_DAYS.contains(d)).unwrap_or(0);
    let import = input.raw("import_json").trim().to_owned();
    // İçe aktarma önce doğrulanır; hatalıysa bu sayfadaki diğer değişiklikler de yazılmaz.
    if !import.is_empty() {
        super::transfer::import(state, guild_id, &import).await?;
        // Dosyadaki yönetici rolleri / yedek ayarı yazıldı; formdakiler onların üzerine yazılmasın.
        return Ok(());
    }
    state.settings.set(&state.db, guild_id, settings).await.map_err(&failed)?;
    let backup = state.settings.get::<crate::backup::BackupSettings>(&state.db, guild_id).await.map_err(&failed)?;
    if backup.every_days != every_days {
        state.settings.set(&state.db, guild_id, crate::backup::BackupSettings { every_days, ..(*backup).clone() }).await.map_err(&failed)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Yayın ve video duyuruları

pub async fn stream_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let videos = youtube::list(&state.db, guild_id).await?;
    let lives = streams::list(&state.db, guild_id).await?;

    let mut list = String::new();
    if videos.is_empty() && lives.is_empty() {
        list.push_str("<p class=\"note\">Henüz takip edilen kanal yok.</p>");
    } else {
        list.push_str("<table><tr><th>Platform</th><th>Kanal</th><th>Duyuru kanalı</th><th>Sil</th></tr>");
        for sub in &videos {
            let _ = write!(
                list,
                "<tr><td>YouTube</td><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"sub_del\" value=\"youtube:{}\"></td></tr>",
                escape(&sub.name),
                escape(&channel_name(options, sub.channel_id.get())),
                escape(&sub.yt_channel_id)
            );
        }
        for sub in &lives {
            let _ = write!(
                list,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"sub_del\" value=\"{}:{}\"></td></tr>",
                sub.platform.label(),
                escape(&sub.login),
                escape(&channel_name(options, sub.channel_id.get())),
                sub.platform.as_str(),
                escape(&sub.login)
            );
        }
        list.push_str("</table>");
    }
    let mut out = section("Takip edilen kanallar", list);

    let note = |platform: Platform| if state.streams.is_configured(platform) { "" } else { " (anahtar yok)" };
    let platforms = format!(
        "<select name=\"sub_platform\"><option value=\"youtube\">YouTube — yeni video</option>\
         <option value=\"twitch\">Twitch — canlı yayın{}</option><option value=\"kick\">Kick — canlı yayın{}</option></select>",
        note(Platform::Twitch),
        note(Platform::Kick)
    );
    out.push_str(&section(
        "Yeni kanal",
        field("Platform", &platforms, "")
            + &field(
                "Kanal",
                &text_input("sub_source", "", "@kanal · https://youtube.com/@kanal · twitch kullanıcı adı", 200),
                "Boş bırakırsan yeni kanal eklenmez.",
            )
            + &field("Duyuru kanalı", &channel_opt(options, "sub_channel", None), "")
            + &field("Etiketlenecek rol", &Options::select("sub_role", &options.all_roles, "@ ", None, "— Yok —"), "")
            + "<p class=\"note\">YouTube anahtar gerektirmez (5 dakikada bir kontrol). Twitch ve Kick için bot sahibi <code>.env</code> dosyasına \
               <code>TWITCH_CLIENT_ID</code> / <code>KICK_CLIENT_ID</code> ve gizli anahtarlarını yazmalı. Reddit, Bluesky, Rumble, RSS ve podcast için \
               “Sosyal akışlar” sayfasını kullan.</p>",
    ));
    Ok((out, !videos.is_empty() || !lives.is_empty()))
}

pub async fn stream_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "yayın duyurusu");
    // 1) Doğrula.
    let mut removals: Vec<(String, String)> = Vec::new();
    for raw in input.all("sub_del") {
        let (platform, id) = raw.split_once(':').ok_or("hata")?;
        if !matches!(platform, "youtube" | "twitch" | "kick") || id.is_empty() || id.len() > 64 {
            return Err("hata");
        }
        removals.push((platform.to_owned(), id.to_owned()));
    }
    let source = input.raw("sub_source");
    let addition = if source.is_empty() {
        None
    } else {
        if source.chars().count() > 200 {
            return Err("metin");
        }
        let platform = input.raw("sub_platform").to_owned();
        if !matches!(platform.as_str(), "youtube" | "twitch" | "kick") {
            return Err("hata");
        }
        let channel = input.channel("sub_channel")?.ok_or("kanal")?;
        let role = input.id("sub_role", &input.options.all_roles, "rol")?.map(RoleId::new);
        Some((platform, channel, role))
    };

    // 2) Uygula.
    for (platform, id) in removals {
        match Platform::from_db(&platform) {
            Some(platform) => streams::remove(&state.db, guild_id, platform, &id).await.map(|_| ()).map_err(&failed)?,
            None => youtube::remove(&state.db, guild_id, &id).await.map(|_| ()).map_err(&failed)?,
        }
    }
    let Some((platform, channel_id, role_id)) = addition else {
        return Ok(());
    };
    match Platform::from_db(&platform) {
        None => {
            if youtube::count(&state.db, guild_id).await.map_err(&failed)? >= youtube::MAX_PER_GUILD {
                return Err("limit");
            }
            let yt_channel_id = youtube::resolve_channel(&state.http_client, source).await.map_err(|_| input.at("sub_source", "kaynak"))?;
            let feed = youtube::fetch_feed(&state.http_client, &yt_channel_id).await.map_err(|_| input.at("sub_source", "kaynak"))?;
            let sub = youtube::Subscription { yt_channel_id, name: feed.channel_name.chars().take(100).collect(), channel_id, role_id };
            youtube::add(&state.db, guild_id, &sub, feed.videos.first().map(|v| v.id.as_str())).await.map_err(&failed)
        }
        Some(platform) => {
            if !state.streams.is_configured(platform) {
                return Err("anahtar");
            }
            if streams::count(&state.db, guild_id).await.map_err(&failed)? >= streams::MAX_SUBSCRIPTIONS_PER_GUILD {
                return Err("limit");
            }
            let login = streams::normalize_login(source).ok_or_else(|| input.at("sub_source", "kaynak"))?;
            match state.streams.resolve(platform, &login).await {
                Ok(Some(_)) => {}
                _ => return Err(input.at("sub_source", "kaynak")),
            }
            streams::upsert(&state.db, guild_id, &streams::Subscription { platform, login, channel_id, role_id }).await.map_err(&failed)
        }
    }
}

// ---------------------------------------------------------------- Otomatik cevaplar

const MODES: [(MatchMode, &str); 3] = [
    (MatchMode::Word, "Kelime olarak geçerse (önerilen)"),
    (MatchMode::Exact, "Mesajın tamamı buysa"),
    (MatchMode::Starts, "Mesaj bununla başlıyorsa"),
];

pub async fn reply_fields(state: &WebState, guild_id: GuildId) -> anyhow::Result<(String, bool)> {
    let rules = state.autoresponder.rules(&state.db, guild_id).await?;
    let mut list = String::new();
    if rules.is_empty() {
        list.push_str("<p class=\"note\">Henüz otomatik cevap yok.</p>");
    } else {
        list.push_str("<table><tr><th>Tetikleyici</th><th>Eşleşme</th><th>Cevap</th><th>Sil</th></tr>");
        for rule in rules.iter() {
            let _ = write!(
                list,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"reply_del\" value=\"{}\"></td></tr>",
                escape(&rule.trigger),
                rule.mode.label(),
                escape(&preview(&rule.response, 90)),
                rule.id
            );
        }
        list.push_str("</table>");
    }
    let mut modes = String::from("<select name=\"reply_mode\">");
    for (mode, label) in MODES {
        let _ = write!(modes, "<option value=\"{}\">{label}</option>", mode.db());
    }
    modes.push_str("</select>");
    let mut out = section("Otomatik cevaplar", list);
    out.push_str(&section(
        "Yeni otomatik cevap",
        field("Tetikleyici", &text_input("reply_trigger", "", "selam", 100), "Boş bırakırsan yeni cevap eklenmez. Aynı tetikleyici varsa cevabı değişir.")
            + &field("Eşleşme", &modes, "")
            + &field(
                "Cevap",
                &message_editor("reply_text", None, "Aleyküm selam {kullanıcı}!", 1500, &["{kullanıcı}"]),
                &("<code>{kullanıcı}</code> yazanı etiketler, <code>{isim}</code> adını yazar. Kanal başına 5 saniyede bir cevap verilir.<br>".to_owned() + super::plugins::SCRIPT_HINT),
            ),
    ));
    Ok((out, !rules.is_empty()))
}

pub async fn reply_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "otomatik cevap");
    let removed = input.all("reply_del").into_iter().map(|raw| raw.parse::<i64>().map_err(|_| "hata")).collect::<Result<Vec<_>, _>>()?;
    let trigger = autoresponder::normalize(input.raw("reply_trigger"));
    let raw_trigger_given = !input.raw("reply_trigger").is_empty();
    let addition = if raw_trigger_given {
        let response = input.text("reply_text")?.ok_or("bos")?;
        if trigger.is_empty() || trigger.chars().count() > 100 {
            return Err(input.at("reply_trigger", "metin"));
        }
        let mode = MODES.iter().find(|(mode, _)| mode.db() == input.raw("reply_mode")).map(|(mode, _)| *mode).ok_or("hata")?;
        Some((response, mode))
    } else {
        None
    };

    let rules = state.autoresponder.rules(&state.db, guild_id).await.map_err(&failed)?;
    let remaining = rules.iter().filter(|r| !removed.contains(&r.id)).count();
    if addition.is_some() && !rules.iter().any(|r| r.trigger == trigger) && remaining >= autoresponder::MAX_RULES {
        return Err("limit");
    }
    for rule in rules.iter().filter(|r| removed.contains(&r.id)) {
        state.autoresponder.remove(&state.db, guild_id, &rule.trigger).await.map_err(&failed)?;
    }
    if let Some((response, mode)) = addition {
        let author = state.cache.current_user().id;
        state.autoresponder.set(&state.db, guild_id, &trigger, &response, mode, author).await.map_err(&failed)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Davet takibi

pub static SERVER_TAG: super::schema::Schema = super::schema::Schema {
    title: "Sunucu etiketi rolü",
    fields: &[
        Field { key: "enabled", label: "Sunucu etiketi rolü açık", hint: "", kind: Kind::Bool },
        Field {
            key: "role",
            label: "Etiket rolü",
            hint: "Sunucunun etiketini profilinde taşıyan üyeye verilir, etiketi çıkarınca alınır. Botun rolü bu rolün üstünde olmalı.",
            kind: Kind::Role { give: true },
        },
        Field { key: "thanks_channel", label: "Teşekkür kanalı", hint: "Boşsa teşekkür mesajı gönderilmez.", kind: Kind::Channel },
        Field {
            key: "thanks_message",
            label: "Teşekkür mesajı",
            hint: "<code>{kullanıcı}</code> üyeyi etiketler. Boşsa varsayılan metin.",
            kind: Kind::Line { max: 300, placeholder: crate::servertag::DEFAULT_THANKS, check: None },
        },
        Field { key: "log_channel", label: "Log kanalı", hint: "Takma ve çıkarma kayıtları. Boşsa yazılmaz.", kind: Kind::Channel },
        Field {
            key: "scan",
            label: "Aktif üyeleri arka planda tara",
            hint: "Etiket bilgisi normalde üye mesaj yazınca okunur. Açıksa son 7 günde aktif üyeler saatte bir Discord'dan sorulur \
                   (sessiz ama etiketi değiştiren üyeler de yakalanır). İstatistik modülünün üye verisini kullanır.",
            kind: Kind::Bool,
        },
        Field { key: "scan_per_hour", label: "Saatte taranacak üye", hint: "10–1000. Büyük sunucularda düşük tut.", kind: Kind::Number { min: 10, max: 1000 } },
        Field {
            key: "",
            label: "Durumu görmek için: <code>/rol etiket-durumu</code>. Sunucu etiketi Discord'da yalnızca etiket açabilen sunucularda vardır.",
            hint: "",
            kind: Kind::Note,
        },
    ],
    store: super::schema::store::<crate::servertag::ServerTagSettings>(),
    enabled_by: Some("enabled"),
    extra: None,
    verify: None,
};

pub static REGISTRATION: super::schema::Schema = super::schema::Schema {
    title: "Üye kaydı",
    fields: &[
        Field { key: "enabled", label: "Kayıt sistemi açık", hint: "", kind: Kind::Bool },
        Field {
            key: "unregistered_role",
            label: "Kayıtsız rolü",
            hint: "Sunucuya giren üyeye verilir, kayıtla alınır. Kanalların çoğunu bu role kapatıp yalnızca kayıt kanalını açık bırak.",
            kind: Kind::Role { give: true },
        },
        Field { key: "channel", label: "Kayıt kanalı", hint: "Yeni üye için karşılama ve kayıt butonları buraya gelir.", kind: Kind::Channel },
        Field {
            key: "staff_role",
            label: "Kayıt yetkilisi rolü",
            hint: "Bu rol kayıt yapabilir. 'Rolleri Yönet' ve 'Kullanıcı Adlarını Yönet' izni olanlar da yapabilir.",
            kind: Kind::Role { give: false },
        },
        Field {
            key: "roles",
            label: "Kayıt rolleri",
            hint: "",
            kind: Kind::List {
                item: &[
                    Field { key: "role", label: "Rol", hint: "", kind: Kind::Role { give: true } },
                    Field { key: "label", label: "Buton yazısı", hint: "Boşsa rolün adı.", kind: Kind::Line { max: 40, placeholder: "Erkek", check: None } },
                    Field {
                        key: "",
                        label: "Kayıtta verilebilecek roller (ör. Erkek / Kız / Üye). Karşılama mesajında her biri için bir buton çıkar;                                 <code>/üye kaydet</code> yalnızca bu rolleri verir.",
                        hint: "",
                        kind: Kind::Note,
                    },
                ],
                max: crate::registration::MAX_ROLES,
                unique: &["role"],
                replace: true,
                empty: "Henüz kayıt rolü yok.",
                add: "Yeni kayıt rolü",
            },
        },
        Field {
            key: "name_format",
            label: "İsim biçimi",
            hint: "<code>{tag}</code> sembol, <code>{isim}</code> isim, <code>{yaş}</code> yaş. Boşsa <code>{tag} {isim} | {yaş}</code>.                    Biçimde yaş varsa kayıtta yaş sorulur.",
            kind: Kind::Line { max: 60, placeholder: "{tag} {isim} | {yaş}", check: None },
        },
        Field { key: "tag", label: "Sembol", hint: "İsmin başına konur (ör. ★). Boş olabilir.", kind: Kind::Line { max: 8, placeholder: "★", check: None } },
        Field { key: "min_age", label: "En düşük yaş", hint: "0 = sınır yok.", kind: Kind::Number { min: 0, max: 99 } },
        Field {
            key: "self_role",
            label: "Kendi kendine kayıt rolü",
            hint: "Doluysa karşılamada <b>Kayıt ol</b> butonu çıkar; üye ismini (ve yaşını) yazıp bu rolü alır, yetkili beklemez.",
            kind: Kind::Role { give: true },
        },
        Field { key: "log_channel", label: "Kayıt log kanalı", hint: "Boşsa olay kayıt kanalına yazılır.", kind: Kind::Channel },
    ],
    store: super::schema::store::<crate::registration::RegistrationSettings>(),
    enabled_by: Some("enabled"),
    extra: Some(|state, guild_id, _| Box::pin(registration_extra(state, guild_id))),
    verify: None,
};

async fn registration_extra(state: &WebState, guild_id: GuildId) -> anyhow::Result<String> {
    let top = crate::registration::counts(&state.db, guild_id, None, 25).await?;
    let mut list = String::new();
    if top.is_empty() {
        list.push_str("<p class=\"note\">Henüz yetkili kaydı yok.</p>");
    } else {
        list.push_str("<table><tr><th>#</th><th>Yetkili</th><th>Toplam</th><th>Son 7 gün</th></tr>");
        let names: Vec<String> = {
            let guild = state.cache.guild(guild_id);
            top.iter()
                .map(|(staff, _, _)| {
                    let id = u64::try_from(*staff).ok().filter(|s| *s != 0).map(poise::serenity_prelude::UserId::new);
                    id.and_then(|id| guild.as_ref().and_then(|g| g.members.get(&id)).map(|m| m.display_name().to_owned()))
                        .unwrap_or_else(|| format!("Kullanıcı {staff}"))
                })
                .collect()
        };
        for (i, ((_, total, week), name)) in top.iter().zip(names).enumerate() {
            let _ = write!(list, "<tr><td>{}</td><td>{}</td><td>{total}</td><td>{week}</td></tr>", i + 1, escape(&name));
        }
        list.push_str("</table>");
    }
    Ok(section("Kayıt sıralaması", list)
        + &section(
            "Komutlar",
            "<p class=\"note\"><code>/üye kaydet</code>, <code>/üye kayıtsız</code> (geri al), <code>/üye kayıt-bilgi</code> (geçmiş, eski isimler),              <code>/üye kayıt-sayısı</code>. Botun rolü kayıt rollerinin ve üyelerin üstünde olmalı; 'Rolleri Yönet' ve 'Kullanıcı Adlarını Yönet' izni gerekir.              Doğrulama modülüyle birlikte kullanılabilir: kayıtsız rolü girişte, doğrulama rolü doğrulanınca verilir.</p>"
                .to_owned(),
        ))
}

pub static INVITES: super::schema::Schema = super::schema::Schema {
    title: "Sahte Davet ve Hızlı Çıkış Filtresi",
    fields: &[
        super::schema::Field {
            key: "fake_account_days",
            label: "Hesap Yaşı Sınırı (Gün)",
            hint: "Sunucuya katıldığında bu günden daha yeni olan hesaplar 'sahte davet' olarak işaretlenir ve sayılmaz (varsayılan: 7 gün, 0 = devre dışı).",
            kind: super::schema::Kind::Number { min: 0, max: 365 },
        },
        super::schema::Field {
            key: "quick_leave_mins",
            label: "Hızlı Çıkış Süresi (Dakika)",
            hint: "Sunucuya katıldıktan sonra bu dakika içinde ayrılanlar 'sahte/hızlı çıkış' olarak işaretlenir (varsayılan: 10 dakika, 0 = devre dışı).",
            kind: super::schema::Kind::Number { min: 0, max: 1440 },
        },
        Field {
            key: "invite_roles",
            label: "Davetle rol",
            hint: "",
            kind: Kind::List {
                item: &[
                    Field {
                        key: "code",
                        label: "Davet",
                        hint: "discord.gg/… bağlantısı ya da yalnızca kodu. Boş bırakırsan yeni kayıt eklenmez.",
                        kind: Kind::Line { max: 64, placeholder: "discord.gg/ornek", check: Some(crate::invites::invite_code) },
                    },
                    Field { key: "role", label: "Verilecek rol", hint: "", kind: Kind::Role { give: true } },
                    Field {
                        key: "",
                        label: "Bu davetle sunucuya giren üyeye rol kendiliğinden verilir (otomatik rolle birlikte). Bir davete birden çok rol için \
                                birden çok satır ekle. Botun <b>Sunucuyu Yönet</b> izni olmalı; yoksa hangi davetin kullanıldığını göremez. \
                                Sunucunun özel URL'si (vanity) ile gelenler bulunamaz.",
                        hint: "",
                        kind: Kind::Note,
                    },
                ],
                max: crate::invites::MAX_INVITE_ROLES,
                unique: &["code", "role"],
                replace: false,
                empty: "Henüz davetle rol yok.",
                add: "Yeni davetle rol",
            },
        },
    ],
    store: super::schema::store::<crate::invites::InviteSettings>(),
    enabled_by: None,
    extra: Some(|state, guild_id, _| Box::pin(invite_extra(state, guild_id))),
    verify: Some(|state, guild_id, old, new| Box::pin(verify_invites(state, guild_id, old, new))),
};

/// Yeni eklenen davet kodu sunucunun gerçek davetlerinden biri olmalı (yazım hatası sessizce kaydedilmesin).
async fn verify_invites(state: &WebState, guild_id: GuildId, old: &serde_json::Value, new: &serde_json::Value) -> Result<(), &'static str> {
    let codes = |v: &serde_json::Value| -> Vec<String> {
        v["invite_roles"].as_array().map(|rows| rows.iter().filter_map(|r| r["code"].as_str().map(str::to_owned)).collect()).unwrap_or_default()
    };
    let known = codes(old);
    let added: Vec<String> = codes(new).into_iter().filter(|c| !known.contains(c)).collect();
    if added.is_empty() {
        return Ok(());
    }
    let invites = guild_id.invites(&state.http).await.map_err(|e| {
        warn!(guild = %guild_id, error = %e, "Panel: davetler okunamadı");
        "davet_izin"
    })?;
    if added.iter().all(|code| invites.iter().any(|i| &i.code == code)) { Ok(()) } else { Err("davet") }
}

/// Davet sayfasında ayarların altındaki sıralama ve açıklama.
async fn invite_extra(state: &WebState, guild_id: GuildId) -> anyhow::Result<String> {
    let top = crate::invites::leaderboard(&state.db, guild_id, 25).await?;
    let mut list = String::new();
    if top.is_empty() {
        list.push_str("<p class=\"note\">Henüz kayıtlı davet yok. Bot, sunucuya katılan üyenin hangi davetle geldiğini kendiliğinden kaydeder.</p>");
    } else {
        list.push_str("<table><tr><th>#</th><th>Davet eden</th><th>Sunucuda kalan davetli</th></tr>");
        // Adlar önbellekten; kilit hemen bırakılır.
        let names: Vec<String> = {
            let guild = state.cache.guild(guild_id);
            top.iter()
                .map(|(user, _)| {
                    guild.as_ref().and_then(|g| g.members.get(user)).map_or_else(|| format!("Kullanıcı {user}"), |m| m.display_name().to_owned())
                })
                .collect()
        };
        for (i, ((_, stats), name)) in top.iter().zip(names).enumerate() {
            let _ = write!(list, "<tr><td>{}</td><td>{}</td><td>{}</td></tr>", i + 1, escape(&name), stats.active);
        }
        list.push_str("</table>");
    }
    let out = section(
        "Rol veren davet",
        format!(
            "<p class=\"note\">Discord'un kendi özelliği: davetle girene seçilen rolleri Discord verir (hangi davetin kullanıldığını \
             bulmaya gerek yok). Süre, kullanım sınırı ve isteğe bağlı hedef kullanıcılar seçilebilir.</p>\
             <p><a class=\"btn\" href=\"/panel/sunucu/{guild_id}/davet-olustur\">Rol veren davet oluştur</a></p>"
        ),
    ) + &section("Davet sıralaması", list)
        + &section(
            "Nasıl çalışır",
            "<p class=\"note\">Botun 'Sunucuyu Yönet' izni olmalı. Sunucudan ayrılanlar, belirlenen süreden hızlı çıkanlar ve yeni açılmış sahte hesaplar sayılmaz. \
             Komutlar: <code>/davetler kişi</code> (bir üyenin davetleri), <code>/davetler sıralama</code>.</p>"
                .to_owned(),
        );
    Ok(out)
}
