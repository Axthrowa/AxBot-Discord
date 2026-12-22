//! `/etkinlik` (etkinlik planlama) ve `/yedek` (sunucu yapısı yedeği).

use poise::serenity_prelude::{self as serenity, CreateEmbed, Mentionable};
use poise::CreateReply;

use super::moderation::reply_private;
use crate::backup;
use crate::data::Context;
use crate::error::Error;
use crate::rsvp::{self, Event, EventSettings, Repeat, TimePoll};

/// Etkinlik planla: üyeler butonla katılıp katılmayacağını bildirir.
#[poise::command(
    slash_command,
    guild_only,
    rename = "etkinlik",
    subcommands("etkinlik_olustur", "etkinlik_liste", "etkinlik_iptal", "etkinlik_zaman_bul", "etkinlik_takvim"),
    subcommand_required,
    default_member_permissions = "MANAGE_EVENTS",
    required_permissions = "MANAGE_EVENTS",
    category = "Topluluk"
)]
pub async fn etkinlik(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Bu kanala bir etkinlik duyurusu gönderir.
#[poise::command(slash_command, guild_only, rename = "oluştur", required_bot_permissions = "SEND_MESSAGES | EMBED_LINKS")]
#[allow(clippy::too_many_arguments)]
async fn etkinlik_olustur(
    ctx: Context<'_>,
    #[rename = "başlık"]
    #[description = "Etkinliğin adı"]
    #[max_length = 100]
    title: String,
    #[rename = "zaman"]
    #[description = "Senin saatinle (/saat-dilimi, varsayılan Türkiye): 25.12.2026 21:30"]
    #[max_length = 20]
    when: String,
    #[rename = "açıklama"]
    #[description = "Ayrıntılar (isteğe bağlı)"]
    #[max_length = 1000]
    description: Option<String>,
    #[rename = "discord_etkinliği"]
    #[description = "Discord'un Etkinlikler listesine de eklensin mi? (varsayılan: evet)"]
    discord_event: Option<bool>,
    #[rename = "tekrar"]
    #[description = "Etkinlik tekrarlansın mı? (varsayılan: hayır)"]
    repeat: Option<Repeat>,
    #[rename = "kontenjan"]
    #[description = "En fazla kaç kişi katılabilir (dolunca bekleme listesi)"]
    #[min = 1]
    #[max = 500]
    limit: Option<u32>,
    #[rename = "slotlar"]
    #[description = "Rol slotları, ör. Tank:2, Şifacı:2, DPS:6 (en çok 5)"]
    #[max_length = 200]
    slots: Option<String>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let slots = match slots.as_deref().map(rsvp::parse_slots) {
        None => Vec::new(),
        Some(Some(slots)) => slots,
        Some(None) => return reply_private(ctx, "Slotları `Ad:sayı` biçiminde, virgülle ayırarak yaz (ör. `Tank:2, Şifacı:2, DPS:6`); en çok 5 slot.").await,
    };
    let now = serenity::Timestamp::now().unix_timestamp();
    let tz = crate::tz::get(&ctx.data().db, ctx.author().id.get()).await;
    let Some(start) = rsvp::parse_time(&when, crate::tz::today(tz, now), tz) else {
        return reply_private(ctx, "Zamanı `GG.AA.YYYY SS:DD` biçiminde yaz (ör. `25.12.2026 21:30`).").await;
    };
    if !rsvp::valid_start(start, now) {
        return reply_private(ctx, "Etkinlik gelecekte ve en fazla bir yıl sonra olmalı.").await;
    }
    let data = ctx.data();
    // Başlık ve açıklama herkese gösterileceği için sunucunun kelime filtresinden geçer.
    let slot_names: Vec<&str> = slots.iter().map(|s| s.name.as_str()).collect();
    let text = format!("{title} {} {}", description.as_deref().unwrap_or_default(), slot_names.join(" "));
    if data.automod.has_profanity(&data.db, &data.redis, guild_id, &text).await {
        return reply_private(ctx, "Başlık ya da açıklama sunucunun yasaklı kelimelerini içeriyor.").await;
    }
    ctx.defer_ephemeral().await?;
    let discord_event = discord_event.unwrap_or(true);
    let event = Event {
        title,
        description,
        start,
        host: ctx.author().id.get(),
        repeat: repeat.unwrap_or_default(),
        tz: tz.name().to_owned(),
        limit: limit.unwrap_or(0),
        slots,
        ..Event::default()
    };
    match rsvp::create(ctx.http(), &data.db, &data.settings, guild_id, ctx.channel_id(), event, discord_event).await {
        Ok((id, note)) => {
            let listed = match (&note, discord_event) {
                (Some(note), _) => format!("\n⚠️ {note}"),
                (None, true) => "\n📅 Sunucunun **Etkinlikler** listesine de eklendi.".to_owned(),
                (None, false) => String::new(),
            };
            reply_private(ctx, format!("✅ Etkinlik #{id} oluşturuldu (<t:{start}:F>). İptal için: `/etkinlik iptal numara:{id}`{listed}")).await
        }
        Err(problem) => reply_private(ctx, format!("❌ {problem}")).await,
    }
}

/// Yaklaşan etkinlikleri listeler.
#[poise::command(slash_command, guild_only, rename = "liste")]
async fn etkinlik_liste(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let data = ctx.data();
    let settings = data.settings.get::<EventSettings>(&data.db, guild_id).await?;
    if settings.events.is_empty() {
        return reply_private(ctx, "Planlanmış etkinlik yok. `/etkinlik oluştur` ile ekleyebilirsin.").await;
    }
    let mut events: Vec<_> = settings.events.iter().collect();
    events.sort_by_key(|e| e.start);
    let lines: Vec<String> = events
        .iter()
        .map(|e| format!("`#{}` **{}** — <t:{}:F> · ✅ {} · 🤔 {} · <#{}>", e.id, e.title, e.start, e.attendees().len(), e.maybe.len(), e.channel))
        .collect();
    reply_private(ctx, lines.join("\n").chars().take(1900).collect::<String>()).await
}

/// Bir etkinliği iptal eder.
#[poise::command(slash_command, guild_only, rename = "iptal")]
async fn etkinlik_iptal(ctx: Context<'_>, #[description = "Etkinlik numarası (/etkinlik liste)"] #[min = 1] numara: u32) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let data = ctx.data();
    let text = if rsvp::cancel(ctx.http(), &data.db, &data.settings, guild_id, numara).await? { "🚫 Etkinlik iptal edildi." } else { "Bu numarada bir etkinlik yok." };
    reply_private(ctx, text).await
}

/// Birkaç zaman öner, üyeler uyanları oylasın; en çok oyu alanı etkinliğe çevir.
#[poise::command(slash_command, guild_only, rename = "zaman-bul", required_bot_permissions = "SEND_MESSAGES | EMBED_LINKS")]
async fn etkinlik_zaman_bul(
    ctx: Context<'_>,
    #[rename = "başlık"]
    #[description = "Etkinliğin adı"]
    #[max_length = 100]
    title: String,
    #[rename = "seçenekler"]
    #[description = "Virgülle 2-10 zaman, senin saatinle: 25.12 20:00, 26.12 21:00"]
    #[max_length = 300]
    options: String,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let data = ctx.data();
    let now = serenity::Timestamp::now().unix_timestamp();
    let tz = crate::tz::get(&data.db, ctx.author().id.get()).await;
    let options = match rsvp::parse_options(&options, crate::tz::today(tz, now), tz, now) {
        Ok(options) if (2..=rsvp::MAX_POLL_OPTIONS).contains(&options.len()) => options,
        Ok(_) => return reply_private(ctx, "2 ile 10 arasında farklı zaman yaz.").await,
        Err(bad) => return reply_private(ctx, format!("`{bad}` okunamadı ya da geçmiş/bir yıldan uzak. Biçim: `25.12 20:00, 26.12 21:00`")).await,
    };
    if data.automod.has_profanity(&data.db, &data.redis, guild_id, &title).await {
        return reply_private(ctx, "Başlık sunucunun yasaklı kelimelerini içeriyor.").await;
    }
    ctx.defer_ephemeral().await?;
    let poll = TimePoll { title, host: ctx.author().id.get(), options, created: now, ..TimePoll::default() };
    match rsvp::create_poll(ctx.http(), &data.db, &data.settings, guild_id, ctx.channel_id(), poll).await {
        Ok(id) => reply_private(ctx, format!("✅ Zaman anketi #{id} açıldı. Oylar gelince altındaki **Etkinliğe çevir** butonuna bas.")).await,
        Err(problem) => reply_private(ctx, format!("❌ {problem}")).await,
    }
}

/// Etkinlikleri Google Takvim / Outlook / Apple Takvim'e ekleyecek abonelik bağlantısı verir.
#[poise::command(slash_command, guild_only, rename = "takvim")]
async fn etkinlik_takvim(
    ctx: Context<'_>,
    #[rename = "yenile"]
    #[description = "Eski bağlantıyı geçersiz kılıp yenisini üret"]
    renew: Option<bool>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let data = ctx.data();
    let Some(base) = data.public_url.public() else {
        return reply_private(ctx, "Takvim bağlantısı için panelin internetten erişilen bir `https://` adresi olmalı (WEB_PUBLIC_URL).").await;
    };
    let mut settings = (*data.settings.get::<EventSettings>(&data.db, guild_id).await?).clone();
    if settings.ical_token.is_empty() || renew.unwrap_or(false) {
        settings.ical_token = uuid::Uuid::new_v4().simple().to_string();
        data.settings.set(&data.db, guild_id, settings.clone()).await?;
    }
    reply_private(
        ctx,
        format!(
            "📆 Takvim bağlantısı (gizli tut; bilen herkes etkinlik listesini görür):\n<{base}/takvim/{guild_id}/{}.ics>\n\
             Google Takvim → Diğer takvimler → **URL ile** ekle. Sızdıysa `/etkinlik takvim yenile:True`.",
            settings.ical_token
        ),
    )
    .await
}

/// Sunucunun rol ve kanal yapısını yedekle / geri yükle.
#[poise::command(
    slash_command,
    guild_only,
    rename = "yedek",
    subcommands("yedek_al", "yedek_liste", "yedek_yukle", "yedek_sil", "sablon_olustur", "sablon_yukle", "sablon_bilgi"),
    subcommand_required,
    default_member_permissions = "ADMINISTRATOR",
    required_permissions = "ADMINISTRATOR",
    category = "Sunucu"
)]
pub async fn yedek(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Rollerin ve kanalların şu anki yapısını kaydeder (isteğe bağlı ban listesi ve son mesajlar).
#[poise::command(slash_command, guild_only, rename = "al")]
async fn yedek_al(
    ctx: Context<'_>,
    #[description = "Yedeğin adı (isteğe bağlı)"]
    #[max_length = 50]
    ad: Option<String>,
    #[description = "Ban listesi de yedeklensin mi? (varsayılan: evet)"] banlar: Option<bool>,
    #[description = "Her metin kanalının son 20 mesajı da yedeklensin mi? (varsayılan: hayır)"] mesajlar: Option<bool>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let db = &ctx.data().db;
    if backup::count(db, guild_id).await? >= backup::MAX_BACKUPS {
        return reply_private(ctx, format!("En fazla {} yedek tutulur; önce `/yedek sil` ile birini kaldır.", backup::MAX_BACKUPS)).await;
    }
    let cache = &ctx.serenity_context().cache;
    let Some(mut snapshot) = backup::take_lasting(cache, db, guild_id).await? else {
        return reply_private(ctx, "Sunucu bilgisi okunamadı, biraz sonra tekrar dene.").await;
    };
    ctx.defer_ephemeral().await?;
    if banlar.unwrap_or(true) {
        backup::add_bans(ctx.http(), guild_id, &mut snapshot).await;
    }
    if mesajlar.unwrap_or(false) {
        backup::add_messages(ctx.http(), cache, guild_id, &mut snapshot).await;
    }
    let name: String = ad.map(|a| a.trim().to_owned()).filter(|a| !a.is_empty()).unwrap_or_else(|| "Yedek".to_owned()).chars().take(backup::MAX_NAME).collect();
    let id = backup::save(db, guild_id, &name, &snapshot).await?;
    reply_private(
        ctx,
        format!(
            "💾 Yedek #{id} alındı: **{}** rol, **{}** kanal, **{}** ban, **{}** mesaj.\n\
             _Üyeler yedeklenmez; botlara ait roller dahil değildir. Başka sunucuya kopyalamak için orada `/yedek yükle numara:{id}`._",
            snapshot.roles.len(),
            snapshot.channels.len(),
            snapshot.bans.len(),
            snapshot.message_count()
        ),
    )
    .await
}

/// Alınmış yedekleri listeler.
#[poise::command(slash_command, guild_only, rename = "liste")]
async fn yedek_liste(ctx: Context<'_>) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let backups = backup::list(&ctx.data().db, guild_id).await?;
    if backups.is_empty() {
        return reply_private(ctx, "Henüz yedek yok. `/yedek al` ile alabilirsin.").await;
    }
    let lines: Vec<String> = backups
        .iter()
        .map(|b| format!("`#{}` **{}** — <t:{}:f> · {} rol · {} kanal · {} ban · {} mesaj", b.id, b.name, b.created_unix, b.roles, b.channels, b.bans, b.messages))
        .collect();
    let embed = CreateEmbed::new().title("💾 Sunucu yedekleri").description(lines.join("\n")).colour(serenity::Colour::BLURPLE);
    ctx.send(CreateReply::default().embed(embed).ephemeral(true)).await?;
    Ok(())
}

/// Kişi kaynak sunucunun sahibi ya da yöneticisi mi? (bot o sunucuda olmalı)
async fn admin_of(ctx: Context<'_>, guild_id: serenity::GuildId) -> bool {
    let Ok(member) = guild_id.member(ctx.http(), ctx.author().id).await else { return false };
    ctx.serenity_context().cache.guild(guild_id).is_some_and(|g| g.owner_id == member.user.id || g.member_permissions(&member).administrator())
}

/// Yedekte olup sunucuda bulunmayan rolleri ve kanalları yeniden oluşturur (hiçbir şeyi silmez).
// Başka sunucunun yedeği de yüklenebilir: kişi o sunucuda yönetici olmalı (boş sunucuya kopyalama).
#[poise::command(slash_command, guild_only, rename = "yükle", required_bot_permissions = "MANAGE_ROLES | MANAGE_CHANNELS")]
async fn yedek_yukle(
    ctx: Context<'_>,
    #[description = "Yedek numarası (/yedek liste; başka sunucunun yedeği de olabilir)"]
    #[min = 1]
    numara: i64,
    #[description = "Gerçekten oluşturmak için 'Evet' seç; boşsa yalnızca ne olacağını gösterir"] onay: Option<bool>,
    #[description = "Yedekteki banları da uygula (varsayılan: hayır)"] banlar: Option<bool>,
    #[description = "Yeniden açılan kanallara yedekteki mesajları webhook ile gönder (varsayılan: hayır)"] mesajlar: Option<bool>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let db = &ctx.data().db;
    let (snapshot, source) = match backup::load(db, guild_id, numara).await? {
        Some(snapshot) => (snapshot, None),
        None => match backup::load_any(db, numara).await? {
            Some((source, snapshot)) if admin_of(ctx, source).await => (snapshot, Some(source)),
            _ => return reply_private(ctx, "Bu numarada bir yedek yok (başka sunucunun yedeğiyse orada yönetici olmalısın ve bot orada olmalı).").await,
        },
    };
    let cache = &ctx.serenity_context().cache;
    let Some(current) = backup::take(cache, guild_id) else {
        return reply_private(ctx, "Sunucu bilgisi okunamadı, biraz sonra tekrar dene.").await;
    };
    let (roles, channels) = backup::missing(&snapshot, &current);
    // Mesajlar yalnızca bu geri yüklemede yeniden açılan metin kanallarına gider; var olan kanallarda çift olmasın.
    let mut to_post = snapshot.clone();
    to_post.messages.retain(|name, _| channels.iter().any(|c| &c.name == name && matches!(c.kind.as_str(), "text" | "news")));
    let (with_bans, with_messages) = (banlar == Some(true) && !snapshot.bans.is_empty(), mesajlar == Some(true) && !to_post.messages.is_empty());
    if roles.is_empty() && channels.is_empty() && !with_bans && !with_messages {
        return reply_private(ctx, "✅ Yedekteki bütün roller ve kanallar sunucuda zaten var; yapılacak bir şey yok.").await;
    }
    let extras = format!(
        "{}{}{}",
        source.map(|s| format!("\n📦 Kaynak: başka sunucu (`{s}`) · **{}**", snapshot.guild_name)).unwrap_or_default(),
        if with_bans { format!("\n🔨 Yedekteki **{}** ban da uygulanacak (zaten yasaklı olanlar atlanır).", snapshot.bans.len()) } else { String::new() },
        if with_messages { format!("\n💬 **{}** mesaj, yeniden açılan **{}** kanala webhook ile gönderilecek (arka planda).", to_post.message_count(), to_post.messages.len()) } else { String::new() },
    );
    if onay != Some(true) {
        // Bot göremediği kanalların adını bilmez; yedekteki bir kanal onlardan biriyse ikinci kez açılabilir.
        let hidden = cache.guild(guild_id).map_or(0, |g| g.channels.values().filter(|c| backup::is_hidden(c)).count());
        let warning = if hidden > 0 && !channels.is_empty() {
            format!("\n\n⚠️ Bot bu sunucuda **{hidden}** kanalı göremiyor. Listedeki bir kanal aslında onlardan biriyse ikinci kez oluşturulur; önce bota o kanalları görme izni ver.")
        } else {
            String::new()
        };
        let preview = |names: Vec<&str>| {
            let shown: Vec<&str> = names.iter().copied().take(15).collect();
            shown.join(", ") + if names.len() > 15 { " …" } else { "" }
        };
        return reply_private(
            ctx,
            format!(
                "Bu yedek yüklenirse **{}** rol ve **{}** kanal oluşturulacak; var olan hiçbir şey silinmez ya da değişmez.\n\
                 **Roller:** {}\n**Kanallar:** {}{extras}{warning}\n\nOnaylıyorsan komutu `onay: Evet` ile yeniden çalıştır.",
                roles.len(),
                channels.len(),
                preview(roles.iter().map(|r| r.name.as_str()).collect()),
                preview(channels.iter().map(|c| c.name.as_str()).collect()),
            )
            .chars()
            .take(1900)
            .collect::<String>(),
        )
        .await;
    }
    // Bekleme süresi yalnızca gerçek yüklemede başlar; önizleme hemen ardından onaylanabilsin.
    let mut conn = ctx.data().redis.clone();
    let first: Option<String> =
        redis::cmd("SET").arg(format!("cooldown:yedek-yukle:{guild_id}")).arg(1).arg("EX").arg(60).arg("NX").query_async(&mut conn).await.unwrap_or(Some("OK".to_owned()));
    if first.is_none() {
        return reply_private(ctx, "⏳ Bu sunucuda az önce bir yedek yüklendi; bir dakika sonra tekrar dene.").await;
    }
    ctx.defer_ephemeral().await?;
    // Bot kendinde olmayan izni veremez: rol izinleri botun izinleriyle sınırlanır (kilit `await`'ten önce bırakılır).
    let bot_permissions = {
        let bot = cache.current_user().id;
        cache.guild(guild_id).and_then(|g| g.members.get(&bot).map(|me| g.member_permissions(me))).unwrap_or_else(serenity::Permissions::empty)
    };
    let Some(done) = backup::restore(ctx.http(), guild_id, &snapshot, bot_permissions).await else {
        return reply_private(ctx, "Sunucu bilgisi okunamadı, biraz sonra tekrar dene.").await;
    };
    tracing::info!(guild = %guild_id, user = %ctx.author().id, backup = numara, roles = done.roles, channels = done.channels, failed = done.failed, "Yedek geri yüklendi");
    let mut failed = if done.failed > 0 { format!(" {} öğe oluşturulamadı (botun izinlerini ve rol sırasını kontrol et).", done.failed) } else { String::new() };
    if with_bans {
        let (banned, not) = backup::restore_bans(ctx.http(), guild_id, &snapshot).await;
        failed.push_str(&format!("\n🔨 **{banned}** ban uygulandı{}.", if not > 0 { format!(", {not} uygulanamadı ('Üyeleri Yasakla' izni?)") } else { String::new() }));
    }
    if with_messages {
        // Webhook hız sınırı yüzünden dakikalar sürebilir: arka planda çalışır, bitince bu kanala yazılır.
        let (http, channel) = (ctx.serenity_context().http.clone(), ctx.channel_id());
        tokio::spawn(async move {
            let (sent, used) = backup::restore_messages(&http, guild_id, &to_post).await;
            tracing::info!(guild = %guild_id, sent, channels = used, "Yedekten mesajlar geri yüklendi");
            let _ = channel.say(&http, format!("💬 Yedekten **{sent}** mesaj **{used}** kanala geri yüklendi.")).await;
        });
        failed.push_str("\n💬 Mesajlar arka planda gönderiliyor; bitince bu kanala yazılacak.");
    }
    reply_private(ctx, format!("♻️ {} tarafından geri yüklendi: **{}** rol, **{}** kanal oluşturuldu.{failed}", ctx.author().id.mention(), done.roles, done.channels)).await
}

/// Bir yedeği siler.
#[poise::command(slash_command, guild_only, rename = "sil")]
async fn yedek_sil(ctx: Context<'_>, #[description = "Yedek numarası (/yedek liste)"] #[min = 1] numara: i64) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let text = if backup::delete(&ctx.data().db, guild_id, numara).await? { "🗑️ Yedek silindi." } else { "Bu numarada bir yedek yok." };
    reply_private(ctx, text).await
}

/// Sunucunun yapısından paylaşılabilir şablon kodu oluşturur.
#[poise::command(slash_command, guild_only, rename = "şablon-oluştur")]
async fn sablon_olustur(
    ctx: Context<'_>,
    #[description = "Şablonun adı"] #[max_length = 50] ad: String,
    #[description = "Kategori (örn: genel, oyun, topluluk, yazılım)"] #[max_length = 20] kategori: Option<String>,
    #[rename = "açıklama"]
    #[description = "Şablon açıklaması"] #[max_length = 150] aciklama: Option<String>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let Some(snapshot) = backup::take_lasting(&ctx.serenity_context().cache, &ctx.data().db, guild_id).await? else {
        return reply_private(ctx, "Sunucu bilgisi okunamadı, biraz sonra tekrar dene.").await;
    };
    let safe_settings = crate::panel::transfer::export_safe_settings(&ctx.data().db, guild_id).await.ok();
    let tmpl = backup::ServerTemplate {
        id: backup::generate_template_id(),
        name: ad.trim().to_owned(),
        description: aciklama.map(|d| d.trim().to_owned()).filter(|d| !d.is_empty()),
        category: kategori.map(|k| k.trim().to_lowercase()).unwrap_or_else(|| "genel".to_owned()),
        snapshot,
        settings: safe_settings,
    };
    let template_id = backup::save_template(&ctx.data().db, Some(guild_id), Some(ctx.author().id), &tmpl).await?;
    reply_private(
        ctx,
        format!(
            "🧩 **Sunucu Şablonu Oluşturuldu!**\n\
             • **Şablon Kodu:** `{template_id}`\n\
             • **Ad:** {}\n\
             • **Kategori:** `{}`\n\
             • **İçerik:** {} rol, {} kanal (kanal izin ezmeleri dahil)\n\n\
             Bu kodu herhangi bir sunucuda `/yedek şablon-yükle kod:{template_id}` ile uygulayabilirsin.",
            tmpl.name, tmpl.category, tmpl.snapshot.roles.len(), tmpl.snapshot.channels.len()
        ),
    )
    .await
}

