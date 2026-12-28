//! The calls about buffers and about what came with WebGL 2: vertex arrays, samplers, queries, fences, transform feedback and
//! blocks of uniforms.

use lean_sys::shader::{Base, CAPTURES, LIMITS};

use super::context::{check, refused, Args, Attrib, Context, Outcome, UNITS};
use super::names::*;
use super::objects::*;
use super::{Answer, Call, Data, Extension};

/// Places of buffers for blocks.
pub const BLOCKS: usize = 24;
/// Where a part of a buffer for a block has to begin.
pub const STEP: u32 = 256;
/// Bytes that `getBufferSubData` and copies may have at once.
const MOST_BYTES: usize = 256 << 20;

const DONE: Outcome = Ok(Answer::None);

fn number(v: impl Into<f64>) -> Outcome {
    Ok(Answer::Number(v.into()))
}

fn yes(v: bool) -> Outcome {
    Ok(Answer::Bool(v))
}

fn names_of(data: Data) -> Outcome<Vec<String>> {
    let Data::Text(text) = data else { return Err(INVALID_VALUE) };
    Ok(text.split('\n').map(String::from).collect())
}

impl Context {
    // ----- buffers -----

    /// The place of a target among the buffers that are bound.
    pub(super) fn buffer_target(&self, target: u32) -> Outcome<usize> {
        let at = match target {
            ARRAY_BUFFER => 0,
            ELEMENT_ARRAY_BUFFER => 1,
            COPY_READ_BUFFER => 2,
            COPY_WRITE_BUFFER => 3,
            PIXEL_PACK_BUFFER => PACK_PLACE,
            PIXEL_UNPACK_BUFFER => UNPACK_PLACE,
            TRANSFORM_FEEDBACK_BUFFER => 6,
            UNIFORM_BUFFER => 7,
            _ => return Err(INVALID_ENUM),
        };
        check(at < 2 || self.has.is_two, INVALID_ENUM)?;
        Ok(at)
    }

    /// Indices stay apart from all the rest, as they are looked at before they are used.
    fn claim_buffer(&mut self, target: u32, id: u32) -> Outcome<()> {
        if id == 0 {
            return Ok(());
        }
        let buffer = self.objects.buffers.get_mut(&id).ok_or(INVALID_OPERATION)?;
        let is_copy = matches!(target, COPY_READ_BUFFER | COPY_WRITE_BUFFER);
        let is_list = target == ELEMENT_ARRAY_BUFFER;
        let was_list = buffer.target == ELEMENT_ARRAY_BUFFER;
        check(buffer.target == 0 || is_copy || is_list == was_list || buffer.target == COPY_READ_BUFFER, INVALID_OPERATION)?;
        if buffer.target == 0 || !is_copy && buffer.target == COPY_READ_BUFFER {
            buffer.target = if is_copy { COPY_READ_BUFFER } else { target };
        }
        Ok(())
    }

    pub(super) fn bind_buffer(&mut self, target: u32, id: u32) -> Outcome<()> {
        let place = self.buffer_target(target)?;
        self.claim_buffer(target, id)?;
        self.s.buffers[place] = id;
        Ok(())
    }

    /// target, usage, size, or the data
    pub(super) fn buffer_data(&mut self, a: &Args, data: &Data) -> Outcome<()> {
        let place = self.buffer_target(a.u(0))?;
        let old = matches!(a.u(1), STREAM_DRAW | STATIC_DRAW | DYNAMIC_DRAW);
        let new = matches!(a.u(1), STREAM_READ | STREAM_COPY | STATIC_READ | STATIC_COPY | DYNAMIC_READ | DYNAMIC_COPY);
        check(old || new && self.has.is_two, INVALID_ENUM)?;
        let len = a.size(2)?;
        let gpu = &mut self.gpu;
        let buffer = self.objects.buffers.get_mut(&self.s.buffers[place]).ok_or(INVALID_OPERATION)?;
        // The memory of the old one can be used again.
        (buffer.data, buffer.usage) = (None, a.u(1));
        buffer.rewritten.clear();
        let made = match data {
            Data::Bytes(bytes) => gpu.buffer_with(bytes),
            _ => gpu.buffer(len),
        };
        buffer.data = Some(made.map_err(refused)?);
        Ok(())
    }

