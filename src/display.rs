//! The five 128x64 monochrome OLEDs of the X1 MK3.
//!
//! Each screen is its own output report and takes a frame as four 265-byte
//! transfers: report id, then x=0, y_page (0/2/4/6), width=128, height_pages=2
//! (u16 little-endian), then 256 bytes = two 8-pixel-tall pages of 128 column
//! bytes (bit 0 = top pixel, 0 = lit).
//!
//! The screens stay dark while NI's NIHardwareAgent / NIHardwareService runs,
//! and writes to report 0xA0 can scramble them until the X1 is replugged, so
//! this module only ever sends frames.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;

use crate::hardware::Output;

pub const WIDTH: u32 = 128;
pub const HEIGHT: u32 = 64;
const BYTES: usize = (WIDTH * HEIGHT / 8) as usize;
const CHUNK_GAP: Duration = Duration::from_millis(2);
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Screen {
    LeftFx,
    Center,
    RightFx,
    LeftLoop,
    RightLoop,
}

impl Screen {
    pub const ALL: [Screen; 5] = [Screen::LeftFx, Screen::Center, Screen::RightFx, Screen::LeftLoop, Screen::RightLoop];

    fn report_id(self) -> u8 {
        match self {
            Screen::LeftFx => 0xE0,
            Screen::Center => 0xE1,
            Screen::RightFx => 0xE2,
            Screen::LeftLoop => 0xE3,
            Screen::RightLoop => 0xE4,
        }
    }
}

/// A 1-bit frame stored directly in the X1's page layout.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pages: [u8; BYTES],
}

impl Default for Frame {
    fn default() -> Self {
        Frame { pages: [0; BYTES] }
    }
}

impl Frame {
    pub fn set(&mut self, x: i32, y: i32, on: bool) {
        if x < 0 || y < 0 || x >= WIDTH as i32 || y >= HEIGHT as i32 {
            return;
        }
        let i = (y as usize / 8) * WIDTH as usize + x as usize;
        let bit = 1 << (y % 8);
        if on {
            self.pages[i] |= bit;
        } else {
            self.pages[i] &= !bit;
        }
    }

    pub fn get(&self, x: i32, y: i32) -> bool {
        if x < 0 || y < 0 || x >= WIDTH as i32 || y >= HEIGHT as i32 {
            return false;
        }
        self.pages[(y as usize / 8) * WIDTH as usize + x as usize] & (1 << (y % 8)) != 0
    }

    fn transfers(&self, report_id: u8) -> Vec<Vec<u8>> {
        (0..8u16)
            .step_by(2)
            .map(|y_page| {
                let mut out = Vec::with_capacity(265);
                out.push(report_id);
                for v in [0u16, y_page, WIDTH as u16, 2] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                let start = y_page as usize * WIDTH as usize;
                out.extend(self.pages[start..start + 2 * WIDTH as usize].iter().map(|b| !b));
                out
            })
            .collect()
    }
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for Frame {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(&mut self, pixels: I) -> Result<(), Self::Error> {
        for Pixel(p, c) in pixels {
            self.set(p.x, p.y, c.is_on());
        }
        Ok(())
    }
}

#[derive(Default)]
struct Queue {
    pending: HashMap<Screen, Frame>,
    sent: HashMap<Screen, Frame>,
    running: bool,
}

/// Keeps the latest frame per screen and sends changed ones from a background
/// thread, so drawing never blocks controller input.
pub struct Displays {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    out: Option<Arc<Output>>,
}

impl Displays {
    pub fn new(out: Arc<Output>) -> Displays {
        let queue = Arc::new((Mutex::new(Queue { running: true, ..Default::default() }), Condvar::new()));
        let (q, o) = (queue.clone(), out.clone());
        thread::Builder::new().name("screens".into()).spawn(move || sender(q, o)).ok();
        Displays { queue, out: Some(out) }
    }

    /// A Displays that only collects frames (for tests).
    #[cfg(test)]
    pub fn test_sink() -> Displays {
        Displays { queue: Arc::new((Mutex::new(Queue::default()), Condvar::new())), out: None }
    }

    #[cfg(test)]
    pub fn take(&mut self, screen: Screen) -> Frame {
        self.queue.0.lock().unwrap().pending.remove(&screen).unwrap_or_default()
    }

    pub fn show(&self, screen: Screen, frame: Frame) {
        let (lock, cv) = &*self.queue;
        let mut q = lock.lock().unwrap();
        if q.sent.get(&screen) == Some(&frame) && !q.pending.contains_key(&screen) {
            return;
        }
        q.pending.insert(screen, frame);
        cv.notify_one();
    }

    pub fn stop(&self) {
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap().running = false;
        cv.notify_one();
    }

    /// Synchronously clear every screen (used when quitting).
    pub fn blank_now(&self) {
        let Some(out) = &self.out else { return };
        let blank = Frame::default();
        for screen in Screen::ALL {
            for t in blank.transfers(screen.report_id()) {
                let _ = out.write(&t);
                thread::sleep(CHUNK_GAP);
            }
        }
    }
}

fn sender(queue: Arc<(Mutex<Queue>, Condvar)>, out: Arc<Output>) {
    let mut last = Instant::now() - MIN_FRAME_INTERVAL;
    loop {
        let frames = {
            let (lock, cv) = &*queue;
            let mut q = lock.lock().unwrap();
            while q.running && q.pending.is_empty() {
                q = cv.wait(q).unwrap();
            }
            if !q.running {
                return;
            }
            std::mem::take(&mut q.pending)
        };
        if let Some(wait) = MIN_FRAME_INTERVAL.checked_sub(last.elapsed()) {
            thread::sleep(wait);
        }
        last = Instant::now();
        for (screen, frame) in frames {
            for t in frame.transfers(screen.report_id()) {
                if out.write(&t).is_err() {
                    return; // device gone; the bridge reconnects
                }
                thread::sleep(CHUNK_GAP);
            }
            queue.0.lock().unwrap().sent.insert(screen, frame);
        }
    }
}
