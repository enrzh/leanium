//! Notifications of extensions, drawn as cards at the lower end of the page. Where their parts are
//! is said here too, so that a click means what is seen.

use super::*;

/// The width of a card, and the room at its edges.
pub(crate) const CARD: f32 = 320.0;
const EDGE: f32 = 12.0;
/// From the upper edge to the text, and the height of a line of that.
const HEAD: f32 = 46.0;
const LINE: f32 = 17.0;
const FOOT: f32 = 10.0;
const PRESS: f32 = 26.0;
/// Most lines of the text.
const LINES: usize = 4;

/// What of a card is meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardPart {
    /// All that is no button.
    Body,
    Button(usize),
    Close,
}

/// What is on one.
pub(crate) struct CardView<'a> {
    pub source: &'a str,
    pub title: &'a str,
    pub lines: &'a [String],
    pub buttons: &'a [String],
}

pub(crate) fn card_height(lines: usize, buttons: usize) -> f32 {
    HEAD + lines as f32 * LINE + if buttons > 0 { PRESS + 8.0 } else { 0.0 } + FOOT
}

/// Where a part is on a card.
pub(crate) fn card_rect(part: CardPart, lines: usize, buttons: usize) -> Rect {
    let height = card_height(lines, buttons);
    let count = buttons.max(1) as f32;
    let width = (CARD - 2.0 * EDGE - 8.0 * (count - 1.0)) / count;
    match part {
        CardPart::Body => Rect::new(0.0, 0.0, CARD - 34.0, HEAD + lines as f32 * LINE),
        CardPart::Button(i) => Rect::new(EDGE + i as f32 * (width + 8.0), height - FOOT - PRESS, width, PRESS),
        CardPart::Close => Rect::new(CARD - 32.0, 6.0, 24.0, 24.0),
    }
}

/// What is at a point of a card.
pub(crate) fn card_part(lines: usize, buttons: usize, x: f32, y: f32) -> CardPart {
    let is_in = |part: &CardPart| {
        let r = card_rect(*part, lines, buttons);
        x >= r.x && y >= r.y && x < r.right() && y < r.y + r.height
    };
    (0..buttons).map(CardPart::Button).chain([CardPart::Close]).find(is_in).unwrap_or(CardPart::Body)
}

impl Toolbar {
    /// The text of a card in lines.
    pub(crate) fn card_lines(&self, text: &str) -> Vec<String> {
        let room = CARD - 2.0 * EDGE;
        let mut lines = if text.is_empty() { Vec::new() } else { self.wrapped(text, room) };
        if lines.len() > LINES {
            lines.truncate(LINES);
            if let Some(last) = lines.last_mut() {
                *last = self.start_of(&format!("{last} \u{2026}"), room);
            }
        }
        lines
    }

    /// Draws one. Returns the pixels and their size.
    pub(crate) fn card(&self, v: &CardView, scale: f32) -> (PageVec<u32>, (u32, u32)) {
        let c = self.colors;
        let (lines, buttons) = (v.lines.len(), v.buttons.len());
        let height = card_height(lines, buttons);
        let mut l = DisplayList::new();
        l.fill_rounded_rect(Rect::new(0.0, 0.0, CARD, height), CornerRadii::uniform(8.0), c.edge);
        l.fill_rounded_rect(Rect::new(1.0, 1.0, CARD - 2.0, height - 2.0), CornerRadii::uniform(7.0), c.surface);
        let room = CARD - EDGE - 40.0;
        self.text(&mut l, &self.start_of(v.source, room), 11.0, EDGE, 15.0, c.faint);
        self.text(&mut l, &self.start_of(v.title, room), TEXT, EDGE, 33.0, c.ink);
        for (i, line) in v.lines.iter().enumerate() {
            self.text(&mut l, line, TEXT, EDGE, HEAD + (i as f32 + 0.5) * LINE, c.ink);
        }
        for (i, label) in v.buttons.iter().enumerate() {
            let r = card_rect(CardPart::Button(i), lines, buttons);
            l.fill_rounded_rect(r, CornerRadii::uniform(13.0), c.field);
            self.centered(&mut l, &self.start_of(label, r.width - 16.0), 12.0, r, c.ink);
        }
        self.centered(&mut l, "\u{d7}", 16.0, card_rect(CardPart::Close, lines, buttons), c.ink);
        self.picture(&l, CARD, height, scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_means_what_is_seen() {
        for (lines, buttons) in [(0, 0), (1, 1), (4, 2)] {
            let all = (0..buttons).map(CardPart::Button).chain([CardPart::Close, CardPart::Body]);
            for part in all {
                let r = card_rect(part, lines, buttons);
                assert_eq!(card_part(lines, buttons, r.x + r.width / 2.0, r.y + r.height / 2.0), part, "{lines} {buttons}");
                assert!(r.x >= 0.0 && r.right() <= CARD && r.y + r.height <= card_height(lines, buttons));
            }
        }
        assert_eq!(card_part(1, 2, 159.0, card_height(1, 2) - 1.0), CardPart::Body);
    }

    #[test]
    fn long_text_ends_somewhere() {
        let t = Toolbar::new();
        assert!(t.card_lines("").is_empty());
        assert_eq!(t.card_lines("one two").len(), 1);
        let long = t.card_lines(&"word ".repeat(500));
        assert!(long.len() == LINES && long[LINES - 1].ends_with('\u{2026}'), "{long:?}");
        let (pixels, (w, h)) = t.card(&CardView { source: "s", title: "t", lines: &long, buttons: &["Yes".into()] }, 2.0);
        assert!(w == 640 && pixels.len() == w as usize * h as usize);
    }
}
