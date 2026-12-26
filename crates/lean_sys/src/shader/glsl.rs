//! Translates a shader from GLSL ES 1.00 to the language of Metal.
//!
//! One pass reads, checks and writes. The page's text never gets into the
//! result: names are numbered, numbers are printed anew. What the result can
//! do is bounded: no index leaves its array, every variable begins with zeros, and
//! every loop has a number of rounds that is known here (the rules of appendix
//! A of the language, which WebGL makes a must).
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

use super::builtins;
use super::lex::{fault, read, show, Fault, Source, Tok, Word};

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
}

pub const LIMITS: Limits = Limits { attributes: 16, varyings: 15, uniforms: 1024, textures: 16 };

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
    Float,
    Flat,
    Cube,
    Struct(u16),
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
        matches!(self.base, Base::Flat | Base::Cube)
    }
    pub fn is_matrix(self) -> bool {
        self.cols > 1
    }
    pub fn is_plain(self) -> bool {
        self.array == 0 && matches!(self.base, Base::Bool | Base::Int | Base::Float)
    }
    pub fn is_scalar(self) -> bool {
        self.is_plain() && self.rows == 1
    }
    pub fn is_numeric(self) -> bool {
        self.is_plain() && self.base != Base::Bool
    }
    fn parts(self) -> u32 {
        u32::from(self.cols) * u32::from(self.rows)
    }
}

pub const VOID: Type = Type::one(Base::Void);
pub const BOOL: Type = Type::one(Base::Bool);
pub const INT: Type = Type::one(Base::Int);
pub const FLOAT: Type = Type::one(Base::Float);
pub const fn vec(rows: u8) -> Type {
    Type::new(Base::Float, 1, rows)
}

