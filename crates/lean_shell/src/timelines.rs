//! Where the timelines of scroll-driven animations are: how much of the range of
//! an animation is behind, for the page as it is scrolled now.

use std::collections::HashMap;
use std::rc::Rc;

use lean_dom::NodeId;
use lean_layout::ScrollBox;
use lean_style::{
    Direction, Display, LengthOrAuto, Line, LineAxis, LineInset, LineScroller, Overflow, RangeEdge, RangeName, Timeline, WritingMode,
};

use crate::places::{carriers, Places};
use crate::shadow::{around, below};

/// So many elements are looked through for a name that `timeline-scope` lets out.
const MAX_SCOPE: usize = 50_000;
/// Less than this cannot be scrolled.
const LEAST: f32 = 0.01;

/// What is found once for all animations of a page as it is now, as many of them may ask for it.
#[derive(Default)]
pub(crate) struct Scopes {
    /// The names of `timeline-scope`.
    names: HashMap<(NodeId, Rc<str>), Option<Source>>,
    /// All that scrolls, once somebody has asked for one of them.
    boxes: Option<HashMap<NodeId, ScrollBox>>,
}

impl Scopes {
    /// The box of an element that scrolls; `all` lists them.
    fn scroller(&mut self, node: NodeId, all: impl FnOnce() -> Vec<ScrollBox>) -> Option<ScrollBox> {
        // Of two for one element the first one counts.
        let boxes = self.boxes.get_or_insert_with(|| all().into_iter().rev().map(|b| (b.node, b)).collect());
        boxes.get(&node).copied()
    }
}

/// What a timeline is about.
#[derive(Clone)]
pub(crate) enum Source {
    /// How far an element is scrolled; the page without one.
    Scroller(Option<NodeId>, LineAxis),
    /// The way of an element through what scrolls it.
    Subject(NodeId, LineAxis, LineInset),
}

/// What is scrolled, along one axis.
struct Port {
    /// Where what is seen begins and ends on the page before anything is scrolled.
    from: f32,
    to: f32,
    /// How far it is scrolled now, and at most.
    at: f32,
    most: f32,
    /// It goes to the left or up.
    back: bool,
}

/// The entry of a list that repeats.
fn nth<T: Clone>(list: &[T], i: usize, initial: T) -> T {
    match list.len() {
        0 => initial,
        n => list.get(i % n).cloned().unwrap_or(initial),
    }
}

