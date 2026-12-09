//! G15 oyunlarının kuralları (Discord'dan bağımsız, testli): mayın tarlası, günlük kelime (Wordle),
//! taş-kağıt-makas, hafıza, 2048, Othello, rumble ve metin macerası.

use crate::rand_util::{below, shuffle};

// ---------------------------------------------------------------- Mayın tarlası

pub const MINE_SIDE: usize = 5;
pub const MINES: usize = 4;

#[derive(Debug, Clone)]
pub struct Minefield {
    /// `None` = mayınlar henüz yok (ilk tıklama hep güvenli).
    mines: Option<[bool; MINE_SIDE * MINE_SIDE]>,
    pub open: [bool; MINE_SIDE * MINE_SIDE],
    pub exploded: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sweep {
    Safe,
    Boom,
    Won,
    Ignored,
}

impl Default for Minefield {
    fn default() -> Self {
        Self { mines: None, open: [false; MINE_SIDE * MINE_SIDE], exploded: None }
    }
}

fn neighbours(i: usize, side: usize) -> impl Iterator<Item = usize> {
    let (r, c) = ((i / side) as i64, (i % side) as i64);
    (-1..=1).flat_map(move |dr| (-1..=1).map(move |dc| (r + dr, c + dc))).filter_map(move |(nr, nc)| {
        let ok = (nr, nc) != (r, c) && (0..side as i64).contains(&nr) && (0..side as i64).contains(&nc);
        ok.then(|| (nr as usize) * side + nc as usize)
    })
}

impl Minefield {
    /// Test için mayınları elle yerleştirir.
    pub fn with_mines(cells: &[usize]) -> Self {
        let mut mines = [false; MINE_SIDE * MINE_SIDE];
        for &i in cells {
            if let Some(m) = mines.get_mut(i) {
                *m = true;
            }
        }
        Self { mines: Some(mines), ..Self::default() }
    }

    pub fn is_mine(&self, i: usize) -> bool {
        self.mines.is_some_and(|m| m.get(i).copied().unwrap_or(false))
    }

    pub fn count(&self, i: usize) -> usize {
        neighbours(i, MINE_SIDE).filter(|n| self.is_mine(*n)).count()
    }

