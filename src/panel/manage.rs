//! Daha önce yalnızca komutla yönetilen özelliklerin panel sayfaları: etiketler, ekonomi (mağaza),
//! sayaç kanalları, geçici odalar, anket, çekiliş, başvuru formları; ayrıca ModMail ve yıkım koruması.

use std::fmt::Write as _;
use std::time::Duration;

use poise::serenity_prelude::{ChannelId, ChannelType, CreateAllowedMentions, CreateMessage, CreatePoll, CreatePollAnswer, GuildId, RoleId};
use tracing::warn;

use super::plugins::{checkbox, checklist, field, form_preview, message_editor, section, Input, Options, Preview, Tabs};
use crate::antinuke::{self, AntiNukeSettings, Punishment};
use crate::guild_config::Setting;
use crate::modmail::{self, ModmailSettings};
use crate::statchannels::{self, StatKind};
use crate::web::{escape, WebState};
use crate::{applications, economy, giveaway, tags};

fn text_input(name: &str, value: &str, placeholder: &str, max: usize) -> String {
    format!(
        "<input type=\"text\" class=\"wide\" name=\"{name}\" value=\"{}\" maxlength=\"{max}\" placeholder=\"{}\">",
        escape(value),
        escape(placeholder)
    )
}

fn big_textarea(name: &str, value: &str, max: usize, rows: u8, placeholder: &str) -> String {
    format!("<textarea name=\"{name}\" rows=\"{rows}\" maxlength=\"{max}\" placeholder=\"{}\">{}</textarea>", escape(placeholder), escape(value))
}

fn number_input(name: &str, value: u32, min: u32, max: u32) -> String {
    format!("<input type=\"number\" name=\"{name}\" value=\"{value}\" min=\"{min}\" max=\"{max}\">")
}

fn preview(text: &str, max: usize) -> String {
    let flat = text.replace('\n', " ");
    if flat.chars().count() <= max { flat } else { flat.chars().take(max).collect::<String>() + "…" }
}

fn channel_opt(options: &Options, name: &str, selected: Option<u64>, none: &str) -> String {
    Options::select(name, &options.channels, "# ", selected, none)
}

