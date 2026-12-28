//! CSS animations and transitions.
//!
//! `lean_style` knows what moves and when; this gives it the time, once per
//! frame, and asks when the next frame is worth it. A page without anything
//! that moves where somebody sees it is not woken.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, NodeId};
use lean_js::DomView;
use lean_layout::Change;
use lean_paint::Rect;
use lean_style::{AnimatedPart, AnimationEvent, Damage, RestyleResult, StyleContext, StyleMap, Tick};

use super::layers::{style_of, Layers};
use super::play::room_around;
use super::view::{bring_up, View};
use super::{Engine, PageSession, Probe};
use crate::clock::Clock;
use crate::incremental::for_layout;
use crate::places::{shift, Places};
use crate::shadow::{around, Sheets};
use crate::timelines::Scopes;
use crate::web_moves::Scripted;

/// Between two frames, the time stands still for scripts. If no frame has come
/// for this long, none is on its way.
const STILL: Duration = Duration::from_millis(50);
/// Shadows and outlines reach this far beyond a box.
const EDGE: f32 = 100.0;
/// Events that nobody has collected.
const MAX_EVENTS: usize = 10_000;

/// Where an element was laid out, transforms aside.
#[derive(Clone, Copy)]
pub(super) struct Spot {
    /// The node whose box it is: the element, or what is around it.
    pub node: NodeId,
    pub rect: Rect,
    fixed: bool,
    /// The next one around it that is transformed.
    carrier: Option<NodeId>,
}

pub(super) struct Moves {
    /// The time is 0 here.
    began: Instant,
    /// What the time in the context stands for.
    at: Instant,
    /// Without it, nothing moves.
    pub(super) is_on: bool,
    /// A frame is being made: the time stays until it is ready.
    in_frame: bool,
    /// So it does until the script that has looked at something is done.
    is_told: bool,
    tick: Tick,
    /// Transforms can change intersections without moving layout boxes.
    pub(super) transformed: u64,
    /// What scripts have not heard of yet.
    events: Vec<AnimationEvent>,
    /// When something moves next, for this layout and offset. `None` if that
    /// has to be asked.
    next: Cell<Option<(Place, Option<Instant>)>>,
    /// Elements that keep the style they have, as nobody sees them move.
    unseen: RefCell<HashSet<NodeId>>,
    /// The time for which everything is right, those included.
    whole: Option<f64>,
    /// Those of a layout, by the count of [`View::geometry`].
    spots: RefCell<(u64, HashMap<NodeId, Option<Spot>>)>,
    /// Where the page was when what goes along with scrolling was last moved.
    driven: Option<Place>,
    /// `animationiteration` is listened to.
    iterates: bool,
    /// What scripts have to do with it.
    web: Scripted,
    pub layers: Layers,
}

type Place = (u64, (f32, f32));

impl Moves {
    pub fn new(is_on: bool) -> Moves {
        let now = Instant::now();
        Moves {
            began: now,
            at: now,
            is_on,
            in_frame: false,
            is_told: false,
            tick: Tick::default(),
            transformed: 0,
            events: Vec::new(),
            next: Cell::new(None),
            unseen: RefCell::default(),
            whole: None,
            spots: RefCell::default(),
            driven: None,
            iterates: false,
            web: Scripted::default(),
            layers: Layers::default(),
        }
    }

    /// The clock of the scripts of the page.
    pub fn follow_clock(&mut self, clock: Clock) {
        self.web = Scripted::new(self.time(clock.started()));
    }

    /// Script asks for animations. Returns whether they do anything here.
    pub fn is_asked(&mut self) -> bool {
        self.web.is_on = self.is_on;
        self.is_on
    }

    /// The styles are others now.
    pub fn changed(&self) {
        self.next.set(None);
    }

