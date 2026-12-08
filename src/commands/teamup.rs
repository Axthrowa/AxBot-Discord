//! Topluluk araçları (G12): `/oyun takım-ara`, `/eğlence sıra · geri-sayım · bekleme-hatırlat`,
//! `/rol etiket-paneli`, `/kartım referans`, `/üye mesai`.

use poise::serenity_prelude::{self as serenity, CreateAllowedMentions, CreateEmbed, Mentionable};
use poise::CreateReply;

use super::moderation::{guild_id, reply_private};
use crate::data::Context;
use crate::db::snowflake;
use crate::error::Error;
use crate::scheduler::Task;
use crate::teamup::{self, Board, Kind};

/// Takım arkadaşı ara: katılanlar listelenir, takım dolunca herkes etiketlenir.
#[poise::command(slash_command, guild_only, rename = "takım-ara", user_cooldown = 30)]
pub async fn takim_ara(
    ctx: Context<'_>,
    #[rename = "oyun"]
    #[description = "Hangi oyun / etkinlik"]
    #[max_length = 80]
    game: String,
    #[rename = "kişi"]
    #[description = "Sen dahil kaç kişilik takım"]
    #[min = 2]
    #[max = 20]
    size: u32,
    #[rename = "not"]
    #[description = "Ek bilgi (rütbe, saat, mod…)"]
    #[max_length = 200]
    note: Option<String>,
) -> Result<(), Error> {
    let board = Board { kind: Kind::Lfg, owner: ctx.author().id.get(), title: game, note: note.unwrap_or_default(), size, members: vec![ctx.author().id.get()], closed: false };
    post_board(ctx, board).await
}

/// Sıra kur: üyeler katılır / ayrılır, kuran ya da yetkili sıradakini çağırır.
#[poise::command(slash_command, guild_only, rename = "sıra")]
pub async fn sira(
    ctx: Context<'_>,
    #[rename = "başlık"]
    #[description = "Ne için sıra (ör. Şarkı isteği, 1v1)"]
    #[max_length = 100]
    title: String,
) -> Result<(), Error> {
    let board = Board { kind: Kind::Queue, owner: ctx.author().id.get(), title, note: String::new(), size: 0, members: Vec::new(), closed: false };
    post_board(ctx, board).await
}

async fn post_board(ctx: Context<'_>, board: Board) -> Result<(), Error> {
    let handle = ctx.send(CreateReply::default().embed(board.embed()).components(board.buttons()).allowed_mentions(CreateAllowedMentions::new())).await?;
    let message = handle.message().await?;
    teamup::save(&ctx.data().redis, message.id, &board).await?;
    Ok(())
}

/// Geri sayım başlat; süre dolunca duyurulur, kuran iptal edebilir.
#[poise::command(slash_command, guild_only, rename = "geri-sayım")]
pub async fn geri_sayim(
    ctx: Context<'_>,
    #[rename = "süre"]
    #[description = "Ne kadar sonra (örn. 10dk, 2sa, 3g)"]
    length: String,
    #[rename = "başlık"]
    #[description = "Neye geri sayılıyor"]
    #[max_length = 100]
    title: String,
) -> Result<(), Error> {
    let length = match crate::moderation::duration::parse(&length) {
        Ok(d) if d > teamup::MAX_COUNTDOWN => return reply_private(ctx, "En fazla 30 günlük geri sayım kurulabilir.").await,
        Ok(d) if d.as_secs() < 10 => return reply_private(ctx, "En az 10 saniye olmalı.").await,
        Ok(d) => d,
        Err(e) => return reply_private(ctx, format!("Geçersiz süre: {e}")).await,
    };
    let end = serenity::Timestamp::now().unix_timestamp() + i64::try_from(length.as_secs())?;
    let handle = ctx.send(CreateReply::default().embed(teamup::countdown_embed(&title, end, "Geri sayım başladı.")).components(teamup::cancel_button())).await?;
    let message = handle.message().await?;
    let data = ctx.data();
    teamup::start_countdown(&data.redis, message.id, ctx.author().id, length.as_secs()).await?;
    data.scheduler.schedule(end, &Task::CountdownEnd { channel_id: ctx.channel_id().get(), message_id: message.id.get(), title }).await?;
    Ok(())
}

