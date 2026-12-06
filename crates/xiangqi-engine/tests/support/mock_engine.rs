//! A deterministic UCI/UCCI subprocess for manager and GUI tests.
//!
//! All behavior is selected by command-line arguments. One thread owns stdout
//! and processes commands in order, including delayed replies to `stop`.
//! The opt-in `match` mode replays complete positions through xiangqi-core;
//! existing modes retain their fixed replies and defaults.

use std::env;
use std::io::{self, BufRead, Write};
use std::process;
use std::thread;
use std::time::Duration;

use xiangqi_core::{GameOutcome, Move, PieceKind, Position};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Uci,
    Ucci,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Hold,
    Silent,
    ReadyTimeout,
    IgnoreStop,
    IgnoreQuit,
    Exit7,
    LongLine,
    QuitBurst,
    MultiPv,
    Match,
}

#[derive(Clone, Copy, Default)]
enum MatchResult {
    #[default]
    Legal,
    Illegal,
    None,
}

#[derive(Default)]
struct MatchSettings {
    result: MatchResult,
    hold: bool,
    delay: Duration,
    tag: String,
}

struct Settings {
    protocol: Protocol,
    mode: Mode,
    stop_delay: Duration,
    handshake_delay: Duration,
    second_ready_delay: Duration,
    ignore_second_ready: bool,
    advertise_eval_file: bool,
    advertise_variant: bool,
    advertise_milliseconds: bool,
    check_console: bool,
    multipv_option: Option<String>,
    multipv_ready_delay: Duration,
    ignore_multipv_ready: bool,
    partial_info: bool,
    match_settings: MatchSettings,
}

impl Settings {
    fn from_args() -> Result<Self, String> {
        let mut settings = Self {
            protocol: Protocol::Uci,
            mode: Mode::Normal,
            stop_delay: Duration::from_millis(120),
            handshake_delay: Duration::ZERO,
            second_ready_delay: Duration::ZERO,
            ignore_second_ready: false,
            advertise_eval_file: true,
            advertise_variant: false,
            advertise_milliseconds: false,
            check_console: false,
            multipv_option: Some("MultiPV type spin default 1 min 1 max 16".into()),
            multipv_ready_delay: Duration::ZERO,
            ignore_multipv_ready: false,
            partial_info: false,
            match_settings: MatchSettings::default(),
        };
        for arg in env::args().skip(1) {
            if let Some(value) = arg.strip_prefix("--protocol=") {
                settings.protocol = match value {
                    "uci" => Protocol::Uci,
                    "ucci" => Protocol::Ucci,
                    _ => return Err(format!("unknown mock protocol: {value}")),
                };
            } else if let Some(value) = arg.strip_prefix("--mode=") {
                settings.mode = match value {
                    "normal" => Mode::Normal,
                    "hold" => Mode::Hold,
                    "silent" => Mode::Silent,
                    "ready-timeout" => Mode::ReadyTimeout,
                    "ignore-stop" => Mode::IgnoreStop,
                    "ignore-quit" => Mode::IgnoreQuit,
                    "exit7" => Mode::Exit7,
                    "long-line" => Mode::LongLine,
                    "quit-burst" => Mode::QuitBurst,
                    "multipv" => Mode::MultiPv,
                    "match" => Mode::Match,
                    _ => return Err(format!("unknown mock mode: {value}")),
                };
            } else if let Some(value) = arg.strip_prefix("--stop-delay-ms=") {
                settings.stop_delay = parse_delay(value)?;
            } else if let Some(value) = arg.strip_prefix("--handshake-delay-ms=") {
                settings.handshake_delay = parse_delay(value)?;
            } else if let Some(value) = arg.strip_prefix("--second-ready-delay-ms=") {
                settings.second_ready_delay = parse_delay(value)?;
            } else if arg == "--ignore-second-ready" {
                settings.ignore_second_ready = true;
            } else if arg == "--no-evalfile" {
                settings.advertise_eval_file = false;
            } else if arg == "--advertise-variant" {
                settings.advertise_variant = true;
            } else if arg == "--advertise-usemillisec" {
                settings.advertise_milliseconds = true;
            } else if arg == "--check-console" {
                settings.check_console = true;
            } else if arg == "--no-multipv" {
                settings.multipv_option = None;
            } else if let Some(value) = arg.strip_prefix("--multipv-option=") {
                settings.multipv_option = Some(value.into());
            } else if let Some(value) = arg.strip_prefix("--multipv-ready-delay-ms=") {
                settings.multipv_ready_delay = parse_delay(value)?;
            } else if arg == "--ignore-multipv-ready" {
                settings.ignore_multipv_ready = true;
            } else if arg == "--partial-info" {
                settings.partial_info = true;
            } else if let Some(value) = arg.strip_prefix("--match-result=") {
                settings.match_settings.result = match value {
                    "legal" => MatchResult::Legal,
                    "illegal" => MatchResult::Illegal,
                    "none" => MatchResult::None,
                    _ => return Err(format!("unknown mock match result: {value}")),
                };
            } else if arg == "--match-hold" {
                settings.match_settings.hold = true;
            } else if let Some(value) = arg.strip_prefix("--match-delay-ms=") {
                settings.match_settings.delay = parse_delay(value)?;
            } else if let Some(value) = arg.strip_prefix("--match-tag=") {
                settings.match_settings.tag = value.into();
            } else {
                return Err(format!("unknown mock argument: {arg}"));
            }
        }
        Ok(settings)
    }
}

