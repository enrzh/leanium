//! Tests of the translator with GLSL ES 3.00.

use super::*;

const HEAD: &str = "#version 300 es\nprecision highp float; precision highp int; precision highp sampler2DArray; precision highp usampler2D;\n";

/// A program of the newer version. `HEAD` goes before both shaders.
fn program(vertex: &str, fragment: &str, writes: Wanted) -> Result<Linked, String> {
    std::thread::scope(|s| {
        let work = std::thread::Builder::new().stack_size(16 << 20).spawn_scoped(s, || {
            let vertex = translate(Stage::Vertex, &format!("{HEAD}{vertex}"), &[], 300)?;
            let fragment = translate(Stage::Fragment, &format!("{HEAD}{fragment}"), &[], 300)?;
            link(&vertex, &fragment, &|_| None, writes)
        });
        work.unwrap().join().unwrap()
    })
}

#[test]
fn varying_interpolation_must_agree() {
    let v = "flat out float x; void main() { x = 1.0; gl_Position = vec4(0.0); }";
    let f = "smooth in float x; out vec4 c; void main() { c = vec4(x); }";
    assert!(program(v, f, Wanted::default()).unwrap_err().contains("interpolation"));
    made(&v.replace("flat ", ""), f);
}

const NOTHING: &str = "void main() { gl_Position = vec4(0.0); }";

fn made(vertex: &str, fragment: &str) -> Linked {
    program(vertex, fragment, Wanted::default()).unwrap_or_else(|e| panic!("{vertex}\n{fragment}\n{e}"))
}

fn body(code: &str) -> Linked {
    made(NOTHING, &format!("uniform float u; uniform int n; uniform uint k; out vec4 c;\nvoid main() {{\n{code}\n}}"))
}

fn refuses(code: &str, why: &str) {
    let log = program(NOTHING, &format!("uniform float u; uniform int n; out vec4 c;\nvoid main() {{\n{code}\n}}"), Wanted::default()).expect_err(code);
    assert!(log.contains(why), "{code}: {log}");
}

#[test]
fn loops_of_any_kind_end() {
    for code in [
        "int i = 0; while (i < n) { i++; if (i == 7) continue; c.x += 1.0; }",
        "int i = 0; do { i++; } while (i < n);",
        "for (int i = 0; i < n; i++) c.x += 1.0;",
        "for (int i = 0; i < 9; i++) { i += 1; }",
        "for (;;) { break; }",
        "for (uint i = 0u; i < 4u; ++i) c.x += float(i);",
    ] {
        let text = body(code).source().to_owned();
        assert!(text.contains("turn() &&"), "{code}: {text}");
        assert!(text.contains("z.left = 65536u;"), "{code}");
    }
    // One whose rounds are known needs no count of its own, unless it is in one that does.
    let text = body("const int N = 4; for (int i = 0; i < N * 2; ++i) { c[i % 4] += u; }").source().to_owned();
    assert!(!text.contains("turn()"), "{text}");
    let text = body("while (u > 0.0) { for (int i = 0; i < 4; i++) c.x += u; }").source().to_owned();
    assert_eq!(text.matches("turn() &&").count(), 2, "{text}");
    refuses("for (int i = 0; i < 2000000; i++) {}", "too many rounds");
    refuses("while (1) {}", "not a bool");
    refuses("continue;", "no loop");
    // The older version still has none of them.
    let old = "precision highp float; void main() { while (true) {} }";
    assert!(translate(Stage::Fragment, old, &[], 300).is_err());
}

#[test]
fn a_switch_has_its_cases() {
    let text = body("switch (n) { case 0: float a = 1.0; c.x = a; break; case 1: { float a = 2.0; c.y = a; } default: c = vec4(1.0); }").source().to_owned();
    assert!(text.contains("switch (as_type<int>"), "{text}");
    refuses("switch (n) { case 1: break; case 1: break; }", "there already");
    refuses("switch (n) { c.x = 1.0; case 1: break; }", "before the first case");
    refuses("switch (n) { case 1u: break; }", "same type");
    refuses("switch (n) { case n: break; }", "constant");
    refuses("switch (u) { case 1: break; }", "needs an int");
}

