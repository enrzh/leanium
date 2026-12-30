//! What the browser around a page tells it, and asks about it: typed events of
//! the user, the pointer with its captures, the focus, the top layer with
//! dialogs and popovers, and what custom elements add to a form.
//!
//! The interfaces are in `prelude_events.js`; one hook, `host`, takes all calls
//! from here.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{atoms, Document, NodeId};

use crate::bindings::{add_native, node_arg, throw_dom, wrap, Args, Ret, Scope, Natives};
use crate::event_loop;
use crate::ffi;
use crate::host::{PermissionAsk, UserState};
use crate::layout::parent;
use crate::media::MediaId;
use crate::mutation::ShadowChange;
use crate::runtime::JsRuntime;
use crate::state::State;
use crate::strings::{js_str, to_text};

// ----- what an event says -----

/// Whom an event is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventTarget {
    /// The window.
    Window,
    /// The document.
    Document,
    /// A node; the event goes along its ancestors, also out of shadow trees.
    Node(NodeId),
}

impl From<NodeId> for EventTarget {
    fn from(node: NodeId) -> EventTarget {
        EventTarget::Node(node)
    }
}

/// The keys held during an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Control.
    pub ctrl: bool,
    /// Shift.
    pub shift: bool,
    /// Alt, or Option.
    pub alt: bool,
    /// Command, or the Windows key.
    pub meta: bool,
}

/// The fields of a `MouseEvent`. `pageX`, `offsetX` and `which` follow from
/// them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MouseFields {
    /// `clientX` and `clientY`, in CSS pixels from the corner of the viewport.
    pub client: (f64, f64),
    /// `screenX` and `screenY`.
    pub screen: (f64, f64),
    /// `movementX` and `movementY`.
    pub movement: (f64, f64),
    /// The button that changed: 0 is the main one, 1 the middle one, 2 the
    /// secondary one.
    pub button: i16,
    /// The buttons that are down, as bits: 1, 2 for the secondary one, 4.
    pub buttons: u16,
    /// Which click in a row this is.
    pub detail: u32,
    /// Keys.
    pub modifiers: Modifiers,
}

/// What points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerKind {
    /// A mouse or a trackpad.
    #[default]
    Mouse,
    /// A pen.
    Pen,
    /// A finger. No mouse events follow from it.
    Touch,
}

/// What a `PointerEvent` has on top of a `MouseEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerFields {
    /// `pointerId`. That of the mouse is 1 in other browsers.
    pub id: i32,
    /// `pointerType`.
    pub kind: PointerKind,
    /// `isPrimary`: whether it is the only or first one of its kind.
    pub primary: bool,
    /// Width and height of the contact.
    pub size: (f64, f64),
    /// `pressure`, from 0 to 1.
    pub pressure: f64,
    /// `tiltX` and `tiltY`, in degrees.
    pub tilt: (i32, i32),
}

impl Default for PointerFields {
    fn default() -> Self {
        PointerFields {
            id: 1,
            kind: PointerKind::Mouse,
            primary: true,
            size: (1.0, 1.0),
            pressure: 0.0,
            tilt: (0, 0),
        }
    }
}

/// The fields of a `KeyboardEvent`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyFields {
    /// `key`: `a`, `Enter`.
    pub key: String,
    /// `code`: `KeyA`.
    pub code: String,
    /// `location`: 1 for the left one of two, 2 for the right one, 3 for the
    /// number pad.
    pub location: u32,
    /// Whether the key is held.
    pub repeat: bool,
    /// Whether an input method is at work.
    pub is_composing: bool,
    /// `keyCode`.
    pub key_code: u32,
    /// `charCode`, for `keypress`.
    pub char_code: u32,
    /// Keys.
    pub modifiers: Modifiers,
}

/// What script may do with the content of a [`Transfer`] during an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransferAccess {
    /// See the types only, as in `dragenter`, `dragover`, `dragleave` and
    /// `dragend`.
    #[default]
    Types,
    /// Read it, as in `drop` and `paste`.
    Read,
    /// Change it, as in `dragstart`, `copy` and `cut`.
    Write,
}

/// The content of a `DataTransfer`: what is dragged or in the clipboard.
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    /// Types and texts.
    pub items: Vec<(String, String)>,
    /// Files of the user. With [`TransferAccess::Types`] script learns of each only its
    /// type, whatever else is said here. What script adds is not told.
    pub files: Vec<crate::ChosenFile>,
    /// Clipboard snapshots, as base name, MIME type and contents.
    pub pasted: Vec<(String, String, std::sync::Arc<[u8]>)>,
    /// What `setDragImage` was called with, and the place in it that is under the pointer.
    pub image: Option<(NodeId, f64, f64)>,
    /// `effectAllowed`.
    pub effect_allowed: String,
    /// `dropEffect`: what script chose in `dragover`.
    pub drop_effect: String,
}

impl Default for Transfer {
    fn default() -> Self {
        Transfer {
            items: Vec::new(),
            files: Vec::new(),
            pasted: Vec::new(),
            image: None,
            effect_allowed: "uninitialized".to_owned(),
            drop_effect: "none".to_owned(),
        }
    }
}

/// The interface of an event, with its fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum EventData {
    /// `Event`
    #[default]
    Plain,
    /// `MouseEvent`
    Mouse(MouseFields),
    /// `PointerEvent`, such as `click`. For the way of a pointer over the page,
    /// use [`JsRuntime::pointer`].
    Pointer(MouseFields, PointerFields),
    /// `WheelEvent`
    Wheel {
        /// Where, and which keys.
        mouse: MouseFields,
        /// `deltaX`, `deltaY`, `deltaZ`.
        delta: (f64, f64, f64),
        /// `deltaMode`: 0 for pixels, 1 for lines, 2 for pages.
        mode: u8,
    },
    /// `DragEvent`
    Drag(MouseFields, Transfer, TransferAccess),
    /// `KeyboardEvent`
    Key(KeyFields),
    /// `FocusEvent`. [`JsRuntime::focus`] fires all four when it moves.
    Focus,
    /// `InputEvent`, for `beforeinput` and `input`.
    Input {
        /// `inputType`: `insertText`, `deleteContentBackward`.
        input_type: String,
        /// `data`: the new text.
        data: Option<String>,
        /// Whether an input method is at work.
        is_composing: bool,
    },
    /// `InputEvent` where a page can be edited: with all that `Input` has, and more.
    Edit {
        /// `inputType`
        input_type: String,
        /// `data`
        data: Option<String>,
        /// Whether an input method is at work.
        is_composing: bool,
        /// `dataTransfer`, for what comes from the clipboard. It can be read.
        transfer: Option<Transfer>,
        /// `getTargetRanges()`: what will be different.
        ranges: Vec<lean_dom::StaticRange>,
    },
    /// `CompositionEvent`
    Composition {
        /// `data`: the text so far.
        data: String,
    },
    /// `ClipboardEvent`
    Clipboard(Transfer, TransferAccess),
    /// `ToggleEvent`, as for `<details>`.
    Toggle {
        /// `oldState`: `open` or `closed`.
        old_state: String,
        /// `newState`
        new_state: String,
    },
}

/// A trusted event.
#[derive(Clone, Debug, PartialEq)]
pub struct TrustedEvent {
    /// The type: `click`.
    pub name: String,
    /// The interface.
    pub data: EventData,
    /// `relatedTarget`. Script sees it as far as it may look into shadow trees,
    /// and nothing happens where it would be the target too.
    pub related: Option<NodeId>,
    /// Whether it bubbles.
    pub bubbles: bool,
    /// Whether script can prevent what follows.
    pub cancelable: bool,
    /// Whether it leaves shadow trees.
    pub composed: bool,
}

impl TrustedEvent {
    /// An event that bubbles, can be prevented and leaves shadow trees as the
    /// standards say for its type; for one they do not know, it does all of
    /// that.
    pub fn new(name: &str, data: EventData) -> TrustedEvent {
        let enters = matches!(
            name,
            "mouseenter" | "mouseleave" | "pointerenter" | "pointerleave"
        );
        let own = matches!(
            name,
            "load"
                | "error"
                | "toggle"
                | "beforetoggle"
                | "close"
                | "cancel"
                | "resize"
                | "invalid"
        );
        let bubbles = !enters && !own && !matches!(name, "focus" | "blur");
        let fixed = matches!(
            name,
            "focus"
                | "blur"
                | "focusin"
                | "focusout"
                | "input"
                | "change"
                | "select"
                | "selectionchange"
                | "compositionupdate"
                | "compositionend"
                | "pointercancel"
                | "gotpointercapture"
                | "lostpointercapture"
                | "dragleave"
                | "dragend"
                | "scroll"
                | "scrollend"
                | "load"
                | "error"
                | "close"
                | "toggle"
                | "resize"
        );
        let inside = matches!(
            name,
            "change" | "select" | "reset" | "submit" | "scroll" | "scrollend"
        );
        TrustedEvent {
            name: name.to_owned(),
            data,
            related: None,
            bubbles,
            cancelable: !enters && !fixed,
            composed: !enters && !own && !inside,
        }
    }

