//! What a context draws, clears and reads.

use std::os::fd::OwnedFd;

use lean_sys::metal::{
    Blend, Buffer, Color, Draw, Fetch, Format, Number, Reading, Setup, Shape, Shared, Source, Spot, Stencil, Target, Texture, Vertices, COLORS,
};

use lean_sys::shader::Form;

use super::context::{refused, Attrib, Context, Outcome, Side, PROGRAM};
use super::names::*;
use super::objects::{blend, only, Surface};
use super::pixels::has_alpha;
use super::Shown;

/// Indices that are made for one draw.
const MOST_INDICES: usize = 1 << 24;
/// Bytes of attributes that are written anew for one draw, as Metal cannot read them as they are.
const MOST_REWRITTEN: usize = 64 << 20;

/// The comparison of GL in the numbers of Metal.
fn compare(func: u32) -> u8 {
    func.wrapping_sub(0x200).min(7) as u8
}

fn operation(op: u32) -> u8 {
    match op {
        0 => 1,
        REPLACE => 2,
        INCR => 3,
        DECR => 4,
        INVERT => 5,
        INCR_WRAP => 6,
        DECR_WRAP => 7,
        _ => 0,
    }
}

fn stencil(side: &Side) -> Stencil {
    let [fail, depth_fail, pass] = side.ops.map(operation);
    Stencil { compare: compare(side.func), fail, depth_fail, pass, read: side.mask & 0xff, write: side.write & 0xff }
}

fn reference(side: &Side) -> u32 {
    side.reference.clamp(0, 255) as u32
}

/// A rectangle of script within `width` and `height`: x, y, width, height.
fn within([x, y, w, h]: [i32; 4], (width, height): (u32, u32)) -> [u32; 4] {
    let part = |at: i32, len: i32, side: u32| {
        let start = i64::from(at).clamp(0, i64::from(side));
        let end = (i64::from(at) + i64::from(len)).clamp(start, i64::from(side));
        (start as u32, (end - start) as u32)
    };
    let ((x, w), (y, h)) = (part(x, w, width), part(y, h, height));
    [x, y, w, h]
}

/// The indices of a draw that Metal has no word for, as those of lines or triangles.
fn spread(mode: u32, count: usize, at: impl Fn(usize) -> u32) -> Vec<u32> {
    match mode {
        LINE_LOOP if count >= 2 => (0..count).chain([0]).map(at).collect(),
        TRIANGLE_FAN => (2..count).flat_map(|i| [at(0), at(i - 1), at(i)]).collect(),
        LINE_LOOP => Vec::new(),
        _ => (0..count).map(at).collect(),
    }
}

/// How many vertices or indices [`spread`] makes of `count`.
fn spread_len(mode: u32, count: usize) -> usize {
    match mode {
        LINE_LOOP => count.saturating_add(1),
        TRIANGLE_FAN => count.saturating_mul(3),
        _ => count,
    }
}

fn shape(mode: u32) -> Option<Shape> {
    Some(match mode {
        POINTS => Shape::Points,
        LINES => Shape::Lines,
        LINE_LOOP | LINE_STRIP => Shape::LineStrip,
        TRIANGLES | TRIANGLE_FAN => Shape::Triangles,
        TRIANGLE_STRIP => Shape::TriangleStrip,
        _ => return None,
    })
}

/// Bytes of one element of an attribute.
fn width_of(a: &Attrib) -> usize {
    let one = match a.kind {
        FLOAT => 4,
        SHORT | UNSIGNED_SHORT => 2,
        _ => 1,
    };
    one * a.size as usize
}

/// How Metal can read an attribute as it is.
fn native(a: &Attrib) -> Option<Format> {
    let number = match (a.kind, a.normalized) {
        (FLOAT, _) => Number::Float,
        (BYTE, true) => Number::I8,
        (UNSIGNED_BYTE, true) => Number::U8,
        (SHORT, true) => Number::I16,
        (UNSIGNED_SHORT, true) => Number::U16,
        _ => return None,
    };
    let stride = if a.stride == 0 { width_of(a) } else { a.stride as usize };
    let fits = a.offset % 4 == 0 && stride % 4 == 0 && stride >= width_of(a);
    fits.then_some(Format { number, count: a.size as u8 })
}

