//! What takes a while and is asked for by pages: new versions, activation, a
//! look for a newer script. All of a profile share a few threads, so that no
//! page can have the process run out of them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::jobs::Job;
use super::{lock, Hub, Place, State};

/// Threads for all sites, and for one of them.
const MAX_HANDS: usize = 12;
const MAX_OF_SITE: usize = 4;
/// Errands that wait. Each page has a limit of its own, too.
pub(super) const MAX_ERRANDS: usize = 1000;

pub(super) enum Errand {
    /// Those of a place are done one after the other.
    Job(Job),
    /// The version of a registration that waits.
    Activate(Place, u32),
    /// Look for a newer script of a registration.
    Look(Place, u32),
}

impl Errand {
    fn place(&self) -> &Place {
        match self {
            Errand::Job(job) => &job.place,
            Errand::Activate(place, _) | Errand::Look(place, _) => place,
        }
    }

    pub fn looks_for(&self, registration: u32) -> bool {
        matches!(self, Errand::Look(_, id) if *id == registration)
    }

    fn is_job(&self) -> bool {
        matches!(self, Errand::Job(_))
    }
}

/// Which errands there are, and who does them.
#[derive(Default)]
pub(super) struct Errands {
    /// From when on each can be done.
    waiting: Vec<(Instant, Errand)>,
    /// The places of those that are being done, and whether that is a job.
    doing: Vec<(Place, bool)>,
    /// Threads, and those that wait for something.
    hands: usize,
    idle: usize,
}

impl Errands {
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    pub fn waiting(&self) -> impl Iterator<Item = &Errand> {
        self.waiting.iter().map(|e| &e.1)
    }

    /// The first one that can be done now.
    fn next(&self) -> Option<usize> {
        let now = Instant::now();
        self.waiting.iter().position(|(from, errand)| {
            let place = errand.place();
            let of_site = self.doing.iter().filter(|d| d.0.site == place.site).count();
            let blocked = errand.is_job() && self.doing.iter().any(|d| d.1 && d.0 == *place);
            *from <= now && !blocked && of_site < MAX_OF_SITE
        })
    }

    fn take(&mut self) -> Option<Errand> {
        let errand = self.waiting.remove(self.next()?).1;
        self.doing.push((errand.place().clone(), errand.is_job()));
        Some(errand)
    }

    fn done(&mut self, place: &Place, is_job: bool) {
        if let Some(i) = self.doing.iter().position(|d| d.0 == *place && d.1 == is_job) {
            self.doing.swap_remove(i);
        }
    }
}

impl State {
    /// Has an errand done `after` some time.
    pub(super) fn send_for(&mut self, hub: &Arc<Hub>, errand: Errand, after: Duration) {
        self.errands.waiting.push((Instant::now() + after, errand));
        self.staff(hub);
    }

    /// Sees to it that somebody does what can be done. If there is no thread to
    /// be had, it stays until the next time.
    fn staff(&mut self, hub: &Arc<Hub>) {
        if self.errands.idle > 0 {
            hub.call.notify_one();
        } else if !self.errands.waiting.is_empty() && self.errands.hands < MAX_HANDS {
            let theirs = hub.clone();
            let thread = std::thread::Builder::new().name("service workers".to_owned());
            if thread.spawn(lean_sys::same_job(move || theirs.serve_errands())).is_ok() {
                self.errands.hands += 1;
            }
        }
    }
}

impl Hub {
    fn serve_errands(self: Arc<Self>) {
        let mut state = lock(&self.state);
        loop {
            if let Some(errand) = state.errands.take() {
                if state.errands.next().is_some() || !state.errands.waiting.is_empty() && state.errands.idle == 0 {
                    state.staff(&self);
                }
                drop(state);
                let (place, is_job) = (errand.place().clone(), errand.is_job());
                match errand {
                    Errand::Job(job) => self.do_job(job),
                    Errand::Activate(place, id) => self.activate(&place, id),
                    Errand::Look(place, id) => self.look(&place, id),
                }
                state = lock(&self.state);
                state.errands.done(&place, is_job);
                continue;
            }
            if state.net.strong_count() == 0 {
                let left = std::mem::take(&mut state.errands.waiting);
                state.errands.hands -= 1;
                // Nobody but these may know those who have asked, with messages that wait.
                drop(state);
                drop(left);
                return;
            }
            // What is only held up is done by the thread that holds it up.
            let now = Instant::now();
            let Some(next) = state.errands.waiting.iter().map(|e| e.0).filter(|at| *at > now).min() else { break };
            state.errands.idle += 1;
            let nap = (next - now).min(Duration::from_secs(1));
            state = match self.call.wait_timeout(state, nap) {
                Ok((state, _)) => state,
                Err(e) => e.into_inner().0,
            };
            state.errands.idle -= 1;
        }
        state.errands.hands -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_does_not_get_all_threads() {
        let mut all = Errands::default();
        let place = |n: usize, site: &str| Place { origin: format!("https://{n}.{site}"), site: format!("https://{site}") };
        for n in 0..100 {
            all.waiting.push((Instant::now(), Errand::Activate(place(n, "a.test"), 1)));
        }
        all.waiting.push((Instant::now(), Errand::Activate(place(0, "b.test"), 1)));
        all.waiting.push((Instant::now() + Duration::from_secs(1000), Errand::Look(place(0, "c.test"), 1)));
        let sites: Vec<String> = std::iter::from_fn(|| all.take()).map(|e| e.place().site.clone()).collect();
        assert_eq!(sites.len(), MAX_OF_SITE + 1);
        assert_eq!(sites.last().unwrap(), "https://b.test");
        all.done(&place(0, "a.test"), false);
        assert!(all.take().is_some());
        assert!(all.take().is_none());
    }
}
