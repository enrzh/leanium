//! Where a long page is cut into sheets, so that no line of text and no picture
//! is cut in two.

use crate::boxes::{Kind, INLINE_KIDS, NONE};
use crate::LayoutResult;

/// Lines and pictures that are looked at.
const MOST: usize = 200_000;

impl LayoutResult {
    /// Top and height of up to `most` sheets that are `tall` at most. What is
    /// taller than half a sheet, or written from top to bottom, may be cut.
    pub fn sheets(&self, tall: f32, most: usize) -> Vec<(f32, f32)> {
        let long = self.content_size().height.max(1.0);
        let tall = tall.max(1.0);
        // From where to where nothing may be cut, by where it begins.
        let mut whole: Vec<(f32, f32)> = Vec::new();
        let mut open = vec![self.root.0];
        let t = &self.tree;
        while let Some(id) = open.pop() {
            if id == NONE || whole.len() >= MOST {
                continue;
            }
            let b = t.b(id);
            // `first` of a text is not a box.
            if matches!(b.kind, Kind::Text | Kind::Break) {
                continue;
            }
            open.extend(t.children(id));
            if t.turns {
                continue;
            }
            if matches!(b.kind, Kind::Replaced | Kind::Control) {
                let r = self.page_rect(id);
                whole.push((r.y, r.y + r.height));
            } else if b.has(INLINE_KIDS) {
                let y = self.page_rect(id).y;
                whole.extend(t.lines_of(id).iter().map(|l| (y + l.y, y + l.y + l.h)));
            }
        }
        whole.retain(|(from, to)| to - from <= tall / 2.0);
        whole.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out = Vec::new();
        let mut top = 0.0;
        while top < long && out.len() < most {
            let mut end = top + tall;
            if end < long {
                for &(from, to) in whole.iter().rev() {
                    if from > top + 0.5 && from < end - 0.5 && to > end + 0.5 {
                        end = from;
                    }
                }
                // Columns that are out of step would leave the sheet empty.
                if end < top + tall / 2.0 {
                    end = top + tall;
                }
            }
            let end = end.min(long);
            out.push((top, end - top));
            top = end;
        }
        out
    }
}
