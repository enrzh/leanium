//! WebGL: from who draws to the process that has the graphics processor
//! ([`Role::Gpu`](crate::Role)), and from a page in a process of its own to the browser, which looks at each message
//! and passes it on. What the calls are is known to `lean_paint::webgl`; here they are numbers.
//!
//! Each message is about [`question`](crate::devices::question)`(context, number)`. The numbers of a context rise.
//!
//! ```text
//! who draws                         who has the contexts
//!   Open ------------------------->
//!          <----------------------    Opened, or Refused
//!   Steps ------------------------>   calls that return nothing, many at a time
//!          <----------------------    Done, for all up to this number
//!   Ask -------------------------->
//!          <----------------------    Answer
//!   Memory ----------------------->   from the browser only, with an open file, see `lean_sys::Sheet`
//!   Show ------------------------->
//!          <----------------------    Shown, when the picture is in that memory, Nothing if unchanged, Retry if still pending
//!   Painted ---------------------->
//!   Close ------------------------>
//!          <----------------------    Closed
//! ```
//!
//! Data that is too long for a step goes before it: `Long`, then `Data` until all of it is there, then the step has
//! [`Extra::Sent`]. An answer with bytes comes as `Piece`s and then [`Reply::Sent`].

use crate::frame::{Message, Rule};
use crate::wire::{Fault, Reader, Writer};
use crate::FIRST_OWN;

/// Names these messages in the greeting; change it with them.
pub const BUILD: u64 = 3;
/// Numbers of a call.
pub const MAX_NUMBERS: usize = 16;
/// Bytes or text that a step has itself.
pub const MAX_INLINE: usize = 256 << 10;
/// Bytes of steps after which they are sent, and how many there may be.
pub const FULL: usize = 1 << 20;
/// Most steps of a message.
pub const MAX_STEPS: usize = 4096;
/// Longest [`Order::Data`] and [`News::Piece`].
pub const MAX_PIECE: usize = 1 << 20;
/// Longest data of a call: a picture of 4096 by 4096.
pub const MAX_DATA: usize = 64 << 20;
/// Longest side of a drawing buffer.
pub const MAX_SIDE: u32 = 8192;
/// Numbers of an answer: a program can have so many uniforms.
pub const MAX_ANSWER: usize = 4096;
/// Longest text of an answer.
pub const MAX_TEXT: usize = 256 << 10;

/// The last kinds, after those of [`media`](crate::media), both ways.
pub(crate) const KINDS: std::ops::RangeInclusive<u16> = FIRST_OWN + 128..=FIRST_OWN + 143;

const OPEN: u16 = FIRST_OWN + 128;
const MEMORY: u16 = FIRST_OWN + 129;
const LONG: u16 = FIRST_OWN + 130;
const DATA: u16 = FIRST_OWN + 131;
const STEPS: u16 = FIRST_OWN + 132;
const ASK: u16 = FIRST_OWN + 133;
const SHOW: u16 = FIRST_OWN + 134;
const PAINTED: u16 = FIRST_OWN + 135;
const CLOSE: u16 = FIRST_OWN + 136;

const OPENED: u16 = FIRST_OWN + 128;
const REFUSED: u16 = FIRST_OWN + 130;
const DONE: u16 = FIRST_OWN + 131;
const BUSY: u16 = FIRST_OWN + 132;
const PIECE: u16 = FIRST_OWN + 133;
const ANSWER: u16 = FIRST_OWN + 134;
const SHOWN: u16 = FIRST_OWN + 135;
const RETRY: u16 = FIRST_OWN + 139;
const NOTHING: u16 = FIRST_OWN + 136;
const LOST: u16 = FIRST_OWN + 137;
const CLOSED: u16 = FIRST_OWN + 138;

/// `WebGLContextAttributes`, as far as they matter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Look {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub premultiplied: bool,
    pub preserve: bool,
    /// Edges are smooth.
    pub smooth: bool,
    /// It is one of WebGL 2.
    pub is_two: bool,
}

