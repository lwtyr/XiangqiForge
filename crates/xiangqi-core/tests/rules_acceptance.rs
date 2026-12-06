//! Independent acceptance cases for design.md sections 2.1, 2.2, 5.1 and 7.2.
//! Fixtures describe positions and expected chess rules; no alternate move generator
//! or Perft implementation is used as an oracle.

use xiangqi_core::{
    Color, DrawReason, GameOutcome, Move, Piece, PieceKind, Position, WinReason, STARTPOS_FEN,
};

const INITIAL_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1";

fn mv(text: &str) -> Move {
    text.parse().unwrap()
}

fn sq(text: &str) -> u8 {
    let bytes = text.as_bytes();
    assert_eq!(bytes.len(), 2);
    assert!((b'a'..=b'i').contains(&bytes[0]));
    assert!(bytes[1].is_ascii_digit());
    (bytes[1] - b'0') * 9 + bytes[0] - b'a'
}

// This helper only serializes hand-selected pieces into FEN. It knows no moves.
fn fixture(turn: Color, pieces: &[(&str, char)]) -> Position {
    let mut board = [' '; 90];
    for &(square, piece) in pieces {
        let index = usize::from(sq(square));
        assert_eq!(board[index], ' ', "duplicate fixture square {square}");
        board[index] = piece;
    }
    let mut placement = String::new();
    for rank in (0..10).rev() {
        if rank != 9 {
            placement.push('/');
        }
        let mut empty = 0;
        for file in 0..9 {
            let piece = board[rank * 9 + file];
            if piece == ' ' {
                empty += 1;
            } else {
                if empty > 0 {
                    placement.push(char::from_digit(empty, 10).unwrap());
                    empty = 0;
                }
                placement.push(piece);
            }
        }
        if empty > 0 {
            placement.push(char::from_digit(empty, 10).unwrap());
        }
    }
    let side = if turn == Color::Red { 'w' } else { 'b' };
    let fen = format!("{placement} {side} - - 0 1");
    Position::from_fen(&fen).unwrap_or_else(|error| panic!("bad fixture {fen}: {error:?}"))
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    fen: String,
    pieces: Vec<Option<Piece>>,
    turn: Color,
    halfmove: u16,
    fullmove: u16,
    hash: u64,
    history: Vec<u64>,
}

fn snapshot(pos: &Position) -> Snapshot {
    Snapshot {
        fen: pos.to_fen(),
        pieces: (0..90).map(|square| pos.piece_at(square)).collect(),
        turn: pos.side_to_move(),
        halfmove: pos.halfmove_clock(),
        fullmove: pos.fullmove_number(),
        hash: pos.zobrist_hash(),
        history: pos.history_hashes().to_vec(),
    }
}

fn assert_move(pos: &Position, text: &str, legal: bool) {
    let movement = mv(text);
    assert_eq!(
        pos.is_legal_move(movement),
        legal,
        "legality of {text} in {}",
        pos.to_fen()
    );
    assert_eq!(
        pos.legal_moves().contains(&movement),
        legal,
        "generated membership of {text} in {}",
        pos.to_fen()
    );
}

fn assert_destinations(pos: &Position, from: &str, expected: &[&str]) {
    let mut actual: Vec<u8> = pos
        .legal_moves()
        .into_iter()
        .filter(|movement| movement.from == sq(from))
        .map(|movement| movement.to)
        .collect();
    let mut expected: Vec<u8> = expected.iter().map(|square| sq(square)).collect();
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected, "moves from {from} in {}", pos.to_fen());
}

#[test]
fn standard_fen_coordinates_and_notation_are_hard_gates() {
    let pos = Position::startpos();
    assert_eq!(STARTPOS_FEN, INITIAL_FEN);
    assert_eq!(pos.to_fen(), INITIAL_FEN);
    assert_eq!(Position::default().to_fen(), INITIAL_FEN);
    assert_eq!(pos.side_to_move(), Color::Red);
    assert_eq!(pos.halfmove_clock(), 0);
    assert_eq!(pos.fullmove_number(), 1);
    assert_eq!(pos.legal_moves().len(), 44);
    assert_eq!(mv("h2e2"), Move { from: 25, to: 22 });
    for (index, color, kind) in [
        (0, Color::Red, PieceKind::Rook),
        (4, Color::Red, PieceKind::King),
        (25, Color::Red, PieceKind::Cannon),
        (81, Color::Black, PieceKind::Rook),
        (85, Color::Black, PieceKind::King),
        (89, Color::Black, PieceKind::Rook),
    ] {
        assert_eq!(pos.piece_at(index), Some(Piece { color, kind }));
    }
    assert_eq!(pos.move_to_chinese(mv("h2e2")).unwrap(), "炮二平五");
    assert_eq!(pos.move_from_chinese("炮二平五").unwrap(), mv("h2e2"));
    assert!(!pos.is_in_check(Color::Red));
    assert!(!pos.is_in_check(Color::Black));
    assert_eq!(pos.outcome(), GameOutcome::Ongoing);
}