    fn time(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.began).as_secs_f64() * 1000.0
    }

    fn moment(&self, time: f64) -> Instant {
        // Rounded up, so that the time has come by then.
        // What is further away than a clock can tell comes in a hundred years.
        const NEVER: Duration = Duration::from_secs(1 << 32);
        let after = Duration::try_from_secs_f64(time.max(0.0) / 1000.0).unwrap_or(NEVER).min(NEVER);
        self.began + after + Duration::from_nanos(1000)
    }
}

impl View {
    /// Goes to the time of a new frame.
    fn begin_frame(&mut self, now: Instant) {
        let m = &mut self.moves;
        m.in_frame = true;
        if m.is_on {
            let time = m.time(now);
            (m.at, self.cx.now) = (now, Some(time));
            self.cx.between_frames = false;
            // What has begun since the last one starts now, all at once.
            if let Some(styles) = &mut self.styles {
                styles.begin_frame(time);
            }
        }
    }

    pub(super) fn end_frame(&mut self) {
        self.moves.in_frame = false;
        self.cx.between_frames = self.moves.is_on;
        self.moves.is_told = false;
    }

    pub(super) fn end_task(&mut self) {
        self.moves.is_told = false;
    }

    /// Has the time right for styles that begin to move now. It is that of the
    /// last frame if there was one just before.
    pub(super) fn keep_time(&mut self) {
        let now = Instant::now();
        let m = &mut self.moves;
        m.changed();
        if m.is_on && !m.in_frame && !m.is_told && (self.cx.now.is_none() || now > m.at + STILL) {
            (m.at, self.cx.now) = (now, Some(m.time(now)));
        }
        m.is_told = true;
    }

    /// Goes to the time that scripts have now, if they have asked for one.
    pub(super) fn go_to(&mut self, dom: &DomView) -> bool {
        let m = &mut self.moves;
        let Some(time) = dom.timeline().filter(|_| m.web.is_on) else { return false };
        let time = time + m.web.zero;
        m.is_told = true;
        if self.cx.now != Some(time) {
            (m.at, self.cx.now) = (m.moment(time), Some(time));
            m.changed();
        }
        true
    }

    /// Script does something to animations.
    pub(super) fn with_web<R>(&mut self, dom: Option<&DomView>, f: impl FnOnce(&mut Scripted, &mut StyleMap, &StyleContext) -> R) -> Option<R> {
        if let Some(dom) = dom {
            self.go_to(dom);
        }
        let m = &mut self.moves;
        m.whole = None;
        m.changed();
        Some(f(&mut m.web, self.styles.as_mut()?, &self.cx))
    }

    /// The same if it only looks.
    pub(super) fn ask_web<R>(&mut self, dom: &DomView, f: impl FnOnce(&mut Scripted, &mut StyleMap, &StyleContext) -> R) -> Option<R> {
        self.go_to(dom);
        Some(f(&mut self.moves.web, self.styles.as_mut()?, &self.cx))
    }

    /// Whether there is anything that moves, or script has just taken the last
    /// of it away.
    fn has_moves(&self) -> bool {
        let m = &self.moves;
        self.styles.as_ref().is_some_and(|s| s.has_animations() || m.web.is_on && m.whole.is_none())
    }

    /// When something moves next, where somebody sees it, or an animation has
    /// something to tell.
    fn moves_at(&self, doc: &Document) -> Option<Instant> {
        let m = &self.moves;
        let styles = self.styles.as_ref().filter(|_| m.is_on && self.has_moves())?;
        if self.is_undriven() {
            return Some(m.at);
        }
        let place = (self.geometry, self.scroll);
        if let Some((_, next)) = m.next.get().filter(|n| n.0 == place) {
            return next;
        }
        m.unseen.borrow_mut().clear();
        let next = styles.next_tick(&self.cx, &|node, damage| {
            // What needs layout can move others.
            let seen =
                damage >= Damage::Relayout || !doc.is_alive(node) || self.sees(doc, styles, node);
            if !seen {
                m.unseen.borrow_mut().insert(node);
            }
            seen
        });
        let next = next.map(|t| m.moment(t));
        m.next.set(Some((place, next)));
        next
    }

