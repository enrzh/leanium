//! What a connection remembers: things with numbers, and streams with credit.

use std::collections::BTreeMap;

use crate::wire::Fault;

/// Things by number: documents, open questions, streams.
///
/// Each table belongs to one connection, and its owner gives the numbers. None
/// is given twice, so a message that is late, or invented, finds nothing rather
/// than something else.
#[derive(Debug)]
pub struct Table<T> {
    all: BTreeMap<u64, T>,
    last: u64,
    max: usize,
}

impl<T> Table<T> {
    /// An empty one for up to `max` things.
    pub fn new(max: usize) -> Table<T> {
        Table { all: BTreeMap::new(), last: 0, max }
    }

    /// Adds something and returns its number, which is never 0. If there is no
    /// room it comes back.
    pub fn insert(&mut self, thing: T) -> Result<u64, T> {
        if self.all.len() >= self.max {
            return Err(thing);
        }
        self.last += 1;
        self.all.insert(self.last, thing);
        Ok(self.last)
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

    /// Whether this number was given and is over: something about it may still
    /// have been on its way when it ended, which is no fault.
    pub fn is_past(&self, number: u64) -> bool {
        number != 0 && number <= self.last && !self.all.contains_key(&number)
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

/// How much the sender of a stream may still send. Without that a reader that is
/// slow would have to stop reading, and everything else would wait with it.
#[derive(Debug, Default)]
pub struct Credit(u64);

impl Credit {
    /// The other end has room for so many bytes more.
    pub fn grant(&mut self, bytes: u64) -> Result<(), Fault> {
        let sum = self.0.checked_add(bytes).filter(|&s| s <= MAX_CREDIT);
        self.0 = sum.ok_or(Fault::Value("credit"))?;
        Ok(())
    }

    /// Uses up to `wanted` bytes and returns how many may be sent now.
    pub fn take(&mut self, wanted: usize) -> usize {
        let n = self.0.min(wanted as u64);
        self.0 -= n;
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

    /// A piece has arrived.
    pub fn data(&mut self, bytes: usize) -> Result<(), Fault> {
        if self.ended {
            return Err(Fault::Order("a piece after the end"));
        }
        // Empty ones would cost nothing and never end.
        if bytes == 0 {
            return Err(Fault::Value("empty piece"));
        }
        self.open = self.open.checked_sub(bytes as u64).ok_or(Fault::Order("more than granted"))?;
        Ok(())
    }

    /// The end has arrived.
    pub fn end(&mut self) -> Result<(), Fault> {
        if std::mem::replace(&mut self.ended, true) { Err(Fault::Order("a second end")) } else { Ok(()) }
    }
}
