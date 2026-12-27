//! Uniforms that a shader has from a buffer of the page: `layout(std140) uniform Name { vec4 a; } b[2];`.
//!
//! All of them lie as `std140` says, also those that leave it to us. The shader reads them as registers of
//! four numbers, from `b0`, `b1` and so on. The host gives it buffers that reach as far as the block does, and
//! every index is held within its array, so nothing outside is ever read.

use std::fmt::Write;
use std::sync::Arc;

use super::glsl::{name_of, say, Base, Link, Marks, Place, Reader, Regs, Res, Stage, Struct, Sym, Type, Var, LIMITS};
use super::lex::Tok;

/// One number, vector, matrix or array of them in a block, as script sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub name: String,
    pub ty: Type,
    /// In bytes. The last two are 0 if there is no array or matrix.
    pub offset: u32,
    pub array_stride: u32,
    pub matrix_stride: u32,
    pub rows: bool,
}

/// A block of a shader. Each one of an array is one of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub name: String,
    pub size: u32,
    pub members: Vec<Member>,
}

/// `offset`, moved to the next multiple.
fn up(offset: u32, to: u32) -> u32 {
    offset.saturating_add(to - 1) / to * to
}

impl Reader<'_> {
    /// What stands in the brackets after `layout`.
    pub(super) fn layout(&mut self, marks: &mut Marks) -> Res<()> {
        self.want("(")?;
        loop {
            let Tok::Name(name) = self.next() else { return self.fail("a layout is missing") };
            match &*name {
                "location" => {
                    self.want("=")?;
                    marks.location = match self.next() {
                        Tok::Int(v) if (0..64).contains(&v) => Some(v as u32),
                        Tok::Uint(v) if v < 64 => Some(v),
                        _ => return self.fail("'location' : there is no such place"),
                    };
                }
                "std140" | "shared" | "packed" => {}
                "row_major" => marks.rows = Some(true),
                "column_major" => marks.rows = Some(false),
                _ => return self.fail(format!("'{name}' : this layout is not known")),
            }
            if !self.take(",") {
                return self.want(")");
            }
        }
    }

    /// How a type lies in a block: what its place is a multiple of, and its size, in bytes.
    pub(super) fn lies(&self, ty: Type, rows: bool) -> (u32, u32) {
        if ty.array > 0 {
            let (_, one) = self.lies(ty.element(), rows);
            return (16, up(one, 16).saturating_mul(ty.array));
        }
        if let Base::Struct(n) = ty.base {
            return (16, self.structs.get(usize::from(n)).map_or(0, |s| self.places(s, rows).1));
        }
        if ty.is_matrix() {
            return (16, 16 * u32::from(if rows { ty.rows } else { ty.cols }));
        }
        let size = 4 * u32::from(ty.rows);
        (if ty.rows == 3 { 16 } else { size }, size)
    }

    /// Where the fields of a structure are, with how the matrices in each lie, and the size of all.
    pub(super) fn places(&self, of: &Struct, rows: bool) -> (Vec<(u32, bool)>, u32) {
        let mut at = 0;
        let mut out = Vec::new();
        for (i, (_, ty)) in of.fields.iter().enumerate() {
            let rows = of.rows.get(i).copied().flatten().unwrap_or(rows);
            let (align, size) = self.lies(*ty, rows);
            at = up(at, align);
            out.push((at, rows));
            at = at.saturating_add(size);
        }
        (out, up(at, 16))
    }

    /// Lists what script can ask about.
    fn name_members(&self, name: String, ty: Type, offset: u32, rows: bool, out: &mut Vec<Member>) -> Res<()> {
        if out.len() >= 1024 {
            return self.fail("too many uniforms in a block");
        }
        let one = self.lies(ty.element(), rows).1;
        let stride = up(one, 16);
        let Base::Struct(n) = ty.base else {
            let array_stride = if ty.array > 0 { stride } else { 0 };
            let matrix = ty.is_matrix() || ty.element().is_matrix();
            out.push(Member { name, ty, offset, array_stride, matrix_stride: if matrix { 16 } else { 0 }, rows: rows && matrix });
            return Ok(());
        };
        let Some(s) = self.structs.get(usize::from(n)) else { return Ok(()) };
        let (places, _) = self.places(s, rows);
        for i in 0..ty.array.max(1) {
            let prefix = if ty.array > 0 { format!("{name}[{i}]") } else { name.clone() };
            for ((field, ty), (at, rows)) in s.fields.iter().zip(&places) {
                self.name_members(format!("{prefix}.{field}"), *ty, offset + i * stride + at, *rows, out)?;
            }
        }
        Ok(())
    }

    /// The rest of a block, from its name on.
    pub(super) fn block(&mut self, marks: Marks) -> Res<()> {
        let title = self.new_name()?;
        self.want("{")?;
        let outer = marks.rows.unwrap_or(self.rows);
        let (mut fields, mut rows) = (Vec::<(Arc<str>, Type)>::new(), Vec::new());
        while !self.take("}") {
            let mut own = Marks::default();
            while self.take_word("layout") {
                self.layout(&mut own)?;
            }
            let base = self.read_type()?;
            loop {
                let field = self.new_name()?;
                let ty = self.read_array(base, false)?;
                if ty.base == Base::Void || ty.is_sampler() {
                    return self.fail(format!("'{field}' : a block cannot have {}", say(ty)));
                }
                if fields.iter().any(|f| f.0 == field) || fields.len() >= 256 {
                    return self.fail(format!("'{field}' : redefinition"));
                }
                fields.push((field, ty));
                rows.push(own.rows);
                if !self.take(",") {
                    break;
                }
            }
            self.want(";")?;
        }
        let instance = if matches!(self.peek(), Tok::Name(_)) { Some(self.new_name()?) } else { None };
        // Only its size matters.
        let mut ty = Type::one(Base::Float);
        if instance.is_some() {
            ty = self.read_array(ty, false)?;
        }
        self.want(";")?;
        let count = ty.array.max(1);
        let first = self.out.blocks.len() as u32;
        if fields.is_empty() || self.structs.len() >= 1024 || first + count > LIMITS.blocks {
            return self.fail(format!("'{title}' : the block is empty, or there are too many"));
        }
        let taken = |b: &Block| b.name.split('[').next() == Some(&*title);
        if self.out.blocks.iter().any(taken) {
            return self.fail(format!("'{title}' : redefinition"));
        }
        // A block is a structure, except that no value has its type.
        let n = self.structs.len() as u16;
        let mut code = String::new();
        for (i, (_, ty)) in fields.iter().enumerate() {
            let _ = writeln!(code, "  {} m{i};", name_of(*ty));
        }
        let _ = write!(self.out.structs, "struct T{n} {{\n{code}}};\n");
        let bytes = fields.iter().fold(0u64, |all, f| all.saturating_add(self.bytes(f.1)));
        let of = Struct { fields: fields.clone(), rows, registers: 0, depth: 4, bytes };
        let (places, size) = self.places(&of, outer);
        self.structs.push(of);
        if size > LIMITS.block_size {
            return self.fail(format!("'{title}' : the block is too large"));
        }
        let mut members = Vec::new();
        for ((field, ty), (at, rows)) in fields.iter().zip(&places) {
            let name = if instance.is_some() { format!("{title}.{field}") } else { field.to_string() };
            self.name_members(name, *ty, *at, *rows, &mut members)?;
        }
        for i in 0..count {
            let name = if ty.array > 0 { format!("{title}[{i}]") } else { title.to_string() };
            let _ = writeln!(self.out.members, "  constant float4* b{};", first + i);
            self.out.blocks.push(Block { name, size, members: members.clone() });
        }
        let regs = |at: u32, rows: bool| Regs { side: at % 16 / 4, base: format!("b{first}"), std: true, rows, ..Regs::plain(at / 16) };
        let var = |ty: Type, regs: Regs| {
            Sym::Var(Var { ty, code: String::new(), regs: Some(regs), place: Place::Fixed, known: None, link: Link::None })
        };
        if let Some(instance) = instance {
            let all = Regs { first: (ty.array > 0).then_some(first), ..regs(0, outer) };
            return self.declare(instance, var(Type { array: ty.array, ..Type::one(Base::Struct(n)) }, all));
        }
        for ((field, ty), (at, rows)) in fields.into_iter().zip(places) {
            self.declare(field, var(ty, regs(at, rows)))?;
        }
        Ok(())
    }
}

/// The buffer of Metal that has the block `n` of a shader. 0 has the other uniforms, and in a vertex shader 8 to 23
/// have the vertices.
pub fn block_slot(stage: Stage, n: u32) -> u32 {
    if stage == Stage::Vertex && n >= 7 { 24 + n - 7 } else { 1 + n }
}
