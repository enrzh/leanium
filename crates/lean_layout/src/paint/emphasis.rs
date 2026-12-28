//! Paint one emphasis mark per visible grapheme.

use super::*;
use lean_style::{EmphasisMark as Mark, EmphasisStyle};

fn symbol(style: &EmphasisStyle) -> Option<&str> {
    Some(match style {
        EmphasisStyle::None => return None,
        EmphasisStyle::Text(text) => {
            // A single cluster can contain arbitrarily many combining marks.
            let prefix = &text[..crate::build::cut(text, 132)];
            let (_, mark) = lean_paint::graphemes(prefix).next()?;
            return (mark.len() <= 128).then_some(mark);
        }
        EmphasisStyle::Mark(mark, open) => {
            let pair = match mark {
                Mark::Dot => ["•", "◦"],
                Mark::Circle => ["●", "○"],
                Mark::DoubleCircle => ["◉", "◎"],
                Mark::Triangle => ["▲", "△"],
                Mark::Sesame => ["﹅", "﹆"],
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
        let marks = self
            .fonts
            .shape(ch, self.texts.request(&font), font.size / 2.0);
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
            let mut clusters = run
                .glyphs
                .chunk_by(|a, b| a.cluster == b.cluster)
                .peekable();
            let mut previous = run.text_range.end;
            while let Some(cluster) = clusters.next() {
                let Some(g) = cluster.first() else { continue };
                let advance: f32 = cluster.iter().map(|g| g.x_advance).sum();
                let start = g.cluster as usize;
                let end = if run.is_rtl() {
                    std::mem::replace(&mut previous, start)
                } else {
                    clusters
                        .peek()
                        .and_then(|next| next.first())
                        .map_or(run.text_range.end, |n| n.cluster as usize)
                };
                let part = text.get(start..end).unwrap_or("");
                let count = lean_paint::graphemes(part).count();
                let step = advance / count.max(1) as f32;
                for (i, (_, letter)) in lean_paint::graphemes(part).enumerate() {
                    let Some(c) = letter.chars().next() else {
                        continue;
                    };
                    if advance <= 0.0
                        || c.is_whitespace()
                        || c.is_control()
                        || matches!(c, '\u{ad}' | '\u{200b}' | '\u{feff}')
                    {
                        continue;
                    }
                    if remaining == 0 {
                        return;
                    }
                    remaining -= 1;
                    let slot = if run.is_rtl() { count - 1 - i } else { i };
                    let mut left = x + slot as f32 * step + (step - width) / 2.0;
                    for mark in &marks {
                        self.list.shaped_run(mark, Point::new(left, y), ink, None);
                        left += mark.advance;
                    }
                }
                x += advance + if part.starts_with(' ') { f.h } else { 0.0 };
            }
        }
    }
}

#[test]
fn custom_mark_keeps_the_first_grapheme() {
    let style = EmphasisStyle::Text("a\u{301}b".into());
    assert_eq!(symbol(&style), Some("a\u{301}"));
}
