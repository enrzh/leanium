//! What a page asks of the user by way of the browser ([`Favor`], and
//! [`Question`] for dialogs of scripts), and what the browser says to that
//! ([`Deed`], [`Reply`]): lists of `<select>`, files, what is to be saved, and the
//! search in the page with its marks.
//!
//! A page process never hears where a file is. It gets a number, a name, a size
//! and a time, and asks for the bytes with [`Favor::Read`]; the browser reads
//! them. A form with files names them by number, too.

use crate::act::{MAX_PASTE, MAX_TITLE, MAX_URL};
use crate::wire::{Fault, Reader, Writer};

/// Most entries of a list.
pub const MAX_OPTIONS: usize = 10_000;
/// Longest text of one, and of all together with what each counts on top.
const MAX_LABEL: usize = 1024;
const MAX_LIST: usize = 1 << 20;
/// Most files that are chosen at once, or sent with one form.
pub const MAX_FILES: usize = 5000;
/// Longest name of a file.
pub const MAX_NAME: usize = 1024;
/// Longest language in [`Favor::Family`].
const MAX_LANGUAGE: usize = 32;
/// Most bytes of a file that are asked for at once.
pub const MAX_READ: usize = 1 << 20;
/// Most rectangles of a kind in [`Marks`].
const MAX_MARKS: usize = 2000;
/// Most scrollbars in [`Marks`], and most players.
const MAX_BARS: usize = 256;
/// Most bytes of one [`Saved::Piece`].
pub const MAX_SAVED: usize = 256 << 10;
/// Longest message of a dialog, and text of a prompt.
const MAX_WORDS: usize = 16 << 10;
const MAX_REPLY: usize = 8 << 10;
/// Places are not further out than this.
const FAR: f32 = 1e8;

/// Left, top, width and height in CSS px.
pub type Area = [f32; 4];

/// The list of a `<select>`.
#[derive(Clone, Debug, PartialEq)]
pub struct List {
    /// The control: in page coordinates, or in those of the window.
    pub area: Area,
    /// The control does not scroll with the page.
    pub fixed: bool,
    /// The entries, and whether each can be chosen.
    pub options: Vec<(String, bool)>,
    /// The current entry, which is one of these.
    pub selected: Option<u32>,
}

/// What is drawn over the page, as [`List::area`] says where.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Marks {
    /// Selection available to the system.
    pub service: Option<ServiceText>,
    /// They do not scroll with the page; not for `found` and `found_now`.
    pub fixed: bool,
    /// The caret.
    pub caret: Option<Area>,
    /// Its colour as red, green, blue, alpha.
    pub caret_ink: [u8; 4],
    /// The colour of the text there.
    pub ink: [u8; 3],
    /// Around the element with the focus.
    pub ring: Option<Area>,
    /// Selected text.
    pub selection: Vec<Area>,
    /// Matches of the search.
    pub found: Vec<Area>,
    /// The one that the user has gone to.
    pub found_now: Vec<Area>,
    /// Lines under what an input method is working on.
    pub composed: Vec<Area>,
    /// Scrollbars of boxes in the page.
    pub bars: Vec<ScrollMark>,
    /// Controls of films and sounds.
    pub players: Vec<PlayerMark>,
}

/// CSS of overlay scrollbars, with unpremultiplied RGBA colours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BarStyle {
    /// Suppress the vertical scrollbar.
    pub hide_vertical: bool,
    /// Suppress the horizontal scrollbar.
    pub hide_horizontal: bool,
    /// Use a narrower thumb and track.
    pub thin: bool,
    /// Vertical width and horizontal height in CSS pixels. Zero uses the system size.
    pub sizes: [u8; 2],
    /// Thumb and track, or the system colours.
    pub colors: Option<[u32; 2]>,
}

impl BarStyle {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.bool(self.hide_vertical);
        to.bool(self.hide_horizontal);
        to.bool(self.thin);
        to.u8(self.sizes[0]);
        to.u8(self.sizes[1]);
        to.option(self.colors, |to, [thumb, track]| {
            to.u32(thumb);
            to.u32(track);
        });
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        Ok(Self {
            hide_vertical: from.bool()?,
            hide_horizontal: from.bool()?,
            thin: from.bool()?,
            sizes: [from.u8()?, from.u8()?],
            colors: from.option(|from| Ok([from.u32()?, from.u32()?]))?,
        })
    }
}