#[test]
fn every_initial_legal_move_round_trips_through_chinese_notation() {
    for pos in [
        Position::startpos(),
        Position::from_fen(&INITIAL_FEN.replace(" w ", " b ")).unwrap(),
    ] {
        for movement in pos.legal_moves() {
            let chinese = pos.move_to_chinese(movement).unwrap();
            assert_eq!(pos.move_from_chinese(&chinese).unwrap(), movement);
        }
    }
}

#[test]
fn fen_aliases_canonicalize_without_changing_board_or_hash() {
    let canonical = Position::startpos();
    for fen in [
        INITIAL_FEN.replace(" w ", " r "),
        INITIAL_FEN.replace('n', "h").replace('N', "H"),
        INITIAL_FEN.replace('b', "e").replace('B', "E"),
        INITIAL_FEN
            .replace('n', "h")
            .replace('N', "H")
            .replace('b', "e")
            .replace('B', "E")
            .replace(" w ", " r "),
    ] {
        let parsed = Position::from_fen(&fen).unwrap();
        assert_eq!(snapshot(&parsed), snapshot(&canonical), "{fen}");
    }
    let fen = INITIAL_FEN.replace("w - - 0 1", "b - - 119 321");
    let parsed = Position::from_fen(&fen).unwrap();
    assert_eq!(parsed.to_fen(), fen);
    assert_eq!(parsed.side_to_move(), Color::Black);
    assert_eq!(parsed.halfmove_clock(), 119);
    assert_eq!(parsed.fullmove_number(), 321);
}

#[test]
fn fen_rejects_bad_field_counts_board_shapes_pieces_and_counters() {
    let board = INITIAL_FEN.split_whitespace().next().unwrap();
    let bad = [
        String::new(),
        board.to_string(),
        format!("{board} w - - 0"),
        format!("{board} w - - 0 1 extra"),
        format!("{board} x - - 0 1"),
        format!("{board} w K - 0 1"),
        format!("{board} w - e3 0 1"),
        format!("{board} w - - -1 1"),
        format!("{board} w - - 65536 1"),
        format!("{board} w - - 0 65536"),
        format!("{board} w - - NaN 1"),
        format!("{board} w - - 0 nope"),
        "4k4/9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k4/9/9/9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k3/9/9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k5/9/9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k40/9/9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k4//9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k4/9/9/9/9/9/9/9/9/4QK3 w - - 0 1".to_string(),
        "9/9/9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k4/9/9/9/9/9/9/9/9/9 w - - 0 1".to_string(),
        "3kk4/9/9/9/9/9/9/9/9/4K4 w - - 0 1".to_string(),
        "4k4/9/9/9/9/9/9/9/9/3KK4 w - - 0 1".to_string(),
    ];
    for fen in bad {
        assert!(Position::from_fen(&fen).is_err(), "accepted {fen:?}");
    }
}

#[test]
fn fen_and_iccs_reject_unicode_and_malformed_input_without_panicking() {
    for fen in [
        "帅将",
        "4将4/9/9/9/9/9/9/9/9/4帅4 w - - 0 1",
        "4k4/９/9/9/9/9/9/9/9/4K4 w - - 0 1",
        "4k4/9/9/9/9/9/9/9/9/4K4 红 - - 0 1",
        "4k4/9/9/9/9/9/9/9/9/4K4 w - - １２ 1",
        "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 １",
        "4k4/9/9/9/9/9/9/9/9/4K4\0 w - - 0 1",
    ] {
        let result = std::panic::catch_unwind(|| Position::from_fen(fen));
        assert!(result.is_ok(), "FEN parser panicked for {fen:?}");
        assert!(result.unwrap().is_err(), "accepted {fen:?}");
    }
    for text in [
        "",
        "h2",
        "h2e",
        "h2e22",
        "j0a0",
        "a0j0",
        "a:a0",
        "a0a:",
        "h2 e2",
        "马二进三",
        "é00",
        "a0é",
        "a😀",
        "ｈ2e2",
        "a0\0a",
    ] {
        let result = std::panic::catch_unwind(|| text.parse::<Move>());
        assert!(result.is_ok(), "ICCS parser panicked for {text:?}");
        assert!(result.unwrap().is_err(), "accepted {text:?}");
    }
}