#[test]
fn arrays_are_values() {
    body("float a[3] = float[3](1.0, u, 2.0); float[] b = float[](u, u); a = float[3](b[0], b[1], 1.0); c.x = a[n]; c.y = float(a.length() + b.length());");
    body("const vec2 p[2] = vec2[](vec2(1.0), vec2(2.0)); c.xy = p[n];");
    refuses("float a[2] = float[3](1.0, 1.0, 1.0);", "cannot convert");
    refuses("float a[];", "missing");
    refuses("float a[2] = float[2](1.0);", "do not fit");
    refuses("float[2] a[2];", "arrays of arrays");
}

#[test]
fn whole_numbers_have_all_signs() {
    let text = body("uint a = k; a <<= 3; a = (a >> 2u) ^ 5u | k & 7u; int b = n % 3; b = ~b; ivec2 d = ivec2(n) % ivec2(2, 3); d >>= 1; c = vec4(a, b, d);").source().to_owned();
    for word in ["shl(", "shr(", "rem("] {
        assert!(text.contains(word), "{word}: {text}");
    }
    // What is known is worked out here, in the order that the signs have.
    let text = body("const int A = 1 | 6 & 3 ^ 1 << 2; int x[A]; x[0] = 1; const uint B = ~0u >> 28; uint y[B]; c.x = float(x[n]) + float(y[0]);").source().to_owned();
    assert!(text.contains("array<int, 7>") && text.contains("array<uint, 15>"), "{text}");
    refuses("int a = 1u;", "cannot convert");
    refuses("int a = 1 + 1u;", "wrong operand");
    refuses("float a = u % 2.0;", "wrong operand");
    refuses("ivec2 a = 1 << ivec2(1);", "wrong operand");
}

#[test]
fn blocks_lie_as_std140_says() {
    let block = "struct L { vec3 at; float far; mat3 turn; }; layout(std140) uniform Scene { float a; vec2 b; vec3 c; float d; float e[3]; mat2x3 f; L g[2]; bool h; } s;";
    let vertex = format!("{block} void main() {{ gl_Position = vec4(s.a, s.b, s.d) + vec4(s.g[gl_VertexID].turn[1], s.h); L x = s.g[1]; gl_Position.x += x.far + s.e[2] + s.f[1].z; }}");
    let linked = made(&vertex, "layout(std140, row_major) uniform; uniform B { mat3 m; vec2 v; } two[2]; out vec4 c; void main() { c = vec4(two[1].m * vec3(two[0].v, 1.0), 1.0); }");
    let groups = linked.groups();
    assert_eq!(groups.iter().map(|g| (&*g.name, g.size, g.at)).collect::<Vec<_>>(), [("Scene", 256, [Some(0), None]), ("B[0]", 64, [None, Some(0)]), ("B[1]", 64, [None, Some(1)])]);
    let at: Vec<_> = groups[0].members.iter().map(|m| (&*m.name, m.offset, m.array_stride, m.matrix_stride)).collect();
    assert_eq!(at, [
        ("Scene.a", 0, 0, 0), ("Scene.b", 8, 0, 0), ("Scene.c", 16, 0, 0), ("Scene.d", 28, 0, 0), ("Scene.e", 32, 16, 0), ("Scene.f", 80, 0, 16),
        ("Scene.g[0].at", 112, 0, 0), ("Scene.g[0].far", 124, 0, 0), ("Scene.g[0].turn", 128, 0, 16),
        ("Scene.g[1].at", 176, 0, 0), ("Scene.g[1].far", 188, 0, 0), ("Scene.g[1].turn", 192, 0, 16), ("Scene.h", 240, 0, 0),
    ]);
    assert!(groups[1].members[0].rows && !groups[1].members[1].rows);
    let text = linked.source();
    assert!(text.contains("b0 [[buffer(1)]]") && text.contains("b0[1].w") && text.contains("b1[0].x"), "{text}");
    // Without a name they stand alone.
    let linked = made(NOTHING, "uniform P { vec4 tint; }; out vec4 c; void main() { c = tint; }");
    assert_eq!(linked.groups()[0].members[0].name, "tint");
    let no = |f: &str, why: &str| {
        let log = program("uniform B { float a; } b; void main() { gl_Position = vec4(b.a); }", f, Wanted::default()).expect_err(f);
        assert!(log.contains(why), "{f}: {log}");
    };
    no("uniform B { vec4 a; } b; out vec4 c; void main() { c = b.a; }", "not the same");
    no("uniform B { float a; } b[2]; uniform int n; out vec4 c; void main() { c = vec4(b[n].a); }", "must be constant");
    no("uniform B { float a; } b; void main() { b.a = 1.0; }", "cannot be changed");
    no("uniform B { vec4 a[5000]; } b; void main() { }", "too large");
    no("uniform B { sampler2D a; } b; void main() { }", "cannot have");
    no("uniform B { float a; } b[13]; void main() { }", "too many");
}

