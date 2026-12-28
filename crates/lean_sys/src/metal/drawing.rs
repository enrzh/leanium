//! Tests that draw with what only the newer version of WebGL has.

use super::*;
use crate::shader::{link, tests_300::samples, translate, Wanted};

/// Those that take the places of the compiler come one after the other, see `tests`.
fn gpu() -> Option<(Gpu, MutexGuard<'static, ()>)> {
    let alone = tests::SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
    allow();
    let made = Gpu::open(&[Trouble::default()]);
    if made.is_none() {
        eprintln!("there is no graphics processor: nothing was tested");
    }
    made.map(|gpu| (gpu, alone))
}

fn linked(vertex: &str, fragment: &str, names: &[&str]) -> Linked {
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let head = "#version 300 es\nprecision highp float; precision highp int; precision highp sampler3D; precision highp sampler2DArray; precision highp usampler2D; precision highp sampler2DShadow;\n";
    let work = std::thread::Builder::new().stack_size(16 << 20);
    let (v, f) = (format!("{head}{vertex}"), format!("{head}{fragment}"));
    let run = move || {
        let (v, f) = (translate(Stage::Vertex, &v, &[], 300).unwrap(), translate(Stage::Fragment, &f, &[], 300).unwrap());
        link(&v, &f, &|_| None, Wanted { names: &names, apart: true }).unwrap()
    };
    work.spawn(run).unwrap().join().unwrap()
}

/// Three vertices that cover all.
const ALL: &str = "vec4 all() { return vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0); }";

fn setup(colors: &[Pixels]) -> Setup {
    let mut setup = Setup { inputs: Vec::new(), colors: [None; COLORS], depth: None, samples: 1, captures: false };
    for (place, pixels) in setup.colors.iter_mut().zip(colors) {
        *place = Some(Color { pixels: *pixels, blend: None, mask: [true; 4] });
    }
    setup
}

/// Draws three vertices, with constants that are all 0.
struct Scene<'a> {
    linked: &'a Linked,
    setup: Setup,
    target: Target<'a>,
    size: u32,
    sources: &'a [Source<'a>],
    blocks: [&'a [(&'a Buffer, usize)]; 2],
    textures: &'a [(&'a Texture, &'a Sampler)],
    instances: u32,
    shape: Shape,
}

impl<'a> Scene<'a> {
    fn new(linked: &'a Linked, setup: Setup, target: Target<'a>) -> Scene<'a> {
        Scene { linked, setup, target, size: 4, sources: &[], blocks: [&[]; 2], textures: &[], instances: 1, shape: Shape::Triangles }
    }

    fn run(&self, gpu: &mut Gpu, count: u32, capture: Option<(u32, &mut Buffer, usize, usize)>) -> Result<(), Refused> {
        let program = gpu.program(self.linked).unwrap();
        let pipeline = gpu.pipeline(&program, &self.setup).unwrap();
        let depth = gpu.depth_state(7, false, None).unwrap();
        let constants = self.linked.registers().map(|r| vec![0.0; r as usize * 4]);
        let draw = Draw {
            target: self.target,
            pipeline: &pipeline,
            depth: &depth,
            sources: self.sources,
            constants: [&constants[0], &constants[1]],
            blocks: self.blocks,
            textures: [&[], self.textures],
            viewport: [0.0, 0.0, self.size.into(), self.size.into(), 0.0, 1.0],
            scissor: [0, 0, self.size, self.size],
            cull: 0,
            front_is_left: false,
            blend_color: [0.0; 4],
            stencil: [0; 2],
            bias: [0.0; 2],
            shape: self.shape,
            vertices: Vertices::Row { first: 0, count },
            instances: self.instances,
        };
        match capture {
            Some((which, to, at, len)) => gpu.capture(&draw, which, to, at, len),
            None => gpu.draw(&draw),
        }
    }
}

const FIRST: Spot = Spot { level: 0, face: 0 };