#[test]
fn horse_has_all_eight_jumps_when_legs_are_clear() {
    for (turn, horse) in [(Color::Red, 'N'), (Color::Black, 'n')] {
        let pos = fixture(turn, &[("d0", 'K'), ("f9", 'k'), ("e4", horse)]);
        assert_destinations(
            &pos,
            "e4",
            &["c3", "c5", "d2", "f2", "g3", "g5", "d6", "f6"],
        );
    }
}

#[test]
fn each_horse_leg_blocks_exactly_the_corresponding_two_jumps() {
    let all = ["c3", "c5", "d2", "f2", "g3", "g5", "d6", "f6"];
    for (turn, horse) in [(Color::Red, 'N'), (Color::Black, 'n')] {
        for (leg, blocked) in [
            ("d4", ["c3", "c5"]),
            ("f4", ["g3", "g5"]),
            ("e3", ["d2", "f2"]),
            ("e5", ["d6", "f6"]),
        ] {
            for blocker in ['P', 'p'] {
                let pos = fixture(
                    turn,
                    &[("d0", 'K'), ("f9", 'k'), ("e4", horse), (leg, blocker)],
                );
                let expected: Vec<&str> = all
                    .iter()
                    .copied()
                    .filter(|to| !blocked.contains(to))
                    .collect();
                assert_destinations(&pos, "e4", &expected);
            }
        }
    }
}

#[test]
fn elephants_check_each_eye_and_cannot_cross_the_river() {
    for (turn, elephant, from, destinations, eyes) in [
        (
            Color::Red,
            'B',
            "e2",
            ["c0", "g0", "c4", "g4"],
            ["d1", "f1", "d3", "f3"],
        ),
        (
            Color::Black,
            'b',
            "e7",
            ["c9", "g9", "c5", "g5"],
            ["d8", "f8", "d6", "f6"],
        ),
    ] {
        // The permanent e4 divider prevents facing kings; neither king is
        // accidentally checked by an opposing pawn used to fill an eye.
        let clear = fixture(
            turn,
            &[("e0", 'K'), ("e9", 'k'), ("e4", 'P'), (from, elephant)],
        );
        assert_destinations(&clear, from, &destinations);
        for (index, eye) in eyes.iter().enumerate() {
            for blocker in ['P', 'p'] {
                let blocked = fixture(
                    turn,
                    &[
                        ("e0", 'K'),
                        ("e9", 'k'),
                        ("e4", 'P'),
                        (from, elephant),
                        (eye, blocker),
                    ],
                );
                let expected: Vec<&str> = destinations
                    .iter()
                    .enumerate()
                    .filter_map(|(i, to)| (i != index).then_some(*to))
                    .collect();
                assert_destinations(&blocked, from, &expected);
            }
        }
    }
    let red = fixture(Color::Red, &[("d0", 'K'), ("f9", 'k'), ("c4", 'B')]);
    assert_destinations(&red, "c4", &["a2", "e2"]);
    assert_move(&red, "c4e6", false);
    let black = fixture(Color::Black, &[("d0", 'K'), ("f9", 'k'), ("c5", 'b')]);
    assert_destinations(&black, "c5", &["a7", "e7"]);
    assert_move(&black, "c5e3", false);
}

#[test]
fn advisors_move_diagonally_only_inside_their_own_palace() {
    let red = fixture(Color::Red, &[("d1", 'K'), ("f9", 'k'), ("e1", 'A')]);
    assert_destinations(&red, "e1", &["d0", "f0", "d2", "f2"]);
    assert_move(&red, "e1e2", false);
    let black = fixture(Color::Black, &[("d0", 'K'), ("f8", 'k'), ("e8", 'a')]);
    assert_destinations(&black, "e8", &["d7", "f7", "d9", "f9"]);
    assert_move(&black, "e8e7", false);
    let red_edge = fixture(Color::Red, &[("f0", 'K'), ("e9", 'k'), ("d2", 'A')]);
    assert_destinations(&red_edge, "d2", &["e1"]);
    let black_edge = fixture(Color::Black, &[("f0", 'K'), ("e9", 'k'), ("d7", 'a')]);
    assert_destinations(&black_edge, "d7", &["e8"]);
}

