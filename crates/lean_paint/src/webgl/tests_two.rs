//! Tests of what WebGL 2 has, where there is a graphics processor.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use super::names::*;
use super::tests::{error, floats, pixel, points, program, say};
use super::*;

const TWO: Attributes = Attributes { alpha: true, depth: true, stencil: true, premultiplied: true, preserve: false, smooth: false, is_two: true };

fn context_of(has: Attributes) -> Option<Context> {
    allow();
    let made = Context::new(8, 8, has, &[]);
    if made.is_none() {
        eprintln!("there is no graphics processor: nothing was tested");
    }
    made
}

fn context() -> Option<Context> {
    context_of(TWO)
}

fn send(c: &mut Context, call: Call, numbers: &[u32], data: Vec<u8>) -> Answer {
    c.call(call, &numbers.iter().map(|n| f64::from(*n)).collect::<Vec<_>>(), Data::Bytes(data))
}

fn ask(c: &mut Context, call: Call, numbers: &[u32], text: &str) -> f64 {
    match c.call(call, &numbers.iter().map(|n| f64::from(*n)).collect::<Vec<_>>(), Data::Text(text.into())) {
        Answer::Number(n) => n,
        other => panic!("{other:?} {:x}", error(c)),
    }
}

fn fine(c: &mut Context) {
    let e = error(c);
    assert_eq!(e, NO_ERROR, "{e:x}");
}

/// A program of the newer version, whose fragment shader has everything after `precision`.
fn new_program(c: &mut Context, id: u32, vertex: &str, fragment: &str) {
    let head = "#version 300 es\nprecision highp float; precision highp int; precision highp sampler3D; precision highp sampler2DArray; precision highp usampler2D; precision highp sampler2DShadow;\n";
    program(c, id, &format!("{head}{vertex}"), &format!("{head}{fragment}"));
}

const ALL: &str = "void main() { gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0); }";

fn extend(c: &mut Context, e: Extension) {
    say(c, Call::extend, &[e as u32]);
}

/// Sets a uniform of the program that is in use to a whole number.
fn set(c: &mut Context, id: u32, name: &str, value: u32) {
    let Answer::Numbers(place) = c.call(Call::getUniformLocation, &[id.into()], Data::Text(name.into())) else { panic!("{name}") };
    c.call(Call::uniform, &[place[0], place[1], 1.0, 1.0, 1.0, value.into()], Data::None);
    fine(c);
}

/// A texture with the number `id` that is read with its nearest pixel.
fn texture(c: &mut Context, id: u32, target: u32) {
    say(c, Call::create, &[1, id]);
    say(c, Call::bindTexture, &[target, id]);
    say(c, Call::texParameter, &[target, TEXTURE_MIN_FILTER, NEAREST]);
    say(c, Call::texParameter, &[target, TEXTURE_MAG_FILTER, NEAREST]);
}

fn frame(c: &mut Context, id: u32, textures: &[u32]) {
    say(c, Call::create, &[3, id]);
    say(c, Call::bindFramebuffer, &[FRAMEBUFFER, id]);
    let mut all = Vec::new();
    for (i, t) in textures.iter().enumerate() {
        say(c, Call::framebufferTexture2D, &[FRAMEBUFFER, COLOR_ATTACHMENT0 + i as u32, TEXTURE_2D, *t, 0]);
        all.push(COLOR_ATTACHMENT0 + i as u32);
    }
    say(c, Call::drawBuffers, &all);
    assert_eq!(say(c, Call::checkFramebufferStatus, &[FRAMEBUFFER]), Answer::Number(FRAMEBUFFER_COMPLETE.into()));
    fine(c);
}

fn read(c: &mut Context, x: u32, y: u32, format: u32, kind: u32, len: usize) -> Vec<u8> {
    match send(c, Call::readPixels, &[x, y, 1, 1, format, kind], vec![0; len]) {
        Answer::Bytes(b) => b,
        other => panic!("{other:?} {:x}", error(c)),
    }
}

