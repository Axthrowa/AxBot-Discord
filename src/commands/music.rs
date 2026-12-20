//! Müzik komutları.
//!
//! Kontrol komutları (geç, durdur, ses…) sadece botla aynı ses kanalındaki üyeler tarafından
//! kullanılabilir; böylece başka kanaldaki biri müziği bozamaz.

use std::sync::Arc;
use std::time::Instant;

use anyhow::anyhow;
use poise::serenity_prelude::{self as serenity, ChannelId, CreateEmbed, GuildId, Mentionable};
use poise::CreateReply;
use songbird::tracks::LoopState;
use songbird::Call;
use tokio::sync::Mutex;

use crate::data::Context;
use crate::error::Error;
use crate::music::{format_duration, TrackInfo, MAX_QUEUE};
use crate::timings;

const QUEUE_PAGE: usize = 10;

/// Üyenin ses kanalındaki (ya da ona atanacak) çalar: ana bot veya yardımcı bot.
async fn player<'a>(ctx: Context<'a>, guild_id: GuildId) -> &'a crate::music::Music {
    let user = voice_channel_of(ctx, guild_id, ctx.author().id);
    ctx.data().player(guild_id, user).await
}

/// Şarkı çalar veya sıraya ekler (şarkı adı ya da YouTube/Spotify/SoundCloud bağlantısı).
#[poise::command(slash_command, guild_only, rename = "çal", category = "Müzik")]
pub async fn cal(
    ctx: Context<'_>,
    #[rename = "şarkı"]
    #[description = "Şarkı adı veya bağlantı (YouTube, Spotify, SoundCloud, çalma listesi)"]
    #[max_length = 300]
    #[autocomplete = "autocomplete_song"]
    query: String,
) -> Result<(), Error> {
    play(ctx, query, false).await
}

/// İstenen şarkıyı sıra olsa bile hemen çalar (çalan şarkı geçilir).
#[poise::command(slash_command, guild_only, rename = "hemen-çal", category = "Müzik")]
pub async fn hemen_cal(
    ctx: Context<'_>,
    #[rename = "şarkı"]
    #[description = "Şarkı adı veya bağlantı (YouTube, SoundCloud)"]
    #[max_length = 300]
    #[autocomplete = "autocomplete_song"]
    query: String,
) -> Result<(), Error> {
    play(ctx, query, true).await
}

/// `/çal` ve `/hemen-çal`: `now` ise eklenen şarkı sıranın başına alınıp hemen çalınır.
async fn play(ctx: Context<'_>, query: String, now: bool) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let music = player(ctx, guild_id).await;

    let Some(user_channel) = voice_channel_of(ctx, guild_id, ctx.author().id) else {
        return private(ctx, "🔇 Önce bir ses kanalına katıl.").await;
    };

    // Bot başka bir kanalda müzik çalıyorsa oraya taşınmaz.
    let mut queued = 0;
    if let Some(call) = music.songbird().get(guild_id) {
        let handler = call.lock().await;
        let bot_channel = handler.current_channel().map(|c| ChannelId::new(c.0.get()));
        if bot_channel.is_some_and(|c| c != user_channel) && !handler.queue().is_empty() {
            return private(ctx, "🎧 Şu an başka bir ses kanalında müzik çalıyorum.").await;
        }
        queued = handler.queue().len();
        if queued >= MAX_QUEUE {
            return private(ctx, "📜 Kuyruk dolu (en fazla 100 şarkı).").await;
        }
    }

    let started = Instant::now();
    let http = Arc::clone(&ctx.serenity_context().http);

    if let Some((kind, id)) = crate::music::extra::spotify_link(&query) {
        ctx.defer().await?;
        let (join_res, spotify_res) = tokio::join!(
            music.ensure_connected(&http, guild_id, user_channel),
            play_spotify(ctx, guild_id, user_channel, kind, &id, MAX_QUEUE - queued)
        );
        let _ = join_res;
        return spotify_res;
    }
    if crate::music::is_playlist_url(&query) {
        ctx.defer().await?;
        let (join_res, playlist_res) = tokio::join!(
            music.ensure_connected(&http, guild_id, user_channel),
            play_playlist(ctx, guild_id, user_channel, &query, MAX_QUEUE - queued)
        );
        let _ = join_res;
        return playlist_res;
    }

    // Şarkı adı / arama: ses kanalına katılımı ve şarkı çözümlemesini paralel başlat. Şarkı bulunur
    // bulunmaz adı gösterilir; bağlantı o sırada sürüyor olabilir.
    // Şarkı hızlı bulunursa (önbellek, öneri listesi) "bulundu" mesajı ilk cevap olur; ayrıca ertelenmez.
    let resolve = async {
        let resolved = super::quick_or_defer(ctx, music.resolve_with_cache(&query, ctx.author().id, guild_id)).await;
        timings::record(timings::Kind::Play, timings::STEP_SEARCH, started.elapsed());
        let handle = match &resolved {
            Ok(Ok((_, info))) => ctx.say(format!("🎵 **{}** bulundu, hazırlanıyor…", info.title)).await.ok(),
            // Hata hemen söylenir; ses kanalı bağlantısı beklenmez (ilk cevap 3 sn'yi geçmesin).
            Ok(Err(message)) => {
                let _ = ctx.say(message.as_str()).await;
                None
            }
            Err(_) => None,
        };
        (resolved, handle)
    };
    let join = async {
        let joined = music.ensure_connected(&http, guild_id, user_channel).await;
        timings::record(timings::Kind::Play, timings::STEP_JOIN, started.elapsed());
        joined
    };
    let (join_res, (resolved_res, found)) = tokio::join!(join, resolve);

    if let Err(e) = join_res {
        tracing::warn!(guild = %guild_id, error = ?e, "Ses kanalına katılım başlatılamadı");
    }

    let (input, info) = match resolved_res? {
        Ok(resolved) => resolved,
        Err(_) => return Ok(()),
    };

    let max_len = music.settings(guild_id).max_length_secs;
    if max_len > 0 {
        if let Some(d) = info.duration {
            if d.as_secs() > u64::from(max_len) {
                return private(
                    ctx,
                    &format!(
                        "⏱️ Bu şarkı çok uzun ({}). Bu sunucuda en fazla {} saniyelik şarkılara izin veriliyor.",
                        crate::music::format_duration(d),
                        max_len
                    ),
                )
                .await;
            }
        }
    }

    // Sıra boşsa şarkı hemen çalar: ilk sese kadar geçen süre ölçülür (`TrackNotice::Audible`).
    timings::play_started(guild_id, started);
    let enqueued = match music
        .enqueue(
            Arc::clone(&ctx.serenity_context().http),
            guild_id,
            user_channel,
            ctx.channel_id(),
            input,
            info.clone(),
        )
        .await
    {
        Ok(enqueued) => enqueued,
        Err(e) => {
            timings::play_cancelled(guild_id);
            tracing::warn!(guild = %guild_id, error = ?e, "Ses kanalına katılınamadı");
            ctx.say("❌ Ses kanalına katılamadım. Kanalda **Bağlan** ve **Konuş** iznim olduğundan emin ol.")
                .await?;
            return Ok(());
        }
    };
    if enqueued.position > 0 || enqueued.added == 0 {
        timings::play_cancelled(guild_id);
    }
    tracing::info!(
        guild = %guild_id,
        title = %info.title,
        position = enqueued.position,
        ms = started.elapsed().as_millis() as u64,
        "Şarkı eklendi"
    );

    if now && enqueued.position > 0 && music.jump_to_index(guild_id, enqueued.position).await.is_some() {
        // Kart şarkı başlayınca gelir; "bulundu" mesajı kısa bilgiyle değişir.
        let text = format!("⏭️ Hemen çalıyor: **{}**", info.title);
        match found {
            Some(handle) => handle.edit(ctx, CreateReply::default().content(text)).await?,
            None => {
                ctx.say(text).await?;
            }
        }
        return Ok(());
    }
    reply_enqueued(ctx, guild_id, &info, enqueued.position, found).await
}