#[test]
fn kings_move_one_orthogonal_step_within_all_palace_boundaries() {
    let red = fixture(Color::Red, &[("e1", 'K'), ("e9", 'k'), ("e5", 'p')]);
    assert_destinations(&red, "e1", &["d1", "f1", "e0", "e2"]);
    assert_move(&red, "e1d2", false);
    assert_move(&red, "e1e3", false);
    let black = fixture(Color::Black, &[("e0", 'K'), ("e8", 'k'), ("e4", 'P')]);
    assert_destinations(&black, "e8", &["d8", "f8", "e7", "e9"]);
    assert_move(&black, "e8f7", false);
    for (from, to) in [("d1", "c1"), ("f1", "g1"), ("e2", "e3")] {
        let pos = fixture(Color::Red, &[(from, 'K'), ("e9", 'k'), ("e5", 'p')]);
        assert_move(&pos, &format!("{from}{to}"), false);
    }
    for (from, to) in [("d8", "c8"), ("f8", "g8"), ("e7", "e6")] {
        let pos = fixture(Color::Black, &[("e0", 'K'), (from, 'k'), ("e4", 'P')]);
        assert_move(&pos, &format!("{from}{to}"), false);
    }
}

#[test]
fn cannons_need_exactly_one_screen_to_capture_and_none_for_quiet_moves() {
    let clear = fixture(
        Color::Red,
        &[("e0", 'K'), ("f9", 'k'), ("b2", 'C'), ("b7", 'r')],
    );
    assert_move(&clear, "b2b7", false);
    assert_move(&clear, "b2b6", true);
    assert_move(&clear, "b2c3", false);
    for screen in ['P', 'p', 'C', 'c'] {
        let pos = fixture(
            Color::Red,
            &[
                ("e0", 'K'),
                ("f9", 'k'),
                ("b2", 'C'),
                ("b4", screen),
                ("b7", 'r'),
            ],
        );
        assert_move(&pos, "b2b7", true);
        assert_move(&pos, "b2b3", true);
        assert_move(&pos, "b2b4", false);
        assert_move(&pos, "b2b5", false);
    }
    let two = fixture(
        Color::Red,
        &[
            ("e0", 'K'),
            ("f9", 'k'),
            ("b2", 'C'),
            ("b4", 'P'),
            ("b5", 'p'),
            ("b7", 'r'),
        ],
    );
    assert_move(&two, "b2b7", false);
    let friendly = fixture(
        Color::Red,
        &[
            ("e0", 'K'),
            ("f9", 'k'),
            ("b2", 'C'),
            ("e2", 'p'),
            ("h2", 'R'),
        ],
    );
    assert_move(&friendly, "b2h2", false);
    let horizontal = fixture(
        Color::Red,
        &[
            ("e0", 'K'),
            ("f9", 'k'),
            ("b2", 'C'),
            ("e2", 'P'),
            ("h2", 'c'),
        ],
    );
    assert_move(&horizontal, "b2h2", true);
}

#[test]
fn rooks_cannot_jump_or_move_diagonally() {
    for (turn, rook, victim, blocker) in
        [(Color::Red, 'R', 'p', 'P'), (Color::Black, 'r', 'P', 'p')]
    {
        let clear = fixture(
            turn,
            &[("e0", 'K'), ("f9", 'k'), ("b2", rook), ("b7", victim)],
        );
        assert_move(&clear, "b2b7", true);
        assert_move(&clear, "b2h2", true);
        assert_move(&clear, "b2c3", false);
        let blocked = fixture(
            turn,
            &[
                ("e0", 'K'),
                ("f9", 'k'),
                ("b2", rook),
                ("b4", blocker),
                ("b7", victim),
            ],
        );
        assert_move(&blocked, "b2b7", false);
        assert_move(&blocked, "b2b3", true);
        assert_move(&blocked, "b2b4", false);
    }
}

#[test]
fn pawn_river_threshold_direction_and_sideways_moves_are_color_symmetric() {
    for (turn, pawn, from, destinations, backwards) in [
        (Color::Red, 'P', "e4", vec!["e5"], "e3"),
        (Color::Red, 'P', "e5", vec!["e6", "d5", "f5"], "e4"),
        (Color::Black, 'p', "e5", vec!["e4"], "e6"),
        (Color::Black, 'p', "e4", vec!["e3", "d4", "f4"], "e5"),
    ] {
        let pos = fixture(turn, &[("d0", 'K'), ("f9", 'k'), (from, pawn)]);
        assert_destinations(&pos, from, &destinations);
        assert_move(&pos, &format!("{from}{backwards}"), false);
    }
}