    /// target, offset, and the data
    pub(super) fn buffer_part(&mut self, a: &Args, data: &Data) -> Outcome<()> {
        let id = self.s.buffers[self.buffer_target(a.u(0))?];
        self.write_buffer(id, a.size(1)?, data)
    }

    fn write_buffer(&mut self, id: u32, offset: usize, data: &Data) -> Outcome<()> {
        let buffer = self.objects.buffers.get_mut(&id).ok_or(INVALID_OPERATION)?;
        let Data::Bytes(bytes) = data else { return Err(INVALID_VALUE) };
        check(offset.checked_add(bytes.len()).is_some_and(|end| end <= buffer.size()), INVALID_VALUE)?;
        buffer.rewritten.clear();
        if let Some(own) = &mut buffer.data {
            self.gpu.write(own, offset, bytes).map_err(refused)?;
        }
        Ok(())
    }

    /// Bytes of a buffer, after all that writes to it.
    fn read_buffer_part(&mut self, id: u32, offset: usize, len: usize) -> Outcome<Vec<u8>> {
        let buffer = self.objects.buffers.get(&id).ok_or(INVALID_OPERATION)?;
        check(offset.checked_add(len).is_some_and(|end| end <= buffer.size()), INVALID_VALUE)?;
        check(len <= MOST_BYTES, OUT_OF_MEMORY)?;
        let Some(own) = &buffer.data else { return Ok(Vec::new()) };
        self.gpu.settle(own).map_err(refused)?;
        own.bytes().get(offset..offset + len).map(<[u8]>::to_vec).ok_or(INVALID_VALUE)
    }

    /// Two targets, two offsets, a size.
    fn copy_buffer(&mut self, a: &Args) -> Outcome<()> {
        let [from, to] = [self.buffer_target(a.u(0))?, self.buffer_target(a.u(1))?].map(|p| self.s.buffers[p]);
        let (at, there, len) = (a.size(2)?, a.size(3)?, a.size(4)?);
        let is_list = |id: u32| self.objects.buffers.get(&id).is_some_and(|b| b.target == ELEMENT_ARRAY_BUFFER);
        check(is_list(from) == is_list(to) || [from, to].iter().any(|id| self.objects.buffers.get(id).is_some_and(|b| b.target == COPY_READ_BUFFER)), INVALID_OPERATION)?;
        check(from != to || at.saturating_add(len) <= there || there.saturating_add(len) <= at, INVALID_VALUE)?;
        let bytes = self.read_buffer_part(from, at, len)?;
        self.write_buffer(to, there, &Data::Bytes(bytes))
    }

    /// target, place, buffer, offset, size; without a size for all of it
    fn bind_part(&mut self, a: &Args) -> Outcome<()> {
        let (target, at, id) = (a.u(0), a.u(1) as usize, a.u(2));
        let is_whole = a.0.len() < 5;
        let (most, step) = match target {
            UNIFORM_BUFFER => (BLOCKS, STEP as usize),
            TRANSFORM_FEEDBACK_BUFFER => (CAPTURES, 4),
            _ => return Err(INVALID_ENUM),
        };
        check(at < most, INVALID_VALUE)?;
        let mut bound = Bound { buffer: id, offset: 0, size: None };
        if !is_whole && id != 0 {
            (bound.offset, bound.size) = (a.size(3)?, Some(a.size(4)?));
            check(bound.size != Some(0) && bound.offset % step == 0, INVALID_VALUE)?;
            check(target != TRANSFORM_FEEDBACK_BUFFER || bound.size.is_some_and(|s| s % 4 == 0), INVALID_VALUE)?;
        }
        if target == TRANSFORM_FEEDBACK_BUFFER {
            check(self.s.feedback_state.active.is_none(), INVALID_OPERATION)?;
        }
        self.bind_buffer(target, id)?;
        if target == UNIFORM_BUFFER {
            self.s.blocks[at] = bound;
        } else {
            self.s.feedback_state.buffers[at] = bound;
        }
        Ok(())
    }

