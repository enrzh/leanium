//! A page process has no network: what a page would load it asks the browser
//! for ([`Want`]), which does all the checks of the web with what it knows of
//! the document itself, and hands back what the page may have ([`Got`] and the
//! body in pieces).
//!
//! Codes are those of `lean_shell::security`, which reads them.

use crate::frame_want::{Framed, Lent, Shown, MAX_SANDBOX, MAX_SANDBOXES};
use crate::wire::{Fault, Reader, Writer};

/// Longest address.
pub const MAX_URL: usize = 64 << 10;
/// Longest body that is sent along.
pub const MAX_SENT: usize = 1 << 20;
/// Longest form that leads a frame, with its files. The browser holds all of it, as a redirect
/// may ask for it again.
pub const MAX_FORM: usize = 32 << 20;
/// Longest body that is handed over in pieces.
pub const MAX_UPLOAD: usize = 512 << 20;
/// Longest of these pieces. There is one at a time.
pub const MAX_PART: usize = 256 << 10;
/// Longest body that comes back.
pub const MAX_BODY_BACK: usize = 16 << 20;
/// Longest piece of it.
pub const MAX_PIECE: usize = 64 << 10;
/// Bytes of a [`Want::stream`] that may be on their way. No more are sent before the page
/// has [taken](Flow::Taken) some.
pub const WINDOW: usize = 1 << 20;
/// Longest reason for a refusal.
pub const MAX_REASON: usize = 1024;
/// Most headers.
pub const MAX_HEADERS: usize = 128;
/// Longest name and value of a header.
pub const MAX_HEADER: usize = 8 << 10;
/// All headers together.
pub const MAX_HEAD: usize = 64 << 10;
/// Longest of the other texts.
pub const MAX_SMALL: usize = 4096;
const MAX_INTEGRITY: usize = 8;
/// Longest content of a `<meta>`.
pub const MAX_META: usize = 64 << 10;

/// Longest body of a [`Want`] and of a [`Got`].
pub const MAX_WANT: usize = MAX_SENT + MAX_HEAD + 2 * MAX_URL + MAX_SANDBOXES * (MAX_SANDBOX + 4) + Lent::MAX + (64 << 10);
/// See [`MAX_WANT`].
pub const MAX_GOT: usize = 2 * MAX_HEAD + 2 * MAX_URL + (64 << 10);

/// Something that a page wants to load.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Want {
    pub url: String,
    pub destination: u8,
    pub mode: u8,
    pub credentials: u8,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Bytes of a body that is too long to go along, else 0. The browser asks for its pieces
    /// ([`crate::still::Down::Send`]).
    pub length: u32,
    pub integrity: Vec<String>,
    pub nonce: String,
    pub parser_inserted: bool,
    pub of_sheet: bool,
    /// 0 for that of the document.
    pub referrer_policy: u8,
    /// What script has asked for in place of the address of the document.
    pub referrer: Option<String>,
    pub cache: u8,
    pub redirect: u8,
    pub timeout_ms: u32,
    pub max_bytes: u32,
    /// The body is wanted while it arrives, however long that takes. Only for what script
    /// reads; for anything else this is not heeded.
    pub stream: bool,
    /// It goes on without the page (`keepalive`), so the browser makes it even if this comes
    /// with the last words of the page, see [`crate::still::Down::Bye`].
    pub outlives: bool,
    /// The document that wants it, see [`crate::frame_want`].
    pub document: u32,
    /// It is the document of a frame in that one.
    pub frame: Option<Framed>,
}

/// What a page process says of a [`Want::stream`] that is under way. In the lane of the
/// `Want`, so that it does not come before that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// So many bytes are used up; as many more may be sent.
    Taken(u32),
    /// No more is wanted.
    Stop,
}

impl Flow {
    pub(crate) const MAX: usize = 5;

    pub(crate) fn write(self, to: &mut Writer) {
        match self {
            Flow::Taken(bytes) => {
                to.u8(0);
                to.u32(bytes);
            }
            Flow::Stop => to.u8(1),
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Flow, Fault> {
        match from.u8()? {
            0 => from.u32().map(Flow::Taken),
            1 => Ok(Flow::Stop),
            _ => Err(Fault::Value("word about a stream")),
        }
    }
}

/// What a `<meta>` of the page has set. The browser does not read the page, so it
/// is told, and holds it against the page from then on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Meta {
    /// The content of a `content-security-policy`.
    Policy(String),
    /// The content of a `referrer`.
    Referrer(String),
}

impl Meta {
    pub(crate) fn write(&self, to: &mut Writer) {
        let (referrer, content) = match self {
            Meta::Policy(content) => (false, content),
            Meta::Referrer(content) => (true, content),
        };
        to.bool(referrer);
        to.text(content);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Meta, Fault> {
        let referrer = from.bool()?;
        let content = text(from, MAX_META)?;
        Ok(if referrer { Meta::Referrer(content) } else { Meta::Policy(content) })
    }
}

/// How long a request took, for `performance`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timed {
    /// Microseconds from when the browser began until it was sent, and until the answer came.
    pub sent: u32,
    pub answered: u32,
    /// The version of HTTP, as `lean_shell` numbers it.
    pub protocol: u8,
    /// Bytes on the wire, as sent, and decoded.
    pub sizes: [u64; 3],
    /// The document may know all that. If not, the rest is 0.
    pub detailed: bool,
}

/// What came of a [`Want`], without the body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Got {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub final_url: String,
    pub mime: String,
    pub charset: Option<String>,
    pub tainting: u8,
    pub redirected: bool,
    /// Headers that script may see of another origin.
    pub exposed: Vec<String>,
    /// Bytes of the body that follow; 0 for a [`Want::stream`], where the end is said.
    pub length: u32,
    /// It is the document of a frame.
    pub shown: Option<Shown>,
    /// Not for a [`Want::stream`], whose end is not there yet, nor for a document.
    pub timed: Option<Timed>,
}

