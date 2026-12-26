//! Reads Ogg (RFC 3533) with Opus (RFC 7845) or Vorbis, cut into pieces anywhere,
//! for [`webm`](crate::webm) and [`clips`](crate::clips): with the same [`Event`]s as
//! [`matroska`](crate::matroska).
//!
//! A page of Ogg only says when it ends, so the time of a packet comes from the
//! lengths of all packets of its page. There is no list of places: a place for a
//! time is guessed between two that are known, and the end of the file tells how
//! long it is. One stream of sound is played; pages of others are passed over.
//! Every number comes from the page: all reads are checked.

use std::collections::BTreeMap;
use std::sync::Arc;

use lean_sys::aac::{self, decodes_vorbis, MAX_CONFIG, MAX_PACKET};

use crate::segments::{Config, Event, Sample, AUDIO};

/// What every page begins with.
pub(crate) const MARK: [u8; 4] = *b"OggS";
/// Bytes of the head of a page without its table, and of the largest page.
const HEAD: usize = 27;
const MAX_PAGE: usize = HEAD + 255 + 255 * 255;
/// What is read of the end of a file to see how long it is.
pub(crate) const TAIL: usize = 2 * MAX_PAGE;
/// Places that are known, and microseconds between two of them.
const MAX_PLACES: usize = 20_000;
const APART: i64 = 1_000_000;
/// A guess lies so many bytes before the place it means, and is no guess any
/// more within so many.
const MARGIN: u64 = 32 << 10;
const NEAR: u64 = 96 << 10;
/// What a decoder needs before a place, and by how much a second guess is
/// earlier.
const BEFORE: i64 = 100_000;
const EARLIER: i64 = 2_000_000;
/// Bytes that are looked through for a page, for a file that is none; and those that are
/// summed for nothing, besides as many as were read.
const MAX_LOST: u64 = 4 << 20;

type Take<'a> = &'a mut dyn FnMut(Event) -> bool;

/// The check sums of single bytes, by the polynomial 0x04c11db7.
const SUMS: [u32; 256] = {
    let mut out = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut sum = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            sum = if sum >> 31 == 1 { sum << 1 ^ 0x04c1_1db7 } else { sum << 1 };
            bit += 1;
        }
        out[i] = sum;
        i += 1;
    }
    out
};

/// One whole page.
struct Page<'a> {
    len: usize,
    continued: bool,
    first: bool,
    last: bool,
    /// Where it ends, in frames; `None` if no packet ends in it.
    end: Option<i64>,
    serial: u32,
    table: &'a [u8],
    body: &'a [u8],
}

/// What `data` begins with.
enum Found<'a> {
    Page(Page<'a>),
    /// There have to be more bytes first.
    More,
    /// No page; so many bytes were summed to see that.
    Nothing(usize),
}

fn page(data: &[u8]) -> Found<'_> {
    let here = data.len().min(MARK.len());
    if data.get(..here) != MARK.get(..here) || data.get(4).is_some_and(|v| *v != 0) {
        return Found::Nothing(0);
    }
    let read = || {
        let head = data.get(..HEAD)?;
        let table = data.get(HEAD..HEAD + usize::from(head[26]))?;
        let start = HEAD + table.len();
        let len = start + table.iter().map(|n| usize::from(*n)).sum::<usize>();
        Some((head, table, start, data.get(..len)?))
    };
    let Some((head, table, start, all)) = read() else {
        return Found::More;
    };
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    // Its own four bytes count as none.
    let sum = all.iter().enumerate().fold(0u32, |sum, (i, b)| {
        let byte = if (22..26).contains(&i) { 0 } else { *b };
        sum << 8 ^ SUMS[usize::from((sum >> 24) as u8 ^ byte)]
    });
    if sum != word(22) {
        return Found::Nothing(all.len());
    }
    let end = (u64::from(word(10)) << 32 | u64::from(word(6))) as i64;
    Found::Page(Page {
        len: all.len(),
        continued: head[5] & 1 != 0,
        first: head[5] & 2 != 0,
        last: head[5] & 4 != 0,
        end: (0..1 << 56).contains(&end).then_some(end),
        serial: word(14),
        table,
        body: &all[start..],
    })
}

