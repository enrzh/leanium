//! What was typed into a field, so that it can be taken back. Only what differs is kept, not
//! the whole text each time. Script can put another value there at any time: a step that does
//! not fit what is there any more ends the list.

use std::ops::Range;

use lean_dom::NodeId;

use super::edit::TextEdit;

/// Steps, and bytes in them, that a field remembers.
const MOST_STEPS: usize = 200;
const MOST_BYTES: usize = 256 << 10;
/// Fields that keep their steps after the focus has left them.
const MOST_FIELDS: usize = 8;

/// `new` has taken the place of `old`.
#[derive(Clone, Debug, PartialEq)]
struct Step {
    at: usize,
    old: String,
    new: String,
    /// What was selected before.
    selected: Range<usize>,
    kind: String,
}

/// The steps of one field.
#[derive(Debug, Default)]
pub(super) struct History {
    done: Vec<Step>,
    undone: Vec<Step>,
    bytes: usize,
    /// What comes next is a step of its own.
    paused: bool,
}

/// The part that differs: where it starts, and where it ends in each.
fn difference(old: &str, new: &str) -> (usize, usize, usize) {
    let same = |a: &(char, char)| a.0 == a.1;
    let start: usize = old.chars().zip(new.chars()).take_while(same).map(|c| c.0.len_utf8()).sum();
    let rest = old[start..].chars().rev().zip(new[start..].chars().rev());
    let end: usize = rest.take_while(same).map(|c| c.0.len_utf8()).sum();
    (start, old.len() - end, new.len() - end)
}

impl History {
    /// Remembers a change of the text from `old` to `new`, by its `inputType`.
    pub fn note(&mut self, kind: &str, old: &TextEdit, new: &TextEdit) {
        let (at, from, to) = difference(old.text(), new.text());
        let (was, is) = (&old.text()[at..from], &new.text()[at..to]);
        self.undone.clear();
        let joins = !std::mem::take(&mut self.paused);
        if let Some(last) = self.done.last_mut().filter(|l| joins && l.kind == kind) {
            let before = self.bytes;
            let size = last.old.len() + last.new.len();
            let joined = match kind {
                "insertText" if was.is_empty() && at == last.at + last.new.len() => {
                    last.new.push_str(is);
                    true
                }
                "deleteContentBackward" if is.is_empty() && last.new.is_empty() && from == last.at => {
                    last.old.insert_str(0, was);
                    last.at = at;
                    true
                }
                "deleteContentForward" if is.is_empty() && last.new.is_empty() && at == last.at => {
                    last.old.push_str(was);
                    true
                }
                // An input method puts the same word there again and again. Script can have put
                // something else there in between.
                "insertCompositionText" if at >= last.at && last.new.get(at - last.at..from - last.at) == Some(was) => {
                    last.new.replace_range(at - last.at..from - last.at, is);
                    true
                }
                _ => false,
            };
            if joined {
                self.bytes = before - size + last.old.len() + last.new.len();
                return self.shrink();
            }
        }
        self.bytes += was.len() + is.len();
        self.done.push(Step { at, old: was.into(), new: is.into(), selected: old.selection(), kind: kind.into() });
        self.shrink();
    }

    /// Script has put `new` in the place of `old` in the name of the user: always a step of its
    /// own.
    pub fn put(&mut self, kind: &str, at: usize, old: &str, new: &str) {
        self.undone.clear();
        self.bytes += old.len() + new.len();
        self.done.push(Step { at, old: old.into(), new: new.into(), selected: at..at + old.len(), kind: kind.into() });
        self.paused = true;
        self.shrink();
    }

    fn shrink(&mut self) {
        let mut gone = 0;
        while self.done.len() - gone > MOST_STEPS || self.bytes > MOST_BYTES && gone < self.done.len() {
            self.bytes -= self.done[gone].old.len() + self.done[gone].new.len();
            gone += 1;
        }
        self.done.drain(..gone);
    }

    /// What is typed next is a step of its own.
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// The text before the last step, or after the last one that was taken back. Nothing has
    /// changed here until [`turned`](Self::turned).
    pub fn turn(&mut self, redo: bool, text: &TextEdit) -> Option<TextEdit> {
        let step = if redo { self.undone.last() } else { self.done.last() }?;
        let (there, instead) = if redo { (&step.old, &step.new) } else { (&step.new, &step.old) };
        let range = step.at..step.at + there.len();
        if text.text().get(range.clone()) != Some(there.as_str()) {
            *self = History::default();
            return None;
        }
        let mut out = text.clone();
        out.replace(range, instead, None);
        if !redo {
            out.select(step.selected.start, step.selected.end);
        }
        Some(out)
    }

    /// That is the text now.
    pub fn turned(&mut self, redo: bool) {
        let (from, to) = if redo { (&mut self.undone, &mut self.done) } else { (&mut self.done, &mut self.undone) };
        let step = from.pop();
        if let Some(step) = step {
            let size = step.old.len() + step.new.len();
            self.bytes = if redo { self.bytes + size } else { self.bytes.saturating_sub(size) };
            to.push(step);
        }
        self.paused = true;
    }

    fn is_empty(&self) -> bool {
        self.done.is_empty() && self.undone.is_empty()
    }
}

/// The steps of fields without the focus, those left last at the end.
#[derive(Debug, Default)]
pub(super) struct Left(Vec<(NodeId, History)>);

impl Left {
    /// The focus leaves a field.
    pub fn keep(&mut self, node: NodeId, mut history: History) {
        if history.is_empty() {
            return;
        }
        history.pause();
        if self.0.len() >= MOST_FIELDS {
            self.0.remove(0);
        }
        self.0.push((node, history));
    }

