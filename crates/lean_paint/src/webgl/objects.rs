//! What a context has made: textures, renderbuffers, framebuffers, programs.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use lean_sys::metal::{Blend, Buffer, Gpu, Pipeline, Program, Refused, Setup, Spot, Target, Texture, COLORS};
use lean_sys::shader::{Base, Form, Linked, Sampler, Shader, Type};

use super::names::*;
use super::pixels::has_alpha;
use super::texts::Share;

/// Bytes of pictures that wait for the rest of their texture.
const MOST_WAITING: usize = 128 << 20;

/// Bytes that are counted while they live.
pub struct Waiting {
    pub bytes: Vec<u8>,
    count: Rc<Cell<usize>>,
}

impl Waiting {
    pub fn new(bytes: Vec<u8>, count: &Rc<Cell<usize>>) -> Option<Waiting> {
        let all = count.get().saturating_add(bytes.len());
        if all > MOST_WAITING {
            return None;
        }
        count.set(all);
        Some(Waiting { bytes, count: count.clone() })
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.count.set(self.count.get().saturating_sub(self.bytes.len()));
    }
}

/// Where the pixels of an image are.
pub enum Place {
    /// In the store of the texture.
    Store,
    /// Nowhere, as they are all zero.
    Zero,
    Memory(Waiting),
}

pub struct Image {
    pub size: (u32, u32),
    pub format: u32,
    pub place: Place,
}

pub struct Tex {
    /// `None` before it is bound for the first time.
    pub cube: Option<bool>,
    /// By face and level.
    images: [Vec<Option<Image>>; 6],
    store: Option<Texture>,
    pub min: u32,
    pub mag: u32,
    pub wrap: [u32; 2],
}

/// The color that a new image has.
pub fn blank(format: u32) -> [f64; 4] {
    [0.0, 0.0, 0.0, if has_alpha(format) { 0.0 } else { 1.0 }]
}

/// What `Gpu::clear` takes to fill the first color only.
pub fn only(color: Option<[f64; 4]>) -> [Option<[f64; 4]>; COLORS] {
    let mut all = [None; COLORS];
    all[0] = color;
    all
}

fn levels_of((w, h): (u32, u32)) -> u32 {
    32 - w.max(h).max(1).leading_zeros()
}

fn level_of((w, h): (u32, u32), level: u32) -> (u32, u32) {
    ((w >> level).max(1), (h >> level).max(1))
}

impl Tex {
    pub fn new() -> Tex {
        Tex { cube: None, images: Default::default(), store: None, min: NEAREST_MIPMAP_LINEAR, mag: LINEAR, wrap: [REPEAT; 2] }
    }

    pub fn image(&self, face: usize, level: u32) -> Option<&Image> {
        self.images.get(face)?.get(level as usize)?.as_ref()
    }

    pub fn image_mut(&mut self, face: usize, level: u32) -> Option<&mut Image> {
        self.images.get_mut(face)?.get_mut(level as usize)?.as_mut()
    }

    /// Puts an image at a place. Those with no size are none.
    pub fn set_image(&mut self, face: usize, level: u32, image: Image) {
        let Some(list) = self.images.get_mut(face) else { return };
        let level = level as usize;
        if list.len() <= level {
            list.resize_with(level + 1, || None);
        }
        list[level] = Some(image).filter(|i| i.size.0 > 0 && i.size.1 > 0);
    }

    pub fn store(&self) -> Option<&Texture> {
        self.store.as_ref()
    }

    fn faces(&self) -> usize {
        if self.cube == Some(true) { 6 } else { 1 }
    }

    /// Brings the images into one store, as far as they fit the largest one.
    pub fn settle(&mut self, gpu: &mut Gpu) -> Result<(), Refused> {
        let Some(base) = (0..self.faces()).find_map(|f| self.image(f, 0)).map(|i| i.size) else { return Ok(()) };
        let cube = self.cube == Some(true);
        if cube && base.0 != base.1 {
            return Ok(());
        }
        let all = self.images.iter().take(self.faces());
        let shrinks = all.flat_map(|f| f.iter().skip(1)).any(Option::is_some);
        let levels = if shrinks { levels_of(base) } else { 1 };
        let is_new = self.store.as_ref().is_none_or(|s| s.size() != base || s.levels() < levels);
        if is_new {
            let kind = if cube { Form::Cube } else { Form::Flat };
            let made = gpu.texture(kind, base.0, base.1, levels)?;
            let old = self.store.take();
            for (face, list) in self.images.iter_mut().enumerate() {
                for (level, image) in list.iter_mut().enumerate() {
                    let Some(image) = image.as_mut().filter(|i| matches!(i.place, Place::Store)) else { continue };
                    let at = Spot { level: level as u32, face: face as u32 };
                    let fits = image.size == level_of(base, level as u32) && (level as u32) < levels;
                    // What does not fit any more is lost, which only strange uses of levels can see.
                    let copied = fits && old.as_ref().is_some_and(|old| gpu.copy(old, at, [0, 0, image.size.0, image.size.1], &made, at, [0, 0]).is_ok());
                    if !copied {
                        image.place = Place::Zero;
                    }
                }
            }
            self.store = Some(made);
        }
        let Some(store) = &self.store else { return Ok(()) };
        for (face, list) in self.images.iter_mut().enumerate() {
            for (level, image) in list.iter_mut().enumerate() {
                let level = level as u32;
                let Some(image) = image.as_mut().filter(|i| i.size == level_of(base, level) && level < store.levels()) else { continue };
                let at = Spot { level, face: face as u32 };
                match &image.place {
                    Place::Store => continue,
                    Place::Zero => gpu.clear(&Target::color(store, at), &only(Some(blank(image.format))), None, None)?,
                    Place::Memory(w) => gpu.upload(store, at, [0, 0, image.size.0, image.size.1], 1, &w.bytes)?,
                }
                image.place = Place::Store;
            }
        }
        Ok(())
    }

