//! Where the characters of a `<text>` are, in its own units. Scripts count
//! them in UTF-16.
//!
//! SEAM: lists of positions count with their first one, and what follows a
//! path, is turned or is set from top to bottom is measured as if it were not.

use lean_dom::NodeId;
use lean_paint::{Rect, ShapeOptions};
use lean_style::Display;

use super::{paint_value, union, Parts, MAX_DEPTH};
use crate::svg::paint_text;

struct Cell {
    owner: NodeId,
    x: f32,
    y: f32,
    width: f32,
    /// Above and below the baseline.
    ascent: f32,
    descent: f32,
    /// Belongs to what is asked for.
    selected: bool,
}

#[derive(Default)]
pub(super) struct Labels {
    cells: Vec<Cell>,
    /// Where the next one goes.
    x: f32,
    y: f32,
    /// The first cell that is aligned with those after it, and how much of
    /// their width is before the position.
    chunk: usize,
    anchor: f32,
    /// The last one is a space that ends the text if nothing else comes.
    space: bool,
}

impl Labels {
    fn align(&mut self) {
        let Some(first) = self.cells.get(self.chunk) else { return };
        let shift = self.anchor * (self.x - first.x);
        for c in self.cells.iter_mut().skip(self.chunk) {
            c.x -= shift;
        }
        self.chunk = self.cells.len();
    }

