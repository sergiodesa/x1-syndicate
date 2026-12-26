//! Draws the five X1 screens from Syndicate's OSC feedback.
//!
//!   left/right FX     mixer channel 1 / 2: the four knob values of the current
//!                     layer, button states and a level meter
//!   center            master BPM, beat clock, SHIFT and deck states
//!   left/right loop   deck 1 / 2: title, BPM + key, remaining time,
//!                     bar.beat, loop and progress

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use embedded_graphics::mono_font::iso_8859_1::{FONT_5X8, FONT_6X12, FONT_6X13_BOLD};
use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle, Triangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use rosc::OscType;

use crate::beatmatch::{self, Reference};
use crate::display::{Displays, Frame, Screen, HEIGHT, WIDTH};
use crate::mapping::Mapping;

const W: i32 = WIDTH as i32;
const H: i32 = HEIGHT as i32;
const SMALL: &MonoFont = &FONT_5X8;
const MED: &MonoFont = &FONT_6X12;
const BIG: &MonoFont = &FONT_6X13_BOLD; // drawn at 2x for large numbers
const ON: BinaryColor = BinaryColor::On;
const OFF: BinaryColor = BinaryColor::Off;

pub type Feedback = HashMap<String, Vec<OscType>>;

/// Controller state the screens reflect.
pub struct View<'a> {
    pub shift: bool,
    pub layer: Option<&'a str>,
    pub knob_pos: &'a HashMap<&'static str, f64>,
    pub picked: &'a HashSet<(&'static str, String)>,
    /// External player to beatmatch against (SC6000 over StageLinQ), if any.
    pub reference: Option<&'a Reference>,
    /// When each feedback address last arrived (for extrapolating positions).
    pub received: &'a HashMap<String, Instant>,
    /// Ableton Link sync, when switched on: Some(true) = Syndicate locked.
    pub link: Option<bool>,
    /// Shown for a moment while the Link offset is being adjusted (ms).
    pub link_offset: Option<f64>,
    /// Latency offset applied to the phase meter (ms, + = Syndicate heard later).
    pub latency_ms: f64,
}

/// "LINK" badge: inverted when Syndicate is locked, outlined "LINK?" while waiting.
fn link_badge(f: &mut Frame, view: &View, x: i32, y: i32) {
    match view.link {
        Some(true) => {
            badge(f, x, y, "LINK", true);
        }
        Some(false) => {
            let w = text_width("LINK?", SMALL) + 3;
            rect(f, x, y, x + w - 1, y + 9, false);
            text(f, "LINK?", SMALL, x + 2, y + 1, Alignment::Left);
        }
        None => {}
    }
}

// ── feedback helpers ─────────────────────────────────────────────────────────
fn arg<'a>(fb: &'a Feedback, address: &str, index: usize) -> Option<&'a OscType> {
    fb.get(&format!("/syndicate{address}").to_lowercase()).and_then(|a| a.get(index))
}

pub fn as_f64(v: &OscType) -> Option<f64> {
    match v {
        OscType::Int(i) => Some(*i as f64),
        OscType::Long(i) => Some(*i as f64),
        OscType::Float(f) => Some(*f as f64),
        OscType::Double(f) => Some(*f),
        OscType::Bool(b) => Some(*b as i32 as f64),
        _ => None,
    }
}

fn num(fb: &Feedback, address: &str, index: usize) -> f64 {
    arg(fb, address, index).and_then(as_f64).unwrap_or(0.0)
}

fn flag(fb: &Feedback, address: &str) -> bool {
    num(fb, address, 0) > 0.0
}

fn text_arg(fb: &Feedback, address: &str, index: usize) -> String {
    match arg(fb, address, index) {
        Some(OscType::String(s)) => s.clone(),
        Some(v) => as_f64(v).map(|f| f.to_string()).unwrap_or_default(),
        None => String::new(),
    }
}

// ── drawing helpers ──────────────────────────────────────────────────────────
fn text(f: &mut Frame, s: &str, font: &MonoFont, x: i32, y: i32, align: Alignment) {
    let style = MonoTextStyle::new(font, ON);
    let ts = TextStyleBuilder::new().alignment(align).baseline(Baseline::Top).build();
    let _ = Text::with_text_style(s, Point::new(x, y), style, ts).draw(f);
}

