//! Background and mask layers: images and gradients with their size, place
//! and repetition (CSS Backgrounds 3, Images 3 and 4, Masking 1).

use lean_paint::{
    background_tiling, linear_gradient_line, radial_gradient_radii, BackgroundRepeat as Fit,
    BlendMode, Color, CornerRadii, GradientKind, GradientStop, IntrinsicSize, MaskComposite,
    MaskImage, MaskLayer, MaskMode, Point, RadialExtent, Rect, Sampling, Tiling,
};
use lean_style::{
    BackgroundBox, BackgroundImage, BackgroundRepeat, BackgroundSize, ColorStop, ComputedStyle,
    ConicGradient, GradientDirection, ImageRendering, LengthOrAuto, LengthPercentage, LinearGradient, Position2D,
    RadialGradient, RadialSize, RepeatMode,
};

use crate::engine::{finite, Edges};
use crate::paint::{blend_mode, Painter};
use crate::paint_box::{clip_area, color, intersect, place};
use crate::turn::Turn;

/// One layer of `background-*` or `mask-*`.
struct Layer<'a> {
    image: &'a BackgroundImage,
    size: Option<&'a BackgroundSize>,
    position: Option<&'a Position2D>,
    repeat: Option<&'a BackgroundRepeat>,
}

/// Layer `i` of a list that is repeated as often as needed.
pub fn nth<T>(v: &[T], i: usize) -> Option<&T> {
    v.get(i % v.len().max(1))
}

/// More layers than this are not mixed, as each takes a surface.
const MIXED: usize = 64;

/// How layer `i` is mixed with those below, if any layer is.
pub fn mix(st: &ComputedStyle) -> Option<impl Fn(usize) -> BlendMode + '_> {
    let modes = st.rare.extra.as_deref().map(|x| &x.background_blend_mode)?;
    let images = &st.visual.background_image;
    let layers = images.len().min(MIXED);
    let mode = move |i: usize| match (nth(modes, i), images.get(i)) {
        (Some(m), Some(image)) if i < layers && *image != BackgroundImage::None => blend_mode(*m),
        _ => BlendMode::Normal,
    };
    let any = (0..layers).any(|i| mode(i) != BlendMode::Normal);
    any.then_some(mode)
}

/// How to scale the pictures of a box.
pub fn sampling(st: &ComputedStyle) -> Sampling {
    match st.text.image_rendering {
        ImageRendering::Pixelated => Sampling::Pixelated,
        _ => Sampling::Smooth,
    }
}

/// The first solid color of a layer, to stand for all of it.
pub fn average(st: &ComputedStyle) -> Option<Color> {
    let v = &st.visual;
    let stops = match v.background_image.first() {
        Some(BackgroundImage::LinearGradient(g)) => &g.stops,
        Some(BackgroundImage::RadialGradient(g)) => &g.stops,
        Some(BackgroundImage::ConicGradient(g)) => &g.stops,
        _ => return Some(color(v.background_color, st)),
    };
    let n = stops.len() as u32;
    let mut sum = [0u32; 4];
    for s in stops.iter() {
        let c = color(s.color, st);
        for (a, b) in sum.iter_mut().zip([c.r, c.g, c.b, c.a]) {
            *a += u32::from(b);
        }
    }
    let [r, g, b, a] = sum.map(|v| (v / n.max(1)) as u8);
    (n > 0).then_some(Color::rgba(r, g, b, a))
}

