//! Tables: CSS 2.2 chapter 17 with the column width algorithm of CSS Tables 3.

use std::rc::Rc;

use lean_style::{
    BorderCollapse, BorderStyle, CaptionSide, Direction, Display, FlexBasis, FlexDirection,
    LengthPercentage, Size as Dim, TableLayout, VerticalAlign, Visibility,
};

use lean_sys::PageVec;

use crate::boxes::*;
use crate::engine::{finite, Cb, Edges, Engine, Laid};

/// Columns made by `colspan` alone.
const MAX_COLUMNS: u32 = 1000;
/// The most slots of all tables that are looked at because of `rowspan`, and
/// the most rows that all cells with one have together. Without a limit both
/// grow with the square of the number of cells. A thousand cells over fifty
/// thousand rows are within it.
const MAX_SPANNED: usize = if cfg!(test) { 500_000 } else { 50_000_000 };

#[derive(Clone, Copy, Debug)]
struct Cell {
    id: u32,
    row: u32,
    col: u32,
    rows: u32,
    cols: u32,
}

impl Grid {
    fn is_gone(&self, column: usize) -> bool {
        self.gone.get(column).is_some_and(|w| *w >= 0.0)
    }

    /// How many columns have room and a gap.
    fn shown(&self) -> usize {
        let gone = self.gone.iter().filter(|w| **w >= 0.0).count();
        self.columns.len() - gone.min(self.columns.len())
    }

    /// The width that a cell would have, if all of its columns are taken away.
    fn natural(&self, c: &Cell) -> Option<f32> {
        if self.gone.is_empty() {
            return None;
        }
        let all = self.gone.get(c.col as usize..(c.col + c.cols) as usize)?;
        (!all.is_empty() && all.iter().all(|w| *w >= 0.0)).then(|| all.iter().sum())
    }
}

#[derive(Clone, Copy, Debug)]
struct Row {
    id: u32,
    /// Its row group, or `NONE`.
    group: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Column {
    min: f32,
    max: f32,
    /// A width in px was given.
    fixed: bool,
    percent: f32,
    /// Padding and borders that the percentage does not count, for the fixed
    /// layout.
    edges: f32,
}

/// The slots of a table. Computed once per table.
#[derive(Debug, Default)]
pub struct Grid {
    rows: Vec<Row>,
    /// In row order.
    cells: PageVec<Cell>,
    columns: Vec<Column>,
    /// The widths of the columns that `visibility: collapse` takes away, as
    /// they would be; negative for all others. Empty if there are none.
    gone: Vec<f32>,
    captions: Vec<u32>,
    /// Boxes of `<col>`, with their first column and span.
    cols: Vec<(u32, u32, u32)>,
    /// The same for `<colgroup>`.
    col_groups: Vec<(u32, u32, u32)>,
}

#[derive(Clone, Copy)]
struct Side {
    width: f32,
    style: BorderStyle,
    from: (u32, u8),
}

/// Lets cells end in front of a row at the latest. Each has one row at least.
fn end_spans(cells: &mut [Cell], spans: &mut Vec<usize>, end: u32) {
    for i in spans.drain(..) {
        let c = &mut cells[i];
        c.rows = c.rows.min(end - c.row).max(1);
    }
}

impl Engine<'_> {
    fn collapses(&self, id: u32) -> bool {
        self.st(id).text.border_collapse == BorderCollapse::Collapse
    }

    fn spacing(&self, id: u32) -> (f32, f32) {
        if self.collapses(id) {
            return (0.0, 0.0);
        }
        let s = self.st(id).text.border_spacing;
        // The two lengths are physical horizontal and vertical distances.
        let (x, y) = (finite(s.x).max(0.0), finite(s.y).max(0.0));
        match crate::turn::Turn::inside(self.st(id)) {
            crate::turn::Turn::None => (x, y),
            _ => (y, x),
        }
    }

