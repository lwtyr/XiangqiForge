use std::error::Error;
use std::fmt;
use std::str::FromStr;

use crate::board::{Color, Piece, PieceKind, Position};

pub const STARTPOS_FEN: &str =
    "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FenError {
    FieldCount(usize),
    RankCount(usize),
    RankWidth { rank: usize, width: usize },
    InvalidPiece(char),
    InvalidSide(String),
    UnsupportedField { field: usize, value: String },
    InvalidHalfmoveClock(String),
    InvalidFullmoveNumber(String),
    KingCount { color: Color, count: usize },
}

impl fmt::Display for FenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FieldCount(count) => write!(f, "FEN requires 6 fields, found {count}"),
            Self::RankCount(count) => write!(f, "FEN requires 10 ranks, found {count}"),
            Self::RankWidth { rank, width } => {
                write!(f, "FEN rank {rank} requires 9 squares, found {width}")
            }
            Self::InvalidPiece(piece) => write!(f, "invalid FEN piece or digit: {piece}"),
            Self::InvalidSide(side) => write!(f, "invalid side to move: {side}"),
            Self::UnsupportedField { field, value } => {
                write!(f, "FEN field {field} must be '-', found {value}")
            }
            Self::InvalidHalfmoveClock(value) => write!(f, "invalid halfmove clock: {value}"),
            Self::InvalidFullmoveNumber(value) => {
                write!(f, "fullmove number must be in 1..=65535, found {value}")
            }
            Self::KingCount { color, count } => {
                write!(
                    f,
                    "FEN must contain exactly one {color:?} king, found {count}"
                )
            }
        }
    }
}

impl Error for FenError {}

impl FromStr for Position {
    type Err = FenError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::from_fen(text)
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_fen())
    }
}

impl Position {
    /// Parses six-field Xiangqi FEN. Red accepts `w` and `r`; horses and
    /// elephants accept both `N/B` and `H/E` spellings. Kings must each exist
    /// exactly once, but static legality is not enforced for analysis positions.
    /// FEN has no repetition history, so importing starts a new history.
    pub fn from_fen(text: &str) -> Result<Self, FenError> {
        let fields: Vec<_> = text.split_whitespace().collect();
        if fields.len() != 6 {
            return Err(FenError::FieldCount(fields.len()));
        }
        let ranks: Vec<_> = fields[0].split('/').collect();
        if ranks.len() != 10 {
            return Err(FenError::RankCount(ranks.len()));
        }
        let mut squares = [None; 90];
        for (fen_rank, row) in ranks.into_iter().enumerate() {
            let rank = 9 - fen_rank;
            let mut file = 0;
            for symbol in row.chars() {
                if ('1'..='9').contains(&symbol) {
                    file += (symbol as u8 - b'0') as usize;
                } else {
                    let piece = parse_piece(symbol).ok_or(FenError::InvalidPiece(symbol))?;
                    if file >= 9 {
                        return Err(FenError::RankWidth {
                            rank,
                            width: file + 1,
                        });
                    }
                    squares[rank * 9 + file] = Some(piece);
                    file += 1;
                }
                if file > 9 {
                    return Err(FenError::RankWidth { rank, width: file });
                }
            }
            if file != 9 {
                return Err(FenError::RankWidth { rank, width: file });
            }
        }
        let side_to_move = match fields[1] {
            "w" | "r" => Color::Red,
            "b" => Color::Black,
            other => return Err(FenError::InvalidSide(other.to_owned())),
        };
        for (index, value) in fields.iter().enumerate().take(4).skip(2) {
            if *value != "-" {
                return Err(FenError::UnsupportedField {
                    field: index + 1,
                    value: (*value).to_owned(),
                });
            }
        }
        let halfmove_clock = parse_counter(fields[4])
            .ok_or_else(|| FenError::InvalidHalfmoveClock(fields[4].to_owned()))?;
        let fullmove_number = parse_counter(fields[5])
            .filter(|number| *number > 0)
            .ok_or_else(|| FenError::InvalidFullmoveNumber(fields[5].to_owned()))?;
        for color in [Color::Red, Color::Black] {
            let count = squares
                .iter()
                .filter(|piece| {
                    **piece
                        == Some(Piece {
                            color,
                            kind: PieceKind::King,
                        })
                })
                .count();
            if count != 1 {
                return Err(FenError::KingCount { color, count });
            }
        }
        Ok(Self::from_parts(
            squares,
            side_to_move,
            halfmove_clock,
            fullmove_number,
        ))
    }

    /// Produces canonical FEN using `N/B` pieces and `w` for Red to move.
    pub fn to_fen(&self) -> String {
        let mut text = String::with_capacity(90);
        for rank in (0..10).rev() {
            let mut empty = 0;
            for file in 0..9 {
                if let Some(piece) = self.squares[rank * 9 + file] {
                    if empty != 0 {
                        text.push(char::from(b'0' + empty));
                        empty = 0;
                    }
                    text.push(piece_symbol(piece));
                } else {
                    empty += 1;
                }
            }
            if empty != 0 {
                text.push(char::from(b'0' + empty));
            }
            if rank != 0 {
                text.push('/');
            }
        }
        let side = if self.side_to_move == Color::Red {
            'w'
        } else {
            'b'
        };
        text.push_str(&format!(
            " {side} - - {} {}",
            self.halfmove_clock, self.fullmove_number
        ));
        text
    }
}

fn parse_counter(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn parse_piece(symbol: char) -> Option<Piece> {
    let kind = match symbol.to_ascii_lowercase() {
        'k' => PieceKind::King,
        'a' => PieceKind::Advisor,
        'b' | 'e' => PieceKind::Elephant,
        'n' | 'h' => PieceKind::Horse,
        'r' => PieceKind::Rook,
        'c' => PieceKind::Cannon,
        'p' => PieceKind::Pawn,
        _ => return None,
    };
    Some(Piece {
        color: if symbol.is_ascii_uppercase() {
            Color::Red
        } else {
            Color::Black
        },
        kind,
    })
}

fn piece_symbol(piece: Piece) -> char {
    let symbol: char = match piece.kind {
        PieceKind::King => 'k',
        PieceKind::Advisor => 'a',
        PieceKind::Elephant => 'b',
        PieceKind::Horse => 'n',
        PieceKind::Rook => 'r',
        PieceKind::Cannon => 'c',
        PieceKind::Pawn => 'p',
    };
    if piece.color == Color::Red {
        symbol.to_ascii_uppercase()
    } else {
        symbol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_start_position_roundtrips() {
        let position = Position::from_fen(STARTPOS_FEN).unwrap();
        assert_eq!(position.to_fen(), STARTPOS_FEN);
        assert_eq!(position.history_hashes(), &[position.zobrist_hash()]);
        assert_eq!(position.piece_at(25).unwrap().kind, PieceKind::Cannon);
    }

    #[test]
    fn alternate_piece_names_and_red_marker_are_normalized() {
        let alternate = STARTPOS_FEN
            .replace('n', "h")
            .replace('N', "H")
            .replace('b', "e")
            .replace('B', "E")
            .replace(" w ", " r ");
        assert_eq!(
            Position::from_fen(&alternate).unwrap().to_fen(),
            STARTPOS_FEN
        );
    }

    #[test]
    fn counters_cannot_be_signed_or_overflow() {
        for suffix in ["-1 1", "+1 1", "65536 1", "0 0", "0 -1", "0 65536"] {
            let text = STARTPOS_FEN.replace("0 1", suffix);
            assert!(Position::from_fen(&text).is_err(), "{text}");
        }
    }
}
