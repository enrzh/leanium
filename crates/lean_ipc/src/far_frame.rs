//! Frames of another site than the page around them. Such a frame has a page
//! process of its own; in the one of the page around it a stand-in takes its
//! place. Both speak only to the browser, which looks at each [`Word`] and passes
//! on what the other end may have, with what the browser itself knows in it.
//!
//! The number that a message is about is that of the frame: for the page around
//! it the one that it was told ([`FAR`](crate::frame_want::FAR)), for the frame's
//! process another one, which it gets with [`Word::Open`]. A process that names a
//! frame that is not its own is not heard.
//!
//! A far frame can have far frames itself: then its process has the stand-in, and
//! says of that what a page would. All documents of a tab have numbers of their
//! own there: those of the page and its frames are small, and what is in a far
//! frame has numbers from its [`block`].
//!
//! ```text
//! page around it              browser                process of the frame
//!   Claim, Size, Shown ... ---->
//!                                 Open, Bytes ... All --------->
//!                                 Size, Shown, Focus ... ------>
//!   Act (for that frame) ------>  Act, from its own list ------>
//!   Kept, or               <------------------------------- Kept, Out
//!             <---- Wheel        <-------------------------- Unused
//!             <---- Status, Out   <------------- Status, Out, Tell
//!   Letter <------------------ writes the origin -----------> Letter
//!                                 <-------------- Picture, Pixels ...
//!                                 Taken ----------------------->
//!             <---- Screen::Ask    <----------------- Screen::Ask
//!   Screen::Ask ------------->    asks the window
//!             <---- Granted       Granted --------------------->
//! ```
//!
//! # Input and its numbers
//!
//! The browser numbers what the user does ([`Down::Act`](crate::still::Down::Act), and
//! `Act` here). A process that has a press or the Tab key says under the same number
//! what became of it, once: that it was for a frame in another process (`Act`, or
//! `Focus` with Tab, or `Take` by script), that the keyboard leaves the frame (`Out`), or none of these
//! (`Kept`). Until then nobody is given the keys that come next. The number is 0 for
//! what is about no such input.

use crate::act::{Act, Tell, MAX_PASTE};
use crate::favor::{Favor, List};
use crate::frame::Rule;
use crate::frame_want::{Lent, MAX_SANDBOX, MAX_SANDBOXES};
use crate::paper::Sheets;
use crate::still::Window;
use crate::turn::{around, both, led, Turn};
use crate::want::{Got, MAX_GOT, MAX_HEAD, MAX_HEADER, MAX_HEADERS, MAX_REASON, MAX_SMALL, MAX_URL};
use crate::wire::{Fault, Reader, Writer};

/// Longest piece of a document or a picture.
pub const MAX_CHUNK: usize = 64 << 10;
/// Longest text of a letter. A longer one is lost.
pub const MAX_LETTER: usize = 2 << 20;
/// Most pixels of the picture of a frame.
pub const MAX_PIXELS: u32 = 16 << 20;
/// Most far frames of a page.
pub const MAX_FRAMES: usize = 32;
/// Most documents that a frame hears of.
pub const MAX_SPOTS: usize = 256;
/// What the browser tells a process with frames about all of them, by [`Word::Around`]:
/// which documents there are. No frame has this number.
pub const EVERY_FRAME: u32 = 0;
const MAX_NAME: usize = 1024;
const MAX_ORIGIN: usize = 4096;

/// The numbers of documents in far frames begin here,
const BLOCKS: u32 = 1 << 30;
/// and each far frame has so many of them.
const BLOCK: u32 = 1 << 14;

/// The numbers for the frames in the far frame `room`, see [`Word::Open`]. `None`
/// when they are used up.
pub fn block(room: u32) -> Option<std::ops::Range<u32>> {
    let start = room.checked_mul(BLOCK)?.checked_add(BLOCKS)?;
    Some(start..start.checked_add(BLOCK)?)
}

/// A document near a frame, as script may know it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Near {
    /// Its number on the page.
    pub id: u32,
    /// The document that it is in, which comes before it. `None` for the page.
    pub around: Option<u32>,
    /// `window.name`.
    pub name: String,
    /// `None` without a document; else its origin, if others can have it too.
    pub origin: Option<Option<String>>,
}

