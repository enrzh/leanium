//! Pages of PDF files as images. They are drawn like SVG documents, in the size
//! they are painted at and in pieces, but by a process of their own
//! ([`lean_decode::papers`]), so nothing here looks into the file.

use crate::images::{Entry, ImageError, ImageId, ImageStore, Pixels, Source};
use crate::svg::{IntrinsicSize, Request};
use lean_decode::papers::Paper;
use lean_sys::papers::Cut;
use lean_sys::PageVec;
use std::sync::Arc;

/// What is there instead of a page that cannot be drawn.
const GREY: [u8; 4] = [0xc8, 0xc8, 0xc8, 0xff];

impl ImageStore {
    /// Adds a page of a PDF file, counted from 0, as an image with this natural
    /// size. Its pixels are made when it is painted, as with an SVG document. A page
    /// that cannot be drawn is grey.
    pub fn add_sheet(&self, paper: &Arc<Paper>, page: u32, width: u32, height: u32) -> Result<ImageId, ImageError> {
        crate::images::check_size(width, height)?;
        let (w, h) = (width as f32, height as f32);
        let shape = IntrinsicSize { width: Some(w), height: Some(h), ratio: Some(w / h) };
        let mut entry = Entry::new(Source::Sheet(paper.clone(), page), width, height);
        entry.vector = Some(shape);
        Ok(self.insert(entry))
    }
}

/// Draws one piece of a page. There is always something: a page that cannot be
/// drawn now may be there the next time.
pub(crate) fn draw(paper: &Paper, page: u32, request: &Request) -> Option<Pixels> {
    let area = request.area()?;
    let cut = Cut {
        page: area.size,
        corner: (area.shift.0 - area.x as f32, area.shift.1 - area.y as f32),
        size: (area.width, area.height),
    };
    let data = paper.draw(page, &cut).or_else(|| grey(area.width, area.height))?;
    Some(Pixels { cut: None, width: area.width, height: area.height, data })
}

fn grey(width: u32, height: u32) -> Option<PageVec<u8>> {
    let bytes = u64::from(width).checked_mul(u64::from(height))?.checked_mul(4)?;
    let mut out = PageVec::<u8>::zeroed(usize::try_from(bytes).ok()?);
    out.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| *pixel = GREY);
    Some(out)
}
