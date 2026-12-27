//! The functions that only GLSL ES 3.00 has, and what goes with them in the language of Metal.

use super::builtins::{self, Once};
use super::glsl::{name_of, vec, Base, Form, Reads, Sampler, Stage, Type, FLOAT, INT, UINT};

/// Goes after [`builtins::PRELUDE`] for shaders of this version, and for the older ones that read pictures at a level.
/// As there, everything has a value: a shift goes by at most 31 places, and what lies outside of a picture is 0.
pub const PRELUDE: &str = r"template <typename T> struct LayersOf { texture2d_array<T> t; sampler s; };
template <typename T> struct SolidOf { texture3d<T> t; sampler s; };
typedef FlatOf<int> FlatI; typedef FlatOf<uint> FlatU; typedef CubeOf<int> CubeI; typedef CubeOf<uint> CubeU;
typedef LayersOf<float> Layers; typedef LayersOf<int> LayersI; typedef LayersOf<uint> LayersU;
typedef SolidOf<float> Solid; typedef SolidOf<int> SolidI; typedef SolidOf<uint> SolidU;
struct FlatS { depth2d<float> t; sampler s; };
struct CubeS { depthcube<float> t; sampler s; };
struct LayersS { depth2d_array<float> t; sampler s; };
#define UINTS(U) \
static inline U add(U a, U b) { return a + b; } \
static inline U sub(U a, U b) { return a - b; } \
static inline U mul(U a, U b) { return a * b; } \
static inline U quot(U a, U b) { return select(a / select(b, U(1u), b == U(0u)), U(0u), b == U(0u)); } \
static inline U rem(U a, U b) { return select(a % select(b, U(1u), b == U(0u)), U(0u), b == U(0u)); } \
static inline U shl(U a, U b) { return a << (b & U(31u)); } \
static inline U shr(U a, U b) { return a >> (b & U(31u)); }
UINTS(uint) UINTS(uint2) UINTS(uint3) UINTS(uint4)
#define MORE_INTS(I, U) \
static inline I rem(I a, I b) { return sub(a, mul(quot(a, b), b)); } \
static inline I shl(I a, U b) { return as_type<I>(as_type<U>(a) << (b & U(31u))); } \
static inline I shr(I a, U b) { return a >> as_type<I>(b & U(31u)); } \
static inline I mag(I a) { return max(a, sub(I(0), a)); } \
static inline I side(I a) { return select(select(I(0), I(1), a > I(0)), I(-1), a < I(0)); }
MORE_INTS(int, uint) MORE_INTS(int2, uint2) MORE_INTS(int3, uint3) MORE_INTS(int4, uint4)
#define FLOATS(F, U, B) \
static inline U uwhole(F v) { U b = as_type<U>(v); \
  return U(clamp(as_type<F>(select(b, U(0u), (b & U(0x7fffffffu)) > U(0x7f800000u))), F(0.0f), F(4294967040.0f))); } \
