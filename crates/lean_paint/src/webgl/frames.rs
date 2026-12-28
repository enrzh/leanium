//! The calls about framebuffers and renderbuffers: what is drawn on and read.

use std::collections::HashMap;

use lean_sys::metal::{Color, Draw, Gpu, Pipeline, Plan, Program, Refused, Setup, Shape, Spot, Stencil, Target, Texture, Vertices, COLORS, MAX_SIDE};
use lean_sys::shader::{link, translate, Base, Form, Stage};

use super::context::{check, refused, Args, Context, Outcome};
use super::formats::{self, Format, Rights};
use super::names::*;
use super::objects::*;
use super::pixels;
use super::{Answer, Attributes};

/// Larger ones have one sample only, for the memory.
const MOST_SMOOTH: u32 = 2_600_000;

/// The drawing buffer.
pub struct Screen {
    pub color: Texture,
    /// What is drawn on if edges are smooth, with several samples.
    pub many: Option<Texture>,
    /// `color` does not have all of `many` yet.
    pub is_stale: bool,
    pub depth: Option<Texture>,
    pub has: Attributes,
    /// `drawBuffers` and `readBuffer`.
    pub draws: bool,
    pub reads: bool,
}

impl Screen {
    pub fn new(gpu: &mut Gpu, has: Attributes, width: u32, height: u32) -> Result<Screen, Refused> {
        let (w, h) = (width.clamp(1, MAX_SIDE), height.clamp(1, MAX_SIDE));
        let is_smooth = has.smooth && w.saturating_mul(h) <= MOST_SMOOTH;
        let make = |gpu: &mut Gpu, pixels, samples| gpu.make(&Plan { samples, ..Plan::flat(pixels, w, h) });
        let color = make(gpu, formats::screen(true).pixels, 1)?;
        // Without the memory for it, edges are as they are.
        let many = if is_smooth { make(gpu, formats::screen(true).pixels, 4).ok() } else { None };
        let samples = if many.is_some() { 4 } else { 1 };
        let depth = if has.depth || has.stencil { Some(make(gpu, lean_sys::metal::Pixels::Depth32FStencil8, samples)?) } else { None };
        let screen = Screen { color, many, is_stale: false, depth, has, draws: true, reads: true };
        if !has.alpha {
            screen.empty(gpu)?;
        }
        Ok(screen)
    }

    /// Makes it as it was in the beginning.
    pub fn empty(&self, gpu: &mut Gpu) -> Result<(), Refused> {
        let color = [0.0, 0.0, 0.0, if self.has.alpha { 0.0 } else { 1.0 }];
        let is_deep = self.depth.is_some();
        gpu.clear(&self.target(), &only(Some(color)), is_deep.then_some(1.0), is_deep.then_some(0))?;
        if self.many.is_some() {
            gpu.clear(&Target::color(&self.color, Spot::default()), &only(Some(color)), None, None)?;
        }
        Ok(())
    }

    fn target(&self) -> Target<'_> {
        let depth = self.depth.as_ref().map(|d| (d, Spot::default()));
        Target { depth, ..Target::color(self.many.as_ref().unwrap_or(&self.color), Spot::default()) }
    }

    /// Brings all that was drawn into `color`.
    pub fn settle(&mut self, gpu: &mut Gpu) -> Result<(), Refused> {
        if let Some(many) = self.many.as_ref().filter(|_| self.is_stale) {
            gpu.resolve(many, &self.color, Spot::default())?;
        }
        self.is_stale = false;
        Ok(())
    }

    /// For drawing. What is read is `color`.
    fn surface(&self) -> Surface<'_> {
        let format = formats::screen(self.has.alpha);
        let mut target = self.target();
        let mut formats = [None; COLORS];
        if self.draws {
            formats[0] = Some(format);
        } else {
            target.colors[0] = None;
        }
        Surface {
            target,
            size: self.color.size(),
            formats,
            depth: self.has.depth,
            stencil: self.has.stencil,
            samples: if self.many.is_some() { 4 } else { 1 },
            parts: [Attached::None; COLORS + 3],
            read: self.reads.then_some((&self.color, Spot::default(), format)),
            depth_format: None,
        }
    }
}

/// The pictures of a framebuffer that is ready, or of the screen for 0. Apart from the context, as the rest of it is needed then.
pub fn surface<'a>(objects: &'a Objects, screen: &'a Screen, id: u32, rights: Rights) -> Outcome<Surface<'a>> {
    if id == 0 {
        return Ok(screen.surface());
    }
    objects.surface(id, rights).map_err(|_| INVALID_FRAMEBUFFER_OPERATION)
}

/// The same for reading, where the screen has one sample.
pub fn reading<'a>(objects: &'a Objects, screen: &'a Screen, id: u32, rights: Rights) -> Outcome<Surface<'a>> {
    let mut found = surface(objects, screen, id, rights)?;
    if id == 0 {
        found.samples = 1;
    }
    Ok(found)
}

/// A rectangle of script within `width` and `height`: x, y, width, height.
pub fn within([x, y, w, h]: [i32; 4], (width, height): (u32, u32)) -> [u32; 4] {
    let part = |at: i32, len: i32, side: u32| {
        let start = i64::from(at).clamp(0, i64::from(side));
        let end = (i64::from(at) + i64::from(len)).clamp(start, i64::from(side));
        (start as u32, (end - start) as u32)
    };
    let ((x, w), (y, h)) = (part(x, w, width), part(y, h, height));
    [x, y, w, h]
}

/// The programs that this file draws with: they fill or copy a part of a picture, for each kind of number.
#[derive(Default)]
pub struct Tools {
    programs: HashMap<(bool, Base), Program>,
    pipelines: HashMap<(bool, Base, Setup), Pipeline>,
}

