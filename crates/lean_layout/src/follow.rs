//! Boxes that follow their anchors when something is scrolled.
//!
//! Layout puts them next to the anchor as far as that was scrolled then. After
//! that they are only moved, in the axes in which they are tied to it, until
//! they do not fit anymore and there are other places to try.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lean_paint::{Point, Rect};
use lean_style::{ComputedStyle, Overflow, PositionVisibility, Visibility};

use crate::boxes::{CLIP, NONE};
use crate::LayoutResult;

/// Boxes between an anchor and the containing block that count.
pub const LINKS: usize = 64;
/// So often it is looked whether something cuts off an anchor, each time that
/// something is scrolled. Later ones are seen.
const LOOKS: usize = 1 << 14;
/// Not for what rounding makes of it.
const SLACK: f32 = 0.02;

/// In [`Chain::near`]: the anchor stays where it is in the window.
const PINNED: u32 = NONE - 1;

const ZERO: Point = Point::new(0.0, 0.0);

fn add(a: Point, b: Point) -> Point {
    Point::new(a.x + b.x, a.y + b.y)
}

fn minus(a: Point, b: Point) -> Point {
    Point::new(a.x - b.x, a.y - b.y)
}

fn known(p: Point) -> Point {
    match p.x.is_finite() && p.y.is_finite() {
        true => p,
        false => ZERO,
    }
}

/// How things were scrolled, and where they went, before a layout.
#[derive(Clone, Default)]
pub struct Before {
    pub scrolled: HashMap<u32, Point>,
    pub page: Point,
    pub picks: Vec<Pick>,
}

impl Before {
    /// How far a node is scrolled, on the screen.
    pub fn scroll(&self, node: u32) -> Point {
        match node {
            0 => ZERO,
            _ => self.scrolled.get(&node).copied().map_or(ZERO, known),
        }
    }
}

/// A box that is not in the first of the places that were tried. It stays there
/// as long as it fits and has the same style.
#[derive(Clone)]
pub struct Pick {
    pub node: u32,
    pub style: Rc<ComputedStyle>,
    pub place: u8,
}

/// Something that an anchor is in, or the anchor itself.
#[derive(Clone, Copy)]
pub struct Link {
    pub id: u32,
    /// The place in [`Ties::follows`] of a box that may move by itself. For
    /// others that is [`NONE`]: they scroll or cut off what is in them.
    pub follow: u32,
}

/// What can move or hide an anchor within a containing block, from inside.
#[derive(Default)]
pub struct Chain {
    pub links: Vec<Link>,
    /// The nearest box that scrolls across and down.
    pub near: [u32; 2],
    /// The anchor moves with the window, not with the page.
    pub pinned: bool,
}

impl Chain {
    pub fn new() -> Self {
        Chain {
            near: [NONE; 2],
            ..Default::default()
        }
    }

    /// Takes note of a box with [`CLIP`].
    pub fn pass(&mut self, id: u32, st: &ComputedStyle) {
        self.links.push(Link { id, follow: NONE });
        let moves = |o| matches!(o, Overflow::Auto | Overflow::Hidden | Overflow::Scroll);
        let axes = [st.layout.overflow_x, st.layout.overflow_y];
        for (near, o) in self.near.iter_mut().zip(axes) {
            if *near == NONE && moves(o) {
                *near = id;
            }
        }
    }

    pub fn pin(&mut self) {
        self.pinned = true;
        for near in self.near.iter_mut().filter(|n| **n == NONE) {
            *near = PINNED;
        }
    }

    /// How far the anchor is moved on the screen by what is scrolled.
    pub fn drift(&self, page: f32, at: Point, scroll: impl Fn(u32) -> Point) -> Point {
        let mut out = Point::new(at.x * page, at.y * page);
        for l in self.links.iter().filter(|l| l.follow == NONE) {
            out = minus(out, scroll(l.id));
        }
        known(out)
    }
}

/// How a box depends on its anchor and its containing block.
#[derive(Clone)]
pub struct Tie {
    /// The box that it follows, or [`NONE`].
    pub anchor: u32,
    pub chain: Rc<Chain>,
    /// The containing block.
    pub holder: u32,
    /// It moves with the window.
    pub pinned: bool,
    /// How much of what the page is scrolled by the anchor moves by.
    pub page: f32,
    /// Whether it follows across and down, in its own space.
    pub axes: [bool; 2],
    /// Where its margins may be at most, in the frame of the box: top, right,
    /// bottom and left. Infinite at an anchor.
    pub limits: [f32; 4],
    /// The drift that layout knew of.
    pub then: Point,
    /// It asks for an anchor that is not there.
    pub lost: bool,
    pub visibility: PositionVisibility,
}

