//! TRAKTOR X1 MK3 in HID mode: input parsing and output reports.
//!
//! Input report 0x01 (25 bytes): id, 48 button bits (bytes 1-6), 4 x 4-bit
//! encoder counters (bytes 7-8), 8 x 12-bit knobs as little-endian u16 (bytes 9-24).
//! LED report 0x80: 49 brightness bytes (0-127). LED slot = button number + 2,
//! except SHIFT (button 0 -> slot 0). Slots 36-48 are the side light strips.

use std::ffi::{CStr, CString};
use std::sync::Mutex;

use hidapi::{HidApi, HidDevice};

pub const VID: u16 = 0x17CC;
pub const PID: u16 = 0x2200;
const N_LEDS: usize = 49;
const KNOB_MAX: f64 = 4095.0;
const KNOB_DEADBAND: i32 = 8;

/// (name, button number = bit index across bytes 1-6)
pub const BUTTONS: &[(&str, u8)] = &[
    ("shift", 0), ("mode", 31),
    ("l_top_left", 29), ("l_top_right", 30),
    ("l_fx1", 27), ("l_fx2", 25), ("l_fx3", 23), ("l_fx4", 21),
    ("l_browse_push", 36), ("l_loop_push", 34),
    ("l_hotcue1", 17), ("l_hotcue2", 18), ("l_hotcue3", 13), ("l_hotcue4", 14),
    ("l_nudge_left", 9), ("l_nudge_right", 10),
    ("l_cue", 5), ("l_rev", 6), ("l_play", 1), ("l_sync", 2),
    ("r_top_left", 32), ("r_top_right", 33),
    ("r_fx1", 28), ("r_fx2", 26), ("r_fx3", 24), ("r_fx4", 22),
    ("r_browse_push", 37), ("r_loop_push", 35),
    ("r_hotcue1", 19), ("r_hotcue2", 20), ("r_hotcue3", 15), ("r_hotcue4", 16),
    ("r_nudge_left", 11), ("r_nudge_right", 12),
    ("r_cue", 7), ("r_rev", 8), ("r_play", 3), ("r_sync", 4),
];
/// Encoder index -> name (its 4-bit counter: byte 7 + i/2, low nibble first).
const ENCODERS: [&str; 4] = ["l_loop", "r_loop", "l_browse", "r_browse"];
/// Knob index -> name (rows 1-4 top to bottom).
const KNOBS: [&str; 8] = ["l_knob4", "r_knob4", "l_knob3", "r_knob3", "l_knob2", "r_knob2", "l_knob1", "r_knob1"];

