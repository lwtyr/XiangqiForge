//! A painter-based Xiangqi board. The caller owns selection and validates moves.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontId, Painter, PointerButton, Pos2, Rect, Response, Sense,
    Stroke, Vec2,
};
use xiangqi_core::{Color, Move, Piece, PieceKind, Position};

use crate::theme::{self, BOARD_CHECK, BOARD_INK, BOARD_LAST_MOVE, BOARD_SELECTION};

/// A recommended first move, validated against the analysis root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PvArrow {
    pub mv: Move,
    pub multipv: u32,
}

/// A read-only snapshot of the board and its presentation state.
#[derive(Clone, Copy)]
pub struct BoardInput<'a> {
    pub position: &'a Position,
    /// Monotonically changing identity, even when a replacement has the same hash.
    pub revision: u64,
    pub selected: Option<u8>,
    pub legal_destinations: &'a [u8],
    pub last_move: Option<Move>,
    pub arrows: &'a [PvArrow],
    pub flipped: bool,
    pub interactive: bool,
}

/// User intent, not a statement that the selection or move is legal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardAction {
    Select(u8),
    Move(Move),
    ClearSelection,
}

/// An editor draft, which need not contain generals or form a legal position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorBoardInput<'a> {
    pub squares: &'a [Option<Piece>; 90],
    pub side_to_move: Color,
    pub selected: Option<u8>,
    /// Change on edits, tool changes, imports and resets, even for identical drafts.
    pub revision: u64,
    /// Use a fresh identity whenever the editor is recreated.
    pub session: u64,
    pub flipped: bool,
    pub interactive: bool,
}

/// Raw editor intent. Placement tools and move validation belong to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorBoardAction {
    Click(u8),
    Move(Move),
    Erase(u8),
    ClearSelection,
}

/// Cancels pending gestures for all live and editor boards in this context.
///
/// Call when entering, cancelling or applying an editor, even if no game or draft
/// revision changes. Caller-owned selection and unrelated widget state are kept.
/// A held button cannot finish the old gesture; a fresh press works normally.
pub fn cancel_gestures(ctx: &egui::Context) {
    ctx.data_mut(|data| {
        data.remove_by_type::<Gesture>();
        data.remove_by_type::<EditorGesture>();
    });
}

const MARGIN: f32 = 0.85;
const WIDTH_IN_CELLS: f32 = 8.0 + 2.0 * MARGIN;
const HEIGHT_IN_CELLS: f32 = 9.0 + 2.0 * MARGIN;

/// Draws into the available area, keeping square cells and aligning the board to the left.
///
/// Click a piece to select it, click it again to clear, or click a destination
/// to request a move. Clicking another piece of the side to move reselects it.
/// Dragging requests a move from the *press* square to the release square;
/// dropping outside the board clears selection. Escape (while focused) and a
/// secondary click also clear selection. All move legality belongs to the app.
///
/// Use a stable `ui.push_id` scope when showing more than one board.
pub fn show(ui: &mut egui::Ui, input: BoardInput<'_>) -> Option<BoardAction> {
    let available = ui.available_size();
    let size = vec2(
        finite_extent(available.x, 750.0),
        finite_extent(available.y, 650.0),
    );
    let enabled = input.interactive && ui.is_enabled();
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (canvas, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Other,
            enabled,
            format!(
                "中国象棋棋盘，{}在下，{}行棋",
                if input.flipped { "黑方" } else { "红方" },
                if input.position.side_to_move() == Color::Red {
                    "红方"
                } else {
                    "黑方"
                },
            ),
        )
    });

    let Some(geometry) = Geometry::fit(canvas) else {
        ui.ctx()
            .data_mut(|data| data.remove::<Gesture>(response.id.with("board-gesture")));
        return None;
    };
    let (action, drag) = interact(ui, &response, geometry, &input, enabled);
    let painter = ui.painter_at(canvas);
    paint_board(&painter, geometry, input.flipped);
    paint_hints(&painter, geometry, &input);

    for (square, piece) in input.position.squares().iter().enumerate() {
        if let Some(piece) = piece {
            let center = geometry.square_center(square as u8, input.flipped).unwrap();
            let opacity = if drag.is_some_and(|drag| drag.from == square as u8) {
                90
            } else {
                255
            };
            paint_piece(&painter, center, geometry.cell, *piece, opacity);
        }
    }
    // Corners remain visible around occupied squares, including the last mover.
    if let Some(mv) = input.last_move {
        for square in [mv.from, mv.to] {
            if let Some(center) = geometry.square_center(square, input.flipped) {
                paint_corners(&painter, center, geometry.cell, BOARD_LAST_MOVE);
            }
        }
    }
    // A move request can replace the root as soon as this call returns. Do not
    // paint an old recommendation in the frame that initiates that replacement.
    if !matches!(action, Some(BoardAction::Move(_))) {
        paint_arrows(&painter, geometry, &input);
    }
    if let Some(drag) = drag {
        if let Some(piece) = input.position.piece_at(drag.from) {
            paint_piece(&painter, drag.at, geometry.cell * 1.04, piece, 255);
        }
    }
    action
}

/// Draws an unrestricted draft using the same full-height board geometry.
///
/// Every primary click on a square emits `Click`, including empty squares and
/// the current selection. A drag emits `Move` from the pressed piece, of either
/// color, to the released square. Drag start emits no action, so a placement
/// tool cannot consume the source click or change the revision during a drag.
/// Secondary clicks erase; clicks or drops outside the grid and Escape clear
/// selection. No game-position construction or legality checks occur.
///
/// Use a stable `ui.push_id` scope for multiple editors. Session, revision and
/// orientation changes cancel held gestures. Call `cancel_gestures` when entering,
/// cancelling or applying the editor to also clear the live board's pending input.
pub fn show_editor(ui: &mut egui::Ui, input: EditorBoardInput<'_>) -> Option<EditorBoardAction> {
    // This scope separates both egui's pointer ownership and our stored gesture
    // from a live board rendered in the same place on the preceding frame.
    ui.push_id("editor-board", |ui| {
        let available = ui.available_size();
        let size = vec2(
            finite_extent(available.x, 750.0),
            finite_extent(available.y, 650.0),
        );
        let enabled = input.interactive && ui.is_enabled();
        let sense = if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        };
        let (canvas, response) = ui.allocate_exact_size(size, sense);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Other,
                enabled,
                format!(
                    "中国象棋摆棋棋盘，{}在下，{}行棋",
                    if input.flipped { "黑方" } else { "红方" },
                    if input.side_to_move == Color::Red {
                        "红方"
                    } else {
                        "黑方"
                    },
                ),
            )
        });
        let Some(geometry) = Geometry::fit(canvas) else {
            ui.ctx()
                .data_mut(|data| data.remove::<EditorGesture>(response.id.with("editor-gesture")));
            return None;
        };
        let (action, drag) = interact_editor(ui, &response, geometry, &input, enabled);
        let painter = ui.painter_at(canvas);
        paint_board(&painter, geometry, input.flipped);
        for (square, piece) in input.squares.iter().enumerate() {
            if let Some(piece) = piece {
                let center = geometry.square_center(square as u8, input.flipped).unwrap();
                let opacity = if drag.is_some_and(|drag| drag.from == square as u8) {
                    90
                } else {
                    255
                };
                paint_piece(&painter, center, geometry.cell, *piece, opacity);
            }
        }
        if let Some(center) = input
            .selected
            .and_then(|square| geometry.square_center(square, input.flipped))
        {
            paint_corners(&painter, center, geometry.cell, BOARD_SELECTION);
        }
        if let Some(drag) = drag {
            if let Some(piece) = input.squares[usize::from(drag.from)] {
                paint_piece(&painter, drag.at, geometry.cell * 1.04, piece, 255);
            }
        }
        action
    })
    .inner
}

fn finite_extent(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        fallback
    }
}

#[derive(Debug, Clone, Copy)]
struct Geometry {
    frame: Rect,
    origin: Pos2,
    cell: f32,
}