    /// `getIndexedParameter`
    fn part_value(&self, name: u32, at: usize) -> Outcome {
        let list: &[Bound] = match name {
            UNIFORM_BUFFER_BINDING | UNIFORM_BUFFER_START | UNIFORM_BUFFER_SIZE => &self.s.blocks,
            TRANSFORM_FEEDBACK_BUFFER_BINDING | TRANSFORM_FEEDBACK_BUFFER_START | TRANSFORM_FEEDBACK_BUFFER_SIZE => &self.s.feedback_state.buffers,
            _ => return Err(INVALID_ENUM),
        };
        let bound = list.get(at).ok_or(INVALID_VALUE)?;
        match name {
            UNIFORM_BUFFER_BINDING | TRANSFORM_FEEDBACK_BUFFER_BINDING => number(bound.buffer),
            UNIFORM_BUFFER_START | TRANSFORM_FEEDBACK_BUFFER_START => number(bound.offset as f64),
            _ => number(bound.size.unwrap_or(0) as f64),
        }
    }

    // ----- attributes -----

    /// place, size, type, normalized, stride, offset, whether they stay whole numbers
    pub(super) fn attribute(&mut self, a: &Args) -> Outcome<()> {
        let two = self.has.is_two;
        let is_whole = a.b(6);
        let buffer = self.s.buffers[0];
        let attrib = self.s.attribs.get_mut(a.u(0) as usize).ok_or(INVALID_VALUE)?;
        let (size, kind, stride, offset) = (a.i(1), a.u(2), a.i(4), a.f(5));
        check((1..=4).contains(&size) && (0..=255).contains(&stride) && offset >= 0.0, INVALID_VALUE)?;
        let one = match kind {
            BYTE | UNSIGNED_BYTE => 1,
            SHORT | UNSIGNED_SHORT => 2,
            FLOAT if !is_whole => 4,
            HALF_FLOAT if two && !is_whole => 2,
            INT | UNSIGNED_INT if two => 4,
            INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV if two && !is_whole => {
                check(size == 4, INVALID_OPERATION)?;
                4
            }
            _ => return Err(INVALID_ENUM),
        };
        let offset = offset as usize;
        check(stride % one == 0 && offset % one as usize == 0, INVALID_OPERATION)?;
        check(buffer != 0 || offset == 0, INVALID_OPERATION)?;
        let normalized = a.b(3) && !is_whole;
        *attrib = Attrib { buffer, size: size as u32, kind, normalized, stride: stride as u32, offset, whole: is_whole, ..*attrib };
        Ok(())
    }

    pub(super) fn attribute_value(&self, at: usize, name: u32) -> Outcome {
        let two = self.has.is_two;
        let attrib = self.s.attribs.get(at).ok_or(INVALID_VALUE)?;
        match name {
            VERTEX_ATTRIB_ARRAY_BUFFER_BINDING => number(attrib.buffer),
            VERTEX_ATTRIB_ARRAY_ENABLED => yes(attrib.enabled),
            VERTEX_ATTRIB_ARRAY_SIZE => number(attrib.size),
            VERTEX_ATTRIB_ARRAY_STRIDE => number(attrib.stride),
            VERTEX_ATTRIB_ARRAY_TYPE => number(attrib.kind),
            VERTEX_ATTRIB_ARRAY_NORMALIZED => yes(attrib.normalized),
            VERTEX_ATTRIB_ARRAY_INTEGER if two => yes(attrib.whole),
            VERTEX_ATTRIB_ARRAY_DIVISOR if two || self.rights().has(Extension::ANGLE_instanced_arrays) => number(attrib.every),
            // The kind first: 0 for floats, 1 and 2 for whole numbers.
            CURRENT_VERTEX_ATTRIB => {
                let (kind, value): (u8, [f64; 4]) = match attrib.value_base {
                    Base::Int => (1, attrib.value.map(|v| f64::from(v as i32))),
                    Base::Uint => (2, attrib.value.map(f64::from)),
                    _ => (0, attrib.value.map(|v| f64::from(f32::from_bits(v)))),
                };
                Ok(Answer::Numbers([&[f64::from(kind)], value.as_slice()].concat()))
            }
            _ => Err(INVALID_ENUM),
        }
    }