fn failed(guild_id: GuildId, what: &'static str) -> impl Fn(anyhow::Error) -> &'static str {
    move |e| {
        warn!(guild = %guild_id, error = ?e, "Panel: {what} kaydedilemedi");
        "hata"
    }
}

/// Formdaki zorunlu kısa metin.
fn required(input: &Input<'_>, key: &str, max: usize) -> Result<String, &'static str> {
    let raw = input.raw(key);
    if raw.is_empty() {
        return Err("bos");
    }
    if raw.chars().count() > max {
        return Err("metin");
    }
    Ok(raw.to_owned())
}

/// Her satırı bir öğe olan liste (boş satırlar atılır).
fn lines(raw: &str, max_items: usize, max_len: usize) -> Result<Vec<String>, &'static str> {
    let items: Vec<String> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
    if items.len() > max_items {
        return Err("limit");
    }
    if items.iter().any(|item| item.chars().count() > max_len) {
        return Err("metin");
    }
    Ok(items)
}

/// Sunucunun ses kanalları (önbellekten; kilit hemen bırakılır).
fn voice_channels(state: &WebState, guild_id: GuildId) -> Vec<(u64, String)> {
    let mut found: Vec<(bool, u16, u64, String)> = state
        .cache
        .guild(guild_id)
        .map(|g| g.channels.values().filter(|c| c.kind == ChannelType::Voice).map(|c| (crate::backup::is_hidden(c), c.position, c.id.get(), crate::backup::shown_name(c))).collect())
        .unwrap_or_default();
    found.sort();
    found.into_iter().map(|(_, _, id, name)| (id, name)).collect()
}

// ---------------------------------------------------------------- Etiketler

const TAG_MAX: usize = 1500;

pub async fn tag_fields(state: &WebState, guild_id: GuildId) -> anyhow::Result<(String, bool)> {
    let all = state.tags.all(&state.db, guild_id).await?;
    let mut list = String::new();
    if all.is_empty() {
        list.push_str("<p class=\"note\">Henüz etiket yok.</p>");
    } else {
        list.push_str("<table><tr><th>Ad</th><th>İçerik</th><th>Sil</th></tr>");
        for (name, content) in all.iter() {
            let _ = write!(
                list,
                "<tr><td><code>{prefix}{}</code></td><td>{}</td><td><input type=\"checkbox\" name=\"tag_del\" value=\"{}\"></td></tr>",
                escape(name),
                escape(&preview(content, 90)),
                escape(name),
                prefix = tags::PREFIX
            );
        }
        list.push_str("</table>");
    }
    let out = section("Etiketler", list)
        + &section(
            "Yeni etiket",
            field("Ad", &text_input("tag_name", "", "kurallar", tags::MAX_NAME), "Boş bırakırsan yeni etiket eklenmez. Aynı ad varsa içeriği değişir.")
                + &field("İçerik", &message_editor("tag_content", None, "Sohbete !kurallar yazınca gönderilecek metin", TAG_MAX, &[]), "Etiketler kimseyi etiketlemez."),
        );
    Ok((out, !all.is_empty()))
}

pub async fn tag_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "etiket");
    let all = state.tags.all(&state.db, guild_id).await.map_err(&failed)?;
    let removed: Vec<&str> = input.all("tag_del");
    if removed.iter().any(|name| !all.contains_key(*name)) {
        return Err("hata");
    }
    let addition = if input.raw("tag_name").is_empty() {
        None
    } else {
        let name = tags::normalize_name(input.raw("tag_name")).map_err(|_| "ad")?;
        let content = required(input, "tag_content", TAG_MAX)?;
        let remaining = all.keys().filter(|k| !removed.contains(&k.as_str())).count();
        if !all.contains_key(&name) && remaining >= tags::MAX_TAGS {
            return Err("limit");
        }
        Some((name, content))
    };
    for name in removed {
        state.tags.remove(&state.db, guild_id, name).await.map_err(&failed)?;
    }
    if let Some((name, content)) = addition {
        let author = state.cache.current_user().id;
        state.tags.set(&state.db, guild_id, &name, &content, author).await.map_err(&failed)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Ekonomi

const ITEM_NAME_MAX: usize = 50;
const ITEM_DESC_MAX: usize = 200;
const ITEM_PRICE_MAX: u32 = 1_000_000_000;
const ITEM_MSG_MAX: usize = 500;
/// Para ikonu: 96 KB dosya ≈ 130 KB base64 (form sınırı 256 KB).
const ICON_MAX_DATA: usize = 140_000;

fn effect_select() -> String {
    let mut out = String::from("<select name=\"item_effect\"><option value=\"\">— Yok —</option>");
    for effect in economy::items::Effect::ALL {
        let _ = write!(out, "<option value=\"{}\">{}</option>", effect.key(), effect.label());
    }
    out.push_str("</select>");
    out
}

fn item_kind(item: &economy::ShopItem) -> String {
    let mut parts = vec![if item.usable { "kullanılabilir" } else if item.role_id.is_some() { "rol" } else { "sabit" }.to_owned()];
    if item.usable && !item.used_up() {
        parts.push("kalıcı".to_owned());
    }
    if item.auto_use {
        parts.push("alınca kullanılır".to_owned());
    }
    if let Some(effect) = item.effect.as_deref().and_then(economy::items::Effect::from_key) {
        parts.push(effect.label().to_owned());
    }
    parts.push(item.stock.map_or_else(|| "stok ∞".to_owned(), |n| format!("stok {n}")));
    if let Some(max) = item.max_per_user {
        parts.push(format!("kişi başı {max}"));
    }
    parts.join(" · ")
}

/// Rol → miktar listesi: tablo (silme kutulu) + yeni satır.
fn role_amounts(title: &str, key: &str, current: &[economy::perks::RoleAmount], roles: &[(u64, String)], note: &str, label: &str) -> String {
    let mut out = String::new();
    if current.is_empty() {
        out.push_str("<p class=\"note\">Henüz yok.</p>");
    } else {
        let _ = write!(out, "<table><tr><th>Rol</th><th>{}</th><th>Sil</th></tr>", escape(label));
        for rule in current {
            let name = roles.iter().find(|(id, _)| *id == rule.role).map_or_else(|| "(silinmiş rol)".to_owned(), |(_, n)| format!("@ {n}"));
            let _ = write!(out, "<tr><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"{key}_del\" value=\"{}\"></td></tr>", escape(&name), rule.amount, rule.role);
        }
        out.push_str("</table>");
    }
    section(
        title,
        out + &field("Yeni rol", &Options::select(&format!("{key}_role"), roles, "@ ", None, "— Ekleme —"), note)
            + &field(label, &number_input(&format!("{key}_amount"), 1000, 1, 1_000_000_000), ""),
    )
}

/// Var olan listeden silinenleri çıkarır, yeni satırı ekler (aynı rol güncellenir).
fn parse_role_amounts(input: &Input<'_>, key: &str, current: &[economy::perks::RoleAmount], roles: &[(u64, String)]) -> Result<Vec<economy::perks::RoleAmount>, &'static str> {
    let removed: Vec<u64> = input.all(&format!("{key}_del")).into_iter().filter_map(|raw| raw.parse().ok()).collect();
    let mut out: Vec<economy::perks::RoleAmount> = current.iter().filter(|r| !removed.contains(&r.role)).cloned().collect();
    if let Some(role) = input.id(&format!("{key}_role"), roles, "rol")? {
        let amount = i64::from(input.number(&format!("{key}_amount"), 1, 1_000_000_000)?);
        out.retain(|r| r.role != role);
        out.push(economy::perks::RoleAmount { role, amount });
    }
    if out.len() > economy::perks::MAX_ROLE_RULES {
        return Err("limit");
    }
    Ok(out)
}

/// Panelden eklenen ürün (doğrulanmış).
struct ItemDraft {
    name: String,
    price: i64,
    role: Option<RoleId>,
    description: Option<String>,
    usable: bool,
    consume: bool,
    auto_use: bool,
    stock: Option<i32>,
    max_per_user: Option<i32>,
    buy_message: Option<String>,
    use_message: Option<String>,
    effect: Option<economy::items::Effect>,
    effect_value: i64,
    effect_hours: i32,
    recipe: Vec<(i64, i32)>,
}

/// "data:image/png;base64,…" → Discord emojisi oluşturur, `<:para:id>` döner.
async fn currency_emoji(state: &WebState, guild_id: GuildId, data: &str) -> Result<String, &'static str> {
    let ok_type = ["data:image/png;base64,", "data:image/jpeg;base64,", "data:image/gif;base64,", "data:image/webp;base64,"].iter().any(|p| data.starts_with(p));
    if !ok_type || data.len() > ICON_MAX_DATA {
        return Err("ikon");
    }
    let emoji = guild_id.create_emoji(&state.http, "para", data).await.map_err(|e| {
        warn!(guild = %guild_id, error = %e, "Panel: para ikonu emojisi oluşturulamadı");
        "ikon"
    })?;
    Ok(format!("<{}:{}:{}>", if emoji.animated { "a" } else { "" }, emoji.name, emoji.id))
}

/// Boş = yok; değilse aralıkta tam sayı.
fn optional_count(input: &Input<'_>, key: &str, min: i32, max: i32) -> Result<Option<i32>, &'static str> {
    let raw = input.raw(key).trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let n: i32 = raw.parse().map_err(|_| "sayi")?;
    (min..=max).contains(&n).then_some(Some(n)).ok_or("sayi")
}

pub async fn economy_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let items = economy::shop(&state.db, guild_id).await?;
    let richest = economy::leaderboard(&state.db, guild_id, 10).await?;
    let current = economy::load_settings(&state.settings, &state.db, guild_id).await?;
    let recipes = economy::items::recipes_text(&state.db, guild_id).await?;
    let mut tabs = Tabs::default();
    tabs.add("Ayarlar", &section(
        "Para birimi ve banka faizi",
        field(
            "Para biriminin adı ya da simgesi",
            &text_input("eco_currency", &current.currency, "🪙", economy::MAX_CURRENCY),
            "Örn. <code>₺</code>, <code>altın</code> ya da sunucu emojisi <code>&lt;:para:123&gt;</code>. Boşsa 🪙.",
        ) + &field(
            "Ya da para ikonu yükle",
            "<input type=\"file\" accept=\"image/png,image/jpeg,image/gif,image/webp\" data-into=\"eco_icon_data\" data-max=\"98304\"><input type=\"hidden\" name=\"eco_icon_data\">",
            "En fazla 96 KB. Sunucuya <code>:para:</code> emojisi olarak eklenir ve para birimi o olur (botun 'İfadeleri Yönet' izni gerekir).",
        ) + &field(
            "Günlük banka faizi (binde)",
            &number_input("eco_interest", current.interest_permille, 0, economy::MAX_INTEREST_PERMILLE),
            "Her gün (Türkiye saatiyle) bankadaki paraya eklenir. 10 = %1, 0 = kapalı. Cüzdandaki para faiz almaz.",
        ) + &field(
            "Bir üyeye günde en fazla faiz",
            &number_input("eco_cap", if current.interest_cap == 0 { 500 } else { current.interest_cap }, 1, economy::MAX_INTEREST_CAP),
            "Zenginin daha da zenginleşmesini sınırlar.",
        ),
    ));
    tabs.add("Ayarlar", &section(
        "Oyunlar",
        field(
            "En yüksek bahis",
            &number_input("eco_max_bet", u32::try_from(current.bet_limit()).unwrap_or(u32::MAX), 10, 1_000_000),
            "Yazı-tura, slot ve blackjack için.",
        ) + "<h4>Oyun kanalları (boşsa her yerde oynanır)</h4>"
            + &checklist("eco_game_ch", &options.channels, "# ", &current.game_channels),
    ));
    tabs.add("Ayarlar", &section(
        "Piyango, sandık ve prestij",
        field("Piyango bilet fiyatı", &number_input("eco_lottery", u32::try_from(current.lottery_ticket).unwrap_or(0), 0, 1_000_000), "0 = kapalı. Üyeler <code>/ekonomi piyango</code> ile bilet alır; saatte bir çekilir, bütün para kazanana gider.")
            + &field("Piyango duyuru kanalı", &channel_opt(options, "eco_lottery_ch", current.lottery_channel, "— Duyurma —"), "")
            + &field("Sohbet sandığı ortalama içeriği", &number_input("eco_crate", u32::try_from(current.crate_reward).unwrap_or(0), 0, 1_000_000), "0 = kapalı. Seçilen kanallarda 25-50 mesajda bir (en az 10 dakika arayla) sandık düşer; ilk basan kapar.")
            + "<h4>Sandık kanalları</h4>"
            + &checklist("eco_crate_ch", &options.channels, "# ", &current.crate_channels)
            + &field("Prestij için gereken servet", &number_input("eco_prestige", u32::try_from(current.prestige_cost()).unwrap_or(u32::MAX), 10_000, 1_000_000_000), "<code>/ekonomi prestij</code>: cüzdan + banka sıfırlanır, her seviye kazançlara %10 ekler."),
    ));
    tabs.add("Ayarlar", &section(
        "Kazanç artışları",
        field(
            "Artışlar (her satıra bir tane)",
            &big_textarea("eco_boosts", &economy::perks::boosts_text(&current.boosts), 400, 4, "cmt,paz 0-24 100\nher 20-22 50"),
            "Biçim: <code>günler saat-aralığı yüzde</code>. Günler: <code>pzt,sal,çar,per,cum,cmt,paz</code> ya da <code>her</code>. \
             Örn. <code>cmt,paz 0-24 100</code> = hafta sonu çift kazanç. Günlük, çalış, suç ve dilen kazancına eklenir; çakışırsa en yükseği geçer. \
             Sona <code>kayıp</code> yazılırsa kayba uygulanır: kaybedilen bahsin / cezanın o yüzdesi geri verilir (ör. <code>her 20-22 50 kayıp</code>).",
        ),
    ));
    tabs.add("Roller", &role_amounts(
        "Haftalık maaş",
        "salary",
        &current.salaries,
        &options.all_roles,
        "Her pazartesi (Türkiye saati) bu roldeki üyelerin cüzdanına eklenir. Birden çok maaşlı rolü olan hepsini alır.",
        "Miktar",
    ));
    tabs.add("Roller", &role_amounts(
        "Servete göre roller",
        "wealth",
        &current.wealth_roles,
        &options.roles,
        "Cüzdan + banka toplamı eşiği geçen üyeye rol verilir, altına düşünce alınır (saatte bir eşitlenir).",
        "En az servet",
    ));
    tabs.add("Ayarlar", &section(
        "Ekonomiyi sıfırla",
        checkbox("eco_reset", false, "Bütün üyelerin cüzdanını, bankasını ve envanterini sıfırla")
            + &field("Onay", &text_input("eco_reset_confirm", "", "SIFIRLA", 10), "Geri alınamaz. Kutuyu işaretleyip buraya <code>SIFIRLA</code> yaz. Mağaza ürünleri kalır."),
    ));

    let mut list = String::new();
    if items.is_empty() {
        list.push_str("<p class=\"note\">Mağazada ürün yok.</p>");
    } else {
        list.push_str("<table><tr><th>Ürün</th><th>Fiyat</th><th>Verdiği rol</th><th>Tür / stok</th><th>Sil</th></tr>");
        for item in &items {
            let role = item
                .role()
                .map(|id| options.all_roles.iter().find(|(known, _)| *known == id.get()).map_or_else(|| "(silinmiş rol)".to_owned(), |(_, name)| format!("@ {name}")))
                .unwrap_or_else(|| "—".to_owned());
            let _ = write!(
                list,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td><input type=\"checkbox\" name=\"item_del\" value=\"{}\"></td></tr>",
                escape(&item.name),
                escape(&economy::cash(guild_id, item.price)),
                escape(&role),
                escape(&recipes.get(&item.id).map_or_else(|| item_kind(item), |r| format!("{} · üretim: {r}", item_kind(item)))),
                item.id
            );
        }
        list.push_str("</table>");
    }
    tabs.add("Mağaza", &section("Mağaza", list));
    tabs.add("Mağaza", &section(
        "Yeni ürün",
        field("Ad", &text_input("item_name", "", "VIP rolü", ITEM_NAME_MAX), "Boş bırakırsan yeni ürün eklenmez.")
            + &field("Fiyat", &number_input("item_price", 1000, 1, ITEM_PRICE_MAX), "")
            + &field("Satın alana verilecek rol", &options.role_select("item_role", None), "Yetki içeren roller satılamaz.")
            + &field("Açıklama", &text_input("item_desc", "", "İsteğe bağlı", ITEM_DESC_MAX), "")
            + &checkbox("item_usable", false, "Kullanılabilir ürün (envantere girer, /ekonomi kullan ile kullanılır; rol varsa kullanınca verilir)")
            + &checkbox("item_keep", false, "Kullanınca yok olmasın (para kesesi ve ganimet kutusu her zaman tükenir)")
            + &checkbox("item_auto", false, "Alınca hemen kullanılsın")
            + &field("Stok", &text_input("item_stock", "", "Boş = sınırsız", 9), "Satılacak toplam adet.")
            + &field("Kişi başı en fazla", &text_input("item_max", "", "Boş = sınırsız", 6), "Bir üyenin envanterinde tutabileceği adet.")
            + &field(
                "Satın alma mesajı",
                &message_editor("item_buy_msg", None, "{kullanıcı} {adet} tane {ürün} aldı!", ITEM_MSG_MAX, &["{kullanıcı}", "{ürün}", "{adet}"]),
                "Boşsa yalnız standart onay gösterilir.",
            )
            + &field("Etki", &effect_select(), "Kullanılınca ne olsun. Etkili ürün kendiliğinden kullanılabilir olur.")
            + &field("Etki değeri", &number_input("item_effect_value", 50, 0, 100_000_000), "XP iksiri: ek yüzde (en fazla 300). Ganimet kutusu: ortalama para. Para kesesi: verilen para.")
            + &field("Etki süresi (saat)", &number_input("item_effect_hours", 1, 1, 168), "XP iksiri ve asma kilit için.")
            + &field("Üretim tarifi", &text_input("item_recipe", "", "Odun×3, Çivi×2", 200), "Doluysa üyeler <code>/ekonomi üret</code> ile bu malzemeleri harcayıp ürünü üretebilir. Malzemeler mağazadaki ürünler olmalı.")
            + &field(
                "Kullanma mesajı",
                &message_editor("item_use_msg", None, "{kullanıcı} {ürün} kullandı! ✨", ITEM_MSG_MAX, &["{kullanıcı}", "{ürün}"]),
                "Kullanılabilir ürünlerde kanala gönderilir.",
            ),
    ));

    let mut board = String::new();
    if richest.is_empty() {
        board.push_str("<p class=\"note\">Henüz kimse para kazanmadı. Üyeler <code>/ekonomi günlük</code> ve <code>/ekonomi çalış</code> ile başlar.</p>");
    } else {
        // Adlar önbellekten; kilit hemen bırakılır.
        let names: Vec<String> = {
            let guild = state.cache.guild(guild_id);
            richest
                .iter()
                .map(|(user, _)| guild.as_ref().and_then(|g| g.members.get(user)).map_or_else(|| format!("Kullanıcı {user}"), |m| m.display_name().to_owned()))
                .collect()
        };
        board.push_str("<table><tr><th>#</th><th>Üye</th><th>Toplam</th></tr>");
        for (i, ((_, total), name)) in richest.iter().zip(names).enumerate() {
            let _ = write!(board, "<tr><td>{}</td><td>{}</td><td>{}</td></tr>", i + 1, escape(&name), escape(&economy::cash(guild_id, *total)));
        }
        board.push_str("</table>");
    }
    tabs.add("Sıralama", &section(
        "En zenginler",
        board + "<p class=\"note\">Üyelere para vermek, almak ya da hesabı sıfırlamak için: <code>/ekonomi-yönet</code>. Oyunlar: <code>/ekonomi yazı-tura · slot · blackjack</code>.</p>",
    ));
    Ok((tabs.render(), !items.is_empty() || !richest.is_empty()))
}

pub async fn economy_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "mağaza");
    let currency = input.raw("eco_currency").trim().to_owned();
    if currency.chars().count() > economy::MAX_CURRENCY || currency.contains('@') {
        return Err("metin");
    }
    let previous = economy::load_settings(&state.settings, &state.db, guild_id).await.map_err(&failed)?;
    let boosts = economy::perks::parse_boosts(input.raw("eco_boosts")).map_err(|_| "artis")?;
    let mut settings = economy::EconomySettings {
        lottery_ticket: i64::from(input.number("eco_lottery", 0, 1_000_000)?),
        lottery_channel: input.channel("eco_lottery_ch")?.map(ChannelId::get),
        crate_reward: i64::from(input.number("eco_crate", 0, 1_000_000)?),
        crate_channels: input.ids("eco_crate_ch", &input.options.channels, "kanal")?,
        prestige_cost: i64::from(input.number("eco_prestige", 10_000, 1_000_000_000)?),
        currency,
        interest_permille: input.number("eco_interest", 0, economy::MAX_INTEREST_PERMILLE)?,
        interest_cap: input.number("eco_cap", 1, economy::MAX_INTEREST_CAP)?,
        max_bet: u64::from(input.number("eco_max_bet", 10, 1_000_000)?),
        game_channels: input.ids("eco_game_ch", &input.options.channels, "kanal")?,
        boosts,
        salaries: parse_role_amounts(input, "salary", &previous.salaries, &input.options.all_roles)?,
        wealth_roles: parse_role_amounts(input, "wealth", &previous.wealth_roles, &input.options.roles)?,
    };
    let reset = input.checked("eco_reset");
    if reset && input.raw("eco_reset_confirm").trim() != "SIFIRLA" {
        return Err("onay");
    }
    let removed = input.all("item_del").into_iter().map(|raw| raw.parse::<i64>().map_err(|_| "hata")).collect::<Result<Vec<_>, _>>()?;
    let items = economy::shop(&state.db, guild_id).await.map_err(&failed)?;
    let addition = if input.raw("item_name").is_empty() {
        None
    } else {
        let name = required(input, "item_name", ITEM_NAME_MAX)?;
        let description = input.raw("item_desc");
        if description.chars().count() > ITEM_DESC_MAX {
            return Err("metin");
        }
        if items.iter().any(|i| i.name.to_lowercase() == name.to_lowercase() && !removed.contains(&i.id)) {
            return Err("tekrar");
        }
        let remaining = items.iter().filter(|i| !removed.contains(&i.id)).count();
        if i64::try_from(remaining).map_err(|_| "hata")? >= economy::MAX_SHOP_ITEMS {
            return Err("limit");
        }
        let (buy_message, use_message) = (input.raw("item_buy_msg").trim(), input.raw("item_use_msg").trim());
        if buy_message.chars().count() > ITEM_MSG_MAX || use_message.chars().count() > ITEM_MSG_MAX {
            return Err("metin");
        }
        let effect = match input.raw("item_effect") {
            "" => None,
            key => Some(economy::items::Effect::from_key(key).ok_or("hata")?),
        };
        // Tarif: malzemeler mağazadaki (silinmeyen) ürünlerden olmalı.
        let recipe = economy::items::parse_recipe(input.raw("item_recipe")).map_err(|_| "tarif")?;
        let recipe = recipe
            .iter()
            .map(|(ingredient, n)| {
                items
                    .iter()
                    .find(|i| i.name.to_lowercase() == ingredient.to_lowercase() && !removed.contains(&i.id))
                    .map(|i| (i.id, *n))
                    .ok_or("tarif")
            })
            .collect::<Result<Vec<_>, _>>()?;
        Some(ItemDraft {
            price: i64::from(input.number("item_price", 1, ITEM_PRICE_MAX)?),
            role: input.role("item_role")?,
            description: (!description.is_empty()).then(|| description.to_owned()),
            // Etkili ürün her zaman kullanılabilir.
            usable: input.checked("item_usable") || effect.is_some(),
            consume: !input.checked("item_keep"),
            auto_use: input.checked("item_auto"),
            stock: optional_count(input, "item_stock", 0, 1_000_000)?,
            max_per_user: optional_count(input, "item_max", 1, 1000)?,
            buy_message: (!buy_message.is_empty()).then(|| buy_message.to_owned()),
            use_message: (!use_message.is_empty()).then(|| use_message.to_owned()),
            effect,
            effect_value: i64::from(input.number("item_effect_value", 0, 100_000_000)?),
            effect_hours: i32::try_from(input.number("item_effect_hours", 1, 168)?).map_err(|_| "sayi")?,
            recipe,
            name,
        })
    };
    // Emoji en son: başka bir alan hatalıyken yüklenseydi her denemede bir emoji yeri dolardı.
    let icon = input.raw("eco_icon_data").trim();
    if !icon.is_empty() {
        settings.currency = currency_emoji(state, guild_id, icon).await?;
    }
    for item in items.iter().filter(|i| removed.contains(&i.id)) {
        economy::remove_item(&state.db, guild_id, &item.name).await.map_err(&failed)?;
    }
    if let Some(draft) = addition {
        let item = economy::NewItem {
            name: &draft.name,
            price: draft.price,
            role: draft.role,
            description: draft.description.as_deref(),
            usable: draft.usable,
            consume: draft.consume,
            auto_use: draft.auto_use,
            stock: draft.stock,
            max_per_user: draft.max_per_user,
            buy_message: draft.buy_message.as_deref(),
            use_message: draft.use_message.as_deref(),
            effect: draft.effect,
            effect_value: draft.effect_value,
            effect_hours: draft.effect_hours,
        };
        economy::add_item(&state.db, guild_id, &item).await.map_err(&failed)?;
        let saved = economy::find_item(&state.db, guild_id, &draft.name).await.map_err(&failed)?.ok_or("hata")?;
        economy::items::set_recipe(&state.db, guild_id, saved.id, &draft.recipe).await.map_err(&failed)?;
    }
    if reset {
        let rows = economy::reset_guild(&state.db, guild_id).await.map_err(&failed)?;
        warn!(guild = %guild_id, rows, "Panel: ekonomi sıfırlandı");
    }
    economy::remember_currency(guild_id, &settings.currency);
    state.settings.set(&state.db, guild_id, settings).await.map_err(&failed)
}