    /// The same with a `relatedTarget`.
    pub fn related(mut self, node: Option<NodeId>) -> TrustedEvent {
        self.related = node;
        self
    }
}

/// What came of an event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventOutcome {
    /// Whether script has called `preventDefault()`.
    pub default_prevented: bool,
    /// The `DataTransfer` of a [`EventData::Drag`] or [`EventData::Clipboard`],
    /// as script left it.
    pub transfer: Option<Transfer>,
}

/// Whether a page listens to a type of event, see [`JsRuntime::listening`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Listening {
    /// Nobody does.
    No,
    /// Someone does, but cannot prevent anything: scrolling need not wait.
    Passive,
    /// Someone may prevent what follows.
    Active,
}

// ----- the pointer -----

/// What a pointer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    /// It moves, or what is under it does.
    Move,
    /// A button goes down, or a finger touches the page.
    Down,
    /// A button goes up, or the finger leaves the page.
    Up,
    /// The browser takes over, as for scrolling with a finger.
    Cancel,
    /// It leaves the viewport.
    Leave,
}

/// A step of a pointer, see [`JsRuntime::pointer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerInput {
    /// What it does.
    pub action: PointerAction,
    /// The element under it, wherever its events go.
    pub target: Option<NodeId>,
    /// Where, and which buttons.
    pub mouse: MouseFields,
    /// Which pointer.
    pub pointer: PointerFields,
}

/// What came of a [`PointerInput`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerOutcome {
    /// Whether script prevented what follows from the button, such as moving
    /// the focus or selecting text.
    pub default_prevented: bool,
    /// Where the events went: to the element under the pointer or the one that
    /// has captured it.
    pub target: Option<NodeId>,
    /// After [`PointerAction::Up`]: the element to click. The host dispatches
    /// `click`, `auxclick` or `contextmenu`, as it knows what is one.
    pub click: Option<NodeId>,
    /// The element that has captured the pointer.
    pub capture: Option<NodeId>,
}

#[derive(Default)]
struct Pointer {
    over: Option<NodeId>,
    /// Where each button went down.
    down: [Option<NodeId>; 5],
    capture: Option<NodeId>,
    /// What script wants to become the one.
    pending: Option<NodeId>,
    pressed: bool,
    /// `pointerdown` was prevented, so mouse events are not sent.
    silent: bool,
}

/// The pointers of a page, by number.
#[derive(Default)]
pub(crate) struct Pointers(HashMap<i32, Pointer>);

// ----- what selectors and the host see -----

/// How an element is in the top layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TopLayerKind {
    /// A `<dialog>` that blocks the rest of the page: `:modal`.
    Modal = 1,
    /// A popover that a click elsewhere closes: `:popover-open`.
    AutoPopover = 2,
    /// One that only script closes.
    ManualPopover = 3,
}

/// What changes without the document.
#[derive(Debug, Default)]
pub(crate) struct Live {
    top: RefCell<Vec<(NodeId, TopLayerKind)>>,
    /// The open popovers that a button has opened, each with that button.
    openers: RefCell<Vec<(NodeId, NodeId)>>,
    focused: Cell<Option<NodeId>>,
    /// Audio and video that is not paused. The prelude holds them meanwhile.
    playing: RefCell<Vec<NodeId>>,
    /// The element under the pointer, and the one it presses.
    hovered: Cell<Option<NodeId>>,
    active: Cell<Option<NodeId>>,
    /// The user has pointed at something since the last key.
    pointing: Cell<bool>,
    /// The focus shows: `:focus-visible`.
    visible: Cell<bool>,
    /// When the user last did something on the page, see
    /// [`JsRuntime::user_activated`].
    activated: Cell<Option<f64>>,
    /// Fonts are loading, see [`JsRuntime::set_fonts_loading`].
    pub fonts: Cell<bool>,
    /// `document.fullscreenElement`.
    pub fullscreen: Cell<Option<NodeId>>,
    /// Whom to ask what the user does.
    pub host: OnceCell<HostLink>,
}

pub(crate) struct HostLink(pub Rc<crate::state::HostCell>);

impl std::fmt::Debug for HostLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostLink")
    }
}

/// How long after the user has done something a page may do what only the user
/// may ask for, in milliseconds.
const ACTIVATION: f64 = 5000.0;

impl Live {
    pub fn is_playing(&self, element: NodeId) -> bool {
        self.playing.borrow().contains(&element)
    }

    pub fn top(&self) -> Vec<(NodeId, TopLayerKind)> {
        self.top.borrow().clone()
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focused.get()
    }

    pub fn is_modal(&self, element: NodeId) -> bool {
        let top = self.top.borrow();
        top.iter()
            .any(|&(n, kind)| n == element && kind == TopLayerKind::Modal)
    }

    pub fn is_popover(&self, element: NodeId) -> bool {
        let top = self.top.borrow();
        top.iter()
            .any(|&(n, kind)| n == element && kind != TopLayerKind::Modal)
    }

    pub fn has_focus_within(&self, doc: &Document, element: NodeId) -> bool {
        is_within(doc, self.focused.get(), element)
    }

    pub fn has_visible_focus(&self, element: NodeId) -> bool {
        self.focused.get() == Some(element) && self.visible.get()
    }

    pub fn is_hovered(&self, doc: &Document, element: NodeId) -> bool {
        is_within(doc, self.hovered.get(), element)
    }

    pub fn is_active(&self, doc: &Document, element: NodeId) -> bool {
        is_within(doc, self.active.get(), element)
    }

    /// What the host says about an element. Nothing while it is busy: then it
    /// is the one that searches.
    pub fn user(&self, element: NodeId) -> UserState {
        let host = self.host.get().and_then(|h| h.0.try_borrow_mut().ok());
        host.map_or_else(UserState::default, |mut h| h.user_state(element))
    }

    /// What needed the user has happened: it takes another click for more.
    pub fn use_activation(&self) {
        if self.activated.get().is_some() {
            self.activated.set(Some(f64::NEG_INFINITY));
        }
    }

    /// The user has done something at this time.
    pub fn activate(&self, now: f64) {
        self.activated.set(Some(now));
    }

    /// Whether the user has ever done something, and whether just now.
    pub(crate) fn activation(&self, now: f64) -> (bool, bool) {
        let at = self.activated.get();
        (at.is_some(), at.is_some_and(|at| now - at < ACTIVATION))
    }

    pub fn clear(&self) {
        self.top.borrow_mut().clear();
        self.openers.borrow_mut().clear();
        self.playing.borrow_mut().clear();
        self.focused.set(None);
        self.hovered.set(None);
        self.active.set(None);
        self.activated.set(None);
        self.fonts.set(false);
        self.fullscreen.set(None);
    }
}

/// Whether a node, if there is one, is an element or in it.
fn is_within(doc: &Document, node: Option<NodeId>, element: NodeId) -> bool {
    std::iter::successors(node, |&n| parent(doc, n)).any(|n| n == element)
}

/// Whether an element takes text, so that the focus always shows there.
fn takes_text(doc: &Document, element: NodeId) -> bool {
    let attribute = |name| doc.peek_atom(name).and_then(|name| doc.attr(element, name));
    match doc.tag_name(element) {
        Some("textarea") => true,
        Some("input") => !attribute("type").is_some_and(|kind| {
            const OTHERS: [&str; 9] = [
                "button", "checkbox", "color", "file", "image", "radio", "range", "reset", "submit",
            ];
            OTHERS.iter().any(|o| kind.eq_ignore_ascii_case(o))
        }),
        _ => lean_dom::editing_host(doc, element, false).is_some(),
    }
}

impl State {
    /// Something was taken out of the document, and with it perhaps elements of
    /// the top layer or the one with the focus.
    pub fn sweep_live(&mut self) {
        let live = self.live.clone();
        let root = self.doc.root();
        let doc = &self.doc;
        let is_gone = |n: NodeId| doc.composed_root_node(n) != root;
        for held in [&live.focused, &live.hovered, &live.active] {
            if held.get().is_some_and(is_gone) {
                held.set(None);
            }
        }
        let gone: Vec<_> = live.top().into_iter().filter(|e| is_gone(e.0)).collect();
        for (element, _) in gone {
            self.set_top(element, None);
        }
    }

    /// Whether [`State::sweep_live`] has anything to look for.
    #[inline]
    pub fn has_live(&self) -> bool {
        let held = [&self.live.focused, &self.live.hovered, &self.live.active];
        held.iter().any(|n| n.get().is_some()) || !self.live.top.borrow().is_empty()
    }

    fn set_top(&mut self, element: NodeId, kind: Option<TopLayerKind>) {
        {
            let top = &mut *self.live.top.borrow_mut();
            top.retain(|&(n, _)| n != element);
            top.extend(kind.map(|kind| (element, kind)));
            self.live.openers.borrow_mut().retain(|o| o.0 != element);
        }
        let open = kind.is_some();
        self.record_shadow(ShadowChange::TopLayer { element, open });
    }
}