    /// Forgets the steps of some fields.
    pub fn forget(&mut self, which: impl Fn(NodeId) -> bool) {
        self.0.retain(|k| !which(k.0));
    }

    /// It comes to a field.
    pub fn take(&mut self, node: NodeId) -> History {
        let at = self.0.iter().position(|k| k.0 == node);
        at.map(|i| self.0.remove(i).1).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(h: &mut History, e: &mut TextEdit, kind: &str, f: impl FnOnce(&mut TextEdit)) {
        let old = e.clone();
        f(e);
        h.note(kind, &old, e);
    }

    fn turn(h: &mut History, e: &mut TextEdit, redo: bool) -> bool {
        let Some(new) = h.turn(redo, e) else { return false };
        *e = new;
        h.turned(redo);
        true
    }

    #[test]
    fn steps_go_back_and_forth() {
        let (mut h, mut e) = (History::default(), TextEdit::multiline());
        for c in ["g", "r", "ü", "n"] {
            change(&mut h, &mut e, "insertText", |e| e.insert(c));
        }
        change(&mut h, &mut e, "insertLineBreak", |e| e.insert("\n"));
        change(&mut h, &mut e, "insertText", |e| e.insert("x"));
        e.select(0, 3);
        change(&mut h, &mut e, "insertFromPaste", |e| e.insert("ab"));
        assert_eq!(e.text(), "abün\nx");
        let mut seen = Vec::new();
        while turn(&mut h, &mut e, false) {
            seen.push((e.text().to_owned(), e.selection()));
        }
        let text = |i: usize| seen[i].0.as_str();
        assert_eq!((text(1), text(2), text(3), seen.len()), ("grün\n", "grün", "", 4));
        while turn(&mut h, &mut e, true) {}
        assert_eq!(e.text(), "abün\nx");
        // Something new ends what could come back.
        assert!(turn(&mut h, &mut e, false));
        change(&mut h, &mut e, "insertText", |e| e.insert("!"));
        assert!(!turn(&mut h, &mut e, true));
    }

    #[test]
    fn what_script_does_for_the_user_is_a_step() {
        let (mut h, mut e) = (History::default(), TextEdit::multiline());
        change(&mut h, &mut e, "insertText", |e| e.insert("grün"));
        e.sync("**grün**");
        h.put("insertText", 0, "grün", "**grün**");
        change(&mut h, &mut e, "insertText", |e| e.insert("!"));
        assert!(e.text().contains('!') && turn(&mut h, &mut e, false) && e.text() == "**grün**");
        assert!(turn(&mut h, &mut e, false) && e.text() == "grün" && e.selection() == (0..5));
        assert!(turn(&mut h, &mut e, true) && e.text() == "**grün**");
        assert!(turn(&mut h, &mut e, false) && turn(&mut h, &mut e, false) && e.text().is_empty());
    }

    #[test]
    fn deleting_and_input_methods_are_one_step() {
        let (mut h, mut e) = (History::default(), TextEdit::default());
        e.set("one two");
        for _ in 0..3 {
            change(&mut h, &mut e, "deleteContentBackward", |e| e.delete(super::super::edit::Motion::Left));
        }
        assert!(e.text() == "one " && turn(&mut h, &mut e, false) && e.text() == "one two");
        let mut range = 7..7;
        for word in ["n", "ni", "你"] {
            change(&mut h, &mut e, "insertCompositionText", |e| range = e.replace(range.clone(), word, None));
        }
        assert!(e.text() == "one two你" && turn(&mut h, &mut e, false) && e.text() == "one two");
        assert!(turn(&mut h, &mut e, true) && e.text() == "one two你");
    }

    #[test]
    fn script_may_change_the_word_of_an_input_method() {
        for (before, first, script, second) in [("abc", "´", "abc-", "é"), ("", "１", "1", "１２")] {
            let (mut h, mut e) = (History::default(), TextEdit::default());
            e.set(before);
            let mut range = before.len()..before.len();
            change(&mut h, &mut e, "insertCompositionText", |e| range = e.replace(range.clone(), first, None));
            e.sync(script);
            let end = script.len();
            change(&mut h, &mut e, "insertCompositionText", |e| range = e.replace(before.len()..end, second, None));
            assert_eq!(h.done.len(), 2);
            assert!(turn(&mut h, &mut e, false) && e.text() == script, "{:?}", e.text());
            // What was there before it is gone, so that is where it ends.
            assert!(!turn(&mut h, &mut e, false) && e.text() == script);
        }
    }

    #[test]
    fn another_value_ends_it_and_much_is_forgotten() {
        let (mut h, mut e) = (History::default(), TextEdit::default());
        change(&mut h, &mut e, "insertText", |e| e.insert("hello"));
        e.sync("bye");
        assert!(!turn(&mut h, &mut e, false) && h.is_empty() && e.text() == "bye");
        let long = "a".repeat(MOST_BYTES / 3);
        for _ in 0..5 {
            change(&mut h, &mut e, "insertFromPaste", |e| e.insert(&long));
        }
        assert!(h.done.len() == 3 && h.bytes <= MOST_BYTES);
        for i in 0..2 * MOST_STEPS {
            h.pause();
            change(&mut h, &mut e, "insertText", |e| e.insert(if i % 2 == 0 { "x" } else { "y" }));
        }
        assert_eq!(h.done.len(), MOST_STEPS);
        let mut left = Left::default();
        for i in 1..=MOST_FIELDS + 1 {
            let mut one = History::default();
            change(&mut one, &mut e, "insertText", |e| e.insert("z"));
            left.keep(NodeId::from_index(i).unwrap(), one);
        }
        assert!(left.take(NodeId::from_index(1).unwrap()).is_empty() && !left.take(NodeId::from_index(2).unwrap()).is_empty());
    }
}
