//! The state of a context, and the calls that read or change it. Those that draw are in [`draw`](super::draw).

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use lean_sys::metal::{DepthState, Gpu, Reading, Refused, Sampler, Stencil, Texture, COLORS, MAX_SIDE};
use lean_sys::shader::{link, translate, Base, Stage, Wanted, LIMITS};

use super::formats::{self, Rights};
use super::frames::{Screen, Tools};
use super::more::BLOCKS;
use super::names::*;
use super::objects::*;
use super::pixels::{self, Unpack};
use super::texts::Texts;
use super::{Answer, Attributes, Call, Data, Extension, Trouble};

/// Texture units of both stages.
pub const UNITS: usize = 32;
/// Objects of one kind.
const MOST_OBJECTS: usize = 1 << 16;
/// Bytes of the objects of all kinds together, without their content, which counts elsewhere.
const MOST_OBJECT_BYTES: usize = 64 << 20;
/// The stack that `translate` wants.
pub const STACK: usize = 16 << 20;
/// Shaders, and programs.
const MOST_SHADERS: usize = 1024;
/// Bytes of a shader. The translator takes no more.
const MOST_SOURCE: usize = 256 << 10;
/// Bytes that a program or a pipeline counts for besides its text. This is a guess, as the system does not say.
pub const PROGRAM: usize = 16 << 10;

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
    pub const ARRAY: u32 = 6;
    pub const SAMPLER: u32 = 7;
    pub const QUERY: u32 = 8;
    pub const SYNC: u32 = 9;
    pub const FEEDBACK: u32 = 10;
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
    /// Whether they stay whole numbers.
    pub whole: bool,
    /// After how many instances there is a new one, or 0 for one with each vertex.
    pub every: u32,
    /// The bits of the value that there is without a buffer, and what they are.
    pub value: [u32; 4],
    pub value_base: Base,
}

impl Attrib {
    pub const NEW: Attrib = Attrib {
        enabled: false,
        buffer: 0,
        size: 4,
        kind: FLOAT,
        normalized: false,
        stride: 0,
        offset: 0,
        whole: false,
        every: 0,
        value: [0, 0, 0, 1f32.to_bits()],
        value_base: Base::Float,
    };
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
    pub pack: Unpack,
    pub unpack: Unpack,
    pub colorspace: u32,
    pub unit: usize,
    /// For each unit the flat texture, the cube, the one with layers and the solid one.
    pub units: [[u32; 4]; UNITS],
    pub samplers: [u32; UNITS],
    /// By `Context::buffer_target`.
    pub buffers: [u32; 8],
    pub blocks: [Bound; BLOCKS],
    pub discard: bool,
    /// That for samples and that for what is written, while they count.
    pub queries: [u32; 2],
    /// The transform feedback that is bound, and all about it.
    pub feedback: u32,
    pub feedback_state: Feedback,
    /// The vertex array that is bound. What it has is in `attribs` and `buffers`.
    pub array: u32,
    /// For drawing and for reading.
    pub frame: u32,
    pub read_frame: u32,
    pub render: u32,
    pub program: u32,
    pub attribs: [Attrib; LIMITS.attributes as usize],
}

impl State {
    fn new(width: i32, height: i32) -> State {
        let side = Side { func: 0x207, reference: 0, mask: !0, ops: [KEEP; 3], write: !0 };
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
            pack: Unpack::PLAIN,
            unpack: Unpack::PLAIN,
            colorspace: BROWSER_DEFAULT,
            unit: 0,
            units: [[0; 4]; UNITS],
            samplers: [0; UNITS],
            buffers: [0; 8],
            blocks: [Bound::default(); BLOCKS],
            discard: false,
            queries: [0; 2],
            feedback: 0,
            feedback_state: Feedback::default(),
            array: 0,
            frame: 0,
            read_frame: 0,
            render: 0,
            program: 0,
            attribs: [Attrib::NEW; LIMITS.attributes as usize],
        }
    }

    fn capability(&mut self, name: u32, is_two: bool) -> Option<&mut bool> {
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
            RASTERIZER_DISCARD if is_two => &mut self.discard,
            _ => return None,
        })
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
    pub(super) samplers: HashMap<Reading, Sampler>,
    pub(super) depths: HashMap<DepthKey, DepthState>,
    /// What textures that are not complete look like, for each way to read them.
    pub(super) black: HashMap<lean_sys::shader::Sampler, Texture>,
    pub(super) tools: Tools,
    /// A bit for each [`Extension`] that the page has asked for.
    extensions: u32,
    errors: Vec<u32>,
    lost: bool,
    links: u32,
    pub(super) waiting: Rc<Cell<usize>>,
    /// What shaders and programs take.
    pub(super) texts: Texts,
}

