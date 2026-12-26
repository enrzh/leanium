//! Reads WebM (Matroska, RFC 9559), cut into pieces anywhere: a whole file for
//! [`webm`](crate::webm), or the segments that Media Source Extensions are given
//! (the "WebM Byte Stream Format"), with the same [`Event`]s as
//! [`segments`](crate::segments).
//!
//! The elements are looked at one after the other: of those that hold others
//! only the head is read, what is not needed is passed over, and no more than one
//! unfinished element or sample is kept. Every number comes from the page: all
//! reads are checked.

use std::collections::BTreeMap;
use std::sync::Arc;

use lean_sys::aac::{self, decodes_vorbis};
use lean_sys::video::{decodes, fits, Codec, Coding};

use crate::mp4::Shape;
use crate::segments::{Config, Event, Sample, AUDIO, MAX_SAMPLE, MAX_TIME, VIDEO};

/// What a file begins with.
pub(crate) const MARK: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

/// Elements by their numbers.
mod id {
    pub const EBML: u32 = 0x1a45_dfa3;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const SEEK_HEAD: u32 = 0x114d_9b74;
    pub const INFO: u32 = 0x1549_a966;
    pub const TRACKS: u32 = 0x1654_ae6b;
    pub const CUES: u32 = 0x1c53_bb6b;
    pub const CLUSTER: u32 = 0x1f43_b675;
    pub const TIME: u32 = 0xe7;
    pub const SIMPLE_BLOCK: u32 = 0xa3;
    pub const BLOCK_GROUP: u32 = 0xa0;
}

/// The largest description of the file, and list of its places.
const MAX_HEADER: usize = 2 << 20;
pub(crate) const MAX_CUES: usize = 4 << 20;
/// Anything else that is passed over: more is text that is no WebM at all.
const MAX_OTHER: u64 = 1 << 30;
/// Elements that are looked at in one place.
const MAX_ELEMENTS: usize = 200_000;
/// Places of a file that are known.
const MAX_PLACES: usize = 200_000;
/// A sample of an unknown length, in microseconds.
const PICTURE: i64 = 33_333;
const SOUND: i64 = 20_000;
/// In a stream that script feeds, more than this between two clusters is a hole.
const HOLE: i64 = 2_000_000;

/// A number of 1 to 8 bytes that begins with its own length. For a size all ones
/// mean that it is not known: `None` inside.
fn size(data: &[u8]) -> Option<(usize, Option<u64>)> {
    let first = *data.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let all = data.get(..len)?;
    let value = all.iter().fold(0u64, |v, b| v << 8 | u64::from(*b)) & ((1 << (7 * len)) - 1);
    Some((len, (value != (1 << (7 * len)) - 1).then_some(value)))
}

/// The head of an element: its number, the bytes of the head, and those of its
/// content.
fn head(data: &[u8]) -> Option<(u32, usize, Option<u64>)> {
    let len = data.first()?.leading_zeros() as usize + 1;
    if len > 4 {
        return None;
    }
    let id = data
        .get(..len)?
        .iter()
        .fold(0, |v, b| v << 8 | u32::from(*b));
    let (more, size) = size(data.get(len..)?)?;
    Some((id, len + more, size))
}

/// The bytes of the element that `data` begins with, with its head.
pub(crate) fn whole(data: &[u8]) -> Option<usize> {
    let (_, head, size) = head(data)?;
    head.checked_add(usize::try_from(size?).ok()?)
}

/// The elements in the content of another one.
fn elements(mut data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let (id, head, size) = head(data)?;
        let end = head.checked_add(usize::try_from(size?).ok()?)?;
        let body = data.get(head..end)?;
        data = data.get(end..)?;
        Some((id, body))
    })
    .take(MAX_ELEMENTS)
}

fn child(data: &[u8], id: u32) -> Option<&[u8]> {
    elements(data).find(|e| e.0 == id).map(|e| e.1)
}

fn unsigned(data: &[u8]) -> Option<u64> {
    (data.len() <= 8).then(|| data.iter().fold(0, |v, b| v << 8 | u64::from(*b)))
}

fn number(data: &[u8], id: u32) -> Option<u64> {
    child(data, id).and_then(unsigned)
}

fn float(data: &[u8]) -> Option<f64> {
    Some(match data.len() {
        4 => f64::from(f32::from_be_bytes(data.try_into().ok()?)),
        8 => f64::from_be_bytes(data.try_into().ok()?),
        _ => return None,
    })
}

