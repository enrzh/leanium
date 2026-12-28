//! Plays HTTP Live Streaming (RFC 8216): a thread follows the lists of a stream
//! and loads its pieces, some seconds ahead of what plays, into the [`Stock`] of the
//! player of [`mse_play`](crate::mse_play). The quality follows the speed at which the
//! pieces come. Everything is fetched through [`Get`], which asks the same gate as
//! any request of the page.
//!
//! Times are those of the player, in microseconds: 0 is the start of the first
//! list. The pieces have a clock of their own, which begins anew in each stretch;
//! what is added to it is found with the first piece of the stretch.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_js::{MediaFailure, MediaSupport, SourceOrder};
use lean_sys::open_cbc;

use crate::held::Held;
use crate::media::can_play_type;
use crate::mse::{seconds, weight, Stock};
use crate::playlists::{self, Head, Lock, Piece, Pieces, Place, Playlist, Variant, MAX_LIST};
use crate::segments::{self, Event, AUDIO, VIDEO};
use crate::ts::{self, Tones, WRAP_MICROS};
use crate::webm::{Failure, Feed};

const SECOND: i64 = 1_000_000;
/// What is loaded ahead while it plays, and before.
const AHEAD: i64 = 20 * SECOND;
const FIRST: i64 = 2 * SECOND;
/// With so many bytes a second ahead is enough, and with so many what is behind
/// goes, but for this long.
const MANY: usize = 48 << 20;
const BEHIND: usize = 16 << 20;
const KEPT: i64 = 5 * SECOND;
/// The most of one track that waits for the first piece of the other one. Tests have
/// less to load.
const WAITING: usize = if cfg!(test) { 1 << 20 } else { MANY };
/// The largest piece, and what comes before pieces.
const MAX_PIECE: usize = 64 << 20;
const MAX_HEAD: usize = 4 << 20;
/// How often something is tried, and how many pieces in a row may be missing.
const TRIES: u32 = 3;
const MAX_SKIPPED: u32 = 5;
/// And how many in a row may bring nothing that plays later than what is there.
const MAX_IDLE: u32 = 20;
/// The clock of a piece may be this far from what the list says.
const FAR: i64 = 10 * SECOND;
/// Bits in a second that are taken for granted at first, the share of the speed
/// that is used, and the most points of a picture unless all have more.
const USUAL: f64 = 3e6;
const SHARE: f64 = 0.7;
const MAX_POINTS: u64 = 1920 * 1088;
/// Who has so much ahead gets a better quality; who has less, perhaps a worse.
const CALM: i64 = 8 * SECOND;
/// Without a word of the player for so long nothing plays.
const SILENT: Duration = Duration::from_secs(3);

const BROKEN: Failure = (MediaFailure::Network, "the stream could not be fetched");
const DAMAGED: Failure = (MediaFailure::Decode, "the media cannot be decoded");
const UNKNOWN: Failure = (MediaFailure::NotSupported, "the stream cannot be played");
const LOCKED: Failure = (MediaFailure::NotSupported, "the stream is protected");

/// What came for a request.
pub(crate) struct Answer {
    pub bytes: Vec<u8>,
    pub opaque: bool,
    /// After all redirections.
    pub url: String,
    /// Its room.
    pub held: Held,
}

/// Addresses read from lists become visible to the page through resource timing.
pub(crate) fn list_text(bytes: Vec<u8>, opaque: bool) -> Option<String> {
    if opaque { None } else { String::from_utf8(bytes).ok() }
}

/// Fetches for a stream.
pub(crate) trait Get: Send {
    /// At most `most` bytes.
    fn get(&self, place: &Place, most: usize) -> Result<Answer, String>;
}

/// Gives the first list and its address, waiting for it.
pub(crate) type First = Box<dyn FnOnce() -> Option<(String, String)> + Send>;

// ----- between the player and the thread -----

#[derive(Default)]
struct State {
    /// Where it plays, or would.
    at: i64,
    plays: bool,
    /// When the player said so last.
    seen: Option<Instant>,
    /// Where script wants to go.
    seek: Option<i64>,
    closed: bool,
    /// Nothing is fetched, as there is enough.
    idle: bool,
    /// Where the player has to go on instead.
    jump: Option<i64>,
    seekable: Option<(i64, i64)>,
    failed: Option<Failure>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The side of the player.
pub(crate) struct Feeder {
    shared: Arc<Shared>,
    /// The time that the thread was told last.
    told: i64,
}

impl Feeder {
    /// The feeder of a stream and what it feeds; of a `<video>` if it `shows`.
    pub fn new(first: First, get: Box<dyn Get>, shows: bool) -> (Feeder, Arc<Stock>) {
        let (shared, stock) = (Arc::<Shared>::default(), Arc::new(Stock::of_stream()));
        let mut work = Work {
            shared: shared.clone(),
            stock: stock.clone(),
            get,
            shows,
            variants: Vec::new(),
            room: None,
            now: 0,
            tracks: Vec::new(),
            offsets: BTreeMap::new(),
            pending: Vec::new(),
            speed: None,
            key: None,
        };
        let spawned = std::thread::Builder::new()
            .name("media stream".into())
            .spawn(lean_sys::same_job(move || {
                if let Err(failure) = work.run(first) {
                    work.shared.lock().failed = Some(failure);
                }
            }));
        if spawned.is_err() {
            shared.lock().failed = Some((MediaFailure::NotSupported, "no thread"));
        }
        (Feeder { shared, told: 0 }, stock)
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_all();
    }
}

impl Feed for Feeder {
    fn waits(&self) -> bool {
        let s = self.shared.lock();
        !s.idle || s.jump.is_some() || s.failed.is_some()
    }

    fn seek(&mut self, at: i64) {
        let mut s = self.shared.lock();
        (s.seek, s.at, s.jump, s.idle) = (Some(at), at, None, false);
        self.shared.changed.notify_all();
    }