fn parse_delay(value: &str) -> Result<Duration, String> {
    value
        .parse::<u64>()
        .map(Duration::from_millis)
        .map_err(|_| format!("invalid mock delay: {value}"))
}

fn line(output: &mut impl Write, value: &str) -> io::Result<()> {
    writeln!(output, "{value}")?;
    output.flush()
}

#[cfg(windows)]
fn console_status() -> &'static str {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleWindow() -> *mut std::ffi::c_void;
    }
    // SAFETY: GetConsoleWindow takes no arguments and returns a borrowed HWND.
    // Only test whether it is null; never dereference or close the handle.
    if unsafe { GetConsoleWindow() }.is_null() {
        "none"
    } else {
        "present"
    }
}

#[cfg(not(windows))]
fn console_status() -> &'static str {
    "not-windows"
}

fn handshake(output: &mut impl Write, settings: &Settings) -> io::Result<()> {
    thread::sleep(settings.handshake_delay);
    let protocol = settings.protocol;
    line(output, "id name XiangqiForge Mock")?;
    line(output, "id author Integration Tests")?;
    if settings.mode == Mode::Match {
        line(
            output,
            &format!("info string mock match pid={}", process::id()),
        )?;
        line(
            output,
            &format!("info string mock match tag={}", settings.match_settings.tag),
        )?;
    }
    let prefix = if protocol == Protocol::Uci {
        "option name"
    } else {
        "option"
    };
    for option in [
        "Hash type spin default 16 min 1 max 1024",
        "Threads type spin default 1 min 1 max 128",
        "MultiPV type spin default 1 min 1 max 16",
        "Ponder type check default false",
        "Style type combo default Balanced var Balanced var Very Aggressive",
        "EvalFile type string default mock.nnue",
        "Clear Hash type button",
    ] {
        if option.starts_with("EvalFile ") && !settings.advertise_eval_file {
            continue;
        }
        if option.starts_with("MultiPV ") {
            if let Some(option) = &settings.multipv_option {
                line(output, &format!("{prefix} {option}"))?;
            }
            continue;
        }
        line(output, &format!("{prefix} {option}"))?;
    }
    if settings.advertise_variant {
        line(
            output,
            &format!("{prefix} UCI_Variant type combo default chess var chess var xiangqi"),
        )?;
    }
    if settings.advertise_milliseconds {
        line(
            output,
            &format!("{prefix} usemillisec type check default false"),
        )?;
    }
    if settings.check_console {
        line(
            output,
            &format!("info string mock console={}", console_status()),
        )?;
    }
    let cwd = env::current_dir()?;
    line(output, &format!("info string mock cwd={}", cwd.display()))?;
    line(output, "info string mock unicode=象棋引擎，红先黑后")?;
    line(
        output,
        match protocol {
            Protocol::Uci => "uciok",
            Protocol::Ucci => "ucciok",
        },
    )
}

fn search_depth(command: &str) -> u32 {
    let mut words = command.split_ascii_whitespace();
    while let Some(word) = words.next() {
        if word == "depth" {
            return words
                .next()
                .and_then(|depth| depth.parse().ok())
                .unwrap_or(12);
        }
    }
    12
}

fn selected_multipv(command: &str) -> Option<u32> {
    let option = command.strip_prefix("setoption ")?;
    let (name, value) = if let Some(option) = option.strip_prefix("name ") {
        option.rsplit_once(" value ")?
    } else {
        option.rsplit_once(' ')?
    };
    name.trim()
        .eq_ignore_ascii_case("MultiPV")
        .then(|| value.trim().parse().ok())
        .flatten()
}

