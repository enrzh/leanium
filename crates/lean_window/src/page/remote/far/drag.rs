//! Drags over far frames and out of them. The process around a frame says when a drag is over
//! that, as with the pointer. What is dragged it does not say: the browser gives that to the
//! frame itself, when the user lets go of it there. The process around it never gets it then.
//!
//! * The page is asked about one place at a time. It, or the frame that it names, answers what
//!   it would do; meanwhile only the last place waits.
//! * What the user lets go of waits for the answer about that place, but not longer than
//!   [`HELD`]. Then nobody gets it.
//! * Who gets it has to have said so, and the browser itself has to know him there: the page
//!   only gets what is beside all frames, a frame only what is in it and beside those in it.
//!
//! SEAM: so nobody gets what is dropped where the page covers a frame with something.

use lean_ipc::drag::{Drag, Step};
use lean_shell::session::PickedFile;

use super::*;

/// So long what was dropped waits, and so long an answer is waited for before the next question.
const HELD: Duration = Duration::from_secs(2);

/// What the process of the page is to be sent.
type Sent = (Drag, Mods, Vec<PickedFile>);

/// Who is to answer: the page, or a frame, with its room.
#[derive(Clone, Copy)]
struct Asked {
    who: Option<u32>,
    room: u32,
    since: Instant,
}

/// The user has let go of it.
struct Held {
    drag: Drag,
    mods: Mods,
    files: Vec<PickedFile>,
    since: Instant,
}

/// Who has to do with the drag that goes on.
#[derive(Default)]
pub(super) struct Drags {
    /// The frame that it has begun in, or none for the page.
    source: Option<u32>,
    /// It is over the page, and was not dropped yet.
    going: bool,
    /// What the page was asked last, without the data.
    now: Option<(Drag, Mods)>,
    /// Also when the drag is over: the answer comes all the same.
    asked: Option<Asked>,
    next: Option<(Drag, Mods)>,
    /// The frame that has answered last, or none for the page.
    over: Option<u32>,
    held: Option<Held>,
    /// Who has got it, until that says what it did, and its room.
    dropped: Option<(Option<u32>, u32)>,
    /// For the page.
    to_page: Vec<Sent>,
}

impl Drags {
    fn begin(&mut self, source: Option<u32>) {
        self.stop();
        (self.source, self.dropped) = (source, None);
    }

    /// It is over the page.
    fn is_at(&mut self, drag: Drag, mods: Mods) {
        self.going = true;
        self.next = Some((drag, mods));
    }

    /// It is not any more.
    fn stop(&mut self) {
        (self.going, self.next, self.held, self.over) = (false, None, None, None);
    }

    /// The next question, if it is its turn.
    fn ask(&mut self, now: Instant) -> Option<(Drag, Mods)> {
        if self.asked.is_some_and(|a| now < a.since + HELD) {
            return None;
        }
        let next = self.next.take()?;
        self.asked = Some(Asked { who: None, room: 0, since: now });
        self.now = Some(next.clone());
        Some(next)
    }

    /// Somebody has answered. Returns whether he was asked, and it matters.
    fn answer(&mut self, who: Option<u32>) -> bool {
        if self.asked.take_if(|a| a.who == who).is_none() {
            return false;
        }
        self.over = who;
        self.going
    }

    /// Whether what was dropped can be given out, or, if that takes too long, to nobody.
    fn is_ready(&self, now: Instant) -> Option<bool> {
        let held = self.held.as_ref()?;
        if self.asked.is_none() && self.next.is_none() {
            return Some(true);
        }
        (now >= held.since + HELD).then_some(false)
    }

    fn waits(&self) -> Option<Instant> {
        let held = self.held.as_ref().map(|h| h.since + HELD);
        let next = self.next.as_ref().and(self.asked).map(|a| a.since + HELD);
        held.into_iter().chain(next).min()
    }
}

/// Whether a drag is over the page, or this frame, if those of `there` are at that point.
fn is_over(who: Option<u32>, there: &[u32], is_within: impl Fn(u32, u32) -> bool) -> bool {
    match who {
        None => there.is_empty(),
        Some(own) => there.contains(&own) && !there.iter().any(|n| *n != own && is_within(*n, own)),
    }
}

impl Far {
    /// A drag has begun, in this frame or in the page. The user had pressed there, or it does
    /// not count.
    pub(in crate::page::remote) fn drag_begins(&mut self, who: Option<u32>) -> bool {
        let held = match who {
            None => self.downs.iter().any(|d| d.0 == 0),
            Some(number) => self.frames.get_mut(&number).is_some_and(|f| !std::mem::take(&mut f.downs).is_empty()),
        };
        if held {
            // The button comes up as the end of that.
            self.downs.retain(|d| d.0 != 0);
            self.drags.begin(who);
        }
        held
    }

    /// Whether a frame, or the page, may say what it would do with a drag, or has done.
    pub(in crate::page::remote) fn drag_told(&mut self, who: Option<u32>, dropped: bool) -> bool {
        if dropped {
            return self.drags.dropped.take_if(|d| d.0 == who).is_some();
        }
        self.drags.answer(who)
    }

