//! Scan conversion: turns outlines into anti-aliased spans.
//!
//! Outlines are given in absolute device pixels and kept in 24.8 fixed point.
//! Every edge adds the signed area it covers to the pixels it crosses; a
//! running sum along the row then gives exact coverage. All of it is integer
//! arithmetic on absolute coordinates, so clipping to a tile cannot change the
//! coverage of any pixel inside it.

use crate::geometry::{Affine, CornerRadii, IRect, Point, Rect};
use crate::glyphs::{flatten_cubic, flatten_quad};
use crate::scratch;
use tiny_skia::{Path, PathBuilder, PathSegment};

const ONE: i32 = 256;
/// Covered area of a whole pixel, in units of cover times double width.
const FULL: i32 = 1 << FULL_BITS;
const FULL_BITS: u32 = 17;
/// Pixels of a band, so that it fits the fastest cache.
const BAND: usize = 24 * 1024;
/// Changes at the end of a row that belong to no pixel.
const SPARE: usize = 2;
/// Coordinates further out than this many pixels are moved in.
const LIMIT: f32 = 4_000_000.0;

/// How overlapping contours combine.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    NonZero,
    EvenOdd,
}

/// Receives an outline.
pub(crate) trait Outline {
    fn move_to(&mut self, x: f32, y: f32);
    fn line_to(&mut self, x: f32, y: f32);
    fn cubic_to(&mut self, a: (f32, f32), b: (f32, f32), end: (f32, f32));
    fn close(&mut self);
}

impl Outline for PathBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        PathBuilder::move_to(self, x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        PathBuilder::line_to(self, x, y);
    }
    fn cubic_to(&mut self, a: (f32, f32), b: (f32, f32), end: (f32, f32)) {
        PathBuilder::cubic_to(self, a.0, a.1, b.0, b.1, end.0, end.1);
    }
    fn close(&mut self) {
        PathBuilder::close(self);
    }
}

fn fixed(v: f32) -> i32 {
    (v.clamp(-LIMIT, LIMIT) * ONE as f32).round() as i32
}

/// A line that goes down from `(x0, y0)` to `(x1, y1)`.
#[derive(Clone, Copy)]
struct Edge {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    /// 1, or -1 if the outline runs upwards here.
    sign: i32,
}

impl Edge {
    /// Where the edge crosses a height between its ends.
    fn x_at(&self, y: i32) -> i32 {
        if self.x0 == self.x1 || y <= self.y0 {
            return self.x0;
        }
        if y >= self.y1 {
            return self.x1;
        }
        let dx = i64::from(self.x1) - i64::from(self.x0);
        let dy = i64::from(self.y1) - i64::from(self.y0);
        self.x0 + (i64::from(y - self.y0) * dx / dy) as i32
    }
}

/// Receives the coverage of a shape from top to bottom and left to right.
/// What it does not mention is not covered.
pub(crate) trait Sink {
    /// Pixels `l..r` of row `y` with the same coverage.
    fn run(&mut self, y: i32, l: i32, r: i32, cover: u8);
    /// Pixels from `x` on, with one coverage each, which may be 0.
    fn pixels(&mut self, y: i32, x: i32, cover: &[u8]);
}

/// Joins neighbours of the same coverage and leaves out what has none.
struct Joined<F> {
    emit: F,
    y: i32,
    l: i32,
    r: i32,
    cover: u8,
}

impl<F: FnMut(i32, i32, i32, u8)> Joined<F> {
    fn flush(&mut self) {
        if self.cover > 0 && self.l < self.r {
            (self.emit)(self.y, self.l, self.r, self.cover);
        }
    }
}

impl<F: FnMut(i32, i32, i32, u8)> Sink for Joined<F> {
    #[inline]
    fn run(&mut self, y: i32, l: i32, r: i32, cover: u8) {
        if cover == self.cover && l == self.r && y == self.y {
            self.r = r;
            return;
        }
        self.flush();
        (self.y, self.l, self.r, self.cover) = (y, l, r, cover);
    }
    #[inline]
    fn pixels(&mut self, y: i32, x: i32, cover: &[u8]) {
        for (x, c) in (x..).zip(cover) {
            self.run(y, x, x + 1, *c);
        }
    }
}

/// Collects outlines and converts them to spans. Buffers are reused.
#[derive(Default)]
pub(crate) struct Scanner {
    edges: Vec<Edge>,
    /// Numbers of the edges from top to bottom.
    order: Vec<u32>,
    /// Edges that go on below the current band.
    active: Vec<Edge>,
    band: Band,
    start: (f32, f32),
    at: (f32, f32),
    ts: Option<Affine>,
    /// The area to be scanned, a little enlarged: left, top, right, bottom.
    near: [f32; 4],
    /// Something to the right of the area was left out.
    open: bool,
}