/// A scrollbar inside the page. How much is seen of it the browser finds out
/// from its age.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollMark {
    /// What the page asks for.
    pub style: BarStyle,
    /// What is seen of the content.
    pub area: Area,
    /// The rest of the page hides what is outside.
    pub clip: Area,
    /// Length of the content along the bar, and how far it is scrolled.
    pub content: f32,
    /// See `content`.
    pub offset: f32,
    /// At the right edge, not at the bottom.
    pub vertical: bool,
    /// There is one at the other edge, too.
    pub both: bool,
    /// It is drawn wide.
    pub wide: bool,
    /// The content is dark.
    pub dark: bool,
    /// It does not scroll with the page.
    pub fixed: bool,
    /// The pointer is on it, so it stays.
    pub held: bool,
    /// Milliseconds since the user scrolled.
    pub age: u32,
}

/// The controls of a film or a sound.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerMark {
    /// The element.
    pub area: Area,
    /// It does not scroll with the page.
    pub fixed: bool,
    /// It plays.
    pub playing: bool,
    /// Where it is, in seconds.
    pub at: f32,
    /// How long it is; 0 while that is not known.
    pub duration: f32,
    /// How loud, from 0 to 1.
    pub volume: f32,
}

/// A file that the user has chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picked {
    /// The browser's number for it.
    pub number: u64,
    /// Its name, without the path, or the way to it from the folder that he has chosen, which
    /// begins with the name of that.
    pub name: String,
    /// Bytes; 0 if it cannot be read.
    pub size: u64,
    /// When it was changed, in milliseconds since 1970, if that is known.
    pub modified: Option<u64>,
}

/// A form that is sent with files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Post {
    /// Where to.
    pub url: String,
    /// Its content type.
    pub kind: String,
    /// The body without the files.
    pub body: Vec<u8>,
    /// Before which byte of the body each file comes, in order, and its number.
    pub files: Vec<(u32, u64)>,
    /// In a new tab.
    pub new_tab: bool,
    /// Without an entry in the history.
    pub replace: bool,
    /// The document that sends it, see [`crate::frame_want`].
    pub by: u32,
}

/// Top-level window request. No sender identity comes from the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Contact {
    /// Input command for foreground placement only. Never grants activation.
    pub command: u64,
    /// Open, query a peer, send, or request closure.
    pub action: String,
    /// A peer local to this document.
    pub key: String,
    /// Destination URL on open, exact target origin on post.
    pub target: String,
    /// Features on open, JSON text on post.
    pub data: String,
}

/// What a page wants.
#[derive(Clone, Debug, PartialEq)]
pub enum Favor {
    /// A synchronous request answered on the numbered reply channel.
    Contact(Contact),
    /// Show or close a list.
    List(Option<List>),
    /// Ask the user for files. The answer is [`Deed::Files`].
    Files {
        /// A number of the page process.
        ask: u64,
        /// It may be more than one.
        multiple: bool,
        /// It is to be a folder with all that is in it.
        folder: bool,
    },
    /// Bytes of a file. The answer has the same `about`.
    Read {
        /// From [`Picked`].
        file: u64,
        /// The first byte.
        start: u64,
        /// How many, [`MAX_READ`] at most.
        length: u32,
    },
    /// Leave the page with a form that has files.
    Post(Post),
    /// Save what is at this address, as a link with `download` asks for.
    Save {
        /// Of the document's own origin, or `data:`.
        url: String,
        /// What the page would call the file; may be empty.
        name: String,
        /// The document that wants it, see [`crate::frame_want`].
        by: u32,
    },
    /// What is drawn over the page from now on.
    Marks(Marks),
    /// Selected words for Find.
    FindSelection(String),
    /// How the search stands that the browser has asked for.
    Found {
        /// Matches.
        count: u32,
        /// There are more than that.
        more: bool,
        /// The one that the user has gone to, from 0: one of these.
        at: Option<u32>,
    },
    /// The family that the system shows a script in. The answer is a
    /// [`Down::Bytes`](crate::still::Down::Bytes) with the same `about`.
    Family {
        /// Its tag (ISO 15924).
        script: [u8; 4],
        /// Preferably for this one (BCP 47).
        language: Option<String>,
    },
}

