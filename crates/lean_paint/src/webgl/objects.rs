//! What a context has made: textures, renderbuffers, framebuffers, programs.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use lean_sys::metal::{Blend, Buffer, Gpu, Pipeline, Plan, Program, Query, Reading, Refused, Setup, Spot, Target, Texture, COLORS, MAX_SIDE};
use lean_sys::shader::{Base, Form, Linked, Reads, Shader, Type, CAPTURES, LIMITS};

use super::context::Attrib;
use super::formats::{Format, Rights};
use super::names::*;
use super::texts::Share;
use super::Extension;

/// Bytes of pictures that wait for the rest of their texture.
pub const MOST_WAITING: usize = 128 << 20;

/// The places of the buffers for pixels among those that are bound.
pub const PACK_PLACE: usize = 4;
pub const UNPACK_PLACE: usize = 5;

/// Bytes that are counted while they live.
pub struct Waiting {
    pub bytes: Vec<u8>,
    count: Rc<Cell<usize>>,
}

impl Waiting {
    pub fn new(bytes: Vec<u8>, count: &Rc<Cell<usize>>) -> Option<Waiting> {
        let all = count.get().saturating_add(bytes.capacity());
        if all > MOST_WAITING {
            return None;
        }
        count.set(all);
        Some(Waiting { bytes, count: count.clone() })
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.count.set(self.count.get().saturating_sub(self.bytes.capacity()));
    }
}

#[test]
fn waiting_counts_spare_capacity_until_drop() {
    let count = Rc::new(Cell::new(0));
    let bytes = Vec::with_capacity(4096);
    let held = Waiting::new(bytes, &count).unwrap();
    assert_eq!(count.get(), held.bytes.capacity());
    drop(held);
    assert_eq!(count.get(), 0);
}

/// Where the pixels of an image are.
pub enum Place {
    /// In the store of the texture.
    Store,
    /// Nowhere, as they are all zero.
    Zero,
    /// The next step writes all of them into the store.
    Due,
    Memory(Waiting),
}

pub struct Image {
    pub size: (u32, u32),
    /// Layers, or the third side.
    pub deep: u32,
    pub format: &'static Format,
    pub place: Place,
}

/// How a texture is read, by itself or by a sampler object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub min: u32,
    pub mag: u32,
    pub wrap: [u32; 3],
    pub lod: [f32; 2],
    /// `TEXTURE_COMPARE_MODE` and the function.
    pub compare: (u32, u32),
    pub tilt: f32,
}

impl Look {
    pub const NEW: Look =
        Look { min: NEAREST_MIPMAP_LINEAR, mag: LINEAR, wrap: [REPEAT; 3], lod: [-1000.0, 1000.0], compare: (NONE, 0x203), tilt: 1.0 };
    /// For what is not complete.
    pub const BLACK: Look = Look { min: NEAREST, mag: NEAREST, wrap: [CLAMP_TO_EDGE; 3], ..Look::NEW };

    fn shrinks(&self) -> bool {
        !matches!(self.min, NEAREST | LINEAR)
    }

    /// Sets a parameter. `None` if it is none that a sampler has.
    pub fn set(&mut self, name: u32, value: f64, rights: Rights) -> Option<Result<(), u32>> {
        let number = value as u32;
        let wraps = matches!(number, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT);
        let is_two = rights.is_two;
        let ok = match name {
            TEXTURE_MIN_FILTER => matches!(number, NEAREST | LINEAR | NEAREST_MIPMAP_NEAREST..=LINEAR_MIPMAP_LINEAR).then(|| self.min = number),
            TEXTURE_MAG_FILTER => matches!(number, NEAREST | LINEAR).then(|| self.mag = number),
            TEXTURE_WRAP_S => wraps.then(|| self.wrap[0] = number),
            TEXTURE_WRAP_T => wraps.then(|| self.wrap[1] = number),
            TEXTURE_WRAP_R if is_two => wraps.then(|| self.wrap[2] = number),
            TEXTURE_MIN_LOD if is_two => (!value.is_nan()).then(|| self.lod[0] = value as f32),
            TEXTURE_MAX_LOD if is_two => (!value.is_nan()).then(|| self.lod[1] = value as f32),
            TEXTURE_COMPARE_MODE if is_two => matches!(number, NONE | COMPARE_REF_TO_TEXTURE).then(|| self.compare.0 = number),
            TEXTURE_COMPARE_FUNC if is_two => (0x200..=0x207).contains(&number).then(|| self.compare.1 = number),
            TEXTURE_MAX_ANISOTROPY if rights.has(Extension::EXT_texture_filter_anisotropic) => {
                if value.is_nan() || value < 1.0 {
                    return Some(Err(INVALID_VALUE));
                }
                self.tilt = value.min(16.0) as f32;
                Some(())
            }
            _ => return None,
        };
        Some(ok.ok_or(INVALID_ENUM))
    }

