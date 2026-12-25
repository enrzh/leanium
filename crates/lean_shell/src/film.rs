//! The pictures of a player: which one is due at a time. Lives on the player
//! thread of [`media`](crate::media); the clock is that of the sound.

use std::sync::Arc;

use lean_sys::video::{Decoder, Picture};

use crate::mp4::{Track, Video};

/// Longer sides are made smaller by the decoder.
const MAX_SHOWN: u32 = 1920;
/// Samples that one call decodes, and pictures that wait for their time.
const MAX_STEP: usize = 600;
const MAX_WAITING: usize = 16;
const NEAR: f64 = 1e-4;

/// Pixels to put on the page.
pub(crate) struct Frame {
    pub width: u32,
    pub height: u32,
    /// Opaque RGBA.
    pub pixels: Vec<u8>,
}

pub(crate) struct Film {
    bytes: Arc<Vec<u8>>,
    track: Box<Track>,
    decoder: Decoder,
    /// The sample that is decoded next.
    next: usize,
    /// Decoded, by the time they are shown: the one that is due and later ones.
    waiting: Vec<(f64, Picture)>,
    /// The time of the picture given out last.
    given: Option<f64>,
    last: f64,
}

impl Film {
    /// The film of a file, `None` if it has none. An error is what cannot be
    /// shown.
    pub fn open(bytes: &Arc<Vec<u8>>) -> Result<Option<Film>, ()> {
        let track = match crate::mp4::video(bytes) {
            Video::None => return Ok(None),
            Video::Unsupported => return Err(()),
            Video::Track(track) => track,
        };
        let long = track.width.max(track.height).max(1);
        let fit = |side: u32| match long > MAX_SHOWN {
            true => (u64::from(side) * u64::from(MAX_SHOWN) / u64::from(long)).max(1) as u32,
            false => side,
        };
        let sps: Vec<&[u8]> = track.sps.iter().map(Vec::as_slice).collect();
        let pps: Vec<&[u8]> = track.pps.iter().map(Vec::as_slice).collect();
        let decoder = Decoder::open(
            &sps,
            &pps,
            track.length,
            fit(track.width),
            fit(track.height),
        )
        .ok_or(())?;
        Ok(Some(Film {
            bytes: bytes.clone(),
            track,
            decoder,
            next: 0,
            waiting: Vec::new(),
            given: None,
            last: 0.0,
        }))
    }

    pub fn duration(&self) -> f64 {
        self.track.duration
    }

    pub fn size(&self) -> (u32, u32) {
        (self.track.width, self.track.height)
    }

    /// The picture that is due at `time`, if it is another one than before.
    pub fn frame_at(&mut self, time: f64) -> Option<Frame> {
        let time = time.max(0.0) + NEAR;
        // The last place at which decoding for this time can start.
        let start = self
            .track
            .samples
            .iter()
            .rposition(|s| s.key && s.shown <= time)
            .unwrap_or(0);
        if time < self.last || start > self.next {
            self.next = start;
            self.waiting.clear();
        }
        self.last = time;
        // What is shown by now has been decoded by now.
        for _ in 0..MAX_STEP {
            let Some(&sample) = self.track.samples.get(self.next) else {
                break;
            };
            if sample.decoded > time {
                break;
            }
            self.next += 1;
            let data = sample
                .offset
                .checked_add(sample.size)
                .and_then(|end| self.bytes.get(sample.offset..end));
            if let Some(picture) = data.and_then(|data| self.decoder.decode(data)) {
                self.waiting.push((sample.shown, picture));
                self.prune(time);
            }
        }
        let (shown, picture) = self
            .waiting
            .iter()
            .filter(|w| w.0 <= time)
            .max_by(|a, b| a.0.total_cmp(&b.0))?;
        if self.given == Some(*shown) {
            return None;
        }
        let (width, height, pixels) = picture.rgba()?;
        self.given = Some(*shown);
        Some(Frame {
            width,
            height,
            pixels,
        })
    }

    /// Drops what has been overtaken.
    fn prune(&mut self, time: f64) {
        let due = self
            .waiting
            .iter()
            .map(|w| w.0)
            .filter(|&t| t <= time)
            .fold(f64::NEG_INFINITY, f64::max);
        self.waiting.retain(|w| w.0 >= due);
        if self.waiting.len() > MAX_WAITING {
            self.waiting.remove(0);
        }
    }
}