// ----- forms -----

/// What a form-associated custom element adds to its form, see
/// [`JsRuntime::form_state`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormState {
    /// What it submits. A text without a name goes under that of the element,
    /// and not at all if it has none.
    pub entries: Vec<FormEntry>,
    /// Whether nothing is wrong with it.
    pub valid: bool,
    /// What is, for the user.
    pub message: String,
}

/// An entry of a [`FormState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormEntry {
    /// The name; `None` for that of the element.
    pub name: Option<String>,
    /// The value.
    pub value: FormValue,
}

/// The value of a [`FormEntry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormValue {
    /// A text.
    Text(String),
    /// A file.
    File {
        /// Its name.
        name: String,
        /// Its type, may be empty.
        mime: String,
        /// What is in it.
        bytes: Vec<u8>,
    },
}

// ----- calls of the prelude -----

pub(crate) enum Arg<'a> {
    Nothing,
    Window,
    Node(NodeId),
    /// The element of a player.
    Player(MediaId),
    Text(&'a str),
    Bytes(&'a [u8]),
    Number(f64),
    Flag(bool),
    List(Vec<Arg<'a>>),
}

impl Arg<'_> {
    pub fn node(node: Option<NodeId>) -> Self {
        node.map_or(Arg::Nothing, Arg::Node)
    }

    fn make<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> v8::Local<'s, v8::Value> {
        match self {
            Arg::Nothing => v8::null(scope).into(),
            Arg::Window => {
                let context = scope.get_current_context();
                context.global(scope).into()
            }
            Arg::Node(node) => {
                let state = &mut *ffi::shared(scope).state.borrow_mut();
                match wrap(scope, state, *node) {
                    Some(object) => object.into(),
                    None => v8::null(scope).into(),
                }
            }
            Arg::Player(id) => match crate::media::element_of(scope, *id) {
                Some(object) => object.into(),
                None => v8::null(scope).into(),
            },
            Arg::Bytes(b) => crate::web::byte_array(scope, b.to_vec())
                .map_or_else(|| v8::null(scope).into(), |a| a.into()),
            Arg::Text(s) => js_str(scope, s).into(),
            Arg::Number(n) => v8::Number::new(scope, *n).into(),
            Arg::Flag(b) => v8::Boolean::new(scope, *b).into(),
            Arg::List(list) => {
                let list: Vec<_> = list.iter().map(|a| a.make(scope)).collect();
                v8::Array::new_with_elements(scope, &list).into()
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum Answer {
    Nothing,
    Flag(bool),
    Text(String),
    Bytes(Vec<u8>),
    /// Only in lists.
    Node(NodeId),
    List(Vec<Answer>),
}

impl Answer {
    /// The prelude makes no lists in lists.
    fn read(scope: &mut v8::PinScope, value: v8::Local<v8::Value>, lists: bool) -> Answer {
        if value.is_boolean() {
            Answer::Flag(value.is_true())
        } else if value.is_string() {
            Answer::Text(value.to_rust_string_lossy(scope))
        } else if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
            let mut bytes = vec![0; view.byte_length()];
            view.copy_contents(&mut bytes);
            Answer::Bytes(bytes)
        } else if let Some(list) = v8::Local::<v8::Array>::try_from(value)
            .ok()
            .filter(|_| lists)
        {
            let mut out = Vec::new();
            for i in 0..crate::bindings::list_length(list) {
                let Some(item) = list.get_index(scope, i) else {
                    break;
                };
                out.push(Answer::read(scope, item, false));
            }
            Answer::List(out)
        } else if let Some(node) = crate::bindings::node_arg(scope, value).filter(|_| !lists) {
            Answer::Node(node)
        } else {
            Answer::Nothing
        }
    }

    fn text(self) -> String {
        match self {
            Answer::Text(s) => s,
            _ => String::new(),
        }
    }

    pub fn is_true(&self) -> bool {
        matches!(self, Answer::Flag(true))
    }
}

/// The functions in `onHost` of `prelude_events.js`.
#[derive(Clone, Copy)]
pub(crate) enum Call {
    Event = 0,
    Focus = 1,
    FormState = 2,
    CloseRequest = 3,
    LightDismiss = 4,
    Activate = 5,
    PictureAsked = 6,
    PictureDone = 7,
    MediaSource = 8,
    MediaUpdate = 9,
    MediaControl = 10,
    SessionAction = 11,
    Bootstrap = 12,
    Fonts = 13,
    Navigate = 14,
    FormControl = 15,
    DocumentNamed = 16,
    Animated = 17,
    AnimationEvent = 18,
    Fullscreen = 19,
    Valid = 20,
    TrustedTypes = 21,
    TrustedCode = 22,
    PolicyViolation = 23,
    Fragment = 24,
    BodyHandler = 25,
    TrustedSink = 26,
    TrustedAttribute = 27,
    StyleSheet = 28,
    /// See `service.rs`.
    Service = 29,
    Permission = 30,
    Font = 31,
    /// See `compiles.rs`.
    Compile = 32,
    Indexed = 33,
    SetIndexed = 34,
    WindowMessage = 35,
}

fn mouse_args<'a>(m: &MouseFields, out: &mut Vec<Arg<'a>>) {
    let numbers = [
        m.client.0,
        m.client.1,
        m.screen.0,
        m.screen.1,
        m.movement.0,
        m.movement.1,
        f64::from(m.button),
        f64::from(m.buttons),
        f64::from(m.detail),
    ];
    out.extend(numbers.map(Arg::Number));
    modifier_args(m.modifiers, out);
}

fn modifier_args(m: Modifiers, out: &mut Vec<Arg>) {
    out.extend([m.ctrl, m.shift, m.alt, m.meta].map(Arg::Flag));
}

fn transfer_args<'a>(t: &'a Transfer, access: TransferAccess, out: &mut Vec<Arg<'a>>) {
    let mut list = vec![
        Arg::Number(f64::from(access as u8)),
        Arg::Text(&t.effect_allowed),
        Arg::Text(&t.drop_effect),
        Arg::Number((t.files.len() + t.pasted.len()) as f64),
    ];
    let seen = access != TransferAccess::Types;
    for f in &t.files {
        list.extend([
            Arg::Number(if seen { f.id as f64 } else { 0.0 }),
            // A way that is not that inside of a folder is not for the page.
            Arg::Text(if !seen { "" } else if f.name.starts_with('/') { f.name.rsplit('/').next().unwrap_or_default() } else { &f.name }),
            Arg::Number(if seen { f.size as f64 } else { 0.0 }),
            Arg::Text(&f.mime),
            Arg::Number(if seen { f.modified } else { 0.0 }),
        ]);
    }
    for (name, mime, bytes) in &t.pasted {
        list.extend([
            if seen {
                Arg::Bytes(bytes)
            } else {
                Arg::Nothing
            },
            Arg::Text(if seen { name } else { "" }),
            Arg::Number(0.0),
            Arg::Text(mime),
            Arg::Number(0.0),
        ]);
    }
    for (kind, text) in &t.items {
        list.extend([Arg::Text(kind), Arg::Text(text)]);
    }
    out.push(Arg::List(list));
}

impl EventData {
    /// The number of the interface in `eventKinds` of the prelude, and its
    /// fields in the order there.
    fn args(&self) -> (u8, Vec<Arg<'_>>) {
        let mut out = Vec::new();
        let kind = match self {
            EventData::Plain => 0,
            EventData::Mouse(m) => {
                mouse_args(m, &mut out);
                1
            }
            EventData::Pointer(m, p) => {
                mouse_args(m, &mut out);
                let kind = match p.kind {
                    PointerKind::Mouse => "mouse",
                    PointerKind::Pen => "pen",
                    PointerKind::Touch => "touch",
                };
                out.extend([
                    Arg::Number(p.id.into()),
                    Arg::Text(kind),
                    Arg::Flag(p.primary),
                    Arg::Number(p.size.0),
                    Arg::Number(p.size.1),
                    Arg::Number(p.pressure),
                    Arg::Number(p.tilt.0.into()),
                    Arg::Number(p.tilt.1.into()),
                ]);
                2
            }
            EventData::Wheel { mouse, delta, mode } => {
                mouse_args(mouse, &mut out);
                let numbers = [delta.0, delta.1, delta.2, f64::from(*mode)];
                out.extend(numbers.map(Arg::Number));
                3
            }
            EventData::Drag(m, transfer, access) => {
                mouse_args(m, &mut out);
                transfer_args(transfer, *access, &mut out);
                4
            }
            EventData::Key(k) => {
                modifier_args(k.modifiers, &mut out);
                out.extend([
                    Arg::Text(&k.key),
                    Arg::Text(&k.code),
                    Arg::Number(k.location.into()),
                    Arg::Flag(k.repeat),
                    Arg::Flag(k.is_composing),
                    Arg::Number(k.key_code.into()),
                    Arg::Number(k.char_code.into()),
                ]);
                5
            }
            EventData::Focus => 6,
            EventData::Input {
                input_type,
                data,
                is_composing,
            } => {
                out.push(Arg::Text(input_type));
                out.push(data.as_deref().map_or(Arg::Nothing, Arg::Text));
                out.push(Arg::Flag(*is_composing));
                7
            }
            EventData::Composition { data } => {
                out.push(Arg::Text(data));
                8
            }
            EventData::Edit { input_type, data, is_composing, transfer, ranges } => {
                out.push(Arg::Text(input_type));
                out.push(data.as_deref().map_or(Arg::Nothing, Arg::Text));
                out.push(Arg::Flag(*is_composing));
                match transfer {
                    Some(t) => transfer_args(t, TransferAccess::Read, &mut out),
                    None => out.push(Arg::Nothing),
                }
                let ends = ranges.iter().flat_map(|r| [r.start, r.end]);
                out.push(Arg::List(ends.flat_map(|b| [Arg::Node(b.node), Arg::Number(b.offset as f64)]).collect()));
                11
            }
            EventData::Clipboard(transfer, access) => {
                transfer_args(transfer, *access, &mut out);
                9
            }
            EventData::Toggle {
                old_state,
                new_state,
            } => {
                out.extend([Arg::Text(old_state), Arg::Text(new_state)]);
                10
            }
        };
        (kind, out)
    }

    fn transfer(&self) -> Option<&Transfer> {
        match self {
            EventData::Drag(_, t, _) | EventData::Clipboard(t, _) => Some(t),
            EventData::Edit { transfer, .. } => transfer.as_ref(),
            _ => None,
        }
    }
}

/// Calls one of the functions in `onHost`, with nothing borrowed. What it throws
/// is reported.
pub(crate) fn call_prelude(scope: &mut v8::PinScope, call: Call, args: &[Arg]) -> Answer {
    let hook = ffi::shared(scope).state.borrow().hooks.host.clone();
    let Some(hook) = hook else {
        return Answer::Nothing;
    };
    let mut list = vec![v8::Integer::new(scope, call as i32).into()];
    list.extend(args.iter().map(|a| a.make(scope)));
    crate::html::complete(scope);
    v8::tc_scope!(let tc, scope);
    let hook = v8::Local::new(tc, &hook);
    let this = v8::undefined(tc).into();
    match hook.call(tc, this, &list) {
        Some(value) => Answer::read(tc, value, true),
        None => {
            let thrown = event_loop::caught(tc);
            event_loop::report(tc, thrown);
            Answer::Nothing
        }
    }
}

/// The same for what makes an object, or `None` with an exception pending.
pub(crate) fn made_by_prelude<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    call: Call,
    texts: &[v8::Local<'s, v8::String>],
) -> Option<v8::Local<'s, v8::Value>> {
    let hook = ffi::shared(scope).state.borrow().hooks.host.clone()?;
    let mut list = vec![v8::Integer::new(scope, call as i32).into()];
    list.extend(texts.iter().map(|&t| v8::Local::<v8::Value>::from(t)));
    crate::html::complete(scope);
    let this = v8::undefined(scope).into();
    v8::Local::new(scope, &hook).call(scope, this, &list)
}