#[test]
fn colors_have_places() {
    let linked = made(NOTHING, "layout(location = 2) out uvec2 b; layout(location = 0) out vec4 a; void main() { a = vec4(1.0); b = uvec2(1u); gl_FragDepth = 0.5; }");
    assert_eq!(linked.outputs()[..4], [Some(Base::Float), None, Some(Base::Uint), None]);
    assert!(linked.source().contains("[[depth(any)]]"));
    let no = |f: &str, why: &str| {
        let log = program(NOTHING, f, Wanted::default()).expect_err(f);
        assert!(log.contains(why), "{f}: {log}");
    };
    no("out vec4 a; out vec4 b; void main() { }", "needs a location");
    no("layout(location = 1) out vec4 a; layout(location = 1) out vec4 b; void main() { }", "has no place");
    no("layout(location = 7) out vec4 a[2]; void main() { }", "has no place");
    no("in int a; void main() { }", "not allowed");
    no("void main() { gl_FragColor = vec4(1.0); }", "undeclared");
    // One that writes nothing but the depth of its triangles.
    assert!(made(NOTHING, "void main() { }").source().contains("fragment void fs("));
}

#[test]
fn varyings_can_be_written_to_buffers() {
    let vertex = "layout(location = 5) in ivec2 a; flat out int i; out vec2 v[2]; out float w; void main() { i = a.x; v[0] = vec2(a); v[1] = vec2(1.0); w = 1.0; gl_Position = vec4(1.0); }";
    let names = |n: &[&str]| n.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let all = names(&["gl_Position", "i", "v[1]", "w"]);
    let linked = program(vertex, "void main() { }", Wanted { names: &all, apart: false }).unwrap();
    assert_eq!((linked.strides(), linked.attributes[0].location), (&[8][..], 5));
    assert!(linked.source().contains("vertex void tf("));
    let linked = program(vertex, "void main() { }", Wanted { names: &all, apart: true }).unwrap();
    assert_eq!(linked.strides(), [4, 1, 2, 1]);
    for wrong in ["v[2]", "v[", "x", "i"] {
        let all = names(&["i", wrong]);
        assert!(program(vertex, "void main() { }", Wanted { names: &all, apart: false }).is_err(), "{wrong}");
    }
    assert!(program(vertex, "void main() { }", Wanted::default()).unwrap().captures().is_empty());
}

#[test]
fn both_shaders_have_one_version() {
    let old = translate(Stage::Vertex, "void main() { gl_Position = vec4(0.0); }", &[], 300).unwrap();
    let new = translate(Stage::Fragment, "#version 300 es\nvoid main() { }", &[], 300).unwrap();
    assert!(link(&old, &new, &|_| None, Wanted::default()).unwrap_err().contains("versions"));
    assert!(translate(Stage::Fragment, "#version 300 es\nvoid main() { }", &[], 100).is_err());
}

