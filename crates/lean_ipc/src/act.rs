//! What the user does, on its way to a page process ([`Act`]), and what the
//! page wants from the browser around it ([`Tell`]).
//!
//! An [`Act`] goes with a number, and what the page tells carries the number of
//! the last one. The browser keeps what it sent: where an answer is only "the
//! page did nothing with that", it takes the key or the distance from its own
//! list, not from the page.

use crate::access::{Touch, Words, MAX_WORD};
use crate::address::Address;
use crate::wire::Wire;
use crate::drag::{self, Drag, Start};
use crate::favor::{area_in, area_out, Area, Picked};
use crate::fresh::NewField;
use crate::secret::{Secret, MAX_NAME, MAX_PASSWORD};
use crate::stage::{Do, Film, Playing};
use crate::wire::{Fault, Reader, Writer};

/// Longest address.
pub const MAX_URL: usize = 64 << 10;
/// Longest text that is pasted, copied, typed or evaluated.
pub const MAX_PASTE: usize = 1 << 20;
/// Space for a clipboard item, including base64 for asynchronous requests.
pub const MAX_RICH: usize = crate::frame::MAX_BODY - (128 << 10);
/// Maximum number of files on a single paste.
pub const MAX_PASTED_FILES: usize = 16;
/// A base name and the bytes at the time of paste. Never a path.
pub type PastedFile = (String, std::sync::Arc<[u8]>);

/// Longest title.
pub const MAX_TITLE: usize = 4096;
/// Longest start of a selected text, for the context menu.
pub const MAX_EXCERPT: usize = 1024;
/// Longest title and text of a notification.
pub const MAX_NOTICE: usize = 1024;
/// Those of [`Tell::Permission`] with a long text.
const COPIES: u8 = 3;
const FILES: u8 = 7;
const SHARE: u8 = 10;
/// How many it is for, see `hand.rs` in `lean_window`.
const ASKS: u8 = 25;

fn longest(what: u8) -> usize {
    if what == 19 {
        MAX_RICH
    } else if matches!(what, 22 | 23) {
        128 << 10
    } else if matches!(what, COPIES | FILES | SHARE) {
        MAX_PASTE
    } else {
        MAX_NOTICE
    }
}

/// Shift, control, alt and meta, one bit each.
pub type Mods = u8;

/// A key, as `lean_window::hand` numbers them, and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// Which.
    pub code: u8,
    /// The number of a function key.
    pub f: u8,
    /// The text of one that types.
    pub text: String,
}

/// A single choice for the video that opened the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoAction {
    /// Play or pause.
    Play,
    /// Toggle repetition.
    Loop,
    /// Toggle native controls.
    Controls,
    /// Request the floating window.
    Picture,
}

/// State of the clicked video. The browser judges the source address.
#[derive(Clone, Debug, PartialEq)]
pub struct Video<T> {
    /// Identifies this menu request inside its page.
    pub token: u32,
    /// Address, if available.
    pub source: Option<T>,
    /// Playback is running.
    pub playing: bool,
    /// Repeats at the end.
    pub looping: bool,
    /// Native controls are visible.
    pub controls: bool,
    /// May request a floating window.
    pub picture: bool,
}

impl<T> Video<T> {
    /// Convert or reject the source, preserving the target and state.
    pub fn map<U>(self, f: impl FnOnce(T) -> Option<U>) -> Video<U> {
        Video {
            token: self.token,
            source: self.source.and_then(f),
            playing: self.playing,
            looping: self.looping,
            controls: self.controls,
            picture: self.picture,
        }
    }
}

