//! Painting order (CSS 2.2 appendix E): walks the box tree and records the
//! visible part into a display list.

use std::cell::RefMut;

use lean_paint::{
    Color, Decoration, DecorationLines, DisplayList, FontContext, LineStyle, Point,
    PositionedGlyph, Rect, Sampling,
};
use lean_style::{
    BackgroundBox, ComputedStyle, LengthPercentage, Position, TextDecorationStyle, Visibility,
};

use crate::background::average;
use crate::boxes::*;
use crate::engine::{deep, finite, Edges};
use crate::finish::{is_item, stacks, transform};
use crate::paint_box::{color, inner_radii, intersect, radii, Ends, WHOLE};
use crate::text::{FontInfo, TextCache};
use crate::LayoutResult;

/// Lines are looked up by position; glyphs may stick out by this much.
const LINE_SLACK: f32 = 64.0;

/// Records what is visible of a page.
pub struct Painter<'a> {
    pub r: &'a LayoutResult,
    pub t: &'a Tree,
    pub list: DisplayList,
    /// The part of the list's area that can be seen.
    pub visible: Rect,
    /// Scroll position.
    pub origin: Point,
    fonts: &'a FontContext,
    texts: RefMut<'a, TextCache>,
    /// Reused by `line_of_words`.
    glyphs: Vec<PositionedGlyph>,
}

pub fn paint(r: &LayoutResult, fonts: &FontContext, visible: Rect) -> DisplayList {
    let visible = Rect::new(
        finite(visible.x),
        finite(visible.y),
        finite(visible.width).max(0.0),
        finite(visible.height).max(0.0),
    );
    let mut p = Painter {
        r,
        t: &r.tree,
        list: DisplayList::new(),
        visible: Rect::new(0.0, 0.0, visible.width, visible.height),
        origin: Point::new(visible.x, visible.y),
        fonts,
        texts: r.texts.borrow_mut(),
        glyphs: Vec::new(),
    };
    p.canvas(p.visible);
    p.atomic(0, -visible.x, -visible.y);
    p.list
}