/// An outline that is ready to be scanned, by any scanner.
pub(crate) struct Edges {
    edges: Vec<Edge>,
    open: bool,
}

/// Rows that are scanned together.
#[derive(Default)]
struct Band {
    /// Per pixel, how much the covered area changes from the one before it.
    changes: Vec<i32>,
    /// One bit per pixel: it or the next one has a change.
    marks: Vec<u64>,
    /// The rows, and the first column and the number of them.
    top: i32,
    bottom: i32,
    left: i32,
    width: usize,
}

impl Outline for Scanner {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.start = self.map(x, y);
        self.at = self.start;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let to = self.map(x, y);
        self.edge(self.at, to);
        self.at = to;
    }
    fn cubic_to(&mut self, a: (f32, f32), b: (f32, f32), end: (f32, f32)) {
        let (a, b, end) = (
            self.map(a.0, a.1),
            self.map(b.0, b.1),
            self.map(end.0, end.1),
        );
        let [left, top, right, bottom] = self.near;
        let points = [self.at, a, b, end];
        let hidden = points.iter().all(|p| p.1 < top)
            || points.iter().all(|p| p.1 > bottom)
            || points.iter().all(|p| p.0 > right);
        if hidden || points.iter().all(|p| p.0 < left) {
            // Left of the area only the height counts, not the shape.
            if !hidden {
                self.edge(self.at, end);
            }
            self.open |= hidden;
            self.at = end;
            return;
        }
        self.at = flatten_cubic(self.at, a, b, end, |p, q| self.edge(p, q));
    }
    fn close(&mut self) {
        self.edge(self.at, self.start);
        self.at = self.start;
    }
}

/// Bytes per buffer that are kept between pictures.
const MAX_KEPT: usize = 128 << 10;

impl Scanner {
    /// Frees buffers that were needed for something unusual.
    pub fn shrink(&mut self) {
        fn limit<T>(v: &mut Vec<T>) {
            if v.capacity() * size_of::<T>() > MAX_KEPT {
                *v = Vec::new();
            }
        }
        limit(&mut self.edges);
        limit(&mut self.order);
        limit(&mut self.active);
        limit(&mut self.band.changes);
        limit(&mut self.band.marks);
    }

    pub fn bytes(&self) -> usize {
        fn bytes<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        bytes(&self.edges) + bytes(&self.order) + bytes(&self.active) + bytes(&self.band.changes) + bytes(&self.band.marks)
    }

