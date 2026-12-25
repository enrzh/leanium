//! Boxes that are placed by others, their anchors (CSS Anchor Positioning 1).
//!
//! On a page with any of them, everything but the absolutely positioned boxes
//! is laid out as always. Those then come in rounds: a box waits until its
//! anchors have their places, gets a style of its own with lengths where it
//! had asked for some of an anchor, and is laid out like any other. Most pages
//! need one round, and one more for each box that is the anchor of the next.
//!
//! Scrolling, `position-try` and `position-visibility` are not known here.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_paint::{FontContext, Rect};
use lean_style::{
    Align, AnchorFn, AnchorPart, AnchorRoom, AnchorScope, AnchorSide, AnchorSize, AreaSpan,
    ComputedStyle, LengthOrAuto, LengthPercentage, Lines, Position, PositionAnchor, PropertyId,
};

use crate::abs::Area;
use crate::boxes::*;
use crate::engine::{Engine, Memory};
use crate::turn::Turn;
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
            *s = Rc::new(s.with_anchors(None, &mut usize::MAX, &mut |_, _| None));
        }
    }
}

/// Lays out the absolutely positioned boxes of a page.
pub fn settle(
    page: &mut LayoutResult,
    doc: &Document,
    fonts: &FontContext,
    mut memory: Memory,
) -> Memory {
    let mut plan = Plan::new(doc, &page.tree, &page.styles);
    let mut round = Round::default();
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
            en.areas = std::mem::take(&mut round.areas);
            for i in std::mem::take(&mut round.boxes) {
                en.layout_out(i);
                plan.state[i] = State::Placed;
            }
            let next = plan.next(&en);
            memory = std::mem::take(&mut en.memory);
            next
        };
        round = next;
        if round.boxes.is_empty() {
            return memory;
        }
        for (id, style) in round.styles.drain(..) {
            page.tree.m(id).style = page.styles.len() as u32;
            page.styles.push(Rc::new(style));
        }
    }
}

/// Boxes that can be laid out next.
#[derive(Default)]
struct Round {
    /// Places in `Tree::abs`, in their order.
    boxes: Vec<usize>,
    styles: Vec<(u32, ComputedStyle)>,
    /// What boxes with a `position-area` have for a containing block.
    areas: HashMap<u32, Area>,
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
}

impl<'d> Plan<'d> {
    fn new(doc: &'d Document, t: &Tree, styles: &[Rc<ComputedStyle>]) -> Self {
        let mut plan = Plan {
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
        let some = |id: u32| Some(id).filter(|id| *id != NONE);
        let (mut at, mut n, mut named) = (0, 0, 0);
        while (n as usize) < t.boxes.len() {
            n += 1;
            plan.enter(t, styles, at, n, &mut named);
            let inner = match at {
                0 => kids.next(),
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

    /// The anchor of the box `i` where it names none.
    fn usual(&mut self, en: &Engine, i: usize) -> Option<u32> {
        let id = en.t.abs[i].id;
        let x = en.st(id).extra();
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
                    false => around != State::Open,
                    true => around == State::Placed && self.resolve(en, i, last, &mut out),
                };
                if ready {
                    self.state[i] = State::Next;
                    out.boxes.push(i);
                }
            }
        }
        out
    }

    /// Finds out what the box `i` asks for. False if it has to wait, which it
    /// does not in the `last` rounds.
    fn resolve(&mut self, en: &Engine, i: usize, last: bool, out: &mut Round) -> bool {
        let id = en.t.abs[i].id;
        let st = en.st(id);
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
        let usual = self.usual(en, i);
        let usual = placed(self, usual);
        let mut area = en.area_of(id);
        let lines = |st: &ComputedStyle| Lines {
            mode: st.text.writing_mode,
            direction: st.text.direction,
        };
        let turn = Turn::around(st);
        let container = lines(en.st(if holder == NONE { 0 } else { holder }));
        let own = lines(st);

        let mut spans = None;
        if let (Some(r), Some(all)) = (usual, st.extra().position_area.spans(container, own)) {
            // The same in the space that the box is in.
            let span = |low: usize| {
                let side = turn.side(low);
                let span = all[usize::from(side % 2 == 0)];
                match side {
                    TOP | LEFT => span,
                    _ => span.flipped(),
                }
            };
            let both = [span(LEFT), span(TOP)];
            area.narrow(&r, both);
            spans = Some(both);
        }
        let room = area.room();
        let look = Look {
            turn,
            container,
            own,
            room,
        };
        let basis = AnchorRoom {
            width: room.width,
            height: room.height,
            margin: room.width,
        };
        let had = self.left;
        let mut left = had;
        let mut new = st.with_anchors(Some(basis), &mut left, &mut |property, f| {
            let r = match &f.name {
                Some(name) => {
                    let a = self.named(en, i, name);
                    placed(self, a)?
                }
                None => usual?,
            };
            look.answer(property, f, &r)
        });
        self.spend(had - left);
        if waits != NONE {
            self.waits[i] = waits;
            return false;
        }
        if spans.is_some() {
            out.areas.insert(id, area);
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
        if let Some(r) = usual {
            let l = Rc::make_mut(&mut new.layout);
            // Automatic margins would take the room that it is aligned in.
            let margins = [
                [&mut l.margin_left, &mut l.margin_right],
                [&mut l.margin_top, &mut l.margin_bottom],
            ];
            for (a, margins) in align.iter().zip(margins) {
                if spans.is_none() && *a != Align::AnchorCenter {
                    continue;
                }
                for v in margins.into_iter().filter(|v| **v == LengthOrAuto::Auto) {
                    *v = LengthOrAuto::Length(LengthPercentage::ZERO);
                }
            }
            let axes = [
                (&mut l.left, &mut l.right, r.x, r.width, room.x, room.width),
                (
                    &mut l.top,
                    &mut l.bottom,
                    r.y,
                    r.height,
                    room.y,
                    room.height,
                ),
            ];
            for (a, (low, high, at, size, from, all)) in align.iter_mut().zip(axes) {
                let middle = *a == Align::AnchorCenter;
                if spans.is_none() && !middle {
                    continue;
                }
                for v in [&mut *low, &mut *high] {
                    if *v == LengthOrAuto::Auto {
                        *v = LengthOrAuto::Length(LengthPercentage::ZERO);
                    }
                }
                if middle {
                    // The room is as large on both sides of the middle.
                    let middle = at + size / 2.0 - from;
                    let low_end = low.resolve(all).unwrap_or(0.0);
                    let high_end = all - high.resolve(all).unwrap_or(0.0);
                    let half = (middle - low_end).min(high_end - middle).max(0.0);
                    let px = |v| LengthOrAuto::Length(LengthPercentage::Px(v));
                    (*low, *high) = (px(middle - half), px(all - middle - half));
                    *a = Align::Center;
                }
            }
        }
        if align != [st.rare.justify_self, st.rare.align_self] {
            let r = Rc::make_mut(&mut new.rare);
            [r.justify_self, r.align_self] = align;
        }
        out.styles.push((id, new));
        true
    }
}

// Sides of a box, in CSS order.
const TOP: usize = 0;
const RIGHT: usize = 1;
const BOTTOM: usize = 2;
const LEFT: usize = 3;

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
