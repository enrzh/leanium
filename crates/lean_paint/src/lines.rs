//! Painting of what goes with text: lines under, over and through it, which
//! leave out the letters they would cross, and outlines of the letters.

use super::*;
use crate::glyphs::{flatten_cubic, flatten_quad};
use tiny_skia::PathSegment;

/// The room between a line and a letter is as wide as the line, up to this.
const MOST_ROOM: f32 = 13.0;
/// How opaque a pixel of a letter has to be to count, of 255.
const INK: u8 = 24;

impl Painter<'_> {
    /// Draws one of the lines of a decoration.
    pub(super) fn decorate(&mut self, run: &TextRun, d: &Decoration, line: DecorationLines, glyphs: &Glyphs) {
        if !d.lines.contains(line) || !(run.width > 0.0 && run.width.is_finite()) {
            return;
        }
        let color = d.color.fade(self.alpha);
        let m = self.fonts.font_metrics(run.font, run.size);
        let pixel = 1.0 / self.ts.mean_scale().max(1e-3);
        let (center, natural) = if line == DecorationLines::UNDERLINE {
            (m.underline_offset, m.underline_thickness)
        } else if line == DecorationLines::OVERLINE {
            (-m.ascent, m.underline_thickness)
        } else {
            (m.strikeout_offset, m.strikeout_thickness)
        };
        let thickness = d
            .thickness
            .filter(|t| t.is_finite() && *t >= 0.0)
            .unwrap_or(natural)
            .max(pixel);
        // Whole device pixels keep the line equally strong along the page.
        let thickness = (thickness / pixel).round() * pixel;
        // Thicker underlines grow away from the text.
        let usual = match line == DecorationLines::UNDERLINE && d.thickness.is_some() {
            true => (natural.max(pixel) / pixel).round() * pixel,
            false => thickness,
        };
        let (x, w) = (run.origin.x, run.width);
        let offset = d.offset.filter(|_| line == DecorationLines::UNDERLINE);
        let top = run.origin.y + offset.unwrap_or(center - usual / 2.0);
        let all = [(x, x + w)];
        let cut;
        let parts = if d.skip_ink && line != DecorationLines::LINE_THROUGH && color.a > 0 {
            let (above, below) = match d.style {
                LineStyle::Double => (0.0, 3.0 * thickness),
                LineStyle::Wavy => (-thickness, 3.0 * thickness),
                _ => (0.0, thickness),
            };
            let room = thickness.min(MOST_ROOM);
            cut = self.between_letters(run, glyphs, (top + above, top + below), room);
            cut.as_deref().unwrap_or(&all)
        } else {
            &all
        };
        // The parts of one line that is dashed or a wave go on where the line
        // would be without the letters.
        let clipped = parts.len() != 1 || parts[0] != all[0];
        let clipped = clipped && !matches!(d.style, LineStyle::Solid | LineStyle::Double);
        if clipped {
            self.clips.push(self.clip.clone());
            let ts = self.ts;
            self.begin(&ts);
            for (from, to) in parts {
                let high = 8.0 * thickness + 8.0 * pixel;
                let r = Rect::new(*from, top - high, to - from, 2.0 * high);
                add_box(&mut self.scanner, &r, &CornerRadii::ZERO);
            }
            self.clip_to_shape(Rule::NonZero);
        }
        match d.style {
            LineStyle::Solid | LineStyle::Double => {
                let lines = if d.style == LineStyle::Double { 2 } else { 1 };
                for y in [top, top + 2.0 * thickness].into_iter().take(lines) {
                    for (from, to) in parts {
                        let r = Rect::new(*from, y, to - from, thickness);
                        self.fill_box(r, CornerRadii::ZERO, color);
                    }
                }
            }
            LineStyle::Dashed | LineStyle::Dotted => {
                let side = BorderSide::new(thickness, color, d.style);
                let y = ((top / pixel).round() * pixel) + thickness / 2.0;
                let ts = self.ts;
                self.dashed_line((x, y), (x + w, y), &side, &ts);
            }
            LineStyle::Wavy => self.wave(x, top + thickness, w, thickness, color),
        }
        if clipped {
            self.pop_clip();
        }
    }

    fn wave(&mut self, x: f32, y: f32, width: f32, thickness: f32, color: Color) {
        let half = (thickness * 2.0).max(1.0);
        // Bounds the work for absurdly long runs.
        let steps = (width / half).ceil().min(20_000.0) as u32;
        if !self.budget.lines(steps as usize) {
            let r = Rect::new(x, y - thickness / 2.0, width, thickness);
            return self.fill_box(r, CornerRadii::ZERO, color);
        }
        let mut path = PathBuilder::new();
        path.move_to(x, y);
        for i in 0..steps {
            let from = x + i as f32 * half;
            let bend = if i % 2 == 0 { -half } else { half };
            path.quad_to(from + half / 2.0, y + bend, from + half, y);
        }
        let stroke = Stroke {
            width: thickness,
            ..Stroke::default()
        };
        if let Some(path) = path.finish() {
            let ts = self.ts;
            self.push_clip(
                Rect::new(x, y - 2.0 * half, width, 4.0 * half),
                CornerRadii::ZERO,
            );
            self.stroke(&path, &stroke, color, &ts);
            self.pop_clip();
        }
    }

    /// What is left of a line along a run when there is `room` at both sides
    /// of each letter that has ink between two heights; `None` for all of it.
    /// Only letters that can be seen count.
    fn between_letters(
        &mut self,
        run: &TextRun,
        glyphs: &Glyphs,
        (top, bottom): (f32, f32),
        room: f32,
    ) -> Option<Vec<(f32, f32)>> {
        let ts = self.ts;
        let ppem = run.size * ts.a;
        let upright = ts.is_scale_translate() && ts.a == ts.d && ppem <= MAX_CACHED_PPEM;
        let fonts = self.fonts;
        let mut inks: Vec<(f32, f32)> = Vec::new();
        // The rows of pixels that the line is on.
        let row = |y: f32| (ts.d * y + ts.f).round() as i32;
        let rows = (row(top), row(bottom).max(row(top).saturating_add(1)));
        let mut font = None;
        for g in glyphs.clone() {
            let at = Point::new(run.origin.x + g.x, run.origin.y + g.y);
            if !(at.x.is_finite() && at.y.is_finite()) {
                continue;
            }
            if upright {
                let Some((key, x, y)) = self.key(run, g.id, ts.apply(at), ppem, room * ts.a) else {
                    continue;
                };
                fonts.glyph(key, &mut |image| {
                    if let Some((l, r)) = image.ink(rows.0.saturating_sub(y), rows.1.saturating_sub(y)) {
                        let place = |px: i32| (x.saturating_add(px) as f32 - ts.e) / ts.a;
                        inks.push((place(l), place(r)));
                    }
                });
                continue;
            }
            let around = Rect::new(at.x, at.y, 0.0, 0.0).inflate(run.size * 4.0 + room);
            let seen = ts.map_rect(&around).round_out().intersect(&self.clip.rect);
            if seen.is_empty() {
                continue;
            }
            let font = font.get_or_insert_with(|| fonts.face(run.font));
            let Some(font) = font.as_ref().filter(|f| !f.has_bitmap(g.id)) else {
                continue;
            };
            let path = font.glyph_path(g.id, run.size);
            let ink = path.and_then(|p| path_ink(&p, top - at.y, bottom - at.y));
            inks.extend(ink.map(|(l, r)| (l + at.x, r + at.x)));
        }
        if inks.is_empty() {
            return None;
        }
        inks.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut out = Vec::with_capacity(inks.len() + 1);
        let (mut from, end) = (run.origin.x, run.origin.x + run.width);
        for (l, r) in inks {
            let to = (l - room).min(end);
            if to > from {
                out.push((from, to));
            }
            from = from.max(r + room);
        }
        if end > from {
            out.push((from, end));
        }
        Some(out)
    }

    /// Draws the outlines of the glyphs, half of them inside.
    pub(super) fn outlines(&mut self, run: &TextRun, glyphs: &Glyphs, color: Color) {
        let fonts = self.fonts;
        let Some(font) = fonts.face(run.font).filter(|_| color.a > 0) else {
            return;
        };
        let stroke = Stroke {
            width: run.stroke,
            ..Stroke::default()
        };
        for g in glyphs.clone() {
            let at = Point::new(run.origin.x + g.x, run.origin.y + g.y);
            // Corners reach out by the miter limit at most.
            let around = Rect::new(at.x, at.y, 0.0, 0.0).inflate(run.size * 2.0 + run.stroke * 2.0);
            let seen = self.ts.map_rect(&around).round_out().intersect(&self.clip.rect);
            if seen.is_empty() || self.budget.lines == 0 || !(at.x.is_finite() && at.y.is_finite()) || font.has_bitmap(g.id) {
                continue;
            }
            // A line has two sides.
            let path = font.glyph_path(g.id, run.size);
            if let Some(path) = path.filter(|p| self.budget.lines(2 * p.len())) {
                let place = self.ts.concat(&Affine::translate(at.x, at.y));
                self.stroke(&path, &stroke, color, &place);
            }
        }
    }
}

