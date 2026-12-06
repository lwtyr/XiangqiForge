use std::error::Error;
use std::fmt;

use crate::board::{Color, Piece, PieceKind, Position};

/// A static setup constraint that prevents adopting a position as a new root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupError {
    InvalidFullmoveNumber {
        fullmove_number: u16,
    },
    KingCount {
        color: Color,
        count: usize,
    },
    PieceCount {
        color: Color,
        kind: PieceKind,
        count: usize,
        max: usize,
    },
    InvalidSquare {
        piece: Piece,
        square: u8,
    },
    FacingKings {
        red: u8,
        black: u8,
    },
    NonMovingSideInCheck {
        color: Color,
    },
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidFullmoveNumber { fullmove_number } => {
                write!(f, "回合数必须至少为 1，当前为 {fullmove_number}")
            }
            Self::KingCount { color, count } => write!(
                f,
                "{}必须恰有一枚{}，当前为 {count} 枚",
                color_name(color),
                piece_name(Piece {
                    color,
                    kind: PieceKind::King
                }),
            ),
            Self::PieceCount {
                color,
                kind,
                count,
                max,
            } => write!(
                f,
                "{}的{}最多 {max} 枚，当前为 {count} 枚",
                color_name(color),
                piece_name(Piece { color, kind }),
            ),
            Self::InvalidSquare { piece, square } => {
                let constraint = match piece.kind {
                    PieceKind::King => "将帅必须在本方九宫内",
                    PieceKind::Advisor => "士仕只能位于本方九宫内的五个可达点",
                    PieceKind::Elephant => "象相只能位于本方河界内的七个可达点",
                    PieceKind::Pawn => "兵卒不能退到初始线后，过河前只能位于原始兵线",
                    _ => "棋子位置不合法",
                };
                write!(
                    f,
                    "{}的{}不能摆在 {}{}：{constraint}",
                    color_name(piece.color),
                    piece_name(piece),
                    char::from(b'a' + square % 9),
                    square / 9,
                )
            }
            Self::FacingKings { red, black } => write!(
                f,
                "将帅不能照面：{}{} 与 {}{} 之间没有棋子",
                char::from(b'a' + red % 9),
                red / 9,
                char::from(b'a' + black % 9),
                black / 9,
            ),
            Self::NonMovingSideInCheck { color } => {
                write!(f, "非行棋方（{}）不能处于被将军状态", color_name(color))
            }
        }
    }
}

impl Error for SetupError {}

impl Position {
    /// Validates a setup and constructs a fresh root with one repetition entry.
    ///
    /// Enforces piece counts, reachable static squares, separated generals and
    /// a safe nonmoving side. The side to move may be checked or have no legal
    /// move, and a halfmove clock of 120 or more is allowed. This does not prove
    /// that the position can be reached by a legal game from the initial setup.
    /// `from_fen` remains the permissive parser for analysis positions.
    pub fn from_setup(
        squares: [Option<Piece>; 90],
        side_to_move: Color,
        halfmove_clock: u16,
        fullmove_number: u16,
    ) -> Result<Self, SetupError> {
        if fullmove_number == 0 {
            return Err(SetupError::InvalidFullmoveNumber { fullmove_number });
        }

        let mut kings = [0; 2];
        for (index, color) in [Color::Red, Color::Black].into_iter().enumerate() {
            for (kind, max) in [
                (PieceKind::King, 1),
                (PieceKind::Advisor, 2),
                (PieceKind::Elephant, 2),
                (PieceKind::Horse, 2),
                (PieceKind::Rook, 2),
                (PieceKind::Cannon, 2),
                (PieceKind::Pawn, 5),
            ] {
                let count = squares
                    .iter()
                    .filter(|piece| **piece == Some(Piece { color, kind }))
                    .count();
                if kind == PieceKind::King && count != 1 {
                    return Err(SetupError::KingCount { color, count });
                }
                if count > max {
                    return Err(SetupError::PieceCount {
                        color,
                        kind,
                        count,
                        max,
                    });
                }
            }
            kings[index] = squares
                .iter()
                .position(|piece| {
                    *piece
                        == Some(Piece {
                            color,
                            kind: PieceKind::King,
                        })
                })
                .expect("each side has exactly one king") as u8;
        }

        for (square, piece) in squares.iter().enumerate() {
            let Some(piece) = *piece else { continue };
            let file = square % 9;
            let rank = match piece.color {
                Color::Red => square / 9,
                Color::Black => 9 - square / 9,
            };
            let reachable = match piece.kind {
                PieceKind::King => (3..=5).contains(&file) && rank <= 2,
                PieceKind::Advisor => matches!((file, rank), (3 | 5, 0 | 2) | (4, 1)),
                PieceKind::Elephant => matches!((file, rank), (2 | 6, 0 | 4) | (0 | 4 | 8, 2)),
                PieceKind::Pawn => rank >= 3 && (rank >= 5 || file % 2 == 0),
                PieceKind::Horse | PieceKind::Rook | PieceKind::Cannon => true,
            };
            if !reachable {
                return Err(SetupError::InvalidSquare {
                    piece,
                    square: square as u8,
                });
            }
        }

        let [red, black] = kings;
        if red % 9 == black % 9
            && ((red + 9)..black)
                .step_by(9)
                .all(|square| squares[usize::from(square)].is_none())
        {
            return Err(SetupError::FacingKings { red, black });
        }

        let position = Self::from_parts(squares, side_to_move, halfmove_clock, fullmove_number);
        let nonmoving = side_to_move.opposite();
        if position.is_in_check(nonmoving) {
            return Err(SetupError::NonMovingSideInCheck { color: nonmoving });
        }
        Ok(position)
    }
}

