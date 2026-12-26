//! Reads what Media Source Extensions are given: initialisation and media
//! segments of fragmented MP4 (the "ISO BMFF Byte Stream Format"), cut into
//! pieces anywhere. Gives out samples as soon as their bytes are here and keeps
//! no more than one unfinished box or sample. Every number comes from the page:
//! all reads are checked.

use std::collections::VecDeque;
use std::sync::Arc;

use lean_sys::aac;

use crate::fmp4::Head;
use crate::mp4::{self, boxes, child, number, number32, Shape};

/// The largest `moov` or `moof` box, and sample.
const MAX_TABLES: usize = 8 << 20;
pub(crate) const MAX_SAMPLE: usize = 16 << 20;
/// Samples of one `moof` box.
const MAX_RUN: usize = 1 << 16;
/// Of a time in microseconds: some thousand years, far from any overflow.
pub(crate) const MAX_TIME: f64 = 1e17;

/// How a track is coded.
#[derive(Debug, PartialEq)]
pub(crate) enum Config {
    Video(Shape),
    Audio(aac::Config),
}

/// The index of a kind of track wherever there is one of each.
pub(crate) const VIDEO: usize = 0;
pub(crate) const AUDIO: usize = 1;

/// One coded sample. Times are in microseconds, as the segment tells them.
pub(crate) struct Sample {
    pub kind: usize,
    pub decoded: i64,
    pub shown: i64,
    pub long: i64,
    /// Decoding can start here.
    pub key: bool,
    pub data: Vec<u8>,
}

pub(crate) enum Event {
    /// An initialisation segment: the duration in seconds, infinite if it does
    /// not say, and the first video and the first audio track.
    Init(f64, [Option<Arc<Config>>; 2]),
    Sample(Sample),
}

struct Track {
    head: Head,
    kind: usize,
    scale: f64,
    /// Seconds that all is shown earlier or later, by the edit list.
    shift: f64,
    /// When the next sample is decoded, if a fragment does not say.
    time: u64,
}

/// A sample whose bytes are still to come, by the distance from its `moof` box.
struct Expected {
    offset: usize,
    size: usize,
    kind: usize,
    decoded: i64,
    shown: i64,
    long: i64,
    key: bool,
}

#[derive(Default)]
pub(crate) struct Parser {
    pending: Vec<u8>,
    tracks: Vec<Track>,
    /// By offset.
    expected: VecDeque<Expected>,
    /// How far from the start of the last `moof` box `pending` begins.
    place: usize,
    /// Bytes to come of a box that is not kept, and whether it is an `mdat`.
    body: Option<(u64, bool)>,
    /// Between a `moof` box and the end of its samples.
    inside: bool,
}

impl Parser {
    /// Bytes that wait for more.
    pub fn held(&self) -> usize {
        self.pending.capacity()
    }

    /// Whether a media segment has begun and not ended.
    pub fn is_inside(&self) -> bool {
        self.inside
    }

    /// Forgets a segment that has not come completely; the tracks stay.
    pub fn reset(&mut self) {
        self.pending = Vec::new();
        self.expected = VecDeque::new();
        (self.body, self.inside, self.place) = (None, false, 0);
    }

    /// Takes the next bytes. `false` if they are damaged or `take` says so.
    pub fn push(&mut self, bytes: Vec<u8>, take: &mut dyn FnMut(Event) -> bool) -> bool {
        if self.pending.is_empty() {
            self.pending = bytes;
        } else {
            if self.pending.try_reserve(bytes.len()).is_err() {
                return false;
            }
            self.pending.extend_from_slice(&bytes);
            drop(bytes);
        }
        let data = std::mem::take(&mut self.pending);
        let mut at = 0;
        let good = loop {
            match self.step(data.get(at..).unwrap_or_default(), take) {
                Some(0) => break true,
                Some(n) => {
                    at = at.saturating_add(n);
                    self.place = self.place.saturating_add(n);
                }
                None => break false,
            }
        };
        // What waits is put into memory of its own size.
        self.pending = match at {
            0 => data,
            _ => data.get(at..).unwrap_or_default().to_vec(),
        };
        good
    }

