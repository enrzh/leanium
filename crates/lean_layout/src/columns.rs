//! Multi-column layout (CSS Multi-column Layout 1).
//!
//! The content is laid out as one long column first. Then it is cut into
//! pieces that stay whole (lines, pictures, tables, boxes with their own
//! formatting context), and the pieces move to their columns. Blocks that
//! span columns keep the rectangle of their part in the first one.

use lean_style::{BreakBetween, BreakInside, ColumnFill, ColumnSpan};

use crate::boxes::*;
use crate::engine::{finite, Edges, Engine, Laid};
use crate::flow::Flow;

/// Something that is not cut, with its place in the long column.
#[derive(Clone, Copy, Default)]
struct Piece {
    top: f32,
    bottom: f32,
    /// Where it moves.
    dx: f32,
    dy: f32,
    column: u32,
    /// Lower end of its row of columns, once placed.
    floor: f32,
    /// A new column starts with it.
    forced: bool,
    /// It should stay with the one before.
    glued: bool,
    /// It goes across all columns.
    span: bool,
}

/// The result of cutting.
struct Cut {
    pieces: Vec<Piece>,
    /// For every box in document order whether it is cut itself.
    parts: Vec<bool>,
}

/// What the cut remembers while going through the boxes.
#[derive(Default)]
struct Cutter {
    cut: Vec<Piece>,
    parts: Vec<bool>,
    /// For the next piece.
    forced: bool,
    glued: bool,
}

impl Cutter {
    fn push(&mut self, top: f32, bottom: f32, together: bool) {
        self.cut.push(Piece {
            top,
            bottom,
            forced: std::mem::take(&mut self.forced),
            glued: std::mem::take(&mut self.glued) || together,
            ..Default::default()
        });
    }

    fn between(&mut self, b: BreakBetween) {
        self.forced |= b == BreakBetween::Column;
        self.glued |= b == BreakBetween::Avoid;
    }
}

