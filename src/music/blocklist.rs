//! Sunucu yöneticisinin engellediği şarkılar ve şarkıcılar (panel "muzik" sayfası, `MusicSettings`).
//!
//! Şarkı girdisi bir YouTube bağlantısı / video kimliği ya da başlıkta geçen bir ifadedir; şarkıcı girdisi
//! şarkıcının / kanalın adıdır. Eşleşme büyük-küçük harf ve Türkçe I/İ farkı gözetmez, sözcük sınırına bakar
//! ("Ece" engeli "Gece"yi engellemez).

use super::tidy::fold;

/// Panelde liste başına en fazla girdi ve girdi uzunluğu.
pub const MAX_ENTRIES: usize = 200;
pub const MAX_ENTRY_LEN: usize = 100;

/// Neden engellendi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    Song(String),
    Artist(String),
}

impl Blocked {
    /// Üyeye gösterilen açıklama.
    pub fn message(&self, title: &str) -> String {
        match self {
            Self::Song(_) => format!("🚫 **{title}** bu sunucuda engelli (yöneticiler bu şarkıyı engelledi)."),
            Self::Artist(name) => format!("🚫 **{title}** çalınamaz: **{name}** bu sunucuda engelli bir şarkıcı."),
        }
    }
}

/// Paneldeki çok satırlı metni listeye çevirir: boş satırlar ve tekrarlar atılır, uzunluk/adet sınırlanır.
pub fn parse_entries(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let entry: String = line.chars().take(MAX_ENTRY_LEN).collect();
        if !out.iter().any(|e| fold(e) == fold(&entry)) {
            out.push(entry);
        }
        if out.len() >= MAX_ENTRIES {
            break;
        }
    }
    out
}

/// YouTube bağlantısı ya da çıplak video kimliği (11 karakter).
fn video_id(entry: &str) -> Option<String> {
    super::extra::youtube_video_id(entry).or_else(|| {
        let bare = entry.len() == 11 && entry.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        bare.then(|| entry.to_owned())
    })
}

/// `needle` `hay` içinde tam sözcük(ler) olarak geçiyor mu? İkisi de `fold` edilmiş olmalı.
fn has_phrase(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    hay.match_indices(needle).any(|(i, m)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + m.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// Şarkı engelli mi? `artist`: kaynağın bildirdiği sanatçı / kanal adı (biliniyorsa).
pub fn check(songs: &[String], artists: &[String], title: &str, url: Option<&str>, artist: Option<&str>) -> Option<Blocked> {
    if songs.is_empty() && artists.is_empty() {
        return None;
    }
    let title_f = fold(title);
    let tidy_f = fold(&super::tidy::tidy(title));
    let id = url.and_then(super::extra::youtube_video_id);
    for entry in songs {
        let by_id = video_id(entry.trim()).is_some_and(|e| id.as_deref() == Some(e.as_str()));
        let phrase = fold(entry.trim());
        if by_id || has_phrase(&title_f, &phrase) || has_phrase(&tidy_f, &phrase) {
            return Some(Blocked::Song(entry.clone()));
        }
    }
    // Kanal adları "TarkanVEVO", "Tarkan - Topic" biçiminde olabilir: sonları atılır.
    let source = artist.map(|a| fold(a).trim_end_matches(" - topic").trim_end_matches("vevo").trim().to_owned());
    for entry in artists {
        let name = fold(entry.trim());
        let hit = source.as_deref().is_some_and(|s| has_phrase(s, &name)) || has_phrase(&title_f, &name);
        if hit {
            return Some(Blocked::Artist(entry.trim().to_owned()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn songs_match_by_id_or_title_phrase() {
        let songs = list(&["dQw4w9WgXcQ", "Şımarık"]);
        let url = Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(check(&songs, &[], "Rick Astley - Never Gonna Give You Up", url, None), Some(Blocked::Song("dQw4w9WgXcQ".to_owned())));
        assert!(check(&songs, &[], "TARKAN - ŞIMARIK (Official Video)", None, None).is_some());
        assert!(check(&songs, &[], "Tarkan - Kuzu Kuzu", Some("https://youtu.be/aaaaaaaaaaa"), None).is_none());
        let by_link = list(&["https://youtu.be/dQw4w9WgXcQ"]);
        assert!(check(&by_link, &[], "x", url, None).is_some());
    }

    #[test]
    fn artists_match_channel_or_title_words() {
        let artists = list(&["Tarkan", "Ece"]);
        assert_eq!(check(&[], &artists, "Şımarık", None, Some("TarkanVEVO")), Some(Blocked::Artist("Tarkan".to_owned())));
        assert!(check(&[], &artists, "TARKAN - Dudu", None, None).is_some());
        assert!(check(&[], &artists, "Şımarık", None, Some("Tarkan - Topic")).is_some());
        // Sözcük sınırı: "Gece" içinde "ece" geçse de engellenmez.
        assert!(check(&[], &artists, "Gece - Kâğıttan Kaplan", None, Some("Gece")).is_none());
        assert!(check(&[], &[], "her şey", None, None).is_none());
    }

    #[test]
    fn panel_entries_are_cleaned() {
        assert_eq!(parse_entries(" a \n\nA\nb\n"), list(&["a", "b"]));
        assert_eq!(parse_entries(&"x\n".repeat(3)), list(&["x"]));
        let many: String = (0..MAX_ENTRIES + 5).map(|i| format!("ş{i}\n")).collect();
        assert_eq!(parse_entries(&many).len(), MAX_ENTRIES);
    }
}
