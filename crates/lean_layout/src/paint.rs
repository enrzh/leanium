//! Painting order (CSS 2.2 appendix E): walks the box tree and records the
//! visible part into a display list.

mod emphasis;

use std::cell::RefMut;

use lean_paint::{
    Affine, BlendMode, BorderSide, Color, CornerRadii, Decoration, DecorationLines, DisplayList,
    Filter, FontContext, LineStyle, Point, PositionedGlyph, Rect, Sampling,
};
use lean_style::{
    BackgroundBox, ClipPath, ComputedStyle, FilterFunction, LengthOrAuto, LengthPercentage,
    Position, SkipInk, TextDecorationStyle, Visibility,
};

use crate::apart::{Around, Parting, Stays, BEGINS, ENDS, MARK};
use crate::background::average;
use crate::boxes::*;
use crate::engine::{deep, finite, Edges};
use crate::finish::{is_item, page_transform, stacks, transform};
use crate::hit::Probe;
use crate::looks;
use crate::paint_box::{clip_area, color, inner_radii, intersect, radii, rounded, Ends, WHOLE};
use crate::text::{FontInfo, TextCache};
use crate::turn::{is_inner, Letters, Turn};
use crate::under::Pins;
use crate::words::{gaps, is_wide, until_gap};
use crate::{LayoutResult, StickAxis, StickyBox, View};

// Grouping properties require a flat image of the descendants.
fn preserves_depth(st: &ComputedStyle) -> bool {
    use lean_style::{BlendMode, Contain, Effect, Overflow, TransformStyle};
    let r = &st.rare;
    st.extra().transform_style == TransformStyle::Preserve3d
        && [st.layout.overflow_x, st.layout.overflow_y]
            .iter()
            .all(|o| matches!(o, Overflow::Visible | Overflow::Clip))
        && r.opacity == 1.0
        && r.filter.is_empty()
        && r.backdrop_filter.is_empty()
        && st.extra().clip.is_none()
        && r.clip_path.is_none()
        && r.isolation == Effect::None
        && r.mask_image.is_empty()
        && r.mix_blend_mode == BlendMode::Normal
        && !st.contains().has(Contain::PAINT)
}

/// Lines are looked up by position; glyphs may stick out by this much.
const LINE_SLACK: f32 = 64.0;

/// A border and what it was made from.
pub struct LastBorder {
    pub style: u32,
    /// The style and the side of it that each side has its look from.
    pub from: [(u32, u8); 4],
    pub widths: [f32; 4],
    /// Unless none can be seen.
    pub sides: Option<[BorderSide; 4]>,
}

/// How a sticky box moves.
struct Stick {
    /// Across and down.
    axes: [StickAxis; 2],
    /// What it stays in, in the same coordinates.
    port: Rect,
    /// That is the viewport of the window.
    to_viewport: bool,
}

impl Stick {
    fn offset(&self) -> Point {
        let p = &self.port;
        Point::new(
            self.axes[0].offset((p.x, p.right())),
            self.axes[1].offset((p.y, p.bottom())),
        )
    }
}

/// Records what is visible of a page.
pub struct Painter<'a> {
    pub r: &'a LayoutResult,
    pub t: &'a Tree,
    pub list: DisplayList,
    pub(crate) captures: Option<Vec<crate::Snapshot>>,
    /// The part of the list's area that can be seen.
    pub visible: Rect,
    /// Scroll position.
    pub origin: Point,
    /// The viewport in the list's coordinates.
    pub port: Rect,
    /// Which boxes that are fixed to the viewport to paint.
    pub(crate) pins: Pins,
    /// It is marked where one of these begins and ends.
    pub(crate) marks_pins: bool,
    /// Nesting of transforms.
    pub turned: u32,
    /// What to record in lists of their own, if anything.
    pub apart: Option<Box<Parting>>,
    /// While a sticky box is recorded apart: why that is no use, if it is not.
    pub ride: Option<Option<Stays>>,
    /// Instead of recording, look for what is at a point.
    pub probe: Option<Probe>,
    /// This is a first line with styles of its own.
    pub(crate) lead: bool,
    /// Already shaped clusters for the current highlight clip.
    pub(crate) marked_runs: Option<Vec<(f32, lean_paint::ShapedRun)>>,
    /// The style of the highlight that the text is painted in.
    pub(crate) chosen: Option<&'a ComputedStyle>,
    /// Others that lie there, too: only their lines are seen.
    pub(crate) below: Vec<&'a ComputedStyle>,
    pub(crate) fonts: &'a FontContext,
    texts: RefMut<'a, TextCache>,
    /// Reused by `line_of_words`.
    glyphs: Vec<PositionedGlyph>,
    /// Boxes with the same border often follow each other.
    pub last_border: Option<LastBorder>,
    /// By style: whether its boxes have nothing to paint, if that is known.
    pub blank: Vec<Option<bool>>,
    /// The last style found to have square corners.
    pub square: u32,
    pub backgrounds: bool,
}

/// The parts of the string at the end of a line, from left to right, and
/// whether each is read to the left. `left` is the direction of the line.
fn pieces(dots: &str, left: bool) -> Vec<(&str, bool)> {
    if !left || dots.chars().nth(1).is_none() {
        return vec![(dots, false)];
    }
    let info = unicode_bidi::BidiInfo::new(dots, Some(unicode_bidi::Level::rtl()));
    let mut out = Vec::new();
    // It has no lines of its own, so that this is one paragraph.
    for p in info.paragraphs.iter().rev() {
        let (levels, runs) = info.visual_runs(p, p.range.clone());
        let part = |r: std::ops::Range<usize>| Some((dots.get(r.clone())?, levels.get(r.start)?.is_rtl()));
        out.extend(runs.into_iter().filter_map(part));
    }
    out
}

pub fn paint(
    r: &LayoutResult,
    fonts: &FontContext,
    visible: Rect,
    embedder_dark: Option<bool>,
) -> DisplayList {
    // A picture of more than the window shows boxes where they are in a
    // window at its top.
    let size = r.viewport;
    let view = View {
        viewport: Rect {
            width: visible.width.min(size.width),
            height: visible.height.min(size.height),
            ..visible
        },
        clip: visible,
        fixed: true,
    };
    let mut p = painter(r, fonts, &view, None);
    p.draw_over(embedder_dark);
    p.list
}

/// Paints, or looks for what is at a point of the clip area.
pub fn run<'a>(
    r: &'a LayoutResult,
    fonts: &'a FontContext,
    view: &View,
    point: Option<Point>,
) -> Painter<'a> {
    let mut p = painter(r, fonts, view, point);
    p.draw();
    p
}

/// A painter that has not done anything.
pub fn painter<'a>(
    r: &'a LayoutResult,
    fonts: &'a FontContext,
    view: &View,
    point: Option<Point>,
) -> Painter<'a> {
    painter_with_cache(r, fonts, view, point, vec![None; r.styles.len()])
}

pub(crate) fn painter_with_cache<'a>(
    r: &'a LayoutResult,
    fonts: &'a FontContext,
    view: &View,
    point: Option<Point>,
    blank: Vec<Option<bool>>,
) -> Painter<'a> {
    let clean = |r: Rect| {
        Rect::new(
            finite(r.x),
            finite(r.y),
            finite(r.width).max(0.0),
            finite(r.height).max(0.0),
        )
    };
    let (visible, port) = (clean(view.clip), clean(view.viewport));
    // What is just outside gets into blurred backdrops.
    let more = r.tree.backdrop;
    Painter {
        r,
        t: &r.tree,
        list: DisplayList::new(),
        captures: None,
        visible: match point {
            Some(p) => around(p),
            None => Rect::new(0.0, 0.0, visible.width, visible.height).inflate(more),
        },
        origin: Point::new(visible.x, visible.y),
        port: Rect::new(
            port.x - visible.x,
            port.y - visible.y,
            port.width,
            port.height,
        ),
        pins: if view.fixed { Pins::All } else { Pins::Under },
        marks_pins: false,
        turned: 0,
        apart: None,
        ride: None,
        probe: point.map(Probe::new),
        lead: false,
        marked_runs: None,
        chosen: None,
        below: Vec::new(),
        fonts,
        texts: r.texts.borrow_mut(),
        glyphs: Vec::new(),
        last_border: None,
        blank,
        square: NONE,
        backgrounds: true,
    }
}

/// To a whole pixel, the same one in every part of a page: unlike `round`,
/// halves always go down the page.
fn snap(v: f32) -> f32 {
    (v + 0.5).floor()
}

/// The filters of a style for the painter.
fn filters(list: &[FilterFunction], st: &ComputedStyle) -> Vec<Filter> {
    let back = Turn::around(st).back();
    let one = |f: &FilterFunction| {
        Some(match *f {
            FilterFunction::Blur(v) => Filter::Blur(v),
            FilterFunction::DropShadow {
                x,
                y,
                blur,
                color: c,
            } => Filter::DropShadow {
                offset: back.apply(Point::new(x, y)),
                sigma: blur,
                color: color(c, st),
            },
            FilterFunction::Brightness(v) => Filter::Brightness(v),
            FilterFunction::Contrast(v) => Filter::Contrast(v),
            FilterFunction::Grayscale(v) => Filter::Grayscale(v),
            FilterFunction::HueRotate(v) => Filter::HueRotate(v),
            FilterFunction::Invert(v) => Filter::Invert(v),
            FilterFunction::Opacity(v) => Filter::Opacity(v),
            FilterFunction::Saturate(v) => Filter::Saturate(v),
            FilterFunction::Sepia(v) => Filter::Sepia(v),
            FilterFunction::Url => return None,
        })
    };
    list.iter().filter_map(one).collect()
}

pub fn blend_mode(m: lean_style::BlendMode) -> BlendMode {
    use lean_style::BlendMode as S;
    match m {
        S::Normal => BlendMode::Normal,
        S::Multiply => BlendMode::Multiply,
        S::Screen => BlendMode::Screen,
        S::Overlay => BlendMode::Overlay,
        S::Darken => BlendMode::Darken,
        S::Lighten => BlendMode::Lighten,
        S::ColorDodge => BlendMode::ColorDodge,
        S::ColorBurn => BlendMode::ColorBurn,
        S::HardLight => BlendMode::HardLight,
        S::SoftLight => BlendMode::SoftLight,
        S::Difference => BlendMode::Difference,
        S::Exclusion => BlendMode::Exclusion,
        S::Hue => BlendMode::Hue,
        S::Saturation => BlendMode::Saturation,
        S::Color => BlendMode::Color,
        S::Luminosity => BlendMode::Luminosity,
        S::PlusDarker => BlendMode::PlusDarker,
        S::PlusLighter => BlendMode::PlusLighter,
    }
}

/// The part that matters when looking for a point.
fn around(p: Point) -> Rect {
    Rect::new(p.x - 0.5, p.y - 0.5, 1.0, 1.0)
}

impl<'a> Painter<'a> {
    /// Paints the page.
    pub fn draw(&mut self) {
        self.draw_over(None);
    }

    fn draw_over(&mut self, embedder_dark: Option<bool>) {
        if self.probe.is_none() && self.captures.is_none() && self.r.transition.is_some() {
            if self.pins != Pins::Over {
                self.paint_transition();
            }
            return;
        }
        if self.backgrounds && self.probe.is_none() && self.pins != Pins::Over {
            self.canvas(self.visible, embedder_dark);
        }
        self.atomic(0, -self.origin.x, -self.origin.y);
    }

