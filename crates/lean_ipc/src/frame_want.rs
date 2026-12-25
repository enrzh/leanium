//! What a [`Want`](crate::want::Want) for the document of a frame says on top,
//! and its [`Got`](crate::want::Got).
//!
//! The browser gives each document that it hands to a page process a number.
//! Requests, sockets and links name the document that they are of; which rules
//! hold for that is known to the browser. All documents of a process belong to
//! one site, so what a process can win with a wrong number is nothing that it
//! could not have in another way.

use crate::wire::{Fault, Reader, Writer};

/// The document of the tab.
pub const FIRST: u32 = 0;
/// A document that the browser does not know: one with an origin like no other
/// that was never loaded.
pub const UNKNOWN: u32 = u32::MAX;
/// The [`Shown::kind`] of a document of another site, which has a process of its own.
/// Nothing of it comes here: [`Shown::document`] is the number of the frame for
/// [`crate::far_frame`], and [`Shown::referrer`] the origin, empty for one like no
/// other. It says the same if the document could not be had.
pub const FAR: u8 = u8::MAX;
/// With the number that a far frame has in its own process: the document around
/// it, which is in another process. Only the browser knows that one. As
/// [`Want::document`](crate::want::Want::document) it says that the frame goes on;
/// nothing is done in the name of that document, see [`Framed::led_by`].
pub const EMBEDDER: u32 = 1 << 31;
/// Most sandboxes around the document of a frame, and the longest of them.
pub const MAX_SANDBOXES: usize = 64;
/// See [`MAX_SANDBOXES`].
pub const MAX_SANDBOX: usize = 4096;
const MAX_URL: usize = 64 << 10;

/// The frame that asks for a document. The one that it is in is named by the
/// `Want`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Framed {
    /// What the frame and those around it take away: what each allows.
    pub sandbox: Vec<String>,
    /// The document that leads there. Only one of this process counts; any other is
    /// taken for [`UNKNOWN`].
    pub led_by: u32,
    /// By a form.
    pub form: bool,
}

/// A document for a frame. Its body, address and headers are those of the `Got`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// Its number.
    pub document: u32,
    /// How it is parsed, as `lean_shell` numbers it.
    pub kind: u8,
    /// Its `document.referrer`.
    pub referrer: String,
}

impl Framed {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.list(&self.sandbox, |to, words| to.text(words));
        to.u32(self.led_by);
        to.bool(self.form);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Framed, Fault> {
        Ok(Framed {
            sandbox: from.list(MAX_SANDBOXES, "sandboxes", |from| from.text(MAX_SANDBOX, "sandbox").map(str::to_owned))?,
            led_by: from.u32()?,
            form: from.bool()?,
        })
    }
}

impl Shown {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.u32(self.document);
        to.u8(self.kind);
        to.text(if self.referrer.len() <= MAX_URL { &self.referrer } else { "" });
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Shown, Fault> {
        Ok(Shown { document: from.u32()?, kind: from.u8()?, referrer: from.text(MAX_URL, "referrer")?.to_owned() })
    }
}
