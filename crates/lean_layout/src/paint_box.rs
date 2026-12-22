//! Backgrounds, borders, shadows, pictures and form controls.

use lean_paint::{
    linear_gradient_line, Border, BorderSide, BoxShadow, Color, CornerRadii, GradientStop,
    LineStyle, Point, Rect, Sampling,
};
use lean_style::{
    BackgroundBox, BackgroundImage, BackgroundRepeat, BackgroundSize, BorderStyle, ComputedStyle,
    GradientDirection, LengthOrAuto, LengthPercentage, LinearGradient, ObjectFit, Position2D,
    RepeatMode,
};

use crate::boxes::*;
use crate::engine::{finite, Edges};
use crate::paint::Painter;

/// Tiles drawn for one background layer at most.
const MAX_TILES: f32 = 4096.0;

const GRAY: Color = Color::rgb(118, 118, 118);
const ACCENT: Color = Color::rgb(0, 117, 255);

/// A style color as a paint color.
pub fn color(c: lean_style::Color, st: &ComputedStyle) -> Color {
    let c = c.resolve(st.text.color);
    Color::rgba(c.r, c.g, c.b, c.a)
}

fn lighter(c: Color, k: f32) -> Color {
    let f = |v: u8| (f32::from(v) + (255.0 - f32::from(v)) * k) as u8;
    Color::rgba(f(c.r), f(c.g), f(c.b), c.a)
}

fn darker(c: Color, k: f32) -> Color {
    let f = |v: u8| (f32::from(v) * (1.0 - k)) as u8;
    Color::rgba(f(c.r), f(c.g), f(c.b), c.a)
}

pub fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (r, q) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (r > x && q > y).then(|| Rect::new(x, y, r - x, q - y))
}

fn shrink(r: Rect, by: [f32; 4]) -> Rect {
    Rect::new(
        r.x + by[3],
        r.y + by[0],
        (r.width - by[1] - by[3]).max(0.0),
        (r.height - by[0] - by[2]).max(0.0),
    )
}

/// Corner radii of a border box, reduced so that they fit.
pub fn radii(st: &ComputedStyle, r: Rect) -> CornerRadii {
    let v = &st.visual;
    let corner = |c: &lean_style::CornerRadius| {
        let (x, y) = (
            finite(c.x.resolve(r.width)).max(0.0),
            finite(c.y.resolve(r.height)).max(0.0),
        );
        if x > 0.0 && y > 0.0 {
            (x, y)
        } else {
            (0.0, 0.0)
        }
    };
    let mut out = CornerRadii {
        top_left: corner(&v.border_top_left_radius),
        top_right: corner(&v.border_top_right_radius),
        bottom_right: corner(&v.border_bottom_right_radius),
        bottom_left: corner(&v.border_bottom_left_radius),
    };
    if out.is_zero() {
        return out;
    }
    let fit = |a: f32, b: f32, room: f32| if a + b > room { room / (a + b) } else { 1.0 };
    let k = fit(out.top_left.0, out.top_right.0, r.width)
        .min(fit(out.bottom_left.0, out.bottom_right.0, r.width))
        .min(fit(out.top_left.1, out.bottom_left.1, r.height))
        .min(fit(out.top_right.1, out.bottom_right.1, r.height));
    if k < 1.0 {
        for c in [
            &mut out.top_left,
            &mut out.top_right,
            &mut out.bottom_right,
            &mut out.bottom_left,
        ] {
            *c = (c.0 * k, c.1 * k);
        }
    }
    out
}

/// Radii of a box that is smaller by `by` on each side.
pub fn inner_radii(r: CornerRadii, by: [f32; 4]) -> CornerRadii {
    let f = |c: (f32, f32), x: f32, y: f32| {
        let v = ((c.0 - x).max(0.0), (c.1 - y).max(0.0));
        if v.0 > 0.0 && v.1 > 0.0 {
            v
        } else {
            (0.0, 0.0)
        }
    };
    CornerRadii {
        top_left: f(r.top_left, by[3], by[0]),
        top_right: f(r.top_right, by[1], by[0]),
        bottom_right: f(r.bottom_right, by[1], by[2]),
        bottom_left: f(r.bottom_left, by[3], by[2]),
    }
}

/// Which parts of an inline box a fragment shows; both ends otherwise.
#[derive(Clone, Copy)]
pub struct Ends {
    pub start: bool,
    pub end: bool,
}

