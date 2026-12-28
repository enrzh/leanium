//! Plays a file of WebM, or of Ogg. The system does not know the container, so its samples
//! go where those of a `MediaSource` go: a [`Feeder`] reads the file for the
//! player of [`mse_play`](crate::mse_play), some seconds ahead of what plays, and
//! lets it forget what is behind. It never waits for bytes, but for the list of
//! places at the first jump, and in Ogg for the end of the file, which alone says
//! how long it is.

use std::sync::Arc;

use lean_js::{MediaFailure, SourceAnswer, SourceOrder};

use crate::matroska::{Use, MARK, MAX_CUES};
use crate::mse::{seconds, Stock};
use crate::ogg;
use crate::stream::{Stream, PICTURES, SOUND};

/// What is read at once, and by one call.
const PIECE: usize = 64 << 10;
const MAX_STEP: usize = 4 << 20;
/// Microseconds that are read ahead while it plays, and before.
const AHEAD: i64 = 10_000_000;
const FIRST: i64 = 2_000_000;
/// With so many bytes a second ahead is enough, and with so many what is behind
/// goes.
const MANY: usize = 48 << 20;
const BEHIND: usize = 16 << 20;
const SECOND: i64 = 1_000_000;
/// Clusters that are tried for a place, when the first ones have no start.
const MAX_TRIES: u32 = 8;

/// Whether a file is one of WebM, Matroska or Ogg. Waits for its first bytes.
pub(crate) fn is_ours(stream: &Stream) -> bool {
    begins(stream, &MARK) || begins(stream, &ogg::MARK) && !stream.exact(SOUND,0,33).is_some_and(|b| ogg_flac(&b))
}

/// The mapping header occupies one packet on the first page.
pub(crate) fn ogg_flac(bytes: &[u8]) -> bool {
    bytes.get(26..33) == Some(b"\x01\x33\x7fFLAC")
}

pub(crate) fn begins(stream: &Stream, mark: &[u8]) -> bool {
    stream.exact(SOUND, 0, mark.len()).is_some_and(|b| b == mark)
}

/// What brings the samples of a player that nobody else feeds.
pub(crate) trait Feed {
    /// Whether it has to be asked again soon.
    fn waits(&self) -> bool;
    /// From here on another time is wanted.
    fn seek(&mut self, at: i64);
    /// Brings what is needed at `at`, see [`Feeder::step`].
    fn step(&mut self, stock: &Stock, at: i64, plays: bool, kinds: [bool; 2]) -> Result<Option<i64>, Failure>;
    /// Where one can go in what has no end, in seconds.
    fn seekable(&self) -> Option<(f64, f64)> {
        None
    }
}

impl Feed for Feeder {
    fn waits(&self) -> bool {
        Feeder::waits(self)
    }

    fn seek(&mut self, at: i64) {
        Feeder::seek(self, at);
    }

    fn step(&mut self, stock: &Stock, at: i64, plays: bool, kinds: [bool; 2]) -> Result<Option<i64>, Failure> {
        Feeder::step(self, stock, at, plays, kinds)
    }
}