    pub fn get(&self, name: u32, rights: Rights) -> Option<f64> {
        let is_two = rights.is_two;
        Some(match name {
            TEXTURE_MIN_FILTER => self.min.into(),
            TEXTURE_MAG_FILTER => self.mag.into(),
            TEXTURE_WRAP_S => self.wrap[0].into(),
            TEXTURE_WRAP_T => self.wrap[1].into(),
            TEXTURE_WRAP_R if is_two => self.wrap[2].into(),
            TEXTURE_MIN_LOD if is_two => self.lod[0].into(),
            TEXTURE_MAX_LOD if is_two => self.lod[1].into(),
            TEXTURE_COMPARE_MODE if is_two => self.compare.0.into(),
            TEXTURE_COMPARE_FUNC if is_two => self.compare.1.into(),
            TEXTURE_MAX_ANISOTROPY if rights.has(Extension::EXT_texture_filter_anisotropic) => self.tilt.into(),
            _ => return None,
        })
    }

    /// The same for Metal. With `compares` it says whether depths pass.
    pub fn reading(&self, compares: bool) -> Reading {
        let (shrunk, between) = match self.min {
            NEAREST => (0, 0),
            LINEAR => (1, 0),
            NEAREST_MIPMAP_NEAREST => (0, 1),
            LINEAR_MIPMAP_NEAREST => (1, 1),
            NEAREST_MIPMAP_LINEAR => (0, 2),
            _ => (1, 2),
        };
        let wrap = |v| match v {
            REPEAT => 2,
            MIRRORED_REPEAT => 3,
            _ => 0,
        };
        let low = self.lod[0].clamp(0.0, 1000.0);
        let high = self.lod[1].clamp(low, 1000.0);
        Reading {
            levels: [low.to_bits(), high.to_bits()],
            compare: compares.then_some((self.compare.1.wrapping_sub(0x200)).min(7) as u8),
            tilt: self.tilt.clamp(1.0, 16.0) as u8,
            ..Reading::plain(shrunk, u8::from(self.mag == LINEAR), between, self.wrap.map(wrap))
        }
    }
}

pub struct Tex {
    /// `None` before it is bound for the first time.
    pub form: Option<Form>,
    /// By face and level.
    images: [Vec<Option<Image>>; 6],
    store: Option<Texture>,
    /// Some levels of the store, if not all of them are to be read.
    view: Option<(Range<u32>, Texture)>,
    /// How many levels it has for ever, if `texStorage` made it.
    pub fixed: Option<u32>,
    pub look: Look,
    /// `TEXTURE_BASE_LEVEL` and `TEXTURE_MAX_LEVEL`.
    pub ends: [u32; 2],
}

/// What `Gpu::clear` takes to fill the first color only.
pub fn only(color: Option<[f64; 4]>) -> [Option<[f64; 4]>; COLORS] {
    let mut all = [None; COLORS];
    all[0] = color;
    all
}

pub fn levels_of(longest: u32) -> u32 {
    32 - longest.max(1).leading_zeros()
}

fn side_of(side: u32, level: u32) -> u32 {
    side.checked_shr(level).unwrap_or(0).max(1)
}

/// Makes a part of a store as if nothing had been written to it.
fn empty(gpu: &mut Gpu, store: &Texture, at: Spot, size: (u32, u32), format: &Format) -> Result<(), Refused> {
    let target = Target::color(store, at);
    let alpha = if format.base == RGB { 1.0 } else { 0.0 };
    if format.is_depth() {
        let target = Target { depth: Some((store, at)), ..Target::default() };
        return gpu.clear(&target, &only(None), Some(1.0), Some(0));
    }
    if store.plan().pixels.draws() && format.base != LUMINANCE {
        return gpu.clear(&target, &only(Some([0.0, 0.0, 0.0, alpha])), None, None);
    }
    let pixels = match format.blank() {
        Some(one) => one.repeat(size.0 as usize * size.1 as usize),
        None => vec![0; format.pixels.size(size.0, size.1)],
    };
    gpu.upload(store, at, [0, 0, size.0, size.1], 1, &pixels)
}