impl Look {
    fn write(self, to: &mut Writer) {
        let all = [self.alpha, self.depth, self.stencil, self.premultiplied, self.preserve, self.smooth, self.is_two];
        to.u8(all.iter().rev().fold(0, |bits, on| bits << 1 | u8::from(*on)));
    }

    fn read(from: &mut Reader<'_>) -> Result<Look, Fault> {
        let bits = from.u8()?;
        if bits >= 1 << 7 {
            return Err(Fault::Value("attributes of a context"));
        }
        let on = |i: u32| bits >> i & 1 == 1;
        Ok(Look { alpha: on(0), depth: on(1), stencil: on(2), premultiplied: on(3), preserve: on(4), smooth: on(5), is_two: on(6) })
    }
}

/// What a call has besides numbers.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub enum Extra {
    None,
    Bytes(Vec<u8>),
    Text(String),
    /// The bytes that came before, see [`Order::Long`].
    Sent,
}

/// A call.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// Its number in the list of `lean_paint::webgl`.
    pub call: u16,
    /// What script gave it. Any number may be there, also one that is none.
    pub numbers: Vec<f64>,
    /// And data.
    pub extra: Extra,
}

impl Step {
    /// About how many bytes it is.
    pub fn size(&self) -> usize {
        16 + self.numbers.len() * 8
            + match &self.extra {
                Extra::Bytes(b) => b.len(),
                Extra::Text(t) => t.len(),
                Extra::None | Extra::Sent => 0,
            }
    }

    fn write(&self, to: &mut Writer) {
        to.u16(self.call);
        // More make a message that nobody reads.
        to.u8(u8::try_from(self.numbers.len()).unwrap_or(u8::MAX));
        self.numbers.iter().for_each(|n| to.u64(n.to_bits()));
        match &self.extra {
            Extra::None => to.u8(0),
            Extra::Bytes(b) => {
                to.u8(1);
                to.bytes(b);
            }
            Extra::Text(t) => {
                to.u8(2);
                to.text(t);
            }
            Extra::Sent => to.u8(3),
        }
    }

    fn read(from: &mut Reader<'_>) -> Result<Step, Fault> {
        let call = from.u16()?;
        let count = usize::from(from.u8()?);
        if count > MAX_NUMBERS {
            return Err(Fault::Long("numbers of a call"));
        }
        let mut numbers = Vec::with_capacity(count);
        for _ in 0..count {
            numbers.push(f64::from_bits(from.u64()?));
        }
        let extra = match from.u8()? {
            0 => Extra::None,
            1 => Extra::Bytes(from.bytes(MAX_INLINE, "data of a call")?.to_vec()),
            2 => Extra::Text(from.text(MAX_INLINE, "text of a call")?.to_owned()),
            3 => Extra::Sent,
            _ => return Err(Fault::Value("data of a call")),
        };
        Ok(Step { call, numbers, extra })
    }
}

/// What is wanted of a context.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    /// Make one.
    Open {
        /// Of its drawing buffer.
        size: [u32; 2],
        /// How it is made.
        look: Look,
        /// Contexts with the same number are of one site. A page has no say in it.
        site: u64,
    },
    /// Show pictures in this memory from now on; it has so many bytes, and its file is with it.
    Memory(u32),
    /// So many bytes come for the next step that wants them.
    Long(u32),
    /// Some of them.
    Data(Vec<u8>),
    /// Calls that return nothing.
    Steps(Vec<Step>),
    /// One that does.
    Ask(Step),
    /// The drawing buffer, if there is something new.
    Show,
    /// The user has seen what was shown.
    Painted,
    /// Nobody needs it any more.
    Close,
}

impl Order {
    /// About how many bytes it is.
    pub fn size(&self) -> usize {
        64 + match self {
            Order::Data(bytes) => bytes.len(),
            Order::Steps(steps) => steps.iter().map(Step::size).sum(),
            Order::Ask(step) => step.size(),
            _ => 0,
        }
    }
}