    /// Starts a new shape whose points are mapped by `ts`. Parts outside of
    /// `area`, the clip for the next scan, may be left out.
    pub fn begin(&mut self, ts: &Affine, area: &IRect) {
        let r = area.to_rect().inflate(1.0);
        self.near = [r.x, r.y, r.right(), r.bottom()];
        self.edges.clear();
        self.open = false;
        self.ts = (*ts != Affine::IDENTITY).then_some(*ts);
        self.start = (0.0, 0.0);
        self.at = self.start;
    }

    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        match &self.ts {
            None => (x, y),
            Some(ts) => {
                let p = ts.apply(Point::new(x, y));
                (p.x, p.y)
            }
        }
    }

    fn edge(&mut self, a: (f32, f32), b: (f32, f32)) {
        let (ay, by) = (fixed(a.1), fixed(b.1));
        if ay == by {
            return;
        }
        let (ax, bx) = (fixed(a.0), fixed(b.0));
        self.edges.push(if ay < by {
            Edge {
                x0: ax,
                y0: ay,
                x1: bx,
                y1: by,
                sign: 1,
            }
        } else {
            Edge {
                x0: bx,
                y0: by,
                x1: ax,
                y1: ay,
                sign: -1,
            }
        });
    }

    pub fn add_path(&mut self, path: &Path) {
        for segment in path.segments() {
            match segment {
                PathSegment::MoveTo(p) => self.move_to(p.x, p.y),
                PathSegment::LineTo(p) => self.line_to(p.x, p.y),
                PathSegment::QuadTo(c, p) => {
                    let (c, p) = (self.map(c.x, c.y), self.map(p.x, p.y));
                    self.at = flatten_quad(self.at, c, p, |a, b| self.edge(a, b));
                }
                PathSegment::CubicTo(a, b, p) => self.cubic_to((a.x, a.y), (b.x, b.y), (p.x, p.y)),
                PathSegment::Close => self.close(),
            }
        }
    }

    /// Calls `emit(y, left, right, coverage)` for each run of equal, non-zero
    /// coverage inside `clip`, from top to bottom and left to right.
    pub fn scan(&mut self, clip: &IRect, rule: Rule, emit: impl FnMut(i32, i32, i32, u8)) {
        let mut joined = Joined {
            emit,
            y: 0,
            l: 0,
            r: 0,
            cover: 0,
        };
        self.scan_into(clip, rule, &mut joined);
        joined.flush();
    }

    /// The same for a [`Sink`].
    pub fn scan_into(&mut self, clip: &IRect, rule: Rule, sink: &mut impl Sink) {
        self.close();
        let edges = std::mem::take(&mut self.edges);
        self.scan_list(&edges, self.open, clip, rule, sink);
        self.edges = edges;
    }

    /// Takes the shape out, to be scanned later, inside of the area given to
    /// `begin`.
    pub fn take_edges(&mut self) -> Edges {
        self.close();
        Edges {
            edges: self.edges.as_slice().into(),
            open: self.open,
        }
    }

    pub fn scan_edges(&mut self, shape: &Edges, clip: &IRect, rule: Rule, sink: &mut impl Sink) {
        self.scan_list(&shape.edges, shape.open, clip, rule, sink);
    }

    fn scan_list(
        &mut self,
        edges: &[Edge],
        open: bool,
        clip: &IRect,
        rule: Rule,
        sink: &mut impl Sink,
    ) {
        if clip.is_empty() || edges.is_empty() {
            return;
        }
        let (mut l, mut t, mut r, mut b) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for e in edges {
            (l, r) = (l.min(e.x0.min(e.x1)), r.max(e.x0.max(e.x1)));
            (t, b) = (t.min(e.y0), b.max(e.y1));
        }
        let (t, b) = ((t >> 8).max(clip.t), ((b + ONE - 1) >> 8).min(clip.b));
        let l = (l >> 8).max(clip.l);
        let r = match open {
            true => clip.r,
            false => ((r >> 8) + 1).min(clip.r),
        };
        if l >= r || t >= b {
            return;
        }
        let band = &mut self.band;
        (band.left, band.width) = (l, (r - l) as usize);
        let rows = (BAND / (band.width + SPARE)).clamp(1, (b - t) as usize) as i32;
        if rows == b - t {
            band.start(t, b);
            for e in edges {
                band.add(e);
            }
            return band.sweep(rule, sink);
        }
        self.order.clear();
        self.order.extend((0..).zip(edges).filter(|e| e.1.y1 > t * ONE).map(|e| e.0));
        self.order.sort_unstable_by_key(|i| edges[*i as usize].y0);
        let sorted = |i: usize| self.order.get(i).map(|i| &edges[*i as usize]);
        self.active.clear();
        let (mut top, mut next) = (t, 0);
        while top < b {
            if self.active.is_empty() {
                // Jump over rows without edges.
                match sorted(next) {
                    Some(e) => top = top.max(e.y0 >> 8),
                    None => return,
                }
            }
            let bottom = (top + rows).min(b);
            if top >= bottom {
                return;
            }
            band.start(top, bottom);
            self.active.retain(|e| {
                band.add(e);
                e.y1 > bottom * ONE
            });
            while let Some(e) = sorted(next).filter(|e| e.y0 < bottom * ONE) {
                band.add(e);
                if e.y1 > bottom * ONE {
                    self.active.push(*e);
                }
                next += 1;
            }
            band.sweep(rule, sink);
            top = bottom;
        }
    }
}

impl Band {
    fn start(&mut self, top: i32, bottom: i32) {
        (self.top, self.bottom) = (top, bottom);
        let rows = (bottom - top) as usize;
        // Both are left empty by `sweep`.
        self.changes.resize(rows * (self.width + SPARE), 0);
        self.marks.resize(rows * self.width.div_ceil(64), 0);
    }

    /// Adds what an edge covers to its right.
    fn add(&mut self, e: &Edge) {
        let (top, left) = (self.top * ONE, self.left * ONE);
        let (mut y, end) = (e.y0.max(top), e.y1.min(self.bottom * ONE));
        if y >= end {
            return;
        }
        let row = ((y - top) >> 8) as usize;
        let changes = self.changes.chunks_exact_mut(self.width + SPARE).skip(row);
        let marks = self
            .marks
            .chunks_exact_mut(self.width.div_ceil(64))
            .skip(row);
        let mut x = e.x_at(y) - left;
        for (changes, marks) in changes.zip(marks) {
            let below = ((y | (ONE - 1)) + 1).min(end);
            let to = e.x_at(below) - left;
            add_row(changes, marks, x, to, below - y, e.sign);
            if below == end {
                return;
            }
            (x, y) = (to, below);
        }
    }

