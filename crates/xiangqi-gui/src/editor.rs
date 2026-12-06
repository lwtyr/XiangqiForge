//! A free-form position draft, independent of game history and GUI state.
//!
//! Only applying, exporting, and importing validate the setup. Selection is a
//! gesture in progress, so changing it alone never advances the draft revision.

use xiangqi_core::{Color, Move, Piece, PieceKind, Position, SetupError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditorTool {
    Move,
    Place(Piece),
    Erase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Snapshot {
    squares: [Option<Piece>; 90],
    side_to_move: Color,
    halfmove_clock: u16,
    fullmove_number: u16,
}

impl Snapshot {
    fn from_position(position: &Position) -> Self {
        Self {
            squares: *position.squares(),
            side_to_move: position.side_to_move(),
            halfmove_clock: position.halfmove_clock(),
            fullmove_number: position.fullmove_number(),
        }
    }

    fn preset(squares: [Option<Piece>; 90]) -> Self {
        Self {
            squares,
            side_to_move: Color::Red,
            halfmove_clock: 0,
            fullmove_number: 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PositionEditor {
    draft: Snapshot,
    initial: Snapshot,
    selected: Option<u8>,
    tool: EditorTool,
    revision: u64,
    session: u64,
}

impl PositionEditor {
    /// The caller supplies a fresh session identity for each editor entry.
    pub(crate) fn new(position: &Position, session: u64) -> Self {
        let initial = Snapshot::from_position(position);
        Self {
            draft: initial,
            initial,
            selected: None,
            tool: EditorTool::Move,
            revision: 0,
            session,
        }
    }

    pub(crate) fn squares(&self) -> &[Option<Piece>; 90] {
        &self.draft.squares
    }

    pub(crate) fn side_to_move(&self) -> Color {
        self.draft.side_to_move
    }

    pub(crate) fn halfmove_clock(&self) -> u16 {
        self.draft.halfmove_clock
    }

    pub(crate) fn fullmove_number(&self) -> u16 {
        self.draft.fullmove_number
    }

    pub(crate) fn selected(&self) -> Option<u8> {
        self.selected
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn session(&self) -> u64 {
        self.session
    }

    pub(crate) fn tool(&self) -> EditorTool {
        self.tool
    }

    pub(crate) fn set_tool(&mut self, tool: EditorTool) {
        if self.tool != tool {
            self.tool = tool;
            self.changed();
        }
    }

    pub(crate) fn set_side_to_move(&mut self, side: Color) {
        if self.draft.side_to_move != side {
            self.draft.side_to_move = side;
            self.layout_changed();
        }
    }

    pub(crate) fn set_halfmove_clock(&mut self, halfmove: u16) {
        self.set_counts(halfmove, self.fullmove_number());
    }

    pub(crate) fn set_fullmove_number(&mut self, fullmove: u16) {
        self.set_counts(self.halfmove_clock(), fullmove);
    }

    /// Numeric edits preserve the board. Invalid values remain a draft until
    /// validation, including a fullmove number of zero.
    pub(crate) fn set_counts(&mut self, halfmove: u16, fullmove: u16) {
        if (self.halfmove_clock(), self.fullmove_number()) != (halfmove, fullmove) {
            self.draft.halfmove_clock = halfmove;
            self.draft.fullmove_number = fullmove;
            self.changed();
        }
    }

    pub(crate) fn click(&mut self, square: u8) {
        if square >= 90 {
            return;
        }
        match self.tool {
            EditorTool::Move => match self.selected {
                Some(from) if from == square => self.clear_selection(),
                Some(from) => self.move_piece(Move { from, to: square }),
                None if self.draft.squares[usize::from(square)].is_some() => {
                    self.selected = Some(square);
                }
                None => {}
            },
            EditorTool::Place(piece) => {
                let target = &mut self.draft.squares[usize::from(square)];
                if *target != Some(piece) {
                    *target = Some(piece);
                    self.layout_changed();
                }
            }
            EditorTool::Erase => self.erase(square),
        }
    }

    /// Relocates either color, replacing the destination regardless of the
    /// active tool or chess legality. Invalid/empty/zero-length drags do nothing.
    pub(crate) fn move_piece(&mut self, mv: Move) {
        if mv.from >= 90 || mv.to >= 90 || mv.from == mv.to {
            return;
        }
        let Some(piece) = self.draft.squares[usize::from(mv.from)] else {
            return;
        };
        self.draft.squares[usize::from(mv.from)] = None;
        self.draft.squares[usize::from(mv.to)] = Some(piece);
        self.layout_changed();
    }

    /// Right-click deletion bypasses the selected tool.
    pub(crate) fn erase(&mut self, square: u8) {
        let Some(target) = self.draft.squares.get_mut(usize::from(square)) else {
            return;
        };
        if target.take().is_some() {
            self.layout_changed();
        }
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected = None;
    }

    pub(crate) fn standard(&mut self) {
        self.replace_draft(Snapshot::from_position(&Position::startpos()), false);
    }

    /// Uses the normal e0/e9 king squares. This is an incomplete draft: add a
    /// blocker or move a king before applying, since facing kings are invalid.
    pub(crate) fn kings_only(&mut self) {
        let mut squares = [None; 90];
        squares[4] = Some(Piece {
            color: Color::Red,
            kind: PieceKind::King,
        });
        squares[85] = Some(Piece {
            color: Color::Black,
            kind: PieceKind::King,
        });
        self.replace_draft(Snapshot::preset(squares), false);
    }

    pub(crate) fn empty(&mut self) {
        self.replace_draft(Snapshot::preset([None; 90]), false);
    }

    /// Restores the entry snapshot, including its side and counters. Importing
    /// or applying a preset never replaces this saved snapshot.
    pub(crate) fn restore(&mut self) {
        self.replace_draft(self.initial, false);
    }

    /// Builds a validated position with fresh repetition history.
    pub(crate) fn position(&self) -> Result<Position, SetupError> {
        Position::from_setup(
            self.draft.squares,
            self.side_to_move(),
            self.halfmove_clock(),
            self.fullmove_number(),
        )
    }

    /// Parse first to retain the core FEN aliases, then validate before making
    /// any changes. Even importing identical FEN invalidates pending gestures.
    pub(crate) fn import_fen(&mut self, fen: &str) -> Result<(), String> {
        let parsed = Position::from_fen(fen).map_err(|error| error.to_string())?;
        let validated = Position::from_setup(
            *parsed.squares(),
            parsed.side_to_move(),
            parsed.halfmove_clock(),
            parsed.fullmove_number(),
        )
        .map_err(|error| error.to_string())?;
        self.replace_draft(Snapshot::from_position(&validated), true);
        Ok(())
    }

    pub(crate) fn export_fen(&self) -> Result<String, String> {
        self.position()
            .map(|position| position.to_fen())
            .map_err(|error| error.to_string())
    }

    fn replace_draft(&mut self, draft: Snapshot, force_revision: bool) {
        self.clear_selection();
        if self.draft != draft || force_revision {
            self.draft = draft;
            self.changed();
        }
    }

    fn layout_changed(&mut self) {
        self.draft.halfmove_clock = 0;
        self.draft.fullmove_number = 1;
        self.changed();
    }

    fn changed(&mut self) {
        self.clear_selection();
        self.revision += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiangqi_core::{DrawReason, GameOutcome, WinReason, STARTPOS_FEN};

    fn piece(color: Color, kind: PieceKind) -> Piece {
        Piece { color, kind }
    }

    fn editor() -> PositionEditor {
        PositionEditor::new(&Position::startpos(), 42)
    }

    fn clocks(editor: &PositionEditor) -> (u16, u16) {
        (editor.halfmove_clock(), editor.fullmove_number())
    }

    #[test]
    fn entering_preserves_position_and_uses_the_supplied_session() {
        let original =
            Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 19 32")).unwrap();
        let draft = PositionEditor::new(&original, 73);
        assert_eq!(draft.squares(), original.squares());
        assert_eq!(draft.side_to_move(), Color::Black);
        assert_eq!(clocks(&draft), (19, 32));
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.tool(), EditorTool::Move);
        assert_eq!(draft.session(), 73);
        assert_eq!(draft.revision(), 0);
        assert_eq!(draft.position().unwrap(), original);
        assert_eq!(PositionEditor::new(&original, 74).session(), 74);
    }

    #[test]
    fn placement_repeats_and_replaces_both_colors_without_changing_tool() {
        for color in [Color::Red, Color::Black] {
            let mut draft = editor();
            let placed = piece(color, PieceKind::Cannon);
            let tool = EditorTool::Place(placed);
            draft.set_tool(tool);
            for square in [9, 0, 81, 89] {
                let revision = draft.revision();
                draft.click(square);
                assert_eq!(draft.squares()[usize::from(square)], Some(placed));
                assert_eq!(draft.tool(), tool);
                assert_eq!(draft.selected(), None);
                assert_eq!(draft.revision(), revision + 1);
                let unchanged = draft.clone();
                draft.click(square);
                assert_eq!(draft, unchanged);
            }
        }
    }

    #[test]
    fn move_clicks_select_either_color_and_replace_any_destination() {
        for (from, to) in [(0, 1), (0, 81), (81, 82), (81, 0), (0, 40), (81, 40)] {
            let mut draft = editor();
            draft.set_counts(11, 23);
            let moved = draft.squares()[usize::from(from)];
            let revision = draft.revision();
            draft.click(from);
            assert_eq!(draft.selected(), Some(from));
            assert_eq!(draft.revision(), revision);
            assert_eq!(clocks(&draft), (11, 23));
            draft.click(to);
            assert_eq!(draft.squares()[usize::from(from)], None);
            assert_eq!(draft.squares()[usize::from(to)], moved);
            assert_eq!(draft.selected(), None);
            assert_eq!(draft.revision(), revision + 1);
            assert_eq!(clocks(&draft), (0, 1));
            assert_eq!(draft.side_to_move(), Color::Red);
        }
    }

    #[test]
    fn selection_and_deselection_do_not_invalidate_the_next_gesture() {
        let mut draft = editor();
        let original = draft.clone();
        draft.click(9);
        assert_eq!(draft, original);
        draft.click(0);
        assert_eq!(draft.selected(), Some(0));
        assert_eq!(draft.revision(), 0);
        draft.click(0);
        assert_eq!(draft, original);
        draft.click(81);
        assert_eq!(draft.selected(), Some(81));
        draft.clear_selection();
        assert_eq!(draft, original);
        draft.click(81);
        draft.click(9);
        assert_eq!(
            draft.squares()[9],
            Some(piece(Color::Black, PieceKind::Rook))
        );
        assert_eq!(draft.squares()[81], None);
        assert_eq!(draft.revision(), 1);
    }

    #[test]
    fn dragging_ignores_tool_selection_side_and_move_legality() {
        for tool in [
            EditorTool::Move,
            EditorTool::Erase,
            EditorTool::Place(piece(Color::Red, PieceKind::Pawn)),
        ] {
            for (from, to) in [(0, 1), (0, 81), (81, 82), (81, 0)] {
                let mut draft = editor();
                draft.set_tool(tool);
                draft.set_counts(20, 30);
                if tool == EditorTool::Move {
                    draft.click(4);
                }
                let moved = draft.squares()[usize::from(from)];
                let revision = draft.revision();
                draft.move_piece(Move { from, to });
                assert_eq!(draft.squares()[usize::from(from)], None);
                assert_eq!(draft.squares()[usize::from(to)], moved);
                assert_eq!(draft.tool(), tool);
                assert_eq!(draft.selected(), None);
                assert_eq!(draft.side_to_move(), Color::Red);
                assert_eq!(draft.revision(), revision + 1);
                assert_eq!(clocks(&draft), (0, 1));
            }
        }
    }

    #[test]
    fn right_delete_erases_either_color_under_every_tool() {
        for tool in [
            EditorTool::Move,
            EditorTool::Erase,
            EditorTool::Place(piece(Color::Black, PieceKind::Horse)),
        ] {
            let mut draft = editor();
            draft.set_tool(tool);
            for square in [0, 81] {
                draft.set_counts(20, 30);
                if tool == EditorTool::Move {
                    draft.click(4);
                }
                let revision = draft.revision();
                draft.erase(square);
                assert_eq!(draft.squares()[usize::from(square)], None);
                assert_eq!(draft.tool(), tool);
                assert_eq!(draft.selected(), None);
                assert_eq!(clocks(&draft), (0, 1));
                assert_eq!(draft.revision(), revision + 1);
                let unchanged = draft.clone();
                draft.erase(square);
                assert_eq!(draft, unchanged);
            }
        }
    }

    #[test]
    fn erase_tool_clicks_delete_without_requiring_selection() {
        let mut draft = editor();
        draft.set_tool(EditorTool::Erase);
        for square in [0, 81] {
            draft.set_counts(6, 7);
            let revision = draft.revision();
            draft.click(square);
            assert_eq!(draft.squares()[usize::from(square)], None);
            assert_eq!(draft.selected(), None);
            assert_eq!(draft.revision(), revision + 1);
            assert_eq!(clocks(&draft), (0, 1));
            let unchanged = draft.clone();
            draft.click(square);
            assert_eq!(draft, unchanged);
        }
    }

    #[test]
    fn invalid_bounds_empty_sources_and_zero_length_drags_are_atomic() {
        for tool in [
            EditorTool::Move,
            EditorTool::Erase,
            EditorTool::Place(piece(Color::Red, PieceKind::Rook)),
        ] {
            let mut draft = editor();
            draft.set_tool(tool);
            draft.set_counts(9, 12);
            if tool == EditorTool::Move {
                draft.click(0);
            }
            let original = draft.clone();
            for square in [90, 91, 255] {
                draft.click(square);
                assert_eq!(draft, original);
                draft.erase(square);
                assert_eq!(draft, original);
            }
            for mv in [
                Move { from: 90, to: 0 },
                Move { from: 255, to: 0 },
                Move { from: 0, to: 90 },
                Move { from: 0, to: 255 },
                Move { from: 255, to: 255 },
                Move { from: 0, to: 0 },
                Move { from: 81, to: 81 },
                Move { from: 9, to: 0 },
            ] {
                draft.move_piece(mv);
                assert_eq!(draft, original, "{mv:?} with {tool:?}");
            }
        }
    }

    #[test]
    fn no_op_edits_preserve_revision_selection_and_nondefault_counts() {
        let mut draft = editor();
        draft.set_counts(9, 12);
        draft.click(0);
        let original = draft.clone();
        draft.set_tool(EditorTool::Move);
        draft.set_side_to_move(Color::Red);
        draft.set_counts(9, 12);
        draft.set_halfmove_clock(9);
        draft.set_fullmove_number(12);
        draft.erase(9);
        assert_eq!(draft, original);
        draft.set_tool(EditorTool::Place(piece(Color::Red, PieceKind::Rook)));
        let original = draft.clone();
        draft.click(0);
        assert_eq!(draft, original);
    }

    #[test]
    fn layout_and_side_changes_reset_counts_but_tools_preserve_them() {
        let mut draft = editor();
        draft.set_counts(11, 23);
        draft.click(0);
        let revision = draft.revision();
        let tool = EditorTool::Place(piece(Color::Black, PieceKind::Rook));
        draft.set_tool(tool);
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 1);
        assert_eq!(clocks(&draft), (11, 23));
        draft.click(0);
        assert_eq!(clocks(&draft), (0, 1));
        assert_eq!(draft.revision(), revision + 2);
        draft.set_counts(17, 31);
        draft.set_tool(EditorTool::Move);
        draft.click(81);
        let squares = *draft.squares();
        let revision = draft.revision();
        draft.set_side_to_move(Color::Black);
        assert_eq!(draft.squares(), &squares);
        assert_eq!(draft.side_to_move(), Color::Black);
        assert_eq!(clocks(&draft), (0, 1));
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 1);
        draft.set_counts(8, 12);
        draft.set_side_to_move(Color::Red);
        assert_eq!(draft.squares(), &squares);
        assert_eq!(clocks(&draft), (0, 1));
        assert_eq!(draft.session(), 42);
    }

    #[test]
    fn counter_edits_preserve_geometry_and_cancel_selection_once() {
        let mut draft = editor();
        draft.set_side_to_move(Color::Black);
        let squares = *draft.squares();
        draft.click(81);
        let revision = draft.revision();
        draft.set_halfmove_clock(22);
        assert_eq!(clocks(&draft), (22, 1));
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 1);
        draft.click(0);
        draft.set_fullmove_number(37);
        assert_eq!(clocks(&draft), (22, 37));
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 2);
        draft.click(81);
        draft.set_counts(u16::MAX, u16::MAX);
        assert_eq!(clocks(&draft), (u16::MAX, u16::MAX));
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 3);
        assert_eq!(draft.side_to_move(), Color::Black);
        assert_eq!(draft.squares(), &squares);
        assert!(draft.position().is_ok());
        draft.set_fullmove_number(0);
        let unchanged = draft.clone();
        assert!(draft.position().is_err());
        assert!(draft.export_fen().is_err());
        assert_eq!(draft, unchanged);
        assert_eq!(draft.squares(), &squares);
    }

    #[test]
    fn presets_and_restore_preserve_tool_and_the_entry_snapshot() {
        let original =
            Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 19 32")).unwrap();
        let mut draft = PositionEditor::new(&original, 73);
        draft.click(0);
        draft.kings_only();
        assert_eq!(draft.squares().iter().flatten().count(), 2);
        assert_eq!(draft.squares()[4], Some(piece(Color::Red, PieceKind::King)));
        assert_eq!(
            draft.squares()[85],
            Some(piece(Color::Black, PieceKind::King))
        );
        assert_eq!(draft.side_to_move(), Color::Red);
        assert_eq!(clocks(&draft), (0, 1));
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), 1);
        assert!(draft.position().is_err());
        draft.move_piece(Move { from: 85, to: 84 });
        assert!(draft.position().is_ok());
        draft.click(4);
        let revision = draft.revision();
        draft.empty();
        assert_eq!(draft.squares(), &[None; 90]);
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 1);
        assert_eq!(clocks(&draft), (0, 1));
        assert!(draft.position().is_err());
        let tool = EditorTool::Place(piece(Color::Black, PieceKind::Horse));
        draft.set_tool(tool);
        draft.set_counts(11, 23);
        let revision = draft.revision();
        draft.standard();
        assert_eq!(draft.export_fen().unwrap(), STARTPOS_FEN);
        assert_eq!(draft.tool(), tool);
        assert_eq!(draft.revision(), revision + 1);
        draft.restore();
        assert_eq!(draft.position().unwrap(), original);
        assert_eq!(draft.tool(), tool);
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 2);
        assert_eq!(draft.session(), 73);
        let unchanged = draft.clone();
        draft.restore();
        assert_eq!(draft, unchanged);
    }

    #[test]
    fn unchanged_presets_cancel_selection_and_only_bump_for_needed_resets() {
        let mut draft = editor();
        draft.click(0);
        draft.standard();
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), 0);
        draft.set_counts(9, 12);
        draft.click(0);
        let revision = draft.revision();
        draft.standard();
        assert_eq!(clocks(&draft), (0, 1));
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision + 1);
        draft.kings_only();
        draft.click(4);
        let revision = draft.revision();
        draft.kings_only();
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision);
        draft.set_counts(9, 12);
        let revision = draft.revision();
        draft.kings_only();
        assert_eq!(clocks(&draft), (0, 1));
        assert_eq!(draft.revision(), revision + 1);
        draft.empty();
        let unchanged = draft.clone();
        draft.empty();
        assert_eq!(draft, unchanged);
        draft.set_counts(9, 12);
        let revision = draft.revision();
        draft.empty();
        assert_eq!(clocks(&draft), (0, 1));
        assert_eq!(draft.revision(), revision + 1);
        draft.restore();
        draft.click(0);
        let revision = draft.revision();
        draft.restore();
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), revision);
    }

    #[test]
    fn incomplete_and_duplicate_king_drafts_are_kept_until_apply_or_export() {
        let mut draft = editor();
        draft.set_tool(EditorTool::Place(piece(Color::Red, PieceKind::King)));
        draft.click(13);
        assert_eq!(draft.squares()[4], Some(piece(Color::Red, PieceKind::King)));
        assert_eq!(
            draft.squares()[13],
            Some(piece(Color::Red, PieceKind::King))
        );
        let unchanged = draft.clone();
        assert!(draft.position().is_err());
        assert!(draft.export_fen().is_err());
        assert_eq!(draft, unchanged);
        draft.erase(13);
        assert_eq!(draft.export_fen().unwrap(), STARTPOS_FEN);
        draft.erase(85);
        let unchanged = draft.clone();
        assert!(draft.position().is_err());
        assert!(draft.export_fen().is_err());
        assert_eq!(draft, unchanged);
        draft.restore();
        assert_eq!(draft.export_fen().unwrap(), STARTPOS_FEN);
    }

    #[test]
    fn applying_rebuilds_fresh_history_without_mutating_the_entering_game() {
        let mut original = Position::startpos();
        for text in ["h2e2", "h7e7", "h0g2", "h9g7"] {
            original.make_move(text.parse().unwrap()).unwrap();
        }
        let saved = original.clone();
        let draft = PositionEditor::new(&original, 9);
        let root = draft.position().unwrap();
        assert_eq!(root.squares(), original.squares());
        assert_eq!(root.side_to_move(), original.side_to_move());
        assert_eq!(root.to_fen(), original.to_fen());
        assert_eq!(root.history_hashes(), &[root.zobrist_hash()]);
        assert_eq!(root, Position::from_fen(&original.to_fen()).unwrap());
        assert_eq!(original.history_hashes().len(), 5);
        assert_eq!(original, saved);
        assert_eq!(draft.revision(), 0);
    }

    #[test]
    fn invalid_fen_imports_leave_the_entire_draft_and_snapshot_unchanged() {
        let original =
            Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 19 32")).unwrap();
        let mut draft = PositionEditor::new(&original, 73);
        draft.move_piece(Move { from: 0, to: 9 });
        draft.set_counts(7, 12);
        draft.click(81);
        let saved = draft.clone();
        for fen in [
            "",
            "not a FEN",
            "9/9/9/9/9/9/9/9/9/9 w - - 0 1",
            "4k4/9/9/9/9/9/9/9/9/3KK4 w - - 0 1",
            "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1",
            "3k5/9/9/9/9/9/9/9/9/K8 w - - 0 1",
            "3k5/9/9/9/9/9/9/9/9/3KA4 w - - 0 1",
            "3k5/9/9/9/9/9/9/9/RRR6/5K3 w - - 0 1",
            "3k5/9/9/9/9/9/9/9/3R5/5K3 w - - 0 1",
            "3k5/9/9/9/9/9/9/9/9/5K3 w - - 0 0",
        ] {
            assert!(draft.import_fen(fen).is_err(), "{fen}");
            assert_eq!(draft, saved, "{fen}");
        }
        draft.restore();
        assert_eq!(draft.position().unwrap(), original);
    }

    #[test]
    fn fen_import_canonicalizes_aliases_and_keeps_the_entering_snapshot() {
        let original =
            Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 19 32")).unwrap();
        let mut draft = PositionEditor::new(&original, 73);
        let canonical = STARTPOS_FEN.replace("0 1", "17 29");
        for fen in [
            canonical.replace(" w ", " r "),
            canonical.replace('n', "h").replace('N', "H"),
            canonical.replace('b', "e").replace('B', "E"),
            canonical
                .replace('n', "h")
                .replace('N', "H")
                .replace('b', "e")
                .replace('B', "E")
                .replace(" w ", " r "),
        ] {
            draft.click(0);
            let revision = draft.revision();
            draft.import_fen(&fen).unwrap();
            assert_eq!(draft.export_fen().unwrap(), canonical);
            assert_eq!(clocks(&draft), (17, 29));
            assert_eq!(draft.selected(), None);
            assert_eq!(draft.revision(), revision + 1);
            assert_eq!(draft.session(), 73);
            let root = draft.position().unwrap();
            assert_eq!(root.history_hashes(), &[root.zobrist_hash()]);
        }
        draft.restore();
        assert_eq!(draft.position().unwrap(), original);
    }

    #[test]
    fn identical_import_still_advances_revision_and_keeps_the_tool() {
        let mut draft = editor();
        draft.click(0);
        draft.import_fen(STARTPOS_FEN).unwrap();
        assert_eq!(draft.selected(), None);
        assert_eq!(draft.revision(), 1);
        draft.set_tool(EditorTool::Erase);
        let revision = draft.revision();
        draft.import_fen(STARTPOS_FEN).unwrap();
        assert_eq!(draft.tool(), EditorTool::Erase);
        assert_eq!(draft.revision(), revision + 1);
        assert_eq!(draft.export_fen().unwrap(), STARTPOS_FEN);
    }

    #[test]
    fn importing_can_replace_an_invalid_draft_but_cannot_change_restore() {
        let mut draft = editor();
        draft.empty();
        let unchanged = draft.clone();
        assert!(draft.import_fen("invalid").is_err());
        assert_eq!(draft, unchanged);
        let imported = STARTPOS_FEN.replace("w - - 0 1", "b - - 7 9");
        draft.import_fen(&imported).unwrap();
        assert_eq!(draft.export_fen().unwrap(), imported);
        draft.restore();
        assert_eq!(draft.export_fen().unwrap(), STARTPOS_FEN);
    }

    #[test]
    fn checked_moving_sides_and_terminal_positions_import_and_export() {
        let mut draft = editor();
        for fen in [
            "3k5/9/9/9/9/9/9/9/5r3/5K3 w - - 0 1",
            "3k5/3R5/9/9/9/9/9/9/9/5K3 b - - 0 1",
        ] {
            draft.import_fen(fen).unwrap();
            let root = draft.position().unwrap();
            assert!(root.is_in_check(root.side_to_move()));
            assert_eq!(root.outcome(), GameOutcome::Ongoing);
            assert_eq!(draft.export_fen().unwrap(), fen);
        }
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
            draft.import_fen(fen).unwrap();
            assert_eq!(
                draft.position().unwrap().outcome(),
                GameOutcome::Win { winner, reason }
            );
            assert_eq!(draft.export_fen().unwrap(), fen);
        }
        let draw = STARTPOS_FEN.replace("0 1", "120 61");
        draft.import_fen(&draw).unwrap();
        assert_eq!(
            draft.position().unwrap().outcome(),
            GameOutcome::Draw(DrawReason::SixtyMoveRule)
        );
        assert_eq!(draft.export_fen().unwrap(), draw);
    }

    #[test]
    fn exporting_is_read_only_including_active_selection() {
        let mut draft = editor();
        draft.set_side_to_move(Color::Black);
        draft.set_counts(27, 38);
        draft.click(81);
        let unchanged = draft.clone();
        assert_eq!(
            draft.export_fen().unwrap(),
            STARTPOS_FEN.replace("w - - 0 1", "b - - 27 38")
        );
        assert_eq!(draft, unchanged);
    }
}