impl JsRuntime {
    pub(crate) fn call_host(&mut self, call: Call, args: &[Arg]) -> Answer {
        self.with_scope(|scope| {
            crate::html::complete(scope);
            let answer = call_prelude(scope, call, args);
            event_loop::checkpoint(scope);
            answer
        })
    }

    /// Whether script anywhere on the page has asked for events of a type with
    /// `addEventListener` or a property such as `onwheel`. Attributes with a
    /// handler do not count, nor does it matter if the listener is gone again.
    pub fn listening(&self, name: &str) -> Listening {
        match self.shared().heap.listened.borrow().get(name) {
            None => Listening::No,
            Some(false) => Listening::Passive,
            Some(true) => Listening::Active,
        }
    }

    pub(crate) fn is_heard(&self, target: EventTarget, name: &str) -> bool {
        self.listening(name) != Listening::No || self.has_handler(target, name)
    }

    /// Dispatches a trusted event, then runs microtasks. Costs next to nothing if nobody
    /// listens. What the browser does by itself afterwards is up to the host.
    pub fn dispatch(&mut self, target: EventTarget, event: &TrustedEvent) -> EventOutcome {
        self.announce();
        if let EventData::Key(key) = &event.data {
            if event.name == "keydown" {
                self.live().pointing.set(false);
                // This key is there to leave things.
                if key.key != "Escape" {
                    self.user_activated();
                }
            }
        }
        let transfer = event.data.transfer();
        // That the user has edited a control counts for its validity, whoever listens.
        if event.name != "input" && !self.is_heard(target, &event.name) {
            return EventOutcome {
                default_prevented: false,
                transfer: transfer.cloned(),
            };
        }
        let (kind, fields) = event.data.args();
        let target = match target {
            EventTarget::Window => Arg::Window,
            EventTarget::Document => Arg::Node(self.with_document(Document::root)),
            EventTarget::Node(node) => Arg::Node(node),
        };
        let args = [
            target,
            Arg::Text(&event.name),
            Arg::Number(kind.into()),
            Arg::List(fields),
            Arg::Flag(event.bubbles),
            Arg::Flag(event.cancelable),
            Arg::Flag(event.composed),
            Arg::node(event.related),
        ];
        let mut outcome = EventOutcome {
            default_prevented: false,
            transfer: transfer.cloned(),
        };
        match self.call_host(Call::Event, &args) {
            Answer::Flag(go) => outcome.default_prevented = !go,
            Answer::List(list) => {
                let mut list = list.into_iter();
                let mut next = || list.next().unwrap_or(Answer::Nothing);
                outcome.default_prevented = !next().is_true();
                let (effect_allowed, drop_effect) = (next().text(), next().text());
                let node = next();
                let mut place = || next().text().parse().unwrap_or(0.0);
                let (x, y) = (place(), place());
                let image = if let Answer::Node(node) = node { Some((node, x, y)) } else { None };
                let mut items = Vec::new();
                while let (Some(kind), Some(text)) = (list.next(), list.next()) {
                    items.push((kind.text(), text.text()));
                }
                outcome.transfer = Some(Transfer {
                    items,
                    files: transfer.map(|t| t.files.clone()).unwrap_or_default(),
                    pasted: transfer.map(|t| t.pasted.clone()).unwrap_or_default(),
                    image,
                    effect_allowed,
                    drop_effect,
                });
            }
            _ => {}
        }
        outcome
    }

    // ----- the pointer -----

    /// Tells the page what a pointer does. This fires all that follows from it:
    /// `pointerover`, `pointerenter`, `pointerout` and `pointerleave` where it
    /// comes and goes, `pointermove`, `pointerdown`, `pointerup` and
    /// `pointercancel`, `gotpointercapture` and `lostpointercapture`, and for a
    /// mouse or a pen the mouse events that go with them. Clicks are left to
    /// the host.
    ///
    /// Elements that have captured the pointer get its events instead of the
    /// one under it. A finger is captured by what it touches.
    pub fn pointer(&mut self, input: &PointerInput) -> PointerOutcome {
        let id = input.pointer.id;
        let hit = input.target.filter(|&n| self.is_connected(n));
        self.note_pointer(input, hit);
        self.settle_capture(input);
        let target = self.with_pointer(id, |p| p.capture).or(hit);
        let mut outcome = PointerOutcome {
            target,
            ..PointerOutcome::default()
        };
        let compatible = input.pointer.kind != PointerKind::Touch;
        let button = usize::try_from(input.mouse.button).unwrap_or(usize::MAX);
        match input.action {
            PointerAction::Move => {
                self.point_at(input, target);
                self.send_pointer(input, "pointermove", target);
                if compatible && !self.with_pointer(id, |p| p.silent) {
                    self.send_mouse(input, "mousemove", target);
                }
            }
            PointerAction::Down => {
                self.point_at(input, target);
                // Further buttons are only moves.
                let first = !self.with_pointer(id, |p| std::mem::replace(&mut p.pressed, true));
                let mut prevented = false;
                if first {
                    prevented = self.send_pointer(input, "pointerdown", target);
                    self.with_pointer(id, |p| {
                        p.silent = prevented;
                        if !compatible && p.pending.is_none() {
                            p.pending = target;
                        }
                    });
                } else {
                    self.send_pointer(input, "pointermove", target);
                }
                if compatible && !self.with_pointer(id, |p| p.silent) {
                    prevented |= self.send_mouse(input, "mousedown", target);
                }
                self.with_pointer(id, |p| {
                    if let Some(down) = p.down.get_mut(button) {
                        *down = target;
                    }
                });
                outcome.default_prevented = prevented;
            }
            PointerAction::Up => {
                self.point_at(input, target);
                let last = input.mouse.buttons == 0;
                let name = if last { "pointerup" } else { "pointermove" };
                self.send_pointer(input, name, target);
                if compatible && !self.with_pointer(id, |p| p.silent) {
                    outcome.default_prevented = self.send_mouse(input, "mouseup", target);
                }
                let down = self.with_pointer(id, |p| p.down.get_mut(button)?.take());
                outcome.click = self.common_ancestor(down, target);
                if last {
                    self.release(input);
                    let to = hit.filter(|&n| compatible && self.is_connected(n));
                    self.point_at(input, to);
                }
            }
            PointerAction::Cancel => {
                self.send_pointer(input, "pointercancel", target);
                self.release(input);
                self.point_at(input, None);
            }
            PointerAction::Leave => {
                if self.with_pointer(id, |p| p.capture).is_none() {
                    self.point_at(input, None);
                }
            }
        }
        outcome.capture = self.with_pointer(id, |p| p.pending.or(p.capture));
        let touch_over =
            !compatible && matches!(input.action, PointerAction::Up | PointerAction::Cancel);
        if touch_over {
            self.shared().pointers.borrow_mut().0.remove(&id);
        }
        outcome
    }