/// Where a far frame is: `[x, y, width, height]` in CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    /// Its number.
    pub frame: u32,
    /// What its document fills: where its top left corner is, and its own size.
    pub area: [f32; 4],
    /// How it is scaled and turned around that corner.
    pub turn: Option<Turn>,
    /// Outside of this it is not seen: the frames around it end there that the same
    /// process shows.
    pub clip: [f32; 4],
    /// Both are in the window: the page does not scroll it.
    pub fixed: bool,
}

impl Place {
    /// One that nothing cuts off.
    pub fn new(frame: u32, area: [f32; 4]) -> Place {
        Place::turned(frame, area, None)
    }

    /// The same for one that is scaled or turned around its top left corner.
    pub fn turned(frame: u32, area: [f32; 4], turn: Option<Turn>) -> Place {
        Place { frame, area, turn, clip: around(turn, area), fixed: false }
    }

    /// The same as seen from around the frame that it is in, which is at `outer`.
    #[must_use]
    pub fn within(self, outer: &Place) -> Place {
        let moved = |[x, y, width, height]: [f32; 4]| {
            let (x, y) = led(outer.turn, (x, y));
            [x + outer.area[0], y + outer.area[1], width, height]
        };
        Place { area: moved(self.area), turn: both(outer.turn, self.turn), clip: overlap(around(outer.turn, moved(self.clip)), outer.clip), ..self }
    }
}

/// What two areas have in common, without a width or a height if that is nothing.
pub fn overlap(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let along = |i: usize| {
        let (from, to) = (a[i].max(b[i]), (a[i] + a[i + 2]).min(b[i] + b[i + 2]));
        (from, (to - from).max(0.0))
    };
    let ((left, width), (top, height)) = (along(0), along(1));
    [left, top, width, height]
}

/// A document for a frame, and where that is.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    /// The number of the document in this process.
    pub document: u32,
    /// Its address after redirects.
    pub url: String,
    /// How it is parsed, as `lean_shell` numbers it.
    pub kind: u8,
    /// The encoding that the response named.
    pub charset: Option<String>,
    /// The headers that restrict it.
    pub headers: Vec<(String, String)>,
    /// The sandboxes around it: what each allows.
    pub sandbox: Vec<String>,
    /// What the frame lets whom do. The browser asks for itself.
    pub lent: Lent,
    /// Its `document.referrer`.
    pub referrer: String,
    /// The number of the frame on the page.
    pub me: u32,
    /// How many documents are around it.
    pub depth: u8,
    /// All of those came over a safe connection, so it may have service workers if it did.
    pub safe: bool,
    /// All documents of the page. The browser sends none here: they are those that it has
    /// told of [`EVERY_FRAME`] last.
    pub around: Vec<Near>,
    /// The size of the frame.
    pub window: Window,
    /// The system is in dark mode.
    pub dark: bool,
    /// The user wants less motion.
    pub less_motion: bool,
    /// Pictures are loaded.
    pub images: bool,
    /// See [`crate::still::Open::hides`].
    pub hides: bool,
}

/// How a frame is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    /// The number of the document that is there, see [`crate::frame_want`].
    pub document: u32,
    /// Documents that were loaded so far.
    pub loads: u32,
    /// What it was to show came to nothing.
    pub settled: bool,
    /// Something may still change soon.
    pub busy: bool,
    /// The frame stopped without losing edits, media or pending work.
    pub frozen: bool,
    /// A text field has the focus.
    pub editing: bool,
    /// The wheel may be for something in it.
    pub wheel: bool,
    /// How far it is scrolled, and how far it can be.
    pub scroll: (f32, f32),
    /// See `scroll`.
    pub most: (f32, f32),
}

/// A message from the script of one document to another one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Letter {
    /// The numbers of both on the page.
    pub from: u32,
    /// See `from`.
    pub to: u32,
    /// To the browser: the number of the document that writes, see
    /// [`crate::frame_want`].
    pub by: u32,
    /// From the browser: the origin of that document.
    pub origin: String,
    /// The origin that it is for, or `*`.
    pub target: String,
    /// The port that it goes to instead of the window.
    pub port: Option<String>,
    /// What it says.
    pub text: String,
}

