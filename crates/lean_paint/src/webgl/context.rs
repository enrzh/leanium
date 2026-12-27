//! The state of a context, and the calls that read or change it. Those that draw are in [`draw`](super::draw).

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use lean_sys::metal::{DepthState, Gpu, Pipeline, Pixels, Plan, Program, Refused, Sampler, Setup, Spot, Stencil, Target, Texture, MAX_SIDE};
use lean_sys::shader::{link, translate, Base, Form, Stage, Wanted, LIMITS};

use super::names::*;
use super::objects::*;
use super::pixels::{self, Unpack};
use super::texts::Texts;
use super::{Answer, Attributes, Call, Data, Trouble};

/// Texture units of both stages.
pub const UNITS: usize = 32;
/// Objects of one kind.
const MOST_OBJECTS: usize = 1 << 16;
/// Bytes of the objects of all kinds together, without their content, which counts elsewhere.
const MOST_OBJECT_BYTES: usize = 64 << 20;
/// The stack that `translate` wants.
const STACK: usize = 16 << 20;
/// Shaders, and programs.
const MOST_SHADERS: usize = 1024;
/// Bytes of a shader. The translator takes no more.
const MOST_SOURCE: usize = 256 << 10;
/// Bytes that a program or a pipeline counts for besides its text. This is a guess, as the system does not say.
pub const PROGRAM: usize = 16 << 10;
/// Pictures that wait for the rest of their texture go to the graphics processor above this.
const MANY_WAITING: usize = 32 << 20;

/// A number of GL for what went wrong.
pub type Outcome<T = Answer> = Result<T, u32>;

pub fn refused(why: Refused) -> u32 {
    match why {
        Refused::Wrong => INVALID_OPERATION,
        Refused::Memory => OUT_OF_MEMORY,
        Refused::Lost => CONTEXT_LOST,
    }
}

/// The kinds of `create`, `remove` and `is`.
mod kind {
    pub const BUFFER: u32 = 0;
    pub const TEXTURE: u32 = 1;
    pub const RENDER: u32 = 2;
    pub const FRAME: u32 = 3;
    pub const SHADER: u32 = 4;
    pub const PROGRAM: u32 = 5;
}

/// A vertex attribute.
#[derive(Clone, Copy)]
pub struct Attrib {
    pub enabled: bool,
    pub buffer: u32,
    pub size: u32,
    pub kind: u32,
    pub normalized: bool,
    pub stride: u32,
    pub offset: usize,
    pub value: [f32; 4],
}

/// One side of the stencil test.
#[derive(Clone, Copy)]
pub struct Side {
    pub func: u32,
    pub reference: i32,
    pub mask: u32,
    pub ops: [u32; 3],
    pub write: u32,
}

pub struct State {
    pub blend: bool,
    pub cull: bool,
    pub depth_test: bool,
    pub dither: bool,
    pub offset_fill: bool,
    pub alpha_to_coverage: bool,
    pub coverage: bool,
    pub scissor_test: bool,
    pub stencil_test: bool,
    pub equations: [u32; 2],
    /// Source and destination for color, then for alpha.
    pub functions: [u32; 4],
    pub blend_color: [f32; 4],
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: i32,
    pub mask: [bool; 4],
    pub depth_func: u32,
    pub depth_write: bool,
    pub depth_range: [f32; 2],
    pub cull_face: u32,
    pub front_face: u32,
    pub line_width: f32,
    pub offset: [f32; 2],
    pub coverage_value: (f32, bool),
    pub scissor: [i32; 4],
    pub viewport: [i32; 4],
    pub sides: [Side; 2],
    pub hints: [u32; 2],
    pub pack: u32,
    pub unpack: Unpack,
    pub colorspace: u32,
    pub unit: usize,
    /// For each unit the flat texture and the cube.
    pub units: [[u32; 2]; UNITS],
    /// `ARRAY_BUFFER` and `ELEMENT_ARRAY_BUFFER`.
    pub buffers: [u32; 2],
    pub frame: u32,
    pub render: u32,
    pub program: u32,
    pub attribs: [Attrib; LIMITS.attributes as usize],
}

impl State {
    fn new(width: i32, height: i32) -> State {
        let side = Side { func: 0x207, reference: 0, mask: !0, ops: [KEEP; 3], write: !0 };
        let attrib = Attrib { enabled: false, buffer: 0, size: 4, kind: FLOAT, normalized: false, stride: 0, offset: 0, value: [0.0, 0.0, 0.0, 1.0] };
        State {
            blend: false,
            cull: false,
            depth_test: false,
            dither: true,
            offset_fill: false,
            alpha_to_coverage: false,
            coverage: false,
            scissor_test: false,
            stencil_test: false,
            equations: [FUNC_ADD; 2],
            functions: [1, 0, 1, 0],
            blend_color: [0.0; 4],
            clear_color: [0.0; 4],
            clear_depth: 1.0,
            clear_stencil: 0,
            mask: [true; 4],
            depth_func: 0x201,
            depth_write: true,
            depth_range: [0.0, 1.0],
            cull_face: BACK,
            front_face: CCW,
            line_width: 1.0,
            offset: [0.0; 2],
            coverage_value: (1.0, false),
            scissor: [0, 0, width, height],
            viewport: [0, 0, width, height],
            sides: [side; 2],
            hints: [DONT_CARE; 2],
            pack: 4,
            unpack: Unpack { alignment: 4, flip: false, premultiply: false },
            colorspace: BROWSER_DEFAULT,
            unit: 0,
            units: [[0; 2]; UNITS],
            buffers: [0; 2],
            frame: 0,
            render: 0,
            program: 0,
            attribs: [attrib; LIMITS.attributes as usize],
        }
    }

    fn capability(&mut self, name: u32) -> Option<&mut bool> {
        Some(match name {
            BLEND => &mut self.blend,
            CULL_FACE => &mut self.cull,
            DEPTH_TEST => &mut self.depth_test,
            DITHER => &mut self.dither,
            POLYGON_OFFSET_FILL => &mut self.offset_fill,
            SAMPLE_ALPHA_TO_COVERAGE => &mut self.alpha_to_coverage,
            SAMPLE_COVERAGE => &mut self.coverage,
            SCISSOR_TEST => &mut self.scissor_test,
            STENCIL_TEST => &mut self.stencil_test,
            _ => return None,
        })
    }
}

/// The drawing buffer.
pub struct Screen {
    pub color: Texture,
    pub depth: Option<Texture>,
}

impl Screen {
    pub fn target(&self) -> Target<'_> {
        Target { depth: self.depth.as_ref().map(|d| (d, Spot::default())), ..Target::color(&self.color, Spot::default()) }
    }
}

/// How a depth state is made: comparison, writing, stencil.
pub type DepthKey = (u8, bool, Option<[Stencil; 2]>);

/// A WebGL context.
pub struct Context {
    pub(super) gpu: Gpu,
    pub(super) has: Attributes,
    pub(super) s: State,
    pub(super) objects: Objects,
    pub(super) screen: Screen,
    /// Something was drawn on the screen that no canvas has yet.
    pub(super) drawn: bool,
    /// The screen was seen, so that the next one begins empty.
    pub(super) seen: bool,
    pub(super) samplers: HashMap<[u32; 4], Sampler>,
    pub(super) depths: HashMap<DepthKey, DepthState>,
    /// What textures that are not complete look like: a flat one and a cube.
    pub(super) black: [Option<Texture>; 2],
    /// Fills a part of a target, see `clear`.
    pub(super) filler: Option<Program>,
    pub(super) fillers: HashMap<Setup, Pipeline>,
    errors: Vec<u32>,
    lost: bool,
    links: u32,
    waiting: Rc<Cell<usize>>,
    /// What shaders and programs take.
    pub(super) texts: Texts,
}

/// The numbers of a call.
struct Args<'a>(&'a [f64]);

impl Args<'_> {
    fn f(&self, i: usize) -> f64 {
        self.0.get(i).copied().unwrap_or(0.0)
    }
    /// An enum, a number of an object or a mask.
    fn u(&self, i: usize) -> u32 {
        self.f(i) as u32
    }
    fn i(&self, i: usize) -> i32 {
        self.f(i) as i32
    }
    fn b(&self, i: usize) -> bool {
        self.f(i) != 0.0
    }
    fn unit(&self, i: usize) -> f32 {
        let v = self.f(i) as f32;
        if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
    }
    fn finite(&self, i: usize) -> f32 {
        let v = self.f(i) as f32;
        if v.is_finite() { v } else { 0.0 }
    }
    /// A size, which must not be negative.
    fn size(&self, i: usize) -> Outcome<usize> {
        let v = self.f(i);
        if v >= 0.0 { Ok(v as usize) } else { Err(INVALID_VALUE) }
    }
}

