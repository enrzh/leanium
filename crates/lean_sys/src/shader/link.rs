//! Puts a vertex and a fragment shader together: which varying goes where,
//! which uniforms script can set, and the entries that Metal calls.
//!
//! What differs from GL is dealt with here: Metal counts lines from the top, so
//! the vertex shader turns y around and line 0 of every picture is the
//! lowest one, as GL has it; and depth goes from 0 to 1, not from -1.

use std::fmt::Write;
use std::sync::Arc;

use super::builtins::PRELUDE;
use super::glsl::{Base, Port, Shader, Type, LIMITS};

/// A uniform of a program.
#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    pub name: String,
    pub ty: Type,
    /// Its first register in the vertex and in the fragment shader; for samplers their
    /// first unit there.
    pub at: [Option<u32>; 2],
}

/// An attribute of a program.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub name: Arc<str>,
    pub ty: Type,
    pub location: u32,
}

/// A program that can run. Only [`link`] and [`filler`] make one, so its text keeps to its arrays whoever has it.
#[derive(Clone, Debug)]
pub struct Linked {
    source: String,
    registers: [u32; 2],
    samplers: [Vec<bool>; 2],
    work: [u64; 2],
    pub attributes: Vec<Input>,
    pub uniforms: Vec<Active>,
}

impl Linked {
    /// For Metal. The functions are `vs` and `fs`.
    pub fn source(&self) -> &str {
        &self.source
    }
    /// Registers of both shaders, at least one.
    pub fn registers(&self) -> [u32; 2] {
        self.registers
    }
    /// Whether each sampler of both shaders is a cube.
    pub fn samplers(&self) -> &[Vec<bool>; 2] {
        &self.samplers
    }
    /// Words of the shader that one call of each goes through at most.
    pub fn work(&self) -> [u64; 2] {
        self.work
    }
}

/// Fills all of a target with the color of the fragment shader's register, at the depth of the vertex shader's
/// one. For clearing a part of it, with three vertices.
pub fn filler() -> Linked {
    const SOURCE: &str = "#include <metal_stdlib>\nusing namespace metal;\n\
struct Out { float4 position [[position]]; };\n\
vertex Out vs(uint i [[vertex_id]], constant float4* u [[buffer(0)]]) {\n\
  Out out;\n  out.position = float4(i == 1 ? 3.0f : -1.0f, i == 2 ? 3.0f : -1.0f, u[0].x, 1.0f);\n  return out;\n}\n\
fragment float4 fs(Out in [[stage_in]], constant float4* u [[buffer(0)]]) {\n  return u[0];\n}\n";
    Linked { source: SOURCE.into(), registers: [1, 1], samplers: [Vec::new(), Vec::new()], work: [1, 1], attributes: Vec::new(), uniforms: Vec::new() }
}

fn slots(ty: Type) -> u32 {
    u32::from(ty.cols) * ty.array.max(1)
}

/// The texts that name each register of a varying or an attribute.
fn parts(member: &str, ty: Type) -> Vec<String> {
    let columns = |of: String| -> Vec<String> {
        if ty.is_matrix() {
            (0..ty.cols).map(|c| format!("{of}[{c}]")).collect()
        } else {
            vec![of]
        }
    };
    if ty.array > 0 {
        (0..ty.array).flat_map(|i| columns(format!("{member}[{i}]"))).collect()
    } else {
        columns(member.to_owned())
    }
}

fn number(ty: Type) -> String {
    if ty.rows == 1 { "float".into() } else { format!("float{}", ty.rows) }
}

/// Gives every attribute that is used a location. `wanted` is what script has said.
fn locate(list: &[Port], wanted: &dyn Fn(&str) -> Option<u32>) -> Result<Vec<Input>, String> {
    let mut taken = [false; LIMITS.attributes as usize];
    let mut out: Vec<Input> = Vec::new();
    let mut open = Vec::new();
    for port in list.iter().filter(|p| p.used) {
        let Some(location) = wanted(&port.name) else {
            open.push(port);
            continue;
        };
        let end = location.saturating_add(slots(port.ty));
        let Some(place) = taken.get_mut(location as usize..end as usize) else {
            return Err(format!("the attribute '{}' has no such location", port.name));
        };
        if place.contains(&true) {
            return Err(format!("the attribute '{}' has the location of another one", port.name));
        }
        place.fill(true);
        out.push(Input { name: port.name.clone(), ty: port.ty, location });
    }
    // Large ones first, so that small ones fill the holes.
    open.sort_by_key(|p| std::cmp::Reverse(slots(p.ty)));
    for port in open {
        let size = slots(port.ty) as usize;
        let Some(at) = taken.windows(size).position(|w| !w.contains(&true)) else {
            return Err("there are too many attributes".into());
        };
        taken[at..at + size].fill(true);
        out.push(Input { name: port.name.clone(), ty: port.ty, location: at as u32 });
    }
    Ok(out)
}

fn uniforms(shaders: [&Shader; 2]) -> Result<Vec<Active>, String> {
    let mut out: Vec<Active> = Vec::new();
    for (stage, shader) in shaders.iter().enumerate() {
        for u in &shader.uniforms {
            // Also of those that are not used the types must be the same.
            let other = shaders[1 - stage].uniforms.iter().find(|o| o.name == u.name);
            if other.is_some_and(|o| o.ty != u.ty && !matches!(u.ty.base, Base::Struct(_))) {
                return Err(format!("the uniform '{}' has two types", u.name));
            }
            if !u.used {
                continue;
            }
            let known = out.iter().position(|a| a.name == u.name);
            let at = known.unwrap_or(out.len());
            if known.is_none() {
                out.push(Active { name: u.name.clone(), ty: u.ty, at: [None; 2] });
            }
            if let Some(a) = out.get_mut(at) {
                a.at[stage] = Some(u.at);
            }
        }
    }
    Ok(out)
}