/// Something the user or the window does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// A browser-checked source reference, source origin, target origin and JSON message.
    WindowMessage(String, String, String, String),
    /// The pointer. `kind`: 0 moved, 1 left, 2 down, 3 up.
    Mouse { kind: u8, button: u8, point: (f32, f32), mods: Mods },
    /// The wheel, while the page listens to it.
    Wheel { point: (f32, f32), delta: (f32, f32), mods: Mods, notched: bool },
    /// A key went down or up.
    Key { key: Key, mods: Mods, down: bool, paste: Option<String> },
    /// An input method composes text.
    Compose { text: String, caret: Option<u32>, done: bool, acts: bool },
    /// The window has scrolled the page to here.
    Scroll(f32, f32),
    /// The tab is in front or not.
    Visible(bool),
    /// The system is in dark mode or not.
    DarkMode(bool),
    /// The user wants less motion or not.
    ReduceMotion(bool),
    /// The window is covered or not.
    Covered(bool),
    /// A script of a test.
    Eval(String),
    /// Whether the text contains this, for a test.
    Contains(String),
    /// The tab is about to leave the page: `beforeunload`.
    Leave,
    /// The history moved to another entry of this document.
    Travel { url: String, state: u32 },
    /// Follow a fragment of the current address.
    Fragment(String),
    /// The answer to [`Tell::Permission`] of this number; `None` if it is refused.
    Permission { number: u32, answer: Option<String> },
    /// One chosen address for this focus.
    FillAddress(u32, Box<Address>),
    /// The user has released this name and password for the field with this number,
    /// see [`Tell::LoginField`].
    Fill { field: u32, name: String, password: Secret },
    /// He has agreed to this new password for the field with this number, see
    /// [`Tell::NewField`].
    FillNew { field: u32, password: Secret },
    /// Someone reads the accessibility tree, or not any more, see [`crate::access`].
    Access(bool),
    /// He does this with the node of this number.
    Touch(u32, Touch),
    /// He writes this into the field of this number in place of what is there, or gives a slider
    /// this value.
    Enter { node: u32, text: String },
    /// A plain-text Service returned a replacement.
    Service(crate::favor::ServiceText, String),
    /// The words of the edited field are checked, or not: [`Tell::Words`].
    Spell(bool),
    /// The user has chosen this for the word at the caret.
    Respell(String),
    /// A choice in the menu of a video.
    Video(u32, VideoAction),
    /// The paste key with text and markup each up to [`MAX_PASTE`], and files up to
    /// [`MAX_RICH`] including text, markup and names.
    Paste {
        key: Key,
        mods: u8,
        text: String,
        html: String,
        files: Vec<PastedFile>,
    },
    /// Something is dragged over the page or dropped there. Files come only with the drop.
    Drag { drag: Drag, mods: Mods, files: Vec<Picked> },
    /// How the user sees the page: how much larger, and where in its window that starts.
    Look { scale: f32, left: f32, top: f32 },
    /// Which block is here in the window: [`Tell::Block`].
    Block(f32, f32),
    /// What the user wants of what plays.
    Stage(Do),
    /// JSON for an extension in the page.
    Extension(String),
    /// The same for the document of a frame.
    ExtensionIn { frame: u32, text: String },
    /// The developer tools show what the page writes to its console, or not any more.
    Watch(bool),
}

