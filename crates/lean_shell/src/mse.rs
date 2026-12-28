//! What script has given a `MediaSource`: coded samples in memory, by time, for
//! the player in [`mse_play`](crate::mse_play). Goes by the "coded frame
//! processing" and "coded frame eviction" of the Media Source Extensions.
//!
//! Script calls and the player reads, each on its own thread, so all is behind
//! one lock that is held for the time of one call. What is kept counts against
//! the limit that all players share ([`HELD`]) and one of each buffer. Times are
//! in microseconds in here.

mod audio;

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_js::{BufferSettings, MediaAppended, SourceAnswer, SourceOrder};

use crate::codecs::kind_of;
use crate::held::Held;
use crate::matroska::{self, Use};
use crate::ogg;
use crate::segments::{self, Config, Event, Sample, AUDIO, VIDEO};
use crate::stream::HELD;

/// Bytes of a buffer with and without pictures.
const MAX_VIDEO: usize = 100 << 20;
const MAX_AUDIO: usize = 12 << 20;
/// Buffers of a source, and samples of a track.
const MAX_BUFFERS: usize = 8;
const MAX_UNITS: usize = 200_000;
/// What a sample takes besides its bytes, about.
const COST: usize = 256;
/// Holes that are played over.
pub(crate) const GAP: i64 = 150_000;
/// How far samples may be apart and still be one range.
const MAX_JOIN: i64 = 125_000;
/// The first sample may lie this much before the start.
const EARLY: i64 = 100_000;

/// What a type says is inside, by [`VIDEO`] and [`AUDIO`].
type Kinds = [bool; 2];

// ----- types -----

/// The parts of a type: its name and its parameters, in small letters.
fn mime_parts(mime: &str) -> Option<(String, Vec<(String, String)>)> {
    if mime.len() > 1000 {
        return None;
    }
    let mut parts = vec![String::new()];
    let mut quoted = false;
    for c in mime.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => parts.push(String::new()),
            c => parts.last_mut()?.push(c.to_ascii_lowercase()),
        }
    }
    let mut parts = parts.into_iter();
    let essence = parts.next()?.trim().to_owned();
    let mut params = Vec::new();
    for part in parts.filter(|p| !p.trim().is_empty()) {
        let (name, value) = part.split_once('=')?;
        params.push((name.trim().to_owned(), value.trim().to_owned()));
    }
    (!quoted).then_some((essence, params))
}

/// What is in media of this type if all of it can be played, which for some
/// codecs depends on the machine.
fn kinds(mime: &str) -> Option<Kinds> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let (essence, params) = mime_parts(mime)?;
    let (film, webm) = match essence.as_str() {
        "audio/mpeg" | "audio/aac" if params.is_empty() => return Some([false, true]),
        "video/mp4" => (true, false),
        "audio/mp4" => (false, false),
        "video/webm" => (true, true),
        "audio/webm" => (false, true),
        _ => return None,
    };
    let mut found = [false; 2];
    let (mut width, mut height) = (0.0, 0.0);
    for (name, value) in &params {
        // What some sites ask for besides, to see whether the answer is honest.
        let number = value.parse::<f64>().ok().filter(|n| n.is_finite());
        match name.as_str() {
            "codecs" => {
                for codec in value.split(',') {
                    let codec = codec.trim();
                    let usual = codec_kind(codec).filter(|_| !webm);
                    let kind = usual.or_else(|| kind_of(codec, webm))?;
                    if kind == VIDEO && !film || std::mem::replace(found.get_mut(kind)?, true) {
                        return None;
                    }
                }
            }
            "width" => width = number?,
            "height" => height = number?,
            "framerate" if !(0.0..=240.0).contains(&number?) => return None,
            "channels" if !(0.0..=8.0).contains(&number?) => return None,
            // Only the usual brightness, and nothing that is locked.
            "eotf" if value != "bt709" => return None,
            "cryptoblockformat" => return None,
            _ => {}
        }
    }
    // Without codecs nobody can tell.
    let fits = width >= 0.0
        && height >= 0.0
        && width <= 8192.0
        && height <= 8192.0
        && width * height <= 4096.0 * 2304.0;
    (fits && found != [false; 2]).then_some(found)
}

/// Of the codecs that every machine has, in MP4.
fn codec_kind(codec: &str) -> Option<usize> {
    if matches!(
        codec,
        "mp4a.40.2" | "mp4a.40.02" | "mp4a.40.5" | "mp4a.40.05" | "mp4a.40.29" | "mp4a.67"
    ) {
        return Some(AUDIO);
    }
    None
}

/// What `MediaSource.isTypeSupported` says.
pub(crate) fn supports(mime: &str) -> bool {
    kinds(mime).is_some()
}

// ----- the samples of one track -----

/// Where a sample is in the order of decoding: when its group of pictures
/// begins, the number of that, and its own number. So a group is never mixed
/// with another one, however their times overlap.
pub(crate) type Key = (i64, u64, u64);

const FIRST: Key = (i64::MIN, 0, 0);
const LAST: Key = (i64::MAX, u64::MAX, u64::MAX);

/// A coded sample that is kept.
pub(crate) struct Unit {
    /// When it is decoded; never later than `shown`.
    pub decoded: i64,
    pub shown: i64,
    pub key: bool,
    pub config: Arc<Config>,
    pub data: Vec<u8>,
}

struct Lane {
    config: Arc<Config>,
    units: BTreeMap<Key, Arc<Unit>>,
    /// All of them by the time they are shown, with their length.
    shown: BTreeMap<(i64, Key), i64>,
    /// Those at which decoding can start.
    keys: BTreeMap<(i64, Key), ()>,
    bytes: usize,
    /// What [`ranges`](Self::ranges) has found.
    found: Option<Vec<(i64, i64)>>,
    maximum: Option<i64>,
    longest: i64,
    /// Of the last sample: when it was decoded, and for how long it is shown.
    last: Option<(i64, i64)>,
    /// The end of what came since the last jump in time.
    end: Option<i64>,
    /// Nothing is taken before a sample at which decoding can start.
    waits: bool,
    /// The group that samples go to, and the next number.
    group: (i64, u64),
    next: u64,
}

