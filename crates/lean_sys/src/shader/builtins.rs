//! The functions that GLSL ES 1.00 has by itself, and what goes with them in
//! the language of Metal.

use super::glsl::{name_of, vec, Base, Stage, Type, BOOL, FLOAT};

/// Goes before every shader. What Metal leaves open has a value here: sums of
/// ints that are too large, division by zero, floats that fit no int. What is no number is found by its
/// bits, and `at` holds an index within an array of `n` for every int, so that nothing here rests on
/// what a compiler may take for granted.
pub const PRELUDE: &str = r"#include <metal_stdlib>
using namespace metal;
struct Flat { texture2d<float> t; sampler s; };
struct Cube { texturecube<float> t; sampler s; };
#define INTS(I, U) \
static inline I add(I a, I b) { return as_type<I>(as_type<U>(a) + as_type<U>(b)); } \
static inline I sub(I a, I b) { return as_type<I>(as_type<U>(a) - as_type<U>(b)); } \
static inline I mul(I a, I b) { return as_type<I>(as_type<U>(a) * as_type<U>(b)); } \
static inline I quot(I a, I b) { return select(a / select(b, I(1), (b == I(0)) || ((b == I(-1)) && (a == I(-2147483647 - 1)))), I(0), b == I(0)); }
INTS(int, uint) INTS(int2, uint2) INTS(int3, uint3) INTS(int4, uint4)
#define WHOLE(F, I, U) static inline I whole(F v) { U b = as_type<U>(v); \
  return I(clamp(as_type<F>(select(b, U(0u), (b & U(0x7fffffffu)) > U(0x7f800000u))), F(-2147483648.0f), F(2147483520.0f))); }
WHOLE(float, int, uint) WHOLE(float2, int2, uint2) WHOLE(float3, int3, uint3) WHOLE(float4, int4, uint4)
static inline float4 look(Flat s, float2 p) { return s.t.sample(s.s, p); }
static inline float4 look(Flat s, float2 p, bias v) { return s.t.sample(s.s, p, v); }
static inline float4 look(Flat s, float2 p, level v) { return s.t.sample(s.s, p, v); }
static inline float4 look(Cube s, float3 p) { return s.t.sample(s.s, p); }
static inline float4 look(Cube s, float3 p, bias v) { return s.t.sample(s.s, p, v); }
static inline float4 look(Cube s, float3 p, level v) { return s.t.sample(s.s, p, v); }
static inline uint at(int i, uint n) { return min(as_type<uint>(i), n - 1u); }
static inline float2 proj(float3 p) { return p.xy / p.z; }
static inline float2 proj(float4 p) { return p.xy / p.w; }
static inline float2x2 fill2(float v) { return float2x2(float2(v), float2(v)); }
static inline float3x3 fill3(float v) { return float3x3(float3(v), float3(v), float3(v)); }
static inline float4x4 fill4(float v) { return float4x4(float4(v), float4(v), float4(v), float4(v)); }
static inline float2x2 quot(float2x2 a, float2x2 b) { return float2x2(a[0] / b[0], a[1] / b[1]); }
static inline float3x3 quot(float3x3 a, float3x3 b) { return float3x3(a[0] / b[0], a[1] / b[1], a[2] / b[2]); }
static inline float4x4 quot(float4x4 a, float4x4 b) { return float4x4(a[0] / b[0], a[1] / b[1], a[2] / b[2], a[3] / b[3]); }
static inline float2x2 times(float2x2 a, float2x2 b) { return float2x2(a[0] * b[0], a[1] * b[1]); }
static inline float3x3 times(float3x3 a, float3x3 b) { return float3x3(a[0] * b[0], a[1] * b[1], a[2] * b[2]); }
static inline float4x4 times(float4x4 a, float4x4 b) { return float4x4(a[0] * b[0], a[1] * b[1], a[2] * b[2], a[3] * b[3]); }
static inline bool same(float2x2 a, float2x2 b) { return all(a[0] == b[0]) && all(a[1] == b[1]); }
static inline bool same(float3x3 a, float3x3 b) { return all(a[0] == b[0]) && all(a[1] == b[1]) && all(a[2] == b[2]); }
static inline bool same(float4x4 a, float4x4 b) { return all(a[0] == b[0]) && all(a[1] == b[1]) && all(a[2] == b[2]) && all(a[3] == b[3]); }
template <typename T> static inline T modulo(T a, T b) { return a - b * floor(a / b); }
static inline float facing(float n, float i, float r) { return i * r < 0.0f ? n : -n; }
static inline float mirror(float i, float n) { return i - 2.0f * n * i * n; }
static inline float bend(float i, float n, float e) {
  float k = 1.0f - e * e * (1.0f - n * i * n * i);
  return k < 0.0f ? 0.0f : e * i - (e * n * i + sqrt(k)) * n;
}
";

