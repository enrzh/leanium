//! Service workers of pages that have processes of their own. The browser has the
//! registrations, scopes and scripts, and says which worker answers for which document;
//! a worker runs in a process like that of a page, behind the same fence.
//!
//! A page process says something for a document ([`Serve`]) and names that by its number.
//! Whose workers it is about follows from the browser's own record of the document. The
//! process of a worker names nobody: there is one worker in it, and the browser knows
//! which.
//!
//! Shared workers go the same way: a page asks for one with a note ([`Serve::Say`]), the
//! browser looks for the one that the document may share, and its script runs in a process
//! that is told [`Down::Work`](crate::still::Down::Work).
//!
//! What is said is a note, an order or a report of `lean_shell`, as bytes that this
//! crate does not look at, in pieces ([`Piece`]). The pieces of one stay together. All of
//! it is in the bulk lane, so that it stays in order and a flood waits.
//!
//! ```text
//! page process                          browser                    process of a worker
//!   Serve::Listen, Say, Gone  ------>
//!   Serve::Controller         ------>
//!            <------------------------  Kept::Part, about the same number
//!            <------------------------  Serve, about the document
//!                                       Work (orders)  --------->
//!                                       <-----------------------   Work (reports)
//! ```

use crate::wire::{Fault, Reader, Writer};

/// Longest piece.
pub const MAX_PIECE: usize = 64 << 10;
/// Most bytes of all pieces that belong together.
pub const MAX_NOTE: usize = 80 << 20;

/// A part of something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    /// The next bytes.
    pub bytes: Vec<u8>,
    /// It is complete with these.
    pub last: bool,
}

/// What a page process says about a document, whose number comes first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Serve {
    /// It wants to hear what there is for the document from now on.
    Listen(u32),
    /// Who controls it? Answered with [`crate::store::Kept`].
    Controller(u32),
    /// Its script says something.
    Say(u32, Piece),
    /// It is gone, and no worker has to wait for it any more.
    Gone(u32),
}

impl Piece {
    pub(crate) const MAX: usize = MAX_PIECE + 8;

    pub(crate) fn write(&self, to: &mut Writer) {
        to.bytes(&self.bytes);
        to.bool(self.last);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Piece, Fault> {
        Ok(Piece { bytes: from.bytes(MAX_PIECE, "piece")?.to_vec(), last: from.bool()? })
    }
}

impl Serve {
    pub(crate) const MAX: usize = Piece::MAX + 8;

    pub(crate) fn write(&self, to: &mut Writer) {
        let (kind, document) = match self {
            Serve::Listen(document) => (0, document),
            Serve::Controller(document) => (1, document),
            Serve::Say(document, _) => (2, document),
            Serve::Gone(document) => (3, document),
        };
        to.u8(kind);
        to.u32(*document);
        if let Serve::Say(_, piece) = self {
            piece.write(to);
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Serve, Fault> {
        let (kind, document) = (from.u8()?, from.u32()?);
        Ok(match kind {
            0 => Serve::Listen(document),
            1 => Serve::Controller(document),
            2 => Serve::Say(document, Piece::read(from)?),
            3 => Serve::Gone(document),
            _ => return Err(Fault::Value("word about service workers")),
        })
    }
}
