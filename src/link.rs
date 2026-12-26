//! Turns the SC6000's beat (read over StageLinQ) into an Ableton Link session,
//! so Syndicate, with its clock set to Link, locks tempo and phase to the
//! players with its own engine.
//!
//! While sync is on and a player deck is playing, this peer keeps the session
//! tempo equal to the player's BPM and the session beat equal to the player's
//! beat (4-beat quantum, so bars line up too).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use log::info;
use rusty_link::{AblLink, SessionState};

use crate::beatmatch::Reference;

const QUANTUM: f64 = 4.0;
pub const MAX_OFFSET_MS: f64 = 200.0;
const TICK: Duration = Duration::from_millis(10);
/// Re-align the session beat when it drifts more than this (beats).
const MAX_DRIFT: f64 = 0.004;

/// Shared state the window shows and changes.
pub struct LinkSync {
    pub enabled: AtomicBool,
    offset_us: AtomicU64, // f64 bits, microseconds
    peers: AtomicU64,
    locked: AtomicBool,
}

impl LinkSync {
    pub fn peers(&self) -> u64 {
        self.peers.load(Ordering::Relaxed)
    }
    /// True while the session is following a playing player deck.
    pub fn locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }
    pub fn set_offset_ms(&self, ms: f64) {
        let ms = ms.clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS);
        self.offset_us.store((ms * 1000.0).to_bits(), Ordering::Relaxed);
    }
    pub fn offset_ms(&self) -> f64 {
        self.offset_us() / 1000.0
    }
    /// Change the offset (e.g. from the X1) and remember it.
    pub fn adjust_offset_ms(&self, delta: f64) -> f64 {
        let ms = ((self.offset_ms() + delta) * 10.0).round() / 10.0;
        self.set_offset_ms(ms);
        let mut settings = crate::settings::Settings::load();
        settings.link_offset_ms = self.offset_ms();
        settings.save();
        self.offset_ms()
    }
    fn offset_us(&self) -> f64 {
        f64::from_bits(self.offset_us.load(Ordering::Relaxed))
    }
}

pub fn start(reference: Arc<Mutex<Option<Reference>>>, enabled: bool, offset_ms: f64, stop: Arc<AtomicBool>) -> Arc<LinkSync> {
    let sync = Arc::new(LinkSync {
        enabled: AtomicBool::new(enabled),
        offset_us: AtomicU64::new((offset_ms * 1000.0).to_bits()),
        peers: AtomicU64::new(0),
        locked: AtomicBool::new(false),
    });
    let s = sync.clone();
    thread::Builder::new()
        .name("link".into())
        .spawn(move || {
            let link = AblLink::new(120.0);
            let mut state = SessionState::new();
            let mut was_enabled = false;
            while !stop.load(Ordering::Relaxed) {
                let enabled = s.enabled.load(Ordering::Relaxed);
                if enabled != was_enabled {
                    link.enable(enabled);
                    info!("Ableton Link {}", if enabled { "on" } else { "off" });
                    was_enabled = enabled;
                }
                s.peers.store(if enabled { link.num_peers() } else { 0 }, Ordering::Relaxed);
                let current = reference.lock().unwrap().clone();
                let locked = enabled && current.is_some();
                if s.locked.swap(locked, Ordering::Relaxed) != locked && enabled {
                    match &current {
                        Some(r) => info!("Link following {}", r.label),
                        None => info!("Link: no player deck is MASTER and playing; Syndicate keeps its own tempo"),
                    }
                }
                if let (true, Some(r)) = (locked, current) {
                    let now = link.clock_micros();
                    link.capture_app_session_state(&mut state);
                    if (state.tempo() - r.bpm).abs() > 1e-4 {
                        state.set_tempo(r.bpm, now);
                    }
                    // the player's beat now, shifted by the latency offset
                    let player_beat = r.beat
                        + (r.at.elapsed().as_secs_f64() + s.offset_us() / 1e6) * r.bpm / 60.0;
                    let session_beat = state.beat_at_time(now, QUANTUM);
                    let drift = (player_beat - session_beat + QUANTUM / 2.0).rem_euclid(QUANTUM) - QUANTUM / 2.0;
                    if drift.abs() > MAX_DRIFT {
                        state.force_beat_at_time(player_beat, now, QUANTUM);
                    }
                    link.commit_app_session_state(&state);
                }
                thread::sleep(TICK);
            }
            link.enable(false);
        })
        .ok();
    sync
}
