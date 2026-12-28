//! Multi-column layout (CSS Multi-column Layout 1).
//!
//! The content is laid out as one long column first. Then it is cut into
//! pieces that stay whole (lines, pictures, rows of tables, boxes with their
//! own formatting context), and the pieces move to their columns. Flex boxes,
//! grids and tables are cut between items or rows that are one below the
//! other, and empty blocks anywhere. A block in several columns keeps the
//! rectangle of its part in the first one; the others are in
//! [`Columned`](crate::fragments::Columned).

use lean_style::{BreakBetween, BreakInside, ColumnFill, ColumnSpan};

use crate::boxes::*;
use crate::engine::{finite, Edges, Engine, Laid};
use crate::flow::Flow;
use crate::fragments::{Columned, Part};

/// Columns that cutting boxes anywhere makes at most.
const MOST_COLUMNS: u32 = 10_000;
/// Parts in later columns that are kept for one box with columns, and boxes
/// with columns that have them.
const MOST_PARTS: usize = 1000;
const MOST_KEPT: usize = 2000;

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
    /// A new column starts with it,
    forced: bool,
    /// and this much of its upper margin stays there.
    lead: f32,
    /// It should stay with the one before.
    glued: bool,
    /// It goes across all columns.
    span: bool,
    /// It may be cut anywhere.
    slice: bool,
    /// The column in which it ends.
    last: u32,
    /// Which row of columns it is in.
    row: u32,
}

/// A row of columns.
struct Row {
    /// Where each column starts in the long one.
    starts: Vec<f32>,
    /// Where the content ends there.
    end: f32,
    /// Its top in the box, and the space it uses.
    y: f32,
    used: f32,
    /// Added to the place of every column.
    shift: f32,
    /// Nothing goes across below it.
    open: bool,
}

/// The result of cutting.
struct Cut {
    pieces: Vec<Piece>,
    /// For every box in document order whether it is cut itself.
    parts: Vec<bool>,
    rows: Vec<Row>,
    /// From one column to the next.
    step: f32,
}

/// What the cut remembers while going through the boxes.
#[derive(Default)]
struct Cutter {
    cut: Vec<Piece>,
    parts: Vec<bool>,
    /// For the next piece.
    forced: bool,
    glued: bool,
    /// The highest margin above it that vanishes in no other column, and where that ends.
    lead: Option<(f32, f32)>,
}

impl Cutter {
    fn push(&mut self, top: f32, bottom: f32, together: bool) {
        self.cut.push(Piece {
            top,
            bottom,
            forced: std::mem::take(&mut self.forced),
            lead: self.lead.take().map_or(0.0, |l| l.0),
            glued: std::mem::take(&mut self.glued) || together,
            ..Default::default()
        });
    }

    fn between(&mut self, b: BreakBetween) {
        self.forced |= matches!(b, BreakBetween::Column | BreakBetween::All);
        self.glued |= matches!(b, BreakBetween::Avoid | BreakBetween::AvoidColumn);
    }

