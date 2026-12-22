//! The software rasteriser: plays a display list into a pixmap.
//!
//! Coordinates are handled in absolute device pixels. Each surface (the
//! region being painted, or an opacity group inside it) knows its own offset,
//! so a tile gives the same pixels as the matching part of a full render.
//!
//! Boxes that stay axis-aligned are snapped to whole pixels, which keeps
//! edges crisp and lets fills and rectangular clips run without masks.

use crate::display_list::{
    Border, BorderSide, BoxShadow, Command, Decoration, DecorationLines, DisplayList, ImageDraw,
    LineStyle, LinearGradient, Sampling, TextRun,
};
use crate::fonts::FontContext;
use crate::geometry::{div255, Affine, Color, CornerRadii, DeviceRect, IRect, Point, Rect};
use crate::glyphs::{
    flatten_cubic, flatten_quad, GlyphImage, GlyphKey, MAX_CACHED_PPEM, SUBPIXELS,
};
use crate::images::ImageStore;
use image::{ExtendedColorType, ImageEncoder};
use std::cell::OnceCell;
use std::fmt;
use std::rc::Rc;
use tiny_skia::{
    FillRule, FilterQuality, LineCap, Mask, Paint, Path, PathBuilder, PathSegment, Pattern, Pixmap,
    PixmapRef, Shader, SpreadMode, Stroke, StrokeDash, Transform,
};

/// Why nothing could be rendered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RenderError {
    /// Width or height is zero, or the area is above 2^27 pixels.
    BadSize,
    /// The scale is not a positive, finite number.
    BadScale,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadSize => "invalid render size",
            Self::BadScale => "invalid render scale",
        })
    }
}

impl std::error::Error for RenderError {}

const MAX_AREA: u64 = 1 << 27;
/// Deeper opacity groups are painted without an own surface.
const MAX_LAYERS: usize = 32;
/// Largest blur, as the standard deviation in device pixels.
const MAX_SIGMA: f32 = 250.0;

/// Paints a list into a new `width` x `height` pixmap.
///
/// `width` and `height` are in device pixels; `scale` is device pixels per
/// CSS pixel.
pub fn render(
    list: &DisplayList,
    images: &ImageStore,
    fonts: &FontContext,
    width: u32,
    height: u32,
    scale: f32,
    background: Color,
) -> Result<Pixmap, RenderError> {
    let region = DeviceRect {
        x: 0,
        y: 0,
        width,
        height,
    };
    render_region(list, images, fonts, scale, background, region)
}

/// Paints only the part of the page inside `region`, given in device pixels.
/// The pixmap has the size of the region.
pub fn render_region(
    list: &DisplayList,
    images: &ImageStore,
    fonts: &FontContext,
    scale: f32,
    background: Color,
    region: DeviceRect,
) -> Result<Pixmap, RenderError> {
    if !(scale.is_finite() && scale > 0.0) {
        return Err(RenderError::BadScale);
    }
    let rect = IRect {
        l: region.x,
        t: region.y,
        r: region.x.saturating_add_unsigned(region.width),
        b: region.y.saturating_add_unsigned(region.height),
    };
    let mut surface = Surface::new(rect).ok_or(RenderError::BadSize)?;
    if background.a > 0 {
        surface.pixmap.fill(background.to_skia());
    }
    let mut painter = Painter {
        list,
        images,
        fonts,
        surface,
        clip: Clip::new(rect),
        clips: Vec::new(),
        ts: Affine::scale(scale, scale),
        transforms: Vec::new(),
        layers: Vec::new(),
        alpha: 1.0,
    };
    painter.run();
    Ok(painter.surface.pixmap)
}

/// Encodes a pixmap as PNG. Fully opaque images are written without alpha.
pub fn encode_png(pixmap: &Pixmap) -> Vec<u8> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let opaque = pixmap.data().as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let mut pixels = Vec::with_capacity(pixmap.data().len() / 4 * if opaque { 3 } else { 4 });
    if opaque {
        for p in pixmap.data().as_chunks::<4>().0 {
            pixels.extend_from_slice(&p[..3]);
        }
    } else {
        for p in pixmap.pixels() {
            let c = p.demultiply();
            pixels.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        }
    }
    let color = if opaque {
        ExtendedColorType::Rgb8
    } else {
        ExtendedColorType::Rgba8
    };
    let mut out = Vec::new();
    // Writing to memory with a matching buffer size has no way to fail.
    let _ = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(&pixels, pixmap.width(), pixmap.height(), color);
    out
}

struct Surface {
    pixmap: Pixmap,
    /// The device area it covers.
    rect: IRect,
}

impl Surface {
    fn new(rect: IRect) -> Option<Self> {
        if rect.is_empty() || u64::from(rect.width()) * u64::from(rect.height()) > MAX_AREA {
            return None;
        }
        Some(Self {
            pixmap: Pixmap::new(rect.width(), rect.height())?,
            rect,
        })
    }

    /// Moves device coordinates to the pixmap's.
    fn offset(&self) -> Transform {
        Transform::from_translate(-(self.rect.l as f32), -(self.rect.t as f32))
    }
}

/// The current clip: a pixel rectangle and, for rounded or rotated clips, a
/// coverage mask with the geometry of the current surface.
#[derive(Clone)]
struct Clip {
    rect: IRect,
    mask: Option<Rc<Mask>>,
    /// `mask` limited to `rect`, for drawing calls that only take a mask.
    combined: OnceCell<Option<Rc<Mask>>>,
}

impl Clip {
    fn new(rect: IRect) -> Self {
        Self {
            rect,
            mask: None,
            combined: OnceCell::new(),
        }
    }

    /// Coverage at a device pixel of `surface`, ignoring `rect`.
    fn row<'a>(&'a self, surface: &IRect, y: i32, l: i32, r: i32) -> Option<&'a [u8]> {
        let mask = self.mask.as_ref()?;
        let start = (y - surface.t) as usize * mask.width() as usize;
        mask.data()
            .get(start + (l - surface.l) as usize..start + (r - surface.l) as usize)
    }

    /// The mask needed so that a shape with these bounds stays inside.
    fn mask_for(&self, bounds: &IRect, surface: &IRect) -> Option<Rc<Mask>> {
        if self.rect.contains(&bounds.intersect(surface)) {
            return self.mask.clone();
        }
        self.combined
            .get_or_init(|| {
                let w = surface.width() as usize;
                let mut out = Mask::new(surface.width(), surface.height())?;
                let r = self.rect.intersect(surface);
                for y in r.t..r.b {
                    let start = (y - surface.t) as usize * w;
                    let range =
                        start + (r.l - surface.l) as usize..start + (r.r - surface.l) as usize;
                    let row = out.data_mut().get_mut(range)?;
                    match self.row(surface, y, r.l, r.r) {
                        Some(src) => row.copy_from_slice(src),
                        None => row.fill(255),
                    }
                }
                Some(Rc::new(out))
            })
            .clone()
    }
}