    /// Whether there may be animations that go along with scrolling, and are not where
    /// that is now.
    fn is_undriven(&self) -> bool {
        let Some(styles) = self.styles.as_ref().filter(|s| s.has_driven()) else { return false };
        let laid = self.layout.is_some() && self.fonts.is_some();
        laid && self.moves.is_on && (styles.is_newly_driven() || self.moves.driven != Some((self.geometry, self.scroll)))
    }

    /// Brings those where they belong. Returns whether one was elsewhere.
    fn drive(&mut self, doc: &Document) -> bool {
        if !self.is_undriven() {
            return false;
        }
        let (Some(styles), Some(layout), Some(fonts)) = (&mut self.styles, &self.layout, &self.fonts) else { return false };
        self.moves.driven = Some((self.geometry, self.scroll));
        let (index, scroll, start, scrolls) = (&self.index, self.scroll, self.start, &self.scrolls);
        let mut scopes = Scopes::default();
        let moved = styles.drive(|styles, node, line| {
            Places {
                doc,
                styles,
                layout,
                fonts,
                images: &lean_layout::NoImages,
                index,
                scroll,
                start,
                scrolls,
            }
            .along(node, line, &mut scopes)
        });
        self.moves.changed();
        moved
    }

    /// Whether an element that moves may be in the window. When in doubt, it is.
    fn sees(&self, doc: &Document, styles: &StyleMap, node: NodeId) -> bool {
        let Some(layout) = &self.layout else { return true };
        let Some(spot) = self.spot_of(doc, styles, node) else { return false };
        // Those of what is around it have it inside.
        let own = std::iter::once(node).chain(around(doc, node)).filter_map(|n| styles.get(n));
        let filtered: f32 = own.map(|s| room_around(s)).sum();
        let mut r = spot.rect;
        let size = self.viewport();
        let parts = [AnimatedPart::Before, AnimatedPart::After];
        // If only those that style sheets put there move, it is known where they are.
        let alone = !styles.is_animated(node, AnimatedPart::Element) && !styles.is_animated(node, AnimatedPart::Backdrop);
        let known = alone.then(|| self.parts_reach(styles, node, spot)).flatten();
        // Those inside, and those that style sheets put there, may stick out.
        let mut room = EDGE + filtered;
        if let Some(all) = known {
            r = all;
        } else if doc.children(node).any(|c| doc.is_element(c)) || styles.before(node).is_some() || styles.after(node).is_some() {
            room += size.width.max(size.height);
        }
        if known.is_some() {
            // That is all of it.
        } else if spot.node == node {
            let own = (r.width, r.height);
            // Wherever its transforms bring it.
            let Some(reach) = styles.reach(node, AnimatedPart::Element, own) else { return true };
            r = Rect::new(r.x + reach.left, r.y + reach.top, reach.right - reach.left, reach.bottom - reach.top);
            for part in parts {
                if style_of(styles, (node, part)).is_some() {
                    let Some(reach) = styles.reach(node, part, own) else { return true };
                    let far = [-reach.left, -reach.top, reach.right - own.0, reach.bottom - own.1];
                    room = far.into_iter().fold(room, f32::max);
                }
            }
        } else {
            // A part of a drawing: anywhere within or near it.
            room = room.max(size.width.max(size.height));
        }
        if let Some(outer) = spot.carrier {
            r = layout.transformed(outer, r, &mut self.index.borrow_mut());
        }
        if !spot.fixed {
            let (dx, dy) = self.stuck(node);
            (r.x, r.y) = (r.x + dx - self.scroll.0, r.y + dy - self.scroll.1);
        }
        r.right() > -room && r.bottom() > -room && r.x < size.width + room && r.y < size.height + room
    }