    fn slots(&mut self, id: u32) -> Grid {
        let mut g = Grid::default();
        // Header rows come first and footer rows last, wherever they are.
        let mut groups: [Vec<u32>; 3] = Default::default();
        let mut column = 0;
        for c in self.t.children(id) {
            let b = self.t.b(c);
            if b.has(CAPTION) {
                g.captions.push(c);
                continue;
            }
            match b.kind {
                Kind::RowGroup => {
                    let i = match self.st(c).layout.display {
                        Display::TableHeaderGroup => 0,
                        Display::TableFooterGroup => 2,
                        _ => 1,
                    };
                    groups[i].push(c);
                }
                Kind::Row => groups[1].push(c),
                Kind::Column => add_column(&mut g, c, self.t.span(c), &mut column),
                Kind::ColumnGroup => {
                    let at = column;
                    if b.first == NONE {
                        add_column(&mut g, c, self.t.span(c), &mut column);
                        g.cols.pop();
                    }
                    for k in self.t.children(c) {
                        add_column(&mut g, k, self.t.span(k), &mut column);
                    }
                    if at < MAX_COLUMNS {
                        g.col_groups.push((c, at, column - at));
                    }
                }
                _ => {}
            }
        }
        let mut count = 0u32;
        // Per column, the first row that is free again.
        let mut busy: Vec<u32> = Vec::new();
        let mut spans: Vec<usize> = Vec::new();
        // Slots that were taken, and whether some cell has several rows.
        let (mut taken, mut spanned) = (self.spanned.0, false);
        for c in groups.iter().flatten().copied() {
            let grouped = self.t.b(c).kind == Kind::RowGroup;
            let mut row = if grouped { self.t.b(c).first } else { c };
            while row != NONE {
                let b = *self.t.b(row);
                if b.kind == Kind::Row {
                    let r = g.rows.len() as u32;
                    g.rows.push(Row {
                        id: row,
                        group: if grouped { c } else { NONE },
                    });
                    let mut col = 0u32;
                    for k in self.t.children(row) {
                        let cell = self.t.b(k);
                        if cell.kind != Kind::Cell || !cell.in_flow() {
                            continue;
                        }
                        // Never longer than `MAX_COLUMNS`.
                        while busy.get(col as usize).is_some_and(|v| *v > r) {
                            col += 1;
                            taken += 1;
                        }
                        if taken > MAX_SPANNED && !spans.is_empty() {
                            // All end here, as they do with their row group.
                            end_spans(&mut g.cells, &mut spans, r);
                            busy.fill(0);
                        }
                        let (cols, rows) = match self.t.span(k) {
                            None => (1, 1),
                            Some(v) => (v >> 16, v & 0xFFFF),
                        };
                        let cols = cols.min(MAX_COLUMNS.saturating_sub(col)).max(1);
                        let rows = match rows {
                            _ if taken > MAX_SPANNED || col >= MAX_COLUMNS => 1,
                            0 => 65534,
                            n => n,
                        };
                        // Cells beyond have one row and are in nobody's way.
                        if col < MAX_COLUMNS {
                            if busy.len() < (col + cols) as usize {
                                busy.resize((col + cols) as usize, 0);
                            }
                            busy[col as usize..(col + cols) as usize].fill(r + rows);
                        }
                        if rows > 1 {
                            spanned = true;
                            spans.push(g.cells.len());
                        }
                        g.cells.push(Cell {
                            id: k,
                            row: r,
                            col,
                            rows,
                            cols,
                        });
                        col += cols;
                        count = count.max(col);
                    }
                }
                row = if grouped { b.next } else { NONE };
            }
            // Rows outside of a group behave like one group with their
            // neighbours; only real groups end a rowspan. Without one, no
            // column is busy beyond the last row.
            if grouped && !spans.is_empty() {
                let end = g.rows.len() as u32;
                end_spans(&mut g.cells, &mut spans, end);
                busy.iter_mut().for_each(|v| *v = (*v).min(end));
            }
        }
        let end = g.rows.len() as u32;
        end_spans(&mut g.cells, &mut spans, end);
        self.spanned.0 = taken;
        if spanned {
            let mut left = MAX_SPANNED - self.spanned.1;
            for c in g.cells.iter_mut().filter(|c| c.rows > 1) {
                match left.checked_sub(c.rows as usize) {
                    Some(n) => left = n,
                    None => c.rows = 1,
                }
            }
            self.spanned.1 = MAX_SPANNED - left;
        }
        let count = count.max(column.min(MAX_COLUMNS));
        g.columns = vec![Column::default(); count as usize];
        g
    }

    /// The slots with the width constraints of each column.
    fn grid(&mut self, id: u32) -> Rc<Grid> {
        if let Some(g) = self.grids.get(&id) {
            return g.clone();
        }
        let mut g = self.slots(id);
        let (gap, _) = self.spacing(id);
        let fixed = self.is_fixed(id);
        let empty = |c: &&(u32, u32, u32)| self.t.b(c.0).first == NONE;
        for &(c, at, span) in g.cols.iter().chain(g.col_groups.iter().filter(empty)) {
            let l = &self.st(c).layout;
            let px = |s: &Dim| match s {
                Dim::Length(v) => v.to_px().map(finite),
                _ => None,
            };
            let (min, max) = (px(&l.min_width).unwrap_or(0.0), px(&l.max_width));
            let limit = |v: f32| v.min(max.unwrap_or(f32::INFINITY)).max(min);
            let w = match px(&l.width) {
                Some(v) => &Dim::Length(LengthPercentage::Px(limit(v))),
                None => &l.width,
            };
            let end = ((at + span) as usize).min(g.columns.len());
            for k in g.columns.get_mut(at as usize..end).unwrap_or_default() {
                apply_width(k, w, 0.0);
                (k.min, k.max) = (k.min.max(min), k.max.max(min));
            }
        }
        let mut wide = Vec::new();
        for (i, c) in g.cells.iter().enumerate() {
            if fixed && c.row > 0 {
                break;
            }
            if c.cols > 1 {
                wide.push(i);
                continue;
            }
            let k = &mut g.columns[c.col as usize];
            let s = self.cell_sizes(c.id, fixed);
            k.min = k.min.max(s.min);
            k.max = k.max.max(s.max);
            k.fixed |= s.fixed;
            k.percent = k.percent.max(s.percent);
            k.edges = k.edges.max(s.edges);
        }
        wide.sort_by_key(|&i| g.cells[i].cols);
        for i in wide {
            let c = g.cells[i];
            let s = self.cell_sizes(c.id, fixed);
            let cols = &mut g.columns[c.col as usize..(c.col + c.cols) as usize];
            span_over(cols, s, gap * (c.cols - 1) as f32);
        }
        for k in &mut g.columns {
            if fixed {
                // What is inside does not matter (CSS 2.2 section 17.5.2.1).
                k.min = if k.fixed && k.percent == 0.0 {
                    k.max
                } else {
                    0.0
                };
            }
            k.max = k.max.max(k.min);
        }
        self.take_columns(&mut g);
        let g = Rc::new(g);
        if self.stopped {
            return g;
        }
        self.grids.insert(id, g.clone());
        g
    }