impl Painter<'_> {
    /// Background layer `i` inside of `clip`, for a box with border box `r`.
    #[allow(clippy::too_many_arguments)]
    pub fn background_layer(
        &mut self,
        st: &ComputedStyle,
        i: usize,
        r: Rect,
        e: &Edges,
        clip: Rect,
        corners: CornerRadii,
    ) {
        let turn = Turn::around(st);
        if turn == Turn::None {
            return self.page_layer(st, i, r, e, clip, corners);
        }
        self.list.push_transform(turn.back_about(r));
        let clip = turn.about(r).map_rect(&clip);
        let (r, e) = (turn.page_rect(r), turn.page_edges(e));
        self.page_layer(st, i, r, &e, clip, turn.page_corners(corners));
        self.list.pop_transform();
    }

    /// The same for a box as it is on the screen.
    pub fn page_layer(
        &mut self,
        st: &ComputedStyle,
        i: usize,
        r: Rect,
        e: &Edges,
        clip: Rect,
        corners: CornerRadii,
    ) {
        let v = &st.visual;
        let Some(image) = v.background_image.get(i) else {
            return;
        };
        let fixed = nth(&v.background_attachment, i)
            .is_some_and(|a| *a == lean_style::BackgroundAttachment::Fixed);
        let area = if fixed {
            Rect::new(0.0, 0.0, self.r.viewport.width, self.r.viewport.height)
        } else {
            let origin = nth(&v.background_origin, i).copied();
            let origin = origin.unwrap_or(BackgroundBox::PaddingBox);
            clip_area(r, CornerRadii::ZERO, e, origin).0
        };
        let layer = Layer {
            image,
            size: nth(&v.background_size, i),
            position: nth(&v.background_position, i),
            repeat: nth(&v.background_repeat, i),
        };
        self.fill_layer(st, &layer, area, clip, corners);
    }

    /// Starts a group that is painted through the mask of a box with border
    /// box `r`. Returns whether there is one.
    pub fn push_mask(&mut self, id: u32, st: &ComputedStyle, r: Rect, e: &Edges) -> bool {
        let m = &st.rare;
        let corners = CornerRadii::ZERO;
        if let Some(image) = self.r.fragments.get(&id).and_then(|f| f.mask) {
            let once = Tiling {
                tile: r,
                repeat_x: false,
                repeat_y: false,
                spacing: Point::default(),
            };
            self.list.push_mask(MaskImage::Image(image, sampling(st)), r, once, MaskMode::Alpha);
            return true;
        }
        let mut shapes: Vec<Option<(Shape, bool)>> = Vec::new();
        for image in m.mask_image.iter() {
            if let BackgroundImage::Url(url, _) = image {
                // Other unresolved fragment references keep the old fallback.
                if url.contains('#') && !self.r.images.contains_key(url) {
                    return false;
                }
            }
        }
        let layers: Vec<_> = (0..m.mask_image.len())
            .filter_map(|i| {
                let image = &m.mask_image[i];
                let area = |b: Option<&BackgroundBox>| {
                    let b = b.copied().unwrap_or(BackgroundBox::BorderBox);
                    clip_area(r, corners, e, b).0
                };
                let l = Layer {
                    image,
                    size: nth(&m.mask_size, i),
                    position: nth(&m.mask_position, i),
                    repeat: nth(&m.mask_repeat, i),
                };
                let picture = match image {
                    BackgroundImage::Url(url, _) => self.r.images.get(url),
                    _ => None,
                };
                let known = picture.is_some() || !matches!(image, BackgroundImage::Url(_, _));
                let origin = area(nth(&m.mask_origin, i));
                let t = tiling(&l, picture.map(|p| natural_size(st, l.image, p.1)), origin)
                    .filter(|_| known);
                let composite = match nth(&m.mask_composite, i) {
                    Some(lean_style::MaskComposite::Subtract) => MaskComposite::Subtract,
                    Some(lean_style::MaskComposite::Intersect) => MaskComposite::Intersect,
                    Some(lean_style::MaskComposite::Exclude) => MaskComposite::Exclude,
                    _ => MaskComposite::Add,
                };
                let shape = t.and_then(|t| match image {
                    BackgroundImage::LinearGradient(g) => {
                        Some((linear(g, t.tile, st), g.repeating))
                    }
                    BackgroundImage::RadialGradient(g) => {
                        Some((radial(g, t.tile, st), g.repeating))
                    }
                    BackgroundImage::ConicGradient(g) => Some((conic(g, t.tile, st), g.repeating)),
                    _ => None,
                });
                let empty = picture.is_none() && shape.is_none();
                if empty && composite == MaskComposite::Add {
                    return None;
                }
                shapes.push(shape);
                let clip = match empty {
                    true => Rect::new(r.x, r.y, 0.0, 0.0),
                    false => area(nth(&m.mask_clip, i)),
                };
                let once = Tiling {
                    tile: clip,
                    repeat_x: false,
                    repeat_y: false,
                    spacing: Point::default(),
                };
                Some((picture.map(|p| p.0.id), clip, t.unwrap_or(once), composite))
            })
            .collect();
        let layers: Vec<MaskLayer> = layers
            .iter()
            .zip(&shapes)
            .map(|((picture, area, tiling, composite), shape)| MaskLayer {
                image: match (picture, shape) {
                    (Some(id), _) => MaskImage::Image(*id, sampling(st)),
                    (_, Some(((kind, stops), repeating))) => MaskImage::Gradient {
                        kind: *kind,
                        repeating: *repeating,
                        stops,
                    },
                    _ => MaskImage::Gradient {
                        kind: GradientKind::Linear {
                            start: Point::default(),
                            end: Point::default(),
                        },
                        repeating: false,
                        stops: &[],
                    },
                },
                area: *area,
                tiling: *tiling,
                mode: MaskMode::Alpha,
                composite: *composite,
            })
            .collect();
        self.list.push_mask_layers(&layers);
        true
    }

    /// Stands in for `mask-image` on inline boxes, which are not painted as
    /// a whole. Nearly all masks are icons on an otherwise empty box: a one-colored background
    /// cut into the shape of a picture. The picture itself is painted instead
    /// of the background, in its own color. Returns whether that happened.
    /// Gradient masks (soft edges) are ignored.
    pub fn mask(&mut self, st: &ComputedStyle, r: Rect, e: &Edges, corners: CornerRadii) -> bool {
        let m = &st.rare;
        let is_url = |i: &BackgroundImage| matches!(i, BackgroundImage::Url(_, _));
        if !m.mask_image.iter().any(is_url) {
            return false;
        }
        let ink = match color(st.visual.background_color, st).a {
            0 if !st.visual.background_image.is_empty() => 255,
            a => a,
        };
        if ink == 0 {
            return true;
        }
        if ink < 255 {
            self.list.push_opacity(f32::from(ink) / 255.0);
        }
        let turn = Turn::around(st);
        if turn != Turn::None {
            self.list.push_transform(turn.back_about(r));
        }
        let (r, e) = (turn.page_rect(r), &turn.page_edges(e));
        let corners = turn.page_corners(corners);
        for (i, image) in m.mask_image.iter().enumerate().rev() {
            if !is_url(image) {
                continue;
            }
            let area = |b: Option<&BackgroundBox>| {
                let b = b.copied().unwrap_or(BackgroundBox::BorderBox);
                clip_area(r, corners, e, b)
            };
            let origin = area(nth(&m.mask_origin, i)).0;
            let (clip, corners) = area(nth(&m.mask_clip, i));
            let layer = Layer {
                image,
                size: nth(&m.mask_size, i),
                position: nth(&m.mask_position, i),
                repeat: nth(&m.mask_repeat, i),
            };
            self.fill_layer(st, &layer, origin, clip, corners);
        }
        if turn != Turn::None {
            self.list.pop_transform();
        }
        if ink < 255 {
            self.list.pop_layer();
        }
        true
    }

    fn fill_layer(
        &mut self,
        st: &ComputedStyle,
        l: &Layer,
        area: Rect,
        clip: Rect,
        corners: CornerRadii,
    ) {
        if intersect(clip, self.visible).is_none() {
            return;
        }
        let picture = match l.image {
            BackgroundImage::Url(url, _) => match self.r.images.get(url) {
                Some(p) => Some(*p),
                None => return,
            },
            BackgroundImage::LinearGradient(_)
            | BackgroundImage::RadialGradient(_)
            | BackgroundImage::ConicGradient(_) => None,
            _ => return,
        };
        let natural = picture.map(|p| natural_size(st, l.image, p.1));
        let picture = picture.map(|p| p.0);
        let Some(t) = tiling(l, natural, area) else {
            return;
        };
        let tile = t.tile;
        let reaches = |repeat: bool, a: f32, z: f32, from: f32, to: f32| {
            !repeat || (a <= from + 0.01 && z >= to - 0.01)
        };
        let single = reaches(t.repeat_x, tile.x, tile.right(), clip.x, clip.right())
            && reaches(t.repeat_y, tile.y, tile.bottom(), clip.y, clip.bottom());
        let Some(shown) = (if single {
            intersect(clip, tile)
        } else {
            Some(clip)
        }) else {
            return;
        };
        let cut = !corners.is_zero()
            || picture.is_some()
                && single
                && (shown.width, shown.height) != (tile.width, tile.height);
        if cut {
            self.list.push_clip_rounded_rect(clip, corners);
        }
        match (picture, l.image) {
            (Some(p), _) if single => self.list.image(p.id, tile, None, sampling(st)),
            (Some(p), _) => self.list.tiled_image(p.id, clip, t, sampling(st)),
            (_, BackgroundImage::LinearGradient(g)) => {
                self.gradient(linear(g, tile, st), g.repeating, shown, t, single);
            }
            (_, BackgroundImage::RadialGradient(g)) => {
                self.gradient(radial(g, tile, st), g.repeating, shown, t, single);
            }
            (_, BackgroundImage::ConicGradient(g)) => {
                self.gradient(conic(g, tile, st), g.repeating, shown, t, single);
            }
            _ => {}
        }
        if cut {
            self.list.pop_clip();
        }
    }

    fn gradient(
        &mut self,
        (kind, stops): (GradientKind, Vec<GradientStop>),
        repeating: bool,
        area: Rect,
        t: Tiling,
        single: bool,
    ) {
        if stops.is_empty() {
            return;
        }
        if single {
            self.list.gradient(area, kind, repeating, &stops);
        } else {
            self.list.tiled_gradient(area, t, kind, repeating, &stops);
        }
    }
}

