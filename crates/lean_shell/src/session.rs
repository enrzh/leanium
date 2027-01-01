//! A live page: a document whose scripts keep running, that answers input and
//! says when it looks different.
//!
//! A [`PageSession`] belongs to one thread, the page thread; none of its parts
//! can leave it. The owner feeds it [`Command`]s, calls [`PageSession::run`]
//! when [`PageSession::wake_at`] says so, and once per frame
//! [`PageSession::refresh`], which brings styles and layout up to date and
//! tells whether there is something new to paint. What the browser around the
//! page has to do comes back as [`Update`]s.
//!
//! ```text
//! input, timers, network, animation frames -> script, default actions
//!        -> changes of the document -> restyle -> layout -> new generation
//! ```
//!
//! The document is shown as soon as its first style sheets are here and there
//! is something in it; the rest is parsed in [`PageSession::run`]. Until then
//! layouts are spaced out, see [`Pace`].
//!
//! Any number of tasks between two frames cost one style and layout pass, and
//! none if nothing visible has changed.
//!
//! `lean_js` offers no hooks for typed input events, navigation and history
//! yet. `session/bridge.js` adds them; see there.

mod again;
mod asks;
mod clicked;
mod driver;
mod edit;
mod find;
/// Text batches for on-device translation by the window.
pub mod translation;
pub(crate) mod files;
pub(crate) mod forms;
mod framed;
mod handed;
mod frames;
mod freeze;
mod glide;
mod print;
pub use print::{Sheet, Sheets, MOST_BYTES as MOST_SHEET_BYTES};
mod icon;
mod highlight;
mod hit;
mod input;
pub(crate) use input::content_box;
mod keys;
mod layers;
mod made;
mod moves;
mod order;
mod outside;
mod paper;
mod play;
mod presence;
mod screen;
mod sheets;
mod stage;
mod states;
mod transition;
mod undo;
pub(crate) mod view;
pub use view::{window_is_popup, window_restrictions};
mod worlds;
mod whole;
pub use whole::{PageBody, Whole};
pub use worlds::FrameSaid;
pub use crate::arrive::{supply, Supplied, Supply};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_ipc::access::{Touch, Tree, Words};
use lean_ipc::secret::Secret;
use lean_js::{Activity, BroadcastGroup, DomView, InterruptHandle, Listening, MutationRecord, Mutations, PerformanceRecord, ScrollAlign, Waker};
use lean_layout::{Change, LayoutResult};
use lean_mem::MemoryPressure;
use lean_net::{AddressSpace, CacheMode, Client, MemoryCookieJar};
use lean_paint::{unpack_font, FontContext, ImageStore, Point, Rect};
use lean_style::{Damage, Display, ElementStates, FontFace, StyleChange, StyleContext, StyleMap, Url};

pub(crate) use driver::drive;
pub use edit::{Motion, TextEdit};
pub use files::{PickedFile, FOR_HANDLE};
pub use handed::read_handed_through;
pub use forms::FormBody;
pub use freeze::{FormValue, Hold};
pub use input::{Login, LoginField, Menu, NewPassword, MouseKind, Overlay, Popup};
pub use keys::{Key, Mods};
pub use layers::{Moved, Piece};
pub(crate) use find::fold;
pub use find::Found;
pub use screen::{told as screen_told, FullscreenAnswer, FullscreenAsk, FullscreenName};
pub use lean_style::Cursor;

use crate::arrive::{Ask, Incoming, Kind};
use crate::clock::Clock;
use crate::download::{Answer, Save};
use crate::feed::Edits;
use crate::engine::Js;
use crate::frames::{end_guests, Inline, Launch, Seat};
use crate::fonts;
use crate::canvas::SharedCanvases;
use crate::images::{self, asset_fetcher, face_job, image_job, Asset, AssetFetcher, Body};
use crate::incremental::{for_layout, Look, MANY_CHANGES};
use crate::codestore::SiteCode;
use crate::options::{Budget, LoadOptions, Viewport};
use crate::page::{PageError, PendingFont, ResourceError};
use crate::paper_text::Texts;
use crate::pictures;
use crate::places::Scrolls;
use crate::pool::Wake;
use crate::relief::Reliever;
use crate::script_host::{too_deep, Services, ShellHost};
use crate::scripts::live::Live;
use crate::scripts::loading::{Advance, Loading, Start};
use crate::scripts::{DriverInput, Step};
use crate::security::{
    document_of, Ahead, Embedding, Initiator, PageSecurity, Policy, ReferrerPolicy, ScriptContext, SubresourceRequest,
};
use crate::shadow::{above, around, below, is_connected as connected, walk_shown};
use crate::svg::Drawings;
use crate::urls::parse_input_url;
use crate::warm::{EarlyFonts, Known};
use states::States;
use view::{Images, LiveHost, View};

/// Script tasks run for about this long before the page looks at its input
/// and paints. A single task may take longer.
const SLICE: Duration = Duration::from_millis(8);
/// How often a hidden page is asked whether it still has a lock of `navigator.locks`.
const LOCKED: Duration = Duration::from_secs(5);
/// Threads that fetch for a page that is loaded.
const IDLE_WORKERS: usize = 2;
/// Parallel requests for images and fonts.
const ASSET_WORKERS: usize = 9;
/// Fonts that arrive within this time are shown together.
const FONT_ROUND: Duration = Duration::from_millis(100);
/// Once there is something to show, the first frame waits this long for the
/// rest of the document and the scripts in it, or this long if there is always
/// something to do meanwhile.
const FIRST_PATIENCE: Duration = Duration::from_millis(15);
const BUSY_PATIENCE: Duration = Duration::from_millis(300);
/// The first frame waits this long for fonts whose text may not be seen in another one.
const FONT_PATIENCE: Duration = Duration::from_millis(100);
/// The same if the URL names a place that is not there yet.
const PLACE_PATIENCE: Duration = Duration::from_millis(2000);
/// Time between two layouts of a document that is still arriving. It doubles
/// from one to the other, so their number is bounded; and layout takes no more
/// than a tenth of the time.
const PACE: (Duration, Duration) = (Duration::from_millis(100), Duration::from_millis(1000));

#[doc(hidden)]
/// How a live page behaves.
#[derive(Clone, Debug)]
pub struct SessionOptions {
    /// Limits and viewport of the load. `scripts.budget` limits a single task:
    /// one that takes longer than half of it is stopped.
    pub load: LoadOptions,
    /// Least time between two rounds of timers while the page is hidden.
    pub hidden_interval: Duration,
    /// A page hidden for this long is frozen: no timers, no network. If it is
    /// in the middle of something ([`PageSession::can_freeze`]), after twice the
    /// time, and not at all while it holds a lock that other tabs may wait for.
    pub freeze_after: Duration,
    /// The first frame waits this long for images and fonts.
    pub image_patience: Duration,
    /// Lets `document.cookie` read and write this jar, which should be the one
    /// the client was configured with. See
    /// [`PageLoader::with_script_cookies`](crate::PageLoader::with_script_cookies).
    pub script_cookies: Option<Arc<MemoryCookieJar>>,
    /// Pages that hear each other on `BroadcastChannel`s if they have the same
    /// origin. Options that are cloned for every page of a profile share it.
    pub group: BroadcastGroup,
    /// Those of [`Navigation::refreshes`]. Set with the document.
    pub refreshes: u32,
    /// CSS animations and transitions take place. Without, they are as if there
    /// were none.
    pub animations: bool,
    /// The user wants less motion, as pages see it in
    /// `prefers-reduced-motion`. [`Command::ReduceMotion`] tells of changes.
    pub reduced_motion: bool,
    /// The system is in dark mode, as pages see it in `prefers-color-scheme`.
    /// [`Command::DarkMode`] tells of changes.
    pub dark: bool,
    /// Someone shows the page and says when, with [`PageSession::painted`]:
    /// `first-paint` and `first-contentful-paint` wait for that. Otherwise they
    /// are reported with the first layout.
    pub painted_is_told: bool,
    /// Whether the page may show notifications. Set with the document, as it goes by the
    /// origin; frames may not in any case.
    pub notifications: lean_js::Permission,
    /// What extensions have to do with the page. Set with the document; frames have none.
    pub world: Option<Arc<World>>,
}

/// What extensions have to do with a page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct World {
    /// It is a page of the extension itself, and `text` says of which. Otherwise that has the
    /// scripts that run in a page, each extension in a world of its own.
    pub own: bool,
    /// JSON for `world.js`.
    pub text: String,
}

impl Default for SessionOptions {
    fn default() -> Self {
        let mut load = LoadOptions::default();
        load.scripts.budget = Duration::from_secs(10);
        SessionOptions {
            load,
            hidden_interval: Duration::from_secs(1),
            freeze_after: Duration::from_secs(300),
            image_patience: Duration::from_millis(4),
            script_cookies: None,
            group: BroadcastGroup::default(),
            refreshes: 0,
            animations: true,
            reduced_motion: false,
            dark: false,
            painted_is_told: false,
            notifications: lean_js::Permission::Denied,
            world: None,
        }
    }
}

impl Command {
    /// Whether the user has done something that shows a will of his own, so that
    /// script may open a window for it. Escape is for getting rid of things.
    pub(crate) fn is_activation(&self) -> bool {
        match self {
            Command::Mouse { kind, .. } => matches!(kind, MouseKind::Down(_)),
            Command::Paste { .. } => true,
            Command::Drag { drag, .. } => drag.step == lean_ipc::drag::Step::Drop,
            Command::Key { key, down, .. } => *down && *key != Key::Escape && !key.is_modifier(),
            Command::Compose { acts, .. } => *acts,
            Command::Touch(_, touch) => matches!(touch, Touch::Press | Touch::More | Touch::Less),
            Command::Enter(..) => true,
            Command::Respell(_) | Command::Video(..) => true,
            _ => false,
        }
    }

    /// Whether the keyboard may be elsewhere after it: a press, and Tab.
    pub fn moves_keyboard(&self) -> bool {
        matches!(self, Command::Mouse { kind: MouseKind::Down(_), .. } | Command::Key { key: Key::Tab, down: true, .. })
    }
}

/// Where to go.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Navigation {
    /// The URL, with its fragment.
    pub url: String,
    /// The body of a form sent with POST.
    pub post: Option<FormBody>,
    /// The page that leads there; `None` if the user asked for it. See
    /// [`LoadOptions::initiator`].
    pub initiator: Option<Initiator>,
    /// How the cache is used if not in the ordinary way; see
    /// [`LoadOptions::cache_mode`].
    pub cache_mode: CacheMode,
    /// It is to be saved as a file, whatever it is; with the name that the
    /// `download` attribute of a link proposes, which may be empty.
    pub download: Option<String>,
    /// When the user did what leads there, if that was just before. A page may
    /// start one download for each.
    pub touched: Option<Instant>,
    /// How many pages in a row have led here by `<meta http-equiv=refresh>`,
    /// without the user having done anything in them.
    pub refreshes: u32,
    /// The user has typed a host alone, and `https` in front of it is a guess.
    pub guessed: bool,
}

impl Navigation {
    /// Opens an address, as typed: nobody leads there.
    pub fn to(url: impl Into<String>) -> Self {
        Navigation { url: url.into(), ..Navigation::default() }
    }
}

/// Ends a session from another thread, also in the middle of a script.
#[derive(Clone, Default)]
pub struct Cancel(Arc<(AtomicBool, Mutex<Option<InterruptHandle>>)>);

impl Cancel {
    /// Stops a running script for good.
    pub fn cancel(&self) {
        self.0 .0.store(true, Ordering::SeqCst);
        if let Some(handle) = &*self.0 .1.lock().unwrap_or_else(|e| e.into_inner()) {
            handle.interrupt();
        }
    }

    /// Whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.0 .0.load(Ordering::SeqCst)
    }

    fn arm(&self, handle: InterruptHandle) {
        let mut slot = self.0 .1.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            handle.interrupt();
        }
        *slot = Some(handle);
    }
}

/// Operations on a validated local accessibility reference.
#[derive(PartialEq, Eq)]
pub enum AgentAction {
    /// Activate a button, link or checkbox.
    Press,
    /// Focus a sample control.
    Focus,
    /// Short synthetic text for explicitly marked plain fields.
    Fill(String),
}

/// What the page is told. Points and lengths are CSS px; points are relative
/// to the viewport.
#[derive(Clone, Debug)]
pub enum Command {
    /// A browser-checked source reference, source origin, target origin and JSON message.
    WindowMessage(String, String, String, String),
    /// The user sees the page magnified: so much larger, and from this place of its window
    /// on. That is what `visualViewport` tells.
    Look {
        /// From 1 on.
        scale: f32,
        /// CSS px that are not seen at the left.
        left: f32,
        /// The same above.
        top: f32,
    },
    /// Which block of text or picture is here: answered with [`Update::Block`].
    Block((f32, f32)),
    /// Whether the user wants less motion.
    ReduceMotion(bool),
    /// Whether the system is in dark mode.
    DarkMode(bool),
    /// The window is minimized or covered, or not any more.
    Covered(bool),
    /// The pointer moved or a button changed.
    Mouse {
        /// What happened.
        kind: MouseKind,
        /// Where.
        point: (f32, f32),
        /// Modifier keys.
        mods: Mods,
    },
    /// The wheel or a trackpad moved while the page listens to that. The page
    /// answers with [`Update::WheelDefault`] unless it handles the event.
    Wheel {
        /// Where the pointer is.
        point: (f32, f32),
        /// Distance; positive is further down the page.
        delta: (f32, f32),
        /// Modifier keys.
        mods: Mods,
        /// From a wheel with notches. Passed back.
        notched: bool,
    },
    /// A key went down or, with `down` off, up.
    Key {
        /// The key.
        key: Key,
        /// Modifier keys.
        mods: Mods,
        /// Down or up.
        down: bool,
        /// The clipboard, if the key pastes.
        paste: Option<String>,
    },
    /// An input method composes text in the focused field.
    Compose {
        /// The text so far, in place of the last one; at the end, what it has
        /// become.
        text: String,
        /// Where the caret is in it, in bytes; at its end for `None`.
        caret: Option<usize>,
        /// That was all.
        done: bool,
        /// The user has just put in text, as with a key: it is not the end of a
        /// composition, or its text once more.
        acts: bool,
    },
    /// An entry of the list in [`Update::Popup`] was chosen, or the list was
    /// closed.
    Choose(Option<usize>),
    /// The user has chosen files for [`Update::Files`], or none. With [`FOR_HANDLE`] in the
    /// number it is the one file that script wants to read by its handle.
    Files {
        /// Its number.
        ask: u64,
        /// Where they are.
        paths: Vec<PathBuf>,
    },
    /// The same with files that were looked at before, or that are only known by
    /// a number, see [`PickedFile::handed`].
    Handed {
        /// Its number.
        ask: u64,
        /// The files.
        files: Vec<PickedFile>,
    },
    /// The answer to [`Update::Fullscreen`], or the end of it.
    Fullscreen(FullscreenAnswer),
    /// The page was scrolled to this offset.
    Scroll(f32, f32),
    /// The window has another size.
    Resize(Viewport),
    /// The tab was brought to the front or sent to the back.
    Visible(bool),
    /// Freezes the page now if it is hidden.
    Freeze,
    /// The history moved to another entry of this document.
    Travel {
        /// Its URL.
        url: String,
        /// Its number, from [`Update::SameDocument`]; 0 is the first entry.
        state: u32,
    },
    /// Follow a fragment of the current URL, as a link would.
    Fragment(String),
    /// Runs a script and answers with [`Update::Evaluated`].
    Eval(String),
    /// JSON for an extension in the page, see `world.js`.
    Extension(String),
    /// The same for the document of a frame, by its number, see [`FrameSaid`].
    ExtensionIn {
        /// Its number.
        frame: u32,
        /// JSON.
        text: String,
    },
    /// Somebody reads [`Update::Console`], or not any more. A page in a process of its own
    /// sends that only then; the session does the same in any case.
    Watch(bool),
    /// The user looks for a text: [`Update::Found`]. With an empty one the
    /// search ends. The page learns nothing of it.
    Find(String),
    /// Read the selection for Find, without a copy event.
    FindSelection,
    /// Goes to the next match, or the one before: opens what it is in, after a
    /// `beforematch`, and scrolls there.
    FindNext {
        /// The one before.
        back: bool,
    },
    /// Makes a PDF file as [`Update::Save`]. Failures use [`Update::Printed`] with number zero.
    Print {
        /// It is to be saved, so what is filled in there is not lost any more. A printer
        /// keeps nothing.
        keep: bool,
    },
    /// Print with the window's paper options.
    PrintWith {
        /// Number assigned by the window.
        job: u64,
        /// Save as PDF.
        keep: bool,
        /// Include CSS backgrounds.
        backgrounds: bool,
        /// Percentage of normal size.
        percent: u16,
    },
    /// The tab is about to leave the page: `beforeunload`. The answer is
    /// [`Update::Leave`].
    Leave,
    /// Asks whether the visible text contains this: [`Update::Contains`].
    Contains(String),
    /// The answer to [`Update::Permission`], see [`lean_js::PermissionAsk`]. `None`:
    /// refused.
    Permission {
        /// The number of the question.
        number: u32,
        /// What the page gets.
        answer: Option<String>,
    },
    /// A postal address chosen for this focus.
    FillAddress(u32, Box<lean_ipc::address::Address>),
    /// The user has released a saved login for [`Update::LoginField`].
    Fill {
        /// The number of the field.
        field: u32,
        /// The name.
        name: String,
        /// The password.
        password: Secret,
    },
    /// The user has agreed to a new password for [`Update::NewPassword`].
    FillNew {
        /// The number of the field.
        field: u32,
        /// The password.
        password: Secret,
    },
    /// Someone reads the page: [`Update::Access`], or not any more.
    Access(bool),
    /// He does something with the node of this number.
    Touch(u32, Touch),
    /// He writes this into the node of this number in place of what is there.
    Enter(u32, String),
    /// Replace the selection sent to a plain-text Service if it still matches.
    Service(lean_ipc::favor::ServiceText, String),
    /// The browser checks the words that the user types: [`Update::Words`].
    Spell(bool),
    /// The user has chosen this for the word at the caret.
    Respell(String),
    /// One choice in the context menu of a video.
    Video(u32, lean_ipc::act::VideoAction),
    /// What he wants of what plays: [`Update::Playing`].
    Stage(lean_ipc::stage::Do),
    /// The paste key, as [`Command::Key`], with markup or files.
    Paste {
        /// The key.
        key: Key,
        /// The modifiers held.
        mods: Mods,
        /// What is in the clipboard as text.
        text: String,
        /// And as markup.
        html: String,
        /// Files copied by the user.
        files: Vec<lean_ipc::act::PastedFile>,
    },
    /// Something is dragged over the page, or was dropped there: [`Update::DragTold`]. Or
    /// what the page has said with [`Update::Drag`] goes on.
    Drag {
        /// What happens. Only with a drop there is data in it.
        drag: Box<lean_ipc::drag::Drag>,
        /// The modifiers held.
        mods: Mods,
        /// The files that are dropped.
        files: Vec<PickedFile>,
    },
}

