//! Which objects a context has, as the browser knows it, and what each call may name.

use std::collections::HashSet;

use lean_ipc::gl::{Extra, Reply, Step, MAX_ANSWER, MAX_DATA, MAX_SIDE, MAX_TEXT};
use lean_paint::webgl::Call;

use crate::{INVALID_OPERATION, INVALID_VALUE, OUT_OF_MEMORY};

const BUFFER: u32 = 0;
const TEXTURE: u32 = 1;
const RENDER: u32 = 2;
const FRAME: u32 = 3;
const SHADER: u32 = 4;
const PROGRAM: u32 = 5;
const ARRAY: u32 = 6;
const SAMPLER: u32 = 7;
const QUERY: u32 = 8;
const SYNC: u32 = 9;
const FEEDBACK: u32 = 10;
const KINDS: usize = 11;

/// Objects of a kind, and shaders or programs, that a context has at a time. `lean_paint` has the same limits.
const MOST: usize = 1 << 16;
const MOST_SHADERS: usize = 1024;
/// Shaders or programs of a context in all: those that were deleted may be in use, so they stay known.
const MOST_KNOWN: usize = 1 << 20;

/// Shaders and programs stay known when they are deleted, as they may be in use.
fn stays(kind: u32) -> bool {
    matches!(kind, SHADER | PROGRAM)
}

/// Whether a call returns something, or script waits for it.
pub(crate) fn asks(call: Call, numbers: &[f64]) -> bool {
    call != Call::fail && shape(call, numbers, &Extra::None, 0).is_some()
}

/// Only the shape travels with a pending question, never the arguments or their data.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Shape {
    Empty,
    Number,
    Error,
    Bool,
    Text,
    Info,
    Size([u32; 2]),
    List(usize),
    Uniform,
    Attribute,
    Shaders,
    Retained,
    Formats,
    Samples,
    Indices,
    Bytes(usize),
}

pub(crate) fn shape(call: Call, numbers: &[f64], extra: &Extra, length: usize) -> Option<Shape> {
    use lean_paint::webgl::names::*;
    use Call::*;
    use Shape::*;
    let arg = |i: usize| numbers.get(i).copied().unwrap_or_default() as u32;
    Some(match call {
        finish | fail => Empty,
        getError => Error,
        resize => Size([arg(0), arg(1)].map(|v| v.clamp(1, MAX_SIDE))),
        is | isEnabled | isContextLost => Bool,
        contextInfo => List(3),
        retained => Retained,
        getActiveAttrib | getActiveUniform | getTransformFeedbackVarying => Info,
        getShaderInfoLog | getProgramInfoLog | getShaderSource | getActiveUniformBlockName => Text,
        checkFramebufferStatus
        | getAttribLocation
        | getBufferParameter
        | getFramebufferAttachmentParameter
        | getRenderbufferParameter
        | getVertexAttribOffset
        | getSamplerParameter
        | getQuery
        | clientWaitSync
        | getSyncParameter
        | getIndexedParameter
        | getUniformBlockIndex
        | getFragDataLocation => Number,
        getParameter => match arg(0) {
            BLEND
            | CULL_FACE
            | DEPTH_TEST
            | DITHER
            | POLYGON_OFFSET_FILL
            | SAMPLE_ALPHA_TO_COVERAGE
            | SAMPLE_COVERAGE
            | SCISSOR_TEST
            | STENCIL_TEST
            | RASTERIZER_DISCARD
            | DEPTH_WRITEMASK
            | UNPACK_FLIP_Y
            | UNPACK_PREMULTIPLY_ALPHA
            | SAMPLE_COVERAGE_INVERT
            | TRANSFORM_FEEDBACK_ACTIVE
            | TRANSFORM_FEEDBACK_PAUSED => Bool,
            ALIASED_LINE_WIDTH_RANGE | ALIASED_POINT_SIZE_RANGE | DEPTH_RANGE | MAX_VIEWPORT_DIMS => List(2),
            BLEND_COLOR | COLOR_CLEAR_VALUE | COLOR_WRITEMASK | SCISSOR_BOX | VIEWPORT => List(4),
            COMPRESSED_TEXTURE_FORMATS => Formats,
            _ => Number,
        },
        getProgramParameter if matches!(arg(1), DELETE_STATUS | LINK_STATUS | VALIDATE_STATUS) => Bool,
        getShaderParameter if matches!(arg(1), DELETE_STATUS | COMPILE_STATUS) => Bool,
        getTexParameter if arg(1) == TEXTURE_IMMUTABLE_FORMAT => Bool,
        getQueryParameter if arg(1) == QUERY_RESULT_AVAILABLE => Bool,
        getProgramParameter | getShaderParameter | getTexParameter | getQueryParameter => Number,
        getVertexAttrib => match arg(1) {
            VERTEX_ATTRIB_ARRAY_ENABLED | VERTEX_ATTRIB_ARRAY_INTEGER | VERTEX_ATTRIB_ARRAY_NORMALIZED => Bool,
            CURRENT_VERTEX_ATTRIB => Attribute,
            _ => Number,
        },
        getActiveUniformBlockParameter => match arg(2) {
            UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES => Indices,
            UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER | UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER => Bool,
            _ => Number,
        },
        getUniform => Uniform,
        getUniformLocation => List(2),
        getAttachedShaders => Shaders,
        getInternalformatParameter => Samples,
        getUniformIndices => match extra {
            Extra::Text(names) => List(names.split('\n').count()),
            _ => Empty,
        },
        getActiveUniforms if matches!(extra, Extra::Bytes(_) | Extra::Sent) => List(length / 4),
        getActiveUniforms => Empty,
        readPixels if numbers.get(6) == Some(&2.0) => return None,
        readPixels | getBufferSubData => Bytes(wants(call, numbers, length)?),
        _ => return None,
    })
}