/// The members that the entry fills in.
fn shade(shader: &Shader, own: &str) -> String {
    format!("{}struct Shade {{\n  constant float4* u;\n{own}{}}};\n", shader.structs, shader.members)
}

/// Arguments of the entry for textures, and what puts them into the shader.
fn textures(shader: &Shader) -> (String, String) {
    let (mut args, mut code) = (String::new(), String::new());
    for (i, (cube, member)) in shader.samplers.iter().enumerate() {
        let kind = if *cube { "texturecube" } else { "texture2d" };
        let _ = write!(args, ", {kind}<float> t{i} [[texture({i})]], sampler s{i} [[sampler({i})]]");
        let _ = write!(code, "  z.{member}.t = t{i}; z.{member}.s = s{i};\n");
    }
    (args, code)
}

/// Links. The error is for `getProgramInfoLog`.
pub fn link(vertex: &Shader, fragment: &Shader, wanted: &dyn Fn(&str) -> Option<u32>) -> Result<Linked, String> {
    let attributes = locate(&vertex.attributes, wanted)?;
    let uniforms = uniforms([vertex, fragment])?;
    let (mut fields, mut give, mut take, mut n) = (String::new(), String::new(), String::new(), 0);
    for to in &fragment.varyings {
        let from = vertex.varyings.iter().find(|v| v.name == to.name);
        if from.is_some_and(|f| f.ty != to.ty) {
            return Err(format!("the varying '{}' has two types", to.name));
        }
        if !to.used {
            continue;
        }
        let Some(from) = from else {
            return Err(format!("the varying '{}' is not in the vertex shader", to.name));
        };
        let ty = to.ty;
        for (from, to) in parts(&from.member, ty).iter().zip(parts(&to.member, ty)) {
            let _ = write!(fields, "  {} r{n} [[user(r{n})]];\n", number(ty));
            let _ = write!(give, "  out.r{n} = z.{from};\n");
            let _ = write!(take, "  z.{to} = in.r{n};\n");
            n += 1;
        }
    }
    let mut source = String::from(PRELUDE);
    let own = "  float4 gl_Position;\n  float gl_PointSize;\n";
    let _ = write!(source, "namespace vx {{\n{}}}\n", shade(vertex, own));
    let own = "  float4 gl_FragCoord;\n  bool gl_FrontFacing;\n  float2 gl_PointCoord;\n  array<float4, 1> gl_FragData;\n";
    let _ = write!(source, "namespace fx {{\n{}}}\n", shade(fragment, own));
    let _ = write!(source, "struct Out {{\n  float4 position [[position, invariant]];\n  float size [[point_size]];\n{fields}}};\n");
    let _ = write!(source, "struct Seen {{\n  float4 position [[position]];\n{fields}}};\n");
    let (mut inputs, mut fill) = (String::new(), String::new());
    for a in &attributes {
        let member = vertex.attributes.iter().find(|p| p.name == a.name).map_or("", |p| &p.member);
        for (i, part) in parts(member, a.ty).iter().enumerate() {
            let at = a.location + i as u32;
            let _ = write!(inputs, "  {} a{at} [[attribute({at})]];\n", number(a.ty));
            let _ = write!(fill, "  z.{part} = in.a{at};\n");
        }
    }
    let stage_in = if inputs.is_empty() { "" } else { "In in [[stage_in]], " };
    if !inputs.is_empty() {
        let _ = write!(source, "struct In {{\n{inputs}}};\n");
    }
    let (args, code) = textures(vertex);
    let _ = write!(
        source,
        "vertex Out vs({stage_in}constant float4* u [[buffer(0)]]{args}) {{\n  vx::Shade z = {{}};\n  z.u = u;\n{code}  z.gl_PointSize = 1.0f;\n\
         {fill}  z.init();\n  z.{}();\n  Out out;\n  float4 p = z.gl_Position;\n  out.position = float4(p.x, -p.y, (p.z + p.w) * 0.5f, p.w);\n\
         \x20 out.size = clamp(z.gl_PointSize, 0.0f, 511.0f);\n{give}  return out;\n}}\n",
        vertex.main
    );
    let (args, code) = textures(fragment);
    let _ = write!(
        source,
        "fragment float4 fs(Seen in [[stage_in]], bool front [[front_facing]], float2 point [[point_coord]], constant float4* u [[buffer(0)]]{args}) {{\n\
         \x20 fx::Shade z = {{}};\n  z.u = u;\n{code}  z.gl_FragCoord = in.position;\n  z.gl_FrontFacing = front;\n\
         \x20 z.gl_PointCoord = float2(point.x, 1.0f - point.y);\n{take}  z.init();\n  z.{}();\n  return z.gl_FragData[0];\n}}\n",
        fragment.main
    );
    let kinds = |s: &Shader| s.samplers.iter().map(|s| s.0).collect();
    Ok(Linked {
        source,
        attributes,
        uniforms,
        registers: [vertex.registers.max(1), fragment.registers.max(1)],
        samplers: [kinds(vertex), kinds(fragment)],
        work: [vertex.work, fragment.work],
    })
}
