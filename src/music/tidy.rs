//! Şarkı adını sadeleştirir: "(Official Music Video)", "[Official Video]", "| Official Audio", "(Resmi Klip)" gibi
//! süs eklerini atar. Sanatçı adına ve anlamlı parantezlere ("(feat. X)", "(Remix)", "(Live)") dokunmaz.
//!
//! Kart, sıra listesi, "şimdi çalıyor" ve duyurular sıraya giren her şarkının adını buradan geçmiş haliyle gösterir
//! (`Shared::push`).

/// Yalnızca bunlardan oluşan bir parantez / ek atılır. `fold` edilmiş biçimde yazılır (ı → i, küçük harf).
const NOISE: &[&str] = &[
    "official", "oficial", "officiel", "offizielles", "resmi", "music", "musik", "müzik", "video", "videosu", "videoclip", "clip", "klip",
    "klibi", "audio", "lyric", "lyrics", "sözleri", "sözler", "şarki", "visualizer", "visualiser", "hd", "hq", "4k", "8k", "uhd", "1080p",
    "720p", "mv", "m", "v", "musikvideo", "videoklip",
];

/// Ayraçsız eklerde (`" - Official Video"`, sondaki `"Official Video"`) gerçek bir süs olduğunu gösteren sözcükler:
/// "India.Arie - Video" gibi şarkı adları bozulmasın diye tek başına "video" yetmez.
const STRONG: &[&str] = &["official", "oficial", "officiel", "offizielles", "resmi", "lyrics", "hd", "hq", "4k"];

/// Karşılaştırma için sadeleştirir: küçük harf, Türkçe I/İ/ı farkı yok ("RESMİ" = "resmi").
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c {
            'İ' | 'I' | 'ı' => "i".chars().collect::<Vec<_>>(),
            other => other.to_lowercase().collect(),
        })
        .filter(|c| *c != '\u{307}')
        .collect()
}

fn words(text: &str) -> Vec<String> {
    fold(text)
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | '-' | ',' | '.' | ':' | '&' | '+' | '|' | '–' | '—'))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Metin yalnızca süs sözcüklerinden mi oluşuyor?
fn all_noise(text: &str) -> bool {
    let words = words(text);
    !words.is_empty() && words.iter().all(|w| NOISE.contains(&w.as_str()))
}

/// Ayraçsız ek için: hepsi süs ve ya birden fazla sözcük ya da güçlü bir süs.
fn noise_suffix(text: &str) -> bool {
    let words = words(text);
    all_noise(text) && (words.len() > 1 || words.iter().any(|w| STRONG.contains(&w.as_str())))
}

/// Süs parantezlerini atar; diğer parantezler olduğu gibi kalır.
fn drop_brackets(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut rest = title;
    while let Some(start) = rest.find(['(', '[', '{', '【']) {
        let open = rest[start..].chars().next().unwrap_or('(');
        let close = match open {
            '[' => ']',
            '{' => '}',
            '【' => '】',
            _ => ')',
        };
        let inner_start = start + open.len_utf8();
        let inner = &rest[inner_start..];
        match inner.find(close) {
            Some(end) if all_noise(&inner[..end]) => {
                out.push_str(&rest[..start]);
                rest = &inner[end + close.len_utf8()..];
            }
            _ => {
                out.push_str(&rest[..inner_start]);
                rest = inner;
            }
        }
    }
    out.push_str(rest);
    out
}

/// "TARKAN - Şımarık (Official Music Video)" → "TARKAN - Şımarık". Temizlenince boş kalırsa adın kendisi döner.
pub fn tidy(title: &str) -> String {
    let mut text = drop_brackets(title).split_whitespace().collect::<Vec<_>>().join(" ");
    // "Şarkı | Official Video", "Şarkı - Official Audio", "Şarkı // Lyrics"
    loop {
        let cut = [" | ", " // ", " - ", " – ", " — ", "|"]
            .iter()
            .filter_map(|sep| text.rfind(sep).map(|i| (i, sep.len())))
            .max_by_key(|(i, _)| *i);
        match cut {
            Some((i, len)) if noise_suffix(&text[i + len..]) && !text[..i].trim().is_empty() => text.truncate(i),
            _ => break,
        }
    }
    // Ayraçsız sondaki süs: "Kuzu Kuzu Official Video". Yalnızca "official / resmi" içeriyorsa atılır.
    let parts: Vec<&str> = text.split(' ').collect();
    let tail = parts.iter().rev().take_while(|w| all_noise(w)).count();
    if tail > 0 && tail < parts.len() {
        let suffix = parts[parts.len() - tail..].join(" ");
        let marked = words(&suffix).iter().any(|w| matches!(w.as_str(), "official" | "oficial" | "officiel" | "resmi"));
        if marked && noise_suffix(&suffix) {
            text = parts[..parts.len() - tail].join(" ");
        }
    }
    let text = text.trim().trim_end_matches(['-', '|', '/', '–', '—', ':', ',']).trim().to_owned();
    if text.is_empty() {
        title.trim().to_owned()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_is_removed() {
        let cases = [
            ("TARKAN - Şımarık (Official Music Video)", "TARKAN - Şımarık"),
            ("Sezen Aksu - Gülümse [Official Video]", "Sezen Aksu - Gülümse"),
            ("Adele - Hello (Official Audio)", "Adele - Hello"),
            ("Duman - Bu Akşam (Lyric Video)", "Duman - Bu Akşam"),
            ("Mabel Matiz - Antidepresan | Official Video", "Mabel Matiz - Antidepresan"),
            ("Manga - Dünyanın Sonuna Doğmuşum (Video Clip)", "Manga - Dünyanın Sonuna Doğmuşum"),
            ("Hadise - Prenses (Resmi Video)", "Hadise - Prenses"),
            ("Hadise - Prenses (RESMİ KLİP)", "Hadise - Prenses"),
            ("Song Name - Official Audio", "Song Name"),
            ("Artist - Song (Official Video) [HD]", "Artist - Song"),
            ("Artist - Song (Official 4K Video)", "Artist - Song"),
            ("Tarkan Kuzu Kuzu Official Video", "Tarkan Kuzu Kuzu"),
            ("Artist - Song (Şarkı Sözleri)", "Artist - Song"),
            ("Artist - Song 【MV】", "Artist - Song"),
        ];
        for (raw, want) in cases {
            assert_eq!(tidy(raw), want, "{raw}");
        }
    }

    #[test]
    fn meaningful_parts_stay() {
        let cases = [
            "Calvin Harris - Summer (feat. Ellie Goulding)",
            "Daft Punk - One More Time (Remix)",
            "Queen - Bohemian Rhapsody (Live Aid 1985)",
            "India.Arie - Video",
            "The Buggles - Video Killed the Radio Star",
            "Güneş",
            "Shadow of the Day",
            "Sezen Aksu - Hadi Bakalım (Akustik)",
            "Mor ve Ötesi - Bir Derdim Var | Gece Konseri",
        ];
        for raw in cases {
            assert_eq!(tidy(raw), raw, "{raw}");
        }
        assert_eq!(tidy("Artist - Song (feat. X) [Official Video]"), "Artist - Song (feat. X)");
        assert_eq!(tidy("Song (Official Remix)"), "Song (Official Remix)");
    }

    #[test]
    fn empty_result_keeps_original() {
        assert_eq!(tidy("(Official Video)"), "(Official Video)");
        assert_eq!(tidy("  "), "");
    }

    #[test]
    fn fold_ignores_turkish_dotted_i() {
        assert_eq!(fold("RESMİ Klİp"), "resmi klip");
        assert_eq!(fold("Işık"), "işik");
    }
}