/// Texts for the compiler of Metal, which the tests of `metal` give to it.
pub(crate) fn samples() -> Vec<Linked> {
    let mut all = Vec::new();
    let samplers = "uniform sampler2D f; uniform samplerCube q; uniform highp sampler3D s; uniform sampler2DArray l; uniform highp isampler2D fi; uniform highp usampler3D su;
        uniform highp sampler2DShadow fs; uniform highp samplerCubeShadow qs; uniform highp sampler2DArrayShadow ls; uniform highp usampler2DArray lu; uniform highp isamplerCube qi;
        uniform vec4 p; uniform ivec3 i; uniform uint k; uniform float u; uniform mat4 m; uniform mat2x3 m23; uniform mat3 m3; uniform mat2 m2;";
    let both = "a += texture(f, p.xy); a += texture(q, p.xyz); a += texture(s, p.xyz); a += texture(l, p.xyz); a += vec4(texture(fi, p.xy)); a += vec4(texture(su, p.xyz));
        a += vec4(texture(qi, p.xyz)); a.x += texture(fs, p.xyz); a.x += texture(qs, p); a.x += texture(ls, p); a += textureProj(f, p.xyz); a += textureProj(f, p); a += textureProj(s, p);
        a.x += textureProj(fs, p); a += textureLod(f, p.xy, 1.0); a += textureLod(q, p.xyz, u); a += textureLod(s, p.xyz, u); a += textureLod(l, p.xyz, u); a.x += textureLod(fs, p.xyz, 0.0);
        a += textureProjLod(f, p, u); a += textureOffset(f, p.xy, ivec2(1, -1)); a += textureOffset(s, p.xyz, ivec3(1)); a += textureOffset(l, p.xyz, ivec2(1)); a += textureLodOffset(f, p.xy, u, ivec2(1));
        a += textureProjOffset(f, p, ivec2(2)); a += textureProjLodOffset(f, p.xyz, u, ivec2(2)); a += textureGrad(f, p.xy, p.xy, p.zw); a += textureGrad(q, p.xyz, p.xyz, p.xyz);
        a += textureGrad(s, p.xyz, p.xyz, p.xyz); a += textureGrad(l, p.xyz, p.xy, p.xy); a += textureGradOffset(f, p.xy, p.xy, p.zw, ivec2(3)); a += textureProjGrad(f, p, p.xy, p.xy);
        a.x += textureGrad(fs, p.xyz, p.xy, p.xy); a += texelFetch(f, i.xy, i.z); a += texelFetch(l, i, 0); a += texelFetch(s, i, 0); a += vec4(texelFetch(lu, i, 0)); a += vec4(texelFetch(fi, i.xy, 0));
        a += texelFetchOffset(f, i.xy, 0, ivec2(1)); a += texelFetchOffset(l, i, 0, ivec2(1)); a += texelFetchOffset(s, i, 0, ivec3(1));
        a.xy += vec2(textureSize(f, 0)); a.xyz += vec3(textureSize(s, 0)); a.xyz += vec3(textureSize(l, i.x)); a.xy += vec2(textureSize(q, 0)); a.xy += vec2(textureSize(fs, 0));
        a += sinh(p) + cosh(p) + tanh(p) + asinh(p) + acosh(p) + atanh(p) + trunc(p) + round(p) + roundEven(p); a += vec4(isnan(p)) + vec4(isinf(p)); vec4 w; a += modf(p, w) + w; a.x += modf(u, w.y);
        a += vec4(floatBitsToInt(p)) + vec4(floatBitsToUint(p)) + intBitsToFloat(ivec4(i, 1)) + uintBitsToFloat(uvec4(k)); a.x += float(packSnorm2x16(p.xy) + packUnorm2x16(p.xy) + packHalf2x16(p.xy));
        a.xy += unpackSnorm2x16(k) + unpackUnorm2x16(k) + unpackHalf2x16(k); a.xyz += m23 * p.xy; a.xy += p.xyz * m23; a.xy += transpose(m23) * p.xyz; a.x += determinant(m) + determinant(m3) + determinant(m2);
        a += inverse(m) * p; a.xyz += inverse(m3) * p.xyz; a.xy += inverse(m2) * p.xy; a.xyz += outerProduct(p.xyz, p.xy) * p.xy; mat3x4 t = mat3x4(m23); t = t * mat3(2.0) + 1.0; t = t / t; a += t[1]; a += mat4x2(p, p)[i.x].xxyy;
        t = matrixCompMult(t, t); a.x += float(t == t); a.xyz += vec3(min(i, 3) + max(i, i) + clamp(i, 0, 5) + abs(i) + sign(i)); a.x += float(min(k, 3u)); a += mix(p, a, lessThan(p, a)); a += vec4(uvec4(p));
        ivec3 j = i; j %= 5; j <<= 1; j >>= ivec3(1); j /= i; j ^= i | 3; uvec2 y = uvec2(k) / 3u % 2u; y = -y; y++; a.xyz += vec3(j) + vec3(y, ~k); a[k] += 1.0;";
    let fragment = format!("{samplers} flat in ivec2 vi; centroid in vec2 vc; in mat2 vm; layout(location = 0) out vec4 c; layout(location = 1) out ivec2 d; layout(location = 3) out uint e;
        void main() {{ vec4 a = vec4(vi, vc) + vec4(vm); {both} a += texture(f, p.xy, u); a += texture(l, p.xyz, 1.0); a += textureOffset(f, p.xy, ivec2(1), u); a.x += texture(fs, p.xyz, u); a += dFdx(p) + fwidth(p);
        c = a; d = i.xy; e = k; gl_FragDepth = u; }}");
    let vertex = format!("{samplers} layout(location = 1) in ivec4 x; in uint z; in mat4 o; in float g; flat out ivec2 vi; centroid out vec2 vc; out mat2 vm; void main() {{ vec4 a = o * vec4(x) + float(z) + g;
        a.x += float(gl_VertexID + gl_InstanceID); {both} vi = x.xy; vc = a.xy; vm = mat2(a); gl_Position = a; gl_PointSize = 2.0; }}");
    all.push(made(&vertex, &fragment));
    let names = ["vm", "vi", "gl_Position"].map(String::from);
    all.push(program(&vertex, &fragment, Wanted { names: &names, apart: true }).unwrap());
    all.push(program(&vertex, &fragment, Wanted { names: &names, apart: false }).unwrap());
    let flow = "struct S { float a; vec3 b[2]; mat3 m; bool d; }; layout(std140) uniform B { S s[3]; layout(row_major) mat4x3 r; mat2 q[2]; uvec3 k; float w; } b; uniform A { vec2 a; ivec2 i; } many[2];
        S same(S s, float[2] a) { s.a += a[1]; return s; } float[2] two(float x) { return float[2](x, x); }
        vec4 flow(int n) { vec4 c = vec4(0.0); S s = b.s[n]; s = same(s, two(b.w)); c.xyz += s.b[n] + b.s[n].b[1] + b.r * c + b.r[n] + vec3(b.k); c.xy += b.q[n] * many[1].a + vec2(many[0].i); c.x += float(b.s[1].d);
        int i = 0; while (i < n) { i++; if (i == 3) continue; for (int j = 0; j < 4; j++) c.x += float(j); if (i > 7) break; } do { i--; } while (i > 0); for (uint k = 0u, l = 1u; k < l; k++, l--) { c.y += 1.0; }
        switch (n) { case 0: case 1: float z = 1.0; c.x = z; break; case -5: { float z = 2.0; c.y += z; } default: int q = 2; c.z += float(q); } switch (uint(n)) { default: break; case 7u: for (;;) { switch (n) { case 1: continue; } break; } }
        for (int x[2] = int[2](0, 1); x[0] < 3; x[0]++) c.w += float(x[1]); return c; }";
    all.push(made(&format!("{flow} void main() {{ gl_Position = flow(gl_VertexID); }}"), &format!("{flow} out vec4 c; void main() {{ c = flow(int(gl_FragCoord.x)); if (c.x < 0.0) discard; }}")));
    let one = |source: &str, stage| {
        let extensions = ["GL_EXT_shader_texture_lod", "GL_EXT_draw_buffers", "GL_EXT_frag_depth", "GL_OES_standard_derivatives"];
        translate(stage, source, &extensions, 100).unwrap()
    };
    let old = "#extension GL_EXT_shader_texture_lod : enable\n#extension GL_EXT_draw_buffers : require\n#extension GL_EXT_frag_depth : enable\nprecision highp float; uniform sampler2D s; uniform samplerCube q; varying vec4 p;
        void main() { gl_FragData[0] = texture2DLodEXT(s, p.xy, 1.0) + texture2DProjGradEXT(s, p, p.xy, p.xy); gl_FragData[gl_MaxDrawBuffers - 1] = textureCubeGradEXT(q, p.xyz, p.xyz, p.xyz) + textureCubeLodEXT(q, p.xyz, 1.0); gl_FragDepthEXT = 0.5; }";
    let vertex = one("attribute vec4 a; uniform mat4 m; varying vec4 p; void main() { p = (m + 1.0) / m * a; if (m == m) gl_Position = p; }", Stage::Vertex);
    all.push(link(&vertex, &one(old, Stage::Fragment), &|_| None, Wanted::default()).unwrap());
    all
}

#[test]
fn whatever_the_language_has_is_translated() {
    assert_eq!(samples().len(), 5);
}