    fn step(&mut self, stock: &Stock, at: i64, plays: bool, kinds: [bool; 2]) -> Result<Option<i64>, Failure> {
        let mut s = self.shared.lock();
        if let Some(failure) = s.failed {
            return Err(failure);
        }
        if let Some(to) = s.jump.take() {
            s.at = to;
            return Ok(Some(to));
        }
        let news = s.plays != plays || self.told.abs_diff(at) > SECOND as u64 / 2;
        (s.at, s.plays, s.seen) = (at, plays, Some(Instant::now()));
        if news {
            self.told = at;
            s.idle = false;
            self.shared.changed.notify_all();
        }
        if stock.bytes() > BEHIND {
            stock.trim(at.saturating_sub(KEPT));
        }
        if s.seek.is_some() || stock.info().is_none() {
            return Ok(None);
        }
        // Over a hole, which nothing will fill: pieces come in order.
        let from = match stock.span(at, kinds) {
            None => at,
            Some(to) if to <= at.saturating_add(SECOND / 20) => at.saturating_add(SECOND / 5),
            Some(_) => return Ok(None),
        };
        Ok(stock.first_after(from).filter(|&to| to > at))
    }

    fn seekable(&self) -> Option<(f64, f64)> {
        self.shared.lock().seekable.map(|(from, to)| (seconds(from), seconds(to)))
    }
}

// ----- the thread -----

/// A list that is followed.
struct Track {
    url: String,
    list: Pieces,
    tones: Tones,
    /// The number of the piece that comes next.
    next: u64,
    /// Nothing has come since the last jump.
    fresh: bool,
    /// Its times are those of the pictures, or nothing tells by how much they are off.
    matched: bool,
    /// Up to where it is loaded.
    end: i64,
    parser: Option<(Arc<Head>, segments::Parser)>,
    /// When the list was read, and whether it had something new.
    read: Instant,
    grows: bool,
    /// Failures in a row, and pieces that were left out.
    tries: u32,
    skipped: u32,
    /// Pieces in a row that have brought it no further.
    idle: u32,
}

impl Track {
    fn piece(&self) -> Option<&Piece> {
        by_number(&self.list, self.next)
    }

    /// Goes to the piece for a time, or to the last one. One that takes no time is there, too.
    fn go(&mut self, at: i64) {
        let all = &self.list.pieces;
        let found = all.iter().find(|p| p.end() > at || p.start >= at).or(all.last());
        (self.next, self.end) = found.map_or((self.next, at), |p| (p.number, p.start));
        (self.fresh, self.tries, self.skipped, self.idle) = (true, 0, 0, 0);
        // What it had read may have been dropped before anybody got it, and with it what the
        // head says about the track.
        self.parser = None;
    }

    /// Whether it may be anywhere: only a piece of it tells what time that is for the pictures.
    fn is_unplaced(&self) -> bool {
        self.fresh && !self.matched && !self.list.ends
    }

    fn is_over(&self) -> bool {
        self.list.ends && self.list.pieces.last().is_none_or(|p| p.number < self.next)
    }
}

fn by_number(list: &Pieces, number: u64) -> Option<&Piece> {
    let first = list.pieces.first()?.number;
    list.pieces.get(usize::try_from(number.checked_sub(first)?).ok()?)
}

/// From where to where a list goes.
fn reach(list: &Pieces) -> (i64, i64) {
    let start = list.pieces.first().map_or(0, |p| p.start);
    (start, list.pieces.last().map_or(start, Piece::end))
}

/// Where one can go in a list that has no end: not nearer to it than three pieces.
fn window(list: &Pieces) -> (i64, i64) {
    let (start, end) = reach(list);
    (start, end.saturating_sub(list.target.saturating_mul(3)).max(start))
}

/// Moves all pieces of a list.
fn shift(list: &mut Pieces, by: i64) {
    for piece in &mut list.pieces {
        piece.start = piece.start.saturating_add(by);
    }
}

/// Gives a list without an end the times of another one of the same stream, but with
/// other pieces: by their dates. Without those the numbers have to do, which need not
/// be the same in both; the clock of the samples corrects that, see [`Work::drift`].
fn align(old: &Pieces, new: &mut Pieces) {
    let origin = |list: &Pieces| list.pieces.iter().rev().find_map(|p| Some(p.start.saturating_sub(p.date?)));
    match origin(old).zip(origin(new)) {
        Some((there, here)) => shift(new, there.saturating_sub(here)),
        None => join(old, new),
    }
}

/// Gives a list without an end the times of what it was before. The same pieces have the
/// same numbers.
fn join(old: &Pieces, new: &mut Pieces) {
    let (Some(first), Some(before)) = (new.pieces.first(), old.pieces.first()) else {
        return;
    };
    let by = if let Some(same) = by_number(old, first.number) {
        same.start.saturating_sub(first.start)
    } else if let Some(same) = by_number(new, before.number) {
        before.start.saturating_sub(same.start)
    } else {
        reach(old).1.saturating_sub(first.start)
    };
    shift(new, by);
}

/// When the pictures of a piece begin, or else its sound, by the clock of its samples.
fn first_shown(events: &[Event]) -> Option<i64> {
    let first = |kind: usize| {
        let of = events.iter().filter_map(|e| match e {
            Event::Sample(s) if s.kind == kind => Some(s.shown),
            _ => None,
        });
        of.min()
    };
    first(VIDEO).or_else(|| first(AUDIO))
}

/// A piece that waits until every track has one.
struct Waiting {
    events: Vec<Event>,
    /// What is added to its times.
    offset: i64,
    /// The room of the events.
    held: Held,
}

/// What the thread does next.
enum Job {
    Load(usize),
    Reload(usize),
    /// Nothing for this long, or until something changes; and whether there is
    /// enough.
    Rest(Option<Duration>, bool),
    /// Nothing more comes.
    End,
}

/// The quality for a speed, by its index; `all` are in the order of their rates.
fn pick(all: &[Variant], speed: Option<f64>, shows: bool) -> usize {
    if !shows {
        return 0;
    }
    let budget = speed.map_or(USUAL, |s| s * SHARE);
    let fits = |v: &Variant| {
        let points = v.size.map_or(0, |(w, h)| u64::from(w) * u64::from(h));
        v.rate as f64 <= budget && points <= MAX_POINTS
    };
    all.iter().rposition(fits).unwrap_or(0)
}

struct Work {
    shared: Arc<Shared>,
    stock: Arc<Stock>,
    get: Box<dyn Get>,
    shows: bool,
    /// By their rates; none if the stream has one quality.
    variants: Vec<Variant>,
    /// Their room.
    room: Option<Held>,
    now: usize,
    /// The first is that of the pictures; the second has their sound, if that comes on
    /// its own.
    tracks: Vec<Track>,
    /// What is added to the times of each stretch.
    offsets: BTreeMap<u64, i64>,
    pending: Vec<Waiting>,
    /// Bits in a second.
    speed: Option<f64>,
    key: Option<(Arc<String>, [u8; 16])>,
}

impl Work {
    fn flush(&mut self, at: i64) -> Result<(), Failure> {
        if !self.pending.is_empty() {
            let pieces = std::mem::take(&mut self.pending).into_iter().map(|w| (w.events, w.offset)).collect();
            if !self.stock.give(pieces, at) {
                return Err(DAMAGED);
            }
        }
        Ok(())
    }

