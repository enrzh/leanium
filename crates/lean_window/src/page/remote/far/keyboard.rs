//! Which far frame has the keyboard, and whose a key is that was typed before the last
//! press or Tab has been dealt with.
//!
//! Where a press goes is decided in the processes, one after the other: the page has to
//! look what is at that point, then the frame may have another one there. What is typed
//! meanwhile was meant for the place that was pressed, and may be a password. So the
//! browser keeps it until each process on the way has said under the number of the press
//! that it has passed it on or kept it, see `lean_ipc::far_frame`. A process counts only
//! while the press is with it. If nobody says so in time, or the frame goes away, the keys
//! are lost: no other document gets them.

use std::time::Instant;

/// A press or a Tab key that is on its way.
struct Aim {
    number: u64,
    /// The process that has it: that of a frame, or of the page.
    at: Option<u32>,
    since: Instant,
    /// It takes too long, so nothing waits for it any more.
    late: bool,
    /// No frame was there, so it is for the page unless script gives it away.
    beside: bool,
}

/// Who gets a key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Whose {
    Page,
    Frame(u32),
    Nobody,
}

#[derive(Default)]
pub(super) struct Keyboard {
    /// The frame that has it, else the page.
    focus: Option<u32>,
    aim: Option<Aim>,
    /// Keys up to this number were typed before it was known where the last press had
    /// gone. They go there, whatever script has done with the focus since.
    early: Option<(u64, Option<u32>)>,
    /// Those up to this one nobody gets.
    lost: u64,
    /// Since the last press, script has taken the keyboard out of this frame.
    taken: Option<u32>,
}

impl Keyboard {
    pub fn focus(&self) -> Option<u32> {
        self.focus
    }

    /// Something was sent to the process of the frame `at`, or of the page, that may take
    /// the keyboard elsewhere.
    pub fn sent(&mut self, number: u64, at: Option<u32>, since: Instant) {
        (self.aim, self.early, self.taken) = (Some(Aim { number, at, since, late: false, beside: false }), None, None);
    }

    /// The user has pressed in a page without frames.
    pub fn alone(&mut self) {
        (self.aim, self.early, self.taken) = (None, None, None);
    }

    /// The user has pressed where no frame is, and none had the keyboard. Script may answer
    /// that with giving it to one.
    pub fn beside(&mut self, number: u64, since: Instant) {
        self.sent(number, None, since);
        self.aim = self.aim.take().map(|a| Aim { beside: true, ..a });
    }

    /// Since when keys wait.
    pub fn waits(&self) -> Option<Instant> {
        self.aim.as_ref().filter(|a| !a.late).map(|a| a.since)
    }

    /// Nothing waits any more. The last command so far is `last`.
    pub fn give_up(&mut self, last: u64) {
        if self.aim.as_ref().is_some_and(|a| a.beside && a.at.is_none()) {
            // Only the page can have been meant.
            return self.settle(None, last);
        }
        if let Some(aim) = &mut self.aim {
            aim.late = true;
            self.lost = self.lost.max(last);
        }
    }

    /// Whether the process of that frame, or of the page, has the input of this number.
    pub fn is_at(&self, number: u64, at: Option<u32>) -> bool {
        self.aim.as_ref().is_some_and(|a| a.number == number && a.at == at)
    }

    /// It is with another process now.
    pub fn goes(&mut self, to: Option<u32>) {
        if let Some(aim) = &mut self.aim {
            aim.at = to;
        }
    }

    /// It has arrived.
    pub fn settle(&mut self, to: Option<u32>, last: u64) {
        (self.aim, self.focus, self.early) = (None, to, Some((last, to)));
    }

    /// The same, but not at the document that was there then: that gets no keys.
    pub fn miss(&mut self, to: Option<u32>, last: u64) {
        self.settle(to, last);
        self.lost = self.lost.max(last);
    }

    /// Script or Tab has moved the keyboard.
    pub fn enter(&mut self, to: Option<u32>) {
        self.focus = to;
    }

    /// Script has taken it out of a frame. `to` is what is around that.
    pub fn take_out(&mut self, from: u32, to: Option<u32>) {
        (self.focus, self.taken) = (to, Some(from));
    }

    /// Whether script in `by` may give it to the frame `to`, which is there: `by` has to have
    /// it, and not out of another frame. While a press is on its way, that decides.
    pub fn may_give(&self, to: u32, by: Option<u32>) -> bool {
        self.aim.is_none() && self.focus == by && self.may_have(to)
    }

    /// Not if script has just taken it out of another one.
    pub fn may_have(&self, to: u32) -> bool {
        self.taken.is_none_or(|t| t == to)
    }

    /// The documents of these frames are gone. What was typed for them so far is lost, the
    /// rest goes to `to`.
    pub fn leave(&mut self, gone: &[u32], to: Option<u32>, last: u64) {
        let is_gone = |n: Option<u32>| n.is_some_and(|n| gone.contains(&n));
        if let Some((up_to, _)) = self.early.take_if(|e| is_gone(e.1)) {
            self.lost = self.lost.max(up_to);
        }
        if self.aim.as_ref().is_some_and(|a| is_gone(a.at)) {
            self.miss(to, last);
        } else if is_gone(self.focus) {
            self.focus = to;
            // Else they are not for that frame.
            if self.aim.is_none() {
                self.lost = self.lost.max(last);
            }
        }
    }

