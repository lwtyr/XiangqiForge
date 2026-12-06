#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use xiangqi_gui::{StartupOptions, XiangqiApp};

const USAGE: &str = "Usage: xiangqi-gui [--config <engines.toml>] [--engine <executable>]";

fn main() -> eframe::Result<()> {
    let startup = match StartupOptions::parse_from(std::env::args_os().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}");
            println!(
                "--config selects an engine catalog; relative paths use the current directory."
            );
            println!("--engine requests an immediate connection without saving configuration.");
            println!("Without --engine, saved settings are loaded without starting an engine.");
            println!("Set XIANGQIFORGE_FONT to use a custom Chinese font.");
            return Ok(());
        }
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            std::process::exit(2);
        }
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 820.0])
            .with_min_inner_size([880.0, 680.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "XiangqiForge",
        options,
        Box::new(move |cc| Ok(Box::new(XiangqiApp::new(cc, startup)))),
    )
}
