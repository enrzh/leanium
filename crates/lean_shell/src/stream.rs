//! The bytes of a media file while it arrives: the fetcher of a player puts
//! them in, the decoders on its thread take them out and wait for what is not
//! there. Of a file that can be asked for in ranges only a window around the
//! places that are read is kept; one that comes in one piece is kept as a whole.
//! Every offset comes from the file or the server: all of it is checked.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use lean_sys::audio::Source;

use crate::held::{Held, Room};

pub(crate) const BLOCK: usize = 256 << 10;
/// Kept in front of each reader, and before anyone has wanted to play.
const AHEAD: usize = 16 << 20;
const IDLE_AHEAD: usize = 1 << 20;
/// Kept behind each reader.
const BEHIND: usize = 4 << 20;
/// Bytes of a file that comes in one piece, of one that comes in ranges, and of
/// what all players hold together.
pub(crate) const MAX_WHOLE: usize = 128 << 20;
const MAX_RANGED: usize = 2 << 30;
const MAX_HELD: usize = 256 << 20;
/// Above this, files in ranges are read less far ahead.
const CROWDED: usize = MAX_HELD / 2;
/// Sound and pictures read at their own places.
pub(crate) const SOUND: usize = 0;
pub(crate) const PICTURES: usize = 1;

/// What all players hold, also blobs that wait to be loaded: a hard limit.
pub(crate) static HELD: Room = Room::new(MAX_HELD);

/// What the blocks of one stream take of it.
struct Share(Held);

impl Default for Share {
    fn default() -> Share {
        Share(HELD.share())
    }
}

#[derive(Default)]
struct State {
    held: Share,
    len: Option<usize>,
    /// By number; each is filled from its start.
    blocks: BTreeMap<usize, Vec<u8>>,
    readers: [Option<usize>; 2],
    /// A reader waits for the byte here.
    missing: Option<usize>,
    /// Someone wants to play.
    eager: bool,
    /// Comes in ranges.
    ranged: bool,
    /// Nothing more will come.
    complete: bool,
    received: usize,
    failed: Option<String>,
    closed: bool,
}

impl State {
    fn over(&self) -> bool {
        self.closed || self.failed.is_some()
    }

    fn window(&self) -> usize {
        match self.eager && HELD.used() <= CROWDED {
            true => AHEAD,
            false => IDLE_AHEAD,
        }
    }

    /// The first byte at or after `from` that is not here.
    fn gap(&self, from: usize) -> usize {
        let mut i = from / BLOCK;
        while let Some(block) = self.blocks.get(&i) {
            if block.len() < BLOCK {
                return from.max(i * BLOCK + block.len());
            }
            i += 1;
        }
        from.max(i * BLOCK)
    }

    /// Drops what no reader is near.
    fn evict(&mut self) {
        let window = self.window();
        let places = [self.readers[0], self.readers[1], self.missing];
        let mut dropped = 0;
        self.blocks.retain(|&i, block| {
            let at = i * BLOCK;
            let near = places.iter().flatten().any(|&p| {
                at + BLOCK > p.saturating_sub(BEHIND) && at < p.saturating_add(window + BLOCK)
            });
            if !near {
                dropped += block.len();
            }
            near
        });
        self.held.0.give_back(dropped);
    }
}

#[derive(Default)]
pub(crate) struct Stream {
    state: Mutex<State>,
    changed: Condvar,
}

impl Stream {
    pub fn new() -> Arc<Stream> {
        let stream = Stream::default();
        stream.lock().readers[SOUND] = Some(0);
        Arc::new(stream)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    // ----- the side of the fetcher -----

    /// What the head of the first answer says. `false` if it is too large.
    pub fn start(&self, len: Option<usize>, ranged: bool) -> bool {
        let mut s = self.lock();
        let max = if ranged { MAX_RANGED } else { MAX_WHOLE };
        if len.is_some_and(|len| len > max) {
            return false;
        }
        (s.len, s.ranged) = (len, ranged);
        self.changed.notify_all();
        true
    }

    /// Takes the bytes at `at`. `false` ends the request: nobody wants them, a
    /// reader waits for another place, or there are too many.
    pub fn append(&self, mut at: usize, mut bytes: &[u8]) -> bool {
        let mut guard = self.lock();
        let s = &mut *guard;
        if s.over() {
            return false;
        }
        let elsewhere = |m: usize| (m < at || m > at.saturating_add(4 * BLOCK)) && s.gap(m) == m;
        if s.ranged && s.missing.is_some_and(elsewhere) {
            return false;
        }
        while !bytes.is_empty() {
            let (i, within) = (at / BLOCK, at % BLOCK);
            if !s.ranged && s.received >= MAX_WHOLE {
                s.failed = Some("the file is too large".into());
                break;
            }
            let block = s.blocks.entry(i).or_default();
            // A block has no holes.
            if block.len() < within {
                break;
            }
            let have = (block.len() - within).min(bytes.len());
            let take = (BLOCK - block.len()).min(bytes.len() - have);
            let new = &bytes[have..have + take];
            // Room first, then the bytes.
            let held = &mut s.held.0;
            if !held.grow_to(held.bytes().saturating_add(take)) {
                s.failed = Some("there is too much media".into());
                break;
            }
            if block.try_reserve(new.len()).is_err() {
                s.failed = Some("no memory".into());
                break;
            }
            block.extend_from_slice(new);
            s.received = s.received.saturating_add(take);
            let used = have + take;
            if used == 0 {
                break;
            }
            at = at.saturating_add(used);
            bytes = &bytes[used..];
        }
        self.changed.notify_all();
        s.failed.is_none()
    }

    /// All has come.
    pub fn finish(&self) {
        let mut s = self.lock();
        let received = s.received;
        s.len.get_or_insert(received);
        s.complete = true;
        self.changed.notify_all();
    }

    pub fn fail(&self, why: String) {
        self.lock().failed.get_or_insert(why);
        self.changed.notify_all();
    }

    /// Ends all waiting.
    pub fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }

