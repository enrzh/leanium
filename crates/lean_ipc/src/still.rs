//! A page as pictures of rows of tiles: the messages of [`Role::Page`](crate::Role).
//!
//! The browser fetches the document and hands it over; the page process lays it
//! out, runs its scripts and paints rows of tiles, each as wide as the page,
//! when they are asked for. It is a step to the messages of
//! [`scene`](crate::scene), whose pictures it uses.
//!
//! ```text
//! browser                               page process
//!   Open, Data ... ------------------->   as they arrive, the last one is All
//!            <------------------------   Laid, maybe before All; again when the page changes
//!   Pad  ---- about PADS + index ---->   only before Shown, see `pad`
//!            <------------------------   Head, Piece ... | Nothing
//!   Shown --------------------------->   the next Laid may come
//!   Row  ---- about row + 1 --------->
//!            <------------------------   Head, Piece ... | Nothing
//!   Sharp --- about SHARPS ---------->   while the user has magnified the page
//!            <------------------------   Head, Piece ... | Nothing
//!   Resize -- about its number ------>
//!            <------------------------   Laid ..., Done about that number
//! ```

use crate::access::Tree;
use crate::act::{Act, Tell};
use crate::cast::{Cast, Heard};
use crate::devices::{DecoderAct, DecoderNews, SpeakerAct, SpeakerNews};
use crate::far_frame::Word;
use crate::favor::{area_in, area_out, Area, Deed, Favor, Question, Reply, Saved, MAX_READ};
use crate::frame::{Message, Rule};
use crate::gl;
use crate::icon::{self, Icon};
use crate::media;
use crate::pad::{self, Pad};
use crate::rest;
use crate::scene::News;
use crate::serve::{Piece, Serve};
use crate::socket::{SocketAct, SocketNews};
use crate::store::{Keep, Kept, Note, Query};
use crate::studio::{StudioAct, StudioNews};
use crate::want::{Flow, Got, Meta, Want, MAX_GOT, MAX_META, MAX_PART, MAX_PIECE, MAX_REASON, MAX_WANT};
use crate::wire::{Fault, Reader, Writer};
use crate::FIRST_OWN;

/// Names these messages in the greeting; change it with them.
pub const BUILD: u64 = 132;
/// Longest piece of a document.
pub const MAX_DATA: usize = 64 << 10;
/// Longest document of a page, as long as one that is shown in the browser itself.
pub const MAX_PAGE: usize = 32 << 20;
/// Longest one of a frame, which comes in one answer.
pub const MAX_DOCUMENT: usize = 8 << 20;
/// Longest text about the extensions of a page.
pub const MAX_WORLD: usize = 3 << 20;
/// Longest PDF file.
pub const MAX_PAPER: usize = media::MAX_PAPER;
/// Widest page that is painted, in device pixels.
pub const MAX_WIDTH: u32 = 8192;
/// Highest page that is laid out, in device pixels.
pub const MAX_HEIGHT: u32 = 1 << 24;
/// The numbers of answers to [`Down::Pad`] begin here, after those of all rows.
pub const PADS: u64 = 1 << 33;
/// The number of answers to [`Down::Sharp`]. There is one at a time.
pub const SHARPS: u64 = 1 << 34;
/// Longest side of what that asks for, in device pixels.
pub const MAX_SHARP: u32 = 512;
/// Most device pixels per CSS px there: of the largest page, magnified as far as that goes.
const MAX_SHARPNESS: f32 = 200.0;
const MAX_URL: usize = 64 << 10;
const MAX_TEXT: usize = 4096;
const MAX_HEADERS: usize = 16;
const MAX_HEADER: usize = 16 << 10;
/// A document in more sandboxes is not shown.
const MAX_SANDBOXES: usize = 64;

