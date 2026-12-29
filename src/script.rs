//! Script motoru: özel komut, otomatik cevap ve otomasyon metinleri için tek şablon dili.
//!
//! Sözdizimi `{ad}` ya da `{ad:argüman}`; içe içe yazılabilir. Bilinmeyen `{…}` olduğu gibi kalır.
//! - Değişkenler: çağıran verir (`{kullanıcı}`, `{isim}`, `{kanal}`…); `{1}`…`{9}` ve `{argümanlar}` argümanlardır.
//! - `{saat}` (0-23) ve `{gün}` (pazartesi…pazar): Türkiye saati; `{eğer:{saat}<12|Günaydın|İyi günler}` gibi.
//! - `{rastgele:a|b|c}` · `{sayı:1-100}` · `{küçük:…}` · `{büyük:…}`
//! - `{ata:ad=değer}` (çıktı vermez) ve `{$ad}`: yalnızca bu çalışmada geçerli değişken.
//! - `{sayaç:ad}` bir artırıp gösterir, `{sayaç-oku:ad}` gösterir, `{sayaç-sıfırla:ad}` sıfırlar: sunucuda kalıcıdır (Redis).
//! - `{eğer:SOL==SAĞ|doğruysa|yanlışsa}`; karşılaştırma `==` `!=` `>` `<` `>=` `<=` ya da `~` (içinde geçer).
//!   İki taraf da sayıysa sayı olarak karşılaştırılır.
//!
//! Güvenlik: üyenin yazdığı metin (argümanlar, mesaj) hiçbir zaman şablon olarak yeniden işlenmez; işlem sayısı,
//! iç içe derinlik, çıktı uzunluğu ve sayaç sayısı sınırlıdır (döngü yok, bu yüzden süre de sınırlıdır).

use std::collections::HashMap;

use poise::serenity_prelude::GuildId;
use redis::aio::ConnectionManager;
use tracing::warn;

use crate::games::hangman::{tr_lower, tr_upper_char};

const MAX_OPS: usize = 200;
const MAX_DEPTH: usize = 8;
pub const MAX_OUTPUT: usize = 2000;
/// Sunucu başına en fazla sayaç.
const MAX_COUNTERS: usize = 100;
const NAME_MAX: usize = 32;
const RANGE_MAX: i64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Add(i64),
    Set,
}

pub struct Script<'a> {
    vars: &'a [(&'a str, String)],
    args: &'a [String],
    pick: &'a (dyn Fn(usize) -> usize + Sync),
    counters: HashMap<String, i64>,
    changes: HashMap<String, Change>,
    locals: HashMap<String, String>,
    ops: usize,
}