/// Text at twice the font size (crisp large digits).
fn big_text(f: &mut Frame, s: &str, x: i32, y: i32, align: Alignment) {
    let mut small = Frame::default();
    text(&mut small, s, BIG, 0, 0, Alignment::Left);
    let width = text_width(s, BIG) * 2;
    let x0 = match align {
        Alignment::Left => x,
        Alignment::Center => x - width / 2,
        Alignment::Right => x - width,
    };
    let cell = BIG.character_size;
    for sy in 0..cell.height as i32 {
        for sx in 0..(width / 2) {
            if small.get(sx, sy) {
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    f.set(x0 + sx * 2 + dx, y + sy * 2 + dy, true);
                }
            }
        }
    }
}

fn text_width(s: &str, font: &MonoFont) -> i32 {
    let n = s.chars().count() as i32;
    n * (font.character_size.width as i32 + font.character_spacing as i32)
}

/// Trim to fit `width` pixels, ending in "..." when cut.
fn fit(s: &str, font: &MonoFont, width: i32) -> String {
    if text_width(s, font) <= width {
        return s.to_string();
    }
    let per = font.character_size.width as i32 + font.character_spacing as i32;
    let keep = ((width / per) - 3).max(0) as usize;
    let mut out: String = s.chars().take(keep).collect();
    out.push_str("...");
    out
}

fn rect(f: &mut Frame, x0: i32, y0: i32, x1: i32, y1: i32, fill: bool) {
    let r = Rectangle::with_corners(Point::new(x0, y0), Point::new(x1, y1));
    let style = if fill { PrimitiveStyle::with_fill(ON) } else { PrimitiveStyle::with_stroke(ON, 1) };
    let _ = r.into_styled(style).draw(f);
}

/// Label, drawn inverted (white box, black text) when on. Returns the next x.
fn badge(f: &mut Frame, x: i32, y: i32, label: &str, on: bool) -> i32 {
    let w = text_width(label, SMALL) + 3;
    if on {
        rect(f, x, y, x + w - 1, y + 9, true);
        let style = MonoTextStyle::new(SMALL, OFF);
        let _ = Text::with_baseline(label, Point::new(x + 2, y + 1), style, Baseline::Top).draw(f);
    } else {
        text(f, label, SMALL, x + 2, y + 1, Alignment::Left);
    }
    x + w + 2
}

fn fmt_time(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as i64;
    format!("{}:{:02}", s / 60, s % 60)
}

// ── screens ──────────────────────────────────────────────────────────────────
/// Draw every screen for an X1 controlling `decks` ([1, 2] or [3, 4]).
pub fn draw_all(displays: &Displays, fb: &Feedback, mapping: &Mapping, view: &View, decks: [u8; 2]) {
    displays.show(Screen::LeftLoop, deck_screen(fb, decks[0]));
    displays.show(Screen::RightLoop, deck_screen(fb, decks[1]));
    displays.show(Screen::LeftFx, mixer_screen(fb, mapping, view, "l", decks[0]));
    displays.show(Screen::RightFx, mixer_screen(fb, mapping, view, "r", decks[1]));
    displays.show(Screen::Center, center_screen(fb, view, decks));
}

/// Shown for a moment when an X1 connects, so you can tell the units apart.
pub fn identify(displays: &Displays, decks: [u8; 2]) {
    for screen in Screen::ALL {
        let mut f = Frame::default();
        text(&mut f, "DECKS", SMALL, W / 2, 8, Alignment::Center);
        big_text(&mut f, &format!("{} / {}", decks[0], decks[1]), W / 2, 22, Alignment::Center);
        displays.show(screen, f);
    }
}

