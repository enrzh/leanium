//! Find in page with far frames. Each document looks for itself, as always, and hears
//! nothing of what the others have found. The browser asks them all, adds up what they say
//! and leads from the last match in one to the first in the next: first the page, then its
//! frames in the order in which they came.
//!
//! What is looked for goes to the processes of all frames. One that was taken over reads
//! it, as that of the page would.

use lean_ipc::far_frame::overlap;
use lean_ipc::favor::Deed;
use lean_shell::session::Found;

use super::*;

/// More matches in one document are not counted, as there.
const MOST: usize = 10_000;

/// So long the page scrolls to where the mark is. The frame scrolls first, so that comes in
/// two steps.
const FOLLOWS: Duration = Duration::from_secs(1);

/// What the documents have found. The page is `None`, a frame its number.
#[derive(Default)]
pub(super) struct Finds {
    words: String,
    /// All that have said something. The page comes first.
    all: BTreeMap<Option<u32>, Found>,
    /// Where the user is.
    at: Option<u32>,
    /// When he has gone to one in a frame, and whether that has said something since that the
    /// page may have to scroll for.
    went: Option<Instant>,
    news: bool,
}

impl Finds {
    fn begin(&mut self, words: &str) {
        *self = Finds { words: words.to_owned(), ..Finds::default() };
    }

    /// `who` has found this. False if nobody wants to know.
    fn hear(&mut self, who: Option<u32>, found: Found) -> bool {
        if self.words.is_empty() {
            return false;
        }
        let count = found.count.min(MOST);
        self.all.insert(who, Found { count, more: found.more || count < found.count, at: found.at.filter(|at| *at < count) });
        true
    }

    /// Its document is gone. Returns whether that changes anything.
    fn forget(&mut self, frame: u32) -> bool {
        if self.at == Some(frame) {
            (self.at, self.went) = (None, None);
        }
        self.all.remove(&Some(frame)).is_some()
    }

    fn total(&self) -> Found {
        let mut total = Found::default();
        for (who, found) in &self.all {
            if *who == self.at {
                total.at = found.at.map(|at| total.count + at);
            }
            total.count += found.count;
            total.more |= found.more;
        }
        total
    }

    /// Which document is to go to its next match, or the one before. Each goes on from
    /// where the user was in it last, and from its end to its beginning: so one that was
    /// left at the end begins anew. Only after a turn back, one match is passed over.
    fn next(&mut self, back: bool) -> Option<u32> {
        let here = self.all.get(&self.at).copied().unwrap_or_default();
        let is_over = match here.at {
            Some(at) => at == if back { 0 } else { here.count.saturating_sub(1) },
            None => here.count == 0,
        };
        if is_over {
            let others = |who: &Option<u32>| *who != self.at && self.all.get(who).is_some_and(|f| f.count > 0);
            let after = |who: &Option<u32>| (*who > self.at) != back;
            let mut order: Vec<Option<u32>> = self.all.keys().copied().filter(others).collect();
            if back {
                order.reverse();
            }
            if let Some(to) = order.iter().copied().find(after).or(order.first().copied()) {
                self.at = to;
            }
        }
        (self.went, self.news) = (self.at.map(|_| Instant::now()), false);
        self.at
    }
}

impl Far {
    fn ask(&self, number: u32, deed: Deed) {
        let Some(frame) = self.frames.get(&number).filter(|f| f.open) else { return };
        if let Some(port) = self.site(frame.site).and_then(|s| s.port.as_ref()) {
            let message: FromBrowser<Down> = Sent::Own(Down::Deed(deed));
            // One that does not read finds nothing.
            let _ = port.send(frame.room.into(), &message);
        }
    }

    /// The user looks for something else, or for nothing any more.
    pub(in crate::page::remote) fn seek(&mut self, words: &str) {
        self.finds.begin(words);
        self.marked = true;
        self.frames.keys().for_each(|n| self.ask(*n, Deed::Find(words.to_owned())));
    }

    /// The document of a frame has just begun: it looks as well.
    pub(super) fn seek_in(&self, number: u32) {
        if !self.finds.words.is_empty() {
            self.ask(number, Deed::Find(self.finds.words.clone()));
        }
    }

    /// The user goes to the next match. Returns whether that is in a frame; else it is for
    /// the page.
    pub(in crate::page::remote) fn seek_next(&mut self, back: bool) -> bool {
        // The marks change where he was, too.
        self.marked = true;
        match self.finds.next(back) {
            Some(number) => {
                self.ask(number, Deed::FindNext { back });
                true
            }
            None => false,
        }
    }

    /// The page has found this. Returns what there is with the frames.
    pub(in crate::page::remote) fn page_found(&mut self, found: Found) -> Found {
        self.finds.hear(None, found);
        self.finds.total()
    }

    /// The marks in a frame are others.
    pub(super) fn found_moved(&mut self, number: u32) {
        self.finds.news |= self.finds.at == Some(number);
    }

