//! `alert`, `confirm` and `prompt`: the way from a script, which waits, to
//! whoever shows the dialog, and back.
//!
//! The thread of the page blocks in [`Dialogs::ask`] until another one answers
//! with [`Dialogs::answer`], or ends the page with [`Dialogs::close`]. Without
//! anyone to show dialogs, which is the default, nothing waits.

use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

pub use lean_js::DialogKind;

use crate::security::Origin;

/// Most characters of a message.
const MESSAGE: usize = 4000;
/// Most characters of the text of a prompt, as it is offered and as it is given.
const TEXT: usize = 2000;

/// What a page wants to know from the user.
#[derive(Clone, Debug)]
pub struct Question {
    /// To answer it.
    pub number: u32,
    /// What kind of dialog.
    pub kind: DialogKind,
    /// The words of the page.
    pub message: String,
    /// What a prompt offers as answer.
    pub default: String,
    /// Who asks.
    pub origin: String,
    /// The page has asked before: the user can have no more of it.
    pub again: bool,
    /// It is whether the page may be left, in the browser's words.
    pub leaves: bool,
    /// In a page process: the number by which the browser knows the document that
    /// asks, `None` if it knows none that may speak for that.
    pub document: Option<u32>,
}

/// What the user says.
#[derive(Clone, Debug, Default)]
pub struct Answer {
    /// OK, not cancel.
    pub accept: bool,
    /// What a prompt was given.
    pub text: String,
    /// No more dialogs of this page.
    pub stop: bool,
}

#[derive(Default)]
struct State {
    closed: bool,
    stopped: bool,
    /// Somebody waits for an answer. Another thread that asks waits for that.
    open: bool,
    /// Questions so far; the number of the open one.
    asked: u32,
    answer: Option<Answer>,
}

struct Gate {
    state: Mutex<State>,
    wake: Condvar,
    show: Box<dyn Fn(Question) + Send + Sync>,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The dialogs of one page and its frames. The default has nobody to ask.
#[derive(Clone, Default)]
pub struct Dialogs(Option<Arc<Gate>>);

impl fmt::Debug for Dialogs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Dialogs" } else { "no Dialogs" })
    }
}

impl Dialogs {
    /// `show` is told of each question, on the thread of the page. It must not
    /// wait; the answer comes with [`answer`](Self::answer).
    pub fn new(show: impl Fn(Question) + Send + Sync + 'static) -> Dialogs {
        Dialogs(Some(Arc::new(Gate { state: Mutex::default(), wake: Condvar::new(), show: Box::new(show) })))
    }

    /// Answers a question; nothing happens if it is not open any more.
    pub fn answer(&self, number: u32, answer: Answer) {
        let Some(gate) = &self.0 else { return };
        let mut state = gate.lock();
        if state.asked == number {
            state.stopped |= answer.stop;
            state.answer = Some(answer);
            gate.wake.notify_all();
        }
    }

    /// The page ends: whatever waits, or would, is dismissed.
    pub fn close(&self) {
        let Some(gate) = &self.0 else { return };
        gate.lock().closed = true;
        gate.wake.notify_all();
    }

    pub(crate) fn can_ask(&self) -> bool {
        self.0.is_some()
    }

    /// Whether a question would reach the user: [`ask`](Self::ask) says `None`
    /// also where nobody was asked.
    pub(crate) fn would_ask(&self) -> bool {
        self.0.as_ref().is_some_and(|gate| {
            let state = gate.lock();
            !state.closed && !state.stopped
        })
    }

    /// Asks the user whether to leave a page that minds, in the browser's own
    /// words. `site` is who asks, see [`Judge::site`](crate::security::Judge::site).
    /// Waits for the answer; true if nobody can be asked.
    pub fn confirm_leave(&self, site: String) -> bool {
        let question = "Leave this page? Changes that you have made may not be saved.";
        self.wait(DialogKind::Confirm, question, "", (site, None), true).is_none_or(|a| a.accept)
    }

    /// Asks what a page in another process wants to know, and waits. Dismissed,
    /// with `stop`, if nobody can be asked any more.
    pub fn relay(&self, kind: DialogKind, message: &str, default: &str, site: String) -> Answer {
        self.wait(kind, message, default, (site, None), false).unwrap_or(Answer { stop: true, ..Answer::default() })
    }

