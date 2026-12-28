//! Reads a piece of a stream in MPEG-2 TS (ISO/IEC 13818-1), as HTTP Live
//! Streaming has them, or in plain AAC: H.264 and AAC of the first programme, as
//! the same [`Event`]s as [`segments`](crate::segments) gives. A piece is here as a whole
//! and stands alone. Every number comes from the page: all reads are checked.

use std::sync::Arc;

use lean_sys::aac;
use lean_sys::video::{fits, Coding};

use crate::mp4::Shape;
use crate::segments::{Config, Event, Sample, AUDIO, MAX_SAMPLE, VIDEO};

const PACKET: usize = 188;
/// The clock of the times: 90 kHz, and it begins anew after so many ticks.
const WRAP: i64 = 1 << 33;
/// The same in microseconds.
pub(crate) const WRAP_MICROS: i64 = WRAP * 100 / 9;
/// Of a picture without another one after it, in microseconds.
const PICTURE: i64 = 40_000;
/// Samples of a piece, and parameter sets of a film.
const MAX_SAMPLES: usize = 1 << 17;
const MAX_SETS: usize = 32;

/// What a page of the list says about AAC beyond what the stream does: that it
/// has more than half of its tones in a second part.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Tones {
    /// Nobody has said it.
    Unknown,
    Plain,
    Replicated,
    /// And two loudspeakers out of one.
    Stereo,
}

impl Tones {
    /// By a list of codecs.
    pub fn of(codecs: Option<&str>) -> Tones {
        let has = |name: &str| codecs.is_some_and(|c| c.split(',').any(|c| c.trim() == name));
        match () {
            () if has("mp4a.40.29") => Tones::Stereo,
            () if has("mp4a.40.5") => Tones::Replicated,
            () if has("mp4a.40.2") => Tones::Plain,
            () => Tones::Unknown,
        }
    }
}

/// Whether a piece is one of TS.
fn sync(data: &[u8]) -> Option<usize> {
    let is = |at: usize| data.get(at).is_none_or(|b| *b == 0x47);
    (0..PACKET.min(data.len())).find(|&at| data[at] == 0x47 && is(at + PACKET) && is(at + 2 * PACKET))
}

/// All samples of a piece, after what they are; without pictures if nobody
/// `shows` them, and whether it says when it is played. `None` if there is
/// nothing to play in it.
pub(crate) fn read(data: &[u8], tones: Tones, shows: bool) -> Option<(Vec<Event>, bool)> {
    let is_aac = data.starts_with(b"ID3") || data.first() == Some(&0xff) && data.get(1).is_some_and(|b| b & 0xf6 == 0xf0);
    let mut timed = true;
    let mut work = Work { tones, film: Film::default(), sound: Sound::default(), base: None };
    if is_aac {
        let (at, rest) = tagged(data)?;
        work.sound.next = Some(ticks(at.unwrap_or(0)));
        work.sound.push(rest, tones)?;
        timed = at.is_some();
    } else {
        work.stream(data, sync(data)?, shows)?;
    }
    let mut out = Vec::new();
    let (video, audio) = (work.film.config.clone(), work.sound.config.clone());
    if video.is_none() && audio.is_none() {
        return None;
    }
    out.push(Event::Init(f64::INFINITY, [video, audio]));
    out.extend(work.film.events());
    out.extend(work.sound.samples.into_iter().map(Event::Sample));
    Some((out, timed))
}

/// Microseconds of a time.
fn ticks(time: i64) -> i64 {
    time.saturating_mul(100) / 9
}

/// The time that a tag in front of plain AAC tells, and what comes after all
/// tags.
fn tagged(mut data: &[u8]) -> Option<(Option<i64>, &[u8])> {
    const OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
    let mut time = None;
    while data.starts_with(b"ID3") {
        let size = data.get(6..10)?.iter().fold(0, |n, b| n << 7 | usize::from(b & 0x7f));
        let tag = data.get(10..10 + size)?;
        if let Some(at) = tag.windows(OWNER.len()).position(|w| w == OWNER) {
            let told = tag.get(at + OWNER.len()..)?.first_chunk::<8>()?;
            time = time.or(Some((u64::from_be_bytes(*told) & (WRAP as u64 - 1)) as i64));
        }
        data = data.get(10 + size..)?;
    }
    Some((time, data))
}

