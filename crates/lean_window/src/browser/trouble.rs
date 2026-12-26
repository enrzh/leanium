//! Pages that did not come: their buttons, and loading them again once the network is back.
//! The system is asked to tell of that only while there is such a page.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_shell::session::Navigation;

use super::{Browser, Kind, Tab};
use crate::page::Waker;
use crate::settings::FORM;
use crate::trouble::Trouble;

/// The system tells of a change several times, and names of hosts come last.
const SETTLES: Duration = Duration::from_secs(1);

/// Tells whether there is a network.
#[derive(Clone)]
pub struct Network {
    /// Whether this machine is in one.
    pub is_there: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Has the function called at each change until what is returned is dropped.
    pub watch: Arc<dyn Fn(Waker) -> Option<Box<dyn Send>> + Send + Sync>,
}

impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Network")
    }
}

impl Network {
    /// The one of the system.
    pub fn of_system() -> Network {
        Network {
            is_there: Arc::new(lean_sys::has_network),
            watch: Arc::new(|changed: Waker| -> Option<Box<dyn Send>> {
                let watch = lean_sys::NetworkWatch::new(move || changed())?;
                Some(Box::new(watch))
            }),
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    /// Held while a page waits; `None` in it if the system does not tell.
    watch: Option<Option<Box<dyn Send>>>,
    changed: Arc<AtomicBool>,
    /// When the pages are loaded again.
    again_at: Option<Instant>,
}

impl State {
    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.again_at
    }
}

impl Tab {
    /// Why its page is not there, if it is the error page that is shown.
    pub(super) fn trouble(&self) -> Option<&Trouble> {
        self.shown.as_ref().filter(|s| s.info.failed)?.live.trouble.as_deref()
    }

    fn waits_for_network(&self) -> bool {
        self.trouble().is_some_and(|t| t.waits)
    }
}

impl Browser {
    /// Takes the buttons of an error page, which the browser has made itself; no web page is
    /// ever marked as one. Returns whether it was that.
    pub(super) fn from_trouble(&mut self, index: usize, from_loading: bool, to: &Navigation, now: Instant) -> bool {
        if from_loading || to.touched.is_none() || !to.url.starts_with(FORM) {
            return false;
        }
        let Some(tab) = self.tabs.get(index).filter(|t| t.shown.as_ref().is_some_and(|s| s.info.failed)) else { return false };
        let plain = tab.trouble().and_then(|t| t.plain.clone()).filter(|_| to.url.ends_with("?plain=yes"));
        match plain {
            // The user has read what that means.
            Some(url) => self.load(index, Navigation::to(url), Kind::Replace, now),
            None => self.reload_tab(index, false, now),
        }
        true
    }

    /// Loads the pages that wait for the network once that has changed.
    pub(super) fn tend_trouble(&mut self, now: Instant) {
        if !self.tabs.iter().any(Tab::waits_for_network) {
            if self.trouble.watch.is_some() {
                self.trouble = State::default();
            }
            return;
        }
        let Some(network) = self.options.network.clone() else { return };
        if self.trouble.watch.is_none() {
            let (changed, waker) = (self.trouble.changed.clone(), self.waker.clone());
            self.trouble.watch = Some((network.watch)(Arc::new(move || {
                changed.store(true, Ordering::Release);
                waker();
            })));
            // It may have come back before anyone listened.
            let missed = self.tabs.iter().any(|t| t.trouble().is_some_and(|t| t.offline)) && (network.is_there)();
            self.trouble.again_at = missed.then_some(now);
        }
        if self.trouble.changed.swap(false, Ordering::AcqRel) {
            self.trouble.again_at = Some(now + SETTLES);
        }
        if self.trouble.again_at.take_if(|at| now >= *at).is_none() || !(network.is_there)() {
            return;
        }
        for index in 0..self.tabs.len() {
            if self.tabs.get(index).is_some_and(|t| t.waits_for_network() && t.loading.is_none()) {
                self.reload_tab(index, false, now);
            }
        }
    }
}
