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

use lean_dom::QuirksMode;
use lean_paint::{FontContext, Rect};
use lean_style::{
    Align, AnchorFn, AnchorPart, AnchorSide, AnchorSize, AreaSpan, ComputedStyle, LengthOrAuto,
    LengthPercentage, Lines, Position, PositionAnchor, PropertyId,
};

use crate::abs::Area;
use crate::boxes::*;
use crate::engine::{Engine, Memory};
use crate::turn::Turn;
use crate::LayoutResult;

/// Boxes with one name that are looked at, from the last one back, and the
/// same again from the one before the box that asks.
const TRIES: usize = 64;
/// Containing blocks between an anchor and that of the box that asks, and
/// elements with `anchor-scope` around one.
const LEVELS: usize = 64;
/// Rounds. Longer chains of anchors are as if the rest had none.
const ROUNDS: usize = 64;
/// Names on a page; those after them mean nothing.
const NAMES: usize = 1 << 20;
/// Questions on a page; those after them have no answer.
const QUESTIONS: usize = 1 << 21;

/// Boxes that are in the flow have no anchors: what stands in for them.
pub fn forget_in_flow(styles: &mut [Rc<ComputedStyle>]) {
    for s in styles {
        let out = matches!(s.layout.position, Position::Absolute | Position::Fixed);
        if !out && s.has_anchor_functions() {
            *s = Rc::new(s.with_anchors(&mut |_, _| None));
        }
    }
}