fn color_name(color: Color) -> &'static str {
    match color {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

fn piece_name(piece: Piece) -> &'static str {
    match (piece.color, piece.kind) {
        (Color::Red, PieceKind::King) => "帅",
        (Color::Black, PieceKind::King) => "将",
        (Color::Red, PieceKind::Advisor) => "仕",
        (Color::Black, PieceKind::Advisor) => "士",
        (Color::Red, PieceKind::Elephant) => "相",
        (Color::Black, PieceKind::Elephant) => "象",
        (_, PieceKind::Horse) => "马",
        (_, PieceKind::Rook) => "车",
        (_, PieceKind::Cannon) => "炮",
        (Color::Red, PieceKind::Pawn) => "兵",
        (Color::Black, PieceKind::Pawn) => "卒",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DrawReason, GameOutcome, WinReason};

    fn sq(text: &str) -> u8 {
        let bytes = text.as_bytes();
        (bytes[1] - b'0') * 9 + bytes[0] - b'a'
    }

    fn mirror(square: u8) -> u8 {
        (9 - square / 9) * 9 + square % 9
    }

    fn rebuild(position: &Position) -> Result<Position, SetupError> {
        Position::from_setup(
            *position.squares(),
            position.side_to_move(),
            position.halfmove_clock(),
            position.fullmove_number(),
        )
    }

    fn kings_avoiding(square: u8) -> [Option<Piece>; 90] {
        let mut squares = [None; 90];
        let red = if square == sq("d0") {
            sq("e0")
        } else {
            sq("d0")
        };
        let black = if square == sq("f9") {
            sq("e9")
        } else {
            sq("f9")
        };
        squares[usize::from(red)] = Some(Piece {
            color: Color::Red,
            kind: PieceKind::King,
        });
        squares[usize::from(black)] = Some(Piece {
            color: Color::Black,
            kind: PieceKind::King,
        });
        squares
    }

    #[test]
    fn both_colors_accept_the_full_initial_inventory_and_reject_excess_counts() {
        let initial = Position::startpos();
        for color in [Color::Red, Color::Black] {
            let valid = Position::from_setup(*initial.squares(), color, 0, 1).unwrap();
            assert_eq!(valid.squares(), initial.squares());
            for (kind, max) in [
                (PieceKind::Advisor, 2),
                (PieceKind::Elephant, 2),
                (PieceKind::Horse, 2),
                (PieceKind::Rook, 2),
                (PieceKind::Cannon, 2),
                (PieceKind::Pawn, 5),
            ] {
                let mut squares = *initial.squares();
                squares[usize::from(sq("e4"))] = Some(Piece { color, kind });
                assert_eq!(
                    Position::from_setup(squares, color, 0, 1),
                    Err(SetupError::PieceCount {
                        color,
                        kind,
                        count: max + 1,
                        max
                    }),
                );
            }
            let king = Piece {
                color,
                kind: PieceKind::King,
            };
            let mut missing = *initial.squares();
            let square = missing
                .iter()
                .position(|piece| *piece == Some(king))
                .unwrap();
            missing[square] = None;
            assert_eq!(
                Position::from_setup(missing, color, 0, 1),
                Err(SetupError::KingCount { color, count: 0 }),
            );
            let mut extra = *initial.squares();
            extra[usize::from(sq("e4"))] = Some(king);
            assert_eq!(
                Position::from_setup(extra, color, 0, 1),
                Err(SetupError::KingCount { color, count: 2 }),
            );
        }
    }

    #[test]
    fn generals_are_allowed_on_exactly_their_own_nine_palace_squares() {
        let red_palace = ["d0", "e0", "f0", "d1", "e1", "f1", "d2", "e2", "f2"].map(sq);
        for color in [Color::Red, Color::Black] {
            for square in 0..90 {
                let mut squares = [None; 90];
                let piece = Piece {
                    color,
                    kind: PieceKind::King,
                };
                squares[usize::from(square)] = Some(piece);
                let other_file = if square % 9 == 3 { 5 } else { 3 };
                let other_rank = if color == Color::Red { 9 } else { 0 };
                squares[other_rank * 9 + other_file] = Some(Piece {
                    color: color.opposite(),
                    kind: PieceKind::King,
                });
                let normalized = if color == Color::Red {
                    square
                } else {
                    mirror(square)
                };
                let result = Position::from_setup(squares, color, 0, 1);
                if red_palace.contains(&normalized) {
                    assert!(result.is_ok(), "{color:?} {square}: {result:?}");
                } else {
                    assert_eq!(result, Err(SetupError::InvalidSquare { piece, square }));
                }
            }
        }
    }

    #[test]
    fn advisors_and_elephants_use_exact_reachable_points_for_both_colors() {
        for (kind, points) in [
            (PieceKind::Advisor, vec!["d0", "f0", "e1", "d2", "f2"]),
            (
                PieceKind::Elephant,
                vec!["c0", "g0", "a2", "e2", "i2", "c4", "g4"],
            ),
        ] {
            let points: Vec<_> = points.into_iter().map(sq).collect();
            for color in [Color::Red, Color::Black] {
                for square in 0..90 {
                    let mut squares = kings_avoiding(square);
                    let piece = Piece { color, kind };
                    squares[usize::from(square)] = Some(piece);
                    let normalized = if color == Color::Red {
                        square
                    } else {
                        mirror(square)
                    };
                    let result = Position::from_setup(squares, color.opposite(), 0, 1);
                    if points.contains(&normalized) {
                        assert!(result.is_ok(), "{piece:?} {square}: {result:?}");
                    } else {
                        assert_eq!(result, Err(SetupError::InvalidSquare { piece, square }));
                    }
                }
            }
        }
    }

    #[test]
    fn pawns_cannot_retreat_or_change_files_before_crossing_the_river() {
        let red_files = [
            0u16,
            0,
            0,
            0b101010101,
            0b101010101,
            511,
            511,
            511,
            511,
            511,
        ];
        for color in [Color::Red, Color::Black] {
            for square in 0..90 {
                let mut squares = kings_avoiding(square);
                let piece = Piece {
                    color,
                    kind: PieceKind::Pawn,
                };
                squares[usize::from(square)] = Some(piece);
                let normalized = if color == Color::Red {
                    square
                } else {
                    mirror(square)
                };
                let allowed = red_files[usize::from(normalized / 9)] & (1 << (normalized % 9)) != 0;
                let result = Position::from_setup(squares, color.opposite(), 0, 1);
                if allowed {
                    assert!(result.is_ok(), "{piece:?} {square}: {result:?}");
                } else {
                    assert_eq!(result, Err(SetupError::InvalidSquare { piece, square }));
                }
            }
        }
    }

    #[test]
    fn rooks_horses_and_cannons_have_no_static_square_restrictions() {
        for color in [Color::Red, Color::Black] {
            for kind in [PieceKind::Rook, PieceKind::Horse, PieceKind::Cannon] {
                for square in 0..90 {
                    let mut squares = kings_avoiding(square);
                    squares[usize::from(square)] = Some(Piece { color, kind });
                    assert!(Position::from_setup(squares, color.opposite(), 0, 1).is_ok());
                }
            }
        }
    }

    #[test]
    fn facing_generals_are_rejected_and_either_colors_screen_is_allowed() {
        let facing = Position::from_fen("4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1").unwrap();
        for turn in [Color::Red, Color::Black] {
            assert_eq!(
                Position::from_setup(*facing.squares(), turn, 0, 1),
                Err(SetupError::FacingKings {
                    red: sq("e0"),
                    black: sq("e9")
                }),
            );
            for (color, square) in [(Color::Red, sq("e4")), (Color::Black, sq("e5"))] {
                let mut screened = *facing.squares();
                screened[usize::from(square)] = Some(Piece {
                    color,
                    kind: PieceKind::Pawn,
                });
                assert!(Position::from_setup(screened, turn, 0, 1).is_ok());
            }
        }
    }

    #[test]
    fn only_the_side_to_move_may_be_in_check() {
        for (fen, checked) in [
            ("5k3/9/9/9/4r4/9/9/9/9/4K4 w - - 0 1", Color::Red),
            ("4k4/9/9/9/9/4R4/9/9/9/5K3 b - - 0 1", Color::Black),
        ] {
            let parsed = Position::from_fen(fen).unwrap();
            let position = rebuild(&parsed).unwrap();
            assert!(position.is_in_check(checked));
            assert_eq!(position.outcome(), GameOutcome::Ongoing);
            assert_eq!(
                Position::from_setup(*parsed.squares(), checked.opposite(), 0, 1),
                Err(SetupError::NonMovingSideInCheck { color: checked }),
            );
            for mv in position.legal_moves() {
                let mut played = position.clone();
                let undo = played.make_move(mv).unwrap();
                assert!(!played.is_in_check(checked));
                assert_eq!(
                    rebuild(&played).unwrap().zobrist_hash(),
                    played.zobrist_hash()
                );
                played.unmake_move(undo);
                assert_eq!(played, position);
            }
        }
        let both = Position::from_fen("5k3/9/9/9/4r4/5R3/9/9/9/4K4 w - - 0 1").unwrap();
        for turn in [Color::Red, Color::Black] {
            assert_eq!(
                Position::from_setup(*both.squares(), turn, 0, 1),
                Err(SetupError::NonMovingSideInCheck {
                    color: turn.opposite()
                }),
            );
        }
    }

    #[test]
    fn mate_and_stalemate_roots_are_valid_for_both_colors_without_relaxing_counts() {
        for (fen, winner, reason) in [
            (
                "4k4/3PRR3/9/9/9/9/9/9/9/4K4 b - - 0 1",
                Color::Red,
                WinReason::Checkmate,
            ),
            (
                "4k4/3R1R3/9/9/4P4/9/9/9/9/4K4 b - - 0 1",
                Color::Red,
                WinReason::Stalemate,
            ),
            (
                "4k4/9/9/9/9/9/9/9/3prr3/4K4 w - - 0 1",
                Color::Black,
                WinReason::Checkmate,
            ),
            (
                "4k4/9/9/9/9/4p4/9/9/3r1r3/4K4 w - - 0 1",
                Color::Black,
                WinReason::Stalemate,
            ),
        ] {
            let parsed = Position::from_fen(fen).unwrap();
            for halfmove in [0, 120] {
                let position =
                    Position::from_setup(*parsed.squares(), parsed.side_to_move(), halfmove, 23)
                        .unwrap();
                assert_eq!(position.outcome(), GameOutcome::Win { winner, reason });
                assert_eq!(position.history_hashes(), &[position.zobrist_hash()]);
            }
            let mut excess = *parsed.squares();
            excess[usize::from(sq("a4"))] = Some(Piece {
                color: winner,
                kind: PieceKind::Rook,
            });
            assert_eq!(
                Position::from_setup(excess, parsed.side_to_move(), 0, 1),
                Err(SetupError::PieceCount {
                    color: winner,
                    kind: PieceKind::Rook,
                    count: 3,
                    max: 2
                }),
            );
        }
    }

    #[test]
    fn counters_require_a_positive_fullmove_but_allow_terminal_halfmove_clocks() {
        let squares = *Position::startpos().squares();
        for color in [Color::Red, Color::Black] {
            assert_eq!(
                Position::from_setup(squares, color, 0, 0),
                Err(SetupError::InvalidFullmoveNumber { fullmove_number: 0 }),
            );
            for halfmove in [120, u16::MAX] {
                let position = Position::from_setup(squares, color, halfmove, u16::MAX).unwrap();
                assert_eq!(position.halfmove_clock(), halfmove);
                assert_eq!(position.fullmove_number(), u16::MAX);
                assert_eq!(
                    position.outcome(),
                    GameOutcome::Draw(DrawReason::SixtyMoveRule)
                );
            }
        }
    }

    #[test]
    fn setup_reconstructs_hash_and_history_and_roundtrips_moves_and_undos() {
        let initial = Position::startpos();
        for (turn, moves) in [
            (Color::Red, ["h2e2", "h7e7", "h0g2", "h9g7", "a3a4", "a6a5"]),
            (
                Color::Black,
                ["h7e7", "h2e2", "h9g7", "h0g2", "a6a5", "a3a4"],
            ),
        ] {
            let mut position = Position::from_setup(*initial.squares(), turn, 17, 23).unwrap();
            let root = position.clone();
            let mut undos = Vec::new();
            for text in moves {
                undos.push(position.make_move(text.parse().unwrap()).unwrap());
                let fresh = rebuild(&position).unwrap();
                assert_eq!(fresh, Position::from_fen(&position.to_fen()).unwrap());
                assert_eq!(fresh.history_hashes(), &[position.zobrist_hash()]);
                assert_eq!(fresh.zobrist_hash(), position.zobrist_hash());
            }
            for undo in undos.into_iter().rev() {
                position.unmake_move(undo);
            }
            assert_eq!(position, root);
        }

        let mut repeated = Position::from_fen("5k3/8r/9/9/9/9/9/9/R8/3K5 w - - 0 1").unwrap();
        for text in ["a1a2", "i8i7", "a2a1", "i7i8"].into_iter().cycle().take(8) {
            repeated.make_move(text.parse().unwrap()).unwrap();
        }
        assert_eq!(
            repeated.outcome(),
            GameOutcome::Draw(DrawReason::ThreefoldRepetition)
        );
        let fresh = rebuild(&repeated).unwrap();
        assert_eq!(fresh.to_fen(), repeated.to_fen());
        assert_eq!(fresh.history_hashes(), &[repeated.zobrist_hash()]);
        assert_eq!(fresh.outcome(), GameOutcome::Ongoing);
    }

    #[test]
    fn setup_errors_name_the_constraint_color_and_square() {
        for (error, details) in [
            (
                SetupError::InvalidFullmoveNumber { fullmove_number: 0 },
                vec!["回合数", "0"],
            ),
            (
                SetupError::KingCount {
                    color: Color::Red,
                    count: 2,
                },
                vec!["红方", "帅", "2"],
            ),
            (
                SetupError::PieceCount {
                    color: Color::Black,
                    kind: PieceKind::Pawn,
                    count: 6,
                    max: 5,
                },
                vec!["黑方", "卒", "6", "5"],
            ),
            (
                SetupError::InvalidSquare {
                    piece: Piece {
                        color: Color::Red,
                        kind: PieceKind::Advisor,
                    },
                    square: sq("e0"),
                },
                vec!["红方", "仕", "e0", "五个"],
            ),
            (
                SetupError::FacingKings {
                    red: sq("e0"),
                    black: sq("e9"),
                },
                vec!["照面", "e0", "e9"],
            ),
            (
                SetupError::NonMovingSideInCheck {
                    color: Color::Black,
                },
                vec!["非行棋方", "黑方", "将军"],
            ),
        ] {
            let text = error.to_string();
            for detail in details {
                assert!(text.contains(detail), "{text} lacks {detail}");
            }
        }
    }
}