    /// Takes what the browser says of a drag. What of it is for the page comes from
    /// [`drag_on`](Self::drag_on).
    pub(in crate::page::remote) fn drag(&mut self, mut drag: Drag, mods: Mods, files: &[PickedFile]) {
        self.pointer = (drag.point, mods);
        match drag.step {
            Step::Over => {
                if self.drags.held.is_some() {
                    self.give_up_drag();
                }
                self.drags.is_at(drag.hushed(), mods);
            }
            Step::Leave => {
                self.drags.stop();
                self.drags.to_page.push((drag.hushed(), mods, Vec::new()));
            }
            Step::Drop if self.drags.going => {
                self.drags.held = Some(Held { drag, mods, files: files.to_vec(), since: Instant::now() });
            }
            Step::Drop => self.out.push(Update::DragTold { effect: 0, dropped: true }),
            Step::Going | Step::End => {
                let source = self.drags.source;
                if drag.step == Step::End {
                    if self.drags.held.is_some() {
                        self.give_up_drag();
                    }
                    self.drags.begin(None);
                }
                let Some(source) = source else { return self.drags.to_page.push((drag, mods, Vec::new())) };
                if let Some(whole) = self.whole(source) {
                    drag.point = whole.place((drag.point.0 + self.scroll.0, drag.point.1 + self.scroll.1)).0;
                }
                self.pass(source, 0, &Command::Drag { drag: Box::new(drag), mods, files: Vec::new() });
            }
        }
    }

    /// Goes on with it. Returns what the page is to be sent now.
    pub(in crate::page::remote) fn drag_on(&mut self) -> Vec<Sent> {
        let now = Instant::now();
        // Who is gone says nothing any more.
        if let Some(Asked { who: Some(number), room, .. }) = self.drags.asked {
            if !self.is_in(number, room) {
                self.drags.answer(Some(number));
            }
        }
        if let Some((Some(number), room)) = self.drags.dropped {
            if !self.is_in(number, room) {
                self.drags.dropped = None;
                self.out.push(Update::DragTold { effect: 0, dropped: true });
            }
        }
        if let Some((drag, mods)) = self.drags.ask(now) {
            self.drags.to_page.push((drag, mods, Vec::new()));
        }
        match self.drags.is_ready(now) {
            Some(true) => self.give_out(),
            Some(false) => self.give_up_drag(),
            None => {}
        }
        std::mem::take(&mut self.drags.to_page)
    }

    /// When there is something to do that nobody rings for.
    pub(in crate::page::remote) fn drag_waits(&self) -> Option<Instant> {
        self.drags.waits()
    }

    /// Whether something was dropped that nobody has got yet.
    pub(super) fn holds_drop(&self) -> bool {
        self.drags.held.is_some()
    }

    /// Whether a frame still shows what it did in this room.
    fn is_in(&self, number: u32, room: u32) -> bool {
        self.frames.get(&number).is_some_and(|f| f.open && f.room == room)
    }

    /// Nobody gets it.
    fn give_up_drag(&mut self) {
        let Some(Held { drag, mods, .. }) = self.drags.held.take() else { return };
        self.drags.stop();
        self.drags.to_page.push((Drag { step: Step::Leave, ..drag.hushed() }, mods, Vec::new()));
        self.out.push(Update::DragTold { effect: 0, dropped: true });
    }

    /// Whoever it was dropped on gets it.
    fn give_out(&mut self) {
        let over = self.drags.over;
        let Some(point) = self.drags.held.as_ref().map(|h| h.drag.point) else { return };
        let point = (point.0 + self.scroll.0, point.1 + self.scroll.1);
        let is_there = |(n, f): (&u32, &Frame)| (f.shown && self.whole(*n).is_some_and(|w| w.place(point).1)).then_some(*n);
        let there: Vec<u32> = self.frames.iter().filter_map(is_there).collect();
        if !is_over(over, &there, |n, outer| self.is_within(n, outer)) {
            return self.give_up_drag();
        }
        let Some(number) = over else {
            let Some(Held { drag, mods, files, .. }) = self.drags.held.take() else { return };
            self.drags.stop();
            self.drags.dropped = Some((None, 0));
            return self.drags.to_page.push((drag, mods, files));
        };
        let Some(room) = self.frames.get(&number).filter(|f| f.open).map(|f| f.room) else { return self.give_up_drag() };
        let Some(Held { drag, mods, files, .. }) = self.drags.held.take() else { return };
        self.drags.stop();
        let left = Drag { step: Step::Leave, ..drag.hushed() };
        if self.drop_in(number, drag, mods, &files) {
            self.drags.dropped = Some((Some(number), room));
        } else {
            self.out.push(Update::DragTold { effect: 0, dropped: true });
        }
        self.drags.to_page.push((left, mods, Vec::new()));
    }

