//! Tests of the context, where there is a graphics processor.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use super::names::*;
use super::*;

const ALL: Attributes = Attributes { alpha: true, depth: true, stencil: true, premultiplied: true, preserve: false, smooth: false, is_two: false };

/// `None` where there is no graphics processor, as on some machines that only build.
fn context() -> Option<Context> {
    allow();
    let made = Context::new(8, 8, ALL, &[]);
    if made.is_none() {
        eprintln!("there is no graphics processor: nothing was tested");
    }
    made
}

#[test]
fn failed_clear_does_not_make_a_presented_buffer_readable() {
    allow();
    let trouble = Trouble::default();
    let Some(mut c) = Context::new(8, 8, ALL, &[trouble.clone()]) else { return };
    assert!(c.show().is_some());
    c.painted();
    // Force the clear to fail without exhausting GPU memory.
    trouble.note();
    assert!(c.settle_read().is_err());
    assert!(c.settle_read().is_err());
}

pub fn say(c: &mut Context, call: Call, numbers: &[u32]) -> Answer {
    let numbers: Vec<f64> = numbers.iter().map(|n| f64::from(*n)).collect();
    c.call(call, &numbers, Data::None)
}

pub fn error(c: &mut Context) -> u32 {
    match c.call(Call::getError, &[], Data::None) {
        Answer::Number(n) => n as u32,
        other => panic!("{other:?}"),
    }
}

pub fn shader(c: &mut Context, id: u32, kind: u32, source: &str) {
    say(c, Call::create, &[4, id, kind]);
    c.call(Call::shaderSource, &[f64::from(id)], Data::Text(source.into()));
    say(c, Call::compileShader, &[id]);
    assert_eq!(say(c, Call::getShaderParameter, &[id, COMPILE_STATUS]), Answer::Bool(true), "{:?}", say(c, Call::getShaderInfoLog, &[id]));
}

/// Makes a program with the number `id` and uses it.
pub fn program(c: &mut Context, id: u32, vertex: &str, fragment: &str) {
    shader(c, id + 1, VERTEX_SHADER, vertex);
    shader(c, id + 2, FRAGMENT_SHADER, fragment);
    say(c, Call::create, &[5, id]);
    say(c, Call::attachShader, &[id, id + 1]);
    say(c, Call::attachShader, &[id, id + 2]);
    say(c, Call::linkProgram, &[id]);
    assert_eq!(say(c, Call::getProgramParameter, &[id, LINK_STATUS]), Answer::Bool(true), "{:?}", say(c, Call::getProgramInfoLog, &[id]));
    say(c, Call::useProgram, &[id]);
    assert_eq!(error(c), NO_ERROR);
}

pub fn floats(v: &[f32]) -> Data {
    Data::Bytes(v.iter().flat_map(|v| v.to_le_bytes()).collect())
}

/// Fills the bound `ARRAY_BUFFER` with points and has attribute 0 read them.
pub fn points(c: &mut Context, id: u32, v: &[f32]) {
    say(c, Call::create, &[0, id]);
    say(c, Call::bindBuffer, &[ARRAY_BUFFER, id]);
    c.call(Call::bufferData, &[ARRAY_BUFFER.into(), STATIC_DRAW.into(), 0.0], floats(v));
    say(c, Call::vertexAttribPointer, &[0, 2, FLOAT, 0, 0, 0]);
    say(c, Call::vertexAttribArray, &[0, 1]);
    assert_eq!(error(c), NO_ERROR);
}

pub fn pixel(c: &mut Context, x: u32, y: u32) -> [u8; 4] {
    let numbers = [x, y, 1, 1, RGBA, UNSIGNED_BYTE].map(f64::from);
    match c.call(Call::readPixels, &numbers, Data::Bytes(vec![7; 4])) {
        Answer::Bytes(b) => [b[0], b[1], b[2], b[3]],
        other => panic!("{other:?} {:x}", error(c)),
    }
}

