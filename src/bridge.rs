//! The X1 MK3 <-> Syndicate bridge: HID controller in, OSC out, OSC feedback
//! back to the LEDs and screens.
//!
//! `Service` finds every connected X1 (up to two) and runs a `Bridge` per unit:
//! the first controls decks 1/2, the second decks 3/4 (remembered per serial
//! number in units.json). Syndicate's feedback arrives once, at the shared `Hub`.

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{debug, error, info, warn};
use rosc::{OscMessage, OscPacket, OscType};
use serde_json::Value;

use crate::beatmatch::{self, Reference};
use crate::link::{self, LinkSync};
use crate::settings::Settings;
use crate::display::Displays;
use crate::hardware::{self, Event, Output};
use crate::mapping::{self, Control, Mapping};
use crate::render::{self, as_f64, Feedback, View};
use crate::stagelinq::{self, Players};

const LED_ON: u8 = 127;
const LED_CUE: u8 = 40;
const LED_DIM: u8 = 8;
const LED_OFF: u8 = 0;
const SCREEN_INTERVAL: Duration = Duration::from_millis(100);
const PICKUP_RANGE: f64 = 0.03; // a knob takes over once it is this close to the value
const LOCAL_VALUE: Duration = Duration::from_millis(500); // trust our own last value this long
const RECONNECT: Duration = Duration::from_secs(2);

/// What the tray shows.
#[derive(Default)]
pub struct Status {
    pub x1_count: AtomicUsize,
    pub last_feedback_ms: AtomicU64,
}

