//! Canvas 2D: draws recorded commands into pixels that stay.
//!
//! A [`CanvasSurface`] has the pixels and the drawing state of one canvas. It
//! takes memory only when something is drawn. [`CanvasSurface::show`] puts it
//! into an [`ImageStore`] as an image that is always up to date, so a page
//! shows it with [`Command::Image`](crate::Command::Image), and other canvases
//! can draw it. [`CanvasStore`] keeps all canvases of a page within a budget.

mod batch;
mod draw;
mod ink;
mod store;
mod text;
mod types;
mod webp;

pub(crate) use draw::{add_path, path_bounds};
pub use store::{CanvasMemory, CanvasStore};
pub use text::measure_canvas_text;
pub use types::{
    CanvasCommand, CanvasComposite, CanvasFont, CanvasGradient, CanvasGradientKind, CanvasLine,
    CanvasPaint, CanvasPath, CanvasTextMetrics, CanvasVerb,
};

use crate::canvas::{Clip, Pixel, MAX_AREA};
use crate::effects::Filter;
use crate::fonts::FontContext;
use crate::geometry::{div255, Affine, Color, DeviceRect, IRect, Rect};
use crate::images::{premultiply, serial, ImageId, ImageStore, Images, Pixels};
use crate::raster::{blur, blur_boxes, filter_cost, run_filters, MAX_SIGMA};
use crate::scan::{Rule, Scanner, SpanMask};
use crate::svg::Request;
use draw::{is_unbounded, Item, Raster, Shape, Tools};
use ink::{Gradient, Ink, InkShade, Pattern};
use lean_mem::{Codec, CompressedBytes, PageVec};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use tiny_skia::{Path, PathBuilder, Stroke, StrokeDash};

/// Longest side of a canvas in pixels.
const MAX_SIDE: u32 = 32_767;
/// Most pixels of a canvas.
const MAX_PIXELS: u64 = 1 << 26;
/// Saved states.
const MAX_SAVED: usize = 1 << 16;
/// Work of the filters for one item, in pixels times [`filter_cost`]: eight
/// blurs of the largest canvas, or 500 of a megapixel.
const MAX_FILTERED: u64 = 1 << 33;
/// Verbs of one path.
const MAX_VERBS: usize = 1 << 21;

/// What the commands of a canvas refer to.
#[derive(Clone, Copy)]
pub struct CanvasResources<'a> {
    /// For text.
    pub fonts: &'a FontContext,
    /// For pictures, patterns and other canvases.
    pub images: &'a ImageStore,
}

/// The pixels of a canvas, shared with the image store.
pub(crate) struct CanvasCell(Mutex<Held>);

struct Held {
    width: u32,
    height: u32,
    /// Names what is drawn now among all pictures.
    serial: u64,
    data: Data,
}

enum Data {
    /// All pixels are transparent.
    Blank,
    Live(Arc<Pixels>),
    Packed(CompressedBytes),
}

fn copy(p: &Pixels) -> Pixels {
    Pixels {
        cut: None,
        width: p.width,
        height: p.height,
        data: (&*p.data).into(),
    }
}

