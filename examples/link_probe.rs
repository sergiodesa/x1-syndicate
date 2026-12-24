//! Joins the Ableton Link session like Syndicate would and prints its tempo and
//! beat, to check that X1 Syndicate drives Link from the Denon players.
//! Run: cargo run --example link_probe
use rusty_link::{AblLink, SessionState};
use std::time::Duration;

fn main() {
    let link = AblLink::new(100.0);
    link.enable(true);
    let mut state = SessionState::new();
    for _ in 0..16 {
        std::thread::sleep(Duration::from_millis(500));
        link.capture_app_session_state(&mut state);
        let now = link.clock_micros();
        println!(
            "peers {}  tempo {:.3}  beat {:.3}  phase {:.3}",
            link.num_peers(),
            state.tempo(),
            state.beat_at_time(now, 4.0),
            state.phase_at_time(now, 4.0)
        );
    }
}
