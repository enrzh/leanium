//! Editing text: a caret, a selection, and how they move.

/// Text with a caret and a selection. Offsets are byte offsets on character
/// boundaries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextEdit {
    text: String,
    caret: usize,
    anchor: usize,
    /// Line breaks are kept.
    multiline: bool,
}

/// A caret movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// One character left.
    Left,
    /// One character right.
    Right,
    /// To the start of the word on the left.
    WordLeft,
    /// To the end of the word on the right.
    WordRight,
    /// To the start of the line.
    Start,
    /// To the end of the line.
    End,
    /// To the same column of the line above, or to the start of the text.
    Up,
    /// To the same column of the line below, or to the end of the text.
    Down,
    /// To the start of the text.
    Top,
    /// To the end of the text.
    Bottom,
}

/// The closest character boundary at or before an offset.
fn boundary(text: &str, offset: usize) -> usize {
    let mut at = offset.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

impl TextEdit {
    /// An editor for text with several lines.
    pub fn multiline() -> Self {
        TextEdit { multiline: true, ..TextEdit::default() }
    }

    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Caret position.
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// The selected range, start before end; empty if nothing is selected.
    pub fn selection(&self) -> std::ops::Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    fn clean(&self, text: &str) -> String {
        let keep = |c: &char| !c.is_control() || (self.multiline && matches!(c, '\n' | '\t'));
        text.chars().filter(keep).collect()
    }

    /// Replaces everything and puts the caret at the end.
    pub fn set(&mut self, text: &str) {
        self.text = self.clean(text);
        self.caret = self.text.len();
        self.anchor = self.caret;
    }

    /// The text was changed by someone else. Caret and selection stay where
    /// they are if there still is text.
    pub fn sync(&mut self, text: &str) {
        if self.text != text {
            text.clone_into(&mut self.text);
            self.caret = boundary(text, self.caret);
            self.anchor = boundary(text, self.anchor);
        }
    }

    /// Selects all text.
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// The selected text.
    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Types or pastes text over the selection. Control characters (line
    /// breaks too in a single line) are left out.
    pub fn insert(&mut self, text: &str) {
        let clean = self.clean(text);
        let sel = self.selection();
        self.text.replace_range(sel.clone(), &clean);
        self.caret = sel.start + clean.len();
        self.anchor = self.caret;
    }

    /// Puts text in place of a range, for an input method. Returns the range
    /// that it has now. The caret is `caret` bytes into it, or at its end.
    pub fn replace(&mut self, range: std::ops::Range<usize>, text: &str, caret: Option<usize>) -> std::ops::Range<usize> {
        let start = boundary(&self.text, range.start);
        let end = boundary(&self.text, range.end).max(start);
        let clean = self.clean(text);
        self.text.replace_range(start..end, &clean);
        self.caret = start + caret.map_or(clean.len(), |c| boundary(&clean, c));
        self.anchor = self.caret;
        start..start + clean.len()
    }

    /// Where a motion leads from the caret.
    fn target(&self, motion: Motion) -> usize {
        let (before, after) = self.text.split_at(self.caret);
        let word = |c: char| c.is_alphanumeric();
        let start = before.rfind('\n').map_or(0, |i| i + 1);
        let end = self.caret + after.find('\n').unwrap_or(after.len());
        let column = before[start..].chars().count();
        // The offset of the column in a line.
        let at = |from: usize, to: usize| {
            let line = &self.text[from..to];
            from + line.char_indices().nth(column).map_or(line.len(), |(i, _)| i)
        };
        match motion {
            Motion::Left => before.char_indices().next_back().map_or(0, |(i, _)| i),
            Motion::Right => self.caret + after.chars().next().map_or(0, char::len_utf8),
            Motion::Start => start,
            Motion::End => end,
            Motion::Top => 0,
            Motion::Bottom => self.text.len(),
            Motion::Up if start == 0 => 0,
            Motion::Up => at(self.text[..start - 1].rfind('\n').map_or(0, |i| i + 1), start - 1),
            Motion::Down if end == self.text.len() => end,
            Motion::Down => {
                let next = end + 1;
                at(next, self.text[next..].find('\n').map_or(self.text.len(), |i| next + i))
            }
            Motion::WordLeft => before.trim_end_matches(|c| !word(c)).trim_end_matches(word).len(),
            Motion::WordRight => {
                let rest = after.trim_start_matches(|c| !word(c));
                self.text.len() - rest.trim_start_matches(word).len()
            }
        }
    }

    /// Moves the caret; `extend` keeps the other end of the selection.
    pub fn move_caret(&mut self, motion: Motion, extend: bool) {
        let sel = self.selection();
        self.caret = match motion {
            // Without shift, an arrow first collapses the selection.
            Motion::Left if !extend && !sel.is_empty() => sel.start,
            Motion::Right if !extend && !sel.is_empty() => sel.end,
            _ => self.target(motion),
        };
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Deletes the selection, or else what `motion` moves over.
    pub fn delete(&mut self, motion: Motion) {
        if self.selection().is_empty() {
            self.caret = self.target(motion);
        }
        self.insert("");
    }

    /// Puts the caret at an offset (rounded down to a character boundary).
    pub fn place(&mut self, offset: usize, extend: bool) {
        self.caret = boundary(&self.text, offset);
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Selects a range.
    pub fn select(&mut self, start: usize, end: usize) {
        self.place(start, false);
        self.place(end, true);
    }

    /// Selects the word around the caret.
    pub fn select_word(&mut self) {
        let word = |c: char| c.is_alphanumeric();
        let (before, after) = self.text.split_at(self.caret);
        let start = before.trim_end_matches(word).len();
        let end = self.text.len() - after.trim_start_matches(word).len();
        self.select(start, end);
    }
}

/// A byte offset as script counts it, in UTF-16 units.
pub(crate) fn to_utf16(text: &str, offset: usize) -> usize {
    text[..boundary(text, offset)].chars().map(char::len_utf16).sum()
}

/// The byte offset of a position in UTF-16 units.
pub(crate) fn from_utf16(text: &str, units: usize) -> usize {
    let mut left = units;
    for (i, c) in text.char_indices() {
        if left < c.len_utf16() {
            return i;
        }
        left -= c.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        let mut e = TextEdit::multiline();
        e.insert("one\ntwo three\r\nx");
        assert_eq!(e.text(), "one\ntwo three\nx");
        e.move_caret(Motion::Up, false);
        assert_eq!(e.caret(), 5);
        e.move_caret(Motion::End, true);
        assert_eq!(e.selected(), "wo three");
        e.move_caret(Motion::Up, false);
        assert_eq!(e.caret(), 3);
        e.move_caret(Motion::Up, false);
        assert_eq!(e.caret(), 0);
        e.move_caret(Motion::Bottom, false);
        e.move_caret(Motion::Down, false);
        assert_eq!(e.caret(), e.text().len());
        e.move_caret(Motion::Start, false);
        e.delete(Motion::Left);
        assert_eq!(e.text(), "one\ntwo threex");
        let mut single = TextEdit::default();
        single.insert("a\nb\tc");
        assert_eq!(single.text(), "abc");
    }

    #[test]
    fn words_and_changes_from_outside() {
        let mut e = TextEdit::default();
        e.set("hello wide world");
        e.place(8, false);
        e.select_word();
        assert_eq!(e.selected(), "wide");
        e.sync("grüß");
        assert_eq!((e.selection(), e.caret()), (6..6, 6));
        e.place(3, false);
        assert_eq!(e.caret(), 2, "not inside of ü");
    }

    #[test]
    fn utf16_offsets() {
        let t = "aü😀b";
        assert_eq!(to_utf16(t, t.len()), 5);
        assert_eq!(from_utf16(t, 4), 7);
        assert_eq!(from_utf16(t, 3), 3, "inside the pair");
        assert_eq!(from_utf16(t, 99), t.len());
    }
}

impl TextEdit {
    /// Anchor and caret in Unicode scalars, as used by the accessibility runs.
    pub fn access_selection(&self) -> [u32; 2] {
        [self.anchor, self.caret].map(|i| self.text[..i].chars().count() as u32)
    }

    /// Keep the direction. Ignore positions outside this value.
    pub fn access_select(&mut self, anchor: u32, caret: u32) {
        let at = |i| self.text.char_indices().map(|(i, _)| i).chain(Some(self.text.len())).nth(i as usize);
        if let (Some(a), Some(b)) = (at(anchor), at(caret)) {
            self.select(a, b);
        }
    }
}