const OPEN: u16 = FIRST_OWN + 32;
const DATA: u16 = FIRST_OWN + 33;
const ROW: u16 = FIRST_OWN + 34;
const RESIZE: u16 = FIRST_OWN + 35;
const PROBE: u16 = FIRST_OWN + 45;
const SHOWN: u16 = FIRST_OWN + 36;
const ACT: u16 = FIRST_OWN + 37;
const ANSWER: u16 = FIRST_OWN + 38;
const GOT: u16 = FIRST_OWN + 39;
const PIECE_OF: u16 = FIRST_OWN + 40;
const REFUSED: u16 = FIRST_OWN + 41;
const FIND_LINK: u16 = FIRST_OWN + 42;
const PAD: u16 = FIRST_OWN + 43;
// 48 to 55 in both directions belong to `favor`.
const DEED: u16 = FIRST_OWN + 48;
const BYTES: u16 = FIRST_OWN + 49;
const FAVOR: u16 = FIRST_OWN + 48;
const SAVED: u16 = FIRST_OWN + 49;
const LAID: u16 = FIRST_OWN + 32;
const DONE: u16 = FIRST_OWN + 33;
const TELL: u16 = FIRST_OWN + 34;
const ASK: u16 = FIRST_OWN + 35;
const WANT: u16 = FIRST_OWN + 36;
const LINK: u16 = FIRST_OWN + 37;
const ACCESS: u16 = FIRST_OWN + 44;
const META: u16 = FIRST_OWN + 56;
// Both ways the same.
const FAR: u16 = FIRST_OWN + 57;
const FAR_BULK: u16 = FIRST_OWN + 58;
// Of an answer that comes bit by bit.
const ENDED: u16 = FIRST_OWN + 59;
const FLOW: u16 = FIRST_OWN + 59;
const REST: u16 = FIRST_OWN + 60;
// See `store`.
const KEEP: u16 = FIRST_OWN + 61;
const QUERY: u16 = FIRST_OWN + 62;
const KEPT: u16 = FIRST_OWN + 61;
const NOTE: u16 = FIRST_OWN + 62;
const BYE: u16 = FIRST_OWN + 63;
// See `cast`, both ways.
const CAST: u16 = FIRST_OWN + 67;
// Of service workers, both ways.
const SERVE: u16 = FIRST_OWN + 68;
const WORK: u16 = FIRST_OWN + 69;
const ICON: u16 = FIRST_OWN + 70;
const ALL: u16 = FIRST_OWN + 71;
const SEND: u16 = FIRST_OWN + 72;
const PART: u16 = FIRST_OWN + 73;
const SHIFTS: u16 = FIRST_OWN + 75;
const SHARP: u16 = FIRST_OWN + 74;

// What the browser does for a page aside from showing it, both ways the same:
// 64 to 95, and from 96 the numbers of `media` as they are, then those of `gl`.
const SOCKET: u16 = FIRST_OWN + 64;
const DECODER: u16 = FIRST_OWN + 65;
const SPEAKER: u16 = FIRST_OWN + 66;
const STUDIO: u16 = FIRST_OWN + 76;
/// With an open file, from the browser only.
const STUDIO_SHEET: u16 = FIRST_OWN + 77;
const MEDIA: std::ops::RangeInclusive<u16> = FIRST_OWN + 96..=FIRST_OWN + 127;

fn text(from: &mut Reader<'_>, max: usize, what: &'static str) -> Result<String, Fault> {
    from.text(max, what).map(str::to_owned)
}

/// The window that a page is laid out for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// Width in CSS px.
    pub width: f32,
    /// Height in CSS px.
    pub height: f32,
    /// Device pixels per CSS px.
    pub scale: f32,
}

impl Window {
    pub(crate) fn write(self, to: &mut Writer) {
        to.f32(self.width);
        to.f32(self.height);
        to.f32(self.scale);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Window, Fault> {
        let w = Window { width: from.f32()?, height: from.f32()?, scale: from.f32()? };
        let side = 1.0..=32_768.0;
        // That of the display, and how much larger or smaller the user wants the page.
        let scale = 0.0625..=40.0;
        if side.contains(&w.width) && side.contains(&w.height) && scale.contains(&w.scale) {
            Ok(w)
        } else {
            Err(Fault::Value("window"))
        }
    }
}

/// A part of the page as it is painted at another scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sharp {
    /// It is of what does not scroll, and has its place in the window.
    pub fixed: bool,
    /// Device pixels per CSS px.
    pub scale: f32,
    /// Its corner in such pixels.
    pub at: (i32, i32),
    /// Its size, up to [`MAX_SHARP`].
    pub size: (u32, u32),
}

impl Sharp {
    fn write(&self, to: &mut Writer) {
        to.bool(self.fixed);
        to.f32(self.scale);
        to.i32(self.at.0);
        to.i32(self.at.1);
        to.u32(self.size.0);
        to.u32(self.size.1);
    }

    fn read(from: &mut Reader<'_>) -> Result<Sharp, Fault> {
        let s = Sharp { fixed: from.bool()?, scale: from.f32()?, at: (from.i32()?, from.i32()?), size: (from.u32()?, from.u32()?) };
        let sides = 1..=MAX_SHARP;
        let sound = (0.0625..=MAX_SHARPNESS).contains(&s.scale) && s.at.0 >= 0 && s.at.1 >= 0;
        if sound && sides.contains(&s.size.0) && sides.contains(&s.size.1) { Ok(s) } else { Err(Fault::Value("part to paint")) }
    }
}