const DONE: Outcome = Ok(Answer::None);

fn number(v: impl Into<f64>) -> Outcome {
    Ok(Answer::Number(v.into()))
}

fn check(ok: bool, error: u32) -> Outcome<()> {
    if ok { Ok(()) } else { Err(error) }
}

fn is_func(v: u32) -> bool {
    (0x200..=0x207).contains(&v)
}

fn screen(gpu: &mut Gpu, has: Attributes, width: u32, height: u32) -> Result<Screen, Refused> {
    let (w, h) = (width.clamp(1, MAX_SIDE), height.clamp(1, MAX_SIDE));
    let color = gpu.texture(Form::Flat, w, h, 1)?;
    if !has.alpha {
        gpu.clear(&Target::color(&color, Spot::default()), &only(Some([0.0, 0.0, 0.0, 1.0])), None, None)?;
    }
    let depth = if has.depth || has.stencil { Some(gpu.make(&Plan::flat(Pixels::Depth32FStencil8, w, h))?) } else { None };
    Ok(Screen { color, depth })
}

impl Context {
    /// Opens the graphics processor and makes a drawing buffer. `None` if there is no way to it, or no memory, or
    /// if one of the `troubles` was noted. They are when work of this context fails or takes too long, even if that
    /// is found out only after it was dropped.
    pub fn new(width: u32, height: u32, has: Attributes, troubles: &[Trouble]) -> Option<Context> {
        let mut gpu = Gpu::open(troubles)?;
        let screen = screen(&mut gpu, has, width, height).ok()?;
        let (w, h) = screen.color.size();
        Some(Context {
            gpu,
            has,
            s: State::new(w as i32, h as i32),
            objects: Objects::default(),
            screen,
            drawn: true,
            seen: false,
            samplers: HashMap::new(),
            depths: HashMap::new(),
            black: [None, None],
            filler: None,
            fillers: HashMap::new(),
            errors: Vec::new(),
            lost: false,
            links: 0,
            waiting: Rc::default(),
            texts: Texts::default(),
        })
    }

    /// The size of the drawing buffer.
    pub fn size(&self) -> (u32, u32) {
        self.screen.color.size()
    }

    /// Whether the context is of no use any more.
    pub fn is_lost(&self) -> bool {
        self.lost || self.gpu.is_lost()
    }

    /// Bytes that it holds.
    pub fn bytes(&self) -> usize {
        self.gpu.bytes().saturating_add(self.waiting.get()).saturating_add(self.texts.bytes())
    }

    /// Does what a call asks for. What is wrong with it waits for `getError`.
    pub fn call(&mut self, call: Call, numbers: &[f64], data: Data) -> Answer {
        if !self.lost && self.gpu.is_lost() {
            // Another context of the site had trouble, or work failed since the last call.
            self.lose();
        }
        if call == Call::getError {
            return Answer::Number(if self.errors.is_empty() { NO_ERROR } else { self.errors.remove(0) }.into());
        }
        if self.lost {
            if call == Call::fail {
                self.fail(Args(numbers).u(0));
            }
            return Answer::None;
        }
        let outcome = self.run(call, &Args(numbers), data);
        if self.gpu.is_lost() {
            self.lose();
            return Answer::None;
        }
        outcome.unwrap_or_else(|error| {
            if error == CONTEXT_LOST {
                self.lose();
            } else {
                self.fail(error);
            }
            Answer::None
        })
    }

    fn fail(&mut self, error: u32) {
        if !self.errors.contains(&error) && self.errors.len() < 8 {
            self.errors.push(error);
        }
    }

    fn lose(&mut self) {
        self.lost = true;
        self.errors = vec![CONTEXT_LOST];
        // Its memory goes with it, but for the screen.
        self.objects = Objects::default();
        self.fillers.clear();
    }

