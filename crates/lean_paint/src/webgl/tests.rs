//! Tests of the translator, and of the context where there is a graphics processor.

use super::*;

const VERTEX: &str = "attribute vec2 at; varying vec2 v; uniform mat4 m[2]; void main() { v = at; gl_Position = m[1] * vec4(at, 0.0, 1.0); }";
const FRAGMENT: &str = "precision mediump float; varying vec2 v; uniform sampler2D t; void main() { gl_FragColor = texture2D(t, v); }";

fn vertex(source: &str) -> Result<Shader, String> {
    translate(Stage::Vertex, source, &[])
}

fn fragment(source: &str) -> Result<Shader, String> {
    translate(Stage::Fragment, source, &[])
}

/// A fragment shader with these statements must be refused, with this in the log.
fn refuses(code: &str, why: &str) {
    let log = fragment(&format!("precision mediump float;\nuniform float u;\nvoid main() {{\n{code}\n}}")).expect_err(code);
    assert!(log.starts_with("ERROR: 0:"), "{log}");
    assert!(log.contains(why), "{code}: {log}");
}

#[test]
fn a_program_has_its_inputs() {
    let linked = link(&vertex(VERTEX).unwrap(), &fragment(FRAGMENT).unwrap(), &|name| (name == "at").then_some(3)).unwrap();
    assert_eq!(linked.attributes.len(), 1);
    assert_eq!((&*linked.attributes[0].name, linked.attributes[0].location), ("at", 3));
    let names: Vec<_> = linked.uniforms.iter().map(|u| (u.name.as_str(), u.ty.array)).collect();
    assert_eq!(names, [("m", 2), ("t", 0)]);
    assert_eq!(linked.registers, [8, 1]);
    assert_eq!(linked.samplers, [vec![], vec![false]]);
}

#[test]
fn faults_have_a_line() {
    let log = fragment("precision mediump float;\nvoid main() {\n  gl_FragColor = nothing;\n}").unwrap_err();
    assert!(log.starts_with("ERROR: 0:3:"), "{log}");
    assert!(log.contains("nothing"), "{log}");
}

#[test]
fn what_is_no_glsl_is_refused() {
    refuses("float a = 1;", "");
    refuses("vec3 a = vec2(1.0);", "");
    refuses("while (true) {}", "");
    refuses("do {} while (true);", "");
    refuses("int a = 1.0;", "");
    refuses("u = 1.0;", "");
    refuses("float a[2]; a[2] = 1.0;", "");
    assert!(fragment("void main() { float a; }").is_err(), "a precision is needed");
    assert!(fragment("precision mediump float; float f(); float g() { return f(); } float f() { return g(); } void main() { f(); }").is_err());
    assert!(fragment("").is_err());
    assert!(fragment(&"(".repeat(100_000)).is_err());
}

#[test]
fn varyings_must_fit() {
    let v = vertex("varying vec3 v; void main() { v = vec3(1.0); gl_Position = vec4(1.0); }").unwrap();
    assert!(link(&v, &fragment(FRAGMENT).unwrap(), &|_| None).unwrap_err().contains("'v'"));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod drawing {
    use super::super::names::*;
    use super::*;

    const ALL: Attributes = Attributes { alpha: true, depth: true, stencil: true, premultiplied: true, preserve: false };

    /// `None` where there is no graphics processor, as on some machines that only build.
    fn context() -> Option<Context> {
        let made = Context::new(8, 8, ALL);
        if made.is_none() {
            eprintln!("there is no graphics processor: nothing was tested");
        }
        made
    }

    fn say(c: &mut Context, call: Call, numbers: &[u32]) -> Answer {
        let numbers: Vec<f64> = numbers.iter().map(|n| f64::from(*n)).collect();
        c.call(call, &numbers, Data::None)
    }

    fn error(c: &mut Context) -> u32 {
        match c.call(Call::getError, &[], Data::None) {
            Answer::Number(n) => n as u32,
            other => panic!("{other:?}"),
        }
    }

    fn shader(c: &mut Context, id: u32, kind: u32, source: &str) {
        say(c, Call::create, &[4, id, kind]);
        c.call(Call::shaderSource, &[f64::from(id)], Data::Text(source.into()));
        say(c, Call::compileShader, &[id]);
        assert_eq!(say(c, Call::getShaderParameter, &[id, COMPILE_STATUS]), Answer::Bool(true), "{:?}", say(c, Call::getShaderInfoLog, &[id]));
    }

    /// Makes a program with the number `id` and uses it.
    fn program(c: &mut Context, id: u32, vertex: &str, fragment: &str) {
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

    fn floats(v: &[f32]) -> Data {
        Data::Bytes(v.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    /// Fills the bound `ARRAY_BUFFER` with points and has attribute 0 read them.
    fn points(c: &mut Context, id: u32, v: &[f32]) {
        say(c, Call::create, &[0, id]);
        say(c, Call::bindBuffer, &[ARRAY_BUFFER, id]);
        c.call(Call::bufferData, &[ARRAY_BUFFER.into(), STATIC_DRAW.into(), 0.0], floats(v));
        say(c, Call::vertexAttribPointer, &[0, 2, FLOAT, 0, 0, 0]);
        say(c, Call::vertexAttribArray, &[0, 1]);
        assert_eq!(error(c), NO_ERROR);
    }

    fn pixel(c: &mut Context, x: u32, y: u32) -> [u8; 4] {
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
        assert_eq!(shown.pixels[(8 + 1) * 4..][..4], [255, 0, 0, 255], "the left edge");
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
}