    /// Puts what the vertex array has that is in use into its place, and takes another one.
    fn bind_array(&mut self, id: u32) -> Outcome<()> {
        check(id == 0 || self.objects.arrays.contains_key(&id), INVALID_OPERATION)?;
        if self.s.array == id {
            return Ok(());
        }
        let now = Array { attribs: self.s.attribs, elements: self.s.buffers[1], bound: true };
        // The one that is there from the beginning is among the others, with the number 0.
        self.objects.arrays.insert(self.s.array, Box::new(now));
        let next = self.objects.arrays.get_mut(&id).ok_or(INVALID_OPERATION)?;
        next.bound = true;
        // Constant attributes belong to the context even when an array is enabled.
        for (next, current) in next.attribs.iter_mut().zip(&self.s.attribs) {
            (next.value, next.value_base) = (current.value, current.value_base);
        }
        (self.s.attribs, self.s.buffers[1], self.s.array) = (next.attribs, next.elements, id);
        Ok(())
    }

    // ----- queries and fences -----

    fn begin_query(&mut self, target: u32, id: u32) -> Outcome<()> {
        let is_count = target == TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN;
        check(is_count || matches!(target, ANY_SAMPLES_PASSED | ANY_SAMPLES_PASSED_CONSERVATIVE), INVALID_ENUM)?;
        check(self.s.queries[usize::from(is_count)] == 0, INVALID_OPERATION)?;
        let query = self.objects.queries.get_mut(&id).ok_or(INVALID_OPERATION)?;
        check(query.target == 0 || query.target == target, INVALID_OPERATION)?;
        let mut fresh = QueryObject { target, query: None, count: 0, active: true };
        if !is_count {
            let made = self.gpu.query().map_err(refused)?;
            self.gpu.begin(&made).map_err(refused)?;
            fresh.query = Some(made);
        }
        *query = fresh;
        self.s.queries[usize::from(is_count)] = id;
        Ok(())
    }

    fn end_query(&mut self, target: u32) -> Outcome<()> {
        let is_count = target == TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN;
        check(is_count || matches!(target, ANY_SAMPLES_PASSED | ANY_SAMPLES_PASSED_CONSERVATIVE), INVALID_ENUM)?;
        let id = self.s.queries[usize::from(is_count)];
        let query = self.objects.queries.get_mut(&id).filter(|q| q.target == target).ok_or(INVALID_OPERATION)?;
        self.s.queries[usize::from(is_count)] = 0;
        query.active = false;
        if let Some(own) = &mut query.query {
            self.gpu.stop(own);
        }
        Ok(())
    }

    fn query_value(&mut self, id: u32, name: u32) -> Outcome {
        let query = self.objects.queries.get(&id).filter(|q| q.target != 0 && !q.active).ok_or(INVALID_OPERATION)?;
        let Some(own) = &query.query else {
            return match name {
                QUERY_RESULT => number(query.count),
                QUERY_RESULT_AVAILABLE => yes(true),
                _ => Err(INVALID_ENUM),
            };
        };
        match name {
            QUERY_RESULT => {
                if self.gpu.answer(own).is_none() {
                    self.gpu.finish().map_err(refused)?;
                }
                number(u8::from(self.gpu.answer(own).unwrap_or(true)))
            }
            QUERY_RESULT_AVAILABLE => {
                let is_done = self.gpu.answer(own).is_some();
                if !is_done {
                    // Or else it would never be.
                    self.gpu.flush().map_err(refused)?;
                }
                yes(is_done)
            }
            _ => Err(INVALID_ENUM),
        }
    }

