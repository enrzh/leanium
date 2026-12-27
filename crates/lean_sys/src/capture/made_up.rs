//! Devices that are none: a camera that sees a bar on its way over a field, and a microphone that hears
//! a tone.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Caught, Fault, Kind, Picture, Tell, Wish, RATE};

/// Between two pictures, and samples of a piece of sound.
const PICTURE: Duration = Duration::from_millis(33);
const PIECE: usize = 480;
/// Of the tone.
const HERTZ: f32 = 440.0;

const CAMERA: &str = "made-up-camera";
const MICROPHONE: &str = "made-up-microphone";

pub(super) fn devices() -> Vec<super::Device> {
    let one = |kind, id: &str, label: &str| super::Device { kind, id: id.into(), label: label.into() };
    vec![one(Kind::Microphone, MICROPHONE, "Made-up microphone"), one(Kind::Camera, CAMERA, "Made-up camera")]
}

pub(super) struct Device(Arc<AtomicBool>);

impl Drop for Device {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn picture((width, height): (u32, u32), count: u32) -> Picture {
    let bar = count.wrapping_mul(4) % width;
    let row: Vec<u8> = (0..width).flat_map(|x| if x.abs_diff(bar) < width / 16 + 1 { [230, 40, 40, 255] } else { [30, 120, 60, 255] }).collect();
    Picture { width, height, pixels: row.repeat(height as usize) }
}

impl Device {
    pub fn start(wish: &Wish, tell: Tell) -> Result<Device, Fault> {
        let own = if wish.kind == Kind::Microphone { MICROPHONE } else { CAMERA };
        if wish.kind != Kind::Screen && wish.device.as_ref().is_some_and(|d| d != own) {
            return Err(Fault::Missing);
        }
        let over = Arc::<AtomicBool>::default();
        let (ends, kind) = (over.clone(), wish.kind);
        // A screen that nobody wants smaller.
        let whole = if kind == Kind::Screen && (wish.size.0 == 0 || wish.size.1 == 0) { (800, 500) } else { wish.size };
        let size = (whole.0.clamp(16, 1920), whole.1.clamp(16, 1080));
        let run = move || {
            let (begun, mut count) = (Instant::now(), 0u32);
            while !ends.load(Ordering::Acquire) {
                let each = if kind != Kind::Microphone {
                    tell.tell(Caught::Picture(Arc::new(picture(size, count))));
                    PICTURE
                } else {
                    let first = count as usize * PIECE;
                    let at = |i: usize| (((first + i) % RATE as usize) as f32 * HERTZ / RATE as f32 * std::f32::consts::TAU).sin() * 0.25;
                    tell.tell(Caught::Sound((0..PIECE).map(at).collect()));
                    Duration::from_millis(10)
                };
                count = count.wrapping_add(1);
                std::thread::sleep((each * count).saturating_sub(begun.elapsed()));
            }
        };
        std::thread::Builder::new().name("made-up".into()).spawn(run).map_err(|_| Fault::Busy)?;
        Ok(Device(over))
    }
}
