use xiangqi_core::{
    Color, DrawReason, GameOutcome, Move, Position, SetupError, Undo, WinReason, STARTPOS_FEN,
};
use xiangqi_engine::{SearchLimits, SearchRequest};

use crate::engine_bridge::SearchTicket;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameMode {
    Play,
    Analysis,
    Match,
}

/// The latest engine run's result, independent of the saved mainline and the
/// position being viewed. Cleanup diagnostics do not replace this record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MatchOutcome {
    Rules(GameOutcome),
    Stopped,
    PlyLimit,
    EngineFailure { side: Color, reason: String },
    StartupFailure { side: Option<Color>, reason: String },
}

impl MatchOutcome {
    pub fn text(&self) -> String {
        match self {
            Self::Rules(outcome) => outcome_text(*outcome),
            Self::Stopped => "引擎对局已停止".into(),
            Self::PlyLimit => "引擎对局结束 · 已达最大半回合数".into(),
            Self::EngineFailure { side, reason } => {
                format!("{}引擎故障 · {reason}", color_name(*side))
            }
            Self::StartupFailure { side, reason } => {
                let side = side.map(color_name).unwrap_or("");
                format!("{side}引擎对局启动失败 · {reason}")
            }
        }
    }
}

impl std::fmt::Display for MatchOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameStatus {
    Playing,
    Finished(GameOutcome),
    Resigned { winner: Color },
}