    /// Does something with the start of `data` and says how many bytes that
    /// took: 0 if there have to be more first, `None` for damage.
    fn step(&mut self, data: &[u8], take: &mut dyn FnMut(Event) -> bool) -> Option<usize> {
        if data.is_empty() {
            return Some(0);
        }
        if let Some((left, is_data)) = self.body {
            let here = usize::try_from(left).unwrap_or(usize::MAX).min(data.len());
            let used = match self.expected.front().filter(|_| is_data) {
                Some(next) => {
                    // Samples do not lie in or on each other.
                    let before = next.offset.checked_sub(self.place)?;
                    let end = before.checked_add(next.size)?;
                    if end as u64 > left {
                        // In another box.
                        here
                    } else if end <= here {
                        self.sample(data.get(before..end)?, take)?;
                        end
                    } else {
                        before.min(here)
                    }
                }
                None => here,
            };
            let left = left - used as u64;
            self.body = (left > 0).then_some((left, is_data));
            if self.expected.is_empty() {
                self.inside = false;
            }
            return Some(used);
        }
        let Some((kind, head, size)) = mp4::box_head(data) else {
            // Damage that looks like a head is found with the first 16 bytes.
            return (data.len() < 16).then_some(0);
        };
        if !kind.iter().all(|b| (0x20..0x7f).contains(b)) {
            return None;
        }
        // To the end, of which there is none here.
        let size = size?;
        let body = size.checked_sub(head as u64)?;
        if &kind != b"moov" && &kind != b"moof" {
            if data.len() < head {
                return Some(0);
            }
            // Text that is no segment at all looks like a huge box.
            if &kind != b"mdat" && body > MAX_TABLES as u64 {
                return None;
            }
            self.body = (body > 0).then_some((body, &kind == b"mdat"));
            return Some(head);
        }
        let size = usize::try_from(size).ok().filter(|&s| s <= MAX_TABLES)?;
        let Some(content) = data.get(head..size) else {
            return Some(0);
        };
        if &kind == b"moov" {
            self.begin(content, take)?;
        } else {
            self.fragment(content)?;
            // From here the place is counted; the caller adds the box itself.
            self.place = 0;
        }
        Some(size)
    }

    /// Gives out the sample that is expected next.
    fn sample(&mut self, data: &[u8], take: &mut dyn FnMut(Event) -> bool) -> Option<()> {
        let next = self.expected.pop_front()?;
        let mut own = Vec::new();
        own.try_reserve_exact(data.len()).ok()?;
        own.extend_from_slice(data);
        take(Event::Sample(Sample {
            kind: next.kind,
            decoded: next.decoded,
            shown: next.shown,
            long: next.long,
            key: next.key,
            data: own,
        }))
        .then_some(())
    }

    /// An initialisation segment.
    fn begin(&mut self, moov: &[u8], take: &mut dyn FnMut(Event) -> bool) -> Option<()> {
        self.tracks.clear();
        self.expected.clear();
        self.inside = false;
        let mut configs = [None, None];
        let scale = movie_scale(moov)?;
        for (kind, name) in [(VIDEO, b"vide"), (AUDIO, b"soun")] {
            let Some((trak, media)) = mp4::media_of(moov, name) else {
                continue;
            };
            let stbl = child(child(media, b"minf")?, b"stbl")?;
            let config = match kind {
                VIDEO => Config::Video(mp4::shape(stbl)?),
                _ => Config::Audio(mp4::sound(stbl)?),
            };
            let own = mp4::scale(media)?;
            self.tracks.push(Track {
                head: Head::of(moov, trak)?,
                kind,
                scale: own,
                shift: shift(trak, scale, own),
                time: 0,
            });
            if let Some(slot) = configs.get_mut(kind) {
                *slot = Some(Arc::new(config));
            }
        }
        if self.tracks.is_empty() {
            return None;
        }
        take(Event::Init(duration(moov, scale), configs)).then_some(())
    }

