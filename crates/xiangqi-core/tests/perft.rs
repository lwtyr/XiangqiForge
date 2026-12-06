//! Published Perft reference positions, checked on 2026-12-06.
//!
//! Standard initial position, depths 1..5:
//! https://www.chessprogramming.org/Chinese_Chess_Perft_Results#initial-position
//! The table credits Patrice Duhamel and Nguyen Pham. It is a public reference
//! compilation, not a claim that every value is an official Pikafish result.
//!
//! Fairy-Stockfish's own regression test independently confirms startpos depth 4
//! and supplies the two noninitial depth-4 positions below. Immutable source:
//! https://github.com/fairy-stockfish/Fairy-Stockfish/blob/4779441312a5ddfbee5e340ce46a6b95d23cd421/tests/perft.sh#L188-L190
//!
//! Depth 5 is deliberately excluded from routine debug runs. Execute with:
//! cargo test -p xiangqi-core --release --test perft startpos_depth_5 -- --ignored --exact
//!
//! Expected counts are fixed external references. These tests do not implement
//! a second local move generator or use this core to manufacture an oracle.

use xiangqi_core::{Position, STARTPOS_FEN};

const INITIAL_COUNTS: [u64; 6] = [1, 44, 1_920, 79_666, 3_290_240, 133_312_995];

fn assert_perft_preserves_position(fen: &str, depth: u32, expected: u64) {
    let mut pos = Position::from_fen(fen).unwrap();
    let before_fen = pos.to_fen();
    let before_hash = pos.zobrist_hash();
    let before_history = pos.history_hashes().to_vec();
    assert_eq!(pos.perft(depth), expected, "depth {depth}, FEN {fen}");
    assert_eq!(pos.to_fen(), before_fen, "Perft changed the position");
    assert_eq!(pos.zobrist_hash(), before_hash, "Perft changed the hash");
    assert_eq!(
        pos.history_hashes(),
        before_history,
        "Perft changed history"
    );
}

#[test]
fn depth_zero_counts_the_root() {
    assert_perft_preserves_position(STARTPOS_FEN, 0, INITIAL_COUNTS[0]);
}

#[test]
fn startpos_depth_1() {
    assert_perft_preserves_position(STARTPOS_FEN, 1, INITIAL_COUNTS[1]);
}

#[test]
fn startpos_depth_2() {
    assert_perft_preserves_position(STARTPOS_FEN, 2, INITIAL_COUNTS[2]);
}

#[test]
fn startpos_depth_3() {
    assert_perft_preserves_position(STARTPOS_FEN, 3, INITIAL_COUNTS[3]);
}

#[test]
fn startpos_depth_4() {
    assert_perft_preserves_position(STARTPOS_FEN, 4, INITIAL_COUNTS[4]);
}

#[test]
#[ignore = "133,312,995 nodes; run cargo test -p xiangqi-core --release --test perft startpos_depth_5 -- --ignored --exact"]
fn startpos_depth_5() {
    assert_perft_preserves_position(STARTPOS_FEN, 5, INITIAL_COUNTS[5]);
}

#[test]
fn fairy_stockfish_tactical_middlegame_depth_4() {
    assert_perft_preserves_position(
        "1rbaka2R/5r3/6n2/2p1p1p2/4P1bP1/PpC3Bc1/1nPR2P2/2N2AN2/1c2K1p2/2BAC4 w - - 0 1",
        4,
        4_485_547,
    );
}

#[test]
fn fairy_stockfish_tactical_endgame_depth_4() {
    assert_perft_preserves_position("4kcP1N/8n/3rb4/9/9/9/9/3p1A3/4K4/5CB2 w - - 0 1", 4, 92_741);
}