    pub fn reveal(&mut self, i: usize) -> Sweep {
        if i >= self.open.len() || self.open[i] || self.exploded.is_some() {
            return Sweep::Ignored;
        }
        if self.mines.is_none() {
            let mut cells: Vec<usize> = (0..self.open.len()).filter(|c| *c != i).collect();
            shuffle(&mut cells);
            *self = Self::with_mines(&cells[..MINES]);
        }
        if self.is_mine(i) {
            self.exploded = Some(i);
            return Sweep::Boom;
        }
        // Sıfırsa komşular da açılır.
        let mut stack = vec![i];
        while let Some(cell) = stack.pop() {
            if self.open[cell] {
                continue;
            }
            self.open[cell] = true;
            if self.count(cell) == 0 {
                stack.extend(neighbours(cell, MINE_SIDE).filter(|n| !self.open[*n] && !self.is_mine(*n)));
            }
        }
        if self.open.iter().filter(|o| **o).count() == self.open.len() - MINES { Sweep::Won } else { Sweep::Safe }
    }
}

// ---------------------------------------------------------------- Günlük kelime

/// Cevap listesi (5 harfli Türkçe adlar). Tahminler sözlükten denetlenmez, 5 harf yeter.
pub const WORDS: &[&str] = &[
    "KALEM", "KİTAP", "ELMAS", "BAHAR", "DENİZ", "GÜNEŞ", "ŞEKER", "BULUT", "ÇİÇEK", "ASLAN", "KÖPEK", "TAVUK", "HOROZ", "ARMUT", "KİRAZ",
    "LİMON", "KAVUN", "BİBER", "SOĞAN", "MASAL", "ŞARKI", "ORMAN", "NEHİR", "KÖPRÜ", "SOKAK", "ŞEHİR", "ASKER", "PİLOT", "TERZİ", "KASAP",
    "YAZAR", "ÇOBAN", "BALIK", "KARGA", "SERÇE", "KUMRU", "MARTI", "ZEBRA", "PANDA", "TİLKİ", "DOMUZ", "TAKSİ", "VAPUR", "ROKET", "KUTUP",
    "ÇADIR", "YATAK", "HALAT", "KAZAK", "ÇORAP", "ŞAPKA", "ÇANTA", "SAKAL", "BIYIK", "KULAK", "DUDAK", "BEYAZ", "SİYAH", "YEŞİL", "PEMBE",
    "SABAH", "AKŞAM", "ÖĞLEN", "HAFTA", "SAYGI", "SEVGİ", "HAYAL", "KORKU", "CESUR", "HIZLI", "YAVAŞ", "GÜZEL", "TATLI", "TUZLU", "BAKIR",
    "DEMİR", "ALTIN", "GÜMÜŞ", "KÖMÜR", "KUMAŞ", "KAĞIT", "KALIP", "TABAK", "KAŞIK", "BIÇAK", "ÇATAL", "FIRIN", "DOLAP", "KAPAK", "DUVAR",
    "BAHÇE", "ÇİMEN", "TOHUM", "FİDAN", "ÇAMUR", "DALGA", "KAYIK", "LİMAN", "YAYLA", "ÇAYIR", "KOVAN", "BÖCEK", "SALON", "BANYO", "SINIF",
    "SINAV", "KARNE", "TAHTA", "SİLGİ", "ZAMAN", "ROMAN", "MASKE", "KUKLA", "TOPAÇ", "BALON", "PASTA", "BÖREK", "PİLAV", "ÇORBA", "KEBAP",
    "DÖNER", "SİMİT", "AYRAN", "KAHVE", "SALÇA", "NOHUT", "HELVA", "LOKUM",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Hit,
    Near,
    Miss,
}

pub fn tr_upper(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            'i' => vec!['İ'],
            'ı' => vec!['I'],
            c => c.to_uppercase().collect(),
        })
        .collect()
}

/// Günün kelimesi (gün numarası Türkiye saatiyle).
pub fn daily_word(day: i64) -> &'static str {
    let i = usize::try_from(day.wrapping_mul(7919).rem_euclid(WORDS.len() as i64)).unwrap_or(0);
    WORDS[i]
}

/// Tahmin 5 harf mi? Büyük harfe çevrilmiş hâlini döner.
pub fn normalize_guess(raw: &str) -> Option<String> {
    let word = tr_upper(raw.trim());
    (word.chars().count() == 5 && word.chars().all(char::is_alphabetic)).then_some(word)
}

/// Klasik iki geçişli puanlama (tekrar eden harfler doğru sayılır).
pub fn score(guess: &str, answer: &str) -> [Mark; 5] {
    let g: Vec<char> = guess.chars().collect();
    let mut a: Vec<Option<char>> = answer.chars().map(Some).collect();
    let mut marks = [Mark::Miss; 5];
    for i in 0..5.min(g.len()).min(a.len()) {
        if a[i] == Some(g[i]) {
            marks[i] = Mark::Hit;
            a[i] = None;
        }
    }
    for i in 0..5.min(g.len()) {
        if marks[i] == Mark::Hit {
            continue;
        }
        if let Some(slot) = a.iter_mut().find(|c| **c == Some(g[i])) {
            marks[i] = Mark::Near;
            *slot = None;
        }
    }
    marks
}

pub fn marks_line(marks: &[Mark; 5]) -> String {
    marks
        .iter()
        .map(|m| match m {
            Mark::Hit => '🟩',
            Mark::Near => '🟨',
            Mark::Miss => '⬛',
        })
        .collect()
}

// ---------------------------------------------------------------- Taş-kağıt-makas

/// 0 taş, 1 kağıt, 2 makas. `Some(true)` = a kazandı, `None` = berabere.
pub fn rps(a: u8, b: u8) -> Option<bool> {
    if a == b {
        None
    } else {
        Some((a + 3 - b) % 3 == 1)
    }
}

