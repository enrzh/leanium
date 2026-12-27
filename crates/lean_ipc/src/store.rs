//! What documents keep: cookies, `localStorage`, `sessionStorage` and databases. A
//! page process has none of it. It asks the browser ([`Keep`], [`Query`]), and names a
//! document by the number that the browser gave it; whose data that is follows from the
//! browser's own record of the document and from nothing that is said here.
//!
//! What only changes something is not answered ([`Keep::SetCookie`],
//! [`Keep::Change`]). It is in the lane of `Up::Tell`, so it is there before the browser
//! hears that the page goes elsewhere. The process says [`Keep::Sync`] before more than
//! [`WINDOW`] bytes of that are on their way, and waits for the answer.
//!
//! ```text
//! page process                          browser
//!   Cookie, Area, Sync, Query ... --->    about a number of the page process
//!            <------------------------   Part ... | No, about the same number
//!            <------------------------   News ... about a number of Area
//!            <------------------------   Stale; Poll about the number of a Desk
//! ```

use crate::wire::{Fault, Reader, Writer};

/// Longest piece of something.
pub const MAX_PIECE: usize = 64 << 10;
/// Longest address.
pub const MAX_URL: usize = 64 << 10;
/// Longest text of a cookie. The jar takes none that is longer.
pub const MAX_COOKIE: usize = 16 << 10;
/// Longest [`Change`], all pieces together.
pub const MAX_CHANGE: usize = 24 << 20;
/// Longest question to a database, all pieces together, and longest answer.
pub const MAX_QUERY: usize = 80 << 20;
/// Bytes of changes that may be on their way.
pub const WINDOW: usize = 1 << 20;

/// What a page process wants of what is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keep {
    /// The cookies that script of the document may read at an address of its origin. The
    /// answer is a [`Cookies`].
    Cookie {
        /// The document.
        document: u32,
        /// Its address by now.
        url: String,
    },
    /// Script sets one.
    SetCookie {
        /// The document.
        document: u32,
        /// Its address by now.
        url: String,
        /// As script wrote it.
        cookie: String,
    },
    /// The document hears of changes from now on. With `items`, the answer is what is in
    /// the area; else there is none.
    Area {
        /// A number of the page process for the document, for as long as it is there.
        ear: u64,
        /// The document.
        document: u32,
        /// Its script engine: documents that share one tell each other.
        engine: u32,
        /// 0 for `localStorage`, 1 for `sessionStorage`.
        area: u8,
        /// Whether the items are wanted.
        items: bool,
    },
    /// A piece of a [`Change`].
    Change {
        /// Its bytes.
        bytes: Vec<u8>,
        /// It is complete with these.
        last: bool,
    },
    /// The document with this number of [`Keep::Area`] is gone.
    Shut(u64),
    /// Is all of the above done?
    Sync,
    /// A document or a worker begins to use databases, under a number of the page process.
    Desk {
        /// The number.
        desk: u64,
        /// The document.
        document: u32,
    },
    /// It is gone. What it had begun is undone.
    Leave(u64),
    /// What is kept of a script of the document, so that it need not be compiled again. The
    /// answer is [`CODE_NO`], [`CODE_WANTED`], or [`CODE_IS`] with the bytes after it;
    /// [`Kept::No`] if nothing is ever kept for this document.
    Code {
        /// The document.
        document: u32,
        /// The script and the engine.
        key: [u8; 32],
    },
    /// A piece of that, to be kept. All pieces of one come one after the other.
    Made {
        /// The document.
        document: u32,
        /// As with [`Keep::Code`].
        key: [u8; 32],
        /// The next bytes.
        bytes: Vec<u8>,
        /// It is complete with these.
        last: bool,
    },
}

/// The first byte of an answer to [`Keep::Code`]: there is nothing yet.
pub const CODE_NO: u8 = 0;
/// The same, and it is worth keeping.
pub const CODE_WANTED: u8 = 1;
/// It follows.
pub const CODE_IS: u8 = 2;
/// Longest of what is kept of one script.
pub const MAX_CODE: usize = 8 << 20;