    fn run(&mut self, call: Call, a: &Args, data: Data) -> Outcome {
        let s = &mut self.s;
        match call {
            Call::getError => {}
            Call::fail => return Err(a.u(0)),
            Call::resize => {
                self.screen = screen(&mut self.gpu, self.has, a.u(0), a.u(1)).map_err(refused)?;
                (self.drawn, self.seen) = (true, false);
                let (w, h) = self.size();
                return Ok(Answer::Numbers(vec![w.into(), h.into()]));
            }
            Call::sync => self.gpu.flush().map_err(refused)?,
            Call::finish => self.gpu.finish().map_err(refused)?,
            Call::lose => self.lose(),
            Call::create => self.create(a.u(0), a.u(1), a.u(2))?,
            Call::remove => self.remove(a.u(0), a.u(1)),
            Call::is => return Ok(Answer::Bool(self.is(a.u(0), a.u(1)))),

            // ----- state -----
            Call::activeTexture => {
                let unit = a.u(0).wrapping_sub(TEXTURE0) as usize;
                check(unit < UNITS, INVALID_ENUM)?;
                s.unit = unit;
            }
            Call::blendColor => s.blend_color = [0, 1, 2, 3].map(|i| a.unit(i)),
            Call::blendEquation => {
                let known = |v| matches!(v, FUNC_ADD | FUNC_SUBTRACT | FUNC_REVERSE_SUBTRACT);
                check(known(a.u(0)) && known(a.u(1)), INVALID_ENUM)?;
                s.equations = [a.u(0), a.u(1)];
            }
            Call::blendFunc => {
                let f = [0, 1, 2, 3].map(|i| a.u(i));
                let known = |v: u32, source: bool| matches!(v, 0 | 1 | 0x300..=0x307 | CONSTANT_COLOR..=ONE_MINUS_CONSTANT_ALPHA) || (source && v == SRC_ALPHA_SATURATE);
                check(known(f[0], true) && known(f[1], false) && known(f[2], true) && known(f[3], false), INVALID_ENUM)?;
                let color = |v| matches!(v, 0x8001 | 0x8002);
                let alpha = |v| matches!(v, 0x8003 | 0x8004);
                check(!(color(f[0]) && alpha(f[1]) || alpha(f[0]) && color(f[1])), INVALID_OPERATION)?;
                s.functions = f;
            }
            Call::clearColor => s.clear_color = [0, 1, 2, 3].map(|i| a.unit(i)),
            Call::clearDepth => s.clear_depth = a.unit(0),
            Call::clearStencil => s.clear_stencil = a.i(0),
            Call::colorMask => s.mask = [0, 1, 2, 3].map(|i| a.b(i)),
            Call::cullFace => {
                check(matches!(a.u(0), FRONT | BACK | FRONT_AND_BACK), INVALID_ENUM)?;
                s.cull_face = a.u(0);
            }
            Call::depthFunc => {
                check(is_func(a.u(0)), INVALID_ENUM)?;
                s.depth_func = a.u(0);
            }
            Call::depthMask => s.depth_write = a.b(0),
            Call::depthRange => {
                check(a.f(0) <= a.f(1), INVALID_OPERATION)?;
                s.depth_range = [a.unit(0), a.unit(1)];
            }
            Call::enable => *s.capability(a.u(0)).ok_or(INVALID_ENUM)? = a.b(1),
            Call::isEnabled => return s.capability(a.u(0)).map(|v| Answer::Bool(*v)).ok_or(INVALID_ENUM),
            Call::frontFace => {
                check(matches!(a.u(0), CW | CCW), INVALID_ENUM)?;
                s.front_face = a.u(0);
            }
            Call::hint => {
                check(matches!(a.u(1), DONT_CARE | FASTEST | NICEST), INVALID_ENUM)?;
                let place = match a.u(0) {
                    GENERATE_MIPMAP_HINT => 0,
                    FRAGMENT_SHADER_DERIVATIVE_HINT => 1,
                    _ => return Err(INVALID_ENUM),
                };
                s.hints[place] = a.u(1);
            }
            Call::lineWidth => {
                check(a.f(0) > 0.0, INVALID_VALUE)?;
                s.line_width = a.f(0) as f32;
            }
            Call::pixelStorei => match (a.u(0), a.i(1)) {
                (UNPACK_ALIGNMENT, v @ (1 | 2 | 4 | 8)) => s.unpack.alignment = v as u32,
                (PACK_ALIGNMENT, v @ (1 | 2 | 4 | 8)) => s.pack = v as u32,
                (UNPACK_ALIGNMENT | PACK_ALIGNMENT, _) => return Err(INVALID_VALUE),
                (UNPACK_FLIP_Y, v) => s.unpack.flip = v != 0,
                (UNPACK_PREMULTIPLY_ALPHA, v) => s.unpack.premultiply = v != 0,
                (UNPACK_COLORSPACE_CONVERSION, v) => {
                    check(matches!(v as u32, 0 | BROWSER_DEFAULT), INVALID_VALUE)?;
                    s.colorspace = v as u32;
                }
                _ => return Err(INVALID_ENUM),
            },
            Call::polygonOffset => s.offset = [a.finite(0), a.finite(1)],
            Call::sampleCoverage => s.coverage_value = (a.unit(0), a.b(1)),
            Call::scissor | Call::viewport => {
                check(a.i(2) >= 0 && a.i(3) >= 0, INVALID_VALUE)?;
                let area = [0, 1, 2, 3].map(|i| a.i(i));
                if call == Call::scissor {
                    s.scissor = area;
                } else {
                    let most = MAX_SIDE as i32;
                    s.viewport = [area[0], area[1], area[2].min(most), area[3].min(most)];
                }
            }
            Call::stencilFunc => {
                check(is_func(a.u(1)), INVALID_ENUM)?;
                for side in sides(&mut s.sides, a.u(0))? {
                    (side.func, side.reference, side.mask) = (a.u(1), a.i(2), a.u(3));
                }
            }
            Call::stencilMask => {
                for side in sides(&mut s.sides, a.u(0))? {
                    side.write = a.u(1);
                }
            }
            Call::stencilOp => {
                let ops = [1, 2, 3].map(|i| a.u(i));
                let known = |v: &u32| matches!(*v, 0 | KEEP | REPLACE | INCR | DECR | INVERT | INCR_WRAP | DECR_WRAP);
                check(ops.iter().all(known), INVALID_ENUM)?;
                for side in sides(&mut s.sides, a.u(0))? {
                    side.ops = ops;
                }
            }
            Call::getParameter => return self.parameter(a.u(0)),

            // ----- buffers and attributes -----
            Call::bindBuffer => {
                let (target, id) = (a.u(0), a.u(1));
                let place = buffer_target(target)?;
                if id != 0 {
                    let buffer = self.objects.buffers.get_mut(&id).ok_or(INVALID_OPERATION)?;
                    check(buffer.target == 0 || buffer.target == target, INVALID_OPERATION)?;
                    buffer.target = target;
                }
                s.buffers[place] = id;
            }
            Call::bufferData => {
                let place = buffer_target(a.u(0))?;
                check(matches!(a.u(1), STREAM_DRAW | STATIC_DRAW | DYNAMIC_DRAW), INVALID_ENUM)?;
                let len = a.size(2)?;
                let id = s.buffers[place];
                let gpu = &mut self.gpu;
                let buffer = self.objects.buffers.get_mut(&id).ok_or(INVALID_OPERATION)?;
                // The memory of the old one can be used again.
                buffer.data = None;
                buffer.usage = a.u(1);
                buffer.data = Some(
                    match &data {
                        Data::Bytes(bytes) => gpu.buffer_with(bytes),
                        _ => gpu.buffer(len),
                    }
                    .map_err(refused)?,
                );
            }
            Call::bufferSubData => {
                let id = s.buffers[buffer_target(a.u(0))?];
                let offset = a.size(1)?;
                let buffer = self.objects.buffers.get_mut(&id).ok_or(INVALID_OPERATION)?;
                let Data::Bytes(bytes) = &data else { return Err(INVALID_VALUE) };
                check(offset.checked_add(bytes.len()).is_some_and(|end| end <= buffer.size()), INVALID_VALUE)?;
                if let Some(own) = &mut buffer.data {
                    self.gpu.write(own, offset, bytes).map_err(refused)?;
                }
            }
            Call::getBufferParameter => {
                let id = s.buffers[buffer_target(a.u(0))?];
                let buffer = self.objects.buffers.get(&id).ok_or(INVALID_OPERATION)?;
                return match a.u(1) {
                    BUFFER_SIZE => number(buffer.size() as f64),
                    BUFFER_USAGE => number(buffer.usage),
                    _ => Err(INVALID_ENUM),
                };
            }
            Call::vertexAttribArray => s.attribs.get_mut(a.u(0) as usize).ok_or(INVALID_VALUE)?.enabled = a.b(1),
            Call::vertexAttrib => {
                s.attribs.get_mut(a.u(0) as usize).ok_or(INVALID_VALUE)?.value = [1, 2, 3, 4].map(|i| a.f(i) as f32);
            }
            Call::vertexAttribPointer => {
                let attrib = s.attribs.get_mut(a.u(0) as usize).ok_or(INVALID_VALUE)?;
                let (size, kind, stride, offset) = (a.i(1), a.u(2), a.i(4), a.f(5));
                check((1..=4).contains(&size) && (0..=255).contains(&stride) && offset >= 0.0, INVALID_VALUE)?;
                let one = match kind {
                    BYTE | UNSIGNED_BYTE => 1,
                    SHORT | UNSIGNED_SHORT => 2,
                    FLOAT => 4,
                    _ => return Err(INVALID_ENUM),
                };
                let offset = offset as usize;
                check(stride % one == 0 && offset % one as usize == 0, INVALID_OPERATION)?;
                check(s.buffers[0] != 0 || offset == 0, INVALID_OPERATION)?;
                *attrib = Attrib { buffer: s.buffers[0], size: size as u32, kind, normalized: a.b(3), stride: stride as u32, offset, ..*attrib };
            }
            Call::getVertexAttrib => {
                let attrib = s.attribs.get(a.u(0) as usize).ok_or(INVALID_VALUE)?;
                return match a.u(1) {
                    VERTEX_ATTRIB_ARRAY_BUFFER_BINDING => number(attrib.buffer),
                    VERTEX_ATTRIB_ARRAY_ENABLED => Ok(Answer::Bool(attrib.enabled)),
                    VERTEX_ATTRIB_ARRAY_SIZE => number(attrib.size),
                    VERTEX_ATTRIB_ARRAY_STRIDE => number(attrib.stride),
                    VERTEX_ATTRIB_ARRAY_TYPE => number(attrib.kind),
                    VERTEX_ATTRIB_ARRAY_NORMALIZED => Ok(Answer::Bool(attrib.normalized)),
                    CURRENT_VERTEX_ATTRIB => Ok(Answer::Numbers(attrib.value.map(f64::from).to_vec())),
                    _ => Err(INVALID_ENUM),
                };
            }
            Call::getVertexAttribOffset => return number(s.attribs.get(a.u(0) as usize).ok_or(INVALID_VALUE)?.offset as f64),

            // ----- shaders and programs -----
            Call::shaderSource => {
                let Data::Text(text) = data else { return Err(INVALID_VALUE) };
                check(text.len() <= MOST_SOURCE, OUT_OF_MEMORY)?;
                // A text can have more memory than it needs.
                let text = String::from(text.into_boxed_str());
                self.shader(a.u(0))?.shares[0] = None;
                let share = self.texts.count(text.len());
                let shader = self.shader(a.u(0))?;
                // Without room it has none, and not the old one, which is not counted any more.
                (shader.source, shader.shares[0]) = if share.is_some() { (text, share) } else { (String::new(), None) };
                check(shader.shares[0].is_some(), OUT_OF_MEMORY)?;
            }
            Call::compileShader => {
                let derivatives = a.b(1);
                let texts = self.texts.clone();
                let shader = self.shader(a.u(0))?;
                // What it was before may still be a part of a program, so that has a share of its own.
                (shader.done, shader.shares[1]) = (None, None);
                let stage = if shader.kind == VERTEX_SHADER { Stage::Vertex } else { Stage::Fragment };
                let known: &[&str] = if derivatives { &["GL_OES_standard_derivatives"] } else { &[] };
                // A page's thread may not have the stack for what is within each other in a shader.
                let done = stacker::maybe_grow(STACK, STACK + (1 << 20), || translate(stage, &shader.source, known, 100));
                (shader.done, shader.log) = match done {
                    Ok(done) => (Some(Rc::new(done)), String::new()),
                    Err(log) => (None, log),
                };
                shader.shares[1] = texts.count(shader.log.len() + shader.done.as_ref().map_or(0, |d| d.size()));
                if shader.shares[1].is_none() {
                    (shader.done, shader.log) = (None, "there is no memory for more shaders".into());
                    return Err(OUT_OF_MEMORY);
                }
            }
            Call::getShaderParameter => {
                let shader = self.shader(a.u(0))?;
                return match a.u(1) {
                    SHADER_TYPE => number(shader.kind),
                    DELETE_STATUS => Ok(Answer::Bool(shader.deleted)),
                    COMPILE_STATUS => Ok(Answer::Bool(shader.done.is_some())),
                    _ => Err(INVALID_ENUM),
                };
            }
            Call::getShaderInfoLog => return Ok(Answer::Text(self.shader(a.u(0))?.log.clone())),
            Call::getShaderSource => return Ok(Answer::Text(self.shader(a.u(0))?.source.clone())),
            Call::attachShader => {
                let (program, id) = (a.u(0), a.u(1));
                let kind = self.shader(id)?.kind;
                let own = self.program(program)?.shaders.clone();
                check(own.iter().all(|o| self.objects.shaders.get(o).is_none_or(|s| s.kind != kind)), INVALID_OPERATION)?;
                self.program(program)?.shaders.push(id);
            }
            Call::detachShader => {
                let list = &mut self.program(a.u(0))?.shaders;
                let at = list.iter().position(|s| *s == a.u(1)).ok_or(INVALID_OPERATION)?;
                list.remove(at);
                self.sweep();
            }
            Call::getAttachedShaders => {
                return Ok(Answer::Numbers(self.program(a.u(0))?.shaders.iter().map(|s| f64::from(*s)).collect()));
            }
            Call::bindAttribLocation => {
                let Data::Text(name) = data else { return Err(INVALID_VALUE) };
                check(a.u(1) < LIMITS.attributes, INVALID_VALUE)?;
                check(!name.starts_with("gl_"), INVALID_OPERATION)?;
                check(name.len() <= 256, INVALID_VALUE)?;
                let share = self.texts.count(name.len() + 64).ok_or(OUT_OF_MEMORY)?;
                let program = self.program(a.u(0))?;
                check(program.wanted.len() < 1024, OUT_OF_MEMORY)?;
                program.wanted.insert(name, (a.u(1), share));
            }
            Call::linkProgram => self.link_program(a.u(0))?,
            Call::validateProgram => {
                let program = self.program(a.u(0))?;
                program.valid = program.linked;
            }
            Call::useProgram => {
                let id = a.u(0);
                if id != 0 {
                    check(self.program(id)?.linked, INVALID_OPERATION)?;
                }
                self.s.program = id;
                self.sweep();
            }
            Call::getProgramParameter => {
                let program = self.program(a.u(0))?;
                let linked = program.ready.as_ref().map(|r| &r.linked);
                return match a.u(1) {
                    DELETE_STATUS => Ok(Answer::Bool(program.deleted)),
                    LINK_STATUS => Ok(Answer::Bool(program.linked)),
                    VALIDATE_STATUS => Ok(Answer::Bool(program.valid)),
                    ATTACHED_SHADERS => number(program.shaders.len() as f64),
                    ACTIVE_ATTRIBUTES => number(linked.map_or(0, |l| l.attributes.len()) as f64),
                    ACTIVE_UNIFORMS => number(linked.map_or(0, |l| l.uniforms.len()) as f64),
                    _ => Err(INVALID_ENUM),
                };
            }
            Call::getProgramInfoLog => return Ok(Answer::Text(self.program(a.u(0))?.log.clone())),
            Call::getActiveAttrib => {
                let input = self.program(a.u(0))?.ready.as_ref().and_then(|r| r.linked.attributes.get(a.u(1) as usize));
                let input = input.ok_or(INVALID_VALUE)?;
                return Ok(Answer::Info(input.name.to_string(), 1, type_name(input.ty)));
            }
            Call::getActiveUniform => {
                let uniform = self.program(a.u(0))?.ready.as_ref().and_then(|r| r.linked.uniforms.get(a.u(1) as usize));
                let uniform = uniform.ok_or(INVALID_VALUE)?;
                let end = if uniform.ty.array > 0 { "[0]" } else { "" };
                return Ok(Answer::Info(format!("{}{end}", uniform.name), uniform.ty.array.max(1), type_name(uniform.ty)));
            }
            Call::getAttribLocation => {
                let Data::Text(name) = data else { return Err(INVALID_VALUE) };
                let ready = self.ready(a.u(0))?;
                let input = ready.linked.attributes.iter().find(|i| *i.name == *name);
                return number(input.map_or(-1, |i| i.location as i32));
            }
            Call::getUniformLocation => {
                let Data::Text(name) = data else { return Err(INVALID_VALUE) };
                let ready = self.ready(a.u(0))?;
                let Some(at) = ready.find(&name) else { return DONE };
                return Ok(Answer::Numbers(vec![ready.serial.into(), at as f64]));
            }
            Call::uniform => self.uniform(a, data)?,
            Call::getUniform => {
                let ready = self.ready(a.u(0))?;
                check(ready.serial == a.u(1), INVALID_OPERATION)?;
                return ready.value(a.u(2) as usize).ok_or(INVALID_OPERATION).map(Answer::Numbers);
            }

            // ----- textures -----
            Call::bindTexture => {
                let place = texture_target(a.u(0))?;
                let id = a.u(1);
                if id != 0 {
                    let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
                    check(texture.cube.is_none_or(|c| c == (place == 1)), INVALID_OPERATION)?;
                    texture.cube = Some(place == 1);
                }
                s.units[s.unit][place] = id;
            }
            Call::texParameter => {
                let (name, value) = (a.u(1), a.u(2));
                let texture = self.texture(texture_target(a.u(0))?)?;
                let wraps = matches!(value, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT);
                match name {
                    TEXTURE_MIN_FILTER if matches!(value, NEAREST | LINEAR | NEAREST_MIPMAP_NEAREST..=LINEAR_MIPMAP_LINEAR) => texture.min = value,
                    TEXTURE_MAG_FILTER if matches!(value, NEAREST | LINEAR) => texture.mag = value,
                    TEXTURE_WRAP_S if wraps => texture.wrap[0] = value,
                    TEXTURE_WRAP_T if wraps => texture.wrap[1] = value,
                    _ => return Err(INVALID_ENUM),
                }
            }
            Call::getTexParameter => {
                let texture = self.texture(texture_target(a.u(0))?)?;
                return number(match a.u(1) {
                    TEXTURE_MIN_FILTER => texture.min,
                    TEXTURE_MAG_FILTER => texture.mag,
                    TEXTURE_WRAP_S => texture.wrap[0],
                    TEXTURE_WRAP_T => texture.wrap[1],
                    _ => return Err(INVALID_ENUM),
                });
            }
            Call::texImage2D => self.tex_image(a, data)?,
            Call::texSubImage2D => self.tex_sub_image(a, data)?,
            Call::copyTexImage2D => {
                let (target, level, format) = (a.u(0), a.i(1), a.u(2));
                let (w, h) = image_size(target, level, a.i(5), a.i(6))?;
                check(a.i(7) == 0, INVALID_VALUE)?;
                let pixels = self.copied(format, [a.i(3), a.i(4)], w, h)?;
                self.put_image(target, level as u32, Image { size: (w, h), format, place: self.memory(pixels)? })?;
            }
            Call::copyTexSubImage2D => {
                let (target, level) = (a.u(0), a.i(1));
                let (face, w, h, format) = self.sub_area(target, level, a.i(2), a.i(3), a.i(6), a.i(7))?;
                let pixels = self.copied(format, [a.i(4), a.i(5)], w, h)?;
                self.patch(target, face, level as u32, [a.i(2) as u32, a.i(3) as u32, w, h], &pixels)?;
            }
            Call::generateMipmap => {
                let place = texture_target(a.u(0))?;
                let id = s.units[s.unit][place];
                let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
                let base = texture.image(0, 0).ok_or(INVALID_OPERATION)?;
                let (size, format) = (base.size, base.format);
                check(size.0.is_power_of_two() && size.1.is_power_of_two(), INVALID_OPERATION)?;
                let same = |f| texture.image(f, 0).is_some_and(|i| i.size == size && i.format == format);
                check(place == 0 || (size.0 == size.1 && (0..6).all(same)), INVALID_OPERATION)?;
                texture.shrink(&mut self.gpu).map_err(refused)?;
            }

            // ----- framebuffers -----
            Call::bindFramebuffer => {
                check(a.u(0) == FRAMEBUFFER, INVALID_ENUM)?;
                let id = a.u(1);
                check(id == 0 || self.objects.frames.contains_key(&id), INVALID_OPERATION)?;
                s.frame = id;
                if let Some(frame) = self.objects.frames.get_mut(&id) {
                    frame.bound = true;
                }
            }
            Call::bindRenderbuffer => {
                check(a.u(0) == RENDERBUFFER, INVALID_ENUM)?;
                let id = a.u(1);
                check(id == 0 || self.objects.renders.contains_key(&id), INVALID_OPERATION)?;
                s.render = id;
                if let Some(render) = self.objects.renders.get_mut(&id) {
                    render.bound = true;
                }
            }
            Call::renderbufferStorage => {
                check(a.u(0) == RENDERBUFFER, INVALID_ENUM)?;
                let (format, w, h) = (a.u(1), a.i(2), a.i(3));
                let is_color = matches!(format, RGBA4 | RGB5_A1 | RGB565);
                check(is_color || matches!(format, DEPTH_COMPONENT16 | STENCIL_INDEX8 | DEPTH_STENCIL), INVALID_ENUM)?;
                let most = MAX_SIDE as i32;
                check((0..=most).contains(&w) && (0..=most).contains(&h), INVALID_VALUE)?;
                let size = (w as u32, h as u32);
                let gpu = &mut self.gpu;
                let render = self.objects.renders.get_mut(&s.render).ok_or(INVALID_OPERATION)?;
                (render.format, render.size, render.store) = (format, size, None);
                if w > 0 && h > 0 {
                    let pixels = if is_color { Pixels::Rgba8 } else { Pixels::Depth32FStencil8 };
                    let store = gpu.make(&Plan::flat(pixels, size.0, size.1)).map_err(refused)?;
                    if format == RGB565 {
                        gpu.clear(&Target::color(&store, Spot::default()), &only(Some(blank(format))), None, None).map_err(refused)?;
                    }
                    render.store = Some(store);
                }
            }
            Call::getRenderbufferParameter => {
                check(a.u(0) == RENDERBUFFER, INVALID_ENUM)?;
                let render = self.objects.renders.get(&s.render).ok_or(INVALID_OPERATION)?;
                let (color, alpha) = (matches!(render.format, RGBA4 | RGB5_A1 | RGB565), matches!(render.format, RGBA4 | RGB5_A1));
                let bits = |on: bool, n: u32| if on { n } else { 0 };
                return number(match a.u(1) {
                    RENDERBUFFER_WIDTH => render.size.0,
                    RENDERBUFFER_HEIGHT => render.size.1,
                    RENDERBUFFER_INTERNAL_FORMAT => render.format,
                    RENDERBUFFER_RED_SIZE | RENDERBUFFER_GREEN_SIZE | RENDERBUFFER_BLUE_SIZE => bits(color, 8),
                    RENDERBUFFER_ALPHA_SIZE => bits(alpha, 8),
                    RENDERBUFFER_DEPTH_SIZE => bits(matches!(render.format, DEPTH_COMPONENT16 | DEPTH_STENCIL), 24),
                    RENDERBUFFER_STENCIL_SIZE => bits(matches!(render.format, STENCIL_INDEX8 | DEPTH_STENCIL), 8),
                    _ => return Err(INVALID_ENUM),
                });
            }
            Call::framebufferRenderbuffer => {
                check(a.u(0) == FRAMEBUFFER && a.u(2) == RENDERBUFFER, INVALID_ENUM)?;
                let (place, id) = (attachment(a.u(1))?, a.u(3));
                check(id == 0 || self.objects.renders.contains_key(&id), INVALID_OPERATION)?;
                let frame = self.objects.frames.get_mut(&s.frame).ok_or(INVALID_OPERATION)?;
                frame.parts[place] = if id == 0 { Attached::None } else { Attached::Render(id) };
            }
            Call::framebufferTexture2D => {
                check(a.u(0) == FRAMEBUFFER, INVALID_ENUM)?;
                let (place, id) = (attachment(a.u(1))?, a.u(3));
                let (cube, face) = image_target(a.u(2))?;
                check(a.i(4) == 0, INVALID_VALUE)?;
                if id != 0 {
                    let texture = self.objects.textures.get(&id).ok_or(INVALID_OPERATION)?;
                    check(texture.cube == Some(cube), INVALID_OPERATION)?;
                }
                let frame = self.objects.frames.get_mut(&s.frame).ok_or(INVALID_OPERATION)?;
                frame.parts[place] = if id == 0 { Attached::None } else { Attached::Texture(id, face as u32) };
            }
            Call::checkFramebufferStatus => {
                check(a.u(0) == FRAMEBUFFER, INVALID_ENUM)?;
                let id = s.frame;
                if id == 0 {
                    return number(FRAMEBUFFER_COMPLETE);
                }
                self.objects.settle_frame(id, &mut self.gpu).map_err(refused)?;
                return number(self.objects.surface(id).err().unwrap_or(FRAMEBUFFER_COMPLETE));
            }
            Call::getFramebufferAttachmentParameter => {
                check(a.u(0) == FRAMEBUFFER, INVALID_ENUM)?;
                let place = attachment(a.u(1))?;
                let frame = self.objects.frames.get(&s.frame).ok_or(INVALID_OPERATION)?;
                return number(match (a.u(2), frame.parts[place]) {
                    (ATTACHMENT_OBJECT_TYPE, Attached::None) => 0,
                    (ATTACHMENT_OBJECT_TYPE, Attached::Texture(..)) => TEXTURE,
                    (ATTACHMENT_OBJECT_TYPE, Attached::Render(_)) => RENDERBUFFER,
                    (ATTACHMENT_OBJECT_NAME, Attached::Texture(id, _) | Attached::Render(id)) => id,
                    (ATTACHMENT_TEXTURE_LEVEL, Attached::Texture(..)) => 0,
                    (ATTACHMENT_TEXTURE_CUBE_MAP_FACE, Attached::Texture(id, face)) => {
                        let cube = self.objects.textures.get(&id).is_some_and(|t| t.cube == Some(true));
                        if cube { TEXTURE_CUBE_MAP_POSITIVE_X + face } else { 0 }
                    }
                    _ => return Err(INVALID_ENUM),
                });
            }

            Call::clear => self.clear(a.u(0))?,
            Call::drawArrays => self.draw_arrays(a.u(0), a.i(1), a.i(2))?,
            Call::drawElements => self.draw_elements(a.u(0), a.i(1), a.u(2), a.f(3))?,
            Call::readPixels => {
                let Data::Bytes(into) = data else { return Err(INVALID_VALUE) };
                return self.read_pixels([a.i(0), a.i(1), a.i(2), a.i(3)], a.u(4), a.u(5), into).map(Answer::Bytes);
            }
        }
        DONE
    }

