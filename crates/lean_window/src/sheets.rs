//! In the process of a page: sheets of paper with holes for the frames that other processes
//! show, a strip at a time, see `lean_ipc::paper`.

use lean_ipc::far_frame::{Word, MAX_CHUNK};
use lean_ipc::paper;
use lean_paint::{Color, DeviceRect, DisplayList, RasterAssets, Rasterizer};
use lean_shell::session::Sheets;

use crate::far_page::cover;

/// Paints a strip, and says all of it. `None` if there is no such strip, or no room for it.
pub fn strip(
    rasterizer: &Rasterizer,
    session: &lean_shell::session::PageSession<'_>,
    sheets: &mut Sheets,
    (sheet, strip): (u32, u32),
) -> Option<Vec<Word>> {
    let (current, of) = sheets.prepare(session, sheet)?;
    let (width, height) = current.strip(sheet, strip)?;
    let scale = current.scale;
    let more = (sheet > 0 && strip == 0).then(|| {
        Word::Sheets(Box::new(lean_ipc::paper::Sheets {
            places: Vec::new(),
            name: String::new(),
            ..current.clone()
        }))
    });
    let region = DeviceRect {
        x: 0,
        y: i32::try_from(strip.checked_mul(paper::STRIP)?).ok()?,
        width,
        height,
    };
    let render = |(list, assets): &(DisplayList, RasterAssets)| {
        let pixmap = rasterizer
            .render_region(list, assets, scale, Color::WHITE, region)
            .ok()?;
        Some(pixmap.data().to_vec())
    };
    let mut pixels = render(&of.black)?;
    cover(&mut pixels, &render(&of.white)?);
    let head = std::iter::once(Word::Picture(width, height));
    Some(
        more.into_iter()
            .chain(head)
            .chain(
                pixels
                    .chunks(MAX_CHUNK)
                    .map(|piece| Word::Pixels(piece.to_vec())),
            )
            .collect(),
    )
}