/// The first `count` elements of an attribute, each as four floats.
fn rewrite(a: &Attrib, bytes: &[u8], count: usize) -> Option<Vec<u8>> {
    let size = width_of(a);
    let stride = if a.stride == 0 { size } else { a.stride as usize };
    let one = size / a.size.max(1) as usize;
    let mut out = Vec::with_capacity(count.checked_mul(16)?);
    for i in 0..count {
        let from = a.offset.checked_add(i.checked_mul(stride)?)?;
        let element = bytes.get(from..from.checked_add(size)?)?;
        let mut value = [0.0f32, 0.0, 0.0, 1.0];
        for (to, b) in value.iter_mut().zip(element.chunks_exact(one)) {
            let (v, most) = match (a.kind, b) {
                (BYTE, [b]) => (f32::from(*b as i8), 127.0),
                (UNSIGNED_BYTE, [b]) => (f32::from(*b), 255.0),
                (SHORT, [b, c]) => (f32::from(i16::from_le_bytes([*b, *c])), 32767.0),
                (UNSIGNED_SHORT, [b, c]) => (f32::from(u16::from_le_bytes([*b, *c])), 65535.0),
                (_, [b, c, d, e]) => (f32::from_le_bytes([*b, *c, *d, *e]), 1.0),
                _ => (0.0, 1.0),
            };
            *to = if a.normalized && a.kind != FLOAT { (v / most).max(-1.0) } else { v };
        }
        out.extend(value.iter().flat_map(|v| v.to_le_bytes()));
    }
    Some(out)
}

/// How the colors of a target are written.
fn colors(target: &Target, blend: Option<Blend>, mask: [bool; 4]) -> [Option<Color>; COLORS] {
    target.colors.map(|c| c.map(|(t, _)| Color { pixels: t.plan().pixels, blend, mask }))
}

/// What a draw takes its vertices from, before it is known which attributes it needs.
enum Wanted {
    Row { first: u32, count: u32 },
    /// From the buffer of indices of script, at this byte.
    Own { offset: usize, count: u32, wide: bool },
    Made(Vec<u32>),
}

impl Context {
    /// Has the screen begin empty if it was seen.
    fn refresh(&mut self) -> Outcome<()> {
        if !std::mem::take(&mut self.seen) {
            return Ok(());
        }
        let color = [0.0, 0.0, 0.0, if self.has.alpha { 0.0 } else { 1.0 }];
        let target = self.screen.target();
        let depth = self.screen.depth.is_some();
        self.gpu.clear(&target, &only(Some(color)), depth.then_some(1.0), depth.then_some(0)).map_err(refused)
    }

    /// Makes ready what is drawn on.
    fn settle(&mut self) -> Outcome<()> {
        if self.s.frame == 0 {
            return self.refresh();
        }
        self.objects.settle_frame(self.s.frame, &mut self.gpu).map_err(refused)?;
        self.objects.surface(self.s.frame).map(drop).map_err(|_| INVALID_FRAMEBUFFER_OPERATION)
    }