    /// The element whose text is at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<NodeId> {
        let at = |c: &&Cell| x >= c.x && x < c.x + c.width && y >= c.y - c.ascent && y < c.y + c.descent;
        self.cells.iter().rev().find(at).map(|c| c.owner)
    }

    pub fn bounds(&self) -> Rect {
        let all = self.cells.iter().map(|c| Rect::new(c.x, c.y - c.ascent, c.width, c.ascent + c.descent));
        all.reduce(|a, b| union(&a, &b)).unwrap_or_default()
    }

    /// `count`; `length` with the first one and how many; `cell` with its
    /// number, which gives the start and the size of its box above and below.
    pub fn answer(&self, question: &str) -> Option<String> {
        let mut words = question.split_ascii_whitespace();
        let kind = words.next()?;
        let mut index = || words.next()?.parse::<usize>().ok();
        Some(match kind {
            "count" => self.cells.len().to_string(),
            "length" => {
                let (from, count) = (index()?, index()?);
                self.cells.iter().skip(from).take(count).map(|c| c.width).sum::<f32>().to_string()
            }
            "cell" => {
                let c = self.cells.get(index()?)?;
                format!("{} {} {} {} {}", c.x, c.y, c.width, c.ascent, c.descent)
            }
            _ => return None,
        })
    }

    fn append(&mut self, p: &mut Parts<'_>, node: NodeId, selected: bool, input: &str) -> Option<()> {
        // What it costs to shape it.
        p.left = p.left.checked_sub(input.len().div_ceil(4))?;
        let mut text = String::new();
        for c in input.chars() {
            if !matches!(c, ' ' | '\t' | '\n' | '\r') {
                self.space = false;
                text.push(c);
            } else if !self.space && !(self.cells.is_empty() && text.is_empty()) {
                self.space = true;
                text.push(' ');
            }
        }
        if text.is_empty() {
            return Some(());
        }
        let style = &p.styles.get(node)?.text;
        let size = style.font_size;
        let options = ShapeOptions {
            letter_spacing: style.letter_spacing,
            word_spacing: style.word_spacing,
            ..ShapeOptions::default()
        };
        let runs = p.fonts?.shape_with(&text, &lean_layout::font_request(style), size, &options);
        // By the byte that a cluster starts at.
        let mut widths: Vec<Option<f32>> = vec![None; text.len()];
        let (mut ascent, mut descent) = (0.0f32, 0.0f32);
        for run in &runs {
            (ascent, descent) = (ascent.max(run.ascent), descent.max(run.descent));
            for g in &run.glyphs {
                if let Some(w) = widths.get_mut(g.cluster as usize) {
                    *w = Some(w.unwrap_or(0.0) + g.x_advance);
                }
            }
        }
        let known = !runs.is_empty();
        if !known {
            (ascent, descent) = (size * 0.8, size * 0.2);
        }
        let down = match paint_value(p.doc, p.styles, node, "dominant-baseline").as_deref() {
            Some("middle") => size * 0.26,
            Some("central") => (ascent - descent) / 2.0,
            Some("hanging") => ascent * 0.8,
            Some("text-before-edge" | "text-top") => ascent,
            Some("text-after-edge" | "text-bottom" | "ideographic") => -descent,
            _ => 0.0,
        };
        (ascent, descent) = (ascent - down, descent + down);
        let mut chars = text.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            // All characters of a cluster share its width.
            let mut units = c.len_utf16();
            while let Some((_, c)) = chars.next_if(|(i, _)| known && widths.get(*i) == Some(&None)) {
                units += c.len_utf16();
            }
            let width = widths.get(i).copied().flatten().unwrap_or(if known { 0.0 } else { size * 0.6 }) / units as f32;
            for _ in 0..units {
                self.cells.push(Cell { owner: node, x: self.x, y: self.y, width, ascent, descent, selected });
                self.x += width;
            }
        }
        Some(())
    }

    fn visit(&mut self, p: &mut Parts<'_>, node: NodeId, target: NodeId, selected: bool, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let doc = p.doc;
        let selected = selected || node == target;
        let around = p.around;
        let (x, y) = (p.first(node, "x", around.0), p.first(node, "y", around.1));
        if depth == 0 || x.is_some() || y.is_some() {
            self.align();
            (self.x, self.y) = (x.unwrap_or(self.x), y.unwrap_or(self.y));
            self.anchor = match paint_text(doc, p.styles, node, "text-anchor").as_deref() {
                Some("end") => 1.0,
                Some("middle") => 0.5,
                _ => 0.0,
            };
        }
        self.x += p.first(node, "dx", around.0).unwrap_or(0.0);
        self.y += p.first(node, "dy", around.1).unwrap_or(0.0);
        for child in doc.children(node) {
            p.left = p.left.checked_sub(1)?;
            if let Some(text) = doc.text(child).filter(|_| doc.is_text(child)) {
                self.append(p, node, selected, text)?;
            } else if matches!(doc.tag_name(child), Some("tspan" | "a" | "textPath"))
                && p.styles.get(child).is_none_or(|s| s.layout.display != Display::None)
            {
                self.visit(p, child, target, selected, depth + 1)?;
            }
        }
        Some(())
    }
}

impl Parts<'_> {
    /// The first of the lengths of `x`, `dy` and the like of a text.
    fn first(&self, node: NodeId, name: &str, whole: f32) -> Option<f32> {
        let list = self.doc.attr_by_name(node, name)?;
        let one = list.split(|c: char| c.is_ascii_whitespace() || c == ',').find(|v| !v.is_empty())?;
        super::lengths::length(one, whole, self.styles.get(node).map_or(16.0, |s| s.text.font_size))
    }

    /// The characters of a text or a part of one. `None` if it is not drawn or
    /// there are no fonts.
    pub(super) fn text(&mut self, node: NodeId) -> Option<Labels> {
        self.fonts?;
        self.styles.get(node)?;
        let doc = self.doc;
        let mut around = std::iter::once(node).chain(doc.ancestors(node)).take(MAX_DEPTH);
        let root = around.find(|n| doc.tag_name(*n) == Some("text"))?;
        let mut labels = Labels::default();
        labels.visit(self, root, node, false, 0)?;
        if labels.space {
            if let Some(last) = labels.cells.pop() {
                labels.x -= last.width;
            }
        }
        labels.align();
        labels.cells.retain(|c| c.selected);
        Some(labels)
    }
}