/// `/çal` yazılırken YouTube sonuçları önerilir; seçilen şarkının bilgisi bilindiği için komut aramasız çalışır.
async fn autocomplete_song(_ctx: Context<'_>, partial: &str) -> Vec<serenity::AutocompleteChoice> {
    let partial = partial.trim();
    // Bağlantılar ve çok kısa metinler için öneri yok (her tuşta istek atılmasın).
    if partial.chars().count() < 3 || partial.starts_with("http") {
        return Vec::new();
    }
    let Ok(client) = crate::net::fetch_client() else {
        return Vec::new();
    };
    let hits = crate::music::innertube::search(client, partial, 8).await.unwrap_or_default();
    hits.into_iter()
        .map(|hit| {
            let duration = hit.duration.map(crate::music::format_duration).unwrap_or_default();
            // Discord seçenek adı en fazla 100 karakter.
            let mut name: String = hit.title.chars().take(100 - duration.chars().count() - 3).collect();
            if !duration.is_empty() {
                name.push_str(&format!(" · {duration}"));
            }
            serenity::AutocompleteChoice::new(name, hit.url())
        })
        .collect()
}

/// Hemen çalıyorsa "şimdi çalıyor" kartı, sıraya eklendiyse kısa bilgi (varsa "bulundu" mesajının yerine).
async fn reply_enqueued(ctx: Context<'_>, guild_id: GuildId, info: &TrackInfo, position: usize, found: Option<poise::ReplyHandle<'_>>) -> Result<(), Error> {
    if position == 0 {
        return send_card(ctx, guild_id).await;
    }
    let mut embed = CreateEmbed::new()
        .title(format!("➕ Sıraya eklendi (#{position})"))
        .description(crate::music::track_line(info))
        .field("İsteyen", ctx.author().id.mention().to_string(), true)
        .colour(serenity::Colour::BLURPLE);
    if let Some(thumb) = &info.thumbnail {
        embed = embed.thumbnail(thumb);
    }
    let reply = CreateReply::default().content("").embed(embed);
    let handle = match found {
        Some(handle) => {
            handle.edit(ctx, reply).await?;
            handle
        }
        None => ctx.send(reply).await?,
    };
    tidy_enqueued(ctx, guild_id, &handle, true).await;
    Ok(())
}

/// Sohbet temiz kalsın: "sıraya eklendi" mesajı bir süre sonra silinir; `bump` ise çalan şarkı kartı en alta taşınır.
async fn tidy_enqueued(ctx: Context<'_>, guild_id: GuildId, handle: &poise::ReplyHandle<'_>, bump: bool) {
    let http = Arc::clone(&ctx.serenity_context().http);
    if let Ok(message) = handle.message().await {
        let (channel, id, http) = (message.channel_id, message.id, Arc::clone(&http));
        tokio::spawn(async move {
            tokio::time::sleep(ENQUEUED_TTL).await;
            let _ = channel.delete_message(&http, id).await;
        });
    }
    if bump {
        player(ctx, guild_id).await.bump_card(&http, guild_id, ctx.channel_id());
    }
}

/// "Sıraya eklendi" mesajının sohbette kaldığı süre.
const ENQUEUED_TTL: std::time::Duration = std::time::Duration::from_secs(20);

/// Çalan şarkının kartını cevap olarak gönderir ve kaydeder.
async fn send_card(ctx: Context<'_>, guild_id: GuildId) -> Result<(), Error> {
    let music = player(ctx, guild_id).await.clone();
    let http = Arc::clone(&ctx.serenity_context().http);
    let channel_id = ctx.channel_id();

    // "Düşünüyor…" cevabını hemen kaldırarak komut yanıtını anında tamamla
    if let Context::Application(app) = ctx {
        let _ = app.interaction.delete_response(ctx.http()).await;
    } else {
        let _ = ctx.send(CreateReply::default().content("🎶 Şarkı çalıyor.").ephemeral(true)).await;
    }

    // Kart çizimi, dosya yükleme ve canlı kart kaydı arka planda yapılır
    tokio::spawn(async move {
        if !music.post_card(&http, guild_id, channel_id).await {
            let _ = channel_id.say(&http, "🎶 Şarkı çalıyor.").await;
        }
    });

    Ok(())
}

/// Spotify şarkı/albüm/listesi: şarkı adları Spotify'dan okunur, YouTube'da aranıp çalınır.
async fn play_spotify(
    ctx: Context<'_>,
    guild_id: GuildId,
    voice_channel: ChannelId,
    kind: crate::music::extra::SpotifyKind,
    id: &str,
    room: usize,
) -> Result<(), Error> {
    let music = player(ctx, guild_id).await;
    let list = match crate::music::extra::spotify(&ctx.data().http_client, &kind, id).await {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!(error = ?e, "Spotify okunamadı");
            ctx.say(format!("❌ Spotify bağlantısı okunamadı: {e}")).await?;
            return Ok(());
        }
    };

    let http = Arc::clone(&ctx.serenity_context().http);
    // Tek şarkı: hemen YouTube'da aranır (başlık ve kapak görseli için).
    if kind == crate::music::extra::SpotifyKind::Track {
        let Some(track) = list.tracks.first() else {
            ctx.say("❌ Spotify'da şarkı bulunamadı.").await?;
            return Ok(());
        };
        let (input, info) = match music.resolve_spotify_track(track, ctx.author().id, guild_id).await {
            Ok(resolved) => resolved,
            Err(message) => {
                ctx.say(message).await?;
                return Ok(());
            }
        };
        let enqueued = match music.enqueue(http, guild_id, voice_channel, ctx.channel_id(), input, info.clone()).await {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(guild = %guild_id, error = ?e, "Ses kanalına katılınamadı");
                ctx.say("❌ Ses kanalına katılamadım. Kanalda **Bağlan** ve **Konuş** iznim olduğundan emin ol.").await?;
                return Ok(());
            }
        };
        return reply_enqueued(ctx, guild_id, &info, enqueued.position, None).await;
    }

    // Liste/albüm: şarkılar sırası gelince YouTube'da aranır (ekleme anında beklenmez).
    let total = list.tracks.len();
    let tracks: Vec<_> = list.tracks.into_iter().take(room).collect();
    let first = tracks.first().map(|t| format!("{} - {}", t.artists, t.title)).unwrap_or_default();
    let mut items = music.spotify_inputs(tracks, ctx.author().id, guild_id);
    // İlk şarkı çalmaya başlayınca "şimdi çalıyor" kartı gösterilsin.
    if let Some((_, first)) = items.first_mut() {
        first.announce = true;
    }
    let enqueued = match music.enqueue_many(http, guild_id, voice_channel, ctx.channel_id(), items).await {
        Ok(enqueued) => enqueued,
        Err(e) => {
            tracing::warn!(guild = %guild_id, error = ?e, "Ses kanalına katılınamadı");
            ctx.say("❌ Ses kanalına katılamadım. Kanalda **Bağlan** ve **Konuş** iznim olduğundan emin ol.").await?;
            return Ok(());
        }
    };
    if enqueued.added == 0 {
        ctx.say(format!("🚫 Listedeki şarkıların hepsi bu sunucuda engelli.{}", enqueued.blocked_note())).await?;
        return Ok(());
    }
    let count = enqueued.added;
    let mut description = format!("**{}** listesinden **{count}** şarkı sıraya eklendi.{}", list.name, enqueued.blocked_note());
    if total > room {
        description.push_str(&format!("\n_Kuyruk en fazla {MAX_QUEUE} şarkı alabildiği için {} şarkı eklenemedi._", total - room));
    }
    description.push_str("\n_Şarkılar sırası gelince YouTube'da bulunup çalınır._");
    let embed = CreateEmbed::new()
        .title("📜 Spotify listesi eklendi")
        .description(description)
        .field("İlk şarkı", first, false)
        .field("İsteyen", ctx.author().id.mention().to_string(), true)
        .colour(serenity::Colour::from_rgb(30, 215, 96));
    let handle = ctx.send(CreateReply::default().embed(embed)).await?;
    tidy_enqueued(ctx, guild_id, &handle, true).await;
    Ok(())
}

