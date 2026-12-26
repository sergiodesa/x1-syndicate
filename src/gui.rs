//! The app window, plus a tray (Windows) / menu bar (macOS) icon. Clicking the
//! icon opens the window; closing the window keeps the app running in the tray.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Sense, Stroke, StrokeKind, Vec2};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::bridge::Service;
use crate::paths::{self, APP_NAME};
use crate::settings::Settings;
use crate::{system, updater};

const UPDATE_CHECK: Duration = Duration::from_secs(6 * 3600);
const GREEN: Color32 = Color32::from_rgb(60, 190, 90);
const AMBER: Color32 = Color32::from_rgb(235, 165, 40);
const RED: Color32 = Color32::from_rgb(220, 70, 60);

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Ok,
    Waiting,
    Error,
}

impl Level {
    fn color(self) -> Color32 {
        match self {
            Level::Ok => GREEN,
            Level::Waiting => AMBER,
            Level::Error => RED,
        }
    }
}

/// A small X1 drawing with a coloured status dot (tray and window icon).
fn icon_rgba(dot: Color32, size: u32) -> Vec<u8> {
    let s = size as f32 / 64.0;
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
                c = Some([dot.r(), dot.g(), dot.b()]);
            }
            if let Some([r, g, b]) = c {
                let i = ((y * size + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
    }
    px
}

fn tray_icon_image(level: Level) -> Icon {
    Icon::from_rgba(icon_rgba(level.color(), 64), 64, 64).expect("tray icon")
}

enum TrayAction {
    Show,
    Quit,
}

struct App {
    service: Arc<Service>,
    settings: Settings,
    quit_requested: Arc<AtomicBool>,
    tray: Option<TrayIcon>,
    tray_level: Option<Level>,
    actions: mpsc::Receiver<TrayAction>,
    open_id: tray_icon::menu::MenuId,
    quit_id: tray_icon::menu::MenuId,
    quitting: bool,
    update: Arc<Mutex<Option<(String, String)>>>,
    checking: Arc<AtomicBool>,
    last_check: Option<Instant>,
    update_error: Option<String>,
    ni_service: Option<&'static str>,
    ni_checked: Option<Instant>,
    started: Instant,
    screenshot: Option<String>, // dev aid: X1_SCREENSHOT=<file.ppm> saves the window once
}

/// On Windows the window draws with DirectX 12 only: probing Vulkan can load a
/// broken graphics driver (e.g. a missing iqvk64.dll) and stop the app.
#[cfg(windows)]
fn windows_wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    let mut options = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::egui_wgpu::wgpu::Backends::DX12;
    }
    options
}

