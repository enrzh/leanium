//! Input to a page: events for its scripts, then what the browser does.
//!
//! Every event goes to script first; the default action follows unless a
//! listener prevented it. Pages without scripts take the same path without
//! the events.

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::{
    BlobData, EventData, EventTarget, JsRuntime, KeyFields, Listening, MouseFields, MutationRecord, Mutations, PointerAction, PointerFields,
    MediaControl, PointerInput, PointerOutcome, TopLayerKind, Transfer, TransferAccess, TrustedEvent,
};
use lean_layout::HitResult;
use lean_paint::{Point, Rect};
use lean_style::{Appearance, ComputedStyle, Cursor, Direction, Display, ElementState, LengthPercentage, StyleMap, TextAlign, TextTransform, Url};

use super::clicked::Clicked;
use super::edit::{from_utf16, to_utf16};
use super::files::{PickedFile, FOR_HANDLE};
use super::forms::{self, Submission, TextKind};
use super::hit::{Gesture, Selection, GESTURE};
use super::order::{tab_order, Rules};
use super::undo::{History, Left};
use super::{connected, displayed, resolve_link_in, Command, Engine, Key, Mods, Motion, Navigation, PageSession, TextEdit, Update};
use crate::download::{Answer, Offer, Save};
use crate::bars::{Bar, Bars};
use crate::controls::{self, Part, PlayerControls, State};
use crate::frames::{Goal, Order};
use crate::security::ReferrerPolicy;
use crate::shadow::{around, below};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod access;
mod services;
mod caret;
mod drag;
pub(super) use drag::Drags;
mod editable;
mod entries;
mod held;
mod picker;
mod pull;
mod sight;
use sight::lines;
mod slider;
mod spelling;
mod logins;
pub use logins::{Login, LoginField, NewPassword};
mod menu;
pub use menu::Menu;

/// Numbers the questions for files.
static ASKS: AtomicU64 = AtomicU64::new(1);

/// Two clicks within this time and distance are a double click.
const DOUBLE: Duration = Duration::from_millis(500);
const NEAR: f32 = 5.0;

/// With more of them, controls only show again whether they are valid when they
/// are changed themselves.
const MOST_JUDGED: usize = 500;

/// The events that a movement of the pointer brings.
const MOVES: [&str; 10] = [
    "pointermove", "mousemove", "pointerover", "pointerout", "pointerenter", "pointerleave", "mouseover", "mouseout",
    "mouseenter", "mouseleave",
];

/// What the pointer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    /// It moved, or the page moved under it.
    Move,
    /// It left the page.
    Leave,
    /// A button went down: 0 left, 1 middle, 2 right.
    Down(u8),
    /// A button went up.
    Up(u8),
    /// The mouse was moved while a page holds the pointer: the point is how far.
    Push,
}

/// The list of a `<select>`.
#[derive(Clone, Debug, PartialEq)]
pub struct Popup {
    /// The control: in page coordinates, or in those of the viewport.
    pub rect: Rect,
    /// The control does not scroll with the page.
    pub fixed: bool,
    /// The entries, and whether each can be chosen.
    pub options: Vec<(String, bool)>,
    /// The current entry.
    pub selected: Option<usize>,
}

/// Marks drawn over the page. They move without a layout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overlay {
    /// Selected plain text for Services.
    pub service: Option<lean_ipc::favor::ServiceText>,
    /// The rectangles are relative to the viewport, not to the page.
    pub fixed: bool,
    /// The caret in the focused text field.
    pub caret: Option<Rect>,
    /// Its colour as red, green, blue, alpha.
    pub caret_ink: [u8; 4],
    /// The colour of the text there.
    pub ink: [u8; 3],
    /// Selected text.
    pub selection: Vec<Rect>,
    /// Text that the user looks for. Always relative to the page.
    pub found: Vec<Rect>,
    /// The match that the user has gone to.
    pub found_now: Vec<Rect>,
    /// Lines under text that an input method is still working on.
    pub composed: Vec<Rect>,
    /// Around the focused element.
    pub ring: Option<Rect>,
    /// Scrollbars of boxes and frames inside the page. Each knows itself what
    /// it is relative to.
    pub bars: Vec<Bar>,
    /// Controls of `<video controls>` and `<audio controls>`.
    pub players: Vec<PlayerControls>,
}

/// A text field being edited.
pub(super) struct Edit {
    node: NodeId,
    kind: TextKind,
    text: TextEdit,
    /// The value when it was last reported by a `change` event.
    reported: String,
    history: History,
}

/// The state of pointer and keyboard.
#[derive(Default)]
pub(super) struct Input {
    building_form_data: Vec<NodeId>,
    video_menu: Option<(u32, NodeId)>,
    /// What frames wait for.
    pub(super) asks: super::asks::Asks,
    pub focus: Option<NodeId>,
    /// Where the user leads it right now. If it goes elsewhere, that is script.
    pub(super) wanted: Option<NodeId>,
    /// It is where the user has led it, by a click of his own or Tab.
    led: bool,
    pub edit: Option<Edit>,
    /// The caret has moved, and the field is to be scrolled to it.
    seeks_caret: bool,
    /// The user has moved it, and the page is to be scrolled to it.
    follows_caret: bool,
    /// The same for that of a script, which moves it later.
    awaited: Option<caret::Awaited>,
    /// Something is selected with the pointer beyond the edge of what is scrolled.
    pull: Option<pull::Pull>,
    /// The focus came by keyboard.
    ring: bool,
    /// The next focus change comes from the keyboard.
    by_key: bool,
    hover: Option<NodeId>,
    told: Option<(Cursor, Option<String>)>,
    pub(super) point: (f32, f32),
    /// How far it went last.
    movement: (f32, f32),
    pub(super) pressed: Option<(NodeId, u8)>,
    buttons: u8,
    /// Text is being selected with the pointer.
    selecting: bool,
    /// The slider that the pointer moves.
    sliding: Option<slider::Sliding>,
    pub(super) clicks: u32,
    last_click: Option<(Instant, (f32, f32))>,
    /// What can be scrolled around the place that was clicked last, innermost first: keys move
    /// it as long as nothing has the focus.
    pressed_in: Vec<NodeId>,
    popup: Option<NodeId>,
    picker: Option<picker::Choices>,
    /// Keyboard focus in a multiple select, independent of selectedness.
    option_focus: Option<(NodeId, usize)>,
    /// The control that waits for files, and the number of the question.
    choosing: Option<(u64, NodeId)>,
    /// The same for a frame.
    pub(super) files_frame: Option<(u64, NodeId)>,
    /// The frame that has a list open.
    pub(super) popup_frame: Option<NodeId>,
    /// The frame that the pointer is over, and how many buttons were pressed there.
    pub(super) frame: Option<NodeId>,
    pub(super) frame_buttons: u32,
    /// Text of the page that is selected, and whether the pointer still does.
    pub(super) selection: Option<Selection>,
    pub(super) selecting_page: bool,
    /// What can be taken back in fields that had the focus.
    left: Left,
    /// Its rectangles in a layout.
    pub(super) marks: super::highlight::Marks,
    /// The version of the page that has what `CSS.highlights` marks, if there is anything.
    pub(super) marked_at: Option<u64>,
    pub(super) gesture: Gesture,
    /// What the wheel was last told to, where the pointer was, and when.
    wheeled: Option<Wheeled>,
    /// The pointer is over an element that can be scrolled.
    pub(super) over_scroller: bool,
    /// `touch-action` there forbids to magnify the page.
    pub(super) no_pinch: bool,
    /// Bytes of the edited text that an input method is still working on.
    pub(super) composing: Option<std::ops::Range<usize>>,
    /// What was there when it had last sent something.
    composed: String,
    /// Controls that match `:user-valid` or `:user-invalid`, and maybe some
    /// that are gone.
    judged: HashSet<NodeId>,
    /// Scrollbars of elements, and in a frame that of the document.
    pub(super) bars: Bars<Option<NodeId>>,
    /// The button went down on one of them, so script hears nothing of it.
    pub(super) on_bar: bool,
    /// What the browser is told of logins.
    logins: logins::Logins,
    /// Someone reads the page.
    reading: Option<access::Reading>,
    /// Words that the browser checks.
    spelling: spelling::Spelling,
    /// What is known of the element that the page can be edited in.
    pub(super) hosted: editable::Hosted,
    /// What is dragged.
    pub(super) drags: Drags,
    /// The element that holds the pointer.
    pub(super) hold: held::Hold,
}

impl Input {
    /// A release swallowed while the old picture is visible cannot end a gesture later.
    pub(super) fn cancel_pointer(&mut self) {
        self.pressed = None;
        self.buttons = 0;
        self.frame_buttons = 0;
        self.selecting = false;
        self.selecting_page = false;
        self.sliding = None;
        self.pull = None;
        self.drags = Default::default();
    }

    /// The user has been asked for files.
    pub(super) fn is_choosing(&self) -> bool {
        self.choosing.is_some() || self.files_frame.is_some()
    }
}

/// What a click on an element does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Check(NodeId),
    Submit(NodeId),
    Reset(NodeId),
    Files(NodeId),
    Follow(NodeId),
    Label(NodeId),
    Toggle(NodeId),
}

/// The closest element around `node`, itself included, that does something.
fn action_of(doc: &Document, node: NodeId) -> Option<Action> {
    for n in std::iter::once(node).chain(around(doc, node)) {
        if !doc.is_html_element(n) {
            continue;
        }
        match doc.tag(n) {
            Some(a::INPUT | a::BUTTON | a::SELECT | a::TEXTAREA) => {
                if forms::is_disabled(doc, n) {
                    return None;
                }
                return if forms::is_checkable(doc, n) {
                    Some(Action::Check(n))
                } else if forms::is_submit(doc, n) {
                    Some(Action::Submit(n))
                } else if forms::input_type(doc, n).as_deref() == Some("file") {
                    Some(Action::Files(n))
                } else {
                    forms::is_reset(doc, n).then_some(Action::Reset(n))
                };
            }
            Some(a::A | a::AREA) if doc.attr(n, a::HREF).is_some() => return Some(Action::Follow(n)),
            Some(a::LABEL) => return Some(Action::Label(n)),
            _ if doc.tag_name(n) == Some("summary") => {
                let details = doc.parent(n).filter(|&p| doc.tag_name(p) == Some("details"))?;
                let first = doc.children(details).find(|&c| doc.tag_name(c) == Some("summary"));
                return (first == Some(n)).then_some(Action::Toggle(details));
            }
            _ => {}
        }
    }
    None
}

/// The link that a click on `node` follows.
pub(super) fn link_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    match action_of(doc, node) {
        Some(Action::Follow(link)) => Some(link),
        _ => None,
    }
}

/// Whether the user is kept from an element: by `inert`, or by a modal dialog
/// when it is in none of those that are `usable`, which are free of both.
fn is_blocked(doc: &Document, usable: Option<&[NodeId]>, node: NodeId) -> bool {
    for n in std::iter::once(node).chain(around(doc, node)) {
        if usable.is_some_and(|free| free.contains(&n)) {
            return false;
        }
        if doc.attr(n, a::INERT).is_some() {
            return true;
        }
    }
    usable.is_some()
}

/// What the wheel turns over. When it has left its place in the document or its
/// box, that is over.
#[derive(Clone, Copy)]
struct Wheeled {
    node: NodeId,
    place: [Option<NodeId>; 2],
    point: (f32, f32),
    at: Instant,
}

fn place_of(doc: &Document, node: NodeId) -> [Option<NodeId>; 2] {
    [doc.parent(node), doc.prev_sibling(node)]
}

/// Whether an element is not just there for its children.
fn has_box(styles: &StyleMap, node: NodeId) -> bool {
    styles.get(node).is_some_and(|s| !matches!(s.layout.display, Display::None | Display::Contents))
}

/// The innermost element that contains both.
fn common(doc: &Document, x: NodeId, y: NodeId) -> Option<NodeId> {
    let all: Vec<NodeId> = std::iter::once(x).chain(around(doc, x)).collect();
    std::iter::once(y).chain(around(doc, y)).find(|n| all.contains(n) && doc.is_element(*n))
}

