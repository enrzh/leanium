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
//! with a body; the same for what is in these frames. All of that the browser has seen itself,
//! and so it has which tab is in view. If no process can go the frame waits, also in view.
//!
//! Script can post forms and play sounds, so for another tab a page in the background keeps
//! only [`KEPT`] such processes: first those that the user has used, the last one longest. If
//! that is not enough for the tab in view it is fewer after some time, and at last none.
//!
//! When a tab in the background has stopped, the processes of its frames end as well, see
//! [`Far::rest`]: each costs some megabytes, and most are of advertisements.

use std::cmp::Reverse;
use std::sync::Weak;

use super::*;

/// A frame in view that waits asks again after this time, and a process that has to go has
/// it to do so.
const AGAIN: Duration = Duration::from_millis(500);

/// So many processes a page in the background keeps for what would be lost with them.
const KEPT: usize = 4;

/// The threads of the pages that may have far frames.
static PAGES: Mutex<Vec<Weak<Mailbox>>> = Mutex::new(Vec::new());
/// Pages in view that need a process of one that is not.
static WISHES: Mutex<Wishes<Mailbox>> = Mutex::new(Wishes(Vec::new()));

struct Wish<T> {
    who: Weak<T>,
    /// When it has asked last, and how often nobody had anything to give.
    asked: Instant,
    tries: u32,
    /// Another page has ended one for it.
    given: bool,
}

/// Each is there until its page has what it needs, is not in view any more, or is gone.
struct Wishes<T>(Vec<Wish<T>>);

impl<T> Wishes<T> {
    /// Returns whether the others have to look, which is not each time that a page asks.
    fn ask(&mut self, who: &Arc<T>, now: Instant) -> bool {
        match self.0.iter_mut().find(|w| w.who.as_ptr() == Arc::as_ptr(who)) {
            Some(wish) if now.saturating_duration_since(wish.asked) < AGAIN => return false,
            Some(wish) => {
                wish.tries = wish.tries.saturating_add(u32::from(!wish.given));
                (wish.asked, wish.given) = (now, false);
            }
            None => self.0.push(Wish { who: Arc::downgrade(who), asked: now, tries: 0, given: false }),
        }
        true
    }

    fn forget(&mut self, who: &Arc<T>) {
        self.0.retain(|w| w.who.strong_count() > 0 && w.who.as_ptr() != Arc::as_ptr(who));
    }

    /// The first wish of another page.
    fn others(&mut self, own: &Arc<T>, may: impl Fn(&Wish<T>) -> bool) -> Option<&mut Wish<T>> {
        self.0.iter_mut().find(|w| w.who.strong_count() > 0 && w.who.as_ptr() != Arc::as_ptr(own) && may(w))
    }
}

impl<T> Wish<T> {
    /// How many processes with something to lose a page keeps.
    fn leaves(&self) -> usize {
        KEPT >> (self.tries / 2).min(8)
    }
}

fn wishes() -> MutexGuard<'static, Wishes<Mailbox>> {
    WISHES.lock().unwrap_or_else(|e| e.into_inner())
}

/// What would be lost with a process: something, or also what the user did at that time.
type Loss = Option<Instant>;

/// Which of these processes goes first, if not more than so many are kept. A frame is often
/// in one that began before its own, so that with the higher number is the inner one.
fn least(losses: Vec<(Loss, u32)>, kept: usize) -> Option<u32> {
    let is_one = losses.len() > kept;
    losses.into_iter().min_by_key(|(loss, number)| (*loss, Reverse(*number))).filter(|_| is_one).map(|(_, number)| number)
}

/// Notes a page, for others that need a process.
pub(super) fn note(mailbox: &Arc<Mailbox>) {
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    pages.retain(|page| page.strong_count() > 0);
    pages.push(Arc::downgrade(mailbox));
}