#[test]
fn colors_go_to_many_pictures_and_instances_to_many_places() {
    let Some(mut c) = context() else { return };
    extend(&mut c, Extension::EXT_color_buffer_float);
    for (id, internal, format, kind) in [(20, RGBA16F, RGBA, HALF_FLOAT), (21, R32UI, RED_INTEGER, UNSIGNED_INT), (22, RGB8, RGB, UNSIGNED_BYTE)] {
        texture(&mut c, id, TEXTURE_2D);
        say(&mut c, Call::texImage2D, &[TEXTURE_2D, 0, internal, 4, 1, 0, format, kind]);
        fine(&mut c);
    }
    frame(&mut c, 30, &[20, 21, 22]);
    new_program(
        &mut c,
        1,
        "layout(location = 0) in vec2 at; layout(location = 1) in uint n; layout(location = 2) in vec2 move; flat out uint kept;
         void main() { kept = n; gl_Position = vec4(at + move, 0.0, 1.0); }",
        "flat in uint kept; layout(location = 0) out vec4 a; layout(location = 1) out uint b; layout(location = 2) out vec4 c;
         void main() { a = vec4(-2.0, float(kept), 0.5, 1.0); b = kept + 70000u; c = vec4(1.0, 0.0, 0.0, 0.25); }",
    );
    // A quarter of the width for each instance, with whole bytes that Metal cannot read as they are.
    say(&mut c, Call::viewport, &[0, 0, 4, 1]);
    points(&mut c, 9, &[-1.0, -1.0, -0.5, -1.0, -1.0, 3.0, -0.5, -1.0, -1.0, 3.0, -0.5, 3.0]);
    say(&mut c, Call::create, &[0, 10]);
    say(&mut c, Call::bindBuffer, &[ARRAY_BUFFER, 10]);
    send(&mut c, Call::bufferData, &[ARRAY_BUFFER, STATIC_DRAW], vec![5, 6]);
    say(&mut c, Call::vertexAttribPointer, &[1, 1, UNSIGNED_BYTE, 0, 0, 0, 1]);
    say(&mut c, Call::vertexAttribArray, &[1, 1]);
    say(&mut c, Call::vertexAttribDivisor, &[1, 2]);
    say(&mut c, Call::create, &[0, 11]);
    say(&mut c, Call::bindBuffer, &[ARRAY_BUFFER, 11]);
    c.call(Call::bufferData, &[ARRAY_BUFFER.into(), STATIC_DRAW.into()], floats(&[0.0, 0.0, 0.5, 0.0, 1.0, 0.0, 1.5, 0.0]));
    say(&mut c, Call::vertexAttribPointer, &[2, 2, FLOAT, 0, 0, 0]);
    say(&mut c, Call::vertexAttribArray, &[2, 1]);
    say(&mut c, Call::vertexAttribDivisor, &[2, 1]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 6, 4]);
    fine(&mut c);
    let half = read(&mut c, 3, 0, RGBA, HALF_FLOAT, 8);
    assert_eq!(half, [0, 0xc0, 0, 0x46, 0, 0x38, 0, 0x3c]);
    let float: Vec<u8> = [-2.0f32, 5.0, 0.5, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(read(&mut c, 1, 0, RGBA, FLOAT, 16), float);
    say(&mut c, Call::readBuffer, &[COLOR_ATTACHMENT0 + 1]);
    assert_eq!(read(&mut c, 2, 0, RED_INTEGER, UNSIGNED_INT, 4), 70006u32.to_le_bytes());
    say(&mut c, Call::readBuffer, &[COLOR_ATTACHMENT0 + 2]);
    assert_eq!(pixel(&mut c, 0, 0), [255, 0, 0, 255], "there is no alpha");
    // One instance more than there are numbers for.
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 6, 5]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
    // Numbers of another kind, and a vertex array that has nothing.
    say(&mut c, Call::vertexAttribPointer, &[1, 1, FLOAT, 0, 0, 0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3, 1]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
    say(&mut c, Call::create, &[6, 40]);
    say(&mut c, Call::bindVertexArray, &[40]);
    assert_eq!(say(&mut c, Call::getVertexAttrib, &[2, VERTEX_ATTRIB_ARRAY_ENABLED]), Answer::Bool(false));
    say(&mut c, Call::remove, &[6, 40]);
    assert_eq!(say(&mut c, Call::getVertexAttrib, &[2, VERTEX_ATTRIB_ARRAY_DIVISOR]), Answer::Number(1.0));
    // A clear of whole numbers has a call of its own.
    say(&mut c, Call::clear, &[COLOR_BUFFER_BIT]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
    say(&mut c, Call::enable, &[SCISSOR_TEST, 1]);
    say(&mut c, Call::scissor, &[0, 0, 1, 1]);
    say(&mut c, Call::clearBuffer, &[COLOR, 1, 2, 9, 9, 9, 9]);
    fine(&mut c);
    say(&mut c, Call::readBuffer, &[COLOR_ATTACHMENT0 + 1]);
    assert_eq!(read(&mut c, 0, 0, RED_INTEGER, UNSIGNED_INT, 4), 9u32.to_le_bytes());
    assert_eq!(read(&mut c, 2, 0, RED_INTEGER, UNSIGNED_INT, 4), 70006u32.to_le_bytes());
}

#[test]
fn blocks_come_from_buffers() {
    let Some(mut c) = context() else { return };
    new_program(
        &mut c,
        1,
        ALL,
        "layout(std140) uniform Scene { vec3 tint; float k; vec4 list[2]; } scene; uniform float free; out vec4 c;
         void main() { c = vec4(scene.tint * scene.k, scene.list[1].y + free); }",
    );
    assert_eq!(ask(&mut c, Call::getUniformBlockIndex, &[1], "Scene"), 0.0);
    assert_eq!(ask(&mut c, Call::getUniformBlockIndex, &[1], "Other"), f64::from(INVALID_INDEX));
    assert_eq!(say(&mut c, Call::getActiveUniformBlockParameter, &[1, 0, UNIFORM_BLOCK_DATA_SIZE]), Answer::Number(48.0));
    let all = c.call(Call::getUniformIndices, &[1.0], Data::Text("Scene.list\nfree\nno".into()));
    let Answer::Numbers(all) = all else { panic!("{all:?}") };
    assert_eq!(all[2], f64::from(INVALID_INDEX));
    let offset = send(&mut c, Call::getActiveUniforms, &[1, UNIFORM_OFFSET], (all[0] as u32).to_le_bytes().to_vec());
    assert_eq!(offset, Answer::Numbers(vec![16.0]));
    say(&mut c, Call::uniformBlockBinding, &[1, 0, 5]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "there is no buffer");
    say(&mut c, Call::create, &[0, 9]);
    say(&mut c, Call::bindBuffer, &[UNIFORM_BUFFER, 9]);
    let mut list = vec![0.0; 64];
    list.extend([1.0, 0.5, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    c.call(Call::bufferData, &[UNIFORM_BUFFER.into(), STATIC_DRAW.into()], floats(&list));
    say(&mut c, Call::bindBufferRange, &[UNIFORM_BUFFER, 5, 9, 256, 48]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 3, 3), [255, 128, 0, 255]);
    say(&mut c, Call::bindBufferRange, &[UNIFORM_BUFFER, 5, 9, 256, 32]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "it is too short");
    say(&mut c, Call::bindBufferRange, &[UNIFORM_BUFFER, 5, 9, 16, 48]);
    assert_eq!(error(&mut c), INVALID_VALUE);
    // Without its buffer there is nothing to read.
    say(&mut c, Call::remove, &[0, 9]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
}

#[test]
fn textures_have_layers_sides_and_levels() {
    let Some(mut c) = context() else { return };
    texture(&mut c, 20, TEXTURE_3D);
    say(&mut c, Call::texStorage, &[TEXTURE_3D, 2, RGBA8, 2, 2, 2]);
    send(&mut c, Call::texSubImage3D, &[TEXTURE_3D, 0, 1, 1, 1, 1, 1, 1, RGBA, UNSIGNED_BYTE], vec![255, 0, 0, 255]);
    say(&mut c, Call::texImage3D, &[TEXTURE_3D, 0, RGBA8, 2, 2, 2, 0, RGBA, UNSIGNED_BYTE]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "it stays as it is");
    say(&mut c, Call::activeTexture, &[TEXTURE0 + 1]);
    texture(&mut c, 21, TEXTURE_2D_ARRAY);
    // Rows of three with one before, from a buffer.
    say(&mut c, Call::create, &[0, 9]);
    say(&mut c, Call::bindBuffer, &[PIXEL_UNPACK_BUFFER, 9]);
    send(&mut c, Call::bufferData, &[PIXEL_UNPACK_BUFFER, STATIC_DRAW], (0..64).collect());
    say(&mut c, Call::pixelStorei, &[UNPACK_ALIGNMENT, 1]);
    say(&mut c, Call::pixelStorei, &[UNPACK_ROW_LENGTH, 3]);
    say(&mut c, Call::texImage3D, &[TEXTURE_2D_ARRAY, 0, R8, 2, 2, 3, 0, RED, UNSIGNED_BYTE, 2, 1]);
    fine(&mut c);
    say(&mut c, Call::texImage3D, &[TEXTURE_2D_ARRAY, 0, R8, 2, 2, 30, 0, RED, UNSIGNED_BYTE, 2, 1]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "the buffer is too short");
    say(&mut c, Call::bindBuffer, &[PIXEL_UNPACK_BUFFER, 0]);
    new_program(
        &mut c,
        1,
        ALL,
        "uniform sampler3D solid; uniform sampler2DArray layers; out vec4 c;
         void main() { c = vec4(texelFetch(solid, ivec3(1), 0).r, texelFetch(solid, ivec3(0), 0).r, texelFetch(layers, ivec3(1, 1, 2), 0).r, 1.0); }",
    );
    set(&mut c, 1, "layers", 1);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    // Layer 2 begins at 1 + 2 * 6, and its second row 3 later.
    assert_eq!(pixel(&mut c, 0, 0), [255, 0, 17, 255]);
    // Levels are made for sizes that are no powers, and one can draw on each and read the one before.
    say(&mut c, Call::activeTexture, &[TEXTURE0]);
    texture(&mut c, 22, TEXTURE_2D);
    say(&mut c, Call::pixelStorei, &[UNPACK_ROW_LENGTH, 0]);
    send(&mut c, Call::texImage2D, &[TEXTURE_2D, 0, RGBA8, 3, 3, 0, RGBA, UNSIGNED_BYTE], [200, 100, 0, 255].repeat(9));
    say(&mut c, Call::generateMipmap, &[TEXTURE_2D]);
    fine(&mut c);
    say(&mut c, Call::create, &[3, 30]);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 30]);
    say(&mut c, Call::framebufferTexture2D, &[FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 22, 1]);
    assert_eq!(pixel(&mut c, 0, 0), [200, 100, 0, 255]);
    new_program(&mut c, 4, ALL, "uniform sampler2D s; out vec4 c; void main() { c = texelFetch(s, ivec2(0), 0) * 0.5; }");
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 0, 0), [100, 50, 0, 128]);
    say(&mut c, Call::texParameter, &[TEXTURE_2D, TEXTURE_BASE_LEVEL, 1]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "it would read what it draws");
    // The level alone, seen as the largest.
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 0, 0), [50, 25, 0, 64]);
    // A layer to draw on.
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 30]);
    say(&mut c, Call::framebufferTextureLayer, &[FRAMEBUFFER, COLOR_ATTACHMENT0, 20, 0, 1]);
    assert_eq!((pixel(&mut c, 1, 1), pixel(&mut c, 0, 1)), ([255, 0, 0, 255], [0; 4]));
    say(&mut c, Call::framebufferTextureLayer, &[FRAMEBUFFER, COLOR_ATTACHMENT0, 20, 0, 2]);
    assert_eq!(say(&mut c, Call::checkFramebufferStatus, &[FRAMEBUFFER]), Answer::Number(FRAMEBUFFER_INCOMPLETE_ATTACHMENT.into()));
}