    /// A box with this margin begins at `y`. After a forced break it stays, together with
    /// those of the first boxes in it, if nothing is between them.
    fn margin(&mut self, y: f32, margin: f32) {
        if !self.forced {
            return;
        }
        match &mut self.lead {
            Some((lead, at)) if (*at - y).abs() < 0.01 => *lead = lead.max(margin),
            Some(_) => {}
            None => self.lead = Some((margin.max(0.0), y)),
        }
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
/// `starts` gets where each one starts.
fn fill(pieces: &mut [Piece], from: f32, h: f32, step: f32, starts: &mut Vec<f32>) -> u32 {
    starts.clear();
    starts.push(from);
    let (mut column, mut start, mut first) = (0, from, 0);
    let mut i = 0;
    while let Some(p) = pieces.get(i).copied() {
        // What can be cut starts in a column that has any room left.
        let room = p.slice && p.top - start < h - 0.5;
        let full = p.bottom - start > h + 0.1 && p.top > start && !room;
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
            let lead = if pieces[at].forced { pieces[at].lead } else { 0.0 };
            (first, start, i) = (at, pieces[at].top - lead, at);
            starts.push(start);
        }
        let p = &mut pieces[i];
        p.column = column;
        p.dx = column as f32 * step;
        p.dy = -start;
        if p.slice && h >= 1.0 {
            while p.bottom - start > h + 0.1 && column < MOST_COLUMNS {
                column += 1;
                start += h;
                starts.push(start);
                // Nothing before it goes along to a later column.
                first = i;
            }
        }
        p.last = column;
        i += 1;
    }
    column + 1
}

/// The lowest height, up to `most`, at which the pieces from `from` to `end` fit
/// into `n` columns, and what each column has at least.
fn balance(
    pieces: &mut [Piece],
    (from, end): (f32, f32),
    n: u32,
    most: f32,
    step: f32,
) -> (f32, f32) {
    // Also the margins at both ends, and those that vanish between columns.
    let total = pieces.last().map_or(0.0, |p| p.bottom).max(end) - from;
    let (mut tallest, mut top) = (0.0f32, from);
    for (i, p) in pieces.iter().enumerate() {
        if i > 0 && (!p.glued || p.forced) {
            top = p.top - if p.forced { p.lead } else { 0.0 };
        }
        if !p.slice {
            tallest = tallest.max(p.bottom - top);
        }
    }
    let forced = pieces.iter().skip(1).filter(|p| p.forced).count() as u32;
    let n = n.max(forced + 1);
    let mut high = total.max(tallest).min(most);
    let mut low = (total / n as f32).max(tallest).min(high);
    let mut starts = Vec::new();
    if fill(pieces, from, low, step, &mut starts) <= n {
        high = low;
    }
    for _ in 0..12 {
        if high - low < 0.5 {
            break;
        }
        let middle = (low + high) / 2.0;
        if fill(pieces, from, middle, step, &mut starts) <= n {
            high = middle;
        } else {
            low = middle;
        }
    }
    (high, (total / n as f32).min(most))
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

impl Cut {
    /// The parts of a box in columns after the one in `first`. `area` is where
    /// it would be in the first column, its top and bottom in the long one.
    fn later(&self, id: u32, area: (f32, f32, f32, f32), first: (u32, u32), out: &mut Vec<Part>) {
        let (x, top, w, bottom) = area;
        let from = self.rows.partition_point(|r| r.end <= top + 0.5);
        for (r, row) in self.rows.iter().enumerate().skip(from) {
            let at = row.starts.partition_point(|s| *s <= top + 0.5);
            for (c, &start) in row.starts.iter().enumerate().skip(at.saturating_sub(1)) {
                if start >= bottom - 0.5 || out.len() >= MOST_PARTS {
                    return;
                }
                if (r as u32, c as u32) == first {
                    continue;
                }
                let above = top.max(start);
                let next = row.starts.get(c + 1).copied().unwrap_or(row.end);
                let h = match bottom > next + 0.5 {
                    true => row.used - (above - start),
                    false => bottom - above,
                };
                if h > 0.0 {
                    out.push(Part {
                        id,
                        x: x + c as f32 * self.step + row.shift,
                        y: row.y + above - start,
                        w,
                        h,
                    });
                }
            }
        }
    }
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
        let shift = if rtl { (n - 1) as f32 * -step } else { 0.0 };
        let mut rows: Vec<Row> = Vec::new();
        let total = pieces.len();
        let (mut at, mut from, mut y) = (0, 0.0f32, 0.0f32);
        while at < pieces.len() {
            let end = pieces[at..].iter().position(|p| p.span);
            let end = end.map_or(pieces.len(), |i| at + i);
            let until = pieces.get(end).map_or(fl.y, |p| p.top);
            let row = &mut pieces[at..end];
            if let Some(first) = row.first() {
                let from = from.min(first.top);
                let left = (room - y).max(1.0);
                let (high, least) = match h {
                    // A spanner balances the preceding columns even when
                    // the final row fills sequentially.
                    Some(_) if auto_fill && end == total => (left, 0.0),
                    _ => balance(row, (from, until), n, left, step),
                };
                let mut starts = Vec::new();
                fill(row, from, high, step, &mut starts);
                // The space that really is used.
                let used = row.iter().map(|p| match p.last > p.column {
                    true => high,
                    false => p.bottom + p.dy,
                });
                let used = used.fold(least.max(0.0), f32::max);
                let end = row.iter().map(|p| p.bottom).fold(from, f32::max);
                for p in row.iter_mut() {
                    p.dx += shift;
                    p.dy += y + e.top();
                    p.floor = y + used + e.top();
                    p.row = rows.len() as u32;
                }
                rows.push(Row {
                    starts,
                    end,
                    y: y + e.top(),
                    used,
                    shift,
                    open: true,
                });
                y += used;
            }
            if let Some(p) = pieces.get_mut(end) {
                if let Some(r) = rows.last_mut() {
                    r.open = false;
                }
                p.row = NONE;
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
        let cut = Cut {
            pieces,
            parts,
            rows,
            step,
        };
        let mut later = Vec::new();
        self.move_pieces(id, &cut, &mut (0, 0), (0.0, 0.0), (0.0, 0.0), &mut later);
        self.keep_columns(id, &cut, later);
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
        if b.has(FLOAT | ABS | CLIP | ATOMIC | BUTTON) {
            return false;
        }
        match b.kind {
            Kind::Block => !b.has(BFC),
            Kind::Flex | Kind::Grid | Kind::RowGroup => self.stacked(id),
            // Collapsed borders are drawn by the table as a whole.
            Kind::Table => !b.has(COLLAPSED) && self.stacked(id),
            _ => false,
        }
    }

    /// Whether what is in a box is one below the other, in document order.
    fn stacked(&self, id: u32) -> bool {
        let mut end = f32::MIN;
        for k in self.t.children(id) {
            let b = self.t.b(k);
            if b.has(ABS) {
                continue;
            }
            // A cell that spans rows holds them together.
            let spans =
                b.kind == Kind::Row && self.t.children(k).any(|c| self.t.b(c).h > b.h + 0.5);
            if b.y < end - 0.5 || spans {
                return false;
            }
            end = b.y + b.h;
        }
        true
    }

    /// Keeps where the rows of columns of a box are, and the parts of boxes
    /// after their first column.
    fn keep_columns(&mut self, id: u32, cut: &Cut, mut parts: Vec<Part>) {
        // In vertical text they would have to be turned.
        if self.t.turns {
            parts.clear();
        }
        let room = self.t.columned.len() < MOST_KEPT || self.t.columned.contains_key(&id);
        if cut.rows.is_empty() || !room {
            self.t.columned.remove(&id);
            return;
        }
        let rows = cut.rows.iter().take(MOST_PARTS).map(|r| {
            let used = if r.open { f32::INFINITY } else { r.used };
            (r.y, used, r.starts.len().min(1000) as u32)
        });
        let rows = rows.collect();
        let columned = Columned { rows, parts };
        self.t.columned.insert(id, std::rc::Rc::new(columned));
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
            let block = self.t.b(id).kind == Kind::Block;
            if block && b.in_flow() && r.column_span == ColumnSpan::All {
                let m = self.margins(k, 0.0);
                out.push(y + b.y - m[0], y + b.y + b.h + m[2], false);
                if let Some(p) = out.cut.last_mut() {
                    p.span = true;
                }
                continue;
            }
            if block && b.in_flow() && out.forced {
                out.margin(y + b.y, self.margins(k, 0.0)[0]);
            }
            out.glued |= stay;
            stay = together;
            if self.cuttable(k) {
                let together = together || matches!(r.break_inside, BreakInside::Avoid | BreakInside::AvoidColumn);
                crate::engine::deep(|| self.cut_up(k, y + b.y, together, out));
            }
            if out.cut.len() == start {
                let h = if b.has(ABS) { 0.0 } else { b.h };
                out.push(y + b.y, y + b.y + h, false);
                // An empty block can be cut anywhere.
                let empty = b.kind == Kind::Block && b.first == NONE && self.cuttable(k);
                if empty && !together && !matches!(r.break_inside, BreakInside::Avoid | BreakInside::AvoidColumn) {
                    if let Some(p) = out.cut.last_mut() {
                        p.slice = true;
                    }
                }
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

    /// Moves everything in a box that itself has moved by `by` and is at
    /// `origin` in the box with columns. `at` counts the pieces and the parts.
    fn move_pieces(
        &mut self,
        id: u32,
        cut: &Cut,
        at: &mut (usize, usize),
        by: (f32, f32),
        origin: (f32, f32),
        later: &mut Vec<Part>,
    ) {
        if self.t.b(id).has(INLINE_KIDS) {
            return self.move_lines(id, cut, &mut at.0, by);
        }
        for k in self.t.children(id).collect::<Vec<_>>() {
            // The box goes where its first piece goes.
            let (Some(&first), Some(&part)) = (cut.pieces.get(at.0), cut.parts.get(at.1)) else {
                return;
            };
            at.1 += 1;
            let old = *self.t.b(k);
            let m = self.t.m(k);
            (m.x, m.y) = (m.x + first.dx - by.0, m.y + first.dy - by.1);
            let own = (origin.0 + m.x, origin.1 + m.y);
            let last = if part {
                let moved = (first.dx, first.dy);
                crate::engine::deep(|| self.move_pieces(k, cut, at, moved, own, later));
                // What is in it is not where its layout left it.
                if matches!(old.kind, Kind::Flex | Kind::Grid | Kind::Table) {
                    self.forget(k);
                }
                let end = cut.pieces.get(at.0.wrapping_sub(1));
                end.copied().unwrap_or(first)
            } else {
                at.0 += 1;
                first
            };
            if last.last == first.column && last.row == first.row {
                continue;
            }
            let h = (first.floor - first.top - first.dy).max(0.0);
            self.t.m(k).h = h;
            if old.kind == Kind::Table {
                if let Some(a) = self.t.tables.get_mut(old.aux as usize) {
                    a.h = (h - a.y).max(0.0);
                }
            } else {
                let top = own.1 - first.dy;
                let area = (own.0 - first.dx, top, old.w, top + old.h);
                cut.later(k, area, (first.row, first.column), later);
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
