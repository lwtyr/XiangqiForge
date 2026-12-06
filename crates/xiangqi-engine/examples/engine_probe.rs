use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use tokio::time::{timeout_at, Instant};
use xiangqi_core::{Move, Position, STARTPOS_FEN};
use xiangqi_engine::{
    EngineConfig, EngineEvent, EngineManager, LogDir, ManagerSettings, ProtocolKind, SearchLimits,
    SearchRequest,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let executable = PathBuf::from(
        args.next()
            .ok_or("usage: engine_probe <engine executable> [uci|ucci|auto] [depth]")?,
    );
    let protocol = match args.next().as_deref().unwrap_or("auto") {
        "uci" => ProtocolKind::Uci,
        "ucci" => ProtocolKind::Ucci,
        "auto" => ProtocolKind::AutoDetect,
        other => return Err(format!("unknown protocol: {other}").into()),
    };
    let depth: u32 = args.next().unwrap_or_else(|| "8".to_owned()).parse()?;
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let mut config = EngineConfig::new("probe", executable);
    config.protocol = protocol;
    let resolved = config.resolve()?;
    println!("executable: {}", resolved.executable.display());
    println!("working directory: {}", resolved.working_dir.display());
    if let Some(eval_file) = resolved.options.get("EvalFile") {
        println!("NNUE candidate: {eval_file}");
    }
    let settings = ManagerSettings {
        search_timeout: Some(Duration::from_secs(30)),
        ..ManagerSettings::default()
    };
    let mut session = EngineManager::launch(config, settings, None).await?;
    println!("process ID: {}", session.process_id);
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut generation = None;
    let search_result: Result<(), Box<dyn Error>> = async {
        loop {
            let event = timeout_at(deadline, session.events.recv())
                .await?
                .ok_or("engine event channel closed")?;
            match event {
                EngineEvent::RawLog { direction, line } => {
                    let prefix = match direction {
                        LogDir::Sent => ">>>",
                        LogDir::Received => "<<<",
                        LogDir::Stderr => "err",
                    };
                    println!("{prefix} {line}");
                }
                EngineEvent::Ready {
                    protocol,
                    name,
                    options,
                    ..
                } => {
                    println!("ready: {name} ({protocol:?})");
                    for option in options {
                        if option.name.eq_ignore_ascii_case("Threads") {
                            session.handle.set_option(&option.name, "1").await?;
                        } else if option.name.eq_ignore_ascii_case("Hash") {
                            session.handle.set_option(&option.name, "32").await?;
                        }
                    }
                    session.handle.new_game().await?;
                    generation = Some(
                        session
                            .handle
                            .start_search(SearchRequest {
                                fen: STARTPOS_FEN.to_owned(),
                                moves: Vec::new(),
                                limits: SearchLimits::Depth(depth),
                                ban_moves: Vec::new(),
                            })
                            .await?,
                    );
                }
                EngineEvent::BestMove {
                    generation: received,
                    best,
                    ..
                } if generation == Some(received) => {
                    let best = best.ok_or("engine returned no move in the initial position")?;
                    let mv: Move = best.parse()?;
                    let position = Position::startpos();
                    if !position.is_legal_move(mv) {
                        return Err(format!("illegal engine move: {best}").into());
                    }
                    println!(
                        "verified best move: {best} ({})",
                        position.move_to_chinese(mv)?
                    );
                    return Ok(());
                }
                EngineEvent::Error(error) => return Err(error.into()),
                EngineEvent::Terminated(code) => {
                    return Err(format!("engine exited before bestmove: {code:?}").into())
                }
                _ => {}
            }
        }
    }
    .await;
    let shutdown = session.shutdown().await;
    shutdown?;
    println!("engine process terminated and reaped");
    search_result
}
