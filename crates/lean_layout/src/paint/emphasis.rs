//! Paint one emphasis mark per visible shaping cluster.

use super::*;
use lean_style::{EmphasisMark as Mark, EmphasisStyle};

fn symbol(style: &EmphasisStyle) -> Option<char> {
    Some(match style {
        EmphasisStyle::None => return None,
        EmphasisStyle::Text(text) => return text.chars().next(),
        EmphasisStyle::Mark(mark, open) => {
            let pair = match mark {
                Mark::Dot => ['•', '◦'],
                Mark::Circle => ['●', '○'],
                Mark::DoubleCircle => ['◉', '◎'],
                Mark::Triangle => ['▲', '△'],
                Mark::Sesame => ['﹅', '﹆'],
            };
            pair[usize::from(*open)]
        }
    })
}

impl Painter<'_> {
    pub(super) fn emphasis(
        &mut self,
        info: u32,
        text: &str,
        f: &Frag,
        at: Point,
        style: &ComputedStyle,
        ink: Color,
    ) {
        let fine = style.fine();
        let Some(ch) = symbol(&fine.text_emphasis_style) else {
            return;
        };
        let font = self.texts.of(info);
        if ink.a == 0 || font.size <= 0.0 {
            return;
        }
        let marks = self.fonts.shape(
            ch.encode_utf8(&mut [0; 4]),
            self.texts.request(&font),
            font.size / 2.0,
        );
        let width: f32 = marks.iter().map(|r| r.advance).sum();
        let Some(mark) = marks.first() else { return };
        let pos = fine.text_emphasis_position;
        let below = if font.letters == Letters::Along {
            pos.under
        } else {
            pos.left
        };
        let y = if below {
            at.y + font.descent + mark.ascent
        } else {
            at.y - font.ascent - mark.descent
        };
        let runs = self.texts.shape(info, f.rtl, text, self.fonts);
        let mut x = at.x;
        let mut remaining = 8192;
        for i in 0..runs.len() {
            let run = &runs[if f.rtl { runs.len() - 1 - i } else { i }];
            for cluster in run.glyphs.chunk_by(|a, b| a.cluster == b.cluster) {
                let Some(g) = cluster.first() else { continue };
                let advance: f32 = cluster.iter().map(|g| g.x_advance).sum();
                let c = text
                    .get(g.cluster as usize..)
                    .and_then(|s| s.chars().next());
                if advance > 0.0
                    && c.is_some_and(|c| {
                        !c.is_whitespace()
                            && !c.is_control()
                            && !matches!(c, '\u{ad}' | '\u{200b}' | '\u{feff}')
                    })
                {
                    if remaining == 0 {
                        return;
                    }
                    remaining -= 1;
                    let mut left = x + (advance - width) / 2.0;
                    for mark in &marks {
                        self.list.shaped_run(mark, Point::new(left, y), ink, None);
                        left += mark.advance;
                    }
                }
                x += advance + if c == Some(' ') { f.h } else { 0.0 };
            }
        }
    }
}
