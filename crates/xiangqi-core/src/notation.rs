//! ICCS coordinates and position-dependent Chinese move notation.
//!
//! Red uses Chinese numerals and numbers files from `i` to `a`; Black uses
//! Arabic numerals and numbers files from `a` to `i`. Advisors and elephants
//! retain their source file even when stacked; advance/retreat distinguishes
//! them. Other pieces sharing a file are ordered towards the opponent: two
//! use 前/后, three use 前/中/后, and four or more use numeric ordinals
//! (for example 一兵 or 2卒).
//!
//! Standard notation is preferred. If two legal moves have the same standard
//! spelling, the formatter appends the source file in brackets, for example
//! `前兵进一[七]` or `前卒进1[3]`. This extension distinguishes pawns stacked
//! on several files without losing information. The parser accepts the file
//! qualifier even when it is unnecessary, and rejects ambiguous unqualified
//! notation instead of selecting a move arbitrarily.

use std::{error::Error, fmt, str::FromStr};

use crate::{Color, Move, Piece, PieceKind, Position};

/// Failures in coordinate parsing, move validation, or Chinese notation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotationError {
    /// ICCS requires exactly two lowercase file/rank pairs in `a0`..=`i9`.
    InvalidIccs(String),
    /// The move is not legal for the side to move in the supplied position.
    IllegalMove(Move),
    /// No legal move matches the supplied Chinese notation.
    UnknownNotation(String),
    /// More than one legal move matches the supplied Chinese notation.
    AmbiguousNotation(String),
}

impl fmt::Display for NotationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIccs(text) => write!(f, "invalid ICCS move: {text:?}"),
            Self::IllegalMove(mv) => write!(f, "illegal move in this position: {mv}"),
            Self::UnknownNotation(text) => write!(f, "unknown Chinese notation: {text:?}"),
            Self::AmbiguousNotation(text) => {
                write!(
                    f,
                    "ambiguous Chinese notation: {text:?}; specify the source file in brackets"
                )
            }
        }
    }
}

impl Error for NotationError {}

impl FromStr for Move {
    type Err = NotationError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // Inspect bytes only after matching the exact length. Invalid UTF-8
        // boundaries in otherwise valid Rust strings can never be sliced here.
        let [from_file, from_rank, to_file, to_rank] = text.as_bytes() else {
            return Err(NotationError::InvalidIccs(text.to_owned()));
        };
        if !(b'a'..=b'i').contains(from_file)
            || !from_rank.is_ascii_digit()
            || !(b'a'..=b'i').contains(to_file)
            || !to_rank.is_ascii_digit()
        {
            return Err(NotationError::InvalidIccs(text.to_owned()));
        }
        Ok(Self {
            from: (from_rank - b'0') * 9 + from_file - b'a',
            to: (to_rank - b'0') * 9 + to_file - b'a',
        })
    }
}

impl fmt::Display for Move {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Move has public fields: formatting must also handle manually
        // constructed out-of-board values without overflow or indexing panics.
        if self.from >= 90 || self.to >= 90 {
            return write!(f, "<invalid move {}->{}>", self.from, self.to);
        }
        write!(
            f,
            "{}{}{}{}",
            char::from(b'a' + self.from % 9),
            char::from(b'0' + self.from / 9),
            char::from(b'a' + self.to % 9),
            char::from(b'0' + self.to / 9)
        )
    }
}

impl Move {
    /// Parse exactly four lowercase ASCII ICCS characters, such as `h2e2`.
    ///
    /// This checks coordinates, not position-dependent legality. In particular,
    /// `a0a0` parses successfully but is not a legal move in any position.
    pub fn from_iccs(text: &str) -> Result<Self, NotationError> {
        text.parse()
    }

    /// Format ICCS, or an explicit diagnostic if either public field is >= 90.
    pub fn to_iccs(self) -> String {
        self.to_string()
    }
}

