//! Boxes with vertical lines (CSS Writing Modes 4).
//!
//! Layout only knows horizontal lines: `x` runs along them and `y` from one to
//! the next. Where lines are vertical, that is a space of its own, and the
//! styles of the boxes in it are changed so that they mean the same there:
//! what is the width on the screen becomes the height, and so on. The content
//! of an element with other lines than those around it is in an extra box,
//! whose transform leads from one space to the other. Painting turns back what
//! does not go along with the lines, like pictures.

use std::rc::Rc;

use lean_paint::{Affine, CornerRadii, Rect};
use lean_style::{
    BorderStyle, ComputedStyle, CornerRadius, Display, LengthPercentage, List, Shadow,
    TextOrientation, TransformOp, WritingMode,
};

use crate::boxes::*;
use crate::build::turned_content;
use crate::engine::{Cb, Edges, Engine, Key, Laid};

/// In `BoxStyle::turn`: the box with the content of an element whose lines run
/// in another direction. Its transform is not one from the page.
pub const INNER: u8 = 4;
/// The one around that, where the box of the element has more to do than that.
pub const LEAD: u8 = 8;

/// How lines run in a space, compared with the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Turn {
    #[default]
    None,
    /// Lines go down and follow each other to the left.
    RightLeft,
    /// Lines go down and follow each other to the right.
    LeftRight,
    /// Lines go up and follow each other to the right.
    Up,
}

impl Turn {
    pub fn of(mode: WritingMode) -> Turn {
        match mode {
            WritingMode::HorizontalTb => Turn::None,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => Turn::RightLeft,
            WritingMode::VerticalLr => Turn::LeftRight,
            WritingMode::SidewaysLr => Turn::Up,
        }
    }

    pub fn from_bits(v: u8) -> Turn {
        [Turn::None, Turn::RightLeft, Turn::LeftRight, Turn::Up][usize::from(v & 3)]
    }

    /// The space that a box with this style is in.
    pub fn around(st: &ComputedStyle) -> Turn {
        Turn::from_bits(st.layout.turn)
    }

    /// The space of what is in it.
    pub fn inside(st: &ComputedStyle) -> Turn {
        Turn::of(st.text.writing_mode)
    }

    /// Whether one's lines cross the other's.
    pub fn crosses(self, other: Turn) -> bool {
        (self == Turn::None) != (other == Turn::None)
    }

    /// From this space to the screen, without moving the origin.
    pub fn matrix(self) -> Affine {
        let m = |a, b, c, d| Affine::new(a, b, c, d, 0.0, 0.0);
        match self {
            Turn::None => Affine::IDENTITY,
            Turn::RightLeft => m(0.0, 1.0, -1.0, 0.0),
            Turn::LeftRight => m(0.0, 1.0, 1.0, 0.0),
            Turn::Up => m(0.0, -1.0, 1.0, 0.0),
        }
    }

    /// From the screen to this space.
    pub fn back(self) -> Affine {
        let m = self.matrix();
        // These are orthogonal.
        Affine::new(m.a, m.c, m.b, m.d, 0.0, 0.0)
    }

    /// Which side of a box on the screen is its top, right, bottom and left
    /// one here.
    fn sides(self) -> [usize; 4] {
        match self {
            Turn::None => [0, 1, 2, 3],
            Turn::RightLeft => [1, 2, 3, 0],
            Turn::LeftRight => [3, 2, 1, 0],
            Turn::Up => [3, 0, 1, 2],
        }
    }

    /// The same for corners, clockwise from the top left.
    fn corners(self) -> [usize; 4] {
        match self {
            Turn::None => [0, 1, 2, 3],
            Turn::RightLeft => [1, 2, 3, 0],
            Turn::LeftRight => [0, 3, 2, 1],
            Turn::Up => [3, 0, 1, 2],
        }
    }

    /// The side on the screen of one of a box here.
    pub fn side(self, i: usize) -> usize {
        self.sides()[i & 3]
    }

    /// Widths of the sides on the screen.
    pub fn page_sides(self, own: [f32; 4]) -> [f32; 4] {
        let mut out = [0.0; 4];
        for (v, to) in own.into_iter().zip(self.sides()) {
            out[to] = v;
        }
        out
    }

    pub fn page_edges(self, e: &Edges) -> Edges {
        Edges {
            border: self.page_sides(e.border),
            padding: self.page_sides(e.padding),
        }
    }