/// A track that is played.
struct Track {
    number: u64,
    /// Of each sample in microseconds, if it is told.
    each: Option<i64>,
    /// By which all is earlier than it says.
    early: i64,
    config: Arc<Config>,
    /// A sample whose length the next one tells, and whether that was in a
    /// cluster before this one.
    held: Option<(Sample, bool)>,
    /// The length of the one before.
    last: Option<i64>,
}

impl Track {
    /// The length of a sample of which nothing says it.
    fn usual(&self) -> i64 {
        let kind = match *self.config {
            Config::Video(_) => PICTURE,
            Config::Audio(_) => SOUND,
        };
        self.last.or(self.each).unwrap_or(kind)
    }

    /// By what the packet says.
    fn told(&self, data: &[u8]) -> Option<i64> {
        match &*self.config {
            Config::Audio(own) => {
                let frames = own.frames(data)? as i64;
                Some(frames.saturating_mul(1_000_000) / i64::from(own.rate().max(1)))
            }
            Config::Video(_) => self.each,
        }
    }
}

/// What the parser is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// What script gives: all tracks have to be played.
    Script,
    /// A file: of a sound only the sound matters, and a film may be silent.
    Sound,
    Film,
}

pub(crate) struct Parser {
    purpose: Use,
    pending: Vec<u8>,
    /// Where `pending` begins in the file.
    place: u64,
    /// Bytes to come of an element that is passed over.
    skip: u64,
    /// Something has said that this is WebM.
    known: bool,
    tracks: [Option<Track>; 2],
    /// Nanoseconds of a unit of time.
    scale: u64,
    /// In those units.
    duration: Option<f64>,
    /// The time of the cluster, if there is one, and where it ends, if it says.
    cluster: Option<Option<u64>>,
    end: Option<u64>,
    begun: u64,
    /// Where the content of the segment begins, and from there the list of
    /// places.
    segment: u64,
    cues: Option<u64>,
    /// Clusters of a file by their time.
    places: BTreeMap<i64, u64>,
}

type Take<'a> = &'a mut dyn FnMut(Event) -> bool;

impl Parser {
    pub fn new(purpose: Use) -> Parser {
        Parser {
            purpose,
            pending: Vec::new(),
            place: 0,
            skip: 0,
            known: false,
            tracks: [None, None],
            scale: 1_000_000,
            duration: None,
            cluster: None,
            end: None,
            begun: 0,
            segment: 0,
            cues: None,
            places: BTreeMap::new(),
        }
    }

    /// Bytes that wait for more.
    pub fn held(&self) -> usize {
        let samples = self.tracks.iter().flatten().filter_map(|t| t.held.as_ref());
        let samples: usize = samples.map(|h| h.0.data.capacity()).sum();
        self.pending.capacity().saturating_add(samples)
    }

    /// Whether a media segment has begun and not ended.
    pub fn is_inside(&self) -> bool {
        self.cluster.is_some()
    }

    /// Forgets a segment that has not come completely; the tracks stay.
    pub fn reset(&mut self) {
        self.pending = Vec::new();
        (self.skip, self.cluster, self.end) = (0, None, None);
        for track in self.tracks.iter_mut().flatten() {
            track.held = None;
        }
    }

    /// The next bytes are those of the file from `place` on, where a cluster
    /// begins.
    pub fn jump(&mut self, place: u64) {
        self.reset();
        self.place = place;
    }

    /// The time of the cluster that is read.
    pub fn time(&self) -> Option<i64> {
        self.cluster?.map(|time| self.micros(time as f64))
    }

    /// The last cluster that is known to begin at or before a time: its time and
    /// where it is.
    pub fn place_before(&self, at: i64) -> Option<(i64, u64)> {
        let mut found = self.places.range(..=at);
        found.next_back().map(|(&time, &place)| (time, place))
    }

    /// The first cluster of all that are known.
    pub fn first_place(&self) -> Option<(i64, u64)> {
        self.places
            .iter()
            .next()
            .map(|(&time, &place)| (time, place))
    }

    /// Where the list of places is in the file. It is only asked for once.
    pub fn cues(&mut self) -> Option<u64> {
        self.segment.checked_add(self.cues.take()?)
    }

