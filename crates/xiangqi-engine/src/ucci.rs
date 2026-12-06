//! UCCI replies, following the ElephantEye UCCI specification.
//! <https://www.xqbase.com/protocol/cchess_ucci.htm>

use crate::protocol::{parse_engine_line, ParsedLine, ProtocolKind};

pub fn parse_line(line: &str) -> ParsedLine {
    parse_engine_line(ProtocolKind::Ucci, line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{EngineOptionKind, EngineOptionMeta, Score, ScoreBound, SearchInfo};

    #[test]
    fn handshake_readiness_and_shutdown() {
        assert_eq!(
            parse_line("id name ElephantEye"),
            ParsedLine::IdName("ElephantEye".into())
        );
        assert_eq!(
            parse_line("id author Huang Chen"),
            ParsedLine::IdAuthor("Huang Chen".into())
        );
        assert_eq!(
            parse_line("ucciok"),
            ParsedLine::HandshakeOk(ProtocolKind::Ucci)
        );
        assert_eq!(parse_line("readyok"), ParsedLine::ReadyOk);
        assert_eq!(parse_line("bye"), ParsedLine::Bye);
        assert_eq!(parse_line("uciok"), ParsedLine::Unknown);
    }

    #[test]
    fn official_option_syntax_and_optional_defaults() {
        let options = [
            (
                "option hashsize type spin min 1 max 2048 default 64",
                "hashsize",
                EngineOptionKind::Spin {
                    default: 64,
                    min: 1,
                    max: 2048,
                },
            ),
            (
                "option ponder type check default true",
                "ponder",
                EngineOptionKind::Check { default: true },
            ),
            (
                "option usemillisec type check default 1",
                "usemillisec",
                EngineOptionKind::Check { default: true },
            ),
            (
                "option bookfiles type string default C:\\Program Files\\book.dat",
                "bookfiles",
                EngineOptionKind::String {
                    default: "C:\\Program Files\\book.dat".into(),
                },
            ),
            (
                "option newgame type button",
                "newgame",
                EngineOptionKind::Button,
            ),
            (
                "option randomness type combo var none var small var very large default small",
                "randomness",
                EngineOptionKind::Combo {
                    default: "small".into(),
                    vars: vec!["none".into(), "small".into(), "very large".into()],
                },
            ),
            (
                "option hashsize type spin min 1 max 1024",
                "hashsize",
                EngineOptionKind::Spin {
                    default: 1,
                    min: 1,
                    max: 1024,
                },
            ),
            (
                "option bookfiles type string",
                "bookfiles",
                EngineOptionKind::String {
                    default: String::new(),
                },
            ),
        ];
        for (line, name, kind) in options {
            assert_eq!(
                parse_line(line),
                ParsedLine::Option(EngineOptionMeta {
                    name: name.into(),
                    kind
                })
            );
        }
    }

    #[test]
    fn integer_scores_and_uci_score_extensions() {
        assert_eq!(
            parse_line("info depth 12 score -32 pv h2e2 h7e7"),
            ParsedLine::Info(SearchInfo {
                depth: Some(12),
                score: Some(Score::Cp(-32)),
                pv: vec!["h2e2".into(), "h7e7".into()],
                ..SearchInfo::default()
            })
        );
        assert_eq!(
            parse_line("info time 120 nodes 123456"),
            ParsedLine::Info(SearchInfo {
                time_ms: Some(120),
                nodes: Some(123456),
                ..SearchInfo::default()
            })
        );
        assert_eq!(
            parse_line("info score mate -4 upperbound"),
            ParsedLine::Info(SearchInfo {
                score: Some(Score::Mate(-4)),
                bound: ScoreBound::Upper,
                ..SearchInfo::default()
            })
        );
        assert_eq!(
            parse_line("info score cp 15 lowerbound"),
            ParsedLine::Info(SearchInfo {
                score: Some(Score::Cp(15)),
                bound: ScoreBound::Lower,
                ..SearchInfo::default()
            })
        );
        assert_eq!(
            parse_line("info message score 999 depth 99"),
            ParsedLine::Info(SearchInfo::default())
        );
    }

    #[test]
    fn no_best_move_and_result_suffixes() {
        assert_eq!(
            parse_line("nobestmove"),
            ParsedLine::BestMove {
                best: None,
                ponder: None
            }
        );
        for line in ["bestmove (none)", "bestmove 0000"] {
            assert_eq!(
                parse_line(line),
                ParsedLine::BestMove {
                    best: None,
                    ponder: None
                }
            );
        }
        for line in ["bestmove h2e2 draw", "bestmove h2e2 resign"] {
            assert_eq!(
                parse_line(line),
                ParsedLine::BestMove {
                    best: Some("h2e2".into()),
                    ponder: None
                }
            );
        }
        assert_eq!(
            parse_line("bestmove h2e2 ponder h7e7 draw"),
            ParsedLine::BestMove {
                best: Some("h2e2".into()),
                ponder: Some("h7e7".into())
            }
        );
        for line in [
            "bestmove resign",
            "nobestmove garbage",
            "bestmove invalid",
            "bestmove h2e2 ponder bad",
            "bye unexpected",
        ] {
            assert_eq!(parse_line(line), ParsedLine::Unknown);
        }
    }
}