static inline B odd(F v) { return (as_type<U>(v) & U(0x7fffffffu)) > U(0x7f800000u); } \
static inline B endless(F v) { return (as_type<U>(v) & U(0x7fffffffu)) == U(0x7f800000u); }
FLOATS(float, uint, bool) FLOATS(float2, uint2, bool2) FLOATS(float3, uint3, bool3) FLOATS(float4, uint4, bool4)
static inline uint at(uint i, uint n) { return min(i, n - 1u); }
static inline float3 proj3(float4 p) { return p.xyz / p.w; }
static inline int2 near(int2 v) { return clamp(v, int2(-8), int2(7)); }
static inline int3 near(int3 v) { return clamp(v, int3(-8), int3(7)); }
static inline uint layer(float v, uint n) { return min(uint(max(whole(rint(v)), 0)), n - 1u); }
template <typename T, typename... A> static inline vec<T, 4> look(LayersOf<T> s, float3 p, A... a) { return s.t.sample(s.s, p.xy, layer(p.z, s.t.get_array_size()), a...); }
template <typename T, typename... A> static inline vec<T, 4> look(SolidOf<T> s, float3 p, A... a) { return s.t.sample(s.s, p, a...); }
template <typename... A> static inline float look(FlatS s, float3 p, A... a) { return s.t.sample_compare(s.s, p.xy, saturate(p.z), a...); }
template <typename... A> static inline float look(CubeS s, float4 p, A... a) { return s.t.sample_compare(s.s, p.xyz, saturate(p.w), a...); }
template <typename... A> static inline float look(LayersS s, float4 p, A... a) { return s.t.sample_compare(s.s, p.xy, layer(p.z, s.t.get_array_size()), saturate(p.w), a...); }
template <typename T> static inline vec<T, 4> cell(FlatOf<T> s, int2 p, int l) {
  if (uint(l) >= s.t.get_num_mip_levels() || any(uint2(p) >= uint2(s.t.get_width(uint(l)), s.t.get_height(uint(l))))) return vec<T, 4>(T(0));
  return s.t.read(uint2(p), uint(l));
}
template <typename T> static inline vec<T, 4> cell(LayersOf<T> s, int3 p, int l) {
  if (uint(l) >= s.t.get_num_mip_levels() || any(uint3(p) >= uint3(s.t.get_width(uint(l)), s.t.get_height(uint(l)), s.t.get_array_size()))) return vec<T, 4>(T(0));
  return s.t.read(uint2(p.xy), uint(p.z), uint(l));
}
template <typename T> static inline vec<T, 4> cell(LayersOf<T> s, int3 p, int l, int2 o) { return cell(s, add(p, int3(o, 0)), l); }
template <typename T> static inline vec<T, 4> cell(SolidOf<T> s, int3 p, int l) {
  if (uint(l) >= s.t.get_num_mip_levels() || any(uint3(p) >= uint3(s.t.get_width(uint(l)), s.t.get_height(uint(l)), s.t.get_depth(uint(l))))) return vec<T, 4>(T(0));
  return s.t.read(uint3(p), uint(l));
}
template <typename S, typename P> static inline auto cell(S s, P p, int l, P o) { return cell(s, add(p, o), l); }
template <typename S> static inline int2 extent2(S s, int l) {
  if (uint(l) >= s.t.get_num_mip_levels()) return int2(0);
  return int2(s.t.get_width(uint(l)), s.t.get_height(uint(l)));
}
template <typename S> static inline int3 extent_layers(S s, int l) { return int3(extent2(s, l), int(s.t.get_array_size())); }
template <typename S> static inline int3 extent_solid(S s, int l) {
  if (uint(l) >= s.t.get_num_mip_levels()) return int3(0);
  return int3(s.t.get_width(uint(l)), s.t.get_height(uint(l)), s.t.get_depth(uint(l)));
}
template <typename M, typename A, typename B> static inline M outer_of(A a, B b) { M m; for (int i = 0; i < int(sizeof(M) / sizeof(m[0])); i++) m[i] = a * b[i]; return m; }
static inline float2x2 inverse(float2x2 m) { return float2x2(float2(m[1].y, -m[0].y), float2(-m[1].x, m[0].x)) * (1.0f / determinant(m)); }
static inline float3x3 inverse(float3x3 m) {
  float3 a = cross(m[1], m[2]), b = cross(m[2], m[0]), c = cross(m[0], m[1]);
  return transpose(float3x3(a, b, c)) * (1.0f / dot(m[0], a));
}
static inline float4x4 inverse(float4x4 m) {
  float4 a = m[0], b = m[1], c = m[2], d = m[3];
  float s0 = a.x * b.y - b.x * a.y, s1 = a.x * b.z - b.x * a.z, s2 = a.x * b.w - b.x * a.w;
  float s3 = a.y * b.z - b.y * a.z, s4 = a.y * b.w - b.y * a.w, s5 = a.z * b.w - b.z * a.w;
  float c5 = c.z * d.w - d.z * c.w, c4 = c.y * d.w - d.y * c.w, c3 = c.y * d.z - d.y * c.z;
  float c2 = c.x * d.w - d.x * c.w, c1 = c.x * d.z - d.x * c.z, c0 = c.x * d.y - d.x * c.y;
  float4x4 r = float4x4(
    float4(b.y * c5 - b.z * c4 + b.w * c3, -a.y * c5 + a.z * c4 - a.w * c3, d.y * s5 - d.z * s4 + d.w * s3, -c.y * s5 + c.z * s4 - c.w * s3),
    float4(-b.x * c5 + b.z * c2 - b.w * c1, a.x * c5 - a.z * c2 + a.w * c1, -d.x * s5 + d.z * s2 - d.w * s1, c.x * s5 - c.z * s2 + c.w * s1),
    float4(b.x * c4 - b.y * c2 + b.w * c0, -a.x * c4 + a.y * c2 - a.w * c0, d.x * s4 - d.y * s2 + d.w * s0, -c.x * s4 + c.y * s2 - c.w * s0),
    float4(-b.x * c3 + b.y * c1 - b.z * c0, a.x * c3 - a.y * c1 + a.z * c0, -d.x * s3 + d.y * s1 - d.z * s0, c.x * s3 - c.y * s1 + c.z * s0));
  return r * (1.0f / (s0 * c5 - s1 * c4 + s2 * c3 + s3 * c2 - s4 * c1 + s5 * c0));
}
";

