//! The calls about textures.

use std::borrow::Cow;

use lean_sys::metal::{Spot, MAX_LAYERS, MAX_SIDE, MAX_SOLID};
use lean_sys::shader::Form;

use super::context::{check, refused, Args, Context, Outcome};
use super::formats::Format;
use super::names::*;
use super::objects::*;
use super::pixels;
use super::{Call, Data};

/// Pictures that wait for the rest of their texture go to the graphics processor above this.
const MANY_WAITING: usize = 32 << 20;

/// The place of a form among the textures of a unit.
pub fn place_of(form: Form) -> usize {
    match form {
        Form::Flat => 0,
        Form::Cube => 1,
        Form::Layers => 2,
        Form::Solid => 3,
    }
}

/// Where an image goes: the form of its texture, the face of a cube, the level.
#[derive(Clone, Copy)]
struct Goal {
    form: Form,
    face: usize,
    level: u32,
}

/// A part of an image: place, size.
type Part = ([u32; 3], [u32; 3]);

impl Context {
    pub(super) fn texture_form(&self, target: u32) -> Outcome<Form> {
        match target {
            TEXTURE_2D => Ok(Form::Flat),
            TEXTURE_CUBE_MAP => Ok(Form::Cube),
            TEXTURE_2D_ARRAY if self.has.is_two => Ok(Form::Layers),
            TEXTURE_3D if self.has.is_two => Ok(Form::Solid),
            _ => Err(INVALID_ENUM),
        }
    }

    /// The form and the face that a target for images means. Those with more than two sides are for `deep` ones only.
    pub(super) fn image_target(&self, target: u32, deep: bool) -> Outcome<(Form, usize)> {
        match target {
            TEXTURE_2D if !deep => Ok((Form::Flat, 0)),
            TEXTURE_CUBE_MAP_POSITIVE_X..=TEXTURE_CUBE_MAP_NEGATIVE_Z if !deep => Ok((Form::Cube, (target - TEXTURE_CUBE_MAP_POSITIVE_X) as usize)),
            TEXTURE_2D_ARRAY | TEXTURE_3D if deep => self.texture_form(target).map(|f| (f, 0)),
            _ => Err(INVALID_ENUM),
        }
    }

    fn goal(&self, target: u32, level: i32, deep: bool) -> Outcome<Goal> {
        let (form, face) = self.image_target(target, deep)?;
        check((0..=MAX_SIDE.ilog2() as i32).contains(&level), INVALID_VALUE)?;
        Ok(Goal { form, face, level: level as u32 })
    }