/// As many as the limits say, for both shaders.
#[test]
fn all_units_can_be_used() {
    let Some(mut c) = context() else { return };
    let list = |n: std::ops::Range<u32>| n.map(|i| format!(" + texture(t[{i}], vec2(0.5)).r")).collect::<String>();
    let vertex = format!("uniform sampler2D t[15]; uniform highp sampler3D v; out float s; void main() {{ s = texture(v, vec3(0.5)).r{}; gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0); }}", list(0..15));
    let fragment = format!("uniform sampler2D u; uniform sampler2D t[15]; in float s; out vec4 c; void main() {{ c = vec4(s + texture(u, vec2(0.5)).r{}, 0.0, 0.0, 1.0); }}", list(0..15));
    new_program(&mut c, 1, &vertex, &fragment);
    set(&mut c, 1, "v", 1);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 0, 0), [0, 0, 0, 255]);
}

#[test]
fn depths_are_read_and_compared_with_samplers() {
    let Some(mut c) = context() else { return };
    texture(&mut c, 20, TEXTURE_2D);
    say(&mut c, Call::texImage2D, &[TEXTURE_2D, 0, DEPTH_COMPONENT24, 4, 4, 0, DEPTH_COMPONENT, UNSIGNED_INT]);
    say(&mut c, Call::create, &[3, 30]);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 30]);
    say(&mut c, Call::framebufferTexture2D, &[FRAMEBUFFER, DEPTH_ATTACHMENT, TEXTURE_2D, 20, 0]);
    c.call(Call::clearDepth, &[0.5], Data::None);
    say(&mut c, Call::clear, &[DEPTH_BUFFER_BIT]);
    fine(&mut c);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 0]);
    say(&mut c, Call::activeTexture, &[TEXTURE0 + 3]);
    say(&mut c, Call::bindTexture, &[TEXTURE_2D, 20]);
    say(&mut c, Call::create, &[7, 40]);
    say(&mut c, Call::samplerParameter, &[40, TEXTURE_COMPARE_MODE, COMPARE_REF_TO_TEXTURE]);
    say(&mut c, Call::samplerParameter, &[40, TEXTURE_MIN_FILTER, LINEAR]);
    say(&mut c, Call::bindSampler, &[3, 40]);
    new_program(
        &mut c,
        1,
        ALL,
        "uniform sampler2D plain; uniform sampler2DShadow shade; out vec4 c;
         void main() { c = vec4(texture(plain, vec2(0.5)).r, texture(shade, vec3(0.5, 0.5, 0.4)), texture(shade, vec3(0.5, 0.5, 0.6)), 1.0); }",
    );
    set(&mut c, 1, "shade", 3);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 0, 0), [128, 255, 0, 255]);
    // With a filter that depths do not have, it is black.
    say(&mut c, Call::texParameter, &[TEXTURE_2D, TEXTURE_MAG_FILTER, LINEAR]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 0, 0), [0, 255, 0, 255]);
}

#[test]
fn context_info_tracks_the_screen_even_with_another_framebuffer_bound() {
    let Some(mut c) = context_of(Attributes { smooth: true, depth: false, stencil: false, ..TWO }) else { return };
    say(&mut c, Call::create, &[3, 1]);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 1]);
    for (side, expected) in [(8, 1.0), (1620, 0.0), (16, 1.0)] {
        say(&mut c, Call::resize, &[side, side]);
        let Answer::Numbers(info) = say(&mut c, Call::contextInfo, &[]) else { panic!() };
        assert_eq!(info.len(), 3);
        assert_eq!(info[0], expected);
        fine(&mut c);
    }
}

#[test]
fn client_wait_is_a_poll_even_for_an_already_signaled_fence() {
    let Some(mut c) = context() else { return };
    assert_eq!(say(&mut c, Call::getParameter, &[MAX_CLIENT_WAIT_TIMEOUT_WEBGL]), Answer::Number(0.0));
    say(&mut c, Call::create, &[9, 1]);
    say(&mut c, Call::finish, &[]);
    assert_eq!(say(&mut c, Call::clientWaitSync, &[1, 0, 0]), Answer::Number(ALREADY_SIGNALED.into()));
    assert_eq!(say(&mut c, Call::clientWaitSync, &[1, 0, 1]), Answer::None);
    assert_eq!(error(&mut c), INVALID_OPERATION);
    say(&mut c, Call::clientWaitSync, &[1, 2, 0]);
    assert_eq!(error(&mut c), INVALID_VALUE);
}

#[test]
fn many_samples_are_brought_together() {
    let Some(mut c) = context_of(Attributes { smooth: true, ..TWO }) else { return };
    assert_eq!(say(&mut c, Call::getParameter, &[SAMPLES]), Answer::Number(4.0));
    new_program(&mut c, 1, "layout(location = 0) in vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }", "out vec4 c; void main() { c = vec4(1.0); }");
    points(&mut c, 9, &[-1.0, -1.0, 1.0, -1.0, -1.0, 1.0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    let edge = pixel(&mut c, 3, 4)[0];
    assert!((1..255).contains(&edge), "{edge}");
    let shown = c.show().unwrap();
    assert_eq!(shown.pixels[(3 * 8 + 3) * 4], edge);
    // The same by hand.
    for (id, format) in [(20, RGBA8), (21, DEPTH24_STENCIL8), (22, RGBA16F)] {
        extend(&mut c, Extension::EXT_color_buffer_float);
        say(&mut c, Call::create, &[2, id]);
        say(&mut c, Call::bindRenderbuffer, &[RENDERBUFFER, id]);
        say(&mut c, Call::renderbufferStorage, &[RENDERBUFFER, format, 8, 8, 4]);
        fine(&mut c);
    }
    say(&mut c, Call::create, &[3, 30]);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 30]);
    say(&mut c, Call::framebufferRenderbuffer, &[FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, 20]);
    say(&mut c, Call::framebufferRenderbuffer, &[FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, RENDERBUFFER, 21]);
    say(&mut c, Call::clear, &[COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    send(&mut c, Call::readPixels, &[0, 0, 1, 1, RGBA, UNSIGNED_BYTE], vec![0; 4]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "it has to be brought together first");
    texture(&mut c, 23, TEXTURE_2D);
    say(&mut c, Call::texStorage, &[TEXTURE_2D, 1, RGBA8, 8, 8, 1]);
    frame(&mut c, 31, &[23]);
    say(&mut c, Call::bindFramebuffer, &[READ_FRAMEBUFFER, 30]);
    say(&mut c, Call::blitFramebuffer, &[0, 0, 8, 8, 0, 0, 8, 8, COLOR_BUFFER_BIT, NEAREST]);
    fine(&mut c);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 31]);
    assert_eq!(pixel(&mut c, 3, 4)[0], edge);
    // Floats of that kind too.
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 30]);
    say(&mut c, Call::framebufferRenderbuffer, &[FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, 22]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
}

