//! Boxes that are placed by others, their anchors (CSS Anchor Positioning 1).
//!
//! On a page with any of them, everything but the absolutely positioned boxes
//! is laid out as always. Those then come in rounds: a box waits until its
//! anchors have their places, gets a style of its own with lengths where it
//! had asked for some of an anchor, and is laid out like any other. Most pages
//! need one round, and one more for each box that is the anchor of the next.
//!
//! A box with `position-try-fallbacks` is laid out in one place after the other
//! until it fits.
//!
//! Anchors are where they are seen when the layout happens, as far as things
//! were scrolled by then. What goes on after that is in `follow.rs`.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_paint::{FontContext, Point, Rect};
use lean_style::{
    Align, AnchorFn, AnchorPart, AnchorRoom, AnchorScope, AnchorSide, AnchorSize, AreaSpan,
    BoxStyle, ComputedStyle, LengthOrAuto, LengthPercentage, Lines, Position, PositionAnchor,
    PositionTryOrder, PropertyId, TryFlip, TryOption, TryPlace, MAX_TRY_PLACES,
};

use crate::abs::Area;
use crate::boxes::*;
use crate::engine::{finite, Engine, Memory};
use crate::follow::{Before, Chain, Link, Pick, Tie, LINKS};
use crate::turn::{map_style, Turn};
use crate::LayoutResult;

/// Containing blocks between an anchor and that of the box that asks.
const LEVELS: usize = 64;
/// Rounds. Longer chains of anchors are as if the rest had none.
const ROUNDS: usize = 64;
/// Names on a page; those after them mean nothing.
const NAMES: usize = 1 << 20;
/// Whatever is looked at or compared, on a whole page. After that there are no
/// anchors, which no page gets to that is meant to be read.
const STEPS: usize = 1 << 25;
/// Answers that are kept, of each kind. All others are found out again.
const KNOWN: usize = 1 << 20;
/// Boxes in all of [`Plan::rows`].
const ENTRIES: usize = 1 << 22;

/// Boxes that are in the flow have no anchors: what stands in for them.
pub fn forget_in_flow(styles: &mut [Rc<ComputedStyle>]) {
    for s in styles {
        let out = matches!(s.layout.position, Position::Absolute | Position::Fixed);
        if !out && s.has_anchor_functions() {
            let mut left = usize::MAX;
            *s = Rc::new(s.with_anchors(None, &mut left, &mut |_, _| None));
        }
    }
}

/// Lays out the absolutely positioned boxes of a page.
pub fn settle(
    page: &mut LayoutResult,
    doc: &Document,
    fonts: &FontContext,
    mut memory: Memory,
    before: &Before,
) -> Memory {
    let mut plan = Plan::new(doc, &page.tree, &page.styles, before);
    let mut round = Round::default();
    let mut dropped = Vec::new();
    loop {
        let next = {
            let mut en = Engine::new(
                &mut page.tree,
                &page.styles,
                page.texts.get_mut(),
                fonts,
                page.viewport,
                doc.quirks_mode(),
            );
            en.memory = memory;
            for (i, tries) in std::mem::take(&mut round.boxes) {
                plan.follows[i] = place(&mut en, i, tries, &mut dropped);
                plan.state[i] = State::Placed;
            }
            let next = plan.next(&en);
            memory = std::mem::take(&mut en.memory);
            next
        };
        // What the places that were tried in vain asked for is not needed.
        for i in dropped.drain(..) {
            page.styles[i as usize] = page.styles[0].clone();
        }
        round = next;
        if round.boxes.is_empty() {
            page.tree.ties.movers.sort_unstable();
            return memory;
        }
        for t in round.boxes.iter_mut().flat_map(|b| &mut b.1) {
            t.number = page.styles.len() as u32;
            page.styles.push(t.style.clone());
        }
    }
}

/// Lays out a box where it fits, or else in the first of these places. The
/// numbers of the styles for the others go to `dropped`. Returns where the box
/// is in [`Ties::follows`](crate::follow::Ties::follows).
fn place(en: &mut Engine, i: usize, mut tries: Vec<Try>, dropped: &mut Vec<u32>) -> u32 {
    let id = en.t.abs[i].id;
    if tries.is_empty() {
        en.layout_out(i);
        return NONE;
    }
    let style = en.styles[en.t.b(id).style as usize].clone();
    let at = (en.t.b(id).x, en.t.b(id).y);
    let mut lay_out = |t: &Try, again: bool| {
        if again {
            en.memory.forget(id);
        }
        let b = en.t.m(id);
        (b.x, b.y) = at;
        b.style = t.number;
        if let Some(area) = &t.area {
            en.areas.insert(id, area.clone());
        }
        en.layout_out(i);
        tries.len() == 1 || t.fits(en, id)
    };
    let mut good = None;
    for (k, t) in tries.iter().enumerate() {
        if lay_out(t, k > 0) {
            good = Some(k);
            break;
        }
    }
    let good = good.unwrap_or_else(|| {
        lay_out(&tries[0], true);
        0
    });
    let several = tries.len() > 1;
    let t = tries.swap_remove(good);
    dropped.extend(tries.iter().map(|t| t.number));
    let node = en.t.b(id).node;
    if t.place != 0 && node != 0 {
        en.t.ties.picks.push(Pick {
            node,
            style,
            place: t.place,
        });
    }
    let margins = en.margins(id, t.room.width);
    en.t.ties.add(id, t.tie, margins, several)
}

/// Boxes that can be laid out next.
#[derive(Default)]
struct Round {
    /// Places in `Tree::abs`, in their order, and where they may go; nothing
    /// for those that have nothing to do with anchors.
    boxes: Vec<(usize, Vec<Try>)>,
}

/// A place that a box may go to.
struct Try {
    style: Rc<ComputedStyle>,
    /// That of the style, once it is one of the page.
    number: u32,
    /// The containing block, if there is a `position-area`.
    area: Option<Area>,
    room: Rect,
    /// The insets from that, with `auto` as zero: top, right, bottom, left.
    insets: [f32; 4],
    /// Which one it is: 0 is that without any `position-try-fallbacks`.
    place: u8,
    tie: Tie,
    /// How far the containing block is scrolled, in the space of the box.
    scroll: Point,
}