/// What the page wants from the browser around it, or tells it.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// Save something as a file.
    Save(Save),
    /// Result of a numbered print request, or an unnumbered failure (zero).
    Printed(u64, Save),
    /// Leave this page.
    Navigate {
        /// Where to.
        to: Navigation,
        /// In a new tab.
        new_tab: bool,
        /// Without an entry in the history.
        replace: bool,
    },
    /// Load this page again, from a network no more private than this.
    Reload(AddressSpace),
    /// Go back (negative) or forward in the history.
    Travel(i32),
    /// The URL changed without a load: a fragment or `history.pushState`.
    SameDocument {
        /// The new URL.
        url: String,
        /// The number of the history entry, for [`Command::Travel`].
        state: u32,
        /// Whether this is a new entry.
        push: bool,
    },
    /// Scroll the page to this offset.
    ScrollTo(f32, f32),
    /// The title changed.
    Title(String),
    /// The picture of the tab changed: an image file, or none. See
    /// [`PageSession::follow_icon`].
    Icon(Option<Arc<[u8]>>),
    /// What is under the pointer.
    Hover {
        /// The shape of the pointer.
        cursor: Cursor,
        /// The address of the link there.
        link: Option<String>,
    },
    /// Show or close the list of a `<select>`.
    Popup(Option<Popup>),
    /// Show the context menu where the pointer is.
    Menu(Box<Menu>),
    /// Ask the user for files. The answer is [`Command::Files`].
    Files {
        /// To tell questions apart; no two in the process have the same.
        ask: u64,
        /// Whether it may be more than one.
        multiple: bool,
        /// It is to be a folder. The answer begins with that, and then come the files in it.
        folder: bool,
    },
    /// A document wants to fill the screen. Each question gets an answer with
    /// [`Command::Fullscreen`]; it is up to the browser to look whether the user
    /// has just done something in the page. `None`: nothing in the page fills it
    /// any more, or wants to.
    Fullscreen(Option<FullscreenAsk>),
    /// Another document of the page than before fills the screen, after the one
    /// on top of it has left: the name to show.
    FullscreenName(FullscreenName),
    /// The clipboard gets this text.
    Clipboard(String),
    /// The clipboard gets this text, and the markup for it. Both are not longer than a text
    /// alone may be.
    Copied(Box<(String, String)>),
    /// The page did nothing with a key, so the browser may scroll.
    KeyDefault(Key, Mods),
    /// The page did nothing with the wheel, so the browser scrolls.
    WheelDefault {
        /// From [`Command::Wheel`].
        delta: (f32, f32),
        /// From [`Command::Wheel`].
        notched: bool,
    },
    /// In a page process: the input of this number, see [`PageSession::set_turn`], was for
    /// no frame that another process shows. Whether the keyboard stays in one that has it.
    Kept(u64, bool),
    /// The same for the wheel, which nothing here has a use for. It has been in a frame
    /// that has none either, so it may be another one than the last.
    WheelBack {
        /// Its number. 0 without page processes: then it is for the browser to scroll, as
        /// with [`Update::WheelDefault`], but this may come after the command is done.
        turn: u64,
        /// From [`Command::Wheel`].
        delta: (f32, f32),
        /// From [`Command::Wheel`].
        notched: bool,
    },
    /// Which input the page has to see before the browser acts on it.
    Listens(Listens),
    /// Output of `console` and uncaught errors.
    Console(String),
    /// JSON from an extension in the page, see `world.js`. Whoever controls the page's process
    /// can send any.
    Extension(String),
    /// The same from a frame.
    ExtensionIn(Box<FrameSaid>),
    /// The answer to [`Command::Eval`]: the value, or the error.
    Evaluated(Result<String, String>),
    /// How the search of the user stands, also when the page has changed.
    Found(Found),
    /// Answer to the user's request to use the selection for Find.
    FindSelection(String),
    /// The answer to [`Command::Contains`].
    Contains(bool),
    /// The answer to [`Command::Block`]: where that is in the window.
    Block(Option<Rect>),
    /// The answer to [`Command::Leave`]: whether the page may be left.
    Leave(bool),
    /// The page wants something that needs a word of the user, just after he has done
    /// something in it, or, with [`lean_js::PermissionAsk::Notify`], what he has agreed to.
    /// The answer is [`Command::Permission`].
    Permission(Box<crate::security::WantsPermission>),
    /// Origin and address from a submitted form.
    Address(String, Box<lean_ipc::address::Address>),
    /// An address field has focus, moved or lost focus.
    AddressField(Option<LoginField>),
    /// The user has sent a name and a password.
    Login(Login),
    /// The user is in a field of a login form, it has moved, or that is over.
    LoginField(Option<LoginField>),
    /// The same for a field for a new password. The numbers of both are of one row.
    NewPassword(Option<Box<NewPassword>>),
    /// What is in the page, for someone who does not see it. It comes after
    /// [`Command::Access`] and when it is another one.
    Access(Arc<Tree>),
    /// The words of the field that the user has just edited, after [`Command::Spell`], or
    /// that they are others now, or elsewhere.
    Words(Option<Box<Words>>),
    /// What the page plays, when that is another thing or goes on in another way.
    Playing(Option<Box<lean_ipc::stage::Playing>>),
    /// The next picture of the film in the small window, see [`PermissionAsk::Small`](lean_js::PermissionAsk::Small).
    /// Another one comes after [`Do::Shown`](lean_ipc::stage::Do::Shown).
    Film(Box<lean_ipc::stage::Film>),
    /// The user begins to drag something of the page. The browser says with
    /// [`Command::Drag`] how that goes on, and always that it has ended.
    Drag(Box<lean_ipc::drag::Start>),
    /// The user follows a link that another program opens, such as `mailto:`, see
    /// `lean_sys::outside_scheme`. Up to the browser, which asks him.
    Outside {
        /// The address, and which document leads there.
        to: Box<Navigation>,
        /// The origin of that, `null` for one like no other.
        origin: String,
    },
    /// What the document under a drag would do with it.
    DragTold {
        /// In one bit, see [`lean_ipc::drag::Drag::allowed`]; 0 for nothing.
        effect: u8,
        /// It was dropped there, and this was done.
        dropped: bool,
    },
}

/// Input that a page listens to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Listens {
    /// Scripts listen to keys, or a control has the focus.
    pub keys: bool,
    /// Scripts listen to the wheel.
    pub wheel: bool,
    /// Scripts may keep the wheel from scrolling.
    pub blocking_wheel: bool,
    /// A text field has the focus.
    pub editing: bool,
    /// Scripts listen to `beforeunload`.
    pub unload: bool,
    /// `touch-action` under the pointer keeps two fingers from magnifying the page.
    pub no_pinch: bool,
    /// The page does not hand on what it cannot scroll to the side (`overscroll-behavior`):
    /// the browser does not go back for it.
    pub no_swipe: bool,
    /// Nor does the page follow beyond its top and bottom.
    pub no_bounce: bool,
}

/// Bytes a live page holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionMemory {
    /// The document.
    pub dom: usize,
    /// Computed styles and style sheets kept for scripts.
    pub styles: usize,
    /// Boxes, lines and shaped text.
    pub layout: usize,
    /// Image files as downloaded.
    pub images_encoded: usize,
    /// Decoded image pixels.
    pub images_decoded: usize,
    /// Pixels of canvases, and what frames show.
    pub canvases: usize,
    /// Glyphs and font tables, without the index of the system fonts.
    pub fonts: usize,
    /// The script heap with everything the engine allocated for it.
    pub script: usize,
    /// Everything that the documents in its frames hold, except for their
    /// pictures, which are among the canvases.
    pub frames: usize,
    /// The processes that decode its pictures, sounds and films, and those of
    /// its frames. A document in a frame leaves them to the page.
    pub decoders: usize,
    /// The processes that show the page and its frames, all that they hold. Only the
    /// browser knows that; the rest is 0 then.
    pub processes: usize,
}

impl SessionMemory {
    /// All of it.
    pub fn total(&self) -> usize {
        let images = self.images_encoded + self.images_decoded + self.canvases;
        self.dom + self.styles + self.layout + images + self.fonts + self.script + self.frames + self.decoders + self.processes
    }
}

/// What a server has answered to a navigation.
#[derive(Debug)]
pub enum Reply {
    /// A page, or another document that can be shown.
    Page(Box<Arrived>),
    /// A file to be saved.
    File(Box<Answer>),
    /// Nothing: everything stays as it is.
    Nothing,
}

/// `Cross-Origin-Opener-Policy` of a page that is not isolated by it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenerPolicy {
    #[default]
    UnsafeNone,
    /// It has windows of its own but no opener from elsewhere.
    SameOriginAllowPopups,
    /// The same, and no opener of its origin either.
    NoopenerAllowPopups,
}

/// A document whose head has arrived; its body may still be on the way. The session borrows
/// from it.
pub struct Arrived {
    url: Url,
    status: u16,
    /// The body, and the encoding that the response names.
    body: Option<(Incoming, Option<String>)>,
    security: PageSecurity,
    options: SessionOptions,
    client: Arc<Client>,
    errors: Vec<ResourceError>,
    seat: Seat,
    /// Who has led here, as far as he may be known.
    referrer: String,
    /// It is in a frame.
    framed: bool,
    /// The fragment may lead to a passage of the text: where that is says
    /// something about the text.
    may_seek: bool,
    /// Those that the URL was about; it does not show them any more.
    passages: Vec<find::Passage>,
    /// Those of the response, for [`Arrived::into_whole`].
    headers: Vec<(String, String)>,
    /// Another process has the document; there is nothing of it here.
    far: Option<Far>,
}

/// A frame whose document another process has, see `lean_ipc::far_frame`.
#[derive(Clone, Debug)]
pub(crate) struct Far {
    /// Its number.
    pub frame: u32,
    /// The origin of the document, if it has one that others can have too.
    pub origin: Option<String>,
}

impl std::fmt::Debug for Arrived {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Arrived").field("url", &self.url.as_str()).finish_non_exhaustive()
    }
}

impl Arrived {
    /// Asks for the document of a page and waits until it begins to arrive. A
    /// file is an error here.
    pub fn fetch(client: &Arc<Client>, to: &Navigation, options: SessionOptions) -> Result<Arrived, PageError> {
        let failed = |message: String| PageError::Fetch { url: to.url.clone(), message };
        match Self::ask(client, to, options, lean_net::CancelHandle::new())? {
            Reply::Page(page) => Ok(*page),
            Reply::File(file) => Err(failed(format!("{} is a file to be saved, not a page", file.name()))),
            Reply::Nothing => Err(failed("there is no content".into())),
        }
    }

    /// Asks for something to be shown or saved, and waits until it is known what
    /// the answer is.
    pub fn ask(client: &Arc<Client>, to: &Navigation, options: SessionOptions, cancel: lean_net::CancelHandle) -> Result<Reply, PageError> {
        Self::fetch_for(client, to, options, None, cancel)
    }

    /// The same for a frame, if there is one.
    pub(crate) fn fetch_for(
        client: &Arc<Client>,
        to: &Navigation,
        mut options: SessionOptions,
        frame: Option<&Embedding>,
        cancel: lean_net::CancelHandle,
    ) -> Result<Reply, PageError> {
        options.load.initiator.clone_from(&to.initiator);
        options.refreshes = to.refreshes;
        // The page need not hold on to what it was made of.
        let made = options.load.initiator.as_mut().and_then(|by| by.made.take());
        if frame.is_none() && made::is_made(&to.url) {
            return Self::from_made(client, to, made, options);
        }
        let url = parse_input_url(&to.url).map_err(PageError::InvalidUrl)?;
        if to.cache_mode != CacheMode::Default {
            options.load.cache_mode = to.cache_mode;
        }
        if let Some(reply) = frame.and_then(|frame| Self::fetch_framed(client, to, &url, &options, frame)) {
            return reply;
        }
        let load = &options.load;
        let failed = |message| PageError::Fetch { url: url.to_string(), message };
        crate::service::prepare(load.scripts.jitless);
        let ahead = Ahead::default();
        let began = Instant::now();
        let clicked = to.touched.is_some_and(|at| began.saturating_duration_since(at) < crate::frames::ACTIVATION);
        let ask = Ask {
            url: &url,
            initiator: load.initiator.as_ref(),
            frame,
            cancel,
            post: to.post.as_ref(),
            saves: to.download.is_some(),
            activated: clicked,
            timeout: load.overall_deadline,
            max_bytes: load.max_document_bytes,
            cache_mode: load.cache_mode,
            ahead: ahead.clone(),
            served: load.scripts.enabled,
            page: load.page,
        };
        let (head, mut incoming) = Incoming::open(client, ask).map_err(failed)?;
        if head.is_file {
            let boxed = load.initiator.as_ref().is_some_and(|by| !by.may_save || by.sandbox.sandboxes("allow-downloads"));
            if boxed || frame.is_some_and(|f| f.sandboxes("allow-downloads")) {
                let message = "a sandbox forbids to save files (allow-downloads)".into();
                return Err(PageError::Unsaved { url: url.to_string(), message });
            }
            return Ok(Reply::File(Box::new(Answer::new(to, head.response, head.total, head.request, incoming))));
        }
        let (response, space) = (head.response, head.space);
        if matches!(response.status, 204 | 205) {
            return Ok(Reply::Nothing);
        }
        incoming.check(response.charset.as_deref()).map_err(failed)?;
        let mut url = Url::parse(&response.final_url).unwrap_or(url);
        let passages = cut_directive(&mut url);
        let security = match frame {
            Some(frame) => frame.document(&url, &response.headers, space),
            None => {
                let mut page = PageSecurity::new(&url, &response.headers, space);
                if let Some(by) = &load.initiator {
                    page.confine_tab(&by.sandbox);
                }
                page
            }
        };
        security.set_cache_mode(load.cache_mode_of_parts());
        security.note_navigation(began, response.status);
        let referrer = ahead.referrer();
        security.set_ahead(ahead);
        if load.scripts.enabled {
            crate::service::welcome(client, &security, load.cache_mode == CacheMode::Reload);
        }
        // The user wants to go there, or it is a page of the same origin. Never in
        // a frame, where the page around it could watch.
        let own = |by: &Initiator| by.origin == *security.origin();
        let may_seek = frame.is_none() && (clicked || load.initiator.as_ref().is_none_or(own));
        Ok(Reply::Page(Box::new(Arrived {
            security,
            url,
            status: response.status,
            body: Some((incoming, response.charset)),
            options,
            client: client.clone(),
            errors: Vec::new(),
            seat: Seat::default(),
            referrer,
            framed: frame.is_some(),
            may_seek,
            passages,
            headers: response.headers,
            far: None,
        })))
    }

    /// The document of a frame that is in the page.
    pub(crate) fn inline(client: &Arc<Client>, what: Option<&Inline>, options: SessionOptions, frame: &Embedding) -> Arrived {
        let about = |to: &str, or: &Url| Url::parse(to).unwrap_or_else(|_| or.clone());
        let (security, incoming, charset) = match what {
            Some(Inline::Srcdoc(text, base)) => {
                let security = frame.inline(about("about:srcdoc", base), base.clone());
                (security, Incoming::of(text.clone().into_bytes(), Kind::Srcdoc), Some("utf-8".to_owned()))
            }
            Some(Inline::Blob(url, data)) => {
                let charset = data.mime.split(';').skip(1).find_map(|p| p.trim().strip_prefix("charset="));
                let charset = charset.map(|c| c.trim_matches('"').to_owned());
                let kind = if crate::picture_page::takes(&data.mime) { Kind::Image } else { Kind::of(&data.mime) };
                let incoming = Incoming::of(data.bytes.clone(), kind);
                (frame.inline(url.clone(), url.clone()), incoming, charset)
            }
            None => {
                let blank = about("about:blank", &frame.url());
                (frame.inline(blank, frame.url()), Incoming::of(Vec::new(), Kind::Html), None)
            }
        };
        Arrived {
            url: security.url().clone(),
            security,
            status: 200,
            body: Some((incoming, charset)),
            options,
            client: client.clone(),
            errors: Vec::new(),
            seat: Seat::default(),
            referrer: frame.referrer(),
            framed: true,
            may_seek: false,
            passages: Vec::new(),
            headers: Vec::new(),
            far: None,
        }
    }

    /// It has these policies, whatever the element says by now.
    pub(crate) fn confine(&mut self, page: &PageSecurity) {
        self.security = page.clone();
    }

    /// Service client of the arriving top-level document, assigned by the browser.
    pub fn service_client_id(&self) -> Option<String> {
        self.security.service_client_id()
    }

    pub(crate) fn security(&self) -> &PageSecurity {
        &self.security
    }

    /// The frame, if its document is in another process.
    pub(crate) fn far(&self) -> Option<Far> {
        self.far.clone()
    }

    /// Which frame it is for.
    pub(crate) fn sit(&mut self, seat: Seat) {
        self.seat = seat;
    }

    pub(crate) fn set_viewport(&mut self, viewport: Viewport) {
        self.options.load.viewport = viewport;
    }

    /// Only actual HTTP documents without an isolating opener policy may be linked. Returns the
    /// origin, and what the policy allows.
    pub fn contact_origin(&self) -> Option<(String, OpenerPolicy)> {
        let origin = self.judge().origin();
        // Parameters such as `report-to` change nothing. What is no value counts as none.
        let policies = || {
            self.headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("cross-origin-opener-policy"))
                .flat_map(|(_, value)| value.split(',')).filter_map(|v| v.split(';').next()).map(str::trim)
        };
        let isolated = policies().any(|v| matches!(v, "same-origin" | "same-origin-plus-COEP"));
        let policy = if policies().any(|v| v == "noopener-allow-popups") {
            OpenerPolicy::NoopenerAllowPopups
        } else if policies().any(|v| v == "same-origin-allow-popups") {
            OpenerPolicy::SameOriginAllowPopups
        } else {
            OpenerPolicy::UnsafeNone
        };
        (!isolated && !self.framed && self.security.made_url().is_none()
            && matches!(self.url.scheme(), "http" | "https") && origin == self.url.origin().ascii_serialization()
            && origin.len() <= lean_ipc::act::MAX_URL).then_some((origin, policy))
    }

    /// The URL after redirects.
    pub fn url(&self) -> &str {
        self.security.made_url().unwrap_or(&self.url).as_str()
    }

    /// HTTP status (200 for files and data URLs).
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Sub-resources that failed, once the session is over.
    pub fn errors(&self) -> &[ResourceError] {
        &self.errors
    }
}

/// The document, with or without a script engine around it.
enum Engine {
    Live(Box<Live>),
    /// Pages without scripts never pay for V8.
    Still(Box<Document>),
}

impl Engine {
    fn doc<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        match self {
            Engine::Live(l) => l.js().with_document(f),
            Engine::Still(d) => f(d),
        }
    }

    /// The document, with what script has to say about it if there is any.
    fn view<R>(&mut self, f: impl FnOnce(&Document, Option<&DomView>) -> R) -> R {
        match self {
            Engine::Live(l) => l.js().look(f),
            Engine::Still(d) => f(d, None),
        }
    }

    /// Changes the document without script noticing.
    fn edit<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        match self {
            Engine::Live(l) => l.js().with_document_mut(f),
            Engine::Still(d) => f(d),
        }
    }
}

/// The classes and ids that elements had when their styles were computed.
/// `lean_js` reports that an attribute changed but not what it was before,
/// and `lean_style` needs that for these two.
#[derive(Default)]
struct Before {
    /// Index into `texts` by node, 0 for none.
    classes: Vec<u32>,
    ids: Vec<u32>,
    texts: Vec<Rc<str>>,
    known: HashMap<Rc<str>, u32>,
    /// There was an `<iframe>` among them.
    frames: bool,
    /// Events that attributes among them listen to.
    handlers: HashSet<String>,
}

impl Before {
    fn number(&mut self, text: Option<&str>) -> u32 {
        let Some(text) = text else { return 0 };
        if let Some(i) = self.known.get(text) {
            return *i;
        }
        let text: Rc<str> = text.into();
        self.texts.push(text.clone());
        let i = self.texts.len() as u32;
        self.known.insert(text, i);
        i
    }

    fn get(&self, node: NodeId, class: bool) -> Option<Box<str>> {
        let table = if class { &self.classes } else { &self.ids };
        let i = *table.get(node.index())? as usize;
        self.texts.get(i.checked_sub(1)?).map(|t| (&**t).into())
    }

    fn put(&mut self, doc: &Document, node: NodeId) {
        if !doc.is_element(node) {
            return;
        }
        self.frames |= doc.tag(node) == Some(a::IFRAME);
        for attr in doc.attrs(node) {
            if let Some(event) = doc.atom_str(attr.name).strip_prefix("on") {
                if !self.handlers.contains(event) {
                    self.handlers.insert(event.to_owned());
                }
            }
        }
        let (class, id) = (self.number(doc.attr(node, a::CLASS)), self.number(doc.attr(node, a::ID)));
        let n = node.index();
        for (table, value) in [(&mut self.classes, class), (&mut self.ids, id)] {
            if value != 0 && table.len() <= n {
                table.resize(n + 1, 0);
            }
            if let Some(slot) = table.get_mut(n) {
                *slot = value;
            }
        }
    }

    fn put_tree(&mut self, doc: &Document, root: NodeId) {
        self.put(doc, root);
        for n in below(doc, root) {
            self.put(doc, n);
        }
    }
}

/// `value`, `checked` and `selected` of a control before the user changed it.
type Defaults = (Option<String>, bool, bool);

/// Why the version of the document is asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// To take over what script did until now.
    Gather,
    /// The same, but only what no record tells of.
    Shadow,
    /// The document was changed by the session, which has told so.
    Edited,
    /// Styles and layout are up to date.
    Fresh,
}

/// Names of the bridge in the page.
struct Bridge {
    name: String,
    probe: String,
}

/// What has to be brought up to date before the next frame.
#[derive(Default)]
struct Pending {
    changes: Vec<StyleChange>,
    /// The changes are not known; style everything.
    all: bool,
    /// Nodes that are gone, and whether there were more of them: others may have
    /// their ids by now.
    freed: Vec<NodeId>,
    more_freed: bool,
    /// The window has another size.
    size: bool,
    /// The page has to be laid out from scratch.
    layout: bool,
    /// Pictures of elements have arrived.
    arrived: bool,
    /// Pictures may have come or gone.
    images: bool,
    title: bool,
    /// Style sheets have arrived.
    sheets: bool,
}