impl GlyphImage {
    /// The columns with ink in some rows, relative to the pen.
    fn ink(&self, from: i32, to: i32) -> Option<(i32, i32)> {
        let row = |y: i32| y.saturating_sub(self.top).clamp(0, self.height as i32) as usize;
        let (from, to) = (row(from), row(to));
        // Pictures are none.
        if from >= to || self.color {
            return None;
        }
        // Small numbers for all but a few glyphs.
        let small = |v: usize| u8::try_from(v).unwrap_or(0);
        let band = [small(from), small(to)];
        let [f, t, l, r] = self.band.get();
        let ink = if band[1] > 0 && self.width < 256 && [f, t] == band {
            (usize::from(l), usize::from(r))
        } else {
            let ink = self.scan(from, to);
            if self.width < 256 {
                self.band.set([band[0], band[1], small(ink.0), small(ink.1)]);
            }
            ink
        };
        (ink.0 < ink.1).then(|| (self.left + ink.0 as i32, self.left + ink.1 as i32))
    }

    /// The first column with ink and the one after the last.
    fn scan(&self, from: usize, to: usize) -> (usize, usize) {
        let width = self.width as usize;
        let rows = self.data.get(from * width..to * width).unwrap_or(&[]);
        let mut ink = (width, 0);
        for row in rows.chunks_exact(width.max(1)) {
            let Some(l) = row.iter().position(|c| *c >= INK) else {
                continue;
            };
            let r = row.iter().rposition(|c| *c >= INK).map_or(l, |r| r + 1);
            ink = (ink.0.min(l), ink.1.max(r));
        }
        ink
    }
}

