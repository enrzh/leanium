//! Parts of the text that script has marked, painted as `::highlight()` says. They may lie over
//! each other, and what is selected lies over all of them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use lean_dom::{Document, NodeId};
use lean_style::ComputedStyle;

use crate::boxes::Frag;
use crate::hit::{pairs, TextPosition};
use crate::looks;
use crate::paint::Painter;
use crate::paint_box::color;
use crate::{LayoutResult, Rect};

/// Something marked, from one place to a later one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    /// Which highlight, by its place in the order they are painted in.
    pub which: u32,
    /// Where it begins.
    pub from: TextPosition,
    /// Where it ends.
    pub to: TextPosition,
}

/// Marks over the same text of which all are seen.
const MAX_OVER: usize = 32;
/// Marks of text nodes, for those that go over several nodes.
const MAX_SPREAD: usize = 1 << 20;

/// A part of the text of a box, and what lies over it, the lowest first.
struct Piece {
    from: usize,
    to: usize,
    styles: Vec<Rc<ComputedStyle>>,
}

impl PartialEq for Piece {
    fn eq(&self, other: &Piece) -> bool {
        let mut both = self.styles.iter().zip(&other.styles);
        (self.from, self.to, self.styles.len()) == (other.from, other.to, other.styles.len()) && both.all(|(a, b)| Rc::ptr_eq(a, b) || a == b)
    }
}

/// By the box, in the order of the text, none over another one.
#[derive(Default, PartialEq)]
pub(crate) struct Marked(HashMap<u32, Vec<Piece>>);

impl LayoutResult {
    /// Has these painted from now on, and no others. `styles` gives what a highlight looks like in
    /// each of some elements. Returns whether the page looks different.
    pub fn mark(&mut self, doc: &Document, marks: &[Mark], mut styles: impl FnMut(u32, &[NodeId]) -> Vec<Option<Rc<ComputedStyle>>>) -> bool {
        let found = if marks.is_empty() { HashMap::new() } else { self.marked_boxes(doc, marks) };
        // The elements that each highlight is in, in the order of the boxes.
        let mut wanted: BTreeMap<u32, Vec<NodeId>> = BTreeMap::new();
        let mut boxes: Vec<(&u32, &Vec<(u32, usize, usize)>)> = found.iter().collect();
        boxes.sort_unstable_by_key(|(id, _)| **id);
        let element = |id: u32| {
            let node = NodeId::from_index(self.tree.b(id).node as usize)?;
            doc.parent(node).filter(|p| doc.is_element(*p))
        };
        for (id, parts) in &boxes {
            let Some(element) = element(**id) else { continue };
            for (which, ..) in *parts {
                let all = wanted.entry(*which).or_default();
                if all.last() != Some(&element) {
                    all.push(element);
                }
            }
        }
        let mut looks: HashMap<(u32, NodeId), Rc<ComputedStyle>> = HashMap::new();
        for (which, elements) in wanted {
            let found = styles(which, &elements);
            looks.extend(elements.iter().zip(found).filter_map(|(n, s)| Some(((which, *n), s?))));
        }
        let mut new = HashMap::new();
        for (id, parts) in boxes {
            let Some(element) = element(*id) else { continue };
            let styled = parts.iter().filter_map(|p| Some((p.1, p.2, looks.get(&(p.0, element))?)));
            let pieces = pieces(styled.collect());
            if !pieces.is_empty() {
                new.insert(*id, pieces);
            }
        }
        let new = (!new.is_empty()).then(|| Box::new(Marked(new)));
        let differs = self.marked != new;
        if differs {
            self.marked = new;
        }
        differs
    }