impl<'a> Script<'a> {
    /// `pick(n)`: 0..n arası rastgele sayı (testlerde sabit verilir).
    pub fn new(vars: &'a [(&'a str, String)], args: &'a [String], pick: &'a (dyn Fn(usize) -> usize + Sync)) -> Self {
        Self { vars, args, pick, counters: HashMap::new(), changes: HashMap::new(), locals: HashMap::new(), ops: 0 }
    }

    pub fn render(&mut self, template: &str) -> String {
        let mut out = self.render_at(template, 0);
        if out.chars().count() > MAX_OUTPUT {
            out = out.chars().take(MAX_OUTPUT).collect();
        }
        out
    }

    fn render_at(&mut self, src: &str, depth: usize) -> String {
        let mut out = String::new();
        let mut rest = src;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let tail = &rest[start..];
            let Some(end) = closing(tail) else {
                out.push_str(tail);
                return out;
            };
            let inner = &tail[1..end];
            match self.eval(inner, depth + 1) {
                Some(value) => out.push_str(&value),
                None => out.push_str(&tail[..=end]),
            }
            rest = &tail[end + 1..];
            if out.len() > MAX_OUTPUT * 4 {
                return out;
            }
        }
        out.push_str(rest);
        out
    }

    fn eval(&mut self, inner: &str, depth: usize) -> Option<String> {
        self.ops += 1;
        if self.ops > MAX_OPS || depth > MAX_DEPTH {
            return Some(String::new());
        }
        let (name, arg) = match split_top(inner, ':', 2).as_slice() {
            [name, arg] => (name.trim(), Some(*arg)),
            _ => (inner.trim(), None),
        };
        let Some(arg) = arg else { return self.variable(name) };
        let value = match name {
            "rastgele" | "random" => {
                let parts = split_top(arg, '|', usize::MAX);
                let chosen = parts[(self.pick)(parts.len()).min(parts.len() - 1)];
                self.render_at(chosen, depth)
            }
            "sayı" | "sayi" | "number" => {
                let range = self.render_at(arg, depth);
                let (low, high) = parse_range(&range)?;
                let span = usize::try_from(high - low + 1).ok()?;
                (low + i64::try_from((self.pick)(span)).ok()?).to_string()
            }
            "küçük" | "kucuk" | "lower" => tr_lower(&self.render_at(arg, depth)),
            "büyük" | "buyuk" | "upper" => self.render_at(arg, depth).chars().map(tr_upper_char).collect(),
            "ata" | "set" => {
                let raw = self.render_at(arg, depth);
                let (key, value) = raw.split_once('=')?;
                let key = clean_name(key)?;
                if self.locals.len() < 50 || self.locals.contains_key(&key) {
                    self.locals.insert(key, value.trim().chars().take(MAX_OUTPUT).collect());
                }
                String::new()
            }
            "sayaç" | "sayac" | "counter" => {
                let key = clean_name(&self.render_at(arg, depth))?;
                self.bump(&key, 1).map_or_else(|| "⚠️ sayaç sınırı".to_owned(), |v| v.to_string())
            }
            "sayaç-oku" | "sayac-oku" | "counter-get" => {
                let key = clean_name(&self.render_at(arg, depth))?;
                self.counters.get(&key).copied().unwrap_or(0).to_string()
            }
            "sayaç-sıfırla" | "sayac-sifirla" | "counter-reset" => {
                let key = clean_name(&self.render_at(arg, depth))?;
                if self.counters.contains_key(&key) || self.counters.len() < MAX_COUNTERS {
                    self.counters.insert(key.clone(), 0);
                    self.changes.insert(key, Change::Set);
                }
                String::new()
            }
            "eğer" | "eger" | "if" => {
                let parts = split_top(arg, '|', 3);
                // Karşılaştırma işareti şablonda aranır, üyenin yazdığı metinde değil: yoksa `a!=b` yazan koşulu geçerdi.
                let holds = match operator(parts[0]) {
                    Some((at, op)) => {
                        let (left, right) = (self.render_at(&parts[0][..at], depth), self.render_at(&parts[0][at + op.len()..], depth));
                        compare(left.trim(), op, right.trim())
                    }
                    // İşaret yoksa: boş değilse doğru.
                    None => !self.render_at(parts[0], depth).trim().is_empty(),
                };
                let chosen = if holds { parts.get(1) } else { parts.get(2) };
                chosen.map(|part| self.render_at(part, depth)).unwrap_or_default()
            }
            _ => return None,
        };
        Some(value)
    }

    fn variable(&self, name: &str) -> Option<String> {
        if let Some(local) = name.strip_prefix('$') {
            return Some(self.locals.get(&clean_name(local)?).cloned().unwrap_or_default());
        }
        if let Ok(n @ 1..=9) = name.parse::<usize>() {
            return Some(self.args.get(n - 1).cloned().unwrap_or_default());
        }
        if matches!(name, "argümanlar" | "argumanlar" | "args") {
            return Some(self.args.join(" "));
        }
        if let Some((_, value)) = self.vars.iter().find(|(key, _)| *key == name) {
            return Some(value.clone());
        }
        clock(name, chrono::Utc::now().timestamp())
    }

    /// Sayacı artırır; sunucu sınırı doluysa yeni sayaç açılmaz.
    fn bump(&mut self, key: &str, by: i64) -> Option<i64> {
        if !self.counters.contains_key(key) && self.counters.len() >= MAX_COUNTERS {
            return None;
        }
        let value = self.counters.entry(key.to_owned()).or_insert(0);
        *value = value.saturating_add(by);
        let change = match self.changes.get(key) {
            Some(Change::Set) => Change::Set,
            Some(Change::Add(n)) => Change::Add(n + by),
            None => Change::Add(by),
        };
        self.changes.insert(key.to_owned(), change);
        Some(*value)
    }
}

/// `{` ile başlayan metinde eşleşen `}` konumu.
fn closing(tail: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in tail.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Süslü parantez dışındaki `sep`'lerden en fazla `limit` parçaya böler.
fn split_top(src: &str, sep: char, limit: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, c) in src.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 && parts.len() + 1 < limit => {
                parts.push(&src[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&src[start..]);
    parts
}

fn clean_name(raw: &str) -> Option<String> {
    let name = tr_lower(raw.trim());
    (!name.is_empty() && name.chars().count() <= NAME_MAX && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')).then_some(name)
}

fn parse_range(raw: &str) -> Option<(i64, i64)> {
    let raw = raw.trim();
    // Eksi sayılar için ayırıcı ilk karakterden sonra aranır.
    let split = raw.char_indices().skip(1).find(|(_, c)| *c == '-').map(|(i, _)| i)?;
    let (low, high) = (raw[..split].trim().parse::<i64>().ok()?, raw[split + 1..].trim().parse::<i64>().ok()?);
    (low <= high && high - low < RANGE_MAX).then_some((low, high))
}

/// Koşuldaki süslü parantez dışı ilk karşılaştırma işareti ve yeri.
fn operator(condition: &str) -> Option<(usize, &'static str)> {
    // İki karakterliler önce: `>=`, `>` sanılmasın.
    const OPS: [&str; 7] = ["==", "!=", ">=", "<=", "~", ">", "<"];
    let mut depth = 0usize;
    for (i, c) in condition.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                if let Some(op) = OPS.iter().find(|op| condition[i..].starts_with(**op)) {
                    return Some((i, op));
                }
            }
            _ => {}
        }
    }
    None
}

