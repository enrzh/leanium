//! The pictures of a player: which one is due at a time. Lives on the player
//! thread of [`media`](crate::media); the clock is that of the sound.

use std::sync::Arc;

use lean_decode::video::{Decoder, Picture};
use lean_sys::video::Coding;

use crate::fmp4::Demuxer;
use crate::mp4::{Track, Video};
use crate::stream::{Stream, PICTURES};

/// Top-level boxes that are looked at, and the bytes of the tables and of one
/// picture.
const MAX_BOXES: usize = 4096;
const MAX_TABLES: usize = 16 << 20;
const MAX_SAMPLE: usize = 16 << 20;
/// A file in fragments is walked through before it plays, so only a small one.
const MAX_FRAGMENTED: usize = 32 << 20;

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
    /// When it is shown, in seconds from the start of the film.
    pub at: f64,
}

pub(crate) struct Film {
    source: Arc<Stream>,
    track: Box<Track>,
    /// The file has a track of sound, whether that can be decoded or not.
    sounds: bool,
    /// Not while the film rests.
    decoder: Option<Decoder>,
    /// There was none to be had after a rest.
    gone: bool,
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
    pub fn open(source: &Arc<Stream>) -> Result<Option<Film>, ()> {
        let found = tables(source);
        if !matches!(found, Ok(Some(_))) {
            source.release(PICTURES);
        }
        let Some((track, sounds)) = found? else {
            return Ok(None);
        };
        let size = (track.width, track.height);
        let decoder = decoder(&track.coding, size).ok_or(())?;
        Ok(Some(Film {
            source: source.clone(),
            track,
            sounds,
            decoder: Some(decoder),
            gone: false,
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

    /// Whether the file says that there is sound, too.
    pub fn has_sound(&self) -> bool {
        self.sounds
    }

    /// Whether the process that decodes it is gone for good.
    pub fn is_lost(&self) -> bool {
        self.gone || self.decoder.as_ref().is_some_and(Decoder::is_lost)
    }

    /// Ends the process that decodes it, for a page that is frozen. The next
    /// picture that is asked for comes from a new one.
    pub fn rest(&mut self) {
        if !self.is_lost() {
            self.decoder = None;
            self.waiting.clear();
            // Any time is before this one, so it begins at a key picture.
            self.last = f64::INFINITY;
        }
    }

    /// The next picture that is asked for is given out also if it is the same: somebody has gone to
    /// where the film rests, and wants to see it.
    pub fn again(&mut self) {
        self.given = None;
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
        if self.decoder.is_none() && !self.gone {
            let size = self.size();
            self.decoder = decoder(&self.track.coding, size);
            self.gone = self.decoder.is_none();
        }
        let decoder = self.decoder.as_mut()?;
        // What is shown by now has been decoded by now.
        for _ in 0..MAX_STEP {
            let Some(&sample) = self.track.samples.get(self.next) else {
                break;
            };
            if sample.decoded > time {
                break;
            }
            self.next += 1;
            let data = (sample.size <= MAX_SAMPLE)
                .then(|| self.source.exact(PICTURES, sample.offset, sample.size))
                .flatten();
            if let Some(picture) = data.and_then(|data| decoder.decode(&data)) {
                self.waiting.push((sample.shown, picture));
                prune(&mut self.waiting, time);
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
            at: *shown,
        })
    }

    /// Bytes that one second takes, about.
    pub fn rate(&self) -> f64 {
        let bytes: usize = self.track.samples.iter().map(|s| s.size).sum();
        bytes as f64 / self.track.duration.max(0.1)
    }
}

/// Drops what has been overtaken.
fn prune(waiting: &mut Vec<(f64, Picture)>, time: f64) {
    let due = waiting
        .iter()
        .map(|w| w.0)
        .filter(|&t| t <= time)
        .fold(f64::NEG_INFINITY, f64::max);
    waiting.retain(|w| w.0 >= due);
    if waiting.len() > MAX_WAITING {
        waiting.remove(0);
    }
}

/// A decoder for pictures of this size, made smaller if they are large.
pub(crate) fn decoder(coding: &Coding, (width, height): (u32, u32)) -> Option<Decoder> {
    let long = width.max(height).max(1);
    let fit = |side: u32| match long > MAX_SHOWN {
        true => (u64::from(side) * u64::from(MAX_SHOWN) / u64::from(long)).max(1) as u32,
        false => side,
    };
    Decoder::open(coding, fit(width), fit(height))
}

/// Where a top-level box is: its kind, its start, the bytes of its head and of
/// all of it.
struct Place {
    kind: [u8; 4],
    at: usize,
    head: usize,
    size: usize,
}

/// The top-level boxes of the file. Only their heads are read.
fn places(source: &Stream) -> impl Iterator<Item = Place> + '_ {
    let len = source.len().unwrap_or(0);
    let mut at = 0;
    std::iter::from_fn(move || {
        if at >= len {
            return None;
        }
        let mut bytes = [0; 16];
        let n = source.read(PICTURES, at, &mut bytes).min(bytes.len());
        let (kind, head, size) = crate::mp4::box_head(&bytes[..n])?;
        let size = size.map_or(len - at, |s| usize::try_from(s).unwrap_or(usize::MAX));
        let place = Place {
            kind,
            at,
            head,
            size: size.min(len - at),
        };
        if size < head {
            return None;
        }
        at = at.saturating_add(size);
        Some(place)
    })
    .take(MAX_BOXES)
}

fn body(source: &Stream, place: &Place) -> Result<Vec<u8>, ()> {
    if place.size > MAX_TABLES || place.size < place.head {
        return Err(());
    }
    let at = place.at.saturating_add(place.head);
    source
        .exact(PICTURES, at, place.size - place.head)
        .ok_or(())
}

/// The pictures of the file, `None` if it has none, and whether it has sound.
fn tables(source: &Stream) -> Result<Option<(Box<Track>, bool)>, ()> {
    let len = source.len().ok_or(())?;
    let mut boxes = places(source);
    if boxes.next().is_none_or(|first| &first.kind != b"ftyp") {
        return Ok(None);
    }
    let Some(moov) = boxes.find(|b| &b.kind == b"moov") else {
        return Ok(None);
    };
    let movie = body(source, &moov)?;
    let sounds = crate::mp4::media_of(&movie, b"soun").is_some();
    match crate::mp4::video_of(&movie, len) {
        Video::None => Ok(None),
        Video::Unsupported => Err(()),
        Video::Track(track) => Ok(Some((track, sounds))),
        Video::Fragmented if len <= MAX_FRAGMENTED => {
            let mut demuxer = Demuxer::new(&movie).ok_or(())?;
            for moof in boxes.filter(|b| &b.kind == b"moof") {
                if !demuxer.push(&body(source, &moof)?, moof.at, len) {
                    return Err(());
                }
            }
            demuxer
                .finish()
                .map(|t| Some((Box::new(t), sounds)))
                .ok_or(())
        }
        Video::Fragmented => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_film_knows_whether_there_is_sound() {
        let files: [(&[u8], bool); 2] = [
            (include_bytes!("../tests/data/red-frag.mp4"), false),
            (include_bytes!("../tests/data/both-frag.mp4"), true),
        ];
        for (file, sounds) in files {
            let stream = Stream::new();
            assert!(stream.start(Some(file.len()), false) && stream.append(0, file));
            stream.finish();
            assert_eq!(tables(&stream).unwrap().unwrap().1, sounds);
        }
    }

    /// Needs the program `leanium-decode`: `cargo build -p lean_decode` first.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_film_goes_on_after_a_rest() {
        let file: &[u8] = include_bytes!("../tests/data/red-frag.mp4");
        let stream = Stream::new();
        assert!(stream.start(Some(file.len()), false) && stream.append(0, file));
        stream.finish();
        let mut film = Film::open(&stream).unwrap().unwrap();
        let later = film.duration() * 0.6;
        assert!(film.frame_at(0.0).is_some() && film.frame_at(later).is_some());
        let given = film.given;
        film.rest();
        assert!(film.decoder.is_none() && film.waiting.is_empty() && !film.is_lost());
        // The same picture is still on the page; an earlier one is not.
        assert!(film.frame_at(later).is_none() && film.given == given);
        film.again();
        assert!(film.frame_at(later).is_some() && film.given == given && film.frame_at(later).is_none());
        assert!(film.decoder.as_ref().unwrap().process().is_some() && !film.is_lost());
        film.rest();
        let first = film.frame_at(0.0).unwrap();
        assert!(
            first.pixels[0] > 200 && first.pixels[1] < 60,
            "it is not red"
        );
    }
}