/// How the user has come to a document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Came {
    /// Its `document.referrer`.
    pub referrer: String,
    pub status: u16,
    /// Milliseconds that its server took to answer.
    pub waited: u32,
    /// What follows `:~:` in the link, if that may lead to a passage of the text.
    pub passage: Option<String>,
}

/// A document to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    /// Its address after redirects. Of a page that script has made, that of its maker,
    /// whose origin it has.
    pub url: String,
    /// The `blob:` address of such a page.
    pub made: Option<String>,
    /// How it is parsed, as `lean_shell` numbers it.
    pub kind: u8,
    /// The encoding that the response named.
    pub charset: Option<String>,
    /// The headers of the response that restrict the page.
    pub headers: Vec<(String, String)>,
    /// The sandboxes of its tab: what each allows.
    pub sandbox: Vec<String>,
    /// The window.
    pub window: Window,
    /// The system is in dark mode.
    pub dark: bool,
    /// The user wants less motion.
    pub less_motion: bool,
    /// Whether the page may show notifications: 0 no, 1 the user has not been asked, 2 yes.
    pub notifications: u8,
    /// Pictures are loaded.
    pub images: bool,
    /// Milliseconds after which the page stops when nobody looks at it.
    pub freeze_after: u32,
    /// The blocker of the user may hide something in the page. If not, it does not ask.
    pub hides: bool,
    pub came: Came,
    /// What extensions have to do with it: whether it is a page of one, and the JSON for it.
    pub world: Option<(bool, String)>,
}

/// From the browser.
#[derive(Clone, Debug, PartialEq)]
pub enum Down {
    /// The first message after the greeting.
    Open(Open),
    /// The next bytes of the document, at most [`MAX_PAGE`] in all. The browser sends them as they
    /// come from the server, and has decided before that this is a page that may be shown.
    Data(Vec<u8>),
    /// That was all of it, or it has broken off for this reason.
    All(Option<String>),
    /// Paint this row of tiles; `about` is the row and one. If it is known what it looked
    /// like last (see [`crate::scene::look`]), that comes along.
    Row(u32, Option<u64>),
    /// Paint this one of [`Laid::pads`]; `about` is [`PADS`] and the index.
    Pad(u32),
    /// Paint this part of the page; `about` is [`SHARPS`].
    Sharp(Sharp),
    /// The window has another size.
    Resize(Window),
    /// The last [`Up::Laid`] is taken in.
    Shown,
    /// Ask the page thread (not its IPC reader) whether it can still run.
    Probe,
    /// Input; `about` is its number.
    Act(Act),
    /// The answer to [`Up::Ask`].
    Answer(Reply),
    /// The next bytes of the body of an [`Up::Want`] with a `length` are wanted: from where, and
    /// how many, [`MAX_PART`] at most. The page answers with [`Up::Part`]. `about` is the
    /// number of the `Want`.
    Send {
        from: u32,
        length: u32,
    },
    /// The head of what [`Up::Want`] asked for; `about` is its number.
    Got(Got),
    /// The next bytes of its body.
    Piece(Vec<u8>),
    /// It cannot be had, or a stream has broken off.
    Refused(String),
    /// That was all of a stream.
    Done,
    /// What the user has done about a [`Favor`]; `about` is its number.
    Deed(Deed),
    /// The answer to [`Favor::Read`], `None` if the file cannot be read, and to
    /// [`Favor::Family`], the name in UTF-8.
    Bytes(Option<Vec<u8>>),
    /// Where is the first link whose text or address contains this? For scripts of
    /// tests; `about` is its number, as with [`Down::Act`].
    FindLink(String),

    /// Of a WebSocket; `about` is its number.
    Socket(SocketNews),
    /// Of a decoder, see [`crate::devices`].
    Decoder(DecoderNews),
    /// From a decoder.
    Decoded(media::News),
    /// Of a loudspeaker.
    Speaker(SpeakerNews),
    /// Of cameras, microphones and calls; `about` is the studio.
    Studio(StudioNews),
    /// Of a WebGL context; `about` has its number.
    Gl(gl::News),

    /// Of a frame of another site; `about` is its number.
    Far(Word),
    /// Nobody looks at the page, see [`crate::rest`].
    Rest(rest::Order),

    /// Of what documents keep, see [`crate::store`].
    Kept(Kept),
    /// The same, urgent.
    Note(Note),
    /// For a `BroadcastChannel`, whose number is in `about`, see [`crate::cast`].
    Cast(Heard),
    /// For the document whose number is in `about`, from its service workers, see
    /// [`crate::serve`].
    Serve(Piece),
    /// For the service worker that runs in this process. The first one makes it the
    /// process of a worker.
    Work(Piece),
    /// The page is over, for whatever reason. Its scripts hear of it (`pagehide`), what it
    /// has still to say comes, and then the process ends. The browser does not wait long.
    Bye,
}