impl Lane {
    fn new(config: Arc<Config>) -> Lane {
        Lane {
            config,
            units: BTreeMap::new(),
            shown: BTreeMap::new(),
            keys: BTreeMap::new(),
            bytes: 0,
            found: None,
            maximum: Some(0),
            longest: 0,
            last: None,
            end: None,
            waits: true,
            group: (0, 0),
            next: 0,
        }
    }

    fn jump(&mut self) {
        (self.last, self.end, self.waits) = (None, None, true);
    }

    fn insert(&mut self, unit: Unit, long: i64) {
        self.next += 1;
        if unit.key {
            self.group = (unit.decoded, self.next);
        }
        let key = (self.group.0, self.group.1, self.next);
        self.bytes = self.bytes.saturating_add(unit.data.len() + COST);
        if let Some(maximum) = &mut self.maximum {
            *maximum = (*maximum).max(unit.shown.saturating_add(long));
        }
        self.shown.insert((unit.shown, key), long);
        if unit.key {
            self.keys.insert((unit.shown, key), ());
        }
        self.units.insert(key, Arc::new(unit));
        self.longest = self.longest.max(long);
        self.found = None;
    }

    fn take(&mut self, key: Key) {
        if let Some(unit) = self.units.remove(&key) {
            self.bytes = self.bytes.saturating_sub(unit.data.len() + COST);
            if let Some(long) = self.shown.remove(&(unit.shown, key)) {
                if self.maximum == Some(unit.shown.saturating_add(long)) {
                    self.maximum = None;
                }
            }
            self.keys.remove(&(unit.shown, key));
            self.found = None;
        }
    }

    /// Removes a sample and those of its group after it, which need it.
    fn take_group(&mut self, key: Key) {
        self.take(key);
        let rest = (
            Bound::Excluded(key),
            Bound::Included((key.0, key.1, u64::MAX)),
        );
        while let Some((&next, _)) = self.units.range(rest).next() {
            self.take(next);
        }
    }

    /// Removes what is shown from `from` on and before `to`.
    fn remove(&mut self, from: i64, to: i64) {
        if from >= to {
            return;
        }
        while let Some((&(_, key), _)) = self.shown.range((from, FIRST)..(to, FIRST)).next() {
            self.take_group(key);
        }
    }

    /// What is here, in order and apart from each other.
    fn ranges(&mut self) -> &[(i64, i64)] {
        let join = self.longest.saturating_mul(2).clamp(1000, MAX_JOIN);
        let shown = &self.shown;
        self.found.get_or_insert_with(|| {
            let mut out: Vec<(i64, i64)> = Vec::new();
            for (&(from, _), long) in shown {
                let (from, to) = (from.max(0), from.saturating_add(*long).max(0));
                match out.last_mut() {
                    Some(last) if from <= last.1.saturating_add(join) => last.1 = last.1.max(to),
                    _ => out.push((from, to)),
                }
            }
            out
        })
    }

    fn finish(&mut self) -> i64 {
        *self.maximum.get_or_insert_with(|| {
            self.shown.iter().fold(0, |end, ((at, _), long)| end.max(at.saturating_add(*long)))
        })
    }

    /// Up to where it can play from `at` without a stop; `None` if it is not
    /// here.
    fn span(&mut self, at: i64) -> Option<i64> {
        let ranges = self.ranges();
        let first = ranges.partition_point(|r| r.1.saturating_add(GAP) < at);
        let mut rest = ranges.get(first..)?.iter();
        let mut end = rest.next().filter(|r| r.0 <= at.saturating_add(GAP))?.1;
        for r in rest {
            if r.0 > end.max(at).saturating_add(GAP) {
                break;
            }
            end = r.1;
        }
        Some(end)
    }

    /// Makes room for `need` bytes while `at` plays: takes what is behind it
    /// first, then what is far ahead and not next to it.
    fn evict(&mut self, at: i64, need: usize) {
        let goal = self.bytes.saturating_sub(need);
        let playing = self.keys.range(..=(at, LAST)).next_back();
        let behind = playing.map_or(at, |(k, ())| k.0);
        while self.bytes > goal {
            match self.shown.first_key_value() {
                Some((&(shown, key), &long)) if shown.saturating_add(long) <= behind => {
                    self.take_group(key);
                }
                _ => break,
            }
        }
        while self.bytes > goal {
            let here = self.span(at).unwrap_or(at);
            // Where script is just adding something stays, too.
            let adding = self.group;
            match self.keys.last_key_value() {
                Some((&(shown, key), ())) if shown > here && (key.0, key.1) != adding => {
                    self.take_group(key);
                }
                _ => break,
            }
        }
    }
}

// ----- one SourceBuffer -----

/// What becomes of samples on their way in.
struct Timeline {
    kinds: Kinds,
    /// Of a file, whose tracks nobody has told.
    free: bool,
    /// The tracks come one after the other, so that a jump of one says nothing
    /// about the other.
    apart: bool,
    lanes: [Option<Lane>; 2],
    offset: i64,
    sequence: bool,
    /// Between which times samples are taken.
    window: (i64, i64),
    /// Where the next group goes, in the mode `sequence`.
    start: Option<i64>,
    end: i64,
    /// Of an initialisation segment in this call.
    duration: Option<f64>,
}

/// Reads the container that script has named.
enum Parser {
    Audio(audio::Frames),
    Mp4(segments::Parser),
    WebM(Box<matroska::Parser>),
    /// Only of a file.
    Ogg(Box<ogg::Parser>),
}