impl Tie {
    /// Whether the box may ever move by itself.
    fn moves(&self) -> bool {
        let drifts = self.page != 0.0 || !self.chain.links.is_empty();
        self.axes != [false; 2] && drifts
    }

    /// Whether the edges of a margin box, in the order of the limits, are
    /// within them; `by` is how far the containing block is scrolled.
    pub fn holds(&self, edges: [f32; 4], by: Point) -> bool {
        let [top, right, bottom, left] = self.limits;
        edges[0] - by.y - top >= -SLACK
            && right - (edges[1] - by.x) >= -SLACK
            && bottom - (edges[2] - by.y) >= -SLACK
            && edges[3] - by.x - left >= -SLACK
    }
}

#[derive(Clone)]
pub struct Follow {
    pub id: u32,
    pub tie: Tie,
    /// There are other places.
    pub tries: bool,
    /// How far it was moved since the layout, in its own space.
    pub moved: Point,
    /// Its margins, as in [`Tie::limits`].
    pub margins: [f32; 4],
    /// How far its containing block was scrolled when it was looked at last.
    pub seen: Point,
}

/// All about boxes with anchors that matters after layout.
#[derive(Clone, Default)]
pub struct Ties {
    /// In the order in which they were placed: anchors come first.
    pub follows: Vec<Follow>,
    /// Those that may move, sorted.
    pub movers: Vec<u32>,
    /// Boxes that do not show because of `position-visibility`, sorted.
    pub unseen: Vec<u32>,
    pub picks: Vec<Pick>,
}

impl Ties {
    /// Adds a box that was just placed, and returns where it is; [`NONE`] if
    /// nothing of it can change.
    pub fn add(&mut self, id: u32, tie: Tie, margins: [f32; 4], tries: bool) -> u32 {
        let hides = tie.anchor != NONE && tie.visibility.needs_visible_anchor();
        let hides = hides || tie.lost || tie.visibility.needs_room();
        let moves = tie.moves();
        if !moves && !hides && !tries {
            return NONE;
        }
        if moves {
            self.movers.push(id);
        }
        self.follows.push(Follow {
            id,
            tie,
            tries,
            moved: ZERO,
            margins,
            seen: ZERO,
        });
        self.follows.len() as u32 - 1
    }

    pub fn memory(&self) -> usize {
        let links = |f: &Follow| {
            let c = &f.tie.chain;
            (size_of::<Chain>() + c.links.capacity() * size_of::<Link>()) / Rc::strong_count(c)
        };
        self.follows.capacity() * size_of::<Follow>()
            + self.follows.iter().map(links).sum::<usize>()
            + (self.movers.capacity() + self.unseen.capacity()) * 4
            + self.picks.capacity() * size_of::<Pick>()
    }
}

impl LayoutResult {
    /// Tells how far the page itself is scrolled. Boxes that are fixed in the
    /// window but have an anchor on the page follow that, as those do that are
    /// the other way round. Costs nothing if there are none.
    ///
    /// Returns whether any box moved, appeared or went away; then lists that
    /// were recorded before show it at the wrong place, those of fixed boxes
    /// included. Kept by [`update`](Self::update), but not by a new layout.
    pub fn scroll_page(&mut self, offset: Point) -> bool {
        let offset = known(offset);
        if offset == self.page_scroll {
            return false;
        }
        self.page_scroll = offset;
        self.follow(true)
    }

    /// Whether [`update`](Self::update) has something to do even without a
    /// change: a box does not fit anymore since something was scrolled, and
    /// has other places to go to.
    pub fn wants_update(&self) -> bool {
        self.stale
    }

