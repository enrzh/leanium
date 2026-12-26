//! Parts of a page that do not scroll with it: `position: fixed` boxes, which stay where
//! they are in the window, and `position: sticky` ones, which the window moves by itself
//! when it scrolls. They come with [`Laid`](crate::still::Laid), each as a picture that
//! the browser asks for with [`Down::Pad`](crate::still::Down::Pad), if it does not have
//! that one already. The rows of the page are without them.
//!
//! So are elements of which only `transform` and `opacity` are animated: with each step the
//! page says where they are ([`Shift`]), and nothing is painted.

use crate::favor::{area_in, area_out, Area};
use crate::still::Window;
use crate::wire::{Fault, Reader, Writer};

/// Most of a page.
pub const MAX_PADS: usize = 64;
/// Most bytes of the pictures of all of them: more than a window on a large display.
pub const MAX_BYTES: usize = 96 << 20;
/// Longest side of one, in device pixels.
pub const MAX_SIDE: u32 = 32_768;
/// Longest list of them.
pub(crate) const MAX: usize = 4 + MAX_PADS * 140;
/// Longest list of those that have moved.
pub(crate) const MAX_SHIFTS: usize = 4 + MAX_PADS * 40;
/// Largest number in a matrix or a place.
const FAR: f32 = 1e8;

/// A part of a page with a picture of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct Pad {
    /// Those with the same number look the same.
    pub look: u32,
    /// Far frames are seen through it.
    pub holes: bool,
    /// Its corner in device pixels: in the window, or on the page if it moves.
    pub at: (i32, i32),
    /// Its size in device pixels.
    pub size: (u32, u32),
    /// `None` if it stays where it is in the window.
    pub moves: Option<Moves>,
}

/// How the window moves it.
#[derive(Clone, Debug, PartialEq)]
pub struct Moves {
    /// The same for the same element in the next layout.
    pub id: u64,
    /// `a b c d e f`, about the origin of the page.
    pub matrix: [f32; 6],
    /// How it sticks, across and down. `None` for one that the page moves, with [`Shift`].
    pub stick: Option<[Axis; 2]>,
    /// How much of it is seen, up to 1.
    pub opacity: f32,
    /// The part of the page that it is seen in.
    pub clip: Option<Area>,
}

/// One axis, as `lean_layout::StickAxis`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Axis {
    /// Where it begins without sticking.
    pub at: f32,
    /// Its size.
    pub size: f32,
    /// The distance it keeps from the start of the window.
    pub start: Option<f32>,
    /// The same for the end.
    pub end: Option<f32>,
    /// What it does not leave.
    pub hold: (f32, f32),
}

/// A number that can be added up and scaled.
fn number(from: &mut Reader<'_>) -> Result<f32, Fault> {
    from.f32().map(|v| v.clamp(-FAR, FAR))
}

fn matrix(from: &mut Reader<'_>) -> Result<[f32; 6], Fault> {
    let mut matrix = [0.0; 6];
    for v in &mut matrix {
        *v = number(from)?;
    }
    Ok(matrix)
}

/// Where one that the page moves is now, see [`Moves`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shift {
    /// Its [`Moves::id`].
    pub id: u64,
    /// As [`Moves::matrix`].
    pub matrix: [f32; 6],
    /// How much of it is seen, up to 1.
    pub opacity: f32,
}

pub(crate) fn write_shifts(all: &[Shift], to: &mut Writer) {
    to.list(&all[..all.len().min(MAX_PADS)], |to, s| {
        to.u64(s.id);
        s.matrix.iter().for_each(|v| to.f32(*v));
        to.f32(s.opacity);
    });
}

pub(crate) fn read_shifts(from: &mut Reader<'_>) -> Result<Vec<Shift>, Fault> {
    from.list(MAX_PADS, "parts that move", |from| Ok(Shift { id: from.u64()?, matrix: matrix(from)?, opacity: from.f32()?.clamp(0.0, 1.0) }))
}

impl Axis {
    fn write(&self, to: &mut Writer) {
        to.f32(self.at);
        to.f32(self.size);
        to.option(self.start, Writer::f32);
        to.option(self.end, Writer::f32);
        to.f32(self.hold.0);
        to.f32(self.hold.1);
    }

    fn read(from: &mut Reader<'_>) -> Result<Axis, Fault> {
        Ok(Axis {
            at: number(from)?,
            size: number(from)?.max(0.0),
            start: from.option(number)?,
            end: from.option(number)?,
            hold: (number(from)?, number(from)?),
        })
    }
}

impl Pad {
    /// Bytes of its picture.
    pub fn bytes(&self) -> usize {
        (self.size.0 as usize).saturating_mul(self.size.1 as usize).saturating_mul(4)
    }

    fn write(&self, to: &mut Writer) {
        to.u32(self.look);
        to.bool(self.holes);
        to.i32(self.at.0);
        to.i32(self.at.1);
        to.u32(self.size.0);
        to.u32(self.size.1);
        to.option(self.moves.as_ref(), |to, m| {
            to.u64(m.id);
            m.matrix.iter().for_each(|v| to.f32(*v));
            to.option(m.stick.as_ref(), |to, stick| stick.iter().for_each(|axis| axis.write(to)));
            to.f32(m.opacity);
            to.option(m.clip.as_ref(), area_out);
        });
    }

    fn read(from: &mut Reader<'_>) -> Result<Pad, Fault> {
        Ok(Pad {
            look: from.u32()?,
            holes: from.bool()?,
            at: (from.i32()?, from.i32()?),
            size: (from.u32()?, from.u32()?),
            moves: from.option(|from| {
                let (id, matrix) = (from.u64()?, matrix(from)?);
                Ok(Moves {
                    id,
                    matrix,
                    stick: from.option(|from| Ok([Axis::read(from)?, Axis::read(from)?]))?,
                    opacity: from.f32()?.clamp(0.0, 1.0),
                    clip: from.option(area_in)?,
                })
            })?,
        })
    }

    /// Whether it can be in this window: what is fixed lies in it as a whole.
    fn is_in(&self, window: Window) -> bool {
        let sides = 1..=MAX_SIDE;
        if !sides.contains(&self.size.0) || !sides.contains(&self.size.1) {
            return false;
        }
        let edge = |css: f32| (css * window.scale).round() as i64;
        let fits = |at: i32, size: u32, room: i64| at >= 0 && i64::from(at) + i64::from(size) <= room;
        self.moves.is_some() || fits(self.at.0, self.size.0, edge(window.width)) && fits(self.at.1, self.size.1, edge(window.height))
    }
}

pub(crate) fn write(all: &[Pad], to: &mut Writer) {
    to.list(&all[..all.len().min(MAX_PADS)], |to, pad| pad.write(to));
}

pub(crate) fn read(from: &mut Reader<'_>, window: Window) -> Result<Vec<Pad>, Fault> {
    let all = from.list(MAX_PADS, "parts of the page", Pad::read)?;
    let bytes = all.iter().fold(0usize, |sum, pad| sum.saturating_add(pad.bytes()));
    if bytes > MAX_BYTES || !all.iter().all(|pad| pad.is_in(window)) {
        return Err(Fault::Value("part of the page"));
    }
    Ok(all)
}