#[test]
fn whatever_the_translator_makes_compiles() {
    let Some((mut gpu, _alone)) = gpu() else { return };
    let all = std::thread::Builder::new().stack_size(16 << 20).spawn(samples).unwrap().join().unwrap();
    for (i, linked) in all.iter().enumerate() {
        gpu.program(linked).map(drop).unwrap_or_else(|e| panic!("{i}: {e}\n{}", linked.source()));
    }
}

#[test]
fn pictures_of_every_kind_hold_what_they_get() {
    let Some((mut gpu, _alone)) = gpu() else { return };
    for pixels in Pixels::LIST {
        for (form, deep) in [(Form::Flat, 1), (Form::Cube, 1), (Form::Layers, 9), (Form::Solid, 3)] {
            let plan = Plan { form, deep, levels: 3, ..Plan::flat(*pixels, 24, 24) };
            let made = gpu.make(&plan);
            if form == Form::Solid && (pixels.has_depth() || pixels.is_packed()) {
                assert_eq!(made.err(), Some(Refused::Wrong), "{pixels:?}");
                continue;
            }
            let texture = made.unwrap_or_else(|e| panic!("{pixels:?} {form:?}: {e:?}"));
            if pixels.has_stencil() {
                continue;
            }
            let last = match form {
                Form::Flat => 0,
                Form::Cube => 5,
                Form::Layers => 8,
                Form::Solid => 2,
            };
            let at = Spot { level: 0, face: last };
            let bytes: Vec<u8> = (0..pixels.size(24, 24)).map(|i| (i % 60) as u8).collect();
            gpu.upload(&texture, at, [0, 0, 24, 24], 1, &bytes).unwrap();
            if !pixels.has_depth() && !pixels.is_packed() {
                assert_eq!(gpu.read(&texture, at, [0, 0, 24, 24]).unwrap(), bytes, "{pixels:?} {form:?}");
                let small = gpu.read(&texture, Spot { level: 2, face: 0 }, [0, 0, 6, 6]).unwrap();
                assert!(small.iter().all(|b| *b == 0), "{pixels:?}");
            }
        }
    }
    gpu.finish().unwrap();
    let mut no = |plan: Plan| assert_eq!(gpu.make(&plan).err(), Some(Refused::Wrong), "{plan:?}");
    let flat = Plan::flat(Pixels::Rgba8, 4, 4);
    no(Plan { form: Form::Solid, width: 4096, ..flat });
    no(Plan { form: Form::Layers, deep: 0, ..flat });
    no(Plan { deep: 2, ..flat });
    no(Plan { samples: 3, ..flat });
    no(Plan { samples: 4, levels: 2, ..flat });
    no(Plan { form: Form::Layers, deep: u32::MAX, ..flat });
}

