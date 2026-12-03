//! Discord form pencereleri (modal) için ortak yardımcılar.

use poise::serenity_prelude::{
    ActionRowComponent, CreateActionRow, CreateInputText, InputTextStyle, ModalInteraction,
};

/// Discord'un bir formdaki en fazla metin kutusu sayısı.
pub const MAX_FIELDS: usize = 5;
/// Metin kutusu başlığı en fazla 45 karakter olabilir.
pub const MAX_LABEL: usize = 45;

pub fn text_field(custom_id: &str, label: &str, paragraph: bool, required: bool, max_length: u16) -> CreateActionRow {
    let style = if paragraph { InputTextStyle::Paragraph } else { InputTextStyle::Short };
    let label: String = label.chars().take(MAX_LABEL).collect();
    CreateActionRow::InputText(
        CreateInputText::new(style, label, custom_id)
            .required(required)
            .max_length(max_length),
    )
}

/// Formdaki kutuların değerleri (sırasıyla).
pub fn values(modal: &ModalInteraction) -> Vec<String> {
    modal
        .data
        .components
        .iter()
        .flat_map(|row| row.components.iter())
        .filter_map(|c| match c {
            ActionRowComponent::InputText(input) => Some(input.value.clone().unwrap_or_default()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- Form 2.0 (Label'lı bileşenler)
//
// serenity 0.12 bu bileşenleri bilmez: form ham JSON olarak gönderilir, cevap yamalı
// `ModalInteractionData::raw_components` / `resolved` alanlarından okunur (vendor/serenity/AXBOT-YAMA.md).

/// Label açıklaması en fazla 100, seçenek metni en fazla 100 karakter.
const MAX_DESCRIPTION: usize = 100;
const MAX_OPTION: usize = 100;
/// Seçenek / onay grubunda en fazla seçenek (fazlası açılır menüye düşer).
pub const MAX_GROUP: usize = 10;

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Seçenekler sıra numarasıyla gönderilir (uzun ya da tekrarlı metin değer sınırına takılmasın).
fn options(items: &[String]) -> Vec<serde_json::Value> {
    items.iter().enumerate().map(|(i, o)| serde_json::json!({ "label": cut(o, MAX_OPTION), "value": i.to_string() })).collect()
}

/// Üst bileşen: başlık (45 karaktere kısalır; uzun başlığın tamamı açıklamaya yazılır) + içindeki bileşen.
pub fn label(title: &str, component: serde_json::Value) -> serde_json::Value {
    let mut label = serde_json::json!({ "type": 18, "label": cut(title, MAX_LABEL), "component": component });
    if title.chars().count() > MAX_LABEL {
        label["description"] = serde_json::json!(cut(title, MAX_DESCRIPTION));
    }
    label
}

pub fn paragraph(custom_id: &str, max_length: u16) -> serde_json::Value {
    serde_json::json!({ "type": 4, "custom_id": custom_id, "style": 2, "required": true, "max_length": max_length })
}

/// Tek seçim: 10 seçeneğe kadar seçenek grubu, fazlası açılır menü.
pub fn single_choice(custom_id: &str, items: &[String]) -> serde_json::Value {
    if items.len() <= MAX_GROUP {
        serde_json::json!({ "type": 21, "custom_id": custom_id, "options": options(items), "required": true })
    } else {
        serde_json::json!({ "type": 3, "custom_id": custom_id, "options": options(items), "min_values": 1, "max_values": 1, "required": true })
    }
}

/// Çoklu seçim: 10 seçeneğe kadar onay grubu, fazlası çoklu açılır menü. `min` = en az işaretlenecek.
pub fn multi_choice(custom_id: &str, items: &[String], min: usize) -> serde_json::Value {
    let kind = if items.len() <= MAX_GROUP { 22 } else { 3 };
    serde_json::json!({
        "type": kind, "custom_id": custom_id, "options": options(items),
        "min_values": min, "max_values": items.len(), "required": min > 0,
    })
}

pub fn file_upload(custom_id: &str, max: usize) -> serde_json::Value {
    serde_json::json!({ "type": 19, "custom_id": custom_id, "min_values": 1, "max_values": max, "required": true })
}

/// Formu açar (`type: 9` modal cevabı); `components` en fazla 5 üst bileşen.
pub async fn open(
    http: &poise::serenity_prelude::Http,
    interaction: poise::serenity_prelude::InteractionId,
    token: &str,
    custom_id: &str,
    title: &str,
    components: Vec<serde_json::Value>,
) -> anyhow::Result<()> {
    let body = serde_json::json!({ "type": 9, "data": { "custom_id": custom_id, "title": cut(title, MAX_LABEL), "components": components } });
    http.create_interaction_response(interaction, token, &body, Vec::new()).await?;
    Ok(())
}

/// Label'lı formda bir bileşenin cevabı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Metin kutusu ya da seçenek grubu (`value`).
    Text(String),
    /// Seçim menüsü, onay grubu, dosya yükleme (`values`; dosyada ek kimlikleri).
    Many(Vec<String>),
    /// Tek onay kutusu.
    Flag(bool),
}

/// `custom_id → cevap`; Label içindekiler ve eski Action Row satırları birlikte okunur.
pub fn answers(raw: &[serde_json::Value]) -> std::collections::HashMap<String, Answer> {
    let mut out = std::collections::HashMap::new();
    let mut visit = |c: &serde_json::Value| {
        let Some(id) = c["custom_id"].as_str() else { return };
        let answer = match (&c["value"], &c["values"]) {
            (serde_json::Value::String(s), _) => Answer::Text(s.clone()),
            (serde_json::Value::Bool(b), _) => Answer::Flag(*b),
            (_, serde_json::Value::Array(items)) => Answer::Many(items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()),
            _ => return,
        };
        out.insert(id.to_owned(), answer);
    };
    for top in raw {
        visit(&top["component"]);
        top["components"].as_array().into_iter().flatten().for_each(&mut visit);
    }
    out
}

/// Formla yüklenen dosya (`resolved.attachments`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub filename: String,
    pub url: String,
    pub size: u64,
}

pub fn uploads(resolved: Option<&serde_json::Value>, ids: &[String]) -> Vec<Upload> {
    let Some(attachments) = resolved.map(|r| &r["attachments"]) else { return Vec::new() };
    ids.iter()
        .filter_map(|id| {
            let a = &attachments[id.as_str()];
            Some(Upload { filename: a["filename"].as_str()?.to_owned(), url: a["url"].as_str()?.to_owned(), size: a["size"].as_u64().unwrap_or(0) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_label_answers_and_uploads() {
        let raw = vec![
            serde_json::json!({ "type": 18, "id": 1, "component": { "type": 4, "custom_id": "q0", "value": "Merhaba" } }),
            serde_json::json!({ "type": 18, "id": 2, "component": { "type": 21, "custom_id": "q1", "value": "2" } }),
            serde_json::json!({ "type": 18, "id": 3, "component": { "type": 22, "custom_id": "q2", "values": ["0", "1"] } }),
            serde_json::json!({ "type": 18, "id": 4, "component": { "type": 23, "custom_id": "q3", "value": true } }),
            serde_json::json!({ "type": 18, "id": 5, "component": { "type": 19, "custom_id": "q4", "values": ["99"] } }),
            serde_json::json!({ "type": 1, "components": [{ "type": 4, "custom_id": "eski", "value": "x" }] }),
        ];
        let got = answers(&raw);
        assert_eq!(got.get("q0"), Some(&Answer::Text("Merhaba".to_owned())));
        assert_eq!(got.get("q1"), Some(&Answer::Text("2".to_owned())));
        assert_eq!(got.get("q2"), Some(&Answer::Many(vec!["0".to_owned(), "1".to_owned()])));
        assert_eq!(got.get("q3"), Some(&Answer::Flag(true)));
        assert_eq!(got.get("eski"), Some(&Answer::Text("x".to_owned())));
        let resolved = serde_json::json!({ "attachments": { "99": { "filename": "cv.pdf", "url": "https://cdn/x", "size": 12 } } });
        let files = uploads(Some(&resolved), &["99".to_owned(), "1".to_owned()]);
        assert_eq!(files, vec![Upload { filename: "cv.pdf".to_owned(), url: "https://cdn/x".to_owned(), size: 12 }]);
    }

    #[test]
    fn builds_bounded_components() {
        let long = "a".repeat(60);
        let l = label(&long, paragraph("q0", 500));
        assert_eq!(l["label"].as_str().map(|s| s.chars().count()), Some(MAX_LABEL));
        assert!(l["description"].is_string());
        let few: Vec<String> = (0..3).map(|i| format!("S{i}")).collect();
        let many: Vec<String> = (0..12).map(|i| format!("S{i}")).collect();
        assert_eq!(single_choice("c", &few)["type"], 21);
        assert_eq!(single_choice("c", &many)["type"], 3);
        assert_eq!(multi_choice("c", &few, 1)["type"], 22);
        assert_eq!(multi_choice("c", &many, 1)["max_values"], 12);
        assert_eq!(few_values(&single_choice("c", &few)), vec!["0", "1", "2"]);
    }

    /// Yamalı serenity Label'lı cevabı düşürmeden okur; eski Action Row satırları da `components`'te kalır.
    #[test]
    fn patched_serenity_reads_label_submit() -> Result<(), serde_json::Error> {
        let data: poise::serenity_prelude::ModalInteractionData = serde_json::from_value(serde_json::json!({
            "custom_id": "basvuru:form:1",
            "components": [
                { "type": 18, "id": 1, "component": { "type": 19, "id": 2, "custom_id": "q0", "values": ["5"] } },
                { "type": 1, "id": 3, "components": [{ "type": 4, "id": 4, "custom_id": "eski", "value": "x" }] }
            ],
            "resolved": { "attachments": { "5": { "id": "5", "filename": "a.png", "size": 3, "url": "https://cdn/a", "proxy_url": "https://p/a" } } }
        }))?;
        assert_eq!(data.components.len(), 1);
        assert_eq!(data.raw_components.len(), 2);
        assert_eq!(answers(&data.raw_components).get("q0"), Some(&Answer::Many(vec!["5".to_owned()])));
        assert_eq!(uploads(data.resolved.as_ref(), &["5".to_owned()]).len(), 1);
        Ok(())
    }

    fn few_values(c: &serde_json::Value) -> Vec<String> {
        c["options"].as_array().into_iter().flatten().filter_map(|o| o["value"].as_str().map(str::to_owned)).collect()
    }
}