impl CanvasCell {
    fn lock(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn size(&self) -> (u32, u32) {
        let h = self.lock();
        (h.width, h.height)
    }

    /// The pixels as they are now, with their name. They do not change; the
    /// canvas makes a copy before it draws. `None` if all are transparent.
    pub fn pixels(&self) -> Option<(Arc<Pixels>, u64)> {
        let h = &mut *self.lock();
        h.unpack();
        match &h.data {
            Data::Live(p) => Some((p.clone(), h.serial)),
            _ => None,
        }
    }

    /// Takes the pixels out in order to draw.
    fn take(&self) -> Option<Pixels> {
        let h = &mut *self.lock();
        h.unpack();
        match std::mem::replace(&mut h.data, Data::Blank) {
            Data::Live(p) => Some(Arc::try_unwrap(p).unwrap_or_else(|p| copy(&p))),
            _ => None,
        }
    }

    fn put(&self, data: Data) {
        let h = &mut *self.lock();
        h.data = data;
        h.serial = serial();
    }

    fn bytes(&self) -> usize {
        match &self.lock().data {
            Data::Blank => 0,
            Data::Live(p) => p.data.len(),
            Data::Packed(p) => p.compressed_bytes(),
        }
    }
}

impl Held {
    fn unpack(&mut self) {
        let Data::Packed(p) = &self.data else { return };
        // What was compressed here cannot be damaged.
        self.data = match p.to_vec() {
            Ok(v) => Data::Live(Arc::new(Pixels {
                cut: None,
                width: self.width,
                height: self.height,
                data: v.as_slice().into(),
            })),
            Err(_) => Data::Blank,
        };
    }
}

#[derive(Clone)]
struct Shadow {
    color: Color,
    sigma: f32,
    offset: (i32, i32),
}

#[derive(Clone)]
struct State {
    ts: Affine,
    clip: Clip,
    fill: Ink,
    stroke: Ink,
    alpha: f32,
    op: CanvasComposite,
    shadow: Option<Shadow>,
    line: Rc<Stroke>,
    smooth: bool,
    quality: u8,
    filter: Rc<[Filter]>,
    font: Rc<text::Font>,
}

impl State {
    fn new(width: u32, height: u32) -> Self {
        Self {
            ts: Affine::IDENTITY,
            clip: Clip::new(IRect {
                l: 0,
                t: 0,
                r: width as i32,
                b: height as i32,
            }),
            fill: Ink::Solid(Color::BLACK),
            stroke: Ink::Solid(Color::BLACK),
            alpha: 1.0,
            op: CanvasComposite::SourceOver,
            shadow: None,
            line: Rc::new(line(&CanvasLine::default())),
            smooth: true,
            quality: 0,
            filter: Rc::new([]),
            font: Rc::new(text::Font::new(&CanvasFont::default())),
        }
    }
}

/// Work that is worth the start of threads, and as much as may wait in memory
/// as edges, which are about 150 bytes for each. See [`batch::cost`].
const MIN_BATCH: usize = 2500;
const MAX_BATCH: usize = 16_000;

/// How many of the commands can be one batch, and their cost.
fn batch_end(commands: &[CanvasCommand]) -> (usize, usize) {
    let mut cost = 0;
    for (i, c) in commands.iter().enumerate() {
        cost += match c {
            CanvasCommand::Fill { path, .. } => batch::cost(path, false),
            CanvasCommand::Stroke(path) => batch::cost(path, true),
            CanvasCommand::FillPaint(CanvasPaint::Color(_))
            | CanvasCommand::StrokePaint(CanvasPaint::Color(_))
            | CanvasCommand::Alpha(_)
            | CanvasCommand::Transform(_) => 0,
            // A line can have a million dashes, whatever its path is.
            CanvasCommand::Line(l) if l.dash.is_empty() => 0,
            _ => return (i, cost),
        };
        if cost > MAX_BATCH {
            return (i + 1, cost);
        }
    }
    (commands.len(), cost)
}

fn line(l: &CanvasLine) -> Stroke {
    let positive = |v: f32, or: f32| if v.is_finite() && v > 0.0 { v } else { or };
    let offset = if l.dash_offset.is_finite() {
        l.dash_offset
    } else {
        0.0
    };
    Stroke {
        width: positive(l.width, 1.0),
        miter_limit: positive(l.miter_limit, 10.0).max(1.0),
        line_cap: draw::cap(l.cap),
        line_join: draw::join(l.join),
        dash: match l.dash.is_empty() {
            true => None,
            // `None`, a solid line, for negative or only zero lengths.
            false => StrokeDash::new(l.dash.to_vec(), offset),
        },
    }
}

/// One canvas: its pixels and its drawing state. Its
/// pixels take memory only when something is drawn.
///
/// It stays on the thread that made it, but what it has drawn can be painted
/// on any thread through [`RasterAssets`](crate::RasterAssets).
pub struct CanvasSurface {
    cell: Arc<CanvasCell>,
    /// The pixels while commands run.
    live: Option<Pixels>,
    state: State,
    saved: Vec<State>,
    /// `Save`s beyond the limit.
    skipped: usize,
    damage: IRect,
    /// Set while there is no memory for more pixels.
    may_grow: bool,
    scanner: Scanner,
    scratch: Vec<Pixel>,
}

impl CanvasSurface {
    /// A transparent canvas of this size in pixels. It takes no memory for
    /// pixels before something is drawn. One that is empty, longer than 32767
    /// or larger than 2^26 pixels keeps none and ignores all drawing.
    pub fn new(width: u32, height: u32) -> Self {
        let held = Held {
            width,
            height,
            serial: serial(),
            data: Data::Blank,
        };
        Self {
            cell: Arc::new(CanvasCell(Mutex::new(held))),
            live: None,
            state: State::new(width.min(MAX_SIDE), height.min(MAX_SIDE)),
            saved: Vec::new(),
            skipped: 0,
            damage: IRect::EMPTY,
            may_grow: true,
            scanner: Scanner::default(),
            scratch: Vec::new(),
        }
    }

    /// Width and height in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.cell.size()
    }

    /// Adds the canvas to a store as a picture. The number stays the same, and
    /// always means what is drawn at that time. A display list with it need
    /// not be recorded again; [`take_damage`](Self::take_damage) and
    /// [`DisplayList::image_area`](crate::DisplayList::image_area) tell what to
    /// paint again. New [`RasterAssets`](crate::RasterAssets) are needed.
    pub fn show(&self, images: &ImageStore) -> ImageId {
        images.add_canvas(self.cell.clone())
    }

    /// Bytes held for pixels.
    pub fn bytes(&self) -> usize {
        self.cell.bytes() + self.live.as_ref().map_or(0, |p| p.data.len())
    }

    /// Bytes the pixels take once something is drawn; 0 if nothing can be.
    fn full_bytes(&self) -> usize {
        let (w, h) = self.size();
        match drawable(w, h) {
            true => w as usize * h as usize * 4,
            false => 0,
        }
    }

    /// The part that changed since the last call, in canvas pixels.
    pub fn take_damage(&mut self) -> Option<DeviceRect> {
        let d = std::mem::replace(&mut self.damage, IRect::EMPTY);
        (!d.is_empty()).then(|| DeviceRect {
            x: d.l,
            y: d.t,
            width: d.width(),
            height: d.height(),
        })
    }

    /// Compresses the pixels until they are needed again, which takes a few
    /// milliseconds per megapixel. Returns the bytes saved.
    pub fn compress(&mut self) -> usize {
        let h = &mut *self.cell.lock();
        let Data::Live(p) = &h.data else { return 0 };
        let packed = CompressedBytes::new(Codec::Fast, &p.data);
        let saved = p.data.len().saturating_sub(packed.compressed_bytes());
        // Copies on raster threads keep the memory.
        if saved < p.data.len() / 8 || Arc::strong_count(p) > 1 {
            return 0;
        }
        h.data = Data::Packed(packed);
        saved
    }

