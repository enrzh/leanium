//! Text that goes to the left, and lines that go both ways (Arabic or Hebrew beside Latin).
//! What the text itself says about before and after is not what the user sees there: the keys
//! with arrows go by sight, Home and End to where a line begins and ends as it is read, and
//! what is selected can be several pieces of one line.
//!
//! Between a piece that goes to the right and one that goes to the left a place in the text
//! can be seen at two places. Only one of them is shown and used, so an arrow can go past two
//! letters there.
//!
//! SEAM: a whole word is found by the text, on the side that is seen there.

use lean_dom::Boundary;
use lean_style::Direction;

use super::*;

/// Places that are looked at to each side of the caret, in an element that can be edited.
const MOST: usize = 200;
/// Less than that apart is the same place.
const SAME: f32 = 0.1;

/// Whether some of it goes to the left.
pub(super) fn goes_left(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(u32::from(c), 0x590..=0x8ff | 0x200f | 0x202b | 0x202e | 0x2067 | 0xfb1d..=0xfdff | 0xfe70..=0xfefe | 0x10800..=0x10fff | 0x1e800..=0x1efff)
    })
}

/// The area of the characters `from..to`: one rectangle for each line, or more where that goes
/// both ways.
pub(super) fn lines(stops: &[Stop], from: usize, to: usize, within: impl Fn(f32) -> f32) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    let mut piece: Option<(f32, f32)> = None;
    let rect = |s: &Stop, (left, right): (f32, f32), least: f32| {
        let left = within(left);
        Rect::new(left, s.top, (within(right) - left).max(least), s.height)
    };
    let Some(all) = stops.get(from..=to.max(from)) else { return out };
    for pair in all.windows(2) {
        let (s, next) = (&pair[0], &pair[1]);
        let own = (s.x.min(s.end), s.x.max(s.end));
        let joined = piece.filter(|p| own.0 <= p.1 + SAME && own.1 >= p.0 - SAME);
        if let (Some(old), None) = (piece, joined) {
            out.push(rect(s, old, 0.0));
        }
        piece = Some(joined.map_or(own, |p| (p.0.min(own.0), p.1.max(own.1))));
        if (next.top - s.top).abs() > 1.0 {
            // An empty line is seen to be selected, too.
            out.extend(piece.take().map(|p| rect(s, p, 3.0)));
        }
    }
    if let Some(s) = all.last() {
        out.push(rect(s, piece.unwrap_or((s.x, s.x)), 0.0));
    }
    out
}

/// Which of these places of a line, by their number and where they are, is seen next to that of
/// `at` on the left or on the right. Of two at the same place it is the one that is closer in
/// the text.
fn beside(places: &[(usize, f32)], at: usize, left: bool) -> Option<usize> {
    let x = places.iter().find(|p| p.0 == at)?.1;
    let ahead = |p: &&(usize, f32)| if left { x - p.1 > SAME } else { p.1 - x > SAME };
    let away = |p: &(usize, f32)| (p.1 - x).abs();
    let least = places.iter().filter(ahead).map(away).min_by(f32::total_cmp)?;
    let next = places.iter().filter(ahead).filter(|p| away(*p) <= least + SAME);
    next.min_by_key(|p| p.0.abs_diff(at)).map(|p| p.0)
}

