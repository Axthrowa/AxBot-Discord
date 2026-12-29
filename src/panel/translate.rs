//! Sayfa gövdesini İngilizceye çevirir. Panel sayfaları Türkçe yazılmıştır; oturum dili İngilizceyse
//! bitmiş HTML'deki metin düğümleri ve `placeholder` / `title` / `aria-label` / `data-confirm` değerleri
//! `locales/panel-en.json` sözlüğünden (Türkçe metin → İngilizce) değiştirilir.
//! `{}` / `{ad}` içeren anahtarlar kalıptır: aradaki değer olduğu gibi taşınır.
//! `<script>`, `<style>` ve `<textarea>` içine dokunulmaz (kayıtlı metin değişmesin).
//!
//! shortcut: tam eşleşen metin düğümü çevrilir; cümle ortasına `<b>` gibi etiket giren metinler
//! parça parça çevrilir. Sayfalar şemaya taşındıkça metinler anahtarlı i18n'e geçmeli.

use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;

use crate::web::escape;

struct Dictionary {
    exact: HashMap<String, String>,
    /// (kalıp, İngilizce parçalar, sıkı mı). Sıkı kalıpta yakalanan değer ya harfsiz ya sözlükte olmalı:
    /// "Üye {}" gibi kısa kalıplar "Üye sunucuya katıldığında"yı yarım çevirmesin.
    patterns: Vec<(Regex, Vec<String>, bool)>,
}

static EN: LazyLock<Dictionary> = LazyLock::new(|| {
    let raw: HashMap<String, String> = serde_json::from_str(include_str!("../../locales/panel-en.json")).unwrap_or_default();
    let placeholder = match Regex::new(r"\{[^}]*\}") {
        Ok(re) => re,
        Err(e) => {
            // Sabit kalıp; derlenmezse panel Türkçe kalır, sayfa yine açılır.
            tracing::error!(error = %e, "Panel çeviri kalıbı derlenemedi; çeviri kapalı");
            return Dictionary { exact: HashMap::new(), patterns: Vec::new() };
        }
    };
    let mut exact = HashMap::new();
    let mut patterns = Vec::new();
    for (tr, en) in raw {
        let tr = squash(&tr);
        if !placeholder.is_match(&tr) {
            exact.insert(tr, en);
            continue;
        }
        // "{} üye" → ^(.+?) üye$ ; İngilizce metin parçalara bölünür, aralara yakalananlar sırayla girer.
        let mut re = String::from("^");
        let mut last = 0;
        for m in placeholder.find_iter(&tr) {
            re.push_str(&regex::escape(&tr[last..m.start()]));
            re.push_str("(.+?)");
            last = m.end();
        }
        re.push_str(&regex::escape(&tr[last..]));
        re.push('$');
        if let Ok(re) = Regex::new(&re) {
            let strict = placeholder.replace_all(&tr, "").chars().filter(|c| c.is_alphanumeric()).count() < 6;
            patterns.push((re, placeholder.split(&en).map(str::to_owned).collect(), strict));
        }
    }
    // En özel kalıp önce denensin ("{h}s {m}dk", "{m}dk"dan önce): sabit metni uzun olan önde.
    patterns.sort_by_key(|(re, _, _): &(Regex, Vec<String>, bool)| std::cmp::Reverse(re.as_str().replace("(.+?)", "").len()));
    // Modül ve alan adları tek kaynaktan (`modules.rs` + `locales/en.json`); kartlarda emojiyle birlikte de geçer.
    let en = crate::i18n::Lang::En;
    for m in crate::modules::MODULES {
        let name = crate::i18n::t(en, &format!("modules.{}", m.slug), &[]);
        exact.insert(format!("{} {}", m.icon, m.name), format!("{} {name}", m.icon));
        exact.insert(m.name.to_owned(), name);
    }
    for (key, icon, tr) in crate::modules::AREAS {
        let name = crate::i18n::t(en, &format!("area.{key}"), &[]);
        exact.insert(format!("{icon} {tr}"), format!("{icon} {name}"));
        exact.insert((*tr).to_owned(), name);
    }
    Dictionary { exact, patterns }
});

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

/// Boşluk dizilerini tek boşluğa indirir (kaynakta satır kırılan metinler de eşleşsin).
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Tek bir metni çevirir; sözlükte yoksa `None`. `<code>` sonrası ". Boş bırakırsan…" gibi
/// noktalamayla başlayan parçada baştaki noktalama korunur, kalanı çevrilir.
fn lookup(text: &str) -> Option<String> {
    let text = squash(text);
    lookup_exact(&text).or_else(|| {
        let rest = text.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '{' && c != '@' && c != '#');
        (rest.len() < text.len() && !rest.is_empty()).then(|| lookup_exact(rest)).flatten().map(|en| format!("{}{en}", &text[..text.len() - rest.len()]))
    })
}