/// The result of calling `name`, or `None` if there is no such function.
pub fn call(name: &str, types: &[Type], mut args: Vec<Once>, stage: Stage) -> Option<(Type, String)> {
    if args.len() != types.len() || args.len() > 5 {
        return None;
    }
    if name.starts_with("texture") || name.starts_with("texelFetch") {
        return texture(name, types, args, stage);
    }
    let first = *types.first()?;
    let plain = types.iter().all(|t| t.is_plain() && !t.is_matrix());
    let float = plain && first.base == Base::Float;
    let of = |base: Base| Type { base, ..first };
    let one = |args: Vec<Once>| args.into_iter().next().unwrap_or_default().text();
    if let [_] = types {
        let word = match name {
            "sinh" | "cosh" | "tanh" | "asinh" | "acosh" | "atanh" | "trunc" if float => (name, first),
            "round" if float => ("rint", first),
            "roundEven" if float => ("rint", first),
            "isnan" if float => ("odd", of(Base::Bool)),
            "isinf" if float => ("endless", of(Base::Bool)),
            "floatBitsToInt" if float => ("as_type", of(Base::Int)),
            "floatBitsToUint" if float => ("as_type", of(Base::Uint)),
            "intBitsToFloat" if first.is_whole() && first.base == Base::Int => ("as_type", of(Base::Float)),
            "uintBitsToFloat" if first.is_whole() && first.base == Base::Uint => ("as_type", of(Base::Float)),
            "abs" if first.is_whole() && first.base == Base::Int => ("mag", first),
            "sign" if first.is_whole() && first.base == Base::Int => ("side", first),
            "packSnorm2x16" if first == vec(2) => ("pack_float_to_snorm2x16", UINT),
            "packUnorm2x16" if first == vec(2) => ("pack_float_to_unorm2x16", UINT),
            "packHalf2x16" if first == vec(2) => return Some((UINT, format!("as_type<uint>(half2({}))", one(args)))),
            "unpackSnorm2x16" if first == UINT => ("unpack_snorm2x16_to_float", vec(2)),
            "unpackUnorm2x16" if first == UINT => ("unpack_unorm2x16_to_float", vec(2)),
            "unpackHalf2x16" if first == UINT => return Some((vec(2), format!("float2(as_type<half2>({}))", one(args)))),
            "transpose" if first.is_plain() && first.is_matrix() => (name, Type::new(Base::Float, first.rows, first.cols)),
            "determinant" if first.is_plain() && first.is_matrix() && first.rows == first.cols => (name, FLOAT),
            "inverse" if first.is_plain() && first.is_matrix() && first.rows == first.cols => (name, first),
            _ => ("", first),
        };
        if !word.0.is_empty() {
            let (word, ty) = word;
            let text = one(args);
            return Some((ty, if word == "as_type" { format!("as_type<{}>({text})", name_of(ty)) } else { format!("{word}({text})") }));
        }
    }
    if let ("outerProduct", [a, b]) = (name, types) {
        if !float || a.rows < 2 || b.rows < 2 || b.base != Base::Float {
            return None;
        }
        let ty = Type::new(Base::Float, b.rows, a.rows);
        let y = args.pop()?.text();
        return Some((ty, format!("outer_of<{}>({}, {y})", name_of(ty), one(args))));
    }
    // Of ints, the later ones can be a single number for all parts.
    let fits = first.is_whole() && types.iter().skip(1).all(|t| *t == first || *t == Type::one(first.base));
    if fits && matches!((name, types.len()), ("min" | "max", 2) | ("clamp", 3)) && types.get(1) == types.last() {
        let mut texts = args.into_iter().zip(types).map(|(a, t)| a.wide(*t, first));
        let (x, y) = (texts.next()?, texts.next()?);
        return Some((first, match texts.next() {
            Some(z) => format!("min(max({x}, {y}), {z})"),
            None => format!("{name}({x}, {y})"),
        }));
    }
    if let ("mix", [a, b, c]) = (name, types) {
        if plain && a == b && *c == of(Base::Bool) {
            let c = args.pop()?.text();
            let b = args.pop()?.text();
            // Not `?:`, which has no vectors. All three always run, from the left.
            return Some((*a, format!("select({}, {b}, {c})", one(args))));
        }
    }
    builtins::call(name, types, args, stage, true, true)
}