impl Message for Down {
    fn kind(&self) -> u16 {
        match self {
            Down::Open(_) => OPEN,
            Down::Data(_) => DATA,
            Down::All(_) => ALL,
            Down::Send { .. } => SEND,
            Down::Row(..) => ROW,
            Down::Pad(_) => PAD,
            Down::Sharp(_) => SHARP,
            Down::Resize(_) => RESIZE,
            Down::Shown => SHOWN,
            Down::Probe => PROBE,
            Down::Act(_) => ACT,
            Down::Answer(_) => ANSWER,
            Down::Got(_) => GOT,
            Down::Piece(_) => PIECE_OF,
            Down::Refused(_) => REFUSED,
            Down::Done => ENDED,
            Down::Deed(_) => DEED,
            Down::Bytes(_) => BYTES,
            Down::FindLink(_) => FIND_LINK,
            Down::Socket(_) => SOCKET,
            Down::Decoder(_) => DECODER,
            Down::Decoded(news) => news.kind(),
            Down::Gl(news) => news.kind(),
            Down::Speaker(_) => SPEAKER,
            Down::Studio(news) => if news.has_file() { STUDIO_SHEET } else { STUDIO },
            Down::Far(word) => if word.is_bulk() { FAR_BULK } else { FAR },
            Down::Rest(_) => REST,
            Down::Kept(_) => KEPT,
            Down::Note(_) => NOTE,
            Down::Cast(_) => CAST,
            Down::Serve(_) => SERVE,
            Down::Work(_) => WORK,
            Down::Bye => BYE,
        }
    }

    fn is_secret(&self) -> bool {
        matches!(self, Down::Act(Act::FillAddress(..) | Act::Fill { .. } | Act::FillNew { .. }))
    }

