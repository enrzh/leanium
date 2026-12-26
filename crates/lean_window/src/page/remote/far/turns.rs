//! Which far frames have a process if there are not enough for all. There are at most
//! [`MAX_SITES`] for a page and [`MAX_PROCESSES`] in all. A frame that gets none waits and is
//! empty; it never goes into the process of another site, nor into that of the page. For the
//! page it has loaded, and it loads again once it has its turn.
//!
//! The one that waits is not the one that the user looks at: if that needs a process, the one
//! whose frames are farthest from the view has to go. If all of this page are in view, tabs in
//! the background are asked for one. What a frame has shown is known by its address, and is
//! fetched again as soon as it comes near, like an entry of its history. What script had there
//! is lost. So a process stays if the user has pressed or typed something in one of its
//! frames, if it plays something that can be heard, or if a document is the answer to a form
//! with a body; the same for what is in these frames. All of that the browser has seen itself.
//! If no process can go the frame waits, also in view.

use std::sync::atomic::AtomicBool;
use std::sync::Weak;

use super::*;

/// A frame in view that waits asks again after this time, and a process that has to go has
/// it to do so.
const AGAIN: Duration = Duration::from_millis(500);

/// The threads of the pages that may have far frames.
static PAGES: Mutex<Vec<Weak<Mailbox>>> = Mutex::new(Vec::new());
/// A page in view needs a process of one that is not.
static WANTED: AtomicBool = AtomicBool::new(false);

/// Notes a page, for others that need a process.
pub(super) fn note(mailbox: &Arc<Mailbox>) {
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    pages.retain(|page| page.strong_count() > 0);
    pages.push(Arc::downgrade(mailbox));
}

fn ask_others(own: &Arc<Mailbox>) {
    WANTED.store(true, Ordering::Release);
    let pages: Vec<_> = PAGES.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    pages.iter().filter(|page| !Arc::ptr_eq(page, own)).for_each(|page| ring(page));
}

/// How far a box from `top` on, `height` tall, is from the view that begins at `scroll` and is
/// `tall`.
fn gap(top: f32, height: f32, scroll: f32, tall: f32) -> f32 {
    (scroll - top - height).max(top - scroll - tall).max(0.0)
}

impl Far {
    /// A frame is to show this, in a process that it may be in or in a new one. If there is
    /// none it waits.
    pub(super) fn settle(&mut self, number: u32, landed: Landed, carried: Option<Taken>) {
        if let Some(frame) = self.frames.get_mut(&number) {
            (frame.site, frame.landed, frame.carried, frame.failed, frame.waits) = (None, Some(landed), carried, false, true);
            self.find_place(number);
        }
    }

    /// Whether a frame that waits does not any more.
    fn find_place(&mut self, number: u32) -> bool {
        let Some(landed) = self.frames.get(&number).and_then(|f| f.landed.as_ref()) else { return false };
        // Never with another site, nor what a sandbox keeps apart with what it does not.
        let shares = |s: &&Site| s.documents.is_of_home(&landed.judge) && s.documents.first().may_share(&landed.judge);
        let known = self.sites.iter().find(shares).map(|s| s.number);
        let judge = landed.judge.clone();
        let site = match known {
            Some(site) => Ok(Some(site)),
            None => self.start(judge),
        };
        match site {
            Ok(None) => return false,
            Ok(site) => {
                let Some(frame) = self.frames.get_mut(&number) else { return true };
                (frame.site, frame.waits) = (site, false);
                if !frame.state.busy {
                    frame.state = State { busy: true, ..State::default() };
                    let state = frame.sum();
                    self.say_up(number, Word::State(state));
                }
            }
            Err(why) => self.fail(number, &why),
        }
        true
    }

    /// How far a frame is from what the user sees. One that is nowhere is farther than all.
    fn gap(&self, number: u32) -> f32 {
        self.whole(number).map_or(f32::INFINITY, |w| gap(w.area[1], w.area[3], self.scroll.1, self.tall))
    }