impl Message for Order {
    fn kind(&self) -> u16 {
        match self {
            Order::Open { .. } => OPEN,
            Order::Memory(_) => MEMORY,
            Order::Long(_) => LONG,
            Order::Data(_) => DATA,
            Order::Steps(_) => STEPS,
            Order::Ask(_) => ASK,
            Order::Show => SHOW,
            Order::Painted => PAINTED,
            Order::Close => CLOSE,
        }
    }

    fn write(&self, to: &mut Writer) {
        match self {
            Order::Open { size, look, site } => {
                size.iter().for_each(|v| to.u32(*v));
                look.write(to);
                to.u64(*site);
            }
            Order::Memory(len) | Order::Long(len) => to.u32(*len),
            Order::Data(bytes) => to.bytes(bytes),
            Order::Steps(steps) => to.list(steps, |to, step| step.write(to)),
            Order::Ask(step) => step.write(to),
            Order::Show | Order::Painted | Order::Close => {}
        }
    }

    /// All in one lane, as they have to stay in order.
    fn rule(kind: u16) -> Option<Rule> {
        // A step can come on top when they are nearly full.
        const STEP: usize = MAX_INLINE + MAX_NUMBERS * 8 + 16;
        match kind {
            OPEN => Some(Rule::bulk(17)),
            MEMORY => Some(Rule { handles: 1, ..Rule::bulk(4) }),
            LONG => Some(Rule::bulk(4)),
            DATA => Some(Rule::bulk(MAX_PIECE + 4)),
            STEPS => Some(Rule::bulk(FULL + STEP)),
            ASK => Some(Rule::bulk(STEP)),
            SHOW | PAINTED | CLOSE => Some(Rule::bulk(0)),
            _ => None,
        }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        match kind {
            OPEN => Ok(Order::Open { size: [from.u32()?, from.u32()?], look: Look::read(from)?, site: from.u64()? }),
            MEMORY => from.u32().map(Order::Memory),
            LONG => from.u32().map(Order::Long),
            DATA => from.bytes(MAX_PIECE, "data").map(|b| Order::Data(b.to_vec())),
            STEPS => from.list(MAX_STEPS, "calls", Step::read).map(Order::Steps),
            ASK => Step::read(from).map(Order::Ask),
            SHOW => Ok(Order::Show),
            PAINTED => Ok(Order::Painted),
            CLOSE => Ok(Order::Close),
            _ => Err(Fault::Kind(kind)),
        }
    }
}

/// What a call returns.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub enum Reply {
    None,
    Bool(bool),
    Number(f64),
    Numbers(Vec<f64>),
    Text(String),
    /// `WebGLActiveInfo`: name, size, type.
    Info(String, u32, u32),
    /// The bytes that came before.
    Sent,
}

impl Reply {
    fn write(&self, to: &mut Writer) {
        match self {
            Reply::None => to.u8(0),
            Reply::Bool(v) => {
                to.u8(1);
                to.bool(*v);
            }
            Reply::Number(v) => {
                to.u8(2);
                to.u64(v.to_bits());
            }
            Reply::Numbers(all) => {
                to.u8(3);
                to.list(all, |to, v| to.u64(v.to_bits()));
            }
            Reply::Text(text) => {
                to.u8(4);
                to.text(text);
            }
            Reply::Info(name, size, kind) => {
                to.u8(5);
                to.text(name);
                to.u32(*size);
                to.u32(*kind);
            }
            Reply::Sent => to.u8(6),
        }
    }

    fn read(from: &mut Reader<'_>) -> Result<Reply, Fault> {
        Ok(match from.u8()? {
            0 => Reply::None,
            1 => Reply::Bool(from.bool()?),
            2 => Reply::Number(f64::from_bits(from.u64()?)),
            3 => Reply::Numbers(from.list(MAX_ANSWER, "numbers", |from| from.u64().map(f64::from_bits))?),
            4 => Reply::Text(from.text(MAX_TEXT, "text")?.to_owned()),
            5 => Reply::Info(from.text(MAX_TEXT, "name")?.to_owned(), from.u32()?, from.u32()?),
            6 => Reply::Sent,
            _ => return Err(Fault::Value("answer")),
        })
    }
}

