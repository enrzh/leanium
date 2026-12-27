//! Block formatting contexts: vertical flow, margin collapsing and floats
//! (CSS 2.2 sections 8.3.1, 9.4, 9.5, 10.3 and 10.6).
//!
//! Positions in a [`Flow`] are relative to the border box of the box that
//! establishes the context. A margin is only turned into space when something
//! solid follows it, which is what makes margins collapse. Until then the top
//! of every box that would move along is unknown (NaN).

use lean_style::{Clear, Direction, Float, LengthOrAuto, Position, TextAlign};

use crate::boxes::*;
use crate::engine::{finite, rare, Cb, Edges, Engine, Flowed, Laid};
use crate::shape::Slice;
use lean_paint::Rect;

/// From `y` down to the next band, the space between floats is `l..r`.
#[derive(Clone, Copy, Debug)]
struct Band {
    y: f32,
    l: f32,
    r: f32,
}

/// The floats of a formatting context as a step function of `y`. A new float
/// never starts above an earlier one, so changes happen near the end.
#[derive(Clone, Debug, Default)]
pub struct Floats {
    bands: Vec<Band>,
    left: Option<f32>,
    right: Option<f32>,
    last_top: f32,
    count: u32,
    /// What lines see, if a float has a shape: the same with that.
    shaped: Option<Box<Floats>>,
}

impl Floats {
    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }

    /// What the floats leave free from `y` on, relative to there and to `x`,
    /// as far as content of height `h` can tell. 0 if all of it.
    pub fn shape(&self, x: f32, y: f32, h: f32) -> u32 {
        // Lines look a bit further down than they reach.
        const FURTHER: f32 = 200.0;
        if self.bottom() <= y {
            return 0;
        }
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut add = |v: f32| {
            hash = (hash ^ u64::from(v.to_bits())).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            hash ^= hash >> 32;
        };
        for side in [self.left, self.right] {
            add(side.map_or(0.0, |v| (v - y).max(0.0)));
        }
        for b in &self.bands[self.index(y)..] {
            if b.y > y + h + FURTHER {
                break;
            }
            add((b.y - y).max(0.0));
            add(b.l - x);
            add(b.r - x);
        }
        (hash as u32).max(1)
    }

    /// The free space for lines.
    pub fn for_lines(&self) -> &Floats {
        self.shaped.as_deref().unwrap_or(self)
    }

    /// [`insert`](Self::insert) for a float that has a shape.
    fn insert_shape(&mut self, y: f32, h: f32, edge: Option<f32>, left: bool, shape: &[Slice]) {
        let mut lines = match self.shaped.take() {
            Some(l) => l,
            None => Box::new(self.clone()),
        };
        self.insert(y, h, edge, left);
        lines.insert(y, h, None, left);
        let count = lines.count;
        for (from, to, edge) in shape {
            lines.insert(*from, to - from, Some(*edge), left);
        }
        (lines.count, lines.last_top) = (count, self.last_top);
        self.shaped = Some(lines);
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    fn index(&self, y: f32) -> usize {
        self.bands.partition_point(|b| b.y <= y).max(1) - 1
    }

    /// The free space between floats over a vertical range.
    pub fn space(&self, y: f32, h: f32) -> (f32, f32) {
        let (mut l, mut r) = (f32::NEG_INFINITY, f32::INFINITY);
        if self.is_empty() {
            return (l, r);
        }
        // What only touches because of rounding is not in the way.
        const TOUCH: f32 = 0.002;
        for (i, b) in self.bands[self.index(y + TOUCH)..].iter().enumerate() {
            if i > 0 && b.y >= y + h - TOUCH {
                break;
            }
            l = l.max(b.l);
            r = r.min(b.r);
        }
        (l, r)
    }

    /// The next position below `y` where the space changes.
    pub fn below(&self, y: f32) -> Option<f32> {
        self.bands
            .iter()
            .skip(self.index(y))
            .map(|b| b.y)
            .find(|v| *v > y)
    }

    fn split(&mut self, y: f32) -> usize {
        let i = self.index(y);
        let b = self.bands[i];
        if b.y == y {
            return i;
        }
        self.bands.insert(i + 1, Band { y, ..b });
        i + 1
    }

    /// A float from `y` to `y + h` that reaches to `edge`; without one, there
    /// is nothing to keep clear of.
    fn insert(&mut self, y: f32, h: f32, edge: Option<f32>, left: bool) {
        self.count += 1;
        if let Some(l) = &mut self.shaped {
            l.insert(y, h, edge, left);
        }
        self.last_top = if self.is_empty() {
            y
        } else {
            self.last_top.max(y)
        };
        let bottom = y + h.max(0.0);
        let side = if left {
            &mut self.left
        } else {
            &mut self.right
        };
        *side = Some(side.map_or(bottom, |v| v.max(bottom)));
        if self.is_empty() {
            self.bands.push(Band {
                y: f32::NEG_INFINITY,
                l: f32::NEG_INFINITY,
                r: f32::INFINITY,
            });
        }
        let Some(edge) = edge.filter(|_| h > 0.0) else {
            return;
        };
        let from = self.split(y);
        let to = self.split(bottom);
        for b in &mut self.bands[from..to] {
            if left {
                b.l = b.l.max(edge);
            } else {
                b.r = b.r.min(edge);
            }
        }
    }

    pub fn clear(&self, c: Clear) -> f32 {
        let (l, r) = (
            self.left.unwrap_or(f32::NEG_INFINITY),
            self.right.unwrap_or(f32::NEG_INFINITY),
        );
        match c {
            Clear::None => f32::NEG_INFINITY,
            Clear::Left => l,
            Clear::Right => r,
            Clear::Both => l.max(r),
        }
    }

    pub fn bottom(&self) -> f32 {
        self.clear(Clear::Both)
    }
}