// ---------------------------------------------------------------- Sayaç kanalları

const STAT_KINDS: &[(StatKind, &str)] = &[
    (StatKind::Members, "Tüm üyeler"),
    (StatKind::Humans, "İnsanlar (bot hariç)"),
    (StatKind::Bots, "Botlar"),
    (StatKind::Boosts, "Sunucu takviyeleri"),
    (StatKind::Goal, "Üye hedefi (hedef sayısı gerekir)"),
    (StatKind::TextChannels, "Metin kanalları"),
    (StatKind::VoiceChannels, "Ses kanalları"),
    (StatKind::Channels, "Tüm kanallar"),
    (StatKind::Roles, "Rol sayısı"),
    (StatKind::RoleMembers, "Roldeki üyeler (rol gerekir)"),
    (StatKind::Online, "Çevrimiçi üyeler (Presence Intent gerekir)"),
    (StatKind::RecordOnline, "Çevrimiçi rekoru (Presence Intent gerekir)"),
    (StatKind::Crypto, "Kripto para fiyatı (para adı gerekir)"),
    (StatKind::Bluesky, "Bluesky takipçileri (hesap gerekir)"),
    (StatKind::SteamPlayers, "Steam oyununu şu an oynayanlar (oyun numarası gerekir)"),
    (StatKind::Playing, "Bir oyunu oynayan üyeler (oyun adı + Presence Intent)"),
];