/// A piece of a question to a database; `about` is the number of the question. There is
/// one at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// The number of a [`Keep::Desk`].
    pub desk: u64,
    /// The next bytes of the question, of which only `lean_shell` knows more.
    pub bytes: Vec<u8>,
    /// It is complete with these.
    pub last: bool,
}

/// What the browser says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    /// There is no such thing, or not for this document.
    No,
    /// The next bytes of an answer.
    Part {
        /// The bytes.
        bytes: Vec<u8>,
        /// It is complete with these.
        last: bool,
    },
    /// Someone else has changed an area; `about` is the number of [`Keep::Area`].
    News {
        /// As there.
        area: u8,
        /// It is not said what: the area has to be read again.
        lost: bool,
        /// The next bytes of what `web_storage.js` is told.
        bytes: Vec<u8>,
        /// It is complete with these.
        last: bool,
    },
}

/// What the browser says before anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// Cookies have changed. Those with a lower [`Cookies::number`] are old.
    Stale(u64),
    /// Something has happened to a database; `about` is the number of [`Keep::Desk`].
    Poll,
}

/// The cookies of a document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cookies {
    /// How often they had changed before.
    pub number: u64,
    /// As `document.cookie` shows them.
    pub text: String,
}

/// A change of an area. The texts are JSON, as `web_storage.js` writes them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// The number of [`Keep::Area`].
    pub ear: u64,
    /// As there.
    pub area: u8,
    /// The address of the document, for the event.
    pub url: String,
    /// `None` if all items go.
    pub key: Option<String>,
    /// `None` if the item goes.
    pub value: Option<String>,
}

fn area(from: &mut Reader<'_>) -> Result<u8, Fault> {
    Some(from.u8()?).filter(|n| *n < 2).ok_or(Fault::Value("area"))
}

fn text(from: &mut Reader<'_>, max: usize, what: &'static str) -> Result<String, Fault> {
    from.text(max, what).map(str::to_owned)
}

fn key(from: &mut Reader<'_>) -> Result<[u8; 32], Fault> {
    let mut key = [0; 32];
    for byte in &mut key {
        *byte = from.u8()?;
    }
    Ok(key)
}

fn piece(from: &mut Reader<'_>) -> Result<Vec<u8>, Fault> {
    from.bytes(MAX_PIECE, "piece").map(<[u8]>::to_vec)
}

impl Cookies {
    /// As the bytes of an answer.
    pub fn pack(&self) -> Vec<u8> {
        let mut to = Writer::default();
        to.u64(self.number);
        to.text(&self.text);
        to.finish()
    }

    /// Undoes [`pack`](Self::pack).
    pub fn unpack(bytes: &[u8]) -> Result<Cookies, Fault> {
        let mut from = Reader::new(bytes);
        let cookies = Cookies { number: from.u64()?, text: text(&mut from, bytes.len(), "cookies")? };
        from.finish()?;
        Ok(cookies)
    }
}

impl Change {
    /// As bytes, for [`Keep::Change`].
    pub fn pack(&self) -> Vec<u8> {
        let mut to = Writer::default();
        to.u64(self.ear);
        to.u8(self.area);
        to.text(&self.url);
        to.option(self.key.as_deref(), Writer::text);
        to.option(self.value.as_deref(), Writer::text);
        to.finish()
    }

    /// Undoes [`pack`](Self::pack).
    pub fn unpack(bytes: &[u8]) -> Result<Change, Fault> {
        let mut from = Reader::new(bytes);
        let change = Change {
            ear: from.u64()?,
            area: area(&mut from)?,
            // In quotation marks, and each sign may take two.
            url: text(&mut from, 2 * MAX_URL + 2, "address")?,
            key: from.option(|from| text(from, MAX_CHANGE, "key"))?,
            value: from.option(|from| text(from, MAX_CHANGE, "value"))?,
        };
        from.finish()?;
        Ok(change)
    }
}

