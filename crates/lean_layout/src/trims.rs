//! `text-box-trim` (CSS Inline 3 section 5): blocks and inline boxes that end
//! at an edge of their letters, not at that of a line or of the font.
//!
//! What a block trims are its first and last line, which may be in a block
//! inside of it. They are found once, when the boxes are made.

use std::rc::Rc;

use lean_style::{ComputedStyle, LengthPercentage, TextBoxEdge, TextBoxTrim, TextEdge};

use crate::boxes::*;
use crate::engine::Engine;

/// What is cut off at the lines of a block.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Trim {
    /// Something around it trims its first line.
    pub start: bool,
    pub end: bool,
}

/// Whether there is anything to trim with these styles.
pub fn any(styles: &[Rc<ComputedStyle>]) -> bool {
    styles
        .iter()
        .any(|s| s.extra().text_box_trim != TextBoxTrim::None)
}

/// The block with the first or last line of `id`: only the first or last block
/// inside counts, whether it has lines or not, and none with a border or a
/// padding between them.
fn line_at(t: &Tree, styles: &[Rc<ComputedStyle>], id: u32, end: bool) -> Option<u32> {
    let mut at = id;
    loop {
        let b = t.b(at);
        let st = &styles[b.style as usize];
        let (padding, border) = match end {
            false => (&st.layout.padding_top, st.visual.border_top_width),
            true => (&st.layout.padding_bottom, st.visual.border_bottom_width),
        };
        if at != id && b.node != 0 && (*padding != LengthPercentage::ZERO || border > 0.0) {
            return None;
        }
        if b.has(INLINE_KIDS) {
            return Some(at);
        }
        if !matches!(b.kind, Kind::Block | Kind::Cell) {
            return None;
        }
        let mut kids = t.children(at).filter(|c| t.b(*c).in_flow());
        at = match end {
            false => kids.next()?,
            true => kids.last()?,
        };
    }
}

/// Fills [`Tree::trims`].
pub fn find_trims(t: &mut Tree, styles: &[Rc<ComputedStyle>]) {
    if !any(styles) {
        return;
    }
    let mut found = Vec::new();
    for id in 0..t.boxes.len() as u32 {
        let b = t.b(id);
        let trim = styles[b.style as usize].extra().text_box_trim;
        // Anonymous boxes share the style of the box around them.
        let own = b.node != 0 || b.parent == NONE || t.b(b.parent).style != b.style;
        if trim == TextBoxTrim::None || !own || !matches!(b.kind, Kind::Block | Kind::Cell) {
            continue;
        }
        for end in [false, true] {
            let ok = trim == TextBoxTrim::TrimBoth || (trim == TextBoxTrim::TrimEnd) == end;
            if let Some(at) = line_at(t, styles, id, end).filter(|_| ok) {
                found.push((at, end));
            }
        }
    }
    for (at, end) in found {
        let trim = t.trims.entry(at).or_default();
        if end {
            trim.end = true;
        } else {
            trim.start = true;
        }
    }
}

impl Engine<'_> {
    /// How far the edges for `text-box-edge` are above and below the baseline.
    pub fn text_edges(&mut self, style: u32) -> (f32, f32) {
        let info = self.font(style);
        let edge = self.styles[style as usize].fine().text_box_edge;
        let m = self
            .fonts
            .primary_font(self.texts.request(&info), info.size)
            .map(|id| self.fonts.metrics(id, info.size))
            .unwrap_or_default();
        let (over, under) = match edge {
            TextBoxEdge::Auto => (TextEdge::Text, TextEdge::Text),
            TextBoxEdge::Edges(a, b) => (a, b),
        };
        let over = match over {
            TextEdge::Cap => m.cap_height - info.drop,
            TextEdge::Ex => m.x_height - info.drop,
            // Fonts say little about ideographs: they fill the square on
            // top of the descent.
            TextEdge::Ideographic | TextEdge::IdeographicInk => info.size - info.descent,
            _ => info.ascent,
        };
        let under = match under {
            TextEdge::Alphabetic => info.drop,
            _ => info.descent,
        };
        (over, under)
    }
}