impl Pending {
    fn any(&self) -> bool {
        self.all || self.size || self.sheets || self.layout || self.images || self.title || !self.changes.is_empty() || self.arrived
    }
}

/// Attributes that change boxes without a style: controls, pictures, tables.
fn shows_itself(name: &str) -> bool {
    matches!(
        name,
        "value" | "checked" | "selected" | "placeholder" | "type" | "src" | "srcset" | "sizes" | "width" | "height"
            | "rows" | "cols" | "size" | "open" | "colspan" | "rowspan" | "span" | "label" | "start" | "alt" | "min"
            | "max" | "low" | "high" | "multiple" | "poster" | "media" | "reversed"
    )
}

/// Whether an element and all around it are displayed.
fn displayed(doc: &Document, styles: &StyleMap, node: NodeId) -> bool {
    std::iter::once(node)
        .chain(around(doc, node))
        .filter(|&n| doc.is_element(n))
        .all(|n| styles.get(n).is_some_and(|s| s.layout.display != Display::None))
}

/// Longer addresses that a script gives its page are not kept, as in other
/// browsers.
const MOST_URL: usize = 2 << 20;

/// Whether a document may claim to be at `to` without a load
/// (`history.pushState`; "can have its URL rewritten" in the HTML standard).
fn may_become(page: &Url, to: &Url) -> bool {
    let site = |u: &Url| {
        let port = u.port_or_known_default();
        (u.scheme().to_owned(), u.username().to_owned(), u.password().map(str::to_owned), u.host_str().map(str::to_owned), port)
    };
    let file = page.scheme() == "file";
    let web = matches!(page.scheme(), "http" | "https");
    site(page) == site(to) && (web || page.path() == to.path() && (file || page.query() == to.query()))
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// Whether the document has something to look at so far.
fn has_content(doc: &Document) -> bool {
    let body = doc.document_element().and_then(|h| doc.children(h).find(|c| doc.tag(*c) == Some(a::BODY)));
    let Some(body) = body else { return false };
    let hidden = |n| matches!(doc.tag(n), Some(a::SCRIPT | a::STYLE | a::NOSCRIPT | a::TEMPLATE | a::TITLE));
    doc.descendants(body).take(5000).any(|n| match doc.text(n) {
        Some(text) => !text.trim().is_empty() && !doc.parent(n).is_some_and(hidden),
        None => matches!(doc.tag(n), Some(a::IMG | a::SVG | a::INPUT)),
    })
}

/// Resolves the address of a link or form: `None` for those that lead nowhere
/// (`javascript:`, `mailto:`) or that a page must not open.
pub fn resolve_link(page: &Url, base: &Url, href: &str) -> Option<Url> {
    resolve_link_in(page, base, href, encoding_rs::UTF_8)
}

/// The same for a document in another encoding.
pub(crate) fn resolve_link_in(page: &Url, base: &Url, href: &str, encoding: &'static encoding_rs::Encoding) -> Option<Url> {
    let href = crate::urls::bare(href);
    // Fragments of a `data:` document cannot be joined to other bases.
    let base = if page.scheme() == "data" && href.starts_with('#') { page } else { base };
    let url = crate::urls::join(base, href, encoding)?;
    match url.scheme() {
        "http" | "https" => Some(url),
        "file" => (page.scheme() == "file").then_some(url),
        "data" => (page.scheme() == "data" && href.starts_with('#')).then_some(url),
        _ => None,
    }
}

/// The script in the address of a link, a form or a frame, if that is what it is.
/// Such an address is never a [`Navigation`], so nobody can take it for one:
/// [`resolve_link`] does not know it. It runs in a document, under the policies of
/// that and of the one that has the address, or not at all.
pub(crate) fn code_in(base: &Url, address: &str) -> Option<Url> {
    base.join(address).ok().filter(|u| u.scheme() == "javascript")
}

/// Takes what is for the browser alone out of a fragment, so that script does not
/// see it.
fn cut_directive(url: &mut Url) -> Vec<find::Passage> {
    let Some((rest, Some(directive))) = url.fragment().map(find::split_directive) else { return Vec::new() };
    let (rest, passages) = (rest.to_owned(), find::passages(directive));
    url.set_fragment(Some(&rest));
    passages
}

/// Decodes `%XX`, and `+` in form data. Broken sequences stay as they are.
pub(crate) fn decode(text: &str, plus: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
        match (bytes[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
            (b'+', ..) if plus => out.push(b' '),
            (b, ..) => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A string literal of JavaScript.
pub(crate) fn js_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A name that a page cannot guess.
pub(crate) fn random_name() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("lean{:016x}{:016x}", part(), part())
}

/// Images and fonts of the page.
#[derive(Default)]
struct Assets {
    fetcher: Option<AssetFetcher>,
    in_flight: usize,
    fonts_in_flight: usize,
    /// Rules whose text is not to be seen in another font for a moment.
    held: std::collections::HashSet<usize>,
    /// Fonts that are here but not in use yet, and since when.
    fonts: Vec<PendingFont>,
    fonts_since: Option<Instant>,
    /// Pictures that are fetched when their element comes close.
    lazy: Vec<(NodeId, SubresourceRequest)>,
    /// Fonts that were sent for before a rule asked for them.
    early: EarlyFonts,
    sheets: sheets::LateSheets,
    /// The first frame is on screen.
    shown: bool,
}

impl Assets {
    fn waiting(&self) -> bool {
        self.in_flight > 0 || !self.fonts.is_empty() || self.sheets.waiting()
    }
}

/// Hands the failed requests over when the session ends.
struct Failures<'a> {
    errors: Option<&'a mut Vec<ResourceError>>,
    services: Rc<RefCell<Services>>,
}

impl Drop for Failures<'_> {
    fn drop(&mut self) {
        if let (Some(errors), Ok(mut services)) = (&mut self.errors, self.services.try_borrow_mut()) {
            errors.append(&mut services.errors);
        }
    }
}

/// When a document that is still arriving is laid out again.
struct Pace {
    next: Instant,
    gap: Duration,
    /// Someone waits for the current state.
    urgent: bool,
}

/// A live page. See the module documentation.
pub struct PageSession<'a> {
    engine: Engine,
    /// The document while it is not complete; a script engine takes it over.
    loading: Option<Loading>,
    /// Whether it leads elsewhere by itself.
    again: again::Again,
    /// The engine could not be started.
    no_engine: bool,
    /// `document.referrer`.
    referrer: String,
    /// There is more to parse at once.
    unread: bool,
    /// The sheets of a page without scripts are final.
    sheets_done: bool,
    /// Style sheets that have arrived, as far as they are in use.
    arrivals: u64,
    pace: Pace,
    cancel: Cancel,
    /// Dropped with the session.
    _failures: Failures<'a>,
    view: Rc<RefCell<View>>,
    services: Rc<RefCell<Services>>,
    options: Rc<SessionOptions>,
    client: Arc<Client>,
    /// What the document is and allows. A new document has another session.
    security: Arc<PageSecurity>,
    /// For requests after the load: no deadline and no total.
    budget: Arc<Budget>,
    /// The URL the document was loaded from.
    page_url: Rc<Url>,
    base: Url,
    /// The URL now, after `pushState` and fragments.
    url: Url,
    /// Number of the current history entry, and the last one given out.
    entry: u32,
    last_entry: u32,
    /// What the fragment of the URL is for has been looked for.
    met: bool,
    /// The page was shown without it. It is scrolled to when it comes, unless the user has
    /// scrolled by then.
    late_target: bool,
    /// The user looks for text.
    translations: translation::Originals,
    search: Option<find::Search>,
    last_match: Option<(std::sync::Arc<str>, usize)>,
    framed: bool,
    /// What the link to this page is about, until the page is there, and where
    /// that is until the user does something.
    passages: Vec<find::Passage>,
    passage: Option<find::Match>,
    /// What script has written into the entries, by their number.
    states: States,
    title: String,
    bridge: Option<Bridge>,
    before: Option<Before>,
    pending: Pending,
    /// Version of the sheets that shadow roots have adopted, as far as frames
    /// know it.
    adopted: u64,
    /// The layout that was reported last.
    seen: u64,
    assets: Assets,
    /// When results from the network are looked for again. They wake nobody.
    poll_at: Instant,
    poll: Duration,
    visible: bool,
    hidden_since: Instant,
    frozen: bool,
    /// What it has put aside then.
    frost: freeze::Frost,
    stage: stage::Stage,
    settled_pool: bool,
    updates: Vec<Update>,
    /// What was printed and waits for the browser.
    sheets: Option<Box<Sheets>>,
    input: input::Input,
    /// For resetting forms.
    defaults: Vec<(NodeId, Defaults)>,
    listens: Listens,
    known: HashSet<String>,
    /// An element that is to be in view once the layout is up to date.
    show: Option<NodeId>,
    /// Layout, transforms and scroll offset last reported to observers.
    observed: (u64, u64, (f32, f32)),
    /// When the user has last pressed something.
    /// It is in a frame that is far from what the user sees.
    parked: bool,
    /// Tab has led out of the frame that it is in, and whether backwards.
    /// With the number of that key.
    exit: Option<(u64, bool)>,
    /// The number of the input under way that nobody has answered yet, or 0.
    turn: u64,
    /// Script has led the focus into a frame, which is not told yet that it has the
    /// keyboard. And whether this document has that, if it is in a frame itself.
    gives: bool,
    holds: bool,
    /// The user has pressed something in the page at some time.
    used: bool,
    /// The click or key press that `print()` has answered last.
    printed: Option<Instant>,
    /// What a test wants to do. Only [`driver`] has a list here, which gives the
    /// page `leaniumTestInput`: its scripts can then do all that its user can.
    inputs: Option<Vec<driver::Input>>,
}