/// A file that the page has made, to be saved or shown: the head, then as many bytes as it
/// says. One file comes after the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    /// A requested PDF, followed by its pieces.
    Printed {
        /// Request number from the browser.
        job: u64,
        /// Suggested file name.
        name: String,
        /// Number of bytes in the following pieces.
        length: u64,
    },
    /// A terminal failure of a print request.
    PrintFailed {
        /// Request number, zero for script printing.
        job: u64,
        /// Explanation for the user.
        why: String,
    },
    /// What it is.
    Head {
        /// What the page would call it; may be empty.
        name: String,
        /// Its content type.
        mime: String,
        /// How many bytes follow.
        length: u64,
        /// The document that has made it, see [`crate::frame_want`].
        by: u32,
    },
    /// The same for a page that the tab, or a new one, is led to: what script has made
    /// under a `blob:` address.
    Page {
        /// That address.
        url: String,
        /// Its content type.
        mime: String,
        /// How many bytes follow.
        length: u64,
        /// The document that has made it and leads there.
        by: u32,
        /// It opens in a new tab.
        new_tab: bool,
        /// It takes the place of the page in the history.
        replace: bool,
    },
    /// The same for a form that is too long for a [`Favor::Post`]: its body follows. The
    /// one in here is empty.
    Form {
        /// The form, with the places of its files in the body that follows.
        post: Post,
        /// How many bytes follow.
        length: u32,
    },
    /// The next bytes, not none.
    Piece(Vec<u8>),
    /// A file that is not sent, instead of its head. The user is told.
    Lost {
        /// What the page would call it; may be empty.
        name: String,
        /// The document that has made it.
        by: u32,
        /// It is too large; else there is something wrong with it.
        large: bool,
    },
}

impl Saved {
    /// Longest body.
    pub const MAX: usize = MAX_SAVED + 32;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Saved::Printed { job, name, length } => {
                to.u8(5);
                to.u64(*job);
                to.text(cut(name, MAX_NAME));
                to.u64(*length);
            }
            Saved::PrintFailed { job, why } => {
                to.u8(6);
                to.u64(*job);
                to.text(cut(why, MAX_NAME));
            }
            Saved::Head { name, mime, length, by } => {
                to.u8(0);
                to.text(cut(name, MAX_NAME));
                to.text(cut(mime, MAX_NAME));
                to.u64(*length);
                to.u32(*by);
            }
            Saved::Page { url, mime, length, by, new_tab, replace } => {
                to.u8(3);
                to.text(url);
                to.text(cut(mime, MAX_NAME));
                to.u64(*length);
                to.u32(*by);
                to.bool(*new_tab);
                to.bool(*replace);
            }
            Saved::Form { post, length } => {
                to.u8(4);
                to.u32(*length);
                post.write(to);
            }
            Saved::Piece(bytes) => {
                to.u8(1);
                to.bytes(bytes);
            }
            Saved::Lost { name, by, large } => {
                to.u8(2);
                to.text(cut(name, MAX_NAME));
                to.u32(*by);
                to.bool(*large);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Saved, Fault> {
        Ok(match from.u8()? {
            0 => Saved::Head { name: text(from, MAX_NAME)?, mime: text(from, MAX_NAME)?, length: from.u64()?, by: from.u32()? },
            1 => match from.bytes(MAX_SAVED, "part of a file")? {
                [] => return Err(Fault::Value("part of a file")),
                bytes => Saved::Piece(bytes.to_vec()),
            },
            2 => Saved::Lost { name: text(from, MAX_NAME)?, by: from.u32()?, large: from.bool()? },
            3 => Saved::Page {
                url: text(from, MAX_URL)?,
                mime: text(from, MAX_NAME)?,
                length: from.u64()?,
                by: from.u32()?,
                new_tab: from.bool()?,
                replace: from.bool()?,
            },
            4 => {
                let length = from.u32()?;
                let post = Post::read(from, Some(length))?;
                if !post.body.is_empty() {
                    return Err(Fault::Value("form"));
                }
                Saved::Form { post, length }
            }
            5 => Saved::Printed { job: from.u64()?, name: text(from, MAX_NAME)?, length: from.u64()? },
            6 => Saved::PrintFailed { job: from.u64()?, why: text(from, MAX_NAME)? },
            _ => return Err(Fault::Value("saved")),
        })
    }
}

/// What the browser says to a page process. The number in `about` is that of a
/// command, as with [`Act`](crate::act::Act).
#[derive(Clone, Debug, PartialEq)]
pub enum Deed {
    /// This entry of the list was chosen, or the list was closed.
    Choose(Option<u32>),
    /// The files that the user has chosen, or none.
    Files {
        /// From [`Favor::Files`].
        ask: u64,
        /// The files.
        files: Vec<Picked>,
    },
    /// Ask for selected words without changing the clipboard.
    FindSelection,
    /// Look for this in the page; empty at the end of the search.
    Find(String),
    /// Go to the next match, or the one before.
    FindNext {
        /// Before.
        back: bool,
    },
    /// Make a PDF of the page and send it as [`Saved`].
    Print {
        /// Browser request number.
        job: u64,
        /// The user saves it, and does not only print it.
        keep: bool,
        /// Paint CSS backgrounds.
        backgrounds: bool,
        /// Print scale as a percentage.
        percent: u16,
    },
}

/// Kinds of dialogs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// `alert`
    Alert,
    /// `confirm`
    Confirm,
    /// `prompt`
    Prompt,
    /// Whether the page may be left. The words are those of the browser.
    Leave,
}