/// What tells the length of a packet of Vorbis: the two sizes of a block, and
/// which of them each mode has.
struct Blocks {
    sizes: [i64; 2],
    modes: Vec<bool>,
}

impl Blocks {
    /// By the first and the third header. The modes are the last thing in that,
    /// and all before them would have to be understood to find them from the
    /// front. So they are read from behind: each has 41 bits, of which 32 are
    /// always zero, and before the first stands how many there are.
    fn read(first: &[u8], third: &[u8]) -> Option<Blocks> {
        let sizes = *first.get(28)?;
        let bit = |at: usize| third.get(at / 8).is_some_and(|b| b >> (at % 8) & 1 == 1);
        let number = |at: usize, n: usize| (0..n).fold(0u32, |v, i| v | u32::from(bit(at + i)) << i);
        // After the name of the header; the last bit that is set ends all.
        let start = 7 * 8;
        let end = (start..third.len() * 8).rev().find(|&at| bit(at))?;
        let (mut at, mut modes, mut found) = (end, Vec::new(), None);
        while modes.len() < 64 && at >= start + 41 + 6 {
            at -= 41;
            if number(at + 1, 32) != 0 || number(at + 33, 8) > 63 {
                break;
            }
            modes.push(bit(at));
            if number(at - 6, 6) as usize + 1 == modes.len() {
                found = Some(modes.len());
            }
        }
        modes.truncate(found?);
        modes.reverse();
        Some(Blocks { sizes: [1 << (sizes & 15), 1 << (sizes >> 4)], modes })
    }

    /// The size of the block in a packet.
    fn of(&self, packet: &[u8]) -> Option<i64> {
        let first = *packet.first()?;
        if first & 1 != 0 {
            return None;
        }
        let bits = usize::BITS - (self.modes.len() - 1).leading_zeros();
        let mode = usize::from(first >> 1) & ((1 << bits) - 1);
        self.modes.get(mode).map(|long| self.sizes[usize::from(*long)])
    }
}

/// The stream that is played.
struct Track {
    serial: u32,
    /// Its headers, until there is a description.
    heads: Vec<Vec<u8>>,
    config: Option<Arc<Config>>,
    rate: i64,
    /// Frames at the start that are not heard.
    early: i64,
    /// Of Vorbis, and the size of the block before.
    blocks: Option<Blocks>,
    before: Option<i64>,
    /// The start of a packet that goes on in the next page; what of it is too
    /// much is only counted.
    part: Vec<u8>,
    long: usize,
    /// The frame that comes next, once that is known, and the first of all.
    next: Option<i64>,
    origin: Option<i64>,
    /// Its last page was here.
    over: bool,
}

impl Track {
    /// By the first packet of a stream.
    fn new(serial: u32, packet: &[u8]) -> Option<Track> {
        let opus = packet.starts_with(b"OpusHead");
        if !opus && !packet.starts_with(b"\x01vorbis") {
            return None;
        }
        let early = match opus {
            true => i64::from(u16::from_le_bytes([*packet.get(10)?, *packet.get(11)?])),
            false => 0,
        };
        Some(Track {
            serial,
            heads: Vec::new(),
            config: None,
            rate: 48_000,
            early,
            blocks: None,
            before: None,
            part: Vec::new(),
            long: 0,
            next: None,
            origin: None,
            over: false,
        })
    }