pub fn run(service: Arc<Service>, quit_requested: Arc<AtomicBool>, start_hidden: bool, force_opengl: bool) {
    let (service_for_fallback, quit_flag) = (service.clone(), quit_requested.clone());
    let use_directx = cfg!(windows) && !force_opengl;
    log::info!("opening the window ({})", if use_directx { "DirectX 12" } else { "OpenGL" });
    let options = eframe::NativeOptions {
        #[cfg(windows)]
        renderer: if use_directx { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow },
        #[cfg(windows)]
        wgpu_options: windows_wgpu_options(),
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([400.0, 600.0])
            .with_min_inner_size([360.0, 480.0])
            .with_visible(!start_hidden)
            .with_icon(Arc::new(egui::IconData { rgba: icon_rgba(GREEN, 64), width: 64, height: 64 })),
        ..Default::default()
    };
    let result = eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let (tx, rx) = mpsc::channel();
            let open = MenuItem::new(format!("Open {APP_NAME}"), true, None);
            let quit = MenuItem::new("Quit", true, None);
            let menu = Menu::new();
            let _ = menu.append_items(&[&open, &quit]);
            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip(APP_NAME)
                .with_icon(tray_icon_image(Level::Waiting))
                .build()
                .ok();
            let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
            {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        let _ = tx.send(TrayAction::Show);
                        ctx.request_repaint();
                    }
                }));
            }
            {
                let (tx, ctx, open_id, quit_id) = (tx.clone(), ctx.clone(), open_id.clone(), quit_id.clone());
                MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                    if e.id == open_id {
                        let _ = tx.send(TrayAction::Show);
                    } else if e.id == quit_id {
                        let _ = tx.send(TrayAction::Quit);
                    }
                    ctx.request_repaint();
                }));
            }
            // keep `logic` running while hidden: status icon, quit requests
            {
                let ctx = ctx.clone();
                thread::spawn(move || loop {
                    thread::sleep(Duration::from_millis(500));
                    ctx.request_repaint();
                });
            }
            Ok(Box::new(App {
                settings: Settings::load(),
                service,
                quit_requested,
                tray,
                tray_level: None,
                actions: rx,
                open_id,
                quit_id,
                quitting: false,
                update: Arc::new(Mutex::new(None)),
                checking: Arc::new(AtomicBool::new(false)),
                last_check: None,
                update_error: None,
                ni_service: None,
                ni_checked: None,
                started: Instant::now(),
                screenshot: std::env::var("X1_SCREENSHOT").ok(),
            }))
        }),
    );
    if let Err(e) = result {
        // DirectX 12 not available: start again with OpenGL (a window can only be
        // created once per process)
        if use_directx {
            log::error!("DirectX window failed: {e}; restarting with OpenGL");
            service_for_fallback.stop();
            let _ = system::spawn_detached(&system::exe_path(), &["--opengl"]);
            return;
        }
        // keep the controller working even if no window can be opened
        log::error!("window failed: {e}; running without a window (quit from Task Manager or start the app again)");
        while !quit_flag.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        service_for_fallback.stop();
    }
}

impl App {
    fn quit(&mut self, ctx: &egui::Context) {
        if !self.quitting {
            self.quitting = true;
            self.tray.take();
            self.service.stop();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn check_updates(&self) {
        if self.checking.swap(true, Ordering::Relaxed) {
            return;
        }
        let (checking, update) = (self.checking.clone(), self.update.clone());
        thread::spawn(move || {
            if let Ok(found) = updater::available_update() {
                *update.lock().unwrap() = found;
            }
            checking.store(false, Ordering::Relaxed);
        });
    }

    fn status(&self) -> (Level, String) {
        if let Some(ni) = self.ni_service {
            return (Level::Error, format!("Quit {ni}: it keeps the X1 screens dark"));
        }
        if self.service.unit_count() == 0 {
            return (Level::Waiting, "Waiting for X1 MK3 (HID mode)".into());
        }
        if !self.service.status.syndicate_connected() {
            return (Level::Waiting, "No feedback from Syndicate (is OSC on?)".into());
        }
        (Level::Ok, "Connected".into())
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.quit_requested.load(Ordering::Relaxed) {
            self.quit(ctx);
            return;
        }
        while let Ok(action) = self.actions.try_recv() {
            match action {
                TrayAction::Show => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayAction::Quit => {
                    self.quit(ctx);
                    return;
                }
            }
        }
        // closing the window hides it; the app keeps running in the tray
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if self.ni_checked.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.ni_service = system::running_ni_service();
            self.ni_checked = Some(Instant::now());
        }
        let (level, text) = self.status();
        if let Some(tray) = &self.tray {
            if self.tray_level != Some(level) {
                let _ = tray.set_icon(Some(tray_icon_image(level)));
                self.tray_level = Some(level);
            }
            let _ = tray.set_tooltip(Some(format!("{APP_NAME}: {text}")));
        }
        if updater::enabled() && self.last_check.is_none_or(|t| t.elapsed() > UPDATE_CHECK) {
            self.last_check = Some(Instant::now());
            self.check_updates();
        }
        let _ = (&self.open_id, &self.quit_id);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
        if self.started.elapsed() > Duration::from_secs(3) {
            if let Some(path) = self.screenshot.take() {
                ui.ctx().request_screenshot(move |img| {
                    let [w, h] = img.resolution();
                    let mut out = format!("P6 {w} {h} 255\n").into_bytes();
                    for p in img.pixels() {
                        out.extend_from_slice(&[p.r(), p.g(), p.b()]);
                    }
                    let _ = std::fs::write(path, out);
                });
            }
        }
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.contents(ui));
        });
    }
}

fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

fn row(ui: &mut egui::Ui, color: Color32, name: &str, value: impl Into<String>) {
    ui.horizontal(|ui| {
        dot(ui, color);
        ui.label(RichText::new(name).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(value.into());
        });
    });
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title.to_uppercase()).small().strong().color(ui.visuals().weak_text_color()));
    ui.add_space(2.0);
}

impl App {
    fn contents(&mut self, ui: &mut egui::Ui) {
        let service = self.service.clone();
        ui.horizontal(|ui| {
            ui.heading(APP_NAME);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(format!("v{}", updater::VERSION)).weak());
            });
        });
        let (level, text) = self.status();
        if level == Level::Error {
            ui.colored_label(RED, text);
        }

        // ── connections ──
        section(ui, "Connections");
        let decks = service.connected_decks();
        let x1 = match decks.as_slice() {
            [] => "not connected".to_string(),
            [d] => format!("decks {}/{}", d[0], d[1]),
            ds => ds.iter().map(|d| format!("{}/{}", d[0], d[1])).collect::<Vec<_>>().join(" and "),
        };
        row(ui, if decks.is_empty() { AMBER } else { GREEN }, "X1 MK3", x1);
        let syndicate = service.status.syndicate_connected();
        row(ui, if syndicate { GREEN } else { AMBER }, "Syndicate", if syndicate { "connected" } else { "no feedback (OSC on?)" });
        let players = service.players.count();
        row(
            ui,
            if players > 0 { GREEN } else { AMBER },
            "Denon players",
            match players {
                0 => "none found".to_string(),
                1 => "1 found".to_string(),
                n => format!("{n} found"),
            },
        );

        // ── beatmatch ──
        section(ui, "Beatmatch");
        let view = service.beat_view();
        match &view.player {
            None => {
                ui.label(RichText::new("Play a deck on a Denon player to compare tempo and phase.").weak());
            }
            Some(p) => {
                egui::Grid::new("bpm").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                    ui.label(format!("Player {}", p.label));
                    ui.label(RichText::new(format!("{:.2} BPM", p.bpm)).monospace().strong());
                    ui.end_row();
                    ui.label("Syndicate master");
                    match view.master_bpm {
                        Some(b) => {
                            let delta = b - p.bpm;
                            ui.label(RichText::new(format!("{b:.2} BPM  ({}{:.2})", if delta >= 0.0 { "+" } else { "-" }, delta.abs())).monospace());
                        }
                        None => {
                            ui.label("–");
                        }
                    }
                    ui.end_row();
                });
                phase_meter(ui, view.phase_offset);
                // latency between the players' sound and Syndicate's, so "in phase" on the
                // meter means the kicks land together in the room
                let mut offset = service.link.offset_ms();
                let max = crate::link::MAX_OFFSET_MS;
                let response = ui
                    .add(egui::Slider::new(&mut offset, -max..=max).step_by(0.5).suffix(" ms").text("Latency offset"))
                    .on_hover_text("When the kicks sound together but the meter isn't centred, move this until it is. + = Syndicate's sound arrives later than the players'.");
                if response.changed() {
                    service.link.set_offset_ms(offset);
                }
                if response.drag_stopped() || (response.changed() && !response.dragged()) {
                    self.settings.link_offset_ms = service.link.offset_ms();
                    self.settings.save();
                }
                if ui.button("Match Syndicate's BPM").clicked() {
                    service.match_bpm();
                }
            }
        }

        // ── sync ──
        section(ui, "Sync (Ableton Link)");
        let mut on = self.settings.link_sync;
        if ui.checkbox(&mut on, "Lock Syndicate to the Denon players").changed() {
            self.settings.link_sync = on;
            self.settings.save();
            service.link.enabled.store(on, Ordering::Relaxed);
        }
        if on {
            let peers = service.link.peers();
            let (c, t) = match (peers, service.link.locked()) {
                (0, _) => (AMBER, "Waiting for Syndicate: set its clock to Ableton Link".to_string()),
                (_, false) => (AMBER, "Syndicate leads: no player deck is MASTER and playing".to_string()),
                (n, true) => (GREEN, format!("Locked to {} ({n} Link peer{})", view.player.as_ref().map(|p| p.label.as_str()).unwrap_or("player"), if n == 1 { "" } else { "s" })),
            };
            ui.horizontal(|ui| {
                dot(ui, c);
                ui.label(t);
            });
            ui.label(RichText::new("Kicks flam? Turn SHIFT + browse on the X1 (or the Latency offset above) until they merge.").weak().small());
        } else {
            ui.label(RichText::new("When on, Syndicate follows a player deck that is playing and set to MASTER; otherwise it keeps its own tempo. Set Syndicate's clock to Ableton Link once.").weak());
        }

        // ── X1 units ──
        section(ui, "X1 units");
        if ui.add_enabled(decks.len() == 2, egui::Button::new("Swap decks 1/2 and 3/4")).clicked() {
            service.swap_units();
        }

        // ── app ──
        section(ui, "App");
        let mut login = system::autostart_enabled();
        let movable = system::running_from_temporary_location();
        if ui.add_enabled(!movable || login, egui::Checkbox::new(&mut login, "Start at login")).changed() {
            system::set_autostart(login, &system::exe_path());
        }
        if movable {
            ui.colored_label(AMBER, "Move X1 Syndicate to the Applications folder and open it from there to use Start at login and updates.");
        } else if login && !system::autostart_target_exists() {
            ui.colored_label(AMBER, "Start at login points to an old copy of the app: switch it off and on again.");
        }
        ui.horizontal(|ui| {
            if ui.button("Open settings folder").clicked() {
                system::open_folder(&paths::config_dir());
            }
            let found = self.update.lock().unwrap().clone();
            match found {
                Some((v, url)) => {
                    if ui.button(format!("Update to {v} (restart)")).clicked() {
                        match updater::apply_update(&url) {
                            Ok(()) => self.quit_requested.store(true, Ordering::Relaxed),
                            Err(e) => self.update_error = Some(e),
                        }
                    }
                }
                None => {
                    let label = if self.checking.load(Ordering::Relaxed) { "Checking…" } else { "Check for updates" };
                    if ui.add_enabled(updater::enabled(), egui::Button::new(label)).clicked() {
                        self.check_updates();
                    }
                }
            }
        });
        if let Some(e) = &self.update_error {
            ui.colored_label(RED, format!("Update failed: {e}"));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Quit X1 Syndicate").clicked() {
                self.quit_requested.store(true, Ordering::Relaxed);
                ui.ctx().request_repaint();
            }
            ui.label(RichText::new("Closing the window keeps it running in the tray.").weak().small());
        });
    }
}