#[test]
fn a_blit_turns_and_stretches() {
    let Some(mut c) = context() else { return };
    texture(&mut c, 20, TEXTURE_2D);
    let four: Vec<u8> = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [9, 9, 9, 255]].concat();
    send(&mut c, Call::texImage2D, &[TEXTURE_2D, 0, RGBA8, 2, 2, 0, RGBA, UNSIGNED_BYTE], four);
    frame(&mut c, 30, &[20]);
    say(&mut c, Call::bindFramebuffer, &[DRAW_FRAMEBUFFER, 0]);
    say(&mut c, Call::clear, &[COLOR_BUFFER_BIT]);
    // From left to right the other way, to the lower left quarter.
    say(&mut c, Call::blitFramebuffer, &[0, 0, 2, 2, 4, 0, 0, 4, COLOR_BUFFER_BIT, NEAREST]);
    fine(&mut c);
    say(&mut c, Call::bindFramebuffer, &[READ_FRAMEBUFFER, 0]);
    let found = [(0, 0), (3, 0), (0, 3), (3, 3), (4, 0)].map(|(x, y)| pixel(&mut c, x, y));
    assert_eq!(found, [[0, 255, 0, 255], [255, 0, 0, 255], [9, 9, 9, 255], [0, 0, 255, 255], [0; 4]]);
    // A part, as it is.
    say(&mut c, Call::bindFramebuffer, &[READ_FRAMEBUFFER, 30]);
    say(&mut c, Call::blitFramebuffer, &[1, 1, 2, 2, 7, 7, 8, 8, COLOR_BUFFER_BIT, NEAREST]);
    // More than there is: what is outside is not touched.
    say(&mut c, Call::blitFramebuffer, &[0, 0, 4, 2, 4, 4, 8, 6, COLOR_BUFFER_BIT, LINEAR]);
    fine(&mut c);
    say(&mut c, Call::bindFramebuffer, &[READ_FRAMEBUFFER, 0]);
    let found = [(7, 7), (4, 4), (7, 4)].map(|(x, y)| pixel(&mut c, x, y));
    assert_eq!(found, [[9, 9, 9, 255], [255, 0, 0, 255], [0; 4]]);
}