/// The bytes that the answer to a call has, if it can have any. `length` is that of the data that came with it.
pub(crate) fn wants(call: Call, numbers: &[f64], length: usize) -> Option<usize> {
    match call {
        Call::readPixels => Some(length),
        Call::getBufferSubData => Some((numbers.get(2).copied().unwrap_or(0.0) as usize).min(MAX_DATA)),
        _ => None,
    }
}

/// The size in an answer to `resize`.
pub(crate) fn size_of(numbers: &[f64]) -> Option<[u32; 2]> {
    let side = |v: &f64| (v.fract() == 0.0 && (1.0..=f64::from(MAX_SIDE)).contains(v)).then_some(*v as u32);
    match numbers {
        [w, h] => Some([side(w)?, side(h)?]),
        _ => None,
    }
}

/// The first number of a uniform is its GL type, followed by one element (objects::type_name).
fn uniform_length(kind: f64) -> Option<usize> {
    use lean_paint::webgl::names::*;
    let tag = kind as u32;
    if f64::from(tag) != kind {
        return None;
    }
    for first in [FLOAT_VEC2, INT_VEC2, BOOL_VEC2, UNSIGNED_INT_VEC2] {
        if (first..=first + 2).contains(&tag) {
            return Some(2 + (tag - first) as usize);
        }
    }
    if let Some(&len) = [4, 9, 16].get(tag.wrapping_sub(FLOAT_MAT2) as usize) {
        return Some(len);
    }
    if let Some(&len) = [6, 8, 6, 12, 8, 12].get(tag.wrapping_sub(FLOAT_MAT2X3) as usize) {
        return Some(len);
    }
    match tag {
        FLOAT
        | INT
        | UNSIGNED_INT
        | BOOL
        | SAMPLER_2D
        | SAMPLER_CUBE
        | SAMPLER_3D
        | SAMPLER_2D_ARRAY
        | SAMPLER_CUBE_SHADOW
        | SAMPLER_2D_ARRAY_SHADOW
        | SAMPLER_2D_SHADOW
        | INT_SAMPLER_2D
        | INT_SAMPLER_CUBE
        | INT_SAMPLER_3D
        | INT_SAMPLER_2D_ARRAY
        | UNSIGNED_INT_SAMPLER_2D
        | UNSIGNED_INT_SAMPLER_CUBE
        | UNSIGNED_INT_SAMPLER_3D
        | UNSIGNED_INT_SAMPLER_2D_ARRAY => Some(1),
        _ => None,
    }
}

pub(crate) fn fits(shape: Shape, reply: &Reply, got: usize) -> bool {
    use Shape::*;
    match (shape, reply) {
        (Bytes(n), Reply::Sent) => got == n,
        _ if got != 0 => false,
        // GL errors and lost contexts return nothing. getError always returns a number.
        (_, Reply::None) => !matches!(shape, Error),
        (Number | Error, Reply::Number(_)) | (Bool, Reply::Bool(_)) => true,
        (Text, Reply::Text(s)) | (Info, Reply::Info(s, _, _)) => s.len() <= MAX_TEXT,
        (_, Reply::Numbers(v)) if v.len() > MAX_ANSWER => false,
        (Size(size), Reply::Numbers(v)) => size_of(v) == Some(size),
        (List(n), Reply::Numbers(v)) => v.len() == n,
        (Attribute, Reply::Numbers(v)) => v.len() == 5 && matches!(v.first().copied(), Some(0.0 | 1.0 | 2.0)),
        (Uniform, Reply::Numbers(v)) => v.split_first().is_some_and(|(&tag, values)| uniform_length(tag) == Some(values.len())),
        (Retained, Reply::Numbers(v)) => v.len() <= MOST_SHADERS + 1,
        (Shaders, Reply::Numbers(v)) => v.len() <= 2,
        // formats::PACKED has four groups of four, ETC (10) and ASTC (28).
        (Formats, Reply::Numbers(v)) => [0usize, 10, 28, 38].into_iter().any(|base| (base..=base + 16).step_by(4).any(|n| n == v.len())),
        (Samples, Reply::Numbers(v)) => matches!(v.len(), 0 | 2),
        (Indices, Reply::Numbers(_)) => true, // program-dependent, bounded by MAX_ANSWER above
        _ => false,
    }
}