    /// Drops the pixels; the canvas is transparent afterwards. The state
    /// stays. Returns the bytes freed.
    pub fn discard(&mut self) -> usize {
        let bytes = self.cell.bytes();
        if bytes > 0 {
            self.cell.put(Data::Blank);
            self.damage = self.whole();
        }
        bytes
    }

    fn whole(&self) -> IRect {
        let (w, h) = self.size();
        State::new(w.min(MAX_SIDE), h.min(MAX_SIDE)).clip.rect
    }

    /// Runs commands. The state is kept for the next call.
    pub fn replay(&mut self, commands: &[CanvasCommand], resources: &CanvasResources) {
        let mut i = 0;
        // Commands before this one are known to be too few for a batch.
        let mut checked = 0;
        while let Some(c) = commands.get(i) {
            let is_path = matches!(c, CanvasCommand::Fill { .. } | CanvasCommand::Stroke(_));
            if is_path && i >= checked && self.can_batch() {
                let (end, cost) = batch_end(&commands[i..]);
                if cost >= MIN_BATCH {
                    self.batch(&commands[i..i + end], resources);
                    i += end;
                    continue;
                }
                checked = i + end;
            }
            self.run(c, resources);
            i += 1;
        }
        self.finish();
    }

    /// Whether paths are only drawn over what is there.
    fn can_batch(&self) -> bool {
        let s = &self.state;
        self.live.is_some()
            && s.op == CanvasComposite::SourceOver
            && s.shadow.is_none()
            && s.filter.is_empty()
            && s.clip.mask.is_none()
            && s.line.dash.is_none()
            && !s.clip.rect.is_empty()
            && matches!((&s.fill, &s.stroke), (Ink::Solid(_), Ink::Solid(_)))
    }

    /// Runs commands that [`batch_end`] allows.
    fn batch(&mut self, commands: &[CanvasCommand], res: &CanvasResources) {
        let mut jobs = Vec::new();
        for c in commands {
            let (path, rule, stroked) = match c {
                CanvasCommand::Fill { path, even_odd } => (path, rule(*even_odd), false),
                CanvasCommand::Stroke(path) => (path, Rule::NonZero, true),
                other => {
                    self.run(other, res);
                    continue;
                }
            };
            let s = &self.state;
            let ink = if stroked { &s.stroke } else { &s.fill };
            let shade = ink.shade(&s.ts, s.alpha, s.smooth, (0, 0));
            if let (Some(InkShade::Solid(color)), true) = (shade, usable(path) && s.ts.is_finite())
            {
                jobs.push(batch::Job {
                    path,
                    rule,
                    line: stroked.then(|| (*s.line).clone()),
                    ts: s.ts,
                    color,
                });
            }
        }
        let rect = self.whole();
        let Some(live) = &mut self.live else { return };
        let to = Raster {
            px: live.data.as_chunks_mut::<4>().0,
            rect,
        };
        let touched = batch::draw(&jobs, to, &self.state.clip.rect, &mut self.scanner);
        self.damage = self.damage.union(&touched);
    }

    /// Puts the pixels back where others see them.
    fn finish(&mut self) {
        if let Some(p) = self.live.take() {
            self.cell.put(Data::Live(Arc::new(p)));
        }
        // A large shape or picture should not hold memory for ever.
        if self.scratch.capacity() > 1 << 14 {
            self.scratch = Vec::new();
        }
    }

    /// The pixels to draw on. `None` if there is no memory for them.
    fn begin(&mut self) -> Option<()> {
        if self.live.is_some() {
            return Some(());
        }
        self.live = self.cell.take();
        if self.live.is_none() {
            let bytes = self.full_bytes();
            if bytes == 0 || !self.may_grow {
                return None;
            }
            let (width, height) = self.size();
            self.live = Some(Pixels {
                cut: None,
                width,
                height,
                data: PageVec::<u8>::zeroed(bytes),
            });
        }
        Some(())
    }

    fn is_blank(&self) -> bool {
        self.live.is_none() && matches!(self.cell.lock().data, Data::Blank)
    }

    fn run(&mut self, command: &CanvasCommand, res: &CanvasResources) {
        let s = &mut self.state;
        match command {
            CanvasCommand::Reset { width, height } => self.reset(*width, *height),
            CanvasCommand::Save => match self.saved.len() < MAX_SAVED {
                true => self.saved.push(self.state.clone()),
                false => self.skipped += 1,
            },
            CanvasCommand::Restore => {
                if self.skipped > 0 {
                    self.skipped -= 1;
                } else if let Some(state) = self.saved.pop() {
                    self.state = state;
                }
            }
            CanvasCommand::Transform(m) => s.ts = affine(m),
            CanvasCommand::Clip { path, even_odd } => self.clip(path, *even_odd),
            CanvasCommand::FillPaint(p) => {
                let ink = self.ink(p, res);
                self.state.fill = ink;
            }
            CanvasCommand::StrokePaint(p) => {
                let ink = self.ink(p, res);
                self.state.stroke = ink;
            }
            CanvasCommand::Alpha(a) => {
                if (0.0..=1.0).contains(a) {
                    s.alpha = *a;
                }
            }
            CanvasCommand::Composite(op) => s.op = *op,
            CanvasCommand::Shadow {
                color,
                blur,
                offset,
            } => s.shadow = shadow(*color, *blur, *offset),
            CanvasCommand::Line(l) => s.line = Rc::new(line(l)),
            CanvasCommand::Smoothing(on, quality) => (s.smooth, s.quality) = (*on, *quality),
            CanvasCommand::Filter(f) => s.filter = f.as_slice().into(),
            CanvasCommand::Font(f) => s.font = Rc::new(text::Font::new(f)),
            CanvasCommand::FillRect(r) => {
                if r[2] != 0.0 && r[3] != 0.0 && finite(r) {
                    let ink = s.fill.clone();
                    self.paint(Item::Shape(Shape::Rect(*r), Rule::NonZero), &ink, res);
                }
            }
            CanvasCommand::StrokeRect(r) => {
                if let Some(path) = rect_path(r) {
                    self.stroke(&path, res);
                }
            }
            CanvasCommand::ClearRect(r) => self.clear(*r, res),
            CanvasCommand::Fill { path, even_odd } => {
                if usable(path) {
                    let ink = s.fill.clone();
                    self.paint(Item::Shape(Shape::Path(path), rule(*even_odd)), &ink, res);
                }
            }
            CanvasCommand::Stroke(path) => {
                if let Some(path) = usable(path).then(|| draw::stroke_path(path)).flatten() {
                    self.stroke(&path, res);
                }
            }
            CanvasCommand::Text {
                text,
                at,
                max_width,
                stroke,
            } => self.text(text, *at, *max_width, *stroke, res),
            CanvasCommand::Image { image, from, to } => self.image(*image, from, to, res),
        }
    }

