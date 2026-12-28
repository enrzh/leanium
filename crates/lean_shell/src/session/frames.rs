//! The frames of a live page (`<iframe>`): what they are told, what comes from
//! them, and what a page does that is in a frame itself. See `crate::frames`.

use std::time::{Duration, Instant};

use lean_dom::NodeId;
use lean_js::BlobData;
use lean_ipc::far_frame;
use lean_ipc::turn::Turn;
use lean_layout::HitResult;
use lean_paint::{Affine, Point, Rect};
use lean_style::Url;

use super::input::{content_box, Drags};
use super::{
    Command, FormBody, Engine, Hold, Key, Listens, Mods, MouseKind, Navigation, PageSession,
    ReferrerPolicy, Update,
};
use crate::frames::Goal;
use crate::bars::Bar;
use crate::controls::PlayerControls;
use crate::frames::{Asker, News, Order, Place, Status, Step, Whom, TOP};
use crate::options::Viewport;

/// Movements of the wheel closer than this belong together.
const GESTURE: Duration = Duration::from_millis(200);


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

    /// The controls of players in frames, where they are in this document.
    pub(super) fn frame_players(&self) -> Vec<PlayerControls> {
        let all = self.services.borrow().frames.players();
        let scroll = self.view.borrow().scroll;
        let place = |(node, players): (NodeId, Vec<PlayerControls>)| {
            let area = self.frame_area(node)?;
            let fixed = self.rect_of(node).is_some_and(|r| r.1);
            // `area` is where the frame is in the window.
            let (dx, dy) = if fixed { (0.0, 0.0) } else { scroll };
            Some(players.into_iter().map(move |p| PlayerControls { fixed, ..p.moved(area.x + dx, area.y + dy) }))
        };
        all.into_iter().filter_map(place).flatten().collect()
    }

    pub(super) fn order(&self, node: NodeId, order: Order) {
        self.services.borrow().frames.order(node, order);
    }

    /// Looks which frames there are now, and takes what they have sent.
    pub(super) fn follow_frames(&mut self) {
        if self.services.borrow().frames.stale {
            self.host_frames();
            match &self.engine {
                Engine::Live(l) => crate::scripts::follow_frames(l.js(), &self.services),
                engine => {
                    engine.doc(|doc| self.services.borrow_mut().follow_frames(doc));
                }
            }
        }
        if let Engine::Live(l) = &mut self.engine {
            l.sync_windows();
            l.run_frame_code();
        }
        if let Engine::Live(l) = &self.engine {
            crate::frames::adopt_filled(&self.services, l.js());
        }
        self.tell_lost();
        self.follow_asks();
        if self.services.borrow().frames.is_empty() && !self.is_led_away() {
            return;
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
            (frames.take_news(), desk.take_leads(frames.seat.me))
        };
        for (node, news) in news {
            self.frame_told(node, news);
        }
        for lead in leads {
            let own = self.services.borrow().frames.lead(lead);
            self.updates.extend(own.map(|(to, step)| Update::Navigate { to, new_tab: false, replace: step != Step::New }));
        }
        if self.services.borrow().frames.is_asking() {
            self.engine.doc(|doc| {
                let services = &mut *self.services.borrow_mut();
                let page = services.page.security.clone();
                services.frames.grant(doc, &page);
            });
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
        let base = self.security.base(doc);
        if scripting && self.services.borrow().frames.wants_engine(doc, &base, &self.security) {
            self.go_live();
        }
    }

    fn is_led_away(&self) -> bool {
        let services = self.services.borrow();
        services.frames.seat.me == TOP && services.frames.seat.group.is_leaving() || services.frames.has_leads()
    }

    /// Whether [`follow_frames`](Self::follow_frames) has something to do.
    pub(super) fn has_frame_news(&self) -> bool {
        let stale = self.services.borrow().frames.stale;
        let others = matches!(&self.engine, Engine::Live(l) if l.has_other_windows());
        let stale = stale || !self.services.borrow().frames.lost.is_empty();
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

    /// The frames of this document that other processes show, and those of the frames in
    /// it that this process shows: where they are on the page, or in the window if a box
    /// around them is fixed. While something fills the screen the page is at its top.
    pub fn far_frames(&self) -> Vec<far_frame::Place> {
        let filled = self.fills_screen();
        self.far_at(|node| {
            let (rect, fixed) = self.rect_of(node)?;
            let v = self.view.borrow();
            let area = content_box(rect, v.styles.as_ref()?.get(node)?);
            drop(v);
            let (area, turn) = self.led_aside(node, area);
            Some((area, turn, fixed && !filled))
        })
    }

    /// The same in the viewport, for a document that is in a frame itself.
    pub(crate) fn far_places(&self) -> Vec<far_frame::Place> {
        self.far_at(|node| {
            let (area, turn) = self.led_aside(node, self.frame_area(node)?);
            Some((area, turn, false))
        })
    }

    /// Where the transforms of a frame and of all that is around it put its area: the top left
    /// corner with its own size, and how it is scaled and turned around that. The shift
    /// between the layout and what is seen is taken to be outside of all of them.
    fn led_aside(&self, node: NodeId, area: Rect) -> (Rect, Option<Turn>) {
        let v = self.view.borrow();
        let (Some(layout), Some(style)) = (&v.layout, v.styles.as_ref().and_then(|s| s.get(node))) else { return (area, None) };
        let index = &mut *v.index.borrow_mut();
        let Some(rect) = layout.node_rect_with(node, index) else { return (area, None) };
        match layout.transform_of(node, index) {
            Some(all) => aside(area, content_box(rect, style), &all),
            None => (area, None),
        }
    }

    /// `area` is what the frame of an element fills, how that is turned, and whether it is
    /// fixed.
    fn far_at(&self, area: impl Fn(NodeId) -> Option<(Rect, Option<Turn>, bool)>) -> Vec<far_frame::Place> {
        let (far, near) = {
            let services = self.services.borrow();
            (services.frames.far(), services.frames.far_within())
        };
        let seen = |node: NodeId, number: u32| {
            let (r, turn, fixed) = area(node).filter(|(r, ..)| r.width >= 1.0 && r.height >= 1.0)?;
            Some(far_frame::Place { fixed, ..far_frame::Place::turned(number, [r.x, r.y, r.width, r.height], turn) })
        };
        let mut all: Vec<_> = far.into_iter().filter_map(|(node, number)| seen(node, number)).collect();
        for (node, inner) in near {
            if let Some(outer) = seen(node, 0) {
                all.extend(inner.into_iter().map(|place| far_frame::Place { fixed: outer.fixed, ..place.within(&outer) }));
            }
        }
        all.truncate(far_frame::MAX_FRAMES);
        all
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
            let embedder_dark = self.view.borrow().styles.as_ref().and_then(|s| s.get(node)).is_some_and(|s| s.fine().color_scheme.used_dark());
            Place { size: (r.width, r.height), ratio, embedder_dark, near: within(far), shown: within(size.height) }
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
            News::Login(document, field) => self.frame_login(node, document, field),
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
            // It opens where the pointer is, which only the browser knows for sure.
            News::Menu(menu) => {
                if self.input.frame == Some(node) {
                    self.updates.push(Update::Menu(menu));
                }
            }
            News::Files(ask, multiple, folder) => {
                self.input.files_frame = Some((ask, node));
                self.updates.push(Update::Files { ask, multiple, folder });
            }
            News::Fullscreen(document, ask) => self.frame_screen(node, document, ask),
            News::Permission(document, wish) => self.frame_asks(node, document, *wish),
            News::FullscreenName(name) => self.frame_screen_name(node, name),
            News::Clipboard(text) => self.updates.push(Update::Clipboard(text)),
            News::Copied(both) => self.updates.push(Update::Copied(both)),
            News::Key(key, mods) => self.updates.push(Update::KeyDefault(key, mods)),
            News::Out(turn, back) => {
                // It may come while there is other input under way.
                let other = std::mem::replace(&mut self.turn, turn);
                if self.input.focus == Some(node) {
                    self.focus_next(back);
                }
                self.keep_turn();
                self.turn = other;
            }
            News::Kept(turn, stays) => self.updates.push(Update::Kept(turn, stays)),
            News::Wheel(turn, delta, notched) => {
                if !self.wheel_inside(node, delta, Instant::now()) {
                    self.updates.push(Update::WheelBack { turn, delta, notched });
                }
            }
            News::Open(to) => self.updates.push(Update::Navigate { to, new_tab: true, replace: false }),
            News::Save(what) => self.updates.push(Update::Save(what)),
            // Not for a frame to say yet.
            News::Travel(_) => {}
            // It was not asked.
            News::Found(_) => {}
            News::Outside(to, origin) => self.updates.push(Update::Outside { to, origin }),
            News::Drag(start) => {
                // The button comes up as the end of that.
                self.input.frame_buttons = 0;
                self.input.drags = Drags::from_frame(node);
                self.updates.push(Update::Drag(start));
            }
            News::DragTold(effect, dropped) => self.updates.push(Update::DragTold { effect, dropped }),
            News::Console(text) => self.updates.push(Update::Console(text)),
            News::Extension(said) => self.updates.push(Update::ExtensionIn(said)),
        }
    }

    // ----- input that is for a frame -----

    /// In a page process: the number of the input that comes next. If that may move the
    /// keyboard ([`Command::moves_keyboard`]), it is answered once under this number: by
    /// the frame that gets it, or with [`Update::Kept`].
    pub fn set_turn(&mut self, turn: u64) {
        self.turn = turn;
    }

    /// The input under way was for nothing but this document.
    pub(super) fn keep_turn(&mut self) {
        let turn = std::mem::take(&mut self.turn);
        if turn != 0 {
            if let Some(node) = self.taker() {
                // The press or the key has ended there.
                self.order(node, Order::Turn(turn));
                return self.order(node, Order::Take);
            }
            let stays = self.input.focus.is_some_and(|f| self.frame(f).is_some());
            self.updates.push(Update::Kept(turn, stays));
        }
    }

    /// The input under way is for that frame, which has the next order about it.
    fn pass_turn(&mut self, node: NodeId) {
        let turn = std::mem::take(&mut self.turn);
        if turn != 0 {
            self.order(node, Order::Turn(turn));
        }
    }

    /// The browser may magnify the page.
    pub(super) fn leave_pinch(&mut self, delta: (f32, f32)) {
        self.turn = 0;
        if !self.is_framed() {
            self.updates.push(Update::WheelDefault { delta, notched: false });
        }
    }

    /// The document does nothing with the wheel.
    pub(super) fn leave_wheel(&mut self, delta: (f32, f32), notched: bool) {
        let turn = std::mem::take(&mut self.turn);
        // The browser knows which one the page is at.
        let is_known = turn == 0 || !self.is_framed();
        self.updates.push(if is_known { Update::WheelDefault { delta, notched } } else { Update::WheelBack { turn, delta, notched } });
    }

    /// Passes on what the pointer does if it is over a frame, or was pressed
    /// there. Returns whether it is.
    pub(super) fn mouse_in_frame(&mut self, kind: MouseKind, hit: Option<HitResult>, mods: Mods) -> bool {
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
                self.input.selection = None;
                self.focus_frame(node);
            }
            MouseKind::Up(_) => self.input.frame_buttons = self.input.frame_buttons.saturating_sub(1),
            _ => {}
        }
        let point = (self.input.point.0 - area.x, self.input.point.1 - area.y);
        // Of the others only the last one counts.
        if matches!(kind, MouseKind::Down(_) | MouseKind::Up(_)) {
            self.pass_turn(node);
        }
        self.order(node, Order::Command(Command::Mouse { kind, point, mods }));
        true
    }

    /// The same for the wheel. If the frame cannot move that way, the document
    /// around it does. Returns whether it was for a frame.
    pub(super) fn wheel_in_frame(&mut self, node: NodeId, delta: (f32, f32), mods: Mods, notched: bool, now: Instant) -> bool {
        let Some(status) = self.frame(node) else { return false };
        if mods.ctrl {
            // Two fingers. A frame that listens may be a map, and gets them; its answer is
            // not waited for.
            match self.frame_area(node).filter(|_| status.wheel) {
                Some(area) => {
                    let point = (self.input.point.0 - area.x, self.input.point.1 - area.y);
                    self.pass_turn(node);
                    self.order(node, Order::Command(Command::Wheel { point, delta, mods, notched }));
                }
                None => self.leave_pinch(delta),
            }
            return true;
        }
        let moves = |d: f32, at: f32, most: f32| d < 0.0 && at > 0.0 || d > 0.0 && at < most - 0.5;
        let able = moves(delta.0, status.scroll.0, status.most.0) || moves(delta.1, status.scroll.1, status.most.1);
        let going = self.input.gesture.filter(|g| now.saturating_duration_since(g.1) < GESTURE).map(|g| g.0);
        // One movement stays with what it began to scroll.
        let inside = match going {
            Some(target) => target == Some(node),
            None => able || status.wheel || !status.laid,
        };
        if !inside {
            if !self.wheel_inside(node, delta, now) {
                self.leave_wheel(delta, notched);
            }
            return true;
        }
        self.input.gesture = Some((Some(node), now));
        if let Some(area) = self.frame_area(node) {
            let point = (self.input.point.0 - area.x, self.input.point.1 - area.y);
            self.pass_turn(node);
            self.order(node, Order::Command(Command::Wheel { point, delta, mods, notched }));
        }
        true
    }

    /// Passes a key on if the keyboard is in a frame. Returns whether it is.
    pub(super) fn key_in_frame(&mut self, key: &Key, mods: Mods, down: bool, paste: &Option<String>) -> bool {
        let Some(node) = self.input.focus.filter(|&f| self.frame(f).is_some()) else { return false };
        self.pass_turn(node);
        let (key, paste) = (key.clone(), paste.clone());
        let command = match self.input.hosted.take_html() {
            Some(html) => Command::Paste { key, mods, text: paste.unwrap_or_default(), html, files: std::mem::take(&mut self.input.hosted.files) },
            None => Command::Key { key, mods, down, paste },
        };
        self.order(node, Order::Command(command));
        true
    }

    /// The same for text that is being composed.
    pub(super) fn compose_in_frame(&mut self, text: &str, caret: Option<usize>, done: bool, acts: bool) -> bool {
        let Some(node) = self.input.focus.filter(|&f| self.frame(f).is_some()) else { return false };
        self.order(node, Order::Command(Command::Compose { text: text.to_owned(), caret, done, acts }));
        true
    }

    /// The keyboard has left `old`.
    pub(super) fn focus_left(&mut self, old: Option<NodeId>) {
        if let Some(old) = old {
            self.order(old, Order::Blur);
        }
    }

    /// Tab has moved the focus, and leads on into the frame if that has it now.
    pub(super) fn tab_into_frame(&mut self, back: bool) {
        // Else the number is not used up: the document keeps it.
        if let Some(node) = self.input.focus.filter(|&f| self.frame(f).is_some()) {
            self.gives = false;
            self.pass_turn(node);
            self.order(node, Order::Focus(back));
        }
    }

    // ----- the keyboard, as script moves it -----

    /// The host of the scripts says where the focus is now.
    pub(super) fn focus_told(&mut self, to: Option<NodeId>) {
        let by_script = to != self.input.wanted;
        self.focus_moved(to);
        // One that does not have the keyboard cannot give it away. The frame gets it with
        // this document then.
        let has = self.holds || !self.is_framed();
        self.gives = by_script && has && self.input.focus.is_some_and(|f| self.frame(f).is_some());
        // Else when the input is dealt with: script may go on.
        if self.turn == 0 {
            self.give_keyboard();
        }
    }

    /// The frame that script wants to have the keyboard, once.
    fn taker(&mut self) -> Option<NodeId> {
        let gives = std::mem::take(&mut self.gives);
        self.input.focus.filter(|&f| gives && self.frame(f).is_some())
    }

    /// Tells it so.
    pub(super) fn give_keyboard(&mut self) {
        if let Some(node) = self.taker() {
            self.order(node, Order::Take);
        }
    }

    /// Whether this document, which is in a frame, has the keyboard.
    pub(crate) fn hold_keyboard(&mut self, on: bool) {
        self.holds = on;
    }

    /// Script around the frame has given it to this document.
    pub(crate) fn take_keyboard(&mut self) {
        match self.input.focus.filter(|&f| self.frame(f).is_some()) {
            Some(node) => {
                self.pass_turn(node);
                self.order(node, Order::Take);
            }
            None => self.keep_turn(),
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
        self.services.borrow().frames.goal(name)
    }

    /// Has another document of the page replaced, if this one may do that.
    pub(super) fn lead(&mut self, id: u32, to: Navigation) {
        let own = {
            let services = self.services.borrow();
            let lead = Asker::of(&services).lead(Whom::Window(id), to, Step::New, false);
            lead.and_then(|l| services.frames.lead(l))
        };
        self.updates.extend(own.map(|(to, _)| Update::Navigate { to, new_tab: false, replace: false }));
    }

    /// Has the frame of this document show what script has made under a `blob:` URL.
    pub(super) fn lead_to_made(&mut self, url: Url, data: BlobData, referrer: Option<ReferrerPolicy>) {
        let to = self.navigation(url.clone(), None, referrer, false);
        let services = self.services.borrow();
        let lead = Asker::of(&services).lead(Whom::Window(services.frames.seat.me), to, Step::New, false);
        // Only for a frame, and the page is none.
        let _ = lead.and_then(|l| services.frames.lead(l.to_made(&services, url, data)));
    }

    /// Runs the script in an address that this document has, in the document that
    /// it leads to. The engine asks the policies of both, and whether they are of
    /// one origin.
    pub(super) fn run_code(&mut self, code: &Url, target: &str) {
        let goal = self.services.borrow().frames.known_goal(target);
        let id = match goal {
            Some(Goal::Here) => None,
            Some(Goal::Window(id)) => Some(id),
            // Nothing would be there that it could run in.
            Some(Goal::NewTab) | None => return,
        };
        if id.is_some_and(|id| !Asker::of(&self.services.borrow()).may_lead(Whom::Window(id), false)) {
            return;
        }
        if let Engine::Live(l) = &mut self.engine {
            l.run_code(id, code);
            self.after_script();
        }
    }

    pub(super) fn navigation(&self, to: Url, post: Option<FormBody>, referrer: Option<ReferrerPolicy>, form: bool) -> Navigation {
        let mut initiator = if form { self.security.as_form_initiator() } else { self.security.as_initiator() };
        initiator.url = self.url.clone();
        initiator.referrer_policy = referrer.unwrap_or(initiator.referrer_policy);
        Navigation { url: to.into(), post, initiator: Some(initiator), touched: self.services.borrow().just_touched(), ..Navigation::default() }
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

    pub(crate) fn is_laid(&self) -> bool {
        self.view.borrow().layout.is_some()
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
        let mut services = self.services.borrow_mut();
        services.touched = Some(now);
        services.acted = true;
        drop(services);
        if let Engine::Live(l) = &self.engine {
            l.js().user_activated();
        }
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
        self.keep_turn();
    }

    pub(crate) fn unfocus(&mut self) {
        self.set_focus(None);
        self.input.selection = None;
        self.update_listens();
    }

    /// Whether Tab has led out of it since the last call: the number of that key, and
    /// whether backwards.
    pub(crate) fn take_exit(&mut self) -> Option<(u64, bool)> {
        self.exit.take()
    }
}

/// Where `all` puts `area`, which the layout has at `own`.
fn aside(area: Rect, own: Rect, all: &Affine) -> (Rect, Option<Turn>) {
    let to = all.apply(Point::new(own.x, own.y));
    let (x, y) = (area.x + to.x - own.x, area.y + to.y - own.y);
    if ![x, y, all.a, all.b, all.c, all.d].iter().all(|v| v.is_finite()) {
        return (area, None);
    }
    (Rect::new(x, y, area.width, area.height), Turn::new([all.a, all.b, all.c, all.d]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_where_its_transforms_put_it() {
        // Scrolled by 5.
        let (own, area) = (Rect::new(10.0, 20.0, 300.0, 200.0), Rect::new(10.0, 15.0, 300.0, 200.0));
        assert_eq!(aside(area, own, &Affine::translate(-150.0, 5.0)), (Rect::new(-140.0, 20.0, 300.0, 200.0), None));
        let half = aside(area, own, &Affine::scale(0.5, 0.5));
        assert_eq!(half, (Rect::new(5.0, 5.0, 300.0, 200.0), Turn::new([0.5, 0.0, 0.0, 0.5])));
        assert_eq!(aside(area, own, &Affine::scale(f32::NAN, 1.0)), (area, None));
    }
}