    pub fn page_corners(self, r: CornerRadii) -> CornerRadii {
        if self == Turn::None {
            return r;
        }
        let own = [r.top_left, r.top_right, r.bottom_right, r.bottom_left];
        let mut out = own;
        for (v, to) in own.into_iter().zip(self.corners()) {
            out[to] = (v.1, v.0);
        }
        CornerRadii {
            top_left: out[0],
            top_right: out[1],
            bottom_right: out[2],
            bottom_left: out[3],
        }
    }

    /// A box around the same center, as it is on the screen.
    pub fn page_rect(self, r: Rect) -> Rect {
        if self == Turn::None {
            return r;
        }
        Rect::new(
            r.x + (r.width - r.height) / 2.0,
            r.y + (r.height - r.width) / 2.0,
            r.height,
            r.width,
        )
    }

    /// From this space to the one of the screen, around the middle of `r`.
    pub fn about(self, r: Rect) -> Affine {
        around_middle(self.matrix(), r)
    }

    /// The other way around.
    pub fn back_about(self, r: Rect) -> Affine {
        around_middle(self.back(), r)
    }
}

pub fn around_middle(m: Affine, r: Rect) -> Affine {
    let (x, y) = (r.x + r.width / 2.0, r.y + r.height / 2.0);
    let m = Affine::translate(x, y).concat(&m);
    m.concat(&Affine::translate(-x, -y))
}

/// Whether the box holds the content of an element with other lines.
pub fn is_inner(st: &ComputedStyle) -> bool {
    st.layout.turn & INNER != 0
}

/// A style from the page for a box in the space `around`, and with lines in the
/// space of `mode` inside of it.
pub fn map_style(st: &ComputedStyle, around: Turn, mode: WritingMode) -> ComputedStyle {
    let mut out = st.clone();
    if st.text.writing_mode != mode {
        Rc::make_mut(&mut out.text).writing_mode = mode;
    }
    // Text stands on its side even where the lines follow each other to the
    // right.
    let letters = match Turn::of(mode) {
        Turn::LeftRight => Turn::RightLeft,
        t => t,
    };
    if letters != Turn::None && !st.text.text_shadow.is_empty() {
        Rc::make_mut(&mut out.text).text_shadow = shadows(&st.text.text_shadow, letters);
    }
    if around == Turn::None {
        return out;
    }
    let [top, right, bottom, left] = around.sides();
    {
        let from = &*st.layout;
        let l = Rc::make_mut(&mut out.layout);
        l.turn = around as u8;
        (l.width, l.height) = (from.height.clone(), from.width.clone());
        (l.min_width, l.min_height) = (from.min_height.clone(), from.min_width.clone());
        (l.max_width, l.max_height) = (from.max_height.clone(), from.max_width.clone());
        (l.overflow_x, l.overflow_y) = (from.overflow_y, from.overflow_x);
        let m = [
            &from.margin_top,
            &from.margin_right,
            &from.margin_bottom,
            &from.margin_left,
        ];
        l.margin_top = m[top].clone();
        l.margin_right = m[right].clone();
        l.margin_bottom = m[bottom].clone();
        l.margin_left = m[left].clone();
        let p = [
            &from.padding_top,
            &from.padding_right,
            &from.padding_bottom,
            &from.padding_left,
        ];
        l.padding_top = p[top].clone();
        l.padding_right = p[right].clone();
        l.padding_bottom = p[bottom].clone();
        l.padding_left = p[left].clone();
        let i = [&from.top, &from.right, &from.bottom, &from.left];
        l.top = i[top].clone();
        l.right = i[right].clone();
        l.bottom = i[bottom].clone();
        l.left = i[left].clone();
    }
    {
        let from = &*st.visual;
        let widths = [
            from.border_top_width,
            from.border_right_width,
            from.border_bottom_width,
            from.border_left_width,
        ];
        let styles = [
            from.border_top_style,
            from.border_right_style,
            from.border_bottom_style,
            from.border_left_style,
        ];
        let colors = [
            from.border_top_color,
            from.border_right_color,
            from.border_bottom_color,
            from.border_left_color,
        ];
        let radii = [
            &from.border_top_left_radius,
            &from.border_top_right_radius,
            &from.border_bottom_right_radius,
            &from.border_bottom_left_radius,
        ];
        let zero = LengthPercentage::ZERO;
        let square = |r: &&CornerRadius| r.x == zero && r.y == zero;
        if styles != [BorderStyle::None; 4] || !radii.iter().all(square) {
            let v = Rc::make_mut(&mut out.visual);
            v.border_top_width = widths[top];
            v.border_right_width = widths[right];
            v.border_bottom_width = widths[bottom];
            v.border_left_width = widths[left];
            v.border_top_style = styles[top];
            v.border_right_style = styles[right];
            v.border_bottom_style = styles[bottom];
            v.border_left_style = styles[left];
            v.border_top_color = colors[top];
            v.border_right_color = colors[right];
            v.border_bottom_color = colors[bottom];
            v.border_left_color = colors[left];
            let corner = |i: usize| CornerRadius {
                x: radii[i].y.clone(),
                y: radii[i].x.clone(),
            };
            let [tl, tr, br, bl] = around.corners();
            v.border_top_left_radius = corner(tl);
            v.border_top_right_radius = corner(tr);
            v.border_bottom_right_radius = corner(br);
            v.border_bottom_left_radius = corner(bl);
        }
    }
    let from = &*st.rare;
    let (w, h) = (from.contain_intrinsic_width, from.contain_intrinsic_height);
    if w != h {
        let r = Rc::make_mut(&mut out.rare);
        (r.contain_intrinsic_width, r.contain_intrinsic_height) = (h, w);
    }
    if let Some(q) = from.aspect_ratio.ratio {
        Rc::make_mut(&mut out.rare).aspect_ratio.ratio = Some(1.0 / q);
    }
    if !from.box_shadow.is_empty() {
        Rc::make_mut(&mut out.rare).box_shadow = shadows(&from.box_shadow, around);
    }
    out
}

