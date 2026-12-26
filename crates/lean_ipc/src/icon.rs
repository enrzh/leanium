//! The picture for the tab of a page. The page process has decoded it and made it small;
//! here are only pixels, so the browser does not read a file that a stranger has made.

use crate::wire::{Fault, Reader, Writer};

/// Pixels per side: it is drawn 16 CSS px large, on displays with up to two pixels for
/// each.
pub const SIDE: u32 = 32;
/// Bytes of one.
pub const BYTES: usize = (SIDE * SIDE * 4) as usize;

/// Premultiplied RGBA, row by row: [`BYTES`] of them. They can be any, also some that are
/// brighter than their alpha allows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Icon(Vec<u8>);

impl Icon {
    /// `None` if these are too many or too few.
    pub fn new(pixels: Vec<u8>) -> Option<Icon> {
        (pixels.len() == BYTES).then_some(Icon(pixels))
    }

    /// Its pixels.
    pub fn into_pixels(self) -> Vec<u8> {
        self.0
    }

    pub(crate) fn write(&self, to: &mut Writer) {
        to.bytes(&self.0);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Icon, Fault> {
        Icon::new(from.bytes(BYTES, "icon")?.to_vec()).ok_or(Fault::Value("size of an icon"))
    }
}
