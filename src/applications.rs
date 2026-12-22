//! Başvuru formları (yetkili alımı vb.): panel butonu → soru formu → yetkili kanalına
//! Kabul/Ret butonlu başvuru. Kabul edilene rol verilir; sonuç başvurana DM ile bildirilir.
//!
//! Buton/form kimlikleri: `app:open:<form>`, `app:submit:<form>`, `app:pick<soru>:<form>`, `app:send:<form>`,
//! `app:accept:<başvuru>`, `app:deny:<başvuru>`, `app:reason:<başvuru>`. Bot yeniden başlasa da çalışır.
//!
//! Form 2.0: metin soruları modalda; seçim / çoklu seçim / onay soruları ardından gelen geçici mesajdaki
//! menülerde (taslak Redis'te 15 dk); dosya soruları başvurudan sonra DM'den alınıp yetkili kanalına aktarılır.
//! (serenity 0.12 Discord'un yeni modal bileşenlerini — dosya, onay kutusu — okuyamıyor.)

use poise::serenity_prelude::{
    self as serenity, ButtonStyle, CacheHttp, ChannelId, ComponentInteraction, ComponentInteractionDataKind, CreateActionRow,
    CreateAllowedMentions, CreateAttachment, CreateButton, CreateEmbed, CreateEmbedAuthor, CreateEmbedFooter,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, CreateModal, CreateSelectMenu,
    CreateSelectMenuKind, CreateSelectMenuOption, EditMessage, GuildId, Mentionable, MessageId, ModalInteraction,
    Permissions, RoleId, UserId,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, info, warn};

use crate::data::Data;
use crate::db::snowflake;
use crate::guild_config::to_id;
use crate::modals;
use crate::verification::modal_reply;

pub const PREFIX: &str = "app:";
pub const MAX_FORMS: i64 = 10;
const ANSWER_MAX: u16 = 1000;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Form {
    pub id: i64,
    pub name: String,
    pub questions: Vec<String>,
    pub review_channel_id: i64,
    pub role_id: Option<i64>,
}

impl Form {
    pub fn review_channel(&self) -> Option<ChannelId> {
        to_id(Some(self.review_channel_id)).map(ChannelId::new)
    }
    pub fn role(&self) -> Option<RoleId> {
        to_id(self.role_id).map(RoleId::new)
    }
}

pub async fn create_form(
    db: &PgPool,
    guild_id: GuildId,
    name: &str,
    questions: &[String],
    review_channel: ChannelId,
    role: Option<RoleId>,
) -> anyhow::Result<()> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM application_forms WHERE guild_id = $1")
        .bind(snowflake(guild_id.get())?)
        .fetch_one(db)
        .await?;
    if count >= MAX_FORMS {
        anyhow::bail!("en fazla {MAX_FORMS} form olabilir");
    }
    sqlx::query(
        "INSERT INTO application_forms (guild_id, name, questions, review_channel_id, role_id) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (guild_id, lower(name)) DO UPDATE
             SET questions = EXCLUDED.questions, review_channel_id = EXCLUDED.review_channel_id, role_id = EXCLUDED.role_id",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(name.trim())
    .bind(questions)
    .bind(snowflake(review_channel.get())?)
    .bind(role.map(|r| snowflake(r.get())).transpose()?)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn forms(db: &PgPool, guild_id: GuildId) -> anyhow::Result<Vec<Form>> {
    Ok(sqlx::query_as(
        "SELECT id, name, questions, review_channel_id, role_id FROM application_forms WHERE guild_id = $1 ORDER BY name",
    )
    .bind(snowflake(guild_id.get())?)
    .fetch_all(db)
    .await?)
}

pub async fn find_form(db: &PgPool, guild_id: GuildId, name: &str) -> anyhow::Result<Option<Form>> {
    Ok(sqlx::query_as(
        "SELECT id, name, questions, review_channel_id, role_id FROM application_forms
         WHERE guild_id = $1 AND lower(name) = lower($2)",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(name.trim())
    .fetch_optional(db)
    .await?)
}

/// Karar bekleyen başvurular (panelin gelen kutusu).
pub async fn pending(db: &PgPool, guild_id: GuildId) -> anyhow::Result<Vec<crate::panel::inbox::Pending>> {
    type Row = (i64, i64, i64, Vec<String>, Option<i64>, Option<i64>, chrono::DateTime<chrono::Utc>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, form_id, user_id, answers, channel_id, message_id, created_at FROM applications
         WHERE guild_id = $1 AND status = 'pending' ORDER BY id DESC LIMIT $2",
    )
    .bind(snowflake(guild_id.get())?)
    .bind(crate::panel::inbox::SHOWN)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let forms = forms(db, guild_id).await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, form_id, user_id, answers, channel, message, created_at)| {
            let form = forms.iter().find(|f| f.id == form_id)?;
            let questions = questions_of(form).into_iter().map(|q| q.title().to_owned());
            Some(crate::panel::inbox::Pending {
                id,
                user_id,
                message: channel.zip(message),
                title: format!("{} — Başvuru #{id}", form.name),
                // Form sonradan kısaltıldıysa fazla cevaplar da görünsün.
                fields: questions.chain(std::iter::repeat(String::new())).zip(answers).collect(),
                created_at,
            })
        })
        .collect())
}