fn shadows(list: &List<Shadow>, turn: Turn) -> List<Shadow> {
    let m = turn.back();
    let one = |s: &Shadow| Shadow {
        x: m.a * s.x + m.c * s.y,
        y: m.b * s.x + m.d * s.y,
        ..s.clone()
    };
    list.iter().map(one).collect::<Vec<_>>().into()
}

/// The style of the box with the content of one with style `st`, which is
/// mapped already. `lead`: it only makes room for such a box.
pub fn inner_style(st: &ComputedStyle, lead: bool) -> ComputedStyle {
    let display = match st.layout.display {
        _ if lead => Display::Block,
        Display::Flex | Display::InlineFlex => Display::Flex,
        Display::Grid | Display::InlineGrid => Display::Grid,
        Display::Table | Display::InlineTable => Display::Table,
        _ => Display::Block,
    };
    let around = Turn::around(st);
    let mut out = st.anonymous_child(display);
    if lead {
        Rc::make_mut(&mut out.layout).turn = around as u8 | LEAD;
        return out;
    }
    let l = Rc::make_mut(&mut out.layout);
    l.turn = around as u8 | INNER;
    l.table_layout = st.layout.table_layout;
    let m = around.back().concat(&Turn::inside(st).matrix());
    let (from, r) = (&*st.rare, Rc::make_mut(&mut out.rare));
    r.transform = vec![TransformOp::Matrix([m.a, m.b, m.c, m.d, 0.0, 0.0])].into();
    r.align_content = from.align_content;
    r.align_items = from.align_items;
    r.justify_content = from.justify_content;
    r.justify_items = from.justify_items;
    r.flex_direction = from.flex_direction;
    r.flex_wrap = from.flex_wrap;
    r.row_gap = from.row_gap.clone();
    r.column_gap = from.column_gap.clone();
    r.column_gap_normal = from.column_gap_normal;
    r.grid_template_columns = from.grid_template_columns.clone();
    r.grid_template_rows = from.grid_template_rows.clone();
    r.grid_template_areas = from.grid_template_areas.clone();
    r.grid_auto_columns = from.grid_auto_columns.clone();
    r.grid_auto_rows = from.grid_auto_rows.clone();
    r.grid_auto_flow = from.grid_auto_flow;
    r.column_count = from.column_count;
    r.column_width = from.column_width;
    r.column_rule_width = from.column_rule_width;
    r.column_rule_style = from.column_rule_style;
    r.column_rule_color = from.column_rule_color;
    r.column_fill = from.column_fill;
    r.text_overflow = from.text_overflow;
    r.line_clamp = from.line_clamp;
    out
}

/// How letters stand in lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Letters {
    /// On the line, whichever way that runs.
    #[default]
    Along,
    /// Those that are used to it stand upright in a line that goes down.
    Mixed,
    /// All of them do.
    Upright,
}