    fn reset(&mut self, width: u32, height: u32) {
        self.live = None;
        {
            let h = &mut *self.cell.lock();
            (h.width, h.height) = (width, height);
        }
        self.cell.put(Data::Blank);
        self.state = State::new(width.min(MAX_SIDE), height.min(MAX_SIDE));
        self.saved = Vec::new();
        self.skipped = 0;
        self.damage = self.state.clip.rect;
    }

    fn clip(&mut self, path: &CanvasPath, even_odd: bool) {
        let State { ts, clip, .. } = &mut self.state;
        if path.verbs.is_empty() || !usable(path) || !ts.is_finite() {
            *clip = Clip::new(IRect::EMPTY);
            return;
        }
        let item = Item::Shape(Shape::Path(path), Rule::NonZero);
        clip.rect = clip.rect.intersect(&item.bounds(ts));
        let area = clip.rect;
        if area.is_empty() {
            return;
        }
        draw::scan_path(&mut self.scanner, ts, &area, path);
        let mask = SpanMask::new(
            &mut self.scanner,
            &area,
            rule(even_odd),
            clip.mask.as_deref(),
        );
        // Often a rectangle on whole pixels.
        clip.rect = area.intersect(&mask.bounds());
        clip.mask = (!clip.rect.is_empty() && !mask.is_solid(&clip.rect)).then(|| Rc::new(mask));
    }

    fn ink(&mut self, paint: &CanvasPaint, res: &CanvasResources) -> Ink {
        match paint {
            CanvasPaint::Color(c) => Ink::Solid(ink::color(*c)),
            CanvasPaint::Gradient(g) => {
                Gradient::new(g).map_or(Ink::Nothing, |g| Ink::Gradient(Rc::new(g)))
            }
            CanvasPaint::Pattern {
                image,
                repeat,
                transform,
            } => {
                let transform = affine(transform);
                let own = res
                    .images
                    .canvas(*image)
                    .is_some_and(|c| Arc::ptr_eq(&c, &self.cell));
                if own {
                    // The pattern keeps these pixels; drawing makes a copy.
                    self.finish();
                }
                let size = res.images.natural(*image);
                let pixels = size.and_then(|(w, h)| match res.images.is_vector(*image) {
                    true => res.images.drawing(*image, Request::whole(w, h)),
                    false => res.images.pixels(*image, (w as f32, h as f32).into()),
                });
                match pixels {
                    Some(pixels) if transform.is_finite() => Ink::Pattern(Rc::new(Pattern {
                        pixels,
                        repeat: *repeat,
                        transform,
                    })),
                    _ => Ink::Nothing,
                }
            }
        }
    }

    fn clear(&mut self, r: [f32; 4], res: &CanvasResources) {
        // What is transparent stays so.
        if !finite(&r) || self.is_blank() || !self.state.ts.is_finite() {
            return;
        }
        let ts = self.state.ts;
        let item = Item::Shape(Shape::Rect(r), Rule::NonZero);
        let seen = item.bounds(&ts).intersect(&self.state.clip.rect);
        if seen.is_empty() || self.begin().is_none() {
            return;
        }
        self.damage = self.damage.union(&seen);
        let rect = self.whole();
        let Some(live) = &mut self.live else { return };
        let mut to = Raster {
            px: live.data.as_chunks_mut::<4>().0,
            rect,
        };
        let mut tools = Tools {
            scanner: &mut self.scanner,
            scratch: &mut self.scratch,
            fonts: res.fonts,
            ts,
        };
        draw::clear(&mut tools, &mut to, &self.state.clip, r);
    }

    fn stroke(&mut self, path: &Path, res: &CanvasResources) {
        let s = &self.state;
        if !s.ts.is_finite() {
            return;
        }
        let ink = s.stroke.clone();
        if let Some(outline) = draw::outline(path, &s.line, s.ts.mean_scale()) {
            let shape = Shape::Outline(outline);
            self.paint(Item::Shape(shape, Rule::NonZero), &ink, res);
        }
    }