    fn run(&mut self, first: First) -> Result<(), Failure> {
        let (text, url) = first().ok_or(BROKEN)?;
        self.begin(&text, url)?;
        while let Some(job) = self.wait() {
            match job {
                Job::Load(at) => self.load(at)?,
                Job::Reload(at) => self.reload(at)?,
                Job::End => {
                    let at = self.shared.lock().at;
                    self.flush(at)?;
                    if self.stock.info().is_none() {
                        return Err(UNKNOWN);
                    }
                    let (finish, order) = (self.finish(), |o| drop(self.stock.order(o)));
                    order(SourceOrder::Duration(seconds(finish)));
                    order(SourceOrder::Ended(true));
                }
                Job::Rest(..) => {}
            }
        }
        Ok(())
    }

    fn begin(&mut self, text: &str, url: String) -> Result<(), Failure> {
        match playlists::read(text, &url).ok_or(UNKNOWN)? {
            Playlist::Pieces(list) => self.tracks.push(track(list, url, Tones::Unknown)),
            Playlist::Master(master) => {
                let playable = |v: &Variant| {
                    v.codecs.as_ref().is_none_or(|c| {
                        can_play_type(&format!("video/mp4; codecs=\"{c}\"")) == MediaSupport::Probably
                    })
                };
                let shown = |v: &Variant| v.size.is_some() || v.codecs.as_ref().is_none_or(|c| c.contains("avc") || c.contains("vp09") || c.contains("av01"));
                self.room = Some(master.room);
                let mut all = master.variants;
                if all.iter().any(playable) {
                    all.retain(playable);
                }
                if self.shows && all.iter().any(shown) {
                    all.retain(shown);
                }
                all.sort_by_key(|v| v.rate);
                self.variants = all;
                loop {
                    if self.variants.is_empty() {
                        return Err(BROKEN);
                    }
                    self.now = pick(&self.variants, None, self.shows);
                    let variant = self.variants[self.now].clone();
                    match self.list(&variant.url) {
                        Some((list, url)) => {
                            self.tracks.push(track(list, url, Tones::of(variant.codecs.as_deref())));
                        }
                        None => {
                            self.variants.remove(self.now);
                            continue;
                        }
                    }
                    let own = master.sounds.iter().filter(|s| Some(&s.group) == variant.sound.as_ref());
                    let best = own.max_by_key(|s| (s.usual, s.automatic));
                    if let Some(to) = best.and_then(|s| s.url.as_ref()) {
                        let (mut list, url) = self.list(to).ok_or(BROKEN)?;
                        if !list.ends {
                            align(&self.tracks[0].list, &mut list);
                        }
                        self.tracks.push(track(list, url, Tones::of(variant.codecs.as_deref())));
                    }
                    break;
                }
            }
        }
        let list = &self.tracks[0].list;
        if list.pieces.is_empty() && list.ends {
            return Err(UNKNOWN);
        }
        let shared = self.shared.clone();
        let mut s = shared.lock();
        let (ends, (_, live)) = (list.ends, window(list));
        self.tell(&mut s);
        let at = match s.seek.take() {
            Some(at) => at,
            None if ends => 0,
            None => {
                (s.at, s.jump) = (live, Some(live));
                live
            }
        };
        self.go(&mut s, at);
        Ok(())
    }

    /// Fetches a list and reads it.
    fn list(&self, url: &str) -> Option<(Pieces, String)> {
        let place = Place { url: url.to_owned(), range: None };
        let answer = self.get.get(&place, MAX_LIST).ok()?;
        let text = list_text(answer.bytes, answer.opaque)?;
        match playlists::read(&text, &answer.url)? {
            Playlist::Pieces(list) => Some((list, answer.url)),
            Playlist::Master(_) => None,
        }
    }

    /// Says how long it is, or where one can go.
    fn tell(&self, s: &mut State) {
        let list = &self.tracks[0].list;
        s.seekable = (!list.ends).then(|| window(list));
        let duration = if list.ends { seconds(reach(list).1) } else { f64::INFINITY };
        self.stock.order(SourceOrder::Duration(duration));
    }