#[test]
fn vertices_are_written_and_drawn_again() {
    let Some(mut c) = context() else { return };
    let head = "#version 300 es\nprecision highp float;";
    super::tests::shader(&mut c, 2, VERTEX_SHADER, &format!("{head} layout(location = 0) in vec2 at; out vec2 next; void main() {{ next = at * 2.0; gl_Position = vec4(at, 0.0, 1.0); }}"));
    super::tests::shader(&mut c, 3, FRAGMENT_SHADER, &format!("{head} out vec4 c; void main() {{ c = vec4(0.0, 1.0, 0.0, 1.0); }}"));
    say(&mut c, Call::create, &[5, 1]);
    say(&mut c, Call::attachShader, &[1, 2]);
    say(&mut c, Call::attachShader, &[1, 3]);
    c.call(Call::transformFeedbackVaryings, &[1.0, SEPARATE_ATTRIBS.into(), 1.0], Data::Text("next".into()));
    say(&mut c, Call::linkProgram, &[1]);
    say(&mut c, Call::useProgram, &[1]);
    fine(&mut c);
    assert_eq!(say(&mut c, Call::getTransformFeedbackVarying, &[1, 0]), Answer::Info("next".into(), 1, FLOAT_VEC2));
    points(&mut c, 9, &[-0.5, -0.5, 0.5, -0.5, -0.5, 0.5]);
    say(&mut c, Call::create, &[0, 10]);
    say(&mut c, Call::bindBuffer, &[TRANSFORM_FEEDBACK_BUFFER, 10]);
    say(&mut c, Call::bufferData, &[TRANSFORM_FEEDBACK_BUFFER, DYNAMIC_COPY, 24]);
    say(&mut c, Call::beginTransformFeedback, &[TRIANGLES]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "there is no buffer to write into");
    say(&mut c, Call::create, &[10, 50]);
    say(&mut c, Call::bindTransformFeedback, &[TRANSFORM_FEEDBACK, 50]);
    say(&mut c, Call::bindBufferRange, &[TRANSFORM_FEEDBACK_BUFFER, 0, 10]);
    say(&mut c, Call::create, &[8, 60]);
    say(&mut c, Call::enable, &[RASTERIZER_DISCARD, 1]);
    say(&mut c, Call::beginQuery, &[TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, 60]);
    say(&mut c, Call::beginTransformFeedback, &[TRIANGLES]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "it is full");
    say(&mut c, Call::endTransformFeedback, &[]);
    say(&mut c, Call::endQuery, &[TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN]);
    assert_eq!(say(&mut c, Call::getQueryParameter, &[60, QUERY_RESULT]), Answer::Number(1.0));
    say(&mut c, Call::enable, &[RASTERIZER_DISCARD, 0]);
    let twice: Vec<u8> = [-1.0f32, -1.0, 1.0, -1.0, -1.0, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(say(&mut c, Call::getBufferSubData, &[TRANSFORM_FEEDBACK_BUFFER, 0, 24]), Answer::Bytes(twice));
    assert_eq!(pixel(&mut c, 0, 0), [0; 4], "nothing was drawn");
    // Drawn from the same buffer.
    say(&mut c, Call::bindTransformFeedback, &[TRANSFORM_FEEDBACK, 0]);
    say(&mut c, Call::bindBuffer, &[ARRAY_BUFFER, 10]);
    say(&mut c, Call::vertexAttribPointer, &[0, 2, FLOAT, 0, 0, 0]);
    say(&mut c, Call::beginQuery, &[ANY_SAMPLES_PASSED, 60]);
    assert_eq!(error(&mut c), INVALID_OPERATION, "it is of another kind");
    say(&mut c, Call::create, &[8, 61]);
    say(&mut c, Call::beginQuery, &[ANY_SAMPLES_PASSED, 61]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    say(&mut c, Call::endQuery, &[ANY_SAMPLES_PASSED]);
    say(&mut c, Call::create, &[9, 70]);
    fine(&mut c);
    assert_eq!(say(&mut c, Call::getQueryParameter, &[61, QUERY_RESULT]), Answer::Number(1.0));
    assert_eq!(say(&mut c, Call::clientWaitSync, &[70, 1, 0]), Answer::Number(ALREADY_SIGNALED.into()));
    assert_eq!(pixel(&mut c, 0, 0), [0, 255, 0, 255]);
    // Into a buffer that is read at the same time.
    say(&mut c, Call::bindBufferRange, &[TRANSFORM_FEEDBACK_BUFFER, 0, 10]);
    say(&mut c, Call::beginTransformFeedback, &[TRIANGLES]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
    say(&mut c, Call::remove, &[10, 50]);
    say(&mut c, Call::endTransformFeedback, &[]);
    fine(&mut c);
}

#[test]
fn indices_end_strips_and_bytes_are_copied() {
    let Some(mut c) = context() else { return };
    new_program(&mut c, 1, "layout(location = 0) in vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }", "out vec4 c; void main() { c = vec4(1.0); }");
    points(&mut c, 9, &[-1.0, -1.0, -0.5, -1.0, -1.0, 1.0, 0.5, -1.0, 1.0, -1.0, 1.0, 1.0]);
    for (id, kind, bytes) in [
        (10, UNSIGNED_BYTE, vec![0, 1, 2, 255, 3, 4, 5]),
        (11, UNSIGNED_SHORT, [0u16, 1, 2, 0xffff, 3, 4, 5].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()),
        (12, UNSIGNED_INT, [0u32, 1, 2, u32::MAX, 3, 4, 5].iter().flat_map(|v| v.to_le_bytes()).collect()),
    ] {
        say(&mut c, Call::create, &[0, id]);
        say(&mut c, Call::bindBuffer, &[ELEMENT_ARRAY_BUFFER, id]);
        send(&mut c, Call::bufferData, &[ELEMENT_ARRAY_BUFFER, STATIC_DRAW], bytes);
        for mode in [TRIANGLE_STRIP, TRIANGLES, TRIANGLE_FAN] {
            say(&mut c, Call::clear, &[COLOR_BUFFER_BIT]);
            say(&mut c, Call::drawElements, &[mode, 7, kind, 0, 1]);
            fine(&mut c);
            let found = [0, 3, 4, 7].map(|x| pixel(&mut c, x, 0)[0]);
            assert_eq!(found, [255, 0, 0, 255], "{mode} {kind:x}");
        }
    }
    say(&mut c, Call::bindBuffer, &[COPY_READ_BUFFER, 9]);
    say(&mut c, Call::create, &[0, 13]);
    say(&mut c, Call::bindBuffer, &[COPY_WRITE_BUFFER, 13]);
    say(&mut c, Call::bufferData, &[COPY_WRITE_BUFFER, STREAM_READ, 8]);
    say(&mut c, Call::copyBufferSubData, &[COPY_READ_BUFFER, COPY_WRITE_BUFFER, 8, 4, 4]);
    fine(&mut c);
    let half = [[0; 4], (-0.5f32).to_le_bytes()].concat();
    assert_eq!(say(&mut c, Call::getBufferSubData, &[COPY_WRITE_BUFFER, 0, 8]), Answer::Bytes(half));
    say(&mut c, Call::copyBufferSubData, &[COPY_READ_BUFFER, COPY_WRITE_BUFFER, 8, 4, 8]);
    assert_eq!(error(&mut c), INVALID_VALUE);
    // What is drawn, into a buffer.
    say(&mut c, Call::bindBuffer, &[PIXEL_PACK_BUFFER, 13]);
    say(&mut c, Call::readPixels, &[0, 0, 2, 1, RGBA, UNSIGNED_BYTE, 2, 0]);
    fine(&mut c);
    assert_eq!(say(&mut c, Call::getBufferSubData, &[PIXEL_PACK_BUFFER, 0, 4]), Answer::Bytes(vec![255; 4]));
}

#[test]
fn the_older_version_gets_more_with_extensions() {
    let Some(mut c) = context_of(Attributes { is_two: false, ..TWO }) else { return };
    texture(&mut c, 20, TEXTURE_2D);
    say(&mut c, Call::texParameter, &[TEXTURE_2D, TEXTURE_WRAP_S, CLAMP_TO_EDGE]);
    say(&mut c, Call::texImage2D, &[TEXTURE_2D, 0, RGBA, 1, 1, 0, RGBA, FLOAT]);
    assert_eq!(error(&mut c), INVALID_ENUM);
    extend(&mut c, Extension::OES_texture_float);
    extend(&mut c, Extension::WEBGL_color_buffer_float);
    let half = [0.5f32, 2.0, -1.0, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    send(&mut c, Call::texImage2D, &[TEXTURE_2D, 0, RGBA, 1, 1, 0, RGBA, FLOAT], half.clone());
    fine(&mut c);
    say(&mut c, Call::create, &[3, 30]);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 30]);
    say(&mut c, Call::framebufferTexture2D, &[FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 20, 0]);
    assert_eq!(read(&mut c, 0, 0, RGBA, FLOAT, 16), half);
    // Packed pictures: one block, all of one color.
    say(&mut c, Call::compressedTexImage, &[TEXTURE_2D, 0, 0x83f1, 4, 4, 1, 0]);
    assert_eq!(error(&mut c), INVALID_ENUM);
    extend(&mut c, Extension::WEBGL_compressed_texture_s3tc);
    send(&mut c, Call::compressedTexImage, &[TEXTURE_2D, 0, 0x83f1, 4, 4, 1, 0], vec![0; 7]);
    assert_eq!(error(&mut c), INVALID_VALUE);
    send(&mut c, Call::compressedTexImage, &[TEXTURE_2D, 0, 0x83f1, 4, 4, 1, 0], vec![0, 0xf8, 0, 0, 0, 0, 0, 0]);
    say(&mut c, Call::bindFramebuffer, &[FRAMEBUFFER, 0]);
    program(
        &mut c,
        1,
        "attribute vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }",
        "precision mediump float; uniform sampler2D s; void main() { gl_FragColor = texture2D(s, vec2(0.5)); }",
    );
    points(&mut c, 9, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 0, 0), [255, 0, 0, 255]);
    // What only the newer version has is not there.
    for call in [Call::texStorage, Call::bindBufferRange] {
        say(&mut c, call, &[TEXTURE_3D, 1, RGBA8, 1, 1, 1]);
        assert_ne!(error(&mut c), NO_ERROR, "{call:?}");
    }
}

/// Good calls, one after the other in any order, with some of their numbers changed: what they do does not matter, as long as nothing
/// panics.
#[test]
fn no_numbers_end_the_process() {
    use Call::*;
    let list = |c: Call, n: &[u32]| (c, n.iter().map(|n| f64::from(*n)).collect::<Vec<_>>(), Data::None);
    let with = |c: Call, n: &[u32], d: Vec<u8>| (c, n.iter().map(|n| f64::from(*n)).collect::<Vec<_>>(), Data::Bytes(d));
    let named = |c: Call, n: &[u32], t: &str| (c, n.iter().map(|n| f64::from(*n)).collect::<Vec<_>>(), Data::Text(t.into()));
    let head = "#version 300 es\nprecision highp float; precision highp int; precision highp sampler3D;";
    let vertex = format!("{head} layout(location = 0) in vec2 at; layout(location = 1) in uint n; out vec2 p; flat out uint k; void main() {{ p = at; k = n; gl_Position = vec4(at, 0.0, 1.0); }}");
    let fragment = format!("{head} in vec2 p; flat in uint k; uniform sampler2D s; uniform sampler3D v; layout(std140) uniform B {{ vec4 t[2]; }}; uniform vec4 free[3]; layout(location = 0) out vec4 c; layout(location = 1) out vec4 d; void main() {{ c = texture(s, p) + t[k & 1u] + free[2]; d = texture(v, p.xyx); }}");
    let targets = [ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER, UNIFORM_BUFFER, TRANSFORM_FEEDBACK_BUFFER, COPY_READ_BUFFER, COPY_WRITE_BUFFER, PIXEL_UNPACK_BUFFER, PIXEL_PACK_BUFFER];
    let mut good = vec![
        list(viewport, &[0, 0, 8, 8]),
        list(scissor, &[1, 1, 5, 5]),
        list(enable, &[SCISSOR_TEST, 1]),
        list(enable, &[DEPTH_TEST, 1]),
        list(enable, &[STENCIL_TEST, 1]),
        list(enable, &[BLEND, 1]),
        list(enable, &[CULL_FACE, 0]),
        list(enable, &[RASTERIZER_DISCARD, 0]),
        list(blendEquation, &[MAX, FUNC_ADD]),
        list(blendFunc, &[1, 0x303, 1, 0x303]),
        list(colorMask, &[1, 1, 0, 1]),
        list(clear, &[COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT]),
        list(clearBuffer, &[COLOR, 0, 0, 1, 1, 1, 1]),
        list(clearBuffer, &[DEPTH_STENCIL, 0, 3, 1, 1]),
        list(drawArrays, &[TRIANGLES, 0, 3]),
        list(drawArrays, &[TRIANGLES, 0, 3, 2]),
        list(drawArrays, &[TRIANGLE_FAN, 1, 4, 1]),
        list(drawArrays, &[POINTS, 0, 2, 1]),
        list(drawElements, &[TRIANGLES, 3, UNSIGNED_SHORT, 0, 1]),
        list(drawElements, &[TRIANGLE_STRIP, 5, UNSIGNED_BYTE, 1, 3]),
        list(drawElements, &[LINE_LOOP, 2, UNSIGNED_INT, 4, 1]),
        list(vertexAttribPointer, &[0, 2, FLOAT, 0, 0, 0]),
        list(vertexAttribPointer, &[0, 4, INT_2_10_10_10_REV, 1, 0, 0]),
        list(vertexAttribPointer, &[0, 2, SHORT, 0, 6, 2]),
        list(vertexAttribPointer, &[1, 1, UNSIGNED_BYTE, 0, 0, 0, 1]),
        list(vertexAttribArray, &[0, 1]),
        list(vertexAttribArray, &[1, 1]),
        list(vertexAttrib, &[1, 1, 1, 1, 1, 2]),
        list(vertexAttribDivisor, &[1, 1]),
        list(bindVertexArray, &[1]),
        list(bindVertexArray, &[0]),
        list(getVertexAttrib, &[1, CURRENT_VERTEX_ATTRIB]),
        list(bindBufferRange, &[UNIFORM_BUFFER, 0, 4, 0, 256]),
        list(bindBufferRange, &[TRANSFORM_FEEDBACK_BUFFER, 0, 5]),
        list(bindBufferRange, &[TRANSFORM_FEEDBACK_BUFFER, 1, 6, 4, 64]),
        list(beginTransformFeedback, &[TRIANGLES]),
        list(pauseTransformFeedback, &[1]),
        list(endTransformFeedback, &[]),
        list(bindTransformFeedback, &[TRANSFORM_FEEDBACK, 1]),
        list(beginQuery, &[ANY_SAMPLES_PASSED, 1]),
        list(endQuery, &[ANY_SAMPLES_PASSED]),
        list(getQueryParameter, &[1, QUERY_RESULT]),
        list(beginQuery, &[TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, 2]),
        list(endQuery, &[TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN]),
        list(copyBufferSubData, &[COPY_READ_BUFFER, COPY_WRITE_BUFFER, 0, 4, 8]),
        list(getBufferSubData, &[UNIFORM_BUFFER, 4, 8]),
        list(clientWaitSync, &[1, 1, 0]),
        list(activeTexture, &[TEXTURE0]),
        list(activeTexture, &[TEXTURE0 + 1]),
        list(bindTexture, &[TEXTURE_2D, 1]),
        list(bindTexture, &[TEXTURE_2D, 4]),
        list(bindTexture, &[TEXTURE_3D, 2]),
        list(bindTexture, &[TEXTURE_2D_ARRAY, 3]),
        list(bindTexture, &[TEXTURE_CUBE_MAP, 5]),
        list(texImage2D, &[TEXTURE_2D, 0, RGBA8, 4, 4, 0, RGBA, UNSIGNED_BYTE]),
        list(texImage2D, &[TEXTURE_CUBE_MAP_POSITIVE_X + 2, 1, RGB16F, 2, 2, 0, RGB, FLOAT]),
        list(texImage2D, &[TEXTURE_2D, 0, DEPTH24_STENCIL8, 4, 4, 0, DEPTH_STENCIL, UNSIGNED_INT_24_8]),
        list(texImage2D, &[TEXTURE_2D, 1, RGBA, 2, 2, 0, RGBA, UNSIGNED_BYTE, 2, 4]),
        with(texSubImage2D, &[TEXTURE_2D, 0, 1, 1, 2, 2, RGBA, UNSIGNED_BYTE], vec![3; 16]),
        with(texImage3D, &[TEXTURE_3D, 0, RG16F, 3, 2, 2, 0, RG, HALF_FLOAT], vec![1; 48]),
        with(texSubImage3D, &[TEXTURE_2D_ARRAY, 0, 0, 0, 1, 2, 2, 1, RED, UNSIGNED_BYTE], vec![3; 6]),
        list(texStorage, &[TEXTURE_2D_ARRAY, 2, R8, 4, 4, 3]),
        list(texStorage, &[TEXTURE_CUBE_MAP, 1, RGBA32UI, 4, 4, 1]),
        with(compressedTexImage, &[TEXTURE_2D, 0, 0x83f3, 8, 4, 1, 0], vec![9; 32]),
        with(compressedTexSubImage, &[TEXTURE_2D, 0, 4, 0, 0, 4, 4, 1, 0x83f3], vec![9; 16]),
        list(copyTexImage2D, &[TEXTURE_2D, 0, RGB, 1, 1, 5, 5, 0]),
        list(copyTexSubImage2D, &[TEXTURE_2D, 0, 1, 1, 0, 0, 2, 2]),
        list(copyTexSubImage3D, &[TEXTURE_3D, 0, 0, 0, 1, 0, 0, 2, 2]),
        list(generateMipmap, &[TEXTURE_2D]),
        list(generateMipmap, &[TEXTURE_2D_ARRAY]),
        list(texParameter, &[TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST]),
        list(texParameter, &[TEXTURE_2D, TEXTURE_BASE_LEVEL, 1]),
        list(texParameter, &[TEXTURE_2D, TEXTURE_BASE_LEVEL, 0]),
        list(texParameter, &[TEXTURE_3D, TEXTURE_MAX_LEVEL, 1]),
        list(texParameter, &[TEXTURE_3D, TEXTURE_MIN_FILTER, LINEAR]),
        list(bindSampler, &[1, 1]),
        list(samplerParameter, &[1, TEXTURE_MIN_LOD, 1]),
        list(pixelStorei, &[UNPACK_ROW_LENGTH, 0]),
        list(pixelStorei, &[UNPACK_SKIP_PIXELS, 0]),
        list(pixelStorei, &[PACK_ROW_LENGTH, 0]),
        list(bindFramebuffer, &[FRAMEBUFFER, 0]),
        list(bindFramebuffer, &[FRAMEBUFFER, 1]),
        list(bindFramebuffer, &[DRAW_FRAMEBUFFER, 2]),
        list(bindFramebuffer, &[READ_FRAMEBUFFER, 1]),
        list(framebufferTexture2D, &[FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 4, 0]),
        list(framebufferTexture2D, &[FRAMEBUFFER, COLOR_ATTACHMENT0 + 1, TEXTURE_CUBE_MAP_POSITIVE_X + 1, 5, 0]),
        list(framebufferTextureLayer, &[FRAMEBUFFER, COLOR_ATTACHMENT0, 3, 0, 1]),
        list(framebufferRenderbuffer, &[FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, RENDERBUFFER, 1]),
        list(framebufferRenderbuffer, &[FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, 2]),
        list(bindRenderbuffer, &[RENDERBUFFER, 1]),
        list(bindRenderbuffer, &[RENDERBUFFER, 2]),
        list(renderbufferStorage, &[RENDERBUFFER, DEPTH24_STENCIL8, 4, 4, 4]),
        list(renderbufferStorage, &[RENDERBUFFER, RGBA8, 4, 4, 4]),
        list(renderbufferStorage, &[RENDERBUFFER, RGBA8, 4, 4]),
        list(drawBuffers, &[COLOR_ATTACHMENT0, COLOR_ATTACHMENT0 + 1]),
        list(drawBuffers, &[COLOR_ATTACHMENT0]),
        list(readBuffer, &[COLOR_ATTACHMENT0]),
        list(blitFramebuffer, &[0, 0, 4, 4, 0, 0, 8, 8, COLOR_BUFFER_BIT, LINEAR]),
        list(blitFramebuffer, &[0, 0, 4, 4, 0, 0, 4, 4, COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT, NEAREST]),
        list(blitFramebuffer, &[1, 1, 3, 3, 4, 4, 2, 2, COLOR_BUFFER_BIT, NEAREST]),
        with(readPixels, &[0, 0, 2, 2, RGBA, UNSIGNED_BYTE], vec![0; 16]),
        list(readPixels, &[0, 0, 2, 2, RGBA, UNSIGNED_BYTE, 2, 0]),
        list(getFramebufferAttachmentParameter, &[FRAMEBUFFER, COLOR_ATTACHMENT0, FRAMEBUFFER_ATTACHMENT_RED_SIZE]),
        list(getInternalformatParameter, &[RENDERBUFFER, RGBA8, SAMPLES]),
        list(getParameter, &[DRAW_BUFFER0]),
        list(getParameter, &[SAMPLES]),
        list(uniform, &[1, 2, 0, 1, 4, 1, 1, 1, 1]),
        with(uniform, &[1, 2, 0, 1, 4], vec![0; 48]),
        list(uniform, &[1, 0, 1, 1, 1, 0]),
        list(uniform, &[1, 1, 1, 1, 1, 1]),
        list(uniformBlockBinding, &[1, 0, 0]),
        with(getActiveUniforms, &[1, UNIFORM_OFFSET], vec![2, 0, 0, 0]),
        list(getActiveUniformBlockParameter, &[1, 0, UNIFORM_BLOCK_DATA_SIZE]),
        named(getUniformIndices, &[1], "t\nfree[0]"),
        named(getUniformLocation, &[1], "free[1]"),
        named(transformFeedbackVaryings, &[1, SEPARATE_ATTRIBS, 1], "p\nk"),
        list(linkProgram, &[1]),
        list(useProgram, &[1]),
    ];
    for (i, target) in targets.iter().enumerate() {
        good.push(list(bindBuffer, &[*target, i as u32 + 1]));
        good.push(with(bufferData, &[*target, STATIC_DRAW], (0..=255).chain(0..=255).collect()));
        good.push(with(bufferSubData, &[*target, 8], vec![1; 8]));
        good.push(list(bindBuffer, &[*target, 0]));
    }
    for kind in [6, 7, 8, 9, 10] {
        good.push(list(create, &[kind, 1]));
        good.push(list(remove, &[kind, 1]));
    }
    for id in 1..9 {
        good.push(list(create, &[id % 4, id]));
    }
    let odd = [f64::NAN, -1.0, 0.0, 1.0, 2.0, 3.0, 7.0, 255.0, 1025.0, 8192.0, 4294967295.0, -2147483648.0, 1e300, f64::INFINITY];
    let new = |is_two: bool| {
        let mut c = context_of(Attributes { is_two, smooth: is_two, ..TWO })?;
        (0..EXTENSIONS.len() as u32).for_each(|e| drop(say(&mut c, extend, &[e])));
        for kind in [0, 1, 2, 3, 6, 7, 8, 9, 10] {
            (1..9).for_each(|id| drop(say(&mut c, create, &[kind, id])));
        }
        say(&mut c, create, &[5, 1]);
        for (id, kind, text) in [(2, VERTEX_SHADER, &vertex), (3, FRAGMENT_SHADER, &fragment)] {
            say(&mut c, create, &[4, id, kind]);
            c.call(shaderSource, &[f64::from(id)], Data::Text(text.clone()));
            say(&mut c, compileShader, &[id]);
            say(&mut c, attachShader, &[1, id]);
        }
        // What most calls need is there from the beginning.
        for (call, numbers, data) in &good {
            if matches!(call, bindBuffer | bufferData | bindBufferRange | vertexAttribPointer | vertexAttribArray | linkProgram | useProgram | transformFeedbackVaryings) {
                c.call(*call, numbers, data.clone());
            }
        }
        while error(&mut c) != NO_ERROR {}
        Some(c)
    };
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) as usize % n
    };
    for is_two in [true, false] {
        let Some(mut c) = new(is_two) else { return };
        let mut done = std::collections::BTreeMap::new();
        for round in 0..30_000 {
            let (call, numbers, data) = &good[next(good.len())];
            let (mut numbers, mut data) = (numbers.clone(), data.clone());
            for _ in 0..[0, 0, 0, 1, 1, 2][next(6)] {
                let other = &good[next(good.len())];
                match (next(8), numbers.is_empty()) {
                    (0, _) => numbers.truncate(next(numbers.len() + 1)),
                    (1, _) => numbers.push(next(9) as f64),
                    (2, _) => data = other.2.clone(),
                    (_, true) => {}
                    (3 | 4, _) => {
                        let at = next(numbers.len());
                        numbers[at] = other.1.first().copied().unwrap_or(1.0);
                    }
                    (5, _) => {
                        let at = next(numbers.len());
                        numbers[at] = next(9) as f64;
                    }
                    _ => {
                        let at = next(numbers.len());
                        numbers[at] = odd[next(odd.len())];
                    }
                }
            }
            c.call(*call, &numbers, data);
            if error(&mut c) == NO_ERROR {
                *done.entry(format!("{call:?}")).or_insert(0u32) += 1;
            }
            while error(&mut c) != NO_ERROR && !c.is_lost() {}
            if c.is_lost() || round % 3000 == 2999 {
                c = new(is_two).unwrap();
            }
        }
        if is_two {
            let missing: Vec<String> = good.iter().map(|g| format!("{:?}", g.0)).filter(|n| !done.contains_key(n)).collect();
            assert!(missing.is_empty(), "never without an error: {missing:?}");
        }
    }
}