    fn live(&self) -> std::rc::Rc<Live> {
        self.shared().state.borrow().live.clone()
    }

    /// For `:hover`, `:active` and what the user has done.
    fn note_pointer(&mut self, input: &PointerInput, hit: Option<NodeId>) {
        let touch = input.pointer.kind == PointerKind::Touch;
        let live = self.live();
        match input.action {
            PointerAction::Move => live.hovered.set(hit),
            PointerAction::Down => {
                live.hovered.set(hit);
                live.pointing.set(true);
                if input.mouse.button == 0 {
                    live.active.set(hit);
                }
                if input.pointer.kind == PointerKind::Mouse {
                    self.user_activated();
                }
            }
            PointerAction::Up => {
                live.hovered.set(hit.filter(|_| !touch));
                live.active.set(None);
                if input.pointer.kind != PointerKind::Mouse {
                    self.user_activated();
                }
            }
            PointerAction::Cancel | PointerAction::Leave => {
                live.hovered.set(None);
                live.active.set(None);
            }
        }
    }

    /// What `:hover` and `:active` match in `matches()` and `querySelector()`:
    /// the elements under the pointer and under the finger or button that is
    /// down, with all that they are in. [`JsRuntime::pointer`] and
    /// [`JsRuntime::dispatch`] of `keydown` note all of that by themselves;
    /// this is for hosts that only call them if the page listens.
    pub fn set_pointed(&mut self, hovered: Option<NodeId>, active: Option<NodeId>) {
        let live = self.live();
        if active.is_some() {
            live.pointing.set(true);
        }
        live.hovered.set(hovered.filter(|&n| self.is_connected(n)));
        live.active.set(active.filter(|&n| self.is_connected(n)));
    }

    /// The user has clicked, touched or pressed a key on this document, for
    /// `navigator.userActivation`: it counts for the documents it is in too,
    /// and for those of its origin inside of it. Documents in other runtimes
    /// need a call of their own.
    pub fn user_activated(&mut self) {
        let now = self.now();
        crate::frames::activate(&self.frames(), self.shared(), now);
    }

    /// Whether the user has done something here within the last five seconds:
    /// `navigator.userActivation.isActive`.
    pub fn is_user_activated(&self) -> bool {
        self.live().activation(self.now()).1
    }

    /// Uses up what [`is_user_activated`](JsRuntime::is_user_activated) says,
    /// in all documents of the page, and returns it: for what a page may do
    /// once for each click, such as opening a window.
    pub fn use_activation(&mut self) -> bool {
        let active = self.is_user_activated();
        if active {
            crate::frames::use_activation(self.shared());
        }
        active
    }

    /// The element that fills the screen now, or none: after
    /// [`JsHost::request_fullscreen`](crate::JsHost::request_fullscreen), or
    /// because the user has left that. Settles the promises and fires
    /// `fullscreenchange`. The documents around a frame need a call of their
    /// own, with the element of the frame.
    pub fn fullscreen_changed(&mut self, element: Option<NodeId>) {
        let element = element.filter(|&n| self.is_connected(n));
        self.call_host(Call::Fullscreen, &[Arg::node(element)]);
    }

    /// The answer to [`JsHost::ask_permission`](crate::JsHost::ask_permission):
    /// see [`PermissionAsk`]. `None`: refused.
    pub fn permission_answered(&mut self, number: u32, answer: Option<&str>) {
        self.call_host(Call::Permission, &[Arg::Number(number.into()), answer.map_or(Arg::Nothing, Arg::Text)]);
    }

    /// The answer to [`JsHost::script_font`](crate::JsHost::script_font) or
    /// [`JsHost::fonts_for`](crate::JsHost::fonts_for).
    pub fn font_answered(&mut self, number: u32, done: bool) {
        self.call_host(Call::Font, &[Arg::Number(number.into()), Arg::Flag(done)]);
    }

    /// Whether a form control, or a custom element that is one, has a value
    /// that may be submitted: `validity.valid`. `None` for all other elements
    /// and for controls without validation, such as disabled ones.
    pub fn is_valid(&mut self, node: NodeId) -> Option<bool> {
        match self.call_host(Call::Valid, &[Arg::Node(node)]) {
            Answer::Flag(valid) => Some(valid),
            _ => None,
        }
    }

    /// Fires `securitypolicyviolation`, at an element that is still in the
    /// document or at the document. For a task of its own: not from within a
    /// method of [`JsHost`](crate::JsHost).
    pub fn policy_violated(&mut self, element: Option<NodeId>, violation: &crate::PolicyViolation) {
        let v = violation;
        let element = element.filter(|&n| self.is_connected(n));
        let args = [
            Arg::node(element),
            Arg::Text(if v.enforced { "enforce" } else { "report" }),
            Arg::Number(v.status.into()),
            Arg::Number(v.line.into()),
            Arg::Number(v.column.into()),
            Arg::Text(&v.document),
            Arg::Text(&v.referrer),
            Arg::Text(&v.blocked),
            Arg::Text(&v.directive),
            Arg::Text(&v.policy),
            Arg::Text(&v.source),
            Arg::Text(&v.sample),
        ];
        self.call_host(Call::PolicyViolation, &args);
    }

    fn with_pointer<R>(&self, id: i32, f: impl FnOnce(&mut Pointer) -> R) -> R {
        f(self.shared().pointers.borrow_mut().0.entry(id).or_default())
    }

    fn is_connected(&self, node: NodeId) -> bool {
        self.with_document(|doc| doc.composed_root_node(node) == doc.root())
    }

    fn release(&mut self, input: &PointerInput) {
        self.with_pointer(input.pointer.id, |p| {
            p.pending = None;
            (p.pressed, p.silent) = (false, false);
            p.down = Default::default();
        });
        self.settle_capture(input);
    }

    /// Makes the capture that script asked for happen.
    fn settle_capture(&mut self, input: &PointerInput) {
        let id = input.pointer.id;
        let (old, mut new) = self.with_pointer(id, |p| (p.capture, p.pending));
        if new.is_some_and(|n| !self.is_connected(n)) {
            new = None;
            self.with_pointer(id, |p| p.pending = None);
        }
        if old == new {
            return;
        }
        self.with_pointer(id, |p| p.capture = new);
        let data = EventData::Pointer(input.mouse, input.pointer);
        if let Some(old) = old {
            let target = if self.is_connected(old) {
                EventTarget::Node(old)
            } else {
                EventTarget::Document
            };
            self.dispatch(
                target,
                &TrustedEvent::new("lostpointercapture", data.clone()),
            );
        }
        if let Some(new) = new {
            self.dispatch(new.into(), &TrustedEvent::new("gotpointercapture", data));
        }
    }

    /// Fires what the way from one element to another brings.
    fn point_at(&mut self, input: &PointerInput, target: Option<NodeId>) {
        let id = input.pointer.id;
        let old = self.with_pointer(id, |p| std::mem::replace(&mut p.over, target));
        if old == target {
            return;
        }
        let old = old.filter(|&n| self.is_connected(n));
        // From the inside to the outside, without what both are in.
        let (left, entered) = self.with_document(|doc| {
            let path = |node: Option<NodeId>| -> Vec<NodeId> {
                let nodes = std::iter::successors(node, |&n| parent(doc, n));
                nodes.filter(|&n| doc.is_element(n)).collect()
            };
            let (mut a, mut b) = (path(old), path(target));
            while a.last().is_some() && a.last() == b.last() {
                a.pop();
                b.pop();
            }
            (a, b)
        });
        type Send = fn(&mut JsRuntime, &PointerInput, &str, NodeId, Option<NodeId>);
        let pointer: Send = |js, input, name, node, related| {
            js.send(
                name,
                EventData::Pointer(plain(input.mouse, -1), input.pointer),
                node,
                related,
            );
        };
        let mouse: Send = |js, input, name, node, related| {
            js.send(name, EventData::Mouse(plain(input.mouse, 0)), node, related);
        };
        let families: [(Send, [&str; 4]); 2] = [
            (
                pointer,
                ["pointerout", "pointerleave", "pointerover", "pointerenter"],
            ),
            (mouse, ["mouseout", "mouseleave", "mouseover", "mouseenter"]),
        ];
        let compatible = input.pointer.kind != PointerKind::Touch;
        for (send, [out, leave, over, enter]) in
            families.into_iter().take(if compatible { 2 } else { 1 })
        {
            if let Some(old) = old {
                send(self, input, out, old, target);
                for &n in &left {
                    send(self, input, leave, n, target);
                }
            }
            if let Some(new) = target {
                send(self, input, over, new, old);
                for &n in entered.iter().rev() {
                    send(self, input, enter, n, old);
                }
            }
        }
    }