#[test]
fn pawns_at_the_last_rank_remain_pawns_and_move_sideways() {
    let mut red = fixture(Color::Red, &[("f0", 'K'), ("d8", 'k'), ("e9", 'P')]);
    assert_destinations(&red, "e9", &["d9", "f9"]);
    red.make_move(mv("e9f9")).unwrap();
    assert_eq!(
        red.piece_at(sq("f9")),
        Some(Piece {
            color: Color::Red,
            kind: PieceKind::Pawn
        })
    );
    let mut black = fixture(Color::Black, &[("d1", 'K'), ("f9", 'k'), ("e0", 'p')]);
    assert_destinations(&black, "e0", &["d0", "f0"]);
    black.make_move(mv("e0f0")).unwrap();
    assert_eq!(
        black.piece_at(sq("f0")),
        Some(Piece {
            color: Color::Black,
            kind: PieceKind::Pawn
        })
    );
}

#[test]
fn facing_kings_can_be_parsed_but_cannot_remain_facing_or_capture_each_other() {
    let pos = Position::from_fen("4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1").unwrap();
    assert!(pos.is_in_check(Color::Red));
    assert!(pos.is_in_check(Color::Black));
    assert_move(&pos, "e0e1", false);
    assert_move(&pos, "e0e9", false);
    assert_move(&pos, "e0d0", true);
    assert_move(&pos, "e0f0", true);
}

#[test]
fn the_last_piece_between_kings_cannot_leave_the_file() {
    let pos = fixture(Color::Red, &[("e0", 'K'), ("e9", 'k'), ("e5", 'R')]);
    assert!(!pos.is_in_check(Color::Red));
    assert_move(&pos, "e5d5", false);
    assert_move(&pos, "e5f5", false);
    assert_move(&pos, "e5e6", true);
}

#[test]
fn pinned_pieces_cannot_expose_their_king_but_can_capture_the_attacker() {
    let pos = fixture(
        Color::Red,
        &[("e0", 'K'), ("d9", 'k'), ("e3", 'R'), ("e8", 'r')],
    );
    assert!(!pos.is_in_check(Color::Red));
    assert_move(&pos, "e3d3", false);
    assert_move(&pos, "e3e4", true);
    assert_move(&pos, "e3e8", true);
}

#[test]
fn checking_rook_can_be_blocked_but_unrelated_moves_do_not_evade_check() {
    let pos = fixture(
        Color::Red,
        &[("e0", 'K'), ("f9", 'k'), ("e5", 'r'), ("a2", 'R')],
    );
    assert!(pos.is_in_check(Color::Red));
    assert_move(&pos, "a2e2", true);
    assert_move(&pos, "a2a3", false);
    assert_move(&pos, "e0d0", true);
}

#[test]
fn cannon_check_counts_screens_and_horse_check_respects_the_leg() {
    for (screens, checked) in [
        (vec![], false),
        (vec![("e4", 'P')], true),
        (vec![("e4", 'P'), ("e6", 'p')], false),
    ] {
        let mut pieces = vec![("e0", 'K'), ("f9", 'k'), ("e8", 'c')];
        pieces.extend(screens);
        assert_eq!(
            fixture(Color::Red, &pieces).is_in_check(Color::Red),
            checked
        );
    }
    let clear = fixture(Color::Red, &[("e0", 'K'), ("d9", 'k'), ("f2", 'n')]);
    assert!(clear.is_in_check(Color::Red));
    let blocked = fixture(
        Color::Red,
        &[("e0", 'K'), ("d9", 'k'), ("f2", 'n'), ("f1", 'P')],
    );
    assert!(!blocked.is_in_check(Color::Red));
}

#[test]
fn a_king_cannot_step_into_rook_cannon_horse_or_pawn_attack() {
    for attackers in [
        vec![("d8", 'r')],
        vec![("d8", 'c'), ("d4", 'P')],
        vec![("c2", 'n')],
        vec![("c0", 'p')],
    ] {
        let mut pieces = vec![("e0", 'K'), ("f9", 'k')];
        pieces.extend(attackers);
        let pos = fixture(Color::Red, &pieces);
        assert!(!pos.is_in_check(Color::Red));
        assert_move(&pos, "e0d0", false);
    }
    for attacker in [("d1", 'p'), ("e2", 'p')] {
        let pos = fixture(Color::Red, &[("e1", 'K'), ("f9", 'k'), attacker]);
        assert!(pos.is_in_check(Color::Red));
    }
}