/// What a track has collected of one packet of its own.
#[derive(Default)]
struct Pack {
    data: Vec<u8>,
    /// When it is shown and decoded, if it says so.
    times: Option<(i64, i64)>,
}

/// A table that may lie in several packets.
#[derive(Default)]
struct Table(Vec<u8>);

impl Table {
    /// The table once it is whole.
    fn push(&mut self, payload: &[u8], begins: bool) -> Option<Vec<u8>> {
        if begins {
            let skip = usize::from(*payload.first()?);
            self.0 = payload.get(1 + skip..)?.to_vec();
        } else if !self.0.is_empty() {
            self.0.extend_from_slice(payload);
        }
        let size = usize::from(u16::from_be_bytes([*self.0.get(1)?, *self.0.get(2)?]) & 0xfff);
        let whole = self.0.get(..3 + size)?.to_vec();
        self.0.clear();
        Some(whole)
    }
}

struct Work {
    tones: Tones,
    film: Film,
    sound: Sound,
    /// The first time of the piece: all others lie near it.
    base: Option<i64>,
}

impl Work {
    fn stream(&mut self, data: &[u8], first: usize, shows: bool) -> Option<()> {
        let (mut programmes, mut tracks) = (Table::default(), Table::default());
        let mut map = None;
        let mut pids = [None; 2];
        let mut packs: [Option<Pack>; 2] = [None, None];
        for packet in data.get(first..)?.chunks_exact(PACKET) {
            let &[0x47, high, low, flags, ..] = packet else {
                // Damage in the middle: the next ones may be good again.
                continue;
            };
            let begins = high & 0x40 != 0;
            let pid = u16::from_be_bytes([high & 0x1f, low]);
            // Damaged, or locked.
            if high & 0x80 != 0 || flags & 0xc0 != 0 || flags & 0x10 == 0 {
                continue;
            }
            let skip = if flags & 0x20 != 0 { 1 + usize::from(packet[4]) } else { 0 };
            let Some(payload) = packet.get(4 + skip..) else { continue };
            if pid == 0 {
                if let Some(table) = programmes.push(payload, begins) {
                    map = map.or(programme(&table));
                }
            } else if Some(pid) == map {
                if let Some(table) = tracks.push(payload, begins).filter(|_| pids == [None; 2]) {
                    pids = streams(&table);
                }
            } else if let Some(kind) = pids.iter().position(|p| *p == Some(pid)) {
                if kind == VIDEO && !shows {
                    continue;
                }
                if begins {
                    if let Some(whole) = packs[kind].take() {
                        self.take(kind, whole)?;
                    }
                    packs[kind] = self.begin(payload);
                } else if let Some(pack) = &mut packs[kind] {
                    if pack.data.len() > MAX_SAMPLE {
                        return None;
                    }
                    pack.data.extend_from_slice(payload);
                }
            }
        }
        for (kind, pack) in packs.into_iter().enumerate() {
            if let Some(pack) = pack {
                self.take(kind, pack)?;
            }
        }
        Some(())
    }

    /// The head of a packet of a track.
    fn begin(&mut self, payload: &[u8]) -> Option<Pack> {
        if payload.get(..3)? != [0, 0, 1] {
            return None;
        }
        let (flags, size) = (*payload.get(7)?, usize::from(*payload.get(8)?));
        let time = |at: usize| {
            let b = payload.get(at..at + 5)?;
            let n = |i: usize| i64::from(b[i]);
            Some((n(0) >> 1 & 7) << 30 | n(1) << 22 | (n(2) >> 1) << 15 | n(3) << 7 | n(4) >> 1)
        };
        let shown = (flags & 0x80 != 0).then(|| time(9)).flatten();
        let decoded = (flags & 0x40 != 0).then(|| time(14)).flatten().or(shown);
        let times = shown.zip(decoded).map(|(shown, decoded)| {
            let base = *self.base.get_or_insert(decoded);
            // The clock may have begun anew in the middle.
            let near = |t: i64| base + (t - base + WRAP / 2).rem_euclid(WRAP) - WRAP / 2;
            (near(shown), near(decoded))
        });
        Some(Pack { data: payload.get(9 + size..)?.to_vec(), times })
    }

