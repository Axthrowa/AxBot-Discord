//! Küçük satranç motoru: tam kurallar (rok, geçerken alma, terfi, şah / mat / pat) ve alfa-beta arayan basit bot.
//! Kare: `r * 8 + c`, `r = 0` beyazın ilk sırası (1. yatay), `c = 0` a sütunu. Taş: + beyaz, - siyah;
//! 1 piyon, 2 at, 3 fil, 4 kale, 5 vezir, 6 şah.

pub const PAWN: i8 = 1;
pub const KNIGHT: i8 = 2;
pub const BISHOP: i8 = 3;
pub const ROOK: i8 = 4;
pub const QUEEN: i8 = 5;
pub const KING: i8 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move {
    pub from: usize,
    pub to: usize,
    pub promo: Option<i8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub board: [i8; 64],
    pub white: bool,
    /// Beyaz kısa, beyaz uzun, siyah kısa, siyah uzun rok hakkı.
    pub castling: [bool; 4],
    pub ep: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Playing,
    Check,
    Checkmate,
    Stalemate,
}

const KNIGHT_STEPS: [(i32, i32); 8] = [(1, 2), (2, 1), (2, -1), (1, -2), (-1, -2), (-2, -1), (-2, 1), (-1, 2)];
const KING_STEPS: [(i32, i32); 8] = [(1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1), (0, -1), (1, -1)];
const DIAG: [(i32, i32); 4] = [(1, 1), (1, -1), (-1, 1), (-1, -1)];
const LINES: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

fn at(r: i32, c: i32) -> Option<usize> {
    ((0..8).contains(&r) && (0..8).contains(&c)).then(|| (r * 8 + c) as usize)
}

fn rc(sq: usize) -> (i32, i32) {
    ((sq / 8) as i32, (sq % 8) as i32)
}

pub fn square_name(sq: usize) -> String {
    format!("{}{}", char::from(b'a' + (sq % 8) as u8), sq / 8 + 1)
}

impl Default for Position {
    fn default() -> Self {
        let back = [ROOK, KNIGHT, BISHOP, QUEEN, KING, BISHOP, KNIGHT, ROOK];
        let mut board = [0i8; 64];
        for c in 0..8 {
            board[c] = back[c];
            board[8 + c] = PAWN;
            board[48 + c] = -PAWN;
            board[56 + c] = -back[c];
        }
        Self { board, white: true, castling: [true; 4], ep: None }
    }
}

impl Position {
    fn mine(&self, piece: i8) -> bool {
        if self.white { piece > 0 } else { piece < 0 }
    }

    /// `sq` karesi `by_white` tarafından tehdit ediliyor mu?
    pub fn attacked(&self, sq: usize, by_white: bool) -> bool {
        let (r, c) = rc(sq);
        let own = |p: i8, kind: i8| p == if by_white { kind } else { -kind };
        let dir = if by_white { -1 } else { 1 };
        for dc in [-1, 1] {
            if at(r + dir, c + dc).is_some_and(|s| own(self.board[s], PAWN)) {
                return true;
            }
        }
        if KNIGHT_STEPS.iter().any(|(dr, dc)| at(r + dr, c + dc).is_some_and(|s| own(self.board[s], KNIGHT))) {
            return true;
        }
        if KING_STEPS.iter().any(|(dr, dc)| at(r + dr, c + dc).is_some_and(|s| own(self.board[s], KING))) {
            return true;
        }
        for (dirs, kinds) in [(DIAG, [BISHOP, QUEEN]), (LINES, [ROOK, QUEEN])] {
            for (dr, dc) in dirs {
                let (mut y, mut x) = (r + dr, c + dc);
                while let Some(s) = at(y, x) {
                    let p = self.board[s];
                    if p != 0 {
                        if kinds.iter().any(|k| own(p, *k)) {
                            return true;
                        }
                        break;
                    }
                    y += dr;
                    x += dc;
                }
            }
        }
        false
    }

    fn king(&self, white: bool) -> Option<usize> {
        self.board.iter().position(|p| *p == if white { KING } else { -KING })
    }

    pub fn in_check(&self) -> bool {
        self.king(self.white).is_some_and(|k| self.attacked(k, !self.white))
    }

