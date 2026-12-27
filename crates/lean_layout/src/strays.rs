//! Text in other fonts than the first one of its style.
//!
//! With `line-height: normal` a line has room for every font that is used on
//! it. Which ones stand in for the first is known when a word is shaped for the
//! first time, and kept beside its widths. A page that only uses the first fonts
//! keeps nothing here.

use std::collections::HashMap;

use lean_paint::{FontContext, FontId, ShapedRun};

/// Text that needs its own room above and below the baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stray {
    pub from: u32,
    pub to: u32,
    pub above: f32,
    pub below: f32,
}

/// The first font of each style, and the room that others need.
#[derive(Clone, Default)]
pub struct Faces {
    /// By font info; `None` if the height of its lines is fixed.
    first: Vec<Option<FontId>>,
    /// By font and the bits of the size.
    room: HashMap<(FontId, u32), (f32, f32)>,
}

/// Room of a line in one font with `line-height: normal`, above and below the
/// baseline.
fn room(font: FontId, size: f32, fonts: &FontContext) -> (f32, f32) {
    let (ascent, descent) = fonts.line_extent(font, size);
    let gap = fonts.metrics(font, size).line_gap.round();
    let above = ascent + (gap / 2.0).floor();
    let line = (ascent + descent + gap).clamp(0.0, 1e6);
    match above.is_finite() && line.is_finite() {
        true => (above, line - above),
        false => (0.0, 0.0),
    }
}

impl Faces {
    /// Adds the next font info.
    pub fn push(&mut self, first: Option<FontId>) {
        self.first.push(first);
    }

    /// Finds the strays in shaped text that starts at `at`.
    pub fn note(
        &mut self,
        info: u32,
        runs: &[ShapedRun],
        at: usize,
        out: &mut Vec<Stray>,
        fonts: &FontContext,
    ) {
        let Some(Some(first)) = self.first.get(info as usize).copied() else {
            return;
        };
        // Runs are in logical order, also from right to left.
        for r in runs.iter().filter(|r| r.font_id != first) {
            let (font, size) = (r.font_id, r.css_size);
            let known = self.room.entry((font, size.to_bits()));
            let (above, below) = *known.or_insert_with(|| room(font, size, fonts));
            let stray = Stray {
                from: (at + r.text_range.start) as u32,
                to: (at + r.text_range.end) as u32,
                above,
                below,
            };
            add(out, stray, 0);
        }
    }

    pub fn memory(&self) -> usize {
        self.first.capacity() * size_of::<Option<FontId>>()
            + self.room.capacity() * size_of::<((FontId, u32), (f32, f32))>()
    }
}

/// Appends one that is behind all others. If at most `gap` bytes are between it
/// and one of the same size, they become one.
fn add(out: &mut Vec<Stray>, s: Stray, gap: u32) {
    if let Some(l) = out.last_mut() {
        if (l.above, l.below) == (s.above, s.below) && l.to <= s.from && s.from - l.to <= gap {
            l.to = s.to;
            return;
        }
    }
    out.push(s);
}

/// The part of a list that touches `from..to`.
pub fn within(all: &[Stray], from: u32, to: u32) -> &[Stray] {
    let i = all.partition_point(|s| s.to <= from);
    let rest = &all[i..];
    &rest[..rest.partition_point(|s| s.from < to)]
}

/// Copies what touches `from..to` of a list of words to where the word is in
/// the text.
#[inline(never)]
pub fn copy(all: &[Stray], (from, to): (usize, usize), at: usize, out: &mut Vec<Stray>) {
    let (from, to, at) = (from as u32, to as u32, at as u32);
    for s in within(all, from, to) {
        // One may go on in the next word of the table.
        let moved = Stray {
            from: at + (s.from.max(from) - from),
            to: at + (s.to.min(to) - from),
            ..*s
        };
        // Words of the same script only have a space between them.
        add(out, moved, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stray(from: u32, to: u32, above: f32) -> Stray {
        Stray {
            from,
            to,
            above,
            below: 3.0,
        }
    }

    #[test]
    fn neighbours_become_one() {
        let mut all = Vec::new();
        for (s, gap) in [
            (stray(2, 5, 9.0), 0),
            (stray(5, 8, 9.0), 0),
            (stray(9, 12, 9.0), 0),
            (stray(13, 14, 9.0), 1),
            (stray(14, 16, 7.0), 1),
        ] {
            add(&mut all, s, gap);
        }
        assert_eq!(all, [stray(2, 8, 9.0), stray(9, 14, 9.0), stray(14, 16, 7.0)]);
        assert!(within(&all, 0, 2).is_empty());
        assert_eq!(within(&all, 7, 9), &all[..1]);
        assert_eq!(within(&all, 8, 15), &all[1..]);
        assert!(within(&all, 16, 99).is_empty());
        let mut out = Vec::new();
        copy(&all, (10, 15), 100, &mut out);
        assert_eq!(out, [stray(100, 104, 9.0), stray(104, 105, 7.0)]);
    }
}