impl Tex {
    pub fn new() -> Tex {
        Tex { form: None, images: Default::default(), store: None, view: None, fixed: None, look: Look::NEW, ends: [0, 1000] }
    }

    /// Drops all images.
    pub fn forget(&mut self) {
        (self.images, self.store, self.view, self.fixed) = (Default::default(), None, None, None);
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
        list[level] = Some(image).filter(|i| i.size.0 > 0 && i.size.1 > 0 && i.deep > 0);
    }

    pub fn store(&self) -> Option<&Texture> {
        self.store.as_ref()
    }

    /// What programs read, after [`settle_view`](Self::settle_view).
    pub fn seen(&self) -> Option<&Texture> {
        self.view.as_ref().map(|v| &v.1).or(self.store.as_ref())
    }

    fn faces(&self) -> usize {
        if self.form == Some(Form::Cube) { 6 } else { 1 }
    }

    /// Size and depth of a level, if the largest one is like that.
    fn level_of(&self, (w, h): (u32, u32), deep: u32, level: u32) -> ((u32, u32), u32) {
        ((side_of(w, level), side_of(h, level)), if self.form == Some(Form::Solid) { side_of(deep, level) } else { deep })
    }

    /// Whether the image at a place fits below a largest one.
    fn fits(&self, face: usize, level: u32, size: (u32, u32), deep: u32, format: &Format) -> bool {
        self.image(face, level).is_some_and(|i| (i.size, i.deep) == self.level_of(size, deep, level) && i.format == format)
    }

    /// The size, depth and format that the largest level has, or would have.
    fn root(&self) -> Option<((u32, u32), u32, &'static Format)> {
        let first = |level| (0..self.faces()).find_map(|f| self.image(f, level));
        if let Some(i) = first(0) {
            return Some((i.size, i.deep, i.format));
        }
        let most = self.images.iter().map(Vec::len).max().unwrap_or(0) as u32;
        let level = Some(self.ends[0]).filter(|l| first(*l).is_some()).or_else(|| (0..most).find(|l| first(*l).is_some()))?;
        let i = first(level)?;
        let grown = |v: u32| v.checked_shl(level).filter(|g| g >> level == v && *g <= MAX_SIDE);
        let deep = if self.form == Some(Form::Solid) { grown(i.deep)? } else { i.deep };
        Some(((grown(i.size.0)?, grown(i.size.1)?), deep, i.format))
    }

