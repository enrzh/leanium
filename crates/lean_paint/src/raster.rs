//! The software rasteriser: plays a display list into a pixmap.
//!
//! Coordinates are handled in absolute device pixels. Each surface (the
//! region being painted, or an opacity group inside it) knows its own offset.
//! Coverage and colours of a pixel depend on its absolute position only, so a
//! tile is identical to the matching part of a full render.
//!
//! Boxes that stay axis-aligned are snapped to whole pixels, which keeps
//! edges crisp and lets fills and rectangular clips run without masks.

use crate::canvas::{visible, Clip, Solid, Surface, MAX_AREA};
use crate::clip_path::ClipPath;
use crate::display_list::{
    Backdrop, Border, BorderSide, BoxShadow, Command, Decoration, DecorationLines, DisplayList,
    GradientKind, GradientStop, ImageDraw, LineStyle, MaskComposite, MaskMode, Sampling, TextRun,
    TiledImage, Tiling,
};
use crate::effects::{BlendMode, Filter};
use crate::fonts::FontContext;
use crate::geometry::{div255, Affine, Color, CornerRadii, DeviceRect, IRect, Point, Rect};
use crate::glyphs::{Fonts, GlyphImage, GlyphKey, QuickState, MAX_CACHED_PPEM, SUBPIXELS};
use crate::images::{ImageId, ImageStore, Images, Pixels};
use crate::nested::{NestedList, MAX_NESTED};
use crate::pack::{Chunk, Commands, Glyphs};
use crate::scratch;
use crate::scan::{add_box, add_polygon, box_arcs, Arc, Outline, Rule, Scanner, SpanMask};
use crate::shrink::Need;
use crate::shade::{Axis, GradientShade, ImageShade, Map, Period};
use crate::svg::{Request, PIECE};
use image::{ExtendedColorType, ImageEncoder};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc as Shared;
use tiny_skia::{LineCap, Path, PathBuilder, Pixmap, PixmapRef, Stroke, StrokeDash};

#[path = "lines.rs"]
pub(crate) mod lines;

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

/// Deeper opacity groups are painted without an own surface.
const MAX_LAYERS: usize = 32;
/// Rows painted at once if there are groups.
const STRIP: i32 = 256;
/// Largest blur, as the standard deviation in device pixels.
pub(crate) const MAX_SIGMA: f32 = 250.0;

/// Lines (and curves) of dashes, waves, outlines, clip paths and glyphs that
/// are too large for the cache, for each region: some seconds if all of them
/// are as high as it. A letter has about 30, and a long text a few 100,000.
const MAX_LINES: u64 = 1 << 22;
/// Work of groups, filters and shadows in pixels times their cost, for each
/// region: 500 blurs of a megapixel.
const MAX_WORK: u64 = 1 << 33;
/// What the blurred mask of a shadow costs for each pixel.
const SHADOW_COST: u64 = 4;
/// Pixels that groups in each other may hold, 1 GB.
const MAX_HELD: u64 = 1 << 28;

/// What the painting of a region may still take. Every number in it is chosen
/// by the page, and so are their products. Afterwards the rest is painted in
/// a simpler way: lines without dashes, groups without effects.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    lines: u64,
    work: u64,
    /// What groups hold now.
    held: u64,
}

impl Budget {
    fn new(region: &IRect) -> Self {
        // More for a picture of a whole page, which is many tiles at once.
        let times = 1 + (pixels_in(region) >> 22);
        Self {
            lines: MAX_LINES.saturating_mul(times),
            work: MAX_WORK.saturating_mul(times),
            held: 0,
        }
    }

    /// Whether so many lines can be drawn. If not, there will be no more.
    fn lines(&mut self, count: usize) -> bool {
        spend(&mut self.lines, count as u64)
    }

    /// The same for work on the pixels of an area.
    fn work(&mut self, area: &IRect, cost: u64) -> bool {
        spend(&mut self.work, pixels_in(area).saturating_mul(cost))
    }
}

fn spend(left: &mut u64, amount: u64) -> bool {
    let rest = left.checked_sub(amount);
    *left = rest.unwrap_or(0);
    rest.is_some()
}

fn pixels_in(area: &IRect) -> u64 {
    u64::from(area.width()) * u64::from(area.height())
}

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
    paint(list, images, fonts, scale, background, region)
}

/// Paints a region with fonts and images from any provider.
pub(crate) fn paint(
    list: &DisplayList,
    images: &dyn Images,
    fonts: &dyn Fonts,
    scale: f32,
    background: Color,
    region: DeviceRect,
) -> Result<Pixmap, RenderError> {
    let rect = IRect {
        l: region.x,
        t: region.y,
        r: region.x.saturating_add_unsigned(region.width),
        b: region.y.saturating_add_unsigned(region.height),
    };
    let (picture, _) = paint_within(
        list,
        images,
        fonts,
        scale,
        background,
        rect,
        Budget::new(&rect),
        None,
    )?;
    Ok(picture)
}

/// Replay a balanced part of the list for one patch of a PDF sheet.
pub(crate) fn patch(
    list: &DisplayList,
    images: &ImageStore,
    fonts: &FontContext,
    rect: IRect,
    ts: Affine,
    range: std::ops::Range<u32>,
    background: Color,
    clips: &[(Command, Affine)],
) -> Option<Pixmap> {
    paint_within(
        list,
        images,
        fonts,
        1.,
        background,
        rect,
        Budget::new(&rect),
        Some((ts, range, clips)),
    )
    .ok()
    .map(|p| p.0)
}

/// The same with a budget, and with what is left of it.
fn paint_within(
    list: &DisplayList,
    images: &dyn Images,
    fonts: &dyn Fonts,
    scale: f32,
    background: Color,
    rect: IRect,
    budget: Budget,
    patch: Option<(Affine, std::ops::Range<u32>, &[(Command, Affine)])>,
) -> Result<(Pixmap, Budget), RenderError> {
    if !(scale.is_finite() && scale > 0.0) {
        return Err(RenderError::BadScale);
    }
    let partial = patch.is_some();
    let (ts, range, clips) = patch.unwrap_or((Affine::scale(scale, scale), 0..u32::MAX, &[]));
    let (whole, beyond) = with_backdrops(list, ts, rect);
    let mut surface = Surface::new(whole).ok_or(RenderError::BadSize)?;
    if background.a > 0 {
        surface.pixmap.fill(background.to_skia());
    }
    let mut painter = Painter {
        list,
        images,
        fonts,
        surface,
        clip: Clip::new(whole),
        clips: Vec::new(),
        ts,
        transforms: Vec::new(),
        layers: Vec::new(),
        alpha: 1.0,
        scanner: scratch::scanner(),
        needs: image_needs(list, images, ts),
        beyond,
        blurred: None,
        depth: 0,
        budget,
    };
    // Groups are as large as what is visible of them, so a tall picture is
    // painted in strips. Backdrops may need what is in other strips.
    let strip = match list.has_groups() && !list.has_backdrops() && whole.height() > 2 * STRIP as u32 {
        true => STRIP,
        false => i32::MAX,
    };
    let mut top = whole.t;
    while top < whole.b {
        let bottom = top.saturating_add(strip).min(whole.b);
        let rows = IRect {
            t: top,
            b: bottom,
            ..whole
        };
        painter.clip = Clip::new(rows);
        painter.clips.clear();
        painter.transforms.clear();
        painter.ts = ts;
        if partial {
            for &(clip, transform) in clips {
                painter.ts = transform;
                painter.apply_clip(clip);
            }
            painter.ts = ts;
            painter.run_range::<true>(range.clone());
        } else {
            painter.run();
        }
        top = bottom;
    }
    scratch::put_scanner(painter.scanner);
    let budget = painter.budget;
    if whole == rect {
        return Ok((painter.surface.pixmap, budget));
    }
    let picture = painter.surface.cut(&rect).ok_or(RenderError::BadSize)?;
    Ok((picture, budget))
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

/// Encodes opaque pixels of three bytes: as JPEG with this quality from 1 to 100, or as PNG.
/// `None` if the size does not fit.
pub fn encode_rgb(pixels: &[u8], width: u32, height: u32, quality: Option<u8>) -> Option<Vec<u8>> {
    use image::codecs::jpeg::JpegEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    if width == 0 || height == 0 || pixels.len() as u64 != u64::from(width) * u64::from(height) * 3 {
        return None;
    }
    let mut out = Vec::new();
    let done = match quality {
        Some(q) => JpegEncoder::new_with_quality(&mut out, q.clamp(1, 100)).write_image(pixels, width, height, ExtendedColorType::Rgb8),
        None => PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive).write_image(pixels, width, height, ExtendedColorType::Rgb8),
    };
    done.ok().map(|()| out)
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
        effect: Effect,
    },
}

/// What happens to a group when it is composited.
#[derive(Clone, Copy)]
enum Effect {
    Opacity(f32),
    /// The number of the mask, and the transform it was pushed under.
    Mask(u32, Affine),
    /// The number of the filters, and the transform they were pushed under.
    Filter(u32, Affine),
    Blend(BlendMode),
}

struct Painter<'a> {
    list: &'a DisplayList,
    images: &'a dyn Images,
    fonts: &'a dyn Fonts,
    surface: Surface,
    clip: Clip,
    clips: Vec<Clip>,
    ts: Affine,
    transforms: Vec<Affine>,
    layers: Vec<Layer>,
    /// Opacity of folded groups.
    alpha: f32,
    scanner: Scanner,
    /// Largest size each raster image is drawn at anywhere in the list, and
    /// what of it can be seen.
    needs: HashMap<ImageId, Need, QuickState>,
    /// How much more than its visible part a group is painted with. What can be
    /// seen of a clip depends on the tile, and a backdrop in the group must
    /// not: it repeats the edges of the surface.
    beyond: i32,
    /// The last shadow mask; lists of cards use the same one over and over.
    blurred: Option<(BlurKey, Rc<Blurred>)>,
    /// How many lists this one is nested in.
    depth: usize,
    budget: Budget,
}

/// The region with what gets into it through blurred backdrops: boxes that
/// go on outside of it need the pixels there. Also tells how far away from
/// where they show these pixels are at most.
fn with_backdrops(list: &DisplayList, ts: Affine, region: IRect) -> (IRect, i32) {
    if !list.has_backdrops() {
        return (region, 0);
    }
    let mut boxes = Vec::new();
    backdrop_boxes(list, ts, 0, 0, &mut boxes);
    // From the last one, as each may take pixels from those before it. One
    // by one, or boxes that only are close to each other would add up.
    let mut wanted = vec![(region, 0i32)];
    for b in boxes.iter().rev() {
        let parts = wanted.iter().map(|(w, far)| (w.inflate(b.spread).intersect(&b.place), *far));
        let hit = parts.filter(|p| !p.0.is_empty()).reduce(|a, p| (a.0.union(&p.0), a.1.max(p.1)));
        if let Some((hit, far)) = hit {
            let more = (hit.inflate(b.reach).intersect(&b.place), far.saturating_add(b.spread).saturating_add(b.reach));
            match wanted.len() < 32 {
                true => wanted.push(more),
                false => wanted[31] = (wanted[31].0.union(&more.0), wanted[31].1.max(more.1)),
            }
        }
    }
    wanted.iter().fold((region, 0), |all, w| (all.0.union(&w.0), all.1.max(w.1)))
}

/// A box that blurs what is below it.
struct BackdropBox {
    place: IRect,
    reach: i32,
    /// How far the filters of the groups around it carry its pixels.
    spread: i32,
}