/// What a page wants, or says.
#[derive(Clone, Debug, PartialEq)]
pub enum Tell {
    /// Which input it has to see, one bit each.
    Listens(u8),
    /// Its title changed.
    Title(String),
    /// The pointer, and the link under it.
    Hover { cursor: u8, link: Option<String> },
    /// Scroll to here.
    ScrollTo(f32, f32),
    /// It did nothing with the key of this command.
    KeyDefault,
    /// Nor with the wheel of this one.
    WheelDefault,
    /// The clipboard is to get this.
    Clipboard(String),
    /// The same with the markup for it. Each is at most [`MAX_PASTE`] long.
    Copied { text: String, html: String },
    /// The answer to [`Act::Eval`].
    Evaluated(Result<String, String>),
    /// The answer to [`Act::Contains`].
    Contains(bool),
    /// The answer to [`Act::Leave`]: whether the page may be left.
    Leave(bool),
    /// Leave this page. Who leads there, and whether the user has just done
    /// something, is not for the page to say.
    Navigate {
        url: String,
        /// Content type and body of a form sent with POST.
        post: Option<(String, Vec<u8>)>,
        /// A form leads there.
        form: bool,
        new_tab: bool,
        replace: bool,
        /// By `<meta http-equiv=refresh>`.
        refresh: bool,
        /// The document that leads there, see [`crate::frame_want`].
        by: u32,
        /// Suppress the referrer for the new tab. Never grants a permission.
        no_referrer: bool,
    },
    /// Load the page again.
    Reload,
    /// Go back or forward.
    Travel(i32),
    /// The address changed without a load.
    SameDocument { url: String, state: u32, push: bool },
    /// The user has pressed for the context menu, and this is under the pointer.
    Menu {
        /// The address of the link, and of the picture.
        link: Option<String>,
        image: Option<String>,
        /// The video, even if it has no controls.
        video: Option<Video<String>>,
        /// The start of what is selected there.
        selected: String,
        /// It is a field for text, and whether one can type there.
        field: Option<bool>,
        /// The document of all this, see [`crate::frame_want`].
        by: u32,
    },
    /// The page wants something that needs a word of the user. `what`: 0 the text on the
    /// clipboard, 1 to show notifications, 2 to show this one, 3 to put `body` on the
    /// clipboard, which is at most [`MAX_PASTE`] long. 18 and 19 read and write a rich item.
    /// 20 closes a notification and 21 requests picture-in-picture from the menu.
    /// 22 and 23 create and get a public key credential, and 24 cancels the request.
    Permission { number: u32, what: u8, title: String, body: String },
    /// Address sent by a form.
    Address(Box<Address>),
    /// A field for a postal address.
    AddressField(Option<Field>),
    /// A name and a password were sent somewhere. For which site is not for the page
    /// to say.
    Login { name: String, password: Secret },
    /// The user is in a field of a login form, or not any more. The number names it.
    LoginField(Option<Field>),
    /// The same for a field for a new password. Both come from one row of numbers.
    NewField(Option<Box<NewField>>),
    /// The words of the field that the user has just edited, or that they are others now.
    Words(Option<Words>),
    /// The user begins to drag something of the page.
    Drag(Start),
    /// What the document under a drag would do with it, in one bit of [`Drag::allowed`] or
    /// none; and whether it was dropped there.
    DragTold { effect: u8, dropped: bool },
    /// The user follows a link that another program opens, in the document `by`.
    Outside { url: String, by: u32 },
    /// The answer to [`Act::Block`]: where that is in the window.
    Block(Option<Area>),
    /// What it plays, or nothing any more.
    Playing(Option<Playing>),
    /// The next picture of the film in the small window.
    Film(Film),
    /// JSON from an extension in the page.
    Extension(String),
    /// The same from the document of a frame, which is in `parent`. `gone`: there is none, or
    /// nothing of an extension in it.
    ExtensionIn { frame: u32, parent: u32, document: u32, gone: bool, text: String },
    /// A line of the console, while that is shown.
    Console(String),
}

/// A field that a saved login could go into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Field {
    /// Its number, another one each time the user comes to such a field.
    pub number: u32,
    /// Where it is, on the page or, if `fixed`, in the window (CSS px).
    pub area: Area,
    /// It does not scroll.
    pub fixed: bool,
    /// The user has come there by a click or Tab, and not script for him.
    pub led: bool,
}

