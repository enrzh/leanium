//! What a context draws, and how it is shown.

use std::collections::HashMap;
use std::os::fd::OwnedFd;

use lean_sys::metal::{
    Blend, Buffer, Color, Draw, Fetch, Format, Gpu, Number, Pipeline, Plan, Setup, Shape, Shared, Source, Spot, Stencil, Target, Texture, Vertices,
    COLORS,
};
use lean_sys::shader::{Base, Form, Reads, Sampler};

use super::context::{check, refused, Attrib, Context, Outcome, Side, PROGRAM, UNITS};
use super::frames::{surface, within};
use super::names::*;
use super::objects::{blend, only, Bound, BufferObject, Layout, Look, Ready};
use super::texts::Texts;
use super::textures::place_of;
use super::Shown;

/// Indices that are made for one draw.
const MOST_INDICES: usize = 1 << 24;
/// Bytes of attributes that are written anew for one draw, as Metal cannot read them as they are.
const MOST_REWRITTEN: usize = 64 << 20;
/// How many of those a buffer keeps.
const KEPT: usize = 16;
/// Pipelines, samplers and depth states that are kept.
const MANY: usize = 256;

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

/// The same for indices in which the number `end` ends what is drawn and begins anew. What is in between counts for itself.
fn spread_parts(mode: u32, list: &[u32], end: u32) -> Vec<u32> {
    let mut out = Vec::with_capacity(list.len());
    let is_strip = matches!(mode, LINE_STRIP | LINE_LOOP | TRIANGLE_STRIP);
    for part in list.split(|i| *i == end) {
        let whole = match mode {
            LINES => part.len() / 2 * 2,
            TRIANGLES => part.len() / 3 * 3,
            _ => part.len(),
        };
        let made = spread(mode, whole, |i| part[i]);
        if is_strip && !out.is_empty() && !made.is_empty() {
            // Metal knows this one in strips.
            out.push(u32::MAX);
        }
        out.extend(made);
    }
    out
}

/// Bytes of one element of an attribute.
fn width_of(a: &Attrib) -> usize {
    let one = match a.kind {
        INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV => return 4,
        FLOAT | INT | UNSIGNED_INT => 4,
        SHORT | UNSIGNED_SHORT | HALF_FLOAT => 2,
        _ => 1,
    };
    one * a.size as usize
}

fn stride_of(a: &Attrib) -> usize {
    if a.stride == 0 { width_of(a) } else { a.stride as usize }
}

/// How Metal can read an attribute as it is.
fn native(a: &Attrib) -> Option<Format> {
    let number = match (a.kind, a.normalized, a.whole) {
        (FLOAT, ..) => Number::Float,
        (HALF_FLOAT, ..) => Number::Half,
        (BYTE, true, _) => Number::I8,
        (UNSIGNED_BYTE, true, _) => Number::U8,
        (SHORT, true, _) => Number::I16,
        (UNSIGNED_SHORT, true, _) => Number::U16,
        (INT_2_10_10_10_REV, true, _) => Number::I10,
        (UNSIGNED_INT_2_10_10_10_REV, true, _) => Number::U10,
        (BYTE, _, true) => Number::WholeI8,
        (UNSIGNED_BYTE, _, true) => Number::WholeU8,
        (SHORT, _, true) => Number::WholeI16,
        (UNSIGNED_SHORT, _, true) => Number::WholeU16,
        (INT, _, true) => Number::WholeI32,
        (UNSIGNED_INT, _, true) => Number::WholeU32,
        _ => return None,
    };
    let stride = stride_of(a);
    let fits = a.offset % 4 == 0 && stride % 4 == 0 && stride >= width_of(a);
    fits.then_some(Format { number, count: a.size as u8 })
}

