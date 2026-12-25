//! What a connection remembers: things with numbers, and streams with credit.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use crate::wire::Fault;

/// Bit of the numbers that a helper gives.
const HELPER: u64 = 1 << 63;

/// Gives the numbers of one end of a connection. All tables of that end share
/// one, so that a number means one thing, whatever kind it is of: `Cancel` only
/// says the number.
///
/// They consist of who gives them, the number of the helper and a count. So one
/// of the browser is never one of the helper, and one of a tab is found in no
/// table of another. The count is not shared by all connections, or each page
/// could see how busy the others are.
#[derive(Clone, Debug)]
pub struct Numbers {
    base: u64,
    given: Arc<AtomicU32>,
}

impl Numbers {
    /// For what the browser counts, with the number of the helper from
    /// [`Welcome`](crate::Welcome). Make one for each connection, and copies of
    /// it for the tables.
    pub fn of_browser(instance: u32) -> Numbers {
        // One bit less for the helpers; nobody starts two billion.
        Numbers { base: u64::from(instance & (u32::MAX >> 1)) << 32, given: Arc::default() }
    }

    /// For what the helper counts.
    pub fn of_helper(instance: u32) -> Numbers {
        let numbers = Numbers::of_browser(instance);
        Numbers { base: numbers.base | HELPER, ..numbers }
    }

    /// A new one; `None` after four billion.
    fn next(&self) -> Option<u64> {
        let last = self.given.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        Some(self.base | (u64::from(last) + 1))
    }

    /// Whether it was given here.
    fn has_given(&self, number: u64) -> bool {
        let count = number & u64::from(u32::MAX);
        number - count == self.base && (1..=u64::from(self.given.load(Ordering::Relaxed))).contains(&count)
    }
}

/// Things by number: documents, open questions, streams.
///
/// The owner gives the numbers, and none twice, so a message that is late, or
/// invented, finds nothing rather than something else.
#[derive(Debug)]
pub struct Table<T> {
    all: BTreeMap<u64, T>,
    numbers: Numbers,
    max: usize,
}

impl<T> Table<T> {
    /// An empty one for up to `max` things, with the numbers of this end of
    /// the connection.
    pub fn new(numbers: &Numbers, max: usize) -> Table<T> {
        Table { all: BTreeMap::new(), numbers: numbers.clone(), max }
    }

    /// Adds something and returns its number, which is never 0. If there is no
    /// room it comes back.
    pub fn insert(&mut self, thing: T) -> Result<u64, T> {
        if self.all.len() >= self.max {
            return Err(thing);
        }
        let Some(number) = self.numbers.next() else { return Err(thing) };
        self.all.insert(number, thing);
        Ok(number)
    }

    /// What has this number.
    pub fn get(&mut self, number: u64) -> Result<&mut T, Fault> {
        self.all.get_mut(&number).ok_or(Fault::Order("unknown number"))
    }

    /// Takes it out, such as a question that is answered: a second answer is a
    /// fault.
    pub fn remove(&mut self, number: u64) -> Result<T, Fault> {
        self.all.remove(&number).ok_or(Fault::Order("unknown number"))
    }

    /// Whether this number was given at this end, but is not in here (any more):
    /// something about it may still have been on its way when it ended, which is
    /// no fault. It can also be one of another table of the connection.
    pub fn is_past(&self, number: u64) -> bool {
        self.numbers.has_given(number) && !self.all.contains_key(&number)
    }

    /// Takes all out, for when the other end is gone and nothing will be answered.
    pub fn drain(&mut self) -> impl Iterator<Item = (u64, T)> {
        std::mem::take(&mut self.all).into_iter()
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

/// Most credit that one stream can have.
pub const MAX_CREDIT: u64 = 64 << 20;
/// Credit that each piece takes on top of its bytes. Otherwise a stream could
/// come in pieces of one byte, which cost the reader far more than that.
pub const PIECE: u64 = 64;

/// How much the sender of a stream may still send. Without that a reader that is
/// slow would have to stop reading, and everything else would wait with it.
#[derive(Debug, Default)]
pub struct Credit(u64);

impl Credit {
    /// The other end has room for so much more.
    pub fn grant(&mut self, bytes: u64) -> Result<(), Fault> {
        let sum = self.0.checked_add(bytes).filter(|&s| s <= MAX_CREDIT);
        self.0 = sum.ok_or(Fault::Value("credit"))?;
        Ok(())
    }

    /// Uses credit for one piece of up to `wanted` bytes, and returns how many
    /// may be in it; 0 if none can be sent now.
    pub fn take(&mut self, wanted: usize) -> usize {
        let n = self.0.saturating_sub(PIECE).min(wanted as u64);
        if n > 0 {
            self.0 -= n + PIECE;
        }
        n as usize
    }
}

/// The receiving end of a stream: what was granted is what may come.
#[derive(Debug, Default)]
pub struct Incoming {
    open: u64,
    ended: bool,
}

impl Incoming {
    /// Notes that so much was granted to the other end.
    pub fn granted(&mut self, bytes: u64) {
        self.open = self.open.saturating_add(bytes);
    }

    /// A piece has arrived. Returns what it took of the credit, which is to be
    /// granted again when the piece is used up.
    pub fn data(&mut self, bytes: usize) -> Result<u64, Fault> {
        if self.ended {
            return Err(Fault::Order("a piece after the end"));
        }
        // Empty ones would cost nothing and never end.
        if bytes == 0 {
            return Err(Fault::Value("empty piece"));
        }
        let cost = (bytes as u64).saturating_add(PIECE);
        self.open = self.open.checked_sub(cost).ok_or(Fault::Order("more than granted"))?;
        Ok(cost)
    }

    /// The end has arrived.
    pub fn end(&mut self) -> Result<(), Fault> {
        if std::mem::replace(&mut self.ended, true) { Err(Fault::Order("a second end")) } else { Ok(()) }
    }
}