#[derive(Debug, Clone)]
pub enum Event {
    Button(&'static str, bool),
    Encoder(&'static str, i32),
    Knob(&'static str, f64),
}

fn button_name(n: u8) -> Option<&'static str> {
    BUTTONS.iter().find(|(_, b)| *b == n).map(|(name, _)| *name)
}

pub fn led_slot(button: &str) -> Option<usize> {
    BUTTONS.iter().find(|(name, _)| *name == button).map(|(_, n)| if *n == 0 { 0 } else { *n as usize + 2 })
}

/// Reading half: owned by the bridge's input loop.
pub struct Input {
    reader: HidDevice,
    prev: Option<[u8; 25]>,
    knobs: [Option<i32>; 8],
}

/// Writing half: shared (Arc) by the LED and screen code.
pub struct Output {
    writer: Mutex<HidDevice>,
    leds: Mutex<[u8; N_LEDS]>,
}

/// Every connected X1 MK3 as (serial number, HID path), one entry per unit.
pub fn list() -> Result<Vec<(String, CString)>, String> {
    let api = HidApi::new().map_err(|e| e.to_string())?;
    let mut found: Vec<(String, CString)> = Vec::new();
    for d in api.device_list().filter(|d| d.vendor_id() == VID && d.product_id() == PID) {
        // the X1's controls live on the vendor page; skip other collections if listed
        if d.usage_page() != 0 && d.usage_page() != 0xFF01 {
            continue;
        }
        let serial = d.serial_number().filter(|s| !s.is_empty()).map(String::from)
            .unwrap_or_else(|| d.path().to_string_lossy().into_owned());
        if !found.iter().any(|(s, _)| *s == serial) {
            found.push((serial, d.path().to_owned()));
        }
    }
    found.sort();
    Ok(found)
}

/// Open one X1 by its HID path.
pub fn open_path(path: &CStr) -> Result<(Input, Output), String> {
    let api = HidApi::new().map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    api.set_open_exclusive(false);
    let reader = api.open_path(path).map_err(|e| format!("cannot open X1 MK3 ({e})"))?;
    let writer = api.open_path(path).map_err(|e| e.to_string())?;
    Ok((
        Input { reader, prev: None, knobs: [None; 8] },
        Output { writer: Mutex::new(writer), leds: Mutex::new([0; N_LEDS]) },
    ))
}

impl Input {
    /// Events from the next input report (empty on timeout).
    pub fn read_events(&mut self, timeout_ms: i32) -> Result<Vec<Event>, String> {
        let mut buf = [0u8; 64];
        let n = self.reader.read_timeout(&mut buf, timeout_ms).map_err(|e| format!("X1 MK3 disconnected ({e})"))?;
        if n < 25 || buf[0] != 0x01 {
            return Ok(Vec::new());
        }
        let mut r = [0u8; 25];
        r.copy_from_slice(&buf[..25]);
        // treat every button as released before the first report
        let prev = self.prev.unwrap_or_else(|| {
            let mut p = r;
            p[1..7].fill(0);
            p
        });
        let mut events = Vec::new();
        for byte in 1..7 {
            let diff = r[byte] ^ prev[byte];
            for bit in 0..8 {
                if diff & (1 << bit) != 0 {
                    if let Some(name) = button_name(((byte - 1) * 8 + bit) as u8) {
                        events.push(Event::Button(name, r[byte] & (1 << bit) != 0));
                    }
                }
            }
        }
        for (i, name) in ENCODERS.iter().enumerate() {
            let (byte, shift) = (7 + i / 2, 4 * (i % 2));
            let old = ((prev[byte] >> shift) & 0xF) as i32;
            let new = ((r[byte] >> shift) & 0xF) as i32;
            if old != new {
                events.push(Event::Encoder(name, (new - old + 8).rem_euclid(16) - 8));
            }
        }
        for (i, name) in KNOBS.iter().enumerate() {
            let v = u16::from_le_bytes([r[9 + 2 * i], r[10 + 2 * i]]) as i32;
            match self.knobs[i] {
                None => self.knobs[i] = Some(v),
                Some(last) if (v - last).abs() >= KNOB_DEADBAND || ((v == 0 || v == KNOB_MAX as i32) && v != last) => {
                    events.push(Event::Knob(name, v as f64 / KNOB_MAX));
                    self.knobs[i] = Some(v);
                }
                _ => {}
            }
        }
        self.prev = Some(r);
        Ok(events)
    }
}

impl Output {
    pub fn write(&self, data: &[u8]) -> Result<(), String> {
        let dev = self.writer.lock().unwrap();
        dev.write(data).map(|_| ()).map_err(|e| e.to_string())
    }

    fn flush(&self, leds: &[u8; N_LEDS]) {
        let mut report = Vec::with_capacity(N_LEDS + 1);
        report.push(0x80);
        report.extend_from_slice(leds);
        let _ = self.write(&report);
    }

    pub fn set_led(&self, button: &str, value: u8) {
        let Some(slot) = led_slot(button) else { return };
        let mut leds = self.leds.lock().unwrap();
        let value = value.min(127);
        if leds[slot] != value {
            leds[slot] = value;
            self.flush(&leds);
        }
    }

    pub fn set_all_leds(&self, value: u8) {
        let mut leds = self.leds.lock().unwrap();
        leds.fill(value.min(127));
        self.flush(&leds);
    }
}
