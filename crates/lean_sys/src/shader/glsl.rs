//! Translates a shader from GLSL ES 1.00 or 3.00 to the language of Metal.
//!
//! One pass reads, checks and writes. The page's text never gets into the
//! result: names are numbered, numbers are printed anew. What the result can
//! do is bounded: no index leaves its array, every variable begins with zeros, and
//! every loop has a number of rounds that is known here (the rules of appendix
//! A of the language, which WebGL makes a must). GLSL ES 3.00 has loops of any
//! kind. Those whose rounds are not known here all count down one number together,
//! [`TURNS`] for a call of the shader, and end when it is used up.
//!
//! Two rules hold the size of the result and the count of its work together:
//! - Every expression of the shader is in the result once. Where its value is needed
//!   more than once, and for every index, it goes into a variable first ([`Reader::once`],
//!   [`Expr::before`]). So a call that was counted once runs once.
//! - No sum, product or index of ints is left to what Metal does with those that
//!   are too large, as a compiler may conclude from it that a check is not needed.
//!
//! The shader becomes the members of a struct `Shade`, so that its functions
//! see its variables. [`link`](super::link) puts an entry around it.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;

use super::{blocks, builtins, builtins3};
pub(super) use super::lex::fault;
use super::lex::{read, show, Fault, Source, Tok, Word};

/// Brackets, blocks and signs within each other.
const MAX_DEPTH: usize = 240;
/// Bytes of one expression in the result, and of all of it.
const MAX_EXPR: usize = 32 << 10;
const MAX_CODE: usize = 2 << 20;
/// Bytes of the result for every word of the shader, and for the shader as such.
const CODE_PER_WORD: usize = 128;
const CODE_ANYWAY: usize = 32 << 10;
/// Rounds of all loops for one call of the shader, and words when all functions are
/// put into their callers.
const MAX_ROUNDS: u64 = 1 << 20;
const MAX_INLINE: u64 = 1 << 18;
/// Bytes of all variables of a shader. As no function calls itself, no more of them live at
/// once. Metal takes much more, but each of thousands of threads has its own.
const MAX_MEMORY: u64 = 64 << 10;
/// Signs of a sum after which what there is goes into a variable. Each is a bracket within another in the result, of
/// which the compiler takes 256.
const SIGNS: usize = 32;
/// Rounds of all loops together whose end is not known before, for one call of the shader.
pub(super) const TURNS: u32 = 1 << 16;
/// So many of them are taken for the work of a shader. This is a guess: most have a few.
const LIKELY_TURNS: u64 = 64;
/// Clearing or copying so many bytes counts as a round.
const ROUND: u64 = 256;
/// Elements of an array.
const MAX_ARRAY: u32 = 4096;
/// Functions, structs, or variables at one place.
const MAX_THINGS: usize = 2048;

/// What a shader may use.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub attributes: u32,
    pub varyings: u32,
    pub uniforms: u32,
    pub textures: u32,
    /// Blocks of uniforms in one shader, and bytes of one.
    pub blocks: u32,
    pub block_size: u32,
    /// Colors that a fragment shader writes.
    pub outputs: u32,
}

pub const LIMITS: Limits =
    Limits { attributes: 16, varyings: 15, uniforms: 1024, textures: 16, blocks: 12, block_size: 64 << 10, outputs: 8 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    Void,
    Bool,
    Int,
    Uint,
    Float,
    Sampler(Sampler),
    Struct(u16),
}

/// The form of a picture that a program reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Form {
    Flat,
    Cube,
    /// Many flat ones.
    Layers,
    Solid,
}

/// What reading it gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reads {
    Float,
    Int,
    Uint,
    /// Whether a depth is in front of it.
    Shadow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sampler {
    pub form: Form,
    pub reads: Reads,
}

impl Sampler {
    pub const FLAT: Sampler = Sampler { form: Form::Flat, reads: Reads::Float };
    pub const CUBE: Sampler = Sampler { form: Form::Cube, reads: Reads::Float };

    /// `sampler2D` and the like. Those after the first two are for the newer version only.
    fn new(word: &str) -> Option<Sampler> {
        let (reads, rest) = match word.as_bytes().first()? {
            b'i' => (Reads::Int, word.get(1..)?),
            b'u' => (Reads::Uint, word.get(1..)?),
            _ => match word.strip_suffix("Shadow") {
                Some(rest) => (Reads::Shadow, rest),
                None => (Reads::Float, word),
            },
        };
        let form = match rest {
            "sampler2D" => Form::Flat,
            "samplerCube" => Form::Cube,
            "sampler2DArray" => Form::Layers,
            "sampler3D" if reads != Reads::Shadow => Form::Solid,
            _ => return None,
        };
        Some(Sampler { form, reads })
    }

    /// The name of its struct in the result.
    fn name(self) -> String {
        let form = match self.form {
            Form::Flat => "Flat",
            Form::Cube => "Cube",
            Form::Layers => "Layers",
            Form::Solid => "Solid",
        };
        let reads = match self.reads {
            Reads::Float => "",
            Reads::Int => "I",
            Reads::Uint => "U",
            Reads::Shadow => "S",
        };
        format!("{form}{reads}")
    }

    /// The type of the picture in Metal.
    pub(super) fn texture(self) -> String {
        let form = match self.form {
            Form::Flat => "2d",
            Form::Cube => "cube",
            Form::Layers => "2d_array",
            Form::Solid => "3d",
        };
        match self.reads {
            Reads::Float => format!("texture{form}<float>"),
            Reads::Int => format!("texture{form}<int>"),
            Reads::Uint => format!("texture{form}<uint>"),
            Reads::Shadow => format!("depth{form}<float>"),
        }
    }
}

/// `cols` is more than 1 for matrices only, `rows` is 1 for a single number,
/// `array` is 0 for what is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Type {
    pub base: Base,
    pub cols: u8,
    pub rows: u8,
    pub array: u32,
}

impl Type {
    pub const fn new(base: Base, cols: u8, rows: u8) -> Type {
        Type { base, cols, rows, array: 0 }
    }
    pub const fn one(base: Base) -> Type {
        Type::new(base, 1, 1)
    }
    pub fn element(self) -> Type {
        Type { array: 0, ..self }
    }
    pub fn is_sampler(self) -> bool {
        matches!(self.base, Base::Sampler(_))
    }
    pub fn is_matrix(self) -> bool {
        self.cols > 1
    }
    pub fn is_plain(self) -> bool {
        self.array == 0 && matches!(self.base, Base::Bool | Base::Int | Base::Uint | Base::Float)
    }
    pub fn is_scalar(self) -> bool {
        self.is_plain() && self.rows == 1
    }
    pub fn is_numeric(self) -> bool {
        self.is_plain() && self.base != Base::Bool
    }
    pub fn is_whole(self) -> bool {
        self.is_plain() && matches!(self.base, Base::Int | Base::Uint)
    }
    fn parts(self) -> u32 {
        u32::from(self.cols) * u32::from(self.rows)
    }
}

pub const VOID: Type = Type::one(Base::Void);
pub const BOOL: Type = Type::one(Base::Bool);
pub const INT: Type = Type::one(Base::Int);
pub const UINT: Type = Type::one(Base::Uint);
pub const FLOAT: Type = Type::one(Base::Float);
pub const fn vec(rows: u8) -> Type {
    Type::new(Base::Float, 1, rows)
}

/// The words for types. `highp` and the like are not among them.
fn type_word(word: &str, es3: bool) -> Option<Type> {
    Some(match word {
        "uint" if es3 => UINT,
        "uvec2" if es3 => Type::new(Base::Uint, 1, 2),
        "uvec3" if es3 => Type::new(Base::Uint, 1, 3),
        "uvec4" if es3 => Type::new(Base::Uint, 1, 4),
        "mat2x2" if es3 => Type::new(Base::Float, 2, 2),
        "mat2x3" if es3 => Type::new(Base::Float, 2, 3),
        "mat2x4" if es3 => Type::new(Base::Float, 2, 4),
        "mat3x2" if es3 => Type::new(Base::Float, 3, 2),
        "mat3x3" if es3 => Type::new(Base::Float, 3, 3),
        "mat3x4" if es3 => Type::new(Base::Float, 3, 4),
        "mat4x2" if es3 => Type::new(Base::Float, 4, 2),
        "mat4x3" if es3 => Type::new(Base::Float, 4, 3),
        "mat4x4" if es3 => Type::new(Base::Float, 4, 4),
        "void" => VOID,
        "bool" => BOOL,
        "int" => INT,
        "float" => FLOAT,
        "vec2" => vec(2),
        "vec3" => vec(3),
        "vec4" => vec(4),
        "bvec2" => Type::new(Base::Bool, 1, 2),
        "bvec3" => Type::new(Base::Bool, 1, 3),
        "bvec4" => Type::new(Base::Bool, 1, 4),
        "ivec2" => Type::new(Base::Int, 1, 2),
        "ivec3" => Type::new(Base::Int, 1, 3),
        "ivec4" => Type::new(Base::Int, 1, 4),
        "mat2" => Type::new(Base::Float, 2, 2),
        "mat3" => Type::new(Base::Float, 3, 3),
        "mat4" => Type::new(Base::Float, 4, 4),
        "sampler2D" => Type::one(Base::Sampler(Sampler::FLAT)),
        "samplerCube" => Type::one(Base::Sampler(Sampler::CUBE)),
        _ if es3 => return Sampler::new(word).map(|s| Type::one(Base::Sampler(s))),
        _ => return None,
    })
}

const WORDS: &[&str] = &[
    "attribute", "const", "uniform", "varying", "break", "continue", "do", "for", "while", "if", "else", "in", "out", "inout", "true",
    "false", "lowp", "mediump", "highp", "precision", "invariant", "discard", "return", "struct", "asm", "class", "union", "enum",
    "typedef", "template", "this", "packed", "goto", "switch", "default", "inline", "noinline", "volatile", "public", "static", "extern",
    "external", "interface", "flat", "long", "short", "double", "half", "fixed", "unsigned", "superp", "input", "output", "hvec2", "hvec3",
    "hvec4", "dvec2", "dvec3", "dvec4", "fvec2", "fvec3", "fvec4", "sampler1D", "sampler3D", "sampler1DShadow", "sampler2DShadow",
    "sampler2DRect", "sampler3DRect", "sampler2DRectShadow", "sizeof", "cast", "namespace", "using",
];

/// Words that only the newer version takes away from names.
const WORDS_300: &[&str] = &["layout", "centroid", "smooth", "case"];

/// A uniform with all that belongs to it, or a part of it.
#[derive(Clone, Debug)]
pub struct Uniform {
    /// As script names it: `lights[2].color`, without `[0]` for an array of numbers.
    pub name: String,
    pub ty: Type,
    /// The first register of four numbers, or for samplers the first unit of the stage.
    pub at: u32,
    pub used: bool,
}

/// An attribute or a varying.
#[derive(Clone, Debug)]
pub struct Port {
    pub name: Arc<str>,
    pub ty: Type,
    /// The member of `Shade`.
    pub member: String,
    pub used: bool,
    /// What the shader says itself.
    pub location: Option<u32>,
    /// The same for the whole triangle, or taken where the triangle is.
    pub flat: bool,
    pub centroid: bool,
}

impl Shader {
    /// The colors that it writes, by name, with their places.
    pub fn colors(&self) -> Vec<(Arc<str>, u32)> {
        self.outputs.iter().map(|o| (o.name.clone(), o.location.unwrap_or(0))).collect()
    }
}

/// A shader that was translated. Only this module can make one, so its texts are what the head of `glsl.rs` says.
#[derive(Clone, Debug)]
pub struct Shader {
    pub stage: Stage,
    /// 100 or 300.
    pub version: u16,
    /// The structs of the page, and the members of `Shade`.
    pub(super) structs: String,
    pub(super) members: String,
    /// The function to call.
    pub(super) main: String,
    pub(super) uniforms: Vec<Uniform>,
    /// Registers of four numbers.
    pub(super) registers: u32,
    /// The samplers in the order of their units, with their members.
    pub(super) samplers: Vec<(Sampler, String)>,
    pub(super) blocks: Vec<blocks::Block>,
    pub(super) attributes: Vec<Port>,
    pub(super) varyings: Vec<Port>,
    /// The colors that a fragment shader of the newer version writes. The older one has `data` of them.
    pub(super) outputs: Vec<Port>,
    pub(super) data: u32,
    /// It writes the depth.
    pub(super) depth: bool,
    /// It needs what goes with the newer version too.
    pub(super) wants_more: bool,
    /// It has loops that count down [`TURNS`].
    pub(super) free: bool,
    /// Words that one call goes through at most.
    pub(super) work: u64,
}

/// What an expression may be assigned as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Place {
    /// Not at all, as it is a value.
    None,
    /// Not at all, as it is something that shaders only read.
    Fixed,
    /// It can be passed by reference.
    Whole,
    /// A part of a vector.
    Part,
}

/// The signs between two values, from those that bind least.
const LEVELS: &[&[&str]] =
    &[&["||"], &["^^"], &["&&"], &["|"], &["^"], &["&"], &["==", "!="], &["<", ">", "<=", ">="], &["<<", ">>"], &["+", "-"], &["*", "/", "%"]];
const SUMS: usize = 9;

/// Uniform registers, from `at` on, plus what `more` says when it runs.
#[derive(Clone, Debug)]
pub(super) struct Regs {
    pub at: u32,
    pub more: String,
    /// The first number in the register. Only blocks have it.
    pub side: u32,
    /// Where they are: `u`, or the member for a block.
    pub base: String,
    /// They lie as `std140` has it.
    pub std: bool,
    /// The rows of matrices are in registers, not their columns.
    pub rows: bool,
    /// For an array of blocks the place of its first one.
    pub first: Option<u32>,
}

