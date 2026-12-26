//! What far frames would like of the user: to keep the screen on, and to know where he is.
//!
//! A process says so for a frame. Whether the document in that may ask is what the browser
//! knows of it: all around it have to let it, see `lean_shell::security`. The user is asked in
//! the name of the page. Each wish has a number of its own here; the answer goes to the
//! document that has asked, or to nobody if that is gone.

use lean_ipc::act::Act;
use lean_ipc::far_frame::Word;
use lean_shell::security::{Documents, PermissionAsk, WantsPermission};
use lean_shell::session::Update;

use super::Far;

/// From here on numbers are for far frames. A page that uses them is not heard.
const FAR: u32 = 1 << 31;
/// Most that wait at once, or last.
const MOST: usize = 64;

struct Asked {
    own: u32,
    /// The frame, its document, and the number there.
    by: (u32, u32, u32),
    /// The screen stays on until there is an answer.
    lasts: bool,
}

#[derive(Default)]
pub(super) struct Asks {
    all: Vec<Asked>,
    last: u32,
}

/// Whether a number is that of a far frame.
pub(in crate::page::remote) fn is_far(number: u32) -> bool {
    number >= FAR
}

impl Far {
    /// The document in a frame wants something. What the window is to hear of that.
    pub(super) fn wish(&mut self, frame: u32, documents: &Documents, number: u32, ask: PermissionAsk) -> Option<Update> {
        let (room, document) = self.frames.get(&frame).map(|f| (f.room, f.document))?;
        let by = (frame, document, number);
        let origin = self.home.first().asks_as(&ask);
        if ask == PermissionAsk::StayAwake(false) {
            let held = self.asks.all.iter().position(|a| a.lasts && a.by == by)?;
            let number = self.asks.all.remove(held).own;
            return Some(wanted(number, origin, ask));
        }
        let lasts = ask == PermissionAsk::StayAwake(true);
        let may = (lasts || ask == PermissionAsk::Place)
            && origin.is_some()
            && self.asks.all.len() < MOST
            && documents.get_in(room, document).is_some_and(|judge| judge.asks_as(&ask).is_some());
        if !may {
            self.say_to(frame, Word::Act(0, Act::Permission { number, answer: None }));
            return None;
        }
        self.asks.last = (self.asks.last + 1) % FAR;
        let own = FAR | self.asks.last;
        self.asks.all.push(Asked { own, by, lasts });
        Some(wanted(own, origin, ask))
    }

    /// Passes an answer on if it is for a far frame. Returns whether it is.
    pub(in crate::page::remote) fn answer_wish(&mut self, number: u32, answer: &Option<String>) -> bool {
        if !is_far(number) {
            return false;
        }
        let at = self.asks.all.iter().position(|a| a.own == number);
        if let Some(asked) = at.map(|at| self.asks.all.remove(at)).filter(|a| self.is_asking(a)) {
            let (frame, _, number) = asked.by;
            self.say_to(frame, Word::Act(0, Act::Permission { number, answer: answer.clone() }));
        }
        true
    }

    fn is_asking(&self, asked: &Asked) -> bool {
        self.frames.get(&asked.by.0).is_some_and(|f| f.open && f.document == asked.by.1)
    }

    /// Forgets what documents have asked for that are gone.
    pub(super) fn follow_asks(&mut self) {
        if self.asks.all.iter().all(|a| self.is_asking(a)) {
            return;
        }
        let all = std::mem::take(&mut self.asks.all);
        let (stay, gone): (Vec<Asked>, Vec<Asked>) = all.into_iter().partition(|a| self.is_asking(a));
        self.asks.all = stay;
        for asked in gone.into_iter().filter(|a| a.lasts) {
            let ask = PermissionAsk::StayAwake(false);
            self.out.push(wanted(asked.own, self.home.first().asks_as(&ask), ask));
        }
    }
}

fn wanted(number: u32, origin: Option<String>, ask: PermissionAsk) -> Update {
    Update::Permission(Box::new(WantsPermission { number, origin: origin.unwrap_or_default(), ask }))
}