/// Density belongs to the layer, since another layer can use the same URL.
fn natural_size(st: &ComputedStyle, image: &BackgroundImage, size: IntrinsicSize) -> IntrinsicSize {
    let density = match image {
        BackgroundImage::Url(_, d) => *d,
        _ => 1.0,
    };
    match st.extra().zoom / density {
        1.0 => size,
        z => IntrinsicSize {
            width: size.width.map(|v| v * z),
            height: size.height.map(|v| v * z),
            ratio: size.ratio,
        },
    }
}

/// Size, place and repetition of a layer; `None` if there is nothing to see.
fn tiling(l: &Layer, natural: Option<IntrinsicSize>, area: Rect) -> Option<Tiling> {
    let auto = BackgroundSize::Size(LengthOrAuto::Auto, LengthOrAuto::Auto);
    let size = l.size.unwrap_or(&auto);
    let (mut w, mut h) = tile_size(size, natural, area);
    let visible = |v: f32| v.is_finite() && v > 0.0;
    if !visible(w) || !visible(h) {
        return None;
    }
    let repeat = l.repeat.copied().unwrap_or(BackgroundRepeat {
        x: RepeatMode::Repeat,
        y: RepeatMode::Repeat,
    });
    // `round` changes the size; an automatic other side keeps the proportions.
    let fitted = |v: f32, room: f32| match room > 0.0 {
        true => room / (room / v).round().max(1.0),
        false => v,
    };
    let is_auto = |x: bool| match size {
        BackgroundSize::Size(w, h) => *(if x { w } else { h }) == LengthOrAuto::Auto,
        _ => false,
    };
    let round = |m| m == RepeatMode::Round;
    let ratio = w / h;
    if round(repeat.x) {
        w = fitted(w, area.width);
        if is_auto(false) && !round(repeat.y) && natural.is_some() {
            h = w / ratio;
        }
    }
    if round(repeat.y) {
        h = fitted(h, area.height);
        if is_auto(true) && !round(repeat.x) && natural.is_some() {
            w = h * ratio;
        }
    }
    if !visible(w) || !visible(h) {
        return None;
    }
    let (x, y) = l
        .position
        .map_or((0.0, 0.0), |p| place(p, area.width - w, area.height - h));
    let mode = |m| match m {
        RepeatMode::Repeat => Fit::Repeat,
        RepeatMode::NoRepeat => Fit::NoRepeat,
        RepeatMode::Space => Fit::Space,
        RepeatMode::Round => Fit::Round,
    };
    let at = Point::new(x, y);
    Some(background_tiling(
        area,
        (w, h),
        at,
        mode(repeat.x),
        mode(repeat.y),
    ))
}