    /// Brings the images into one store, as far as they fit the largest one.
    pub fn settle(&mut self, gpu: &mut Gpu) -> Result<(), Refused> {
        let faces = self.faces();
        let has = |i: &Option<Image>, test: fn(&Place) -> bool| i.as_ref().is_some_and(|i| test(&i.place));
        let is_done = |p: &Place| matches!(p, Place::Store);
        if self.store.is_some() && self.images.iter().take(faces).flatten().all(|i| i.is_none() || has(i, is_done)) {
            return Ok(());
        }
        let (Some((size, deep, format)), Some(form)) = (self.root(), self.form) else { return Ok(()) };
        if form == Form::Cube && size.0 != size.1 {
            return Ok(());
        }
        let shrinks = self.images.iter().take(faces).flat_map(|f| f.iter().skip(1)).any(Option::is_some);
        let longest = size.0.max(size.1).max(if form == Form::Solid { deep } else { 1 });
        let levels = self.fixed.unwrap_or(if shrinks { levels_of(longest) } else { 1 });
        let plan = Plan { form, deep, levels, ..Plan::flat(format.pixels, size.0, size.1) };
        let old = self.store.take_if(|s| Plan { levels, ..s.plan() } != plan || s.levels() < levels);
        let is_new = self.store.is_none();
        let slices = |t: ((u32, u32), u32)| if form == Form::Cube { 1 } else { t.1 };
        if is_new {
            self.view = None;
            let made = gpu.make(&plan)?;
            for face in 0..faces {
                for level in 0..self.images[face].len() as u32 {
                    let fits = level < levels && self.fits(face, level, size, deep, format);
                    let area = self.level_of(size, deep, level);
                    let Some(image) = self.image_mut(face, level).filter(|i| matches!(i.place, Place::Store)) else { continue };
                    // What does not fit any more is lost, which only strange uses of levels can see.
                    let copied = fits
                        && old.as_ref().is_some_and(|old| {
                            let mut all = (0..slices(area)).map(|z| Spot { level, face: face as u32 + z });
                            all.all(|at| gpu.copy(old, at, [0, 0, area.0.0, area.0.1], &made, at, [0, 0]).is_ok())
                        });
                    if !copied {
                        image.place = Place::Zero;
                    }
                }
            }
            self.store = Some(made);
        }
        for face in 0..faces {
            for level in 0..self.images[face].len() as u32 {
                let (fits, area) = (self.fits(face, level, size, deep, format), self.level_of(size, deep, level));
                let Some(store) = self.store.as_ref().filter(|s| fits && level < s.levels()) else { continue };
                let Some(image) = self.images[face][level as usize].as_mut() else { continue };
                let at = |z: u32| Spot { level, face: face as u32 + z };
                match &image.place {
                    Place::Store => continue,
                    Place::Due => {}
                    // A new store has zeros.
                    Place::Zero if is_new && image.format.blank().is_none() => {}
                    Place::Zero => {
                        for z in 0..slices(area) {
                            empty(gpu, store, at(z), image.size, image.format)?;
                        }
                    }
                    Place::Memory(w) => gpu.upload(store, at(0), [0, 0, image.size.0, image.size.1], slices(area), &w.bytes)?,
                }
                image.place = Place::Store;
            }
        }
        Ok(())
    }

    /// The first and the last level that programs read when they need all.
    fn chain(&self) -> Option<(u32, u32)> {
        let first = self.fixed.map_or(self.ends[0], |n| self.ends[0].min(n - 1));
        let i = self.image(0, first)?;
        let longest = i.size.0.max(i.size.1).max(if self.form == Some(Form::Solid) { i.deep } else { 1 });
        let last = (first + levels_of(longest) - 1).min(self.ends[1]);
        let last = self.fixed.map_or(last, |n| last.min(n - 1));
        (first <= last).then_some((first, last))
    }

    /// The levels that are read when it is seen like that.
    pub fn levels_read(&self, look: &Look) -> Option<Range<u32>> {
        let (first, last) = self.chain()?;
        Some(first..if look.shrinks() { last + 1 } else { first + 1 })
    }

    /// Makes the view of the levels that are to be read. The images are in the store.
    pub fn settle_view(&mut self, gpu: &Gpu) -> Result<(), Refused> {
        let (Some((first, last)), Some(store)) = (self.chain(), &self.store) else { return Ok(()) };
        let range = first..(last + 1).min(store.levels());
        if range == (0..store.levels()) {
            self.view = None;
        } else if self.view.as_ref().is_none_or(|v| v.0 != range) {
            self.view = Some((range.clone(), gpu.part(store, range, None)?));
        }
        Ok(())
    }

    /// Whether programs can read it like that; if not, they see black.
    pub fn is_complete(&self, look: &Look, rights: Rights) -> bool {
        let Some((first, last)) = self.chain() else { return false };
        let Some(base) = self.image(0, first) else { return false };
        let is_like = |face: usize, level: u32| {
            self.image(face, level).is_some_and(|i| (i.size, i.deep) == self.level_of(base.size, base.deep, level - first) && i.format == base.format)
        };
        if !(0..self.faces()).all(|f| is_like(f, first)) || (self.faces() == 6 && base.size.0 != base.size.1) {
            return false;
        }
        let (w, h) = base.size;
        if !rights.is_two && !(w.is_power_of_two() && h.is_power_of_two()) && (look.shrinks() || look.wrap[..2] != [CLAMP_TO_EDGE; 2]) {
            return false;
        }
        let smooth = look.mag == LINEAR || !matches!(look.min, NEAREST | NEAREST_MIPMAP_NEAREST);
        let compares = look.compare.0 != NONE || !rights.is_two;
        if smooth && !(if base.format.is_depth() { compares } else { rights.smooths(base.format) }) {
            return false;
        }
        !look.shrinks() || (first + 1..=last).all(|l| (0..self.faces()).all(|f| is_like(f, l)))
    }

