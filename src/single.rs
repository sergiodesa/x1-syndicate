//! Single instance: a newly started app asks the running one to quit and takes
//! over. The running instance listens on a fixed localhost port (the same port
//! and message the earlier Python builds used, so either replaces the other).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use log::{info, warn};

const PORT: u16 = 47391;
const QUIT: &[u8] = b"x1syndicate-quit";

/// Become the only running instance, closing an older one if needed. Calls
/// `on_quit` (from a background thread) when a newer instance starts.
pub fn take_over(on_quit: impl Fn() + Send + 'static) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut asked = false;
    let listener = loop {
        match TcpListener::bind(("127.0.0.1", PORT)) {
            Ok(l) => break Some(l),
            Err(_) => {
                if !asked {
                    asked = ask_quit();
                }
                if Instant::now() > deadline {
                    warn!("another instance did not quit; continuing without the lock");
                    break None;
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    };
    let Some(listener) = listener else { return };
    thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 64];
                let n = conn.read(&mut buf).unwrap_or(0);
                if &buf[..n] == QUIT {
                    info!("another instance started; quitting");
                    on_quit();
                    return;
                }
            }
        })
        .ok();
}

fn ask_quit() -> bool {
    match TcpStream::connect_timeout(&([127, 0, 0, 1], PORT).into(), Duration::from_secs(2)) {
        Ok(mut s) => {
            let _ = s.write_all(QUIT);
            info!("asked the running instance to quit");
            true
        }
        Err(_) => false,
    }
}