/// Those of a list and of the lists in it, in the order of painting.
fn backdrop_boxes(list: &DisplayList, mut ts: Affine, mut spread: i32, depth: usize, out: &mut Vec<BackdropBox>) {
    if !list.has_backdrops() || depth > MAX_NESTED {
        return;
    }
    let nested = !list.nested_lists().is_empty();
    let (mut stack, mut groups, outer) = (Vec::new(), Vec::new(), spread);
    let mut commands = Skipping::new(list, list.packed());
    while let Some(command) = commands.next(|c| !(nested && c.images)) {
        match command {
            Command::PushTransform(n) => {
                stack.push(ts);
                if let Some(t) = list.transforms().get(n as usize) {
                    ts = ts.concat(t);
                }
            }
            Command::PopTransform => ts = stack.pop().unwrap_or(ts),
            Command::List(n) => {
                if let Some(n) = list.nested_lists().get(n as usize) {
                    let ts = ts.concat(&Affine::translate(n.origin.x, n.origin.y));
                    backdrop_boxes(&n.list, ts, spread, depth + 1, out);
                }
            }
            Command::Backdrop(n) => {
                let Some(b) = list.backdrops().get(n as usize) else {
                    continue;
                };
                let reach = filters_reach(list.filters(b.filters), &ts);
                if reach > 0 && ts.is_finite() {
                    let place = ts.map_rect(&b.shape.rect).round_out();
                    out.push(BackdropBox { place, reach, spread });
                }
            }
            Command::PushFilter(n) => {
                groups.push(spread);
                spread = spread.saturating_add(filters_reach(list.filters(n), &ts));
            }
            Command::PushOpacity(_) | Command::PushMask(_) | Command::PushBlend(_) => groups.push(spread),
            Command::PopLayer => spread = groups.pop().unwrap_or(outer),
            _ => {}
        }
    }
}

/// Finds the decoding size for each image. Going by the whole list, and not
/// by what is visible, gives each tile the same pixels and avoids decoding
/// an image twice that is drawn at two sizes.
fn image_needs(
    list: &DisplayList,
    images: &dyn Images,
    mut ts: Affine,
) -> HashMap<ImageId, Need, QuickState> {
    let mut needs: HashMap<ImageId, Need, QuickState> = HashMap::default();
    if list.images().is_empty() && list.tiled_images().is_empty() {
        return needs;
    }
    let mut stack = Vec::new();
    // What the clips of the list let through, from left to right. Around a
    // filter they say nothing about what is inside of it.
    let mut seen = EVERYWHERE;
    let (mut clips, mut groups) = (Vec::new(), Vec::new());
    let mut add = |ts: &Affine, seen: (f32, f32), command: &Command| {
        let (id, need) = match *command {
            Command::Image(n) => {
                let Some(d) = list.images().get(n as usize) else {
                    return;
                };
                let need = images.natural(d.image).and_then(|size| {
                    let place = Placement::new(ts, d, size)?;
                    let across = place.across(size.0, seen);
                    Some(Need { size: d.need(ts, size), across })
                });
                (d.image, need)
            }
            Command::TiledImage(n) => {
                let Some(d) = list.tiled_images().get(n as usize) else {
                    return;
                };
                let tile = d.tiling.tile;
                let natural = || images.natural(d.image).map(|(w, h)| (w as f32, h as f32));
                let need = match (d.sampling, d.src) {
                    (Sampling::Smooth, None) => Some(ts.stretch((tile.width, tile.height)).into()),
                    (Sampling::Smooth, Some(s)) => natural().map(|(w, h)| {
                        ts.stretch((tile.width / s.width * w, tile.height / s.height * h)).into()
                    }),
                    (Sampling::Pixelated, _) => natural().map(Need::from),
                };
                (d.image, need)
            }
            _ => return,
        };
        if let Some(need) = need.filter(|n: &Need| n.size.0.is_finite() && n.size.1.is_finite()) {
            needs.entry(id).and_modify(|n| *n = n.and(need)).or_insert(need);
        }
    };
    let mut commands = Skipping::new(list, list.packed());
    while let Some(command) = commands.next(|c| !c.images) {
        match command {
            Command::PushTransform(n) => {
                stack.push(ts);
                if let Some(t) = list.transforms().get(n as usize) {
                    ts = ts.concat(t);
                }
            }
            Command::PopTransform => ts = stack.pop().unwrap_or(ts),
            Command::PushMask(n) => {
                for part in list.mask_parts(n) {
                    add(&ts, EVERYWHERE, &part.content);
                }
                groups.push(seen);
            }
            Command::PushOpacity(_) | Command::PushBlend(_) => groups.push(seen),
            Command::PushFilter(_) => {
                groups.push(seen);
                seen = EVERYWHERE;
            }
            Command::PopLayer => seen = groups.pop().unwrap_or(EVERYWHERE),
            Command::PushClipRect(_) | Command::PushClipRoundedRect(_) | Command::PushClipPath(_) => {
                clips.push(seen);
                let bounds = match command {
                    Command::PushClipRect(rect) => Some(ts.map_rect(&rect).round_out()),
                    Command::PushClipRoundedRect(n) => list.rounded_at(n).map(|r| ts.map_rect(&r.rect).round_out()),
                    Command::PushClipPath(n) => list.clip_paths().get(n as usize).map(|p| p.bounds(&ts)),
                    _ => None,
                };
                if let Some(b) = bounds {
                    seen = (seen.0.max(b.l as f32), seen.1.min(b.r as f32));
                }
            }
            Command::PopClip => seen = clips.pop().unwrap_or(EVERYWHERE),
            _ => add(&ts, seen, &command),
        }
    }
    needs
}

const EVERYWHERE: (f32, f32) = (f32::NEG_INFINITY, f32::INFINITY);

/// Where an image goes.
struct Placement {
    /// The destination box, snapped if it is upright.
    dest: Rect,
    /// The part of it that shows the image.
    area: Rect,
    /// The transform of both.
    ts: Affine,
    src: Rect,
    /// Box units per image pixel.
    scale: (f32, f32),
}

/// A size at least as large that has the proportions of a drawing, which might
/// not fill any other one. For parts of it that are stretched afterwards.
fn in_proportion(need: (f32, f32), size: (u32, u32)) -> (f32, f32) {
    let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
    let k = (need.0 / w).max(need.1 / h);
    (w * k, h * k)
}

impl Placement {
    fn new(ts: &Affine, d: &ImageDraw, (w, h): (u32, u32)) -> Option<Self> {
        let (w, h) = (w as f32, h as f32);
        let src = d.src.unwrap_or(Rect::new(0.0, 0.0, w, h));
        let (dest, _, ts) = device_box(ts, d.dest, CornerRadii::ZERO);
        if src.is_empty() || dest.is_empty() {
            return None;
        }
        // Parts of `dest` outside the image stay empty.
        let inside = Rect::from_edges(
            src.x.max(0.0),
            src.y.max(0.0),
            src.right().min(w),
            src.bottom().min(h),
        );
        if inside.is_empty() {
            return None;
        }
        let scale = (dest.width / src.width, dest.height / src.height);
        let area = Affine::translate(dest.x, dest.y)
            .concat(&Affine::scale(scale.0, scale.1))
            .concat(&Affine::translate(-src.x, -src.y))
            .map_rect(&inside);
        Some(Self {
            dest,
            area,
            ts,
            src,
            scale,
        })
    }

    /// The columns of an image `width` wide that are drawn between two device
    /// pixels, as parts of it.
    fn across(&self, width: u32, seen: (f32, f32)) -> (f32, f32) {
        let (mut from, mut to) = (self.src.x, self.src.right());
        if self.ts == Affine::IDENTITY {
            let at = |x: f32| self.src.x + (x - self.dest.x) / self.scale.0;
            (from, to) = (from.max(at(seen.0)), to.min(at(seen.1)));
        }
        (from / width as f32, to / width as f32)
    }

    /// Device pixels that the whole of a drawing covers.
    fn covers(&self, (w, h): (u32, u32)) -> (f32, f32) {
        self.ts.stretch((w as f32 * self.scale.0, h as f32 * self.scale.1))
    }
}

/// Device geometry of a box. In the usual case it is snapped to pixels and
/// needs no further transform.
fn device_box(ts: &Affine, rect: Rect, radii: CornerRadii) -> (Rect, CornerRadii, Affine) {
    if ts.is_scale_translate() {
        let device = ts.map_rect(&rect).snap().to_rect();
        (device, radii.scale(ts.a, ts.d), Affine::IDENTITY)
    } else {
        (rect, radii, *ts)
    }
}

/// The commands of a list without the chunks that a test picks.
pub(crate) struct Skipping<'a> {
    list: &'a DisplayList,
    commands: Commands<'a>,
    chunks: &'a [Chunk],
}

impl<'a> Skipping<'a> {
    pub(crate) fn new(list: &'a DisplayList, commands: Commands<'a>) -> Self {
        let chunks = list.chunks_from(commands.place());
        Self {
            list,
            commands,
            chunks,
        }
    }

    fn place(&self) -> u32 {
        self.commands.place()
    }

    #[inline]
    pub(crate) fn next(&mut self, mut skip: impl FnMut(&Chunk) -> bool) -> Option<Command> {
        while let Some((chunk, rest)) = self.chunks.split_first() {
            if chunk.start != self.commands.place() {
                break;
            }
            self.chunks = rest;
            if skip(chunk) {
                self.commands = self.list.packed_at(chunk.end);
            }
        }
        self.commands.next()
    }
}

/// How many pixels a filter spreads its input at a scale. Offsets may be
/// turned, so that they count in all directions.
pub(crate) fn filters_reach(filters: &[Filter], ts: &Affine) -> i32 {
    let scale = ts.reach();
    let one = |f: &Filter| (f.reach() * scale).min(MAX_SIGMA * 6.0).ceil() as i32;
    filters.iter().fold(0, |all, f| all.saturating_add(one(f)))
}