    // ----- objects -----

    fn create(&mut self, kind: u32, id: u32, what: u32) -> Outcome<()> {
        let o = &mut self.objects;
        check(id != 0, INVALID_VALUE)?;
        let (count, most) = match kind {
            kind::BUFFER => (o.buffers.len(), MOST_OBJECTS),
            kind::TEXTURE => (o.textures.len(), MOST_OBJECTS),
            kind::RENDER => (o.renders.len(), MOST_OBJECTS),
            kind::FRAME => (o.frames.len(), MOST_OBJECTS),
            kind::SHADER => (o.shaders.len(), MOST_SHADERS),
            kind::PROGRAM => (o.programs.len(), MOST_SHADERS),
            _ => return Err(INVALID_ENUM),
        };
        check(count < most && o.bytes() < MOST_OBJECT_BYTES, OUT_OF_MEMORY)?;
        match kind {
            kind::BUFFER => drop(o.buffers.insert(id, BufferObject { target: 0, usage: STATIC_DRAW, data: None })),
            kind::TEXTURE => drop(o.textures.insert(id, Tex::new())),
            kind::RENDER => drop(o.renders.insert(id, Render { format: RGBA4, size: (0, 0), store: None, bound: false })),
            kind::FRAME => drop(o.frames.insert(id, Frame { parts: [Attached::None; 4], bound: false })),
            kind::SHADER => {
                check(matches!(what, VERTEX_SHADER | FRAGMENT_SHADER), INVALID_ENUM)?;
                o.shaders.insert(id, ShaderObject { kind: what, source: String::new(), done: None, shares: [None, None], log: String::new(), deleted: false });
            }
            kind::PROGRAM => drop(o.programs.insert(id, ProgramObject::default())),
            _ => return Err(INVALID_ENUM),
        }
        Ok(())
    }