#[test]
fn no_piece_may_capture_the_opposing_king_even_in_a_loaded_check_position() {
    for (pieces, text) in [
        (vec![("f0", 'K'), ("e9", 'k'), ("e5", 'R')], "e5e9"),
        (
            vec![("f0", 'K'), ("e9", 'k'), ("e5", 'C'), ("e7", 'p')],
            "e5e9",
        ),
        (vec![("f0", 'K'), ("e9", 'k'), ("d7", 'N')], "d7e9"),
        (vec![("f0", 'K'), ("e9", 'k'), ("e8", 'P')], "e8e9"),
        (vec![("e0", 'K'), ("e1", 'k')], "e0e1"),
    ] {
        let mut pos = fixture(Color::Red, &pieces);
        let before = snapshot(&pos);
        assert_move(&pos, text, false);
        assert!(
            pos.make_move(mv(text)).is_err(),
            "accepted king capture {text}"
        );
        assert_eq!(snapshot(&pos), before);
    }
}

#[test]
fn checkmate_and_stalemate_are_both_losses_with_distinct_reasons() {
    for (fen, loser, winner, reason, checked) in [
        (
            "4k4/3PRR3/9/9/9/9/9/9/9/4K4 b - - 0 1",
            Color::Black,
            Color::Red,
            WinReason::Checkmate,
            true,
        ),
        (
            "4k4/3R1R3/9/9/4P4/9/9/9/9/4K4 b - - 0 1",
            Color::Black,
            Color::Red,
            WinReason::Stalemate,
            false,
        ),
        (
            "4k4/9/9/9/9/9/9/9/3prr3/4K4 w - - 0 1",
            Color::Red,
            Color::Black,
            WinReason::Checkmate,
            true,
        ),
        (
            "4k4/9/9/9/9/4p4/9/9/3r1r3/4K4 w - - 0 1",
            Color::Red,
            Color::Black,
            WinReason::Stalemate,
            false,
        ),
    ] {
        let pos = Position::from_fen(fen).unwrap();
        assert_eq!(pos.is_in_check(loser), checked, "{fen}");
        assert!(pos.legal_moves().is_empty(), "{fen}");
        assert_eq!(pos.outcome(), GameOutcome::Win { winner, reason }, "{fen}");
    }
}

#[test]
fn illegal_moves_are_rejected_without_mutating_any_observable_state() {
    let mut pos = Position::startpos();
    for movement in [
        Move { from: 90, to: 0 },
        Move { from: 0, to: 90 },
        Move { from: 255, to: 255 },
        mv("a0a0"),
        mv("a1a2"),
        mv("a9a8"),
        mv("a0b0"),
        mv("b0d1"),
    ] {
        let before = snapshot(&pos);
        assert!(!pos.is_legal_move(movement), "{movement:?}");
        assert!(pos.make_move(movement).is_err(), "{movement:?}");
        assert_eq!(snapshot(&pos), before);
    }
    let mut pinned = fixture(
        Color::Red,
        &[("e0", 'K'), ("d9", 'k'), ("e3", 'R'), ("e8", 'r')],
    );
    let before = snapshot(&pinned);
    assert!(pinned.make_move(mv("e3d3")).is_err());
    assert_eq!(snapshot(&pinned), before);
}

#[test]
fn generated_moves_are_unique_safe_and_each_undo_restores_the_initial_state() {
    let mut pos = Position::startpos();
    let before = snapshot(&pos);
    assert_eq!(pos.history_hashes(), &[pos.zobrist_hash()]);
    let moves = pos.legal_moves();
    let unique: std::collections::BTreeSet<_> = moves
        .iter()
        .map(|movement| (movement.from, movement.to))
        .collect();
    assert_eq!(moves.len(), unique.len());
    assert_eq!(snapshot(&pos), before);
    for movement in moves {
        let undo = pos.make_move(movement).unwrap();
        assert!(!pos.is_in_check(Color::Red));
        assert_eq!(pos.side_to_move(), Color::Black);
        assert_eq!(pos.history_hashes().last(), Some(&pos.zobrist_hash()));
        assert_eq!(
            pos.zobrist_hash(),
            Position::from_fen(&pos.to_fen()).unwrap().zobrist_hash()
        );
        pos.unmake_move(undo);
        assert_eq!(snapshot(&pos), before);
    }
}

#[test]
fn nested_undo_restores_captures_clocks_hash_and_complete_history() {
    let mut pos = Position::startpos();
    let mut stack = Vec::new();
    for text in [
        "h2e2", "h7e7", "b0c2", "b9c7", "a3a4", "a6a5", "a4a5", "a9a5",
    ] {
        let before = snapshot(&pos);
        let undo = pos
            .make_move(mv(text))
            .unwrap_or_else(|error| panic!("{text}: {error:?}"));
        assert_eq!(pos.history_hashes().last(), Some(&pos.zobrist_hash()));
        assert_eq!(
            pos.zobrist_hash(),
            Position::from_fen(&pos.to_fen()).unwrap().zobrist_hash(),
            "{text}"
        );
        stack.push((undo, before));
    }
    assert_eq!(pos.halfmove_clock(), 0);
    assert_eq!(pos.fullmove_number(), 5);
    while let Some((undo, before)) = stack.pop() {
        pos.unmake_move(undo);
        assert_eq!(snapshot(&pos), before);
    }
    assert_eq!(pos.to_fen(), INITIAL_FEN);
}