async fn form_by_id(db: &PgPool, id: i64) -> anyhow::Result<Option<Form>> {
    Ok(sqlx::query_as("SELECT id, name, questions, review_channel_id, role_id FROM application_forms WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?)
}

pub async fn delete_form(db: &PgPool, guild_id: GuildId, name: &str) -> anyhow::Result<bool> {
    let result = sqlx::query("DELETE FROM application_forms WHERE guild_id = $1 AND lower(name) = lower($2)")
        .bind(snowflake(guild_id.get())?)
        .bind(name.trim())
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

pub fn panel_message(form: &Form, description: Option<&str>) -> CreateMessage {
    let embed = CreateEmbed::new()
        .title(format!("📝 {}", form.name))
        .description(description.unwrap_or("Başvurmak için aşağıdaki butona bas ve soruları cevapla."))
        .colour(serenity::Colour::BLURPLE)
        .footer(CreateEmbedFooter::new(format!("{} soru", form.questions.len())));
    let button = CreateButton::new(format!("{PREFIX}open:{}", form.id))
        .label("Başvur")
        .emoji('📝')
        .style(ButtonStyle::Primary);
    CreateMessage::new().embed(embed).components(vec![CreateActionRow::Buttons(vec![button])])
}

/// `app:open:12` → ("open", 12)
fn parse(custom_id: &str) -> Option<(&str, i64)> {
    let rest = custom_id.strip_prefix(PREFIX)?;
    let (kind, id) = rest.split_once(':')?;
    Some((kind, id.parse().ok()?))
}

// ---------------------------------------------------------------- Soru türleri

/// Modal dışı en fazla seçim sorusu (her biri bir satır; beşinci satır Gönder butonu).
pub const MAX_CHOICES: usize = 4;
pub const MAX_FILES: usize = 3;
pub const MAX_QUESTIONS: usize = 10;
const MAX_OPTIONS: usize = 25;
const OPTION_MAX: usize = 100;
const PLACEHOLDER_MAX: usize = 150;
/// Taslak (modal → menüler) ve dosya bekleme süresi.
const DRAFT_SECS: u64 = 15 * 60;
const FILE_SECS: u64 = 30 * 60;
/// Botun yükleyebileceği güvenli dosya boyutu.
const FILE_MAX_BYTES: u32 = 8 * 1024 * 1024;

/// Soru metninin başındaki önek türü belirler: `[seç] Soru | A | B`, `[çoklu] Soru | A | B`, `[onay] Metin`,
/// `[dosya] Soru`; öneksiz satır metin sorusudur. İngilizce önekler de geçer: choice, multi, check, file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    Text(String),
    Choice { title: String, options: Vec<String>, multi: bool },
    Confirm(String),
    File(String),
}

impl Question {
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        let Some((tag, rest)) = raw.strip_prefix('[').and_then(|r| r.split_once(']')) else {
            return Self::Text(raw.to_owned());
        };
        let rest = rest.trim().to_owned();
        match tag.trim().to_lowercase().as_str() {
            "seç" | "sec" | "choice" | "çoklu" | "coklu" | "multi" => {
                let mut parts = rest.split('|').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned);
                let title = parts.next().unwrap_or_default();
                let multi = matches!(tag.trim().to_lowercase().as_str(), "çoklu" | "coklu" | "multi");
                Self::Choice { title, options: parts.collect(), multi }
            }
            "onay" | "check" => Self::Confirm(rest),
            "dosya" | "file" => Self::File(rest),
            _ => Self::Text(raw.to_owned()),
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Text(t) | Self::Confirm(t) | Self::File(t) | Self::Choice { title: t, .. } => t,
        }
    }

    fn is_menu(&self) -> bool {
        matches!(self, Self::Choice { .. } | Self::Confirm(_))
    }
}

/// Formun soruları Discord sınırlarına sığıyor mu? Hata kodu panel uyarısıdır.
pub fn validate_questions(questions: &[String]) -> Result<(), &'static str> {
    let parsed: Vec<Question> = questions.iter().map(|q| Question::parse(q)).collect();
    if parsed.is_empty() || parsed.len() > MAX_QUESTIONS {
        return Err(if parsed.is_empty() { "bos" } else { "limit" });
    }
    let count = |f: fn(&Question) -> bool| parsed.iter().filter(|q| f(q)).count();
    if count(|q| matches!(q, Question::Text(_))) > modals::MAX_FIELDS
        || count(Question::is_menu) > MAX_CHOICES
        || count(|q| matches!(q, Question::File(_))) > MAX_FILES
    {
        return Err("limit");
    }
    for question in &parsed {
        if question.title().is_empty() {
            return Err("bos");
        }
        let too_long = match question {
            Question::Text(t) => t.chars().count() > modals::MAX_LABEL,
            Question::Choice { title, options, .. } => {
                if options.len() < 2 || options.len() > MAX_OPTIONS {
                    return Err("secenek");
                }
                title.chars().count() > PLACEHOLDER_MAX || options.iter().any(|o| o.chars().count() > OPTION_MAX)
            }
            Question::Confirm(t) | Question::File(t) => t.chars().count() > OPTION_MAX,
        };
        if too_long {
            return Err("soru_metin");
        }
    }
    Ok(())
}

fn questions_of(form: &Form) -> Vec<Question> {
    form.questions.iter().map(|q| Question::parse(q)).collect()
}

fn draft_key(form_id: i64, user: UserId) -> String {
    format!("app:draft:{form_id}:{user}")
}

async fn load_draft(data: &Data, form_id: i64, user: UserId) -> Option<Vec<Option<String>>> {
    let mut conn = data.redis.clone();
    let raw: Option<String> = redis::cmd("GET").arg(draft_key(form_id, user)).query_async(&mut conn).await.ok()?;
    serde_json::from_str(&raw?).ok()
}

async fn save_draft(data: &Data, form_id: i64, user: UserId, answers: &[Option<String>]) -> anyhow::Result<()> {
    let mut conn = data.redis.clone();
    let _: () = redis::cmd("SET")
        .arg(draft_key(form_id, user))
        .arg(serde_json::to_string(answers)?)
        .arg("EX")
        .arg(DRAFT_SECS)
        .query_async(&mut conn)
        .await?;
    Ok(())
}

/// Seçim soruları için menüler ve Gönder butonu.
fn menu_rows(form: &Form) -> Vec<CreateActionRow> {
    let mut rows: Vec<CreateActionRow> = questions_of(form)
        .iter()
        .enumerate()
        .filter(|(_, q)| q.is_menu())
        .take(MAX_CHOICES)
        .map(|(i, question)| {
            let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
            let (options, max) = match question {
                Question::Choice { options, multi, .. } => (
                    options.iter().take(MAX_OPTIONS).map(|o| CreateSelectMenuOption::new(cut(o, OPTION_MAX), cut(o, OPTION_MAX))).collect::<Vec<_>>(),
                    if *multi { options.len().min(MAX_OPTIONS) } else { 1 },
                ),
                _ => (vec![CreateSelectMenuOption::new("✅ Onaylıyorum", "✅")], 1),
            };
            let menu = CreateSelectMenu::new(format!("{PREFIX}pick{i}:{}", form.id), CreateSelectMenuKind::String { options })
                .placeholder(cut(question.title(), PLACEHOLDER_MAX))
                .min_values(1)
                .max_values(u8::try_from(max).unwrap_or(1));
            CreateActionRow::SelectMenu(menu)
        })
        .collect();
    rows.push(CreateActionRow::Buttons(vec![CreateButton::new(format!("{PREFIX}send:{}", form.id))
        .label("Gönder")
        .emoji('📨')
        .style(ButtonStyle::Success)]));
    rows
}