/// A script waits for the answer to a dialog. It only says which document asks:
/// who that is, and whether it may, the browser knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// For the answer.
    pub number: u32,
    /// The kind.
    pub ask: Ask,
    /// The words of the page.
    pub message: String,
    /// What a prompt offers as answer.
    pub default: String,
    /// The document of the script, see [`crate::frame_want`]. Not for
    /// [`Ask::Leave`], which is about that of the tab.
    pub document: u32,
}

/// The answer to a [`Question`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// From the question.
    pub number: u32,
    /// OK, not cancel.
    pub accept: bool,
    /// What a prompt was given.
    pub text: String,
    /// The user wants no more dialogs of this page.
    pub stop: bool,
}

impl Question {
    /// Longest body.
    pub const MAX: usize = MAX_WORDS + MAX_REPLY + 16;

    pub(crate) fn write(&self, to: &mut Writer) {
        to.u32(self.number);
        to.u8(match self.ask {
            Ask::Alert => 0,
            Ask::Confirm => 1,
            Ask::Prompt => 2,
            Ask::Leave => 3,
        });
        to.text(cut(&self.message, MAX_WORDS));
        to.text(cut(&self.default, MAX_REPLY));
        to.u32(self.document);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Question, Fault> {
        let number = from.u32()?;
        let ask = match from.u8()? {
            0 => Ask::Alert,
            1 => Ask::Confirm,
            2 => Ask::Prompt,
            3 => Ask::Leave,
            _ => return Err(Fault::Value("dialog")),
        };
        Ok(Question { number, ask, message: text(from, MAX_WORDS)?, default: text(from, MAX_REPLY)?, document: from.u32()? })
    }
}

impl Reply {
    /// Longest body.
    pub const MAX: usize = MAX_REPLY + 16;