    /// All that the animated ones of `::before` and `::after` may touch. `None` if that
    /// is not known.
    fn parts_reach(&self, styles: &StyleMap, node: NodeId, spot: Spot) -> Option<Rect> {
        if styles.get(node).is_none_or(|s| s.is_transformed()) {
            return None;
        }
        let mut out: Option<Rect> = None;
        for part in [AnimatedPart::Before, AnimatedPart::After] {
            if !styles.is_animated(node, part) {
                continue;
            }
            let r = self.reach_of_part(styles, (node, part), spot)?;
            out = Some(out.map_or(r, |o| {
                let (x, y) = (o.x.min(r.x), o.y.min(r.y));
                Rect::new(x, y, o.right().max(r.right()) - x, o.bottom().max(r.bottom()) - y)
            }));
        }
        out
    }

    pub(super) fn spot_of(&self, doc: &Document, styles: &StyleMap, node: NodeId) -> Option<Spot> {
        let spots = &mut *self.moves.spots.borrow_mut();
        if spots.0 != self.geometry {
            *spots = (self.geometry, HashMap::new());
        }
        *spots.1.entry(node).or_insert_with(|| self.spot(doc, styles, node))
    }

    fn spot(&self, doc: &Document, styles: &StyleMap, node: NodeId) -> Option<Spot> {
        let layout = self.layout.as_ref()?;
        let index = &mut *self.index.borrow_mut();
        // Parts of drawings have no box, but the drawing has.
        let within = around(doc, node).take_while(|n| doc.is_element(*n));
        let mut out = std::iter::once(node).chain(within);
        let (node, rect) = out.find_map(|n| {
            let rect = layout.node_rect_with(n, index);
            // Anything else without a box shows nothing.
            let is_part = || doc.tag(n) != Some(a::SVG) && around(doc, n).any(|n| doc.tag(n) == Some(a::SVG));
            match rect {
                Some(r) => Some(Some((n, r))),
                None if is_part() => None,
                None => Some(None),
            }
        })??;
        let ((dx, dy), fixed) = shift(doc, styles, &self.scrolls, node);
        let carrier = around(doc, node).find(|n| styles.get(*n).is_some_and(|s| s.is_transformed()));
        Some(Spot { node, rect: Rect::new(rect.x - dx, rect.y - dy, rect.width, rect.height), fixed, carrier })
    }

    /// Moves everything on that is seen, or `all`. Returns what that means for
    /// the layout, `None` for a new one, and how many of the first changes can
    /// have brought new pictures. The styles have to be up to date.
    fn tick(&mut self, doc: &Document, sheets: Sheets, all: bool) -> Option<(Vec<Change>, Vec<Change>)> {
        let cx = self.cx.clone();
        let cx = sheets.dress(&cx, Some(&self.states));
        let m = &mut self.moves;
        let Some(styles) = &mut self.styles else { return Some(Default::default()) };
        let unseen = m.unseen.get_mut();
        m.whole = cx.now.filter(|_| all);
        styles.set_iteration_events(m.iterates);
        let is_seen = |n: NodeId, d: Damage| all || d >= Damage::Relayout || !unseen.contains(&n);
        styles.tick(doc, &cx, sheets.document, &[], &is_seen, &mut m.tick);
        m.changed();
        m.events.append(&mut m.tick.events);
        m.events.truncate(MAX_EVENTS);
        let result = RestyleResult { changed: std::mem::take(&mut m.tick.changed), full: m.tick.full, silent: m.tick.silent, ..Default::default() };
        let changes = for_layout(doc, styles, &[], &result, &[]);
        let layers = &mut m.layers;
        result.changed.iter().for_each(|c| layers.leave(c.0));
        // What the window has no picture of is painted again.
        let mut layout = self.layout.as_mut();
        let mut moved = Vec::new();
        let mut drawings = HashSet::new();
        if m.tick.composited.iter().any(|c| c.transform.is_some()) {
            m.transformed = m.transformed.wrapping_add(1);
        }
        for c in m.tick.composited.drain(..) {
            if layers.follow(&c, layout.as_deref_mut(), styles) {
                continue;
            }
            // The outer SVG's opacity and transform belong to its box.
            // Inside it they are part of the serialized picture.
            if let Some(svg) = doc
                .ancestors(c.node)
                .filter(|n| doc.tag(*n) == Some(a::SVG))
                .last()
            {
                if drawings.insert(svg) {
                    moved.push(Change::Content(svg));
                }
            } else {
                moved.push(Change::Style(c.node, Damage::Repaint));
            }
        }
        // Layer moves preserve box indices. A subsequent layout update
        // clears its own index, including any changed foreign content.
        Some((changes?, moved))
    }

