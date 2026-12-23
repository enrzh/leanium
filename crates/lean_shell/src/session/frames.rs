//! The frames of a live page (`<iframe>`): what they are told, what comes from
//! them, and what a page does that is in a frame itself. See `crate::frames`.

use std::time::{Duration, Instant};

use lean_dom::{Document, NodeId};
use lean_layout::HitResult;
use lean_paint::Rect;
use lean_style::Url;

use super::input::content_box;
use super::{
    resolve_link, Command, Engine, Hold, Key, Listens, Mods, MouseKind, Navigation, PageSession,
    ReferrerPolicy, Update,
};
use crate::bars::Bar;
use crate::frames::{News, Order, Place, Status, TOP};
use crate::options::Viewport;

/// How long after a click or a key a frame may lead the page elsewhere.
pub(super) const ACTIVATION: Duration = Duration::from_secs(5);
/// Movements of the wheel closer than this belong together.
const GESTURE: Duration = Duration::from_millis(200);

/// Where a link or form leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Goal {
    Here,
    NewTab,
    /// Another document of the page.
    Window(u32),
}

impl PageSession<'_> {
    // ----- the frames of this document -----

    /// How the frame of an element is, if it shows a document.
    pub(super) fn frame(&self, node: NodeId) -> Option<Status> {
        self.services.borrow().frames.status(node)
    }

    /// The scrollbars seen in frames, relative to those.
    pub(super) fn frame_bars(&self) -> Vec<(NodeId, Vec<Bar>)> {
        self.services.borrow().frames.bars()
    }

    fn order(&self, node: NodeId, order: Order) {
        self.services.borrow().frames.order(node, order);
    }

    /// Looks which frames there are now, and takes what they have sent.
    pub(super) fn follow_frames(&mut self) {
        if self.services.borrow().frames.stale {
            self.host_frames();
            self.engine.doc(|doc| self.services.borrow_mut().follow_frames(doc));
        }
        if let Engine::Live(l) = &mut self.engine {
            l.sync_windows();
        }
        if self.services.borrow().frames.is_empty() && !self.is_led_away() {
            return;
        }
        if self.bridge.as_mut().is_some_and(|b| !std::mem::replace(&mut b.frames, true)) {
            self.call("frames()");
        }
        self.services.borrow_mut().receive_frames();
        if matches!(self.engine, Engine::Still(_)) {
            // Nobody listens for them.
            self.services.borrow_mut().frames.take_loads();
        }
        self.show_drawn();
        let (news, leads) = {
            let services = &mut *self.services.borrow_mut();
            let frames = &mut services.frames;
            let desk = frames.desk.clone();
            let desk = &mut *desk.borrow_mut();
            let notes = std::mem::take(&mut desk.notes);
            self.updates.extend(notes.into_iter().map(|n| Update::Console(format!("Warn: {n}"))));
            (frames.take_news(), std::mem::take(&mut desk.leads))
        };
        for (node, news) in news {
            self.frame_told(node, news);
        }
        for lead in leads {
            if let Some(url) = resolve_link(&self.page_url, &self.base, &lead.url) {
                let to = self.navigation(url, None, None, false);
                self.lead(lead.id, to);
            }
        }
        let away = {
            let seat = &self.services.borrow().frames.seat;
            if seat.me == TOP { seat.group.take_away() } else { None }
        };
        if let Some(to) = away {
            self.updates.push(Update::Navigate { to, new_tab: false, replace: false });
        }
        if self.input.focus.is_some_and(|f| self.frame(f).is_some()) {
            self.update_listens();
        }
    }

    /// Starts an engine if the document has none and a frame that would share it.
    fn host_frames(&mut self) {
        let scripting = self.loading.as_ref().is_some_and(|l| l.runs_scripts()) && !self.no_engine;
        let Engine::Still(doc) = &self.engine else { return };
        let base = super::allowed_base(doc, &self.page_url, &self.security);
        if scripting && self.services.borrow().frames.wants_engine(doc, &base, &self.security) {
            self.go_live();
        }
    }

    fn is_led_away(&self) -> bool {
        let services = self.services.borrow();
        services.frames.seat.me == TOP && services.frames.seat.group.is_leaving() || !services.frames.desk.borrow().leads.is_empty()
    }

    /// Whether [`follow_frames`](Self::follow_frames) has something to do.
    pub(super) fn has_frame_news(&self) -> bool {
        let stale = self.services.borrow().frames.stale;
        let others = matches!(&self.engine, Engine::Live(l) if l.has_other_windows());
        stale || others || self.services.borrow().frames.has_mail() || self.is_led_away()
    }

    /// The area of the viewport that a frame shows its document in.
    pub(super) fn frame_area(&self, node: NodeId) -> Option<Rect> {
        let (rect, fixed) = self.rect_of(node)?;
        let v = self.view.borrow();
        let area = content_box(rect, v.styles.as_ref()?.get(node)?);
        let (dx, dy) = if fixed { (0.0, 0.0) } else { v.scroll };
        Some(Rect::new(area.x - dx, area.y - dy, area.width, area.height))
    }

    /// Tells the frames where they are. The layout must be up to date.
    pub(super) fn place_frames(&mut self) {
        if self.services.borrow().frames.is_empty() || self.view.borrow().layout.is_none() {
            return;
        }
        let (size, ratio) = {
            let v = self.view.borrow();
            (v.viewport(), v.cx.device_pixel_ratio)
        };
        let far = size.height * self.options.load.lazy_margin;
        let place = |node: NodeId| {
            let Some(r) = self.frame_area(node).filter(|r| r.width >= 1.0 && r.height >= 1.0) else {
                return Place { ratio, ..Place::default() };
            };
            let within = |by: f32| r.bottom() > -by && r.y < size.height + by;
            Place { size: (r.width, r.height), ratio, near: within(far), shown: within(size.height) }
        };
        let places: Vec<(NodeId, Place)> = {
            let nodes = self.services.borrow().frames.nodes();
            nodes.into_iter().map(|n| (n, place(n))).collect()
        };
        let services = &mut *self.services.borrow_mut();
        let find = |node| places.iter().find(|p| p.0 == node).map(|p| p.1).unwrap_or_default();
        services.frames.place(find);
    }

    fn frame_told(&mut self, node: NodeId, news: News) {
        match news {
            News::Hover(cursor, link) => {
                if self.input.frame == Some(node) {
                    self.updates.push(Update::Hover { cursor, link });
                }
            }
            News::Popup(None) => {
                if self.input.popup_frame.take().is_some() {
                    self.updates.push(Update::Popup(None));
                }
            }
            News::Popup(Some(mut popup)) => {
                let Some(area) = self.frame_area(node) else { return };
                let fixed = self.rect_of(node).is_some_and(|r| r.1);
                let (dx, dy) = if fixed { (0.0, 0.0) } else { self.view.borrow().scroll };
                popup.rect.x += area.x + dx;
                popup.rect.y += area.y + dy;
                popup.fixed = fixed;
                self.input.popup_frame = Some(node);
                self.updates.push(Update::Popup(Some(popup)));
            }
            News::Clipboard(text) => self.updates.push(Update::Clipboard(text)),
            News::Key(key, mods) => self.updates.push(Update::KeyDefault(key, mods)),
            News::Out(back) => {
                if self.input.focus == Some(node) {
                    self.focus_next(back);
                }
            }
            News::Open(to) => self.updates.push(Update::Navigate { to, new_tab: true, replace: false }),
            News::Console(text) => self.updates.push(Update::Console(text)),
        }
    }

    // ----- input that is for a frame -----

    /// Passes on what the pointer does if it is over a frame, or was pressed
    /// there. Returns whether it is.
    pub(super) fn mouse_in_frame(&mut self, kind: MouseKind, hit: Option<HitResult>, mods: Mods, now: Instant) -> bool {
        let held = self.input.frame.filter(|_| self.input.frame_buttons > 0);
        let over = held.or(hit.map(|h| h.node)).filter(|&n| self.frame(n).is_some());
        let over = if kind == MouseKind::Leave && held.is_none() { None } else { over };
        let old = std::mem::replace(&mut self.input.frame, over);
        if let Some(old) = old.filter(|o| Some(*o) != over) {
            let command = Command::Mouse { kind: MouseKind::Leave, point: (-1.0, -1.0), mods };
            self.order(old, Order::Command(command));
        }
        let Some(node) = over else { return false };
        let Some(area) = self.frame_area(node) else { return true };
        match kind {
            MouseKind::Down(_) => {
                self.input.frame_buttons += 1;
                self.touched = Some(now);
                self.input.selection = None;
                self.focus_frame(node);
            }
            MouseKind::Up(_) => self.input.frame_buttons = self.input.frame_buttons.saturating_sub(1),
            _ => {}
        }
        let point = (self.input.point.0 - area.x, self.input.point.1 - area.y);
        self.order(node, Order::Command(Command::Mouse { kind, point, mods }));
        true
    }

    /// The same for the wheel. If the frame cannot move that way, the document
    /// around it does. Returns whether it was for a frame.
    pub(super) fn wheel_in_frame(&mut self, node: NodeId, delta: (f32, f32), mods: Mods, notched: bool, now: Instant) -> bool {
        let Some(status) = self.frame(node) else { return false };
        let moves = |d: f32, at: f32, most: f32| d < 0.0 && at > 0.0 || d > 0.0 && at < most - 0.5;
        let able = moves(delta.0, status.scroll.0, status.most.0) || moves(delta.1, status.scroll.1, status.most.1);
        let going = self.input.gesture.filter(|g| now.saturating_duration_since(g.1) < GESTURE).map(|g| g.0);
        // One movement stays with what it began to scroll.
        let inside = match going {
            Some(target) => target == Some(node),
            None => able || status.wheel,
        };
        if !inside {
            if !self.wheel_inside(node, delta, now) {
                self.updates.push(Update::WheelDefault { delta, notched });
            }
            return true;
        }
        self.input.gesture = Some((Some(node), now));
        if let Some(area) = self.frame_area(node) {
            let point = (self.input.point.0 - area.x, self.input.point.1 - area.y);
            self.order(node, Order::Command(Command::Wheel { point, delta, mods, notched }));
        }
        true
    }

    /// Passes a key on if the keyboard is in a frame. Returns whether it is.
    pub(super) fn key_in_frame(&mut self, key: &Key, mods: Mods, down: bool, paste: &Option<String>) -> bool {
        let Some(node) = self.input.focus.filter(|&f| self.frame(f).is_some()) else { return false };
        self.order(node, Order::Command(Command::Key { key: key.clone(), mods, down, paste: paste.clone() }));
        true
    }

    /// The same for text that is being composed.
    pub(super) fn compose_in_frame(&mut self, text: &str, caret: Option<usize>, done: bool) -> bool {
        let Some(node) = self.input.focus.filter(|&f| self.frame(f).is_some()) else { return false };
        self.order(node, Order::Command(Command::Compose { text: text.to_owned(), caret, done }));
        true
    }

    /// The keyboard has left `old`.
    pub(super) fn focus_left(&mut self, old: Option<NodeId>) {
        if let Some(old) = old {
            self.order(old, Order::Blur);
        }
    }

    /// Tab has led into the frame that has the focus now.
    pub(super) fn tab_into_frame(&mut self, back: bool) {
        if let Some(node) = self.input.focus {
            self.order(node, Order::Focus(back));
        }
    }

    /// Passes on what was chosen in the list of a frame. Returns whether that
    /// was open.
    pub(super) fn choose_in_frame(&mut self, option: Option<usize>) -> bool {
        let Some(node) = self.input.popup_frame.take() else { return false };
        self.order(node, Order::Command(Command::Choose(option)));
        self.updates.push(Update::Popup(None));
        true
    }

    // ----- links between documents -----

    /// Which window a `target` means. A name that nobody has means this one.
    pub(super) fn goal(&self, name: &str) -> Goal {
        let services = self.services.borrow();
        let seat = &services.frames.seat;
        let window = |id: u32| if id == seat.me { Goal::Here } else { Goal::Window(id) };
        match name.trim().to_ascii_lowercase().as_str() {
            "" | "_self" => Goal::Here,
            "_blank" => Goal::NewTab,
            "_top" => window(TOP),
            "_parent" => window(seat.group.around(seat.me).unwrap_or(seat.me)),
            _ => seat.group.find(seat.me, name.trim()).map_or(Goal::Here, window),
        }
    }

    /// Has another document of the page replaced, if this one may do that.
    pub(super) fn lead(&mut self, id: u32, to: Navigation) {
        let touched = self.touched.is_some_and(|at| at.elapsed() < ACTIVATION);
        let me = self.services.borrow().frames.seat.me;
        let allowed = match id {
            _ if id == me => true,
            TOP => self.security.may_leave_page(touched),
            _ => self.services.borrow().frames.seat.group.may_lead(me, id),
        };
        if !allowed {
            return self.security.warn("a frame may not lead the page around it elsewhere".into());
        }
        if id == me {
            return self.updates.push(Update::Navigate { to, new_tab: false, replace: false });
        }
        let security = self.security.clone();
        self.engine.doc(|doc: &Document| self.services.borrow_mut().frames.lead(id, to, doc, &security));
    }

    pub(super) fn navigation(&self, to: Url, post: Option<Vec<u8>>, referrer: Option<ReferrerPolicy>, form: bool) -> Navigation {
        let mut initiator = if form { self.security.as_form_initiator() } else { self.security.as_initiator() };
        initiator.url = self.url.clone();
        initiator.referrer_policy = referrer.unwrap_or(initiator.referrer_policy);
        Navigation { url: to.into(), post, initiator: Some(initiator), ..Navigation::default() }
    }

    // ----- for the thread of a frame, about the page in it -----

    /// Whether `load` was fired, or everything is here without scripts.
    pub(crate) fn is_loaded(&self) -> bool {
        let frames = self.services.borrow().frames.is_loading();
        match &self.engine {
            Engine::Live(l) => l.loaded(),
            Engine::Still(_) => self.loading.is_none() && !frames,
        }
    }

    pub(super) fn is_framed(&self) -> bool {
        self.services.borrow().frames.seat.me != TOP
    }

    pub(crate) fn listens(&self) -> Listens {
        self.listens
    }

    pub(crate) fn viewport(&self) -> Viewport {
        let v = self.view.borrow();
        let size = v.viewport();
        Viewport { width: size.width, height: size.height, device_pixel_ratio: v.cx.device_pixel_ratio }
    }

    pub(crate) fn height(&self) -> f32 {
        self.viewport().height
    }

    /// The user has just done something in it.
    pub(crate) fn touch(&mut self, now: Instant) {
        self.touched = Some(now);
    }

    /// The frame is far from what the user sees: no animations, and timers now
    /// and then. Scripts are not told.
    pub(crate) fn set_parked(&mut self, on: bool) {
        self.parked = on;
        if self.visible && !self.frozen {
            self.set_activity(if on { self.hidden_activity() } else { lean_js::Activity::Active });
        }
    }

    /// Whether the user would lose something with it.
    pub(crate) fn is_worth_keeping(&mut self) -> bool {
        matches!(self.hold(), Some(Hold::Edited | Hold::Playing))
    }

    /// The keyboard comes in with Tab.
    pub(crate) fn enter(&mut self, back: bool) {
        self.set_focus(None);
        self.focus_next(back);
    }

    pub(crate) fn unfocus(&mut self) {
        self.set_focus(None);
        self.input.selection = None;
        self.update_listens();
    }

    /// Whether Tab has led out of it since the last call, and whether backwards.
    pub(crate) fn take_exit(&mut self) -> Option<bool> {
        self.exit.take()
    }
}