impl Regs {
    pub fn plain(at: u32) -> Regs {
        Regs { at, more: String::new(), side: 0, base: "u".into(), std: false, rows: false, first: None }
    }
}

#[derive(Clone, Debug)]
struct Expr {
    ty: Type,
    /// What has to run before `code`, once: `t1 = ..., `. It puts indices into variables, so
    /// that `code` can be there twice.
    before: String,
    /// What the result has. Empty if `regs` are there.
    code: String,
    regs: Option<Regs>,
    place: Place,
    /// Its value, if it is one number that is known here.
    known: Option<f64>,
    line: u32,
}

#[derive(Clone, Debug)]
pub(super) struct Var {
    pub ty: Type,
    pub code: String,
    pub regs: Option<Regs>,
    pub place: Place,
    pub known: Option<f64>,
    /// To mark it as used.
    pub link: Link,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Link {
    None,
    /// The first and the end in the list of uniforms.
    Uniform(usize, usize),
    Attribute(usize),
    Varying(usize),
    Depth,
}

#[derive(Clone, Debug)]
pub(super) enum Sym {
    Var(Var),
    Struct(u16),
    /// Goes by the name [`PRECISION`].
    Precision,
}

/// In scopes where floats have a precision that nobody has to say again. No name has a space.
const PRECISION: &str = " float";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    In,
    Out,
    InOut,
}

struct Function {
    name: Arc<str>,
    result: Type,
    params: Vec<(Type, Way)>,
    has_body: bool,
    /// What its own words cost, and whom it calls how often.
    rounds: u64,
    words: u64,
    /// Words that run, those in loops as often as they do.
    work: u64,
    /// The same for one turn of the loops whose rounds are not known.
    free_rounds: u64,
    free_work: u64,
    /// And whether that is in such a loop.
    calls: Vec<(usize, u64, bool)>,
    line: u32,
}

pub(super) struct Struct {
    pub fields: Vec<(Arc<str>, Type)>,
    /// Members of a block can say how their matrices lie.
    pub rows: Vec<Option<bool>>,
    /// Registers as a uniform, and depth.
    pub registers: u32,
    pub depth: u32,
    pub bytes: u64,
}

/// What was there while a function is written.
struct Body {
    function: usize,
    result: Type,
    /// Variables that expressions need for a moment.
    temps: String,
    code: String,
    /// Loops around this place, and how often it runs.
    loops: usize,
    rounds: u64,
    /// Loops around it whose rounds are not known; `rounds` count within the last one.
    free: usize,
    switches: usize,
    /// Variables made here are made at the start of the function.
    hoists: bool,
}

pub(super) struct Reader<'a> {
    pub(super) stage: Stage,
    /// The newer version of the language.
    pub(super) es3: bool,
    /// Blocks have the rows of matrices in registers unless they say something else.
    pub(super) rows: bool,
    source: &'a Source,
    at: usize,
    depth: usize,
    scopes: Vec<HashMap<Arc<str>, Sym>>,
    functions: Vec<Function>,
    by_name: HashMap<Arc<str>, Vec<usize>>,
    pub(super) structs: Vec<Struct>,
    numbers: u32,
    body: Option<Body>,
    /// The start of all variables of the shader.
    init: String,
    init_temps: String,
    pub(super) out: Shader,
    derivatives: bool,
    /// `texture2DLodEXT` and the like.
    levels: bool,
    /// Bytes that the result may have, and those of all variables so far.
    most: usize,
    memory: u64,
    /// Work of what is outside of functions.
    start: u64,
    /// The functions that read uniforms of a type with many registers.
    loaders: HashMap<(Type, bool, bool), u32>,
}

pub(super) type Res<T> = Result<T, Fault>;

/// The size of an array that its values tell.
const OPEN: u32 = u32::MAX;

/// What can stand before the type of something that goes in or out.
#[derive(Clone, Copy, Default)]
pub(super) struct Marks {
    pub location: Option<u32>,
    pub flat: bool,
    pub centroid: bool,
    pub rows: Option<bool>,
}

/// Translates `source`. `extensions` are those of the context, as `GL_...`; `newest` is the highest version that it takes,
/// 100 or 300.
///
/// What is within each other in the shader is so on the stack: there must be 16 MB of it.
pub fn translate(stage: Stage, source: &str, extensions: &[&str], newest: u16) -> Result<Shader, String> {
    let run = || -> Res<Shader> {
        let source = read(source, extensions, newest)?;
        let has = |name: &str| source.extensions.iter().any(|e| &**e == name);
        let es3 = source.version == 300;
        let mut reader = Reader {
            stage,
            es3,
            rows: false,
            source: &source,
            at: 0,
            depth: 0,
            scopes: vec![HashMap::new(), HashMap::new()],
            functions: Vec::new(),
            by_name: HashMap::new(),
            structs: Vec::new(),
            numbers: 0,
            body: None,
            init: String::new(),
            init_temps: String::new(),
            out: Shader {
                stage,
                version: source.version,
                structs: String::new(),
                members: String::new(),
                main: String::new(),
                uniforms: Vec::new(),
                registers: 0,
                samplers: Vec::new(),
                blocks: Vec::new(),
                attributes: Vec::new(),
                varyings: Vec::new(),
                outputs: Vec::new(),
                data: if has("GL_EXT_draw_buffers") { LIMITS.outputs } else { 1 },
                depth: false,
                wants_more: false,
                free: false,
                work: 0,
            },
            derivatives: es3 || has("GL_OES_standard_derivatives"),
            levels: has("GL_EXT_shader_texture_lod"),
            most: MAX_CODE.min(CODE_ANYWAY + CODE_PER_WORD * source.words.len()),
            memory: 0,
            start: 0,
            loaders: HashMap::new(),
        };
        reader.shader()?;
        Ok(reader.out)
    };
    run().map_err(|f| format!("ERROR: 0:{}: {}\n", f.line, f.text))
}

/// A number as Metal reads it.
pub fn float(v: f32) -> String {
    if v.is_nan() {
        "NAN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "INFINITY".into() } else { "(-INFINITY)".into() }
    } else if v < 0.0 || v.is_sign_negative() {
        format!("({v:?}f)")
    } else {
        format!("{v:?}f")
    }
}

fn int(v: i32) -> String {
    match v {
        i32::MIN => "(-2147483647-1)".into(),
        ..0 => format!("({v})"),
        _ => v.to_string(),
    }
}

/// The type in Metal.
pub fn name_of(ty: Type) -> String {
    let word = match ty.base {
        Base::Void => return "void".into(),
        Base::Struct(n) => format!("T{n}"),
        Base::Sampler(s) => s.name(),
        base => {
            let word = match base {
                Base::Bool => "bool",
                Base::Int => "int",
                Base::Uint => "uint",
                _ => "float",
            };
            match (ty.cols, ty.rows) {
                (1, 1) => word.into(),
                (1, r) => format!("{word}{r}"),
                (c, r) => format!("{word}{c}x{r}"),
            }
        }
    };
    if ty.array > 0 {
        format!("array<{word}, {}>", ty.array)
    } else {
        word
    }
}

/// How the page would call it.
pub(super) fn say(ty: Type) -> String {
    let word = match (ty.base, ty.cols, ty.rows) {
        (Base::Void, ..) => "void".into(),
        (Base::Struct(_), ..) => "a structure".into(),
        (Base::Sampler(s), ..) => format!("a sampler ({})", s.name()),
        (Base::Bool, 1, 1) => "bool".into(),
        (Base::Int, 1, 1) => "int".into(),
        (Base::Uint, 1, 1) => "uint".into(),
        (Base::Float, 1, 1) => "float".into(),
        (Base::Bool, _, r) => format!("bvec{r}"),
        (Base::Int, _, r) => format!("ivec{r}"),
        (Base::Uint, _, r) => format!("uvec{r}"),
        (_, 1, r) => format!("vec{r}"),
        (_, c, r) if c == r => format!("mat{c}"),
        (_, c, r) => format!("mat{c}x{r}"),
    };
    if ty.array > 0 {
        format!("{word}[{}]", ty.array)
    } else {
        word
    }
}

/// Zeros of a type.
pub fn zero(ty: Type) -> String {
    match ty.base {
        _ if ty.array > 0 => format!("{}{{}}", name_of(ty)),
        Base::Bool if ty.rows == 1 => "false".into(),
        Base::Int if ty.rows == 1 => "0".into(),
        Base::Uint if ty.rows == 1 => "0u".into(),
        Base::Float if ty.rows == 1 => "0.0f".into(),
        Base::Bool => format!("{}(false)", name_of(ty)),
        Base::Int => format!("{}(0)", name_of(ty)),
        Base::Uint => format!("{}(0u)", name_of(ty)),
        Base::Float => format!("{}(0.0f)", name_of(ty)),
        _ => format!("{}{{}}", name_of(ty)),
    }
}

const SIDES: [&str; 5] = ["", ".x", ".xy", ".xyz", ""];

impl Shader {
    /// Bytes of what it was translated to.
    pub fn size(&self) -> usize {
        let blocks = self.blocks.iter().flat_map(|b| &b.members).map(|m| m.name.len() + 64).sum::<usize>();
        blocks + self.structs.len() + self.members.len() + self.uniforms.iter().map(|u| u.name.len() + 64).sum::<usize>()
    }
}

