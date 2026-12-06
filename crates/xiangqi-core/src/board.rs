use std::error::Error;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Color {
    Red,
    Black,
}

impl Color {
    pub const fn opposite(self) -> Self {
        match self {
            Self::Red => Self::Black,
            Self::Black => Self::Red,
        }
    }

    pub const fn forward(self) -> i8 {
        match self {
            Self::Red => 1,
            Self::Black => -1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PieceKind {
    King,
    Advisor,
    Elephant,
    Horse,
    Rook,
    Cannon,
    Pawn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Piece {
    pub color: Color,
    pub kind: PieceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Move {
    pub from: u8,
    pub to: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveError {
    SquareOutOfBounds,
    SameSquare,
    EmptySource,
    WrongSide,
    IllegalMove,
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SquareOutOfBounds => "move squares must be in 0..90",
            Self::SameSquare => "source and destination must differ",
            Self::EmptySource => "there is no piece on the source square",
            Self::WrongSide => "the source piece does not belong to the side to move",
            Self::IllegalMove => "the move is not legal in this position",
        })
    }
}

impl Error for MoveError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub(crate) squares: [Option<Piece>; 90],
    pub(crate) side_to_move: Color,
    pub(crate) halfmove_clock: u16,
    pub(crate) fullmove_number: u16,
    pub(crate) zobrist_hash: u64,
    pub(crate) history_hashes: Vec<u64>,
    pub(crate) history_moves: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    pub mover: Color,
    pub gave_check: bool,
}

/// A reversible move record. Undo records must be used on the same position,
/// in reverse order of the corresponding successful `make_move` calls.
#[derive(Debug)]
pub struct Undo {
    mv: Move,
    piece: Piece,
    captured: Option<Piece>,
    halfmove_clock: u16,
    fullmove_number: u16,
    zobrist_hash: u64,
    resulting_hash: u64,
    history_len: usize,
}

impl Default for Position {
    fn default() -> Self {
        Self::startpos()
    }
}

impl Position {
    pub fn startpos() -> Self {
        Self::from_fen(crate::fen::STARTPOS_FEN).expect("the built-in start position is valid")
    }

    pub fn piece_at(&self, square: u8) -> Option<Piece> {
        self.squares.get(usize::from(square)).copied().flatten()
    }

    pub fn squares(&self) -> &[Option<Piece>; 90] {
        &self.squares
    }

    pub fn side_to_move(&self) -> Color {
        self.side_to_move
    }

    pub fn halfmove_clock(&self) -> u16 {
        self.halfmove_clock
    }

    pub fn fullmove_number(&self) -> u16 {
        self.fullmove_number
    }

    pub fn zobrist_hash(&self) -> u64 {
        self.zobrist_hash
    }

    /// Includes the initial position and each position after a played move.
    pub fn history_hashes(&self) -> &[u64] {
        &self.history_hashes
    }

    /// Validates and plays a move. An error leaves the entire position unchanged.
    /// Terminal game adjudication is separate; callers can consult `outcome`.
    pub fn make_move(&mut self, mv: Move) -> Result<Undo, MoveError> {
        if mv.from >= 90 || mv.to >= 90 {
            return Err(MoveError::SquareOutOfBounds);
        }
        if mv.from == mv.to {
            return Err(MoveError::SameSquare);
        }
        let piece = self.piece_at(mv.from).ok_or(MoveError::EmptySource)?;
        if piece.color != self.side_to_move {
            return Err(MoveError::WrongSide);
        }
        if !self.is_legal_move(mv) {
            return Err(MoveError::IllegalMove);
        }
        Ok(self.make_move_unchecked(mv))
    }

    /// Restores the position, including clocks, hash and repetition history.
    ///
    /// # Panics
    /// Panics if the record is not for the most recent move on this position.
    pub fn unmake_move(&mut self, undo: Undo) {
        assert_eq!(self.history_hashes.len(), undo.history_len + 1);
        assert_eq!(self.zobrist_hash, undo.resulting_hash);
        self.squares[usize::from(undo.mv.from)] = Some(undo.piece);
        self.squares[usize::from(undo.mv.to)] = undo.captured;
        self.side_to_move = undo.piece.color;
        self.halfmove_clock = undo.halfmove_clock;
        self.fullmove_number = undo.fullmove_number;
        self.zobrist_hash = undo.zobrist_hash;
        self.history_hashes.truncate(undo.history_len);
        self.history_moves.truncate(undo.history_len - 1);
    }

    pub(crate) fn make_move_unchecked(&mut self, mv: Move) -> Undo {
        let piece = self.squares[usize::from(mv.from)].expect("a legal move has a source piece");
        let captured = self.squares[usize::from(mv.to)];
        let mut undo = Undo {
            mv,
            piece,
            captured,
            halfmove_clock: self.halfmove_clock,
            fullmove_number: self.fullmove_number,
            zobrist_hash: self.zobrist_hash,
            resulting_hash: 0,
            history_len: self.history_hashes.len(),
        };

        self.squares[usize::from(mv.from)] = None;
        self.squares[usize::from(mv.to)] = Some(piece);
        self.zobrist_hash ^= piece_hash(piece, mv.from) ^ piece_hash(piece, mv.to) ^ SIDE_HASH;
        if let Some(captured) = captured {
            self.zobrist_hash ^= piece_hash(captured, mv.to);
            self.halfmove_clock = 0;
        } else {
            self.halfmove_clock = self.halfmove_clock.saturating_add(1);
        }
        if self.side_to_move == Color::Black {
            self.fullmove_number = self.fullmove_number.saturating_add(1);
        }
        let mover = self.side_to_move;
        self.side_to_move = self.side_to_move.opposite();
        self.history_hashes.push(self.zobrist_hash);
        self.history_moves.push(HistoryEntry {
            mover,
            gave_check: self.is_in_check(self.side_to_move),
        });
        undo.resulting_hash = self.zobrist_hash;
        undo
    }

    pub(crate) fn from_parts(
        squares: [Option<Piece>; 90],
        side_to_move: Color,
        halfmove_clock: u16,
        fullmove_number: u16,
    ) -> Self {
        let zobrist_hash = calculate_hash(&squares, side_to_move);
        Self {
            squares,
            side_to_move,
            halfmove_clock,
            fullmove_number,
            zobrist_hash,
            history_hashes: vec![zobrist_hash],
            history_moves: Vec::new(),
        }
    }
}

const fn mix(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

const fn hash_table() -> [[u64; 14]; 90] {
    let mut table = [[0; 14]; 90];
    let mut seed = 0x5869_616e_6771_6946_u64;
    let mut square = 0;
    while square < 90 {
        let mut piece = 0;
        while piece < 14 {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            table[square][piece] = mix(seed);
            piece += 1;
        }
        square += 1;
    }
    table
}

const PIECE_HASHES: [[u64; 14]; 90] = hash_table();
const SIDE_HASH: u64 = mix(0x5369_6465_546f_4d76);

fn piece_hash(piece: Piece, square: u8) -> u64 {
    let kind = match piece.kind {
        PieceKind::King => 0,
        PieceKind::Advisor => 1,
        PieceKind::Elephant => 2,
        PieceKind::Horse => 3,
        PieceKind::Rook => 4,
        PieceKind::Cannon => 5,
        PieceKind::Pawn => 6,
    };
    let color_offset = if piece.color == Color::Red { 0 } else { 7 };
    PIECE_HASHES[usize::from(square)][kind + color_offset]
}

fn calculate_hash(squares: &[Option<Piece>; 90], side_to_move: Color) -> u64 {
    let mut hash = if side_to_move == Color::Black {
        SIDE_HASH
    } else {
        0
    };
    for (square, piece) in squares.iter().enumerate() {
        if let Some(piece) = piece {
            hash ^= piece_hash(*piece, square as u8);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_hash_matches_reconstruction_and_undo() {
        let mut position = Position::startpos();
        let original = position.clone();
        let mut undos = Vec::new();
        for text in ["h2e2", "h7e7", "h0g2", "h9g7", "a3a4", "a6a5"] {
            undos.push(position.make_move(text.parse().unwrap()).unwrap());
            assert_eq!(
                position.zobrist_hash(),
                Position::from_fen(&position.to_fen())
                    .unwrap()
                    .zobrist_hash()
            );
        }
        for undo in undos.into_iter().rev() {
            position.unmake_move(undo);
        }
        assert_eq!(position, original);
    }

    #[test]
    fn invalid_moves_are_atomic() {
        let mut position = Position::startpos();
        let original = position.clone();
        for mv in [
            Move { from: 255, to: 0 },
            Move { from: 0, to: 255 },
            Move { from: 0, to: 0 },
            Move { from: 9, to: 18 },
            Move { from: 81, to: 72 },
            Move { from: 0, to: 4 },
        ] {
            assert!(position.make_move(mv).is_err());
            assert_eq!(position, original);
        }
    }

    #[test]
    fn hash_uses_side_and_pieces_but_not_clocks() {
        let red = Position::startpos();
        let black = Position::from_fen(&red.to_fen().replace(" w ", " b ")).unwrap();
        let later = Position::from_fen(&red.to_fen().replace("0 1", "20 30")).unwrap();
        assert_ne!(red.zobrist_hash(), black.zobrist_hash());
        assert_eq!(red.zobrist_hash(), later.zobrist_hash());
    }
}