/// The first `count` elements of an attribute, each number with 32 bits: a float, or a whole number if it stays one.
fn rewrite(a: &Attrib, bytes: &[u8], count: usize) -> Option<Vec<u8>> {
    let (size, stride) = (width_of(a), stride_of(a));
    let mut out = Vec::with_capacity(count.checked_mul(a.size as usize)?.checked_mul(4)?);
    let is_packed = matches!(a.kind, INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV);
    let one = if is_packed { 4 } else { size / a.size.max(1) as usize };
    let mut put = |v: f64, most: f64| {
        let v = if a.normalized { (v / most).max(-1.0) } else { v };
        // Whole numbers of 32 bits fit into this kind of float.
        let bits = if a.whole { (v as i64) as u32 } else { (v as f32).to_bits() };
        out.extend(bits.to_le_bytes());
    };
    for i in 0..count {
        let from = a.offset.checked_add(i.checked_mul(stride)?)?;
        for b in bytes.get(from..from.checked_add(size)?)?.chunks_exact(one) {
            match (a.kind, b) {
                (INT_2_10_10_10_REV, [b, c, d, e]) => {
                    let v = i32::from_le_bytes([*b, *c, *d, *e]);
                    [22, 12, 2].iter().for_each(|s| put(f64::from(v << s >> 22), 511.0));
                    put(f64::from(v >> 30), 1.0);
                }
                (UNSIGNED_INT_2_10_10_10_REV, [b, c, d, e]) => {
                    let v = u32::from_le_bytes([*b, *c, *d, *e]);
                    [0, 10, 20].iter().for_each(|s| put(f64::from(v >> s & 1023), 1023.0));
                    put(f64::from(v >> 30), 3.0);
                }
                (BYTE, [b]) => put(f64::from(*b as i8), 127.0),
                (UNSIGNED_BYTE, [b]) => put(f64::from(*b), 255.0),
                (SHORT, [b, c]) => put(f64::from(i16::from_le_bytes([*b, *c])), 32767.0),
                (UNSIGNED_SHORT, [b, c]) => put(f64::from(u16::from_le_bytes([*b, *c])), 65535.0),
                (HALF_FLOAT, [b, c]) => put(super::pixels::from_half(u16::from_le_bytes([*b, *c])).into(), 1.0),
                (INT, [b, c, d, e]) => put(f64::from(i32::from_le_bytes([*b, *c, *d, *e])), 2_147_483_647.0),
                (UNSIGNED_INT, [b, c, d, e]) => put(f64::from(u32::from_le_bytes([*b, *c, *d, *e])), 4_294_967_295.0),
                (_, [b, c, d, e]) => put(f32::from_le_bytes([*b, *c, *d, *e]).into(), 1.0),
                _ => put(0.0, 1.0),
            }
        }
    }
    Some(out)
}

/// How the colors of a target are written.
fn colors(target: &Target, blend: Option<Blend>, mask: impl Fn(usize) -> [bool; 4]) -> [Option<Color>; COLORS] {
    let mut all = [None; COLORS];
    for (i, (to, color)) in all.iter_mut().zip(&target.colors).enumerate() {
        *to = color.map(|(t, _)| Color { pixels: t.plan().pixels, blend, mask: mask(i) });
    }
    all
}

/// What a draw takes its vertices from, before it is known which attributes it needs.
enum Wanted {
    Row { first: u32, count: u32 },
    /// From the buffer of indices of script, at this byte.
    Own { offset: usize, count: u32, wide: bool },
    Made(Vec<u32>),
}

/// Which elements of the attributes a draw needs.
#[derive(Clone, Copy)]
struct Reach {
    last: u32,
    instances: u32,
}

impl Reach {
    /// How many there have to be of an attribute.
    fn count(self, a: &Attrib) -> usize {
        (if a.every > 0 { (self.instances - 1) / a.every } else { self.last }) as usize + 1
    }
}

