//! Comparing Syndicate's beat with an external player's (e.g. a Denon SC6000
//! over StageLinQ) for manual beatmatching: BPM difference and beat phase.
//!
//! Both sides report positions a few dozen times a second over the network,
//! so each is extrapolated to "now" with its own BPM before comparing.

use std::collections::HashMap;
use std::time::Instant;

use crate::render::{as_f64, Feedback};

/// The external player we beatmatch against.
#[derive(Clone, Debug)]
pub struct Reference {
    pub label: String, // e.g. "SC6000 D1"
    pub bpm: f64,      // tempo after pitch
    pub beat: f64,     // beat position (beats since track start)
    pub at: Instant,   // when `beat` was measured
}

impl Reference {
    /// Fractional beat position (0..1) now.
    pub fn phase_now(&self) -> f64 {
        let beats = self.beat + self.at.elapsed().as_secs_f64() * self.bpm / 60.0;
        beats.rem_euclid(1.0)
    }
}

/// Syndicate's beat phase (0..1) now, from the first playing deck's position
/// within its bar, plus that deck's BPM.
pub fn syndicate_phase(fb: &Feedback, received: &HashMap<String, Instant>) -> Option<(f64, f64)> {
    for d in 1..=4 {
        let deck = format!("/syndicate/deck/{d}");
        let playing = fb.get(&format!("{deck}/playing")).and_then(|a| a.first()).and_then(as_f64).unwrap_or(0.0) > 0.0;
        if !playing {
            continue;
        }
        let ramp_key = format!("{deck}/barramp");
        let ramp = fb.get(&ramp_key).and_then(|a| a.first()).and_then(as_f64)?;
        let bpm = fb.get(&format!("{deck}/bpm")).and_then(|a| a.first()).and_then(as_f64)?;
        let age = received.get(&ramp_key).map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
        // BarRamp runs 0..1 over a 4-beat bar
        let beats = ramp * 4.0 + age * bpm / 60.0;
        return Some((beats.rem_euclid(1.0), bpm));
    }
    None
}

/// How far Syndicate is ahead (+) or behind (-) the reference, in beats, -0.5..0.5.
pub fn phase_offset(syndicate: f64, reference: f64) -> f64 {
    (syndicate - reference + 0.5).rem_euclid(1.0) - 0.5
}

/// The phase offset as heard: Syndicate's sound reaches you `latency_ms` later
/// than the player's (+), so it must run that much ahead to sound together.
/// Zero means the kicks land together in the room.
pub fn audible_offset(syndicate: f64, reference: f64, latency_ms: f64, bpm: f64) -> f64 {
    phase_offset(syndicate - latency_ms / 1000.0 * bpm / 60.0, reference)
}

#[cfg(test)]
mod tests {
    use super::phase_offset;

    #[test]
    fn latency_moves_the_centre() {
        // at 120 BPM, 50 ms = 0.1 beat: Syndicate 0.1 beat ahead sounds together
        assert!(super::audible_offset(0.6, 0.5, 50.0, 120.0).abs() < 1e-9);
    }

    #[test]
    fn offsets_wrap_to_half_a_beat() {
        assert!((phase_offset(0.10, 0.05) - 0.05).abs() < 1e-9);
        assert!((phase_offset(0.02, 0.98) - 0.04).abs() < 1e-9);
        assert!((phase_offset(0.98, 0.02) + 0.04).abs() < 1e-9);
    }
}