    /// Whether programs can read it with the filters that are set; if not, they see black.
    pub fn is_complete(&self) -> bool {
        let Some(base) = self.image(0, 0) else { return false };
        let same = |i: Option<&Image>, level| i.is_some_and(|i| i.size == level_of(base.size, level) && i.format == base.format);
        if !(0..self.faces()).all(|f| same(self.image(f, 0), 0)) || (self.faces() == 6 && base.size.0 != base.size.1) {
            return false;
        }
        let shrinks = !matches!(self.min, NEAREST | LINEAR);
        let (w, h) = base.size;
        if !(w.is_power_of_two() && h.is_power_of_two()) && (shrinks || self.wrap != [CLAMP_TO_EDGE; 2]) {
            return false;
        }
        !shrinks || (1..levels_of(base.size)).all(|l| (0..self.faces()).all(|f| same(self.image(f, l), l)))
    }

    /// `generateMipmap`
    pub fn shrink(&mut self, gpu: &mut Gpu) -> Result<(), Refused> {
        let Some((size, format)) = self.image(0, 0).map(|i| (i.size, i.format)) else { return Ok(()) };
        for face in 0..self.faces() {
            if let Some(list) = self.images.get_mut(face) {
                list.truncate(1);
            }
            for level in 1..levels_of(size) {
                self.set_image(face, level, Image { size: level_of(size, level), format, place: Place::Zero });
            }
        }
        self.settle(gpu)?;
        match &self.store {
            Some(store) => gpu.shrink(store),
            None => Ok(()),
        }
    }
}

pub struct Render {
    pub format: u32,
    pub size: (u32, u32),
    pub store: Option<Texture>,
    pub bound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attached {
    None,
    /// A texture and a face of it.
    Texture(u32, u32),
    Render(u32),
}

/// Color, depth, stencil, and both of the last two.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub parts: [Attached; 4],
    pub bound: bool,
}

pub struct ShaderObject {
    pub kind: u32,
    pub source: String,
    pub done: Option<Rc<Shader>>,
    /// Of the source, and of what it became with the log.
    pub shares: [Option<Share>; 2],
    pub log: String,
    pub deleted: bool,
}

/// A program that can run, with the values of its uniforms.
pub struct Ready {
    /// Tells the locations of one linking from those of another.
    pub serial: u32,
    pub linked: Linked,
    pub program: Program,
    pub pipelines: HashMap<Setup, Pipeline>,
    /// By stage: registers of four numbers, and the unit of each sampler.
    pub values: [Vec<f32>; 2],
    pub units: [Vec<u32>; 2],
    /// What each location stands for: a uniform and the element of its array.
    pub locations: Vec<(usize, u32)>,
    /// Of all this, and of the pipelines.
    pub share: Share,
    pub pipeline_shares: Vec<Share>,
}

#[derive(Default)]
pub struct ProgramObject {
    pub shaders: Vec<u32>,
    /// The places that attributes are to have.
    pub wanted: HashMap<String, (u32, Share)>,
    pub ready: Option<Ready>,
    pub linked: bool,
    pub valid: bool,
    pub log: String,
    pub deleted: bool,
}

pub struct BufferObject {
    /// `ARRAY_BUFFER` or the other, once it is bound.
    pub target: u32,
    pub usage: u32,
    pub data: Option<Buffer>,
}

impl BufferObject {
    pub fn size(&self) -> usize {
        self.data.as_ref().map_or(0, |d| d.len())
    }
}

#[derive(Default)]
pub struct Objects {
    pub buffers: HashMap<u32, BufferObject>,
    pub textures: HashMap<u32, Tex>,
    pub renders: HashMap<u32, Render>,
    pub frames: HashMap<u32, Frame>,
    pub shaders: HashMap<u32, ShaderObject>,
    pub programs: HashMap<u32, ProgramObject>,
}

impl Objects {
    /// About what they take by themselves, each texture as if it had all of its images.
    pub fn bytes(&self) -> usize {
        const TEXTURE: usize = size_of::<Tex>() + 6 * 14 * size_of::<Option<Image>>();
        self.buffers.len() * size_of::<BufferObject>()
            + self.textures.len() * TEXTURE
            + self.renders.len() * size_of::<Render>()
            + self.frames.len() * size_of::<Frame>()
            + self.shaders.len() * size_of::<ShaderObject>()
            + self.programs.len() * size_of::<ProgramObject>()
    }
}

