//! Words that are written wrong, in the field of the page in front that the user edits.
//!
//! The page says which words there are and where ([`Words`]), and the checker is asked
//! here. What it finds is drawn here, above the page, and stays here: neither the page nor
//! its process learns of it, except for a word that the user takes from the menu.

use std::ops::Range;
use std::rc::Rc;

use lean_ipc::access::{Word, Words};
use lean_shell::session::Command;

use super::{Browser, Shown};
use crate::page::PageId;
use crate::tiles::PxRect;
use crate::ui;

/// What finds words that are written wrong. Texts go nowhere else.
#[derive(Clone)]
pub struct Checker {
    /// The bytes of the wrong words of a text, in order.
    pub wrong: Rc<dyn Fn(&str) -> Vec<Range<usize>>>,
    /// What may be meant by a word.
    pub guesses: Rc<dyn Fn(&str) -> Vec<String>>,
}

impl Checker {
    /// The one of the system. For the main thread.
    pub fn of_system() -> Option<Checker> {
        #[cfg(target_os = "macos")]
        {
            let system = Rc::new(lean_sys::SpellChecker::of_system()?);
            let same = system.clone();
            Some(Checker { wrong: Rc::new(move |text| system.wrong(text)), guesses: Rc::new(move |word| same.guesses(word)) })
        }
        #[cfg(not(target_os = "macos"))]
        None
    }
}

/// A wrong word and where it is in the page.
struct Mark {
    text: String,
    word: Word,
}

#[derive(Default)]
pub(super) struct State {
    checker: Option<Checker>,
    /// The page that was told to send its words.
    told: Option<PageId>,
    marks: Vec<Mark>,
    fixed: bool,
    /// The text that was checked last, as the same one comes again when it moves.
    checked: (String, Vec<Range<usize>>),
}

/// Those of the words that are, or are in, something wrong.
fn marked(words: Words, wrong: &[Range<usize>]) -> Vec<Mark> {
    let mut out = Vec::new();
    for word in words.words {
        let (from, to) = (word.from as usize, word.to as usize);
        // Both are in order.
        let next = wrong.partition_point(|r| r.end <= from);
        let is_wrong = wrong.get(next).is_some_and(|r| r.start < to);
        if let Some(text) = words.text.get(from..to).filter(|_| is_wrong) {
            out.push(Mark { text: text.to_owned(), word });
        }
    }
    out
}

impl Browser {
    /// Words are checked with this from now on.
    pub fn set_checker(&mut self, checker: Option<Checker>) {
        self.spelling = State { checker, ..State::default() };
        self.dirty = true;
    }

    /// The wrong words that are marked, for tests.
    pub fn misspelled(&self) -> Vec<&str> {
        self.spelling.marks.iter().map(|m| m.text.as_str()).collect()
    }

    /// Tells the page in front that its words are wanted.
    pub(super) fn tend_spelling(&mut self) {
        let front = self.shown().map(|s| s.page.id);
        if self.spelling.checker.is_none() || front == self.spelling.told {
            return;
        }
        self.spelling.told = front;
        self.spelling.marks.clear();
        self.dirty = true;
        if let Some(s) = self.shown() {
            s.page.send(Command::Spell(true));
        }
    }

    /// A page tells the words of its field, or that they hold no more.
    pub(super) fn heed_words(&mut self, page: PageId, words: Option<Words>) {
        if self.spelling.told != Some(page) {
            return;
        }
        let state = &mut self.spelling;
        let marks = match (words, &state.checker) {
            (Some(words), Some(checker)) => {
                state.fixed = words.fixed;
                if state.checked.0 != words.text {
                    state.checked = (words.text.clone(), (checker.wrong)(&words.text));
                }
                marked(words, &state.checked.1)
            }
            _ => Vec::new(),
        };
        self.dirty |= !marks.is_empty() || !self.spelling.marks.is_empty();
        self.spelling.marks = marks;
    }

    /// What may be meant by the wrong word at a point of the window (CSS px). Not if
    /// something else is `selected`, in whose place it would come.
    pub(super) fn guesses_there(&self, page: PageId, at: (f32, f32), selected: &str) -> Vec<String> {
        let (dx, dy) = self.shown().filter(|_| !self.spelling.fixed).map_or((0.0, 0.0), |s| s.scroll.offset());
        let enlarged = self.enlarged();
        let (x, y) = (at.0 / enlarged + dx, (at.1 - ui::HEIGHT) / enlarged + dy);
        let State { checker: Some(checker), told, marks, .. } = &self.spelling else { return Vec::new() };
        let hit = |m: &&Mark| m.word.areas.iter().any(|a| (a[0]..=a[0] + a[2]).contains(&x) && (a[1]..=a[1] + a[3]).contains(&y));
        let word = marks.iter().find(hit).filter(|m| *told == Some(page) && (selected.is_empty() || selected == m.text));
        word.map(|m| (checker.guesses)(&m.text)).unwrap_or_default()
    }
}

/// Lines below the wrong words of a page that is scrolled by `scroll` device pixels, in
/// premultiplied colours.
pub(super) fn lines(state: &State, s: &Shown, area: PxRect, scroll: (i32, i32), scale: f32, mut rect: impl FnMut(PxRect, u32)) {
    if state.told != Some(s.page.id) {
        return;
    }
    let (dx, dy) = if state.fixed { (0, 0) } else { scroll };
    let px = |v: f32| (v * scale).clamp(-1e8, 1e8).round() as i32;
    let thick = (1.5 * scale).round().max(1.0) as i32;
    for a in state.marks.iter().flat_map(|m| &m.word.areas) {
        let (left, right, bottom) = (px(a[0]), px(a[0] + a[2]), px(a[1] + a[3]));
        rect(PxRect::new(area.x + left - dx, area.y + bottom - thick - dy, right - left, thick), 0xffd9_3025);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_words_are_marked() {
        let word = |from, to| Word { from, to, areas: vec![[0.0; 4]] };
        let words = Words { text: "a wrod is wrnog".into(), words: vec![word(0, 1), word(2, 6), word(7, 9), word(10, 15)], fixed: false };
        let found: Vec<String> = marked(words, &[2..6, 10..15]).into_iter().map(|m| m.text).collect();
        assert_eq!(found, ["wrod", "wrnog"]);
        // Places of a page that does not say the truth.
        let words = Words { text: "ab".into(), words: vec![word(1, 9), word(5, 2)], fixed: false };
        assert!(marked(words, &[0..2]).is_empty());
    }
}
