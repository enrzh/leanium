//! Scrolling that takes time or has an end: smooth scrolling, places to snap
//! to, and `scrollend`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use lean_dom::{Document, NodeId};
use lean_js::ScrollBehavior;
use lean_paint::Point;

use super::view::View;
use crate::places::Scrolls;

/// How long it takes, for a short and for a long way.
const LEAST: f32 = 0.2;
const MOST: f32 = 0.6;
/// Offsets of the page that the browser may still tell of.
const STEPS: usize = 60;
/// So long the browser may still say where the page was before.
const BEGINS: Duration = Duration::from_millis(250);
/// When nothing has moved for this long, the user is done with scrolling.
pub(super) const REST: Duration = Duration::from_millis(100);
/// Scrolling that has not ended; more than that is no user.
const ENDS: usize = 1000;
/// Places to snap to in both directions may each lead away from the other.
const SENT: u8 = 2;

/// Something that is scrolled bit by bit; the page for `None`.
struct Glide {
    node: Option<NodeId>,
    from: Point,
    to: Point,
    since: Instant,
    takes: Duration,
    /// How often it was sent on already, as it could not stay where it was.
    sent: u8,
}

/// Something that was scrolled, and is about to have been.
struct End {
    node: Option<NodeId>,
    /// Where it was before.
    from: Point,
    due: Instant,
    /// See [`Glide::sent`].
    sent: u8,
}

#[derive(Default)]
pub(super) struct Glides {
    /// Someone sees it.
    pub allowed: bool,
    all: Vec<Glide>,
    steps: VecDeque<(f32, f32)>,
    ends: Vec<End>,
}

