//! A page with far frames that is printed. Its process must not have their pixels, so the
//! browser puts the sheets together:
//!
//! ```text
//! page:     Sheets               first sheet, paper geometry and frame placements
//! browser:  Paper  -> frame      a picture for that
//! frame:    Printed, Pixels ... with the number of the job, as one that is late may answer an older one
//! browser:  Sheet(0, 0) -> page  a strip at a time, as sheets are large
//! page:     [Sheets,] Picture, Pixels ...  with holes for the frames, about no frame
//! ```

use crate::far_frame::{read_places, write_places, Place, MAX_PIXELS};
use crate::favor::MAX_NAME;
use crate::wire::{Fault, Reader, Writer};

/// Rows of pixels in a strip of a sheet. The browser may wait for something else of the page
/// meanwhile, and what comes then has to fit into what it keeps.
pub const STRIP: u32 = 1024;

/// What a page has laid out for paper.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheets {
    /// Request number, zero for script printing.
    pub job: u64,
    /// The name for the file.
    pub name: String,
    /// Pixels for a CSS pixel.
    pub scale: f32,
    /// Paper width, height, left, top and printable width in points.
    pub geometry: [f32; 5],
    /// Sequential, starting at zero.
    pub number: u32,
    /// Top in CSS pixels and raster dimensions of this sheet.
    pub slice: (f32, u32, u32),
    /// No more sheets after this one.
    pub last: bool,
    /// Where the far frames are on the page as it is laid out for paper.
    pub places: Vec<Place>,
}

impl Sheets {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.u64(self.job);
        to.text(&self.name[..self.name.floor_char_boundary(MAX_NAME)]);
        to.f32(self.scale);
        for value in self.geometry {
            to.f32(value);
        }
        to.u32(self.number);
        to.bool(self.last);
        to.f32(self.slice.0);
        to.u32(self.slice.1);
        to.u32(self.slice.2);
        write_places(to, &self.places);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Sheets, Fault> {
        let job = from.u64()?;
        let (name, scale) = (from.text(MAX_NAME, "name")?.to_owned(), from.f32()?);
        if !(0.01..=8.0).contains(&scale) {
            return Err(Fault::Value("scale of a sheet"));
        }
        let mut geometry = [0.; 5];
        for value in &mut geometry {
            *value = from.f32()?;
            if !(0.0..=4096.0).contains(value) {
                return Err(Fault::Value("paper geometry"));
            }
        }
        let [w, h, x, y, across] = geometry;
        if across < 1. || x + across > w + 0.01 || y >= h {
            return Err(Fault::Value("paper margins"));
        }
        let (number, last) = (from.u32()?, from.bool()?);
        let (top, width, height) = (from.f32()?, from.u32()?, from.u32()?);
        if !(1..=u64::from(MAX_PIXELS)).contains(&(u64::from(width) * u64::from(height)))
            || width.max(height) > 8192
        {
            return Err(Fault::Value("size of a sheet"));
        }
        Ok(Sheets {
            job,
            name,
            scale,
            geometry,
            number,
            last,
            slice: (top, width, height),
            places: read_places(from)?,
        })
    }

    /// The size of a strip of a sheet, if there is one.
    pub fn strip(&self, sheet: u32, strip: u32) -> Option<(u32, u32)> {
        if sheet != self.number {
            return None;
        }
        let (_, width, height) = self.slice;
        let left = height
            .checked_sub(strip.checked_mul(STRIP)?)
            .filter(|left| *left > 0)?;
        Some((width, left.min(STRIP)))
    }
}