    /// Waits for the answer. The text if it was accepted. `by` is who asks, and
    /// [`Question::document`].
    pub(crate) fn ask(&self, kind: DialogKind, message: &str, default: &str, by: (String, Option<u32>)) -> Option<String> {
        self.wait(kind, message, default, by, false).filter(|a| a.accept).map(|a| a.text)
    }

    /// `None` if nobody could be asked, or the page has ended meanwhile.
    fn wait(&self, kind: DialogKind, message: &str, default: &str, (origin, document): (String, Option<u32>), leaves: bool) -> Option<Answer> {
        let gate = self.0.as_ref()?;
        let question = {
            let mut state = gate.lock();
            while state.open && !state.closed {
                state = gate.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.closed || state.stopped {
                return None;
            }
            state.open = true;
            state.asked = state.asked.wrapping_add(1);
            state.answer = None;
            Question {
                number: state.asked,
                kind,
                message: message.chars().take(MESSAGE).collect(),
                default: default.chars().take(TEXT).collect(),
                origin,
                again: state.asked > 1,
                leaves,
                document,
            }
        };
        (gate.show)(question);
        let mut state = gate.lock();
        let answer = loop {
            if state.closed {
                return None;
            }
            if let Some(answer) = state.answer.take() {
                break answer;
            }
            state = gate.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        };
        state.open = false;
        gate.wake.notify_all();
        Some(Answer { text: answer.text.chars().take(TEXT).collect(), ..answer })
    }
}

/// How a dialog names who asks.
pub(crate) fn named(origin: &Origin) -> String {
    match origin {
        Origin::Tuple { scheme, host, port } => match (scheme.as_str(), *port) {
            ("http", 80) | ("https", 443) => host.clone(),
            _ => format!("{host}:{port}"),
        },
        Origin::Opaque(_) => "This page".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn script_waits_for_the_answer() {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let dialogs = Dialogs::new(move |q| {
            let _ = tx.lock().map(|t| t.send(q));
        });
        let theirs = dialogs.clone();
        let asks = std::thread::spawn(move || {
            let ask = || theirs.ask(DialogKind::Prompt, "name?", "x", ("a.test".into(), None));
            [ask(), ask(), ask(), ask()]
        });
        let first = rx.recv().unwrap();
        assert!(!first.again && first.default == "x");
        dialogs.answer(first.number, Answer { accept: true, text: "y".into(), stop: false });
        let second = rx.recv().unwrap();
        assert!(second.again);
        // An answer to the one before is none.
        dialogs.answer(first.number, Answer { accept: true, ..Answer::default() });
        dialogs.answer(second.number, Answer { stop: true, ..Answer::default() });
        assert_eq!(asks.join().unwrap(), [Some("y".to_owned()), None, None, None]);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn two_threads_ask_one_after_the_other() {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let dialogs = Dialogs::new(move |q| {
            let _ = tx.lock().map(|t| t.send(q));
        });
        let asks = [true, false].map(|leaves| {
            let theirs = dialogs.clone();
            std::thread::spawn(move || {
                if leaves {
                    return theirs.confirm_leave("a.test".into());
                }
                theirs.relay(DialogKind::Prompt, "?", "", "a.test".into()).text == "y"
            })
        });
        for _ in 0..2 {
            let q = rx.recv().unwrap();
            assert!(rx.recv_timeout(std::time::Duration::from_millis(50)).is_err(), "one at a time");
            dialogs.answer(q.number, Answer { accept: true, text: if q.leaves { "" } else { "y" }.into(), stop: false });
        }
        assert_eq!(asks.map(|a| a.join().unwrap()), [true, true]);
    }

    #[test]
    fn what_ends_does_not_wait() {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let dialogs = Dialogs::new(move |_| {
            let _ = tx.lock().map(|t| t.send(()));
        });
        let theirs = dialogs.clone();
        let asks = std::thread::spawn(move || theirs.ask(DialogKind::Confirm, "?", "", (String::new(), None)));
        rx.recv().unwrap();
        dialogs.close();
        assert_eq!(asks.join().unwrap(), None);
        assert!(!Dialogs::default().can_ask());
    }
}