fn compare(left: &str, op: &str, right: &str) -> bool {
    let numbers = left.parse::<f64>().ok().zip(right.parse::<f64>().ok());
    match (op, numbers) {
        ("==", Some((a, b))) => (a - b).abs() < f64::EPSILON,
        ("!=", Some((a, b))) => (a - b).abs() >= f64::EPSILON,
        (">", Some((a, b))) => a > b,
        ("<", Some((a, b))) => a < b,
        (">=", Some((a, b))) => a >= b,
        ("<=", Some((a, b))) => a <= b,
        ("==", None) => tr_lower(left) == tr_lower(right),
        ("!=", None) => tr_lower(left) != tr_lower(right),
        ("~", _) => tr_lower(left).contains(&tr_lower(right)),
        _ => false,
    }
}

fn counters_key(guild_id: GuildId) -> String {
    format!("script:sayac:{guild_id}")
}

/// Şablonu çalıştırır; sayaç kullanıyorsa sayaçları Redis'ten okur ve değişiklikleri yazar.
pub async fn run(redis: &ConnectionManager, guild_id: GuildId, template: &str, vars: &[(&str, String)], args: &[String]) -> String {
    let pick = |n: usize| usize::try_from(crate::rand_util::below(n as u64)).unwrap_or(0);
    let mut script = Script::new(vars, args, &pick);
    let uses_counters = ["{sayaç", "{sayac", "{counter"].iter().any(|t| template.contains(t));
    let mut conn = redis.clone();
    if uses_counters {
        match redis::cmd("HGETALL").arg(counters_key(guild_id)).query_async::<HashMap<String, i64>>(&mut conn).await {
            Ok(counters) => script.counters = counters,
            Err(e) => warn!(guild = %guild_id, error = %e, "Script sayaçları okunamadı"),
        }
    }
    let out = script.render(template);
    if !script.changes.is_empty() {
        let mut pipe = redis::pipe();
        for (key, change) in &script.changes {
            match change {
                Change::Add(n) => pipe.cmd("HINCRBY").arg(counters_key(guild_id)).arg(key).arg(*n).ignore(),
                Change::Set => pipe.cmd("HSET").arg(counters_key(guild_id)).arg(key).arg(script.counters.get(key).copied().unwrap_or(0)).ignore(),
            };
        }
        if let Err(e) = pipe.query_async::<()>(&mut conn).await {
            warn!(guild = %guild_id, error = %e, "Script sayaçları yazılamadı");
        }
    }
    out
}