    /// Leaves columns with `visibility: collapse` without width.
    fn take_columns(&self, g: &mut Grid) {
        let Grid { columns, gone, cols, col_groups, .. } = g;
        for &(c, at, span) in cols.iter().chain(col_groups.iter()) {
            if self.st(c).text.visibility != Visibility::Collapse {
                continue;
            }
            gone.resize(columns.len(), -1.0);
            let end = (at.saturating_add(span) as usize).min(columns.len());
            let all = columns.get_mut(at as usize..end).unwrap_or_default();
            for (k, gone) in all.iter_mut().zip(gone.iter_mut().skip(at as usize)) {
                if *gone < 0.0 {
                    *gone = k.max;
                    *k = Column {
                        fixed: true,
                        ..Column::default()
                    };
                }
            }
        }
    }

    fn is_fixed(&self, id: u32) -> bool {
        let l = &self.st(id).layout;
        l.table_layout == TableLayout::Fixed && !crate::sized::is_auto(&l.width)
    }

    fn cell_sizes(&mut self, id: u32, fixed: bool) -> Column {
        let e = self.edges(id, 0.0);
        let l = &self.st(id).layout;
        let (min, max) = if fixed {
            (0.0, 0.0)
        } else {
            self.content_sizes(id)
        };
        let min = self.clamp_width(id, min, None, 0.0, &e);
        let mut k = Column {
            min,
            max: max.max(min),
            ..Default::default()
        };
        match &l.width {
            s @ Dim::Length(v) if v.has_percent() && s.calc_size().is_none() => {
                k.percent = finite(v.resolve(1.0)).clamp(0.0, 1.0);
                if l.box_sizing == lean_style::BoxSizing::ContentBox {
                    k.edges = e.x();
                }
            }
            s => {
                if let Some(w) = self.width_value(id, s, None, 0.0, &e) {
                    k.fixed = true;
                    k.max = w.max(min);
                }
            }
        }
        k
    }

    fn frame(&self, id: u32) -> (Edges, f32, f32) {
        let e = self.edges(id, 0.0);
        let (x, y) = self.spacing(id);
        (e, x, y)
    }

    pub fn table_content_sizes(&mut self, id: u32) -> (f32, f32) {
        let g = self.grid(id);
        let (e, gap, _) = self.frame(id);
        // A table without columns has no spacing either.
        let gaps = match g.shown() {
            0 => 0.0,
            n => gap * (n + 1) as f32,
        };
        let rest = e.x() + gaps;
        let min: f32 = g.columns.iter().map(|k| k.min).sum();
        let (mut others, mut percent, mut max) = (0.0f32, 0.0f32, 0.0f32);
        for k in &g.columns {
            if k.percent > 0.0 {
                percent += k.percent;
                max = max.max(k.max / k.percent);
            } else {
                others += k.max;
            }
        }
        let plain: f32 = g.columns.iter().map(|k| k.max).sum();
        let parent = self.t.b(id).parent;
        let l = &self.st(id).layout;
        let part = matches!(&l.width, Dim::Length(v) if v.has_percent());
        if part && l.table_layout == TableLayout::Fixed {
            // It takes what there is, whatever is in it.
            max = 1e6;
        } else if parent != NONE && matches!(self.t.b(parent).kind, Kind::Flex | Kind::Grid) {
            // There it would ask for all the room, whatever it needs.
            max = 0.0;
        } else if percent >= 1.0 && others > 0.0 {
            max = 1e6;
        } else if percent > 0.0 && percent < 1.0 {
            max = max.max(others / (1.0 - percent));
        }
        let mut caption = 0.0f32;
        for &c in &g.captions {
            caption = caption.max(self.contribution(c).0);
        }
        let min = (min + rest).max(caption);
        (min, (max.max(plain) + rest).max(min))
    }

    /// Used width of a table with `width: auto`.
    pub fn table_width(&mut self, id: u32, basis: f32, avail: f32, e: &Edges) -> f32 {
        let (min, max) = self.content_sizes(id);
        let w = max.min(avail.max(min));
        self.clamp_width(id, w, Some(basis), avail, e).max(min)
    }

    /// Columns end in the middle of the lines between them, but here each line
    /// belongs to the column in front of it. Moves the ends of the columns
    /// that share the rest of a fixed layout accordingly.
    fn share_lines(&self, g: &Grid, widths: &mut [f32]) {
        let mut lines = vec![0.0f32; widths.len() + 1];
        for c in g.cells.iter().take_while(|c| c.row == 0) {
            let Some(b) = self.t.collapsed_border(c.id) else {
                continue;
            };
            lines[(c.col + c.cols) as usize] = b.width[1];
            if c.col == 0 {
                lines[0] = -b.width[3];
            }
        }
        let shares = |k: &Column| !k.fixed && k.percent == 0.0;
        let n = g.columns.iter().filter(|k| shares(k)).count().max(1) as f32;
        let more = |i: usize| (lines[i + 1] - lines[i]) / 2.0;
        let columns = || (0..widths.len()).filter(|i| shares(&g.columns[*i]));
        let mean = columns().map(more).sum::<f32>() / n;
        let all: Vec<(usize, f32)> = columns().map(|i| (i, more(i) - mean)).collect();
        if all.iter().all(|(i, d)| widths[*i] + d >= 0.0) {
            for (i, d) in all {
                widths[i] += d;
            }
        }
    }

