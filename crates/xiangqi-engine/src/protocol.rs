//! Shared engine messages and pure UCI/UCCI command codecs.
//!
//! UCCI wire syntax follows <https://www.xqbase.com/protocol/cchess_ucci.htm>.
//! Search limits are always expressed in milliseconds. UCCI uses seconds on the
//! wire unless `usemillisec` was enabled during the engine's startup handshake.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtocolKind {
    Uci,
    Ucci,
    AutoDetect,
}

/// The UCCI time unit established at startup; UCI always uses milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UcciTimeUnit {
    #[default]
    Seconds,
    Milliseconds,
}

impl UcciTimeUnit {
    fn encode(self, milliseconds: u64) -> u64 {
        match self {
            // Round positive budgets and increments up to whole seconds. Zero
            // increments stay zero, and division before addition avoids overflow.
            Self::Seconds => milliseconds / 1000 + u64::from(!milliseconds.is_multiple_of(1000)),
            Self::Milliseconds => milliseconds,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineState {
    Starting,
    Handshaking,
    Ready,
    Searching,
    Stopping,
    Stopped,
    Crashed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogDir {
    Sent,
    Received,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Score {
    Cp(i32),
    Mate(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScoreBound {
    #[default]
    Exact,
    Lower,
    Upper,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineOptionKind {
    Check { default: bool },
    Spin { default: i64, min: i64, max: i64 },
    Combo { default: String, vars: Vec<String> },
    String { default: String },
    Button,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOptionMeta {
    pub name: String,
    pub kind: EngineOptionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchInfo {
    pub depth: Option<u32>,
    pub seldepth: Option<u32>,
    pub multipv: u32,
    pub score: Option<Score>,
    pub bound: ScoreBound,
    pub nodes: Option<u64>,
    pub nps: Option<u64>,
    pub time_ms: Option<u64>,
    pub hashfull: Option<u32>,
    pub pv: Vec<String>,
}

impl Default for SearchInfo {
    fn default() -> Self {
        Self {
            depth: None,
            seldepth: None,
            multipv: 1,
            score: None,
            bound: ScoreBound::Exact,
            nodes: None,
            nps: None,
            time_ms: None,
            hashfull: None,
            pv: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchLimits {
    Infinite,
    Depth(u32),
    MoveTimeMs(u64),
    Clock {
        wtime_ms: u64,
        btime_ms: u64,
        winc_ms: u64,
        binc_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    pub fen: String,
    pub moves: Vec<String>,
    pub limits: SearchLimits,
    pub ban_moves: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineCommand {
    SetOption { name: String, value: String },
    NewGame,
    StartSearch(SearchRequest),
    Stop,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    StateChanged(EngineState),
    Ready {
        protocol: ProtocolKind,
        name: String,
        author: String,
        options: Vec<EngineOptionMeta>,
    },
    SearchInfo {
        generation: u64,
        info: SearchInfo,
    },
    BestMove {
        generation: u64,
        best: Option<String>,
        ponder: Option<String>,
    },
    RawLog {
        direction: LogDir,
        line: String,
    },
    Error(String),
    Terminated(Option<i32>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedLine {
    IdName(String),
    IdAuthor(String),
    Option(EngineOptionMeta),
    HandshakeOk(ProtocolKind),
    ReadyOk,
    Info(SearchInfo),
    BestMove {
        best: Option<String>,
        ponder: Option<String>,
    },
    Bye,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError(String);

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProtocolError {}

pub fn parse_line(protocol: ProtocolKind, line: &str) -> ParsedLine {
    match protocol {
        ProtocolKind::Uci => crate::uci::parse_line(line),
        ProtocolKind::Ucci => crate::ucci::parse_line(line),
        ProtocolKind::AutoDetect => parse_engine_line(protocol, line),
    }
}

fn resolved(protocol: ProtocolKind) -> Result<(), ProtocolError> {
    if protocol == ProtocolKind::AutoDetect {
        Err(ProtocolError(
            "AutoDetect must be resolved before encoding commands".into(),
        ))
    } else {
        Ok(())
    }
}

fn validate_text(value: &str) -> Result<(), ProtocolError> {
    if value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
        Err(ProtocolError(
            "protocol input must not contain CR, LF, or NUL".into(),
        ))
    } else {
        Ok(())
    }
}

pub fn setoption_command(
    protocol: ProtocolKind,
    name: &str,
    value: &str,
) -> Result<String, ProtocolError> {
    resolved(protocol)?;
    validate_text(name)?;
    validate_text(value)?;
    let name = name.trim();
    if name.is_empty() {
        return Err(ProtocolError("option name must not be empty".into()));
    }
    match protocol {
        ProtocolKind::Uci => Ok(if value.is_empty() {
            format!("setoption name {name}")
        } else {
            format!("setoption name {name} value {value}")
        }),
        ProtocolKind::Ucci => Ok(if value.is_empty() {
            format!("setoption {name}")
        } else {
            format!("setoption {name} {value}")
        }),
        ProtocolKind::AutoDetect => unreachable!("resolved above"),
    }
}

/// A detected protocol is required, just as for the other command encoders.
pub fn new_game_commands(protocol: ProtocolKind) -> Result<Vec<String>, ProtocolError> {
    resolved(protocol)?;
    Ok(vec![match protocol {
        ProtocolKind::Uci => "ucinewgame".into(),
        ProtocolKind::Ucci => "setoption newgame".into(),
        ProtocolKind::AutoDetect => unreachable!("resolved above"),
    }])
}

/// Encodes millisecond search limits using the protocol's default wire units:
/// milliseconds for UCI and seconds for UCCI. UCCI rounds every positive time
/// value up to a whole second (1..=1000 ms becomes 1 s); zero increments stay zero.
/// Use `search_commands_with_ucci_time_unit` after enabling UCCI milliseconds.
pub fn search_commands(
    protocol: ProtocolKind,
    request: &SearchRequest,
) -> Result<Vec<String>, ProtocolError> {
    search_commands_with_ucci_time_unit(protocol, request, UcciTimeUnit::Seconds)
}

/// Encodes millisecond search limits with an explicitly negotiated UCCI unit.
/// This pure codec does not send `setoption` or negotiate units: the caller must
/// use the unit established by its handshake and keep it fixed for the session.
/// The UCCI unit does not affect UCI commands.
pub fn search_commands_with_ucci_time_unit(
    protocol: ProtocolKind,
    request: &SearchRequest,
    ucci_time_unit: UcciTimeUnit,
) -> Result<Vec<String>, ProtocolError> {
    resolved(protocol)?;
    validate_text(&request.fen)?;
    let mut fields: Vec<_> = request.fen.split_ascii_whitespace().collect();
    if fields.len() != 6 {
        return Err(ProtocolError("FEN must contain exactly six fields".into()));
    }
    let mut red_to_move = match fields[1] {
        "w" | "r" => true,
        "b" => false,
        _ => return Err(ProtocolError("FEN side to move must be w, r, or b".into())),
    };
    // Accept legacy red-side FENs, but send the interoperable spelling.
    if fields[1] == "r" {
        fields[1] = "w";
    }
    for mv in request.moves.iter().chain(&request.ban_moves) {
        validate_text(mv)?;
        if !is_iccs_move(mv) {
            return Err(ProtocolError(format!("invalid ICCS move: {mv}")));
        }
    }
    if request.moves.len() % 2 == 1 {
        red_to_move = !red_to_move;
    }
    if protocol == ProtocolKind::Uci && !request.ban_moves.is_empty() {
        return Err(ProtocolError("UCI does not support banmoves".into()));
    }
    let go = match request.limits {
        SearchLimits::Infinite => "go infinite".into(),
        SearchLimits::Depth(0) => {
            return Err(ProtocolError("search depth must be positive".into()))
        }
        SearchLimits::Depth(depth) => format!("go depth {depth}"),
        SearchLimits::MoveTimeMs(0) => {
            return Err(ProtocolError("move time must be positive".into()))
        }
        SearchLimits::MoveTimeMs(ms) if protocol == ProtocolKind::Uci => {
            format!("go movetime {ms}")
        }
        // UCCI has no movetime command. A one-move clock budget is its equivalent.
        SearchLimits::MoveTimeMs(ms) => {
            format!("go time {} movestogo 1", ucci_time_unit.encode(ms))
        }
        SearchLimits::Clock {
            wtime_ms,
            btime_ms,
            winc_ms,
            binc_ms,
        } => {
            if wtime_ms == 0 || btime_ms == 0 {
                return Err(ProtocolError("both clock times must be positive".into()));
            }
            if protocol == ProtocolKind::Uci {
                format!("go wtime {wtime_ms} btime {btime_ms} winc {winc_ms} binc {binc_ms}")
            } else {
                let (time, increment, opptime, oppincrement) = if red_to_move {
                    (wtime_ms, winc_ms, btime_ms, binc_ms)
                } else {
                    (btime_ms, binc_ms, wtime_ms, winc_ms)
                };
                let [time, increment, opptime, oppincrement] =
                    [time, increment, opptime, oppincrement].map(|ms| ucci_time_unit.encode(ms));
                format!("go time {time} increment {increment} opptime {opptime} oppincrement {oppincrement}")
            }
        }
    };
    let mut position = format!("position fen {}", fields.join(" "));
    if !request.moves.is_empty() {
        position.push_str(" moves ");
        position.push_str(&request.moves.join(" "));
    }
    let mut commands = vec![position];
    if !request.ban_moves.is_empty() {
        commands.push(format!("banmoves {}", request.ban_moves.join(" ")));
    }
    commands.push(go);
    Ok(commands)
}

pub(crate) fn is_iccs_move(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 4
        && matches!(bytes[0], b'a'..=b'i')
        && bytes[1].is_ascii_digit()
        && matches!(bytes[2], b'a'..=b'i')
        && bytes[3].is_ascii_digit()
}

pub(crate) fn parse_engine_line(protocol: ProtocolKind, line: &str) -> ParsedLine {
    // Accept one transport line terminator, but never merge multiple wire lines.
    let line = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .or_else(|| line.strip_suffix('\r'))
        .unwrap_or(line);
    if validate_text(line).is_err() {
        return ParsedLine::Unknown;
    }
    let tokens: Vec<_> = line.split_ascii_whitespace().collect();
    match tokens.as_slice() {
        ["id", "name", rest @ ..] if !rest.is_empty() => ParsedLine::IdName(rest.join(" ")),
        ["id", "author", rest @ ..] if !rest.is_empty() => ParsedLine::IdAuthor(rest.join(" ")),
        ["uciok"] if protocol != ProtocolKind::Ucci => ParsedLine::HandshakeOk(ProtocolKind::Uci),
        ["ucciok"] if protocol != ProtocolKind::Uci => ParsedLine::HandshakeOk(ProtocolKind::Ucci),
        ["readyok"] => ParsedLine::ReadyOk,
        ["bye"] if protocol != ProtocolKind::Uci => ParsedLine::Bye,
        ["nobestmove"] if protocol != ProtocolKind::Uci => ParsedLine::BestMove {
            best: None,
            ponder: None,
        },
        ["bestmove", rest @ ..] => parse_bestmove(protocol, rest),
        ["option", ..] => parse_option(protocol, &tokens)
            .map(ParsedLine::Option)
            .unwrap_or(ParsedLine::Unknown),
        ["info", rest @ ..] => ParsedLine::Info(parse_info(protocol, rest)),
        _ => ParsedLine::Unknown,
    }
}

fn parse_bestmove(protocol: ProtocolKind, tokens: &[&str]) -> ParsedLine {
    let Some((&first, mut rest)) = tokens.split_first() else {
        return ParsedLine::Unknown;
    };
    let best = if matches!(first, "(none)" | "0000") {
        None
    } else if is_iccs_move(first) {
        Some(first.to_owned())
    } else {
        return ParsedLine::Unknown;
    };
    let mut ponder = None;
    if let ["ponder", mv, tail @ ..] = rest {
        if !is_iccs_move(mv) || best.is_none() {
            return ParsedLine::Unknown;
        }
        ponder = Some((*mv).to_owned());
        rest = tail;
    }
    // UCCI may append a draw offer or resignation to a valid result.
    if !(rest.is_empty() || protocol != ProtocolKind::Uci && matches!(rest, ["draw"] | ["resign"]))
    {
        return ParsedLine::Unknown;
    }
    ParsedLine::BestMove { best, ponder }
}

fn parse_option(protocol: ProtocolKind, tokens: &[&str]) -> Option<EngineOptionMeta> {
    let start = if tokens.get(1) == Some(&"name") {
        2
    } else if protocol == ProtocolKind::Uci {
        return None;
    } else {
        1
    };
    let type_index = (start..tokens.len().saturating_sub(1)).find(|&i| {
        tokens[i] == "type"
            && matches!(
                tokens[i + 1],
                "check" | "spin" | "combo" | "string" | "button"
            )
    })?;
    if type_index == start {
        return None;
    }
    let name = tokens[start..type_index].join(" ");
    let option_type = tokens[type_index + 1];
    let mut default = None;
    let mut min = None;
    let mut max = None;
    let mut vars = Vec::new();
    let mut i = type_index + 2;
    while i < tokens.len() {
        let key = tokens[i];
        if !matches!(key, "default" | "min" | "max" | "var") {
            return None;
        }
        i += 1;
        let start = i;
        while i < tokens.len() && !matches!(tokens[i], "default" | "min" | "max" | "var") {
            i += 1;
        }
        let value = tokens[start..i].join(" ");
        match key {
            "default" => default = Some(value),
            "min" => min = Some(value),
            "max" => max = Some(value),
            "var" => vars.push(value),
            _ => unreachable!(),
        }
    }
    let kind = match option_type {
        "check" => EngineOptionKind::Check {
            default: match default.as_deref().unwrap_or("false") {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => return None,
            },
        },
        "spin" => {
            // UCCI permits omitted bounds/defaults; preserve the available range.
            let min = min
                .as_deref()
                .map(str::parse)
                .transpose()
                .ok()?
                .unwrap_or(i64::MIN);
            let max = max
                .as_deref()
                .map(str::parse)
                .transpose()
                .ok()?
                .unwrap_or(i64::MAX);
            if min > max {
                return None;
            }
            let default = default
                .as_deref()
                .map(str::parse)
                .transpose()
                .ok()?
                .unwrap_or(0_i64.clamp(min, max));
            if !(min..=max).contains(&default) {
                return None;
            }
            EngineOptionKind::Spin { default, min, max }
        }
        "combo" => EngineOptionKind::Combo {
            default: default.unwrap_or_default(),
            vars,
        },
        "string" => EngineOptionKind::String {
            default: default
                .filter(|value| value != "<empty>")
                .unwrap_or_default(),
        },
        "button" => EngineOptionKind::Button,
        _ => return None,
    };
    Some(EngineOptionMeta { name, kind })
}

fn info_field(token: &str) -> bool {
    matches!(
        token,
        "depth"
            | "seldepth"
            | "multipv"
            | "score"
            | "lowerbound"
            | "upperbound"
            | "nodes"
            | "nps"
            | "time"
            | "hashfull"
            | "pv"
            | "string"
            | "currmove"
            | "currmovenumber"
            | "tbhits"
            | "sbhits"
            | "cpuload"
            | "refutation"
            | "currline"
            | "wdl"
            | "message"
    )
}

fn parse_info(protocol: ProtocolKind, tokens: &[&str]) -> SearchInfo {
    let mut info = SearchInfo::default();
    let mut i = 0;
    while i < tokens.len() {
        let field = tokens[i];
        i += 1;
        match field {
            // The remainder is free text, even if it contains apparent score tokens.
            "string" | "message" => break,
            "depth" | "seldepth" | "multipv" | "hashfull" => {
                if let Some(value) = tokens.get(i).and_then(|value| value.parse::<u32>().ok()) {
                    match field {
                        "depth" => info.depth = Some(value),
                        "seldepth" => info.seldepth = Some(value),
                        "multipv" if value > 0 => info.multipv = value,
                        "hashfull" => info.hashfull = Some(value),
                        _ => {}
                    }
                    i += 1;
                }
            }
            "nodes" | "nps" | "time" => {
                if let Some(value) = tokens.get(i).and_then(|value| value.parse::<u64>().ok()) {
                    match field {
                        "nodes" => info.nodes = Some(value),
                        "nps" => info.nps = Some(value),
                        "time" => info.time_ms = Some(value),
                        _ => unreachable!(),
                    }
                    i += 1;
                }
            }
            "score" => {
                let score_type = tokens.get(i).copied();
                let value_index = i + usize::from(matches!(score_type, Some("cp" | "mate")));
                if let Some(value) = tokens
                    .get(value_index)
                    .and_then(|value| value.parse::<i32>().ok())
                {
                    let score = match score_type {
                        Some("cp") => Some(Score::Cp(value)),
                        Some("mate") => Some(Score::Mate(value)),
                        _ if protocol != ProtocolKind::Uci => Some(Score::Cp(value)),
                        _ => None,
                    };
                    if score.is_some() {
                        info.score = score;
                        i = value_index + 1;
                    }
                }
            }
            "lowerbound" => info.bound = ScoreBound::Lower,
            "upperbound" => info.bound = ScoreBound::Upper,
            "pv" => {
                while i < tokens.len() && !info_field(tokens[i]) {
                    if is_iccs_move(tokens[i]) {
                        info.pv.push(tokens[i].to_owned());
                    }
                    i += 1;
                }
            }
            _ => {}
        }
    }
    if info.score.is_none() {
        info.bound = ScoreBound::Exact;
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1";

    fn request(limits: SearchLimits) -> SearchRequest {
        SearchRequest {
            fen: FEN.into(),
            moves: Vec::new(),
            limits,
            ban_moves: Vec::new(),
        }
    }

    #[test]
    fn legacy_red_fen_is_normalized_for_both_protocols() {
        let mut search = request(SearchLimits::Depth(1));
        search.fen = FEN.replace(" w ", " r ");
        search.moves = vec!["h2e2".into()];
        for protocol in [ProtocolKind::Uci, ProtocolKind::Ucci] {
            assert_eq!(
                search_commands(protocol, &search).unwrap()[0],
                format!("position fen {FEN} moves h2e2")
            );
        }
        assert!(search.fen.contains(" r "));
    }

    #[test]
    fn defaults_do_not_imply_a_score() {
        let info = SearchInfo::default();
        assert_eq!(info.multipv, 1);
        assert_eq!(info.bound, ScoreBound::Exact);
        assert_eq!(info.score, None);
        assert_eq!(info.depth, None);
        assert_eq!(info.nodes, None);
        assert!(info.pv.is_empty());
    }

    #[test]
    fn dispatch_and_autodetection_parse_both_protocols() {
        for protocol in [ProtocolKind::Uci, ProtocolKind::Ucci] {
            assert_eq!(parse_line(protocol, "readyok"), ParsedLine::ReadyOk);
        }
        assert_eq!(
            parse_line(ProtocolKind::AutoDetect, "uciok"),
            ParsedLine::HandshakeOk(ProtocolKind::Uci)
        );
        assert_eq!(
            parse_line(ProtocolKind::AutoDetect, "ucciok"),
            ParsedLine::HandshakeOk(ProtocolKind::Ucci)
        );
        assert!(matches!(
            parse_line(
                ProtocolKind::AutoDetect,
                "option hashsize type spin default 16 min 1 max 1024"
            ),
            ParsedLine::Option(_)
        ));
        assert_eq!(
            parse_line(ProtocolKind::AutoDetect, "info score -12"),
            ParsedLine::Info(SearchInfo {
                score: Some(Score::Cp(-12)),
                ..SearchInfo::default()
            })
        );
    }

    #[test]
    fn unknown_and_injected_lines_are_ignored() {
        for protocol in [
            ProtocolKind::Uci,
            ProtocolKind::Ucci,
            ProtocolKind::AutoDetect,
        ] {
            for line in [
                "",
                " ",
                "hello world",
                "uciok extra",
                "readyok extra",
                "id name",
                "id author",
                "readyok\0",
                "id name Test\nreadyok",
                "id name Test\rreadyok",
            ] {
                assert_eq!(
                    parse_line(protocol, line),
                    ParsedLine::Unknown,
                    "{protocol:?} {line:?}"
                );
            }
        }
    }

    #[test]
    fn option_and_newgame_commands_use_protocol_specific_syntax() {
        assert_eq!(
            setoption_command(ProtocolKind::Uci, "Threads", "4").unwrap(),
            "setoption name Threads value 4"
        );
        assert_eq!(
            setoption_command(ProtocolKind::Ucci, "hashsize", "64").unwrap(),
            "setoption hashsize 64"
        );
        assert_eq!(
            setoption_command(
                ProtocolKind::Uci,
                "Eval File",
                "C:\\Program Files\\test.nnue"
            )
            .unwrap(),
            "setoption name Eval File value C:\\Program Files\\test.nnue"
        );
        assert_eq!(
            setoption_command(ProtocolKind::Uci, "Clear Hash", "").unwrap(),
            "setoption name Clear Hash"
        );
        assert_eq!(
            setoption_command(ProtocolKind::Ucci, "newgame", "").unwrap(),
            "setoption newgame"
        );
        assert_eq!(
            new_game_commands(ProtocolKind::Uci).unwrap(),
            vec!["ucinewgame"]
        );
        assert_eq!(
            new_game_commands(ProtocolKind::Ucci).unwrap(),
            vec!["setoption newgame"]
        );
    }

    #[test]
    fn unresolved_protocol_is_an_explicit_error_for_every_encoder() {
        assert!(setoption_command(ProtocolKind::AutoDetect, "Hash", "64").is_err());
        assert!(new_game_commands(ProtocolKind::AutoDetect).is_err());
        assert!(
            search_commands(ProtocolKind::AutoDetect, &request(SearchLimits::Infinite)).is_err()
        );
        let error = new_game_commands(ProtocolKind::AutoDetect).unwrap_err();
        let std_error: &dyn std::error::Error = &error;
        assert!(std_error.to_string().contains("AutoDetect"));
    }

    #[test]
    fn rejects_injection_in_every_outgoing_string() {
        for protocol in [ProtocolKind::Uci, ProtocolKind::Ucci] {
            for control in ['\r', '\n', '\0'] {
                assert!(setoption_command(protocol, &format!("Hash{control}quit"), "64").is_err());
                assert!(setoption_command(protocol, "Hash", &format!("64{control}quit")).is_err());
                let mut search = request(SearchLimits::Infinite);
                search.fen.push(control);
                assert!(search_commands(protocol, &search).is_err());
                let mut search = request(SearchLimits::Infinite);
                search.moves.push(format!("h2e2{control}"));
                assert!(search_commands(protocol, &search).is_err());
                let mut search = request(SearchLimits::Infinite);
                search.ban_moves.push(format!("h2e2{control}"));
                assert!(search_commands(protocol, &search).is_err());
            }
            assert!(setoption_command(protocol, "  ", "64").is_err());
        }
    }

    #[test]
    fn search_commands_preserve_position_history_and_order() {
        let mut search = request(SearchLimits::Depth(12));
        search.moves = vec!["h2e2".into(), "h7e7".into()];
        assert_eq!(
            search_commands(ProtocolKind::Uci, &search).unwrap(),
            vec![
                format!("position fen {FEN} moves h2e2 h7e7"),
                "go depth 12".into()
            ]
        );
        search.ban_moves = vec!["e2h2".into(), "b2e2".into()];
        assert_eq!(
            search_commands(ProtocolKind::Ucci, &search).unwrap(),
            vec![
                format!("position fen {FEN} moves h2e2 h7e7"),
                "banmoves e2h2 b2e2".into(),
                "go depth 12".into()
            ]
        );
        let error = search_commands(ProtocolKind::Uci, &search).unwrap_err();
        assert!(error.to_string().contains("banmoves"));
    }

    #[test]
    fn infinite_and_move_time_syntax() {
        assert_eq!(
            search_commands(ProtocolKind::Uci, &request(SearchLimits::Infinite)).unwrap(),
            vec![format!("position fen {FEN}"), "go infinite".into()]
        );
        assert_eq!(
            search_commands(ProtocolKind::Ucci, &request(SearchLimits::Infinite)).unwrap()[1],
            "go infinite"
        );
        assert_eq!(
            search_commands(ProtocolKind::Uci, &request(SearchLimits::MoveTimeMs(1500))).unwrap()
                [1],
            "go movetime 1500"
        );
        assert_eq!(
            search_commands(ProtocolKind::Ucci, &request(SearchLimits::MoveTimeMs(1500))).unwrap()
                [1],
            "go time 2 movestogo 1"
        );
    }

    #[test]
    fn ucci_seconds_round_up_without_overflow_and_milliseconds_are_explicit() {
        for (ms, seconds) in [
            (1, 1),
            (999, 1),
            (1000, 1),
            (1001, 2),
            (1500, 2),
            (u64::MAX, u64::MAX / 1000 + 1),
        ] {
            let search = request(SearchLimits::MoveTimeMs(ms));
            assert_eq!(
                search_commands(ProtocolKind::Ucci, &search).unwrap()[1],
                format!("go time {seconds} movestogo 1")
            );
            for unit in [UcciTimeUnit::Seconds, UcciTimeUnit::Milliseconds] {
                let encoded = if unit == UcciTimeUnit::Seconds {
                    seconds
                } else {
                    ms
                };
                assert_eq!(
                    search_commands_with_ucci_time_unit(ProtocolKind::Ucci, &search, unit).unwrap()
                        [1],
                    format!("go time {encoded} movestogo 1")
                );
                assert_eq!(
                    search_commands_with_ucci_time_unit(ProtocolKind::Uci, &search, unit).unwrap()
                        [1],
                    format!("go movetime {ms}")
                );
            }
        }
        for unit in [UcciTimeUnit::Seconds, UcciTimeUnit::Milliseconds] {
            assert!(search_commands_with_ucci_time_unit(
                ProtocolKind::Ucci,
                &request(SearchLimits::MoveTimeMs(0)),
                unit,
            )
            .is_err());
            assert!(search_commands_with_ucci_time_unit(
                ProtocolKind::AutoDetect,
                &request(SearchLimits::Infinite),
                unit,
            )
            .is_err());
        }
    }

    #[test]
    fn ucci_seconds_convert_both_clocks_and_preserve_zero_increments() {
        let mut search = request(SearchLimits::Clock {
            wtime_ms: 1,
            btime_ms: 1501,
            winc_ms: 0,
            binc_ms: 1,
        });
        assert_eq!(
            search_commands(ProtocolKind::Ucci, &search).unwrap()[1],
            "go time 1 increment 0 opptime 2 oppincrement 1"
        );
        search.moves.push("h2e2".into());
        assert_eq!(
            search_commands(ProtocolKind::Ucci, &search).unwrap()[1],
            "go time 2 increment 1 opptime 1 oppincrement 0"
        );
        assert_eq!(
            search_commands_with_ucci_time_unit(
                ProtocolKind::Ucci,
                &search,
                UcciTimeUnit::Milliseconds,
            )
            .unwrap()[1],
            "go time 1501 increment 1 opptime 1 oppincrement 0"
        );
    }

    #[test]
    fn clocks_use_side_after_all_history_moves() {
        let clock = SearchLimits::Clock {
            wtime_ms: 1000,
            btime_ms: 2000,
            winc_ms: 10,
            binc_ms: 20,
        };
        for side in ["w", "r", "b"] {
            for move_count in 0..=2 {
                let mut search = request(clock.clone());
                search.fen = FEN.replace(" w ", &format!(" {side} "));
                search.moves = ["h2e2", "h7e7"]
                    .iter()
                    .take(move_count)
                    .map(|mv| (*mv).into())
                    .collect();
                let red = (side != "b") != (move_count % 2 == 1);
                let expected = if red {
                    "go time 1 increment 1 opptime 2 oppincrement 1"
                } else {
                    "go time 2 increment 1 opptime 1 oppincrement 1"
                };
                assert_eq!(
                    search_commands(ProtocolKind::Ucci, &search).unwrap()[1],
                    expected,
                    "side={side} move_count={move_count}"
                );
                let milliseconds = if red {
                    "go time 1000 increment 10 opptime 2000 oppincrement 20"
                } else {
                    "go time 2000 increment 20 opptime 1000 oppincrement 10"
                };
                assert_eq!(
                    search_commands_with_ucci_time_unit(
                        ProtocolKind::Ucci,
                        &search,
                        UcciTimeUnit::Milliseconds,
                    )
                    .unwrap()[1],
                    milliseconds,
                    "side={side} move_count={move_count}"
                );
                assert_eq!(
                    search_commands(ProtocolKind::Uci, &search).unwrap()[1],
                    "go wtime 1000 btime 2000 winc 10 binc 20"
                );
            }
        }
    }

    #[test]
    fn rejects_zero_limits_but_accepts_zero_increments() {
        for protocol in [ProtocolKind::Uci, ProtocolKind::Ucci] {
            for limits in [
                SearchLimits::Depth(0),
                SearchLimits::MoveTimeMs(0),
                SearchLimits::Clock {
                    wtime_ms: 0,
                    btime_ms: 10,
                    winc_ms: 0,
                    binc_ms: 0,
                },
                SearchLimits::Clock {
                    wtime_ms: 10,
                    btime_ms: 0,
                    winc_ms: 0,
                    binc_ms: 0,
                },
            ] {
                assert!(search_commands(protocol, &request(limits)).is_err());
            }
            assert!(search_commands(
                protocol,
                &request(SearchLimits::Clock {
                    wtime_ms: 1,
                    btime_ms: 1,
                    winc_ms: 0,
                    binc_ms: 0
                })
            )
            .is_ok());
        }
    }

    #[test]
    fn rejects_bad_fen_field_counts_sides_and_iccs() {
        for fen in [
            "",
            "startpos",
            "9/9 w - - 0",
            "9/9 w - - 0 1 moves",
            "9/9 x - - 0 1",
        ] {
            let mut search = request(SearchLimits::Infinite);
            search.fen = fen.into();
            assert!(
                search_commands(ProtocolKind::Ucci, &search).is_err(),
                "{fen}"
            );
        }
        for mv in [
            "",
            "0000",
            "a0j0",
            "h2e20",
            "A0a1",
            "a:a0",
            "a0 a1",
            "车二平五",
        ] {
            let mut search = request(SearchLimits::Infinite);
            search.moves = vec![mv.into()];
            assert!(
                search_commands(ProtocolKind::Ucci, &search).is_err(),
                "{mv}"
            );
            search.moves.clear();
            search.ban_moves = vec![mv.into()];
            assert!(
                search_commands(ProtocolKind::Ucci, &search).is_err(),
                "{mv}"
            );
        }
    }
}