/// The start of a text, not longer than so many bytes.
pub fn cut(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

fn text(from: &mut Reader<'_>, max: usize) -> Result<String, Fault> {
    from.text(max, "text").map(str::to_owned)
}

fn secret(from: &mut Reader<'_>) -> Result<Secret, Fault> {
    from.text(MAX_PASSWORD, "password").map(Secret::new)
}

fn point(to: &mut Writer, p: (f32, f32)) {
    to.f32(p.0);
    to.f32(p.1);
}

fn read_point(from: &mut Reader<'_>) -> Result<(f32, f32), Fault> {
    Ok((from.f32()?, from.f32()?))
}

impl Act {
    /// Longest body.
    pub const MAX: usize = MAX_RICH + MAX_TITLE + 512;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Act::Mouse { kind, button, point: at, mods } => {
                to.u8(0);
                to.u8(*kind);
                to.u8(*button);
                point(to, *at);
                to.u8(*mods);
            }
            Act::Wheel { point: at, delta, mods, notched } => {
                to.u8(1);
                point(to, *at);
                point(to, *delta);
                to.u8(*mods);
                to.bool(*notched);
            }
            Act::Key { key, mods, down, paste } => {
                to.u8(2);
                to.u8(key.code);
                to.u8(key.f);
                to.text(cut(&key.text, MAX_TITLE));
                to.u8(*mods);
                to.bool(*down);
                to.option(paste.as_deref(), |to, p| to.text(cut(p, MAX_PASTE)));
            }
            Act::Compose { text, caret, done, acts } => {
                to.u8(3);
                to.text(cut(text, MAX_PASTE));
                to.option(*caret, Writer::u32);
                to.bool(*done);
                to.bool(*acts);
            }
            Act::Scroll(x, y) => {
                to.u8(4);
                point(to, (*x, *y));
            }
            Act::Visible(on) => {
                to.u8(5);
                to.bool(*on);
            }
            Act::WindowMessage(key, origin, target, data) => {
                to.u8(94);
                for field in [key, origin, target, data] {
                    to.text(field);
                }
            }
            Act::DarkMode(on) => {
                to.u8(6);
                to.bool(*on);
            }
            Act::ReduceMotion(on) => {
                to.u8(7);
                to.bool(*on);
            }
            Act::Covered(on) => {
                to.u8(8);
                to.bool(*on);
            }
            Act::Eval(source) => {
                to.u8(9);
                to.text(cut(source, MAX_PASTE));
            }
            Act::Contains(what) => {
                to.u8(10);
                to.text(cut(what, MAX_PASTE));
            }
            Act::Leave => to.u8(11),
            Act::Travel { url, state } => {
                to.u8(12);
                to.text(cut(url, MAX_URL));
                to.u32(*state);
            }
            Act::Fragment(fragment) => {
                to.u8(13);
                to.text(cut(fragment, MAX_URL));
            }
            Act::Permission { number, answer } => {
                to.u8(15);
                to.u32(*number);
                to.option(answer.as_deref(), |to, a| to.text(cut(a, MAX_RICH)));
            }
            // Those that are too long are not sent; see `lean_window::hand`.
            Act::Fill { field, name, password } => {
                to.u8(14);
                to.u32(*field);
                to.text(name);
                to.text(password.expose());
            }
            Act::FillAddress(field, address) => {
                to.u8(84);
                to.u32(*field);
                address.write(to);
            }
            Act::FillNew { field, password } => {
                to.u8(60);
                to.u32(*field);
                to.text(password.expose());
            }
            Act::Access(on) => {
                to.u8(40);
                to.bool(*on);
            }
            Act::Touch(node, touch) => {
                to.u8(41);
                to.u32(*node);
                touch.write(to);
            }
            // One that is too long is not sent.
            Act::Enter { node, text } => {
                to.u8(75);
                to.u32(*node);
                to.text(cut(text, MAX_PASTE));
            }
            Act::Service(old, text) => {
                to.u8(93);
                old.write(to);
                to.text(cut(text, crate::favor::SERVICE_LIMIT));
            }
            Act::Spell(on) => {
                to.u8(42);
                to.bool(*on);
            }
            Act::Video(token, action) => {
                to.u8(83);
                to.u32(*token);
                to.u8(*action as u8);
            }
            Act::Respell(word) => {
                to.u8(43);
                to.text(cut(word, MAX_WORD));
            }
            Act::Paste {
                key,
                mods,
                text,
                html,
                files,
            } => {
                to.u8(44);
                to.u8(key.code);
                to.u8(key.f);
                to.text(cut(&key.text, MAX_TITLE));
                to.u8(*mods);
                let text = cut(text, MAX_PASTE);
                to.text(text);
                // A part of it would be something else.
                let html = if html.len() <= MAX_PASTE {
                    html.as_str()
                } else {
                    ""
                };
                to.text(html);
                let mut left = MAX_RICH - text.len() - html.len();
                let fits = files.len() <= MAX_PASTED_FILES
                    && files.iter().all(|(name, data)| {
                        if name.len() > MAX_TITLE || name.len().saturating_add(data.len()) > left {
                            return false;
                        }
                        left -= name.len() + data.len();
                        true
                    });
                to.u8(if fits { files.len() as u8 } else { 0 });
                if fits {
                    for (name, data) in files {
                        to.text(name);
                        to.bytes(data);
                    }
                }
            }
            Act::Drag { drag, mods, files } => {
                to.u8(50);
                drag.write(to);
                to.u8(*mods);
                drag::files_out(to, files);
            }
            Act::Look { scale, left, top } => {
                to.u8(45);
                to.f32(*scale);
                point(to, (*left, *top));
            }
            Act::Block(x, y) => {
                to.u8(46);
                point(to, (*x, *y));
            }
            Act::Stage(what) => {
                to.u8(70);
                what.write(to);
            }
            Act::Extension(words) => {
                to.u8(80);
                to.text(cut(words, MAX_PASTE));
            }
            Act::ExtensionIn { frame, text } => {
                to.u8(82);
                to.u32(*frame);
                to.text(cut(text, MAX_PASTE));
            }
            Act::Watch(on) => {
                to.u8(81);
                to.bool(*on);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Act, Fault> {
        Ok(match from.u8()? {
            0 => Act::Mouse { kind: from.u8()?, button: from.u8()?, point: read_point(from)?, mods: from.u8()? },
            1 => Act::Wheel { point: read_point(from)?, delta: read_point(from)?, mods: from.u8()?, notched: from.bool()? },
            2 => Act::Key {
                key: Key { code: from.u8()?, f: from.u8()?, text: text(from, MAX_TITLE)? },
                mods: from.u8()?,
                down: from.bool()?,
                paste: from.option(|from| text(from, MAX_PASTE))?,
            },
            3 => Act::Compose { text: text(from, MAX_PASTE)?, caret: from.option(Reader::u32)?, done: from.bool()?, acts: from.bool()? },
            4 => {
                let (x, y) = read_point(from)?;
                Act::Scroll(x, y)
            }
            5 => Act::Visible(from.bool()?),
            94 => Act::WindowMessage(text(from, 32)?, text(from, MAX_URL)?, text(from, MAX_URL)?, text(from, 16384)?),
            6 => Act::DarkMode(from.bool()?),
            7 => Act::ReduceMotion(from.bool()?),
            8 => Act::Covered(from.bool()?),
            9 => Act::Eval(text(from, MAX_PASTE)?),
            10 => Act::Contains(text(from, MAX_PASTE)?),
            11 => Act::Leave,
            12 => Act::Travel { url: text(from, MAX_URL)?, state: from.u32()? },
            13 => Act::Fragment(text(from, MAX_URL)?),
            15 => Act::Permission { number: from.u32()?, answer: from.option(|from| text(from, MAX_RICH))? },
            14 => Act::Fill { field: from.u32()?, name: text(from, MAX_NAME)?, password: secret(from)? },
            84 => Act::FillAddress(from.u32()?, Box::new(Address::read(from)?)),
            60 => Act::FillNew { field: from.u32()?, password: secret(from)? },
            40 => Act::Access(from.bool()?),
            41 => Act::Touch(from.u32()?, Touch::read(from)?),
            75 => Act::Enter { node: from.u32()?, text: text(from, MAX_PASTE)? },
            93 => Act::Service(crate::favor::ServiceText::read(from)?, text(from, crate::favor::SERVICE_LIMIT)?),
            42 => Act::Spell(from.bool()?),
            83 => Act::Video(
                from.u32()?,
                match from.u8()? {
                    0 => VideoAction::Play,
                    1 => VideoAction::Loop,
                    2 => VideoAction::Controls,
                    3 => VideoAction::Picture,
                    _ => return Err(Fault::Value("video action")),
                },
            ),
            43 => Act::Respell(text(from, MAX_WORD)?),
            44 => {
                let key = Key { code: from.u8()?, f: from.u8()?, text: text(from, MAX_TITLE)? };
                let (mods, words) = (from.u8()?, text(from, MAX_PASTE)?);
                let html = text(from, MAX_PASTE)?;
                let count = usize::from(from.u8()?);
                if count > MAX_PASTED_FILES {
                    return Err(Fault::Value("clipboard files"));
                }
                let mut files = Vec::with_capacity(count);
                let mut left = MAX_RICH - words.len() - html.len();
                for _ in 0..count {
                    let name = text(from, left.min(MAX_TITLE))?;
                    if name.is_empty() || name.contains(['/', '\0']) {
                        return Err(Fault::Value("clipboard name"));
                    }
                    left -= name.len();
                    let bytes = from.bytes(left, "clipboard file")?;
                    left -= bytes.len();
                    files.push((name, bytes.into()));
                }
                Act::Paste {
                    key,
                    mods,
                    text: words,
                    html,
                    files,
                }
            }
            50 => Act::Drag { drag: Drag::read(from)?, mods: from.u8()?, files: drag::files_in(from)? },
            45 => {
                let (scale, (left, top)) = (from.f32()?, read_point(from)?);
                Act::Look { scale, left, top }
            }
            46 => {
                let (x, y) = read_point(from)?;
                Act::Block(x, y)
            }
            70 => Act::Stage(Do::read(from)?),
            80 => Act::Extension(text(from, MAX_PASTE)?),
            81 => Act::Watch(from.bool()?),
            82 => Act::ExtensionIn { frame: from.u32()?, text: text(from, MAX_PASTE)? },
            _ => return Err(Fault::Value("act")),
        })
    }
}

impl Tell {
    /// Longest body.
    pub const MAX: usize = MAX_RICH + MAX_URL + 2 * MAX_TITLE;

    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Tell::Listens(bits) => {
                to.u8(0);
                to.u8(*bits);
            }
            Tell::Title(title) => {
                to.u8(1);
                to.text(cut(title, MAX_TITLE));
            }
            Tell::Hover { cursor, link } => {
                to.u8(2);
                to.u8(*cursor);
                // A longer link is not shown at all.
                to.option(link.as_deref().filter(|l| l.len() <= MAX_URL), Writer::text);
            }
            Tell::ScrollTo(x, y) => {
                to.u8(3);
                point(to, (*x, *y));
            }
            Tell::KeyDefault => to.u8(4),
            Tell::WheelDefault => to.u8(5),
            Tell::Clipboard(copied) => {
                to.u8(6);
                to.text(cut(copied, MAX_PASTE));
            }
            Tell::Copied { text, html } => {
                to.u8(44);
                let text = cut(text, MAX_PASTE);
                to.text(text);
                to.text(if html.len() <= MAX_PASTE {
                    html.as_str()
                } else {
                    ""
                });
            }
            Tell::Evaluated(result) => {
                to.u8(7);
                to.bool(result.is_ok());
                to.text(cut(match result { Ok(v) | Err(v) => v }, MAX_PASTE));
            }
            Tell::Contains(yes) => {
                to.u8(8);
                to.bool(*yes);
            }
            Tell::Leave(yes) => {
                to.u8(9);
                to.bool(*yes);
            }
            // Addresses and bodies that are too long are not sent at all; see
            // `lean_window::hand`.
            Tell::Navigate { url, post, form, new_tab, replace, refresh, by, no_referrer } => {
                to.u8(10);
                to.text(url);
                to.option(post.as_ref(), |to, (kind, body)| {
                    to.text(kind);
                    to.bytes(body);
                });
                to.bool(*form);
                to.bool(*new_tab);
                to.bool(*replace);
                to.bool(*refresh);
                to.u32(*by);
                to.bool(*no_referrer);
            }
            Tell::Reload => to.u8(11),
            Tell::Travel(delta) => {
                to.u8(12);
                to.i32(*delta);
            }
            Tell::SameDocument { url, state, push } => {
                to.u8(13);
                to.text(url);
                to.u32(*state);
                to.bool(*push);
            }
            Tell::Menu {
                link,
                image,
                video,
                selected,
                field,
                by,
            } => {
                to.u8(14);
                for url in [link, image] {
                    to.option(url.as_deref().filter(|u| u.len() <= MAX_URL), Writer::text);
                }
                to.option(video.as_ref(), |to, v| {
                    to.u32(v.token);
                    to.option(
                        v.source.as_deref().filter(|s| s.len() <= MAX_URL),
                        Writer::text,
                    );
                    for on in [v.playing, v.looping, v.controls, v.picture] {
                        to.bool(on);
                    }
                });
                to.text(cut(selected, MAX_EXCERPT));
                to.option(*field, Writer::bool);
                to.u32(*by);
            }
            Tell::Permission { number, what, title, body } => {
                to.u8(17);
                to.u32(*number);
                to.u8(*what);
                to.text(cut(title, MAX_NOTICE));
                to.text(cut(body, longest(*what)));
            }
            Tell::Login { name, password } => {
                to.u8(15);
                to.text(name);
                to.text(password.expose());
            }
            Tell::Address(address) => {
                to.u8(84);
                address.write(to);
            }
            Tell::LoginField(field) | Tell::AddressField(field) => {
                to.u8(if matches!(self, Tell::AddressField(_)) { 85 } else { 16 });
                to.option(field.as_ref(), |to, f| {
                    to.u32(f.number);
                    area_out(to, &f.area);
                    to.bool(f.fixed);
                    to.bool(f.led);
                });
            }
            Tell::NewField(field) => {
                to.u8(60);
                to.option(field.as_deref(), |to, f| f.write(to));
            }
            Tell::Words(words) => {
                to.u8(40);
                to.option(words.as_ref(), |to, w| w.write(to));
            }
            Tell::Drag(start) => {
                to.u8(50);
                start.write(to);
            }
            Tell::DragTold { effect, dropped } => {
                to.u8(51);
                to.u8(*effect);
                to.bool(*dropped);
            }
            Tell::Outside { url, by } => {
                to.u8(52);
                to.text(cut(url, MAX_URL));
                to.u32(*by);
            }
            Tell::Playing(playing) => {
                to.u8(70);
                to.option(playing.as_ref(), |to, p| p.write(to));
            }
            Tell::Film(film) => {
                to.u8(71);
                film.write(to);
            }
            Tell::Block(area) => {
                to.u8(45);
                to.option(area.as_ref(), area_out);
            }
            Tell::Extension(words) => {
                to.u8(80);
                to.text(cut(words, MAX_PASTE));
            }
            Tell::ExtensionIn { frame, parent, document, gone, text } => {
                to.u8(82);
                to.u32(*frame);
                to.u32(*parent);
                to.u32(*document);
                to.bool(*gone);
                to.text(cut(text, MAX_PASTE));
            }
            Tell::Console(line) => {
                to.u8(81);
                to.text(cut(line, MAX_TITLE));
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Tell, Fault> {
        Ok(match from.u8()? {
            0 => Tell::Listens(from.u8()?),
            1 => Tell::Title(text(from, MAX_TITLE)?),
            2 => Tell::Hover { cursor: from.u8()?, link: from.option(|from| text(from, MAX_URL))? },
            3 => {
                let (x, y) = read_point(from)?;
                Tell::ScrollTo(x, y)
            }
            4 => Tell::KeyDefault,
            5 => Tell::WheelDefault,
            6 => Tell::Clipboard(text(from, MAX_PASTE)?),
            44 => {
                let copied = text(from, MAX_PASTE)?;
                let html = text(from, MAX_PASTE)?;
                Tell::Copied { text: copied, html }
            }
            7 => {
                let ok = from.bool()?;
                let v = text(from, MAX_PASTE)?;
                Tell::Evaluated(if ok { Ok(v) } else { Err(v) })
            }
            8 => Tell::Contains(from.bool()?),
            9 => Tell::Leave(from.bool()?),
            10 => Tell::Navigate {
                url: text(from, MAX_URL)?,
                post: from.option(|from| Ok((text(from, MAX_TITLE)?, from.bytes(MAX_PASTE, "form")?.to_vec())))?,
                form: from.bool()?,
                new_tab: from.bool()?,
                replace: from.bool()?,
                refresh: from.bool()?,
                by: from.u32()?,
                no_referrer: from.bool()?,
            },
            11 => Tell::Reload,
            12 => Tell::Travel(from.i32()?),
            13 => Tell::SameDocument { url: text(from, MAX_URL)?, state: from.u32()?, push: from.bool()? },
            14 => Tell::Menu {
                link: from.option(|from| text(from, MAX_URL))?,
                image: from.option(|from| text(from, MAX_URL))?,
                video: from.option(|from| {
                    Ok(Video {
                        token: from.u32()?,
                        source: from.option(|from| text(from, MAX_URL))?,
                        playing: from.bool()?,
                        looping: from.bool()?,
                        controls: from.bool()?,
                        picture: from.bool()?,
                    })
                })?,
                selected: text(from, MAX_EXCERPT)?,
                field: from.option(Reader::bool)?,
                by: from.u32()?,
            },
            17 => {
                let (number, what) = (from.u32()?, from.u8()?);
                if what >= ASKS {
                    return Err(Fault::Value("permission"));
                }
                Tell::Permission { number, what, title: text(from, MAX_NOTICE)?, body: text(from, longest(what))? }
            }
            15 => Tell::Login { name: text(from, MAX_NAME)?, password: secret(from)? },
            84 => Tell::Address(Box::new(Address::read(from)?)),
            tag @ (16 | 85) => {
                let field = from.option(|from| Ok(Field { number: from.u32()?, area: area_in(from)?, fixed: from.bool()?, led: from.bool()? }))?;
                if tag == 85 { Tell::AddressField(field) } else { Tell::LoginField(field) }
            }
            60 => Tell::NewField(from.option(|from| NewField::read(from).map(Box::new))?),
            40 => Tell::Words(from.option(Words::read)?),
            50 => Tell::Drag(Start::read(from)?),
            51 => Tell::DragTold { effect: from.u8()?, dropped: from.bool()? },
            52 => Tell::Outside { url: text(from, MAX_URL)?, by: from.u32()? },
            45 => Tell::Block(from.option(area_in)?),
            70 => Tell::Playing(from.option(Playing::read)?),
            71 => Tell::Film(Film::read(from)?),
            80 => Tell::Extension(text(from, MAX_PASTE)?),
            81 => Tell::Console(text(from, MAX_TITLE)?),
            82 => Tell::ExtensionIn { frame: from.u32()?, parent: from.u32()?, document: from.u32()?, gone: from.bool()?, text: text(from, MAX_PASTE)? },
            _ => return Err(Fault::Value("what a page tells")),
        })
    }
}

#[test]
fn webauthn_options_and_cancel_round_trip() {
    for what in 22..=24 {
        let body = if what == 24 { String::new() } else { "A".repeat(128 << 10) };
        let request = Tell::Permission { number: 42, what, title: String::new(), body };
        let mut writer = Writer::default();
        request.write(&mut writer);
        let wire = writer.finish();
        let mut reader = Reader::new(&wire);
        assert_eq!(Tell::read(&mut reader).unwrap(), request);
        reader.finish().unwrap();
    }
}