    /// The same while scripts may look at it: the layout follows when it is
    /// asked for, or with the frame.
    fn tick_live(&mut self, doc: &Document, sheets: Sheets, all: bool) {
        let result = self.tick(doc, sheets, all);
        if result.as_ref().is_some_and(|(c, m)| c.is_empty() && m.is_empty()) {
            return;
        }
        self.layout_version = None;
        self.computed = true;
        let (all, changed) = match result {
            Some((changed, moved)) => (Some(changed.iter().chain(&moved).cloned().collect()), Some(changed)),
            None => (None, None),
        };
        self.look.add(doc, all);
        self.touched = match (self.touched.take(), changed) {
            (Some(mut all), Some(new)) if all.len() + new.len() < 4000 => {
                all.extend(new);
                Some(all)
            }
            _ => None,
        };
    }

    /// Observer geometry follows the target and its flat ancestors. Other
    /// offscreen paint cannot change these boxes. SVG parts can refer to
    /// other elements, and a script may have changed the animation clock.
    pub(super) fn observer_current(&self, dom: &DomView, node: NodeId) -> bool {
        if !self.observing
            || self.is_paused()
            || self.moves.web.is_on
            || self.style_version != Some(dom.version)
            || self.layout_version != Some(dom.version)
            || self.layout.is_none()
        {
            return false;
        }
        let unseen = self.moves.unseen.borrow();
        !unseen.is_empty()
            && !std::iter::once(node)
                .chain(around(dom.document, node))
                .any(|n| unseen.contains(&n) || dom.document.tag(n) == Some(a::SVG))
    }

    /// Script looks at styles: those that keep still because nobody sees them
    /// have to be right as well.
    pub(super) fn show_moves(&mut self, doc: &Document, sheets: Sheets) {
        self.tick_live(doc, sheets, true);
    }

    /// Whether [`show_moves`](Self::show_moves) has something to do: once for
    /// each script that looks, or whenever it has moved something itself.
    pub(super) fn hides_moves(&mut self, dom: &DomView) -> bool {
        if self.go_to(dom) {
            return self.moves.whole != self.cx.now && self.has_moves();
        }
        let m = &self.moves;
        let hides = self.is_paused() || !m.unseen.borrow().is_empty() || m.web.is_on && m.whole.is_none();
        if !hides || !self.has_moves() {
            return false;
        }
        self.keep_time();
        self.moves.whole != self.cx.now
    }
}

