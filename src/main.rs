//! X1 Syndicate: a Native Instruments TRAKTOR X1 MK3 (HID mode) driving the
//! Syndicate DJ app over OSC, with LED feedback and all five screens.
//!
//!   x1-syndicate             tray / menu bar app
//!   x1-syndicate --console   log to the terminal, Ctrl-C to quit
//!   --verbose                also log OSC traffic

#![cfg_attr(windows, windows_subsystem = "windows")]

mod beatmatch;
mod bridge;
mod display;
mod gui;
mod hardware;
mod link;
mod mapping;
mod paths;
mod render;
mod settings;
mod single;
mod stagelinq;
mod system;
mod updater;

use std::fs::OpenOptions;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use log::{error, info, LevelFilter};
use simplelog::{CombinedLogger, ConfigBuilder, SharedLogger, TermLogger, TerminalMode, WriteLogger};

fn setup_logging(console: bool, verbose: bool) {
    let level = if verbose { LevelFilter::Debug } else { LevelFilter::Info };
    let config = ConfigBuilder::new().add_filter_allow_str("x1_syndicate").build();
    let path = paths::log_file();
    // keep the log small: start fresh once it passes 1 MB
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    let mut loggers: Vec<Box<dyn SharedLogger>> = Vec::new();
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        loggers.push(WriteLogger::new(level, config.clone(), file));
    }
    if console {
        loggers.push(TermLogger::new(level, config, TerminalMode::Stdout, simplelog::ColorChoice::Auto));
    }
    let _ = CombinedLogger::init(loggers);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let console = args.iter().any(|a| a == "--console");
    let verbose = args.iter().any(|a| a == "--verbose");
    let hidden = args.iter().any(|a| a == "--hidden"); // started at login: tray only
    let opengl = args.iter().any(|a| a == "--opengl"); // DirectX failed on this PC
    setup_logging(console, verbose);
    // record crashes in the log (the Windows app has no console to show them)
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        log::error!("crash: {info}{place}");
        eprintln!("crash: {info}");
    }));
    info!("X1 Syndicate {} starting", updater::VERSION);

    // Close an already running copy first: on Windows its files are locked,
    // which would break updating or reinstalling.
    let quit_requested = Arc::new(AtomicBool::new(false));
    {
        let q = quit_requested.clone();
        single::take_over(move || q.store(true, Ordering::Relaxed));
    }

    if !console {
        if updater::ensure_installed() {
            return;
        }
        match updater::available_update() {
            Ok(Some((version, url))) => {
                info!("updating to {version}");
                match updater::apply_update(&url) {
                    Ok(()) => return,
                    Err(e) => error!("update failed: {e}"),
                }
            }
            Ok(None) => {}
            Err(e) => info!("update check skipped: {e}"),
        }
    }

    let service = bridge::Service::start(paths::mapping_file());
    if console {
        // Ctrl-C ends the process; a newer instance starting sets quit_requested
        while !quit_requested.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        service.stop();
    } else {
        gui::run(service, quit_requested, hidden, opengl);
    }
}