/// The numbers of a call.
pub struct Args<'a>(pub &'a [f64]);

impl Args<'_> {
    pub fn f(&self, i: usize) -> f64 {
        self.0.get(i).copied().unwrap_or(0.0)
    }
    /// An enum, a number of an object or a mask.
    pub fn u(&self, i: usize) -> u32 {
        self.f(i) as u32
    }
    pub fn i(&self, i: usize) -> i32 {
        self.f(i) as i32
    }
    pub fn b(&self, i: usize) -> bool {
        self.f(i) != 0.0
    }
    pub fn unit(&self, i: usize) -> f32 {
        let v = self.f(i) as f32;
        if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
    }
    pub fn finite(&self, i: usize) -> f32 {
        let v = self.f(i) as f32;
        if v.is_finite() { v } else { 0.0 }
    }
    /// A size, which must not be negative.
    pub fn size(&self, i: usize) -> Outcome<usize> {
        let v = self.f(i);
        if v >= 0.0 { Ok(v as usize) } else { Err(INVALID_VALUE) }
    }
}

const DONE: Outcome = Ok(Answer::None);

fn number(v: impl Into<f64>) -> Outcome {
    Ok(Answer::Number(v.into()))
}

pub fn check(ok: bool, error: u32) -> Outcome<()> {
    if ok { Ok(()) } else { Err(error) }
}

fn is_func(v: u32) -> bool {
    (0x200..=0x207).contains(&v)
}