    /// Of a file in ranges: waits until something is wanted, and says which
    /// bytes, both included, at most `most`. `None` when the player is gone.
    pub fn next(&self, most: usize) -> Option<(usize, usize)> {
        let mut s = self.lock();
        loop {
            if s.over() {
                return None;
            }
            let len = s.len?;
            s.evict();
            let window = s.window();
            let wanted = s.missing.into_iter().chain(s.readers.into_iter().flatten());
            let found = wanted
                .filter_map(|p| {
                    let gap = s.gap(p);
                    let end = p.saturating_add(window).min(len);
                    // From where its block ends, which may be its start.
                    let i = gap / BLOCK;
                    let start = i * BLOCK + s.blocks.get(&i).map_or(0, Vec::len);
                    (gap < end).then_some((start, end))
                })
                .next();
            if let Some((from, end)) = found {
                let after = s.blocks.range(from / BLOCK + 1..).next();
                let end = after.map_or(end, |(&i, _)| end.min(i * BLOCK));
                // Whole blocks, so that the next request begins at one.
                let end = end.next_multiple_of(BLOCK).min(len);
                let to = end.min(from.saturating_add(most));
                if to > from {
                    return Some((from, to - 1));
                }
            }
            s = self.wait(s);
        }
    }

    // ----- the side of the player -----

    /// The length, once the server has told it. `None` if nothing will come.
    pub fn len(&self) -> Option<usize> {
        let mut s = self.lock();
        loop {
            if s.over() {
                return None;
            }
            if s.len.is_some() {
                return s.len;
            }
            s = self.wait(s);
        }
    }

    /// Copies the bytes at `at`, waiting for them. Less only at the end, or
    /// when nothing more will come.
    pub fn read(&self, reader: usize, at: usize, into: &mut [u8]) -> usize {
        let Some(len) = self.len() else { return 0 };
        let end = len.min(at.saturating_add(into.len()));
        let mut s = self.lock();
        let (mut place, mut done) = (at, 0);
        while place < end && !s.over() {
            if let Some(r) = s.readers.get_mut(reader) {
                *r = Some(place);
            }
            let block = s.blocks.get(&(place / BLOCK));
            let here = block
                .and_then(|b| b.get(place % BLOCK..))
                .unwrap_or_default();
            let n = here.len().min(end - place);
            if n > 0 {
                if let Some(to) = into.get_mut(done..done + n) {
                    to.copy_from_slice(&here[..n]);
                }
                (place, done, s.missing) = (place + n, done + n, None);
            } else if s.complete {
                break;
            } else {
                s.missing = Some(place);
                self.changed.notify_all();
                s = self.wait(s);
            }
        }
        if let Some(r) = s.readers.get_mut(reader) {
            *r = Some(place);
        }
        s.missing = None;
        self.changed.notify_all();
        done
    }

    /// At most `most` bytes at `at`, without waiting for them: none at the end,
    /// and `None` if they have still to come, which they are asked to.
    pub fn here(&self, reader: usize, at: usize, most: usize) -> Option<Vec<u8>> {
        let mut guard = self.lock();
        let s = &mut *guard;
        if s.over() {
            return None;
        }
        let block = s.blocks.get(&(at / BLOCK));
        let part = block.and_then(|b| b.get(at % BLOCK..)).unwrap_or_default();
        let part = part.get(..most).unwrap_or(part).to_vec();
        let end = s.complete || s.len.is_some_and(|len| at >= len);
        if part.is_empty() && end {
            return Some(part);
        }
        if let Some(r) = s.readers.get_mut(reader) {
            *r = Some(at);
        }
        s.missing = part.is_empty().then_some(at);
        self.changed.notify_all();
        (!part.is_empty()).then_some(part)
    }