    fn write(&self, to: &mut Writer) {
        match self {
            Down::Open(o) => {
                to.text(&o.url);
                to.option(o.made.as_deref(), Writer::text);
                to.u8(o.kind);
                to.option(o.charset.as_deref(), Writer::text);
                to.list(&o.headers, |to, (name, value)| {
                    to.text(name);
                    to.text(value);
                });
                to.list(&o.sandbox, |to, words| to.text(words));
                o.window.write(to);
                to.bool(o.dark);
                to.bool(o.less_motion);
                to.u8(o.notifications);
                to.bool(o.images);
                to.u32(o.freeze_after);
                to.bool(o.hides);
                let short = |text: &&str| text.len() <= MAX_TEXT;
                to.text(Some(o.came.referrer.as_str()).filter(short).unwrap_or_default());
                to.u16(o.came.status);
                to.u32(o.came.waited);
                to.option(o.came.passage.as_deref().filter(short), Writer::text);
                to.option(o.world.as_ref().filter(|(_, text)| text.len() <= MAX_WORLD), |to, (own, text)| {
                    to.bool(*own);
                    to.text(text);
                });
            }
            Down::Data(bytes) => to.bytes(bytes),
            Down::Send { from, length } => {
                to.u32(*from);
                to.u32(*length);
            }
            Down::All(why) => to.option(why.as_deref(), |to, why| to.text(&why[..why.floor_char_boundary(MAX_REASON)])),
            Down::Row(at, look) => {
                to.u32(*at);
                to.option(*look, Writer::u64);
            }
            Down::Pad(at) => to.u32(*at),
            Down::Sharp(part) => part.write(to),
            Down::Resize(window) => window.write(to),
            Down::Shown | Down::Probe | Down::Done | Down::Bye => {}
            Down::Act(act) => act.write(to),
            Down::Answer(reply) => reply.write(to),
            Down::Got(got) => got.write(to),
            Down::Piece(bytes) => to.bytes(bytes),
            Down::Refused(why) => to.text(&why[..why.floor_char_boundary(MAX_REASON)]),
            Down::Deed(deed) => deed.write(to),
            Down::Bytes(bytes) => to.option(bytes.as_deref(), Writer::bytes),
            Down::FindLink(what) => to.text(&what[..what.floor_char_boundary(MAX_TEXT)]),
            Down::Socket(news) => news.write(to),
            Down::Decoder(news) => news.write(to),
            Down::Decoded(news) => news.write(to),
            Down::Gl(news) => news.write(to),
            Down::Speaker(news) => news.write(to),
            Down::Studio(news) => news.write(to),
            Down::Far(word) => word.write(to),
            Down::Rest(order) => order.write(to),
            Down::Kept(kept) => kept.write(to),
            Down::Note(note) => note.write(to),
            Down::Cast(heard) => heard.write(to),
            Down::Serve(piece) | Down::Work(piece) => piece.write(to),
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        match kind {
            OPEN => Some(Rule::urgent(2 * MAX_URL + MAX_HEADERS * 2 * (MAX_HEADER + 4) + MAX_SANDBOXES * (MAX_TEXT + 4) + 2 * MAX_TEXT + MAX_WORLD + 262)),
            // In one lane, so that the end comes last.
            DATA => Some(Rule::bulk(MAX_DATA + 4)),
            ALL => Some(Rule::bulk(MAX_REASON + 5)),
            SEND => Some(Rule::bulk(8)),
            ROW => Some(Rule::urgent(13)),
            PAD => Some(Rule::urgent(4)),
            SHARP => Some(Rule::urgent(21)),
            RESIZE => Some(Rule::urgent(12)),
            SHOWN | PROBE => Some(Rule::urgent(0)),
            ACT => Some(Rule::urgent(Act::MAX)),
            ANSWER => Some(Rule::urgent(Reply::MAX)),
            // All in one lane, so that they stay in order.
            GOT => Some(Rule::bulk(MAX_GOT)),
            PIECE_OF => Some(Rule::bulk(MAX_PIECE + 4)),
            REFUSED => Some(Rule::bulk(MAX_REASON + 4)),
            ENDED => Some(Rule::bulk(0)),
            DEED => Some(Rule::urgent(Deed::MAX)),
            BYTES => Some(Rule::bulk(MAX_READ + 5)),
            FIND_LINK => Some(Rule::urgent(MAX_TEXT + 4)),
            SOCKET => Some(Rule::bulk(SocketNews::MAX)),
            DECODER => Some(Rule::bulk(DecoderNews::MAX)),
            SPEAKER => Some(Rule::bulk(SpeakerNews::MAX)),
            STUDIO => Some(Rule::bulk(StudioNews::MAX)),
            STUDIO_SHEET => Some(Rule { handles: 1, ..Rule::bulk(8) }),
            FAR => Some(Word::URGENT),
            FAR_BULK => Some(Word::BULK),
            REST => Some(Rule::urgent(rest::MAX)),
            KEPT => Some(Rule::bulk(Kept::MAX)),
            NOTE => Some(Rule::urgent(Note::MAX)),
            BYE => Some(Rule::urgent(0)),
            CAST => Some(Rule::bulk(Heard::MAX)),
            SERVE | WORK => Some(Rule::bulk(Piece::MAX)),
            _ if MEDIA.contains(&kind) => media::News::rule(kind),
            _ if gl::KINDS.contains(&kind) => gl::News::rule(kind),
            _ => None,
        }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        match kind {
            OPEN => Ok(Down::Open(Open {
                url: text(from, MAX_URL, "address")?,
                made: from.option(|from| text(from, MAX_URL, "address"))?,
                kind: from.u8()?,
                charset: from.option(|from| text(from, MAX_TEXT, "charset"))?,
                headers: from.list(MAX_HEADERS, "headers", |from| {
                    Ok((text(from, MAX_HEADER, "header")?, text(from, MAX_HEADER, "header")?))
                })?,
                sandbox: from.list(MAX_SANDBOXES, "sandboxes", |from| text(from, MAX_TEXT, "sandbox"))?,
                window: Window::read(from)?,
                dark: from.bool()?,
                less_motion: from.bool()?,
                notifications: Some(from.u8()?).filter(|n| *n <= 2).ok_or(Fault::Value("notifications"))?,
                images: from.bool()?,
                freeze_after: from.u32()?,
                hides: from.bool()?,
                came: Came {
                    referrer: text(from, MAX_TEXT, "referrer")?,
                    status: from.u16()?,
                    waited: from.u32()?,
                    passage: from.option(|from| text(from, MAX_TEXT, "passage"))?,
                },
                world: from.option(|from| Ok((from.bool()?, text(from, MAX_WORLD, "extensions")?)))?,
            })),
            DATA => from.bytes(MAX_DATA, "document").map(|b| Down::Data(b.to_vec())),
            SEND => Ok(Down::Send { from: from.u32()?, length: from.u32()? }),
            ALL => from.option(|from| text(from, MAX_REASON, "reason")).map(Down::All),
            ROW => Ok(Down::Row(from.u32()?, from.option(|from| from.u64())?)),
            PAD => from.u32().map(Down::Pad),
            SHARP => Sharp::read(from).map(Down::Sharp),
            RESIZE => Window::read(from).map(Down::Resize),
            SHOWN => Ok(Down::Shown),
            PROBE => Ok(Down::Probe),
            ACT => Act::read(from).map(Down::Act),
            ANSWER => Reply::read(from).map(Down::Answer),
            GOT => Got::read(from).map(Down::Got),
            PIECE_OF => from.bytes(MAX_PIECE, "body").map(|b| Down::Piece(b.to_vec())),
            REFUSED => text(from, MAX_REASON, "reason").map(Down::Refused),
            ENDED => Ok(Down::Done),
            DEED => Deed::read(from).map(Down::Deed),
            BYTES => from.option(|from| from.bytes(MAX_READ, "file").map(<[u8]>::to_vec)).map(Down::Bytes),
            FIND_LINK => text(from, MAX_TEXT, "link").map(Down::FindLink),
            SOCKET => SocketNews::read(from).map(Down::Socket),
            DECODER => DecoderNews::read(from).map(Down::Decoder),
            SPEAKER => SpeakerNews::read(from).map(Down::Speaker),
            STUDIO => StudioNews::read(from).map(Down::Studio),
            STUDIO_SHEET => StudioNews::read_sheet(from).map(Down::Studio),
            FAR => Word::read(from).map(Down::Far),
            FAR_BULK => Word::read_bulk(from).map(Down::Far),
            REST => rest::Order::read(from).map(Down::Rest),
            KEPT => Kept::read(from).map(Down::Kept),
            NOTE => Note::read(from).map(Down::Note),
            BYE => Ok(Down::Bye),
            CAST => Heard::read(from).map(Down::Cast),
            SERVE => Piece::read(from).map(Down::Serve),
            WORK => Piece::read(from).map(Down::Work),
            _ if MEDIA.contains(&kind) => media::News::read(kind, from).map(Down::Decoded),
            _ if gl::KINDS.contains(&kind) => gl::News::read(kind, from).map(Down::Gl),
            _ => Err(Fault::Kind(kind)),
        }
    }
}

/// How the page has turned out.
#[derive(Clone, Debug, PartialEq)]
pub struct Laid {
    /// Size of the page in device pixels.
    pub content: (u32, u32),
    /// The colour behind it, as `0xRRGGBB`.
    pub background: u32,
    /// CSS for the viewport scrollbars.
    pub bars: crate::favor::BarStyle,
    /// Its title.
    pub title: String,
    /// Where the fragment of its address leads, down from the top in CSS px. The browser
    /// looks at the one of the first layout.
    pub anchor: Option<f32>,
    /// The window that it was laid out for.
    pub window: Window,
    /// What does not scroll with the page, from below to above.
    pub pads: Vec<Pad>,
}

/// From the page process.
#[derive(Clone, Debug, PartialEq)]
pub enum Up {
    /// Answer to [`Down::Probe`].
    Alive,
    /// The document, or the same at another size, is laid out.
    Laid(Laid),
    /// Parts of the last layout that the page moves by itself are elsewhere now.
    Shifts(Vec<pad::Shift>),
    /// A picture of a row: [`News::Head`], [`News::Piece`], [`News::Nothing`] or
    /// [`News::Same`].
    Picture(News),
    /// The message with the number in `about` is handled, and what came of it
    /// was sent before. `quiet`: nothing more will happen for a while.
    Done {
        /// Nothing is under way.
        quiet: bool,
    },
    /// What the page wants or says; `about` is the number of the last command.
    Tell(Tell),
    /// A script waits for the answer to a dialog.
    Ask(Question),
    /// Something to load; `about` is a number of the page process.
    Want(Want),
    /// Of a stream; `about` is the number of its `Want`.
    Flow(Flow),
    /// What [`Down::Send`] asks for, as many bytes as that says.
    Part(Vec<u8>),
    /// A policy of the document with this number, see [`crate::frame_want`]. It is
    /// urgent, so it is there before what that wants after it.
    Meta(u32, Meta),
    /// Something that the user or the browser has to do; `about` is the number
    /// of the last command, for [`Favor::Read`] and [`Favor::Family`] one of the page process.
    Favor(Favor),
    /// A file to be saved.
    Saved(Saved),
    /// The answer to [`Down::FindLink`], on the page in CSS px.
    Link(Option<Area>),
    /// The accessibility tree, after [`Act::Access`]. In the slow lane.
    Access(Tree),