fn deck_screen(fb: &Feedback, d: u8) -> Frame {
    let mut f = Frame::default();
    let deck = format!("/deck/{d}");
    if !flag(fb, &format!("{deck}/loaded")) {
        big_text(&mut f, &format!("DECK {d}"), W / 2, 14, Alignment::Center);
        text(&mut f, "empty", SMALL, W / 2, H - 12, Alignment::Center);
        return f;
    }
    let info = format!("{deck}/trackinfo");
    let title = text_arg(fb, &info, 0);
    let key = text_arg(fb, &info, 2);
    let duration = num(fb, &info, 4);
    let bpm = num(fb, &format!("{deck}/bpm"), 0);
    let position = num(fb, &format!("{deck}/position"), 0);
    let progress = num(fb, &format!("{deck}/progress"), 0).clamp(0.0, 1.0);
    let bar = num(fb, &format!("{deck}/transport"), 0) as i64;
    let beat = num(fb, &format!("{deck}/transport"), 1) as i64;
    let playing = flag(fb, &format!("{deck}/playing"));
    let loop_on = flag(fb, &format!("{deck}/loop"));

    text(&mut f, &fit(&title, MED, W), MED, 0, 0, Alignment::Left);
    text(&mut f, &format!("{bpm:.2} BPM"), SMALL, 0, 14, Alignment::Left);
    text(&mut f, &key, SMALL, W, 14, Alignment::Right);
    let remaining = (duration - position).max(0.0);
    big_text(&mut f, &format!("-{}", fmt_time(remaining)), 0, 25, Alignment::Left);
    text(&mut f, &format!("{bar}.{beat}"), MED, W, 26, Alignment::Right);
    if loop_on {
        badge(&mut f, W - 26, 41, "LOOP", true);
    } else if !playing {
        text(&mut f, "PAUSED", SMALL, W, 43, Alignment::Right);
    }
    // progress bar, blinking in the last 30 s
    let y = H - 6;
    rect(&mut f, 0, y, W - 1, H - 1, false);
    let filled = ((W - 2) as f64 * progress) as i32;
    let blink_off = playing && remaining < 30.0 && ((position * 2.0) as i64) % 2 == 1;
    if filled > 0 && !blink_off {
        rect(&mut f, 1, y + 1, filled, H - 2, true);
    }
    f
}

fn knob_label(address: &str) -> String {
    let last = address.rsplit('/').next().unwrap_or("");
    let last = last.rsplit('.').next().unwrap_or(last);
    if address.contains("/Macro/") {
        return format!("M{last}");
    }
    match last.to_lowercase().as_str() {
        "volume" => "VOL".into(),
        "high" => "HI".into(),
        "mid" => "MID".into(),
        "low" => "LOW".into(),
        "trim" => "TRM".into(),
        "cut" => "FLT".into(),
        "res" => "RES".into(),
        "width" => "WID".into(),
        other => other.chars().take(3).collect::<String>().to_uppercase(),
    }
}