    /// The start of a media segment.
    fn fragment(&mut self, moof: &[u8]) -> Option<()> {
        if self.tracks.is_empty() {
            return None;
        }
        self.inside = true;
        let mut found = Vec::new();
        let mut left = MAX_RUN;
        for (_, traf) in boxes(moof).filter(|b| b.0 == b"traf") {
            let id = Head::id_of(traf)?;
            let Some(track) = self.tracks.iter_mut().find(|t| t.head.id == id) else {
                continue;
            };
            let (kind, scale, shift) = (track.kind, track.scale, track.shift);
            let time = |units: f64| {
                ((units / scale + shift) * 1e6)
                    .clamp(-MAX_TIME, MAX_TIME)
                    .round() as i64
            };
            let (before, mut largest) = (found.len(), 0);
            // Places are counted from the `moof` box.
            let range = (0, usize::MAX >> 1);
            track
                .head
                .read(traf, range, left, &mut track.time, &mut |raw| {
                    largest = largest.max(raw.size);
                    let start = raw.decoded as f64;
                    found.push(Expected {
                        offset: raw.offset,
                        size: raw.size,
                        kind,
                        decoded: time(start),
                        shown: time(start + f64::from(raw.later)),
                        // Without gaps by rounding.
                        long: time(start + f64::from(raw.duration)) - time(start),
                        key: raw.key,
                    });
                })?;
            left = left.checked_sub(found.len() - before)?;
            if largest > MAX_SAMPLE {
                return None;
            }
        }
        found.retain(|s| s.size > 0);
        // Those of a track stay in their order.
        found.sort_by_key(|s| s.offset);
        self.expected = found.into();
        Some(())
    }
}

/// Units of time in a second for the whole.
fn movie_scale(moov: &[u8]) -> Option<f64> {
    let header = child(moov, b"mvhd")?;
    let wide = header.first() == Some(&1);
    let scale = f64::from(number32(header, if wide { 20 } else { 12 })?);
    (scale > 0.0).then_some(scale)
}

/// In seconds; infinite if it is not told.
fn duration(moov: &[u8], scale: f64) -> f64 {
    let told = |data: &[u8], narrow: usize, wide: usize| {
        let (at, n) = match data.first() {
            Some(1) => (wide, 8),
            _ => (narrow, 4),
        };
        let unknown = u64::MAX >> (64 - 8 * n);
        number(data, at, n).filter(|&d| d > 0 && d != unknown)
    };
    let extended = child(moov, b"mvex").and_then(|b| child(b, b"mehd"));
    let found = extended
        .and_then(|b| told(b, 4, 4))
        .or_else(|| told(child(moov, b"mvhd")?, 16, 24));
    found.map_or(f64::INFINITY, |d| d as f64 / scale)
}

