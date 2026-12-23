//! X1 control -> Syndicate OSC mapping, stored as JSON in the settings folder.
//!
//! Control types:
//!   trigger        press sends `args` (default int 1)
//!   momentary      press sends 1, release sends 0
//!   toggle         press flips a 0/1 switch (state follows Syndicate's feedback)
//!   step           encoder sends signed int steps
//!   value          knob sends float 0..1 (with soft takeover)
//!   hotcue         press sends (cue, 1), release sends (cue, 0)
//!   bend           press sends `direction` (-1/+1), release sends 0
//!   absolute_step  encoder moves an absolute value by `step` (`fast_step` when turned fast)
//!   nudge          encoder click bends the tempo briefly (`direction`, then 0)
//!   layer_toggle   press switches the knobs to keys prefixed "<layer>+" and back
//!   match_bpm      press sets `address` (master BPM) to the external player's BPM
//! Keys prefixed "shift+" apply while SHIFT is held, "filter+" while the MODE
//! (≡) button's filter layer is on.

use std::collections::BTreeMap;
use std::path::Path;

use log::info;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 4;
const ROOT: &str = "/Syndicate";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Control {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub address: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cue: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bipolar: bool,
}

impl Control {
    fn new(kind: &str, address: impl Into<String>) -> Self {
        Control { kind: kind.into(), address: address.into(), ..Default::default() }
    }
    fn args(mut self, args: &[i64]) -> Self {
        self.args = args.iter().map(|a| Value::from(*a)).collect();
        self
    }
    /// The address whose feedback drives this control's LED.
    pub fn feedback_address(&self) -> &str {
        self.feedback.as_deref().unwrap_or(&self.address)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Osc {
    pub host: String,
    pub port: u16,
    pub feedback_port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Mapping {
    #[serde(default = "one")]
    pub version: u32,
    pub osc: Osc,
    pub controls: BTreeMap<String, Control>,
}

fn one() -> u32 {
    1
}

pub fn defaults() -> Mapping {
    let mut c = BTreeMap::new();
    let mut put = |k: String, ctl: Control| {
        c.insert(k, ctl);
    };
    for (side, d) in [("l", 1), ("r", 2)] {
        let deck = format!("{ROOT}/Deck/{d}");
        let mix = format!("{ROOT}/Mixer/CH{d}");
        let flt = format!("{ROOT}/Mixer/filter{d}");
        // knobs: volume + EQ ; FILTER layer: cutoff / resonance / width ; SHIFT: trim + FX macros
        put(format!("{side}_knob1"), Control::new("value", format!("{mix}/Volume")));
        put(format!("{side}_knob2"), Control::new("value", format!("{mix}/EQ/High")));
        put(format!("{side}_knob3"), Control::new("value", format!("{mix}/EQ/Mid")));
        put(format!("{side}_knob4"), Control::new("value", format!("{mix}/EQ/Low")));
        put(format!("filter+{side}_knob2"), Control { bipolar: true, ..Control::new("value", format!("{flt}.cut")) });
        put(format!("filter+{side}_knob3"), Control::new("value", format!("{flt}.res")));
        put(format!("filter+{side}_knob4"), Control::new("value", format!("{flt}.width")));
        put(format!("shift+{side}_knob1"), Control::new("value", format!("{mix}/Trim")));
        for i in 2..=4 {
            put(format!("shift+{side}_knob{i}"), Control::new("value", format!("{mix}/FX/Macro/{}", i - 1)));
        }
        // round buttons next to the knobs
        put(format!("{side}_fx1"), Control::new("toggle", format!("{mix}/Cue")));
        put(format!("{side}_fx2"), Control::new("toggle", format!("{mix}/FX")));
        put(format!("{side}_fx3"), Control::new("toggle", format!("{mix}/Mute")));
        put(format!("{side}_fx4"), Control::new("toggle", format!("{mix}/Solo")));
        // top arrows: beat skip ; SHIFT: browser columns
        put(format!("{side}_top_left"), Control::new("trigger", format!("{deck}/SkipBeatBack")));
        put(format!("{side}_top_right"), Control::new("trigger", format!("{deck}/SkipBeatForward")));
        put(format!("shift+{side}_top_left"), Control::new("trigger", format!("{ROOT}/Browser/BrowseLeftRight")).args(&[-1]));
        put(format!("shift+{side}_top_right"), Control::new("trigger", format!("{ROOT}/Browser/BrowseLeftRight")).args(&[1]));
        // browse encoder: list, push loads ; SHIFT: nudge, push enter/back
        put(format!("{side}_browse"), Control::new("step", format!("{ROOT}/Browser/BrowseUpDown")));
        put(format!("shift+{side}_browse"), Control { pulse_ms: Some(80), ..Control::new("nudge", format!("{deck}/PhaseBend")) });
        put(format!("{side}_browse_push"), Control::new("trigger", format!("{ROOT}/Browser/LoadDeck{d}")));
        let nav = if side == "l" { "Enter" } else { "Back" };
        put(format!("shift+{side}_browse_push"), Control::new("trigger", format!("{ROOT}/Browser/Navigation/{nav}")));
        // loop encoder: loop length, push loop on/off ; SHIFT: master BPM, push loop in
        put(format!("{side}_loop"), Control::new("step", format!("{deck}/LoopLength")));
        put(format!("{side}_loop_push"), Control::new("trigger", format!("{deck}/Loop")));
        put(
            format!("shift+{side}_loop"),
            Control {
                step: Some(0.01),
                fast_step: Some(0.1),
                min: Some(20.0),
                max: Some(999.0),
                ..Control::new("absolute_step", format!("{ROOT}/Header/BPM"))
            },
        );
        put(format!("shift+{side}_loop_push"), Control::new("trigger", format!("{deck}/LoopIn")));
        // hot cues 1-4 ; SHIFT: 5-8
        for i in 1..=4 {
            put(format!("{side}_hotcue{i}"), Control { cue: Some(i), ..Control::new("hotcue", format!("{deck}/HotCue")) });
            put(format!("shift+{side}_hotcue{i}"), Control { cue: Some(i + 4), ..Control::new("hotcue", format!("{deck}/HotCue")) });
        }
        // pitch bend while held ; SHIFT: key down/up
        put(format!("{side}_nudge_left"), Control { direction: Some(-1), ..Control::new("bend", format!("{deck}/PhaseBend")) });
        put(format!("{side}_nudge_right"), Control { direction: Some(1), ..Control::new("bend", format!("{deck}/PhaseBend")) });
        put(format!("shift+{side}_nudge_left"), Control::new("trigger", format!("{deck}/PitchDown")));
        put(format!("shift+{side}_nudge_right"), Control::new("trigger", format!("{deck}/PitchUp")));
        // transport
        put(format!("{side}_cue"), Control::new("momentary", format!("{deck}/CueMomentary")));
        put(format!("shift+{side}_cue"), Control::new("momentary", format!("{deck}/CueSlip")));
        put(format!("{side}_rev"), Control::new("momentary", format!("{deck}/Backspin")));
        put(format!("{side}_play"), Control { feedback: Some(format!("{deck}/Playing")), ..Control::new("trigger", format!("{deck}/PlayPause")) });
        put(format!("{side}_sync"), Control { feedback: Some(format!("{deck}/Sync")), ..Control::new("toggle", format!("{deck}/TempoSync")) });
        put(format!("shift+{side}_sync"), Control::new("trigger", format!("{deck}/TempoMaster")));
    }
    put("mode".into(), Control { layer: Some("filter".into()), ..Control::new("layer_toggle", "") });
    // SHIFT + ≡: set the master BPM to the SC6000's (StageLinQ)
    put("shift+mode".into(), Control::new("match_bpm", format!("{ROOT}/Header/BPM")));
    Mapping {
        version: VERSION,
        osc: Osc { host: "127.0.0.1".into(), port: 9090, feedback_port: 9096 },
        controls: c,
    }
}

/// The mapping for an X1 controlling `decks` ([1, 2] or [3, 4]): the stored
/// mapping is written for decks 1/2, so deck, mixer channel, filter and load
/// addresses move up by two for the second unit.
pub fn for_decks(mapping: &Mapping, decks: [u8; 2]) -> Mapping {
    let offset = decks[0].saturating_sub(1);
    if offset == 0 {
        return mapping.clone();
    }
    let mut m = mapping.clone();
    for ctl in m.controls.values_mut() {
        ctl.address = shift_address(&ctl.address, offset);
        ctl.feedback = ctl.feedback.as_deref().map(|f| shift_address(f, offset));
    }
    m
}

/// "/Syndicate/Deck/1/Play" -> "/Syndicate/Deck/3/Play" for offset 2; likewise
/// Mixer/CH<n>, Mixer/filter<n> and Browser/LoadDeck<n>.
pub fn shift_address(address: &str, offset: u8) -> String {
    let mut out = address.to_string();
    for prefix in ["/Deck/", "/Mixer/CH", "/Mixer/filter", "/Browser/LoadDeck"] {
        if let Some(at) = out.find(prefix) {
            let i = at + prefix.len();
            if let Some(d) = out[i..].chars().next().and_then(|c| c.to_digit(10)) {
                let next = out[i + 1..].chars().next();
                if next.is_none_or(|c| !c.is_ascii_digit()) {
                    out.replace_range(i..i + 1, &(d as u8 + offset).to_string());
                }
            }
        }
    }
    out
}

/// Load the mapping, writing the defaults on first run and upgrading older
/// files in place (new controls are added; the user's own assignments stay).
pub fn load(path: &Path) -> Mapping {
    let defaults = defaults();
    let existing = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<Mapping>(&s).ok());
    let Some(mut mapping) = existing else {
        if path.exists() {
            log::warn!("{} is not valid; using the defaults", path.display());
            return defaults;
        }
        save(path, &defaults);
        info!("wrote default mapping to {}", path.display());
        return defaults;
    };
    if mapping.version < VERSION {
        for (key, ctl) in &defaults.controls {
            mapping.controls.entry(key.clone()).or_insert_with(|| ctl.clone());
        }
        if mapping.version < 2 {
            mapping.controls.insert("mode".into(), defaults.controls["mode"].clone());
        }
        if mapping.version < 3 {
            for side in ["l", "r"] {
                for key in [
                    format!("shift+{side}_loop"),
                    format!("shift+{side}_browse"),
                    format!("shift+{side}_top_left"),
                    format!("shift+{side}_top_right"),
                ] {
                    mapping.controls.insert(key.clone(), defaults.controls[&key].clone());
                }
            }
        }
        mapping.version = VERSION;
        save(path, &mapping);
        info!("updated mapping to version {VERSION}");
    }
    mapping
}

fn save(path: &Path, mapping: &Mapping) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(mapping) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_unit_moves_to_decks_3_and_4() {
        assert_eq!(shift_address("/Syndicate/Deck/1/PlayPause", 2), "/Syndicate/Deck/3/PlayPause");
        assert_eq!(shift_address("/Syndicate/Mixer/CH2/EQ/High", 2), "/Syndicate/Mixer/CH4/EQ/High");
        assert_eq!(shift_address("/Syndicate/Mixer/filter1.cut", 2), "/Syndicate/Mixer/filter3.cut");
        assert_eq!(shift_address("/Syndicate/Browser/LoadDeck2", 2), "/Syndicate/Browser/LoadDeck4");
        assert_eq!(shift_address("/Syndicate/Header/BPM", 2), "/Syndicate/Header/BPM");
        assert_eq!(shift_address("/Syndicate/Mixer/CH1/FX/Macro/1", 2), "/Syndicate/Mixer/CH3/FX/Macro/1");
        let m = for_decks(&defaults(), [3, 4]);
        assert_eq!(m.controls["r_play"].address, "/Syndicate/Deck/4/PlayPause");
        assert_eq!(m.controls["r_play"].feedback.as_deref(), Some("/Syndicate/Deck/4/Playing"));
        assert_eq!(m.controls["shift+l_loop"].address, "/Syndicate/Header/BPM");
    }

    #[test]
    fn defaults_round_trip() {
        let text = serde_json::to_string(&defaults()).unwrap();
        let back: Mapping = serde_json::from_str(&text).unwrap();
        assert_eq!(back.controls.len(), defaults().controls.len());
    }

    /// Set X1_MAPPING to an existing mapping file (e.g. one written by the
    /// Python version) to check it still loads.
    #[test]
    fn existing_file_loads() {
        let Ok(path) = std::env::var("X1_MAPPING") else { return };
        let text = std::fs::read_to_string(path).unwrap();
        let m: Mapping = serde_json::from_str(&text).unwrap();
        assert!(m.controls.contains_key("l_play"));
        println!("loaded {} controls, version {}", m.controls.len(), m.version);
    }
}