pub async fn stat_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let current = statchannels::list(&state.db, guild_id).await?;
    let mut list = String::new();
    if current.is_empty() {
        list.push_str("<p class=\"note\">Henüz sayaç kanalı yok.</p>");
    } else {
        // Kanal adları önbellekten; kilit hemen bırakılır.
        let names: Vec<String> = {
            let guild = state.cache.guild(guild_id);
            current.iter().map(|(id, ..)| guild.as_ref().and_then(|g| g.channels.get(id).map(crate::backup::shown_name)).unwrap_or_else(|| "(silinmiş kanal)".to_owned())).collect()
        };
        list.push_str("<table><tr><th>Kanal</th><th>Tür</th><th>Sil</th></tr>");
        for ((id, kind, _), name) in current.iter().zip(names) {
            let label = STAT_KINDS.iter().find(|(k, _)| k == kind).map_or("?", |(_, label)| label);
            let _ = write!(list, "<tr><td>🔊 {}</td><td>{}</td><td><input type=\"checkbox\" name=\"stat_del\" value=\"{id}\"></td></tr>", escape(&name), escape(label));
        }
        list.push_str("</table><p class=\"note\">Silince Discord'daki kanal da silinir.</p>");
    }
    let mut kinds = String::from("<select name=\"stat_kind\"><option value=\"\">— Yeni sayaç ekleme —</option>");
    for (kind, label) in STAT_KINDS {
        let _ = write!(kinds, "<option value=\"{}\">{}</option>", kind.db(), escape(label));
    }
    kinds.push_str("</select>");
    let out = section("Sayaç kanalları", list)
        + &section(
            "Yeni sayaç",
            field("Ne sayılsın", &kinds, "Adı 10 dakikada bir güncellenen kilitli bir ses kanalı oluşturulur.")
                + &field("Kategori", &Options::select("stat_category", &options.categories, "", None, "— Kategorisiz —"), "")
                + &field("Üye hedefi", &number_input("stat_goal", 100, 1, 10_000_000), "Yalnızca “Üye hedefi” türünde kullanılır.")
                + &field("Rol", &Options::select("stat_role", &options.all_roles, "@ ", None, "— Yok —"), "Yalnızca “Roldeki üyeler” türünde kullanılır.")
                + &field("Para / hesap", &text_input("stat_coin", "", "bitcoin · ad.bsky.social · 730 · Minecraft", 100), "Kripto: CoinGecko adı (bitcoin, ethereum…). Bluesky: hesap adı. Steam: mağaza bağlantısı ya da oyun numarası. Oynayanlar: oyun adı."),
        );
    Ok((out, !current.is_empty()))
}