/// What a document wants that fills the screen, and what comes of it. The numbers tell the
/// questions apart. About no frame, it is between the browser and the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// It wants to; and the number of the document, see [`crate::frame_want`]. To what is
    /// around a frame: the document in that wants to, so the frame would have to.
    Ask(u64, u32),
    /// It does now.
    Granted(u64),
    /// It does not.
    Refused(u64),
    /// It does not any more.
    Left,
}

/// Something about a frame of another site.
#[derive(Clone, Debug, PartialEq)]
pub enum Word {
    // From the page around it, and from there to the frame.
    /// The size of the frame.
    Size(Window),
    /// It is close to what the user sees.
    Shown(bool),
    /// The tab is in front.
    Visible(bool),
    /// The window is covered.
    Covered(bool),
    /// The system is in dark mode.
    Dark(bool),
    /// The embedding element uses the dark colour scheme.
    EmbedderDark(bool),
    /// The user wants less motion.
    Motion(bool),
    /// Rest until it is seen again.
    Freeze,
    /// The keyboard comes with the Tab key of this number, and whether backwards.
    Focus(u64, bool),
    /// Script around the frame gives it the keyboard, maybe as what came of the press or key
    /// of this number.
    Take(u64),
    /// The keyboard leaves.
    Blur,
    /// Input, and its number. From the page around: what the browser has sent it under
    /// that was for this frame. From the frame: it had no use for that.
    Act(u64, Act),
    /// To what is around a frame: that has no use for the wheel of this number, which may
    /// scroll what is around it. The distance, and whether the wheel has notches.
    Wheel(u64, (f32, f32), bool),
    /// The documents that the browser is told of, or tells of, are others now. From a
    /// page: its own. From a frame: those in it. To a frame: all. To what is around
    /// a frame: those in that.
    Around(Vec<Near>),
    /// Go so many entries back or on in the history of the frame. From the frame: more
    /// than its process knows. To what is around it: more than the browser knows.
    Travel(i32),
    /// Nobody needs the frame any more.
    Close,
    /// About filling the screen.
    Screen(Screen),

    // From the page, or the process of a frame, to the browser.
    /// The press or the Tab key of this number was for no other process. Whether the
    /// keyboard stays in the far frame in it that has it.
    Kept(u64, bool),
    /// Nothing there scrolls with the wheel of this number.
    Unused(u64),

    // From the page around it, to the browser.
    /// There is a stand-in, with this number on the page.
    Claim(u32),
    /// Where all far frames are, on the page, and about no frame; or, about a far
    /// frame, where those in it are, from its top left corner. Those in frames that the
    /// process shows itself are among them. It goes before the layout that it belongs to.
    Places(Vec<Place>),

    // From the browser to the frame.
    /// The first word about a frame. Its document follows as it comes from the server, in
    /// [`Word::Bytes`] up to [`Word::All`].
    Open(Box<Opened>),
    /// An entry of the list was chosen, or none.
    Choose(Option<u32>),
    /// The last picture is taken in.
    Taken,
    /// Its pictures have so many pixels for one of the screen, along each side: it is scaled
    /// on the page.
    /// If turned or scaled it also paints the controls into the picture.
    Detail(f32, bool),
    /// The page is printed, for the time with this number: one picture more, with so many
    /// pixels for a CSS pixel.
    Paper(u32, f32),
    /// It gives back what it can make again; with `true` also what costs time.
    Relieve(bool),

    // From the browser to the page, about no frame, see [`crate::paper`].
    /// The next strip of a sheet. With none the sheets are not needed any more.
    Sheet(Option<(u32, u32)>),

    // From the frame, some of it also to the page around it.
    /// How it is.
    State(State),
    /// The keyboard leaves it with the Tab key of this number, and whether backwards.
    Out(u64, bool),
    /// What it wants of the browser: only a few of these count.
    Tell(Tell),
    /// The list of a `<select>`, in the coordinates of the frame.
    List(Option<List>),
    /// Its next picture has this size; the pixels follow, premultiplied.
    Picture(u32, u32),