/// Facts from one successfully committed move, before any later view changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveFeedback {
    pub captured: bool,
    pub gives_check: bool,
    pub outcome: GameOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPly {
    pub mv: Move,
    pub notation: String,
    pub mover: Color,
    pub fullmove_number: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchPurpose {
    Play,
    Analysis,
    Match,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingSearch {
    pub ticket: SearchTicket,
    pub generation: Option<u64>,
    pub purpose: SearchPurpose,
    expected_turn: Color,
}

pub struct GameState {
    pub position: Position,
    // Compatibility routing hints. Ownership is the source of truth; callers
    // should change it through set_engine_control rather than assigning these.
    pub human_color: Color,
    pub mode: GameMode,
    engine_control: [bool; 2],
    pub selected: Option<u8>,
    pub last_move: Option<Move>,
    pub last_notation: Option<String>,
    last_move_feedback: Option<MoveFeedback>,
    pub status: GameStatus,
    pub pending: Option<PendingSearch>,
    root_fen: String,
    mainline: Vec<HistoryPly>,
    // A complete temporary line, including its shared mainline prefix. Neither
    // navigating nor trying a different move edits the saved mainline.
    variation: Option<Vec<HistoryPly>>,
    cursor: usize,
    // Only the applied prefix owns Undo records. Undo consumes each record;
    // replaying a stored move creates its replacement on this same Position.
    undos: Vec<Undo>,
    mainline_resignation: Option<Color>,
    match_sessions: Option<[u64; 2]>,
    match_result: Option<MatchOutcome>,
    revision: u64,
    next_request: u64,
}

impl Default for GameState {
    fn default() -> Self {
        Self {
            position: Position::startpos(),
            human_color: Color::Red,
            mode: GameMode::Analysis,
            engine_control: [false, false],
            selected: None,
            last_move: None,
            last_notation: None,
            last_move_feedback: None,
            status: GameStatus::Playing,
            pending: None,
            root_fen: STARTPOS_FEN.into(),
            mainline: Vec::new(),
            variation: None,
            cursor: 0,
            undos: Vec::new(),
            mainline_resignation: None,
            match_sessions: None,
            match_result: None,
            revision: 0,
            next_request: 0,
        }
    }
}

impl GameState {
    /// Consumes the latest committed move's feedback once. Call immediately
    /// after an accepted move; navigation and ownership changes discard it.
    pub fn take_move_feedback(&mut self) -> Option<MoveFeedback> {
        self.last_move_feedback.take()
    }

    /// Independent ownership intent, ordered [red, black].
    pub fn engine_control(&self) -> [bool; 2] {
        self.engine_control
    }

    pub fn engine_controls(&self, side: Color) -> bool {
        self.engine_control[match side {
            Color::Red => 0,
            Color::Black => 1,
        }]
    }

    /// Changes ownership at the current visible position without seeking,
    /// adopting a variation, or changing any saved future or repetition state.
    /// Even an unchanged selection cancels an outstanding request.
    pub fn set_engine_control(&mut self, control: [bool; 2]) {
        self.match_sessions = None;
        self.route_control(control);
        self.invalidate_view();
    }

    fn route_control(&mut self, control: [bool; 2]) {
        self.engine_control = control;
        self.mode = match control {
            [false, false] => GameMode::Analysis,
            [true, true] => GameMode::Match,
            [true, false] => {
                self.human_color = Color::Black;
                GameMode::Play
            }
            [false, true] => {
                self.human_color = Color::Red;
                GameMode::Play
            }
        };
    }

    /// Legacy new-game adapter. Toolbar callers pause ownership after resetting.
    pub fn new_game(&mut self, human_color: Color) {
        self.position = Position::startpos();
        self.route_control([human_color == Color::Black, human_color == Color::Red]);
        self.root_fen = STARTPOS_FEN.into();
        self.mainline.clear();
        self.variation = None;
        self.cursor = 0;
        self.undos.clear();
        self.mainline_resignation = None;
        self.match_sessions = None;
        self.match_result = None;
        self.refresh_view();
        self.invalidate_view();
    }

    /// Adopts a validated setup as a fresh analysis root, discarding all saved
    /// play and repetition history. Failure leaves the entire game unchanged.
    /// The application must finish its match lifecycle before calling this.
    pub fn replace_position(&mut self, position: Position) -> Result<(), SetupError> {
        let position = Position::from_setup(
            *position.squares(),
            position.side_to_move(),
            position.halfmove_clock(),
            position.fullmove_number(),
        )?;
        self.root_fen = position.to_fen();
        self.position = position;
        self.route_control([false, false]);
        self.mainline.clear();
        self.variation = None;
        self.cursor = 0;
        self.undos.clear();
        self.mainline_resignation = None;
        self.match_sessions = None;
        self.match_result = None;
        self.refresh_view();
        self.invalidate_view();
        Ok(())
    }

    /// Attaches fresh, distinct worker sessions to the CURRENT visible prefix.
    /// No board, root, history, Undo, or repetition state is replaced.
    /// Returns false without changing anything if the roles share an ID.
    pub fn start_match(&mut self, sessions: [u64; 2]) -> bool {
        if sessions[0] == sessions[1] {
            return false;
        }
        self.route_control([true, true]);
        self.match_sessions = Some(sessions);
        self.match_result = None;
        self.invalidate_view();
        true
    }

    /// Isolates a retiring coordinator without changing ownership intent or
    /// any board/history/result state. Its late results cannot touch a new run.
    pub fn detach_match(&mut self) {
        self.match_sessions = None;
        self.invalidate_view();
    }

    pub fn match_outcome(&self) -> Option<&MatchOutcome> {
        self.match_result.as_ref()
    }

    pub fn match_sessions(&self) -> Option<[u64; 2]> {
        self.match_sessions
    }

    /// Latches the run result and releases engine ownership. Operational stops
    /// never turn an ongoing position into a terminal game. The record remains
    /// available during review and manual continuation until a new run/root.
    pub fn finish_match(&mut self, outcome: MatchOutcome) -> bool {
        if self.match_sessions.is_none()
            || self.match_result.is_some()
            || matches!(outcome, MatchOutcome::Rules(GameOutcome::Ongoing))
        {
            return false;
        }
        self.match_result = Some(outcome);
        self.match_sessions = None;
        self.route_control([false, false]);
        self.invalidate_view();
        true
    }

    pub fn match_active(&self) -> bool {
        self.engine_control == [true, true]
            && self.match_sessions.is_some()
            && self.match_result.is_none()
    }

    /// The entire active line, including future moves beyond `cursor()`.
    /// In a variation this includes the shared prefix; the mainline stays saved.
    pub fn history(&self) -> &[HistoryPly] {
        self.variation.as_deref().unwrap_or(&self.mainline)
    }

    /// Number of plies currently applied from the active line.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn in_variation(&self) -> bool {
        self.variation.is_some()
    }

    /// Pauses ownership and visits a ply, including zero and the active tip.
    /// Even revisiting the current ply invalidates the previous search ticket.
    /// An out-of-range cursor leaves all state unchanged.
    pub fn navigate(&mut self, cursor: usize) -> bool {
        if cursor > self.history().len() {
            return false;
        }
        self.seek(cursor);
        self.refresh_view();
        self.set_engine_control([false, false]);
        true
    }

    /// Discards a temporary variation, pauses ownership, and returns to the
    /// saved mainline tip. Replaying uses the same live Position and Undo stack.
    pub fn return_to_mainline(&mut self) -> bool {
        self.restore_mainline_tip();
        self.refresh_view();
        self.set_engine_control([false, false]);
        true
    }

    /// Legacy adapter: Play resumes the saved tip and the human-color pairing.
    /// Toolbar ownership changes must use set_engine_control instead.
    pub fn set_mode(&mut self, mode: GameMode) {
        if mode == GameMode::Play {
            self.restore_mainline_tip();
        }
        self.refresh_view();
        self.set_engine_control(match mode {
            GameMode::Analysis => [false, false],
            GameMode::Play => [
                self.human_color == Color::Black,
                self.human_color == Color::Red,
            ],
            GameMode::Match => [true, true],
        });
    }

    /// Legacy explicit adoption of the current active prefix as the game to play.
    /// This is the only operation that discards future mainline moves. A prior
    /// resignation is lifted; any terminal result of the position still applies.
    /// The unified toolbar never uses this destructive adapter.
    pub fn continue_play(&mut self) {
        if let Some(mut variation) = self.variation.take() {
            variation.truncate(self.cursor);
            self.mainline = variation;
        } else {
            self.mainline.truncate(self.cursor);
        }
        self.mainline_resignation = None;
        self.match_sessions = None;
        self.match_result = None;
        self.route_control([
            self.human_color == Color::Black,
            self.human_color == Color::Red,
        ]);
        self.refresh_view();
        self.invalidate_view();
    }

    fn seek(&mut self, cursor: usize) {
        while self.cursor > cursor {
            let undo = self.undos.pop().expect("each applied ply owns an undo");
            self.position.unmake_move(undo);
            self.cursor -= 1;
        }
        while self.cursor < cursor {
            let mv = self.history()[self.cursor].mv;
            let undo = self
                .position
                .make_move(mv)
                .expect("a recorded move is legal after replaying its prefix");
            self.undos.push(undo);
            self.cursor += 1;
        }
    }

    fn restore_mainline_tip(&mut self) {
        if let Some(variation) = &self.variation {
            let shared = self
                .mainline
                .iter()
                .zip(variation)
                .take_while(|(main, trial)| main.mv == trial.mv)
                .count();
            self.seek(self.cursor.min(shared));
            self.variation = None;
        }
        self.seek(self.mainline.len());
    }

    fn refresh_view(&mut self) {
        let last = self
            .cursor
            .checked_sub(1)
            .map(|index| &self.history()[index]);
        self.last_move = last.map(|ply| ply.mv);
        self.last_notation = self
            .cursor
            .checked_sub(1)
            .map(|index| self.history()[index].notation.clone());
        self.status = match self.position.outcome() {
            GameOutcome::Ongoing => GameStatus::Playing,
            outcome => GameStatus::Finished(outcome),
        };
        if self.at_mainline_tip() {
            if let Some(winner) = self.mainline_resignation {
                self.status = GameStatus::Resigned { winner };
            }
        }
    }

    fn invalidate_view(&mut self) {
        self.last_move_feedback = None;
        self.cancel_search();
        self.revision += 1;
    }

    fn at_mainline_tip(&self) -> bool {
        !self.in_variation() && self.cursor == self.mainline.len()
    }

    pub fn is_playing(&self) -> bool {
        self.status == GameStatus::Playing
    }

    pub fn can_move(&self) -> bool {
        self.is_playing()
            && self.position.outcome() == GameOutcome::Ongoing
            && !self.engine_controls(self.position.side_to_move())
    }

    pub fn legal_destinations(&self) -> Vec<u8> {
        match self.selected {
            Some(from) if self.can_move() => self
                .position
                .legal_moves()
                .into_iter()
                .filter_map(|mv| (mv.from == from).then_some(mv.to))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn click(&mut self, square: u8) -> Result<bool, String> {
        if !self.can_move() {
            return Ok(false);
        }
        if self
            .position
            .piece_at(square)
            .is_some_and(|piece| piece.color == self.position.side_to_move())
        {
            self.selected = (self.selected != Some(square)).then_some(square);
            return Ok(false);
        }
        if let Some(from) = self.selected {
            self.play_user(Move { from, to: square })?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn play_user(&mut self, mv: Move) -> Result<(), String> {
        if !self.can_move() {
            return Err("现在不能走子".into());
        }
        self.commit_move(mv)
    }

    fn commit_move(&mut self, mv: Move) -> Result<(), String> {
        if self.position.outcome() != GameOutcome::Ongoing || !self.is_playing() {
            return Err("对局已经结束，请开始新局".into());
        }
        let notation = self
            .position
            .move_to_chinese(mv)
            .map_err(|_| "此着不合法，请选择提示的落点".to_owned())?;
        // Capture the root before the first move, also supporting a position
        // supplied before any history exists. FEN is only for engine requests;
        // navigation always uses the live Position and its Undo stack.
        let root = self.history().is_empty().then(|| self.position.to_fen());
        let mover = self.position.side_to_move();
        let fullmove_number = self.position.fullmove_number();
        let captured = self.position.piece_at(mv.to).is_some();
        let undo = self
            .position
            .make_move(mv)
            .map_err(|error| format!("无法落子：{error}"))?;

        // Fork/truncate only after successful validation and make_move, so an
        // illegal trial cannot affect history, selection, revision or pending.
        let ply = HistoryPly {
            mv,
            notation,
            mover,
            fullmove_number,
        };
        if self.at_mainline_tip() {
            self.mainline.push(ply);
        } else {
            let variation = self
                .variation
                .get_or_insert_with(|| self.mainline[..self.cursor].to_vec());
            variation.truncate(self.cursor);
            variation.push(ply);
        }
        if let Some(root) = root {
            self.root_fen = root;
        }
        self.undos.push(undo);
        self.cursor += 1;
        self.refresh_view();
        self.invalidate_view();
        self.last_move_feedback = Some(MoveFeedback {
            captured,
            gives_check: self.position.is_in_check(self.position.side_to_move()),
            outcome: self.position.outcome(),
        });
        Ok(())
    }

    pub fn prepare_search(
        &mut self,
        session: u64,
        move_time_ms: u64,
    ) -> Option<(SearchTicket, SearchRequest)> {
        if !self.single_engine_turn() || self.pending.is_some() || move_time_ms == 0 {
            return None;
        }
        Some(self.begin_search(
            session,
            SearchPurpose::Play,
            SearchLimits::MoveTimeMs(move_time_ms),
        ))
    }

    pub fn prepare_match_search(
        &mut self,
        side: Color,
        session: u64,
        move_time_ms: u64,
    ) -> Option<(SearchTicket, SearchRequest)> {
        if !self.match_turn(side, session)
            || self.pending.is_some()
            || move_time_ms == 0
            || self.position.outcome() != GameOutcome::Ongoing
        {
            return None;
        }
        Some(self.begin_search(
            session,
            SearchPurpose::Match,
            SearchLimits::MoveTimeMs(move_time_ms),
        ))
    }

    fn single_engine_turn(&self) -> bool {
        self.mode == GameMode::Play
            && self.engine_control[0] != self.engine_control[1]
            && self.engine_controls(self.position.side_to_move())
            && self.position.side_to_move() != self.human_color
            && self.match_sessions.is_none()
            && self.is_playing()
            && self.position.outcome() == GameOutcome::Ongoing
    }

    fn match_turn(&self, side: Color, session: u64) -> bool {
        self.mode == GameMode::Match
            && self.match_active()
            && self.is_playing()
            && self.position.side_to_move() == side
            && self.match_sessions.is_some_and(|sessions| {
                sessions[match side {
                    Color::Red => 0,
                    Color::Black => 1,
                }] == session
            })
    }

    pub fn prepare_analysis(&mut self, session: u64) -> Option<(SearchTicket, SearchRequest)> {
        if self.mode != GameMode::Analysis
            || self.engine_control != [false, false]
            || self.match_sessions.is_some()
            || self.pending.is_some()
            || self.position.outcome() != GameOutcome::Ongoing
        {
            return None;
        }
        Some(self.begin_search(session, SearchPurpose::Analysis, SearchLimits::Infinite))
    }

    fn begin_search(
        &mut self,
        session: u64,
        purpose: SearchPurpose,
        limits: SearchLimits,
    ) -> (SearchTicket, SearchRequest) {
        if self.history().is_empty() {
            self.root_fen = self.position.to_fen();
        }
        self.next_request += 1;
        let ticket = SearchTicket {
            session,
            revision: self.revision,
            request: self.next_request,
        };
        self.pending = Some(PendingSearch {
            ticket,
            generation: None,
            purpose,
            expected_turn: self.position.side_to_move(),
        });
        (
            ticket,
            SearchRequest {
                fen: self.root_fen.clone(),
                moves: self.history()[..self.cursor]
                    .iter()
                    .map(|ply| ply.mv.to_iccs())
                    .collect(),
                limits,
                ban_moves: Vec::new(),
            },
        )
    }

    fn pending_matches_view(&self, pending: PendingSearch) -> bool {
        pending.ticket.revision == self.revision
            && pending.expected_turn == self.position.side_to_move()
            && self.position.outcome() == GameOutcome::Ongoing
            && match pending.purpose {
                SearchPurpose::Play => self.single_engine_turn(),
                SearchPurpose::Analysis => {
                    self.mode == GameMode::Analysis
                        && self.engine_control == [false, false]
                        && self.match_sessions.is_none()
                }
                SearchPurpose::Match => {
                    self.match_turn(pending.expected_turn, pending.ticket.session)
                }
            }
    }

    pub fn acknowledge_search(&mut self, ticket: SearchTicket, generation: u64) -> bool {
        let Some(pending) = self.pending else {
            return false;
        };
        if pending.ticket != ticket
            || !self.pending_matches_view(pending)
            || pending
                .generation
                .is_some_and(|previous| previous != generation)
        {
            return false;
        }
        self.pending.as_mut().unwrap().generation = Some(generation);
        true
    }

    pub fn accepts_generation(&self, session: u64, generation: u64, latest: u64) -> bool {
        self.pending.is_some_and(|pending| {
            pending.ticket.session == session
                && pending.generation == Some(generation)
                && generation == latest
                && self.pending_matches_view(pending)
        })
    }

    pub fn accept_engine_move(
        &mut self,
        session: u64,
        generation: u64,
        latest: u64,
        best: Option<&str>,
    ) -> Result<bool, String> {
        if !self
            .pending
            .is_some_and(|pending| pending.purpose == SearchPurpose::Play)
            || !self.accepts_generation(session, generation, latest)
        {
            return Ok(false);
        }
        self.pending = None;
        let best = best.ok_or_else(|| "引擎没有返回着法，棋盘已保留，可重试思考".to_owned())?;
        let mv = best
            .parse::<Move>()
            .map_err(|_| format!("引擎返回了无法解析的着法：{best}"))?;
        self.commit_move(mv)
            .map_err(|error| format!("引擎着法 {best} 无效：{error}"))?;
        Ok(true)
    }

    /// Accepts only the current role's acknowledged, latest search. Validation
    /// and make_move complete before any history mutation, as in human play.
    pub fn accept_match_move(
        &mut self,
        side: Color,
        session: u64,
        generation: u64,
        latest: u64,
        best: Option<&str>,
    ) -> Result<bool, String> {
        if !self.pending.is_some_and(|pending| {
            pending.purpose == SearchPurpose::Match && pending.expected_turn == side
        }) || !self.match_turn(side, session)
            || !self.accepts_generation(session, generation, latest)
        {
            return Ok(false);
        }
        self.pending = None;
        let best = best.ok_or_else(|| "引擎没有返回着法".to_owned())?;
        let mv = best
            .parse::<Move>()
            .map_err(|_| format!("引擎返回了无法解析的着法：{best}"))?;
        self.commit_move(mv)
            .map_err(|error| format!("引擎着法 {best} 无效：{error}"))?;
        Ok(true)
    }

    /// Completes an analysis search without applying its best move.
    pub fn finish_analysis(&mut self, session: u64, generation: u64, latest: u64) -> bool {
        if !self
            .pending
            .is_some_and(|pending| pending.purpose == SearchPurpose::Analysis)
            || !self.accepts_generation(session, generation, latest)
        {
            return false;
        }
        self.pending = None;
        true
    }

    pub fn fail_search(&mut self, ticket: SearchTicket) -> bool {
        if self
            .pending
            .is_some_and(|pending| pending.ticket == ticket && ticket.revision == self.revision)
        {
            self.pending = None;
            true
        } else {
            false
        }
    }

    pub fn cancel_search(&mut self) {
        self.pending = None;
        self.selected = None;
    }

    pub fn resign(&mut self) {
        if self.mode == GameMode::Play
            && self.match_sessions.is_none()
            && self.at_mainline_tip()
            && self.is_playing()
        {
            let winner = self.human_color.opposite();
            self.mainline_resignation = Some(winner);
            self.status = GameStatus::Resigned { winner };
            self.invalidate_view();
        }
    }

    pub fn status_text(&self) -> String {
        let detail = match self.status {
            GameStatus::Playing => {
                let side = color_name(self.position.side_to_move());
                let turn = if self.engine_controls(self.position.side_to_move()) {
                    "引擎行棋"
                } else {
                    "手动行棋"
                };
                let check = if self.position.is_in_check(self.position.side_to_move()) {
                    " · 将军"
                } else {
                    ""
                };
                format!("{side}行棋 · {turn}{check}")
            }
            GameStatus::Resigned { winner } => format!("{}获胜 · 你已认输", color_name(winner)),
            GameStatus::Finished(outcome) => outcome_text(outcome),
        };
        let detail = match &self.match_result {
            Some(outcome) => format!("{detail} · 最近运行：{outcome}"),
            None => detail,
        };
        if self.in_variation() {
            format!("临时变化 · {detail}")
        } else if self.cursor < self.mainline.len() {
            format!("历史 {}/{} · {detail}", self.cursor, self.mainline.len())
        } else {
            detail
        }
    }
}

fn outcome_text(outcome: GameOutcome) -> String {
    match outcome {
        GameOutcome::Win { winner, reason } => {
            let reason = match reason {
                WinReason::Checkmate => "将死",
                WinReason::Stalemate => "困毙",
                WinReason::PerpetualCheck => "单方长将判负",
            };
            format!("{}获胜 · {reason}", color_name(winner))
        }
        GameOutcome::Draw(DrawReason::ThreefoldRepetition) => "和棋 · 三次重复局面".into(),
        GameOutcome::Draw(DrawReason::SixtyMoveRule) => "和棋 · 连续六十回合无吃子".into(),
        GameOutcome::Ongoing => "对局进行中".into(),
    }
}

pub fn color_name(color: Color) -> &'static str {
    match color {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENING: [&str; 6] = ["h2e2", "h7e7", "h0g2", "h9g7", "a3a4", "a6a5"];

    fn black_search(game: &mut GameState, session: u64) -> SearchTicket {
        game.set_engine_control([false, true]);
        game.play_user("h2e2".parse().unwrap()).unwrap();
        game.prepare_search(session, 500).unwrap().0
    }

    fn play_line(game: &mut GameState, moves: &[&str]) -> Vec<Position> {
        game.set_engine_control([
            game.human_color == Color::Black,
            game.human_color == Color::Red,
        ]);
        let mut positions = vec![game.position.clone()];
        for text in moves {
            if game.position.side_to_move() == game.human_color {
                game.play_user(text.parse().unwrap()).unwrap();
            } else {
                let ticket = game.prepare_search(1, 500).unwrap().0;
                let generation = ticket.request;
                assert!(game.acknowledge_search(ticket, generation));
                assert!(game
                    .accept_engine_move(1, generation, generation, Some(text))
                    .unwrap());
            }
            positions.push(game.position.clone());
        }
        positions
    }

    fn assert_request_replays_view(game: &GameState, request: &SearchRequest) {
        let mut replay = Position::from_fen(&request.fen).unwrap();
        for text in &request.moves {
            replay.make_move(text.parse().unwrap()).unwrap();
        }
        assert_eq!(replay, game.position);
    }

    #[test]
    fn committed_manual_feedback_preserves_capture_check_and_terminal_facts_once() {
        for (fen, text, captured, gives_check, outcome) in [
            (STARTPOS_FEN, "h2e2", false, false, GameOutcome::Ongoing),
            (
                "3k5/9/9/9/9/9/p8/R8/9/4K4 w - - 119 40",
                "a2a3",
                true,
                false,
                GameOutcome::Ongoing,
            ),
            (
                "5k3/4R4/9/9/9/9/9/9/9/3K5 w - - 0 1",
                "e8f8",
                false,
                true,
                GameOutcome::Ongoing,
            ),
            (
                "5k3/4Rp3/9/9/9/9/9/9/9/3K5 w - - 0 1",
                "e8f8",
                true,
                true,
                GameOutcome::Ongoing,
            ),
            (
                "4k4/3P1R3/3Rp4/9/9/4P4/9/9/9/4K4 w - - 0 1",
                "d7e7",
                true,
                true,
                GameOutcome::Win {
                    winner: Color::Red,
                    reason: WinReason::Checkmate,
                },
            ),
            (
                "4k4/9/3R5/9/9/4P4/9/9/5R3/4K4 w - - 0 1",
                "d7d8",
                false,
                false,
                GameOutcome::Win {
                    winner: Color::Red,
                    reason: WinReason::Stalemate,
                },
            ),
            (
                "5k3/4R4/9/9/9/9/9/9/9/3K5 w - - 119 40",
                "e8f8",
                false,
                true,
                GameOutcome::Draw(DrawReason::SixtyMoveRule),
            ),
        ] {
            let mut game = GameState {
                position: Position::from_fen(fen).unwrap(),
                ..GameState::default()
            };
            assert_eq!(game.mode, GameMode::Analysis);
            assert_eq!(game.take_move_feedback(), None);
            assert_eq!(game.position.outcome(), GameOutcome::Ongoing);
            game.play_user(text.parse().unwrap()).unwrap();
            assert_eq!(
                game.take_move_feedback(),
                Some(MoveFeedback {
                    captured,
                    gives_check,
                    outcome,
                }),
                "{fen}: {text}"
            );
            assert_eq!(game.take_move_feedback(), None);
        }
    }

    #[test]
    fn invalidated_views_discard_unconsumed_move_feedback() {
        type ViewChange = (&'static str, fn(&mut GameState));
        let changes: [ViewChange; 13] = [
            ("history", |game| assert!(game.navigate(0))),
            ("same ply", |game| assert!(game.navigate(game.cursor()))),
            ("mainline", |game| assert!(game.return_to_mainline())),
            ("new game", |game| game.new_game(Color::Red)),
            ("editor root", |game| {
                game.replace_position(Position::startpos()).unwrap()
            }),
            ("analysis mode", |game| game.set_mode(GameMode::Analysis)),
            ("play mode", |game| game.set_mode(GameMode::Play)),
            ("continue", |game| game.continue_play()),
            ("resign", |game| game.resign()),
            ("manual ownership", |game| {
                game.set_engine_control([false, false])
            }),
            ("unchanged ownership", |game| {
                game.set_engine_control([false, true])
            }),
            ("red ownership", |game| {
                game.set_engine_control([true, false])
            }),
            ("match ownership", |game| {
                game.set_engine_control([true, true])
            }),
        ];
        for (name, change) in changes {
            let mut game = GameState::default();
            game.set_engine_control([false, true]);
            game.play_user("h2e2".parse().unwrap()).unwrap();
            assert!(game.last_move_feedback.is_some());
            change(&mut game);
            assert_eq!(game.take_move_feedback(), None, "{name}");
        }

        let mut game = GameState::default();
        game.play_user("h2e2".parse().unwrap()).unwrap();
        assert!(game.start_match([11, 22]));
        assert_eq!(game.take_move_feedback(), None);
        let ticket = game.prepare_match_search(Color::Black, 22, 150).unwrap().0;
        assert!(game.acknowledge_search(ticket, 1));
        assert!(game
            .accept_match_move(Color::Black, 22, 1, 1, Some("h7e7"))
            .unwrap());
        assert!(game.last_move_feedback.is_some());
        game.detach_match();
        assert_eq!(game.take_move_feedback(), None);
    }

    #[test]
    fn illegal_trials_do_not_replace_unconsumed_feedback_or_create_another_event() {
        let mut game = GameState::default();
        game.play_user("h2e2".parse().unwrap()).unwrap();
        let feedback = game.last_move_feedback;
        assert!(feedback.is_some());
        for mv in ["a9b8".parse().unwrap(), Move { from: 0, to: 255 }] {
            assert!(game.play_user(mv).is_err());
            assert_eq!(game.last_move_feedback, feedback);
        }
        assert_eq!(game.take_move_feedback(), feedback);
        assert!(game.play_user("a9b8".parse().unwrap()).is_err());
        assert_eq!(game.take_move_feedback(), None);
    }

    #[test]
    fn canceling_search_preserves_committed_feedback_for_the_move_consumer() {
        let mut game = GameState::default();
        game.set_engine_control([false, true]);
        game.play_user("h2e2".parse().unwrap()).unwrap();
        let ticket = game.prepare_search(3, 150).unwrap().0;
        assert!(game.acknowledge_search(ticket, 5));
        game.cancel_search();
        assert!(!game.accept_engine_move(3, 5, 5, Some("h7e7")).unwrap());
        assert_eq!(
            game.take_move_feedback(),
            Some(MoveFeedback {
                captured: false,
                gives_check: false,
                outcome: GameOutcome::Ongoing,
            })
        );
        assert_eq!(game.take_move_feedback(), None);
    }

    #[derive(Debug, PartialEq, Eq)]
    struct BoardSnapshot {
        position: Position,
        root: String,
        mainline: Vec<HistoryPly>,
        variation: Option<Vec<HistoryPly>>,
        cursor: usize,
        undos: String,
        last: (Option<Move>, Option<String>),
        status: GameStatus,
        resignation: Option<Color>,
    }

    fn board_snapshot(game: &GameState) -> BoardSnapshot {
        BoardSnapshot {
            position: game.position.clone(),
            root: game.root_fen.clone(),
            mainline: game.mainline.clone(),
            variation: game.variation.clone(),
            cursor: game.cursor,
            undos: format!("{:?}", game.undos),
            last: (game.last_move, game.last_notation.clone()),
            status: game.status,
            resignation: game.mainline_resignation,
        }
    }

    #[test]
    fn default_manual_play_appends_both_colors_and_all_four_ownership_states_route_turns() {
        let mut game = GameState::default();
        assert_eq!(game.engine_control(), [false, false]);
        assert_eq!(game.mode, GameMode::Analysis);
        for text in OPENING {
            assert!(game.can_move());
            game.play_user(text.parse().unwrap()).unwrap();
        }
        assert!(!game.in_variation());
        assert_eq!(game.mainline.len(), OPENING.len());
        assert_eq!(game.undos.len(), OPENING.len());
        for side in [Color::Red, Color::Black] {
            for control in [[false, false], [true, false], [false, true], [true, true]] {
                let mut game = GameState::default();
                if side == Color::Black {
                    game.replace_position(
                        Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 17 23"))
                            .unwrap(),
                    )
                    .unwrap();
                }
                let before = board_snapshot(&game);
                game.set_engine_control(control);
                assert_eq!(board_snapshot(&game), before);
                assert_eq!(game.engine_control(), control);
                assert_eq!(game.engine_controls(Color::Red), control[0]);
                assert_eq!(game.engine_controls(Color::Black), control[1]);
                assert_eq!(game.can_move(), !game.engine_controls(side));
                assert_eq!(
                    game.prepare_analysis(9).is_some(),
                    control == [false, false]
                );
                game.cancel_search();
                let single_turn = control[0] != control[1] && game.engine_controls(side);
                assert_eq!(game.prepare_search(9, 150).is_some(), single_turn);
                game.cancel_search();
                match control {
                    [false, false] => assert_eq!(game.mode, GameMode::Analysis),
                    [true, true] => {
                        assert_eq!(game.mode, GameMode::Match);
                        assert!(game.prepare_match_search(side, 11, 150).is_none());
                        assert!(game.start_match([11, 22]));
                        let session = if side == Color::Red { 11 } else { 22 };
                        assert!(game.prepare_match_search(side, session, 150).is_some());
                    }
                    _ => {
                        assert_eq!(game.mode, GameMode::Play);
                        assert_eq!(
                            game.human_color,
                            if control[0] { Color::Black } else { Color::Red }
                        );
                    }
                }
                assert_eq!(board_snapshot(&game), before);
            }
        }
    }

    #[test]
    fn ownership_and_session_attachment_preserve_every_visible_line_and_undo() {
        for view in 0..3 {
            let mut game = GameState::default();
            let positions = play_line(&mut game, &OPENING);
            if view > 0 {
                assert!(game.navigate(1));
            }
            if view == 2 {
                game.play_user("b7e7".parse().unwrap()).unwrap();
                game.play_user("h0g2".parse().unwrap()).unwrap();
                assert!(game.navigate(2)); // Keep a future on the temporary line too.
            }
            let before = board_snapshot(&game);
            for control in [[false, false], [true, false], [false, true], [true, true]] {
                let revision = game.revision();
                game.set_engine_control(control);
                assert_eq!(game.revision(), revision + 1);
                assert_eq!(board_snapshot(&game), before);
            }
            assert!(game.start_match([11, 22]));
            assert_eq!(board_snapshot(&game), before);
            let side = game.position.side_to_move();
            let session = if side == Color::Red { 11 } else { 22 };
            let (old, request) = game.prepare_match_search(side, session, 150).unwrap();
            assert_request_replays_view(&game, &request);
            assert!(game.acknowledge_search(old, 73));
            let revision = game.revision();
            game.detach_match();
            assert_eq!(game.revision(), revision + 1);
            assert_eq!(game.engine_control(), [true, true]);
            assert_eq!(game.mode, GameMode::Match);
            assert_eq!(game.match_sessions(), None);
            assert_eq!(board_snapshot(&game), before);
            assert!(game.pending.is_none());
            assert!(!game.acknowledge_search(old, 73));
            assert!(!game.accepts_generation(session, 73, 73));
            assert!(game.prepare_match_search(side, session, 150).is_none());
            assert!(game.navigate(0));
            assert!(game.navigate(before.cursor));
            assert_eq!(board_snapshot(&game), before);
            assert!(game.return_to_mainline());
            assert_eq!(&game.position, positions.last().unwrap());
            assert_eq!(game.history().len(), OPENING.len());
        }
    }

    #[test]
    fn every_ownership_selection_rejects_old_ack_info_best_and_failure() {
        for source in [[false, false], [true, false], [true, true]] {
            for target in [[false, false], [true, false], [false, true], [true, true]] {
                let mut game = GameState::default();
                game.set_engine_control(source);
                let old = match source {
                    [false, false] => game.prepare_analysis(11).unwrap().0,
                    [true, false] => game.prepare_search(11, 150).unwrap().0,
                    _ => {
                        assert!(game.start_match([11, 22]));
                        game.prepare_match_search(Color::Red, 11, 150).unwrap().0
                    }
                };
                assert!(game.acknowledge_search(old, 73));
                let before = board_snapshot(&game);
                game.set_engine_control(target);
                assert_eq!(game.match_sessions(), None);
                assert!(!game.acknowledge_search(old, 73));
                assert!(!game.accepts_generation(11, 73, 73));
                assert!(!game.finish_analysis(11, 73, 73));
                assert!(!game.accept_engine_move(11, 73, 73, Some("h2e2")).unwrap());
                assert!(!game
                    .accept_match_move(Color::Red, 11, 73, 73, Some("h2e2"))
                    .unwrap());
                assert!(!game.fail_search(old));
                assert_eq!(board_snapshot(&game), before);
                let next = match target {
                    [false, false] => Some(game.prepare_analysis(11).unwrap().0),
                    [true, false] => Some(game.prepare_search(11, 150).unwrap().0),
                    [true, true] => {
                        assert!(game.start_match([33, 44]));
                        Some(game.prepare_match_search(Color::Red, 33, 150).unwrap().0)
                    }
                    _ => None,
                };
                if let Some(next) = next {
                    assert!(next.request > old.request);
                    assert!(next.revision > old.revision);
                    assert!(!game.acknowledge_search(old, 73));
                    assert!(!game.fail_search(old));
                    assert_eq!(game.pending.unwrap().ticket, next);
                    assert!(game.acknowledge_search(next, 91));
                    assert!(!game.accepts_generation(next.session, 73, 91));
                }
            }
        }
    }

    #[test]
    fn single_and_dual_engine_commits_fork_only_after_success_and_preserve_saved_future() {
        for dual in [false, true] {
            for variation in [false, true] {
                let mut game = GameState::default();
                let positions = play_line(&mut game, &OPENING);
                let mainline = game.mainline.clone();
                assert!(game.navigate(1));
                let text = if variation {
                    for text in ["b7e7", "h0g2", "h9g7"] {
                        game.play_user(text.parse().unwrap()).unwrap();
                    }
                    assert!(game.navigate(2));
                    "c3c4"
                } else {
                    "b7e7"
                };
                let before = board_snapshot(&game);
                let prefix = game.history()[..game.cursor()].to_vec();
                let side = game.position.side_to_move();
                if dual {
                    assert!(game.start_match([11, 22]));
                } else {
                    game.set_engine_control([side == Color::Red, side == Color::Black]);
                }
                assert_eq!(board_snapshot(&game), before);
                let session = if side == Color::Red { 11 } else { 22 };
                for best in [None, Some("0000"), Some("a0b1"), Some(text)] {
                    let (ticket, request) = if dual {
                        game.prepare_match_search(side, session, 150).unwrap()
                    } else {
                        game.prepare_search(session, 150).unwrap()
                    };
                    assert_eq!(request.moves.len(), prefix.len());
                    assert_request_replays_view(&game, &request);
                    assert!(game.acknowledge_search(ticket, ticket.request));
                    let accepted = if dual {
                        game.accept_match_move(side, session, ticket.request, ticket.request, best)
                    } else {
                        game.accept_engine_move(session, ticket.request, ticket.request, best)
                    };
                    if best == Some(text) {
                        assert_eq!(accepted, Ok(true));
                    } else {
                        assert!(accepted.is_err());
                        assert_eq!(board_snapshot(&game), before);
                    }
                }
                assert!(game.in_variation());
                assert_eq!(game.mainline, mainline);
                assert_eq!(&game.history()[..prefix.len()], prefix);
                assert_eq!(game.cursor(), prefix.len() + 1);
                assert_eq!(game.history().len(), game.cursor());
                let trial = game.position.clone();
                if dual {
                    assert!(game.finish_match(MatchOutcome::PlyLimit));
                    assert!(game.status_text().contains("最近运行"));
                    assert!(!game.status_text().contains("主线结果"));
                }
                assert!(game.navigate(0));
                assert!(game.navigate(prefix.len() + 1));
                assert_eq!(game.position, trial);
                assert!(game.return_to_mainline());
                assert_eq!(game.mainline, mainline);
                assert_eq!(&game.position, positions.last().unwrap());
                if dual {
                    assert_eq!(game.match_outcome(), Some(&MatchOutcome::PlyLimit));
                    assert!(game.can_move());
                }
            }
        }
    }

    #[test]
    fn switching_ownership_keeps_repetition_and_terminal_positions_terminal() {
        let mut game = GameState::default();
        let cycle = ["b0c2", "b9c7", "c2b0", "c7b9"];
        for text in cycle {
            game.play_user(text.parse().unwrap()).unwrap();
        }
        let repeated = board_snapshot(&game);
        for control in [[true, false], [false, true], [true, true], [false, false]] {
            game.set_engine_control(control);
            assert_eq!(board_snapshot(&game), repeated);
        }
        assert!(game.start_match([11, 22]));
        assert_eq!(board_snapshot(&game), repeated);
        game.detach_match();
        game.set_engine_control([false, false]);
        for text in cycle {
            game.play_user(text.parse().unwrap()).unwrap();
        }
        let terminal = board_snapshot(&game);
        assert_eq!(
            game.position.outcome(),
            GameOutcome::Draw(DrawReason::ThreefoldRepetition)
        );
        for control in [[true, false], [false, true], [true, true], [false, false]] {
            game.set_engine_control(control);
            assert_eq!(board_snapshot(&game), terminal);
            assert!(!game.can_move());
            assert!(game.prepare_search(11, 150).is_none());
            assert!(game.prepare_analysis(11).is_none());
        }
        assert!(game.start_match([33, 44]));
        assert_eq!(board_snapshot(&game), terminal);
        assert!(game.prepare_match_search(Color::Red, 33, 150).is_none());
        assert!(game.navigate(4));
        assert_eq!(board_snapshot(&game).position, repeated.position);
        assert!(game.navigate(8));
        assert_eq!(board_snapshot(&game), terminal);
    }

    #[test]
    fn human_moves_require_legal_move_and_correct_turn() {
        let mut game = GameState::default();
        game.set_engine_control([false, true]);
        let before = game.position.clone();
        assert!(game.play_user("a0b1".parse().unwrap()).is_err());
        assert_eq!(game.position, before);
        game.play_user("h2e2".parse().unwrap()).unwrap();
        assert_eq!(game.last_notation.as_deref(), Some("炮二平五"));
        assert!(game.play_user("b7e7".parse().unwrap()).is_err());
    }

    #[test]
    fn selection_only_offers_legal_human_destinations() {
        let mut game = GameState::default();
        game.click(25).unwrap();
        assert_eq!(game.selected, Some(25));
        assert!(game.legal_destinations().contains(&22));
        assert!(game.click(22).unwrap());
        assert_eq!(game.selected, None);
        assert!(game.legal_destinations().is_empty());
    }

    #[test]
    fn search_keeps_actual_move_history_and_requires_acknowledgement() {
        let mut game = GameState::default();
        game.set_engine_control([false, true]);
        game.play_user("h2e2".parse().unwrap()).unwrap();
        let (ticket, request) = game.prepare_search(3, 750).unwrap();
        assert_eq!(request.fen, STARTPOS_FEN);
        assert_eq!(request.moves, ["h2e2"]);
        assert_eq!(request.limits, SearchLimits::MoveTimeMs(750));
        assert!(game.take_move_feedback().is_some()); // Consume the manual move.
        assert!(!game.accept_engine_move(3, 5, 5, Some("b7e7")).unwrap());
        assert_eq!(game.take_move_feedback(), None);
        assert!(game.acknowledge_search(ticket, 5));
        for (session, generation, latest) in [(4, 5, 5), (3, 4, 5), (3, 5, 6)] {
            assert!(!game
                .accept_engine_move(session, generation, latest, Some("b7e7"))
                .unwrap());
            assert_eq!(game.take_move_feedback(), None);
        }
        assert!(game.accept_engine_move(3, 5, 5, Some("b7e7")).unwrap());
        assert_eq!(
            game.take_move_feedback(),
            Some(MoveFeedback {
                captured: false,
                gives_check: false,
                outcome: GameOutcome::Ongoing,
            })
        );
        assert_eq!(game.take_move_feedback(), None);
        assert!(game.can_move());
        assert!(game.pending.is_none());
        assert!(!game.accept_engine_move(3, 5, 5, Some("b7e7")).unwrap());
        assert_eq!(game.take_move_feedback(), None);
    }

    #[test]
    fn old_results_cannot_enter_a_new_game_even_if_the_move_is_legal() {
        let mut game = GameState::default();
        let old = black_search(&mut game, 1);
        game.acknowledge_search(old, 1);
        game.new_game(Color::Red);
        let new = black_search(&mut game, 1);
        assert_ne!(old, new);
        assert!(!game.acknowledge_search(old, 1));
        game.acknowledge_search(new, 3);
        let before = game.position.clone();
        assert!(!game.accept_engine_move(1, 1, 3, Some("b7e7")).unwrap());
        assert_eq!(game.position, before);
        assert!(game.accept_engine_move(1, 3, 3, Some("b7e7")).unwrap());
    }

    #[test]
    fn session_identity_is_required_even_when_generation_matches() {
        let mut game = GameState::default();
        let first = black_search(&mut game, 1);
        game.acknowledge_search(first, 1);
        game.cancel_search();
        let next = game.prepare_search(2, 500).unwrap().0;
        game.acknowledge_search(next, 1);
        assert!(!game.accept_engine_move(1, 1, 1, Some("b7e7")).unwrap());
        assert!(game.accept_engine_move(2, 1, 1, Some("b7e7")).unwrap());
    }

    #[test]
    fn canceled_request_cannot_acknowledge_or_fail_its_replacement() {
        let mut game = GameState::default();
        let first = black_search(&mut game, 1);
        game.cancel_search();
        let second = game.prepare_search(1, 500).unwrap().0;
        assert_ne!(first.request, second.request);
        assert!(!game.acknowledge_search(first, 7));
        assert!(!game.fail_search(first));
        assert_eq!(game.pending.unwrap().ticket, second);
        assert!(game.acknowledge_search(second, 9));
        assert!(!game.accept_engine_move(1, 9, 10, Some("b7e7")).unwrap());
        assert_eq!(game.pending.unwrap().ticket, second);
        assert!(game.fail_search(second));
        assert!(game.pending.is_none());
    }

    #[test]
    fn missing_or_illegal_engine_moves_keep_the_board_and_allow_retry() {
        for best in [None, Some("0000"), Some("a9b8")] {
            let mut game = GameState::default();
            let ticket = black_search(&mut game, 1);
            assert!(game.take_move_feedback().is_some());
            game.acknowledge_search(ticket, 1);
            let before = game.position.clone();
            assert!(game.accept_engine_move(1, 1, 1, best).is_err());
            assert_eq!(game.take_move_feedback(), None);
            assert_eq!(game.position, before);
            assert!(game.pending.is_none());
            assert!(game.prepare_search(1, 500).is_some());
        }
    }

    #[test]
    fn resignation_and_draw_prevent_further_moves_and_searches() {
        let mut game = GameState::default();
        let ticket = black_search(&mut game, 1);
        game.acknowledge_search(ticket, 1);
        game.resign();
        assert!(!game.accept_engine_move(1, 1, 1, Some("b7e7")).unwrap());
        assert!(game.prepare_search(1, 500).is_none());
        assert!(game.play_user("b7e7".parse().unwrap()).is_err());
        game.new_game(Color::Red);
        game.position = Position::from_fen(&STARTPOS_FEN.replace("0 1", "120 1")).unwrap();
        let before = game.position.clone();
        assert!(game.play_user("h2e2".parse().unwrap()).is_err());
        assert_eq!(game.position, before);
    }

    #[test]
    fn checkmate_is_recorded_immediately_after_the_winning_move() {
        let mut game = GameState {
            position: Position::from_fen("4k4/3P1R3/3R5/9/9/4P4/9/9/9/4K4 w - - 0 1").unwrap(),
            ..GameState::default()
        };
        assert_eq!(game.position.outcome(), GameOutcome::Ongoing);
        game.play_user("d7e7".parse().unwrap()).unwrap();
        assert_eq!(
            game.status,
            GameStatus::Finished(GameOutcome::Win {
                winner: Color::Red,
                reason: WinReason::Checkmate,
            })
        );
        assert!(game.prepare_search(1, 500).is_none());
        assert!(game.status_text().contains("将死"));
    }

    #[test]
    fn history_navigation_replays_each_ply_and_keeps_the_whole_line() {
        let mut game = GameState::default();
        let positions = play_line(&mut game, &OPENING);
        let history = game.history().to_vec();
        assert_eq!(history.len(), OPENING.len());
        assert_eq!(history[0].mv, "h2e2".parse::<Move>().unwrap());
        assert_eq!(history[0].notation, "炮二平五");
        for _ in 0..2 {
            for cursor in (0..positions.len()).rev().chain(0..positions.len()) {
                let revision = game.revision();
                assert!(game.navigate(cursor));
                assert_eq!(game.position, positions[cursor]);
                assert_eq!(game.take_move_feedback(), None);
                assert_eq!(game.history(), history);
                assert_eq!(game.cursor(), cursor);
                assert_eq!(game.undos.len(), cursor);
                assert_eq!(game.revision(), revision + 1);
                assert_eq!(game.mode, GameMode::Analysis);
                assert_eq!(game.last_move, cursor.checked_sub(1).map(|i| history[i].mv));
                assert_eq!(
                    game.last_notation.as_deref(),
                    cursor.checked_sub(1).map(|i| history[i].notation.as_str())
                );
            }
        }
        for cursor in [0, 3, 6, 1, 6, 0] {
            assert!(game.navigate(cursor));
            assert_eq!(game.position, positions[cursor]);
            assert_eq!(game.history(), history);
        }
    }

    #[test]
    fn navigation_preserves_repetition_and_perpetual_check_history() {
        for (fen, cycle, outcome) in [
            (
                "5k3/8r/9/9/9/9/9/9/R8/3K5 w - - 0 1",
                ["a1a2", "i8i7", "a2a1", "i7i8"],
                GameOutcome::Draw(DrawReason::ThreefoldRepetition),
            ),
            (
                "5k3/4R4/9/9/9/9/9/9/9/3K5 w - - 0 1",
                ["e8f8", "f9e9", "f8e8", "e9f9"],
                GameOutcome::Win {
                    winner: Color::Black,
                    reason: WinReason::PerpetualCheck,
                },
            ),
            (
                "3k5/9/9/9/9/9/9/9/4r4/5K3 b - - 0 1",
                ["e1f1", "f0e0", "f1e1", "e0f0"],
                GameOutcome::Win {
                    winner: Color::Red,
                    reason: WinReason::PerpetualCheck,
                },
            ),
            (
                "5k3/6R2/9/9/9/9/9/9/9/3K5 w - - 0 1",
                ["g8f8", "f9e9", "f8g8", "e9f9"],
                GameOutcome::Draw(DrawReason::ThreefoldRepetition),
            ),
        ] {
            let mut game = GameState {
                position: Position::from_fen(fen).unwrap(),
                ..GameState::default()
            };
            let moves: Vec<_> = cycle.into_iter().cycle().take(8).collect();
            let positions = play_line(&mut game, &moves);
            let history = game.history().to_vec();
            assert_eq!(game.status, GameStatus::Finished(outcome));
            for _ in 0..2 {
                for cursor in (0..positions.len()).rev().chain(0..positions.len()) {
                    assert!(game.navigate(cursor));
                    // Position equality includes the private gave_check history,
                    // clocks and repetition entries, not just board/hash/FEN.
                    assert_eq!(game.position, positions[cursor], "{fen}: ply {cursor}");
                    assert_eq!(game.history(), history);
                    assert_eq!(
                        game.status,
                        if cursor == 8 {
                            GameStatus::Finished(outcome)
                        } else {
                            GameStatus::Playing
                        }
                    );
                }
            }
            assert!(game.navigate(4));
            let (_, request) = game.prepare_analysis(5).unwrap();
            assert_eq!(request.fen, fen);
            assert_eq!(request.moves, moves[..4]);
            assert_request_replays_view(&game, &request);
            assert!(game.navigate(8));
            assert_eq!(game.position.outcome(), outcome);
            assert!(game.prepare_analysis(5).is_none());
        }
    }

    #[test]
    fn capture_and_sixty_move_clock_round_trip_through_navigation() {
        for (fen, text, expected) in [
            (
                "3k5/9/9/9/9/9/p8/R8/9/4K4 w - - 119 40",
                "a2a3",
                GameOutcome::Ongoing,
            ),
            (
                "3k5/9/9/9/9/9/P8/9/9/4K4 w - - 119 40",
                "a3a4",
                GameOutcome::Draw(DrawReason::SixtyMoveRule),
            ),
        ] {
            let mut game = GameState {
                position: Position::from_fen(fen).unwrap(),
                ..GameState::default()
            };
            let positions = play_line(&mut game, &[text]);
            for _ in 0..2 {
                assert!(game.navigate(0));
                assert_eq!(game.position, positions[0]);
                assert!(game.navigate(1));
                assert_eq!(game.position, positions[1]);
                assert_eq!(game.position.outcome(), expected);
            }
        }
    }

    #[test]
    fn temporary_variation_preserves_mainline_and_resignation_at_its_tip() {
        let mut game = GameState::default();
        play_line(&mut game, &OPENING);
        game.resign();
        let mainline = game.history().to_vec();
        let tip = game.position.clone();
        let result = game.status;
        assert!(game.navigate(1));
        assert_eq!(game.status, GameStatus::Playing);
        game.play_user("b7e7".parse().unwrap()).unwrap();
        game.play_user("h0g2".parse().unwrap()).unwrap();
        let trial_tip = game.position.clone();
        let variation = game.history().to_vec();
        assert!(game.in_variation());
        assert_eq!(game.mainline, mainline);
        assert!(game.status_text().contains("临时变化"));
        assert!(game.navigate(1));
        assert!(game.navigate(3));
        assert_eq!(game.position, trial_tip);
        assert_eq!(game.history(), variation);
        let revision = game.revision();
        assert!(game.return_to_mainline());
        assert_eq!(game.revision(), revision + 1);
        assert_eq!(game.mode, GameMode::Analysis);
        assert!(!game.in_variation());
        assert_eq!(game.position, tip);
        assert_eq!(game.history(), mainline);
        assert_eq!(game.cursor(), mainline.len());
        assert_eq!(game.status, result);

        // Ownership changes cannot lift a saved resignation. A trial can
        // still fork from an earlier, ongoing position.
        assert!(!game.can_move());
        assert!(game.navigate(1));
        game.play_user("b7e7".parse().unwrap()).unwrap();
        assert!(game.in_variation());
        assert_eq!(game.status, GameStatus::Playing);
        game.set_mode(GameMode::Play);
        assert_eq!(game.position, tip);
        assert_eq!(game.history(), mainline);
        assert_eq!(game.status, result);
        assert!(!game.can_move());
        assert!(!game.in_variation());
    }

    #[test]
    fn returning_from_a_trial_restores_the_mainline_checkmate_result() {
        let mut game = GameState {
            position: Position::from_fen("4k4/3P1R3/3R5/9/9/4P4/9/9/9/4K4 w - - 0 1").unwrap(),
            ..GameState::default()
        };
        game.play_user("d7e7".parse().unwrap()).unwrap();
        let tip = game.position.clone();
        let result = game.status;
        assert!(game.navigate(0));
        assert_eq!(game.status, GameStatus::Playing);
        game.play_user("d7c7".parse().unwrap()).unwrap();
        assert!(game.in_variation());
        assert!(game.return_to_mainline());
        assert_eq!(game.position, tip);
        assert_eq!(game.status, result);
        assert!(game.status_text().contains("将死"));
        assert!(!game.can_move());
        assert!(game.prepare_analysis(1).is_none());
    }

    #[test]
    fn explicit_continue_from_history_discards_only_the_future_prefix() {
        let mut game = GameState::default();
        let positions = play_line(&mut game, &OPENING);
        let history = game.history().to_vec();
        assert!(game.navigate(3));
        let pending = game.prepare_analysis(2).unwrap().0;
        let revision = game.revision();
        game.continue_play();
        assert_eq!(game.revision(), revision + 1);
        assert_eq!(game.mode, GameMode::Play);
        assert_eq!(game.position, positions[3]);
        assert_eq!(game.history(), &history[..3]);
        assert_eq!(game.cursor(), 3);
        assert!(!game.in_variation());
        assert!(game.pending.is_none());
        assert!(!game.acknowledge_search(pending, 77));
        let (ticket, request) = game.prepare_search(2, 100).unwrap();
        assert_eq!(request.moves, OPENING[..3]);
        assert_request_replays_view(&game, &request);
        assert!(game.acknowledge_search(ticket, 90));
        assert!(game
            .accept_engine_move(2, 90, 90, Some(OPENING[3]))
            .unwrap());
        assert_eq!(game.position, positions[4]);
        assert_eq!(game.history(), &history[..4]);
    }

    #[test]
    fn explicit_continue_adopts_the_active_variation_prefix_and_lifts_resignation() {
        let mut game = GameState::default();
        play_line(&mut game, &OPENING);
        game.resign();
        assert!(game.navigate(1));
        for text in ["b7e7", "h0g2", "h9g7"] {
            game.play_user(text.parse().unwrap()).unwrap();
        }
        assert!(game.navigate(3));
        let prefix = game.history()[..3].to_vec();
        let position = game.position.clone();
        let pending = game.prepare_analysis(2).unwrap().0;
        assert!(game.acknowledge_search(pending, 71));
        game.continue_play();
        assert_eq!(game.mode, GameMode::Play);
        assert_eq!(game.status, GameStatus::Playing);
        assert_eq!(game.position, position);
        assert_eq!(game.history(), prefix);
        assert!(!game.in_variation());
        assert!(game.pending.is_none());
        assert!(!game.finish_analysis(2, 71, 71));
        let (_, request) = game.prepare_search(2, 100).unwrap();
        assert_eq!(request.moves, ["h2e2", "b7e7", "h0g2"]);
        assert_request_replays_view(&game, &request);
        assert!(game.navigate(0));
        assert!(game.navigate(3));
        assert_eq!(game.position, position);
        assert!(game.return_to_mainline());
        assert_eq!(game.position, position);
        assert_eq!(game.history(), prefix);
    }

    #[test]
    fn invalid_trials_and_navigation_leave_all_view_and_search_state_unchanged() {
        let mut game = GameState::default();
        play_line(&mut game, &OPENING);
        assert!(game.navigate(1));
        for in_variation in [false, true] {
            if in_variation {
                game.play_user("b7e7".parse().unwrap()).unwrap();
            }
            let ticket = game.prepare_analysis(4).unwrap().0;
            assert!(game.acknowledge_search(ticket, 80));
            game.selected = Some(if in_variation { 19 } else { 64 });
            let position = game.position.clone();
            let history = game.history().to_vec();
            let mainline = game.mainline.clone();
            let cursor = game.cursor();
            let revision = game.revision();
            let pending = game.pending;
            let selected = game.selected;
            let last = (game.last_move, game.last_notation.clone());
            let status = game.status;
            let root = game.root_fen.clone();
            assert!(game.can_move());
            assert!(game.play_user("a0b1".parse().unwrap()).is_err());
            assert!(game.play_user(Move { from: 255, to: 0 }).is_err());
            assert!(!game.navigate(history.len() + 1));
            assert_eq!(game.position, position);
            assert_eq!(game.history(), history);
            assert_eq!(game.mainline, mainline);
            assert_eq!(game.in_variation(), in_variation);
            assert_eq!(game.cursor(), cursor);
            assert_eq!(game.undos.len(), cursor);
            assert_eq!(game.revision(), revision);
            assert_eq!(game.pending, pending);
            assert_eq!(game.selected, selected);
            assert_eq!((game.last_move, game.last_notation.clone()), last);
            assert_eq!(game.status, status);
            assert_eq!(game.root_fen, root);
            assert_eq!(game.mode, GameMode::Analysis);
            assert!(game.accepts_generation(4, 80, 80));
            game.cancel_search();
        }
    }

    #[test]
    fn analysis_allows_clicking_the_current_side_during_a_pending_search() {
        let mut game = GameState::default();
        game.play_user("h2e2".parse().unwrap()).unwrap();
        game.set_mode(GameMode::Analysis);
        let ticket = game.prepare_analysis(3).unwrap().0;
        assert!(game.acknowledge_search(ticket, 27));
        assert!(game.can_move());
        assert!(!game.click(19).unwrap()); // Red's cannon is not the side to move.
        assert_eq!(game.selected, None);
        assert!(!game.click(64).unwrap()); // Black's b7 cannon.
        assert_eq!(game.selected, Some(64));
        assert!(game.legal_destinations().contains(&67));
        let revision = game.revision();
        assert!(game.click(67).unwrap());
        assert_eq!(game.last_move, Some("b7e7".parse().unwrap()));
        assert_eq!(game.revision(), revision + 1);
        assert_eq!(game.position.side_to_move(), Color::Red);
        assert!(!game.in_variation());
        assert!(game.selected.is_none());
        assert!(game.pending.is_none());
        assert_eq!(game.mainline.len(), 2);
        assert!(!game.acknowledge_search(ticket, 27));
        assert!(!game.accepts_generation(3, 27, 27));
        let red_ticket = game.prepare_analysis(3).unwrap().0;
        assert!(game.acknowledge_search(red_ticket, 42));
        assert!(game.accepts_generation(3, 42, 42));
        game.play_user("h0g2".parse().unwrap()).unwrap();
        assert!(game.pending.is_none());
    }

    #[test]
    fn analysis_requests_use_root_and_only_the_applied_active_prefix() {
        let mut game = GameState::default();
        play_line(&mut game, &OPENING);
        assert!(game.prepare_analysis(1).is_none());
        assert!(game.navigate(2));
        let (_, request) = game.prepare_analysis(1).unwrap();
        assert_eq!(request.fen, STARTPOS_FEN);
        assert_eq!(request.moves, OPENING[..2]);
        assert_eq!(request.limits, SearchLimits::Infinite);
        assert_eq!(game.pending.unwrap().purpose, SearchPurpose::Analysis);
        assert_request_replays_view(&game, &request);
        assert!(game.prepare_search(1, 100).is_none());
        assert!(game.prepare_analysis(1).is_none());

        assert!(game.navigate(0));
        let (_, request) = game.prepare_analysis(1).unwrap();
        assert_eq!(request.fen, STARTPOS_FEN);
        assert!(request.moves.is_empty());
        assert_request_replays_view(&game, &request);

        assert!(game.navigate(1));
        game.play_user("b7e7".parse().unwrap()).unwrap();
        game.play_user("h0g2".parse().unwrap()).unwrap();
        assert!(game.navigate(2));
        let (_, request) = game.prepare_analysis(1).unwrap();
        assert_eq!(request.fen, STARTPOS_FEN);
        assert_eq!(request.moves, ["h2e2", "b7e7"]);
        assert_eq!(game.history().len(), 3);
        assert_eq!(game.mainline.len(), OPENING.len());
        assert_request_replays_view(&game, &request);

        assert!(game.return_to_mainline());
        let (_, request) = game.prepare_analysis(1).unwrap();
        assert_eq!(request.moves, OPENING);
        assert_request_replays_view(&game, &request);
    }

    #[test]
    fn analysis_results_and_pv_are_silent_but_manual_variations_publish_feedback() {
        let mut game = GameState::default();
        for text in OPENING {
            game.play_user(text.parse().unwrap()).unwrap();
        }
        assert!(game.navigate(1));
        assert_eq!(game.take_move_feedback(), None);
        let ticket = game.prepare_analysis(7).unwrap().0;
        assert!(game.acknowledge_search(ticket, 31));
        let before = board_snapshot(&game);
        let mut analysis = crate::analysis::AnalysisState::default();
        analysis.begin(&game.position);
        analysis.update(&xiangqi_engine::SearchInfo {
            pv: vec!["b7e7".into(), "h0g2".into()],
            ..xiangqi_engine::SearchInfo::default()
        });
        assert_eq!(analysis.lines()[0].moves.len(), 2);
        assert_eq!(game.take_move_feedback(), None);
        assert!(!game.accept_engine_move(7, 31, 31, Some("b7e7")).unwrap());
        assert!(game.finish_analysis(7, 31, 31));
        assert_eq!(game.take_move_feedback(), None);
        assert_eq!(board_snapshot(&game), before);

        let next = game.prepare_analysis(7).unwrap().0;
        assert!(game.acknowledge_search(next, 32));
        game.play_user("b7e7".parse().unwrap()).unwrap();
        assert!(game.in_variation());
        assert_eq!(game.mode, GameMode::Analysis);
        assert_eq!(
            game.take_move_feedback(),
            Some(MoveFeedback {
                captured: false,
                gives_check: false,
                outcome: GameOutcome::Ongoing,
            })
        );
        assert_eq!(game.take_move_feedback(), None);
        assert!(!game.finish_analysis(7, 32, 32));
        assert!(!game.accept_engine_move(7, 32, 32, Some("h0g2")).unwrap());
        assert_eq!(game.take_move_feedback(), None);
        for cursor in [0, 2, 1, 2] {
            assert!(game.navigate(cursor));
            assert_eq!(game.take_move_feedback(), None);
        }
        assert!(game.return_to_mainline());
        assert_eq!(game.take_move_feedback(), None);
    }

    #[test]
    fn analysis_completion_never_applies_a_move_or_consumes_a_play_search() {
        let mut game = GameState::default();
        game.new_game(Color::Black);
        let play = game.prepare_search(7, 200).unwrap().0;
        assert_eq!(game.pending.unwrap().purpose, SearchPurpose::Play);
        assert!(game.acknowledge_search(play, 14));
        assert!(!game.finish_analysis(7, 14, 14));
        assert_eq!(game.pending.unwrap().ticket, play);
        game.set_mode(GameMode::Analysis);
        let analysis = game.prepare_analysis(7).unwrap().0;
        assert!(!game.accepts_generation(7, 31, 31));
        assert!(!game.acknowledge_search(play, 14));
        assert!(game.acknowledge_search(analysis, 31));
        assert!(!game.acknowledge_search(analysis, 32));
        assert!(!game.accepts_generation(8, 31, 31));
        assert!(!game.accepts_generation(7, 31, 32));
        assert!(game.accepts_generation(7, 31, 31));
        let position = game.position.clone();
        let revision = game.revision();
        assert!(!game.accept_engine_move(7, 31, 31, Some("h2e2")).unwrap());
        assert_eq!(game.pending.unwrap().ticket, analysis);
        assert!(!game.finish_analysis(8, 31, 31));
        assert!(!game.finish_analysis(7, 31, 32));
        assert!(game.finish_analysis(7, 31, 31));
        assert!(!game.finish_analysis(7, 31, 31));
        assert_eq!(game.position, position);
        assert_eq!(game.revision(), revision);
        assert!(game.history().is_empty());
        assert_eq!(game.cursor(), 0);
        assert!(game.pending.is_none());
    }

    #[test]
    fn fast_navigation_rejects_old_ack_info_and_best_even_at_the_same_hash() {
        let mut game = GameState {
            position: Position::from_fen("5k3/8r/9/9/9/9/9/9/R8/3K5 w - - 0 1").unwrap(),
            ..GameState::default()
        };
        play_line(&mut game, &["a1a2", "i8i7", "a2a1", "i7i8"]);
        assert!(game.navigate(0));
        let root_hash = game.position.zobrist_hash();
        let first = game.prepare_analysis(9).unwrap().0;
        assert!(game.acknowledge_search(first, 17));
        assert!(game.navigate(4));
        assert_eq!(game.position.zobrist_hash(), root_hash);
        assert_eq!(game.position.history_hashes().len(), 5);
        let second = game.prepare_analysis(9).unwrap().0;
        assert!(second.revision > first.revision);
        assert!(!game.acknowledge_search(first, 17));
        assert!(!game.accepts_generation(9, 17, 17));
        assert!(!game.finish_analysis(9, 17, 17));
        assert!(!game.accept_engine_move(9, 17, 17, Some("a1a2")).unwrap());
        assert!(!game.fail_search(first));
        assert!(game.acknowledge_search(second, 35));
        let revision = game.revision();
        assert!(game.navigate(4));
        assert_eq!(game.revision(), revision + 1);
        assert!(!game.accepts_generation(9, 35, 35));
        let third = game.prepare_analysis(9).unwrap().0;
        assert!(game.navigate(0));
        assert!(!game.acknowledge_search(third, 58));
        let fourth = game.prepare_analysis(9).unwrap().0;
        assert!(!game.acknowledge_search(third, 58));
        assert!(game.acknowledge_search(fourth, 81));
        assert!(!game.accepts_generation(9, 58, 81));
        assert!(game.accepts_generation(9, 81, 81));
        assert!(!game.finish_analysis(9, 58, 81));
        assert_eq!(game.pending.unwrap().ticket, fourth);
        assert_eq!(game.position.history_hashes().len(), 1);
        assert_eq!(game.history().len(), 4);
    }

    #[test]
    fn mode_switches_restore_saved_tip_and_invalidate_both_search_purposes() {
        let mut game = GameState::default();
        let play = black_search(&mut game, 2);
        assert!(game.acknowledge_search(play, 13));
        let mainline_tip = game.position.clone();
        let revision = game.revision();
        game.set_mode(GameMode::Analysis);
        assert_eq!(game.revision(), revision + 1);
        assert!(game.pending.is_none());
        assert_eq!(game.position, mainline_tip);
        assert!(!game.accepts_generation(2, 13, 13));
        assert!(!game.accept_engine_move(2, 13, 13, Some("b7e7")).unwrap());
        assert!(game.prepare_search(2, 100).is_none());
        assert!(game.navigate(0));
        game.play_user("b2e2".parse().unwrap()).unwrap();
        assert!(game.in_variation());
        let analysis = game.prepare_analysis(2).unwrap().0;
        assert!(game.acknowledge_search(analysis, 29));
        game.set_mode(GameMode::Play);
        assert_eq!(game.position, mainline_tip);
        assert_eq!(game.history().len(), 1);
        assert!(!game.in_variation());
        assert!(game.pending.is_none());
        assert!(!game.finish_analysis(2, 29, 29));
        assert!(!game.acknowledge_search(analysis, 29));
        assert!(game.prepare_analysis(2).is_none());
        let replacement = game.prepare_search(2, 100).unwrap().0;
        assert!(game.acknowledge_search(replacement, 47));
        assert!(!game.accept_engine_move(2, 13, 47, Some("b7e7")).unwrap());
        let revision = game.revision();
        game.set_mode(GameMode::Play);
        assert_eq!(game.revision(), revision + 1);
        assert!(game.pending.is_none());
        assert_eq!(game.position, mainline_tip);
        assert!(!game.accepts_generation(2, 47, 47));
        game.set_mode(GameMode::Analysis);
        let analysis = game.prepare_analysis(2).unwrap().0;
        let revision = game.revision();
        game.set_mode(GameMode::Analysis);
        assert_eq!(game.revision(), revision + 1);
        assert!(!game.acknowledge_search(analysis, 59));
    }

    #[test]
    fn new_game_clears_variation_results_and_history_without_reusing_tickets() {
        let mut game = GameState::default();
        play_line(&mut game, &OPENING);
        game.resign();
        assert!(game.navigate(1));
        game.play_user("b7e7".parse().unwrap()).unwrap();
        let analysis = game.prepare_analysis(3).unwrap().0;
        assert!(game.acknowledge_search(analysis, 19));
        let revision = game.revision();
        game.new_game(Color::Black);
        assert_eq!(game.revision(), revision + 1);
        assert_eq!(game.mode, GameMode::Play);
        assert_eq!(game.status, GameStatus::Playing);
        assert_eq!(game.position, Position::startpos());
        assert!(game.history().is_empty());
        assert_eq!(game.cursor(), 0);
        assert!(!game.in_variation());
        assert!(game.undos.is_empty());
        assert!(game.last_move.is_none());
        assert!(game.last_notation.is_none());
        assert!(game.selected.is_none());
        assert!(game.pending.is_none());
        assert!(!game.acknowledge_search(analysis, 19));
        assert!(!game.finish_analysis(3, 19, 19));
        let (ticket, request) = game.prepare_search(3, 100).unwrap();
        assert!(ticket.request > analysis.request);
        assert_eq!(request.fen, STARTPOS_FEN);
        assert!(request.moves.is_empty());
    }

    fn match_line(game: &mut GameState, moves: &[&str]) {
        for text in moves {
            let side = game.position.side_to_move();
            let session = match side {
                Color::Red => 11,
                Color::Black => 22,
            };
            let (ticket, request) = game.prepare_match_search(side, session, 150).unwrap();
            assert_request_replays_view(game, &request);
            assert_eq!(request.fen, STARTPOS_FEN);
            assert_eq!(request.moves.len(), game.cursor());
            let generation = ticket.request * 7;
            assert!(game.acknowledge_search(ticket, generation));
            assert!(game
                .accept_match_move(side, session, generation, generation, Some(text))
                .unwrap());
        }
    }

    #[test]
    fn dual_ownership_requires_sessions_and_start_attaches_to_visible_history() {
        let mut game = GameState::default();
        play_line(&mut game, &OPENING);
        assert!(game.navigate(2));
        let old = game.prepare_analysis(4).unwrap().0;
        assert!(game.acknowledge_search(old, 80));
        let position = game.position.clone();
        let history = game.history().to_vec();
        game.set_mode(GameMode::Match);
        assert_eq!(game.position, position);
        assert_eq!(game.history(), history);
        assert_eq!(game.cursor(), 2);
        assert_eq!(game.match_sessions(), None);
        assert!(!game.can_move());
        assert!(game.pending.is_none());
        assert!(game.prepare_match_search(Color::Red, 11, 150).is_none());
        assert!(game.prepare_analysis(4).is_none());
        assert!(game.prepare_search(4, 150).is_none());
        assert_eq!(game.engine_control(), [true, true]);
        assert!(!game.start_match([11, 11]));
        assert_eq!(game.position, position);
        assert_eq!(game.history(), history);
        assert!(game.start_match([11, 22]));
        assert_eq!(game.mode, GameMode::Match);
        assert_eq!(game.position, position);
        assert_eq!(game.history(), history);
        assert_eq!(game.cursor(), 2);
        assert_eq!(game.match_sessions(), Some([11, 22]));
        assert!(game.match_active());
        assert!(game.match_outcome().is_none());
        assert!(!game.acknowledge_search(old, 80));
        assert!(game.play_user("h2e2".parse().unwrap()).is_err());
        assert!(!game.click(25).unwrap());
        assert!(game.selected.is_none());
        assert!(game.legal_destinations().is_empty());
        let (ticket, request) = game.prepare_match_search(Color::Red, 11, 150).unwrap();
        assert_eq!(request.fen, STARTPOS_FEN);
        assert_eq!(request.moves, OPENING[..2]);
        assert_request_replays_view(&game, &request);
        assert_eq!(request.limits, SearchLimits::MoveTimeMs(150));
        assert!(ticket.request > old.request);
        assert_eq!(game.pending.unwrap().purpose, SearchPurpose::Match);
    }

    #[test]
    fn match_requests_alternate_roles_and_include_every_committed_ply() {
        let mut game = GameState::default();
        assert!(game.start_match([11, 22]));
        for (ply, text) in OPENING.into_iter().enumerate() {
            let side = game.position.side_to_move();
            let session = if side == Color::Red { 11 } else { 22 };
            assert!(game
                .prepare_match_search(side.opposite(), session, 150)
                .is_none());
            assert!(game
                .prepare_match_search(side, if session == 11 { 22 } else { 11 }, 150)
                .is_none());
            assert!(game.prepare_match_search(side, session, 0).is_none());
            let (ticket, request) = game.prepare_match_search(side, session, 150).unwrap();
            assert_eq!(request.fen, STARTPOS_FEN);
            assert_eq!(request.moves, OPENING[..ply]);
            assert_request_replays_view(&game, &request);
            assert!(game.prepare_match_search(side, session, 150).is_none());
            assert!(!game.can_move());
            assert!(!game
                .accept_engine_move(session, 71, 71, Some(text))
                .unwrap());
            assert!(!game.finish_analysis(session, 71, 71));
            assert!(!game
                .accept_match_move(side, session, 71, 71, Some(text))
                .unwrap());
            assert_eq!(game.take_move_feedback(), None);
            assert!(game.acknowledge_search(ticket, 71));
            assert!(game
                .accept_match_move(side, session, 71, 71, Some(text))
                .unwrap());
            assert_eq!(
                game.take_move_feedback(),
                Some(MoveFeedback {
                    captured: false,
                    gives_check: false,
                    outcome: GameOutcome::Ongoing,
                })
            );
            assert_eq!(game.take_move_feedback(), None);
            assert!(!game
                .accept_match_move(side, session, 71, 71, Some(text))
                .unwrap());
            assert_eq!(game.take_move_feedback(), None);
            assert!(game.pending.is_none());
            assert_eq!(game.position.side_to_move(), side.opposite());
            assert_eq!(game.cursor(), ply + 1);
            assert_eq!(game.history().len(), ply + 1);
            assert!(!game.in_variation());
        }
    }

    #[test]
    fn match_acceptance_requires_role_session_revision_request_actual_and_latest_generation() {
        let mut game = GameState::default();
        assert!(game.start_match([11, 22]));
        let first = game.prepare_match_search(Color::Red, 11, 150).unwrap().0;
        game.cancel_search();
        let second = game.prepare_match_search(Color::Red, 11, 150).unwrap().0;
        assert_eq!(first.revision, second.revision);
        assert_ne!(first.request, second.request);
        assert!(!game.acknowledge_search(first, 8));
        assert!(!game.fail_search(first));
        for wrong in [
            SearchTicket {
                session: 22,
                ..second
            },
            SearchTicket {
                revision: second.revision + 1,
                ..second
            },
            SearchTicket {
                request: second.request + 1,
                ..second
            },
        ] {
            assert!(!game.acknowledge_search(wrong, 8));
        }
        assert!(game.acknowledge_search(second, 8));
        assert!(!game.acknowledge_search(second, 9));
        let before = game.position.clone();
        for (side, session, generation, latest) in [
            (Color::Black, 11, 8, 8),
            (Color::Red, 22, 8, 8),
            (Color::Black, 22, 8, 8),
            (Color::Red, 11, 7, 8),
            (Color::Red, 11, 8, 9),
        ] {
            assert!(!game
                .accept_match_move(side, session, generation, latest, Some("h2e2"))
                .unwrap());
            assert_eq!(game.position, before);
            assert_eq!(game.pending.unwrap().ticket, second);
        }
        assert!(game.navigate(0));
        assert_eq!(game.engine_control(), [false, false]);
        assert_eq!(game.match_sessions(), None);
        assert!(game.start_match([33, 44]));
        let third = game.prepare_match_search(Color::Red, 33, 150).unwrap().0;
        assert!(third.revision > second.revision);
        assert!(!game.acknowledge_search(second, 8));
        assert!(!game.accepts_generation(11, 8, 8));
        assert!(game.acknowledge_search(third, 12));
        assert!(game
            .accept_match_move(Color::Red, 33, 12, 12, Some("h2e2"))
            .unwrap());
        assert!(!game
            .accept_match_move(Color::Red, 33, 12, 12, Some("h2e2"))
            .unwrap());
        let black = game.prepare_match_search(Color::Black, 44, 150).unwrap().0;
        assert!(game.acknowledge_search(black, 12));
        assert!(!game
            .accept_match_move(Color::Red, 33, 12, 12, Some("h7e7"))
            .unwrap());
        assert_eq!(game.pending.unwrap().ticket, black);
        assert!(game
            .accept_match_move(Color::Black, 44, 12, 12, Some("h7e7"))
            .unwrap());
        game.new_game(Color::Black);
        assert!(!game.acknowledge_search(black, 12));
        assert!(!game
            .accept_match_move(Color::Black, 44, 12, 12, Some("h7e7"))
            .unwrap());
        assert_eq!(game.match_sessions(), None);
    }

    #[test]
    fn invalid_match_bestmoves_never_change_position_or_history() {
        for best in [None, Some("0000"), Some("resign"), Some("a0b1")] {
            let mut game = GameState::default();
            assert!(game.start_match([11, 22]));
            let ticket = game.prepare_match_search(Color::Red, 11, 150).unwrap().0;
            assert!(game.acknowledge_search(ticket, 17));
            let before = game.position.clone();
            let revision = game.revision();
            assert!(game
                .accept_match_move(Color::Red, 11, 17, 17, best)
                .is_err());
            assert_eq!(game.take_move_feedback(), None);
            assert_eq!(game.position, before);
            assert!(game.history().is_empty());
            assert_eq!(game.revision(), revision);
            assert!(game.pending.is_none());
            assert!(game.last_move.is_none());
        }
    }

    #[test]
    fn match_outcomes_latch_and_survive_review_variations_and_mainline_return() {
        for outcome in [
            MatchOutcome::Stopped,
            MatchOutcome::PlyLimit,
            MatchOutcome::EngineFailure {
                side: Color::Red,
                reason: "invalid move".into(),
            },
            MatchOutcome::StartupFailure {
                side: Some(Color::Black),
                reason: "handshake".into(),
            },
            MatchOutcome::Rules(GameOutcome::Draw(DrawReason::ThreefoldRepetition)),
        ] {
            let mut game = GameState::default();
            assert!(game.start_match([11, 22]));
            match_line(&mut game, &OPENING);
            let mainline = game.history().to_vec();
            let tip = game.position.clone();
            let ticket = game.prepare_match_search(Color::Red, 11, 150).unwrap().0;
            assert!(game.acknowledge_search(ticket, 90));
            assert!(!game.finish_match(MatchOutcome::Rules(GameOutcome::Ongoing)));
            assert!(game.last_move_feedback.is_some());
            assert!(game.finish_match(outcome.clone()));
            assert_eq!(game.take_move_feedback(), None);
            assert!(game.pending.is_none());
            assert!(!game.match_active());
            assert!(game.is_playing());
            assert_eq!(game.engine_control(), [false, false]);
            assert_eq!(game.match_sessions(), None);
            assert!(!game.finish_match(MatchOutcome::Stopped));
            assert!(!game.acknowledge_search(ticket, 90));
            assert!(!game
                .accept_match_move(Color::Red, 11, 90, 90, Some("c3c4"))
                .unwrap());
            assert_eq!(game.match_outcome(), Some(&outcome));
            assert!(game.navigate(1));
            assert_eq!(game.status, GameStatus::Playing);
            assert_eq!(game.match_outcome(), Some(&outcome));
            assert!(game.status_text().contains(&outcome.to_string()));
            game.play_user("b7e7".parse().unwrap()).unwrap();
            assert!(game.in_variation());
            assert_eq!(game.match_outcome(), Some(&outcome));
            assert!(game.return_to_mainline());
            assert_eq!(game.position, tip);
            assert_eq!(game.history(), mainline);
            assert_eq!(game.match_outcome(), Some(&outcome));
            assert!(game.can_move());
            assert!(game.prepare_analysis(33).is_some());
            game.set_engine_control([true, true]);
            assert!(!game.can_move());
            assert!(game.prepare_match_search(Color::Red, 11, 150).is_none());
            assert_eq!(game.match_outcome(), Some(&outcome));
            game.set_engine_control([true, false]);
            assert!(game.prepare_search(33, 150).is_some());
            assert_eq!(game.match_outcome(), Some(&outcome));
            game.set_engine_control([false, false]);
            game.play_user("c3c4".parse().unwrap()).unwrap();
            assert!(!game.in_variation());
            assert_eq!(&game.history()[..mainline.len()], mainline);
            assert_eq!(game.history().len(), mainline.len() + 1);
            assert_eq!(game.match_outcome(), Some(&outcome));
            assert!(game.navigate(2));
            game.continue_play();
            assert!(game.match_outcome().is_none());
            assert_eq!(game.match_sessions(), None);
            assert_eq!(game.history().len(), 2);
            assert!(game.prepare_search(33, 150).is_some());
        }
    }

    #[test]
    fn new_match_clears_saved_match_result_without_reusing_requests() {
        let mut game = GameState::default();
        assert!(game.start_match([11, 22]));
        let old = game.prepare_match_search(Color::Red, 11, 150).unwrap().0;
        assert!(game.finish_match(MatchOutcome::Stopped));
        assert!(game.start_match([33, 44]));
        let next = game.prepare_match_search(Color::Red, 33, 150).unwrap().0;
        assert!(next.request > old.request);
        assert!(next.revision > old.revision);
        assert!(game.match_outcome().is_none());
        assert!(!game.acknowledge_search(old, 1));
        assert!(game.acknowledge_search(next, 1));
        assert!(!game
            .accept_match_move(Color::Red, 11, 1, 1, Some("h2e2"))
            .unwrap());
        assert!(game
            .accept_match_move(Color::Red, 33, 1, 1, Some("h2e2"))
            .unwrap());
    }

    fn assert_fresh_setup_root(game: &GameState, expected: &Position) {
        let canonical = Position::from_fen(&expected.to_fen()).unwrap();
        assert_eq!(game.position, canonical);
        assert_eq!(game.root_fen, canonical.to_fen());
        assert_eq!(game.position.history_hashes(), &[canonical.zobrist_hash()]);
        assert_eq!(game.mode, GameMode::Analysis);
        assert_eq!(game.engine_control(), [false, false]);
        assert!(game.mainline.is_empty());
        assert!(game.variation.is_none());
        assert_eq!(game.cursor(), 0);
        assert!(game.undos.is_empty());
        assert!(game.mainline_resignation.is_none());
        assert!(game.match_sessions().is_none());
        assert!(game.match_outcome().is_none());
        assert!(game.selected.is_none());
        assert!(game.pending.is_none());
        assert!(game.last_move.is_none());
        assert!(game.last_notation.is_none());
        assert!(game.last_move_feedback.is_none());
        assert_eq!(
            game.status,
            match canonical.outcome() {
                GameOutcome::Ongoing => GameStatus::Playing,
                outcome => GameStatus::Finished(outcome),
            },
        );
    }

    #[test]
    fn replace_position_adopts_history_variation_and_resigned_views_as_fresh_roots() {
        for view in 0..3 {
            let mut game = GameState::default();
            game.new_game(Color::Black);
            play_line(&mut game, &OPENING);
            game.resign();
            if view > 0 {
                assert!(game.navigate(1));
            }
            if view == 2 {
                game.play_user("b7e7".parse().unwrap()).unwrap();
            }
            assert!(game.mainline_resignation.is_some());
            let pending = game.prepare_analysis(9).map(|(ticket, _)| ticket);
            if let Some(ticket) = pending {
                assert!(game.acknowledge_search(ticket, 73));
                assert!(!game.click(if view == 1 { 64 } else { 7 }).unwrap());
                assert!(game.selected.is_some());
            }
            let source = game.position.clone();
            assert!(source.history_hashes().len() > 1);
            let revision = game.revision();
            let next_request = game.next_request;
            game.replace_position(source.clone()).unwrap();
            assert_fresh_setup_root(&game, &source);
            assert_eq!(game.human_color, Color::Black);
            assert_eq!(game.revision(), revision + 1);
            assert_eq!(game.next_request, next_request);
            if let Some(ticket) = pending {
                assert!(!game.acknowledge_search(ticket, 73));
                assert!(!game.finish_analysis(9, 73, 73));
            }
            let (ticket, request) = game.prepare_analysis(9).unwrap();
            assert!(ticket.request > next_request);
            assert_eq!(request.fen, source.to_fen());
            assert!(request.moves.is_empty());
            assert_request_replays_view(&game, &request);
            game.cancel_search();
            game.return_to_mainline();
            assert!(game.history().is_empty());
            assert_eq!(game.position.to_fen(), source.to_fen());
        }
    }

    #[test]
    fn replace_position_clears_run_result_and_match_attaches_to_edited_black_root() {
        let imported =
            Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 17 23")).unwrap();
        for outcome in [
            MatchOutcome::Stopped,
            MatchOutcome::PlyLimit,
            MatchOutcome::EngineFailure {
                side: Color::Black,
                reason: "test failure".into(),
            },
        ] {
            let mut game = GameState::default();
            assert!(game.start_match([11, 22]));
            match_line(&mut game, &OPENING);
            assert!(game.finish_match(outcome));
            assert!(game.navigate(1));
            game.play_user("b7e7".parse().unwrap()).unwrap();
            let old = game.prepare_analysis(9).unwrap().0;
            assert!(game.acknowledge_search(old, 73));
            let revision = game.revision();
            game.replace_position(imported.clone()).unwrap();
            assert_fresh_setup_root(&game, &imported);
            assert_eq!(game.revision(), revision + 1);
            assert!(!game.acknowledge_search(old, 73));
            assert!(!game
                .accept_match_move(Color::Red, 11, 73, 73, Some("h2e2"))
                .unwrap());
            let (analysis, request) = game.prepare_analysis(9).unwrap();
            assert!(analysis.request > old.request);
            assert_eq!(request.fen, imported.to_fen());
            assert!(request.moves.is_empty());
            let revision = game.revision();
            assert!(!game.start_match([33, 33]));
            assert_eq!(game.revision(), revision);
            assert_eq!(game.position, imported);
            assert_eq!(game.pending.unwrap().ticket, analysis);
            assert!(game.start_match([33, 44]));
            assert_eq!(game.position, imported);
            assert_eq!(game.mode, GameMode::Match);
            assert_eq!(game.engine_control(), [true, true]);
            assert_eq!(game.human_color, Color::Red);
            assert_eq!(game.match_sessions(), Some([33, 44]));
            assert!(game.match_outcome().is_none());
            assert!(!game.acknowledge_search(analysis, 96));
            let (ticket, request) = game.prepare_match_search(Color::Black, 44, 100).unwrap();
            assert!(ticket.request > analysis.request);
            assert!(ticket.revision > analysis.revision);
            assert_eq!(request.fen, imported.to_fen());
            assert!(request.moves.is_empty());
            assert_request_replays_view(&game, &request);
            assert!(game.acknowledge_search(ticket, 97));
            assert!(game
                .accept_match_move(Color::Black, 44, 97, 97, Some("h7e7"))
                .unwrap());
            assert_eq!(game.history()[0].mover, Color::Black);
            assert_eq!(game.history()[0].fullmove_number, 23);
            assert_eq!(game.position.fullmove_number(), 24);
        }
    }

    #[test]
    fn invalid_position_replacement_keeps_every_game_and_search_field_atomic() {
        for match_result in [false, true] {
            let mut game = GameState::default();
            if match_result {
                assert!(game.start_match([11, 22]));
                match_line(&mut game, &OPENING);
                assert!(game.finish_match(MatchOutcome::Stopped));
            } else {
                play_line(&mut game, &OPENING);
                game.resign();
            }
            assert!(game.navigate(1));
            game.play_user("b7e7".parse().unwrap()).unwrap();
            let ticket = game.prepare_analysis(9).unwrap().0;
            assert!(game.acknowledge_search(ticket, 73));
            assert!(!game.click(7).unwrap());
            let position = game.position.clone();
            let mainline = game.mainline.clone();
            let variation = game.variation.clone();
            let undos = format!("{:?}", game.undos);
            let root = game.root_fen.clone();
            let cursor = game.cursor();
            let revision = game.revision();
            let next_request = game.next_request;
            let pending = game.pending;
            let human_color = game.human_color;
            let mode = game.mode;
            let status = game.status;
            let selected = game.selected;
            let last = (game.last_move, game.last_notation.clone());
            let resignation = game.mainline_resignation;
            let sessions = game.match_sessions();
            let outcome = game.match_result.clone();
            for fen in [
                "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1",
                "3k5/9/9/9/9/9/9/9/3A5/4K4 w - - 0 1",
                "4k4/9/9/9/4R4/9/9/9/9/3K5 w - - 0 1",
                "4k4/9/9/9/RRR6/9/9/9/9/3K5 w - - 0 1",
                "5k3/9/9/9/9/9/9/9/9/K8 w - - 0 1",
            ] {
                assert!(game
                    .replace_position(Position::from_fen(fen).unwrap())
                    .is_err());
                assert_eq!(game.position, position);
                assert_eq!(game.mainline, mainline);
                assert_eq!(game.variation, variation);
                assert_eq!(format!("{:?}", game.undos), undos);
                assert_eq!(game.root_fen, root);
                assert_eq!(game.cursor(), cursor);
                assert_eq!(game.revision(), revision);
                assert_eq!(game.next_request, next_request);
                assert_eq!(game.pending, pending);
                assert_eq!(game.human_color, human_color);
                assert_eq!(game.mode, mode);
                assert_eq!(game.status, status);
                assert_eq!(game.selected, selected);
                assert_eq!((game.last_move, game.last_notation.clone()), last);
                assert_eq!(game.mainline_resignation, resignation);
                assert_eq!(game.match_sessions(), sessions);
                assert_eq!(game.match_result, outcome);
                assert!(game.accepts_generation(9, 73, 73));
            }
            assert!(game.navigate(0));
            assert!(game.navigate(cursor));
            assert_eq!(game.position, position);
            assert_eq!(game.mainline, mainline);
            assert_eq!(game.variation, variation);
        }
    }

    #[test]
    fn same_fen_and_counter_only_replacement_never_reuse_search_identity() {
        let mut game = GameState::default();
        game.set_mode(GameMode::Analysis);
        for counters in ["0 1", "0 23", "37 23"] {
            let (old, _) = game.prepare_analysis(9).unwrap();
            assert!(game.acknowledge_search(old, 73));
            let hash = game.position.zobrist_hash();
            let revision = game.revision();
            let source = Position::from_fen(&STARTPOS_FEN.replace("0 1", counters)).unwrap();
            game.replace_position(source.clone()).unwrap();
            assert_fresh_setup_root(&game, &source);
            assert_eq!(game.position.zobrist_hash(), hash);
            assert_eq!(game.revision(), revision + 1);
            assert!(!game.acknowledge_search(old, 73));
            assert!(!game.fail_search(old));
            assert!(!game.accepts_generation(9, 73, 73));
            assert!(!game.finish_analysis(9, 73, 73));
            assert!(!game.accept_engine_move(9, 73, 73, Some("h2e2")).unwrap());
            let (next, request) = game.prepare_analysis(9).unwrap();
            assert!(next.request > old.request);
            assert!(next.revision > old.revision);
            assert_eq!(request.fen, source.to_fen());
            assert!(request.moves.is_empty());
            assert_eq!(game.pending.unwrap().generation, None);
            assert!(!game.acknowledge_search(old, 73));
            assert!(!game.fail_search(old));
            assert!(game.acknowledge_search(next, 96));
            assert!(!game.accepts_generation(9, 73, 96));
            assert!(!game.finish_analysis(9, 73, 96));
            assert!(game.finish_analysis(9, 96, 96));
            assert_request_replays_view(&game, &request);
        }
    }

    #[test]
    fn replacement_discards_repetition_history_and_requests_use_only_the_new_root() {
        let mut source = Position::from_fen("5k3/8r/9/9/9/9/9/9/R8/3K5 w - - 0 1").unwrap();
        for text in ["a1a2", "i8i7", "a2a1", "i7i8"].into_iter().cycle().take(8) {
            source.make_move(text.parse().unwrap()).unwrap();
        }
        assert_eq!(
            source.outcome(),
            GameOutcome::Draw(DrawReason::ThreefoldRepetition)
        );
        let mut game = GameState::default();
        play_line(&mut game, &OPENING);
        game.replace_position(source.clone()).unwrap();
        assert_fresh_setup_root(&game, &source);
        assert_eq!(game.status, GameStatus::Playing);
        let root = game.position.clone();
        let (first, request) = game.prepare_analysis(9).unwrap();
        assert_eq!(request.fen, source.to_fen());
        assert!(request.moves.is_empty());
        assert_request_replays_view(&game, &request);
        assert!(game.acknowledge_search(first, 73));
        game.play_user("a1a2".parse().unwrap()).unwrap();
        assert!(!game.finish_analysis(9, 73, 73));
        assert_eq!(game.position.history_hashes().len(), 2);
        let tip = game.position.clone();
        let (_, request) = game.prepare_analysis(9).unwrap();
        assert_eq!(request.fen, source.to_fen());
        assert_eq!(request.moves, ["a1a2"]);
        assert_request_replays_view(&game, &request);
        assert!(game.navigate(0));
        assert_eq!(game.position, root);
        assert!(game.navigate(1));
        assert_eq!(game.position, tip);
    }

    #[test]
    fn black_root_fullmove_23_history_metadata_survives_navigation_and_forks() {
        let source = Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 17 23")).unwrap();
        let mut game = GameState::default();
        game.replace_position(source.clone()).unwrap();
        let mut positions = vec![game.position.clone()];
        for text in ["h7e7", "h2e2", "h9g7", "h0g2"] {
            game.play_user(text.parse().unwrap()).unwrap();
            positions.push(game.position.clone());
        }
        let metadata: Vec<_> = game
            .history()
            .iter()
            .map(|ply| (ply.mover, ply.fullmove_number))
            .collect();
        assert_eq!(
            metadata,
            [
                (Color::Black, 23),
                (Color::Red, 24),
                (Color::Black, 24),
                (Color::Red, 25)
            ]
        );
        let history = game.history().to_vec();
        game.continue_play();
        for (cursor, position) in positions.iter().enumerate() {
            assert!(game.navigate(cursor));
            assert_eq!(&game.position, position);
            assert_eq!(game.history(), history);
        }
        assert!(game.navigate(1));
        game.play_user("b2e2".parse().unwrap()).unwrap();
        assert_eq!(game.history()[0].mover, Color::Black);
        assert_eq!(game.history()[0].fullmove_number, 23);
        assert_eq!(game.history()[1].mover, Color::Red);
        assert_eq!(game.history()[1].fullmove_number, 24);
        let (_, request) = game.prepare_analysis(9).unwrap();
        assert_eq!(request.fen, source.to_fen());
        assert_eq!(request.moves, ["h7e7", "b2e2"]);
        assert_request_replays_view(&game, &request);
        assert!(game.return_to_mainline());
        assert_eq!(game.history(), history);
        assert_eq!(&game.position, positions.last().unwrap());
    }

    #[test]
    fn replacement_refreshes_checked_and_terminal_status_without_rejecting_the_root() {
        for (fen, expected) in [
            (
                "5k3/9/9/9/4r4/9/9/9/9/4K4 w - - 0 1".to_owned(),
                GameStatus::Playing,
            ),
            (
                "4k4/3PRR3/9/9/9/9/9/9/9/4K4 b - - 0 1".to_owned(),
                GameStatus::Finished(GameOutcome::Win {
                    winner: Color::Red,
                    reason: WinReason::Checkmate,
                }),
            ),
            (
                "4k4/9/9/9/9/4p4/9/9/3r1r3/4K4 w - - 0 1".to_owned(),
                GameStatus::Finished(GameOutcome::Win {
                    winner: Color::Black,
                    reason: WinReason::Stalemate,
                }),
            ),
            (
                STARTPOS_FEN.replace("0 1", "120 23"),
                GameStatus::Finished(GameOutcome::Draw(DrawReason::SixtyMoveRule)),
            ),
        ] {
            let mut game = GameState::default();
            play_line(&mut game, &OPENING);
            game.resign();
            let source = Position::from_fen(&fen).unwrap();
            game.replace_position(source.clone()).unwrap();
            assert_fresh_setup_root(&game, &source);
            assert_eq!(game.status, expected);
            if expected == GameStatus::Playing {
                assert!(game.status_text().contains("将军"));
                assert!(game.can_move());
                assert!(game.prepare_analysis(9).is_some());
            } else {
                assert!(!game.can_move());
                assert!(game.prepare_analysis(9).is_none());
                assert!(game.play_user("h2e2".parse().unwrap()).is_err());
                assert_eq!(game.position, source);
            }
        }
    }

    #[test]
    fn playing_black_starts_with_an_engine_turn() {
        let mut game = GameState::default();
        game.new_game(Color::Black);
        assert!(!game.can_move());
        let ticket = game.prepare_search(1, 500).unwrap().0;
        game.acknowledge_search(ticket, 1);
        assert!(game.accept_engine_move(1, 1, 1, Some("b2e2")).unwrap());
        assert!(game.can_move());
    }
}