impl Context {
    /// Opens the graphics processor and makes a drawing buffer. `None` if there is no way to it, or no memory, or
    /// if one of the `troubles` was noted. They are when work of this context fails or takes too long, even if that
    /// is found out only after it was dropped.
    pub fn new(width: u32, height: u32, has: Attributes, troubles: &[Trouble]) -> Option<Context> {
        let mut gpu = Gpu::open(troubles)?;
        let screen = Screen::new(&mut gpu, has, width, height).ok()?;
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
            black: HashMap::new(),
            tools: Tools::default(),
            extensions: 0,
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

    /// What the page may use.
    pub(super) fn rights(&self) -> Rights {
        Rights { is_two: self.has.is_two, extensions: self.extensions }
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
        if call == Call::isContextLost {
            return Answer::Bool(self.lost);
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
        self.tools = Tools::default();
        self.s = State::new(0, 0);
    }

    fn run(&mut self, call: Call, a: &Args, data: Data) -> Outcome {
        let rights = self.rights();
        let s = &mut self.s;
        match call {
            Call::getError => {}
            Call::retained => {
                // Script assigns unique names across both kinds.
                let programs = self.objects.programs.iter().filter_map(|(&id, p)| p.deleted.then_some(id));
                let shaders = self.objects.shaders.iter().filter_map(|(&id, s)| s.deleted.then_some(id));
                return Ok(Answer::Numbers(programs.chain(shaders).map(f64::from).collect()));
            }
            Call::contextInfo => {
                // The drawing buffer, independent of the currently bound framebuffer.
                let flags = [self.screen.many.is_some(), self.gpu.smooths_floats(), self.gpu.supports_bc()];
                return Ok(Answer::Numbers(flags.map(|v| f64::from(u8::from(v))).to_vec()));
            }
            Call::fail => return Err(a.u(0)),
            Call::resize => {
                let (draws, reads) = (self.screen.draws, self.screen.reads);
                self.screen = Screen::new(&mut self.gpu, self.has, a.u(0), a.u(1)).map_err(refused)?;
                (self.screen.draws, self.screen.reads) = (draws, reads);
                (self.drawn, self.seen) = (true, false);
                let (w, h) = self.size();
                return Ok(Answer::Numbers(vec![w.into(), h.into()]));
            }
            Call::sync => self.gpu.flush().map_err(refused)?,
            Call::finish => self.gpu.finish().map_err(refused)?,
            Call::lose => self.lose(),
            Call::extend => {
                check(a.u(0) < super::EXTENSIONS.len() as u32, INVALID_ENUM)?;
                self.extensions |= 1 << a.u(0);
            }
            Call::create => self.create(a.u(0), a.u(1), a.u(2))?,
            Call::remove => self.remove(a.u(0), a.u(1))?,
            Call::is => return Ok(Answer::Bool(self.is(a.u(0), a.u(1)))),

            // ----- state -----
            Call::activeTexture => {
                let unit = a.u(0).wrapping_sub(TEXTURE0) as usize;
                check(unit < UNITS, INVALID_ENUM)?;
                s.unit = unit;
            }
            Call::blendColor => s.blend_color = [0, 1, 2, 3].map(|i| a.unit(i)),
            Call::blendEquation => {
                let more = rights.is_two || rights.has(Extension::EXT_blend_minmax);
                let known = |v| matches!(v, FUNC_ADD | FUNC_SUBTRACT | FUNC_REVERSE_SUBTRACT) || more && matches!(v, MIN | MAX);
                check(known(a.u(0)) && known(a.u(1)), INVALID_ENUM)?;
                s.equations = [a.u(0), a.u(1)];
            }
            Call::blendFunc => {
                let f = [0, 1, 2, 3].map(|i| a.u(i));
                let known = |v: u32, source: bool| matches!(v, 0 | 1 | 0x300..=0x307 | CONSTANT_COLOR..=ONE_MINUS_CONSTANT_ALPHA) || ((source || rights.is_two) && v == SRC_ALPHA_SATURATE);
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
            Call::enable => *s.capability(a.u(0), rights.is_two).ok_or(INVALID_ENUM)? = a.b(1),
            Call::isEnabled => return s.capability(a.u(0), rights.is_two).map(|v| Answer::Bool(*v)).ok_or(INVALID_ENUM),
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
                (PACK_ALIGNMENT, v @ (1 | 2 | 4 | 8)) => s.pack.alignment = v as u32,
                (UNPACK_ALIGNMENT | PACK_ALIGNMENT, _) => return Err(INVALID_VALUE),
                (UNPACK_FLIP_Y, v) => s.unpack.flip = v != 0,
                (UNPACK_PREMULTIPLY_ALPHA, v) => s.unpack.premultiply = v != 0,
                (UNPACK_COLORSPACE_CONVERSION, v) => {
                    check(matches!(v as u32, 0 | BROWSER_DEFAULT), INVALID_VALUE)?;
                    s.colorspace = v as u32;
                }
                (name, v) if rights.is_two => {
                    let place = match name {
                        UNPACK_ROW_LENGTH => &mut s.unpack.row,
                        UNPACK_IMAGE_HEIGHT => &mut s.unpack.rows,
                        UNPACK_SKIP_PIXELS => &mut s.unpack.skip[0],
                        UNPACK_SKIP_ROWS => &mut s.unpack.skip[1],
                        UNPACK_SKIP_IMAGES => &mut s.unpack.skip[2],
                        PACK_ROW_LENGTH => &mut s.pack.row,
                        PACK_SKIP_PIXELS => &mut s.pack.skip[0],
                        PACK_SKIP_ROWS => &mut s.pack.skip[1],
                        _ => return Err(INVALID_ENUM),
                    };
                    check(v >= 0, INVALID_VALUE)?;
                    *place = v as u32;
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
            Call::bindBuffer => self.bind_buffer(a.u(0), a.u(1))?,
            Call::bufferData => self.buffer_data(a, &data)?,
            Call::bufferSubData => self.buffer_part(a, &data)?,
            Call::getBufferParameter => {
                let id = self.s.buffers[self.buffer_target(a.u(0))?];
                let buffer = self.objects.buffers.get(&id).ok_or(INVALID_OPERATION)?;
                return match a.u(1) {
                    BUFFER_SIZE => number(buffer.size() as f64),
                    BUFFER_USAGE => number(buffer.usage),
                    _ => Err(INVALID_ENUM),
                };
            }
            Call::vertexAttribArray => s.attribs.get_mut(a.u(0) as usize).ok_or(INVALID_VALUE)?.enabled = a.b(1),
            Call::vertexAttrib => {
                // The kind of the numbers comes last: 0 for floats, 1 and 2 for whole ones.
                let base = [Base::Float, Base::Int, Base::Uint][a.u(5).min(2) as usize];
                let attrib = s.attribs.get_mut(a.u(0) as usize).ok_or(INVALID_VALUE)?;
                attrib.value_base = base;
                attrib.value = [1, 2, 3, 4].map(|i| match base {
                    Base::Int => a.i(i) as u32,
                    Base::Uint => a.u(i),
                    _ => (a.f(i) as f32).to_bits(),
                });
            }
            Call::vertexAttribPointer => self.attribute(a)?,
            Call::getVertexAttrib => return self.attribute_value(a.u(0) as usize, a.u(1)),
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
                let newest = if rights.is_two { 300 } else { 100 };
                let known: Vec<&str> = [
                    (Extension::OES_standard_derivatives, "GL_OES_standard_derivatives"),
                    (Extension::EXT_shader_texture_lod, "GL_EXT_shader_texture_lod"),
                    (Extension::WEBGL_draw_buffers, "GL_EXT_draw_buffers"),
                    (Extension::EXT_frag_depth, "GL_EXT_frag_depth"),
                ]
                .iter()
                .filter(|e| rights.has(e.0))
                .map(|e| e.1)
                .collect();
                let texts = self.texts.clone();
                let shader = self.shader(a.u(0))?;
                // What it was before may still be a part of a program, so that has a share of its own.
                (shader.done, shader.shares[1]) = (None, None);
                let stage = if shader.kind == VERTEX_SHADER { Stage::Vertex } else { Stage::Fragment };
                // A page's thread may not have the stack for what is within each other in a shader.
                let done = stacker::maybe_grow(STACK, STACK + (1 << 20), || translate(stage, &shader.source, &known, newest));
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
                let state = &self.s.feedback_state;
                check(state.active.is_none() || state.paused, INVALID_OPERATION)?;
                if id != 0 {
                    check(self.program(id)?.linked, INVALID_OPERATION)?;
                }
                self.s.program = id;
                self.sweep();
            }
            Call::getProgramParameter => {
                let program = self.program(a.u(0))?;
                let ready = program.ready.as_ref();
                let linked = ready.map(|r| &r.linked);
                return match a.u(1) {
                    DELETE_STATUS => Ok(Answer::Bool(program.deleted)),
                    LINK_STATUS => Ok(Answer::Bool(program.linked)),
                    VALIDATE_STATUS => Ok(Answer::Bool(program.valid)),
                    ATTACHED_SHADERS => number(program.shaders.len() as f64),
                    ACTIVE_ATTRIBUTES => number(linked.map_or(0, |l| l.attributes.len()) as f64),
                    ACTIVE_UNIFORMS => number(ready.map_or(0, |r| r.actives.len()) as f64),
                    ACTIVE_UNIFORM_BLOCKS if rights.is_two => number(linked.map_or(0, |l| l.groups().len()) as f64),
                    TRANSFORM_FEEDBACK_VARYINGS if rights.is_two => number(linked.map_or(0, |l| l.captures().len()) as f64),
                    TRANSFORM_FEEDBACK_BUFFER_MODE if rights.is_two => number(if program.writes.1 { SEPARATE_ATTRIBS } else { INTERLEAVED_ATTRIBS }),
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
                let uniform = self.program(a.u(0))?.ready.as_ref().and_then(|r| r.actives.get(a.u(1) as usize));
                let uniform = uniform.ok_or(INVALID_VALUE)?;
                return Ok(Answer::Info(uniform.name.clone(), uniform.size, uniform.kind));
            }
            Call::getAttribLocation => {
                let Data::Text(name) = data else { return Err(INVALID_VALUE) };
                let ready = self.ready(a.u(0))?;
                let input = ready.linked.attributes.iter().find(|i| *i.name == *name);
                return number(input.map_or(-1, |i| i.location as i32));
            }
            Call::getFragDataLocation => {
                let Data::Text(name) = data else { return Err(INVALID_VALUE) };
                return number(self.ready(a.u(0))?.outputs.iter().find(|o| *o.0 == *name).map_or(-1, |o| o.1 as i32));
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
                let form = self.texture_form(a.u(0))?;
                let id = a.u(1);
                if id != 0 {
                    let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
                    check(texture.form.is_none_or(|f| f == form), INVALID_OPERATION)?;
                    if texture.form.is_none() {
                        texture.form = Some(form);
                    }
                }
                self.s.units[self.s.unit][super::textures::place_of(form)] = id;
            }
            Call::getTexParameter => return self.texture_value(a.u(0), a.u(1)),
            Call::texParameter
            | Call::texImage2D
            | Call::texImage3D
            | Call::texSubImage2D
            | Call::texSubImage3D
            | Call::texStorage
            | Call::compressedTexImage
            | Call::compressedTexSubImage
            | Call::copyTexImage2D
            | Call::copyTexSubImage2D
            | Call::copyTexSubImage3D
            | Call::generateMipmap => self.run_texture(call, a, data)?,

            // ----- framebuffers -----
            Call::bindFramebuffer => self.bind_frame(a.u(0), a.u(1))?,
            Call::bindRenderbuffer => {
                check(a.u(0) == RENDERBUFFER, INVALID_ENUM)?;
                let id = a.u(1);
                check(id == 0 || self.objects.renders.contains_key(&id), INVALID_OPERATION)?;
                s.render = id;
                if let Some(render) = self.objects.renders.get_mut(&id) {
                    render.bound = true;
                }
            }
            Call::renderbufferStorage => self.storage(a)?,
            Call::getRenderbufferParameter => return self.render_value(a.u(0), a.u(1)),
            Call::framebufferRenderbuffer => self.attach_render(a)?,
            Call::framebufferTexture2D => self.attach_texture(a)?,
            Call::checkFramebufferStatus => return self.frame_status(a.u(0)).and_then(number),
            Call::getFramebufferAttachmentParameter => return self.frame_value(a),

            Call::clear => self.clear(a.u(0))?,
            // The number of instances comes last, or there is one.
            Call::drawArrays => self.draw_arrays(a.u(0), a.i(1), a.i(2), if a.0.len() > 3 { a.i(3) } else { 1 })?,
            Call::drawElements => self.draw_elements(a.u(0), a.i(1), a.u(2), a.f(3), if a.0.len() > 4 { a.i(4) } else { 1 })?,
            Call::readPixels => {
                let into = match data {
                    Data::Bytes(into) => Some(into),
                    _ if a.u(6) == 2 => None,
                    _ => return Err(INVALID_VALUE),
                };
                return Ok(self.read_pixels(a, into)?.map_or(Answer::None, Answer::Bytes));
            }
            _ => return self.run_more(call, a, data),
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
            kind::ARRAY => (o.arrays.len(), MOST_OBJECTS),
            kind::SAMPLER => (o.samplers.len(), MOST_OBJECTS),
            kind::QUERY => (o.queries.len(), MOST_OBJECTS),
            kind::SYNC => (o.syncs.len(), MOST_OBJECTS),
            kind::FEEDBACK => (o.feedbacks.len(), MOST_OBJECTS),
            _ => return Err(INVALID_ENUM),
        };
        check(count < most && o.bytes() < MOST_OBJECT_BYTES, OUT_OF_MEMORY)?;
        match kind {
            kind::BUFFER => drop(o.buffers.insert(id, BufferObject { target: 0, usage: STATIC_DRAW, data: None, rewritten: Vec::new() })),
            kind::TEXTURE => drop(o.textures.insert(id, Tex::new())),
            kind::RENDER => drop(o.renders.insert(id, Render { format: formats::first(), size: (0, 0), samples: 1, store: None, bound: false })),
            kind::FRAME => drop(o.frames.insert(id, Frame::new())),
            kind::SHADER => {
                check(matches!(what, VERTEX_SHADER | FRAGMENT_SHADER), INVALID_ENUM)?;
                o.shaders.insert(id, ShaderObject { kind: what, source: String::new(), done: None, shares: [None, None], log: String::new(), deleted: false });
            }
            kind::PROGRAM => drop(o.programs.insert(id, ProgramObject::default())),
            kind::ARRAY => {
                let empty = Array { attribs: [Attrib::NEW; LIMITS.attributes as usize], elements: 0, bound: false };
                o.arrays.insert(id, Box::new(empty));
            }
            kind::SAMPLER => drop(o.samplers.insert(id, Look::NEW)),
            kind::QUERY => drop(o.queries.insert(id, QueryObject::default())),
            kind::SYNC => drop(o.syncs.insert(id, self.gpu.mark())),
            kind::FEEDBACK => drop(o.feedbacks.insert(id, Feedback::default())),
            _ => return Err(INVALID_ENUM),
        }
        Ok(())
    }

    fn remove(&mut self, kind: u32, id: u32) -> Outcome<()> {
        if id == 0 {
            return Ok(());
        }
        match kind {
            // What is in use by itself first gives way.
            kind::ARRAY if self.s.array == id => drop(self.run_more(Call::bindVertexArray, &Args(&[]), Data::None)?),
            kind::FEEDBACK if self.s.feedback == id => {
                check(self.s.feedback_state.active.is_none(), INVALID_OPERATION)?;
                self.run_more(Call::bindTransformFeedback, &Args(&[TRANSFORM_FEEDBACK.into(), 0.0]), Data::None)?;
            }
            kind::QUERY if self.s.queries.contains(&id) => {
                let target = self.objects.queries.get(&id).map_or(0, |q| q.target);
                self.run_more(Call::endQuery, &Args(&[target.into()]), Data::None)?;
            }
            _ => {}
        }
        let (o, s) = (&mut self.objects, &mut self.s);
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
                for bound in s.buffers.iter_mut().chain(s.attribs.iter_mut().map(|a| &mut a.buffer)).chain(s.blocks.iter_mut().chain(&mut s.feedback_state.buffers).map(|b| &mut b.buffer)).filter(|b| **b == id) {
                    *bound = 0;
                }
            }
            kind::TEXTURE => {
                detach(&|p| matches!(p, Attached::Texture(t, ..) if t == id));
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
                for bound in [&mut s.frame, &mut s.read_frame].into_iter().filter(|b| **b == id) {
                    *bound = 0;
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
            kind::ARRAY => drop(o.arrays.remove(&id)),
            kind::SAMPLER => {
                o.samplers.remove(&id);
                for bound in s.samplers.iter_mut().filter(|b| **b == id) {
                    *bound = 0;
                }
            }
            kind::QUERY => drop(o.queries.remove(&id)),
            kind::SYNC => drop(o.syncs.remove(&id)),
            kind::FEEDBACK => drop(o.feedbacks.remove(&id)),
            _ => {}
        }
        Ok(())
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
            kind::TEXTURE => o.textures.get(&id).is_some_and(|t| t.form.is_some()),
            kind::RENDER => o.renders.get(&id).is_some_and(|r| r.bound),
            kind::FRAME => o.frames.get(&id).is_some_and(|f| f.bound),
            kind::SHADER => o.shaders.get(&id).is_some_and(|s| !s.deleted),
            kind::PROGRAM => o.programs.get(&id).is_some_and(|p| !p.deleted),
            kind::ARRAY => id != 0 && (id == self.s.array || o.arrays.get(&id).is_some_and(|a| a.bound)),
            kind::SAMPLER => o.samplers.contains_key(&id),
            kind::QUERY => o.queries.get(&id).is_some_and(|q| q.target != 0),
            kind::SYNC => o.syncs.contains_key(&id),
            kind::FEEDBACK => id != 0 && (id == self.s.feedback || o.feedbacks.get(&id).is_some_and(|f| f.bound)),
            _ => false,
        }
    }

    fn shader(&mut self, id: u32) -> Outcome<&mut ShaderObject> {
        self.objects.shaders.get_mut(&id).ok_or(INVALID_VALUE)
    }

    pub(super) fn program(&mut self, id: u32) -> Outcome<&mut ProgramObject> {
        self.objects.programs.get_mut(&id).ok_or(INVALID_VALUE)
    }

    /// A program that was linked.
    pub(super) fn ready(&mut self, id: u32) -> Outcome<&mut Ready> {
        let program = self.program(id)?;
        check(program.linked, INVALID_OPERATION)?;
        program.ready.as_mut().ok_or(INVALID_OPERATION)
    }

    fn link_program(&mut self, id: u32) -> Outcome<()> {
        let program = self.objects.programs.get(&id).ok_or(INVALID_VALUE)?;
        let state = &self.s.feedback_state;
        check(state.active.is_none_or(|a| a.1 != id), INVALID_OPERATION)?;
        let wanted = Wanted { names: &program.writes.0, apart: program.writes.1 };
        let of = |kind| {
            let mut own = program.shaders.iter().filter_map(|s| self.objects.shaders.get(s));
            own.find(|s| s.kind == kind).and_then(|s| s.done.clone())
        };
        let (vertex, fragment) = (of(VERTEX_SHADER), of(FRAGMENT_SHADER));
        let outputs = fragment.as_ref().map(|f| f.colors()).unwrap_or_default();
        let linked = match (vertex, fragment) {
            (Some(v), Some(f)) => link(&v, &f, &|name| program.wanted.get(name).map(|w| w.0), wanted),
            _ => Err("a vertex shader and a fragment shader have to be attached and compiled".into()),
        };
        let serial = self.links.wrapping_add(1);
        self.links = serial;
        let made = linked.and_then(|linked| {
            // The text, what the compiler makes of it, the names and the values.
            let actives = actives(&linked);
            let names: usize = actives.iter().map(|u| u.name.len() * 2 + 128).sum();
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
                actives,
                outputs,
                bindings: vec![0; linked.groups().len()],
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

    /// `uniform`: serial, location, the kind (0 for floats, 1 and 2 for whole numbers), columns, rows, and the numbers if there is no data.
    fn uniform(&mut self, a: &Args, data: Data) -> Outcome<()> {
        let (integers, cols, rows) = (a.b(2), a.u(3), a.u(4));
        // The bits of integers or floats, as no float has room for all integers.
        let values: Vec<u32> = match &data {
            Data::Bytes(b) => b.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect(),
            _ if a.u(2) == 2 => a.0.iter().skip(5).map(|v| *v as u32).collect(),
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
            Base::Uint => a.u(2) == 2,
            _ => a.u(2) == 1,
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

    // ----- getParameter -----

    fn parameter(&mut self, name: u32) -> Outcome {
        let rights = self.rights();
        let s = &mut self.s;
        if let Some(on) = s.capability(name, rights.is_two) {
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
            IMPLEMENTATION_COLOR_READ_FORMAT | IMPLEMENTATION_COLOR_READ_TYPE => {
                self.settle_read()?;
                let near = pixels::reads(self.read_surface()?.read.ok_or(INVALID_OPERATION)?.2)[1];
                return number(if name == IMPLEMENTATION_COLOR_READ_FORMAT { near.0 } else { near.1 });
            }
            LINE_WIDTH => return number(s.line_width),
            MAX_COMBINED_TEXTURE_IMAGE_UNITS => return number(UNITS as u32),
            MAX_TEXTURE_IMAGE_UNITS | MAX_VERTEX_TEXTURE_IMAGE_UNITS => return number(LIMITS.textures),
            MAX_CUBE_MAP_TEXTURE_SIZE | MAX_TEXTURE_SIZE | MAX_RENDERBUFFER_SIZE => return number(MAX_SIDE),
            MAX_FRAGMENT_UNIFORM_VECTORS | MAX_VERTEX_UNIFORM_VECTORS => return number(LIMITS.uniforms),
            MAX_VARYING_VECTORS => return number(LIMITS.varyings),
            MAX_VERTEX_ATTRIBS => return number(LIMITS.attributes),
            MAX_VIEWPORT_DIMS => return ints(&[MAX_SIDE as i32; 2]),
            PACK_ALIGNMENT => return number(s.pack.alignment),
            VERTEX_ARRAY_BINDING => return number(s.array),
            MAX_COLOR_ATTACHMENTS | MAX_DRAW_BUFFERS => return number(COLORS as u32),
            MAX_TEXTURE_MAX_ANISOTROPY if rights.has(Extension::EXT_texture_filter_anisotropic) => return number(16u32),
            COMPRESSED_TEXTURE_FORMATS => return Ok(Answer::Numbers(rights.all_packed().into_iter().map(f64::from).collect())),
            DRAW_BUFFER0..=0x882c => {
                let at = (name - DRAW_BUFFER0) as usize;
                return number(match self.objects.frames.get(&s.frame) {
                    None => if at == 0 && self.screen.draws { BACK } else { 0 },
                    Some(f) => if f.draws[at] { COLOR_ATTACHMENT0 + at as u32 } else { 0 },
                });
            }
            UNPACK_ALIGNMENT => return number(s.unpack.alignment),
            UNPACK_FLIP_Y => return Ok(Answer::Bool(s.unpack.flip)),
            UNPACK_PREMULTIPLY_ALPHA => return Ok(Answer::Bool(s.unpack.premultiply)),
            UNPACK_COLORSPACE_CONVERSION => return number(s.colorspace),
            POLYGON_OFFSET_FACTOR => return number(s.offset[0]),
            POLYGON_OFFSET_UNITS => return number(s.offset[1]),
            SAMPLE_COVERAGE_VALUE => return number(s.coverage_value.0),
            SAMPLE_COVERAGE_INVERT => return Ok(Answer::Bool(s.coverage_value.1)),
            SCISSOR_BOX => return ints(&s.scissor),
            VIEWPORT => return ints(&s.viewport),
            STENCIL_CLEAR_VALUE => return number(s.clear_stencil),
            SUBPIXEL_BITS => return number(8u32),
            TEXTURE_BINDING_2D => return number(s.units[s.unit][0]),
            TEXTURE_BINDING_CUBE_MAP => return number(s.units[s.unit][1]),
            RED_BITS | GREEN_BITS | BLUE_BITS | ALPHA_BITS | DEPTH_BITS | STENCIL_BITS | SAMPLE_BUFFERS | SAMPLES => {}
            _ if rights.is_two => return self.parameter_two(name),
            _ => return Err(INVALID_ENUM),
        }
        // Of what is drawn on now.
        self.objects.settle_frame(s.frame, &mut self.gpu).map_err(refused)?;
        let Ok(f) = super::frames::surface(&self.objects, &self.screen, self.s.frame, rights) else { return number(0u32) };
        let color = f.formats.iter().flatten().next().map_or([0; 6], |f| f.bits());
        let deep = f.depth_format.map_or([0, 0, 0, 0, 24, 8], |f| f.bits());
        number(match name {
            SAMPLES => if f.samples > 1 { f.samples } else { 0 },
            SAMPLE_BUFFERS => u32::from(f.samples > 1),
            DEPTH_BITS => if f.depth { deep[4] } else { 0 },
            STENCIL_BITS => if f.stencil { deep[5] } else { 0 },
            RED_BITS..=ALPHA_BITS => color[(name - RED_BITS) as usize],
            _ => 0,
        })
    }
}

/// All uniforms as script counts them.
fn actives(linked: &lean_sys::shader::Linked) -> Vec<Active> {
    let name = |name: &str, array: u32| if array > 0 { format!("{name}[0]") } else { name.to_string() };
    let free = linked.uniforms.iter().map(|u| Active {
        name: name(&u.name, u.ty.array),
        kind: type_name(u.ty),
        size: u.ty.array.max(1),
        block: -1,
        offset: -1,
        array: -1,
        matrix: -1,
        by_rows: false,
    });
    let in_blocks = linked.groups().iter().enumerate().flat_map(|(i, g)| {
        g.members.iter().map(move |m| Active {
            name: name(&m.name, m.ty.array),
            kind: type_name(m.ty),
            size: m.ty.array.max(1),
            block: i as i32,
            offset: m.offset as i32,
            array: m.array_stride as i32,
            matrix: m.matrix_stride as i32,
            by_rows: m.rows,
        })
    });
    free.chain(in_blocks).collect()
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
            out.extend(values.iter().map(|v| match ty.base {
                Base::Int => f64::from(v.to_bits() as i32),
                Base::Uint => f64::from(v.to_bits()),
                _ => f64::from(*v),
            }));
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