fn multipv_info(output: &mut impl Write, count: u32, depth: u32, partial: bool) -> io::Result<()> {
    for pv in 1..=count {
        let (best, reply) = match pv % 3 {
            1 => ("h2e2", "h7e7"),
            2 => ("b0c2", "b9c7"),
            _ => ("h0g2", "h9g7"),
        };
        line(output, &format!(
            "info depth {depth} seldepth 18 multipv {pv} score cp {} lowerbound nodes 1234 nps 24680 time 50 pv {best} {reply}",
            40 - pv as i64,
        ))?;
        if partial {
            line(
                output,
                &format!(
                    "info depth {depth} multipv {pv} nodes 2468 nps 49360 time 100 hashfull 7"
                ),
            )?;
            line(output, &format!("info string mock partial pv={pv}"))?;
        }
    }
    Ok(())
}

/// Replay every prefix from its transmitted root; a per-process counter would
/// choose the wrong move because the two participants receive alternating plies.
fn match_position(command: &str) -> io::Result<Position> {
    let words: Vec<_> = command.split_ascii_whitespace().collect();
    if words.len() < 8
        || words[..2] != ["position", "fen"]
        || (words.len() > 8 && words[8] != "moves")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "match mock requires position fen <six fields> [moves <prefix>]",
        ));
    }
    let invalid = |error| io::Error::new(io::ErrorKind::InvalidData, error);
    let mut position = Position::from_fen(&words[2..8].join(" "))
        .map_err(|error| invalid(format!("match mock root: {error}")))?;
    for text in words.get(9..).unwrap_or_default() {
        let mv = text
            .parse::<Move>()
            .map_err(|error| invalid(format!("match mock move {text}: {error}")))?;
        position
            .make_move(mv)
            .map_err(|error| invalid(format!("match mock prefix {text}: {error}")))?;
    }
    Ok(position)
}

fn match_best(position: Option<&Position>, result: MatchResult) -> io::Result<&'static str> {
    let position = position.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "match mock searched without position",
        )
    })?;
    match result {
        MatchResult::Illegal => return Ok("a0b1"),
        MatchResult::None => return Ok("(none)"),
        MatchResult::Legal => {}
    }
    if position.outcome() != GameOutcome::Ongoing {
        return Ok("(none)");
    }
    // From the initial position these reversible, non-checking horse moves
    // return to the root after four plies, giving actual threefold at ply eight.
    // Selection follows the board and side to move, never local search count.
    for text in ["b0c2", "b9c7", "c2b0", "c7b9"] {
        let mv = text.parse::<Move>().expect("fixed ICCS horse move");
        if position.piece_at(mv.from).is_some_and(|piece| {
            piece.kind == PieceKind::Horse && piece.color == position.side_to_move()
        }) && position.is_legal_move(mv)
        {
            return Ok(text);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "match mock has no legal horse-cycle move in the transmitted position",
    ))
}

fn match_reply(output: &mut impl Write, best: &str, stopped: bool) -> io::Result<()> {
    let depth = if stopped { 99 } else { 2 };
    line(output, &format!("info depth {depth} score cp 0 nodes 2"))?;
    line(output, &format!("bestmove {best}"))
}