impl Try {
    /// Whether the margin box is within the insets, after layout.
    fn fits(&self, en: &Engine, id: u32) -> bool {
        let (b, m, r) = (en.t.b(id), en.margins(id, self.room.width), &self.room);
        let edges = [
            b.y - m[TOP] - r.y,
            r.right() - (b.x + b.w + m[RIGHT]),
            r.bottom() - (b.y + b.h + m[BOTTOM]),
            b.x - m[LEFT] - r.x,
        ];
        // Not for what rounding makes of it. The other sides do not depend on
        // the anchor.
        let tied = edges.into_iter().zip(self.insets).zip(self.tie.limits);
        let inside =
            |((edge, inset), limit): ((f32, f32), f32)| limit.is_finite() || edge - inset >= -0.02;
        let edges = [
            b.y - m[TOP],
            b.x + b.w + m[RIGHT],
            b.y + b.h + m[BOTTOM],
            b.x - m[LEFT],
        ];
        tied.into_iter().all(inside) && self.tie.holds(edges, self.scroll)
    }

    /// How much there is between the insets, for `position-try-order`.
    fn size(&self, order: PositionTryOrder, container: Lines, turn: Turn) -> f32 {
        let [top, right, bottom, left] = self.insets;
        // What is seen of the containing block counts.
        let by = |side: usize, v: f32| match self.tie.limits[side].is_finite() {
            true => v,
            false => 0.0,
        };
        let (x, y) = (self.scroll.x, self.scroll.y);
        let (w, h) = (
            self.room.width - left - right + by(RIGHT, x) - by(LEFT, x),
            self.room.height - top - bottom + by(BOTTOM, y) - by(TOP, y),
        );
        let (w, h) = if turn == Turn::None { (w, h) } else { (h, w) };
        let across = container.is_horizontal();
        match order {
            PositionTryOrder::Normal => 0.0,
            PositionTryOrder::MostWidth => w,
            PositionTryOrder::MostHeight => h,
            PositionTryOrder::MostInlineSize if across => w,
            PositionTryOrder::MostBlockSize if !across => w,
            _ => h,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Open,
    /// In this round.
    Next,
    Placed,
}

/// What has to be known of a box.
#[derive(Clone, Copy)]
struct Place {
    /// The number in the order of the tree, and that of the last box inside.
    /// Boxes of the top layer come after all others there.
    first: u32,
    last: u32,
    /// Where the nearest absolutely positioned box is in `Tree::abs`, this one
    /// included.
    out: u32,
    /// The nearest box with an `anchor-scope`, this one included.
    scope: u32,
    /// Where what it is in is in the top layer, from 1 on, or 0.
    level: u32,
}

const NOWHERE: Place = Place {
    first: 0,
    last: 0,
    out: NONE,
    scope: NONE,
    level: 0,
};

/// The names in styles, as numbers. A name means something only in the tree
/// that it is in, the document or a shadow tree, so each has its own.
#[derive(Default)]
struct Words {
    all: HashMap<(u32, Rc<str>), u32>,
    /// By tree and style.
    names: HashMap<(u32, u32), Rc<[u32]>>,
    /// The same for `anchor-scope`, sorted.
    scopes: HashMap<(u32, u32), Rc<[u32]>>,
}

impl Words {
    fn number(&mut self, tree: u32, name: &Rc<str>) -> u32 {
        let next = self.all.len() as u32;
        *self.all.entry((tree, name.clone())).or_insert(next)
    }

    fn numbers(&mut self, tree: u32, names: &[Rc<str>]) -> Rc<[u32]> {
        names.iter().map(|n| self.number(tree, n)).collect()
    }
}

/// The boxes with a name that a containing block has to offer.
struct Row {
    /// Those are after so many others with the name.
    from: usize,
    /// For each box the smallest [`Plan::rank`] of it and those after it.
    least: Vec<u64>,
}

/// The rank of a box in the flow of the containing block: it always has its
/// place.
const EARLY: u64 = 0;
/// That of one that is not in there.
const NEVER: u64 = u64::MAX;

struct Plan<'d> {
    before: &'d Before,
    picks: HashMap<u32, &'d Pick>,
    /// Where boxes that were placed are in `Ties::follows`, by their places in
    /// `Tree::abs`.
    follows: Vec<u32>,
    /// What is between an anchor and a containing block.
    chains: HashMap<(u32, u32), Rc<Chain>>,
    /// If there are shadow trees.
    doc: Option<&'d Document>,
    trees: HashMap<NodeId, u32>,
    places: Vec<Place>,
    /// The boxes in the top layer: which one their element is in, and the
    /// level.
    tops: HashMap<u32, (u32, u32)>,
    words: Words,
    /// By the element that a name ends at, and the name: boxes in the order of
    /// the tree.
    names: HashMap<(u32, u32), Vec<u32>>,
    /// Where a name ends, by the nearest element with a scope.
    ends: HashMap<(u32, u32), u32>,
    /// By the containing block and what `names` goes by.
    rows: HashMap<(u32, u32, u32), Row>,
    entries: usize,
    /// See [`Engine::holder`], by the place in `Tree::abs`, once it is known.
    holders: Vec<Option<u32>>,
    state: Vec<State>,
    /// The box that one waits for, both by their places in `Tree::abs`.
    waits: Vec<u32>,
    /// All before this one are placed.
    from: usize,
    rounds: usize,
    /// How many of the [`STEPS`] are left.
    left: usize,
    /// Fallback styles and geometry held until the round can be laid out.
    alternatives: usize,
}

impl<'d> Plan<'d> {
    fn new(doc: &'d Document, t: &Tree, styles: &[Rc<ComputedStyle>], before: &'d Before) -> Self {
        let mut plan = Plan {
            before,
            picks: before.picks.iter().map(|p| (p.node, p)).collect(),
            follows: vec![NONE; t.abs.len()],
            chains: HashMap::new(),
            doc: Some(doc).filter(|d| d.has_shadow_roots()),
            trees: HashMap::new(),
            places: vec![NOWHERE; t.boxes.len()],
            tops: HashMap::new(),
            words: Words::default(),
            names: HashMap::new(),
            ends: HashMap::new(),
            rows: HashMap::new(),
            entries: 0,
            holders: vec![None; t.abs.len()],
            state: vec![State::Open; t.abs.len()],
            waits: vec![NONE; t.abs.len()],
            from: 0,
            rounds: 0,
            left: STEPS,
            alternatives: 1 << 16,
        };
        for (i, a) in t.abs.iter().enumerate() {
            plan.places[a.id as usize].out = i as u32;
        }
        for (k, top) in t.tops.iter().enumerate() {
            let level = k as u32 + 1;
            plan.tops.insert(top.id, (top.from, level));
            if top.behind != NONE {
                // A pseudo-element of the other one.
                plan.tops.insert(top.behind, (top.id, level));
            }
        }
        // What an element is in has its box before the one of the element, so
        // in this order each of them is known when it is needed.
        let mut kids: Vec<u32> = t.children(0).collect();
        kids.sort_by_key(|k| match plan.tops.contains_key(k) {
            true => (true, *k),
            false => (false, 0),
        });
        let mut kids = kids.into_iter();
        // A link to a box that is not there must not end the program.
        let some = |id: u32| Some(id).filter(|id| *id != NONE && (*id as usize) < t.boxes.len());
        let (mut at, mut n, mut named) = (0, 0, 0);
        while (n as usize) < t.boxes.len() {
            n += 1;
            plan.enter(t, styles, at, n, &mut named);
            let inner = match at {
                0 => kids.next(),
                // In texts `first` says where their letters are.
                _ if t.b(at).kind == Kind::Text => None,
                _ => some(t.b(at).first),
            };
            if let Some(inner) = inner {
                at = inner;
                continue;
            }
            loop {
                plan.places[at as usize].last = n;
                let b = t.b(at);
                if at == 0 || b.parent == NONE {
                    return plan;
                }
                let next = match b.parent {
                    0 => kids.next(),
                    _ => some(b.next),
                };
                if let Some(next) = next {
                    at = next;
                    break;
                }
                at = b.parent;
            }
        }
        plan
    }

