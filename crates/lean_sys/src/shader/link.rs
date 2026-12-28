//! Puts a vertex and a fragment shader together: which varying goes where,
//! which uniforms script can set, and the entries that Metal calls.
//!
//! What differs from GL is dealt with here: Metal counts lines from the top, so
//! the vertex shader turns y around and line 0 of every picture is the
//! lowest one, as GL has it; and depth goes from 0 to 1, not from -1.

use std::fmt::Write;
use std::sync::Arc;

use super::blocks::{block_slot, Block, Member};
use super::glsl::{name_of, vec, Base, Port, Sampler, Shader, Type, FLOAT, LIMITS, TURNS};
use super::prelude;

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

/// A block of uniforms of a program.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    pub size: u32,
    pub members: Vec<Member>,
    /// Its number in the vertex and in the fragment shader; see [`block_slot`].
    pub at: [Option<u32>; 2],
}

/// What a program writes into buffers, for each vertex.
#[derive(Clone, Debug, PartialEq)]
pub struct Capture {
    pub name: String,
    pub ty: Type,
}

/// What [`link`] shall write into buffers: names of varyings, and whether each has a buffer of its own.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wanted<'a> {
    pub names: &'a [String],
    pub apart: bool,
}

/// The buffers of Metal that writing vertices needs: what to write, and where to.
pub const CAPTURE_SLOTS: [u32; 2] = [29, 30];
/// Buffers and numbers that a program can write at most.
pub const CAPTURES: usize = 4;
const CAPTURED: u32 = 64;