#[test]
fn hash_includes_side_to_move_but_excludes_move_counters() {
    let red = Position::startpos();
    let black = Position::from_fen(&INITIAL_FEN.replace(" w ", " b ")).unwrap();
    let later = Position::from_fen(&INITIAL_FEN.replace("0 1", "87 123")).unwrap();
    assert_ne!(red.zobrist_hash(), black.zobrist_hash());
    assert_eq!(red.zobrist_hash(), later.zobrist_hash());
}

#[test]
fn pawn_moves_increment_the_no_capture_clock_and_only_black_increments_fullmove() {
    let mut pos = Position::from_fen(&INITIAL_FEN.replace("0 1", "23 8")).unwrap();
    pos.make_move(mv("a3a4")).unwrap();
    assert_eq!(pos.halfmove_clock(), 24);
    assert_eq!(pos.fullmove_number(), 8);
    pos.make_move(mv("a6a5")).unwrap();
    assert_eq!(pos.halfmove_clock(), 25);
    assert_eq!(pos.fullmove_number(), 9);
    pos.make_move(mv("a4a5")).unwrap();
    assert_eq!(pos.halfmove_clock(), 0);
    assert_eq!(pos.fullmove_number(), 9);
    pos.make_move(mv("a9a5")).unwrap();
    assert_eq!(pos.halfmove_clock(), 0);
    assert_eq!(pos.fullmove_number(), 10);
}

#[test]
fn sixty_move_rule_triggers_at_120_halfmoves_including_a_quiet_pawn_move() {
    let mut pos = Position::from_fen("3k5/9/9/9/9/9/P8/9/9/4K4 w - - 119 40").unwrap();
    let before = snapshot(&pos);
    assert_eq!(pos.outcome(), GameOutcome::Ongoing);
    let undo = pos.make_move(mv("a3a4")).unwrap();
    assert_eq!(pos.halfmove_clock(), 120);
    assert_eq!(pos.outcome(), GameOutcome::Draw(DrawReason::SixtyMoveRule));
    pos.unmake_move(undo);
    assert_eq!(snapshot(&pos), before);
    assert_eq!(pos.outcome(), GameOutcome::Ongoing);
    for clock in [120, 121] {
        let fen = format!("3k5/9/9/9/9/9/P8/9/9/4K4 w - - {clock} 40");
        assert_eq!(
            Position::from_fen(&fen).unwrap().outcome(),
            GameOutcome::Draw(DrawReason::SixtyMoveRule)
        );
    }
}

#[test]
fn a_capture_on_halfmove_119_resets_the_clock_and_prevents_the_draw() {
    let mut pos = Position::from_fen("3k5/9/9/9/9/9/p8/R8/9/4K4 w - - 119 40").unwrap();
    let before = snapshot(&pos);
    let undo = pos.make_move(mv("a2a3")).unwrap();
    assert_eq!(pos.halfmove_clock(), 0);
    assert_eq!(pos.outcome(), GameOutcome::Ongoing);
    pos.unmake_move(undo);
    assert_eq!(snapshot(&pos), before);
}

#[test]
fn the_third_occurrence_draws_but_the_second_does_not_and_undo_removes_it() {
    // Neither rook attacks a king anywhere in this legal four-ply cycle.
    let fen = "5k3/8r/9/9/9/9/9/9/R8/3K5 w - - 0 1";
    let mut pos = Position::from_fen(fen).unwrap();
    let original_hash = pos.zobrist_hash();
    let cycle = ["a1a2", "i8i7", "a2a1", "i7i8"];
    for text in cycle {
        pos.make_move(mv(text)).unwrap();
        assert_eq!(pos.outcome(), GameOutcome::Ongoing);
    }
    assert_eq!(pos.zobrist_hash(), original_hash);
    assert_eq!(
        pos.history_hashes()
            .iter()
            .filter(|&&hash| hash == original_hash)
            .count(),
        2
    );
    for text in &cycle[..3] {
        pos.make_move(mv(text)).unwrap();
        assert_eq!(pos.outcome(), GameOutcome::Ongoing);
    }
    let before = snapshot(&pos);
    let undo = pos.make_move(mv(cycle[3])).unwrap();
    assert_eq!(pos.zobrist_hash(), original_hash);
    assert_eq!(
        pos.outcome(),
        GameOutcome::Draw(DrawReason::ThreefoldRepetition)
    );
    pos.unmake_move(undo);
    assert_eq!(snapshot(&pos), before);
    assert_eq!(pos.outcome(), GameOutcome::Ongoing);
    pos.make_move(mv(cycle[3])).unwrap();
    assert_eq!(
        pos.outcome(),
        GameOutcome::Draw(DrawReason::ThreefoldRepetition)
    );
}

