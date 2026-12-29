//! Backgrounds, borders, shadows, pictures and form controls.

use lean_paint::{
    BlendMode, Border, BorderSide, BoxShadow, Color, CornerRadii, LineStyle, Point, Rect,
};
use lean_style::{
    Appearance, BackgroundBox, BorderStyle, ClipPath, ComputedStyle, LengthPercentage, ObjectFit,
    Position2D, Rgba, ShapeRadius,
};

use crate::background::{nth, sampling};
use crate::boxes::*;
use crate::engine::{finite, Edges};
use crate::paint::{LastBorder, Painter};
use crate::turn::Turn;

const GRAY: Color = Color::rgb(140, 144, 151);
/// Border of form controls in the user-agent style sheet.
const CONTROL_EDGE: Rgba = Rgba::rgb(140, 144, 151);
const ACCENT: Color = Color::rgb(0, 117, 255);

/// A style color as a paint color.
pub fn color(c: lean_style::Color, st: &ComputedStyle) -> Color {
    let c = c.resolve(st.text.color);
    Color::rgba(c.r, c.g, c.b, c.a)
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
    let out = fitting(
        [
            &v.border_top_left_radius,
            &v.border_top_right_radius,
            &v.border_bottom_right_radius,
            &v.border_bottom_left_radius,
        ],
        r,
        r,
    );
    if out.is_zero() && st.rare.appearance != Appearance::None && untouched(st) {
        return CornerRadii::uniform(4.0f32.min(r.height / 2.0).min(r.width / 2.0));
    }
    out
}

/// Corners, clockwise from the top left, scaled down so that they fit into
/// `room`. Percentages are those of `r`.
pub fn fitting(corners: [&lean_style::CornerRadius; 4], r: Rect, room: Rect) -> CornerRadii {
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
        top_left: corner(corners[0]),
        top_right: corner(corners[1]),
        bottom_right: corner(corners[2]),
        bottom_left: corner(corners[3]),
    };
    if out.is_zero() {
        return out;
    }
    let fit = |a: f32, b: f32, room: f32| if a + b > room { room / (a + b) } else { 1.0 };
    let k = fit(out.top_left.0, out.top_right.0, room.width)
        .min(fit(out.bottom_left.0, out.bottom_right.0, room.width))
        .min(fit(out.top_left.1, out.bottom_left.1, room.height))
        .min(fit(out.top_right.1, out.bottom_right.1, room.height));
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

/// A form control that kept its default border: it gets round corners. Like
/// in other browsers a page that styles the border starts from square ones.
fn untouched(st: &ComputedStyle) -> bool {
    let v = &st.visual;
    let edge = lean_style::Color::Rgba(CONTROL_EDGE);
    let w = v.border_top_width;
    (w == 1.0 || w == 2.0)
        && v.border_bottom_width == w
        && [
            v.border_top_color,
            v.border_right_color,
            v.border_bottom_color,
            v.border_left_color,
        ] == [edge; 4]
}