/// A program that can run. Only [`link`] and [`filler`] make one, so its text keeps to its arrays whoever has it.
#[derive(Clone, Debug)]
pub struct Linked {
    source: String,
    registers: [u32; 2],
    samplers: [Vec<Sampler>; 2],
    work: [u64; 2],
    groups: Vec<Group>,
    captures: Vec<Capture>,
    strides: Vec<u32>,
    outputs: Vec<Option<Base>>,
    version: u16,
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
    /// The samplers of both shaders.
    pub fn samplers(&self) -> &[Vec<Sampler>; 2] {
        &self.samplers
    }
    /// Words of the shader that one call of each goes through at most.
    pub fn work(&self) -> [u64; 2] {
        self.work
    }
    /// The blocks of uniforms. Each needs a buffer that is as long as it.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }
    /// What it writes into buffers. If that is something, there is a function `tf`.
    pub fn captures(&self) -> &[Capture] {
        &self.captures
    }
    /// Words for each vertex in each of these buffers.
    pub fn strides(&self) -> &[u32] {
        &self.strides
    }
    /// The kind of number of each color that it writes.
    pub fn outputs(&self) -> &[Option<Base>] {
        &self.outputs
    }
    /// 100 or 300.
    pub fn version(&self) -> u16 {
        self.version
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
    Linked { source: SOURCE.into(), registers: [1, 1], samplers: [Vec::new(), Vec::new()], work: [1, 1], groups: Vec::new(), captures: Vec::new(), strides: Vec::new(), outputs: vec![Some(Base::Float)], version: 100, attributes: Vec::new(), uniforms: Vec::new() }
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

/// The type of one register of it.
fn number(ty: Type) -> String {
    name_of(Type::new(ty.base, 1, ty.rows))
}

/// Gives every attribute that is used a location. `wanted` is what script has said.
fn locate(list: &[Port], wanted: &dyn Fn(&str) -> Option<u32>) -> Result<Vec<Input>, String> {
    let mut taken = [false; LIMITS.attributes as usize];
    let mut out: Vec<Input> = Vec::new();
    let mut open = Vec::new();
    for port in list.iter().filter(|p| p.used) {
        let Some(location) = port.location.or_else(|| wanted(&port.name)) else {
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
    let turn = "  uint left;\n  bool turn() { if (left == 0u) return false; left--; return true; }\n";
    let turn = if shader.free { turn } else { "" };
    format!("{}struct Shade {{\n  constant float4* u;\n{turn}{own}{}}};\n", shader.structs, shader.members)
}

/// Arguments of the entry for textures and blocks, and what puts them into the shader.
fn textures(shader: &Shader) -> (String, String, String) {
    let (mut args, mut code) = (String::new(), String::new());
    // They are there from the start: Metal makes a sampler of its own for one that is filled in later, and counts it.
    let mut start = String::from(".u = u");
    let mut open: Option<&str> = None;
    for i in 0..shader.blocks.len() as u32 {
        let _ = write!(args, ", constant float4* b{i} [[buffer({})]]", block_slot(shader.stage, i));
        let _ = writeln!(code, "  z.b{i} = b{i};");
    }
    if shader.free {
        let _ = writeln!(code, "  z.left = {TURNS}u;");
    }
    for (i, (sampler, member)) in shader.samplers.iter().enumerate() {
        let _ = write!(args, ", {} t{i} [[texture({i})]], sampler s{i} [[sampler({i})]]", sampler.texture());
        let (name, is_list) = member.split_once('[').map_or((member.as_str(), false), |(name, _)| (name, true));
        if open == Some(name) {
            let _ = write!(start, ", {{t{i}, s{i}}}");
            continue;
        }
        if open.is_some() {
            start.push_str("}}");
        }
        open = is_list.then_some(name);
        let _ = write!(start, ", .{name} = {}{{t{i}, s{i}}}", if is_list { "{{" } else { "" });
    }
    if open.is_some() {
        start.push_str("}}");
    }
    (args, code, start)
}

/// The blocks of both shaders. One that both have must be the same.
fn groups(shaders: [&Shader; 2]) -> Result<Vec<Group>, String> {
    let mut out: Vec<Group> = Vec::new();
    for (stage, shader) in shaders.iter().enumerate() {
        for (n, block) in shader.blocks.iter().enumerate() {
            let Block { name, size, members } = block.clone();
            let mut at = [None; 2];
            if let Some(known) = out.iter_mut().find(|g| g.name == name) {
                if known.size != size || known.members != members {
                    return Err(format!("the block '{name}' is not the same in both shaders"));
                }
                known.at[stage] = Some(n as u32);
                continue;
            }
            at[stage] = Some(n as u32);
            out.push(Group { name, size, members, at });
        }
    }
    Ok(out)
}

/// The colors that a fragment shader writes: members of the result, what fills them, and their kinds.
type Outputs = (String, String, Vec<Option<Base>>);

fn outputs(fragment: &Shader) -> Result<Outputs, String> {
    let (mut fields, mut fill, mut kinds) = (String::new(), String::new(), Vec::new());
    if fragment.version == 100 {
        for n in 0..fragment.data {
            let _ = writeln!(fields, "  float4 c{n} [[color({n})]];");
            let _ = writeln!(fill, "  out.c{n} = z.gl_FragData[{n}];");
        }
        return Ok((fields, fill, vec![Some(Base::Float); fragment.data as usize]));
    }
    if fragment.outputs.len() > 1 && fragment.outputs.iter().any(|o| o.location.is_none()) {
        return Err("each of many outputs needs a location".into());
    }
    kinds.resize(LIMITS.outputs as usize, None);
    for port in &fragment.outputs {
        for (i, part) in parts(&port.member, port.ty).into_iter().enumerate() {
            let n = port.location.unwrap_or(0) as usize + i;
            match kinds.get_mut(n) {
                Some(place @ None) => *place = Some(port.ty.base),
                _ => return Err(format!("the output '{}' has no place", port.name)),
            }
            let wide = name_of(Type::new(port.ty.base, 1, 4));
            let _ = writeln!(fields, "  {wide} c{n} [[color({n})]];");
            let value = match port.ty.rows {
                1 => format!("{wide}(z.{part}, 0, 0, 1)"),
                2 => format!("{wide}(z.{part}, 0, 1)"),
                3 => format!("{wide}(z.{part}, 1)"),
                _ => format!("z.{part}"),
            };
            let _ = writeln!(fill, "  out.c{n} = {value};");
        }
    }
    Ok((fields, fill, kinds))
}

/// Looks up what a program shall write. Returns that, the words of each buffer, and the code that writes a vertex.
fn captures(vertex: &Shader, wanted: Wanted) -> Result<(Vec<Capture>, Vec<u32>, String), String> {
    let (mut list, mut strides, mut code) = (Vec::<Capture>::new(), Vec::new(), String::new());
    if wanted.names.len() > if wanted.apart { CAPTURES } else { CAPTURED as usize } {
        return Err("too many varyings to write".into());
    }
    for name in wanted.names {
        let no = || format!("the varying '{name}' cannot be written");
        if list.iter().any(|c| c.name == *name) {
            return Err(no());
        }
        let (ty, member) = match name.as_str() {
            "gl_Position" => (vec(4), "gl_Position".to_owned()),
            "gl_PointSize" => (FLOAT, "gl_PointSize".to_owned()),
            _ => {
                let (base, index) = match name.strip_suffix(']').and_then(|n| n.split_once('[')) {
                    Some((base, index)) => (base, Some(index.parse::<u32>().map_err(|_| no())?)),
                    None => (name.as_str(), None),
                };
                let port = vertex.varyings.iter().find(|v| &*v.name == base).ok_or_else(no)?;
                match index {
                    Some(i) if i < port.ty.array => (port.ty.element(), format!("{}[{i}]", port.member)),
                    Some(_) => return Err(no()),
                    None => (port.ty, port.member.clone()),
                }
            }
        };
        if wanted.apart || strides.is_empty() {
            strides.push(0);
        }
        let buffer = strides.len() - 1;
        let Some(stride) = strides.last_mut() else { continue };
        for part in parts(&member, ty) {
            for r in 0..ty.rows {
                let side = if ty.rows == 1 { "" } else { [".x", ".y", ".z", ".w"][usize::from(r.min(3))] };
                let _ = writeln!(code, "  if (what.z == {buffer}u) to[at + {stride}u] = as_type<uint>(z.{part}{side});");
                *stride += 1;
            }
        }
        if *stride > CAPTURED || wanted.apart && *stride > 16 {
            return Err("too many varyings to write".into());
        }
        list.push(Capture { name: name.clone(), ty });
    }
    Ok((list, strides, code))
}

/// Links. The error is for `getProgramInfoLog`.
pub fn link(vertex: &Shader, fragment: &Shader, wanted: &dyn Fn(&str) -> Option<u32>, writes: Wanted) -> Result<Linked, String> {
    if vertex.version != fragment.version {
        return Err("the shaders have different versions of the language".into());
    }
    let is_new = vertex.version == 300;
    let groups = groups([vertex, fragment])?;
    let (captures, strides, write) = captures(vertex, writes)?;
    let (colors, color, kinds) = outputs(fragment)?;
    let attributes = locate(&vertex.attributes, wanted)?;
    let uniforms = uniforms([vertex, fragment])?;
    let (mut fields, mut give, mut take, mut n) = (String::new(), String::new(), String::new(), 0);
    for fragment_port in &fragment.varyings {
        let to = fragment_port;
        let from = vertex.varyings.iter().find(|v| v.name == to.name);
        if from.is_some_and(|f| f.ty != to.ty) {
            return Err(format!("the varying '{}' has two types", to.name));
        }
        if from.is_some_and(|f| (f.flat, f.centroid) != (to.flat, to.centroid)) {
            return Err(format!("the varying '{}' has different interpolation qualifiers", to.name));
        }
        if !to.used {
            continue;
        }
        let Some(from) = from else {
            return Err(format!("the varying '{}' is not in the vertex shader", to.name));
        };
        let ty = to.ty;
        for (from, to) in parts(&from.member, ty).iter().zip(parts(&to.member, ty)) {
            let how = match (fragment_port.flat || ty.base != Base::Float, fragment_port.centroid) {
                (true, _) => ", flat",
                (_, true) => ", centroid_perspective",
                _ => "",
            };
            let _ = write!(fields, "  {} r{n} [[user(r{n}){how}]];\n", number(ty));
            let _ = write!(give, "  out.r{n} = z.{from};\n");
            let _ = write!(take, "  z.{to} = in.r{n};\n");
            n += 1;
        }
    }
    let mut source = String::new();
    let own = if is_new { "  float4 gl_Position;\n  float gl_PointSize;\n  int gl_VertexID;\n  int gl_InstanceID;\n" } else { "  float4 gl_Position;\n  float gl_PointSize;\n" };
    let _ = write!(source, "namespace vx {{\n{}}}\n", shade(vertex, own));
    let mut own = String::from("  float4 gl_FragCoord;\n  bool gl_FrontFacing;\n  float2 gl_PointCoord;\n  float gl_FragDepth;\n");
    if !is_new {
        let _ = writeln!(own, "  array<float4, {}> gl_FragData;", fragment.data);
    }
    let _ = write!(source, "namespace fx {{\n{}}}\n", shade(fragment, &own));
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
    let (ids, id) = if is_new {
        ("uint vid [[vertex_id]], uint iid [[instance_id]], ", "  z.gl_VertexID = int(vid);\n  z.gl_InstanceID = int(iid);\n")
    } else {
        ("", "")
    };
    if !inputs.is_empty() {
        let _ = write!(source, "struct In {{\n{inputs}}};\n");
    }
    let (args, code, start) = textures(vertex);
    let start = format!(
        "constant float4* u [[buffer(0)]]{args}) {{\n  vx::Shade z = {{ {start} }};\n{code}{id}  z.gl_PointSize = 1.0f;\n{fill}  z.init();\n  z.{}();\n",
        vertex.main
    );
    let _ = write!(
        source,
        "vertex Out vs({stage_in}{ids}{start}  Out out;\n  float4 p = z.gl_Position;\n  out.position = float4(p.x, -p.y, (p.z + p.w) * 0.5f, p.w);\n\
         \x20 out.size = clamp(z.gl_PointSize, 0.0f, 511.0f);\n{give}  return out;\n}}\n"
    );
    if !captures.is_empty() {
        // `what`: the first vertex, how many each instance has, which buffer this is, and how many words it takes.
        // Nothing is written past the last of these.
        let words: String = strides.iter().enumerate().map(|(i, s)| format!("what.z == {i}u ? {s}u : ")).collect();
        let [how, to] = CAPTURE_SLOTS;
        let ids = if is_new { ids } else { "uint vid [[vertex_id]], uint iid [[instance_id]], " };
        let _ = write!(
            source,
            "vertex void tf({stage_in}{ids}constant uint4& what [[buffer({how})]], device uint* to [[buffer({to})]], {start}\
             \x20 uint words = {words}0u;\n  ulong all = (ulong(iid) * ulong(what.y) + ulong(vid - what.x)) * ulong(words);\n\
             \x20 if (words == 0u || all + ulong(words) > ulong(what.w)) return;\n  uint at = uint(all);\n{write}}}\n"
        );
    }
    let (args, code, start) = textures(fragment);
    let (deep, depth) = if fragment.depth {
        ("  float depth [[depth(any)]];\n", "  out.depth = saturate(z.gl_FragDepth);\n")
    } else {
        ("", "")
    };
    let is_empty = colors.is_empty() && deep.is_empty();
    let (result, end) = if is_empty {
        ("void", String::new())
    } else {
        let _ = write!(source, "struct Color {{\n{colors}{deep}}};\n");
        ("Color", format!("  Color out;\n{color}{depth}  return out;\n"))
    };
    let _ = write!(
        source,
        "fragment {result} fs(Seen in [[stage_in]], bool front [[front_facing]], float2 point [[point_coord]], constant float4* u [[buffer(0)]]{args}) {{\n\
         \x20 fx::Shade z = {{ {start} }};\n{code}  z.gl_FragCoord = in.position;\n  z.gl_FrontFacing = front;\n\
         \x20 z.gl_PointCoord = float2(point.x, 1.0f - point.y);\n{take}  z.init();\n  z.{}();\n{end}}}\n",
        fragment.main
    );
    let samplers = |s: &Shader| s.samplers.iter().map(|s| s.0).collect();
    let has_more = is_new || [vertex, fragment].iter().any(|s| s.wants_more);
    let source = prelude::needed(&source, has_more) + &source;
    Ok(Linked {
        source,
        attributes,
        uniforms,
        registers: [vertex.registers.max(1), fragment.registers.max(1)],
        samplers: [samplers(vertex), samplers(fragment)],
        groups,
        captures,
        strides,
        outputs: kinds,
        version: vertex.version,
        work: [vertex.work, fragment.work],
    })
}
