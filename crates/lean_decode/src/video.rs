//! Films in H.264, VP8, VP9 and AV1. A [`Decoder`] takes the frames of a track one by one, in the
//! order of the file, and gives each its [`Picture`]. Its process is there as
//! long as it or a picture of it: what the next frames build on is only there.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::media::{FilmCodec, News, Order, MAX_CONFIG, MAX_FRAME, MAX_SET, MAX_SETS};
use lean_sys::video::{fits, Coding};
use lean_sys::Decodes;

use crate::client::{lock, Live, CROWDED};

const OPEN: Duration = Duration::from_secs(10);
/// Time for one frame, or for the pixels of one.
const PATIENCE: Duration = Duration::from_secs(5);

/// `None` once the process is lost.
type Process = Arc<Mutex<Option<Live>>>;

/// Does something with the process. If that fails, it is killed.
fn with<T>(process: &Process, work: impl FnOnce(&mut Live) -> Option<T>) -> Option<T> {
    let mut process = lock(process);
    let done = work(process.as_mut()?);
    if done.is_none() {
        *process = None;
    }
    done
}

/// The film of one track.
pub struct Decoder {
    process: Process,
    /// Pixels of a picture at most.
    area: u64,
}

impl Decoder {
    /// For a track that is coded like this. The pictures are given out at
    /// `width` by `height`.
    pub fn open(coding: &Coding, width: u32, height: u32) -> Option<Decoder> {
        if !fits(width, height) {
            return None;
        }
        let sets = |sets: &[Vec<u8>]| {
            sets.len() <= MAX_SETS && sets.iter().all(|s| s.len() <= MAX_SET)
        };
        let order = match coding {
            Coding::Avc { length, sps, pps } if matches!(length, 1 | 2 | 4) && sets(sps) && sets(pps) => {
                Order::Film { sps: sps.clone(), pps: pps.clone(), prefix: *length, width, height }
            }
            Coding::Avc { .. } => return None,
            Coding::Vp8 => Order::Coded { codec: FilmCodec::Vp8, config: Vec::new(), width, height },
            Coding::Vp9 => Order::Coded { codec: FilmCodec::Vp9, config: Vec::new(), width, height },
            Coding::Hevc(config) if config.len() <= MAX_CONFIG => Order::Coded { codec: FilmCodec::Hevc, config: config.clone(), width, height },
            Coding::Hevc(_) => return None,
            Coding::Av1(config) if config.len() <= MAX_CONFIG => Order::Coded { codec: FilmCodec::Av1, config: config.clone(), width, height },
            Coding::Av1(_) => return None,
        };
        let mut live = Live::start(Decodes::Films, CROWDED).ok()?;
        let end = Instant::now() + OPEN;
        live.ask();
        live.send(end, order)?;
        match live.next(end)? {
            News::Done => {}
            _ => return None,
        }
        let area = u64::from(width) * u64::from(height);
        Some(Decoder { process: Arc::new(Mutex::new(Some(live))), area })
    }

    /// Number of the process that decodes it, unless it is lost.
    pub fn process(&self) -> Option<u32> {
        lock(&self.process).as_ref().map(Live::id)
    }

    /// Whether its process has crashed, or was killed for what it did.
    pub fn is_lost(&self) -> bool {
        lock(&self.process).is_none()
    }

    /// The picture of one frame, `None` if it is damaged or the film is lost.
    pub fn decode(&mut self, frame: &[u8]) -> Option<Picture> {
        if frame.is_empty() || frame.len() > MAX_FRAME {
            return None;
        }
        let number = with(&self.process, |live| {
            let end = Instant::now() + PATIENCE;
            let number = live.ask();
            live.send(end, Order::Frame(frame.len() as u32))?;
            live.data(end, frame)?;
            match live.next(end)? {
                News::Done => Some(Some(number)),
                News::Nothing => Some(None),
                _ => None,
            }
        })??;
        Some(Picture { process: self.process.clone(), number, area: self.area })
    }
}

/// A decoded frame. It stays in the other process until its pixels are wanted.
pub struct Picture {
    process: Process,
    number: u64,
    area: u64,
}

impl Picture {
    /// Width, height and opaque RGBA rows from the top.
    pub fn rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        with(&self.process, |live| {
            let end = Instant::now() + PATIENCE;
            live.ask();
            live.send(end, Order::Draw(self.number))?;
            let (width, height) = match live.next(end)? {
                News::Size(width, height) => (width, height),
                News::Nothing => return Some(None),
                _ => return None,
            };
            let area = u64::from(width) * u64::from(height);
            // Not more than was asked for.
            if !fits(width, height) || area > self.area {
                return None;
            }
            let bytes = area as usize * 4;
            let mut out = Vec::new();
            out.try_reserve_exact(bytes).ok()?;
            out.resize(bytes, 0);
            live.pieces(end, &mut out)?.then_some(Some((width, height, out)))
        })?
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // Nobody waits for an answer. If the process is lost, so is the picture.
        with(&self.process, |live| live.send(Instant::now() + PATIENCE, Order::Forget(self.number)));
    }
}