/// Why it ends.
pub(crate) type Failure = (MediaFailure, &'static str);

const DAMAGED: Failure = (MediaFailure::Decode, "the media cannot be decoded");

pub(crate) struct Feeder {
    stream: Arc<Stream>,
    /// The byte that is read next.
    place: usize,
    /// All has been read.
    over: bool,
    /// There is enough for now.
    full: bool,
    /// Where script wants to go.
    wanted: Option<i64>,
    /// The time of the cluster that was tried last for that, and how many were.
    tried: Option<(i64, u32)>,
}

impl Feeder {
    /// The feeder of a file and what it feeds; of a `<video>` if it `shows`.
    pub fn new(stream: Arc<Stream>, shows: bool) -> (Feeder, Arc<Stock>) {
        let is_ogg = begins(&stream, &ogg::MARK);
        stream.release(SOUND);
        let feeder = Feeder {
            stream,
            place: 0,
            over: false,
            full: false,
            wanted: None,
            tried: None,
        };
        let purpose = if shows { Use::Film } else { Use::Sound };
        (feeder, Arc::new(Stock::of_file(purpose, is_ogg)))
    }

    /// Whether it has to look for bytes again soon.
    pub fn waits(&self) -> bool {
        !self.over && !self.full
    }

    /// From here on another time is wanted.
    pub fn seek(&mut self, at: i64) {
        self.wanted = Some(at);
        self.full = false;
    }

    /// Reads what is needed at `at`, as far as it is here. `kinds` are the tracks
    /// that matter. Tells where to go on instead if the file has nothing for that
    /// time.
    pub fn step(
        &mut self,
        stock: &Stock,
        at: i64,
        plays: bool,
        kinds: [bool; 2],
    ) -> Result<Option<i64>, Failure> {
        if self.stream.failed() {
            let why = "the media could not be fetched";
            return Err((MediaFailure::Network, why));
        }
        self.measure(stock);
        let known = stock.info().is_some();
        if let Some(to) = self.wanted.filter(|_| known) {
            self.wanted = None;
            if stock.span(to, kinds).is_none() {
                self.learn(stock);
                self.find(stock, to);
            }
        }
        if stock.bytes() > BEHIND {
            stock.trim(at.saturating_sub(SECOND));
        }
        let goal = if plays { AHEAD } else { FIRST };
        let mut left = MAX_STEP;
        while left > 0 {
            let ahead = match stock.info() {
                Some(_) => stock.span(at, kinds).map(|to| to.saturating_sub(at)),
                None => None,
            };
            let enough = if stock.bytes() > MANY { SECOND } else { goal };
            self.full = ahead.is_some_and(|ahead| ahead >= enough);
            let passed = stock
                .time()
                .is_some_and(|now| now > at.saturating_add(SECOND));
            if ahead.is_none() && (self.over || passed) {
                if self.earlier(stock) {
                    continue;
                }
                if let Some(next) = stock.first_after(at) {
                    return Ok(Some(next));
                }
            }
            if self.over || self.full {
                break;
            }
            let Some(bytes) = self.stream.here(PICTURES, self.place, PIECE) else {
                break;
            };
            if bytes.is_empty() {
                self.end(stock)?;
                continue;
            }
            left = left.saturating_sub(bytes.len());
            self.place = self.place.saturating_add(bytes.len());
            match stock.feed(bytes, seconds(at)) {
                SourceAnswer::Appended(done) if !done.damaged => {}
                // What came before the damage is played.
                SourceAnswer::Appended(_) if stock.info().is_some() => self.end(stock)?,
                _ => return Err(DAMAGED),
            }
            self.measure(stock);
        }
        Ok(None)
    }

    /// Nothing more comes.
    fn end(&mut self, stock: &Stock) -> Result<(), Failure> {
        self.over = true;
        stock.order(SourceOrder::Ended(true));
        let info = stock.info().ok_or(DAMAGED)?;
        if info.duration.is_infinite() {
            stock.order(SourceOrder::Duration(seconds(info.finish)));
        }
        Ok(())
    }

    /// Reads how long a file of Ogg is, once, if that does not take the whole file.
    fn measure(&self, stock: &Stock) {
        if !self.stream.is_open_to_all() || stock.ogg(|p| p.wants_end()) != Some(true) {
            return;
        }
        let read = || {
            let len = self.stream.len()?;
            let from = len.saturating_sub(ogg::TAIL);
            let tail = self.stream.exact(PICTURES, from, len - from)?;
            stock.ogg(|p| p.learn_end(&tail, from as u64))?
        };
        if let Some(long) = read() {
            stock.order(SourceOrder::Duration(seconds(long)));
        }
    }

    /// Reads the list of places, once, if that does not take the whole file.
    fn learn(&self, stock: &Stock) {
        if !self.stream.is_open_to_all() {
            return;
        }
        let read = || {
            let place = usize::try_from(stock.webm(|p| p.cues())??).ok()?;
            // More than any head; at the end of the file there is less.
            let len = self.stream.len()?.checked_sub(place)?;
            let head = self.stream.exact(PICTURES, place, len.min(12))?;
            let size = crate::matroska::whole(&head)?;
            self.stream
                .exact(PICTURES, place, size.min(len))
                .filter(|_| size <= MAX_CUES)
        };
        if let Some(cues) = read() {
            stock.webm(|p| p.learn(&cues));
        }
    }

    /// Goes to the cluster for a time, unless that comes next in any case.
    fn find(&mut self, stock: &Stock, at: i64) {
        self.tried = None;
        let found = stock.place_before(at).or_else(|| stock.first_place());
        let Some((time, place)) = found else {
            return;
        };
        let comes = stock.time().is_some_and(|now| now <= at) && place <= self.place as u64;
        if self.over || !comes {
            self.jump(stock, time, place, 1);
        }
    }

    /// Tries a cluster before the last one, whose pictures began later than they
    /// should.
    fn earlier(&mut self, stock: &Stock) -> bool {
        let Some((time, tries)) = self.tried.filter(|t| t.1 < MAX_TRIES) else {
            return false;
        };
        let found = stock.place_before(time.saturating_sub(1));
        let Some((time, place)) = found else {
            return false;
        };
        self.jump(stock, time, place, tries + 1);
        true
    }

    fn jump(&mut self, stock: &Stock, time: i64, place: u64, tries: u32) {
        stock.clear(place);
        self.place = usize::try_from(place).unwrap_or(usize::MAX);
        (self.over, self.full) = (false, false);
        self.tried = Some((time, tries));
    }
}

/// What of the file is here, in seconds.
pub(crate) fn buffered(stock: &Stock) -> Vec<(f64, f64)> {
    let first = SourceOrder::Buffered(Stock::FILE);
    match stock.order(first) {
        SourceAnswer::Ranges(ranges) => ranges.into_iter().take(16).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: &[u8] = include_bytes!("../tests/data/red.webm");
    const HEARD: [bool; 2] = [false, true];

    fn stream(bytes: &[u8]) -> Arc<Stream> {
        let stream = Stream::new();
        assert!(stream.start(Some(RED.len()), false) && stream.append(0, bytes));
        stream
    }

    #[test]
    fn a_file_that_is_here() {
        let stream = stream(RED);
        stream.finish();
        assert!(is_ours(&stream));
        let (mut feeder, stock) = Feeder::new(stream, false);
        assert!(feeder.waits());
        assert_eq!(feeder.step(&stock, 0, false, HEARD).unwrap(), None);
        assert!(!feeder.waits());
        let info = stock.info().unwrap();
        assert!(info.has_audio && info.size.is_none() && info.ended);
        assert!((info.duration - 1.0).abs() < 0.1, "{}", info.duration);
        assert_eq!(stock.span(0, HEARD), Some(i64::MAX));
        let [(from, to)] = buffered(&stock)[..] else {
            panic!("not in one piece")
        };
        assert!(from == 0.0 && to > 0.9);
    }

    #[test]
    fn a_file_that_comes_bit_by_bit() {
        let stream = stream(&RED[..1200]);
        let (mut feeder, stock) = Feeder::new(stream.clone(), false);
        feeder.step(&stock, 0, true, HEARD).unwrap();
        assert!(feeder.waits() && stock.info().is_some_and(|i| !i.ended));
        assert!(stream.append(1200, &RED[1200..]));
        stream.finish();
        feeder.step(&stock, 0, true, HEARD).unwrap();
        assert!(!feeder.waits() && stock.info().unwrap().ended);
    }

    #[test]
    fn back_to_what_was_forgotten() {
        let stream = stream(RED);
        stream.finish();
        let (mut feeder, stock) = Feeder::new(stream, false);
        feeder.step(&stock, 0, true, HEARD).unwrap();
        stock.clear(RED.len() as u64);
        assert_eq!(stock.span(300_000, HEARD), None);
        feeder.seek(300_000);
        assert_eq!(feeder.step(&stock, 300_000, true, HEARD).unwrap(), None);
        assert_eq!(stock.span(300_000, HEARD), Some(i64::MAX));
    }

    #[test]
    fn ogg_tells_its_length_and_goes_anywhere() {
        const TONE: &[u8] = include_bytes!("../tests/data/tone-opus.ogg");
        let stream = Stream::new();
        assert!(stream.start(Some(TONE.len()), false) && stream.append(0, TONE));
        stream.finish();
        assert!(is_ours(&stream));
        let (mut feeder, stock) = Feeder::new(stream, false);
        assert_eq!(feeder.step(&stock, 0, false, HEARD).unwrap(), None);
        let info = stock.info().unwrap();
        assert!((info.duration - 3.0).abs() < 0.01, "{}", info.duration);
        for at in [2_500_000, 1_000_000, 0] {
            stock.clear(TONE.len() as u64);
            feeder.seek(at);
            assert_eq!(feeder.step(&stock, at, true, HEARD).unwrap(), None);
            assert_eq!(stock.span(at, HEARD), Some(i64::MAX), "{at}");
        }
    }

    #[test]
    fn what_cannot_be_played() {
        for bad in [&RED[..200], b"\x1a\x45\xdf\xa3 and nothing else"] {
            let stream = Stream::new();
            assert!(stream.start(Some(bad.len()), false) && stream.append(0, bad));
            stream.finish();
            assert!(is_ours(&stream));
            let (mut feeder, stock) = Feeder::new(stream, true);
            assert!(feeder.step(&stock, 0, true, [true; 2]).is_err());
        }
        let failed = stream(&RED[..500]);
        let (mut feeder, stock) = Feeder::new(failed.clone(), false);
        failed.fail("gone".into());
        let why = feeder.step(&stock, 0, true, HEARD).unwrap_err();
        assert_eq!(why.0, MediaFailure::Network);
    }
}