pub const WHOLE: Ends = Ends {
    start: true,
    end: true,
};

impl Painter<'_> {
    /// Shadows, background and border of a box at `r`.
    pub fn decorate(&mut self, id: u32, r: Rect, ends: Ends) {
        let st = self.st(id);
        if st.text.visibility != lean_style::Visibility::Visible {
            return;
        }
        let b = *self.t.b(id);
        let r = match self.t.tables.get(b.aux as usize) {
            Some(a) if b.kind == Kind::Table => Rect::new(r.x, r.y + a.y, r.width, a.h),
            _ => r,
        };
        let v = &st.visual;
        let mut e = self.edges(id);
        let mut corners = radii(st, r);
        if !ends.start {
            (e.border[3], e.padding[3]) = (0.0, 0.0);
            (corners.top_left, corners.bottom_left) = ((0.0, 0.0), (0.0, 0.0));
        }
        if !ends.end {
            (e.border[1], e.padding[1]) = (0.0, 0.0);
            (corners.top_right, corners.bottom_right) = ((0.0, 0.0), (0.0, 0.0));
        }
        for s in st.rare.box_shadow.iter().rev().filter(|s| !s.inset) {
            let c = color(s.color, st);
            if c.a > 0 {
                self.list.box_shadow(BoxShadow {
                    rect: r,
                    radii: corners,
                    offset: Point::new(s.x, s.y),
                    blur: s.blur,
                    spread: s.spread,
                    color: c,
                });
            }
        }
        if id != self.r.canvas.source {
            let n = v.background_image.len();
            let clip = |i: usize| match v.background_clip.len() {
                0 => BackgroundBox::BorderBox,
                k => v.background_clip[i % k],
            };
            let c = color(v.background_color, st);
            let last = clip(n.saturating_sub(1));
            if c.a > 0 && last != BackgroundBox::Text {
                let (area, corner) = clip_area(r, corners, &e, last);
                if corner.is_zero() {
                    self.list.fill_rect(area, c);
                } else {
                    self.list.fill_rounded_rect(area, corner, c);
                }
            }
            for i in (0..n).rev() {
                if clip(i) != BackgroundBox::Text {
                    let (area, corner) = clip_area(r, corners, &e, clip(i));
                    self.background_layer(st, i, r, &e, area, corner);
                }
            }
        }
        self.border(id, r, corners, &e);
    }

    /// The background of the canvas, on all of `area`.
    pub fn canvas(&mut self, area: Rect) {
        let c = self.r.canvas;
        if c.source == NONE {
            return;
        }
        self.list.fill_rect(area, c.color);
        let st = self.st(c.source);
        let root = self.t.b(0).first;
        let id = if root == NONE { c.source } else { root };
        let b = self.t.b(id);
        let r = Rect::new(b.x - self.origin.x, b.y - self.origin.y, b.w, b.h);
        let e = self.edges(id);
        for i in (0..st.visual.background_image.len()).rev() {
            self.background_layer(st, i, r, &e, area, CornerRadii::ZERO);
        }
    }

    fn background_layer(
        &mut self,
        st: &ComputedStyle,
        i: usize,
        r: Rect,
        e: &Edges,
        clip: Rect,
        corners: CornerRadii,
    ) {
        let v = &st.visual;
        let (picture, gradient) = match &v.background_image[i] {
            BackgroundImage::Url(url) => match self.r.images.get(url) {
                Some(p) => (Some(*p), None),
                None => return,
            },
            BackgroundImage::LinearGradient(g) => (None, Some(g.clone())),
            _ => return,
        };
        let origin = match v.background_origin.len() {
            0 => BackgroundBox::PaddingBox,
            n => v.background_origin[i % n],
        };
        let fixed = !v.background_attachment.is_empty()
            && v.background_attachment[i % v.background_attachment.len()]
                == lean_style::BackgroundAttachment::Fixed;
        let area = if fixed {
            Rect::new(0.0, 0.0, self.r.viewport.width, self.r.viewport.height)
        } else {
            clip_area(r, CornerRadii::ZERO, e, origin).0
        };
        let natural = picture.map(|p| (p.size.width, p.size.height));
        let size = match v.background_size.len() {
            0 => BackgroundSize::Size(LengthOrAuto::Auto, LengthOrAuto::Auto),
            n => v.background_size[i % n].clone(),
        };
        let (w, h) = tile_size(&size, natural, area);
        if !(w > 0.0 && h > 0.0) {
            return;
        }
        let (px, py) = match v.background_position.len() {
            0 => (0.0, 0.0),
            n => place(
                &v.background_position[i % n],
                area.width - w,
                area.height - h,
            ),
        };
        let repeat = match v.background_repeat.len() {
            0 => BackgroundRepeat {
                x: RepeatMode::Repeat,
                y: RepeatMode::Repeat,
            },
            n => v.background_repeat[i % n],
        };
        let Some(seen) = intersect(clip, self.visible) else {
            return;
        };
        let span = |mode: RepeatMode, start: f32, size: f32, from: f32, to: f32| {
            if mode == RepeatMode::NoRepeat {
                return (start, 1.0);
            }
            let first = start + ((from - start) / size).floor() * size;
            (first, ((to - first) / size).ceil().max(1.0))
        };
        let (mut w, mut h) = (w, h);
        let (x, mut nx) = span(repeat.x, area.x + px, w, seen.x, seen.right());
        let (y, mut ny) = span(repeat.y, area.y + py, h, seen.y, seen.bottom());
        if nx * ny > MAX_TILES {
            // Very small tiles are mostly plain stripes: stretch them.
            if w <= 2.0 {
                (w, nx) = (w * nx, 1.0);
            }
            if h <= 2.0 {
                (h, ny) = (h * ny, 1.0);
            }
            let k = (MAX_TILES / (nx * ny)).sqrt().min(1.0);
            (nx, ny) = ((nx * k).max(1.0), (ny * k).max(1.0));
        }
        let covers = |v: f32, n: f32, size: f32, from: f32, to: f32| {
            v >= from - 0.01 && v + n * size <= to + 0.01
        };
        let inside = corners.is_zero()
            && covers(x, nx, w, clip.x, clip.right())
            && covers(y, ny, h, clip.y, clip.bottom());
        if !inside {
            self.list.push_clip_rounded_rect(clip, corners);
        }
        for iy in 0..ny as u32 {
            for ix in 0..nx as u32 {
                let tile = Rect::new(x + ix as f32 * w, y + iy as f32 * h, w, h);
                if let Some(p) = picture {
                    self.list.image(p.id, tile, None, Sampling::default());
                } else if let Some(g) = &gradient {
                    self.gradient(g, tile, st);
                }
            }
        }
        if !inside {
            self.list.pop_clip();
        }
    }

    fn gradient(&mut self, g: &LinearGradient, r: Rect, st: &ComputedStyle) {
        let degrees = match g.direction {
            GradientDirection::Angle(d) => d,
            GradientDirection::Corner(right, bottom) => {
                // The 50% line runs through the two other corners.
                let a = (r.height / r.width.max(0.01)).atan().to_degrees();
                match (right, bottom) {
                    (true, false) => a,
                    (true, true) => 180.0 - a,
                    (false, true) => 180.0 + a,
                    (false, false) => 360.0 - a,
                }
            }
        };
        let (start, end) = linear_gradient_line(r, degrees);
        let len = ((end.x - start.x).powi(2) + (end.y - start.y).powi(2)).sqrt();
        if g.stops.is_empty() || !len.is_finite() {
            return;
        }
        let mut at: Vec<Option<f32>> = g
            .stops
            .iter()
            .map(|s| {
                let p = s.position.as_ref()?;
                Some(finite(p.resolve(len)) / len.max(0.001))
            })
            .collect();
        let n = at.len();
        at[0] = at[0].or(Some(0.0));
        at[n - 1] = at[n - 1].or(Some(1.0));
        // Positions never go back.
        let mut most = f32::NEG_INFINITY;
        for v in at.iter_mut().flatten() {
            most = most.max(*v);
            *v = most;
        }
        // Missing ones are spread evenly.
        let mut i = 0;
        while i < n {
            if at[i].is_none() {
                let end = (i..n).find(|&j| at[j].is_some()).unwrap_or(n - 1);
                let (a, b) = (at[i - 1].unwrap_or(0.0), at[end].unwrap_or(1.0));
                let steps = (end - i + 1) as f32;
                for (k, v) in at[i..end].iter_mut().enumerate() {
                    *v = Some(a + (b - a) * (k + 1) as f32 / steps);
                }
                i = end;
            }
            i += 1;
        }
        let mut stops: Vec<GradientStop> = g
            .stops
            .iter()
            .zip(&at)
            .map(|(s, at)| GradientStop {
                offset: at.unwrap_or(0.0),
                color: color(s.color, st),
            })
            .collect();
        let (first, last) = (stops[0].offset, stops[n - 1].offset);
        let period = last - first;
        if g.repeating && period > 0.002 && (first > 0.0 || last < 1.0) {
            let base = stops.clone();
            stops.clear();
            let mut k = -(first / period).ceil();
            while first + k * period < 1.0 && stops.len() < 4096 {
                stops.extend(base.iter().map(|s| GradientStop {
                    offset: s.offset + k * period,
                    ..*s
                }));
                k += 1.0;
            }
        }
        // The list wants offsets from 0 to 1: move the ends of the line.
        let (a, z) = (stops[0].offset, stops[stops.len() - 1].offset);
        let (mut start, mut end) = (start, end);
        if a < 0.0 || z > 1.0 {
            let (dx, dy) = (end.x - start.x, end.y - start.y);
            let (a, z) = (a.min(0.0), z.max(1.0));
            end = Point::new(start.x + dx * z, start.y + dy * z);
            start = Point::new(start.x + dx * a, start.y + dy * a);
            for s in &mut stops {
                s.offset = (s.offset - a) / (z - a);
            }
        }
        self.list.linear_gradient(r, start, end, &stops);
    }

    fn border(&mut self, id: u32, r: Rect, corners: CornerRadii, e: &Edges) {
        if e.border == [0.0; 4] {
            return;
        }
        let collapsed = match self.t.b(id).has(COLLAPSED) {
            true => self.t.collapsed_border(id).copied(),
            false => None,
        };
        let sides = [0u8, 1, 2, 3].map(|i| {
            let (from, side) = collapsed.map_or((id, i), |c| c.from[i as usize]);
            let st = self.st(from);
            let v = &st.visual;
            let (style, c) = match side {
                0 => (v.border_top_style, v.border_top_color),
                1 => (v.border_right_style, v.border_right_color),
                2 => (v.border_bottom_style, v.border_bottom_color),
                _ => (v.border_left_style, v.border_left_color),
            };
            border_side(e.border[i as usize], style, color(c, st), i)
        });
        if sides.iter().any(|s| s.width > 0.0 && s.color.a > 0) {
            self.list.border(Border {
                rect: r,
                radii: corners,
                sides,
            });
        }
    }

    pub fn outline(&mut self, id: u32, r: Rect) {
        let st = self.st(id);
        let v = &st.rare;
        let hidden = matches!(v.outline_style, BorderStyle::None | BorderStyle::Hidden);
        if hidden || v.outline_width <= 0.0 {
            return;
        }
        let by = v.outline_width + v.outline_offset;
        let mut corners = radii(st, r);
        if !corners.is_zero() {
            corners = inner_radii(corners, [-by; 4]);
        }
        let side = border_side(
            v.outline_width,
            v.outline_style,
            color(v.outline_color, st),
            0,
        );
        self.list.border(Border {
            rect: shrink(r, [-by; 4]),
            radii: corners,
            sides: [side; 4],
        });
    }

    // ----- replaced content -----

    /// The picture of a replaced box whose border box is `r`.
    pub fn replaced(&mut self, id: u32, r: Rect) {
        let b = *self.t.b(id);
        let st = self.st(id);
        let Some(p) = self.t.replaced.get(b.aux as usize).copied() else {
            return;
        };
        let e = self.edges(id);
        let by = [e.top(), e.right(), e.bottom(), e.left()];
        let area = shrink(r, by);
        if area.width <= 0.0 || area.height <= 0.0 {
            return;
        }
        let Some(image) = p.image else {
            if p.broken {
                self.missing_picture(id, area, p.alt);
            }
            return;
        };
        let corners = inner_radii(radii(st, r), by);
        let (iw, ih) = (p.w.unwrap_or(area.width), p.h.unwrap_or(area.height));
        let k = (area.width / iw.max(0.01), area.height / ih.max(0.01));
        let scale = match st.rare.object_fit {
            ObjectFit::Fill => None,
            ObjectFit::Contain => Some(k.0.min(k.1)),
            ObjectFit::Cover => Some(k.0.max(k.1)),
            ObjectFit::None => Some(1.0),
            ObjectFit::ScaleDown => Some(k.0.min(k.1).min(1.0)),
        };
        let dest = scale.map_or(area, |s| {
            let (w, h) = (iw * s, ih * s);
            let (x, y) = place(&st.rare.object_position, area.width - w, area.height - h);
            Rect::new(area.x + x, area.y + y, w, h)
        });
        let clip = !corners.is_zero()
            || dest.width > area.width + 0.01
            || dest.height > area.height + 0.01;
        if clip {
            self.list.push_clip_rounded_rect(area, corners);
        }
        self.list.image(image, dest, None, Sampling::default());
        if clip {
            self.list.pop_clip();
        }
    }

    fn missing_picture(&mut self, id: u32, r: Rect, alt: (u32, u32)) {
        if r.width < 4.0 || r.height < 4.0 {
            return;
        }
        let side = BorderSide::new(1.0, Color::rgb(192, 192, 192), LineStyle::Solid);
        self.list.border(Border {
            rect: r,
            radii: CornerRadii::ZERO,
            sides: [side; 4],
        });
        let (a, n) = (alt.0 as usize, alt.1 as usize);
        let style = self.t.b(id).style;
        let font = self.font(style);
        if n > 0 && r.width > font.size * 2.0 && r.height >= font.line_height() {
            let t = self.t;
            let text = t.text.get(a..a + n).unwrap_or("");
            self.list.push_clip_rect(r);
            let at = Point::new(r.x + 4.0, r.y + 2.0 + font.above);
            self.plain_text(style, text, at);
            self.list.pop_clip();
        }
    }

    // ----- form controls -----

    pub fn control(&mut self, id: u32, r: Rect) {
        let b = *self.t.b(id);
        let st = self.st(id);
        let Some(c) = self.t.controls.get(b.aux as usize).copied() else {
            return;
        };
        let native = st.rare.appearance != lean_style::Appearance::None;
        let ink = color(lean_style::Color::Current, st);
        let mid = r.y + r.height / 2.0;
        let ring = |color: Color, radius: f32, width: f32| Border {
            rect: r,
            radii: CornerRadii::uniform(radius),
            sides: [BorderSide::new(width, color, LineStyle::Solid); 4],
        };
        match c.kind {
            ControlKind::Check if native => {
                if c.value > 0.0 {
                    self.list
                        .fill_rounded_rect(r, CornerRadii::uniform(2.5), ACCENT);
                    // A check mark made of two bars.
                    let k = r.width / 13.0;
                    let turn = lean_paint::Affine::translate(r.x + 5.4 * k, r.y + 9.6 * k)
                        .concat(&lean_paint::Affine::rotate_degrees(-45.0));
                    self.list.push_transform(turn);
                    let bar =
                        |x: f32, y: f32, w: f32, h: f32| Rect::new(x * k, y * k, w * k, h * k);
                    self.list.fill_rect(bar(0.0, -1.8, 8.0, 1.8), Color::WHITE);
                    self.list.fill_rect(bar(0.0, -5.0, 1.8, 5.0), Color::WHITE);
                    self.list.pop_transform();
                } else {
                    let round = CornerRadii::uniform(2.5);
                    self.list.fill_rounded_rect(r, round, Color::WHITE);
                    self.list.border(ring(GRAY, 2.5, 1.0));
                }
            }
            ControlKind::Radio if native => {
                let round = r.width.min(r.height) / 2.0;
                self.list
                    .fill_rounded_rect(r, CornerRadii::uniform(round), Color::WHITE);
                if c.value > 0.0 {
                    self.list.border(ring(ACCENT, round, r.width / 13.0 * 3.5));
                } else {
                    self.list.border(ring(GRAY, round, 1.0));
                }
            }
            ControlKind::Select => {
                // A small triangle made of shrinking bars.
                let x = r.right() - 14.0;
                for i in 0..4 {
                    let i = i as f32;
                    let bar = Rect::new(x + i, mid - 2.0 + i, 8.0 - 2.0 * i, 1.0);
                    self.list.fill_rect(bar, ink);
                }
            }
            ControlKind::Range if native => {
                let v = c.value.clamp(0.0, 1.0);
                let round = CornerRadii::uniform(2.5);
                let x = r.x + 8.0 + (r.width - 16.0).max(0.0) * v;
                let track = Rect::new(r.x, mid - 2.5, r.width, 5.0);
                self.list
                    .fill_rounded_rect(track, round, Color::rgb(225, 225, 225));
                let done = Rect::new(r.x, mid - 2.5, (x - r.x).max(0.0), 5.0);
                self.list.fill_rounded_rect(done, round, ACCENT);
                let knob = Rect::new(x - 8.0, mid - 8.0, 16.0, 16.0);
                self.list
                    .fill_rounded_rect(knob, CornerRadii::uniform(8.0), ACCENT);
            }
            ControlKind::Progress | ControlKind::Meter if native => {
                let round = CornerRadii::uniform(r.height.min(8.0) / 2.0);
                self.list
                    .fill_rounded_rect(r, round, Color::rgb(225, 225, 225));
                let v = if c.value < 0.0 { 0.3 } else { c.value.min(1.0) };
                let done = Rect::new(r.x, r.y, r.width * v, r.height);
                let fill = match c.kind {
                    ControlKind::Meter => Color::rgb(16, 124, 16),
                    _ => ACCENT,
                };
                if done.width > 0.0 {
                    self.list.fill_rounded_rect(done, round, fill);
                }
            }
            ControlKind::Color => {
                let area = shrink(r, [5.0; 4]);
                self.list.fill_rect(area, ink);
            }
            _ => {}
        }
    }
}

