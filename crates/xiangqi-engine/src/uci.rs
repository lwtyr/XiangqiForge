//! UCI replies from Pikafish and Fairy-Stockfish.

use crate::protocol::{parse_engine_line, ParsedLine, ProtocolKind};

pub fn parse_line(line: &str) -> ParsedLine {
    parse_engine_line(ProtocolKind::Uci, line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{EngineOptionKind, EngineOptionMeta, Score, ScoreBound, SearchInfo};

    #[test]
    fn handshake_and_identity() {
        assert_eq!(
            parse_line("id name Pikafish 2026"),
            ParsedLine::IdName("Pikafish 2026".into())
        );
        assert_eq!(
            parse_line("id author The Pikafish developers"),
            ParsedLine::IdAuthor("The Pikafish developers".into())
        );
        assert_eq!(
            parse_line("uciok\r\n"),
            ParsedLine::HandshakeOk(ProtocolKind::Uci)
        );
        assert_eq!(parse_line("readyok"), ParsedLine::ReadyOk);
        assert_eq!(parse_line("ucciok"), ParsedLine::Unknown);
    }

    #[test]
    fn options_preserve_multiword_names_and_values() {
        assert_eq!(parse_line("option name Style Profile type combo default Very Aggressive var Very Aggressive var Quite Solid"), ParsedLine::Option(EngineOptionMeta {
            name: "Style Profile".into(),
            kind: EngineOptionKind::Combo { default: "Very Aggressive".into(), vars: vec!["Very Aggressive".into(), "Quite Solid".into()] },
        }));
        assert_eq!(
            parse_line("option name Eval File type string default C:\\Program Files\\weights.nnue"),
            ParsedLine::Option(EngineOptionMeta {
                name: "Eval File".into(),
                kind: EngineOptionKind::String {
                    default: "C:\\Program Files\\weights.nnue".into()
                },
            })
        );
        assert_eq!(
            parse_line("option name Notes type string default <empty>"),
            ParsedLine::Option(EngineOptionMeta {
                name: "Notes".into(),
                kind: EngineOptionKind::String {
                    default: String::new()
                },
            })
        );
        assert_eq!(
            parse_line("option name Clear Hash type button"),
            ParsedLine::Option(EngineOptionMeta {
                name: "Clear Hash".into(),
                kind: EngineOptionKind::Button,
            })
        );
    }

    #[test]
    fn check_and_signed_spin_options() {
        assert_eq!(
            parse_line("option name Ponder type check default false"),
            ParsedLine::Option(EngineOptionMeta {
                name: "Ponder".into(),
                kind: EngineOptionKind::Check { default: false },
            })
        );
        assert_eq!(
            parse_line("option name Contempt type spin min -100 max 100 default -12"),
            ParsedLine::Option(EngineOptionMeta {
                name: "Contempt".into(),
                kind: EngineOptionKind::Spin {
                    default: -12,
                    min: -100,
                    max: 100
                },
            })
        );
        for line in [
            "option name type spin default 1 min 0 max 2",
            "option name Threads type spin default bad min 1 max 128",
            "option name Threads type spin default 10 min 20 max 1",
            "option name Threads type spin default 100 min 1 max 32",
            "option name Ponder type check default maybe",
            "option Hash type spin default 1",
        ] {
            assert_eq!(parse_line(line), ParsedLine::Unknown, "{line}");
        }
    }

    #[test]
    fn info_accepts_reordered_fields_bounds_and_valid_pv_tokens() {
        let ParsedLine::Info(info) = parse_line("info pv h2e2 bad a0a1 j0a0 a0a10 车二平五 score cp -45 lowerbound nodes 123 time 14 multipv 2 depth 18 nps 8000 seldepth 24 hashfull 42") else {
            panic!("expected info");
        };
        assert_eq!(
            info,
            SearchInfo {
                depth: Some(18),
                seldepth: Some(24),
                multipv: 2,
                score: Some(Score::Cp(-45)),
                bound: ScoreBound::Lower,
                nodes: Some(123),
                nps: Some(8000),
                time_ms: Some(14),
                hashfull: Some(42),
                pv: vec!["h2e2".into(), "a0a1".into()],
            }
        );
        let ParsedLine::Info(info) = parse_line("info upperbound score mate -3 depth 7") else {
            panic!("expected info")
        };
        assert_eq!(info.score, Some(Score::Mate(-3)));
        assert_eq!(info.bound, ScoreBound::Upper);
    }

    #[test]
    fn missing_and_malformed_info_fields_do_not_fabricate_a_score() {
        assert_eq!(
            parse_line("info string NNUE score cp 500 depth 99"),
            ParsedLine::Info(SearchInfo::default())
        );
        assert_eq!(
            parse_line("info score 123 upperbound"),
            ParsedLine::Info(SearchInfo::default())
        );
        let ParsedLine::Info(info) = parse_line("info depth invalid seldepth 12 score cp invalid nodes 18446744073709551616 time 0 multipv 0 string score mate 2") else { panic!("expected info") };
        assert_eq!(info.depth, None);
        assert_eq!(info.seldepth, Some(12));
        assert_eq!(info.score, None);
        assert_eq!(info.nodes, None);
        assert_eq!(info.time_ms, Some(0));
        assert_eq!(info.multipv, 1);
        assert_eq!(
            parse_line("info depth 5 string depth 999 score cp 42"),
            ParsedLine::Info(SearchInfo {
                depth: Some(5),
                ..SearchInfo::default()
            })
        );
    }

    #[test]
    fn bestmove_only_finishes_on_valid_complete_responses() {
        assert_eq!(
            parse_line("bestmove h2e2 ponder h7e7"),
            ParsedLine::BestMove {
                best: Some("h2e2".into()),
                ponder: Some("h7e7".into())
            }
        );
        for none in ["(none)", "0000"] {
            assert_eq!(
                parse_line(&format!("bestmove {none}")),
                ParsedLine::BestMove {
                    best: None,
                    ponder: None
                }
            );
        }
        for line in [
            "bestmove",
            "bestmove potato",
            "bestmove a0j0",
            "bestmove a0a10",
            "bestmove h2e2 ponder",
            "bestmove h2e2 ponder bad",
            "bestmove h2e2 junk",
            "bestmove 0000 ponder h7e7",
            "bestmove h2e2\nreadyok",
            "bestmove h2e2\0",
        ] {
            assert_eq!(parse_line(line), ParsedLine::Unknown, "{line:?}");
        }
    }
}