/// Where the text of a control starts and ends, inside border and padding.
pub(crate) fn content_box(r: Rect, st: &ComputedStyle) -> Rect {
    let px = |l: &LengthPercentage| match l {
        LengthPercentage::Px(v) => *v,
        LengthPercentage::Percent(p) => p * r.width,
        LengthPercentage::Calc(_) => 0.0,
    };
    let (l, v) = (&st.layout, &st.visual);
    let left = v.border_left_width + px(&l.padding_left);
    let top = v.border_top_width + px(&l.padding_top);
    let right = v.border_right_width + px(&l.padding_right);
    let bottom = v.border_bottom_width + px(&l.padding_bottom);
    Rect::new(r.x + left, r.y + top, (r.width - left - right).max(1.0), (r.height - top - bottom).max(1.0))
}

/// The place in front of a character, and behind the last one.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stop {
    x: f32,
    /// Where the character ends: on the left, if the text goes there.
    end: f32,
    top: f32,
    height: f32,
}

/// The one that is closest to a point: first by lines, then in the line.
fn closest(stops: &[Stop], x: f32, y: f32) -> Option<usize> {
    let away = |s: &Stop| {
        let dy = (s.top - y).max(y - s.top - s.height).max(0.0);
        (dy, (s.x - x).abs())
    };
    let near = stops.iter().enumerate().min_by(|a, b| {
        let (a, b) = (away(a.1), away(b.1));
        a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
    });
    near.map(|(i, _)| i)
}