    pub(super) fn frame_found(&mut self, number: u32, found: Found) {
        let before = self.finds.total();
        if self.finds.hear(Some(number), found) {
            self.found_moved(number);
            let total = self.finds.total();
            if total != before {
                self.out.push(Update::Found(total));
            }
        }
    }

    /// What was found in it is not there any more.
    pub(super) fn unseek(&mut self, number: u32) {
        if self.finds.forget(number) {
            self.out.push(Update::Found(self.finds.total()));
        }
    }

    /// Adds the marks of what was found in the frames. Only one is the current one.
    pub(super) fn mark_found(&self, over: &mut Overlay) {
        if self.finds.words.is_empty() {
            return;
        }
        if self.finds.at.is_some() {
            over.found.append(&mut over.found_now);
        }
        for (number, frame) in self.frames.iter().filter(|(_, f)| f.open && f.shown) {
            let Some(nest::Whole { area, clip }) = self.whole(*number) else { continue };
            let seen = |r: &Rect| {
                let [x, y, width, height] = overlap([r.x + area[0], r.y + area[1], r.width, r.height], clip);
                (width > 0.0 && height > 0.0).then_some(Rect::new(x, y, width, height))
            };
            over.found.extend(frame.marks.found.iter().filter_map(seen));
            let now = frame.marks.found_now.iter().filter_map(seen);
            if self.finds.at == Some(*number) { over.found_now.extend(now) } else { over.found.extend(now) }
        }
    }

    /// Has the page scroll to the match in a frame that the user has just gone to. The
    /// frame has scrolled itself. `view` is the size of what is seen of the page.
    pub(super) fn follow_found(&mut self, view: (f32, f32)) {
        if !std::mem::take(&mut self.finds.news) || self.finds.went.is_none_or(|at| at.elapsed() > FOLLOWS) {
            return;
        }
        let Some(number) = self.finds.at else { return };
        let Some(mark) = self.frames.get(&number).and_then(|f| f.marks.found_now.first().copied()) else { return };
        let Some(nest::Whole { area, .. }) = self.whole(number) else { return };
        let (x, y) = (area[0] + mark.x, area[1] + mark.y);
        let to = (within(self.scroll.0, view.0, x, mark.width), within(self.scroll.1, view.1, y, mark.height));
        if to != self.scroll {
            self.out.push(Update::ScrollTo(to.0, to.1));
        }
    }
}

/// Where to scroll to so that something of a size is in sight: nowhere if it is.
fn within(scroll: f32, view: f32, at: f32, size: f32) -> f32 {
    if at >= scroll && at + size <= scroll + view { scroll } else { (at - (view - size).max(0.0) / 2.0).max(0.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(count: usize, at: Option<usize>) -> Found {
        Found { count, more: false, at }
    }

    #[test]
    fn matches_go_on_in_the_next_document() {
        let mut f = Finds::default();
        assert!(!f.hear(None, found(3, None)) && f.total() == Found::default());
        f.begin("a");
        for (who, count) in [(None, 2), (Some(3), 0), (Some(5), 1), (Some(7), 2)] {
            assert!(f.hear(who, found(count, None)));
        }
        assert_eq!(f.total(), found(5, None));
        // Each answers before the next step.
        let mut step = |back: bool, at: usize, total: usize| {
            let who = f.next(back);
            let count = f.all[&who].count;
            f.hear(who, found(count, Some(at)));
            assert_eq!(f.total().at, Some(total), "in {who:?}");
        };
        step(false, 0, 0);
        step(false, 1, 1);
        step(false, 0, 2);
        step(false, 0, 3);
        step(false, 1, 4);
        // Around, and back again.
        step(false, 0, 0);
        step(true, 1, 4);
        step(true, 0, 3);
        step(true, 0, 2);
        step(true, 1, 1);
        // The frame goes away.
        assert!(f.forget(5) && !f.forget(5));
        assert_eq!(f.total(), found(4, Some(1)));
    }

    #[test]
    fn a_process_cannot_count_what_is_not_there() {
        let mut f = Finds::default();
        f.begin("a");
        f.hear(Some(1), found(usize::MAX, Some(usize::MAX - 1)));
        f.next(false);
        assert_eq!(f.total(), Found { count: MOST, more: true, at: None });
        // Nobody else has anything.
        assert_eq!(f.next(true), Some(1));
        f.begin("");
        assert!(!f.hear(Some(1), found(1, None)));
    }

    #[test]
    fn the_page_scrolls_only_if_it_has_to() {
        assert_eq!(within(100.0, 300.0, 350.0, 20.0), 100.0);
        assert_eq!(within(100.0, 300.0, 390.0, 20.0), 250.0);
        assert_eq!(within(100.0, 300.0, 50.0, 20.0), 0.0);
        assert_eq!(within(0.0, 300.0, 1000.0, 900.0), 1000.0);
    }
}