    /// Takes that list, with its head.
    pub fn learn(&mut self, data: &[u8]) {
        let Some((id::CUES, body)) = elements(data).next() else {
            return;
        };
        let wanted = self.tracks.iter().flatten().next().map(|t| t.number);
        for (_, point) in elements(body).filter(|e| e.0 == 0xbb) {
            let Some(time) = number(point, 0xb3) else {
                continue;
            };
            let of = |p: &&[u8]| number(p, 0xf7) == wanted;
            let mut all = elements(point).filter(|e| e.0 == 0xb7).map(|e| e.1);
            let place = all.find(of).and_then(|p| number(p, 0xf1));
            if let Some(place) = place.and_then(|p| self.segment.checked_add(p)) {
                let time = self.micros(time as f64);
                self.remember(time, place);
            }
        }
    }

    fn remember(&mut self, time: i64, place: u64) {
        if self.purpose != Use::Script && self.places.len() < MAX_PLACES {
            self.places.entry(time).or_insert(place);
        }
    }

    fn micros(&self, units: f64) -> i64 {
        (units * self.scale as f64 / 1000.0)
            .clamp(-MAX_TIME, MAX_TIME)
            .round() as i64
    }

    /// Takes the next bytes. `false` if they are damaged or `take` says so.
    pub fn push(&mut self, bytes: Vec<u8>, take: Take<'_>) -> bool {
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
                    self.place = self.place.saturating_add(n as u64);
                }
                None => break false,
            }
        };
        // What waits is put into memory of its own size.
        self.pending = match at {
            0 => data,
            _ => data.get(at..).unwrap_or_default().to_vec(),
        };
        good && self.close(take)
    }

    /// Whether the cluster has come to its end; what waits for a next one there
    /// is given out then. In a file there is always a next one, or the end.
    fn close(&mut self, take: Take<'_>) -> bool {
        if self.cluster.is_none() || self.end.is_none_or(|end| self.place < end) {
            return true;
        }
        (self.cluster, self.end) = (None, None);
        self.purpose != Use::Script || self.finish(take)
    }

    /// Nothing more will come: gives out what has waited for it.
    pub fn finish(&mut self, take: Take<'_>) -> bool {
        self.tracks.iter_mut().flatten().all(|track| {
            let Some((mut sample, _)) = track.held.take() else {
                return true;
            };
            sample.long = track.usual();
            take(Event::Sample(sample))
        })
    }

    /// Does something with the start of `data` and says how many bytes that
    /// took: 0 if there have to be more first, `None` for damage.
    fn step(&mut self, data: &[u8], take: Take<'_>) -> Option<usize> {
        if data.is_empty() {
            return Some(0);
        }
        if self.skip > 0 {
            let here = usize::try_from(self.skip)
                .unwrap_or(usize::MAX)
                .min(data.len());
            self.skip -= here as u64;
            return Some(here);
        }
        if !self.close(take) {
            return None;
        }
        let Some((id, head, size)) = head(data) else {
            // Damage that looks like a head is found with the first 12 bytes.
            return (data.len() < 12).then_some(0);
        };
        if id != id::EBML && !self.known {
            return None;
        }
        let most = match id {
            id::SEGMENT => {
                self.segment = self.place.saturating_add(head as u64);
                return Some(head);
            }
            id::CLUSTER => {
                if self.tracks.iter().all(Option::is_none) {
                    return None;
                }
                self.cluster = Some(None);
                self.begun = self.place;
                let start = self.place.saturating_add(head as u64);
                self.end = size.map(|size| start.saturating_add(size));
                for (_, before) in self
                    .tracks
                    .iter_mut()
                    .flatten()
                    .filter_map(|t| t.held.as_mut())
                {
                    *before = true;
                }
                return Some(head);
            }
            id::EBML | id::SEEK_HEAD | id::INFO | id::TRACKS => MAX_HEADER,
            id::TIME => 8,
            id::SIMPLE_BLOCK | id::BLOCK_GROUP => MAX_SAMPLE,
            _ => {
                self.skip = size.filter(|&size| size <= MAX_OTHER)?;
                return Some(head);
            }
        };
        let size = usize::try_from(size?).ok().filter(|&size| size <= most)?;
        let end = head.checked_add(size)?;
        let Some(body) = data.get(head..end) else {
            return Some(0);
        };
        match id {
            id::EBML => self.begin(body)?,
            id::SEEK_HEAD => self.cues = self.cues.or(seek(body, id::CUES)),
            id::INFO => {
                self.scale = number(body, 0x2a_d7b1).unwrap_or(1_000_000);
                if !(1..=1_000_000_000).contains(&self.scale) {
                    return None;
                }
                self.duration = child(body, 0x4489)
                    .and_then(float)
                    .filter(|d| d.is_finite() && *d > 0.0);
            }
            id::TRACKS => self.describe(body, take)?,
            id::TIME => {
                let time = unsigned(body)?;
                *self.cluster.as_mut()? = Some(time);
                let (at, place) = (self.micros(time as f64), self.begun);
                self.remember(at, place);
            }
            id::SIMPLE_BLOCK => self.block(body, None, take)?,
            _ => {
                let block = child(body, 0xa1)?;
                // Without another one that it needs it is a start.
                let key = child(body, 0xfb).is_none();
                let long = number(body, 0x9b);
                self.block(block, Some((key, long)), take)?;
            }
        }
        Some(end)
    }

    /// The first element of a file or of an initialisation segment.
    fn begin(&mut self, body: &[u8]) -> Option<()> {
        // Matroska with these codecs is just as good.
        let name = child(body, 0x4282)?;
        let name = name.split(|b| *b == 0).next()?;
        if name != b"webm" && name != b"matroska" {
            return None;
        }
        self.known = true;
        (self.scale, self.duration) = (1_000_000, None);
        (self.cluster, self.end) = (None, None);
        Some(())
    }

    /// The tracks: the first with pictures and the first with sound.
    fn describe(&mut self, body: &[u8], take: Take<'_>) -> Option<()> {
        self.tracks = [None, None];
        for (_, entry) in elements(body).filter(|e| e.0 == 0xae) {
            let kind = match number(entry, 0x83)? {
                1 => VIDEO,
                2 => AUDIO,
                _ => continue,
            };
            let slot = self.tracks.get_mut(kind)?;
            if slot.is_some() || kind == VIDEO && self.purpose == Use::Sound {
                continue;
            }
            *slot = match (track(entry, kind), self.purpose) {
                (None, Use::Film) if kind == AUDIO => None,
                (track, _) => Some(track?),
            };
        }
        let config = |kind: usize| {
            let track = self.tracks.get(kind)?.as_ref()?;
            Some(track.config.clone())
        };
        let configs = [config(VIDEO), config(AUDIO)];
        if configs.iter().all(Option::is_none) {
            return None;
        }
        let duration = self.duration.map_or(f64::INFINITY, |d| {
            (d * self.scale as f64 / 1e9).min(MAX_TIME / 1e6)
        });
        take(Event::Init(duration, configs)).then_some(())
    }

    /// A block; of a group it is told whether it is a start, and its length.
    fn block(
        &mut self,
        body: &[u8],
        group: Option<(bool, Option<u64>)>,
        take: Take<'_>,
    ) -> Option<()> {
        let cluster = self.cluster??;
        let (len, track) = size(body)?;
        let track = track?;
        let &[high, low, flags] = body.get(len..len + 3)? else {
            return None;
        };
        let data = body.get(len + 3..)?;
        let time = cluster as f64 + f64::from(i16::from_be_bytes([high, low]));
        let at = self.micros(time);
        let long = group.and_then(|g| g.1).map(|long| self.micros(long as f64));
        let own = |t: &Option<Track>| t.as_ref().is_some_and(|t| t.number == track);
        let Some(kind) = self.tracks.iter().position(own) else {
            return Some(());
        };
        let track = self.tracks.get_mut(kind)?.as_mut()?;
        // Several samples in one block are not read.
        if flags & 0b110 != 0 {
            return None;
        }
        if data.is_empty() {
            return Some(());
        }
        let at = at.saturating_sub(track.early);
        if let Some((mut before, elsewhere)) = track.held.take() {
            let apart = at.saturating_sub(before.shown);
            let hole = elsewhere && self.purpose == Use::Script && apart > HOLE;
            before.long = match apart {
                1.. if !hole => apart,
                _ => track.usual(),
            };
            track.last = Some(before.long);
            if !take(Event::Sample(before)) {
                return None;
            }
        }
        let mut own = Vec::new();
        own.try_reserve_exact(data.len()).ok()?;
        own.extend_from_slice(data);
        let long = long.filter(|&long| long > 0).or_else(|| track.told(data));
        let sample = Sample {
            kind,
            decoded: at,
            shown: at,
            long: long.unwrap_or(0),
            key: kind == AUDIO || group.map_or(flags & 0x80 != 0, |g| g.0),
            data: own,
        };
        if long.is_none() {
            track.held = Some((sample, false));
            return Some(());
        }
        take(Event::Sample(sample)).then_some(())
    }
}