    fn take(&mut self, kind: usize, pack: Pack) -> Option<()> {
        match kind {
            VIDEO => self.film.push(&pack),
            _ => {
                if let Some((shown, _)) = pack.times {
                    self.sound.told(ticks(shown));
                }
                self.sound.push(&pack.data, self.tones)
            }
        }
    }
}

/// Where the tracks of the first programme are listed.
fn programme(table: &[u8]) -> Option<u16> {
    let end = table.len().checked_sub(4)?;
    let mut entries = table.get(8..end)?.chunks_exact(4);
    let entry = entries.find(|e| e[..2] != [0, 0]).filter(|_| table[0] == 0)?;
    Some(u16::from_be_bytes([entry[2] & 0x1f, entry[3]]))
}

/// The first track of H.264 and the first of AAC.
fn streams(table: &[u8]) -> [Option<u16>; 2] {
    let mut out = [None; 2];
    let read = |at: usize| Some(u16::from_be_bytes([*table.get(at)?, *table.get(at + 1)?]));
    let mut at = 12 + usize::from(read(10).unwrap_or(0) & 0xfff);
    while at + 5 <= table.len().saturating_sub(4) && table[0] == 2 {
        let (Some(pid), Some(more)) = (read(at + 1), read(at + 3)) else { break };
        let kind = match table[at] {
            0x1b => Some(VIDEO),
            0x0f => Some(AUDIO),
            _ => None,
        };
        if let Some(slot) = kind.and_then(|k: usize| out.get_mut(k)) {
            slot.get_or_insert(pid & 0x1fff);
        }
        at += 5 + usize::from(more & 0xfff);
    }
    out
}

// ----- pictures -----

#[derive(Default)]
struct Film {
    /// The last of each number.
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    config: Option<Arc<Config>>,
    samples: Vec<Sample>,
}

/// The units of a stream of H.264, without the marks between them.
pub(crate) fn units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mark = |from: usize| {
        let rest = data.get(from..)?;
        rest.windows(3).position(|w| w == [0, 0, 1]).map(|at| from + at)
    };
    let mut next = mark(0);
    std::iter::from_fn(move || {
        let start = next? + 3;
        next = mark(start);
        let unit = data.get(start..next.unwrap_or(data.len()))?;
        // The mark can have one zero more, and the unit any number at its end.
        let len = unit.iter().rposition(|b| *b != 0).map_or(0, |at| at + 1);
        Some(&unit[..len])
    })
    .filter(|unit| !unit.is_empty())
}

/// Keeps one of each number, the newest.
fn keep(sets: &mut Vec<Vec<u8>>, unit: &[u8], number: Option<u32>) -> bool {
    let same = |set: &[u8]| Bits::of_set(set).is_some_and(|n| Some(n) == number);
    let Some(at) = sets.iter().position(|s| same(s)) else {
        let fits = sets.len() < MAX_SETS && number.is_some();
        if fits {
            sets.push(unit.to_vec());
        }
        return fits;
    };
    let is_new = sets[at] != unit;
    if is_new {
        sets[at] = unit.to_vec();
    }
    is_new
}