/// Bir sunucu şablonunu kod ile yükler (eksik rolleri ve kanalları oluşturur).
#[poise::command(slash_command, guild_only, rename = "şablon-yükle")]
async fn sablon_yukle(
    ctx: Context<'_>,
    #[description = "Şablon kodu"] kod: String,
    #[description = "Gerçekten oluşturmak için Evet seçilmeli"] onay: Option<bool>,
) -> Result<(), Error> {
    let Some(guild_id) = ctx.guild_id() else {
        return Ok(());
    };
    let db = &ctx.data().db;
    let cache = &ctx.serenity_context().cache;
    let Some(tmpl) = backup::get_template_peek(db, kod.trim()).await? else {
        return reply_private(ctx, "Bu kodla eşleşen bir sunucu şablonu bulunamadı.").await;
    };

    let Some(current) = backup::take(cache, guild_id) else {
        return reply_private(ctx, "Sunucu bilgisi okunamadı, biraz sonra tekrar dene.").await;
    };
    let (roles, channels) = backup::missing(&tmpl.snapshot, &current);

    if !onay.unwrap_or(false) {
        let preview = |names: Vec<&str>| {
            let shown: Vec<&str> = names.iter().copied().take(15).collect();
            shown.join(", ") + if names.len() > 15 { " …" } else { "" }
        };
        return reply_private(
            ctx,
            format!(
                "🧩 **Şablon:** {} (`{}`) — Kategori: `{}`\n\
                 Bu şablon yüklenirse **{}** rol ve **{}** kanal oluşturulacak; var olan hiçbir şey silinmez.\n\
                 **Roller:** {}\n**Kanallar:** {}\n\n\
                 Onaylıyorsan komutu `/yedek şablon-yükle kod:{} onay: Evet` ile yeniden çalıştır.",
                tmpl.name,
                tmpl.id,
                tmpl.category,
                roles.len(),
                channels.len(),
                preview(roles.iter().map(|r| r.name.as_str()).collect()),
                preview(channels.iter().map(|c| c.name.as_str()).collect()),
                tmpl.id
            )
            .chars()
            .take(1900)
            .collect::<String>(),
        )
        .await;
    }

    ctx.defer_ephemeral().await?;
    let bot_permissions = {
        let bot = cache.current_user().id;
        cache
            .guild(guild_id)
            .and_then(|g| g.members.get(&bot).map(|me| g.member_permissions(me)))
            .unwrap_or_else(serenity::Permissions::empty)
    };

    let _ = backup::get_template(db, kod.trim()).await;
    let Some(done) = backup::restore(ctx.http(), guild_id, &tmpl.snapshot, bot_permissions).await else {
        return reply_private(ctx, "Sunucu bilgisi okunamadı, biraz sonra tekrar dene.").await;
    };

    reply_private(
        ctx,
        format!(
            "♻️ **{}** şablonu uygulandı: **{}** rol, **{}** kanal oluşturuldu (kanal izin ezmeleri uygulandı).{}",
            tmpl.name,
            done.roles,
            done.channels,
            if done.failed > 0 { format!(" {} öğe oluşturulamadı; komutu yeniden kullanırsan yalnız eksikler denenir.", done.failed) } else { String::new() }
        ),
    )
    .await
}

