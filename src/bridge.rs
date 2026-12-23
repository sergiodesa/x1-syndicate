//! The X1 MK3 <-> Syndicate bridge: HID controller in, OSC out, OSC feedback
//! back to the LEDs and screens. `Service` keeps it running and reconnects.

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{debug, error, info, warn};
use rosc::{OscMessage, OscPacket, OscType};
use serde_json::Value;

use crate::beatmatch::Reference;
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
    pub x1_connected: AtomicBool,
    pub last_feedback_ms: AtomicU64,
    pub error: Mutex<String>,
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
}

struct Bridge {
    mapping: Mapping,
    socket: UdpSocket,
    target: SocketAddr,
    out: Arc<Output>,
    displays: Displays,
    feedback: Mutex<Feedback>,
    received: Mutex<HashMap<String, Instant>>, // when each feedback address last arrived
    reference: Arc<Mutex<Option<Reference>>>,  // external player (StageLinQ), if found
    ui: Mutex<Ui>,
    led_for: HashMap<String, Vec<String>>, // lower-case feedback address -> buttons
    status: Arc<Status>,
    stop: Arc<AtomicBool>,
}

fn to_osc(v: &Value) -> OscType {
    match v {
        Value::Number(n) if n.is_i64() => OscType::Int(n.as_i64().unwrap_or(0) as i32),
        Value::Number(n) => OscType::Float(n.as_f64().unwrap_or(0.0) as f32),
        Value::Bool(b) => OscType::Int(*b as i32),
        other => OscType::String(other.as_str().unwrap_or_default().to_string()),
    }
}

impl Bridge {
    fn send(&self, address: &str, args: Vec<OscType>) {
        debug!("-> {address} {args:?}");
        let packet = OscPacket::Message(OscMessage { addr: address.to_string(), args });
        if let Ok(bytes) = rosc::encoder::encode(&packet) {
            let _ = self.socket.send_to(&bytes, self.target);
        }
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
        self.feedback.lock().unwrap().get(&address.to_lowercase()).and_then(|a| a.first()).and_then(as_f64)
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
                let found = self.reference.lock().unwrap().as_ref().map(|r| r.bpm);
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
                    let has_feedback = self.feedback.lock().unwrap().contains_key(&ctl.feedback_address().to_lowercase());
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
        let (Some(v), Some(buttons)) = (value, self.led_for.get(&key)) else { return };
        let on = v > 0.0;
        let mut ui = self.ui.lock().unwrap();
        for b in buttons {
            if let Some(ctl) = self.mapping.controls.get(b) {
                ui.state.insert(ctl.address.clone(), on as i32 as f64);
            }
            self.out.set_led(b, if on { LED_ON } else { LED_DIM });
        }
    }

    fn on_packet(&self, packet: OscPacket) {
        match packet {
            OscPacket::Message(m) => self.on_message(m),
            OscPacket::Bundle(b) => b.content.into_iter().for_each(|p| self.on_packet(p)),
        }
    }

    fn feedback_loop(self: Arc<Self>, socket: UdpSocket) {
        let mut buf = [0u8; 65536];
        while !self.stop.load(Ordering::Relaxed) {
            if let Ok((n, _)) = socket.recv_from(&mut buf) {
                if let Ok((_, packet)) = rosc::decoder::decode_udp(&buf[..n]) {
                    self.on_packet(packet);
                }
            }
        }
    }

    // ── screens and cue LEDs ──────────────────────────────────────────────
    fn refresh_hotcue_leds(&self, ui: &Ui) {
        let fb = self.feedback.lock().unwrap();
        for (side, d) in [("l", 1), ("r", 2)] {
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
                let ui = self.ui.lock().unwrap();
                let reference = self.reference.lock().unwrap().clone();
                let received = self.received.lock().unwrap().clone();
                let view = View {
                    shift: ui.shift,
                    layer: ui.layer.as_deref(),
                    knob_pos: &ui.knob_pos,
                    picked: &ui.picked,
                    reference: reference.as_ref(),
                    received: &received,
                };
                let fb = self.feedback.lock().unwrap();
                render::draw_all(&self.displays, &fb, &self.mapping, &view);
                drop(fb);
                self.refresh_hotcue_leds(&ui);
            }
            thread::sleep(SCREEN_INTERVAL);
        }
    }
}

