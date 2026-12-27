//! Sliders (`<input type=range>`) and the numbers of `<input type=number>`: the pointer, the
//! arrow keys, and whoever reads the page aloud move them, in the steps that the page gives.

use lean_dom::{atoms as a, Document, NodeId};

use super::super::forms;
use super::super::{connected, Key, Mods, PageSession};

/// A slider that the pointer moves.
pub(super) struct Sliding {
    node: NodeId,
    /// Its value when the button went down.
    before: String,
    /// Horizontal offset from the thumb centre, set on the first pointer sample.
    grab: Option<f32>,
}

fn number(text: &str) -> Option<f64> {
    let text = text.trim();
    let plain = text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'.' | b'-' | b'+' | b'e' | b'E')) && !text.starts_with('+');
    text.parse().ok().filter(|n: &f64| plain && n.is_finite())
}

/// Without what comes from counting in halves: 0.3 and not 0.30000000000000004.
fn rounded(n: f64) -> f64 {
    format!("{n:.14e}").parse().unwrap_or(n)
}

/// The values that a control can have.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Scale {
    least: f64,
    /// Never below `least`.
    most: f64,
    /// 0 for any.
    step: f64,
    /// Where steps begin.
    base: f64,
}

impl Scale {
    fn new(min: Option<&str>, max: Option<&str>, step: Option<&str>, value: Option<&str>, slider: bool) -> Scale {
        let (min, max) = (min.and_then(number), max.and_then(number));
        let (low, high) = if slider { (0.0, 100.0) } else { (f64::MIN, f64::MAX) };
        let least = min.unwrap_or(low);
        let step = match step.map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("any") => 0.0,
            s => s.and_then(number).filter(|s| *s > 0.0).unwrap_or(1.0),
        };
        Scale { least, most: max.unwrap_or(high).max(least), step, base: min.or(value.and_then(number)).unwrap_or(0.0) }
    }

    fn of(doc: &Document, node: NodeId) -> Scale {
        let attr = |name| doc.attr_by_name(node, name);
        Scale::new(attr("min"), attr("max"), attr("step"), attr("value"), is_slider(doc, node))
    }

    /// The value that is closest to this one.
    fn fit(&self, value: f64) -> f64 {
        let value = value.max(self.least).min(self.most);
        if self.step == 0.0 {
            return value;
        }
        let mut near = rounded(self.base + ((value - self.base) / self.step).round() * self.step);
        if near > self.most {
            near = rounded(near - self.step);
        }
        if near < self.least {
            near = rounded(near + self.step);
        }
        // Not if there is no step within the limits, nor for sizes that no number has.
        if (self.least..=self.most).contains(&near) { near } else { value }
    }

    /// The next value above or below.
    fn next(&self, now: f64, up: bool) -> f64 {
        if self.step == 0.0 {
            let by = if self.most - self.least <= 1e300 { (self.most - self.least) / 100.0 } else { 1.0 };
            return rounded(if up { now + by } else { now - by }).max(self.least).min(self.most);
        }
        let at = (now - self.base) / self.step;
        let steps = if up { (at + 1e-7).floor() + 1.0 } else { (at - 1e-7).ceil() - 1.0 };
        let next = rounded(self.base + steps * self.step);
        if !next.is_finite() || up && next > self.most || !up && next < self.least {
            // There is none, or it was outside already.
            return if (self.least..=self.most).contains(&now) { now } else { self.fit(now) };
        }
        next.max(self.least).min(self.most)
    }
}

pub(super) fn is_slider(doc: &Document, node: NodeId) -> bool {
    doc.tag(node) == Some(a::INPUT) && forms::input_type(doc, node).as_deref() == Some("range")
}

fn is_number(doc: &Document, node: NodeId) -> bool {
    doc.tag(node) == Some(a::INPUT) && forms::input_type(doc, node).as_deref() == Some("number")
}