    /// The end of what has come.
    fn finish(&self) -> i64 {
        self.stock.info().map_or(0, |i| i.finish)
    }

    /// Begins anew at another time. The player waits for the lock, so that it never
    /// sees half of it.
    fn go(&mut self, s: &mut State, wanted: i64) {
        let list = &self.tracks[0].list;
        let mut at = wanted.max(0);
        if !list.ends {
            let (from, to) = window(list);
            at = at.clamp(from, to);
            if at != wanted {
                (s.at, s.jump) = (at, Some(at));
            }
        }
        self.stock.clear(0);
        self.offsets.clear();
        self.pending.clear();
        self.tracks.iter_mut().for_each(|t| t.go(at));
    }

    /// Waits until there is something to do; `None` if nobody wants it any more.
    fn wait(&mut self) -> Option<Job> {
        let shared = self.shared.clone();
        let mut s = shared.lock();
        let mut ended = false;
        loop {
            if s.closed {
                return None;
            }
            if let Some(to) = s.seek.take() {
                let kinds = self.stock.info().map(|i| [i.size.is_some(), i.has_audio]);
                let here = kinds.is_some_and(|kinds| self.stock.span(to, kinds).is_some());
                if !here || self.tracks.iter().any(|t| t.fresh) {
                    self.go(&mut s, to);
                    ended = false;
                }
            }
            let plays = s.plays && s.seen.is_some_and(|at| at.elapsed() < SILENT);
            match self.job(s.at, plays) {
                Job::Rest(long, idle) => {
                    s.idle = idle;
                    s = self.rest(s, &shared, long);
                }
                // Said once.
                Job::End if ended || self.stock.info().is_some_and(|i| i.ended) => {
                    s.idle = true;
                    ended = true;
                    s = self.rest(s, &shared, None);
                }
                job => {
                    s.idle = false;
                    return Some(job);
                }
            }
        }
    }

    fn rest<'a>(&self, s: MutexGuard<'a, State>, shared: &'a Shared, long: Option<Duration>) -> MutexGuard<'a, State> {
        match long {
            Some(long) => shared.changed.wait_timeout(s, long).unwrap_or_else(PoisonError::into_inner).0,
            None => shared.changed.wait(s).unwrap_or_else(PoisonError::into_inner),
        }
    }

    fn job(&self, at: i64, plays: bool) -> Job {
        let going = self.tracks.iter().enumerate().filter(|(_, t)| !t.is_over());
        // First the pictures: they say what time it is in a stretch.
        let first = self.tracks.first().is_some_and(|t| t.fresh && !t.is_over());
        // Then sound that nobody knows the time of, else the pictures wait for it, and it for them.
        let key = |i: usize, t: &Track| (first && i > 0, i == 0 || !t.is_unplaced(), t.end);
        let Some((index, track)) = going.min_by_key(|(i, t)| key(*i, t)) else {
            return Job::End;
        };
        let goal = match plays {
            _ if self.stock.bytes() > MANY => SECOND,
            true => AHEAD,
            false => FIRST,
        };
        if !track.fresh && self.pending.is_empty() && track.end.saturating_sub(at) >= goal {
            return Job::Rest(None, true);
        }
        let target = Duration::from_micros(track.list.target.unsigned_abs());
        let age = track.read.elapsed();
        if track.piece().is_some() && (track.list.ends || age < target * 2) {
            return Job::Load(index);
        }
        // Not sooner than there can be something new.
        let due = if track.grows { target } else { target / 2 };
        match due.checked_sub(age) {
            None => Job::Reload(index),
            Some(_) if !plays && !track.fresh => Job::Rest(None, true),
            Some(left) => Job::Rest(Some(left.max(Duration::from_millis(10))), false),
        }
    }

    /// Reads the list of a track again.
    fn reload(&mut self, index: usize) -> Result<(), Failure> {
        let found = self.list(&self.tracks[index].url);
        let track = &mut self.tracks[index];
        track.read = Instant::now();
        let Some((mut list, _)) = found else {
            track.grows = false;
            return self.trouble(index);
        };
        join(&track.list, &mut list);
        let last = |l: &Pieces| l.pieces.last().map(|p| p.number);
        let is_new = last(&list) != last(&track.list);
        // Numbers that begin anew, or a stream that has gone on without us.
        let first = list.pieces.first().map_or(track.next, |p| p.number);
        let lost = track.next < first || last(&list).is_some_and(|n| track.next > n.saturating_add(1));
        track.grows = is_new;
        track.tries = 0;
        track.list = list;
        let shared = self.shared.clone();
        let mut s = shared.lock();
        if index == 0 {
            self.tell(&mut s);
        }
        if lost && s.seek.is_none() {
            let to = window(&self.tracks[index].list).1;
            (s.at, s.jump) = (to, Some(to));
            self.go(&mut s, to);
        }
        Ok(())
    }

    /// Something could not be fetched or read: later again, in another quality, or
    /// without this piece.
    fn trouble(&mut self, index: usize) -> Result<(), Failure> {
        let track = &mut self.tracks[index];
        track.tries += 1;
        // The head is read again: what it said is lost with the piece.
        track.parser = None;
        if track.tries < TRIES {
            let shared = self.shared.clone();
            let s = shared.lock();
            if !s.closed && s.seek.is_none() {
                drop(self.rest(s, &shared, Some(Duration::from_millis(500 << self.tracks[index].tries))));
            }
            return Ok(());
        }
        track.tries = 0;
        if index == 0 && self.variants.len() > 1 {
            self.variants.remove(self.now);
            // One that is gone, so that any other one is a change.
            self.now = usize::MAX;
            let to = pick(&self.variants, self.speed, self.shows);
            return self.change(to);
        }
        track.skipped += 1;
        if track.list.ends || track.skipped > MAX_SKIPPED {
            return Err(BROKEN);
        }
        if track.piece().is_some() {
            track.next += 1;
        }
        Ok(())
    }