/// Adjoining margins.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Strut {
    pos: f32,
    neg: f32,
    /// The largest one that vanishes at the end of a cell (quirks mode).
    quirky: f32,
}

impl Strut {
    fn add(&mut self, m: f32) {
        self.pos = self.pos.max(m);
        self.neg = self.neg.min(m);
    }
    pub fn sum(&self) -> f32 {
        self.pos.max(self.quirky) + self.neg
    }
    fn with(mut self, m: f32) -> Strut {
        self.add(m);
        self
    }
    fn join(mut self, other: Strut) -> Strut {
        self.add(other.pos);
        self.add(other.neg);
        self.quirky = self.quirky.max(other.quirky);
        self
    }
    /// The bottom of a table cell follows.
    pub fn end_of_cell(&mut self) {
        self.quirky = 0.0;
    }
}

/// Progress through a block formatting context.
pub struct Flow {
    /// Bottom of the last solid thing.
    pub y: f32,
    pub strut: Strut,
    /// The margins in front of the first solid thing.
    pub lead: Option<Strut>,
    /// The same since someone reset it.
    turned: Option<Strut>,
    /// The highest place looked at since someone reset it.
    least: f32,
    /// Border box tops of the open boxes; NaN while a margin may still move them.
    tops: Vec<f32>,
    pub floats: Floats,
    pub first: Option<f32>,
    pub last: Option<f32>,
    /// All baselines, if someone asks for them.
    pub lines: Option<Vec<f32>>,
    /// Quirks mode: only margins since the start of the body or a cell.
    pub start: bool,
    /// The pending margins are those of a box with clearance, so they do not
    /// collapse with the lower one of the box around.
    cleared: bool,
    /// Floats on the left and on the right that would move along with the
    /// pending margins.
    near: (bool, bool),
    /// A box that does not fit next to such floats. Its margin does not move
    /// them.
    apart: u32,
    /// The next box was interrupted here and is entered as it was then.
    resumed: bool,
}

/// What an interrupted flow of blocks depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Scene {
    full: bool,
    px: f32,
    cx: f32,
    cw: f32,
    ch: Option<f32>,
    y: f32,
    strut: Strut,
    start: bool,
    across: Option<(f32, f32)>,
    twice: u8,
}

/// Where layout was interrupted in a box. What it needs to go on there.
pub struct Partial {
    pub id: u32,
    scene: Scene,
    /// The next child, and the flow in front of it.
    child: u32,
    flow: Flow,
    /// `reach` of what is in front of it, or more.
    reach: u8,
}

/// What is needed to undo what a block did to a flow.
struct Before {
    flow: Flow,
    /// The boxes whose tops are known.
    known: usize,
}

/// With more steps than this between floats, copies of them take too long.
const MOST_BANDS: usize = 64;

impl Flow {
    /// A copy without the tops of the open boxes.
    fn before(&self) -> Before {
        Before {
            flow: Flow {
                tops: Vec::new(),
                floats: self.floats.clone(),
                lines: self.lines.clone(),
                ..*self
            },
            known: self.tops.iter().take_while(|t| !t.is_nan()).count(),
        }
    }

    fn go_back(&mut self, b: Before, open: usize) {
        let mut tops = std::mem::take(&mut self.tops);
        tops.truncate(open);
        tops.iter_mut().skip(b.known).for_each(|t| *t = f32::NAN);
        *self = Flow { tops, ..b.flow };
    }

    /// A flow inside a box whose content starts at `y`.
    pub fn new(y: f32) -> Self {
        Flow {
            y,
            strut: Strut::default(),
            lead: None,
            turned: None,
            least: f32::INFINITY,
            tops: vec![0.0],
            floats: Floats::default(),
            first: None,
            last: None,
            lines: None,
            start: false,
            cleared: false,
            near: (false, false),
            apart: NONE,
            resumed: false,
        }
    }