impl Geometry {
    fn fit(canvas: Rect) -> Option<Self> {
        let cell = (canvas.width() / WIDTH_IN_CELLS).min(canvas.height() / HEIGHT_IN_CELLS);
        if !cell.is_finite() || cell <= 0.0 {
            return None;
        }
        let frame = Rect::from_min_size(
            canvas.left_top(),
            vec2(WIDTH_IN_CELLS * cell, HEIGHT_IN_CELLS * cell),
        );
        Some(Self {
            frame,
            origin: frame.min + vec2(MARGIN * cell, MARGIN * cell),
            cell,
        })
    }

    fn point(self, column: f32, row: f32) -> Pos2 {
        self.origin + vec2(column * self.cell, row * self.cell)
    }

    fn square_center(self, square: u8, flipped: bool) -> Option<Pos2> {
        if square >= 90 {
            return None;
        }
        let file = square % 9;
        let rank = square / 9;
        let (column, row) = if flipped {
            (8 - file, rank)
        } else {
            (file, 9 - rank)
        };
        Some(self.point(f32::from(column), f32::from(row)))
    }

    fn square_at(self, pointer: Pos2, flipped: bool) -> Option<u8> {
        let column = (pointer.x - self.origin.x) / self.cell;
        let row = (pointer.y - self.origin.y) / self.cell;
        // Half-open cells make every boundary unambiguous and reject the frame.
        // Check bounds before casting: negative floats must not saturate to a0.
        if !(-0.5..8.5).contains(&column) || !(-0.5..9.5).contains(&row) {
            return None;
        }
        let column = (column + 0.5).floor() as u8;
        let row = (row + 0.5).floor() as u8;
        let (file, rank) = if flipped {
            (8 - column, row)
        } else {
            (column, 9 - row)
        };
        Some(rank * 9 + file)
    }
}

#[derive(Clone, Copy)]
struct Gesture {
    from: Option<u8>,
    position_hash: u64,
    revision: u64,
    flipped: bool,
    dragging: bool,
    valid: bool,
}

#[derive(Clone, Copy)]
struct DragPreview {
    from: u8,
    at: Pos2,
}

#[derive(Clone, Copy)]
struct EditorGesture {
    button: PointerButton,
    from: Option<u8>,
    revision: u64,
    session: u64,
    flipped: bool,
    dragging: bool,
    valid: bool,
}

fn interact_editor(
    ui: &egui::Ui,
    response: &Response,
    geometry: Geometry,
    input: &EditorBoardInput<'_>,
    enabled: bool,
) -> (Option<EditorBoardAction>, Option<DragPreview>) {
    let id = response.id.with("editor-gesture");
    if !enabled {
        ui.ctx().data_mut(|data| data.remove::<EditorGesture>(id));
        return (None, None);
    }
    let (press, primary_release, secondary_release, primary_down, secondary_down, pointer, escape) =
        ui.input(|state| {
            let release = |button| {
                state.events.iter().rev().find_map(|event| match event {
                    egui::Event::PointerButton {
                        pos,
                        button: event_button,
                        pressed: false,
                        ..
                    } if *event_button == button => Some(*pos),
                    _ => None,
                })
            };
            let press = state.events.iter().rev().find_map(|event| match event {
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed: true,
                    ..
                } if matches!(button, PointerButton::Primary | PointerButton::Secondary) => {
                    Some((*button, *pos))
                }
                _ => None,
            });
            (
                press,
                release(PointerButton::Primary),
                release(PointerButton::Secondary),
                state.pointer.primary_down(),
                state.pointer.secondary_down(),
                state.pointer.interact_pos(),
                state.key_pressed(egui::Key::Escape),
            )
        });
    let mut gesture = ui.ctx().data(|data| data.get_temp::<EditorGesture>(id));
    if let Some(gesture) = &mut gesture {
        // Latch cancellation: reverting an identity while held cannot revive it.
        gesture.valid &= gesture.revision == input.revision
            && gesture.session == input.session
            && gesture.flipped == input.flipped;
    }
    if let Some((button, at)) = press {
        let from = geometry.square_at(at, input.flipped);
        let owns_press = response.rect.contains(at)
            && (response.is_pointer_button_down_on()
                || response.clicked_by(button)
                || response.drag_started_by(button)
                || response.drag_stopped_by(button));
        if owns_press {
            response.request_focus();
        }
        // Track outside presses only to clear selection; they must never become
        // a placement or erase if the pointer subsequently enters the grid.
        // A secondary press also cancels any unfinished primary drag.
        gesture = (owns_press || from.is_none()).then_some(EditorGesture {
            button,
            from,
            revision: input.revision,
            session: input.session,
            flipped: input.flipped,
            dragging: false,
            valid: true,
        });
    }
    if response.drag_started_by(PointerButton::Primary) {
        if let Some(gesture) = &mut gesture {
            if gesture.button == PointerButton::Primary {
                gesture.dragging = true;
            }
        }
    }

    let mut action = gesture.filter(|gesture| gesture.valid).and_then(|gesture| {
        let released_at = match gesture.button {
            PointerButton::Primary => primary_release?,
            PointerButton::Secondary => secondary_release?,
            _ => return None,
        };
        let Some((from, to)) = gesture
            .from
            .zip(geometry.square_at(released_at, input.flipped))
        else {
            return Some(EditorBoardAction::ClearSelection);
        };
        match gesture.button {
            PointerButton::Primary if response.drag_stopped_by(PointerButton::Primary) => {
                input.squares[usize::from(from)].map(|_| EditorBoardAction::Move(Move { from, to }))
            }
            PointerButton::Primary if response.clicked_by(PointerButton::Primary) => {
                Some(EditorBoardAction::Click(to))
            }
            PointerButton::Secondary if response.secondary_clicked() => {
                Some(EditorBoardAction::Erase(to))
            }
            _ => None,
        }
    });
    if escape {
        gesture = None;
        action = Some(EditorBoardAction::ClearSelection);
    }
    let drag = gesture
        .filter(|gesture| {
            gesture.valid
                && gesture.button == PointerButton::Primary
                && gesture.dragging
                && primary_down
        })
        .and_then(|gesture| {
            Some(DragPreview {
                from: gesture
                    .from
                    .filter(|from| input.squares[usize::from(*from)].is_some())?,
                at: pointer?,
            })
        });
    if drag.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if response.hovered()
        && pointer
            .and_then(|at| geometry.square_at(at, input.flipped))
            .is_some()
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.ctx().data_mut(|data| {
        if let Some(gesture) = gesture.filter(|gesture| match gesture.button {
            PointerButton::Primary => primary_down,
            PointerButton::Secondary => secondary_down,
            _ => false,
        }) {
            data.insert_temp(id, gesture);
        } else {
            data.remove::<EditorGesture>(id);
        }
    });
    (action, drag)
}