    /// The next box in the order of the tree, the one with this number.
    fn enter(
        &mut self,
        t: &Tree,
        styles: &[Rc<ComputedStyle>],
        id: u32,
        number: u32,
        named: &mut usize,
    ) {
        let b = t.b(id);
        let around = match b.parent {
            NONE => NOWHERE,
            p => self.places[p as usize],
        };
        let top = self.tops.get(&id).copied();
        let scope = match self.outside(t, id) {
            NONE => NONE,
            p => self.places[p as usize].scope,
        };
        let own = &mut self.places[id as usize];
        own.first = number;
        if own.out == NONE {
            own.out = around.out;
        }
        own.level = top.map_or(around.level, |t| t.1);
        own.scope = scope;
        // Texts share the style of what they are in.
        if b.kind == Kind::Text {
            return;
        }
        let x = styles[b.style as usize].extra();
        if x.anchor_scope != AnchorScope::None {
            own.scope = id;
        }
        if x.anchor_name.is_empty() || *named >= NAMES {
            return;
        }
        let tree = self.tree_of(t, id);
        let words = &mut self.words;
        let names = match words.names.get(&(tree, b.style)) {
            Some(names) => names.clone(),
            None => {
                let names = words.numbers(tree, &x.anchor_name);
                words.names.insert((tree, b.style), names.clone());
                names
            }
        };
        for &name in names.iter() {
            *named += 1;
            let Some(end) = self.end_of(t, styles, id, name) else {
                return;
            };
            let all = self.names.entry((end, name)).or_default();
            // An inline box may be in several pieces.
            let piece = |id: &u32| b.node != 0 && t.b(*id).node == b.node;
            if !all.last().is_some_and(piece) {
                all.push(id);
            }
        }
    }

    /// Counts what is done. False if that was too much.
    fn spend(&mut self, steps: usize) -> bool {
        let left = self.left.checked_sub(steps);
        self.left = left.unwrap_or(0);
        left.is_some()
    }

    /// The box around an element: for one in the top layer that is not the one
    /// that its own is in.
    fn outside(&self, t: &Tree, id: u32) -> u32 {
        match self.tops.get(&id) {
            Some((from, _)) => *from,
            None => t.b(id).parent,
        }
    }

    /// The tree that the element of a box is in, a number for each: 0 is the
    /// document.
    fn tree_of(&mut self, t: &Tree, id: u32) -> u32 {
        let Some(doc) = self.doc else { return 0 };
        let mut at = id;
        while at != NONE && t.b(at).node == 0 && self.spend(1) {
            at = t.b(at).parent;
        }
        if at == NONE {
            return 0;
        }
        let mut node = NodeId::from_index(t.b(at).node as usize);
        let mut path = Vec::new();
        let mut tree = 0;
        while let Some(n) = node.filter(|_| self.spend(1)) {
            if let Some(&known) = self.trees.get(&n) {
                tree = known;
                break;
            }
            path.push(n);
            if doc.is_shadow_root(n) {
                tree = n.index() as u32;
                break;
            }
            node = doc.parent(n);
        }
        // Those next to it ask for its parent.
        for n in path.into_iter().take(2) {
            if self.trees.len() < KNOWN {
                self.trees.insert(n, tree);
            }
        }
        tree
    }

    /// Whether a name ends at the box `id`, which has an `anchor-scope`.
    fn is_end(&mut self, t: &Tree, styles: &[Rc<ComputedStyle>], id: u32, name: u32) -> bool {
        let style = t.b(id).style;
        let names = match &styles[style as usize].extra().anchor_scope {
            AnchorScope::None => return false,
            AnchorScope::All => return true,
            AnchorScope::Names(names) => names,
        };
        let tree = self.tree_of(t, id);
        let scope = match self.words.scopes.get(&(tree, style)) {
            Some(scope) => scope.clone(),
            None => {
                let mut all = self.words.numbers(tree, names).to_vec();
                all.sort_unstable();
                let scope: Rc<[u32]> = all.into();
                self.words.scopes.insert((tree, style), scope.clone());
                scope
            }
        };
        scope.binary_search(&name).is_ok()
    }