    fn text(
        &mut self,
        text: &str,
        at: [f32; 2],
        max_width: Option<f32>,
        stroke: bool,
        res: &CanvasResources,
    ) {
        let s = &self.state;
        let font = s.font.clone();
        if !finite(&at) || !font.is_visible() || max_width.is_some_and(|m| !(m > 0.0)) {
            return;
        }
        // Without clipping, text that is far out is still shaped, but not drawn.
        if s.clip.rect.is_empty() || !s.ts.is_finite() {
            return;
        }
        let line = font.line(text, res.fonts);
        let squeeze = match max_width {
            Some(m) if line.width > m => m / line.width,
            _ => 1.0,
        };
        let (dx, dy) = font.anchor(line.width, res.fonts);
        let style = s.line.clone();
        let ink = if stroke {
            s.stroke.clone()
        } else {
            s.fill.clone()
        };
        let item = Item::Text {
            glyphs: &line.glyphs,
            at: (at[0] + dx * squeeze, at[1] + dy),
            squeeze,
            stroke: stroke.then_some(&*style),
        };
        self.paint(item, &ink, res);
    }

    fn image(&mut self, id: ImageId, from: &[f32; 4], to: &[f32; 4], res: &CanvasResources) {
        let Some((w, h)) = res.images.natural(id) else {
            return;
        };
        let s = &self.state;
        if !finite(from) || !finite(to) || !s.ts.is_finite() || !(from[2] > 0.0 && from[3] > 0.0) {
            return;
        }
        // Nothing to look up if none of it is seen.
        let target = Item::Shape(Shape::Rect(*to), Rule::NonZero);
        let plain = s.shadow.is_none() && s.filter.is_empty() && !is_unbounded(s.op);
        if plain && target.bounds(&s.ts).intersect(&s.clip.rect).is_empty() {
            return;
        }
        let part = Rect::from_edges(
            from[0].max(0.0),
            from[1].max(0.0),
            (from[0] + from[2]).min(w as f32),
            (from[1] + from[3]).min(h as f32),
        );
        if part.is_empty() || to[2] == 0.0 || to[3] == 0.0 {
            return;
        }
        let scale = (to[2] / from[2], to[3] / from[3]);
        // From the picture's own pixels.
        let place = Affine::new(
            scale.0,
            0.0,
            0.0,
            scale.1,
            to[0] - from[0] * scale.0,
            to[1] - from[1] * scale.1,
        );
        // Canvas pixels per pixel of the picture.
        let ts = &s.ts;
        let shown = (
            scale.0.abs() * ts.a.hypot(ts.b),
            scale.1.abs() * ts.c.hypot(ts.d),
        );
        let (smooth, quality, alpha) = (s.smooth, s.quality, (s.alpha * 255.0).round() as u8);
        let need = match smooth {
            true => (w as f32 * shown.0, h as f32 * shown.1),
            false => (w as f32, h as f32),
        };
        // The pixels to use, and the area of the picture they are.
        let whole = Rect::new(0.0, 0.0, w as f32, h as f32);
        let canvas = res.images.canvas(id);
        let is_canvas = canvas.is_some();
        let own = canvas.is_some_and(|c| Arc::ptr_eq(&c, &self.cell));
        let (mut pixels, mut covers) = if own {
            if self.is_blank() || self.begin().is_none() {
                return;
            }
            let Some(live) = &self.live else { return };
            let area = part.round_out().intersect(&self.whole());
            (Arc::new(crop(live, &area)), area.to_rect())
        } else if res.images.is_vector(id) {
            let side = |v: f32| v.ceil().clamp(1.0, 4096.0) as u32;
            let request = Request::whole(side(need.0), side(need.1));
            match res.images.drawing(id, request) {
                Some(p) => (p, whole),
                None => return,
            }
        } else {
            match res.images.pixels(id, need.into()) {
                Some(p) => (p, whole),
                None => return,
            }
        };
        // Files are reduced while they are decoded.
        if is_canvas && smooth && quality > 0 {
            let most = |v: f32| (1.0 / v.max(1e-3)).clamp(1.0, 64.0) as u32;
            let factor = most(shown.0).min(most(shown.1));
            let factor = 1 << factor.ilog2();
            if factor > 1 {
                let area = part.round_out().intersect(&covers.round_out());
                let own = area.to_rect();
                let shift = Affine::translate(-covers.x, -covers.y)
                    .map_rect(&own)
                    .round_out();
                pixels = Arc::new(halve(&pixels, &shift, factor));
                covers = Rect::new(
                    own.x,
                    own.y,
                    pixels.width as f32 * factor as f32,
                    pixels.height as f32 * factor as f32,
                );
            }
        }
        let k = (
            covers.width / pixels.width as f32,
            covers.height / pixels.height as f32,
        );
        let place = place.concat(&Affine::new(k.0, 0.0, 0.0, k.1, covers.x, covers.y));
        let part = Rect::from_edges(
            (part.x - covers.x) / k.0,
            (part.y - covers.y) / k.1,
            (part.right() - covers.x) / k.0,
            (part.bottom() - covers.y) / k.1,
        );
        let item = Item::Image {
            pixels,
            place,
            part,
            smooth,
            alpha,
        };
        self.paint(item, &Ink::Solid(Color::BLACK), res);
    }