pub const RPS: [(&str, &str); 3] = [("🪨", "Taş"), ("📄", "Kağıt"), ("✂️", "Makas")];

// ---------------------------------------------------------------- Hafıza

pub const MEMORY_EMOJI: [&str; 8] = ["🍎", "🐱", "⚽", "🎸", "🚀", "🌵", "🍕", "💎"];

#[derive(Debug, Clone)]
pub struct Memory {
    pub cards: [usize; 16],
    pub matched: [bool; 16],
    /// Açık duran (eşleşmemiş) kartlar.
    pub shown: Vec<usize>,
    pub moves: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flip {
    First,
    Pair,
    Miss,
    Won,
    Ignored,
}

impl Memory {
    pub fn new() -> Self {
        let mut cards: [usize; 16] = std::array::from_fn(|i| i / 2);
        shuffle(&mut cards);
        Self::with(cards)
    }

    pub fn with(cards: [usize; 16]) -> Self {
        Self { cards, matched: [false; 16], shown: Vec::new(), moves: 0 }
    }

    pub fn flip(&mut self, i: usize) -> Flip {
        if i >= 16 || self.matched[i] || self.shown.contains(&i) && self.shown.len() == 1 {
            return Flip::Ignored;
        }
        // Önceki yanlış çift kapanır.
        if self.shown.len() >= 2 {
            self.shown.clear();
        }
        self.shown.push(i);
        if self.shown.len() == 1 {
            return Flip::First;
        }
        self.moves += 1;
        let (a, b) = (self.shown[0], self.shown[1]);
        if self.cards[a] == self.cards[b] {
            self.matched[a] = true;
            self.matched[b] = true;
            self.shown.clear();
            if self.matched.iter().all(|m| *m) { Flip::Won } else { Flip::Pair }
        } else {
            Flip::Miss
        }
    }
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- 2048

pub type Board2048 = [[u32; 4]; 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Bir satırı sola kaydırır; (yeni satır, kazanılan puan).
fn slide_row(row: [u32; 4]) -> ([u32; 4], u32) {
    let tiles: Vec<u32> = row.into_iter().filter(|v| *v != 0).collect();
    let mut out = Vec::with_capacity(4);
    let mut gained = 0;
    let mut i = 0;
    while i < tiles.len() {
        if i + 1 < tiles.len() && tiles[i] == tiles[i + 1] {
            out.push(tiles[i] * 2);
            gained += tiles[i] * 2;
            i += 2;
        } else {
            out.push(tiles[i]);
            i += 1;
        }
    }
    out.resize(4, 0);
    ([out[0], out[1], out[2], out[3]], gained)
}

/// Tahtayı kaydırır; (değişti mi, puan).
pub fn slide(board: &mut Board2048, dir: Dir) -> (bool, u32) {
    let before = *board;
    let mut gained = 0;
    for k in 0..4 {
        let line: [u32; 4] = match dir {
            Dir::Left => board[k],
            Dir::Right => [board[k][3], board[k][2], board[k][1], board[k][0]],
            Dir::Up => [board[0][k], board[1][k], board[2][k], board[3][k]],
            Dir::Down => [board[3][k], board[2][k], board[1][k], board[0][k]],
        };
        let (new, g) = slide_row(line);
        gained += g;
        for (j, v) in new.into_iter().enumerate() {
            match dir {
                Dir::Left => board[k][j] = v,
                Dir::Right => board[k][3 - j] = v,
                Dir::Up => board[j][k] = v,
                Dir::Down => board[3 - j][k] = v,
            }
        }
    }
    (*board != before, gained)
}

/// Boş bir kareye 2 (%90) ya da 4 koyar.
pub fn spawn(board: &mut Board2048) {
    let empty: Vec<(usize, usize)> = (0..16).map(|i| (i / 4, i % 4)).filter(|(r, c)| board[*r][*c] == 0).collect();
    if empty.is_empty() {
        return;
    }
    let (r, c) = empty[below(empty.len() as u64) as usize];
    board[r][c] = if below(10) == 0 { 4 } else { 2 };
}

pub fn can_move(board: &Board2048) -> bool {
    [Dir::Left, Dir::Right, Dir::Up, Dir::Down].into_iter().any(|d| slide(&mut board.clone(), d).0)
}

// ---------------------------------------------------------------- Othello

pub type Othello = [[u8; 8]; 8];
const DIRS: [(i32, i32); 8] = [(-1, -1), (-1, 0), (-1, 1), (0, -1), (0, 1), (1, -1), (1, 0), (1, 1)];

pub fn othello_start() -> Othello {
    let mut b = [[0u8; 8]; 8];
    b[3][3] = 2;
    b[4][4] = 2;
    b[3][4] = 1;
    b[4][3] = 1;
    b
}

/// Taşı koyunca dönecek taşlar.
pub fn flips(board: &Othello, r: usize, c: usize, me: u8) -> Vec<(usize, usize)> {
    if board[r][c] != 0 {
        return Vec::new();
    }
    let them = 3 - me;
    let mut out = Vec::new();
    for (dr, dc) in DIRS {
        let mut line = Vec::new();
        let (mut y, mut x) = (r as i32 + dr, c as i32 + dc);
        while (0..8).contains(&y) && (0..8).contains(&x) && board[y as usize][x as usize] == them {
            line.push((y as usize, x as usize));
            y += dr;
            x += dc;
        }
        if !line.is_empty() && (0..8).contains(&y) && (0..8).contains(&x) && board[y as usize][x as usize] == me {
            out.extend(line);
        }
    }
    out
}

pub fn legal_moves(board: &Othello, me: u8) -> Vec<(usize, usize)> {
    (0..64).map(|i| (i / 8, i % 8)).filter(|(r, c)| !flips(board, *r, *c, me).is_empty()).collect()
}

pub fn play(board: &mut Othello, r: usize, c: usize, me: u8) -> bool {
    let turned = flips(board, r, c, me);
    if turned.is_empty() {
        return false;
    }
    board[r][c] = me;
    for (y, x) in turned {
        board[y][x] = me;
    }
    true
}

/// Bot: köşe > kenar > en çok çeviren hamle.
pub fn othello_bot(board: &Othello, me: u8) -> Option<(usize, usize)> {
    legal_moves(board, me).into_iter().max_by_key(|(r, c)| {
        let corner = (*r == 0 || *r == 7) && (*c == 0 || *c == 7);
        let edge = *r == 0 || *r == 7 || *c == 0 || *c == 7;
        // Köşe komşusu tehlikeli: köşeyi rakibe açar.
        let risky = !corner && (*r <= 1 || *r >= 6) && (*c <= 1 || *c >= 6);
        (corner as i32) * 100 + (edge as i32) * 10 - (risky as i32) * 20 + flips(board, *r, *c, me).len() as i32
    })
}

pub fn othello_count(board: &Othello) -> (usize, usize) {
    let flat = board.iter().flatten();
    (flat.clone().filter(|v| **v == 1).count(), flat.filter(|v| **v == 2).count())
}

pub fn othello_name(r: usize, c: usize) -> String {
    format!("{}{}", char::from(b'A' + c as u8), r + 1)
}

// ---------------------------------------------------------------- Rumble

pub const RUMBLE_LINES: &[&str] = &[
    "{a}, {b}'yi muz kabuğuyla kaydırdı. 🍌",
    "{a} uzaktan bir terlik fırlattı; {b} kaçamadı. 🩴",
    "{b} ganimet sandığı sanıp mimiği açtı. {a} sadece izledi. 📦",
    "{a}, {b}'ye \"arkana bak\" dedi ve işe yaradı. 👀",
    "{b} çay demlemek için oyunu bıraktı; {a} bunu fırsat bildi. ☕",
    "{a} ile {b} düello yaptı; {b} yavaş kaldı. 🤺",
    "{b} lag yedi ve {a}'ya yenildi. 📶",
    "{a}, {b}'yi gıdıklayarak oyun dışı bıraktı. 🤭",
    "{b} kendi tuzağına düştü. {a} alkışladı. 🪤",
    "{a} yastıkla saldırdı, {b} yere serildi. 🛏️",
];

/// Turda elenecek kişi ve onu eleyen: (kazanan sırası, elenen sırası).
pub fn rumble_round(alive: usize) -> Option<(usize, usize)> {
    if alive < 2 {
        return None;
    }
    let loser = below(alive as u64) as usize;
    let mut winner = below(alive as u64 - 1) as usize;
    if winner >= loser {
        winner += 1;
    }
    Some((winner, loser))
}

// ---------------------------------------------------------------- Metin macerası

pub struct Scene {
    pub id: &'static str,
    pub text: &'static str,
    /// (düğme yazısı, sonraki sahne)
    pub choices: &'static [(&'static str, &'static str)],
    /// Son sahnede ödül (0 = kötü son).
    pub reward: i64,
}

pub const STORY_TITLE: &str = "🗺️ Kayıp Pusula";
pub const STORY: &[Scene] = &[
    Scene { id: "basla", text: "Eski bir limanda, dedenin bıraktığı haritayı açıyorsun. Harita iki yolu gösteriyor: sisli orman ya da terk edilmiş deniz feneri.", choices: &[("🌲 Ormana gir", "orman"), ("🗼 Fenere git", "fener")], reward: 0 },
    Scene { id: "orman", text: "Sis yoğunlaşıyor. Bir tilki sana bakıp yolun sağındaki patikaya koşuyor. Solda ise ışıklı bir kulübe var.", choices: &[("🦊 Tilkiyi izle", "tilki"), ("🛖 Kulübeye git", "kulube")], reward: 0 },
    Scene { id: "fener", text: "Fenerin kapısı kilitli. Yanında paslı bir anahtar ve dik bir kaya yolu var.", choices: &[("🗝️ Anahtarı dene", "fener_ic"), ("🧗 Kayalara tırman", "kaya")], reward: 0 },
    Scene { id: "tilki", text: "Tilki seni küçük bir mağaraya götürüyor. İçeride parlayan bir sandık ve uyuyan bir ayı var.", choices: &[("🤫 Sessizce sandığı al", "sandik"), ("🚶 Geri dön", "kulube")], reward: 0 },
    Scene { id: "kulube", text: "Kulübedeki yaşlı kadın sana sıcak çorba veriyor ve \"pusula fenerin tepesinde\" diyor.", choices: &[("🗼 Fenere koş", "fener"), ("😴 Biraz dinlen", "uyku")], reward: 0 },
    Scene { id: "fener_ic", text: "Anahtar döndü! Merdivenler seni fenerin tepesine çıkarıyor. Mercek arkasında altın bir pusula duruyor ama basamaklar çatırdıyor.", choices: &[("🏃 Hızlıca al ve in", "zafer"), ("🔍 Önce basamakları incele", "dikkat")], reward: 0 },
    Scene { id: "kaya", text: "Tırmanırken ayağın kaydı ve denize düştün. Neyse ki bir balıkçı seni kurtardı ama harita ıslanıp okunmaz oldu.", choices: &[], reward: 0 },
    Scene { id: "sandik", text: "Sandığı açtın: içinde pusula yok ama bir kese altın var! Ayı uyanmadan çıktın.", choices: &[], reward: 120 },
    Scene { id: "uyku", text: "Uyandığında sabah olmuştu; başka bir maceracı pusulayı çoktan bulmuştu.", choices: &[], reward: 0 },
    Scene { id: "zafer", text: "Pusulayı kaptın, basamaklar arkandan çöktü ama sen dışarıdasın. Pusula seni dedenin hazinesine götürecek!", choices: &[], reward: 250 },
    Scene { id: "dikkat", text: "Basamakları dikkatle geçtin, pusulayı aldın ve güvenle indin. Gerçek bir kâşif!", choices: &[], reward: 200 },
];

pub fn scene(id: &str) -> Option<&'static Scene> {
    STORY.iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minefield_floods_and_wins() {
        let mut m = Minefield::with_mines(&[0, 1, 5, 6]);
        assert_eq!(m.count(2), 2);
        // Sıfırlar yayılır: köşedeki mayınlar dışında her şey açılır.
        assert_eq!(m.reveal(24), Sweep::Won);
        let mut boxed = Minefield::with_mines(&[6, 8, 16, 18]);
        assert_eq!(boxed.count(12), 4);
        assert_eq!(boxed.reveal(12), Sweep::Safe);
        assert_eq!(boxed.open.iter().filter(|o| **o).count(), 1);
        assert_eq!(Minefield::with_mines(&[3]).reveal(3), Sweep::Boom);
        // İlk tıklama hiç patlamaz.
        for _ in 0..30 {
            assert_ne!(Minefield::default().reveal(12), Sweep::Boom);
        }
    }

    #[test]
    fn wordle_scoring() {
        assert!(WORDS.iter().all(|w| w.chars().count() == 5), "5 harf");
        assert_eq!(normalize_guess(" kitap "), Some("KİTAP".to_owned()));
        assert_eq!(normalize_guess("ışık"), None);
        assert_eq!(score("KALEM", "KALEM"), [Mark::Hit; 5]);
        assert_eq!(score("LAMEK", "KALEM"), [Mark::Near, Mark::Hit, Mark::Near, Mark::Hit, Mark::Near]);
        // Tekrar eden harf yalnız bir kez sayılır.
        assert_eq!(score("AAAAA", "KALEM"), [Mark::Miss, Mark::Hit, Mark::Miss, Mark::Miss, Mark::Miss]);
        assert_eq!(daily_word(20_000), daily_word(20_000));
    }

    #[test]
    fn rps_rules() {
        assert_eq!(rps(0, 2), Some(true));
        assert_eq!(rps(2, 1), Some(true));
        assert_eq!(rps(1, 0), Some(true));
        assert_eq!(rps(0, 1), Some(false));
        assert_eq!(rps(2, 2), None);
    }

    #[test]
    fn memory_pairs() {
        let mut m = Memory::with(std::array::from_fn(|i| i / 2));
        assert_eq!(m.flip(0), Flip::First);
        assert_eq!(m.flip(2), Flip::Miss);
        assert_eq!(m.flip(0), Flip::First);
        assert_eq!(m.flip(1), Flip::Pair);
        assert_eq!(m.flip(1), Flip::Ignored);
        for i in (2..16).step_by(2) {
            m.flip(i);
            let last = m.flip(i + 1);
            if i == 14 {
                assert_eq!(last, Flip::Won);
            }
        }
    }

    #[test]
    fn slides_2048() {
        let mut b = [[2, 2, 4, 0], [0; 4], [0; 4], [0; 4]];
        assert_eq!(slide(&mut b, Dir::Left), (true, 4));
        assert_eq!(b[0], [4, 4, 0, 0]);
        assert_eq!(slide(&mut b, Dir::Right), (true, 8));
        assert_eq!(b[0], [0, 0, 0, 8]);
        assert_eq!(slide(&mut b, Dir::Right), (false, 0));
        let full: Board2048 = [[2, 4, 2, 4], [4, 2, 4, 2], [2, 4, 2, 4], [4, 2, 4, 2]];
        assert!(!can_move(&full));
    }

    #[test]
    fn othello_rules() {
        let mut b = othello_start();
        assert_eq!(legal_moves(&b, 1).len(), 4);
        assert!(play(&mut b, 2, 3, 1));
        assert_eq!(othello_count(&b), (4, 1));
        assert!(!play(&mut b, 0, 0, 2));
        assert!(othello_bot(&b, 2).is_some());
        assert_eq!(othello_name(2, 3), "D3");
    }

    #[test]
    fn story_links_resolve() {
        for s in STORY {
            for (_, next) in s.choices {
                assert!(scene(next).is_some(), "{next}");
            }
        }
        assert!(scene("basla").is_some());
        assert!(rumble_round(1).is_none());
        let (w, l) = rumble_round(2).unwrap_or((0, 0));
        assert_ne!(w, l);
    }
}