#[test]
fn unilateral_perpetual_check_loses_for_either_color_using_legal_cycles() {
    for (fen, checker, defender, cycle) in [
        (
            "5k3/4R4/9/9/9/9/9/9/9/3K5 w - - 0 1",
            Color::Red,
            Color::Black,
            ["e8f8", "f9e9", "f8e8", "e9f9"],
        ),
        (
            "3k5/9/9/9/9/9/9/9/4r4/5K3 b - - 0 1",
            Color::Black,
            Color::Red,
            ["e1f1", "f0e0", "f1e1", "e0f0"],
        ),
        // Also start with the defending side in check: the initial FEN is an
        // occurrence, but is not an extra move by the checking side.
        (
            "5k3/5R3/9/9/9/9/9/9/9/3K5 b - - 0 1",
            Color::Red,
            Color::Black,
            ["f9e9", "f8e8", "e9f9", "e8f8"],
        ),
        (
            "3k5/9/9/9/9/9/9/9/5r3/5K3 w - - 0 1",
            Color::Black,
            Color::Red,
            ["f0e0", "f1e1", "e0f0", "e1f1"],
        ),
    ] {
        let mut pos = Position::from_fen(fen).unwrap();
        let initial_hash = pos.zobrist_hash();
        for ply in 0..8 {
            let mover = pos.side_to_move();
            let before = snapshot(&pos);
            let movement = mv(cycle[ply % 4]);
            assert!(pos.is_legal_move(movement), "cycle ply {ply}: {fen}");
            let undo = pos.make_move(movement).unwrap();
            assert!(!pos.is_in_check(mover));
            assert_eq!(pos.is_in_check(defender), mover == checker);
            if ply < 7 {
                assert_eq!(pos.outcome(), GameOutcome::Ongoing);
            } else {
                assert_eq!(pos.zobrist_hash(), initial_hash);
                let expected = GameOutcome::Win {
                    winner: defender,
                    reason: WinReason::PerpetualCheck,
                };
                assert_eq!(pos.outcome(), expected);
                pos.unmake_move(undo);
                assert_eq!(snapshot(&pos), before);
                assert_eq!(pos.outcome(), GameOutcome::Ongoing);
                pos.make_move(movement).unwrap();
                assert_eq!(pos.outcome(), expected);
            }
        }
    }
}

#[test]
fn a_check_and_a_quiet_move_in_each_cycle_is_repetition_not_perpetual_check() {
    let mut pos = Position::from_fen("5k3/6R2/9/9/9/9/9/9/9/3K5 w - - 0 1").unwrap();
    let cycle = ["g8f8", "f9e9", "f8g8", "e9f9"];
    for ply in 0..8 {
        let mover = pos.side_to_move();
        pos.make_move(mv(cycle[ply % 4])).unwrap();
        assert!(!pos.is_in_check(mover));
        if ply % 4 == 0 {
            assert!(pos.is_in_check(Color::Black));
        } else if ply % 4 == 2 {
            assert!(!pos.is_in_check(Color::Black));
        }
        if ply < 7 {
            assert_eq!(pos.outcome(), GameOutcome::Ongoing);
        }
    }
    assert_eq!(
        pos.outcome(),
        GameOutcome::Draw(DrawReason::ThreefoldRepetition)
    );
}

#[test]
fn quiet_moves_before_the_repeated_cycle_do_not_excuse_perpetual_check() {
    let mut pos = Position::from_fen("r4k3/9/4R4/9/9/9/9/9/9/3K5 w - - 0 1").unwrap();
    for text in ["e7e8", "a9a8"] {
        pos.make_move(mv(text)).unwrap();
        assert!(!pos.is_in_check(Color::Red));
        assert!(!pos.is_in_check(Color::Black));
    }
    for _ in 0..2 {
        for text in ["e8f8", "f9e9", "f8e8", "e9f9"] {
            pos.make_move(mv(text)).unwrap();
        }
    }
    assert_eq!(
        pos.outcome(),
        GameOutcome::Win {
            winner: Color::Black,
            reason: WinReason::PerpetualCheck
        }
    );
}
