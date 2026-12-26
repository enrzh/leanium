//! Tests of the translator.

use super::*;

const VERTEX: &str = "attribute vec2 at; varying vec2 v; uniform mat4 m[2]; void main() { v = at; gl_Position = m[1] * vec4(at, 0.0, 1.0); }";
const FRAGMENT: &str = "precision mediump float; varying vec2 v; uniform sampler2D t; void main() { gl_FragColor = texture2D(t, v); }";

/// With the stack that the translator wants, which the threads of tests do not have.
fn run(stage: Stage, source: &str) -> Result<Shader, String> {
    std::thread::scope(|s| {
        let work = std::thread::Builder::new().stack_size(16 << 20).spawn_scoped(s, || translate(stage, source, &[]));
        work.unwrap().join().unwrap()
    })
}

fn vertex(source: &str) -> Result<Shader, String> {
    run(Stage::Vertex, source)
}

fn fragment(source: &str) -> Result<Shader, String> {
    run(Stage::Fragment, source)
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
    assert_eq!(linked.registers(), [8, 1]);
    assert_eq!(*linked.samplers(), [vec![], vec![false]]);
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

/// What a fragment shader becomes, linked with a vertex shader that has nothing.
fn text(source: &str) -> String {
    let vertex = vertex("void main() { gl_Position = vec4(0.0); }").unwrap();
    link(&vertex, &fragment(&format!("precision mediump float;\n{source}")).unwrap(), &|_| None).unwrap().source().to_owned()
}

/// How often the function of the shader that was the `n`th is called, apart from where it is made.
fn calls(text: &str, n: u32) -> usize {
    let own = text.split_once("namespace fx").unwrap().1.split_once("\nstruct Out").unwrap().0;
    own.matches(&format!("f{n}(")).count() - 1
}

#[test]
fn a_call_is_there_once() {
    // The index of a structure with many registers.
    let t = text("struct S { vec4 a[200]; }; uniform S s[4]; int f() { return 1; }
        void main() { S x = s[f()]; gl_FragColor = x.a[0]; }");
    assert_eq!(calls(&t, 0), 1, "{t}");
    // The parts of a value.
    let t = text("vec2 f() { return vec2(1.0); } void main() { gl_FragColor = vec4(mat2(f(), f())); gl_FragColor.x = float(vec4(mat2(f(), f()))); }");
    assert_eq!(calls(&t, 0), 4, "{t}");
    let t = text("mat2 f() { return mat2(1.0); } void main() { mat3 m = mat3(f()); gl_FragColor = vec4(m[0], 1.0); }");
    assert_eq!(calls(&t, 0), 1, "{t}");
    let t = text("vec4 f() { return vec4(1.0); } uniform sampler2D s; void main() { gl_FragColor = texture2DProj(s, f()); }");
    assert_eq!(calls(&t, 0), 1, "{t}");
    // What is changed.
    for change in ["a[f()] += 1.0", "a[f()]++", "--a[f()]", "a[f()] *= a[1]", "g(a[f()])"] {
        let t = text(&format!("int f() {{ return 1; }} void g(inout float x) {{ x = 1.0; }} void main() {{ float a[3]; a[0] = 0.0; {change}; }}"));
        assert_eq!(calls(&t, 0), 1, "{change}: {t}");
    }
}

#[test]
fn the_result_does_not_grow_with_what_is_indexed() {
    // Each function has the one before in the index of a structure with many registers.
    let nested = |registers: u32| {
        let mut source = format!("struct S {{ vec4 a[{registers}]; }}; uniform S s[4]; int f0() {{ return 1; }}\n");
        for i in 1..12 {
            source += &format!("int f{i}() {{ return int(s[f{0}()].a[f{0}()].x); }}\n", i - 1);
        }
        text(&(source + "void main() { gl_FragColor = vec4(float(f3())); }")).len()
    };
    assert!(nested(255) < nested(2) + 200, "{} {}", nested(255), nested(2));
    // The same uniform many times.
    let mut body = String::new();
    for _ in 0..100 {
        body += "gl_FragColor += s[1].a[int(gl_FragCoord.x)];";
    }
    let many = text(&format!("struct S {{ vec4 a[255]; }}; uniform S s[4]; void main() {{ {body} }}"));
    assert!(many.len() < 96 << 10, "{}", many.len());
}

#[test]
fn a_shader_cannot_become_too_long() {
    // Every constructor of a large matrix has some words and a long result.
    let mut code = String::from("mat2 m = mat2(1.0);");
    for _ in 0..30_000 {
        code += "mat4(m);";
    }
    refuses(&code, "too long");
    // One expression that is as long as it can be.
    refuses(&format!("float a = u{};", "+u".repeat(20_000)), "too long");
}

#[test]
fn the_index_of_a_loop_stays_an_int() {
    refuses("float a[4]; for (int i = 0; i != 2147483645; i += 2147483647) a[i] = 1.0;", "further than an int");
    refuses("for (int i = 0; i >= 0; i++) {}", "");
    let t = text("void main() { float a[4]; for (int i = 3; i >= 0; i--) a[i] = 1.0; gl_FragColor = vec4(a[0]); }");
    assert!(t.contains("= add("), "{t}");
    // Every index that is not known goes through the one function that holds it.
    assert!(t.contains("= at("), "{t}");
}

#[test]
fn variables_have_a_limit() {
    refuses("float a[4096]; float b[4096]; float c[4096]; float d[4096]; float e[4096];", "too large");
    let s = "precision mediump float; struct S { vec4 a[4096]; vec4 b[4096]; }; void main() { }";
    assert!(fragment(s).unwrap_err().contains("too large"));
    let s = "precision mediump float; struct S { vec4 a[1000]; }; struct T { S a[1000]; }; void main() { }";
    assert!(fragment(s).unwrap_err().contains("too large"));
    // Those that are cleared again and again are work.
    let s = "precision mediump float; void f() { vec4 a[2000]; } void main() { for (int i = 0; i < 100000; i++) f(); }";
    assert!(fragment(s).unwrap_err().contains("too much work"));
    // What programs do have.
    vertex("uniform mat4 bones[64]; attribute vec4 at; void main() { mat4 m = bones[int(at.w)]; gl_Position = m * at; }").unwrap();
}

#[test]
fn floats_need_a_precision() {
    let ok = |s: &str| assert!(fragment(s).is_ok(), "{s}: {:?}", fragment(s).err());
    let no = |s: &str| assert!(fragment(s).unwrap_err().contains("precision"), "{s}");
    ok("void main() { gl_FragColor = vec4(1.0); }");
    ok("varying highp vec2 v; void main() { lowp float a = v.x; }");
    ok("precision highp float; varying vec2 v; void main() { }");
    ok("void main() { precision lowp float; float a; }");
    no("varying vec2 v; void main() { }");
    no("void main() { { precision lowp float; } float a; }");
    no("precision mediump int; float f() { return 1.0; } void main() { }");
    no("struct S { vec2 a; }; void main() { }");
    vertex("varying vec2 v; void main() { v = vec2(0.0); }").unwrap();
}

#[test]
fn work_is_counted() {
    let plain = fragment("void main() { gl_FragColor = vec4(1.0); }").unwrap().work;
    let looped = fragment("void main() { for (int i = 0; i < 1000; i++) gl_FragColor += vec4(1.0); }").unwrap().work;
    assert!(plain > 0 && looped > 1000 * 5, "{plain} {looped}");
}