    /// The user has let go of it over this frame.
    fn drop_in(&mut self, number: u32, mut drag: Drag, mods: Mods, files: &[PickedFile]) -> bool {
        let pointer = (drag.point.0 + self.scroll.0, drag.point.1 + self.scroll.1);
        let Some((place, true)) = self.whole(number).map(|w| w.place(pointer)) else { return false };
        let Some(frame) = self.frames.get_mut(&number).filter(|f| f.open) else { return false };
        (frame.pressed, frame.touched) = (Some(Instant::now()), Some(Instant::now()));
        let site = frame.site;
        drag.point = place;
        let files = match self.sites.iter_mut().find(|s| Some(s.number) == site).and_then(|s| s.process.as_mut()) {
            Some(process) => process.desk.drop_files(files),
            None => return false,
        };
        self.pass(number, 0, &Command::Drag { drag: Box::new(drag), mods, files });
        true
    }

    /// What is around a frame says that the drag is over it, or has left it. Where it is and
    /// what may be known of it is taken from what the browser has sent.
    pub(super) fn drag_in(&mut self, number: u32, step: Step) {
        let Some((parent, open, room)) = self.frames.get(&number).map(|f| (f.parent, f.open, f.room)) else { return };
        let Some((mut drag, mods)) = self.drags.now.clone() else { return };
        let pointer = (drag.point.0 + self.scroll.0, drag.point.1 + self.scroll.1);
        let (place, inside) = self.whole(number).map_or(((-1.0, -1.0), false), |w| w.place(pointer));
        match step {
            Step::Over => {
                // Only who was asked can pass that on.
                let Some(asked) = self.drags.asked.filter(|a| a.who == parent) else { return };
                self.drags.asked = Some(Asked { who: Some(number), room, ..asked });
                if !(self.drags.going && open && inside) {
                    if self.drags.answer(Some(number)) {
                        self.out.push(Update::DragTold { effect: 0, dropped: false });
                    }
                    return;
                }
            }
            // It hears that from the browser: it has got it.
            Step::Leave if self.drags.dropped.is_some_and(|d| d.0 == Some(number)) => return,
            Step::Leave => {}
            // What is around it has got it, and takes it to be for the frame. The browser
            // does not.
            Step::Drop => {
                if self.drags.dropped.take_if(|d| d.0 == parent).is_some() {
                    self.out.push(Update::DragTold { effect: 0, dropped: true });
                }
                return;
            }
            Step::Going | Step::End => return,
        }
        (drag.step, drag.point) = (step, place);
        self.pass(number, 0, &Command::Drag { drag: Box::new(drag), mods, files: Vec::new() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn over(all: &mut Drags, x: f32) {
        all.is_at(Drag { point: (x, 0.0), ..Drag::default() }, Mods::default());
    }

    fn held(all: &mut Drags, since: Instant) {
        all.held = Some(Held { drag: Drag::default(), mods: Mods::default(), files: Vec::new(), since });
    }

    #[test]
    fn what_was_dropped_waits_for_the_last_answer() {
        let (mut all, now) = (Drags::default(), Instant::now());
        over(&mut all, 1.0);
        assert_eq!(all.ask(now).map(|d| d.0.point.0), Some(1.0));
        // Only the last place counts.
        over(&mut all, 2.0);
        over(&mut all, 3.0);
        assert!(all.ask(now).is_none());
        held(&mut all, now);
        assert_eq!(all.is_ready(now), None);
        assert!(!all.answer(Some(7)), "it was not asked");
        assert!(all.answer(None));
        assert_eq!(all.is_ready(now), None, "that was about another place");
        assert_eq!(all.ask(now).map(|d| d.0.point.0), Some(3.0));
        assert_eq!((all.is_ready(now), all.waits()), (None, Some(now + HELD)));
        assert!(all.answer(None));
        assert_eq!(all.is_ready(now), Some(true));
    }

    #[test]
    fn it_does_not_wait_for_ever() {
        let (mut all, now) = (Drags::default(), Instant::now());
        over(&mut all, 1.0);
        assert!(all.ask(now).is_some());
        held(&mut all, now);
        assert_eq!((all.is_ready(now + HELD / 2), all.is_ready(now + HELD)), (None, Some(false)));
        all.stop();
        assert_eq!((all.is_ready(now + HELD), all.waits()), (None, None));
        // The answer that comes after all is not one for the next drag.
        over(&mut all, 2.0);
        assert!(all.ask(now).is_none());
        assert!(all.answer(None));
        assert!(all.ask(now).is_some());
    }

    #[test]
    fn who_gets_it_follows_from_where_the_frames_are() {
        // 2 is in 1, 3 is beside them.
        let within = |n: u32, outer: u32| n == outer || (n, outer) == (2, 1);
        assert!(is_over(None, &[], within) && !is_over(None, &[1], within));
        assert!(is_over(Some(1), &[1], within) && !is_over(Some(1), &[1, 2], within));
        assert!(is_over(Some(2), &[1, 2], within) && !is_over(Some(3), &[1, 2], within));
        // One lies above the other: what is around them knows which.
        assert!(is_over(Some(3), &[1, 3], within) && is_over(Some(1), &[1, 3], within));
        assert!(!is_over(Some(1), &[], within));
    }
}