/// Seconds by which an edit list moves a track: what is empty at first, less
/// what is cut off.
fn shift(trak: &[u8], movie: f64, scale: f64) -> f64 {
    let Some(list) = child(trak, b"edts").and_then(|b| child(b, b"elst")) else {
        return 0.0;
    };
    let n = if list.first() == Some(&1) { 8 } else { 4 };
    let mut empty = 0.0;
    // Only the simple lists that are in use: something empty, then the rest.
    for i in 0..2 {
        let at = 8 + i * (2 * n + 4);
        let (Some(long), Some(from)) = (number(list, at, n), number(list, at + n, n)) else {
            break;
        };
        let from = if n == 8 {
            from as i64
        } else {
            i64::from(from as u32 as i32)
        };
        if from >= 0 {
            return empty - from as f64 / scale;
        }
        empty += long as f64 / movie;
    }
    empty
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: &[u8] = include_bytes!("../tests/data/both-frag.mp4");

    /// Kinds, times and lengths of what comes out for these pieces.
    fn read(pieces: &[&[u8]]) -> (bool, Vec<(usize, i64, i64, bool, usize)>) {
        let (mut parser, mut out) = (Parser::default(), Vec::new());
        let good = pieces.iter().all(|p| {
            parser.push(p.to_vec(), &mut |event| {
                if let Event::Sample(s) = event {
                    out.push((s.kind, s.decoded, s.shown, s.key, s.data.len()));
                }
                true
            })
        });
        (good, out)
    }

    #[test]
    fn samples_of_a_real_file() {
        let mut inits = Vec::new();
        let mut parser = Parser::default();
        assert!(parser.push(BOTH.to_vec(), &mut |event| {
            if let Event::Init(duration, configs) = event {
                inits.push((duration, configs));
            }
            true
        }));
        assert_eq!((parser.held(), parser.is_inside()), (0, false));
        let (duration, [Some(video), Some(audio)]) = &inits[0] else {
            panic!("tracks are missing")
        };
        assert_eq!(*duration, f64::INFINITY);
        assert!(matches!(&**video, Config::Video(s) if (s.width, s.height) == (64, 32)));
        assert!(matches!(&**audio, Config::Audio(c) if (c.rate(), c.channels()) == (44100, 1)));

        let (good, all) = read(&[BOTH]);
        assert!(good);
        let video: Vec<_> = all.iter().filter(|s| s.0 == VIDEO).collect();
        assert_eq!(video.len(), 20);
        assert_eq!(*video[0], (VIDEO, 0, 80_000, true, 0x2d2));
        assert_eq!(video[1].1..=video[1].2, 40_000..=200_000);
        assert!(!video[1].3 && video[10].3);
        let audio: Vec<_> = all.iter().filter(|s| s.0 == AUDIO).collect();
        assert_eq!(audio.len(), 36);
        assert!(audio.iter().all(|s| s.3 && s.1 == s.2));
    }

    #[test]
    fn it_does_not_matter_where_the_pieces_are_cut() {
        let (_, all) = read(&[BOTH]);
        for size in [1, 7, 100, 1000] {
            let pieces: Vec<&[u8]> = BOTH.chunks(size).collect();
            assert_eq!(read(&pieces), (true, all.clone()), "{size}");
        }
        // Samples come before their box is complete.
        let (good, some) = read(&[&BOTH[..3000]]);
        assert!(good && some.len() > 5 && some.len() < 25, "{}", some.len());
    }

    #[test]
    fn a_reset_forgets_half_a_segment() {
        let mut parser = Parser::default();
        assert!(parser.push(BOTH[..2000].to_vec(), &mut |_| true));
        assert!(parser.is_inside());
        parser.reset();
        let mut n = 0;
        // The second fragment, with the tracks from before.
        assert!(parser.push(BOTH[3708..].to_vec(), &mut |_| {
            n += 1;
            true
        }));
        assert_eq!(n, 31);
    }

    #[test]
    fn what_is_no_segment() {
        assert!(!read(&[b"this is not a film at all"]).0);
        assert!(!read(&[&BOTH[1214..]]).0, "no tracks yet");
        assert!(!read(&[&[0, 0, 0, 0], b"mdat", &[0; 20]]).0, "no end");
        assert!(
            !read(&[&[0, 0, 0, 1], b"mdat", &[0; 20]]).0,
            "a wrong length"
        );
        assert!(!read(&[&[0x7f, 0, 0, 0], b"moof"]).0, "far too large");
        // Something unknown is passed over.
        assert!(read(&[&[0, 0, 0, 9], b"abcd", &[0], BOTH]).0);
    }

    #[test]
    fn damage_never_panics() {
        for i in 0..BOTH.len() {
            for flip in [1 << (i % 8), 0x80, 0xff] {
                let mut data = BOTH.to_vec();
                data[i] ^= flip;
                read(&[&data]);
            }
            // Lies about lengths and counts are in the first boxes.
            if i < 4136 {
                read(&[&BOTH[..i], &BOTH[..]]);
            }
        }
    }
}