    pub fn st(&self, id: u32) -> &'a ComputedStyle {
        &self.r.styles[self.t.b(id).style as usize]
    }

    pub fn font(&mut self, style: u32) -> FontInfo {
        self.texts.info(style, &self.r.styles, self.fonts)
    }

    pub fn shape(&mut self, style: u32, rtl: bool, text: &str) -> crate::text::Shaped {
        let info = self.texts.index(style, &self.r.styles, self.fonts);
        self.texts.shape(info, rtl, text, self.fonts)
    }

    /// Used border and padding widths.
    pub fn edges(&self, id: u32) -> Edges {
        self.style_edges(id, self.st(id), None)
    }

    pub(super) fn style_edges(&self, id: u32, st: &ComputedStyle, width: Option<f32>) -> Edges {
        let b = self.t.b(id);
        if matches!(
            b.kind,
            Kind::Row | Kind::RowGroup | Kind::Column | Kind::ColumnGroup
        ) {
            return Edges::default();
        }
        let v = &st.visual;
        let mut e = Edges {
            border: [
                v.border_top_width,
                v.border_right_width,
                v.border_bottom_width,
                v.border_left_width,
            ],
            ..Edges::default()
        };
        let p = st.padding();
        let all = [p.top, p.right, p.bottom, p.left];
        let basis = if all.iter().any(|v| v.has_percent()) {
            width.unwrap_or_else(|| self.containing_width(id))
        } else {
            0.0
        };
        e.padding = all.map(|l: &LengthPercentage| finite(l.resolve(basis)).max(0.0));
        if b.has(COLLAPSED) {
            if b.kind == Kind::Table {
                return Edges::default();
            }
            if let Some(c) = self.t.collapsed_border(id) {
                e.border = c.width;
            }
        }
        e
    }

    fn containing_width(&self, id: u32) -> f32 {
        // Paddings in percent there go by the next box around, and so on.
        let mut around = Vec::new();
        let mut at = self.t.frame_of(id);
        while at != NONE && around.len() < 32 {
            around.push(at);
            let p = self.st(at).padding();
            if !(p.left.has_percent() || p.right.has_percent()) {
                break;
            }
            at = self.t.frame_of(at);
        }
        let mut width = self.r.viewport.width;
        for f in around.into_iter().rev() {
            let st = self.st(f);
            let (v, p) = (&st.visual, st.padding());
            let px = |l: &LengthPercentage| finite(l.resolve(width)).max(0.0);
            let bars = crate::finish::gutter(self.t, f, st);
            let edges = v.border_left_width + v.border_right_width + bars[1] + bars[3];
            width = (self.t.b(f).w - edges - px(p.left) - px(p.right)).max(0.0);
        }
        width
    }

    fn rect(&self, id: u32, x: f32, y: f32) -> Rect {
        let b = self.t.b(id);
        Rect::new(x, y, b.w, b.h)
    }

    /// The children of a box at height `y` that may be visible.
    fn kids(&self, id: u32, y: f32) -> Between<'a> {
        let v = self.visible;
        if self.t.ordered {
            if let Some(mut all) = crate::finish::in_order(self.t, &self.r.styles, id) {
                all.reverse();
                return Between::sorted(self.t, all);
            }
        }
        self.t.children_between(id, v.y - y, v.bottom() - y)
    }

    /// Nothing of the box or its content (layers aside) can be seen.
    fn hidden(&self, id: u32, r: Rect) -> bool {
        let v = self.visible;
        !self.t.b(id).has(OVERFLOWS | FLOATS_IN)
            && (r.x > v.right() || r.y > v.bottom() || r.right() < v.x || r.bottom() < v.y)
    }

    /// Clips to the padding box.
    fn clip(&mut self, id: u32, r: Rect) {
        let st = self.st(id);
        let by = self.edges(id).border;
        let area = Rect::new(
            r.x + by[3],
            r.y + by[0],
            (r.width - by[1] - by[3]).max(0.0),
            (r.height - by[0] - by[2]).max(0.0),
        );
        let (mut shape, mut corners) = ((area, by), radii(st, r));
        if let Some(m) = looks::shown(st) {
            shape = self.wider_clip(id, r, m);
            if m.is_open() {
                corners = CornerRadii::ZERO;
            }
        }
        let (area, by) = shape;
        let round = inner_radii(corners, by);
        if let Some(p) = &mut self.probe {
            return p.enter_round(area, &round);
        }
        if let Some(a) = &mut self.apart {
            let all = [round.top_left, round.top_right, round.bottom_right, round.bottom_left];
            a.enter(area, Some(all.iter().fold(0.0, |m: f32, c| m.max(c.0).max(c.1))));
        }
        self.list.push_clip_rounded_rect(area, round);
    }

    /// Cuts off what is outside of an area.
    pub(crate) fn clip_to(&mut self, area: Rect) {
        if let Some(p) = &mut self.probe {
            return p.enter(area);
        }
        if let Some(a) = &mut self.apart {
            a.enter(area, Some(0.0));
        }
        self.list.push_clip_rect(area);
    }

    /// The area that such a box shows, and how far that is inside of its
    /// border box `r` on each side.
    #[cold]
    fn wider_clip(&self, id: u32, r: Rect, m: looks::Shown) -> (Rect, [f32; 4]) {
        let (area, _) = clip_area(r, CornerRadii::ZERO, &self.edges(id), m.from);
        let area = wider(area, m.more);
        let by = [
            area.y - r.y,
            r.right() - area.right(),
            r.bottom() - area.bottom(),
            area.x - r.x,
        ];
        (area, by)
    }

    /// Whether what a clipping box with border box `r` shows of its content
    /// may be in view.
    fn shows_inside(&self, id: u32, r: Rect) -> bool {
        let more = looks::shown(self.st(id)).map_or([0.0; 2], |m| m.more);
        intersect(wider(r, more), self.visible).is_some()
    }

    /// Clips to the `clip-path`, if there is one.
    fn clip_path(&mut self, id: u32, r: Rect) -> bool {
        let st = self.st(id);
        let Some(shape) = st.rare.clip_path.as_deref() else {
            return false;
        };
        let turn = Turn::around(st);
        if turn == Turn::None {
            return self.enter_shape(id, shape, r);
        }
        if let Some(p) = &mut self.probe {
            let point = p.point;
            p.point = turn.about(r).apply(point);
            let shaped = self.enter_shape(id, shape, turn.page_rect(r));
            if let Some(p) = &mut self.probe {
                p.point = point;
            }
            return shaped;
        }
        self.list.push_transform(turn.back_about(r));
        let shaped = self.enter_shape(id, shape, turn.page_rect(r));
        if shaped {
            self.list.push_transform(turn.about(r));
        } else {
            self.list.pop_transform();
        }
        shaped
    }

    /// Ends what [`clip_path`](Self::clip_path) began.
    fn leave_shape(&mut self, id: u32) {
        let turned = self.probe.is_none() && Turn::around(self.st(id)) != Turn::None;
        if turned {
            self.list.pop_transform();
        }
        self.unclip();
        if turned {
            self.list.pop_transform();
        }
    }

    fn enter_shape(&mut self, id: u32, shape: &ClipPath, r: Rect) -> bool {
        let (area, round) = match shape {
            ClipPath::Fragment(_) => {
                let Some(path) = self.r.fragments.get(&id).and_then(|f| f.clip.as_deref()) else {
                    return false;
                };
                let mut path = path.clone();
                let origin = Affine::translate(r.x, r.y);
                for part in &mut path.parts {
                    part.transform = origin.concat(&part.transform);
                }
                return self.enter_path(path);
            }
            ClipPath::Polygon(points, even_odd) => {
                let place = |(x, y): &(LengthPercentage, LengthPercentage)| {
                    Point::new(
                        r.x + finite(x.resolve(r.width)),
                        r.y + finite(y.resolve(r.height)),
                    )
                };
                let points: Vec<Point> = points.iter().map(place).collect();
                return self.enter_path(lean_paint::ClipPath::polygon(&points, *even_odd));
            }
            ClipPath::Path(data, even_odd) => {
                let origin = Point::new(r.x, r.y);
                let path = lean_paint::ClipPath::svg_path(data, origin, *even_odd);
                return path.is_some_and(|p| self.enter_path(p));
            }
            _ => match rounded(shape, r) {
                Some(v) => v,
                None => return false,
            },
        };
        match &mut self.probe {
            Some(p) => p.enter_round(area, &round),
            None => {
                self.list.push_clip_rounded_rect(area, round);
            }
        }
        true
    }

    fn enter_path(&mut self, path: lean_paint::ClipPath) -> bool {
        match &mut self.probe {
            Some(p) => p.enter_path(&path),
            None => self.list.push_clip_path(path),
        }
        true
    }

    /// Clips to a plain area.
    fn enter_area(&mut self, area: Rect) {
        match &mut self.probe {
            Some(p) => p.enter(area),
            None => self.list.push_clip_rect(area),
        }
        if let Some(a) = &mut self.apart {
            a.enter(area, Some(0.0));
        }
    }

    /// Where a float at a place shows if the content of the `line-clamp` around
    /// it ends before it: above that, however far to the sides.
    fn clamp_area(&self, id: u32, x: f32, y: f32) -> Option<Rect> {
        if !self.t.clamps_floats || !self.t.b(id).has(FLOAT) {
            return None;
        }
        let mut at = self.t.b(id).parent;
        while at != NONE && !crate::clamp::holds_floats(self.st(at)) {
            if self.t.b(at).has(FLOAT | ABS | CLIP | ATOMIC) {
                return None;
            }
            at = self.t.b(at).parent;
        }
        if at == NONE {
            return None;
        }
        const FAR: f32 = 65536.0;
        let e = self.edges(at);
        let top = y - self.t.offset_to(id, at).1;
        let end = top + self.t.b(at).h - e.bottom();
        (y + self.t.b(id).h > end || self.t.b(id).has(OVERFLOWS))
            .then(|| Rect::new(x - FAR / 2.0, end - FAR, FAR, FAR))
    }

    pub(crate) fn unclip(&mut self) {
        match &mut self.probe {
            Some(p) => p.leave(),
            None => self.list.pop_clip(),
        }
        if let Some(a) = &mut self.apart {
            a.leave();
        }
    }

    /// The scroll offset of a box. That of a form control is only for its text,
    /// see `content`.
    fn scrolled(&self, id: u32) -> Point {
        if self.r.scrolled.is_empty() || self.t.b(id).kind == Kind::Control {
            return Point::new(0.0, 0.0);
        }
        self.r.scroll_of(id)
    }

    // ----- layers -----

    /// The layers that belong to a stacking context.
    pub(crate) fn layers(&self, owner: u32) -> &'a [Layer] {
        let all = &self.t.layers;
        let start = all.partition_point(|l| l.owner < owner);
        let end = all.partition_point(|l| l.owner <= owner);
        &all[start..end]
    }

    /// Paints a positioned box or stacking context; `x`, `y` is the corner of
    /// its owner.
    fn layer(&mut self, l: &Layer, x: f32, y: f32) {
        // What is inside of a fixed box goes with it.
        let (pins, marks) = (self.pins, self.marks_pins);
        self.layer_at(l, x, y);
        if marks && !self.marks_pins {
            self.list.push_clip_rect(Rect::new(l.id as f32, MARK, 0.0, ENDS));
            self.list.pop_clip();
        }
        (self.pins, self.marks_pins) = (pins, marks);
    }

    // The sign of inverse(m)[2,2] is that of its cofactor times det(m).
    // Expand along row 2, keeping the perspective row in the minors.
    fn faces_away(&self, mut id: u32) -> bool {
        // Pre-multiply a translation in column-major order.
        fn shift(m: &mut [f64; 16], x: f64, y: f64, z: f64) {
            for c in m.chunks_exact_mut(4) {
                c[0] += x * c[3];
                c[1] += y * c[3];
                c[2] += z * c[3];
            }
        }
        let mut m = [0.0_f64; 16];
        for i in [0, 5, 10, 15] {
            m[i] = 1.0;
        }
        loop {
            let b = self.t.b(id);
            let st = self.st(id);
            if b.kind == Kind::Inline || Turn::around(st) != Turn::None || is_inner(st) {
                return false;
            }
            if st.is_transformed() {
                if matches!(
                    st.extra().transform_box,
                    lean_style::TransformBox::ContentBox | lean_style::TransformBox::FillBox
                ) {
                    return false;
                }
                let o = &st.rare.transform_origin;
                let (x, y, z) = (
                    f64::from(o.x.resolve(b.w)),
                    f64::from(o.y.resolve(b.h)),
                    f64::from(o.z),
                );
                shift(&mut m, -x, -y, -z);
                let t = st.matrix(b.w, b.h);
                m = std::array::from_fn(|i| {
                    (0..4)
                        .map(|k| f64::from(t[4 * k + i % 4]) * m[i / 4 * 4 + k])
                        .sum()
                });
                shift(&mut m, x, y, z);
            }
            if b.parent == NONE {
                break;
            }
            let parent = self.st(b.parent);
            let shared = preserves_depth(parent);
            let perspective = parent.extra().perspective;
            if !shared && perspective.is_none() {
                break;
            }
            // Only use offsets relative to a known parent reference box.
            let p = self.t.b(b.parent);
            if p.kind == Kind::Inline
                || Turn::around(parent) != Turn::None
                || is_inner(parent)
                || matches!(st.layout.position, Position::Sticky | Position::Fixed)
            {
                return false;
            }
            let scroll = self.scrolled(b.parent);
            if b.has(ABS) && (scroll.x != 0.0 || scroll.y != 0.0) {
                return false;
            }
            shift(
                &mut m,
                f64::from(b.x - scroll.x),
                f64::from(b.y - scroll.y),
                0.0,
            );
            if let Some(distance) = perspective {
                // T(origin) P T(-origin), before the parent's own transform.
                let o = &parent.extra().perspective_origin;
                let (x, y) = (f64::from(o.x.resolve(p.w)), f64::from(o.y.resolve(p.h)));
                for c in m.chunks_exact_mut(4) {
                    let by = c[2] / f64::from(distance.max(1.0));
                    c[0] -= x * by;
                    c[1] -= y * by;
                    c[3] -= by;
                }
            }
            if !shared {
                break;
            }
            id = b.parent;
        }
        let (det, z) = crate::projection::determinant(&m);
        z.is_finite() && det.is_finite() && z * det < 0.0
    }

    fn layer_at(&mut self, l: &Layer, x: f32, y: f32) {
        let id = l.id;
        if self.leaves_out(id) || self.is_unseen(l) {
            return;
        }
        // Scrolling between the stacking context and the box.
        let moved = match self.r.scrolled.is_empty() {
            true => Point::new(0.0, 0.0),
            false => self.moved(l),
        };
        let (x, y) = (x - moved.x, y - moved.y);
        // There may be very many layers, and looking at a style takes longer
        // than the rest.
        let sticky = self.t.sticky && self.st(id).layout.position == Position::Sticky;
        let seen =
            |p: &Self, y: f32| y + l.top <= p.visible.bottom() && y + l.bottom >= p.visible.y;
        // Something in it may be recorded apart wherever it is.
        let held = self.holds(id);
        if !sticky && !held && !seen(self, y) {
            return;
        }
        let st = self.st(id);
        let b = *self.t.b(id);
        if st.extra().backface_visibility == lean_style::BackfaceVisibility::Hidden
            && self.faces_away(id)
        {
            return;
        }
        let around = self.apart.as_ref().map(|a| a.around);
        let (x, y) = if self.pinned(id) {
            if !self.paints_pin(id) {
                return;
            }
            self.pins = Pins::All;
            if std::mem::take(&mut self.marks_pins) {
                self.list.push_clip_rect(Rect::new(id as f32, MARK, 0.0, BEGINS));
                self.list.pop_clip();
            }
            if let Some(a) = &mut self.apart {
                a.fix();
            }
            if let Some(ride) = &mut self.ride {
                *ride = Some(Stays::MovesInside);
            }
            self.pinned_at(id, l.owner, x, y)
        } else {
            // Outside a viewport pin, only its enclosing contexts matter.
            if self.pins == Pins::Over
                && (self.layers(id).is_empty()
                    || st.holds_fixed() && b.kind != Kind::Inline && !is_inner(st))
            {
                return;
            }
            let (dx, dy) = self.t.offset_to(id, l.owner);
            (x + dx, y + dy)
        };
        let fixed = (x, y);
        let (x, y) = if sticky {
            let d = self.stick(id, x, y).map_or(Point::new(0.0, 0.0), |s| {
                if let (Some(ride), true) = (&mut self.ride, s.to_viewport) {
                    if s.axes.iter().any(|a| a.range() != (0.0, 0.0)) {
                        *ride = Some(Stays::MovesInside);
                    }
                }
                s.offset()
            });
            let (_, up) = self.t.offset_to(id, l.owner);
            if !held && !seen(self, y + d.y - up) {
                self.back_to(around);
                return;
            }
            (x + d.x, y + d.y)
        } else {
            (x, y)
        };
        let r = self.rect(id, x, y);
        let context = stacks(st, is_item(self.t, id));
        let blurred = match st.rare.filter.is_empty() {
            true => 0.0,
            false => crate::finish::reach(&st.rare.filter),
        };
        if !held
            && self.hidden(id, r.inflate(blurred))
            && !st.is_transformed()
            && (b.first == NONE
                || b.has(CLIP)
                    && looks::shown(st).is_none()
                    && !self.layers(id).iter().any(|l| self.pinned(l.id))
                || !context
                || self.layers(id).is_empty())
        {
            self.back_to(around);
            return;
        }
        let capture = self.begin_capture(id, r);
        let clips = self.ancestor_clips(l, fixed.0, fixed.1);
        for (id, r) in clips.iter().rev() {
            self.clip(*id, *r);
        }
        let mut cut = false;
        if let (Some(c), true) = (&st.extra().clip, b.has(ABS)) {
            let v = |l: &lean_style::LengthOrAuto, auto: f32| l.resolve(0.0).unwrap_or(auto);
            let (left, top) = (v(&c.left, 0.0), v(&c.top, 0.0));
            let turn = Turn::around(st);
            let on_page = turn.page_rect(r);
            let (right, bottom) = (v(&c.right, on_page.width), v(&c.bottom, on_page.height));
            let (w, h) = ((right - left).max(0.0), (bottom - top).max(0.0));
            let area = Rect::new(on_page.x + left, on_page.y + top, w, h);
            let area = match turn {
                Turn::None => area,
                _ => turn.back_about(r).map_rect(&area),
            };
            self.enter_area(area);
            cut = true;
        } else if let Some(area) = self.clamp_area(id, fixed.0, fixed.1) {
            self.enter_area(area);
            cut = true;
        }
        let opacity = st.rare.opacity;
        if st.is_spatial() && self.projected(id, r) {
            // The projected face handled painting or hit testing.
        } else if self.probe.is_some() {
            self.look_into(id, x, y, r);
        } else if held && self.parts(id, cut) {
            self.record_apart(id, (x, y), fixed);
        } else if opacity > 0.0 {
            let turn = st.is_transformed().then(|| transform(st, r));
            self.mark_layer(id, true);
            let mut groups = 0;
            let mode = blend_mode(st.rare.mix_blend_mode);
            if mode != BlendMode::Normal || self.t.blends && context && self.blends_inside(id) {
                self.list.push_blend(mode);
                groups += 1;
            }
            if opacity < 1.0 {
                self.list.push_opacity(opacity);
                groups += 1;
            }
            let visible = self.visible;
            if let Some(t) = turn {
                self.list.push_transform(t);
                // Everything inside is recorded; the painter culls again.
                self.visible = Rect::new(-1e7, -1e7, 2e7, 2e7);
                self.turned += 1;
            }
            if mode != BlendMode::Normal || opacity < 1.0 || turn.is_some() {
                if let Some(a) = &mut self.apart {
                    a.block(Stays::Effect);
                }
            }
            self.effects(id, x, y, r, groups);
            self.visible = visible;
            if turn.is_some() {
                self.turned -= 1;
                self.list.pop_transform();
            }
            for _ in 0..groups {
                self.list.pop_layer();
            }
            self.mark_layer(id, false);
        }
        if cut {
            self.unclip();
        }
        for _ in clips {
            self.unclip();
        }
        if let Some(at) = capture {
            if let Some(part) = self.captures.as_mut().and_then(|v| v.get_mut(at)) {
                std::mem::swap(&mut self.list, &mut part.list);
            }
        }
        self.back_to(around);
    }

    /// Something ends that is around what is painted.
    #[inline]
    fn back_to(&mut self, around: Option<Around>) {
        if let (Some(a), Some(around)) = (&mut self.apart, around) {
            a.around = around;
        }
    }

    /// Whether something mixes with what is below it in a stacking context.
    pub fn blends_inside(&self, id: u32) -> bool {
        let layers = self.layers(id).iter();
        let mut modes = layers.map(|l| self.st(l.id).rare.mix_blend_mode);
        modes.any(|m| m != lean_style::BlendMode::Normal)
    }

    /// Paints what is inside of the transform and the opacity of a layer.
    pub fn effects(&mut self, id: u32, x: f32, y: f32, r: Rect, groups: u8) {
        let st = self.st(id);
        let b = *self.t.b(id);
        if let Some(a) = &mut self.apart {
            if !(st.rare.filter.is_empty() && st.rare.mask_image.is_empty()) {
                a.block(Stays::Effect);
            }
        }
        // The transform goes around the mask, and that around the filter.
        let mut inner = 0;
        let around = Turn::around(st);
        let mut masked = false;
        if b.kind != Kind::Inline && !st.rare.mask_image.is_empty() {
            let e = self.edges(id);
            if around != Turn::None {
                self.list.push_transform(around.back_about(r));
            }
            masked = self.push_mask(id, st, around.page_rect(r), &around.page_edges(&e));
            if around != Turn::None {
                self.list.push_transform(around.about(r));
            }
        }
        let turned =
            around != Turn::None && b.kind != Kind::Inline && !st.rare.mask_image.is_empty();
        if self.pins != Pins::Over && !st.rare.backdrop_filter.is_empty() {
            let filters = filters(&st.rare.backdrop_filter, st);
            self.list
                .group_backdrop(r, radii(st, r), 1.0, &filters, groups + u8::from(masked));
        }
        if !st.rare.filter.is_empty() {
            let filters = filters(&st.rare.filter, st);
            if !filters.is_empty() {
                self.list.push_filter(&filters);
                inner += 1;
                let blurred = crate::finish::reach(&st.rare.filter);
                self.visible = self.visible.inflate(blurred);
            }
        }
        self.atomic(id, x, y);
        for _ in 0..inner {
            self.list.pop_layer();
        }
        if turned {
            self.list.pop_transform();
        }
        if masked {
            self.list.pop_layer();
        }
        if turned {
            self.list.pop_transform();
        }
    }

    /// Looks for the point in a layer.
    fn look_into(&mut self, id: u32, x: f32, y: f32, r: Rect) {
        let st = self.st(id);
        let Some(point) = self.probe.as_ref().map(|p| p.point) else {
            return;
        };
        if !st.is_transformed() {
            return self.atomic(id, x, y);
        }
        let Some(inner) = crate::hit::undo(&transform(st, r), point) else {
            return;
        };
        let visible = std::mem::replace(&mut self.visible, around(inner));
        self.turned += 1;
        if let Some(p) = &mut self.probe {
            p.point = inner;
        }
        self.atomic(id, x, y);
        if let Some(p) = &mut self.probe {
            p.point = point;
        }
        self.turned -= 1;
        self.visible = visible;
    }

    /// Whether `position-visibility` hides a layer, or something between it and
    /// its stacking context.
    pub(crate) fn is_unseen(&self, l: &Layer) -> bool {
        let unseen = &self.t.ties.unseen;
        let mut at = l.id;
        while !unseen.is_empty() && at != NONE && at != l.owner {
            if unseen.binary_search(&at).is_ok() {
                return true;
            }
            at = self.t.b(at).parent;
        }
        false
    }

    /// Sum of the scroll offsets of the boxes between a layer and its
    /// stacking context that it scrolls with.
    fn moved(&self, l: &Layer) -> Point {
        let mut out = Point::new(0.0, 0.0);
        let mut at = l.id;
        loop {
            at = self.holder(at, l.owner);
            if at == NONE {
                return out;
            }
            if self.t.b(at).has(CLIP) {
                let s = self.scrolled(at);
                (out.x, out.y) = (out.x + s.x, out.y + s.y);
            }
        }
    }

    /// The box whose clipping and scrolling applies to `id` next; `NONE` if
    /// there is none before `owner`.
    fn holder(&self, id: u32, owner: u32) -> u32 {
        let position = self.st(id).layout.position;
        let mut p = self.t.b(id).parent;
        while p != NONE && p != owner {
            let st = self.st(p);
            let turns = st.holds_fixed() && !is_inner(st);
            let holds = match position {
                Position::Absolute => st.layout.position != Position::Static || turns,
                Position::Fixed => turns,
                _ => true,
            };
            if holds {
                return p;
            }
            p = self.t.b(p).parent;
        }
        NONE
    }

    /// What moves a sticky box at (`x`, `y`); `None` if nothing does.
    fn stick(&self, id: u32, x: f32, y: f32) -> Option<Stick> {
        let by = self.carried(id);
        self.stick_in(id, x, y, by)
    }

    /// How far a sticky box is moved with others around it, inside of the box
    /// that scrolls both.
    fn carried(&self, id: u32) -> Point {
        /// More of them inside of each other do not count.
        const MOST: usize = 32;
        let t = self.t;
        let mut by = Point::new(0.0, 0.0);
        let mut around = Vec::new();
        let mut p = t.b(id).parent;
        while p != NONE && !self.is_port(p) {
            if self.st(p).layout.position == Position::Sticky && around.len() < MOST {
                around.push(p);
            }
            p = t.b(p).parent;
        }
        if p == NONE {
            return by;
        }
        for k in around.into_iter().rev() {
            let (x, y) = t.offset_to(k, p);
            let stick = self.stick_in(k, x + by.x, y + by.y, by);
            let d = stick.map_or(Point::new(0.0, 0.0), |s| s.offset());
            by = Point::new(by.x + d.x, by.y + d.y);
        }
        by
    }

    /// Whether boxes stick to the edges of this one.
    fn is_port(&self, id: u32) -> bool {
        self.t.b(id).has(CLIP) && crate::finish::scrolls(self.st(id))
    }

    /// How far sticking moves a box: its own, and that of everything around
    /// it, on the screen.
    pub fn stuck(&mut self, id: u32) -> Point {
        let t = self.t;
        let mut turns = Vec::new();
        let (mut sticky, mut at, mut pinned) = (Vec::new(), id, NONE);
        while at != NONE {
            let st = self.st(at);
            if t.b(at).kind != Kind::Inline && st.is_transformed() {
                turns.push(at);
            }
            if st.layout.position == Position::Sticky {
                sticky.push((at, turns.len()));
            }
            if self.pinned(at) {
                pinned = at;
                break;
            }
            at = t.b(at).parent;
        }
        // Outer ones first, as they carry the others.
        let zero = Point::new(0.0, 0.0);
        let mut moves: Vec<(u32, Point)> = Vec::new();
        let mut carried = zero;
        for (id, inside) in sticky.into_iter().rev() {
            self.turned = u32::from(turns.len() > inside);
            let (mut x, mut y) = t.offset_to(id, NONE);
            if pinned != NONE {
                (x, y) = (x + self.port.x, y + self.port.y);
            }
            let stick = self.stick(id, x + carried.x, y + carried.y);
            let d = stick.map_or(zero, |s| s.offset());
            carried = Point::new(carried.x + d.x, carried.y + d.y);
            moves.push((id, d));
        }
        self.turned = 0;
        // Transforms turn what happens inside of them.
        let mut out = zero;
        let mut at = id;
        let none = moves.iter().all(|m| m.1 == zero);
        turns.reverse();
        while at != NONE && !none {
            if turns.pop_if(|t| *t == at).is_some() {
                let b = t.b(at);
                let m = transform(self.st(at), Rect::new(0.0, 0.0, b.w, b.h));
                out = Affine::new(m.a, m.b, m.c, m.d, 0.0, 0.0).apply(out);
            }
            if let Some((_, d)) = moves.pop_if(|m| m.0 == at) {
                out = Point::new(out.x + d.x, out.y + d.y);
            }
            // Those further out turn it, too.
            at = match moves.is_empty() && turns.is_empty() {
                true => NONE,
                false => t.b(at).parent,
            };
        }
        match out.x.is_finite() && out.y.is_finite() {
            true => out,
            false => zero,
        }
    }

    /// See [`stick`](Self::stick); `by` is part of the position already.
    fn stick_in(&self, id: u32, x: f32, y: f32, by: Point) -> Option<Stick> {
        let t = self.t;
        let b = *t.b(id);
        // The nearest box that scrolls.
        let mut port = self.port;
        let mut p = t.frame_of(id);
        while p != NONE && !self.is_port(p) {
            if is_inner(self.st(p)) {
                return None;
            }
            p = t.frame_of(p);
        }
        if p != NONE {
            let (dx, dy) = t.offset_to(id, p);
            let s = self.scrolled(p);
            // Its padding stays free, as in other browsers.
            let r = self.r.port(p);
            let edge = self.edges(p).padding;
            port = Rect::new(
                x - by.x - dx + s.x + r.x + edge[3],
                y - by.y - dy + s.y + r.y + edge[0],
                (r.width - edge[1] - edge[3]).max(0.0),
                (r.height - edge[0] - edge[2]).max(0.0),
            );
        } else if self.turned > 0 {
            return None;
        }
        // It stays inside its containing block.
        let mut c = t.frame_of(id);
        while c != NONE && matches!(t.b(c).kind, Kind::Row | Kind::RowGroup) {
            c = t.frame_of(c);
        }
        if c == NONE {
            return None;
        }
        let (dx, dy) = t.offset_to(id, c);
        let (k, e) = (t.b(c), self.edges(c));
        let bars = crate::finish::gutter(t, c, self.st(c));
        let all = |i: usize| e.border[i] + e.padding[i] + bars[i];
        let st = self.st(id);
        let margin = st.margin();
        let m = |v: &LengthOrAuto| v.resolve(k.w).unwrap_or(0.0);
        let inset = st.inset();
        let axis = |at, size, room: f32, hold, i: [&LengthOrAuto; 2]| StickAxis {
            at,
            size,
            start: i[0].resolve(room),
            end: i[1].resolve(room),
            hold,
        };
        let (cx, cy) = (x - dx, y - dy);
        let (mut w, mut h) = (k.w - all(1), k.h - all(2));
        let (mut left, mut up) = (all(3), all(0));
        // Captions belong to the wrapper, outside the table grid that
        // constrains sticky cells, rows and row groups.
        if k.kind == Kind::Table && matches!(b.kind, Kind::Cell | Kind::Row | Kind::RowGroup) {
            if let Some(area) = t.tables.get(k.aux as usize) {
                up += area.y;
                h = area.y + area.h - all(2);
            }
        }
        if c == p {
            // Of the box that scrolls it, all there is to scroll to counts.
            if let Some(s) = self.r.scroller(p) {
                let r = self.r.port(p);
                w = w.max(r.x + s.w - e.padding[1]);
                h = h.max(r.y + s.h - e.padding[2]);
                (left, up) = (left + s.x, up + s.y);
            }
        }
        Some(Stick {
            axes: [
                axis(
                    x,
                    b.w,
                    port.right() - port.x,
                    (cx + left + m(margin.left), cx + w - m(margin.right)),
                    [inset.left, inset.right],
                ),
                axis(
                    y,
                    b.h,
                    port.bottom() - port.y,
                    (cy + up + m(margin.top), cy + h - m(margin.bottom)),
                    [inset.top, inset.bottom],
                ),
            ],
            port,
            to_viewport: p == NONE,
        })
    }

    /// Where the boxes that stick to the viewport are, with what they reach
    /// up and down, and the box.
    pub fn sticky_boxes(&self) -> Vec<(u32, StickyBox)> {
        // Outer ones come first.
        let sticky = |l: &&Layer| self.st(l.id).layout.position == Position::Sticky;
        let mut all: Vec<&Layer> = self.t.layers.iter().filter(sticky).collect();
        all.sort_unstable_by_key(|l| l.id);
        // How far those before have moved, for the ones inside of them.
        let mut moved: Vec<(u32, Point)> = Vec::new();
        let mut out = Vec::new();
        'boxes: for l in all {
            let id = l.id;
            let inset = self.st(id).inset();
            let all = [inset.left, inset.top, inset.right, inset.bottom];
            if all.iter().all(|v| **v == LengthOrAuto::Auto) {
                continue;
            }
            // Percentages are of a viewport that may change without layout.
            let laid_out = self.r.viewport;
            let same = [
                (self.port.width == laid_out.width, [inset.left, inset.right]),
                (
                    self.port.height == laid_out.height,
                    [inset.top, inset.bottom],
                ),
            ];
            let fixed = |v: &&LengthOrAuto| v.resolve(0.0) == v.resolve(1024.0);
            let steady = same.iter().all(|(s, i)| *s || i.iter().all(fixed));
            let mut by = None;
            let mut p = self.t.b(id).parent;
            while p != NONE {
                let (b, st) = (self.t.b(p), self.st(p));
                let scrolls = b.has(CLIP) && crate::finish::scrolls(st);
                let apart = st.is_transformed() || self.pinned(p);
                if scrolls || b.has(LAYER) && apart {
                    continue 'boxes;
                }
                if by.is_none() {
                    let i = moved.binary_search_by_key(&p, |m| m.0).ok();
                    by = i.map(|i| moved[i].1);
                }
                p = b.parent;
            }
            let alone = by.is_none() && steady;
            let by = by.unwrap_or(Point::new(0.0, 0.0));
            let (x, y) = self.t.offset_to(id, NONE);
            let (x, y) = (x + by.x, y + by.y);
            let stick = self.stick(id, x, y);
            let d = stick.as_ref().map_or(Point::new(0.0, 0.0), Stick::offset);
            moved.push((id, Point::new(by.x + d.x, by.y + d.y)));
            let axes = stick.filter(|_| alone).map(|s| s.axes);
            let b = self.t.b(id);
            let (top, bottom) = self.reach_of(l, 0);
            let (x, y) = (x + d.x, y + d.y);
            let sticky = StickyBox {
                part: crate::apart::part_of(self.t, id),
                rect: Rect::new(x, y, b.w, b.h),
                top: y + top,
                bottom: y + bottom,
                axes,
            };
            out.push((id, sticky));
        }
        out
    }

    /// How far up and down a sticky box is painted, relative to its corner.
    /// Boxes in it that stick to the viewport themselves do not count.
    fn reach_of(&self, l: &Layer, depth: u32) -> (f32, f32) {
        if l.top.is_finite() && l.bottom.is_finite() {
            let (_, up) = self.t.offset_to(l.id, l.owner);
            return (l.top - up, l.bottom - up);
        }
        let b = self.t.b(l.id);
        if b.has(OVERFLOWS) {
            return (f32::NEG_INFINITY, f32::INFINITY);
        }
        let slack = LINE_SLACK + self.t.spread;
        let mut out = (-slack, b.h + slack);
        for k in self.layers(l.id) {
            if depth < 8 && !self.pinned(k.id) {
                let (_, y) = self.t.offset_to(k.id, l.id);
                let (top, bottom) = self.reach_of(k, depth + 1);
                out = (out.0.min(y + top), out.1.max(y + bottom));
            }
        }
        out
    }

    /// Fixed to the viewport, not to a transformed ancestor.
    pub(crate) fn pinned(&self, id: u32) -> bool {
        if self.st(id).layout.position != Position::Fixed {
            return false;
        }
        let mut p = self.t.b(id).parent;
        while p != NONE {
            let st = self.st(p);
            if st.holds_fixed() && self.t.b(p).kind != Kind::Inline && !is_inner(st) {
                return false;
            }
            p = self.t.b(p).parent;
        }
        true
    }

    /// Where a box that is fixed to the viewport is, for an owner at `x`, `y`.
    fn pinned_at(&self, id: u32, owner: u32, x: f32, y: f32) -> (f32, f32) {
        let (mut turn, mut at) = (Affine::IDENTITY, id);
        let mut turned = false;
        while at != NONE && self.t.turns {
            let st = self.st(at);
            if at != id && is_inner(st) {
                let m = page_transform(st, Rect::new(0.0, 0.0, 0.0, 0.0));
                turn = m.concat(&turn);
                turned = true;
            }
            at = self.t.frame_of(at);
        }
        if !turned {
            let (x, y) = self.t.offset_to(id, NONE);
            return (x + self.port.x, y + self.port.y);
        }
        // It was laid out for a window at the top of the page.
        let by = Point::new(self.port.x + self.origin.x, self.port.y + self.origin.y);
        let by = Affine::new(turn.a, turn.c, turn.b, turn.d, 0.0, 0.0).apply(by);
        let (dx, dy) = self.t.offset_to(id, owner);
        (x + dx + by.x, y + dy + by.y)
    }

    /// Clipping boxes between a layer and its stacking context that apply to
    /// it: those along its chain of containing blocks, innermost first.
    fn ancestor_clips(&self, l: &Layer, x: f32, y: f32) -> Vec<(u32, Rect)> {
        let mut out = Vec::new();
        let mut at = l.id;
        // Corner of the frame of `at`.
        let b = self.t.b(l.id);
        let (mut fx, mut fy) = (x - b.x, y - b.y);
        let mut frame = self.t.frame_of(l.id);
        loop {
            let position = self.st(at).layout.position;
            let mut p = self.t.b(at).parent;
            loop {
                if p == NONE || p == l.owner {
                    return out;
                }
                let st = self.st(p);
                let holds = match position {
                    Position::Absolute => {
                        st.layout.position != Position::Static || st.holds_fixed() && !is_inner(st)
                    }
                    Position::Fixed => st.holds_fixed() && !is_inner(st),
                    _ => true,
                };
                if p == frame {
                    let k = self.t.b(p);
                    if holds && k.has(CLIP) {
                        let s = self.scrolled(p);
                        (fx, fy) = (fx + s.x, fy + s.y);
                        out.push((p, Rect::new(fx, fy, k.w, k.h)));
                    }
                    (fx, fy) = (fx - k.x, fy - k.y);
                    frame = self.t.frame_of(p);
                }
                if holds {
                    break;
                }
                p = self.t.b(p).parent;
            }
            at = p;
        }
    }

    // ----- passes -----

    /// Paints a box and everything in it as a unit.
    pub(crate) fn atomic(&mut self, id: u32, x: f32, y: f32) {
        deep(|| {
            let b = *self.t.b(id);
            let r = self.rect(id, x, y);
            let shaped = self.clip_path(id, r);
            if let (true, Some(a)) = (shaped, &mut self.apart) {
                a.enter(r, None);
            }
            // Keep the clips and effects of ancestors in the fixed pass.
            // Entering a pin switches to All for its entire subtree.
            let paint_box = self.pins != Pins::Over;
            if paint_box {
                self.decorate(id, r, WHOLE);
            }
            let clip = b.has(CLIP);
            let layers = self.layers(id);
            if clip && layers.is_empty() && !self.shows_inside(id, r) {
                if shaped {
                    self.leave_shape(id);
                }
                return;
            }
            if clip {
                self.clip(id, r);
            }
            let s = match clip {
                true => self.scrolled(id),
                false => Point::new(0.0, 0.0),
            };
            let (x, y) = (x - s.x, y - s.y);
            // A viewport-fixed child shares the stacking context's effects,
            // but its containing block is outside this overflow clip.
            let layer = |p: &mut Self, l: &Layer| {
                let escapes = clip && p.pinned(l.id);
                if escapes {
                    p.unclip();
                }
                p.layer(l, x, y);
                if escapes {
                    p.clip(id, r);
                }
            };
            let below = layers.partition_point(|l| l.z < 0);
            for l in &layers[..below] {
                layer(self, l);
            }
            if paint_box {
                self.inside(id, x, y);
            }
            for l in &layers[below..] {
                layer(self, l);
            }
            if clip {
                self.unclip();
            }
            if paint_box && self.st(id).rare.outline_width > 0.0 {
                self.outline(id, r);
            }
            if shaped {
                self.leave_shape(id);
            }
        });
    }

    fn inside(&mut self, id: u32, x: f32, y: f32) {
        self.backgrounds(id, x, y);
        self.floats(id, x, y);
        self.content(id, x, y);
    }

    fn flexish(&self, id: u32) -> bool {
        matches!(self.t.b(id).kind, Kind::Flex | Kind::Grid)
    }

    /// Backgrounds and borders of the blocks inside.
    fn backgrounds(&mut self, id: u32, x: f32, y: f32) {
        let b = self.t.b(id);
        if b.has(INLINE_KIDS) || self.flexish(id) || b.kind == Kind::Control {
            return;
        }
        let area = self.t.tables.get(b.aux as usize);
        if b.kind == Kind::Table && area.is_some_and(|a| a.columns) && self.probe.is_none() {
            self.columns(id, x, y);
        }
        for at in self.kids(id, y) {
            let k = *self.t.b(at);
            if k.has(FLOAT | LAYER | ABS) || matches!(k.kind, Kind::Column | Kind::ColumnGroup) {
                continue;
            }
            let (kx, ky) = (x + k.x, y + k.y);
            let r = self.rect(at, kx, ky);
            if self.hidden(at, r) {
                continue;
            }
            match k.kind {
                Kind::Row | Kind::RowGroup => self.behind_cells(at, at, r, (kx, ky)),
                _ => self.decorate(at, r, WHOLE),
            }
            if !k.has(CLIP) && k.first != NONE {
                deep(|| self.backgrounds(at, kx, ky));
            }
        }
    }

    /// The backgrounds of columns: groups first (CSS 2.2 section 17.5.1).
    fn columns(&mut self, id: u32, x: f32, y: f32) {
        let columns = |k: u32| matches!(self.t.b(k).kind, Kind::Column | Kind::ColumnGroup);
        let mut all: Vec<(u32, f32, f32)> = Vec::new();
        for k in self.t.children(id).filter(|k| columns(*k)) {
            let b = self.t.b(k);
            all.push((k, x + b.x, y + b.y));
        }
        let groups = all.len();
        for i in 0..groups {
            let (k, x, y) = all[i];
            if self.t.b(k).kind == Kind::ColumnGroup {
                let inner = self.t.children(k);
                all.extend(inner.map(|c| (c, x + self.t.b(c).x, y + self.t.b(c).y)));
            }
        }
        for (k, kx, ky) in all {
            self.behind_cells(k, id, self.rect(k, kx, ky), (x, y));
        }
    }

    /// Paints the background of a part of a table, which shows only behind
    /// the cells inside of `within`, a box at `at`.
    fn behind_cells(&mut self, id: u32, within: u32, r: Rect, at: (f32, f32)) {
        if self.probe.is_some() || self.is_blank(self.t.b(id).style) {
            return self.decorate(id, r, WHOLE);
        }
        let s = &self.st(id).text;
        let apart = s.border_spacing.x > 0.0 || s.border_spacing.y > 0.0;
        if !apart || s.border_collapse == lean_style::BorderCollapse::Collapse {
            return self.decorate(id, r, WHOLE);
        }
        let mut stack = vec![(within, at.0, at.1)];
        while let Some((k, x, y)) = stack.pop() {
            for c in self.kids(k, y) {
                let b = *self.t.b(c);
                let cell = Rect::new(x + b.x, y + b.y, b.w, b.h);
                match b.kind {
                    Kind::Row | Kind::RowGroup => stack.push((c, cell.x, cell.y)),
                    Kind::Cell if intersect(cell, r).is_some() => {
                        self.list.push_clip_rect(cell);
                        self.decorate(id, r, WHOLE);
                        self.list.pop_clip();
                    }
                    _ => {}
                }
            }
        }
    }

    fn floats(&mut self, id: u32, x: f32, y: f32) {
        if !self.t.b(id).has(FLOATS_IN) || self.flexish(id) {
            return;
        }
        for at in self.kids(id, y) {
            let k = *self.t.b(at);
            if k.has(LAYER | ABS) {
                continue;
            }
            // Positions below inline boxes are relative to the block.
            let (kx, ky) = match k.kind {
                Kind::Inline => (x, y),
                _ => (x + k.x, y + k.y),
            };
            if k.has(FLOAT) {
                if self.hidden(at, self.rect(at, kx, ky)) {
                    continue;
                }
                let area = self.clamp_area(at, kx, ky);
                if let Some(area) = area {
                    self.enter_area(area);
                }
                self.atomic(at, kx, ky);
                if area.is_some() {
                    self.unclip();
                }
            } else if k.has(FLOATS_IN) && !k.has(CLIP | ATOMIC) {
                deep(|| self.floats(at, kx, ky));
            }
        }
    }

    /// Text, pictures and other foreground content.
    fn content(&mut self, id: u32, x: f32, y: f32) {
        let b = *self.t.b(id);
        if b.has(MARKER) && self.probe.is_none() {
            self.marker(id, x, y);
        }
        let seen = self.st(id).text.visibility == Visibility::Visible;
        let shown = seen && self.probe.is_none();
        match b.kind {
            Kind::Replaced => {
                if shown {
                    self.replaced(id, self.rect(id, x, y));
                }
                return;
            }
            Kind::Control => {
                if shown {
                    self.control(id, self.rect(id, x, y));
                }
                if b.first != NONE {
                    let k = *self.t.b(b.first);
                    self.clip(id, self.rect(id, x, y));
                    // Long text does not run into the padding, where icons may be.
                    let cut = self.r.field_cut(id, x, y);
                    if let Some(area) = cut {
                        self.clip_to(area);
                    }
                    let s = self.r.scroll_of(id);
                    self.content(b.first, x + k.x - s.x, y + k.y - s.y);
                    if cut.is_some() {
                        self.unclip();
                    }
                    self.unclip();
                }
                return;
            }
            _ if b.has(INLINE_KIDS) => return self.lines(id, x, y),
            _ => {}
        }
        let items = self.flexish(id);
        for at in self.kids(id, y) {
            let k = *self.t.b(at);
            if k.has(FLOAT | LAYER | ABS) || matches!(k.kind, Kind::Column | Kind::ColumnGroup) {
                continue;
            }
            let (kx, ky) = (x + k.x, y + k.y);
            let r = self.rect(at, kx, ky);
            if self.hidden(at, r) {
                continue;
            }
            if items {
                self.atomic(at, kx, ky);
                continue;
            }
            if k.has(CLIP) {
                if self.shows_inside(at, r) {
                    self.clip(at, r);
                    let s = self.scrolled(at);
                    deep(|| self.inside(at, kx - s.x, ky - s.y));
                    self.unclip();
                }
            } else {
                deep(|| self.content(at, kx, ky));
            }
            if self.st(at).rare.outline_width > 0.0 {
                self.outline(at, r);
            }
        }
    }

    // ----- lines -----

    fn lines(&mut self, id: u32, x: f32, y: f32) {
        let t = self.t;
        let Some(ifc) = t.ifcs.get(t.b(id).aux as usize) else {
            return;
        };
        let lines = t.lines_of(id);
        let slack = LINE_SLACK + t.spread;
        let mut top = self.visible.y - y - slack;
        let mut bottom = self.visible.bottom() - y + slack;
        if t.b(id).extra & (TALL_LINES | SHUFFLED) != 0 {
            (top, bottom) = (f32::NEG_INFINITY, f32::INFINITY);
        }
        let from = lines.partition_point(|l| l.y + l.h < top);
        for (i, l) in lines.iter().enumerate().skip(from) {
            if l.y > bottom {
                break;
            }
            self.lead = i == 0 && t.has_lead(id);
            for f in t.frags_of(l) {
                let (fx, fy) = (x + f.x, y + f.y);
                match f.kind {
                    FragKind::Text if (self.r.chosen.is_some() || self.r.marked.is_some()) && self.probe.is_none() => {
                        self.text_with_chosen(f, (fx, fy), (y + l.y, l.h));
                    }
                    FragKind::Text => self.text(f, fx, fy),
                    FragKind::Box if f.id == id => {
                        self.lead_background(id, Rect::new(fx, fy, f.w, f.h));
                    }
                    FragKind::Box => {
                        let flags = f.b as u16;
                        let mut ends = Ends {
                            start: flags & NO_START == 0,
                            end: flags & NO_END == 0,
                            ..WHOLE
                        };
                        let split = flags & (NO_START | NO_END) != 0;
                        if split && !self.st(f.id).visual.background_image.is_empty() {
                            (ends.before, ends.after) = beside(t, ifc, f);
                        }
                        let r = Rect::new(fx, fy, f.w, f.h);
                        self.decorate(f.id, r, ends);
                        if self.st(f.id).rare.outline_width > 0.0 {
                            self.outline(f.id, r);
                        }
                    }
                    FragKind::Atom => {
                        let b = *t.b(f.id);
                        let (bx, by) = (x + b.x, y + b.y);
                        if !b.has(LAYER) && !self.hidden(f.id, self.rect(f.id, bx, by)) {
                            let lead = std::mem::take(&mut self.lead);
                            self.atomic(f.id, bx, by);
                            self.lead = lead;
                        }
                    }
                }
            }
        }
    }

    /// The background of `::first-line`.
    fn lead_background(&mut self, id: u32, r: Rect) {
        if !self.backgrounds { return; }
        let Some(l) = self.t.leads.get(&id).filter(|_| self.probe.is_none()) else {
            return;
        };
        let st = &self.r.styles[l.line as usize];
        if st.text.visibility == Visibility::Visible {
            let c = color(st.visual.background_color, st);
            if c.a > 0 {
                self.list.fill_rect(r, c);
            }
        }
    }

    /// Opacity of the inline boxes around some text; they are no layers.
    pub(crate) fn inline_opacity(&self, id: u32) -> f32 {
        let mut o = 1.0;
        let mut p = self.t.b(id).parent;
        while p != NONE && self.t.b(p).kind == Kind::Inline {
            o *= self.st(p).rare.opacity;
            p = self.t.b(p).parent;
        }
        o
    }

    pub(crate) fn text(&mut self, f: &Frag, x: f32, y: f32) {
        let b = *self.t.b(f.id);
        let lead = match self.lead {
            true => self.t.leads.get(&f.id).copied(),
            false => None,
        };
        let style = lead.map_or(b.style, |l| l.style);
        let st = &self.r.styles[style as usize];
        if st.text.visibility != Visibility::Visible {
            return;
        }
        let size = st.text.font_size;
        let v = self.visible;
        let around = size + self.t.spread;
        if x > v.right() + around
            || x + f.w < v.x - around
            || y > v.bottom() + LINE_SLACK + around
            || y < v.y - LINE_SLACK - around
        {
            return;
        }
        let t = self.t;
        let Some(text) = t.text.get(f.a as usize..(f.a + f.b) as usize) else {
            return;
        };
        let info = self.texts.index(style, &self.r.styles, self.fonts);
        let font = self.texts.of(info);
        let flips = t.turns && Turn::inside(st) == Turn::LeftRight;
        if self.probe.is_some() {
            let above = if flips { font.descent } else { font.ascent };
            let r = Rect::new(x, y - above, f.w, font.ascent + font.descent);
            return self.touch(f.id, r, Some((*f, x)));
        }
        let y = snap(y);
        if flips {
            self.list.push_transform(mirror(y));
        }
        // The baseline of the font.
        let y = y + font.drop;
        let fade = self.inline_opacity(f.id);
        let dim = |mut c: Color| {
            c.a = (f32::from(c.a) * fade).round() as u8;
            c
        };
        // Selected text has the look of its highlight.
        let look = self.chosen.unwrap_or(st);
        let mut ink = dim(looks::ink(look));
        if ink.a == 0 && self.chosen.is_none() {
            ink = dim(self.behind(f.id).unwrap_or(ink));
        }
        let stroke = looks::stroke(look).map(|(w, c)| (w, dim(c)));
        // Innermost decoration first.
        let deco = |d: u32| {
            let k = t.decos.get(d as usize)?;
            let line = decoration(&self.r.styles[k.style as usize], &dim);
            Some((line, k.parent))
        };
        let (mut first, mut more) = (None, Vec::new());
        if let Some((line, mut next)) = deco(b.deco()) {
            first = Some(line);
            // Seldom there is more than one.
            while let Some((line, d)) = deco(next).filter(|_| more.len() < 16) {
                more.push(line);
                next = d;
            }
        }
        let own = lead.map(|l| &self.r.styles[l.line as usize]);
        if let Some(st) = own.filter(|st| crate::build::decorates(st)) {
            let line = decoration(st, &dim);
            match first {
                None => first = Some(line),
                Some(_) => more.push(line),
            }
        }
        for st in self.below.iter().copied().chain(self.chosen).filter(|st| crate::build::decorates(st)) {
            let line = decoration(st, &dim);
            match first {
                None => first = Some(line),
                Some(_) => more.push(line),
            }
        }
        for s in look.text.text_shadow.iter().rev() {
            let c = dim(color(s.color, look));
            if c.a == 0 {
                continue;
            }
            let (x, y) = (x + s.x, y + s.y);
            let stroke = stroke.map(|(w, _)| (w, c));
            if s.blur <= 1.0 {
                self.inked(info, text, f, (x, y), c, stroke, None);
                continue;
            }
            // No blurred text to paint with: a few faint copies side by side.
            let d = (s.blur * 0.4).min(size * 0.5);
            let c = Color::rgba(c.r, c.g, c.b, (u16::from(c.a) / 4) as u8);
            for (dx, dy) in [(0.0, 0.0), (d, 0.0), (-d, 0.0), (0.0, d), (0.0, -d)] {
                let stroke = stroke.map(|(w, _)| (w, c));
                self.inked(info, text, f, (x + dx, y + dy), c, stroke, None);
            }
        }
        if !matches!(
            look.fine().text_emphasis_style,
            lean_style::EmphasisStyle::None
        ) {
            let mark = dim(color(look.fine().text_emphasis_color, look));
            self.emphasis(info, text, f, Point::new(x, y), look, mark);
        }
        if font.letters != Letters::Along {
            use DecorationLines as Lines;
            let middle = Point::new(x, y - font.drop);
            let japanese = st.text.lang.as_deref().is_some_and(|l| {
                let first = l.split(['-', '_']).next().unwrap_or("");
                first.eq_ignore_ascii_case("ja") || first.eq_ignore_ascii_case("ko")
            });
            // Which side was asked for, with overlines on the other.
            use lean_style::UnderlinePosition as Under;
            let right = match st.text.text_underline_position {
                Under::Left | Under::UnderLeft | Under::FromFontLeft => false,
                Under::Right | Under::UnderRight | Under::FromFontRight => true,
                _ => japanese,
            };
            for d in more.iter().rev().chain(&first) {
                for line in [Lines::UNDERLINE, Lines::OVERLINE] {
                    self.vertical_line(&font, middle, f.w, d, line, right);
                }
            }
            let end = self.inked(info, text, f, (x, y), ink, stroke, None);
            for d in more.iter().rev().chain(&first) {
                self.vertical_line(&font, middle, f.w, d, Lines::LINE_THROUGH, right);
            }
            self.after(info, f, (x, end), y, ink);
            if flips {
                self.list.pop_transform();
            }
            return;
        }
        use lean_style::UnderlinePosition as Under;
        // Offsets count from the baseline, unless something else was asked for.
        let zero = match st.text.text_underline_position {
            Under::Under | Under::UnderLeft | Under::UnderRight => Some(font.descent),
            // The font says where the upper edge is, however thick the line.
            Under::FromFont | Under::FromFontLeft | Under::FromFontRight if first.is_some() => {
                let id = self
                    .fonts
                    .primary_font(self.texts.request(&font), font.size);
                id.map(|id| self.fonts.metrics(id, font.size).underline_offset)
            }
            _ => None,
        };
        if let Some(zero) = zero {
            for d in more.iter_mut().chain(&mut first) {
                d.offset = Some(zero + d.offset.unwrap_or(0.0));
            }
        }
        // Under- and overlines go below the text, line-through on top.
        for d in more.iter().rev() {
            // Where these leave out letters, they have to know them.
            let crosses = d.lines.contains(DecorationLines::UNDERLINE)
                || d.lines.contains(DecorationLines::OVERLINE);
            if d.skip_ink && crosses {
                self.runs(info, text, f, x, y, Color::TRANSPARENT, Some(*d));
                continue;
            }
            let first = text.chars().next().unwrap_or(' ');
            let first = self
                .texts
                .shape(info, f.rtl, first.encode_utf8(&mut [0; 4]), self.fonts);
            let Some(run) = first.first() else { break };
            let at = Point::new(x, y);
            let none = std::iter::empty::<PositionedGlyph>();
            self.list
                .text_run(run.font_id, run.size_px, ink, at, f.w, none, Some(*d));
        }
        self.list.print_owner(b.node);
        let end = self.inked(info, text, f, (x, y), ink, stroke, first);
        self.list.print_owner(0);
        self.after(info, f, (x, end), y, ink);
        if flips {
            self.list.pop_transform();
        }
    }

    /// Draws text, and then its outline if it has one. Returns where it ends.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn inked(
        &mut self,
        info: u32,
        text: &str,
        f: &Frag,
        (x, y): (f32, f32),
        ink: Color,
        stroke: Option<(f32, Color)>,
        d: Option<Decoration>,
    ) -> f32 {
        match stroke {
            None => self.runs(info, text, f, x, y, ink, d),
            Some(stroke) => self.outlined(info, text, f, (x, y), ink, stroke, d),
        }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    fn outlined(
        &mut self,
        info: u32,
        text: &str,
        f: &Frag,
        (x, y): (f32, f32),
        ink: Color,
        (width, color): (f32, Color),
        d: Option<Decoration>,
    ) -> f32 {
        // The line through the text is above both.
        let only = |through: bool| {
            let d = d?;
            let all = [
                DecorationLines::UNDERLINE,
                DecorationLines::OVERLINE,
                DecorationLines::LINE_THROUGH,
            ];
            let mut lines = DecorationLines::NONE;
            for l in all.into_iter().filter(|l| d.lines.contains(*l)) {
                if (l == DecorationLines::LINE_THROUGH) == through {
                    lines = lines | l;
                }
            }
            (lines != DecorationLines::NONE).then_some(Decoration { lines, ..d })
        };
        self.runs(info, text, f, x, y, ink, only(false));
        self.list.set_text_stroke(width);
        let end = self.runs(info, text, f, x, y, color, only(true));
        self.after(info, f, (x, end), y, color);
        self.list.set_text_stroke(0.0);
        end
    }

    /// Draws one of the lines of a decoration along letters that stand upright
    /// or could. An underline is on the left or on the `right`, where it is in
    /// Japanese and Korean, and an overline on the other side.
    fn vertical_line(
        &mut self,
        font: &FontInfo,
        middle: Point,
        long: f32,
        d: &Decoration,
        line: DecorationLines,
        right: bool,
    ) {
        if !d.lines.contains(line) {
            return;
        }
        let thick = d.thickness.unwrap_or((font.size / 10.0).floor()).max(1.0);
        let beside = match d.offset {
            Some(offset) => font.size / 2.0 + offset,
            None => font.size / 2.0 + 1.0,
        };
        let over = (font.ascent + font.descent) / 2.0;
        // From the middle of the letters to the upper edge of the line.
        let (y, usual) = if line == DecorationLines::UNDERLINE {
            (if right { -beside - thick } else { beside }, 0)
        } else if line == DecorationLines::OVERLINE {
            (if right { over } else { -over - thick }, 1)
        } else {
            ((2.0 - thick / 2.0).round(), 2)
        };
        let request = self.texts.request(font);
        let Some(id) = self.fonts.primary_font(request, font.size) else {
            return;
        };
        // Where painting puts it by itself.
        let m = self.fonts.metrics(id, font.size);
        let own = [m.underline_offset, -m.ascent, m.strikeout_offset][usual];
        let (mut at, mut offset) = (middle, None);
        if line == DecorationLines::UNDERLINE {
            offset = Some(y);
        } else {
            at.y += y + thick / 2.0 - own;
        }
        let d = Decoration {
            lines: line,
            thickness: Some(thick),
            offset,
            ..*d
        };
        let none = std::iter::empty::<PositionedGlyph>();
        self.list
            .text_run(id, font.size, d.color, at, long, none, Some(d));
    }

    /// Draws what stands after some text at the end of its line.
    fn after(&mut self, info: u32, f: &Frag, (start, end): (f32, f32), y: f32, ink: Color) {
        // The two outside clips already paint these.
        if self.marked_runs.is_some() {
            return;
        }
        if f.hyphen {
            let text = self.st(f.id).fine().hyphenate_character.clone();
            self.runs(info, text.as_deref().unwrap_or("-"), f, end, y, ink, None);
        }
        if f.ellipsis != Dots::No {
            let own = self.t.dots.get(&f.id).cloned();
            let dots = own.as_deref().unwrap_or("\u{2026}");
            // From left to right, as they stand in the line.
            let mut runs = Vec::new();
            for (part, rtl) in pieces(dots, f.ellipsis == Dots::Left) {
                let part = self.texts.shape(info, rtl, part, self.fonts);
                let from = runs.len();
                runs.extend(part.iter().cloned());
                if rtl {
                    runs[from..].reverse();
                }
            }
            let mut x = match f.ellipsis {
                Dots::Left => start - runs.iter().map(|r| r.advance).sum::<f32>(),
                _ => end,
            };
            for r in &runs {
                self.list.shaped_run(r, Point::new(x, y), ink, None);
                x += r.advance;
            }
        }
    }

    /// The color for see-through text in front of a background that is cut
    /// into its shape (`background-clip: text`).
    fn behind(&self, id: u32) -> Option<Color> {
        let mut p = self.t.b(id).parent;
        for _ in 0..4 {
            if p == NONE {
                break;
            }
            let st = self.st(p);
            if st.visual.background_clip.contains(&BackgroundBox::Text) {
                return average(st);
            }
            p = self.t.b(p).parent;
        }
        None
    }

    /// Draws runs in visual order and returns where they end.
    #[allow(clippy::too_many_arguments)]
    fn runs(
        &mut self,
        info: u32,
        text: &str,
        f: &Frag,
        x: f32,
        y: f32,
        c: Color,
        d: Option<Decoration>,
    ) -> f32 {
        if let Some(runs) = &self.marked_runs {
            for (offset, run) in runs {
                if run.upright {
                    let back = Affine::translate(x, y).concat(&Turn::RightLeft.back());
                    self.list.push_transform(back);
                    self.list.shaped_run(run, Point::new(0.0, *offset), c, None);
                    self.list.pop_transform();
                } else {
                    self.list.shaped_run(run, Point::new(x + offset, y), c, d);
                }
            }
            return x + f.w;
        }
        let letters = self.texts.letters(info);
        if letters > Letters::Mixed || letters == Letters::Mixed && !text.is_ascii() {
            return self.standing(info, text, f, Point::new(x, y), c, d);
        }
        let palette = match self.st(f.id).fine().font_palette {
            lean_style::FontPalette::Light => Some(false),
            lean_style::FontPalette::Dark => Some(true),
            _ => None,
        };
        if !f.rtl {
            let at = Point::new(x, y);
            // Lines go through Chinese and such, whose letters reach far down.
            return match d.is_some_and(|d| d.skip_ink) && !text.is_ascii() {
                false => self.line_of_words::<false>(info, text, f.h, at, c, d, palette),
                true => self.line_of_words::<true>(info, text, f.h, at, c, d, palette),
            };
        }
        let runs = self.texts.shape(info, true, text, self.fonts);
        let mut x = x;
        let n = runs.len();
        for i in 0..n {
            let r = &runs[n - 1 - i];
            self.list.clusters(r, text);
            if f.h == 0.0 {
                if r.has_layers {
                    self.list
                        .palette_run(self.fonts, r, Point::new(x, y), c, palette, d);
                } else {
                    self.list.shaped_run(r, Point::new(x, y), c, d);
                }
                x += r.advance;
                continue;
            }
            // Justified: every space gets a share of the free room.
            let space =
                |g: &lean_paint::Glyph| text.as_bytes().get(g.cluster as usize) == Some(&b' ');
            let count = r.glyphs.iter().filter(|g| space(g)).count();
            let width = r.advance + f.h * count as f32;
            let mut pen = 0.0;
            let glyphs = r.glyphs.iter().map(|g| {
                let out = PositionedGlyph {
                    x: pen + g.x_offset,
                    y: g.y_offset,
                    id: g.id,
                };
                pen += g.x_advance + if space(g) { f.h } else { 0.0 };
                out
            });
            self.list
                .text_run(r.font_id, r.size_px, c, Point::new(x, y), width, glyphs, d);
            x += width;
        }
        x
    }

    /// Draws text that may have upright letters.
    fn standing(
        &mut self,
        info: u32,
        text: &str,
        f: &Frag,
        at: Point,
        c: Color,
        d: Option<Decoration>,
    ) -> f32 {
        let font = self.texts.of(info);
        // Pieces of the text with their places.
        let mut parts: Vec<(f32, crate::text::Shaped, &str)> = Vec::new();
        let wide = |runs: &[lean_paint::ShapedRun]| runs.iter().map(|r| r.advance).sum::<f32>();
        let mut pen = 0.0;
        if f.rtl || font.letters == Letters::Combined {
            let all = self.texts.shape(info, f.rtl, text, self.fonts);
            pen = wide(&all);
            parts.push((0.0, all, text));
        } else {
            let (mut rest, mut before) = (text, None);
            while !rest.is_empty() {
                let word = match rest.find(' ') {
                    Some(0) => {
                        rest = &rest[1..];
                        let next = rest.chars().next();
                        pen += self.texts.gap(info, before, next, self.fonts) + f.h;
                        before = Some(' ');
                        continue;
                    }
                    n => {
                        let end = n.unwrap_or(rest.len());
                        &rest[..if f.h == 0.0 {
                            end
                        } else {
                            until_gap(rest, 0, end)
                        }]
                    }
                };
                let more = match f.h == 0.0 {
                    true => 0.0,
                    false => gaps(rest, 0, word.len()) as f32 * f.h,
                };
                rest = &rest[word.len()..];
                before = word.chars().next_back();
                let all = self.texts.shape(info, false, word, self.fonts);
                let next = pen + wide(&all) + more;
                parts.push((std::mem::replace(&mut pen, next), all, word));
            }
        }
        let first = parts.iter().find_map(|p| p.1.first());
        if let (Some(d), Some(r)) = (d, first) {
            let none = std::iter::empty::<PositionedGlyph>();
            self.list
                .text_run(r.font_id, r.size_px, c, at, pen, none, Some(d));
        }
        // First those that lie on the line, then all the others at once, turned
        // back.
        let mut any = false;
        for upright in [false, true] {
            if upright && any {
                let start = Affine::translate(at.x, at.y);
                let back = start.concat(&Turn::RightLeft.back());
                self.list.push_transform(back);
            }
            for (x, runs, source) in &parts {
                let mut x = *x;
                for i in 0..runs.len() {
                    let r = &runs[if f.rtl { runs.len() - 1 - i } else { i }];
                    if r.upright == upright {
                        self.list.clusters(r, source);
                    }
                    if r.upright != upright {
                        any = true;
                    } else if upright {
                        self.list.shaped_run(r, Point::new(0.0, x), c, None);
                    } else {
                        self.list.shaped_run(r, Point::new(at.x + x, at.y), c, None);
                    }
                    x += r.advance;
                }
            }
            if upright && any {
                self.list.pop_transform();
            } else if !any {
                break;
            }
        }
        at.x + pen
    }

    /// Draws left-to-right text from the same pieces it was measured in (see
    /// `words.rs`), with `extra` room at every one of its [`gaps`].
    fn line_of_words<const SKIPS: bool>(
        &mut self,
        info: u32,
        text: &str,
        extra: f32,
        at: Point,
        c: Color,
        d: Option<Decoration>,
        palette: Option<bool>,
    ) -> f32 {
        let mut glyphs = std::mem::take(&mut self.glyphs);
        glyphs.clear();
        // Start of the run that is being collected, and the end of the text.
        let (mut from, mut pen) = (0.0f32, 0.0f32);
        let mut font: Option<(lean_paint::FontId, f32)> = None;
        // Whether the line goes through what is collected.
        let mut solid = false;
        let line = |solid: bool| match SKIPS {
            false => d,
            true => d.map(|d| Decoration {
                skip_ink: d.skip_ink && !solid,
                ..d
            }),
        };
        let bytes = text.as_bytes();
        let mut i = 0;
        while let Some(b) = bytes.get(i) {
            if *b == b' ' {
                // Next to a space are other characters, or parts of them.
                let char_at = |b: Option<&u8>, last: bool| match b {
                    None => None,
                    Some(b) if b.is_ascii() => Some(char::from(*b)),
                    _ if last => text[..i].chars().next_back(),
                    _ => text[i + 1..].chars().next(),
                };
                let before = char_at(i.checked_sub(1).and_then(|i| bytes.get(i)), true);
                let after = char_at(bytes.get(i + 1), false);
                self.list.word_space();
                pen += self.texts.gap(info, before, after, self.fonts) + extra;
                if font.is_none() && d.is_some() {
                    let r = self.texts.shape(info, false, " ", self.fonts);
                    font = r.first().map(|r| (r.font_id, r.size_px));
                }
                i += 1;
                continue;
            }
            let end = bytes[i..].iter().position(|b| *b == b' ');
            let mut end = end.map_or(bytes.len(), |n| i + n);
            if extra != 0.0 {
                end = until_gap(text, i, end);
            }
            let word = &text[i..end];
            let more = match extra != 0.0 && !word.is_ascii() {
                true => gaps(text, i, end) as f32 * extra,
                false => 0.0,
            };
            i = end;
            let new;
            let runs = match self.texts.known(info, false, word) {
                Some(runs) => runs,
                None => {
                    new = self.texts.shape(info, false, word, self.fonts);
                    &*new
                }
            };
            for r in runs {
                let mut ends = false;
                if SKIPS {
                    let part = word.get(r.text_range.clone()).unwrap_or("");
                    ends = part.chars().any(is_wide) != solid;
                }
                let new = (r.font_id, r.size_px);
                if let Some((id, size)) = font.filter(|f| *f != new || ends || r.has_layers) {
                    let origin = Point::new(at.x + from, at.y);
                    self.list.text_run(
                        id,
                        size,
                        c,
                        origin,
                        pen - from,
                        glyphs.drain(..),
                        line(solid),
                    );
                    from = pen;
                }
                self.list.clusters(r, word);
                solid ^= ends;
                if r.has_layers {
                    self.list.palette_run(
                        self.fonts,
                        r,
                        Point::new(at.x + pen, at.y),
                        c,
                        palette,
                        line(solid),
                    );
                    pen += r.advance;
                    from = pen;
                    font = None;
                    continue;
                }
                font = Some(new);
                // Its own variables, which can stay in registers.
                let (start, mut x) = (from, pen);
                glyphs.extend(r.glyphs.iter().map(|g| {
                    let at = x - start + g.x_offset;
                    x += g.x_advance;
                    PositionedGlyph {
                        x: at,
                        y: g.y_offset,
                        id: g.id,
                    }
                }));
                pen = x;
            }
            pen += more;
        }
        if let Some((id, size)) = font {
            let origin = Point::new(at.x + from, at.y);
            self.list.text_run(
                id,
                size,
                c,
                origin,
                pen - from,
                glyphs.drain(..),
                line(solid),
            );
        }
        self.glyphs = glyphs;
        at.x + pen
    }

    /// One line of text in a style's color.
    pub fn plain_text(&mut self, style: u32, text: &str, at: Point) -> f32 {
        let st = &self.r.styles[style as usize];
        let ink = looks::ink(st);
        let stroke = looks::stroke(st);
        let info = self.texts.index(style, &self.r.styles, self.fonts);
        let runs = self.texts.shape(info, false, text, self.fonts);
        let mut x = at.x;
        for (width, ink) in [(0.0, ink)].into_iter().chain(stroke) {
            x = at.x;
            self.list.set_text_stroke(width);
            for r in runs.iter() {
                self.list.clusters(r, text);
                self.list
                    .shaped_run(r, Point::new(x, snap(at.y)), ink, None);
                x += r.advance;
            }
        }
        self.list.set_text_stroke(0.0);
        x - at.x
    }

    // ----- list markers -----

    fn marker(&mut self, id: u32, x: f32, y: f32) {
        let flips = self.t.turns && Turn::inside(self.st(id)) == Turn::LeftRight;
        if !flips {
            return self.marker_at(id, x, y);
        }
        let marks = &self.t.markers;
        let own = marks.binary_search_by_key(&id, |m| m.id);
        let base = own.map_or(0.0, |i| marks[i].baseline);
        self.list.push_transform(mirror(snap(y + base)));
        self.marker_at(id, x, y);
        self.list.pop_transform();
    }

    fn marker_at(&mut self, id: u32, x: f32, y: f32) {
        let t = self.t;
        let st = self.st(id);
        let Ok(i) = t.markers.binary_search_by_key(&id, |m| m.id) else {
            return;
        };
        if st.text.visibility != Visibility::Visible {
            return;
        }
        let m = t.markers[i];
        let b = *t.b(id);
        let rtl = st.text.direction == lean_style::Direction::Rtl;
        let base = snap(y + m.baseline);
        let style = if m.style == NONE { b.style } else { m.style };
        let font = self.font(style);
        let base = base + font.drop;
        let ink = color(lean_style::Color::Current, &self.r.styles[style as usize]);
        let (off, d, up) = crate::build::bullet(font.ascent + font.drop);
        let beside = |w: f32, gap: f32| if rtl { x + b.w + gap } else { x - gap - w };
        let shape = Rect::new(snap(beside(d, off + 7.0 - d)), base - up, d, d);
        let round = lean_paint::CornerRadii::uniform(d / 2.0);
        match m.kind {
            MarkerKind::Disc => self.list.fill_rounded_rect(shape, round, ink),
            MarkerKind::Square => self.list.fill_rect(shape, ink),
            MarkerKind::Circle => {
                let side = lean_paint::BorderSide::new(1.0, ink, LineStyle::Solid);
                self.list.border(lean_paint::Border {
                    rect: Rect::new(shape.x - 1.0, shape.y - 1.0, d + 2.0, d + 2.0),
                    radii: lean_paint::CornerRadii::uniform(d / 2.0 + 1.0),
                    sides: [side; 4],
                });
            }
            MarkerKind::Text(a, n) => {
                let Some(text) = t.text.get(a as usize..(a + n) as usize) else {
                    return;
                };
                let info = self.texts.index(style, &self.r.styles, self.fonts);
                let runs = self.texts.shape(info, false, text, self.fonts);
                let w: f32 = runs.iter().map(|r| r.advance).sum();
                let at = Point::new(beside(w, 0.0), base);
                // What follows the number is on its left then.
                let number = text.trim_end_matches(|c: char| !c.is_alphanumeric());
                if rtl && number.len() < text.len() {
                    let rest = text[number.len()..].chars().rev();
                    let turned: String = rest.chain(number.chars()).collect();
                    self.plain_text(style, &turned, at);
                } else {
                    self.plain_text(style, text, at);
                }
            }
            MarkerKind::Image(image, w, h) => {
                let r = Rect::new(beside(w, 7.0), base - h, w, h);
                let turn = Turn::inside(st);
                if turn != Turn::None {
                    let turn = if turn == Turn::LeftRight {
                        Turn::RightLeft
                    } else {
                        turn
                    };
                    self.list.push_transform(turn.back_about(r));
                    let r = turn.page_rect(r);
                    self.list.image(image, r, None, Sampling::default());
                    self.list.pop_transform();
                    return;
                }
                self.list.image(image, r, None, Sampling::default());
            }
        }
    }
}