impl Reader<'_> {
    // ----- words -----

    pub(super) fn word(&self) -> &Word {
        // The last one is the end.
        let words = &self.source.words;
        &words[self.at.min(words.len() - 1)]
    }

    pub(super) fn peek(&self) -> &Tok {
        &self.word().tok
    }

    pub(super) fn peek_at(&self, n: usize) -> &Tok {
        let words = &self.source.words;
        &words[(self.at + n).min(words.len() - 1)].tok
    }

    pub(super) fn line(&self) -> u32 {
        self.word().line
    }

    pub(super) fn next(&mut self) -> Tok {
        let tok = self.peek().clone();
        self.at += 1;
        if let Some(body) = &mut self.body {
            if let Some(f) = self.functions.get_mut(body.function) {
                f.words += 1;
                if body.free > 0 {
                    f.free_work = f.free_work.saturating_add(body.rounds);
                } else {
                    f.work = f.work.saturating_add(body.rounds);
                }
            }
        } else {
            self.start += 1;
        }
        tok
    }

    pub(super) fn fail<T>(&self, text: impl Into<String>) -> Res<T> {
        fault(self.line(), text)
    }

    pub(super) fn is(&self, sign: &str) -> bool {
        matches!(self.peek(), Tok::Sign(s) if *s == sign)
    }

    pub(super) fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Name(n) if &**n == word)
    }

    pub(super) fn take(&mut self, sign: &str) -> bool {
        let is = self.is(sign);
        if is {
            self.next();
        }
        is
    }

    pub(super) fn take_word(&mut self, word: &str) -> bool {
        let is = self.is_word(word);
        if is {
            self.next();
        }
        is
    }

    pub(super) fn want(&mut self, sign: &str) -> Res<()> {
        if self.take(sign) {
            return Ok(());
        }
        self.fail(format!("'{}' : syntax error, '{sign}' is missing", show(self.peek())))
    }

    /// A name for something new.
    pub(super) fn new_name(&mut self) -> Res<Arc<str>> {
        let Tok::Name(name) = self.peek().clone() else {
            return self.fail(format!("'{}' : syntax error, a name is missing", show(self.peek())));
        };
        if WORDS.contains(&&*name) || type_word(&name, self.es3).is_some() || self.es3 && WORDS_300.contains(&&*name) {
            return self.fail(format!("'{name}' : a word of the language cannot be a name"));
        }
        if name.starts_with("gl_") || name.starts_with("webgl_") || name.starts_with("_webgl_") {
            return self.fail(format!("'{name}' : the name is reserved"));
        }
        self.next();
        Ok(name)
    }

    pub(super) fn number(&mut self) -> u32 {
        self.numbers += 1;
        self.numbers
    }

    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.depth >= MAX_DEPTH {
            return self.fail("too many things within each other");
        }
        self.depth += 1;
        let done = f(self);
        self.depth -= 1;
        done
    }

    // ----- names -----

    fn find(&self, name: &str) -> Option<&Sym> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    pub(super) fn declare(&mut self, name: Arc<str>, sym: Sym) -> Res<()> {
        let line = self.line();
        let is_top = self.scopes.len() <= 2;
        if is_top && self.by_name.contains_key(&name) {
            return fault(line, format!("'{name}' : redefinition"));
        }
        let Some(scope) = self.scopes.last_mut() else { return Ok(()) };
        if scope.len() >= MAX_THINGS {
            return fault(line, "too many variables");
        }
        if scope.insert(name.clone(), sym).is_some() {
            return fault(line, format!("'{name}' : redefinition"));
        }
        Ok(())
    }

    // ----- types -----

    fn skip_precision(&mut self) -> bool {
        self.take_word("highp") || self.take_word("mediump") || self.take_word("lowp")
    }

    /// Whether a type begins here.
    fn at_type(&self) -> bool {
        let Tok::Name(name) = self.peek() else { return false };
        match &**name {
            "struct" | "highp" | "mediump" | "lowp" => true,
            _ => type_word(name, self.es3).is_some() || matches!(self.find(name), Some(Sym::Struct(_))),
        }
    }

    pub(super) fn read_type(&mut self) -> Res<Type> {
        let line = self.line();
        let given = self.skip_precision();
        let ty = self.type_itself()?;
        if ty.base == Base::Float && !given && self.stage == Stage::Fragment && self.find(PRECISION).is_none() {
            return fault(line, format!("'{}' : no precision specified for (float)", say(ty)));
        }
        if self.es3 { self.read_array(ty, true) } else { Ok(ty) }
    }

    /// A type without a precision.
    fn type_itself(&mut self) -> Res<Type> {
        if self.take_word("struct") {
            return self.read_struct();
        }
        if let Tok::Name(name) = self.peek().clone() {
            let ty = match (type_word(&name, self.es3), self.find(&name)) {
                (Some(ty), _) => Some(ty),
                (None, Some(Sym::Struct(n))) => Some(Type::one(Base::Struct(*n))),
                _ => None,
            };
            if let Some(ty) = ty {
                self.next();
                return Ok(ty);
            }
        }
        self.fail(format!("'{}' : syntax error, a type is missing", show(self.peek())))
    }

    fn read_struct(&mut self) -> Res<Type> {
        let name = if self.is("{") { None } else { Some(self.new_name()?) };
        self.want("{")?;
        let (mut fields, mut code) = (Vec::<(Arc<str>, Type)>::new(), String::new());
        let (mut registers, mut depth, mut bytes) = (0u32, 1, 0u64);
        while !self.take("}") {
            if self.is_word("struct") {
                return self.fail("a structure cannot be defined in another one");
            }
            let base = self.read_type()?;
            loop {
                let field = self.new_name()?;
                let ty = self.read_array(base, false)?;
                if ty.base == Base::Void || ty.is_sampler() {
                    return self.fail(format!("'{field}' : {} is not supported in a structure", say(ty)));
                }
                if fields.iter().any(|f| f.0 == field) || fields.len() >= 256 {
                    return self.fail(format!("'{field}' : redefinition"));
                }
                if let Base::Struct(n) = ty.base {
                    depth = depth.max(1 + self.structs.get(usize::from(n)).map_or(0, |s| s.depth));
                }
                if depth > 4 {
                    return self.fail("too many structures within each other");
                }
                registers = registers.saturating_add(self.registers(ty));
                bytes = bytes.saturating_add(self.bytes(ty).saturating_add(15) & !15);
                if bytes > MAX_MEMORY {
                    return self.fail("the structure is too large");
                }
                let _ = writeln!(code, "  {} m{};", name_of(ty), fields.len());
                fields.push((field, ty));
                if !self.take(",") {
                    break;
                }
            }
            self.want(";")?;
        }
        if fields.is_empty() || self.structs.len() >= MAX_THINGS {
            return self.fail("the structure is empty, or there are too many");
        }
        let n = self.structs.len() as u16;
        let _ = write!(self.out.structs, "struct T{n} {{\n{code}}};\n");
        let rows = vec![None; fields.len()];
        self.structs.push(Struct { fields, rows, registers, depth, bytes });
        if let Some(name) = name {
            self.declare(name, Sym::Struct(n))?;
        }
        Ok(Type::one(Base::Struct(n)))
    }

    /// `[3]` after a name, or nothing. With `open` there can be `[]`, for as many as there are values.
    pub(super) fn read_array(&mut self, ty: Type, open: bool) -> Res<Type> {
        if !self.is("[") {
            return if ty.array == OPEN && !open { self.fail("the size of the array is missing") } else { Ok(ty) };
        }
        if ty.array > 0 {
            return self.fail("there are no arrays of arrays");
        }
        self.next();
        if self.es3 && open && self.take("]") {
            return Ok(Type { array: OPEN, ..ty });
        }
        let size = self.expression()?;
        self.want("]")?;
        let n = size.known.filter(|_| size.ty == INT || size.ty == UINT).unwrap_or(0.0);
        if !(1.0..=f64::from(MAX_ARRAY)).contains(&n) {
            return fault(size.line, "the size of an array must be a constant number, more than 0 and not too large");
        }
        if ty.base == Base::Void || self.is("[") {
            return self.fail("there are no such arrays");
        }
        Ok(Type { array: n as u32, ..ty })
    }

    /// Registers of four numbers for a uniform.
    pub(super) fn registers(&self, ty: Type) -> u32 {
        let one = match ty.base {
            Base::Struct(n) => self.structs.get(usize::from(n)).map_or(0, |s| s.registers),
            Base::Sampler(_) | Base::Void => 0,
            _ => ty.cols.into(),
        };
        one.saturating_mul(ty.array.max(1))
    }

    /// Bytes of a variable, or a few more.
    pub(super) fn bytes(&self, ty: Type) -> u64 {
        let one = match ty.base {
            Base::Void => 0,
            Base::Struct(n) => self.structs.get(usize::from(n)).map_or(0, |s| s.bytes),
            Base::Sampler(_) => 16,
            _ => u64::from(ty.cols) * [4, 8, 16, 16][usize::from(ty.rows.clamp(1, 4)) - 1],
        };
        one.saturating_mul(ty.array.max(1).into())
    }

    /// Counts a variable: its memory, and that it is cleared where it is made.
    fn room(&mut self, ty: Type) -> Res<()> {
        self.memory = self.memory.saturating_add(self.bytes(ty));
        if self.memory > MAX_MEMORY {
            return self.fail("the variables of the shader are too large");
        }
        self.charge(ty);
        Ok(())
    }

    /// Counts a value that has no name. A small one lives in registers for a moment, but a large one takes the room of a
    /// variable, for each place where it is made.
    fn unnamed(&mut self, ty: Type) -> Res<()> {
        if ty.array > 0 || matches!(ty.base, Base::Struct(_)) {
            self.room(ty)?;
        }
        Ok(())
    }

    /// Counts that something large is copied or cleared here.
    fn charge(&mut self, ty: Type) {
        let rounds = self.bytes(ty) / ROUND;
        let Some(body) = &self.body else {
            self.start = self.start.saturating_add(rounds);
            return;
        };
        let rounds = rounds.saturating_mul(body.rounds);
        if let Some(f) = self.functions.get_mut(body.function) {
            let (all, work) = if body.free > 0 { (&mut f.free_rounds, &mut f.free_work) } else { (&mut f.rounds, &mut f.work) };
            *all = all.saturating_add(rounds);
            *work = work.saturating_add(rounds.saturating_mul(16));
        }
    }

    /// Whether the result is still as small as it has to be.
    fn check_size(&self) -> Res<()> {
        let body = self.body.as_ref().map_or(0, |b| b.code.len() + b.temps.len());
        if self.out.structs.len() + self.out.members.len() + self.init.len() + self.init_temps.len() + body > self.most {
            return self.fail("the shader is too long");
        }
        Ok(())
    }

    // ----- the whole shader -----

    fn shader(&mut self) -> Res<()> {
        self.known_names()?;
        while *self.peek() != Tok::End {
            self.top()?;
            self.check_size()?;
        }
        let main = self.by_name.get("main").and_then(|f| f.first()).copied();
        let Some(main) = main.filter(|&f| self.functions.get(f).is_some_and(|f| f.has_body)) else {
            return fault(0, "main() is missing");
        };
        self.out.main = format!("f{main}");
        self.out.work = self.judge(main)?.saturating_add(self.start);
        let init = format!("  void init() {{\n{}{}  }}\n", self.init_temps, self.init);
        self.out.members.push_str(&init);
        self.check_calls()
    }

    /// Whether no call stands in the result more often than it was counted. That would be a fault here, and not of the shader:
    /// a text with a call in it was written twice. The work of such a shader could be without any limit.
    fn check_calls(&self) -> Res<()> {
        let counted: usize = self.functions.iter().map(|f| f.calls.len() + usize::from(f.has_body)).sum();
        if own_calls(&self.out.members) > counted {
            return fault(0, "the shader cannot be translated: a call would run more than once");
        }
        Ok(())
    }

    /// Refuses recursion and what would run or grow too long. Returns the work of a function.
    fn judge(&self, main: usize) -> Res<u64> {
        /// Rounds, words, work, and of one turn of the loops whose rounds are not known: rounds, work.
        type Cost = (u64, u64, u64, u64, u64);
        fn cost(all: &[Function], f: usize, known: &mut [Option<Cost>], within: &mut Vec<usize>) -> Res<Cost> {
            let Some(function) = all.get(f) else { return Ok((0, 0, 0, 0, 0)) };
            if let Some(Some(cost)) = known.get(f) {
                return Ok(*cost);
            }
            if within.contains(&f) || within.len() > 256 {
                return fault(function.line, format!("'{}' : a function cannot call itself, nor can too many call each other", function.name));
            }
            if !function.has_body {
                return fault(function.line, format!("'{}' : the function has no body", function.name));
            }
            within.push(f);
            let (mut rounds, mut words, mut work) = (function.rounds, function.words, function.work);
            let (mut free_rounds, mut free_work) = (function.free_rounds, function.free_work);
            for &(callee, times, is_free) in &function.calls {
                let (r, w, each, turn, turn_work) = cost(all, callee, known, within)?;
                let (to_work, to_rounds) = if is_free { (&mut free_work, &mut free_rounds) } else { (&mut work, &mut rounds) };
                *to_work = to_work.saturating_add(each.saturating_mul(times));
                *to_rounds = to_rounds.saturating_add(r.saturating_mul(times));
                // However often it is called, its turns count down the same number.
                free_rounds = free_rounds.saturating_add(turn);
                free_work = free_work.saturating_add(turn_work);
                words = words.saturating_add(w);
            }
            within.pop();
            if rounds > MAX_ROUNDS || free_rounds > MAX_ROUNDS || words > MAX_INLINE {
                return fault(function.line, format!("'{}' : the loops and calls are too much work", function.name));
            }
            known[f] = Some((rounds, words, work, free_rounds, free_work));
            Ok((rounds, words, work, free_rounds, free_work))
        }
        let mut known = vec![None; self.functions.len()];
        let (_, _, work, _, free_work) = cost(&self.functions, main, &mut known, &mut Vec::new())?;
        for (f, function) in self.functions.iter().enumerate() {
            if function.has_body {
                cost(&self.functions, f, &mut known, &mut Vec::new())?;
            }
        }
        Ok(work.saturating_add(free_work.saturating_mul(LIKELY_TURNS)))
    }

    /// The variables and constants that every shader has.
    fn known_names(&mut self) -> Res<()> {
        let var = |ty, code: &str, place| Sym::Var(Var { ty, code: code.into(), regs: None, place, known: None, link: Link::None });
        let mut list = match self.stage {
            Stage::Vertex => vec![("gl_Position", var(vec(4), "gl_Position", Place::Whole)), ("gl_PointSize", var(FLOAT, "gl_PointSize", Place::Whole))],
            Stage::Fragment => vec![
                ("gl_FragCoord", var(vec(4), "gl_FragCoord", Place::Fixed)),
                ("gl_FrontFacing", var(BOOL, "gl_FrontFacing", Place::Fixed)),
                ("gl_PointCoord", var(vec(2), "gl_PointCoord", Place::Fixed)),
            ],
        };
        let depth = Sym::Var(Var { ty: FLOAT, code: "gl_FragDepth".into(), regs: None, place: Place::Whole, known: None, link: Link::Depth });
        match (self.stage, self.es3) {
            (Stage::Vertex, true) => {
                list.extend([("gl_VertexID", var(INT, "gl_VertexID", Place::Fixed)), ("gl_InstanceID", var(INT, "gl_InstanceID", Place::Fixed))]);
            }
            (Stage::Fragment, true) => list.push(("gl_FragDepth", depth)),
            (Stage::Fragment, false) => {
                list.push(("gl_FragColor", var(vec(4), "gl_FragData[0]", Place::Whole)));
                list.push(("gl_FragData", var(Type { array: self.out.data, ..vec(4) }, "gl_FragData", Place::Whole)));
                if self.source.extensions.iter().any(|e| &**e == "GL_EXT_frag_depth") {
                    list.push(("gl_FragDepthEXT", depth));
                }
            }
            (Stage::Vertex, false) => {}
        }
        let l = LIMITS;
        for (name, v) in [
            ("gl_MaxVertexAttribs", l.attributes),
            ("gl_MaxVertexUniformVectors", l.uniforms),
            ("gl_MaxVaryingVectors", l.varyings),
            ("gl_MaxVertexTextureImageUnits", l.textures),
            ("gl_MaxCombinedTextureImageUnits", l.textures * 2),
            ("gl_MaxTextureImageUnits", l.textures),
            ("gl_MaxFragmentUniformVectors", l.uniforms),
            ("gl_MaxDrawBuffers", if self.es3 { l.outputs } else { self.out.data }),
            ("gl_MaxVertexOutputVectors", l.varyings),
            ("gl_MaxFragmentInputVectors", l.varyings),
            ("gl_MaxProgramTexelOffset", 7),
        ] {
            let code = int(v as i32);
            list.push((name, Sym::Var(Var { ty: INT, code, regs: None, place: Place::Fixed, known: Some(v.into()), link: Link::None })));
        }
        let least = Var { ty: INT, code: int(-8), regs: None, place: Place::Fixed, known: Some(-8.0), link: Link::None };
        list.push(("gl_MinProgramTexelOffset", Sym::Var(least)));
        if let Some(outer) = self.scopes.first_mut() {
            outer.extend(list.into_iter().map(|(n, s)| (Arc::from(n), s)));
        }
        Ok(())
    }

    /// One declaration outside of functions.
    fn top(&mut self) -> Res<()> {
        if self.take(";") {
            return Ok(());
        }
        if self.take_word("precision") {
            if !self.skip_precision() {
                return self.fail("a precision is missing");
            }
            let ty = self.type_itself()?;
            if !(ty == INT || ty == UINT || ty == FLOAT || ty.is_sampler()) {
                return self.fail(format!("'{}' : a precision is for numbers and samplers", say(ty)));
            }
            if let Some(scope) = self.scopes.last_mut().filter(|_| ty == FLOAT) {
                scope.insert(PRECISION.into(), Sym::Precision);
            }
            return self.want(";");
        }
        if self.take_word("invariant") {
            if self.is_word("varying") || self.es3 && ["in", "out", "flat", "smooth", "centroid"].iter().any(|w| self.is_word(w)) {
                return self.top();
            }
            // Every position is.
            loop {
                let Tok::Name(name) = self.next() else { return self.fail("a name is missing") };
                if !matches!(self.find(&name), Some(Sym::Var(_))) {
                    return self.fail(format!("'{name}' : undeclared identifier"));
                }
                if !self.take(",") {
                    return self.want(";");
                }
            }
        }
        if self.es3 {
            if ["layout", "flat", "smooth", "centroid", "in", "out", "uniform"].iter().any(|w| self.is_word(w)) {
                return self.interface();
            }
        } else {
            for word in ["attribute", "uniform", "varying"] {
                if self.take_word(word) {
                    return self.port(word, Marks::default());
                }
            }
        }
        let constant = self.take_word("const");
        let ty = self.read_type()?;
        if self.take(";") {
            return Ok(());
        }
        if !constant && matches!(self.peek_at(1), Tok::Sign("(")) {
            return self.function(ty);
        }
        self.variables(ty, constant, None)
    }

    /// Something of the newer version that goes in or out: `layout(location = 1) in vec2 a;`.
    fn interface(&mut self) -> Res<()> {
        let mut marks = Marks::default();
        loop {
            if self.take_word("layout") {
                self.layout(&mut marks)?;
            } else if self.take_word("flat") {
                marks.flat = true;
            } else if self.take_word("centroid") {
                marks.centroid = true;
            } else if !(self.take_word("smooth") || self.take_word("invariant")) {
                break;
            }
        }
        if self.take_word("uniform") {
            if self.take(";") {
                self.rows = marks.rows.unwrap_or(self.rows);
                return Ok(());
            }
            if matches!(self.peek_at(1), Tok::Sign("{")) {
                return self.block(marks);
            }
            return self.port("uniform", marks);
        }
        let inwards = self.take_word("in");
        if !inwards && !self.take_word("out") {
            return self.fail("'in', 'out' or 'uniform' is missing");
        }
        self.port(
            match (self.stage, inwards) {
                (Stage::Vertex, true) => "attribute",
                (Stage::Fragment, false) => "output",
                _ => "varying",
            },
            marks,
        )
    }

    /// Attributes, uniforms, varyings and outputs.
    fn port(&mut self, kind: &str, marks: Marks) -> Res<()> {
        let base = self.read_type()?;
        loop {
            let name = self.new_name()?;
            let ty = self.read_array(base, false)?;
            let line = self.line();
            let no = |why: &str| fault(line, format!("'{name}' : {why}"));
            if ty.base == Base::Void {
                return no("a variable cannot be void");
            }
            let var = if kind == "uniform" {
                let from = self.out.uniforms.len();
                let (code, regs) = if ty.is_sampler() {
                    let at = self.out.samplers.len() as u32;
                    if at + ty.array.max(1) > LIMITS.textures {
                        return no("too many samplers");
                    }
                    let member = format!("s{}", self.number());
                    let _ = writeln!(self.out.members, "  {} {member};", name_of(ty));
                    for i in 0..ty.array.max(1) {
                        let one = if ty.array > 0 { format!("{member}[{i}]") } else { member.clone() };
                        if let Base::Sampler(sampler) = ty.base {
                            self.out.samplers.push((sampler, one));
                        }
                    }
                    self.out.uniforms.push(Uniform { name: name.to_string(), ty, at, used: false });
                    (member, None)
                } else {
                    let at = self.out.registers;
                    self.out.registers = at.saturating_add(self.registers(ty));
                    if self.out.registers > LIMITS.uniforms {
                        return no("too many uniforms");
                    }
                    self.name_uniforms(name.to_string(), ty, at)?;
                    (String::new(), Some(Regs::plain(at)))
                };
                let link = Link::Uniform(from, self.out.uniforms.len());
                Var { ty, code, regs, place: Place::Fixed, known: None, link }
            } else {
                let whole = matches!(ty.base, Base::Int | Base::Uint);
                let fits = match kind {
                    "attribute" => (ty.base == Base::Float || self.es3 && whole) && ty.array == 0 && self.stage == Stage::Vertex,
                    "output" => (ty.base == Base::Float || whole) && !ty.is_matrix(),
                    // What is no float cannot lie between two others.
                    _ => ty.base == Base::Float || self.es3 && whole && (marks.flat || self.stage == Stage::Vertex),
                };
                if !fits {
                    return no("the type or the place is not allowed for this");
                }
                let member = format!("v{}", self.number());
                let _ = writeln!(self.out.members, "  {} {member};", name_of(ty));
                let list = match kind {
                    "attribute" => &mut self.out.attributes,
                    "output" => &mut self.out.outputs,
                    _ => &mut self.out.varyings,
                };
                let Marks { location, flat, centroid, .. } = marks;
                list.push(Port { name: name.clone(), ty, member: member.clone(), used: false, location, flat, centroid });
                let size: u32 = list.iter().map(|p| u32::from(p.ty.cols) * p.ty.array.max(1)).sum();
                let n = list.len() - 1;
                let most = match kind {
                    "attribute" => LIMITS.attributes,
                    "output" => LIMITS.outputs,
                    _ => LIMITS.varyings,
                };
                if size > most {
                    return no("too many attributes, varyings or outputs");
                }
                let (link, place) = match kind {
                    "attribute" => (Link::Attribute(n), Place::Fixed),
                    "output" => (Link::None, Place::Whole),
                    _ => (Link::Varying(n), if self.stage == Stage::Fragment { Place::Fixed } else { Place::Whole }),
                };
                Var { ty, code: member, regs: None, place, known: None, link }
            };
            self.declare(name, Sym::Var(var))?;
            if !self.take(",") {
                return self.want(";");
            }
        }
    }

    /// Lists what script can set of a uniform.
    fn name_uniforms(&mut self, name: String, ty: Type, at: u32) -> Res<()> {
        let Base::Struct(n) = ty.base else {
            if self.out.uniforms.len() >= 4096 {
                return self.fail("too many uniforms");
            }
            self.out.uniforms.push(Uniform { name, ty, at, used: false });
            return Ok(());
        };
        let Some(s) = self.structs.get(usize::from(n)) else { return Ok(()) };
        let (fields, size) = (s.fields.clone(), s.registers);
        for i in 0..ty.array.max(1) {
            let prefix = if ty.array > 0 { format!("{name}[{i}]") } else { name.clone() };
            let mut at = at + i * size;
            for (field, ty) in &fields {
                self.name_uniforms(format!("{prefix}.{field}"), *ty, at)?;
                at += self.registers(*ty);
            }
        }
        Ok(())
    }

    /// Adds a line to the function, or to the start of the shader.
    fn emit(&mut self, line: &str) -> Res<()> {
        let code = match &mut self.body {
            Some(body) => &mut body.code,
            None => &mut self.init,
        };
        code.push_str(line);
        code.push('\n');
        self.check_size()
    }

    /// A variable for a moment.
    fn temp(&mut self, ty: Type) -> Res<String> {
        self.room(ty)?;
        self.temp_line(&name_of(ty), &zero(ty))
    }

    fn temp_line(&mut self, ty: &str, zero: &str) -> Res<String> {
        let name = format!("t{}", self.number());
        let line = format!("  {ty} {name} = {zero};\n");
        match &mut self.body {
            Some(body) => body.temps.push_str(&line),
            None => self.init_temps.push_str(&line),
        }
        self.check_size()?;
        Ok(name)
    }

    /// Text that can be there as often as one likes for `code`, which then runs in `before`.
    fn once(&mut self, ty: Type, code: &str, before: &mut String) -> Res<String> {
        if is_short(code) {
            return Ok(code.to_owned());
        }
        let name = self.temp(ty)?;
        let _ = write!(before, "{name} = {code}, ");
        Ok(name)
    }

    /// Variables of the shader or of a function, after their type. With `index`, there is
    /// one with a start only, for a loop, whose name and start go there.
    fn variables(&mut self, base: Type, constant: bool, mut index: Option<&mut (String, f64)>) -> Res<()> {
        loop {
            let name = self.new_name()?;
            let mut ty = self.read_array(base, true)?;
            if ty.base == Base::Void || ty.is_sampler() {
                return self.fail(format!("'{name}' : there are no variables of type {}", say(ty)));
            }
            let code = format!("l{}", self.number());
            let mut known = None;
            let mut start = None;
            if self.take("=") {
                let value = self.assignment()?;
                if ty.array == OPEN && value.ty.array > 0 {
                    ty.array = value.ty.array;
                }
                if value.ty != ty || ty.array > 0 && !self.es3 {
                    return fault(value.line, format!("'{name}' : cannot convert from {} to {}", say(value.ty), say(ty)));
                }
                known = value.known.filter(|_| constant);
                if let Some(index) = &mut index {
                    let Some(v) = value.known else { return fault(value.line, "a loop must begin with a constant number") };
                    **index = (code.clone(), v);
                }
                start = Some(self.value(&value)?);
            } else if constant || index.is_some() || ty.array == OPEN {
                return self.fail(format!("'{name}' : a value is missing"));
            }
            self.room(ty)?;
            let start = start.unwrap_or_else(|| zero(ty));
            if let Some(body) = self.body.as_mut().filter(|b| b.hoists) {
                // Another case of the switch may jump over this place.
                let _ = writeln!(body.temps, "  {} {code} = {};", name_of(ty), zero(ty));
                self.emit(&format!("{code} = {start};"))?;
            } else if self.body.is_some() {
                self.emit(&format!("{} {code} = {start};", name_of(ty)))?;
            } else {
                let _ = writeln!(self.out.members, "  {} {code};", name_of(ty));
                self.emit(&format!("{code} = {start};"))?;
            }
            let place = if constant || index.is_some() { Place::Fixed } else { Place::Whole };
            self.declare(name, Sym::Var(Var { ty, code, regs: None, place, known, link: Link::None }))?;
            if index.is_some() {
                return Ok(());
            }
            if !self.take(",") {
                return self.want(";");
            }
        }
    }

    // ----- functions -----

    fn function(&mut self, result: Type) -> Res<()> {
        let line = self.line();
        let name = self.new_name()?;
        if result.is_sampler() || result.array == OPEN {
            return self.fail(format!("'{name}' : a function cannot return this"));
        }
        self.want("(")?;
        let mut params: Vec<(Type, Way)> = Vec::new();
        let mut names: Vec<Option<Arc<str>>> = Vec::new();
        if self.is_word("void") && matches!(self.peek_at(1), Tok::Sign(")")) {
            self.next();
        }
        while !self.is(")") {
            self.take_word("const");
            let way = if self.take_word("out") {
                Way::Out
            } else if self.take_word("inout") {
                Way::InOut
            } else {
                self.take_word("in");
                Way::In
            };
            let ty = self.read_type()?;
            let param = if matches!(self.peek(), Tok::Name(_)) { Some(self.new_name()?) } else { None };
            let ty = self.read_array(ty, false)?;
            if ty.base == Base::Void || (ty.is_sampler() && (way != Way::In || ty.array > 0)) || params.len() >= 256 {
                return self.fail("the parameter has a type that it cannot have");
            }
            params.push((ty, way));
            names.push(param);
            if !self.take(",") {
                break;
            }
        }
        self.want(")")?;
        if matches!(self.scopes.last().and_then(|s| s.get(&name)), Some(_)) {
            return fault(line, format!("'{name}' : redefinition"));
        }
        if &*name == "main" && (result != VOID || !params.is_empty()) {
            return fault(line, "'main' : it takes nothing and returns nothing");
        }
        let list = self.by_name.get(&name).cloned().unwrap_or_default();
        let same = |f: &&usize| self.functions.get(**f).is_some_and(|f| f.params.iter().map(|p| p.0).eq(params.iter().map(|p| p.0)));
        let known = list.iter().find(same).copied();
        let n = match known {
            Some(n) => {
                if self.functions[n].result != result || self.functions[n].params != params {
                    return fault(line, format!("'{name}' : the function was declared in another way"));
                }
                n
            }
            None => {
                if self.functions.len() >= MAX_THINGS {
                    return fault(line, "too many functions");
                }
                let function =
                    Function { name: name.clone(), result, params: params.clone(), has_body: false, rounds: 1, words: 0, work: 0, free_rounds: 0, free_work: 0, calls: Vec::new(), line };
                self.functions.push(function);
                self.by_name.entry(name.clone()).or_default().push(self.functions.len() - 1);
                self.functions.len() - 1
            }
        };
        if self.take(";") {
            return Ok(());
        }
        if std::mem::replace(&mut self.functions[n].has_body, true) {
            return fault(line, format!("'{name}' : the function has a body already"));
        }
        self.scopes.push(HashMap::new());
        let mut head = format!("  {} f{n}(", name_of(result));
        for (i, ((ty, way), name)) in params.iter().zip(names).enumerate() {
            let code = format!("p{}", self.number());
            let by = if *way == Way::In { "" } else { "thread " };
            let and = if *way == Way::In { "" } else { "&" };
            let _ = write!(head, "{}{by}{}{and} {code}", if i > 0 { ", " } else { "" }, name_of(*ty));
            if let Some(name) = name {
                let place = if ty.is_sampler() { Place::Fixed } else { Place::Whole };
                self.declare(name, Sym::Var(Var { ty: *ty, code, regs: None, place, known: None, link: Link::None }))?;
            }
        }
        head.push_str(") {\n");
        self.body = Some(Body { function: n, result, temps: String::new(), code: String::new(), loops: 0, rounds: 1, free: 0, switches: 0, hoists: false });
        for ty in params.iter().map(|p| p.0).chain([result]) {
            self.room(ty)?;
        }
        self.want("{")?;
        let done = self.statements();
        self.scopes.pop();
        done?;
        let Some(body) = self.body.take() else { return Ok(()) };
        self.out.members.push_str(&head);
        self.out.members.push_str(&body.temps);
        self.out.members.push_str(&body.code);
        if result != VOID {
            // The end of a function that returns nothing there is not left to chance.
            let _ = writeln!(self.out.members, "return {};", zero(result));
        }
        self.out.members.push_str("  }\n");
        Ok(())
    }

    /// Up to `}`, in the scope that is there.
    fn statements(&mut self) -> Res<()> {
        while !self.take("}") {
            if *self.peek() == Tok::End {
                return self.fail("'}' is missing");
            }
            self.deeper(|r| r.statement())?;
        }
        Ok(())
    }

    /// One that is a scope of its own.
    fn inner(&mut self) -> Res<()> {
        self.scopes.push(HashMap::new());
        self.emit("{")?;
        let hoisted = self.hoist(false);
        let done = if self.take("{") { self.statements() } else { self.deeper(|r| r.statement()) };
        self.hoist(hoisted);
        self.scopes.pop();
        done?;
        self.emit("}")
    }

    /// Whether variables are made at the start of the function from here on. Returns what it was.
    fn hoist(&mut self, on: bool) -> bool {
        self.body.as_mut().is_some_and(|b| std::mem::replace(&mut b.hoists, on))
    }

    fn statement(&mut self) -> Res<()> {
        if self.is("{") {
            return self.inner();
        }
        if self.take(";") {
            return Ok(());
        }
        let word = match self.peek() {
            Tok::Name(n) => n.clone(),
            _ => "".into(),
        };
        match &*word {
            "if" => {
                self.next();
                self.want("(")?;
                let condition = self.expression()?;
                self.want(")")?;
                if condition.ty != BOOL {
                    return fault(condition.line, "the condition is not a bool");
                }
                let code = self.value(&condition)?;
                self.emit(&format!("if ({code})"))?;
                self.inner()?;
                if self.take_word("else") {
                    self.emit("else")?;
                    self.inner()?;
                }
                Ok(())
            }
            "for" if !self.es3 || self.is_counted() => self.a_loop(),
            "for" | "while" | "do" if self.es3 => self.free_loop(&word),
            "switch" if self.es3 => self.switch(),
            "while" | "do" => self.fail(format!("'{word}' : this kind of loop is not allowed")),
            "break" | "continue" => {
                self.next();
                if self.body.as_ref().is_none_or(|b| b.loops == 0 && (b.switches == 0 || &*word == "continue")) {
                    return self.fail(format!("'{word}' : there is no loop"));
                }
                self.emit(if &*word == "break" { "break;" } else { "continue;" })?;
                self.want(";")
            }
            "discard" => {
                self.next();
                if self.stage == Stage::Vertex {
                    return self.fail("'discard' : only fragment shaders have it");
                }
                self.leave(true)?;
                self.want(";")
            }
            "return" => {
                self.next();
                let result = self.body.as_ref().map_or(VOID, |b| b.result);
                if self.take(";") {
                    if result != VOID {
                        return self.fail("'return' : a value is missing");
                    }
                    return self.leave(false);
                }
                let value = self.expression()?;
                if value.ty != result || result == VOID {
                    return fault(value.line, format!("'return' : cannot convert from {} to {}", say(value.ty), say(result)));
                }
                let code = self.value(&value)?;
                self.emit(&format!("return {code};"))?;
                self.want(";")
            }
            "precision" => self.top(),
            "const" => {
                self.next();
                let ty = self.read_type()?;
                self.variables(ty, true, None)
            }
            _ if self.at_type() && !matches!(self.peek_at(1), Tok::Sign("(")) => {
                let ty = self.read_type()?;
                if self.take(";") {
                    return Ok(());
                }
                self.variables(ty, false, None)
            }
            _ => {
                let value = self.expression()?;
                self.want(";")?;
                let code = self.value(&value)?;
                self.emit(&format!("(void)({code});"))
            }
        }
    }

    /// Leaves the function without a value, or with zeros.
    fn leave(&mut self, discard: bool) -> Res<()> {
        let result = self.body.as_ref().map_or(VOID, |b| b.result);
        let value = if result == VOID { String::new() } else { format!(" {}", zero(result)) };
        let first = if discard { "discard_fragment(); " } else { "" };
        self.emit(&format!("{{ {first}return{value}; }}"))
    }

    /// `for (int i = 0; i < 9; i++)`: other loops are not allowed, so that each one ends.
    fn a_loop(&mut self) -> Res<()> {
        self.next();
        self.want("(")?;
        self.scopes.push(HashMap::new());
        self.emit("{")?;
        let line = self.line();
        self.take_word("const");
        let ty = if self.at_type() { self.read_type()? } else { VOID };
        if ty != INT && ty != FLOAT {
            return fault(line, "a loop must begin with a variable of type int or float");
        }
        let Tok::Name(name) = self.peek().clone() else { return self.fail("a name is missing") };
        let mut index = (String::new(), 0.0);
        self.variables(ty, false, Some(&mut index))?;
        self.want(";")?;
        let (code, start) = index;
        let own = |r: &mut Self| -> Res<()> {
            if !r.take_word(&name) {
                return r.fail(format!("the loop must look at and change '{name}' only"));
            }
            Ok(())
        };
        own(self)?;
        let Tok::Sign(sign @ ("<" | ">" | "<=" | ">=" | "==" | "!=")) = self.next() else {
            return fault(line, "the condition of a loop must compare its variable");
        };
        let end = self.binary(SUMS)?;
        let Some(limit) = end.known.filter(|_| end.ty == ty) else {
            return fault(end.line, "the end of a loop must be a constant number of the same type");
        };
        self.want(";")?;
        let step = if self.is("++") || self.is("--") {
            let up = self.is("++");
            self.next();
            own(self)?;
            if up { 1.0 } else { -1.0 }
        } else {
            own(self)?;
            match self.next() {
                Tok::Sign("++") => 1.0,
                Tok::Sign("--") => -1.0,
                Tok::Sign(sign @ ("+=" | "-=")) => {
                    let by = self.assignment()?;
                    let Some(v) = by.known.filter(|_| by.ty == ty) else {
                        return fault(by.line, "the step of a loop must be a constant number of the same type");
                    };
                    if sign == "+=" { v } else { -v }
                }
                _ => return fault(line, "a loop must change its variable with ++, --, += or -="),
            }
        };
        self.want(")")?;
        let rounds = rounds(ty == INT, start, sign, limit, step);
        let Some(rounds) = rounds.filter(|r| *r <= MAX_ROUNDS) else {
            return fault(line, "the loop has too many rounds, or it counts further than an int can");
        };
        let number = |v: f64| if ty == INT { int(v as i32) } else { float(v as f32) };
        // The count holds whatever the numbers of the processor do.
        let guard = format!("n{}", self.number());
        // Also after the last round it must not be left open what the sum is.
        let next = if ty == INT { format!("{code} = add({code}, {})", number(step)) } else { format!("{code} += {}", number(step)) };
        let turn = if self.body.as_ref().is_some_and(|b| b.free > 0) { "turn() && " } else { "" };
        let head = format!("for (int {guard} = 0; {turn}{guard} < {rounds} && {code} {sign} {}; {guard}++, {next})", number(limit));
        self.emit(&head)?;
        let Some(body) = &mut self.body else { return self.fail("a loop outside of a function") };
        let outer = body.rounds;
        body.rounds = outer.saturating_mul(rounds.max(1));
        body.loops += 1;
        let f = body.function;
        let now = body.rounds;
        let free = body.free > 0;
        if let Some(f) = self.functions.get_mut(f) {
            let all = if free { &mut f.free_rounds } else { &mut f.rounds };
            *all = all.saturating_add(now);
            if *all > MAX_ROUNDS {
                return fault(line, "the loops have too many rounds");
            }
        }
        self.inner()?;
        self.scopes.pop();
        if let Some(body) = &mut self.body {
            body.rounds = outer;
            body.loops -= 1;
        }
        self.emit("}")
    }

    /// Whether a loop of the newer version is one that [`Reader::a_loop`] takes: a variable that starts with, goes to
    /// and changes by numbers that are known, and that nothing in the loop changes.
    fn is_counted(&self) -> bool {
        let mut i = 2;
        let word = |i: usize, w: &str| matches!(self.peek_at(i), Tok::Name(n) if &**n == w);
        i += usize::from(word(i, "const"));
        i += usize::from(["lowp", "mediump", "highp"].iter().any(|w| word(i, w)));
        let float = word(i, "float");
        if !float && !word(i, "int") {
            return false;
        }
        let Tok::Name(name) = self.peek_at(i + 1) else { return false };
        // Numbers of the same type and constants, up to a sign.
        let known = |from: usize, end: &str| {
            (from..from + 32).find_map(|i| match self.peek_at(i) {
                Tok::Sign(s) if *s == end => Some(Some(i).filter(|_| i > from)),
                Tok::Sign("+" | "-" | "*" | "/" | "(" | ")") => None,
                Tok::Int(_) if !float => None,
                Tok::Float(_) if float => None,
                Tok::Name(n) if matches!(self.find(n), Some(Sym::Var(v)) if v.known.is_some() && v.ty == if float { FLOAT } else { INT }) => None,
                _ => Some(None),
            })?
        };
        let is_own = |i: usize| matches!(self.peek_at(i), Tok::Name(n) if n == name);
        if *self.peek_at(i + 2) != Tok::Sign("=") {
            return false;
        }
        let Some(first) = known(i + 3, ";") else { return false };
        if !is_own(first + 1) || !matches!(self.peek_at(first + 2), Tok::Sign("<" | ">" | "<=" | ">=" | "!=")) {
            return false;
        }
        let Some(second) = known(first + 3, ";") else { return false };
        let step = |i: usize| matches!(self.peek_at(i), Tok::Sign("++" | "--"));
        let close = if is_own(second + 1) && step(second + 2) || step(second + 1) && is_own(second + 2) {
            second + 3
        } else if is_own(second + 1) && matches!(self.peek_at(second + 2), Tok::Sign("+=" | "-=")) {
            match known(second + 3, ")") {
                Some(end) => end,
                None => return false,
            }
        } else {
            return false;
        };
        if *self.peek_at(close) != Tok::Sign(")") {
            return false;
        }
        let gives_back = self.functions.iter().any(|f| f.params.iter().any(|p| p.1 != Way::In));
        let mut depth = 0u32;
        for i in close + 1.. {
            match self.peek_at(i) {
                Tok::End => return false,
                Tok::Sign("{" | "(") => depth += 1,
                Tok::Sign("}" | ")") => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 && *self.peek_at(i) == Tok::Sign("}") && *self.peek_at(close + 1) == Tok::Sign("{") {
                        return true;
                    }
                }
                Tok::Sign(";") if depth == 0 => return true,
                Tok::Name(n) if n == name => {
                    let changes = |i: usize| {
                        matches!(self.peek_at(i), Tok::Sign("++" | "--" | "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>="))
                    };
                    let is_argument = matches!(self.peek_at(i - 1), Tok::Sign("(" | ",")) && matches!(self.peek_at(i + 1), Tok::Sign(")" | ","));
                    if changes(i + 1) || step(i - 1) || gives_back && is_argument {
                        return false;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// A condition in brackets or before a sign.
    fn condition(&mut self) -> Res<String> {
        let condition = self.expression()?;
        if condition.ty != BOOL {
            return fault(condition.line, "the condition is not a bool");
        }
        self.value(&condition)
    }

    /// A loop whose rounds are not known. All of these count down one number, so that they end.
    fn free_loop(&mut self, kind: &str) -> Res<()> {
        self.next();
        self.out.free = true;
        self.scopes.push(HashMap::new());
        self.emit("{")?;
        // The start runs once, everything else in each round.
        let hoisted = self.hoist(false);
        if kind == "for" {
            self.want("(")?;
            if self.at_type() || self.is_word("const") {
                let constant = self.take_word("const");
                let ty = self.read_type()?;
                self.variables(ty, constant, None)?;
            } else if !self.take(";") {
                let value = self.expression()?;
                self.want(";")?;
                let code = self.value(&value)?;
                self.emit(&format!("(void)({code});"))?;
            }
        }
        let Some(body) = &mut self.body else { return self.fail("a loop outside of a function") };
        let outer = std::mem::replace(&mut body.rounds, 1);
        body.loops += 1;
        body.free += 1;
        let f = body.function;
        if let Some(f) = self.functions.get_mut(f) {
            f.free_rounds = f.free_rounds.saturating_add(1);
        }
        match kind {
            "for" => {
                let condition = if self.is(";") { "true".into() } else { self.condition()? };
                self.want(";")?;
                let step = if self.is(")") {
                    String::new()
                } else {
                    let step = self.expression()?;
                    format!("(void)({})", self.value(&step)?)
                };
                self.want(")")?;
                self.emit(&format!("for (; turn() && {condition}; {step})"))?;
                self.inner()?;
            }
            "while" => {
                self.want("(")?;
                let condition = self.condition()?;
                self.want(")")?;
                self.emit(&format!("while (turn() && {condition})"))?;
                self.inner()?;
            }
            _ => {
                self.emit("do")?;
                self.inner()?;
                if !self.take_word("while") {
                    return self.fail("'while' is missing");
                }
                self.want("(")?;
                let condition = self.condition()?;
                self.want(")")?;
                self.want(";")?;
                self.emit(&format!("while (turn() && {condition});"))?;
            }
        }
        if let Some(body) = &mut self.body {
            body.rounds = outer;
            body.loops -= 1;
            body.free -= 1;
        }
        self.hoist(hoisted);
        self.scopes.pop();
        self.emit("}")
    }

    fn switch(&mut self) -> Res<()> {
        self.next();
        self.want("(")?;
        let of = self.expression()?;
        self.want(")")?;
        if of.ty != INT && of.ty != UINT {
            return fault(of.line, "'switch' : it needs an int");
        }
        let code = self.value(&of)?;
        self.emit(&format!("switch ({code}) {{"))?;
        self.want("{")?;
        self.scopes.push(HashMap::new());
        let hoisted = self.hoist(true);
        if let Some(body) = &mut self.body {
            body.switches += 1;
        }
        let mut seen: Vec<Option<i64>> = Vec::new();
        while !self.take("}") {
            let label = if self.take_word("default") {
                Some(None)
            } else if self.take_word("case") {
                let value = self.deeper(|r| r.expression())?;
                let Some(v) = value.known.filter(|_| value.ty == of.ty) else {
                    return fault(value.line, "'case' : it needs a constant of the same type");
                };
                Some(Some(v as i64))
            } else {
                None
            };
            if let Some(label) = label {
                self.want(":")?;
                if seen.contains(&label) || seen.len() >= 1024 {
                    return self.fail("'case' : the value is there already");
                }
                seen.push(label);
                self.emit(&match label {
                    None => "default: ;".to_owned(),
                    Some(v) if of.ty == UINT => format!("case {v}u: ;"),
                    Some(v) => format!("case {}: ;", int(v as i32)),
                })?;
                continue;
            }
            if seen.is_empty() {
                return self.fail("'switch' : something stands before the first case");
            }
            if *self.peek() == Tok::End {
                return self.fail("'}' is missing");
            }
            self.deeper(|r| r.statement())?;
        }
        if let Some(body) = &mut self.body {
            body.switches -= 1;
        }
        self.hoist(hoisted);
        self.scopes.pop();
        self.emit("}")
    }

    // ----- expressions -----

    fn make(&self, ty: Type, code: String) -> Expr {
        Expr { ty, before: String::new(), code, regs: None, place: Place::None, known: None, line: self.line() }
    }

    fn constant(&self, ty: Type, v: f64) -> Expr {
        let code = match ty.base {
            Base::Int => int(v as i32),
            Base::Uint => format!("{}u", v as u32),
            Base::Bool => (v != 0.0).to_string(),
            _ => float(v as f32),
        };
        Expr { known: Some(v), ..self.make(ty, code) }
    }

    /// Refuses texts that are too long. Each step makes only a little more of them.
    fn fits(&self, e: &Expr) -> Res<()> {
        let more = e.regs.as_ref().map_or(0, |r| r.more.len());
        if e.before.len() + e.code.len() + more > MAX_EXPR {
            return fault(e.line, "the expression is too long");
        }
        Ok(())
    }

    /// The text that gives the value.
    fn value(&mut self, e: &Expr) -> Res<String> {
        self.charge(e.ty);
        let code = self.bare(e)?;
        Ok(if e.before.is_empty() { code } else { format!("({}{code})", e.before) })
    }

    /// The same without what has to run before.
    fn bare(&mut self, e: &Expr) -> Res<String> {
        self.fits(e)?;
        match &e.regs {
            None => Ok(e.code.clone()),
            Some(regs) => self.load(e.ty, regs),
        }
    }

    /// Reads a uniform from its registers.
    fn load(&mut self, ty: Type, regs: &Regs) -> Res<String> {
        if regs.first.is_some() {
            return self.fail("an array of blocks needs an index");
        }
        if ty.array > 0 || matches!(ty.base, Base::Struct(_)) {
            let n = self.loader(ty, regs)?;
            self.unnamed(ty)?;
            return Ok(format!("g{n}({}, {}{})", regs.base, regs.at, regs.more));
        }
        let reg = |i: u32| format!("{}[{}{}]", regs.base, regs.at + i, regs.more);
        if regs.std && !ty.is_matrix() {
            let (from, rows) = (regs.side as usize, usize::from(ty.rows));
            let side = "xyzw".get(from..from + rows).unwrap_or("x");
            let value = format!("{}.{side}", reg(0));
            let name = name_of(Type::new(if ty.base == Base::Bool { Base::Uint } else { ty.base }, 1, ty.rows));
            return Ok(match ty.base {
                Base::Float => value,
                Base::Bool => format!("(as_type<{name}>({value}) != {name}(0u))"),
                _ => format!("as_type<{name}>({value})"),
            });
        }
        Ok(match ty.base {
            _ if ty.is_matrix() && regs.rows => {
                let rows = u32::from(ty.rows);
                let column = |c: usize| (0..rows).map(|r| format!("{}.{}", reg(r), ["x", "y", "z", "w"][c])).collect::<Vec<_>>().join(", ");
                let columns: Vec<String> = (0..usize::from(ty.cols)).map(|c| format!("float{rows}({})", column(c))).collect();
                format!("{}({})", name_of(ty), columns.join(", "))
            }
            _ if ty.is_matrix() => {
                let side = SIDES[usize::from(ty.rows)];
                let columns: Vec<String> = (0..ty.cols.into()).map(|i| format!("{}{side}", reg(i))).collect();
                format!("{}({})", name_of(ty), columns.join(", "))
            }
            base => {
                let value = format!("{}{}", reg(0), SIDES[usize::from(ty.rows)]);
                match base {
                    // The host puts their bits there.
                    Base::Int | Base::Uint => format!("as_type<{}>({value})", name_of(Type::new(base, 1, ty.rows))),
                    Base::Bool => format!("({value} != {})", zero(Type::new(Base::Float, 1, ty.rows))),
                    _ => value,
                }
            }
        })
    }

    /// The function that reads all of an array or a structure, from the register `i` on. It is written once for a
    /// type, as the text would else be as long as the uniform wherever that is used.
    fn loader(&mut self, ty: Type, of: &Regs) -> Res<u32> {
        let (std, rows) = (of.std, of.std && of.rows);
        if let Some(n) = self.loaders.get(&(ty, std, rows)) {
            return Ok(*n);
        }
        self.room(ty)?;
        let n = self.number();
        let name = name_of(ty);
        let mut code = format!("  {name} g{n}(constant float4* u, uint i) {{ {name} v = {{}};");
        if ty.array > 0 {
            let one = ty.element();
            let size = if std { self.lies(ty, rows).1 / 16 / ty.array } else { self.registers(one) };
            let from = Regs { more: format!(" + i + k * {size}u"), std, rows, ..Regs::plain(0) };
            let _ = write!(code, " for (uint k = 0u; k < {}u; k++) v[k] = {};", ty.array, self.load(one, &from)?);
        } else if let Base::Struct(s) = ty.base {
            let fields: Vec<Type> = self.structs.get(usize::from(s)).map_or(Vec::new(), |s| s.fields.iter().map(|f| f.1).collect());
            let places = self.structs.get(usize::from(s)).filter(|_| std).map(|s| self.places(s, rows).0);
            let mut at = 0;
            for (m, ty) in fields.into_iter().enumerate() {
                let mut from = Regs { more: " + i".into(), ..Regs::plain(at) };
                if let Some((byte, rows)) = places.as_ref().and_then(|p| p.get(m)) {
                    from = Regs { at: byte / 16, side: byte % 16 / 4, std, rows: *rows, ..from };
                }
                let _ = write!(code, " v.m{m} = {};", self.load(ty, &from)?);
                at += self.registers(ty);
            }
        }
        code.push_str(" return v; }\n");
        self.out.members.push_str(&code);
        self.check_size()?;
        self.loaders.insert((ty, std, rows), n);
        Ok(n)
    }

    fn expression(&mut self) -> Res<Expr> {
        let mut a = self.assignment()?;
        while self.take(",") {
            let b = self.assignment()?;
            let code = format!("((void)({}), {})", self.value(&a)?, self.value(&b)?);
            a = self.make(b.ty, code);
            self.unnamed(b.ty)?;
            self.fits(&a)?;
        }
        Ok(a)
    }

    fn assignment(&mut self) -> Res<Expr> {
        self.deeper(|r| {
            let a = r.choice()?;
            let sign = match *r.peek() {
                Tok::Sign(sign @ ("=" | "+=" | "-=" | "*=" | "/=")) => sign,
                Tok::Sign(sign @ ("%=" | "&=" | "|=" | "^=" | "<<=" | ">>=")) if r.es3 => sign,
                Tok::Sign(sign @ ("%=" | "&=" | "|=" | "^=" | "<<=" | ">>=")) => return r.fail(format!("'{sign}' : the language does not have it")),
                _ => return Ok(a),
            };
            r.next();
            let b = r.assignment()?;
            r.assign(&a, sign, &b)
        })
    }

    fn assign(&mut self, a: &Expr, sign: &str, b: &Expr) -> Res<Expr> {
        if matches!(a.place, Place::None | Place::Fixed) || a.regs.is_some() {
            return fault(a.line, format!("'{sign}' : what is on the left cannot be changed"));
        }
        if !self.es3 && (a.ty.array > 0 || self.has_array(a.ty)) {
            return fault(a.line, format!("'{sign}' : arrays cannot be assigned"));
        }
        let value = if sign == "=" {
            b.clone()
        } else {
            let left = Expr { place: Place::None, known: None, before: String::new(), ..a.clone() };
            self.operate(sign.strip_suffix('=').unwrap_or(sign), &left, b)?
        };
        if value.ty != a.ty {
            return fault(b.line, format!("'{sign}' : cannot convert from {} to {}", say(value.ty), say(a.ty)));
        }
        let code = format!("({}{} = {})", a.before, a.code, self.value(&value)?);
        let e = self.make(a.ty, code);
        self.fits(&e)?;
        Ok(e)
    }

    fn has_array(&self, ty: Type) -> bool {
        let Base::Struct(n) = ty.base else { return false };
        // Structures are at most four deep.
        self.structs.get(usize::from(n)).is_some_and(|s| s.fields.iter().any(|f| f.1.array > 0 || self.has_array(f.1)))
    }

    fn choice(&mut self) -> Res<Expr> {
        let c = self.binary(0)?;
        if !self.take("?") {
            return Ok(c);
        }
        let a = self.deeper(|r| r.expression())?;
        self.want(":")?;
        let b = self.assignment()?;
        if c.ty != BOOL || a.ty != b.ty || a.ty.array > 0 || a.ty.is_sampler() {
            return fault(c.line, format!("'?:' : wrong operand types {}, {} and {}", say(c.ty), say(a.ty), say(b.ty)));
        }
        if a.ty == VOID {
            return fault(c.line, "'?:' : there is no value");
        }
        let code = format!("({} ? {} : {})", self.value(&c)?, self.value(&a)?, self.value(&b)?);
        self.unnamed(a.ty)?;
        let known = c.known.and_then(|c| if c != 0.0 { a.known } else { b.known });
        Ok(Expr { known, ..self.make(a.ty, code) })
    }

    /// What signs from `least` on hold together. A sign with a higher number binds more.
    fn binary(&mut self, least: usize) -> Res<Expr> {
        let mut a = self.unary()?;
        // What was put into variables. It is on the left of everything, so it always runs, and first.
        let (mut early, mut count) = (String::new(), 0);
        loop {
            let Tok::Sign(sign) = *self.peek() else { break };
            let Some(level) = LEVELS.iter().position(|signs| signs.contains(&sign)).filter(|l| *l >= least) else { break };
            if !self.es3 && matches!(sign, "%" | "&" | "|" | "^" | "<<" | ">>") {
                return self.fail(format!("'{sign}' : the language does not have it"));
            }
            self.next();
            let b = self.binary(level + 1)?;
            a = self.operate(sign, &a, &b)?;
            self.fits(&a)?;
            count += 1;
            if count % SIGNS == 0 && !is_short(&a.code) {
                let name = self.temp(a.ty)?;
                let _ = write!(early, "{}{name} = {}, ", a.before, a.code);
                a = Expr { known: a.known, ..self.make(a.ty, name) };
                if early.len() > MAX_EXPR {
                    return fault(a.line, "the expression is too long");
                }
            }
        }
        if !early.is_empty() {
            early.push_str(&a.before);
            a.before = early;
            self.fits(&a)?;
        }
        Ok(a)
    }

    fn operate(&mut self, sign: &str, a: &Expr, b: &Expr) -> Res<Expr> {
        let (x, y) = (self.value(a)?, self.value(b)?);
        let (s, t) = (a.ty, b.ty);
        let wrong = || fault(a.line, format!("'{sign}' : wrong operand types {} and {}", say(s), say(t)));
        let known = a.known.zip(b.known).and_then(|(x, y)| fold(sign, s, x, y));
        let truth = |code: String| Ok(Expr { known, ..self.make(BOOL, code) });
        match sign {
            "||" | "&&" if s == BOOL && t == BOOL => return truth(format!("({x} {sign} {y})")),
            "^^" if s == BOOL && t == BOOL => return truth(format!("({x} != {y})")),
            "<" | ">" | "<=" | ">=" if s == t && s.is_scalar() && s.is_numeric() => return truth(format!("({x} {sign} {y})")),
            "==" | "!=" if s == t && s.is_plain() => {
                let not = if sign == "!=" { "!" } else { "" };
                return truth(match (s.is_matrix(), s.rows) {
                    (false, 1) => format!("({x} {sign} {y})"),
                    (false, _) => format!("({not}all({x} == {y}))"),
                    _ => format!("({not}same({x}, {y}))"),
                });
            }
            "==" | "!=" if s == t && matches!(s.base, Base::Struct(_)) => {
                return fault(a.line, "comparing structures is not supported");
            }
            "%" | "&" | "|" | "^" | "<<" | ">>" if s.is_whole() && t.is_whole() => {
                let shifts = matches!(sign, "<<" | ">>");
                if s.base != t.base && !shifts || s != t && !t.is_scalar() && (shifts || !s.is_scalar()) {
                    return wrong();
                }
                if let Some(v) = known {
                    return Ok(self.constant(s, v));
                }
                let wide = if s.is_scalar() { Type { base: s.base, ..t } } else { s };
                let name = name_of(wide);
                let bits = name_of(Type { base: Base::Uint, ..wide });
                return Ok(self.make(wide, match sign {
                    "%" => format!("rem({name}({x}), {name}({y}))"),
                    "<<" => format!("shl({name}({x}), {bits}({y}))"),
                    ">>" => format!("shr({name}({x}), {bits}({y}))"),
                    _ => format!("({name}({x}) {sign} {name}({y}))"),
                }));
            }
            "+" | "-" | "*" | "/" => {}
            _ => return wrong(),
        }
        if !s.is_numeric() || !t.is_numeric() || s.base != t.base {
            return wrong();
        }
        if let Some(v) = known {
            return Ok(self.constant(s, v));
        }
        let wide = if s.is_scalar() { t } else { s };
        if s.is_whole() {
            if !s.is_scalar() && !t.is_scalar() && s != t {
                return wrong();
            }
            let word = match sign {
                "+" => "add",
                "-" => "sub",
                "*" => "mul",
                _ => "quot",
            };
            let name = name_of(wide);
            return Ok(self.make(wide, format!("{word}({name}({x}), {name}({y}))")));
        }
        if !s.is_matrix() && !t.is_matrix() {
            if !s.is_scalar() && !t.is_scalar() && s != t {
                return wrong();
            }
            return Ok(self.make(wide, format!("({x} {sign} {y})")));
        }
        // Matrices.
        if sign == "*" {
            let ty = match (s.is_matrix(), t.is_matrix()) {
                (true, true) if s.cols == t.rows => Type { rows: s.rows, ..t },
                (true, false) if t.is_scalar() => s,
                (false, true) if s.is_scalar() => t,
                (true, false) if t.rows == s.cols => vec(s.rows),
                (false, true) if s.rows == t.rows => vec(t.cols),
                _ => return wrong(),
            };
            return Ok(self.make(ty, format!("({x} * {y})")));
        }
        let fill = |ty: Type, code: String| if ty.is_scalar() { format!("fill<{}>({code})", name_of(wide)) } else { code };
        if (!s.is_scalar() && s != wide) || (!t.is_scalar() && t != wide) {
            return wrong();
        }
        let (x, y) = (fill(s, x), fill(t, y));
        Ok(self.make(wide, if sign == "/" { format!("quot({x}, {y})") } else { format!("({x} {sign} {y})") }))
    }

    fn unary(&mut self) -> Res<Expr> {
        self.deeper(|r| {
            let line = r.line();
            let Tok::Sign(sign @ ("+" | "-" | "!" | "++" | "--" | "~")) = *r.peek() else { return r.postfix() };
            r.next();
            let a = r.unary()?;
            let x = r.value(&a)?;
            match sign {
                "~" if r.es3 && a.ty.is_whole() => {
                    let known = a.known.map(|v| if a.ty == INT { f64::from(!(v as i32)) } else { f64::from(!(v as u32)) });
                    Ok(match known {
                        Some(v) => r.constant(a.ty, v),
                        None => r.make(a.ty, format!("(~{x})")),
                    })
                }
                "+" if a.ty.is_numeric() => Ok(Expr { place: Place::None, ..a }),
                "-" if a.ty.is_numeric() => {
                    if let Some(v) = a.known {
                        return Ok(r.constant(a.ty, match a.ty.base {
                            Base::Int => f64::from((v as i32).wrapping_neg()),
                            Base::Uint => f64::from((v as u32).wrapping_neg()),
                            _ => -v,
                        }));
                    }
                    let code = match (a.ty.base, a.ty.is_matrix()) {
                        (Base::Int | Base::Uint, _) => format!("sub({}, {x})", zero(a.ty)),
                        (_, true) => format!("({x} * -1.0f)"),
                        _ => format!("(-{x})"),
                    };
                    Ok(r.make(a.ty, code))
                }
                "!" if a.ty == BOOL => {
                    let known = a.known.map(|v| f64::from(v == 0.0));
                    Ok(Expr { known, ..r.make(BOOL, format!("(!{x})")) })
                }
                "++" | "--" if a.ty.is_numeric() => {
                    let one = r.constant(Type::one(a.ty.base), 1.0);
                    r.assign(&a, if sign == "++" { "+=" } else { "-=" }, &one)
                }
                _ => fault(line, format!("'{sign}' : wrong operand type {}", say(a.ty))),
            }
        })
    }

    fn postfix(&mut self) -> Res<Expr> {
        let mut a = self.primary()?;
        loop {
            if self.take(".") {
                let Tok::Name(name) = self.next() else { return self.fail("a name is missing after '.'") };
                if self.es3 && &*name == "length" && a.ty.array > 0 && self.take("(") {
                    self.want(")")?;
                    a = self.constant(INT, a.ty.array.into());
                    continue;
                }
                a = self.member(a, &name)?;
            } else if self.take("[") {
                let i = self.deeper(|r| r.expression())?;
                self.want("]")?;
                a = self.index(a, &i)?;
            } else if self.is("++") || self.is("--") {
                let Tok::Sign(sign) = self.next() else { return Ok(a) };
                if !a.ty.is_numeric() {
                    return fault(a.line, format!("'{sign}' : wrong operand type {}", say(a.ty)));
                }
                let one = self.constant(Type::one(a.ty.base), 1.0);
                let place = Expr { before: String::new(), ..a.clone() };
                let changed = self.assign(&place, if sign == "++" { "+=" } else { "-=" }, &one)?;
                let old = self.temp(a.ty)?;
                let code = format!("({}{old} = {}, {}, {old})", a.before, a.code, changed.code);
                a = self.make(a.ty, code);
            } else {
                return Ok(a);
            }
            self.fits(&a)?;
        }
    }

    fn member(&mut self, a: Expr, name: &str) -> Res<Expr> {
        if a.ty.array > 0 {
            return self.fail(format!("'{name}' : an array has no parts with names"));
        }
        if let Base::Struct(n) = a.ty.base {
            let fields = self.structs.get(usize::from(n)).map_or(&[][..], |s| &s.fields);
            let Some(i) = fields.iter().position(|f| &*f.0 == name) else {
                return self.fail(format!("'{name}' : the structure has no such field"));
            };
            let ty = fields[i].1;
            let before: u32 = fields[..i].iter().map(|f| self.registers(f.1)).sum();
            return Ok(match a.regs {
                Some(regs) if regs.first.is_some() => return self.fail("an array of blocks needs an index"),
                Some(regs) if regs.std => {
                    let places = self.structs.get(usize::from(n)).map(|s| self.places(s, regs.rows).0).unwrap_or_default();
                    let (byte, rows) = places.get(i).copied().unwrap_or_default();
                    Expr { ty, regs: Some(Regs { at: regs.at + byte / 16, side: byte % 16 / 4, rows, ..regs }), ..a }
                }
                Some(regs) => Expr { ty, regs: Some(Regs { at: regs.at + before, ..regs }), ..a },
                None => Expr { ty, code: format!("{}.m{i}", a.code), known: None, ..a },
            });
        }
        let rows = usize::from(a.ty.rows);
        if a.ty.is_matrix() || rows < 2 || !a.ty.is_plain() || name.is_empty() || name.len() > 4 {
            return self.fail(format!("'{name}' : {} has no such part", say(a.ty)));
        }
        let mut parts = String::new();
        let set = ["xyzw", "rgba", "stpq"].iter().find(|s| name.chars().all(|c| s.contains(c)));
        for c in name.chars() {
            match set.and_then(|s| s.find(c)).filter(|i| *i < rows) {
                Some(i) => parts.push(['x', 'y', 'z', 'w'][i]),
                None => return self.fail(format!("'{name}' : {} has no such part", say(a.ty))),
            }
        }
        let twice = parts.char_indices().any(|(i, c)| parts[..i].contains(c));
        let place = match a.place {
            Place::Whole | Place::Part if !twice => Place::Part,
            Place::None => Place::None,
            _ => Place::Fixed,
        };
        let ty = Type { rows: name.len() as u8, ..a.ty };
        let code = format!("{}.{parts}", self.bare(&a)?);
        Ok(Expr { place, before: a.before, ..self.make(ty, code) })
    }

    fn index(&mut self, mut a: Expr, i: &Expr) -> Res<Expr> {
        let (ty, size) = match a.ty {
            t if t.array > 0 => (t.element(), t.array),
            t if t.is_matrix() => (Type { cols: 1, ..t }, t.cols.into()),
            t if t.is_plain() && t.rows > 1 => (Type::one(t.base), t.rows.into()),
            t => return fault(a.line, format!("'[]' : {} has no parts", say(t))),
        };
        if i.ty != INT && i.ty != UINT {
            return fault(i.line, "'[]' : an index must be an int");
        }
        let at = match i.known {
            Some(v) if v >= 0.0 && v < f64::from(size) => (v as u32).to_string(),
            Some(_) => return fault(i.line, "'[]' : the index is out of range"),
            None => {
                let value = self.value(i)?;
                if a.regs.as_ref().is_some_and(|r| r.first.is_some()) {
                    return fault(i.line, "'[]' : the index of a block must be constant");
                }
                self.room(INT)?;
                let name = self.temp_line("uint", "0u")?;
                let _ = write!(a.before, "{name} = at({value}, {size}u), ");
                name
            }
        };
        let is_array = a.ty.array > 0;
        if let Some(regs) = a.regs.clone().filter(|r| is_array || a.ty.is_matrix() && !r.rows) {
            let one = match (is_array, regs.std) {
                (true, true) => self.lies(a.ty, regs.rows).1 / 16 / size,
                (true, false) => self.registers(ty),
                _ => 1,
            };
            let regs = match (i.known, regs.first) {
                (Some(v), Some(first)) => Regs { base: format!("b{}", first + v as u32), first: None, ..regs },
                (Some(v), None) => Regs { at: regs.at + v as u32 * one, ..regs },
                (None, _) => Regs { more: format!("{} + {at} * {one}u", regs.more), ..regs },
            };
            return Ok(Expr { ty, regs: Some(regs), ..a });
        }
        let place = match a.place {
            Place::Whole | Place::Part if !is_array && !a.ty.is_matrix() => Place::Part,
            place => place,
        };
        let code = format!("{}[{at}]", self.bare(&a)?);
        Ok(Expr { place, before: a.before, ..self.make(ty, code) })
    }

    fn primary(&mut self) -> Res<Expr> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Int(v) => {
                self.next();
                Ok(self.constant(INT, v.into()))
            }
            Tok::Uint(v) => {
                self.next();
                Ok(self.constant(UINT, v.into()))
            }
            Tok::Float(v) => {
                self.next();
                Ok(self.constant(FLOAT, v.into()))
            }
            Tok::Sign("(") => {
                self.next();
                let a = self.deeper(|r| r.expression())?;
                self.want(")")?;
                Ok(a)
            }
            Tok::Name(name) => {
                if &*name == "true" || &*name == "false" {
                    self.next();
                    return Ok(self.constant(BOOL, f64::from(&*name == "true")));
                }
                if matches!(self.peek_at(1), Tok::Sign("(")) {
                    self.next();
                    return self.call(&name, line);
                }
                if self.es3 && self.at_type() && matches!(self.peek_at(1), Tok::Sign("[")) {
                    let ty = self.read_type()?;
                    let args = self.arguments()?;
                    return self.construct(ty, &args, line);
                }
                self.next();
                let Some(Sym::Var(var)) = self.find(&name).cloned() else {
                    return fault(line, format!("'{name}' : undeclared identifier"));
                };
                match var.link {
                    Link::Uniform(from, to) => {
                        for u in self.out.uniforms.iter_mut().take(to).skip(from) {
                            u.used = true;
                        }
                    }
                    Link::Attribute(n) => self.out.attributes[n].used = true,
                    Link::Varying(n) => self.out.varyings[n].used = true,
                    Link::Depth => self.out.depth = true,
                    Link::None => {}
                }
                Ok(Expr { ty: var.ty, before: String::new(), code: var.code, regs: var.regs, place: var.place, known: var.known, line })
            }
            tok => self.fail(format!("'{}' : syntax error", show(&tok))),
        }
    }

    fn arguments(&mut self) -> Res<Vec<Expr>> {
        self.want("(")?;
        let mut args = Vec::new();
        if self.is_word("void") && matches!(self.peek_at(1), Tok::Sign(")")) {
            self.next();
        }
        while !self.is(")") {
            args.push(self.assignment()?);
            if args.len() > 256 {
                return self.fail("too many arguments");
            }
            if !self.take(",") {
                break;
            }
            if self.is(")") {
                return self.fail("an argument is missing");
            }
        }
        self.want(")")?;
        if let Some(a) = args.iter().find(|a| a.ty == VOID) {
            return fault(a.line, "an argument has no value");
        }
        Ok(args)
    }

    fn call(&mut self, name: &Arc<str>, line: u32) -> Res<Expr> {
        let args = self.arguments()?;
        let is_type = type_word(name, self.es3).or(match self.find(name) {
            Some(Sym::Struct(n)) => Some(Type::one(Base::Struct(*n))),
            Some(Sym::Var(_)) => return fault(line, format!("'{name}' : this is not a function")),
            Some(Sym::Precision) | None => None,
        });
        if let Some(ty) = is_type {
            return self.construct(ty, &args, line);
        }
        let own = self.by_name.get(name).cloned().unwrap_or_default();
        let fits = |f: &usize| self.functions.get(*f).is_some_and(|f| f.params.iter().map(|p| p.0).eq(args.iter().map(|a| a.ty)));
        if let Some(f) = own.into_iter().find(fits) {
            return self.call_own(f, &args, line);
        }
        if self.es3 && &**name == "modf" {
            return self.modf(&args, line);
        }
        let mut codes = Vec::new();
        for a in &args {
            codes.push(self.value(a)?);
        }
        let types: Vec<Type> = args.iter().map(|a| a.ty).collect();
        let known: Option<Vec<f64>> = args.iter().map(|a| a.known).collect();
        if let Some(v) = known.and_then(|v| builtins::fold(name, &types, &v)) {
            return Ok(self.constant(FLOAT, v));
        }
        let codes: Vec<_> = codes.into_iter().map(builtins::Once::new).collect();
        let made = if self.es3 {
            builtins3::call(name, &types, codes, self.stage)
        } else if let Some(plain) = builtins3::plain_name(name, &types).filter(|_| self.levels && self.stage == Stage::Fragment) {
            self.out.wants_more = true;
            builtins3::texture(plain, &types, codes, self.stage)
        } else {
            builtins::call(name, &types, codes, self.stage, self.derivatives, false)
        };
        match made {
            Some((ty, code)) => {
                let e = self.make(ty, code);
                self.fits(&e)?;
                Ok(e)
            }
            None => {
                let types: Vec<String> = types.iter().map(|t| say(*t)).collect();
                fault(line, format!("'{name}' : no matching overloaded function found for ({})", types.join(", ")))
            }
        }
    }

    /// `modf(x, i)`: the only function of the language that changes an argument.
    fn modf(&mut self, args: &[Expr], line: u32) -> Res<Expr> {
        let [x, whole] = args else { return fault(line, "'modf' : it takes two values") };
        if x.ty != whole.ty || !x.ty.is_plain() || x.ty.is_matrix() || x.ty.base != Base::Float || matches!(whole.place, Place::None | Place::Fixed) {
            return fault(line, "'modf' : it takes a float and a variable of the same type");
        }
        let value = self.value(x)?;
        let from = self.temp(x.ty)?;
        let code = format!("({from} = {value}, {}{} = trunc({from}), {from} - trunc({from}))", whole.before, whole.code);
        Ok(self.make(x.ty, code))
    }

    fn call_own(&mut self, f: usize, args: &[Expr], line: u32) -> Res<Expr> {
        let Some(body) = &self.body else {
            return fault(line, "a function of the shader is not a constant");
        };
        let (caller, times, free) = (body.function, body.rounds, body.free > 0);
        let (result, params) = (self.functions[f].result, self.functions[f].params.clone());
        if let Some(caller) = self.functions.get_mut(caller) {
            caller.calls.push((f, times, free));
        }
        let (mut before, mut after) = (String::new(), String::new());
        let mut codes = Vec::new();
        for (a, (ty, way)) in args.iter().zip(&params) {
            if *way == Way::In {
                codes.push(self.value(a)?);
                continue;
            }
            if matches!(a.place, Place::None | Place::Fixed) || a.regs.is_some() {
                return fault(a.line, "an argument that the function changes must be a variable");
            }
            // The function works on a copy, which goes back at its end, as the language has it.
            let copy = self.temp(*ty)?;
            let start = if *way == Way::InOut { a.code.clone() } else { zero(*ty) };
            let _ = write!(before, "{}{copy} = {start}, ", a.before);
            let _ = write!(after, ", {} = {copy}", a.code);
            codes.push(copy);
        }
        self.unnamed(result)?;
        let call = format!("f{f}({})", codes.join(", "));
        let code = if after.is_empty() {
            call
        } else if result == VOID {
            format!("({before}{call}{after})")
        } else {
            let kept = self.temp(result)?;
            format!("({before}{kept} = {call}{after}, {kept})")
        };
        let e = self.make(result, code);
        self.fits(&e)?;
        Ok(e)
    }

    /// Makes a value of a type: `vec3(a, b)`.
    fn construct(&mut self, ty: Type, args: &[Expr], line: u32) -> Res<Expr> {
        let mut codes = Vec::new();
        for a in args {
            codes.push(self.value(a)?);
        }
        if ty.array > 0 {
            let ty = if ty.array == OPEN { Type { array: args.len().min(4096) as u32, ..ty } } else { ty };
            if args.len() != ty.array as usize || args.iter().any(|a| a.ty != ty.element()) {
                return fault(line, format!("'{}' : the values do not fit the array", say(ty)));
            }
            self.room(ty)?;
            let e = self.make(ty, format!("{}{{{{{}}}}}", name_of(ty), codes.join(", ")));
            self.fits(&e)?;
            return Ok(e);
        }
        let name = name_of(ty);
        if let Base::Struct(n) = ty.base {
            let fields = self.structs.get(usize::from(n)).map_or(&[][..], |s| &s.fields);
            if !fields.iter().map(|f| f.1).eq(args.iter().map(|a| a.ty)) {
                return fault(line, "the values do not fit the structure");
            }
            self.room(ty)?;
            return Ok(self.make(ty, format!("{name}{{{}}}", codes.join(", "))));
        }
        if !ty.is_plain() || args.is_empty() || args.iter().any(|a| !a.ty.is_plain()) {
            return fault(line, format!("'{}' : it cannot be made of this", say(ty)));
        }
        if ty.is_scalar() {
            let [a] = args else { return fault(line, format!("'{}' : it takes one value", say(ty))) };
            if let Some(v) = a.known {
                let v = match ty.base {
                    Base::Bool => f64::from(v != 0.0),
                    Base::Int if a.ty == UINT => f64::from(v as u32 as i32),
                    Base::Int => f64::from(v as i32),
                    Base::Uint if a.ty == INT => f64::from(v as i32 as u32),
                    Base::Uint => f64::from(v as u32),
                    _ => f64::from(v as f32),
                };
                return Ok(self.constant(ty, v));
            }
            let first = pieces(a.ty, &codes[0]).into_iter().next().unwrap_or_default();
            return Ok(self.make(ty, convert(a.ty.base, ty.base, 1, &first)));
        }
        let single = args.len() == 1 && args[0].ty.is_scalar();
        if single {
            let one = convert(args[0].ty.base, ty.base, 1, &codes[0]);
            // For a matrix, this is what stands on the diagonal.
            return Ok(self.make(ty, format!("{name}({one})")));
        }
        if ty.is_matrix() {
            if let [m] = args {
                if m.ty.is_matrix() {
                    let mut before = String::new();
                    let from = self.once(m.ty, &codes[0], &mut before)?;
                    return Ok(Expr { before, ..self.make(ty, resize(&from, m.ty, ty)) });
                }
            }
            if args.iter().any(|a| a.ty.is_matrix()) {
                return fault(line, format!("'{}' : it cannot be made of a matrix and more", say(ty)));
            }
            let columns = args.len() == usize::from(ty.cols) && args.iter().all(|a| a.ty == vec(ty.rows));
            if columns {
                return Ok(self.make(ty, format!("{name}({})", codes.join(", "))));
            }
        }
        // Each value gives its parts, the last one perhaps not all.
        let need = ty.parts();
        let mut have = 0;
        let mut parts = Vec::new();
        let mut before = String::new();
        for (a, code) in args.iter().zip(&codes) {
            if have >= need {
                return fault(line, format!("'{}' : there are too many values", say(ty)));
            }
            let size = a.ty.parts();
            let left = need - have;
            have += size;
            if a.ty.is_matrix() || ty.is_matrix() || (a.ty.is_scalar()) {
                let base = a.ty.base;
                let code = if a.ty.is_scalar() { code.clone() } else { self.once(a.ty, code, &mut before)? };
                parts.extend(pieces(a.ty, &code).iter().take(left as usize).map(|p| convert(base, ty.base, 1, p)));
            } else {
                let rows = size.min(left);
                let cut = if rows < size { format!("({code}){}", SIDES[rows as usize]) } else { code.clone() };
                parts.push(convert(a.ty.base, ty.base, rows as u8, &cut));
            }
        }
        if have < need {
            return fault(line, format!("'{}' : there are not enough values", say(ty)));
        }
        let code = if ty.is_matrix() {
            let rows = usize::from(ty.rows);
            let columns: Vec<String> = parts.chunks(rows).map(|c| format!("float{rows}({})", c.join(", "))).collect();
            format!("{name}({})", columns.join(", "))
        } else {
            format!("{name}({})", parts.join(", "))
        };
        let e = Expr { before, ..self.make(ty, code) };
        self.fits(&e)?;
        Ok(e)
    }
}

/// Whether a text is a name, a number or a part of a variable: it changes nothing and can stand there more than once.
fn is_short(code: &str) -> bool {
    code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'[' | b']'))
}

