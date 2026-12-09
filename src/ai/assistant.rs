//! AxBot Asistan: doğal dilden sunucu yönetimi.
//!
//! Model yalnız JSON taslağı yazar (bir cevap metni + en fazla 8 adım). Adımlar burada sunucunun gerçek kanal / rol
//! adlarıyla eşleştirilir, bilinmeyen ya da eksik adımlar atılır. **Silme adımı yoktur.** Her yazan adım yetkili
//! onaylamadan uygulanmaz; yetkili bir adım türüne "her zaman izin ver" derse o tür sonraki planlarda sorulmaz.

use serde::Deserialize;

pub const MAX_STEPS: usize = 8;
const MAX_TEXT: usize = 1500;

/// Hızlı eylemler: hazır istekler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum QuickAction {
    #[name = "Sunucumda neler oluyor?"]
    Status,
    #[name = "Karşılama akışı kur"]
    Welcome,
    #[name = "Starboard kur"]
    Starboard,
    #[name = "Duyuru yaz ve gönder"]
    Announce,
    #[name = "Oyun topluluğu kur"]
    GamingCommunity,
    #[name = "Sık sorulanlara otomatik cevap kur"]
    Faq,
}

impl QuickAction {
    pub fn request(self) -> &'static str {
        match self {
            Self::Status => "Sunucumda son günlerde neler oluyor? Verilen sayılara bakarak kısa bir durum özeti yaz; adım önerme.",
            Self::Welcome => "Yeni gelenler için bir karşılama kanalı ve sıcak bir karşılama mesajı kur.",
            Self::Starboard => "En beğenilen mesajlar için bir starboard kanalı kur (eşik 3).",
            Self::Announce => "Sunucunun duyuru kanalına üyeleri etkinliğe davet eden kısa, samimi bir duyuru yaz ve gönder.",
            Self::GamingCommunity => "Bu sunucuyu oyun topluluğuna uygun hâle getir: takım arama ve klip kanalları, oyuncu rolü, hoş geldin mesajı.",
            Self::Faq => "Üyelerin sık sorduğu 3 soru için otomatik cevap kur (kurallar, rol nasıl alınır, yetkiliye nasıl ulaşılır).",
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DraftStep {
    CreateChannel {
        name: String,
        #[serde(default)]
        voice: bool,
        #[serde(default)]
        topic: Option<String>,
    },
    CreateRole {
        name: String,
        #[serde(default)]
        color: Option<String>,
    },
    Announce {
        channel: String,
        text: String,
    },
    Welcome {
        channel: String,
        text: String,
    },
    Starboard {
        channel: String,
        #[serde(default)]
        threshold: Option<u32>,
    },
    Autoresponse {
        trigger: String,
        response: String,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Draft {
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub steps: Vec<DraftStep>,
}

/// Uygulanabilir adım. Kanal: var olan kanalın kimliği ya da bu planda açılacak kanalın adı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Existing(u64),
    New(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    CreateChannel { name: String, voice: bool, topic: Option<String> },
    CreateRole { name: String, color: Option<String> },
    Announce { channel: Target, text: String },
    Welcome { channel: Target, text: String },
    Starboard { channel: Target, threshold: u32 },
    Autoresponse { trigger: String, response: String },
}

impl Step {
    /// "Her zaman izin ver" için tür anahtarı.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::CreateChannel { .. } => "kanal",
            Self::CreateRole { .. } => "rol",
            Self::Announce { .. } => "duyuru",
            Self::Welcome { .. } => "karsilama",
            Self::Starboard { .. } => "starboard",
            Self::Autoresponse { .. } => "otocevap",
        }
    }

    pub fn describe(&self) -> String {
        let target = |t: &Target| match t {
            Target::Existing(id) => format!("<#{id}>"),
            Target::New(name) => format!("#{name} (yeni)"),
        };
        let short = |s: &str| -> String {
            let one: String = s.replace('\n', " ").chars().take(120).collect();
            if s.chars().count() > 120 { format!("{one}…") } else { one }
        };
        match self {
            Self::CreateChannel { name, voice, .. } => format!("{} kanal aç: **{name}**", if *voice { "🔊 Ses" } else { "💬 Yazı" }),
            Self::CreateRole { name, color } => format!("🏷️ Rol oluştur: **{name}**{}", color.as_deref().map_or_else(String::new, |c| format!(" ({c})"))),
            Self::Announce { channel, text } => format!("📣 {} kanalına duyuru: “{}”", target(channel), short(text)),
            Self::Welcome { channel, text } => format!("👋 Karşılama: {} — “{}”", target(channel), short(text)),
            Self::Starboard { channel, threshold } => format!("⭐ Starboard: {} (eşik {threshold})", target(channel)),
            Self::Autoresponse { trigger, response } => format!("💬 Otomatik cevap: “{}” → “{}”", short(trigger), short(response)),
        }
    }
}

/// Modelin sistem istemi.
pub fn system(roles: &[(u64, String)], channels: &[(u64, String)], stats: &str) -> String {
    let names = |list: &[(u64, String)]| list.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ");
    format!(
        "Sen AxBot Asistan'sın: Discord sunucu yöneticisine yardım eden bir asistan. Yalnızca şu biçimde TEK bir JSON yaz, başka hiçbir şey yazma:\n\
         {{\"answer\": \"yöneticiye kısa Türkçe açıklama\", \"steps\": [ ... ]}}\n\
         Adım türleri (en fazla {MAX_STEPS}):\n\
         {{\"type\":\"create_channel\",\"name\":\"kanal-adi\",\"voice\":false,\"topic\":\"isteğe bağlı\"}}\n\
         {{\"type\":\"create_role\",\"name\":\"Rol\",\"color\":\"#3498db\"}}\n\
         {{\"type\":\"announce\",\"channel\":\"kanal-adi\",\"text\":\"duyuru metni\"}}\n\
         {{\"type\":\"welcome\",\"channel\":\"kanal-adi\",\"text\":\"karşılama metni; {{kullanıcı}} ve {{sunucu}} kullanılabilir\"}}\n\
         {{\"type\":\"starboard\",\"channel\":\"kanal-adi\",\"threshold\":3}}\n\
         {{\"type\":\"autoresponse\",\"trigger\":\"tetikleyici kelime\",\"response\":\"cevap\"}}\n\
         Kurallar: Hiçbir şeyi silme, yetki verme, yasaklama. Var olan kanalı kullanabiliyorsan yenisini açma. Kanal adı ya \
         aşağıdaki listeden biri ya da aynı planda create_channel ile açılan kanal olmalı. Soru yalnız bilgi istiyorsa steps boş kalsın.\n\
         Sunucunun kanalları: {}\nRolleri: {}\nSon 7 gün: {stats}",
        names(channels),
        names(roles)
    )
}

fn clean(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

/// Kanal adı karşılaştırması (büyük harf, `#` ve boşluk / tire önemsiz).
fn same_channel(a: &str, b: &str) -> bool {
    let norm = |s: &str| crate::games::hangman::tr_lower(s.trim().trim_start_matches('#')).replace([' ', '_'], "-");
    norm(a) == norm(b)
}

/// Taslağı sunucuya göre doğrular: bilinmeyen kanallı ya da boş adımlar atılır.
pub fn to_plan(draft: Draft, channels: &[(u64, String)]) -> (String, Vec<Step>) {
    let mut planned: Vec<String> = Vec::new();
    let mut steps = Vec::new();
    for step in draft.steps.into_iter().take(MAX_STEPS) {
        let resolve = |name: &str, planned: &[String]| -> Option<Target> {
            if let Some((id, _)) = channels.iter().find(|(_, n)| same_channel(n, name)) {
                return Some(Target::Existing(*id));
            }
            planned.iter().find(|p| same_channel(p, name)).map(|p| Target::New(p.clone()))
        };
        let step = match step {
            DraftStep::CreateChannel { name, voice, topic } => {
                let name = clean(&name, 90);
                if name.is_empty() || channels.iter().any(|(_, n)| same_channel(n, &name)) {
                    continue;
                }
                planned.push(name.clone());
                Step::CreateChannel { name, voice, topic: topic.map(|t| clean(&t, 1000)).filter(|t| !t.is_empty()) }
            }
            DraftStep::CreateRole { name, color } => {
                let name = clean(&name, 90);
                if name.is_empty() {
                    continue;
                }
                Step::CreateRole { name, color: color.filter(|c| crate::cards::parse_hex(c).is_some()) }
            }
            DraftStep::Announce { channel, text } => {
                let (Some(channel), text) = (resolve(&channel, &planned), clean(&text, MAX_TEXT)) else { continue };
                if text.is_empty() {
                    continue;
                }
                Step::Announce { channel, text }
            }
            DraftStep::Welcome { channel, text } => {
                let (Some(channel), text) = (resolve(&channel, &planned), clean(&text, MAX_TEXT)) else { continue };
                if text.is_empty() {
                    continue;
                }
                Step::Welcome { channel, text }
            }
            DraftStep::Starboard { channel, threshold } => {
                let Some(channel) = resolve(&channel, &planned) else { continue };
                Step::Starboard { channel, threshold: threshold.unwrap_or(3).clamp(1, 50) }
            }
            DraftStep::Autoresponse { trigger, response } => {
                let (trigger, response) = (clean(&trigger, 100), clean(&response, MAX_TEXT));
                if trigger.is_empty() || response.is_empty() {
                    continue;
                }
                Step::Autoresponse { trigger, response }
            }
        };
        steps.push(step);
    }
    (clean(&draft.answer, MAX_TEXT), steps)
}

/// Bütün adımlar "her zaman izin ver" listesinde mi?
pub fn pre_approved(steps: &[Step], allowed: &[String]) -> bool {
    !steps.is_empty() && steps.iter().all(|s| allowed.iter().any(|a| a == s.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channels() -> Vec<(u64, String)> {
        vec![(10, "genel".to_owned()), (11, "duyurular".to_owned())]
    }

    #[test]
    fn parses_and_resolves_steps() -> anyhow::Result<()> {
        let draft: Draft = serde_json::from_str(
            r##"{"answer":"Tamam","steps":[
                {"type":"create_channel","name":"Hoş Geldin"},
                {"type":"welcome","channel":"#hoş-geldin","text":"Selam {kullanıcı}"},
                {"type":"announce","channel":"Duyurular","text":"Etkinlik var"},
                {"type":"announce","channel":"olmayan","text":"x"},
                {"type":"create_channel","name":"genel"},
                {"type":"starboard","channel":"genel","threshold":99},
                {"type":"create_role","name":"Oyuncu","color":"mavi"}
            ]}"##,
        )?;
        let (answer, steps) = to_plan(draft, &channels());
        assert_eq!(answer, "Tamam");
        assert_eq!(steps.len(), 5, "{steps:?}");
        assert_eq!(steps[1], Step::Welcome { channel: Target::New("Hoş Geldin".to_owned()), text: "Selam {kullanıcı}".to_owned() });
        assert_eq!(steps[2], Step::Announce { channel: Target::Existing(11), text: "Etkinlik var".to_owned() });
        assert_eq!(steps[3], Step::Starboard { channel: Target::Existing(10), threshold: 50 });
        assert_eq!(steps[4], Step::CreateRole { name: "Oyuncu".to_owned(), color: None });
        Ok(())
    }

    #[test]
    fn unknown_step_types_fail_the_draft() {
        // Silme gibi bilinmeyen tür taslağı geçersiz kılar; hiçbir şey uygulanmaz.
        assert!(serde_json::from_str::<Draft>(r#"{"steps":[{"type":"delete_channel","name":"genel"}]}"#).is_err());
    }

    #[test]
    fn approval_list() {
        let steps = vec![Step::CreateRole { name: "a".to_owned(), color: None }];
        assert!(pre_approved(&steps, &["rol".to_owned()]));
        assert!(!pre_approved(&steps, &["kanal".to_owned()]));
        assert!(!pre_approved(&[], &["rol".to_owned()]));
    }
}