    /// Whether the work before a fence is done. If not, it goes on its way.
    fn fence(&mut self, id: u32) -> Outcome<bool> {
        let mark = *self.objects.syncs.get(&id).ok_or(INVALID_VALUE)?;
        if !self.gpu.is_done(mark) {
            self.gpu.flush().map_err(refused)?;
        }
        Ok(self.gpu.is_done(mark))
    }

    // ----- transform feedback -----

    fn bind_feedback(&mut self, id: u32) -> Outcome<()> {
        check(id == 0 || self.objects.feedbacks.contains_key(&id), INVALID_OPERATION)?;
        let now = self.s.feedback_state;
        check(now.active.is_none() || now.paused, INVALID_OPERATION)?;
        if self.s.feedback == id {
            return Ok(());
        }
        self.objects.feedbacks.insert(self.s.feedback, Feedback { bound: true, ..now });
        let next = self.objects.feedbacks.get_mut(&id).ok_or(INVALID_OPERATION)?;
        next.bound = true;
        (self.s.feedback_state, self.s.feedback) = (*next, id);
        Ok(())
    }

    fn begin_feedback(&mut self, mode: u32) -> Outcome<()> {
        check(matches!(mode, POINTS | LINES | TRIANGLES), INVALID_ENUM)?;
        let program = self.s.program;
        let ready = self.objects.programs.get(&program).and_then(|p| p.ready.as_ref()).ok_or(INVALID_OPERATION)?;
        let state = &mut self.s.feedback_state;
        let count = ready.linked.strides().len();
        check(state.active.is_none() && count > 0, INVALID_OPERATION)?;
        check(state.buffers.iter().take(count).all(|b| b.buffer != 0), INVALID_OPERATION)?;
        (state.active, state.paused, state.written) = (Some((mode, program)), false, 0);
        Ok(())
    }

    // ----- blocks -----

    fn block_value(&mut self, id: u32, at: usize, name: u32) -> Outcome {
        let ready = self.ready(id)?;
        let group = ready.linked.groups().get(at).ok_or(INVALID_VALUE)?;
        let own = |a: &&Active| a.block == at as i32;
        match name {
            UNIFORM_BLOCK_BINDING => number(ready.bindings.get(at).copied().unwrap_or(0)),
            UNIFORM_BLOCK_DATA_SIZE => number(group.size),
            UNIFORM_BLOCK_ACTIVE_UNIFORMS => number(ready.actives.iter().filter(own).count() as f64),
            UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES => {
                let all = ready.actives.iter().enumerate().filter(|(_, a)| own(a));
                Ok(Answer::Numbers(all.map(|(i, _)| i as f64).collect()))
            }
            UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER => yes(group.at[0].is_some()),
            UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER => yes(group.at[1].is_some()),
            _ => Err(INVALID_ENUM),
        }
    }