impl Keep {
    pub(crate) const MAX: usize = 2 * MAX_URL + 64;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Keep::Cookie { document, url } => {
                to.u8(0);
                to.u32(*document);
                to.text(url);
            }
            Keep::SetCookie { document, url, cookie } => {
                to.u8(1);
                to.u32(*document);
                to.text(url);
                to.text(cookie);
            }
            Keep::Area { ear, document, engine, area, items } => {
                to.u8(2);
                to.u64(*ear);
                to.u32(*document);
                to.u32(*engine);
                to.u8(*area);
                to.bool(*items);
            }
            Keep::Change { bytes, last } => {
                to.u8(3);
                to.bytes(bytes);
                to.bool(*last);
            }
            Keep::Shut(ear) => {
                to.u8(4);
                to.u64(*ear);
            }
            Keep::Sync => to.u8(5),
            Keep::Desk { desk, document } => {
                to.u8(6);
                to.u64(*desk);
                to.u32(*document);
            }
            Keep::Leave(desk) => {
                to.u8(7);
                to.u64(*desk);
            }
            Keep::Code { document, key } => {
                to.u8(8);
                to.u32(*document);
                key.iter().for_each(|b| to.u8(*b));
            }
            Keep::Made { document, key, bytes, last } => {
                to.u8(9);
                to.u32(*document);
                key.iter().for_each(|b| to.u8(*b));
                to.bytes(bytes);
                to.bool(*last);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Keep, Fault> {
        Ok(match from.u8()? {
            0 => Keep::Cookie { document: from.u32()?, url: text(from, MAX_URL, "address")? },
            1 => Keep::SetCookie {
                document: from.u32()?,
                url: text(from, MAX_URL, "address")?,
                cookie: text(from, MAX_COOKIE, "cookie")?,
            },
            2 => Keep::Area { ear: from.u64()?, document: from.u32()?, engine: from.u32()?, area: area(from)?, items: from.bool()? },
            3 => Keep::Change { bytes: piece(from)?, last: from.bool()? },
            4 => Keep::Shut(from.u64()?),
            5 => Keep::Sync,
            6 => Keep::Desk { desk: from.u64()?, document: from.u32()? },
            7 => Keep::Leave(from.u64()?),
            8 => Keep::Code { document: from.u32()?, key: key(from)? },
            9 => Keep::Made { document: from.u32()?, key: key(from)?, bytes: piece(from)?, last: from.bool()? },
            _ => return Err(Fault::Value("what is kept")),
        })
    }
}

impl Query {
    pub(crate) const MAX: usize = MAX_PIECE + 16;

    pub(crate) fn write(&self, to: &mut Writer) {
        to.u64(self.desk);
        to.bytes(&self.bytes);
        to.bool(self.last);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Query, Fault> {
        Ok(Query { desk: from.u64()?, bytes: piece(from)?, last: from.bool()? })
    }
}

impl Kept {
    pub(crate) const MAX: usize = MAX_PIECE + 16;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Kept::No => to.u8(0),
            Kept::Part { bytes, last } => {
                to.u8(1);
                to.bytes(bytes);
                to.bool(*last);
            }
            Kept::News { area, lost, bytes, last } => {
                to.u8(2);
                to.u8(*area);
                to.bool(*lost);
                to.bytes(bytes);
                to.bool(*last);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Kept, Fault> {
        Ok(match from.u8()? {
            0 => Kept::No,
            1 => Kept::Part { bytes: piece(from)?, last: from.bool()? },
            2 => Kept::News { area: area(from)?, lost: from.bool()?, bytes: piece(from)?, last: from.bool()? },
            _ => return Err(Fault::Value("answer about what is kept")),
        })
    }
}

impl Note {
    pub(crate) const MAX: usize = 9;

    pub(crate) fn write(self, to: &mut Writer) {
        match self {
            Note::Stale(number) => {
                to.u8(0);
                to.u64(number);
            }
            Note::Poll => to.u8(1),
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Note, Fault> {
        match from.u8()? {
            0 => from.u64().map(Note::Stale),
            1 => Ok(Note::Poll),
            _ => Err(Fault::Value("note about what is kept")),
        }
    }
}