impl Parser {
    fn of(mime: &str) -> Parser {
        let essence = mime_parts(mime).map(|p| p.0);
        match essence.as_deref() {
            Some(audio @ ("audio/mpeg" | "audio/aac")) => {
                Parser::Audio(audio::Frames::new(audio == "audio/mpeg"))
            }
            Some("audio/webm" | "video/webm") => {
                Parser::WebM(Box::new(matroska::Parser::new(Use::Script)))
            }
            _ => Parser::Mp4(segments::Parser::default()),
        }
    }

    fn held(&self) -> usize {
        match self {
            Parser::Audio(p) => p.rest.len(),
            Parser::Mp4(p) => p.held(),
            Parser::WebM(p) => p.held(),
            Parser::Ogg(p) => p.held(),
        }
    }

    fn is_inside(&self) -> bool {
        match self {
            Parser::Audio(p) => !p.rest.is_empty(),
            Parser::Mp4(p) => p.is_inside(),
            Parser::WebM(p) => p.is_inside(),
            Parser::Ogg(_) => false,
        }
    }

    fn reset(&mut self) {
        match self {
            Parser::Audio(p) => p.reset(),
            Parser::Mp4(p) => p.reset(),
            Parser::WebM(p) => p.reset(),
            Parser::Ogg(_) => {}
        }
    }

    fn push(&mut self, bytes: Vec<u8>, take: &mut dyn FnMut(Event) -> bool) -> bool {
        match self {
            Parser::Audio(p) => p.push(bytes, take),
            Parser::Mp4(p) => p.push(bytes, take),
            Parser::WebM(p) => p.push(bytes, take),
            Parser::Ogg(p) => p.push(bytes, take),
        }
    }
}

struct Buffer {
    parser: Parser,
    line: Timeline,
    held: Held,
}

