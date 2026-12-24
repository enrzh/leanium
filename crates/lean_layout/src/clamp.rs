//! Blocks that show only some of their lines: `line-clamp` and
//! `-webkit-line-clamp` (CSS Overflow 4 section 5).
//!
//! The lines are counted over all blocks inside that take part in the same
//! flow. What comes after the last one that shows has no place, just as if it
//! had never been laid out. If the number of lines depends on the height, the
//! content is measured first.

use lean_style::{BoxOrient, ComputedStyle, Continue, MaxLines};

use crate::boxes::*;
use crate::engine::Engine;
use crate::flow::Flow;

/// The state of the innermost block with this around what is laid out.
#[derive(Debug)]
pub struct Clamp {
    pub root: u32,
    /// Lines that may still come.
    pub left: u32,
    /// The rest is left out.
    pub done: bool,
    /// The lower edges of the lines so far, if they are only measured.
    bottoms: Option<Vec<f32>>,
}

/// Whether a block with this style leaves out what comes after some lines.
#[inline]
pub fn clamps(st: &ComputedStyle) -> bool {
    st.rare.extra.is_some() && has_clamp(st)
}

#[inline(never)]
fn has_clamp(st: &ComputedStyle) -> bool {
    let r = &st.rare;
    let x = st.extra();
    match x.continue_ {
        Continue::Normal => false,
        Continue::Legacy => {
            x.line_clamp.count().is_some()
                && x.box_orient == BoxOrient::Vertical
                && r.column_count.is_none()
                && r.column_width.is_none()
        }
        Continue::Collapse | Continue::Discard => {
            r.column_count.is_none() && r.column_width.is_none()
        }
    }
}

/// Whether floats inside of a block with this style end with its lines and do
/// not make it higher.
pub fn holds_floats(st: &ComputedStyle) -> bool {
    st.extra().continue_ != Continue::Legacy && clamps(st)
}

/// Lower than this is rounding.
const EPS: f32 = 0.05;
/// How often the lines are counted again because of edges below them.
const ROUNDS: u32 = 4;

impl Engine<'_> {
    /// Lays out the content of a block that [`clamps`] with `flow`. `limit` is
    /// the lower edge of the area for it, if that is known.
    pub fn flow_clamped(
        &mut self,
        id: u32,
        fl: &mut Flow,
        limit: Option<f32>,
        full: bool,
        flow: &mut dyn FnMut(&mut Self, &mut Flow, bool),
    ) {
        let st = self.st(id);
        let lines = st.extra().line_clamp;
        let by_height =
            st.extra().continue_ != Continue::Legacy && !matches!(lines, MaxLines::Count(_));
        let limit = limit.filter(|_| by_height);
        let mut left = lines.count().unwrap_or(u32::MAX).max(1);
        // Layout could not go on in the middle of this.
        if let Some(p) = &mut self.pace {
            p.hold += 1;
        }
        let start = fl.y;
        let mut run = |en: &mut Self, left: u32, measure: bool, full: bool| {
            let mut fl = Flow::new(start);
            let new = Clamp {
                root: id,
                left,
                done: false,
                bottoms: measure.then(Vec::new),
            };
            let old = en.clamp.replace(new);
            flow(en, &mut fl, full);
            fl.settle();
            let own = std::mem::replace(&mut en.clamp, old);
            (fl, own.and_then(|c| c.bottoms).unwrap_or_default())
        };
        if let Some(limit) = limit {
            self.probing += 1;
            let (whole, bottoms) = run(self, u32::MAX, true, false);
            if whole.y > limit + EPS {
                let fit = bottoms.iter().filter(|b| **b <= limit + EPS).count() as u32;
                left = left.min(fit.max(1));
                for _ in 0..ROUNDS {
                    if left == 1 || run(self, left, false, false).0.y <= limit + EPS {
                        break;
                    }
                    left -= 1;
                }
            }
            self.probing -= 1;
        }
        *fl = run(self, left, false, full).0;
        self.t.clamps_floats |= !fl.floats.is_empty() && holds_floats(st);
        if let Some(p) = &mut self.pace {
            p.hold -= 1;
        }
    }

    /// A line ends at `y`. Returns how many may come after it.
    pub fn count_line(&mut self, y: f32) -> u32 {
        let Some(c) = &mut self.clamp else {
            return u32::MAX;
        };
        if let Some(b) = &mut c.bottoms {
            b.push(y);
            return u32::MAX;
        }
        if c.left != u32::MAX {
            c.left -= u32::from(c.left > 0);
        }
        c.left
    }

    /// Whether there is content after a block, inside of what is clamped.
    pub fn goes_on(&self, id: u32) -> bool {
        let Some(root) = self.clamp.as_ref().map(|c| c.root) else {
            return false;
        };
        let mut at = id;
        while at != root && at != NONE {
            let b = self.t.b(at);
            let mut next = b.next;
            while next != NONE {
                if self.has_content(next) {
                    return true;
                }
                next = self.t.b(next).next;
            }
            at = b.parent;
        }
        false
    }

    fn has_content(&self, id: u32) -> bool {
        let mut open = vec![id];
        while let Some(at) = open.pop() {
            let b = self.t.b(at);
            if !b.in_flow() {
                continue;
            }
            if b.kind != Kind::Block {
                return true;
            }
            if b.has(INLINE_KIDS) {
                if self
                    .t
                    .ifcs
                    .get(b.aux as usize)
                    .is_some_and(|i| i.text_len > 0)
                {
                    return true;
                }
                continue;
            }
            let e = self.edges(at, 0.0);
            let l = &self.st(at).layout;
            if e.y() > 0.0 || !matches!(l.height, lean_style::Size::Auto) {
                return true;
            }
            open.extend(self.t.children(at));
        }
        false
    }

    /// A box after the last line that shows is nowhere.
    pub fn hide(&mut self, id: u32) {
        self.t.hidden.insert(id);
        self.unplace(id);
    }

    /// A box that may have been hidden has a place.
    #[inline]
    pub fn show(&mut self, id: u32) {
        if !self.t.hidden.is_empty() {
            self.t.hidden.remove(&id);
        }
    }

    /// Whether what holds an absolutely positioned box is [hidden](Self::hide).
    /// It does not matter where the box itself would be.
    pub fn is_hidden(&self, id: u32) -> bool {
        if self.t.hidden.is_empty() {
            return false;
        }
        let mut at = self.holder(id);
        while !self.t.hidden.is_empty() && at != NONE {
            if self.t.hidden.contains(&at) {
                return true;
            }
            at = self.t.b(at).parent;
        }
        false
    }
}