impl Film {
    /// One picture.
    fn push(&mut self, pack: &Pack) -> Option<()> {
        let (mut data, mut key, mut changed, mut has_set) = (Vec::new(), false, false, false);
        for unit in units(&pack.data) {
            match unit[0] & 31 {
                7 => {
                    has_set = true;
                    changed |= keep(&mut self.sps, unit, Bits::of_set(unit));
                    continue;
                }
                8 => {
                    changed |= keep(&mut self.pps, unit, Bits::of_set(unit));
                    continue;
                }
                // Between pictures, and what only fills.
                9 | 10 | 11 | 12 => continue,
                5 => key = true,
                // It says that decoding can begin here, or it is a picture that
                // needs no other, after a new set.
                6 => key |= unit.get(1) == Some(&6),
                1 => key |= has_set && Bits::is_alone(unit),
                _ => {}
            }
            data.extend(u32::try_from(unit.len()).ok()?.to_be_bytes());
            data.extend_from_slice(unit);
        }
        if changed && !self.sps.is_empty() && !self.pps.is_empty() {
            let (width, height) = size(self.sps.last()?)?;
            let coding = Coding::Avc { length: 4, sps: self.sps.clone(), pps: self.pps.clone() };
            // One that changes in the middle of a piece holds for all of it.
            self.config = Some(Arc::new(Config::Video(Shape { width, height, coding })));
        }
        if data.is_empty() || self.samples.len() >= MAX_SAMPLES {
            return Some(());
        }
        let last = self.samples.last().map(|s| s.decoded + PICTURE);
        let (shown, decoded) = match pack.times {
            Some((shown, decoded)) => (ticks(shown), ticks(decoded)),
            None => (last?, last?),
        };
        self.samples.push(Sample { kind: VIDEO, decoded, shown, long: 0, key, data });
        Some(())
    }

    /// The samples, each as long as it takes to the next.
    fn events(self) -> impl Iterator<Item = Event> {
        let mut samples = self.samples;
        let mut last = PICTURE;
        for i in 0..samples.len() {
            let next = samples.get(i + 1).map(|s| s.decoded);
            let Some(sample) = samples.get_mut(i) else { break };
            let long = next.map(|next| next - sample.decoded).filter(|l| (1..1_000_000).contains(l));
            last = long.unwrap_or(last);
            sample.long = last;
        }
        let known = self.config.is_some();
        samples.into_iter().filter(move |_| known).map(Event::Sample)
    }
}

/// Reads the bits of a unit of H.264, without the bytes that only keep marks
/// apart.
struct Bits {
    data: Vec<u8>,
    at: usize,
}

impl Bits {
    /// The first bytes are enough for all that is read here.
    fn new(unit: &[u8]) -> Bits {
        let mut data = Vec::new();
        let mut zeros = 0;
        for &b in unit.iter().take(512) {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            data.push(b);
        }
        Bits { data, at: 8 }
    }

    fn take(&mut self, count: usize) -> Option<u32> {
        let mut out = 0;
        for _ in 0..count {
            let byte = self.data.get(self.at / 8)?;
            out = out << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(out)
    }

    /// A number that is the shorter the smaller it is.
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.take(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.take(zeros)?)
    }

    fn signed(&mut self) -> Option<i64> {
        let n = i64::from(self.number()?);
        Some(if n % 2 == 0 { -(n / 2) } else { n / 2 + 1 })
    }

    /// The number of a parameter set.
    fn of_set(unit: &[u8]) -> Option<u32> {
        let mut bits = Bits::new(unit);
        if unit.first()? & 31 == 7 {
            bits.take(24)?;
        }
        bits.number()
    }

    /// Whether the first slice of a picture needs no other one.
    fn is_alone(unit: &[u8]) -> bool {
        let mut bits = Bits::new(unit);
        bits.number().and_then(|_| bits.number()).is_some_and(|kind| matches!(kind % 5, 2 | 4))
    }
}