pub async fn stat_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "sayaç kanalı");
    let current = statchannels::list(&state.db, guild_id).await.map_err(&failed)?;
    let removed = input.all("stat_del").into_iter().map(|raw| raw.parse::<u64>().map_err(|_| "hata")).collect::<Result<Vec<_>, _>>()?;
    // Yalnızca bu sunucunun sayaç kanalları silinebilir.
    if removed.iter().any(|id| !current.iter().any(|(known, ..)| known.get() == *id)) {
        return Err("kanal");
    }
    let addition = match input.raw("stat_kind") {
        "" => None,
        raw => {
            let kind = StatKind::from_db(raw).ok_or("hata")?;
            let category = input.id("stat_category", &input.options.categories, "kanal")?.map(ChannelId::new);
            let goal = if kind == StatKind::Goal { Some(input.number("stat_goal", 1, 10_000_000)?) } else { None };
            let role = if kind == StatKind::RoleMembers { Some(input.id("stat_role", &input.options.all_roles, "rol")?.map(RoleId::new).ok_or("rol")?) } else { None };
            if matches!(kind, StatKind::Online | StatKind::RecordOnline | StatKind::Playing) && !statchannels::presence_intent() {
                return Err("presence");
            }
            let coin = if kind.is_external() {
                let coin = kind.normalize_source(input.raw("stat_coin")).ok_or("bos")?;
                let price = statchannels::source_value(&state.cache, &state.http_client, guild_id, kind, &coin).await.map_err(|_| "kaynak")?;
                Some((coin, price))
            } else {
                None
            };
            let remaining = current.iter().filter(|(id, ..)| !removed.contains(&id.get())).count();
            if i64::try_from(remaining).map_err(|_| "hata")? >= statchannels::MAX_PER_GUILD {
                return Err("limit");
            }
            Some((kind, goal, role, category, coin))
        }
    };
    for id in removed {
        let channel = ChannelId::new(id.max(1));
        statchannels::on_channel_deleted(&state.db, channel).await.map_err(&failed)?;
        if let Err(e) = channel.delete(&state.http).await {
            warn!(channel = %channel, error = %e, "Panel: sayaç kanalı Discord'dan silinemedi");
        }
    }
    if let Some((kind, goal, role, category, coin)) = addition {
        let extra = coin.as_ref().map(|(coin, price)| (coin.as_str(), price.as_str()));
        statchannels::create(&state.cache, &state.http, &state.db, guild_id, kind, goal, role, category, extra).await.map_err(|e| {
            warn!(guild = %guild_id, error = ?e, "Panel: sayaç kanalı oluşturulamadı");
            "gonder"
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Geçici odalar

pub async fn tempvoice_fields(state: &WebState, guild_id: GuildId) -> anyhow::Result<(String, bool)> {
    let cfg = state.configs.get(&state.db, guild_id).await?;
    let hub = cfg.tempvoice_hub.map(ChannelId::get);
    let defaults = state.settings.get::<crate::tempvoice::TempVoiceSettings>(&state.db, guild_id).await?;
    let out = section(
        "Oda oluşturma kanalı",
        field(
            "“Oda Oluştur” ses kanalı",
            &Options::select("hub", &voice_channels(state, guild_id), "🔊 ", hub, "— Kapalı —"),
            "Bu kanala giren üyeye kendi adına bir ses odası açılır ve üye oraya taşınır; oda boşalınca silinir. Botun 'Kanalları Yönet' ve 'Üyeleri Taşı' izni olmalı.",
        ) + "<p class=\"note\">Oda sahibi komutları: <code>/oda isim · limit · kilitle · aç · gizle · göster · yasakla · yasağı-kaldır · at · devret · sahiplen · sahip</code>. \
             Yöneticiler için: <code>/oda temizle</code>.</p>",
    ) + &section(
        "Yeni odaların varsayılanları",
        field(
            "Oda adı",
            &text_input("room_name", &defaults.name_template, crate::tempvoice::DEFAULT_NAME, 90),
            "Değişkenler: <code>{kullanıcı}</code> (oda sahibinin adı), <code>{sayı}</code> (açık oda sırası). Boşsa hazır ad.",
        ) + &field("Kişi sınırı", &number_input("room_limit", defaults.user_limit, 0, 99), "0 = sınırsız. Oda sahibi sonradan değiştirebilir.")
            + &field("Ses kalitesi (kbps)", &number_input("room_bitrate", defaults.bitrate_kbps, 0, 384), "0 = Discord varsayılanı (64). Takviyesiz sunucuda en fazla 96; fazlası takviye seviyesine indirilir."),
    );
    Ok((out, hub.is_some()))
}

pub async fn tempvoice_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let hub = input.id("hub", &voice_channels(state, guild_id), "kanal")?.map(ChannelId::new);
    let name_template = input.raw("room_name").trim().to_owned();
    if name_template.chars().count() > 90 {
        return Err("metin");
    }
    let defaults = crate::tempvoice::TempVoiceSettings {
        name_template,
        user_limit: input.number("room_limit", 0, 99)?,
        bitrate_kbps: input.number("room_bitrate", 0, 384)?,
    };
    if (1..8).contains(&defaults.bitrate_kbps) {
        return Err("sayi");
    }
    let failed = failed(guild_id, "geçici oda");
    state.configs.set(&state.db, guild_id, Setting::TempVoiceHub(hub)).await.map_err(&failed)?;
    state.settings.set(&state.db, guild_id, defaults).await.map_err(&failed)
}

// ---------------------------------------------------------------- Anket

const POLL_QUESTION_MAX: usize = 300;
const POLL_ANSWER_MAX: usize = 55;
/// Discord anketleri en fazla 32 gün sürer.
const POLL_MAX_HOURS: u32 = 32 * 24;

pub fn poll_fields(options: &Options) -> (String, bool) {
    let out = section(
        "Yeni anket",
        field("Kanal", &channel_opt(options, "poll_channel", None, "— Seç —"), "Kanal seçmezsen anket gönderilmez.")
            + &field("Soru", &text_input("poll_question", "", "Bu hafta hangi oyunu oynayalım?", POLL_QUESTION_MAX), "")
            + &field("Seçenekler (her satıra bir tane)", &big_textarea("poll_answers", "", 700, 5, "Valorant\nMinecraft\nCS2"), "En az 2, en fazla 10 seçenek; her biri en çok 55 karakter.")
            + &field("Süre (saat)", &number_input("poll_hours", 24, 1, POLL_MAX_HOURS), "")
            + &checkbox("poll_multi", false, "Birden fazla seçenek işaretlenebilsin")
            + "<p class=\"note\">Anket, Discord'un kendi anket özelliğiyle gönderilir; sonuçlar mesajın üstünde görünür. \
               Dakikalı ya da butonlu anket için: <code>/eğlence anket</code>.</p>"
            + &form_preview("anket"),
    );
    (out, false)
}

pub async fn poll_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let Some(channel) = input.channel("poll_channel")? else {
        return Ok(());
    };
    let question = required(input, "poll_question", POLL_QUESTION_MAX)?;
    let answers = lines(input.raw("poll_answers"), 10, POLL_ANSWER_MAX)?;
    if answers.len() < 2 {
        return Err("bos");
    }
    let hours = input.number("poll_hours", 1, POLL_MAX_HOURS)?;
    let mut poll = CreatePoll::new()
        .question(question)
        .answers(answers.into_iter().map(|a| CreatePollAnswer::new().text(a)).collect())
        .duration(Duration::from_secs(u64::from(hours) * 3600));
    if input.checked("poll_multi") {
        poll = poll.allow_multiselect();
    }
    channel.send_message(&state.http, CreateMessage::new().poll(poll).allowed_mentions(CreateAllowedMentions::new())).await.map(|_| ()).map_err(|e| {
        warn!(guild = %guild_id, error = %e, "Panel: anket gönderilemedi");
        "gonder"
    })
}

// ---------------------------------------------------------------- Çekiliş

const PRIZE_MAX: usize = 200;

pub fn giveaway_fields(options: &Options) -> (String, bool) {
    let out = section(
        "Yeni çekiliş",
        field("Kanal", &channel_opt(options, "gw_channel", None, "— Seç —"), "Kanal seçmezsen çekiliş başlatılmaz.")
            + &field("Ödül", &text_input("gw_prize", "", "1 aylık Nitro", PRIZE_MAX), "")
            + &field("Kazanan sayısı", &number_input("gw_winners", 1, 1, giveaway::MAX_WINNERS), "")
            + &field(
                "Süre",
                &format!(
                    "{} <select name=\"gw_unit\" style=\"max-width:160px\"><option value=\"hours\">saat</option><option value=\"minutes\">dakika</option><option value=\"days\">gün</option></select>",
                    number_input("gw_every", 24, 1, 43_200)
                ),
                "En fazla 30 gün.",
            )
            + &field("Gereken rol", &Options::select("gw_role", &options.all_roles, "@ ", None, "— Herkes katılabilir —"), "")
            + &field("En az seviye", &number_input("gw_level", 0, 0, giveaway::MAX_MIN_LEVEL), "0 = şart yok.")
            + &field("Hesap en az kaç günlük", &number_input("gw_days", 0, 0, giveaway::MAX_ACCOUNT_DAYS), "0 = şart yok. Sahte / yeni hesaplara karşı.")
            + &field(
                "Ek şans rolü",
                &Options::select("gw_bonus", &options.all_roles, "@ ", None, "— Yok —"),
                "Bu roldekilerin katılımı 2 kez sayılır (ör. takviyeciler).",
            )
            + &field("Para ödülü (kazanan başına)", &number_input("gw_money", 0, 0, giveaway::MAX_MONEY_PRIZE), "0 = yok. Çekiliş bitince kazananların ekonomi cüzdanına eklenir.")
            + &field("XP ödülü (kazanan başına)", &number_input("gw_xp", 0, 0, giveaway::MAX_XP_PRIZE), "0 = yok. Kazananlara seviye XP'si verilir.")
            + "<p class=\"note\">Üyeler çekiliş mesajındaki butonla katılır; süre dolunca kazananlar kendiliğinden seçilir. \
               Erken bitirmek ya da yeniden çekmek için: <code>/çekiliş bitir · yeniden-çek</code>.</p>"
            + &form_preview("cekilis"),
    );
    (out, false)
}

pub async fn giveaway_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let Some(channel_id) = input.channel("gw_channel")? else {
        return Ok(());
    };
    let prize = required(input, "gw_prize", PRIZE_MAX)?;
    let winners = input.number("gw_winners", 1, giveaway::MAX_WINNERS)?;
    let every = u64::from(input.number("gw_every", 1, 43_200)?);
    let seconds = match input.raw("gw_unit") {
        "minutes" => every * 60,
        "hours" => every * 3600,
        "days" => every * 86_400,
        _ => return Err("hata"),
    };
    let duration = Duration::from_secs(seconds);
    if duration > giveaway::MAX_DURATION {
        return Err(input.at("gw_every", "sayi"));
    }
    // Çekilişi panelden başlatan kişi yerine bot "düzenleyen" olarak görünür.
    let host = state.cache.current_user().id;
    let requirements = giveaway::Requirements {
        role: input.id("gw_role", &input.options.all_roles, "rol")?.map(RoleId::new),
        min_level: if input.raw("gw_level").is_empty() { 0 } else { input.number("gw_level", 0, giveaway::MAX_MIN_LEVEL)? },
        min_account_days: if input.raw("gw_days").is_empty() { 0 } else { input.number("gw_days", 0, giveaway::MAX_ACCOUNT_DAYS)? },
        bonus_role: input.id("gw_bonus", &input.options.all_roles, "rol")?.map(RoleId::new),
    };
    let money = if input.raw("gw_money").is_empty() { 0 } else { i64::from(input.number("gw_money", 0, giveaway::MAX_MONEY_PRIZE)?) };
    let xp = if input.raw("gw_xp").is_empty() { 0 } else { i64::from(input.number("gw_xp", 0, giveaway::MAX_XP_PRIZE)?) };
    let new = giveaway::NewGiveaway { guild_id, channel_id, host, prize: &prize, winners, duration, requirements, money, xp };
    giveaway::create(&state.http, &state.db, &state.scheduler, new).await.map(|_| ()).map_err(|e| {
        warn!(guild = %guild_id, error = ?e, "Panel: çekiliş başlatılamadı");
        "gonder"
    })
}