#[test]
fn internal_clears_do_not_pass_visibility_queries() {
    let Some(mut c) = context() else { return };
    say(&mut c, Call::create, &[8, 1]);
    say(&mut c, Call::beginQuery, &[ANY_SAMPLES_PASSED, 1]);
    say(&mut c, Call::enable, &[SCISSOR_TEST, 1]);
    say(&mut c, Call::scissor, &[0, 0, 1, 1]);
    say(&mut c, Call::clear, &[COLOR_BUFFER_BIT]);
    say(&mut c, Call::endQuery, &[ANY_SAMPLES_PASSED]);
    assert_eq!(say(&mut c, Call::getQueryParameter, &[1, QUERY_RESULT]), Answer::Number(0.0));
    fine(&mut c);
}

#[test]
fn current_values_survive_vertex_array_changes() {
    let Some(mut c) = context() else { return };
    say(&mut c, Call::create, &[6, 40]);
    for (array, value) in [(40, 4), (0, 7)] {
        say(&mut c, Call::vertexAttrib, &[2, value, 1, 2, 3, 2]);
        say(&mut c, Call::bindVertexArray, &[array]);
        assert_eq!(say(&mut c, Call::getVertexAttrib, &[2, CURRENT_VERTEX_ATTRIB]), Answer::Numbers(vec![2.0, value.into(), 1.0, 2.0, 3.0]));
    }
    fine(&mut c);
}