impl Glides {
    pub fn new(allowed: bool) -> Glides {
        Glides { allowed, ..Glides::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// When scrolling has ended by itself, if there is any.
    pub fn due(&self) -> Option<Instant> {
        self.ends.iter().map(|e| e.due).min().filter(|_| self.allowed)
    }

    /// An element is gone.
    pub fn forget(&mut self, node: NodeId) {
        self.stop(Some(node));
        self.ends.retain(|e| e.node != Some(node));
    }

    fn moves(&self, node: Option<NodeId>) -> bool {
        self.all.iter().any(|g| g.node == node) || self.ends.iter().any(|e| e.node == node)
    }

    /// Something has moved, and has arrived at `due` if it does not move again.
    pub fn moved(&mut self, node: Option<NodeId>, from: Point, due: Instant) {
        let room = self.ends.len() < ENDS;
        match self.ends.iter_mut().find(|e| e.node == node) {
            Some(e) => (e.due, e.sent) = (due, 0),
            None if room => self.ends.push(End { node, from, due, sent: 0 }),
            None => {}
        }
    }

    fn stop(&mut self, node: Option<NodeId>) {
        self.all.retain(|g| g.node != node);
    }

    /// The browser says where the page is. Returns whether that only echoes a
    /// step; otherwise the user has scrolled, and that is that.
    pub fn is_echo(&mut self, x: f32, y: f32) -> bool {
        if self.all.iter().all(|g| g.node.is_some()) {
            return false;
        }
        let near = |at: (f32, f32)| (at.0 - x).abs() <= 1.0 && (at.1 - y).abs() <= 1.0;
        // It may not have heard of the first step yet, as when it takes in a new layout just then.
        let begins = |g: &Glide| g.node.is_none() && g.since.elapsed() < BEGINS && near((g.from.x, g.from.y));
        let echo = self.steps.iter().any(|s| near(*s)) || self.all.iter().any(begins);
        if !echo {
            self.stop(None);
        }
        echo
    }
}

impl View {
    fn offset(&self, node: Option<NodeId>) -> Point {
        match node {
            Some(node) => self.scrolls.get(&node).copied().unwrap_or_default(),
            None => Point::new(self.scroll.0, self.scroll.1),
        }
    }

    /// Whether an element, or the page, scrolls smoothly unless told otherwise.
    fn is_smooth(&self, doc: &Document, node: Option<NodeId>) -> bool {
        let style = node.or_else(|| doc.document_element()).and_then(|n| self.styles.as_ref()?.get(n));
        style.is_some_and(|s| s.scroll().scroll_behavior == lean_style::ScrollBehavior::Smooth)
    }

    /// Where something ends up that scrolls to a place, see `scroll-snap-type`.
    fn snapped(&self, node: Option<NodeId>, from: Point, to: Point) -> Point {
        self.layout.as_ref().map_or(to, |l| l.snap(node, from, to))
    }

    fn put(&mut self, node: Option<NodeId>, to: Point) {
        match node {
            Some(node) => self.scroll_element(node, to),
            None => self.scroll_page((to.x, to.y)),
        }
    }

    fn start(&mut self, node: Option<NodeId>, from: Point, to: Point, sent: u8) {
        let way = (to.x - from.x).hypot(to.y - from.y);
        let takes = Duration::from_secs_f32((way / 3000.0).clamp(LEAST, MOST));
        self.glides.all.push(Glide { node, from, to, since: Instant::now(), takes, sent });
    }

    /// Lets `f` scroll. What is to move smoothly goes back to where it was, and
    /// from there to the new place with the next frames.
    pub(super) fn scroll_how(&mut self, doc: &Document, how: ScrollBehavior, f: impl FnOnce(&mut View)) {
        let page_moved = self.page_moved;
        self.journal = Some(Vec::new());
        f(self);
        let mut moved = self.journal.take().unwrap_or_default();
        // The page comes last.
        moved.sort_unstable_by_key(|m| (m.0.is_none(), m.0));
        for (node, from, told) in moved {
            let at = self.offset(node);
            if at == from {
                continue;
            }
            self.glides.stop(node);
            let to = self.snapped(node, from, at);
            let smooth = match how {
                ScrollBehavior::Instant => false,
                ScrollBehavior::Smooth => true,
                ScrollBehavior::Auto => self.is_smooth(doc, node),
            };
            if !(smooth && self.glides.allowed) && to != from {
                if to != at {
                    self.put(node, to);
                }
                self.glides.moved(node, from, Instant::now());
                continue;
            }
            // As if nothing had happened.
            match node {
                Some(node) => drop(self.scroll_box(node, from)),
                None => {
                    (self.scroll, self.page_moved) = ((from.x, from.y), page_moved);
                    self.follow_scroll();
                }
            }
            if !told {
                self.scrolled.retain(|n| *n != node);
            }
            if to != from {
                self.start(node, from, to, 0);
            }
        }
    }

    /// What has a place to be at stays there in a new layout, or gets there.
    pub(super) fn snap_again(&mut self) {
        let Some(layout) = &self.layout else { return };
        let all: Vec<_> = layout.scroll_boxes().iter().map(|b| Some(b.node)).chain([None]).collect();
        for node in all {
            let at = self.offset(node);
            let to = self.snapped(node, at, at);
            if to != at && !self.glides.moves(node) {
                self.put(node, to);
                self.glides.moved(node, at, Instant::now());
            }
        }
    }

    /// What has come to rest since. Where the user has left it is not always a
    /// place where it may stay, so some of it moves on.
    pub(super) fn ended(&mut self, now: Instant) -> Vec<Option<NodeId>> {
        let mut out = Vec::new();
        for e in std::mem::take(&mut self.glides.ends) {
            if self.glides.all.iter().any(|g| g.node == e.node) {
                // It ends when that ends.
                continue;
            }
            if now < e.due {
                self.glides.ends.push(e);
                continue;
            }
            let at = self.offset(e.node);
            let to = self.snapped(e.node, e.from, at);
            if e.sent < SENT && (to.x - at.x).abs().max((to.y - at.y).abs()) > 0.5 {
                self.start(e.node, at, to, e.sent + 1);
            } else {
                out.push(e.node);
            }
        }
        out
    }

    /// Whether there is something to do or to tell with the next frame.
    pub(super) fn scrolls_on(&self) -> bool {
        !self.scrolled.is_empty() || !self.glides.is_empty() || self.glides.due().is_some_and(|t| t <= Instant::now())
    }

    /// The next step of all.
    pub(super) fn glide(&mut self, now: Instant) {
        for g in std::mem::take(&mut self.glides.all) {
            let t = (now.saturating_duration_since(g.since).as_secs_f32() / g.takes.as_secs_f32()).min(1.0);
            // Fast at first, and gently to the end.
            let part = 1.0 - (1.0 - t).powi(3);
            let at = |from: f32, to: f32| if t < 1.0 { from + (to - from) * part } else { to };
            let to = Point::new(at(g.from.x, g.to.x), at(g.from.y, g.to.y));
            match g.node {
                Some(node) => self.scroll_element(node, to),
                None => {
                    self.scroll_page((to.x, to.y));
                    self.glides.steps.push_back((to.x, to.y));
                    if self.glides.steps.len() > STEPS {
                        self.glides.steps.pop_front();
                    }
                }
            }
            if t < 1.0 {
                self.glides.all.push(g);
            } else {
                self.glides.moved(g.node, g.from, now);
                if let Some(e) = self.glides.ends.iter_mut().find(|e| e.node == g.node) {
                    e.sent = g.sent;
                }
            }
        }
    }
}
