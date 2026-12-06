//! Chinese chess rules, position encoding, and move notation without GUI or runtime dependencies.
//!
//! Squares use ICCS coordinates: `a0` is Red's bottom-left square, and the
//! index is `rank * 9 + file`. A position owns its repetition history.
//!
//! ```
//! use xiangqi_core::{Move, Position};
//!
//! let mut position = Position::startpos();
//! let mv: Move = "h2e2".parse()?;
//! assert_eq!(position.move_to_chinese(mv)?, "炮二平五");
//! let undo = position.make_move(mv)?;
//! position.unmake_move(undo);
//! assert_eq!(position.legal_moves().len(), 44);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod board;
pub mod fen;
pub mod movegen;
pub mod notation;
pub mod rules;
pub mod setup;

pub use board::{Color, Move, MoveError, Piece, PieceKind, Position, Undo};
pub use fen::{FenError, STARTPOS_FEN};
pub use notation::NotationError;
pub use rules::{DrawReason, GameOutcome, WinReason};
pub use setup::SetupError;
