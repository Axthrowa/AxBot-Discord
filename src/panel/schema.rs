//! Ayar şeması: bir modülün ayar alanları bir kez tanımlanır; panel formu, form doğrulaması ve
//! kayıt bundan üretilir. Ayarlar `PluginConfig` türünün JSON hâli üzerinden okunup yazılır, şemada
//! olmayan alanlar olduğu gibi korunur. Alan anahtarı hem JSON alan adı hem form adıdır.

use std::future::Future;
use std::pin::Pin;

use poise::serenity_prelude::{GuildId, RoleId};
use serde_json::{json, Map, Value};

use super::plugins::{checkbox, checklist, field, message_editor_as, radios, section, Input, Options, Preview, Tabs};
use crate::settings::PluginConfig;
use crate::web::{escape, WebState};

type Fut<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>;
/// Satır doğrulayıcısı: düzeltilmiş değer ya da `flash` hata anahtarı.
type Check = fn(&str) -> Result<String, &'static str>;
type Extra = for<'a> fn(&'a WebState, GuildId, &'a Options) -> Fut<'a, String>;
/// Kaydetmeden önce sunucuya bakan denetim (eski ve yeni değer); hata kodu `flash` anahtarı.
type Verify = for<'a> fn(&'a WebState, GuildId, &'a Value, &'a Value) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>>;

pub enum Kind {
    Bool,
    Number { min: u32, max: u32 },
    /// Mesaj kutusu (Discord önizlemeli). Boşsa `null` yazılır.
    Text { max: usize, placeholder: &'static str, preview: Preview },
    /// Yazı kanalı; boşsa `null` (kapalı).
    Channel,
    /// Tek rol; boşsa `null`. `give`: üyeye verilecek rol, yalnızca botun verebileceği ve yetki
    /// taşımayan roller seçilebilir; değilse sunucunun bütün rolleri.
    Role { give: bool },
    /// Sunucunun bütün rollerinden çoklu seçim.
    Roles,
    /// Seçeneklerden biri; anahtar sayıysa JSON'a sayı olarak yazılır. Değer yoksa ilk seçenek seçili gelir.
    Choice(fn() -> Vec<(&'static str, &'static str)>),
    /// Tek satır metin; `check` varsa değeri doğrular / düzeltir (hata kodu `flash` anahtarı). Boşsa `null`.
    Line { max: usize, placeholder: &'static str, check: Option<Check> },
    /// Değer taşımaz; `label` HTML açıklama olarak gösterilir.
    Note,
    /// Nesne listesi: kayıtlar tabloda silme kutusuyla, altında yeni kayıt formu. İlk alan boşsa yeni kayıt
    /// eklenmez; listedeki kanal, rol ve metin alanları zorunludur. `unique` alanlarının hepsi aynı olan kayıt
    /// `replace` ise yenisiyle değiştirilir, değilse reddedilir. Form adları `{liste}__{alan}`, silme kutusu `{liste}__sil`.
    List { item: &'static [Field], max: usize, unique: &'static [&'static str], replace: bool, empty: &'static str, add: &'static str },
}

pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub kind: Kind,
}

/// Ayarın saklandığı yer (bir `PluginConfig` türü).
pub struct Store {
    /// Ayarın kayıt anahtarı.
    pub key: &'static str,
    load: for<'a> fn(&'a WebState, GuildId) -> Fut<'a, Value>,
    save: for<'a> fn(&'a WebState, GuildId, Change<'a>) -> Fut<'a, Result<(), &'static str>>,
}

/// Kayıtlı değeri yenisine çevirir; hata kodu `flash` anahtarı.
type Change<'a> = Box<dyn FnOnce(Value) -> Result<Value, &'static str> + Send + 'a>;

pub const fn store<T: PluginConfig + Clone + PartialEq>() -> Store {
    Store { key: T::KEY, load: load_as::<T>, save: save_as::<T> }
}

fn load_as<T: PluginConfig>(state: &WebState, guild_id: GuildId) -> Fut<'_, Value> {
    Box::pin(async move { Ok(serde_json::to_value(&*state.settings.get::<T>(&state.db, guild_id).await?)?) })
}

fn save_as<'a, T: PluginConfig + Clone + PartialEq>(state: &'a WebState, guild_id: GuildId, change: Change<'a>) -> Fut<'a, Result<(), &'static str>> {
    Box::pin(async move {
        let saved = state.settings.try_update(&state.db, guild_id, |settings: &mut T| {
            let failed = |e: serde_json::Error| {
                tracing::warn!(guild = %guild_id, error = ?e, "Panel: ayar çevrilemedi");
                "hata"
            };
            let changed = change(serde_json::to_value(&*settings).map_err(failed)?)?;
            *settings = serde_json::from_value(changed).map_err(failed)?;
            Ok(())
        });
        saved.await
    })
}

