//! Boxes that are fixed to the viewport, and what of the page is painted over them.
//!
//! A window shows most of them as a picture on top of the page, which stays where it is
//! while the page scrolls. That is wrong for one that something of the page is painted over,
//! such as a picture behind everything: it has to be painted with the page, again for each
//! scroll position. [`LayoutResult::settle_fixed`] finds out which these are.

use std::collections::HashSet;

use lean_paint::{DisplayList, FontContext, Ink, Rect};
use lean_style::Position;

use crate::apart::each_drawn;
use crate::boxes::*;
use crate::paint::{self, Painter};
use crate::{LayoutResult, StickAxis, StickyBox, View};

/// Which boxes that are fixed to the viewport are painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pins {
    All,
    /// Those that something of the page covers.
    Under,
    /// The others.
    Over,
}

/// Of a page with more of them it is not asked first whether it is worth a closer look.
const MOST: usize = 64;

impl Painter<'_> {
    /// Whether to paint this box, which is fixed to the viewport.
    pub fn paints_pin(&self, id: u32) -> bool {
        match self.pins {
            Pins::All => true,
            Pins::Under => self.r.moves.under.borrow().contains(&id),
            Pins::Over => !self.r.moves.under.borrow().contains(&id),
        }
    }

    /// Whether a pin might need page pixels or be covered by the page.
    fn may_cover_pins(&self) -> bool {
        let pins: Vec<&Layer> = self.t.layers.iter().filter(|l| self.pinned(l.id)).collect();
        let glass = |l: &Layer| !self.st(l.id).rare.backdrop_filter.is_empty();
        if pins.len() > MOST || !pins.is_empty() && self.t.layers.iter().any(glass) {
            return true;
        }
        pins.into_iter().any(|l| {
            let mut l = *l;
            loop {
                // The text around it comes after it.
                if l.z < 0 {
                    return true;
                }
                let after = self.layers(l.owner).iter().skip_while(|k| k.id != l.id).skip(1);
                if after.into_iter().any(|k| !self.pinned(k.id) && !self.is_unseen(k)) {
                    return true;
                }
                match self.t.layers.iter().find(|k| k.id == l.owner && k.owner != l.owner) {
                    Some(k) if !self.pinned(k.id) => l = *k,
                    _ => return false,
                }
            }
        })
    }
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    // Boxes that only touch may share a part of a pixel.
    let by = 0.5;
    a.x + by < b.right() && b.x + by < a.right() && a.y + by < b.bottom() && b.y + by < a.bottom()
}

fn covered(drawn: &[(Option<u32>, Rect)], out: &mut HashSet<u32>, mut budget: usize) -> bool {
    // From the last one: what is above a box counts if it is painted with the page.
    let mut above: Vec<Rect> = Vec::new();
    let mut end = drawn.len();
    while end > 0 {
        let pin = drawn[end - 1].0;
        let start = drawn[..end]
            .iter()
            .rposition(|d| d.0 != pin)
            .map_or(0, |i| i + 1);
        let part = &drawn[start..end];
        let below = match pin {
            None => true,
            Some(id) => {
                if !out.contains(&id) {
                    let cost = part.len().saturating_mul(above.len());
                    let Some(left) = budget.checked_sub(cost) else { return false };
                    budget = left;
                }
                out.contains(&id)
                    || part
                        .iter()
                        .any(|(_, r)| above.iter().any(|a| overlap(a, r)))
            }
        };
        if below {
            above.extend(part.iter().map(|d| d.1));
            out.extend(pin);
        }
        end = start;
    }
    true
}

impl LayoutResult {
    fn has_fixed(&self) -> bool {
        !self.tree.layers.is_empty() && self.styles.iter().any(|s| s.layout.position == Position::Fixed)
    }