/// The pictures behind a framebuffer.
#[derive(Clone, Copy)]
pub struct Surface<'a> {
    pub target: Target<'a>,
    pub size: (u32, u32),
    /// The format of the color, if there is one.
    pub format: Option<u32>,
    pub depth: bool,
    pub stencil: bool,
    /// The texture that is drawn on, which cannot be read then.
    pub texture: Option<u32>,
}

impl Objects {
    /// Makes sure that the textures of a framebuffer can be drawn on.
    pub fn settle_frame(&mut self, id: u32, gpu: &mut Gpu) -> Result<(), Refused> {
        if let Some(Attached::Texture(t, _)) = self.frames.get(&id).map(|f| f.parts[0]) {
            if let Some(texture) = self.textures.get_mut(&t) {
                texture.settle(gpu)?;
            }
        }
        Ok(())
    }

    /// The pictures of a framebuffer, or its status if it is not complete.
    pub fn surface(&self, id: u32) -> Result<Surface<'_>, u32> {
        let frame = self.frames.get(&id).ok_or(FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT)?;
        let [color, depth, stencil, both] = frame.parts;
        if [depth, stencil, both].iter().filter(|p| **p != Attached::None).count() > 1 {
            return Err(FRAMEBUFFER_UNSUPPORTED);
        }
        let mut out = Surface { target: Target::default(), size: (0, 0), format: None, depth: false, stencil: false, texture: None };
        let bad = FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
        match color {
            Attached::None => {}
            Attached::Texture(id, face) => {
                let texture = self.textures.get(&id).ok_or(bad)?;
                let image = texture.image(face as usize, 0).filter(|i| matches!(i.format, RGB | RGBA) && matches!(i.place, Place::Store)).ok_or(bad)?;
                out.target.colors[0] = Some((texture.store().ok_or(bad)?, Spot { level: 0, face }));
                (out.size, out.format, out.texture) = (image.size, Some(image.format), Some(id));
            }
            Attached::Render(id) => {
                let render = self.renders.get(&id).filter(|r| matches!(r.format, RGBA4 | RGB5_A1 | RGB565)).ok_or(bad)?;
                out.target.colors[0] = Some((render.store.as_ref().ok_or(bad)?, Spot::default()));
                (out.size, out.format) = (render.size, Some(render.format));
            }
        }
        for (part, format, d, s) in [(depth, DEPTH_COMPONENT16, true, false), (stencil, STENCIL_INDEX8, false, true), (both, DEPTH_STENCIL, true, true)] {
            let id = match part {
                Attached::None => continue,
                Attached::Render(id) => id,
                Attached::Texture(..) => return Err(bad),
            };
            let render = self.renders.get(&id).filter(|r| r.format == format).ok_or(bad)?;
            out.target.depth = Some((render.store.as_ref().ok_or(bad)?, Spot::default()));
            (out.depth, out.stencil) = (d, s);
            if out.format.is_some() && out.size != render.size {
                return Err(FRAMEBUFFER_INCOMPLETE_DIMENSIONS);
            }
            out.size = render.size;
        }
        if out.target.colors[0].is_none() && out.target.depth.is_none() {
            return Err(FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
        }
        Ok(out)
    }
}

/// The number of a type in WebGL.
pub fn type_name(ty: Type) -> u32 {
    let rows = u32::from(ty.rows);
    match (ty.base, ty.is_matrix()) {
        (Base::Sampler(Sampler::FLAT), _) => SAMPLER_2D,
        (Base::Sampler(Sampler::CUBE), _) => SAMPLER_CUBE,
        (_, true) => FLOAT_MAT2 + rows - 2,
        (Base::Float, _) => if rows == 1 { FLOAT } else { FLOAT_VEC2 + rows - 2 },
        (Base::Int, _) => if rows == 1 { INT } else { INT_VEC2 + rows - 2 },
        _ => if rows == 1 { BOOL } else { BOOL_VEC2 + rows - 2 },
    }
}

/// `blendEquation` and `blendFunc` in the numbers of Metal.
pub fn blend(equations: [u32; 2], functions: [u32; 4]) -> Blend {
    let equation = |e| match e {
        FUNC_SUBTRACT => 1,
        FUNC_REVERSE_SUBTRACT => 2,
        _ => 0,
    };
    let factor = |f| match f {
        0 => 0,
        0x300..=0x303 => (f - 0x300) as u8 + 2,
        0x304 => 8,
        0x305 => 9,
        0x306 => 6,
        0x307 => 7,
        SRC_ALPHA_SATURATE => 10,
        CONSTANT_COLOR..=ONE_MINUS_CONSTANT_ALPHA => (f - CONSTANT_COLOR) as u8 + 11,
        _ => 1,
    };
    let [src, dst, src_alpha, dst_alpha] = functions.map(factor);
    Blend { color: [equation(equations[0]), src, dst], alpha: [equation(equations[1]), src_alpha, dst_alpha] }
}
