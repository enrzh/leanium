//! In the process of a page: sheets of paper with holes for the frames that other processes
//! show, a strip at a time, see `lean_ipc::paper`.

use lean_ipc::far_frame::{Word, MAX_CHUNK};
use lean_ipc::paper;
use lean_paint::{Color, DeviceRect, DisplayList, RasterAssets, Rasterizer};
use lean_shell::session::Sheets;

use crate::far_page::cover;

/// What the browser is told of the sheets.
pub fn told(sheets: &Sheets) -> paper::Sheets {
    let all = sheets.all.iter().map(|s| (s.top, s.size.0, s.size.1)).collect();
    paper::Sheets { name: sheets.name.clone(), scale: sheets.scale, all, places: sheets.places.clone() }
}

/// Paints a strip, and says all of it. `None` if there is no such strip, or no room for it.
pub fn strip(rasterizer: &Rasterizer, sheets: &Sheets, (sheet, strip): (u32, u32)) -> Option<Vec<Word>> {
    let (width, height) = told(sheets).strip(sheet, strip)?;
    let of = sheets.all.get(sheet as usize)?;
    let region = DeviceRect { x: 0, y: i32::try_from(strip.checked_mul(paper::STRIP)?).ok()?, width, height };
    let render = |(list, assets): &(DisplayList, RasterAssets)| {
        let pixmap = rasterizer.render_region(list, assets, sheets.scale, Color::WHITE, region).ok()?;
        Some(pixmap.data().to_vec())
    };
    let mut pixels = render(&of.black)?;
    cover(&mut pixels, &render(&of.white)?);
    let head = std::iter::once(Word::Picture(width, height));
    Some(head.chain(pixels.chunks(MAX_CHUNK).map(|piece| Word::Pixels(piece.to_vec()))).collect())
}