/// How often `f` and a number stand before a bracket: the names of the functions of the shader.
pub(super) fn own_calls(code: &str) -> usize {
    let code = code.as_bytes();
    let is_word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    let mut start = 0;
    let mut n = 0;
    for (i, b) in code.iter().enumerate() {
        if is_word(b) {
            continue;
        }
        if let (b'(', Some([b'f', number @ ..])) = (b, code.get(start..i)) {
            n += usize::from(!number.is_empty() && number.iter().all(u8::is_ascii_digit));
        }
        start = i + 1;
    }
    n
}

/// The numbers of a value, one by one.
fn pieces(ty: Type, code: &str) -> Vec<String> {
    let sides = ["x", "y", "z", "w"];
    match (ty.cols, ty.rows) {
        (1, 1) => vec![code.to_owned()],
        (1, r) => sides.iter().take(r.into()).map(|s| format!("({code}).{s}")).collect(),
        (c, r) => (0..c).flat_map(|c| sides.iter().take(r.into()).map(move |s| format!("({code})[{c}].{s}"))).collect(),
    }
}

/// Another kind of number.
fn convert(from: Base, to: Base, rows: u8, code: &str) -> String {
    if from == to {
        return code.to_owned();
    }
    let name = name_of(Type::new(to, 1, rows));
    match (from, to) {
        // What does not fit an int has no value in Metal, so it gets one.
        (Base::Float, Base::Int) => format!("whole({code})"),
        (Base::Float, Base::Uint) => format!("uwhole({code})"),
        (_, Base::Bool) => format!("({code} != {})", zero(Type::new(from, 1, rows))),
        _ => format!("{name}({code})"),
    }
}