/// How Metal reads the attributes of a program. What it cannot read as it is, is written anew and stays with its buffer.
fn attributes(gpu: &mut Gpu, buffers: &mut HashMap<u32, BufferObject>, attribs: &[Attrib], ready: &Ready, reach: Reach) -> Outcome<Vec<Fetch>> {
    let mut inputs = Vec::new();
    for input in &ready.linked.attributes {
        for location in input.location..input.location + u32::from(input.ty.cols) {
            let a = attribs.get(location as usize).ok_or(INVALID_OPERATION)?;
            let is_signed = matches!(a.kind, BYTE | SHORT | INT);
            let own = match (a.enabled, a.whole) {
                (false, _) => a.value_base,
                (true, false) => Base::Float,
                (true, true) => if is_signed { Base::Int } else { Base::Uint },
            };
            check(own == input.ty.base, INVALID_OPERATION)?;
            let whole = match own {
                Base::Int => Number::WholeI32,
                Base::Uint => Number::WholeU32,
                _ => Number::Float,
            };
            let mut fetch = Fetch { location, format: Format { number: whole, count: 4 }, stride: 0, every: 0 };
            if a.enabled {
                let buffer = buffers.get_mut(&a.buffer).ok_or(INVALID_OPERATION)?;
                let data = buffer.data.as_ref().ok_or(INVALID_OPERATION)?;
                let (size, stride, count) = (width_of(a), stride_of(a), reach.count(a));
                let end = (count - 1).checked_mul(stride).and_then(|v| v.checked_add(a.offset)?.checked_add(size));
                check(end.is_some_and(|end| end <= data.len()), INVALID_OPERATION)?;
                fetch.every = a.every;
                if let Some(format) = native(a) {
                    (fetch.format, fetch.stride) = (format, stride as u32);
                } else {
                    let layout = layout_of(a);
                    let one = a.size as usize * 4;
                    if !buffer.rewritten.iter().any(|(l, n, _)| *l == layout && *n >= count) {
                        check(count.saturating_mul(one) <= MOST_REWRITTEN, OUT_OF_MEMORY)?;
                        gpu.settle(data).map_err(refused)?;
                        // All that there are, so that the next draw finds its own too.
                        let all = data.len().saturating_sub(a.offset).saturating_sub(size) / stride.max(1) + 1;
                        let all = if all.saturating_mul(one) <= MOST_REWRITTEN / 4 { all.max(count) } else { count };
                        let made = rewrite(a, data.bytes(), all).ok_or(INVALID_OPERATION)?;
                        let made = gpu.buffer_with(&made).map_err(refused)?;
                        buffer.rewritten.retain(|(l, ..)| *l != layout);
                        if buffer.rewritten.len() >= KEPT {
                            buffer.rewritten.remove(0);
                        }
                        buffer.rewritten.push((layout, all, made));
                    }
                    (fetch.format.count, fetch.stride) = (a.size as u8, one as u32);
                }
            }
            inputs.push(fetch);
        }
    }
    Ok(inputs)
}

fn layout_of(a: &Attrib) -> Layout {
    (a.offset, stride_of(a), a.size, a.kind, a.normalized, a.whole)
}

/// Where these are, after [`attributes`].
fn sources<'a>(buffers: &'a HashMap<u32, BufferObject>, attribs: &[Attrib], inputs: &[Fetch]) -> Outcome<Vec<Source<'a>>> {
    let find = |fetch: &Fetch| {
        let a = attribs.get(fetch.location as usize)?;
        if !a.enabled {
            return Some(Source::Value(a.value));
        }
        let buffer = buffers.get(&a.buffer)?;
        if native(a).is_some() {
            return Some(Source::Buffer(buffer.data.as_ref()?, a.offset));
        }
        let layout = layout_of(a);
        buffer.rewritten.iter().find(|(l, ..)| *l == layout).map(|(.., own)| Source::Buffer(own, 0))
    };
    inputs.iter().map(|f| find(f).ok_or(INVALID_OPERATION)).collect()
}

/// The buffers for the blocks of each stage.
fn blocks<'a>(buffers: &'a HashMap<u32, BufferObject>, bound: &[Bound], ready: &Ready) -> Outcome<[Vec<(&'a Buffer, usize)>; 2]> {
    let mut out = [Vec::new(), Vec::new()];
    for (stage, list) in out.iter_mut().enumerate() {
        let mut found: Vec<(u32, (&Buffer, usize))> = Vec::new();
        for (group, binding) in ready.linked.groups().iter().zip(&ready.bindings) {
            let Some(at) = group.at[stage] else { continue };
            let part = bound.get(*binding as usize).filter(|b| b.buffer != 0).ok_or(INVALID_OPERATION)?;
            let data = buffers.get(&part.buffer).and_then(|b| b.data.as_ref()).ok_or(INVALID_OPERATION)?;
            let len = data.len().saturating_sub(part.offset).min(part.size.unwrap_or(usize::MAX));
            check(len >= group.size as usize, INVALID_OPERATION)?;
            found.push((at, (data, part.offset)));
        }
        found.sort_by_key(|f| f.0);
        list.extend(found.into_iter().map(|f| f.1));
    }
    Ok(out)
}

/// The pipeline of a program for a setup, which is made if there is none.
fn pipeline<'a>(gpu: &mut Gpu, texts: &Texts, ready: &'a mut Ready, setup: &Setup) -> Outcome<&'a Pipeline> {
    if !ready.pipelines.contains_key(setup) {
        if ready.pipelines.len() >= MANY {
            ready.pipelines.clear();
            ready.pipeline_shares.clear();
        }
        let share = texts.count(PROGRAM).or_else(|| {
            // Those that this program has can be made again.
            ready.pipelines.clear();
            ready.pipeline_shares.clear();
            texts.count(PROGRAM)
        });
        let share = share.ok_or(OUT_OF_MEMORY)?;
        let made = gpu.pipeline(&ready.program, setup).map_err(|_| INVALID_OPERATION)?;
        ready.pipelines.insert(setup.clone(), made);
        ready.pipeline_shares.push(share);
    }
    ready.pipelines.get(setup).ok_or(INVALID_OPERATION)
}