impl Painter<'_> {
    fn run(&mut self) {
        self.run_range::<false>(0..u32::MAX);
    }

    fn run_range<const PARTIAL: bool>(&mut self, range: std::ops::Range<u32>) {
        let list = self.list;
        let commands = if PARTIAL && range.start != 0 {
            list.packed_at(range.start)
        } else {
            list.packed()
        };
        let mut commands = Skipping::new(list, commands);
        while !PARTIAL || commands.place() < range.end {
            let Some(command) = commands.next(|chunk| self.misses(chunk)) else {
                break;
            };
            if PARTIAL && commands.place() > range.end {
                break;
            }
            match command {
                Command::PushClipRect(_) | Command::PushClipRoundedRect(_) | Command::PushClipPath(_) => self.apply_clip(command),
                Command::PopClip => self.pop_clip(),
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
                Command::PopLayer => self.pop_layer(),
                Command::PushOpacity(_)
                | Command::PushMask(_)
                | Command::PushFilter(_)
                | Command::PushBlend(_) => {
                    let start = commands.place();
                    let next = match command {
                        Command::PushOpacity(opacity) => self.push_opacity(start, opacity),
                        Command::PushMask(n) => self.push_mask(start, n),
                        Command::PushFilter(n) => self.push_filter(start, n),
                        Command::PushBlend(mode) => self.push_blend(start, mode),
                        _ => start,
                    };
                    if next != start {
                        commands = Skipping::new(list, list.packed_at(next));
                    }
                }
                _ => self.draw(&command),
            }
        }
        while !self.layers.is_empty() {
            self.pop_layer();
        }
    }

    /// Whether nothing of a chunk can be visible.
    fn misses(&self, chunk: &Chunk) -> bool {
        let area = chunk.area();
        chunk.draws == 0 || !self.ts.is_finite() || {
            // One pixel more than for a single command makes up for rounding.
            let area = self.ts.map_rect(&area).round_out().inflate(2);
            area.intersect(&self.clip.rect).is_empty()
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
                if let Some(r) = list.rounded_at(n) {
                    self.fill_box(r.rect, r.radii, color.fade(self.alpha));
                }
            }
            Command::Border(n) => {
                if let Some(b) = list.border_at(n) {
                    self.border(&b);
                }
            }
            Command::TextRun(n) => {
                if let Some((run, glyphs)) = list.text_at(n) {
                    self.text(&run, glyphs);
                }
            }
            Command::Image(n) => {
                if let Some(d) = list.images().get(n as usize) {
                    self.image(d);
                }
            }
            Command::LinearGradient(n) => {
                if let Some(g) = list.gradients().get(n as usize) {
                    let kind = GradientKind::Linear {
                        start: g.start,
                        end: g.end,
                    };
                    self.gradient(g.rect, &kind, false, None, list.stops(g));
                }
            }
            Command::Gradient(n) => {
                if let Some(g) = list.any_gradients().get(n as usize) {
                    let stops = list.gradient_stops(g);
                    self.gradient(g.area, &g.kind, g.repeating, g.tile.as_ref(), stops);
                }
            }
            Command::TiledImage(n) => {
                if let Some(d) = list.tiled_images().get(n as usize) {
                    self.tiled_image(d);
                }
            }
            Command::InsetShadow(n) => {
                if let Some(s) = list.inset_shadows().get(n as usize) {
                    self.inset_shadow(s);
                }
            }
            Command::Backdrop(n) => {
                if let Some(b) = list.backdrops().get(n as usize) {
                    self.backdrop(b);
                }
            }
            Command::List(n) => {
                if let Some(n) = list.nested_lists().get(n as usize) {
                    self.nested(n);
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

    /// Paints another list onto the same surface.
    fn nested(&mut self, n: &NestedList) {
        if self.depth >= MAX_NESTED {
            return;
        }
        let Some(spare) = Surface::new(IRect { l: 0, t: 0, r: 1, b: 1 }) else {
            return;
        };
        self.push_clip(n.clip, CornerRadii::ZERO);
        if !self.clip.rect.is_empty() {
            let mut surface = Some(std::mem::replace(&mut self.surface, spare));
            let (outer_fonts, outer_images) = (self.fonts, self.images);
            n.assets.with(outer_fonts, outer_images, &mut |fonts, images| {
                let Some(own) = surface.take() else { return };
                let ts = self.ts.concat(&Affine::translate(n.origin.x, n.origin.y));
                let mut painter = Painter {
                    list: &n.list,
                    images,
                    fonts,
                    surface: own,
                    clip: self.clip.clone(),
                    clips: Vec::new(),
                    ts,
                    transforms: Vec::new(),
                    layers: Vec::new(),
                    alpha: self.alpha,
                    scanner: std::mem::take(&mut self.scanner),
                    needs: image_needs(&n.list, images, ts),
                    beyond: if n.list.has_backdrops() { self.beyond } else { 0 },
                    blurred: self.blurred.take(),
                    depth: self.depth + 1,
                    budget: self.budget,
                };
                painter.run();
                self.budget = painter.budget;
                self.scanner = painter.scanner;
                self.blurred = painter.blurred;
                surface = Some(painter.surface);
            });
            if let Some(own) = surface {
                self.surface = own;
            }
        }
        self.pop_clip();
    }

    // --- Clips and groups ---

    fn apply_clip(&mut self, command: Command) {
        let list = self.list;
        match command {
            Command::PushClipRect(rect) => self.push_clip(rect, CornerRadii::ZERO),
            Command::PushClipRoundedRect(n) => match list.rounded_at(n) {
                Some(r) => self.push_clip(r.rect, r.radii),
                None => self.clips.push(self.clip.clone()),
            },
            Command::PushClipPath(n) => {
                self.clips.push(self.clip.clone());
                if let Some(p) = list.clip_paths().get(n as usize) {
                    self.clip_to_path(p);
                }
            }
            _ => {}
        }
    }

    fn push_clip(&mut self, rect: Rect, radii: CornerRadii) {
        self.clips.push(self.clip.clone());
        if rect.is_empty() || !self.ts.is_finite() {
            self.clip = Clip::new(IRect::EMPTY);
            return;
        }
        if self.ts.is_scale_translate() && radii.is_zero() {
            let snapped = self.ts.map_rect(&rect).snap();
            self.clip.rect = self.clip.rect.intersect(&snapped);
            return;
        }
        let (rect, radii, ts) = device_box(&self.ts, rect, radii);
        self.clip.rect = self.clip.rect.intersect(&ts.map_rect(&rect).round_out());
        self.begin(&ts);
        add_box(&mut self.scanner, &rect, &radii);
        self.clip_to_shape(Rule::NonZero);
    }

    /// Intersects the clip with the shape in the scanner.
    fn clip_to_shape(&mut self, rule: Rule) {
        let area = self.clip.rect;
        if area.is_empty() {
            return;
        }
        let mask = SpanMask::new(&mut self.scanner, &area, rule, self.clip.mask.as_deref());
        // Away from the corners the rectangle does it all.
        self.clip.mask = (!mask.is_solid(&area)).then(|| Rc::new(mask));
    }

    fn clip_to_path(&mut self, path: &ClipPath) {
        self.clip.rect = self.clip.rect.intersect(&path.bounds(&self.ts));
        let area = self.clip.rect;
        if area.is_empty() {
            return;
        }
        // Several parts are put together row by row.
        let points = path.parts.iter().map(|p| p.path.points.len() + 256);
        if !self.budget.lines(points.sum()) {
            self.clip = Clip::new(IRect::EMPTY);
            return;
        }
        let outer = self.clip.mask.as_deref();
        match path.mask(&mut self.scanner, &self.ts, &area, outer) {
            None => self.clip = Clip::new(IRect::EMPTY),
            Some(mask) => {
                self.clip.rect = area.intersect(&mask.bounds());
                let solid = self.clip.rect.is_empty() || mask.is_solid(&self.clip.rect);
                self.clip.mask = (!solid).then(|| Rc::new(mask));
            }
        }
    }

    fn pop_clip(&mut self) {
        if let Some(clip) = self.clips.pop() {
            self.clip = clip;
        }
    }

    /// Starts the group whose content begins at `start`. Returns the place of
    /// the next command to run.
    fn push_opacity(&mut self, start: u32, opacity: f32) -> u32 {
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
        if opacity == 0.0 || bounds.intersect(&self.clip.rect).is_empty() {
            return end;
        }
        let area = bounds.intersect(&self.clip.rect.inflate(self.beyond));
        // A single command cannot overlap itself visibly, so it needs no surface.
        if draws <= 1 {
            return fold(self);
        }
        if !self.begin_group(area, Effect::Opacity(opacity)) {
            return fold(self);
        }
        start
    }

    /// Like [`push_opacity`](Self::push_opacity), for a mask. What cannot be
    /// masked is not painted at all.
    fn push_mask(&mut self, start: u32, mask: u32) -> u32 {
        let (end, bounds, _) = self.measure_group(start);
        let mut covered = IRect::EMPTY;
        for part in self.list.mask_parts(mask) {
            if let Some(b) = self.list.bounds(&part.content).filter(|b| !b.is_empty()) {
                covered = covered.union(&self.ts.map_rect(&b).round_out().inflate(1));
            }
        }
        let area = bounds.intersect(&covered);
        let hidden = area.intersect(&self.clip.rect).is_empty();
        let area = area.intersect(&self.clip.rect.inflate(self.beyond));
        let skip = hidden || !self.ts.is_finite() || self.layers.len() >= MAX_LAYERS;
        if skip || !self.begin_group(area, Effect::Mask(mask, self.ts)) {
            return end;
        }
        start
    }

    /// Like [`push_opacity`](Self::push_opacity), for filters.
    fn push_filter(&mut self, start: u32, filters: u32) -> u32 {
        // First of all, as groups in groups would be measured again and again.
        if self.layers.len() >= MAX_LAYERS {
            return self.push_opacity(start, 1.0);
        }
        let steps = self.list.filters(filters);
        let (end, bounds, _) = self.measure_group(start);
        // The result, and what goes into the visible part of it.
        let reach = filters_reach(steps, &self.ts);
        let all = bounds.inflate(reach);
        if bounds.is_empty() || all.intersect(&self.clip.rect).is_empty() || !self.ts.is_finite() {
            return end;
        }
        let area = all.intersect(&self.clip.rect.inflate(reach.saturating_add(self.beyond)));
        if !self.begin_group(area, Effect::Filter(filters, self.ts)) {
            return self.push_opacity(start, 1.0);
        }
        start
    }

    /// Like [`push_opacity`](Self::push_opacity), for blending.
    fn push_blend(&mut self, start: u32, mode: BlendMode) -> u32 {
        if self.layers.len() >= MAX_LAYERS {
            return self.push_opacity(start, 1.0);
        }
        let (end, bounds, _) = self.measure_group(start);
        if bounds.intersect(&self.clip.rect).is_empty() {
            return end;
        }
        let area = bounds.intersect(&self.clip.rect.inflate(self.beyond));
        if !self.begin_group(area, Effect::Blend(mode)) {
            return self.push_opacity(start, 1.0);
        }
        start
    }

    /// Runs the content of a surface through filters.
    fn filter(&mut self, group: &mut Surface, filters: u32, ts: &Affine) {
        let (w, h) = (group.rect.width() as usize, group.rect.height() as usize);
        run_filters(group.pixels_mut(), w, h, self.list.filters(filters), ts);
    }

    /// Filters what is below a box.
    fn backdrop(&mut self, b: &Backdrop) {
        let shape = &b.shape;
        let steps = self.list.filters(b.filters);
        let reach = filters_reach(steps, &self.ts);
        let place = self.ts.map_rect(&shape.rect).snap();
        // Only cross groups opened for this box. A descendant still sees
        // the contents of its enclosing mask. Folded groups share a surface.
        let mut source = &self.surface;
        for layer in self.layers.iter().rev().take(usize::from(b.groups)) {
            if let Layer::Surface { parent, .. } = layer {
                source = parent;
            }
        }
        // Nothing from outside of the box gets in; its edges are repeated.
        let from = place
            .intersect(&self.clip.rect.inflate(reach))
            .intersect(&source.rect);
        if from.is_empty() || b.opacity <= 0.0 {
            return;
        }
        let framed = from.inflate(reach);
        let cost = filter_cost(steps).saturating_add(2);
        if pixels_in(&framed) > MAX_AREA || !self.budget.work(&framed, cost) {
            return;
        }
        let Some(part) = source.part(&from) else {
            return;
        };
        let Some(mut part) = (match reach {
            0 => Some(part),
            _ => {
                let framed = part.framed(reach);
                part.recycle();
                framed
            }
        }) else {
            return;
        };
        let ts = self.ts;
        self.filter(&mut part, b.filters, &ts);
        self.push_clip(shape.rect, shape.radii);
        let alpha = (b.opacity.min(1.0) * 255.0).round() as u8;
        self.surface.replace(&self.clip, &part, alpha);
        part.recycle();
        self.pop_clip();
    }

    /// Paints onto a new surface until the matching `PopLayer`.
    fn begin_group(&mut self, area: IRect, effect: Effect) -> bool {
        let size = pixels_in(&area);
        if size > MAX_AREA || self.budget.held + size > MAX_HELD {
            return false;
        }
        let cost = match effect {
            Effect::Filter(n, _) => filter_cost(self.list.filters(n)),
            Effect::Mask(n, _) => 4 * self.list.mask_parts(n).len() as u64,
            Effect::Opacity(_) | Effect::Blend(_) => 0,
        };
        if !self.budget.work(&area, cost.saturating_add(2)) {
            return false;
        }
        let Some(surface) = Surface::new(area) else {
            return false;
        };
        self.budget.held += size;
        let parent = std::mem::replace(&mut self.surface, surface);
        let clip = std::mem::replace(&mut self.clip, Clip::new(area));
        self.layers.push(Layer::Surface {
            parent,
            clip,
            clips: std::mem::take(&mut self.clips),
            alpha: std::mem::replace(&mut self.alpha, 1.0),
            effect,
        });
        true
    }

    /// Multiplies a group with a mask. Everything the mask does not cover
    /// becomes transparent.
    fn apply_mask(&mut self, group: &mut Surface, mask: u32, ts: Affine) {
        let area = group.rect;
        let outer = (
            std::mem::replace(&mut self.clip, Clip::new(area)),
            std::mem::replace(&mut self.ts, ts),
            std::mem::replace(&mut self.alpha, 1.0),
        );
        let mut cover = scratch::zeros(group.pixmap.data().len() / 4);
        let parts = self.list.mask_parts(mask);
        for (i, part) in parts.iter().enumerate().rev() {
            let Some(layer) = Surface::new(area) else {
                break;
            };
            let below = std::mem::replace(&mut self.surface, layer);
            self.draw(&part.content);
            let layer = std::mem::replace(&mut self.surface, below);
            let pixels = layer.pixmap.data().as_chunks::<4>().0;
            for (c, p) in cover.iter_mut().zip(pixels) {
                let v = match part.mode {
                    MaskMode::Alpha => p[3],
                    MaskMode::Luminance => luminance(p),
                };
                let both = div255(u32::from(*c) * u32::from(v));
                *c = match part.composite {
                    MaskComposite::Subtract => v - both,
                    MaskComposite::Intersect if i + 1 < parts.len() => both,
                    MaskComposite::Exclude => (v - both).saturating_add(*c - both),
                    _ => v + (*c - both),
                };
            }
            layer.recycle();
        }
        (self.clip, self.ts, self.alpha) = outer;
        let pixels = group.pixmap.data_mut().as_chunks_mut::<4>().0;
        for (p, c) in pixels.iter_mut().zip(cover.iter().copied()) {
            if c < 255 {
                *p = p.map(|v| div255(u32::from(v) * u32::from(c)));
            }
        }
        scratch::put(cover);
    }

    fn measure_group(&self, start: u32) -> (u32, IRect, usize) {
        self.list.group_bounds(self.ts, start)
    }
}

impl DisplayList {
    /// Finds the end of a group (the place after its `PopLayer`), the device
    /// area it can touch, and how many drawing commands it has.
    pub(crate) fn group_bounds(&self, mut ts: Affine, start: u32) -> (u32, IRect, usize) {
        let mut area = IRect::EMPTY;
        let mut draws = 0;
        // For each group inside, the area before it, and how far it spreads.
        let mut groups: Vec<(IRect, i32)> = Vec::new();
        let with = |(before, reach): (IRect, i32), area: IRect| match area.is_empty() {
            true => before,
            false => before.union(&area.inflate(reach)),
        };
        let mut stack = Vec::new();
        let mut commands = Skipping::new(self, self.packed_at(start));
        let nested = !self.nested_lists().is_empty();
        loop {
            // Upright boxes have the same bounds together as one by one.
            let command = commands.next(|chunk| {
                let known = ts.is_scale_translate() && ts.is_finite() && !(nested && chunk.images);
                if known && chunk.draws > 0 {
                    draws += usize::from(chunk.draws);
                    area = area.union(&ts.map_rect(&chunk.area()).round_out().inflate(1));
                }
                known
            });
            let Some(command) = command else { break };
            match command {
                Command::PushOpacity(_) | Command::PushMask(_) | Command::PushBlend(_) => {
                    // Blending must not see what is below the group, either.
                    let blends = matches!(command, Command::PushBlend(m) if m != BlendMode::Normal);
                    draws += usize::from(blends);
                    groups.push((std::mem::replace(&mut area, IRect::EMPTY), 0));
                }
                Command::PushFilter(n) => {
                    let reach = filters_reach(self.filters(n), &ts);
                    groups.push((std::mem::replace(&mut area, IRect::EMPTY), reach));
                }
                Command::PopLayer => match groups.pop() {
                    None => return (commands.place(), area, draws),
                    Some(group) => area = with(group, area),
                },
                Command::PushTransform(n) => {
                    stack.push(ts);
                    if let Some(t) = self.transforms().get(n as usize) {
                        ts = ts.concat(t);
                    }
                }
                Command::PopTransform => ts = stack.pop().unwrap_or(ts),
                _ => {
                    let Some(b) = self.bounds(&command) else {
                        continue;
                    };
                    // Another list may draw things on top of each other, and
                    // a backdrop must not see what is below the group.
                    let several = matches!(command, Command::List(_) | Command::Backdrop(_));
                    draws += if several { 2 } else { 1 };
                    if !b.is_empty() && ts.is_finite() {
                        area = area.union(&ts.map_rect(&b).round_out().inflate(1));
                    }
                }
            }
        }
        while let Some(group) = groups.pop() {
            area = with(group, area);
        }
        (commands.place(), area, draws)
    }
}

impl Painter<'_> {
    fn pop_layer(&mut self) {
        match self.layers.pop() {
            None => {}
            Some(Layer::Folded { alpha }) => self.alpha = alpha,
            Some(Layer::Surface {
                parent,
                clip,
                clips,
                alpha,
                effect,
            }) => {
                let mut group = std::mem::replace(&mut self.surface, parent);
                self.budget.held = self.budget.held.saturating_sub(pixels_in(&group.rect));
                self.clip = clip;
                self.clips = clips;
                self.alpha = alpha;
                let opacity = match effect {
                    Effect::Opacity(o) => o,
                    Effect::Mask(mask, ts) => {
                        self.apply_mask(&mut group, mask, ts);
                        1.0
                    }
                    Effect::Filter(filters, ts) => {
                        self.filter(&mut group, filters, &ts);
                        1.0
                    }
                    Effect::Blend(BlendMode::Normal) => 1.0,
                    Effect::Blend(mode) => {
                        let alpha = (alpha * 255.0).round() as u8;
                        self.surface.mix(&self.clip, &group, alpha, mode);
                        group.recycle();
                        return;
                    }
                };
                self.surface.blit(
                    &self.clip,
                    group.pixmap.data(),
                    &group.rect,
                    &group.rect,
                    (opacity * alpha * 255.0).round() as u8,
                );
                group.recycle();
            }
        }
    }

    // --- Shapes ---

    /// Starts a shape under the current clip.
    fn begin(&mut self, ts: &Affine) {
        let area = self.clip.rect.intersect(&self.surface.rect);
        self.scanner.begin(ts, &area);
    }

    /// Fills the shape in the scanner.
    fn fill_shape(&mut self, rule: Rule, shade: &mut impl crate::canvas::Shade) {
        let area = self.clip.rect.intersect(&self.surface.rect);
        let (surface, clip) = (&mut self.surface, &self.clip);
        self.scanner.scan(&area, rule, |y, l, r, cover| {
            surface.span(clip, (y, l, r), cover, shade);
        });
    }

    fn fill_box(&mut self, rect: Rect, radii: CornerRadii, color: Color) {
        let Some(color) = visible(color) else {
            return;
        };
        let (rect, radii, ts) = device_box(&self.ts, rect, radii);
        self.shade_box(&rect, &radii, &ts, &mut Solid(color));
    }

    /// Fills a box from [`device_box`].
    fn shade_box(
        &mut self,
        rect: &Rect,
        radii: &CornerRadii,
        ts: &Affine,
        shade: &mut impl crate::canvas::Shade,
    ) {
        if *ts == Affine::IDENTITY && radii.is_zero() {
            return self.surface.fill(&self.clip, &rect.snap(), shade);
        }
        self.begin(ts);
        add_box(&mut self.scanner, rect, radii);
        self.fill_shape(Rule::NonZero, shade);
    }

    fn fill_path(&mut self, path: &Path, color: Color, ts: &Affine) {
        if let Some(color) = visible(color) {
            self.begin(ts);
            self.scanner.add_path(path);
            self.fill_shape(Rule::NonZero, &mut Solid(color));
        }
    }

    fn stroke(&mut self, path: &Path, stroke: &Stroke, color: Color, ts: &Affine) {
        // Corners reach out by the miter limit at most.
        let (b, around) = (path.bounds(), stroke.width * stroke.miter_limit.max(2.0));
        let b = Rect::from_edges(b.left(), b.top(), b.right(), b.bottom()).inflate(around);
        if ts.map_rect(&b).round_out().inflate(1).intersect(&self.clip.rect).is_empty() {
            return;
        }
        let scale = ts.mean_scale().max(1e-3);
        let dashed = match &stroke.dash {
            Some(dash) if self.budget.lines > 0 => match path.dash(dash, scale) {
                Some(p) if self.budget.lines(p.len()) => p,
                Some(_) => path.clone(),
                None => return,
            },
            _ => path.clone(),
        };
        if let Some(outline) = dashed.stroke(stroke, scale) {
            self.fill_path(&outline, color, ts);
        }
    }

    fn gradient(
        &mut self,
        area: Rect,
        kind: &GradientKind,
        repeating: bool,
        tiling: Option<&Tiling>,
        stops: &[GradientStop],
    ) {
        let tile = match tiling {
            Some(t) => match periods(t) {
                Some(p) => Some(p),
                None => return,
            },
            None => None,
        };
        let shade = GradientShade::new(kind, stops, repeating, &self.ts, tile, self.alpha);
        if let Some(mut shade) = shade {
            let (rect, radii, ts) = device_box(&self.ts, area, CornerRadii::ZERO);
            if !rect.is_empty() {
                self.shade_box(&rect, &radii, &ts, &mut shade);
            }
        }
    }

    // --- Images ---

    fn image(&mut self, d: &ImageDraw) {
        let Some(size) = self.images.natural(d.image) else {
            return;
        };
        let Some(place) = Placement::new(&self.ts, d, size) else {
            return;
        };
        let images = self.images;
        if images.is_vector(d.image) {
            let part = d.src.is_some();
            let even = !part || (place.scale.0 / place.scale.1 - 1.0).abs() < 1e-3;
            if place.ts == Affine::IDENTITY && even {
                return self.drawing(d.image, &place, size);
            }
            let mut need = place.covers(size);
            if part {
                need = in_proportion(need, size);
            }
            let request = Self::bounded_drawing(images, need);
            if let Some(p) = images.drawing(d.image, request) {
                self.placed(&p, &place, size, Sampling::Smooth);
            }
            return;
        }
        let need = self.needs.get(&d.image).copied().unwrap_or_else(|| d.need(&self.ts, size).into());
        if let Some(p) = images.pixels(d.image, need) {
            self.placed(&p, &place, size, d.sampling);
        }
    }

    /// Draws `pixels`, a version of an image of size `size`, in its place.
    fn placed(&mut self, pixels: &Pixels, place: &Placement, size: (u32, u32), sampling: Sampling) {
        let (left, all) = pixels.cut.unwrap_or((0, pixels.width));
        let Some(pixels) = pixels.view() else {
            return;
        };
        let smooth = sampling == Sampling::Smooth;
        let axis = |dest: f32, length: f32, src: (f32, f32), scale: f32, of: u32, have: u32| {
            let shrink = f64::from(have) / f64::from(of);
            let (low, high) = (f64::from(src.0) * shrink, f64::from(src.1) * shrink);
            let last = have.max(1) - 1;
            let low = (low.floor().max(0.0) as u32).min(last);
            Axis {
                period: Period {
                    origin: f64::from(dest),
                    size: f64::from(length),
                    step: None,
                },
                start: f64::from(src.0) * shrink,
                scale: shrink / f64::from(scale),
                low,
                high: (high.ceil().max(1.0) as u32 - 1).clamp(low, last),
                smooth,
            }
        };
        let (dest, src) = (&place.dest, &place.src);
        let mut x = axis(
            dest.x,
            dest.width,
            (src.x, src.right()),
            place.scale.0,
            size.0,
            all,
        );
        if left > 0 || all > pixels.width() {
            let last = pixels.width().max(1) - 1;
            x.start -= f64::from(left);
            x.low = x.low.saturating_sub(left).min(last);
            x.high = x.high.saturating_sub(left).clamp(x.low, last);
        }
        let y = axis(
            dest.y,
            dest.height,
            (src.y, src.bottom()),
            place.scale.1,
            size.1,
            pixels.height(),
        );
        self.sampled(pixels, x, y, &place.area, &place.ts);
    }

    /// Fills `area` with sampled pixels.
    fn sampled(&mut self, pixels: PixmapRef, x: Axis, y: Axis, area: &Rect, ts: &Affine) {
        let alpha = (self.alpha * 255.0).round() as u8;
        if alpha == 0 {
            return;
        }
        if *ts == Affine::IDENTITY {
            let area = area
                .snap()
                .intersect(&self.clip.rect)
                .intersect(&self.surface.rect);
            if !area.is_empty() {
                let mut shade = ImageShade::upright(pixels, x, y, area.l, area.r);
                self.surface
                    .fill_faded(&self.clip, &area, alpha, &mut shade);
            }
        } else if let Some(map) = Map::inverse(ts) {
            self.begin(ts);
            add_box(&mut self.scanner, area, &CornerRadii::ZERO);
            // The edge pixels of a rotated image are centred outside of it.
            let grow = |mut a: Axis| {
                let pad = 2.0 / f64::from(ts.mean_scale().max(1e-6));
                if a.period.step.is_none() {
                    a.period.origin -= pad;
                    a.period.size += 2.0 * pad;
                    a.start -= pad * a.scale;
                }
                a
            };
            let mut shade = ImageShade::mapped(pixels, grow(x), grow(y), map);
            let clip_area = self.clip.rect.intersect(&self.surface.rect);
            let (surface, clip) = (&mut self.surface, &self.clip);
            self.scanner
                .scan(&clip_area, Rule::NonZero, |y, l, r, cover| {
                    surface.span(clip, (y, l, r), crate::scan::mul(cover, alpha), &mut shade);
                });
        }
    }

    /// Draws an SVG document pixel by pixel, in pieces that are made when they
    /// are visible.
    fn drawing(&mut self, id: ImageId, place: &Placement, (w, h): (u32, u32)) {
        let alpha = (self.alpha * 255.0).round() as u8;
        let left = place.dest.x - place.src.x * place.scale.0;
        let top = place.dest.y - place.src.y * place.scale.1;
        let limit = place.area.snap();
        let seen = limit
            .intersect(&self.clip.rect)
            .intersect(&self.surface.rect);
        let near = |v: f32| v.is_finite() && v.abs() < 1e9;
        if seen.is_empty() || !near(left) || !near(top) {
            return;
        }
        let (x, y) = (left.floor(), top.floor());
        let size = (w as f32 * place.scale.0, h as f32 * place.scale.1);
        let piece = PIECE as i32;
        let index = |v: i32, start: f32| ((v - start as i32).max(0) / piece) as u32;
        for row in index(seen.t, y)..=index(seen.b - 1, y) {
            for column in index(seen.l, x)..=index(seen.r - 1, x) {
                let request = Request::piece(size, (left - x, top - y), column, row);
                let (l, t) = (
                    x as i32 + column as i32 * piece,
                    y as i32 + row as i32 * piece,
                );
                let Some(pixels) = self.images.drawing(id, request) else {
                    continue;
                };
                let area = IRect {
                    l,
                    t,
                    r: l + pixels.width as i32,
                    b: t + pixels.height as i32,
                };
                self.surface
                    .blit(&self.clip, &pixels.data, &area, &limit, alpha);
            }
        }
    }

    /// The whole of an SVG document for further scaling, not larger than a
    /// quarter of the image budget.
    fn bounded_drawing(images: &dyn Images, (w, h): (f32, f32)) -> Request {
        const SIDE: f32 = 4096.0;
        let (w, h) = (w.max(1.0), h.max(1.0));
        let most = (images.budget() / 16).max(1 << 16) as f32;
        let shrink = (most / w / h).sqrt().min(SIDE / w).min(SIDE / h).min(1.0);
        let side = |v: f32| (v * shrink).ceil().clamp(1.0, SIDE) as u32;
        Request::whole(side(w), side(h))
    }

    fn tiled_image(&mut self, d: &TiledImage) {
        let t = &d.tiling;
        let (Some(size), Some(_)) = (self.images.natural(d.image), periods(t)) else {
            return;
        };
        if !(t.repeat_x || t.repeat_y) {
            // A single image, cut off at the area.
            self.push_clip(d.area, CornerRadii::ZERO);
            self.image(&ImageDraw {
                image: d.image,
                dest: t.tile,
                src: d.src,
                sampling: d.sampling,
            });
            return self.pop_clip();
        }
        let upright = self.ts.is_scale_translate();
        let (sx, sy) = (self.ts.a.hypot(self.ts.b), self.ts.c.hypot(self.ts.d));
        // Upright tiles are laid out in device pixels, sheared ones in their own.
        let tiling = if upright {
            Tiling {
                tile: self.ts.map_rect(&t.tile),
                spacing: Point::new(t.spacing.x * sx, t.spacing.y * sy),
                ..*t
            }
        } else {
            *t
        };
        let Some([px, py]) = periods(&tiling) else {
            return;
        };
        let (area, _, ts) = device_box(&self.ts, d.area, CornerRadii::ZERO);
        let smooth = d.sampling == Sampling::Smooth;
        let (width, height) = (size.0 as f32, size.1 as f32);
        let whole = Rect::new(0.0, 0.0, width, height);
        let src = match d.src {
            None => whole,
            Some(s) if !s.is_empty() && [s.x, s.y, s.width, s.height].iter().all(|v| v.is_finite()) => s,
            Some(_) => return,
        };
        let tile = (t.tile.width * sx, t.tile.height * sy);
        let need = match d.src {
            None => tile,
            Some(s) => (tile.0 / s.width * width, tile.1 / s.height * height),
        };
        let images = self.images;
        let known = self.needs.get(&d.image).copied();
        let mut paint = |pixels: Option<Shared<Pixels>>| {
            let Some(pixels) = pixels.as_ref().and_then(|p| p.view()) else {
                return;
            };
            let axis = |period: Period, have: u32, of: u32, (from, long): (f32, f32)| {
                let last = have.max(1) - 1;
                if d.src.is_none() {
                    let scale = f64::from(have) / period.size;
                    return Axis { period, start: 0.0, scale, low: 0, high: last, smooth };
                }
                let shrink = f64::from(have) / f64::from(of);
                let (start, long) = (f64::from(from) * shrink, f64::from(long) * shrink);
                let low = (start.floor().max(0.0) as u32).min(last);
                Axis {
                    period,
                    start,
                    scale: long / period.size,
                    low,
                    // Not the next pixel because of rounding.
                    high: ((start + long - 1e-3).ceil().max(1.0) as u32 - 1).clamp(low, last),
                    smooth,
                }
            };
            let x = axis(px, pixels.width(), size.0, (src.x, src.width));
            let y = axis(py, pixels.height(), size.1, (src.y, src.height));
            self.sampled(pixels, x, y, &area, &ts);
        };
        if images.is_vector(d.image) {
            // Less than a pixel more than needed still counts as exact.
            let near = |v: f32| {
                if (v - v.round()).abs() < 1e-3 {
                    v.round()
                } else {
                    v
                }
            };
            let mut need = (near(need.0), near(need.1));
            if d.src.is_some() {
                need = in_proportion(need, size);
            }
            let request = Self::bounded_drawing(images, need);
            paint(images.drawing(d.image, request));
        } else {
            let need = known.unwrap_or(Need::from(match smooth {
                true => need,
                false => (size.0 as f32, size.1 as f32),
            }));
            paint(images.pixels(d.image, need));
        }
    }

    // --- Shadows ---

    /// The blurred mask of a box, if it is not empty.
    fn blurred(
        &mut self,
        rect: &Rect,
        radii: &CornerRadii,
        ts: &Affine,
        blur: f32,
    ) -> Option<Rc<Blurred>> {
        let spreads = self.ts.spreads();
        let boxes = [spreads.0, spreads.1].map(|k| blur_boxes((blur.max(0.0) / 2.0 * k).min(MAX_SIGMA)));
        let reach = boxes.map(|b| b.iter().map(|b| b.0.max(b.1) as i32).sum::<i32>());
        let grown = |r: &IRect| IRect {
            l: r.l.saturating_sub(reach[0]),
            t: r.t.saturating_sub(reach[1]),
            r: r.r.saturating_add(reach[0]),
            b: r.b.saturating_add(reach[1]),
        };
        if rect.is_empty() {
            return None;
        }
        let bounds = ts.map_rect(rect).round_out();
        if *ts != Affine::IDENTITY {
            // Pixels outside the clip still blur into it, up to `reach` away.
            let seen = grown(&self.clip.rect.intersect(&self.surface.rect));
            let area = grown(&bounds).intersect(&seen);
            if pixels_in(&area) > MAX_AREA || !self.budget.work(&area, SHADOW_COST) {
                return None;
            }
            let data = blurred_box(&mut self.scanner, &area, rect, radii, ts, &boxes)?;
            return Some(Rc::new(Blurred {
                data,
                area,
                cut: None,
            }));
        }
        // Between the corners all rows and columns are the same, so only one
        // of each is made.
        let radii = radii.fit(rect);
        let corners = radii.corners();
        let most = |a: f32, b: f32| a.max(b).ceil() as i32;
        let split = |size: u32, start: i32, end: i32, reach: i32| {
            let keep = i64::from(start) + i64::from(end) + 2 * i64::from(reach) + 1;
            (start + reach, (i64::from(size) - keep).max(0) as i32)
        };
        let (middle_x, extra_x) = split(
            bounds.width(),
            most(corners[0].0, corners[3].0),
            most(corners[1].0, corners[2].0),
            reach[0],
        );
        let (middle_y, extra_y) = split(
            bounds.height(),
            most(corners[0].1, corners[1].1),
            most(corners[3].1, corners[2].1),
            reach[1],
        );
        let (w, h) = (
            bounds.width() as i32 - extra_x,
            bounds.height() as i32 - extra_y,
        );
        let key = BlurKey {
            size: (w, h),
            radii,
            boxes,
        };
        let small = IRect {
            l: 0,
            t: 0,
            r: w,
            b: h,
        };
        let area = grown(&small);
        let known = self.blurred.as_ref().filter(|b| b.0 == key);
        let fits = known.is_some() || (pixels_in(&area) <= MAX_AREA && self.budget.work(&area, SHADOW_COST));
        if !fits {
            return None;
        }
        let data = match known {
            Some((_, b)) => b.data.clone(),
            None => blurred_box(
                &mut self.scanner,
                &area,
                &small.to_rect(),
                &radii,
                ts,
                &boxes,
            )?,
        };
        let out = Rc::new(Blurred {
            data,
            area,
            cut: Some(Cut {
                origin: (bounds.l, bounds.t),
                middle: (middle_x, middle_y),
                extra: (extra_x, extra_y),
            }),
        });
        self.blurred = Some((key, out.clone()));
        Some(out)
    }

    fn shadow(&mut self, s: &BoxShadow) {
        let Some(color) = shadow_color(s, self.alpha) else {
            return;
        };
        let grown = s.rect.inflate(s.spread);
        let cast = Rect::new(
            grown.x + s.offset.x,
            grown.y + s.offset.y,
            grown.width,
            grown.height,
        );
        let radii = grow_radii(&s.radii.fit(&s.rect), s.spread);
        let (cast, radii, ts) = device_box(&self.ts, cast, radii);
        let Some(mask) = self.blurred(&cast, &radii, &ts, s.blur) else {
            return;
        };
        let area = mask
            .bounds()
            .intersect(&self.clip.rect)
            .intersect(&self.surface.rect);
        if area.is_empty() {
            return;
        }
        let (hole, radii, ts) = device_box(&self.ts, s.rect, s.radii);
        self.scanner.begin(&ts, &area);
        add_box(&mut self.scanner, &hole, &radii);
        let hole = SpanMask::new(&mut self.scanner, &area, Rule::NonZero, None);
        for y in area.t..area.b {
            let mut paint = |l: i32, r: i32, scale: u8| {
                if l < r && scale > 0 {
                    self.surface
                        .coverage_span(&self.clip, (y, l, r), color, scale, |x, out| {
                            mask.row(x, y, out);
                        });
                }
            };
            let mut at = area.l;
            for s in hole.row(y) {
                paint(at, s.l, 255);
                paint(s.l, s.r, 255 - s.cover);
                at = s.r;
            }
            paint(at, area.r, 255);
        }
    }

    fn inset_shadow(&mut self, s: &BoxShadow) {
        let Some(color) = shadow_color(s, self.alpha) else {
            return;
        };
        let shrunk = s.rect.inflate(-s.spread);
        let gap = Rect::new(
            shrunk.x + s.offset.x,
            shrunk.y + s.offset.y,
            shrunk.width,
            shrunk.height,
        );
        let radii = grow_radii(&s.radii.fit(&s.rect), -s.spread);
        let (gap, radii, ts) = device_box(&self.ts, gap, radii);
        // Without a gap the shadow covers the whole box.
        let mask = self.blurred(&gap, &radii, &ts, s.blur);
        if self.budget.work == 0 {
            return;
        }
        let (frame, radii, ts) = device_box(&self.ts, s.rect, s.radii);
        self.begin(&ts);
        add_box(&mut self.scanner, &frame, &radii);
        let area = self.clip.rect.intersect(&self.surface.rect);
        let (surface, clip) = (&mut self.surface, &self.clip);
        self.scanner.scan(&area, Rule::NonZero, |y, l, r, cover| {
            surface.coverage_span(clip, (y, l, r), color, cover, |x, out| {
                match &mask {
                    Some(m) => m.row(x, y, out),
                    None => out.fill(0),
                }
                for v in out {
                    *v = 255 - *v;
                }
            });
        });
    }

    // --- Borders ---

    fn border(&mut self, b: &Border) {
        let (rect, radii, ts) = device_box(&self.ts, b.rect, b.radii);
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
            return self.fill_ring(&rect, &radii, &sides, 0, &ts);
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
                if radii.is_zero() {
                    self.dashed_side(&rect, i, &side, &ts);
                } else {
                    self.dashed_curve(&rect, &radii, &sides, i, &ts);
                }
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
                self.begin(&ts);
                for j in (i..4).filter(|j| alike[*j]) {
                    for band in bands(&sides[j]) {
                        add_polygon(&mut self.scanner, &side_quad(&rect, &sides, j, band));
                    }
                }
                self.fill_shape(Rule::NonZero, &mut Solid(side.color.premultiplied()));
            } else {
                // The ring, limited to the wedges of these sides.
                self.clips.push(self.clip.clone());
                self.clip_to_sides(&rect, &sides, alike, &ts);
                self.fill_ring(&rect, &radii, &sides, i, &ts);
                self.pop_clip();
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

    /// A dashed or dotted side of a rounded border. It runs along the middle
    /// of the border, from the middle of one corner to that of the next.
    fn dashed_curve(
        &mut self,
        rect: &Rect,
        radii: &CornerRadii,
        sides: &[BorderSide; 4],
        i: usize,
        ts: &Affine,
    ) {
        let (middle, middle_radii) = inset(rect, radii, sides, 0.5);
        let side = &sides[i];
        if middle.is_empty() {
            return self.dashed_side(rect, i, side, ts);
        }
        let arcs = box_arcs(&middle, &middle_radii);
        let (first, last) = (arcs[i].split().1, arcs[(i + 1) % 4].split().0);
        let mut path = PathBuilder::new();
        path.move_to(first.from.0, first.from.1);
        Outline::cubic_to(&mut path, first.a, first.b, first.to);
        path.line_to(last.from.0, last.from.1);
        Outline::cubic_to(&mut path, last.a, last.b, last.to);
        let line = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).hypot(a.1 - b.1);
        // An eighth of a circle is this much longer than its chord.
        let arc = |a: &Arc| line(a.from, a.to) * 1.026;
        let length = line(first.to, last.from) + arc(&first) + arc(&last);
        let (Some(path), Some(stroke)) = (path.finish(), dash_stroke(side, length, false)) else {
            return;
        };
        self.clips.push(self.clip.clone());
        let mut which = [false; 4];
        which[i] = true;
        self.clip_to_sides(rect, sides, which, ts);
        // Next to a thinner side the border tapers off.
        self.begin(ts);
        add_ring(&mut self.scanner, rect, radii, sides, (0.0, 1.0));
        self.clip_to_shape(Rule::EvenOdd);
        self.stroke(&path, &stroke, side.color, ts);
        self.pop_clip();
    }

    /// Limits the clip to the parts of a border that belong to some sides.
    fn clip_to_sides(
        &mut self,
        rect: &Rect,
        sides: &[BorderSide; 4],
        which: [bool; 4],
        ts: &Affine,
    ) {
        self.begin(ts);
        for i in (0..4).filter(|i| which[*i]) {
            add_polygon(&mut self.scanner, &side_wedge(rect, sides, i));
        }
        let bounds = ts.map_rect(rect).round_out();
        self.clip.rect = self.clip.rect.intersect(&bounds);
        self.clip_to_shape(Rule::NonZero);
    }

    /// Fills a border all around in the style and colour of side `i`.
    fn fill_ring(
        &mut self,
        rect: &Rect,
        radii: &CornerRadii,
        sides: &[BorderSide; 4],
        i: usize,
        ts: &Affine,
    ) {
        let mut color = Solid(sides[i].color.premultiplied());
        for band in bands(&sides[i]) {
            self.begin(ts);
            add_ring(&mut self.scanner, rect, radii, sides, band);
            self.fill_shape(Rule::EvenOdd, &mut color);
        }
    }

    // --- Text ---

    fn text(&mut self, run: &TextRun, glyphs: Glyphs) {
        if !(run.size > 0.0 && run.size.is_finite()) {
            return;
        }
        let list = self.list;
        let decoration = list.decoration(run);
        if let Some(d) = decoration {
            self.decorate(run, d, DecorationLines::UNDERLINE, &glyphs);
            self.decorate(run, d, DecorationLines::OVERLINE, &glyphs);
        }
        let color = run.color.fade(self.alpha);
        if run.stroke > 0.0 {
            self.outlines(run, &glyphs, color);
        } else if color.a > 0 {
            let ts = self.ts;
            let upright = ts.is_scale_translate() && ts.a == ts.d;
            let ppem = run.size * ts.a;
            for g in glyphs.clone() {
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
            self.decorate(run, d, DecorationLines::LINE_THROUGH, &glyphs);
        }
    }

    fn cached_glyph(&mut self, run: &TextRun, glyph: u16, at: Point, ppem: f32, color: Color) {
        if let Some((key, x, y)) = self.key(run, glyph, at, ppem, 0.0) {
            let fonts = self.fonts;
            fonts.glyph(key, &mut |image| self.blit_glyph(image, x, y, color));
        }
    }

    /// The image of a glyph and the pixel that it belongs to, unless that is
    /// too far from what can be seen, more than `room` out of reach.
    #[inline]
    fn key(&self, run: &TextRun, glyph: u16, at: Point, ppem: f32, room: f32) -> Option<(GlyphKey, i32, i32)> {
        let reach = ppem * 4.0 + room;
        let c = self.clip.rect;
        if at.x + reach < c.l as f32 || at.x - reach > c.r as f32 {
            return None;
        }
        // Quarter-pixel steps across; the baseline sits on whole pixels.
        let steps = f32::from(SUBPIXELS);
        let x = (at.x * steps).round() as i64;
        let key = GlyphKey {
            font: run.font.0,
            ppem_bits: ppem.to_bits(),
            glyph,
            subpixel: x.rem_euclid(i64::from(SUBPIXELS)) as u8,
        };
        let x = x.div_euclid(i64::from(SUBPIXELS)) as i32;
        Some((key, x, at.y.round() as i32))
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
            self.surface
                .blit(&self.clip, &image.data, &area, &area, color.a);
        } else {
            let color = color.premultiplied();
            self.surface
                .blit_coverage(&self.clip, &image.data, &area, color);
        }
    }

    /// Draws a glyph that is too large to cache, or rotated or skewed.
    fn large_glyph(&mut self, run: &TextRun, glyph: u16, at: Point, color: Color) {
        // As for the others, see `key`.
        let around = Rect::new(at.x, at.y, 0.0, 0.0).inflate(run.size * 4.0);
        let seen = self.ts.map_rect(&around).round_out().intersect(&self.clip.rect);
        if seen.is_empty() || self.budget.lines == 0 {
            return;
        }
        let place = self.ts.concat(&Affine::translate(at.x, at.y));
        let fonts = self.fonts;
        let Some(font) = fonts.face(run.font) else {
            return;
        };
        if !font.has_bitmap(glyph) {
            // The curves are exact at any scale, so the CSS size will do.
            let path = font.glyph_path(glyph, run.size);
            if let Some(path) = path.filter(|p| self.budget.lines(p.len())) {
                self.fill_path(&path, color, &place);
            }
            return;
        }
        let ppem = (run.size * self.ts.mean_scale()).clamp(1.0, MAX_CACHED_PPEM);
        let key = GlyphKey {
            font: run.font.0,
            ppem_bits: ppem.to_bits(),
            glyph,
            subpixel: 0,
        };
        fonts.glyph(key, &mut |image| {
            self.scaled_glyph(image, run.size / ppem, &place, color);
        });
    }

    /// Draws a glyph image scaled by `k` through a transform.
    fn scaled_glyph(&mut self, image: &GlyphImage, k: f32, place: &Affine, color: Color) {
        let Some(pixels) = PixmapRef::from_bytes(&image.data, image.width, image.height) else {
            return;
        };
        let map = place
            .concat(&Affine::scale(k, k))
            .concat(&Affine::translate(image.left as f32, image.top as f32));
        let area = Rect::new(0.0, 0.0, image.width as f32, image.height as f32);
        let axis = |have: u32| Axis {
            period: Period {
                origin: 0.0,
                size: f64::from(have),
                step: None,
            },
            start: 0.0,
            scale: 1.0,
            low: 0,
            high: have.max(1) - 1,
            smooth: true,
        };
        let alpha = std::mem::replace(&mut self.alpha, f32::from(color.a) / 255.0);
        self.sampled(pixels, axis(image.width), axis(image.height), &area, &map);
        self.alpha = alpha;
    }
}

/// What filters cost for each pixel, where 1 is about a nanosecond.
pub(crate) fn filter_cost(filters: &[Filter]) -> u64 {
    let one = |f: &Filter| match f {
        Filter::Blur(_) => 16,
        Filter::DropShadow { .. } => 8,
        _ => 2,
    };
    filters.iter().map(one).fold(0, u64::saturating_add)
}

/// Runs `w` x `h` pixels through filters, whose lengths are mapped by `ts`.
pub(crate) fn run_filters(pixels: &mut [[u8; 4]], w: usize, h: usize, filters: &[Filter], ts: &Affine) {
    let (across, down) = ts.spreads();
    let soft = |sigma: f32| [across, down].map(|k| blur_boxes((sigma.max(0.0) * k).min(MAX_SIGMA)));
    for f in filters {
        if let Some(m) = f.matrix() {
            m.apply(pixels);
            continue;
        }
        match *f {
            Filter::Blur(sigma) => {
                blur_pixels(pixels, w, h, &soft(sigma));
            }
            Filter::DropShadow {
                offset,
                sigma,
                color,
            } => {
                let mut cover = scratch::zeros(pixels.len());
                cover.iter_mut().zip(pixels.iter()).for_each(|(c, p)| *c = p[3]);
                blur_unevenly(&mut cover, w, h, &soft(sigma));
                let Some(color) = visible(color) else {
                    continue;
                };
                let to = |v: f32| v.clamp(-1e6, 1e6).round() as i64;
                let dx = to(ts.a * offset.x + ts.c * offset.y);
                let dy = to(ts.b * offset.x + ts.d * offset.y);
                for (i, p) in pixels.iter_mut().enumerate() {
                    if p[3] == 255 {
                        continue;
                    }
                    let (x, y) = ((i % w) as i64 - dx, (i / w) as i64 - dy);
                    if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                        continue;
                    }
                    let c = u32::from(cover[y as usize * w + x as usize]);
                    if c > 0 {
                        // The shadow goes below what is there.
                        let mut below = color.map(|v| div255(u32::from(v) * c));
                        crate::canvas::blend(&mut below, *p, 255);
                        *p = below;
                    }
                }
                scratch::put(cover);
            }
            _ => {}
        }
    }
}