    fn remove(&mut self, kind: u32, id: u32) {
        let (o, s) = (&mut self.objects, &mut self.s);
        if id == 0 {
            return;
        }
        let mut detach = |what: &dyn Fn(Attached) -> bool| {
            for frame in o.frames.values_mut() {
                for part in frame.parts.iter_mut().filter(|p| what(**p)) {
                    *part = Attached::None;
                }
            }
        };
        match kind {
            kind::BUFFER => {
                o.buffers.remove(&id);
                for bound in s.buffers.iter_mut().chain(s.attribs.iter_mut().map(|a| &mut a.buffer)).filter(|b| **b == id) {
                    *bound = 0;
                }
            }
            kind::TEXTURE => {
                detach(&|p| matches!(p, Attached::Texture(t, _) if t == id));
                o.textures.remove(&id);
                for bound in s.units.iter_mut().flatten().filter(|t| **t == id) {
                    *bound = 0;
                }
            }
            kind::RENDER => {
                detach(&|p| p == Attached::Render(id));
                o.renders.remove(&id);
                if s.render == id {
                    s.render = 0;
                }
            }
            kind::FRAME => {
                o.frames.remove(&id);
                if s.frame == id {
                    s.frame = 0;
                }
            }
            kind::SHADER => {
                if let Some(shader) = o.shaders.get_mut(&id) {
                    shader.deleted = true;
                }
                self.sweep();
            }
            kind::PROGRAM => {
                if let Some(program) = o.programs.get_mut(&id) {
                    program.deleted = true;
                }
                self.sweep();
            }
            _ => {}
        }
    }