    /// Whether floats that `clear` is about move along with pending margins.
    fn is_near(&self, clear: Clear) -> bool {
        match clear {
            Clear::None => false,
            Clear::Left => self.near.0,
            Clear::Right => self.near.1,
            Clear::Both => self.near.0 || self.near.1,
        }
    }

    /// Opens a box whose top margin may still collapse with what is in it.
    pub fn open(&mut self) {
        self.tops.push(f32::NAN);
    }

    /// Turns pending margins into space.
    pub fn settle(&mut self) {
        self.start = false;
        self.cleared = false;
        self.near = (false, false);
        self.lead.get_or_insert(self.strut);
        self.turned.get_or_insert(self.strut);
        self.y += self.strut.sum();
        self.least = self.least.min(self.y);
        self.strut = Strut::default();
        for t in self.tops.iter_mut().rev() {
            if !t.is_nan() {
                break;
            }
            *t = self.y;
        }
    }

    /// Adds the lower margin of a block.
    fn end_margin(&mut self, m: f32, quirky: u16) {
        match quirky {
            q if self.start && q & 4 != 0 => {}
            q if q & 2 != 0 && m > 0.0 => self.strut.quirky = self.strut.quirky.max(m),
            _ => self.strut.add(m),
        }
    }

    pub fn top(&self) -> f32 {
        self.tops.last().copied().unwrap_or(0.0)
    }

    pub fn here(&self) -> f32 {
        self.y + self.strut.sum()
    }

    /// The current position relative to the innermost open box.
    pub fn inner_y(&self) -> f32 {
        if self.top().is_nan() {
            0.0
        } else {
            self.here() - self.top()
        }
    }

    /// Where a line without height would be here, between the floats.
    pub fn line_room(&self, l: f32, r: f32) -> (f32, f32) {
        if self.floats.is_empty() {
            return (l, r);
        }
        let (a, z) = self.floats.space(self.here(), 0.0);
        let l = l.max(a);
        (l, r.min(z).max(l))
    }

    pub fn baseline(&mut self, y: f32) {
        self.first = self.first.or(Some(y));
        self.last = Some(y);
        if let Some(l) = &mut self.lines {
            l.push(y);
        }
    }
}

