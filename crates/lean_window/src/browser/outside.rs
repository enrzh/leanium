//! Links that other programs open, such as `mailto:`: the user is asked each time, with the
//! origin of the document and the name of the program. A page can ask only just after the user
//! has done something in it, and only the one in front. One that got a no does not ask again.

use std::sync::Arc;
use std::time::Instant;

use super::asks::{Which, PATIENCE};
use super::{Browser, ACTIVATION};
use crate::page::PageId;
use crate::ui;

/// Finds and starts the programs. Called on the thread of the window.
#[derive(Clone)]
pub struct Opener {
    /// The name of the program for an address, if there is one.
    pub program: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// Gives it the address, which the user has agreed to.
    pub open: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl std::fmt::Debug for Opener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opener")
    }
}

impl Opener {
    /// The one of the system.
    pub fn of_system() -> Opener {
        Opener { program: Arc::new(lean_sys::program_for), open: Arc::new(lean_sys::open_outside) }
    }
}

/// The question of a page.
pub(super) struct Question {
    pub(super) page: PageId,
    origin: String,
    program: String,
    url: String,
    pub(super) until: Instant,
    /// Since when it is in sight.
    pub(super) since: Option<Instant>,
}

/// What a tab has to do with it.
#[derive(Default)]
pub(super) struct State {
    pub(super) question: Option<Question>,
    /// The page that got a no.
    refused: Option<PageId>,
}

impl Browser {
    /// A document of this origin leads to an address for another program.
    pub(super) fn heed_outside(&mut self, index: usize, from_loading: bool, origin: String, url: String, now: Instant) {
        if lean_sys::outside_scheme(&url).is_none() {
            return;
        }
        let (front, since) = (index == self.active && self.in_front, self.in_front_since);
        let shown = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()).filter(|_| !from_loading);
        let touched = shown.and_then(|s| Some((s.page.id, s.touched.take()?)));
        let touched = touched.filter(|(_, at)| front && *at >= since && now.saturating_duration_since(*at) < ACTIVATION);
        let (Some((page, _)), Some(opener)) = (touched, self.options.opener.clone()) else { return };
        if self.tabs.get(index).is_none_or(|t| t.outside.refused == Some(page)) {
            return;
        }
        let Some(program) = (opener.program)(&url) else { return };
        self.leave_fullscreen();
        if let Some(t) = self.tabs.get_mut(index) {
            // The last click counts, and begins its wait anew.
            t.outside.question = Some(Question { page, origin, program, url, until: now + PATIENCE, since: None });
            self.toolbar_dirty = true;
        }
    }

    /// The question, if it is in sight.
    fn outside(&self) -> Option<&Question> {
        self.tab()?.outside.question.as_ref().filter(|_| self.bar_question() == Some(Which::Outside))
    }

    /// The same for the bar.
    pub(super) fn outside_state(&self) -> Option<ui::WishState> {
        self.outside().map(|q| {
            // Script or a sandbox has made it, so that no address says whose it is.
            let origin = if q.origin == "null" { "This page".to_owned() } else { q.origin.clone() };
            ui::WishState { german: false, origin, wants: format!(" wants to open {}", q.program), short: format!(": open {}?", q.program) }
        })
    }

    /// The question in sight as the user reads it, but for a long origin.
    pub fn outside_question(&self) -> Option<String> {
        self.outside_state().map(|q| q.origin + &q.wants)
    }

    /// Answers the question in sight, for this one time. False if there is none.
    pub fn answer_outside(&mut self, allowed: bool) -> bool {
        if self.outside().is_none() {
            return false;
        }
        let Some(t) = self.tabs.get_mut(self.active) else { return false };
        let Some(q) = t.outside.question.take() else { return false };
        self.toolbar_dirty = true;
        if !allowed {
            t.outside.refused = Some(q.page);
        } else if let Some(opener) = self.options.opener.clone() {
            (opener.open)(&q.url);
        }
        true
    }

    /// When the next question has waited long enough.
    pub(super) fn outside_at(&self) -> Option<Instant> {
        self.tabs.iter().filter_map(|t| t.outside.question.as_ref()).map(|q| q.until).min()
    }

    /// Drops questions of pages that are gone, and those that have waited too long.
    pub(super) fn tend_outside(&mut self, now: Instant) {
        for t in &mut self.tabs {
            let page = t.shown.as_ref().map(|s| s.page.id);
            self.toolbar_dirty |= t.outside.question.take_if(|q| now >= q.until || Some(q.page) != page).is_some();
        }
    }
}