    /// The boxes with something marked in them: which highlight, and the part of the text.
    fn marked_boxes(&self, doc: &Document, marks: &[Mark]) -> HashMap<u32, Vec<(u32, usize, usize)>> {
        // By the text node.
        let mut of: HashMap<u32, Vec<u32>> = HashMap::new();
        let (mut begins, mut ends): (HashMap<NodeId, Vec<u32>>, HashMap<NodeId, Vec<u32>>) = Default::default();
        for (i, mark) in marks.iter().enumerate() {
            if mark.from.node == mark.to.node {
                of.entry(mark.from.node.index() as u32).or_default().push(i as u32);
            } else {
                begins.entry(mark.from.node).or_default().push(i as u32);
                ends.entry(mark.to.node).or_default().push(i as u32);
            }
        }
        if !begins.is_empty() {
            // Mapping element boundaries to nearby text can reverse an image-only range.
            // Compare in this layout's tree order, including for slotted text.
            let order: HashMap<_, _> = self.nodes(doc).descendants(doc.root()).enumerate()
                .filter(|(_, n)| doc.is_text(*n) && (begins.contains_key(n) || ends.contains_key(n)))
                .map(|(i, n)| (n, i)).collect();
            for (node, starts) in &mut begins {
                starts.retain(|i| {
                    let end = marks[*i as usize].to.node;
                    order
                        .get(node)
                        .zip(order.get(&end))
                        .is_some_and(|(a, b)| a < b)
                });
            }
            let mut open: Vec<u32> = Vec::new();
            let mut room = MAX_SPREAD;
            for n in self.nodes(doc).descendants(doc.root()).filter(|n| doc.is_text(*n)) {
                open.extend(begins.remove(&n).unwrap_or_default());
                if open.is_empty() {
                    if begins.is_empty() {
                        break;
                    }
                    continue;
                }
                let Some(left) = room.checked_sub(open.len()) else { break };
                room = left;
                of.entry(n.index() as u32).or_default().extend(&open);
                if let Some(over) = ends.get(&n) {
                    let over: HashSet<&u32> = over.iter().collect();
                    open.retain(|i| !over.contains(i));
                }
            }
        }
        let mut out: HashMap<u32, Vec<(u32, usize, usize)>> = HashMap::new();
        self.texts_until(|id| {
            let node = self.tree.b(id).node;
            if let Some(those) = of.get(&node) {
                let parts = self.marked_parts(doc, id, those.iter().filter_map(|i| marks.get(*i as usize)));
                if !parts.is_empty() {
                    out.insert(id, parts);
                }
            }
            false
        });
        out
    }

    /// The parts of the text of a box that these marks are over.
    fn marked_parts<'m>(&self, doc: &Document, id: u32, marks: impl Iterator<Item = &'m Mark>) -> Vec<(u32, usize, usize)> {
        let t = &self.tree;
        let b = *t.b(id);
        let node = NodeId::from_index(b.node as usize);
        let Some(((start, stop), source)) = self.text_range(id).zip(node.and_then(|n| doc.text(n))) else { return Vec::new() };
        let Some((shown, st)) = t.text.get(start..stop).zip(self.styles.get(b.style as usize)) else { return Vec::new() };
        let (from, piece) = self.piece(id, source);
        let all = pairs(shown, piece, st);
        let at = |place: &TextPosition| {
            let i = all.partition_point(|p| from + p.1 < place.offset);
            start + all.get(i).map_or(shown.len(), |p| p.0)
        };
        let part = |mark: &Mark| {
            let first = if Some(mark.from.node) == node { at(&mark.from) } else { start };
            let end = if Some(mark.to.node) == node { at(&mark.to) } else { stop };
            (first < end).then_some((mark.which, first, end))
        };
        let mut out: Vec<_> = marks.filter_map(part).collect();
        // Union each highlight before replacing its identity with its style.
        out.sort_unstable();
        out.dedup_by(|next, prev| {
            if next.0 != prev.0 || next.1 > prev.2 {
                return false;
            }
            prev.2 = prev.2.max(next.2);
            true
        });
        out
    }
}

/// Cuts the text where something begins or ends. A later one lies over an earlier one of the same
/// place in the order; `parts` have been sorted by that.
fn pieces(parts: Vec<(usize, usize, &Rc<ComputedStyle>)>) -> Vec<Piece> {
    if let [(from, to, style)] = parts[..] {
        return vec![Piece { from, to, styles: vec![style.clone()] }];
    }
    let mut edges: Vec<(usize, bool, usize)> = Vec::with_capacity(parts.len() * 2);
    for (i, part) in parts.iter().enumerate() {
        edges.extend([(part.0, true, i), (part.1, false, i)]);
    }
    edges.sort_unstable();
    let mut open: std::collections::BTreeSet<usize> = Default::default();
    let mut out: Vec<Piece> = Vec::new();
    let mut last = 0;
    for (at, begins, i) in edges {
        if at > last && !open.is_empty() {
            let mut styles: Vec<_> = open.iter().rev().take(MAX_OVER).filter_map(|i| Some(parts.get(*i)?.2.clone())).collect();
            styles.reverse();
            out.push(Piece { from: last, to: at, styles });
        }
        last = at;
        if begins {
            open.insert(i);
        } else {
            open.remove(&i);
        }
    }
    out
}