fn run(settings: Settings) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    let mut diagnostics = stderr.lock();
    let mut command = String::new();
    let mut searching = false;
    let mut ready_count = 0;
    let mut multipv = settings
        .multipv_option
        .as_deref()
        .and_then(|option| {
            option
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .windows(2)
                .find(|pair| pair[0] == "default")
                .and_then(|pair| pair[1].parse::<u32>().ok())
        })
        .unwrap_or(1);
    let mut multipv_barrier = false;
    let mut match_board = None;
    let mut match_pending = None;

    line(&mut diagnostics, "mock stderr: 象棋引擎已启动")?;
    loop {
        command.clear();
        if input.read_line(&mut command)? == 0 {
            return Ok(());
        }
        let command = command.trim_end_matches(['\r', '\n']);

        // Silent means no stdout at all, even command echoes. It still accepts
        // quit so the test can distinguish a handshake failure from a hang.
        if settings.mode == Mode::Silent {
            if command == "quit" {
                return Ok(());
            }
            continue;
        }

        line(&mut output, &format!("info string mock received={command}"))?;
        match command {
            command if settings.mode == Mode::Match && command.starts_with("position ") => {
                match_board = Some(match_position(command)?);
            }
            "uci" if settings.protocol == Protocol::Uci => {
                handshake(&mut output, &settings)?;
            }
            "ucci" if settings.protocol == Protocol::Ucci => {
                handshake(&mut output, &settings)?;
            }
            "isready" => {
                ready_count += 1;
                if std::mem::take(&mut multipv_barrier) {
                    if settings.ignore_multipv_ready {
                        continue;
                    }
                    thread::sleep(settings.multipv_ready_delay);
                }
                if settings.mode == Mode::ReadyTimeout
                    || (ready_count == 2 && settings.ignore_second_ready)
                {
                    continue;
                }
                if ready_count == 2 {
                    thread::sleep(settings.second_ready_delay);
                }
                line(&mut diagnostics, "mock stderr: ready barrier")?;
                line(&mut output, "readyok")?;
            }
            "stop" if searching && settings.mode == Mode::Match => {
                thread::sleep(settings.stop_delay);
                if let Some(best) = match_pending.take() {
                    match_reply(&mut output, best, true)?;
                }
                searching = false;
            }
            "stop" if searching && settings.mode != Mode::IgnoreStop => {
                // Delaying on the command-processing thread keeps the old
                // bestmove ahead of readyok and the next position/go pair.
                thread::sleep(settings.stop_delay);
                line(&mut output, "info depth 99 score cp -999 pv h2e2")?;
                line(&mut output, "bestmove h2e2 ponder h7e7")?;
                searching = false;
            }
            "quit" if !matches!(settings.mode, Mode::IgnoreQuit | Mode::IgnoreStop) => {
                // MatchGame stops by shutting down both bridges. Keep a legal
                // delayed tail observable on that path too, not only on stop.
                if settings.mode == Mode::Match {
                    if let Some(best) = match_pending.take() {
                        thread::sleep(settings.stop_delay);
                        match_reply(&mut output, best, true)?;
                    }
                }
                if settings.mode == Mode::QuitBurst {
                    for index in 0..512 {
                        let mut message = format!("info string mock quit-burst {index:03} ");
                        message.push_str(&"x".repeat(8192 - message.len()));
                        line(&mut output, &message)?;
                    }
                    line(&mut output, "info string mock quit-burst complete")?;
                }
                if settings.protocol == Protocol::Ucci {
                    line(&mut output, "bye")?;
                }
                return Ok(());
            }
            command if selected_multipv(command).is_some() => {
                multipv = selected_multipv(command).unwrap();
                multipv_barrier = true;
            }
            command if command == "go" || command.starts_with("go ") => {
                if settings.mode == Mode::Match {
                    let best = match_best(match_board.as_ref(), settings.match_settings.result)?;
                    line(&mut output, "info string mock match searching")?;
                    line(&mut output, "info depth 1 score cp 0 nodes 1")?;
                    if settings.match_settings.hold {
                        match_pending = Some(best);
                        searching = true;
                    } else {
                        thread::sleep(settings.match_settings.delay);
                        match_reply(&mut output, best, false)?;
                        searching = false;
                    }
                    continue;
                }
                if settings.mode == Mode::MultiPv {
                    multipv_info(
                        &mut output,
                        multipv,
                        search_depth(command),
                        settings.partial_info,
                    )?;
                    searching = command == "go infinite";
                    if !searching {
                        line(&mut output, "bestmove h2e2 ponder h7e7")?;
                    }
                    continue;
                }
                if settings.mode == Mode::Exit7 {
                    line(&mut diagnostics, "mock deliberate exit 7")?;
                    process::exit(7);
                }
                if settings.mode == Mode::LongLine {
                    // Exceed the manager's bounded line reader with valid
                    // multibyte UTF-8, without any concurrent stdout writers.
                    line(
                        &mut output,
                        &format!("info string {}", "象".repeat(400_000)),
                    )?;
                }
                if settings.mode == Mode::IgnoreStop
                    || (settings.mode == Mode::Hold && command == "go infinite")
                {
                    searching = true;
                    line(&mut output, "info depth 1 score cp 11 pv h2e2")?;
                    continue;
                }
                let (best, ponder) = if settings.mode == Mode::Hold {
                    ("b0c2", "b9c7")
                } else {
                    ("h2e2", "h7e7")
                };
                line(
                    &mut output,
                    &format!(
                        "info depth {} seldepth 18 multipv 1 score cp 34 nodes 1234 nps 24680 time 50 pv {best} {ponder}",
                        search_depth(command)
                    ),
                )?;
                line(&mut output, &format!("bestmove {best} ponder {ponder}"))?;
                searching = false;
            }
            _ => {}
        }
    }
}

fn main() {
    let settings = match Settings::from_args() {
        Ok(settings) => settings,
        Err(message) => {
            let _ = line(&mut io::stderr().lock(), &message);
            process::exit(2);
        }
    };
    if let Err(error) = run(settings) {
        let _ = line(
            &mut io::stderr().lock(),
            &format!("mock I/O error: {error}"),
        );
        process::exit(3);
    }
}