/// Lays out the absolutely positioned boxes of a page.
pub fn settle(
    page: &mut LayoutResult,
    fonts: &FontContext,
    quirks: QuirksMode,
    mut memory: Memory,
) -> Memory {
    let mut plan = Plan::new(&page.tree, &page.styles);
    let mut round = Round::default();
    loop {
        let next = {
            let mut en = Engine::new(
                &mut page.tree,
                &page.styles,
                page.texts.get_mut(),
                fonts,
                page.viewport,
                quirks,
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
    first: u32,
    last: u32,
    /// Where the nearest absolutely positioned box is in `Tree::abs`, this one
    /// included.
    out: u32,
    /// The nearest box with an `anchor-scope`, this one included.
    scope: u32,
}

struct Plan {
    places: Vec<Place>,
    /// By the element that a name ends at, and the name: boxes in the order of
    /// the tree.
    names: HashMap<(u32, Rc<str>), Vec<u32>>,
    /// See [`Engine::holder`], by the place in `Tree::abs`, once it is known.
    holders: Vec<Option<u32>>,
    state: Vec<State>,
    /// All before this one are placed.
    from: usize,
    rounds: usize,
    asked: usize,
}

impl Plan {
    fn new(t: &Tree, styles: &[Rc<ComputedStyle>]) -> Plan {
        let none = Place {
            first: 0,
            last: 0,
            out: NONE,
            scope: NONE,
        };
        let mut plan = Plan {
            places: vec![none; t.boxes.len()],
            names: HashMap::new(),
            holders: vec![None; t.abs.len()],
            state: vec![State::Open; t.abs.len()],
            from: 0,
            rounds: 0,
            asked: 0,
        };
        for (i, a) in t.abs.iter().enumerate() {
            plan.places[a.id as usize].out = i as u32;
        }
        let (mut at, mut n, mut named) = (0, 0, 0);
        while (n as usize) < t.boxes.len() {
            n += 1;
            let b = t.b(at);
            let st = &styles[b.style as usize];
            let around = match b.parent {
                NONE => none,
                p => plan.places[p as usize],
            };
            let own = &mut plan.places[at as usize];
            own.first = n;
            if own.out == NONE {
                own.out = around.out;
            }
            own.scope = around.scope;
            // Texts share the style of what they are in.
            if b.kind != Kind::Text {
                let x = st.extra();
                if x.anchor_scope != lean_style::AnchorScope::None {
                    own.scope = at;
                }
                for name in x.anchor_name.iter().take(NAMES - named) {
                    named += 1;
                    let scope = plan.end_of(t, styles, at, name);
                    let all = plan.names.entry((scope, name.clone())).or_default();
                    // An inline box may be in several pieces.
                    let piece = |id: &u32| b.node != 0 && t.b(*id).node == b.node;
                    if !all.last().is_some_and(piece) {
                        all.push(at);
                    }
                }
            }
            if b.first != NONE {
                at = b.first;
                continue;
            }
            loop {
                plan.places[at as usize].last = n;
                let b = t.b(at);
                if at == 0 || b.parent == NONE {
                    return plan;
                }
                if b.next != NONE {
                    at = b.next;
                    break;
                }
                at = b.parent;
            }
        }
        plan
    }

    /// The box that a name ends at, seen from in or at `id`.
    fn end_of(&self, t: &Tree, styles: &[Rc<ComputedStyle>], id: u32, name: &str) -> u32 {
        let mut at = id;
        for _ in 0..LEVELS {
            if at == NONE {
                break;
            }
            let scope = self.places[at as usize].scope;
            if scope == NONE {
                break;
            }
            let b = t.b(scope);
            if styles[b.style as usize].extra().anchor_scope.has(name) {
                return scope;
            }
            at = b.parent;
        }
        NONE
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

    /// Where a box is in the top layer, from 1 on, or 0.
    fn level(&self, t: &Tree, i: usize) -> usize {
        if t.tops.is_empty() {
            return 0;
        }
        let mut i = i as u32;
        for _ in 0..LEVELS {
            let id = t.abs[i as usize].id;
            if let Some(k) = t.tops.iter().position(|k| k.id == id || k.behind == id) {
                return k + 1;
            }
            i = match t.b(id).parent {
                NONE => return 0,
                p => self.places[p as usize].out,
            };
            if i == NONE {
                break;
            }
        }
        0
    }

    /// Whether `id` has its place before the box `i` gets one: it has to be in
    /// the containing block of that, and what it is in there comes first.
    fn is_before(&mut self, en: &Engine, id: u32, i: usize) -> bool {
        let holder = self.holder(en, i);
        let mut at = id;
        for _ in 0..LEVELS {
            self.asked += 1;
            if at == NONE || self.asked > QUESTIONS || !self.is_inside(at, holder) {
                return false;
            }
            let k = self.places[at as usize].out;
            if k == NONE || !self.is_inside(en.t.abs[k as usize].id, holder) {
                return true;
            }
            let k = k as usize;
            at = self.holder(en, k);
            if at == holder {
                return k != i && (self.level(en.t, k), k) < (self.level(en.t, i), i);
            }
        }
        false
    }

    /// The anchor with this name for the box `i`.
    fn named(&mut self, en: &Engine, i: usize, name: &Rc<str>) -> Option<u32> {
        let id = en.t.abs[i].id;
        let scope = match en.t.b(id).parent {
            NONE => NONE,
            p => self.end_of(en.t, en.styles, p, name),
        };
        let key = (scope, name.clone());
        let own = self.places[id as usize].first;
        let all = self.names.get(&key)?;
        let before = all.partition_point(|a| self.places[*a as usize].first < own);
        let some = |all: &[u32]| all.iter().rev().take(TRIES).copied().collect::<Vec<_>>();
        let mut tries = some(all);
        if before < all.len() {
            tries.extend(some(&all[..before]));
        }
        tries.into_iter().find(|a| self.is_before(en, *a, i))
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
                if self.state[i] != State::Open {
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
        let mut waits = false;
        let mut placed = |plan: &Plan, a: Option<u32>| {
            let a = a?;
            let there = plan.is_placed(a);
            waits |= !there && !last;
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
        let mut new = st.with_anchors(&mut |property, f| {
            self.asked += 1;
            if self.asked > QUESTIONS {
                return None;
            }
            let r = match &f.name {
                Some(name) => {
                    let a = self.named(en, i, name);
                    placed(self, a)?
                }
                None => usual?,
            };
            look.answer(property, f, &r)
        });
        if waits {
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