    /// What is drawn on, after [`settle`](Self::settle).
    fn surface(&self) -> Outcome<Surface<'_>> {
        if self.s.frame != 0 {
            return self.objects.surface(self.s.frame).map_err(|_| INVALID_FRAMEBUFFER_OPERATION);
        }
        Ok(Surface {
            target: self.screen.target(),
            size: self.size(),
            format: Some(if self.has.alpha { RGBA } else { RGB }),
            depth: self.has.depth,
            stencil: self.has.stencil,
            texture: None,
        })
    }

    pub(super) fn clear(&mut self, bits: u32) -> Outcome<()> {
        if bits & !(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) != 0 {
            return Err(INVALID_VALUE);
        }
        self.settle()?;
        if self.filler.is_none() {
            self.filler = Some(self.gpu.program(&lean_sys::shader::filler()).map_err(|_| OUT_OF_MEMORY)?);
        }
        let surface = match self.s.frame {
            0 => None,
            id => Some(self.objects.surface(id).map_err(|_| INVALID_FRAMEBUFFER_OPERATION)?),
        };
        // Borrowed by parts, as drawing needs the rest.
        let (gpu, s) = (&mut self.gpu, &self.s);
        let (target, size, format, depth, stencil) = match &surface {
            Some(f) => (f.target, f.size, f.format, f.depth, f.stencil),
            None => {
                (self.screen.target(), self.screen.color.size(), Some(if self.has.alpha { RGBA } else { RGB }), self.has.depth, self.has.stencil)
            }
        };
        let alpha = format.is_some_and(has_alpha);
        let mut color = s.clear_color;
        if !alpha {
            color[3] = 1.0;
        }
        let mask = [s.mask[0], s.mask[1], s.mask[2], s.mask[3] || !alpha];
        let color_on = bits & COLOR_BUFFER_BIT != 0 && format.is_some() && s.mask.contains(&true);
        let depth_on = bits & DEPTH_BUFFER_BIT != 0 && depth && s.depth_write;
        let write = s.sides[0].write & 0xff;
        let stencil_on = bits & STENCIL_BUFFER_BIT != 0 && stencil && write != 0;
        if !(color_on || depth_on || stencil_on) {
            return Ok(());
        }
        let area = if s.scissor_test { within(s.scissor, size) } else { [0, 0, size.0, size.1] };
        let value = (s.clear_stencil & 0xff) as u32;
        let whole = area == [0, 0, size.0, size.1] && (!color_on || mask == [true; 4]) && (!stencil_on || write == 0xff);
        if whole {
            let color = color_on.then(|| color.map(f64::from));
            gpu.clear(&target, &only(color), depth_on.then_some(f64::from(s.clear_depth)), stencil_on.then_some(value)).map_err(refused)?;
        } else {
            let setup = Setup {
                inputs: Vec::new(),
                colors: colors(&target, None, if color_on { mask } else { [false; 4] }),
                depth: target.depth.map(|d| d.0.plan().pixels),
                samples: 1,
                captures: false,
            };
            if !self.fillers.contains_key(&setup) {
                let program = self.filler.as_ref().ok_or(OUT_OF_MEMORY)?;
                let made = gpu.pipeline(program, &setup).map_err(|_| OUT_OF_MEMORY)?;
                self.fillers.insert(setup.clone(), made);
            }
            let pipeline = self.fillers.get(&setup).ok_or(OUT_OF_MEMORY)?;
            let side = Stencil { compare: 7, fail: 0, depth_fail: 0, pass: 2, read: 0xff, write };
            let state = gpu.depth_state(7, depth_on, stencil_on.then_some([side; 2])).map_err(refused)?;
            let near = [s.clear_depth, 0.0, 0.0, 0.0];
            gpu.draw(&Draw {
                target,
                pipeline,
                depth: &state,
                sources: &[],
                constants: [&near, &color],
                blocks: [&[], &[]],
                textures: [&[], &[]],
                viewport: [0.0, 0.0, f64::from(size.0), f64::from(size.1), 0.0, 1.0],
                scissor: area,
                cull: 0,
                front_is_left: false,
                blend_color: [0.0; 4],
                stencil: [value; 2],
                bias: [0.0; 2],
                shape: Shape::Triangles,
                vertices: Vertices::Row { first: 0, count: 3 },
                instances: 1,
            })
            .map_err(refused)?;
        }
        self.drawn |= self.s.frame == 0;
        Ok(())
    }

    pub(super) fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) -> Outcome<()> {
        shape(mode).ok_or(INVALID_ENUM)?;
        if first < 0 || count < 0 {
            return Err(INVALID_VALUE);
        }
        let (first, count) = (first as u32, count as u32);
        if count == 0 {
            // It is checked all the same, but there is nothing to see.
            return self.check_program();
        }
        // The last index must be one that GL has.
        if first.checked_add(count).is_none_or(|end| end > i32::MAX as u32) {
            return Err(INVALID_OPERATION);
        }
        let wanted = match mode {
            LINE_LOOP | TRIANGLE_FAN => {
                if spread_len(mode, count as usize) > MOST_INDICES {
                    return Err(OUT_OF_MEMORY);
                }
                Wanted::Made(spread(mode, count as usize, |i| first + i as u32))
            }
            _ => Wanted::Row { first, count },
        };
        self.draw(mode, wanted, first + count - 1)
    }

    pub(super) fn draw_elements(&mut self, mode: u32, count: i32, kind: u32, offset: f64) -> Outcome<()> {
        shape(mode).ok_or(INVALID_ENUM)?;
        let size = match kind {
            UNSIGNED_BYTE => 1,
            UNSIGNED_SHORT => 2,
            // Script only gets here with the extension.
            UNSIGNED_INT => 4,
            _ => return Err(INVALID_ENUM),
        };
        if count < 0 || offset.is_nan() || offset < 0.0 {
            return Err(INVALID_VALUE);
        }
        let (count, offset) = (count as usize, offset as usize);
        if offset % size != 0 {
            return Err(INVALID_OPERATION);
        }
        self.check_program()?;
        let buffer = self.objects.buffers.get(&self.s.buffers[1]).ok_or(INVALID_OPERATION)?;
        if count == 0 {
            return Ok(());
        }
        let data = buffer.data.as_ref().ok_or(INVALID_OPERATION)?;
        let bytes = offset.checked_add(count.saturating_mul(size)).and_then(|end| data.bytes().get(offset..end)).ok_or(INVALID_OPERATION)?;
        let highest = match size {
            1 => bytes.iter().max().map(|b| u32::from(*b)),
            _ => data.highest(offset, count, size == 4, false),
        }
        .ok_or(INVALID_OPERATION)?;
        // In strips, Metal takes the highest index for an end.
        let ends = size == 2 && highest == 0xffff && matches!(mode, LINE_STRIP | TRIANGLE_STRIP);
        let wanted = if size == 1 || ends || matches!(mode, LINE_LOOP | TRIANGLE_FAN) {
            if spread_len(mode, count) > MOST_INDICES {
                return Err(OUT_OF_MEMORY);
            }
            let at = |i: usize| {
                let b = |n: usize| u32::from(bytes.get(i * size + n).copied().unwrap_or(0));
                match size {
                    1 => b(0),
                    2 => b(0) | b(1) << 8,
                    _ => b(0) | b(1) << 8 | b(2) << 16 | b(3) << 24,
                }
            };
            Wanted::Made(spread(mode, count, at))
        } else {
            Wanted::Own { offset, count: count as u32, wide: size == 4 }
        };
        self.draw(mode, wanted, highest)
    }

    fn check_program(&self) -> Outcome<()> {
        let program = self.objects.programs.get(&self.s.program).ok_or(INVALID_OPERATION)?;
        program.ready.as_ref().map(drop).ok_or(INVALID_OPERATION)
    }

    /// Draws vertices of which the highest is `last`.
    fn draw(&mut self, mode: u32, wanted: Wanted, last: u32) -> Outcome<()> {
        self.check_program()?;
        let shape = shape(mode).ok_or(INVALID_ENUM)?;
        if self.s.stencil_test {
            // WebGL does not allow what not every system can do.
            let [front, back] = &self.s.sides;
            if front.reference != back.reference || front.mask & 0xff != back.mask & 0xff || front.write & 0xff != back.write & 0xff {
                return Err(INVALID_OPERATION);
            }
        }
        self.settle()?;
        self.settle_textures()?;
        let has = self.has;
        let screen_size = self.size();
        // Apart from each other, as the program is changed while the rest is read.
        let mut programs = std::mem::take(&mut self.objects.programs);
        let outcome = (|| -> Outcome<()> {
            let ready = programs.get_mut(&self.s.program).and_then(|p| p.ready.as_mut()).ok_or(INVALID_OPERATION)?;
            let s = &self.s;
            let surface = if s.frame == 0 {
                Surface {
                    target: self.screen.target(),
                    size: screen_size,
                    format: Some(if has.alpha { RGBA } else { RGB }),
                    depth: has.depth,
                    stencil: has.stencil,
                    texture: None,
                }
            } else {
                self.objects.surface(s.frame).map_err(|_| INVALID_FRAMEBUFFER_OPERATION)?
            };
            let gpu = &mut self.gpu;

            // ----- attributes -----
            let count = last as usize + 1;
            let mut inputs = Vec::new();
            // First those that are written anew, so that they stay where they are.
            let mut rewritten: Vec<(u32, Buffer)> = Vec::new();
            for input in &ready.linked.attributes {
                for location in input.location..input.location + u32::from(input.ty.cols) {
                    let a = s.attribs.get(location as usize).ok_or(INVALID_OPERATION)?;
                    let mut fetch = Fetch { location, format: Format { number: Number::Float, count: 4 }, stride: 0, every: 0 };
                    if a.enabled {
                        let data = self.objects.buffers.get(&a.buffer).and_then(|b| b.data.as_ref()).ok_or(INVALID_OPERATION)?;
                        let size = width_of(a);
                        let stride = if a.stride == 0 { size } else { a.stride as usize };
                        let end = (last as usize).checked_mul(stride).and_then(|v| v.checked_add(a.offset)?.checked_add(size));
                        if end.is_none_or(|end| end > data.bytes().len()) {
                            return Err(INVALID_OPERATION);
                        }
                        if let Some(format) = native(a) {
                            (fetch.format, fetch.stride) = (format, stride as u32);
                        } else {
                            if count.saturating_mul(16) > MOST_REWRITTEN {
                                return Err(OUT_OF_MEMORY);
                            }
                            let made = rewrite(a, data.bytes(), count).ok_or(INVALID_OPERATION)?;
                            rewritten.push((location, gpu.buffer_with(&made).map_err(refused)?));
                            fetch.stride = 16;
                        }
                    }
                    inputs.push(fetch);
                }
            }
            let mut sources = Vec::with_capacity(inputs.len());
            for fetch in &inputs {
                let a = s.attribs.get(fetch.location as usize).ok_or(INVALID_OPERATION)?;
                sources.push(if !a.enabled {
                    Source::Value(a.value.map(f32::to_bits))
                } else if let Some((_, own)) = rewritten.iter().find(|r| r.0 == fetch.location) {
                    Source::Buffer(own, 0)
                } else {
                    let data = self.objects.buffers.get(&a.buffer).and_then(|b| b.data.as_ref()).ok_or(INVALID_OPERATION)?;
                    Source::Buffer(data, a.offset)
                });
            }

            // ----- textures -----
            let mut textures: [Vec<(&Texture, &lean_sys::metal::Sampler)>; 2] = [Vec::new(), Vec::new()];
            let mut kinds = [None; super::context::UNITS];
            for (stage, list) in textures.iter_mut().enumerate() {
                for (unit, sampler) in ready.units[stage].iter().zip(&ready.linked.samplers()[stage]) {
                    let cube = &(sampler.form == Form::Cube);
                    let kind = kinds.get_mut(*unit as usize).ok_or(INVALID_OPERATION)?;
                    if kind.replace(*cube).is_some_and(|k| k != *cube) {
                        return Err(INVALID_OPERATION);
                    }
                    let id = s.units[*unit as usize][usize::from(*cube)];
                    if id != 0 && surface.texture == Some(id) {
                        // It would read what it draws.
                        return Err(INVALID_OPERATION);
                    }
                    let own = self.objects.textures.get(&id).filter(|t| t.is_complete());
                    let (texture, key) = match own.and_then(|t| Some((t.store()?, t))) {
                        Some((store, t)) => (store, [t.min, t.mag, t.wrap[0], t.wrap[1]]),
                        None => (self.black[usize::from(*cube)].as_ref().ok_or(OUT_OF_MEMORY)?, BLACK),
                    };
                    list.push((texture, self.samplers.get(&key).ok_or(OUT_OF_MEMORY)?));
                }
            }

            // ----- the rest -----
            let alpha = surface.format.is_some_and(has_alpha);
            let setup = Setup {
                inputs,
                colors: colors(&surface.target, s.blend.then(|| blend(s.equations, s.functions)), [s.mask[0], s.mask[1], s.mask[2], s.mask[3] && alpha]),
                depth: surface.target.depth.map(|d| d.0.plan().pixels),
                samples: 1,
                captures: false,
            };
            if !ready.pipelines.contains_key(&setup) {
                if ready.pipelines.len() >= 256 {
                    ready.pipelines.clear();
                    ready.pipeline_shares.clear();
                }
                let share = self.texts.count(PROGRAM).or_else(|| {
                    // Those that this program has can be made again.
                    ready.pipelines.clear();
                    ready.pipeline_shares.clear();
                    self.texts.count(PROGRAM)
                });
                let share = share.ok_or(OUT_OF_MEMORY)?;
                let made = gpu.pipeline(&ready.program, &setup).map_err(|_| INVALID_OPERATION)?;
                ready.pipelines.insert(setup.clone(), made);
                ready.pipeline_shares.push(share);
            }
            let pipeline = ready.pipelines.get(&setup).ok_or(INVALID_OPERATION)?;
            let tests_depth = s.depth_test && surface.depth;
            let sides = (s.stencil_test && surface.stencil).then(|| [stencil(&s.sides[0]), stencil(&s.sides[1])]);
            let key = (if tests_depth { compare(s.depth_func) } else { 7 }, tests_depth && s.depth_write, sides);
            if !self.depths.contains_key(&key) {
                if self.depths.len() >= 256 {
                    self.depths.clear();
                }
                self.depths.insert(key, gpu.depth_state(key.0, key.1, key.2).map_err(refused)?);
            }
            let is_filled = matches!(mode, TRIANGLES | TRIANGLE_STRIP | TRIANGLE_FAN);
            if is_filled && s.cull && s.cull_face == FRONT_AND_BACK {
                return Ok(());
            }
            let cull = match (s.cull, s.cull_face) {
                (false, _) => 0,
                (true, FRONT) => 1,
                (true, _) => 2,
            };
            let made = match &wanted {
                Wanted::Made(list) => {
                    if list.is_empty() {
                        return Ok(());
                    }
                    let bytes: Vec<u8> = list.iter().flat_map(|i| i.to_le_bytes()).collect();
                    Some((gpu.buffer_with(&bytes).map_err(refused)?, list.len() as u32))
                }
                _ => None,
            };
            let vertices = match (&wanted, &made) {
                (Wanted::Row { first, count }, _) => Vertices::Row { first: *first, count: *count },
                (Wanted::Own { offset, count, wide }, _) => {
                    let buffer = self.objects.buffers.get(&s.buffers[1]).and_then(|b| b.data.as_ref()).ok_or(INVALID_OPERATION)?;
                    Vertices::Listed { buffer, offset: *offset, count: *count, wide: *wide }
                }
                (Wanted::Made(_), Some((buffer, count))) => Vertices::Listed { buffer, offset: 0, count: *count, wide: true },
                (Wanted::Made(_), None) => return Ok(()),
            };
            let [x, y, w, h] = s.viewport;
            let far_out = |v: i32| f64::from(v.clamp(-16384, 16384));
            let size = surface.size;
            gpu.draw(&Draw {
                target: surface.target,
                pipeline,
                depth: self.depths.get(&key).ok_or(OUT_OF_MEMORY)?,
                sources: &sources,
                constants: [&ready.values[0], &ready.values[1]],
                blocks: [&[], &[]],
                textures: [&textures[0], &textures[1]],
                viewport: [far_out(x), far_out(y), f64::from(w), f64::from(h), f64::from(s.depth_range[0]), f64::from(s.depth_range[1])],
                scissor: if s.scissor_test { within(s.scissor, size) } else { [0, 0, size.0, size.1] },
                cull,
                // Line 0 is the lowest, but counts as the highest there, so left is right.
                front_is_left: s.front_face == CW,
                blend_color: s.blend_color,
                stencil: [reference(&s.sides[0]), reference(&s.sides[1])],
                bias: if s.offset_fill && is_filled { [s.offset[1], s.offset[0]] } else { [0.0; 2] },
                shape,
                vertices,
                instances: 1,
            })
            .map_err(refused)
        })();
        self.objects.programs = programs;
        outcome?;
        self.drawn |= self.s.frame == 0;
        Ok(())
    }

    /// Brings all that the program reads to the graphics processor.
    fn settle_textures(&mut self) -> Outcome<()> {
        let Some(ready) = self.objects.programs.get(&self.s.program).and_then(|p| p.ready.as_ref()) else { return Ok(()) };
        for (units, samplers) in ready.units.iter().zip(ready.linked.samplers()) {
            for (unit, sampler) in units.iter().zip(samplers) {
                let cube = &(sampler.form == Form::Cube);
                let place = usize::from(*cube);
                let id = self.s.units.get(*unit as usize).ok_or(INVALID_OPERATION)?[place];
                let mut key = BLACK;
                if let Some(texture) = self.objects.textures.get_mut(&id).filter(|t| t.is_complete()) {
                    texture.settle(&mut self.gpu).map_err(refused)?;
                    key = [texture.min, texture.mag, texture.wrap[0], texture.wrap[1]];
                } else if self.black[place].is_none() {
                    let kind = if *cube { Form::Cube } else { Form::Flat };
                    let black = self.gpu.texture(kind, 1, 1, 1).map_err(refused)?;
                    for face in 0..if *cube { 6 } else { 1 } {
                        let target = Target::color(&black, Spot { level: 0, face });
                        self.gpu.clear(&target, &only(Some([0.0, 0.0, 0.0, 1.0])), None, None).map_err(refused)?;
                    }
                    self.black[place] = Some(black);
                }
                if !self.samplers.contains_key(&key) {
                    let (shrunk, between) = match key[0] {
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
                    let made = self.gpu.sampler(&Reading::plain(shrunk, u8::from(key[1] == LINEAR), between, [wrap(key[2]), wrap(key[3]), 0]));
                    self.samplers.insert(key, made.map_err(refused)?);
                }
            }
        }
        Ok(())
    }

    /// Reads a part of what is drawn on as RGBA into lines of `stride` bytes. What lies outside is left as it is.
    /// Returns the format.
    pub(super) fn read_area(&mut self, area: [i32; 4], into: &mut [u8], stride: usize) -> Outcome<u32> {
        self.settle()?;
        let (size, format, at) = {
            let surface = self.surface()?;
            (surface.size, surface.format.ok_or(INVALID_OPERATION)?, surface.target.colors[0].map_or(Spot::default(), |c| c.1))
        };
        let [x, y, w, h] = within(area, size);
        if w == 0 || h == 0 {
            return Ok(format);
        }
        let store = match self.s.frame {
            0 => &self.screen.color,
            id => self.objects.surface(id).ok().and_then(|f| f.target.colors[0]).ok_or(INVALID_FRAMEBUFFER_OPERATION)?.0,
        };
        let pixels = self.gpu.read(store, at, [x, y, w, h]).map_err(refused)?;
        // Not negative, as the part begins within.
        let (left, top) = ((i64::from(x) - i64::from(area[0])) as usize, (i64::from(y) - i64::from(area[1])) as usize);
        for (line, from) in pixels.chunks_exact(w as usize * 4).enumerate() {
            let start = (top + line).saturating_mul(stride).saturating_add(left * 4);
            if let Some(to) = into.get_mut(start..start.saturating_add(from.len())) {
                to.copy_from_slice(from);
            }
        }
        Ok(format)
    }

    /// `readPixels` into a copy of the array of script.
    pub(super) fn read_pixels(&mut self, area: [i32; 4], format: u32, kind: u32, mut into: Vec<u8>) -> Outcome<Vec<u8>> {
        if area[2] < 0 || area[3] < 0 {
            return Err(INVALID_VALUE);
        }
        if !matches!(format, ALPHA | RGB | RGBA) || !matches!(kind, UNSIGNED_BYTE | UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1 | UNSIGNED_SHORT_5_6_5) {
            return Err(INVALID_ENUM);
        }
        if (format, kind) != (RGBA, UNSIGNED_BYTE) {
            return Err(INVALID_OPERATION);
        }
        let (w, h) = (area[2] as usize, area[3] as usize);
        let stride = (w * 4).next_multiple_of(self.s.pack.max(1) as usize);
        if h > 0 && w > 0 && stride.saturating_mul(h - 1).saturating_add(w * 4) > into.len() {
            return Err(INVALID_OPERATION);
        }
        self.read_area(area, &mut into, stride)?;
        Ok(into)
    }

    // ----- showing -----

    /// Whether [`show`](Self::show) has something new.
    pub fn is_drawn(&self) -> bool {
        self.drawn
    }

    /// The drawing buffer, if it was drawn on since the last call.
    pub fn show(&mut self) -> Option<Shown> {
        if self.is_lost() || !std::mem::take(&mut self.drawn) {
            return None;
        }
        let (width, height) = self.size();
        let row = width as usize * 4;
        let mut pixels = vec![0; row * height as usize];
        let frame = std::mem::take(&mut self.s.frame);
        // Not cleared here, even if it was seen.
        let seen = std::mem::take(&mut self.seen);
        let read = self.read_area([0, 0, width as i32, height as i32], &mut pixels, row);
        (self.s.frame, self.seen) = (frame, seen);
        // If the graphics processor is lost, the next call finds out.
        read.ok()?;
        let (mut low, mut high) = (0, height as usize);
        while low + 1 < high {
            high -= 1;
            let (above, below) = pixels.split_at_mut(high * row);
            if let (Some(a), Some(b)) = (above.get_mut(low * row..(low + 1) * row), below.get_mut(..row)) {
                a.swap_with_slice(b);
            }
            low += 1;
        }
        Some(Shown { width, height, pixels, premultiplied: self.is_premultiplied() })
    }

    /// The same into memory that another process sees, with the lowest line first. Returns the size. If it does not
    /// fit there it is still to be shown.
    pub fn show_in(&mut self, to: &Shared) -> Option<(u32, u32)> {
        if self.is_lost() || !self.drawn {
            return None;
        }
        self.gpu.show(&self.screen.color, to).ok()?;
        self.drawn = false;
        Some(self.size())
    }

    /// Memory for that, behind a file that the other process has sent.
    pub fn share(&self, file: &OwnedFd, len: usize) -> Option<Shared> {
        self.gpu.share(file, len).ok()
    }

    /// Whether the colors that are shown are multiplied by alpha already.
    pub fn is_premultiplied(&self) -> bool {
        self.has.premultiplied || !self.has.alpha
    }

    /// The page was painted with what [`show`](Self::show) returned: the next drawing begins empty, unless it is
    /// to be preserved.
    pub fn painted(&mut self) {
        // What is not shown yet was not seen either.
        if !self.drawn {
            self.seen = !self.has.preserve;
        }
    }
}