/// What becomes of a context, and answers.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// It is there, and its drawing buffer has this size.
    Opened([u32; 2]),
    /// There is none.
    Refused,
    /// The browser has made memory for its pictures, so many bytes; the file to read it is with this.
    Memory(u32),
    /// All up to this number is done. The context holds so many bytes.
    Done(u64),
    /// It takes a while, but it goes on.
    Busy,
    /// Bytes of an answer.
    Piece(Vec<u8>),
    /// The answer.
    Answer(Reply),
    /// The picture is in the memory, the lowest line first.
    Shown {
        /// Width and height.
        size: [u32; 2],
        /// Its colors are multiplied by alpha.
        premultiplied: bool,
    },
    /// There is nothing new to be seen.
    Nothing,
    /// A picture is pending but could not be copied.
    Retry,
    /// The context is lost, and whether that is the fault of its site. It still answers.
    Lost(bool),
    /// It is gone, and whether there was trouble with its last work.
    Closed(bool),
}

impl Message for News {
    fn kind(&self) -> u16 {
        match self {
            News::Opened(_) => OPENED,
            News::Refused => REFUSED,
            News::Memory(_) => MEMORY,
            News::Done(_) => DONE,
            News::Busy => BUSY,
            News::Piece(_) => PIECE,
            News::Answer(_) => ANSWER,
            News::Shown { .. } => SHOWN,
            News::Nothing => NOTHING,
            News::Retry => RETRY,
            News::Lost(_) => LOST,
            News::Closed(_) => CLOSED,
        }
    }

    fn write(&self, to: &mut Writer) {
        match self {
            News::Opened(size) => size.iter().for_each(|v| to.u32(*v)),
            News::Memory(len) => to.u32(*len),
            News::Done(held) => to.u64(*held),
            News::Piece(bytes) => to.bytes(bytes),
            News::Answer(reply) => reply.write(to),
            News::Shown { size, premultiplied } => {
                size.iter().for_each(|v| to.u32(*v));
                to.bool(*premultiplied);
            }
            News::Lost(trouble) | News::Closed(trouble) => to.bool(*trouble),
            News::Refused | News::Busy | News::Nothing | News::Retry => {}
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        match kind {
            OPENED => Some(Rule::bulk(8)),
            MEMORY => Some(Rule { handles: 1, ..Rule::bulk(4) }),
            DONE => Some(Rule::bulk(8)),
            PIECE => Some(Rule::bulk(MAX_PIECE + 4)),
            ANSWER => Some(Rule::bulk(MAX_TEXT + 16)),
            SHOWN => Some(Rule::bulk(9)),
            LOST | CLOSED => Some(Rule::bulk(1)),
            REFUSED | BUSY | NOTHING | RETRY => Some(Rule::bulk(0)),
            _ => None,
        }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        let size = |from: &mut Reader<'_>| -> Result<[u32; 2], Fault> {
            let size = [from.u32()?, from.u32()?];
            if size.iter().all(|v| (1..=MAX_SIDE).contains(v)) { Ok(size) } else { Err(Fault::Value("size of a context")) }
        };
        match kind {
            OPENED => size(from).map(News::Opened),
            REFUSED => Ok(News::Refused),
            MEMORY => from.u32().map(News::Memory),
            DONE => from.u64().map(News::Done),
            BUSY => Ok(News::Busy),
            PIECE => from.bytes(MAX_PIECE, "bytes").map(|b| News::Piece(b.to_vec())),
            ANSWER => Reply::read(from).map(News::Answer),
            SHOWN => Ok(News::Shown { size: size(from)?, premultiplied: from.bool()? }),
            NOTHING => Ok(News::Nothing),
            RETRY => Ok(News::Retry),
            LOST => from.bool().map(News::Lost),
            CLOSED => from.bool().map(News::Closed),
            _ => Err(Fault::Kind(kind)),
        }
    }
}

#[cfg(test)]
mod random;