impl Status {
    pub fn syndicate_connected(&self) -> bool {
        now_ms().saturating_sub(self.last_feedback_ms.load(Ordering::Relaxed)) < 3000
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Controller state that buttons, knobs and the screens share.
#[derive(Default)]
struct Ui {
    shift: bool,
    layer: Option<String>,
    held: HashSet<&'static str>,
    knob_pos: HashMap<&'static str, f64>,
    picked: HashSet<(&'static str, String)>,
    state: HashMap<String, f64>,         // our idea of switch / value states, by address
    sent_at: HashMap<String, Instant>,   // when we last set an address ourselves
    nudge_gen: HashMap<String, u64>,     // newest nudge per address
    offset_shown: Option<Instant>,       // when the Link offset was last changed here
}

/// State shared by all X1 units: the OSC link to Syndicate and its feedback.
struct Hub {
    socket: UdpSocket,
    target: SocketAddr,
    feedback: Mutex<Feedback>,
    received: Mutex<HashMap<String, Instant>>, // when each feedback address last arrived
    reference: Arc<Mutex<Option<Reference>>>,  // external player (StageLinQ), if found
    status: Arc<Status>,
    link: Arc<LinkSync>,
    units: Mutex<Vec<Weak<Bridge>>>,
}

/// One connected X1 MK3.
struct Bridge {
    hub: Arc<Hub>,
    mapping: Mapping,  // already shifted to this unit's decks
    decks: [u8; 2],    // [1, 2] or [3, 4]
    started: Instant,
    out: Arc<Output>,
    displays: Displays,
    ui: Mutex<Ui>,
    led_for: HashMap<String, Vec<String>>, // lower-case feedback address -> buttons
    stop: Arc<AtomicBool>,
}

const IDENTIFY: Duration = Duration::from_secs(2); // show "DECKS 1 / 2" this long at start

fn to_osc(v: &Value) -> OscType {
    match v {
        Value::Number(n) if n.is_i64() => OscType::Int(n.as_i64().unwrap_or(0) as i32),
        Value::Number(n) => OscType::Float(n.as_f64().unwrap_or(0.0) as f32),
        Value::Bool(b) => OscType::Int(*b as i32),
        other => OscType::String(other.as_str().unwrap_or_default().to_string()),
    }
}

impl Hub {
    fn send(&self, address: &str, args: Vec<OscType>) {
        debug!("-> {address} {args:?}");
        let packet = OscPacket::Message(OscMessage { addr: address.to_string(), args });
        if let Ok(bytes) = rosc::encoder::encode(&packet) {
            let _ = self.socket.send_to(&bytes, self.target);
        }
    }

    fn on_message(&self, msg: OscMessage) {
        let key = msg.addr.to_lowercase();
        self.status.last_feedback_ms.store(now_ms(), Ordering::Relaxed);
        let value = msg.args.last().and_then(as_f64);
        {
            let mut fb = self.feedback.lock().unwrap();
            if !fb.contains_key(&key) {
                debug!("<- {} {:?}", msg.addr, msg.args);
            }
            fb.insert(key.clone(), msg.args);
        }
        self.received.lock().unwrap().insert(key.clone(), Instant::now());
        if let Some(v) = value {
            let units: Vec<Arc<Bridge>> = self.units.lock().unwrap().iter().filter_map(Weak::upgrade).collect();
            for unit in units {
                unit.on_feedback(&key, v);
            }
        }
    }

    fn on_packet(&self, packet: OscPacket) {
        match packet {
            OscPacket::Message(m) => self.on_message(m),
            OscPacket::Bundle(b) => b.content.into_iter().for_each(|p| self.on_packet(p)),
        }
    }

    fn feedback_loop(&self, socket: UdpSocket, stop: &AtomicBool) {
        let mut buf = [0u8; 65536];
        while !stop.load(Ordering::Relaxed) {
            if let Ok((n, _)) = socket.recv_from(&mut buf) {
                if let Ok((_, packet)) = rosc::decoder::decode_udp(&buf[..n]) {
                    self.on_packet(packet);
                }
            }
        }
    }
}

impl Bridge {
    fn send(&self, address: &str, args: Vec<OscType>) {
        self.hub.send(address, args);
    }

    fn lookup(&self, ui: &Ui, name: &str) -> Option<Control> {
        let c = &self.mapping.controls;
        if ui.shift {
            if let Some(ctl) = c.get(&format!("shift+{name}")) {
                return Some(ctl.clone());
            }
        }
        if let Some(layer) = &ui.layer {
            if let Some(ctl) = c.get(&format!("{layer}+{name}")) {
                return Some(ctl.clone());
            }
        }
        c.get(name).cloned()
    }

    fn feedback_value(&self, address: &str) -> Option<f64> {
        self.hub.feedback.lock().unwrap().get(&address.to_lowercase()).and_then(|a| a.first()).and_then(as_f64)
    }

    /// Our own recent value if we just set it, else Syndicate's feedback.
    fn current(&self, ui: &Ui, address: &str, default: f64) -> f64 {
        let recent = ui.sent_at.get(address).is_some_and(|t| t.elapsed() < LOCAL_VALUE);
        if recent {
            if let Some(v) = ui.state.get(address) {
                return *v;
            }
        }
        self.feedback_value(address).or_else(|| ui.state.get(address).copied()).unwrap_or(default)
    }

    fn handle(self: &Arc<Self>, event: Event) {
        let mut ui = self.ui.lock().unwrap();
        if let Event::Button(name, pressed) = event {
            if pressed {
                ui.held.insert(name);
            } else {
                ui.held.remove(name);
            }
            if name == "shift" {
                ui.shift = pressed;
                ui.picked.clear();
                self.out.set_led("shift", if pressed { LED_ON } else { LED_DIM });
                return;
            }
        }
        let name = match event {
            Event::Button(n, _) | Event::Encoder(n, _) | Event::Knob(n, _) => n,
        };
        let Some(ctl) = self.lookup(&ui, name) else { return };
        let addr = ctl.address.as_str();
        match (ctl.kind.as_str(), &event) {
            ("trigger", Event::Button(_, true)) => {
                let args = if ctl.args.is_empty() { vec![OscType::Int(1)] } else { ctl.args.iter().map(to_osc).collect() };
                self.send(addr, args);
            }
            ("momentary", Event::Button(_, p)) => self.send(addr, vec![OscType::Int(*p as i32)]),
            ("toggle", Event::Button(_, true)) => {
                let new = if ui.state.get(addr).copied().unwrap_or(0.0) > 0.0 { 0.0 } else { 1.0 };
                ui.state.insert(addr.to_string(), new);
                self.send(addr, vec![OscType::Int(new as i32)]);
            }
            ("hotcue", Event::Button(_, p)) => {
                self.send(addr, vec![OscType::Int(ctl.cue.unwrap_or(1)), OscType::Int(*p as i32)])
            }
            ("bend", Event::Button(_, p)) => {
                self.send(addr, vec![OscType::Int(if *p { ctl.direction.unwrap_or(1) } else { 0 })])
            }
            ("layer_toggle", Event::Button(_, true)) => {
                let layer = ctl.layer.clone().unwrap_or_default();
                ui.layer = if ui.layer.as_deref() == Some(layer.as_str()) { None } else { Some(layer) };
                ui.picked.clear();
                self.out.set_led(name, if ui.layer.is_some() { LED_ON } else { LED_DIM });
                return;
            }
            ("step", Event::Encoder(_, clicks)) => {
                let scale = ctl.scale.unwrap_or(1.0);
                self.send(addr, vec![OscType::Int((*clicks as f64 * scale) as i32)]);
            }
            ("absolute_step", Event::Encoder(_, clicks)) => {
                // e.g. master BPM: fine steps, bigger when turned fast
                let step = if clicks.abs() == 1 { ctl.step.unwrap_or(0.01) } else { ctl.fast_step.unwrap_or(0.1) };
                let new = (self.current(&ui, addr, 0.0) + *clicks as f64 * step)
                    .clamp(ctl.min.unwrap_or(f64::MIN), ctl.max.unwrap_or(f64::MAX));
                let new = (new * 10000.0).round() / 10000.0;
                ui.state.insert(addr.to_string(), new);
                ui.sent_at.insert(addr.to_string(), Instant::now());
                self.send(addr, vec![OscType::Float(new as f32)]);
            }
            ("nudge", Event::Encoder(_, clicks)) if self.hub.link.enabled.load(Ordering::Relaxed) && self.hub.link.locked() => {
                // with Link locked, a synced deck can't be nudged; shift the Link offset instead
                let step = if clicks.abs() == 1 { 1.0 } else { 5.0 };
                let ms = self.hub.link.adjust_offset_ms(*clicks as f64 * step);
                ui.offset_shown = Some(Instant::now());
                debug!("Link offset {ms:+.1} ms");
            }
            ("nudge", Event::Encoder(_, clicks)) => {
                // each click bends the tempo briefly, like touching a jog wheel
                let gen = ui.nudge_gen.entry(addr.to_string()).or_insert(0);
                *gen += 1;
                let my_gen = *gen;
                self.send(addr, vec![OscType::Int(clicks.signum())]);
                let hold = Duration::from_millis(ctl.pulse_ms.unwrap_or(80) * clicks.unsigned_abs().min(4) as u64);
                let (me, address) = (self.clone(), addr.to_string());
                thread::spawn(move || {
                    thread::sleep(hold);
                    let still_newest = me.ui.lock().unwrap().nudge_gen.get(&address) == Some(&my_gen);
                    if still_newest {
                        me.send(&address, vec![OscType::Int(0)]);
                    }
                });
            }
            ("match_bpm", Event::Button(_, true)) => {
                let found = self.hub.reference.lock().unwrap().as_ref().map(|r| r.bpm);
                if let Some(bpm) = found {
                    let bpm = (bpm * 100.0).round() / 100.0;
                    ui.state.insert(addr.to_string(), bpm);
                    ui.sent_at.insert(addr.to_string(), Instant::now());
                    self.send(addr, vec![OscType::Float(bpm as f32)]);
                    info!("matched master BPM to {bpm:.2}");
                }
            }
            ("value", Event::Knob(_, value)) => {
                if self.knob_takes_over(&mut ui, name, addr, *value) {
                    self.send(addr, vec![OscType::Float(*value as f32)]);
                }
            }
            _ => {}
        }
        if let Event::Button(_, pressed) = event {
            match ctl.kind.as_str() {
                "toggle" => {
                    let on = ui.state.get(addr).copied().unwrap_or(0.0) > 0.0;
                    self.out.set_led(name, if on { LED_ON } else { LED_DIM });
                }
                "hotcue" => {} // drawn by refresh_hotcue_leds
                _ => {
                    let has_feedback = self.hub.feedback.lock().unwrap().contains_key(&ctl.feedback_address().to_lowercase());
                    if !has_feedback {
                        self.out.set_led(name, if pressed { LED_ON } else { LED_DIM });
                    }
                }
            }
        }
    }

    /// Soft takeover: only send once the knob reaches or crosses the control's
    /// current value, so switching layers never makes a value jump.
    fn knob_takes_over(&self, ui: &mut Ui, name: &'static str, address: &str, value: f64) -> bool {
        let prev = ui.knob_pos.insert(name, value);
        let key = (name, address.to_string());
        if ui.picked.contains(&key) {
            return true;
        }
        let Some(current) = self.feedback_value(address) else {
            ui.picked.insert(key); // value unknown: nothing to protect
            return true;
        };
        let crossed = prev.is_some_and(|p| (p - current) * (value - current) <= 0.0);
        if (value - current).abs() <= PICKUP_RANGE || crossed {
            ui.picked.insert(key);
            return true;
        }
        false
    }

    // ── feedback ──────────────────────────────────────────────────────────
    /// A numeric feedback value arrived: light the buttons that follow it.
    fn on_feedback(&self, key: &str, value: f64) {
        let Some(buttons) = self.led_for.get(key) else { return };
        let on = value > 0.0;
        let mut ui = self.ui.lock().unwrap();
        for b in buttons {
            if let Some(ctl) = self.mapping.controls.get(b) {
                ui.state.insert(ctl.address.clone(), on as i32 as f64);
            }
            self.out.set_led(b, if on { LED_ON } else { LED_DIM });
        }
    }

    // ── screens and cue LEDs ──────────────────────────────────────────────
    fn refresh_hotcue_leds(&self, ui: &Ui) {
        let fb = self.hub.feedback.lock().unwrap();
        for (side, d) in [("l", self.decks[0]), ("r", self.decks[1])] {
            let present: HashSet<i64> = fb
                .get(&format!("/syndicate/deck/{d}/cues"))
                .map(|args| args.iter().step_by(2).filter_map(|a| if let OscType::Int(i) = a { Some(*i as i64) } else { None }).collect())
                .unwrap_or_default();
            for i in 1..=4 {
                let name = format!("{side}_hotcue{i}");
                let cue = if ui.shift { i + 4 } else { i };
                let held = ui.held.iter().any(|h| *h == name);
                let level = if held { LED_ON } else if present.contains(&cue) { LED_CUE } else { LED_OFF };
                self.out.set_led(&name, level);
            }
        }
    }

    fn screen_loop(self: Arc<Self>) {
        while !self.stop.load(Ordering::Relaxed) {
            {
                if self.started.elapsed() < IDENTIFY {
                    render::identify(&self.displays, self.decks);
                    thread::sleep(SCREEN_INTERVAL);
                    continue;
                }
                let ui = self.ui.lock().unwrap();
                let reference = self.hub.reference.lock().unwrap().clone();
                let received = self.hub.received.lock().unwrap().clone();
                let view = View {
                    shift: ui.shift,
                    layer: ui.layer.as_deref(),
                    knob_pos: &ui.knob_pos,
                    picked: &ui.picked,
                    reference: reference.as_ref(),
                    received: &received,
                    link: self.hub.link.enabled.load(Ordering::Relaxed).then(|| self.hub.link.peers() > 0 && self.hub.link.locked()),
                    link_offset: ui
                        .offset_shown
                        .filter(|t| t.elapsed() < Duration::from_secs(2))
                        .map(|_| self.hub.link.offset_ms()),
                    latency_ms: self.hub.link.offset_ms(),
                };
                let fb = self.hub.feedback.lock().unwrap();
                render::draw_all(&self.displays, &fb, &self.mapping, &view, self.decks);
                drop(fb);
                self.refresh_hotcue_leds(&ui);
            }
            thread::sleep(SCREEN_INTERVAL);
        }
    }
}

/// Run one X1 unit until `stop` is set or it is unplugged.
fn run_unit(hub: &Arc<Hub>, path: &std::ffi::CStr, mapping: Mapping, decks: [u8; 2], stop: &Arc<AtomicBool>) -> Result<(), String> {
    let (mut input, out) = hardware::open_path(path)?;
    let out = Arc::new(out);
    let mut led_for: HashMap<String, Vec<String>> = HashMap::new();
    for (key, ctl) in &mapping.controls {
        if matches!(ctl.kind.as_str(), "toggle" | "momentary" | "trigger") && !key.contains('+') {
            led_for.entry(ctl.feedback_address().to_lowercase()).or_default().push(key.clone());
        }
    }
    let unit_stop = Arc::new(AtomicBool::new(false));
    let bridge = Arc::new(Bridge {
        hub: hub.clone(),
        displays: Displays::new(out.clone()),
        mapping,
        decks,
        started: Instant::now(),
        out: out.clone(),
        ui: Mutex::new(Ui::default()),
        led_for,
        stop: unit_stop.clone(),
    });
    hub.units.lock().unwrap().push(Arc::downgrade(&bridge));
    out.set_all_leds(LED_DIM);
    let screens = {
        let b = bridge.clone();
        thread::spawn(move || b.screen_loop())
    };
    hub.send("/Syndicate/Feedback/Resend", vec![OscType::Int(1)]);
    info!("X1 MK3 connected: decks {}/{}", decks[0], decks[1]);

    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        match input.read_events(50) {
            Ok(events) => events.into_iter().for_each(|e| bridge.handle(e)),
            Err(e) => break Err(e),
        }
    };
    unit_stop.store(true, Ordering::Relaxed);
    let _ = screens.join();
    bridge.displays.stop();
    if result.is_ok() {
        bridge.displays.blank_now();
        out.set_all_leds(LED_OFF);
    }
    hub.units.lock().unwrap().retain(|w| w.upgrade().is_some_and(|b| !Arc::ptr_eq(&b, &bridge)));
    info!("X1 MK3 for decks {}/{} stopped", decks[0], decks[1]);
    result
}

/// Which deck pair each X1 (by serial number) controls: 0 = decks 1/2, 1 = decks 3/4.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Units {
    assignments: HashMap<String, usize>,
}

impl Units {
    fn path() -> PathBuf {
        crate::paths::config_dir().join("units.json")
    }
    fn load() -> Units {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    fn save(&self) {
        if cfg!(test) {
            return;
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), text);
        }
    }
    /// The pair for `serial`, given the pairs already in use: its remembered
    /// pair if free, else the first free one.
    fn pair_for(&mut self, serial: &str, in_use: &HashSet<usize>) -> Option<usize> {
        let pair = match self.assignments.get(serial) {
            Some(p) if !in_use.contains(p) => *p,
            _ => (0..2).find(|p| !in_use.contains(p))?,
        };
        if self.assignments.get(serial) != Some(&pair) {
            self.assignments.insert(serial.to_string(), pair);
            self.save();
        }
        Some(pair)
    }
}

