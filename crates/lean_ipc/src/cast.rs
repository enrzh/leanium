//! `BroadcastChannel`s, and locks (`navigator.locks`), of documents whose pages have processes of their own. The page
//! process says that a document has opened one ([`Cast`]); who else is of its origin and
//! partition is for the browser to know, by its own record of the document. All messages
//! go through the browser, those between two frames of one process, too.
//!
//! All of it is in the bulk lane, both ways, so that it stays in order and a flood waits.

use crate::wire::{Fault, Reader, Writer};

/// Longest name of a channel.
pub const MAX_NAME: usize = 64 << 10;
/// Most channels that a process has open, and most bytes of their names. Script gets an error
/// for more; a process that opens more all the same is not heard any more.
pub const MAX_CHANNELS: usize = 10_000;
/// See [`MAX_CHANNELS`].
pub const MAX_NAMES: usize = 1 << 20;
/// Longest piece of a message.
pub const MAX_PIECE: usize = 64 << 10;
/// Longest message, and most bytes that wait for one process. More are lost, as in one
/// process for a page that does not run.
pub const MAX_CAST: usize = 64 << 20;

/// What a page process says. `channel` is a number of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cast {
    /// A document, or a worker of it, has opened one.
    Join {
        /// The number of the channel, a new one.
        channel: u64,
        /// The document.
        document: u32,
        /// Its name.
        name: String,
    },
    /// A document, or a worker of it, wants to use locks. What it says on this channel and hears
    /// there are orders and answers as `lean_js::LockBook` has them.
    Locks {
        /// The number of the channel, a new one.
        channel: u64,
        /// The document.
        document: u32,
    },
    /// It is closed.
    Leave(u64),
    /// A message for all others. The pieces of one stay together.
    Say {
        /// Who says it.
        channel: u64,
        /// The next bytes, of which only `lean_js` knows more.
        bytes: Vec<u8>,
        /// It is complete with these.
        last: bool,
    },
}

/// A piece of a message from another one; `about` is the number of the channel that hears
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    /// The next bytes.
    pub bytes: Vec<u8>,
    /// It is complete with these.
    pub last: bool,
}

fn piece(from: &mut Reader<'_>) -> Result<Vec<u8>, Fault> {
    from.bytes(MAX_PIECE, "piece").map(<[u8]>::to_vec)
}

impl Cast {
    pub(crate) const MAX: usize = MAX_PIECE + 32;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Cast::Join { channel, document, name } => {
                to.u8(0);
                to.u64(*channel);
                to.u32(*document);
                to.text(name);
            }
            Cast::Locks { channel, document } => {
                to.u8(3);
                to.u64(*channel);
                to.u32(*document);
            }
            Cast::Leave(channel) => {
                to.u8(1);
                to.u64(*channel);
            }
            Cast::Say { channel, bytes, last } => {
                to.u8(2);
                to.u64(*channel);
                to.bytes(bytes);
                to.bool(*last);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Cast, Fault> {
        Ok(match from.u8()? {
            0 => Cast::Join { channel: from.u64()?, document: from.u32()?, name: from.text(MAX_NAME, "name")?.to_owned() },
            1 => Cast::Leave(from.u64()?),
            2 => Cast::Say { channel: from.u64()?, bytes: piece(from)?, last: from.bool()? },
            3 => Cast::Locks { channel: from.u64()?, document: from.u32()? },
            _ => return Err(Fault::Value("word about a channel")),
        })
    }
}

impl Heard {
    pub(crate) const MAX: usize = MAX_PIECE + 8;

    pub(crate) fn write(&self, to: &mut Writer) {
        to.bytes(&self.bytes);
        to.bool(self.last);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Heard, Fault> {
        Ok(Heard { bytes: piece(from)?, last: from.bool()? })
    }
}