    fn pseudo(&self) -> Vec<Move> {
        let mut out = Vec::new();
        for from in 0..64 {
            let p = self.board[from];
            if p == 0 || !self.mine(p) {
                continue;
            }
            let (r, c) = rc(from);
            let push = |to: usize, out: &mut Vec<Move>| {
                let target = self.board[to];
                if target == 0 || !self.mine(target) {
                    out.push(Move { from, to, promo: None });
                }
            };
            match p.abs() {
                PAWN => {
                    let dir = if self.white { 1 } else { -1 };
                    let start = if self.white { 1 } else { 6 };
                    let last = if self.white { 7 } else { 0 };
                    let add = |to: usize, out: &mut Vec<Move>| {
                        if rc(to).0 == last {
                            for k in [QUEEN, ROOK, BISHOP, KNIGHT] {
                                out.push(Move { from, to, promo: Some(k) });
                            }
                        } else {
                            out.push(Move { from, to, promo: None });
                        }
                    };
                    if let Some(one) = at(r + dir, c).filter(|s| self.board[*s] == 0) {
                        add(one, &mut out);
                        if r == start {
                            if let Some(two) = at(r + 2 * dir, c).filter(|s| self.board[*s] == 0) {
                                out.push(Move { from, to: two, promo: None });
                            }
                        }
                    }
                    for dc in [-1, 1] {
                        if let Some(to) = at(r + dir, c + dc) {
                            let t = self.board[to];
                            if (t != 0 && !self.mine(t)) || self.ep == Some(to) {
                                add(to, &mut out);
                            }
                        }
                    }
                }
                KNIGHT => KNIGHT_STEPS.iter().filter_map(|(dr, dc)| at(r + dr, c + dc)).for_each(|to| push(to, &mut out)),
                KING => {
                    KING_STEPS.iter().filter_map(|(dr, dc)| at(r + dr, c + dc)).for_each(|to| push(to, &mut out));
                    // Rok: araları boş, şah tehdit altında değil ve geçtiği kare tehdit altında değil.
                    let (base, rights) = if self.white { (0, [0, 1]) } else { (56, [2, 3]) };
                    if from == base + 4 && !self.attacked(from, !self.white) {
                        let rook = if self.white { ROOK } else { -ROOK };
                        if self.castling[rights[0]] && self.board[base + 7] == rook && self.board[base + 5] == 0 && self.board[base + 6] == 0 && !self.attacked(base + 5, !self.white) {
                            out.push(Move { from, to: base + 6, promo: None });
                        }
                        if self.castling[rights[1]]
                            && self.board[base] == rook
                            && self.board[base + 1] == 0
                            && self.board[base + 2] == 0
                            && self.board[base + 3] == 0
                            && !self.attacked(base + 3, !self.white)
                        {
                            out.push(Move { from, to: base + 2, promo: None });
                        }
                    }
                }
                kind => {
                    let dirs: &[(i32, i32)] = match kind {
                        BISHOP => &DIAG,
                        ROOK => &LINES,
                        _ => &[(1, 1), (1, -1), (-1, 1), (-1, -1), (1, 0), (-1, 0), (0, 1), (0, -1)],
                    };
                    for (dr, dc) in dirs {
                        let (mut y, mut x) = (r + dr, c + dc);
                        while let Some(to) = at(y, x) {
                            push(to, &mut out);
                            if self.board[to] != 0 {
                                break;
                            }
                            y += dr;
                            x += dc;
                        }
                    }
                }
            }
        }
        out
    }

    /// Hamleyi uygular (geçerliliğine bakmaz).
    pub fn apply(&self, m: Move) -> Self {
        let mut next = self.clone();
        let p = next.board[m.from];
        next.board[m.from] = 0;
        // Geçerken alma: çapraz gidip boş kareye inen piyon arkasındakini alır.
        if p.abs() == PAWN && Some(m.to) == self.ep && self.board[m.to] == 0 {
            let behind = if p > 0 { m.to - 8 } else { m.to + 8 };
            next.board[behind] = 0;
        }
        next.board[m.to] = m.promo.map_or(p, |k| if p > 0 { k } else { -k });
        if p.abs() == KING && m.from.abs_diff(m.to) == 2 {
            let (rook_from, rook_to) = if m.to > m.from { (m.from + 3, m.from + 1) } else { (m.from - 4, m.from - 1) };
            next.board[rook_to] = next.board[rook_from];
            next.board[rook_from] = 0;
        }
        next.ep = (p.abs() == PAWN && m.from.abs_diff(m.to) == 16).then(|| (m.from + m.to) / 2);
        for (i, sq) in [(0, 4), (0, 7), (1, 4), (1, 0), (2, 60), (2, 63), (3, 60), (3, 56)] {
            if m.from == sq || m.to == sq {
                next.castling[i] = false;
            }
        }
        next.white = !self.white;
        next
    }

    pub fn legal(&self) -> Vec<Move> {
        self.pseudo()
            .into_iter()
            .filter(|m| {
                let next = self.apply(*m);
                next.king(self.white).is_some_and(|k| !next.attacked(k, !self.white))
            })
            .collect()
    }

