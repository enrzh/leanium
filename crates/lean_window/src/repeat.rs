//! In the process of a page: rows that would be painted as they were. The browser is told
//! that they look the same; here it is known without painting them, from what is drawn in
//! them. Else a box that scrolls would have all rows in view painted at each step.

use std::collections::BTreeMap;

use lean_paint::{DisplayList, ImageId};

/// Rows that are kept, those next to the last one. A window has fewer.
const MOST: usize = 48;

/// What a row was painted from.
struct Row {
    list: DisplayList,
    /// Its size, the scale and the color behind it.
    base: Base,
    look: u64,
}

/// Width, height, scale and background.
pub type Base = (u32, u32, f32, u32);

/// The rows that were painted last.
#[derive(Default)]
pub struct Repeats(BTreeMap<u32, Row>);

impl Repeats {
    /// Whether `list` paints the picture with this look again.
    pub fn is_same(&self, row: u32, base: Base, list: &DisplayList, look: u64) -> bool {
        self.0.get(&row).is_some_and(|r| r.look == look && r.base == base && list.changed_area(&r.list).is_none())
    }

    /// The row was painted.
    pub fn put(&mut self, row: u32, base: Base, list: DisplayList, look: u64) {
        self.0.insert(row, Row { list, base, look });
        if self.0.len() > MOST {
            let farthest = self.0.keys().copied().max_by_key(|r| r.abs_diff(row));
            farthest.map(|r| self.0.remove(&r));
        }
    }

    /// These were drawn on, under the same number.
    pub fn outdate(&mut self, images: &[ImageId]) {
        self.0.retain(|_, r| r.list.tiled_images().is_empty() && !r.list.images().iter().any(|i| images.contains(&i.image)));
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use lean_paint::{Color, Rect};

    use super::*;

    const BASE: Base = (512, 256, 2.0, 0xff_ff_ff);

    fn list(x: f32) -> DisplayList {
        let mut list = DisplayList::new();
        list.fill_rect(Rect::new(x, 0.0, 10.0, 10.0), Color::BLACK);
        list
    }

    #[test]
    fn only_the_same_on_the_same_is_the_same() {
        let mut rows = Repeats::default();
        assert!(!rows.is_same(1, BASE, &list(0.0), 7));
        rows.put(1, BASE, list(0.0), 7);
        assert!(rows.is_same(1, BASE, &list(0.0), 7));
        assert!(!rows.is_same(1, BASE, &list(1.0), 7));
        assert!(!rows.is_same(2, BASE, &list(0.0), 7));
        // The browser has another picture, or the page another color.
        assert!(!rows.is_same(1, BASE, &list(0.0), 8));
        assert!(!rows.is_same(1, (512, 256, 2.0, 0), &list(0.0), 7));
        rows.clear();
        assert!(!rows.is_same(1, BASE, &list(0.0), 7));
    }

    #[test]
    fn what_was_drawn_on_is_painted_again() {
        let mut rows = Repeats::default();
        let images = lean_paint::ImageStore::new(0);
        let (one, other) = (images.add_premultiplied(1, 1, vec![0; 4]).unwrap(), images.add_premultiplied(1, 1, vec![0; 4]).unwrap());
        let mut with = list(0.0);
        with.image(one, Rect::new(0.0, 0.0, 9.0, 9.0), None, Default::default());
        rows.put(1, BASE, with.clone(), 7);
        rows.put(2, BASE, list(0.0), 7);
        rows.outdate(&[other]);
        assert!(rows.is_same(1, BASE, &with, 7));
        rows.outdate(&[one]);
        assert!(!rows.is_same(1, BASE, &with, 7) && rows.is_same(2, BASE, &list(0.0), 7));
    }

    #[test]
    fn there_are_never_many() {
        let mut rows = Repeats::default();
        (0..500).for_each(|row| rows.put(row, BASE, list(0.0), 7));
        assert!(rows.0.len() == MOST && rows.0.contains_key(&499) && !rows.0.contains_key(&0));
    }
}