/// Düğmeyle rol etiketleme paneli kur (bekleme süreli; herkes basabilir).
#[poise::command(slash_command, guild_only, rename = "etiket-paneli", required_permissions = "MANAGE_ROLES", required_bot_permissions = "SEND_MESSAGES")]
pub async fn etiket_paneli(
    ctx: Context<'_>,
    #[description = "Etiketlenecek rol"] rol: serenity::Role,
    #[rename = "bekleme"]
    #[description = "İki etiket arası dakika (varsayılan 30)"]
    #[min = 1]
    #[max = 1440]
    minutes: Option<u32>,
    #[rename = "açıklama"]
    #[description = "Panelde yazacak metin"]
    #[max_length = 300]
    text: Option<String>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    if rol.id == guild.everyone_role() {
        return reply_private(ctx, "@everyone için panel kurulamaz.").await;
    }
    let minutes = minutes.unwrap_or(30);
    let embed = CreateEmbed::new()
        .title(format!("📣 {} etiketle", rol.name))
        .description(format!("{}\n\nDüğmeye basan rolü etiketler. İki etiket arasında en az **{minutes} dakika** olmalı.", text.unwrap_or_default()))
        .colour(serenity::Colour::BLURPLE);
    let note = if rol.mentionable { "" } else { "\n⚠️ Rol \"herkes etiketleyebilsin\" değil; botun **@everyone, @here ve Tüm Rollerden Bahset** izni yoksa bildirim gitmez." };
    ctx.channel_id().send_message(ctx, serenity::CreateMessage::new().embed(embed).components(teamup::role_ping_button(rol.id, minutes, &format!("📣 {}", rol.name)))).await?;
    reply_private(ctx, format!("✅ Panel kuruldu.{note}")).await
}