    /// The packets that end in a page. Of one whose start is missing nothing is
    /// left.
    fn packets(&mut self, page: &Page<'_>) -> Vec<Vec<u8>> {
        let mut torn = page.continued && self.long == 0;
        if !page.continued {
            (self.part, self.long) = (Vec::new(), 0);
        }
        let mut out = Vec::new();
        let mut rest = page.body;
        for &n in page.table {
            let Some((some, after)) = rest.split_at_checked(n.into()) else { break };
            rest = after;
            // The second header has titles, and often a picture: not kept.
            let most = match (&self.config, self.heads.len() + out.len()) {
                (None, 1) => 8,
                (None, _) => MAX_CONFIG,
                _ => MAX_PACKET,
            };
            let room = most.saturating_sub(self.part.len()).min(some.len());
            self.part.extend_from_slice(some.get(..room).unwrap_or_default());
            // One more, as a packet may have no bytes at all so far.
            self.long = self.long.max(1).saturating_add(some.len());
            if n < 255 {
                let packet = std::mem::take(&mut self.part);
                let whole = self.long - 1 == packet.len() || most == 8;
                self.long = 0;
                if std::mem::take(&mut torn) {
                    continue;
                }
                out.push(if whole { packet } else { Vec::new() });
            }
        }
        out
    }

    /// Takes a header. `true` once there is a description; `None` for damage.
    fn head(&mut self, packet: Vec<u8>) -> Option<bool> {
        self.heads.push(packet);
        let config = match &self.heads[..] {
            [first, _] if first.starts_with(b"OpusHead") => aac::Config::of(aac::Codec::Opus, first)?,
            [first, _, third] if first.len() == 30 => {
                // The titles are left out.
                let second = b"\x03vorbis\0\0\0\0\0\0\0\0\x01";
                let mut all = vec![2, first.len() as u8, second.len() as u8];
                all.extend_from_slice(first);
                all.extend_from_slice(second);
                all.extend_from_slice(third);
                self.blocks = Some(Blocks::read(first, third)?);
                aac::Config::of(aac::Codec::Vorbis, &all).filter(|_| decodes_vorbis())?
            }
            heads => return (heads.len() < 3).then_some(false),
        };
        self.rate = i64::from(config.rate()).max(1);
        self.config = Some(Arc::new(Config::Audio(config)));
        self.heads = Vec::new();
        Some(true)
    }

    /// Frames that a packet gives.
    fn frames(&mut self, packet: &[u8]) -> i64 {
        match (&self.blocks, self.config.as_deref()) {
            (Some(blocks), _) => {
                // The first only begins something. Damage changes nothing.
                let Some(size) = blocks.of(packet) else { return 0 };
                let before = self.before.replace(size);
                before.map_or(0, |before| (before + size) / 4)
            }
            (None, Some(Config::Audio(config))) => config.frames(packet).unwrap_or(0) as i64,
            _ => 0,
        }
    }

    /// The time of a frame.
    fn micros(&self, frame: i64) -> i64 {
        let gone = frame.saturating_sub(self.origin.unwrap_or(0)).saturating_sub(self.early);
        (i128::from(gone) * 1_000_000 / i128::from(self.rate)) as i64
    }
}

pub(crate) struct Parser {
    pending: Vec<u8>,
    /// Where `pending` begins in the file.
    place: u64,
    track: Option<Track>,
    /// Looks for the next page, and how many bytes that took so far.
    lost: Option<u64>,
    /// How many more bytes may be summed for nothing.
    credit: u64,
    /// When the stream that is played begins, after others.
    base: i64,
    /// Where its first page with sound is.
    first: Option<u64>,
    /// Where pages are, by the time at which they end.
    places: BTreeMap<i64, u64>,
    /// The end has been asked for.
    asked: bool,
}

impl Parser {
    pub fn new() -> Parser {
        Parser {
            pending: Vec::new(),
            place: 0,
            track: None,
            lost: None,
            credit: MAX_LOST,
            base: 0,
            first: None,
            places: BTreeMap::new(),
            asked: false,
        }
    }

    /// Bytes that wait for more.
    pub fn held(&self) -> usize {
        let part = self.track.as_ref().map_or(0, |t| t.part.capacity());
        self.pending.capacity().saturating_add(part)
    }

    /// The next bytes are those of the file from `place` on, where a page need not
    /// begin.
    pub fn jump(&mut self, place: u64) {
        self.pending = Vec::new();
        self.place = place;
        self.lost = Some(0);
        let start = self.first == Some(place);
        if let Some(track) = &mut self.track {
            (track.part, track.long, track.before, track.over) = (Vec::new(), 0, None, false);
            track.next = track.origin.filter(|_| start);
        }
    }