    /// The box that a name ends at, seen from in or at `id`; [`NONE`] if it is
    /// one of the whole page. Nothing if there are no steps left.
    fn end_of(
        &mut self,
        t: &Tree,
        styles: &[Rc<ComputedStyle>],
        id: u32,
        name: u32,
    ) -> Option<u32> {
        let mut at = match id {
            NONE => NONE,
            _ => self.places[id as usize].scope,
        };
        let mut path = Vec::new();
        let end = loop {
            if at == NONE {
                break NONE;
            }
            if let Some(&end) = self.ends.get(&(at, name)) {
                break end;
            }
            if !self.spend(1) {
                return None;
            }
            path.push(at);
            if self.is_end(t, styles, at, name) {
                break at;
            }
            at = match self.outside(t, at) {
                NONE => NONE,
                p => self.places[p as usize].scope,
            };
        };
        for at in path {
            if self.ends.len() < KNOWN {
                self.ends.insert((at, name), end);
            }
        }
        Some(end)
    }

    /// Whether `id` is inside of `around`, and not that itself.
    fn is_inside(&self, id: u32, around: u32) -> bool {
        if around == NONE {
            return true;
        }
        let (a, b) = (self.places[id as usize], self.places[around as usize]);
        b.first < a.first && a.first <= b.last
    }

    fn holder(&mut self, en: &Engine, i: usize) -> u32 {
        let known = &mut self.holders[i];
        *known.get_or_insert_with(|| en.holder(en.t.abs[i].id))
    }

    /// When the box `i` gets its place, among those of a containing block.
    fn turn(&self, en: &Engine, i: usize) -> u64 {
        let level = self.places[en.t.abs[i].id as usize].level;
        1 + ((u64::from(level) << 32) | i as u64)
    }

    /// When `id` gets its place in the containing block `holder`: with the
    /// positioned box there that it is in.
    fn rank(&mut self, en: &Engine, id: u32, holder: u32) -> u64 {
        let mut at = id;
        for _ in 0..LEVELS {
            if at == NONE || !self.spend(1) || !self.is_inside(at, holder) {
                return NEVER;
            }
            let k = self.places[at as usize].out;
            if k == NONE || !self.is_inside(en.t.abs[k as usize].id, holder) {
                return EARLY;
            }
            at = self.holder(en, k as usize);
            if at == holder {
                return self.turn(en, k as usize);
            }
        }
        NEVER
    }

    /// The anchor with this name for the box `i`: the last one of those that
    /// are in its containing block and have their places before it.
    fn named(&mut self, en: &Engine, i: usize, name: &Rc<str>) -> Option<u32> {
        if !self.spend(1 + name.len() / 64) {
            return None;
        }
        let id = en.t.abs[i].id;
        let tree = self.tree_of(en.t, id);
        let name = *self.words.all.get(&(tree, name.clone()))?;
        let around = self.outside(en.t, id);
        let end = self.end_of(en.t, en.styles, around, name)?;
        let holder = self.holder(en, i);
        let key = (holder, end, name);
        if !self.rows.contains_key(&key) {
            let row = self.row(en, key)?;
            self.rows.insert(key, row);
        }
        let own = self.turn(en, i);
        let row = self.rows.get(&key)?;
        // Of two neighbours with different numbers here, the first box is the
        // one that the smaller number is of.
        let last = row.least.partition_point(|l| *l < own).checked_sub(1)?;
        self.names.get(&(end, name))?.get(row.from + last).copied()
    }

    fn row(&mut self, en: &Engine, (holder, end, name): (u32, u32, u32)) -> Option<Row> {
        let all = self.names.get(&(end, name))?;
        let (from, to) = match holder {
            NONE => (0, all.len()),
            _ => {
                let around = self.places[holder as usize];
                let until = |n: u32| all.partition_point(|a| self.places[*a as usize].first <= n);
                (until(around.first), until(around.last))
            }
        };
        let all = all.get(from..to)?;
        if self.entries + all.len() > ENTRIES {
            return None;
        }
        let all = all.to_vec();
        self.entries += all.len();
        let mut least: Vec<u64> = all.iter().map(|a| self.rank(en, *a, holder)).collect();
        for k in (1..least.len()).rev() {
            least[k - 1] = least[k - 1].min(least[k]);
        }
        Some(Row { from, least })
    }

    /// Whether `id` has its place before the box `i` gets one.
    fn is_before(&mut self, en: &Engine, id: u32, i: usize) -> bool {
        let holder = self.holder(en, i);
        self.rank(en, id, holder) < self.turn(en, i)
    }

    /// The anchor of the box `i` where it names none, with this style.
    fn usual(&mut self, en: &Engine, i: usize, st: &ComputedStyle) -> Option<u32> {
        let id = en.t.abs[i].id;
        let x = st.extra();
        match &x.position_anchor {
            PositionAnchor::None => None,
            PositionAnchor::Normal if x.position_area.is_none() => None,
            PositionAnchor::Name(name) => self.named(en, i, name),
            // That of a pseudo-element is what it belongs to.
            _ if en.t.b(id).node != 0 => None,
            _ => {
                let mut at = en.t.b(id).parent;
                while at != NONE && en.t.b(at).node == 0 {
                    at = en.t.b(at).parent;
                }
                Some(at).filter(|a| *a != NONE && self.is_before(en, *a, i))
            }
        }
    }

    /// Whether a box has its place. Those whose turn never came have none.
    fn is_placed(&self, id: u32) -> bool {
        match self.places[id as usize].out {
            NONE => true,
            k => self.state[k as usize] == State::Placed,
        }
    }

    fn next(&mut self, en: &Engine) -> Round {
        let mut out = Round::default();
        while self.state.get(self.from) == Some(&State::Placed) {
            self.from += 1;
        }
        // Without one that can be laid out all others are, as they are.
        while out.boxes.is_empty() && self.from < self.state.len() {
            let last = self.rounds >= ROUNDS;
            self.rounds += 1;
            for i in self.from..self.state.len() {
                let there = |k: u32| k == NONE || self.state[k as usize] == State::Placed;
                if self.state[i] != State::Open || !last && !there(self.waits[i]) {
                    continue;
                }
                let id = en.t.abs[i].id;
                let around = match en.t.b(id).parent {
                    NONE => State::Placed,
                    p => match self.places[p as usize].out {
                        NONE => State::Placed,
                        k => self.state[k as usize],
                    },
                };
                let ready = match en.st(id).asks_anchors() {
                    false => (around != State::Open).then(Vec::new),
                    true if around != State::Placed => None,
                    true => self.resolve(en, i, last),
                };
                if let Some(tries) = ready {
                    self.state[i] = State::Next;
                    out.boxes.push((i, tries));
                }
            }
        }
        out
    }

