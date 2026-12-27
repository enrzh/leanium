//! Where a range of the document is in the window, for `Range.getClientRects`.

use std::collections::HashSet;

use lean_dom::{Document, NodeId, StaticRange};
use lean_layout::TextPosition;
use lean_paint::Rect;

use crate::places::{carriers, stuck, Places};

/// Nodes of a range that are looked at.
const MAX_NODES: usize = 50_000;

/// Bytes for so many UTF-16 units.
fn bytes(text: &str, units: usize) -> usize {
    let mut seen = 0;
    let end = text.char_indices().find(|(_, c)| {
        let here = seen >= units;
        seen += c.len_utf16();
        here
    });
    end.map_or(text.len(), |(at, _)| at)
}

/// The next node in the order of the document after all that is in this one.
fn after(doc: &Document, node: NodeId) -> Option<NodeId> {
    std::iter::successors(Some(node), |n| doc.parent(*n)).find_map(|n| doc.next_sibling(n))
}

/// What a range has a box of.
enum Part {
    /// An element that is in it as a whole.
    Element(NodeId),
    /// The piece of a text with this number.
    Text(NodeId, usize),
}

impl Places<'_> {
    /// See [`JsHost::range_rects`](lean_js::JsHost::range_rects).
    pub fn range_rects(&self, range: &StaticRange) -> Vec<[f64; 4]> {
        let (start, end) = (range.start, range.end);
        let doc = self.doc;
        if range.collapsed() {
            return doc.text(start.node).and_then(|text| self.caret_in(start.node, text, bytes(text, start.offset))).into_iter().collect();
        }
        let first = match doc.is_text(start.node) {
            true => Some(start.node),
            false => doc.children(start.node).nth(start.offset).or_else(|| after(doc, start.node)),
        };
        // The first node that is not in it any more. The text that it ends in is.
        let stop = match doc.is_text(end.node) {
            true => after(doc, end.node),
            false => doc.children(end.node).nth(end.offset).or_else(|| after(doc, end.node)),
        };
        // They go on behind the end.
        let open: HashSet<NodeId> = std::iter::successors(Some(end.node), |n| doc.parent(*n)).collect();
        let (mut parts, mut pieces) = (Vec::new(), Vec::new());
        let mut around: Option<NodeId> = None;
        let next = |n: &NodeId| doc.first_child(*n).or_else(|| after(doc, *n));
        for n in std::iter::successors(first, next).take_while(|n| Some(*n) != stop).take(MAX_NODES) {
            if let Some(text) = doc.text(n).filter(|_| doc.is_text(n)) {
                let from = if n == start.node { bytes(text, start.offset) } else { 0 };
                let to = if n == end.node { bytes(text, end.offset) } else { text.len() };
                if from < to {
                    parts.push(Part::Text(n, pieces.len()));
                    pieces.push((TextPosition { node: n, offset: from }, TextPosition { node: n, offset: to }));
                }
            } else if doc.is_element(n) && !open.contains(&n) {
                // One in another that is in it as well does not count.
                let inner = around.is_some_and(|a| std::iter::successors(doc.parent(n), |n| doc.parent(*n)).any(|n| n == a));
                if !inner {
                    around = Some(n);
                    parts.push(Part::Element(n));
                }
            }
        }
        let texts = if pieces.is_empty() { Vec::new() } else { self.layout.text_rects(doc, self.fonts, &pieces, None) };
        let mut out = Vec::new();
        for part in parts {
            match part {
                Part::Element(n) => out.extend(self.bounds(n)),
                Part::Text(n, i) => {
                    let Some(rects) = texts.get(i).filter(|r| !r.is_empty()) else { continue };
                    let by = self.from_page(n);
                    out.extend(rects.iter().map(|r| in_window(*r, by)));
                }
            }
        }
        out
    }

    /// The place between two letters: as high as the line, without width.
    fn caret_in(&self, node: NodeId, text: &str, at: usize) -> Option<[f64; 4]> {
        let (before, behind) = (text.get(..at)?, text.get(at..)?);
        let place = |offset| TextPosition { node, offset };
        let next = behind.chars().next().map(|c| (place(at), place(at + c.len_utf8())));
        let last = before.chars().next_back().map(|c| (place(at - c.len_utf8()), place(at)));
        let of = |piece: Option<(TextPosition, TextPosition)>| {
            let rects = self.layout.text_rects(self.doc, self.fonts, &[piece?], None);
            rects.first()?.first().copied()
        };
        let r = of(next).map(|r| Rect { width: 0.0, ..r });
        let r = r.or_else(|| of(last).map(|r| Rect { x: r.right(), width: 0.0, ..r }))?;
        Some(in_window(r, self.from_page(node)))
    }

    /// How far a text is moved from its place in the page to the one in the window.
    fn from_page(&self, node: NodeId) -> (f32, f32) {
        let Some(holder) = self.doc.flat_parent(node) else { return (-self.scroll.0, -self.scroll.1) };
        // Itself counts as well: it may be what is fixed.
        let fixed = carriers(self.doc, self.styles, holder, |_, _| true);
        let (x, y) = if fixed { (0.0, 0.0) } else { self.scroll };
        let by = stuck(self.layout, self.fonts, &mut self.index.borrow_mut(), self.scroll, holder);
        (by.0 - x, by.1 - y)
    }
}

fn in_window(r: Rect, by: (f32, f32)) -> [f64; 4] {
    [r.x + by.0, r.y + by.1, r.width, r.height].map(f64::from)
}