fn ask_others(own: &Arc<Mailbox>) {
    if !wishes().ask(own, Instant::now()) {
        return;
    }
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
        // Never with another site, nor what a sandbox keeps apart with what it does not. (One
        // in a document of its own site does not come here, see `show_next`.)
        let shares = |s: &&Site| s.documents.is_of_home(&landed.judge) && s.documents.first().may_share(&landed.judge);
        let known = self.sites.iter().find(shares).map(|s| s.number);
        let judge = landed.judge.clone();
        let site = match known {
            Some(site) => Ok(Some(site)),
            // The place is for a page in view.
            None if !self.in_view && wishes().others(&self.mailbox, |_| true).is_some() => Ok(None),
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
        self.whole(number).map_or(f32::INFINITY, |w| {
            let [_, top, _, height] = w.bounds();
            gap(top, height, self.scroll.1, self.tall)
        })
    }

    /// Gives frames that wait their turn, the nearest first.
    pub(super) fn take_turns(&mut self) {
        self.give_one_away();
        let mut waiting: Vec<(f32, u32)> = self.frames.iter().filter(|(_, f)| f.waits).map(|(n, _)| (self.gap(*n), *n)).collect();
        if self.sites.len() >= MAX_SITES || !waiting.iter().any(|(_, n)| self.frames.get(n).is_some_and(|f| self.is_due(f))) {
            // Nobody has to go for this page any more.
            wishes().forget(&self.mailbox);
        }
        waiting.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, number) in waiting {
            // One that is closer may have ended it.
            let Some(frame) = self.frames.get(&number) else { continue };
            let (is_claimed, is_seen) = (frame.me.is_some(), self.in_view && frame.is_seen());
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
        self.frames.values().any(|f| self.is_due(f)).then(|| Instant::now() + AGAIN)
    }

    /// Whether the user looks at a frame that waits.
    fn is_due(&self, frame: &Frame) -> bool {
        self.in_view && frame.waits && frame.me.is_some() && frame.is_seen()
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
        // Frames on paper are all needed; and that ends.
        if self.sites.is_empty() || self.in_view || self.job.is_some() {
            return;
        }
        // Held, so that no other page gives one for the same wish.
        let mut wishes = wishes();
        let Some(wish) = wishes.others(&self.mailbox, |w| !w.given) else { return };
        let site = self.farthest(|f| !f.shown).or_else(|| self.farthest(|_| true)).or_else(|| self.least_needed(wish.leaves()));
        wish.given = site.is_some();
        drop(wishes);
        if let Some(site) = site {
            self.put_away(site);
        }
    }

    /// Every live frame must have finished stopping. A late reply from the
    /// page alone cannot release an edited, playing or posted frame.
    pub(in crate::page::remote) fn may_discard(&self) -> bool {
        self.is_quiet() && self.frames.values().all(|f| self.can_end(f))
    }

    fn can_end(&self, f: &Frame) -> bool {
        !f.state.busy && (f.site.is_none() || (f.open && !f.visible && f.state.frozen)) && self.own_loss(f).is_none()
    }

    /// The page has stopped, and nobody looks at it. Ends each process with nothing to lose
    /// whose frames the user will see again, which has them fetched: one that is nowhere on
    /// the page is there for its script. So may be one that has had letters with others.
    pub(in crate::page::remote) fn rest(&mut self) {
        if self.in_view || self.job.is_some() {
            return;
        }
        let is_box = |number: u32| self.whole(number).is_some_and(|w| w.bounds()[2] > 1.0 && w.bounds()[3] > 1.0);
        let may = |number: u32| is_box(number) && self.frames.iter().all(|(n, f)| !self.is_within(*n, number) || (!f.wrote && self.can_end(f)));
        let ends = |site: &Site| {
            let mut own = self.frames.iter().filter(|(_, f)| f.site == Some(site.number)).peekable();
            own.peek().is_some() && own.all(|(n, f)| f.open && may(*n))
        };
        let gone: Vec<u32> = self.sites.iter().filter(|s| ends(s)).map(|s| s.number).collect();
        gone.into_iter().for_each(|site| self.put_away(site));
    }

    /// The process with the least to lose, if there are more than so many that have something.
    fn least_needed(&self, kept: usize) -> Option<u32> {
        let loss = |site: &Site| self.frames.iter().filter(|(_, f)| f.site == Some(site.number)).filter_map(|(n, _)| self.loss(*n)).max();
        least(self.sites.iter().filter_map(|site| Some((loss(site)?, site.number))).collect(), kept)
    }

    /// What of a frame, or of one in it, would be lost with the process.
    fn loss(&self, number: u32) -> Option<Loss> {
        self.frames.iter().filter(|(n, _)| self.is_within(**n, number)).filter_map(|(_, f)| self.own_loss(f)).max()
    }

    fn own_loss(&self, f: &Frame) -> Option<Loss> {
        let site = self.site(f.site);
        let posted = || site.is_some_and(|s| f.open && s.documents.has_posted(f.room)) || f.landed.as_ref().is_some_and(|l| l.posted);
        let heard = || site.and_then(|s| s.process.as_ref()).is_some_and(|p| p.heard.is_recent(Instant::now()));
        (f.touched.is_some() || posted() || heard()).then_some(f.touched)
    }

    /// The process that is farthest from the view, of those of whose frames all `may` go and
    /// none is needed.
    fn farthest(&self, may: impl Fn(&Frame) -> bool) -> Option<u32> {
        let far = |site: &Site| {
            let own = || self.frames.iter().filter(|(_, f)| f.site == Some(site.number));
            let gap = own().map(|(n, _)| self.gap(*n)).fold(f32::INFINITY, f32::min);
            own().all(|(n, f)| may(f) && self.loss(*n).is_none()).then_some((gap, site.number))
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

impl Drop for Far {
    fn drop(&mut self) {
        wishes().forget(&self.mailbox);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_in_the_background_keeps_some_that_are_needed() {
        let start = Instant::now();
        let at = |s| Some(start + Duration::from_secs(s));
        let losses = vec![(at(5), 1), (None, 2), (at(9), 3), (None, 4), (at(7), 5)];
        assert_eq!(least(losses.clone(), 5), None);
        // Forms and sounds go before what the user has used, and the last of that stays longest.
        let mut left = losses;
        let mut order = Vec::new();
        while let Some(number) = least(left.clone(), 0) {
            left.retain(|l| l.1 != number);
            order.push(number);
        }
        assert_eq!(order, [4, 2, 1, 5, 3]);
    }

    #[test]
    fn a_wish_is_that_of_one_page() {
        let (one, two, back) = (Arc::new(()), Arc::new(()), Arc::new(()));
        let mut wishes = Wishes(Vec::new());
        let start = Instant::now();
        assert!(wishes.ask(&one, start) && !wishes.ask(&one, start), "not each time");
        assert!(wishes.others(&one, |_| true).is_none());
        // Another page that needs nothing takes nothing back.
        wishes.forget(&two);
        let wish = wishes.others(&back, |w| !w.given).unwrap();
        assert_eq!(wish.leaves(), KEPT);
        wish.given = true;
        assert!(wishes.others(&back, |w| !w.given).is_none());
        // One that was given counts as an answer; without any, others keep less and less.
        assert!(wishes.ask(&one, start + AGAIN));
        let mut kept = Vec::new();
        for n in 2..9 {
            kept.push(wishes.others(&back, |w| !w.given).unwrap().leaves());
            assert!(wishes.ask(&one, start + AGAIN * n));
        }
        assert_eq!(kept, [4, 4, 2, 2, 1, 1, 0]);
        // And a page that is gone wants nothing.
        drop(one);
        assert!(wishes.others(&back, |_| true).is_none());
        assert!(wishes.ask(&two, start));
        wishes.forget(&two);
        assert!(wishes.0.is_empty());
    }

    #[test]
    fn the_farthest_is_the_one_that_is_out_of_sight_most() {
        // In view, partly in view, below and above it.
        assert_eq!((gap(150.0, 50.0, 100.0, 600.0), gap(0.0, 150.0, 100.0, 600.0)), (0.0, 0.0));
        assert_eq!((gap(1000.0, 50.0, 100.0, 600.0), gap(0.0, 50.0, 100.0, 600.0)), (300.0, 50.0));
    }
}