/// Bir sunucu şablonunun içeriğini görüntüler.
#[poise::command(slash_command, guild_only, rename = "şablon-bilgi")]
async fn sablon_bilgi(
    ctx: Context<'_>,
    #[description = "Şablon kodu"] kod: String,
) -> Result<(), Error> {
    let db = &ctx.data().db;
    let Some(tmpl) = backup::get_template_peek(db, kod.trim()).await? else {
        return reply_private(ctx, "Bu kodla eşleşen bir sunucu şablonu bulunamadı.").await;
    };
    let desc = tmpl.description.as_deref().unwrap_or("_Açıklama belirtilmemiş_");
    let embed = CreateEmbed::new()
        .title(format!("🧩 Şablon: {}", tmpl.name))
        .description(desc)
        .colour(serenity::Colour::BLURPLE)
        .field("Kod", format!("`{}`", tmpl.id), true)
        .field("Kategori", format!("`{}`", tmpl.category), true)
        .field("Rol Sayısı", tmpl.snapshot.roles.len().to_string(), true)
        .field("Kanal Sayısı", tmpl.snapshot.channels.len().to_string(), true)
        .field("Ayarlar", if tmpl.settings.is_some() { "✅ Var" } else { "❌ Yok" }, true);

    ctx.send(CreateReply::default().embed(embed).ephemeral(true)).await?;
    Ok(())
}
