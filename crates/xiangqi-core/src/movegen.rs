use crate::board::{Color, Move, Piece, PieceKind, Position};

type Squares = [Option<Piece>; 90];

const ORTHOGONAL: [(i8, i8); 4] = [(0, 1), (0, -1), (1, 0), (-1, 0)];
const DIAGONAL: [(i8, i8); 4] = [(1, 1), (-1, 1), (1, -1), (-1, -1)];
const HORSE_JUMPS: [(i8, i8); 8] = [
    (1, 2),
    (-1, 2),
    (1, -2),
    (-1, -2),
    (2, 1),
    (2, -1),
    (-2, 1),
    (-2, -1),
];

impl Position {
    /// Generates moves that respect piece movement but may expose one's king.
    /// Capturing the opposing king is never a playable move.
    pub fn pseudo_legal_moves(&self) -> Vec<Move> {
        let mut moves = Vec::with_capacity(64);
        for (from, piece) in self.squares.iter().enumerate() {
            if let Some(piece) = piece.filter(|piece| piece.color == self.side_to_move) {
                generate_piece_moves(&self.squares, from as u8, piece, &mut moves);
            }
        }
        moves
    }

    pub fn legal_moves(&self) -> Vec<Move> {
        let Some(king) = king_square(&self.squares, self.side_to_move) else {
            return Vec::new();
        };
        let mut moves = self.pseudo_legal_moves();
        moves.retain(|mv| king_safe_after(&self.squares, *mv, king, self.side_to_move));
        moves
    }

    pub fn is_legal_move(&self, mv: Move) -> bool {
        if mv.from >= 90 || mv.to >= 90 || mv.from == mv.to {
            return false;
        }
        let Some(piece) = self.piece_at(mv.from) else {
            return false;
        };
        if piece.color != self.side_to_move {
            return false;
        }
        let Some(king) = king_square(&self.squares, self.side_to_move) else {
            return false;
        };
        let mut moves = Vec::with_capacity(20);
        generate_piece_moves(&self.squares, mv.from, piece, &mut moves);
        moves.contains(&mv) && king_safe_after(&self.squares, mv, king, self.side_to_move)
    }

    pub fn is_in_check(&self, color: Color) -> bool {
        king_square(&self.squares, color)
            .map(|king| is_attacked(&self.squares, king, color.opposite()))
            .unwrap_or(true)
    }

    /// Counts legal move sequences, ignoring repetition and move-count draws,
    /// as engine perft commands do. The original position is restored.
    pub fn perft(&mut self, depth: u32) -> u64 {
        if depth == 0 {
            return 1;
        }
        let moves = self.legal_moves();
        if depth == 1 {
            return moves.len() as u64;
        }
        let mut nodes = 0;
        for mv in moves {
            let undo = self.make_move_unchecked(mv);
            nodes += self.perft(depth - 1);
            self.unmake_move(undo);
        }
        nodes
    }

    /// Returns the perft count beneath each root move; depth zero has no moves.
    pub fn perft_divide(&mut self, depth: u32) -> Vec<(Move, u64)> {
        if depth == 0 {
            return Vec::new();
        }
        self.legal_moves()
            .into_iter()
            .map(|mv| {
                let undo = self.make_move_unchecked(mv);
                let nodes = self.perft(depth - 1);
                self.unmake_move(undo);
                (mv, nodes)
            })
            .collect()
    }
}

fn square(file: i8, rank: i8) -> Option<u8> {
    if (0..9).contains(&file) && (0..10).contains(&rank) {
        Some(rank as u8 * 9 + file as u8)
    } else {
        None
    }
}

fn offset(from: u8, df: i8, dr: i8) -> Option<u8> {
    square((from % 9) as i8 + df, (from / 9) as i8 + dr)
}

fn in_palace(square: u8, color: Color) -> bool {
    (3..=5).contains(&(square % 9))
        && match color {
            Color::Red => square / 9 <= 2,
            Color::Black => square / 9 >= 7,
        }
}

fn own_half(square: u8, color: Color) -> bool {
    match color {
        Color::Red => square / 9 <= 4,
        Color::Black => square / 9 >= 5,
    }
}

fn can_land(squares: &Squares, to: u8, color: Color) -> bool {
    match squares[usize::from(to)] {
        None => true,
        Some(piece) => piece.color != color && piece.kind != PieceKind::King,
    }
}

fn push_move(squares: &Squares, from: u8, to: u8, color: Color, moves: &mut Vec<Move>) {
    if can_land(squares, to, color) {
        moves.push(Move { from, to });
    }
}

