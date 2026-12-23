//! Smooth scrolling that a script has asked for.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use lean_dom::NodeId;
use lean_paint::Point;

use super::view::View;
use crate::places::Scrolls;

/// How long it takes, for a short and for a long way.
const LEAST: f32 = 0.2;
const MOST: f32 = 0.6;
/// Offsets of the page that the browser may still tell of.
const STEPS: usize = 60;

/// Something that is scrolled bit by bit; the page for `None`.
struct Glide {
    node: Option<NodeId>,
    from: Point,
    to: Point,
    since: Instant,
    takes: Duration,
}

#[derive(Default)]
pub(super) struct Glides {
    /// Someone sees it.
    pub allowed: bool,
    all: Vec<Glide>,
    steps: VecDeque<(f32, f32)>,
}

impl Glides {
    pub fn new(allowed: bool) -> Glides {
        Glides { allowed, ..Glides::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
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
        let echo = self.steps.iter().any(|s| (s.0 - x).abs() <= 1.0 && (s.1 - y).abs() <= 1.0);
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

    /// Lets `f` scroll. If it is to be `smooth`, everything goes back to where
    /// it was, and from there to the new place with the next frames.
    pub(super) fn scroll_how(&mut self, smooth: bool, f: impl FnOnce(&mut View)) {
        let smooth = smooth && self.glides.allowed;
        if !smooth && self.glides.is_empty() {
            return f(self);
        }
        let before = (self.scroll, self.scrolls.clone(), self.scrolled.clone(), self.page_moved);
        f(self);
        let mut moved: Vec<Option<NodeId>> = Vec::new();
        moved.extend(self.scrolls.keys().chain(before.1.keys()).copied().map(Some));
        moved.sort_unstable();
        moved.dedup();
        moved.push(None);
        for node in moved {
            let from = match node {
                Some(node) => before.1.get(&node).copied().unwrap_or_default(),
                None => Point::new(before.0 .0, before.0 .1),
            };
            let to = self.offset(node);
            if to == from {
                continue;
            }
            self.glides.stop(node);
            if smooth {
                match node {
                    Some(node) => drop(self.scroll_box(node, from)),
                    None => self.scroll = before.0,
                }
                let way = (to.x - from.x).hypot(to.y - from.y);
                let takes = Duration::from_secs_f32((way / 3000.0).clamp(LEAST, MOST));
                self.glides.all.push(Glide { node, from, to, since: Instant::now(), takes });
            }
        }
        if smooth {
            (self.scrolled, self.page_moved) = (before.2, before.3);
        }
    }

    /// Whether there is something to do or to tell with the next frame.
    pub(super) fn scrolls_on(&self) -> bool {
        !self.scrolled.is_empty() || !self.glides.is_empty()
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
            }
        }
    }
}