    /// Draws an item with all of the state (HTML, "drawing model").
    fn paint(&mut self, item: Item, ink: &Ink, res: &CanvasResources) {
        let state = self.state.clone();
        let (clip, ts, op) = (&state.clip, state.ts, state.op);
        let paints = matches!(item, Item::Image { .. });
        if clip.rect.is_empty() || !ts.is_finite() || matches!(ink, Ink::Nothing) {
            return;
        }
        let bounds = item.bounds(&ts);
        let all = is_unbounded(op);
        let shadow = state
            .shadow
            .as_ref()
            .filter(|_| op != CanvasComposite::Copy);
        let filter_reach = state
            .filter
            .iter()
            .map(|f| (f.reach().min(MAX_SIGMA * 6.0)).ceil() as i32)
            .fold(0i32, i32::saturating_add);
        // Where paint can end up.
        let painted = bounds.inflate(filter_reach);
        let shadow = shadow.map(|s| {
            let reach = if s.sigma > 0.0 {
                (s.sigma * 3.0).ceil() as i32 + 2
            } else {
                0
            };
            (s, reach)
        });
        let shaded = shadow.map_or(IRect::EMPTY, |(s, reach)| {
            shift(&painted.inflate(reach), s.offset)
        });
        let touched = match all {
            true => clip.rect,
            false => painted.union(&shaded).intersect(&clip.rect),
        };
        let nothing = !all
            && painted.intersect(&clip.rect).is_empty()
            && shaded.intersect(&clip.rect).is_empty();
        if nothing || touched.is_empty() {
            return;
        }
        // On a transparent canvas these leave nothing.
        let needs_backdrop = matches!(
            op,
            CanvasComposite::SourceIn
                | CanvasComposite::SourceAtop
                | CanvasComposite::DestinationIn
                | CanvasComposite::DestinationOut
        );
        if (needs_backdrop && self.is_blank()) || self.begin().is_none() {
            return;
        }
        self.damage = self.damage.union(&touched);
        let whole = self.whole();
        let Some(live) = &mut self.live else { return };
        let mut to = Raster {
            px: live.data.as_chunks_mut::<4>().0,
            rect: whole,
        };
        let mut tools = Tools {
            scanner: &mut self.scanner,
            scratch: &mut self.scratch,
            fonts: res.fonts,
            ts,
        };
        // Draws an item alone into a new layer.
        let layer = |tools: &mut Tools, item: &Item, area: &IRect| -> Option<Vec<Pixel>> {
            let size = u64::from(area.width()) * u64::from(area.height());
            if size == 0 || size > MAX_AREA / 2 {
                return None;
            }
            let mut px = vec![[0u8; 4]; size as usize];
            let mut shade = ink.shade(&ts, state.alpha, state.smooth, (area.l, area.r));
            if paints || shade.is_some() || matches!(item, Item::Layer(..)) {
                let mut to = Raster {
                    px: &mut px,
                    rect: *area,
                };
                let clip = Clip::new(*area);
                item.draw(
                    tools,
                    &mut to,
                    &clip,
                    shade.as_mut(),
                    CanvasComposite::SourceOver,
                );
            }
            Some(px)
        };

        let mut item = item;
        // The source pixels that a shadow in the clip comes from.
        let shadow_needs =
            shadow.map(|(s, reach)| shift(&clip.rect, (-s.offset.0, -s.offset.1)).inflate(reach));
        if !state.filter.is_empty() {
            let seen = clip.rect.union(&shadow_needs.unwrap_or(IRect::EMPTY));
            let area = painted.intersect(&seen.inflate(filter_reach));
            let Some(mut px) = layer(&mut tools, &item, &area) else {
                return;
            };
            let (w, h) = (area.width() as usize, area.height() as usize);
            // Without them if they would take too long.
            if filter_cost(&state.filter).saturating_mul(px.len() as u64) <= MAX_FILTERED {
                run_filters(&mut px, w, h, &state.filter, &Affine::IDENTITY);
            }
            item = Item::Layer(px, area);
        }
        if let (Some((s, reach)), Some(needs)) = (shadow, shadow_needs) {
            let area = painted.inflate(reach).intersect(&needs);
            if let Some(mut px) = layer(&mut tools, &item, &area) {
                let mut cover: Vec<u8> = px.iter().map(|p| p[3]).collect();
                let boxes = blur_boxes(s.sigma.min(MAX_SIGMA));
                blur(
                    &mut cover,
                    area.width() as usize,
                    area.height() as usize,
                    &boxes,
                );
                let color = s.color.premultiplied();
                for (p, c) in px.iter_mut().zip(cover) {
                    *p = color.map(|v| div255(u32::from(v) * u32::from(c)));
                }
                let area = shift(&area, s.offset);
                match all {
                    true => draw::put_layer(&mut to, clip, &px, &area, op),
                    false => Item::Layer(px, area).draw(&mut tools, &mut to, clip, None, op),
                }
            } else if all {
                draw::put_layer(&mut to, clip, &[], &IRect::EMPTY, op);
            }
        }
        if all {
            let area = painted.intersect(&clip.rect);
            match layer(&mut tools, &item, &area) {
                Some(px) => draw::put_layer(&mut to, clip, &px, &area, op),
                None => draw::put_layer(&mut to, clip, &[], &IRect::EMPTY, op),
            }
            return;
        }
        let mut shade = ink.shade(&ts, state.alpha, state.smooth, (clip.rect.l, clip.rect.r));
        item.draw(&mut tools, &mut to, clip, shade.as_mut(), op);
    }

    /// The pixels of an area (x, y, width, height) as RGBA, not premultiplied,
    /// line by line. What lies outside of the canvas is transparent. `None` if
    /// the area is larger than a canvas can be.
    pub fn read(&self, area: [u32; 4]) -> Option<Vec<u8>> {
        let [x, y, w, h] = area.map(|v| v as usize);
        if w as u64 * h as u64 > MAX_PIXELS {
            return None;
        }
        let mut out = vec![0; w * h * 4];
        let Some((p, _)) = self.cell.pixels() else {
            return Some(out);
        };
        let (width, height) = (p.width as usize, p.height as usize);
        if w == 0 || x >= width {
            return Some(out);
        }
        let seen = w.min(width - x);
        let rows = p.data.chunks_exact(width * 4).take(height).skip(y);
        for (to, from) in out.chunks_exact_mut(w * 4).zip(rows) {
            let from = &from[x * 4..(x + seen) * 4];
            to[..seen * 4].copy_from_slice(from);
            straight(&mut to[..seen * 4]);
        }
        Some(out)
    }