/// Turns what is drawn at height `y` upside down.
fn mirror(y: f32) -> Affine {
    Affine::new(1.0, 0.0, 0.0, -1.0, 0.0, 2.0 * y)
}

fn decoration(st: &ComputedStyle, dim: &dyn Fn(Color) -> Color) -> Decoration {
    let d = &st.rare;
    let mut lines = DecorationLines::NONE;
    for (on, line) in [
        (d.text_decoration_line.underline, DecorationLines::UNDERLINE),
        (d.text_decoration_line.overline, DecorationLines::OVERLINE),
        (
            d.text_decoration_line.line_through,
            DecorationLines::LINE_THROUGH,
        ),
    ] {
        if on {
            lines = lines | line;
        }
    }
    Decoration {
        lines,
        color: dim(color(d.text_decoration_color, st)),
        style: match d.text_decoration_style {
            TextDecorationStyle::Solid => LineStyle::Solid,
            TextDecorationStyle::Double => LineStyle::Double,
            TextDecorationStyle::Dotted => LineStyle::Dotted,
            TextDecorationStyle::Dashed => LineStyle::Dashed,
            TextDecorationStyle::Wavy => LineStyle::Wavy,
        },
        thickness: d.text_decoration_thickness,
        offset: looks::underline_offset(st),
        skip_ink: st.fine().text_decoration_skip_ink != SkipInk::None,
    }
}

/// Widths of the other fragments of an inline box, before and after `f`.
fn beside(t: &Tree, ifc: &Ifc, f: &Frag) -> (f32, f32) {
    let lines = t
        .lines
        .get(ifc.line_start as usize..ifc.line_end as usize)
        .unwrap_or(&[]);
    let (mut before, mut after, mut seen) = (0.0, 0.0, false);
    for l in lines {
        for k in t.frags_of(l) {
            if std::ptr::eq(k, f) {
                seen = true;
            } else if k.kind == FragKind::Box && k.id == f.id {
                *(if seen { &mut after } else { &mut before }) += k.w;
            }
        }
    }
    (before, after)
}

/// Moves the sides of a rectangle out.
fn wider(r: Rect, [x, y]: [f32; 2]) -> Rect {
    Rect::new(r.x - x, r.y - y, r.width + 2.0 * x, r.height + 2.0 * y)
}