    /// The boxes that something of the page is painted over, in a window at `viewport`.
    fn covered_pins(&self, fonts: &FontContext, viewport: Rect) -> HashSet<u32> {
        let mut out = HashSet::new();
        if !self.has_fixed() {
            return out;
        }
        let mut p = paint::painter(self, fonts, &View::of(viewport), None);
        if !p.may_cover_pins() {
            return out;
        }
        p.marks_pins = true;
        p.draw();
        let list = std::mem::take(&mut p.list);

        let mut drawn: Vec<(Option<u32>, Rect)> = Vec::new();
        each_drawn(
            &list,
            &mut Ink::new(fonts),
            |_, _| true,
            |_, pin, r, command| {
                // A separate fixed surface cannot sample the scrolling page.
                // Keep the entire pin in order, including earlier pins it covers.
                if matches!(command, lean_paint::Command::Backdrop(_)) {
                    out.extend(pin);
                }
                drawn.push((pin, r));
            },
        );
        if !covered(&drawn, &mut out, 1 << 20) {
            // Keep the entire stacking order in the page on expensive scenes.
            out.extend(p.t.layers.iter().filter(|l| p.pinned(l.id)).map(|l| l.id));
        }
        out
    }

    /// Finds out which boxes that are fixed to the viewport something of the page is painted
    /// over while the window is at `viewport`. From then on views without fixed boxes have these,
    /// and [`display_fixed`](Self::display_fixed) has the others. Returns whether they are
    /// others than before. Costs next to nothing if the order of the layers rules it out.
    pub fn settle_fixed(&self, fonts: &FontContext, viewport: Rect) -> bool {
        let new = self.covered_pins(fonts, viewport);
        let mut old = self.moves.under.borrow_mut();
        let differs = *old != new;
        *old = new;
        differs
    }

    /// Whether [`settle_fixed`](Self::settle_fixed) would find others now.
    pub fn unsettles_fixed(&self, fonts: &FontContext, viewport: Rect) -> bool {
        let new = self.covered_pins(fonts, viewport);
        *self.moves.under.borrow() != new
    }

    /// Records the boxes that are fixed to the viewport and lie on top of the page, without the
    /// page, in the coordinates of a window of this size.
    pub fn display_fixed(&self, fonts: &FontContext, width: f32, height: f32) -> DisplayList {
        // Page commands can follow a pin or wrap it. Removing their count
        // from the front of the list could strip the pin's own transform.
        let area = Rect::new(0.0, 0.0, width, height);
        let mut p = paint::painter(self, fonts, &View::of(area), None);
        p.pins = Pins::Over;
        p.draw();
        let mut list = std::mem::take(&mut p.list);
        list.shrink_to_fit();
        list
    }

    /// The place of those that are painted with the page: like a sticky box, they are somewhere
    /// else on it after scrolling.
    pub(crate) fn under_place(&self, viewport: Rect) -> Option<StickyBox> {
        let axis = |at: f32, size: f32| StickAxis { at, size, start: None, end: None, hold: (at, at + size) };
        (!self.moves.under.borrow().is_empty()).then(|| StickyBox {
            part: None,
            rect: viewport,
            top: viewport.y,
            bottom: viewport.bottom(),
            axes: Some([axis(viewport.x, viewport.width), axis(viewport.y, viewport.height)]),
        })
    }
}

#[cfg(test)]
mod tests {
    use lean_paint::{Color, Command};

    use super::*;
    use crate::tests::{fonts, page};

    #[test]
    fn disjoint_pins_exhaust_the_comparison_budget() {
        let mut drawn = vec![(Some(1), Rect::new(0.0, 0.0, 1.0, 1.0)); 10];
        drawn.extend([(None, Rect::new(5.0, 5.0, 1.0, 1.0)); 10]);
        assert!(!covered(&drawn, &mut HashSet::new(), 99));
        assert!(covered(&drawn, &mut HashSet::new(), 100));
    }

    const RED: Color = Color::rgb(255, 0, 0);

    /// Whether the red box is on the page, and whether it is on top of it.
    fn places(html: &str, scroll: f32) -> (bool, bool) {
        let p = page(html);
        let window = Rect::new(0.0, scroll, 800.0, 600.0);
        p.out.settle_fixed(&fonts(), window);
        let red = |l: &DisplayList| l.commands().iter().any(|c| matches!(c, Command::FillRect(_, c) if *c == RED));
        let view = View { viewport: window, clip: window, fixed: false };
        (red(&p.out.display_view(&fonts(), &view)), red(&p.out.display_fixed(&fonts(), 800.0, 600.0)))
    }