/// Brightness of a premultiplied pixel, times its alpha.
fn luminance(p: &[u8; 4]) -> u8 {
    let [r, g, b] = [p[0], p[1], p[2]].map(u32::from);
    ((r * 13933 + g * 46871 + b * 4732 + (1 << 15)) >> 16) as u8
}

/// Turns tiles into periods, or `None` if they are empty.
fn periods(t: &Tiling) -> Option<[Period; 2]> {
    if t.tile.is_empty() {
        return None;
    }
    let axis = |origin: f32, size: f32, repeat: bool, gap: f32| {
        let step = f64::from(size) + f64::from(if gap > 0.0 { gap } else { 0.0 });
        Period {
            origin: f64::from(origin),
            size: f64::from(size),
            step: (repeat && step.is_finite()).then_some(step),
        }
    };
    Some([
        axis(t.tile.x, t.tile.width, t.repeat_x, t.spacing.x),
        axis(t.tile.y, t.tile.height, t.repeat_y, t.spacing.y),
    ])
}

fn box_path(rect: Rect, radii: CornerRadii) -> Option<Path> {
    let mut path = PathBuilder::new();
    add_box(&mut path, &rect, &radii);
    path.finish()
}

/// The colour of a shadow, or `None` if there is nothing to draw.
fn shadow_color(s: &BoxShadow, alpha: f32) -> Option<[u8; 4]> {
    let finite = [s.spread, s.offset.x, s.offset.y]
        .iter()
        .all(|v| v.is_finite());
    visible(s.color.fade(alpha)).filter(|_| finite)
}