struct Running {
    pair: usize,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

/// Finds X1 units and keeps a bridge running for each (reconnecting after
/// unplugging), plus the shared OSC feedback listener and StageLinQ client.
pub struct Service {
    pub status: Arc<Status>,
    /// The external player to beatmatch against, filled in by the StageLinQ listener.
    pub reference: Arc<Mutex<Option<Reference>>>,
    /// Denon / Engine DJ players found on the network.
    pub players: Arc<Players>,
    /// Ableton Link session that Syndicate can follow (see link.rs).
    pub link: Arc<LinkSync>,
    /// The player deck Syndicate follows over Link (playing and MASTER), if any.
    link_reference: Arc<Mutex<Option<Reference>>>,
    stop: Arc<AtomicBool>,
    running: Arc<Mutex<HashMap<String, Running>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    hub: Mutex<Option<Arc<Hub>>>,
}

/// Live beatmatching numbers for the window.
pub struct BeatView {
    pub player: Option<Reference>,
    pub master_bpm: Option<f64>,
    /// Syndicate ahead (+) / behind (-) the player, in beats.
    pub phase_offset: Option<f64>,
}

impl Service {
    pub fn start(mapping_path: PathBuf) -> Arc<Service> {
        let stop = Arc::new(AtomicBool::new(false));
        let reference = Arc::new(Mutex::new(None));
        let link_reference = Arc::new(Mutex::new(None));
        let settings = Settings::load();
        let service = Arc::new(Service {
            status: Arc::new(Status::default()),
            link: link::start(link_reference.clone(), settings.link_sync, settings.link_offset_ms, stop.clone()),
            link_reference,
            reference,
            players: Arc::new(Players::default()),
            stop,
            running: Arc::new(Mutex::new(HashMap::new())),
            threads: Mutex::new(Vec::new()),
            hub: Mutex::new(None),
        });
        stagelinq::start(
            service.players.clone(),
            service.reference.clone(),
            service.link_reference.clone(),
            service.stop.clone(),
        );
        let s = service.clone();
        let handle = thread::Builder::new()
            .name("units".into())
            .spawn(move || s.supervise(mapping_path))
            .expect("units thread");
        service.threads.lock().unwrap().push(handle);
        service
    }