    /// Finds out what the box `i` asks for, and with that where it can go.
    /// Nothing if it has to wait, which it does not in the `last` rounds.
    fn resolve(&mut self, en: &Engine, i: usize, last: bool) -> Option<Vec<Try>> {
        let st = en.st(en.t.abs[i].id);
        let x = st.extra();
        let mut all = vec![self.option(en, i, last, st, Flip::NONE)?];
        if x.position_try_fallbacks.is_empty() {
            return Some(all);
        }
        let holder = self.holder(en, i);
        let container = lines(en.st(if holder == NONE { 0 } else { holder }));
        let turn = Turn::around(st);
        let options = x.position_try_fallbacks.iter().enumerate();
        for (k, option) in options.take(MAX_TRY_PLACES) {
            // Charge even simple flips and missing rules to the document budget.
            if self.alternatives == 0 {
                break;
            }
            self.alternatives -= 1;
            let mut one = match option {
                TryOption::Area(area) => {
                    let mut st = st.clone();
                    let r = Rc::make_mut(&mut st.rare);
                    Rc::make_mut(r.extra.get_or_insert_default()).position_area = *area;
                    self.option(en, i, last, &st, Flip::NONE)?
                }
                TryOption::Rule(None, flips) => {
                    let flip = Flip::of(flips, container, turn);
                    self.option(en, i, last, st, flip)?
                }
                TryOption::Rule(Some(_), flips) => {
                    let place = x.try_places.iter().find(|p| usize::from(p.option) == k);
                    // Without such a rule there is no such place.
                    let Some(place) = place else { continue };
                    let flip = Flip::of(flips, container, turn);
                    self.option(en, i, last, &with_place(st, place), flip)?
                }
            };
            one.place = k as u8 + 1;
            all.push(one);
        }
        if x.position_try_order != PositionTryOrder::Normal {
            let size = |t: &Try| t.size(x.position_try_order, container, turn);
            all[1..].sort_by(|a, b| size(b).total_cmp(&size(a)));
        }
        // Where it is already it stays as long as it fits.
        let own = en.t.b(en.t.abs[i].id);
        let same = |p: &&&Pick| Rc::ptr_eq(&p.style, &en.styles[own.style as usize]);
        if let Some(pick) = self.picks.get(&own.node).filter(same) {
            if let Some(k) = all.iter().position(|t| t.place == pick.place) {
                all[..=k].rotate_right(1);
            }
        }
        Some(all)
    }

    /// What there is between the anchor `a` and `holder`.
    fn chain(&mut self, en: &Engine, a: u32, holder: u32) -> Rc<Chain> {
        if let Some(chain) = self.chains.get(&(a, holder)) {
            return chain.clone();
        }
        let mut chain = Chain::new();
        let mut at = a;
        while at != NONE && at != holder && chain.links.len() < LINKS && self.spend(1) {
            let k = self.places[at as usize].out;
            let out = k != NONE && en.t.abs[k as usize].id == at;
            let next = match out {
                true => self.holder(en, k as usize),
                false => en.t.b(at).parent,
            };
            if out {
                let follow = self.follows[k as usize];
                if follow != NONE {
                    chain.links.push(Link { id: at, follow });
                }
                if next == NONE && en.st(at).layout.position == Position::Fixed {
                    chain.pin();
                }
            }
            at = next;
            if at != NONE && at != holder && en.t.b(at).has(CLIP) {
                chain.pass(at, en.st(at));
            }
        }
        let chain = Rc::new(chain);
        if self.chains.len() < KNOWN && self.entries < ENTRIES {
            self.entries += chain.links.len();
            self.chains.insert((a, holder), chain.clone());
        }
        chain
    }