    /// Adds up the changes along each row, and clears them.
    fn sweep(&mut self, rule: Rule, sink: &mut impl Sink) {
        let width = self.width;
        let mut covers = [0u8; 64];
        let changes = self.changes.chunks_exact_mut(width + SPARE);
        let marks = self.marks.chunks_exact_mut(width.div_ceil(64));
        for (y, (changes, marks)) in (self.top..).zip(changes.zip(marks)) {
            // The sum up to `at`, where the last changed pixels end.
            let (mut sum, mut at) = (0i32, 0usize);
            let mut carry = 0;
            for (i, m) in marks.iter_mut().enumerate() {
                let m = std::mem::take(m);
                let mut bits = m | m << 1 | carry;
                carry = m >> 63;
                while bits != 0 {
                    let first = bits.trailing_zeros();
                    let count = (bits >> first).trailing_ones();
                    // Adding the lowest bit clears all that follow it.
                    bits &= bits.wrapping_add(1 << first);
                    let x = i * 64 + first as usize;
                    if at < x && sum != 0 {
                        sink.run(
                            y,
                            self.left + at as i32,
                            self.left + x as i32,
                            coverage(sum, rule),
                        );
                    }
                    let end = (x + count as usize).min(width);
                    let Some(part) = changes.get_mut(x..end) else {
                        break;
                    };
                    for (c, v) in covers.iter_mut().zip(part.iter_mut()) {
                        sum = sum.wrapping_add(std::mem::take(v));
                        *c = coverage(sum, rule);
                    }
                    sink.pixels(y, self.left + x as i32, &covers[..end - x]);
                    at = end;
                }
            }
            if at < width && sum != 0 {
                sink.run(
                    y,
                    self.left + at as i32,
                    self.left + width as i32,
                    coverage(sum, rule),
                );
            }
            // What is right of the last pixel.
            changes[width..].fill(0);
        }
    }
}

/// From a covered area. Sums wrap around with 16,384 layers of the same
/// direction.
#[inline(always)]
fn coverage(sum: i32, rule: Rule) -> u8 {
    let v = match rule {
        Rule::NonZero => sum.saturating_abs().min(FULL),
        Rule::EvenOdd => {
            let v = sum & (2 * FULL - 1);
            v.min(2 * FULL - v)
        }
    };
    ((v * 255 + FULL / 2) >> FULL_BITS) as u8
}

/// Adds the part of an edge inside one row. It spans `height` of the row
/// between two horizontal positions, which count from the first pixel.
#[inline]
fn add_row(changes: &mut [i32], marks: &mut [u64], xa: i32, xb: i32, height: i32, sign: i32) {
    let (x0, x1) = (xa.min(xb), xa.max(xb));
    let (first, wide) = (x0 >> 8, x1 - x0);
    // Mostly the edge stays inside of one or two pixels. As nobody can tell
    // which, both cases are the same code. `area` is the part of the height
    // that lies left of the edge in its pixel.
    if first >= 0 && (x1 >> 8) - first <= 1 {
        let x = first as usize;
        let to = (first * ONE + ONE).min(x1);
        // Zero wide is all in the first.
        let part = (height * (to - x0) + i32::from(wide == 0) * height) / wide.max(1);
        let area = part * ((x0 & 255) + (to - first * ONE));
        let rest = height - part;
        let after = rest * (x1 - to);
        let end = marks.len() * 64;
        if let Some([a, b, c]) = changes.get_mut(x..x + 3) {
            *a = a.wrapping_add((part * 2 * ONE - area) * sign);
            *b = b.wrapping_add((area + rest * 2 * ONE - after) * sign);
            *c = c.wrapping_add(after * sign);
            marks[x / 64] |= 1 << (x % 64);
            let next = (x + 1).min(end - 1);
            marks[next / 64] |= u64::from(rest != 0) << (next % 64);
        }
        return;
    }
    let pixels = marks.len() as i32 * 64;
    let mut put = |x: usize, cover: i32, area: i32| {
        // There are more changes than pixels, see `Band::start`.
        if let (Some([a, b]), Some(m)) = (changes.get_mut(x..x + 2), marks.get_mut(x / 64)) {
            *a = a.wrapping_add((cover * 2 * ONE - area) * sign);
            *b = b.wrapping_add(area * sign);
            *m |= 1 << (x % 64);
        }
    };
    if x1 < 0 {
        return put(0, height, 0);
    }
    // How much of the height lies left of a position.
    let done = |x: i32| match height.checked_mul(x - x0) {
        Some(v) => v / wide,
        None => (i64::from(height) * i64::from(x - x0) / i64::from(wide)) as i32,
    };
    let (mut from, mut before) = (x0, 0);
    if first < 0 {
        from = x1.min(0);
        before = if from == x1 { height } else { done(from) };
        put(0, before, 0);
    }
    while from < x1 {
        let x = from >> 8;
        if x >= pixels {
            return;
        }
        let to = ((x + 1) * ONE).min(x1);
        let after = if to == x1 { height } else { done(to) };
        let part = after - before;
        put(x as usize, part, part * (from + to - 2 * x * ONE));
        (from, before) = (to, after);
    }
}

