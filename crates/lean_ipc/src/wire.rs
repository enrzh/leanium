//! Values as bytes: little-endian, a length in front of texts and lists.
//!
//! A [`Reader`] never believes a length. Before it takes memory for a list it
//! looks whether that many could follow at all, and what all lists of a message
//! take together is limited, as an entry in memory may be much larger than the
//! bytes it is made from.

use std::fmt;
use std::mem::size_of;

/// Lists in lists and the like, for types that contain themselves.
pub const MAX_DEPTH: u32 = 32;
/// Memory for what is read from one message, on top of that of its texts.
pub const MAX_MEMORY: usize = 32 << 20;

/// What was wrong with something the other end has sent. After it nothing more
/// of what that end says counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// It ends too early.
    Short,
    /// There is something left behind it.
    Rest,
    /// It is longer than allowed.
    Long(&'static str),
    /// Too much in each other.
    Deep,
    /// A value that cannot be.
    Value(&'static str),
    /// A kind of message that does not exist or may not come from there.
    Kind(u16),
    /// Other open files than announced, or some where none belong.
    Handles,
    /// Not at this time, or about something that is not there.
    Order(&'static str),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Short => f.write_str("the message ends too early"),
            Fault::Rest => f.write_str("the message has something behind its end"),
            Fault::Long(what) => write!(f, "too long: {what}"),
            Fault::Deep => f.write_str("too many levels"),
            Fault::Value(what) => write!(f, "impossible value: {what}"),
            Fault::Kind(kind) => write!(f, "message of kind {kind} is not allowed"),
            Fault::Handles => f.write_str("wrong number of open files"),
            Fault::Order(what) => write!(f, "not at this time: {what}"),
        }
    }
}

impl std::error::Error for Fault {}

/// A value that can be sent.
pub trait Wire: Sized {
    /// Appends it.
    fn write(&self, to: &mut Writer);
    /// Reads it. What comes out is as good as if this process had made it.
    fn read(from: &mut Reader<'_>) -> Result<Self, Fault>;
}

/// Collects the bytes of a message.
#[derive(Debug, Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    /// Goes on behind these bytes.
    pub(crate) fn after(bytes: Vec<u8>) -> Writer {
        Writer { bytes }
    }

    /// The bytes.
    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }

    /// One byte.
    pub fn u8(&mut self, v: u8) {
        self.bytes.push(v);
    }

    /// Two bytes.
    pub fn u16(&mut self, v: u16) {
        self.bytes.extend(v.to_le_bytes());
    }

    /// Four bytes.
    pub fn u32(&mut self, v: u32) {
        self.bytes.extend(v.to_le_bytes());
    }

    /// Eight bytes.
    pub fn u64(&mut self, v: u64) {
        self.bytes.extend(v.to_le_bytes());
    }

    /// Four bytes.
    pub fn i32(&mut self, v: i32) {
        self.bytes.extend(v.to_le_bytes());
    }

    /// Four bytes. What is no finite number is sent as 0: a page can come to
    /// such numbers without meaning harm, and the other end does not take them.
    pub fn f32(&mut self, v: f32) {
        self.u32(if v.is_finite() { v } else { 0.0 }.to_bits());
    }

    /// One byte.
    pub fn bool(&mut self, v: bool) {
        self.u8(v.into());
    }

    /// A length. One that does not fit makes the message far longer than any
    /// may be, so it is not sent.
    fn length(&mut self, v: usize) {
        self.u32(u32::try_from(v).unwrap_or(u32::MAX));
    }

    /// Bytes with their length.
    pub fn bytes(&mut self, v: &[u8]) {
        self.length(v.len());
        self.bytes.extend_from_slice(v);
    }

    /// A text with its length.
    pub fn text(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }

    /// A value that may be missing.
    pub fn option<T>(&mut self, v: Option<T>, write: impl FnOnce(&mut Writer, T)) {
        self.bool(v.is_some());
        if let Some(v) = v {
            write(self, v);
        }
    }

    /// Values with their number.
    pub fn list<T>(&mut self, all: &[T], mut write: impl FnMut(&mut Writer, &T)) {
        self.length(all.len());
        for v in all {
            write(self, v);
        }
    }
}