fn interact(
    ui: &egui::Ui,
    response: &Response,
    geometry: Geometry,
    input: &BoardInput<'_>,
    enabled: bool,
) -> (Option<BoardAction>, Option<DragPreview>) {
    let id = response.id.with("board-gesture");
    if !enabled {
        ui.ctx().data_mut(|data| data.remove::<Gesture>(id));
        return (None, None);
    }

    let (pressed, down, press_origin, release_pos, pointer_pos, escape) = ui.input(|state| {
        let button_event = |pressed| {
            state.events.iter().rev().find_map(|event| match event {
                egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: event_pressed,
                    ..
                } if *event_pressed == pressed => Some(*pos),
                _ => None,
            })
        };
        (
            state.pointer.primary_pressed(),
            state.pointer.primary_down(),
            state.pointer.press_origin().or_else(|| button_event(true)),
            button_event(false),
            state.pointer.interact_pos(),
            state.key_pressed(egui::Key::Escape),
        )
    });
    let mut gesture = ui.ctx().data(|data| data.get_temp::<Gesture>(id));
    if let Some(gesture) = &mut gesture {
        // A flip, new root, or a same-hash replacement cancels the held gesture.
        gesture.valid &= gesture.position_hash == input.position.zobrist_hash()
            && gesture.revision == input.revision
            && gesture.flipped == input.flipped;
    }
    let owns_press = response.is_pointer_button_down_on()
        || response.clicked_by(PointerButton::Primary)
        || response.drag_started_by(PointerButton::Primary)
        || response.drag_stopped_by(PointerButton::Primary);
    if pressed && owns_press {
        response.request_focus();
        gesture = press_origin.map(|origin| Gesture {
            from: geometry.square_at(origin, input.flipped),
            position_hash: input.position.zobrist_hash(),
            revision: input.revision,
            flipped: input.flipped,
            dragging: false,
            valid: true,
        });
    }

    let mut action = None;
    if response.drag_started_by(PointerButton::Primary) {
        if let Some(gesture) = &mut gesture {
            gesture.dragging = true;
            if gesture.valid {
                if let Some(from) = gesture
                    .from
                    .filter(|from| input.position.piece_at(*from).is_some())
                {
                    if input.selected != Some(from) {
                        action = Some(BoardAction::Select(from));
                    }
                }
            }
        }
    }
    if response.drag_stopped_by(PointerButton::Primary) {
        action = gesture.filter(|gesture| gesture.valid).and_then(|gesture| {
            let from = gesture
                .from
                .filter(|from| input.position.piece_at(*from).is_some())?;
            let at = release_pos?;
            Some(match geometry.square_at(at, input.flipped) {
                Some(to) if to != from => BoardAction::Move(Move { from, to }),
                Some(_) => BoardAction::Select(from),
                None => BoardAction::ClearSelection,
            })
        });
    } else if response.clicked_by(PointerButton::Primary)
        && gesture.is_some_and(|gesture| gesture.valid)
    {
        action = click_action(
            input,
            release_pos
                .or_else(|| response.interact_pointer_pos())
                .and_then(|at| geometry.square_at(at, input.flipped)),
        );
    }

    if response.secondary_clicked() || (response.has_focus() && escape) {
        gesture = None;
        action = Some(BoardAction::ClearSelection);
    }
    let drag = gesture
        .filter(|gesture| gesture.valid && gesture.dragging && down)
        .and_then(|gesture| {
            Some(DragPreview {
                from: gesture
                    .from
                    .filter(|from| input.position.piece_at(*from).is_some())?,
                at: pointer_pos?,
            })
        });
    if drag.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if response.hovered()
        && pointer_pos
            .and_then(|at| geometry.square_at(at, input.flipped))
            .is_some()
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    // Clearing on disable, cancellation and release also prevents a later
    // re-enable from completing a press that began while input was disabled.
    ui.ctx().data_mut(|data| {
        if let Some(gesture) = gesture.filter(|_| down) {
            data.insert_temp(id, gesture);
        } else {
            data.remove::<Gesture>(id);
        }
    });
    (action, drag)
}

fn click_action(input: &BoardInput<'_>, target: Option<u8>) -> Option<BoardAction> {
    if !input.interactive {
        return None;
    }
    let Some(target) = target.filter(|square| *square < 90) else {
        return Some(BoardAction::ClearSelection);
    };
    let selected = input.selected.filter(|square| *square < 90);
    if selected == Some(target) {
        return Some(BoardAction::ClearSelection);
    }
    let piece = input.position.piece_at(target);
    if let Some(from) = selected {
        if piece.is_some_and(|piece| piece.color == input.position.side_to_move()) {
            Some(BoardAction::Select(target))
        } else {
            Some(BoardAction::Move(Move { from, to: target }))
        }
    } else if piece.is_some() {
        Some(BoardAction::Select(target))
    } else {
        Some(BoardAction::ClearSelection)
    }
}

fn paint_board(painter: &Painter, geometry: Geometry, flipped: bool) {
    let cell = geometry.cell;
    let frame = geometry.frame;
    painter.rect_filled(frame, cell * 0.16, theme::BOARD_FRAME);
    painter.rect_filled(frame.shrink(cell * 0.08), cell * 0.11, theme::BOARD_TRIM);
    painter.rect_stroke(
        frame.shrink(cell * 0.10),
        cell * 0.09,
        Stroke::new(cell * 0.018, theme::BOARD_LIGHT.gamma_multiply(0.65)),
    );
    let wood = frame.shrink(cell * 0.19);
    painter.rect_filled(wood, cell * 0.06, theme::BOARD_WOOD);
    painter.rect_stroke(
        wood,
        cell * 0.06,
        Stroke::new(cell * 0.025, theme::BOARD_FRAME.gamma_multiply(0.5)),
    );
    painter.rect_stroke(
        wood.shrink(cell * 0.025),
        cell * 0.04,
        Stroke::new(cell * 0.025, theme::BOARD_LIGHT.gamma_multiply(0.7)),
    );
    // Fixed, low-contrast grain stays behind the grid and inside the inlay.
    let grain = painter.with_clip_rect(painter.clip_rect().intersect(wood.shrink(cell * 0.045)));
    for index in 0..44 {
        let y = wood.top() + wood.height() * (index as f32 + 0.5) / 44.0;
        let phase = index as f32 * 1.618;
        let points = (0..=12)
            .map(|segment| {
                let t = segment as f32 / 12.0;
                let bend = (t * std::f32::consts::TAU + phase).sin() * cell * 0.018;
                pos2(wood.left() + wood.width() * t, y + bend)
            })
            .collect();
        grain.add(egui::Shape::line(
            points,
            Stroke::new(
                cell * 0.008,
                theme::BOARD_GRAIN.gamma_multiply(0.04 + (index % 3) as f32 * 0.012),
            ),
        ));
    }
    let line = Stroke::new(cell * 0.021, BOARD_INK);
    for row in 0..10 {
        painter.line_segment(
            [
                geometry.point(0.0, row as f32),
                geometry.point(8.0, row as f32),
            ],
            line,
        );
    }
    for column in 0..9 {
        let x = column as f32;
        if column == 0 || column == 8 {
            painter.line_segment([geometry.point(x, 0.0), geometry.point(x, 9.0)], line);
        } else {
            painter.line_segment([geometry.point(x, 0.0), geometry.point(x, 4.0)], line);
            painter.line_segment([geometry.point(x, 5.0), geometry.point(x, 9.0)], line);
        }
    }
    painter.rect_stroke(
        Rect::from_min_max(geometry.point(0.0, 0.0), geometry.point(8.0, 9.0)).expand(cell * 0.055),
        0.0,
        Stroke::new(cell * 0.025, BOARD_INK),
    );
    for top in [0.0, 7.0] {
        painter.line_segment(
            [geometry.point(3.0, top), geometry.point(5.0, top + 2.0)],
            line,
        );
        painter.line_segment(
            [geometry.point(5.0, top), geometry.point(3.0, top + 2.0)],
            line,
        );
    }
    for row in [2, 7] {
        for column in [1, 7] {
            paint_star(painter, geometry, column, row);
        }
    }
    for row in [3, 6] {
        for column in [0, 2, 4, 6, 8] {
            paint_star(painter, geometry, column, row);
        }
    }
    let river_font = FontId::proportional(cell * 0.43);
    for (column, text) in [(2.0, "楚 河"), (6.0, "汉 界")] {
        painter.text(
            geometry.point(column, 4.5),
            Align2::CENTER_CENTER,
            text,
            river_font.clone(),
            BOARD_INK,
        );
    }
    let coordinate_font = FontId::monospace(cell * 0.22);
    for column in 0..9 {
        let file = if flipped { 8 - column } else { column };
        let label = char::from(b'a' + file as u8).to_string();
        for row in [-0.64, 9.64] {
            painter.text(
                geometry.point(column as f32, row),
                Align2::CENTER_CENTER,
                &label,
                coordinate_font.clone(),
                BOARD_INK,
            );
        }
    }
    for row in 0..10 {
        let rank = if flipped { row } else { 9 - row };
        for column in [-0.64, 8.64] {
            painter.text(
                geometry.point(column, row as f32),
                Align2::CENTER_CENTER,
                rank.to_string(),
                coordinate_font.clone(),
                BOARD_INK,
            );
        }
    }
}

fn paint_star(painter: &Painter, geometry: Geometry, column: i32, row: i32) {
    let center = geometry.point(column as f32, row as f32);
    let gap = geometry.cell * 0.095;
    let arm = geometry.cell * 0.13;
    let stroke = Stroke::new(geometry.cell * 0.019, BOARD_INK);
    for dx in [-1, 1] {
        if (column == 0 && dx < 0) || (column == 8 && dx > 0) {
            continue;
        }
        for dy in [-1, 1] {
            let corner = center + vec2(dx as f32 * gap, dy as f32 * gap);
            painter.line_segment([corner, corner + vec2(dx as f32 * arm, 0.0)], stroke);
            painter.line_segment([corner, corner + vec2(0.0, dy as f32 * arm)], stroke);
        }
    }
}