impl Context {
    pub(super) fn draw_arrays(&mut self, mode: u32, first: i32, count: i32, instances: i32) -> Outcome<()> {
        shape(mode).ok_or(INVALID_ENUM)?;
        check(first >= 0 && count >= 0 && instances >= 0, INVALID_VALUE)?;
        let (first, count) = (first as u32, count as u32);
        if count == 0 || instances == 0 {
            // It is checked all the same, but there is nothing to see.
            return self.check_program();
        }
        // The last index must be one that GL has.
        check(first.checked_add(count).is_some_and(|end| end <= i32::MAX as u32), INVALID_OPERATION)?;
        let wanted = match mode {
            LINE_LOOP | TRIANGLE_FAN => {
                check(spread_len(mode, count as usize) <= MOST_INDICES, OUT_OF_MEMORY)?;
                Wanted::Made(spread(mode, count as usize, |i| first + i as u32))
            }
            _ => Wanted::Row { first, count },
        };
        self.draw(mode, wanted, Reach { last: first + count - 1, instances: instances as u32 })
    }

    pub(super) fn draw_elements(&mut self, mode: u32, count: i32, kind: u32, offset: f64, instances: i32) -> Outcome<()> {
        shape(mode).ok_or(INVALID_ENUM)?;
        let size = match kind {
            UNSIGNED_BYTE => 1,
            UNSIGNED_SHORT => 2,
            // Script only gets here with the extension, or with WebGL 2.
            UNSIGNED_INT => 4,
            _ => return Err(INVALID_ENUM),
        };
        check(count >= 0 && instances >= 0 && offset >= 0.0, INVALID_VALUE)?;
        let (count, offset) = (count as usize, offset as usize);
        check(offset % size == 0, INVALID_OPERATION)?;
        self.check_program()?;
        let state = &self.s.feedback_state;
        check(state.active.is_none() || state.paused, INVALID_OPERATION)?;
        let buffer = self.objects.buffers.get(&self.s.buffers[1]).ok_or(INVALID_OPERATION)?;
        if count == 0 || instances == 0 {
            return Ok(());
        }
        let data = buffer.data.as_ref().ok_or(INVALID_OPERATION)?;
        self.gpu.settle(data).map_err(refused)?;
        let bytes = offset.checked_add(count.saturating_mul(size)).and_then(|end| data.bytes().get(offset..end)).ok_or(INVALID_OPERATION)?;
        let highest = |cuts: bool| match size {
            1 => bytes.iter().filter(|b| !cuts || **b != 0xff).max().map_or(Some(0), |b| Some(u32::from(*b))),
            _ => data.highest(offset, count, size == 4, cuts),
        };
        let end = u32::MAX >> (32 - size * 8);
        let mut last = highest(false).ok_or(INVALID_OPERATION)?;
        // In WebGL 2 the highest number ends what is drawn. Metal does so in strips only, and there always.
        let ends = last == end;
        let cuts = ends && self.has.is_two;
        if cuts {
            last = highest(true).ok_or(INVALID_OPERATION)?;
        }
        let is_strip = matches!(mode, LINE_STRIP | TRIANGLE_STRIP);
        let wanted = if size == 1 || matches!(mode, LINE_LOOP | TRIANGLE_FAN) || ends && is_strip != cuts {
            check(spread_len(mode, count) <= MOST_INDICES, OUT_OF_MEMORY)?;
            let at = |i: usize| {
                let b = |n: usize| u32::from(bytes.get(i * size + n).copied().unwrap_or(0));
                match size {
                    1 => b(0),
                    2 => b(0) | b(1) << 8,
                    _ => b(0) | b(1) << 8 | b(2) << 16 | b(3) << 24,
                }
            };
            Wanted::Made(if cuts {
                spread_parts(mode, &(0..count).map(at).collect::<Vec<_>>(), end)
            } else {
                spread(mode, count, at)
            })
        } else {
            Wanted::Own { offset, count: count as u32, wide: size == 4 }
        };
        self.draw(mode, wanted, Reach { last, instances: instances as u32 })
    }

