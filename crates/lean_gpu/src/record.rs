//! Which objects a context has, as the browser knows it, and what each call may name.

use std::collections::HashSet;

use lean_ipc::gl::{Extra, Reply, Step, MAX_DATA, MAX_SIDE};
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
    use Call::*;
    if call == readPixels {
        // Into a buffer of the context: script goes on.
        return numbers.get(6) != Some(&2.0);
    }
    matches!(
        call,
        getError | resize | is | checkFramebufferStatus | finish | getActiveAttrib | getActiveUniform | getAttribLocation | getBufferParameter | getParameter
            | getFramebufferAttachmentParameter | getProgramParameter | getProgramInfoLog | getRenderbufferParameter | getShaderParameter | getShaderInfoLog
            | getShaderSource | getTexParameter | getUniform | getUniformLocation | getVertexAttrib | getVertexAttribOffset | isEnabled | getAttachedShaders
            | getBufferSubData | getSamplerParameter | getQuery | getQueryParameter | clientWaitSync | getSyncParameter | getTransformFeedbackVarying
            | getIndexedParameter | getUniformBlockIndex | getUniformIndices | getActiveUniforms | getActiveUniformBlockParameter
            | getActiveUniformBlockName | getFragDataLocation | getInternalformatParameter
    )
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
    let side = |v: &f64| (1.0..=f64::from(MAX_SIDE)).contains(v).then_some(*v as u32);
    match numbers {
        [w, h] => Some([side(w)?, side(h)?]),
        _ => None,
    }
}

/// Whether this can be the answer to a call. `got` bytes came before it, and `bytes` are wanted if it returns bytes.
pub(crate) fn fits(call: Call, reply: &Reply, bytes: Option<usize>, got: usize) -> bool {
    match reply {
        Reply::Sent => bytes == Some(got),
        _ if got != 0 => false,
        // Of a context that is lost, or a call that was wrong.
        Reply::None => true,
        _ => match call {
            Call::getError | Call::checkFramebufferStatus => matches!(reply, Reply::Number(_)),
            Call::is | Call::isEnabled => matches!(reply, Reply::Bool(_)),
            Call::resize => matches!(reply, Reply::Numbers(n) if size_of(n).is_some()),
            Call::finish | Call::fail | Call::readPixels | Call::getBufferSubData => false,
            _ => true,
        },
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
    /// How many of them are not deleted.
    live: [usize; KINDS],
}

impl Record {
    /// Looks at a call, and notes what it makes and deletes. An error is that of GL, for script.
    pub fn check(&mut self, call: Call, step: &Step) -> Result<(), u32> {
        // As `lean_paint` reads it.
        let number = |i: usize| step.numbers.get(i).copied().unwrap_or(0.0) as u32;
        match call {
            Call::create => {
                let (kind, id) = (number(0), number(1));
                let (Some(known), Some(live)) = (self.known.get_mut(kind as usize), self.live.get_mut(kind as usize)) else { return Err(INVALID_VALUE) };
                if id == 0 || known.contains(&id) {
                    return Err(INVALID_VALUE);
                }
                let (most, all) = if stays(kind) { (MOST_SHADERS, MOST_KNOWN) } else { (MOST, MOST) };
                if *live >= most || known.len() >= all {
                    return Err(OUT_OF_MEMORY);
                }
                known.insert(id);
                *live += 1;
            }
            Call::remove => {
                let (kind, id) = (number(0), number(1));
                let (Some(known), Some(live)) = (self.known.get_mut(kind as usize), self.live.get_mut(kind as usize)) else { return Err(INVALID_VALUE) };
                let there = if stays(kind) { known.contains(&id) } else { known.remove(&id) };
                if !there {
                    return Err(INVALID_OPERATION);
                }
                // A page that deletes a shader twice only gets a limit that is checked again behind the fence.
                *live = live.saturating_sub(1);
            }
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