impl<'a> PageSession<'a> {
    /// Parses the document as it arrives, loads its style sheets, runs its
    /// scripts and makes the first layout as soon as there is something to
    /// show; [`run`](Self::run) does the rest. `fonts` is reused if there is one. Blocks; `None` if
    /// it was cancelled.
    pub fn open(
        arrived: &'a mut Arrived,
        fragment: Option<&str>,
        fonts: Option<FontContext>,
        visible: bool,
        cancel: &Cancel,
    ) -> Option<PageSession<'a>> {
        let mut s = Self::make(arrived, fragment, fonts, visible, cancel, None)?;
        s.open_now(cancel).then_some(s)
    }

    /// Makes a session that has done nothing yet.
    fn make(
        arrived: &'a mut Arrived,
        fragment: Option<&str>,
        fonts: Option<FontContext>,
        visible: bool,
        cancel: &Cancel,
        drawn: Option<SharedCanvases>,
    ) -> Option<PageSession<'a>> {
        let started = Instant::now();
        let Arrived { url, body, security, options, client, errors, seat, referrer, framed, may_seek, passages, .. } = arrived;
        let mut options = options.clone();
        if *framed {
            options.world = worlds::of_frame(client, security);
        }
        let (page_url, options) = (Rc::new(url.clone()), Rc::new(options));
        let opts = &options.load;
        let (incoming, charset) = body.take()?;
        let endless = LoadOptions {
            max_resources: usize::MAX,
            total_byte_budget: usize::MAX >> 1,
            overall_deadline: Duration::from_secs(10 * 365 * 86_400),
            ..opts.clone()
        };
        let live_budget = Arc::new(Budget::new(&endless, started));

        let security = Arc::new(security.clone());
        let vp = opts.viewport;
        let base = security.base(&Document::new());
        let mut cx = StyleContext::new(vp.width, vp.height).with_base_url(base.as_str());
        cx.device_pixel_ratio = vp.device_pixel_ratio;
        cx.reduced_motion = options.reduced_motion;
        cx.color_scheme = presence::scheme(options.dark);
        let cookies = options.script_cookies.clone();
        let third = security.is_third_party();
        let page = ScriptContext { security: security.clone(), cookies };
        let mut services = Services::new(page, opts.image_decoded_budget);
        if !*framed {
            services.windows = opts.windows.clone();
            if crate::far::line().is_some() {
                services.windows.0 = Some(Arc::new(|request, _| crate::far::window_request(request).unwrap_or_default()));
            }
        }
        services.dialogs = opts.dialogs.clone();
        services.gone = cancel.clone();
        services.notifications = options.notifications;
        if let Some(drawn) = drawn {
            services.canvases = drawn;
        }
        services.group = if third { seat.group.strangers.clone() } else { options.group.clone() };
        services.code = SiteCode::for_page(client.profile(), security.origin(), third, crate::far::line().is_some());
        services.profile = Some(client.profile().clone());
        services.calls.reach(client, security.space());
        services.hiding = crate::blocker::Hiding::new(client.profile());
        services.frames.seat = seat.clone();
        services.frames.launch = Some(Launch { client: client.clone(), options: (*options).clone() });
        services.frames.enter(&security, &services.bell);
        services.frames.stale = true;
        let canvases = services.canvases.clone();
        let store = canvases.borrow().images.clone();
        let services = Rc::new(RefCell::new(services));
        let start = Start { client, budget: &live_budget, opts: Rc::new(opts.clone()), page_url: page_url.clone(), cx: &cx, services: &services };
        let (loading, document) = Loading::new(start, incoming, charset, true);
        let view = Rc::new(RefCell::new(View {
            // There has been no frame.
            cx: StyleContext { between_frames: options.animations, ..cx },
            url: None,
            states: ElementStates::new(),
            styles: None,
            layout: None,
            old: None,
            edited: false,
            transition: None,
            scrolls: HashMap::new(),
            has_highlights: false,
            new_highlights: false,
            generation: 0,
            service: None,
            copy_styles: Vec::new(),
            geometry: 0,
            heard: Default::default(),
            rebuilt: Default::default(),
            style_version: None,
            layout_version: None,
            computed: false,
            look: Look::default(),
            shown: (false, false),
            presence: Default::default(),
            touched: None,
            states_changed: Vec::new(),
            states_told: Vec::new(),
            shows_focus: true,
            moves: moves::Moves::new(options.animations),
            screen: screen::Screen::default(),
            plays: Default::default(),
            arrived: Vec::new(),
            fonts,
            images: Images {
                store,
                canvases,
                by_url: HashMap::new(),
                failed: HashSet::new(),
                by_node: HashMap::new(),
                drawings: RefCell::new(Drawings::new(&security)),
            },
            scroll: (0.0, 0.0),
            messages: Vec::new(),
            post_files: Vec::new(),
            wants: Vec::new(),
            page_moved: false,
            glides: glide::Glides::new(visible),
            scrolled: Vec::new(),
            journal: None,
            start: Default::default(),
            index: Default::default(),
            until: None,
            leaves_out: false,
            kept: Vec::new(),
            measured: Default::default(),
            observing: false,
            framed_at: None,
            console: Vec::new(),
            opened: false,
        }));

        let mut current = security.made_url().unwrap_or(&page_url).clone();
        if let Some(f) = fragment {
            current.set_fragment(Some(f));
        }
        let mut passages = std::mem::take(passages);
        passages.extend(cut_directive(&mut current));
        if !*may_seek {
            passages.clear();
        }
        let now = Instant::now();
        Some(PageSession {
            engine: Engine::Still(Box::new(document)),
            loading: Some(loading),
            again: Default::default(),
            no_engine: false,
            referrer: referrer.clone(),
            unread: false,
            sheets_done: false,
            arrivals: 0,
            pace: Pace { next: now, gap: PACE.0, urgent: false },
            cancel: cancel.clone(),
            _failures: Failures { errors: Some(errors), services: services.clone() },
            view,
            services,
            options,
            client: client.clone(),
            security,
            budget: live_budget,
            base,
            page_url,
            url: current,
            entry: 0,
            last_entry: 0,
            met: false,
            late_target: false,
            translations: Default::default(),
            search: None,
            last_match: None,
            framed: *framed,
            passages,
            passage: None,
            states: States::default(),
            title: String::new(),
            bridge: None,
            before: None,
            pending: Pending { all: true, title: true, ..Pending::default() },
            adopted: 0,
            seen: 0,
            assets: Assets::default(),
            poll_at: now,
            poll: Duration::from_millis(2),
            visible,
            hidden_since: now,
            frozen: false,
            frost: freeze::Frost::default(),
            stage: stage::Stage::default(),
            settled_pool: false,
            updates: Vec::new(),
            sheets: None,
            input: input::Input::default(),
            defaults: Vec::new(),
            listens: Listens::default(),
            known: HashSet::new(),
            show: None,
            observed: (0, 0, (0.0, 0.0)),
            parked: false,
            exit: None,
            turn: 0,
            gives: false,
            holds: false,
            used: false,
            printed: None,
            inputs: None,
        })
    }

    /// Loads until there is something to show, and lays that out. Returns
    /// whether it is still wanted.
    fn open_now(&mut self, cancel: &Cancel) -> bool {
        let s = self;
        if !s.load_first(cancel) {
            return false;
        }
        if let Engine::Live(live) = &mut s.engine {
            // Everything is styled from scratch, so what changed does not matter.
            live.take_mutations();
            let mut before = Before::default();
            live.js().with_document(|d| before.put_tree(d, d.root()));
            s.known.extend(before.handlers.drain());
            s.before = Some(before);
        }
        if let Some(l) = &mut s.loading {
            l.edits = Edits::default();
        }
        s.update_listens();
        s.after_script();
        s.arrivals = s.services.borrow().arrivals;
        s.pending.all = true;
        let target = s.url.fragment().and_then(|f| s.engine.doc(|d| fragment_target(d, f)));
        s.view.borrow_mut().states.set_target(target);
        if !s.first_frame(cancel) {
            return false;
        }
        s.follow_frames();
        s.place_frames();
        s.autofocus();
        s.refresh_now();
        s.await_target();
        true
    }

    /// For a frame with an engine of its own, as [`open`](Self::open).
    pub(crate) fn open_whole(mut arrived: Arrived, fragment: Option<&str>, visible: bool, cancel: &Cancel) -> Option<PageSession<'static>> {
        let mut s = PageSession::make(&mut arrived, fragment, None, visible, cancel, None)?.free();
        s.open_now(cancel).then_some(s)
    }

    /// For a frame in the engine of the document around it, `around`. Does not
    /// wait for anything: all comes with [`run`](Self::run) and
    /// [`refresh`](Self::refresh). `adopts` says that the document is there
    /// already, and complete.
    pub(crate) fn open_guest(mut arrived: Arrived, fragment: Option<&str>, visible: bool, around: &Js, adopts: bool) -> Option<PageSession<'static>> {
        let drawn = if adopts { around.windows().borrow().canvases(arrived.seat.me) } else { None };
        // The session hears of all nodes that were ever gone from the document,
        // but others may have their names by now.
        let showed = drawn.as_ref().map(|c| c.borrow().nodes());
        let mut s = PageSession::make(&mut arrived, fragment, None, visible, &Cancel::default(), drawn)?.free();
        if adopts {
            // There is nothing to parse.
            while s.advance(Duration::ZERO).is_some_and(|a| a != Advance::Done) {}
            s.view.borrow_mut().opened = true;
        }
        s.go_live_in(Some(around), adopts);
        if s.no_engine {
            return None;
        }
        if adopts {
            // Nobody has looked what its pictures are.
            let mut found = Vec::new();
            s.engine.doc(|doc| pictures::within(doc, doc.root(), &mut HashSet::new(), &mut found));
            s.services.borrow_mut().pictures.found = found;
        }
        s.assets.shown = true;
        s.pending.all = true;
        s.pending.layout = true;
        s.pending.images = true;
        s.run(Instant::now());
        if let Some(showed) = showed {
            s.engine.doc(|doc| s.services.borrow().canvases.borrow_mut().show_again(doc, showed));
        }
        s.autofocus();
        s.refresh();
        s.await_target();
        let left = {
            let frames = &s.services.borrow().frames;
            let left = frames.desk.borrow_mut().left.remove(&frames.seat.me);
            left
        };
        if let (Some(mut left), Engine::Live(l)) = (left, &s.engine) {
            l.js().with_view(|view| left.tidy(view));
            s.tidy_files();
            s.services.borrow_mut().files.inherit(left.files);
            left.forms.into_iter().for_each(|(form, by)| s.submit(form, by));
        }
        Some(s)
    }

    /// Without someone who wants to know what has failed.
    fn free(self) -> PageSession<'static> {
        let failures = Failures { errors: None, services: self.services.clone() };
        let PageSession {
            engine, loading, again, no_engine, referrer, unread, sheets_done, arrivals, pace, cancel, view, services, options, client,
            security, budget, page_url, base, url, entry, last_entry, met, late_target, search, last_match, framed, passages, passage, states, title, bridge, before, pending, adopted, seen, assets,
            poll_at, poll, visible, hidden_since, frozen, frost, settled_pool, updates, input, defaults, listens, known, show,
            observed, parked, exit, inputs, used, printed, sheets, turn, gives, holds, stage, translations, _failures: _,
        } = self;
        PageSession {
            engine, loading, again, no_engine, referrer, unread, sheets_done, arrivals, pace, cancel, view, services, options, client,
            security, budget, page_url, base, url, entry, last_entry, met, late_target, search, last_match, framed, passages, passage, states, title, bridge, before, pending, adopted, seen, assets,
            poll_at, poll, visible, hidden_since, frozen, frost, settled_pool, updates, input, defaults, listens, known, show,
            observed, parked, exit, inputs, used, printed, sheets, turn, gives, holds, stage, translations, _failures: failures,
        }
    }

    /// Parses, and runs the scripts on the way, until the page is worth a first
    /// frame. Returns whether it is still wanted.
    fn load_first(&mut self, cancel: &Cancel) -> bool {
        const WAIT: Duration = Duration::from_millis(10);
        // Since when there is something to show.
        let mut shows = None;
        // Only deferred scripts are left, which may take their time.
        let mut whole = false;
        // Up to which arrival the style sheets have been read.
        let mut read = 0;
        loop {
            let mut waiting = false;
            let done = if let Engine::Live(l) = &mut self.engine {
                let step = l.step_document(WAIT);
                waiting = step == Step::Waiting;
                let lacking = l.loading().is_some_and(|l| l.lacks_sheets());
                if step == Step::Done && lacking {
                    l.await_sheets(WAIT);
                }
                step == Step::Done && !lacking
            } else {
                match self.advance(WAIT) {
                    Some(Advance::Done) | None => !self.loading.as_ref().is_some_and(|l| l.await_sheets(WAIT)),
                    step => {
                        waiting = step == Some(Advance::Waiting);
                        false
                    }
                }
            };
            self.follow_security();
            self.send_assets();
            if cancel.is_cancelled() {
                return false;
            }
            if done {
                break;
            }
            let Some(loading) = self.loading() else { continue };
            if loading.lacks_sheets() {
                // Time to read those that are here.
                let arrivals = self.services.borrow().arrivals;
                if waiting && arrivals != read {
                    read = arrivals;
                    self.read_sheets();
                }
                continue;
            }
            let now = Instant::now();
            let seen = self.engine.doc(has_content);
            let content = shows.is_some() || loading.is_parsed() || seen;
            if !content || self.services.borrow().feed.as_ref().is_some_and(|f| f.in_style()) {
                continue;
            }
            let since = now - *shows.get_or_insert(now);
            let place = self.url.fragment().is_some_and(|f| self.engine.doc(|d| fragment_target(d, f)).is_none());
            let patience = match () {
                _ if place && !loading.is_parsed() => PLACE_PATIENCE,
                // Deferred scripts are all that is missing.
                _ if seen && loading.is_parsed() => Duration::ZERO,
                _ if waiting => FIRST_PATIENCE,
                _ => BUSY_PATIENCE,
            };
            // What is not here in time is dealt with in `run`, after the page
            // was shown.
            if since >= patience {
                whole = seen && loading.is_parsed();
                break;
            }
        }
        // Nobody has looked at what was parsed so far.
        self.services.borrow_mut().frames.stale = true;
        self.follow_frames();
        if let Engine::Live(live) = &mut self.engine {
            if live.only_deferred() {
                live.run(|js| js.hide_unslotted());
            }
            if !whole {
                live.turn(SLICE, Instant::now());
            }
        }
        self.follow_security();
        self.send_assets();
        self.base = self.engine.doc(|d| self.security.base(d));
        !cancel.is_cancelled()
    }

    /// The document, while it is not complete with its style sheets.
    fn loading(&self) -> Option<&Loading> {
        match &self.engine {
            Engine::Live(l) => l.loading(),
            Engine::Still(_) => self.loading.as_ref(),
        }
    }

    /// Whether the document itself is still being parsed.
    fn is_parsing(&self) -> bool {
        self.loading().is_some_and(|l| !l.is_parsed())
    }

    /// Goes on with a document that has had no script so far. `None` if it is
    /// complete.
    fn advance(&mut self, wait: Duration) -> Option<Advance> {
        let Engine::Still(doc) = &mut self.engine else { return None };
        let step = self.loading.as_mut()?.advance(doc, Some(SLICE), wait);
        if step != Advance::Engine {
            return Some(step);
        }
        if !self.no_engine {
            self.go_live();
        }
        Some(Advance::Moved)
    }

    /// Whether a document without scripts needs an engine for its players, or for an extension.
    fn has_players(&self) -> bool {
        !self.no_engine
            && self.loading.as_ref().is_some_and(|l| l.runs_scripts())
            && (self.options.world.is_some()
                || self.engine.doc(|d| {
                    d.descendants(d.root())
                        // A video without controls can still be started from its menu.
                        .any(|n| {
                            d.tag(n) == Some(lean_dom::atoms::VIDEO)
                                || crate::controls::is_wanted(d, n)
                        })
                }))
    }

    /// Starts a script engine around the document.
    fn go_live(&mut self) {
        self.go_live_in(None, false);
    }

    /// The same, in the engine of the document around it if there is one.
    fn go_live_in(&mut self, around: Option<&Js>, adopts: bool) {
        self.absorb_edits();
        let Some(loading) = self.loading.take() else { return };
        let document = match &mut self.engine {
            Engine::Still(doc) => std::mem::take(&mut **doc),
            Engine::Live(_) => return,
        };
        if self.framed && self.options.world.is_some() {
            // Before anything that they say.
            let begun = self.frame_said(String::new());
            self.services.borrow().frames.seat.group.has_world(begun.frame);
            self.updates.push(Update::ExtensionIn(Box::new(begun)));
        }
        let (services, view) = (&self.services, &self.view);
        let opts = Rc::new(self.options.load.clone());
        let clock = Clock::real();
        view.borrow_mut().moves.follow_clock(clock);
        let cx = view.borrow().cx.clone();
        let shell = ShellHost::new(services.clone(), clock, cx, opts.scripts.console, opts.scripts.budget);
        let host = Box::new(LiveHost { shell, services: services.clone(), view: view.clone() });
        let bridge = Bridge {
            name: random_name(),
            // Events of this kind come out of shadow trees.
            probe: format!("key{}", random_name()),
        };
        let text = |s: &str| lean_js::JsValue::String(s.to_owned());
        let seen = if self.visible { "visible" } else { "hidden" };
        let mut hooks = vec![("bridge", vec![text(&bridge.name), text(&bridge.probe), text(seen)])];
        if self.inputs.is_some() {
            hooks.push(("test_input", Vec::new()));
        }
        if let Some(world) = &self.options.world {
            let what = if world.own { "own" } else { "begin" };
            hooks.push(("world", vec![text(what), text(&world.text)]));
        }
        services.borrow_mut().desktop_visible = self.visible;
        services.borrow_mut().referrer = Some(self.referrer.clone());
        let around_js = around.cloned();
        let input = DriverInput {
            document,
            loading,
            page_url: self.page_url.clone(),
            opts,
            services: services.clone(),
            clock,
            host,
            around: around_js,
            adopts,
            hooks,
        };
        let mut live = match Live::new(input) {
            Ok(live) => Box::new(live),
            Err(failed) => {
                self.no_engine = true;
                self.engine = Engine::Still(Box::new(failed.document));
                self.loading = failed.loading;
                return;
            }
        };
        // A guest ends when nobody asks for it any more; the engine goes on.
        if around.is_none() {
            self.cancel.arm(live.js().interrupt_handle());
        }
        if !self.visible {
            live.set_activity(self.hidden_activity());
        }
        self.bridge = Some(bridge);
        let mut before = Before::default();
        live.js().with_document(|d| before.put_tree(d, d.root()));
        self.known.extend(before.handlers.drain());
        self.before = Some(before);
        if !adopts {
            live.begin_document();
        }
        self.engine = Engine::Live(live);
        self.restate();
        self.update_listens();
    }

    /// Notes what the parser has done to a document without scripts.
    fn absorb_edits(&mut self) {
        let Some(loading) = &mut self.loading else { return };
        let edits = std::mem::take(&mut loading.edits);
        let p = &mut self.pending;
        self.services.borrow_mut().frames.stale |= edits.other;
        if edits.other {
            p.all = true;
            p.layout = true;
            p.images = true;
            p.title = true;
            return;
        }
        self.engine.edit(|doc| {
            // Nobody waits for `slotchange` here.
            doc.update_slots();
            doc.take_slot_changes();
        });
        self.engine.doc(|doc| {
            for (parent, node) in edits.inserted {
                if doc.tag(node) == Some(a::IFRAME) {
                    self.services.borrow_mut().frames.stale = true;
                }
                p.title |= matches!(doc.tag(parent), Some(a::TITLE | a::HEAD | a::HTML)) || parent == doc.root();
                p.changes.push(StyleChange::Inserted { node });
            }
            for node in edits.text {
                p.title |= doc.parent(node).is_some_and(|p| doc.tag(p) == Some(a::TITLE));
                p.changes.push(StyleChange::Text { node });
            }
        });
    }

    /// Sends for images and fonts that the markup of the document names, before
    /// styles and layout ask for them.
    fn send_assets(&mut self) {
        if let Engine::Live(l) = &mut self.engine {
            l.mind_pictures();
        }
        let jobs = match &mut self.engine {
            Engine::Live(l) => l.take_assets(),
            Engine::Still(_) => self.loading.as_mut().map(|l| std::mem::take(&mut l.assets)).unwrap_or_default(),
        };
        for (asset, job) in jobs {
            match &asset {
                Asset::Image(key) => {
                    self.view.borrow_mut().images.by_url.entry(key.clone()).or_insert(None);
                    if !self.services.borrow_mut().pictures.begin(key) {
                        continue;
                    }
                }
                Asset::EarlyFont(url) => self.assets.early.flies(url),
                Asset::Font { .. } | Asset::ScriptFont { .. } | Asset::Drawing(_) | Asset::Prefetch | Asset::Icon(_) => {}
            }
            self.fetch(asset, job);
        }
        // Those that elements ask for, whether they are shown or not.
        let jobs = self.services.borrow_mut().pictures.take_jobs();
        for (asset, job) in jobs {
            self.fetch(asset, job);
        }
    }

    /// A style sheet has arrived, or script has changed one.
    fn follow_sheets(&mut self) {
        let arrivals = self.services.borrow().arrivals;
        if arrivals != self.arrivals {
            self.arrivals = arrivals;
            self.pending.sheets = true;
            self.restate();
        }
        self.pending.layout |= std::mem::take(&mut self.services.borrow_mut().script_fonts.changed);
        self.send_script_fonts();
    }

    /// Reads the style sheets that are here already, while others are not.
    fn read_sheets(&mut self) {
        let services = &mut *self.services.borrow_mut();
        let cx = &self.view.borrow().cx;
        self.engine.view(|doc, _| {
            if !too_deep(doc) {
                services.refresh_sheets(cx, doc);
            }
        });
    }

    /// What the network has brought for the document itself.
    fn follow_loading(&mut self, was_parsing: bool) {
        self.send_assets();
        let notes = std::mem::take(&mut self.services.borrow_mut().notes);
        self.updates.extend(notes.into_iter().map(|n| Update::Console(format!("Warn: {n}"))));
        self.follow_sheets();
        if was_parsing && !self.is_parsing() && self.url.fragment().is_some_and(|f| !f.is_empty()) {
            self.mark_target();
        }
    }

    /// Styles the page, waits a little for its images and lays it out.
    fn first_frame(&mut self, cancel: &Cancel) -> bool {
        let followed = self.view.borrow().look.is_kept() && self.version(Probe::Gather).is_some();
        {
            let services = &mut *self.services.borrow_mut();
            let v = &mut *self.view.borrow_mut();
            self.engine.view(|doc, view| {
                if !too_deep(doc) {
                    services.refresh_sheets(&v.cx, doc);
                    view.map(|v| services.scoped.news(v));
                    services.follow_scopes(&v.cx, doc, view, v.look.told().filter(|_| followed));
                    let defined = |n| view.is_some_and(|v| v.is_defined(n));
                    let sheets = services.sheets(&defined);
                    if followed {
                        v.follow(doc, sheets);
                    } else {
                        v.style_all(doc, sheets, None);
                    }
                }
            });
            // Fonts that the page before had too.
            if let (Some(fonts), Some(styles)) = (&v.fonts, &v.styles) {
                let rules = styles.font_faces();
                let here = fonts::reuse(fonts, &self.security, &origin(&self.page_url), rules);
                for face in here.into_iter().filter_map(|i| rules.get(i)) {
                    services.script_fonts.record(face, false);
                }
            }
        }
        // The styles are up to date from here on.
        self.pending.all = false;
        self.pending.more_freed = false;
        self.pending.freed.clear();
        self.pending.changes.clear();
        self.pending.layout = true;
        let root = self.engine.doc(|d| d.root());
        self.find_assets(&[root]);
        self.tell_fonts();
        let (began, patience) = (Instant::now(), self.options.image_patience);
        while self.assets.in_flight > 0 {
            if cancel.is_cancelled() {
                return false;
            }
            // Text in the wrong font is worse than a picture that comes later.
            let most = if self.assets.held.is_empty() { patience } else { patience.max(FONT_PATIENCE) };
            let left = most.saturating_sub(began.elapsed());
            if left.is_zero() {
                break;
            }
            self.receive_assets(left.min(Duration::from_millis(5)));
        }
        self.assets.held = Default::default();
        self.use_fonts(true);
        self.pending.images = false;
        self.refresh_now();
        self.assets.shown = true;
        !cancel.is_cancelled()
    }

    // ----- state -----

    /// The URL now.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// The box of the first link whose text or address contains `text`, in
    /// page coordinates.
    pub fn find_link(&mut self, text: &str) -> Option<Rect> {
        self.thaw();
        let links = self.engine.doc(|d| {
            let link = |&n: &NodeId| d.tag(n) == Some(a::A) && d.attr(n, a::HREF).is_some();
            let has = |&n: &NodeId| {
                d.attr(n, a::HREF).is_some_and(|h| h.contains(text)) || d.text_content(n).contains(text)
            };
            below(d, d.root()).filter(link).filter(has).collect::<Vec<_>>()
        });
        links.into_iter().filter_map(|n| self.rect_of(n)).map(|r| r.0).find(|r| r.width > 0.0 && r.height > 0.0)
    }

    /// The scroll offset, as last told.
    pub fn scroll(&self) -> (f32, f32) {
        self.view.borrow().scroll
    }

    /// The title, or an empty string.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Counts layouts. A new number means that the page looks different.
    pub fn generation(&self) -> u64 {
        self.view.borrow().generation
    }

    /// Runs `f` with everything needed to paint. `None` before the first
    /// layout.
    pub fn paint<R>(&self, f: impl FnOnce(&LayoutResult, &FontContext, &ImageStore) -> R) -> Option<R> {
        let v = &mut *self.view.borrow_mut();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let layout = v.layout.as_mut()?;
        layout.set_transition(v.transition.as_ref().map(|t| t.images.clone()));
        let result = f(layout, fonts, &v.images.store);
        layout.set_transition(None);
        Some(result)
    }

    /// The layout before the current one, for finding out what changed; `None`
    /// if that one was changed in place, so that anything may look different.
    /// Drop it soon.
    pub fn take_old_layout(&self) -> Option<LayoutResult> {
        let v = &mut *self.view.borrow_mut();
        let old = v.old.take();
        if std::mem::take(&mut v.edited) { None } else { old }
    }

    /// Viewport rectangles of the outermost `position: fixed` elements.
    pub fn fixed_boxes(&self) -> Vec<Rect> {
        let v = self.view.borrow();
        if v.transition.is_some() { return Vec::new(); }
        let (Some(styles), Some(layout)) = (&v.styles, &v.layout) else { return Vec::new() };
        let is_fixed = |st: &lean_style::ComputedStyle| st.layout.position == lean_style::Position::Fixed;
        if !styles.styles().iter().any(|s| is_fixed(s)) {
            return Vec::new();
        }
        let shown = |n: &NodeId| styles.get(*n).is_some_and(|s| is_fixed(s) && s.layout.display != Display::None);
        self.engine.doc(|doc| {
            let nodes = below(doc, doc.root()).filter(shown);
            nodes.filter_map(|n| layout.node_rect(n)).collect()
        })
    }

    /// Where the fragment of the URL leads, as a vertical offset.
    pub fn anchor(&mut self) -> Option<f32> {
        let fragment = self.url.fragment()?.to_owned();
        self.anchor_of(&fragment)
    }

    fn anchor_of(&mut self, fragment: &str) -> Option<f32> {
        if fragment.is_empty() {
            return Some(0.0);
        }
        if let Some(n) = self.engine.doc(|doc| fragment_target(doc, fragment)) {
            self.reveal(n);
        }
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        self.engine.doc(|doc| match fragment_target(doc, fragment) {
            // An empty or hidden anchor has no box: use what is around it.
            Some(n) => std::iter::once(n)
                .chain(around(doc, n))
                .find_map(|n| layout.node_rect(n))
                .map(|r| r.y),
            None => decode(fragment, false).eq_ignore_ascii_case("top").then_some(0.0),
        })
        .or_else(|| self.paper_place(fragment))
    }

    /// The origin and the policies of the document. Its
    /// [`warnings`](PageSecurity::warnings) list what was blocked.
    pub fn security(&self) -> &PageSecurity {
        &self.security
    }

    /// Whether scripts run on this page.
    pub fn has_scripts(&self) -> bool {
        matches!(self.engine, Engine::Live(_))
    }

    /// Whether the page waits for something from the network.
    pub fn is_fetching(&self) -> bool {
        let scripts = match &self.engine {
            Engine::Live(l) => l.in_flight() > 0 || l.is_asking() || !l.loaded(),
            Engine::Still(_) => self.loading.is_some(),
        };
        scripts || self.assets.waiting() || self.services.borrow().frames.is_loading()
    }

    /// Whether the page is frozen.
    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// Whether [`refresh`](Self::refresh) has work. While the document is
    /// arriving, not at every piece of it.
    pub fn is_dirty(&self) -> bool {
        (self.is_outdated() || self.seeks_passage()) && !self.is_held(Instant::now())
    }

    /// The next layout does not wait for more of the document.
    pub fn hurry(&mut self) {
        self.pace.urgent = true;
    }

    /// Whether a new layout has to wait for more of the document.
    fn is_held(&self, now: Instant) -> bool {
        !self.pace.urgent && now < self.pace.next && self.is_parsing()
    }

    /// The frame is gone, but nobody has said so yet: nothing happens any more.
    fn is_gone(&self) -> bool {
        matches!(&self.engine, Engine::Live(l) if l.js().is_gone())
    }

    fn is_outdated(&self) -> bool {
        if self.is_gone() {
            return false;
        }
        let v = self.view.borrow();
        self.pending.any() || v.computed || self.show.is_some() || v.generation != self.seen || v.is_unfinished() || v.wants_update() || v.new_highlights || self.has_other_selection()
    }

    /// Whether a script waits for [`animate`](Self::animate).
    pub fn wants_animation(&self) -> bool {
        if self.moves_at().is_some_and(|t| t <= Instant::now()) {
            return true;
        }
        match &self.engine {
            Engine::Live(l) => {
                self.visible && !self.parked && !self.view.borrow().presence.covered && (l.wants_frame() || self.view.borrow().scrolls_on() || self.wants_observers())
            }
            Engine::Still(_) => false,
        }
    }

    fn place(&self) -> (u64, u64, (f32, f32)) {
        let v = self.view.borrow();
        (v.geometry, v.moves.transformed, v.scroll)
    }

    /// Whether observers of the layout may have to hear something. While a
    /// document arrives, they wait for its next layout.
    fn wants_observers(&self) -> bool {
        let Engine::Live(l) = &self.engine else { return false };
        l.observes_layout()
            && !self.is_held(Instant::now())
            && (l.wants_layout_delivery() || self.is_outdated() || self.place() != self.observed)
    }

    /// When [`run`](Self::run) should be called even without input, or
    /// [`animate`](Self::animate) once it [is wanted](Self::wants_animation).
    pub fn wake_at(&self, now: Instant) -> Option<Instant> {
        // Once that has come it is for `animate`.
        self.wakes(now).into_iter().chain(self.moves_at().filter(|t| *t > now)).min()
    }

    /// The same without what CSS moves.
    fn wakes(&self, now: Instant) -> Option<Instant> {
        if self.frozen || self.is_gone() {
            return None;
        }
        let mut at = None;
        let mut add = |t: Option<Instant>| {
            at = match (at, t) {
                (Some(a), Some(b)) => Some(std::cmp::min::<Instant>(a, b)),
                (a, b) => a.or(b),
            }
        };
        if let Engine::Live(l) = &self.engine {
            add(l.due(now));
            if l.in_flight() > 0 || l.is_deaf() {
                add(Some(self.poll_at));
            }
        }
        if self.assets.waiting() || self.loading.is_some() || self.services.borrow().script_fonts.is_due() {
            add(Some(self.poll_at));
        }
        add(self.services.borrow().frames.due(now));
        if self.unread || self.has_frame_news() || self.services.borrow().paper.as_ref().is_some_and(|p| p.has_trouble() || p.has_news()) {
            add(Some(now));
        }
        if self.visible && !self.parked && matches!(self.engine, Engine::Live(_)) {
            // Once that has come it is for `animate`.
            add(self.view.borrow().glides.due().filter(|t| *t > now));
        }
        add(self.plays_at());
        add(self.again_at(now));
        add(self.search_at(now).filter(|_| self.visible));
        add(self.words_at());
        add(self.pull_at());
        add(self.read_at());
        if self.visible && self.is_held(now) && self.is_outdated() {
            add(Some(self.pace.next));
        }
        if !self.visible {
            add(Some(self.freeze_at(now)));
        }
        at
    }

    /// When a hidden page is frozen, or it is worth asking again.
    fn freeze_at(&self, now: Instant) -> Instant {
        let after = self.options.freeze_after;
        let (first, last) = (self.hidden_since + after, self.hidden_since + after * 2);
        match () {
            _ if now < first => first,
            _ if self.can_freeze() => now,
            // However long that takes: other tabs would stand still with this one.
            _ if self.pending(Duration::ZERO).locks > 0 => now + LOCKED,
            _ if now >= last => now,
            _ => last.min(now + Duration::from_secs(1)),
        }
    }

    /// What the scripts of the page wait for. `within` says which timers count,
    /// see [`lean_js::JsRuntime::pending`].
    pub fn pending(&self, within: Duration) -> lean_js::Pending {
        match &self.engine {
            Engine::Live(l) => l.pending(within),
            Engine::Still(_) => lean_js::Pending::default(),
        }
    }

    /// Whether [`Command::Freeze`] would cut nothing short: no request is under
    /// way, no worker computes, and no task waits. Timers do not count.
    pub fn can_freeze(&self) -> bool {
        !self.is_fetching() && self.pending(Duration::ZERO).can_freeze()
    }

    /// Has `waker` called, on any thread, when a message has arrived for the page
    /// from a worker or another page: [`run`](Self::run) has work then. Without
    /// one, [`wake_at`](Self::wake_at) has the page look for messages as long as
    /// there are workers.
    pub fn set_waker(&mut self, waker: Waker) {
        self.services.borrow().bell.set_outer(waker);
    }

    /// Slows down or stops what the page and its workers do by themselves, or
    /// lets them go on. [`Command::Visible`] does this too; this is for windows
    /// that are shown, but not looked at.
    pub fn set_activity(&mut self, activity: Activity) {
        if activity == Activity::Frozen {
            return self.freeze();
        }
        self.thaw();
        self.frozen = false;
        if let Engine::Live(l) = &mut self.engine {
            l.set_activity(activity);
        }
    }

    fn hidden_activity(&self) -> Activity {
        Activity::Background { min_interval: self.options.hidden_interval.as_secs_f64() * 1000.0 }
    }

    /// Has the scripts and their workers give memory back. A part of
    /// [`relieve`](crate::relieve). If memory is critical, workers of a hidden
    /// page that compute are ended.
    pub fn low_memory(&mut self, pressure: MemoryPressure) {
        let pressure = match pressure {
            MemoryPressure::None => return,
            MemoryPressure::Critical => lean_js::MemoryPressure::Critical,
            _ => lean_js::MemoryPressure::Moderate,
        };
        // A collection looks at the document. When it was packed there was one.
        if let (Engine::Live(l), None) = (&mut self.engine, &self.frost.packed) {
            l.low_memory(pressure);
        }
    }

    /// Takes what the page wants from the browser.
    pub fn take_updates(&mut self) -> Vec<Update> {
        // Hidden tabs do not refresh their layout, but the tab strip still
        // needs title changes made by background scripts.
        if self.pending.title && !self.visible && !self.frozen && !self.is_gone() {
            self.pending.title = false;
            self.update_title();
        }
        self.follow_logins();
        self.follow_words();
        self.follow_reading();
        std::mem::take(&mut self.updates)
    }

    /// How often the style sheets of shadow trees were looked for so far.
    pub fn scope_counts(&self) -> crate::ScopeCounts {
        self.services.borrow().scoped.counts
    }

    /// Why the whole page was laid out instead of what had changed, with counts.
    pub fn rebuilt(&self) -> Vec<(&'static str, usize)> {
        self.view.borrow().rebuilt.iter().map(|(why, n)| (*why, *n)).collect()
    }

    /// Whether [`take_canvas_damage`](Self::take_canvas_damage) may have
    /// something.
    pub fn has_drawn(&self) -> bool {
        let v = self.view.borrow();
        let drawn = v.images.canvases.borrow().is_drawn();
        drawn || !v.plays.damage.is_empty()
    }

    /// What scripts have drawn on canvases since the last call, and where
    /// pictures have moved, in pixels of each: the pictures in [`paint`](Self::paint) have changed without a new
    /// layout.
    pub fn take_canvas_damage(&mut self) -> Vec<(lean_paint::ImageId, lean_paint::DeviceRect)> {
        let v = &mut *self.view.borrow_mut();
        let mut out = std::mem::take(&mut v.plays.damage);
        let canvases = &mut *v.images.canvases.borrow_mut();
        if canvases.is_drawn() {
            out.append(&mut canvases.take_damage());
        }
        if let Some(t) = &mut v.transition {
            t.dirty |= !out.is_empty();
        }
        out
    }

    /// The images that stand for `<iframe>` elements which look different since
    /// the last call. Lists that have one of them must be made again.
    pub fn take_framed(&mut self) -> Vec<lean_paint::ImageId> {
        self.view.borrow().images.canvases.borrow_mut().take_framed()
    }

    /// Whether [`take_framed`](Self::take_framed) has something.
    pub fn has_framed(&self) -> bool {
        self.view.borrow().images.canvases.borrow().has_framed()
    }

    /// Puts what the frames of the page show into a list made from its layout.
    /// Without this, they are empty.
    pub fn nest_frames(&self, list: &mut lean_paint::DisplayList) {
        self.services.borrow().canvases.borrow().nest_frames(list, false);
    }

    /// Nests local frames, leaving direct far frames transparent. Returns whether
    /// any of those are in this part of the page.
    pub fn frame_backdrop(&self, list: &mut lean_paint::DisplayList) -> bool {
        self.services.borrow().canvases.borrow().backdrop(list)
    }

    /// The same with white boxes instead of black ones for the frames whose
    /// documents are in other processes, see [`far_frames`](Self::far_frames).
    pub fn nest_frames_on_white(&self, list: &mut lean_paint::DisplayList) {
        self.services.borrow().canvases.borrow().nest_frames(list, true);
    }

    /// What the page holds.
    pub fn memory(&mut self) -> SessionMemory {
        let script = match &mut self.engine {
            Engine::Live(l) => {
                let m = l.memory();
                m.heap_total + m.external + m.worker_heaps
            }
            Engine::Still(_) => 0,
        };
        let dom = self.engine.doc(|d| d.memory_usage().total()) + self.frost.packed.as_ref().map_or(0, |p| p.bytes());
        let v = self.view.borrow();
        let images = v.images.store.memory_usage();
        let canvases = v.images.canvases.borrow().bytes();
        let css = {
            let services = self.services.borrow();
            services.sheet_texts() + services.parsed_sheets()
        };
        SessionMemory {
            dom: dom + self.translations.memory(),
            styles: v.styles.as_ref().map_or(0, |s| s.memory_usage().total()) + css + v.look.memory_usage(),
            layout: v.layout.as_ref().map_or(0, |l| l.memory_usage()),
            images_encoded: images.encoded_bytes + self.services.borrow().paper.as_ref().map_or(0, |p| p.bytes.len()),
            images_decoded: images.decoded_bytes,
            canvases,
            frames: self.services.borrow().frames.bytes(),
            decoders: if self.is_framed() { 0 } else { lean_decode::memory() },
            fonts: v.fonts.as_ref().map_or(0, |f| {
                let m = f.memory_usage();
                m.registered_font_bytes + m.glyph_cache_bytes + m.lookup_bytes
            }),
            script,
            processes: 0,
        }
    }

    /// Ends the page and gives the fonts back for the next one. Script hears of
    /// it and has a moment to send a last message with `navigator.sendBeacon`
    /// or `keepalive`; these go on without the page, nothing else does. That
    /// holds for a page that was [cancelled](Cancel) after it was opened, too.
    pub fn close(mut self) -> Option<FontContext> {
        end_guests(&self.services, true);
        if let (Engine::Live(l), Some(b), false) = (&mut self.engine, &self.bridge, self.frozen) {
            // Without scripts, nobody listens, and the bridge is not there.
            if l.is_primed() {
                l.leave(&format!("{}.leave()", b.name));
            }
        }
        if self.options.load.scripts.console {
            for warning in self.security.warnings() {
                eprintln!("leanium: security: {}: {warning}", self.page_url);
            }
        }
        let PageSession { engine, view, services, .. } = self;
        drop(engine);
        drop(services);
        let fonts = view.borrow_mut().fonts.take();
        fonts
    }

    // ----- the event loop -----

    /// Identify a synchronous window.open during button release. The number
    /// is scoped to this command so a later script cannot inherit the click.
    pub fn numbered_command(&mut self, number: u64, command: Command, now: Instant) {
        if matches!(command, Command::Mouse { kind: MouseKind::Up(0), .. }) {
            self.services.borrow_mut().window_command = number;
            self.command(command, now);
            self.services.borrow_mut().window_command = 0;
        } else {
            self.command(command, now);
        }
    }

    /// Tells the page something.
    pub fn command(&mut self, command: Command, now: Instant) {
        if self.is_gone() {
            return;
        }
        if let Command::ReduceMotion(on) = command {
            // Not worth to thaw a page for.
            return self.reduce_motion(on);
        }
        if let Command::DarkMode(on) = command {
            return self.dark_mode(on);
        }
        if let Command::Covered(on) = command {
            return self.cover(on);
        }
        if matches!(command, Command::Mouse { .. } | Command::Wheel { .. } | Command::Key { .. }
            | Command::Paste { .. } | Command::Compose { .. } | Command::Drag { .. } | Command::Touch(..) | Command::Enter(..) | Command::Respell(_))
            && self.view.borrow().transition.as_ref().is_some_and(|t| t.suppressed)
        {
            self.input.cancel_pointer();
            return;
        }
        let moves_keyboard = command.moves_keyboard();
        self.pace.urgent |= !matches!(command, Command::Eval(_));
        if !matches!(command, Command::Freeze | Command::Visible(false)) {
            self.thaw();
        }
        if command.is_activation() {
            self.passage = None;
            self.used = true;
            self.touch(now);
        }
        self.before_login(&command, now);
        match command {
            Command::WindowMessage(key, origin, target, data) => {
                if !self.framed && !self.security.origin().is_opaque() && self.security.origin().to_string() == target {
                    self.stir(|js| js.window_message(&key, &origin, &data));
                }
            }
            Command::ReduceMotion(_) | Command::Covered(_) | Command::DarkMode(_) | Command::Watch(_) => {}
            Command::Mouse { kind, point, mods } => self.mouse(kind, point, mods, now),
            Command::Wheel { point, delta, mods, notched } => self.wheel(point, delta, mods, notched, now),
            Command::Key { key, mods, down, paste } => self.key(key, mods, down, paste),
            Command::Paste { key, mods, text, html, files } => {
                self.input.hosted.files = files;
                self.input.hosted.hold_html(Some(html));
                self.key(key, mods, true, Some(text));
                // It was for this one only.
                self.input.hosted.hold_html(None);
                self.input.hosted.files.clear();
            }
            Command::Drag { drag, mods, files } => self.drag(drag, mods, files),
            Command::Compose { text, caret, done, acts } => {
                self.compose(text, caret, done, acts);
            }
            Command::Choose(option) => self.choose(option),
            Command::Files { ask, paths } => self.take_files(ask, PickedFile::all_of(paths)),
            Command::Handed { ask, files } => self.take_files(ask, files),
            Command::Fullscreen(answer) => self.answer_screen(answer),
            Command::Scroll(x, y) => self.scrolled(x, y),
            Command::Resize(v) => self.resize(v),
            Command::Visible(on) => self.set_visible(on, now),
            Command::Freeze => {
                if !self.visible {
                    self.freeze();
                }
            }
            Command::Travel { url, state } => self.travel(&url, state),
            Command::Fragment(f) => {
                let mut to = self.url.clone();
                to.set_fragment(Some(&f));
                self.go_to_fragment(to, None);
            }
            Command::Eval(source) => {
                let result = match &mut self.engine {
                    Engine::Live(l) => l.eval(&source).map(|v| v.to_string()),
                    Engine::Still(_) => Err("this page runs no scripts".into()),
                };
                self.after_script();
                self.updates.push(Update::Evaluated(result));
            }
            Command::Extension(text) => {
                let ready = self.options.world.is_some() && matches!(&self.engine, Engine::Live(l) if l.is_primed());
                let text = match World::delivered(text, self.page_url.as_str(), ready) {
                    Ok(text) => text,
                    Err(request) if !request.is_empty() => return self.hear_world(request),
                    Err(_) => return,
                };
                // Something new for a page that had no extension so far.
                let begins = text.starts_with("{\"worlds\":");
                if self.options.world.is_none() && !begins {
                    return;
                }
                if begins {
                    Rc::make_mut(&mut self.options).world.get_or_insert_with(Arc::default);
                }
                let what = if begins { "begin" } else { "hear" };
                if let Engine::Live(l) = &mut self.engine {
                    if l.is_primed() {
                        let args = [what.to_owned(), text].map(lean_js::JsValue::String);
                        l.run(|js| js.bootstrap_task("world", &args).map(drop));
                    }
                }
                self.after_script();
            }
            Command::ExtensionIn { frame, text } => self.tell_frame(frame, text),
            Command::FindSelection => {
                let text = self.selection_for_find();
                self.updates.push(Update::FindSelection(text));
            }
            Command::Find(what) => self.find(&what),
            Command::FindNext { back } => self.find_next(back),
            Command::Look { scale, left, top } => {
                let sound = scale >= 1.0 && scale.is_finite() && left.is_finite() && top.is_finite();
                if sound {
                    self.call(&format!("looks({scale},{left},{top})"));
                }
            }
            Command::Block(point) => {
                let block = self.block_at(point);
                self.updates.push(Update::Block(block));
            }
            Command::Contains(text) => {
                self.refresh_now();
                let all = self.text();
                self.updates.push(Update::Contains(all.contains(&text)));
            }
            Command::Permission { number, answer } if self.answer_frame(number, &answer) => {}
            Command::Permission { number, answer } => {
                self.end_small(number);
                self.hold_pointer(number, answer.as_deref());
                self.stir(|js| js.permission_answered(number, answer.as_deref()));
            }
            Command::Print { keep } => self.print(0, Some(now), keep, false, 100),
            Command::PrintWith { job, keep, backgrounds, percent } => self.print(job, Some(now), keep, backgrounds, percent),
            Command::FillAddress(field, address) => self.fill_address(field, &address),
            Command::Fill { field, name, password } => self.fill_login(field, &name, &password),
            Command::FillNew { field, password } => self.fill_new(field, &password),
            Command::Access(on) => self.read_aloud(on),
            Command::Touch(node, touch) => self.touch_node(node, touch),
            Command::Enter(node, text) => self.enter_text(node, &text),
            Command::Service(old, text) => self.service_reply(old, &text),
            Command::Spell(on) => self.spell(on),
            Command::Video(token, action) => self.video_choice(token, action),
            Command::Respell(word) => self.respell(&word),
            Command::Stage(what) => self.work_stage(what),
            Command::Leave => {
                let stays = self.asks_to_stay();
                self.updates.push(Update::Leave(!stays));
            }
        }
        if moves_keyboard {
            self.keep_turn();
        }
        self.turn = 0;
        self.give_keyboard();
        if self.frozen && !self.frost.is_asleep() {
            self.put_aside(false);
        }
    }

    /// Runs what is due: results from the network, timers. Returns after a few
    /// milliseconds unless a single task takes longer.
    pub fn run(&mut self, now: Instant) {
        if self.frozen || self.is_gone() {
            return;
        }
        if !self.visible && now >= self.freeze_at(now) {
            return self.freeze();
        }
        self.view.borrow_mut().end_frame();
        self.pull(now);
        self.play(now);
        let mut arrived = false;
        let was_parsing = self.is_parsing();
        self.unread = false;
        if matches!(self.engine, Engine::Still(_)) && self.loading.is_some() {
            let step = self.advance(Duration::ZERO);
            self.unread = step == Some(Advance::Moved);
            arrived = self.unread;
            self.absorb_edits();
            self.follow_security();
            if self.loading.as_ref().is_some_and(|l| l.is_parsed() && !l.is_busy() && l.assets.is_empty()) {
                // Only a script engine has players.
                if self.has_players() {
                    self.go_live();
                } else {
                    self.loading = None;
                }
            }
        }
        if let Engine::Live(l) = &mut self.engine {
            let before = l.in_flight();
            l.turn(SLICE, now);
            arrived |= l.in_flight() != before;
            if l.loaded() && l.in_flight() == 0 && !self.settled_pool {
                self.settled_pool = true;
                l.shrink_pool(IDLE_WORKERS);
            }
            self.after_script();
        }
        if let Engine::Live(l) = &mut self.engine {
            l.step_guests(now);
        }
        self.follow_loading(was_parsing);
        self.follow_frames();
        arrived |= self.receive_assets(Duration::ZERO);
        self.use_fonts(false);
        self.tell_fonts();
        self.answer_fonts();
        self.go_again(now);
        self.tell_trouble();
        self.follow_paper();
        self.follow_stage();
        // The longer nothing comes, the less often it is worth looking.
        self.poll = if arrived { Duration::from_millis(2) } else { (self.poll * 2).min(self.longest_poll()) };
        self.poll_at = Instant::now() + self.poll;
        if self.visible {
            self.follow_search(Instant::now());
            self.take_steps();
        }
    }

    /// Runs the callbacks of `requestAnimationFrame` and of observers, and says
    /// what was scrolled; once per frame, before [`refresh`](Self::refresh).
    pub fn animate(&mut self) {
        if !self.wants_animation() {
            return;
        }
        let now = Instant::now();
        self.begin_frame(now);
        {
            let v = &mut *self.view.borrow_mut();
            v.framed_at = Some(now);
            v.glide(now);
        }
        self.page_moved();
        self.tell_scrolled(Instant::now());
        self.move_on(now);
        self.tell_moves();
        if let Engine::Live(l) = &mut self.engine {
            l.animation_frame();
        }
        self.after_script();
        if self.wants_observers() {
            // The layout is due anyway, and may be no news to them.
            self.refresh();
        }
        if self.wants_observers() {
            if let Engine::Live(l) = &mut self.engine {
                self.view.borrow_mut().observing = true;
                l.deliver_layout();
                self.view.borrow_mut().observing = false;
            }
            self.observed = self.place();
            self.after_script();
        }
        if !self.wants_animation() {
            self.view.borrow_mut().framed_at = None;
        }
    }

    /// Collects what a script has done: changes, messages, output.
    fn after_script(&mut self) {
        self.view.borrow_mut().end_task();
        for _ in 0..50 {
            let mutations = match &mut self.engine {
                Engine::Live(l) => l.take_mutations(),
                Engine::Still(_) => return,
            };
            self.follow_security();
            self.follow_opening();
            self.absorb(mutations);
            self.follow_screen();
            self.pending.changes.append(&mut self.view.borrow_mut().states_told);
            let (messages, console) = {
                let v = &mut *self.view.borrow_mut();
                (std::mem::take(&mut v.messages), std::mem::take(&mut v.console))
            };
            for (level, text) in console {
                self.updates.push(Update::Console(format!("{level:?}: {text}")));
            }
            self.show_drawn();
            if messages.is_empty() {
                break;
            }
            for m in messages {
                self.message(m);
            }
        }
        let wants = std::mem::take(&mut self.view.borrow_mut().wants);
        for wish in wants {
            self.note_small(&wish);
            self.note_pointer(&wish);
            self.updates.push(Update::Permission(Box::new(wish)));
        }
        self.follow_sheets();
        self.follow_iterations();
        if self.listens_now() != self.listens {
            self.update_listens();
        }
        if self.services.borrow().canvas_fonts.is_new && self.view.borrow().styles.is_some() {
            self.find_assets(&[]);
        }
        self.page_moved();
    }

    /// Script may have opened the document anew. It has the URL of the one whose
    /// script did that then, and the bridge has to listen again.
    fn follow_opening(&mut self) {
        if !std::mem::take(&mut self.view.borrow_mut().opened) {
            return;
        }
        if let (Engine::Live(l), Some(b)) = (&mut self.engine, &self.bridge) {
            l.eval(&format!("{}.opened({})", b.name, js_string(self.url.as_str()))).ok();
        }
    }

    /// Notes the elements that have another canvas or picture of a frame.
    fn show_drawn(&mut self) {
        let shown = self.services.borrow().canvases.borrow_mut().take_shown();
        if !shown.is_empty() {
            let v = &mut *self.view.borrow_mut();
            self.engine.doc(|d| v.arrived.extend(shown.into_iter().filter(|n| connected(d, *n))));
            self.pending.arrived |= !v.arrived.is_empty();
            v.layout_version = None;
        }
    }

    /// Takes over the policies that scripts have added.
    fn follow_security(&mut self) {
        let now = self.services.borrow().page.security.clone();
        if Arc::ptr_eq(&now, &self.security) {
            return;
        }
        self.security = now;
        if let Some(f) = &mut self.assets.fetcher {
            f.set_page(&self.security);
        }
        self.view.borrow().images.drawings.borrow_mut().set_page(&self.security);
    }

    /// Handles a message of the bridge.
    fn message(&mut self, m: view::Message) {
        let arg = |i: usize| m.args.get(i).cloned().unwrap_or_default();
        let number = |i: usize| m.args.get(i).and_then(|a| a.parse::<f64>().ok()).unwrap_or(0.0);
        let node = m.nodes.first().copied();
        match m.kind.as_str() {
            // `print()`: once for each click or key press.
            "print" => {
                let touched = self.services.borrow().touched.filter(|t| t.elapsed() < Duration::from_secs(2));
                // It ends in a file, which a sandbox may forbid to save.
                let boxed = || self.sandboxed("allow-modals") || self.sandboxed("allow-downloads");
                if touched.is_some() && touched != self.printed && !boxed() {
                    self.printed = touched;
                    self.print(0, touched, true, false, 100);
                }
            }
            "world" => self.hear_world(arg(0)),
            "focus" => self.focus_told(node),
            "activate" => {
                if let Some(n) = node {
                    self.activate(n, m.clicked);
                }
            }
            "select" => {
                if node.is_some() && node == self.input.focus {
                    self.selection_from_script(number(0) as usize, number(1) as usize);
                }
            }
            "indeterminate" => {
                if let Some(n) = node {
                    self.set_mixed(n, arg(0) == "1");
                }
            }
            "field" => {
                if let Some(field) = node {
                    self.field_by_script(field, &m.args);
                }
            }
            "submit" => {
                if let Some(form) = node {
                    self.submit(form, m.nodes.get(1).copied());
                }
            }
            "reset" => {
                if let Some(form) = node {
                    self.reset_form(form);
                }
            }
            "go" => {
                if let Some(url) = resolve_link(&self.page_url, &self.base, &arg(0)) {
                    let bare = |u: &Url| u.as_str().split('#').next().unwrap_or("").to_owned();
                    if url.fragment().is_some() && bare(&url) == bare(&self.url) {
                        return self.go_to_fragment(url, None);
                    }
                    self.navigate(url, None, false, arg(1) == "1", None, false);
                } else if let Some(url) = made::made_url(&arg(0)) {
                    self.go_to_made(url, m.made, false, arg(1) == "1", None);
                } else {
                    self.lead_outside(Url::parse(&arg(0)).ok().as_ref());
                }
            }
            "open" => {
                // One window for each click or key.
                let touched = self.services.borrow_mut().touched.take();
                if !touched.is_some_and(|at| at.elapsed() < crate::frames::ACTIVATION) {
                    let why = "Warn: a window was not opened, as the user has not clicked or typed";
                    return self.updates.push(Update::Console(why.into()));
                }
                if let Some(url) = resolve_link(&self.page_url, &self.base, &arg(0)) {
                    let policy = (arg(1) == "noreferrer").then_some(ReferrerPolicy::NoReferrer);
                    self.navigate(url, None, true, false, policy, false);
                } else if let Some(url) = made::made_url(&arg(0)) {
                    self.go_to_made(url, m.made, true, false, None);
                } else {
                    return self.lead_outside(Url::parse(&arg(0)).ok().as_ref());
                }
                // It is used up, but the user has asked for this one, also if it is a file.
                if let Some(Update::Navigate { to, new_tab: true, .. }) = self.updates.last_mut() {
                    to.touched = to.touched.or(touched);
                }
            }
            "test input" => {
                if let Some(inputs) = &mut self.inputs {
                    inputs.extend(driver::Input::new(m.args.into_iter()));
                }
            }
            "reload" => self.updates.push(Update::Reload(self.security.space())),
            "travel" => self.updates.push(Update::Travel(number(0) as i32)),
            "fragment" => self.follow_fragment(),
            "opened" => {
                let own = |u: &Url| u.origin().ascii_serialization() == self.security.origin().to_string();
                if let Some(url) = Url::parse(&arg(0)).ok().filter(own) {
                    self.same_document(url, self.entry, false);
                }
            }
            "push" | "replace" => {
                // The script behind this message runs in the page.
                let text = arg(0);
                if text.len() > MOST_URL {
                    return self.security.warn("the address of a script is too long for the history: the one before stays".into());
                }
                let Some(url) = Url::parse(&text).ok().filter(|u| may_become(self.security.made_url().unwrap_or(&self.page_url), u)) else { return };
                let push = m.kind == "push";
                let entry = if push { self.last_entry + 1 } else { self.entry };
                self.states.put(self.entry, entry, m.state);
                self.same_document(url, entry, push);
            }
            _ => {}
        }
    }

    fn listens_now(&self) -> Listens {
        let blocks = |t| matches!(&self.engine, Engine::Live(l) if l.js().listening(t) == Listening::Active);
        let (no_swipe, no_bounce) = self.beyond();
        Listens {
            keys: self.heard(&["keydown", "keypress", "keyup", "paste"])
                || self.input.focus.is_some()
                || self.host_now().is_some()
                || self.input.selection.is_some()
                || self.has_chosen(),
            // Over an element that scrolls, the page decides who moves.
            wheel: self.heard(&["wheel", "mousewheel"]) || self.input.over_scroller,
            blocking_wheel: blocks("wheel") || blocks("mousewheel") || self.input.over_scroller,
            editing: self.input.edit.is_some()
                || self.host_now().is_some()
                || self.input.focus.and_then(|f| self.frame(f)).is_some_and(|s| s.editing),
            unload: self.heard(&["beforeunload"]) || self.paper_touched(),
            no_pinch: self.input.no_pinch,
            no_swipe,
            no_bounce,
        }
    }

    /// Fires `beforeunload`, and if the page minds, asks the user. Returns
    /// whether the user stays. A page that nobody has used is not heard.
    fn asks_to_stay(&mut self) -> bool {
        if self.used && self.paper_unsaved() && self.options.load.dialogs.would_ask() {
            return !self.options.load.dialogs.confirm_leave(crate::dialogs::named(self.security.origin()));
        }
        if !self.used || !self.heard(&["beforeunload"]) || !self.options.load.dialogs.would_ask() {
            return false;
        }
        let (Engine::Live(l), Some(b)) = (&mut self.engine, &self.bridge) else { return false };
        let minds = l.eval(&format!("{}.unloading()", b.name)).is_ok_and(|v| v.to_string() == "true");
        self.after_script();
        if !minds {
            return false;
        }
        let origin = crate::dialogs::named(self.security.origin());
        // Time the user takes is not that of a script, and none runs.
        !self.options.load.dialogs.confirm_leave(origin)
    }

    fn update_listens(&mut self) {
        let now = self.listens_now();
        let told = self.updates.iter().rev().find_map(|u| match u {
            Update::Listens(l) => Some(*l),
            _ => None,
        });
        if now != self.listens || told.is_some_and(|t| t != now) || (now.blocking_wheel && told.is_none()) {
            self.listens = now;
            self.updates.push(Update::Listens(now));
        }
    }

    /// Drops the files of controls that are gone.
    fn tidy_files(&self) {
        let files = &mut self.services.borrow_mut().files;
        if let Engine::Live(l) = &self.engine {
            l.js().with_view(|view| files.tidy(view));
        }
    }

    /// Turns what `lean_js` recorded into what `lean_style` wants to know.
    fn absorb(&mut self, m: Mutations) {
        self.translations.observe(&m);
        if let Engine::Live(l) = &mut self.engine {
            // No record tells of these.
            let (services, view) = (&self.services, &self.view);
            let news = l.js().with_view(|dom| {
                let news = services.borrow_mut().scoped.news(dom);
                let look = &mut view.borrow_mut().look;
                match &news {
                    Some(news) => news.iter().for_each(|n| look.tell(n.clone())),
                    None => look.lose(),
                }
                (dom.adopted_version(), news)
            });
            let Some((version, news)) = news else { return };
            self.pending.all |= news.is_none();
            let news = news.unwrap_or_default();
            self.pending.sheets |= std::mem::replace(&mut self.adopted, version) != version;
            if !news.is_empty() {
                self.pending.changes.extend(news);
                self.restate();
            }
        }
        if m.overflowed {
            self.look_again(&m);
            self.look_for_passwords(&m);
            self.acquit_all();
            self.pending.all = true;
            self.pending.more_freed = true;
            self.pending.layout = true;
            self.pending.images = true;
            self.pending.title = true;
            if let Some(b) = &mut self.before {
                *b = Before::default();
                self.engine.doc(|d| b.put_tree(d, d.root()));
                self.known.extend(b.handlers.drain());
            }
            self.services.borrow_mut().frames.stale = true;
            return;
        }
        if m.records.is_empty() {
            return;
        }
        self.look_again(&m);
        self.look_for_passwords(&m);
        if !self.services.borrow().files.is_empty() {
            self.tidy_files();
        }
        let p = &mut self.pending;
        let mut fresh = Before::default();
        let before = self.before.as_mut().unwrap_or(&mut fresh);
        let view = self.view.clone();
        let mut view = view.borrow_mut();
        let v = &mut *view;
        let mut inserted = HashSet::new();
        self.engine.doc(|doc| {
            for record in &m.records {
                match *record {
                    MutationRecord::Attribute { element, name } => {
                        let class = name == a::CLASS;
                        let old = if class || name == a::ID { before.get(element, class) } else { None };
                        before.put(doc, element);
                        if !connected(doc, element) {
                            continue;
                        }
                        let name = doc.atom_str(name);
                        if shows_itself(name) {
                            // Its picture may be another one now.
                            v.images.by_node.remove(&element);
                            p.images = true;
                        }
                        p.changes.push(StyleChange::Attribute { node: element, name: name.into(), old });
                    }
                    MutationRecord::ChildInserted { parent, child } => {
                        if !connected(doc, child) {
                            continue;
                        }
                        p.title |= matches!(doc.tag(parent), Some(a::TITLE | a::HEAD));
                        if inserted.insert(child) {
                            before.put_tree(doc, child);
                            p.changes.push(StyleChange::Inserted { node: child });
                        }
                    }
                    MutationRecord::ChildRemoved { parent, child } => {
                        if !connected(doc, parent) {
                            continue;
                        }
                        p.title |= matches!(doc.tag(parent), Some(a::TITLE | a::HEAD));
                        let mut nodes = vec![child];
                        if doc.is_alive(child) && !connected(doc, child) {
                            nodes.extend(below(doc, child));
                        }
                        // A `next` that is no child of the parent stands for
                        // an unknown position.
                        let next = Some(doc.root());
                        p.changes.push(StyleChange::Removed { parent, next, nodes: nodes.into() });
                    }
                    MutationRecord::Text { node } => {
                        if !connected(doc, node) {
                            continue;
                        }
                        let parent = doc.parent(node);
                        p.title |= parent.is_some_and(|p| doc.tag(p) == Some(a::TITLE));
                        p.changes.push(StyleChange::Text { node });
                    }
                    MutationRecord::Freed { node } => {
                        p.freed.push(node);
                        v.states.remove(node);
                        v.images.by_node.remove(&node);
                        v.scrolls.remove(&node);
                        v.glides.forget(node);
                    }
                }
            }
        });
        drop(view);
        self.known.extend(before.handlers.drain());
        {
            let frames = &mut self.services.borrow_mut().frames;
            let removed = || m.records.iter().any(|r| matches!(r, MutationRecord::ChildRemoved { .. }));
            frames.stale |= std::mem::take(&mut before.frames) || !frames.is_empty() && removed();
        }
        if self.input.focus.is_some_and(|n| !self.engine.doc(|d| connected(d, n))) {
            self.input.focus = None;
            self.input.edit = None;
            self.update_listens();
        }
    }

    /// Changes an attribute as the browser does for input, so that script is
    /// not told. `None` removes it.
    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) {
        let same = self.engine.doc(|d| d.attr_by_name(node, name) == value);
        if same {
            return;
        }
        let change = self.engine.doc(|d| StyleChange::attribute(d, node, name));
        self.before_edit();
        self.engine.edit(|d| {
            let _ = match value {
                Some(v) => d.set_attr(node, name, v),
                None => d.remove_attr(node, name).map(drop),
            };
        });
        self.touched(change);
    }

    /// Puts something into an `<input>`, as the user does it. `None` takes it back to what the
    /// markup says, which stays as it is in any case.
    fn set_value(&mut self, node: NodeId, value: Option<&str>) {
        if self.engine.doc(|d| d.typed_value(node) == value) {
            return;
        }
        self.before_edit();
        self.engine.edit(|d| {
            let _ = d.set_typed_value(node, value);
        });
        self.touched(StyleChange::value(node));
    }

    /// The document will be changed behind the back of script.
    fn before_edit(&mut self) {
        // The records of what script did end there.
        let kept = self.view.borrow().look.is_kept();
        self.version(if kept { Probe::Gather } else { Probe::Shadow });
    }

    /// The document was changed behind the back of script.
    fn touched(&mut self, change: StyleChange) {
        self.touched_many([change]);
    }

    fn touched_many(&mut self, changes: impl IntoIterator<Item = StyleChange>) {
        {
            let mut view = self.view.borrow_mut();
            for change in changes {
                view.look.tell(change.clone());
                self.pending.changes.push(change);
            }
        }
        self.version(Probe::Edited);
        self.restate();
    }

    /// Styles and layout that scripts got so far are out of date.
    fn restate(&mut self) {
        let mut v = self.view.borrow_mut();
        v.style_version = None;
        v.layout_version = None;
    }

    /// The version of the document, as the host of the scripts sees it.
    fn version(&mut self, why: Probe) -> Option<u64> {
        let Engine::Live(l) = &mut self.engine else { return None };
        let look = &mut self.view.borrow_mut().look;
        let (services, pending) = (&self.services, &mut self.pending);
        l.js().with_view(|dom| {
            match why {
                Probe::Gather => pending.changes.extend(look.gather(dom, &mut services.borrow_mut().scoped)),
                Probe::Shadow => match services.borrow_mut().scoped.news(dom) {
                    Some(news) => pending.changes.extend(news),
                    None => pending.all = true,
                },
                Probe::Edited => {
                    look.goes_to(dom.version);
                    services.borrow_mut().scoped.goes_to(dom.version);
                }
                Probe::Fresh => look.note(dom.version),
            }
            dom.version
        })
    }

    /// Brings styles and layout up to date. Returns whether there is a new
    /// layout to paint. Does nothing if nothing changed.
    pub fn refresh(&mut self) -> bool {
        self.meet_fragment();
        self.meet_passage();
        let new = !self.is_held(Instant::now()) && self.refresh_now();
        self.reach_target();
        let new = self.seek_caret() || new;
        let new = self.follow_highlights() || new;
        let new = self.follow_selection() || new;
        self.view.borrow_mut().end_frame();
        new
    }

    /// The same, but a layout for another size of the window stops at `until`.
    /// The page [is unfinished](Self::is_unfinished) then and looks as before;
    /// the next call goes on.
    pub fn refresh_until(&mut self, until: Instant) -> bool {
        self.view.borrow_mut().until = Some(until);
        let new = self.refresh();
        self.view.borrow_mut().until = None;
        new
    }

    /// For when there is time: finds out what makes the next change of styles
    /// fast, such as the first `:hover`.
    pub fn prepare(&mut self) {
        if self.is_outdated() || self.frozen {
            return;
        }
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        let Some(styles) = &mut v.styles else { return };
        let live = matches!(self.engine, Engine::Live(_));
        self.engine.view(|doc, view| {
            if live && services.refresh_sheets(&v.cx, doc) {
                // They were packed.
                services.follow_scopes(&v.cx, doc, view, None);
            }
            let defined = |n| view.is_some_and(|v| v.is_defined(n));
            let sheets = services.sheets(&defined);
            let cx = v.cx.clone();
            let result = styles.restyle(doc, &sheets.dress(&cx, Some(&v.states)), sheets.document, &[]);
            debug_assert!(result.changed.is_empty());
        });
    }

    /// Whether [`refresh_until`](Self::refresh_until) has something left to do.
    pub fn is_unfinished(&self) -> bool {
        self.view.borrow().is_unfinished()
    }

    /// Lays out what the user has come near to, if the page has
    /// `content-visibility: auto`.
    fn show_near(&mut self) {
        if !self.view.borrow().leaves_out {
            return;
        }
        self.keep_relevant();
        let live = matches!(self.engine, Engine::Live(_));
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        self.engine.view(|doc, view| {
            if live && services.refresh_sheets(&v.cx, doc) {
                services.follow_scopes(&v.cx, doc, view, None);
            }
            let defined = |n| view.is_some_and(|v| v.is_defined(n));
            v.show_near(doc, services.sheets(&defined));
        });
    }

    /// Has the box of a node made, wherever it is.
    fn reveal(&mut self, node: NodeId) {
        let live = matches!(self.engine, Engine::Live(_));
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        self.engine.view(|doc, view| {
            if live && services.refresh_sheets(&v.cx, doc) {
                services.follow_scopes(&v.cx, doc, view, None);
            }
            let defined = |n| view.is_some_and(|v| v.is_defined(n));
            v.reveal(doc, services.sheets(&defined), node);
        });
    }

    fn keep_relevant(&self) {
        let ends = self.input.selection.iter().flat_map(|s| [s.from.node, s.to.node]);
        self.view.borrow_mut().kept = self.input.focus.into_iter().chain(ends).collect();
    }

    fn refresh_now(&mut self) -> bool {
        if self.frost.bare || self.frost.packed.is_some() || !self.is_outdated() {
            return false;
        }
        let started = Instant::now();
        if self.translations.retry_restore() {
            self.translate_text(None);
        }
        let mut new = self.update();
        // The layout has other things above what is seen, or begins elsewhere.
        self.page_moved();
        if self.follow_layout() {
            new |= self.update();
        }
        if self.is_parsing() {
            let now = Instant::now();
            self.pace.next = now + self.pace.gap.max((now - started) * 10).min(PACE.1);
            self.pace.gap = (self.pace.gap * 2).min(PACE.1);
        }
        self.pace.urgent = false;
        new
    }

    fn update(&mut self) -> bool {
        let version = if self.view.borrow().computed { self.version(Probe::Gather) } else { None };
        let pending = std::mem::take(&mut self.pending);
        if pending.all || pending.layout || pending.size || pending.sheets || self.is_parsing() {
            self.translations.invalidate();
        }
        self.keep_relevant();
        let possible = !self.is_too_deep();
        if possible {
            let scripted = self.view.borrow().computed;
            let full = pending.all || pending.layout || self.view.borrow().layout.is_none();
            let changes = self.restyle(&pending, version);
            // New styles can bring backgrounds or show pictures that were
            // hidden, and new text can need another font.
            // Which picture is best can depend on the size of the window.
            let known = changes.as_deref().filter(|_| !pending.size);
            let roots = self.engine.doc(|doc| self.places(doc, known));
            if !roots.is_empty() {
                self.find_assets(&roots);
            }
            let services = self.services.borrow();
            let v = &mut *self.view.borrow_mut();
            v.computed = false;
            self.engine.view(|doc, view| {
                let defined = |n| view.is_some_and(|v| v.is_defined(n));
                let sheets = services.sheets(&defined);
                match changes {
                    _ if scripted => {
                        if full {
                            v.look.relayout();
                        }
                        v.catch_up(doc, sheets);
                    }
                    Some(mut changes) if !full => {
                        if pending.size {
                            changes.extend(v.arrived.drain(..).map(Change::Content));
                        }
                        if !changes.is_empty() || v.is_resized() || v.wants_update() {
                            v.update(doc, sheets, &changes);
                        }
                    }
                    _ => v.lay_out(doc, sheets),
                }
            });
        }
        if possible {
            self.tell_paint();
        }
        if pending.title {
            self.update_title();
        }
        let generation = self.generation();
        let new = generation != self.seen;
        self.seen = generation;
        if new {
            self.base = self.engine.doc(|d| self.security.base(d));
        }
        if self.has_scripts() {
            if let Some(current) = self.version(if possible { Probe::Fresh } else { Probe::Gather }) {
                let mut v = self.view.borrow_mut();
                v.style_version = Some(current);
                v.layout_version = Some(current).filter(|_| !v.is_unfinished());
            }
        }
        if new {
            self.load_near();
            if self.pending.any() {
                self.restate();
            }
        }
        self.find_sheets();
        self.place_frames();
        if let Some(node) = self.show.take() {
            self.scroll_into_view(node, ScrollAlign::Nearest);
        }
        new
    }

    /// Tells script when the document was first shown, and first with content.
    fn tell_paint(&mut self) {
        let Engine::Live(l) = &mut self.engine else { return };
        let shown = self.view.borrow().shown;
        if shown == (true, true) || !self.visible || !l.js().has_context() {
            return;
        }
        let content = l.js().with_document(|doc| {
            let body = below(doc, doc.root()).find(|&n| doc.tag(n) == Some(a::BODY));
            body.is_some_and(|body| {
                let text = |n| doc.text(n).is_some_and(|t| !t.trim().is_empty());
                let hidden = |n| doc.parent(n).is_some_and(|p| matches!(doc.tag(p), Some(a::SCRIPT | a::STYLE)));
                below(doc, body).any(|n| matches!(doc.tag(n), Some(a::IMG | a::CANVAS | a::SVG)) || text(n) && !hidden(n))
            })
        });
        if self.options.painted_is_told {
            self.view.borrow_mut().presence.unpainted = Some((content, Instant::now()));
        } else {
            self.report_paint(content, Duration::ZERO);
        }
    }

    /// Makes the entries for what is shown, with or without content.
    fn report_paint(&mut self, content: bool, late: Duration) {
        let shown = self.view.borrow().shown;
        let Engine::Live(l) = &mut self.engine else { return };
        for contentful in [false, true] {
            if if contentful { content && !shown.1 } else { !shown.0 } {
                l.run(|js| {
                    let at = (js.now() - late.as_secs_f64() * 1000.0).max(0.0);
                    js.record_performance(PerformanceRecord::Paint { contentful, at });
                });
            }
        }
        self.view.borrow_mut().shown = (true, content);
    }

    /// The newest layout is on the screen, and has been for `late`, as a script may
    /// have run meanwhile. Returns whether scripts have heard of that, after which there may be something to send.
    pub fn painted(&mut self, late: Duration) -> bool {
        if !self.visible || self.frozen || self.is_covered() {
            return false;
        }
        let Some((content, since)) = self.view.borrow_mut().presence.unpainted.take() else { return false };
        self.report_paint(content, late.min(since.elapsed()));
        self.after_script();
        true
    }

    /// Applies the changes to the styles. Returns what that means for the
    /// layout; `None` if everything may be different.
    fn restyle(&mut self, pending: &Pending, version: Option<u64>) -> Option<Vec<Change>> {
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        let live = matches!(self.engine, Engine::Live(_));
        v.keep_time();
        let look = live || !std::mem::replace(&mut self.sheets_done, self.loading.is_none());
        let done = self.sheets_done && !live;
        self.engine.view(|doc, view| {
            let sheets_changed = (look || pending.size || pending.sheets) && services.refresh_sheets(&v.cx, doc);
            // Scripts had this computed, perhaps before the last change.
            let stale = version.is_none() || v.style_version != version || sheets_changed;
            let changes = &pending.changes;
            if !v.computed {
                services.follow_scopes(&v.cx, doc, view, Some(&changes[..]).filter(|_| !pending.all));
            } else if stale {
                services.follow_scopes(&v.cx, doc, view, v.look.told());
            }
            if done && !services.depend_on_media() {
                // Nobody will ask for the texts again.
                services.css = Default::default();
            }
            let defined = |n| view.is_some_and(|v| v.is_defined(n));
            let sheets = services.sheets(&defined);
            if sheets_changed {
                v.style_version = None;
            }
            if v.computed {
                if stale {
                    v.follow(doc, sheets);
                }
                return v.touched.replace(Vec::new());
            }
            let cx = v.cx.clone();
            let cx = sheets.dress(&cx, Some(&v.states));
            let Some(styles) = v.styles.as_mut().filter(|_| !pending.all) else {
                v.style_all(doc, sheets, Some(pending.freed.clone()).filter(|_| !pending.more_freed));
                return None;
            };
            v.states_changed.clear();
            v.touched = Some(Vec::new());
            if changes.is_empty() && !sheets_changed && !pending.size && !pending.sheets {
                return Some(v.arrived.iter().map(|n| Change::Content(*n)).collect());
            }
            if styles.has_animations() {
                styles.forget_freed(pending.freed.iter().copied());
            }
            let result = styles.restyle(doc, &cx, sheets.document, changes);
            for_layout(doc, styles, changes, &result, &v.arrived)
        })
    }

    /// The outermost displayed elements that changes may have given new
    /// pictures or text.
    fn places(&self, doc: &Document, changes: Option<&[Change]>) -> Vec<NodeId> {
        let everything = || vec![doc.root()];
        let Some(changes) = changes else { return everything() };
        if self.assets.shown && changes.len() > MANY_CHANGES {
            return everything();
        }
        let v = self.view.borrow();
        let Some(styles) = &v.styles else { return Vec::new() };
        let nodes: HashSet<NodeId> = changes
            .iter()
            .filter_map(|c| match *c {
                Change::Style(_, Damage::Invisible) => None,
                Change::Style(n, _) | Change::Inserted(n) | Change::Content(n) => Some(n),
                _ => None,
            })
            .filter_map(|n| if doc.is_element(n) { Some(n) } else { doc.parent(n) })
            .map(|n| doc.shadow_host(n).unwrap_or(n))
            // A `<source>` decides about its neighbour.
            .map(|n| if doc.tag(n) == Some(a::SOURCE) { doc.parent(n).unwrap_or(n) } else { n })
            .collect();
        let outermost = |n: &NodeId| !above(doc, *n).any(|a| nodes.contains(&a));
        nodes.iter().copied().filter(outermost).filter(|n| displayed(doc, styles, *n)).collect()
    }

    fn update_title(&mut self) {
        let title = self.engine.doc(|doc| {
            let node = doc
                .descendants(doc.root())
                .find(|&n| doc.tag(n) == Some(a::TITLE) && doc.is_html_element(n));
            let text = node.map(|n| doc.text_content(n)).unwrap_or_default();
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        });
        if title != self.title {
            self.title = title;
            self.updates.push(Update::Title(self.title.clone()));
        }
    }

    /// The visible text: boxes on lines of their own, whitespace collapsed,
    /// with what is typed into controls.
    fn text(&self) -> String {
        let v = self.view.borrow();
        let Some(styles) = &v.styles else { return String::new() };
        let raw = self.engine.doc(|doc| {
            let mut out = String::new();
            walk_shown(doc, doc.root(), |n| {
                if let Some(t) = doc.text(n).filter(|_| doc.is_text(n)) {
                    out.push_str(t);
                    return true;
                }
                let Some(st) = styles.get(n) else { return true };
                if st.layout.display == Display::None {
                    return false;
                }
                if !matches!(st.layout.display, Display::Inline | Display::Contents) {
                    out.push(' ');
                }
                if doc.tag(n) == Some(a::INPUT) {
                    out.push_str(doc.current_value(n).unwrap_or(""));
                }
                if doc.tag(n) == Some(a::TEXTAREA) && doc.is_html_element(n) {
                    out.push_str(&doc.textarea_value(n));
                    return false;
                }
                true
            });
            out
        });
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    // ----- images and fonts -----

    /// Results from the network are looked for at least this often. While the
    /// page loads, scripts wait for each other.
    fn longest_poll(&self) -> Duration {
        let loading = self.loading.is_some() || matches!(&self.engine, Engine::Live(l) if !l.loaded());
        Duration::from_millis(if loading { 4 } else { 32 })
    }

    fn fetch(&mut self, asset: Asset, job: crate::pool::Job) {
        self.follow_security();
        let (client, security, budget) = (&self.client, &self.security, &self.budget);
        let pool = self
            .assets
            .fetcher
            .get_or_insert_with(|| asset_fetcher(client, security, budget, ASSET_WORKERS, &Wake::default()));
        self.assets.in_flight += 1;
        self.assets.fonts_in_flight += usize::from(matches!(asset, Asset::Font { .. }));
        pool.submit(asset, job);
        self.poll = Duration::from_millis(2);
        self.poll_at = Instant::now();
    }

    /// Looks below `roots` for pictures and fonts that are not there yet and
    /// sends for them.
    fn find_assets(&mut self, roots: &[NodeId]) {
        let opts = &self.options.load;
        let mut jobs = Vec::new();
        {
            let v = &mut *self.view.borrow_mut();
            let Some(styles) = &v.styles else { return };
            let services = &mut *self.services.borrow_mut();
            let (pictures, asked, own) = (&mut services.pictures, &services.canvas_fonts.asked, &mut services.script_fonts);
            services.canvas_fonts.is_new = false;
            let assets = &mut self.assets;
            let (registered, origin) = (v.fonts.as_ref(), origin(&self.page_url));
            let (cx, base, images, arrived) = (&v.cx, &self.base, &mut v.images, &mut v.arrived);
            let mut brought = Vec::new();
            self.engine.doc(|doc| {
                let rules = styles.font_faces();
                own.prune(rules);
                let explicit = std::mem::take(&mut own.explicit);
                if opts.load_fonts && rules.iter().any(|r| !own.requested(r)) {
                    let mut needed = fonts::needed(doc, styles, roots);
                    needed.extend(asked.iter().flat_map(|(font, text)| fonts::needed_by(rules, font, text)));
                    // Give requests already reported as loading their reserved places first.
                    let direct = explicit.iter().filter(|face| rules.contains(face));
                    for face in direct.chain(needed.into_iter().filter_map(|i| rules.get(i))) {
                        let Some(rule) = own.record(face, true) else { continue };
                        if let Some(font) = own.of_rule(face) {
                            // It is here, unless the page before had others.
                            if registered.is_some_and(|f| fonts::is_here(f, &origin, face)) {
                                own.finished(rule);
                            } else {
                                assets.fonts.push(PendingFont { rule, face: face.clone(), url: font.url.clone(), data: font.data.to_vec() });
                            }
                        } else if let Some(job) = face_job(face, rule, 0, opts) {
                            own.dirty = true;
                            jobs.push(job);
                        } else {
                            own.finished(rule);
                        }
                    }
                }
                if !opts.load_images {
                    return;
                }
                let found = images::find(doc, styles, base, cx, roots);
                for e in found.elements {
                    let Ok(request) = e.request else {
                        // It has failed already, under a key that no address has.
                        let shown = (String::new(), 1.0);
                        images.failed.insert(String::new());
                        if images.by_node.get(&e.node) != Some(&shown) {
                            arrived.push(e.node);
                            images.by_node.insert(e.node, shown);
                        }
                        continue;
                    };
                    let key = pictures::key_of(&request);
                    if !matches!(images.by_url.get(&key), Some(Some(_))) {
                        if let Some(image) = pictures.by_url.get(&key).copied() {
                            // It was loaded for an element that is not shown.
                            pictures.begin(&key);
                            images.by_url.insert(key.clone(), Some(image));
                            brought.push(image.id);
                        } else if !images.by_url.contains_key(&key) && e.lazy && !pictures.flies(&key) {
                            assets.lazy.retain(|l| l.0 != e.node);
                            assets.lazy.push((e.node, request));
                        } else {
                            images.by_url.insert(key.clone(), None);
                            if pictures.begin(&key) {
                                jobs.push(image_job(request, opts));
                            }
                        }
                    }
                    let here = matches!(images.by_url.get(&key), Some(Some(_)));
                    // Then its text is shown.
                    let failed = !here && pictures.has_failed(&key);
                    let changed = if failed {
                        images.failed.insert(key.clone())
                    } else {
                        // A script can retry even the same URL.
                        images.failed.remove(&key)
                    };
                    let shown = (key, e.density);
                    let old = images.by_node.get(&e.node);
                    if changed || (here || failed || old.is_some()) && old != Some(&shown) {
                        arrived.push(e.node);
                    }
                    images.by_node.insert(e.node, shown);
                }
                for u in found.uses {
                    if images.drawings.borrow_mut().refers(u.svg, &u.link, &u.request.url) {
                        jobs.push(images::drawing_job(u.request, opts));
                    }
                }
                for request in found.styles {
                    let key = pictures::key_of(&request);
                    if matches!(images.by_url.get(&key), Some(Some(_))) {
                        continue;
                    }
                    let here = pictures.by_url.get(&key).copied();
                    let new = pictures.begin(&key);
                    if let Some(image) = here {
                        // Styles look their pictures up when the page is laid out.
                        brought.push(image.id);
                        self.pending.layout = true;
                        v.look.relayout();
                        v.layout_version = None;
                    }
                    images.by_url.insert(key, here);
                    if new {
                        jobs.push(image_job(request, opts));
                    }
                }
            });
            brought.into_iter().for_each(|id| v.may_play(id));
        }
        let mut blobs = Vec::new();
        jobs.retain(|(asset, job)| match asset {
            Asset::Image(url) if job.request.url.scheme() == "blob" => {
                let known = self.security.allows_blob(&job.request.url, job.request.destination);
                let blob = if let (true, Engine::Live(l)) = (known, &self.engine) { l.js().blob(pictures::url_of(url)) } else { None };
                // One that is gone fails, as somebody may wait for it.
                blobs.push((url.clone(), blob.map(|b| Body { bytes: b.bytes, readable: true, site: None }).ok_or_else(|| "there is no such blob".to_owned())));
                false
            }
            _ => true,
        });
        for (url, body) in blobs {
            self.image_arrived(url, body);
        }
        for (asset, job) in jobs {
            let known = match &asset {
                Asset::Font { rule, source, url } => {
                    let shows_another = |f: &FontFace| matches!(&*f.display, "swap" | "fallback");
                    if !self.assets.shown && self.services.borrow().script_fonts.face(*rule).is_some_and(|f| !shows_another(f)) {
                        self.assets.held.insert(*rule);
                    }
                    self.assets.early.want(url, *rule, *source)
                }
                _ => Known::No,
            };
            match (known, asset) {
                (Known::No, asset) => self.fetch(asset, job),
                (Known::Here(result), Asset::Font { rule, source, url }) => {
                    self.assets.fonts_in_flight += 1;
                    self.font_arrived(rule, source, url, result);
                }
                _ => self.assets.fonts_in_flight += 1,
            }
        }
    }

    /// Sends for lazy pictures that are not far from the viewport any more.
    fn load_near(&mut self) {
        if self.assets.lazy.is_empty() {
            return;
        }
        let opts = &self.options.load;
        let mut jobs = Vec::new();
        {
            let v = &mut *self.view.borrow_mut();
            let assets = &mut self.assets;
            let pictures = &mut self.services.borrow_mut().pictures;
            self.engine.doc(|doc| {
                let near = v.look(doc, |p| {
                    let near = |l: &(NodeId, SubresourceRequest)| connected(doc, l.0).then(|| p.is_near(l.0, opts.lazy_margin));
                    assets.lazy.iter().map(near).collect::<Vec<_>>()
                });
                let Some(near) = near else { return };
                let (mut near, images) = (near.into_iter(), &mut v.images);
                assets.lazy.retain(|(_, request)| {
                    let Some(is_near) = near.next().flatten() else { return false };
                    if !is_near {
                        return true;
                    }
                    let key = pictures::key_of(request);
                    if !images.by_url.contains_key(&key) {
                        images.by_url.insert(key.clone(), None);
                        if pictures.begin(&key) {
                            jobs.push(image_job(request.clone(), opts));
                        }
                    }
                    false
                });
            });
        }
        for (asset, job) in jobs {
            self.fetch(asset, job);
        }
    }

    /// Takes what has arrived. Returns whether there was anything.
    fn receive_assets(&mut self, wait: Duration) -> bool {
        let mut any = self.receive_sheets();
        let mut wait = wait;
        while let Some((asset, result)) = self.assets.fetcher.as_ref().and_then(|p| p.next(wait)) {
            wait = Duration::ZERO;
            any = true;
            self.assets.in_flight = self.assets.in_flight.saturating_sub(1);
            match asset {
                Asset::Image(url) => self.image_arrived(url, result),
                Asset::Prefetch => {}
                Asset::Icon(url) => self.icon_arrived(&url, result),
                Asset::Drawing(url) => {
                    let Ok(body) = result else { continue };
                    let v = &mut *self.view.borrow_mut();
                    let users = v.images.drawings.borrow_mut().arrived(&url, &body.bytes);
                    self.pending.arrived |= !users.is_empty();
                    self.engine.doc(|d| v.arrived.extend(users.into_iter().filter(|n| connected(d, *n))));
                    v.layout_version = None;
                }
                Asset::Font { rule, source, url } => self.font_arrived(rule, source, url, result.map(|b| b.bytes)),
                Asset::ScriptFont { number, source } => self.script_font_arrived(number, source, result),
                Asset::EarlyFont(url) => {
                    if let Some((rule, source, result)) = self.assets.early.arrived(&url, result.map(|b| b.bytes)) {
                        self.font_arrived(rule, source, url, result);
                    }
                }
            }
        }
        if self.assets.in_flight == 0 {
            self.assets.fetcher = None;
        }
        any
    }

    fn image_arrived(&mut self, url: String, result: Result<Body, String>) {
        let v = &mut *self.view.borrow_mut();
        let image = result.ok().and_then(|body| images::add(&v.images.store, body).ok());
        self.services.borrow_mut().pictures.landed(&url, image);
        let Some(image) = image else {
            // The text of an `<img>` takes its place, and script that hears of
            // it may measure that before the page has looked at the element.
            let nodes = self.services.borrow().pictures.users(&url);
            for (node, density) in nodes {
                v.images.by_node.entry(node).or_insert_with(|| (url.clone(), density));
            }
            let shows: Vec<_> = v.images.by_node.iter().filter(|(_, u)| u.0 == url).map(|(n, _)| *n).collect();
            let before = v.arrived.len();
            self.engine.doc(|d| v.arrived.extend(shows.into_iter().filter(|n| connected(d, *n))));
            self.pending.arrived |= v.arrived.len() > before;
            v.images.failed.insert(url);
            v.layout_version = None;
            return;
        };
        v.images.failed.remove(&url);
        v.images.store.load_svg_fonts(image.id, v.fonts.get_or_insert_with(FontContext::new));
        if !v.images.by_url.contains_key(&url) {
            // Only an element has asked for it that is not shown.
            return;
        }
        let shows = v.images.by_node.iter().filter(|(_, u)| u.0 == url).map(|(n, _)| *n);
        let before = v.arrived.len();
        v.arrived.extend(shows);
        self.pending.arrived |= v.arrived.len() > before;
        // Styles look their pictures up when the page is laid out.
        let styles = v.styles.as_ref();
        let named = |s: &lean_style::ComputedStyle| images::style_urls(s).any(|u| u.split('#').next() == Some(url.as_str()));
        if styles.is_some_and(|s| s.styles().iter().any(|s| named(s))) {
            self.pending.layout = true;
            v.look.relayout();
        }
        v.images.by_url.insert(url, Some(image));
        v.may_play(image.id);
        // A layout made for a script lacks the picture.
        v.layout_version = None;
    }

    fn font_arrived(&mut self, rule: usize, source: usize, url: String, result: Result<Vec<u8>, String>) {
        self.assets.fonts_in_flight = self.assets.fonts_in_flight.saturating_sub(1);
        match result {
            Ok(data) => {
                self.assets.held.remove(&rule);
                let Some(face) = self.services.borrow().script_fonts.face(rule).cloned() else { return };
                // `optional` means: now or not on this visit.
                if !(self.assets.shown && &*face.display == "optional") {
                    self.assets.fonts.push(PendingFont { rule, face, url, data });
                    self.assets.fonts_since.get_or_insert_with(Instant::now);
                } else {
                    self.services.borrow_mut().script_fonts.finished(rule);
                }
            }
            Err(_) => {
                let next = self.services.borrow().script_fonts.face(rule)
                    .and_then(|face| face_job(face, rule, source + 1, &self.options.load));
                match next {
                    Some((asset, job)) => self.fetch(asset, job),
                    None => {
                        self.assets.held.remove(&rule);
                        self.services.borrow_mut().script_fonts.finished(rule);
                    }
                }
            }
        }
    }

    /// Sends for the fonts that script has named.
    fn send_script_fonts(&mut self) {
        if !self.services.borrow().script_fonts.is_due() {
            return;
        }
        let jobs = std::mem::take(&mut self.services.borrow_mut().script_fonts.jobs);
        jobs.into_iter().for_each(|(asset, job)| self.fetch_script_font(asset, job));
        self.poll = Duration::from_millis(2);
        self.poll_at = Instant::now() + self.poll;
    }

    /// Sends for a font of script. The bytes of a `blob:` are with the script engine.
    fn fetch_script_font(&mut self, asset: Asset, job: crate::pool::Job) {
        let url = &job.request.url;
        let (Asset::ScriptFont { number, source }, "blob") = (&asset, url.scheme()) else { return self.fetch(asset, job) };
        let (number, source) = (*number, *source);
        let known = self.security.allows_blob(url, job.request.destination);
        let blob = if let (true, Engine::Live(l)) = (known, &self.engine) { l.js().blob(url.as_str()) } else { None };
        let bytes = blob.map(|b| b.bytes).filter(|b| b.len() <= job.max_bytes).and_then(|b| unpack_font(b).ok());
        let body = bytes.map(|bytes| Body { bytes, readable: true, site: None });
        self.script_font_arrived(number, source, body.ok_or_else(|| "there is no such font".to_owned()));
    }

    fn script_font_arrived(&mut self, number: u32, source: usize, result: Result<Body, String>) {
        let data = result.ok().map(|b| b.bytes);
        self.services.borrow_mut().script_font_arrived(number, source, data, &self.options.load);
    }

    /// Tells script what has become of the fonts that it waits for. `document.fonts.load()`
    /// waits until nothing more comes.
    fn answer_fonts(&mut self) {
        self.send_script_fonts();
        let quiet = self.assets.fonts_in_flight == 0 && self.assets.fonts.is_empty() && self.view.borrow().styles.is_some();
        let answers = {
            let services = &mut *self.services.borrow_mut();
            let own = &mut services.script_fonts;
            let mut answers = std::mem::take(&mut own.answers);
            if quiet && !services.canvas_fonts.is_new {
                answers.extend(own.waits.drain(..).map(|number| (number, true)));
            }
            answers
        };
        let Engine::Live(l) = &mut self.engine else { return };
        if !answers.is_empty() {
            l.run(|js| answers.iter().for_each(|(number, done)| js.font_answered(*number, *done)));
            self.after_script();
        }
    }

    /// For `document.fonts.ready`: whether fonts are on their way, or here and
    /// not in use yet.
    fn tell_fonts(&mut self) {
        let some = self.assets.fonts_in_flight > 0 || !self.assets.fonts.is_empty();
        let changed = {
            let services = &mut *self.services.borrow_mut();
            let own = &mut services.script_fonts;
            std::mem::take(&mut own.dirty) && own.observed
        };
        if (!changed && some == self.services.borrow().fonts_told) || self.view.borrow().styles.is_none() {
            return;
        }
        let Engine::Live(l) = &mut self.engine else { return };
        self.services.borrow_mut().fonts_told = some;
        l.run(|js| js.update_fonts(some, changed));
        self.after_script();
    }

    /// Registers the fonts that are here once all are, or some have waited a
    /// while, so that the page is laid out once and not for each.
    fn use_fonts(&mut self, now: bool) {
        let waited = self.assets.fonts_since.is_some_and(|t| t.elapsed() >= FONT_ROUND);
        if self.assets.fonts.is_empty() || !(now || waited || self.assets.fonts_in_flight == 0) {
            return;
        }
        self.assets.fonts_since = None;
        let mut new = std::mem::take(&mut self.assets.fonts);
        new.sort_by_key(|f| f.rule);
        let v = &mut *self.view.borrow_mut();
        let context = v.fonts.get_or_insert_with(FontContext::new);
        let origin = origin(&self.page_url);
        for f in new {
            self.services.borrow_mut().script_fonts.finished(f.rule);
            self.pending.layout |= fonts::register(context, &origin, &f.face, &f.url, f.data);
        }
        v.images.drawings.borrow().use_fonts(&v.images.store, context);
        v.layout_version = None;
        v.look.relayout();
    }

    // ----- size, scrolling, visibility -----

    fn resize(&mut self, to: Viewport) {
        {
            let mut v = self.view.borrow_mut();
            let ratio = v.cx.device_pixel_ratio;
            if v.cx.viewport == (to.width, to.height) && ratio == to.device_pixel_ratio {
                return;
            }
            v.cx.viewport = (to.width, to.height);
            v.cx.device_pixel_ratio = to.device_pixel_ratio;
        }
        self.pending.size = true;
        self.assets.sheets.check = true;
        self.restate();
        if let Engine::Live(l) = &mut self.engine {
            let size = (to.width.round() as u32, to.height.round() as u32);
            l.run(|js| js.set_viewport(size, f64::from(to.device_pixel_ratio)));
        }
        self.call(&format!(
            "resized({},{},{})",
            to.width.round(),
            to.height.round(),
            to.device_pixel_ratio
        ));
    }

    fn reduce_motion(&mut self, on: bool) {
        if std::mem::replace(&mut self.view.borrow_mut().cx.reduced_motion, on) == on {
            return;
        }
        self.services.borrow_mut().frames.reduce_motion(on);
        self.pending.sheets = true;
        self.assets.sheets.check = true;
        self.restate();
        if !self.frozen {
            self.call("asked()");
        }
    }

    /// Calls a function of the bridge.
    fn call(&mut self, what: &str) -> Option<lean_js::JsValue> {
        let (Engine::Live(l), Some(b)) = (&mut self.engine, &self.bridge) else { return None };
        if !l.is_primed() {
            return None;
        }
        let result = l.eval(&format!("{}.{what}", b.name)).ok();
        self.after_script();
        result
    }

    /// Tells the test that the page has had its input.
    fn answer_input(&mut self, id: u32, error: Option<String>) {
        if let Engine::Live(l) = &mut self.engine {
            let error = error.map_or("undefined".to_owned(), |e| js_string(&e));
            let _ = l.eval(&format!("leaniumTestInput.done({id},{error})"));
        }
        self.after_script();
    }

    pub(crate) fn limits(&self) -> (f32, f32) {
        let v = self.view.borrow();
        let size = v.viewport();
        v.layout.as_ref().map_or((0.0, 0.0), |l| {
            let c = l.content_size();
            ((c.width - size.width).max(0.0), (c.height - size.height).max(0.0))
        })
    }

    fn scrolled(&mut self, x: f32, y: f32) {
        if self.view.borrow_mut().glides.is_echo(x, y) {
            // The page is further already.
            self.show_near();
            self.load_near();
            return self.place_frames();
        }
        let old = {
            let v = &mut *self.view.borrow_mut();
            let old = std::mem::replace(&mut v.scroll, (x, y));
            if old != (x, y) {
                v.glides.moved(None, Point::new(old.0, old.1), Instant::now() + glide::REST);
                v.follow_scroll();
            }
            old
        };
        self.late_target &= old == (x, y);
        self.show_near();
        self.page_moved();
        self.load_near();
        self.place_frames();
        if old == (x, y) || self.bridge.is_none() {
            return;
        }
        if self.heard(&["scroll"]) {
            let root = self.engine.doc(|d| d.root());
            self.fire_plain(root, "scroll", true);
        }
    }

    fn set_visible(&mut self, on: bool, now: Instant) {
        if on == self.visible {
            return;
        }
        self.visible = on;
        self.services.borrow_mut().desktop_visible = on;
        self.view.borrow_mut().glides.allowed = on;
        self.set_playing(on);
        self.frozen = false;
        self.hidden_since = now;
        self.set_activity(if on && !self.parked { Activity::Active } else { self.hidden_activity() });
        self.view.borrow().images.canvases.borrow_mut().set_hidden(!on);
        self.services.borrow_mut().frames.set_hidden(!on);
        if !on {
            self.drop_caches();
            if let Engine::Live(l) = &mut self.engine {
                l.keep_code(SLICE);
            }
        }
        // A covered page was hidden before and stays so.
        if !self.is_covered() {
            self.tell_seen(on);
        }
    }

    /// Drops everything that can be made again: decoded images, fonts, shaped
    /// text.
    pub fn drop_caches(&mut self) {
        if let Some(s) = self.search.as_mut().filter(|_| !self.visible) {
            s.rest();
        }
        if !self.visible {
            self.texts(Texts::rest);
        }
        let v = &mut *self.view.borrow_mut();
        // What the page brought cannot be found again like system fonts.
        match &v.fonts {
            Some(f) if f.memory_usage().registered_font_bytes > 0 => drop(f.purge()),
            _ => v.fonts = None,
        }
        v.old = None;
        v.index.clear();
        v.images.store.purge_decoded();
        if let Some(l) = &mut v.layout {
            l.purge_caches();
            l.release_caches();
        }
        v.look.forget();
        if let Some(s) = &mut v.styles {
            s.release_caches();
        }
    }

    /// One step of [`relieve`](crate::relieve). Returns the bytes freed.
    ///
    /// A page that is shown keeps what it needs for its next frame unless
    /// memory is critical.
    pub(crate) fn trim(&mut self, pressure: MemoryPressure, step: Reliever) -> usize {
        if step == Reliever::Scripts {
            let held = |s: &mut Self| match &mut s.engine {
                Engine::Live(l) => {
                    let m = l.memory();
                    m.heap_total + m.external + m.wrapper_table + m.worker_heaps
                }
                Engine::Still(_) => 0,
            };
            let before = held(self);
            // Frames have threads of their own, and are not waited for.
            self.services.borrow().frames.relieve(pressure);
            self.low_memory(pressure);
            return before.saturating_sub(held(self));
        }
        let critical = pressure == MemoryPressure::Critical;
        let all = critical || !self.visible;
        if step == Reliever::Layout && self.frozen && all {
            return self.drop_layout();
        }
        let v = &mut *self.view.borrow_mut();
        match step {
            Reliever::Fonts => v.fonts.as_ref().map_or(0, |f| {
                if critical { f.purge() } else { f.trim_glyphs(f.memory_usage().glyph_cache_bytes / 2) }
            }),
            Reliever::Images => {
                let store = &v.images.store;
                let canvases = if all { v.images.canvases.borrow_mut().trim() } else { 0 };
                let scratch = if critical { lean_paint::release_scratch() } else { 0 };
                scratch + canvases + store.trim_decoded(if critical { 0 } else { store.memory_usage().decoded_bytes / 4 })
            }
            Reliever::Layout => {
                let live = matches!(self.engine, Engine::Live(_));
                let mut services = self.services.borrow_mut();
                let texts = services.sheet_texts();
                let held = |v: &View| {
                    let layouts = [&v.layout, &v.old].into_iter().flatten().map(|l| l.memory_usage()).sum::<usize>();
                    let styles = v.styles.as_ref().map_or(0, |s| s.memory_usage().total());
                    layouts + styles + v.look.memory_usage()
                };
                let before = held(v);
                v.index.clear();
                if v.old.take().is_some() {
                    // What was painted last can no longer be compared.
                    v.edited = true;
                }
                v.look.forget();
                if let Some(l) = &mut v.layout {
                    l.purge_caches();
                    if all {
                        l.release_caches();
                    }
                }
                if let Some(s) = v.styles.as_mut().filter(|_| all) {
                    s.release_caches();
                }
                if all && live {
                    services.pack_sheets();
                    // Before anything else is computed, the sheets have to be
                    // made again.
                    (v.style_version, v.layout_version) = (None, None);
                }
                before.saturating_sub(held(v)) + texts.saturating_sub(services.sheet_texts())
            }
            Reliever::Scripts | Reliever::Network | Reliever::Allocator => 0,
        }
    }

    // ----- navigation -----

    /// Leaves the page. `referrer` is the policy of the element that leads
    /// away, if it has one of its own; `form` is set if a form does.
    fn navigate(
        &mut self,
        to: Url,
        post: Option<FormBody>,
        new_tab: bool,
        replace: bool,
        referrer: Option<ReferrerPolicy>,
        form: bool,
    ) {
        if new_tab && self.sandboxed("allow-popups") {
            return;
        }
        let mut to = self.navigation(to, post, referrer, form);
        if let Some(by) = to.initiator.as_mut().filter(|_| new_tab) {
            by.sandbox = self.security.sandbox_of_popups();
        }
        self.updates.push(Update::Navigate { to, new_tab, replace });
    }

    /// Whether the `sandbox` directive forbids something.
    fn sandboxed(&self, allowance: &str) -> bool {
        let sandboxed = self.security.policies().iter().any(|p: &Policy| p.sandboxes(allowance));
        if sandboxed {
            self.security.warn(format!("refused by the content security policy (sandbox without {allowance})"));
        }
        sandboxed
    }

    fn set_url(&mut self, url: Url) {
        if self.url != url {
            self.drafts_moved();
        }
        self.view.borrow_mut().url = Some(url.clone());
        // References in the document are relative to it, and it is the referrer.
        if let Some(moved) = self.security.moved(&url) {
            self.services.borrow_mut().page.security = Arc::new(moved);
            self.follow_security();
            self.base = self.engine.doc(|d| self.security.base(d));
        }
        self.url = url;
    }

    fn same_document(&mut self, url: Url, state: u32, push: bool) {
        self.set_url(url);
        self.entry = state;
        self.last_entry = self.last_entry.max(state);
        self.updates.push(Update::SameDocument { url: self.url.to_string(), state, push });
    }

    /// The user goes to a place of this page, by a link if there is one. Script
    /// may have something else in mind.
    fn go_to_fragment(&mut self, mut to: Url, link: Option<NodeId>) {
        let passages = cut_directive(&mut to);
        self.go_to_place(to, link);
        if !passages.is_empty() && !self.framed {
            self.go_to_passage(&passages);
        }
    }

    fn go_to_place(&mut self, to: Url, link: Option<NodeId>) {
        if to == self.url {
            return self.follow_fragment();
        }
        if matches!(&self.engine, Engine::Live(l) if self.bridge.is_some() && l.is_primed()) {
            // The rest comes back as messages.
            self.stir(|js| js.go_to_fragment(to.as_str(), false, link));
            return;
        }
        if let Engine::Live(l) = &mut self.engine {
            l.run(|js| js.restore_history(to.as_str(), None));
        }
        self.states.put(self.entry, self.last_entry + 1, Vec::new());
        self.same_document(to, self.last_entry + 1, true);
        self.follow_fragment();
    }

    /// Shows what is around the target of a new document, as soon as it is there.
    fn meet_fragment(&mut self) {
        if self.met || self.frozen || self.frost.bare || self.frost.packed.is_some() {
            return;
        }
        let Some(fragment) = self.url.fragment().filter(|f| !f.is_empty()) else {
            self.met = true;
            return;
        };
        let target = self.engine.doc(|d| fragment_target(d, fragment));
        self.met = target.is_some() || self.is_loaded();
        if let Some(target) = target {
            self.uncover(target);
        }
    }

    /// The page is shown now. What its fragment is for may be further down in a document that
    /// is still arriving.
    fn await_target(&mut self) {
        let lacks = |f: &str| !f.is_empty() && self.engine.doc(|d| fragment_target(d, f)).is_none();
        self.late_target = !self.is_loaded() && self.url.fragment().is_some_and(lacks);
    }

    /// Scrolls to it once it is there and laid out.
    fn reach_target(&mut self) {
        if !(self.late_target && self.met) || self.is_dirty() {
            return;
        }
        self.late_target = false;
        let fragment = self.url.fragment().unwrap_or("").to_owned();
        if self.engine.doc(|d| fragment_target(d, &fragment)).is_some() {
            self.go_to_target(&fragment);
        }
    }

    /// The user is led to a node: shows it if it is in something that is
    /// `hidden=until-found`, after a `beforematch` for it, or in a closed
    /// `<details>`. Script may take it out of the document meanwhile.
    fn uncover(&mut self, target: NodeId) {
        let covers: Vec<(NodeId, bool)> = self.engine.doc(|d| {
            let mut below = None;
            let mut all = Vec::new();
            for n in std::iter::once(target).chain(around(d, target)) {
                if is_until_found(d, n) {
                    all.push((n, true));
                }
                if d.tag(n) == Some(a::DETAILS) && d.is_html_element(n) && d.attr_by_name(n, "open").is_none() {
                    let summary = d.children(n).find(|c| d.tag(*c) == Some(a::SUMMARY));
                    if below.is_some() && below != summary {
                        all.push((n, false));
                    }
                }
                below = Some(n);
            }
            all
        });
        for (node, hidden) in covers {
            let here = |s: &Self| s.engine.doc(|d| d.is_alive(node) && d.is_connected(node));
            if !here(self) {
                return;
            }
            if !hidden {
                self.open_details(node, true);
                continue;
            }
            self.fire_plain(node, "beforematch", true);
            if !here(self) {
                return;
            }
            // Its listener may have made it visible, or hidden for good.
            if self.engine.doc(|d| is_until_found(d, node)) {
                self.set_attr(node, "hidden", None);
            }
        }
    }

    /// Scrolls to the fragment of the URL and marks its element as `:target`.
    fn follow_fragment(&mut self) {
        (self.met, self.late_target) = (true, false);
        self.mark_target();
        let fragment = self.url.fragment().unwrap_or("").to_owned();
        if let Some(target) = self.engine.doc(|d| fragment_target(d, &fragment)) {
            self.uncover(target);
        }
        self.refresh_now();
        self.go_to_target(&fragment);
    }

    fn go_to_target(&mut self, fragment: &str) {
        if let Some(target) = self.engine.doc(|d| fragment_target(d, fragment)) {
            if self.rect_of(target).is_some() {
                return self.scroll_into_view(target, ScrollAlign::Start);
            }
        }
        if let Some(y) = self.anchor() {
            let y = y.clamp(0.0, self.limits().1);
            let x = self.view.borrow().scroll.0;
            self.updates.push(Update::ScrollTo(x, y));
        }
    }

    fn mark_target(&mut self) {
        let fragment = self.url.fragment().unwrap_or("").to_owned();
        let target = self.engine.doc(|d| fragment_target(d, &fragment));
        let changes = self.view.borrow_mut().states.set_target(target);
        self.restated(changes);
    }

    /// States of elements have changed.
    fn restated(&mut self, changes: Vec<StyleChange>) {
        if !changes.is_empty() {
            self.view.borrow_mut().states_changed.extend(changes.iter().cloned());
            self.pending.changes.extend(changes);
            self.restate();
        }
    }

    fn travel(&mut self, url: &str, entry: u32) {
        let Ok(url) = Url::parse(url) else { return };
        // Before script runs, which may go on from here.
        self.set_url(url.clone());
        self.entry = entry;
        if let Engine::Live(l) = &mut self.engine {
            let state = self.states.get(entry);
            l.run(|js| js.restore_history(url.as_str(), state));
        }
        self.after_script();
        self.mark_target();
    }

    /// Asks the page whether the user may leave it for another URL, which it can
    /// show by itself instead.
    fn may_leave_for(&mut self, url: &Url, by: NodeId) -> bool {
        let Engine::Live(l) = &mut self.engine else { return true };
        if !l.is_primed() {
            return true;
        }
        let go = l.run(|js| js.navigate_event(url.as_str(), false, Some(by))).unwrap_or(true);
        self.after_script();
        go
    }
}

/// The element a URL fragment names: by id, or `<a name>`.
fn is_until_found(doc: &Document, node: NodeId) -> bool {
    doc.is_html_element(node) && doc.attr_by_name(node, "hidden").is_some_and(|h| h.eq_ignore_ascii_case("until-found"))
}

fn fragment_target(doc: &Document, fragment: &str) -> Option<NodeId> {
    if fragment.is_empty() {
        return None;
    }
    let decoded = decode(fragment, false);
    let find = |name: &str| {
        let id = doc.atom(name);
        doc.descendants(doc.root()).find(|&n| {
            id.is_some() && doc.id(n) == id || doc.tag(n) == Some(a::A) && doc.attr(n, a::NAME) == Some(name)
        })
    };
    find(fragment).or_else(|| find(&decoded))
}

#[cfg(test)]
mod gone_tests;