    fn check_program(&self) -> Outcome<()> {
        let program = self.objects.programs.get(&self.s.program).ok_or(INVALID_OPERATION)?;
        program.ready.as_ref().map(drop).ok_or(INVALID_OPERATION)
    }

    fn draw(&mut self, mode: u32, wanted: Wanted, reach: Reach) -> Outcome<()> {
        self.check_program()?;
        if self.s.stencil_test {
            // WebGL does not allow what not every system can do.
            let [front, back] = &self.s.sides;
            let same = front.reference == back.reference && front.mask & 0xff == back.mask & 0xff && front.write & 0xff == back.write & 0xff;
            check(same, INVALID_OPERATION)?;
        }
        self.settle()?;
        self.settle_textures()?;
        // Apart from each other, as the program is changed while the rest is read.
        let mut programs = std::mem::take(&mut self.objects.programs);
        let outcome = match programs.get_mut(&self.s.program).and_then(|p| p.ready.as_mut()) {
            Some(ready) => self.draw_with(ready, mode, &wanted, reach),
            None => Err(INVALID_OPERATION),
        };
        self.objects.programs = programs;
        outcome?;
        if !self.s.discard {
            self.drew();
        }
        Ok(())
    }

    fn draw_with(&mut self, ready: &mut Ready, mode: u32, wanted: &Wanted, reach: Reach) -> Outcome<()> {
        let rights = self.rights();
        let shape = shape(mode).ok_or(INVALID_ENUM)?;
        // What is written into is nowhere else.
        let state = self.s.feedback_state;
        let captures = state.active.filter(|_| !state.paused);
        let mut goals: Vec<(Bound, Option<Buffer>)> = Vec::new();
        if let Some((own, program)) = captures {
            check(own == mode && program == self.s.program, INVALID_OPERATION)?;
            for bound in state.buffers.iter().take(ready.linked.strides().len()) {
                goals.push((*bound, self.objects.buffers.get_mut(&bound.buffer).and_then(|b| b.data.take())));
            }
        }
        let outcome = attributes(&mut self.gpu, &mut self.objects.buffers, &self.s.attribs, ready, reach)
            .and_then(|inputs| self.draw_ready(ready, mode, shape, wanted, reach, inputs, &mut goals, rights));
        for (bound, data) in goals {
            if let Some(buffer) = self.objects.buffers.get_mut(&bound.buffer).filter(|_| data.is_some()) {
                buffer.data = data;
                buffer.rewritten.clear();
            }
        }
        let written = outcome?;
        let state = &mut self.s.feedback_state;
        state.written = state.written.saturating_add(written);
        if let Some(query) = self.objects.queries.get_mut(&self.s.queries[1]) {
            let each = match mode {
                POINTS => 1,
                LINES => 2,
                _ => 3,
            };
            query.count = query.count.saturating_add((written / each) as u32);
        }
        Ok(())
    }