    /// Gives frames that wait their turn, the nearest first.
    pub(super) fn take_turns(&mut self) {
        self.give_one_away();
        let mut waiting: Vec<(f32, u32)> = self.frames.iter().filter(|(_, f)| f.waits).map(|(n, _)| (self.gap(*n), *n)).collect();
        if waiting.is_empty() && self.frames.values().any(|f| f.visible) {
            // Nobody has to go for this page any more. Another one asks again.
            WANTED.store(false, Ordering::Release);
        }
        waiting.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, number) in waiting {
            // One that is closer may have ended it.
            let Some(frame) = self.frames.get(&number) else { continue };
            let (is_claimed, is_seen) = (frame.me.is_some(), frame.is_seen());
            if frame.landed.is_none() {
                if is_claimed && is_seen {
                    self.ask_again(number);
                }
                continue;
            }
            if self.find_place(number) || (is_claimed && is_seen && self.make_way() && self.find_place(number)) {
                continue;
            }
            let Some(frame) = self.frames.get_mut(&number) else { continue };
            if is_claimed && !is_seen && frame.landed.as_ref().is_some_and(|l| !l.posted) {
                // Its server does not wait that long. The address is kept.
                (frame.landed, frame.carried) = (None, None);
            }
            if frame.state.busy {
                frame.rest();
                let state = frame.sum();
                self.say_up(number, Word::State(state));
            }
        }
    }

    /// When to look again whether there is a process, if a frame in view waits for one.
    pub(in crate::page::remote) fn turn_waits(&self) -> Option<Instant> {
        self.frames.values().any(|f| f.waits && f.me.is_some() && f.is_seen()).then(|| Instant::now() + AGAIN)
    }

    /// Ends a process for one in view. Returns whether there may be room now.
    fn make_way(&mut self) -> bool {
        let is_full = self.sites.len() >= MAX_SITES;
        // The last one is on its way out; and frames on paper are all needed.
        if self.job.is_some() || (!is_full && self.parted.is_some_and(|at| at.elapsed() < AGAIN)) {
            return false;
        }
        if let Some(site) = self.farthest(|f| !f.shown) {
            self.put_away(site);
            return true;
        }
        if !is_full {
            ask_others(&self.mailbox);
        }
        false
    }

    /// A page in view needs a process, and this one is in the background.
    fn give_one_away(&mut self) {
        if self.sites.is_empty() || self.frames.values().any(|f| f.visible) || !WANTED.load(Ordering::Acquire) {
            return;
        }
        if let Some(site) = self.farthest(|f| !f.shown).or_else(|| self.farthest(|f| !f.visible)) {
            // Unless another page was faster.
            if WANTED.swap(false, Ordering::AcqRel) {
                self.put_away(site);
            }
        }
    }

    /// Whether something in a frame, or in one in it, would be lost with the process.
    fn is_needed(&self, number: u32) -> bool {
        let now = Instant::now();
        self.frames.iter().filter(|(n, _)| self.is_within(**n, number)).any(|(_, f)| {
            let site = self.site(f.site);
            let posted = site.is_some_and(|s| f.open && s.documents.has_posted(f.room)) || f.landed.as_ref().is_some_and(|l| l.posted);
            f.touched || posted || site.and_then(|s| s.process.as_ref()).is_some_and(|p| p.heard.is_recent(now))
        })
    }

    /// The process that is farthest from the view, of those of whose frames all `may` go and
    /// none is needed.
    fn farthest(&self, may: impl Fn(&Frame) -> bool) -> Option<u32> {
        let far = |site: &Site| {
            let own = || self.frames.iter().filter(|(_, f)| f.site == Some(site.number));
            let gap = own().map(|(n, _)| self.gap(*n)).fold(f32::INFINITY, f32::min);
            own().all(|(n, f)| may(f) && !self.is_needed(*n)).then_some((gap, site.number))
        };
        self.sites.iter().filter_map(far).max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, number)| number)
    }

    /// Ends a process. Its frames wait until they come near.
    fn put_away(&mut self, site: u32) {
        let own: Vec<u32> = self.frames.iter().filter(|(_, f)| f.site == Some(site)).map(|(n, _)| *n).collect();
        for number in own {
            self.keep_address(number);
            self.empty(number);
            if let Some(frame) = self.frames.get_mut(&number) {
                frame.waits = true;
            }
        }
        self.parted = Some(Instant::now());
        self.moved = true;
        // One that has not started yet ends as soon as it has.
        if let Some(at) = self.sites.iter().position(|s| s.number == site) {
            let gone = self.sites.remove(at);
            if let Some(process) = gone.process {
                bye::see_off_later(process, gone._slot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_farthest_is_the_one_that_is_out_of_sight_most() {
        // In view, partly in view, below and above it.
        assert_eq!((gap(150.0, 50.0, 100.0, 600.0), gap(0.0, 150.0, 100.0, 600.0)), (0.0, 0.0));
        assert_eq!((gap(1000.0, 50.0, 100.0, 600.0), gap(0.0, 50.0, 100.0, 600.0)), (300.0, 50.0));
    }
}