    /// Replaces the pixels of an area (x, y, width, height) with RGBA that is
    /// not premultiplied. No part of the state matters. What lies outside of
    /// the canvas, or is missing in `pixels`, is left out.
    pub fn write(&mut self, area: [u32; 4], pixels: &[u8]) {
        self.replace(area, pixels, false);
    }

    /// Like [`write`](Self::write), with colors that are premultiplied if `ready`.
    /// Those that are more than their alpha are cut down to it.
    pub fn replace(&mut self, area: [u32; 4], pixels: &[u8], ready: bool) {
        let mut rows = pixels.chunks_exact((area[2] as usize).max(1) * 4);
        self.fill(area, ready, |_, to| {
            let from = rows.next().and_then(|row| row.get(..to.len()));
            from.map(|from| to.copy_from_slice(from)).is_some()
        });
    }

    /// The same with rows that `row` writes, the beginning of each as far as it is seen, from 0 on: so they are
    /// copied once, wherever they are. It returns false when there are no more.
    pub fn fill(&mut self, area: [u32; 4], ready: bool, mut row: impl FnMut(usize, &mut [u8]) -> bool) {
        let [x, y, w, h] = area.map(|v| v as usize);
        let (width, height) = self.size();
        let (width, height) = (width as usize, height as usize);
        if w == 0 || h == 0 || x >= width || y >= height || self.begin().is_none() {
            return self.finish();
        }
        let seen = w.min(width - x);
        if let Some(live) = &mut self.live {
            let rows = live.data.chunks_exact_mut(width * 4).skip(y);
            for (at, to) in rows.take(h).enumerate() {
                let to = &mut to[x * 4..(x + seen) * 4];
                if !row(at, to) {
                    break;
                }
                if !ready {
                    premultiply(to);
                    continue;
                }
                for p in to.chunks_exact_mut(4) {
                    let most = p[3];
                    p[..3].iter_mut().for_each(|v| *v = (*v).min(most));
                }
            }
        }
        let rect = IRect {
            l: x as i32,
            t: y as i32,
            r: (x + seen) as i32,
            b: y.saturating_add(h).min(height) as i32,
        };
        self.damage = self.damage.union(&rect);
        self.finish();
    }

    /// Makes a file: `image/png`, `image/jpeg` over black, or `image/webp`.
    /// Any other type gives a PNG. `quality` is from 0 to 1 and matters for
    /// JPEG and WebP; a WebP file with quality 1 has no loss. Returns the type and the content; `None` if the
    /// canvas has no pixels or is too large for the format.
    pub fn encode(&self, kind: &str, quality: Option<f64>) -> Option<(&'static str, Vec<u8>)> {
        use image::codecs::jpeg::JpegEncoder;
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        use image::{ExtendedColorType::Rgb8, ExtendedColorType::Rgba8, ImageEncoder};
        let (w, h) = self.size();
        if !drawable(w, h) {
            return None;
        }
        let mut out = Vec::new();
        if kind.eq_ignore_ascii_case("image/jpeg") {
            // Premultiplied colours are those over black.
            let mut rgb = vec![0; w as usize * h as usize * 3];
            if let Some((p, _)) = self.cell.pixels() {
                for (to, from) in rgb
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(p.data.as_chunks::<4>().0)
                {
                    to.copy_from_slice(&from[..3]);
                }
            }
            let quality = percent(quality, 0.92).max(1);
            let encoder = JpegEncoder::new_with_quality(&mut out, quality);
            encoder.write_image(&rgb, w, h, Rgb8).ok()?;
            return Some(("image/jpeg", out));
        }
        let pixels = self.read([0, 0, w, h])?;
        if kind.eq_ignore_ascii_case("image/webp") {
            if let Some(file) = webp::encode(&pixels, w, h, percent(quality, 0.8)) {
                return Some(("image/webp", file));
            }
        }
        PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
            .write_image(&pixels, w, h, Rgba8)
            .ok()?;
        Some(("image/png", out))
    }

    /// Gives the canvas the size and the pixels of the picture in a file.
    /// Returns the size, or `None`, without a change, if it is no picture
    /// that can be decoded or has more than `max_pixels`.
    pub fn decode(&mut self, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        let limit = (max_pixels as u64).min(MAX_PIXELS);
        let pixels = crate::decode::decode_within(file, limit)?;
        let size = (pixels.width, pixels.height);
        self.reset(size.0, size.1);
        self.live = Some(pixels);
        self.finish();
        Some(size)
    }
}

fn percent(quality: Option<f64>, usual: f64) -> u8 {
    let quality = quality.filter(|q| (0.0..=1.0).contains(q)).unwrap_or(usual);
    (quality * 100.0).round() as u8
}

fn drawable(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_PIXELS
}

fn finite(v: &[f32]) -> bool {
    v.iter().all(|v| v.is_finite())
}

fn usable(path: &CanvasPath) -> bool {
    path.verbs.len() <= MAX_VERBS && path.is_finite()
}

fn rule(even_odd: bool) -> Rule {
    match even_odd {
        true => Rule::EvenOdd,
        false => Rule::NonZero,
    }
}

fn affine(m: &[f64; 6]) -> Affine {
    let [a, b, c, d, e, f] = m.map(|v| v as f32);
    Affine::new(a, b, c, d, e, f)
}