fn paint_hints(painter: &Painter, geometry: Geometry, input: &BoardInput<'_>) {
    let cell = geometry.cell;
    if let Some(mv) = input.last_move {
        for (square, alpha) in [(mv.from, 0.10), (mv.to, 0.18)] {
            if let Some(center) = geometry.square_center(square, input.flipped) {
                painter.rect_filled(
                    Rect::from_center_size(center, Vec2::splat(cell * 0.94)),
                    cell * 0.09,
                    BOARD_LAST_MOVE.gamma_multiply(alpha),
                );
            }
        }
    }
    for &square in input.legal_destinations {
        if let Some(center) = geometry.square_center(square, input.flipped) {
            if input.position.piece_at(square).is_some() {
                painter.circle_stroke(
                    center,
                    cell * 0.455,
                    Stroke::new(cell * 0.047, BOARD_SELECTION),
                );
            } else {
                painter.circle_filled(center, cell * 0.16, BOARD_SELECTION.gamma_multiply(0.15));
                painter.circle_filled(center, cell * 0.092, BOARD_SELECTION);
            }
        }
    }
    if let Some(center) = input
        .selected
        .and_then(|square| geometry.square_center(square, input.flipped))
    {
        painter.circle_filled(center, cell * 0.475, BOARD_SELECTION.gamma_multiply(0.17));
        painter.circle_stroke(
            center,
            cell * 0.455,
            Stroke::new(cell * 0.049, BOARD_SELECTION),
        );
    }
    // Only the current position's checked general receives this outer ring.
    // Draft editors never enter this path or infer legality from their pieces.
    if let Some(center) = checked_king_square(input.position)
        .and_then(|square| geometry.square_center(square, input.flipped))
    {
        painter.circle_stroke(center, cell * 0.495, Stroke::new(cell * 0.025, BOARD_CHECK));
    }
}

fn checked_king_square(position: &Position) -> Option<u8> {
    let color = position.side_to_move();
    if !position.is_in_check(color) {
        return None;
    }
    position
        .squares()
        .iter()
        .position(|piece| {
            *piece
                == Some(Piece {
                    color,
                    kind: PieceKind::King,
                })
        })
        .map(|square| square as u8)
}

fn arrow_endpoints(
    geometry: Geometry,
    input: &BoardInput<'_>,
    arrow: PvArrow,
) -> Option<[Pos2; 2]> {
    if !(1..=3).contains(&arrow.multipv) || !input.position.is_legal_move(arrow.mv) {
        return None;
    }
    Some([
        geometry.square_center(arrow.mv.from, input.flipped)?,
        geometry.square_center(arrow.mv.to, input.flipped)?,
    ])
}

fn paint_arrows(painter: &Painter, geometry: Geometry, input: &BoardInput<'_>) {
    // Paint the primary line last so its thicker arrow remains distinguishable.
    // Input is already bounded by AnalysisState; keep the painter bounded too.
    for multipv in (1..=3).rev() {
        let Some(&arrow) = input
            .arrows
            .iter()
            .take(3)
            .find(|arrow| arrow.multipv == multipv)
        else {
            continue;
        };
        let Some([from, to]) = arrow_endpoints(geometry, input, arrow) else {
            continue;
        };
        let (weight, color) = match multipv {
            1 => (0.10, theme::PV_PRIMARY.gamma_multiply(0.90)),
            2 => (0.065, theme::PV_SECONDARY.gamma_multiply(0.58)),
            _ => (0.05, theme::PV_TERTIARY.gamma_multiply(0.46)),
        };
        let direction = (to - from).normalized();
        let normal = vec2(-direction.y, direction.x);
        let start = from + direction * (geometry.cell * 0.22);
        let tip = to - direction * (geometry.cell * 0.17);
        let head_length = geometry.cell * (0.22 + weight);
        let head_width = geometry.cell * (0.12 + weight * 0.55);
        let base = tip - direction * head_length;
        painter.line_segment([start, base], Stroke::new(geometry.cell * weight, color));
        painter.add(egui::Shape::convex_polygon(
            vec![tip, base + normal * head_width, base - normal * head_width],
            color,
            Stroke::NONE,
        ));
    }
}

fn paint_corners(painter: &Painter, center: Pos2, cell: f32, color: Color32) {
    for dx in [-1.0, 1.0] {
        for dy in [-1.0, 1.0] {
            let corner = center + vec2(dx, dy) * (cell * 0.46);
            let stroke = Stroke::new(cell * 0.037, color);
            painter.line_segment([corner, corner - vec2(dx * cell * 0.15, 0.0)], stroke);
            painter.line_segment([corner, corner - vec2(0.0, dy * cell * 0.15)], stroke);
        }
    }
}

fn paint_piece(painter: &Painter, center: Pos2, cell: f32, piece: Piece, opacity: u8) {
    let radius = cell * 0.395;
    let alpha = f32::from(opacity) / 255.0;
    let color = |color: Color32| color.gamma_multiply(alpha);
    painter.circle_filled(
        center + vec2(cell * 0.02, cell * 0.055),
        radius + cell * 0.025,
        theme::SHADOW.gamma_multiply(alpha * 0.10),
    );
    painter.circle_filled(
        center + vec2(cell * 0.018, cell * 0.033),
        radius,
        theme::SHADOW.gamma_multiply(alpha * 0.20),
    );
    if opacity == 255 {
        painter.circle_filled(center, radius, theme::PIECE_EDGE);
        painter.circle_filled(
            center - vec2(cell * 0.01, cell * 0.016),
            radius - cell * 0.025,
            theme::PIECE_LIGHT,
        );
        painter.circle_filled(
            center + vec2(0.0, cell * 0.01),
            radius - cell * 0.04,
            theme::PIECE_BEVEL,
        );
        painter.circle_filled(center, radius - cell * 0.052, theme::PIECE_FACE);
    } else {
        // A single translucent face keeps the source ghost light during drags.
        painter.circle_filled(center, radius, color(theme::PIECE_FACE));
    }
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(cell * 0.025, color(theme::PIECE_RIM)),
    );
    painter.circle_stroke(
        center,
        radius - cell * 0.052,
        Stroke::new(cell * 0.015, color(theme::PIECE_EDGE)),
    );
    let ink = match piece.color {
        Color::Red => color(theme::PIECE_RED),
        Color::Black => color(theme::PIECE_BLACK),
    };
    painter.text(
        center,
        Align2::CENTER_CENTER,
        piece_label(piece),
        FontId::proportional(cell * 0.53),
        ink,
    );
}