impl Position {
    /// Format a legal move using Chinese file notation for the side to move.
    ///
    /// Ambiguous standard spellings receive a `[source file]` suffix; see the
    /// module documentation. Illegal, wrong-side, and out-of-board moves fail.
    pub fn move_to_chinese(&self, mv: Move) -> Result<String, NotationError> {
        if mv.from >= 90 || mv.to >= 90 || !self.is_legal_move(mv) {
            return Err(NotationError::IllegalMove(mv));
        }
        let piece = self
            .piece_at(mv.from)
            .ok_or(NotationError::IllegalMove(mv))?;
        let standard = standard_notation(self, mv, piece);
        let ambiguous = self.legal_moves().into_iter().any(|other| {
            other != mv
                && self
                    .piece_at(other.from)
                    .is_some_and(|p| standard_notation(self, other, p) == standard)
        });
        if ambiguous {
            Ok(qualify(&standard, mv, piece.color))
        } else {
            Ok(standard)
        }
    }

    /// Find a legal move by matching its Chinese notation.
    ///
    /// Accepts surrounding whitespace, common traditional piece glyphs,
    /// traditional 進/後, and full-width Arabic digits. Interior whitespace is
    /// significant. A spelling matching no legal move is `UnknownNotation`;
    /// a spelling matching several is `AmbiguousNotation`.
    pub fn move_from_chinese(&self, text: &str) -> Result<Move, NotationError> {
        let normalized = normalize(text);
        let mut found = None;
        for mv in self.legal_moves() {
            let Some(piece) = self.piece_at(mv.from) else {
                continue;
            };
            let standard = standard_notation(self, mv, piece);
            if normalized == standard || normalized == qualify(&standard, mv, piece.color) {
                if found.is_some() {
                    return Err(NotationError::AmbiguousNotation(text.to_owned()));
                }
                found = Some(mv);
            }
        }
        found.ok_or_else(|| NotationError::UnknownNotation(text.to_owned()))
    }
}

fn piece_name(piece: Piece) -> char {
    match (piece.color, piece.kind) {
        (Color::Red, PieceKind::King) => '帅',
        (Color::Black, PieceKind::King) => '将',
        (Color::Red, PieceKind::Advisor) => '仕',
        (Color::Black, PieceKind::Advisor) => '士',
        (Color::Red, PieceKind::Elephant) => '相',
        (Color::Black, PieceKind::Elephant) => '象',
        (_, PieceKind::Horse) => '马',
        (_, PieceKind::Rook) => '车',
        (_, PieceKind::Cannon) => '炮',
        (Color::Red, PieceKind::Pawn) => '兵',
        (Color::Black, PieceKind::Pawn) => '卒',
    }
}

fn numeral(number: u8, color: Color) -> String {
    if color == Color::Red {
        match number {
            1 => "一",
            2 => "二",
            3 => "三",
            4 => "四",
            5 => "五",
            6 => "六",
            7 => "七",
            8 => "八",
            9 => "九",
            // Also keep composed analysis positions with ten stacked pieces
            // deterministic, even though a real game has at most five pawns.
            10 => "十",
            _ => return number.to_string(),
        }
        .to_owned()
    } else {
        number.to_string()
    }
}

fn file_number(file: u8, color: Color) -> String {
    numeral(
        match color {
            Color::Red => 9 - file,
            Color::Black => file + 1,
        },
        color,
    )
}

fn qualify(standard: &str, mv: Move, color: Color) -> String {
    format!("{standard}[{}]", file_number(mv.from % 9, color))
}

/// Call only for legal moves, so coordinates and the source piece are known.
fn standard_notation(pos: &Position, mv: Move, piece: Piece) -> String {
    let from_file = mv.from % 9;
    let from_rank = mv.from / 9;
    let to_file = mv.to % 9;
    let to_rank = mv.to / 9;
    let mut count = 0;
    let mut ahead = 0;
    for rank in 0..10 {
        if let Some(other) = pos.piece_at(rank * 9 + from_file) {
            if other.color == piece.color && other.kind == piece.kind {
                count += 1;
                if match piece.color {
                    Color::Red => rank > from_rank,
                    Color::Black => rank < from_rank,
                } {
                    ahead += 1;
                }
            }
        }
    }

    let name = piece_name(piece);
    let mut result = match count {
        _ if matches!(piece.kind, PieceKind::Advisor | PieceKind::Elephant) => {
            format!("{name}{}", file_number(from_file, piece.color))
        }
        0 | 1 => format!("{name}{}", file_number(from_file, piece.color)),
        2 => format!("{}{name}", if ahead == 0 { '前' } else { '后' }),
        3 => format!(
            "{}{name}",
            match ahead {
                0 => '前',
                1 => '中',
                _ => '后',
            }
        ),
        _ => format!("{}{name}", numeral(ahead + 1, piece.color)),
    };
    if from_rank == to_rank {
        result.push('平');
        result.push_str(&file_number(to_file, piece.color));
    } else {
        let forward = match piece.color {
            Color::Red => to_rank > from_rank,
            Color::Black => to_rank < from_rank,
        };
        result.push(if forward { '进' } else { '退' });
        if matches!(
            piece.kind,
            PieceKind::Horse | PieceKind::Elephant | PieceKind::Advisor
        ) {
            result.push_str(&file_number(to_file, piece.color));
        } else {
            result.push_str(&numeral(to_rank.abs_diff(from_rank), piece.color));
        }
    }
    result
}