    /// The texture that is bound to the active unit.
    pub(super) fn texture(&mut self, form: Form) -> Outcome<&mut Tex> {
        let id = self.s.units[self.s.unit][place_of(form)];
        self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)
    }

    /// Checks the size of a new image.
    fn image_size(&self, goal: Goal, [w, h, d]: [i32; 3]) -> Outcome<[u32; 3]> {
        let side = if goal.form == Form::Solid { MAX_SOLID } else { MAX_SIDE };
        let most = side.checked_shr(goal.level).unwrap_or(0).max(1) as i32;
        let deep = match goal.form {
            Form::Layers => MAX_LAYERS as i32,
            Form::Solid => most,
            _ => 1,
        };
        check((0..=most).contains(&w) && (0..=most).contains(&h) && (0..=deep).contains(&d), INVALID_VALUE)?;
        check(goal.form != Form::Cube || w == h, INVALID_VALUE)?;
        let power = |v: &i32| *v == 0 || (*v as u32).is_power_of_two();
        check(self.has.is_two || goal.level == 0 || (power(&w) && power(&h)), INVALID_VALUE)?;
        Ok([w as u32, h as u32, d as u32])
    }

    fn memory(&self, pixels: Vec<u8>) -> Outcome<Place> {
        Waiting::new(pixels, &self.waiting).map(Place::Memory).ok_or(OUT_OF_MEMORY)
    }

    fn put_image(&mut self, goal: Goal, [w, h, deep]: [u32; 3], format: &'static Format, place: Place) -> Outcome<()> {
        let many = self.waiting.get() > MANY_WAITING;
        let id = self.s.units[self.s.unit][place_of(goal.form)];
        let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
        check(texture.fixed.is_none(), INVALID_OPERATION)?;
        texture.set_image(goal.face, goal.level, Image { size: (w, h), deep, format, place });
        if many {
            texture.settle(&mut self.gpu).map_err(refused)?;
        }
        Ok(())
    }

    /// The bytes that a call has: those of script, or a part of the buffer for pixels, from the byte at `offset` on.
    fn given(&mut self, data: Data, mode: u32, offset: f64) -> Outcome<Option<Cow<'_, [u8]>>> {
        if mode != 2 {
            check(self.s.buffers[UNPACK_PLACE] == 0 || matches!(data, Data::None), INVALID_OPERATION)?;
            return Ok(match data {
                Data::Bytes(bytes) => Some(Cow::Owned(bytes)),
                _ => None,
            });
        }
        let id = self.s.buffers[UNPACK_PLACE];
        let buffer = self.objects.buffers.get(&id).and_then(|b| b.data.as_ref()).ok_or(INVALID_OPERATION)?;
        self.gpu.settle(buffer).map_err(refused)?;
        check(offset >= 0.0, INVALID_VALUE)?;
        let rest = buffer.bytes().get(offset as usize..).ok_or(INVALID_OPERATION)?;
        Ok(Some(Cow::Borrowed(rest)))
    }

    fn packed_bytes(&mut self, data: Data, mode: u32, offset: f64, need: usize) -> Outcome<Vec<u8>> {
        check(need <= MOST_WAITING.saturating_sub(self.waiting.get()), OUT_OF_MEMORY)?;
        match self.given(data, mode, offset)?.ok_or(INVALID_VALUE)? {
            Cow::Owned(bytes) => {
                check(bytes.len() == need, INVALID_VALUE)?;
                Ok(bytes)
            }
            Cow::Borrowed(rest) => {
                let part = rest.get(..need).ok_or(INVALID_VALUE)?;
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(need).map_err(|_| OUT_OF_MEMORY)?;
                bytes.extend_from_slice(part);
                Ok(bytes)
            }
        }
    }

    /// `texImage2D`: target, level, internal format, width, height, border, format, type, mode, offset. Mode 1 is for whole
    /// pictures of the page and 2 for the buffer for pixels. `texImage3D` has the depth after the height.
    pub(super) fn tex_image(&mut self, a: &Args, data: Data, deep: bool) -> Outcome<()> {
        let n = usize::from(deep);
        let goal = self.goal(a.u(0), a.i(1), deep)?;
        let size = self.image_size(goal, [a.i(3), a.i(4), if deep { a.i(5) } else { 1 }])?;
        check(a.i(5 + n) == 0, INVALID_VALUE)?;
        let (format, kind, mode) = (a.u(6 + n), a.u(7 + n), a.u(8 + n));
        let to = self.rights().image(a.u(2), format, kind)?;
        self.texture(goal.form)?;
        check(goal.form != Form::Solid || !to.is_depth(), INVALID_OPERATION)?;
        let (unpack, budget) = (self.s.unpack, MOST_WAITING.saturating_sub(self.waiting.get()));
        let pixels = self.given(data, mode, a.f(9 + n))?
            .map(|bytes| pixels::unpack(to, format, kind, size, &bytes, &unpack, mode == 1, deep, budget))
            .transpose()?;
        let place = pixels.map(|bytes| self.memory(bytes)).transpose()?.unwrap_or(Place::Zero);
        self.put_image(goal, size, to, place)
    }

    /// The format of an image and the part of it that a call means.
    fn part(&mut self, goal: Goal, at: [i32; 3], size: [i32; 3]) -> Outcome<(&'static Format, Part)> {
        check(at.iter().chain(&size).all(|v| *v >= 0), INVALID_VALUE)?;
        let image = self.texture(goal.form)?.image(goal.face, goal.level).ok_or(INVALID_OPERATION)?;
        let sides = [image.size.0, image.size.1, image.deep];
        let fits = at.iter().zip(&size).zip(sides).all(|((at, len), side)| i64::from(*at) + i64::from(*len) <= i64::from(side));
        check(fits, INVALID_VALUE)?;
        Ok((image.format, (at.map(|v| v as u32), size.map(|v| v as u32))))
    }

    /// `texSubImage2D`: target, level, x, y, width, height, format, type, mode, offset; the other one has z and a depth.
    pub(super) fn tex_sub_image(&mut self, a: &Args, data: Data, deep: bool) -> Outcome<()> {
        let goal = self.goal(a.u(0), a.i(1), deep)?;
        let (at, size, n) = if deep { ([a.i(2), a.i(3), a.i(4)], [a.i(5), a.i(6), a.i(7)], 8) } else { ([a.i(2), a.i(3), 0], [a.i(4), a.i(5), 1], 6) };
        let (format, kind, mode) = (a.u(n), a.u(n + 1), a.u(n + 2));
        self.rights().takes(format, kind)?;
        let (own, part) = self.part(goal, at, size)?;
        check(own.takes.contains(&(format, kind)), INVALID_OPERATION)?;
        let (unpack, budget) = (self.s.unpack, MOST_WAITING.saturating_sub(self.waiting.get()));
        let bytes = self.given(data, mode, a.f(n + 3))?.ok_or(INVALID_VALUE)?;
        let pixels = pixels::unpack(own, format, kind, part.1, &bytes, &unpack, mode == 1, deep, budget)?;
        drop(bytes);
        self.patch(goal, part, own, &pixels)
    }

    /// Replaces a part of an image that is known to have it.
    fn patch(&mut self, goal: Goal, ([x, y, z], [w, h, d]): Part, format: &Format, pixels: &[u8]) -> Outcome<()> {
        if w == 0 || h == 0 || d == 0 {
            return Ok(());
        }
        let id = self.s.units[self.s.unit][place_of(goal.form)];
        let waiting = self.waiting.clone();
        let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
        texture.settle(&mut self.gpu).map_err(refused)?;
        let image = texture.image(goal.face, goal.level).ok_or(INVALID_OPERATION)?;
        if matches!(image.place, Place::Store) {
            let store = texture.store().ok_or(INVALID_OPERATION)?;
            let at = Spot { level: goal.level, face: goal.face as u32 + z };
            return self.gpu.upload(store, at, [x, y, w, h], d, pixels).map_err(refused);
        }
        // It does not fit the others yet.
        check(!format.pixels.is_packed(), INVALID_OPERATION)?;
        let image = texture.image_mut(goal.face, goal.level).ok_or(INVALID_OPERATION)?;
        let one = format.pixels.bytes() as usize;
        let (width, height) = (image.size.0 as usize, image.size.1 as usize);
        if matches!(image.place, Place::Zero) {
            let blank = image.format.blank().unwrap_or(vec![0; one]);
            let count = width.checked_mul(height).and_then(|n| n.checked_mul(image.deep as usize)).ok_or(OUT_OF_MEMORY)?;
            let need = count.checked_mul(one).ok_or(OUT_OF_MEMORY)?;
            check(need <= MOST_WAITING.saturating_sub(waiting.get()), OUT_OF_MEMORY)?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(need).map_err(|_| OUT_OF_MEMORY)?;
            bytes.resize(need, 0);
            if blank.iter().any(|b| *b != 0) {
                for pixel in bytes.chunks_exact_mut(blank.len()) { pixel.copy_from_slice(&blank); }
            }
            image.place = Place::Memory(Waiting::new(bytes, &waiting).ok_or(OUT_OF_MEMORY)?);
        }
        if let Place::Memory(memory) = &mut image.place {
            let lines = pixels.chunks_exact(w as usize * one).enumerate();
            for (i, from) in lines {
                let (line, slice) = (i % h as usize + y as usize, i / h as usize + z as usize);
                let start = ((slice * height + line) * width + x as usize) * one;
                if let Some(to) = memory.bytes.get_mut(start..start + from.len()) {
                    to.copy_from_slice(from);
                }
            }
        }
        Ok(())
    }

    /// `texStorage2D` and `texStorage3D`: target, levels, format, width, height, depth.
    pub(super) fn tex_storage(&mut self, a: &Args) -> Outcome<()> {
        let form = self.texture_form(a.u(0))?;
        let size = [a.i(3), a.i(4), a.i(5)];
        check(size.iter().all(|v| *v > 0) && a.i(1) > 0, INVALID_VALUE)?;
        let format = self.rights().sized(a.u(2)).ok_or(INVALID_ENUM)?;
        let [w, h, d] = self.image_size(Goal { form, face: 0, level: 0 }, size)?;
        let longest = w.max(h).max(if form == Form::Solid { d } else { 1 });
        let levels = a.u(1);
        check(levels <= levels_of(longest), INVALID_OPERATION)?;
        check(form != Form::Solid || !(format.is_depth() || format.pixels.is_packed()), INVALID_OPERATION)?;
        let id = self.s.units[self.s.unit][place_of(form)];
        let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
        check(texture.fixed.is_none(), INVALID_OPERATION)?;
        texture.forget();
        texture.fixed = Some(levels);
        for face in 0..if form == Form::Cube { 6 } else { 1 } {
            for level in 0..levels {
                let deep = if form == Form::Solid { (d >> level).max(1) } else { d };
                texture.set_image(face, level, Image { size: ((w >> level).max(1), (h >> level).max(1)), deep, format, place: Place::Zero });
            }
        }
        texture.settle(&mut self.gpu).map_err(|e| {
            // Without memory there is no texture at all.
            texture.forget();
            refused(e)
        })
    }

    /// target, level, format, width, height, depth, border, mode, offset, whether it has three sides
    pub(super) fn packed_image(&mut self, a: &Args, data: Data) -> Outcome<()> {
        let goal = self.goal(a.u(0), a.i(1), a.b(9))?;
        let format = self.rights().packed(a.u(2)).ok_or(INVALID_ENUM)?;
        let size = self.image_size(goal, [a.i(3), a.i(4), a.i(5)])?;
        check(a.i(6) == 0, INVALID_VALUE)?;
        check(goal.form != Form::Solid, INVALID_OPERATION)?;
        self.texture(goal.form)?;
        let need = format.pixels.size(size[0], size[1]).saturating_mul(size[2] as usize);
        let bytes = self.packed_bytes(data, a.u(7), a.f(8), need)?;
        let place = self.memory(bytes)?;
        self.put_image(goal, size, format, place)
    }

    /// target, level, x, y, z, width, height, depth, format, mode, offset, whether it has three sides
    pub(super) fn packed_sub_image(&mut self, a: &Args, data: Data) -> Outcome<()> {
        let goal = self.goal(a.u(0), a.i(1), a.b(11))?;
        let format = self.rights().packed(a.u(8)).ok_or(INVALID_ENUM)?;
        let (own, part) = self.part(goal, [a.i(2), a.i(3), a.i(4)], [a.i(5), a.i(6), a.i(7)])?;
        check(own == format, INVALID_OPERATION)?;
        let need = format.pixels.size(part.1[0], part.1[1]).saturating_mul(part.1[2] as usize);
        let bytes = self.packed_bytes(data, a.u(9), a.f(10), need)?;
        self.patch(goal, part, format, &bytes)
    }

    /// target, level, format, x, y, width, height, border
    pub(super) fn copy_image(&mut self, a: &Args) -> Outcome<()> {
        let goal = self.goal(a.u(0), a.i(1), false)?;
        let size = self.image_size(goal, [a.i(5), a.i(6), 1])?;
        check(a.i(7) == 0, INVALID_VALUE)?;
        let format = self.rights().copied(a.u(2)).ok_or(INVALID_ENUM)?;
        self.texture(goal.form)?;
        let from = self.read_format()?;
        // A name without a size takes that of what is copied.
        let is_plain = matches!(a.u(2), RGB | RGBA | ALPHA | LUMINANCE | LUMINANCE_ALPHA);
        check(!format.is_depth() && copies(from, format), INVALID_OPERATION)?;
        check(!is_plain || from.component() == UNSIGNED_NORMALIZED || !self.has.is_two, INVALID_OPERATION)?;
        self.put_image(goal, size, format, Place::Zero)?;
        self.copy_part(goal, ([0; 3], size), [a.i(3), a.i(4)], format)
    }

    /// target, level, x, y, z, x and y in the framebuffer, width, height; without z for flat ones
    pub(super) fn copy_sub_image(&mut self, a: &Args, deep: bool) -> Outcome<()> {
        let n = usize::from(deep);
        let goal = self.goal(a.u(0), a.i(1), deep)?;
        let z = if deep { a.i(4) } else { 0 };
        let (format, part) = self.part(goal, [a.i(2), a.i(3), z], [a.i(6 + n), a.i(7 + n), 1])?;
        let from = self.read_format()?;
        check(copies(from, format), INVALID_OPERATION)?;
        self.copy_part(goal, part, [a.i(4 + n), a.i(5 + n)], format)
    }

    /// Copies what is drawn into a part of an image. What lies outside is not touched.
    fn copy_part(&mut self, goal: Goal, (to, size): Part, at: [i32; 2], format: &'static Format) -> Outcome<()> {
        let id = self.s.units[self.s.unit][place_of(goal.form)];
        if size.contains(&0) {
            return Ok(());
        }
        let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
        texture.settle(&mut self.gpu).map_err(refused)?;
        let texture = self.objects.textures.get(&id).ok_or(INVALID_OPERATION)?;
        let is_settled = texture.image(goal.face, goal.level).is_some_and(|i| matches!(i.place, Place::Store));
        let there = Spot { level: goal.level, face: goal.face as u32 + to[2] };
        let surface = super::frames::reading(&self.objects, &self.screen, self.s.read_frame, self.rights())?;
        let (from, spot, own) = surface.read.ok_or(INVALID_OPERATION)?;
        let [x, y, w, h] = super::frames::within([at[0], at[1], size[0] as i32, size[1] as i32], surface.size);
        if w == 0 || h == 0 {
            return Ok(());
        }
        // Not negative, as the part begins within.
        let place = [to[0] + (i64::from(x) - i64::from(at[0])) as u32, to[1] + (i64::from(y) - i64::from(at[1])) as u32];
        let same = own.pixels == format.pixels && (own.base == format.base || format.base == RGBA && own.base == RGB);
        if same && is_settled {
            let store = texture.store().ok_or(INVALID_OPERATION)?;
            return self.gpu.copy(from, spot, [x, y, w, h], store, there, place).map_err(refused);
        }
        let bytes = self.gpu.read(from, spot, [x, y, w, h]).map_err(refused)?;
        let pixels = pixels::convert(own, format, &bytes).ok_or(INVALID_OPERATION)?;
        self.patch(goal, ([place[0], place[1], to[2]], [w, h, 1]), format, &pixels)
    }

    /// The format of what is read, which is made ready.
    fn read_format(&mut self) -> Outcome<&'static Format> {
        self.settle_read()?;
        let surface = self.read_surface()?;
        check(surface.samples == 1, INVALID_OPERATION)?;
        surface.read.map(|r| r.2).ok_or(INVALID_OPERATION)
    }

    pub(super) fn mipmaps(&mut self, target: u32) -> Outcome<()> {
        let form = self.texture_form(target)?;
        let rights = self.rights();
        let id = self.s.units[self.s.unit][place_of(form)];
        let texture = self.objects.textures.get_mut(&id).ok_or(INVALID_OPERATION)?;
        let first = texture.fixed.map_or(texture.ends[0], |n| texture.ends[0].min(n - 1));
        let base = texture.image(0, first).ok_or(INVALID_OPERATION)?;
        let (size, format) = (base.size, base.format);
        check(rights.is_two || size.0.is_power_of_two() && size.1.is_power_of_two(), INVALID_OPERATION)?;
        let same = |f| texture.image(f, first).is_some_and(|i| i.size == size && i.format == format);
        check(form != Form::Cube || (size.0 == size.1 && (0..6).all(same)), INVALID_OPERATION)?;
        check(!format.is_depth() && format.pixels.draws() && rights.smooths(format), INVALID_OPERATION)?;
        texture.shrink(&mut self.gpu).map_err(refused)
    }

    /// `texParameteri` and the like: target, name, value.
    pub(super) fn set_texture(&mut self, a: &Args) -> Outcome<()> {
        let rights = self.rights();
        let form = self.texture_form(a.u(0))?;
        let texture = self.texture(form)?;
        match a.u(1) {
            name @ (TEXTURE_BASE_LEVEL | TEXTURE_MAX_LEVEL) if rights.is_two => {
                check(a.f(2) >= 0.0, INVALID_VALUE)?;
                texture.ends[usize::from(name == TEXTURE_MAX_LEVEL)] = a.u(2);
                Ok(())
            }
            name => texture.look.set(name, a.f(2), rights).ok_or(INVALID_ENUM)?,
        }
    }

    pub(super) fn texture_value(&mut self, target: u32, name: u32) -> Outcome<super::Answer> {
        let rights = self.rights();
        let form = self.texture_form(target)?;
        let texture = self.texture(form)?;
        let two = rights.is_two;
        Ok(super::Answer::Number(match name {
            TEXTURE_BASE_LEVEL if two => texture.ends[0].into(),
            TEXTURE_MAX_LEVEL if two => texture.ends[1].into(),
            TEXTURE_IMMUTABLE_LEVELS if two => texture.fixed.unwrap_or(0).into(),
            TEXTURE_IMMUTABLE_FORMAT if two => return Ok(super::Answer::Bool(texture.fixed.is_some())),
            _ => texture.look.get(name, rights).ok_or(INVALID_ENUM)?,
        }))
    }

    /// The calls of this file.
    pub(super) fn run_texture(&mut self, call: Call, a: &Args, data: Data) -> Outcome<()> {
        match call {
            Call::texImage2D => self.tex_image(a, data, false),
            Call::texImage3D => self.tex_image(a, data, true),
            Call::texSubImage2D => self.tex_sub_image(a, data, false),
            Call::texSubImage3D => self.tex_sub_image(a, data, true),
            Call::texStorage => self.tex_storage(a),
            Call::compressedTexImage => self.packed_image(a, data),
            Call::compressedTexSubImage => self.packed_sub_image(a, data),
            Call::copyTexImage2D => self.copy_image(a),
            Call::copyTexSubImage2D => self.copy_sub_image(a, false),
            Call::copyTexSubImage3D => self.copy_sub_image(a, true),
            Call::generateMipmap => self.mipmaps(a.u(0)),
            _ => self.set_texture(a),
        }
    }
}

/// Whether what is drawn has all that a texture needs.
fn copies(from: &Format, to: &Format) -> bool {
    let has = match to.base {
        RGBA | ALPHA | LUMINANCE_ALPHA => from.base == RGBA,
        RGB => matches!(from.base, RGBA | RGB),
        RG => matches!(from.base, RGBA | RGB | RG),
        RED | LUMINANCE => !from.is_depth(),
        _ => false,
    };
    has && from.pixels.base() == to.pixels.base() && !to.pixels.is_packed()
}