/// The size of a tile, from the natural dimensions of a picture (gradients
/// have none), by the "default sizing algorithm" of CSS Images 3.
pub fn tile_size(size: &BackgroundSize, natural: Option<IntrinsicSize>, area: Rect) -> (f32, f32) {
    let natural = natural.unwrap_or_default();
    let ratio = natural.ratio.filter(|q| q.is_finite() && *q > 0.0);
    let (fit_w, fit_h) = (area.width, area.height);
    let within = |cover: bool| match ratio {
        None => (fit_w, fit_h),
        Some(q) => {
            let w = if cover {
                fit_w.max(fit_h * q)
            } else {
                fit_w.min(fit_h * q)
            };
            (w, w / q)
        }
    };
    let (w, h) = match size {
        BackgroundSize::Cover => return within(true),
        BackgroundSize::Contain => return within(false),
        BackgroundSize::Size(w, h) => {
            let w = w.resolve(fit_w).map(|v| finite(v).max(0.0));
            let h = h.resolve(fit_h).map(|v| finite(v).max(0.0));
            match (w, h) {
                (None, None) => (natural.width, natural.height),
                (Some(_), Some(_)) => (w, h),
                // One side is given: the other follows the ratio, then the
                // natural size.
                (Some(_), None) => (w, natural.height.filter(|_| ratio.is_none())),
                (None, Some(_)) => (natural.width.filter(|_| ratio.is_none()), h),
            }
        }
    };
    match (w, h, ratio) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(q)) => (w, w / q),
        (None, Some(h), Some(q)) => (h * q, h),
        (None, None, Some(_)) => within(false),
        (w, h, None) => (w.unwrap_or(fit_w), h.unwrap_or(fit_h)),
    }
}