/// The text of an argument, which may have calls and changes in it. It can be written once only: [`Once::text`]
/// takes it away, and there is no copy. What needs it more often wants a function in [`PRELUDE`].
#[derive(Default)]
pub struct Once(String);

impl Once {
    pub fn new(text: String) -> Once {
        Once(text)
    }
    fn text(self) -> String {
        self.0
    }
    /// As a value of type `to`.
    fn wide(self, from: Type, to: Type) -> String {
        if from == to { self.0 } else { format!("{}({})", name_of(to), self.0) }
    }
}

/// The result of calling `name` with arguments of these types and texts, or
/// `None` if there is no such function.
pub fn call(name: &str, types: &[Type], args: Vec<Once>, stage: Stage, derivatives: bool) -> Option<(Type, String)> {
    if args.len() != types.len() || args.len() > 3 {
        return None;
    }
    let mut args = args.into_iter();
    let mut next = || args.next().unwrap_or_default();
    // Those that are not there are empty. The compiler sees to it that none is used twice.
    let (x, y, z) = (next(), next(), next());
    let first = *types.first()?;
    let rows = first.rows;
    let is_vec = |t: Type| t.is_plain() && t.base == Base::Float && !t.is_matrix();
    let floats = types.iter().all(|t| is_vec(*t));
    let same = types.iter().all(|t| *t == first);
    let one = rows == 1;
    // All of the first type, or those from `from` on a single number for all parts.
    let fits = |count: usize, from: usize| {
        floats && types.len() == count && types.iter().enumerate().all(|(i, t)| *t == first || (i >= from && *t == FLOAT))
    };
    if fits(1, 1) {
        let plain = match name {
            "radians" => return Some((first, format!("({} * 0.017453292519943295f)", x.text()))),
            "degrees" => return Some((first, format!("({} * 57.29577951308232f)", x.text()))),
            "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "exp" | "log" | "exp2" | "log2" | "sqrt" | "abs" | "sign" | "floor" | "ceil"
            | "fract" => Some(name),
            "inversesqrt" => Some("rsqrt"),
            "dFdx" if derivatives && stage == Stage::Fragment => Some("dfdx"),
            "dFdy" if derivatives && stage == Stage::Fragment => Some("dfdy"),
            "fwidth" if derivatives && stage == Stage::Fragment => Some(name),
            "normalize" if one => Some("sign"),
            "normalize" => Some(name),
            "length" => return Some((FLOAT, format!("{}({})", if one { "abs" } else { "length" }, x.text()))),
            _ => None,
        };
        if let Some(plain) = plain {
            return Some((first, format!("{plain}({})", x.text())));
        }
    }
    if fits(2, 2) {
        match name {
            "atan" => return Some((first, format!("atan2({}, {})", x.text(), y.text()))),
            "pow" => return Some((first, format!("pow({}, {})", x.text(), y.text()))),
            "distance" if one => return Some((FLOAT, format!("abs({} - {})", x.text(), y.text()))),
            "distance" => return Some((FLOAT, format!("distance({}, {})", x.text(), y.text()))),
            "dot" if one => return Some((FLOAT, format!("({} * {})", x.text(), y.text()))),
            "dot" => return Some((FLOAT, format!("dot({}, {})", x.text(), y.text()))),
            "cross" if rows == 3 => return Some((first, format!("cross({}, {})", x.text(), y.text()))),
            "reflect" => return Some((first, format!("{}({}, {})", if one { "mirror" } else { "reflect" }, x.text(), y.text()))),
            _ => {}
        }
    }
    if fits(2, 1) {
        let word = match name {
            "mod" => "modulo",
            "min" => "min",
            "max" => "max",
            _ => "",
        };
        if !word.is_empty() {
            return Some((first, format!("{word}({}, {})", x.text(), y.wide(types[1], first))));
        }
    }
    if name == "step" && floats && types.len() == 2 && (same || first == FLOAT) {
        let ty = types[1];
        return Some((ty, format!("step({}, {})", x.wide(first, ty), y.text())));
    }
    if name == "smoothstep" && floats && types.len() == 3 && types[0] == types[1] && (same || first == FLOAT) {
        let ty = types[2];
        return Some((ty, format!("smoothstep({}, {}, {})", x.wide(first, ty), y.wide(first, ty), z.text())));
    }
    match name {
        "clamp" if fits(3, 1) && types[1] == types[2] => {
            // With bounds the wrong way round, Metal says nothing about the result.
            return Some((first, format!("min(max({}, {}), {})", x.text(), y.wide(types[1], first), z.wide(types[2], first))));
        }
        "mix" if fits(3, 2) => return Some((first, format!("mix({}, {}, {})", x.text(), y.text(), z.wide(types[2], first)))),
        "faceforward" if fits(3, 3) => {
            return Some((first, format!("{}({}, {}, {})", if one { "facing" } else { "faceforward" }, x.text(), y.text(), z.text())));
        }
        "refract" if fits(3, 2) && types[2] == FLOAT => {
            return Some((first, format!("{}({}, {}, {})", if one { "bend" } else { "refract" }, x.text(), y.text(), z.text())));
        }
        "matrixCompMult" if types.len() == 2 && same && first.is_plain() && first.is_matrix() => {
            return Some((first, format!("times({}, {})", x.text(), y.text())));
        }
        _ => {}
    }
    if types.len() == 2 && same && first.is_plain() && !first.is_matrix() && rows > 1 {
        let sign = match name {
            "lessThan" => "<",
            "lessThanEqual" => "<=",
            "greaterThan" => ">",
            "greaterThanEqual" => ">=",
            "equal" => "==",
            "notEqual" => "!=",
            _ => "",
        };
        if !sign.is_empty() && (first.base != Base::Bool || matches!(sign, "==" | "!=")) {
            return Some((Type::new(Base::Bool, 1, rows), format!("({} {sign} {})", x.text(), y.text())));
        }
    }
    if types.len() == 1 && first.is_plain() && first.base == Base::Bool && rows > 1 {
        match name {
            "any" | "all" => return Some((BOOL, format!("{name}({})", x.text()))),
            "not" => return Some((first, format!("(!{})", x.text()))),
            _ => {}
        }
    }
    texture(name, types, [x, y, z], stage)
}