/// Radii of a box that is smaller by `by` on each side.
pub fn inner_radii(r: CornerRadii, by: [f32; 4]) -> CornerRadii {
    let f = |c: (f32, f32), x: f32, y: f32| {
        let v = ((c.0 - x).max(0.0), (c.1 - y).max(0.0));
        // Sharp corners stay sharp when they are moved out.
        if v.0 > 0.0 && v.1 > 0.0 && c.0 > 0.0 && c.1 > 0.0 {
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
    /// Widths of the fragments before and after this one. Pictures are
    /// placed as if all of them were in one line.
    pub before: f32,
    pub after: f32,
}

pub const WHOLE: Ends = Ends {
    start: true,
    end: true,
    before: 0.0,
    after: 0.0,
};

/// Width of the slider thumb in CSS pixels, shared with pointer input.
pub fn slider_thumb_width(thumb: Option<&ComputedStyle>, width: f32) -> f32 {
    thumb
        .and_then(|s| s.layout.width.resolve(width))
        .unwrap_or(16.0)
        .clamp(0.0, 100000.0)
}

/// Height of the slider thumb in CSS pixels, shared with pointer input.
pub fn slider_thumb_height(thumb: Option<&ComputedStyle>, height: f32) -> f32 {
    thumb
        .and_then(|s| s.layout.height.resolve(height))
        .unwrap_or(16.0)
        .clamp(0.0, 100000.0)
}

impl Painter<'_> {
    /// Shadows, background and border of a box at `r`.
    pub fn decorate(&mut self, id: u32, r: Rect, ends: Ends) {
        self.decorate_style(id, self.t.b(id).style, r, ends, None);
    }

    fn decorate_style(&mut self, id: u32, style: u32, r: Rect, ends: Ends, width: Option<f32>) {
        let st = &self.r.styles[style as usize];
        if st.text.visibility != lean_style::Visibility::Visible {
            return;
        }
        let b = *self.t.b(id);
        if self.is_blank(style) && self.probe.is_none() && !b.has(COLLAPSED) {
            return;
        }
        let r = match self.t.tables.get(b.aux as usize) {
            Some(a) if b.kind == Kind::Table => Rect::new(r.x, r.y + a.y, r.width, a.h),
            _ => r,
        };
        if self.probe.is_some() {
            return self.touch_box(id, r);
        }
        // The border of a fieldset starts at the middle of its legend.
        let mut top = 0.0;
        if b.first != NONE && b.kind == Kind::Block && !b.has(INLINE_KIDS) {
            let l = self.t.b(b.first);
            if l.extra & LEGEND != 0 {
                top = ((l.h - st.visual.border_top_width) / 2.0).max(0.0);
            }
        }
        let r = Rect::new(r.x, r.y + top, r.width, (r.height - top).max(0.0));
        let v = &st.visual;
        let mut e = self.style_edges(id, st, width);
        let mut corners = CornerRadii::ZERO;
        if self.square != style {
            corners = radii(st, r);
            if corners.is_zero() && r.width > 0.0 && r.height > 0.0 {
                self.square = style;
            }
        }
        if !ends.start {
            (e.border[3], e.padding[3]) = (0.0, 0.0);
            (corners.top_left, corners.bottom_left) = ((0.0, 0.0), (0.0, 0.0));
        }
        if !ends.end {
            (e.border[1], e.padding[1]) = (0.0, 0.0);
            (corners.top_right, corners.bottom_right) = ((0.0, 0.0), (0.0, 0.0));
        }
        // Other boxes are painted through their mask as a whole.
        let inline = b.kind == Kind::Inline && !st.rare.mask_image.is_empty();
        if inline && self.mask(st, r, &e, corners) {
            return;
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
        if self.backgrounds && id != self.r.canvas.source {
            let n = v.background_image.len();
            let clip = |i: usize| {
                let b = nth(&v.background_clip, i).copied();
                b.unwrap_or(BackgroundBox::BorderBox)
            };
            let c = color(v.background_color, st);
            let last = clip(n.saturating_sub(1));
            // The layers are mixed with each other only.
            let mix = crate::background::mix(st);
            if mix.is_some() {
                self.list.push_clip_rect(r);
                self.list.push_blend(BlendMode::Normal);
            }
            if c.a > 0 && last != BackgroundBox::Text {
                let (area, corner) = clip_area(r, corners, &e, last);
                if corner.is_zero() {
                    self.list.fill_rect(area, c);
                } else {
                    self.list.fill_rounded_rect(area, corner, c);
                }
            }
            let (mut all, mut edges) = (r, e);
            if ends.before + ends.after > 0.0 {
                all.x -= ends.before;
                all.width += ends.before + ends.after;
                let own = self.edges(id);
                if ends.before > 0.0 {
                    (edges.border[3], edges.padding[3]) = (own.border[3], own.padding[3]);
                }
                if ends.after > 0.0 {
                    (edges.border[1], edges.padding[1]) = (own.border[1], own.padding[1]);
                }
            }
            for i in (0..n).rev() {
                if clip(i) != BackgroundBox::Text {
                    let (area, corner) = clip_area(r, corners, &e, clip(i));
                    let mode = mix.as_ref().map_or(BlendMode::Normal, |m| m(i));
                    if mode != BlendMode::Normal {
                        self.list.push_blend(mode);
                    }
                    self.background_layer(st, i, all, &edges, area, corner);
                    if mode != BlendMode::Normal {
                        self.list.pop_layer();
                    }
                }
            }
            if mix.is_some() {
                self.list.pop_layer();
                self.list.pop_clip();
            }
        }
        if st.rare.box_shadow.iter().any(|s| s.inset) {
            let (rect, radii) = clip_area(r, corners, &e, BackgroundBox::PaddingBox);
            for s in st.rare.box_shadow.iter().rev().filter(|s| s.inset) {
                let c = color(s.color, st);
                if c.a > 0 && rect.width > 0.0 && rect.height > 0.0 {
                    self.list.inset_box_shadow(BoxShadow {
                        rect,
                        radii,
                        offset: Point::new(s.x, s.y),
                        blur: s.blur,
                        spread: s.spread,
                        color: c,
                    });
                }
            }
        }
        let legend = b.first != NONE
            && matches!(b.kind, Kind::Block)
            && !b.has(INLINE_KIDS)
            && self.t.b(b.first).extra & LEGEND != 0;
        if legend {
            // The border makes room for the legend.
            let l = self.t.b(b.first);
            let (left, right) = (r.x + l.x, r.x + l.x + l.w);
            let end = r.y - top + l.y + l.h;
            for part in [
                Rect::new(r.x, r.y, left - r.x, r.height),
                Rect::new(right, r.y, r.right() - right, r.height),
                Rect::new(left, end, right - left, r.bottom() - end),
            ] {
                if part.width > 0.0 && part.height > 0.0 {
                    self.list.push_clip_rect(part);
                    self.border(id, style, r, corners, &e);
                    self.list.pop_clip();
                }
            }
            return;
        }
        self.border(id, style, r, corners, &e);
        if b.kind == Kind::Block && crate::update::has_columns(st) {
            self.columned(id, r, &e);
        }
    }

    /// Whether most boxes of this style have nothing to paint themselves.
    #[inline]
    pub fn is_blank(&mut self, style: u32) -> bool {
        match self.blank.get(style as usize) {
            Some(Some(known)) => *known,
            Some(None) => {
                let st = &self.r.styles[style as usize];
                let blank = crate::inline::plain(st)
                    && st.rare.mask_image.is_empty()
                    && !crate::update::has_columns(st);
                self.blank[style as usize] = Some(blank);
                blank
            }
            None => false,
        }
    }

    /// The background of the canvas, on all of `area`.
    pub fn canvas(&mut self, area: Rect, embedder_dark: Option<bool>) {
        let c = self.r.canvas;
        if c.source == NONE {
            if embedder_dark.unwrap_or(false) != c.dark {
                self.list.fill_rect(area, c.color);
            }
            return;
        }
        let st = self.st(c.source);
        let ink = if embedder_dark == Some(c.dark) {
            color(st.visual.background_color, st)
        } else {
            c.color
        };
        if ink.a != 0 {
            self.list.fill_rect(area, ink);
        }
        let root = crate::finish::root_box(self.t);
        let id = if root == NONE { c.source } else { root };
        let r = self.r.page_rect(id);
        let r = Rect::new(r.x - self.origin.x, r.y - self.origin.y, r.width, r.height);
        let e = Turn::around(self.st(id)).page_edges(&self.edges(id));
        let mix = crate::background::mix(st);
        for i in (0..st.visual.background_image.len()).rev() {
            let mode = mix.as_ref().map_or(BlendMode::Normal, |m| m(i));
            if mode != BlendMode::Normal {
                self.list.push_blend(mode);
            }
            self.page_layer(st, i, r, &e, area, CornerRadii::ZERO);
            if mode != BlendMode::Normal {
                self.list.pop_layer();
            }
        }
    }

    fn border(&mut self, id: u32, style: u32, r: Rect, corners: CornerRadii, e: &Edges) {
        let b = self.t.b(id);
        let st = &self.r.styles[style as usize];
        if crate::border_image::has(st) && !b.has(COLLAPSED) && self.border_image(st, r, e) {
            return;
        }
        if e.border == [0.0; 4] {
            return;
        }
        let mut from = [0u8, 1, 2, 3].map(|i| (style, i));
        if b.has(COLLAPSED) {
            if let Some(c) = self.t.collapsed_border(id) {
                from = c.from.map(|(id, side)| (self.t.b(id).style, side));
            }
        }
        let same = |l: &&LastBorder| l.style == style && l.from == from && l.widths == e.border;
        let sides = match self.last_border.iter().find(same) {
            Some(last) => last.sides,
            None => {
                let sides = self.border_sides(style, &from, e);
                self.last_border = Some(LastBorder {
                    style,
                    from,
                    widths: e.border,
                    sides,
                });
                sides
            }
        };
        if let Some(sides) = sides {
            self.list.border(Border {
                rect: r,
                radii: corners,
                sides,
            });
        }
    }

    /// The sides of a border, each from a side of a style, if any can be seen.
    fn border_sides(&self, own: u32, from: &[(u32, u8); 4], e: &Edges) -> Option<[BorderSide; 4]> {
        let st = &self.r.styles[own as usize];
        let thin = st.rare.appearance != Appearance::None && untouched(st);
        let side = |i: usize| {
            let (from, side) = from[i];
            let st = &self.r.styles[from as usize];
            let v = &st.visual;
            let (style, c) = match side {
                0 => (v.border_top_style, v.border_top_color),
                1 => (v.border_right_style, v.border_right_color),
                2 => (v.border_bottom_style, v.border_bottom_color),
                _ => (v.border_left_style, v.border_left_color),
            };
            let w = if thin {
                e.border[i].min(1.0)
            } else {
                e.border[i]
            };
            border_side(w, style, color(c, st), Turn::around(st).side(i) as u8)
        };
        let sides = [side(0), side(1), side(2), side(3)];
        let seen = sides.iter().any(|s| s.width > 0.0 && s.color.a > 0);
        seen.then_some(sides)
    }

    pub fn outline(&mut self, id: u32, r: Rect) {
        if self.probe.is_some() {
            return;
        }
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
        let turn = Turn::around(st);
        if turn == Turn::None {
            let corners = radii(st, r);
            return self.picture(id, r, &self.edges(id), corners, p);
        }
        // Pictures stay upright.
        let (e, corners) = (self.edges(id), turn.page_corners(radii(st, r)));
        self.list.push_transform(turn.back_about(r));
        let p = Replaced {
            w: p.h,
            h: p.w,
            ..p
        };
        self.picture(id, turn.page_rect(r), &turn.page_edges(&e), corners, p);
        self.list.pop_transform();
    }

    fn picture(&mut self, id: u32, r: Rect, e: &Edges, corners: CornerRadii, p: Replaced) {
        let st = self.st(id);
        let by = [e.top(), e.right(), e.bottom(), e.left()];
        let area = shrink(r, by);
        if area.width <= 0.0 || area.height <= 0.0 {
            return;
        }
        let Some(image) = p.image else {
            if p.broken {
                self.missing_picture(area);
            } else if p.video_controls {
                self.video(area);
            }
            return;
        };
        let corners = inner_radii(corners, by);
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
        self.list.image(image, dest, None, sampling(st));
        if clip {
            self.list.pop_clip();
        }
    }

    fn missing_picture(&mut self, r: Rect) {
        if r.width < 4.0 || r.height < 4.0 {
            return;
        }
        let side = BorderSide::new(1.0, Color::rgb(192, 192, 192), LineStyle::Solid);
        self.list.border(Border {
            rect: r,
            radii: CornerRadii::ZERO,
            sides: [side; 4],
        });
    }

    /// A film without a picture: a dark screen with a play button.
    fn video(&mut self, r: Rect) {
        self.list.fill_rect(r, Color::rgb(32, 33, 36));
        let d = (r.width.min(r.height) * 0.4).min(56.0).round();
        if d < 16.0 {
            return;
        }
        let (x, y) = (r.x + (r.width - d) / 2.0, r.y + (r.height - d) / 2.0);
        let round = CornerRadii::uniform(d / 2.0);
        let button = Rect::new(x, y, d, d);
        self.list
            .fill_rounded_rect(button, round, Color::rgba(255, 255, 255, 48));
        // The triangle is made of upright bars.
        let (n, w) = (12, d * 0.36 / 12.0);
        for i in 0..n {
            let h = d * 0.42 * (n - i) as f32 / n as f32;
            let left = x + d * 0.36 + i as f32 * w;
            let bar = Rect::new(left, y + (d - h) / 2.0, w, h);
            self.list.fill_rect(bar, Color::WHITE);
        }
    }

    // ----- form controls -----

    pub fn control(&mut self, id: u32, r: Rect) {
        let b = *self.t.b(id);
        let st = self.st(id);
        let Some(c) = self.t.controls.get(b.aux as usize).copied() else {
            return;
        };
        let native = st.rare.appearance != Appearance::None;
        let dark = st.fine().color_scheme.used_dark();
        let field = if dark {
            Color::rgb(48, 48, 48)
        } else {
            Color::WHITE
        };
        let rail = if dark {
            Color::rgb(90, 90, 90)
        } else {
            Color::rgb(225, 225, 225)
        };
        let accent = st.text.accent_color.map_or(ACCENT, |c| color(c, st));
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
                        .fill_rounded_rect(r, CornerRadii::uniform(2.5), accent);
                    // A check mark made of two bars.
                    let around = Turn::around(st);
                    let whole = around.back_about(r);
                    let r = around.page_rect(r);
                    let k = r.width / 13.0;
                    let turn = lean_paint::Affine::translate(r.x + 5.4 * k, r.y + 9.6 * k)
                        .concat(&lean_paint::Affine::rotate_degrees(-45.0));
                    self.list.push_transform(whole.concat(&turn));
                    let bar =
                        |x: f32, y: f32, w: f32, h: f32| Rect::new(x * k, y * k, w * k, h * k);
                    let mark = crate::controls::contrast(accent);
                    self.list.fill_rect(bar(0.0, -1.8, 8.0, 1.8), mark);
                    self.list.fill_rect(bar(0.0, -5.0, 1.8, 5.0), mark);
                    self.list.pop_transform();
                } else {
                    let round = CornerRadii::uniform(2.5);
                    self.list.fill_rounded_rect(r, round, field);
                    self.list.border(ring(GRAY, 2.5, 1.0));
                }
            }
            ControlKind::Radio if native => {
                let round = r.width.min(r.height) / 2.0;
                self.list
                    .fill_rounded_rect(r, CornerRadii::uniform(round), field);
                if c.value > 0.0 {
                    self.list.border(ring(accent, round, r.width / 13.0 * 3.5));
                } else {
                    self.list.border(ring(GRAY, round, 1.0));
                }
            }
            ControlKind::Date if native && r.width >= 18.0 && r.height >= 14.0 => {
                let (x, y) = (r.right() - 16.0, mid - 5.0);
                for (dx, dy, w, h) in [
                    (0., 0., 11., 2.),
                    (0., 9., 11., 1.),
                    (0., 0., 1., 10.),
                    (10., 0., 1., 10.),
                    (2., -2., 1., 3.),
                    (8., -2., 1., 3.),
                    (4., 4., 3., 3.),
                ] {
                    self.list.fill_rect(Rect::new(x + dx, y + dy, w, h), ink);
                }
            }
            ControlKind::Select if native => {
                // Two bars that meet in a corner pointing down.
                let turn = lean_paint::Affine::translate(r.right() - 11.0, mid + 2.5)
                    .concat(&lean_paint::Affine::rotate_degrees(45.0));
                self.list.push_transform(turn);
                self.list.fill_rect(Rect::new(-6.0, -1.5, 6.0, 1.5), ink);
                self.list.fill_rect(Rect::new(-1.5, -6.0, 1.5, 4.5), ink);
                self.list.pop_transform();
            }
            ControlKind::Range | ControlKind::Progress | ControlKind::Meter
                if native || c.kind != ControlKind::Meter =>
            {
                let layout = self.r;
                let styles = &layout.styles;
                let [track, thumb] = c.parts.map(|i| styles.get(i as usize).map(|s| &**s));
                let range = c.kind == ControlKind::Range;
                let v = if c.value < 0.0 { 0.3 } else { c.value.min(1.0) };
                let height = track
                    .and_then(|s| s.layout.height.resolve(r.height))
                    .unwrap_or(if range { 5.0 } else { r.height })
                    .clamp(0.0, 100000.0);
                let bar = Rect::new(r.x, mid - height / 2.0, r.width, height);
                let round = CornerRadii::uniform(height.min(8.0) / 2.0);
                // The progress value belongs to the bar. Range parts are siblings.
                let bar_opacity = if range {
                    1.0
                } else {
                    track.map_or(1.0, |s| s.rare.opacity)
                };
                if bar_opacity <= 0.0
                    || !range
                        && track.is_some_and(|s| s.layout.display == lean_style::Display::None)
                {
                    return;
                }
                if bar_opacity < 1.0 {
                    self.list.push_opacity(bar_opacity);
                }
                let part = |painter: &mut Self, slot: usize, area: Rect, corners, fallback| {
                    let Some(&index) = c.parts.get(slot) else {
                        return;
                    };
                    if area.width <= 0.0 || area.height <= 0.0 {
                        return;
                    }
                    let style = styles.get(index as usize);
                    let opacity = style
                        .filter(|_| range || slot == 1)
                        .map_or(1.0, |s| s.rare.opacity);
                    if opacity <= 0.0
                        || style.is_some_and(|s| s.layout.display == lean_style::Display::None)
                    {
                        return;
                    }
                    if opacity < 1.0 {
                        painter.list.push_opacity(opacity);
                    }
                    // A cursor-only rule also computes to the initial appearance (none).
                    let custom = style.is_some_and(|s| {
                        if range && slot == 1 {
                            s.rare.appearance == Appearance::None
                                && (!native || !crate::inline::plain(s))
                        } else {
                            !native
                        }
                    });
                    if custom {
                        painter.decorate_style(id, index, area, WHOLE, Some(r.width));
                    } else if native {
                        painter.list.fill_rounded_rect(area, corners, fallback);
                    }
                    if opacity < 1.0 {
                        painter.list.pop_layer();
                    }
                };
                part(self, 0, bar, round, rail);
                if range {
                    let w = slider_thumb_width(thumb, r.width);
                    let h = slider_thumb_height(thumb, r.height);
                    let left = r.x + (r.width - w).max(0.0) * v;
                    if native && track.is_none() {
                        let done = Rect::new(bar.x, bar.y, left + w / 2.0 - bar.x, height);
                        if done.width > 0.0 && height > 0.0 {
                            self.list.fill_rounded_rect(done, round, accent);
                        }
                    }
                    let knob = Rect::new(left, mid - h / 2.0, w, h);
                    part(self, 1, knob, CornerRadii::uniform(8.0), accent);
                } else {
                    let done = Rect::new(bar.x, bar.y, bar.width * v, height);
                    let fill = c.tint.unwrap_or(accent);
                    part(self, 1, done, round, fill);
                    if bar_opacity < 1.0 {
                        self.list.pop_layer();
                    }
                }
            }
            ControlKind::Color => {
                let area = shrink(r, [5.0; 4]);
                self.list.fill_rect(area, c.tint.unwrap_or(Color::BLACK));
            }
            _ => {}
        }
    }
}

