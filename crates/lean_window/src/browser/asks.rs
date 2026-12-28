//! The questions in the bar of the window: whether to save a password, and whether a page may
//! do something. One is in sight at a time, beside the address. The first one stays, the
//! other waits behind it, or lapses. A click answers only the one in sight, and only after
//! that has been there for a while.

use std::time::{Duration, Instant};

use super::{Browser, Tab};
use crate::ui::{self, Zone};

/// A question that nobody answers goes. It is the same for all, so that the one that ends
/// first has come first.
pub(super) const PATIENCE: Duration = Duration::from_secs(120);
/// What has just come up was not what the user wanted to click.
const SETTLES: Duration = Duration::from_millis(500);

/// Whether it has been in sight for long enough.
pub(super) fn has_settled(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= SETTLES
}

/// The question that is meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Which {
    Password,
    Address,
    Permission,
    /// Whether to open another program.
    Outside,
    /// Whether Leanium may look for updates. This one is of the window and not of a tab.
    Updates,
}

impl Tab {
    /// The question that is first, whether or not there is room for it.
    fn first_question(&self) -> Option<Which> {
        let page = self.shown.as_ref().map(|s| s.page.id);
        let password = self.question.as_ref().map(|q| (q.until, Which::Password));
        let wish = self.wish.as_ref().filter(|q| Some(q.page) == page).map(|q| (q.until, Which::Permission));
        let outside = self.outside.question.as_ref().filter(|q| Some(q.page) == page).map(|q| (q.until, Which::Outside));
        let address = self.addresses.front().map(|q| (q.until, Which::Address));
        password.into_iter().chain(address).chain(wish).chain(outside).min_by_key(|q| q.0).map(|q| q.1)
    }

    /// Since when a question is in sight.
    pub(super) fn since(&mut self, which: Which) -> Option<&mut Option<Instant>> {
        match which {
            Which::Address => self.addresses.front_mut().map(|q| &mut q.since),
            Which::Password => self.question.as_mut().map(|q| &mut q.since),
            Which::Permission => self.wish.as_mut().map(|q| &mut q.since),
            Which::Outside => self.outside.question.as_mut().map(|q| &mut q.since),
            Which::Updates => None,
        }
    }
}

impl Browser {
    /// The question in sight.
    pub(super) fn bar_question(&self) -> Option<Which> {
        let free = !self.focused && self.find.is_none() && self.fullscreen().is_none();
        self.tab().filter(|_| free)?.first_question().or_else(|| self.asks_for_updates().then_some(Which::Updates))
    }

    /// The same for the bar.
    pub(super) fn question_state(&self) -> Option<ui::Asks> {
        match self.bar_question()? {
            Which::Address => Some(ui::Asks::Address(self.address_question()?, self.home_store().german)),
            Which::Password => self.password_state().map(ui::Asks::Password),
            Which::Permission => self.wish_state().map(ui::Asks::Permission),
            Which::Outside => self.outside_state().map(ui::Asks::Permission),
            Which::Updates => Some(ui::Asks::Permission(self.updates_state())),
        }
    }

    /// The question in sight in words, for scripts.
    pub fn question_text(&self) -> Option<String> {
        let password = self.password_question().map(|(origin, name, update)| {
            format!("{} the password of {name} for {origin}", if update { "update" } else { "save" })
        });
        password.or_else(|| self.address_question()).or_else(|| self.permission_question()).or_else(|| self.outside_question())
    }

    /// Where the button with this label is in the window, for scripts: they click it as the
    /// user does.
    pub fn question_place(&self, label: &str) -> Option<(f32, f32)> {
        let update = match self.bar_question()? {
            Which::Address => {
                let (yes, no) = ui::address_labels(self.home_store().german);
                let name = if label == yes { "Allow" } else if label == no { "Block" } else { return None };
                return ui::answer_place(self.question_width(), None, name);
            }
            Which::Password => Some(self.password_question()?.2),
            Which::Permission | Which::Outside | Which::Updates => None,
        };
        let label = match label {
            "Erlauben" if self.wish_state().is_some_and(|q| q.german) => "Allow",
            "Blockieren" if self.wish_state().is_some_and(|q| q.german) => "Block",
            other => other,
        };
        ui::answer_place(self.question_width(), update, label)
    }

    /// The width that the question has, without what is right of it.
    fn question_width(&self) -> f32 {
        self.size.0 as f32 / self.scale - self.right_room()
    }

    /// The primary button went down. Returns whether that was for the question; the address
    /// beside it is what it always is.
    pub(super) fn press_question(&mut self, now: Instant) -> bool {
        let (x, y) = self.pointer;
        let Some(which) = self.bar_question() else { return false };
        let width = self.question_width();
        if self.zone_at(x, y) != Some(Zone::UrlBar) || x < ui::question_x(width) {
            return false;
        }
        if which == Which::Updates {
            self.press_updates(width, x, now);
            return true;
        }
        let since = self.tabs.get_mut(self.active).and_then(|t| t.since(which));
        let settled = since.as_ref().and_then(|s| **s).is_some_and(|s| has_settled(s, now));
        if !settled {
            // The wait begins again: no series of clicks meant for something else gets through.
            if let Some(since) = since {
                *since = Some(now);
            }
        } else {
            match which {
                Which::Address => {
                    if let Some(yes) = ui::wish_answer_at(width, x) {
                        if !yes || ui::address_room(width) >= 100.0 { self.answer_address(yes); }
                    }
                }
                Which::Password => {
                    if let Some(answer) = ui::answer_at(width, x) {
                        self.answer_password(answer);
                    }
                }
                Which::Permission => {
                    if let Some(allowed) = ui::wish_answer_at(width, x) {
                        self.answer_permission(allowed);
                    }
                }
                Which::Outside => {
                    if let Some(allowed) = ui::wish_answer_at(width, x) {
                        self.answer_outside(allowed);
                    }
                }
                Which::Updates => {}
            }
        }
        true
    }

    /// Notes since when the question is in sight. All others begin anew when they are.
    pub(super) fn tend_question(&mut self, now: Instant) {
        let (active, seen) = (self.active, self.bar_question());
        self.tend_updates_question(seen, now);
        for (i, t) in self.tabs.iter_mut().enumerate() {
            for which in [Which::Address, Which::Password, Which::Permission, Which::Outside] {
                let is_seen = i == active && seen == Some(which);
                if let Some(since) = t.since(which).filter(|s| s.is_some() != is_seen) {
                    *since = is_seen.then_some(now);
                    self.toolbar_dirty = true;
                }
            }
        }
    }
}
