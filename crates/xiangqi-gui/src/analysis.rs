//! Analysis derived only from a frozen search root, independent of board orientation.
//!
//! Session/generation/revision checks belong to the caller. Start each accepted
//! search with `begin`, and `clear` immediately when its position is invalidated.

use xiangqi_core::{Color, Move, Position};
use xiangqi_engine::{Score, ScoreBound, SearchInfo};

use crate::engine_bridge::merge_info;
use crate::widgets::board::PvArrow;

const MAX_LINES: u32 = 3;
const MAX_PV_MOVES: usize = 128;

/// A score in Red's perspective. Widen before negation so i32::MIN is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedScore {
    value: RedValue,
    pub bound: ScoreBound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedValue {
    Cp(i64),
    // The winning side is explicit: signed zero cannot distinguish M+0/M-0.
    Mate { distance: u64, red_wins: bool },
}

impl RedScore {
    pub fn from_engine(score: Score, bound: ScoreBound, root_side: Color) -> Self {
        let bound = match (root_side, bound) {
            (Color::Black, ScoreBound::Lower) => ScoreBound::Upper,
            (Color::Black, ScoreBound::Upper) => ScoreBound::Lower,
            (_, bound) => bound,
        };
        let value = match score {
            Score::Cp(cp) => RedValue::Cp(if root_side == Color::Red {
                i64::from(cp)
            } else {
                -i64::from(cp)
            }),
            Score::Mate(mate) => RedValue::Mate {
                distance: i64::from(mate).unsigned_abs(),
                // Mate(0) means that the root side is already mated.
                red_wins: (mate > 0) == (root_side == Color::Red),
            },
        };
        Self { value, bound }
    }

    /// Signed pawn units or M+distance/M-distance, with Red-relative bounds.
    pub fn label(self) -> String {
        let prefix = match self.bound {
            ScoreBound::Exact => "",
            ScoreBound::Lower => "≥",
            ScoreBound::Upper => "≤",
        };
        match self.value {
            RedValue::Cp(cp) => format!("{prefix}{:+.2}", cp as f64 / 100.0),
            RedValue::Mate { distance, red_wins } => {
                format!("{prefix}M{}{distance}", if red_wins { "+" } else { "-" })
            }
        }
    }