    pub(crate) fn write(&self, to: &mut Writer) {
        to.u32(self.number);
        to.bool(self.accept);
        to.text(cut(&self.text, MAX_REPLY));
        to.bool(self.stop);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Reply, Fault> {
        Ok(Reply { number: from.u32()?, accept: from.bool()?, text: text(from, MAX_REPLY)?, stop: from.bool()? })
    }
}

fn cut(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

fn text(from: &mut Reader<'_>, max: usize) -> Result<String, Fault> {
    from.text(max, "text").map(str::to_owned)
}

pub(crate) fn area_out(to: &mut Writer, area: &Area) {
    area.iter().for_each(|v| to.f32(*v));
}

/// An area that can be scaled and moved without leaving the numbers.
pub(crate) fn area_in(from: &mut Reader<'_>) -> Result<Area, Fault> {
    let mut at = || from.f32().map(|v| v.clamp(-FAR, FAR));
    let (x, y, width, height) = (at()?, at()?, at()?, at()?);
    Ok([x, y, width.max(0.0), height.max(0.0)])
}

impl Marks {
    fn write(&self, to: &mut Writer) {
        to.option(self.service.as_ref(), |to, s| s.write(to));
        to.bool(self.fixed);
        for area in [&self.caret, &self.ring] {
            to.option(area.as_ref(), area_out);
        }
        self.caret_ink.iter().chain(&self.ink).for_each(|v| to.u8(*v));
        for all in [&self.selection, &self.found, &self.found_now, &self.composed] {
            to.list(&all[..all.len().min(MAX_MARKS)], area_out);
        }
        to.list(&self.bars[..self.bars.len().min(MAX_BARS)], |to, bar| {
            area_out(to, &bar.area);
            area_out(to, &bar.clip);
            to.f32(bar.content);
            to.f32(bar.offset);
            [bar.vertical, bar.both, bar.wide, bar.dark, bar.fixed, bar.held].into_iter().for_each(|v| to.bool(v));
            bar.style.write(to);
            to.u32(bar.age);
        });
        to.list(&self.players[..self.players.len().min(MAX_BARS)], |to, player| {
            area_out(to, &player.area);
            to.bool(player.fixed);
            to.bool(player.playing);
            [player.at, player.duration, player.volume].into_iter().for_each(|v| to.f32(v));
        });
    }

    fn read(from: &mut Reader<'_>) -> Result<Marks, Fault> {
        let service = from.option(ServiceText::read)?;
        let fixed = from.bool()?;
        let (caret, ring) = (from.option(area_in)?, from.option(area_in)?);
        let mut ink = [0; 7];
        for v in &mut ink {
            *v = from.u8()?;
        }
        let [a, b, c, d, e, f, g] = ink;
        let mut areas = || from.list(MAX_MARKS, "marks", area_in);
        let (selection, found, found_now, composed) = (areas()?, areas()?, areas()?, areas()?);
        let bars = from.list(MAX_BARS, "scrollbars", |from| {
            Ok(ScrollMark {
                area: area_in(from)?,
                clip: area_in(from)?,
                content: from.f32()?.clamp(0.0, FAR),
                offset: from.f32()?.clamp(-FAR, FAR),
                vertical: from.bool()?,
                both: from.bool()?,
                wide: from.bool()?,
                dark: from.bool()?,
                fixed: from.bool()?,
                held: from.bool()?,
                style: BarStyle::read(from)?,
                age: from.u32()?,
            })
        })?;
        let players = from.list(MAX_BARS, "players", |from| {
            Ok(PlayerMark {
                area: area_in(from)?,
                fixed: from.bool()?,
                playing: from.bool()?,
                at: from.f32()?.max(0.0),
                duration: from.f32()?.max(0.0),
                volume: from.f32()?.clamp(0.0, 1.0),
            })
        })?;
        Ok(Marks { service, fixed, caret, caret_ink: [a, b, c, d], ink: [e, f, g], ring, selection, found, found_now, composed, bars, players })
    }
}

impl List {
    pub(crate) fn write(&self, to: &mut Writer) {
        area_out(to, &self.area);
        to.bool(self.fixed);
        let mut room = MAX_LIST;
        let fits = |(label, _): &&(String, bool)| {
            room = room.saturating_sub(cut(label, MAX_LABEL).len() + 5);
            room > 0
        };
        let options: Vec<_> = self.options.iter().take(MAX_OPTIONS).take_while(fits).collect();
        to.list(&options, |to, (label, usable)| {
            to.text(cut(label, MAX_LABEL));
            to.bool(*usable);
        });
        to.option(self.selected.filter(|s| (*s as usize) < options.len()), Writer::u32);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<List, Fault> {
        let (area, fixed) = (area_in(from)?, from.bool()?);
        let options = from.list(MAX_OPTIONS, "entries", |from| Ok((text(from, MAX_LABEL)?, from.bool()?)))?;
        let selected = from.option(Reader::u32)?;
        if selected.is_some_and(|s| s as usize >= options.len()) {
            return Err(Fault::Value("entry"));
        }
        Ok(List { area, fixed, options, selected })
    }
}

impl Post {
    /// Whether all of it can be sent.
    pub fn fits(&self) -> bool {
        self.fits_without_body() && self.body.len() <= MAX_PASTE
    }

    /// Whether it can be sent if the body goes by itself, see [`Saved::Form`].
    pub fn fits_without_body(&self) -> bool {
        self.url.len() <= MAX_URL && self.kind.len() <= MAX_TITLE && self.files.len() <= MAX_FILES
    }

    fn write(&self, to: &mut Writer) {
        to.text(&self.url);
        to.text(&self.kind);
        to.bytes(&self.body);
        to.list(&self.files, |to, (at, number)| {
            to.u32(*at);
            to.u64(*number);
        });
        to.bool(self.new_tab);
        to.bool(self.replace);
        to.u32(self.by);
    }

    /// `length`: that of the body, if it comes by itself.
    fn read(from: &mut Reader<'_>, length: Option<u32>) -> Result<Post, Fault> {
        let (url, kind) = (text(from, MAX_URL)?, text(from, MAX_TITLE)?);
        let body = from.bytes(MAX_PASTE, "form")?.to_vec();
        let length = length.map_or(body.len(), |l| l as usize);
        let mut last = 0;
        let files = from.list(MAX_FILES, "files", |from| {
            let (at, number) = (from.u32()?, from.u64()?);
            // The body is cut at these places, one after the other.
            if at < std::mem::replace(&mut last, at) || at as usize > length {
                return Err(Fault::Value("place of a file"));
            }
            Ok((at, number))
        })?;
        Ok(Post { url, kind, body, files, new_tab: from.bool()?, replace: from.bool()?, by: from.u32()? })
    }
}

impl Favor {
    /// Longest body.
    pub const MAX: usize = MAX_PASTE + 2 * MAX_URL;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Favor::List(list) => {
                to.u8(0);
                to.option(list.as_ref(), |to, list| list.write(to));
            }
            Favor::Files { ask, multiple, folder } => {
                to.u8(1);
                to.u64(*ask);
                to.bool(*multiple);
                to.bool(*folder);
            }
            Favor::Read { file, start, length } => {
                to.u8(2);
                to.u64(*file);
                to.u64(*start);
                to.u32(*length);
            }
            Favor::Post(post) => {
                to.u8(3);
                post.write(to);
            }
            Favor::Save { url, name, by } => {
                to.u8(4);
                to.text(url);
                to.text(cut(name, MAX_NAME));
                to.u32(*by);
            }
            Favor::Marks(marks) => {
                to.u8(5);
                marks.write(to);
            }
            Favor::Found { count, more, at } => {
                to.u8(6);
                to.u32(*count);
                to.bool(*more);
                to.option(*at, Writer::u32);
            }
            Favor::FindSelection(words) => {
                to.u8(8);
                to.text(cut(words, MAX_WORDS));
            }
            Favor::Contact(c) => {
                to.u8(9);
                to.u64(c.command);
                for field in [&c.action, &c.key, &c.target, &c.data] {
                    to.text(field);
                }
            }
            Favor::Family { script, language } => {
                to.u8(7);
                to.u32(u32::from_be_bytes(*script));
                to.option(language.as_deref(), |to, l| to.text(cut(l, MAX_LANGUAGE)));
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Favor, Fault> {
        Ok(match from.u8()? {
            9 => Favor::Contact(Contact {
                command: from.u64()?,
                action: text(from, 8)?, key: text(from, 32)?,
                target: text(from, MAX_URL)?, data: text(from, 16384)?,
            }),
            0 => Favor::List(from.option(List::read)?),
            1 => Favor::Files { ask: from.u64()?, multiple: from.bool()?, folder: from.bool()? },
            2 => {
                let (file, start, length) = (from.u64()?, from.u64()?, from.u32()?);
                if length as usize > MAX_READ {
                    return Err(Fault::Long("part of a file"));
                }
                Favor::Read { file, start, length }
            }
            3 => Favor::Post(Post::read(from, None)?),
            4 => Favor::Save { url: text(from, MAX_PASTE)?, name: text(from, MAX_NAME)?, by: from.u32()? },
            5 => Favor::Marks(Marks::read(from)?),
            6 => {
                let (count, more, at) = (from.u32()?, from.bool()?, from.option(Reader::u32)?);
                if at.is_some_and(|at| at >= count) {
                    return Err(Fault::Value("match"));
                }
                Favor::Found { count, more, at }
            }
            8 => Favor::FindSelection(text(from, MAX_WORDS)?),
            7 => Favor::Family { script: from.u32()?.to_be_bytes(), language: from.option(|from| text(from, MAX_LANGUAGE))? },
            _ => return Err(Fault::Value("favor")),
        })
    }
}

impl Deed {
    /// Longest body.
    pub const MAX: usize = crate::frame::MAX_BODY;

    /// Whether this whole choice fits, including the tag, question and list length.
    pub fn files_fit(files: &[Picked]) -> bool {
        files.len() <= MAX_FILES && 13 + files.iter().map(|f| {
            8 + 4 + cut(&f.name, MAX_NAME).len() + 8 + 1 + 8 * usize::from(f.modified.is_some())
        }).sum::<usize>() <= Self::MAX
    }

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Deed::Choose(entry) => {
                to.u8(0);
                to.option(*entry, Writer::u32);
            }
            Deed::Files { ask, files } => {
                to.u8(1);
                to.u64(*ask);
                to.list(if Self::files_fit(files) { files.as_slice() } else { &[] }, |to, f| {
                    to.u64(f.number);
                    to.text(cut(&f.name, MAX_NAME));
                    to.u64(f.size);
                    to.option(f.modified, Writer::u64);
                });
            }
            Deed::Find(words) => {
                to.u8(2);
                to.text(cut(words, MAX_WORDS));
            }
            Deed::FindNext { back } => {
                to.u8(3);
                to.bool(*back);
            }
            Deed::FindSelection => to.u8(5),
            Deed::Print { job, keep, backgrounds, percent } => {
                to.u8(4);
                to.u64(*job);
                to.bool(*keep);
                to.bool(*backgrounds);
                to.u16(*percent);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Deed, Fault> {
        Ok(match from.u8()? {
            0 => Deed::Choose(from.option(Reader::u32)?),
            1 => Deed::Files {
                ask: from.u64()?,
                files: from.list(MAX_FILES, "files", |from| {
                    let (number, name) = (from.u64()?, text(from, MAX_NAME)?);
                    Ok(Picked { number, name, size: from.u64()?, modified: from.option(Reader::u64)? })
                })?,
            },
            2 => Deed::Find(text(from, MAX_WORDS)?),
            3 => Deed::FindNext { back: from.bool()? },
            5 => Deed::FindSelection,
            4 => Deed::Print { job: from.u64()?, keep: from.bool()?, backgrounds: from.bool()?, percent: from.u16()? },
            _ => return Err(Fault::Value("deed")),
        })
    }
}

#[test]
fn words_selected_for_find_are_bounded() {
    let mut out = Writer::default();
    Deed::FindSelection.write(&mut out);
    Favor::FindSelection("x".repeat(MAX_WORDS + 1)).write(&mut out);
    let bytes = out.finish();
    let mut input = Reader::new(&bytes);
    assert!(matches!(Deed::read(&mut input), Ok(Deed::FindSelection)));
    assert!(matches!(Favor::read(&mut input), Ok(Favor::FindSelection(s)) if s.len() == MAX_WORDS));
    input.finish().unwrap();
}

/// Maximum bytes sent to or received from a plain-text Service.
pub const SERVICE_LIMIT: usize = 64 << 10;

/// Selection for a system text service. A reply is valid only for this same selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceText {
    /// Selected plain text.
    pub text: String,
    /// Editable field or editing host, if any.
    pub field: Option<u32>,
    /// Start and end (node, byte offset).
    pub ends: [u32; 4],
}

impl ServiceText {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.text(crate::act::cut(&self.text, SERVICE_LIMIT));
        to.option(self.field, Writer::u32);
        for n in self.ends {
            to.u32(n);
        }
    }
    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Self, Fault> {
        Ok(Self {
            text: from.text(SERVICE_LIMIT, "service selection")?.to_owned(),
            field: from.option(Reader::u32)?,
            ends: [from.u32()?, from.u32()?, from.u32()?, from.u32()?],
        })
    }
}

#[test]
fn oversized_folder_is_an_empty_choice() {
    let files = vec![Picked { number: 1, name: "x".repeat(850), size: 2, modified: Some(3) }; MAX_FILES];
    assert!(Deed::files_fit(&files[..4000]));
    let mut to = Writer::default();
    Deed::Files { ask: 7, files }.write(&mut to);
    assert!(matches!(Deed::read(&mut Reader::new(&to.finish())), Ok(Deed::Files { ask: 7, files }) if files.is_empty()));
}