fn shift(r: &IRect, by: (i32, i32)) -> IRect {
    IRect {
        l: r.l.saturating_add(by.0),
        t: r.t.saturating_add(by.1),
        r: r.r.saturating_add(by.0),
        b: r.b.saturating_add(by.1),
    }
}

/// `None` if it cannot be seen.
fn shadow(color: [f32; 4], blur: f32, offset: [f32; 2]) -> Option<Shadow> {
    let color = ink::color(color);
    if color.a == 0 || !finite(&offset) || !(blur >= 0.0) || (blur == 0.0 && offset == [0.0; 2]) {
        return None;
    }
    let near = |v: f32| v.clamp(-1e6, 1e6).round() as i32;
    Some(Shadow {
        color,
        sigma: blur.min(MAX_SIGMA * 2.0) / 2.0,
        offset: (near(offset[0]), near(offset[1])),
    })
}

/// The outline of a rectangle; a line if it has no height or no width.
fn rect_path([x, y, w, h]: &[f32; 4]) -> Option<Path> {
    if !finite(&[*x, *y, *w, *h]) || (*w == 0.0 && *h == 0.0) {
        return None;
    }
    let (r, b) = (x + w, y + h);
    let mut out = PathBuilder::new();
    out.move_to(*x, *y);
    if *w == 0.0 || *h == 0.0 {
        out.line_to(r, b);
        return out.finish();
    }
    out.line_to(r, *y);
    out.line_to(r, b);
    out.line_to(*x, b);
    out.close();
    out.finish()
}

/// Undoes [`premultiply`].
fn straight(rgba: &mut [u8]) {
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        if a == 0 || a == 255 {
            continue;
        }
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

/// A copy of an area, which must be inside.
fn crop(p: &Pixels, area: &IRect) -> Pixels {
    let (w, from) = (area.width() as usize * 4, area.l as usize * 4);
    let mut data = PageVec::with_capacity(w * area.height() as usize);
    let rows = p.data.chunks_exact(p.width as usize * 4);
    for row in rows.skip(area.t as usize).take(area.height() as usize) {
        data.extend_from_slice(&row[from..from + w]);
    }
    Pixels {
        cut: None,
        width: area.width(),
        height: area.height(),
        data,
    }
}

/// Averages blocks of `factor` x `factor` premultiplied pixels of an area.
/// Blocks at the right and bottom edge may have fewer.
fn halve(p: &Pixels, area: &IRect, factor: u32) -> Pixels {
    let (width, height) = (
        area.width().div_ceil(factor),
        area.height().div_ceil(factor),
    );
    let mut data = PageVec::with_capacity(width as usize * height as usize * 4);
    let rows: Vec<&[Pixel]> = p
        .data
        .as_chunks::<4>()
        .0
        .chunks_exact(p.width as usize)
        .skip(area.t.max(0) as usize)
        .take(area.height() as usize)
        .map(|r| &r[area.l.max(0) as usize..(area.r.max(0) as usize).min(r.len())])
        .collect();
    let f = factor as usize;
    let mut sums = vec![[0u32; 5]; width as usize];
    for band in rows.chunks(f) {
        sums.fill([0; 5]);
        for row in band {
            for (s, block) in sums.iter_mut().zip(row.chunks(f)) {
                for px in block {
                    for i in 0..4 {
                        s[i] += u32::from(px[i]);
                    }
                    s[4] += 1;
                }
            }
        }
        for s in &sums {
            let n = s[4].max(1);
            data.extend_from_slice(&[0, 1, 2, 3].map(|i| ((s[i] + n / 2) / n) as u8));
        }
    }
    Pixels {
        cut: None,
        width,
        height,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_have_a_limit() {
        let fonts = FontContext::without_system_fonts(crate::FontBudget::default());
        let images = ImageStore::default();
        let res = CanvasResources {
            fonts: &fonts,
            images: &images,
        };
        let drawn = |blurs: usize| {
            let mut surface = CanvasSurface::new(64, 64);
            let commands = [
                CanvasCommand::Filter(vec![Filter::Invert(1.0); blurs]),
                CanvasCommand::FillRect([0.0, 0.0, 64.0, 64.0]),
            ];
            surface.replay(&commands, &res);
            surface.read([9, 9, 1, 1]).unwrap()
        };
        assert_eq!(drawn(1), [255, 255, 255, 255]);
        // Black as without a filter; these would be 10^10 pixels.
        assert_eq!(drawn(2_000_001), [0, 0, 0, 255]);
    }

    /// The edges of a batch are in memory at the same time.
    #[test]
    fn dashed_lines_do_not_wait_in_a_batch() {
        let path = || CanvasPath {
            verbs: vec![CanvasVerb::Move, CanvasVerb::Line],
            points: vec![[0.0, 0.0], [30_000.0, 0.0]],
        };
        let line = |dash: &[f32]| {
            CanvasCommand::Line(CanvasLine {
                dash: dash.into(),
                ..CanvasLine::default()
            })
        };
        let list = |dash: &[f32]| [line(dash), CanvasCommand::Stroke(path())];
        assert_eq!(batch_end(&list(&[])), (2, 4));
        assert_eq!(batch_end(&list(&[0.02, 0.02])), (0, 0));
        let mut surface = CanvasSurface::new(4, 4);
        surface.live = Some(Pixels {
            cut: None,
            width: 4,
            height: 4,
            data: PageVec::<u8>::zeroed(64),
        });
        assert!(surface.can_batch());
        surface.state.line = Rc::new(super::line(&CanvasLine {
            dash: [1.0, 1.0].into(),
            ..CanvasLine::default()
        }));
        assert!(!surface.can_batch());
    }
}