    /// Whether any place can be read without the whole file before it.
    pub fn is_open_to_all(&self) -> bool {
        let s = self.lock();
        s.ranged || s.complete
    }

    /// Exactly `len` bytes at `at`, or nothing.
    pub fn exact(&self, reader: usize, at: usize, len: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        out.try_reserve_exact(len).ok()?;
        out.resize(len, 0);
        (self.read(reader, at, &mut out) == len).then_some(out)
    }

    /// The reader is not interested any more.
    pub fn release(&self, reader: usize) {
        if let Some(r) = self.lock().readers.get_mut(reader) {
            *r = None;
        }
        self.changed.notify_all();
    }

    /// Someone wants to play: fetch further ahead.
    pub fn set_eager(&self) {
        self.lock().eager = true;
        self.changed.notify_all();
    }

    /// Bytes that are here in one piece from where the readers are;
    /// `usize::MAX` if waiting would not bring more.
    pub fn ahead(&self) -> usize {
        let s = self.lock();
        let Some(len) = s.len else { return 0 };
        if s.complete {
            return usize::MAX;
        }
        let window = s.window();
        let each = s.readers.into_iter().flatten().map(|p| {
            let gap = s.gap(p);
            let enough = gap >= len || s.ranged && gap >= p.saturating_add(window - BLOCK);
            if enough {
                usize::MAX
            } else {
                gap.saturating_sub(p)
            }
        });
        each.min().unwrap_or(usize::MAX)
    }

    pub fn failed(&self) -> bool {
        self.lock().failed.is_some()
    }

    /// The parts that are here, as (first, past the last) byte, and the length.
    pub fn held(&self) -> (Vec<(usize, usize)>, usize) {
        let s = self.lock();
        let mut out: Vec<(usize, usize)> = Vec::new();
        for (&i, block) in &s.blocks {
            let (from, to) = (i * BLOCK, i * BLOCK + block.len());
            match out.last_mut() {
                Some(last) if last.1 == from => last.1 = to,
                _ => out.push((from, to)),
            }
        }
        (out, s.len.unwrap_or(0))
    }
}

/// A stream as one of its readers sees it.
pub(crate) struct Reader(pub Arc<Stream>, pub usize);

impl Source for Reader {
    fn len(&self) -> u64 {
        self.0.len().unwrap_or(0) as u64
    }

    fn read_at(&self, at: u64, into: &mut [u8]) -> usize {
        self.0
            .read(self.1, usize::try_from(at).unwrap_or(usize::MAX), into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_of_a_file_in_ranges() {
        let s = Stream::new();
        assert!(s.start(Some(64 * BLOCK), true));
        assert!(s.append(0, &vec![1; BLOCK + 10]));
        assert_eq!(s.ahead(), BLOCK + 10);
        let mut four = [0; 4];
        assert_eq!(s.read(SOUND, BLOCK, &mut four), 4);
        assert_eq!(four, [1; 4]);
        // It goes on where the second block ends, up to what is kept ahead.
        let (from, to) = s.next(2 * BLOCK).unwrap();
        assert_eq!((from, to), (BLOCK + 10, 3 * BLOCK + 9));
        s.set_eager();
        assert!(s.append(from, &[2; 5]));
        assert_eq!(s.held().0, [(0, BLOCK + 15)]);
        s.close();
        assert_eq!(s.next(BLOCK), None);
        assert_eq!(s.read(SOUND, 0, &mut four), 0);
    }

    #[test]
    fn what_is_here_does_not_wait() {
        let s = Stream::new();
        assert!(s.start(Some(8 * BLOCK), true) && s.is_open_to_all());
        assert_eq!(s.here(PICTURES, 5 * BLOCK, 9), None);
        // Asked for, before anything else.
        assert_eq!(s.next(BLOCK).unwrap().0, 5 * BLOCK);
        assert!(s.append(5 * BLOCK, b"hello"));
        assert_eq!(s.here(PICTURES, 5 * BLOCK + 1, 3), Some(b"ell".to_vec()));
        assert_eq!(s.here(PICTURES, 8 * BLOCK, 3), Some(Vec::new()));
    }

    #[test]
    fn a_file_in_one_piece() {
        let s = Stream::new();
        assert!(s.start(None, false));
        assert!(s.append(0, b"hello"));
        s.finish();
        let mut out = [0; 8];
        assert_eq!(s.read(SOUND, 1, &mut out), 4);
        assert_eq!(&out[..4], b"ello");
        assert_eq!(s.exact(SOUND, 0, 6), None);
        assert!(!Stream::new().start(Some(MAX_WHOLE + 1), false));
    }
}