/// From where to where a path has something between two heights.
pub(crate) fn path_ink(path: &Path, top: f32, bottom: f32) -> Option<(f32, f32)> {
    let bounds = path.bounds();
    if bounds.bottom() <= top || bounds.top() >= bottom {
        return None;
    }
    let mut ink = (f32::INFINITY, f32::NEG_INFINITY);
    let mut line = |a: (f32, f32), b: (f32, f32)| {
        let (a, b) = if a.1 <= b.1 { (a, b) } else { (b, a) };
        if b.1 <= top || a.1 >= bottom {
            return;
        }
        let at = |y: f32| match b.1 > a.1 {
            true => a.0 + (b.0 - a.0) * ((y - a.1) / (b.1 - a.1)).clamp(0.0, 1.0),
            false => a.0,
        };
        for x in [at(top), at(bottom)] {
            ink = (ink.0.min(x), ink.1.max(x));
        }
    };
    let (mut start, mut at) = ((0.0, 0.0), (0.0, 0.0));
    let p = |p: tiny_skia::Point| (p.x, p.y);
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(to) => (start, at) = (p(to), p(to)),
            PathSegment::LineTo(to) => {
                line(at, p(to));
                at = p(to);
            }
            PathSegment::QuadTo(c, to) => at = flatten_quad(at, p(c), p(to), &mut line),
            PathSegment::CubicTo(b, c, to) => at = flatten_cubic(at, p(b), p(c), p(to), &mut line),
            PathSegment::Close => {
                line(at, start);
                at = start;
            }
        }
    }
    (ink.0 <= ink.1).then_some(ink)
}