/// Takes a message apart.
#[derive(Debug)]
pub struct Reader<'a> {
    rest: &'a [u8],
    depth: u32,
    memory: usize,
}

impl<'a> Reader<'a> {
    /// Reads these bytes.
    pub fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { rest: bytes, depth: MAX_DEPTH, memory: MAX_MEMORY }
    }

    /// Whether all of it was read.
    pub fn finish(self) -> Result<(), Fault> {
        if self.rest.is_empty() { Ok(()) } else { Err(Fault::Rest) }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Fault> {
        let (head, rest) = self.rest.split_at_checked(n).ok_or(Fault::Short)?;
        self.rest = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Fault> {
        let (head, rest) = self.rest.split_first_chunk::<N>().ok_or(Fault::Short)?;
        self.rest = rest;
        Ok(*head)
    }

    /// One byte.
    pub fn u8(&mut self) -> Result<u8, Fault> {
        self.array().map(u8::from_le_bytes)
    }

    /// Two bytes.
    pub fn u16(&mut self) -> Result<u16, Fault> {
        self.array().map(u16::from_le_bytes)
    }

    /// Four bytes.
    pub fn u32(&mut self) -> Result<u32, Fault> {
        self.array().map(u32::from_le_bytes)
    }

    /// Eight bytes.
    pub fn u64(&mut self) -> Result<u64, Fault> {
        self.array().map(u64::from_le_bytes)
    }

    /// Four bytes.
    pub fn i32(&mut self) -> Result<i32, Fault> {
        self.array().map(i32::from_le_bytes)
    }

    /// A finite number.
    pub fn f32(&mut self) -> Result<f32, Fault> {
        let v = self.array().map(f32::from_le_bytes)?;
        if v.is_finite() { Ok(v) } else { Err(Fault::Value("number that is not finite")) }
    }

    /// 0 or 1.
    pub fn bool(&mut self) -> Result<bool, Fault> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Fault::Value("neither yes nor no")),
        }
    }

    /// Bytes, `max` at most. `what` names them in the fault.
    pub fn bytes(&mut self, max: usize, what: &'static str) -> Result<&'a [u8], Fault> {
        let n = self.u32()? as usize;
        if n > max {
            return Err(Fault::Long(what));
        }
        self.take(n)
    }

    /// A text of `max` bytes at most.
    pub fn text(&mut self, max: usize, what: &'static str) -> Result<&'a str, Fault> {
        std::str::from_utf8(self.bytes(max, what)?).map_err(|_| Fault::Value(what))
    }

    /// A value that may be missing.
    pub fn option<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T, Fault>) -> Result<Option<T>, Fault> {
        if self.bool()? { read(self).map(Some) } else { Ok(None) }
    }

    /// `max` values at most, of which each takes at least one byte.
    pub fn list<T>(
        &mut self,
        max: usize,
        what: &'static str,
        mut read: impl FnMut(&mut Self) -> Result<T, Fault>,
    ) -> Result<Vec<T>, Fault> {
        let n = self.u32()? as usize;
        if n > max {
            return Err(Fault::Long(what));
        }
        if n > self.rest.len() {
            return Err(Fault::Short);
        }
        let size = n.saturating_mul(size_of::<T>());
        self.memory = self.memory.checked_sub(size).ok_or(Fault::Long(what))?;
        // Not all at once: they may end after the first.
        let mut all = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            all.push(read(self)?);
        }
        Ok(all)
    }

    /// Reads something that may contain the same again. All types that do must
    /// use this, or a message of a few KB could use up the stack.
    pub fn nested<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T, Fault>) -> Result<T, Fault> {
        self.depth = self.depth.checked_sub(1).ok_or(Fault::Deep)?;
        let v = read(self);
        self.depth += 1;
        v
    }
}