impl<'a> Painter<'a> {
    /// Paints some text of which parts may be marked and selected, on a line from `top` that is
    /// `height` high. `false` if none of it is marked: nothing is painted then.
    #[cold]
    pub(crate) fn text_with_marks(&mut self, f: &Frag, (x, y): (f32, f32), (top, height): (f32, f32), selected: Option<(usize, usize, &'a ComputedStyle)>) -> bool {
        let r = self.r;
        let (a, z) = (f.a as usize, (f.a + f.b) as usize);
        let Some(all) = r.marked.as_ref().and_then(|m| m.0.get(&f.id)) else { return false };
        let first = all.partition_point(|p| p.to <= a);
        let here: Vec<&'a Piece> = all.iter().skip(first).take_while(|p| p.from < z).collect();
        if here.is_empty() || a >= z {
            return false;
        }
        let selected = selected.filter(|s| s.0 < z && s.1 > a && s.0 < s.1);
        let mut cuts: Vec<usize> = here.iter().flat_map(|p| [p.from, p.to]).chain(selected.iter().flat_map(|s| [s.0, s.1])).collect();
        cuts.extend([a, z]);
        cuts.iter_mut().for_each(|c| *c = (*c).clamp(a, z));
        cuts.sort_unstable();
        cuts.dedup();
        let Some(text) = self.t.text.get(a..z) else { return false };
        let lead = self.t.leads.get(&f.id).filter(|_| self.lead);
        let style = lead.map_or(self.t.b(f.id).style, |l| l.style);
        let runs = self.shape(style, f.rtl, text);
        let mut edges = Self::run_edges(f, text, &runs);
        edges.sort_unstable_by_key(|e| e.0);
        let mut edges = edges.into_iter().peekable();
        let mut side = |at: usize| {
            while edges.next_if(|e| e.0 < at - a).is_some() {}
            edges.peek().map_or(0.0, |e| e.1)
        };
        // Keep visual positions while walking clusters in logical order.
        let mut glyphs = Vec::new();
        for (i, run) in runs.iter().enumerate() {
            let at = glyphs.len();
            glyphs.extend(run.glyphs.iter().map(|g| (i, 0.0, *g)));
            if f.rtl {
                glyphs[at..].reverse();
            }
        }
        glyphs.sort_by_key(|g| g.2.cluster);
        if f.h != 0.0 {
            let mut end = text.len();
            for cluster in glyphs.chunk_by_mut(|a, b| a.2.cluster == b.2.cluster).rev() {
                let at = cluster[0].2.cluster as usize;
                let last = if f.rtl { 0 } else { cluster.len() - 1 };
                cluster[last].2.x_advance += f.h * crate::words::gaps(text, at, end) as f32;
                end = at;
            }
        }
        let mut pen = 0.0;
        for i in 0..glyphs.len() {
            let i = if f.rtl { glyphs.len() - 1 - i } else { i };
            glyphs[i].1 = pen;
            pen += glyphs[i].2.x_advance;
        }
        let mut start = 0;
        let mut end = 0;
        let mut here = here.into_iter().peekable();
        let far = 1e4;
        // Letters may go beyond their room on both ends.
        for (from, to) in [(-far, 0.0), (f.w, f.w + far)] {
            self.clip_to(Rect::new(x + from, y - far, to - from, 2.0 * far));
            self.text(f, x, y);
            self.unclip();
        }
        let fade = self.inline_opacity(f.id);
        let own = looks::ink(self.st(f.id));
        let mut over: Vec<&'a ComputedStyle> = Vec::new();
        for (from, to) in cuts.iter().zip(cuts.iter().skip(1)).map(|(a, b)| (*a, *b)) {
            over.clear();
            while here.next_if(|p| p.to <= from).is_some() {}
            if let Some(piece) = here
                .peek()
                .copied()
                .filter(|p| p.from <= from && to <= p.to)
            {
                over.extend(piece.styles.iter().map(|s| &**s));
            }
            over.extend(selected.filter(|s| s.0 <= from && to <= s.1).map(|s| s.2));
            let (one, other) = (side(from), side(to));
            let (left, right) = (one.min(other), one.max(other));
            let area = Rect::new(x + left, top, right - left, height);
            for style in &over {
                let mut ground = color(style.visual.background_color, style);
                ground.a = (f32::from(ground.a) * fade).round() as u8;
                if ground.a > 0 {
                    self.list.fill_rect(area, ground);
                }
            }
            // A cut inside a ligature needs the same cluster on both sides.
            while end < glyphs.len() && (glyphs[end].2.cluster as usize) < to - a {
                end += 1;
            }
            let mut part = Vec::new();
            for group in glyphs[start..end].chunk_by(|a, b| a.0 == b.0) {
                let run = &runs[group[0].0];
                let mut letters: Vec<_> = group.iter().map(|g| g.2).collect();
                if f.rtl {
                    letters.reverse();
                }
                let offset = group[if f.rtl { group.len() - 1 } else { 0 }].1;
                let advance = letters.iter().map(|g| g.x_advance).sum();
                part.push((
                    offset,
                    lean_paint::ShapedRun {
                        glyphs: letters,
                        advance,
                        text_range: from - a..to - a,
                        ..*run
                    },
                ));
            }
            start = end;
            if end > 0
                && glyphs
                    .get(end)
                    .is_none_or(|g| g.2.cluster as usize > to - a)
            {
                // Bound repeats for pathological combining sequences.
                while start > 0
                    && end - start < 64
                    && glyphs[start - 1].2.cluster == glyphs[end - 1].2.cluster
                {
                    start -= 1;
                }
            }
            self.marked_runs = Some(part);
            self.clip_to(Rect::new(area.x, y - far, area.width, 2.0 * far));
            // The uppermost that gives the letters another colour does so for all.
            let top = over.iter().rposition(|s| looks::ink(s) != own).or(over.len().checked_sub(1));
            self.chosen = top.map(|i| over.remove(i));
            self.below = std::mem::take(&mut over);
            self.text(f, x, y);
            self.marked_runs = None;
            self.chosen = None;
            over = std::mem::take(&mut self.below);
            self.unclip();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_only_range_does_not_open_a_highlight() {
        let p = crate::tests::page("before<img>after<b>tail</b>");
        let at = |word: &str, offset| {
            let node = p
                .doc
                .descendants(p.doc.root())
                .find(|&n| p.doc.text(n) == Some(word))
                .unwrap();
            TextPosition { node, offset }
        };
        let mark = Mark { which: 0, from: at("after", 0), to: at("before", 6) };
        assert!(p.out.marked_boxes(&p.doc, &[mark]).is_empty());
    }

    #[test]
    fn only_overlaps_of_the_same_highlight_are_united() {
        let p = crate::tests::page("abcdefgh");
        let node = p
            .doc
            .descendants(p.doc.root())
            .find(|&n| p.doc.text(n) == Some("abcdefgh"))
            .unwrap();
        let at = |offset| TextPosition { node, offset };
        let mark = |which, a, b| Mark { which, from: at(a), to: at(b) };
        let boxes = p.out.marked_boxes(&p.doc, &[mark(1, 3, 8), mark(1, 0, 5), mark(2, 0, 8)]);
        let parts = boxes.values().next().unwrap();
        assert_eq!(parts.len(), 2);
        let start = parts[0].1;
        assert_eq!(parts, &[(1, start, start + 8), (2, start, start + 8)]);
    }

    #[test]
    fn alternating_marks_record_linear_glyphs() {
        let mut p = crate::tests::page(&format!("<pre>{}</pre>", "a".repeat(512)));
        let node = p
            .doc
            .descendants(p.doc.root())
            .find(|&n| p.doc.text(n).is_some_and(|t| t.len() == 512))
            .unwrap();
        let at = |offset| TextPosition { node, offset };
        let marks: Vec<_> = (0..512).step_by(2).map(|i| Mark { which: 0, from: at(i), to: at(i+1) }).collect();
        assert!(p.out.mark(&p.doc, &marks, |_, ids| vec![Some(Rc::new(ComputedStyle::default())); ids.len()]));
        let list = p.out.display_list(&crate::tests::fonts(), Rect::new(0.0, 0.0, 8000.0, 600.0));
        let total: usize = list.text_runs().iter().map(|r| list.glyphs(r).len()).sum();
        assert!((512..=2048).contains(&total), "{total}");
    }

    #[test]
    fn text_is_cut_where_something_begins_or_ends() {
        let [one, two] = [1.0, 2.0].map(|size| {
            let mut style = ComputedStyle::default();
            Rc::make_mut(&mut style.text).font_size = size;
            Rc::new(style)
        });
        let all = pieces(vec![(2, 8, &one), (4, 6, &two), (6, 10, &two), (20, 21, &one)]);
        let sizes = |p: &Piece| p.styles.iter().map(|s| s.text.font_size as u8).collect::<Vec<_>>();
        let seen: Vec<_> = all.iter().map(|p| (p.from, p.to, sizes(p))).collect();
        assert_eq!(seen, [(2, 4, vec![1]), (4, 6, vec![1, 2]), (6, 8, vec![1, 2]), (8, 10, vec![2]), (20, 21, vec![1])]);
    }
}
