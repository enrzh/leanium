//! Pictures of far frames, and of boxes that they are seen through. They are needed when a
//! row is put together: while the user scrolls, or as long as a frame changes. After a
//! moment of rest they are [`Packed`], which takes some milliseconds for a million pixels,
//! and as much before the next row.

use std::cell::{Cell, OnceCell};
use std::time::{Duration, Instant};

use super::packed::Packed;

/// The moment of rest.
const CALM: Duration = Duration::from_secs(1);

pub(super) struct Picture {
    size: (u32, u32),
    /// One of the two is there, or both until it rests again.
    plain: OnceCell<Vec<u8>>,
    packed: Option<Packed>,
    /// There is hardly anything to win, as with a photo.
    is_dense: bool,
    /// When it was needed last, if it does not rest yet.
    used: Cell<Option<Instant>>,
}

impl Picture {
    /// `rgba` has four bytes for each pixel.
    pub fn new(size: (u32, u32), rgba: Vec<u8>) -> Picture {
        Picture { size, plain: OnceCell::from(rgba), packed: None, is_dense: false, used: Cell::new(Some(Instant::now())) }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Bytes of it when it is needed, which is what limits count.
    pub fn bytes(&self) -> usize {
        (self.size.0 as usize).saturating_mul(self.size.1 as usize).saturating_mul(4)
    }

    /// Its pixels, to be used now.
    pub fn pixels(&self) -> &[u8] {
        self.used.set(Some(Instant::now()));
        self.plain.get_or_init(|| self.packed.as_ref().map(Packed::open).unwrap_or_default())
    }

    /// Packs it if it has not been needed for a moment. Else returns when to look again.
    pub fn rest(&mut self, now: Instant) -> Option<Instant> {
        let due = self.used.get()? + CALM;
        if due > now {
            return Some(due);
        }
        self.used.set(None);
        if self.is_dense {
            return None;
        }
        if self.packed.is_none() {
            let packed = self.plain.get().map(|plain| Packed::new(plain));
            // Some room has to come of it.
            self.packed = packed.filter(|p| p.bytes() <= self.bytes() / 4 * 3);
            self.is_dense = self.packed.is_none();
        }
        if self.packed.is_some() {
            self.plain.take();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_at_rest_is_small_and_the_same() {
        let rgba = [[255u8, 255, 255, 255].repeat(9000), [1, 2, 3, 4].repeat(1000)].concat();
        let mut picture = Picture::new((100, 100), rgba.clone());
        let now = Instant::now();
        // It may be needed for the next row.
        let due = picture.rest(now).unwrap();
        assert!(due > now && picture.plain.get().is_some());
        for _ in 0..2 {
            assert_eq!(picture.rest(Instant::now() + CALM), None);
            assert!(picture.plain.get().is_none() && picture.packed.as_ref().is_some_and(|p| p.bytes() < 100));
            assert_eq!((picture.rest(now), picture.bytes()), (None, 40_000));
            assert!(picture.pixels() == rgba);
            assert!(picture.rest(now).is_some());
        }
    }

    #[test]
    fn a_photo_stays_as_it_is() {
        let rgba: Vec<u8> = (0..10_000u32).flat_map(u32::to_ne_bytes).collect();
        let mut picture = Picture::new((100, 100), rgba.clone());
        assert_eq!(picture.rest(Instant::now() + CALM), None);
        assert!(picture.packed.is_none() && picture.pixels() == rgba);
        assert_eq!(picture.rest(Instant::now() + CALM), None);
        assert!(picture.plain.get().is_some());
    }
}
