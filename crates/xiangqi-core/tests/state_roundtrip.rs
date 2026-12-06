use xiangqi_core::{GameOutcome, Position};

#[test]
fn legal_play_preserves_fen_hash_notation_and_reversible_history() {
    for mut seed in [1_u64, 0x1234_5678, 0xfedc_ba98] {
        let mut position = Position::startpos();
        let mut snapshots = Vec::new();
        for _ in 0..100 {
            if position.outcome() != GameOutcome::Ongoing {
                break;
            }
            let moves = position.legal_moves();
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let mv = moves[(seed % moves.len() as u64) as usize];
            let notation = position.move_to_chinese(mv).unwrap();
            assert_eq!(position.move_from_chinese(&notation).unwrap(), mv);

            let before = position.clone();
            let moving_side = position.side_to_move();
            let undo = position.make_move(mv).unwrap();
            assert!(!position.is_in_check(moving_side));
            assert_eq!(position.side_to_move(), moving_side.opposite());
            assert_eq!(
                position.history_hashes().len(),
                before.history_hashes().len() + 1
            );
            assert_eq!(
                position.history_hashes().last(),
                Some(&position.zobrist_hash())
            );
            let restored = Position::from_fen(&position.to_fen()).unwrap();
            assert_eq!(restored.squares(), position.squares());
            assert_eq!(restored.zobrist_hash(), position.zobrist_hash());
            assert_eq!(restored.halfmove_clock(), position.halfmove_clock());
            assert_eq!(restored.fullmove_number(), position.fullmove_number());
            snapshots.push((before, undo));
        }
        while let Some((expected, undo)) = snapshots.pop() {
            position.unmake_move(undo);
            assert_eq!(position, expected);
        }
        assert_eq!(position, Position::startpos());
    }
}

#[test]
fn perft_divide_restores_the_whole_position() {
    let mut position = Position::startpos();
    for mv in ["h2e2", "h7e7", "h0g2"] {
        position.make_move(mv.parse().unwrap()).unwrap();
    }
    let before = position.clone();
    let divided = position.perft_divide(2);
    assert_eq!(position, before);
    assert_eq!(divided.len(), position.legal_moves().len());
    assert_eq!(
        divided.iter().map(|(_, nodes)| nodes).sum::<u64>(),
        position.perft(2)
    );
    assert_eq!(position, before);
    assert!(position.perft_divide(0).is_empty());
    assert_eq!(position.perft(0), 1);
}