    /// Finds out where the box `i` goes with this style, turned around by
    /// `flip`.
    ///
    /// All of it is worked out as if it was the containing block that is turned
    /// around, the other way, with what is in it. What comes out goes to the
    /// sides that the flip leads to.
    fn option(
        &mut self,
        en: &Engine,
        i: usize,
        last: bool,
        st: &ComputedStyle,
        flip: Flip,
    ) -> Option<Try> {
        let id = en.t.abs[i].id;
        let holder = self.holder(en, i);
        let frame = en.t.frame_of(id);
        let mut waits = NONE;
        let mut placed = |plan: &Plan, a: Option<u32>| {
            let a = a?;
            let there = plan.is_placed(a);
            if !there && !last {
                waits = plan.places[a as usize].out;
            }
            there.then(|| en.in_frame(a, frame, holder))
        };
        let main = self.usual(en, i, st);
        let usual = placed(self, main);
        let main = main.filter(|_| usual.is_some());
        let chain = match main {
            Some(a) => self.chain(en, a, holder),
            None => Rc::new(Chain::new()),
        };
        // The page moves only one of them.
        let pinned = holder == NONE && st.layout.position == Position::Fixed;
        let page = match (pinned, chain.pinned) {
            _ if holder != NONE || main.is_none() => 0.0,
            (true, false) => -1.0,
            (false, true) => 1.0,
            _ => 0.0,
        };
        let before = self.before;
        let scroll = |id: u32| before.scroll(en.t.b(id).node);
        let then = chain.drift(page, before.page, scroll);
        let still = usual;
        let mut area = en.area_of(id);
        let turn = Turn::around(st);
        let container = lines(en.st(if holder == NONE { 0 } else { holder }));
        let own = lines(st);
        // Where it is seen.
        let by = turn.back().apply(then);
        let seen = |r: Rect| Rect::new(r.x + by.x, r.y + by.y, r.width, r.height);
        let usual = usual.map(seen);
        // Sides that are where the anchor is, before the flip, and axes in
        // which the box follows that, after it.
        let mut tied = [false; 4];
        let mut axes = [false; 2];

        let mut spans = None;
        if let (Some(r), Some(all)) = (usual, st.extra().position_area.spans(container, own)) {
            // The same in the space that the box is in, from one side on.
            let span = |from: usize| {
                let side = turn.side(from);
                let span = all[usize::from(side % 2 == 0)];
                match side {
                    TOP | LEFT => span,
                    _ => span.flipped(),
                }
            };
            area.narrow(&r, [span(flip.back(LEFT)), span(flip.back(TOP))]);
            spans = Some([span(LEFT), span(TOP)]);
            axes = [true; 2];
        }
        let real = area.room();
        let room = flip.unturned(&real, &real);
        let usual = usual.map(|r| flip.unturned(&r, &real));
        let look = Look {
            turn,
            container,
            own,
            room,
        };
        let basis = AnchorRoom {
            width: room.width,
            height: room.height,
            margin: real.width,
        };
        let had = self.left;
        let mut left = had;
        let mut asks = false;
        let mut new = st.with_anchors(Some(basis), &mut left, &mut |property, f| {
            let side = match property {
                PropertyId::Top => Some(TOP),
                PropertyId::Right => Some(RIGHT),
                PropertyId::Bottom => Some(BOTTOM),
                PropertyId::Left => Some(LEFT),
                _ => None,
            };
            let axis = side.map(|s| 1 - flip.0[s] % 2);
            let (mut r, follows) = match &f.name {
                Some(name) => {
                    let a = self.named(en, i, name);
                    let r = placed(self, a)?;
                    // It counts as if it was not scrolled unless it is moved
                    // by the same as the usual one.
                    let with = main.zip(a).zip(axis).is_some_and(|((main, a), axis)| {
                        a == main || self.chain(en, a, holder).near[axis] == chain.near[axis]
                    });
                    (r, with)
                }
                None => {
                    asks = true;
                    (still?, true)
                }
            };
            if let Some(axis) = axis.filter(|_| follows) {
                r = seen(r);
                axes[axis] = true;
            }
            let answer = look.answer(property, f, &flip.unturned(&r, &real));
            if let (Some(side), Some(_)) = (side, answer) {
                tied[side] = true;
            }
            answer
        });
        self.spend(had - left);
        if waits != NONE {
            self.waits[i] = waits;
            return None;
        }
        let mut align = [st.rare.justify_self, st.rare.align_self];
        if let Some(spans) = spans {
            let words = [(Align::Left, Align::Right), (Align::Start, Align::End)];
            for ((a, span), (low, high)) in align.iter_mut().zip(spans).zip(words) {
                if matches!(a, Align::Auto | Align::Normal) {
                    *a = match span {
                        AreaSpan::Start | AreaSpan::ToStart => high,
                        AreaSpan::End | AreaSpan::ToEnd => low,
                        AreaSpan::Center => Align::Center,
                        AreaSpan::All => Align::AnchorCenter,
                    };
                }
            }
        }
        asks |= align.contains(&Align::AnchorCenter) || !st.extra().position_area.is_none();
        let swaps = usize::from(flip.swaps());
        for (axis, a) in align.iter().enumerate() {
            axes[axis ^ swaps] |= usual.is_some() && *a == Align::AnchorCenter;
        }
        for (span, [low, high]) in spans.iter().flatten().zip([[LEFT, RIGHT], [TOP, BOTTOM]]) {
            let is = |free: [AreaSpan; 2]| *span == AreaSpan::All || free.contains(span);
            tied[low] |= !is([AreaSpan::Start, AreaSpan::ToStart]);
            tied[high] |= !is([AreaSpan::End, AreaSpan::ToEnd]);
        }
        let zero = LengthOrAuto::Length(LengthPercentage::ZERO);
        let held = |a: Align| usual.is_some() && (spans.is_some() || a == Align::AnchorCenter);
        let held = align.map(held);
        if held != [false; 2] {
            let l = Rc::make_mut(&mut new.layout);
            // Automatic margins would take the room that it is aligned in.
            let sides = [
                [&mut l.margin_left, &mut l.margin_right],
                [&mut l.margin_top, &mut l.margin_bottom],
                [&mut l.left, &mut l.right],
                [&mut l.top, &mut l.bottom],
            ];
            for (held, sides) in held.iter().chain(&held).zip(sides) {
                for v in sides {
                    if *held && *v == LengthOrAuto::Auto {
                        *v = zero.clone();
                    }
                }
            }
        }
        let inset = |v: &LengthOrAuto, all: f32| finite(v.resolve(all).unwrap_or(0.0));
        let l = &new.layout;
        let insets = [
            inset(&l.top, room.height),
            inset(&l.right, room.width),
            inset(&l.bottom, room.height),
            inset(&l.left, room.width),
        ];
        if let Some(r) = usual.filter(|_| align.contains(&Align::AnchorCenter)) {
            let l = Rc::make_mut(&mut new.layout);
            let middles = [
                (r.x + r.width / 2.0, room.width),
                (r.y + r.height / 2.0, room.height),
            ];
            let sides = [
                (&mut l.left, &mut l.right, insets[LEFT], insets[RIGHT]),
                (&mut l.top, &mut l.bottom, insets[TOP], insets[BOTTOM]),
            ];
            for ((a, (middle, all)), side) in align.iter_mut().zip(middles).zip(sides) {
                if *a != Align::AnchorCenter {
                    continue;
                }
                // The room is as large on both sides of the middle.
                let (low, high, before, after) = side;
                let half = (middle - before).min(all - after - middle).max(0.0);
                let px = |v| LengthOrAuto::Length(LengthPercentage::Px(v));
                (*low, *high) = (px(middle - half), px(all - middle - half));
                *a = Align::Center;
            }
        }
        if flip != Flip::NONE {
            flip.turn_layout(Rc::make_mut(&mut new.layout));
            // Where the start of both axes is, in CSS order and for the box.
            let reversed = |i| !en.starts_first(id, i);
            let ends = [[area.is_rtl(), reversed(0)], [false, reversed(1)]];
            align = flip.turn_align(align, ends);
        }
        if align != [st.rare.justify_self, st.rare.align_self] {
            let r = Rc::make_mut(&mut new.rare);
            [r.justify_self, r.align_self] = align;
        }
        let insets: [f32; 4] = std::array::from_fn(|side| insets[flip.back(side)]);
        let edges = [
            (real.y + insets[TOP], f32::NEG_INFINITY),
            (real.right() - insets[RIGHT], f32::INFINITY),
            (real.bottom() - insets[BOTTOM], f32::INFINITY),
            (real.x + insets[LEFT], f32::NEG_INFINITY),
        ];
        let limits = std::array::from_fn(|side| match tied[flip.back(side)] {
            true => edges[side].1,
            false => edges[side].0,
        });
        let scroll = match holder {
            NONE if pinned => Point::new(0.0, 0.0),
            NONE => before.page,
            h if en.t.b(h).has(CLIP) => scroll(h),
            _ => Point::new(0.0, 0.0),
        };
        let visibility = st.extra().position_visibility;
        Some(Try {
            style: Rc::new(new),
            number: 0,
            area: spans.is_some().then_some(area),
            room: real,
            insets,
            place: 0,
            tie: Tie {
                anchor: main.unwrap_or(NONE),
                chain,
                holder,
                pinned,
                page,
                axes,
                limits,
                then,
                lost: asks && main.is_none() && visibility.needs_valid_anchor(),
                visibility,
            },
            scroll: turn.back().apply(scroll),
        })
    }
}

/// The style of a box as a `@position-try` rule changes it.
fn with_place(st: &ComputedStyle, place: &TryPlace) -> ComputedStyle {
    let mut out = st.clone();
    // It knows nothing of the space that the box is in.
    let mut from = place.layout.clone();
    let turn = Turn::around(st);
    if turn != Turn::None {
        let mut own = st.clone();
        own.layout = from;
        from = map_style(&own, turn, st.text.writing_mode).layout;
    }
    let l = Rc::make_mut(&mut out.layout);
    l.top = from.top.clone();
    l.right = from.right.clone();
    l.bottom = from.bottom.clone();
    l.left = from.left.clone();
    l.margin_top = from.margin_top.clone();
    l.margin_right = from.margin_right.clone();
    l.margin_bottom = from.margin_bottom.clone();
    l.margin_left = from.margin_left.clone();
    l.width = from.width.clone();
    l.height = from.height.clone();
    l.min_width = from.min_width.clone();
    l.min_height = from.min_height.clone();
    l.max_width = from.max_width.clone();
    l.max_height = from.max_height.clone();
    let r = Rc::make_mut(&mut out.rare);
    (r.justify_self, r.align_self) = (place.justify_self, place.align_self);
    let x = Rc::make_mut(r.extra.get_or_insert_default());
    x.position_anchor = place.position_anchor.clone();
    x.position_area = place.position_area;
    out
}

fn lines(st: &ComputedStyle) -> Lines {
    Lines {
        mode: st.text.writing_mode,
        direction: st.text.direction,
    }
}

// Sides of a box, in CSS order.
const TOP: usize = 0;
const RIGHT: usize = 1;
const BOTTOM: usize = 2;
const LEFT: usize = 3;

/// The side across from one.
fn across(side: usize) -> usize {
    (side + 2) % 4
}

/// How `flip-block` and the like turn a place around: where each side of the
/// containing block goes.
#[derive(Clone, Copy, PartialEq)]
struct Flip([usize; 4]);

impl Flip {
    const NONE: Flip = Flip([TOP, RIGHT, BOTTOM, LEFT]);

