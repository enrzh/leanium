//! Words that are written wrong, in the field of the page in front that the user edits.
//!
//! The page says which words there are and where ([`Words`]), and the checker is asked
//! here. What it finds is drawn here, above the page, and stays here: neither the page nor
//! its process learns of it, except for a word that the user takes from the menu.
//!
//! The window never waits for the checker, and a page cannot keep it busy: there is one run
//! at a time, with [`REST`] from one to the next, and of what comes meanwhile only the last
//! counts.

use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::access::{Word, Words, MAX_CHECKED, MAX_WORD};
use lean_shell::session::Command;

use super::{Browser, Shown};
use crate::page::{PageId, Waker};
use crate::tiles::PxRect;
use crate::ui;

/// From the start of one run of the checker to that of the next.
const REST: Duration = Duration::from_millis(300);
/// A run that has not ended by then never will.
const LOST: Duration = Duration::from_secs(30);

/// Takes the bytes of the wrong words of a text, in order, on any thread.
pub type WhenChecked = Box<dyn FnOnce(Vec<Range<usize>>) + Send>;

/// What finds words that are written wrong. Texts go nowhere else.
#[derive(Clone)]
pub struct Checker {
    /// Looks for the wrong words of a text and tells them later, without keeping the caller.
    pub wrong: Rc<dyn Fn(&str, WhenChecked)>,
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
            Some(Checker { wrong: Rc::new(move |text, found| system.find_wrong(text, found)), guesses: Rc::new(move |word| same.guesses(word)) })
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

/// The checker at work.
struct Run {
    text: String,
    since: Instant,
    found: Arc<Mutex<Option<Vec<Range<usize>>>>>,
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
    run: Option<Run>,
    /// The last words of the page, until they are checked.
    waiting: Option<Words>,
    /// No run starts before.
    rest: Option<Instant>,
}

impl State {
    /// When there is something to do that nobody wakes the window for.
    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.waiting.as_ref()?;
        match &self.run {
            Some(run) => Some(run.since + LOST),
            None => self.rest,
        }
    }

    /// Takes what the checker has found, and has it look at what waits. Returns whether other
    /// words are marked now.
    fn go_on(&mut self, now: Instant, waker: &Waker) -> bool {
        if let Some(run) = &self.run {
            let found = run.found.lock().unwrap_or_else(|e| e.into_inner()).take();
            if found.is_none() && now < run.since + LOST {
                return false;
            }
            if let (Some(run), Some(found)) = (self.run.take(), found) {
                self.checked = (run.text, found);
            }
        }
        let Some(words) = self.waiting.take() else { return false };
        if words.text == self.checked.0 {
            self.marks = marked(words, &self.checked.1);
            return !self.marks.is_empty();
        }
        if let (Some(checker), true) = (&self.checker, self.rest.is_none_or(|t| t <= now)) {
            let (found, waker) = (Arc::new(Mutex::new(None)), waker.clone());
            self.run = Some(Run { text: words.text.clone(), since: now, found: found.clone() });
            self.rest = Some(now + REST);
            (checker.wrong)(&words.text, Box::new(move |all| {
                *found.lock().unwrap_or_else(|e| e.into_inner()) = Some(all);
                waker();
            }));
        }
        self.waiting = Some(words);
        false
    }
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

    /// Tells the page in front that its words are wanted, and goes on with them.
    pub(super) fn tend_spelling(&mut self, now: Instant) {
        self.dirty |= self.spelling.go_on(now, &self.waker);
        let front = self.shown().map(|s| s.page.id);
        if self.spelling.checker.is_none() || front == self.spelling.told {
            return;
        }
        self.spelling.told = front;
        self.spelling.marks.clear();
        self.spelling.waiting = None;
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
        self.dirty |= !state.marks.is_empty();
        state.marks.clear();
        // More than that is from none of our pages.
        state.waiting = words.filter(|w| w.text.len() <= MAX_CHECKED);
        if let Some(words) = &state.waiting {
            state.fixed = words.fixed;
        }
        // The rest comes with `tend_spelling`, after all that the page has sent.
    }

    /// What may be meant by the wrong word at a point of the window (CSS px). Not if
    /// something else is `selected`, in whose place it would come.
    pub(super) fn guesses_there(&self, page: PageId, at: (f32, f32), selected: &str) -> Vec<String> {
        let (dx, dy) = self.shown().filter(|_| !self.spelling.fixed).map_or((0.0, 0.0), |s| s.scroll.offset());
        let enlarged = self.enlarged();
        let (x, y) = self.look().to_page((at.0 / enlarged, (at.1 - self.top()) / enlarged));
        let (x, y) = (x + dx, y + dy);
        let State { checker: Some(checker), told, marks, .. } = &self.spelling else { return Vec::new() };
        let hit = |m: &&Mark| m.word.areas.iter().any(|a| (a[0]..=a[0] + a[2]).contains(&x) && (a[1]..=a[1] + a[3]).contains(&y));
        let word = marks.iter().find(hit).filter(|m| *told == Some(page) && m.text.len() <= MAX_WORD && (selected.is_empty() || selected == m.text));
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

    #[test]
    fn one_run_at_a_time_for_the_last_words() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked: Rc<std::cell::RefCell<Vec<(String, WhenChecked)>>> = Rc::default();
        let log = asked.clone();
        let wrong = move |text: &str, found: WhenChecked| log.borrow_mut().push((text.to_owned(), found));
        let checker = Checker { wrong: Rc::new(wrong), guesses: Rc::new(|_| Vec::new()) };
        let mut state = State { checker: Some(checker), ..State::default() };
        let woken = Arc::new(AtomicUsize::new(0));
        let count = woken.clone();
        let waker: Waker = Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let words = |i: usize| Words { text: format!("wrod {i}"), words: vec![Word { from: 0, to: 4, areas: vec![[0.0; 4]] }], fixed: false };
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // A page that sends without end.
        for i in 0..1000 {
            state.waiting = Some(words(i));
            assert!(!state.go_on(at(i as u64), &waker));
        }
        assert_eq!(asked.borrow().len(), 1);
        assert_eq!(state.wake_at(), Some(at(0) + LOST));
        let (text, found) = asked.borrow_mut().remove(0);
        assert_eq!(text, "wrod 0");
        std::thread::spawn(move || found(vec![0..4])).join().unwrap();
        assert_eq!(woken.load(Ordering::Relaxed), 1);
        // The answer is for other words, so the last ones follow and nothing is marked.
        assert!(!state.go_on(at(1000), &waker) && state.marks.is_empty());
        let (text, found) = asked.borrow_mut().remove(0);
        assert_eq!(text, "wrod 999");
        found(vec![0..4]);
        assert!(state.go_on(at(1001), &waker));
        assert_eq!((state.marks.len(), state.wake_at()), (1, None));
        // The same text elsewhere needs no other run, another one has to wait for its time.
        state.waiting = Some(words(999));
        assert!(state.go_on(at(1002), &waker) && asked.borrow().is_empty());
        state.waiting = Some(words(7));
        assert!(!state.go_on(at(1003), &waker) && asked.borrow().is_empty());
        assert_eq!(state.wake_at(), Some(at(1000) + REST));
        state.go_on(at(1300), &waker);
        assert_eq!(asked.borrow().len(), 1);
        // One without an answer does not end it for ever.
        state.go_on(at(1300) + LOST, &waker);
        assert_eq!(asked.borrow().len(), 2);
    }
}