impl PageSession<'_> {
    fn reads_left(&self, node: NodeId) -> bool {
        let v = self.view.borrow();
        v.styles.as_ref().and_then(|s| s.get(node)).is_some_and(|s| s.text.direction == Direction::Rtl)
    }

    /// An arrow to the left or right in a field of which some goes to the left. False if that is
    /// not so, and the arrow goes by the text.
    pub(super) fn arrow_in_field(&mut self, left: bool, mods: Mods) -> bool {
        let Some(e) = &self.input.edit else { return false };
        let reads_left = self.reads_left(e.node);
        if !reads_left && !goes_left(e.text.text()) {
            return false;
        }
        if self.is_dirty() {
            self.refresh();
        }
        self.sync_edit();
        let (Some((stops, _)), Some(e)) = (self.stops(), &self.input.edit) else { return false };
        let text = e.text.text();
        let count = |offset: usize| text[..offset].chars().count().min(stops.len() - 1);
        let (sel, at) = (e.text.selection(), count(e.text.caret()));
        let offset = |i: usize| text.char_indices().nth(i).map_or(text.len(), |(i, _)| i);
        // To the start of the text, where a line is read in one way.
        let back = left != reads_left;
        let same = |a: &Stop, b: &Stop| (a.top - b.top).abs() < 1.0;
        let (mut place, mut motion) = (None, None);
        if cfg!(target_os = "macos") && mods.meta {
            motion = Some(if back { Motion::Start } else { Motion::End });
        } else if mods.word() {
            let runs_left = stops.get(at).filter(|_| at + 1 < stops.len()).or_else(|| stops.get(at.checked_sub(1)?)).is_some_and(|s| s.x > s.end);
            motion = Some(if left != runs_left { Motion::WordLeft } else { Motion::WordRight });
        } else if !sel.is_empty() && !mods.shift {
            let (a, b) = (&stops[count(sel.start)], &stops[count(sel.end)]);
            let first = if same(a, b) { (a.x < b.x) == left } else { back };
            place = Some(if first { sel.start } else { sel.end });
        } else {
            let here = stops[at];
            let before = stops[..at].iter().rev().take_while(|s| same(s, &here)).count();
            let after = stops[at..].iter().take_while(|s| same(s, &here)).count();
            let line = at - before..at + after;
            let places: Vec<(usize, f32)> = line.clone().map(|i| (i, stops[i].x)).collect();
            match beside(&places, at, left) {
                Some(to) => place = Some(offset(to)),
                // The first line or the last: it stays.
                None if if back { line.start == 0 } else { line.end == stops.len() } => {}
                // On to the line above or below.
                None => {
                    place = Some(offset(if back { line.start } else { line.end - 1 }));
                    motion = Some(if back { Motion::Left } else { Motion::Right });
                }
            }
        }
        self.input.follows_caret = true;
        self.edit_caret(|t| {
            if let Some(to) = place {
                t.place(to, mods.shift);
            }
            if let Some(motion) = motion {
                t.move_caret(motion, mods.shift);
            }
        });
        true
    }

    /// Whether the lines around a place in a host are read to the left, or `None` if nothing
    /// there goes to the left.
    pub(super) fn way_in_host(&self, host: NodeId, at: Boundary) -> Option<bool> {
        let (element, mixed) = self.engine.doc(|d| {
            let element = std::iter::once(at.node).chain(around(d, at.node)).find(|n| d.is_element(*n)).unwrap_or(host);
            // The part of the host that it is in.
            let whole = std::iter::once(at.node).chain(around(d, at.node)).take_while(|n| *n != host).last().unwrap_or(host);
            (element, goes_left(&d.text_content(whole)))
        });
        let reads_left = self.reads_left(element);
        (reads_left || mixed).then_some(reads_left)
    }

    /// Whether the text at a place in a host goes to the left there.
    pub(super) fn runs_left(&self, host: NodeId, at: Boundary, step: impl Fn(Boundary, bool) -> Option<Boundary>) -> bool {
        let Some(here) = self.caret_rect(host, at) else { return false };
        for back in [false, true] {
            let next = step(at, back).filter(|n| *n != at).and_then(|n| self.caret_rect(host, n));
            if let Some(r) = next.filter(|r| (r.y - here.y).abs() < here.height / 2.0 && (r.x - here.x).abs() > SAME) {
                return (r.x < here.x) != back;
            }
        }
        false
    }

    /// The place in a host that is seen on the left or on the right of another one. `step` goes
    /// one letter on in the text, or back. At the first and the last line it stays.
    pub(super) fn place_beside(&self, host: NodeId, at: Boundary, left: bool, reads_left: bool, step: impl Fn(Boundary, bool) -> Option<Boundary>) -> Option<Boundary> {
        let here = self.caret_rect(host, at)?;
        // The line, from its start to its end.
        let mut line = vec![(at, here.x)];
        for back in [true, false] {
            let mut now = at;
            for _ in 0..MOST {
                let Some(next) = step(now, back).filter(|n| *n != now) else { break };
                now = next;
                let Some(r) = self.caret_rect(host, now) else { continue };
                if (r.y - here.y).abs() >= here.height / 2.0 {
                    break;
                }
                line.push((now, r.x));
            }
            if back {
                line.reverse();
            }
        }
        let own = line.iter().position(|p| p.0 == at)?;
        let places: Vec<(usize, f32)> = line.iter().enumerate().map(|(i, p)| (i, p.1)).collect();
        if let Some(to) = beside(&places, own, left) {
            return line.get(to).map(|p| p.0);
        }
        let back = left != reads_left;
        step(if back { line.first()?.0 } else { line.last()?.0 }, back).or(Some(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `abc` to the right, `DEF` to the left, `gh`: seen as `abcFEDgh`, 10 px each.
    fn mixed() -> Vec<Stop> {
        let stop = |x: f32, end: f32| Stop { x, end, top: 0.0, height: 12.0 };
        let mut all: Vec<Stop> = (0..3).map(|i| stop(i as f32 * 10.0, i as f32 * 10.0 + 10.0)).collect();
        all.extend((0..3).map(|i| stop(60.0 - i as f32 * 10.0, 50.0 - i as f32 * 10.0)));
        all.extend([stop(60.0, 70.0), stop(70.0, 80.0), stop(80.0, 80.0)]);
        all
    }

    #[test]
    fn arrows_go_on_by_sight() {
        let places: Vec<(usize, f32)> = mixed().iter().map(|s| s.x).enumerate().collect();
        let walk = |mut at: usize, left: bool| {
            let mut out = vec![at];
            while let Some(next) = beside(&places, at, left) {
                at = next;
                out.push(at);
            }
            out
        };
        assert_eq!(walk(0, false), [0, 1, 2, 5, 4, 3, 7, 8]);
        assert_eq!(walk(8, true), [8, 7, 6, 4, 5, 2, 1, 0]);
    }

    #[test]
    fn what_is_selected_can_be_two_pieces() {
        let all = mixed();
        let of = |from: usize, to: usize| lines(&all, from, to, |x| x).iter().map(|r| (r.x, r.right())).collect::<Vec<_>>();
        assert_eq!(of(0, 2), [(0.0, 20.0)]);
        assert_eq!(of(1, 4), [(10.0, 30.0), (50.0, 60.0)]);
        assert_eq!(of(0, 8), [(0.0, 30.0), (30.0, 80.0)]);
        assert_eq!(of(4, 4), [(50.0, 50.0)]);
        // Two lines, the first of them empty.
        let line = |top: f32| Stop { x: 0.0, end: 0.0, top, height: 12.0 };
        let two = lines(&[line(0.0), line(20.0)], 0, 1, |x| x);
        assert_eq!(two.iter().map(|r| (r.y, r.width)).collect::<Vec<_>>(), [(0.0, 3.0), (20.0, 0.0)]);
    }

    #[test]
    fn some_text_goes_to_the_left() {
        assert!(goes_left("a \u{5d0}") && goes_left("\u{627}") && !goes_left("a \u{e4} \u{4e2d} \u{1f600}"));
    }
}