    #[test]
    fn fixed_translation_survives_the_enclosing_opacity_group() {
        let p = page(
            "<div style='opacity:.8;isolation:isolate;background:blue;height:3000px'>\
             <div style='position:fixed;top:0;left:50%;width:100%;height:60px;\
             transform:translateX(-50%);background:red'></div></div>",
        );
        let list = p.out.display_fixed(&fonts(), 800.0, 600.0);
        assert_eq!(list.drawn_areas(), vec![Rect::new(0.0, 0.0, 800.0, 60.0)]);
        assert!(matches!(
            list.commands().first(),
            Some(Command::PushOpacity(_))
        ));
        assert!(matches!(list.commands().last(), Some(Command::PopLayer)));
    }

    #[test]
    fn a_fixed_bar_escapes_the_menu_only_when_fixed_to_the_viewport() {
        for (effect, width) in [("", 800.0), ("transform:translateX(0)", 80.0)] {
            let p = page(&format!(
                "<div style='position:fixed;top:0;left:0;width:80px;height:200px;overflow:auto;{effect}'>\
                 <div style='position:fixed;top:0;left:0;width:800px;height:60px;background:red'></div></div>"
            ));
            let list = p.out.display_fixed(&fonts(), 800.0, 600.0);
            assert_eq!(list.drawn_areas(), vec![Rect::new(0.0, 0.0, width, 60.0)]);
        }
    }

    #[test]
    fn a_fixed_box_is_on_the_page_only_if_something_is_over_it() {
        const TOP: (bool, bool) = (false, true);
        const PAGE: (bool, bool) = (true, false);
        let all = "position:fixed;inset:0;background:#ff0000";
        let bar = "position:fixed;top:0;left:0;width:800px;height:50px;background:#ff0000";
        let text = "<div style='height:3000px'>text</div>";
        assert_eq!(places(&format!("<div style='{all}'></div>{text}"), 0.0), TOP);
        // Pictures behind the page.
        assert_eq!(places(&format!("<div style='{all};z-index:-1'></div>{text}"), 0.0), PAGE);
        assert_eq!(places(&format!("<div style='{all}'></div><div style='position:relative'>{text}</div>"), 0.0), PAGE);
        // Inside of a stacking context below another one.
        let nested = format!("<div style='position:relative;z-index:1'><div style='{all}'></div></div><div style='position:relative;z-index:2'>{text}</div>");
        assert_eq!(places(&nested, 0.0), PAGE);
        // Nothing can be seen of what is over it.
        assert_eq!(places(&format!("<div style='{bar}'></div>{text}<div style='position:absolute;top:0;width:9px;height:9px'></div>"), 0.0), TOP);
        // Only at some places of the page.
        let late = format!("<div style='{bar}'></div>{text}<div style='position:absolute;top:1000px;width:90px;height:90px;background:blue'></div>");
        assert_eq!(places(&late, 0.0), TOP);
        assert_eq!(places(&late, 1000.0), PAGE);
        assert_eq!(places(&late, 2000.0), TOP);
    }

    #[test]
    fn a_fixed_box_under_one_on_the_page_is_there_as_well() {
        // Blue is under the picture, and that under the text.
        let p = page(
            "<div style='position:fixed;inset:0;background:blue'></div><div style='position:fixed;inset:0;background:#ff0000'></div>\
             <div style='position:relative'>text</div><div style='position:fixed;top:300px;width:9px;height:9px;background:lime'></div>",
        );
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        assert!(p.out.settle_fixed(&fonts(), window));
        assert!(!p.out.settle_fixed(&fonts(), window) && !p.out.unsettles_fixed(&fonts(), window));
        let fills = |l: &DisplayList| l.commands().iter().filter(|c| matches!(c, Command::FillRect(..))).count();
        let view = View { viewport: window, clip: window, fixed: false };
        assert_eq!((fills(&p.out.display_view(&fonts(), &view)), fills(&p.out.display_fixed(&fonts(), 800.0, 600.0))), (2, 1));
        // It goes with the window.
        assert_eq!(p.out.sticky_boxes(&fonts(), window).len(), 1);
    }
}
