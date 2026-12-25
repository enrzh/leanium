//! What is painted for a box with columns: the lines between them, and the
//! backgrounds and borders of boxes in columns after their first one.

use lean_paint::{Border, BorderSide, CornerRadii, Rect};

use crate::boxes::Kind;
use crate::engine::Edges;
use crate::paint::Painter;
use crate::paint_box::{border_side, color, WHOLE};

/// Lines between columns that one box draws at most.
const MOST_RULES: u32 = 2000;

/// A part of a box in a later column, in the box with columns.
#[derive(Clone, Copy)]
pub struct Part {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// What is known about a box with columns after its layout.
pub struct Columned {
    /// Rows of columns: top, height (infinite for one that goes to the end)
    /// and how many have content.
    pub rows: Vec<(f32, f32, u32)>,
    pub parts: Vec<Part>,
}

impl Columned {
    pub fn bytes(&self) -> usize {
        size_of::<Self>() + self.rows.capacity() * 12 + self.parts.capacity() * size_of::<Part>()
    }
}

impl Painter<'_> {
    /// Rules and parts of boxes of a box with columns at `r`.
    pub fn columned(&mut self, id: u32, r: Rect, e: &Edges) {
        let Some(kept) = self.t.columned.get(&id).cloned() else {
            return;
        };
        self.column_rules(id, r, e, &kept.rows);
        for p in &kept.parts {
            // The number may have gone to another box since.
            let Some(b) = self.t.boxes.get(p.id as usize) else {
                continue;
            };
            let block = matches!(b.kind, Kind::Block | Kind::Flex | Kind::Grid);
            if block && !crate::update::has_columns(self.st(p.id)) {
                let part = Rect::new(r.x + p.x, r.y + p.y, p.w, p.h);
                self.decorate(p.id, part, WHOLE);
            }
        }
    }

    /// The lines between columns.
    fn column_rules(&mut self, id: u32, r: Rect, e: &Edges, rows: &[(f32, f32, u32)]) {
        let st = self.st(id);
        let v = &st.rare;
        let c = color(v.column_rule_color, st);
        let side = border_side(v.column_rule_width, v.column_rule_style, c, 3);
        if side.width <= 0.0 || side.color.a == 0 {
            return;
        }
        let (n, w, gap) = crate::columns::columns(st, r.width - e.x());
        let none = BorderSide::new(0.0, side.color, side.style);
        let rtl = st.text.direction == lean_style::Direction::Rtl;
        let mut left = MOST_RULES;
        for &(top, used, count) in rows {
            // The last row goes to the end of the box.
            let to_end = r.height - e.bottom() - top;
            let h = if used.is_finite() { used } else { to_end };
            if h <= 0.0 {
                continue;
            }
            // Only between columns that have something in them.
            for i in 1..count.min(left.saturating_add(1)) {
                left -= 1;
                // Where the column starts, counted from the first one. With
                // more than fit, they go on to the side.
                let i = match rtl {
                    true => n as f32 - i as f32,
                    false => i as f32,
                };
                let x = e.left() + i * (w + gap) - gap / 2.0;
                self.list.border(Border {
                    rect: Rect::new(r.x + x - side.width / 2.0, r.y + top, side.width, h),
                    radii: CornerRadii::ZERO,
                    sides: [none, none, none, side],
                });
            }
        }
    }
}