/// The area and corners for a `background-clip` or `background-origin` value.
fn clip_area(r: Rect, corners: CornerRadii, e: &Edges, b: BackgroundBox) -> (Rect, CornerRadii) {
    let by = match b {
        BackgroundBox::PaddingBox => e.border,
        BackgroundBox::ContentBox => [e.top(), e.right(), e.bottom(), e.left()],
        _ => return (r, corners),
    };
    (shrink(r, by), inner_radii(corners, by))
}

fn place(p: &Position2D, dx: f32, dy: f32) -> (f32, f32) {
    let f = |l: &LengthPercentage, room: f32| finite(l.resolve(room));
    (f(&p.x, dx), f(&p.y, dy))
}

fn tile_size(size: &BackgroundSize, natural: Option<(f32, f32)>, area: Rect) -> (f32, f32) {
    let ratio = natural
        .filter(|n| n.0 > 0.0 && n.1 > 0.0)
        .map(|n| n.0 / n.1);
    let (fit_w, fit_h) = (area.width, area.height);
    match (size, ratio) {
        (BackgroundSize::Cover | BackgroundSize::Contain, None) => (fit_w, fit_h),
        (BackgroundSize::Cover, Some(q)) => {
            let w = fit_w.max(fit_h * q);
            (w, w / q)
        }
        (BackgroundSize::Contain, Some(q)) => {
            let w = fit_w.min(fit_h * q);
            (w, w / q)
        }
        (BackgroundSize::Size(w, h), _) => {
            let w = w.resolve(fit_w).map(|v| finite(v).max(0.0));
            let h = h.resolve(fit_h).map(|v| finite(v).max(0.0));
            match (w, h, ratio) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, Some(q)) => (w, w / q),
                (None, Some(h), Some(q)) => (h * q, h),
                (None, None, Some(_)) => natural.unwrap_or((fit_w, fit_h)),
                (w, h, None) => (w.unwrap_or(fit_w), h.unwrap_or(fit_h)),
            }
        }
    }
}

fn border_side(width: f32, style: BorderStyle, c: Color, side: u8) -> BorderSide {
    let dark = side == 0 || side == 3;
    let (line, c) = match style {
        BorderStyle::None | BorderStyle::Hidden => {
            return BorderSide::new(0.0, c, LineStyle::Solid)
        }
        BorderStyle::Solid => (LineStyle::Solid, c),
        BorderStyle::Dotted => (LineStyle::Dotted, c),
        BorderStyle::Dashed => (LineStyle::Dashed, c),
        BorderStyle::Double => (LineStyle::Double, c),
        BorderStyle::Inset | BorderStyle::Groove => (LineStyle::Solid, shade(c, dark)),
        BorderStyle::Outset | BorderStyle::Ridge => (LineStyle::Solid, shade(c, !dark)),
    };
    BorderSide::new(width, c, line)
}

/// The two tones of `inset` and `outset`.
fn shade(c: Color, dark: bool) -> Color {
    let black = c.r < 32 && c.g < 32 && c.b < 32;
    match (dark, black) {
        (true, false) => darker(c, 0.35),
        (false, true) => lighter(c, 0.35),
        _ => c,
    }
}