#[test]
fn pack_skip_and_width_must_fit_the_row() {
    let Some(mut c) = context() else { return };
    say(&mut c, Call::pixelStorei, &[PACK_ROW_LENGTH, 2]);
    say(&mut c, Call::pixelStorei, &[PACK_SKIP_PIXELS, 1]);
    send(&mut c, Call::readPixels, &[0, 0, 2, 2, RGBA, UNSIGNED_BYTE], vec![0; 32]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
}

#[test]
fn packed_buffer_upload_keeps_only_the_requested_block() {
    let Some(mut c) = context() else { return };
    extend(&mut c, Extension::WEBGL_compressed_texture_s3tc);
    texture(&mut c, 20, TEXTURE_2D);
    say(&mut c, Call::create, &[0, 9]);
    say(&mut c, Call::bindBuffer, &[PIXEL_UNPACK_BUFFER, 9]);
    send(&mut c, Call::bufferData, &[PIXEL_UNPACK_BUFFER, STATIC_DRAW], vec![0; 65536]);
    say(&mut c, Call::compressedTexImage, &[TEXTURE_2D, 0, 0x83f1, 4, 4, 1, 0, 2, 8]);
    fine(&mut c);
    assert_eq!(c.waiting.get(), 8);
}

fn source_with_depth(c: &mut Context, format: u32) {
    texture(c, 20, TEXTURE_2D);
    say(c, Call::texStorage, &[TEXTURE_2D, 1, RGBA8, 8, 8, 1]);
    frame(c, 30, &[20]);
    say(c, Call::create, &[2, 21]);
    say(c, Call::bindRenderbuffer, &[RENDERBUFFER, 21]);
    say(c, Call::renderbufferStorage, &[RENDERBUFFER, format, 8, 8, 0]);
    say(c, Call::framebufferRenderbuffer, &[FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, RENDERBUFFER, 21]);
    say(c, Call::clearColor, &[1, 0, 0, 1]);
    say(c, Call::clearDepth, &[0]);
    say(c, Call::clearStencil, &[7]);
    say(c, Call::clear, &[COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT]);
    say(c, Call::bindFramebuffer, &[DRAW_FRAMEBUFFER, 0]);
    fine(c);
}

#[test]
fn a_depth_format_error_leaves_color_untouched() {
    let Some(mut c) = context() else { return };
    source_with_depth(&mut c, DEPTH32F_STENCIL8);
    say(&mut c, Call::blitFramebuffer, &[0, 0, 8, 8, 0, 0, 8, 8, COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT, NEAREST]);
    assert_eq!(error(&mut c), INVALID_OPERATION);
    say(&mut c, Call::bindFramebuffer, &[READ_FRAMEBUFFER, 0]);
    assert_eq!(pixel(&mut c, 0, 0), [0; 4]);
}

#[test]
fn partial_blits_preserve_the_other_aspect_and_obey_scissor() {
    for bit in [DEPTH_BUFFER_BIT, STENCIL_BUFFER_BIT] {
        let Some(mut c) = context() else { return };
        source_with_depth(&mut c, DEPTH24_STENCIL8);
        say(&mut c, Call::enable, &[SCISSOR_TEST, 1]);
        say(&mut c, Call::scissor, &[1, 1, 2, 2]);
        say(&mut c, Call::blitFramebuffer, &[0, 0, 4, 4, 0, 0, 8, 8, bit, NEAREST]);
        say(&mut c, Call::enable, &[SCISSOR_TEST, 0]);
        say(&mut c, Call::bindFramebuffer, &[READ_FRAMEBUFFER, 0]);
        new_program(&mut c, 1, ALL, "out vec4 c; void main() { c = vec4(1.0); }");
        say(&mut c, Call::enable, &[DEPTH_TEST, 1]);
        say(&mut c, Call::enable, &[STENCIL_TEST, 1]);
        let (func, reference) = if bit == DEPTH_BUFFER_BIT { (GREATER, 0) } else { (LESS, 7) };
        say(&mut c, Call::depthFunc, &[func]);
        say(&mut c, Call::stencilFunc, &[FRONT_AND_BACK, EQUAL, reference, 255]);
        say(&mut c, Call::drawArrays, &[TRIANGLES, 0, 3]);
        fine(&mut c);
        assert_eq!(pixel(&mut c, 1, 1), [255; 4]);
        assert_eq!(pixel(&mut c, 0, 0), [0; 4]);
    }
}

#[test]
fn subimages_flip_across_strips_with_no_waiting_space() {
    let Some(mut c) = context() else { return };
    texture(&mut c, 20, TEXTURE_2D);
    say(&mut c, Call::texStorage, &[TEXTURE_2D, 1, RGBA8, 1024, 1025, 1]);
    frame(&mut c, 30, &[20]);
    c.waiting.set(objects::MOST_WAITING);
    say(&mut c, Call::pixelStorei, &[UNPACK_FLIP_Y, 1]);
    let mut bytes = vec![0; 4096 * 1025];
    bytes[..4].copy_from_slice(&[1, 2, 3, 255]);
    bytes[4096..4100].copy_from_slice(&[4, 5, 6, 255]);
    send(&mut c, Call::texSubImage2D, &[TEXTURE_2D, 0, 0, 0, 1024, 1025, RGBA, UNSIGNED_BYTE], bytes);
    fine(&mut c);
    assert_eq!(pixel(&mut c, 0, 1023), [4, 5, 6, 255]);
    assert_eq!(pixel(&mut c, 0, 1024), [1, 2, 3, 255]);
}

#[test]
fn compressed_subimage_borrows_a_block_with_no_waiting_space() {
    let Some(mut c) = context() else { return };
    extend(&mut c, Extension::WEBGL_compressed_texture_s3tc);
    texture(&mut c, 20, TEXTURE_2D);
    say(&mut c, Call::texStorage, &[TEXTURE_2D, 1, 0x83f1, 4, 4, 1]);
    say(&mut c, Call::create, &[0, 9]);
    say(&mut c, Call::bindBuffer, &[PIXEL_UNPACK_BUFFER, 9]);
    send(&mut c, Call::bufferData, &[PIXEL_UNPACK_BUFFER, STATIC_DRAW], vec![7; 32]);
    fine(&mut c);
    c.waiting.set(objects::MOST_WAITING);
    say(&mut c, Call::compressedTexSubImage, &[TEXTURE_2D, 0, 0, 0, 0, 4, 4, 1, 0x83f1, 2, 8]);
    fine(&mut c);
}