impl<'a> Painter<'a> {
    pub fn st(&self, id: u32) -> &'a ComputedStyle {
        &self.r.styles[self.t.b(id).style as usize]
    }

    pub fn font(&mut self, style: u32) -> FontInfo {
        self.texts.info(style, &self.r.styles, self.fonts)
    }

    /// Used border and padding widths.
    pub fn edges(&self, id: u32) -> Edges {
        let b = self.t.b(id);
        let st = self.st(id);
        if matches!(b.kind, Kind::Row | Kind::RowGroup) {
            return Edges::default();
        }
        let v = &st.visual;
        let mut e = Edges {
            border: [
                v.border_top_width,
                v.border_right_width,
                v.border_bottom_width,
                v.border_left_width,
            ],
            padding: [0.0; 4],
        };
        let p = st.padding();
        let all = [p.top, p.right, p.bottom, p.left];
        let basis = if all.iter().any(|v| v.has_percent()) {
            self.containing_width(id)
        } else {
            0.0
        };
        e.padding = all.map(|l: &LengthPercentage| finite(l.resolve(basis)).max(0.0));
        if b.has(COLLAPSED) {
            if let Some(c) = self.t.collapsed_border(id) {
                e.border = c.width;
            }
        }
        e
    }

    fn containing_width(&self, id: u32) -> f32 {
        let f = self.t.frame_of(id);
        if f == NONE {
            return self.r.viewport.width;
        }
        let b = self.t.b(f);
        let v = &self.st(f).visual;
        let p = self.st(f).padding();
        let px = |l: &LengthPercentage| l.to_px().unwrap_or(0.0);
        (b.w - v.border_left_width - v.border_right_width - px(p.left) - px(p.right)).max(0.0)
    }

    fn rect(&self, id: u32, x: f32, y: f32) -> Rect {
        let b = self.t.b(id);
        Rect::new(x, y, b.w, b.h)
    }

    /// The children of a box at height `y` that may be visible.
    fn kids(&self, id: u32, y: f32) -> Between<'a> {
        let v = self.visible;
        self.t.children_between(id, v.y - y, v.bottom() - y)
    }

    /// Nothing of the box or its content (layers aside) can be seen.
    fn hidden(&self, id: u32, r: Rect) -> bool {
        let v = self.visible;
        !self.t.b(id).has(OVERFLOWS | FLOATS_IN)
            && (r.x > v.right() || r.y > v.bottom() || r.right() < v.x || r.bottom() < v.y)
    }

    /// Clips to the padding box.
    fn clip(&mut self, id: u32, r: Rect) {
        let st = self.st(id);
        let by = self.edges(id).border;
        let area = Rect::new(
            r.x + by[3],
            r.y + by[0],
            (r.width - by[1] - by[3]).max(0.0),
            (r.height - by[0] - by[2]).max(0.0),
        );
        self.list
            .push_clip_rounded_rect(area, inner_radii(radii(st, r), by));
    }

    // ----- layers -----

    /// The layers that belong to a stacking context.
    fn layers(&self, owner: u32) -> &'a [Layer] {
        let all = &self.t.layers;
        let start = all.partition_point(|l| l.owner < owner);
        let end = all.partition_point(|l| l.owner <= owner);
        &all[start..end]
    }

    /// Paints a positioned box or stacking context; `x`, `y` is the corner of
    /// its owner.
    fn layer(&mut self, l: &Layer, x: f32, y: f32) {
        if y + l.top > self.visible.bottom() || y + l.bottom < self.visible.y {
            return;
        }
        let id = l.id;
        let b = *self.t.b(id);
        let st = self.st(id);
        let (x, y) = if self.pinned(id) {
            self.t.offset_to(id, NONE)
        } else {
            let (dx, dy) = self.t.offset_to(id, l.owner);
            (x + dx, y + dy)
        };
        let r = self.rect(id, x, y);
        let context = stacks(st, is_item(self.t, id));
        if self.hidden(id, r)
            && st.rare.transform.is_empty()
            && (b.first == NONE || b.has(CLIP) || !context || self.layers(id).is_empty())
        {
            return;
        }
        let clips = self.ancestor_clips(l, x, y);
        for (id, r) in clips.iter().rev() {
            self.clip(*id, *r);
        }
        let mut cut = false;
        if let (Some(c), true) = (&st.rare.clip, b.has(ABS)) {
            let v = |l: &lean_style::LengthOrAuto, auto: f32| l.resolve(0.0).unwrap_or(auto);
            let (left, top) = (v(&c.left, 0.0), v(&c.top, 0.0));
            let (right, bottom) = (v(&c.right, r.width), v(&c.bottom, r.height));
            let (w, h) = ((right - left).max(0.0), (bottom - top).max(0.0));
            self.list
                .push_clip_rect(Rect::new(r.x + left, r.y + top, w, h));
            cut = true;
        }
        let opacity = st.rare.opacity;
        if opacity > 0.0 {
            if opacity < 1.0 {
                self.list.push_opacity(opacity);
            }
            if st.rare.transform.is_empty() {
                self.atomic(id, x, y);
            } else {
                self.list.push_transform(transform(st, r));
                // Everything inside is recorded; the painter culls again.
                let all = Rect::new(-1e7, -1e7, 2e7, 2e7);
                let visible = std::mem::replace(&mut self.visible, all);
                self.atomic(id, x, y);
                self.visible = visible;
                self.list.pop_transform();
            }
            if opacity < 1.0 {
                self.list.pop_layer();
            }
        }
        if cut {
            self.list.pop_clip();
        }
        for _ in clips {
            self.list.pop_clip();
        }
    }

    /// Fixed to the viewport, not to a transformed ancestor.
    fn pinned(&self, id: u32) -> bool {
        if self.st(id).layout.position != Position::Fixed {
            return false;
        }
        let mut p = self.t.b(id).parent;
        while p != NONE {
            if !self.st(p).rare.transform.is_empty() && self.t.b(p).kind != Kind::Inline {
                return false;
            }
            p = self.t.b(p).parent;
        }
        true
    }

    /// Clipping boxes between a layer and its stacking context that apply to
    /// it: those along its chain of containing blocks, innermost first.
    fn ancestor_clips(&self, l: &Layer, x: f32, y: f32) -> Vec<(u32, Rect)> {
        let mut out = Vec::new();
        let mut at = l.id;
        // Corner of the frame of `at`.
        let b = self.t.b(l.id);
        let (mut fx, mut fy) = (x - b.x, y - b.y);
        let mut frame = self.t.frame_of(l.id);
        loop {
            let position = self.st(at).layout.position;
            let mut p = self.t.b(at).parent;
            loop {
                if p == NONE || p == l.owner {
                    return out;
                }
                let st = self.st(p);
                let holds = match position {
                    Position::Absolute => {
                        st.layout.position != Position::Static || !st.rare.transform.is_empty()
                    }
                    Position::Fixed => !st.rare.transform.is_empty(),
                    _ => true,
                };
                if p == frame {
                    let k = self.t.b(p);
                    if holds && k.has(CLIP) {
                        out.push((p, Rect::new(fx, fy, k.w, k.h)));
                    }
                    (fx, fy) = (fx - k.x, fy - k.y);
                    frame = self.t.frame_of(p);
                }
                if holds {
                    break;
                }
                p = self.t.b(p).parent;
            }
            at = p;
        }
    }

    // ----- passes -----

    /// Paints a box and everything in it as a unit.
    fn atomic(&mut self, id: u32, x: f32, y: f32) {
        deep(|| {
            let b = *self.t.b(id);
            let r = self.rect(id, x, y);
            self.decorate(id, r, WHOLE);
            let clip = b.has(CLIP);
            let layers = self.layers(id);
            if clip && layers.is_empty() && intersect(r, self.visible).is_none() {
                return;
            }
            if clip {
                self.clip(id, r);
            }
            let below = layers.partition_point(|l| l.z < 0);
            for l in &layers[..below] {
                self.layer(l, x, y);
            }
            self.inside(id, x, y);
            for l in &layers[below..] {
                self.layer(l, x, y);
            }
            if clip {
                self.list.pop_clip();
            }
            if self.st(id).rare.outline_width > 0.0 {
                self.outline(id, r);
            }
        });
    }

    fn inside(&mut self, id: u32, x: f32, y: f32) {
        self.backgrounds(id, x, y);
        self.floats(id, x, y);
        self.content(id, x, y);
    }

    fn flexish(&self, id: u32) -> bool {
        matches!(self.t.b(id).kind, Kind::Flex | Kind::Grid)
    }

    /// Backgrounds and borders of the blocks inside.
    fn backgrounds(&mut self, id: u32, x: f32, y: f32) {
        let b = self.t.b(id);
        if b.has(INLINE_KIDS) || self.flexish(id) || b.kind == Kind::Control {
            return;
        }
        for at in self.kids(id, y) {
            let k = *self.t.b(at);
            if k.has(FLOAT | LAYER | ABS) || matches!(k.kind, Kind::Column | Kind::ColumnGroup) {
                continue;
            }
            let (kx, ky) = (x + k.x, y + k.y);
            let r = self.rect(at, kx, ky);
            if self.hidden(at, r) {
                continue;
            }
            self.decorate(at, r, WHOLE);
            if !k.has(CLIP) && k.first != NONE {
                deep(|| self.backgrounds(at, kx, ky));
            }
        }
    }

    fn floats(&mut self, id: u32, x: f32, y: f32) {
        if !self.t.b(id).has(FLOATS_IN) || self.flexish(id) {
            return;
        }
        for at in self.kids(id, y) {
            let k = *self.t.b(at);
            if k.has(LAYER | ABS) {
                continue;
            }
            // Positions below inline boxes are relative to the block.
            let (kx, ky) = match k.kind {
                Kind::Inline => (x, y),
                _ => (x + k.x, y + k.y),
            };
            if k.has(FLOAT) {
                if !self.hidden(at, self.rect(at, kx, ky)) {
                    self.atomic(at, kx, ky);
                }
            } else if k.has(FLOATS_IN) && !k.has(CLIP | ATOMIC) {
                deep(|| self.floats(at, kx, ky));
            }
        }
    }

    /// Text, pictures and other foreground content.
    fn content(&mut self, id: u32, x: f32, y: f32) {
        let b = *self.t.b(id);
        if b.has(MARKER) {
            self.marker(id, x, y);
        }
        let shown = self.st(id).text.visibility == Visibility::Visible;
        match b.kind {
            Kind::Replaced => {
                if shown {
                    self.replaced(id, self.rect(id, x, y));
                }
                return;
            }
            Kind::Control => {
                if shown {
                    self.control(id, self.rect(id, x, y));
                }
                if b.first != NONE {
                    let k = *self.t.b(b.first);
                    self.clip(id, self.rect(id, x, y));
                    self.content(b.first, x + k.x, y + k.y);
                    self.list.pop_clip();
                }
                return;
            }
            _ if b.has(INLINE_KIDS) => return self.lines(id, x, y),
            _ => {}
        }
        let items = self.flexish(id);
        for at in self.kids(id, y) {
            let k = *self.t.b(at);
            if k.has(FLOAT | LAYER | ABS) || matches!(k.kind, Kind::Column | Kind::ColumnGroup) {
                continue;
            }
            let (kx, ky) = (x + k.x, y + k.y);
            let r = self.rect(at, kx, ky);
            if self.hidden(at, r) {
                continue;
            }
            if items {
                self.atomic(at, kx, ky);
                continue;
            }
            if k.has(CLIP) {
                if intersect(r, self.visible).is_some() {
                    self.clip(at, r);
                    deep(|| self.inside(at, kx, ky));
                    self.list.pop_clip();
                }
            } else {
                deep(|| self.content(at, kx, ky));
            }
            if self.st(at).rare.outline_width > 0.0 {
                self.outline(at, r);
            }
        }
    }

    // ----- lines -----

    fn lines(&mut self, id: u32, x: f32, y: f32) {
        let t = self.t;
        let Some(ifc) = t.ifcs.get(t.b(id).aux as usize) else {
            return;
        };
        let lines = &t.lines[ifc.line_start as usize..ifc.line_end as usize];
        let mut top = self.visible.y - y - LINE_SLACK;
        let mut bottom = self.visible.bottom() - y + LINE_SLACK;
        if t.b(id).extra & TALL_LINES != 0 {
            (top, bottom) = (f32::NEG_INFINITY, f32::INFINITY);
        }
        let from = lines.partition_point(|l| l.y + l.h < top);
        for l in &lines[from..] {
            if l.y > bottom {
                break;
            }
            for f in &t.frags[l.frag_start as usize..l.frag_end as usize] {
                let (fx, fy) = (x + f.x, y + f.y);
                match f.kind {
                    FragKind::Text => self.text(f, fx, fy),
                    FragKind::Box => {
                        let flags = f.b as u16;
                        let ends = Ends {
                            start: flags & NO_START == 0,
                            end: flags & NO_END == 0,
                        };
                        let r = Rect::new(fx, fy, f.w, f.h);
                        self.decorate(f.id, r, ends);
                        if self.st(f.id).rare.outline_width > 0.0 {
                            self.outline(f.id, r);
                        }
                    }
                    FragKind::Atom => {
                        let b = *t.b(f.id);
                        let (bx, by) = (x + b.x, y + b.y);
                        if !b.has(LAYER) && !self.hidden(f.id, self.rect(f.id, bx, by)) {
                            self.atomic(f.id, bx, by);
                        }
                    }
                }
            }
        }
    }

    /// Opacity of the inline boxes around some text; they are no layers.
    fn inline_opacity(&self, id: u32) -> f32 {
        let mut o = 1.0;
        let mut p = self.t.b(id).parent;
        while p != NONE && self.t.b(p).kind == Kind::Inline {
            o *= self.st(p).rare.opacity;
            p = self.t.b(p).parent;
        }
        o
    }

    fn text(&mut self, f: &Frag, x: f32, y: f32) {
        let b = *self.t.b(f.id);
        let st = self.st(f.id);
        if st.text.visibility != Visibility::Visible {
            return;
        }
        let size = st.text.font_size;
        let v = self.visible;
        if x > v.right() + size
            || x + f.w < v.x - size
            || y > v.bottom() + LINE_SLACK + size
            || y < v.y - LINE_SLACK - size
        {
            return;
        }
        let t = self.t;
        let Some(text) = t.text.get(f.a as usize..(f.a + f.b) as usize) else {
            return;
        };
        let info = self.texts.index(b.style, &self.r.styles, self.fonts);
        let y = y.round();
        let fade = self.inline_opacity(f.id);
        let dim = |mut c: Color| {
            c.a = (f32::from(c.a) * fade).round() as u8;
            c
        };
        let mut ink = dim(color(lean_style::Color::Current, st));
        if ink.a == 0 {
            ink = dim(self.behind(f.id).unwrap_or(ink));
        }
        // Innermost decoration first.
        let mut lines: Vec<Decoration> = Vec::new();
        let mut d = b.deco;
        while let Some(k) = t.decos.get(d as usize) {
            d = k.parent;
            lines.push(decoration(&self.r.styles[k.style as usize], &dim));
            if lines.len() > 16 {
                break;
            }
        }
        for s in st.text.text_shadow.iter().rev() {
            let c = dim(color(s.color, st));
            if c.a == 0 {
                continue;
            }
            let (x, y) = (x + s.x, y + s.y);
            if s.blur <= 1.0 {
                self.runs(info, text, f, x, y, c, None);
                continue;
            }
            // No blurred text to paint with: a few faint copies side by side.
            let d = (s.blur * 0.4).min(size * 0.5);
            let c = Color::rgba(c.r, c.g, c.b, (u16::from(c.a) / 4) as u8);
            for (dx, dy) in [(0.0, 0.0), (d, 0.0), (-d, 0.0), (0.0, d), (0.0, -d)] {
                self.runs(info, text, f, x + dx, y + dy, c, None);
            }
        }
        // Under- and overlines go below the text, line-through on top.
        for d in lines.iter().skip(1).rev() {
            let first = text.chars().next().unwrap_or(' ');
            let first = self
                .texts
                .shape(info, f.rtl, first.encode_utf8(&mut [0; 4]), self.fonts);
            let Some(run) = first.first() else { break };
            let at = Point::new(x, y);
            let none = std::iter::empty::<PositionedGlyph>();
            self.list
                .text_run(run.font_id, run.size_px, ink, at, f.w, none, Some(*d));
        }
        let end = self.runs(info, text, f, x, y, ink, lines.first().copied());
        if f.ellipsis {
            let dots = self.texts.shape(info, false, "\u{2026}", self.fonts);
            let mut x = end;
            for r in dots.iter() {
                self.list.shaped_run(r, Point::new(x, y), ink, None);
                x += r.advance;
            }
        }
    }

    /// The color for see-through text in front of a background that is cut
    /// into its shape (`background-clip: text`).
    fn behind(&self, id: u32) -> Option<Color> {
        let mut p = self.t.b(id).parent;
        for _ in 0..4 {
            if p == NONE {
                break;
            }
            let st = self.st(p);
            if st.visual.background_clip.contains(&BackgroundBox::Text) {
                return average(st);
            }
            p = self.t.b(p).parent;
        }
        None
    }

    /// Draws runs in visual order and returns where they end.
    #[allow(clippy::too_many_arguments)]
    fn runs(
        &mut self,
        info: u32,
        text: &str,
        f: &Frag,
        x: f32,
        y: f32,
        c: Color,
        d: Option<Decoration>,
    ) -> f32 {
        if !f.rtl {
            return self.line_of_words(info, text, f.h, Point::new(x, y), c, d);
        }
        let runs = self.texts.shape(info, true, text, self.fonts);
        let mut x = x;
        let n = runs.len();
        for i in 0..n {
            let r = &runs[n - 1 - i];
            if f.h == 0.0 {
                self.list.shaped_run(r, Point::new(x, y), c, d);
                x += r.advance;
                continue;
            }
            // Justified: every space gets a share of the free room.
            let space =
                |g: &lean_paint::Glyph| text.as_bytes().get(g.cluster as usize) == Some(&b' ');
            let count = r.glyphs.iter().filter(|g| space(g)).count();
            let width = r.advance + f.h * count as f32;
            let mut pen = 0.0;
            let glyphs = r.glyphs.iter().map(|g| {
                let out = PositionedGlyph {
                    x: pen + g.x_offset,
                    y: g.y_offset,
                    id: g.id,
                };
                pen += g.x_advance + if space(g) { f.h } else { 0.0 };
                out
            });
            self.list
                .text_run(r.font_id, r.size_px, c, Point::new(x, y), width, glyphs, d);
            x += width;
        }
        x
    }

    /// Draws left-to-right text from the same pieces it was measured in (see
    /// `words.rs`), with `extra` room at every space.
    fn line_of_words(
        &mut self,
        info: u32,
        text: &str,
        extra: f32,
        at: Point,
        c: Color,
        d: Option<Decoration>,
    ) -> f32 {
        let mut glyphs = std::mem::take(&mut self.glyphs);
        glyphs.clear();
        // Start of the run that is being collected, and the end of the text.
        let (mut from, mut pen) = (0.0f32, 0.0f32);
        let mut font: Option<(lean_paint::FontId, f32)> = None;
        let mut before = None;
        let mut rest = text;
        while !rest.is_empty() {
            let word = match rest.find(' ') {
                Some(0) => {
                    rest = &rest[1..];
                    pen += self
                        .texts
                        .gap(info, before, rest.chars().next(), self.fonts)
                        + extra;
                    before = Some(' ');
                    if font.is_none() && d.is_some() {
                        let r = self.texts.shape(info, false, " ", self.fonts);
                        font = r.first().map(|r| (r.font_id, r.size_px));
                    }
                    continue;
                }
                n => &rest[..n.unwrap_or(rest.len())],
            };
            rest = &rest[word.len()..];
            before = word.chars().next_back();
            for r in self.texts.shape(info, false, word, self.fonts).iter() {
                let new = (r.font_id, r.size_px);
                if let Some((id, size)) = font.filter(|f| *f != new) {
                    let origin = Point::new(at.x + from, at.y);
                    self.list
                        .text_run(id, size, c, origin, pen - from, glyphs.drain(..), d);
                    from = pen;
                }
                font = Some(new);
                for g in &r.glyphs {
                    glyphs.push(PositionedGlyph {
                        x: pen - from + g.x_offset,
                        y: g.y_offset,
                        id: g.id,
                    });
                    pen += g.x_advance;
                }
            }
        }
        if let Some((id, size)) = font {
            let origin = Point::new(at.x + from, at.y);
            self.list
                .text_run(id, size, c, origin, pen - from, glyphs.drain(..), d);
        }
        self.glyphs = glyphs;
        at.x + pen
    }

    /// One line of text in a style's color.
    pub fn plain_text(&mut self, style: u32, text: &str, at: Point) -> f32 {
        let st = &self.r.styles[style as usize];
        let ink = color(lean_style::Color::Current, st);
        let info = self.texts.index(style, &self.r.styles, self.fonts);
        let runs = self.texts.shape(info, false, text, self.fonts);
        let mut x = at.x;
        for r in runs.iter() {
            self.list
                .shaped_run(r, Point::new(x, at.y.round()), ink, None);
            x += r.advance;
        }
        x - at.x
    }

    // ----- list markers -----

    fn marker(&mut self, id: u32, x: f32, y: f32) {
        let t = self.t;
        let st = self.st(id);
        let Ok(i) = t.markers.binary_search_by_key(&id, |m| m.id) else {
            return;
        };
        if st.text.visibility != Visibility::Visible {
            return;
        }
        let m = t.markers[i];
        let b = *t.b(id);
        let rtl = st.text.direction == lean_style::Direction::Rtl;
        let base = (y + m.baseline).round();
        let font = self.font(b.style);
        let ink = color(lean_style::Color::Current, st);
        // Shapes are a third of an em wide and half an em from the text.
        let d = (font.size * 0.35).round().max(3.0);
        let gap = font.size * 0.5;
        let beside = |w: f32, gap: f32| if rtl { x + b.w + gap } else { x - gap - w };
        let shape = Rect::new(
            beside(d, gap).round(),
            (base - font.x_height / 2.0 - d / 2.0).round(),
            d,
            d,
        );
        let round = lean_paint::CornerRadii::uniform(d / 2.0);
        match m.kind {
            MarkerKind::Disc => self.list.fill_rounded_rect(shape, round, ink),
            MarkerKind::Square => self.list.fill_rect(shape, ink),
            MarkerKind::Circle => {
                let side = lean_paint::BorderSide::new(1.0, ink, LineStyle::Solid);
                self.list.border(lean_paint::Border {
                    rect: shape,
                    radii: round,
                    sides: [side; 4],
                });
            }
            MarkerKind::Text(a, n) => {
                let Some(text) = t.text.get(a as usize..(a + n) as usize) else {
                    return;
                };
                let info = self.texts.index(b.style, &self.r.styles, self.fonts);
                let runs = self.texts.shape(info, false, text, self.fonts);
                let w: f32 = runs.iter().map(|r| r.advance).sum();
                let gap = if rtl { 4.0 } else { 0.0 };
                self.plain_text(b.style, text, Point::new(beside(w, gap), base));
            }
            MarkerKind::Image(image, w, h) => {
                let r = Rect::new(beside(w, 7.0), base - h, w, h);
                self.list.image(image, r, None, Sampling::default());
            }
        }
    }
}

fn decoration(st: &ComputedStyle, dim: &dyn Fn(Color) -> Color) -> Decoration {
    let d = &st.rare;
    let mut lines = DecorationLines::NONE;
    for (on, line) in [
        (d.text_decoration_line.underline, DecorationLines::UNDERLINE),
        (d.text_decoration_line.overline, DecorationLines::OVERLINE),
        (
            d.text_decoration_line.line_through,
            DecorationLines::LINE_THROUGH,
        ),
    ] {
        if on {
            lines = lines | line;
        }
    }
    Decoration {
        lines,
        color: dim(color(d.text_decoration_color, st)),
        style: match d.text_decoration_style {
            TextDecorationStyle::Solid => LineStyle::Solid,
            TextDecorationStyle::Double => LineStyle::Double,
            TextDecorationStyle::Dotted => LineStyle::Dotted,
            TextDecorationStyle::Dashed => LineStyle::Dashed,
            TextDecorationStyle::Wavy => LineStyle::Wavy,
        },
        thickness: d.text_decoration_thickness,
    }
}
