#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::Cell;
use std::ffi::OsStr;

use eframe::{egui, egui_wgpu::WgpuError, wgpu::Backends};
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
            println!("Set WGPU_BACKEND to override the graphics backend selection.");
            return Ok(());
        }
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            std::process::exit(2);
        }
    };
    run_with_fallback(
        cfg!(target_os = "windows"),
        std::env::var_os("WGPU_BACKEND").as_deref(),
        |backends, app_created| run_app(startup.clone(), backends, app_created),
    )
}

fn run_app(
    startup: StartupOptions,
    backends: Option<Backends>,
    app_created: &Cell<bool>,
) -> eframe::Result<()> {
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 820.0])
            .with_min_inner_size([880.0, 680.0]),
        renderer: eframe::Renderer::Wgpu,
        run_and_return: true,
        ..Default::default()
    };
    if let Some(backends) = backends {
        options.wgpu_options.supported_backends = backends;
    }
    eframe::run_native(
        "XiangqiForge",
        options,
        Box::new(move |cc| {
            app_created.set(true);
            Ok(Box::new(XiangqiApp::new(cc, startup)))
        }),
    )
}

fn run_with_fallback(
    windows: bool,
    backend_override: Option<&OsStr>,
    mut run: impl FnMut(Option<Backends>, &Cell<bool>) -> eframe::Result<()>,
) -> eframe::Result<()> {
    let prefer_gl = windows && backend_override.is_none();
    let app_created = Cell::new(false);
    match run(prefer_gl.then_some(Backends::GL), &app_created) {
        Err(error)
            if prefer_gl && !app_created.get() && is_graphics_initialization_error(&error) =>
        {
            // run_and_return lets eframe reuse the event loop after the hidden window fails.
            eprintln!("OpenGL initialization failed; retrying primary graphics backends: {error}");
            run(Some(Backends::PRIMARY), &app_created)
        }
        result => result,
    }
}

fn is_graphics_initialization_error(error: &eframe::Error) -> bool {
    matches!(
        error,
        eframe::Error::Wgpu(
            WgpuError::CreateSurfaceError(_)
                | WgpuError::NoSuitableAdapterFound
                | WgpuError::NoSurfaceFormatsAvailable
                | WgpuError::RequestDeviceError(_)
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_default_starts_gl_once_and_does_not_restart_after_close() {
        let mut attempts = Vec::new();
        run_with_fallback(true, None, |backends, app_created| {
            attempts.push(backends);
            app_created.set(true);
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, [Some(Backends::GL)]);
    }

    #[test]
    fn explicit_backend_overrides_do_not_retry_or_replace_the_selection() {
        for backend in ["gl", "dx12", "vulkan", "", "invalid-backend"] {
            let mut attempts = Vec::new();
            let result = run_with_fallback(true, Some(OsStr::new(backend)), |backends, _| {
                attempts.push(backends);
                Err(WgpuError::NoSuitableAdapterFound.into())
            });
            assert!(result.is_err());
            assert_eq!(attempts, [None]);
        }
    }

    #[test]
    fn other_platforms_keep_the_framework_default_without_retry() {
        let mut attempts = Vec::new();
        let result = run_with_fallback(false, None, |backends, _| {
            attempts.push(backends);
            Err(WgpuError::NoSuitableAdapterFound.into())
        });
        assert!(result.is_err());
        assert_eq!(attempts, [None]);
    }

    #[test]
    fn unavailable_gl_retries_primary_before_creating_the_app_once() {
        for error in [
            WgpuError::NoSuitableAdapterFound,
            WgpuError::NoSurfaceFormatsAvailable,
        ] {
            let mut error = Some(error);
            let mut attempts = Vec::new();
            let mut creations = 0;
            run_with_fallback(true, None, |backends, app_created| {
                attempts.push(backends);
                if let Some(error) = error.take() {
                    return Err(error.into());
                }
                creations += 1;
                app_created.set(true);
                Ok(())
            })
            .unwrap();
            assert_eq!(attempts, [Some(Backends::GL), Some(Backends::PRIMARY)]);
            assert_eq!(creations, 1);
        }
    }

    #[test]
    fn both_backends_failing_returns_the_second_error_without_another_attempt() {
        let mut attempts = Vec::new();
        let result = run_with_fallback(true, None, |backends, _| {
            attempts.push(backends);
            if attempts.len() == 1 {
                Err(WgpuError::NoSuitableAdapterFound.into())
            } else {
                Err(WgpuError::NoSurfaceFormatsAvailable.into())
            }
        });
        assert!(matches!(
            result,
            Err(eframe::Error::Wgpu(WgpuError::NoSurfaceFormatsAvailable))
        ));
        assert_eq!(attempts, [Some(Backends::GL), Some(Backends::PRIMARY)]);
    }

    #[test]
    fn graphics_errors_after_app_creation_do_not_restart_the_app() {
        let mut attempts = 0;
        let result = run_with_fallback(true, None, |_, app_created| {
            attempts += 1;
            app_created.set(true);
            Err(WgpuError::NoSuitableAdapterFound.into())
        });
        assert!(result.is_err());
        assert_eq!(attempts, 1);
    }

    #[test]
    fn unrelated_startup_errors_do_not_retry() {
        let mut attempts = 0;
        let result = run_with_fallback(true, None, |_, _| {
            attempts += 1;
            Err(eframe::Error::AppCreation(
                std::io::Error::other("test app error").into(),
            ))
        });
        assert!(matches!(result, Err(eframe::Error::AppCreation(_))));
        assert_eq!(attempts, 1);
    }

    #[test]
    fn successful_exit_before_app_creation_does_not_retry() {
        let mut attempts = 0;
        run_with_fallback(true, None, |_, _| {
            attempts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 1);
    }
}