const FULL: &str = "#version 300 es
uniform vec4 at; out vec2 p;
void main() { vec2 c = vec2(gl_VertexID == 1 ? 2.0 : 0.0, gl_VertexID == 2 ? 2.0 : 0.0); p = at.xy + c * at.zw; gl_Position = vec4(c * 2.0 - 1.0, 0.0, 1.0); }";

impl Tools {
    fn program(&mut self, gpu: &mut Gpu, copies: bool, base: Base) -> Option<()> {
        if self.programs.contains_key(&(copies, base)) {
            return Some(());
        }
        let linked = if (copies, base) == (false, Base::Float) {
            lean_sys::shader::filler()
        } else {
            let letter = match base {
                Base::Int => "i",
                Base::Uint => "u",
                _ => "",
            };
            let head = format!("#version 300 es\nprecision highp float; precision highp int; in vec2 p; out highp {letter}vec4 c;");
            let source = if copies {
                let read = "if (any(lessThan(p, vec2(0.0))) || any(greaterThan(p, vec2(1.0)))) discard; c = texture(s, p);";
                format!("{head} uniform highp {letter}sampler2D s; void main() {{ {read} }}")
            } else {
                format!("{head} uniform highp {letter}vec4 v; void main() {{ c = v; }}")
            };
            let make = || {
                let (v, f) = (translate(Stage::Vertex, FULL, &[], 300).ok()?, translate(Stage::Fragment, &source, &[], 300).ok()?);
                link(&v, &f, &|_| None, Default::default()).ok()
            };
            stacker::maybe_grow(super::context::STACK, super::context::STACK + (1 << 20), make)?
        };
        self.programs.insert((copies, base), gpu.program(&linked).ok()?);
        Some(())
    }

    /// Draws all of a viewport.
    fn draw(&mut self, gpu: &mut Gpu, what: &Stamp) -> Outcome<()> {
        let base = what.color.map_or(Base::Float, |c| c.pixels.base());
        self.program(gpu, what.texture.is_some(), base).ok_or(OUT_OF_MEMORY)?;
        let mut colors = [None; COLORS];
        colors[0] = what.color;
        let depth = what.target.depth.map(|d| d.0.plan().pixels);
        let samples = what.target.size().ok_or(INVALID_OPERATION)?.2;
        let key = (what.texture.is_some(), base, Setup { inputs: Vec::new(), colors, depth, samples, captures: false });
        if !self.pipelines.contains_key(&key) {
            if self.pipelines.len() >= 64 {
                self.pipelines.clear();
            }
            let program = self.programs.get(&(key.0, base)).ok_or(OUT_OF_MEMORY)?;
            let made = gpu.pipeline(program, &key.2).map_err(|_| OUT_OF_MEMORY)?;
            self.pipelines.insert(key.clone(), made);
        }
        let write = what.stencil.map_or(0, |s| s.1);
        let side = Stencil { compare: 7, fail: 0, depth_fail: 0, pass: 2, read: 0xff, write };
        let state = gpu.depth_state(7, what.writes_depth, what.stencil.map(|_| [side; 2])).map_err(refused)?;
        let textures = what.texture.as_slice();
        gpu.draw_internal(&Draw {
            target: what.target,
            pipeline: self.pipelines.get(&key).ok_or(OUT_OF_MEMORY)?,
            depth: &state,
            sources: &[],
            constants: [&what.vertex, &what.fragment],
            blocks: [&[], &[]],
            textures: [&[], textures],
            viewport: [what.viewport[0], what.viewport[1], what.viewport[2], what.viewport[3], 0.0, 1.0],
            scissor: what.scissor,
            cull: 0,
            front_is_left: false,
            blend_color: [0.0; 4],
            stencil: [what.stencil.map_or(0, |s| s.0); 2],
            bias: [0.0; 2],
            shape: Shape::Triangles,
            vertices: Vertices::Row { first: 0, count: 3 },
            instances: 1,
        })
        .map_err(refused)
    }
}

/// What [`Tools::draw`] does.
struct Stamp<'a> {
    target: Target<'a>,
    color: Option<Color>,
    /// The registers of both shaders.
    vertex: [f32; 4],
    fragment: [f32; 4],
    texture: Option<(&'a Texture, &'a lean_sys::metal::Sampler)>,
    viewport: [f64; 4],
    scissor: [u32; 4],
    writes_depth: bool,
    /// The value, and which bits of it are written.
    stencil: Option<(u32, u32)>,
}

/// What `clear` and `clearBuffer` fill with. The colors are the bits of what each kind of picture has.
pub struct Fill {
    pub colors: [Option<[u32; 4]>; COLORS],
    pub depth: Option<f32>,
    pub stencil: Option<i32>,
}

impl Context {
    /// Has the screen begin empty if it was seen.
    pub(super) fn refresh(&mut self) -> Outcome<()> {
        if !self.seen {
            return Ok(());
        }
        // A failed clear must still be retried before the next read or draw.
        self.screen.empty(&mut self.gpu).map_err(refused)?;
        self.seen = false;
        self.screen.is_stale = false;
        Ok(())
    }

    /// Makes ready what is drawn on.
    pub(super) fn settle(&mut self) -> Outcome<()> {
        self.settle_frame(self.s.frame)
    }

    fn settle_frame(&mut self, id: u32) -> Outcome<()> {
        if id == 0 {
            return self.refresh();
        }
        self.objects.settle_frame(id, &mut self.gpu).map_err(refused)?;
        self.objects.surface(id, self.rights()).map(drop).map_err(|_| INVALID_FRAMEBUFFER_OPERATION)
    }

    /// Makes ready what is read.
    pub(super) fn settle_read(&mut self) -> Outcome<()> {
        self.settle_frame(self.s.read_frame)?;
        if self.s.read_frame == 0 {
            self.screen.settle(&mut self.gpu).map_err(refused)?;
        }
        Ok(())
    }