    /// `generateMipmap`
    pub fn shrink(&mut self, gpu: &mut Gpu) -> Result<(), Refused> {
        let Some((first, last)) = self.chain() else { return Ok(()) };
        let Some((size, deep, format)) = self.image(0, first).map(|i| (i.size, i.deep, i.format)) else { return Ok(()) };
        for face in 0..self.faces() {
            for level in first + 1..=last {
                let (size, deep) = self.level_of(size, deep, level - first);
                self.set_image(face, level, Image { size, deep, format, place: Place::Due });
            }
        }
        self.settle(gpu)?;
        let Some(store) = self.store.as_ref().filter(|s| last < s.levels() && first < last) else { return Ok(()) };
        if (first, last + 1) == (0, store.levels()) {
            return gpu.shrink(store);
        }
        let part = gpu.part(store, first..last + 1, None)?;
        gpu.shrink(&part)
    }
}

pub struct Render {
    pub format: &'static Format,
    pub size: (u32, u32),
    pub samples: u32,
    pub store: Option<Texture>,
    pub bound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attached {
    None,
    /// A texture, a level, and a face or a layer of it.
    Texture(u32, u32, u32),
    Render(u32),
}

/// The places after the colors: depth, stencil, and both of them for WebGL 1.
pub const DEPTH_PLACE: usize = COLORS;
pub const STENCIL_PLACE: usize = COLORS + 1;
pub const BOTH_PLACE: usize = COLORS + 2;

#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub parts: [Attached; COLORS + 3],
    /// `drawBuffers`, and the color for `readBuffer`.
    pub draws: [bool; COLORS],
    pub reads: Option<u8>,
    pub bound: bool,
}

impl Frame {
    pub fn new() -> Frame {
        let mut draws = [false; COLORS];
        draws[0] = true;
        Frame { parts: [Attached::None; COLORS + 3], draws, reads: Some(0), bound: false }
    }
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
    /// The colors that it writes, by name.
    pub outputs: Vec<(std::sync::Arc<str>, u32)>,
    /// All uniforms that script can ask about, first those without a block.
    pub actives: Vec<Active>,
    /// The place of a buffer for each block.
    pub bindings: Vec<u32>,
    /// Of all this, and of the pipelines.
    pub share: Share,
    pub pipeline_shares: Vec<Share>,
}

/// A uniform, as `getActiveUniforms` tells it.
pub struct Active {
    pub name: String,
    pub kind: u32,
    pub size: u32,
    /// The number of the block or -1, and then likewise the place in it and the bytes between elements and between columns.
    pub block: i32,
    pub offset: i32,
    pub array: i32,
    pub matrix: i32,
    pub by_rows: bool,
}

#[derive(Default)]
pub struct ProgramObject {
    pub shaders: Vec<u32>,
    /// The places that attributes are to have.
    pub wanted: HashMap<String, (u32, Share)>,
    /// What it is to write into buffers, and whether each has its own.
    pub writes: (Vec<String>, bool),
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
    /// Attributes that Metal cannot read as they are, written anew: which, how many elements, and those.
    pub rewritten: Vec<(Layout, usize, Buffer)>,
}

/// How the elements of an attribute lie in a buffer: offset, stride, size, type, normalized, whole.
pub type Layout = (usize, usize, u32, u32, bool, bool);

/// The attributes of a vertex array, and its buffer of indices.
#[derive(Clone)]
pub struct Array {
    pub attribs: [Attrib; LIMITS.attributes as usize],
    pub elements: u32,
    pub bound: bool,
}

/// A part of a buffer for a block or for what is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bound {
    pub buffer: u32,
    pub offset: usize,
    /// `None` for all of it.
    pub size: Option<usize>,
}