/// The name that `texture2DLodEXT` and the like have in the newer version, if they fit the sampler.
pub fn plain_name(name: &str, types: &[Type]) -> Option<&'static str> {
    let of = types.first()?.base;
    let (plain, sampler) = match name {
        "texture2DLodEXT" => ("textureLod", Sampler::FLAT),
        "texture2DProjLodEXT" => ("textureProjLod", Sampler::FLAT),
        "textureCubeLodEXT" => ("textureLod", Sampler::CUBE),
        "texture2DGradEXT" => ("textureGrad", Sampler::FLAT),
        "texture2DProjGradEXT" => ("textureProjGrad", Sampler::FLAT),
        "textureCubeGradEXT" => ("textureGrad", Sampler::CUBE),
        _ => return None,
    };
    (of == Base::Sampler(sampler)).then_some(plain)
}

/// Reads a picture: `textureProjLodOffset` and all that has less in its name.
pub fn texture(name: &str, types: &[Type], args: Vec<Once>, stage: Stage) -> Option<(Type, String)> {
    let first = *types.first()?;
    let Base::Sampler(sampler) = first.base else { return None };
    if first.array > 0 || args.len() != types.len() {
        return None;
    }
    let mut args = types.iter().copied().zip(args.into_iter().map(Once::text));
    let (_, s) = args.next()?;
    let mut next = |ty: Type| args.next().filter(|a| a.0 == ty).map(|a| a.1);
    let shadow = sampler.reads == Reads::Shadow;
    let result = match sampler.reads {
        Reads::Float => vec(4),
        Reads::Int => Type::new(Base::Int, 1, 4),
        Reads::Uint => Type::new(Base::Uint, 1, 4),
        Reads::Shadow => FLOAT,
    };
    // Parts of a place, of a way to move it, and of a slope.
    let (size, moved, slope) = match sampler.form {
        Form::Flat => (2, 2, 2),
        Form::Cube => (3, 0, 3),
        Form::Layers => (3, 2, 2),
        Form::Solid => (3, 3, 3),
    };
    let whole = |n: u8| Type::new(Base::Int, 1, n);
    let code = if name == "textureSize" {
        let level = next(INT)?;
        let (word, n) = match sampler.form {
            Form::Flat | Form::Cube => ("extent2", 2),
            Form::Layers => ("extent_layers", 3),
            Form::Solid => ("extent_solid", 3),
        };
        (whole(n), format!("{word}({s}, {level})"))
    } else if let "texelFetch" | "texelFetchOffset" = name {
        if shadow || sampler.form == Form::Cube {
            return None;
        }
        let (at, level) = (next(whole(size))?, next(INT)?);
        let by = if name == "texelFetch" { String::new() } else { format!(", {}", next(whole(moved))?) };
        (result, format!("cell({s}, {at}, {level}{by})"))
    } else {
        let rest = name.strip_prefix("texture")?;
        let (rest, project) = rest.strip_prefix("Proj").map_or((rest, false), |r| (r, true));
        let (rest, offset) = rest.strip_suffix("Offset").map_or((rest, false), |r| (r, true));
        let (level, slopes) = match rest {
            "" => (false, false),
            "Lod" => (true, false),
            "Grad" => (false, true),
            _ => return None,
        };
        let parts = size + u8::from(shadow);
        let place = if project {
            // The last part is what the others are divided by; for flat pictures there can be one between that is not used.
            let ty = types.get(1).copied()?;
            let p = next(ty)?;
            match (sampler.form, shadow) {
                (Form::Flat, false) if ty == vec(3) || ty == vec(4) => format!("proj({p})"),
                (Form::Flat, true) | (Form::Solid, _) if ty == vec(4) => format!("proj3({p})"),
                _ => return None,
            }
        } else {
            next(vec(parts))?
        };
        // Metal has no level or slope for some depths, and GL has no function for them either.
        if shadow && (level && sampler.form != Form::Flat || slopes && sampler.form == Form::Cube) || offset && moved == 0 {
            return None;
        }
        let mut how = if level {
            format!(", level({})", next(FLOAT)?)
        } else if slopes {
            let word = match sampler.form {
                Form::Flat | Form::Layers => "gradient2d",
                Form::Cube => "gradientcube",
                Form::Solid => "gradient3d",
            };
            let x = next(vec(slope))?;
            format!(", {word}({x}, {})", next(vec(slope))?)
        } else if stage == Stage::Vertex {
            ", level(0.0f)".into()
        } else {
            String::new()
        };
        let by = if offset { format!(", near({})", next(whole(moved))?) } else { String::new() };
        if types.len() > 2 + usize::from(level) + 2 * usize::from(slopes) + usize::from(offset) {
            if level || slopes || stage == Stage::Vertex || shadow && sampler.form == Form::Layers {
                return None;
            }
            how = format!(", bias({})", next(FLOAT)?);
        }
        (result, format!("look({s}, {place}{how}{by})"))
    };
    args.next().is_none().then_some(code)
}