    /// Goes on in another quality with the piece that is next.
    fn change(&mut self, to: usize) -> Result<(), Failure> {
        let Some(variant) = self.variants.get(to).cloned() else {
            return Ok(());
        };
        let Some((mut list, url)) = self.list(&variant.url) else {
            if self.now == usize::MAX {
                self.now = to;
                return self.trouble(0);
            }
            self.variants.remove(to);
            self.now -= usize::from(to < self.now);
            return Ok(());
        };
        self.now = to;
        let track = &mut self.tracks[0];
        if !list.ends {
            align(&track.list, &mut list);
        }
        let from = track.piece().map_or(reach(&track.list).1, |p| p.start);
        let found = list.pieces.iter().find(|p| p.start.saturating_add(p.long / 2) > from);
        track.next = found
            .map(|p| p.number)
            .or(list.pieces.last().map(|p| p.number.saturating_add(1)))
            .unwrap_or(track.next);
        (track.list, track.url, track.read) = (list, url, Instant::now());
        (track.tones, track.parser, track.grows) = (Tones::of(variant.codecs.as_deref()), None, true);
        Ok(())
    }

    /// The bytes of a place in clear.
    fn open(&mut self, place: &Place, lock: &Lock, most: usize) -> Result<Answer, Option<Failure>> {
        let (url, start) = match lock {
            Lock::Other => return Err(Some(LOCKED)),
            Lock::Open => return self.get.get(place, most).map_err(|_| None),
            Lock::Whole(url, start) => (url, start),
        };
        let key = match &self.key {
            Some((known, key)) if known == url => *key,
            _ => {
                let place = Place { url: url.to_string(), range: None };
                let answer = self.get.get(&place, 1 << 10).map_err(|_| None)?;
                let key = <[u8; 16]>::try_from(&answer.bytes[..]).map_err(|_| Some(LOCKED))?;
                self.key = Some((url.clone(), key));
                key
            }
        };
        let mut answer = self.get.get(place, most).map_err(|_| None)?;
        answer.bytes = open_cbc(&key, start, &answer.bytes).ok_or(None)?;
        Ok(answer)
    }

    /// All samples of a piece with their room, and whether they have a clock.
    fn read(&mut self, index: usize, piece: &Piece) -> Result<(Vec<Event>, Held, bool), Option<Failure>> {
        let mut events = Vec::new();
        if let Some(head) = &piece.head {
            let known = self.tracks[index].parser.as_ref().is_some_and(|p| p.0 == *head);
            if !known {
                let answer = self.open(&head.place, &head.lock, MAX_HEAD)?;
                let mut parser = segments::Parser::default();
                let good = parser.push(answer.bytes, &mut |event| {
                    events.push(event);
                    true
                });
                if !good || events.is_empty() {
                    return Err(Some(UNKNOWN));
                }
                self.tracks[index].parser = Some((head.clone(), parser));
            }
        }
        let begun = Instant::now();
        let answer = self.open(&piece.place, &piece.lock, MAX_PIECE)?;
        if answer.bytes.len() >= 16 << 10 {
            let own = answer.bytes.len() as f64 * 8.0 / begun.elapsed().as_secs_f64().max(0.001);
            // What was slow lately counts more than what was fast.
            self.speed = Some(self.speed.map_or(own, |old| if own < old { (old + 2.0 * own) / 3.0 } else { (2.0 * old + own) / 3.0 }));
        }
        let Answer { bytes, mut held, .. } = answer;
        let track = &mut self.tracks[index];
        let mut timed = true;
        match &mut track.parser {
            Some((_, parser)) if piece.head.is_some() => {
                parser.reset();
                let good = parser.push(bytes, &mut |event| {
                    events.push(event);
                    true
                });
                if !good {
                    return Err(None);
                }
            }
            _ => (events, timed) = ts::read(&bytes, track.tones, self.shows).ok_or(None)?,
        }
        // Each track has what is its own.
        let apart = self.tracks.len() > 1;
        let wants = [self.shows && index == 0, !apart || index == 1];
        for event in &mut events {
            if let Event::Init(_, configs) = event {
                for (config, wants) in configs.iter_mut().zip(wants) {
                    if !wants {
                        *config = None;
                    }
                }
            }
        }
        events.retain(|e| match e {
            Event::Init(_, configs) => configs.iter().any(Option::is_some),
            Event::Sample(s) => wants.get(s.kind) == Some(&true),
        });
        // From the room of the file to that of what was in it.
        let need = weight(&events);
        held.give_back(held.bytes().saturating_sub(need));
        if !held.grow_to(need) {
            return Err(None);
        }
        Ok((events, held, timed))
    }