// ---------------------------------------------------------------- Başvuru formları

const FORM_NAME_MAX: usize = 45;
/// Satır sınırı; türüne göre asıl sınır `applications::validate_questions` içinde.
const QUESTION_MAX: usize = 600;
const FORM_HINT: &str = "Her satıra bir soru (en fazla 10). Öneksiz satır yazılı cevaptır (en fazla 5, her biri 45 karakter). \
     <code>[seç] Soru | A | B</code> tek seçim, <code>[çoklu] Soru | A | B</code> çoklu seçim, <code>[onay] Metin</code> onay kutusu \
     (seçim ve onay toplam en fazla 4), <code>[dosya] Soru</code> dosya (en fazla 3). <b>En fazla 5 soruluk form tek pencerede açılır</b> \n     (seçenek / onay grupları, dosya yükleme; dosyalar yetkili kanalına ek olarak düşer); daha uzun formda seçimler ayrı adımda, dosyalar DM'den istenir.";

pub async fn application_fields(state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let forms = applications::forms(&state.db, guild_id).await?;
    let mut list = String::new();
    if forms.is_empty() {
        list.push_str("<p class=\"note\">Henüz başvuru formu yok.</p>");
    } else {
        list.push_str("<table><tr><th>Form</th><th>Sorular</th><th>Paneli gönder</th><th>Sil</th></tr>");
        for form in &forms {
            let _ = write!(
                list,
                "<tr><td>{}</td><td>{}</td><td><input type=\"radio\" name=\"form_send\" value=\"{id}\"></td><td><input type=\"checkbox\" name=\"form_del\" value=\"{id}\"></td></tr>",
                escape(&form.name),
                escape(&preview(&form.questions.join(" · "), 110)),
                id = form.id
            );
        }
        list.push_str("</table>");
        list.push_str(&field(
            "Seçili formun panelini bu kanala gönder",
            &channel_opt(options, "form_send_channel", None, "— Gönderme —"),
            "Üyeler bu mesajdaki butona basıp formu doldurur.",
        ));
    }
    let out = section("Başvuru formları", list)
        + &section(
            "Yeni form",
            field("Formun adı", &text_input("form_name", "", "Moderatör başvurusu", FORM_NAME_MAX), "Boş bırakırsan yeni form eklenmez.")
                + &field("Sorular (her satıra bir tane)", &big_textarea("form_questions", "", 3000, 8, "Kaç yaşındasın?\n[seç] Saat dilimin | Türkiye | Avrupa | Diğer\n[onay] Kuralları okudum\n[dosya] Ekran görüntüsü"), FORM_HINT)
                + &field("Başvuruların düşeceği yetkili kanalı", &channel_opt(options, "form_channel", None, "— Seç —"), "")
                + &field("Kabul edilene verilecek rol", &options.role_select("form_role", None), ""),
        );
    Ok((out, !forms.is_empty()))
}