/// Çalma listesindeki şarkıları (kuyrukta yer kaldığı kadar) sıraya ekler.
async fn play_playlist(
    ctx: Context<'_>,
    guild_id: GuildId,
    voice_channel: ChannelId,
    url: &str,
    room: usize,
) -> Result<(), Error> {
    let music = player(ctx, guild_id).await;
    let playlist = match music.playlist(url, ctx.author().id, guild_id, room).await {
        Ok(playlist) => playlist,
        Err(message) => {
            ctx.say(message).await?;
            return Ok(());
        }
    };
    if playlist.tracks.is_empty() {
        ctx.say("❌ Çalma listesinde çalınabilir şarkı bulunamadı.").await?;
        return Ok(());
    }

    let mut tracks = playlist.tracks;
    // İlk şarkı çalmaya başlayınca "şimdi çalıyor" kartı gösterilsin.
    if let Some((_, first)) = tracks.first_mut() {
        first.announce = true;
    }
    let count = tracks.len();
    let total: std::time::Duration = tracks.iter().filter_map(|(_, info)| info.duration).sum();
    let first = tracks.first().map(|(_, info)| crate::music::track_line(info)).unwrap_or_default();
    let enqueued = match music
        .enqueue_many(
            Arc::clone(&ctx.serenity_context().http),
            guild_id,
            voice_channel,
            ctx.channel_id(),
            tracks,
        )
        .await
    {
        Ok(enqueued) => enqueued,
        Err(e) => {
            tracing::warn!(guild = %guild_id, error = ?e, "Ses kanalına katılınamadı");
            ctx.say("❌ Ses kanalına katılamadım. Kanalda **Bağlan** ve **Konuş** iznim olduğundan emin ol.")
                .await?;
            return Ok(());
        }
    };
    tracing::info!(guild = %guild_id, playlist = %playlist.title, count, "Çalma listesi eklendi");
    if enqueued.added == 0 {
        ctx.say(format!("🚫 Listedeki şarkıların hepsi bu sunucuda engelli.{}", enqueued.blocked_note())).await?;
        return Ok(());
    }
    let count = enqueued.added;
    let mut description = format!("**{}** listesinden **{count}** şarkı sıraya eklendi.{}", playlist.title, enqueued.blocked_note());
    if total.as_secs() > 0 {
        description.push_str(&format!(" Toplam süre: **{}**", format_duration(total)));
    }
    if playlist.skipped > 0 {
        description.push_str(&format!("\n_{} şarkı özel veya silinmiş olduğu için atlandı._", playlist.skipped));
    }
    if playlist.truncated {
        description.push_str(&format!("\n_Kuyruk en fazla {MAX_QUEUE} şarkı alabildiği için listenin tamamı eklenemedi._"));
    }
    let label = if enqueued.position == 0 { "Şimdi çalıyor" } else { "İlk şarkı" };
    let embed = CreateEmbed::new()
        .title("📜 Çalma listesi eklendi")
        .description(description)
        .field(label, first, false)
        .field("İsteyen", ctx.author().id.mention().to_string(), true)
        .colour(serenity::Colour::BLURPLE);
    let handle = ctx.send(CreateReply::default().embed(embed)).await?;
    tidy_enqueued(ctx, guild_id, &handle, true).await;
    Ok(())
}