/// The area and corners for a `background-clip` or `background-origin` value.
pub fn clip_area(
    r: Rect,
    corners: CornerRadii,
    e: &Edges,
    b: BackgroundBox,
) -> (Rect, CornerRadii) {
    let by = match b {
        BackgroundBox::PaddingBox => e.border,
        BackgroundBox::ContentBox => [e.top(), e.right(), e.bottom(), e.left()],
        _ => return (r, corners),
    };
    (shrink(r, by), inner_radii(corners, by))
}

pub fn place(p: &Position2D, dx: f32, dy: f32) -> (f32, f32) {
    let f = |l: &LengthPercentage, room: f32| finite(l.resolve(room));
    (f(&p.x, dx), f(&p.y, dy))
}

pub fn border_side(width: f32, style: BorderStyle, c: Color, side: u8) -> BorderSide {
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

/// The two tones of `inset` and `outset`. The specifications leave them open;
/// these are the usual ones: a third of the range apart, brighter for colors
/// that are too dark for that.
fn shade(c: Color, dark: bool) -> Color {
    const STEP: f32 = 84.0;
    let most = f32::from(c.r.max(c.g).max(c.b));
    if most < 64.0 {
        let by = if dark { STEP as u8 } else { 2 * STEP as u8 };
        return Color {
            r: c.r + by,
            g: c.g + by,
            b: c.b + by,
            a: c.a,
        };
    }
    let to = match dark {
        true => (most - STEP).max(0.0),
        false if most > 230.0 => most,
        false => (most + STEP).min(255.0),
    };
    let f = |v: u8| (f32::from(v) * to / most).round() as u8;
    Color {
        r: f(c.r),
        g: f(c.g),
        b: f(c.b),
        a: c.a,
    }
}

/// The round shapes in a box, and `inset()`: all have straight or elliptic
/// corners. `None` for others.
pub fn rounded(shape: &ClipPath, r: Rect) -> Option<(Rect, CornerRadii)> {
    Some(match shape {
        ClipPath::Inset(by, corners) => {
            let across = |i: usize| finite(by[i].resolve(r.width));
            let down = |i: usize| finite(by[i].resolve(r.height));
            let area = Rect::new(
                r.x + across(3),
                r.y + down(0),
                (r.width - across(1) - across(3)).max(0.0),
                (r.height - down(0) - down(2)).max(0.0),
            );
            (area, fitting(corners.each_ref(), r, area))
        }
        ClipPath::Circle(radius, at) => {
            let (x, y) = (
                finite(at.x.resolve(r.width)),
                finite(at.y.resolve(r.height)),
            );
            let sides = [x.abs(), (r.width - x).abs(), y.abs(), (r.height - y).abs()];
            let radius = match radius {
                ShapeRadius::ClosestSide => sides.into_iter().fold(f32::INFINITY, f32::min),
                ShapeRadius::FarthestSide => sides.into_iter().fold(0.0, f32::max),
                ShapeRadius::Length(l) => l.resolve(r.width.hypot(r.height) / 2f32.sqrt()),
            };
            oval(r, (x, y), (radius, radius))
        }
        ClipPath::Ellipse(radii, at) => {
            let radius = |radius: &ShapeRadius, at: f32, size: f32| match radius {
                ShapeRadius::ClosestSide => at.abs().min((size - at).abs()),
                ShapeRadius::FarthestSide => at.abs().max((size - at).abs()),
                ShapeRadius::Length(l) => l.resolve(size),
            };
            let (x, y) = (
                finite(at.x.resolve(r.width)),
                finite(at.y.resolve(r.height)),
            );
            oval(
                r,
                (x, y),
                (
                    radius(&radii[0], x, r.width),
                    radius(&radii[1], y, r.height),
                ),
            )
        }
        _ => return None,
    })
}

/// A box around an ellipse in `r`, and the corners that make it one.
fn oval(r: Rect, at: (f32, f32), radii: (f32, f32)) -> (Rect, CornerRadii) {
    let radii = (finite(radii.0).max(0.0), finite(radii.1).max(0.0));
    let area = Rect::new(
        r.x + at.0 - radii.0,
        r.y + at.1 - radii.1,
        2.0 * radii.0,
        2.0 * radii.1,
    );
    let round = CornerRadii {
        top_left: radii,
        top_right: radii,
        bottom_right: radii,
        bottom_left: radii,
    };
    (area, round)
}
