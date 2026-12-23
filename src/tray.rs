//! System tray (Windows) / menu bar (macOS) icon.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

use crate::bridge::Service;
use crate::paths::{self, APP_NAME};
use crate::{system, updater};

const UPDATE_CHECK: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Ok,
    Waiting,
    Error,
}

/// A small X1 drawing with a coloured status dot.
fn icon_rgba(level: Level, size: u32) -> Vec<u8> {
    let s = size as f32 / 64.0;
    let dot = match level {
        Level::Ok => [60, 200, 90],
        Level::Waiting => [240, 170, 40],
        Level::Error => [220, 60, 60],
    };
    let mut px = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 / s, y as f32 / s);
            let mut c: Option<[u8; 3]> = None;
            if (6.0..58.0).contains(&fx) && (2.0..62.0).contains(&fy) {
                c = Some([30, 30, 30]);
            }
            for i in 0..3 {
                let x0 = 11.0 + i as f32 * 15.0;
                if (x0..x0 + 11.0).contains(&fx) && (8.0..14.0).contains(&fy) {
                    c = Some([200, 210, 255]);
                }
            }
            for row in 0..3 {
                for col in 0..2 {
                    let (cx, cy) = (18.0 + col as f32 * 20.0, 22.0 + row as f32 * 12.0);
                    if (fx - cx).powi(2) + (fy - cy).powi(2) <= 16.0 {
                        c = Some([150, 150, 150]);
                    }
                }
            }
            if (fx - 51.0).powi(2) + (fy - 53.0).powi(2) <= 49.0 {
                c = Some(dot);
            }
            if let Some([r, g, b]) = c {
                let i = ((y * size + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
    }
    px
}

fn icon(level: Level) -> Icon {
    Icon::from_rgba(icon_rgba(level, 64), 64, 64).expect("tray icon")
}

fn describe(service: &Service) -> (Level, String) {
    if let Some(ni) = system::running_ni_service() {
        return (Level::Error, format!("Quit {ni} - it keeps the X1 screens dark"));
    }
    let s = &service.status;
    let x1 = match service.unit_count() {
        0 => return (Level::Waiting, "Waiting for X1 MK3 (HID mode)".into()),
        1 => "X1 connected",
        _ => "2 X1 connected",
    };
    if !s.syndicate_connected() {
        return (Level::Waiting, format!("{x1} - no feedback from Syndicate (OSC on?)"));
    }
    (Level::Ok, format!("{x1} - Syndicate connected"))
}

enum UserEvent {
    Menu(MenuEvent),
    Tick,
    Quit,
}

pub fn run(service: Arc<Service>, quit_requested: Arc<AtomicBool>) {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    }));
    // a background tick refreshes the status every 2 s and notices quit requests
    let proxy = event_loop.create_proxy();
    let quit_flag = quit_requested.clone();
    thread::spawn(move || loop {
        let event = if quit_flag.load(Ordering::Relaxed) { UserEvent::Quit } else { UserEvent::Tick };
        let quitting = matches!(event, UserEvent::Quit);
        if proxy.send_event(event).is_err() || quitting {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    });

    let status_item = MenuItem::new("Starting…", false, None);
    let players_item = MenuItem::new("Players: searching…", false, None);
    let swap_item = MenuItem::new("Swap X1 decks (1/2 ⇄ 3/4)", false, None);
    let open_item = MenuItem::new("Open settings folder", true, None);
    let login_item = CheckMenuItem::new("Start at login", true, system::autostart_enabled(), None);
    let update_item = MenuItem::new("Check for updates", updater::enabled(), None);
    let version_item = MenuItem::new(format!("Version {}", updater::VERSION), false, None);
    let quit_item = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    let _ = menu.append_items(&[
        &status_item,
        &players_item,
        &PredefinedMenuItem::separator(),
        &swap_item,
        &open_item,
        &login_item,
        &PredefinedMenuItem::separator(),
        &update_item,
        &version_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ]);

    let update: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    let checking = Arc::new(AtomicBool::new(false));
    let mut last_check: Option<Instant> = None;
    let mut tray = None;
    let mut level = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let check_updates = |checking: &Arc<AtomicBool>, update: &Arc<Mutex<Option<(String, String)>>>| {
            if checking.swap(true, Ordering::Relaxed) {
                return;
            }
            let (checking, update) = (checking.clone(), update.clone());
            thread::spawn(move || {
                if let Ok(found) = updater::available_update() {
                    *update.lock().unwrap() = found;
                }
                checking.store(false, Ordering::Relaxed);
            });
        };
        match event {
            Event::NewEvents(StartCause::Init) => {
                tray = TrayIconBuilder::new()
                    .with_menu(Box::new(menu.clone()))
                    .with_tooltip(APP_NAME)
                    .with_icon(icon(Level::Waiting))
                    .build()
                    .ok();
            }
            Event::UserEvent(UserEvent::Tick) => {
                let (now, text) = describe(&service);
                status_item.set_text(&text);
                if let Some(t) = &tray {
                    if level != Some(now) {
                        let _ = t.set_icon(Some(icon(now)));
                        level = Some(now);
                    }
                    let _ = t.set_tooltip(Some(format!("{APP_NAME}: {text}")));
                }
                login_item.set_checked(system::autostart_enabled());
                swap_item.set_enabled(service.unit_count() == 2);
                players_item.set_text(match service.players.count() {
                    0 => "Players (StageLinQ): none found".to_string(),
                    1 => "Players (StageLinQ): 1 found".to_string(),
                    n => format!("Players (StageLinQ): {n} found"),
                });
                if updater::enabled() && last_check.is_none_or(|t| t.elapsed() > UPDATE_CHECK) {
                    last_check = Some(Instant::now());
                    check_updates(&checking, &update);
                }
                match &*update.lock().unwrap() {
                    Some((v, _)) => update_item.set_text(format!("Update to {v} (restart)")),
                    None if checking.load(Ordering::Relaxed) => update_item.set_text("Checking for updates…"),
                    None => update_item.set_text("Check for updates"),
                }
            }
            Event::UserEvent(UserEvent::Menu(e)) => {
                if e.id == swap_item.id() {
                    service.swap_units();
                } else if e.id == open_item.id() {
                    system::open_folder(&paths::config_dir());
                } else if e.id == login_item.id() {
                    system::set_autostart(!system::autostart_enabled(), &system::exe_path());
                } else if e.id == update_item.id() {
                    let found = update.lock().unwrap().clone();
                    match found {
                        Some((_, url)) => match updater::apply_update(&url) {
                            Ok(()) => quit_requested.store(true, Ordering::Relaxed),
                            Err(err) => update_item.set_text(format!("Update failed: {err}")),
                        },
                        None => check_updates(&checking, &update),
                    }
                } else if e.id == quit_item.id() {
                    quit_requested.store(true, Ordering::Relaxed);
                }
            }
            Event::UserEvent(UserEvent::Quit) => {
                tray.take();
                service.stop();
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