/// Width and height of the pictures by a sequence parameter set (H.264,
/// 7.3.2.1.1), as they are to be shown.
pub(crate) fn size(sps: &[u8]) -> Option<(u32, u32)> {
    let mut b = Bits::new(sps);
    let profile = b.take(8)?;
    b.take(16)?;
    b.number()?;
    let mut colours = 1;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        colours = b.number()?;
        if colours == 3 {
            b.take(1)?;
        }
        b.number()?;
        b.number()?;
        b.take(1)?;
        if b.take(1)? == 1 {
            for i in 0..if colours == 3 { 12 } else { 8 } {
                if b.take(1)? == 1 {
                    let (mut last, mut next) = (8, 8);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + b.signed()? + 256).rem_euclid(256);
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    b.number()?;
    match b.number()? {
        0 => drop(b.number()?),
        1 => {
            b.take(1)?;
            b.signed()?;
            b.signed()?;
            for _ in 0..b.number().filter(|&n| n < 256)? {
                b.signed()?;
            }
        }
        _ => {}
    }
    b.number()?;
    b.take(1)?;
    let columns = b.number()?.checked_add(1)?;
    let rows = b.number()?.checked_add(1)?;
    let whole = b.take(1)?;
    if whole == 0 {
        b.take(1)?;
    }
    b.take(1)?;
    let (mut width, mut height) = (columns.checked_mul(16)?, rows.checked_mul(16 * (2 - whole))?);
    if b.take(1)? == 1 {
        let across = if matches!(colours, 1 | 2) { 2 } else { 1 };
        let down = if colours == 1 { 2 } else { 1 } * (2 - whole);
        let mut cut = |unit: u32| b.number()?.checked_add(b.number()?)?.checked_mul(unit);
        width = width.checked_sub(cut(across)?)?;
        height = height.checked_sub(cut(down)?)?;
    }
    // Pixels that are no squares are shown wider, never lower.
    if b.take(1)? == 1 && b.take(1)? == 1 {
        const RATIOS: [(u32, u32); 17] = [
            (1, 1), (1, 1), (12, 11), (10, 11), (16, 11), (40, 33), (24, 11), (20, 11), (32, 11), (80, 33), (18, 11), (15, 11), (64, 33), (160, 99), (4, 3), (3, 2), (2, 1),
        ];
        let ratio = match b.take(8)? {
            255 => (b.take(16)?, b.take(16)?),
            n => *RATIOS.get(n as usize).unwrap_or(&(1, 1)),
        };
        if ratio.0 > 0 && ratio.1 > 0 {
            let wide = u64::from(width) * u64::from(ratio.0) / u64::from(ratio.1);
            width = u32::try_from(wide).ok().filter(|&w| fits(w, height)).unwrap_or(width);
        }
    }
    fits(width, height).then_some((width, height))
}

// ----- sound -----

#[derive(Default)]
struct Sound {
    config: Option<Arc<Config>>,
    /// What each frame begins with that belongs to the config.
    head: Option<[u8; 2]>,
    /// The start of a frame that goes on in the next packet.
    rest: Vec<u8>,
    /// When the next frame is heard, and the time that a packet tells for the
    /// first frame that begins in it.
    next: Option<i64>,
    due: Option<i64>,
    /// Frames since the time was told, so that rounding does not add up.
    count: i64,
    samples: Vec<Sample>,
}

impl Sound {
    /// The next frame that begins is heard at this time.
    fn told(&mut self, time: i64) {
        if self.rest.is_empty() {
            (self.next, self.count) = (Some(time), 0);
        } else {
            self.due = Some(time);
        }
    }

    fn push(&mut self, data: &[u8], tones: Tones) -> Option<()> {
        let old = self.rest.len();
        let mut all = std::mem::take(&mut self.rest);
        all.extend_from_slice(data);
        let mut at = 0;
        while let Some(rest) = all.get(at..).filter(|r| !r.is_empty()) {
            if at >= old {
                if let Some(time) = self.due.take() {
                    (self.next, self.count) = (Some(time), 0);
                }
            }
            let is_mark = rest[0] == 0xff && rest.get(1).is_none_or(|b| b & 0xf6 == 0xf0);
            if !is_mark {
                at += 1;
                continue;
            }
            let Some(head) = rest.first_chunk::<7>() else { break };
            let (start, size) = adts_bounds(head);
            if size <= start {
                at += 1;
                continue;
            }
            let Some(frame) = rest.get(start..size) else { break };
            at += size;
            self.frame([head[2], head[3] & 0xc0], frame, tones);
            if self.samples.len() > MAX_SAMPLES {
                return None;
            }
        }
        self.rest = all.get(at..).unwrap_or_default().to_vec();
        Some(())
    }

    fn frame(&mut self, head: [u8; 2], data: &[u8], tones: Tones) {
        if self.head.is_none() {
            let config = describe(head, tones);
            (self.head, self.config) = (Some(head), config.map(|c| Arc::new(Config::Audio(c))));
        }
        // Another kind in the middle of a piece is not played.
        let (Some(Config::Audio(config)), true) = (self.config.as_deref(), self.head == Some(head)) else {
            return;
        };
        let frames = config.frames(data).unwrap_or(1024) as i64;
        let time = |count: i64| count * frames * 1_000_000 / i64::from(config.rate().max(1));
        let start = *self.next.get_or_insert(0);
        let shown = start + time(self.count);
        self.count += 1;
        let long = start + time(self.count) - shown;
        self.samples.push(Sample { kind: AUDIO, decoded: shown, shown, long, key: true, data: data.to_vec() });
    }
}

/// Start of the AAC payload (past the optional CRC) and end of the ADTS frame.
pub(crate) fn adts_bounds(head: &[u8; 7]) -> (usize, usize) {
    let size =
        usize::from(head[3] & 3) << 11 | usize::from(head[4]) << 3 | usize::from(head[5]) >> 5;
    let start = if head[1] & 1 == 0 { 9 } else { 7 };
    (start, size)
}

/// The description of AAC by the head of a frame.
pub(crate) fn describe(head: [u8; 2], tones: Tones) -> Option<aac::Config> {
    let object = u32::from(head[0] >> 6) + 1;
    let rate = u32::from(head[0] >> 2 & 15);
    let channels = u32::from(head[0] & 1) << 2 | u32::from(head[1] >> 6);
    // At 24 kHz and below it is nearly always the kind with a second part, and
    // if not, that does no harm.
    let more = match tones {
        Tones::Stereo if channels == 1 => Some(29),
        Tones::Replicated | Tones::Stereo => Some(5),
        Tones::Unknown | Tones::Plain if rate >= 6 && tones == Tones::Unknown => Some(5),
        _ => None,
    };
    let (mut bits, mut count) = (0u64, 0);
    let mut put = |value: u32, len: u32| {
        bits = bits << len | u64::from(value);
        count += len;
    };
    match more.filter(|_| object == 2 && (6..=11).contains(&rate)) {
        Some(more) => [(more, 5), (rate, 4), (channels, 4), (rate - 3, 4), (object, 5), (0, 3)].map(|(v, n)| put(v, n)).len(),
        None => [(object, 5), (rate, 4), (channels, 4), (0, 3)].map(|(v, n)| put(v, n)).len(),
    };
    let bytes = (count as usize).div_ceil(8);
    let raw = (bits << (64 - count)).to_be_bytes();
    aac::Config::parse(raw.get(..bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Of FFmpeg: two seconds of a film of 160 x 90 with a tone.
    const PIECE: &[u8] = include_bytes!("../tests/data/piece.ts");
    const SOUND: &[u8] = include_bytes!("../tests/data/piece.aac");

    fn samples(events: &[Event], kind: usize) -> Vec<&Sample> {
        let of = |e: &'_ Event| matches!(e, Event::Sample(s) if s.kind == kind);
        events.iter().filter(|e| of(e)).filter_map(|e| if let Event::Sample(s) = e { Some(s) } else { None }).collect()
    }

    #[test]
    fn a_piece_of_a_film() {
        let (events, timed) = read(PIECE, Tones::Unknown, true).unwrap();
        assert!(timed);
        let Event::Init(_, [Some(video), Some(audio)]) = &events[0] else { panic!() };
        let Config::Video(shape) = &**video else { panic!() };
        assert_eq!((shape.width, shape.height), (160, 90));
        assert!(matches!(&shape.coding, Coding::Avc { length: 4, sps, pps } if sps.len() == 1 && pps.len() == 1));
        let Config::Audio(sound) = &**audio else { panic!() };
        assert_eq!((sound.rate(), sound.channels()), (48_000, 1));
        let pictures = samples(&events, VIDEO);
        assert_eq!(pictures.len(), 50);
        assert!(pictures[0].key && !pictures[1].key);
        assert!(pictures.windows(2).all(|p| p[0].decoded + p[0].long == p[1].decoded && (39_999..=40_001).contains(&p[0].long)));
        assert!(pictures.iter().all(|p| p.shown >= p.decoded));
        assert!(pictures.iter().any(|p| p.shown > p.decoded + 40_001), "it has pictures out of order");
        // Units with their lengths in front.
        for p in &pictures {
            let mut rest = &p.data[..];
            while let Some((len, after)) = rest.split_first_chunk::<4>() {
                rest = &after[u32::from_be_bytes(*len) as usize..];
            }
            assert!(rest.is_empty());
        }
        let tone = samples(&events, AUDIO);
        assert!((90..=96).contains(&tone.len()), "{}", tone.len());
        assert!(tone.windows(2).all(|p| (p[1].shown - p[0].shown - p[0].long).abs() < 200));
        assert!((tone[0].shown - pictures[0].shown).abs() < 100_000);
        // Nobody wants the pictures.
        let (events, _) = read(PIECE, Tones::Plain, false).unwrap();
        assert!(matches!(&events[0], Event::Init(_, [None, Some(_)])) && samples(&events, VIDEO).is_empty());
    }

    #[test]
    fn plain_sound() {
        let mut tag = b"ID3\x04\0\0\0\0\0\x3fPRIV\0\0\0\x35\0\0com.apple.streaming.transportStreamTimestamp\0".to_vec();
        tag.extend(900_000u64.to_be_bytes());
        for (file, at) in [(SOUND.to_vec(), 0), ([&tag[..], SOUND].concat(), 10_000_000)] {
            let (events, timed) = read(&file, Tones::Plain, true).unwrap();
            assert_eq!(timed, at > 0);
            let tone = samples(&events, AUDIO);
            assert!(tone.len() > 40 && tone[0].shown == at, "{}", tone[0].shown);
        }
        // Said to have a second part: twice the rate, half as many a second.
        let twice = describe([0x58, 0x80], Tones::Replicated).unwrap();
        assert_eq!((twice.rate(), twice.channels()), (48_000, 2));
        assert_eq!(describe([0x58, 0x80], Tones::Plain).unwrap().rate(), 24_000);
        assert_eq!(describe([0x58, 0x40], Tones::Stereo).unwrap().channels(), 2);
        assert_eq!(Tones::of(Some("avc1.4d401e, mp4a.40.5")), Tones::Replicated);
    }

    #[test]
    fn the_clock_begins_anew() {
        let mut work = Work { tones: Tones::Plain, film: Film::default(), sound: Sound::default(), base: Some(WRAP - 90_000) };
        let head = |t: i64| {
            let b = |shift: i64, mask: i64| (t >> shift & mask) as u8;
            [0, 0, 1, 0xe0, 0, 0, 0x80, 0x80, 5, 0x21 | b(30, 7) << 1, b(22, 255), b(15, 127) << 1 | 1, b(7, 255), b(0, 127) << 1 | 1]
        };
        assert_eq!(work.begin(&head(WRAP - 5)).unwrap().times, Some((WRAP - 5, WRAP - 5)));
        assert_eq!(work.begin(&head(90_000)).unwrap().times, Some((WRAP + 90_000, WRAP + 90_000)));
    }

    #[test]
    fn damage_never_panics() {
        assert!(read(b"", Tones::Unknown, true).is_none());
        assert!(read(b"<html>not here</html>", Tones::Unknown, true).is_none());
        for file in [PIECE, SOUND] {
            for at in (0..file.len()).step_by(if file.len() > 20_000 { 97 } else { 13 }) {
                let mut bad = file.to_vec();
                bad[at] ^= 0xff;
                if let Some(from) = bad.get_mut(at + 1) {
                    *from = 0;
                }
                read(&bad, Tones::Unknown, true);
                if at % 5 == 0 {
                    read(&file[..at], Tones::Unknown, true);
                }
            }
        }
    }
}