impl PageSession<'_> {
    // ----- events for scripts -----

    /// Whether anything listens to one of these events.
    pub(super) fn heard(&self, types: &[&str]) -> bool {
        let Engine::Live(l) = &self.engine else { return false };
        types.iter().any(|t| self.known.contains(*t) || l.js().listening(t) != Listening::No)
    }

    /// Does something that makes script run.
    pub(super) fn stir<R>(&mut self, f: impl FnOnce(&mut JsRuntime) -> R) -> Option<R> {
        let Engine::Live(l) = &mut self.engine else { return None };
        let out = l.run(f);
        self.after_script();
        out
    }

    /// Names a node to the next call of the bridge.
    pub(super) fn point_at(&mut self, node: NodeId) {
        self.follow_opening();
        if let (Engine::Live(l), Some(b)) = (&mut self.engine, &self.bridge) {
            l.run(|js| js.dispatch_event(node, &b.probe, true));
        }
    }

    /// Dispatches a trusted event. Returns false if it was prevented.
    fn fire(&mut self, node: NodeId, name: &str, data: EventData) -> bool {
        // The script engine notes by `input` that the user has edited the control.
        if name != "input" && !self.heard(&[name]) || !self.engine.doc(|d| connected(d, node)) {
            return true;
        }
        let event = TrustedEvent::new(name, data);
        !self.stir(|js| js.dispatch(EventTarget::Node(node), &event)).unwrap_or_default().default_prevented
    }

    /// Dispatches a trusted event without properties of its own.
    pub(super) fn fire_plain(&mut self, node: NodeId, name: &str, bubbles: bool) -> bool {
        if self.bridge.is_none() || !self.engine.doc(|d| d.is_alive(node)) {
            return true;
        }
        let event = TrustedEvent { bubbles, ..TrustedEvent::new(name, EventData::Plain) };
        !self.stir(|js| js.dispatch(EventTarget::Node(node), &event)).unwrap_or_default().default_prevented
    }

    fn mouse_fields(&self, button: i16, detail: u32, mods: Mods) -> MouseFields {
        let pair = |p: (f32, f32)| (f64::from(p.0), f64::from(p.1));
        let point = pair(self.input.point);
        MouseFields {
            client: point,
            screen: point,
            movement: pair(self.input.movement),
            button,
            buttons: self.input.buttons.into(),
            detail,
            modifiers: mods.into(),
        }
    }

    /// As a click, which is a pointer event.
    fn click_fields(&self, button: i16, detail: u32, mods: Mods) -> EventData {
        EventData::Pointer(self.mouse_fields(button, detail, mods), PointerFields::default())
    }

    /// Tells script what the pointer does. The way of the pointer over the
    /// elements follows from that.
    fn point(&mut self, action: PointerAction, target: Option<NodeId>, button: i16, mods: Mods) -> PointerOutcome {
        let nobody = matches!(action, PointerAction::Move | PointerAction::Leave) && !self.heard(&MOVES);
        if nobody || self.bridge.is_none() {
            return PointerOutcome { target, ..PointerOutcome::default() };
        }
        let pressure = if self.input.buttons == 0 { 0.0 } else { 0.5 };
        let input = PointerInput {
            action,
            target,
            mouse: self.mouse_fields(button, if button < 0 { 0 } else { self.input.clicks.max(1) }, mods),
            pointer: PointerFields { pressure, ..PointerFields::default() },
        };
        self.stir(|js| js.pointer(&input)).unwrap_or_default()
    }

    // ----- the top layer -----

    /// The modal dialog that blocks the rest of the page.
    fn modal(&self) -> Option<NodeId> {
        let Engine::Live(l) = &self.engine else { return None };
        l.js().top_layer().iter().rev().find(|t| t.1 == TopLayerKind::Modal).map(|t| t.0)
    }

    fn modal_or_popover(&self) -> bool {
        matches!(&self.engine, Engine::Live(l) if !l.js().top_layer().is_empty())
    }

    /// Whether the pointer is at the backdrop of the modal dialog that `node`
    /// is: hits there are reported as ones on the dialog.
    fn is_backdrop(&self, node: NodeId) -> bool {
        if self.modal() != Some(node) {
            return false;
        }
        let Some((r, fixed)) = self.rect_of(node) else { return false };
        let scroll = if fixed { (0.0, 0.0) } else { self.view.borrow().scroll };
        let (x, y) = (self.input.point.0 + scroll.0, self.input.point.1 + scroll.1);
        x < r.x || y < r.y || x >= r.x + r.width || y >= r.y + r.height
    }

    /// With a modal dialog, what can be used all the same: that and what is
    /// above it.
    fn usable(&self) -> Option<Vec<NodeId>> {
        let Engine::Live(l) = &self.engine else { return None };
        let top = l.js().top_layer();
        let from = top.iter().rposition(|t| t.1 == TopLayerKind::Modal)?;
        Some(top[from..].iter().map(|t| t.0).collect())
    }

    // ----- the pointer -----

    pub(super) fn mouse(&mut self, kind: MouseKind, point: (f32, f32), mods: Mods, now: Instant) {
        // Positions have to be those of the document as it is now.
        if self.is_dirty() {
            self.refresh();
        }
        if self.mouse_held(kind, point, mods) {
            return;
        }
        let old = std::mem::replace(&mut self.input.point, point);
        let moved = old != point;
        self.input.movement = if moved { (point.0 - old.0, point.1 - old.1) } else { (0.0, 0.0) };
        if self.point_at_bars(kind, now) {
            return;
        }
        let mut hit = if kind == MouseKind::Leave { None } else { self.hit(point) };
        if let Some(h) = &mut hit {
            self.look_at_paper(h, point);
        }
        let usable = self.usable();
        if let Some(h) = hit.filter(|h| self.engine.doc(|d| is_blocked(d, usable.as_deref(), h.node))) {
            // What is beside a modal dialog is its backdrop.
            // Without one, what is inert is as if it were not there.
            let free = |d: &Document| around(d, h.node).find(|&n| !is_blocked(d, None, n));
            hit = self.modal().or_else(|| self.engine.doc(free)).map(|node| {
                let mut backdrop = h;
                backdrop.node = node;
                (backdrop.link_href_node, backdrop.text_offset, backdrop.scroll_node) = (None, None, None);
                backdrop
            });
        }
        // In a frame, the wheel may be for that.
        let over = hit.is_some_and(|h| h.scroll_node.is_some() || self.frame(h.node).is_some());
        let no_pinch = hit.is_some_and(|h| !self.may_pinch(h.node));
        if (over, no_pinch) != (self.input.over_scroller, self.input.no_pinch) {
            (self.input.over_scroller, self.input.no_pinch) = (over, no_pinch);
            self.update_listens();
        }
        let crossed = self.hover(hit);
        let target = hit.map(|h| h.node);
        match kind {
            MouseKind::Leave => drop(self.point(PointerAction::Leave, None, -1, mods)),
            MouseKind::Move if moved || crossed => {
                // In a frame, it only comes and goes.
                if crossed || target.is_none_or(|t| self.frame(t).is_none()) {
                    self.point(PointerAction::Move, target, -1, mods);
                }
            }
            _ => {}
        }
        if kind == MouseKind::Move && (self.slide_on() || self.begin_drag(point, mods)) {
            return;
        }
        if self.mouse_in_frame(kind, hit, mods) {
            return;
        }
        match (kind, hit) {
            (MouseKind::Move, _) => self.select_on(point, now),
            (MouseKind::Down(button), Some(hit)) => self.pressed(hit, button, mods, now),
            (MouseKind::Up(button), _) => self.released(target, button, mods),
            _ => {}
        }
    }

    /// The pointer is over an element. Returns whether it is another one now.
    fn hover(&mut self, hit: Option<HitResult>) -> bool {
        let target = hit.map(|h| h.node);
        let old = self.input.hover.filter(|&n| self.engine.doc(|d| connected(d, n)));
        if old != target {
            self.input.hover = target;
            let changes = self.engine.doc(|d| self.view.borrow_mut().states.set_hovered(d, target));
            self.restated(changes);
            let active = self.input.pressed.filter(|p| p.1 == 0).map(|p| p.0);
            self.tell_pointed(active);
        }
        let told = hit.map(|h| self.under_pointer(h)).unwrap_or((Cursor::Default, None));
        if self.input.told.as_ref() != Some(&told) {
            self.updates.push(Update::Hover { cursor: told.0, link: told.1.clone() });
            self.input.told = Some(told);
        }
        old != target
    }

    /// For `:hover` and `:active` in the selectors of script.
    fn tell_pointed(&self, active: Option<NodeId>) {
        if let Engine::Live(l) = &self.engine {
            l.js().set_pointed(self.input.hover, active);
        }
    }

    /// The shape of the pointer over an element, and the link there.
    fn under_pointer(&self, hit: HitResult) -> (Cursor, Option<String>) {
        let (node, link) = (hit.node, hit.link_href_node);
        let v = self.view.borrow();
        let set = v.styles.as_ref().and_then(|s| s.get(node)).map(|s| s.text.cursor);
        let hosted = self.host_of(node).is_some();
        self.engine.doc(|doc| {
            let cursor = match set.unwrap_or(Cursor::Auto) {
                Cursor::Auto if hosted => Cursor::Text,
                Cursor::Auto if forms::text_kind(doc, node).is_some() => Cursor::Text,
                Cursor::Auto if link.is_some() => Cursor::Pointer,
                Cursor::Auto => hit.cursor,
                other => other,
            };
            let href = link.and_then(|l| resolve_link_in(&self.page_url, &self.base, doc.attr(l, a::HREF)?, self.services.borrow().encoding));
            (cursor, href.map(String::from))
        })
    }

    fn pressed(&mut self, hit: HitResult, button: u8, mods: Mods, now: Instant) {
        let target = hit.node;
        self.input.buttons |= [1, 4, 2].get(button as usize).copied().unwrap_or(0);
        let point = self.input.point;
        let again = self.input.last_click.is_some_and(|(t, p)| {
            now.saturating_duration_since(t) < DOUBLE && (p.0 - point.0).hypot(p.1 - point.1) < NEAR
        });
        self.input.clicks = if again { self.input.clicks + 1 } else { 1 };
        self.input.last_click = Some((now, point));
        self.input.pressed = Some((target, button));
        if button == 0 {
            self.input.pressed_in = self.scrollers(target).iter().map(|b| b.node).take(16).collect();
            let changes = self.engine.doc(|d| self.view.borrow_mut().states.set_active(d, Some(target)));
            self.restated(changes);
            self.tell_pointed(Some(target));
        }
        let had_popup = self.input.popup;
        let go = !self.point(PointerAction::Down, Some(target), button.into(), mods).default_prevented;
        let slides = go && button == 0 && self.begin_slide(target);
        // Selected text may be dragged: it stays as it is until the button comes up again.
        if go && button == 0 && (slides || !self.note_drag(hit, point, mods)) {
            let to = {
                let v = self.view.borrow();
                let boxed = |n| v.styles.as_ref().is_none_or(|s| has_box(s, n));
                self.engine.doc(|d| forms::focus_at(d, target, self.input.focus, &boxed))
            };
            let to = self.focus_to_edit(target, to);
            // A press on a label moves the focus when the click arrives.
            let label = self.engine.doc(|d| matches!(action_of(d, target), Some(Action::Label(_))));
            if !label || to.is_some() {
                self.input.by_key = false;
                self.view.borrow_mut().shows_focus = to.is_none();
                self.set_focus(to);
                self.led_to(to);
            }
            if let Some(edit) = self.input.edit.as_ref().filter(|e| Some(e.node) == to) {
                let whole = edit.kind != TextKind::Area;
                self.place_caret(point, mods.shift);
                match self.input.clicks {
                    1 => self.input.selecting = true,
                    2 => self.edit_caret(TextEdit::select_word),
                    _ if whole => self.select_field(),
                    _ => {}
                }
            }
            if self.input.edit.as_ref().map(|e| e.node) != to || to.is_none() {
                // Links and controls are pressed, not selected.
                let edits = self.is_pressed_to_edit(target);
                let pressed = !edits && (self.may_drag() || hit.link_href_node.is_some() || self.engine.doc(|d| action_of(d, target)).is_some());
                // What is on the page of a file is selected there.
                let pressed = self.choose_from(target, point, !pressed, mods.shift) || pressed;
                let at = hit.text_offset.filter(|_| !pressed);
                // Beside a line, a movement starts to select at its end.
                let at = if at.is_none() && !pressed && to.is_none() && self.input.clicks == 1 { self.text_at(point) } else { at };
                self.select_from(at, mods.shift);
                if let Some(at) = at.filter(|_| self.input.clicks > 1) {
                    self.select_around(at, self.input.clicks > 2);
                }
                if edits {
                    self.press_in_host(target, hit.text_offset, point, mods.shift);
                }
            }
            let select = to.filter(|&n| self.engine.doc(|d| d.tag(n) == Some(a::SELECT)));
            if let Some(select) = select.filter(|s| had_popup != Some(*s)) {
                self.open_popup(select);
            } else if let Some(node) = to.filter(|s| had_popup != Some(*s)) {
                self.open_picker(node, Some(point.0));
            }
            if slides {
                self.slide_on();
            }
        }
        if button == 2 {
            if go {
                self.focus_for_menu(target, point);
            }
            // With Shift the user wants the menu, whatever the page makes of that.
            if mods.shift || self.fire(target, "contextmenu", self.click_fields(2, 0, mods)) {
                self.open_menu(target, hit.link_href_node, point);
            }
        }
    }

    fn released(&mut self, target: Option<NodeId>, button: u8, mods: Mods) {
        self.input.buttons &= ![1, 4, 2].get(button as usize).copied().unwrap_or(0);
        self.end_press();
        self.input.selecting = false;
        self.input.pull = None;
        if std::mem::take(&mut self.input.selecting_page) && self.selection().is_none() {
            self.input.selection = None;
            self.update_listens();
        }
        self.end_choosing();
        let changes = self.engine.doc(|d| self.view.borrow_mut().states.set_active(d, None));
        self.restated(changes);
        self.tell_pointed(None);
        let detail = self.input.clicks.max(1);
        let up = self.point(PointerAction::Up, target, button.into(), mods);
        if button == 0 {
            self.end_slide();
        }
        let Some((down, _)) = self.input.pressed.take().filter(|p| p.1 == button) else { return };
        if self.bridge.is_some() && target == Some(down) {
            // What is beside a modal dialog is its backdrop, outside of it.
            let on = target.filter(|&t| !self.is_backdrop(t));
            self.stir(|js| js.light_dismiss(on));
        }
        let target = if self.bridge.is_some() {
            // Script may have kept the pointer to an element.
            up.click
        } else {
            target.and_then(|t| self.engine.doc(|d| common(d, down, t)))
        };
        let Some(target) = target.filter(|&t| self.engine.doc(|d| connected(d, t))) else { return };
        match button {
            0 if self.work_player(target) => {}
            0 => {
                self.click(target, mods, detail);
                if detail == 2 {
                    self.fire(target, "dblclick", EventData::Mouse(self.mouse_fields(0, 2, mods)));
                }
            }
            1 => {
                if self.fire(target, "auxclick", self.click_fields(1, detail, mods)) {
                    if let Some(Action::Follow(link)) = self.engine.doc(|d| action_of(d, target)) {
                        let clicked = self.clicked(link);
                        self.follow(&clicked, true);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn wheel(&mut self, point: (f32, f32), delta: (f32, f32), mods: Mods, notched: bool, now: Instant) {
        self.input.point = point;
        if !self.is_laid() {
            self.refresh_now();
        }
        // One movement of the wheel is told to where it began, whatever comes
        // under the pointer meanwhile.
        let held = self.input.wheeled.filter(|w| {
            let recent = w.point == point && now.saturating_duration_since(w.at) < GESTURE;
            recent && self.engine.doc(|d| connected(d, w.node) && place_of(d, w.node) == w.place) && self.is_shown(w.node)
        });
        let target = held.map(|w| w.node).or_else(|| self.hit(point).map(|h| h.node));
        self.input.wheeled = target.map(|node| Wheeled { node, place: self.engine.doc(|d| place_of(d, node)), point, at: now });
        if target.is_some_and(|t| self.wheel_in_frame(t, delta, mods, notched, now)) {
            return;
        }
        let go = match target {
            Some(target) => {
                let mouse = self.mouse_fields(0, 0, mods);
                let delta = (delta.0.into(), delta.1.into(), 0.0);
                self.fire(target, "wheel", EventData::Wheel { mouse, delta, mode: 0 })
            }
            _ => true,
        };
        if go {
            if mods.ctrl {
                // Two fingers magnify the page, and never what is in it. What is around a
                // frame has asked it only because it might want them.
                self.leave_pinch(delta);
                return;
            }
            // Without a wait the browser has scrolled the page already.
            let inside = self.listens.blocking_wheel
                && target.is_some_and(|t| self.engine.doc(|d| connected(d, t)) && self.wheel_inside(t, delta, now));
            if inside {
                return;
            }
            self.leave_wheel(delta, notched);
        }
    }

    // ----- clicks and what they do -----

    /// Clicks an element, as pointer, keyboard or a label do.
    fn click(&mut self, target: NodeId, mods: Mods, detail: u32) {
        let action = self.engine.doc(|d| action_of(d, target));
        // Disabled controls get no clicks.
        let dead = self.engine.doc(|d| {
            std::iter::once(target).chain(around(d, target)).any(|n| forms::is_disabled(d, n))
        });
        if dead {
            return;
        }
        // A click makes a checkbox determinate, before the page hears of it.
        let mixed = match action {
            Some(Action::Check(n)) if self.is_mixed(n) => Some(n),
            _ => None,
        };
        let mixed = mixed.filter(|&n| self.engine.doc(|d| forms::input_type(d, n).as_deref() == Some("checkbox")));
        if let Some(n) = mixed {
            self.click_mixed(n, false);
        }
        let before = match action {
            Some(Action::Check(n)) => Some(self.toggle(n)),
            _ => None,
        };
        if !self.fire(target, "click", self.click_fields(0, detail, mods)) {
            for (node, on) in before.into_iter().flatten() {
                self.set_attr(node, "checked", on.then_some(""));
            }
            if let Some(n) = mixed {
                self.click_mixed(n, true);
            }
            return;
        }
        match action {
            Some(Action::Check(n)) => {
                let is_on = self.engine.doc(|d| d.attr(n, a::CHECKED).is_some());
                let was_on = before.iter().flatten().any(|&(b, on)| b == n && on);
                if is_on != was_on {
                    self.fire_plain(n, "input", true);
                    self.fire_plain(n, "change", true);
                    self.judge(&[n]);
                }
            }
            action if self.engine.doc(|d| connected(d, target)) => self.follow_click(action, target, mods, false, detail),
            _ => {}
        }
    }

    /// What a click brings that nobody has prevented.
    fn follow_click(&mut self, action: Option<Action>, target: NodeId, mods: Mods, new_tab: bool, detail: u32) {
        // Submitting comes before what a button does to a popover.
        let submits = matches!(action, Some(Action::Submit(by)) if self.engine.doc(|d| forms::form_of(d, by)).is_some());
        let button = self.engine.doc(|d| {
            let is_button = |n: &NodeId| d.is_html_element(*n) && matches!(d.tag(*n), Some(a::BUTTON | a::INPUT));
            std::iter::once(target).chain(around(d, target)).find(is_button)
        });
        if let Some(button) = button.filter(|_| !submits && self.bridge.is_some()) {
            if self.stir(|js| js.activate(button)) == Some(true) {
                return;
            }
        }
        if let Some(action) = action {
            self.act(action, target, mods, new_tab, detail);
        }
    }

    /// The default action of a click that a script made, on the link `clicked` if that
    /// is what it was then. (Its checkbox is toggled already.)
    pub(super) fn activate(&mut self, target: NodeId, clicked: Option<Box<Clicked>>) {
        if let Some(clicked) = clicked {
            return self.follow(&clicked, false);
        }
        match self.engine.doc(|d| action_of(d, target)) {
            // Script has made it a link only after the click.
            Some(Action::Check(_) | Action::Follow(_)) => {}
            action => self.follow_click(action, target, Mods::default(), false, 0),
        }
    }

    fn act(&mut self, action: Action, target: NodeId, mods: Mods, new_tab: bool, detail: u32) {
        match action {
            Action::Check(_) => {}
            // Where it can be edited, it is text.
            Action::Follow(link) if !mods.primary() && self.host_of(link).is_some() => {}
            Action::Follow(link) => {
                let clicked = self.clicked(link);
                self.follow(&clicked, new_tab || mods.primary());
            }
            Action::Submit(by) => {
                if let Some(form) = self.engine.doc(|d| forms::form_of(d, by)) {
                    self.request_submit(form, Some(by));
                }
            }
            Action::Reset(by) => {
                if let Some(form) = self.engine.doc(|d| forms::form_of(d, by)) {
                    if self.bridge.is_some() {
                        self.point_at(form);
                        self.call("reset()");
                    } else {
                        self.reset_form(form);
                    }
                }
            }
            Action::Files(control) => self.ask_files(control),
            Action::Label(label) => {
                let Some(control) = self.engine.doc(|d| forms::label_target(d, label)) else { return };
                let inside = self.engine.doc(|d| target == control || around(d, target).any(|n| n == control));
                if !inside && !self.engine.doc(|d| forms::is_disabled(d, control)) {
                    self.input.by_key = false;
                    // A click of script or of a key leaves this as it is.
                    self.view.borrow_mut().shows_focus &= detail == 0;
                    self.set_focus(Some(control));
                    if detail > 0 {
                        self.led_to(Some(control));
                    }
                    self.click(control, mods, detail);
                }
            }
            Action::Toggle(details) => {
                let open = self.engine.doc(|d| d.attr_by_name(details, "open").is_some());
                self.open_details(details, !open);
            }
        }
    }

    /// Opens or closes a `<details>`. Of those with the same name only one is
    /// open.
    pub(super) fn open_details(&mut self, details: NodeId, on: bool) {
        let others = self.engine.doc(|d| {
            let name = d.attr_by_name(details, "name").filter(|n| on && !n.is_empty());
            let same = |n: &NodeId| *n != details && d.tag(*n) == Some(a::DETAILS) && d.attr_by_name(*n, "name") == name;
            let root = |n: NodeId| std::iter::successors(Some(n), |n| d.parent(*n)).last().unwrap_or(n);
            let all = name.map(|_| d.descendants(root(details)).filter(same).filter(|n| d.attr_by_name(*n, "open").is_some()));
            all.into_iter().flatten().collect::<Vec<_>>()
        });
        for (node, on) in others.into_iter().map(|n| (n, false)).chain([(details, on)]) {
            self.set_attr(node, "open", on.then_some(""));
            let name = |open: bool| if open { "open" } else { "closed" }.to_owned();
            self.fire(node, "toggle", EventData::Toggle { old_state: name(!on), new_state: name(on) });
        }
    }

    /// Checks or unchecks a control. Returns how it was before, with the other
    /// buttons of a group.
    fn toggle(&mut self, node: NodeId) -> Vec<(NodeId, bool)> {
        let radio = self.engine.doc(|d| forms::input_type(d, node).as_deref() == Some("radio"));
        if radio && self.bridge.is_some() {
            self.point_at(node);
            self.call("beforeRadio()");
        }
        let group = if radio { self.engine.doc(|d| forms::radio_group(d, node)) } else { vec![node] };
        let before: Vec<(NodeId, bool)> =
            self.engine.doc(|d| group.iter().map(|&n| (n, d.attr(n, a::CHECKED).is_some())).collect());
        for &(n, on) in &before {
            self.remember(n);
            let on = if radio { n == node } else { !on };
            self.set_attr(n, "checked", on.then_some(""));
        }
        before
    }

    /// What a link says now.
    fn clicked(&self, link: NodeId) -> Clicked {
        let encoding = self.services.borrow().encoding;
        self.engine.doc(|d| Clicked::read(d, link, &self.page_url, &self.base, encoding))
    }

    /// What the `blob:` URL of a link stands for, or stood for when it was clicked. What
    /// the engine holds for that is given back here, whatever becomes of the click.
    fn made(&mut self, clicked: &Clicked) -> Option<BlobData> {
        let url = clicked.blob()?;
        let Engine::Live(l) = &mut self.engine else { return None };
        let held = clicked.held.as_ref().and_then(|(key, _)| l.js().blob(key));
        held.or_else(|| l.js().blob(url.as_str()))
    }

    fn follow(&mut self, clicked: &Clicked, new_tab: bool) {
        let link = clicked.link;
        if self.save_paper(clicked) {
            return;
        }
        let made = self.made(clicked);
        let referrer = clicked.referrer();
        if clicked.blob().is_some() && clicked.download.is_some() && !new_tab {
            return self.save_made(clicked, made);
        }
        if self.save_link(clicked, new_tab) {
            return;
        }
        if let Some(code) = clicked.whole.as_ref().filter(|u| u.scheme() == "javascript") {
            // There is nothing to save, and it is not to be run instead.
            if new_tab || clicked.download.is_some() {
                return;
            }
            return self.run_code(code, &clicked.target);
        }
        if let Some(url) = clicked.blob().filter(|u| !new_tab && self.is_in_made(u) && self.goal(&clicked.target) == Goal::Here) {
            return self.go_to_fragment(url.clone(), Some(link));
        }
        if let (Some(url), Some(made)) = (clicked.blob(), made) {
            // As with `location`: a tab or a frame shows what its own document has made, and
            // so does a new tab. No other window does.
            let goal = if new_tab { Goal::NewTab } else { self.goal(&clicked.target) };
            if goal == Goal::NewTab {
                self.go_to_made(url.clone(), Some(made), true, false, referrer);
            } else if goal == Goal::Here && self.may_leave_for(url, link) {
                match self.is_framed() {
                    true => self.lead_to_made(url.clone(), made, referrer),
                    false => self.go_to_made(url.clone(), Some(made), false, false, referrer),
                }
            }
            return;
        }
        let handled = clicked.whole.as_ref().and_then(|u| self.services.borrow().web.handled(u));
        let Some(url) = handled.or_else(|| clicked.url.clone()) else { return self.lead_outside(clicked.whole.as_ref()) };
        let bare = |u: &Url| {
            let mut u = u.clone();
            u.set_fragment(None);
            u
        };
        let goal = if new_tab { Goal::NewTab } else { self.goal(&clicked.target) };
        if let Goal::Window(id) = goal {
            let to = self.navigation(url, None, referrer, false);
            self.lead(id, to);
        } else if goal == Goal::NewTab {
            self.navigate(url, None, true, false, referrer, false);
        } else if url.fragment().is_some() && bare(&url) == bare(&self.url) {
            self.go_to_fragment(url, Some(link));
        } else if self.may_leave_for(&url, link) {
            self.navigate(url, None, false, false, referrer, false);
        }
    }

    /// Saves what a link with `download` leads to, instead of going there. Of
    /// another origin its answer decides, as for any link.
    fn save_link(&mut self, clicked: &Clicked, new_tab: bool) -> bool {
        let Some(name) = clicked.download.clone().filter(|_| !new_tab) else { return false };
        let Some(url) = clicked.whole.clone() else { return false };
        let save = match url.scheme() {
            "http" | "https" | "data" if url.scheme() == "data" || url.origin() == self.page_url.origin() => {
                Save::Fetch(Navigation { download: Some(name), ..self.navigation(url, None, None, false) })
            }
            _ => return false,
        };
        if !self.sandboxed("allow-downloads") {
            self.updates.push(Update::Save(save));
        }
        true
    }

    /// The same for what script has made, if there is such a thing.
    fn save_made(&mut self, clicked: &Clicked, made: Option<BlobData>) {
        let (Some(data), Some(name)) = (made, &clicked.download) else { return };
        if self.sandboxed("allow-downloads") {
            return;
        }
        let touched = self.services.borrow().just_touched();
        let answer = Answer::of(name, &data.mime, data.bytes, touched).made_in(&self.security);
        self.updates.push(Update::Save(Save::Take(Offer::from(answer))));
    }

    // ----- forms -----

    /// Submits a form after asking its scripts.
    fn request_submit(&mut self, form: NodeId, by: Option<NodeId>) {
        if self.bridge.is_some() {
            self.point_at(form);
            if let Some(by) = by {
                self.point_at(by);
            }
            // Comes back as a message unless the page prevents it.
            self.call("submit()");
            // Valid or not: the user has seen to them.
            let all = self.engine.doc(|d| if d.is_element(form) { forms::controls(d, form) } else { Vec::new() });
            self.judge(&all);
        } else {
            self.submit(form, by);
        }
    }

    /// `indeterminate` of a checkbox, which is no attribute.
    pub(super) fn set_mixed(&mut self, node: NodeId, on: bool) {
        let change = {
            let states = &mut self.view.borrow_mut().states;
            states.set(node, states.get(node).with(ElementState::INDETERMINATE, on))
        };
        self.restated(change.into_iter().collect());
    }

    fn is_mixed(&self, node: NodeId) -> bool {
        self.view.borrow().states.get(node).contains(ElementState::INDETERMINATE)
    }

    /// The same, when a click of the user changes it: script hears of it.
    fn click_mixed(&mut self, node: NodeId, on: bool) {
        self.set_mixed(node, on);
        self.point_at(node);
        self.call(&format!("mixed({on})"));
    }

    /// The user has changed these controls or tried to submit them: from now
    /// on they show whether they are valid.
    fn judge(&mut self, controls: &[NodeId]) {
        let mut changes = Vec::new();
        // Asks the page's engine, which can ask for states in turn.
        let valid = match &mut self.engine {
            Engine::Live(l) if self.bridge.is_some() => l.are_valid(controls),
            _ => return,
        };
        for (&n, valid) in controls.iter().zip(valid) {
            if valid.is_some() {
                self.input.judged.insert(n);
            }
            changes.extend(self.view.borrow_mut().states.set_user_validity(n, valid));
        }
        self.restated(changes);
    }

    /// The user is changing a control. The page can have told others of its form
    /// what they have to be now.
    fn judge_again(&mut self, control: NodeId) {
        let shows = |s: &Self, n: NodeId| {
            let state = s.view.borrow().states.get(n);
            state.contains(ElementState::USER_VALID) || state.contains(ElementState::USER_INVALID)
        };
        let mut all = vec![control];
        if self.input.judged.len() <= MOST_JUDGED {
            let form = self.engine.doc(|d| forms::form_of(d, control).map(|f| forms::controls(d, f)));
            all.extend(form.into_iter().flatten().filter(|n| *n != control));
        }
        all.retain(|n| shows(self, *n));
        self.judge(&all);
    }

    /// These do not show it any more.
    fn acquit(&mut self, controls: &[NodeId]) {
        let changes = {
            let v = &mut *self.view.borrow_mut();
            let judged = &mut self.input.judged;
            controls.iter().filter(|n| judged.remove(n)).filter_map(|n| v.states.set_user_validity(*n, None)).collect()
        };
        self.restated(changes);
    }

    /// It is not known which elements are gone.
    pub(super) fn acquit_all(&mut self) {
        let all: Vec<NodeId> = self.input.judged.iter().copied().collect();
        self.acquit(&all);
    }

    /// Do not hold a document or services borrow across a page callback.
    fn post_entries(&mut self, form: NodeId, by: Option<NodeId>, encoding: &str) -> Option<Vec<forms::Entry>> {
        self.input.building_form_data.push(form);
        self.view.borrow_mut().post_files.push(None);
        self.point_at(form);
        if let Some(by) = by {
            self.point_at(by);
        }
        let result = self.call(&format!("postEntries({})", super::js_string(encoding)));
        self.input.building_form_data.pop();
        let files = self.view.borrow_mut().post_files.pop()??;
        let lean_js::JsValue::String(pairs) = result? else { return None };
        forms::edited_entries(&pairs, &files)
    }

    pub(super) fn submit(&mut self, form: NodeId, by: Option<NodeId>) {
        // A formdata listener can submit another form, but not recursively construct this one.
        if self.sandboxed("allow-forms") || self.input.building_form_data.contains(&form) || self.input.building_form_data.len() >= 16 {
            return;
        }
        // A submit handler can move the button or change its type before
        // the queued submission is processed. Ignore stale overrides too.
        let by = by.filter(|&n| self.engine.doc(|d| forms::is_submit(d, n) && forms::form_of(d, n) == Some(form)));
        let code = self.engine.doc(|d| connected(d, form).then(|| forms::code(d, form, by, &self.base)).flatten());
        if let Some((code, name)) = code {
            if self.security.allows_form_action(&code) {
                self.run_code(&code, &name);
            }
            return;
        }
        let edited = if self.bridge.is_some() && self.heard(&["formdata"]) && self.engine.doc(|d| connected(d, form) && forms::posts(d, form, by)) {
            let encoding = self.engine.doc(|d| forms::form_encoding(d, form, self.services.borrow().encoding));
            let Some(entries) = self.post_entries(form, by, encoding.name()) else { return };
            Some((entries, encoding))
        } else {
            None
        };
        let to = self.engine.doc(|d| {
            if !connected(d, form) {
                return None;
            }
            let services = self.services.borrow();
            forms::submission_with_entries(d, form, by, &self.url, &self.base, services.encoding, &services.files, edited)
        });
        if let Some(Submission { url, body: post, window: name }) = to {
            if self.security.allows_form_action(&url) {
                self.login_sent(form, by);
                let new_tab = match self.goal(&name) {
                    Goal::Window(id) => {
                        let to = self.navigation(url, post, None, true);
                        self.address_sent(form);
                        return self.lead(id, to);
                    }
                    goal => goal == Goal::NewTab,
                };
                if new_tab || self.may_leave_for(&url, by.unwrap_or(form)) {
                    if !new_tab || !self.security.policies().iter().any(|p| p.sandboxes("allow-popups")) {
                        self.address_sent(form);
                    }
                    self.navigate(url, post, new_tab, false, None, true);
                }
            }
        }
    }

    /// Asks the user for files. A script may do that only when the user has just
    /// done something.
    fn ask_files(&mut self, control: NodeId) {
        if self.services.borrow().just_touched().is_none() {
            return;
        }
        let ask = ASKS.fetch_add(1, Ordering::Relaxed);
        let (multiple, folder) = self.engine.doc(|d| {
            let has = |name| d.attr_by_name(control, name).is_some();
            (has("multiple"), has("webkitdirectory"))
        });
        self.input.choosing = Some((ask, control));
        self.updates.push(Update::Files { ask, multiple: multiple || folder, folder });
    }

    /// Notes what the user has chosen, if this document has asked for it.
    pub(super) fn take_files(&mut self, ask: u64, mut files: Vec<PickedFile>) {
        if ask & FOR_HANDLE != 0 {
            return self.take_handled(ask, files.pop());
        }
        if let Some((_, frame)) = self.input.files_frame.take_if(|f| f.0 == ask) {
            self.order(frame, Order::Command(Command::Handed { ask, files }));
            return;
        }
        let Some((_, control)) = self.input.choosing.take_if(|c| c.0 == ask) else { return };
        let (is_file, multiple) = self.engine.doc(|d| {
            let is_file = connected(d, control) && forms::input_type(d, control).as_deref() == Some("file");
            let many = |name| d.attr_by_name(control, name).is_some();
            (is_file, is_file && (many("multiple") || many("webkitdirectory")))
        });
        // Nothing chosen leaves things as they are.
        if !is_file || files.is_empty() {
            return;
        }
        if !multiple {
            files.truncate(1);
        }
        self.tidy_files();
        // Layout sees only a label. The files themselves stay with the host.
        self.set_value(control, PickedFile::label(&files).as_deref());
        {
            let services = &mut *self.services.borrow_mut();
            let lent = &mut services.frames.desk.borrow_mut().lent;
            services.files.choose(lent, self.security.origin(), control, files);
        }
        self.fire_plain(control, "input", true);
        self.fire_plain(control, "change", true);
        self.judge(&[control]);
    }

    /// The file that script wants to read by its handle.
    fn take_handled(&mut self, ask: u64, file: Option<PickedFile>) {
        let Ok(number) = u32::try_from(ask & !FOR_HANDLE) else { return };
        let told = file.filter(|f| f.stamp.is_some()).and_then(|file| {
            let services = &mut *self.services.borrow_mut();
            let lent = &mut services.frames.desk.borrow_mut().lent;
            services.files.offer_once(lent, self.security.origin(), &file)
        });
        let answer = told.map_or("-NotFoundError".to_owned(), |f| format!("+{} {} {}\n{}", f.id, f.size, f.modified, f.mime));
        self.stir(|js| js.permission_answered(number, Some(&answer)));
    }

    /// Notes the state of a control before it is changed for the first time.
    pub(super) fn remember(&mut self, node: NodeId) {
        if !self.defaults.iter().any(|d| d.0 == node) {
            let state = self.engine.doc(|d| {
                let area = forms::text_kind(d, node) == Some(TextKind::Area);
                let value = if area { Some(d.textarea_value(node)) } else { d.current_value(node).map(str::to_owned) };
                (value, d.attr(node, a::CHECKED).is_some(), d.attr(node, a::SELECTED).is_some())
            });
            self.defaults.push((node, state));
            if self.paper_touched() {
                self.reveal_field(node);
                self.update_listens();
            }
        }
    }

    pub(super) fn reset_form(&mut self, form: NodeId) {
        let mut nodes = self.engine.doc(|d| forms::controls(d, form));
        self.reset_drafts(&nodes);
        self.services.borrow_mut().files.reset(&nodes);
        self.acquit(&nodes);
        nodes.extend(nodes.clone().into_iter().flat_map(|n| self.engine.doc(|d| forms::options(d, n))));
        // Whoever has put something in: the markup counts again.
        for &node in &nodes {
            self.set_value(node, None);
        }
        for (node, (_, checked, selected)) in self.defaults.clone() {
            if !nodes.contains(&node) {
                continue;
            }
            // The record also marks edits for session restore. For radios the bridge
            // has already reset the group, including changes made before the first click.
            if self.bridge.is_none()
                || !self
                    .engine
                    .doc(|d| forms::input_type(d, node).as_deref() == Some("radio"))
            {
                self.set_attr(node, "checked", checked.then_some(""));
            }
            self.set_attr(node, "selected", selected.then_some(""));
        }
        self.sync_edit();
    }

    // ----- lists -----

    fn open_popup(&mut self, select: NodeId) {
        let Some((rect, fixed)) = self.rect_of(select) else { return };
        let (options, selected) = self.engine.doc(|d| {
            if d.tag(select) == Some(a::INPUT) {
                return (entries::suggestions(d, select).into_iter().map(|s| (s.0, true)).collect(), None);
            }
            let all = forms::options(d, select);
            let chosen = forms::chosen(d, select);
            let selected = all.iter().position(|o| Some(*o) == chosen);
            let list = all.iter().map(|&o| (forms::option_label(d, o), !forms::is_disabled(d, o))).collect();
            (list, selected)
        });
        self.input.picker = None;
        self.input.popup = Some(select);
        self.updates.push(Update::Popup(Some(Popup { rect, fixed, options, selected })));
    }

    pub(super) fn choose(&mut self, option: Option<usize>) {
        if self.choose_in_frame(option) {
            return;
        }
        let Some(select) = self.input.popup.take() else { return };
        self.updates.push(Update::Popup(None));
        if let Some(choices) = self.input.picker.take() {
            if let Some(i) = option {
                self.pick(select, choices, i);
            }
            return;
        }
        match option {
            Some(i) if self.engine.doc(|d| d.tag(select) == Some(a::INPUT)) => self.take_suggestion(select, i),
            Some(i) => self.choose_option(select, i),
            None => {}
        }
    }

    fn option_row(&self, select: NodeId, index: usize) -> Option<Rect> {
        let v = self.view.borrow();
        let layout = v.layout.as_ref()?;
        let row = layout.list_row(select, index, &mut v.index.borrow_mut());
        row
    }

    fn reveal_option(&mut self, select: NodeId, index: usize) {
        let Some(row) = self.option_row(select, index) else { return };
        let Some(area) = self.scroll_box_of(select) else { return };
        let Some((rect, _)) = self.rect_of(select) else { return };
        let top = (rect.height - area.rect.height) * 0.5;
        let delta = (row.y - top).min(0.0) + (row.bottom() - top - area.rect.height).max(0.0);
        if delta != 0.0 {
            self.scroll_inside(select, Point::new(area.offset.x, area.offset.y + delta));
        }
    }

    fn choose_option(&mut self, select: NodeId, index: usize) {
        if !self.engine.doc(|d| connected(d, select)) {
            return;
        }
        let all = self.engine.doc(|d| forms::options(d, select));
        let Some(&option) = all.get(index) else {
            return;
        };
        let multiple = self.engine.doc(|d| d.attr(select, a::MULTIPLE).is_some());
        if self.engine.doc(|d| {
            forms::is_disabled(d, select)
                || forms::is_disabled(d, option)
                || !multiple && forms::chosen(d, select) == Some(option)
        }) {
            return;
        }
        self.input.option_focus = multiple.then_some((option, index));
        for &o in all.iter().filter(|&&o| !multiple || o == option) {
            self.remember(o);
            let on =
                o == option && (!multiple || self.engine.doc(|d| d.attr(o, a::SELECTED).is_none()));
            self.set_attr(o, "selected", on.then_some(""));
        }
        self.reveal_option(select, index);
        self.fire_plain(select, "input", true);
        self.fire_plain(select, "change", true);
        self.judge(&[select]);
    }

    // ----- focus -----

    /// Focuses the element the page asks for with `autofocus`.
    pub(super) fn autofocus(&mut self) {
        if self.input.focus.is_some() {
            return;
        }
        // One in a dialog that is closed is not on the page, and would only take the keys away.
        let v = self.view.borrow();
        let is_there = |n| v.layout.as_ref().is_none_or(|l| l.node_rect(n).is_some());
        let wanted = self.engine.doc(|d| {
            let mut all = below(d, d.root()).filter(|&n| d.is_element(n));
            all.find(|&n| d.attr_by_name(n, "autofocus").is_some() && forms::is_focusable(d, n) && is_there(n))
        });
        drop(v);
        if wanted.is_some() {
            self.set_focus(wanted);
        }
    }

    /// Moves the focus as the user wants it.
    pub(super) fn set_focus(&mut self, to: Option<NodeId>) {
        if to == self.input.focus {
            return;
        }
        if let (Some(range), Some(e)) = (&self.input.composing, &self.input.edit) {
            let text = e.text.text().get(range.clone()).unwrap_or_default().to_owned();
            self.end_composition(text);
        }
        self.end_host_composition();
        self.report_change();
        if self.bridge.is_none() {
            return self.focus_moved(to);
        }
        // The host of the scripts is told where it went.
        let outer = std::mem::replace(&mut self.input.wanted, to);
        self.stir(|js| js.focus(to));
        self.input.wanted = outer;
    }

    /// The user has clicked at this element, or come to it with Tab. If the focus is elsewhere
    /// by now, script has moved it on.
    fn led_to(&mut self, to: Option<NodeId>) {
        self.input.led |= to.is_some() && to == self.input.focus;
    }

    /// A frame was pressed.
    pub(super) fn focus_frame(&mut self, node: NodeId) {
        self.input.by_key = false;
        self.view.borrow_mut().shows_focus = false;
        self.set_focus(Some(node));
    }

    /// The focus has moved.
    pub(super) fn focus_moved(&mut self, to: Option<NodeId>) {
        let to = to.filter(|&n| self.engine.doc(|d| connected(d, n)));
        let old = std::mem::replace(&mut self.input.focus, to);
        // Who it was is said afterwards, see `led_to`.
        self.input.led = false;
        if old != to {
            self.input.option_focus = None;
            self.input.composing = None;
            self.input.hosted.leave();
            self.input.logins.left_field();
            self.focus_left(old);
            self.rewind_field();
            self.move_in_form(old, to);
            (self.input.follows_caret, self.input.awaited) = (false, None);
        }
        let kind = to.and_then(|n| self.engine.doc(|d| forms::text_kind(d, n)));
        self.input.ring = to.is_some() && self.input.by_key;
        self.show_focus();
        // One for a password has none.
        if let Some(e) = self.input.edit.take() {
            self.input.left.keep(e.node, e.history);
        }
        self.input.edit = to.zip(kind).map(|(node, kind)| {
            let value = self.engine.doc(|d| forms::value(d, node));
            let mut text = if kind == TextKind::Area { TextEdit::multiline() } else { TextEdit::default() };
            text.sync(&value);
            text.place(value.len(), false);
            if self.input.by_key && kind != TextKind::Area {
                text.select_all();
            }
            Edit { node, kind, text, reported: value, history: self.input.left.take(node) }
        });
        // A press puts the caret elsewhere before that is done.
        self.input.seeks_caret = !self.input.by_key || kind == Some(TextKind::Area);
        if self.input.popup.is_some() && self.input.popup != to {
            self.input.popup = None;
            self.input.picker = None;
            self.updates.push(Update::Popup(None));
        }
        self.update_listens();
    }

    /// Tells the styles where the focus is, and whether it is to be seen.
    fn show_focus(&mut self) {
        let to = self.input.focus;
        let told = {
            let v = &mut *self.view.borrow_mut();
            self.engine.doc(|d| v.focus(d, to));
            std::mem::take(&mut v.states_told)
        };
        self.pending.changes.extend(told);
    }

    /// Moves the focus to the next element in the order of the Tab key.
    pub(super) fn focus_next(&mut self, back: bool) {
        let usable = self.usable();
        let invoked = match &self.engine {
            Engine::Live(l) => l.js().popover_invokers(),
            _ => Vec::new(),
        };
        let order: Vec<NodeId> = {
            let v = self.view.borrow();
            let Some(styles) = &v.styles else { return };
            self.engine.doc(|d| {
                let frame = |n| d.tag(n) != Some(a::IFRAME) || self.frame(n).is_some();
                tab_order(d, Rules {
                    reachable: &|n| displayed(d, styles, n) && !is_blocked(d, usable.as_deref(), n) && frame(n),
                    boxed: &|n| has_box(styles, n),
                    from: self.input.focus,
                    back,
                    invoked: &invoked,
                })
            })
        };
        let at = self.input.focus.and_then(|f| order.iter().position(|&n| n == f));
        // From the last one in a frame, the way leads out of it.
        let last = match at {
            None => order.is_empty(),
            Some(i) => i == if back { 0 } else { order.len() - 1 },
        };
        if last && self.is_framed() {
            self.exit = Some((std::mem::take(&mut self.turn), back));
            return self.set_focus(None);
        }
        if order.is_empty() {
            return;
        }
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => order.len() - 1,
            (Some(i), false) => (i + 1) % order.len(),
            (Some(i), true) => (i + order.len() - 1) % order.len(),
        };
        self.input.by_key = true;
        self.set_focus(Some(order[next]));
        self.input.by_key = false;
        self.led_to(Some(order[next]));
        self.show = self.input.focus;
        self.tab_into_frame(back);
    }

    // ----- the keyboard -----

    fn key_target(&self) -> Option<NodeId> {
        self.input.focus.or_else(|| {
            self.engine.doc(|d| {
                let html = d.document_element()?;
                Some(d.children(html).find(|&c| d.tag(c) == Some(a::BODY)).unwrap_or(html))
            })
        })
    }

    pub(super) fn key(&mut self, key: Key, mods: Mods, down: bool, paste: Option<String>) {
        if self.key_in_frame(&key, mods, down, &paste) {
            return;
        }
        let mods = key.mods_with(mods, down);
        let Some(target) = self.key_target() else {
            if down {
                self.updates.push(Update::KeyDefault(key, mods));
            }
            return;
        };
        if down && !key.is_modifier() && !mods.ctrl && !mods.alt && !mods.meta && !self.view.borrow().shows_focus {
            // Whoever uses the keyboard wants to see where he is.
            self.view.borrow_mut().shows_focus = true;
            self.show_focus();
        }
        if down && !key.is_modifier() {
            self.await_caret();
        }
        let (name, code, number) = key.names();
        let fields = |key_code: u32, char_code: u32| {
            let (key, code) = (name.clone(), code.clone());
            EventData::Key(KeyFields { key, code, key_code, char_code, modifiers: mods.into(), ..KeyFields::default() })
        };
        if !down {
            self.fire(target, "keyup", fields(number, 0));
            // Space presses a button when it is released.
            if key == Key::Text(" ".into()) && self.input.focus == Some(target) && self.presses(target, true) {
                self.click(target, mods, 0);
            }
            return;
        }
        if !self.fire(target, "keydown", fields(number, 0)) {
            return;
        }
        let command = mods.primary() || (mods.ctrl && !mods.alt);
        let typed = match &key {
            Key::Text(t) if !command => t.chars().next().map(u32::from),
            Key::Enter => Some(13),
            _ => None,
        };
        if let (Some(c), true) = (typed, self.heard(&["keypress"])) {
            let Some(target) = self.key_target() else { return };
            if !self.fire(target, "keypress", fields(c, c)) {
                return;
            }
        }
        self.key_typed(&key);
        if self.key_default(&key, mods, paste) {
            return;
        }
        let clicked = match self.input.focus {
            None => self.engine.doc(|d| self.input.pressed_in.iter().copied().find(|&n| connected(d, n))),
            Some(_) => None,
        };
        if !self.key_inside(clicked.unwrap_or(target), &key, mods, Instant::now()) {
            self.updates.push(Update::KeyDefault(key, mods));
        }
    }

    /// Whether Space or Enter clicks the element.
    fn presses(&self, node: NodeId, space: bool) -> bool {
        self.engine.doc(|d| match d.tag(node) {
            Some(a::BUTTON) => true,
            Some(a::INPUT) => {
                forms::text_kind(d, node).is_none() && (space || !forms::is_checkable(d, node))
            }
            Some(a::A | a::AREA) => !space,
            _ => d.tag_name(node) == Some("summary"),
        })
    }

    fn is_shown(&self, node: NodeId) -> bool {
        self.view.borrow().styles.as_ref().is_some_and(|s| has_box(s, node))
    }

    /// The key of `accesskey` leads to an element and does what it is there for.
    fn use_access_key(&mut self, node: NodeId, mods: Mods) {
        let usable = self.usable();
        let blocked = self.engine.doc(|d| is_blocked(d, usable.as_deref(), node));
        if blocked || self.view.borrow().layout.as_ref().is_none_or(|l| l.node_rect(node).is_none()) {
            return;
        }
        if self.engine.doc(|d| forms::is_focusable(d, node)) {
            self.set_focus(Some(node));
        }
        if self.engine.doc(|d| connected(d, node) && forms::text_kind(d, node).is_none()) {
            // The keys that lead here say nothing about how to follow a link.
            self.click(node, Mods { shift: mods.shift, ..Mods::default() }, 0);
        }
    }

    /// What the browser does with a key. Returns whether it did anything.
    fn key_default(&mut self, key: &Key, mods: Mods, paste: Option<String>) -> bool {
        if let Some(node) = self.input.focus {
            if (*key == Key::Down && mods.alt
                || matches!(key, Key::Text(s) if s == " ") && self.input.edit.is_none())
                && self.open_picker(node, None)
            {
                return true;
            }
        }
        if *key == Key::Escape && self.input.popup.is_none() {
            if self.stir(|js| js.close_request()) == Some(true) {
                return true;
            }
            if self.modal_or_popover() {
                return false;
            }
        }
        if *key == Key::Tab && !mods.ctrl && !mods.alt && !mods.meta {
            self.focus_next(mods.shift);
            return true;
        }
        if let (Key::Text(t), true) = (key, mods.ctrl && mods.alt && !mods.meta) {
            if let Some(node) = self.engine.doc(|d| named_by_key(d, t)) {
                self.use_access_key(node, mods);
                return true;
            }
        }
        if mods.primary() && !mods.alt && matches!(key, Key::Text(t) if t.eq_ignore_ascii_case("v"))
        {
            if let Some(target) = self.key_target() {
                let html = self
                    .input
                    .hosted
                    .take_html()
                    .filter(|h| !mods.shift && !h.is_empty());
                self.paste_at(target, paste.unwrap_or_default(), html);
            }
            return true;
        }
        if self.host_now().is_some() {
            return self.host_key(key, mods);
        }
        if self.input.edit.is_none() && mods.primary() && matches!(key, Key::Text(t) if t.eq_ignore_ascii_case("c")) {
            if self.selected_text().is_some() {
                let node = self.key_target();
                if node.is_none_or(|n| self.clipboard_event(n, "copy")) {
                    // Script may have selected something else for it.
                    if self.is_dirty() {
                        self.refresh();
                    }
                    if let Some(text) = self.selected_text() {
                        let html = self.marked_html();
                        self.put_in_clipboard(text, html);
                    }
                }
                return true;
            }
            if self.copy_from_paper() {
                return true;
            }
        }
        if self.input.edit.is_none() && mods.primary() && matches!(key, Key::Text(t) if t.eq_ignore_ascii_case("a")) && self.choose_paper() {
            return true;
        }
        let Some(focus) = self.input.focus else { return false };
        if self.number_key(focus, key, mods) || self.slider_key(focus, key, mods) {
            return true;
        }
        if self.input.edit.is_some() {
            return self.edit_key(key, mods);
        }
        let step = match key {
            Key::Up | Key::Left => -1,
            Key::Down | Key::Right => 1,
            Key::Enter if self.presses(focus, false) => {
                self.click(focus, mods, 0);
                return true;
            }
            Key::Enter => {
                // From a checkbox, for example.
                let form = self.engine.doc(|d| forms::input_type(d, focus).and_then(|_| forms::form_of(d, focus)));
                if let Some(form) = form {
                    self.submit_implicitly(form);
                }
                return form.is_some();
            }
            Key::Text(t) if t == " " => {
                if self.engine.doc(|d| d.tag(focus) == Some(a::SELECT)) {
                    if self.engine.doc(|d| d.attr(focus, a::MULTIPLE).is_some()) {
                        let index = self.engine.doc(|d| {
                            let all = forms::options(d, focus);
                            let active = self
                                .input
                                .option_focus
                                .map(|v| v.0)
                                .or_else(|| forms::chosen(d, focus));
                            all.iter()
                                .position(|&o| Some(o) == active)
                                .or_else(|| all.iter().position(|&o| !forms::is_disabled(d, o)))
                        });
                        if let Some(i) = index {
                            self.choose_option(focus, i);
                        }
                    } else {
                        self.open_popup(focus);
                    }
                    return true;
                }
                return self.presses(focus, true);
            }
            Key::Escape if self.input.popup.is_some() => {
                self.choose(None);
                return true;
            }
            _ => return false,
        };
        if self.engine.doc(|d| d.tag(focus) == Some(a::SELECT)) {
            let (all, at, multiple) = self.engine.doc(|d| {
                let all = forms::options(d, focus);
                let multiple = d.attr(focus, a::MULTIPLE).is_some();
                let active = self.input.option_focus.filter(|_| multiple).map(|v| v.0);
                let at = all.iter().position(|&o| Some(o) == active)
                    .or_else(|| forms::chosen(d, focus).and_then(|c| all.iter().position(|&o| o == c)));
                let usable: Vec<_> = all.into_iter().map(|o| (o, !forms::is_disabled(d, o))).collect();
                (usable, at, multiple)
            });
            let mut i = at.map_or(0, |i| i as isize + step);
            while let Some(&(option, usable)) = usize::try_from(i).ok().and_then(|i| all.get(i)) {
                if usable {
                    if multiple {
                        self.input.option_focus = Some((option, i as usize));
                        self.reveal_option(focus, i as usize);
                    } else {
                        self.choose_option(focus, i as usize);
                    }
                    break;
                }
                i += step;
            }
            return true;
        }
        if self.engine.doc(|d| forms::input_type(d, focus).as_deref() == Some("radio")) {
            let group = self.engine.doc(|d| {
                let mut g = forms::radio_group(d, focus);
                g.retain(|&n| !forms::is_disabled(d, n));
                g
            });
            if let Some(at) = group.iter().position(|&n| n == focus) {
                let next = group[(at as isize + step).rem_euclid(group.len() as isize) as usize];
                self.input.by_key = true;
                self.set_focus(Some(next));
                self.input.by_key = false;
                self.click(next, mods, 0);
            }
            return true;
        }
        false
    }

    /// Enter in a field submits its form: through the submit button if there
    /// is one, else only if no other field waits for input.
    fn submit_implicitly(&mut self, form: NodeId) {
        let (button, disabled, fields) = self.engine.doc(|d| {
            let all = forms::controls(d, form);
            let button = all.iter().find(|&&n| forms::is_submit(d, n)).copied();
            let fields = all.iter().filter(|&&n| forms::text_kind(d, n).is_some_and(|k| k != TextKind::Area)).count();
            (button, button.is_some_and(|b| forms::is_disabled(d, b)), fields)
        });
        match button {
            Some(_) if disabled => {}
            Some(b) => self.click(b, Mods::default(), 0),
            None if fields <= 1 => self.request_submit(form, None),
            None => {}
        }
    }

    // ----- editing text -----

    /// Fires `change` for the edited field if its value is new.
    fn report_change(&mut self) {
        self.settle_entry();
        let Some(e) = &mut self.input.edit else { return };
        let (node, value) = (e.node, e.text.text().to_owned());
        if e.reported != value {
            e.reported = value;
            self.fire_plain(node, "change", true);
            self.judge(&[node]);
        }
    }

    /// A script has changed something. Of a field that is one for a password now, nothing that was
    /// typed before is kept, whether it has the focus or not.
    pub(super) fn look_for_passwords(&mut self, m: &Mutations) {
        let kinds = |r: &MutationRecord| matches!(r, MutationRecord::Attribute { name, .. } if *name == a::TYPE);
        if !m.overflowed && !m.records.iter().any(kinds) {
            return;
        }
        let kind = |n: NodeId| self.engine.doc(|d| if d.is_alive(n) { forms::text_kind(d, n) } else { None });
        self.input.left.forget(|n| kind(n) == Some(TextKind::Password));
        if let Some(e) = &mut self.input.edit {
            e.kind = kind(e.node).unwrap_or(e.kind);
            if e.kind == TextKind::Password {
                e.history = History::default();
            }
        }
    }

    /// Takes the value from the document, where script may have changed it.
    pub(super) fn sync_edit(&mut self) {
        if let Some(e) = &mut self.input.edit {
            let value = self.engine.doc(|d| forms::value(d, e.node));
            e.text.sync(&value);
        }
    }

    /// The edited field with its text and what is selected of that, if anything is.
    pub(super) fn edited_part(&self) -> Option<(NodeId, &str, std::ops::Range<usize>)> {
        let e = self.input.edit.as_ref()?;
        let part = e.text.selection();
        (!part.is_empty()).then(|| (e.node, e.text.text(), part))
    }

    pub(super) fn write_area(&mut self, node: NodeId, value: &str) {
        self.set_value(node, Some(value));
    }

    /// Moves the caret or the selection and tells script.
    fn edit_caret(&mut self, f: impl FnOnce(&mut TextEdit)) {
        self.sync_edit();
        let Some(e) = &mut self.input.edit else { return };
        f(&mut e.text);
        self.tell_caret();
        self.input.seeks_caret = true;
        self.seek_caret();
    }

    fn tell_caret(&mut self) {
        let Some(e) = &self.input.edit else { return };
        let sel = e.text.selection();
        let (start, end) = (to_utf16(e.text.text(), sel.start), to_utf16(e.text.text(), sel.end));
        let node = e.node;
        self.point_at(node);
        self.call(&format!("caret({start},{end})"));
    }

    pub(super) fn selection_from_script(&mut self, start: usize, end: usize) {
        self.sync_edit();
        if let Some(e) = &mut self.input.edit {
            let (start, end) = (from_utf16(e.text.text(), start), from_utf16(e.text.text(), end));
            e.text.select(start, end);
            // Who selects all of it does not look for the end.
            self.input.seeks_caret = e.text.selection() != (0..e.text.text().len()) || e.text.text().is_empty();
            self.seek_caret();
        }
    }

    /// Changes the text of the edited field and fires the events for it.
    fn change_text(&mut self, kind: &str, data: Option<&str>, f: impl FnOnce(&mut TextEdit)) {
        let Some(e) = &self.input.edit else { return };
        let node = e.node;
        let composing = self.input.composing.is_some();
        let fixed = self.engine.doc(|d| {
            d.attr_by_name(node, "readonly").is_some() || forms::is_disabled(d, node)
        });
        if fixed {
            return;
        }
        let fields = || EventData::Input { input_type: kind.to_owned(), data: data.map(str::to_owned), is_composing: composing };
        // What an input method does cannot be prevented.
        if !self.fire(node, "beforeinput", fields()) && !composing {
            return;
        }
        if composing {
            self.fire(node, "compositionupdate", EventData::Composition { data: data.unwrap_or_default().to_owned() });
        }
        self.sync_edit();
        // Script may have moved the focus on to another field.
        if self.input.edit.as_ref().is_none_or(|e| e.node != node) {
            return;
        }
        self.remember(node);
        let Some(e) = &mut self.input.edit else { return };
        let mut new = e.text.clone();
        f(&mut new);
        let limit = self.engine.doc(|d| d.attr_by_name(node, "maxlength").and_then(|m| m.trim().parse::<usize>().ok()));
        let length = |t: &TextEdit| to_utf16(t.text(), t.text().len());
        if limit.is_some_and(|l| length(&new) > l && length(&new) > length(&e.text)) || new == e.text {
            return;
        }
        // Of a password nothing is kept.
        if !kind.starts_with("history") && e.kind != TextKind::Password {
            e.history.note(kind, &e.text, &new);
        }
        e.text = new;
        let (value, kind_of) = (e.text.text().to_owned(), e.kind);
        if kind_of == TextKind::Area {
            self.write_area(node, &value);
        } else {
            self.set_value(node, Some(&value));
        }
        self.note_draft(node, if kind_of == TextKind::Password { "" } else { &value });
        self.login_typed(node, kind_of);
        self.tell_caret();
        (self.input.seeks_caret, self.input.follows_caret) = (true, true);
        self.fire(node, "input", fields());
        self.sync_edit();
        self.judge_again(node);
        self.words_typed();
    }

    /// Text from an input method, which replaces what it has sent before.
    pub(super) fn compose(&mut self, text: String, caret: Option<usize>, done: bool, acts: bool) {
        if self.compose_in_frame(&text, caret, done, acts) {
            return;
        }
        self.sync_edit();
        self.await_caret();
        if self.host_now().is_some() {
            return self.compose_in_host(&text, caret, done);
        }
        let Some(e) = &self.input.edit else { return };
        let (node, selected, chosen) = (e.node, e.text.selection(), e.text.selected().to_owned());
        if self.input.composing.is_none() {
            if done {
                // Nothing was seen of it before.
                if !text.is_empty() {
                    self.change_text("insertText", Some(&text), |t| t.insert(&text));
                }
                return;
            }
            self.input.composing = Some(selected);
            self.input.composed.clone_from(&chosen);
            self.fire(node, "compositionstart", EventData::Composition { data: chosen });
        }
        // Script may have moved the focus.
        let Some(range) = self.input.composing.clone() else { return };
        let sent = self.input.composed.clone();
        let mut step = None;
        self.change_text("insertCompositionText", Some(&text), |t| {
            let old = t.text().to_owned();
            // Or the text: then it goes where the caret is, and what is new stays.
            let from = if old.get(range.clone()) == Some(sent.as_str()) { range } else { t.selection() };
            let to = t.replace(from.clone(), &text, caret);
            step = Some((old, from, to));
        });
        if let (true, Some((old, from, to))) = (self.input.composing.is_some(), step) {
            // It may be too long for the field, or script has put back what was there.
            let is_there = self.input.edit.as_ref().is_some_and(|e| e.text.text() != old);
            let part = if is_there { to } else { from };
            let sent = self.input.edit.as_ref().and_then(|e| e.text.text().get(part.clone()));
            self.input.composed = sent.unwrap_or_default().to_owned();
            self.input.composing = Some(part);
        }
        if done {
            self.end_composition(text);
        }
    }

    /// Takes back the last change of the edited field, or the last time that was done.
    fn turn_back(&mut self, redo: bool) {
        self.sync_edit();
        let Some(new) = self.input.edit.as_mut().and_then(|e| e.history.turn(redo, &e.text)) else { return };
        let node = self.input.edit.as_ref().map(|e| e.node);
        let mut done = false;
        self.change_text(if redo { "historyRedo" } else { "historyUndo" }, None, |t| {
            // Script can have changed it once more.
            (*t, done) = (new, true);
        });
        let edit = self.input.edit.as_mut().filter(|e| done && Some(e.node) == node);
        if let Some(e) = edit {
            e.history.turned(redo);
        }
    }

    /// `execCommand` has changed a text field, or wants a change taken back: see
    /// [`FieldEdit`](lean_js::FieldEdit).
    pub(super) fn field_by_script(&mut self, node: NodeId, args: &[String]) {
        let is_edited = self.input.edit.as_ref().is_some_and(|e| e.node == node);
        match args {
            [what] if is_edited => self.turn_back(what == "redo"),
            [kind, at, old, new] => {
                // Of a password nothing is kept.
                let kept = self.engine.doc(|d| forms::text_kind(d, node)).is_some_and(|k| k != TextKind::Password);
                let Some(at) = at.parse().ok().filter(|_| kept) else { return };
                if let Some(e) = self.input.edit.as_mut().filter(|_| is_edited) {
                    return e.history.put(kind, at, old, new);
                }
                let mut history = self.input.left.take(node);
                history.put(kind, at, old, new);
                self.input.left.keep(node, history);
            }
            _ => {}
        }
    }

    fn end_composition(&mut self, data: String) {
        if let Some(e) = &mut self.input.edit {
            e.history.pause();
        }
        if self.input.composing.take().is_some() {
            if let Some(node) = self.input.edit.as_ref().map(|e| e.node) {
                self.fire(node, "compositionend", EventData::Composition { data });
            }
        }
    }

    fn edit_key(&mut self, key: &Key, mods: Mods) -> bool {
        let Some(e) = &self.input.edit else { return false };
        let node = e.node;
        let area = e.kind == TextKind::Area;
        let line = cfg!(target_os = "macos") && mods.meta;
        let pick = |all: Motion, word: Motion, one: Motion| {
            if line {
                all
            } else if mods.word() {
                word
            } else {
                one
            }
        };
        let left = pick(Motion::Start, Motion::WordLeft, Motion::Left);
        let right = pick(Motion::End, Motion::WordRight, Motion::Right);
        let motion = match key {
            Key::Text(t) if mods.primary() => {
                match t.to_lowercase().as_str() {
                    "a" => self.select_field(),
                    "z" => self.turn_back(mods.shift),
                    "y" if !cfg!(target_os = "macos") => self.turn_back(true),
                    "c" => {
                        if self.clipboard_event(node, "copy") {
                            let copied = self.chosen_in_field();
                            self.updates.push(Update::Clipboard(copied));
                        }
                    }
                    "x" => {
                        if self.clipboard_event(node, "cut") {
                            let copied = self.chosen_in_field();
                            if !copied.is_empty() {
                                self.updates.push(Update::Clipboard(copied));
                                self.change_text("deleteByCut", None, |t| t.insert(""));
                            }
                        }
                    }
                    _ => return false,
                }
                return true;
            }
            Key::Text(t) if !mods.ctrl => {
                self.change_text("insertText", Some(t), |e| e.insert(t));
                return true;
            }
            Key::Enter if area => {
                self.change_text("insertLineBreak", None, |t| t.insert("\n"));
                return true;
            }
            Key::Enter => {
                self.report_change();
                let form = self.input.edit.as_ref().map(|e| e.node);
                let form = form.and_then(|n| self.engine.doc(|d| forms::form_of(d, n)));
                if let Some(form) = form {
                    self.submit_implicitly(form);
                }
                return true;
            }
            Key::Backspace | Key::Delete => {
                let (kind, to) = if *key == Key::Backspace {
                    ("deleteContentBackward", left)
                } else {
                    ("deleteContentForward", right)
                };
                self.change_text(kind, None, |t| t.delete(to));
                return true;
            }
            Key::Left | Key::Right if self.arrow_in_field(*key == Key::Left, mods) => return true,
            Key::Left => left,
            Key::Right => right,
            Key::Up if area && !line => Motion::Up,
            Key::Down if area && !line => Motion::Down,
            Key::Down if !area && !mods.shift && self.suggest() => return true,
            Key::PageUp | Key::PageDown if area => {
                self.page_in_area(*key == Key::PageDown, mods.shift);
                return true;
            }
            Key::Up => Motion::Top,
            Key::Down => Motion::Bottom,
            Key::Home => Motion::Start,
            Key::End => Motion::End,
            _ => return false,
        };
        self.input.follows_caret = true;
        self.edit_caret(|t| t.move_caret(motion, mods.shift));
        true
    }

    pub(super) fn selection_for_find(&mut self) -> String {
        let text = if self.input.edit.is_some() {
            self.chosen_in_field()
        } else {
            self.selected_text().unwrap_or_default()
        };
        text.chars()
            .take(4096)
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect()
    }

    /// What goes to the clipboard from the field with the keyboard, after script was asked:
    /// it may have selected something else.
    fn chosen_in_field(&mut self) -> String {
        self.sync_edit();
        let field = self.input.edit.as_ref().filter(|e| e.kind != TextKind::Password);
        field.map_or_else(String::new, |e| e.text.selected().to_owned())
    }

    /// Asks script about the clipboard. Returns whether the browser is to go on;
    /// if not, what script wants to be copied is in the clipboard already.
    fn clipboard_event(&mut self, node: NodeId, name: &str) -> bool {
        if !self.heard(&[name]) {
            return true;
        }
        let plain = "text/plain";
        let event = TrustedEvent::new(name, EventData::Clipboard(Transfer::default(), TransferAccess::Write));
        let out = self.stir(|js| js.dispatch(node.into(), &event)).unwrap_or_default();
        if out.default_prevented {
            let items = out.transfer.map(|t| t.items).unwrap_or_default();
            let of = |kind: &str| items.iter().find(|i| i.0 == kind).map(|i| i.1.clone());
            if let Some(html) = of("text/html") {
                self.put_in_clipboard(of(plain).unwrap_or_default(), html);
            } else if let Some(text) = of(plain) {
                self.updates.push(Update::Clipboard(text));
            }
        }
        !out.default_prevented
    }

    // ----- caret, selection and focus ring -----

    /// Marks to draw over the page.
    /// The controls of the players that have a box.
    fn player_controls(&self) -> Vec<PlayerControls> {
        let states: Vec<(NodeId, State)> = {
            let services = self.services.borrow();
            let canvases = services.canvases.borrow();
            canvases.players.iter().map(|(&n, &s)| (n, s)).collect()
        };
        states
            .into_iter()
            .filter_map(|(node, state)| self.controls_of(node, state))
            .chain(self.frame_players())
            .collect()
    }

    fn controls_of(&self, node: NodeId, state: State) -> Option<PlayerControls> {
        let shown = self
            .engine
            .doc(|d| d.is_alive(node) && connected(d, node) && controls::is_shown(d, node));
        let (rect, fixed) = self.rect_of(node).filter(|_| shown)?;
        Some(PlayerControls { rect, fixed, state })
    }

    /// Does what a click on an element with controls is for. Returns whether
    /// the click was for them.
    fn work_player(&mut self, node: NodeId) -> bool {
        let state = {
            let services = self.services.borrow();
            let canvases = services.canvases.borrow();
            canvases.players.get(&node).copied().unwrap_or_default()
        };
        let Some(c) = self.controls_of(node, state) else {
            return false;
        };
        let (mut x, mut y) = self.input.point;
        if !c.fixed {
            let scroll = self.view.borrow().scroll;
            (x, y) = (x + scroll.0, y + scroll.1);
        }
        let toggle = if state.playing {
            MediaControl::Pause
        } else {
            MediaControl::Play
        };
        let film = self.engine.doc(|d| d.tag(node) == Some(a::VIDEO));
        let wanted = match c.part_at(x, y) {
            Some(Part::PlayPause) => [Some(toggle), None],
            Some(Part::Picture) if film => [Some(toggle), None],
            Some(Part::Seek(share)) => [Some(MediaControl::Seek(share * state.duration)), None],
            Some(Part::Mute) => [Some(MediaControl::Muted(state.volume > 0.0)), None],
            Some(Part::Volume(v)) => [
                Some(MediaControl::Muted(false)),
                Some(MediaControl::Volume(v)),
            ],
            Some(Part::Bar) => [None, None],
            Some(Part::Picture) | None => return false,
        };
        for control in wanted.into_iter().flatten() {
            self.stir(|js| js.media_control(node, control));
        }
        true
    }

    pub fn overlay(&mut self) -> Overlay {
        if self.frost.packed.is_some() {
            return Overlay::default();
        }
        let bars = self.bars(Instant::now());
        self.follow_search(Instant::now());
        let (found, found_now) = self.found_marks();
        let players = self.player_controls();
        Overlay { bars, found, found_now, players, ..self.marks() }
    }

    fn marks(&mut self) -> Overlay {
        self.sync_edit();
        self.seek_caret();
        self.mirror_host();
        let host = self.host_now().map(|h| h.node);
        let mut out = Overlay::default();
        out.selection = self.selection_marks();
        out.service = self.service_text(true);
        let selects = !out.selection.is_empty();
        if self.input.marks.is_styled && !self.has_chosen() {
            // The page paints those itself.
            out.selection = self.input.marks.plain.clone();
        }
        if selects {
            // A host selection uses the same coordinate system as its caret.
            // Clip only the overlay, keeping the whole range for copy and editing.
            if let Some(host) = host {
                out.fixed = self.rect_of(host).is_some_and(|(_, fixed)| fixed);
                if let Some(area) = self.host_clip(host, out.fixed) {
                    editable::clip_marks(&mut out.selection, area);
                }
            }
            return out;
        }
        let Some(focus) = self.input.focus.or(host) else { return out };
        let Some((rect, fixed)) = self.rect_of(focus) else { return out };
        out.fixed = fixed;
        // Controls that the page has styled show the focus themselves, and what
        // has an outline from the page, or none, has that one.
        let (native, own) = {
            let v = self.view.borrow();
            let style = v.styles.as_ref().and_then(|s| s.get(focus));
            out.ink = style.map_or([0; 3], |s| [s.text.color.r, s.text.color.g, s.text.color.b]);
            let own = style.and_then(|s| Some(s.text.fine.as_deref()?.caret_color?.resolve(s.text.color)));
            out.caret_ink = own.map_or([out.ink[0], out.ink[1], out.ink[2], 255], |c| [c.r, c.g, c.b, c.a]);
            (style.is_some_and(|s| s.rare.appearance != Appearance::None), style.is_some_and(|s| s.rare.own_outline))
        };
        if !own && (self.input.ring || (self.input.edit.is_some() && native)) {
            out.ring = Some(rect);
        }
        if let Some((_, index)) = self.input.option_focus {
            if let Some(row) = self.option_row(focus, index) {
                let top = row.y.max(0.0);
                let bottom = row.bottom().min(rect.height);
                if bottom > top {
                    out.ring = Some(Rect::new(
                        rect.x + row.x,
                        rect.y + top,
                        row.width,
                        bottom - top,
                    ));
                }
            }
        }
        if let Some(host) = host {
            (out.caret, out.composed) = self.host_marks(host, self.host_clip(host, fixed));
            return out;
        }
        let Some((stops, content)) = self.stops() else { return out };
        let Some(e) = &self.input.edit else { return out };
        let count = |offset: usize| e.text.text()[..offset].chars().count();
        let sel = e.text.selection();
        let within = |x: f32| x.clamp(content.x - 1.0, content.right());
        // A text area is scrolled up to its border.
        let area = e.kind == TextKind::Area;
        let seen = if area { self.inside(focus, rect) } else { (f32::MIN, f32::MAX) };
        if let Some(range) = &self.input.composing {
            let (from, to) = (count(range.start.min(e.text.text().len())), count(range.end.min(e.text.text().len())));
            let mut marked = lines(&stops, from.min(stops.len() - 1), to.min(stops.len() - 1), within);
            for r in &mut marked {
                (r.y, r.height) = (r.y + r.height - 1.0, 1.0);
            }
            marked.retain(|r| r.y >= seen.0 && r.bottom() <= seen.1);
            out.composed = marked;
        }
        if sel.is_empty() {
            let s = stops[count(e.text.caret()).min(stops.len() - 1)];
            // Script can scroll a field away from the caret.
            let shown = s.x > content.x - 1.5 && s.x < content.right() + 1.5;
            let (top, bottom) = (s.top.max(seen.0), (s.top + s.height).min(seen.1));
            if s.top < content.bottom() && bottom - top > 1.0 && (shown || area) {
                // Beside the last letter, but not below the border or the ring.
                let x = within(s.x).min((content.right() - 1.0).max(content.x - 1.0));
                out.caret = Some(Rect::new(x, top, 1.0, bottom - top));
            }
            return out;
        }
        if self.input.marks.is_styled && self.input.marks.field.is_some() {
            // The page paints it itself, as `input::selection` says.
            return out;
        }
        let (from, to) = (count(sel.start).min(stops.len() - 1), count(sel.end).min(stops.len() - 1));
        out.selection = lines(&stops, from, to, within);
        if area {
            for r in &mut out.selection {
                let (top, bottom) = (r.y.max(seen.0), r.bottom().min(seen.1));
                (r.y, r.height) = (top, bottom - top);
            }
            out.selection.retain(|r| r.height > 0.0);
        }
        out
    }

    /// From where to where something is seen in a control that has this border box.
    fn inside(&self, node: NodeId, r: Rect) -> (f32, f32) {
        let v = self.view.borrow();
        let style = v.styles.as_ref().and_then(|s| s.get(node));
        style.map_or((r.y, r.bottom()), |s| (r.y + s.visual.border_top_width, r.bottom() - s.visual.border_bottom_width))
    }

    /// Where each character of the edited field begins, and the area of the text.
    fn stops(&self) -> Option<(Vec<Stop>, Rect)> {
        let e = self.input.edit.as_ref()?;
        let (rect, _) = self.rect_of(e.node)?;
        self.field_stops(e.node, e.kind, e.text.text(), rect, false)
    }

    fn field_stops(
        &self,
        node: NodeId,
        kind: TextKind,
        text: &str,
        rect: Rect,
        full_line: bool,
    ) -> Option<(Vec<Stop>, Rect)> {
        let v = self.view.borrow();
        let st = v.styles.as_ref()?.get(node)?.clone();
        let content = content_box(rect, &st);
        let size = st.text.font_size;
        let line = |x: f32, middle: f32| Stop { x, end: x, top: middle - 0.6 * size, height: 1.2 * size };
        let area = kind == TextKind::Area;
        let moved = v
            .layout
            .as_ref()
            .filter(|_| area)
            .and_then(|l| l.field_scroll(node, &mut v.index.borrow_mut()));
        let moved = moved.map_or(Point::default(), |m| m.0);
        let middle = if area { content.y + 0.6 * size - moved.y } else { content.y + content.height / 2.0 };
        let align = match st.text.text_align {
            TextAlign::Center => 0.5,
            TextAlign::Right => 1.0,
            TextAlign::Start if st.text.direction == Direction::Rtl => 1.0,
            TextAlign::End if st.text.direction != Direction::Rtl => 1.0,
            _ => 0.0,
        };
        let start = content.x + align * content.width - moved.x;
        if text.is_empty() {
            return Some((vec![line(start, middle)], content));
        }
        let mut stops = Vec::with_capacity(text.len() + 1);
        let mut last = line(start, middle);
        let layout = v.layout.as_ref()?;
        let fonts = v.fonts.as_ref()?;
        let (shown, rows) = if full_line {
            layout.field_lines_with_limit(fonts, node, lean_ipc::access::MAX_LABEL)?
        } else {
            layout.field_lines(fonts, node).unwrap_or_default()
        };
        let pitch = rows.first().map(|r| r.height).filter(|h| *h >= 1.0).unwrap_or(1.2 * size);
        let mut rows = rows.iter().filter(|r| !r.edges.is_empty()).peekable();
        let mut row: Option<&lean_layout::FieldLine> = None;
        // Where the characters of the value are in what is shown. `text-transform` can make
        // several of one, or none; a dot stands for each of a password.
        let case = if kind == TextKind::Password {
            TextTransform::None
        } else {
            lean_layout::shown_case(&st)
        };
        let lang = st.text.lang.as_ref().map_or("", |l| l);
        let mut lengths = lean_layout::shown_lengths(text, case, lang);
        let (mut rest, mut end) = (shown.chars(), 0);
        for c in text.chars() {
            let at = end;
            end += rest.by_ref().take(lengths.next().unwrap_or(1)).map(char::len_utf8).sum::<usize>();
            while let Some(next) = rows.next_if(|r| r.edges[0].0 <= at) {
                row = Some(next);
            }
            let within = row.filter(|r| r.edges.last().is_some_and(|end| at < end.0));
            if let Some(r) = within {
                let x_at = |i: usize| rect.x + r.edges[i.min(r.edges.len() - 1)].1;
                let i = r.edges.partition_point(|e| e.0 < at);
                let middle = rect.y + r.baseline - 0.35 * size;
                last = line(x_at(r.edges.partition_point(|e| e.0 < end)), middle);
                if full_line {
                    last.top = rect.y + r.top;
                    last.height = r.height;
                }
                stops.push(Stop { x: x_at(i), ..last });
            } else {
                // White space at the end of a line that is wrapped, or the end of a line.
                stops.push(last);
            }
            if c == '\n' {
                last = Stop { x: start, end: start, top: last.top + pitch, ..last };
            }
        }
        stops.push(last);
        Some((stops, content))
    }

    /// Moves the caret to the character next to a point of the viewport.
    fn place_caret(&mut self, point: (f32, f32), extend: bool) {
        self.sync_edit();
        let Some(node) = self.input.edit.as_ref().map(|e| e.node) else { return };
        // The point is for the text as it was seen, not as a refresh would scroll it.
        self.input.seeks_caret = false;
        if self.is_dirty() {
            self.refresh();
        }
        let Some((stops, _)) = self.stops() else { return };
        let fixed = self.rect_of(node).is_some_and(|r| r.1);
        let scroll = if fixed { (0.0, 0.0) } else { self.view.borrow().scroll };
        let (x, y) = (point.0 + scroll.0, point.1 + scroll.1);
        let Some(index) = closest(&stops, x, y) else { return };
        self.edit_caret(|t| {
            let offset = t.text().char_indices().nth(index).map_or(t.text().len(), |(i, _)| i);
            t.place(offset, extend);
        });
    }
}

/// The first element whose `accesskey` names the key.
fn named_by_key(doc: &Document, key: &str) -> Option<NodeId> {
    let is = |k: &str| k.chars().count() == 1 && k.to_lowercase() == key.to_lowercase();
    doc.descendants(doc.root()).find(|&n| {
        doc.attr_by_name(n, "accesskey").is_some_and(|v| v.split_ascii_whitespace().any(is))
    })
}