/// `{saat}` / `{gün}`: Türkiye saatiyle (UTC+3).
fn clock(name: &str, unix: i64) -> Option<String> {
    use chrono::Datelike as _;
    let local = chrono::DateTime::from_timestamp(unix + crate::tz::TURKEY_OFFSET_SECS, 0)?;
    match name {
        "saat" | "hour" => Some(chrono::Timelike::hour(&local).to_string()),
        "gün" | "gun" | "day" => {
            let days = ["pazartesi", "salı", "çarşamba", "perşembe", "cuma", "cumartesi", "pazar"];
            days.get(usize::try_from(local.weekday().num_days_from_monday()).ok()?).map(|d| (*d).to_owned())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(template: &str, args: &[&str]) -> String {
        let vars = [("kullanıcı", "<@1>".to_owned()), ("isim", "Ali".to_owned())];
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let pick = |_: usize| 1;
        Script::new(&vars, &args, &pick).render(template)
    }

    #[test]
    fn variables_random_and_unknown() {
        assert_eq!(render("Selam {kullanıcı} ({isim})", &[]), "Selam <@1> (Ali)");
        assert_eq!(render("{rastgele:a|b|c}", &[]), "b");
        assert_eq!(render("{sayı:1-6}", &[]), "2");
        assert_eq!(render("{sayı:-5--3}", &[]), "-4");
        assert_eq!(render("{bilinmez} {x:y}", &[]), "{bilinmez} {x:y}");
        assert_eq!(render("{1} ve {argümanlar}", &["a", "b"]), "a ve a b");
        assert_eq!(render("{büyük:{isim}}", &[]), "ALİ");
    }

    #[test]
    fn clock_variables() {
        // 2026-12-07 06:00 UTC = Pazartesi 09:00 Türkiye.
        let unix = 1_796_623_200;
        assert_eq!(clock("saat", unix).as_deref(), Some("9"));
        assert_eq!(clock("gün", unix).as_deref(), Some("pazartesi"));
        assert_eq!(clock("yok", unix), None);
    }

    #[test]
    fn conditions_and_locals() {
        assert_eq!(render("{eğer:{1}==evet|tamam|olmaz}", &["Evet"]), "tamam");
        assert_eq!(render("{eğer:{1}>10|büyük|küçük}", &["9"]), "küçük");
        assert_eq!(render("{eğer:{1}~kedi|miyav}", &["siyah kedi"]), "miyav");
        assert_eq!(render("{eğer:{1}~kedi|miyav}", &["köpek"]), "");
        assert_eq!(render("{ata:x={isim}!}{$x} {$x}", &[]), "Ali! Ali!");
        // İç içe: seçenek içinde koşul.
        assert_eq!(render("{rastgele:a|{eğer:1<2|evet|hayır}}", &[]), "evet");
    }

    #[test]
    fn user_text_is_never_evaluated() {
        assert_eq!(render("{1}", &["{isim}"]), "{isim}");
        assert_eq!(render("{ata:x={1}}{$x}", &["{sayaç:y}"]), "{sayaç:y}");
        assert_eq!(render("{eğer:{1}|a|b}", &["{x}|y"]), "a");
        // Üyenin yazdığı karşılaştırma işareti koşulu değiştirmez.
        assert_eq!(render("{eğer:{1}==gizli|sır|yok}", &["a!=b"]), "yok");
        assert_eq!(render("{eğer:{1}==a!=b|evet|hayır}", &["a!=b"]), "evet");
        assert_eq!(render("{eğer:{1}>=5|çok|az}", &["5"]), "çok");
    }

    #[test]
    fn counters_and_limits() {
        let pick = |_: usize| 0;
        let mut script = Script::new(&[], &[], &pick);
        script.counters.insert("giris".to_owned(), 4);
        assert_eq!(script.render("{sayaç:giris} {sayaç:Giris} {sayaç-oku:giris}"), "5 6 6");
        assert_eq!(script.changes.get("giris"), Some(&Change::Add(2)));
        assert_eq!(script.render("{sayaç-sıfırla:giris}{sayaç:giris}"), "1");
        assert_eq!(script.changes.get("giris"), Some(&Change::Set));
        assert_eq!(script.render("{sayaç:kötü isim}"), "{sayaç:kötü isim}");

        // İşlem sınırı: 300 değişken, en fazla 200'ü işlenir.
        let pick = |_: usize| 0;
        let vars = [("a", "x".to_owned())];
        let out = Script::new(&vars, &[], &pick).render(&"{a}".repeat(300));
        assert_eq!(out, "x".repeat(MAX_OPS));
        // Derinlik sınırı çökmeden durur.
        let deep = "{büyük:".repeat(20) + "a" + &"}".repeat(20);
        assert!(Script::new(&[], &[], &pick).render(&deep).len() <= 1);
        assert_eq!(render("{eğer", &[]), "{eğer");
    }

    /// README "Şablon dili" örnekleri: belge kodla birlikte doğru kalsın.
    #[test]
    fn readme_examples() {
        let pick = |_: usize| 0;
        let vars = [("kullanıcı", "<@1>".to_owned())];
        let mut script = Script::new(&vars, &[], &pick);
        script.counters.insert("karşılama".to_owned(), 41);
        assert_eq!(script.render("Hoş geldin {kullanıcı}! Bugün {sayaç:karşılama}. gelen sensin."), "Hoş geldin <@1>! Bugün 42. gelen sensin.");
        let greet = "{eğer:{1}==|Bir isim yaz: !selam <isim>|Selam {1}, {rastgele:nasılsın?|naber?|hoş geldin!}}";
        assert_eq!(render(greet, &[]), "Bir isim yaz: !selam <isim>");
        assert_eq!(render(greet, &["Ayşe"]), "Selam Ayşe, naber?");
        assert_eq!(render("Zar: {sayı:1-6} · {eğer:{sayı:1-100}>90|🎉 Şanslı gün!|Bir dahaki sefere.}", &[]), "Zar: 2 · Bir dahaki sefere.");
    }
}