#[test]
fn many_colors_and_kinds_at_once() {
    let Some((mut gpu, _alone)) = gpu() else { return };
    let linked = linked(
        &format!("{ALL} void main() {{ gl_Position = all(); }}"),
        "layout(std140) uniform B { vec4 tint; uvec2 n; } b; layout(location = 0) out vec4 a; layout(location = 1) out uvec4 c; layout(location = 3) out vec4 d;
         void main() { a = b.tint; c = uvec4(b.n, 7u, gl_FragCoord.x); d = vec4(-2.5); }",
        &[],
    );
    let kinds = [Pixels::Rgba8, Pixels::Rgba16U, Pixels::Rgba8, Pixels::R32F];
    let pictures: Vec<Texture> = kinds.iter().map(|p| gpu.make(&Plan::flat(*p, 4, 4)).unwrap()).collect();
    let mut target = Target::default();
    for (place, picture) in target.colors.iter_mut().zip(&pictures) {
        *place = Some((picture, FIRST));
    }
    let mut bytes = vec![0; 256];
    bytes.extend([1.0f32, 0.0, 0.0, 1.0].iter().flat_map(|v| v.to_le_bytes()));
    bytes.extend([9u32, 70_000, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
    let buffer = gpu.buffer_with(&bytes).unwrap();
    let mut scene = Scene::new(&linked, setup(&kinds), target);
    let blocks = [(&buffer, 256)];
    scene.blocks = [&[], &blocks];
    scene.run(&mut gpu, 3, None).unwrap();
    assert_eq!(gpu.read(&pictures[0], FIRST, [1, 1, 1, 1]).unwrap(), [255, 0, 0, 255]);
    let words: Vec<u16> = gpu.read(&pictures[1], FIRST, [2, 1, 1, 1]).unwrap().chunks(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!((words[0], words[2], words[3]), (9, 7, 2));
    assert_eq!(gpu.read(&pictures[2], FIRST, [1, 1, 1, 1]).unwrap(), [0; 4], "what is not written stays");
    assert_eq!(gpu.read(&pictures[3], FIRST, [0, 0, 1, 1]).unwrap(), (-2.5f32).to_le_bytes());
    // A block that is not all there.
    let blocks = [(&buffer, 512)];
    scene.blocks = [&[], &blocks];
    assert_eq!(scene.run(&mut gpu, 3, None), Err(Refused::Wrong));
    let program = gpu.program(&linked).unwrap();
    assert!(gpu.pipeline(&program, &setup(&[Pixels::Rgba8U])).is_err(), "another kind of number");
    // The same picture twice.
    let mut twice = Target::color(&pictures[0], FIRST);
    twice.colors[2] = twice.colors[0];
    assert!(twice.size().is_none());
}

#[test]
fn instances_and_captures() {
    let Some((mut gpu, _alone)) = gpu() else { return };
    let linked = linked(
        "layout(location = 0) in vec2 a; layout(location = 2) in ivec2 b; out vec2 sum; flat out int id; void main() { sum = a + vec2(b); id = gl_InstanceID * 10 + gl_VertexID; gl_Position = vec4(0.0); }",
        "void main() { }",
        &["sum", "id"],
    );
    let each = gpu.buffer_with(&[1.0f32, 2.0, 3.0, 4.0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()).unwrap();
    let some = gpu.buffer_with(&[100i32, 200, -5, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()).unwrap();
    let mut to = gpu.buffer(4 * 14).unwrap();
    let mut plan = setup(&[]);
    plan.captures = true;
    plan.inputs = vec![
        Fetch { location: 0, format: Format { number: Number::Float, count: 2 }, stride: 8, every: 0 },
        Fetch { location: 2, format: Format { number: Number::WholeI32, count: 2 }, stride: 8, every: 2 },
    ];
    let sources = [Source::Buffer(&each, 0), Source::Buffer(&some, 0)];
    let mut scene = Scene::new(&linked, plan, Target::default());
    scene.sources = &sources;
    scene.shape = Shape::Points;
    scene.size = 0; // Empty viewport and scissor do not suppress feedback.
    scene.instances = 4;
    // Room for six of the eight, after two that stay as they are.
    scene.run(&mut gpu, 2, Some((0, &mut to, 8, 48))).unwrap();
    assert!(to.bytes().is_empty(), "it is still written to");
    gpu.settle(&to).unwrap();
    let floats = |b: &Buffer| b.bytes().chunks(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect::<Vec<_>>();
    assert_eq!(floats(&to), [0.0, 0.0, 101.0, 202.0, 103.0, 204.0, 101.0, 202.0, 103.0, 204.0, -4.0, 2.0, -2.0, 4.0]);
    scene.run(&mut gpu, 2, Some((1, &mut to, 0, 32))).unwrap();
    gpu.settle(&to).unwrap();
    let ids: Vec<i32> = to.bytes().chunks(4).take(8).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    assert_eq!(ids, [0, 1, 10, 11, 20, 21, 30, 31]);
    assert_eq!(scene.run(&mut gpu, 2, Some((2, &mut to, 0, 32))), Err(Refused::Wrong));
    assert_eq!(scene.run(&mut gpu, 2, Some((0, &mut to, 32, 32))), Err(Refused::Wrong));
    // One instance more than there are numbers for.
    scene.instances = 5;
    assert_eq!(scene.run(&mut gpu, 2, Some((0, &mut to, 0, 32))), Err(Refused::Wrong));
}

#[test]
fn many_samples_become_one_and_depths_are_read() {
    let Some((mut gpu, _alone)) = gpu() else { return };
    let half = linked("void main() { gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.5, 1.0); }", "out vec4 c; void main() { c = vec4(1.0); }", &[]);
    let many = |pixels| Plan { samples: 4, ..Plan::flat(pixels, 4, 4) };
    let (color, depth) = (gpu.make(&many(Pixels::Rgba8)).unwrap(), gpu.make(&many(Pixels::Depth32F)).unwrap());
    let target = Target { depth: Some((&depth, FIRST)), ..Target::color(&color, FIRST) };
    let mut plan = setup(&[Pixels::Rgba8]);
    (plan.samples, plan.depth) = (4, Some(Pixels::Depth32F));
    Scene::new(&half, plan, target).run(&mut gpu, 3, None).unwrap();
    let one = gpu.texture(Form::Flat, 4, 4, 1).unwrap();
    gpu.resolve(&color, &one, FIRST).unwrap();
    // The line goes through the pixels on the diagonal.
    let edge = gpu.read(&one, FIRST, [0, 0, 4, 4]).unwrap();
    assert!(edge.iter().all(|b| *b == 255), "{edge:?}");
    assert_eq!(gpu.read(&color, FIRST, [0, 0, 1, 1]).err(), Some(Refused::Wrong));
    // Depths as numbers and as a comparison.
    let depth = gpu.make(&Plan::flat(Pixels::Depth32F, 2, 2)).unwrap();
    let bytes: Vec<u8> = [0.25f32, 0.5, 0.75, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    gpu.upload(&depth, FIRST, [0, 0, 2, 2], 1, &bytes).unwrap();
    let reads = linked(
        &format!("{ALL} void main() {{ gl_Position = all(); }}"),
        "uniform sampler2D d; uniform sampler2DShadow s; out vec4 c; void main() { c = vec4(texelFetch(d, ivec2(1, 0), 0).x, texture(s, vec3(0.25, 0.25, 0.3)), texture(s, vec3(0.75, 0.75, 0.3)), texelFetch(d, ivec2(0, 2), 0).w); }",
        &[],
    );
    let plain = gpu.sampler(&Reading::plain(0, 0, 0, [0; 3])).unwrap();
    let compares = gpu.sampler(&Reading { compare: Some(3), ..Reading::plain(0, 0, 0, [0; 3]) }).unwrap();
    let textures = [(&depth, &plain), (&depth, &compares)];
    let mut scene = Scene::new(&reads, setup(&[Pixels::Rgba8]), Target::color(&one, FIRST));
    scene.textures = &textures;
    scene.run(&mut gpu, 3, None).unwrap();
    assert_eq!(gpu.read(&one, FIRST, [0, 0, 1, 1]).unwrap(), [128, 0, 255, 0]);
}

#[test]
fn slices_and_levels_can_stand_alone() {
    let Some((mut gpu, _alone)) = gpu() else { return };
    let solid = gpu.make(&Plan { form: Form::Solid, deep: 4, levels: 3, ..Plan::flat(Pixels::Rgba8, 4, 4) }).unwrap();
    let layers = gpu.make(&Plan { form: Form::Layers, deep: 3, levels: 2, ..Plan::flat(Pixels::Rgba8, 4, 4) }).unwrap();
    let red = [Some([1.0, 0.0, 0.0, 1.0]), None, None, None, None, None, None, None];
    gpu.clear(&Target::color(&solid, Spot { level: 1, face: 1 }), &red, None, None).unwrap();
    gpu.clear(&Target::color(&layers, Spot { level: 0, face: 2 }), &red, None, None).unwrap();
    gpu.shrink(&layers).unwrap();
    let two = [[9u8, 9, 9, 9], [8; 4]].concat();
    gpu.upload(&solid, Spot { level: 1, face: 0 }, [1, 1, 1, 1], 2, &two).unwrap();
    gpu.copy(&layers, Spot { level: 0, face: 2 }, [0, 0, 2, 2], &solid, Spot { level: 0, face: 3 }, [2, 2]).unwrap();
    let mut pixel = |t: &Texture, level, face, x, y| gpu.read(t, Spot { level, face }, [x, y, 1, 1]).unwrap()[0];
    assert_eq!([pixel(&solid, 1, 1, 0, 0), pixel(&solid, 1, 1, 1, 1), pixel(&solid, 1, 0, 1, 1), pixel(&solid, 1, 0, 0, 0)], [255, 8, 9, 0]);
    assert_eq!([pixel(&layers, 1, 2, 0, 0), pixel(&layers, 1, 1, 0, 0), pixel(&solid, 0, 3, 3, 3), pixel(&solid, 0, 3, 1, 1)], [255, 0, 255, 0]);
    let part = gpu.part(&layers, 1..2, Some(2)).unwrap();
    assert_eq!((part.size(), part.levels(), gpu.read(&part, FIRST, [1, 1, 1, 1]).unwrap()[0]), ((2, 2), 1, 255));
    assert!(gpu.part(&solid, 0..1, Some(0)).is_err() && gpu.part(&layers, 1..3, None).is_err() && gpu.part(&layers, 0..1, Some(3)).is_err());
    let reads = linked(
        &format!("{ALL} void main() {{ gl_Position = all(); }}"),
        "uniform sampler3D s; uniform sampler2DArray l; out vec4 c; void main() { c = vec4(textureLod(s, vec3(0.2, 0.2, 0.9), 0.0).x, texture(l, vec3(0.5, 0.5, 1.6)).x, textureSize(s, 0).z, texture(l, vec3(0.5, 0.5, 0.0)).x); }",
        &[],
    );
    let part = gpu.part(&solid, 1..3, None).unwrap();
    let plain = gpu.sampler(&Reading::plain(0, 0, 1, [0, 2, 3])).unwrap();
    let textures = [(&part, &plain), (&layers, &plain)];
    let one = gpu.make(&Plan::flat(Pixels::Rgba16F, 4, 4)).unwrap();
    let mut scene = Scene::new(&reads, setup(&[Pixels::Rgba16F]), Target::color(&one, FIRST));
    scene.textures = &textures;
    scene.run(&mut gpu, 3, None).unwrap();
    let halves: Vec<u16> = gpu.read(&one, FIRST, [0, 0, 1, 1]).unwrap().chunks(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!(halves, [0x3c00, 0x3c00, 0x4000, 0]);
}

#[test]
fn a_query_says_whether_something_was_seen() {
    let Some((mut gpu, _alone)) = gpu() else { return };
    let linked = linked(&format!("{ALL} void main() {{ gl_Position = all(); }}"), "out vec4 c; void main() { if (gl_FragCoord.x > 2.0) discard; c = vec4(1.0); }", &[]);
    let one = gpu.texture(Form::Flat, 4, 4, 1).unwrap();
    let mut seen = Vec::new();
    for count in [3, 0] {
        let mut query = gpu.query().unwrap();
        gpu.begin(&query).unwrap();
        assert_eq!(gpu.begin(&query), Err(Refused::Wrong));
        // Fill more than a buffer with empty passes after the draw.
        Scene::new(&linked, setup(&[Pixels::Rgba8]), Target::color(&one, FIRST)).run(&mut gpu, count, None).unwrap();
        gpu.read(&one, FIRST, [0, 0, 1, 1]).unwrap();
        gpu.clear(&Target::color(&one, FIRST), &[Some([0.0; 4]); COLORS], None, None).unwrap();
        autoreleasepool(|_| {
            for _ in 0..=PLACES {
                gpu.pass(&Target::color(&one, FIRST), &[None; COLORS], None, None).unwrap();
            }
        });
        gpu.stop(&mut query);
        let mark = gpu.mark();
        assert!(!gpu.is_done(mark) && gpu.answer(&query).is_none());
        gpu.finish().unwrap();
        assert!(gpu.is_done(mark));
        seen.push(gpu.answer(&query));
        assert_eq!(gpu.begin(&query), Err(Refused::Wrong), "once only");
    }
    assert_eq!(seen, [Some(true), Some(false)]);
}