    /// Draws, and returns how many vertices were written into `goals`.
    #[allow(clippy::too_many_arguments)]
    fn draw_ready(
        &mut self,
        ready: &mut Ready,
        mode: u32,
        shape: Shape,
        wanted: &Wanted,
        reach: Reach,
        inputs: Vec<Fetch>,
        goals: &mut [(Bound, Option<Buffer>)],
        rights: super::formats::Rights,
    ) -> Outcome<usize> {
        let s = &self.s;
        let gpu = &mut self.gpu;
        let surface = surface(&self.objects, &self.screen, s.frame, rights)?;
        let sources = sources(&self.objects.buffers, &s.attribs, &inputs)?;
        let blocks = blocks(&self.objects.buffers, &s.blocks, ready)?;

        // ----- textures -----
        let mut textures: [Vec<(&Texture, &lean_sys::metal::Sampler)>; 2] = [Vec::new(), Vec::new()];
        let mut kinds = [None; UNITS];
        for (stage, list) in textures.iter_mut().enumerate() {
            for (unit, sampler) in ready.units[stage].iter().zip(&ready.linked.samplers()[stage]) {
                let unit = *unit as usize;
                let kind = kinds.get_mut(unit).ok_or(INVALID_OPERATION)?;
                check(kind.replace(*sampler).is_none_or(|k| k == *sampler), INVALID_OPERATION)?;
                let id = s.units[unit][place_of(sampler.form)];
                let own = self.objects.textures.get(&id);
                let look = self.objects.samplers.get(&s.samplers[unit]).or(own.map(|t| &t.look)).unwrap_or(&Look::BLACK);
                // It would read what it draws.
                let is_drawn = own.is_some_and(|t| t.levels_read(look).is_some_and(|l| surface.draws_on(id, l)));
                check(!is_drawn, INVALID_OPERATION)?;
                let seen = own.filter(|t| t.is_complete(look, rights)).and_then(|t| t.seen()).filter(|t| is_read(t, *sampler));
                let (texture, look) = match seen {
                    Some(store) => (store, look),
                    None => (self.black.get(sampler).ok_or(OUT_OF_MEMORY)?, &Look::BLACK),
                };
                let key = look.reading(sampler.reads == Reads::Shadow);
                list.push((texture, self.samplers.get(&key).ok_or(OUT_OF_MEMORY)?));
            }
        }

        // ----- the vertices -----
        let made = match wanted {
            Wanted::Made(list) => {
                if list.is_empty() {
                    return Ok(0);
                }
                let bytes: Vec<u8> = list.iter().flat_map(|i| i.to_le_bytes()).collect();
                Some((gpu.buffer_with(&bytes).map_err(refused)?, list.len() as u32))
            }
            _ => None,
        };
        let vertices = match (wanted, &made) {
            (Wanted::Row { first, count }, _) => Vertices::Row { first: *first, count: *count },
            (Wanted::Own { offset, count, wide }, _) => {
                let buffer = self.objects.buffers.get(&s.buffers[1]).and_then(|b| b.data.as_ref()).ok_or(INVALID_OPERATION)?;
                Vertices::Listed { buffer, offset: *offset, count: *count, wide: *wide }
            }
            (Wanted::Made(_), Some((buffer, count))) => Vertices::Listed { buffer, offset: 0, count: *count, wide: true },
            (Wanted::Made(_), None) => return Ok(0),
        };

        // ----- the rest -----
        let tests_depth = s.depth_test && surface.depth;
        let sides = (s.stencil_test && surface.stencil).then(|| [stencil(&s.sides[0]), stencil(&s.sides[1])]);
        let key = (if tests_depth { compare(s.depth_func) } else { 7 }, tests_depth && s.depth_write, sides);
        for key in [key, NO_DEPTH] {
            if !self.depths.contains_key(&key) {
                if self.depths.len() >= MANY {
                    self.depths.clear();
                }
                self.depths.insert(key, gpu.depth_state(key.0, key.1, key.2).map_err(refused)?);
            }
        }
        let is_filled = matches!(mode, TRIANGLES | TRIANGLE_STRIP | TRIANGLE_FAN);
        let [x, y, w, h] = s.viewport;
        let far_out = |v: i32| f64::from(v.clamp(-16384, 16384));
        let size = surface.size;
        let constants = ready.values.clone();
        let mut setup = Setup { inputs, colors: [None; COLORS], depth: None, samples: 1, captures: true };
        let draw = |gpu: &mut Gpu, pipeline: &Pipeline, target: Target, to: Option<(u32, &mut Buffer, usize, usize)>| {
            let what = Draw {
                target,
                pipeline,
                depth: self.depths.get(if to.is_some() { &NO_DEPTH } else { &key }).ok_or(OUT_OF_MEMORY)?,
                sources: &sources,
                constants: [&constants[0], &constants[1]],
                blocks: [&blocks[0], &blocks[1]],
                textures: [&textures[0], &textures[1]],
                viewport: [far_out(x), far_out(y), f64::from(w), f64::from(h), f64::from(s.depth_range[0]), f64::from(s.depth_range[1])],
                scissor: if s.scissor_test { within(s.scissor, size) } else { [0, 0, size.0, size.1] },
                cull: match (s.cull, s.cull_face) {
                    (false, _) => 0,
                    (true, FRONT) => 1,
                    (true, _) => 2,
                },
                // Line 0 is the lowest, but counts as the highest there, so left is right.
                front_is_left: s.front_face == CW,
                blend_color: s.blend_color,
                stencil: [reference(&s.sides[0]), reference(&s.sides[1])],
                bias: if s.offset_fill && is_filled { [s.offset[1], s.offset[0]] } else { [0.0; 2] },
                shape,
                vertices,
                instances: reach.instances,
            };
            match to {
                Some((which, to, at, len)) => gpu.capture(&what, which, to, at, len),
                None => gpu.draw(&what),
            }
            .map_err(refused)
        };

        // ----- into buffers -----
        let mut written = 0;
        if let (false, Vertices::Row { count, .. }) = (goals.is_empty(), vertices) {
            let each = match mode {
                POINTS => 1,
                LINES => 2,
                _ => 3,
            };
            let whole = count / each * each;
            written = (whole as usize).saturating_mul(reach.instances as usize);
            let mut parts = Vec::new();
            for ((bound, data), stride) in goals.iter().zip(ready.linked.strides()) {
                let one = *stride as usize * 4;
                let room = data.as_ref().map_or(0, Buffer::len).saturating_sub(bound.offset).min(bound.size.unwrap_or(usize::MAX));
                let before = self.s.feedback_state.written.saturating_mul(one);
                let len = written.saturating_mul(one);
                // What does not fit is an error, and nothing is drawn.
                check(before.saturating_add(len) <= room, INVALID_OPERATION)?;
                parts.push((bound.offset + before, len));
            }
            check(whole == count || written == 0 || reach.instances == 1, INVALID_OPERATION)?;
            let pipeline = pipeline(gpu, &self.texts, ready, &setup)?;
            for (i, ((_, data), (at, len))) in goals.iter_mut().zip(parts).enumerate().filter(|_| written > 0) {
                let to = data.as_mut().ok_or(INVALID_OPERATION)?;
                draw(gpu, pipeline, Target::default(), Some((i as u32, to, at, len)))?;
            }
        }

        // ----- on pictures -----
        let is_nowhere = surface.target.depth.is_none() && surface.target.colors.iter().all(Option::is_none);
        if s.discard || is_nowhere || is_filled && s.cull && s.cull_face == FRONT_AND_BACK {
            return Ok(written);
        }
        let mask = |i: usize| [s.mask[0], s.mask[1], s.mask[2], s.mask[3] && surface.formats[i].is_some_and(|f| f.has_alpha())];
        setup.colors = colors(&surface.target, s.blend.then(|| blend(s.equations, s.functions)), mask);
        setup.depth = surface.target.depth.map(|d| d.0.plan().pixels);
        (setup.samples, setup.captures) = (surface.samples, false);
        let pipeline = pipeline(gpu, &self.texts, ready, &setup)?;
        draw(gpu, pipeline, surface.target, None)?;
        Ok(written)
    }

