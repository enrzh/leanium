//! Runs a script without a window, at the pace of a 60 Hz display.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::browser::{Browser, Options};
use crate::script::{Command, Runner, Step};

/// Before a frame is due, the loop is awake for this long. Under load, the
/// system wakes a thread without a window up to 10 ms late.
const JITTER: Duration = Duration::from_millis(12);

/// Runs a script in a browser with an imaginary window of `size` CSS px.
pub fn run(
    options: Options,
    size: (u32, u32),
    scale: f32,
    script: Vec<(usize, Command)>,
) -> Result<(), String> {
    let period = Duration::from_micros(16_667);
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let notify = signal.clone();
    let waker = Arc::new(move || {
        *notify.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        notify.1.notify_one();
    });
    let px = |v: u32| (v as f32 * scale).round().max(1.0) as u32;
    let mut size = (px(size.0), px(size.1));
    let mut browser = Browser::new(options, size, scale, waker);
    let mut runner = Runner::new(script);
    let mut frame_due = Instant::now();
    // Like the buffer of a window, it is kept from frame to frame.
    let mut pixels = Vec::new();
    loop {
        let now = Instant::now();
        browser.update(now);
        if browser.needs_frame() && now >= frame_due {
            pixels.resize(size.0 as usize * size.1 as usize, 0);
            browser.draw(&mut pixels, now);
            browser.frame_done(now, Instant::now(), period);
            frame_due = (frame_due + period).max(now + period / 2);
        }
        let step_at = match runner.step(&mut browser, Instant::now(), period)? {
            Step::Done => return Ok(()),
            Step::Resize(w, h) => {
                size = (px(w), px(h));
                browser.resize(size, scale, Instant::now());
                continue;
            }
            Step::Wait(at) => at,
        };
        let frame_at = browser.needs_frame().then_some(frame_due);
        // A moving page is advanced once per frame.
        let wake_at = browser.next_wakeup(now).map(|t| t.max(frame_due));
        let until = [Some(step_at), frame_at, wake_at]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(step_at);
        let mut woken = signal.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*woken {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if browser.moving() || browser.resizing(now) || browser.needs_frame() {
                // Otherwise the lateness of the system would be measured as
                // frames that take too long.
                if left <= JITTER {
                    drop(woken);
                    std::thread::yield_now();
                    woken = signal.0.lock().unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let wait = signal.1.wait_timeout(woken, left - JITTER);
                woken = wait.unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            woken = signal
                .1
                .wait_timeout(woken, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *woken = false;
    }
}