/// Scans a box with sides along the pixels, given by two corners. The same as
/// for its outline, but faster.
pub(crate) fn scan_box(a: (f32, f32), b: (f32, f32), clip: &IRect, sink: &mut impl Sink) {
    // Pixels along one axis with the part of them that is covered: the first,
    // those that are so wholly, and the last.
    let parts = |a: f32, b: f32, low: i32, high: i32| {
        let (a, b) = (fixed(a.min(b)), fixed(a.max(b)));
        let (first, last) = (a >> 8, b >> 8);
        let parts = match first == last {
            true => [(first, first + 1, b - a), (0, 0, 0), (0, 0, 0)],
            false => [
                (first, first + 1, ONE - (a & 255)),
                (first + 1, last, ONE),
                (last, last + 1, b & 255),
            ],
        };
        parts.map(|(l, r, part)| (l.max(low), r.min(high), part))
    };
    let columns = parts(a.0, b.0, clip.l, clip.r);
    for (t, b, height) in parts(a.1, b.1, clip.t, clip.b) {
        let row = columns.map(|(l, r, w)| (l, r, coverage(2 * w * height, Rule::NonZero)));
        for y in t..b {
            for (l, r, cover) in row {
                if l < r && cover > 0 {
                    sink.run(y, l, r, cover);
                }
            }
        }
    }
}

/// Pixels `l..r` of a row with one coverage.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Span {
    pub l: i32,
    pub r: i32,
    pub cover: u8,
}

/// Coverage of a shape as spans per row. A box with round corners needs a few
/// spans per row, whatever its width.
pub(crate) struct SpanMask {
    top: i32,
    /// Start of each row in `spans`, and the end of the last one.
    rows: Vec<u32>,
    spans: Vec<Span>,
}

impl Drop for SpanMask {
    fn drop(&mut self) {
        scratch::put_spans(std::mem::take(&mut self.rows), std::mem::take(&mut self.spans));
    }
}

impl SpanMask {
    /// Collects the shape in `scanner`, limited to `area` and multiplied by
    /// `outer`, which must cover the rows of `area`.
    pub fn new(scanner: &mut Scanner, area: &IRect, rule: Rule, outer: Option<&Self>) -> Self {
        let mut out = Self::empty(area);
        scanner.scan(area, rule, |y, l, r, cover| {
            out.start_row(y);
            match outer {
                None => out.spans.push(Span { l, r, cover }),
                Some(o) => o.overlap(y, l, r, |l, r, c| {
                    let cover = mul(cover, c);
                    if cover > 0 {
                        out.spans.push(Span { l, r, cover });
                    }
                }),
            }
        });
        out.start_row(area.b);
        out.limit();
        out
    }

    fn empty(area: &IRect) -> Self {
        let (mut rows, spans) = scratch::spans();
        rows.reserve(area.height() as usize + 1);
        Self { top: area.t, rows, spans }
    }

    /// Large ones are not used again, so they need no room to grow.
    fn limit(&mut self) {
        if self.spans.capacity() > scratch::MAX_SPANS {
            self.spans.shrink_to_fit();
        }
    }

    fn start_row(&mut self, y: i32) {
        let rows = (i64::from(y) - i64::from(self.top) + 1).max(0) as usize;
        if self.rows.len() < rows {
            self.rows.resize(rows, self.spans.len() as u32);
        }
    }

    pub fn row(&self, y: i32) -> &[Span] {
        let i = (i64::from(y) - i64::from(self.top)) as usize;
        match (self.rows.get(i), self.rows.get(i.wrapping_add(1))) {
            (Some(a), Some(b)) => self.spans.get(*a as usize..*b as usize).unwrap_or_default(),
            _ => &[],
        }
    }