    /// A heuristic score display, not a statistically calibrated win forecast.
    /// A bounded score maps its reported bound, not an exact evaluation.
    #[cfg(test)]
    pub fn red_probability(self) -> f64 {
        match self.value {
            RedValue::Cp(cp) => 1.0 / (1.0 + (-(cp as f64) / 400.0).exp()),
            RedValue::Mate { red_wins, .. } => f64::from(u8::from(red_wins)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnalysisLine {
    pub multipv: u32,
    pub score: Option<RedScore>,
    pub notation: String,
    /// Only the legal prefix, starting at the frozen root, up to 128 plies.
    pub moves: Vec<Move>,
    /// Depth reported with this score, never promoted by a stats-only update.
    pub score_depth: Option<u32>,
    /// Depth reported with this PV, never promoted by a score-only update.
    pub pv_depth: Option<u32>,
    info: SearchInfo,
}

impl AnalysisLine {
    fn new(multipv: u32) -> Self {
        Self {
            multipv,
            score: None,
            notation: String::new(),
            moves: Vec::new(),
            score_depth: None,
            pv_depth: None,
            info: SearchInfo {
                multipv,
                ..SearchInfo::default()
            },
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AnalysisState {
    root: Option<Position>,
    lines: Vec<AnalysisLine>,
    /// Search telemetry; these fields do not date the retained score or PV.
    pub depth: Option<u32>,
    pub seldepth: Option<u32>,
    pub nps: Option<u64>,
    pub hashfull: Option<u32>,
}

impl AnalysisState {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn begin(&mut self, root: &Position) {
        self.clear();
        self.root = Some(root.clone());
    }

    pub fn update(&mut self, update: &SearchInfo) {
        let Some(root) = &self.root else {
            return;
        };
        if let Some(depth) = update.depth {
            self.depth = Some(depth);
        }
        if let Some(seldepth) = update.seldepth {
            self.seldepth = Some(seldepth);
        }
        if let Some(nps) = update.nps {
            self.nps = Some(nps);
        }
        if let Some(hashfull) = update.hashfull {
            self.hashfull = Some(hashfull);
        }
        if !(1..=MAX_LINES).contains(&update.multipv) {
            return;
        }
        let index = match self
            .lines
            .binary_search_by_key(&update.multipv, |line| line.multipv)
        {
            Ok(index) => index,
            Err(index) => {
                self.lines.insert(index, AnalysisLine::new(update.multipv));
                index
            }
        };
        let line = &mut self.lines[index];
        // The model can also be fed directly in tests or by another producer,
        // so its retained data is bounded independently of the bridge queue.
        merge_info(&mut line.info, update);
        line.info.pv.truncate(MAX_PV_MOVES);
        if let Some(score) = update.score {
            line.score = Some(RedScore::from_engine(
                score,
                update.bound,
                root.side_to_move(),
            ));
            line.score_depth = update.depth;
        }
        if !update.pv.is_empty() {
            let (moves, notation) = validate_pv(root, &line.info.pv);
            line.moves = moves;
            line.notation = notation;
            line.pv_depth = update.depth;
        }
    }

    /// Sorted by MultiPV number, containing at most lines 1, 2 and 3.
    pub fn lines(&self) -> &[AnalysisLine] {
        &self.lines
    }

    /// Line 2 or 3 must never masquerade as the primary evaluation.
    #[cfg(test)]
    pub fn primary_score(&self) -> Option<RedScore> {
        self.lines.iter().find(|line| line.multipv == 1)?.score
    }

    /// Each arrow is the validated first move from this model's frozen root.
    pub fn arrows(&self) -> Vec<PvArrow> {
        self.lines
            .iter()
            .filter_map(|line| {
                Some(PvArrow {
                    mv: *line.moves.first()?,
                    multipv: line.multipv,
                })
            })
            .collect()
    }
}

fn validate_pv(root: &Position, pv: &[String]) -> (Vec<Move>, String) {
    let mut position = root.clone();
    let mut moves = Vec::with_capacity(pv.len().min(MAX_PV_MOVES));
    let mut notation = Vec::with_capacity(moves.capacity());
    for text in pv.iter().take(MAX_PV_MOVES) {
        // Avoid copying an arbitrarily large invalid engine token into an error.
        if text.len() != 4 {
            break;
        }
        let Ok(mv) = text.parse::<Move>() else {
            break;
        };
        let Ok(chinese) = position.move_to_chinese(mv) else {
            break;
        };
        if position.make_move(mv).is_err() {
            break;
        }
        moves.push(mv);
        notation.push(chinese);
    }
    (moves, notation.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(multipv: u32, score: Option<Score>, pv: &[&str]) -> SearchInfo {
        SearchInfo {
            multipv,
            score,
            pv: pv.iter().map(|mv| (*mv).to_owned()).collect(),
            ..SearchInfo::default()
        }
    }

    #[test]
    fn root_side_normalizes_cp_bounds_and_extreme_values() {
        for bound in [ScoreBound::Exact, ScoreBound::Lower, ScoreBound::Upper] {
            let red = RedScore::from_engine(Score::Cp(i32::MIN), bound, Color::Red);
            let black = RedScore::from_engine(Score::Cp(i32::MIN), bound, Color::Black);
            assert_eq!(red.value, RedValue::Cp(-2_147_483_648));
            assert_eq!(black.value, RedValue::Cp(2_147_483_648));
            assert_eq!(red.bound, bound);
            assert_eq!(
                black.bound,
                match bound {
                    ScoreBound::Exact => ScoreBound::Exact,
                    ScoreBound::Lower => ScoreBound::Upper,
                    ScoreBound::Upper => ScoreBound::Lower,
                }
            );
            assert_eq!(red.red_probability(), 0.0);
            assert_eq!(black.red_probability(), 1.0);
        }
        assert_eq!(
            RedScore::from_engine(Score::Cp(123), ScoreBound::Lower, Color::Black).label(),
            "≤-1.23"
        );
    }

    #[test]
    fn cp_mapping_is_the_design_logistic() {
        for cp in [-800, -400, 0, 400, 800] {
            let score = RedScore::from_engine(Score::Cp(cp), ScoreBound::Exact, Color::Red);
            let expected = 1.0 / (1.0 + (-f64::from(cp) / 400.0).exp());
            assert!((score.red_probability() - expected).abs() < 1e-12);
            let black = RedScore::from_engine(Score::Cp(cp), ScoreBound::Exact, Color::Black);
            assert!((black.red_probability() + expected - 1.0).abs() < 1e-12);
        }
        let score = RedScore::from_engine(Score::Cp(0), ScoreBound::Exact, Color::Red);
        assert_eq!(score.red_probability(), 0.5);
        assert_eq!(score.label(), "+0.00");
    }

    #[test]
    fn mate_perspective_preserves_sign_zero_and_extremes() {
        for (side, mate, label, probability) in [
            (Color::Red, 3, "M+3", 1.0),
            (Color::Red, -3, "M-3", 0.0),
            (Color::Black, 3, "M-3", 0.0),
            (Color::Black, -3, "M+3", 1.0),
            (Color::Red, 0, "M-0", 0.0),
            (Color::Black, 0, "M+0", 1.0),
            (Color::Red, i32::MIN, "M-2147483648", 0.0),
            (Color::Black, i32::MIN, "M+2147483648", 1.0),
        ] {
            let score = RedScore::from_engine(Score::Mate(mate), ScoreBound::Exact, side);
            assert_eq!(score.label(), label);
            assert_eq!(score.red_probability(), probability);
        }
        let score = RedScore::from_engine(Score::Mate(3), ScoreBound::Upper, Color::Black);
        assert_eq!(score.label(), "≥M-3");
    }

    #[test]
    fn frozen_root_controls_score_and_each_pv_notation() {
        let mut root = Position::startpos();
        let frozen = root.clone();
        let mut state = AnalysisState::default();
        state.begin(&root);
        root.make_move("h2e2".parse().unwrap()).unwrap();
        state.update(&info(1, Some(Score::Cp(80)), &["h2e2", "h9g7", "h0g2"]));
        assert_eq!(state.primary_score().unwrap().label(), "+0.80");
        assert_eq!(state.lines()[0].notation, "炮二平五 马8进7 马二进三");
        assert_eq!(state.root.as_ref(), Some(&frozen));
        assert_eq!(state.lines()[0].moves.len(), 3);
        assert_eq!(state.arrows()[0].mv, "h2e2".parse().unwrap());

        state.begin(&root);
        state.update(&info(1, Some(Score::Cp(80)), &["h9g7"]));
        assert_eq!(state.primary_score().unwrap().label(), "-0.80");
        assert_eq!(state.lines()[0].notation, "马8进7");
        assert_eq!(state.root.as_ref(), Some(&root));
    }

    #[test]
    fn invalid_first_moves_clear_old_arrows_and_continuations_stop() {
        let root = Position::startpos();
        let mut state = AnalysisState::default();
        state.begin(&root);
        for text in ["a0b1", "h9g7", "a0a0", "z0a0", "兵九进一", ""] {
            state.update(&info(1, None, &["h2e2"]));
            assert_eq!(state.arrows().len(), 1);
            state.update(&info(1, None, &[text]));
            assert!(state.arrows().is_empty());
            assert!(state.lines()[0].moves.is_empty());
            assert!(state.lines()[0].notation.is_empty());
        }
        for bad in ["h0g2", "a9b8", "broken"] {
            state.update(&info(1, None, &["h2e2", bad, "h9g7"]));
            assert_eq!(state.lines()[0].moves, vec!["h2e2".parse().unwrap()]);
            assert_eq!(state.lines()[0].notation, "炮二平五");
            assert_eq!(state.arrows().len(), 1);
        }
        assert_eq!(state.root.as_ref(), Some(&root));
    }

    #[test]
    fn sparse_updates_keep_payload_and_its_original_depth() {
        let mut state = AnalysisState::default();
        state.begin(&Position::startpos());
        let mut first = info(1, Some(Score::Cp(70)), &["h2e2"]);
        first.depth = Some(10);
        first.bound = ScoreBound::Lower;
        state.update(&first);
        state.update(&SearchInfo {
            depth: Some(20),
            seldepth: Some(25),
            nps: Some(123_456),
            hashfull: Some(250),
            ..SearchInfo::default()
        });
        let line = &state.lines()[0];
        assert_eq!(line.score.unwrap().label(), "≥+0.70");
        assert_eq!(line.notation, "炮二平五");
        assert_eq!((line.score_depth, line.pv_depth), (Some(10), Some(10)));
        assert_eq!((state.depth, state.seldepth), (Some(20), Some(25)));
        assert_eq!((state.nps, state.hashfull), (Some(123_456), Some(250)));

        let mut score_only = info(1, Some(Score::Cp(90)), &[]);
        score_only.depth = Some(21);
        state.update(&score_only);
        let line = &state.lines()[0];
        assert_eq!(line.score.unwrap().label(), "+0.90");
        assert_eq!((line.score_depth, line.pv_depth), (Some(21), Some(10)));
        assert_eq!(line.notation, "炮二平五");
        state.update(&info(1, None, &["a0a1"]));
        let line = &state.lines()[0];
        assert_eq!((line.score_depth, line.pv_depth), (Some(21), None));
        assert_eq!(line.score.unwrap().label(), "+0.90");
        assert_eq!(line.notation, "车九进一");
    }

    #[test]
    fn only_three_lines_are_retained_and_primary_is_not_another_line() {
        let mut state = AnalysisState::default();
        state.begin(&Position::startpos());
        state.update(&info(2, Some(Score::Cp(-20)), &["a0a1"]));
        assert!(state.primary_score().is_none());
        for line in [3, 1, 4, 0, u32::MAX] {
            state.update(&info(line, Some(Score::Cp(30)), &["h2e2"]));
        }
        assert_eq!(
            state
                .lines()
                .iter()
                .map(|line| line.multipv)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(state.lines()[1].score.unwrap().label(), "-0.20");
        assert_eq!(state.arrows().len(), 3);
    }

    #[test]
    fn pv_validation_is_bounded_to_128_moves() {
        let root = Position::startpos();
        let pv: Vec<String> = ["h0g2", "h9g7", "g2h0", "g7h9"]
            .into_iter()
            .cycle()
            .take(160)
            .map(str::to_owned)
            .collect();
        let (moves, notation) = validate_pv(&root, &pv);
        assert_eq!(moves.len(), 128);
        assert_eq!(notation.split_whitespace().count(), 128);
        let mut state = AnalysisState::default();
        state.begin(&root);
        state.update(&SearchInfo {
            pv,
            ..SearchInfo::default()
        });
        assert_eq!(state.lines()[0].moves.len(), 128);
        assert!(state.lines()[0].info.pv.len() <= 128);
    }

    #[test]
    fn unknown_score_clear_and_begin_do_not_invent_an_evaluation() {
        let mut state = AnalysisState::default();
        let update = info(1, Some(Score::Cp(40)), &["h2e2"]);
        state.update(&update);
        assert!(state.lines().is_empty());
        state.begin(&Position::startpos());
        state.update(&info(1, None, &["h2e2"]));
        assert!(state.primary_score().is_none());
        assert_eq!(state.arrows().len(), 1);
        state.update(&update);
        state.clear();
        assert!(state.lines().is_empty());
        assert!(state.arrows().is_empty());
        assert!(state.primary_score().is_none());
        assert!(state.depth.is_none());
        assert!(state.nps.is_none());
        state.update(&update);
        assert!(state.lines().is_empty());
        state.begin(&Position::startpos());
        assert!(state.lines().is_empty());
    }
}