/// Radii of a box after moving its edges out by `d`. Sharp corners stay sharp.
fn grow_radii(radii: &CornerRadii, d: f32) -> CornerRadii {
    radii.map(|_, (x, y)| {
        if x > 0.0 && y > 0.0 {
            ((x + d).max(0.0), (y + d).max(0.0))
        } else {
            (0.0, 0.0)
        }
    })
}

/// What a mask made by [`Painter::blurred`] depends on.
#[derive(PartialEq)]
struct BlurKey {
    size: (i32, i32),
    radii: CornerRadii,
    /// Across and down.
    boxes: [[(usize, usize); 3]; 2],
}

/// The coverage of a blurred box.
struct Blurred {
    data: Rc<[u8]>,
    /// The pixels in `data`: device pixels or, with `cut`, those of a smaller
    /// box at the origin.
    area: IRect,
    cut: Option<Cut>,
}

/// How a smaller box stands in for the real one.
struct Cut {
    /// Top left of the real box.
    origin: (i32, i32),
    /// The column and row to repeat, counted from there.
    middle: (i32, i32),
    /// How often they are repeated.
    extra: (i32, i32),
}

impl Blurred {
    /// The device area with any coverage.
    fn bounds(&self) -> IRect {
        match &self.cut {
            None => self.area,
            Some(c) => IRect {
                l: self.area.l.saturating_add(c.origin.0),
                t: self.area.t.saturating_add(c.origin.1),
                r: (self.area.r + c.extra.0).saturating_add(c.origin.0),
                b: (self.area.b + c.extra.1).saturating_add(c.origin.1),
            },
        }
    }