    /// Returns whether it was prevented.
    fn send(&mut self, name: &str, data: EventData, node: NodeId, related: Option<NodeId>) -> bool {
        // A listener may have taken it out.
        if !self.is_heard(node.into(), name) || !self.is_connected(node) {
            return false;
        }
        let event = TrustedEvent::new(name, data).related(related);
        self.dispatch(node.into(), &event).default_prevented
    }

    fn send_pointer(&mut self, input: &PointerInput, name: &str, node: Option<NodeId>) -> bool {
        let mouse = match name {
            "pointermove" if input.action == PointerAction::Move => plain(input.mouse, -1),
            "pointercancel" => plain(input.mouse, -1),
            _ => MouseFields {
                detail: 0,
                ..input.mouse
            },
        };
        node.is_some_and(|n| self.send(name, EventData::Pointer(mouse, input.pointer), n, None))
    }

    fn send_mouse(&mut self, input: &PointerInput, name: &str, node: Option<NodeId>) -> bool {
        let mouse = match name {
            "mousemove" => plain(input.mouse, 0),
            _ => input.mouse,
        };
        node.is_some_and(|n| self.send(name, EventData::Mouse(mouse), n, None))
    }

    fn common_ancestor(&self, a: Option<NodeId>, b: Option<NodeId>) -> Option<NodeId> {
        let (a, b) = (a?, b?);
        if !self.is_connected(a) || !self.is_connected(b) {
            return None;
        }
        self.with_document(|doc| {
            let path: Vec<_> = std::iter::successors(Some(a), |&n| parent(doc, n)).collect();
            let mut own = std::iter::successors(Some(b), |&n| parent(doc, n));
            own.find(|n| path.contains(n))
                .filter(|&n| doc.is_element(n))
        })
    }

    // ----- the focus -----

    /// Moves the focus to an element, as after a click or the tab key, or takes
    /// it away. Fires `blur`, `focusout`, `focus` and `focusin`, each with the
    /// other element as `relatedTarget`. Returns whether the focus is there
    /// now: listeners may have moved it on, and not every element takes it.
    pub fn focus(&mut self, element: Option<NodeId>) -> bool {
        if self.focused() == element {
            return true;
        }
        self.call_host(Call::Focus, &[Arg::node(element)]);
        self.focused() == element
    }

    /// The element with the focus, which may be in a shadow tree.
    /// [`JsHost::focus_changed`](crate::JsHost::focus_changed) tells when it is
    /// another one.
    pub fn focused(&self) -> Option<NodeId> {
        self.shared().state.borrow().live.focused()
    }

    // ----- forms and the top layer -----

    /// What a custom element has told its `ElementInternals` about its form.
    /// `None` for all other elements.
    pub fn form_state(&mut self, element: NodeId) -> Option<FormState> {
        if self.shared().context.borrow().is_none() {
            return None;
        }
        let Answer::List(list) = self.call_host(Call::FormState, &[Arg::Node(element)]) else {
            return None;
        };
        let mut list = list.into_iter();
        let mut state = FormState {
            valid: list.next()?.is_true(),
            message: list.next()?.text(),
            entries: Vec::new(),
        };
        // Name, value, and of a file its name and type.
        while let (Some(name), Some(value)) = (list.next(), list.next()) {
            let name = match name {
                Answer::Text(name) => Some(name),
                _ => None,
            };
            let value = match value {
                Answer::Bytes(bytes) => FormValue::File {
                    bytes,
                    name: list.next()?.text(),
                    mime: list.next()?.text(),
                },
                other => FormValue::Text(other.text()),
            };
            state.entries.push(FormEntry { name, value });
        }
        Some(state)
    }

    /// The elements in the top layer, the last one above all others: modal
    /// dialogs and open popovers. With a modal dialog, only what is in it or
    /// above it can be used. See
    /// [`JsHost::top_layer_changed`](crate::JsHost::top_layer_changed).
    pub fn top_layer(&self) -> Vec<(NodeId, TopLayerKind)> {
        self.shared().state.borrow().live.top()
    }

    /// The open popovers that have a button that opened them, each with it.
    /// The Tab key goes from the button into its popover.
    pub fn popover_invokers(&self) -> Vec<(NodeId, NodeId)> {
        self.shared().state.borrow().live.openers.borrow().clone()
    }

    /// Whether something is open that the user may close: a popover that is not
    /// manual, a modal dialog, or a dialog with `closedby`. (Those in shadow
    /// trees that are not modal are not looked for.)
    fn has_closable(&mut self) -> bool {
        if self.top_layer().iter().any(|t| t.1 != TopLayerKind::ManualPopover) {
            return true;
        }
        self.with_document(|doc| {
            // No page without the attribute pays for the search.
            let (Some(open), Some(by)) = (doc.atom("open"), doc.atom("closedby")) else {
                return false;
            };
            doc.descendants(doc.root()).any(|n| {
                doc.tag(n) == Some(atoms::DIALOG) && doc.attr(n, by).is_some() && doc.attr(n, open).is_some()
            })
        })
    }

    /// The user wants to close something, as with the escape key: this closes
    /// the topmost popover or modal dialog, unless a listener for `cancel`
    /// prevents it. Returns whether there was one.
    pub fn close_request(&mut self) -> bool {
        self.has_closable() && self.call_host(Call::CloseRequest, &[]).is_true()
    }

    /// The user has clicked an element, or nothing: closes the popovers that
    /// this is outside of. Call it after `pointerup`, if the pointer went down
    /// at the same place.
    pub fn light_dismiss(&mut self, target: Option<NodeId>) {
        if self.has_closable() {
            self.call_host(Call::LightDismiss, &[Arg::node(target)]);
        }
    }

    /// Does what a click on a button with `popovertarget` or `commandfor`
    /// brings, if nobody has prevented it. Returns whether the element is such
    /// a button; everything else is up to the host.
    pub fn activate(&mut self, element: NodeId) -> bool {
        let is_one = self.with_document(|doc| {
            let attribute = |name| {
                let name = doc.peek_atom(name)?;
                doc.attr(element, name)
            };
            attribute("popovertarget").is_some() || attribute("commandfor").is_some()
        });
        is_one
            && self
                .call_host(Call::Activate, &[Arg::Node(element)])
                .is_true()
    }
}

/// The fields for an event that is about no button.
fn plain(mouse: MouseFields, button: i16) -> MouseFields {
    MouseFields {
        button,
        detail: 0,
        ..mouse
    }
}

// ----- for the prelude -----

/// `listened(0, type, active)`: someone listens to a type of event.
fn listened(scope: Scope, args: Args, _rv: Ret) {
    let Some(name) = to_text(scope, args.get(1)) else {
        return;
    };
    let active = args.get(2).is_true();
    let all = &mut *ffi::shared(scope).heap.listened.borrow_mut();
    // More than there are types: script makes them up.
    if all.len() < 4096 || all.contains_key(&name) {
        // `scrollend` follows from `scroll`, see `prelude_end.js`.
        if name == "scrollend" {
            all.entry("scroll".into()).or_default();
        }
        *all.entry(name).or_default() |= active;
    }
}

/// `pointer(element, id, what)`: whether the element has captured the pointer
/// (0), or lets it do so (1) or stop (2).
fn pointer(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(1).int32_value(scope).unwrap_or(0);
    let what = args.get(2).uint32_value(scope).unwrap_or(0);
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let all = &mut *shared.pointers.borrow_mut();
    let Some(p) = all.0.get_mut(&id) else {
        if what != 0 {
            throw_dom(scope, "NotFoundError", "there is no such pointer");
        }
        return rv.set_bool(false);
    };
    match what {
        0 => rv.set_bool(p.pending == Some(node)),
        1 => {
            let state = shared.state.borrow();
            if state.doc.composed_root_node(node) != state.doc.root() {
                throw_dom(
                    scope,
                    "InvalidStateError",
                    "the element is not in the document",
                );
            } else if p.pressed {
                p.pending = Some(node);
            }
        }
        _ if p.pending == Some(node) => p.pending = None,
        _ => {}
    }
}

