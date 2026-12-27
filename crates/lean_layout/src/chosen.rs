//! Selected text that looks as `::selection` says: its background is behind the
//! letters, and those have a colour of their own. What has no such style is
//! marked by whoever shows the page, above it.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_paint::FontContext;
use lean_style::ComputedStyle;

use crate::boxes::{Frag, Kind, DEAD, NONE};
use crate::hit::TextPosition;
use crate::paint::Painter;
use crate::paint_box::color;
use crate::places::BoxIndex;
use crate::{LayoutResult, Rect};

/// The parts of the text of boxes that are selected, and their style.
#[derive(Default)]
pub(crate) struct Chosen(HashMap<u32, (usize, usize, Rc<ComputedStyle>)>);

impl LayoutResult {
    /// Has the text from one place to another painted in the styles that
    /// `styles` gives for elements, in document order. Returns the rectangles
    /// as [`selection_rects`](Self::selection_rects) does: all, and those
    /// without a style. The last is whether the page looks different now.
    pub fn choose(
        &mut self,
        doc: &Document,
        fonts: &FontContext,
        from: TextPosition,
        to: TextPosition,
        styles: impl FnOnce(&[NodeId]) -> Vec<Option<Rc<ComputedStyle>>>,
    ) -> (Vec<Rect>, Vec<Rect>, bool) {
        let parts = self.selected_parts(doc, from, to);
        let element = |id: u32| {
            let node = NodeId::from_index(self.tree.b(id).node as usize)?;
            doc.parent(node).filter(|p| doc.is_element(*p))
        };
        let of: Vec<Option<NodeId>> = parts.iter().map(|p| element(p.0)).collect();
        let mut all: Vec<NodeId> = of.iter().flatten().copied().collect();
        all.dedup();
        let found = styles(&all);
        let known: HashMap<NodeId, &Rc<ComputedStyle>> = all
            .iter()
            .zip(&found)
            .filter_map(|(n, s)| Some((*n, s.as_ref()?)))
            .collect();
        let mut chosen = HashMap::new();
        let mut plain = Vec::new();
        for (part, node) in parts.iter().zip(of) {
            match node.and_then(|n| known.get(&n)) {
                Some(style) => {
                    chosen.insert(part.0, (part.1, part.2, (*style).clone()));
                }
                None => plain.push(*part),
            }
        }
        let rects = self.part_rects(fonts, &parts);
        let plain = match chosen.is_empty() {
            true => rects.clone(),
            false => self.part_rects(fonts, &plain),
        };
        (rects, plain, self.set_chosen(chosen))
    }

    /// The same for the text of a control, from one of its characters to another, in this
    /// style. `None` if there is no such text, or it cannot be painted that way.
    pub fn choose_in_field(&mut self, node: NodeId, (from, to): (usize, usize), style: &Rc<ComputedStyle>, index: &mut BoxIndex) -> Option<bool> {
        let id = *self.boxes_of(node, index).first()?;
        let t = &self.tree;
        let control = t.boxes.get(id as usize).filter(|b| b.kind == Kind::Control && b.extra & DEAD == 0 && !t.turns)?;
        let first = t.boxes.get(control.first as usize)?.first;
        t.boxes.get(first as usize).filter(|b| b.kind == Kind::Text && b.next == NONE)?;
        let (start, stop) = self.text_range(first)?;
        let shown = t.text.get(start..stop)?;
        let at = |n: usize| shown.char_indices().nth(n).map_or(stop, |c| start + c.0);
        let part = (at(from), at(to), style.clone());
        Some(self.set_chosen(HashMap::from([(first, part)])))
    }

    /// Nothing is selected any more. Returns whether the page looks different.
    pub fn choose_nothing(&mut self) -> bool {
        self.set_chosen(HashMap::new())
    }

    fn set_chosen(&mut self, new: HashMap<u32, (usize, usize, Rc<ComputedStyle>)>) -> bool {
        let same = match &self.chosen {
            None => new.is_empty(),
            Some(old) => old.0 == new,
        };
        if !same {
            self.chosen = (!new.is_empty()).then(|| Box::new(Chosen(new)));
        }
        !same
    }
}

impl<'a> Painter<'a> {
    /// Paints some text of which a part may be selected, on a line from `top`
    /// that is `height` high.
    #[cold]
    pub(crate) fn text_with_chosen(
        &mut self,
        f: &Frag,
        (x, y): (f32, f32),
        (top, height): (f32, f32),
    ) {
        let r = self.r;
        let (a, z) = (f.a as usize, (f.a + f.b) as usize);
        let part = r.chosen.as_ref().and_then(|c| c.0.get(&f.id));
        let Some((first, end, style)) = part.filter(|p| p.0 < z && p.1 > a && p.0 < p.1) else {
            if !self.text_with_marks(f, (x, y), (top, height), None) {
                self.text(f, x, y);
            }
            return;
        };
        if r.marked.is_some() && self.text_with_marks(f, (x, y), (top, height), Some((*first, *end, &**style))) {
            return;
        }
        let whole = *first <= a && *end >= z;
        let (left, right) = match whole {
            true => (0.0, f.w),
            false => {
                let edges = self.ordered_edges(f);
                let side = |at: usize| {
                    let at = at.clamp(a, z) - a;
                    edges.iter().find(|e| e.0 >= at).map_or(0.0, |e| e.1)
                };
                let (one, other) = (side(*first), side(*end));
                (one.min(other), one.max(other))
            }
        };
        if !whole {
            // Letters may go beyond their room on both ends.
            let far = 1e4;
            for (from, to) in [(-far, left), (right, f.w + far)] {
                self.clip_to(Rect::new(x + from, y - far, to - from, 2.0 * far));
                self.text(f, x, y);
                self.unclip();
            }
        }
        let area = Rect::new(x + left, top, right - left, height);
        let mut ground = color(style.visual.background_color, style);
        ground.a = (f32::from(ground.a) * self.inline_opacity(f.id)).round() as u8;
        if ground.a > 0 {
            self.list.fill_rect(area, ground);
        }
        if !whole {
            self.clip_to(Rect::new(area.x, y - 1e4, area.width, 2e4));
        }
        self.chosen = Some(&**style);
        self.text(f, x, y);
        self.chosen = None;
        if !whole {
            self.unclip();
        }
    }
}
