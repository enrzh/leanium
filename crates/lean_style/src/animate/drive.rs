//! Animations that go along with scrolling. They have no start on the clock:
//! they are held at a time that whoever scrolls says, so that nothing wakes the
//! page for them.

use std::mem::take;

use lean_dom::NodeId;

use super::{exact, Animation, Kind};
use crate::map::StyleMap;
use crate::motion::AnimationPlayState;
use crate::timelines::Line;

impl Animation {
    /// Whether it goes along with something now, not with the clock.
    pub(super) fn is_driven(&self) -> bool {
        self.driven && self.line.is_some()
    }

    pub(super) fn is_paused_by_style(&self) -> bool {
        let paused = AnimationPlayState::Paused;
        matches!(&self.kind, Kind::Css { state, .. } if *state == paused)
    }

    /// Goes to a part of its whole time, or has none. Returns whether it was
    /// elsewhere.
    fn follow(&mut self, at: Option<f64>) -> bool {
        if self.is_paused_by_style() && self.hold.is_some() {
            return false;
        }
        let end = self.timing.end_time();
        let at = at.filter(|p| p.is_finite());
        let hold = at.map(|p| match self.line_node {
            Some((_, start)) => exact((p * end - start) * self.rate),
            None => exact(p.clamp(-1.0, 2.0) * end),
        });
        (self.start, self.waits) = (None, false);
        std::mem::replace(&mut self.hold, hold) != hold
    }
}

impl StyleMap {
    /// Drive a script animation from an explicit scroll source or view subject.
    pub fn follow_timeline(
        &mut self,
        id: super::AnimationId,
        node: NodeId,
        line: Line,
        start: f64,
    ) {
        let Some(all) = &mut self.animations else {
            return;
        };
        let Ok(a) = all.get_mut(id) else { return };
        a.line = Some(std::rc::Rc::new(line));
        a.line_node = Some((node, start));
        a.driven = true;
        a.start = None;
        a.waits = false;
        (all.driven, all.relined) = (true, true);
    }

    /// Whether there are animations that go along with scrolling.
    pub fn has_driven(&self) -> bool {
        self.animations.as_ref().is_some_and(|a| a.driven)
    }

    /// Whether there are new ones since the last [`drive`](Self::drive), or some
    /// go along with something else.
    pub fn is_newly_driven(&self) -> bool {
        self.animations.as_ref().is_some_and(|a| a.relined)
    }

    /// Brings the animations that go along with scrolling where they belong: `at`
    /// says how much of the range is behind, below 0 before it and 1 at its end;
    /// `None` if there is no such timeline. Returns whether one is elsewhere now;
    /// then call [`tick`](Self::tick).
    pub fn drive(&mut self, mut at: impl FnMut(&StyleMap, NodeId, &Line) -> Option<f64>) -> bool {
        let Some(mut all) = self.animations.take() else {
            return false;
        };
        let (mut any, mut moved) = (false, false);
        if take(&mut all.relined) || all.driven {
            for a in all.all.iter_mut().flatten().filter(|a| a.is_driven()) {
                any = true;
                let to = match (a.key.id(), &a.line) {
                    (Some(node), Some(line)) => at(self, a.line_node.map_or(node, |v| v.0), line),
                    _ => None,
                };
                moved |= a.follow(to);
            }
        }
        all.driven = any;
        self.animations = Some(all);
        moved
    }
}