const PLAIN: &str = "attribute vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }";
const RED: &str = "void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }";
/// The lower left half.
const HALF: [f32; 6] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0];

#[test]
fn deleted_names_survive_only_while_attached_or_current() {
    let Some(mut c) = context() else { return };
    program(&mut c, 1, PLAIN, RED);
    say(&mut c, Call::remove, &[4, 2]);
    say(&mut c, Call::remove, &[5, 1]);
    assert_eq!(say(&mut c, Call::retained, &[]), Answer::Numbers(vec![1.0, 2.0]));
    say(&mut c, Call::detachShader, &[1, 2]);
    assert_eq!(say(&mut c, Call::retained, &[]), Answer::Numbers(vec![1.0]));
    say(&mut c, Call::useProgram, &[0]);
    assert_eq!(say(&mut c, Call::retained, &[]), Answer::Numbers(vec![]));
}

#[test]
fn a_triangle_is_where_gl_has_it() {
    let Some(mut c) = context() else { return };
    program(&mut c, 1, PLAIN, RED);
    points(&mut c, 9, &HALF);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), NO_ERROR);
    assert_eq!(pixel(&mut c, 1, 1), [255, 0, 0, 255]);
    assert_eq!(pixel(&mut c, 6, 6), [0; 4]);
    // The canvas has the highest line first.
    let shown = c.show().unwrap();
    assert_eq!((shown.width, shown.height), (8, 8));
    assert_eq!(shown.pixels[(6 * 8 + 1) * 4..][..4], [255, 0, 0, 255]);
    // The one beside it is on the long side itself, which belongs to nobody here.
    assert_eq!(shown.pixels[8 * 4..][..4], [255, 0, 0, 255], "the left edge");
    assert_eq!(shown.pixels[(8 + 6) * 4..][..4], [0; 4]);
    assert!(c.show().is_none());
    // It goes against the clock, so it is a front.
    say(&mut c, Call::clear, &[COLOR_BUFFER_BIT]);
    say(&mut c, Call::enable, &[CULL_FACE, 1]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(pixel(&mut c, 1, 1), [255, 0, 0, 255]);
    say(&mut c, Call::cullFace, &[FRONT]);
    say(&mut c, Call::clear, &[COLOR_BUFFER_BIT]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(pixel(&mut c, 1, 1), [0; 4]);
    // What was painted is gone with the next command.
    say(&mut c, Call::enable, &[CULL_FACE, 0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert!(c.show().is_some());
    c.painted();
    assert_eq!(pixel(&mut c, 1, 1), [0; 4]);
}

#[test]
fn nothing_is_read_outside_of_buffers() {
    let Some(mut c) = context() else { return };
    program(&mut c, 1, PLAIN, RED);
    points(&mut c, 9, &HALF);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 1, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
    say(&mut c, Call::create, &[0, 10]);
    say(&mut c, Call::bindBuffer, &[ELEMENT_ARRAY_BUFFER, 10]);
    let target = f64::from(ELEMENT_ARRAY_BUFFER);
    c.call(Call::bufferData, &[target, STATIC_DRAW.into(), 0.0], Data::Bytes(vec![0, 0, 1, 0, 2, 0]));
    say(&mut c, Call::drawElements, &[TRIANGLES, 3, UNSIGNED_SHORT, 0]);
    assert_eq!(error(&mut c), NO_ERROR);
    assert_eq!(pixel(&mut c, 1, 1), [255, 0, 0, 255]);
    say(&mut c, Call::drawElements, &[TRIANGLES, 4, UNSIGNED_SHORT, 0]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "too many indices");
    c.call(Call::bufferSubData, &[target, 4.0], Data::Bytes(vec![3, 0]));
    say(&mut c, Call::drawElements, &[TRIANGLES, 3, UNSIGNED_SHORT, 0]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "no such vertex");
    say(&mut c, Call::remove, &[0, 9]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "no buffer");
}

#[test]
fn new_textures_are_empty() {
    let Some(mut c) = context() else { return };
    // What another texture had must not be seen.
    for id in 20..24u32 {
        say(&mut c, Call::create, &[1, id]);
        say(&mut c, Call::bindTexture, &[TEXTURE_2D, id]);
        let numbers = [TEXTURE_2D, 0, RGBA, 64, 64, 0, RGBA, UNSIGNED_BYTE].map(f64::from);
        let data = if id % 2 == 0 { Data::Bytes(vec![200; 64 * 64 * 4]) } else { Data::None };
        c.call(Call::texImage2D, &numbers, data);
        say(&mut c, Call::create, &[3, id]);
        say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, id]);
        say(&mut c, Call::framebufferTexture2D, &[FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, id, 0]);
        assert_eq!(say(&mut c, Call::checkFramebufferStatus, &[FRAMEBUFFER]), Answer::Number(FRAMEBUFFER_COMPLETE.into()));
        assert_eq!(pixel(&mut c, 63, 40), if id % 2 == 0 { [200; 4] } else { [0; 4] });
        if id % 2 == 0 {
            say(&mut c, Call::remove, &[1, id]);
        }
    }
    assert_eq!(error(&mut c), NO_ERROR);
}

#[test]
fn textures_and_uniforms_reach_the_shader() {
    let Some(mut c) = context() else { return };
    let fragment = "precision mediump float; uniform sampler2D t; uniform vec4 by[2]; void main() { gl_FragColor = texture2D(t, vec2(0.25, 0.75)) * by[1]; }";
    program(&mut c, 1, PLAIN, fragment);
    points(&mut c, 9, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    say(&mut c, Call::create, &[1, 5]);
    say(&mut c, Call::bindTexture, &[TEXTURE_2D, 5]);
    let numbers = [TEXTURE_2D, 0, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE].map(f64::from);
    c.call(Call::texImage2D, &numbers, Data::Bytes([[1; 4], [2; 4], [100, 200, 40, 255], [4; 4]].concat()));
    let Answer::Numbers(at) = c.call(Call::getUniformLocation, &[1.0], Data::Text("by[1]".into())) else { panic!() };
    c.call(Call::uniform, &[at[0], at[1], 0.0, 1.0, 4.0, 1.0, 0.5, 1.0, 1.0], Data::None);
    assert_eq!(error(&mut c), NO_ERROR);
    // Without its levels it is not complete.
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(pixel(&mut c, 4, 4), [0, 0, 0, 255]);
    say(&mut c, Call::texParameter, &[TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST]);
    say(&mut c, Call::texParameter, &[TEXTURE_2D, TEXTURE_MAG_FILTER, NEAREST]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(pixel(&mut c, 4, 4), [100, 100, 40, 255]);
    assert_eq!(error(&mut c), NO_ERROR);
}

#[test]
fn clear_keeps_to_the_scissor() {
    let Some(mut c) = context() else { return };
    c.call(Call::clearColor, &[0.0, 1.0, 0.0, 1.0], Data::None);
    say(&mut c, Call::enable, &[SCISSOR_TEST, 1]);
    say(&mut c, Call::scissor, &[0, 0, 4, 2]);
    say(&mut c, Call::clear, &[COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT]);
    assert_eq!(error(&mut c), NO_ERROR);
    assert_eq!(pixel(&mut c, 3, 1), [0, 255, 0, 255]);
    assert_eq!(pixel(&mut c, 3, 2), [0; 4]);
    assert_eq!(pixel(&mut c, 4, 1), [0; 4]);
}

#[test]
fn a_lost_context_does_nothing() {
    let Some(mut c) = context() else { return };
    say(&mut c, Call::lose, &[]);
    assert!(c.is_lost());
    assert_eq!(error(&mut c), CONTEXT_LOST);
    assert_eq!(error(&mut c), NO_ERROR);
    assert_eq!(say(&mut c, Call::getParameter, &[VIEWPORT]), Answer::None);
    assert!(c.show().is_none());
}

#[test]
fn there_is_none_for_who_had_trouble() {
    let Some(_) = context() else { return };
    let trouble = Trouble::default();
    assert!(Context::new(8, 8, ALL, &[Trouble::default(), trouble.clone()]).is_some());
    trouble.note();
    assert!(Context::new(8, 8, ALL, &[Trouble::default(), trouble]).is_none());
}

#[test]
fn a_draw_has_a_limit() {
    let Some(mut c) = context() else { return };
    // No attributes, so no buffer says how many vertices there are.
    program(&mut c, 1, "void main() { gl_Position = vec4(0.0); }", RED);
    say(&mut c, Call::drawArrays, &[POINTS, 0, 1 << 25]);
    assert_eq!(error(&mut c), OUT_OF_MEMORY);
    say(&mut c, Call::drawArrays, &[POINTS, 0, 1]);
    assert_eq!(error(&mut c), NO_ERROR);
    // Few vertices, each with a lot to do.
    let heavy = "void main() { vec4 a = vec4(0.0); for (int i = 0; i < 1000000; i++) a += vec4(1.0); gl_Position = a; }";
    program(&mut c, 5, heavy, RED);
    say(&mut c, Call::drawArrays, &[POINTS, 0, 1 << 20]);
    assert_eq!(error(&mut c), OUT_OF_MEMORY);
    assert!(!c.is_lost());
}

#[test]
fn memory_that_is_replaced_counts_until_it_is_free() {
    let Some(mut c) = context() else { return };
    program(&mut c, 1, PLAIN, RED);
    points(&mut c, 9, &HALF);
    // 64 MB, forty times, each used by a draw before the next takes its place.
    for _ in 0..40 {
        c.call(Call::bufferData, &[ARRAY_BUFFER.into(), STATIC_DRAW.into(), f64::from(64 << 20)], Data::None);
        say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
        assert!(c.bytes() <= 512 << 20);
    }
    assert_eq!(error(&mut c), NO_ERROR);
}

#[test]
fn an_index_that_is_out_of_range_reads_what_is_in_the_array() {
    let Some(mut c) = context() else { return };
    // Too low, too high, and of what is no number: always one of the two, never what lies next to them.
    let fragment = "precision mediump float; uniform float zero; void main() { float a[2]; a[0] = 1.0; a[1] = 1.0;
        int low = int(zero) - 7; int high = 2147483647 + int(zero); int none = int(zero / zero);
        gl_FragColor = vec4(a[low], a[high], a[none], a[low * high]); }";
    program(&mut c, 1, PLAIN, fragment);
    points(&mut c, 9, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(pixel(&mut c, 4, 4), [255; 4]);
    assert_eq!(error(&mut c), NO_ERROR);
}

#[test]
fn an_index_with_an_effect_has_it_once() {
    let Some(mut c) = context() else { return };
    let fragment = "precision mediump float; void main() { float a[4]; int i = 0; a[i++] += 1.0; a[i++] += 0.5; a[i++]++;
        gl_FragColor = vec4(a[0], a[1], a[2], i == 3 ? 1.0 : 0.0); }";
    program(&mut c, 1, PLAIN, fragment);
    points(&mut c, 9, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    let p = pixel(&mut c, 4, 4);
    assert!(p[0] == 255 && p[1].abs_diff(128) <= 1 && p[2..] == [255, 255], "{p:?}");
}

/// Of review 16.
#[test]
fn trouble_of_one_context_ends_the_others_of_the_site() {
    let Some(mut other) = context() else { return };
    let site = Trouble::default();
    let mut two: Vec<Context> = (0..2).map(|_| Context::new(8, 8, ALL, &[Trouble::default(), site.clone()]).unwrap()).collect();
    for c in &mut two {
        program(c, 1, PLAIN, RED);
        points(c, 9, &HALF);
        say(c, Call::drawArrays, &[TRIANGLES, 0, 3]);
        assert_eq!(error(c), NO_ERROR);
    }
    site.note();
    for c in &mut two {
        assert!(c.is_lost());
        assert_eq!(say(c, Call::drawArrays, &[TRIANGLES, 0, 3]), Answer::None);
        assert_eq!(error(c), CONTEXT_LOST);
        assert!(c.show().is_none());
    }
    program(&mut other, 1, PLAIN, RED);
    assert!(!other.is_lost());
}

/// Of review 16: many shaders with long sources.
#[test]
fn sources_of_shaders_have_a_limit() {
    let Some(mut c) = context() else { return };
    let source = |c: &mut Context, id: u32, len: usize| {
        c.call(Call::shaderSource, &[f64::from(id)], Data::Text("x".repeat(len)));
    };
    say(&mut c, Call::create, &[4, 1, VERTEX_SHADER]);
    source(&mut c, 1, 1 << 20);
    assert_eq!(error(&mut c), OUT_OF_MEMORY, "one that is too long");
    let before = c.bytes();
    let mut refused = 0;
    for id in 2..200 {
        say(&mut c, Call::create, &[4, id, VERTEX_SHADER]);
        source(&mut c, id, 256 << 10);
        refused += u32::from(error(&mut c) == OUT_OF_MEMORY);
    }
    assert_eq!(refused, 198 - 128);
    assert!(c.bytes() - before <= 32 << 20);
    // A source that takes the place of another, and one that is deleted.
    for _ in 0..200 {
        source(&mut c, 2, 256 << 10);
        assert_eq!(error(&mut c), NO_ERROR);
    }
    for id in 2..200 {
        say(&mut c, Call::remove, &[4, id]);
    }
    assert_eq!(c.bytes(), before);
    // There is a limit to how many there are, too.
    let mut made = 0;
    for id in 1000..3000 {
        say(&mut c, Call::create, &[4, id, VERTEX_SHADER]);
        made += u32::from(error(&mut c) == NO_ERROR);
    }
    assert_eq!(made, 1023);
}

#[test]
fn a_sampler_with_a_call_in_it_works() {
    let Some(mut c) = context() else { return };
    let fragment = "precision mediump float; uniform sampler2D s; uniform sampler2D ss[2]; int n;
        float f() { n++; return 0.0; }
        void main() { n = 0; vec4 a = texture2D((f(), s), vec2(0.5)) + texture2D(ss[int(f())], vec2(0.5)) + texture2D((n++, s), vec2(0.5));
        gl_FragColor = vec4(n == 3 ? 1.0 : 0.0, a.rg, 1.0); }";
    program(&mut c, 1, PLAIN, fragment);
    points(&mut c, 9, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(pixel(&mut c, 4, 4), [255, 0, 0, 255]);
    assert_eq!(error(&mut c), NO_ERROR);
}

#[test]
fn integers_keep_all_of_their_bits() {
    let Some(mut c) = context() else { return };
    let fragment = "precision highp float; uniform int a; uniform ivec2 b[2]; uniform bool c;
        void main() { gl_FragColor = vec4(a - 16777216 == 1 ? 1.0 : 0.0, b[1].y == -16777217 ? 1.0 : 0.0, c ? 1.0 : 0.0, 1.0); }";
    program(&mut c, 1, PLAIN, fragment);
    points(&mut c, 9, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    let place = |c: &mut Context, name: &str| match c.call(Call::getUniformLocation, &[1.0], Data::Text(name.into())) {
        Answer::Numbers(at) => [at[0], at[1]],
        other => panic!("{other:?}"),
    };
    let (a, b, on) = (place(&mut c, "a"), place(&mut c, "b[1]"), place(&mut c, "c"));
    let two: Vec<u8> = [7i32, -16777217].iter().flat_map(|v| v.to_le_bytes()).collect();
    c.call(Call::uniform, &[a[0], a[1], 1.0, 1.0, 1.0, 16777217.0], Data::None);
    c.call(Call::uniform, &[b[0], b[1], 1.0, 1.0, 2.0], Data::Bytes(two));
    // As a float its bits would be -0.
    c.call(Call::uniform, &[on[0], on[1], 1.0, 1.0, 1.0, f64::from(i32::MIN)], Data::None);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), NO_ERROR);
    assert_eq!(pixel(&mut c, 4, 4), [255; 4]);
    let Answer::Numbers(v) = c.call(Call::getUniform, &[1.0, a[0], a[1]], Data::None) else { panic!() };
    assert_eq!(v[1..], [16777217.0]);
    let Answer::Numbers(v) = c.call(Call::getUniform, &[1.0, b[0], b[1]], Data::None) else { panic!() };
    assert_eq!(v[1..], [7.0, -16777217.0]);
}

#[test]
fn numbers_that_make_no_sense_are_refused() {
    let Some(mut c) = context() else { return };
    program(&mut c, 1, PLAIN, RED);
    // More than 32 bits together.
    c.call(Call::uniform, &[1.0, 0.0, 0.0, 65536.0, 65536.0, 1.0], Data::None);
    assert_eq!(error(&mut c), INVALID_VALUE);
    say(&mut c, Call::pixelStorei, &[UNPACK_COLORSPACE_CONVERSION, 5]);
    assert_eq!(error(&mut c), INVALID_VALUE);
    for v in [0, BROWSER_DEFAULT] {
        say(&mut c, Call::pixelStorei, &[UNPACK_COLORSPACE_CONVERSION, v]);
        assert_eq!(say(&mut c, Call::getParameter, &[UNPACK_COLORSPACE_CONVERSION]), Answer::Number(v.into()));
    }
    assert_eq!(error(&mut c), NO_ERROR);
}

#[test]
fn many_objects_of_one_kind_leave_room_for_others() {
    let Some(mut c) = context() else { return };
    let mut made = 0;
    for id in 1..=70000 {
        say(&mut c, Call::create, &[0, id]);
        made = id;
        if error(&mut c) == OUT_OF_MEMORY {
            break;
        }
    }
    assert_eq!(made, 65537);
    say(&mut c, Call::create, &[1, 80000]);
    assert_eq!(error(&mut c), NO_ERROR);
    // But all together have a limit.
    let refused = (100_000..165_000).any(|id| {
        say(&mut c, Call::create, &[1, id]);
        error(&mut c) == OUT_OF_MEMORY
    });
    assert!(refused);
}

#[test]
fn a_picture_goes_through_shared_memory() {
    let Some(mut c) = context() else { return };
    let (sheet, writes, _) = lean_sys::Sheet::new(8 * 8 * 4).unwrap();
    let to = c.share(&writes, sheet.len()).unwrap();
    program(&mut c, 1, PLAIN, RED);
    points(&mut c, 9, &HALF);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(c.show_in(&to), Some((8, 8)));
    let at = |x: usize, y: usize| {
        let mut pixel = [7; 4];
        assert!(sheet.read((y * 8 + x) * 4, &mut pixel));
        pixel
    };
    // The lowest line comes first.
    assert_eq!((at(1, 1), at(6, 6)), ([255, 0, 0, 255], [0; 4]));
    assert_eq!(c.show_in(&to), None);
    // What does not fit is still to be shown.
    say(&mut c, Call::resize, &[100, 100]);
    assert!(c.show_in(&to).is_none() && c.is_drawn() && !c.is_lost());
    assert!(c.share(&writes, 1 << 20).is_none() && c.share(&writes, 100).is_none());
}