pub async fn application_save(state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let failed = failed(guild_id, "başvuru formu");
    let forms = applications::forms(&state.db, guild_id).await.map_err(&failed)?;
    let removed = input.all("form_del").into_iter().map(|raw| raw.parse::<i64>().map_err(|_| "hata")).collect::<Result<Vec<_>, _>>()?;
    if removed.iter().any(|id| !forms.iter().any(|f| f.id == *id)) {
        return Err("hata");
    }
    let send = match (input.raw("form_send"), input.channel("form_send_channel")?) {
        ("", _) | (_, None) => None,
        (raw, Some(channel)) => {
            let id: i64 = raw.parse().map_err(|_| "hata")?;
            let form = forms.iter().find(|f| f.id == id && !removed.contains(&id)).ok_or("hata")?;
            Some((form, channel))
        }
    };
    let addition = if input.raw("form_name").is_empty() {
        None
    } else {
        let name = required(input, "form_name", FORM_NAME_MAX)?;
        let questions = lines(input.raw("form_questions"), applications::MAX_QUESTIONS, QUESTION_MAX)?;
        applications::validate_questions(&questions)?;
        let channel = input.channel("form_channel")?.ok_or("kanal")?;
        let role = input.role("form_role")?;
        if forms.iter().any(|f| f.name.to_lowercase() == name.to_lowercase() && !removed.contains(&f.id)) {
            return Err("tekrar");
        }
        let remaining = forms.iter().filter(|f| !removed.contains(&f.id)).count();
        if i64::try_from(remaining).map_err(|_| "hata")? >= applications::MAX_FORMS {
            return Err("limit");
        }
        Some((name, questions, channel, role))
    };

    if let Some((form, channel)) = send {
        channel.send_message(&state.http, applications::panel_message(form, None)).await.map_err(|e| {
            warn!(guild = %guild_id, error = %e, "Panel: başvuru paneli gönderilemedi");
            "gonder"
        })?;
    }
    for form in forms.iter().filter(|f| removed.contains(&f.id)) {
        applications::delete_form(&state.db, guild_id, &form.name).await.map_err(&failed)?;
    }
    if let Some((name, questions, channel, role)) = addition {
        applications::create_form(&state.db, guild_id, &name, &questions, channel, role).await.map_err(&failed)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- ModMail

use super::schema::{store, Field, Kind, Schema};

pub static MODMAIL: Schema = Schema {
    title: "ModMail",
    fields: &[
        Field {
            key: "channel",
            label: "Yetkili kanalı",
            hint: "Bir üye bota özelden yazınca bu kanalda o üyeye ait bir alt başlık açılır. Kanalı yalnızca yetkililerin görebildiğinden emin ol; \
                   botun bu kanalda 'Herkese Açık Alt Başlık Oluştur' ve 'Alt Başlıklarda Mesaj Gönder' izni olmalı.",
            kind: Kind::Channel,
        },
        Field {
            key: "greeting",
            label: "Üyeye ilk mesajında gönderilecek karşılama",
            hint: "",
            kind: Kind::Text { max: modmail::MAX_GREETING, placeholder: "Boşsa hazır metin kullanılır", preview: Preview::Dm },
        },
        Field {
            key: "",
            label: "Yetkililer alt başlığa yazarak cevaplar; cevap üyeye “yetkili ekibi” adına gider (kimin yazdığı görünmez). \
                    <code>.</code> ile başlayan mesajlar iç nottur, üyeye gitmez. Konuşmayı bitirmek için alt başlığa <code>!kapat</code> yazılır.",
            hint: "",
            kind: Kind::Note,
        },
    ],
    store: store::<ModmailSettings>(),
    enabled_by: Some("channel"),
    extra: None,
    verify: None,
};

// ---------------------------------------------------------------- Yıkım koruması

fn punishment_choices() -> Vec<(&'static str, &'static str)> {
    Punishment::ALL.iter().map(|(_, key, label)| (*key, *label)).collect()
}

pub static ANTINUKE: Schema = Schema {
    title: "Yıkım koruması",
    fields: &[
        Field {
            key: "enabled",
            label: "Kısa sürede çok sayıda kanal / rol silen ya da açan, üye yasaklayan / atan yetkiliyi durdur",
            hint: "",
            kind: Kind::Bool,
        },
        Field {
            key: "guard_webhooks",
            label: "Güvenilmeyen birinin açtığı webhook'u anında sil (webhook'la toplu spam / etiketlemeye karşı)",
            hint: "",
            kind: Kind::Bool,
        },
        Field { key: "guard_bots", label: "Güvenilmeyen birinin eklediği botu anında at", hint: "", kind: Kind::Bool },
        Field {
            key: "guard_permissions",
            label: "Güvenilmeyen birinin bir role verdiği yönetici / moderasyon yetkisini ve bir üyeye verdiği yetkili rolü geri al",
            hint: "",
            kind: Kind::Bool,
        },
        Field {
            key: "guard_vanity",
            label: "Güvenilmeyen biri sunucunun özel URL'sini (vanity) değiştirirse hemen cezalandır",
            hint: "Discord botların URL'yi geri almasına izin vermez; eski URL'yi elle geri alman için uyarı yazılır.",
            kind: Kind::Bool,
        },
        Field {
            key: "restore_backup",
            label: "Kanal / rol silme sınırı aşılınca silinenleri son yedekten geri kur",
            hint: "En son <code>/yedek al</code> yedeği kullanılır; yalnızca eksik kanal ve roller oluşturulur, var olanlara dokunulmaz.",
            kind: Kind::Bool,
        },
        Field {
            key: "limit",
            label: "Kaç işlemde tetiklensin",
            hint: "",
            kind: Kind::Number { min: antinuke::MIN_LIMIT, max: antinuke::MAX_LIMIT },
        },
        Field {
            key: "window_secs",
            label: "Kaç saniye içinde",
            hint: "Örn. 30 saniyede 3 işlem. Kanal açmada sınır iki katıdır (30 saniyede 6 kanal).",
            kind: Kind::Number { min: antinuke::MIN_WINDOW, max: antinuke::MAX_WINDOW },
        },
        Field { key: "punishment", label: "Ne yapılsın", hint: "", kind: Kind::Choice(punishment_choices) },
        Field {
            key: "kept_channels",
            label: "Kanal koruyucu",
            hint: "Bu kanallar silinirse aynı ad, kategori, konu ve izinlerle yeniden açılır (yıkım koruması kapalı olsa da). \
                   Eski mesajlar geri gelmez; olay kayıtları kanalına not düşülür.",
            kind: Kind::List {
                item: &[Field { key: "channel", label: "Kanal", hint: "", kind: Kind::Channel }],
                max: antinuke::MAX_KEPT,
                unique: &["channel"],
                replace: false,
                empty: "Korunan kanal yok.",
                add: "Kanal ekle",
            },
        },
        Field {
            key: "trusted_roles",
            label: "Güvenilen roller",
            hint: "Bu rollerdeki üyeler sayılmaz. Sunucu sahibi ve botun kendisi hiçbir zaman sayılmaz. <b>Yönetici ekibinin rolünü buraya ekleyin</b>; yoksa onların yaptığı meşru yetki değişiklikleri, webhook ve bot eklemeleri de geri alınır.",
            kind: Kind::Roles,
        },
        Field {
            key: "",
            label: "Botun 'Denetim Kaydını Görüntüle' izni olmalı ve rolü yetkili rollerinin ÜSTÜNDE durmalı; yoksa kimin yaptığını göremez \
                    ya da cezayı uygulayamaz. Tetiklenince olay kayıtları kanalına uyarı yazılır.",
            hint: "",
            kind: Kind::Note,
        },
    ],
    store: store::<AntiNukeSettings>(),
    enabled_by: Some("enabled"),
    extra: None,
    verify: None,
};

// ---------------------------------------------------------------- Giriş kapısı

fn name_pattern(raw: &str) -> Result<String, &'static str> {
    let pattern = raw.trim();
    // Yalnızca yıldızdan oluşan desen herkesi atar.
    if pattern.chars().all(|c| c == '*') { Err("bos") } else { Ok(pattern.to_owned()) }
}

pub static GATE: Schema = Schema {
    title: "Giriş kapısı",
    fields: &[
        Field { key: "enabled", label: "Giriş kapısı açık", hint: "", kind: Kind::Bool },
        Field { key: "no_avatar", label: "Profil fotoğrafı olmayan hesapları at", hint: "Sahte hesapların çoğu varsayılan avatarla gelir.", kind: Kind::Bool },
        Field {
            key: "panic",
            label: "Panik modu: baskın algılanınca ya da yıkım koruması tetiklenince sunucuyu kilitle",
            hint: "Bütün kanallarda yazma kapanır, 10 dakika boyunca 7 günden yeni hesaplar atılır ve son 10 dakikada girenlerin listesi olay kayıt                    kanalına yazılır. Baskın eşiği “Giriş koruması” sayfasından ayarlanır.",
            kind: Kind::Bool,
        },
        Field {
            key: "pause_invites",
            label: "Panikte sunucu davetlerini de durdur",
            hint: "Discord tarafında baskın modu süresince kimse davetle katılamaz. Baskın bitince ya da kilit açılınca davetler geri açılır.",
            kind: Kind::Bool,
        },
        Field {
            key: "pause_dms",
            label: "Panikte üyeler arası özel mesajları da durdur",
            hint: "Arkadaş olmayan üyeler bu sunucu üzerinden birbirine DM atamaz (DM spam baskınlarına karşı).",
            kind: Kind::Bool,
        },
        Field {
            key: "panic_on_discord_alert",
            label: "Discord'un kendi baskın / DM spam tespitinde panik modunu başlat",
            hint: "Kapalıyken de Discord'un tespiti olay kayıt kanalına bildirilir.",
            kind: Kind::Bool,
        },
        Field {
            key: "patterns",
            label: "Yasaklı isim desenleri",
            hint: "",
            kind: Kind::List {
                item: &[
                    Field {
                        key: "pattern",
                        label: "Desen",
                        hint: "",
                        kind: Kind::Line { max: 50, placeholder: "free nitro", check: Some(name_pattern) },
                    },
                    Field {
                        key: "",
                        label: "Kullanıcı adı ya da görünen ad bu desene uyan hesap girince atılır. Büyük/küçük harf fark etmez.                                 <code>*</code> herhangi bir metin demektir: <code>*bot</code> “bot” ile bitenler, <code>nitro</code> içinde “nitro” geçenler.",
                        hint: "",
                        kind: Kind::Note,
                    },
                ],
                max: crate::gate::MAX_PATTERNS,
                unique: &["pattern"],
                replace: false,
                empty: "Henüz desen yok.",
                add: "Yeni desen",
            },
        },
    ],
    store: store::<crate::gate::GateSettings>(),
    enabled_by: Some("enabled"),
    extra: None,
    verify: None,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_lists_are_cleaned_and_limited() {
        assert_eq!(lines(" a \n\n b ", 5, 10), Ok(vec!["a".to_owned(), "b".to_owned()]));
        assert_eq!(lines("a\nb\nc", 2, 10), Err("limit"));
        assert_eq!(lines("çok uzun bir satır", 5, 5), Err("metin"));
        assert_eq!(lines("", 5, 5), Ok(Vec::new()));
    }

    #[test]
    fn every_stat_kind_is_offered() {
        for (kind, _) in STAT_KINDS {
            assert_eq!(StatKind::from_db(kind.db()), Some(*kind));
        }
    }
}
