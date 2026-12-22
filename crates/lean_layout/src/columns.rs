//! Multi-column layout (CSS Multi-column Layout 1).
//!
//! The content is laid out as one long column first. Then it is cut into
//! pieces that stay whole (lines, pictures, tables, boxes with their own
//! formatting context), and the pieces move to their columns. Blocks that
//! span columns keep the rectangle of their part in the first one.

use crate::boxes::*;
use crate::engine::{finite, Edges, Engine, Laid};
use crate::flow::Flow;

/// Something that is not cut, with its place in the long column.
#[derive(Clone, Copy)]
struct Piece {
    top: f32,
    bottom: f32,
    /// Where it moves.
    dx: f32,
    dy: f32,
    column: u32,
}

/// The result of cutting.
struct Cut {
    pieces: Vec<Piece>,
    /// For every box in document order whether it is cut itself.
    parts: Vec<bool>,
    /// The lower end of the columns.
    floor: f32,
}

/// Number, width and distance of the columns in a content box of width `cw`.
pub fn columns(st: &lean_style::ComputedStyle, cw: f32) -> (u32, f32, f32) {
    let r = &st.rare;
    let gap = finite(st.rare.column_gap.resolve(cw)).max(0.0);
    // `normal`; the style does not tell it from zero.
    let gap = if gap == 0.0 { st.text.font_size } else { gap };
    let most = r.column_count.map_or(1000, |n| n.clamp(1, 1000));
    let n = match r.column_width {
        Some(w) => (((cw + gap) / (w.max(1.0) + gap)).floor().max(1.0) as u32).min(most),
        None => most,
    };
    let w = (cw - gap * (n - 1) as f32) / n as f32;
    if w < 1.0 {
        return (1, cw, gap);
    }
    (n, w, gap)
}

/// Fills columns of height `h`; returns how many it takes.
fn fill(pieces: &mut [Piece], h: f32, step: f32) -> u32 {
    let (mut column, mut start) = (0, pieces.first().map_or(0.0, |p| p.top.min(0.0)));
    for p in pieces {
        if p.bottom - start > h + 0.1 && p.top > start {
            column += 1;
            start = p.top;
        }
        p.column = column;
        p.dx = column as f32 * step;
        p.dy = -start;
    }
    column + 1
}