    /// Brings all that the program reads to the graphics processor.
    fn settle_textures(&mut self) -> Outcome<()> {
        let rights = self.rights();
        let Some(ready) = self.objects.programs.get(&self.s.program).and_then(|p| p.ready.as_ref()) else { return Ok(()) };
        if self.samplers.len() >= MANY {
            self.samplers.clear();
        }
        for (units, samplers) in ready.units.iter().zip(ready.linked.samplers()) {
            for (unit, sampler) in units.iter().zip(samplers) {
                let unit = *unit as usize;
                let id = self.s.units.get(unit).ok_or(INVALID_OPERATION)?[place_of(sampler.form)];
                let mut look = Look::BLACK;
                if let Some(texture) = self.objects.textures.get_mut(&id) {
                    let own = self.objects.samplers.get(&self.s.samplers[unit]).copied().unwrap_or(texture.look);
                    if texture.is_complete(&own, rights) {
                        texture.settle(&mut self.gpu).map_err(refused)?;
                        texture.settle_view(&self.gpu).map_err(refused)?;
                        if texture.seen().is_some_and(|t| is_read(t, *sampler)) {
                            look = own;
                        }
                    }
                }
                let compares = sampler.reads == Reads::Shadow;
                if look == Look::BLACK && !self.black.contains_key(sampler) {
                    self.black.insert(*sampler, black(&mut self.gpu, *sampler).map_err(refused)?);
                }
                let key = look.reading(compares);
                if !self.samplers.contains_key(&key) {
                    self.samplers.insert(key, self.gpu.sampler(&key).map_err(refused)?);
                }
            }
        }
        Ok(())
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
        // If the graphics processor is lost, the next call finds out.
        self.screen.settle(&mut self.gpu).ok()?;
        let (width, height) = self.size();
        let row = width as usize * 4;
        let mut pixels = self.gpu.read(&self.screen.color, Spot::default(), [0, 0, width, height]).ok()?;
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
        self.screen.settle(&mut self.gpu).ok()?;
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

/// While vertices are written there is no depth.
const NO_DEPTH: super::context::DepthKey = (7, false, None);

/// Whether a sampler of a program can read a texture.
fn is_read(t: &Texture, sampler: Sampler) -> bool {
    let plan = t.plan();
    let same = match sampler.reads {
        Reads::Shadow => plan.pixels.has_depth(),
        Reads::Float => plan.pixels.base() == Base::Float,
        Reads::Int => plan.pixels.base() == Base::Int,
        Reads::Uint => plan.pixels.base() == Base::Uint,
    };
    same && plan.form == sampler.form
}

/// What a texture that is not complete looks like.
fn black(gpu: &mut Gpu, sampler: Sampler) -> Result<Texture, lean_sys::metal::Refused> {
    use lean_sys::metal::Pixels;
    let pixels = match sampler.reads {
        Reads::Float => Pixels::Rgba8,
        Reads::Int => Pixels::Rgba8I,
        Reads::Uint => Pixels::Rgba8U,
        Reads::Shadow => Pixels::Depth32F,
    };
    let made = gpu.make(&Plan { form: sampler.form, ..Plan::flat(pixels, 1, 1) })?;
    for face in 0..if sampler.form == Form::Cube { 6 } else { 1 } {
        let at = Spot { level: 0, face };
        if sampler.reads == Reads::Shadow {
            gpu.clear(&Target { depth: Some((&made, at)), ..Target::default() }, &only(None), Some(0.0), None)?;
        } else {
            gpu.clear(&Target::color(&made, at), &only(Some([0.0, 0.0, 0.0, 1.0])), None, None)?;
        }
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fans_and_loops_become_lists() {
        assert_eq!(spread(TRIANGLE_FAN, 4, |i| i as u32 + 5), [5, 6, 7, 5, 7, 8]);
        assert_eq!(spread(LINE_LOOP, 3, |i| i as u32), [0, 1, 2, 0]);
        assert!(spread(TRIANGLE_FAN, 2, |i| i as u32).is_empty());
        let end = 255;
        assert_eq!(spread_parts(TRIANGLES, &[0, 1, 2, 3, end, 4, 5, 6], end), [0, 1, 2, 4, 5, 6]);
        assert_eq!(spread_parts(LINE_LOOP, &[end, 0, 1, end, end, 2, 3, end], end), [0, 1, 0, u32::MAX, 2, 3, 2]);
        assert_eq!(spread_parts(TRIANGLE_STRIP, &[0, 1, 2, end, 3, 4, 5], end), [0, 1, 2, u32::MAX, 3, 4, 5]);
        assert!(spread_parts(LINES, &[end; 4], end).is_empty());
    }

    #[test]
    fn areas_are_cut() {
        assert_eq!(within([-5, 2, 10, 100], (20, 10)), [0, 2, 5, 8]);
        assert_eq!(within([i32::MAX, 0, i32::MAX, 1], (20, 10)), [20, 0, 0, 1]);
    }

    #[test]
    fn numbers_become_floats() {
        let a = Attrib { enabled: true, buffer: 1, size: 3, kind: UNSIGNED_BYTE, offset: 1, ..Attrib::NEW };
        assert!(native(&a).is_none());
        let floats = |out: Vec<u8>| out.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect::<Vec<_>>();
        assert_eq!(floats(rewrite(&a, &[9, 1, 2, 3, 4, 5, 6], 2).unwrap()), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert!(rewrite(&a, &[0; 6], 2).is_none());
        let packed = Attrib { kind: INT_2_10_10_10_REV, size: 4, stride: 6, normalized: true, ..Attrib::NEW };
        assert_eq!(floats(rewrite(&packed, &(0x1ffu32 | 0x201 << 10 | 1 << 30).to_le_bytes(), 1).unwrap()), [1.0, -1.0, 0.0, 1.0]);
        let whole = Attrib { kind: SHORT, size: 1, whole: true, ..Attrib::NEW };
        assert_eq!(rewrite(&whole, &[0xfe, 0xff], 1).unwrap(), (-2i32).to_le_bytes());
    }
}