/// Where an element of this number is, counted from the content of the segment.
fn seek(body: &[u8], id: u32) -> Option<u64> {
    elements(body)
        .filter(|e| e.0 == 0x4dbb)
        .find(|e| number(e.1, 0x53ab) == Some(id.into()))
        .and_then(|e| number(e.1, 0x53ac))
}

/// By an entry of the list of tracks; `None` for what cannot be played.
fn track(entry: &[u8], kind: usize) -> Option<Track> {
    // Compressed or locked.
    if child(entry, 0x6d80).is_some() {
        return None;
    }
    let name = child(entry, 0x86)?;
    let private = child(entry, 0x63a2).unwrap_or_default();
    let config = match kind {
        VIDEO => Config::Video(shape(child(entry, 0xe0)?, name, private)?),
        _ => Config::Audio(match name {
            b"A_OPUS" => aac::Config::of(aac::Codec::Opus, private)?,
            b"A_VORBIS" if decodes_vorbis() => aac::Config::of(aac::Codec::Vorbis, private)?,
            _ => return None,
        }),
    };
    // In nanoseconds; no more than a minute.
    let time = |id: u32| {
        let told = number(entry, id).filter(|n| (1000..60_000_000_000).contains(n));
        told.map(|n| (n / 1000) as i64)
    };
    Some(Track {
        number: number(entry, 0xd7)?,
        each: time(0x23_e383),
        early: time(0x56aa).unwrap_or(0),
        config: Arc::new(config),
        held: None,
        last: None,
    })
}

