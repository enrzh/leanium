//! Messages in a stream of bytes.
//!
//! ```text
//! u32 length of the body | u16 kind | u8 open files | u8 0 | u64 about | body
//! ```
//!
//! `about` is the document, question or stream that the message belongs to; 0
//! if there is none. By the head alone it is decided whether a message may come:
//! each kind has a [`Rule`]. So nothing is kept of one that is refused.

#[cfg(unix)]
use std::os::fd::OwnedFd as OwnedHandle;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle;

use zeroize::Zeroize;

use crate::secret::MAX_SECRET_BODY;
use crate::wire::{Fault, Reader, Writer};

/// Bytes in front of each body.
pub const HEAD: usize = 16;
/// No body is longer, whatever its rule says.
pub const MAX_BODY: usize = 4 << 20;
/// Memory that is kept for the next messages.
const KEEP: usize = 128 << 10;
/// The same once nothing has come for a while.
const SMALL: usize = 4 << 10;

/// Which messages go first when several wait. Those of one lane stay in order;
/// one that is urgent may arrive before others that were sent earlier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Input, news, questions, to stop something.
    Urgent,
    /// Pieces of files, and tiles.
    Bulk,
}

/// What is allowed for a kind of message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Longest body.
    pub max: usize,
    /// How many open files come with it, neither more nor fewer.
    pub handles: u8,
    /// When it is sent.
    pub lane: Lane,
}

impl Rule {
    /// An urgent message without open files.
    pub const fn urgent(max: usize) -> Rule {
        Rule { max, handles: 0, lane: Lane::Urgent }
    }

    /// One that can wait, without open files.
    pub const fn bulk(max: usize) -> Rule {
        Rule { max, handles: 0, lane: Lane::Bulk }
    }
}

/// All messages that go one way. Each direction has a type of its own, so that
/// one end cannot send what only the other may.
pub trait Message: Sized {
    /// Its number.
    fn kind(&self) -> u16;
    /// Whether a password is in it: then its bytes are wiped once they are of no use.
    fn is_secret(&self) -> bool {
        false
    }
    /// Writes what is in it.
    fn write(&self, to: &mut Writer);
    /// What is allowed for a kind; `None` if there is none in this direction.
    fn rule(kind: u16) -> Option<Rule>;
    /// Reads what is in one of this kind.
    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault>;
}

/// A message that has arrived.
#[derive(Debug)]
pub struct Envelope<M> {
    /// What it belongs to. This is only what the other end says.
    pub about: u64,
    /// The message.
    pub message: M,
    /// The open files that came with it. They can be of any type.
    pub handles: Vec<OwnedHandle>,
    /// How many bytes it was.
    pub size: usize,
}

/// The bytes of a message, and its lane. The same rule holds here as at the
/// other end, so that a mistake shows where it was made.
pub fn encode<M: Message>(about: u64, message: &M, handles: usize) -> Result<(Vec<u8>, Lane), Fault> {
    let kind = message.kind();
    let rule = M::rule(kind).ok_or(Fault::Kind(kind))?;
    if handles != usize::from(rule.handles) {
        return Err(Fault::Handles);
    }
    // One with a password does not grow, or it would leave its bytes behind.
    let mut start = Vec::with_capacity(if message.is_secret() { HEAD + MAX_SECRET_BODY } else { HEAD });
    start.resize(HEAD, 0);
    let mut to = Writer::after(start);
    message.write(&mut to);
    let mut bytes = to.finish();
    let body = bytes.len() - HEAD;
    if body > rule.max.min(MAX_BODY) {
        return Err(Fault::Long("message"));
    }
    let mut head = Writer::default();
    head.u32(body as u32);
    head.u16(kind);
    head.u8(rule.handles);
    head.u8(0);
    head.u64(about);
    bytes[..HEAD].copy_from_slice(&head.finish());
    Ok((bytes, rule.lane))
}

/// Puts messages together from bytes that arrive in pieces of any size.
#[derive(Debug, Default)]
pub struct Frames {
    bytes: Vec<u8>,
    /// Up to here they are done with.
    start: usize,
    /// Those of messages that are not complete.
    handles: Vec<OwnedHandle>,
    failed: Option<Fault>,
}