/// A matrix of another size, with ones on the diagonal where there was nothing.
fn resize(code: &str, from: Type, to: Type) -> String {
    let rows = usize::from(to.rows);
    let cell = |c: u8, r: u8| if r == c { "1.0f" } else { "0.0f" };
    let columns: Vec<String> = (0..to.cols)
        .map(|c| {
            if c >= from.cols {
                let cells: Vec<&str> = (0..to.rows).map(|r| cell(c, r)).collect();
                format!("float{rows}({})", cells.join(", "))
            } else if from.rows >= to.rows {
                format!("({code})[{c}]{}", if from.rows == to.rows { "" } else { SIDES[rows] })
            } else {
                let more: String = (from.rows..to.rows).map(|r| format!(", {}", cell(c, r))).collect();
                format!("float{rows}(({code})[{c}]{more})")
            }
        })
        .collect();
    format!("{}({})", name_of(to), columns.join(", "))
}

/// Works out a sign between two known numbers.
fn fold(sign: &str, ty: Type, a: f64, b: f64) -> Option<f64> {
    let truth = |v: bool| Some(f64::from(v));
    match sign {
        "||" => return truth(a != 0.0 || b != 0.0),
        "&&" => return truth(a != 0.0 && b != 0.0),
        "^^" => return truth((a != 0.0) != (b != 0.0)),
        "==" => return truth(a == b),
        "!=" => return truth(a != b),
        "<" => return truth(a < b),
        ">" => return truth(a > b),
        "<=" => return truth(a <= b),
        ">=" => return truth(a >= b),
        _ => {}
    }
    if ty == UINT {
        // The number of a shift can be an int, which must not lose its sign before.
        let (a, b) = (a as u32, b as i64 as u32);
        return Some(f64::from(match sign {
            "+" => a.wrapping_add(b),
            "-" => a.wrapping_sub(b),
            "*" => a.wrapping_mul(b),
            "/" => a.checked_div(b)?,
            "%" => a.checked_rem(b)?,
            "&" => a & b,
            "|" => a | b,
            "^" => a ^ b,
            "<<" => a.wrapping_shl(b),
            ">>" => a.wrapping_shr(b),
            _ => return None,
        }));
    }
    if ty == INT {
        let (a, b) = (a as i32, b as i64 as i32);
        return Some(f64::from(match sign {
            "+" => a.wrapping_add(b),
            "-" => a.wrapping_sub(b),
            "*" => a.wrapping_mul(b),
            "/" if b != 0 => a.wrapping_div(b),
            "%" if b != 0 => a.wrapping_rem(b),
            "&" => a & b,
            "|" => a | b,
            "^" => a ^ b,
            "<<" => a.wrapping_shl(b as u32),
            ">>" => a.wrapping_shr(b as u32),
            _ => return None,
        }));
    }
    let (a, b) = (a as f32, b as f32);
    let v = match sign {
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" => a / b,
        _ => return None,
    };
    v.is_finite().then_some(v.into())
}

/// How often a loop runs, if that is not too often and its variable never leaves the numbers of an int.
fn rounds(whole: bool, start: f64, sign: &str, limit: f64, step: f64) -> Option<u64> {
    let goes = |v: f64| match sign {
        "<" => v < limit,
        ">" => v > limit,
        "<=" => v <= limit,
        ">=" => v >= limit,
        "==" => v == limit,
        _ => v != limit,
    };
    let (mut v, mut n) = (start, 0);
    while goes(v) {
        n += 1;
        if n > MAX_ROUNDS {
            return None;
        }
        v = if whole { f64::from((v as i32).checked_add(step as i32)?) } else { f64::from(v as f32 + step as f32) };
    }
    // A processor that rounds in another way may need one more.
    Some(n + u64::from(!whole && n > 0))
}