impl Letters {
    pub fn of(mode: WritingMode, how: TextOrientation) -> Letters {
        match (mode, how) {
            (WritingMode::VerticalRl | WritingMode::VerticalLr, TextOrientation::Mixed) => {
                Letters::Mixed
            }
            (WritingMode::VerticalRl | WritingMode::VerticalLr, TextOrientation::Upright) => {
                Letters::Upright
            }
            _ => Letters::Along,
        }
    }

    /// Whether a character is upright.
    pub fn stands(self, c: char) -> bool {
        match self {
            Letters::Along => false,
            Letters::Mixed => is_upright(c),
            Letters::Upright => !c.is_whitespace(),
        }
    }
}

/// Characters that stand upright between others that lie on their side: those
/// of the scripts of East Asia, and most symbols (Unicode Annex 50). Brackets
/// and dashes turn with the line.
fn is_upright(c: char) -> bool {
    let c = c as u32;
    if c < 0x1100 {
        return matches!(
            c,
            0xA7 | 0xA9 | 0xAE | 0xB1 | 0xBC..=0xBE | 0xD7 | 0xF7 | 0x2EA | 0x2EB
        );
    }
    match c {
        0x1100..=0x11FF | 0x1401..=0x167F | 0x18B0..=0x18FF => true,
        0x2016 | 0x2020 | 0x2021 | 0x2030 | 0x2031 | 0x203B | 0x203C | 0x2042 => true,
        0x2047..=0x2049 | 0x2051 | 0x2065 | 0x20DD..=0x20E4 | 0x2100 | 0x2101 => true,
        0x2103..=0x2109 | 0x210F | 0x2113 | 0x2114 | 0x2116 | 0x2117 => true,
        0x211E..=0x2123 | 0x2125 | 0x2127 | 0x2129 | 0x212E | 0x2135..=0x213F => true,
        0x2145..=0x214A | 0x214C | 0x214D | 0x214F..=0x2189 | 0x221E | 0x2234 | 0x2235 => true,
        0x2300..=0x2307 | 0x230C..=0x231F | 0x2324..=0x2328 | 0x232B | 0x237D..=0x239A => true,
        0x23BE..=0x23CD | 0x23CF | 0x23D1..=0x23DB | 0x23E2..=0x2422 | 0x2424..=0x24FF => true,
        0x25A0..=0x2619 | 0x2620..=0x2767 | 0x2776..=0x2793 | 0x2B12..=0x2B2F => true,
        0x2B50..=0x2B59 | 0x2BB8..=0x2BEB | 0x2E50 | 0x2E51 | 0x2E80..=0x2FFF => true,
        0x3000..=0x3007 | 0x3012 | 0x3013 | 0x3020..=0x302F | 0x3031..=0x309F => true,
        0x30A1..=0x30FB | 0x30FD..=0xA4CF | 0xA960..=0xA97F | 0xAC00..=0xD7FF => true,
        0xE000..=0xFAFF | 0xFE10..=0xFE1F | 0xFE30..=0xFE48 | 0xFE50..=0xFE57 => true,
        0xFE5F..=0xFE62 | 0xFE67..=0xFE6F | 0xFF01..=0xFF07 | 0xFF0A..=0xFF0C => true,
        0xFF0E..=0xFF19 | 0xFF1F..=0xFF3A | 0xFF3C | 0xFF3E | 0xFF40..=0xFF5A => true,
        0xFFE0..=0xFFE2 | 0xFFE4..=0xFFE7 | 0xFFF0..=0xFFF8 | 0xFFFC | 0xFFFD => true,
        0x1F000..=0x1FAFF | 0x20000..=0x3FFFD => true,
        _ => false,
    }
}