fn lookup_exact(text: &str) -> Option<String> {
    let dict = &*EN;
    if let Some(en) = dict.exact.get(text) {
        return Some(en.clone());
    }
    dict.patterns.iter().find_map(|(re, parts, strict)| {
        let caps = re.captures(text)?;
        if *strict && caps.iter().skip(1).flatten().any(|v| v.as_str().chars().any(char::is_alphabetic) && !dict.exact.contains_key(v.as_str())) {
            return None;
        }
        let mut out = String::new();
        for (i, part) in parts.iter().enumerate() {
            out.push_str(part);
            // Yakalanan değer de sözlükte olabilir ("{action} →" içindeki "Ayarla").
            if let Some(value) = caps.get(i + 1) {
                out.push_str(dict.exact.get(value.as_str()).map_or(value.as_str(), String::as_str));
            }
        }
        Some(out)
    })
}

/// Kaçışlı HTML parçasını (baş/son boşlukları koruyarak) çevirir.
fn translate_text(html: &str) -> Option<String> {
    let core = html.trim();
    if core.is_empty() || !core.chars().any(char::is_alphabetic) {
        return None;
    }
    let en = escape(&lookup(&unescape(core))?);
    let start = html.len() - html.trim_start().len();
    Some(format!("{}{en}{}", &html[..start], &html[start + core.len()..]))
}

static ATTR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"\b(placeholder|title|aria-label|data-confirm)="([^"]*)""#)
        .inspect_err(|e| tracing::error!(error = %e, "Panel öznitelik kalıbı derlenemedi; öznitelikler çevrilmez"))
        .ok()
});

fn translate_tag(tag: &str) -> String {
    let Some(attr) = ATTR.as_ref() else { return tag.to_owned() };
    attr.replace_all(tag, |c: &regex::Captures| match translate_text(&c[2]) {
        Some(en) => format!("{}=\"{en}\"", &c[1]),
        None => c[0].to_owned(),
    })
    .into_owned()
}

/// Sayfa dışında dönen tek satır (JSON cevabı) oturumun dilinde; sözlükte yoksa Türkçe kalır.
pub fn line(lang: crate::i18n::Lang, text: &str) -> String {
    match lang {
        crate::i18n::Lang::En => lookup(text).unwrap_or_else(|| text.to_owned()),
        crate::i18n::Lang::Tr => text.to_owned(),
    }
}

/// Bütün sayfayı çevirir.
pub fn page(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + html.len() / 8);
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        let text = &rest[..open];
        out.push_str(&translate_text(text).unwrap_or_else(|| text.to_owned()));
        rest = &rest[open..];
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[..=close];
        out.push_str(&translate_tag(tag));
        rest = &rest[close + 1..];
        // Ham içerikli etiketler: kapanışına kadar olduğu gibi kopyala.
        let name: String = tag[1..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        if matches!(name.as_str(), "script" | "style" | "textarea") {
            let end = rest.to_ascii_lowercase().find(&format!("</{name}")).unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::page;

    #[test]
    fn translates_text_attributes_and_patterns() {
        assert_eq!(page("<h2>🛡️ Moderasyon ve güvenlik</h2>"), "<h2>🛡️ Moderation &amp; safety</h2>");
        assert_eq!(page("<span>Ayarla →</span><b>2s 5dk</b>"), "<span>Set up →</span><b>2h 5m</b>");
        let html = "<h2> Kanal </h2><input placeholder=\"Boşsa rolün adı\"><p>5 üye</p><button>Kaydet</button>";
        assert_eq!(page(html), "<h2> Channel </h2><input placeholder=\"The role&#39;s name if empty\"><p>5 members</p><button>Save</button>");
    }

    #[test]
    fn short_patterns_do_not_half_translate_sentences() {
        assert_eq!(page("<p>Üye 123</p>"), "<p>Member 123</p>");
        assert_eq!(page("<p>Üye sunucuya katıldı, bilinmiyor</p>"), "<p>Üye sunucuya katıldı, bilinmiyor</p>");
        assert_eq!(page("<p>Kanal yok oldu bilinmiyor</p>"), "<p>Kanal yok oldu bilinmiyor</p>");
    }

    #[test]
    fn leaves_saved_text_scripts_and_unknown_text() {
        let html = "<textarea>Kaydet</textarea><script>var a = \"Kaydet\";</script><p>Bilinmeyen metin</p>";
        assert_eq!(page(html), html);
    }

    #[test]
    fn every_entry_is_a_real_translation() -> Result<(), serde_json::Error> {
        let raw: std::collections::HashMap<String, String> = serde_json::from_str(include_str!("../../locales/panel-en.json"))?;
        assert!(raw.len() > 900);
        for (tr, en) in raw {
            assert!(!en.trim().is_empty(), "{tr}");
        }
        Ok(())
    }
}