/// The words for types. `highp` and the like are not among them.
fn type_word(word: &str) -> Option<Type> {
    Some(match word {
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
        "sampler2D" => Type::one(Base::Flat),
        "samplerCube" => Type::one(Base::Cube),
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
}

/// A shader that was translated. Only this module can make one, so its texts are what the head of `glsl.rs` says.
#[derive(Clone, Debug)]
pub struct Shader {
    pub stage: Stage,
    /// The structs of the page, and the members of `Shade`.
    pub(super) structs: String,
    pub(super) members: String,
    /// The function to call.
    pub(super) main: String,
    pub(super) uniforms: Vec<Uniform>,
    /// Registers of four numbers.
    pub(super) registers: u32,
    /// How many samplers of each kind there are, in the order of their units: `(is a cube, member)`.
    pub(super) samplers: Vec<(bool, String)>,
    pub(super) attributes: Vec<Port>,
    pub(super) varyings: Vec<Port>,
    /// Words that one call goes through at most.
    pub(super) work: u64,
}

/// What an expression may be assigned as.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// Not at all, as it is a value.
    None,
    /// Not at all, as it is something that shaders only read.
    Fixed,
    /// It can be passed by reference.
    Whole,
    /// A part of a vector.
    Part,
}

/// Uniform registers, from `at` on, plus what `more` says when it runs.
#[derive(Clone, Debug)]
struct Regs {
    at: u32,
    more: String,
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
struct Var {
    ty: Type,
    code: String,
    regs: Option<Regs>,
    place: Place,
    known: Option<f64>,
    /// To mark it as used.
    link: Link,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Link {
    None,
    /// The first and the end in the list of uniforms.
    Uniform(usize, usize),
    Attribute(usize),
    Varying(usize),
}

#[derive(Clone, Debug)]
enum Sym {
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
    calls: Vec<(usize, u64)>,
    line: u32,
}

struct Struct {
    fields: Vec<(Arc<str>, Type)>,
    /// Registers as a uniform, and depth.
    registers: u32,
    depth: u32,
    bytes: u64,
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
}

struct Reader<'a> {
    stage: Stage,
    source: &'a Source,
    at: usize,
    depth: usize,
    scopes: Vec<HashMap<Arc<str>, Sym>>,
    functions: Vec<Function>,
    by_name: HashMap<Arc<str>, Vec<usize>>,
    structs: Vec<Struct>,
    numbers: u32,
    body: Option<Body>,
    /// The start of all variables of the shader.
    init: String,
    init_temps: String,
    out: Shader,
    derivatives: bool,
    /// Bytes that the result may have, and those of all variables so far.
    most: usize,
    memory: u64,
    /// Work of what is outside of functions.
    start: u64,
    /// The functions that read uniforms of a type with many registers.
    loaders: HashMap<Type, u32>,
}

type Res<T> = Result<T, Fault>;

/// Translates `source`. `extensions` are those of the context, as `GL_...`.
///
/// What is within each other in the shader is so on the stack: there must be 16 MB of it.
pub fn translate(stage: Stage, source: &str, extensions: &[&str]) -> Result<Shader, String> {
    let run = || -> Res<Shader> {
        let source = read(source, extensions)?;
        let mut reader = Reader {
            stage,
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
                structs: String::new(),
                members: String::new(),
                main: String::new(),
                uniforms: Vec::new(),
                registers: 0,
                samplers: Vec::new(),
                attributes: Vec::new(),
                varyings: Vec::new(),
                work: 0,
            },
            derivatives: source.extensions.iter().any(|e| &**e == "GL_OES_standard_derivatives"),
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
        Base::Flat => "Flat".into(),
        Base::Cube => "Cube".into(),
        base => {
            let word = match base {
                Base::Bool => "bool",
                Base::Int => "int",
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
fn say(ty: Type) -> String {
    let word = match (ty.base, ty.cols, ty.rows) {
        (Base::Void, ..) => "void".into(),
        (Base::Struct(_), ..) => "a structure".into(),
        (Base::Flat, ..) => "sampler2D".into(),
        (Base::Cube, ..) => "samplerCube".into(),
        (Base::Bool, 1, 1) => "bool".into(),
        (Base::Int, 1, 1) => "int".into(),
        (Base::Float, 1, 1) => "float".into(),
        (Base::Bool, _, r) => format!("bvec{r}"),
        (Base::Int, _, r) => format!("ivec{r}"),
        (_, 1, r) => format!("vec{r}"),
        (_, c, _) => format!("mat{c}"),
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
        Base::Float if ty.rows == 1 => "0.0f".into(),
        Base::Bool => format!("{}(false)", name_of(ty)),
        Base::Int => format!("{}(0)", name_of(ty)),
        Base::Float => format!("{}(0.0f)", name_of(ty)),
        _ => format!("{}{{}}", name_of(ty)),
    }
}

const SIDES: [&str; 5] = ["", ".x", ".xy", ".xyz", ""];

impl Shader {
    /// Bytes of what it was translated to.
    pub fn size(&self) -> usize {
        self.structs.len() + self.members.len() + self.uniforms.iter().map(|u| u.name.len() + 64).sum::<usize>()
    }
}

impl Reader<'_> {
    // ----- words -----

    fn word(&self) -> &Word {
        // The last one is the end.
        let words = &self.source.words;
        &words[self.at.min(words.len() - 1)]
    }

    fn peek(&self) -> &Tok {
        &self.word().tok
    }

    fn peek_at(&self, n: usize) -> &Tok {
        let words = &self.source.words;
        &words[(self.at + n).min(words.len() - 1)].tok
    }

    fn line(&self) -> u32 {
        self.word().line
    }

    fn next(&mut self) -> Tok {
        let tok = self.peek().clone();
        self.at += 1;
        if let Some(body) = &mut self.body {
            if let Some(f) = self.functions.get_mut(body.function) {
                f.words += 1;
                f.work = f.work.saturating_add(body.rounds);
            }
        } else {
            self.start += 1;
        }
        tok
    }

    fn fail<T>(&self, text: impl Into<String>) -> Res<T> {
        fault(self.line(), text)
    }

    fn is(&self, sign: &str) -> bool {
        matches!(self.peek(), Tok::Sign(s) if *s == sign)
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Name(n) if &**n == word)
    }

    fn take(&mut self, sign: &str) -> bool {
        let is = self.is(sign);
        if is {
            self.next();
        }
        is
    }

    fn take_word(&mut self, word: &str) -> bool {
        let is = self.is_word(word);
        if is {
            self.next();
        }
        is
    }

    fn want(&mut self, sign: &str) -> Res<()> {
        if self.take(sign) {
            return Ok(());
        }
        self.fail(format!("'{}' : syntax error, '{sign}' is missing", show(self.peek())))
    }

    /// A name for something new.
    fn new_name(&mut self) -> Res<Arc<str>> {
        let Tok::Name(name) = self.peek().clone() else {
            return self.fail(format!("'{}' : syntax error, a name is missing", show(self.peek())));
        };
        if WORDS.contains(&&*name) || type_word(&name).is_some() {
            return self.fail(format!("'{name}' : a word of the language cannot be a name"));
        }
        if name.starts_with("gl_") || name.starts_with("webgl_") || name.starts_with("_webgl_") {
            return self.fail(format!("'{name}' : the name is reserved"));
        }
        self.next();
        Ok(name)
    }

    fn number(&mut self) -> u32 {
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

    fn declare(&mut self, name: Arc<str>, sym: Sym) -> Res<()> {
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
            _ => type_word(name).is_some() || matches!(self.find(name), Some(Sym::Struct(_))),
        }
    }

    fn read_type(&mut self) -> Res<Type> {
        let line = self.line();
        let given = self.skip_precision();
        let ty = self.type_itself()?;
        if ty.base == Base::Float && !given && self.stage == Stage::Fragment && self.find(PRECISION).is_none() {
            return fault(line, format!("'{}' : no precision specified for (float)", say(ty)));
        }
        Ok(ty)
    }

    /// A type without a precision.
    fn type_itself(&mut self) -> Res<Type> {
        if self.take_word("struct") {
            return self.read_struct();
        }
        if let Tok::Name(name) = self.peek().clone() {
            let ty = match (type_word(&name), self.find(&name)) {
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
                let ty = self.read_array(base)?;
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
        self.structs.push(Struct { fields, registers, depth, bytes });
        if let Some(name) = name {
            self.declare(name, Sym::Struct(n))?;
        }
        Ok(Type::one(Base::Struct(n)))
    }

    /// `[3]` after a name, or nothing.
    fn read_array(&mut self, ty: Type) -> Res<Type> {
        if !self.take("[") {
            return Ok(ty);
        }
        let size = self.expression()?;
        self.want("]")?;
        let n = size.known.filter(|_| size.ty == INT).unwrap_or(0.0);
        if !(1.0..=f64::from(MAX_ARRAY)).contains(&n) {
            return fault(size.line, "the size of an array must be a constant number, more than 0 and not too large");
        }
        if ty.base == Base::Void || self.is("[") {
            return self.fail("there are no such arrays");
        }
        Ok(Type { array: n as u32, ..ty })
    }

    /// Registers of four numbers for a uniform.
    fn registers(&self, ty: Type) -> u32 {
        let one = match ty.base {
            Base::Struct(n) => self.structs.get(usize::from(n)).map_or(0, |s| s.registers),
            Base::Flat | Base::Cube | Base::Void => 0,
            _ => ty.cols.into(),
        };
        one.saturating_mul(ty.array.max(1))
    }

    /// Bytes of a variable, or a few more.
    fn bytes(&self, ty: Type) -> u64 {
        let one = match ty.base {
            Base::Void => 0,
            Base::Struct(n) => self.structs.get(usize::from(n)).map_or(0, |s| s.bytes),
            Base::Flat | Base::Cube => 16,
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
            f.rounds = f.rounds.saturating_add(rounds);
            f.work = f.work.saturating_add(rounds.saturating_mul(16));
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
        /// Rounds, words, work.
        type Cost = (u64, u64, u64);
        fn cost(all: &[Function], f: usize, known: &mut [Option<Cost>], within: &mut Vec<usize>) -> Res<Cost> {
            let Some(function) = all.get(f) else { return Ok((0, 0, 0)) };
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
            for &(callee, times) in &function.calls {
                let (r, w, each) = cost(all, callee, known, within)?;
                work = work.saturating_add(each.saturating_mul(times));
                rounds = rounds.saturating_add(r.saturating_mul(times));
                words = words.saturating_add(w);
            }
            within.pop();
            if rounds > MAX_ROUNDS || words > MAX_INLINE {
                return fault(function.line, format!("'{}' : the loops and calls are too much work", function.name));
            }
            known[f] = Some((rounds, words, work));
            Ok((rounds, words, work))
        }
        let mut known = vec![None; self.functions.len()];
        let (.., work) = cost(&self.functions, main, &mut known, &mut Vec::new())?;
        for (f, function) in self.functions.iter().enumerate() {
            if function.has_body {
                cost(&self.functions, f, &mut known, &mut Vec::new())?;
            }
        }
        Ok(work)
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
                ("gl_FragColor", var(vec(4), "gl_FragData[0]", Place::Whole)),
                ("gl_FragData", var(Type { array: 1, ..vec(4) }, "gl_FragData", Place::Whole)),
            ],
        };
        let l = LIMITS;
        for (name, v) in [
            ("gl_MaxVertexAttribs", l.attributes),
            ("gl_MaxVertexUniformVectors", l.uniforms),
            ("gl_MaxVaryingVectors", l.varyings),
            ("gl_MaxVertexTextureImageUnits", l.textures),
            ("gl_MaxCombinedTextureImageUnits", l.textures * 2),
            ("gl_MaxTextureImageUnits", l.textures),
            ("gl_MaxFragmentUniformVectors", l.uniforms),
            ("gl_MaxDrawBuffers", 1),
        ] {
            let code = int(v as i32);
            list.push((name, Sym::Var(Var { ty: INT, code, regs: None, place: Place::Fixed, known: Some(v.into()), link: Link::None })));
        }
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
            if !(ty == INT || ty == FLOAT || ty.is_sampler()) {
                return self.fail(format!("'{}' : a precision is for numbers and samplers", say(ty)));
            }
            if let Some(scope) = self.scopes.last_mut().filter(|_| ty == FLOAT) {
                scope.insert(PRECISION.into(), Sym::Precision);
            }
            return self.want(";");
        }
        if self.take_word("invariant") {
            if self.is_word("varying") {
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
        for word in ["attribute", "uniform", "varying"] {
            if self.take_word(word) {
                return self.port(word);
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

    /// Attributes, uniforms and varyings.
    fn port(&mut self, kind: &str) -> Res<()> {
        let base = self.read_type()?;
        loop {
            let name = self.new_name()?;
            let ty = self.read_array(base)?;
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
                        self.out.samplers.push((ty.base == Base::Cube, one));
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
                    (String::new(), Some(Regs { at, more: String::new() }))
                };
                let link = Link::Uniform(from, self.out.uniforms.len());
                Var { ty, code, regs, place: Place::Fixed, known: None, link }
            } else {
                let attribute = kind == "attribute";
                if ty.base != Base::Float || (attribute && (ty.array > 0 || self.stage == Stage::Fragment)) {
                    return no("the type or the place is not allowed for this");
                }
                let member = format!("v{}", self.number());
                let _ = writeln!(self.out.members, "  {} {member};", name_of(ty));
                let list = if attribute { &mut self.out.attributes } else { &mut self.out.varyings };
                list.push(Port { name: name.clone(), ty, member: member.clone(), used: false });
                let size: u32 = list.iter().map(|p| u32::from(p.ty.cols) * p.ty.array.max(1)).sum();
                let n = list.len() - 1;
                if size > if attribute { LIMITS.attributes } else { LIMITS.varyings } {
                    return no("too many attributes or varyings");
                }
                let link = if attribute { Link::Attribute(n) } else { Link::Varying(n) };
                let place = if attribute || self.stage == Stage::Fragment { Place::Fixed } else { Place::Whole };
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
            let ty = self.read_array(base)?;
            if ty.base == Base::Void || ty.is_sampler() {
                return self.fail(format!("'{name}' : there are no variables of type {}", say(ty)));
            }
            self.room(ty)?;
            let code = format!("l{}", self.number());
            let mut known = None;
            let mut start = zero(ty);
            if self.take("=") {
                let value = self.assignment()?;
                if value.ty != ty || ty.array > 0 {
                    return fault(value.line, format!("'{name}' : cannot convert from {} to {}", say(value.ty), say(ty)));
                }
                known = value.known.filter(|_| constant);
                if let Some(index) = &mut index {
                    let Some(v) = value.known else { return fault(value.line, "a loop must begin with a constant number") };
                    **index = (code.clone(), v);
                }
                start = self.value(&value)?;
            } else if constant || index.is_some() {
                return self.fail(format!("'{name}' : a value is missing"));
            }
            if self.body.is_some() {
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
        if result.is_sampler() {
            return self.fail(format!("'{name}' : a function cannot return a sampler"));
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
            let ty = self.read_array(ty)?;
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
                    Function { name: name.clone(), result, params: params.clone(), has_body: false, rounds: 1, words: 0, work: 0, calls: Vec::new(), line };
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
        self.body = Some(Body { function: n, result, temps: String::new(), code: String::new(), loops: 0, rounds: 1 });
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
        let done = if self.take("{") { self.statements() } else { self.deeper(|r| r.statement()) };
        self.scopes.pop();
        done?;
        self.emit("}")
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
            "for" => self.a_loop(),
            "while" | "do" => self.fail(format!("'{word}' : this kind of loop is not allowed")),
            "break" | "continue" => {
                self.next();
                if self.body.as_ref().is_none_or(|b| b.loops == 0) {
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
        let end = self.binary(5)?;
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
        let head = format!("for (int {guard} = 0; {guard} < {rounds} && {code} {sign} {}; {guard}++, {next})", number(limit));
        self.emit(&head)?;
        let Some(body) = &mut self.body else { return self.fail("a loop outside of a function") };
        let outer = body.rounds;
        body.rounds = outer.saturating_mul(rounds.max(1));
        body.loops += 1;
        let f = body.function;
        let now = body.rounds;
        if let Some(f) = self.functions.get_mut(f) {
            f.rounds = f.rounds.saturating_add(now);
            if f.rounds > MAX_ROUNDS {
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

    // ----- expressions -----

    fn make(&self, ty: Type, code: String) -> Expr {
        Expr { ty, before: String::new(), code, regs: None, place: Place::None, known: None, line: self.line() }
    }

    fn constant(&self, ty: Type, v: f64) -> Expr {
        let code = match ty.base {
            Base::Int => int(v as i32),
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
        if ty.array > 0 || matches!(ty.base, Base::Struct(_)) {
            let n = self.loader(ty)?;
            self.unnamed(ty)?;
            return Ok(format!("g{n}({}{})", regs.at, regs.more));
        }
        let reg = |i: u32| format!("u[{}{}]", regs.at + i, regs.more);
        Ok(match ty.base {
            _ if ty.is_matrix() => {
                let side = SIDES[usize::from(ty.rows)];
                let columns: Vec<String> = (0..ty.cols.into()).map(|i| format!("{}{side}", reg(i))).collect();
                format!("{}({})", name_of(ty), columns.join(", "))
            }
            base => {
                let value = format!("{}{}", reg(0), SIDES[usize::from(ty.rows)]);
                match base {
                    // The host puts their bits there.
                    Base::Int => format!("as_type<{}>({value})", name_of(Type::new(Base::Int, 1, ty.rows))),
                    Base::Bool => format!("({value} != {})", zero(Type::new(Base::Float, 1, ty.rows))),
                    _ => value,
                }
            }
        })
    }

    /// The function that reads all of an array or a structure, from the register `i` on. It is written once for a
    /// type, as the text would else be as long as the uniform wherever that is used.
    fn loader(&mut self, ty: Type) -> Res<u32> {
        if let Some(n) = self.loaders.get(&ty) {
            return Ok(*n);
        }
        self.room(ty)?;
        let n = self.number();
        let name = name_of(ty);
        let mut code = format!("  {name} g{n}(uint i) {{ {name} v = {{}};");
        if ty.array > 0 {
            let one = ty.element();
            let from = Regs { at: 0, more: format!(" + i + k * {}u", self.registers(one)) };
            let _ = write!(code, " for (uint k = 0u; k < {}u; k++) v[k] = {};", ty.array, self.load(one, &from)?);
        } else if let Base::Struct(s) = ty.base {
            let fields: Vec<Type> = self.structs.get(usize::from(s)).map_or(Vec::new(), |s| s.fields.iter().map(|f| f.1).collect());
            let mut at = 0;
            for (m, ty) in fields.into_iter().enumerate() {
                let _ = write!(code, " v.m{m} = {};", self.load(ty, &Regs { at, more: " + i".into() })?);
                at += self.registers(ty);
            }
        }
        code.push_str(" return v; }\n");
        self.out.members.push_str(&code);
        self.check_size()?;
        self.loaders.insert(ty, n);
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
            let Tok::Sign(sign @ ("=" | "+=" | "-=" | "*=" | "/=")) = *r.peek() else {
                if let Tok::Sign(sign @ ("%=" | "&=" | "|=" | "^=" | "<<=" | ">>=")) = r.peek() {
                    return r.fail(format!("'{sign}' : the language does not have it"));
                }
                return Ok(a);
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
        if a.ty.array > 0 || self.has_array(a.ty) {
            return fault(a.line, format!("'{sign}' : arrays cannot be assigned"));
        }
        let value = if sign == "=" {
            b.clone()
        } else {
            let left = Expr { place: Place::None, known: None, before: String::new(), ..a.clone() };
            self.operate(&sign[..1], &left, b)?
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

    fn binary(&mut self, level: usize) -> Res<Expr> {
        const LEVELS: &[&[&str]] = &[&["||"], &["^^"], &["&&"], &["==", "!="], &["<", ">", "<=", ">="], &["+", "-"], &["*", "/"]];
        let Some(signs) = LEVELS.get(level) else { return self.unary() };
        let mut a = self.binary(level + 1)?;
        // What was put into variables. It is on the left of everything, so it always runs, and first.
        let (mut early, mut count) = (String::new(), 0);
        loop {
            let Tok::Sign(sign) = *self.peek() else { break };
            if !signs.contains(&sign) {
                if level == LEVELS.len() - 1 && matches!(sign, "%" | "&" | "|" | "^" | "<<" | ">>") {
                    return self.fail(format!("'{sign}' : the language does not have it"));
                }
                break;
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
        if s.base == Base::Int {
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
                (true, true) if s == t => s,
                (true, false) if t.is_scalar() => s,
                (false, true) if s.is_scalar() => t,
                (true, false) if t.rows == s.cols => t,
                (false, true) if s.rows == t.cols => s,
                _ => return wrong(),
            };
            return Ok(self.make(ty, format!("({x} * {y})")));
        }
        let fill = |ty: Type, code: String| if ty.is_scalar() { format!("fill{}({code})", wide.cols) } else { code };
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
                "+" if a.ty.is_numeric() => Ok(Expr { place: Place::None, ..a }),
                "-" if a.ty.is_numeric() => {
                    if let Some(v) = a.known {
                        return Ok(r.constant(a.ty, if a.ty == INT { f64::from((v as i32).wrapping_neg()) } else { -v }));
                    }
                    let code = match (a.ty.base, a.ty.is_matrix()) {
                        (Base::Int, _) => format!("sub({}, {x})", zero(a.ty)),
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
                Some(regs) => Expr { ty, regs: Some(Regs { at: regs.at + before, more: regs.more }), ..a },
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
        if i.ty != INT {
            return fault(i.line, "'[]' : an index must be an int");
        }
        let at = match i.known {
            Some(v) if v >= 0.0 && v < f64::from(size) => (v as u32).to_string(),
            Some(_) => return fault(i.line, "'[]' : the index is out of range"),
            None => {
                let value = self.value(i)?;
                self.room(INT)?;
                let name = self.temp_line("uint", "0u")?;
                let _ = write!(a.before, "{name} = at({value}, {size}u), ");
                name
            }
        };
        let is_array = a.ty.array > 0;
        if let Some(regs) = a.regs.clone().filter(|_| is_array || a.ty.is_matrix()) {
            let one = if is_array { self.registers(ty) } else { 1 };
            let regs = match i.known {
                Some(v) => Regs { at: regs.at + v as u32 * one, more: regs.more },
                None => Regs { at: regs.at, more: format!("{} + {at} * {one}u", regs.more) },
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
                    Link::None => {}
                }
                Ok(Expr { ty: var.ty, before: String::new(), code: var.code, regs: var.regs, place: var.place, known: var.known, line })
            }
            tok => self.fail(format!("'{}' : syntax error", show(&tok))),
        }
    }

    fn call(&mut self, name: &Arc<str>, line: u32) -> Res<Expr> {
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
        let is_type = type_word(name).or(match self.find(name) {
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
        let mut codes = Vec::new();
        for a in &args {
            codes.push(self.value(a)?);
        }
        let types: Vec<Type> = args.iter().map(|a| a.ty).collect();
        let known: Option<Vec<f64>> = args.iter().map(|a| a.known).collect();
        if let Some(v) = known.and_then(|v| builtins::fold(name, &types, &v)) {
            return Ok(self.constant(FLOAT, v));
        }
        let codes = codes.into_iter().map(builtins::Once::new).collect();
        match builtins::call(name, &types, codes, self.stage, self.derivatives) {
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

    fn call_own(&mut self, f: usize, args: &[Expr], line: u32) -> Res<Expr> {
        let Some(body) = &self.body else {
            return fault(line, "a function of the shader is not a constant");
        };
        let (caller, times) = (body.function, body.rounds);
        let (result, params) = (self.functions[f].result, self.functions[f].params.clone());
        if let Some(caller) = self.functions.get_mut(caller) {
            caller.calls.push((f, times));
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
                    Base::Int => f64::from(v as i32),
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
                    return Ok(Expr { before, ..self.make(ty, resize(&from, m.ty.cols, ty.cols)) });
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
        (_, Base::Bool) => format!("({code} != {})", zero(Type::new(from, 1, rows))),
        _ => format!("{name}({code})"),
    }
}

/// A matrix of another size, with ones on the diagonal where there was nothing.
fn resize(code: &str, from: u8, to: u8) -> String {
    let columns: Vec<String> = (0..to)
        .map(|c| {
            if c >= from {
                let cells: Vec<&str> = (0..to).map(|r| if r == c { "1.0f" } else { "0.0f" }).collect();
                format!("float{to}({})", cells.join(", "))
            } else if from >= to {
                format!("({code})[{c}]{}", if from == to { "" } else { SIDES[usize::from(to)] })
            } else {
                format!("float{to}(({code})[{c}]{})", ", 0.0f".repeat((to - from).into()))
            }
        })
        .collect();
    format!("float{to}x{to}({})", columns.join(", "))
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
    if ty == INT {
        let (a, b) = (a as i32, b as i32);
        return Some(f64::from(match sign {
            "+" => a.wrapping_add(b),
            "-" => a.wrapping_sub(b),
            "*" => a.wrapping_mul(b),
            "/" if b != 0 => a.wrapping_div(b),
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