    /// All of these one after the other, for a box in this space.
    fn of(flips: &[TryFlip], container: Lines, turn: Turn) -> Flip {
        const X: [usize; 4] = [TOP, LEFT, BOTTOM, RIGHT];
        const Y: [usize; 4] = [BOTTOM, RIGHT, TOP, LEFT];
        let horizontal = container.is_horizontal();
        let start = |across: bool| match (across, container.is_reversed(across)) {
            (true, false) => LEFT,
            (true, true) => RIGHT,
            (false, false) => TOP,
            (false, true) => BOTTOM,
        };
        let one = |f: &TryFlip| match f {
            TryFlip::X => X,
            TryFlip::Y => Y,
            TryFlip::Inline if horizontal => X,
            TryFlip::Block if !horizontal => X,
            TryFlip::Inline | TryFlip::Block => Y,
            TryFlip::Start => {
                let (a, b) = (start(true), start(false));
                let mut to = [0; 4];
                (to[a], to[b]) = (b, a);
                (to[across(a)], to[across(b)]) = (across(b), across(a));
                to
            }
        };
        // That is about the screen.
        let mut screen = Flip::NONE.0;
        for f in flips {
            let next = one(f);
            screen = screen.map(|side| next[side]);
        }
        let here = |side: usize| (0..4).find(|s| turn.side(*s) == side).unwrap_or(side);
        Flip(std::array::from_fn(|side| here(screen[turn.side(side)])))
    }

    /// The side that goes to this one.
    fn back(self, side: usize) -> usize {
        (0..4).find(|s| self.0[*s] == side).unwrap_or(side)
    }

    /// Whether what goes across goes down after it.
    fn swaps(self) -> bool {
        self.0[TOP] % 2 == 1
    }

    /// Where something in `room` was before. The corner of that is at 0, 0
    /// there.
    fn unturned(self, r: &Rect, room: &Rect) -> Rect {
        let edges = [
            r.y - room.y,
            room.right() - r.right(),
            room.bottom() - r.bottom(),
            r.x - room.x,
        ];
        let (w, h) = match self.swaps() {
            true => (r.height, r.width),
            false => (r.width, r.height),
        };
        Rect::new(edges[self.0[LEFT]], edges[self.0[TOP]], w, h)
    }

    /// Insets, margins and sizes as they are after it.
    fn turn_layout(self, l: &mut BoxStyle) {
        for [top, right, bottom, left] in [
            [&mut l.top, &mut l.right, &mut l.bottom, &mut l.left],
            [
                &mut l.margin_top,
                &mut l.margin_right,
                &mut l.margin_bottom,
                &mut l.margin_left,
            ],
        ] {
            let from = [top.clone(), right.clone(), bottom.clone(), left.clone()];
            *top = from[self.back(TOP)].clone();
            *right = from[self.back(RIGHT)].clone();
            *bottom = from[self.back(BOTTOM)].clone();
            *left = from[self.back(LEFT)].clone();
        }
        if self.swaps() {
            std::mem::swap(&mut l.width, &mut l.height);
            std::mem::swap(&mut l.min_width, &mut l.min_height);
            std::mem::swap(&mut l.max_width, &mut l.max_height);
        }
    }