    /// Calls `f(left, right, coverage)` for the covered parts of `l..r`.
    #[inline]
    pub fn overlap(&self, y: i32, l: i32, r: i32, mut f: impl FnMut(i32, i32, u8)) {
        let row = self.row(y);
        let first = if row.len() > 8 {
            row.partition_point(|s| s.r <= l)
        } else {
            0
        };
        for s in &row[first..] {
            if s.l >= r {
                break;
            }
            let (a, b) = (s.l.max(l), s.r.min(r));
            if a < b {
                f(a, b, s.cover);
            }
        }
    }

    /// The rows of `area` made anew: `row` pushes the spans of one.
    fn build(area: &IRect, mut row: impl FnMut(i32, &mut Vec<Span>)) -> Self {
        let mut out = Self::empty(area);
        for y in area.rows() {
            out.start_row(y);
            row(y, &mut out.spans);
        }
        out.start_row(area.b);
        out.limit();
        out
    }

    /// What this one or the other covers.
    pub fn union(&self, other: &Self, area: &IRect) -> Self {
        Self::build(area, |y, out| {
            let (a, b) = (self.row(y), other.row(y));
            let (mut i, mut j, mut x) = (0, 0, area.l);
            loop {
                while a.get(i).is_some_and(|s| s.r <= x) {
                    i += 1;
                }
                while b.get(j).is_some_and(|s| s.r <= x) {
                    j += 1;
                }
                // The coverage from `x` on, and where it changes.
                let at = |s: Option<&Span>| match s {
                    None => (0, i32::MAX),
                    Some(s) if s.l > x => (0, s.l),
                    Some(s) => (s.cover, s.r),
                };
                let ((c, m), (d, n)) = (at(a.get(i)), at(b.get(j)));
                let end = m.min(n);
                if end == i32::MAX {
                    return;
                }
                let cover = c + mul(255 - c, d);
                if cover > 0 {
                    out.push(Span {
                        l: x,
                        r: end,
                        cover,
                    });
                }
                x = end;
            }
        })
    }

    /// The product with an outer mask.
    pub fn within(&self, outer: &Self, area: &IRect) -> Self {
        Self::build(area, |y, out| {
            for s in self.row(y) {
                outer.overlap(y, s.l, s.r, |l, r, c| {
                    let cover = mul(s.cover, c);
                    if cover > 0 {
                        out.push(Span { l, r, cover });
                    }
                });
            }
        })
    }

    /// The smallest box with all that is covered.
    pub fn bounds(&self) -> IRect {
        let mut out = IRect::EMPTY;
        for (y, _) in (self.top..).zip(self.rows.iter().skip(1)) {
            if let [first, .., last] | [first @ last] = self.row(y) {
                out = out.union(&IRect {
                    l: first.l,
                    t: y,
                    r: last.r,
                    b: y + 1,
                });
            }
        }
        out
    }

    /// True if every pixel of `area` is fully covered.
    pub fn is_solid(&self, area: &IRect) -> bool {
        (area.t..area.b).all(|y| {
            let mut row = self.row(y).iter();
            row.any(|s| s.cover == 255 && s.l <= area.l && s.r >= area.r)
        })
    }
}

/// The product of two coverages.
#[inline]
pub(crate) fn mul(a: u8, b: u8) -> u8 {
    if b == 255 {
        return a;
    }
    crate::geometry::div255(u32::from(a) * u32::from(b))
}

/// Control points this far from the corner approximate a quarter circle.
const CORNER: f32 = 1.0 - 0.552_284_8;

/// A corner of a rounded box: the arc between two points around `corner`.
#[derive(Clone, Copy)]
pub(crate) struct Arc {
    pub from: (f32, f32),
    pub a: (f32, f32),
    pub b: (f32, f32),
    pub to: (f32, f32),
}

impl Arc {
    fn new(corner: (f32, f32), from: (f32, f32), to: (f32, f32)) -> Self {
        let near = |p: (f32, f32)| {
            (
                corner.0 + (p.0 - corner.0) * CORNER,
                corner.1 + (p.1 - corner.1) * CORNER,
            )
        };
        Self {
            from,
            a: near(from),
            b: near(to),
            to,
        }
    }

    /// The two halves, each with the same direction.
    pub fn split(&self) -> (Self, Self) {
        let mid = |p: (f32, f32), q: (f32, f32)| ((p.0 + q.0) / 2.0, (p.1 + q.1) / 2.0);
        let (p, q, r) = (
            mid(self.from, self.a),
            mid(self.a, self.b),
            mid(self.b, self.to),
        );
        let (s, t) = (mid(p, q), mid(q, r));
        let m = mid(s, t);
        (
            Self {
                from: self.from,
                a: p,
                b: s,
                to: m,
            },
            Self {
                from: m,
                a: t,
                b: r,
                to: self.to,
            },
        )
    }
}

