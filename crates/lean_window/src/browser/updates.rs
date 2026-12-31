//! What the window has of updates: the question whether to look for them, a notice when one is
//! ready, and the restart. The rest is in `crate::updates`.

use std::sync::Arc;
use std::time::Instant;

use super::asks::{has_settled, Which, PATIENCE};
use super::{Browser, House};
use crate::ui;
use crate::updates::{self, Updates};

impl Browser {
    fn updates(&self) -> Option<Arc<Updates>> {
        Updates::of(self.home_profile())
    }

    pub(super) fn tend_updates(&mut self) {
        let Some(updates) = self.updates() else { return };
        updates.tend(&self.shared.home().client, &self.waker);
        if self.in_front && !self.is_private() {
            if let Some(to) = updates.news() {
                self.tell(format!("Leanium {to} is ready, and comes with the next start"));
            } else if updates.has_run_out() {
                self.tell("Leanium cannot learn of newer versions: the list of them is out of date".into());
            }
        }
    }

    /// Whether the user is to be asked, once no page asks for anything.
    pub(super) fn asks_for_updates(&self) -> bool {
        // A script answers no questions that no page has asked.
        self.options.windows && self.in_front && !self.is_private() && self.updates().is_some_and(|u| u.wants_answer(self.home_profile()))
    }

    /// The question for the bar.
    pub(super) fn updates_state(&self) -> ui::WishState {
        ui::WishState { german: false, origin: "Leanium".into(), wants: " wants to look for updates once a day".into(), short: ": look for updates?".into() }
    }

    /// When it lapses.
    pub(super) fn updates_at(&self) -> Option<Instant> {
        self.update_question.until
    }

    /// Notes since when the question is in sight, and lets it lapse.
    pub(super) fn tend_updates_question(&mut self, seen: Option<Which>, now: Instant) {
        let is_seen = seen == Some(Which::Updates);
        if self.update_question.since.is_some() != is_seen {
            self.update_question.show(is_seen, PATIENCE, now);
            self.toolbar_dirty = true;
        }
        if is_seen && self.update_question.until.is_some_and(|until| now >= until) {
            self.answer_updates(false);
        }
    }

    /// The primary button went down on the question.
    pub(super) fn press_updates(&mut self, width: f32, x: f32, now: Instant) {
        if !self.update_question.since.is_some_and(|s| has_settled(s, now)) {
            self.update_question.since = Some(now);
        } else if let Some(allowed) = ui::wish_answer_at(width, x) {
            self.answer_updates(allowed);
        }
    }

    fn answer_updates(&mut self, allowed: bool) {
        if let Some(updates) = self.updates() {
            updates.switch(self.home_profile(), allowed);
        }
        self.update_question = updates::Question::default();
        self.toolbar_dirty = true;
        // The other windows ask no more, and somebody looks.
        (self.waker)();
    }

    /// Takes a part of a form of `about:settings`. False if it is about something else.
    pub(super) fn change_updates(&mut self, key: &str, value: &str) -> bool {
        let Some(updates) = self.updates() else { return false };
        let done = if key == "updates" && matches!(value, "on" | "off") {
            self.setting_notice(updates.switch(self.home_profile(), value == "on"));
            true
        } else {
            updates.change(self.home_profile(), key, value)
        };
        if done {
            (self.waker)();
        }
        done
    }
}

impl House {
    /// Whether the user wants the program to end, and to be there again as the new version. Says
    /// so once.
    pub fn takes_restart(&self) -> bool {
        Updates::of(self.shared.home().client.profile()).is_some_and(|u| u.takes_restart())
    }

    /// The program ends for that: all tabs come back.
    pub fn comes_again(&self) {
        updates::come_again(self.shared.home().client.profile());
    }
}