pub type Shape = (GradientKind, Vec<GradientStop>);

pub fn linear(g: &LinearGradient, r: Rect, st: &ComputedStyle) -> Shape {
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
    let len = (end.x - start.x).hypot(end.y - start.y);
    (
        GradientKind::Linear { start, end },
        stops(&g.stops, len, st),
    )
}

pub fn radial(g: &RadialGradient, r: Rect, st: &ComputedStyle) -> Shape {
    let (x, y) = place(&g.position, r.width, r.height);
    let center = Point::new(r.x + x, r.y + y);
    let extent = |e| radial_gradient_radii(r, center, g.circle, e);
    let radii = match &g.size {
        RadialSize::ClosestSide => extent(RadialExtent::ClosestSide),
        RadialSize::ClosestCorner => extent(RadialExtent::ClosestCorner),
        RadialSize::FarthestSide => extent(RadialExtent::FarthestSide),
        RadialSize::FarthestCorner => extent(RadialExtent::FarthestCorner),
        RadialSize::Radii(x, y) => (
            finite(x.resolve(r.width)).max(0.0),
            finite(y.resolve(r.height)).max(0.0),
        ),
    };
    let len = radii.0;
    (
        GradientKind::Radial { center, radii },
        stops(&g.stops, len, st),
    )
}

pub fn conic(g: &ConicGradient, r: Rect, st: &ComputedStyle) -> Shape {
    let (x, y) = place(&g.position, r.width, r.height);
    let kind = GradientKind::Conic {
        center: Point::new(r.x + x, r.y + y),
        from_degrees: g.from,
    };
    (kind, stops(&g.stops, 1.0, st))
}

/// Positions of all stops along a gradient of a length (CSS Images 3 section
/// 3.4.3).
fn stops(list: &[ColorStop], len: f32, st: &ComputedStyle) -> Vec<GradientStop> {
    if list.is_empty() || !len.is_finite() {
        return Vec::new();
    }
    let len = len.max(0.001);
    // Those of the hints are among them.
    let share = |p: &LengthPercentage| finite(p.resolve(len)) / len;
    let hint = |s: &ColorStop| s.blend.as_ref()?.hint.as_ref().map(share);
    let mut at: Vec<Option<f32>> = Vec::with_capacity(list.len());
    for s in list {
        at.push(s.position.as_ref().map(share));
        at.extend(hint(s).map(Some));
    }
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
    let mut places = at.iter().map(|v| v.unwrap_or(0.0)).peekable();
    let mut out = Vec::with_capacity(n);
    for s in list {
        let from = places.next().unwrap_or(0.0);
        out.push(GradientStop { offset: from, color: color(s.color, st) });
        let Some(blend) = &s.blend else { continue };
        let middle = blend.hint.as_ref().and_then(|_| places.next());
        let way = places.peek().map_or(0.0, |to| to - from);
        if way <= 0.0 {
            continue;
        }
        // Where the half of the way is not in the middle, the way is bent.
        let power = middle.map_or(1.0, |m| ((m - from) / way).clamp(0.0, 1.0).ln() / 0.5_f32.ln());
        let colors = blend.colors_for(st.text.color, list.len());
        let steps = colors.len() as f32 + 1.0;
        for (i, c) in colors.iter().enumerate() {
            let t = ((i + 1) as f32 / steps).powf(power);
            out.push(GradientStop { offset: from + way * t, color: color(*c, st) });
        }
    }
    out
}