impl Engine<'_> {
    /// The window as it is in the space around a box.
    pub fn window(&self, id: u32) -> (f32, f32) {
        let v = self.viewport;
        match id != NONE && Turn::around(self.st(id)) != Turn::None {
            true => (v.height, v.width),
            false => (v.width, v.height),
        }
    }

    /// Whether the box is around lines that cross those outside of it.
    pub fn crosses(&self, id: u32) -> bool {
        self.t.turns && turned_content(self.t.b(id), self.styles) && {
            let st = self.st(id);
            Turn::around(st).crosses(Turn::inside(st))
        }
    }

    /// The same for a box whose content is turned by one inside of it.
    pub fn holds_crossing(&self, id: u32) -> bool {
        let c = self.t.b(id).first;
        self.t.turns
            && c != NONE
            && !self.t.b(id).has(CAPTION)
            && self.st(c).layout.turn & LEAD != 0
            && self.crosses(c)
    }

    /// How long lines are that cross those around the box `id`: as long as it
    /// is high, or else as their content needs, up to the room there is.
    fn crossing_length(
        &mut self,
        id: u32,
        h: Option<f32>,
        limits: (f32, f32),
        room: Option<f32>,
        e: &Edges,
    ) -> f32 {
        let c = self.t.b(id).first;
        let long = match h {
            Some(h) => h - e.y(),
            None if c == NONE => limits.0 - e.y(),
            None => {
                let (min, max) = self.content_sizes(c);
                let m = self.margins(id, 0.0);
                let room = room.map(|h| h - m[0] - m[2] - e.y());
                let room = room.unwrap_or(self.window(id).1).max(min);
                max.min(room).min(limits.1 - e.y()).max(limits.0 - e.y())
            }
        };
        long.max(0.0)
    }

    /// The width of the border box of such a box if that is up to its lines.
    /// `room` is the height of the containing block, `fixed` that of the box if
    /// it is not from its style.
    pub fn turned_width(
        &mut self,
        id: u32,
        room: Option<f32>,
        fixed: Option<f32>,
        e: &Edges,
    ) -> Option<f32> {
        use lean_style::Size::{Auto, FitContent, MaxContent, MinContent};
        let own = &self.st(id).layout.width;
        if !matches!(own, Auto | FitContent | MaxContent | MinContent) {
            return None;
        }
        let c = self.t.b(id).first;
        if c == NONE {
            return Some(e.x() + self.empty_size(id).0);
        }
        let (h, min, max) = self.heights(id, room, e);
        let long = self.crossing_length(id, fixed.or(h), (min, max), room, e);
        let cb = Cb { w: long, h: None };
        let (before, b) = (self.memory.placed(c), *self.t.b(c));
        let h = self.layout_root(c, long, None, cb, false).h;
        match before.is_some() && self.memory.placed(c) == before {
            // Everything inside is where it was.
            true => self.set_size(c, b.w, b.h),
            false => self.forget(id),
        }
        Some(h + e.x())
    }

    pub fn turned_content_sizes(&mut self, id: u32, e: &Edges) -> (f32, f32) {
        let c = self.t.b(id).first;
        if c == NONE {
            return (e.x(), e.x());
        }
        if !self.crosses(id) {
            let (min, max) = self.content_sizes(c);
            return (min + e.x(), max + e.x());
        }
        let (h, min, max) = self.heights(id, None, e);
        let long = self.crossing_length(id, h, (min, max), None, e);
        let cb = Cb { w: long, h: None };
        self.tried += 1;
        let w = self.layout_root(c, long, None, cb, false).h + e.x();
        (w, w)
    }

    /// Lays out the content of a box around lines in another direction. The
    /// inner box fills it, and is turned around its middle.
    pub fn layout_turned(&mut self, id: u32, key: &Key, e: &Edges, full: bool) -> Laid {
        use lean_style::Size::{Auto, FitContent, MaxContent, MinContent};
        let cw = (key.w - e.x()).max(0.0);
        let c = self.t.b(id).first;
        if c == NONE {
            return Laid {
                h: e.y(),
                ..Default::default()
            };
        }
        let limits = (key.min_h, key.max_h);
        let (w, h, laid);
        if self.crosses(id) {
            w = self.crossing_length(id, key.h, limits, key.through, e);
            let own = &self.st(id).layout.width;
            let known = id == 0 || !matches!(own, Auto | FitContent | MaxContent | MinContent);
            let mut wide = cw;
            if !known {
                let cb = Cb { w, h: None };
                wide = self.layout_root(c, w, None, cb, full).h;
            }
            if known || (wide - cw).abs() > 0.01 {
                let cb = Cb { w, h: Some(cw) };
                self.layout_root(c, w, Some(cw), cb, full);
                wide = cw;
            }
            (h, laid) = (w + e.y(), Laid::default());
            self.place_turned(c, e.left() + cw / 2.0, e.top() + w / 2.0, w, wide);
        } else {
            w = cw;
            let inner = key.h.map(|h| (h - e.y()).max(0.0));
            let cb = Cb { w, h: inner };
            let high = self.layout_root(c, w, inner, cb, full).h;
            self.place_turned(c, e.left() + w / 2.0, e.top() + high / 2.0, w, high);
            (h, laid) = (high + e.y(), Laid::default());
        }
        Laid { h, ..laid }
    }

    fn place_turned(&mut self, id: u32, x: f32, y: f32, w: f32, h: f32) {
        let b = self.t.m(id);
        (b.x, b.y) = (x - w / 2.0, y - h / 2.0);
    }
}