#[derive(Default)]
pub struct QueryObject {
    /// 0 before it is used.
    pub target: u32,
    pub query: Option<Query>,
    /// Primitives that were written.
    pub count: u32,
    pub active: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Feedback {
    pub buffers: [Bound; CAPTURES],
    /// The mode and the program, while it is active.
    pub active: Option<(u32, u32)>,
    pub paused: bool,
    /// Vertices that were written since it began.
    pub written: usize,
    pub bound: bool,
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
    pub arrays: HashMap<u32, Box<Array>>,
    pub samplers: HashMap<u32, Look>,
    pub queries: HashMap<u32, QueryObject>,
    /// The number of the work that each waits for.
    pub syncs: HashMap<u32, u64>,
    pub feedbacks: HashMap<u32, Feedback>,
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
            + self.arrays.len() * size_of::<Array>()
            + self.samplers.len() * size_of::<Look>()
            + self.queries.len() * size_of::<QueryObject>()
            + self.syncs.len() * 16
            + self.feedbacks.len() * size_of::<Feedback>()
    }
}

/// The pictures behind a framebuffer.
#[derive(Clone, Copy)]
pub struct Surface<'a> {
    /// Those that are drawn on.
    pub target: Target<'a>,
    pub size: (u32, u32),
    /// The formats of the colors that are drawn on.
    pub formats: [Option<&'static Format>; COLORS],
    pub depth: bool,
    pub stencil: bool,
    pub samples: u32,
    /// All that there are, whether they are drawn on or not.
    pub parts: [Attached; COLORS + 3],
    /// What is read.
    pub read: Option<(&'a Texture, Spot, &'static Format)>,
    /// The format of what has the depths.
    pub depth_format: Option<&'static Format>,
}

impl Surface<'_> {
    /// Whether levels of a texture are drawn on.
    pub fn draws_on(&self, id: u32, levels: Range<u32>) -> bool {
        self.parts.iter().any(|p| matches!(p, Attached::Texture(t, l, _) if *t == id && levels.contains(l)))
    }
}

impl Objects {
    /// Makes sure that the textures of a framebuffer can be drawn on.
    pub fn settle_frame(&mut self, id: u32, gpu: &mut Gpu) -> Result<(), Refused> {
        let Some(frame) = self.frames.get(&id) else { return Ok(()) };
        for part in frame.parts {
            if let Attached::Texture(t, ..) = part {
                if let Some(texture) = self.textures.get_mut(&t) {
                    texture.settle(gpu)?;
                }
            }
        }
        Ok(())
    }

    /// The picture at a place of a framebuffer.
    fn attached(&self, part: Attached) -> Option<(&Texture, Spot, &'static Format, (u32, u32), u32)> {
        match part {
            Attached::None => None,
            Attached::Texture(id, level, face) => {
                let texture = self.textures.get(&id)?;
                let is_cube = texture.form == Some(Form::Cube);
                let image = texture.image(if is_cube { face as usize } else { 0 }, level).filter(|i| matches!(i.place, Place::Store))?;
                (is_cube || face < image.deep).then_some((texture.store()?, Spot { level, face }, image.format, image.size, 1))
            }
            Attached::Render(id) => {
                let render = self.renders.get(&id)?;
                Some((render.store.as_ref()?, Spot::default(), render.format, render.size, render.samples))
            }
        }
    }

