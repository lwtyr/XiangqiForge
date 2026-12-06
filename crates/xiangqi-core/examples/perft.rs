use std::error::Error;
use std::time::Instant;

use xiangqi_core::Position;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let depth = args
        .next()
        .unwrap_or_else(|| "4".to_owned())
        .parse::<u32>()?;
    let mut position = match args.next() {
        Some(fen) => Position::from_fen(&fen)?,
        None => Position::startpos(),
    };
    if args.next().is_some() {
        return Err("usage: perft [depth] [\"six-field FEN\"]".into());
    }
    println!("FEN: {}", position.to_fen());
    let start = Instant::now();
    let nodes = if depth == 0 {
        1
    } else {
        let divide = position.perft_divide(depth);
        for (mv, nodes) in &divide {
            println!("{mv}: {nodes}");
        }
        divide.iter().map(|(_, nodes)| nodes).sum::<u64>()
    };
    println!("depth {depth}: {nodes} nodes in {:.3?}", start.elapsed());
    Ok(())
}