    /// Up to where the file has been read.
    pub fn time(&self) -> Option<i64> {
        let track = self.track.as_ref()?;
        Some(self.base.saturating_add(track.micros(track.next?)))
    }

    /// A place from which on there is all that is needed for a time, and a time
    /// before which to look if there is not.
    pub fn place_before(&self, at: i64) -> Option<(i64, u64)> {
        let first = self.first_place()?;
        // Of streams one after the other nothing can be guessed.
        if self.base > 0 {
            return Some(first);
        }
        let wanted = at.saturating_sub(BEFORE);
        let before = self.places.range(..=wanted).next_back();
        let (from, start) = before.map_or(first, |(&time, &place)| (time, place));
        let after = self.places.range(wanted.max(from).saturating_add(1)..).next();
        let Some((&to, &end)) = after else {
            return Some((from, start));
        };
        let (long, bytes) = (to.saturating_sub(from), end.saturating_sub(start));
        if bytes <= NEAR || long <= 0 || wanted <= from {
            return Some((from, start));
        }
        let part = (wanted - from) as f64 / long as f64;
        let guess = (start as f64 + bytes as f64 * part) as u64;
        let place = guess.saturating_sub(MARGIN);
        match place > start {
            true => Some((at.saturating_sub(EARLIER).max(from), place)),
            false => Some((from, start)),
        }
    }

    pub fn first_place(&self) -> Option<(i64, u64)> {
        self.first.map(|place| (0, place))
    }

    /// Whether the end of the file is of use now. It is only asked for once.
    pub fn wants_end(&mut self) -> bool {
        self.first.is_some() && !std::mem::replace(&mut self.asked, true)
    }