    pub fn whose(&self, number: u64) -> Whose {
        if number <= self.lost || self.aim.is_some() {
            return Whose::Nobody;
        }
        let to = self.early.filter(|e| number <= e.0).map_or(self.focus, |e| e.1);
        to.map_or(Whose::Page, Whose::Frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beside_the_frames_nothing_is_lost() {
        let mut k = Keyboard::default();
        k.beside(5, Instant::now());
        assert!(k.waits().is_some() && k.whose(6) == Whose::Nobody);
        k.give_up(6);
        assert!(k.waits().is_none() && k.whose(6) == Whose::Page && k.whose(7) == Whose::Page);
        // Script has given it to a frame, and that takes too long.
        k.beside(8, Instant::now());
        assert!(k.is_at(8, None));
        k.goes(Some(1));
        k.give_up(9);
        assert!(k.whose(9) == Whose::Nobody);
    }

    fn pressed(number: u64) -> Keyboard {
        let mut k = Keyboard::default();
        k.sent(number, None, Instant::now());
        k
    }

    #[test]
    fn a_key_goes_where_the_press_before_it_went() {
        let mut k = pressed(5);
        assert!(k.waits().is_some() && k.whose(6) == Whose::Nobody);
        // Only who has it can say something, and only about this one.
        assert!(k.is_at(5, None) && !k.is_at(4, None) && !k.is_at(5, Some(1)));
        k.goes(Some(1));
        assert!(!k.is_at(5, None) && k.is_at(5, Some(1)) && k.whose(6) == Whose::Nobody);
        k.settle(Some(2), 7);
        assert!(k.waits().is_none());
        // Script takes the keyboard away: not what was typed before that.
        k.enter(None);
        assert_eq!((k.whose(6), k.whose(7), k.whose(8)), (Whose::Frame(2), Whose::Frame(2), Whose::Page));
    }

    #[test]
    fn keys_that_waited_too_long_are_lost() {
        let mut k = pressed(5);
        k.give_up(8);
        assert!(k.waits().is_none() && k.whose(8) == Whose::Nobody && k.whose(9) == Whose::Nobody);
        // The answer comes after all.
        k.settle(Some(1), 10);
        assert_eq!((k.whose(8), k.whose(9), k.whose(11)), (Whose::Nobody, Whose::Frame(1), Whose::Frame(1)));
        // Without a press nothing is given up.
        k.give_up(20);
        assert_eq!(k.whose(11), Whose::Frame(1));
    }

    #[test]
    fn script_gives_only_what_its_document_has() {
        let mut k = Keyboard::default();
        // The page has it from the beginning; what is in a frame does not.
        assert!(k.may_give(1, None) && !k.may_give(3, Some(1)));
        k.enter(Some(1));
        assert!(k.may_give(3, Some(1)) && !k.may_give(2, None));
        // The user types into the first frame. The page takes the keyboard back, but the
        // second one does not get it; the first one may again.
        k.take_out(1, None);
        assert!(!k.may_give(2, None) && k.may_give(1, None));
        assert!(!k.may_have(2) && k.may_have(1));
        // While a press is on its way nothing is decided by script,
        k.sent(5, None, Instant::now());
        assert!(!k.may_give(2, None) && !k.may_give(1, None));
        // and after it the page may.
        k.settle(None, 6);
        assert!(k.may_give(2, None));
        k.enter(Some(2));
        // What was typed before is not for that frame.
        assert_eq!((k.whose(6), k.whose(7)), (Whose::Page, Whose::Frame(2)));
    }

    #[test]
    fn nobody_gets_the_keys_of_a_frame_that_is_gone() {
        // It had the press,
        let mut k = pressed(5);
        k.goes(Some(2));
        k.leave(&[1, 2], None, 7);
        assert_eq!((k.whose(7), k.whose(8)), (Whose::Nobody, Whose::Page));
        // or the keyboard,
        let mut k = pressed(5);
        k.settle(Some(2), 7);
        k.leave(&[2], Some(1), 9);
        assert_eq!((k.whose(6), k.whose(9), k.whose(10)), (Whose::Nobody, Whose::Nobody, Whose::Frame(1)));
        // or only what was typed first.
        let mut k = pressed(5);
        k.settle(Some(2), 7);
        k.enter(None);
        k.leave(&[2], None, 9);
        assert_eq!((k.whose(7), k.whose(8)), (Whose::Nobody, Whose::Page));
        // A press that is with the page may be for another one.
        let mut k = pressed(5);
        k.enter(Some(2));
        k.leave(&[2], None, 7);
        assert!(k.waits().is_some());
        k.settle(Some(3), 7);
        assert_eq!(k.whose(6), Whose::Frame(3));
    }
}