/// State to return to when an opacity group ends.
enum Layer {
    /// The group was painted straight onto the parent with this outer alpha.
    Folded { alpha: f32 },
    Surface {
        parent: Surface,
        clip: Clip,
        clips: Vec<Clip>,
        alpha: f32,
        opacity: f32,
    },
}

struct Painter<'a> {
    list: &'a DisplayList,
    images: &'a ImageStore,
    fonts: &'a FontContext,
    surface: Surface,
    clip: Clip,
    clips: Vec<Clip>,
    ts: Affine,
    transforms: Vec<Affine>,
    layers: Vec<Layer>,
    /// Opacity of folded groups.
    alpha: f32,
}

impl Painter<'_> {
    fn run(&mut self) {
        let list = self.list;
        let commands = list.commands();
        let mut i = 0;
        while let Some(command) = commands.get(i) {
            i += 1;
            match *command {
                Command::PushClipRect(rect) => self.push_clip(rect, CornerRadii::ZERO),
                Command::PushClipRoundedRect(n) => match list.rounded_rects().get(n as usize) {
                    Some(r) => self.push_clip(r.rect, r.radii),
                    None => self.clips.push(self.clip.clone()),
                },
                Command::PopClip => {
                    if let Some(clip) = self.clips.pop() {
                        self.clip = clip;
                    }
                }
                Command::PushTransform(n) => {
                    self.transforms.push(self.ts);
                    if let Some(t) = list.transforms().get(n as usize) {
                        self.ts = self.ts.concat(t);
                    }
                }
                Command::PopTransform => {
                    if let Some(ts) = self.transforms.pop() {
                        self.ts = ts;
                    }
                }
                Command::PushOpacity(opacity) => i = self.push_layer(i, opacity),
                Command::PopLayer => self.pop_layer(),
                _ => self.draw(command),
            }
        }
        while !self.layers.is_empty() {
            self.pop_layer();
        }
    }

    fn draw(&mut self, command: &Command) {
        let list = self.list;
        if !self.ts.is_finite() {
            return;
        }
        let visible = list.bounds(command).is_some_and(|b| {
            !b.is_empty() && {
                let area = self.ts.map_rect(&b).round_out().inflate(1);
                !area.intersect(&self.clip.rect).is_empty()
            }
        });
        if !visible {
            return;
        }
        match *command {
            Command::FillRect(rect, color) => {
                self.fill_box(rect, CornerRadii::ZERO, color.fade(self.alpha));
            }
            Command::FillRoundedRect(n, color) => {
                if let Some(r) = list.rounded_rects().get(n as usize) {
                    self.fill_box(r.rect, r.radii, color.fade(self.alpha));
                }
            }
            Command::Border(n) => {
                if let Some(b) = list.borders().get(n as usize) {
                    self.border(b);
                }
            }
            Command::TextRun(n) => {
                if let Some(t) = list.text_runs().get(n as usize) {
                    self.text(t);
                }
            }
            Command::Image(n) => {
                if let Some(d) = list.images().get(n as usize) {
                    self.image(d);
                }
            }
            Command::LinearGradient(n) => {
                if let Some(g) = list.gradients().get(n as usize) {
                    self.gradient(g);
                }
            }
            Command::BoxShadow(n) => {
                if let Some(s) = list.shadows().get(n as usize) {
                    self.shadow(s);
                }
            }
            _ => {}
        }
    }

    // --- Clips and groups ---

    fn push_clip(&mut self, rect: Rect, radii: CornerRadii) {
        self.clips.push(self.clip.clone());
        if rect.is_empty() || !self.ts.is_finite() {
            self.clip = Clip::new(IRect {
                l: 0,
                t: 0,
                r: 0,
                b: 0,
            });
            return;
        }
        if self.ts.is_scale_translate() && radii.is_zero() {
            let snapped = self.ts.map_rect(&rect).snap();
            self.clip.rect = self.clip.rect.intersect(&snapped);
            self.clip.combined = OnceCell::new();
            return;
        }
        let (rect, radii, ts) = self.device_box(rect, radii);
        let bounds = ts.map_rect(&rect).round_out();
        self.clip.rect = self.clip.rect.intersect(&bounds);
        self.clip.combined = OnceCell::new();
        if self.clip.rect.is_empty() {
            return;
        }
        let Some(path) = box_path(rect, radii) else {
            return;
        };
        let ts = ts.to_skia().post_concat(self.surface.offset());
        let r = self.surface.rect;
        let Some(mut mask) = Mask::new(r.width(), r.height()) else {
            return;
        };
        fill_mask(&mut mask, &path, ts);
        if let Some(outer) = &self.clip.mask {
            multiply(mask.data_mut(), outer.data());
        }
        self.clip.mask = Some(Rc::new(mask));
    }

    /// Starts the group whose content begins at command `start`. Returns the
    /// index of the next command to run.
    fn push_layer(&mut self, start: usize, opacity: f32) -> usize {
        let opacity = if opacity.is_nan() {
            1.0
        } else {
            opacity.clamp(0.0, 1.0)
        };
        let fold = |painter: &mut Self| {
            painter.layers.push(Layer::Folded {
                alpha: painter.alpha,
            });
            painter.alpha *= opacity;
            start
        };
        if opacity == 1.0 || self.layers.len() >= MAX_LAYERS {
            return fold(self);
        }
        let (end, bounds, draws) = self.measure_group(start);
        let area = bounds.intersect(&self.clip.rect);
        if opacity == 0.0 || area.is_empty() {
            return end + 1;
        }
        // A single command cannot overlap itself visibly, so it needs no surface.
        if draws <= 1 {
            return fold(self);
        }
        let Some(surface) = Surface::new(area) else {
            return fold(self);
        };
        let parent = std::mem::replace(&mut self.surface, surface);
        let clip = std::mem::replace(&mut self.clip, Clip::new(area));
        self.layers.push(Layer::Surface {
            parent,
            clip,
            clips: std::mem::take(&mut self.clips),
            alpha: std::mem::replace(&mut self.alpha, 1.0),
            opacity,
        });
        start
    }

    /// Finds the end of a group (the index of its `PopLayer`), the device
    /// area it can touch, and how many drawing commands it has.
    fn measure_group(&self, start: usize) -> (usize, IRect, usize) {
        let mut area = IRect {
            l: 0,
            t: 0,
            r: 0,
            b: 0,
        };
        let (mut depth, mut draws) = (0usize, 0);
        let mut ts = self.ts;
        let mut stack = Vec::new();
        let commands = self.list.commands();
        for (i, command) in commands.iter().enumerate().skip(start) {
            match *command {
                Command::PushOpacity(_) => depth += 1,
                Command::PopLayer if depth == 0 => return (i, area, draws),
                Command::PopLayer => depth -= 1,
                Command::PushTransform(n) => {
                    stack.push(ts);
                    if let Some(t) = self.list.transforms().get(n as usize) {
                        ts = ts.concat(t);
                    }
                }
                Command::PopTransform => ts = stack.pop().unwrap_or(ts),
                _ => {
                    let Some(b) = self.list.bounds(command) else {
                        continue;
                    };
                    draws += 1;
                    if !b.is_empty() && ts.is_finite() {
                        area = area.union(&ts.map_rect(&b).round_out().inflate(1));
                    }
                }
            }
        }
        (commands.len(), area, draws)
    }

    fn pop_layer(&mut self) {
        match self.layers.pop() {
            None => {}
            Some(Layer::Folded { alpha }) => self.alpha = alpha,
            Some(Layer::Surface {
                parent,
                clip,
                clips,
                alpha,
                opacity,
            }) => {
                let group = std::mem::replace(&mut self.surface, parent);
                self.clip = clip;
                self.clips = clips;
                self.alpha = alpha;
                self.blit_rgba(
                    group.pixmap.data(),
                    &group.rect,
                    (opacity * alpha * 255.0).round() as u8,
                );
            }
        }
    }

    // --- Pixel loops ---

    /// Calls `f(x, coverage, pixel)` for the visible pixels of `area`.
    fn for_pixels(&mut self, area: &IRect, mut f: impl FnMut(i32, i32, u32, &mut [u8])) {
        let s = self.surface.rect;
        let a = area.intersect(&self.clip.rect).intersect(&s);
        if a.is_empty() {
            return;
        }
        let stride = s.width() as usize * 4;
        for y in a.t..a.b {
            let start = (y - s.t) as usize * stride;
            let range = start + (a.l - s.l) as usize * 4..start + (a.r - s.l) as usize * 4;
            let mask = self.clip.row(&s, y, a.l, a.r);
            let Some(row) = self.surface.pixmap.data_mut().get_mut(range) else {
                return;
            };
            for (i, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let clip = mask.map_or(255, |m| m.get(i).copied().unwrap_or(0));
                if clip > 0 {
                    f(a.l + i as i32, y, u32::from(clip), px);
                }
            }
        }
    }

    fn fill_pixels(&mut self, area: &IRect, color: Color) {
        if color.a == 0 {
            return;
        }
        let src = color.premultiplied();
        self.for_pixels(area, |_, _, clip, px| blend(px, src, clip));
    }

    /// Composites premultiplied RGBA pixels that cover `area`.
    fn blit_rgba(&mut self, data: &[u8], area: &IRect, alpha: u8) {
        let w = area.width() as usize;
        let (l, t) = (area.l, area.t);
        self.for_pixels(area, |x, y, clip, px| {
            let i = ((y - t) as usize * w + (x - l) as usize) * 4;
            if let Some(&[r, g, b, a]) = data.get(i..i + 4) {
                if a > 0 {
                    blend(px, [r, g, b, a], u32::from(div255(clip * u32::from(alpha))));
                }
            }
        });
    }

    /// Composites one colour through a coverage mask that covers `area`.
    fn blit_coverage(&mut self, data: &[u8], area: &IRect, color: Color) {
        let w = area.width() as usize;
        let (l, t) = (area.l, area.t);
        let src = color.premultiplied();
        self.for_pixels(area, |x, y, clip, px| {
            let i = (y - t) as usize * w + (x - l) as usize;
            let cover = data.get(i).copied().unwrap_or(0);
            if cover > 0 {
                blend(px, src, u32::from(div255(u32::from(cover) * clip)));
            }
        });
    }

    // --- Shapes ---

    /// Device geometry of a box. In the usual case it is snapped to pixels
    /// and needs no further transform.
    fn device_box(&self, rect: Rect, radii: CornerRadii) -> (Rect, CornerRadii, Affine) {
        if self.ts.is_scale_translate() {
            let device = self.ts.map_rect(&rect).snap().to_rect();
            let radii = radii.scale(self.ts.a, self.ts.d);
            (device, radii, Affine::IDENTITY)
        } else {
            (rect, radii, self.ts)
        }
    }

    fn fill_box(&mut self, rect: Rect, radii: CornerRadii, color: Color) {
        let (rect, radii, ts) = self.device_box(rect, radii);
        if radii.is_zero() && ts == Affine::IDENTITY {
            return self.fill_pixels(&rect.snap(), color);
        }
        if let Some(path) = box_path(rect, radii) {
            self.fill_path(&path, &solid(color), FillRule::Winding, &ts);
        }
    }

    fn fill_path(&mut self, path: &Path, paint: &Paint, rule: FillRule, ts: &Affine) {
        self.fill_path_masked(path, paint, rule, ts, None);
    }

    /// Fills a path, optionally limited by a mask that already includes the clip.
    fn fill_path_masked(
        &mut self,
        path: &Path,
        paint: &Paint,
        rule: FillRule,
        ts: &Affine,
        mask: Option<&Mask>,
    ) {
        let b = path.bounds();
        let b = Rect::from_edges(b.left(), b.top(), b.right(), b.bottom());
        let bounds = ts.map_rect(&b).round_out().inflate(1);
        let s = self.surface.rect;
        if bounds.intersect(&self.clip.rect).intersect(&s).is_empty() {
            return;
        }
        let clip = match mask {
            Some(_) => None,
            None => self.clip.mask_for(&bounds, &s),
        };
        let mut paint = paint.clone();
        paint.shader.transform(self.surface.offset());
        let to_surface = ts.to_skia().post_concat(self.surface.offset());
        let Some(path) = local_path(path, to_surface, s.width(), s.height()) else {
            return;
        };
        self.surface.pixmap.fill_path(
            &path,
            &paint,
            rule,
            Transform::identity(),
            mask.or(clip.as_deref()),
        );
    }

    fn stroke(&mut self, path: &Path, stroke: &Stroke, color: Color, ts: &Affine) {
        let scale = ts.mean_scale().max(1e-3);
        let dashed = match &stroke.dash {
            Some(dash) => match path.dash(dash, scale) {
                Some(p) => p,
                None => return,
            },
            None => path.clone(),
        };
        if let Some(outline) = dashed.stroke(stroke, scale) {
            self.fill_path(&outline, &solid(color), FillRule::Winding, ts);
        }
    }

    fn gradient(&mut self, g: &LinearGradient) {
        let stops = self.list.stops(g);
        let mut last = 0.0f32;
        let mut skia_stops = Vec::with_capacity(stops.len());
        for s in stops {
            // CSS: a stop placed before its predecessor moves up to it.
            last = if s.offset.is_finite() {
                last.max(s.offset.clamp(0.0, 1.0))
            } else {
                last
            };
            let color = s.color.fade(self.alpha).to_skia();
            skia_stops.push(tiny_skia::GradientStop::new(last, color));
        }
        let (start, end) = (g.start, g.end);
        let same = (end.x - start.x).hypot(end.y - start.y) < 1e-4;
        let shader = if same {
            // CSS: a line without length paints the last colour.
            stops
                .last()
                .map(|s| Shader::SolidColor(s.color.fade(self.alpha).to_skia()))
        } else {
            tiny_skia::LinearGradient::new(
                tiny_skia::Point::from_xy(start.x, start.y),
                tiny_skia::Point::from_xy(end.x, end.y),
                skia_stops,
                SpreadMode::Pad,
                self.ts.to_skia(),
            )
        };
        if let Some(shader) = shader {
            self.fill_shader(g.rect, shader);
        }
    }

    /// Fills a box with a shader whose coordinates are device pixels.
    fn fill_shader(&mut self, rect: Rect, shader: Shader) {
        let paint = Paint {
            shader,
            ..Paint::default()
        };
        let (rect, _, ts) = self.device_box(rect, CornerRadii::ZERO);
        let rect = if ts == Affine::IDENTITY {
            // Only the visible part; needs no mask for rectangular clips.
            rect.snap()
                .intersect(&self.clip.rect)
                .intersect(&self.surface.rect)
                .to_rect()
        } else {
            rect
        };
        if let Some(path) = box_path(rect, CornerRadii::ZERO) {
            self.fill_path(&path, &paint, FillRule::Winding, &ts);
        }
    }

    fn image(&mut self, d: &ImageDraw) {
        let Some((w, h)) = self.images.size(d.image) else {
            return;
        };
        let (w, h) = (w as f32, h as f32);
        let src = d.src.unwrap_or(Rect::new(0.0, 0.0, w, h));
        if src.is_empty() {
            return;
        }
        // Map image pixels to the snapped box, so that edges line up.
        let (dest, _, ts) = self.device_box(d.dest, CornerRadii::ZERO);
        if dest.is_empty() {
            return;
        }
        let (sx, sy) = (dest.width / src.width, dest.height / src.height);
        let to_device = ts
            .concat(&Affine::translate(dest.x, dest.y))
            .concat(&Affine::scale(sx, sy))
            .concat(&Affine::translate(-src.x, -src.y));
        let need = (
            w * to_device.a.hypot(to_device.b),
            h * to_device.c.hypot(to_device.d),
        );
        // Parts of `dest` outside the image stay empty.
        let inside = Rect::from_edges(
            src.x.max(0.0),
            src.y.max(0.0),
            src.right().min(w),
            src.bottom().min(h),
        );
        if inside.is_empty() {
            return;
        }
        let area = Affine::translate(dest.x, dest.y)
            .concat(&Affine::scale(sx, sy))
            .concat(&Affine::translate(-src.x, -src.y))
            .map_rect(&inside);
        let need = match d.sampling {
            Sampling::Smooth => need,
            Sampling::Pixelated => (w, h),
        };
        let images = self.images;
        images.with_pixels(d.image, need.0, need.1, |pixels| {
            let shrink = Affine::scale(w / pixels.width() as f32, h / pixels.height() as f32);
            self.pattern(pixels, &to_device.concat(&shrink), &area, &ts, d.sampling);
        });
    }

    /// Fills `area` (under `ts`) with pixels mapped to the device by `map`.
    fn pattern(
        &mut self,
        pixels: PixmapRef,
        map: &Affine,
        area: &Rect,
        ts: &Affine,
        sampling: Sampling,
    ) {
        let one_to_one = map.is_scale_translate()
            && (map.a - 1.0).abs() < 1e-4
            && (map.d - 1.0).abs() < 1e-4
            && map.e.fract() == 0.0
            && map.f.fract() == 0.0;
        let quality = if one_to_one || sampling == Sampling::Pixelated {
            FilterQuality::Nearest
        } else {
            FilterQuality::Bilinear
        };
        let shader = Pattern::new(pixels, SpreadMode::Pad, quality, self.alpha, map.to_skia());
        let paint = Paint {
            shader,
            ..Paint::default()
        };
        let area = if *ts == Affine::IDENTITY {
            area.snap()
                .intersect(&self.clip.rect)
                .intersect(&self.surface.rect)
                .to_rect()
        } else {
            *area
        };
        if let Some(path) = box_path(area, CornerRadii::ZERO) {
            self.fill_path(&path, &paint, FillRule::Winding, ts);
        }
    }

    // --- Shadows ---

    fn shadow(&mut self, s: &BoxShadow) {
        let color = s.color.fade(self.alpha);
        if color.a == 0
            || !(s.spread.is_finite() && s.offset.x.is_finite() && s.offset.y.is_finite())
        {
            return;
        }
        let scale = self.ts.mean_scale();
        let sigma = (s.blur.max(0.0) / 2.0 * scale).min(MAX_SIGMA);
        let boxes = blur_boxes(sigma);
        let reach: i32 = boxes.iter().map(|b| b.0.max(b.1) as i32).sum();

        let (hole, hole_radii, hole_ts) = self.device_box(s.rect, s.radii);
        let grown = s.rect.inflate(s.spread);
        let cast = Rect::new(
            grown.x + s.offset.x,
            grown.y + s.offset.y,
            grown.width,
            grown.height,
        );
        if cast.is_empty() {
            return;
        }
        // Sharp corners stay sharp when the shadow grows.
        let radii = s.radii.fit(&s.rect).map(|_, (x, y)| {
            if x > 0.0 && y > 0.0 {
                ((x + s.spread).max(0.0), (y + s.spread).max(0.0))
            } else {
                (0.0, 0.0)
            }
        });
        let (cast, radii, cast_ts) = self.device_box(cast, radii);
        let visible = self.clip.rect.intersect(&self.surface.rect);
        // Pixels outside the clip still blur into it, up to `reach` away.
        let area = cast_ts
            .map_rect(&cast)
            .round_out()
            .inflate(reach)
            .intersect(&visible.inflate(reach));
        let (w, h) = (area.width(), area.height());
        if area.is_empty() || u64::from(w) * u64::from(h) > MAX_AREA {
            return;
        }
        let to_mask = Transform::from_translate(-(area.l as f32), -(area.t as f32));
        let Some(mut mask) = Mask::new(w, h) else {
            return;
        };
        let Some(path) = box_path(cast, radii) else {
            return;
        };
        fill_mask(&mut mask, &path, cast_ts.to_skia().post_concat(to_mask));
        blur(mask.data_mut(), w as usize, h as usize, &boxes);
        if let (Some(path), Some(mut under)) = (box_path(hole, hole_radii), Mask::new(w, h)) {
            fill_mask(&mut under, &path, hole_ts.to_skia().post_concat(to_mask));
            for (m, u) in mask.data_mut().iter_mut().zip(under.data()) {
                *m = div255(u32::from(*m) * u32::from(255 - u));
            }
        }
        self.blit_coverage(mask.data(), &area, color);
    }

    // --- Borders ---

    fn border(&mut self, b: &Border) {
        let (rect, radii, ts) = self.device_box(b.rect, b.radii);
        if rect.is_empty() {
            return;
        }
        let device = ts == Affine::IDENTITY;
        let factor = if device { self.ts.a } else { 1.0 };
        let mut sides = b.sides;
        for (i, side) in sides.iter_mut().enumerate() {
            let limit = if i % 2 == 0 { rect.height } else { rect.width };
            let w = side.width * factor;
            side.width = if !(w > 0.0 && w.is_finite()) {
                0.0
            } else if device {
                // CSS snapping: whole pixels, but never less than one.
                w.floor().max(1.0).min(limit)
            } else {
                w.min(limit)
            };
            side.color = side.color.fade(self.alpha);
        }
        // Opposite sides may not overlap.
        for (a, b, limit) in [(0, 2, rect.height), (3, 1, rect.width)] {
            let sum = sides[a].width + sides[b].width;
            if sum > limit {
                let f = limit / sum;
                sides[a].width *= f;
                sides[b].width *= f;
            }
        }
        let radii = radii.fit(&rect);
        let visible = |s: &BorderSide| s.width > 0.0 && s.color.a > 0;
        let uniform = sides
            .iter()
            .all(|s| visible(s) && s.color == sides[0].color && s.style == sides[0].style);
        let same_width = sides.iter().all(|s| s.width == sides[0].width);
        let dashes = |s: LineStyle| matches!(s, LineStyle::Dashed | LineStyle::Dotted);

        if uniform && !dashes(sides[0].style) {
            for band in bands(&sides[0]) {
                if let Some(path) = ring(&rect, &radii, &sides, band) {
                    self.fill_path(&path, &solid(sides[0].color), FillRule::EvenOdd, &ts);
                }
            }
            return;
        }
        if uniform && same_width && !radii.is_zero() {
            let half = sides[0].width / 2.0;
            let middle = rect.inflate(-half);
            let inner = radii.map(|_, (x, y)| ((x - half).max(0.0), (y - half).max(0.0)));
            if let Some(path) = box_path(middle, inner) {
                let length = outline_length(&middle, &inner);
                if let Some(stroke) = dash_stroke(&sides[0], length, true) {
                    self.stroke(&path, &stroke, sides[0].color, &ts);
                }
            }
            return;
        }
        let mut done = [false; 4];
        for i in 0..4 {
            let side = sides[i];
            if done[i] || !visible(&side) {
                continue;
            }
            if dashes(side.style) {
                self.dashed_side(&rect, i, &side, &ts);
                continue;
            }
            // Sides that look alike share one path, so no seam shows where
            // they meet.
            let mut alike = [false; 4];
            for j in i..4 {
                let s = &sides[j];
                alike[j] = visible(s) && s.color == side.color && s.style == side.style;
                done[j] |= alike[j];
            }
            if radii.is_zero() {
                let mut path = PathBuilder::new();
                for j in (i..4).filter(|j| alike[*j]) {
                    for band in bands(&sides[j]) {
                        add_polygon(&mut path, &side_quad(&rect, &sides, j, band));
                    }
                }
                if let Some(path) = path.finish() {
                    self.fill_path(&path, &solid(side.color), FillRule::Winding, &ts);
                }
            } else {
                self.rounded_sides(&rect, &radii, &sides, alike, &ts);
            }
        }
    }

    fn dashed_side(&mut self, rect: &Rect, i: usize, side: &BorderSide, ts: &Affine) {
        let half = side.width / 2.0;
        let (a, b) = match i {
            0 => ((rect.x, rect.y + half), (rect.right(), rect.y + half)),
            1 => (
                (rect.right() - half, rect.y),
                (rect.right() - half, rect.bottom()),
            ),
            2 => (
                (rect.x, rect.bottom() - half),
                (rect.right(), rect.bottom() - half),
            ),
            _ => ((rect.x + half, rect.y), (rect.x + half, rect.bottom())),
        };
        self.dashed_line(a, b, side, ts);
    }

    fn dashed_line(&mut self, a: (f32, f32), b: (f32, f32), side: &BorderSide, ts: &Affine) {
        let length = (b.0 - a.0).hypot(b.1 - a.1);
        let Some(mut stroke) = dash_stroke(side, length, false) else {
            return;
        };
        let mut path = PathBuilder::new();
        if stroke.line_cap == LineCap::Round {
            // Round dots extend half their size beyond the path.
            let f = (side.width / 2.0 / length).min(0.5);
            let (dx, dy) = ((b.0 - a.0) * f, (b.1 - a.1) * f);
            path.move_to(a.0 + dx, a.1 + dy);
            path.line_to(b.0 - dx, b.1 - dy);
        } else {
            path.move_to(a.0, a.1);
            path.line_to(b.0, b.1);
        }
        if length < side.width * 2.0 {
            stroke.dash = None;
        }
        if let Some(path) = path.finish() {
            self.stroke(&path, &stroke, side.color, ts);
        }
    }

    /// Some sides of a rounded border, all with one style and colour: the
    /// ring, limited to the wedges of those sides.
    fn rounded_sides(
        &mut self,
        rect: &Rect,
        radii: &CornerRadii,
        sides: &[BorderSide; 4],
        which: [bool; 4],
        ts: &Affine,
    ) {
        let s = self.surface.rect;
        let mut wedges = PathBuilder::new();
        for i in (0..4).filter(|i| which[*i]) {
            add_polygon(&mut wedges, &side_wedge(rect, sides, i));
        }
        let (Some(wedges), Some(first)) = (wedges.finish(), which.iter().position(|w| *w)) else {
            return;
        };
        let Some(mut mask) = Mask::new(s.width(), s.height()) else {
            return;
        };
        let to_surface = ts.to_skia().post_concat(self.surface.offset());
        fill_mask(&mut mask, &wedges, to_surface);
        if let Some(clip) = self.clip.mask_for(&s, &s) {
            multiply(mask.data_mut(), clip.data());
        }
        for band in bands(&sides[first]) {
            if let Some(path) = ring(rect, radii, sides, band) {
                let paint = solid(sides[first].color);
                self.fill_path_masked(&path, &paint, FillRule::EvenOdd, ts, Some(&mask));
            }
        }
    }

    // --- Text ---

    fn text(&mut self, run: &TextRun) {
        if !(run.size > 0.0 && run.size.is_finite()) {
            return;
        }
        let list = self.list;
        let decoration = list.decoration(run);
        if let Some(d) = decoration {
            self.decorate(run, d, DecorationLines::UNDERLINE);
            self.decorate(run, d, DecorationLines::OVERLINE);
        }
        let color = run.color.fade(self.alpha);
        if color.a > 0 {
            let ts = self.ts;
            let upright = ts.is_scale_translate() && ts.a == ts.d;
            let ppem = run.size * ts.a;
            for g in list.glyphs(run) {
                let at = Point::new(run.origin.x + g.x, run.origin.y + g.y);
                if !(at.x.is_finite() && at.y.is_finite()) {
                    continue;
                }
                if upright && ppem <= MAX_CACHED_PPEM {
                    self.cached_glyph(run, g.id, ts.apply(at), ppem, color);
                } else {
                    self.large_glyph(run, g.id, at, color);
                }
            }
        }
        if let Some(d) = decoration {
            self.decorate(run, d, DecorationLines::LINE_THROUGH);
        }
    }

    fn cached_glyph(&mut self, run: &TextRun, glyph: u16, at: Point, ppem: f32, color: Color) {
        let reach = ppem * 4.0;
        let c = self.clip.rect;
        if at.x + reach < c.l as f32 || at.x - reach > c.r as f32 {
            return;
        }
        // Quarter-pixel steps across; the baseline sits on whole pixels.
        let steps = f32::from(SUBPIXELS);
        let x = (at.x * steps).round() as i64;
        let key = GlyphKey {
            font: run.font,
            ppem_bits: ppem.to_bits(),
            glyph,
            subpixel: x.rem_euclid(i64::from(SUBPIXELS)) as u8,
        };
        let image = self.fonts.glyph_image(key);
        let x = x.div_euclid(i64::from(SUBPIXELS)) as i32;
        self.blit_glyph(&image, x, at.y.round() as i32, color);
    }

    fn blit_glyph(&mut self, image: &GlyphImage, x: i32, y: i32, color: Color) {
        if image.width == 0 {
            return;
        }
        let (l, t) = (x.saturating_add(image.left), y.saturating_add(image.top));
        let area = IRect {
            l,
            t,
            r: l.saturating_add(image.width as i32),
            b: t.saturating_add(image.height as i32),
        };
        if image.color {
            self.blit_rgba(&image.data, &area, color.a);
        } else {
            self.blit_coverage(&image.data, &area, color);
        }
    }

    /// Draws a glyph that is too large to cache, or rotated or skewed.
    fn large_glyph(&mut self, run: &TextRun, glyph: u16, at: Point, color: Color) {
        let place = self.ts.concat(&Affine::translate(at.x, at.y));
        if !self.fonts.has_bitmap(run.font, glyph) {
            // The curves are exact at any scale, so the CSS size will do.
            if let Some(path) = self.fonts.glyph_path(run.font, glyph, run.size) {
                self.fill_path(&path, &solid(color), FillRule::Winding, &place);
            }
            return;
        }
        let ppem = (run.size * self.ts.mean_scale()).clamp(1.0, MAX_CACHED_PPEM);
        let image = self.fonts.glyph_image(GlyphKey {
            font: run.font,
            ppem_bits: ppem.to_bits(),
            glyph,
            subpixel: 0,
        });
        let Some(pixels) = PixmapRef::from_bytes(&image.data, image.width, image.height) else {
            return;
        };
        let k = run.size / ppem;
        let map = place
            .concat(&Affine::scale(k, k))
            .concat(&Affine::translate(image.left as f32, image.top as f32));
        let area = Rect::new(0.0, 0.0, image.width as f32, image.height as f32);
        let alpha = std::mem::replace(&mut self.alpha, f32::from(color.a) / 255.0);
        self.pattern(pixels, &map, &area, &map, Sampling::Smooth);
        self.alpha = alpha;
    }

    fn decorate(&mut self, run: &TextRun, d: &Decoration, line: DecorationLines) {
        if !d.lines.contains(line) || !(run.width > 0.0 && run.width.is_finite()) {
            return;
        }
        let color = d.color.fade(self.alpha);
        let m = self.fonts.metrics(run.font, run.size);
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
        let (x, w) = (run.origin.x, run.width);
        let top = run.origin.y + center - thickness / 2.0;
        match d.style {
            LineStyle::Solid => {
                self.fill_box(Rect::new(x, top, w, thickness), CornerRadii::ZERO, color);
            }
            LineStyle::Double => {
                for y in [top, top + 2.0 * thickness] {
                    self.fill_box(Rect::new(x, y, w, thickness), CornerRadii::ZERO, color);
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
    }

    fn wave(&mut self, x: f32, y: f32, width: f32, thickness: f32, color: Color) {
        let half = (thickness * 2.0).max(1.0);
        // Bounds the work for absurdly long runs.
        let steps = (width / half).ceil().min(20_000.0) as u32;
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
            if let Some(clip) = self.clips.pop() {
                self.clip = clip;
            }
        }
    }
}

/// Source-over with a premultiplied source scaled by `coverage` (0 to 255).
#[inline]
fn blend(dst: &mut [u8], src: [u8; 4], coverage: u32) {
    if coverage == 255 && src[3] == 255 {
        dst.copy_from_slice(&src);
        return;
    }
    let keep = 255 - u32::from(div255(u32::from(src[3]) * coverage));
    for (d, s) in dst.iter_mut().zip(src) {
        // One rounding for the sum keeps it at or below 255.
        *d = div255((u32::from(s) * coverage + u32::from(*d) * keep).min(255 * 255));
    }
}

fn multiply(mask: &mut [u8], by: &[u8]) {
    for (m, b) in mask.iter_mut().zip(by) {
        *m = div255(u32::from(*m) * u32::from(*b));
    }
}

fn fill_mask(mask: &mut Mask, path: &Path, ts: Transform) {
    if let Some(path) = local_path(path, ts, mask.width(), mask.height()) {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
}

/// Transforms a path into the coordinates of a surface.
///
/// `tiny-skia` computes edges in 16.16 fixed point at four times the
/// resolution, so coordinates some 8000 pixels out overflow. Tall page boxes
/// get there easily. Paths that reach far outside are therefore flattened
/// and clipped to the surroundings of the surface first.
fn local_path(path: &Path, ts: Transform, width: u32, height: u32) -> Option<Path> {
    const NEAR: f32 = 1000.0;
    const MARGIN: f32 = 8.0;
    let path = path.clone().transform(ts)?;
    let b = path.bounds();
    let (w, h) = (width as f32, height as f32);
    if b.right() <= 0.0 || b.bottom() <= 0.0 || b.left() >= w || b.top() >= h {
        return None;
    }
    if b.left() > -NEAR && b.top() > -NEAR && b.right() < w + NEAR && b.bottom() < h + NEAR {
        return Some(path);
    }
    let mut out = PathBuilder::new();
    let mut contour: Vec<(f32, f32)> = Vec::new();
    let mut finish = |contour: &mut Vec<(f32, f32)>| {
        // One side at a time (Sutherland and Hodgman). Edges along the limits
        // keep the winding inside unchanged.
        for (axis, limit, sign) in [
            (0, -MARGIN, 1.0f32),
            (0, w + MARGIN, -1.0),
            (1, -MARGIN, 1.0),
            (1, h + MARGIN, -1.0),
        ] {
            clip_contour(contour, axis, limit, sign);
        }
        if contour.len() > 2 {
            out.move_to(contour[0].0, contour[0].1);
            for p in &contour[1..] {
                out.line_to(p.0, p.1);
            }
            out.close();
        }
        contour.clear();
    };
    let mut at = (0.0, 0.0);
    let mut start = at;
    for segment in path.segments() {
        let point = |p: tiny_skia::Point| (p.x, p.y);
        match segment {
            PathSegment::MoveTo(p) => {
                finish(&mut contour);
                start = point(p);
                contour.push(start);
                at = start;
            }
            PathSegment::LineTo(p) => {
                at = point(p);
                contour.push(at);
            }
            PathSegment::QuadTo(c, p) => {
                at = flatten_quad(at, point(c), point(p), |_, p| contour.push(p));
            }
            PathSegment::CubicTo(c, d, p) => {
                at = flatten_cubic(at, point(c), point(d), point(p), |_, p| contour.push(p));
            }
            PathSegment::Close => {
                finish(&mut contour);
                contour.push(start);
                at = start;
            }
        }
    }
    finish(&mut contour);
    out.finish()
}

/// Cuts off the part of a closed contour where `sign * coordinate` is below
/// `sign * limit`.
fn clip_contour(contour: &mut Vec<(f32, f32)>, axis: usize, limit: f32, sign: f32) {
    let get = |p: (f32, f32)| if axis == 0 { p.0 } else { p.1 };
    let inside = |p: (f32, f32)| (get(p) - limit) * sign >= 0.0;
    if contour.iter().all(|p| inside(*p)) {
        return;
    }
    let mut out = Vec::with_capacity(contour.len() + 4);
    let Some(mut prev) = contour.last().copied() else {
        return;
    };
    for &p in contour.iter() {
        if inside(p) != inside(prev) {
            // `f64` keeps the cut exact for far away ends.
            let (a, b) = (f64::from(get(prev)), f64::from(get(p)));
            let t = (f64::from(limit) - a) / (b - a);
            let mix = |a: f32, b: f32| (f64::from(a) + (f64::from(b) - f64::from(a)) * t) as f32;
            out.push(if axis == 0 {
                (limit, mix(prev.1, p.1))
            } else {
                (mix(prev.0, p.0), limit)
            });
        }
        if inside(p) {
            out.push(p);
        }
        prev = p;
    }
    *contour = out;
}

fn solid(color: Color) -> Paint<'static> {
    Paint {
        shader: Shader::SolidColor(color.to_skia()),
        ..Paint::default()
    }
}

/// Adds a box to a path, with elliptical arcs as cubic curves.
fn add_box(path: &mut PathBuilder, r: &Rect, radii: &CornerRadii) {
    if r.is_empty() {
        return;
    }
    let [tl, tr, br, bl] = radii.fit(r).corners();
    let (l, t, right, b) = (r.x, r.y, r.right(), r.bottom());
    // Control points this far from the corner approximate a quarter circle.
    const K: f32 = 1.0 - 0.552_284_8;
    path.move_to(l + tl.0, t);
    let mut corner = |cx: f32, cy: f32, from: (f32, f32), to: (f32, f32)| {
        path.line_to(from.0, from.1);
        if from != to {
            path.cubic_to(
                cx + (from.0 - cx) * K,
                cy + (from.1 - cy) * K,
                cx + (to.0 - cx) * K,
                cy + (to.1 - cy) * K,
                to.0,
                to.1,
            );
        }
    };
    corner(right, t, (right - tr.0, t), (right, t + tr.1));
    corner(right, b, (right, b - br.1), (right - br.0, b));
    corner(l, b, (l + bl.0, b), (l, b - bl.1));
    corner(l, t, (l, t + tl.1), (l + tl.0, t));
    path.close();
}

fn box_path(rect: Rect, radii: CornerRadii) -> Option<Path> {
    let mut path = PathBuilder::new();
    add_box(&mut path, &rect, &radii);
    path.finish()
}

fn add_polygon(path: &mut PathBuilder, points: &[(f32, f32); 4]) {
    path.move_to(points[0].0, points[0].1);
    for p in &points[1..] {
        path.line_to(p.0, p.1);
    }
    path.close();
}

/// The painted parts of a border side, as fractions of its width from outside.
fn bands(side: &BorderSide) -> impl Iterator<Item = (f32, f32)> {
    // A double line needs three pixels to be visible as one.
    let double = side.style == LineStyle::Double && side.width >= 3.0;
    let third = if double {
        (side.width / 3.0).round() / side.width
    } else {
        1.0
    };
    let second = double.then_some((1.0 - third, 1.0));
    [Some((0.0, third)), second].into_iter().flatten()
}

/// The box a fraction `f` of the way through its border.
fn inset(rect: &Rect, radii: &CornerRadii, sides: &[BorderSide; 4], f: f32) -> (Rect, CornerRadii) {
    let [t, r, b, l] = [0, 1, 2, 3].map(|i: usize| sides[i].width * f);
    let rect = Rect::from_edges(rect.x + l, rect.y + t, rect.right() - r, rect.bottom() - b);
    let radii = radii.map(|i, (x, y)| {
        let (dx, dy) = [(l, t), (r, t), (r, b), (l, b)][i];
        ((x - dx).max(0.0), (y - dy).max(0.0))
    });
    (rect, radii)
}

/// The area between two depths of the border. Fill it with the even-odd rule.
fn ring(
    rect: &Rect,
    radii: &CornerRadii,
    sides: &[BorderSide; 4],
    (from, to): (f32, f32),
) -> Option<Path> {
    let mut path = PathBuilder::new();
    for f in [from, to] {
        let (rect, radii) = inset(rect, radii, sides, f);
        add_box(&mut path, &rect, &radii);
    }
    path.finish()
}

fn corners(r: &Rect) -> [(f32, f32); 4] {
    [
        (r.x, r.y),
        (r.right(), r.y),
        (r.right(), r.bottom()),
        (r.x, r.bottom()),
    ]
}

/// One side of a square-cornered border, mitred at both ends.
fn side_quad(
    rect: &Rect,
    sides: &[BorderSide; 4],
    i: usize,
    (from, to): (f32, f32),
) -> [(f32, f32); 4] {
    let outer = corners(&inset(rect, &CornerRadii::ZERO, sides, from).0);
    let inner = corners(&inset(rect, &CornerRadii::ZERO, sides, to).0);
    let j = (i + 1) % 4;
    [outer[i], outer[j], inner[j], inner[i]]
}

/// The part of a rounded border that belongs to one side: the mitre lines are
/// extended to the middle of the box so that the curved inner edge fits.
fn side_wedge(rect: &Rect, sides: &[BorderSide; 4], i: usize) -> [(f32, f32); 4] {
    let outer = corners(rect);
    let inner = corners(&inset(rect, &CornerRadii::ZERO, sides, 1.0).0);
    let extend = |k: usize| {
        let (dx, dy) = (inner[k].0 - outer[k].0, inner[k].1 - outer[k].1);
        let reach = |d: f32, size: f32| {
            if d == 0.0 {
                f32::INFINITY
            } else {
                size / 2.0 / d.abs()
            }
        };
        let f = reach(dx, rect.width).min(reach(dy, rect.height));
        let f = if f.is_finite() { f } else { 0.0 };
        (outer[k].0 + dx * f, outer[k].1 + dy * f)
    };
    let j = (i + 1) % 4;
    [outer[i], outer[j], extend(j), extend(i)]
}

fn outline_length(rect: &Rect, radii: &CornerRadii) -> f32 {
    let mut length = 2.0 * (rect.width + rect.height);
    for (x, y) in radii.fit(rect).corners() {
        // Quarter of an ellipse, by the root-mean-square estimate.
        let arc = std::f32::consts::FRAC_PI_2 * ((x * x + y * y) / 2.0).sqrt();
        length += arc - x - y;
    }
    length
}

/// Stroke settings for a dashed or dotted line, with gaps stretched so that a
/// whole number of dashes fits.
fn dash_stroke(side: &BorderSide, length: f32, closed: bool) -> Option<Stroke> {
    let w = side.width;
    if !(w > 0.0 && length > 0.0 && length.is_finite()) {
        return None;
    }
    // Thin round dots would blur, so they are drawn as squares.
    let round = side.style == LineStyle::Dotted && w >= 3.0;
    let dash = match side.style {
        LineStyle::Dotted => w,
        _ => w * if w >= 3.0 { 2.0 } else { 3.0 },
    };
    let gap = if side.style == LineStyle::Dotted {
        w
    } else {
        dash
    };
    // An open line starts and ends with a dash.
    let fit = if closed { length } else { length + gap };
    let count = (fit / (dash + gap)).round().clamp(1.0, 50_000.0);
    let gap = (fit / count - dash).max(0.0);
    let pattern = if round {
        vec![0.01, dash + gap - 0.01]
    } else {
        vec![dash, gap]
    };
    Some(Stroke {
        width: w,
        line_cap: if round { LineCap::Round } else { LineCap::Butt },
        dash: StrokeDash::new(pattern, 0.0),
        ..Stroke::default()
    })
}

/// Three box filters that together approximate a Gaussian, each given as the
/// reach to the left and right of its centre.
fn blur_boxes(sigma: f32) -> [(usize, usize); 3] {
    if sigma < 0.1 {
        return [(0, 0); 3];
    }
    // Three boxes of size d have the variance 3 (d² - 1) / 12.
    let size = ((4.0 * sigma * sigma + 1.0).sqrt().round() as usize).max(1);
    let half = size / 2;
    if size % 2 == 1 {
        [(half, half); 3]
    } else {
        // Two even boxes lean in opposite directions; the odd one is centred.
        [(half, half - 1), (half - 1, half), (half, half)]
    }
}

fn blur(data: &mut [u8], width: usize, height: usize, boxes: &[(usize, usize); 3]) {
    if boxes.iter().all(|b| *b == (0, 0)) || width == 0 {
        return;
    }
    let mut line = vec![0u8; width.max(height)];
    for row in data.chunks_exact_mut(width) {
        for b in boxes {
            line[..width].copy_from_slice(row);
            box_filter(&line[..width], *b, |i, v| row[i] = v);
        }
    }
    let mut column = vec![0u8; height];
    for x in 0..width {
        for (y, c) in column.iter_mut().enumerate() {
            *c = data[y * width + x];
        }
        for b in boxes {
            line[..height].copy_from_slice(&column);
            box_filter(&line[..height], *b, |i, v| column[i] = v);
        }
        for (y, c) in column.iter().enumerate() {
            data[y * width + x] = *c;
        }
    }
}

/// Running average over `i - left ..= i + right`; outside counts as zero.
fn box_filter(src: &[u8], (left, right): (usize, usize), mut out: impl FnMut(usize, u8)) {
    let size = (left + right + 1) as u32;
    let mut sum: u32 = src.iter().take(right).map(|v| u32::from(*v)).sum();
    for i in 0..src.len() {
        sum += src.get(i + right).map_or(0, |v| u32::from(*v));
        out(i, ((sum + size / 2) / size) as u8);
        if i >= left {
            sum -= u32::from(src[i - left]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_filter_is_a_centred_average() {
        let mut out = [0u8; 5];
        box_filter(&[0, 0, 90, 0, 0], (1, 1), |i, v| out[i] = v);
        assert_eq!(out, [0, 30, 30, 30, 0]);
    }

    #[test]
    fn blur_boxes_match_the_variance() {
        for sigma in [1.0f32, 2.0, 5.0, 10.0, 40.0] {
            let variance: f32 = blur_boxes(sigma)
                .iter()
                .map(|(l, r)| {
                    let d = (l + r + 1) as f32;
                    (d * d - 1.0) / 12.0
                })
                .sum();
            assert!((variance.sqrt() / sigma - 1.0).abs() < 0.2, "{sigma}");
        }
    }

    #[test]
    fn blending_never_exceeds_alpha() {
        for a in 0..=255u8 {
            for cover in [1, 100, 254, 255] {
                let src = Color::rgba(255, 255, 255, a).premultiplied();
                let mut px = [200, 200, 200, 200];
                blend(&mut px, src, cover);
                assert!(px[0] <= px[3] && px[3] >= 200 - 1, "{a} {cover} {px:?}");
            }
        }
    }
}
