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
/// Most origins that a frame lets do one thing, and the longest of them. More are
/// left out, so they may not.
pub const MAX_LET: usize = 64;
/// See [`MAX_LET`].
pub const MAX_LET_ORIGIN: usize = 512;
const MAX_URL: usize = 64 << 10;

/// Which documents a frame lets do one thing, by its `allow` and `allowfullscreen`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lets {
    /// Each.
    pub all: bool,
    /// Those of these origins.
    pub origins: Vec<String>,
}

/// What a frame lets its documents do, by its `allow`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lent {
    /// Fill the screen.
    pub fullscreen: Lets,
    /// Keep the screen on.
    pub wakes: Lets,
    /// Ask where the user is.
    pub places: Lets,
    /// Register public key credentials.
    pub register: Lets,
    /// Authenticate with public key credentials.
    pub authenticate: Lets,
}

/// The frame that asks for a document. The one that it is in is named by the
/// `Want`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Framed {
    /// What the frame and those around it take away: what each allows.
    pub sandbox: Vec<String>,
    /// The document that leads there. From [`EMBEDDER`] on it is taken for
    /// [`UNKNOWN`].
    pub led_by: u32,
    /// By a form.
    pub form: bool,
    /// The new document replaces the current entry in this frame.
    pub replace: bool,
    /// What the frame lets whom do.
    pub lent: Lent,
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
    /// The blocker of the user may hide something in it, see [`crate::still::Open::hides`].
    pub hides: bool,
}

impl Lets {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.bool(self.all);
        let origins: Vec<&String> = self.origins.iter().filter(|o| o.len() <= MAX_LET_ORIGIN).take(MAX_LET).collect();
        to.list(&origins, |to, origin| to.text(origin));
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Lets, Fault> {
        let all = from.bool()?;
        let origins = from.list(MAX_LET, "origins", |from| from.text(MAX_LET_ORIGIN, "origin").map(str::to_owned))?;
        Ok(Lets { all, origins })
    }
}

impl Lent {
    /// The longest of all.
    pub(crate) const MAX: usize = 5 * (MAX_LET * (MAX_LET_ORIGIN + 4) + 8);

    pub(crate) fn write(&self, to: &mut Writer) {
        [&self.fullscreen, &self.wakes, &self.places, &self.register, &self.authenticate].into_iter().for_each(|lets| lets.write(to));
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Lent, Fault> {
        Ok(Lent { fullscreen: Lets::read(from)?, wakes: Lets::read(from)?, places: Lets::read(from)?, register: Lets::read(from)?, authenticate: Lets::read(from)? })
    }
}

impl Framed {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.list(&self.sandbox, |to, words| to.text(words));
        to.u32(self.led_by);
        to.bool(self.form);
        to.bool(self.replace);
        self.lent.write(to);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Framed, Fault> {
        Ok(Framed {
            sandbox: from.list(MAX_SANDBOXES, "sandboxes", |from| from.text(MAX_SANDBOX, "sandbox").map(str::to_owned))?,
            led_by: from.u32()?,
            form: from.bool()?,
            replace: from.bool()?,
            lent: Lent::read(from)?,
        })
    }
}

impl Shown {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.u32(self.document);
        to.u8(self.kind);
        to.text(if self.referrer.len() <= MAX_URL { &self.referrer } else { "" });
        to.bool(self.hides);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Shown, Fault> {
        Ok(Shown { document: from.u32()?, kind: from.u8()?, referrer: from.text(MAX_URL, "referrer")?.to_owned(), hides: from.bool()? })
    }
}