    /// Of a WebSocket; `about` is a number of the page process.
    Socket(SocketAct),
    /// Of a decoder, see [`crate::devices`].
    Decoder(DecoderAct),
    /// To a decoder.
    Decode(media::Order),
    /// Of a loudspeaker; `about` is a number of the page process.
    Speaker(SpeakerAct),
    /// Of cameras, microphones and calls; `about` is a number of the page process.
    Studio(StudioAct),
    /// Of a WebGL context, see [`crate::gl`]; `about` has a number of the page process.
    Gl(gl::Order),

    /// Of a frame of another site; `about` is its number.
    Far(Word),
    /// The page has stopped, or could go; see [`crate::rest`].
    Rest(rest::Reply),

    /// Of what documents keep, see [`crate::store`]; `about` is a number of the page
    /// process if there is an answer.
    Keep(Keep),
    /// To a database.
    Query(Query),
    /// Of the `BroadcastChannel`s of documents, see [`crate::cast`].
    Cast(Cast),
    /// Of the service workers of a document, see [`crate::serve`]; `about` is a number of
    /// the page process if there is an answer.
    Serve(Serve),
    /// From the service worker that runs in this process.
    Work(Piece),
    /// The picture for the tab from now on, `None` for none.
    Icon(Option<Icon>),
}

impl Message for Up {
    fn kind(&self) -> u16 {
        match self {
            Up::Laid(_) => LAID,
            Up::Shifts(_) => SHIFTS,
            Up::Picture(news) => news.kind(),
            Up::Done { .. } => DONE,
            Up::Alive => PROBE,
            Up::Tell(_) => TELL,
            Up::Ask(_) => ASK,
            Up::Want(_) => WANT,
            Up::Flow(_) => FLOW,
            Up::Part(_) => PART,
            Up::Meta(..) => META,
            Up::Favor(_) => FAVOR,
            Up::Saved(_) => SAVED,
            Up::Link(_) => LINK,
            Up::Access(_) => ACCESS,
            Up::Socket(_) => SOCKET,
            Up::Decoder(_) => DECODER,
            Up::Decode(order) => order.kind(),
            Up::Gl(order) => order.kind(),
            Up::Speaker(_) => SPEAKER,
            Up::Studio(_) => STUDIO,
            Up::Far(word) => if word.is_bulk() { FAR_BULK } else { FAR },
            Up::Rest(_) => REST,
            Up::Keep(_) => KEEP,
            Up::Query(_) => QUERY,
            Up::Cast(_) => CAST,
            Up::Serve(_) => SERVE,
            Up::Work(_) => WORK,
            Up::Icon(_) => ICON,
        }
    }