fn generate_piece_moves(squares: &Squares, from: u8, piece: Piece, moves: &mut Vec<Move>) {
    match piece.kind {
        PieceKind::King | PieceKind::Advisor => {
            let directions = if piece.kind == PieceKind::King {
                &ORTHOGONAL
            } else {
                &DIAGONAL
            };
            for &(df, dr) in directions {
                if let Some(to) = offset(from, df, dr) {
                    if in_palace(to, piece.color) {
                        push_move(squares, from, to, piece.color, moves);
                    }
                }
            }
        }
        PieceKind::Elephant => {
            for (df, dr) in DIAGONAL {
                if let Some(to) = offset(from, df * 2, dr * 2) {
                    let eye = offset(from, df, dr).expect("elephant eye is between valid squares");
                    if own_half(to, piece.color) && squares[usize::from(eye)].is_none() {
                        push_move(squares, from, to, piece.color, moves);
                    }
                }
            }
        }
        PieceKind::Horse => {
            for (df, dr) in HORSE_JUMPS {
                if let Some(to) = offset(from, df, dr) {
                    let (leg_file, leg_rank) = horse_leg(df, dr);
                    let leg = offset(from, leg_file, leg_rank)
                        .expect("horse leg is between valid squares");
                    if squares[usize::from(leg)].is_none() {
                        push_move(squares, from, to, piece.color, moves);
                    }
                }
            }
        }
        PieceKind::Rook | PieceKind::Cannon => {
            for (df, dr) in ORTHOGONAL {
                let mut cursor = from;
                let mut screened = false;
                while let Some(to) = offset(cursor, df, dr) {
                    cursor = to;
                    if squares[usize::from(to)].is_some() {
                        if piece.kind == PieceKind::Rook || screened {
                            push_move(squares, from, to, piece.color, moves);
                            break;
                        }
                        screened = true;
                    } else if !screened {
                        moves.push(Move { from, to });
                    }
                }
            }
        }
        PieceKind::Pawn => {
            if let Some(to) = offset(from, 0, piece.color.forward()) {
                push_move(squares, from, to, piece.color, moves);
            }
            if !own_half(from, piece.color) {
                for df in [-1, 1] {
                    if let Some(to) = offset(from, df, 0) {
                        push_move(squares, from, to, piece.color, moves);
                    }
                }
            }
        }
    }
}

fn horse_leg(df: i8, dr: i8) -> (i8, i8) {
    if df.abs() == 2 {
        (df.signum(), 0)
    } else {
        (0, dr.signum())
    }
}

fn king_square(squares: &Squares, color: Color) -> Option<u8> {
    squares
        .iter()
        .position(|piece| {
            *piece
                == Some(Piece {
                    color,
                    kind: PieceKind::King,
                })
        })
        .map(|index| index as u8)
}

fn king_safe_after(squares: &Squares, mv: Move, king: u8, color: Color) -> bool {
    let mut next = *squares;
    next[usize::from(mv.to)] = next[usize::from(mv.from)];
    next[usize::from(mv.from)] = None;
    let king = if mv.from == king { mv.to } else { king };
    !is_attacked(&next, king, color.opposite())
}

fn has_piece(squares: &Squares, square: Option<u8>, color: Color, kind: PieceKind) -> bool {
    square
        .map(|square| squares[usize::from(square)] == Some(Piece { color, kind }))
        .unwrap_or(false)
}

fn is_attacked(squares: &Squares, target: u8, by: Color) -> bool {
    // Look outward from the king: the first occupied square can contain a rook
    // or a facing king; the second occupied square can contain a cannon.
    for (df, dr) in ORTHOGONAL {
        let mut cursor = target;
        let mut screened = false;
        while let Some(source) = offset(cursor, df, dr) {
            cursor = source;
            if let Some(piece) = squares[usize::from(source)] {
                if !screened {
                    if piece.color == by
                        && (piece.kind == PieceKind::Rook
                            || (dr != 0 && piece.kind == PieceKind::King))
                    {
                        return true;
                    }
                    screened = true;
                } else {
                    if piece.color == by && piece.kind == PieceKind::Cannon {
                        return true;
                    }
                    break;
                }
            }
        }
    }

    for (df, dr) in HORSE_JUMPS {
        if let Some(source) = offset(target, -df, -dr) {
            let (leg_file, leg_rank) = horse_leg(df, dr);
            let leg = offset(source, leg_file, leg_rank).expect("valid horse leg");
            if squares[usize::from(leg)].is_none()
                && has_piece(squares, Some(source), by, PieceKind::Horse)
            {
                return true;
            }
        }
    }

    if has_piece(
        squares,
        offset(target, 0, -by.forward()),
        by,
        PieceKind::Pawn,
    ) {
        return true;
    }
    for df in [-1, 1] {
        if let Some(source) = offset(target, df, 0) {
            if !own_half(source, by) && has_piece(squares, Some(source), by, PieceKind::Pawn) {
                return true;
            }
        }
    }

    // FEN also permits analysis setups; handle every piece's attacks even when
    // a king has been placed outside its normal palace.
    for (df, dr) in DIAGONAL {
        if in_palace(target, by)
            && has_piece(squares, offset(target, df, dr), by, PieceKind::Advisor)
        {
            return true;
        }
        if own_half(target, by) {
            if let Some(source) = offset(target, df * 2, dr * 2) {
                let eye = offset(target, df, dr).expect("valid elephant eye");
                if squares[usize::from(eye)].is_none()
                    && has_piece(squares, Some(source), by, PieceKind::Elephant)
                {
                    return true;
                }
            }
        }
    }
    if in_palace(target, by) {
        for (df, dr) in ORTHOGONAL {
            if has_piece(squares, offset(target, df, dr), by, PieceKind::King) {
                return true;
            }
        }
    }
    false
}