fn normalize(text: &str) -> String {
    text.trim()
        .chars()
        .map(|ch| match ch {
            '帥' => '帅',
            '將' => '将',
            '馬' | '傌' => '马',
            '車' | '俥' => '车',
            '砲' => '炮',
            '進' => '进',
            '後' => '后',
            '０' => '0',
            '１' => '1',
            '２' => '2',
            '３' => '3',
            '４' => '4',
            '５' => '5',
            '６' => '6',
            '７' => '7',
            '８' => '8',
            '９' => '9',
            _ => ch,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn iccs(text: &str) -> Move {
        Move::from_iccs(text).unwrap()
    }

    // Describe fixtures from Red's perspective. For Black, rotate the whole
    // board by 180 degrees and exchange colors, preserving relative file names.
    // FEN keeps these tests independent of Position's internal representation.
    fn fixture(color: Color, pieces: &[(&str, char)]) -> Position {
        let mut board = [' '; 90];
        if !pieces.iter().any(|(_, piece)| *piece == 'K') {
            board[4] = 'K'; // e0
        }
        if !pieces.iter().any(|(_, piece)| *piece == 'k') {
            board[86] = 'k'; // f9: the kings do not face each other.
        }
        for (square, piece) in pieces {
            let sq = iccs(&format!("{square}{square}")).from;
            assert_eq!(board[usize::from(sq)], ' ', "overlapping test pieces");
            board[usize::from(sq)] = *piece;
        }
        if color == Color::Black {
            board.reverse();
            for piece in &mut board {
                *piece = if piece.is_ascii_uppercase() {
                    piece.to_ascii_lowercase()
                } else {
                    piece.to_ascii_uppercase()
                };
            }
        }
        let mut fen = String::new();
        for rank in (0..10).rev() {
            if rank != 9 {
                fen.push('/');
            }
            let mut empty = 0;
            for file in 0..9 {
                let piece = board[rank * 9 + file];
                if piece == ' ' {
                    empty += 1;
                } else {
                    if empty != 0 {
                        fen.push(char::from(b'0' + empty));
                        empty = 0;
                    }
                    fen.push(piece);
                }
            }
            if empty != 0 {
                fen.push(char::from(b'0' + empty));
            }
        }
        fen.push_str(if color == Color::Red {
            " w - - 0 1"
        } else {
            " b - - 0 1"
        });
        Position::from_fen(&fen).unwrap()
    }

    fn oriented_move(text: &str, color: Color) -> Move {
        let mv = iccs(text);
        if color == Color::Red {
            mv
        } else {
            Move {
                from: 89 - mv.from,
                to: 89 - mv.to,
            }
        }
    }

    fn oriented_text(text: &str, color: Color) -> String {
        text.chars()
            .map(|ch| {
                if color == Color::Red {
                    return ch;
                }
                match ch {
                    '帅' => '将',
                    '仕' => '士',
                    '相' => '象',
                    '兵' => '卒',
                    '一' => '1',
                    '二' => '2',
                    '三' => '3',
                    '四' => '4',
                    '五' => '5',
                    '六' => '6',
                    '七' => '7',
                    '八' => '8',
                    '九' => '9',
                    _ => ch,
                }
            })
            .collect()
    }

    fn assert_notation(pos: &Position, text: &str, expected: &str, color: Color) {
        let mv = oriented_move(text, color);
        let expected = oriented_text(expected, color);
        assert!(pos.is_legal_move(mv), "fixture move {mv} must be legal");
        assert_eq!(pos.move_to_chinese(mv).unwrap(), expected, "{mv}");
        assert_eq!(pos.move_from_chinese(&expected).unwrap(), mv, "{expected}");
    }

    fn assert_all_roundtrip(pos: &Position) {
        let mut seen = HashSet::new();
        let moves = pos.legal_moves();
        assert!(!moves.is_empty(), "fixture must exercise legal moves");
        for mv in moves {
            let text = pos.move_to_chinese(mv).unwrap();
            assert!(
                seen.insert(text.clone()),
                "duplicate canonical form: {text}"
            );
            assert_eq!(pos.move_from_chinese(&text).unwrap(), mv, "{text}");
        }
    }

    #[test]
    fn iccs_roundtrips_every_pair_of_board_squares() {
        assert_eq!(iccs("h2e2"), Move { from: 25, to: 22 });
        assert_eq!(iccs("a0i9"), Move { from: 0, to: 89 });
        for from in 0..90 {
            for to in 0..90 {
                let mv = Move { from, to };
                let text = mv.to_iccs();
                assert_eq!(text.len(), 4);
                assert_eq!(text.parse::<Move>().unwrap(), mv);
                assert_eq!(Move::from_iccs(&text).unwrap(), mv);
            }
        }
    }

    #[test]
    fn iccs_rejects_malformed_and_unicode_input_without_panicking() {
        for text in [
            "",
            "a0",
            "a0a00",
            "j0a0",
            "a:a0",
            "a0j0",
            "a0a:",
            "A0a1",
            " h2e2",
            "h2e2\n",
            "马八",
            "é1a",
            "一1",
            "\u{1f642}",
            "a\0a1",
            "ａ０ａ１",
        ] {
            assert_eq!(
                Move::from_iccs(text),
                Err(NotationError::InvalidIccs(text.to_owned())),
                "{text:?}"
            );
        }
    }

    #[test]
    fn display_handles_all_possible_public_field_values() {
        for from in 0..=u8::MAX {
            for to in [0, 89, 90, u8::MAX] {
                let mv = Move { from, to };
                let text = mv.to_string();
                if from < 90 && to < 90 {
                    assert_eq!(iccs(&text), mv);
                } else {
                    assert_eq!(text, format!("<invalid move {from}->{to}>"));
                    assert!(Move::from_iccs(&text).is_err());
                }
            }
        }
    }

    #[test]
    fn starting_cannon_and_black_reply() {
        let mut pos = Position::startpos();
        assert_notation(&pos, "h2e2", "炮二平五", Color::Red);
        assert_all_roundtrip(&pos);
        let undo = pos.make_move(iccs("h2e2")).unwrap();
        assert_eq!(pos.side_to_move(), Color::Black);
        assert_eq!(pos.move_to_chinese(iccs("b7e7")).unwrap(), "炮2平5");
        assert_eq!(pos.move_from_chinese("炮2平5").unwrap(), iccs("b7e7"));
        assert_all_roundtrip(&pos);
        pos.unmake_move(undo);
        assert_notation(&pos, "h2e2", "炮二平五", Color::Red);
    }

    #[test]
    fn all_piece_kinds_use_the_correct_file_or_distance_in_both_colors() {
        let cases = [
            ('R', "h2h5", "车二进三"),
            ('R', "h5h2", "车二退三"),
            ('R', "h2e2", "车二平五"),
            ('C', "h2h5", "炮二进三"),
            ('C', "h5h2", "炮二退三"),
            ('C', "h2e2", "炮二平五"),
            ('N', "h2g4", "马二进三"),
            ('N', "h2f3", "马二进四"),
            ('N', "h4f3", "马二退四"),
            ('N', "h4g2", "马二退三"),
            ('B', "g0e2", "相三进五"),
            ('B', "e2g0", "相五退三"),
            ('A', "f0e1", "仕四进五"),
            ('A', "e1f0", "仕五退四"),
            ('K', "e0e1", "帅五进一"),
            ('K', "e1e0", "帅五退一"),
            ('K', "e0d0", "帅五平六"),
            ('P', "e3e4", "兵五进一"),
            ('P', "e5d5", "兵五平六"),
        ];
        for color in [Color::Red, Color::Black] {
            for (piece, mv, expected) in cases {
                let pos = fixture(color, &[(&mv[..2], piece)]);
                assert_notation(&pos, mv, expected, color);
            }
        }
    }

    #[test]
    fn stacked_advisors_and_elephants_keep_file_notation_after_legal_openings() {
        // Chinese file notation keeps the source file for advisors/elephants:
        // https://www.xqbase.com/protocol/cchess_move.htm, section IV.
        let cases = [
            (
                ["f0e1", "a6a5", "e1d2", "c6c5"],
                [("d0e1", "仕六进五"), ("d2e1", "仕六退五")],
            ),
            (
                ["g0e2", "a6a5", "e2c4", "c6c5"],
                [("c0e2", "相七进五"), ("c4e2", "相七退五")],
            ),
        ];
        for color in [Color::Red, Color::Black] {
            for (opening, moves) in cases {
                let mut pos = Position::startpos();
                if color == Color::Black {
                    // Let Black start the mirrored sequence without changing
                    // the standard root or touching either tested piece's file.
                    pos.make_move(iccs("a3a4")).unwrap();
                }
                for text in opening {
                    pos.make_move(oriented_move(text, color)).unwrap();
                }
                assert_eq!(pos.side_to_move(), color);
                for (text, expected) in moves {
                    assert_notation(&pos, text, expected, color);
                }
                assert_all_roundtrip(&pos);
            }
        }
    }

    #[test]
    fn paired_pieces_are_ordered_in_their_own_attack_direction() {
        let cases = [
            ('R', "b2", "b4", "b4c4", "前车平七", "b2c2", "后车平七"),
            ('C', "b2", "b4", "b4c4", "前炮平七", "b2c2", "后炮平七"),
            ('N', "b2", "b4", "b4c6", "前马进七", "b2c4", "后马进七"),
            ('P', "b5", "b7", "b7b8", "前兵进一", "b5b6", "后兵进一"),
        ];
        for color in [Color::Red, Color::Black] {
            for (piece, back, front, front_mv, front_text, back_mv, back_text) in cases {
                let pos = fixture(color, &[(back, piece), (front, piece)]);
                assert_notation(&pos, front_mv, front_text, color);
                assert_notation(&pos, back_mv, back_text, color);
                assert_all_roundtrip(&pos);
            }
        }
    }

    #[test]
    fn three_pawns_use_front_middle_and_back() {
        for color in [Color::Red, Color::Black] {
            let pos = fixture(color, &[("b5", 'P'), ("b6", 'P'), ("b7", 'P')]);
            assert_notation(&pos, "b7c7", "前兵平七", color);
            assert_notation(&pos, "b6c6", "中兵平七", color);
            assert_notation(&pos, "b5c5", "后兵平七", color);
            assert_all_roundtrip(&pos);
        }
    }

    #[test]
    fn four_and_five_pawns_use_numeric_ordinals_from_the_front() {
        let squares = ["b9", "b8", "b7", "b6", "b5"];
        let moves = ["b9c9", "b8c8", "b7c7", "b6c6", "b5c5"];
        let names = ["一兵平七", "二兵平七", "三兵平七", "四兵平七", "五兵平七"];
        for color in [Color::Red, Color::Black] {
            for count in [4, 5] {
                let pieces: Vec<_> = squares[..count].iter().map(|sq| (*sq, 'P')).collect();
                let pos = fixture(color, &pieces);
                for i in 0..count {
                    assert_notation(&pos, moves[i], names[i], color);
                }
                assert_all_roundtrip(&pos);
            }
        }
    }

    #[test]
    fn stacked_pawns_on_multiple_files_receive_minimal_source_qualifiers() {
        for color in [Color::Red, Color::Black] {
            let pos = fixture(
                color,
                &[
                    ("a5", 'P'),
                    ("a7", 'P'),
                    ("c5", 'P'),
                    ("c7", 'P'),
                    ("e5", 'P'),
                ],
            );
            assert_notation(&pos, "a7a8", "前兵进一[九]", color);
            assert_notation(&pos, "c7c8", "前兵进一[七]", color);
            assert_notation(&pos, "a5a6", "后兵进一[九]", color);
            assert_notation(&pos, "c5c6", "后兵进一[七]", color);
            assert_notation(&pos, "a7b7", "前兵平八[九]", color);
            assert_notation(&pos, "c7b7", "前兵平八[七]", color);
            // No suffix is needed when only one legal move has this spelling.
            assert_notation(&pos, "c7d7", "前兵平六", color);
            assert_notation(&pos, "e5e6", "兵五进一", color);
            for text in ["前兵进一", "后兵进一", "前兵平八"] {
                let text = oriented_text(text, color);
                assert_eq!(
                    pos.move_from_chinese(&text),
                    Err(NotationError::AmbiguousNotation(text))
                );
            }
            let unknown = oriented_text("前兵进一[八]", color);
            assert_eq!(
                pos.move_from_chinese(&unknown),
                Err(NotationError::UnknownNotation(unknown))
            );
            assert_all_roundtrip(&pos);
        }
    }

    #[test]
    fn parser_accepts_traditional_forms_and_black_fullwidth_digits() {
        let mut pos = Position::startpos();
        for (text, mv) in [
            ("\t砲二平五\u{3000}", "h2e2"),
            ("傌二進三", "h0g2"),
            ("馬八進七", "b0c2"),
            ("俥九進一", "a0a1"),
            ("車一進一", "i0i1"),
            ("帥五進一", "e0e1"),
            ("炮二平五[二]", "h2e2"),
        ] {
            assert_eq!(pos.move_from_chinese(text).unwrap(), iccs(mv), "{text}");
        }
        pos.make_move(iccs("h2e2")).unwrap();
        for (text, mv) in [
            ("砲２平５", "b7e7"),
            ("馬８進７", "h9g7"),
            ("將５進１", "e9e8"),
        ] {
            assert_eq!(pos.move_from_chinese(text).unwrap(), iccs(mv), "{text}");
        }
        let pos = fixture(Color::Black, &[("b2", 'C'), ("b4", 'C')]);
        assert_eq!(
            pos.move_from_chinese("後砲平７[８]").unwrap(),
            oriented_move("b2c2", Color::Black)
        );
    }

    #[test]
    fn illegal_moves_and_unknown_chinese_have_distinct_errors() {
        let pos = Position::startpos();
        for mv in [
            Move { from: 90, to: 4 },
            Move { from: 4, to: 255 },
            Move { from: 255, to: 255 },
            iccs("e0e0"),
            iccs("h2g3"),
            iccs("a4a5"),
            iccs("a9a8"),
            iccs("b0d1"),
            iccs("a3a2"),
        ] {
            assert_eq!(pos.move_to_chinese(mv), Err(NotationError::IllegalMove(mv)));
        }
        // Geometrically valid movement that exposes facing kings is illegal.
        let pinned = fixture(Color::Red, &[("e0", 'K'), ("e9", 'k'), ("e5", 'R')]);
        assert_eq!(
            pinned.move_to_chinese(iccs("e5d5")),
            Err(NotationError::IllegalMove(iccs("e5d5")))
        );
        for text in [
            "",
            " ",
            "炮二平十",
            "炮二进九",
            "h2e2",
            "炮 二平五",
            "炮二平五[九]",
            "\u{1f642}",
            "é",
            "前",
            "\0炮二平五",
            "砲２平５",
            "兵九退一",
        ] {
            assert_eq!(
                pos.move_from_chinese(text),
                Err(NotationError::UnknownNotation(text.to_owned())),
                "{text:?}"
            );
        }
        let errors = [
            NotationError::InvalidIccs("坏坐标".to_owned()),
            NotationError::IllegalMove(Move { from: 255, to: 0 }),
            NotationError::UnknownNotation("未知".to_owned()),
            NotationError::AmbiguousNotation("前兵进一".to_owned()),
        ];
        for error in errors {
            let object: &dyn Error = &error;
            assert!(!object.to_string().is_empty());
            assert!(object.source().is_none());
        }
    }

    #[test]
    fn legal_play_preserves_canonical_roundtrips_for_both_sides() {
        let mut pos = Position::startpos();
        for ply in 0..24 {
            assert_all_roundtrip(&pos);
            let moves = pos.legal_moves();
            if moves.is_empty() {
                break;
            }
            let mv = moves[(ply * 17 + 7) % moves.len()];
            let before = pos.move_to_chinese(mv).unwrap();
            let undo = pos.make_move(mv).unwrap();
            pos.unmake_move(undo);
            assert_eq!(pos.move_to_chinese(mv).unwrap(), before);
            pos.make_move(mv).unwrap();
        }
    }
}