impl PageSession<'_> {
    /// When there is something to do for [`move_on`](Self::move_on).
    pub(super) fn moves_at(&self) -> Option<Instant> {
        if !self.visible || self.parked || self.frozen || self.is_gone() {
            return None;
        }
        let v = self.view.borrow();
        if v.is_paused() {
            return None;
        }
        if !v.moves.events.is_empty() {
            // Script has looked just when something ended, and has to hear of it.
            return Some(v.moves.at);
        }
        if !v.has_moves() {
            return None;
        }
        self.engine.doc(|doc| v.moves_at(doc))
    }

    pub(super) fn begin_frame(&mut self, now: Instant) {
        self.view.borrow_mut().begin_frame(now);
    }

    /// Moves what is animated to the time of this frame.
    pub(super) fn move_on(&mut self, now: Instant) {
        if self.moves_at().is_none_or(|t| t > now) || self.is_too_deep() {
            return;
        }
        if matches!(self.engine, Engine::Live(_)) && !self.view.borrow().look.is_kept() {
            // From here on, it is known what scripts do.
            if self.is_outdated() {
                self.refresh_now();
            }
            if !self.is_outdated() {
                self.version(Probe::Fresh);
            }
            self.view.borrow_mut().begin_frame(now);
        } else if matches!(self.engine, Engine::Still(_)) && self.pending.any() {
            // It is laid out in a moment, and moves with the next frame.
            return;
        }
        self.move_all();
    }

    /// A new layout has what goes along with scrolling in its place before anybody sees
    /// it. Returns whether something is to be laid out or painted again for that.
    pub(super) fn follow_layout(&mut self) -> bool {
        let rests = !self.visible || self.parked || self.frozen || self.is_gone();
        if rests || self.view.borrow().is_paused() || !self.view.borrow().is_undriven() || self.is_too_deep() {
            return false;
        }
        let before = {
            let v = &mut *self.view.borrow_mut();
            if !self.engine.doc(|doc| v.drive(doc)) {
                return false;
            }
            v.keep_time();
            v.generation
        };
        if matches!(self.engine, Engine::Live(_)) && !self.view.borrow().look.is_kept() {
            self.version(Probe::Fresh);
        }
        self.move_all();
        let v = self.view.borrow();
        v.computed || v.generation != before
    }

    fn move_all(&mut self) {
        {
            let services = &mut *self.services.borrow_mut();
            let v = &mut *self.view.borrow_mut();
            self.engine.view(|doc, dom: Option<&DomView>| {
                if let Some(dom) = dom {
                    bring_up(services, v, dom, false);
                } else if services.refresh_sheets(&v.cx, doc) {
                    services.follow_scopes(&v.cx, doc, None, None);
                }
                let defined = |n| dom.is_some_and(|v| v.is_defined(n));
                let sheets = services.sheets(&defined);
                v.drive(doc);
                // It may be others now that are seen.
                v.moves_at(doc);
                if dom.is_some() {
                    return v.tick_live(doc, sheets, false);
                }
                match v.tick(doc, sheets, false) {
                    Some((mut changes, moved)) => {
                        changes.extend(moved);
                        if !changes.is_empty() {
                            v.update(doc, sheets, &changes);
                        }
                    }
                    None => v.lay_out(doc, sheets),
                }
            });
        }
    }

    /// Tells scripts what has happened to animations, and those that have some
    /// of their own that there is a new frame.
    pub(super) fn tell_moves(&mut self) {
        let (time, events) = {
            let v = &mut *self.view.borrow_mut();
            let m = &mut v.moves;
            if m.events.is_empty() && !m.web.is_on {
                return;
            }
            let events = m.web.events(v.styles.as_ref(), &v.cx, std::mem::take(&mut m.events));
            if events.is_empty() && !m.web.is_on {
                return;
            }
            (v.cx.now.unwrap_or(0.0) - m.web.zero, events)
        };
        self.stir(|js| js.deliver_animations(time, &events));
    }

    /// Scripts have run and may listen to something else.
    pub(super) fn follow_iterations(&mut self) {
        if !self.view.borrow().styles.as_ref().is_some_and(StyleMap::has_animations) {
            return;
        }
        let on = self.heard(&["animationiteration"]);
        let v = &mut *self.view.borrow_mut();
        if std::mem::replace(&mut v.moves.iterates, on) != on {
            if let Some(s) = &mut v.styles {
                s.set_iteration_events(on);
            }
            v.moves.changed();
        }
    }
}