    /// Drops the programs and shaders that were deleted and are not in use any more.
    fn sweep(&mut self) {
        let (o, current) = (&mut self.objects, self.s.program);
        if o.programs.values().any(|p| p.deleted) {
            o.programs.retain(|id, p| !p.deleted || *id == current);
        }
        if o.shaders.values().any(|s| s.deleted) {
            let programs = &o.programs;
            o.shaders.retain(|id, s| !s.deleted || programs.values().any(|p| p.shaders.contains(id)));
        }
    }

    fn is(&self, kind: u32, id: u32) -> bool {
        let o = &self.objects;
        match kind {
            kind::BUFFER => o.buffers.get(&id).is_some_and(|b| b.target != 0),
            kind::TEXTURE => o.textures.get(&id).is_some_and(|t| t.cube.is_some()),
            kind::RENDER => o.renders.get(&id).is_some_and(|r| r.bound),
            kind::FRAME => o.frames.get(&id).is_some_and(|f| f.bound),
            kind::SHADER => o.shaders.get(&id).is_some_and(|s| !s.deleted),
            kind::PROGRAM => o.programs.get(&id).is_some_and(|p| !p.deleted),
            _ => false,
        }
    }

    fn shader(&mut self, id: u32) -> Outcome<&mut ShaderObject> {
        self.objects.shaders.get_mut(&id).ok_or(INVALID_VALUE)
    }

    fn program(&mut self, id: u32) -> Outcome<&mut ProgramObject> {
        self.objects.programs.get_mut(&id).ok_or(INVALID_VALUE)
    }

    /// A program that was linked.
    fn ready(&mut self, id: u32) -> Outcome<&mut Ready> {
        let program = self.program(id)?;
        check(program.linked, INVALID_OPERATION)?;
        program.ready.as_mut().ok_or(INVALID_OPERATION)
    }

    fn link_program(&mut self, id: u32) -> Outcome<()> {
        let program = self.objects.programs.get(&id).ok_or(INVALID_VALUE)?;
        let of = |kind| {
            let mut own = program.shaders.iter().filter_map(|s| self.objects.shaders.get(s));
            own.find(|s| s.kind == kind).and_then(|s| s.done.clone())
        };
        let linked = match (of(VERTEX_SHADER), of(FRAGMENT_SHADER)) {
            (Some(v), Some(f)) => link(&v, &f, &|name| program.wanted.get(name).map(|w| w.0), Wanted::default()),
            _ => Err("a vertex shader and a fragment shader have to be attached and compiled".into()),
        };
        let serial = self.links.wrapping_add(1);
        self.links = serial;
        let made = linked.and_then(|linked| {
            // The text, what the compiler makes of it, the names and the values.
            let names: usize = linked.uniforms.iter().map(|u| u.name.len() + 64).sum();
            let values: usize = linked.registers().iter().map(|r| *r as usize * 16).sum();
            let share = self.texts.count(linked.source().len() * 2 + PROGRAM + names + values).ok_or("there is no memory for more programs")?;
            let own = self.gpu.program(&linked)?;
            let mut locations = Vec::new();
            for (i, u) in linked.uniforms.iter().enumerate() {
                locations.extend((0..u.ty.array.max(1)).map(|n| (i, n)));
            }
            Ok(Ready {
                serial,
                program: own,
                pipelines: HashMap::new(),
                values: linked.registers().map(|r| vec![0.0; r as usize * 4]),
                units: [vec![0; linked.samplers()[0].len()], vec![0; linked.samplers()[1].len()]],
                locations,
                linked,
                share,
                pipeline_shares: Vec::new(),
            })
        });
        let program = self.program(id)?;
        program.valid = false;
        match made {
            Ok(ready) => (program.ready, program.linked, program.log) = (Some(ready), true, String::new()),
            // What is in use stays so.
            Err(log) => (program.linked, program.log) = (false, log),
        }
        Ok(())
    }

    /// `uniform`: serial, location, whether they are integers, columns, rows, and the numbers if there is no data.
    fn uniform(&mut self, a: &Args, data: Data) -> Outcome<()> {
        let (integers, cols, rows) = (a.b(2), a.u(3), a.u(4));
        // The bits of integers or floats, as no float has room for all integers.
        let values: Vec<u32> = match &data {
            Data::Bytes(b) => b.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect(),
            _ if integers => a.0.iter().skip(5).map(|v| (*v as i32) as u32).collect(),
            _ => a.0.iter().skip(5).map(|v| (*v as f32).to_bits()).collect(),
        };
        let one = cols.checked_mul(rows).ok_or(INVALID_VALUE)? as usize;
        check((1..=16).contains(&one) && !values.is_empty() && values.len() % one == 0, INVALID_VALUE)?;
        let program = self.objects.programs.get_mut(&self.s.program).ok_or(INVALID_OPERATION)?;
        let ready = program.ready.as_mut().filter(|r| r.serial == a.u(0)).ok_or(INVALID_OPERATION)?;
        let (index, first) = *ready.locations.get(a.u(1) as usize).ok_or(INVALID_OPERATION)?;
        let uniform = ready.linked.uniforms.get(index).ok_or(INVALID_OPERATION)?;
        let ty = uniform.ty;
        check(ty.array > 0 || values.len() == one, INVALID_OPERATION)?;
        check((u32::from(ty.cols), u32::from(ty.rows)) == (cols, rows), INVALID_OPERATION)?;
        let fits = match ty.base {
            Base::Bool => true,
            Base::Float => !integers,
            _ => integers,
        };
        check(fits, INVALID_OPERATION)?;
        if ty.is_sampler() {
            check(values.iter().all(|v| (*v as usize) < UNITS), INVALID_VALUE)?;
        }
        let elements = values.chunks_exact(one).zip(first..ty.array.max(1));
        for (value, element) in elements {
            for stage in 0..2 {
                let Some(at) = uniform.at[stage] else { continue };
                if ty.is_sampler() {
                    if let Some(unit) = ready.units[stage].get_mut((at + element) as usize) {
                        *unit = value[0];
                    }
                    continue;
                }
                for (col, column) in value.chunks_exact(rows as usize).enumerate() {
                    let register = (at + element * cols) as usize + col;
                    let Some(to) = ready.values[stage].get_mut(register * 4..register * 4 + rows as usize) else { continue };
                    for (to, from) in to.iter_mut().zip(column) {
                        let is_set = if integers { *from != 0 } else { f32::from_bits(*from) != 0.0 };
                        *to = if ty.base == Base::Bool { f32::from(u8::from(is_set)) } else { f32::from_bits(*from) };
                    }
                }
            }
        }
        Ok(())
    }

    // ----- textures -----