    pub fn status(&self) -> Status {
        match (self.legal().is_empty(), self.in_check()) {
            (true, true) => Status::Checkmate,
            (true, false) => Status::Stalemate,
            (false, true) => Status::Check,
            (false, false) => Status::Playing,
        }
    }
}

fn value(kind: i8) -> i32 {
    match kind {
        PAWN => 100,
        KNIGHT => 320,
        BISHOP => 330,
        ROOK => 500,
        QUEEN => 900,
        _ => 0,
    }
}

/// Sıradaki tarafa göre puan: malzeme + merkez yakınlığı.
fn evaluate(pos: &Position) -> i32 {
    let mut score = 0;
    for (sq, p) in pos.board.iter().enumerate() {
        if *p == 0 {
            continue;
        }
        let (r, c) = rc(sq);
        let centre = 6 - ((2 * r - 7).abs() + (2 * c - 7).abs()) / 2;
        let v = value(p.abs()) + if p.abs() == KING { 0 } else { centre * 3 };
        score += if *p > 0 { v } else { -v };
    }
    if pos.white { score } else { -score }
}

fn search(pos: &Position, depth: u32, mut alpha: i32, beta: i32) -> i32 {
    let moves = pos.legal();
    if moves.is_empty() {
        return if pos.in_check() { -100_000 - depth as i32 } else { 0 };
    }
    if depth == 0 {
        return evaluate(pos);
    }
    for m in moves {
        let score = -search(&pos.apply(m), depth - 1, -beta, -alpha);
        if score >= beta {
            return beta;
        }
        alpha = alpha.max(score);
    }
    alpha
}

/// Botun hamlesi (alfa-beta, `depth` yarım hamle).
pub fn best_move(pos: &Position, depth: u32) -> Option<Move> {
    let mut moves = pos.legal();
    // Almalar önce: budama daha erken olur.
    moves.sort_by_key(|m| -value(pos.board[m.to].abs()));
    let mut best: Option<Move> = None;
    let mut alpha = -1_000_000;
    for m in moves {
        let score = -search(&pos.apply(m), depth.saturating_sub(1), -1_000_000, -alpha);
        if best.is_none() || score > alpha {
            best = Some(m);
            alpha = score;
        }
    }
    best
}

/// Taşın tahta glifi.
pub fn glyph(p: i8) -> char {
    match p {
        1 => '♙',
        2 => '♘',
        3 => '♗',
        4 => '♖',
        5 => '♕',
        6 => '♔',
        -1 => '♟',
        -2 => '♞',
        -3 => '♝',
        -4 => '♜',
        -5 => '♛',
        -6 => '♚',
        _ => '·',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perft(pos: &Position, depth: u32) -> u64 {
        if depth == 0 {
            return 1;
        }
        pos.legal().iter().map(|m| perft(&pos.apply(*m), depth - 1)).sum()
    }

    #[test]
    fn perft_start_position() {
        let start = Position::default();
        assert_eq!(perft(&start, 1), 20);
        assert_eq!(perft(&start, 2), 400);
        assert_eq!(perft(&start, 3), 8_902);
    }

    #[test]
    fn perft_kiwipete() {
        // "Kiwipete": rok, geçerken alma ve terfi içeren bilinen test konumu (perft 2 = 2039).
        let rows = ["r...k..r", "p.ppqpb.", "bn..pnp.", "...PN...", ".p..P...", "..N..Q.p", "PPPBBPPP", "R...K..R"];
        let mut board = [0i8; 64];
        for (i, row) in rows.iter().enumerate() {
            for (c, ch) in row.chars().enumerate() {
                let kind = match ch.to_ascii_lowercase() {
                    'p' => PAWN,
                    'n' => KNIGHT,
                    'b' => BISHOP,
                    'r' => ROOK,
                    'q' => QUEEN,
                    'k' => KING,
                    _ => 0,
                };
                board[(7 - i) * 8 + c] = if ch.is_ascii_uppercase() { kind } else { -kind };
            }
        }
        let pos = Position { board, white: true, castling: [true; 4], ep: None };
        assert_eq!(perft(&pos, 1), 48);
        assert_eq!(perft(&pos, 2), 2_039);
    }

    #[test]
    fn fools_mate_and_bot() {
        let mut pos = Position::default();
        for (from, to) in [(13, 21), (52, 36), (14, 30)] {
            pos = pos.apply(Move { from, to, promo: None });
        }
        // Siyah vezir h4 mat eder; bot bunu bulmalı.
        let m = best_move(&pos, 2);
        assert_eq!(m, Some(Move { from: 59, to: 31, promo: None }));
        let mated = pos.apply(Move { from: 59, to: 31, promo: None });
        assert_eq!(mated.status(), Status::Checkmate);
        assert_eq!(square_name(31), "h4");
    }
}