    /// `justify-self` and `align-self` after it. For both axes: whether the
    /// containing block starts at the higher end, and whether the box does.
    fn turn_align(self, align: [Align; 2], ends: [[bool; 2]; 2]) -> [Align; 2] {
        const WORDS: [([Align; 2], usize); 11] = [
            ([Align::Start, Align::End], 0),
            ([Align::FlexStart, Align::FlexEnd], 0),
            ([Align::FlowStart, Align::FlowEnd], 0),
            ([Align::SafeStart, Align::SafeEnd], 0),
            ([Align::SafeFlexStart, Align::SafeFlexEnd], 0),
            ([Align::UnsafeStart, Align::UnsafeEnd], 0),
            ([Align::UnsafeFlexStart, Align::UnsafeFlexEnd], 0),
            ([Align::Baseline, Align::LastBaseline], 0),
            ([Align::SelfStart, Align::SelfEnd], 1),
            ([Align::SafeSelfStart, Align::SafeSelfEnd], 1),
            ([Align::UnsafeSelfStart, Align::UnsafeSelfEnd], 1),
        ];
        let low = [LEFT, TOP];
        std::array::from_fn(|to| {
            let from = if self.swaps() { 1 - to } else { to };
            // Whether the low end of one axis becomes the high end of the
            // other.
            let turned = self.0[low[from]] != low[to];
            let a = align[from];
            if let Align::Left | Align::Right = a {
                let right = (a == Align::Right) != turned;
                return match (to, right) {
                    (0, false) => Align::Left,
                    (0, true) => Align::Right,
                    (_, false) => Align::Start,
                    (_, true) => Align::End,
                };
            }
            let word = WORDS.iter().find(|w| w.0.contains(&a));
            word.map_or(a, |(words, whose)| {
                let end = words[1] == a;
                // At the higher end before, and after it.
                let high = (end != ends[from][*whose]) != turned;
                words[usize::from(high != ends[to][*whose])]
            })
        })
    }
}

/// How a box looks at its anchors.
struct Look {
    /// The space that it is in; sides and sizes in functions are about the
    /// screen.
    turn: Turn,
    container: Lines,
    own: Lines,
    /// The containing block, where anchors are.
    room: Rect,
}

impl Look {
    /// What a function in this property is worth with an anchor at `r`.
    fn answer(&self, property: PropertyId, f: &AnchorFn, r: &Rect) -> Option<f32> {
        let side = match property {
            PropertyId::Top | PropertyId::MarginTop => TOP,
            PropertyId::Right | PropertyId::MarginRight => RIGHT,
            PropertyId::Bottom | PropertyId::MarginBottom => BOTTOM,
            PropertyId::Left | PropertyId::MarginLeft => LEFT,
            PropertyId::Width | PropertyId::MinWidth | PropertyId::MaxWidth => LEFT,
            _ => TOP,
        };
        match f.part {
            AnchorPart::Side(s) => self.side(side, s, r),
            AnchorPart::Share(v) => Some(self.share(side, self.start(side, self.container), v, r)),
            AnchorPart::Size(s) => Some(self.size(side, s, r)),
        }
    }

    /// The side of the screen where the axis of a side starts for these lines.
    fn start(&self, side: usize, lines: Lines) -> usize {
        let across = self.turn.side(side) % 2 == 1;
        match (across, lines.is_reversed(across)) {
            (true, false) => LEFT,
            (true, true) => RIGHT,
            (false, false) => TOP,
            (false, true) => BOTTOM,
        }
    }

    /// `None` for a side in the other axis.
    fn side(&self, side: usize, word: AnchorSide, r: &Rect) -> Option<f32> {
        let own = self.turn.side(side);
        let start = self.start(side, self.container);
        let own_start = self.start(side, self.own);
        let (from, share) = match word {
            AnchorSide::Top => (TOP, 0.0),
            AnchorSide::Right => (RIGHT, 0.0),
            AnchorSide::Bottom => (BOTTOM, 0.0),
            AnchorSide::Left => (LEFT, 0.0),
            AnchorSide::Inside => (own, 0.0),
            AnchorSide::Outside => (own, 1.0),
            AnchorSide::Start => (start, 0.0),
            AnchorSide::End => (start, 1.0),
            AnchorSide::SelfStart => (own_start, 0.0),
            AnchorSide::SelfEnd => (own_start, 1.0),
            AnchorSide::Center => (start, 0.5),
        };
        (from % 2 == own % 2).then(|| self.share(side, from, share, r))
    }

    /// How far the edge `side` of the containing block is from a point of the
    /// anchor: so much of the way from its side `from` of the screen to the
    /// other one.
    fn share(&self, side: usize, from: usize, share: f32, r: &Rect) -> f32 {
        let across = side % 2 == 1;
        let (low, at, size, room) = match across {
            true => (LEFT, r.x - self.room.x, r.width, self.room.width),
            false => (TOP, r.y - self.room.y, r.height, self.room.height),
        };
        let at = match self.turn.side(low) == from {
            true => at + size * share,
            false => at + size - size * share,
        };
        if side == low {
            at
        } else {
            room - at
        }
    }

    fn size(&self, side: usize, word: Option<AnchorSize>, r: &Rect) -> f32 {
        let (w, h) = match self.turn {
            Turn::None => (r.width, r.height),
            _ => (r.height, r.width),
        };
        let inline = |lines: Lines, inline: bool| match lines.is_horizontal() == inline {
            true => w,
            false => h,
        };
        match word {
            None if side % 2 == 1 => r.width,
            None => r.height,
            Some(AnchorSize::Width) => w,
            Some(AnchorSize::Height) => h,
            Some(AnchorSize::Inline) => inline(self.container, true),
            Some(AnchorSize::Block) => inline(self.container, false),
            Some(AnchorSize::SelfInline) => inline(self.own, true),
            Some(AnchorSize::SelfBlock) => inline(self.own, false),
        }
    }
}