    /// `getActiveUniforms`: program, name, and the numbers of the uniforms as data.
    fn uniform_values(&mut self, id: u32, name: u32, data: Data) -> Outcome {
        let Data::Bytes(list) = data else { return Err(INVALID_VALUE) };
        let ready = self.ready(id)?;
        let value = |a: &Active| {
            Some(match name {
                UNIFORM_TYPE => f64::from(a.kind),
                UNIFORM_SIZE => f64::from(a.size),
                UNIFORM_BLOCK_INDEX => f64::from(a.block),
                UNIFORM_OFFSET => f64::from(a.offset),
                UNIFORM_ARRAY_STRIDE => f64::from(a.array),
                UNIFORM_MATRIX_STRIDE => f64::from(a.matrix),
                UNIFORM_IS_ROW_MAJOR => f64::from(u8::from(a.by_rows)),
                _ => return None,
            })
        };
        let mut out = Vec::new();
        for i in list.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) {
            check(out.len() < 4096, INVALID_VALUE)?;
            out.push(value(ready.actives.get(i as usize).ok_or(INVALID_VALUE)?).ok_or(INVALID_ENUM)?);
        }
        Ok(Answer::Numbers(out))
    }

    // ----- all -----

    /// The calls of this file.
    pub(super) fn run_more(&mut self, call: Call, a: &Args, data: Data) -> Outcome {
        match call {
            Call::copyBufferSubData => self.copy_buffer(a)?,
            Call::getBufferSubData => {
                // target, offset, how many bytes
                let id = self.s.buffers[self.buffer_target(a.u(0))?];
                return self.read_buffer_part(id, a.size(1)?, a.size(2)?).map(Answer::Bytes);
            }
            Call::bindBufferRange => self.bind_part(a)?,
            Call::getIndexedParameter => return self.part_value(a.u(0), a.u(1) as usize),
            Call::vertexAttribDivisor => self.s.attribs.get_mut(a.u(0) as usize).ok_or(INVALID_VALUE)?.every = a.u(1),
            Call::bindVertexArray => self.bind_array(a.u(0))?,

            Call::bindSampler => {
                let (unit, id) = (a.u(0) as usize, a.u(1));
                check(unit < UNITS, INVALID_VALUE)?;
                check(id == 0 || self.objects.samplers.contains_key(&id), INVALID_OPERATION)?;
                self.s.samplers[unit] = id;
            }
            Call::samplerParameter => {
                let rights = self.rights();
                let look = self.objects.samplers.get_mut(&a.u(0)).ok_or(INVALID_OPERATION)?;
                look.set(a.u(1), a.f(2), rights).ok_or(INVALID_ENUM)??;
            }
            Call::getSamplerParameter => {
                let look = self.objects.samplers.get(&a.u(0)).ok_or(INVALID_OPERATION)?;
                return look.get(a.u(1), self.rights()).ok_or(INVALID_ENUM).and_then(number);
            }

            Call::beginQuery => self.begin_query(a.u(0), a.u(1))?,
            Call::endQuery => self.end_query(a.u(0))?,
            Call::getQuery => {
                let is_count = a.u(0) == TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN;
                check(is_count || matches!(a.u(0), ANY_SAMPLES_PASSED | ANY_SAMPLES_PASSED_CONSERVATIVE), INVALID_ENUM)?;
                let id = self.s.queries[usize::from(is_count)];
                let is_same = self.objects.queries.get(&id).is_some_and(|q| q.target == a.u(0));
                return number(if is_same { id } else { 0 });
            }
            Call::getQueryParameter => return self.query_value(a.u(0), a.u(1)),
            Call::clientWaitSync => {
                check(a.u(1) & !1 == 0, INVALID_OPERATION)?;
                // MAX_CLIENT_WAIT_TIMEOUT_WEBGL is zero. Keep the full
                // timeout here so a large value cannot turn into a poll.
                check(a.f(2) == 0.0, INVALID_OPERATION)?;
                return number(if self.fence(a.u(0))? { ALREADY_SIGNALED } else { TIMEOUT_EXPIRED });
            }
            Call::getSyncParameter => {
                return number(match a.u(1) {
                    OBJECT_TYPE => SYNC_FENCE,
                    SYNC_CONDITION => SYNC_GPU_COMMANDS_COMPLETE,
                    SYNC_FLAGS => 0,
                    SYNC_STATUS => if self.fence(a.u(0))? { SIGNALED } else { UNSIGNALED },
                    _ => return Err(INVALID_ENUM),
                });
            }

            Call::bindTransformFeedback => {
                check(a.u(0) == TRANSFORM_FEEDBACK, INVALID_ENUM)?;
                self.bind_feedback(a.u(1))?;
            }
            Call::beginTransformFeedback => self.begin_feedback(a.u(0))?,
            Call::endTransformFeedback => {
                let state = &mut self.s.feedback_state;
                check(state.active.take().is_some(), INVALID_OPERATION)?;
                state.paused = false;
            }
            Call::pauseTransformFeedback => {
                // Whether it stops or goes on.
                let program = self.s.program;
                let state = &mut self.s.feedback_state;
                check(state.active.is_some_and(|s| a.b(0) || s.1 == program) && state.paused != a.b(0), INVALID_OPERATION)?;
                state.paused = a.b(0);
            }
            Call::transformFeedbackVaryings => {
                check(matches!(a.u(1), INTERLEAVED_ATTRIBS | SEPARATE_ATTRIBS), INVALID_ENUM)?;
                let names = if a.b(2) { names_of(data)? } else { Vec::new() };
                let apart = a.u(1) == SEPARATE_ATTRIBS;
                check(names.len() <= if apart { CAPTURES } else { 64 } && names.iter().all(|n| n.len() <= 1024), INVALID_VALUE)?;
                self.program(a.u(0))?.writes = (names, apart);
            }
            Call::getTransformFeedbackVarying => {
                let capture = self.ready(a.u(0))?.linked.captures().get(a.u(1) as usize).ok_or(INVALID_VALUE)?;
                return Ok(Answer::Info(capture.name.clone(), capture.ty.array.max(1), type_name(capture.ty)));
            }

            Call::getUniformBlockIndex => {
                let Data::Text(name) = data else { return Err(INVALID_VALUE) };
                let at = self.ready(a.u(0))?.linked.groups().iter().position(|g| g.name == name);
                return number(at.map_or(INVALID_INDEX, |at| at as u32));
            }
            Call::getUniformIndices => {
                let names = names_of(data)?;
                check(names.len() <= 4096, INVALID_VALUE)?;
                let actives = &self.ready(a.u(0))?.actives;
                let find = |name: &String| actives.iter().position(|a| a.name == *name || a.name.strip_suffix("[0]") == Some(name));
                return Ok(Answer::Numbers(names.iter().map(|n| find(n).map_or(INVALID_INDEX.into(), |at| at as f64)).collect()));
            }
            Call::getActiveUniforms => return self.uniform_values(a.u(0), a.u(1), data),
            Call::getActiveUniformBlockParameter => return self.block_value(a.u(0), a.u(1) as usize, a.u(2)),
            Call::getActiveUniformBlockName => {
                let ready = self.ready(a.u(0))?;
                return ready.linked.groups().get(a.u(1) as usize).map(|g| Answer::Text(g.name.clone())).ok_or(INVALID_VALUE);
            }
            Call::uniformBlockBinding => {
                check((a.u(2) as usize) < BLOCKS, INVALID_VALUE)?;
                *self.ready(a.u(0))?.bindings.get_mut(a.u(1) as usize).ok_or(INVALID_VALUE)? = a.u(2);
            }

            Call::framebufferTextureLayer => self.attach_layer(a)?,
            Call::drawBuffers => self.draw_buffers(a)?,
            Call::readBuffer => self.read_buffer(a.u(0))?,
            Call::blitFramebuffer => self.blit(a)?,
            Call::clearBuffer => self.clear_buffer(a)?,
            Call::getInternalformatParameter => return self.format_value(a),
            _ => return Err(INVALID_OPERATION),
        }
        DONE
    }

    /// `getParameter` for the names that only WebGL 2 has.
    pub(super) fn parameter_two(&mut self, name: u32) -> Outcome {
        let s = &self.s;
        let state = &s.feedback_state;
        let side = f64::from(lean_sys::metal::MAX_SOLID);
        let vectors = LIMITS.uniforms * 4;
        let blocks = LIMITS.blocks;
        let frame = |id: u32| self.objects.frames.get(&id);
        Ok(Answer::Number(match name {
            MAX_3D_TEXTURE_SIZE => side,
            MAX_ARRAY_TEXTURE_LAYERS => lean_sys::metal::MAX_LAYERS.into(),
            MAX_SAMPLES => 4.0,
            MAX_UNIFORM_BUFFER_BINDINGS => BLOCKS as f64,
            MAX_UNIFORM_BLOCK_SIZE => LIMITS.block_size.into(),
            UNIFORM_BUFFER_OFFSET_ALIGNMENT => STEP.into(),
            MAX_VERTEX_UNIFORM_BLOCKS | MAX_FRAGMENT_UNIFORM_BLOCKS => blocks.into(),
            MAX_COMBINED_UNIFORM_BLOCKS => (blocks * 2).into(),
            MAX_VERTEX_UNIFORM_COMPONENTS | MAX_FRAGMENT_UNIFORM_COMPONENTS => vectors.into(),
            MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS | MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS => {
                f64::from(vectors) + f64::from(blocks) * f64::from(LIMITS.block_size / 4)
            }
            MAX_VARYING_COMPONENTS | MAX_FRAGMENT_INPUT_COMPONENTS => (LIMITS.varyings * 4).into(),
            MAX_VERTEX_OUTPUT_COMPONENTS => (LIMITS.varyings * 4 + 4).into(),
            MAX_ELEMENT_INDEX => 0xffff_fffeu32.into(),
            MAX_ELEMENTS_INDICES | MAX_ELEMENTS_VERTICES => (1u32 << 20).into(),
            MAX_TEXTURE_LOD_BIAS => 16.0,
            MIN_PROGRAM_TEXEL_OFFSET => -8.0,
            MAX_PROGRAM_TEXEL_OFFSET => 7.0,
            MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS => 64.0,
            MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS | MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS => 4.0,
            MAX_SERVER_WAIT_TIMEOUT | MAX_CLIENT_WAIT_TIMEOUT_WEBGL => 0.0,
            COPY_READ_BUFFER => s.buffers[2].into(),
            COPY_WRITE_BUFFER => s.buffers[3].into(),
            PIXEL_PACK_BUFFER_BINDING => s.buffers[PACK_PLACE].into(),
            PIXEL_UNPACK_BUFFER_BINDING => s.buffers[UNPACK_PLACE].into(),
            TRANSFORM_FEEDBACK_BUFFER_BINDING => s.buffers[6].into(),
            UNIFORM_BUFFER_BINDING => s.buffers[7].into(),
            TRANSFORM_FEEDBACK_BINDING => s.feedback.into(),
            TRANSFORM_FEEDBACK_ACTIVE => return yes(state.active.is_some()),
            TRANSFORM_FEEDBACK_PAUSED => return yes(state.paused),
            READ_FRAMEBUFFER_BINDING => s.read_frame.into(),
            SAMPLER_BINDING => s.samplers[s.unit].into(),
            TEXTURE_BINDING_2D_ARRAY => s.units[s.unit][2].into(),
            TEXTURE_BINDING_3D => s.units[s.unit][3].into(),
            UNPACK_ROW_LENGTH => s.unpack.row.into(),
            UNPACK_IMAGE_HEIGHT => s.unpack.rows.into(),
            UNPACK_SKIP_PIXELS => s.unpack.skip[0].into(),
            UNPACK_SKIP_ROWS => s.unpack.skip[1].into(),
            UNPACK_SKIP_IMAGES => s.unpack.skip[2].into(),
            PACK_ROW_LENGTH => s.pack.row.into(),
            PACK_SKIP_PIXELS => s.pack.skip[0].into(),
            PACK_SKIP_ROWS => s.pack.skip[1].into(),
            READ_BUFFER => match frame(s.read_frame) {
                None => f64::from(if self.screen.reads { BACK } else { NONE }),
                Some(f) => f.reads.map_or(0.0, |i| f64::from(COLOR_ATTACHMENT0 + u32::from(i))),
            },
            _ => return Err(INVALID_ENUM),
        }))
    }
}