impl Engine<'_> {
    /// Lays out the content of a block container. `px` is the container's
    /// border box left and `cx`, `cw` its content box, all in flow coordinates.
    #[allow(clippy::too_many_arguments)]
    pub fn flow_inside(
        &mut self,
        id: u32,
        fl: &mut Flow,
        px: f32,
        cx: f32,
        cw: f32,
        ch: Option<f32>,
        full: bool,
    ) {
        if self.t.b(id).has(INLINE_KIDS) {
            let reach = self.enter();
            self.layout_inline(id, fl, px, cx, cw, ch, full);
            self.leave(reach);
            return;
        }
        if !self.memory.all || self.clamp.is_some() {
            if self.memory.all {
                self.memory.forget_lines(id);
            }
            return self.flow_blocks(id, fl, px, cx, cw, ch, full);
        }
        // Columns move the blocks afterwards, and in quirks mode more things
        // count.
        let near = fl.is_near(Clear::Both);
        let alone = self.across.is_none() && !self.full_quirks && !near;
        let floats = !fl.floats.is_empty();
        let (y, strut, loose) = (fl.y, fl.strut, fl.top().is_nan());
        if alone {
            let same = |f: &&Flowed| {
                (f.w, f.left, f.ch, f.strut) == (cw, cx - px, ch, strut)
                    && (f.loose, f.floats) == (loose, floats)
                    && fl.floats.bottom() <= y + f.least
                    && self.fits(f.depth)
            };
            if let Some(f) = self.memory.flows.get(id).filter(same).copied() {
                self.reuse(f.depth);
                fl.least = fl.least.min(y + f.least);
                if let Some(lead) = f.lead {
                    fl.strut = lead;
                    fl.settle();
                }
                // From the first solid thing on, so that nothing stays nothing.
                let y = fl.y;
                for b in [f.first, f.last].into_iter().flatten() {
                    fl.baseline(y + b);
                }
                (fl.y, fl.strut) = (y + f.y, f.trail);
                return;
            }
        }
        self.memory.forget_lines(id);
        let around = (fl.first.take(), fl.last.take(), fl.turned.take());
        let least = std::mem::replace(&mut fl.least, f32::INFINITY);
        let count = fl.floats.count();
        let reach = self.enter();
        self.flow_blocks(id, fl, px, cx, cw, ch, full);
        let depth = self.leave(reach);
        if self.stopped {
            return;
        }
        let plain = alone && !fl.cleared;
        if plain && full && fl.floats.count() == count && fl.floats.bottom() <= fl.least {
            let least = fl.least - y;
            let y = y + fl.turned.map_or(0.0, |s| s.sum());
            let flowed = Flowed {
                w: cw,
                left: cx - px,
                ch,
                strut,
                loose,
                floats,
                least,
                lead: fl.turned,
                trail: fl.strut,
                y: fl.y - y,
                first: fl.first.map(|v| v - y),
                last: fl.last.map(|v| v - y),
                depth,
            };
            self.memory.flows.insert(id, flowed);
        }
        fl.first = around.0.or(fl.first);
        fl.last = fl.last.or(around.1);
        fl.turned = around.2.or(fl.turned);
        fl.least = fl.least.min(least);
    }

    #[allow(clippy::too_many_arguments)]
    fn flow_blocks(
        &mut self,
        id: u32,
        fl: &mut Flow,
        px: f32,
        cx: f32,
        cw: f32,
        ch: Option<f32>,
        full: bool,
    ) {
        let mut c = self.t.b(id).first;
        let resumed = std::mem::take(&mut fl.resumed);
        let scene = Scene {
            full,
            px,
            cx,
            cw,
            ch,
            y: fl.y,
            strut: fl.strut,
            start: fl.start,
            across: self.across,
            twice: self.twice,
        };
        if !self.memory.partial.is_empty() {
            // Around it everything must be as it was, too.
            let known = resumed || fl.tops.len() == 1 && fl.floats.count() == 0;
            let at = self.memory.partial.iter().position(|p| p.id == id);
            if let Some(p) = at.map(|i| self.memory.partial.remove(i)) {
                if known && p.scene == scene {
                    (*fl, c) = (p.flow, p.child);
                    fl.resumed = true;
                    self.reach = self.reach.max(p.reach);
                }
            }
        }
        while c != NONE {
            let b = *self.t.b(c);
            if !b.has(ABS) && self.clamp.as_ref().is_some_and(|c| c.done) {
                self.hide(c);
                c = b.next;
                continue;
            }
            self.show(c);
            let open = fl.tops.len();
            let before = match &mut self.pace {
                Some(p) if fl.floats.for_lines().bands.len() > MOST_BANDS => {
                    p.hold += 1;
                    None
                }
                Some(_) => Some(fl.before()),
                None => None,
            };
            if b.has(ABS) {
                let y = fl.inner_y();
                let around = &self.st(id).text;
                let rtl = around.direction == Direction::Rtl;
                let align = match self.st(c).layout.from_line {
                    true => around.text_align,
                    false => TextAlign::Start,
                };
                let (l, r) = match self.st(c).layout.from_line {
                    true => fl.line_room(cx, cx + cw),
                    false => (cx, cx + cw),
                };
                let x = crate::inline::alone(align, rtl, l, r);
                let k = self.t.m(c);
                (k.x, k.y) = (x - px, y);
            } else if b.has(FLOAT) {
                self.place_float(c, fl, px, cx, cw, ch, None, full);
            } else if b.extra & LEGEND == 0 {
                crate::engine::deep(|| self.flow_block(c, id, fl, px, cx, cw, ch, full));
            }
            fl.resumed = false;
            match before {
                Some(b) if self.stopped => {
                    fl.go_back(b, open);
                    let flow = std::mem::replace(fl, Flow::new(0.0));
                    fl.tops.clone_from(&flow.tops);
                    let child = c;
                    self.memory.partial.push(Partial {
                        id,
                        scene,
                        child,
                        flow,
                        reach: self.reach,
                    });
                    return;
                }
                None => {
                    if let Some(p) = &mut self.pace {
                        p.hold -= 1;
                    }
                }
                _ => {}
            }
            c = b.next;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn flow_block(
        &mut self,
        id: u32,
        parent: u32,
        fl: &mut Flow,
        px: f32,
        cx: f32,
        cw: f32,
        ch: Option<f32>,
        full: bool,
    ) {
        let b = *self.t.b(id);
        if self.spans(id) {
            // Between the rows of columns; it is moved there later.
            if let Some((cx, cw)) = self.across {
                fl.settle();
                let m = self.margins(id, cw);
                let e = self.edges(id, cw);
                let cb = Cb { w: cw, h: None };
                let w = self.width_in(id, cb, cw - m[1] - m[3], &e);
                let laid = self.layout_root(id, w, None, cb, full);
                let h = laid.h;
                if b.has(MARKER) {
                    self.set_marker(id, laid.first);
                }
                let x = self.align_block(id, parent, cx, cw, w, m);
                let y = fl.y + m[0] - fl.top();
                let k = self.t.m(id);
                (k.x, k.y) = (x - px, y);
                fl.y += m[0] + h + m[2];
                self.offset_relative(id, cb);
                return;
            }
        }
        let st = self.st(id);
        let m = self.margins(id, cw);
        let e = self.edges(id, cw);
        let mut mt = m[0];
        let quirky = match self.full_quirks {
            true => st.layout.quirky_margins,
            false => 0,
        };
        if fl.start && quirky & 1 != 0 {
            mt = 0.0;
        }
        if st.layout.clear != Clear::None {
            let bottom = fl.floats.clear(st.layout.clear);
            // With the margins inside that collapse with its own.
            let own = match fl.floats.is_empty() {
                true => Strut::default().with(mt),
                false => self.margins_ahead(id, mt, cw),
            };
            let top = fl.y + fl.strut.join(own).sum();
            fl.least = fl.least.min(top);
            // Floats that would move along are always in the way.
            let near = fl.is_near(st.layout.clear) && bottom > fl.here();
            if bottom > top || near {
                // Clearance: the margin above no longer collapses, and the
                // upper border is right below the floats.
                fl.settle();
                fl.y = bottom - own.sum();
                fl.cleared = true;
            }
        }
        if b.has(BFC) && fl.apart == id {
            mt = 0.0;
        }
        fl.strut.add(mt);
        let cb = Cb { w: cw, h: ch };
        let cleared = st.layout.clear != Clear::None && !fl.floats.is_empty();
        let floats = if cleared {
            f32::INFINITY
        } else {
            fl.floats.bottom()
        };

        if b.has(BFC) {
            fl.settle();
            let from = fl.y;
            let (mut l, mut r, mut beside) = (cx, cx + cw, false);
            let mut w = self.width_in(id, cb, cw - m[1] - m[3], &e);
            let laid = match fl.floats.bottom() > fl.y {
                false => self.layout_root(id, w, None, cb, full),
                true => {
                    let rtl = self.st(parent).text.direction == Direction::Rtl;
                    let (laid, room);
                    (laid, w, room) = self.lay_beside(id, fl, (cx, cw), w, &m, &e, cb, rtl, full);
                    (l, r) = room.unwrap_or((l, r));
                    beside = room.is_some();
                    laid
                }
            };
            let y = fl.y;
            let x = match beside {
                true => self.align_block(id, parent, l, r - l, w, [0.0; 4]),
                false => self.align_block(id, parent, cx, cw, w, m),
            };
            let top = fl.top();
            let k = self.t.m(id);
            (k.x, k.y) = (x - px, y - top);
            for v in [laid.first, laid.last].into_iter().flatten() {
                fl.baseline(y + v);
            }
            if b.has(MARKER) {
                self.set_marker(id, laid.first);
            }
            fl.y = y + laid.h;
            fl.end_margin(m[2], quirky);
            self.set_beside(id, floats > from || fl.floats.bottom() > fl.y);
            self.offset_relative(id, cb);
            return;
        }

        let w = self.width_in(id, cb, cw - m[1] - m[3], &e);
        let x = self.align_block(id, parent, cx, cw, w, m);
        let (mut def, mut min, max) = self.heights(id, ch, &e);
        if def.is_none() {
            if let Some(h) = Self::ratio_height(st, w, &e) {
                let size = &st.layout.height;
                let h = self.sized(id, size, h, ch, &e, 1).min(max).max(min);
                if b.has(CLIP | PCT_H) || crate::sized::has_height(st) {
                    def = Some(h);
                } else {
                    min = h;
                }
            }
        }
        if let Some(room) = self.room_in_viewport(id) {
            min = min.max(room.min(max));
        }
        fl.open();
        fl.start |= id == self.t.body && id != 0;
        if e.top() > 0.0 {
            fl.settle();
            fl.y += e.top();
        }
        let outer_first = if b.has(MARKER) { fl.first.take() } else { None };
        let inner = def.map(|h| (h - e.y()).max(0.0));
        let inner = inner.or_else(|| self.height_through(id, ch));
        self.flow_inside(id, fl, x, x + e.left(), (w - e.x()).max(0.0), inner, full);

        if b.has(MARKER) && fl.first.is_none() {
            // An empty list item is as high as its marker.
            min = min.max(e.y() + self.font(b.style).line_height());
        }
        let mut h = 0.0;
        if fl.cleared && !fl.top().is_nan() && min <= e.y() {
            fl.settle();
        }
        let by_content = self.rare(id) & rare::BY_CONTENT != 0;
        if let Some(mut d) = def {
            if by_content {
                let inside = if fl.top().is_nan() {
                    0.0
                } else {
                    fl.y - fl.top()
                };
                let content = inside + e.bottom();
                d = self.height_by_content(id, def, content, (min, max), ch, &e);
            }
            if fl.top().is_nan() && d > 0.0 {
                fl.settle();
            }
            if !fl.top().is_nan() {
                fl.y = fl.top() + d;
                fl.strut = Strut::default();
                h = d;
            }
        } else {
            if e.bottom() > 0.0 {
                fl.settle();
                fl.y += e.bottom();
            }
            let used = |en: &Self, h: f32| match by_content {
                true => en.height_by_content(id, None, h, (min, max), ch, &e),
                false => h.min(max).max(min),
            };
            if fl.top().is_nan() && (min > 0.0 || by_content && used(self, 0.0) > 0.0) {
                fl.settle();
            }
            if !fl.top().is_nan() {
                h = fl.y - fl.top();
                let used = used(self, h);
                // Less is rounding, which must not cost a margin.
                if (used - h).abs() > 0.002 {
                    fl.y = fl.top() + used;
                    fl.strut = Strut::default();
                    h = used;
                }
            }
        }
        let top = fl.tops.pop().unwrap_or(0.0);
        let outer = fl.top();
        let y = match (outer.is_nan(), top.is_nan()) {
            (true, _) => 0.0,
            (false, true) => fl.here() - outer,
            (false, false) => top - outer,
        };
        if b.has(MARKER) {
            let base = fl.first.filter(|_| !top.is_nan()).map(|v| v - top);
            self.set_marker(id, base);
            fl.first = outer_first.or(fl.first);
        }
        fl.end_margin(m[2], quirky);
        let from = if top.is_nan() { fl.y } else { top };
        self.set_beside(id, floats > from || fl.floats.bottom() > fl.y);
        self.set_size(id, w, h);
        let k = self.t.m(id);
        (k.x, k.y) = (x - px, y);
        self.offset_relative(id, cb);
    }

    fn set_beside(&mut self, id: u32, beside: bool) {
        let extra = &mut self.t.m(id).extra;
        *extra &= !BESIDE;
        if beside {
            *extra |= BESIDE;
        }
    }

    fn set_marker(&mut self, id: u32, baseline: Option<f32>) {
        let e = self.edges(id, 0.0);
        let font = self.font(self.t.b(id).style);
        if let Ok(i) = self.t.markers.binary_search_by_key(&id, |m| m.id) {
            self.t.markers[i].baseline = baseline.unwrap_or(e.top() + font.above);
        }
    }

    /// Left edge of a block-level box in `cx..cx + cw`.
    fn align_block(&self, id: u32, parent: u32, cx: f32, cw: f32, w: f32, m: [f32; 4]) -> f32 {
        let st = self.st(id);
        let around = &self.st(parent).text;
        let slack = cw - w - m[1] - m[3];
        let auto = |v: &LengthOrAuto| *v == LengthOrAuto::Auto;
        let (l, r) = (auto(&st.layout.margin_left), auto(&st.layout.margin_right));
        let rtl = around.direction == Direction::Rtl;
        let side = self.block_side(id);
        let shift = match (l, r) {
            _ if slack <= 0.0 && !rtl && side.is_none() => 0.0,
            (true, true) if slack > 0.0 => slack / 2.0,
            (true, false) if slack > 0.0 => slack,
            (false, true) if slack > 0.0 => 0.0,
            _ if side.is_some() => side.map_or(0.0, |a| self.block_shift(id, a, slack, rtl)),
            _ => match around.text_align {
                TextAlign::LegacyCenter if slack > 0.0 => slack / 2.0,
                TextAlign::LegacyRight if slack > 0.0 => slack,
                TextAlign::LegacyLeft => 0.0,
                _ if rtl => slack,
                _ => 0.0,
            },
        };
        cx + m[3] + shift
    }

    /// `position: relative`; sticky boxes stay where they are.
    pub fn relative_offset(&self, id: u32, cb: Cb) -> (f32, f32) {
        let st = self.st(id);
        if st.layout.position != Position::Relative {
            return (0.0, 0.0);
        }
        let i = st.inset();
        let h = |v: &LengthOrAuto| match v {
            LengthOrAuto::Length(l) if l.has_percent() && cb.h.is_none() => None,
            v => v.resolve(cb.h.unwrap_or(0.0)),
        };
        let x = i.left.resolve(cb.w).or(i.right.resolve(cb.w).map(|v| -v));
        let y = h(i.top).or(h(i.bottom).map(|v| -v));
        (finite(x.unwrap_or(0.0)), finite(y.unwrap_or(0.0)))
    }

    pub fn offset_relative(&mut self, id: u32, cb: Cb) {
        let (dx, dy) = self.relative_offset(id, cb);
        let b = self.t.m(id);
        b.x += dx;
        b.y += dy;
    }

    /// Outer width of a float.
    pub fn float_width(&mut self, id: u32, cw: f32) -> f32 {
        let m = self.margins(id, cw);
        let e = self.edges(id, cw);
        self.width_in(id, Cb { w: cw, h: None }, cw - m[1] - m[3], &e) + m[1] + m[3]
    }

    /// Places a float at or below the current position (or `at`, a position
    /// inside inline content).
    #[allow(clippy::too_many_arguments)]
    pub fn place_float(
        &mut self,
        id: u32,
        fl: &mut Flow,
        px: f32,
        cx: f32,
        cw: f32,
        ch: Option<f32>,
        at: Option<f32>,
        full: bool,
    ) {
        let st = self.st(id);
        let m = self.margins(id, cw);
        let e = self.edges(id, cw);
        let cb = Cb { w: cw, h: ch };
        let w = self.width_in(id, cb, cw - m[1] - m[3], &e);
        let h = self.layout_root(id, w, None, cb, full).h;
        let (mw, mh) = (w + m[1] + m[3], h + m[0] + m[2]);
        let start = match at {
            Some(y) => y,
            None if fl.top().is_nan() => {
                let left = st.layout.float != Float::Right;
                let near = match left {
                    true => &mut fl.near.0,
                    false => &mut fl.near.1,
                };
                *near = true;
                let (y, apart) = self.peek(id, fl, cw, mw);
                fl.apart = apart;
                y
            }
            None => fl.here(),
        };
        let mut y = start.max(fl.floats.clear(st.layout.clear));
        if !fl.floats.is_empty() {
            y = y.max(fl.floats.last_top);
        }
        let (mut l, mut r);
        loop {
            let (a, z) = fl.floats.space(y, mh.max(1.0));
            (l, r) = (cx.max(a), (cx + cw).min(z));
            // Without a float before it, it may stick out of the block, but
            // not into one that is on the other side.
            let out = match st.layout.float != Float::Right {
                true => a == f32::NEG_INFINITY && cx + mw <= z + 0.01,
                false => z == f32::INFINITY && cx + cw - mw >= a - 0.01,
            };
            if mw <= r - l + 0.01 || out || (a, z) == (f32::NEG_INFINITY, f32::INFINITY) {
                break;
            }
            match fl.floats.below(y) {
                Some(next) => y = next,
                None => break,
            }
        }
        let left = st.layout.float != Float::Right;
        let x = if left { l } else { r - mw };
        let edge = if left { x + mw } else { x };
        let edge = (mw > 0.0).then_some(edge);
        let area = Rect::new(x, y, mw, mh);
        match self.float_shape(id, area, m, &e, left) {
            Some(s) => fl.floats.insert_shape(y, mh, edge, left, &s),
            None => fl.floats.insert(y, mh, edge, left),
        }
        let top = if fl.top().is_nan() { start } else { fl.top() };
        let b = self.t.m(id);
        (b.x, b.y) = (x + m[3] - px, y + m[0] - top);
        self.offset_relative(id, cb);
    }

    /// Where the current position will be once the margins that follow a
    /// float have collapsed with the ones before it.
    /// Also returns a box that does not fit next to the float, which is `mw`
    /// wide; the margins of that do not count.
    fn peek(&self, id: u32, fl: &Flow, cw: f32, mw: f32) -> (f32, u32) {
        let mut s = fl.strut;
        let mut parent = self.t.b(id).parent;
        let mut at = self.t.b(id).next;
        while self.t.b(parent).kind == Kind::Inline {
            // Inline content without text: nothing else in this block counts.
            at = NONE;
            parent = self.t.b(parent).parent;
        }
        // Boxes left minus boxes entered.
        let mut level = 0i32;
        for _ in 0..64 {
            if at == NONE {
                level += 1;
                let open = fl.tops.len() as i32 - 1 - level;
                let pending = level <= 0
                    || (open >= 0 && fl.tops.get(open as usize).is_some_and(|t| t.is_nan()));
                if !pending || self.edges(parent, cw).bottom() > 0.0 {
                    break;
                }
                s.add(self.margins(parent, cw)[2]);
                at = self.t.b(parent).next;
                parent = self.t.b(parent).parent;
                if parent == NONE {
                    break;
                }
                continue;
            }
            let b = self.t.b(at);
            if !b.in_flow() {
                at = b.next;
                continue;
            }
            let m = self.margins(at, cw);
            let clear = self.st(at).layout.clear;
            if clear != Clear::None {
                let ahead = s.join(self.margins_ahead(at, m[0], cw));
                if fl.is_near(clear) || fl.floats.clear(clear) > fl.y + ahead.sum() {
                    break;
                }
            }
            let e = self.edges(at, cw);
            if b.has(BFC) {
                let l = &self.st(at).layout;
                let own = self.length(&l.width, Some(cw));
                if mw + own.map_or(e.x(), |w| w.max(e.x())) > cw + 0.01 {
                    return (fl.y + s.sum(), at);
                }
            }
            s.add(m[0]);
            let text = b.has(INLINE_KIDS)
                && self
                    .t
                    .ifcs
                    .get(b.aux as usize)
                    .is_some_and(|i| i.text_len > 0);
            if b.has(BFC) || e.top() > 0.0 || text {
                break;
            }
            if b.first != NONE && !b.has(INLINE_KIDS) {
                level -= 1;
                parent = at;
                at = b.first;
                continue;
            }
            if e.bottom() > 0.0 || self.heights(at, None, &e).0.is_some_and(|h| h > 0.0) {
                break;
            }
            s.add(m[2]);
            at = b.next;
        }
        (fl.y + s.sum(), NONE)
    }

    /// The upper margin of a block, `mt`, with those of the boxes inside that
    /// collapse with it.
    fn margins_ahead(&self, id: u32, mt: f32, cw: f32) -> Strut {
        let mut s = Strut::default().with(mt);
        let solid = |id: u32| {
            let b = self.t.b(id);
            let ifc = self.t.ifcs.get(b.aux as usize);
            b.has(BFC)
                || self.edges(id, cw).top() > 0.0
                || b.has(INLINE_KIDS) && ifc.is_some_and(|i| i.text_len > 0)
        };
        if solid(id) {
            return s;
        }
        let (mut parent, mut at) = (id, self.t.b(id).first);
        if self.t.b(id).has(INLINE_KIDS) {
            at = NONE;
        }
        // Floats inside push down what clears them.
        let mut floats = false;
        for _ in 0..64 {
            if at == NONE {
                let e = self.edges(parent, cw);
                let height = self.heights(parent, None, &e).0.is_some_and(|h| h > 0.0);
                if parent == id || e.bottom() > 0.0 || height {
                    break;
                }
                s.add(self.margins(parent, cw)[2]);
                at = self.t.b(parent).next;
                parent = self.t.b(parent).parent;
                continue;
            }
            let b = self.t.b(at);
            if !b.in_flow() {
                floats |= b.has(FLOAT);
                at = b.next;
                continue;
            }
            if floats && self.st(at).layout.clear != Clear::None {
                break;
            }
            s.add(self.margins(at, cw)[0]);
            if solid(at) {
                break;
            }
            parent = at;
            at = match b.has(INLINE_KIDS) {
                true => NONE,
                false => b.first,
            };
        }
        s
    }

    /// Lays out a box that establishes a formatting context where it does not
    /// overlap floats: next to them if there is room, or below (CSS 2.2
    /// section 9.5). `w` is its width without floats. Returns its width and,
    /// if floats matter, the room it has.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn lay_beside(
        &mut self,
        id: u32,
        fl: &mut Flow,
        (cx, cw): (f32, f32),
        w: f32,
        m: &[f32; 4],
        e: &Edges,
        cb: Cb,
        rtl: bool,
        full: bool,
    ) -> (Laid, f32, Option<(f32, f32)>) {
        const EPS: f32 = 0.01;
        let shrinks = self.shrinks(id);
        let fills = !shrinks && crate::sized::is_auto(&self.st(id).layout.width);
        let own = (cx + m[3], cx + cw - m[1]);
        // The height that has to be free of floats.
        let mut tall = 1.0f32;
        loop {
            let (a, z) = fl.floats.space(fl.y, tall);
            let mut room = (own.0.max(a), own.1.min(z));
            let beside = a > own.0 || z < own.1;
            if beside && fills {
                // What fills the room next to floats does not stick out.
                room = (room.0.max(cx), room.1.min(cx + cw));
            }
            let mut used = w;
            if beside {
                let free = room.1 - room.0;
                if fills {
                    used = self.clamp_width(id, free.max(0.0), Some(cw), free, e);
                } else if shrinks {
                    used = self.width_in(id, cb, free.max(0.0), e);
                }
                // It begins where lines do, and its other end may only stick
                // out where there are no floats.
                let fits = match rtl {
                    false => {
                        let end = room.0 + used - EPS;
                        end <= z && (a <= own.0 || end <= own.1.max(cx + cw))
                    }
                    true => {
                        let end = room.1 - used + EPS;
                        end >= a && (z >= own.1 || end >= own.0.min(cx))
                    }
                };
                if !fits {
                    if let Some(y) = fl.floats.below(fl.y) {
                        (fl.y, tall) = (y, 1.0);
                        continue;
                    }
                }
            }
            let laid = self.layout_root(id, used, None, cb, full);
            if self.stopped || laid.h <= tall || fl.floats.space(fl.y, laid.h) == (a, z) {
                return (laid, used, beside.then_some(room));
            }
            tall = laid.h;
        }
    }
}