    /// The texture that is bound to the active unit.
    fn texture(&mut self, place: usize) -> Outcome<&mut Tex> {
        let id = self.s.units[self.s.unit][place];
        self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)
    }

    fn memory(&self, pixels: Vec<u8>) -> Outcome<Place> {
        Waiting::new(pixels, &self.waiting).map(Place::Memory).ok_or(OUT_OF_MEMORY)
    }

    fn put_image(&mut self, target: u32, level: u32, image: Image) -> Outcome<()> {
        let (cube, face) = image_target(target)?;
        let many = self.waiting.get() > MANY_WAITING;
        let id = self.s.units[self.s.unit][usize::from(cube)];
        let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
        texture.set_image(face, level, image);
        if many {
            texture.settle(&mut self.gpu).map_err(refused)?;
        }
        Ok(())
    }

    /// target, level, internal format, width, height, border, format, type, whether the data is a whole picture
    fn tex_image(&mut self, a: &Args, data: Data) -> Outcome<()> {
        let (target, level, format, kind) = (a.u(0), a.i(1), a.u(6), a.u(7));
        let (w, h) = image_size(target, level, a.i(3), a.i(4))?;
        check(a.i(5) == 0, INVALID_VALUE)?;
        check_format(format, kind)?;
        check(a.u(2) == format, INVALID_OPERATION)?;
        let (cube, _) = image_target(target)?;
        self.texture(usize::from(cube))?;
        let place = match &data {
            Data::Bytes(bytes) => {
                let pixels = pixels::unpack(format, kind, w, h, bytes, self.s.unpack, a.b(8)).ok_or(INVALID_OPERATION)?;
                self.memory(pixels)?
            }
            _ => Place::Zero,
        };
        self.put_image(target, level as u32, Image { size: (w, h), format, place })
    }

    /// The face, size and format that a part of an image has.
    fn sub_area(&mut self, target: u32, level: i32, x: i32, y: i32, w: i32, h: i32) -> Outcome<(usize, u32, u32, u32)> {
        let (cube, face) = image_target(target)?;
        check(x >= 0 && y >= 0, INVALID_VALUE)?;
        check((0..=MAX_SIDE.ilog2() as i32).contains(&level) && w >= 0 && h >= 0, INVALID_VALUE)?;
        let image = self.texture(usize::from(cube))?.image(face, level as u32).ok_or(INVALID_OPERATION)?;
        let fits = |at: i32, len: i32, side: u32| i64::from(at) + i64::from(len) <= i64::from(side);
        check(fits(x, w, image.size.0) && fits(y, h, image.size.1), INVALID_VALUE)?;
        Ok((face, w as u32, h as u32, image.format))
    }

    /// target, level, x, y, width, height, format, type, whether the data is a whole picture
    fn tex_sub_image(&mut self, a: &Args, data: Data) -> Outcome<()> {
        let (target, level, format, kind) = (a.u(0), a.i(1), a.u(6), a.u(7));
        check_format(format, kind)?;
        let (face, w, h, own) = self.sub_area(target, level, a.i(2), a.i(3), a.i(4), a.i(5))?;
        check(own == format, INVALID_OPERATION)?;
        let Data::Bytes(bytes) = &data else { return Err(INVALID_VALUE) };
        let pixels = pixels::unpack(format, kind, w, h, bytes, self.s.unpack, a.b(8)).ok_or(INVALID_OPERATION)?;
        self.patch(target, face, level as u32, [a.i(2) as u32, a.i(3) as u32, w, h], &pixels)
    }

    /// Replaces a part of an image that is known to have it.
    fn patch(&mut self, target: u32, face: usize, level: u32, area: [u32; 4], pixels: &[u8]) -> Outcome<()> {
        let [x, y, w, h] = area;
        if w == 0 || h == 0 {
            return Ok(());
        }
        let (cube, _) = image_target(target)?;
        let id = self.s.units[self.s.unit][usize::from(cube)];
        let waiting = self.waiting.clone();
        let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
        texture.settle(&mut self.gpu).map_err(refused)?;
        let image = texture.image(face, level).ok_or(INVALID_OPERATION)?;
        if matches!(image.place, Place::Store) {
            let store = texture.store().ok_or(INVALID_OPERATION)?;
            let at = Spot { level, face: face as u32 };
            return self.gpu.upload(store, at, area, 1, pixels).map_err(refused);
        }
        // It does not fit the others yet.
        let image = texture.image_mut(face, level).ok_or(INVALID_OPERATION)?;
        let (width, height) = (image.size.0 as usize, image.size.1 as usize);
        if matches!(image.place, Place::Zero) {
            let one = blank(image.format).map(|v| (v * 255.0) as u8);
            image.place = Place::Memory(Waiting::new(one.repeat(width * height), &waiting).ok_or(OUT_OF_MEMORY)?);
        }
        if let Place::Memory(memory) = &mut image.place {
            let rows = memory.bytes.chunks_exact_mut(width * 4).skip(y as usize);
            for (to, from) in rows.zip(pixels.chunks_exact(w as usize * 4)) {
                if let Some(to) = to.get_mut(x as usize * 4..(x + w) as usize * 4) {
                    to.copy_from_slice(from);
                }
            }
        }
        Ok(())
    }

    /// Pixels of the framebuffer for a texture. Those outside of it are zero.
    fn copied(&mut self, format: u32, at: [i32; 2], w: u32, h: u32) -> Outcome<Vec<u8>> {
        check(matches!(format, ALPHA | RGB | RGBA | LUMINANCE | LUMINANCE_ALPHA), INVALID_ENUM)?;
        let mut pixels = vec![0; w as usize * h as usize * 4];
        let from = self.read_area([at[0], at[1], w as i32, h as i32], &mut pixels, w as usize * 4)?;
        check(pixels::has_alpha(from) || !pixels::has_alpha(format), INVALID_OPERATION)?;
        for p in pixels.chunks_exact_mut(4) {
            let c = pixels::reduce(format, [p[0], p[1], p[2], p[3]]);
            p.copy_from_slice(&c);
        }
        Ok(pixels)
    }

    // ----- getParameter -----

    fn parameter(&mut self, name: u32) -> Outcome {
        let s = &mut self.s;
        if let Some(on) = s.capability(name) {
            return Ok(Answer::Bool(*on));
        }
        let list = |v: &[f64]| Ok(Answer::Numbers(v.to_vec()));
        let floats = |v: &[f32]| Ok(Answer::Numbers(v.iter().map(|v| f64::from(*v)).collect()));
        let ints = |v: &[i32]| Ok(Answer::Numbers(v.iter().map(|v| f64::from(*v)).collect()));
        let side = |name: u32, front: u32, back: u32| if name == front { Some(0) } else if name == back { Some(1) } else { None };
        for (front, back, field) in [
            (STENCIL_FUNC, STENCIL_BACK_FUNC, 0),
            (STENCIL_REF, STENCIL_BACK_REF, 1),
            (STENCIL_VALUE_MASK, STENCIL_BACK_VALUE_MASK, 2),
            (STENCIL_WRITEMASK, STENCIL_BACK_WRITEMASK, 3),
            (STENCIL_FAIL, STENCIL_BACK_FAIL, 4),
            (STENCIL_PASS_DEPTH_FAIL, STENCIL_BACK_PASS_DEPTH_FAIL, 5),
            (STENCIL_PASS_DEPTH_PASS, STENCIL_BACK_PASS_DEPTH_PASS, 6),
        ] {
            let Some(which) = side(name, front, back) else { continue };
            let side = &s.sides[which];
            return match field {
                0 => number(side.func),
                1 => number(side.reference),
                2 => number(side.mask),
                3 => number(side.write),
                n => number(side.ops[n - 4]),
            };
        }
        match name {
            ACTIVE_TEXTURE => return number(TEXTURE0 + s.unit as u32),
            ALIASED_LINE_WIDTH_RANGE => return list(&[1.0, 1.0]),
            ALIASED_POINT_SIZE_RANGE => return list(&[1.0, 511.0]),
            ARRAY_BUFFER_BINDING => return number(s.buffers[0]),
            ELEMENT_ARRAY_BUFFER_BINDING => return number(s.buffers[1]),
            BLEND_COLOR => return floats(&s.blend_color),
            BLEND_EQUATION_RGB => return number(s.equations[0]),
            BLEND_EQUATION_ALPHA => return number(s.equations[1]),
            BLEND_SRC_RGB => return number(s.functions[0]),
            BLEND_DST_RGB => return number(s.functions[1]),
            BLEND_SRC_ALPHA => return number(s.functions[2]),
            BLEND_DST_ALPHA => return number(s.functions[3]),
            COLOR_CLEAR_VALUE => return floats(&s.clear_color),
            COLOR_WRITEMASK => return list(&s.mask.map(|m| f64::from(u8::from(m)))),
            CULL_FACE_MODE => return number(s.cull_face),
            CURRENT_PROGRAM => return number(s.program),
            DEPTH_CLEAR_VALUE => return number(s.clear_depth),
            DEPTH_FUNC => return number(s.depth_func),
            DEPTH_RANGE => return floats(&s.depth_range),
            DEPTH_WRITEMASK => return Ok(Answer::Bool(s.depth_write)),
            FRAMEBUFFER_BINDING => return number(s.frame),
            RENDERBUFFER_BINDING => return number(s.render),
            FRONT_FACE => return number(s.front_face),
            GENERATE_MIPMAP_HINT => return number(s.hints[0]),
            FRAGMENT_SHADER_DERIVATIVE_HINT => return number(s.hints[1]),
            IMPLEMENTATION_COLOR_READ_FORMAT => return number(RGBA),
            IMPLEMENTATION_COLOR_READ_TYPE => return number(UNSIGNED_BYTE),
            LINE_WIDTH => return number(s.line_width),
            MAX_COMBINED_TEXTURE_IMAGE_UNITS => return number(UNITS as u32),
            MAX_TEXTURE_IMAGE_UNITS | MAX_VERTEX_TEXTURE_IMAGE_UNITS => return number(LIMITS.textures),
            MAX_CUBE_MAP_TEXTURE_SIZE | MAX_TEXTURE_SIZE | MAX_RENDERBUFFER_SIZE => return number(MAX_SIDE),
            MAX_FRAGMENT_UNIFORM_VECTORS | MAX_VERTEX_UNIFORM_VECTORS => return number(LIMITS.uniforms),
            MAX_VARYING_VECTORS => return number(LIMITS.varyings),
            MAX_VERTEX_ATTRIBS => return number(LIMITS.attributes),
            MAX_VIEWPORT_DIMS => return ints(&[MAX_SIDE as i32; 2]),
            PACK_ALIGNMENT => return number(s.pack),
            UNPACK_ALIGNMENT => return number(s.unpack.alignment),
            UNPACK_FLIP_Y => return Ok(Answer::Bool(s.unpack.flip)),
            UNPACK_PREMULTIPLY_ALPHA => return Ok(Answer::Bool(s.unpack.premultiply)),
            UNPACK_COLORSPACE_CONVERSION => return number(s.colorspace),
            POLYGON_OFFSET_FACTOR => return number(s.offset[0]),
            POLYGON_OFFSET_UNITS => return number(s.offset[1]),
            SAMPLE_BUFFERS | SAMPLES => return number(0u32),
            SAMPLE_COVERAGE_VALUE => return number(s.coverage_value.0),
            SAMPLE_COVERAGE_INVERT => return Ok(Answer::Bool(s.coverage_value.1)),
            SCISSOR_BOX => return ints(&s.scissor),
            VIEWPORT => return ints(&s.viewport),
            STENCIL_CLEAR_VALUE => return number(s.clear_stencil),
            SUBPIXEL_BITS => return number(8u32),
            TEXTURE_BINDING_2D => return number(s.units[s.unit][0]),
            TEXTURE_BINDING_CUBE_MAP => return number(s.units[s.unit][1]),
            RED_BITS | GREEN_BITS | BLUE_BITS | ALPHA_BITS | DEPTH_BITS | STENCIL_BITS => {}
            _ => return Err(INVALID_ENUM),
        }
        // Of what is drawn on now.
        let (color, alpha, depth, stencil) = if s.frame == 0 {
            (true, self.has.alpha, self.has.depth, self.has.stencil)
        } else {
            self.objects.settle_frame(s.frame, &mut self.gpu).map_err(refused)?;
            match self.objects.surface(s.frame) {
                Ok(f) => (f.format.is_some(), f.format.is_some_and(pixels::has_alpha), f.depth, f.stencil),
                Err(_) => (false, false, false, false),
            }
        };
        let bits = |on: bool, n: u32| number(if on { n } else { 0 });
        match name {
            ALPHA_BITS => bits(alpha, 8),
            DEPTH_BITS => bits(depth, 24),
            STENCIL_BITS => bits(stencil, 8),
            _ => bits(color, 8),
        }
    }
}