fn mixer_screen(fb: &Feedback, mapping: &Mapping, view: &View, side: &str, d: u8) -> Frame {
    let mut f = Frame::default();
    let mode = if view.shift { "SHFT" } else if view.layer == Some("filter") { "FLT" } else { "EQ" };
    text(&mut f, &format!("{d} {mode}"), SMALL, 0, 1, Alignment::Left);
    for i in 0..4 {
        let name = format!("{side}_knob{}", i + 1);
        let ctl = view
            .shift
            .then(|| mapping.controls.get(&format!("shift+{name}")))
            .flatten()
            .or_else(|| view.layer.and_then(|l| mapping.controls.get(&format!("{l}+{name}"))))
            .or_else(|| mapping.controls.get(&name));
        let Some(ctl) = ctl else { continue };
        let val = fb
            .get(&ctl.address.to_lowercase())
            .and_then(|a| a.first())
            .and_then(as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let x0 = 4 + i * 24;
        rect(&mut f, x0, 12, x0 + 14, 44, false);
        if ctl.bipolar {
            // filter: bar grows from the centre line
            let (mid, y) = (28, 44 - (31.0 * val) as i32);
            let _ = Line::new(Point::new(x0, mid), Point::new(x0 + 14, mid))
                .into_styled(PrimitiveStyle::with_stroke(ON, 1))
                .draw(&mut f);
            if y != mid {
                rect(&mut f, x0 + 1, y.min(mid), x0 + 13, y.max(mid), true);
            }
        } else {
            let h = (31.0 * val) as i32;
            if h > 0 {
                rect(&mut f, x0 + 1, 44 - h, x0 + 13, 43, true);
            }
        }
        // knob not taken over yet: arrow at the knob's physical position
        let picked = view.picked.iter().any(|(n, a)| *n == name && *a == ctl.address);
        if let Some(pos) = view.knob_pos.iter().find(|(n, _)| **n == name).map(|(_, p)| *p) {
            if !picked {
                let y = 44 - (31.0 * pos) as i32;
                let _ = Triangle::new(Point::new(x0 + 16, y), Point::new(x0 + 20, y - 3), Point::new(x0 + 20, y + 3))
                    .into_styled(PrimitiveStyle::with_fill(ON))
                    .draw(&mut f);
            }
        }
        text(&mut f, &knob_label(&ctl.address), SMALL, x0 + 7, 47, Alignment::Center);
    }
    // level meter on the right edge
    let meter = num(fb, &format!("/mixer/ch{d}/meter"), 0).clamp(0.0, 1.0);
    rect(&mut f, W - 8, 12, W - 1, 56, false);
    let h = (43.0 * meter) as i32;
    if h > 0 {
        rect(&mut f, W - 7, 56 - h, W - 2, 55, true);
    }
    // round-button states along the top
    let mut x = 32;
    for name in ["Cue", "Mute", "Solo"] {
        x = badge(&mut f, x, 0, &name.to_uppercase(), flag(fb, &format!("/mixer/ch{d}/{name}")));
    }
    f
}

fn center_screen(fb: &Feedback, view: &View, decks: [u8; 2]) -> Frame {
    if let Some(reference) = view.reference {
        return beatmatch_screen(fb, view, reference);
    }
    let mut f = Frame::default();
    let bpm = num(fb, "/header/bpm", 0);
    text(&mut f, "MASTER BPM", SMALL, W / 2, 1, Alignment::Center);
    link_badge(&mut f, view, W - 30, 0);
    big_text(&mut f, &format!("{bpm:.2}"), W / 2, 12, Alignment::Center);
    // beat clock: four dots, the current beat filled
    let beat = num(fb, "/header/clock", 0) as i32;
    for i in 0..4 {
        let style = if i + 1 == beat { PrimitiveStyle::with_fill(ON) } else { PrimitiveStyle::with_stroke(ON, 1) };
        let _ = Circle::new(Point::new(42 + i * 12, 42), 8).into_styled(style).draw(&mut f);
    }
    for (d, x, align) in [(decks[0], 0, Alignment::Left), (decks[1], W, Alignment::Right)] {
        let mut parts = vec![d.to_string(), if flag(fb, &format!("/deck/{d}/playing")) { ">".into() } else { "||".into() }];
        if flag(fb, &format!("/deck/{d}/sync")) {
            parts.push("SYNC".into());
        }
        if d == decks[1] {
            parts.reverse();
        }
        text(&mut f, &parts.join(" "), SMALL, x, H - 9, align);
    }
    if view.shift {
        badge(&mut f, W / 2 - 15, H - 11, "SHIFT", true);
    }
    f
}

/// Centre screen while an external player is found: both BPMs, their
/// difference and a phase meter (marker right = Syndicate ahead).
fn beatmatch_screen(fb: &Feedback, view: &View, reference: &Reference) -> Frame {
    let mut f = Frame::default();
    let bpm = num(fb, "/header/bpm", 0);
    text(&mut f, "MASTER BPM", SMALL, 0, 1, Alignment::Left);
    link_badge(&mut f, view, 60, 0);
    if view.shift {
        badge(&mut f, W - 30, 0, "SHIFT", true);
    }
    big_text(&mut f, &format!("{bpm:.2}"), W / 2, 11, Alignment::Center);
    let delta = bpm - reference.bpm;
    let line = match view.link_offset {
        Some(ms) => format!("LINK OFFSET {ms:+.0} ms"),
        None => format!("{} {:.2}  {}{:.2}", reference.label, reference.bpm, if delta >= 0.0 { "+" } else { "-" }, delta.abs()),
    };
    text(&mut f, &fit(&line, SMALL, W), SMALL, W / 2, 39, Alignment::Center);
    // phase meter: +-half a beat across 120 px
    let (x0, x1, y0, y1) = (4, W - 5, 50, 60);
    rect(&mut f, x0, y0, x1, y1, false);
    let mid = (x0 + x1) / 2;
    match beatmatch::syndicate_phase(fb, view.received) {
        Some((phase, _)) => {
            let _ = Line::new(Point::new(mid, y0 - 2), Point::new(mid, y1 + 2))
                .into_styled(PrimitiveStyle::with_stroke(ON, 1))
                .draw(&mut f);
            let offset = beatmatch::audible_offset(phase, reference.phase_now(), view.latency_ms, reference.bpm);
            if offset.abs() < 0.02 {
                rect(&mut f, mid - 6, y0 + 2, mid + 6, y1 - 2, true); // in phase
            } else {
                let x = mid + (offset * 2.0 * (x1 - x0 - 8) as f64 / 2.0) as i32;
                rect(&mut f, x - 2, y0 + 2, x + 2, y1 - 2, true);
            }
        }
        None => text(&mut f, "play a deck", SMALL, mid, y0 + 2, Alignment::Center),
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping;

    fn fb() -> Feedback {
        let mut fb = Feedback::new();
        let mut put = |k: &str, v: Vec<OscType>| {
            fb.insert(format!("/syndicate{k}"), v);
        };
        put("/deck/1/loaded", vec![OscType::Int(1)]);
        put(
            "/deck/1/trackinfo",
            vec![
                OscType::String("Coração Disguised (Original Mix)".into()),
                OscType::String("Ashes & Algorithms".into()),
                OscType::String("Em".into()),
                OscType::Float(143.0),
                OscType::Float(298.3),
            ],
        );
        put("/deck/1/bpm", vec![OscType::Float(124.37)]);
        put("/deck/1/position", vec![OscType::Float(65.2)]);
        put("/deck/1/progress", vec![OscType::Float(0.22)]);
        put("/deck/1/transport", vec![OscType::Int(17), OscType::Int(3)]);
        put("/deck/1/playing", vec![OscType::Int(1)]);
        put("/deck/1/loop", vec![OscType::Int(1)]);
        put("/deck/1/sync", vec![OscType::Int(1)]);
        put("/header/bpm", vec![OscType::Float(124.37)]);
        put("/header/clock", vec![OscType::Int(2)]);
        put("/mixer/ch1/volume", vec![OscType::Float(0.8)]);
        put("/mixer/ch1/eq/high", vec![OscType::Float(0.5)]);
        put("/mixer/ch1/eq/low", vec![OscType::Float(0.3)]);
        put("/mixer/ch1/meter", vec![OscType::Float(0.7)]);
        put("/mixer/ch1/cue", vec![OscType::Int(1)]);
        put("/mixer/filter2.cut", vec![OscType::Float(0.25)]);
        put("/mixer/filter2.res", vec![OscType::Float(0.5)]);
        fb
    }

    /// Renders every screen into target/screens.pgm for a visual check.
    #[test]
    fn render_preview() {
        let fb = fb();
        let mapping = mapping::defaults();
        let knob_pos = HashMap::from([("r_knob3", 0.85)]);
        let picked = HashSet::new();
        let received = HashMap::new();
        let eq = View { shift: false, layer: None, knob_pos: &knob_pos, picked: &picked, reference: None, received: &received, link: Some(false), link_offset: None, latency_ms: 0.0 };
        let flt = View { shift: false, layer: Some("filter"), knob_pos: &knob_pos, picked: &picked, reference: None, received: &received, link: None, link_offset: None, latency_ms: 0.0 };
        let reference = Reference { label: "SC6000 D1".into(), bpm: 124.35, beat: 0.4, at: Instant::now() };
        let synced = View { shift: true, layer: None, knob_pos: &knob_pos, picked: &picked, reference: Some(&reference), received: &received, link: Some(true), link_offset: Some(12.0), latency_ms: 0.0 };
        let frames = vec![
            mixer_screen(&fb, &mapping, &eq, "l", 1),
            center_screen(&fb, &eq, [1, 2]),
            mixer_screen(&fb, &mapping, &flt, "r", 2),
            deck_screen(&fb, 1),
            beatmatch_screen(&fb, &synced, &reference),
        ];
        // second X1: decks 3/4 and its start-up splash
        let mut fb34 = Feedback::new();
        for (k, v) in &fb {
            fb34.insert(k.replace("/deck/1/", "/deck/3/").replace("/mixer/ch1/", "/mixer/ch3/"), v.clone());
        }
        let m34 = mapping::for_decks(&mapping, [3, 4]);
        let mut splash = Displays::test_sink();
        identify(&splash, [3, 4]);
        let frames: Vec<Frame> = frames
            .into_iter()
            .chain([
                mixer_screen(&fb34, &m34, &eq, "l", 3),
                center_screen(&fb34, &eq, [3, 4]),
                deck_screen(&fb34, 3),
                splash.take(Screen::Center),
            ])
            .collect();
        let (cols, gap) = (3, 4);
        let rows = (frames.len() as i32 + cols - 1) / cols;
        let (w, h) = (cols * (W + gap) + gap, rows * (H + gap) + gap);
        let mut img = vec![60u8; (w * h) as usize];
        for (k, f) in frames.iter().enumerate() {
            let (ox, oy) = (gap + (k as i32 % cols) * (W + gap), gap + (k as i32 / cols) * (H + gap));
            for y in 0..H {
                for x in 0..W {
                    img[((oy + y) * w + ox + x) as usize] = if f.get(x, y) { 235 } else { 0 };
                }
            }
        }
        let mut out = format!("P5 {w} {h} 255\n").into_bytes();
        out.extend(img);
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/target/screens.pgm"), out).unwrap();
    }
}