/// Bar showing Syndicate's beat against the player's: marker right of centre
/// = Syndicate ahead, filled centre = in phase.
fn phase_meter(ui: &mut egui::Ui, offset: Option<f64>) {
    let width = ui.available_width().min(360.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    let p = ui.painter();
    let stroke = Stroke::new(1.0, ui.visuals().widgets.noninteractive.fg_stroke.color);
    p.rect_stroke(rect, 4.0, stroke, StrokeKind::Inside);
    let mid = rect.center().x;
    p.line_segment([egui::pos2(mid, rect.top()), egui::pos2(mid, rect.bottom())], stroke);
    match offset {
        Some(o) if o.abs() < 0.02 => {
            let r = egui::Rect::from_center_size(rect.center(), Vec2::new(24.0, rect.height() - 6.0));
            p.rect_filled(r, 3.0, GREEN);
        }
        Some(o) => {
            let x = mid + (o as f32) * (rect.width() - 8.0);
            let r = egui::Rect::from_center_size(egui::pos2(x, rect.center().y), Vec2::new(6.0, rect.height() - 6.0));
            p.rect_filled(r, 2.0, AMBER);
        }
        None => {}
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new("behind").small().weak());
        ui.add_space((width - 110.0).max(0.0));
        ui.label(RichText::new("ahead").small().weak());
    });
}
