//! What the window has of the blocker: the count beside the address, the switch for a site, and
//! the settings. The rest is in `crate::filters` and `lean_shell::blocker`.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use lean_net::Client;
use lean_shell::blocker::{site_of, Blocker};
use lean_shell::session::Navigation;

use super::{Browser, Kind};
use crate::filters::Filters;
use crate::ui;

impl Browser {
    fn filters(&self) -> (Arc<Filters>, Arc<Client>) {
        let client = self.shared.client.clone();
        (Filters::of(client.profile()), client)
    }

    /// Before the first page.
    pub(super) fn start_blocker(&self) {
        let (filters, client) = self.filters();
        filters.start(&client, &self.waker);
    }

    pub(super) fn tend_blocker(&mut self) {
        let (filters, client) = self.filters();
        filters.tend(&client, &self.waker);
        let refused = self.refusals();
        if refused != self.refused {
            self.refused = refused;
            self.toolbar_dirty = true;
        }
    }

    /// How many files of the page in front were refused, and whether the blocker is off for
    /// its site. `None` if it is off for all, or this is no page of the web.
    pub fn refusals(&self) -> Option<(u32, bool)> {
        let blocker = Blocker::of(self.shared.client.profile());
        let s = self.shown().filter(|_| blocker.is_on())?;
        site_of(&s.info.url)?;
        Some((s.live.tally.as_ref().map_or(0, |t| t.refused()), blocker.is_off_for(&s.info.url)))
    }

    /// A click in the address bar. Returns whether it was on the count: then the blocker is off
    /// for this site, or on again, and the page is loaded anew.
    pub(super) fn press_refusals(&mut self, x: f32, now: Instant) -> bool {
        let width = self.size.0 as f32 / self.scale - if self.downloads.is_empty() { 0.0 } else { ui::BUTTON };
        let free = !self.focused && self.find.is_none() && self.zoom_notice().is_none() && self.bar_question().is_none();
        if !free || self.refused.is_none() || !ui::on_refusals(width, x) {
            return false;
        }
        let Some(url) = self.shown().map(|s| s.info.url.clone()) else { return false };
        let (filters, client) = self.filters();
        filters.switch_site(client.profile(), &url);
        self.toolbar_dirty = true;
        self.reload(false, now);
        true
    }

    /// Takes a part of a form of `about:settings`. False if it is about something else.
    pub(super) fn change_filters(&mut self, key: &str, value: &str) -> bool {
        let (filters, client) = self.filters();
        match filters.change(client.profile(), key, value) {
            None => return false,
            Some(Ok(())) => filters.apply(&client, &self.waker),
            Some(Err(why)) => self.tell(why),
        }
        true
    }

    /// The user has chosen a file with a list.
    pub(super) fn add_filters(&mut self, path: &Path, text: String, now: Instant) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (filters, client) = self.filters();
        let says = filters.add_file(client.profile(), &name, text);
        filters.apply(&client, &self.waker);
        self.tell(says);
        if self.shown().is_some_and(|s| s.info.url == "about:settings") {
            self.load(self.active, Navigation::to("about:settings"), Kind::Replace, now);
        }
    }
}