fn menu_message(form: &Form) -> CreateInteractionResponseMessage {
    let lines: Vec<String> = questions_of(form)
        .iter()
        .filter(|q| q.is_menu())
        .map(|q| match q {
            Question::Confirm(t) => format!("• {t} — onaylaman gerekiyor"),
            other => format!("• {}", other.title()),
        })
        .collect();
    CreateInteractionResponseMessage::new()
        .content(format!("📝 **{}** — son adım: seçimlerini yap, sonra **Gönder**'e bas (15 dakika).\n{}", form.name, lines.join("\n")))
        .components(menu_rows(form))
        .ephemeral(true)
}

pub async fn handle_button(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction) -> anyhow::Result<()> {
    let Some((kind, id)) = parse(&interaction.data.custom_id) else {
        return Ok(());
    };
    match kind {
        "open" => open_form(ctx, data, interaction, id).await,
        "send" => send_draft(ctx, data, interaction, id).await,
        pick if pick.starts_with("pick") => pick_choice(ctx, data, interaction, id, &pick[4..]).await,
        "accept" => review(ctx, &data.db, interaction, id, true, None).await,
        "deny" => {
            if !is_reviewer(interaction) {
                return ephemeral(ctx, interaction, "Başvuruları sadece yetkililer (Rolleri Yönet izni) değerlendirebilir.").await;
            }
            let modal = CreateModal::new(format!("{PREFIX}reason:{id}"), "Ret sebebi")
                .components(vec![modals::text_field("reason", "Sebep (başvurana iletilir, boş bırakılabilir)", true, false, 500)]);
            interaction.create_response(ctx, CreateInteractionResponse::Modal(modal)).await?;
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn open_form(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction, form_id: i64) -> anyhow::Result<()> {
    let db = &data.db;
    let Some(form) = form_by_id(db, form_id).await? else {
        return ephemeral(ctx, interaction, "Bu başvuru formu artık yok.").await;
    };
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM applications WHERE form_id = $1 AND user_id = $2 AND status = 'pending')",
    )
    .bind(form.id)
    .bind(snowflake(interaction.user.id.get())?)
    .fetch_one(db)
    .await?;
    if pending {
        return ephemeral(ctx, interaction, "⏳ Bu forma zaten bir başvurun var; sonuçlanmasını bekle.").await;
    }
    if let Some(role) = form.role() {
        if interaction.member.as_ref().is_some_and(|m| m.roles.contains(&role)) {
            return ephemeral(ctx, interaction, &format!("Zaten {} rolün var.", role.mention())).await;
        }
    }
    let questions = questions_of(&form);
    if questions.len() <= modals::MAX_FIELDS {
        // Form 2.0: bütün sorular tek pencerede (metin, seçenek / onay grubu, dosya yükleme).
        let custom_id = format!("{PREFIX}form:{}", form.id);
        modals::open(&ctx.http, interaction.id, &interaction.token, &custom_id, &form.name, form_components(&questions)).await?;
        return Ok(());
    }
    // Beşten çok soru: eski akış (metin modalı → seçim menüleri → dosyalar DM ile).
    let fields: Vec<CreateActionRow> = questions
        .iter()
        .enumerate()
        .filter_map(|(i, q)| match q {
            Question::Text(t) => Some(modals::text_field(&format!("q{i}"), t, true, true, ANSWER_MAX)),
            _ => None,
        })
        .take(modals::MAX_FIELDS)
        .collect();
    if fields.is_empty() {
        // Metin sorusu yok: doğrudan seçim adımı (ya da yalnızca dosya sorusu varsa hemen başvuru).
        save_draft(data, form.id, interaction.user.id, &vec![None; questions.len()]).await?;
        if questions.iter().any(Question::is_menu) {
            interaction.create_response(ctx, CreateInteractionResponse::Message(menu_message(&form))).await?;
            return Ok(());
        }
        let Some(guild_id) = interaction.guild_id else { return Ok(()) };
        let text = finalize(ctx, data, guild_id, &interaction.user, &form, vec![None; questions.len()], None).await?;
        return ephemeral(ctx, interaction, &text).await;
    }
    let title: String = form.name.chars().take(45).collect();
    let modal = CreateModal::new(format!("{PREFIX}submit:{}", form.id), title).components(fields);
    interaction.create_response(ctx, CreateInteractionResponse::Modal(modal)).await?;
    Ok(())
}

async fn pick_choice(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction, form_id: i64, index: &str) -> anyhow::Result<()> {
    let Ok(index) = index.parse::<usize>() else { return Ok(()) };
    let ComponentInteractionDataKind::StringSelect { values } = &interaction.data.kind else { return Ok(()) };
    let Some(mut answers) = load_draft(data, form_id, interaction.user.id).await else {
        return ephemeral(ctx, interaction, "⏰ Sürenin dolduğu için seçimin kaydedilemedi; **Başvur** butonuna tekrar bas.").await;
    };
    if let Some(slot) = answers.get_mut(index) {
        *slot = Some(values.join(", "));
    }
    save_draft(data, form_id, interaction.user.id, &answers).await?;
    interaction.create_response(ctx, CreateInteractionResponse::Acknowledge).await?;
    Ok(())
}

async fn send_draft(ctx: &serenity::Context, data: &Data, interaction: &ComponentInteraction, form_id: i64) -> anyhow::Result<()> {
    let (Some(guild_id), Some(form)) = (interaction.guild_id, form_by_id(&data.db, form_id).await?) else {
        return ephemeral(ctx, interaction, "Bu başvuru formu artık yok.").await;
    };
    let Some(answers) = load_draft(data, form_id, interaction.user.id).await else {
        return ephemeral(ctx, interaction, "⏰ Süre doldu; **Başvur** butonuna tekrar bas.").await;
    };
    let questions = questions_of(&form);
    let missing: Vec<&str> = questions.iter().zip(&answers).filter(|(q, a)| q.is_menu() && a.is_none()).map(|(q, _)| q.title()).collect();
    if !missing.is_empty() {
        let list = missing.iter().map(|t| format!("• {t}")).collect::<Vec<_>>().join("\n");
        return ephemeral(ctx, interaction, &format!("Şunları seçmeden gönderemezsin:\n{list}")).await;
    }
    // Kayıt ve kanala gönderim 3 sn'yi aşabilir; Discord'a önce haber verilir.
    interaction.defer(ctx).await?;
    let mut conn = data.redis.clone();
    let taken: i64 = redis::cmd("DEL").arg(draft_key(form_id, interaction.user.id)).query_async(&mut conn).await?;
    if taken == 0 {
        // Düğmeye iki kez basıldı; ilki gönderiyor.
        return Ok(());
    }
    let text = finalize(ctx, data, guild_id, &interaction.user, &form, answers, None).await?;
    interaction.edit_response(ctx, serenity::EditInteractionResponse::new().content(text).components(Vec::new())).await?;
    Ok(())
}

pub async fn handle_modal(ctx: &serenity::Context, data: &Data, modal: &ModalInteraction) -> anyhow::Result<()> {
    let Some((kind, id)) = parse(&modal.data.custom_id) else {
        return Ok(());
    };
    match kind {
        "submit" => submit(ctx, data, modal, id).await,
        "form" => submit_form(ctx, data, modal, id).await,
        "reason" => {
            let reason = modals::values(modal).into_iter().next().filter(|r| !r.trim().is_empty());
            review_from_modal(ctx, &data.db, modal, id, reason).await
        }
        _ => Ok(()),
    }
}

async fn submit(ctx: &serenity::Context, data: &Data, modal: &ModalInteraction, form_id: i64) -> anyhow::Result<()> {
    let (Some(guild_id), Some(form)) = (modal.guild_id, form_by_id(&data.db, form_id).await?) else {
        return modal_reply(ctx, modal, "Bu başvuru formu artık yok.").await;
    };
    let questions = questions_of(&form);
    // Modal yalnızca metin sorularını taşır; cevaplar soru sırasına yerleştirilir.
    let mut typed = modals::values(modal).into_iter();
    let answers: Vec<Option<String>> =
        questions.iter().map(|q| if matches!(q, Question::Text(_)) { typed.next() } else { None }).collect();
    if questions.iter().any(Question::is_menu) {
        save_draft(data, form.id, modal.user.id, &answers).await?;
        modal.create_response(ctx, CreateInteractionResponse::Message(menu_message(&form))).await?;
        return Ok(());
    }
    modal.defer_ephemeral(ctx).await?;
    let text = finalize(ctx, data, guild_id, &modal.user, &form, answers, None).await?;
    modal.edit_response(ctx, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

/// Dosya bekleme durumu (üyenin DM'i): başvuru mesajı ve sıradaki dosya soruları.
#[derive(Serialize, Deserialize)]
struct FileWait {
    app: i64,
    channel: u64,
    message: u64,
    guild: u64,
    pending: Vec<String>,
}

fn file_key(user: UserId) -> String {
    format!("app:file:{user}")
}

/// Yetkili mesajında bir cevabın en fazla uzunluğu. Discord gömülü mesajın tamamını 6000 karakterle sınırlar; başlık,
/// başvuran ve sonuç alanına (ret sebebi) yer kalmazsa başvuru hiç gönderilemezdi. Cevabın tamamı panelde görünür.
fn answer_limit(total: usize, questions: usize) -> usize {
    if total <= 5240 { 1024 } else { 4200 / questions.max(1) }
}

/// Başvuruyu kaydeder ve yetkili kanalına gönderir; başvurana gösterilecek metni döner.
/// `uploaded`: Form 2.0 ile yüklenen dosyalar (soru, dosyalar); `None` ise dosya soruları DM ile istenir.
async fn finalize(
    ctx: &serenity::Context,
    data: &Data,
    guild_id: GuildId,
    user: &serenity::User,
    form: &Form,
    answers: Vec<Option<String>>,
    uploaded: Option<Vec<(String, Vec<modals::Upload>)>>,
) -> anyhow::Result<String> {
    let db = &data.db;
    let Some(channel) = form.review_channel() else {
        return Ok("Başvuru kanalı ayarlı değil.".to_owned());
    };
    let questions = questions_of(form);
    let files: Vec<String> = questions.iter().filter_map(|q| match q {
        Question::File(t) => Some(t.clone()),
        _ => None,
    }).collect();
    let answers: Vec<String> = questions
        .iter()
        .zip(answers.into_iter().chain(std::iter::repeat(None)))
        .map(|(q, a)| match q {
            Question::File(_) if uploaded.is_none() => "📎 DM ile bekleniyor".to_owned(),
            _ => a.unwrap_or_default(),
        })
        .collect();
    // Form iki cihazda açılıp iki kez gönderilebilir.
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO applications (form_id, guild_id, user_id, answers, channel_id)
         SELECT $1::bigint, $2::bigint, $3::bigint, $4::text[], $5::bigint
         WHERE NOT EXISTS (SELECT 1 FROM applications WHERE form_id = $1 AND user_id = $3 AND status = 'pending') RETURNING id",
    )
    .bind(form.id)
    .bind(snowflake(guild_id.get())?)
    .bind(snowflake(user.id.get())?)
    .bind(&answers)
    .bind(snowflake(channel.get())?)
    .fetch_optional(db)
    .await?;
    let Some(id) = id else {
        return Ok("⏳ Bu forma zaten bir başvurun var; sonuçlanmasını bekle.".to_owned());
    };

    let mut embed = CreateEmbed::new()
        .author(CreateEmbedAuthor::new(user.tag()).icon_url(user.face()))
        .title(format!("📝 {} — Başvuru #{id}", form.name))
        .colour(serenity::Colour::BLURPLE)
        .field("Başvuran", format!("{} (`{}`)", user.id.mention(), user.id), false)
        .timestamp(serenity::Timestamp::now());
    let total: usize = questions.iter().zip(&answers).map(|(q, a)| q.title().chars().count() + a.chars().count().min(1024)).sum();
    let limit = answer_limit(total, questions.len());
    for (question, answer) in questions.iter().zip(&answers) {
        let answer: String = answer.chars().take(limit).collect();
        embed = embed.field(question.title().chars().take(256).collect::<String>(), if answer.is_empty() { "—".to_owned() } else { answer }, false);
    }
    let buttons = review_buttons(&format!("{PREFIX}accept:{id}"), &format!("{PREFIX}deny:{id}"), false);
    // Ağ hatasında bir kez daha denenir (yazılan cevaplar kaybolmasın); aynı `nonce` ile başvuru iki kez düşmez.
    let post = CreateMessage::new()
        .embed(embed)
        .components(buttons)
        .nonce(serenity::Nonce::String(crate::rand_util::random_u64().to_string()))
        .enforce_nonce(true);
    let message = match crate::net::twice(|| channel.send_message(ctx, post.clone())).await {
        Ok(message) => {
            sqlx::query("UPDATE applications SET message_id = $2 WHERE id = $1")
                .bind(id)
                .bind(snowflake(message.id.get())?)
                .execute(db)
                .await?;
            message
        }
        Err(e) => {
            sqlx::query("DELETE FROM applications WHERE id = $1").bind(id).execute(db).await?;
            warn!(guild = %guild_id, error = %e, "Başvuru yetkili kanalına gönderilemedi");
            return Ok("❌ Başvurun iletilemedi; lütfen yetkililere haber ver.".to_owned());
        }
    };
    info!(guild = %guild_id, form = %form.name, application = id, "Başvuru alındı");
    crate::panel::inbox::changed(guild_id);
    let mut text = format!("✅ **{}** başvurun alındı! Sonuç sana DM ile bildirilecek.", form.name);
    if let Some(uploaded) = uploaded {
        tokio::spawn(forward_uploads(ctx.http.clone(), channel, message.id, format!("Başvuru #{id}"), user.id, uploaded));
    } else if let Some(first) = files.first() {
        let wait = FileWait { app: id, channel: channel.get(), message: message.id.get(), guild: guild_id.get(), pending: files.clone() };
        let mut conn = data.redis.clone();
        let saved: redis::RedisResult<()> =
            redis::cmd("SET").arg(file_key(user.id)).arg(serde_json::to_string(&wait)?).arg("EX").arg(FILE_SECS).query_async(&mut conn).await;
        let ask = CreateMessage::new().content(file_prompt(&form.name, first));
        text.push_str(if saved.is_ok() && user.direct_message(ctx, ask).await.is_ok() {
            "\n📎 Dosya sorusu için sana DM attım; dosyayı oraya gönder (30 dakika)."
        } else {
            "\n⚠️ Dosyanı DM ile isteyemedim; DM'lerin kapalı olabilir, yetkililere haber ver."
        });
    }
    Ok(text)
}

/// Form 2.0 penceresinin bileşenleri (soru sırasıyla, en fazla 5). Biletler de kullanır.
pub fn form_components(questions: &[Question]) -> Vec<serde_json::Value> {
    questions
        .iter()
        .enumerate()
        .map(|(i, question)| {
            let id = format!("q{i}");
            match question {
                Question::Text(t) => modals::label(t, modals::paragraph(&id, ANSWER_MAX)),
                Question::Choice { title, options, multi: false } => modals::label(title, modals::single_choice(&id, options)),
                Question::Choice { title, options, multi: true } => modals::label(title, modals::multi_choice(&id, options, 1)),
                Question::Confirm(t) => modals::label(t, modals::multi_choice(&id, &[CONFIRMED.to_owned()], 1)),
                Question::File(t) => modals::label(t, modals::file_upload(&id, MAX_FILES)),
            }
        })
        .collect()
}

const CONFIRMED: &str = "✅ Onaylıyorum";

/// Seçenek grubunun / menünün sıra numaralarını seçenek metnine çevirir.
fn picked(options: &[String], answer: &modals::Answer) -> Option<String> {
    let indices: Vec<&str> = match answer {
        modals::Answer::Text(t) => vec![t.as_str()],
        modals::Answer::Many(v) => v.iter().map(String::as_str).collect(),
        modals::Answer::Flag(_) => Vec::new(),
    };
    let chosen: Vec<&str> = indices.iter().filter_map(|i| i.parse::<usize>().ok()).filter_map(|i| options.get(i)).map(String::as_str).collect();
    (!chosen.is_empty()).then(|| chosen.join(", "))
}

/// Form 2.0 cevabı: bütün sorular tek pencereden gelir.
async fn submit_form(ctx: &serenity::Context, data: &Data, modal: &ModalInteraction, form_id: i64) -> anyhow::Result<()> {
    let (Some(guild_id), Some(form)) = (modal.guild_id, form_by_id(&data.db, form_id).await?) else {
        return modal_reply(ctx, modal, "Bu başvuru formu artık yok.").await;
    };
    let (answers, uploaded) = match read_form(modal, &questions_of(&form)) {
        Ok(read) => read,
        // Form güncellendiyse eski pencere uyuşmayabilir.
        Err(title) => return modal_reply(ctx, modal, &format!("❌ **{title}** cevapsız kaldı; **Başvur** butonuna tekrar bas.")).await,
    };
    // Kayıt ve kanala gönderim 3 sn'yi aşabilir; Discord'a önce "düşünüyor" denir.
    modal.defer_ephemeral(ctx).await?;
    let answers = answers.into_iter().map(Some).collect();
    let text = finalize(ctx, data, guild_id, &modal.user, &form, answers, Some(uploaded)).await?;
    modal.edit_response(ctx, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

/// Yüklenen dosyalar: (soru, dosyalar).
pub type Uploaded = Vec<(String, Vec<modals::Upload>)>;

/// Form 2.0 penceresinin cevaplarını soru sırasıyla okur. Cevapsız soru varsa başlığını döner.
pub fn read_form(modal: &ModalInteraction, questions: &[Question]) -> Result<(Vec<String>, Uploaded), String> {
    let got = modals::answers(&modal.data.raw_components);
    let mut answers = Vec::new();
    let mut uploaded = Vec::new();
    for (i, question) in questions.iter().enumerate() {
        let answer = got.get(&format!("q{i}"));
        let text = match (question, answer) {
            (Question::Text(_), Some(modals::Answer::Text(t))) => Some(t.trim().to_owned()),
            (Question::Choice { options, .. }, Some(a)) => picked(options, a),
            (Question::Confirm(_), Some(a)) => picked(&[CONFIRMED.to_owned()], a),
            (Question::File(t), Some(modals::Answer::Many(ids))) => {
                let files = modals::uploads(modal.data.resolved.as_ref(), ids);
                let names = files.iter().map(|f| f.filename.as_str()).collect::<Vec<_>>().join(", ");
                uploaded.push((t.clone(), files));
                Some(names)
            }
            _ => None,
        };
        let Some(text) = text.filter(|t| !t.is_empty()) else {
            return Err(question.title().to_owned());
        };
        answers.push(text);
    }
    Ok((answers, uploaded))
}

/// Formla yüklenen dosyaları `message`'a cevap olarak kanala iletir; büyükler bağlantı olur.
/// `header` mesajın başlığıdır ("Başvuru #3", "Bilet #0012").
pub async fn forward_uploads(http: std::sync::Arc<serenity::Http>, channel: ChannelId, message: MessageId, header: String, user: UserId, uploaded: Uploaded) {
    for (question, files) in uploaded {
        let mut attachments = Vec::new();
        let mut links = Vec::new();
        for file in files.into_iter().take(MAX_FILES) {
            if file.size <= u64::from(FILE_MAX_BYTES) {
                match tokio::time::timeout(std::time::Duration::from_secs(30), CreateAttachment::url(&http, &file.url)).await {
                    Ok(Ok(attachment)) => {
                        attachments.push(attachment);
                        continue;
                    }
                    Ok(Err(e)) => warn!(form = %header, error = %e, "Form dosyası indirilemedi"),
                    Err(_) => warn!(form = %header, "Form dosyası indirme zaman aşımı"),
                }
            }
            links.push(format!("[{}](<{}>)", file.filename.replace(['[', ']'], ""), file.url));
        }
        let mut content = format!("📎 {header} — **{question}** ({})", user.mention());
        if !links.is_empty() {
            content.push_str("\nBüyük ya da indirilemeyen dosyalar (bağlantı bir süre sonra geçersiz olur): ");
            content.push_str(&links.join(", "));
        }
        let post = CreateMessage::new()
            .content(content.chars().take(2000).collect::<String>())
            .allowed_mentions(CreateAllowedMentions::new())
            .reference_message((channel, message))
            .files(attachments);
        if let Err(e) = channel.send_message(&http, post).await {
            warn!(form = %header, error = %e, "Form dosyası kanala gönderilemedi");
        }
    }
}

fn file_prompt(form: &str, question: &str) -> String {
    format!("📎 **{form}** başvurun için: **{question}**\nDosyayı bu mesaja cevap olarak ek şeklinde gönder (en fazla 3 dosya, her biri 8 MB). Vazgeçmek için `iptal` yaz.")
}

/// Bekleyen dosya sorusu varsa üyenin DM'ini alır (`true`: mesaj işlendi, ModMail'e gitmez).
pub async fn on_dm_file(ctx: &serenity::Context, data: &Data, msg: &serenity::Message) -> bool {
    let mut conn = data.redis.clone();
    let key = file_key(msg.author.id);
    let Ok(Some(raw)) = redis::cmd("GET").arg(&key).query_async::<Option<String>>(&mut conn).await else { return false };
    let Ok(mut wait) = serde_json::from_str::<FileWait>(&raw) else { return false };
    let reply = |text: String| async move {
        let _ = msg.channel_id.say(&ctx.http, text).await;
    };
    if msg.content.trim().eq_ignore_ascii_case("iptal") && msg.attachments.is_empty() {
        let _: Result<(), _> = redis::cmd("DEL").arg(&key).query_async::<()>(&mut conn).await;
        reply("Tamam, dosya göndermeyi bıraktın. Başvurun dosyasız değerlendirilecek.".to_owned()).await;
        return true;
    }
    if msg.attachments.is_empty() {
        reply(format!("📎 Bekleyen soru: **{}** — dosyayı ek olarak gönder ya da `iptal` yaz.", wait.pending.first().map_or("", String::as_str))).await;
        return true;
    }
    let mut files = Vec::new();
    for attachment in msg.attachments.iter().take(MAX_FILES) {
        if attachment.size > FILE_MAX_BYTES {
            reply(format!("❌ `{}` 8 MB'tan büyük; daha küçük bir dosya gönder.", attachment.filename)).await;
            return true;
        }
        match CreateAttachment::url(&ctx.http, &attachment.url).await {
            Ok(file) => files.push(file),
            Err(e) => {
                warn!(error = %e, "Başvuru dosyası indirilemedi");
                reply("❌ Dosya alınamadı; tekrar dene.".to_owned()).await;
                return true;
            }
        }
    }
    let question = wait.pending.remove(0);
    let channel = ChannelId::new(wait.channel);
    let post = CreateMessage::new()
        .content(format!("📎 Başvuru #{} — **{question}** ({})", wait.app, msg.author.id.mention()))
        .allowed_mentions(CreateAllowedMentions::new())
        .reference_message((channel, MessageId::new(wait.message)))
        .files(files);
    if let Err(e) = channel.send_message(&ctx.http, post).await {
        warn!(guild = wait.guild, error = %e, "Başvuru dosyası yetkili kanalına gönderilemedi");
        reply("❌ Dosya yetkililere iletilemedi; tekrar dene ya da yetkililere haber ver.".to_owned()).await;
        wait.pending.insert(0, question);
        return true;
    }
    match wait.pending.first() {
        Some(next) => {
            let form = ctx.cache.guild(GuildId::new(wait.guild)).map_or_else(|| "Başvuru".to_owned(), |g| g.name.clone());
            reply(format!("✅ Alındı.\n{}", file_prompt(&form, next))).await;
            if let Ok(json) = serde_json::to_string(&wait) {
                let _: Result<(), _> = redis::cmd("SET").arg(&key).arg(json).arg("EX").arg(FILE_SECS).query_async::<()>(&mut conn).await;
            }
        }
        None => {
            let _: Result<(), _> = redis::cmd("DEL").arg(&key).query_async::<()>(&mut conn).await;
            reply("✅ Dosyaların yetkililere iletildi. Sonuç sana DM ile bildirilecek.".to_owned()).await;
        }
    }
    true
}

pub fn review_buttons(accept_id: &str, deny_id: &str, disabled: bool) -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![
        CreateButton::new(accept_id).label("Kabul").emoji('✅').style(ButtonStyle::Success).disabled(disabled),
        CreateButton::new(deny_id).label("Ret").emoji('❌').style(ButtonStyle::Danger).disabled(disabled),
    ])]
}

/// Başvuru değerlendirme izinleri (biri yeter).
pub const REVIEWERS: Permissions = Permissions::MANAGE_ROLES.union(Permissions::MANAGE_GUILD).union(Permissions::ADMINISTRATOR);

pub fn is_reviewer(interaction: &ComponentInteraction) -> bool {
    interaction.member.as_ref().and_then(|m| m.permissions).is_some_and(|p| p.intersects(REVIEWERS))
}

#[derive(sqlx::FromRow)]
struct AppRow {
    form_id: i64,
    guild_id: i64,
    user_id: i64,
    channel_id: Option<i64>,
    message_id: Option<i64>,
}

/// Kabul butonu (ret, sebep formundan gelir).
async fn review(
    ctx: &serenity::Context,
    db: &PgPool,
    interaction: &ComponentInteraction,
    app_id: i64,
    accept: bool,
    reason: Option<String>,
) -> anyhow::Result<()> {
    if !is_reviewer(interaction) {
        return ephemeral(ctx, interaction, "Başvuruları sadece yetkililer (Rolleri Yönet izni) değerlendirebilir.").await;
    }
    interaction.defer_ephemeral(ctx).await?;
    let text = decide(ctx, db, app_id, accept, reason, interaction.user.id).await?;
    interaction
        .edit_response(ctx, serenity::EditInteractionResponse::new().content(text))
        .await?;
    Ok(())
}

async fn review_from_modal(ctx: &serenity::Context, db: &PgPool, modal: &ModalInteraction, app_id: i64, reason: Option<String>) -> anyhow::Result<()> {
    modal.defer_ephemeral(ctx).await?;
    let text = decide(ctx, db, app_id, false, reason, modal.user.id).await?;
    modal.edit_response(ctx, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

/// Başvuruyu sonuçlandırır (aynı başvuru iki kez sonuçlanamaz).
pub async fn decide(cx: impl CacheHttp + Copy, db: &PgPool, app_id: i64, accept: bool, reason: Option<String>, reviewer: UserId) -> anyhow::Result<String> {
    let status = if accept { "accepted" } else { "denied" };
    let row: Option<AppRow> = sqlx::query_as(
        "UPDATE applications SET status = $2, reviewer_id = $3, reason = $4
         WHERE id = $1 AND status = 'pending'
         RETURNING form_id, guild_id, user_id, channel_id, message_id",
    )
    .bind(app_id)
    .bind(status)
    .bind(snowflake(reviewer.get())?)
    .bind(reason.as_deref())
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return Ok("Bu başvuru zaten sonuçlandırılmış.".to_owned());
    };
    let form = form_by_id(db, row.form_id).await?;
    let form_name = form.as_ref().map_or_else(|| "Başvuru".to_owned(), |f| f.name.clone());
    let (Some(guild), Some(user)) = (to_id(Some(row.guild_id)), to_id(Some(row.user_id))) else {
        return Ok("Başvuru kaydı bozuk.".to_owned());
    };
    let (guild_id, user_id) = (GuildId::new(guild), UserId::new(user));
    crate::panel::inbox::changed(guild_id);

    let mut notes = Vec::new();
    if accept {
        if let Some(role) = form.as_ref().and_then(Form::role) {
            // Sonuç panelde de gösterildiği için etiket değil ad yazılır.
            let name = cx.cache().and_then(|c| c.guild(guild_id)?.roles.get(&role).map(|r| r.name.clone())).unwrap_or_default();
            match cx.http().add_member_role(guild_id, user_id, role, Some("Başvuru kabul edildi")).await {
                Ok(()) => notes.push(format!("Rol verildi: {name}.")),
                // Geçici hata: karar geri alınır, yetkili yeniden deneyebilir.
                Err(e) if !crate::net::refused(&e) => {
                    warn!(guild = %guild_id, error = %e, "Başvuru rolü verilemedi; başvuru beklemede kaldı");
                    sqlx::query("UPDATE applications SET status = 'pending', reviewer_id = NULL, reason = NULL WHERE id = $1").bind(app_id).execute(db).await?;
                    crate::panel::inbox::changed(guild_id);
                    return Ok("❌ Discord'a şu an ulaşılamıyor; başvuru beklemede kaldı, biraz sonra tekrar dene.".to_owned());
                }
                Err(e) => {
                    warn!(error = %e, "Başvuru rolü verilemedi");
                    notes.push("⚠️ Rol verilemedi (üye ayrılmış veya botun rolü düşük olabilir).".to_owned());
                }
            }
        }
    }

    // Yetkili mesajını güncelle: sonuç alanı + butonlar kapalı.
    if let (Some(channel), Some(message)) = (to_id(row.channel_id), to_id(row.message_id)) {
        let (channel, message) = (ChannelId::new(channel), MessageId::new(message));
        if let Ok(original) = channel.message(cx, message).await {
            let mut embed = original.embeds.first().cloned().map(CreateEmbed::from).unwrap_or_default();
            let verdict = if accept { "✅ Kabul edildi" } else { "❌ Reddedildi" };
            let mut value = format!("{verdict} — {}", reviewer.mention());
            if let Some(reason) = &reason {
                value.push_str(&format!("\n> {reason}"));
            }
            embed = embed
                .field("Sonuç", value, false)
                .colour(if accept { serenity::Colour::from_rgb(87, 242, 135) } else { serenity::Colour::from_rgb(237, 66, 69) });
            let buttons = review_buttons(&format!("{PREFIX}accept:{app_id}"), &format!("{PREFIX}deny:{app_id}"), true);
            if let Err(e) = channel.edit_message(cx, message, EditMessage::new().embed(embed).components(buttons)).await {
                debug!(error = %e, "Başvuru mesajı güncellenemedi");
            }
        }
    }

    let guild_name = cx.cache().and_then(|c| c.guild(guild_id).map(|g| g.name.clone())).unwrap_or_else(|| "sunucu".to_owned());
    let mut dm = if accept {
        format!("🎉 **{guild_name}** sunucusundaki **{form_name}** başvurun **kabul edildi**!")
    } else {
        format!("📭 **{guild_name}** sunucusundaki **{form_name}** başvurun reddedildi.")
    };
    if let Some(reason) = &reason {
        dm.push_str(&format!("\n> {reason}"));
    }
    let delivered = match user_id.to_user(cx).await {
        Ok(user) => user.direct_message(cx, CreateMessage::new().content(dm)).await.is_ok(),
        Err(_) => false,
    };
    if !delivered {
        notes.push("Başvurana DM gönderilemedi.".to_owned());
    }
    info!(guild = %guild_id, application = app_id, accept, "Başvuru sonuçlandı");
    let verdict = if accept { "kabul edildi" } else { "reddedildi" };
    Ok(format!("✅ Başvuru #{app_id} {verdict}. {}", notes.join(" ")).trim_end().to_owned())
}

async fn ephemeral(ctx: &serenity::Context, interaction: &ComponentInteraction, text: &str) -> anyhow::Result<()> {
    interaction
        .create_response(
            ctx,
            CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content(text).ephemeral(true)),
        )
        .await?;
    Ok(())
}

/// Gerçek PostgreSQL (sahte sunucu ID'si 1). Elle: `cargo test live_forms_sql -- --ignored --nocapture`
#[cfg(test)]
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "gerçek PostgreSQL gerektirir"]
    async fn live_forms_sql() -> anyhow::Result<()> {
        let _ = dotenvy::dotenv();
        let config = crate::config::DatabaseConfig { url: std::env::var("DATABASE_URL")?, max_connections: 2 };
        let db = crate::db::connect(&config).await?;
        let guild = GuildId::new(1);
        let user = UserId::new(5);
        sqlx::query("DELETE FROM application_forms WHERE guild_id = 1").execute(&db).await?;
        sqlx::query("DELETE FROM ban_appeals WHERE guild_id = 1").execute(&db).await?;

        let questions = vec!["Yaşın kaç?".to_owned(), "Neden yetkili olmak istiyorsun?".to_owned()];
        create_form(&db, guild, "Yetkili Başvurusu", &questions, ChannelId::new(9), Some(RoleId::new(8))).await?;
        create_form(&db, guild, "yetkili başvurusu", &questions[..1], ChannelId::new(9), None).await?;
        let form = find_form(&db, guild, "YETKİLİ Başvurusu").await?;
        // PostgreSQL lower() Türkçe İ'yi i'ye çevirmeyebilir; asıl yazımla da bulunmalı.
        let form = match form {
            Some(f) => f,
            None => find_form(&db, guild, "Yetkili Başvurusu").await?.ok_or_else(|| anyhow::anyhow!("form bulunamadı"))?,
        };
        assert_eq!(form.questions.len(), 1, "aynı adla ekleme güncellemeli");
        assert_eq!(forms(&db, guild).await?.len(), 1);

        let id: i64 = sqlx::query_scalar(
            "INSERT INTO applications (form_id, guild_id, user_id, answers) VALUES ($1, 1, 5, $2) RETURNING id",
        )
        .bind(form.id)
        .bind(vec!["18".to_owned()])
        .fetch_one(&db)
        .await?;
        let answers: Vec<String> = sqlx::query_scalar("SELECT answers FROM applications WHERE id = $1").bind(id).fetch_one(&db).await?;
        assert_eq!(answers, vec!["18".to_owned()]);

        assert!(crate::appeals::blocked(&db, guild, user).await?.is_none());
        sqlx::query("INSERT INTO ban_appeals (guild_id, user_id, content) VALUES (1, 5, 'x')").execute(&db).await?;
        assert!(crate::appeals::blocked(&db, guild, user).await?.is_some(), "bekleyen itiraz engellemeli");
        sqlx::query("UPDATE ban_appeals SET status = 'denied' WHERE guild_id = 1").execute(&db).await?;
        assert!(crate::appeals::blocked(&db, guild, user).await?.is_some(), "yeni ret 7 gün engellemeli");
        sqlx::query("UPDATE ban_appeals SET created_at = now() - interval '8 days' WHERE guild_id = 1").execute(&db).await?;
        assert!(crate::appeals::blocked(&db, guild, user).await?.is_none());

        // Discord'a ulaşılamazsa karar beklemede kalır; Discord reddederse sonuçlanır.
        sqlx::query("UPDATE application_forms SET role_id = 8 WHERE id = $1").bind(form.id).execute(&db).await?;
        let appeal: i64 = sqlx::query_scalar("INSERT INTO ban_appeals (guild_id, user_id, content) VALUES (1, 5, 'x') RETURNING id").fetch_one(&db).await?;
        let cache = std::sync::Arc::new(serenity::Cache::new());
        for (answer, expected) in [(None, "pending"), (Some("403 Forbidden"), "accepted")] {
            let http = crate::net::tests::fake_discord(answer).await?;
            decide((&cache, &http), &db, id, true, None, user).await?;
            crate::appeals::decide((&cache, &http), &db, appeal, true, None, user).await?;
            let application: String = sqlx::query_scalar("SELECT status FROM applications WHERE id = $1").bind(id).fetch_one(&db).await?;
            let appeal: String = sqlx::query_scalar("SELECT status FROM ban_appeals WHERE id = $1").bind(appeal).fetch_one(&db).await?;
            assert_eq!((application.as_str(), appeal.as_str()), (expected, expected));
        }

        assert!(delete_form(&db, guild, "Yetkili Başvurusu").await?);
        sqlx::query("DELETE FROM ban_appeals WHERE guild_id = 1").execute(&db).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_answers_fit_in_the_review_message() {
        // Beş uzun cevap kısaltılmaz; on soruluk dolu form sınırın altına iner.
        assert_eq!(answer_limit(5 * (1000 + 45), 5), 1024);
        assert_eq!(answer_limit(10 * (1000 + 45), 10), 420);
    }

    #[test]
    fn parses_custom_ids() {
        assert_eq!(parse("app:open:12"), Some(("open", 12)));
        assert_eq!(parse("app:accept:7"), Some(("accept", 7)));
        assert_eq!(parse("app:open:x"), None);
        assert_eq!(parse("gw:12"), None);
        assert_eq!(parse("app:pick3:12"), Some(("pick3", 12)));
    }

    #[test]
    fn parses_and_validates_question_types() {
        assert_eq!(Question::parse("Kaç yaşındasın?"), Question::Text("Kaç yaşındasın?".to_owned()));
        assert_eq!(
            Question::parse("[seç] Saat dilimin | TR | EU"),
            Question::Choice { title: "Saat dilimin".to_owned(), options: vec!["TR".to_owned(), "EU".to_owned()], multi: false }
        );
        assert!(matches!(Question::parse("[Multi] Diller | a | b"), Question::Choice { multi: true, .. }));
        assert_eq!(Question::parse("[onay] Kuralları okudum"), Question::Confirm("Kuralları okudum".to_owned()));
        assert_eq!(Question::parse("[dosya] Özgeçmiş"), Question::File("Özgeçmiş".to_owned()));
        assert_eq!(Question::parse("[bilinmez] x"), Question::Text("[bilinmez] x".to_owned()));

        let q = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(validate_questions(&q(&["Yaş?", "[seç] Bölge | A | B", "[onay] Kurallar", "[dosya] CV"])), Ok(()));
        assert_eq!(validate_questions(&q(&["[seç] Tek | A"])), Err("secenek"));
        assert_eq!(validate_questions(&q(&["[dosya] "])), Err("bos"));
        assert_eq!(validate_questions(&q(&["a", "b", "c", "d", "e", "f"])), Err("limit"));
        assert_eq!(validate_questions(&q(&["[onay] 1", "[onay] 2", "[onay] 3", "[onay] 4", "[onay] 5"])), Err("limit"));
        assert_eq!(validate_questions(&q(&[&"x".repeat(46)])), Err("soru_metin"));
    }
}