/// The place of an object among the numbers of a call, and its kind.
fn named(call: Call) -> &'static [(usize, u32)] {
    use Call::*;
    match call {
        bindBuffer => &[(1, BUFFER)],
        bindTexture => &[(1, TEXTURE)],
        bindRenderbuffer => &[(1, RENDER)],
        bindFramebuffer => &[(1, FRAME)],
        framebufferRenderbuffer => &[(3, RENDER)],
        framebufferTexture2D => &[(3, TEXTURE)],
        framebufferTextureLayer => &[(2, TEXTURE)],
        bindBufferRange => &[(2, BUFFER)],
        bindVertexArray => &[(0, ARRAY)],
        bindSampler => &[(1, SAMPLER)],
        samplerParameter | getSamplerParameter => &[(0, SAMPLER)],
        beginQuery => &[(1, QUERY)],
        getQueryParameter => &[(0, QUERY)],
        clientWaitSync | getSyncParameter => &[(0, SYNC)],
        bindTransformFeedback => &[(1, FEEDBACK)],
        attachShader | detachShader => &[(0, PROGRAM), (1, SHADER)],
        compileShader | shaderSource | getShaderParameter | getShaderInfoLog | getShaderSource => &[(0, SHADER)],
        bindAttribLocation | getActiveAttrib | getActiveUniform | getAttribLocation | getProgramParameter | getProgramInfoLog | getUniform | getUniformLocation
        | getAttachedShaders | linkProgram | validateProgram | useProgram | transformFeedbackVaryings | getTransformFeedbackVarying | getUniformBlockIndex
        | getUniformIndices | getActiveUniforms | getActiveUniformBlockParameter | getActiveUniformBlockName | uniformBlockBinding | getFragDataLocation => {
            &[(0, PROGRAM)]
        }
        _ => &[],
    }
}

/// The objects of a context, by kind.
#[derive(Default)]
pub(crate) struct Record {
    known: [HashSet<u32>; KINDS],
    /// Only shaders and programs need a separate set of live names.
    live: [HashSet<u32>; 2],
}

impl Record {
    /// Looks at a call, and notes what it makes and deletes. An error is that of GL, for script.
    pub fn check(&mut self, call: Call, step: &Step) -> Result<(), u32> {
        // As `lean_paint` reads it.
        let number = |i: usize| step.numbers.get(i).copied().unwrap_or(0.0) as u32;
        match call {
            Call::create => {
                let (kind, id) = (number(0), number(1));
                let Some(known) = self.known.get_mut(kind as usize) else { return Err(INVALID_VALUE) };
                if id == 0 || known.contains(&id) {
                    return Err(INVALID_VALUE);
                }
                if stays(kind) {
                    let live = &mut self.live[(kind - SHADER) as usize];
                    if live.len() >= MOST_SHADERS || known.len() >= MOST_KNOWN {
                        return Err(OUT_OF_MEMORY);
                    }
                    live.insert(id);
                } else if known.len() >= MOST {
                    return Err(OUT_OF_MEMORY);
                }
                known.insert(id);
            }
            Call::remove => {
                let (kind, id) = (number(0), number(1));
                let Some(known) = self.known.get_mut(kind as usize) else { return Err(INVALID_VALUE) };
                let there = if stays(kind) { self.live[(kind - SHADER) as usize].remove(&id) } else { known.remove(&id) };
                if !there {
                    return Err(INVALID_OPERATION);
                }
            }
            Call::getBufferSubData if number(2) as usize > MAX_DATA => return Err(OUT_OF_MEMORY),
            Call::readPixels if asks(call, &step.numbers) && matches!(step.extra, Extra::None | Extra::Text(_)) => return Err(INVALID_VALUE),
            _ => {
                for &(at, kind) in named(call) {
                    let id = number(at);
                    if id != 0 && !self.known.get(kind as usize).is_some_and(|k| k.contains(&id)) {
                        return Err(if stays(kind) { INVALID_VALUE } else { INVALID_OPERATION });
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod random;