fn piece_label(piece: Piece) -> &'static str {
    match (piece.color, piece.kind) {
        (Color::Red, PieceKind::King) => "帥",
        (Color::Red, PieceKind::Advisor) => "仕",
        (Color::Red, PieceKind::Elephant) => "相",
        (Color::Red, PieceKind::Horse) => "傌",
        (Color::Red, PieceKind::Rook) => "俥",
        (Color::Red, PieceKind::Cannon) => "炮",
        (Color::Red, PieceKind::Pawn) => "兵",
        (Color::Black, PieceKind::King) => "將",
        (Color::Black, PieceKind::Advisor) => "士",
        (Color::Black, PieceKind::Elephant) => "象",
        (Color::Black, PieceKind::Horse) => "馬",
        (Color::Black, PieceKind::Rook) => "車",
        (Color::Black, PieceKind::Cannon) => "砲",
        (Color::Black, PieceKind::Pawn) => "卒",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> Geometry {
        Geometry {
            frame: Rect::from_min_size(pos2(15.0, 20.0), vec2(485.0, 535.0)),
            origin: pos2(100.0, 100.0),
            cell: 50.0,
        }
    }

    fn input(position: &Position) -> BoardInput<'_> {
        BoardInput {
            position,
            revision: 0,
            selected: None,
            legal_destinations: &[],
            last_move: None,
            arrows: &[],
            flipped: false,
            interactive: true,
        }
    }

    #[test]
    fn check_ring_follows_current_general_and_clears_after_legal_escape() {
        fn ring_centers(position: &Position, flipped: bool) -> Vec<Pos2> {
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                paint_hints(
                    &ctx.layer_painter(egui::LayerId::background()),
                    geometry(),
                    &BoardInput {
                        flipped,
                        ..input(position)
                    },
                );
            });
            output
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Circle(circle) if circle.stroke.color == BOARD_CHECK => {
                        Some(circle.center)
                    }
                    _ => None,
                })
                .collect()
        }

        for flipped in [false, true] {
            assert!(ring_centers(&Position::startpos(), flipped).is_empty());
            for (fen, square, escape) in [
                ("5k3/9/9/9/4r4/9/9/9/9/4K4 w - - 0 1", 4, "e0d0"),
                ("4k4/9/9/9/9/4R4/9/9/9/5K3 b - - 0 1", 85, "e9d9"),
            ] {
                let mut position = Position::from_fen(fen).unwrap();
                assert_eq!(
                    ring_centers(&position, flipped),
                    vec![geometry().square_center(square, flipped).unwrap()],
                );
                position.make_move(escape.parse().unwrap()).unwrap();
                assert!(ring_centers(&position, flipped).is_empty());
            }
        }
    }

    #[test]
    fn every_square_roundtrips_in_both_orientations_and_sizes() {
        for size in [vec2(750.0, 650.0), vec2(320.0, 720.0), vec2(1250.0, 300.0)] {
            let geometry = Geometry::fit(Rect::from_min_size(pos2(31.0, 47.0), size)).unwrap();
            for flipped in [false, true] {
                for square in 0..90 {
                    let center = geometry.square_center(square, flipped).unwrap();
                    assert_eq!(geometry.square_at(center, flipped), Some(square));
                    for offset in [vec2(-0.49, -0.49), vec2(0.49, 0.49)] {
                        assert_eq!(
                            geometry.square_at(center + offset * geometry.cell, flipped),
                            Some(square),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn iccs_corners_and_flip_reverse_both_axes() {
        let geometry = geometry();
        for (square, column, row) in [(0, 0.0, 9.0), (8, 8.0, 9.0), (81, 0.0, 0.0), (89, 8.0, 0.0)]
        {
            assert_eq!(
                geometry.square_center(square, false),
                Some(geometry.point(column, row))
            );
            assert_eq!(
                geometry.square_center(square, true),
                Some(geometry.point(8.0 - column, 9.0 - row))
            );
        }
        for square in 0..90 {
            assert_eq!(
                geometry.square_center(square, true),
                geometry.square_center(89 - square, false)
            );
        }
    }

    #[test]
    fn hit_cells_have_explicit_half_open_boundaries() {
        let geometry = geometry();
        for flipped in [false, true] {
            assert!(geometry
                .square_at(geometry.point(-0.5, -0.5), flipped)
                .is_some());
            assert!(geometry
                .square_at(geometry.point(8.499, 9.499), flipped)
                .is_some());
            for point in [(-0.501, 0.0), (0.0, -0.501), (8.5, 0.0), (0.0, 9.5)] {
                assert_eq!(
                    geometry.square_at(geometry.point(point.0, point.1), flipped),
                    None
                );
            }
            assert_eq!(
                geometry.square_at(geometry.point(0.5, 0.5), flipped),
                geometry.square_at(geometry.point(1.0, 1.0), flipped)
            );
            for pointer in [
                pos2(f32::NAN, 100.0),
                pos2(100.0, f32::NAN),
                pos2(f32::INFINITY, 100.0),
                pos2(100.0, f32::NEG_INFINITY),
            ] {
                assert_eq!(geometry.square_at(pointer, flipped), None);
            }
        }
        assert_eq!(geometry.square_center(90, false), None);
        assert_eq!(geometry.square_center(u8::MAX, true), None);
    }

    #[test]
    fn fitted_frame_is_left_aligned_and_stays_inside_available_space() {
        let canvas = Rect::from_min_size(pos2(25.0, 30.0), vec2(750.0, 650.0));
        let geometry = Geometry::fit(canvas).unwrap();
        assert!(canvas.contains(geometry.frame.min));
        assert!(canvas.contains(geometry.frame.max));
        assert!((geometry.frame.left() - canvas.left()).abs() < 0.001);
        assert!(Geometry::fit(Rect::from_min_size(Pos2::ZERO, vec2(0.0, 100.0))).is_none());
        assert!(Geometry::fit(Rect::from_min_size(Pos2::ZERO, vec2(100.0, 0.0))).is_none());
    }

    fn frame(
        ctx: &egui::Context,
        input: BoardInput<'_>,
        events: Vec<egui::Event>,
    ) -> (Geometry, Option<BoardAction>) {
        let mut result = None;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(750.0, 650.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let geometry = Geometry::fit(ui.available_rect_before_wrap()).unwrap();
                    result = Some((geometry, show(ui, input)));
                });
            },
        );
        result.unwrap()
    }

    fn button(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    #[test]
    fn drag_uses_press_square_even_after_crossing_other_intersections() {
        for flipped in [false, true] {
            let ctx = egui::Context::default();
            let position = Position::startpos();
            let mut input = input(&position);
            input.flipped = flipped;
            let (geometry, _) = frame(&ctx, input, vec![]);
            let from = geometry.square_center(0, flipped).unwrap();
            let across = geometry.square_center(20, flipped).unwrap();
            let to = geometry.square_center(29, flipped).unwrap();
            assert_eq!(
                frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(from), button(from, true)]
                )
                .1,
                None,
            );
            assert_eq!(
                frame(&ctx, input, vec![egui::Event::PointerMoved(across)]).1,
                Some(BoardAction::Select(0)),
            );
            input.selected = Some(0);
            assert_eq!(
                frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(to), button(to, false)]
                )
                .1,
                Some(BoardAction::Move(Move { from: 0, to: 29 })),
            );
        }
    }

    #[test]
    fn disabling_cancels_a_press_and_reenable_does_not_complete_it() {
        let ctx = egui::Context::default();
        let position = Position::startpos();
        let mut input = input(&position);
        let (geometry, _) = frame(&ctx, input, vec![]);
        let from = geometry.square_center(0, false).unwrap();
        let to = geometry.square_center(20, false).unwrap();
        frame(
            &ctx,
            input,
            vec![egui::Event::PointerMoved(from), button(from, true)],
        );
        input.interactive = false;
        assert_eq!(
            frame(&ctx, input, vec![egui::Event::PointerMoved(to)]).1,
            None
        );
        input.interactive = true;
        assert_eq!(frame(&ctx, input, vec![button(to, false)]).1, None);
        input.interactive = false;
        assert_eq!(frame(&ctx, input, vec![button(from, true)]).1, None);
        assert_eq!(frame(&ctx, input, vec![button(from, false)]).1, None);
    }

    #[test]
    fn changing_orientation_or_position_cancels_an_active_drag() {
        for flip in [false, true] {
            let ctx = egui::Context::default();
            let mut position = Position::startpos();
            let (geometry, _) = frame(&ctx, input(&position), vec![]);
            let from = geometry.square_center(0, false).unwrap();
            let to = geometry.square_center(20, false).unwrap();
            frame(
                &ctx,
                input(&position),
                vec![egui::Event::PointerMoved(from), button(from, true)],
            );
            frame(&ctx, input(&position), vec![egui::Event::PointerMoved(to)]);
            if !flip {
                position.make_move("h2e2".parse().unwrap()).unwrap();
            }
            let mut input = input(&position);
            input.flipped = flip;
            assert_eq!(frame(&ctx, input, vec![button(to, false)]).1, None);
        }
    }

    #[test]
    fn arrow_endpoints_follow_both_axes_and_validate_the_current_position() {
        let geometry = geometry();
        let mut position = Position::startpos();
        let arrow = PvArrow {
            mv: "h2e2".parse().unwrap(),
            multipv: 1,
        };
        let original = arrow_endpoints(geometry, &input(&position), arrow).unwrap();
        assert_eq!(
            original,
            [geometry.point(7.0, 7.0), geometry.point(4.0, 7.0)]
        );
        let flipped = BoardInput {
            flipped: true,
            ..input(&position)
        };
        let reversed = arrow_endpoints(geometry, &flipped, arrow).unwrap();
        assert_eq!(
            reversed,
            [geometry.point(1.0, 2.0), geometry.point(4.0, 2.0)]
        );
        let center = geometry.point(4.0, 4.5);
        for (before, after) in original.into_iter().zip(reversed) {
            assert!(((before - center) + (after - center)).length() < 0.001);
        }
        for mv in [Move { from: 0, to: 10 }, Move { from: 0, to: 255 }] {
            assert!(
                arrow_endpoints(geometry, &input(&position), PvArrow { mv, ..arrow }).is_none()
            );
        }
        for multipv in [0, 4, u32::MAX] {
            assert!(
                arrow_endpoints(geometry, &input(&position), PvArrow { multipv, ..arrow })
                    .is_none()
            );
        }
        position.make_move(arrow.mv).unwrap();
        assert!(arrow_endpoints(geometry, &input(&position), arrow).is_none());
        let reply = PvArrow {
            mv: "h9g7".parse().unwrap(),
            multipv: 2,
        };
        assert!(arrow_endpoints(geometry, &input(&position), reply).is_some());
    }

    #[test]
    fn same_hash_new_revision_cancels_both_clicks_and_drags() {
        for dragging in [false, true] {
            let ctx = egui::Context::default();
            let position = Position::startpos();
            let mut input = input(&position);
            input.revision = 10;
            let (geometry, _) = frame(&ctx, input, vec![]);
            let from = geometry.square_center(0, false).unwrap();
            let to = geometry.square_center(9, false).unwrap();
            frame(
                &ctx,
                input,
                vec![egui::Event::PointerMoved(from), button(from, true)],
            );
            let released_at = if dragging {
                frame(&ctx, input, vec![egui::Event::PointerMoved(to)]);
                to
            } else {
                from
            };
            // No hash or orientation change: only the new state identity cancels it.
            input.revision += 1;
            assert_eq!(frame(&ctx, input, vec![button(released_at, false)]).1, None);
            frame(
                &ctx,
                input,
                vec![egui::Event::PointerMoved(from), button(from, true)],
            );
            assert_eq!(
                frame(&ctx, input, vec![button(from, false)]).1,
                Some(BoardAction::Select(0))
            );
        }
    }

    #[test]
    fn clicks_reselect_clear_and_delegate_move_legality() {
        let position = Position::startpos();
        let mut input = input(&position);
        assert_eq!(click_action(&input, Some(0)), Some(BoardAction::Select(0)));
        input.selected = Some(0);
        assert_eq!(
            click_action(&input, Some(0)),
            Some(BoardAction::ClearSelection)
        );
        assert_eq!(click_action(&input, Some(1)), Some(BoardAction::Select(1)));
        // A diagonal rook move is deliberately forwarded, even with no legal hints.
        assert_eq!(
            click_action(&input, Some(10)),
            Some(BoardAction::Move(Move { from: 0, to: 10 }))
        );
        assert_eq!(
            click_action(&input, None),
            Some(BoardAction::ClearSelection)
        );
        input.interactive = false;
        assert_eq!(click_action(&input, Some(10)), None);
        assert_eq!(click_action(&input, None), None);
    }

    mod editor_tests {
        use super::*;

        fn input(squares: &[Option<Piece>; 90]) -> EditorBoardInput<'_> {
            EditorBoardInput {
                squares,
                side_to_move: Color::Red,
                selected: None,
                revision: 1,
                session: 1,
                flipped: false,
                interactive: true,
            }
        }

        fn frame(
            ctx: &egui::Context,
            input: EditorBoardInput<'_>,
            events: Vec<egui::Event>,
        ) -> (Geometry, Option<EditorBoardAction>, egui::CursorIcon) {
            frame_enabled(ctx, input, events, true)
        }

        fn frame_enabled(
            ctx: &egui::Context,
            input: EditorBoardInput<'_>,
            events: Vec<egui::Event>,
            enabled: bool,
        ) -> (Geometry, Option<EditorBoardAction>, egui::CursorIcon) {
            let mut result = None;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(750.0, 650.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if !enabled {
                            ui.disable();
                        }
                        let canvas = ui.available_rect_before_wrap();
                        let geometry = Geometry::fit(canvas).unwrap();
                        result = Some((geometry, show_editor(ui, input)));
                        // The editor must reserve the full height just like play mode.
                        assert!((ui.min_rect().bottom() - canvas.bottom()).abs() < 0.001);
                    });
                },
            );
            assert!(!output.shapes.is_empty());
            let (geometry, action) = result.unwrap();
            (geometry, action, output.platform_output.cursor_icon)
        }

        fn secondary(pos: Pos2, pressed: bool) -> egui::Event {
            egui::Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::default(),
            }
        }

        fn escape() -> egui::Event {
            egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }
        }

        #[test]
        fn editor_clicks_every_empty_square_in_both_orientations() {
            let squares = [None; 90];
            for flipped in [false, true] {
                let ctx = egui::Context::default();
                let input = EditorBoardInput {
                    flipped,
                    selected: Some(37),
                    side_to_move: Color::Black,
                    ..input(&squares)
                };
                let (geometry, ..) = frame(&ctx, input, vec![]);
                for square in 0..90 {
                    let at = geometry.square_center(square, flipped).unwrap();
                    assert_eq!(
                        frame(
                            &ctx,
                            input,
                            vec![egui::Event::PointerMoved(at), button(at, true)]
                        )
                        .1,
                        None,
                    );
                    assert_eq!(
                        frame(&ctx, input, vec![button(at, false)]).1,
                        Some(EditorBoardAction::Click(square)),
                    );
                }
            }
        }

        #[test]
        fn editor_click_and_erase_accept_press_and_release_in_one_frame() {
            let squares = [None; 90];
            let ctx = egui::Context::default();
            let input = input(&squares);
            let (geometry, ..) = frame(&ctx, input, vec![]);
            let at = geometry.square_center(40, false).unwrap();
            assert_eq!(
                frame(
                    &ctx,
                    input,
                    vec![
                        egui::Event::PointerMoved(at),
                        button(at, true),
                        button(at, false)
                    ]
                )
                .1,
                Some(EditorBoardAction::Click(40)),
            );
            assert_eq!(
                frame(&ctx, input, vec![secondary(at, true), secondary(at, false)]).1,
                Some(EditorBoardAction::Erase(40)),
            );
        }

        #[test]
        fn editor_clicks_occupied_and_selected_squares_without_side_filtering() {
            let mut squares = [None; 90];
            squares[0] = Some(Piece {
                color: Color::Red,
                kind: PieceKind::Rook,
            });
            squares[89] = Some(Piece {
                color: Color::Black,
                kind: PieceKind::Pawn,
            });
            for flipped in [false, true] {
                for side_to_move in [Color::Red, Color::Black] {
                    let ctx = egui::Context::default();
                    let mut input = EditorBoardInput {
                        flipped,
                        side_to_move,
                        ..input(&squares)
                    };
                    let (geometry, ..) = frame(&ctx, input, vec![]);
                    for square in [0, 89] {
                        input.selected = Some(square);
                        let at = geometry.square_center(square, flipped).unwrap();
                        frame(
                            &ctx,
                            input,
                            vec![egui::Event::PointerMoved(at), button(at, true)],
                        );
                        assert_eq!(
                            frame(&ctx, input, vec![button(at, false)]).1,
                            Some(EditorBoardAction::Click(square)),
                        );
                    }
                }
            }
        }

        #[test]
        fn editor_free_drag_uses_pressed_piece_of_either_color_and_allows_occupied_targets() {
            for flipped in [false, true] {
                for color in [Color::Red, Color::Black] {
                    for target_color in [None, Some(color), Some(color.opposite())] {
                        let ctx = egui::Context::default();
                        let mut squares = [None; 90];
                        squares[0] = Some(Piece {
                            color,
                            kind: PieceKind::Elephant,
                        });
                        squares[20] = Some(Piece {
                            color: color.opposite(),
                            kind: PieceKind::Horse,
                        });
                        squares[62] = target_color.map(|color| Piece {
                            color,
                            kind: PieceKind::Pawn,
                        });
                        let input = EditorBoardInput {
                            flipped,
                            side_to_move: color.opposite(),
                            selected: Some(20),
                            ..input(&squares)
                        };
                        let (geometry, ..) = frame(&ctx, input, vec![]);
                        let from = geometry.square_center(0, flipped).unwrap();
                        let across = geometry.square_center(20, flipped).unwrap();
                        let to = geometry.square_center(62, flipped).unwrap();
                        assert_eq!(
                            frame(
                                &ctx,
                                input,
                                vec![egui::Event::PointerMoved(from), button(from, true)]
                            )
                            .1,
                            None,
                        );
                        let dragging = frame(&ctx, input, vec![egui::Event::PointerMoved(across)]);
                        assert_eq!(dragging.1, None);
                        assert_eq!(dragging.2, egui::CursorIcon::Grabbing);
                        // Neither elephant movement, the river, side to move nor
                        // the occupant of the crossed/destination square is relevant.
                        assert_eq!(
                            frame(
                                &ctx,
                                input,
                                vec![egui::Event::PointerMoved(to), button(to, false)]
                            )
                            .1,
                            Some(EditorBoardAction::Move(Move { from: 0, to: 62 })),
                        );
                    }
                }
            }
        }

        #[test]
        fn editor_dragging_empty_source_does_not_place_or_move() {
            let ctx = egui::Context::default();
            let mut squares = [None; 90];
            squares[20] = Some(Piece {
                color: Color::Black,
                kind: PieceKind::Rook,
            });
            let input = EditorBoardInput {
                selected: Some(20),
                ..input(&squares)
            };
            let (geometry, ..) = frame(&ctx, input, vec![]);
            let from = geometry.square_center(0, false).unwrap();
            let to = geometry.square_center(20, false).unwrap();
            frame(
                &ctx,
                input,
                vec![egui::Event::PointerMoved(from), button(from, true)],
            );
            let dragging = frame(&ctx, input, vec![egui::Event::PointerMoved(to)]);
            assert_eq!(dragging.1, None);
            assert_ne!(dragging.2, egui::CursorIcon::Grabbing);
            assert_eq!(frame(&ctx, input, vec![button(to, false)]).1, None);
        }

        #[test]
        fn editor_secondary_click_erases_any_square_and_border_clears() {
            let mut squares = [None; 90];
            squares[0] = Some(Piece {
                color: Color::Red,
                kind: PieceKind::Rook,
            });
            squares[89] = Some(Piece {
                color: Color::Black,
                kind: PieceKind::Rook,
            });
            for flipped in [false, true] {
                let ctx = egui::Context::default();
                let input = EditorBoardInput {
                    flipped,
                    ..input(&squares)
                };
                let (geometry, ..) = frame(&ctx, input, vec![]);
                for square in [0, 40, 89] {
                    let at = geometry.square_center(square, flipped).unwrap();
                    assert_eq!(
                        frame(
                            &ctx,
                            input,
                            vec![egui::Event::PointerMoved(at), secondary(at, true)]
                        )
                        .1,
                        None,
                    );
                    assert_eq!(
                        frame(&ctx, input, vec![secondary(at, false)]).1,
                        Some(EditorBoardAction::Erase(square)),
                    );
                }
                let border = geometry.point(-0.7, 4.0);
                frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(border), secondary(border, true)],
                );
                assert_eq!(
                    frame(&ctx, input, vec![secondary(border, false)]).1,
                    Some(EditorBoardAction::ClearSelection),
                );
            }
        }

        #[test]
        fn editor_primary_border_clicks_respect_grid_bounds() {
            let squares = [None; 90];
            for flipped in [false, true] {
                let ctx = egui::Context::default();
                let input = EditorBoardInput {
                    flipped,
                    selected: Some(u8::MAX),
                    ..input(&squares)
                };
                let (geometry, ..) = frame(&ctx, input, vec![]);
                for (column, row) in [(-0.7, 4.0), (8.7, 4.0), (4.0, -0.7), (4.0, 9.7)] {
                    let at = geometry.point(column, row);
                    frame(
                        &ctx,
                        input,
                        vec![egui::Event::PointerMoved(at), button(at, true)],
                    );
                    assert_eq!(
                        frame(&ctx, input, vec![button(at, false)]).1,
                        Some(EditorBoardAction::ClearSelection),
                    );
                }
            }
        }

        #[test]
        fn editor_outside_clicks_and_escape_clear_without_board_focus() {
            let squares = [None; 90];
            for button in [super::button as fn(Pos2, bool) -> egui::Event, secondary] {
                let ctx = egui::Context::default();
                let input = EditorBoardInput {
                    selected: Some(40),
                    ..input(&squares)
                };
                frame(&ctx, input, vec![]);
                let outside = pos2(2.0, 2.0);
                assert_eq!(
                    frame(
                        &ctx,
                        input,
                        vec![egui::Event::PointerMoved(outside), button(outside, true)]
                    )
                    .1,
                    None,
                );
                assert_eq!(
                    frame(&ctx, input, vec![button(outside, false)]).1,
                    Some(EditorBoardAction::ClearSelection),
                );
                assert_eq!(
                    frame(&ctx, input, vec![escape()]).1,
                    Some(EditorBoardAction::ClearSelection),
                );
            }
        }

        #[test]
        fn editor_drop_outside_widget_clears_and_cannot_complete_later() {
            let mut squares = [None; 90];
            squares[0] = Some(Piece {
                color: Color::Red,
                kind: PieceKind::Pawn,
            });
            for flipped in [false, true] {
                let ctx = egui::Context::default();
                let input = EditorBoardInput {
                    flipped,
                    selected: Some(0),
                    ..input(&squares)
                };
                let (geometry, ..) = frame(&ctx, input, vec![]);
                let from = geometry.square_center(0, flipped).unwrap();
                let outside = pos2(-20.0, -20.0);
                frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                frame(&ctx, input, vec![egui::Event::PointerMoved(outside)]);
                assert_eq!(
                    frame(&ctx, input, vec![button(outside, false)]).1,
                    Some(EditorBoardAction::ClearSelection),
                );
                assert_eq!(
                    frame(&ctx, input, vec![egui::Event::PointerMoved(from)]).1,
                    None
                );
            }
        }

        #[test]
        fn editor_escape_cancels_held_clicks_and_drags() {
            let mut squares = [None; 90];
            squares[0] = Some(Piece {
                color: Color::Red,
                kind: PieceKind::Pawn,
            });
            for dragging in [false, true] {
                let ctx = egui::Context::default();
                let input = EditorBoardInput {
                    selected: Some(0),
                    ..input(&squares)
                };
                let (geometry, ..) = frame(&ctx, input, vec![]);
                let from = geometry.square_center(0, false).unwrap();
                let to = geometry.square_center(20, false).unwrap();
                frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                let release = if dragging {
                    frame(&ctx, input, vec![egui::Event::PointerMoved(to)]);
                    to
                } else {
                    from
                };
                let cleared = frame(&ctx, input, vec![escape()]);
                assert_eq!(cleared.1, Some(EditorBoardAction::ClearSelection));
                assert_ne!(cleared.2, egui::CursorIcon::Grabbing);
                assert_eq!(frame(&ctx, input, vec![button(release, false)]).1, None);
            }
        }

        #[test]
        fn editor_identity_changes_cancel_clicks_drags_and_erases_without_revival() {
            let mut squares = [None; 90];
            squares[0] = Some(Piece {
                color: Color::Black,
                kind: PieceKind::Cannon,
            });
            for identity in 0..3 {
                for gesture_kind in 0..3 {
                    for revert in [false, true] {
                        let ctx = egui::Context::default();
                        let original = input(&squares);
                        let (geometry, ..) = frame(&ctx, original, vec![]);
                        let from = geometry.square_center(0, false).unwrap();
                        let to = geometry.square_center(20, false).unwrap();
                        let button = if gesture_kind == 2 {
                            secondary
                        } else {
                            super::button
                        };
                        frame(
                            &ctx,
                            original,
                            vec![egui::Event::PointerMoved(from), button(from, true)],
                        );
                        let release = if gesture_kind == 1 {
                            frame(&ctx, original, vec![egui::Event::PointerMoved(to)]);
                            to
                        } else {
                            from
                        };
                        let mut changed = original;
                        match identity {
                            0 => changed.revision += 1,
                            1 => changed.session += 1,
                            _ => changed.flipped = !changed.flipped,
                        }
                        let release_input = if revert {
                            let cancelled = frame(&ctx, changed, vec![]);
                            assert_eq!(cancelled.1, None);
                            assert_ne!(cancelled.2, egui::CursorIcon::Grabbing);
                            original
                        } else {
                            changed
                        };
                        assert_eq!(
                            frame(&ctx, release_input, vec![button(release, false)]).1,
                            None
                        );
                        let at = geometry.square_center(0, release_input.flipped).unwrap();
                        frame(
                            &ctx,
                            release_input,
                            vec![egui::Event::PointerMoved(at), button(at, true)],
                        );
                        assert_eq!(
                            frame(&ctx, release_input, vec![button(at, false)]).1,
                            Some(if gesture_kind == 2 {
                                EditorBoardAction::Erase(0)
                            } else {
                                EditorBoardAction::Click(0)
                            }),
                        );
                    }
                }
            }
        }

        #[test]
        fn editor_disable_cancels_all_buttons_and_ignores_disabled_presses() {
            let mut squares = [None; 90];
            squares[0] = Some(Piece {
                color: Color::Red,
                kind: PieceKind::Rook,
            });
            for parent_disabled in [false, true] {
                for gesture_kind in 0..3 {
                    let ctx = egui::Context::default();
                    let enabled = input(&squares);
                    let disabled = EditorBoardInput {
                        interactive: parent_disabled,
                        ..enabled
                    };
                    let (geometry, ..) = frame(&ctx, enabled, vec![]);
                    let from = geometry.square_center(0, false).unwrap();
                    let to = geometry.square_center(20, false).unwrap();
                    let button = if gesture_kind == 2 {
                        secondary
                    } else {
                        super::button
                    };
                    frame(
                        &ctx,
                        enabled,
                        vec![egui::Event::PointerMoved(from), button(from, true)],
                    );
                    let release = if gesture_kind == 1 {
                        frame(&ctx, enabled, vec![egui::Event::PointerMoved(to)]);
                        to
                    } else {
                        from
                    };
                    let cancelled = frame_enabled(&ctx, disabled, vec![], !parent_disabled);
                    assert_eq!(cancelled.1, None);
                    assert_ne!(cancelled.2, egui::CursorIcon::Grabbing);
                    assert_eq!(frame(&ctx, enabled, vec![button(release, false)]).1, None);
                    frame_enabled(
                        &ctx,
                        disabled,
                        vec![egui::Event::PointerMoved(from), button(from, true)],
                        !parent_disabled,
                    );
                    assert_eq!(frame(&ctx, enabled, vec![button(from, false)]).1, None);
                    frame(&ctx, enabled, vec![button(from, true)]);
                    assert_eq!(
                        frame(&ctx, enabled, vec![button(from, false)]).1,
                        Some(if gesture_kind == 2 {
                            EditorBoardAction::Erase(0)
                        } else {
                            EditorBoardAction::Click(0)
                        }),
                    );
                }
            }
        }

        #[test]
        fn cancel_gestures_discards_live_clicks_and_drags_without_revision_changes() {
            let position = Position::startpos();
            for dragging in [false, true] {
                let ctx = egui::Context::default();
                let input = super::input(&position);
                let (geometry, _) = super::frame(&ctx, input, vec![]);
                let from = geometry.square_center(0, false).unwrap();
                let to = geometry.square_center(20, false).unwrap();
                super::frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                let release = if dragging {
                    super::frame(&ctx, input, vec![egui::Event::PointerMoved(to)]);
                    to
                } else {
                    from
                };
                cancel_gestures(&ctx);
                assert_eq!(super::frame(&ctx, input, vec![]).1, None);
                assert_eq!(
                    super::frame(&ctx, input, vec![button(release, false)]).1,
                    None
                );
                super::frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                assert_eq!(
                    super::frame(&ctx, input, vec![button(from, false)]).1,
                    Some(BoardAction::Select(0)),
                );
            }
        }

        #[test]
        fn cancel_gestures_discards_editor_clicks_drags_and_erases_without_identity_changes() {
            let mut squares = [None; 90];
            squares[0] = Some(Piece {
                color: Color::Black,
                kind: PieceKind::Horse,
            });
            for gesture_kind in 0..3 {
                let ctx = egui::Context::default();
                let input = input(&squares);
                let (geometry, ..) = frame(&ctx, input, vec![]);
                let from = geometry.square_center(0, false).unwrap();
                let to = geometry.square_center(20, false).unwrap();
                let button = if gesture_kind == 2 {
                    secondary
                } else {
                    super::button
                };
                frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                let release = if gesture_kind == 1 {
                    frame(&ctx, input, vec![egui::Event::PointerMoved(to)]);
                    to
                } else {
                    from
                };
                cancel_gestures(&ctx);
                let cancelled = frame(&ctx, input, vec![]);
                assert_eq!(cancelled.1, None);
                assert_ne!(cancelled.2, egui::CursorIcon::Grabbing);
                assert_eq!(frame(&ctx, input, vec![button(release, false)]).1, None);
                frame(
                    &ctx,
                    input,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                assert_eq!(
                    frame(&ctx, input, vec![button(from, false)]).1,
                    Some(if gesture_kind == 2 {
                        EditorBoardAction::Erase(0)
                    } else {
                        EditorBoardAction::Click(0)
                    }),
                );
            }
        }

        #[test]
        fn cancel_gestures_keeps_live_revision_safe_across_editor_roundtrip() {
            let position = Position::startpos();
            for dragging in [false, true] {
                let ctx = egui::Context::default();
                let live = super::input(&position);
                let editor = input(position.squares());
                let (geometry, _) = super::frame(&ctx, live, vec![]);
                let from = geometry.square_center(0, false).unwrap();
                let to = geometry.square_center(20, false).unwrap();
                super::frame(
                    &ctx,
                    live,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                let release = if dragging {
                    super::frame(&ctx, live, vec![egui::Event::PointerMoved(to)]);
                    to
                } else {
                    from
                };
                cancel_gestures(&ctx);
                assert_eq!(frame(&ctx, editor, vec![]).1, None);
                cancel_gestures(&ctx);
                assert_eq!(
                    super::frame(&ctx, live, vec![button(release, false)]).1,
                    None
                );
                super::frame(
                    &ctx,
                    live,
                    vec![egui::Event::PointerMoved(from), button(from, true)],
                );
                assert_eq!(
                    super::frame(&ctx, live, vec![button(from, false)]).1,
                    Some(BoardAction::Select(0)),
                );
            }
        }

        #[test]
        fn editor_and_live_board_do_not_share_press_ownership_or_gestures() {
            let position = Position::startpos();
            for editor_first in [false, true] {
                let ctx = egui::Context::default();
                let mut live = super::input(&position);
                let mut editor = input(position.squares());
                let geometry = if editor_first {
                    frame(&ctx, editor, vec![]).0
                } else {
                    super::frame(&ctx, live, vec![]).0
                };
                let from = geometry.square_center(0, false).unwrap();
                let to = geometry.square_center(20, false).unwrap();
                let press = vec![egui::Event::PointerMoved(from), button(from, true)];
                if editor_first {
                    frame(&ctx, editor, press);
                    frame(&ctx, editor, vec![egui::Event::PointerMoved(to)]);
                    assert_eq!(super::frame(&ctx, live, vec![button(to, false)]).1, None);
                    editor.session += 1;
                    assert_eq!(frame(&ctx, editor, vec![]).1, None);
                } else {
                    super::frame(&ctx, live, press);
                    super::frame(&ctx, live, vec![egui::Event::PointerMoved(to)]);
                    assert_eq!(frame(&ctx, editor, vec![button(to, false)]).1, None);
                    live.revision += 1;
                    assert_eq!(super::frame(&ctx, live, vec![]).1, None);
                }
            }
        }
    }
}