impl Frames {
    /// Adds what has arrived. All messages that are complete should have been
    /// taken out before.
    pub fn push(&mut self, bytes: &[u8], handles: &mut Vec<OwnedHandle>) {
        if self.failed.is_some() {
            handles.clear();
            return;
        }
        self.bytes.drain(..self.start);
        self.start = 0;
        self.bytes.extend_from_slice(bytes);
        self.handles.append(handles);
    }

    /// Whether no message has begun.
    pub fn is_empty(&self) -> bool {
        self.start == self.bytes.len()
    }

    /// Nothing comes for now: gives back room that only a long message has needed. Returns
    /// whether there was any.
    pub fn shrink(&mut self) -> bool {
        let is_large = self.is_large();
        if is_large {
            (self.bytes, self.start) = (Vec::new(), 0);
        }
        is_large
    }

    /// Whether [`shrink`](Self::shrink) would give anything back.
    pub fn is_large(&self) -> bool {
        self.is_empty() && self.bytes.capacity() > SMALL
    }

    /// How many open files belong to messages that are not complete.
    pub fn waiting_handles(&self) -> usize {
        self.handles.len()
    }

    /// The next message; `None` if it is not all there. After a fault there is
    /// never another message, only the same fault.
    pub fn next<M: Message>(&mut self) -> Result<Option<Envelope<M>>, Fault> {
        if let Some(fault) = self.failed {
            return Err(fault);
        }
        let next = self.read();
        if let Err(fault) = next {
            *self = Frames { failed: Some(fault), ..Frames::default() };
        }
        next
    }

    fn read<M: Message>(&mut self) -> Result<Option<Envelope<M>>, Fault> {
        let rest = self.bytes.get(self.start..).unwrap_or_default();
        if rest.is_empty() {
            if self.bytes.capacity() > KEEP {
                (self.bytes, self.start) = (Vec::new(), 0);
            }
            // They travel with the first byte of their message.
            return if self.handles.is_empty() { Ok(None) } else { Err(Fault::Handles) };
        }
        let Some((head, rest)) = rest.split_at_checked(HEAD) else { return Ok(None) };
        let mut head = Reader::new(head);
        let (length, kind) = (head.u32()? as usize, head.u16()?);
        let (handles, zero, about) = (head.u8()?, head.u8()?, head.u64()?);
        let rule = M::rule(kind).ok_or(Fault::Kind(kind))?;
        if zero != 0 {
            return Err(Fault::Value("head"));
        }
        if length > rule.max.min(MAX_BODY) {
            return Err(Fault::Long("message"));
        }
        let handles = usize::from(handles);
        if handles != usize::from(rule.handles) || handles > self.handles.len() {
            return Err(Fault::Handles);
        }
        let Some(body) = rest.get(..length) else { return Ok(None) };
        let mut body = Reader::new(body);
        let message = M::read(kind, &mut body)?;
        body.finish()?;
        let end = self.start + HEAD + length;
        if message.is_secret() {
            if end >= self.bytes.len() {
                // All that was ever in it.
                self.bytes.zeroize();
                self.start = 0;
            } else {
                self.bytes.get_mut(self.start..end).unwrap_or_default().zeroize();
                self.start = end;
            }
        } else {
            self.start = end;
        }
        Ok(Some(Envelope { about, message, handles: self.handles.drain(..handles).collect(), size: HEAD + length }))
    }
}

#[test]
fn refusal_needs_no_socket() {
    let answer = crate::Answer::Refused("unavailable".into());
    let (mut bytes, _) = encode(17, &answer, 0).unwrap();
    let mut frames = Frames::default();
    frames.push(&bytes[..HEAD], &mut Vec::new());
    assert!(frames.next::<crate::Answer>().unwrap().is_none());
    frames.push(&bytes[HEAD..], &mut Vec::new());
    let received = frames.next::<crate::Answer>().unwrap().unwrap();
    assert_eq!((received.about, received.message), (17, answer));
    assert!(received.handles.is_empty());

    bytes[6] = 1;
    frames.push(&bytes, &mut Vec::new());
    assert_eq!(frames.next::<crate::Answer>().unwrap_err(), Fault::Handles);
}