/// How textures that are not complete are read.
const BLACK: [u32; 4] = [NEAREST, NEAREST, CLAMP_TO_EDGE, CLAMP_TO_EDGE];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fans_and_loops_become_lists() {
        assert_eq!(spread(TRIANGLE_FAN, 4, |i| i as u32 + 5), [5, 6, 7, 5, 7, 8]);
        assert_eq!(spread(LINE_LOOP, 3, |i| i as u32), [0, 1, 2, 0]);
        assert!(spread(TRIANGLE_FAN, 2, |i| i as u32).is_empty());
    }

    #[test]
    fn areas_are_cut() {
        assert_eq!(within([-5, 2, 10, 100], (20, 10)), [0, 2, 5, 8]);
        assert_eq!(within([i32::MAX, 0, i32::MAX, 1], (20, 10)), [20, 0, 0, 1]);
    }

    #[test]
    fn bytes_become_floats() {
        let a = Attrib { enabled: true, buffer: 1, size: 3, kind: UNSIGNED_BYTE, normalized: false, stride: 0, offset: 1, value: [0.0; 4] };
        assert!(native(&a).is_none());
        let out = rewrite(&a, &[9, 1, 2, 3, 4, 5, 6], 2).unwrap();
        let floats: Vec<f32> = out.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        assert_eq!(floats, [1.0, 2.0, 3.0, 1.0, 4.0, 5.0, 6.0, 1.0]);
        assert!(rewrite(&a, &[0; 6], 2).is_none());
    }
}