    /// The pictures of a framebuffer, or its status if it is not complete.
    pub fn surface(&self, id: u32, rights: Rights) -> Result<Surface<'_>, u32> {
        let frame = self.frames.get(&id).ok_or(FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT)?;
        let [depth, stencil, both] = [DEPTH_PLACE, STENCIL_PLACE, BOTH_PLACE].map(|p| frame.parts[p]);
        let many = [depth, stencil, both].iter().filter(|p| **p != Attached::None).count() > 1;
        if many && (!rights.is_two || depth != stencil) {
            return Err(FRAMEBUFFER_UNSUPPORTED);
        }
        let mut out = Surface {
            target: Target::default(),
            size: (0, 0),
            formats: [None; COLORS],
            depth: false,
            stencil: false,
            samples: 0,
            parts: frame.parts,
            read: None,
            depth_format: None,
        };
        let mut all = Target::default();
        let is_empty = frame.parts.iter().all(|p| *p == Attached::None);
        for (place, part) in frame.parts.iter().enumerate().filter(|p| *p.1 != Attached::None) {
            let bad = FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            let (texture, at, format, size, samples) = self.attached(*part).ok_or(bad)?;
            let is_one = !rights.is_two;
            let fits = match place {
                DEPTH_PLACE => format.base == DEPTH_COMPONENT || (!is_one && format.base == DEPTH_STENCIL),
                STENCIL_PLACE => format.base == STENCIL_INDEX8 || (!is_one && format.base == DEPTH_STENCIL),
                BOTH_PLACE => format.base == DEPTH_STENCIL,
                _ => !format.is_depth() && rights.draws(format),
            };
            if !fits {
                return Err(bad);
            }
            if out.samples != 0 && out.samples != samples {
                return Err(FRAMEBUFFER_INCOMPLETE_MULTISAMPLE);
            }
            if out.samples != 0 && out.size != size {
                return Err(FRAMEBUFFER_INCOMPLETE_DIMENSIONS);
            }
            (out.size, out.samples) = (size, samples);
            if place >= COLORS {
                out.depth |= place != STENCIL_PLACE;
                out.stencil |= place != DEPTH_PLACE;
                out.depth_format = Some(format);
                (all.depth, out.target.depth) = (Some((texture, at)), Some((texture, at)));
                continue;
            }
            all.colors[place] = Some((texture, at));
            if frame.draws[place] {
                out.target.colors[place] = Some((texture, at));
                out.formats[place] = Some(format);
            }
            if frame.reads == Some(place as u8) {
                out.read = Some((texture, at, format));
            }
        }
        if is_empty {
            return Err(FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
        }
        // The same picture twice, or more than fits.
        all.size().ok_or(FRAMEBUFFER_UNSUPPORTED)?;
        Ok(out)
    }
}

/// The number of a type in WebGL.
pub fn type_name(ty: Type) -> u32 {
    let (cols, rows) = (u32::from(ty.cols), u32::from(ty.rows));
    if let Base::Sampler(s) = ty.base {
        return match (s.reads, s.form) {
            (Reads::Float, Form::Flat) => SAMPLER_2D,
            (Reads::Float, Form::Cube) => SAMPLER_CUBE,
            (Reads::Float, Form::Layers) => SAMPLER_2D_ARRAY,
            (Reads::Float, Form::Solid) => SAMPLER_3D,
            (Reads::Shadow, Form::Cube) => SAMPLER_CUBE_SHADOW,
            (Reads::Shadow, Form::Layers) => SAMPLER_2D_ARRAY_SHADOW,
            (Reads::Shadow, _) => SAMPLER_2D_SHADOW,
            (Reads::Int, Form::Flat) => INT_SAMPLER_2D,
            (Reads::Int, Form::Cube) => INT_SAMPLER_CUBE,
            (Reads::Int, Form::Layers) => INT_SAMPLER_2D_ARRAY,
            (Reads::Int, Form::Solid) => INT_SAMPLER_3D,
            (Reads::Uint, Form::Flat) => UNSIGNED_INT_SAMPLER_2D,
            (Reads::Uint, Form::Cube) => UNSIGNED_INT_SAMPLER_CUBE,
            (Reads::Uint, Form::Layers) => UNSIGNED_INT_SAMPLER_2D_ARRAY,
            (Reads::Uint, Form::Solid) => UNSIGNED_INT_SAMPLER_3D,
        };
    }
    if ty.is_matrix() {
        if cols == rows {
            return FLOAT_MAT2 + rows - 2;
        }
        // 2x3, 2x4, 3x2, 3x4, 4x2, 4x3
        let other = if rows > cols { rows - 3 } else { rows - 2 };
        return FLOAT_MAT2X3 + (cols - 2) * 2 + other;
    }
    let (one, more) = match ty.base {
        Base::Float => (FLOAT, FLOAT_VEC2),
        Base::Int => (INT, INT_VEC2),
        Base::Uint => (UNSIGNED_INT, UNSIGNED_INT_VEC2),
        _ => (BOOL, BOOL_VEC2),
    };
    if rows == 1 { one } else { more + rows - 2 }
}

/// `blendEquation` and `blendFunc` in the numbers of Metal.
pub fn blend(equations: [u32; 2], functions: [u32; 4]) -> Blend {
    let equation = |e| match e {
        FUNC_SUBTRACT => 1,
        FUNC_REVERSE_SUBTRACT => 2,
        MIN => 3,
        MAX => 4,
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