    /// Loads the next piece of a track.
    fn load(&mut self, index: usize) -> Result<(), Failure> {
        let Some(piece) = self.tracks[index].piece().cloned() else {
            return Ok(());
        };
        if piece.missing {
            let track = &mut self.tracks[index];
            track.next += 1;
            track.end = track.end.max(piece.start).saturating_add(piece.long);
            return Ok(());
        }
        let (events, held, timed) = match self.read(index, &piece) {
            Ok(found) => found,
            Err(Some(failure)) => return Err(failure),
            Err(None) => return self.trouble(index),
        };
        // Somebody may have gone elsewhere meanwhile.
        let shared = self.shared.clone();
        let s = shared.lock();
        if s.seek.is_some() || s.closed {
            return Ok(());
        }
        if index > 0 && !self.tracks[index].matched && !self.tracks[index].list.ends {
            let off = timed.then(|| self.drift(&events, piece.stretch, piece.start)).flatten();
            let track = &mut self.tracks[index];
            track.matched = off.is_some();
            if let Some(off) = off.filter(|off| off.abs() > SECOND / 2) {
                // It is another piece that is needed.
                shift(&mut track.list, off);
                track.go(s.at);
                return Ok(());
            }
        }
        let expected = match self.tracks[index].fresh {
            true => piece.start,
            false => self.tracks[index].end,
        };
        let offset = self.offset(&events, timed.then_some(piece.stretch), expected);
        let ends = events.iter().filter_map(|e| match e {
            Event::Sample(s) => Some(s.shown.saturating_add(s.long).saturating_add(offset)),
            Event::Init(..) => None,
        });
        let track = &mut self.tracks[index];
        let end = ends.max().unwrap_or(expected.saturating_add(piece.long));
        // Else all pieces that there are would be fetched, one after the other, also at rest.
        track.idle = if end > track.end { 0 } else { track.idle + 1 };
        if track.idle > MAX_IDLE {
            return Err(DAMAGED);
        }
        track.end = end;
        track.next = track.next.saturating_add(1);
        (track.fresh, track.tries, track.skipped) = (false, 0, 0);
        self.pending.push(Waiting { events, offset, held });
        if self.tracks.iter().any(|t| t.fresh && !t.is_over()) {
            let all = self.pending.iter().fold(0usize, |sum, w| sum.saturating_add(w.held.bytes()));
            return if all > WAITING { Err(DAMAGED) } else { Ok(()) };
        }
        self.flush(s.at)?;
        let ahead = self.tracks[0].end.saturating_sub(s.at);
        drop(s);
        if index == 0 && self.variants.len() > 1 && self.speed.is_some() {
            let to = pick(&self.variants, self.speed, self.shows);
            if to > self.now && ahead >= CALM || to < self.now && ahead < CALM {
                return self.change(to);
            }
        }
        Ok(())
    }

    /// What is added to the times of a stretch, if a piece of it was here already;
    /// `fresh` is about that.
    fn known(&self, stretch: u64, fresh: i64) -> Option<i64> {
        self.offsets.get(&stretch).map(|&offset| {
            // The clock of TS begins anew once a day.
            let off = fresh.saturating_sub(offset);
            let turns = off.saturating_add(WRAP_MICROS / 2).div_euclid(WRAP_MICROS);
            offset.saturating_add(turns.saturating_mul(WRAP_MICROS))
        })
    }

    /// By how much the list of the sound is off, whose piece should begin at `expected`:
    /// all lists of a stream have the same clock in the same stretch. `None` if that is
    /// not known, or if the sound would be nowhere near the pictures.
    fn drift(&self, events: &[Event], stretch: u64, expected: i64) -> Option<i64> {
        let fresh = expected.saturating_sub(first_shown(events)?);
        let off = self.known(stretch, fresh)?.saturating_sub(fresh);
        let (pictures, sound) = (reach(&self.tracks.first()?.list), reach(&self.tracks.get(1)?.list));
        let meets = sound.0.saturating_add(off) < pictures.1 && sound.1.saturating_add(off) > pictures.0;
        meets.then_some(off)
    }