fn shape(video: &[u8], name: &[u8], private: &[u8]) -> Option<Shape> {
    let coding = match name {
        b"V_VP9" if decodes(Codec::Vp9) => Coding::Vp9,
        b"V_AV1" if decodes(Codec::Av1) => Coding::Av1(private.to_vec()),
        _ => return None,
    };
    let side = |id: u32| {
        let told = number(video, id)?;
        u32::try_from(told).ok().filter(|&n| n > 0)
    };
    let coded = (side(0xb0)?, side(0xba)?);
    // As it is to be shown, if that is in pixels.
    let shown = side(0x54b0).zip(side(0x54ba));
    let pixels = number(video, 0x54b2).unwrap_or(0) == 0;
    let (width, height) = shown
        .filter(|&(w, h)| pixels && fits(w, h))
        .unwrap_or(coded);
    fits(width, height).then_some(Shape {
        width,
        height,
        coding,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: &[u8] = include_bytes!("../tests/data/red.webm");

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let bytes = id.to_be_bytes();
        let mut out = bytes[id.leading_zeros() as usize / 8..].to_vec();
        out.extend((body.len() as u32 | 0x1000_0000).to_be_bytes());
        out.extend(body);
        out
    }

    /// A stream with sound only: Opus, 20 ms a packet, by script.
    fn sound() -> Vec<u8> {
        let head = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
        let entry = [
            el(0xd7, &[1]),
            el(0x83, &[2]),
            el(0x86, b"A_OPUS"),
            el(0x56aa, &6_500_000u32.to_be_bytes()),
            el(0x63a2, head),
        ];
        let mut out = el(id::EBML, &el(0x4282, b"webm"));
        // Segment and clusters without an end.
        out.extend([0x18, 0x53, 0x80, 0x67, 0xff]);
        out.extend(el(id::INFO, &el(0x4489, &1500f32.to_be_bytes())));
        out.extend(el(id::TRACKS, &el(0xae, &entry.concat())));
        out.extend([0x1f, 0x43, 0xb6, 0x75, 0xff]);
        out.extend(el(id::TIME, &[100]));
        out.extend(el(id::SIMPLE_BLOCK, &[0x81, 0, 0, 0x80, 0xfc, 1]));
        out.extend(el(0xec, &[0; 30]));
        let group = [el(0xa1, &[0x81, 0, 20, 0, 0xfc, 2]), el(0x9b, &[7])];
        out.extend(el(id::BLOCK_GROUP, &group.concat()));
        // Of a track that nobody knows.
        out.extend(el(id::SIMPLE_BLOCK, &[0x82, 0, 0, 0x80, 1]));
        out
    }

    type Out = (usize, i64, i64, bool, usize);

    /// What comes out for these pieces, and the duration.
    fn read(purpose: Use, pieces: &[&[u8]]) -> (bool, Vec<Out>, f64) {
        let (mut parser, mut out) = (Parser::new(purpose), Vec::new());
        let mut duration = f64::NAN;
        let mut take = |event| {
            match event {
                Event::Init(d, _) => duration = d,
                Event::Sample(s) => out.push((s.kind, s.shown, s.long, s.key, s.data.len())),
            }
            true
        };
        let good = pieces.iter().all(|p| parser.push(p.to_vec(), &mut take));
        let good = good && parser.finish(&mut take);
        (good, out, duration)
    }

    #[test]
    fn a_stream_of_sound() {
        let all = [
            (AUDIO, 93_500, 20_000, true, 2),
            (AUDIO, 113_500, 7_000, true, 2),
        ];
        let data = sound();
        assert_eq!(read(Use::Script, &[&data]), (true, all.to_vec(), 1.5));
        for size in [1, 3, 50] {
            let pieces: Vec<&[u8]> = data.chunks(size).collect();
            assert_eq!(read(Use::Sound, &pieces), (true, all.to_vec(), 1.5));
        }
        let mut parser = Parser::new(Use::Sound);
        assert!(parser.push(data, &mut |_| true) && parser.is_inside());
        assert_eq!(parser.place_before(200_000).unwrap().0, 100_000);
        assert_eq!(parser.place_before(50_000), None);
        assert_eq!(parser.first_place(), parser.place_before(100_000));
    }

    #[test]
    fn what_is_no_webm() {
        assert!(!read(Use::Script, &[b"this is not a film at all"]).0);
        let data = sound();
        let other = |from: &[u8], to: &[u8]| {
            let at = data.windows(from.len()).position(|w| w == from).unwrap();
            let mut data = data.clone();
            data[at..at + to.len()].copy_from_slice(to);
            read(Use::Script, &[&data]).0
        };
        assert!(!other(b"webm", b"text"));
        assert!(!other(b"A_OPUS", b"A_NONE"), "another codec");
        assert!(!other(&[0x81, 0, 0, 0x80], &[0x81, 0, 0, 0x82]), "a lace");
        // Clusters without tracks.
        let at = data.windows(4).position(|w| w == [0x1f, 0x43, 0xb6, 0x75]);
        let head = el(id::EBML, &el(0x4282, b"webm"));
        assert!(!read(Use::Script, &[&head, &data[at.unwrap()..]]).0);
    }

    /// Of ffmpeg: red pictures in VP9 and a tone in Opus. Without the hardware
    /// for it only the sound can be read.
    #[test]
    fn a_real_file() {
        if !decodes(Codec::Vp9) {
            return assert!(read(Use::Sound, &[RED]).0);
        }
        let (good, all, duration) = read(Use::Film, &[RED]);
        assert!(good && (duration - 1.0).abs() < 0.1, "{duration}");
        let video: Vec<_> = all.iter().filter(|s| s.0 == VIDEO).collect();
        assert_eq!(video.len(), 10);
        assert!(
            video[0].3
                && video
                    .iter()
                    .enumerate()
                    .all(|(i, s)| s.1 == i as i64 * 100_000)
        );
        assert!(video.iter().all(|s| s.2 == 100_000));
        let audio = all.iter().filter(|s| s.0 == AUDIO).count();
        assert!((49..=52).contains(&audio), "{audio}");
        for size in [1, 7, 1000] {
            let pieces: Vec<&[u8]> = RED.chunks(size).collect();
            assert_eq!(read(Use::Film, &pieces), (true, all.clone(), duration));
        }
    }

    #[test]
    fn the_list_of_places() {
        let mut parser = Parser::new(Use::Sound);
        assert!(parser.push(RED.to_vec(), &mut |_| true));
        let at = parser.cues().unwrap() as usize;
        assert_eq!(RED[at..at + 4], [0x1c, 0x53, 0xbb, 0x6b]);
        assert_eq!(parser.cues(), None);
        parser.learn(&RED[at..]);
        let (_, place) = parser.first_place().unwrap();
        assert_eq!(RED[place as usize..][..4], [0x1f, 0x43, 0xb6, 0x75]);
        // From there on again.
        let mut n = 0;
        parser.jump(place);
        assert!(parser.push(RED[place as usize..].to_vec(), &mut |_| {
            n += 1;
            true
        }));
        assert!(n > 40, "{n}");
    }

    #[test]
    fn damage_never_panics() {
        let sound = sound();
        for good in [RED, &sound] {
            for i in 0..good.len().min(3000) {
                for flip in [1 << (i % 8), 0x80, 0xff] {
                    let mut data = good.to_vec();
                    data[i] ^= flip;
                    read(Use::Film, &[&data]);
                    let mut parser = Parser::new(Use::Sound);
                    parser.push(data.clone(), &mut |_| true);
                    parser.learn(data.get(i..).unwrap_or_default());
                }
            }
        }
    }
}
