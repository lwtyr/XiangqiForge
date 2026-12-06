use crate::board::{Color, Position};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinReason {
    Checkmate,
    Stalemate,
    PerpetualCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawReason {
    ThreefoldRepetition,
    SixtyMoveRule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameOutcome {
    Ongoing,
    Win { winner: Color, reason: WinReason },
    Draw(DrawReason),
}

impl Position {
    /// Adjudicates the first-stage rules: mate or stalemate loses, unilateral
    /// perpetual check loses, otherwise threefold repetition or 120 plies
    /// without a capture draws. Pawn moves do not reset this counter.
    ///
    /// Checkmate/stalemate takes precedence over automatic draws. Repetition
    /// examines the last three occurrences, including side to move. Both sides
    /// checking throughout a repeated cycle is a draw in this basic ruleset.
    /// Long chases and tournament-specific rule exceptions are not adjudicated.
    pub fn outcome(&self) -> GameOutcome {
        if self.legal_moves().is_empty() {
            return GameOutcome::Win {
                winner: self.side_to_move.opposite(),
                reason: if self.is_in_check(self.side_to_move) {
                    WinReason::Checkmate
                } else {
                    WinReason::Stalemate
                },
            };
        }

        let occurrences: Vec<_> = self
            .history_hashes
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, hash)| (*hash == self.zobrist_hash).then_some(index))
            .take(3)
            .collect();
        if occurrences.len() == 3 {
            let repeated_moves = &self.history_moves[occurrences[2]..];
            let always_checks = |color: Color| {
                let mut moves = repeated_moves.iter().filter(|entry| entry.mover == color);
                moves
                    .next()
                    .map(|first| first.gave_check && moves.all(|entry| entry.gave_check))
                    .unwrap_or(false)
            };
            match (always_checks(Color::Red), always_checks(Color::Black)) {
                (true, false) => {
                    return GameOutcome::Win {
                        winner: Color::Black,
                        reason: WinReason::PerpetualCheck,
                    };
                }
                (false, true) => {
                    return GameOutcome::Win {
                        winner: Color::Red,
                        reason: WinReason::PerpetualCheck,
                    };
                }
                _ => return GameOutcome::Draw(DrawReason::ThreefoldRepetition),
            }
        }
        if self.halfmove_clock >= 120 {
            return GameOutcome::Draw(DrawReason::SixtyMoveRule);
        }
        GameOutcome::Ongoing
    }
}