    /// Writes the coverage of the pixels from `(x, y)` on.
    fn row(&self, x: i32, y: i32, out: &mut [u8]) {
        let bounds = self.bounds();
        if y < bounds.t || y >= bounds.b {
            return out.fill(0);
        }
        // Undoes the repetition along one axis.
        let squeeze = |v: i32, middle: i32, extra: i32| {
            if v <= middle {
                v
            } else {
                (v - extra).max(middle)
            }
        };
        let row = match &self.cut {
            None => y,
            Some(c) => squeeze(y - c.origin.1, c.middle.1, c.extra.1),
        };
        let w = self.area.width() as usize;
        let start = (row - self.area.t) as usize * w;
        let Some(row) = self.data.get(start..start + w) else {
            return out.fill(0);
        };
        let get = |i: i32| row.get((i - self.area.l) as usize).copied().unwrap_or(0);
        match &self.cut {
            None => {
                for (x, v) in (x..).zip(out) {
                    *v = get(x);
                }
            }
            Some(c) => {
                let (middle, extra) = (c.middle.0, c.extra.0);
                // Long stretches between the corners need one lookup.
                let first = x - c.origin.0;
                if first >= middle && first + out.len() as i32 - 1 <= middle + extra {
                    return out.fill(get(middle));
                }
                for (x, v) in (first..).zip(out) {
                    *v = get(squeeze(x, middle, extra));
                }
            }
        }
    }
}