    /// What is read, after [`settle_read`](Self::settle_read).
    pub(super) fn read_surface(&self) -> Outcome<Surface<'_>> {
        reading(&self.objects, &self.screen, self.s.read_frame, self.rights())
    }

    /// Something was drawn.
    pub(super) fn drew(&mut self) {
        if self.s.frame == 0 {
            self.drawn = true;
            self.screen.is_stale = self.screen.many.is_some();
        }
    }

    pub(super) fn clear(&mut self, bits: u32) -> Outcome<()> {
        check(bits & !(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) == 0, INVALID_VALUE)?;
        self.settle()?;
        let mut fill = Fill { colors: [None; COLORS], depth: None, stencil: None };
        if bits & COLOR_BUFFER_BIT != 0 {
            let surface = surface(&self.objects, &self.screen, self.s.frame, self.rights())?;
            // Those with whole numbers have calls of their own.
            check(surface.formats.iter().flatten().all(|f| f.pixels.base() == Base::Float), INVALID_OPERATION)?;
            fill.colors = [Some(self.s.clear_color.map(f32::to_bits)); COLORS];
        }
        fill.depth = (bits & DEPTH_BUFFER_BIT != 0).then_some(self.s.clear_depth);
        fill.stencil = (bits & STENCIL_BUFFER_BIT != 0).then_some(self.s.clear_stencil);
        self.fill(&fill)
    }

    /// `clearBufferfv` and the like: buffer, its number, the kind of numbers (0 float, 1 int, 2 uint, 3 depth and stencil), numbers.
    pub(super) fn clear_buffer(&mut self, a: &Args) -> Outcome<()> {
        let (buffer, n, kind) = (a.u(0), a.i(1), a.u(2));
        let mut fill = Fill { colors: [None; COLORS], depth: None, stencil: None };
        self.settle()?;
        match (buffer, kind) {
            (COLOR, 0..=2) => {
                check((0..COLORS as i32).contains(&n), INVALID_VALUE)?;
                let base = [Base::Float, Base::Int, Base::Uint][kind as usize];
                let surface = surface(&self.objects, &self.screen, self.s.frame, self.rights())?;
                let format = surface.formats[n as usize];
                check(format.is_none_or(|f| f.pixels.base() == base), INVALID_OPERATION)?;
                fill.colors[n as usize] = Some([3, 4, 5, 6].map(|i| match kind {
                    0 => (a.f(i) as f32).to_bits(),
                    1 => a.i(i) as u32,
                    _ => a.u(i),
                }));
            }
            (DEPTH, 0) => fill.depth = Some(a.unit(3)),
            (STENCIL, 1) => fill.stencil = Some(a.i(3)),
            (DEPTH_STENCIL, 3) => (fill.depth, fill.stencil) = (Some(a.unit(3)), Some(a.i(4))),
            _ => return Err(INVALID_ENUM),
        }
        check(buffer == COLOR || n == 0, INVALID_VALUE)?;
        self.fill(&fill)
    }

    fn fill(&mut self, fill: &Fill) -> Outcome<()> {
        if self.s.discard {
            return Ok(());
        }
        let surface = surface(&self.objects, &self.screen, self.s.frame, self.rights())?;
        // Borrowed by parts, as drawing needs the rest.
        let (gpu, s, size) = (&mut self.gpu, &self.s, surface.size);
        let write = s.sides[0].write & 0xff;
        let depth = fill.depth.filter(|_| surface.depth && s.depth_write);
        let stencil = fill.stencil.filter(|_| surface.stencil && write != 0).map(|v| (v & 0xff) as u32);
        let area = if s.scissor_test { within(s.scissor, size) } else { [0, 0, size.0, size.1] };
        let mut target = surface.target;
        let mut values = [None; COLORS];
        for (i, value) in fill.colors.iter().enumerate() {
            let (Some(mut value), Some(format)) = (*value, surface.formats[i]) else { continue };
            // What has no alpha is solid.
            if format.base == RGB {
                value[3] = if format.pixels.base() == Base::Float { 1f32.to_bits() } else { 1 };
            }
            values[i] = Some((value, format)).filter(|_| s.mask.contains(&true));
        }
        if area[2] == 0 || area[3] == 0 || (values.iter().all(Option::is_none) && depth.is_none() && stencil.is_none()) {
            return Ok(());
        }
        let mask = |f: &Format| [s.mask[0], s.mask[1], s.mask[2], s.mask[3] || f.base == RGB];
        let all_parts = values.iter().flatten().all(|(_, f)| mask(f) == [true; 4]) && (stencil.is_none() || write == 0xff);
        if area == [0, 0, size.0, size.1] && all_parts {
            let number = |base: Base, v: u32| match base {
                Base::Int => f64::from(v as i32),
                Base::Uint => f64::from(v),
                _ => Some(f64::from(f32::from_bits(v))).filter(|v| v.is_finite()).unwrap_or(0.0),
            };
            let colors = values.map(|v| v.map(|(v, f)| v.map(|v| number(f.pixels.base(), v))));
            gpu.clear(&target, &colors, depth.map(f64::from), stencil).map_err(refused)?;
            self.drew();
            return Ok(());
        }
        let deep = target.depth.filter(|_| depth.is_some() || stencil.is_some());
        let whole = [0.0, 0.0, f64::from(size.0), f64::from(size.1)];
        let mut rest = (depth, stencil);
        for i in 0..COLORS {
            let (Some((value, format)), Some((texture, at))) = (values[i], surface.target.colors[i]) else { continue };
            target = Target::color(texture, at);
            target.depth = if i == 0 { deep } else { None };
            let (depth, stencil) = if i == 0 { std::mem::take(&mut rest) } else { (None, None) };
            let near = [depth.unwrap_or(0.0), 0.0, 0.0, 0.0];
            let is_float = format.pixels.base() == Base::Float;
            let what = Stamp {
                target,
                color: Some(Color { pixels: format.pixels, blend: None, mask: mask(format) }),
                vertex: if is_float { near } else { [0.0; 4] },
                fragment: value.map(f32::from_bits),
                texture: None,
                viewport: whole,
                scissor: area,
                writes_depth: depth.is_some() && is_float,
                stencil: stencil.map(|v| (v, write)),
            };
            self.tools.draw(gpu, &what)?;
            if !is_float {
                // The program for whole numbers does not know the depth.
                rest.0 = depth;
            }
        }
        if let (Some(deep), true) = (deep, rest.0.is_some() || rest.1.is_some()) {
            let what = Stamp {
                target: Target { depth: Some(deep), ..Target::default() },
                color: None,
                vertex: [rest.0.unwrap_or(0.0), 0.0, 0.0, 0.0],
                fragment: [0.0; 4],
                texture: None,
                viewport: whole,
                scissor: area,
                writes_depth: rest.0.is_some(),
                stencil: rest.1.map(|v| (v, write)),
            };
            self.tools.draw(gpu, &what)?;
        }
        self.drew();
        Ok(())
    }

    /// `blitFramebuffer`: two corners of what is read, two of what is drawn on, which parts, the filter.
    pub(super) fn blit(&mut self, a: &Args) -> Outcome<()> {
        let [from, to] = [0, 4].map(|n| [0, 1, 2, 3].map(|i| i64::from(a.i(n + i))));
        let (bits, filter) = (a.u(8), a.u(9));
        check(bits & !(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) == 0, INVALID_VALUE)?;
        check(matches!(filter, NEAREST | LINEAR), INVALID_ENUM)?;
        check(bits & (DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) == 0 || filter == NEAREST, INVALID_OPERATION)?;
        // Sizes that no picture has.
        let far = |v: &[i64; 4]| (v[2] - v[0]).abs().max((v[3] - v[1]).abs()) > 16384;
        check(!far(&from) && !far(&to), INVALID_VALUE)?;
        self.settle()?;
        self.settle_read()?;
        // Validate every requested attachment before either copy can modify it.
        let source = reading(&self.objects, &self.screen, self.s.read_frame, self.rights())?;
        let goal = surface(&self.objects, &self.screen, self.s.frame, self.rights())?;
        check(goal.samples == 1, INVALID_OPERATION)?;
        if let Some((picture, at, own)) = source.read.filter(|_| bits & COLOR_BUFFER_BIT != 0) {
            let base = own.pixels.base();
            check(goal.formats.iter().flatten().all(|f| f.pixels.base() == base), INVALID_OPERATION)?;
            check(base == Base::Float || filter == NEAREST, INVALID_OPERATION)?;
            let is_same = |t: &Texture, spot: Spot| std::ptr::eq(t, picture) && spot == at;
            check(!goal.target.colors.iter().flatten().any(|(t, spot)| is_same(t, *spot)), INVALID_OPERATION)?;
            if source.samples > 1 {
                let sized = |f: &Format| match f.internal {
                    RGBA if f.pixels == lean_sys::metal::Pixels::Rgba8 => RGBA8,
                    RGB if f.pixels == lean_sys::metal::Pixels::Rgba8 => RGB8,
                    other => other,
                };
                check(from == to && goal.formats.iter().flatten().all(|f| sized(f) == sized(own)), INVALID_OPERATION)?;
            }
        }
        if bits & (DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) != 0 {
            self.blit_depth(from, to, bits)?;
        }
        if bits & COLOR_BUFFER_BIT != 0 {
            self.blit_color(from, to, filter)?;
        }
        self.drew();
        Ok(())
    }

    fn blit_color(&mut self, from: [i64; 4], to: [i64; 4], filter: u32) -> Outcome<()> {
        let rights = self.rights();
        let source = reading(&self.objects, &self.screen, self.s.read_frame, rights)?;
        let goal = surface(&self.objects, &self.screen, self.s.frame, rights)?;
        let Some((picture, at, own)) = source.read else { return Ok(()) };
        let (gpu, s) = (&mut self.gpu, &self.s);
        let (sw, sh) = source.size;
        if from[0] == from[2] || from[1] == from[3] || to[0] == to[2] || to[1] == to[3] {
            return Ok(());
        }
        let mut one = None;
        if source.samples > 1 {
            let made = gpu.make(&Plan::flat(own.pixels, sw, sh)).map_err(refused)?;
            gpu.resolve(picture, &made, Spot::default()).map_err(refused)?;
            one = Some(made);
        }
        let (picture, at) = one.as_ref().map_or((picture, at), |t| (t, Spot::default()));
        let clip = if s.scissor_test { within(s.scissor, goal.size) } else { [0, 0, goal.size.0, goal.size.1] };
        // As it is, if nothing changes on the way and all of it is there.
        let inside = |r: [i64; 4], [x, y, w, h]: [u32; 4]| {
            r[0] >= x.into() && r[1] >= y.into() && r[2] <= i64::from(x + w) && r[3] <= i64::from(y + h)
        };
        let is_plain = from[2] - from[0] == to[2] - to[0] && from[3] - from[1] == to[3] - to[1] && from[2] > from[0] && from[3] > from[1];
        let is_inside = inside(from, [0, 0, sw, sh]) && inside(to, clip);
        let fits = |f: &Format| f.pixels == own.pixels && (f.base != RGB || own.base == RGB);
        let mut view = None;
        for (i, format) in goal.formats.iter().enumerate() {
            let (Some(format), Some((texture, spot))) = (format, goal.target.colors[i]) else { continue };
            if is_plain && is_inside && fits(format) && goal.samples == 1 {
                let area = [from[0] as u32, from[1] as u32, (from[2] - from[0]) as u32, (from[3] - from[1]) as u32];
                gpu.copy(picture, at, area, texture, spot, [to[0] as u32, to[1] as u32]).map_err(refused)?;
                continue;
            }
            if view.is_none() {
                let whole = picture.plan();
                view = Some(if whole.form == Form::Solid {
                    // There is no view of a slice.
                    let made = gpu.make(&Plan::flat(own.pixels, sw, sh)).map_err(refused)?;
                    gpu.copy(picture, at, [0, 0, sw, sh], &made, Spot::default(), [0, 0]).map_err(refused)?;
                    made
                } else {
                    gpu.part(picture, at.level..at.level + 1, Some(at.face)).map_err(refused)?
                });
            }
            let look = Look { min: filter, mag: filter, ..Look::BLACK };
            let sampler = gpu.sampler(&look.reading(false)).map_err(refused)?;
            // The part of the source for each part of the goal, from left to right and from below.
            let along = |a0: i64, a1: i64, b0: i64, b1: i64, side: u32| {
                let (a0, a1) = if b0 > b1 { (a1, a0) } else { (a0, a1) };
                (a0 as f32 / side as f32, (a1 - a0) as f32 / side as f32)
            };
            let ((x, w), (y, h)) = (along(from[0], from[2], to[0], to[2], sw), along(from[1], from[3], to[1], to[3], sh));
            let corner = |a: i64, b: i64| a.min(b).clamp(-32768, 32768) as f64;
            let what = Stamp {
                target: Target::color(texture, spot),
                color: Some(Color { pixels: format.pixels, blend: None, mask: [true, true, true, format.has_alpha() || format.base != RGB] }),
                vertex: [x, y, w, h],
                fragment: [0.0; 4],
                texture: view.as_ref().map(|v| (v, &sampler)),
                viewport: [corner(to[0], to[2]), corner(to[1], to[3]), (to[2] - to[0]).abs() as f64, (to[3] - to[1]).abs() as f64],
                scissor: clip,
                writes_depth: false,
                stencil: None,
            };
            self.tools.draw(gpu, &what)?;
        }
        Ok(())
    }

    fn blit_depth(&mut self, from: [i64; 4], to: [i64; 4], mask: u32) -> Outcome<()> {
        let rights = self.rights();
        let source = surface(&self.objects, &self.screen, self.s.read_frame, rights)?;
        let goal = surface(&self.objects, &self.screen, self.s.frame, rights)?;
        let depth = mask & DEPTH_BUFFER_BIT != 0 && source.depth && goal.depth;
        let stencil = mask & STENCIL_BUFFER_BIT != 0 && source.stencil && goal.stencil;
        if !depth && !stencil { return Ok(()); }
        let (a, at) = source.target.depth.ok_or(INVALID_OPERATION)?;
        let (b, there) = goal.target.depth.ok_or(INVALID_OPERATION)?;
        let format = |s: &Surface| match s.depth_format.map(|f| f.internal) {
            None | Some(DEPTH_STENCIL) => DEPTH24_STENCIL8,
            Some(name) => name,
        };
        check(format(&source) == format(&goal) && !(std::ptr::eq(a, b) && at == there), INVALID_OPERATION)?;
        check(source.samples == 1 || from == to, INVALID_OPERATION)?;
        let (w, h) = source.size;
        let clip = if self.s.scissor_test { within(self.s.scissor, goal.size) } else { [0, 0, goal.size.0, goal.size.1] };
        let whole = [0, 0, i64::from(w), i64::from(h)];
        if depth && (stencil || !a.plan().pixels.has_stencil()) && from == whole && to == whole
            && source.size == goal.size && clip == [0, 0, w, h] {
            if source.samples > 1 {
                return self.gpu.resolve(a, b, there).map_err(refused);
            }
            return self.gpu.copy(a, at, clip, b, there, [0, 0]).map_err(refused);
        }

        // Map destination pixel centres before clipping, including reversed rectangles.
        let axis = |i: usize, side: u32| {
            let (start, end) = (to[i], to[i + 2]);
            let (a, b) = (from[i], from[i + 2]);
            let mut pairs = Vec::new();
            if a == b || start == end { return pairs; }
            for j in clip[i]..clip[i] + clip[i + 2] {
                let v = i64::from(j);
                if !(start.min(end)..start.max(end)).contains(&v) { continue; }
                let x = a as f64 + (v as f64 + 0.5 - start as f64) * (b - a) as f64 / (end - start) as f64;
                if x >= 0.0 && x < f64::from(side) { pairs.push((x as usize, j as usize)); }
            }
            pairs
        };
        let (xs, ys) = (axis(0, w), axis(1, h));
        if xs.is_empty() || ys.is_empty() { return Ok(()); }
        let resolved;
        let src = if source.samples > 1 {
            resolved = self.gpu.make(&Plan::flat(a.plan().pixels, w, h)).map_err(refused)?;
            self.gpu.resolve(a, &resolved, Spot::default()).map_err(refused)?;
            (&resolved, Spot::default())
        } else { (a, at) };
        if depth { self.gpu.copy_plane(src, (b, there), false, &xs, &ys).map_err(refused)?; }
        if stencil { self.gpu.copy_plane(src, (b, there), true, &xs, &ys).map_err(refused)?; }
        Ok(())
    }

    // ----- reading -----

    /// `readPixels`: x, y, width, height, format, type. Into a copy of the array of script, or with a mode of 2 into the
    /// buffer for pixels from an offset on.
    pub(super) fn read_pixels(&mut self, a: &Args, into: Option<Vec<u8>>) -> Outcome<Option<Vec<u8>>> {
        let area = [a.i(0), a.i(1), a.i(2), a.i(3)];
        let (format, kind) = (a.u(4), a.u(5));
        check(area[2] >= 0 && area[3] >= 0, INVALID_VALUE)?;
        let old = matches!(format, ALPHA | RGB | RGBA)
            && matches!(kind, UNSIGNED_BYTE | UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1 | UNSIGNED_SHORT_5_6_5 | FLOAT | HALF_FLOAT_OES);
        check(old || self.has.is_two && pixels::size_of(format, kind).is_some(), INVALID_ENUM)?;
        self.settle_read()?;
        let (w, h) = (area[2] as usize, area[3] as usize);
        let (own, inside) = {
            let surface = self.read_surface()?;
            check(surface.samples == 1, INVALID_OPERATION)?;
            (surface.read.ok_or(INVALID_OPERATION)?.2, within(area, surface.size))
        };
        let near = pixels::reads(own);
        let is_float = near[0] == (RGBA, FLOAT);
        let floats = is_float && matches!(kind, FLOAT | HALF_FLOAT | HALF_FLOAT_OES) && (format == RGBA || format == near[1].0);
        check(near.contains(&(format, kind)) || floats, INVALID_OPERATION)?;
        let one = pixels::size_of(format, kind).ok_or(INVALID_OPERATION)?;
        let pack = &self.s.pack;
        let in_row = if pack.row > 0 { pack.row as usize } else { w };
        check((pack.skip[0] as usize).checked_add(w).is_some_and(|n| n <= in_row), INVALID_OPERATION)?;
        let stride = in_row.saturating_mul(one).checked_next_multiple_of(pack.alignment.max(1) as usize).ok_or(INVALID_OPERATION)?;
        let start = (pack.skip[1] as usize).saturating_mul(stride).saturating_add((pack.skip[0] as usize).saturating_mul(one));
        let end = if w == 0 || h == 0 { 0 } else { stride.saturating_mul(h - 1).saturating_add(w * one).saturating_add(start) };
        let packs = into.is_none();
        let place = self.s.buffers[PACK_PLACE];
        check(packs == (place != 0), INVALID_OPERATION)?;
        let offset = if packs { a.size(7)? } else { 0 };
        let mut into = match into {
            Some(into) => into,
            None => {
                let buffer = self.objects.buffers.get(&place).and_then(|b| b.data.as_ref()).ok_or(INVALID_OPERATION)?;
                self.gpu.settle(buffer).map_err(refused)?;
                offset.checked_add(end).and_then(|end| buffer.bytes().get(offset..end)).ok_or(INVALID_OPERATION)?.to_vec()
            }
        };
        check(end <= into.len(), INVALID_OPERATION)?;
        let [x, y, iw, ih] = inside;
        if iw > 0 && ih > 0 {
            let surface = surface(&self.objects, &self.screen, self.s.read_frame, self.rights())?;
            let (texture, at, _) = surface.read.ok_or(INVALID_OPERATION)?;
            let bytes = self.gpu.read(texture, at, inside).map_err(refused)?;
            // Not negative, as the part begins within.
            let (left, low) = ((i64::from(x) - i64::from(area[0])) as usize, (i64::from(y) - i64::from(area[1])) as usize);
            let mut line = Vec::with_capacity(iw as usize * one);
            for (i, from) in bytes.chunks_exact(own.pixels.size(iw, 1)).enumerate() {
                line.clear();
                pixels::give(own, format, kind, from, &mut line);
                let at = start + (low + i) * stride + left * one;
                if let Some(to) = into.get_mut(at..at + line.len()) {
                    to.copy_from_slice(&line);
                }
            }
        }
        if !packs {
            return Ok(Some(into));
        }
        if let Some(buffer) = self.objects.buffers.get_mut(&place) {
            buffer.rewritten.clear();
            if let Some(own) = &mut buffer.data {
                self.gpu.write(own, offset, &into).map_err(refused)?;
            }
        }
        Ok(None)
    }

    // ----- objects -----

    /// Which framebuffers a target means: that for drawing, that for reading.
    fn frame_target(&self, target: u32) -> Outcome<[bool; 2]> {
        match target {
            FRAMEBUFFER => Ok([true, true]),
            DRAW_FRAMEBUFFER if self.has.is_two => Ok([true, false]),
            READ_FRAMEBUFFER if self.has.is_two => Ok([false, true]),
            _ => Err(INVALID_ENUM),
        }
    }

    fn frame_at(&self, target: u32) -> Outcome<u32> {
        Ok(if self.frame_target(target)?[0] { self.s.frame } else { self.s.read_frame })
    }

    pub(super) fn bind_frame(&mut self, target: u32, id: u32) -> Outcome<()> {
        let [draws, reads] = self.frame_target(target)?;
        check(id == 0 || self.objects.frames.contains_key(&id), INVALID_OPERATION)?;
        if draws {
            self.s.frame = id;
        }
        if reads {
            self.s.read_frame = id;
        }
        if let Some(frame) = self.objects.frames.get_mut(&id) {
            frame.bound = true;
        }
        Ok(())
    }

    /// target, format, width, height, samples
    pub(super) fn storage(&mut self, a: &Args) -> Outcome<()> {
        check(a.u(0) == RENDERBUFFER, INVALID_ENUM)?;
        let format = self.rights().renderbuffer(a.u(1)).ok_or(INVALID_ENUM)?;
        let (w, h, samples) = (a.i(2), a.i(3), a.i(4));
        let sides = 0..=MAX_SIDE as i32;
        check(sides.contains(&w) && sides.contains(&h) && samples >= 0, INVALID_VALUE)?;
        check(samples <= 4 && (samples == 0 || format.pixels.base() == Base::Float), INVALID_OPERATION)?;
        let samples = match samples {
            0 => 1,
            1 | 2 => 2,
            _ => 4,
        };
        let size = (w as u32, h as u32);
        let render = self.objects.renders.get_mut(&self.s.render).ok_or(INVALID_OPERATION)?;
        (render.format, render.size, render.samples, render.store) = (format, size, samples, None);
        if w > 0 && h > 0 {
            let store = self.gpu.make(&Plan { samples, ..Plan::flat(format.pixels, size.0, size.1) }).map_err(refused)?;
            if format.base == RGB {
                self.gpu.clear(&Target::color(&store, Spot::default()), &only(Some([0.0, 0.0, 0.0, 1.0])), None, None).map_err(refused)?;
            }
            render.store = Some(store);
        }
        Ok(())
    }

    pub(super) fn render_value(&self, target: u32, name: u32) -> Outcome {
        check(target == RENDERBUFFER, INVALID_ENUM)?;
        let render = self.objects.renders.get(&self.s.render).ok_or(INVALID_OPERATION)?;
        Ok(Answer::Number(f64::from(match name {
            RENDERBUFFER_WIDTH => render.size.0,
            RENDERBUFFER_HEIGHT => render.size.1,
            RENDERBUFFER_INTERNAL_FORMAT => render.format.internal,
            RENDERBUFFER_RED_SIZE..=RENDERBUFFER_STENCIL_SIZE => render.format.bits()[(name - RENDERBUFFER_RED_SIZE) as usize],
            RENDERBUFFER_SAMPLES if self.has.is_two => if render.samples > 1 { render.samples } else { 0 },
            _ => return Err(INVALID_ENUM),
        })))
    }

    /// The places of a name for `attach`: the first, and a second one if there is one.
    fn places(&self, name: u32) -> Outcome<[usize; 2]> {
        let two = self.has.is_two;
        let many = two || self.rights().has(super::Extension::WEBGL_draw_buffers);
        match name {
            COLOR_ATTACHMENT0 => Ok([0; 2]),
            COLOR_ATTACHMENT0..=COLOR_ATTACHMENT15 if many => {
                let at = (name - COLOR_ATTACHMENT0) as usize;
                check(at < COLORS, INVALID_OPERATION)?;
                Ok([at; 2])
            }
            DEPTH_ATTACHMENT => Ok([DEPTH_PLACE; 2]),
            STENCIL_ATTACHMENT => Ok([STENCIL_PLACE; 2]),
            DEPTH_STENCIL_ATTACHMENT if two => Ok([DEPTH_PLACE, STENCIL_PLACE]),
            DEPTH_STENCIL_ATTACHMENT => Ok([BOTH_PLACE; 2]),
            _ => Err(INVALID_ENUM),
        }
    }

    fn attach(&mut self, target: u32, name: u32, what: Attached) -> Outcome<()> {
        let id = self.frame_at(target)?;
        let places = self.places(name)?;
        let frame = self.objects.frames.get_mut(&id).ok_or(INVALID_OPERATION)?;
        for place in places {
            frame.parts[place] = what;
        }
        Ok(())
    }

    /// target, place, `RENDERBUFFER`, renderbuffer
    pub(super) fn attach_render(&mut self, a: &Args) -> Outcome<()> {
        check(a.u(2) == RENDERBUFFER, INVALID_ENUM)?;
        let id = a.u(3);
        check(id == 0 || self.objects.renders.contains_key(&id), INVALID_OPERATION)?;
        self.attach(a.u(0), a.u(1), if id == 0 { Attached::None } else { Attached::Render(id) })
    }

    /// target, place, which image, texture, level
    pub(super) fn attach_texture(&mut self, a: &Args) -> Outcome<()> {
        let (form, face) = self.image_target(a.u(2), false)?;
        let (id, level) = (a.u(3), a.i(4));
        check(level == 0 || self.has.is_two && (0..=MAX_SIDE.ilog2() as i32).contains(&level), INVALID_VALUE)?;
        if id != 0 {
            check(self.objects.textures.get(&id).ok_or(INVALID_OPERATION)?.form == Some(form), INVALID_OPERATION)?;
        }
        self.attach(a.u(0), a.u(1), if id == 0 { Attached::None } else { Attached::Texture(id, level as u32, face as u32) })
    }

    /// target, place, texture, level, layer
    pub(super) fn attach_layer(&mut self, a: &Args) -> Outcome<()> {
        let (id, level, layer) = (a.u(2), a.i(3), a.i(4));
        if id == 0 {
            return self.attach(a.u(0), a.u(1), Attached::None);
        }
        let form = self.objects.textures.get(&id).ok_or(INVALID_OPERATION)?.form;
        check(matches!(form, Some(Form::Layers | Form::Solid)), INVALID_OPERATION)?;
        check((0..=MAX_SIDE.ilog2() as i32).contains(&level) && (0..2048).contains(&layer), INVALID_VALUE)?;
        self.attach(a.u(0), a.u(1), Attached::Texture(id, level as u32, layer as u32))
    }

    pub(super) fn frame_status(&mut self, target: u32) -> Outcome<u32> {
        let id = self.frame_at(target)?;
        if id == 0 {
            return Ok(FRAMEBUFFER_COMPLETE);
        }
        self.objects.settle_frame(id, &mut self.gpu).map_err(refused)?;
        Ok(self.objects.surface(id, self.rights()).err().unwrap_or(FRAMEBUFFER_COMPLETE))
    }

    /// target, place, name
    pub(super) fn frame_value(&mut self, a: &Args) -> Outcome {
        let id = self.frame_at(a.u(0))?;
        let name = a.u(2);
        let two = self.has.is_two;
        let answer = |v: u32| Ok(Answer::Number(v.into()));
        let of_format = |format: &Format| match name {
            FRAMEBUFFER_ATTACHMENT_RED_SIZE..=FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE => Some(format.bits()[(name - FRAMEBUFFER_ATTACHMENT_RED_SIZE) as usize]),
            FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE => Some(format.component()),
            FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => Some(if matches!(format.internal, SRGB8 | SRGB8_ALPHA8) { SRGB } else { LINEAR }),
            _ => None,
        };
        if id == 0 {
            check(two, INVALID_OPERATION)?;
            let (is_there, bits) = match a.u(1) {
                BACK => (true, formats::screen(self.has.alpha).bits()),
                DEPTH => (self.has.depth, [0, 0, 0, 0, 24, 0]),
                STENCIL => (self.has.stencil, [0, 0, 0, 0, 0, 8]),
                _ => return Err(INVALID_ENUM),
            };
            return match name {
                ATTACHMENT_OBJECT_TYPE => answer(if is_there { FRAMEBUFFER_DEFAULT } else { NONE }),
                FRAMEBUFFER_ATTACHMENT_RED_SIZE..=FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE => answer(bits[(name - FRAMEBUFFER_ATTACHMENT_RED_SIZE) as usize]),
                _ => of_format(formats::screen(true)).ok_or(INVALID_ENUM).and_then(answer),
            };
        }
        let [first, second] = self.places(a.u(1))?;
        let frame = self.objects.frames.get(&id).ok_or(INVALID_OPERATION)?;
        let part = frame.parts[first];
        check(part == frame.parts[second], INVALID_OPERATION)?;
        let texture = |id: u32| self.objects.textures.get(&id);
        match (name, part) {
            (ATTACHMENT_OBJECT_TYPE, Attached::None) => return answer(NONE),
            (ATTACHMENT_OBJECT_TYPE, Attached::Texture(..)) => return answer(TEXTURE),
            (ATTACHMENT_OBJECT_TYPE, Attached::Render(_)) => return answer(RENDERBUFFER),
            (ATTACHMENT_OBJECT_NAME, Attached::Texture(id, ..) | Attached::Render(id)) => return answer(id),
            (ATTACHMENT_TEXTURE_LEVEL, Attached::Texture(_, level, _)) => return answer(level),
            (ATTACHMENT_TEXTURE_CUBE_MAP_FACE, Attached::Texture(id, _, face)) => {
                let is_cube = texture(id).is_some_and(|t| t.form == Some(Form::Cube));
                return answer(if is_cube { TEXTURE_CUBE_MAP_POSITIVE_X + face } else { 0 });
            }
            (FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER, Attached::Texture(id, _, face)) if two => {
                let is_cube = texture(id).is_some_and(|t| t.form == Some(Form::Cube));
                return answer(if is_cube { 0 } else { face });
            }
            _ => {}
        }
        let format = match part {
            Attached::Texture(id, level, face) => {
                let texture = texture(id).ok_or(INVALID_OPERATION)?;
                let face = if texture.form == Some(Form::Cube) { face as usize } else { 0 };
                texture.image(face, level).map(|i| i.format)
            }
            Attached::Render(id) => self.objects.renders.get(&id).map(|r| r.format),
            Attached::None => None,
        };
        check(two, INVALID_ENUM)?;
        format.ok_or(INVALID_OPERATION).and_then(|f| of_format(f).ok_or(INVALID_ENUM)).and_then(answer)
    }

    /// The names of the buffers that are drawn on, in order.
    pub(super) fn draw_buffers(&mut self, a: &Args) -> Outcome<()> {
        check(a.0.len() <= COLORS, INVALID_VALUE)?;
        let is_one = |i: usize| a.u(i) == COLOR_ATTACHMENT0 + i as u32;
        let known = |v: u32| matches!(v, NONE | BACK | COLOR_ATTACHMENT0..=COLOR_ATTACHMENT15);
        check((0..a.0.len()).all(|i| known(a.u(i))), INVALID_ENUM)?;
        if self.s.frame == 0 {
            check(a.0.len() == 1 && matches!(a.u(0), NONE | BACK), INVALID_OPERATION)?;
            self.screen.draws = a.u(0) == BACK;
            return Ok(());
        }
        check((0..a.0.len()).all(|i| a.u(i) == NONE || is_one(i)), INVALID_OPERATION)?;
        let frame = self.objects.frames.get_mut(&self.s.frame).ok_or(INVALID_OPERATION)?;
        for (i, draws) in frame.draws.iter_mut().enumerate() {
            *draws = i < a.0.len() && is_one(i);
        }
        Ok(())
    }

    pub(super) fn read_buffer(&mut self, name: u32) -> Outcome<()> {
        check(matches!(name, NONE | BACK | COLOR_ATTACHMENT0..=COLOR_ATTACHMENT15), INVALID_ENUM)?;
        if self.s.read_frame == 0 {
            check(matches!(name, NONE | BACK), INVALID_OPERATION)?;
            self.screen.reads = name == BACK;
            return Ok(());
        }
        let at = name.wrapping_sub(COLOR_ATTACHMENT0);
        check(name == NONE || (at as usize) < COLORS, INVALID_OPERATION)?;
        let frame = self.objects.frames.get_mut(&self.s.read_frame).ok_or(INVALID_OPERATION)?;
        frame.reads = (name != NONE).then_some(at as u8);
        Ok(())
    }

    /// target, format, name: how many samples there can be.
    pub(super) fn format_value(&self, a: &Args) -> Outcome {
        check(a.u(0) == RENDERBUFFER && a.u(2) == SAMPLES, INVALID_ENUM)?;
        let format = self.rights().renderbuffer(a.u(1)).ok_or(INVALID_ENUM)?;
        let is_float = format.pixels.base() == Base::Float;
        Ok(Answer::Numbers(if is_float { vec![4.0, 2.0] } else { Vec::new() }))
    }
}