/// `topLayer(0)`: elements and kinds, one after the other.
fn top_layer(scope: Scope, _args: Args, mut rv: Ret) {
    let top = ffi::shared(scope).state.borrow().live.top();
    let mut list = Vec::new();
    for (node, kind) in top {
        list.push(Arg::Node(node).make(scope));
        list.push(v8::Integer::new(scope, kind as i32).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &list).into());
}

/// `setTop(element, kind, opener)`: puts it at the top, or with 0 takes it
/// out. The opener is the button of a popover, if it has one.
fn set_top(scope: Scope, args: Args, _rv: Ret) {
    let kind = match args.get(1).uint32_value(scope) {
        Some(1) => Some(TopLayerKind::Modal),
        Some(2) => Some(TopLayerKind::AutoPopover),
        Some(3) => Some(TopLayerKind::ManualPopover),
        _ => None,
    };
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let opener = node_arg(scope, args.get(2));
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    state.set_top(node, kind);
    if let (Some(opener), Some(TopLayerKind::AutoPopover | TopLayerKind::ManualPopover)) = (opener, kind) {
        state.live.openers.borrow_mut().push((node, opener));
    }
    let top = state.live.top();
    shared
        .host
        .borrow_mut()
        .top_layer_changed(&state.view(), &top);
}

/// `focused(0)`: the element with the focus or `null`; `focused(0, element)`
/// or `focused(0, null)` changes it.
fn focused(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    if args.length() < 2 {
        let node = shared.state.borrow().live.focused();
        return rv.set(Arg::node(node).make(scope));
    }
    let node = node_arg(scope, args.get(1));
    let state = &mut *shared.state.borrow_mut();
    if state.live.focused.replace(node) != node {
        let live = &state.live;
        let shows = node.is_some_and(|n| !live.pointing.get() || takes_text(&state.doc, n));
        live.visible.set(shows);
        shared.host.borrow_mut().focus_changed(&state.view(), node);
    }
}

/// `activation(0)`: what the user has done: nothing (0), something (1), or
/// something just now (2). `(1)`: whether the page around all frames is of this
/// origin. `(2, control)`: uses up what the user has done and has the host show
/// the picker of the control; `false` if there was nothing.
fn activation(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let now = shared.now();
    let (ever, just) = shared.state.borrow().live.activation(now);
    match args.get(0).uint32_value(scope) {
        Some(1) => {
            let remote = |f: &Rc<crate::frames::Frames>| f.remotes.above().is_some();
            let below = shared.place.frames.get().is_some_and(remote);
            let same = shared.place.main().is_none_or(|main| main.same_origin(&shared));
            rv.set_bool(same && !below);
        }
        Some(2) => {
            let node = node_arg(scope, args.get(1));
            if let Some(node) = node.filter(|_| just) {
                crate::frames::use_activation(&shared);
                let state = &mut *shared.state.borrow_mut();
                shared.host.borrow_mut().show_picker(&state.view(), node);
            }
            rv.set_bool(node.is_some() && just);
        }
        _ => rv.set_int32(i32::from(ever) + i32::from(just)),
    }
}

/// `fullscreen(0)`: the element that fills the screen; `(1)`: whether one may;
/// `(2, element or null)`: asks the host for it, after an activation has been
/// used up; `(3, element or null)`: that is how it is now.
fn fullscreen(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let node = node_arg(scope, args.get(1));
    match args.get(0).uint32_value(scope) {
        Some(1) => rv.set_bool(shared.host.borrow_mut().allows_fullscreen()),
        Some(2) => {
            let now = shared.now();
            if node.is_some() {
                if !shared.host.borrow_mut().allows_fullscreen() {
                    return rv.set_bool(false);
                }
                if !shared.state.borrow().live.activation(now).1 {
                    return rv.set_bool(false);
                }
                crate::frames::use_activation(&shared);
            }
            let state = &mut *shared.state.borrow_mut();
            let mut host = shared.host.borrow_mut();
            rv.set_bool(host.request_fullscreen(&state.view(), node));
        }
        Some(3) => shared.state.borrow().live.fullscreen.set(node),
        _ => {
            let node = shared.state.borrow().live.fullscreen.get();
            rv.set(Arg::node(node).make(scope));
        }
    }
}

/// `permission(0)`: that for notifications, as [`Permission`](crate::Permission) numbers
/// it; `(1, number)`: asks for the clipboard, `(2, number)` for notifications, both after
/// an activation has been used up; `(3, number, title, body)`: shows one; `(4, number,
/// text)`: puts that on the clipboard, for as long as an activation lasts; `(5, number)`: keeps
/// the screen on, until there is an answer or `(6, number)`; `(7, number)`: asks where the user is; `(8, number,
/// text, bytes)`: does something with files, and what is written goes behind the text; `(9, number, film)`:
/// shows that in a small window, after an activation has been used up, until there is an answer or
/// `(10, number)`; `(14, number, sound, pictures)`: asks for microphones and cameras. Whether there will be an answer. A document in a frame may only ask for the screen, the place and
/// a security key, subject to the embedding policy.
fn permission(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let what = args.get(0).uint32_value(scope).unwrap_or(0);
    if shared.place.is_dead() || !shared.place.is_main() && !matches!(what, 5..=7 | 20..=22) || shared.inside.is_some() {
        return rv.set_int32(0);
    }
    if what == 0 {
        let now = shared.host.borrow_mut().notifications();
        return rv.set_int32(now as i32);
    }
    let number = args.get(1).uint32_value(scope).unwrap_or(0);
    let ask = match what {
        1 => PermissionAsk::ReadClipboard,
        2 => PermissionAsk::Notifications,
        5 => PermissionAsk::StayAwake(true),
        6 => PermissionAsk::StayAwake(false),
        7 => PermissionAsk::Place,
        8 => {
            let Some(mut text) = to_text(scope, args.get(2)) else { return };
            if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(args.get(3)) {
                let mut bytes = vec![0; view.byte_length()];
                view.copy_contents(&mut bytes);
                text.push_str(&crate::web::base64_of(&bytes));
            }
            PermissionAsk::Files(text)
        }
        9 => {
            let Some(film) = node_arg(scope, args.get(2)) else { return };
            PermissionAsk::Small(Some(film))
        }
        10 => PermissionAsk::Small(None),
        18 => PermissionAsk::CloseNotice,
        19 => {
            let Some(film) = node_arg(scope, args.get(2)) else {
                return;
            };
            let Some(ticket) = args.get(3).uint32_value(scope) else {
                return;
            };
            PermissionAsk::MenuPicture(film, ticket)
        }
        11 => {
            let Some(text) = to_text(scope, args.get(2)) else { return };
            PermissionAsk::Share(text)
        }
        12 => {
            let Some(element) = node_arg(scope, args.get(2)) else { return };
            PermissionAsk::Pointer(Some(element))
        }
        13 => PermissionAsk::Pointer(None),
        15 => PermissionAsk::Screen,
        16 => PermissionAsk::ReadRich,
        17 => {
            // Fixed order. A dash distinguishes absence from empty text.
            let mut item = String::new();
            for i in 2..5 {
                if i > 2 {
                    item.push('\n');
                }
                if args.get(i).is_undefined() {
                    item.push('-');
                    continue;
                }
                let Ok(view) = v8::Local::<v8::Uint8Array>::try_from(args.get(i)) else {
                    return;
                };
                let n = view.byte_length();
                if n > 3 << 20
                    || (i != 4 && n > 1 << 20)
                    || item.len() + n.div_ceil(3) * 4 > 4 << 20
                {
                    return;
                }
                let mut bytes = vec![0; n];
                if view.copy_contents(&mut bytes) != n {
                    return;
                }
                item.push_str(&crate::web::base64_of(&bytes));
            }
            PermissionAsk::WriteRich(item)
        }
        20 | 21 => {
            let Some(text) = to_text(scope, args.get(2)).filter(|s| s.len() <= 128 << 10) else { return rv.set_bool(false) };
            PermissionAsk::SecurityKey { by: 0, cross: false, create: what == 20, options: Some(text) }
        }
        22 => PermissionAsk::SecurityKey { by: 0, cross: false, create: false, options: None },
        14 => PermissionAsk::Capture { sound: args.get(2).is_true(), pictures: args.get(3).is_true() },
        4 => {
            let Some(text) = to_text(scope, args.get(2)) else { return };
            PermissionAsk::WriteClipboard(text)
        }
        _ => {
            let (Some(title), Some(body)) = (to_text(scope, args.get(2)), to_text(scope, args.get(3))) else { return };
            PermissionAsk::Notify { title, body }
        }
    };
    if !ask.is_free() {
        let now = shared.now();
        if !shared.state.borrow().live.activation(now).1 {
            return rv.set_bool(false);
        }
        if !ask.spares_click() {
            crate::frames::use_activation(&shared);
        }
    }
    let taken = shared.host.borrow_mut().ask_permission(number, ask);
    rv.set_bool(taken);
}

/// `fontsLoading(0)`
fn fonts_loading(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_bool(ffi::shared(scope).state.borrow().live.fonts.get());
}

