//! Memory and CPU of animated pictures. Run each case on its own under
//! `/usr/bin/time -l`, which reports instructions and the peak footprint.
//!
//! * `animbench gen DIR` writes `full.gif` (every frame replaces the whole
//!   picture) and `optimized.gif` (every frame is the part that changed) of
//!   480 x 270 and 100 frames of 40 ms.
//! * `animbench ondemand FILE MS` plays MS milliseconds, one call of
//!   `animate` for every frame that comes due, as a page does.
//! * `animbench jump FILE MS` shows the frame that is due MS milliseconds
//!   after the start, in one call (catching up).
//! * `animbench upfront FILE` decodes and composes all frames at once, as
//!   a decoder that hands out a list of frames does.
//! * `animbench idle FILE` adds the file and never shows it.

use image::AnimationDecoder;
use lean_paint::*;
use std::time::{Duration, Instant};

const W: u16 = 480;
const H: u16 = 270;
const FRAMES: usize = 100;

fn background(x: usize, y: usize) -> u8 {
    ((x / 7 + y / 5) % 40) as u8
}

fn square(i: usize) -> (usize, usize) {
    (i * 4 % (W as usize - 60), 20 + (i * 2) % (H as usize - 100))
}

fn gen(dir: &str) {
    let palette: Vec<u8> = (0..64u32).flat_map(|i| [(i * 4) as u8, (255 - i * 3) as u8, (i * 2 + 40) as u8]).collect();
    for (name, optimized) in [("full", false), ("optimized", true)] {
        let mut out = Vec::new();
        let mut e = gif::Encoder::new(&mut out, W, H, &palette).unwrap();
        e.set_repeat(gif::Repeat::Infinite).unwrap();
        for i in 0..FRAMES {
            let (sx, sy) = square(i);
            let (px, py) = if i == 0 { (sx, sy) } else { square(i - 1) };
            // The part that differs from the frame before.
            let (x0, y0, x1, y1) = if optimized && i > 0 {
                let (a, b) = (sx.min(px), sy.min(py));
                (a, b, (sx.max(px) + 60).min(W as usize), (sy.max(py) + 60).min(H as usize))
            } else {
                (0, 0, W as usize, H as usize)
            };
            let mut buffer = Vec::with_capacity((x1 - x0) * (y1 - y0));
            for y in y0..y1 {
                for x in x0..x1 {
                    let inside = x >= sx && x < sx + 60 && y >= sy && y < sy + 60;
                    buffer.push(if inside { 44 + ((x + y + i) % 16) as u8 } else { background(x, y) });
                }
            }
            let frame = gif::Frame {
                left: x0 as u16,
                top: y0 as u16,
                width: (x1 - x0) as u16,
                height: (y1 - y0) as u16,
                delay: 4,
                buffer: buffer.into(),
                ..gif::Frame::default()
            };
            e.write_frame(&frame).unwrap();
        }
        drop(e);
        std::fs::write(format!("{dir}/{name}.gif"), out).unwrap();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    if arg(1) == "gen" {
        return gen(arg(2));
    }
    let file = std::fs::read(arg(2)).unwrap();
    let started = Instant::now();
    match arg(1) {
        "upfront" => {
            let d = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(&file)).unwrap();
            let frames = d.into_frames().collect_frames().unwrap();
            let held: usize = frames.iter().map(|f| f.buffer().as_raw().len()).sum();
            println!("frames {} held {} bytes", frames.len(), held);
        }
        "idle" => {
            let images = ImageStore::default();
            let id = images.add(file).unwrap();
            images.animate(id, Duration::ZERO, None);
            println!("held {}", images.memory_usage().decoded_bytes);
        }
        mode => {
            let ms: u64 = arg(3).parse().unwrap();
            let images = ImageStore::default();
            let id = images.add(file).unwrap();
            let size = Some((f32::from(W), f32::from(H)));
            let mut calls = 0;
            if mode == "jump" {
                images.animate(id, Duration::ZERO, size);
                images.animate(id, Duration::from_millis(ms), size);
                calls = 2;
            } else {
                let mut now = Duration::ZERO;
                let end = Duration::from_millis(ms);
                while now <= end {
                    let step = images.animate(id, now, size);
                    calls += 1;
                    match step.next_due {
                        Some(due) => now = due,
                        None => break,
                    }
                }
            }
            println!("calls {calls} held {} bytes", images.memory_usage().decoded_bytes);
        }
    }
    println!("{:?}", started.elapsed());
}