/// The corners of a box in clockwise order from the top left. Each arc goes
/// clockwise and is a point where the corner is square.
pub(crate) fn box_arcs(r: &Rect, radii: &CornerRadii) -> [Arc; 4] {
    let [tl, tr, br, bl] = radii.fit(r).corners();
    let (l, t, right, b) = (r.x, r.y, r.right(), r.bottom());
    [
        Arc::new((l, t), (l, t + tl.1), (l + tl.0, t)),
        Arc::new((right, t), (right - tr.0, t), (right, t + tr.1)),
        Arc::new((right, b), (right, b - br.1), (right - br.0, b)),
        Arc::new((l, b), (l + bl.0, b), (l, b - bl.1)),
    ]
}

/// Adds a box, with elliptical corners as cubic curves.
pub(crate) fn add_box(out: &mut impl Outline, r: &Rect, radii: &CornerRadii) {
    if r.is_empty() {
        return;
    }
    let arcs = box_arcs(r, radii);
    out.move_to(arcs[0].to.0, arcs[0].to.1);
    for arc in [arcs[1], arcs[2], arcs[3], arcs[0]] {
        out.line_to(arc.from.0, arc.from.1);
        if arc.from != arc.to {
            out.cubic_to(arc.a, arc.b, arc.to);
        }
    }
    out.close();
}

