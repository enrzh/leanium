//! AVIF pictures.

use std::time::{Duration, Instant};

use lean_ipc::media::{Order, MAX_PICTURE};
use lean_sys::{Decodes, PageVec};

use crate::client::{keep, spare, Live};

/// Time for one picture.
const PATIENCE: Duration = Duration::from_secs(20);
/// Time to wait for a process of another picture to end. Short, as pictures of
/// all kinds and pages wait for the thread.
const CROWDED: Duration = Duration::from_secs(2);
/// Most pixels that are drawn, whatever the caller wants.
const MAX_AREA: u64 = 1 << 28;

/// The first picture of an AVIF file, turned and cut as the file says, drawn at
/// `width` by `height`: premultiplied RGBA in sRGB, row by row from the top.
/// `None` for files of other types, pictures of more than `most` pixels, if it
/// crashes the decoder or takes too long, and on systems other than macOS.
/// Damaged picture data may come out clear.
///
/// `site` names whose picture it is, and on whose page. Only pictures with the same
/// one are decoded in the same process; one without gets a process of its own.
pub fn decode_avif(data: &[u8], width: u32, height: u32, most: u64, site: Option<&str>) -> Option<PageVec<u8>> {
    let area = u64::from(width).checked_mul(u64::from(height))?;
    if area == 0 || area > most.min(MAX_AREA) || data.is_empty() || data.len() > MAX_PICTURE {
        return None;
    }
    let bytes = usize::try_from(area).ok()?.checked_mul(4)?;
    let mut out = PageVec::<u8>::zeroed(bytes);
    // One that fails is killed when `try_in` returns.
    let mut try_in = |mut live: Live| {
        let drawn = draw(&mut live, data, (width, height), most, &mut out)?;
        keep(live);
        Some(drawn)
    };
    // What an earlier picture has left behind must not cost this one.
    let drawn = match site.and_then(spare).and_then(&mut try_in) {
        Some(drawn) => drawn,
        None => try_in(Live::start(Decodes::Pictures, CROWDED).ok()?.of_site(site))?,
    };
    drawn.then_some(out)
}

fn draw(live: &mut Live, data: &[u8], (width, height): (u32, u32), most: u64, out: &mut [u8]) -> Option<bool> {
    let end = Instant::now() + PATIENCE;
    live.ask();
    live.send(end, Order::Picture { width, height, most, length: u32::try_from(data.len()).ok()? })?;
    live.data(end, data)?;
    live.pieces(end, out)
}