fn text(from: &mut Reader<'_>, max: usize) -> Result<String, Fault> {
    from.text(max, "text").map(str::to_owned)
}

fn headers_out(to: &mut Writer, headers: &[(String, String)]) {
    // What is too much is left out, so that the message can be sent.
    let mut room = MAX_HEAD;
    let fits: Vec<_> = headers
        .iter()
        .filter(|(n, v)| n.len() <= MAX_HEADER && v.len() <= MAX_HEADER)
        .take(MAX_HEADERS)
        .take_while(|(n, v)| room.checked_sub(n.len() + v.len() + 8).map(|left| room = left).is_some())
        .collect();
    to.list(&fits, |to, (name, value)| {
        to.text(name);
        to.text(value);
    });
}

fn headers_in(from: &mut Reader<'_>) -> Result<Vec<(String, String)>, Fault> {
    from.list(MAX_HEADERS, "headers", |from| Ok((text(from, MAX_HEADER)?, text(from, MAX_HEADER)?)))
}

impl Want {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.text(&self.url);
        to.u8(self.destination);
        to.u8(self.mode);
        to.u8(self.credentials);
        to.text(&self.method);
        headers_out(to, &self.headers);
        to.bytes(&self.body);
        to.u32(self.length);
        to.list(&self.integrity[..self.integrity.len().min(MAX_INTEGRITY)], |to, i| to.text(i));
        to.text(&self.nonce);
        to.bool(self.parser_inserted);
        to.bool(self.of_sheet);
        to.u8(self.referrer_policy);
        to.option(self.referrer.as_deref(), Writer::text);
        to.u8(self.cache);
        to.u8(self.redirect);
        to.u32(self.timeout_ms);
        to.u32(self.max_bytes);
        to.bool(self.stream);
        to.bool(self.outlives);
        to.u32(self.document);
        to.option(self.frame.as_ref(), |to, frame| frame.write(to));
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Want, Fault> {
        let want = Want {
            url: text(from, MAX_URL)?,
            destination: from.u8()?,
            mode: from.u8()?,
            credentials: from.u8()?,
            method: text(from, 64)?,
            headers: headers_in(from)?,
            body: from.bytes(MAX_SENT, "body")?.to_vec(),
            length: from.u32()?,
            integrity: from.list(MAX_INTEGRITY, "integrity", |from| text(from, MAX_SMALL))?,
            nonce: text(from, MAX_SMALL)?,
            parser_inserted: from.bool()?,
            of_sheet: from.bool()?,
            referrer_policy: from.u8()?,
            referrer: from.option(|from| text(from, MAX_URL))?,
            cache: from.u8()?,
            redirect: from.u8()?,
            timeout_ms: from.u32()?,
            max_bytes: from.u32()?,
            stream: from.bool()?,
            outlives: from.bool()?,
            document: from.u32()?,
            frame: from.option(Framed::read)?,
        };
        if want.length as usize > MAX_UPLOAD || (want.length > 0 && !want.body.is_empty()) {
            return Err(Fault::Value("length of a body"));
        }
        Ok(want)
    }
}

impl Got {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.u16(self.status);
        headers_out(to, &self.headers);
        to.text(if self.final_url.len() <= MAX_URL { &self.final_url } else { "" });
        to.text(&self.mime[..self.mime.floor_char_boundary(MAX_SMALL)]);
        to.option(self.charset.as_deref().filter(|c| c.len() <= MAX_SMALL), Writer::text);
        to.u8(self.tainting);
        to.bool(self.redirected);
        let exposed: Vec<_> = self.exposed.iter().filter(|e| e.len() <= 256).take(MAX_HEADERS).collect();
        to.list(&exposed, |to, e| to.text(e));
        to.u32(self.length);
        to.option(self.shown.as_ref(), |to, shown| shown.write(to));
        to.option(self.timed, |to, timed| {
            to.u32(timed.sent);
            to.u32(timed.answered);
            to.u8(timed.protocol);
            timed.sizes.into_iter().for_each(|size| to.u64(size));
            to.bool(timed.detailed);
        });
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Got, Fault> {
        Ok(Got {
            status: from.u16()?,
            headers: headers_in(from)?,
            final_url: text(from, MAX_URL)?,
            mime: text(from, MAX_SMALL)?,
            charset: from.option(|from| text(from, MAX_SMALL))?,
            tainting: from.u8()?,
            redirected: from.bool()?,
            exposed: from.list(MAX_HEADERS, "exposed", |from| text(from, 256))?,
            length: from.u32()?,
            shown: from.option(Shown::read)?,
            timed: from.option(|from| {
                Ok(Timed { sent: from.u32()?, answered: from.u32()?, protocol: from.u8()?, sizes: [from.u64()?, from.u64()?, from.u64()?], detailed: from.bool()? })
            })?,
        })
    }
}