impl Engine<'_> {
    /// Lays out the inside of a box with columns.
    pub fn layout_columns(&mut self, id: u32, w: f32, h: Option<f32>, e: &Edges) -> Laid {
        let cw = (w - e.x()).max(0.0);
        let (n, col, gap) = columns(self.st(id), cw);
        let mut fl = Flow::new(0.0);
        // Pieces are cut from finished lines, so this is never a dry run.
        self.flow_inside(id, &mut fl, 0.0, e.left(), col, None, true);
        fl.settle();
        let total = fl.y.max(fl.floats.bottom());
        let (mut pieces, mut parts) = (Vec::new(), Vec::new());
        self.cut_up(id, 0.0, &mut pieces, &mut parts);
        let step = if self.st(id).text.direction == lean_style::Direction::Rtl {
            -(col + gap)
        } else {
            col + gap
        };
        let mut high = match h {
            Some(h) => (h - e.y()).max(1.0),
            // As low as possible.
            None => {
                let tallest = pieces.iter().map(|p| p.bottom - p.top).fold(0.0, f32::max);
                let (mut low, mut high) = ((total / n as f32).max(tallest), total);
                if fill(&mut pieces, low, step) <= n {
                    high = low;
                }
                for _ in 0..12 {
                    if high - low < 0.5 {
                        break;
                    }
                    let middle = (low + high) / 2.0;
                    if fill(&mut pieces, middle, step) <= n {
                        high = middle;
                    } else {
                        low = middle;
                    }
                }
                high
            }
        };
        fill(&mut pieces, high, step);
        if h.is_none() {
            // The space that really is used, for one that was guessed.
            high = pieces
                .iter()
                .map(|p| p.bottom + p.dy)
                .fold(0.0, f32::max)
                .min(high.max(1.0));
        }
        for p in &mut pieces {
            if step < 0.0 {
                p.dx += (n - 1) as f32 * -step;
            }
            p.dy += e.top();
        }
        let cut = Cut {
            pieces,
            parts,
            floor: high + e.top(),
        };
        self.move_pieces(id, &cut, &mut (0, 0), (0.0, 0.0));
        let first = fl.first.map(|v| v + e.top());
        Laid {
            h: high + e.y(),
            first,
            last: first,
            ..Default::default()
        }
    }

    /// Whether a box is cut between its children or lines.
    fn cuttable(&self, id: u32) -> bool {
        let b = self.t.b(id);
        b.kind == Kind::Block && !b.has(FLOAT | ABS | BFC | CLIP | ATOMIC)
    }

    fn cut_up(&self, id: u32, y: f32, out: &mut Vec<Piece>, parts: &mut Vec<bool>) {
        let piece = |top: f32, bottom: f32| Piece {
            top,
            bottom,
            dx: 0.0,
            dy: 0.0,
            column: 0,
        };
        if self.t.b(id).has(INLINE_KIDS) {
            for l in self.t.lines_of(id) {
                out.push(piece(y + l.y, y + l.y + l.h));
            }
            return;
        }
        for k in self.t.children(id) {
            let b = self.t.b(k);
            let (start, part) = (out.len(), parts.len());
            parts.push(false);
            if self.cuttable(k) {
                crate::engine::deep(|| self.cut_up(k, y + b.y, out, parts));
            }
            if out.len() == start {
                let h = if b.has(ABS) { 0.0 } else { b.h };
                out.push(piece(y + b.y, y + b.y + h));
            } else {
                parts[part] = true;
                // Borders and padding stay with what is next to them.
                out[start].top = out[start].top.min(y + b.y);
                let last = out.len() - 1;
                out[last].bottom = out[last].bottom.max(y + b.y + b.h);
            }
        }
    }

    /// Moves everything in a box that itself has moved by `by`. `at` counts
    /// the pieces and the parts.
    fn move_pieces(&mut self, id: u32, cut: &Cut, at: &mut (usize, usize), by: (f32, f32)) {
        if self.t.b(id).has(INLINE_KIDS) {
            return self.move_lines(id, cut, &mut at.0, by);
        }
        for k in self.t.children(id).collect::<Vec<_>>() {
            // The box goes where its first piece goes.
            let (Some(&first), Some(&part)) = (cut.pieces.get(at.0), cut.parts.get(at.1)) else {
                return;
            };
            at.1 += 1;
            let m = self.t.m(k);
            (m.x, m.y) = (m.x + first.dx - by.0, m.y + first.dy - by.1);
            if !part {
                at.0 += 1;
                continue;
            }
            crate::engine::deep(|| self.move_pieces(k, cut, at, (first.dx, first.dy)));
            if cut.pieces[at.0 - 1].column != first.column {
                self.t.m(k).h = (cut.floor - first.top - first.dy).max(0.0);
            }
        }
    }

    fn move_lines(&mut self, id: u32, cut: &Cut, at: &mut usize, by: (f32, f32)) {
        let Some(ifc) = self.t.ifcs.get(self.t.b(id).aux as usize).copied() else {
            return;
        };
        // Old positions and how far the lines move.
        let mut moves: Vec<(f32, f32, f32)> = Vec::new();
        for i in ifc.line_start..ifc.line_end {
            let Some(p) = cut.pieces.get(*at) else { return };
            *at += 1;
            let (dx, dy) = (p.dx - by.0, p.dy - by.1);
            let l = &mut self.t.lines[i as usize];
            moves.push((l.y, dx, dy));
            l.y += dy;
            for f in l.frag_start..l.frag_end {
                let f = &mut self.t.frags[f as usize];
                (f.x, f.y) = (f.x + dx, f.y + dy);
            }
        }
        if moves.iter().all(|m| m.1 == 0.0 && m.2 == 0.0) {
            return;
        }
        // The lines are not in order any more.
        self.t.m(id).extra |= SHUFFLED;
        let mut stack: Vec<u32> = self.t.children(id).collect();
        while let Some(k) = stack.pop() {
            let b = *self.t.b(k);
            if matches!(b.kind, Kind::Text | Kind::Break) {
                continue;
            }
            // An atomic box starts anywhere on its line.
            let y = if b.has(ATOMIC) {
                b.y + b.h / 2.0
            } else {
                b.y + 1.0
            };
            let line = moves.partition_point(|m| m.0 <= y).max(1) - 1;
            if let Some(&(_, dx, dy)) = moves.get(line) {
                let m = self.t.m(k);
                (m.x, m.y) = (m.x + dx, m.y + dy);
            }
            if b.kind == Kind::Inline {
                stack.extend(self.t.children(k));
            }
        }
    }
}