    pub fn layout_table(&mut self, id: u32, w: f32, h: Option<f32>, e: &Edges, full: bool) -> Laid {
        let g = self.grid(id);
        let (gx, gy) = self.spacing(id);
        let n = g.columns.len();
        let gaps = match g.shown() {
            0 => 0.0,
            n => gx * (n + 1) as f32,
        };
        let inner = (w - e.x() - gaps).max(0.0);
        let mut widths = distribute(&g.columns, inner, self.is_fixed(id));
        if self.is_fixed(id) && self.collapses(id) {
            self.share_lines(&g, &mut widths);
        }
        // Left edge of every column, and one more.
        let mut xs = Vec::with_capacity(n + 1);
        let rtl = self.st(id).text.direction == Direction::Rtl;
        // These offsets are measured from inline-start before mirroring.
        let mut x = if rtl { e.right() } else { e.left() } + gx;
        for (i, v) in widths.iter().enumerate() {
            xs.push(x);
            x += if g.is_gone(i) { 0.0 } else { v + gx };
        }
        xs.push(x);
        let span_x = |c: &Cell| {
            let (a, z) = (xs[c.col as usize], xs[(c.col + c.cols) as usize] - gx);
            // Rounding must not make it less than nothing.
            let room = (z - a).max(0.0);
            if rtl {
                (w - z, room)
            } else {
                (a, room)
            }
        };

        let mut y = 0.0;
        let caption = |side: CaptionSide, y: &mut f32, this: &mut Self| {
            for &c in &g.captions {
                if this.st(c).text.caption_side != side {
                    continue;
                }
                let m = this.margins(c, w);
                let ce = this.edges(c, w);
                let cw = this.used_width(c, w, w - m[1] - m[3], &ce);
                let ch = this.layout_root(c, cw, None, Cb { w, h: None }, full).h;
                let b = this.t.m(c);
                (b.x, b.y) = (m[3], *y + m[0]);
                *y += ch + m[0] + m[2];
                this.offset_relative(c, Cb { w, h: None });
            }
        };
        caption(CaptionSide::Top, &mut y, self);
        let area_y = y;
        // The style is about the height without the captions. One that comes
        // from outside, as for a stretched item, is that of all together.
        let mut h = h;
        // But the main size that a column gives a table is that of its rows.
        let parent = self.t.b(id).parent;
        let in_column = parent != NONE && {
            let st = self.st(parent);
            self.t.b(parent).kind == Kind::Flex
                && matches!(st.rare.flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse)
                && !matches!(self.st(id).rare.flex_basis, FlexBasis::Auto)
        };
        if h.is_some() && !in_column && !g.captions.is_empty() && self.st(id).layout.height == Dim::Auto {
            let mut under = 0.0;
            caption(CaptionSide::Bottom, &mut under, self);
            h = h.map(|h| (h - area_y - under).max(0.0));
        }

        // Row heights.
        let mut heights: Vec<f32> = Vec::with_capacity(g.rows.len());
        // Baseline of each row below its top.
        let mut bases = vec![0.0f32; g.rows.len()];
        let mut below = vec![0.0f32; g.rows.len()];
        for r in &g.rows {
            let (own, min, _) = self.heights(r.id, None, &Edges::default());
            heights.push(own.unwrap_or(0.0).max(min));
        }
        let mut laid = Vec::with_capacity(g.cells.len());
        for c in &g.cells {
            let cw = g.natural(c).unwrap_or_else(|| span_x(c).1);
            self.show(c.id);
            let l = self.layout_root(c.id, cw, None, Cb { w: cw, h: None }, full);
            let r = c.row as usize;
            // Cells without a line are not aligned with others.
            let base = l
                .first
                .filter(|_| aligns_baseline(&self.st(c.id).layout.vertical_align));
            if let Some(base) = base {
                bases[r] = bases[r].max(base);
                if c.rows == 1 {
                    below[r] = below[r].max(l.h - base);
                }
            }
            if c.rows == 1 {
                heights[r] = heights[r].max(l.h);
            }
            laid.push(l);
        }
        for r in 0..heights.len() {
            heights[r] = heights[r].max(bases[r] + below[r]);
        }
        // Rows that a cell begins in.
        let mut begun = vec![false; heights.len()];
        for c in &g.cells {
            begun[c.row as usize] = true;
        }
        for (c, l) in g.cells.iter().zip(&laid).filter(|(c, _)| c.rows > 1) {
            let end = (c.row + c.rows) as usize;
            // Whether it spans to the end of the table, over nothing there.
            let trails = end == begun.len() && !begun[end - 1];
            let rows = &mut heights[c.row as usize..(c.row + c.rows) as usize];
            let filled = rows.iter().sum::<f32>();
            let more = l.h - filled - gy * (c.rows - 1) as f32;
            match rows.last_mut() {
                // Of rows without any height, the last one takes it all,
                // unless the table ends in rows of nothing but the span.
                Some(last) if filled <= 0.0 && !trails => *last += more.max(0.0),
                _ => grow(rows, more),
            }
        }
        // What rows ask for by themselves or by their cells: a part of a
        // height, and to keep theirs.
        let part = |s: &Dim| match s {
            Dim::Length(v) if v.has_percent() => finite(v.resolve(1.0)).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let own = |id: u32| part(&self.st(id).layout.height);
        let auto = |id: u32| crate::sized::is_auto(&self.st(id).layout.height);
        let mut parts: Vec<f32> = g.rows.iter().map(|r| own(r.id)).collect();
        let mut free: Vec<bool> = g.rows.iter().map(|r| auto(r.id)).collect();
        for c in g.cells.iter().filter(|c| c.rows == 1) {
            let r = c.row as usize;
            parts[r] = parts[r].max(own(c.id));
            free[r] &= auto(c.id);
        }
        let gaps = if heights.is_empty() {
            0.0
        } else {
            gy * (heights.len() + 1) as f32
        };
        // A row group with a height is at least that high.
        let mut at = 0;
        while at < g.rows.len() {
            let group = g.rows[at].group;
            let count = g.rows[at..].iter().take_while(|r| r.group == group).count();
            let range = at..at + count;
            at = range.end;
            if group == NONE {
                continue;
            }
            let high = match &self.st(group).layout.height {
                Dim::Length(v) if v.has_percent() => h.map(|h| {
                    let room = (h - gaps - e.y()).max(0.0);
                    finite(v.resolve(1.0)).clamp(0.0, 1.0) * room
                }),
                Dim::Length(v) => v.to_px().map(finite),
                _ => None,
            };
            let Some(high) = high else {
                continue;
            };
            let room = (high - gy * (count - 1) as f32).max(0.0);
            let more = room - heights[range.clone()].iter().sum::<f32>();
            share_height(
                &mut heights[range.clone()],
                &parts[range.clone()],
                &free[range.clone()],
                more,
                room,
            );
            // Then it does not grow with the table unless all are like that.
            free[range].fill(false);
        }
        if let Some(h) = h {
            let have = heights.iter().sum::<f32>() + gaps + e.y();
            share_height(&mut heights, &parts, &free, h - have, h - gaps - e.y());
        }

        // Rows that are collapsed take no space.
        let gone = |r: &Row| {
            let v = |id: u32| self.st(id).text.visibility == Visibility::Collapse;
            v(r.id) || r.group != NONE && v(r.group)
        };
        let gone: Vec<bool> = g.rows.iter().map(gone).collect();
        for (h, _) in heights.iter_mut().zip(&gone).filter(|r| *r.1) {
            *h = 0.0;
        }

        // Positions.
        let mut ys = Vec::with_capacity(heights.len() + 1);
        y += e.top() + if heights.is_empty() { 0.0 } else { gy };
        for (v, gone) in heights.iter().zip(&gone) {
            ys.push(y);
            y += if *gone { 0.0 } else { v + gy };
        }
        ys.push(y);
        let row_x = e.left() + gx;
        let row_w = (w - e.x() - 2.0 * gx).max(0.0);
        let mut i = 0;
        while i < g.rows.len() {
            let group = g.rows[i].group;
            let mut end = i + 1;
            if group != NONE {
                while end < g.rows.len() && g.rows[end].group == group {
                    end += 1;
                }
                let top = ys[i];
                self.set_size(group, row_w, (ys[end] - gy - top).max(0.0));
                let b = self.t.m(group);
                (b.x, b.y) = (row_x, top);
            }
            for r in i..end {
                let id = g.rows[r].id;
                self.set_size(id, row_w, heights[r]);
                let b = self.t.m(id);
                (b.x, b.y) = match group {
                    NONE => (row_x, ys[r]),
                    _ => (0.0, ys[r] - ys[i]),
                };
            }
            i = end;
        }
        for (c, l) in g.cells.iter().zip(&laid) {
            let (x, cw) = span_x(c);
            let r = c.row as usize;
            let ch = (ys[r + c.rows as usize] - gy - ys[r]).max(0.0);
            if g.natural(c).is_some() {
                // It only counts for the height of its row.
                self.hide(c.id);
                self.set_size(c.id, 0.0, ch);
                let b = self.t.m(c.id);
                (b.x, b.y) = (x - row_x, 0.0);
                continue;
            }
            let dy = match self.st(c.id).layout.vertical_align {
                VerticalAlign::Top => 0.0,
                VerticalAlign::Middle => (ch - l.content) / 2.0,
                VerticalAlign::Bottom => ch - l.content,
                _ => l.first.map_or(0.0, |v| bases[r] - v),
            };
            // Less is rounding, which must not decide about percentages.
            let given = matches!(self.st(c.id).layout.height, Dim::Length(_));
            if self.t.b(c.id).has(PCT_H) && (given || ch > l.h + 0.01) {
                let l = self.layout_root(c.id, cw, Some(ch), Cb { w: cw, h: Some(ch) }, full);
                let dy = match self.st(c.id).layout.vertical_align {
                    VerticalAlign::Middle => (ch - l.content) / 2.0,
                    VerticalAlign::Bottom => ch - l.content,
                    _ => 0.0,
                };
                if full && dy > 0.0 {
                    self.shift_inside(c.id, dy);
                }
            } else if full && dy > 0.0 {
                self.shift_inside(c.id, dy);
            }
            self.set_size(c.id, cw, ch);
            let b = self.t.m(c.id);
            (b.x, b.y) = (x - row_x, 0.0);
            self.offset_relative(c.id, Cb { w, h: None });
        }
        let mut group = NONE;
        for r in &g.rows {
            self.offset_relative(r.id, Cb { w, h: None });
            if r.group != group {
                group = r.group;
                if group != NONE {
                    self.offset_relative(group, Cb { w, h: None });
                }
            }
        }

        let mut bottom = y + e.bottom();
        if let Some(h) = h {
            bottom = bottom.max(area_y + h);
        }
        let area = TableArea {
            y: area_y,
            h: bottom - area_y,
            columns: !(g.cols.is_empty() && g.col_groups.is_empty()),
        };
        if area.columns && full {
            let last = ys.last().copied().unwrap_or(y) - gy;
            let (top, h) = ys.first().map_or((y, 0.0), |t| (*t, (last - t).max(0.0)));
            let reach = |at: u32, span: u32| {
                let a = xs[(at as usize).min(n)];
                let z = (xs[((at + span) as usize).min(n)] - gx).max(a);
                (if rtl { w - z } else { a }, z - a)
            };
            for &(c, at, span) in &g.col_groups {
                let (x, cw) = reach(at, span);
                self.set_size(c, cw, h);
                let b = self.t.m(c);
                (b.x, b.y) = (x, top);
            }
            for &(c, at, span) in &g.cols {
                let (x, cw) = reach(at, span);
                self.set_size(c, cw, h);
                let group = self.t.b(c).parent;
                let from = match self.t.b(group).kind {
                    Kind::ColumnGroup => (self.t.b(group).x, top),
                    _ => (0.0, 0.0),
                };
                let b = self.t.m(c);
                (b.x, b.y) = (x - from.0, top - from.1);
            }
        }
        let aux = self.t.b(id).aux;
        match self.t.tables.get_mut(aux as usize) {
            Some(t) => *t = area,
            None => {
                let i = push(&mut self.t.tables, area);
                self.t.m(id).aux = i;
            }
        }
        let baseline = |r: usize, table: &Self| {
            let (y, base) = (*ys.get(r)?, *bases.get(r)?);
            if base > 0.0 {
                return Some(y + base);
            }
            // No cell aligns to the baseline: use the first cell's line, or the
            // lowest content edge of cells without any.
            let row = || {
                g.cells
                    .iter()
                    .zip(&laid)
                    .filter(|(c, _)| c.row as usize == r)
            };
            let (_, first) = row().next()?;
            let edge = |id: u32| table.t.b(id).h - table.edges(id, w).bottom();
            let lowest = || row().map(|(c, _)| edge(c.id)).fold(0.0, f32::max);
            Some(y + first.first.unwrap_or_else(lowest))
        };
        let first = baseline(0, self);
        let last = heights.len().checked_sub(1).and_then(|r| baseline(r, self));
        let mut y = bottom;
        caption(CaptionSide::Bottom, &mut y, self);
        Laid {
            h: y,
            first,
            last,
            ..Default::default()
        }
    }

    // ----- collapsing borders -----

    /// Resolves the borders of all tables in the collapsing model. Each
    /// shared border goes to the cell on its left or above it, so tables
    /// have the right size and every line is drawn once.
    /// Looks at boxes starting with `from`.
    pub fn collapse_borders(&mut self, from: u32) {
        let tables: Vec<u32> = (from..self.t.boxes.len() as u32)
            .filter(|&i| self.t.b(i).kind == Kind::Table && self.collapses(i))
            .collect();
        for id in tables {
            self.collapse_table(id);
        }
        self.t.collapsed.sort_unstable_by_key(|c| c.id);
    }

    /// The same for one table, at the end of the list. Returns whether it is
    /// small enough.
    fn collapse_table(&mut self, id: u32) -> bool {
        let g = self.slots(id);
        let (rows, cols) = (g.rows.len(), g.columns.len());
        if rows.saturating_mul(cols) > 4_000_000 {
            return false;
        }
        // The columns and groups of columns, which have borders too.
        let mut tracks = vec![(NONE, NONE); cols];
        for &(c, at, span) in &g.cols {
            let end = (at.saturating_add(span) as usize).min(cols);
            let all = tracks.get_mut(at as usize..end).unwrap_or_default();
            all.iter_mut().for_each(|t| t.0 = c);
        }
        for &(c, at, span) in &g.col_groups {
            let end = (at.saturating_add(span) as usize).min(cols);
            let all = tracks.get_mut(at as usize..end).unwrap_or_default();
            all.iter_mut().for_each(|t| t.1 = c);
        }
        // The halves of the lines around the table.
        let mut outer = [0.0f32; 4];
        let mut at = vec![NONE; rows * cols];
        for (i, c) in g.cells.iter().enumerate() {
            for r in c.row..c.row + c.rows {
                let start = r as usize * cols + c.col as usize;
                at[start..start + c.cols as usize].fill(i as u32);
            }
        }
        let cell = |r: u32, c: u32| {
            if r as usize >= rows || c as usize >= cols {
                return None;
            }
            g.cells.get(at[r as usize * cols + c as usize] as usize)
        };
        // The table comes before its cells, so that the list is in order
        // already for most pages.
        let place = self.t.collapsed.len();
        if !g.cells.is_empty() {
            self.t.collapsed.push(CollapsedBorder {
                id,
                width: outer,
                from: [(id, 0); 4],
            });
        }
        for c in &g.cells {
            let (right, bottom) = (c.col + c.cols, c.row + c.rows);
            let row = g.rows[c.row as usize];
            let end = g.rows[bottom as usize - 1];
            let mut sides = [
                self.side(c.id, 0),
                self.side(c.id, 1),
                self.side(c.id, 2),
                self.side(c.id, 3),
            ];
            let mut meet = |i: usize, id: u32, side: u8| {
                if id != NONE {
                    sides[i] = stronger(sides[i], self.side(id, side));
                }
            };
            if let Some(n) = cell(c.row, right) {
                meet(1, n.id, 3);
            }
            let ends = right as usize >= cols;
            if ends {
                meet(1, row.id, 1);
                meet(1, row.group, 1);
            }
            let first = tracks[c.col as usize];
            let last = tracks[right as usize - 1];
            let next = tracks.get(right as usize).copied().unwrap_or((NONE, NONE));
            meet(1, last.0, 1);
            meet(1, next.0, 3);
            if last.1 != next.1 {
                meet(1, last.1, 1);
                meet(1, next.1, 3);
            }
            if ends {
                meet(1, id, 1);
            }
            if let Some(n) = cell(bottom, c.col) {
                meet(2, n.id, 0);
            }
            meet(2, end.id, 2);
            match g.rows.get(bottom as usize) {
                Some(n) => {
                    meet(2, n.id, 0);
                    if n.group != end.group {
                        meet(2, end.group, 2);
                        meet(2, n.group, 0);
                    }
                }
                None => {
                    meet(2, end.group, 2);
                    meet(2, first.0, 2);
                    meet(2, first.1, 2);
                    meet(2, id, 2);
                }
            }
            if c.row == 0 {
                meet(0, row.id, 0);
                meet(0, row.group, 0);
                meet(0, first.0, 0);
                meet(0, first.1, 0);
                meet(0, id, 0);
            }
            if c.col == 0 {
                meet(3, row.id, 3);
                meet(3, row.group, 3);
                meet(3, first.0, 3);
                meet(3, first.1, 3);
                meet(3, id, 3);
            }
            let around = [c.row == 0, ends, bottom as usize >= rows, c.col == 0];
            for i in 0..4 {
                if around[i] {
                    outer[i] = outer[i].max(sides[i].width / 2.0);
                }
            }
            if c.row > 0 {
                sides[0].width = 0.0;
            }
            if c.col > 0 {
                sides[3].width = 0.0;
            }
            self.t.collapsed.push(CollapsedBorder {
                id: c.id,
                width: sides.map(|s| s.width),
                from: sides.map(|s| s.from),
            });
        }
        let ids: Vec<u32> = g.cells.iter().map(|c| c.id).collect();
        for c in ids {
            self.t.m(c).flags |= COLLAPSED;
        }
        if !g.cells.is_empty() {
            self.t.collapsed[place].width = outer;
            self.t.m(id).flags |= COLLAPSED;
        }
        true
    }

    /// Resolves the borders of a table again in which cells or rows were
    /// exchanged. Returns the boxes whose borders have another width than
    /// before; `None` if it is too large.
    pub fn collapse_again(&mut self, id: u32) -> Option<Vec<u32>> {
        let end = self.t.collapsed.len();
        if !self.collapse_table(id) {
            return None;
        }
        let mut new = self.t.collapsed.get(end..).unwrap_or_default().to_vec();
        self.t.collapsed.truncate(end);
        new.sort_unstable_by_key(|c| c.id);
        let old = std::mem::take(&mut self.t.collapsed);
        let mut out = PageVec::with_capacity(old.len().max(new.len()));
        let mut changed = Vec::new();
        let mut new = new.into_iter().peekable();
        for o in old.iter() {
            while let Some(n) = new.next_if(|n| n.id < o.id) {
                out.push(n);
            }
            match new.next_if(|n| n.id == o.id) {
                Some(n) => {
                    if n.width != o.width {
                        changed.push(n.id);
                    }
                    out.push(n);
                }
                None if self.t.b(o.id).extra & DEAD != 0 => {}
                None => out.push(*o),
            }
        }
        new.for_each(|n| out.push(n));
        self.t.collapsed = out;
        Some(changed)
    }

    fn side(&self, id: u32, side: u8) -> Side {
        let v = &self.st(id).visual;
        let (width, style) = match side {
            0 => (v.border_top_width, v.border_top_style),
            1 => (v.border_right_width, v.border_right_style),
            2 => (v.border_bottom_width, v.border_bottom_style),
            _ => (v.border_left_width, v.border_left_style),
        };
        Side {
            width,
            style,
            from: (id, side),
        }
    }
}

fn add_column(g: &mut Grid, id: u32, span: Option<u32>, column: &mut u32) {
    let span = span.unwrap_or(1).min(MAX_COLUMNS);
    if *column < MAX_COLUMNS {
        g.cols.push((id, *column, span));
    }
    *column = column.saturating_add(span);
}

/// Conflict resolution of CSS 2.2 section 17.6.2.1.
fn stronger(a: Side, b: Side) -> Side {
    if a.style == BorderStyle::Hidden {
        return a;
    }
    if b.style == BorderStyle::Hidden {
        return b;
    }
    let rank = |s: BorderStyle| match s {
        BorderStyle::Double => 7,
        BorderStyle::Solid => 6,
        BorderStyle::Dashed => 5,
        BorderStyle::Dotted => 4,
        BorderStyle::Ridge => 3,
        BorderStyle::Outset => 2,
        BorderStyle::Groove => 1,
        _ => 0,
    };
    if b.width > a.width || (b.width == a.width && rank(b.style) > rank(a.style)) {
        b
    } else {
        a
    }
}

fn aligns_baseline(v: &VerticalAlign) -> bool {
    !matches!(
        v,
        VerticalAlign::Top | VerticalAlign::Middle | VerticalAlign::Bottom
    )
}

fn apply_width(k: &mut Column, w: &Dim, edges: f32) {
    if let Dim::Length(v) = w {
        match v.to_px() {
            Some(px) => {
                k.fixed = true;
                k.max = k.max.max(finite(px).max(0.0) + edges);
            }
            None => k.percent = k.percent.max(finite(v.resolve(1.0)).clamp(0.0, 1.0)),
        }
    }
}

/// Distributes `more` over rows in proportion to their height.
fn grow(rows: &mut [f32], more: f32) {
    if more <= 0.0 || rows.is_empty() {
        return;
    }
    let sum: f32 = rows.iter().sum();
    let n = rows.len() as f32;
    for r in rows {
        *r += if sum > 0.0 { more * *r / sum } else { more / n };
    }
}

/// Gives rows `more` height: those with a part of `room` get that first, then
/// those that are `free` to grow, or all if none is.
fn share_height(rows: &mut [f32], parts: &[f32], free: &[bool], mut more: f32, room: f32) {
    if more <= 0.0 {
        return;
    }
    for (row, p) in rows.iter_mut().zip(parts) {
        let add = (p * room - *row).clamp(0.0, more.max(0.0));
        *row += add;
        more -= add;
    }
    let all = !free.contains(&true);
    let takes = |i: usize| all || free.get(i) == Some(&true);
    let mut some: Vec<f32> = rows
        .iter()
        .enumerate()
        .filter(|(i, _)| takes(*i))
        .map(|(_, h)| *h)
        .collect();
    grow(&mut some, more);
    let taking = rows.iter_mut().enumerate().filter(|(i, _)| takes(*i));
    taking.zip(some).for_each(|((_, h), v)| *h = v);
}

/// Raises the columns below a spanning cell to its needs.
fn span_over(cols: &mut [Column], s: Column, gaps: f32) {
    if s.percent > 0.0 {
        let have: f32 = cols.iter().map(|k| k.percent).sum();
        let free: Vec<usize> = (0..cols.len())
            .filter(|&i| cols[i].percent == 0.0)
            .collect();
        let weight: f32 = free.iter().map(|&i| cols[i].max).sum();
        let more = s.percent - have;
        if more > 0.0 {
            for &i in &free {
                cols[i].percent = if weight > 0.0 {
                    more * cols[i].max / weight
                } else {
                    more / free.len() as f32
                };
            }
        }
    }
    let raise = |cols: &mut [Column], need: f32, get: fn(&mut Column) -> &mut f32| {
        let have: f32 = cols.iter_mut().map(|k| *get(k)).sum::<f32>() + gaps;
        let more = need - have;
        if more <= 0.0 {
            return;
        }
        let flexible = cols.iter().any(|k| !k.fixed);
        let takes = |k: &Column| !flexible || !k.fixed;
        let weight: f32 = cols.iter().filter(|k| takes(k)).map(|k| k.max).sum();
        let n = cols.iter().filter(|k| takes(k)).count() as f32;
        for k in cols.iter_mut().filter(|k| takes(k)) {
            let share = if weight > 0.0 {
                k.max / weight
            } else {
                1.0 / n
            };
            *get(k) += more * share;
        }
    };
    raise(cols, s.min, |k| &mut k.min);
    for k in cols.iter_mut() {
        k.max = k.max.max(k.min);
    }
    raise(cols, s.max, |k| &mut k.max);
}

/// Column widths for the space `w` (CSS Tables 3 section 3.9.3): between
/// several guesses that fit less and less of the content's wishes, the two
/// around `w` are mixed; beyond the largest guess the rest is handed out.
fn distribute(cols: &[Column], w: f32, fixed: bool) -> Vec<f32> {
    let n = cols.len();
    if n == 0 {
        return Vec::new();
    }
    if fixed {
        let given = |k: &Column| k.fixed || k.percent > 0.0;
        let mut out: Vec<f32> = cols
            .iter()
            .map(|k| {
                if k.percent > 0.0 {
                    k.percent * w + k.edges
                } else {
                    k.max
                }
            })
            .collect();
        let sum: f32 = out
            .iter()
            .zip(cols)
            .filter(|(_, k)| given(k))
            .map(|(v, _)| v)
            .sum();
        let auto = cols.iter().filter(|k| !given(k)).count();
        for (v, k) in out.iter_mut().zip(cols) {
            if auto > 0 && !given(k) {
                *v = ((w - sum) / auto as f32).max(0.0);
            } else if auto == 0 && sum > 0.0 {
                *v *= (w / sum).max(1.0);
            }
        }
        return out;
    }
    let min = |k: &Column| k.min;
    let percent = |k: &Column| match k.percent > 0.0 {
        true => (k.percent * w).max(k.min),
        false => k.min,
    };
    let specified = |k: &Column| match (k.percent > 0.0, k.fixed) {
        (false, true) => k.max,
        _ => percent(k),
    };
    let max = |k: &Column| match k.percent > 0.0 {
        true => percent(k),
        false => k.max,
    };
    let guesses: [&dyn Fn(&Column) -> f32; 4] = [&min, &percent, &specified, &max];
    let mut below: Vec<f32> = cols.iter().map(min).collect();
    let mut low: f32 = below.iter().sum();
    if w <= low {
        return below;
    }
    for g in &guesses[1..] {
        let next: Vec<f32> = cols.iter().map(g).collect();
        let high: f32 = next.iter().sum();
        if w < high {
            let t = (w - low) / (high - low);
            return below
                .iter()
                .zip(&next)
                .map(|(a, b)| a + (b - a) * t)
                .collect();
        }
        (below, low) = (next, high);
    }
    let more = w - low;
    let auto = |k: &Column| k.percent == 0.0 && !k.fixed;
    let set = |k: &Column| k.percent == 0.0 && k.fixed;
    let by = |takes: &dyn Fn(&Column) -> bool, weight: &dyn Fn(&Column) -> f32| {
        let count = cols.iter().filter(|k| takes(k)).count();
        if count == 0 {
            return None;
        }
        let sum: f32 = cols.iter().filter(|k| takes(k)).map(weight).sum();
        let share = |k: &Column| match (takes(k), sum > 0.0) {
            (false, _) => 0.0,
            (true, true) => weight(k) / sum,
            (true, false) => 1.0 / count as f32,
        };
        Some(cols.iter().map(share).collect::<Vec<f32>>())
    };
    let shares = by(&auto, &|k| k.max)
        .or_else(|| by(&set, &|k| k.max))
        .or_else(|| by(&|_| true, &|k| k.percent))
        .unwrap_or_default();
    for (v, s) in below.iter_mut().zip(shares) {
        *v += more * s;
    }
    below
}