impl Places<'_> {
    /// How much of the range of an animation of `node` is behind: below 0 before
    /// it, 1 at its end. `None` if there is no such timeline, or nothing to
    /// scroll there.
    pub fn along(&self, node: NodeId, line: &Line, scopes: &mut Scopes) -> Option<f64> {
        if !self.doc.is_alive(node) || !self.doc.is_connected(node) {
            return None;
        }
        let source = match &line.timeline {
            Timeline::Auto | Timeline::None => return None,
            Timeline::Named(name) => self.named(node, name, scopes)?,
            Timeline::Scroll(LineScroller::Nearest, axis) => Source::Scroller(self.nearest(node), *axis),
            Timeline::Scroll(LineScroller::Root, axis) => Source::Scroller(None, *axis),
            Timeline::Scroll(LineScroller::Own, axis) => Source::Scroller(self.own_port(node)?, *axis),
            Timeline::View(axis, inset) => Source::Subject(node, *axis, inset.clone()),
        };
        let (port, places) = match source {
            Source::Scroller(of, axis) => (self.port(of, axis, scopes)?.0, None),
            Source::Subject(subject, axis, inset) => {
                let (port, across) = self.port(self.nearest(subject), axis, scopes)?;
                let r = self.layout.node_rect_with(subject, &mut self.index.borrow_mut())?;
                let (from, to) = if across { (r.x, r.right()) } else { (r.y, r.bottom()) };
                let start = if port.back { port.to - to } else { from - port.from };
                (port, Some((start, to - from, inset)))
            }
        };
        let size = port.to - port.from;
        // Where each part begins and ends, as offsets of the scroller.
        let part = |name: Option<RangeName>| -> (f32, f32) {
            let Some((start, own, inset)) = &places else { return (0.0, port.most) };
            let less = |v: &LengthOrAuto| v.resolve(size).unwrap_or(0.0);
            // Its start is at the end of what is seen, and at the start of that.
            let (enters, leaves) = (start - (size - less(&inset.1)), start - less(&inset.0));
            let whole = [enters + own, leaves];
            let contain = (whole[0].min(whole[1]), whole[0].max(whole[1]));
            match name {
                None | Some(RangeName::Cover) => (enters, leaves + own),
                Some(RangeName::Contain) => contain,
                Some(RangeName::Entry) => (enters, contain.0),
                Some(RangeName::Exit) => (contain.1, leaves + own),
                Some(RangeName::EntryCrossing) => (enters, enters + own),
                Some(RangeName::ExitCrossing) => (leaves, leaves + own),
                Some(RangeName::Scroll) => (0.0, port.most),
            }
        };
        let edge = |e: &RangeEdge, end: bool| match e {
            RangeEdge::Normal if end => part(None).1,
            RangeEdge::Normal => part(None).0,
            RangeEdge::At(name, at) => {
                let (from, to) = part(*name);
                from + at.resolve(to - from)
            }
        };
        let (from, to) = (edge(&line.start, false), edge(&line.end, true));
        Some(share(port.at, from, to, port.most))
    }

    /// What scrolls an element: `None` for the page.
    pub(crate) fn nearest(&self, node: NodeId) -> Option<NodeId> {
        let mut found = None;
        carriers(self.doc, self.styles, node, |n, _| {
            found = self.own_port(n);
            found.is_none()
        });
        found.flatten()
    }

    /// The same if it is the element itself; `None` if it does not scroll.
    fn own_port(&self, node: NodeId) -> Option<Option<NodeId>> {
        if self.doc.document_element() == Some(node) {
            return Some(None);
        }
        let l = &self.styles.get(node)?.layout;
        let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
        let is_box = !matches!(l.display, Display::Inline | Display::Contents | Display::None);
        let own = is_box && (scrolls(l.overflow_x) || scrolls(l.overflow_y));
        (own && !self.gives_overflow_away(node)).then_some(Some(node))
    }

    /// What is scrolled, and whether that is sideways. `None` if there is nothing to
    /// scroll.
    fn port(&self, of: Option<NodeId>, axis: LineAxis, scopes: &mut Scopes) -> Option<(Port, bool)> {
        let style = of.or_else(|| self.doc.document_element()).and_then(|n| self.styles.get(n))?;
        let upright = style.text.writing_mode == WritingMode::HorizontalTb;
        let across = match axis {
            LineAxis::X => true,
            LineAxis::Y => false,
            LineAxis::Block => !upright,
            LineAxis::Inline => upright,
        };
        let along = |x: f32, y: f32| if across { x } else { y };
        let (from, size, content, offset, mut back) = match of {
            Some(node) => {
                let b = scopes.scroller(node, || self.layout.scroll_boxes())?;
                let back = across && style.text.direction == Direction::Rtl;
                let (from, size) = (along(b.rect.x, b.rect.y), along(b.rect.width, b.rect.height));
                (from, size, along(b.content.width, b.content.height), along(b.offset.x, b.offset.y), back)
            }
            None => {
                let (view, all) = (self.layout.viewport(), self.layout.content_size());
                let from = along(self.start.x, self.start.y);
                let offset = along(self.scroll.0, self.scroll.1) - from;
                (from, along(view.width, view.height), along(all.width, all.height), offset, from > 0.0)
            }
        };
        back |= offset < 0.0;
        let most = content - size;
        if most.is_nan() || most <= LEAST {
            return None;
        }
        let at = offset.abs().min(most);
        Some((Port { from, to: from + size, at, most, back }, across))
    }

    /// The timeline with a name: of the element itself or the next one around it that
    /// gives it, or from inside of one that lets it out for all.
    fn named(&self, node: NodeId, name: &Rc<str>, scopes: &mut Scopes) -> Option<Source> {
        for n in std::iter::once(node).chain(around(self.doc, node)) {
            if let Some(found) = self.declared(n, name) {
                return Some(found);
            }
            let Some(style) = self.styles.get(n) else { continue };
            let scope = &style.motion().timeline_scope;
            if scope.iter().any(|s| s.0.as_deref().is_some_and(|s| s == "all" || s == &**name)) {
                let find = || {
                    let mut all = below(self.doc, n).take(MAX_SCOPE).filter_map(|n| self.declared(n, name));
                    let first = all.next();
                    // With several, nobody knows which one is meant.
                    first.filter(|_| all.next().is_none())
                };
                return scopes.names.entry((n, name.clone())).or_insert_with(find).clone();
            }
        }
        None
    }

    fn declared(&self, node: NodeId, name: &str) -> Option<Source> {
        let m = self.styles.get(node)?.motion();
        let is = |n: &lean_style::AnimationName| n.0.as_deref() == Some(name);
        if let Some(i) = m.scroll_timeline_name.iter().position(is) {
            // Without anything to scroll, there is a timeline that stands still.
            let axis = nth(&m.scroll_timeline_axis, i, LineAxis::Block);
            return Some(Source::Scroller(self.own_port(node).unwrap_or(Some(node)), axis));
        }
        let i = m.view_timeline_name.iter().position(is)?;
        let inset = nth(&m.view_timeline_inset, i, LineInset(LengthOrAuto::Auto, LengthOrAuto::Auto));
        Some(Source::Subject(node, nth(&m.view_timeline_axis, i, LineAxis::Block), inset))
    }
}

/// How much of the way between two offsets is behind.
fn share(at: f32, from: f32, to: f32, most: f32) -> f64 {
    let (at, from, to) = (f64::from(at), f64::from(from), f64::from(to));
    let p = match to > from {
        true => (at - from) / (to - from),
        // Without any way it is before or behind.
        false if at < from => -1.0,
        false => 2.0,
    };
    // Where scrolling ends, an animation that goes on until there still has its effect.
    let ends = (to - f64::from(most)).abs() < 0.5 && at + 0.5 >= to;
    match ends && p > 0.0 && to > from {
        true => p.min(1.0 - 1e-8),
        false => p,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use lean_dom::NodeId;

    use super::{share, Scopes};

    #[test]
    fn what_scrolls_is_listed_once_for_all_animations() {
        let (listed, mut scopes) = (Cell::new(0), Scopes::default());
        for i in 1..100 {
            let all = || {
                listed.set(listed.get() + 1);
                Vec::new()
            };
            assert!(scopes.scroller(NodeId::from_index(i).unwrap(), all).is_none());
        }
        assert_eq!(listed.get(), 1);
    }

    #[test]
    fn a_share_of_the_way() {
        assert_eq!(share(50.0, 0.0, 200.0, 200.0), 0.25);
        assert_eq!(share(50.0, 100.0, 200.0, 900.0), -0.5);
        // It is over there, but not at the end of all.
        assert_eq!(share(200.0, 100.0, 200.0, 900.0), 1.0);
        let last = share(900.0, 0.0, 900.0, 900.0);
        assert!(last < 1.0 && last > 0.999, "{last}");
        assert_eq!((share(1.0, 5.0, 5.0, 9.0), share(5.0, 5.0, 5.0, 9.0)), (-1.0, 2.0));
    }
}