    fn supervise(self: Arc<Self>, mapping_path: PathBuf) {
        let base = mapping::load(&mapping_path);
        let target = format!("{}:{}", base.osc.host, base.osc.port).parse().expect("OSC address");
        let socket = UdpSocket::bind("127.0.0.1:0").expect("OSC socket");
        let hub = Arc::new(Hub {
            socket,
            target,
            feedback: Mutex::new(Feedback::new()),
            received: Mutex::new(HashMap::new()),
            reference: self.reference.clone(),
            status: self.status.clone(),
            link: self.link.clone(),
            units: Mutex::new(Vec::new()),
        });
        *self.hub.lock().unwrap() = Some(hub.clone());
        // Syndicate's feedback port, shared by every unit
        let fb_port = base.osc.feedback_port;
        {
            let (hub, stop) = (hub.clone(), self.stop.clone());
            let handle = thread::spawn(move || loop {
                match UdpSocket::bind(("127.0.0.1", fb_port)) {
                    Ok(sock) => {
                        sock.set_read_timeout(Some(Duration::from_millis(200))).ok();
                        hub.feedback_loop(sock, &stop);
                        return;
                    }
                    Err(e) => {
                        warn!("feedback port {fb_port} busy ({e}); retrying");
                        for _ in 0..20 {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            });
            self.threads.lock().unwrap().push(handle);
        }

        let mut last_error = String::new();
        while !self.stop.load(Ordering::Relaxed) {
            // forget units whose thread ended (unplugged or reassigned)
            self.running.lock().unwrap().retain(|_, r| !r.done.load(Ordering::Relaxed));
            // during a swap, wait until every unit has stopped before restarting any
            let stopping = self.running.lock().unwrap().values().any(|r| r.stop.load(Ordering::Relaxed));
            let mut units = Units::load();
            match if stopping { Ok(Vec::new()) } else { hardware::list() } {
                Ok(_) if stopping => {}
                Ok(found) if found.is_empty() => {
                    if self.running.lock().unwrap().is_empty() && last_error != "none" {
                        warn!("X1 MK3 not available: not connected (HID mode)");
                        last_error = "none".into();
                    }
                }
                Ok(found) => {
                    last_error.clear();
                    for (serial, path) in found {
                        if self.running.lock().unwrap().contains_key(&serial) {
                            continue;
                        }
                        let in_use: HashSet<usize> = self.running.lock().unwrap().values().map(|r| r.pair).collect();
                        let Some(pair) = units.pair_for(&serial, &in_use) else {
                            if last_error != serial {
                                warn!("more than two X1 MK3 connected; ignoring {serial}");
                                last_error = serial.clone();
                            }
                            continue;
                        };
                        self.spawn_unit(&hub, serial, path, mapping::load(&mapping_path), pair);
                    }
                }
                Err(e) => {
                    if e != last_error {
                        warn!("X1 MK3 not available: {e}");
                        last_error = e;
                    }
                }
            }
            self.status.x1_count.store(self.running.lock().unwrap().len(), Ordering::Relaxed);
            for _ in 0..(RECONNECT.as_millis() / 100) {
                if self.stop.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
        // wait for every unit to blank its screens
        let stops: Vec<Arc<AtomicBool>> = self.running.lock().unwrap().values().map(|r| r.done.clone()).collect();
        let deadline = Instant::now() + Duration::from_secs(3);
        while stops.iter().any(|d| !d.load(Ordering::Relaxed)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn spawn_unit(&self, hub: &Arc<Hub>, serial: String, path: std::ffi::CString, base: Mapping, pair: usize) {
        let decks = if pair == 0 { [1, 2] } else { [3, 4] };
        let mapping = mapping::for_decks(&base, decks);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        self.running.lock().unwrap().insert(serial.clone(), Running { pair, stop: stop.clone(), done: done.clone() });
        let (hub, global_stop) = (hub.clone(), self.stop.clone());
        thread::Builder::new()
            .name(format!("x1-{serial}"))
            .spawn(move || {
                // stop when the app quits or this unit is reassigned
                let either = Arc::new(AtomicBool::new(false));
                let watcher = {
                    let (either, stop, global_stop) = (either.clone(), stop.clone(), global_stop.clone());
                    thread::spawn(move || {
                        while !stop.load(Ordering::Relaxed) && !global_stop.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(50));
                        }
                        either.store(true, Ordering::Relaxed);
                    })
                };
                if let Err(e) = run_unit(&hub, &path, mapping, decks, &either) {
                    warn!("X1 MK3 {serial}: {e}");
                }
                either.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                let _ = watcher.join();
                done.store(true, Ordering::Relaxed);
            })
            .ok();
    }

    /// With two X1s connected, swap which one controls decks 1/2 and 3/4.
    pub fn swap_units(&self) {
        let running = self.running.lock().unwrap();
        if running.len() != 2 {
            return;
        }
        let mut units = Units::load();
        for (serial, r) in running.iter() {
            units.assignments.insert(serial.clone(), 1 - r.pair);
        }
        units.save();
        for r in running.values() {
            r.stop.store(true, Ordering::Relaxed); // the supervisor restarts them on the new decks
        }
        info!("swapped X1 deck assignments");
    }

    /// Which deck pairs are connected, e.g. [[1, 2], [3, 4]].
    pub fn connected_decks(&self) -> Vec<[u8; 2]> {
        let mut pairs: Vec<[u8; 2]> = self
            .running
            .lock()
            .unwrap()
            .values()
            .map(|r| if r.pair == 0 { [1, 2] } else { [3, 4] })
            .collect();
        pairs.sort();
        pairs
    }

    pub fn beat_view(&self) -> BeatView {
        let player = self.reference.lock().unwrap().clone();
        let hub = self.hub.lock().unwrap().clone();
        let (mut master_bpm, mut phase_offset) = (None, None);
        if let Some(hub) = hub {
            let fb = hub.feedback.lock().unwrap();
            master_bpm = fb.get("/syndicate/header/bpm").and_then(|a| a.first()).and_then(as_f64);
            if let Some(p) = &player {
                let received = hub.received.lock().unwrap();
                phase_offset = beatmatch::syndicate_phase(&fb, &received)
                    .map(|(phase, _)| beatmatch::audible_offset(phase, p.phase_now(), self.link.offset_ms(), p.bpm));
            }
        }
        BeatView { player, master_bpm, phase_offset }
    }

    /// Set Syndicate's master BPM to the player's.
    pub fn match_bpm(&self) {
        let bpm = self.reference.lock().unwrap().as_ref().map(|r| (r.bpm * 100.0).round() / 100.0);
        if let (Some(bpm), Some(hub)) = (bpm, self.hub.lock().unwrap().clone()) {
            hub.send("/Syndicate/Header/BPM", vec![OscType::Float(bpm as f32)]);
            info!("matched master BPM to {bpm:.2}");
        }
    }

    pub fn unit_count(&self) -> usize {
        self.status.x1_count.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.lock().unwrap().drain(..) {
            if t.join().is_err() {
                error!("service thread panicked");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(units: &mut Units, order: &[&str]) -> Vec<Option<usize>> {
        let mut in_use = HashSet::new();
        order
            .iter()
            .map(|serial| {
                let p = units.pair_for(serial, &in_use);
                if let Some(p) = p {
                    in_use.insert(p);
                }
                p
            })
            .collect()
    }

    #[test]
    fn units_get_remembered_deck_pairs() {
        let mut units = Units::default();
        units.assignments.insert("B".into(), 0); // B was decks 1/2 last time
        units.assignments.insert("A".into(), 1);
        // plugged in the other way round: each still gets its own pair
        assert_eq!(pairs(&mut units, &["A", "B"]), vec![Some(1), Some(0)]);
        // a new unit takes the free pair; a third one is ignored
        let mut fresh = Units::default();
        assert_eq!(pairs(&mut fresh, &["X", "Y", "Z"]), vec![Some(0), Some(1), None]);
    }
}
