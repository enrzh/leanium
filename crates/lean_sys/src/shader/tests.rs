//! Tests of the translator.

use super::glsl::own_calls;
use super::*;

const VERTEX: &str = "attribute vec2 at; varying vec2 v; uniform mat4 m[2]; void main() { v = at; gl_Position = m[1] * vec4(at, 0.0, 1.0); }";
const FRAGMENT: &str = "precision mediump float; varying vec2 v; uniform sampler2D t; void main() { gl_FragColor = texture2D(t, v); }";

/// With the stack that the translator wants, which the threads of tests do not have.
fn run(stage: Stage, source: &str) -> Result<Shader, String> {
    std::thread::scope(|s| {
        let work = std::thread::Builder::new().stack_size(16 << 20).spawn_scoped(s, || translate(stage, source, &[], 300));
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
    let linked = link(&vertex(VERTEX).unwrap(), &fragment(FRAGMENT).unwrap(), &|name| (name == "at").then_some(3), Wanted::default()).unwrap();
    assert_eq!(linked.attributes.len(), 1);
    assert_eq!((&*linked.attributes[0].name, linked.attributes[0].location), ("at", 3));
    let names: Vec<_> = linked.uniforms.iter().map(|u| (u.name.as_str(), u.ty.array)).collect();
    assert_eq!(names, [("m", 2), ("t", 0)]);
    assert_eq!(linked.registers(), [8, 1]);
    assert_eq!(*linked.samplers(), [vec![], vec![Sampler::FLAT]]);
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
    assert!(link(&v, &fragment(FRAGMENT).unwrap(), &|_| None, Wanted::default()).unwrap_err().contains("'v'"));
}

/// What a fragment shader becomes, linked with a vertex shader that has nothing.
fn text(source: &str) -> String {
    let vertex = vertex("void main() { gl_Position = vec4(0.0); }").unwrap();
    link(&vertex, &fragment(&format!("precision mediump float;\n{source}")).unwrap(), &|_| None, Wanted::default()).unwrap().source().to_owned()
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

/// Both stages of a program with the same functions before the code, each with a call in it.
fn both(code: &str) -> [String; 2] {
    let before = "precision highp float; int n; uniform sampler2D s; uniform sampler2D ss[2]; uniform samplerCube c;
        int f0() { n++; return n; } float f1() { n++; return 0.5; } vec2 f2() { n++; return vec2(0.5); } vec3 f3() { n++; return vec3(0.5); }
        vec4 f4() { n++; return vec4(0.5); } mat2 f5() { n++; return mat2(1.0); } mat3 f6() { n++; return mat3(1.0); } mat4 f7() { n++; return mat4(1.0); }
        ivec2 f8() { n++; return ivec2(1); } bvec3 f9() { n++; return bvec3(true); } bool f10() { n++; return true; }";
    [("gl_Position", Stage::Vertex), ("gl_FragColor", Stage::Fragment)].map(|(out, stage)| {
        let made = run(stage, &format!("{before} void main() {{ n = 0; {code}; {out} = vec4(float(n)); }}")).unwrap_or_else(|e| panic!("{code}: {e}"));
        made.members
    })
}

/// Every function that the language has, with a call and with a change in each argument.
#[test]
fn whatever_is_in_an_argument_is_there_once() {
    // The type of a result does not matter: it is thrown away.
    let mut all: Vec<String> = Vec::new();
    for name in ["radians", "degrees", "sin", "cos", "tan", "asin", "acos", "atan", "exp", "log", "exp2", "log2", "sqrt", "inversesqrt", "abs", "sign", "floor",
        "ceil", "fract", "normalize", "length"] {
        all.extend((1..5).map(|t| format!("{name}(f{t}())")));
    }
    for name in ["atan", "pow", "distance", "dot", "reflect", "mod", "min", "max", "step"] {
        all.extend((1..5).map(|t| format!("{name}(f{t}(), f{t}())")));
    }
    for name in ["mod", "min", "max"] {
        all.extend((2..5).map(|t| format!("{name}(f{t}(), f1())")));
    }
    for name in ["clamp", "mix", "smoothstep", "faceforward"] {
        all.extend((1..5).map(|t| format!("{name}(f{t}(), f{t}(), f{t}())")));
    }
    for t in 1..5 {
        all.push(format!("clamp(f{t}(), f1(), f1())"));
        all.push(format!("mix(f{t}(), f{t}(), f1())"));
        all.push(format!("refract(f{t}(), f{t}(), f1())"));
        all.push(format!("step(f1(), f{t}())"));
        all.push(format!("smoothstep(f1(), f1(), f{t}())"));
    }
    all.extend((5..8).map(|t| format!("matrixCompMult(f{t}(), f{t}())")));
    all.extend(["lessThan", "lessThanEqual", "greaterThan", "greaterThanEqual", "equal", "notEqual"].iter().flat_map(|name| {
        [format!("{name}(f2(), f2())"), format!("{name}(f8(), f8())")]
    }));
    let more = "cross(f3(), f3());equal(f9(), f9());any(f9());all(f9());not(f9());
        texture2D((f0(), s), f2());texture2D(ss[f0()], f2());texture2DProj((f0(), s), f3());texture2DProj(ss[f0()], f4());textureCube((f0(), c), f3());
        -f4();+f4();!f10();f0() + f0();f4() * f1();f7() * f4();f4() * f7();f7() / f1();f1() - f7();f5() == f5();f3() != f3();f8() == f8();f10() ^^ f10();f10() && f10();
        f10() ? f4() : f4();(f1(), f2(), f3());f4().wzyx;f4()[f0()];f7()[f0()][f0()];
        float(f7());int(f4());bool(f1());vec2(f4());vec3(f1());vec3(f2(), f1());vec3(f1(), f4());vec4(f5());vec4(f1(), f7());ivec2(f4());bvec3(f4());
        mat2(f7());mat3(f5());mat4(f1());mat4(f6());mat2(f2(), f2());mat2(f4());mat2(f1(), f3());mat3(f4(), f4(), f1())";
    all.extend(more.split(';').map(|s| s.trim().to_owned()));
    for code in &all {
        let wanted = code.matches("()").count();
        for text in both(code) {
            assert_eq!(own_calls(&text) - 11 - 1, wanted, "{code}: {text}");
        }
        // Changes are no calls, so nothing else would notice them.
        let mut changed = code.clone();
        for (t, by) in [(10, "(n--, true)"), (0, "n--"), (1, "(n--, 0.5)"), (2, "(n--, vec2(0.5))"), (3, "(n--, vec3(0.5))"), (4, "(n--, vec4(0.5))"),
            (5, "(n--, mat2(1.0))"), (6, "(n--, mat3(1.0))"), (7, "(n--, mat4(1.0))"), (8, "(n--, ivec2(1))"), (9, "(n--, bvec3(true))")] {
            changed = changed.replace(&format!("f{t}()"), by);
        }
        for text in both(&changed) {
            assert_eq!(text.matches("sub(").count(), wanted, "{changed}: {text}");
        }
    }
    // Those of one stage only.
    let texts = "texture2D((f(), s), p(), b());texture2DProj((f(), s), vec3(p(), 1.0), b());textureCube((f(), c), vec3(p(), 1.0), b());dFdx(p());dFdy(p());fwidth(p())";
    for code in texts.split(';') {
        let source = format!("#extension GL_OES_standard_derivatives : enable\nprecision highp float; uniform sampler2D s; uniform samplerCube c;
            float f() {{ return 1.0; }} vec2 p() {{ return vec2(1.0); }} float b() {{ return 1.0; }} void main() {{ {code}; }}");
        let text = std::thread::scope(|s| {
            let work = std::thread::Builder::new().stack_size(16 << 20).spawn_scoped(s, || translate(Stage::Fragment, &source, &["GL_OES_standard_derivatives"], 100));
            work.unwrap().join().unwrap().unwrap().members
        });
        assert_eq!(own_calls(&text) - 4, code.matches("()").count(), "{code}: {text}");
    }
    for name in ["texture2DLod((f(), s), p(), l())", "texture2DProjLod((f(), s), vec3(p(), 1.0), l())", "textureCubeLod((f(), c), vec3(p(), 1.0), l())"] {
        let text = vertex(&format!("uniform sampler2D s; uniform samplerCube c; float f() {{ return 1.0; }} vec2 p() {{ return vec2(1.0); }}
            float l() {{ return 1.0; }} void main() {{ {name}; }}")).unwrap().members;
        assert_eq!(own_calls(&text) - 4, 3, "{name}: {text}");
    }
}

/// The shader of review 16: each function has the one before in a sampler.
#[test]
fn calls_in_samplers_do_not_double() {
    let mut source = String::from("precision mediump float; uniform sampler2D s; uniform sampler2D ss[2]; int i;\nfloat f0() { return 0.5; }\n");
    for n in 1..=200 {
        let sampler = if n % 2 == 0 { format!("(f{0}(), s)", n - 1) } else { format!("ss[int(f{0}())]", n - 1) };
        source += &format!("float f{n}() {{ return texture2D({sampler}, vec2(0.0)).x; }}\n");
    }
    let text = fragment(&(source + "void main() { gl_FragColor = vec4(f200()); }")).unwrap().members;
    for n in 0..=200 {
        assert_eq!(text.matches(&format!("f{n}(")).count(), 2, "f{n}");
    }
}

#[test]
fn a_call_that_was_written_twice_would_be_found() {
    assert_eq!(own_calls("float f1(int p) { return f0() + gf0(1) + fill2(f12(f3())) + float2(1.0f) + a.f7 (2) + f(); }"), 4);
}

#[test]
fn values_without_a_name_have_room_too() {
    let before = "struct S { vec4 a[1000]; }; S f(S x) { return x; }";
    let body = |code: &str| format!("precision mediump float; {before} void main() {{ S s; float r = {code}; gl_FragColor = vec4(r); }}");
    fragment(&body("f(s).a[0].x")).unwrap();
    for code in ["f(s).a[0].x + f(s).a[0].x + f(s).a[0].x", "f(f(f(s))).a[0].x", "(r > 0.0 ? s : s).a[0].x + (1, s).a[0].x"] {
        let code = code.replace("r >", "gl_FragCoord.x >");
        assert!(fragment(&body(&code)).unwrap_err().contains("too large"), "{code}");
    }
    let uniform = "precision mediump float; struct S { vec4 a[1000]; }; uniform S s; float f(S x) { return x.a[0].x; }
        void main() { gl_FragColor = vec4(f(s) + f(s) + f(s) + f(s)); }";
    assert!(fragment(uniform).unwrap_err().contains("too large"));
}

/// How deep the brackets of a text are.
fn deep(text: &str) -> usize {
    let (mut now, mut most) = (0usize, 0);
    for c in text.chars() {
        match c {
            '(' | '[' | '{' => now += 1,
            ')' | ']' | '}' => now -= 1,
            _ => {}
        }
        most = most.max(now);
    }
    most
}

#[test]
fn long_sums_are_not_deep() {
    // The compiler takes 256.
    for (one, sign) in [("gl_FragCoord.x", "+"), ("gl_FragCoord.xy", "*")] {
        let sum = vec![one; 600].join(sign);
        let t = text(&format!("void main() {{ vec2 a = vec2({sum}); gl_FragColor = vec4(a, a); }}"));
        assert!(deep(&t) < 100, "{}", deep(&t));
    }
    let t = text(&format!("uniform int i; void main() {{ int a = {}; bool b = {}; gl_FragColor = vec4(a, b, b, b); }}", vec!["i"; 600].join("-"), vec!["i < 3"; 600].join("||")));
    assert!(deep(&t) < 100, "{}", deep(&t));
    // What is on the left still runs first, and once.
    let t = text(&format!("int f() {{ return 1; }} void main() {{ gl_FragColor = vec4({}); }}", vec!["f()"; 300].join("+")));
    assert_eq!(calls(&t, 0), 300);
}