impl PageSession<'_> {
    /// The slider, if it is one that can be used, its values and the one that it has.
    fn slider(&self, node: NodeId) -> Option<(Scale, f64)> {
        self.engine.doc(|d| {
            let usable = d.is_alive(node) && connected(d, node) && is_slider(d, node) && !forms::is_disabled(d, node);
            usable.then(|| {
                let scale = Scale::of(d, node);
                let now = number(&forms::value(d, node)).unwrap_or(scale.least / 2.0 + scale.most / 2.0);
                (scale, scale.fit(now))
            })
        })
    }

    /// Gives a slider this value, or the closest that it can have. Returns whether that is
    /// another one than before.
    fn slide(&mut self, node: NodeId, value: f64) -> bool {
        let Some((scale, now)) = self.slider(node) else { return false };
        let value = scale.fit(value);
        if value == now || !value.is_finite() {
            return false;
        }
        self.set_value(node, Some(&value.to_string()));
        self.fire_plain(node, "input", true);
        true
    }

    /// The same for something that is over with that.
    pub(super) fn slide_to(&mut self, node: NodeId, value: f64) {
        if self.slide(node, value) {
            self.slid(node);
        }
    }

    fn slid(&mut self, node: NodeId) {
        if self.engine.doc(|d| d.is_alive(node) && connected(d, node)) {
            self.fire_plain(node, "change", true);
            self.judge(&[node]);
        }
    }

    /// The button went down on something. Returns whether that is a slider, which goes there.
    pub(super) fn begin_slide(&mut self, node: NodeId) -> bool {
        if self.slider(node).is_none() {
            return false;
        }
        let before = self.engine.doc(|d| forms::value(d, node));
        self.input.sliding = Some(Sliding {
            node,
            before,
            grab: None,
        });
        true
    }

    /// The pointer is there. Returns whether it moves a slider.
    pub(super) fn slide_on(&mut self) -> bool {
        let Some(node) = self.input.sliding.as_ref().map(|s| s.node) else { return false };
        if self.input.buttons & 1 == 0 {
            self.input.sliding = None;
            return false;
        }
        let (Some((scale, now)), Some((r, fixed))) = (self.slider(node), self.rect_of(node)) else {
            return true;
        };
        let (sx, sy) = if fixed { (0.0, 0.0) } else { self.scroll() };
        let (width, height) = {
            let view = self.view.borrow();
            let thumb = view
                .styles
                .as_ref()
                .and_then(|s| s.control_parts(node)[1])
                .map(|s| &**s);
            let width = lean_layout::slider_thumb_width(thumb, r.width);
            let height = lean_layout::slider_thumb_height(thumb, r.height);
            let hidden = thumb.is_some_and(|s| s.layout.display == lean_style::Display::None);
            (width, if hidden { 0.0 } else { height })
        };
        let travel = r.width - width;
        if travel <= 0.0 || scale.most <= scale.least {
            return true;
        }
        let x = self.input.point.0 + sx - r.x - width / 2.0;
        let y = self.input.point.1 + sy - r.y - r.height / 2.0;
        let Some(sliding) = self.input.sliding.as_mut() else {
            return false;
        };
        let grab = if let Some(grab) = sliding.grab {
            grab
        } else {
            let offset = x - travel * ((now - scale.least) / (scale.most - scale.least)) as f32;
            if width > 0.0 && height > 0.0 && offset.abs() <= width / 2.0 && y.abs() <= height / 2.0
            {
                // Even with step=any, a press alone must never round the value.
                sliding.grab = Some(offset);
                return true;
            }
            sliding.grab = Some(0.0);
            0.0
        };
        let part = (x - grab) / travel;
        let part = f64::from(part.clamp(0.0, 1.0));
        self.slide(node, scale.least * (1.0 - part) + scale.most * part);
        true
    }

    /// The button came up.
    pub(super) fn end_slide(&mut self) {
        let Some(Sliding { node, before, .. }) = self.input.sliding.take() else {
            return;
        };
        if self.slider(node).is_some() && self.engine.doc(|d| forms::value(d, node)) != before {
            self.slid(node);
        }
    }

    /// A key for the slider that has the focus.
    pub(super) fn slider_key(&mut self, node: NodeId, key: &Key, mods: Mods) -> bool {
        if mods.ctrl || mods.alt || mods.meta {
            return false;
        }
        let Some((scale, now)) = self.slider(node) else { return false };
        // A tenth of all, but a step at least.
        let far = ((scale.most - scale.least) / 10.0).max(scale.step);
        let to = match key {
            Key::Up | Key::Right => scale.next(now, true),
            Key::Down | Key::Left => scale.next(now, false),
            Key::PageUp => now + far,
            Key::PageDown => now - far,
            Key::Home => scale.least,
            Key::End => scale.most,
            _ => return false,
        };
        self.slide_to(node, to);
        true
    }

    /// The arrows in a field for a number.
    pub(super) fn number_key(&mut self, node: NodeId, key: &Key, mods: Mods) -> bool {
        if mods.shift || mods.ctrl || mods.alt || mods.meta || !matches!(key, Key::Up | Key::Down) || self.input.composing.is_some() {
            return false;
        }
        let new = self.engine.doc(|d| {
            is_number(d, node).then(|| {
                let text = forms::value(d, node);
                (Scale::of(d, node).next(number(&text).unwrap_or(0.0), *key == Key::Up).to_string(), text)
            })
        });
        let Some((new, text)) = new else { return false };
        if new != text {
            self.change_text("insertReplacementText", Some(&new), |t| {
                t.select_all();
                t.insert(&new);
            });
            self.report_change();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_those_of_the_page() {
        let plain = Scale::new(None, None, None, None, true);
        assert_eq!((plain.fit(49.6), plain.fit(-3.0), plain.fit(1e9), plain.fit(f64::NAN)), (50.0, 0.0, 100.0, 0.0));
        assert_eq!((plain.next(5.0, true), plain.next(0.0, false), plain.next(100.0, true)), (6.0, 0.0, 100.0));
        let fine = Scale::new(Some("0"), Some("1"), Some("0.1"), None, true);
        assert_eq!((fine.fit(0.33), fine.next(0.2, true), fine.next(0.3, false)), (0.3, 0.3, 0.2));
        assert_eq!(fine.next(0.2, true).to_string(), "0.3");
        let odd = Scale::new(Some("1"), Some("10"), Some("4"), None, true);
        assert_eq!((odd.fit(10.0), odd.next(9.0, true), odd.next(5.0, false)), (9.0, 9.0, 1.0));
        let any = Scale::new(Some("0"), Some("2"), Some("any"), None, true);
        assert_eq!((any.fit(0.123), any.next(1.0, true)), (0.123, 1.02));
        let free = Scale::new(None, None, None, None, false);
        assert_eq!((free.next(1.5, true), free.next(0.0, false)), (2.0, -1.0));
        let from = Scale::new(Some("5"), None, None, None, false);
        assert_eq!((from.next(0.0, true), from.next(5.0, false)), (5.0, 5.0));
    }

    /// Whatever the page writes, there is a value within the limits, and nothing panics.
    #[test]
    fn hostile_limits() {
        let all = ["", "x", "nan", "inf", "-1e308", "1e308", "0", "-5", "5e-324", "1e-300", "0.1"].map(Some);
        for min in all {
            for max in all {
                for step in all {
                    for slider in [true, false] {
                        let s = Scale::new(min, max, step, Some("3"), slider);
                        for v in [0.0, -1e308, 1e308, 0.5, f64::NAN, f64::INFINITY] {
                            for got in [s.fit(v), s.next(s.fit(v), true), s.next(s.fit(v), false)] {
                                assert!(s.least <= got && got <= s.most, "{s:?} {v} {got}");
                            }
                        }
                    }
                }
            }
        }
    }
}
