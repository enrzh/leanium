//! Fonts for the text in SVG images.
//!
//! Images are drawn on threads that cannot use a [`FontContext`]. So the
//! document is read once where there is one, and the answers to all questions
//! for fonts are kept with the image.

use crate::fonts::{FontBytes, FontContext, FontFamily, FontId, FontRequest, Inner};
use crate::svg::{parse, tree, with_stack};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use usvg::{Font, FontData, FontKey, FontResolver, FontStretch, FontStyle};

/// Text of one document, in bytes. The time to lay it out grows faster.
const MAX_TEXT: usize = 1 << 16;

/// The fonts that a document has asked for.
#[derive(Default)]
pub(crate) struct SvgFonts {
    chosen: HashMap<Font, FontId>,
    fallbacks: HashMap<(char, Font), FontId>,
    files: HashMap<FontId, (FontBytes, u32)>,
}

impl PartialEq for SvgFonts {
    fn eq(&self, other: &Self) -> bool {
        // A number stands for one font for good.
        self.chosen == other.chosen
            && self.fallbacks == other.fallbacks
            && self.files.len() == other.files.len()
    }
}

impl SvgFonts {
    /// `None` if a document has no text.
    pub fn find(file: &[u8], fonts: &FontContext) -> Option<Self> {
        let text = std::str::from_utf8(file).ok()?;
        if !text.contains("text") {
            return None;
        }
        let doc = parse(text)?;
        let is_text = |n: &usvg::roxmltree::Node| n.tag_name().name() == "text";
        let mut bytes = 0;
        for node in doc.descendants().filter(is_text) {
            let letters = node.descendants().filter(|n| n.is_text());
            bytes += letters
                .filter_map(|n| n.text())
                .map(str::len)
                .sum::<usize>();
            if bytes > MAX_TEXT {
                return None;
            }
        }
        if bytes == 0 {
            return None;
        }
        let mut inner = fonts.inner.borrow_mut();
        let finder = Finder(Mutex::new((&mut *inner, Self::default())));
        with_stack(text, || tree(&doc, &finder).map(drop))?;
        let found = finder
            .0
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .1;
        (!found.chosen.is_empty()).then_some(found)
    }
}

fn key(id: FontId) -> FontKey {
    FontKey(u64::from(id.0))
}

impl FontResolver for SvgFonts {
    fn select_font(&self, font: &Font) -> Option<FontKey> {
        self.chosen.get(font).copied().map(key)
    }

    fn select_fallback(&self, c: char, font: &Font, _: &[FontKey]) -> Option<FontKey> {
        self.fallbacks.get(&(c, font.clone())).copied().map(key)
    }

    fn load(&self, key: FontKey) -> Option<FontData> {
        let (data, index) = self.files.get(&FontId(key.0 as u32))?;
        Some(FontData {
            data: data.clone(),
            index: *index,
        })
    }
}

/// Looks fonts up and notes them.
struct Finder<'a>(Mutex<(&'a mut Inner, SvgFonts)>);

fn request(font: &Font) -> FontRequest {
    use usvg::FontFamily as F;
    let families = font.families().iter().map(|f| match f {
        F::Serif => FontFamily::from_css("serif"),
        F::SansSerif => FontFamily::from_css("sans-serif"),
        F::Cursive => FontFamily::from_css("cursive"),
        F::Fantasy => FontFamily::from_css("fantasy"),
        F::Monospace => FontFamily::from_css("monospace"),
        F::Named(name) => FontFamily::from_css(name),
    });
    let width = match font.stretch() {
        FontStretch::UltraCondensed => 0.5,
        FontStretch::ExtraCondensed => 0.625,
        FontStretch::Condensed => 0.75,
        FontStretch::SemiCondensed => 0.875,
        FontStretch::Normal => 1.0,
        FontStretch::SemiExpanded => 1.125,
        FontStretch::Expanded => 1.25,
        FontStretch::ExtraExpanded => 1.5,
        FontStretch::UltraExpanded => 2.0,
    };
    FontRequest::new(families.collect::<Vec<_>>())
        .with_width(width)
        .with_weight(font.weight())
        .with_italic(font.style() != FontStyle::Normal)
}

impl FontResolver for Finder<'_> {
    fn select_font(&self, font: &Font) -> Option<FontKey> {
        let (fonts, found) = &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let id = fonts.with_stack(&request(font), |fonts, stack| fonts.primary(stack))?;
        found.chosen.insert(font.clone(), id);
        Some(key(id))
    }

    fn select_fallback(&self, c: char, font: &Font, _: &[FontKey]) -> Option<FontKey> {
        let (fonts, found) = &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let id = fonts.with_stack(&request(font), |fonts, stack| {
            fonts.font_for_cluster(stack, c.encode_utf8(&mut [0; 4]))
        })?;
        found.fallbacks.insert((c, font.clone()), id);
        Some(key(id))
    }

    fn load(&self, key: FontKey) -> Option<FontData> {
        let (fonts, found) = &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let id = FontId(key.0 as u32);
        let (data, index, _) = fonts.data(id)?;
        found.files.insert(id, (data.clone(), index));
        Some(FontData { data, index })
    }
}
