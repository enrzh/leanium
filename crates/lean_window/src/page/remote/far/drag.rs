//! Drags over far frames and out of them. The process around a frame says when a drag is over
//! that, as with the pointer. What is dragged it does not say: the browser gives that to the
//! frame itself, when the user lets go of it there. The process around it never gets it then.

use lean_ipc::drag::{Drag, Step};
use lean_shell::session::PickedFile;

use super::*;

/// Who has to do with the drag that goes on.
#[derive(Default)]
pub(super) struct Drags {
    /// The frame that it has begun in, or none for the page.
    source: Option<u32>,
    /// The frame that it is over by what is around that, or none.
    over: Option<u32>,
    /// The frame that has got it, until that says what it did.
    dropped: Option<u32>,
    /// What the page was sent last, without the data.
    now: Option<(Drag, Mods)>,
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
            self.drags = Drags { source: who, ..Drags::default() };
        }
        held
    }

    /// Whether a frame, or the page, may say what it would do with a drag, or has done.
    pub(in crate::page::remote) fn drag_told(&mut self, who: Option<u32>, dropped: bool) -> bool {
        match (dropped, self.drags.dropped) {
            (true, Some(number)) => {
                if who == Some(number) {
                    self.drags.dropped = None;
                }
                who == Some(number)
            }
            (true, None) => who.is_none(),
            (false, _) => who == self.drags.over,
        }
    }

    /// Takes what the browser says of a drag, as far as it is for a frame. Returns what is left
    /// for the page.
    pub(in crate::page::remote) fn drag(&mut self, mut drag: Drag, mods: Mods, files: &[PickedFile]) -> Option<Drag> {
        self.pointer = (drag.point, mods);
        match drag.step {
            Step::Over => {
                drag = drag.hushed();
                self.drags.now = Some((drag.clone(), mods));
            }
            Step::Leave => drag = drag.hushed(),
            Step::Drop => {
                let Some(over) = self.drags.over.take() else { return Some(drag) };
                let left = Drag { step: Step::Leave, ..drag.hushed() };
                if self.drop_in(over, drag, mods, files) {
                    self.drags.dropped = Some(over);
                } else {
                    self.out.push(Update::DragTold { effect: 0, dropped: true });
                }
                return Some(left);
            }
            Step::Going | Step::End => {
                let source = self.drags.source;
                if drag.step == Step::End {
                    self.drags = Drags::default();
                }
                let Some(source) = source else { return Some(drag) };
                if let Some(whole) = self.whole(source) {
                    drag.point = whole.place((drag.point.0 + self.scroll.0, drag.point.1 + self.scroll.1)).0;
                }
                self.pass(source, 0, &Command::Drag { drag: Box::new(drag), mods, files: Vec::new() });
                return None;
            }
        }
        Some(drag)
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
        let Some((mut drag, mods)) = self.drags.now.clone() else { return };
        let pointer = (drag.point.0 + self.scroll.0, drag.point.1 + self.scroll.1);
        let Some((place, inside)) = self.whole(number).map(|w| w.place(pointer)) else { return };
        if self.frames.get(&number).is_none_or(|f| !f.open) {
            return;
        }
        match step {
            Step::Over if inside => self.drags.over = Some(number),
            Step::Leave => {
                if self.drags.over.is_some_and(|o| self.is_within(o, number)) {
                    self.drags.over = None;
                }
                // It hears that from the browser: it has got it.
                if self.drags.dropped == Some(number) {
                    return;
                }
            }
            _ => return,
        }
        (drag.step, drag.point) = (step, place);
        self.pass(number, 0, &Command::Drag { drag: Box::new(drag), mods, files: Vec::new() });
    }
}