    /// Moves what follows its anchor to where that is. `later` if that is not
    /// part of a layout. Returns whether anything looks different.
    pub(crate) fn follow(&mut self, later: bool) -> bool {
        if self.tree.ties.follows.is_empty() {
            return false;
        }
        let mut follows = std::mem::take(&mut self.tree.ties.follows);
        let mut unseen: HashSet<u32> = HashSet::new();
        let mut any = false;
        let mut looks = LOOKS;
        for i in 0..follows.len() {
            let (before, rest) = follows.split_at_mut(i);
            let Some(f) = rest.first_mut() else { break };
            let tie = &f.tie;
            let turn = self.turn_around(f.id);
            if tie.moves() {
                let now = tie
                    .chain
                    .drift(tie.page, self.page_scroll, |id| self.screen_scroll(id));
                let mut by = minus(now, tie.then);
                for l in &tie.chain.links {
                    if let Some(o) = before.get(l.follow as usize) {
                        by = add(by, self.turn_around(o.id).matrix().apply(o.moved));
                    }
                }
                let by = known(turn.back().apply(by));
                let by = Point::new(
                    if tie.axes[0] { by.x } else { 0.0 },
                    if tie.axes[1] { by.y } else { 0.0 },
                );
                let d = minus(by, f.moved);
                if d != ZERO {
                    let b = self.tree.m(f.id);
                    (b.x, b.y) = (b.x + d.x, b.y + d.y);
                    any = true;
                }
                f.moved = by;
            }
            let mut hidden = tie.lost;
            if f.tries || tie.visibility.needs_room() {
                let scroll = match tie.holder {
                    NONE if tie.pinned => ZERO,
                    NONE => self.page_scroll,
                    h => self.screen_scroll(h),
                };
                let scroll = turn.back().apply(scroll);
                let b = self.tree.b(f.id);
                let m = f.margins;
                let edges = [b.y - m[0], b.x + b.w + m[1], b.y + b.h + m[2], b.x - m[3]];
                let fits = tie.holds(edges, scroll);
                let same = f.seen == add(scroll, f.moved);
                f.seen = add(scroll, f.moved);
                self.stale |= later && f.tries && !fits && !same;
                hidden |= tie.visibility.needs_room() && !fits;
            }
            hidden = hidden
                || tie.visibility.needs_visible_anchor()
                    && !self.is_anchor_seen(tie, &unseen, &mut looks);
            if hidden {
                unseen.insert(f.id);
            }
        }
        let mut unseen: Vec<u32> = unseen.into_iter().collect();
        unseen.sort_unstable();
        any |= unseen != self.tree.ties.unseen;
        self.tree.ties.unseen = unseen;
        self.tree.ties.follows = follows;
        any
    }

    /// How far a box is scrolled, on the screen.
    fn screen_scroll(&self, id: u32) -> Point {
        if self.scrolled.is_empty() {
            return ZERO;
        }
        self.turn_around(id).matrix().apply(self.scroll_of(id))
    }

    /// Whether anything of the anchor shows in the boxes around it, up to the
    /// containing block of the box that follows it.
    fn is_anchor_seen(&self, tie: &Tie, unseen: &HashSet<u32>, looks: &mut usize) -> bool {
        if tie.anchor == NONE {
            return true;
        }
        let style = |id: u32| &self.styles[self.tree.b(id).style as usize];
        if style(tie.anchor).text.visibility != Visibility::Visible {
            return false;
        }
        let mut seen: Option<Rect> = None;
        for l in &tie.chain.links {
            if l.follow != NONE {
                if unseen.contains(&l.id) {
                    return false;
                }
                continue;
            }
            // Those that show more than that are not looked at.
            if !self.tree.b(l.id).has(CLIP) || crate::looks::shown(style(l.id)).is_some() {
                continue;
            }
            if *looks == 0 {
                return true;
            }
            *looks -= 1;
            let r = seen.unwrap_or_else(|| {
                let b = self.tree.b(tie.anchor);
                self.on_page(tie.anchor, Rect::new(0.0, 0.0, b.w, b.h), true)
            });
            let port = self.on_page(l.id, self.port(l.id), true);
            let (x, y) = (r.x.max(port.x), r.y.max(port.y));
            let w = r.right().min(port.right()) - x;
            let h = r.bottom().min(port.bottom()) - y;
            if w < 0.0 || h < 0.0 || w == 0.0 && r.width > 0.0 || h == 0.0 && r.height > 0.0 {
                return false;
            }
            seen = Some(Rect::new(x, y, w, h));
        }
        true
    }

    /// Whether an element does not show because of `position-visibility`.
    #[cfg(test)]
    pub(crate) fn is_unseen(&self, node: lean_dom::NodeId) -> bool {
        let is = |id: &u32| self.tree.b(*id).node == node.index() as u32;
        self.tree.ties.unseen.iter().any(is)
    }
}