impl Timeline {
    fn new(kinds: Kinds) -> Timeline {
        Timeline {
            kinds,
            free: false,
            apart: false,
            lanes: [None, None],
            offset: 0,
            sequence: false,
            window: (0, i64::MAX),
            start: None,
            end: 0,
            duration: None,
        }
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Lane> {
        self.lanes.iter_mut().flatten()
    }

    fn bytes(&mut self) -> usize {
        self.all().map(|l| l.bytes).sum()
    }

    /// `false` for what does not fit to what has come before.
    fn take(&mut self, event: Event) -> bool {
        match event {
            Event::Init(duration, configs) => {
                let own = [configs[VIDEO].is_some(), configs[AUDIO].is_some()];
                if self.free {
                    self.kinds = own;
                }
                if own != self.kinds {
                    return false;
                }
                for (lane, config) in self.lanes.iter_mut().zip(configs) {
                    let Some(config) = config else { continue };
                    match lane {
                        // The same once more is no reason to begin anew.
                        Some(lane) if lane.config == config => lane.waits = true,
                        Some(lane) => (lane.config, lane.waits) = (config, true),
                        None => *lane = Some(Lane::new(config)),
                    }
                }
                self.duration = Some(duration);
                true
            }
            Event::Sample(sample) => self.sample(sample),
        }
    }

    /// The same for what was read elsewhere, piece by piece: one that says again
    /// what is known goes on where the last one ended.
    fn add(&mut self, event: Event) -> bool {
        let configs = match event {
            Event::Sample(sample) => return self.sample(sample),
            Event::Init(_, configs) => configs,
        };
        for (lane, config) in self.lanes.iter_mut().zip(configs) {
            let Some(config) = config else { continue };
            match lane {
                Some(lane) if lane.config == config => {}
                Some(lane) => (lane.config, lane.waits) = (config, true),
                None => *lane = Some(Lane::new(config)),
            }
        }
        true
    }

    fn sample(&mut self, sample: Sample) -> bool {
        let long = sample.long.max(1);
        let (mut shown, mut decoded) = (0, 0);
        // A second time after a jump.
        for _ in 0..2 {
            if self.sequence {
                if let Some(start) = self.start.take() {
                    self.offset = start.saturating_sub(sample.shown);
                    self.end = start;
                    self.all().for_each(|l| l.waits = true);
                }
            }
            shown = sample.shown.saturating_add(self.offset);
            decoded = sample.decoded.saturating_add(self.offset);
            let Some(lane) = self.lanes.get(sample.kind).and_then(Option::as_ref) else {
                return true;
            };
            let jumps = lane.last.is_some_and(|(last, long)| {
                decoded < last || decoded.saturating_sub(last) > long.saturating_mul(2)
            });
            if !jumps {
                break;
            }
            if self.sequence {
                self.start = Some(self.end);
            } else {
                self.end = shown;
            }
            let (apart, kind) = (self.apart, sample.kind);
            let lanes = self.lanes.iter_mut().enumerate();
            let jumps = lanes.filter(|(at, _)| !apart || *at == kind);
            jumps.filter_map(|(_, lane)| lane.as_mut()).for_each(Lane::jump);
        }
        let end = shown.saturating_add(long);
        let from = match self.window.0 {
            0 => -EARLY,
            n => n,
        };
        let outside = shown < from || end > self.window.1.saturating_add(1000);
        let Some(lane) = self.lanes.get_mut(sample.kind).and_then(Option::as_mut) else {
            return true;
        };
        if outside {
            lane.waits = true;
            return true;
        }
        if lane.waits && !sample.key {
            return true;
        }
        if lane.units.len() >= MAX_UNITS {
            return false;
        }
        lane.waits = false;
        // What was there at this time goes.
        match lane.end {
            None => lane.remove(shown, end),
            Some(before) if before <= shown => lane.remove(before, end),
            Some(_) => {}
        }
        let unit = Unit {
            decoded: decoded.min(shown),
            shown,
            key: sample.key,
            config: lane.config.clone(),
            data: sample.data,
        };
        lane.insert(unit, long);
        lane.last = Some((decoded, long));
        lane.end = Some(lane.end.map_or(end, |e| e.max(end)));
        self.end = self.end.max(end);
        true
    }

    /// What all tracks have.
    fn buffered(&mut self, ended: bool) -> Vec<(i64, i64)> {
        let finish = self.all().map(Lane::finish).max().unwrap_or(0);
        let mut out: Option<Vec<(i64, i64)>> = None;
        for lane in self.all() {
            let mut own = lane.ranges().to_vec();
            if let Some(last) = own.last_mut().filter(|_| ended) {
                last.1 = finish;
            }
            out = Some(match out {
                None => own,
                Some(other) => common(&other, &own),
            });
        }
        out.unwrap_or_default()
    }
}

/// What is in both lists.
fn common(a: &[(i64, i64)], b: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        let (from, to) = (x.0.max(y.0), x.1.min(y.1));
        if from < to {
            out.push((from, to));
        }
        if x.1 < y.1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

impl Buffer {
    fn limit(&self) -> usize {
        match self.line.kinds[VIDEO] {
            true => MAX_VIDEO,
            false => MAX_AUDIO,
        }
    }

    /// Makes what is taken of the common room what is really held.
    fn settle(&mut self) -> bool {
        let used = self.line.bytes().saturating_add(self.parser.held());
        let more = self.held.bytes().saturating_sub(used);
        self.held.give_back(more);
        self.held.grow_to(used)
    }

    /// Takes room for `need` more bytes, if there is any.
    fn reserve(&mut self, need: usize, at: i64) -> bool {
        let limit = self.limit();
        if need > limit {
            return false;
        }
        let all = self.held.bytes().saturating_add(need);
        if all <= limit && self.held.grow_to(all) {
            return true;
        }
        let over = all.saturating_sub(limit).max(need);
        let mut left = over;
        for lane in self.line.all() {
            let before = lane.bytes;
            lane.evict(at, left);
            left = left.saturating_sub(before.saturating_sub(lane.bytes));
        }
        self.settle();
        let all = self.held.bytes().saturating_add(need);
        all <= limit && self.held.grow_to(all)
    }

    fn append(&mut self, bytes: Vec<u8>, at: i64) -> Option<MediaAppended> {
        if !self.reserve(bytes.len(), at) {
            return None;
        }
        self.line.duration = None;
        let line = &mut self.line;
        let generated = matches!(self.parser, Parser::Audio(_));
        let good = self.parser.push(bytes, &mut |event| {
            if generated {
                if let Event::Sample(sample) = event {
                    let long = sample.long;
                    // Every generated frame begins at timestampOffset. Advance
                    // even across frames discarded by the append window.
                    if !line.sample(sample) {
                        return false;
                    }
                    line.offset = line.offset.saturating_add(long);
                    return line.bytes() <= MAX_AUDIO;
                }
            }
            line.take(event)
        });
        // With what the samples take besides their bytes.
        let fits = self.settle();
        let ready = |kind: usize| self.line.lanes.get(kind).is_some_and(Option::is_some);
        let kinds = (ready(VIDEO), ready(AUDIO));
        Some(MediaAppended {
            damaged: !good || !fits,
            duration: self.line.duration,
            offset: seconds(self.line.offset),
            end: seconds(self.line.all().map(Lane::finish).max().unwrap_or(0)),
            has_video: kinds.0,
            has_audio: kinds.1,
        })
    }

    /// `false` if a segment is under way.
    fn set(&mut self, to: &BufferSettings) -> bool {
        let line = &mut self.line;
        let offset = micros(to.offset);
        if matches!(self.parser, Parser::Audio(_)) && !to.sequence {
            return false;
        }
        if self.parser.is_inside() && (offset != line.offset || to.sequence != line.sequence) {
            return false;
        }
        if to.sequence && !line.sequence {
            line.start = Some(line.end);
        } else if to.sequence && offset != line.offset {
            line.start = Some(offset);
        }
        (line.offset, line.sequence) = (offset, to.sequence);
        line.window = (micros(to.window.0), micros(to.window.1));
        true
    }

    /// Script says that nothing more comes, so nothing waits for more.
    fn finish(&mut self) {
        let line = &mut self.line;
        if let Parser::WebM(p) = &mut self.parser {
            p.finish(&mut |event| line.take(event));
        }
        self.settle();
    }

    fn reset(&mut self) {
        self.parser.reset();
        self.line.all().for_each(Lane::jump);
        if self.line.sequence {
            self.line.start = Some(self.line.end);
        }
        self.settle();
    }
}

// ----- the source -----

pub(crate) fn micros(seconds: f64) -> i64 {
    (seconds * 1e6).round() as i64
}

pub(crate) fn seconds(micros: i64) -> f64 {
    micros as f64 / 1e6
}

/// What events take, with all that is around their bytes.
pub(crate) fn weight(events: &[Event]) -> usize {
    events.iter().fold(0, |sum: usize, event| match event {
        Event::Sample(s) => sum.saturating_add(s.data.len()).saturating_add(COST),
        Event::Init(..) => sum.saturating_add(COST),
    })
}

struct Inner {
    buffers: BTreeMap<u32, Buffer>,
    next: u32,
    /// `NaN` until something says it.
    duration: f64,
    ended: bool,
}

/// All buffers of a `MediaSource`.
pub(crate) struct Stock(Mutex<Inner>);

impl Default for Stock {
    fn default() -> Stock {
        Stock(Mutex::new(Inner {
            buffers: BTreeMap::new(),
            next: 0,
            duration: f64::NAN,
            ended: false,
        }))
    }
}

/// What the player wants to know first.
pub(crate) struct Info {
    pub duration: f64,
    pub ended: bool,
    /// The end of the last sample.
    pub finish: i64,
    /// Of the pictures; none for sound only.
    pub size: Option<(u32, u32)>,
    pub has_audio: bool,
}

impl Inner {
    fn lane(&mut self, kind: usize) -> Option<&mut Lane> {
        let mut all = self.buffers.values_mut();
        all.find_map(|b| b.line.lanes.get_mut(kind)?.as_mut())
    }

    fn order(&mut self, order: SourceOrder) -> SourceAnswer {
        let id = match &order {
            SourceOrder::Add(mime) => {
                let Some(kinds) = kinds(mime) else {
                    return SourceAnswer::Refused;
                };
                if self.buffers.len() >= MAX_BUFFERS {
                    return SourceAnswer::Full;
                }
                self.next = self.next.saturating_add(1);
                let parser = Parser::of(mime);
                let mut line = Timeline::new(kinds);
                line.sequence = matches!(parser, Parser::Audio(_));
                let buffer = Buffer {
                    parser,
                    line,
                    held: HELD.share(),
                };
                self.buffers.insert(self.next, buffer);
                return SourceAnswer::Buffer(self.next);
            }
            SourceOrder::Duration(duration) => {
                self.duration = *duration;
                return SourceAnswer::Done;
            }
            SourceOrder::Ended(ended) => {
                self.ended = *ended;
                if *ended {
                    self.buffers.values_mut().for_each(Buffer::finish);
                }
                return SourceAnswer::Done;
            }
            SourceOrder::Drop(id) => {
                self.buffers.remove(id);
                return SourceAnswer::Done;
            }
            SourceOrder::Append { buffer, .. }
            | SourceOrder::Remove { buffer, .. }
            | SourceOrder::Reset(buffer)
            | SourceOrder::Retype(buffer, _)
            | SourceOrder::Set(buffer, _)
            | SourceOrder::Buffered(buffer) => *buffer,
        };
        let ended = self.ended;
        let Some(buffer) = self.buffers.get_mut(&id) else {
            return SourceAnswer::Refused;
        };
        match order {
            SourceOrder::Append { bytes, at, .. } => {
                let Some(done) = buffer.append(bytes, micros(at)) else {
                    return SourceAnswer::Full;
                };
                if let Some(duration) = done.duration.filter(|_| self.duration.is_nan()) {
                    self.duration = duration;
                }
                // Never true while nobody knows it.
                if done.end > self.duration {
                    self.duration = done.end;
                }
                SourceAnswer::Appended(done)
            }
            SourceOrder::Remove { from, to, .. } => {
                let (from, to) = (micros(from), micros(to));
                // What begins a little before the start belongs to it.
                let from = if from <= 0 { i64::MIN } else { from };
                buffer.line.all().for_each(|l| l.remove(from, to));
                buffer.settle();
                SourceAnswer::Done
            }
            SourceOrder::Reset(_) => {
                buffer.reset();
                SourceAnswer::Done
            }
            SourceOrder::Retype(_, mime) => match kinds(&mime) {
                // Tracks can neither come nor go.
                Some(kinds) if kinds == buffer.line.kinds => {
                    buffer.reset();
                    let next = Parser::of(&mime);
                    if matches!(next, Parser::Audio(_)) {
                        buffer.line.sequence = true;
                        buffer.line.start = Some(buffer.line.end);
                    }
                    // Keep the initialisation segment within the same container.
                    if matches!(next, Parser::Audio(_))
                        || std::mem::discriminant(&next) != std::mem::discriminant(&buffer.parser)
                    {
                        buffer.parser = next;
                    }
                    SourceAnswer::Done
                }
                _ => SourceAnswer::Refused,
            },
            SourceOrder::Set(_, settings) => match buffer.set(&settings) {
                true => SourceAnswer::Done,
                false => SourceAnswer::Refused,
            },
            _ => {
                let ranges = buffer.line.buffered(ended);
                let ranges = ranges.iter().map(|r| (seconds(r.0), seconds(r.1)));
                SourceAnswer::Ranges(ranges.collect())
            }
        }
    }
}

impl Stock {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Does what script wants.
    pub fn order(&self, order: SourceOrder) -> SourceAnswer {
        self.lock().order(order)
    }

    // ----- the side of a file, see `webm` -----

    /// The only buffer of a file.
    pub const FILE: u32 = 1;

    /// For a file of WebM, or of Ogg.
    pub fn of_file(purpose: Use, is_ogg: bool) -> Stock {
        Stock::with(match is_ogg {
            true => Parser::Ogg(Box::new(ogg::Parser::new())),
            false => Parser::WebM(Box::new(matroska::Parser::new(purpose))),
        })
    }

    /// For a stream of pieces, see [`give`](Self::give).
    pub fn of_stream() -> Stock {
        let stock = Stock::with(Parser::Mp4(segments::Parser::default()));
        stock.file(|b| b.line.apart = true);
        stock
    }

    /// Takes pieces that were read elsewhere, each with what is added to its
    /// times, while `at` plays. `false` if there is no room for them.
    pub fn give(&self, pieces: Vec<(Vec<Event>, i64)>, at: i64) -> bool {
        let need = pieces.iter().fold(0usize, |sum, p| sum.saturating_add(weight(&p.0)));
        let mut kinds = [false; 2];
        for event in pieces.iter().flat_map(|p| &p.0) {
            if let Event::Init(_, own) = event {
                kinds = [kinds[VIDEO] || own[VIDEO].is_some(), kinds[AUDIO] || own[AUDIO].is_some()];
            }
        }
        let done = self.file(|b| {
            let old = b.line.kinds;
            b.line.kinds = [old[VIDEO] || kinds[VIDEO], old[AUDIO] || kinds[AUDIO]];
            if !b.reserve(need, at) {
                return false;
            }
            let good = pieces.into_iter().all(|(events, offset)| {
                b.line.offset = offset;
                events.into_iter().all(|event| b.line.add(event))
            });
            b.settle() && good
        });
        done == Some(true)
    }

    fn with(parser: Parser) -> Stock {
        let stock = Stock::default();
        let mut line = Timeline::new([false; 2]);
        line.free = true;
        let buffer = Buffer {
            parser,
            line,
            held: HELD.share(),
        };
        stock.lock().buffers.insert(Stock::FILE, buffer);
        stock
    }

    fn file<T>(&self, work: impl FnOnce(&mut Buffer) -> T) -> Option<T> {
        self.lock().buffers.get_mut(&Stock::FILE).map(work)
    }

    /// Asks what reads the file.
    pub fn webm<T>(&self, ask: impl FnOnce(&mut matroska::Parser) -> T) -> Option<T> {
        self.file(|b| match &mut b.parser {
            Parser::WebM(p) => Some(ask(p)),
            _ => None,
        })?
    }

    /// The same for Ogg.
    pub fn ogg<T>(&self, ask: impl FnOnce(&mut ogg::Parser) -> T) -> Option<T> {
        self.file(|b| match &mut b.parser {
            Parser::Ogg(p) => Some(ask(p)),
            _ => None,
        })?
    }

    /// From where a file is read for a time, and the time that is there.
    pub fn place_before(&self, at: i64) -> Option<(i64, u64)> {
        self.file(|b| match &b.parser {
            Parser::WebM(p) => p.place_before(at),
            Parser::Ogg(p) => p.place_before(at),
            Parser::Mp4(_) | Parser::Audio(_) => None,
        })?
    }

    /// The first place of a file that is known.
    pub fn first_place(&self) -> Option<(i64, u64)> {
        self.file(|b| match &b.parser {
            Parser::WebM(p) => p.first_place(),
            Parser::Ogg(p) => p.first_place(),
            Parser::Mp4(_) | Parser::Audio(_) => None,
        })?
    }

    /// The next bytes of the file, while `at` plays.
    pub fn feed(&self, bytes: Vec<u8>, at: f64) -> SourceAnswer {
        let buffer = Stock::FILE;
        self.order(SourceOrder::Append { buffer, bytes, at })
    }

    /// Up to where the file has been read.
    pub fn time(&self) -> Option<i64> {
        self.file(|b| match &b.parser {
            Parser::WebM(p) => p.time(),
            Parser::Ogg(p) => p.time(),
            Parser::Mp4(_) | Parser::Audio(_) => None,
        })?
    }

    /// Bytes that are kept.
    pub fn bytes(&self) -> usize {
        self.file(|b| b.line.bytes()).unwrap_or(0)
    }

    /// Forgets all samples: what comes next is from another place of the file.
    pub fn clear(&self, place: u64) {
        self.file(|b| {
            match &mut b.parser {
                Parser::WebM(p) => p.jump(place),
                Parser::Ogg(p) => p.jump(place),
                Parser::Mp4(_) | Parser::Audio(_) => {}
            }
            for lane in b.line.all() {
                let next = lane.next;
                *lane = Lane::new(lane.config.clone());
                // No key is given out twice.
                lane.next = next;
            }
            b.settle();
        });
        self.order(SourceOrder::Ended(false));
    }

    /// Forgets what is not needed to play from `at` on.
    pub fn trim(&self, at: i64) {
        self.file(|b| {
            for lane in b.line.all() {
                let start = lane.keys.range(..=(at, LAST)).next_back();
                if let Some(start) = start.map(|(key, ())| key.0) {
                    lane.remove(i64::MIN, start);
                }
            }
            b.settle();
        });
    }

    /// The first time from `at` on for which there is something of all tracks.
    pub fn first_after(&self, at: i64) -> Option<i64> {
        let ranges = self.file(|b| b.line.buffered(false))?;
        let next = ranges.iter().find(|r| r.1 > at)?;
        Some(next.0.max(at))
    }

    // ----- the side of the player -----

    /// `None` until every buffer knows its tracks.
    pub fn info(&self) -> Option<Info> {
        let mut s = self.lock();
        let known = |b: &Buffer| b.line.lanes.iter().any(Option::is_some);
        if s.buffers.is_empty() || !s.buffers.values().all(known) {
            return None;
        }
        let size = s.lane(VIDEO).and_then(|l| match &*l.config {
            Config::Video(shape) => Some((shape.width, shape.height)),
            Config::Audio(_) => None,
        });
        let has_audio = s.lane(AUDIO).is_some();
        let finish = [VIDEO, AUDIO].map(|kind| s.lane(kind).map_or(0, Lane::finish));
        Some(Info {
            duration: s.duration,
            ended: s.ended,
            finish: finish[0].max(finish[1]),
            size,
            has_audio,
        })
    }

    /// Up to where it can play from `at` without a stop, `None` if `at` is not
    /// here. `kinds` are the tracks that matter. After the end of the stream
    /// tracks that are shorter than others are no hindrance.
    pub fn span(&self, at: i64, wanted: Kinds) -> Option<i64> {
        let mut s = self.lock();
        let ended = s.ended;
        let mut end = i64::MAX;
        for kind in [VIDEO, AUDIO] {
            if !wanted.get(kind).copied().unwrap_or(false) {
                continue;
            }
            let Some(lane) = s.lane(kind) else { continue };
            let finish = lane.finish();
            let own = match lane.span(at) {
                Some(to) if to >= finish && ended => i64::MAX,
                Some(to) => to,
                None if ended && at >= finish => i64::MAX,
                None => return None,
            };
            end = end.min(own);
        }
        Some(end)
    }

    /// The picture that decoding for `at` starts with, and when it is shown,
    /// which can be a little later.
    pub fn picture_before(&self, at: i64) -> Option<(Key, i64)> {
        let mut s = self.lock();
        let lane = s.lane(VIDEO)?;
        let before = lane.keys.range(..=(at, LAST)).next_back();
        let near = (at, LAST)..=(at.saturating_add(GAP), LAST);
        let found = before.or_else(|| lane.keys.range(near).next());
        found.map(|(&(shown, key), ())| (key, shown))
    }

    /// The sample after which sound for `at` is to be read; `None` for the
    /// first. Two more are read before it, as each needs the one before.
    pub fn sound_before(&self, at: i64) -> Option<Key> {
        let mut s = self.lock();
        let lane = s.lane(AUDIO)?;
        let mut before = lane.shown.range(..=(at, LAST)).rev().map(|(k, _)| k.1);
        let config = &lane.units.get(&before.next()?)?.config;
        for key in before.take(3) {
            let own = lane.units.get(&key);
            // Another kind of sound does not help, nor does the third.
            if own.is_none_or(|u| !Arc::ptr_eq(&u.config, config)) {
                return Some(key);
            }
        }
        lane.shown
            .range(..=(at, LAST))
            .rev()
            .nth(3)
            .map(|(k, _)| k.1)
    }

    /// The first sample from there on.
    pub fn next(&self, kind: usize, from: Bound<Key>) -> Option<(Key, Arc<Unit>)> {
        let mut s = self.lock();
        let units = &s.lane(kind)?.units;
        let (key, unit) = units.range((from, Bound::Unbounded)).next()?;
        Some((*key, unit.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: &[u8] = include_bytes!("../tests/data/both-frag.mp4");
    const RED: &[u8] = include_bytes!("../tests/data/red-frag.mp4");
    const FILM: &str = "video/mp4; codecs=\"avc1.4d400a\"";

    #[test]
    fn types() {
        let mac = cfg!(target_os = "macos");
        assert_eq!(
            supports("video/mp4; codecs=hvc1.1.6.L93.B0"),
            lean_sys::video::decodes(lean_sys::video::Codec::Hevc)
        );
        for good in [
            "audio/mpeg",
            "audio/aac",
            "video/mp4; codecs=avc3.640028",
            FILM,
            "video/mp4;codecs=\"avc1.640028, mp4a.40.2\"",
            "Video/MP4; codecs=avc1.42E01E",
            "video/mp4; codecs=\"mp4a.40.5\"",
            "audio/mp4; codecs=\"mp4a.40.2\"; channels=2",
            "audio/mp4; codecs=\"opus\"",
            "audio/webm; codecs=opus",
            "video/mp4; codecs=\"avc1.640028\"; width=1920; height=1080; framerate=30",
        ] {
            assert_eq!(supports(good), mac, "{good}");
        }
        for bad in [
            "",
            "video/mp4",
            "video/webm",
            "audio/webm; codecs=\"vp8\"",
            "video/webm; codecs=\"avc1.640028\"",
            "audio/webm; codecs=\"mp4a.40.2\"",
            "audio/mpeg; codecs=mp3",
            "audio/mp4; codecs=\"avc1.42E01E\"",
            "video/mp4; codecs=\"vp9\"",
            "video/mp4; codecs=\"hvc1.4.6.L93.B0\"",
            "video/mp4; codecs=\"avc1\"",
            "video/mp4; codecs=\"avc1.6E0028\"",
            "video/mp4; codecs=\"avc1.6400FF\"",
            "video/mp4; codecs=\"avc3.640019\"",
            "video/mp4; codecs=\"avc1.640028,avc1.640028\"",
            "video/mp4; codecs=\"avc1.640028",
            "video/mp4; codecs=\"avc1.640028\"; width=99999",
            "video/mp4; codecs=\"avc1.640028\"; framerate=9999",
            "video/mp4; codecs=\"avc1.640028\"; eotf=smpte2084",
            "video/mp4; codecs=\"avc1.640028\"; cryptoblockformat=subsample",
        ] {
            assert!(!supports(bad), "{bad}");
        }
    }

    /// The sound of a file of WebM as script gives it, in two pieces: the last
    /// samples of a cluster come with it.
    #[cfg(target_os = "macos")]
    #[test]
    fn segments_of_webm() {
        let webm: &[u8] = include_bytes!("../tests/data/red.webm");
        if !supports("video/webm; codecs=\"vp9, opus\"") {
            return;
        }
        let stock = Stock::default();
        let add = SourceOrder::Add("video/webm; codecs=\"vp9, opus\"".into());
        let SourceAnswer::Buffer(buffer) = stock.order(add) else {
            panic!("refused")
        };
        for bytes in [&webm[..1500], &webm[1500..]] {
            let bytes = bytes.to_vec();
            let at = 0.0;
            let done = appended(stock.order(SourceOrder::Append { buffer, bytes, at }));
            assert!(!done.damaged && done.has_video && done.has_audio);
        }
        assert_eq!(stock.info().unwrap().size, Some((128, 64)));
        assert!(stock.span(0, [true; 2]).unwrap() > 900_000);
        // Another container from here on.
        let retype = |mime: &str| stock.order(SourceOrder::Retype(buffer, mime.into()));
        assert_eq!(
            retype("video/mp4; codecs=\"avc1.4d400a, mp4a.40.2\""),
            SourceAnswer::Done
        );
        let bytes = BOTH.to_vec();
        let at = 0.0;
        let done = appended(stock.order(SourceOrder::Append { buffer, bytes, at }));
        assert!(!done.damaged);
        assert_eq!(stock.info().unwrap().size, Some((64, 32)));
    }

    fn lane() -> Lane {
        let config = lean_sys::aac::Config::parse(&[0x12, 0x10]).unwrap();
        Lane::new(Arc::new(Config::Audio(config)))
    }

    /// A line with a track of pictures, each 40 ms long.
    fn line() -> Timeline {
        let mut line = Timeline::new([true, false]);
        line.lanes[VIDEO] = Some(lane());
        line
    }

    /// A group of `n` pictures without reordering from `from` ms on.
    fn group(line: &mut Timeline, from: i64, n: i64) {
        for i in 0..n {
            let at = (from + i * 40) * 1000;
            assert!(line.take(Event::Sample(Sample {
                kind: VIDEO,
                decoded: at,
                shown: at,
                long: 40_000,
                key: i == 0,
                data: vec![0; 1000],
            })));
        }
    }

    fn ranges(line: &mut Timeline) -> Vec<(i64, i64)> {
        let all = line.buffered(false);
        all.iter().map(|r| (r.0 / 1000, r.1 / 1000)).collect()
    }

    #[test]
    fn finish_does_not_build_ranges_for_small_appends() {
        let mut l = line();
        for n in 0..128 {
            group(&mut l, n * 40, 1);
            let lane = l.lanes[VIDEO].as_mut().unwrap();
            assert_eq!(lane.finish(), (n + 1) * 40_000);
            assert!(lane.found.is_none());
        }
        let lane = l.lanes[VIDEO].as_mut().unwrap();
        lane.remove(0, 40_000);
        assert_eq!(lane.maximum, Some(128 * 40_000));
        lane.remove(126 * 40_000, i64::MAX);
        assert_eq!(lane.finish(), 126 * 40_000);
    }

    #[test]
    fn ranges_grow_and_join() {
        let mut l = line();
        group(&mut l, 0, 10);
        assert_eq!(ranges(&mut l), [(0, 400)]);
        group(&mut l, 2000, 10);
        assert_eq!(ranges(&mut l), [(0, 400), (2000, 2400)]);
        group(&mut l, 400, 40);
        assert_eq!(ranges(&mut l), [(0, 2400)]);
    }

    #[test]
    fn what_comes_again_replaces_what_was_there() {
        let mut l = line();
        group(&mut l, 0, 10);
        group(&mut l, 400, 10);
        // From the middle of the first group: its rest goes.
        group(&mut l, 200, 5);
        assert_eq!(ranges(&mut l), [(0, 800)]);
        let lane = l.lanes[VIDEO].as_ref().unwrap();
        assert_eq!(
            (lane.units.len(), lane.shown.len(), lane.keys.len()),
            (20, 20, 3)
        );
        assert_eq!(lane.bytes, 20 * (1000 + COST));
        // Decoding goes through the groups one after the other.
        let order: Vec<i64> = lane.units.values().map(|u| u.shown / 40_000).collect();
        assert_eq!(order, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn a_removal_takes_what_depends_on_it() {
        let mut l = line();
        group(&mut l, 0, 10);
        group(&mut l, 400, 10);
        let lane = l.lanes[VIDEO].as_mut().unwrap();
        lane.remove(200_000, 240_000);
        assert_eq!(ranges(&mut l), [(0, 200), (400, 800)]);
        // What depends on something that never came is not taken.
        l.all().for_each(Lane::jump);
        assert!(l.take(Event::Sample(Sample {
            kind: VIDEO,
            decoded: 200_000,
            shown: 200_000,
            long: 40_000,
            key: false,
            data: vec![0],
        })));
        assert_eq!(ranges(&mut l), [(0, 200), (400, 800)]);
    }

    #[test]
    fn offset_window_and_sequence() {
        let mut l = line();
        l.offset = 1_000_000;
        l.window = (1_000_000, 1_200_000);
        group(&mut l, 0, 10);
        assert_eq!(ranges(&mut l), [(1000, 1200)]);

        let mut l = line();
        (l.sequence, l.start) = (true, Some(0));
        group(&mut l, 5000, 5);
        group(&mut l, 90_000, 5);
        assert_eq!(ranges(&mut l), [(0, 400)]);
    }

    #[test]
    fn room_is_made_behind_and_far_ahead() {
        let mut l = line();
        for i in 0..5 {
            group(&mut l, i * 400, 10);
        }
        group(&mut l, 9000, 10);
        group(&mut l, 2000, 1);
        let lane = l.lanes[VIDEO].as_mut().unwrap();
        lane.evict(900_000, 1);
        assert_eq!(
            lane.ranges(),
            [(400_000, 2_040_000), (9_000_000, 9_400_000)]
        );
        lane.evict(900_000, usize::MAX);
        assert_eq!(lane.ranges(), [(800_000, 2_040_000)]);
        // From there on it plays to its end.
        assert_eq!(lane.span(900_000), Some(2_040_000));
        assert_eq!(lane.span(700_000), Some(2_040_000), "a small hole");
        assert_eq!(lane.span(600_000), None);
        assert_eq!(lane.span(3_000_000), None);
    }

    fn appended(answer: SourceAnswer) -> MediaAppended {
        match answer {
            SourceAnswer::Appended(done) => done,
            other => panic!("{other:?}"),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_film_in_two_segments() {
        let stock = Stock::default();
        assert!(stock.info().is_none());
        assert_eq!(
            stock.order(SourceOrder::Add("video/webm".into())),
            SourceAnswer::Refused
        );
        let SourceAnswer::Buffer(buffer) = stock.order(SourceOrder::Add(FILM.into())) else {
            panic!("refused")
        };
        let append = |bytes: &[u8]| {
            let bytes = bytes.to_vec();
            stock.order(SourceOrder::Append {
                buffer,
                bytes,
                at: 0.0,
            })
        };
        let first = appended(append(&RED[..755]));
        assert_eq!(first.duration, Some(f64::INFINITY));
        assert!(first.has_video && !first.has_audio && !first.damaged);
        assert_eq!(stock.info().unwrap().size, Some((64, 32)));
        assert_eq!(stock.span(0, [true, true]), None);

        let second = appended(append(&RED[755..1796]));
        assert!(
            !second.damaged && (second.end - 0.48).abs() < 1e-6,
            "{second:?}"
        );
        appended(append(&RED[1796..]));
        let (key, shown) = stock.picture_before(0).unwrap();
        assert_eq!(shown, 80_000);
        assert!(stock.next(VIDEO, Bound::Included(key)).unwrap().1.key);
        assert_eq!(stock.span(0, [true, true]), Some(880_000));
        stock.order(SourceOrder::Ended(true));
        assert_eq!(stock.span(0, [true, true]), Some(i64::MAX));

        // Into something else, and far too much.
        assert!(appended(append(&BOTH[..1214])).damaged, "a track too many");
        let more = SourceOrder::Append {
            buffer,
            bytes: vec![0; MAX_VIDEO + 1],
            at: 0.0,
        };
        assert_eq!(stock.order(more), SourceAnswer::Full);
        assert_eq!(
            stock.order(SourceOrder::Buffered(77)),
            SourceAnswer::Refused
        );
    }

    #[test]
    fn what_both_have() {
        assert_eq!(common(&[(0, 5), (7, 9)], &[(1, 8)]), [(1, 5), (7, 8)]);
        assert!(common(&[(0, 5)], &[]).is_empty());
    }
}