/// Number, width and distance of the columns in a content box of width `cw`.
pub fn columns(st: &lean_style::ComputedStyle, cw: f32) -> (u32, f32, f32) {
    let r = &st.rare;
    let gap = match r.column_gap_normal {
        true => st.text.font_size,
        false => finite(r.column_gap.resolve(cw)).max(0.0),
    };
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

/// Fills columns of height `h` from `from` on; returns how many it takes.
fn fill(pieces: &mut [Piece], from: f32, h: f32, step: f32) -> u32 {
    let (mut column, mut start, mut first) = (0, from, 0);
    let mut i = 0;
    while let Some(p) = pieces.get(i).copied() {
        let full = p.bottom - start > h + 0.1 && p.top > start;
        if i > first && (full || p.forced) {
            let mut at = i;
            if !p.forced {
                // Not between pieces that belong together, if possible.
                while at > first && pieces[at].glued && !pieces[at].forced {
                    at -= 1;
                }
                if at == first {
                    at = i;
                }
            }
            column += 1;
            (first, start, i) = (at, pieces[at].top, at);
        }
        let p = &mut pieces[i];
        p.column = column;
        p.dx = column as f32 * step;
        p.dy = -start;
        i += 1;
    }
    column + 1
}

/// The lowest height, up to `most`, at which the pieces fit into `n` columns.
fn balance(pieces: &mut [Piece], from: f32, n: u32, most: f32, step: f32) -> f32 {
    let total = pieces.last().map_or(0.0, |p| p.bottom) - from;
    let (mut tallest, mut top) = (0.0f32, from);
    for p in pieces.iter() {
        if !p.glued || p.forced {
            top = p.top;
        }
        tallest = tallest.max(p.bottom - top);
    }
    let forced = pieces.iter().skip(1).filter(|p| p.forced).count() as u32;
    let n = n.max(forced + 1);
    let mut high = total.max(tallest).min(most);
    let mut low = (total / n as f32).max(tallest).min(high);
    if fill(pieces, from, low, step) <= n {
        high = low;
    }
    for _ in 0..12 {
        if high - low < 0.5 {
            break;
        }
        let middle = (low + high) / 2.0;
        if fill(pieces, from, middle, step) <= n {
            high = middle;
        } else {
            low = middle;
        }
    }
    high
}

/// For each piece the highest top of it and all that follow. It never gets
/// less, although the pieces may not be in order.
fn lows(pieces: &[Piece]) -> Vec<f32> {
    let mut out: Vec<f32> = pieces.iter().map(|p| p.top).collect();
    for i in (1..out.len()).rev() {
        out[i - 1] = out[i - 1].min(out[i]);
    }
    out
}

/// The last piece that starts above `y`.
fn last_above(lows: &[f32], y: f32) -> Option<usize> {
    lows.partition_point(|v| v + 0.01 < y).checked_sub(1)
}

impl Engine<'_> {
    /// Lays out the inside of a box with columns. Its height may be known, or
    /// at least a limit for it.
    pub fn layout_columns(
        &mut self,
        id: u32,
        w: f32,
        h: Option<f32>,
        max_h: f32,
        e: &Edges,
    ) -> Laid {
        let cw = (w - e.x()).max(0.0);
        let (n, col, gap) = columns(self.st(id), cw);
        let mut fl = Flow::new(0.0);
        fl.lines = Some(Vec::new());
        // Pieces are cut from finished lines, so this is never a dry run.
        let outer = self.across.replace((e.left(), cw));
        self.flow_inside(id, &mut fl, 0.0, e.left(), col, None, true);
        self.across = outer;
        if self.stopped {
            return Laid::default();
        }
        fl.settle();
        let mut c = Cutter::default();
        self.cut_up(id, 0.0, false, &mut c);
        let (mut pieces, parts) = (c.cut, c.parts);
        let rtl = self.st(id).text.direction == lean_style::Direction::Rtl;
        let step = if rtl { -(col + gap) } else { col + gap };
        let auto_fill = self.st(id).rare.column_fill == ColumnFill::Auto;
        let room = h.unwrap_or(max_h) - e.y();

        // Rows of columns alternate with what goes across.
        let (mut at, mut from, mut y) = (0, 0.0f32, 0.0f32);
        while at < pieces.len() {
            let end = pieces[at..].iter().position(|p| p.span);
            let end = end.map_or(pieces.len(), |i| at + i);
            let row = &mut pieces[at..end];
            if let Some(first) = row.first() {
                let from = from.min(first.top);
                let left = (room - y).max(1.0);
                let high = match h {
                    Some(_) if auto_fill => left,
                    _ => balance(row, from, n, left, step),
                };
                fill(row, from, high, step);
                // The space that really is used.
                let used = row.iter().map(|p| p.bottom + p.dy).fold(0.0, f32::max);
                for p in row.iter_mut() {
                    if rtl {
                        p.dx += (n - 1) as f32 * -step;
                    }
                    p.dy += y + e.top();
                    p.floor = y + used + e.top();
                }
                y += used;
            }
            if let Some(p) = pieces.get_mut(end) {
                p.dy = y - p.top + e.top();
                y += p.bottom - p.top;
                p.floor = y + e.top();
                from = p.bottom;
            }
            at = end + 1;
        }
        let high = match h {
            Some(_) => room.max(0.0),
            None => y,
        };
        let cut = Cut { pieces, parts };
        self.move_pieces(id, &cut, &mut (0, 0), (0.0, 0.0));
        // The highest one of the first lines in the columns, and the lowest one
        // of the last. Margins can pull others over or under them.
        let (mut first, mut last) = (None::<f32>, None::<f32>);
        let mut before = None;
        let lows = lows(&cut.pieces);
        for v in fl.lines.iter().flatten() {
            // One at the very top of a piece stands on the end of the last.
            let at = last_above(&lows, *v);
            let p = cut.pieces.get(at.unwrap_or(0));
            let column = p.map(|p| (p.column, p.floor));
            let v = v + p.map_or(e.top(), |p| p.dy);
            match before.replace((column, v)) {
                Some((c, _)) if c == column => {}
                end => {
                    first = Some(first.map_or(v, |f| f.min(v)));
                    if let Some((_, v)) = end {
                        last = Some(last.map_or(v, |l| l.max(v)));
                    }
                }
            }
        }
        if let Some((_, v)) = before {
            last = Some(last.map_or(v, |l| l.max(v)));
        }
        Laid {
            h: high + e.y(),
            first,
            last,
            ..Default::default()
        }
    }

    /// Whether a box is cut between its children or lines.
    fn cuttable(&self, id: u32) -> bool {
        let b = self.t.b(id);
        b.kind == Kind::Block && !b.has(FLOAT | ABS | BFC | CLIP | ATOMIC)
    }

    /// Whether a box goes across all columns around it.
    pub fn spans(&self, id: u32) -> bool {
        self.across.is_some()
            && self.st(id).rare.column_span == ColumnSpan::All
            && self.t.b(id).in_flow()
    }

    fn cut_up(&self, id: u32, y: f32, together: bool, out: &mut Cutter) {
        if self.t.b(id).has(INLINE_KIDS) {
            let lines = self.t.lines_of(id);
            let n = lines.len();
            let fine = self.st(id).fine();
            let (orphans, widows) = (fine.orphans as usize, fine.widows as usize);
            for (i, l) in lines.iter().enumerate() {
                let near = i > 0 && (i < orphans || n - i < widows);
                out.push(y + l.y, y + l.y + l.h, i > 0 && (together || near));
            }
            return;
        }
        let mut stay = false;
        for k in self.t.children(id) {
            let b = self.t.b(k);
            let r = &self.st(k).rare;
            out.between(r.break_before);
            let (start, part) = (out.cut.len(), out.parts.len());
            out.parts.push(false);
            if b.in_flow() && r.column_span == ColumnSpan::All {
                let m = self.margins(k, 0.0);
                out.push(y + b.y - m[0], y + b.y + b.h + m[2], false);
                if let Some(p) = out.cut.last_mut() {
                    p.span = true;
                }
                continue;
            }
            out.glued |= stay;
            stay = together;
            if self.cuttable(k) {
                let together = together || r.break_inside == BreakInside::Avoid;
                crate::engine::deep(|| self.cut_up(k, y + b.y, together, out));
            }
            if out.cut.len() == start {
                let h = if b.has(ABS) { 0.0 } else { b.h };
                out.push(y + b.y, y + b.y + h, false);
            } else {
                out.parts[part] = true;
                // Borders and padding stay with what is next to them.
                if let Some(p) = out.cut.get_mut(start).filter(|p| !p.span) {
                    p.top = p.top.min(y + b.y);
                }
                if let Some(p) = out.cut.last_mut().filter(|p| !p.span) {
                    p.bottom = p.bottom.max(y + b.y + b.h);
                }
            }
            out.between(r.break_after);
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
            let last = cut.pieces[at.0 - 1];
            if last.column != first.column || last.floor != first.floor {
                self.t.m(k).h = (first.floor - first.top - first.dy).max(0.0);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_piece_above_a_line() {
        let mut rng = crate::random::Random(7);
        for n in 0..60 {
            let piece = |top: usize| Piece {
                top: top as f32 * 0.5,
                ..Default::default()
            };
            let pieces: Vec<Piece> = (0..n).map(|_| piece(rng.below(40))).collect();
            let lows = lows(&pieces);
            for y in (0..90).map(|y| y as f32 * 0.25) {
                let want = pieces.iter().rposition(|p| p.top + 0.01 < y);
                assert_eq!(last_above(&lows, y), want, "{y}");
            }
        }
    }
}
