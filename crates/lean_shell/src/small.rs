//! The pictures of a film for the small window that the browser shows it in: not larger than
//! needed there, and one at a time.

use lean_dom::NodeId;
use lean_ipc::stage::{Film, MAX_HEIGHT, MAX_WIDTH};

/// The film that is shown there.
pub(crate) struct Small {
    pub film: NodeId,
    /// The next picture, until it is on its way.
    pub next: Option<Film>,
    /// The browser has shown the last one.
    pub free: bool,
}

/// A picture of opaque RGBA, made smaller by a whole number, so that it fits.
pub(crate) fn shrink(width: u32, height: u32, pixels: &[u8]) -> Option<Film> {
    let by = width.div_ceil(MAX_WIDTH).max(height.div_ceil(MAX_HEIGHT)) as usize;
    let (from, rows) = (width as usize, height as usize);
    if by == 0 || pixels.len() != from.checked_mul(rows)?.checked_mul(4)? {
        return None;
    }
    // What is left over at the edges goes, if there is more.
    let (wide, high) = ((from / by).max(1), (rows / by).max(1));
    let mut out = Vec::new();
    out.try_reserve_exact(wide * high * 4).ok()?;
    if by == 1 {
        out.extend_from_slice(pixels);
    } else {
        for y in 0..high {
            for x in 0..wide {
                // Four points of each square are enough at this size.
                let mut sum = [0u32; 4];
                for (dx, dy) in [(0, 0), (by / 2, 0), (0, by / 2), (by / 2, by / 2)] {
                    let at = ((y * by + dy).min(rows - 1) * from + (x * by + dx).min(from - 1)) * 4;
                    for (sum, byte) in sum.iter_mut().zip(pixels.get(at..at + 4)?) {
                        *sum += u32::from(*byte);
                    }
                }
                out.extend(sum.map(|s| (s / 4) as u8));
            }
        }
    }
    Some(Film { width: wide as u32, height: high as u32, pixels: out }).filter(Film::is_sound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_fits_and_keeps_its_colours() {
        for (width, height, wide, high) in [(64, 32, 64, 32), (640, 400, 640, 400), (1920, 1080, 640, 360), (1280, 720, 640, 360), (3840, 2160, 640, 360), (100, 3000, 12, 375), (5000, 1, 625, 1)] {
            let pixels = [10, 20, 30, 255].repeat((width * height) as usize);
            let film = shrink(width, height, &pixels).unwrap();
            assert_eq!((film.width, film.height), (wide, high));
            assert!(film.pixels.chunks(4).all(|p| p == [10, 20, 30, 255]));
        }
        assert!(shrink(2, 2, &[0; 15]).is_none() && shrink(0, 0, &[]).is_none());
    }
}