/// Draws a box into a mask for `area` and blurs it.
fn blurred_box(
    scanner: &mut Scanner,
    area: &IRect,
    rect: &Rect,
    radii: &CornerRadii,
    ts: &Affine,
    boxes: &[[(usize, usize); 3]; 2],
) -> Option<Rc<[u8]>> {
    if area.is_empty() || u64::from(area.width()) * u64::from(area.height()) > MAX_AREA {
        return None;
    }
    let (w, h) = (area.width() as usize, area.height() as usize);
    let mut data = scratch::zeros(w * h);
    scanner.begin(ts, area);
    add_box(scanner, rect, radii);
    scanner.scan(area, Rule::NonZero, |y, l, r, cover| {
        let row = (y - area.t) as usize * w;
        data[row + (l - area.l) as usize..row + (r - area.l) as usize].fill(cover);
    });
    blur_unevenly(&mut data, w, h, boxes);
    let blurred = data.as_slice().into();
    scratch::put(data);
    Some(blurred)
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

/// Adds the area between two depths of the border, for the even-odd rule.
fn add_ring(
    out: &mut impl Outline,
    rect: &Rect,
    radii: &CornerRadii,
    sides: &[BorderSide; 4],
    (from, to): (f32, f32),
) {
    for f in [from, to] {
        let (rect, radii) = inset(rect, radii, sides, f);
        add_box(out, &rect, &radii);
    }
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
pub(crate) fn blur_boxes(sigma: f32) -> [(usize, usize); 3] {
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

/// Blurs the four channels of premultiplied pixels.
fn blur_pixels(pixels: &mut [[u8; 4]], w: usize, h: usize, boxes: &[[(usize, usize); 3]; 2]) {
    let mut plane = scratch::zeros(pixels.len());
    for i in 0..4 {
        for (v, p) in plane.iter_mut().zip(pixels.iter()) {
            *v = p[i];
        }
        blur_unevenly(&mut plane, w, h, boxes);
        for (v, p) in plane.iter().zip(pixels.iter_mut()) {
            p[i] = *v;
        }
    }
    scratch::put(plane);
    // Every channel is rounded on its own.
    for p in pixels {
        let a = p[3];
        *p = p.map(|v| v.min(a));
    }
}

/// Rows or columns that are blurred at the same time.
const LANES: usize = 16;

pub(crate) fn blur(data: &mut [u8], width: usize, height: usize, boxes: &[(usize, usize); 3]) {
    blur_unevenly(data, width, height, &[*boxes; 2]);
}

/// With other boxes across than down.
fn blur_unevenly(data: &mut [u8], width: usize, height: usize, [across, down]: &[[(usize, usize); 3]; 2]) {
    let nothing = |boxes: &[(usize, usize); 3]| boxes.iter().all(|b| *b == (0, 0));
    if (nothing(across) && nothing(down)) || width == 0 {
        return;
    }
    let mut lines = scratch::zeros(2 * LANES * width.max(height));
    blur_lines(data, (height, width), (width, 1), across, &mut lines);
    blur_lines(data, (width, height), (1, width), down, &mut lines);
    scratch::put(lines);
}

/// Blurs `count` lines of `len` pixels. The steps are those from a line to
/// the next one and from a pixel to the next one in its line.
fn blur_lines(
    data: &mut [u8],
    (count, len): (usize, usize),
    (across, along): (usize, usize),
    boxes: &[(usize, usize); 3],
    lines: &mut [u8],
) {
    let (from, to) = lines.as_chunks_mut::<LANES>().0.split_at_mut(len);
    let (mut from, mut to) = (from, &mut to[..len]);
    for first in (0..count).step_by(LANES) {
        let lanes = LANES.min(count - first);
        let mut any = 0;
        for (i, pixels) in from.iter_mut().enumerate() {
            let at = first * across + i * along;
            for (k, v) in pixels[..lanes].iter_mut().enumerate() {
                *v = data[at + k * across];
                any |= *v;
            }
        }
        // Around small shapes most is empty.
        if any == 0 {
            continue;
        }
        for b in boxes {
            box_filter(from, *b, to);
            std::mem::swap(&mut from, &mut to);
        }
        for (i, pixels) in from.iter().enumerate() {
            let at = first * across + i * along;
            for (k, v) in pixels[..lanes].iter().enumerate() {
                data[at + k * across] = *v;
            }
        }
    }
}

/// Running averages over `i - left ..= i + right`; outside counts as zero.
fn box_filter<const N: usize>(src: &[[u8; N]], (left, right): (usize, usize), out: &mut [[u8; N]]) {
    let size = (left + right + 1) as u32;
    let mut sums = [0u32; N];
    let add = |sums: &mut [u32; N], pixels: &[u8; N]| {
        for (s, v) in sums.iter_mut().zip(pixels) {
            *s += u32::from(*v);
        }
    };
    for pixels in src.iter().take(right) {
        add(&mut sums, pixels);
    }
    for (i, out) in out.iter_mut().enumerate() {
        if let Some(pixels) = src.get(i + right) {
            add(&mut sums, pixels);
        }
        for (o, s) in out.iter_mut().zip(&sums) {
            // As exact as with integers, since both are below 2^24.
            *o = ((s + size / 2) as f32 / size as f32) as u8;
        }
        if i >= left {
            for (s, v) in sums.iter_mut().zip(&src[i - left]) {
                *s -= u32::from(*v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paints 64 x 64 pixels with a budget and returns what is left of it.
    fn spent(list: &DisplayList, budget: Budget) -> (Pixmap, Budget) {
        let fonts = FontContext::without_system_fonts(crate::FontBudget::default());
        let images = ImageStore::default();
        paint_within(list, &images, &fonts, 1.0, Color::WHITE, TILE, budget, None).unwrap()
    }

    const TILE: IRect = IRect { l: 0, t: 0, r: 64, b: 64 };

    fn dashed(list: &mut DisplayList, rect: Rect) {
        let side = BorderSide::new(1.0, Color::BLACK, LineStyle::Dashed);
        list.border(Border {
            rect,
            radii: CornerRadii::ZERO,
            sides: [side; 4],
        });
    }

    #[test]
    fn dashes_have_a_limit_for_all_boxes_together() {
        // 50,000 dashes for each of the two sides that are seen.
        let mut list = DisplayList::new();
        for _ in 0..2 {
            dashed(&mut list, Rect::new(2.0, 2.0, 1e6, 1e6));
        }
        let full = Budget::new(&TILE);
        let (_, left) = spent(&list, full);
        let one = (full.lines - left.lines) / 4;
        assert!((90_000..=110_000).contains(&one), "{one}");
        // Then the sides are there without dashes.
        let (picture, left) = spent(&list, Budget { lines: 1000, ..full });
        assert_eq!(left.lines, 0);
        let row = &picture.data().as_chunks::<4>().0[2 * 64 + 2..3 * 64];
        assert!(row.iter().all(|p| *p == [0, 0, 0, 255]));
        // Sides that cannot be seen take nothing.
        let mut list = DisplayList::new();
        dashed(&mut list, Rect::new(-1e5, -1e5, 1e6, 1e6));
        assert_eq!(spent(&list, full).1.lines, full.lines);
    }

    #[test]
    fn filters_have_a_limit_for_all_groups_together() {
        let whole = Rect::new(0.0, 0.0, 64.0, 64.0);
        let inverted = |groups: usize, filters: usize| {
            let mut list = DisplayList::new();
            for _ in 0..groups {
                list.push_filter(&vec![Filter::Invert(1.0); filters]);
                list.fill_rect(whole, Color::BLACK);
                list.pop_layer();
            }
            list
        };
        let full = Budget::new(&TILE);
        let (picture, left) = spent(&inverted(1, 1), full);
        assert_eq!(&picture.data()[..4], [255; 4]);
        assert_eq!((full.work - left.work, left.held), (64 * 64 * 4, 0));
        // Without filters the content is there as it is.
        let small = Budget { work: 100_000, ..full };
        let (picture, left) = spent(&inverted(50, 101), small);
        assert_eq!(&picture.data()[..4], [0, 0, 0, 255]);
        assert_eq!((left.work, left.held), (0, 0));
        // Groups in groups hold only so much at the same time.
        let mut list = DisplayList::new();
        for _ in 0..20 {
            list.push_filter(&[Filter::Invert(1.0)]);
        }
        list.fill_rect(whole, Color::BLACK);
        for _ in 0..20 {
            list.pop_layer();
        }
        let held = Budget { held: MAX_HELD - 3 * 64 * 64, ..full };
        let (picture, left) = spent(&list, held);
        assert_eq!(&picture.data()[..4], [255; 4]);
        assert_eq!(left.held, held.held);
    }

    #[test]
    fn shadows_and_backdrops_have_a_limit() {
        let rect = Rect::new(10.0, 10.0, 40.0, 40.0);
        let mut list = DisplayList::new();
        list.fill_rect(rect, Color::BLACK);
        list.backdrop(rect, CornerRadii::ZERO, 1.0, &[Filter::Invert(1.0)]);
        let shadow = BoxShadow {
            rect,
            radii: CornerRadii::ZERO,
            offset: Point::new(0.0, 0.0),
            blur: 8.0,
            spread: 0.0,
            color: Color::BLACK,
        };
        list.box_shadow(shadow);
        list.inset_box_shadow(shadow);
        let full = Budget::new(&TILE);
        let at = |p: &Pixmap, x: usize, y: usize| p.data().as_chunks::<4>().0[y * 64 + x];
        let (picture, left) = spent(&list, full);
        assert!(left.work < full.work);
        assert_eq!(at(&picture, 30, 30), [255; 4]);
        assert!(at(&picture, 8, 30)[0] < 255);
        let (picture, _) = spent(&list, Budget { work: 1, ..full });
        assert_eq!(at(&picture, 30, 30), [0, 0, 0, 255]);
        assert_eq!(at(&picture, 8, 30), [255; 4]);
    }

    #[test]
    fn clip_paths_have_a_limit_for_all_boxes_together() {
        let points: Vec<Point> = (0..1000).map(|i| Point::new((i % 60) as f32, (i % 59) as f32)).collect();
        let path = Shared::new(ClipPath::polygon(&points, false));
        let mut list = DisplayList::new();
        for _ in 0..10 {
            list.push_clip_path(path.clone());
            list.fill_rect(Rect::new(0.0, 0.0, 64.0, 64.0), Color::BLACK);
            list.pop_clip();
        }
        let full = Budget::new(&TILE);
        assert_eq!(full.lines - spent(&list, full).1.lines, 12_560);
        let (picture, _) = spent(&list, Budget { lines: 0, ..full });
        assert!(picture.data().iter().all(|v| *v == 255));
    }

    #[test]
    fn box_filter_is_a_centred_average() {
        let mut out = [[0u8]; 5];
        box_filter(&[[0], [0], [90], [0], [0]], (1, 1), &mut out);
        assert_eq!(out, [[0], [30], [30], [30], [0]]);
    }

    #[test]
    fn averages_are_rounded_like_integers() {
        for size in (1..400u32).chain([4095, 4096, 65_535]) {
            let near = (0..=255).flat_map(|k| [(k * size).saturating_sub(1), k * size]);
            for sum in near {
                assert_eq!((sum as f32 / size as f32) as u32, sum / size, "{sum} / {size}");
            }
        }
    }

    #[test]
    fn a_blur_is_the_same_in_every_place() {
        // More columns and rows than are done at once, and not a multiple.
        let (w, h, boxes) = (53, 37, blur_boxes(2.0));
        let dot = |x: usize, y: usize| {
            let mut data = vec![0u8; w * h];
            data[y * w + x] = 255;
            blur(&mut data, w, h, &boxes);
            data
        };
        let first = dot(10, 10);
        for (x, y) in [(15, 16), (16, 15), (40, 26), (31, 20)] {
            let other = dot(x, y);
            for (dy, dx) in (0..20).flat_map(|dy| (0..20).map(move |dx| (dy, dx))) {
                let at = |data: &[u8], x: usize, y: usize| data[(y + dy - 10) * w + x + dx - 10];
                assert_eq!(at(&first, 10, 10), at(&other, x, y), "{x} {y} {dx} {dy}");
            }
        }
    }

    /// Blurs line by line and with integers, as a reference.
    fn plain_blur(data: &mut [u8], width: usize, height: usize, boxes: &[(usize, usize); 3]) {
        let average = |line: &[u8], (left, right): (usize, usize)| -> Vec<u8> {
            let size = (left + right + 1) as u32;
            let sum = |i: usize| -> u32 {
                let end = (i + right + 1).min(line.len());
                line[i.saturating_sub(left)..end].iter().map(|v| u32::from(*v)).sum()
            };
            (0..line.len()).map(|i| ((sum(i) + size / 2) / size) as u8).collect()
        };
        for (count, across, along) in [(height, width, 1), (width, 1, width)] {
            for first in (0..count).map(|n| n * across) {
                let mut line: Vec<u8> = data[first..].iter().step_by(along).take(width * height / count).copied().collect();
                for b in boxes {
                    line = average(&line, *b);
                }
                for (i, v) in line.iter().enumerate() {
                    data[first + i * along] = *v;
                }
            }
        }
    }

    #[test]
    fn a_blur_has_the_bits_of_a_plain_one() {
        let mut seed = 7u32;
        let mut roll = |sides: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % sides
        };
        // Fewer lines than are done at once, as many, some more.
        for w in [1, 2, 15, 16, 17, 31, 33, 70] {
            for h in [1, 3, 16, 18, 32, 47] {
                // The larger boxes reach over both edges.
                for sigma in [0.4, 1.0, 2.5, 7.0, 40.0] {
                    let boxes = blur_boxes(sigma);
                    // Noise, everything opaque, and few pixels at the edges.
                    for kind in 0..3 {
                        let mut a: Vec<u8> = (0..w * h).map(|_| if kind == 0 { roll(256) as u8 } else { 255 }).collect();
                        if kind == 2 {
                            a.fill(0);
                            for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (roll(w as u32) as usize, h / 2)] {
                                a[y * w + x] = roll(256) as u8;
                            }
                        }
                        let mut b = a.clone();
                        blur(&mut a, w, h, &boxes);
                        plain_blur(&mut b, w, h, &boxes);
                        assert!(a == b, "{w} x {h}, {sigma}, {kind}");
                    }
                }
            }
        }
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
}

/// Validate a clipboard PNG and re-encode its pixels without private metadata.
pub fn clean_png(bytes: &[u8], max_pixels: u64) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let pixels = crate::decode::decode_within(bytes, max_pixels)?;
    let mut image = Pixmap::new(pixels.width, pixels.height)?;
    if pixels.data.len() != image.data().len() {
        return None;
    }
    image.data_mut().copy_from_slice(&pixels.data);
    Some(encode_png(&image))
}

#[test]
fn clipboard_png_must_decode_and_fit() {
    let png = encode_png(&Pixmap::new(2, 2).unwrap());
    assert!(clean_png(&png, 4).is_some());
    assert!(clean_png(&png, 3).is_none());
    assert!(clean_png(&png[..10], 4).is_none());
}
