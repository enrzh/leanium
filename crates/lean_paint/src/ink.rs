//! What text really covers.

use std::collections::HashMap;

use crate::display_list::{DisplayList, TextRun};
use crate::fonts::{clean_size, FontContext, FontId, SharedFont};
use crate::geometry::{Point, Rect};

/// Outlines grow with the size, so each is looked at once, in this size.
const SIZE: f32 = 64.0;

/// A glyph around its origin: left, top, right and bottom.
#[derive(Clone, Copy)]
enum Reach {
    Nothing,
    Some([f32; 4]),
    /// A picture.
    Unknown,
}

/// Finds out what runs of text cover, from the outlines of their glyphs. The
/// bounds that lists are painted with are much larger, but cost nothing.
pub struct Ink<'a> {
    fonts: &'a FontContext,
    faces: HashMap<FontId, Option<SharedFont>>,
    glyphs: HashMap<(FontId, u16), Reach>,
}

impl<'a> Ink<'a> {
    /// The fonts are those of the lists.
    pub fn new(fonts: &'a FontContext) -> Self {
        Ink { fonts, faces: HashMap::new(), glyphs: HashMap::new() }
    }

    /// What a run and its decoration cover, in the coordinates of the list and
    /// without the pixels at the edges that are covered in part. Empty for
    /// spaces; `None` if it is not known.
    pub fn of(&mut self, list: &DisplayList, run: &TextRun) -> Option<Rect> {
        let scale = clean_size(run.size) / SIZE;
        let mut all: Option<Rect> = None;
        let mut add = |r: Rect| all = Some(all.map_or(r, |a| join(&a, &r)));
        for g in list.glyphs(run) {
            let [left, top, right, bottom] = match self.glyph(run.font, g.id) {
                Reach::Nothing => continue,
                Reach::Some(r) => r,
                Reach::Unknown => return None,
            };
            let (x, y) = (run.origin.x + g.x, run.origin.y + g.y);
            add(Rect::from_edges(x + left * scale, y + top * scale, x + right * scale, y + bottom * scale));
        }
        if list.decoration(run).is_some() {
            // Where the lines are does not matter that much.
            let Point { x, y } = run.origin;
            add(Rect::new(x, y - run.size * 2.0, run.width, run.size * 4.0));
        }
        let all = all.unwrap_or(Rect::new(run.origin.x, run.origin.y, 0.0, 0.0));
        [all.x, all.y, all.width, all.height].iter().all(|v| v.is_finite()).then_some(all)
    }

    /// Outline extent along the line relative to the glyph origin. A bitmap
    /// without outline data uses the full conservative drawing bounds.
    pub fn extent(&mut self, run: &crate::ShapedRun, id: u16) -> (f32, f32) {
        let scale = clean_size(run.size_px) / SIZE;
        match self.glyph(run.font_id, id) {
            Reach::Some([l, t, r, b]) => {
                let (a, z) = if run.upright { (t, b) } else { (l, r) };
                (a * scale, z * scale)
            }
            Reach::Nothing => (0.0, 0.0),
            Reach::Unknown => (-run.size_px * 2.0, run.size_px * 2.0),
        }
    }

    fn glyph(&mut self, font: FontId, id: u16) -> Reach {
        let Ink { fonts, faces, glyphs } = self;
        *glyphs.entry((font, id)).or_insert_with(|| {
            let Some(face) = faces.entry(font).or_insert_with(|| fonts.share(font)) else { return Reach::Unknown };
            if face.has_bitmap(id) {
                return Reach::Unknown;
            }
            match face.glyph_path(id, SIZE).map(|p| p.bounds()) {
                Some(b) => Reach::Some([b.left(), b.top(), b.right(), b.bottom()]),
                None => Reach::Nothing,
            }
        })
    }
}

fn join(a: &Rect, b: &Rect) -> Rect {
    Rect::from_edges(a.x.min(b.x), a.y.min(b.y), a.right().max(b.right()), a.bottom().max(b.bottom()))
}