/// Run one bridge until `stop` is set or the X1 goes away.
fn run_bridge(
    mapping: Mapping,
    status: Arc<Status>,
    reference: Arc<Mutex<Option<Reference>>>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let (mut input, out) = hardware::open()?;
    let out = Arc::new(out);
    let target: SocketAddr = format!("{}:{}", mapping.osc.host, mapping.osc.port).parse().map_err(|e| format!("{e}"))?;
    let fb_socket = UdpSocket::bind(("127.0.0.1", mapping.osc.feedback_port))
        .map_err(|e| format!("feedback port {} busy ({e})", mapping.osc.feedback_port))?;
    fb_socket.set_read_timeout(Some(Duration::from_millis(200))).ok();
    let socket = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;

    let mut led_for: HashMap<String, Vec<String>> = HashMap::new();
    for (key, ctl) in &mapping.controls {
        if matches!(ctl.kind.as_str(), "toggle" | "momentary" | "trigger") && !key.contains('+') {
            led_for.entry(ctl.feedback_address().to_lowercase()).or_default().push(key.clone());
        }
    }
    let run_stop = Arc::new(AtomicBool::new(false));
    let bridge = Arc::new(Bridge {
        displays: Displays::new(out.clone()),
        mapping,
        socket,
        target,
        out: out.clone(),
        feedback: Mutex::new(Feedback::new()),
        received: Mutex::new(HashMap::new()),
        reference,
        ui: Mutex::new(Ui::default()),
        led_for,
        status: status.clone(),
        stop: run_stop.clone(),
    });

    out.set_all_leds(LED_DIM);
    let threads: Vec<JoinHandle<()>> = vec![
        {
            let b = bridge.clone();
            thread::spawn(move || b.feedback_loop(fb_socket))
        },
        {
            let b = bridge.clone();
            thread::spawn(move || b.screen_loop())
        },
    ];
    bridge.send("/Syndicate/Feedback/Resend", vec![OscType::Int(1)]);
    status.x1_connected.store(true, Ordering::Relaxed);
    info!("X1 MK3 connected");

    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        match input.read_events(50) {
            Ok(events) => events.into_iter().for_each(|e| bridge.handle(e)),
            Err(e) => break Err(e),
        }
    };
    status.x1_connected.store(false, Ordering::Relaxed);
    run_stop.store(true, Ordering::Relaxed);
    for t in threads {
        let _ = t.join();
    }
    bridge.displays.stop();
    if result.is_ok() {
        bridge.displays.blank_now();
        out.set_all_leds(LED_OFF);
    }
    result
}

/// Keeps a bridge running in the background, reconnecting whenever the X1 is
/// unplugged or not there yet.
pub struct Service {
    pub status: Arc<Status>,
    /// The external player to beatmatch against, filled in by the StageLinQ listener.
    pub reference: Arc<Mutex<Option<Reference>>>,
    /// Denon / Engine DJ players found on the network.
    pub players: Arc<Players>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Service {
    pub fn start(mapping_path: PathBuf) -> Arc<Service> {
        let service = Arc::new(Service {
            status: Arc::new(Status::default()),
            reference: Arc::new(Mutex::new(None)),
            players: Arc::new(Players::default()),
            stop: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
        });
        stagelinq::start(service.players.clone(), service.reference.clone(), service.stop.clone());
        let s = service.clone();
        let handle = thread::Builder::new()
            .name("bridge".into())
            .spawn(move || {
                while !s.stop.load(Ordering::Relaxed) {
                    let mapping = mapping::load(&mapping_path);
                    match run_bridge(mapping, s.status.clone(), s.reference.clone(), &s.stop) {
                        Ok(()) => s.status.error.lock().unwrap().clear(),
                        Err(e) => {
                            let mut last = s.status.error.lock().unwrap();
                            if *last != e {
                                warn!("X1 MK3 not available: {e}");
                                *last = e;
                            }
                        }
                    }
                    let until = Instant::now() + RECONNECT;
                    while Instant::now() < until && !s.stop.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            })
            .expect("bridge thread");
        *service.thread.lock().unwrap() = Some(handle);
        service
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.lock().unwrap().take() {
            if t.join().is_err() {
                error!("bridge thread panicked");
            }
        }
    }
}