    /// What is added to the times of a piece that should begin at `expected`.
    fn offset(&mut self, events: &[Event], stretch: Option<u64>, expected: i64) -> i64 {
        let Some(first) = first_shown(events) else {
            return 0;
        };
        let fresh = expected.saturating_sub(first);
        let Some(stretch) = stretch else { return fresh };
        let known = self.known(stretch, fresh);
        let offset = known.filter(|o| fresh.abs_diff(*o) <= FAR as u64).unwrap_or(fresh);
        self.offsets.insert(stretch, offset);
        while self.offsets.len() > 16 {
            self.offsets.pop_first();
        }
        offset
    }
}

fn track(list: Pieces, url: String, tones: Tones) -> Track {
    Track {
        url,
        list,
        tones,
        next: 0,
        fresh: true,
        matched: false,
        end: 0,
        parser: None,
        read: Instant::now(),
        grows: true,
        tries: 0,
        skipped: 0,
        idle: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::HELD;

    /// Files of `tests/data/hls`, and lists that change.
    struct Files(Arc<Mutex<Vec<(&'static str, String)>>>, Arc<Mutex<Vec<String>>>);

    impl Get for Files {
        fn get(&self, place: &Place, most: usize) -> Result<Answer, String> {
            let name = place.url.strip_prefix("http://a.test/").ok_or("not there")?;
            self.1.lock().unwrap().push(name.to_owned());
            let lists = self.0.lock().unwrap();
            let bytes = match lists.iter().find(|l| l.0 == name) {
                Some(list) => list.1.clone().into_bytes(),
                None => std::fs::read(format!("{}/tests/data/hls/{name}", env!("CARGO_MANIFEST_DIR"))).map_err(|e| e.to_string())?,
            };
            assert!(bytes.len() <= most);
            Ok(Answer { bytes, url: place.url.clone(), held: HELD.share(), opaque: name == "hidden" })
        }
    }

    type Asked = Arc<Mutex<Vec<String>>>;

    fn open(name: &'static str, lists: Vec<(&'static str, String)>, shows: bool) -> (Feeder, Arc<Stock>, Asked, Arc<Mutex<Vec<(&'static str, String)>>>) {
        let (lists, asked) = (Arc::new(Mutex::new(lists)), Asked::default());
        let files = Files(lists.clone(), asked.clone());
        let place = Place { url: format!("http://a.test/{name}"), range: None };
        let first = Files(lists.clone(), asked.clone()).get(&place, MAX_LIST).unwrap();
        let first = (String::from_utf8(first.bytes).unwrap(), first.url);
        let (feeder, stock) = Feeder::new(Box::new(|| Some(first)), Box::new(files), shows);
        (feeder, stock, asked, lists)
    }

    /// Plays at `at` until `done`; the time where it is then.
    fn until(feeder: &mut Feeder, stock: &Stock, mut at: i64, kinds: [bool; 2], done: &dyn Fn(&Stock, i64) -> bool) -> Result<i64, Failure> {
        for _ in 0..1000 {
            if let Some(to) = feeder.step(stock, at, true, kinds)? {
                at = to;
            }
            if done(stock, at) {
                return Ok(at);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("it takes too long");
    }

    const ALL: [bool; 2] = [true; 2];

    fn ended(stock: &Stock, at: i64) -> bool {
        stock.info().is_some_and(|i| i.ended) && stock.span(at, ALL) == Some(i64::MAX)
    }

    #[test]
    fn a_finite_list_of_gaps_fails() {
        let list = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n#EXT-X-GAP\nmissing\n#EXT-X-ENDLIST\n";
        let (mut feeder, stock, asked, _) = open("gaps", vec![("gaps", list.into())], true);
        assert_eq!(until(&mut feeder, &stock, 0, ALL, &ended), Err(UNKNOWN));
        assert_eq!(*asked.lock().unwrap(), ["gaps"]);
    }

    #[test]
    fn opaque_lists_do_not_issue_requests() {
        let list = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nsecret?token\n#EXT-X-ENDLIST\n";
        assert!(list_text(list.as_bytes().to_vec(), true).is_none());
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000\nhidden\n";
        let lists = vec![("master", master.into()), ("hidden", list.into())];
        let (mut feeder, stock, asked, _) = open("master", lists, true);
        assert!(until(&mut feeder, &stock, 0, ALL, &ended).is_err());
        assert_eq!(*asked.lock().unwrap(), ["master", "hidden"]);
    }

    /// Six seconds in three pieces of TS, each locked.
    #[test]
    fn a_locked_film() {
        let (mut feeder, stock, asked, _) = open("ts.m3u8", Vec::new(), true);
        assert_eq!(until(&mut feeder, &stock, 0, ALL, &ended), Ok(0));
        let info = stock.info().unwrap();
        assert_eq!((info.size, info.has_audio), (Some((160, 90)), true));
        assert!((info.duration - 6.0).abs() < 0.1, "{}", info.duration);
        let whole = crate::webm::buffered(&stock);
        assert!(whole.len() == 1 && whole[0].0 < 0.1 && whole[0].1 > 5.9, "{whole:?}");
        assert_eq!(asked.lock().unwrap().iter().filter(|n| n.ends_with(".key")).count(), 1);
        assert!(feeder.seekable().is_none());
        // Everything is here, so nothing is fetched again.
        let before = asked.lock().unwrap().len();
        feeder.seek(3_000_000);
        assert_eq!(until(&mut feeder, &stock, 3_000_000, ALL, &ended), Ok(3_000_000));
        assert_eq!(asked.lock().unwrap().len(), before);
    }

    /// Pictures and sound in MP4, each on its own, from the middle.
    #[test]
    fn two_tracks_and_a_jump() {
        let (mut feeder, stock, asked, _) = open("fmp4.m3u8", Vec::new(), true);
        feeder.seek(4_500_000);
        assert_eq!(until(&mut feeder, &stock, 4_500_000, ALL, &ended), Ok(4_500_000));
        let info = stock.info().unwrap();
        assert!(info.size == Some((160, 90)) && info.has_audio && (info.duration - 6.0).abs() < 0.1);
        assert!(stock.span(1_000_000, ALL).is_none());
        feeder.seek(1_000_000);
        assert_eq!(until(&mut feeder, &stock, 1_000_000, ALL, &ended), Ok(1_000_000));
        assert!(asked.lock().unwrap().len() > 8);
        // Only the sound of the same.
        let (mut feeder, stock, ..) = open("fmp4.m3u8", Vec::new(), false);
        let sound = [false, true];
        until(&mut feeder, &stock, 0, sound, &|s, _| s.info().is_some_and(|i| i.ended)).unwrap();
        assert!(stock.info().unwrap().size.is_none());
    }

    fn live(first: u64, count: u64) -> String {
        let mut out = format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n#EXT-X-DISCONTINUITY-SEQUENCE:{first}\n");
        for _ in 0..count {
            out += "#EXT-X-DISCONTINUITY\n#EXTINF:2,\npiece.ts\n";
        }
        out
    }

    /// It begins near the end, goes on when the list grows, and finds back when the
    /// list has gone on without it.
    #[test]
    fn a_stream_without_an_end() {
        let (mut feeder, stock, _, lists) = open("live.m3u8", vec![("live.m3u8", live(10, 5))], true);
        let at = until(&mut feeder, &stock, 0, ALL, &|s, at| s.info().is_some() && s.span(at, ALL).is_some()).unwrap();
        assert!((6_000_000..=7_100_000).contains(&at), "{at}");
        assert!(stock.info().unwrap().duration.is_infinite());
        assert_eq!(feeder.seekable(), Some((0.0, 7.0)));
        lists.lock().unwrap()[0].1 = live(12, 5);
        let far = |s: &Stock, at: i64| s.span(at, ALL).is_some_and(|to| to > 13_500_000);
        assert_eq!(until(&mut feeder, &stock, at, ALL, &far), Ok(at));
        assert_eq!(feeder.seekable(), Some((4.0, 11.0)));
        lists.lock().unwrap()[0].1 = live(100, 5) + "#EXT-X-ENDLIST\n";
        let at = until(&mut feeder, &stock, 13_800_000, ALL, &ended).unwrap();
        assert!(at > 14_000_000, "{at}");
        assert!(stock.info().unwrap().duration.is_finite());
    }

    #[test]
    fn what_cannot_be_played() {
        let bad = |text: &str| {
            let (mut feeder, stock, ..) = open("x.m3u8", vec![("x.m3u8", text.to_owned())], true);
            until(&mut feeder, &stock, 0, ALL, &|_, _| false).unwrap_err().0
        };
        assert_eq!(bad("#EXTM3U\n#EXT-X-ENDLIST\n"), MediaFailure::NotSupported);
        assert_eq!(bad("#EXTM3U\n#EXTINF:2,\ngone.ts\n#EXT-X-ENDLIST\n"), MediaFailure::Network);
        let locked = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"\n#EXTINF:2,\npiece.ts\n#EXT-X-ENDLIST\n";
        assert_eq!(bad(locked), MediaFailure::NotSupported);
    }

    /// Pieces that take no time never get anywhere.
    #[test]
    fn pieces_without_length() {
        let list = format!("#EXTM3U\n{}#EXT-X-ENDLIST\n", "#EXTINF:0,\npiece.ts\n".repeat(1000));
        let (mut feeder, stock, asked, _) = open("x.m3u8", vec![("x.m3u8", list)], true);
        assert_eq!(until(&mut feeder, &stock, 0, ALL, &|_, _| false).unwrap_err(), DAMAGED);
        let loaded = asked.lock().unwrap().iter().filter(|n| *n == "piece.ts").count();
        assert!((20..30).contains(&loaded), "{loaded}");
    }

    /// Sound that begins only after a long gap: what waits for it has an end.
    #[test]
    fn a_long_gap_in_one_track() {
        let master = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",DEFAULT=YES,URI=\"s.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=900000,AUDIO=\"a\"\np.m3u8\n";
        let pictures = format!("#EXTM3U\n{}#EXT-X-ENDLIST\n", "#EXT-X-DISCONTINUITY\n#EXTINF:2,\npiece.ts\n".repeat(1000));
        let sound = "#EXTM3U\n#EXT-X-GAP\n#EXTINF:3600,\ngone.ts\n#EXTINF:2,\npiece.ts\n#EXT-X-ENDLIST\n";
        let lists = vec![("m.m3u8", master.to_owned()), ("p.m3u8", pictures), ("s.m3u8", sound.to_owned())];
        let (mut feeder, stock, asked, _) = open("m.m3u8", lists, true);
        assert_eq!(until(&mut feeder, &stock, 0, ALL, &|_, _| false).unwrap_err(), DAMAGED);
        let loaded = asked.lock().unwrap().iter().filter(|n| *n == "piece.ts").count();
        assert!((2..100).contains(&loaded), "{loaded}");
    }

    /// The worst that can be had is left for a better one, and one that is gone for
    /// another.
    #[test]
    fn qualities() {
        let of = |rate: u64, size: Option<(u32, u32)>| Variant { url: String::new(), rate, size, codecs: None, sound: None };
        let all = [of(500_000, None), of(2_000_000, None), of(6_000_000, None), of(20_000_000, Some((3840, 2160)))];
        assert_eq!(pick(&all, None, true), 1);
        assert_eq!(pick(&all, Some(100e6), true), 2);
        assert_eq!(pick(&all, Some(1e5), true), 0);
        assert_eq!(pick(&all, Some(100e6), false), 0);
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000\ngone.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=800000\nts.m3u8\n";
        let (mut feeder, stock, ..) = open("m.m3u8", vec![("m.m3u8", master.into())], true);
        assert_eq!(until(&mut feeder, &stock, 0, ALL, &ended), Ok(0));
    }

    /// Live, with sound in a list whose numbers have nothing to do with those of the
    /// pictures, and which goes back further.
    #[test]
    fn sound_with_numbers_of_its_own() {
        let master = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",DEFAULT=YES,URI=\"s.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=900000,AUDIO=\"a\"\np.m3u8\n";
        let list = |number: u32, head: &str, pieces: &[&str]| {
            let all: String = pieces.iter().map(|p| format!("#EXTINF:2,\n{p}\n")).collect();
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{number}\n#EXT-X-MAP:URI=\"{head}\"\n{all}")
        };
        let pictures = list(10, "init0.mp4", &["f0_0.m4s", "f0_1.m4s", "f0_2.m4s"]);
        let sound = list(500, "init1.mp4", &["f1_0.m4s", "f1_1.m4s", "f1_2.m4s"]).replacen("#EXTINF", "#EXT-X-GAP\n#EXTINF:20,\ngone\n#EXTINF", 1);
        let lists = vec![("m.m3u8", master.to_owned()), ("p.m3u8", pictures), ("s.m3u8", sound)];
        let (mut feeder, stock, ..) = open("m.m3u8", lists, true);
        let both = |s: &Stock, at: i64| s.info().is_some_and(|i| i.has_audio) && s.span(at, ALL).is_some_and(|to| to > at + 500_000);
        assert_eq!(until(&mut feeder, &stock, 0, ALL, &both), Ok(3_000_000));
    }

    #[test]
    fn lists_with_dates() {
        let list = |number: u32, date: &str| match playlists::read(&format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{number}\n#EXT-X-PROGRAM-DATE-TIME:{date}\n#EXTINF:2,\na\n#EXTINF:2,\nb\n"), "http://a.test/") {
            Some(Playlist::Pieces(list)) => list,
            _ => panic!(),
        };
        let mut new = list(1, "2026-12-26T10:00:06Z");
        align(&list(1, "2026-12-26T10:00:00Z"), &mut new);
        assert_eq!(new.pieces[0].start, 6_000_000, "the same number, but later");
    }

    #[test]
    fn lists_of_the_same_stream() {
        let list = |first: u64, count: u64| match playlists::read(&live(first, count), "http://a.test/") {
            Some(Playlist::Pieces(list)) => list,
            _ => panic!(),
        };
        for (first, start) in [(10, 0), (12, 4_000_000), (8, -4_000_000), (90, 10_000_000)] {
            let mut new = list(first, 5);
            join(&list(10, 5), &mut new);
            assert_eq!(new.pieces[0].start, start, "{first}");
        }
    }
}