/// Bir üyeye referans ver (1-5 yıldız + yorum) ya da referanslarına bak.
#[poise::command(slash_command, guild_only, rename = "referans")]
pub async fn referans(
    ctx: Context<'_>,
    #[rename = "üye"]
    #[description = "Kimin"]
    member: serenity::User,
    #[rename = "yıldız"]
    #[description = "Vereceğin puan (boşsa yalnız gösterir)"]
    #[min = 1]
    #[max = 5]
    stars: Option<u8>,
    #[rename = "yorum"]
    #[description = "Kısa yorum"]
    #[max_length = 200]
    comment: Option<String>,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let (g, u) = (snowflake(guild.get())?, snowflake(member.id.get())?);
    let mut given = String::new();
    if let Some(stars) = stars {
        if member.id == ctx.author().id || member.bot {
            return reply_private(ctx, "Kendine ya da bir bota referans veremezsin.").await;
        }
        sqlx::query(
            "INSERT INTO member_vouches (guild_id, user_id, author_id, stars, comment) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (guild_id, user_id, author_id) DO UPDATE SET stars = EXCLUDED.stars, comment = EXCLUDED.comment, created_at = now()",
        )
        .bind(g)
        .bind(u)
        .bind(snowflake(ctx.author().id.get())?)
        .bind(i16::from(stars))
        .bind(comment.as_deref().map(str::trim).filter(|c| !c.is_empty()))
        .execute(&data.db)
        .await?;
        given = format!("✅ {} için referansın kaydedildi.\n\n", member.mention());
    }
    let (count, average): (i64, Option<f64>) = sqlx::query_as("SELECT COUNT(*), AVG(stars)::FLOAT8 FROM member_vouches WHERE guild_id = $1 AND user_id = $2")
        .bind(g)
        .bind(u)
        .fetch_one(&data.db)
        .await?;
    let recent: Vec<(i64, i16, Option<String>)> = sqlx::query_as(
        "SELECT author_id, stars, comment FROM member_vouches WHERE guild_id = $1 AND user_id = $2 ORDER BY created_at DESC LIMIT 5",
    )
    .bind(g)
    .bind(u)
    .fetch_all(&data.db)
    .await?;
    let lines: Vec<String> = recent
        .iter()
        .map(|(author, stars, comment)| format!("{} <@{author}>{}", "⭐".repeat(usize::try_from(*stars).unwrap_or(0)), comment.as_deref().map_or_else(String::new, |c| format!(": {c}"))))
        .collect();
    let summary = if count == 0 { "Henüz referans yok.".to_owned() } else { format!("**{:.1}** / 5 · {count} referans\n\n{}", average.unwrap_or(0.0), lines.join("\n")) };
    let embed = CreateEmbed::new().title(format!("🤝 {} — referanslar", member.global_name.as_deref().unwrap_or(&member.name))).description(format!("{given}{summary}")).colour(serenity::Colour::GOLD);
    ctx.send(CreateReply::default().embed(embed).allowed_mentions(CreateAllowedMentions::new())).await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum ShiftAction {
    #[name = "Giriş"]
    In,
    #[name = "Çıkış"]
    Out,
    #[name = "Haftalık rapor"]
    Report,
}

/// Yetkili mesaisi: giriş / çıkış yap ya da son 7 günün raporuna bak.
#[poise::command(slash_command, guild_only, rename = "mesai")]
pub async fn mesai(
    ctx: Context<'_>,
    #[rename = "işlem"]
    #[description = "Ne yapılsın"]
    action: ShiftAction,
) -> Result<(), Error> {
    let guild = guild_id(ctx)?;
    let data = ctx.data();
    let (g, u) = (snowflake(guild.get())?, snowflake(ctx.author().id.get())?);
    match action {
        ShiftAction::In => {
            // Açık mesai varsa benzersiz dizin eklemeyi engeller.
            let started = sqlx::query("INSERT INTO staff_shifts (guild_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING").bind(g).bind(u).execute(&data.db).await?;
            if started.rows_affected() == 0 {
                return reply_private(ctx, "Zaten mesaidesin. Bitirmek için `işlem: Çıkış`.").await;
            }
            reply_private(ctx, format!("🟢 Mesai başladı (<t:{}:t>).", serenity::Timestamp::now().unix_timestamp())).await
        }
        ShiftAction::Out => {
            let seconds: Option<i64> = sqlx::query_scalar(
                "UPDATE staff_shifts SET ended_at = now() WHERE guild_id = $1 AND user_id = $2 AND ended_at IS NULL
                 RETURNING EXTRACT(EPOCH FROM (ended_at - started_at))::BIGINT",
            )
            .bind(g)
            .bind(u)
            .fetch_optional(&data.db)
            .await?;
            match seconds {
                Some(s) => reply_private(ctx, format!("🔴 Mesai bitti: **{}**.", hours_minutes(s))).await,
                None => reply_private(ctx, "Açık mesain yok. Başlatmak için `işlem: Giriş`.").await,
            }
        }
        ShiftAction::Report => {
            let rows: Vec<(i64, i64, bool)> = sqlx::query_as(
                "SELECT user_id,
                        SUM(EXTRACT(EPOCH FROM (COALESCE(ended_at, now()) - GREATEST(started_at, now() - INTERVAL '7 days'))))::BIGINT AS secs,
                        BOOL_OR(ended_at IS NULL) AS open
                 FROM staff_shifts WHERE guild_id = $1 AND COALESCE(ended_at, now()) > now() - INTERVAL '7 days'
                 GROUP BY user_id ORDER BY secs DESC LIMIT 20",
            )
            .bind(g)
            .fetch_all(&data.db)
            .await?;
            let text = if rows.is_empty() {
                "Son 7 günde mesai kaydı yok.".to_owned()
            } else {
                rows.iter().map(|(user, secs, open)| format!("<@{user}> — **{}**{}", hours_minutes(*secs), if *open { " 🟢" } else { "" })).collect::<Vec<_>>().join("\n")
            };
            let embed = CreateEmbed::new().title("🕒 Mesai raporu (son 7 gün)").description(text).colour(serenity::Colour::TEAL);
            ctx.send(CreateReply::default().embed(embed).ephemeral(true)).await?;
            Ok(())
        }
    }
}

fn hours_minutes(seconds: i64) -> String {
    let minutes = seconds.max(0) / 60;
    format!("{} sa {} dk", minutes / 60, minutes % 60)
}

/// Başka botların bekleme süresi bitince DM ile haber ver (aç / kapat).
#[poise::command(slash_command, guild_only, rename = "bekleme-hatırlat")]
pub async fn bekleme_hatirlat(
    ctx: Context<'_>,
    #[rename = "açık"]
    #[description = "Açılsın mı?"]
    on: bool,
) -> Result<(), Error> {
    crate::engage::set_cooldown_reader(&ctx.data().redis, ctx.author().id, on).await?;
    let text = if on {
        "✅ Açıldı. Bir botun sana verdiği cevapta bekleme süresi (Discord zaman damgası) varsa, süre dolunca DM ile haber vereceğim. DM'lerin açık olmalı."
    } else {
        "Kapatıldı."
    };
    reply_private(ctx, text).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn hours_minutes() {
        assert_eq!(super::hours_minutes(3_900), "1 sa 5 dk");
        assert_eq!(super::hours_minutes(-5), "0 sa 0 dk");
    }
}