fn texture(name: &str, types: &[Type], [s, p, z]: [Once; 3], stage: Stage) -> Option<(Type, String)> {
    let (sampler, at) = (*types.first()?, *types.get(1)?);
    if !sampler.is_sampler() || sampler.array > 0 {
        return None;
    }
    let lod = name.ends_with("Lod");
    let (base, project) = match name.strip_suffix("Lod").unwrap_or(name) {
        "texture2D" if at == vec(2) => (Base::Flat, false),
        "texture2DProj" if at == vec(3) || at == vec(4) => (Base::Flat, true),
        "textureCube" if at == vec(3) => (Base::Cube, false),
        _ => return None,
    };
    let more = types.get(2);
    let vertex = stage == Stage::Vertex;
    if base != sampler.base || types.len() > 3 || more.is_some_and(|t| *t != FLOAT) {
        return None;
    }
    // Only vertex shaders name the level, only the others shift it.
    if lod != (vertex && more.is_some()) {
        return None;
    }
    let place = if project { format!("proj({})", p.text()) } else { p.text() };
    let how = match more {
        Some(_) if lod => format!(", level({})", z.text()),
        Some(_) => format!(", bias({})", z.text()),
        None if vertex => ", level(0.0f)".into(),
        None => String::new(),
    };
    Some((vec(4), format!("look({}, {place}{how})", s.text())))
}

/// The value of a function of known numbers, for the bounds of arrays and loops.
pub fn fold(name: &str, types: &[Type], v: &[f64]) -> Option<f64> {
    if types.iter().any(|t| *t != FLOAT) {
        return None;
    }
    let value = match (name, v) {
        ("abs", [a]) => a.abs(),
        ("floor", [a]) => a.floor(),
        ("ceil", [a]) => a.ceil(),
        ("sqrt", [a]) => a.sqrt(),
        ("radians", [a]) => a.to_radians(),
        ("sin", [a]) => a.sin(),
        ("cos", [a]) => a.cos(),
        ("min", [a, b]) => a.min(*b),
        ("max", [a, b]) => a.max(*b),
        ("pow", [a, b]) => a.powf(*b),
        ("clamp", [a, low, high]) => a.max(*low).min(*high),
        _ => return None,
    };
    let value = f64::from(value as f32);
    value.is_finite().then_some(value)
}