/// Çalan şarkıyı geçer.
#[poise::command(slash_command, guild_only, rename = "geç", category = "Müzik")]
pub async fn gec(ctx: Context<'_>) -> Result<(), Error> {
    let Some((_, call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    let handler = call.lock().await;
    let Some(current) = handler.queue().current() else {
        return private(ctx, "Şu an çalan bir şarkı yok.").await;
    };
    let title = title_of(ctx, current.uuid());
    handler.queue().skip()?;
    drop(handler);
    ctx.say(format!("⏭️ Geçildi: **{title}**")).await?;
    Ok(())
}

/// Müziği durdurur, kuyruğu temizler ve ses kanalından ayrılır.
#[poise::command(slash_command, guild_only, rename = "durdur", category = "Müzik")]
pub async fn durdur(ctx: Context<'_>) -> Result<(), Error> {
    let Some((guild_id, _)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    // Önce cevap: kanaldan ayrılmak (ses bağlantısını kapatmak) ~0,5 sn sürüyor.
    let reply = ctx.say("⏹️ Müzik durduruldu, kuyruk temizlendi.").await;
    player(ctx, guild_id).await.stop_and_leave(guild_id).await;
    reply?;
    Ok(())
}

/// Ses kanalından ayrılır (kuyruk temizlenir).
#[poise::command(slash_command, guild_only, rename = "ayrıl", category = "Müzik")]
pub async fn ayril(ctx: Context<'_>) -> Result<(), Error> {
    let Some((guild_id, _)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    let reply = ctx.say("👋 Ses kanalından ayrıldım.").await;
    player(ctx, guild_id).await.stop_and_leave(guild_id).await;
    reply?;
    Ok(())
}

/// Çalan şarkıyı duraklatır.
#[poise::command(slash_command, guild_only, rename = "duraklat", category = "Müzik")]
pub async fn duraklat(ctx: Context<'_>) -> Result<(), Error> {
    let Some((_, call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    if call.lock().await.queue().current().is_none() {
        return private(ctx, "Şu an çalan bir şarkı yok.").await;
    }
    call.lock().await.queue().pause()?;
    ctx.say("⏸️ Duraklatıldı. Devam etmek için `/müzik devam`.").await?;
    Ok(())
}

/// Duraklatılan şarkıyı devam ettirir.
#[poise::command(slash_command, guild_only, rename = "devam", category = "Müzik")]
pub async fn devam(ctx: Context<'_>) -> Result<(), Error> {
    let Some((_, call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    if call.lock().await.queue().current().is_none() {
        return private(ctx, "Şu an çalan bir şarkı yok.").await;
    }
    call.lock().await.queue().resume()?;
    ctx.say("▶️ Devam ediliyor.").await?;
    Ok(())
}

/// Çalan şarkıyı ve ilerlemesini gösterir.
#[poise::command(slash_command, guild_only, rename = "şimdi", category = "Müzik")]
pub async fn simdi(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let lang = crate::i18n::resolve_discord_lang(&ctx);
    if player(ctx, guild_id).await.card_state(guild_id).await.is_none() {
        let msg = crate::i18n::t(lang, "music.queue_empty", &[]);
        return private(ctx, &msg).await;
    }
    send_card(ctx, guild_id).await
}

/// Şarkı kuyruğunu gösterir.
#[poise::command(slash_command, guild_only, rename = "sıra", category = "Müzik")]
pub async fn sira(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let lang = crate::i18n::resolve_discord_lang(&ctx);
    let empty_msg = crate::i18n::t(lang, "music.queue_empty", &[]);
    let Some(call) = player(ctx, guild_id).await.songbird().get(guild_id) else {
        return private(ctx, &empty_msg).await;
    };
    let handles = call.lock().await.queue().current_queue();
    if handles.is_empty() {
        return private(ctx, &empty_msg).await;
    }

    let music = player(ctx, guild_id).await;
    let infos: Vec<TrackInfo> = handles
        .iter()
        .filter_map(|h| music.track_info(h.uuid()))
        .collect();
    let total: std::time::Duration = infos.iter().filter_map(|i| i.duration).sum();

    let mut lines = Vec::new();
    for (i, info) in infos.iter().take(QUEUE_PAGE + 1).enumerate() {
        let prefix = if i == 0 { "▶️".to_owned() } else { format!("`{i}.`") };
        lines.push(format!(
            "{prefix} {} — {}",
            crate::music::track_line(info),
            info.requester.mention()
        ));
    }
    if infos.len() > QUEUE_PAGE + 1 {
        lines.push(format!("_…ve {} şarkı daha_", infos.len() - QUEUE_PAGE - 1));
    }

    let embed = CreateEmbed::new()
        .title(format!("📜 Kuyruk — {} şarkı", infos.len()))
        .description(lines.join("\n"))
        .footer(serenity::CreateEmbedFooter::new(format!(
            "Toplam süre: {}",
            format_duration(total)
        )))
        .colour(serenity::Colour::BLURPLE);
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Ses seviyesini ayarlar (%0-150).
#[poise::command(slash_command, guild_only, rename = "ses", category = "Müzik")]
pub async fn ses(
    ctx: Context<'_>,
    #[rename = "seviye"]
    #[description = "Ses seviyesi yüzdesi (0-150, varsayılan 60)"]
    #[min = 0]
    #[max = 150]
    level: Option<u16>,
    #[rename = "varsayılan"]
    #[description = "Bu ses seviyesini sunucu için kalıcı varsayılan yap"]
    varsayilan: Option<bool>,
) -> Result<(), Error> {
    let Some((guild_id, _)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    let data = ctx.data();
    let Some(lvl) = level else {
        let current = (player(ctx, guild_id).await.volume_of(guild_id) * 100.0).round() as u16;
        let def = data.music.settings(guild_id).default_volume;
        return private(ctx, &format!("🔊 Şu anki ses seviyesi: **%{current}** (Sunucu varsayılanı: %{def})")).await;
    };

    let volume = f32::from(lvl) / 100.0;
    // Çalan ve sıradaki tüm şarkılara uygulanır; kart da hemen güncellenir.
    player(ctx, guild_id).await.apply_volume(guild_id, volume).await;
    player(ctx, guild_id).await.refresh_card_now(&ctx.serenity_context().http, guild_id).await;

    if varsayilan.unwrap_or(false) {
        let mut settings = data.music.settings(guild_id);
        settings.default_volume = lvl;
        let _ = data.music.save_settings(&data.db, guild_id, settings.clone()).await;
        let _ = data.settings.set(&data.db, guild_id, settings).await;
        ctx.say(format!("🔊 Ses seviyesi **%{lvl}** olarak ayarlandı ve sunucu varsayılanı yapıldı.")).await?;
    } else {
        let icon = match lvl {
            0 => "🔇",
            1..=40 => "🔈",
            41..=90 => "🔉",
            _ => "🔊",
        };
        ctx.say(format!("{icon} Ses seviyesi **%{lvl}**")).await?;
    }
    Ok(())
}

/// Çalan şarkının tekrarını açar/kapatır.
#[poise::command(slash_command, guild_only, rename = "döngü", category = "Müzik")]
pub async fn dongu(ctx: Context<'_>) -> Result<(), Error> {
    let Some((_, call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    let Some(current) = call.lock().await.queue().current() else {
        return private(ctx, "Şu an çalan bir şarkı yok.").await;
    };
    let looping = current.get_info().await?.loops != LoopState::default();
    if looping {
        current.disable_loop()?;
        ctx.say("➡️ Döngü kapatıldı.").await?;
    } else {
        current.enable_loop()?;
        ctx.say("🔁 Bu şarkı tekrar edecek.").await?;
    }
    Ok(())
}

/// Sıradaki şarkıları karıştırır.
#[poise::command(slash_command, guild_only, rename = "karıştır", category = "Müzik")]
pub async fn karistir(ctx: Context<'_>) -> Result<(), Error> {
    let Some((_, call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    let shuffled = call.lock().await.queue().modify_queue(|queue| {
        if queue.len() < 3 {
            return 0;
        }
        // İlk eleman çalan şarkı; yerinde kalır.
        let upcoming = &mut queue.make_contiguous()[1..];
        crate::rand_util::shuffle(upcoming);
        upcoming.len()
    });
    if shuffled == 0 {
        return private(ctx, "Karıştırmak için sırada en az 2 şarkı olmalı.").await;
    }
    ctx.say(format!("🔀 Sıradaki {shuffled} şarkı karıştırıldı.")).await?;
    Ok(())
}

// ---------------------------------------------------------------- /müzik

/// Müzik ayarları ve ek özellikler (7/24, otomatik çalma, radyo, sözler, kuyruk düzenleme).
#[poise::command(
    slash_command,
    guild_only,
    rename = "müzik",
    subcommands("gec", "durdur", "ayril", "duraklat", "devam", "simdi", "sira", "ses", "dongu", "karistir", "m_247", "m_otomatik", "m_radyo", "m_sozler", "m_sar", "m_sil", "m_tasi", "m_liste_kaydet", "m_liste_cal", "m_listelerim", "m_liste_sil", "m_soyle", "m_filtre", "m_efekt", "m_yonet"),
    subcommand_required,
    category = "Müzik"
)]
pub async fn muzik(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// 7/24 modu: kanal boşalsa da kuyruk bitse de bot ayrılmaz (Sunucuyu Yönet izni gerekir).
#[poise::command(slash_command, guild_only, rename = "7-24", required_permissions = "MANAGE_GUILD")]
async fn m_247(
    ctx: Context<'_>,
    #[rename = "açık"]
    #[description = "Açık mı?"]
    on: bool,
    #[rename = "bekleme"]
    #[description = "Kanal boşalınca ayrılmadan önce bekleme süresi (saniye; varsayılan 60, 0 = anında)"]
    bekleme: Option<u32>,
    #[rename = "oturum"]
    #[description = "Maksimum oturum süresi (dakika; 0 = sınırsız)"]
    oturum: Option<u32>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let mut settings = data.music.settings(guild_id);
    settings.always_on = on;
    if let Some(b) = bekleme {
        settings.idle_disconnect_secs = b;
    }
    if let Some(o) = oturum {
        settings.max_session_mins = o;
    }
    data.music.save_settings(&data.db, guild_id, settings.clone()).await?;
    let lang = crate::i18n::resolve_discord_lang(&ctx);
    let text = if on {
        let base = crate::i18n::t(lang, "music.mode_247_on", &[]);
        format!(
            "🌙 **{base}** (Bekleme: {} sn, Oturum sınırı: {})",
            settings.idle_disconnect_secs,
            if settings.max_session_mins > 0 { format!("{} dk", settings.max_session_mins) } else { "sınırsız".to_owned() }
        )
    } else {
        let base = crate::i18n::t(lang, "music.mode_247_off", &[]);
        format!(
            "☀️ {base} (Kanal boşalınca veya {} sn sonra ayrılırım.)",
            settings.idle_disconnect_secs
        )
    };
    ctx.say(text).await?;
    Ok(())
}

/// Otomatik çalma: kuyruk bitince son şarkıya benzer şarkılarla devam eder.
#[poise::command(slash_command, guild_only, rename = "otomatik")]
async fn m_otomatik(
    ctx: Context<'_>,
    #[rename = "açık"]
    #[description = "Açık mı?"]
    on: bool,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let mut settings = data.music.settings(guild_id);
    settings.autoplay = on;
    data.music.save_settings(&data.db, guild_id, settings.clone()).await?;
    let text = if on {
        "🔄 **Otomatik çalma açık:** Kuyruk bitince son YouTube şarkısına benzer şarkılar çalacağım."
    } else {
        "⏹️ Otomatik çalma kapalı."
    };
    ctx.say(text).await?;
    Ok(())
}

/// Canlı radyo dinle (kuyruk temizlenir).
#[poise::command(slash_command, guild_only, rename = "radyo")]
async fn m_radyo(
    ctx: Context<'_>,
    #[rename = "istasyon"]
    #[description = "Radyo istasyonu"]
    choice: crate::music::extra::RadioChoice,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let Some(user_channel) = voice_channel_of(ctx, guild_id, ctx.author().id) else {
        return private(ctx, "🔇 Önce bir ses kanalına katıl.").await;
    };
    if let Some(call) = player(ctx, guild_id).await.songbird().get(guild_id) {
        let handler = call.lock().await;
        let bot_channel = handler.current_channel().map(|c| ChannelId::new(c.0.get()));
        if bot_channel.is_some_and(|c| c != user_channel) && !handler.queue().is_empty() {
            return private(ctx, "🎧 Şu an başka bir ses kanalında müzik çalıyorum.").await;
        }
    }
    ctx.defer().await?;
    let station = choice.station();
    let result = player(ctx, guild_id)
        .await
        .play_radio(
            Arc::clone(&ctx.serenity_context().http),
            guild_id,
            user_channel,
            ctx.channel_id(),
            &station,
            ctx.author().id,
        )
        .await;
    if let Err(e) = result {
        tracing::warn!(guild = %guild_id, error = ?e, "Radyo başlatılamadı");
        ctx.say("❌ Radyo başlatılamadı. Ses kanalında **Bağlan** ve **Konuş** iznim olduğundan emin ol.").await?;
        return Ok(());
    }
    send_card(ctx, guild_id).await
}

/// Şarkı sözlerini gösterir (boşsa çalan şarkı).
#[poise::command(slash_command, guild_only, rename = "sözler")]
async fn m_sozler(
    ctx: Context<'_>,
    #[rename = "şarkı"]
    #[description = "Şarkı adı (boşsa şu an çalan)"]
    #[max_length = 150]
    query: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let music = player(ctx, guild_id).await;
    let query = match query {
        Some(q) => q,
        None => {
            let current = match music.songbird().get(guild_id) {
                Some(call) => call.lock().await.queue().current(),
                None => None,
            };
            match current.and_then(|c| music.track_info(c.uuid())) {
                Some(info) => crate::music::extra::clean_title(&info.title),
                None => return private(ctx, "Şu an çalan bir şarkı yok; `şarkı` kısmına bir ad yaz.").await,
            }
        }
    };
    ctx.defer().await?;
    let found = crate::music::lyrics::search_lyrics(&ctx.data().http_client, &query).await;
    let lyrics = match found {
        Ok(Some(l)) => l,
        Ok(None) => {
            ctx.say(format!(
                "🔍 **{query}** için şarkı sözü bulunamadı. Şarkı ve sanatçı adını biraz daha sadeleştirerek (örneğin: `Sanatçı - Şarkı Adı`) tekrar deneyebilirsin."
            ))
            .await?;
            return Ok(());
        }
        Err(e) => {
            tracing::warn!(error = ?e, "Şarkı sözü alınamadı");
            ctx.say("❌ Şarkı sözü servisine şu an ulaşılamıyor.").await?;
            return Ok(());
        }
    };
    let mut text: String = lyrics.text.chars().take(3900).collect();
    if lyrics.text.chars().count() > 3900 {
        text.push_str("\n…");
    }
    let embed = CreateEmbed::new()
        .title(format!("🎤 {} — {}", lyrics.artist, lyrics.title))
        .description(text)
        .footer(serenity::CreateEmbedFooter::new("Sözler: lrclib.net"))
        .colour(serenity::Colour::BLURPLE);
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Ses panosundan bir sesi müziğin üstüne çalar (sunucunun ve Discord'un hazır sesleri).
#[poise::command(slash_command, guild_only, rename = "efekt")]
async fn m_efekt(
    ctx: Context<'_>,
    #[rename = "ses"]
    #[description = "Ses panosundaki ses"]
    #[autocomplete = "autocomplete_sound"]
    name: String,
) -> Result<(), Error> {
    use crate::music::soundboard;
    let Some((guild_id, call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    let sounds = soundboard::sounds(&ctx.serenity_context().http, guild_id).await;
    let Some(sound) = soundboard::find(&sounds, &name) else {
        return private(ctx, "❌ Bu adda bir ses bulunamadı. Listeden seç.").await;
    };
    if !soundboard::claim(guild_id) {
        return private(ctx, "⏳ Biraz bekle; efektler arasında 3 saniye olmalı.").await;
    }
    let handle = call.lock().await.play_input(soundboard::input(sound));
    if let Err(e) = handle.set_volume(sound.volume) {
        tracing::debug!(error = %e, "Efekt ses seviyesi ayarlanamadı");
    }
    private(ctx, &format!("🔊 **{}**", sound.name)).await
}

async fn autocomplete_sound(ctx: Context<'_>, partial: &str) -> Vec<String> {
    let Some(guild_id) = ctx.guild_id() else {
        return Vec::new();
    };
    let wanted = partial.to_lowercase();
    crate::music::soundboard::sounds(&ctx.serenity_context().http, guild_id)
        .await
        .iter()
        .map(|s| s.name.clone())
        .filter(|n| n.to_lowercase().contains(&wanted))
        .take(25)
        .collect()
}

/// Ses filtresi (bass boost, nightcore…); sıradaki şarkıdan itibaren geçerli.
#[poise::command(slash_command, guild_only, rename = "filtre")]
async fn m_filtre(
    ctx: Context<'_>,
    #[rename = "tür"]
    #[description = "Filtre"]
    filter: crate::music::filters::Filter,
) -> Result<(), Error> {
    let Some((guild_id, _call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    player(ctx, guild_id).await.set_filter(guild_id, filter);
    let text = if filter == crate::music::filters::Filter::Off {
        "🎚️ Filtre kapatıldı; sıradaki şarkı normal çalacak.".to_owned()
    } else {
        format!("🎚️ **{}** filtresi seçildi; sıradaki şarkıdan itibaren uygulanır. (Filtreli şarkı sarılamaz.)", poise::ChoiceParameter::name(&filter))
    };
    ctx.say(text).await?;
    Ok(())
}

/// Çalan şarkıyı belirli bir ana sarar (örn. 1:30, 90, 1m30s, +15, -15).
#[poise::command(slash_command, guild_only, rename = "sar")]
async fn m_sar(
    ctx: Context<'_>,
    #[rename = "konum"]
    #[description = "Gidilecek an (örn. 1:30, 90, 1m30s, +15, -15)"]
    position: String,
) -> Result<(), Error> {
    let Some((guild_id, call)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    let Some(current) = call.lock().await.queue().current() else {
        return private(ctx, "Şu an çalan bir şarkı yok.").await;
    };
    let music = player(ctx, guild_id).await;
    let playing = music.track_info(current.uuid());
    let cur_pos = current.get_info().await.ok().map(|s| playing.as_ref().map_or(s.position, |i| music.track_position(guild_id, s.position, i)));
    let target = match crate::music::extra::parse_seek_timestamp(&position, cur_pos) {
        Ok(t) => t,
        Err(msg) => return private(ctx, &format!("❌ {msg}")).await,
    };
    let info = player(ctx, guild_id).await.track_info(current.uuid());
    match info.as_ref().and_then(|i| i.duration) {
        None => return private(ctx, "Bu yayın/şarkı sarılamıyor.").await,
        Some(total) if target >= total => {
            return private(ctx, &format!("❌ Şarkı {} uzunluğunda; daha ileri sarılamaz.", format_duration(total))).await;
        }
        Some(_) => {}
    }
    ctx.defer().await?;
    match player(ctx, guild_id).await.seek_to(&ctx.serenity_context().http, guild_id, target).await {
        Ok(()) => {
            ctx.say(format!("⏩ **{}** konumuna sarıldı.", format_duration(target))).await?;
            player(ctx, guild_id).await.refresh_card_now(&ctx.serenity_context().http, guild_id).await;
        }
        Err(e) => {
            tracing::warn!(guild = %guild_id, error = %e, "Sarılamadı");
            ctx.say(format!("❌ Bu şarkı sarılamadı: {e}")).await?;
        }
    }
    Ok(())
}

/// Kuyruktan bir şarkıyı çıkarır.
#[poise::command(slash_command, guild_only, rename = "sil")]
async fn m_sil(
    ctx: Context<'_>,
    #[rename = "sıra"]
    #[description = "Kuyruktaki sırası (/müzik sıra listesindeki numara)"]
    #[min = 1]
    index: u32,
) -> Result<(), Error> {
    let Some((guild_id, _)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    match player(ctx, guild_id).await.remove_at(guild_id, usize::try_from(index)?).await {
        Some(info) => {
            ctx.say(format!("🗑️ Kuyruktan çıkarıldı: **{}**", info.title)).await?;
        }
        None => return private(ctx, "Kuyrukta bu numarada şarkı yok. `/müzik sıra` ile bakabilirsin.").await,
    }
    Ok(())
}

/// Kuyruktaki bir şarkının sırasını değiştirir.
#[poise::command(slash_command, guild_only, rename = "taşı")]
async fn m_tasi(
    ctx: Context<'_>,
    #[rename = "nereden"]
    #[description = "Şarkının şimdiki sırası"]
    #[min = 1]
    from: u32,
    #[rename = "nereye"]
    #[description = "Yeni sırası (1 = sıradaki)"]
    #[min = 1]
    to: u32,
) -> Result<(), Error> {
    let Some((guild_id, _)) = same_channel_call(ctx).await? else {
        return Ok(());
    };
    match player(ctx, guild_id).await.move_track(guild_id, usize::try_from(from)?, usize::try_from(to)?).await {
        Some(title) => {
            ctx.say(format!("↕️ **{title}** artık {to}. sırada.")).await?;
        }
        None => return private(ctx, "Bu numaralar kuyrukta yok. `/müzik sıra` ile bakabilirsin.").await,
    }
    Ok(())
}

// ---------------------------------------------------------------- yardımcılar

fn guild_id(ctx: Context<'_>) -> Result<GuildId, Error> {
    ctx.guild_id()
        .ok_or_else(|| anyhow!("guild_only komut sunucu dışında çalıştı"))
}

fn voice_channel_of(ctx: Context<'_>, guild_id: GuildId, user: serenity::UserId) -> Option<ChannelId> {
    ctx.serenity_context()
        .cache
        .guild(guild_id)?
        .voice_states
        .get(&user)?
        .channel_id
}

/// Bot bir ses kanalındaysa ve kullanıcı da aynı kanaldaysa çağrıyı döner;
/// değilse kullanıcıya açıklama yazıp `None` döner.
async fn same_channel_call(ctx: Context<'_>) -> Result<Option<(GuildId, Arc<Mutex<Call>>)>, Error> {
    let guild_id = guild_id(ctx)?;
    let Some(call) = player(ctx, guild_id).await.songbird().get(guild_id) else {
        private(ctx, "Şu an bir ses kanalında değilim.").await?;
        return Ok(None);
    };
    let bot_channel = call.lock().await.current_channel().map(|c| ChannelId::new(c.0.get()));
    let user_channel = voice_channel_of(ctx, guild_id, ctx.author().id);
    match (bot_channel, user_channel) {
        (Some(bot), Some(user)) if bot == user => {
            if !dj_allowed(ctx, guild_id, bot).await {
                private(ctx, "🎧 Bu sunucuda müziği yalnızca DJ rolündekiler yönetebilir. (Kanalda tek başınaysan sen de yönetebilirsin.)").await?;
                return Ok(None);
            }
            Ok(Some((guild_id, call)))
        }
        (Some(bot), _) => {
            private(ctx, &format!("🎧 Bunu yapmak için {} kanalında olmalısın.", bot.mention())).await?;
            Ok(None)
        }
        (None, _) => {
            private(ctx, "Şu an bir ses kanalında değilim.").await?;
            Ok(None)
        }
    }
}

/// DJ rolü ayarlıysa: rolü olanlar, sunucuyu yönetenler, şarkıyı ekleyen ve kanalda botla baş başa kalan üye müziği yönetebilir.
async fn dj_allowed(ctx: Context<'_>, guild_id: GuildId, channel: ChannelId) -> bool {
    let author = ctx.author().id;
    let requester = player(ctx, guild_id).await.card_state(guild_id).await.map(|(t, _)| t.requester);
    player(ctx, guild_id).await.can_manage(
        &ctx.serenity_context().cache,
        guild_id,
        author,
        channel,
        requester,
    )
}

/// Yazdığını ses kanalında sesli okur (mikrofonu olmayanlar için).
#[poise::command(slash_command, guild_only, rename = "söyle", user_cooldown = 8)]
async fn m_soyle(ctx: Context<'_>, #[description = "Okunacak metin (en fazla 200 karakter)"] #[max_length = 200] metin: String) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let Some(voice_channel) = voice_channel_of(ctx, guild_id, ctx.author().id) else {
        return private(ctx, "🔊 Önce bir ses kanalına gir.").await;
    };
    let data = ctx.data();
    // Sesli okunacağı için sunucunun kelime filtresinden geçer.
    if data.automod.has_profanity(&data.db, &data.redis, guild_id, &metin).await {
        return private(ctx, "Bu metin sunucunun yasaklı kelimelerini içeriyor.").await;
    }
    let name = ctx.author().global_name.clone().unwrap_or_else(|| ctx.author().name.clone());
    // Kimin yazdığı belli olsun diye adıyla birlikte okunur.
    let spoken = format!("{name} diyor ki: {}", metin.trim());
    let Some(input) = data.music.tts_input(&spoken) else {
        return private(ctx, "Okunacak bir metin yaz.").await;
    };
    ctx.defer_ephemeral().await?;
    let info = TrackInfo {
        guild_id,
        title: format!("🗣️ {name}: {}", metin.trim()),
        url: None,
        duration: None,
        thumbnail: None,
        requester: ctx.author().id,
        announce: false,
        spotify_url: None,
        artist: None,
        filter: Default::default(),
    };
    match player(ctx, guild_id).await.enqueue(Arc::clone(&ctx.serenity_context().http), guild_id, voice_channel, ctx.channel_id(), input, info).await {
        Ok(enqueued) if enqueued.position == 0 => private(ctx, "🗣️ Okunuyor.").await,
        Ok(enqueued) => private(ctx, &format!("🗣️ Sıraya eklendi ({}. sırada); çalan şarkılardan sonra okunacak.", enqueued.position)).await,
        Err(e) => {
            tracing::warn!(guild = %guild_id, error = ?e, "Ses kanalına katılınamadı");
            private(ctx, "❌ Ses kanalına katılamadım. Kanalda **Bağlan** ve **Konuş** iznim olduğundan emin ol.").await
        }
    }
}

/// Müzik yönetimi (Sunucuyu Yönet izni gerekir): DJ rolü ve şarkı / şarkıcı engeli.
#[poise::command(slash_command, guild_only, rename = "yönet", subcommands("m_dj", "m_engel"), subcommand_required, required_permissions = "MANAGE_GUILD")]
async fn m_yonet(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// DJ rolünü ayarlar: ayarlıysa geç / durdur / ses gibi komutları yalnızca o roldekiler kullanır.
#[poise::command(slash_command, guild_only, rename = "dj-rol", required_permissions = "MANAGE_GUILD")]
async fn m_dj(
    ctx: Context<'_>,
    #[description = "DJ rolü (boş bırakırsan kısıtlama kalkar)"] rol: Option<serenity::Role>,
    #[rename = "maks_süre"]
    #[description = "Maksimum şarkı süresi (saniye; 0 = sınırsız)"]
    maks_sure: Option<u32>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let mut settings = data.music.settings(guild_id);
    settings.dj_role = rol.as_ref().map(|r| r.id.get());
    if let Some(m) = maks_sure {
        settings.max_length_secs = m;
    }
    data.music.save_settings(&data.db, guild_id, settings.clone()).await?;
    let _ = data.settings.set(&data.db, guild_id, settings.clone()).await;
    let text = match &rol {
        Some(role) => format!(
            "🎧 DJ rolü: **{}**. Müziği artık bu roldekiler, yöneticiler ve kanalda tek başına olan üye yönetebilir; şarkı eklemek herkese açık. (Maks süre: {})",
            role.name,
            if settings.max_length_secs > 0 { format!("{} sn", settings.max_length_secs) } else { "sınırsız".to_owned() }
        ),
        None => format!(
            "🎧 DJ kısıtlaması kaldırıldı; müziği kanaldaki herkes yönetebilir. (Maks süre: {})",
            if settings.max_length_secs > 0 { format!("{} sn", settings.max_length_secs) } else { "sınırsız".to_owned() }
        ),
    };
    private(ctx, &text).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
enum BlockAction {
    #[name = "Ekle"]
    Add,
    #[name = "Kaldır"]
    Remove,
    #[name = "Listele"]
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
enum BlockKind {
    #[name = "Şarkı"]
    Song,
    #[name = "Şarkıcı"]
    Artist,
}

/// Engel listesine girdi ekler ya da çıkarır; değişti mi döner. Sınırlar panelle aynıdır (`parse_entries`).
fn edit_blocklist(list: &mut Vec<String>, action: BlockAction, value: &str) -> bool {
    let key = crate::music::tidy::fold(value.trim());
    let before = list.len();
    match action {
        BlockAction::Add => {
            let mut lines = list.clone();
            lines.push(value.to_owned());
            *list = crate::music::blocklist::parse_entries(&lines.join("\n"));
        }
        BlockAction::Remove => list.retain(|e| crate::music::tidy::fold(e) != key),
        BlockAction::List => {}
    }
    list.len() != before
}

/// Şarkı ve şarkıcı engeli: engelli olan hiçbir yoldan sıraya girmez (Sunucuyu Yönet izni gerekir).
#[poise::command(slash_command, guild_only, rename = "engel", required_permissions = "MANAGE_GUILD")]
async fn m_engel(
    ctx: Context<'_>,
    #[rename = "işlem"]
    #[description = "Ekle, kaldır ya da listele"]
    action: BlockAction,
    #[rename = "tür"]
    #[description = "Şarkı mı şarkıcı mı (listelerken boş bırakılabilir)"]
    kind: Option<BlockKind>,
    #[rename = "değer"]
    #[description = "Şarkı: YouTube bağlantısı ya da adı; şarkıcı: adı"]
    #[max_length = 100]
    value: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id(ctx)?;
    let data = ctx.data();
    let mut settings = data.music.settings(guild_id);
    let show = |items: &[String]| if items.is_empty() { "—".to_owned() } else { items.iter().map(|e| format!("`{e}`")).collect::<Vec<_>>().join(", ") };
    if action == BlockAction::List {
        let mut text = String::from("🚫 **Müzik engelleri**");
        if kind != Some(BlockKind::Artist) {
            text.push_str(&format!("\nŞarkılar: {}", show(&settings.blocked_songs)));
        }
        if kind != Some(BlockKind::Song) {
            text.push_str(&format!("\nŞarkıcılar: {}", show(&settings.blocked_artists)));
        }
        let text: String = text.chars().take(1900).collect();
        return private(ctx, &text).await;
    }
    let (Some(kind), Some(value)) = (kind, value.as_deref().map(str::trim).filter(|v| !v.is_empty())) else {
        return private(ctx, "Eklemek ya da kaldırmak için **tür** ve **değer** gerekli.").await;
    };
    let list = match kind {
        BlockKind::Song => &mut settings.blocked_songs,
        BlockKind::Artist => &mut settings.blocked_artists,
    };
    if !edit_blocklist(list, action, value) {
        let why = match action {
            BlockAction::Add => "zaten listede ya da liste dolu",
            _ => "listede yok",
        };
        return private(ctx, &format!("Değişiklik yok: `{value}` {why}.")).await;
    }
    data.music.save_settings(&data.db, guild_id, settings).await?;
    let text = match action {
        BlockAction::Add => {
            let dropped = data.music.drop_blocked(guild_id).await;
            let extra = if dropped > 0 { format!(" Sıradan / çalan {dropped} şarkı çıkarıldı.") } else { String::new() };
            format!("🚫 `{value}` engellendi; artık sıraya girmez.{extra}")
        }
        _ => format!("✅ `{value}` engelden kaldırıldı."),
    };
    private(ctx, &text).await
}

/// Şu anki sırayı kendi adına bir çalma listesi olarak kaydeder.
#[poise::command(slash_command, guild_only, rename = "liste-kaydet")]
async fn m_liste_kaydet(ctx: Context<'_>, #[description = "Listenin adı"] #[max_length = 40] ad: String) -> Result<(), Error> {
    use crate::music::playlists::{self, SavedTrack};
    let guild_id = guild_id(ctx)?;
    let Some(name) = playlists::normalize_name(&ad) else {
        return private(ctx, "Liste adı 1-40 karakter olmalı.").await;
    };
    let Some(call) = player(ctx, guild_id).await.songbird().get(guild_id) else {
        return private(ctx, "Kaydedilecek bir sıra yok; önce `/çal` ile şarkı ekle.").await;
    };
    let handles = call.lock().await.queue().current_queue();
    let music = player(ctx, guild_id).await;
    let tracks: Vec<SavedTrack> = handles.iter().filter_map(|h| music.track_info(h.uuid())).take(playlists::MAX_TRACKS).map(|i| SavedTrack { title: i.title, url: i.url }).collect();
    if tracks.is_empty() {
        return private(ctx, "Kaydedilecek bir sıra yok; önce `/çal` ile şarkı ekle.").await;
    }
    let db = &ctx.data().db;
    let exists = playlists::load(db, ctx.author().id, &name).await?.is_some();
    if !exists && playlists::count(db, ctx.author().id).await? >= playlists::MAX_LISTS {
        return private(ctx, &format!("En fazla {} listen olabilir; `/müzik liste-sil` ile birini kaldır.", playlists::MAX_LISTS)).await;
    }
    playlists::save(db, ctx.author().id, &name, &tracks).await?;
    private(ctx, &format!("💾 **{name}** listesi {} şarkıyla kaydedildi. Çalmak için: `/müzik liste-çal ad:{name}`", tracks.len())).await
}

/// Kayıtlı çalma listeni sıraya ekler.
#[poise::command(slash_command, guild_only, rename = "liste-çal")]
async fn m_liste_cal(ctx: Context<'_>, #[description = "Listenin adı"] #[max_length = 40] ad: String) -> Result<(), Error> {
    use crate::music::playlists;
    let guild_id = guild_id(ctx)?;
    let Some(voice_channel) = voice_channel_of(ctx, guild_id, ctx.author().id) else {
        return private(ctx, "🔊 Önce bir ses kanalına gir.").await;
    };
    let Some(name) = playlists::normalize_name(&ad) else {
        return private(ctx, "Liste adı 1-40 karakter olmalı.").await;
    };
    let Some(tracks) = playlists::load(&ctx.data().db, ctx.author().id, &name).await? else {
        return private(ctx, "Bu adda bir listen yok. `/müzik listelerim` ile bakabilirsin.").await;
    };
    ctx.defer().await?;
    let music = player(ctx, guild_id).await;
    let items = music.saved_inputs(tracks, ctx.author().id, guild_id);
    let enqueued = match music.enqueue_many(Arc::clone(&ctx.serenity_context().http), guild_id, voice_channel, ctx.channel_id(), items).await {
        Ok(enqueued) => enqueued,
        Err(e) => {
            tracing::warn!(guild = %guild_id, error = ?e, "Ses kanalına katılınamadı");
            ctx.say("❌ Ses kanalına katılamadım. Kanalda **Bağlan** ve **Konuş** iznim olduğundan emin ol.").await?;
            return Ok(());
        }
    };
    if enqueued.added == 0 {
        ctx.say(format!("🚫 Listedeki şarkıların hepsi bu sunucuda engelli.{}", enqueued.blocked_note())).await?;
        return Ok(());
    }
    let handle = ctx.say(format!("📜 **{name}** listesinden **{}** şarkı sıraya eklendi.{}", enqueued.added, enqueued.blocked_note())).await?;
    // Kart zaten `send_card` ile en alta gönderilir.
    tidy_enqueued(ctx, guild_id, &handle, false).await;
    send_card(ctx, guild_id).await
}

/// Kayıtlı çalma listelerini gösterir.
#[poise::command(slash_command, guild_only, rename = "listelerim")]
async fn m_listelerim(ctx: Context<'_>) -> Result<(), Error> {
    let lists = crate::music::playlists::list(&ctx.data().db, ctx.author().id).await?;
    if lists.is_empty() {
        return private(ctx, "Kayıtlı listen yok. Sırada şarkı varken `/müzik liste-kaydet` ile kaydedebilirsin.").await;
    }
    let lines: Vec<String> = lists.iter().map(|(name, count)| format!("📜 **{name}** — {count} şarkı")).collect();
    private(ctx, &lines.join("\n")).await
}

/// Kayıtlı bir çalma listeni siler.
#[poise::command(slash_command, guild_only, rename = "liste-sil")]
async fn m_liste_sil(ctx: Context<'_>, #[description = "Listenin adı"] #[max_length = 40] ad: String) -> Result<(), Error> {
    let name = crate::music::playlists::normalize_name(&ad).unwrap_or_default();
    let deleted = crate::music::playlists::delete(&ctx.data().db, ctx.author().id, &name).await?;
    private(ctx, if deleted { "🗑️ Liste silindi." } else { "Bu adda bir listen yok." }).await
}

fn title_of(ctx: Context<'_>, id: uuid::Uuid) -> String {
    ctx.data()
        .players()
        .find_map(|m| m.track_info(id))
        .map_or_else(|| "şarkı".to_owned(), |i| i.title)
}

async fn private(ctx: Context<'_>, text: &str) -> Result<(), Error> {
    ctx.send(CreateReply::default().content(text).ephemeral(true))
        .await?;
    Ok(())
}

#[cfg(test)]
mod blocklist_command_tests {
    use super::{edit_blocklist, BlockAction};

    #[test]
    fn add_and_remove_ignore_case_and_duplicates() {
        let mut list = vec!["Tarkan".to_owned()];
        assert!(!edit_blocklist(&mut list, BlockAction::Add, "TARKAN"));
        assert!(edit_blocklist(&mut list, BlockAction::Add, "Sezen Aksu"));
        assert!(edit_blocklist(&mut list, BlockAction::Remove, "tarkan"));
        assert_eq!(list, vec!["Sezen Aksu".to_owned()]);
        assert!(!edit_blocklist(&mut list, BlockAction::Remove, "yok"));
    }
}