pub struct Schema {
    pub title: &'static str,
    pub fields: &'static [Field],
    pub store: Store,
    /// Açık/kapalı rozeti bu alana bakar (doğru, dolu ya da sıfırdan büyükse açık); `None` = hep açık.
    pub enabled_by: Option<&'static str>,
    /// Formun altına eklenen, ayar olmayan içerik (ör. sıralama tablosu).
    pub extra: Option<Extra>,
    pub verify: Option<Verify>,
}

fn id_of(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

fn is_on(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Null => false,
        Value::Number(n) => n.as_u64() != Some(0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

/// Alanın form denetimi; `name` formdaki adıdır (liste kayıtlarında önekli). Liste burada çizilmez.
fn control(f: &Field, name: &str, value: &Value, options: &Options) -> String {
    match &f.kind {
        Kind::Bool => checkbox(name, value.as_bool().unwrap_or(false), f.label),
        Kind::Number { min, max } => {
            let n = value.as_u64().unwrap_or(u64::from(*min));
            field(f.label, &format!("<input type=\"number\" name=\"{name}\" value=\"{n}\" min=\"{min}\" max=\"{max}\">"), f.hint)
        }
        Kind::Text { max, placeholder, preview } => field(f.label, &message_editor_as(*preview, name, value.as_str(), placeholder, *max, &[]), f.hint),
        Kind::Line { max, placeholder, .. } => field(
            f.label,
            &format!(
                "<input type=\"text\" class=\"wide\" name=\"{name}\" value=\"{}\" maxlength=\"{max}\" placeholder=\"{}\">",
                escape(value.as_str().unwrap_or_default()),
                escape(placeholder)
            ),
            f.hint,
        ),
        Kind::Channel => field(f.label, &Options::select(name, &options.channels, "# ", id_of(value), "— Kapalı —"), f.hint),
        Kind::Role { give: true } => field(f.label, &options.role_select(name, id_of(value).map(RoleId::new)), f.hint),
        Kind::Role { give: false } => field(f.label, &Options::select(name, &options.all_roles, "@ ", id_of(value), "— Seç —"), f.hint),
        Kind::Roles => {
            let selected: Vec<u64> = value.as_array().map(|a| a.iter().filter_map(id_of).collect()).unwrap_or_default();
            field(f.label, &checklist(name, &options.all_roles, "@ ", &selected), f.hint)
        }
        Kind::Choice(choices) => {
            let choices = choices();
            let picked = choice_key(value).unwrap_or_else(|| choices.first().map_or_else(String::new, |(key, _)| (*key).to_owned()));
            field(f.label, &radios(name, &choices, &picked), f.hint)
        }
        Kind::Note => format!("<p class=\"note\">{}</p>", f.label),
        Kind::List { .. } => String::new(),
    }
}

/// Seçim değerinin anahtarı (sayı olarak saklananlar dahil).
fn choice_key(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned).or_else(|| value.as_u64().map(|n| n.to_string()))
}

/// Liste tablosunda bir değerin kısa, kaçışlı gösterimi.
fn cell(f: &Field, value: &Value, options: &Options) -> String {
    let named = |items: &[(u64, String)], id: u64, prefix: &str, gone: &str| {
        items.iter().find(|(known, _)| *known == id).map_or_else(|| gone.to_owned(), |(_, name)| format!("{prefix}{}", escape(name)))
    };
    match &f.kind {
        Kind::Bool => (if value.as_bool() == Some(true) { "✓" } else { "—" }).to_owned(),
        Kind::Number { .. } => value.as_u64().map_or_else(|| "—".to_owned(), |n| n.to_string()),
        Kind::Text { .. } | Kind::Line { .. } => {
            let text = value.as_str().unwrap_or("—");
            let short: String = text.chars().take(80).collect();
            escape(&if short.len() < text.len() { short + "…" } else { short })
        }
        Kind::Channel => id_of(value).map_or_else(|| "—".to_owned(), |id| named(&options.channels, id, "# ", "(silinmiş kanal)")),
        Kind::Role { .. } => id_of(value).map_or_else(|| "—".to_owned(), |id| named(&options.all_roles, id, "@ ", "(silinmiş rol)")),
        Kind::Roles => value
            .as_array()
            .map(|ids| ids.iter().filter_map(id_of).map(|id| named(&options.all_roles, id, "@ ", "(silinmiş rol)")).collect::<Vec<_>>().join(", "))
            .unwrap_or_default(),
        Kind::Choice(choices) => {
            let raw = choice_key(value).unwrap_or_default();
            escape(choices().iter().find(|(key, _)| *key == raw).map_or(raw.as_str(), |(_, label)| *label))
        }
        Kind::Note | Kind::List { .. } => String::new(),
    }
}

/// Formdaki tek alanın doğrulanmış değeri (`None`: değer taşımayan alan).
fn read(f: &Field, input: &Input<'_>, name: &str) -> Result<Option<Value>, &'static str> {
    let value = match &f.kind {
        Kind::Bool => json!(input.checked(name)),
        Kind::Number { min, max } => json!(input.number(name, *min, *max)?),
        Kind::Text { max, .. } => {
            let raw = input.raw(name);
            if raw.chars().count() > *max {
                return Err("metin");
            }
            if raw.is_empty() { Value::Null } else { json!(raw) }
        }
        Kind::Line { max, check, .. } => {
            let raw = input.raw(name).trim();
            if raw.chars().count() > *max {
                return Err("metin");
            }
            match (raw.is_empty(), check) {
                (true, _) => Value::Null,
                (false, Some(check)) => json!(check(raw)?),
                (false, None) => json!(raw),
            }
        }
        Kind::Channel => input.channel(name)?.map_or(Value::Null, |c| json!(c.get())),
        Kind::Role { give } => input.id(name, if *give { &input.options.roles } else { &input.options.all_roles }, "rol")?.map_or(Value::Null, |id| json!(id)),
        Kind::Roles => json!(input.ids(name, &input.options.all_roles, "rol")?),
        Kind::Choice(choices) => {
            let raw = input.raw(name);
            if !choices().iter().any(|(key, _)| *key == raw) {
                return Err("hata");
            }
            raw.parse::<u64>().map_or_else(|_| json!(raw), |n| json!(n))
        }
        Kind::Note | Kind::List { .. } => return Ok(None),
    };
    Ok(Some(value))
}

/// Silme kutusunun değeri kaydın içeriğinden gelir: sıra numarası olsaydı, sayfa açıkken değişen listede başka kayıt silinirdi.
fn row_key(row: &Value) -> String {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut hasher = DefaultHasher::new();
    row.to_string().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Liste: kayıt tablosu (silme kutulu) ve yeni kayıt formu, iki bölüm.
fn list_html(f: &Field, item: &[Field], empty: &str, add: &str, value: &Value, options: &Options) -> String {
    let rows = value.as_array().map(Vec::as_slice).unwrap_or_default();
    let columns: Vec<&Field> = item.iter().filter(|sub| !matches!(sub.kind, Kind::Note)).collect();
    let table = if rows.is_empty() {
        format!("<p class=\"note\">{}</p>", escape(empty))
    } else {
        let mut table = String::from("<table><tr>");
        for sub in &columns {
            table += &format!("<th>{}</th>", escape(sub.label));
        }
        table.push_str("<th>Sil</th></tr>");
        for row in rows {
            table.push_str("<tr>");
            for sub in &columns {
                table += &format!("<td>{}</td>", cell(sub, &row[sub.key], options));
            }
            table += &format!("<td><input type=\"checkbox\" name=\"{}__sil\" value=\"{}\" aria-label=\"Sil\"></td></tr>", f.key, row_key(row));
        }
        table + "</table>"
    };
    let form: String = item.iter().map(|sub| control(sub, &format!("{}__{}", f.key, sub.key), &Value::Null, options)).collect();
    section(f.label, table) + &section(add, form)
}

/// Elle yazılmış bir sayfaya gömülen liste alanı: tablo + yeni kayıt formu. `f` bir `Kind::List` olmalı.
pub fn list_section(f: &Field, current: &Value, options: &Options) -> String {
    match &f.kind {
        Kind::List { item, empty, add, .. } => list_html(f, item, empty, add, current, options),
        _ => String::new(),
    }
}

/// `list_section` formunu uygular; dönen değer listenin yeni JSON'udur (`serde_json::from_value` ile türe çevrilir).
pub fn list_apply(f: &Field, input: &Input<'_>, current: &Value) -> Result<Value, &'static str> {
    match &f.kind {
        Kind::List { item, max, unique, replace, .. } => apply_list(f, item, *max, unique, *replace, input, current),
        _ => Err("hata"),
    }
}

/// Listeye uygulanan silmeler ve (ilk alan doluysa) yeni kayıt.
fn apply_list(f: &Field, item: &[Field], max: usize, unique: &[&str], replace: bool, input: &Input<'_>, current: &Value) -> Result<Value, &'static str> {
    let mut rows = current.as_array().cloned().unwrap_or_default();
    for key in input.all(&format!("{}__sil", f.key)) {
        let position = rows.iter().position(|row| row_key(row) == key).ok_or("degisti")?;
        rows.remove(position);
    }
    let name = |key: &str| format!("{}__{key}", f.key);
    let Some(first) = item.first() else {
        return Ok(Value::Array(rows));
    };
    if input.raw(&name(first.key)).trim().is_empty() {
        // Başka bir zorunlu alan doldurulmuşsa üye kayıt eklemek istemiştir: sessizce geçme.
        let started = item[1..].iter().any(|sub| {
            matches!(sub.kind, Kind::Channel | Kind::Role { .. } | Kind::Text { .. } | Kind::Line { .. }) && !input.raw(&name(sub.key)).is_empty()
        });
        return if started { Err(input.at(&name(first.key), "bos")) } else { Ok(Value::Array(rows)) };
    }
    let mut added = Map::new();
    for sub in item {
        if let Some(value) = read(sub, input, &name(sub.key))? {
            if value.is_null() {
                match sub.kind {
                    Kind::Channel => return Err("kanal"),
                    Kind::Role { .. } => return Err("rol"),
                    Kind::Text { .. } | Kind::Line { .. } => return Err("bos"),
                    _ => {}
                }
            }
            added.insert(sub.key.to_owned(), value);
        }
    }
    let same = |row: &Value| !unique.is_empty() && unique.iter().all(|key| row.get(*key) == added.get(*key));
    if rows.iter().any(same) {
        if !replace {
            return Err("tekrar");
        }
        rows.retain(|row| !same(row));
    }
    if rows.len() >= max {
        return Err("limit");
    }
    rows.push(Value::Object(added));
    Ok(Value::Array(rows))
}

impl Schema {
    /// Kayıtlı değerlerle dolu form alanları ve açık/kapalı durumu. Liste varsa her liste kendi sekmesinde.
    fn render(&self, current: &Value, options: &Options) -> (String, bool) {
        let mut html = String::new();
        let mut lists = Vec::new();
        for f in self.fields {
            match &f.kind {
                Kind::List { item, empty, add, .. } => lists.push((f.label, list_html(f, item, empty, add, &current[f.key], options))),
                _ => html += &control(f, f.key, &current[f.key], options),
            }
        }
        let mut tabs = Tabs::default();
        if !html.is_empty() {
            tabs.add("Ayarlar", &section(self.title, html));
        }
        for (label, body) in lists {
            tabs.add(label, &body);
        }
        let enabled = self.enabled_by.is_none_or(|key| is_on(&current[key]));
        (tabs.render(), enabled)
    }

    /// Formu doğrular ve kayıtlı ayarın üstüne yazar; hata kodu `flash` anahtarıdır.
    fn apply(&self, input: &Input<'_>, mut current: Value) -> Result<Value, &'static str> {
        let mut changes = Map::new();
        for f in self.fields {
            let value = match &f.kind {
                Kind::List { .. } => list_apply(f, input, &current[f.key])?,
                _ => match read(f, input, f.key)? {
                    Some(value) => value,
                    None => continue,
                },
            };
            changes.insert(f.key.to_owned(), value);
        }
        let Some(object) = current.as_object_mut() else {
            return Err("hata");
        };
        object.extend(changes);
        Ok(current)
    }
}

/// Eklenti sayfasının form içeriği.
pub async fn fields(schema: &Schema, state: &WebState, guild_id: GuildId, options: &Options) -> anyhow::Result<(String, bool)> {
    let current = (schema.store.load)(state, guild_id).await?;
    let (mut html, enabled) = schema.render(&current, options);
    if let Some(extra) = schema.extra {
        html += &extra(state, guild_id, options).await?;
    }
    Ok((html, enabled))
}

/// Formu kaydeder (önce bütün alanlar doğrulanır, yarım kayıt olmaz).
pub async fn save(schema: &Schema, state: &WebState, guild_id: GuildId, input: &Input<'_>) -> Result<(), &'static str> {
    let current = (schema.store.load)(state, guild_id).await.map_err(|e| {
        tracing::warn!(guild = %guild_id, error = ?e, "Panel: ayar okunamadı");
        "hata"
    })?;
    let updated = schema.apply(input, current.clone())?;
    if let Some(verify) = schema.verify {
        verify(state, guild_id, &current, &updated).await?;
    }
    // Denetim sürerken ayar değişmiş olabilir: form güncel hâlin üstüne yazılır.
    (schema.store.save)(state, guild_id, Box::new(|current| schema.apply(input, current))).await.map_err(|e| {
        tracing::warn!(guild = %guild_id, error = ?e, "Panel: ayar kaydedilemedi");
        "hata"
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Vec<(&'static str, &'static str)> {
        vec![("a", "A"), ("b", "B")]
    }

    const FIELDS: &[Field] = &[
        Field { key: "on", label: "Açık", hint: "", kind: Kind::Bool },
        Field { key: "n", label: "Sayı", hint: "", kind: Kind::Number { min: 1, max: 9 } },
        Field { key: "t", label: "Metin", hint: "", kind: Kind::Text { max: 5, placeholder: "", preview: Preview::Text } },
        Field { key: "ch", label: "Kanal", hint: "", kind: Kind::Channel },
        Field { key: "roles", label: "Roller", hint: "", kind: Kind::Roles },
        Field { key: "pick", label: "Seçim", hint: "", kind: Kind::Choice(choices) },
        Field { key: "note", label: "Açıklama", hint: "", kind: Kind::Note },
    ];

    fn schema() -> Schema {
        Schema { title: "T", fields: FIELDS, store: store::<crate::modules::ModuleSettings>(), enabled_by: Some("on"), extra: None, verify: None }
    }

    fn options() -> Options {
        Options {
            guild_name: "Test".to_owned(),
            channels: vec![(10, "genel".to_owned())],
            categories: Vec::new(),
            roles: vec![(20, "Üye".to_owned())],
            all_roles: vec![(20, "Üye".to_owned()), (21, "Yönetici".to_owned())],
        }
    }

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn applies_valid_form_and_keeps_other_fields() -> Result<(), Box<dyn std::error::Error>> {
        let options = options();
        let data = form(&[("on", "1"), ("n", "3"), ("t", "selam"), ("ch", "10"), ("roles", "21"), ("pick", "b")]);
        let input = Input::new(&data, &options);
        let out = schema().apply(&input, json!({ "eski": 7, "t": "x" }))?;
        assert_eq!(out, json!({ "eski": 7, "on": true, "n": 3, "t": "selam", "ch": 10, "roles": [21], "pick": "b" }));
        let (html, enabled) = schema().render(&out, &options);
        assert!(enabled && html.contains("selam") && html.contains("Açıklama"));
        Ok(())
    }

    #[test]
    fn rejects_invalid_values() -> Result<(), Box<dyn std::error::Error>> {
        let options = options();
        let cases: &[(&[(&str, &str)], &str)] = &[
            (&[("n", "10"), ("pick", "a")], "sayi"),
            (&[("n", "2"), ("t", "çok uzun"), ("pick", "a")], "metin"),
            (&[("n", "2"), ("ch", "999"), ("pick", "a")], "kanal"),
            (&[("n", "2"), ("roles", "999"), ("pick", "a")], "rol"),
            (&[("n", "2"), ("pick", "z")], "hata"),
        ];
        for (pairs, code) in cases {
            let data = form(pairs);
            let input = Input::new(&data, &options);
            assert_eq!(schema().apply(&input, json!({})).err(), Some(*code), "{pairs:?}");
        }
        // Boş metin ve kanal kapalı demektir.
        let data = form(&[("n", "2"), ("pick", "a")]);
        let out = schema().apply(&Input::new(&data, &options), json!({}))?;
        assert_eq!((out["t"].clone(), out["ch"].clone(), out["on"].clone()), (Value::Null, Value::Null, json!(false)));
        Ok(())
    }

    fn upper(raw: &str) -> Result<String, &'static str> {
        if raw == "kötü" { Err("emoji") } else { Ok(raw.to_uppercase()) }
    }

    const LIST: &[Field] = &[Field {
        key: "rows",
        label: "Kayıtlar",
        hint: "",
        kind: Kind::List {
            item: &[
                Field { key: "ad", label: "Ad", hint: "", kind: Kind::Line { max: 8, placeholder: "", check: Some(upper) } },
                Field { key: "ch", label: "Kanal", hint: "", kind: Kind::Channel },
                Field { key: "n", label: "Sayı", hint: "", kind: Kind::Number { min: 1, max: 9 } },
            ],
            max: 2,
            unique: &["ad", "ch"],
            replace: false,
            empty: "Boş",
            add: "Yeni",
        },
    }];

    #[test]
    fn list_adds_removes_and_validates_rows() -> Result<(), Box<dyn std::error::Error>> {
        let options = options();
        let schema = Schema { title: "L", fields: LIST, store: store::<crate::modules::ModuleSettings>(), enabled_by: Some("rows"), extra: None, verify: None };
        let run = |pairs: &[(&str, &str)], current: Value| schema.apply(&Input::new(&form(pairs), &options), current);
        let one = run(&[("rows__ad", "a"), ("rows__ch", "10"), ("rows__n", "3")], json!({}))?;
        assert_eq!(one, json!({ "rows": [{ "ad": "A", "ch": 10, "n": 3 }] }));
        // İlk alan boşsa yalnızca silme uygulanır.
        assert_eq!(run(&[("rows__sil", &row_key(&one["rows"][0])), ("rows__n", "1")], one.clone())?, json!({ "rows": [] }));
        let cases: &[(&[(&str, &str)], &str)] = &[
            (&[("rows__ad", "a"), ("rows__ch", "10"), ("rows__n", "1")], "tekrar"),
            (&[("rows__ad", "b"), ("rows__n", "1")], "kanal"),
            (&[("rows__ad", "kötü"), ("rows__ch", "10"), ("rows__n", "1")], "emoji"),
            (&[("rows__ad", "uzun-bir-ad"), ("rows__ch", "10"), ("rows__n", "1")], "metin"),
            (&[("rows__sil", "5")], "degisti"),
        ];
        for (pairs, code) in cases {
            assert_eq!(run(pairs, one.clone()).err(), Some(*code), "{pairs:?}");
        }
        let two = run(&[("rows__ad", "b"), ("rows__ch", "10"), ("rows__n", "2")], one)?;
        assert_eq!(run(&[("rows__ad", "c"), ("rows__ch", "10"), ("rows__n", "2")], two.clone()).err(), Some("limit"));
        let (html, enabled) = schema.render(&two, &options);
        assert!(enabled && html.contains("# genel") && html.contains(&format!("name=\"rows__sil\" value=\"{}\"", row_key(&two["rows"][1]))) && html.contains("name=\"rows__ad\""));
        assert!(!schema.render(&json!({}), &options).1);
        Ok(())
    }

    fn numbers() -> Vec<(&'static str, &'static str)> {
        vec![("125", "x1.25"), ("200", "x2")]
    }

    static BOOSTS: Field = Field {
        key: "b",
        label: "Çarpanlar",
        hint: "",
        kind: Kind::List {
            item: &[
                Field { key: "role", label: "Rol", hint: "", kind: Kind::Role { give: false } },
                Field { key: "percent", label: "Çarpan", hint: "", kind: Kind::Choice(numbers) },
            ],
            max: 5,
            unique: &["role"],
            replace: true,
            empty: "",
            add: "Yeni",
        },
    };

    #[test]
    fn starboard_schema_adds_board() -> Result<(), Box<dyn std::error::Error>> {
        let options = options();
        let data = form(&[("boards__emoji", "😂"), ("boards__channel", "10"), ("boards__threshold", "3")]);
        let out = super::super::media::STARBOARDS.apply(&Input::new(&data, &options), json!({ "boards": [] }))?;
        let parsed: crate::starboard::StarboardSettings = serde_json::from_value(out.clone())?;
        assert_eq!(parsed.boards.len(), 1, "{out}");
        Ok(())
    }

    #[test]
    fn replacing_list_updates_same_key_and_stores_numeric_choice() -> Result<(), &'static str> {
        let options = options();
        let run = |pairs: &[(&str, &str)], current: &Value| list_apply(&BOOSTS, &Input::new(&form(pairs), &options), current);
        let one = run(&[("b__role", "21"), ("b__percent", "125")], &json!([]))?;
        let two = run(&[("b__role", "21"), ("b__percent", "200")], &one)?;
        assert_eq!(two, json!([{ "role": 21, "percent": 200 }]));
        assert_eq!(run(&[("b__role", "999"), ("b__percent", "200")], &two).err(), Some("rol"));
        assert!(list_section(&BOOSTS, &two, &options).contains("x2"));
        Ok(())
    }
}