impl Ready {
    /// The location of a uniform, by its name in GLSL.
    fn find(&self, name: &str) -> Option<usize> {
        let place = |name: &str, element: u32| {
            let i = self.linked.uniforms.iter().position(|u| u.name == name)?;
            self.locations.iter().position(|l| *l == (i, element))
        };
        if let Some(at) = place(name, 0) {
            return Some(at);
        }
        let (base, element) = name.strip_suffix(']')?.rsplit_once('[')?;
        let element: u32 = element.parse().ok()?;
        let is_array = self.linked.uniforms.iter().any(|u| u.name == base && u.ty.array > 0);
        if is_array { place(base, element) } else { None }
    }

    /// The type of the uniform at a location, and its value there.
    fn value(&self, location: usize) -> Option<Vec<f64>> {
        let (index, element) = *self.locations.get(location)?;
        let uniform = self.linked.uniforms.get(index)?;
        let ty = uniform.ty;
        let mut out = vec![f64::from(type_name(ty))];
        let stage = usize::from(uniform.at[0].is_none());
        let at = uniform.at[stage]?;
        if ty.is_sampler() {
            out.push(f64::from(*self.units[stage].get((at + element) as usize)?));
            return Some(out);
        }
        for col in 0..u32::from(ty.cols) {
            let register = (at + element * u32::from(ty.cols) + col) as usize;
            let values = self.values[stage].get(register * 4..register * 4 + usize::from(ty.rows))?;
            out.extend(values.iter().map(|v| if ty.base == Base::Int { f64::from(v.to_bits() as i32) } else { f64::from(*v) }));
        }
        Some(out)
    }
}

/// Those of the two sides that a call means.
fn sides(all: &mut [Side; 2], face: u32) -> Outcome<&mut [Side]> {
    match face {
        FRONT => Ok(&mut all[..1]),
        BACK => Ok(&mut all[1..]),
        FRONT_AND_BACK => Ok(&mut all[..]),
        _ => Err(INVALID_ENUM),
    }
}

fn buffer_target(target: u32) -> Outcome<usize> {
    match target {
        ARRAY_BUFFER => Ok(0),
        ELEMENT_ARRAY_BUFFER => Ok(1),
        _ => Err(INVALID_ENUM),
    }
}

fn texture_target(target: u32) -> Outcome<usize> {
    match target {
        TEXTURE_2D => Ok(0),
        TEXTURE_CUBE_MAP => Ok(1),
        _ => Err(INVALID_ENUM),
    }
}

/// Whether it is a cube, and the face.
fn image_target(target: u32) -> Outcome<(bool, usize)> {
    match target {
        TEXTURE_2D => Ok((false, 0)),
        TEXTURE_CUBE_MAP_POSITIVE_X..=TEXTURE_CUBE_MAP_NEGATIVE_Z => Ok((true, (target - TEXTURE_CUBE_MAP_POSITIVE_X) as usize)),
        _ => Err(INVALID_ENUM),
    }
}

/// Checks a level and the size of an image in it.
fn image_size(target: u32, level: i32, w: i32, h: i32) -> Outcome<(u32, u32)> {
    let (cube, _) = image_target(target)?;
    check((0..=MAX_SIDE.ilog2() as i32).contains(&level), INVALID_VALUE)?;
    let most = (MAX_SIDE >> level) as i32;
    check((0..=most).contains(&w) && (0..=most).contains(&h) && (!cube || w == h), INVALID_VALUE)?;
    check(level == 0 || [w, h].iter().all(|v| *v == 0 || (*v as u32).is_power_of_two()), INVALID_VALUE)?;
    Ok((w as u32, h as u32))
}

fn check_format(format: u32, kind: u32) -> Outcome<()> {
    check(matches!(format, ALPHA | RGB | RGBA | LUMINANCE | LUMINANCE_ALPHA), INVALID_ENUM)?;
    check(matches!(kind, UNSIGNED_BYTE | UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1 | UNSIGNED_SHORT_5_6_5), INVALID_ENUM)?;
    check(pixels::size_of(format, kind).is_some(), INVALID_OPERATION)
}

fn attachment(name: u32) -> Outcome<usize> {
    match name {
        COLOR_ATTACHMENT0 => Ok(0),
        DEPTH_ATTACHMENT => Ok(1),
        STENCIL_ATTACHMENT => Ok(2),
        DEPTH_STENCIL_ATTACHMENT => Ok(3),
        _ => Err(INVALID_ENUM),
    }
}