    // From the browser to the page around it.
    /// It has a document of this origin now.
    Origin(Option<String>),
    /// It has a document of the site of the page now, which follows as after [`Word::Open`].
    /// The flag says whether to replace the current history entry.
    Home(Box<Got>, bool),

    // All that can wait.
    /// The page, about no frame: it is laid out for paper.
    Sheets(Box<Sheets>),
    /// The picture for the printing with this number has this size; the pixels follow.
    Printed(u32, u32, u32),
    /// Of a document.
    Bytes(Vec<u8>),
    /// That was all of a document, or it has broken off for this reason.
    All(Option<String>),
    /// Of a picture.
    Pixels(Vec<u8>),
    /// Script has written.
    Letter(Box<Letter>),
}

fn text(from: &mut Reader<'_>, max: usize) -> Result<String, Fault> {
    from.text(max, "text").map(str::to_owned)
}

fn read_size(from: &mut Reader<'_>) -> Result<(u32, u32), Fault> {
    let (width, height) = (from.u32()?, from.u32()?);
    let is_one = (1..=u64::from(MAX_PIXELS)).contains(&(u64::from(width) * u64::from(height)));
    if is_one { Ok((width, height)) } else { Err(Fault::Value("size of a frame")) }
}

fn cut(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

fn four(from: &mut Reader<'_>) -> Result<[f32; 4], Fault> {
    Ok([from.f32()?, from.f32()?, from.f32()?, from.f32()?])
}

pub(crate) fn write_places(to: &mut Writer, all: &[Place]) {
    let all: Vec<_> = all.iter().take(MAX_FRAMES).collect();
    to.list(&all, |to, place| {
        to.u32(place.frame);
        place.area.iter().chain(&place.clip).for_each(|v| to.f32(*v));
        to.option(place.turn, |to, turn| turn.numbers().iter().for_each(|v| to.f32(*v)));
        to.bool(place.fixed);
    });
}

pub(crate) fn read_places(from: &mut Reader<'_>) -> Result<Vec<Place>, Fault> {
    from.list(MAX_FRAMES, "frames", |from| {
        Ok(Place {
            frame: from.u32()?,
            area: four(from)?,
            clip: four(from)?,
            // One that cannot be is none.
            turn: from.option(four)?.and_then(Turn::new),
            fixed: from.bool()?,
        })
    })
}

fn write_near(to: &mut Writer, all: &[Near]) {
    let all: Vec<&Near> = all.iter().take(MAX_SPOTS).collect();
    to.list(&all, |to, near| {
        to.u32(near.id);
        to.option(near.around, Writer::u32);
        to.text(cut(&near.name, MAX_NAME));
        to.option(near.origin.as_ref(), |to, origin| {
            to.option(origin.as_deref().filter(|o| o.len() <= MAX_ORIGIN), Writer::text);
        });
    });
}

fn read_near(from: &mut Reader<'_>) -> Result<Vec<Near>, Fault> {
    from.list(MAX_SPOTS, "documents", |from| {
        Ok(Near {
            id: from.u32()?,
            around: from.option(Reader::u32)?,
            name: text(from, MAX_NAME)?,
            origin: from.option(|from| from.option(|from| text(from, MAX_ORIGIN)))?,
        })
    })
}

impl Opened {
    fn write(&self, to: &mut Writer) {
        to.u32(self.document);
        to.text(&self.url);
        to.u8(self.kind);
        to.option(self.charset.as_deref(), Writer::text);
        to.list(&self.headers, |to, (name, value)| {
            to.text(name);
            to.text(value);
        });
        to.list(&self.sandbox, |to, words| to.text(words));
        self.lent.write(to);
        to.text(if self.referrer.len() <= MAX_URL { &self.referrer } else { "" });
        to.u32(self.me);
        to.u8(self.depth);
        to.bool(self.safe);
        write_near(to, &self.around);
        self.window.write(to);
        to.bool(self.dark);
        to.bool(self.less_motion);
        to.bool(self.images);
        to.bool(self.hides);
    }

    fn read(from: &mut Reader<'_>) -> Result<Opened, Fault> {
        Ok(Opened {
            document: from.u32()?,
            url: text(from, MAX_URL)?,
            kind: from.u8()?,
            charset: from.option(|from| text(from, MAX_SMALL))?,
            headers: from.list(MAX_HEADERS, "headers", |from| Ok((text(from, MAX_HEADER)?, text(from, MAX_HEADER)?)))?,
            sandbox: from.list(MAX_SANDBOXES, "sandboxes", |from| text(from, MAX_SANDBOX))?,
            lent: Lent::read(from)?,
            referrer: text(from, MAX_URL)?,
            me: from.u32()?,
            depth: from.u8()?,
            safe: from.bool()?,
            around: read_near(from)?,
            window: Window::read(from)?,
            dark: from.bool()?,
            less_motion: from.bool()?,
            images: from.bool()?,
            hides: from.bool()?,
        })
    }
}

impl Screen {
    fn write(self, to: &mut Writer) {
        let (kind, number, by) = match self {
            Screen::Ask(number, by) => (0, number, by),
            Screen::Granted(number) => (1, number, 0),
            Screen::Refused(number) => (2, number, 0),
            Screen::Left => (3, 0, 0),
        };
        to.u8(kind);
        to.u64(number);
        to.u32(by);
    }

    fn read(from: &mut Reader<'_>) -> Result<Screen, Fault> {
        let (kind, number, by) = (from.u8()?, from.u64()?, from.u32()?);
        Ok(match kind {
            0 => Screen::Ask(number, by),
            1 => Screen::Granted(number),
            2 => Screen::Refused(number),
            3 => Screen::Left,
            _ => return Err(Fault::Value("word about the screen")),
        })
    }
}

impl State {
    fn write(self, to: &mut Writer) {
        to.u32(self.document);
        to.u32(self.loads);
        for on in [self.settled, self.busy, self.frozen, self.editing, self.wheel] {
            to.bool(on);
        }
        for v in [self.scroll.0, self.scroll.1, self.most.0, self.most.1] {
            to.f32(v);
        }
    }

    fn read(from: &mut Reader<'_>) -> Result<State, Fault> {
        Ok(State {
            document: from.u32()?,
            loads: from.u32()?,
            settled: from.bool()?,
            busy: from.bool()?,
            frozen: from.bool()?,
            editing: from.bool()?,
            wheel: from.bool()?,
            scroll: (from.f32()?, from.f32()?),
            most: (from.f32()?, from.f32()?),
        })
    }
}

impl Letter {
    /// Whether it can be sent.
    pub fn fits(&self) -> bool {
        self.text.len() <= MAX_LETTER
            && self.origin.len().max(self.target.len()) <= MAX_ORIGIN
            && self.port.as_ref().is_none_or(|p| p.len() <= MAX_NAME)
    }

    fn write(&self, to: &mut Writer) {
        to.u32(self.from);
        to.u32(self.to);
        to.u32(self.by);
        to.text(&self.origin);
        to.text(&self.target);
        to.option(self.port.as_deref(), Writer::text);
        to.text(&self.text);
    }

    fn read(from: &mut Reader<'_>) -> Result<Letter, Fault> {
        Ok(Letter {
            from: from.u32()?,
            to: from.u32()?,
            by: from.u32()?,
            origin: text(from, MAX_ORIGIN)?,
            target: text(from, MAX_ORIGIN)?,
            port: from.option(|from| text(from, MAX_NAME))?,
            text: text(from, MAX_LETTER)?,
        })
    }
}

impl Word {
    /// Whether it goes in the lane of what can wait. The order is only kept among
    /// those of one lane.
    pub(crate) fn is_bulk(&self) -> bool {
        matches!(self, Word::Picture(..) | Word::Home(..) | Word::Bytes(_) | Word::All(_) | Word::Sheets(_) | Word::Printed(..) | Word::Pixels(_) | Word::Letter(_))
    }

    /// For the urgent ones: the longest is input, a list or a form.
    pub(crate) const URGENT: Rule = Rule::urgent(
        if Tell::MAX > Favor::MAX { Tell::MAX } else { Favor::MAX }
            + MAX_SPOTS * (MAX_NAME + MAX_ORIGIN + 16)
            + 2 * (MAX_HEAD + MAX_URL)
            + MAX_SANDBOXES * (MAX_SANDBOX + 4)
            + Lent::MAX
            + (64 << 10),
    );
    /// For the others.
    pub(crate) const BULK: Rule = Rule::bulk(MAX_LETTER + MAX_GOT);

    pub(crate) fn write(&self, to: &mut Writer) {
        let flag = |to: &mut Writer, kind: u8, on: bool| {
            to.u8(kind);
            to.bool(on);
        };
        let numbered = |to: &mut Writer, kind: u8, turn: u64, on: bool| {
            to.u8(kind);
            to.u64(turn);
            to.bool(on);
        };
        match self {
            Word::Size(window) => {
                to.u8(0);
                window.write(to);
            }
            Word::Shown(on) => flag(to, 1, *on),
            Word::Visible(on) => flag(to, 2, *on),
            Word::Covered(on) => flag(to, 3, *on),
            Word::Dark(on) => flag(to, 4, *on),
            Word::EmbedderDark(on) => flag(to, 32, *on),
            Word::Motion(on) => flag(to, 5, *on),
            Word::Freeze => to.u8(6),
            Word::Focus(turn, back) => numbered(to, 7, *turn, *back),
            Word::Blur => to.u8(8),
            Word::Act(turn, act) => {
                to.u8(9);
                to.u64(*turn);
                act.write(to);
            }
            Word::Around(all) => {
                to.u8(10);
                write_near(to, all);
            }
            Word::Close => to.u8(11),
            Word::Claim(id) => {
                to.u8(12);
                to.u32(*id);
            }
            Word::Places(all) => {
                to.u8(13);
                write_places(to, all);
            }
            Word::Open(opened) => {
                to.u8(14);
                opened.write(to);
            }
            Word::Choose(entry) => {
                to.u8(15);
                to.option(*entry, Writer::u32);
            }
            Word::Taken => to.u8(16),
            Word::State(state) => {
                to.u8(17);
                state.write(to);
            }
            Word::Travel(by) => {
                to.u8(18);
                to.i32(*by);
            }
            Word::Out(turn, back) => numbered(to, 19, *turn, *back),
            Word::Tell(tell) => {
                to.u8(20);
                tell.write(to);
            }
            Word::List(list) => {
                to.u8(21);
                to.option(list.as_ref(), |to, list| list.write(to));
            }
            Word::Origin(origin) => {
                to.u8(22);
                to.option(origin.as_deref(), Writer::text);
            }
            Word::Kept(turn, stays) => numbered(to, 23, *turn, *stays),
            Word::Unused(turn) => {
                to.u8(24);
                to.u64(*turn);
            }
            Word::Wheel(turn, delta, notched) => {
                numbered(to, 25, *turn, *notched);
                to.f32(delta.0);
                to.f32(delta.1);
            }
            Word::Screen(screen) => {
                to.u8(26);
                screen.write(to);
            }
            Word::Take(turn) => {
                to.u8(27);
                to.u64(*turn);
            }
            Word::Detail(times, controls) => {
                to.u8(28);
                to.f32(*times);
                to.bool(*controls);
            }
            Word::Paper(job, scale) => {
                to.u8(29);
                to.u32(*job);
                to.f32(*scale);
            }
            Word::Sheet(strip) => {
                to.u8(30);
                to.option(*strip, |to, (sheet, strip)| {
                    to.u32(sheet);
                    to.u32(strip);
                });
            }
            Word::Relieve(critical) => flag(to, 31, *critical),
            // Of the other lane.
            Word::Printed(job, width, height) => {
                to.u8(6);
                to.u32(*job);
                to.u32(*width);
                to.u32(*height);
            }
            Word::Sheets(sheets) => {
                to.u8(7);
                sheets.write(to);
            }
            Word::Picture(width, height) => {
                to.u8(0);
                to.u32(*width);
                to.u32(*height);
            }
            Word::Home(got, replace) => {
                to.u8(1);
                to.bool(*replace);
                got.write(to);
            }
            Word::Bytes(bytes) => {
                to.u8(2);
                to.bytes(bytes);
            }
            Word::Pixels(bytes) => {
                to.u8(3);
                to.bytes(bytes);
            }
            Word::Letter(letter) => {
                to.u8(4);
                letter.write(to);
            }
            Word::All(why) => {
                to.u8(5);
                to.option(why.as_deref(), |to, why| to.text(cut(why, MAX_REASON)));
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Word, Fault> {
        Ok(match from.u8()? {
            0 => Word::Size(Window::read(from)?),
            1 => Word::Shown(from.bool()?),
            2 => Word::Visible(from.bool()?),
            3 => Word::Covered(from.bool()?),
            4 => Word::Dark(from.bool()?),
            5 => Word::Motion(from.bool()?),
            6 => Word::Freeze,
            7 => Word::Focus(from.u64()?, from.bool()?),
            8 => Word::Blur,
            9 => Word::Act(from.u64()?, Act::read(from)?),
            10 => Word::Around(read_near(from)?),
            11 => Word::Close,
            12 => Word::Claim(from.u32()?),
            13 => Word::Places(read_places(from)?),
            14 => Word::Open(Box::new(Opened::read(from)?)),
            15 => Word::Choose(from.option(Reader::u32)?),
            16 => Word::Taken,
            17 => Word::State(State::read(from)?),
            18 => Word::Travel(from.i32()?),
            19 => Word::Out(from.u64()?, from.bool()?),
            20 => Word::Tell(Tell::read(from)?),
            21 => Word::List(from.option(List::read)?),
            22 => Word::Origin(from.option(|from| text(from, MAX_ORIGIN))?),
            23 => Word::Kept(from.u64()?, from.bool()?),
            24 => Word::Unused(from.u64()?),
            25 => {
                let (turn, notched) = (from.u64()?, from.bool()?);
                Word::Wheel(turn, (from.f32()?, from.f32()?), notched)
            }
            26 => Word::Screen(Screen::read(from)?),
            27 => Word::Take(from.u64()?),
            28 => Word::Detail(from.f32()?, from.bool()?),
            29 => Word::Paper(from.u32()?, from.f32()?),
            30 => Word::Sheet(from.option(|from| Ok((from.u32()?, from.u32()?)))?),
            31 => Word::Relieve(from.bool()?),
            32 => Word::EmbedderDark(from.bool()?),
            _ => return Err(Fault::Value("word")),
        })
    }

    pub(crate) fn read_bulk(from: &mut Reader<'_>) -> Result<Word, Fault> {
        Ok(match from.u8()? {
            0 => {
                let (width, height) = read_size(from)?;
                Word::Picture(width, height)
            }
            1 => {
                let replace = from.bool()?;
                Word::Home(Box::new(Got::read(from)?), replace)
            }
            2 => Word::Bytes(from.bytes(MAX_CHUNK, "document")?.to_vec()),
            3 => Word::Pixels(from.bytes(MAX_CHUNK, "picture")?.to_vec()),
            4 => Word::Letter(Box::new(Letter::read(from)?)),
            5 => Word::All(from.option(|from| text(from, MAX_REASON))?),
            6 => {
                let job = from.u32()?;
                let (width, height) = read_size(from)?;
                Word::Printed(job, width, height)
            }
            7 => Word::Sheets(Box::new(Sheets::read(from)?)),
            _ => return Err(Fault::Value("word")),
        })
    }
}

// Pasted text is the longest input.
const _: () = assert!(Act::MAX <= Tell::MAX && MAX_PASTE < Tell::MAX);

#[test]
fn frozen_frame_state_round_trips() {
    let state = State { frozen: true, wheel: true, ..State::default() };
    let mut out = Writer::default();
    state.write(&mut out);
    assert_eq!(State::read(&mut Reader::new(&out.finish())).unwrap(), state);
}
