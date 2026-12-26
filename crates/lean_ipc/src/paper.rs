//! A page with far frames that is printed. Its process must not have their pixels, so the
//! browser puts the sheets together:
//!
//! ```text
//! page:     Sheets               how many there are, how large, and where frames are on them
//! browser:  Paper  -> frame      a picture for that
//! frame:    Printed, Pixels ... with the number of the job, as one that is late may answer an older one
//! browser:  Sheet(0, 0) -> page  a strip at a time, as sheets are large
//! page:     Picture, Pixels ...  with holes for the frames, about no frame
//! ```

use crate::far_frame::{read_places, write_places, Place, MAX_PIXELS};
use crate::favor::MAX_NAME;
use crate::wire::{Fault, Reader, Writer};

/// Most sheets.
pub const MAX_SHEETS: usize = 40;
/// Rows of pixels in a strip of a sheet. The browser may wait for something else of the page
/// meanwhile, and what comes then has to fit into what it keeps.
pub const STRIP: u32 = 1024;

/// What a page has laid out for paper.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheets {
    /// The name for the file.
    pub name: String,
    /// Pixels for a CSS pixel.
    pub scale: f32,
    /// Where each sheet begins on the page, and its width and height in pixels.
    pub all: Vec<(f32, u32, u32)>,
    /// Where the far frames are on the page as it is laid out for paper.
    pub places: Vec<Place>,
}

impl Sheets {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.text(&self.name[..self.name.floor_char_boundary(MAX_NAME)]);
        to.f32(self.scale);
        let all: Vec<_> = self.all.iter().take(MAX_SHEETS).collect();
        to.list(&all, |to, (top, width, height)| {
            to.f32(*top);
            to.u32(*width);
            to.u32(*height);
        });
        write_places(to, &self.places);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Sheets, Fault> {
        let (name, scale) = (from.text(MAX_NAME, "name")?.to_owned(), from.f32()?);
        if !(0.01..=8.0).contains(&scale) {
            return Err(Fault::Value("scale of a sheet"));
        }
        let all = from.list(MAX_SHEETS, "sheets", |from| {
            let (top, width, height) = (from.f32()?, from.u32()?, from.u32()?);
            if !(1..=u64::from(MAX_PIXELS)).contains(&(u64::from(width) * u64::from(height))) {
                return Err(Fault::Value("size of a sheet"));
            }
            Ok((top, width, height))
        })?;
        Ok(Sheets { name, scale, all, places: read_places(from)? })
    }

    /// The size of a strip of a sheet, if there is one.
    pub fn strip(&self, sheet: u32, strip: u32) -> Option<(u32, u32)> {
        let (_, width, height) = *self.all.get(sheet as usize)?;
        let left = height.checked_sub(strip.checked_mul(STRIP)?).filter(|left| *left > 0)?;
        Some((width, left.min(STRIP)))
    }
}