/// `form[name]`, for what the form and its prototypes do not have.
pub(crate) fn form_control(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    named(scope, name, &args, rv, has_control, Call::FormControl)
}

/// `name in form`
pub(crate) fn form_control_query(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    is_named(scope, name, &args, rv, has_control)
}

/// Asks the prelude about `form[index]` or `select[index]`; `given` is what script puts there.
fn at_index(
    scope: &mut v8::PinScope,
    holder: v8::Local<v8::Object>,
    index: u32,
    given: Option<v8::Local<v8::Value>>,
    found: impl FnOnce(v8::Local<v8::Value>),
) -> v8::Intercepted {
    crate::frames::about(scope, holder, v8::Intercepted::kNo, |scope| {
        let hook = ffi::shared(scope).state.borrow().hooks.host.clone();
        let Some(hook) = hook else {
            return v8::Intercepted::kNo;
        };
        let call = if given.is_some() { Call::SetIndexed } else { Call::Indexed };
        let call = v8::Integer::new(scope, call as i32).into();
        let place = v8::Integer::new_from_unsigned(scope, index).into();
        let this: v8::Local<v8::Value> = v8::undefined(scope).into();
        let hook = v8::Local::new(scope, &hook);
        match hook.call(scope, this, &[call, holder.into(), place, given.unwrap_or(this)]) {
            Some(value) if !value.is_undefined() => {
                found(value);
                v8::Intercepted::kYes
            }
            Some(_) => v8::Intercepted::kNo,
            None => v8::Intercepted::kYes,
        }
    })
}

/// `form[0]` and `select[0]`
pub(crate) fn control_at(
    scope: &mut v8::PinScope,
    index: u32,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    at_index(scope, args.holder(), index, None, |value| rv.set(value))
}

/// `0 in form`
pub(crate) fn control_at_query(
    scope: &mut v8::PinScope,
    index: u32,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    at_index(scope, args.holder(), index, None, |_| rv.set_int32(0))
}

/// `select[0] = option`
pub(crate) fn set_option_at(
    scope: &mut v8::PinScope,
    index: u32,
    value: v8::Local<v8::Value>,
    args: v8::PropertyCallbackArguments,
    _rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    at_index(scope, args.holder(), index, Some(value), |_| {})
}

/// `document[name]`, for what the document and its prototypes do not have.
pub(crate) fn document_named(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    named(scope, name, &args, rv, in_document, Call::DocumentNamed)
}

/// `name in document`
pub(crate) fn document_named_query(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    is_named(scope, name, &args, rv, in_document)
}

type Finds = fn(&mut v8::PinScope, v8::Local<v8::Object>, v8::Local<v8::Name>) -> bool;

/// What an object with a handler for names has under a name of its own, or has got from its
/// prototypes. A handler that masks nothing is only asked if there is no such property, but
/// optimized code goes by the shape of the object: that of one with its properties in a
/// dictionary stays the same when it gets another one, and V8 then asks the handler still
/// and believes it that there is nothing. So each handler looks here first.
pub(crate) fn has_real(scope: &v8::PinScope, holder: v8::Local<v8::Object>, name: v8::Local<v8::Name>) -> bool {
    holder.has_real_named_property(scope, name) == Some(true)
}

/// Its value, see [`has_real`].
pub(crate) fn real_value(
    scope: &mut v8::PinScope,
    holder: v8::Local<v8::Object>,
    name: v8::Local<v8::Name>,
    rv: &mut v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    // If that throws, nobody else is to be asked.
    if let Some(value) = holder.get_real_named_property(scope, name) {
        rv.set(value);
    }
    v8::Intercepted::kYes
}

/// The same for the attributes.
pub(crate) fn real_attributes(
    scope: &mut v8::PinScope,
    holder: v8::Local<v8::Object>,
    name: v8::Local<v8::Name>,
    rv: &mut v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    let found = holder.get_real_named_property_attributes(scope, name);
    rv.set_int32(found.map_or(0, |a| a.as_u32() as i32));
    v8::Intercepted::kYes
}

fn named(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: &v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
    has: Finds,
    call: Call,
) -> v8::Intercepted {
    let holder = args.holder();
    if has_real(scope, holder, name) {
        return real_value(scope, holder, name, &mut rv);
    }
    crate::frames::about(scope, holder, v8::Intercepted::kNo, |scope| {
        if !has(scope, holder, name) {
            return v8::Intercepted::kNo;
        }
        let hook = ffi::shared(scope).state.borrow().hooks.host.clone();
        let Some(hook) = hook else {
            return v8::Intercepted::kNo;
        };
        let call = v8::Integer::new(scope, call as i32).into();
        let this = v8::undefined(scope).into();
        let hook = v8::Local::new(scope, &hook);
        match hook.call(scope, this, &[call, holder.into(), name.into()]) {
            Some(value) if !value.is_undefined() => {
                rv.set(value);
                v8::Intercepted::kYes
            }
            Some(_) => v8::Intercepted::kNo,
            None => v8::Intercepted::kYes,
        }
    })
}

fn is_named(
    scope: &mut v8::PinScope,
    name: v8::Local<v8::Name>,
    args: &v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Integer>,
    has: Finds,
) -> v8::Intercepted {
    let holder = args.holder();
    if has_real(scope, holder, name) {
        return real_attributes(scope, holder, name, &mut rv);
    }
    crate::frames::about(scope, holder, v8::Intercepted::kNo, |scope| {
        if !has(scope, holder, name) {
            return v8::Intercepted::kNo;
        }
        // Not read-only: the page may put something else there.
        rv.set_int32(v8::PropertyAttribute::DONT_ENUM.as_u32() as i32);
        v8::Intercepted::kYes
    })
}

/// Whether the document has a property for an element with the name.
fn in_document(
    scope: &mut v8::PinScope,
    document: v8::Local<v8::Object>,
    name: v8::Local<v8::Name>,
) -> bool {
    use lean_dom::atoms::{EMBED, FORM, ID, IFRAME, IMG, NAME, OBJECT};
    let Ok(name) = v8::Local::<v8::String>::try_from(name) else {
        return false;
    };
    let name = name.to_rust_string_lossy(scope);
    let state = ffi::shared(scope).state.borrow();
    if ffi::wrapper_node(document) != Some(state.doc.root()) {
        return false;
    }
    let versions = (state.index.tree_version, state.name_version);
    let mut names = state.names.borrow_mut();
    if names.as_ref().is_none_or(|n| n.0 != versions) {
        let doc = &state.doc;
        let mut all = std::collections::HashSet::new();
        for node in doc.descendants(doc.root()) {
            let Some(tag @ (EMBED | FORM | IFRAME | IMG | OBJECT)) = doc.tag(node) else {
                continue;
            };
            let named = doc.attr(node, NAME).filter(|n| !n.is_empty());
            all.extend(named.map(str::to_owned));
            if tag == OBJECT || tag == IMG && named.is_some() {
                let id = doc.attr(node, ID).filter(|n| !n.is_empty());
                all.extend(id.map(str::to_owned));
            }
        }
        *names = Some((versions, all));
    }
    names.as_ref().is_some_and(|n| n.1.contains(&name))
}

/// Whether something in the form has the name or the id.
fn has_control(
    scope: &mut v8::PinScope,
    form: v8::Local<v8::Object>,
    name: v8::Local<v8::Name>,
) -> bool {
    let Some(form) = ffi::wrapper_node(form) else {
        return false;
    };
    let Ok(name) = v8::Local::<v8::String>::try_from(name) else {
        return false;
    };
    if name.length() == 0 {
        return false;
    }
    let name = name.to_rust_string_lossy(scope);
    let state = ffi::shared(scope).state.borrow();
    let doc = &state.doc;
    if !doc.is_element(form) {
        return false;
    }
    let is = |n: NodeId, attribute| doc.attr(n, attribute) == Some(name.as_str());
    let mut inside = doc.descendants(form);
    inside.any(|n| is(n, lean_dom::atoms::NAME) || is(n, lean_dom::atoms::ID))
}

/// `playing(element, on)`: whether an `<audio>` or `<video>` is not paused.
fn set_playing(scope: Scope, args: Args, _rv: Ret) {
    let Some(node) = node_arg(scope, args.get(0)) else {
        return;
    };
    let state = ffi::shared(scope).state.borrow();
    let playing = &mut *state.live.playing.borrow_mut();
    playing.retain(|&n| n != node);
    if args.get(1).is_true() {
        playing.push(node);
    }
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "playing", set_playing);
    add_native(s, natives, "listened", listened);
    add_native(s, natives, "pointer", pointer);
    add_native(s, natives, "topLayer", top_layer);
    add_native(s, natives, "setTop", set_top);
    add_native(s, natives, "focused", focused);
    add_native(s, natives, "activation", activation);
    add_native(s, natives, "fullscreen", fullscreen);
    add_native(s, natives, "permission", permission);
    add_native(s, natives, "fontsLoading", fonts_loading);
}