    /// Takes the end of the file, which begins at `place`, and tells how long all
    /// is, in microseconds.
    pub fn learn_end(&mut self, data: &[u8], place: u64) -> Option<i64> {
        let track = self.track.as_ref()?;
        let starts = data.windows(MARK.len()).enumerate().rev();
        let mut pages = starts.filter(|(_, mark)| *mark == MARK).take(1024);
        let (at, end) = pages.find_map(|(at, _)| match page(data.get(at..)?) {
            Found::Page(page) if page.serial == track.serial => Some((at, page.end?)),
            _ => None,
        })?;
        let time = track.micros(end);
        if time <= 0 {
            return None;
        }
        self.places.insert(time, place.saturating_add(at as u64));
        Some(time)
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
                    at += n;
                    self.place = self.place.saturating_add(n as u64);
                    self.credit = self.credit.saturating_add(n as u64);
                }
                None => break false,
            }
        };
        self.pending = data.get(at..).unwrap_or_default().to_vec();
        good
    }

    /// Does something with the start of `data` and says how many bytes that
    /// took: 0 if there have to be more first, `None` for damage.
    fn step(&mut self, data: &[u8], take: Take<'_>) -> Option<usize> {
        if data.is_empty() {
            return Some(0);
        }
        match page(data) {
            Found::More => Some(0),
            Found::Page(page) => {
                self.lost = None;
                let len = page.len;
                self.page(page, take)?;
                Some(len)
            }
            Found::Nothing(summed) => {
                self.credit = self.credit.checked_sub(summed as u64)?;
                // A file begins with a page.
                let lost = self.lost.or(self.track.is_some().then_some(0))?;
                let next = (1..data.len()).find(|&at| {
                    let rest = data.get(at..).unwrap_or_default();
                    rest.starts_with(&MARK) || rest.len() < MARK.len() && MARK.starts_with(rest)
                });
                let gone = next.unwrap_or(data.len());
                let lost = lost.saturating_add(gone as u64);
                if self.lost.is_none() {
                    // What comes next does not go on with what was before.
                    self.jump(self.place);
                }
                self.lost = Some(lost);
                (lost <= MAX_LOST).then_some(gone)
            }
        }
    }

    fn page(&mut self, page: Page<'_>, take: Take<'_>) -> Option<()> {
        if page.first {
            let busy = |t: &Track| !t.over && t.next.is_none();
            if self.track.as_ref().is_some_and(busy) && self.first.is_none() {
                // Another one beside the one that is played.
                return Some(());
            }
            let packet = page.body.get(..page.table.first().copied()?.into())?;
            let Some(track) = Track::new(page.serial, packet) else {
                return Some(());
            };
            // One after the other, as radio stations send them.
            self.base = self.time().unwrap_or(self.base);
            self.track = Some(track);
        }
        // All others say what they are before any goes on.
        let track = self.track.as_mut()?;
        if page.serial != track.serial {
            return Some(());
        }
        let packets = track.packets(&page);
        if track.config.is_none() {
            for packet in packets {
                // Nothing else is in the page where they end.
                if track.head(packet)? {
                    let config = track.config.clone();
                    return take(Event::Init(f64::INFINITY, [None, config])).then_some(());
                }
            }
            return Some(());
        }
        track.over = page.last;
        let sizes: Vec<i64> = packets.iter().map(|p| track.frames(p)).collect();
        let Some(end) = page.end.filter(|_| !packets.is_empty()) else {
            return Some(());
        };
        let total = sizes.iter().fold(0i64, |sum, n| sum.saturating_add(*n));
        if track.next.is_none() && track.origin.is_some() {
            // After a jump: from its end on the time is known.
            track.next = Some(end);
            return Some(());
        }
        let before = end.saturating_sub(total);
        if track.origin.is_none() {
            // A stream may have begun long ago. One that ends here is cut at its
            // end, not at its start.
            track.origin = Some(before.max(0));
            track.next = Some(if page.last { before.max(0) } else { before });
            if self.base == 0 {
                self.first = Some(self.place);
            }
        }
        let next = track.next.unwrap_or(before);
        // Something is missing in between, unless the end is cut.
        let cut = page.last && end < next.saturating_add(total);
        let mut at = if cut { next } else { before };
        let base = self.base;
        for (packet, frames) in packets.into_iter().zip(sizes) {
            let until = at.saturating_add(frames).min(end);
            let shown = base.saturating_add(track.micros(at));
            let long = base.saturating_add(track.micros(until)).saturating_sub(shown);
            at = at.saturating_add(frames);
            if packet.is_empty() {
                continue;
            }
            let sample = Sample {
                kind: AUDIO,
                decoded: shown,
                shown,
                long: long.max(0),
                key: true,
                data: packet,
            };
            if !take(Event::Sample(sample)) {
                return None;
            }
        }
        track.next = Some(end);
        let time = track.micros(end);
        let near = self.places.range(..=time).next_back();
        let far = near.is_none_or(|(known, _)| time.saturating_sub(*known) >= APART);
        if base == 0 && far && self.places.len() < MAX_PLACES {
            self.places.insert(time, self.place);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPUS: &[u8] = include_bytes!("../tests/data/tone-opus.ogg");
    const VORBIS: &[u8] = include_bytes!("../tests/data/tone-vorbis.ogg");

    #[derive(Default)]
    struct Heard {
        inits: usize,
        samples: Vec<(i64, i64, usize)>,
    }

    fn feed(parser: &mut Parser, bytes: &[u8], each: usize, heard: &mut Heard) -> bool {
        bytes.chunks(each).all(|some| {
            parser.push(some.to_vec(), &mut |event| {
                match event {
                    Event::Init(..) => heard.inits += 1,
                    Event::Sample(s) => heard.samples.push((s.shown, s.long, s.data.len())),
                }
                true
            })
        })
    }

    fn read(bytes: &[u8], each: usize) -> (Parser, Heard) {
        let (mut parser, mut heard) = (Parser::new(), Heard::default());
        assert!(feed(&mut parser, bytes, each, &mut heard));
        (parser, heard)
    }

    /// Both files have three seconds.
    #[test]
    fn times_go_on_without_a_hole() {
        for file in [OPUS, VORBIS] {
            let (parser, heard) = read(file, file.len());
            assert_eq!(heard.inits, 1);
            for pair in heard.samples.windows(2) {
                let end = pair[0].0 + pair[0].1;
                assert!((pair[1].0 - end).abs() <= 1, "{pair:?}");
            }
            let first = heard.samples[0].0;
            assert!((-20_000..=0).contains(&first), "{first}");
            let last = heard.samples.last().unwrap();
            assert!((last.0 + last.1 - 3_000_000).abs() < 1000, "{last:?}");
            assert_eq!(parser.time(), Some(last.0 + last.1));
        }
    }

    #[test]
    fn pieces_give_the_same() {
        for file in [OPUS, VORBIS] {
            let whole = read(file, file.len()).1;
            for each in [1, 7, 1000] {
                assert_eq!(read(file, each).1.samples, whole.samples);
            }
        }
    }

    #[test]
    fn the_end_tells_the_length_and_places_are_found() {
        for file in [OPUS, VORBIS] {
            let (mut parser, whole) = read(file, file.len());
            assert!(parser.wants_end() && !parser.wants_end());
            let long = parser.learn_end(file, 0).unwrap();
            assert!((long - 3_000_000).abs() < 1000, "{long}");
            let (_, place) = parser.place_before(2_000_000).unwrap();
            for from in [place as usize, place as usize + 5, 3000] {
                parser.jump(from as u64);
                assert_eq!(parser.time(), None);
                let mut heard = Heard::default();
                assert!(feed(&mut parser, &file[from..], 500, &mut heard));
                assert_eq!(heard.inits, 0);
                let after = whole.samples.len() - heard.samples.len();
                for (one, other) in heard.samples.iter().zip(&whole.samples[after..]).skip(1) {
                    assert_eq!(one, other);
                }
            }
            // The start is exact.
            let (time, first) = parser.first_place().unwrap();
            assert_eq!(time, 0);
            parser.jump(first);
            let mut heard = Heard::default();
            assert!(feed(&mut parser, &file[first as usize..], 500, &mut heard));
            assert_eq!(heard.samples, whole.samples);
        }
    }

    #[test]
    fn one_stream_after_another() {
        let two = [OPUS, VORBIS].concat();
        let (parser, heard) = read(&two, 4096);
        assert_eq!(heard.inits, 2);
        let end = parser.time().unwrap();
        assert!((end - 6_000_000).abs() < 2000, "{end}");
        assert!(heard.samples.windows(2).all(|p| p[1].0 >= p[0].0 - 20_000));
    }

    /// What only looks like a page costs time each time.
    #[test]
    fn false_pages_have_an_end() {
        let mut mark = MARK.to_vec();
        mark.resize(HEAD - 1, 0);
        mark.resize(HEAD + 255, 255);
        let bad = [OPUS, &mark.repeat(1000)].concat();
        assert!((bad.len() as u64) < MAX_LOST);
        assert!(!feed(&mut Parser::new(), &bad, bad.len(), &mut Heard::default()));
        // One page that is damaged is no reason to stop.
        let mut one = OPUS.to_vec();
        let at = one.len() / 2;
        one[at] ^= 0x55;
        assert!(feed(&mut Parser::new(), &one, 700, &mut Heard::default()));
    }

    #[test]
    fn damage_never_ends_more_than_the_file() {
        assert!(!feed(&mut Parser::new(), b"no Ogg at all", 13, &mut Heard::default()));
        for file in [OPUS, VORBIS] {
            for at in (0..file.len()).step_by(41) {
                let mut bad = file.to_vec();
                bad[at] ^= 0x55;
                let mut heard = Heard::default();
                feed(&mut Parser::new(), &bad, 700, &mut heard);
                assert!(heard.samples.iter().all(|s| s.1 >= 0 && s.0 < 4_000_000));
                feed(&mut Parser::new(), &file[..at], 700, &mut heard);
            }
        }
    }
}