pub(crate) fn add_polygon(out: &mut impl Outline, points: &[(f32, f32); 4]) {
    out.move_to(points[0].0, points[0].1);
    for p in &points[1..] {
        out.line_to(p.0, p.1);
    }
    out.close();
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: IRect = IRect {
        l: 0,
        t: 0,
        r: 99,
        b: 99,
    };

    fn dense(scanner: &mut Scanner, clip: IRect, rule: Rule) -> Vec<u8> {
        let w = clip.width() as usize;
        let mut out = vec![0; w * clip.height() as usize];
        scanner.scan(&clip, rule, |y, l, r, c| {
            let row = (y - clip.t) as usize * w;
            out[row + (l - clip.l) as usize..row + (r - clip.l) as usize].fill(c);
        });
        out
    }

    fn rect(l: i32, t: i32, r: i32, b: i32) -> IRect {
        IRect { l, t, r, b }
    }

    #[test]
    fn coverage_is_exact_area() {
        let mut s = Scanner::default();
        s.begin(&Affine::IDENTITY, &AREA);
        // Covers x 0.5..2.25 and y 0..1.5.
        let r = Rect::new(0.5, 0.0, 1.75, 1.5);
        add_box(&mut s, &r, &CornerRadii::ZERO);
        let got = dense(&mut s, rect(0, 0, 4, 2), Rule::NonZero);
        assert_eq!(got, [128, 255, 64, 0, 64, 128, 32, 0]);
        s.begin(&Affine::IDENTITY, &AREA);
        add_polygon(&mut s, &[(0.0, 0.0), (2.0, 2.0), (0.0, 2.0), (0.0, 1.0)]);
        let got = dense(&mut s, rect(0, 0, 2, 2), Rule::NonZero);
        assert_eq!(got, [128, 0, 255, 128]);
    }

    #[test]
    fn rules_differ_where_contours_overlap() {
        let mut s = Scanner::default();
        for (rule, want) in [
            (Rule::NonZero, [255, 255, 255]),
            (Rule::EvenOdd, [255, 0, 255]),
        ] {
            s.begin(&Affine::IDENTITY, &AREA);
            for x in [0.0, 1.0] {
                add_box(&mut s, &Rect::new(x, 0.0, 2.0, 1.0), &CornerRadii::ZERO);
            }
            assert_eq!(dense(&mut s, rect(0, 0, 3, 1), rule), want);
        }
    }

    #[test]
    fn boxes_have_a_short_way() {
        let mut s = Scanner::default();
        let mut slow_box = |a: (f32, f32), b: (f32, f32), clip: IRect| {
            s.begin(&Affine::IDENTITY, &clip);
            add_polygon(&mut s, &[a, (b.0, a.1), b, (a.0, b.1)]);
            dense(&mut s, clip, Rule::NonZero)
        };
        for i in 0..200 {
            let v = |k: usize| ((i * 37 + k * 101) % 997) as f32 * 0.043 - 5.0;
            let (a, b) = ((v(0), v(1)), (v(2), v(3)));
            let clip = rect(0, 0, 30, 30);
            let mut fast = vec![0; 900];
            let emit = |y: i32, l: i32, r: i32, c| {
                fast[(y * 30 + l) as usize..(y * 30 + r) as usize].fill(c);
            };
            let mut joined = Joined {
                emit,
                y: 0,
                l: 0,
                r: 0,
                cover: 0,
            };
            scan_box(a, b, &clip, &mut joined);
            joined.flush();
            assert_eq!(fast, slow_box(a, b, clip), "{a:?} {b:?}");
        }
    }

    #[test]
    fn bands_do_not_show() {
        let mut s = Scanner::default();
        // Higher than a band, and more than 64 pixels wide.
        let area = rect(0, 0, 1000, 200);
        s.begin(&Affine::IDENTITY, &area);
        add_polygon(
            &mut s,
            &[(1.5, 1.0), (990.0, 3.0), (700.0, 199.0), (4.0, 150.0)],
        );
        let all = dense(&mut s, area, Rule::NonZero);
        for y in 0..200 {
            let line = rect(0, y, 1000, y + 1);
            let start = y as usize * 1000;
            assert_eq!(dense(&mut s, line, Rule::NonZero), all[start..start + 1000]);
        }
    }

    #[test]
    fn clipping_never_changes_coverage() {
        let mut s = Scanner::default();
        let all = rect(-20, -20, 140, 140);
        for i in 0..40 {
            let shape = |s: &mut Scanner, clip: IRect| {
                let ts = Affine::translate(60.0, 60.0)
                    .concat(&Affine::rotate_degrees(i as f32 * 13.7))
                    .concat(&Affine::scale(1.0 + i as f32 * 0.07, 0.8));
                s.begin(&ts, &clip);
                let radii = CornerRadii::circular(i as f32, 3.0, 17.0, 0.0);
                add_box(s, &Rect::new(-40.3, -25.1, 77.7, 51.9), &radii);
                add_box(s, &Rect::new(-20.3, -15.1, 37.7, 21.9), &radii);
            };
            shape(&mut s, all);
            let full = dense(&mut s, all, Rule::EvenOdd);
            for (l, t, w, h) in [(-20, -20, 50, 31), (17, 40, 64, 64), (60, 60, 1, 1)] {
                let clip = rect(l, t, l + w, t + h);
                shape(&mut s, clip);
                let tile = dense(&mut s, clip, Rule::EvenOdd);
                for y in 0..h {
                    for x in 0..w {
                        let at = ((t + y + 20) * 160 + l + x + 20) as usize;
                        assert_eq!(tile[(y * w + x) as usize], full[at], "{i}: {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn masks_join() {
        let mut s = Scanner::default();
        let area = rect(0, 0, 12, 1);
        let mut part = |x: f32, w: f32| {
            s.begin(&Affine::IDENTITY, &AREA);
            add_box(&mut s, &Rect::new(x, 0.0, w, 1.0), &CornerRadii::ZERO);
            SpanMask::new(&mut s, &area, Rule::NonZero, None)
        };
        let (a, b, c) = (part(1.0, 3.5), part(3.0, 3.0), part(8.0, 2.0));
        let covers = |m: &SpanMask| {
            let mut out = [0; 12];
            m.overlap(0, 0, 12, |l, r, c| out[l as usize..r as usize].fill(c));
            out
        };
        let all = a.union(&b, &area).union(&c, &area);
        assert_eq!(
            covers(&all),
            [0, 255, 255, 255, 255, 255, 0, 0, 255, 255, 0, 0]
        );
        let half = a.union(&c, &area);
        assert_eq!(covers(&half)[3..5], [255, 128]);
        assert_eq!(
            covers(&half.within(&b, &area)),
            [0, 0, 0, 255, 128, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn masks_multiply() {
        let mut s = Scanner::default();
        let area = rect(0, 0, 4, 2);
        let mut half = |x: f32, outer: Option<&SpanMask>| {
            s.begin(&Affine::IDENTITY, &AREA);
            add_box(&mut s, &Rect::new(x, 0.0, 9.0, 9.0), &CornerRadii::ZERO);
            SpanMask::new(&mut s, &area, Rule::NonZero, outer)
        };
        let a = half(0.5, None);
        let b = half(0.5, Some(&a));
        let span = |l, r, cover| Span { l, r, cover };
        assert_eq!(b.row(1), [span(0, 1, 64), span(1, 4, 255)]);
        assert_eq!(b.row(2), []);
        assert_eq!(b.row(-1), []);
        assert!(!b.is_solid(&area) && b.is_solid(&rect(1, 0, 4, 2)));
    }
}