    fn is_secret(&self) -> bool {
        matches!(self, Up::Tell(Tell::Address(_) | Tell::Login { .. }))
    }

    fn write(&self, to: &mut Writer) {
        match self {
            Up::Laid(l) => {
                to.u32(l.content.0);
                to.u32(l.content.1);
                to.u32(l.background);
                l.bars.write(to);
                to.text(&l.title[..l.title.floor_char_boundary(MAX_TEXT)]);
                to.option(l.anchor, Writer::f32);
                l.window.write(to);
                pad::write(&l.pads, to);
            }
            Up::Shifts(all) => pad::write_shifts(all, to),
            Up::Done { quiet } => to.bool(*quiet),
            Up::Alive => {}
            Up::Tell(tell) => tell.write(to),
            Up::Ask(question) => question.write(to),
            Up::Want(want) => want.write(to),
            Up::Flow(flow) => flow.write(to),
            Up::Part(bytes) => to.bytes(bytes),
            Up::Meta(document, meta) => {
                to.u32(*document);
                meta.write(to);
            }
            Up::Favor(favor) => favor.write(to),
            Up::Saved(saved) => saved.write(to),
            Up::Link(area) => to.option(area.as_ref(), area_out),
            Up::Access(tree) => tree.write(to),
            Up::Socket(act) => act.write(to),
            Up::Decoder(act) => act.write(to),
            Up::Decode(order) => order.write(to),
            Up::Gl(order) => order.write(to),
            Up::Speaker(act) => act.write(to),
            Up::Studio(act) => act.write(to),
            Up::Far(word) => word.write(to),
            Up::Rest(reply) => reply.write(to),
            Up::Keep(keep) => keep.write(to),
            Up::Query(query) => query.write(to),
            Up::Cast(cast) => cast.write(to),
            Up::Serve(serve) => serve.write(to),
            Up::Work(piece) => piece.write(to),
            Up::Icon(icon) => to.option(icon.as_ref(), |to, icon| icon.write(to)),
            Up::Picture(news) => news.write(to),
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        match kind {
            LAID => Some(Rule::urgent(MAX_TEXT + 40 + pad::MAX)),
            // In one lane with the layout.
            SHIFTS => Some(Rule::urgent(pad::MAX_SHIFTS)),
            DONE => Some(Rule::urgent(1)),
            PROBE => Some(Rule::urgent(0)),
            TELL => Some(Rule::urgent(Tell::MAX)),
            ASK => Some(Rule::urgent(Question::MAX)),
            WANT => Some(Rule::bulk(MAX_WANT)),
            FLOW => Some(Rule::bulk(Flow::MAX)),
            PART => Some(Rule::bulk(MAX_PART + 4)),
            META => Some(Rule::urgent(MAX_META + 16)),
            FAVOR => Some(Rule::urgent(Favor::MAX)),
            // In the slow lane, all of it, so that it stays in order.
            SAVED => Some(Rule::bulk(Saved::MAX)),
            LINK => Some(Rule::urgent(17)),
            ACCESS => Some(Rule::bulk(Tree::MAX)),
            SOCKET => Some(Rule::bulk(SocketAct::MAX)),
            DECODER => Some(Rule::bulk(DecoderAct::MAX)),
            SPEAKER => Some(Rule::bulk(SpeakerAct::MAX)),
            STUDIO => Some(Rule::bulk(StudioAct::MAX)),
            FAR => Some(Word::URGENT),
            FAR_BULK => Some(Word::BULK),
            REST => Some(Rule::urgent(rest::MAX)),
            // In one lane with `Tell`: a page may write something and go.
            KEEP => Some(Rule::urgent(Keep::MAX)),
            QUERY => Some(Rule::bulk(Query::MAX)),
            CAST => Some(Rule::bulk(Cast::MAX)),
            SERVE => Some(Rule::bulk(Serve::MAX)),
            WORK => Some(Rule::bulk(Piece::MAX)),
            ICON => Some(Rule::bulk(icon::BYTES + 5)),
            _ if MEDIA.contains(&kind) => media::Order::rule(kind),
            _ if gl::KINDS.contains(&kind) => gl::Order::rule(kind),
            // Not a change: there are no looks here.
            65..=68 => News::rule(kind),
            _ => None,
        }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        match kind {
            LAID => {
                let content = (from.u32()?, from.u32()?);
                if !(1..=MAX_WIDTH).contains(&content.0) || !(1..=MAX_HEIGHT).contains(&content.1) {
                    return Err(Fault::Value("size of the page"));
                }
                let background = from.u32()?;
                let bars = crate::favor::BarStyle::read(from)?;
                let title = from.text(MAX_TEXT, "title")?.to_owned();
                // Nobody is scrolled beyond the page, whatever this is.
                let anchor = from.option(|from| from.f32())?.map(|y| y.max(0.0));
                let window = Window::read(from)?;
                Ok(Up::Laid(Laid { content, background, bars, title, anchor, window, pads: pad::read(from, window)? }))
            }
            SHIFTS => pad::read_shifts(from).map(Up::Shifts),
            DONE => from.bool().map(|quiet| Up::Done { quiet }),
            PROBE => Ok(Up::Alive),
            TELL => Tell::read(from).map(Up::Tell),
            ASK => Question::read(from).map(Up::Ask),
            WANT => Want::read(from).map(Up::Want),
            FLOW => Flow::read(from).map(Up::Flow),
            PART => from.bytes(MAX_PART, "part of a body").map(|bytes| Up::Part(bytes.to_vec())),
            META => Ok(Up::Meta(from.u32()?, Meta::read(from)?)),
            FAVOR => Favor::read(from).map(Up::Favor),
            SAVED => Saved::read(from).map(Up::Saved),
            LINK => from.option(area_in).map(Up::Link),
            ACCESS => Tree::read(from).map(Up::Access),
            SOCKET => SocketAct::read(from).map(Up::Socket),
            DECODER => DecoderAct::read(from).map(Up::Decoder),
            SPEAKER => SpeakerAct::read(from).map(Up::Speaker),
            STUDIO => StudioAct::read(from).map(Up::Studio),
            FAR => Word::read(from).map(Up::Far),
            FAR_BULK => Word::read_bulk(from).map(Up::Far),
            REST => rest::Reply::read(from).map(Up::Rest),
            KEEP => Keep::read(from).map(Up::Keep),
            QUERY => Query::read(from).map(Up::Query),
            CAST => Cast::read(from).map(Up::Cast),
            SERVE => Serve::read(from).map(Up::Serve),
            WORK => Piece::read(from).map(Up::Work),
            ICON => from.option(Icon::read).map(Up::Icon),
            _ if MEDIA.contains(&kind) => media::Order::read(kind, from).map(Up::Decode),
            _ if gl::KINDS.contains(&kind) => gl::Order::read(kind, from).map(Up::Gl),
            65..=68 => News::read(kind, from).map(Up::Picture),
            _ => Err(Fault::Kind(kind)),
        }
    }
}
