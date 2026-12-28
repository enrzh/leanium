//! Scrollbars that show while something is scrolled, and what the pointer does
//! to them. They lie over the content and fade: nothing is laid out or painted
//! again for them, and once they are gone nobody wakes up for them.

use std::time::{Duration, Instant};

use lean_ipc::favor::BarStyle;
use lean_paint::{Point, Rect, Scrollbar};

/// Time between two steps of the fading.
const STEP: Duration = Duration::from_millis(16);
/// Part of what is seen that a press beside the thumb scrolls.
const PAGE: f32 = 0.875;

/// A scrollbar to draw over the page. Its opacity follows from the time, see
/// [`opacity`](Self::opacity).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// Colours and width requested by CSS.
    pub style: BarStyle,
    /// What it looks like, but for the opacity.
    pub shape: Scrollbar,
    /// The rest of the page hides what is outside.
    pub clip: Rect,
    /// Places are relative to the viewport, not to the page.
    pub fixed: bool,
    /// When the user scrolled last.
    pub since: Instant,
    /// The pointer is on it, so it stays.
    pub held: bool,
}

impl Bar {
    /// How much is seen of it at a time.
    pub fn opacity(&self, now: Instant) -> f32 {
        if self.held {
            return 1.0;
        }
        Scrollbar::opacity_after(now.saturating_duration_since(self.since).as_secs_f32() * 1000.0)
    }

    /// When it looks different next. `None` once it is gone, and while it is
    /// held.
    pub fn changes_at(&self, now: Instant) -> Option<Instant> {
        let age = now.saturating_duration_since(self.since);
        // It starts to fade when nothing was scrolled for this long.
        let stays = Duration::from_millis(800);
        if self.held || self.opacity(now) <= 0.0 {
            None
        } else if age < stays {
            Some(self.since + stays)
        } else {
            Some(now + STEP)
        }
    }

    /// The same bar elsewhere.
    pub fn moved(mut self, dx: f32, dy: f32) -> Bar {
        for r in [&mut self.shape.area, &mut self.clip] {
            (r.x, r.y) = (r.x + dx, r.y + dy);
        }
        self
    }

    /// The same, seen no further than `to`.
    pub fn clipped(mut self, to: &Rect) -> Bar {
        self.clip = common(&self.clip, to);
        self
    }
}

pub(crate) fn common(a: &Rect, b: &Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect::new(x, y, (a.right().min(b.right()) - x).max(0.0), (a.bottom().min(b.bottom()) - y).max(0.0))
}

/// Something that is scrolled, as it is now.
#[derive(Clone, Copy, Debug)]
pub struct Scrolled {
    /// Colours and width requested by CSS.
    pub style: BarStyle,
    /// What is seen of the content.
    pub area: Rect,
    /// Size of the content.
    pub content: (f32, f32),
    /// Its offset from the top left end.
    pub offset: (f32, f32),
    /// Which ways the user can scroll it.
    pub ways: (bool, bool),
    /// The content is dark.
    pub dark: bool,
}

pub(crate) fn bar_style(
    st: &lean_style::ComputedStyle,
    map: &lean_style::StyleMap,
    id: lean_dom::NodeId,
    body: Option<lean_dom::NodeId>,
) -> BarStyle {
    use lean_style::{Display, ScrollbarWidth};
    let width = st.scroll().scrollbar_width;
    let rgba = |c: lean_style::Rgba| u32::from_be_bytes([c.r, c.g, c.b, c.a]);
    let colors = st.fine().scrollbar_color.as_deref().map(|pair| {
        pair.map(|ink| rgba(ink.resolve(st.text.color)))
    });
    let mut bar = BarStyle {
        hide_vertical: width == ScrollbarWidth::None,
        hide_horizontal: width == ScrollbarWidth::None,
        thin: width == ScrollbarWidth::Thin,
        colors,
        ..Default::default()
    };
    if width != ScrollbarWidth::Auto || colors.is_some() {
        return bar;
    }
    let base = body
        .and_then(|n| map.scrollbar(n))
        .or_else(|| map.scrollbar(id));
    if let Some(p) = base {
        let sizes = [&p.layout.width, &p.layout.height].map(|s| s.resolve(100.0));
        bar.hide_vertical = p.layout.display == Display::None || sizes[0] == Some(0.0);
        bar.hide_horizontal = p.layout.display == Display::None || sizes[1] == Some(0.0);
        bar.sizes = sizes.map(|s| s.map_or(0, |v| v.round().clamp(1.0, 255.0) as u8));
    }
    let [thumb, track] = map.scrollbar_parts(id);
    let [own_thumb, own_track] = body.map(|n| map.scrollbar_parts(n)).unwrap_or_default();
    let (thumb, track) = (own_thumb.or(thumb), own_track.or(track));
    let background = |p: &std::rc::Rc<lean_style::ComputedStyle>| rgba(p.background_color());
    let back = track.or(base).map(background).unwrap_or(0);
    if thumb.is_some() || track.is_some() || back != 0 {
        bar.colors = Some([thumb.map(background).unwrap_or(0x808080ff), back]);
    }
    bar
}

impl Scrolled {
    fn shape(&self, vertical: bool) -> Option<Scrollbar> {
        let style = self.style;
        if (vertical && style.hide_vertical) || (!vertical && style.hide_horizontal) {
            return None;
        }
        let (content, offset, way) = match vertical {
            true => (self.content.1, self.offset.1, self.ways.1),
            false => (self.content.0, self.offset.0, self.ways.0),
        };
        let mut shape = Scrollbar::new(self.area, vertical, content, offset);
        shape.both = self.ways.0 && self.ways.1 && !style.hide_horizontal && !style.hide_vertical;
        shape.dark = self.dark;
        shape.thin = self.style.thin;
        shape.sizes = self.style.sizes;
        shape.thumb().filter(|_| way).map(|_| shape)
    }

    /// The offset with one of its two values changed.
    fn with(&self, vertical: bool, to: f32) -> (f32, f32) {
        if vertical { (self.offset.0, to) } else { (to, self.offset.1) }
    }
}

/// A bar that the user has made appear.
#[derive(Clone, Copy, Debug)]
struct Lit<K> {
    of: K,
    vertical: bool,
    since: Instant,
    held: bool,
}

/// The bars that are seen. `K` names what is scrolled.
#[derive(Debug)]
pub struct Bars<K> {
    lit: Vec<Lit<K>>,
    /// The bar whose thumb is dragged, and where it is held.
    drag: Option<(K, bool, f32)>,
}

impl<K> Default for Bars<K> {
    fn default() -> Self {
        Bars { lit: Vec::new(), drag: None }
    }
}

impl<K: Copy + PartialEq> Bars<K> {
    /// Whether there are none, so that nobody has to look closer.
    pub fn is_empty(&self) -> bool {
        self.lit.is_empty()
    }

    /// Whether a thumb is dragged.
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Forgets all.
    pub fn clear(&mut self) {
        *self = Bars::default();
    }

    /// The user scrolls `of` this way (sideways, up or down).
    pub fn show(&mut self, of: K, ways: (bool, bool), now: Instant) {
        for vertical in [false, true] {
            if if vertical { ways.1 } else { ways.0 } {
                match self.lit.iter_mut().find(|l| l.of == of && l.vertical == vertical) {
                    Some(l) => l.since = now,
                    None => self.lit.push(Lit { of, vertical, since: now, held: false }),
                }
            }
        }
    }

    /// All of them as they are now. `find` knows what is scrolled.
    pub fn all(&mut self, now: Instant, find: impl Fn(K) -> Option<Scrolled>) -> Vec<(K, Bar)> {
        let mut out = Vec::new();
        let drag = self.drag.map(|d| (d.0, d.1));
        self.lit.retain(|l| {
            let held = l.held || drag == Some((l.of, l.vertical));
            let Some(scrolled) = find(l.of) else {
                return false;
            };
            let Some(mut shape) = scrolled.shape(l.vertical) else {
                return false;
            };
            shape.wide = held;
            let bar = Bar {
                style: scrolled.style,
                shape,
                clip: shape.area,
                fixed: false,
                since: l.since,
                held,
            };
            let seen = bar.opacity(now) > 0.0;
            if seen {
                out.push((l.of, bar));
            }
            seen
        });
        if self.drag.is_some_and(|d| !self.lit.iter().any(|l| (l.of, l.vertical) == (d.0, d.1))) {
            self.drag = None;
        }
        out
    }

    /// The pointer is at a point, or nowhere. Returns where a thumb that is
    /// dragged has gone.
    pub fn point(&mut self, at: Option<Point>, now: Instant, find: impl Fn(K) -> Option<Scrolled>) -> Option<(K, (f32, f32))> {
        if let (Some((of, vertical, grip)), Some(at)) = (self.drag, at) {
            let s = find(of)?;
            let shape = s.shape(vertical)?;
            let to = shape.offset_at(if vertical { at.y } else { at.x } - grip);
            self.show(of, (!vertical, vertical), now);
            return Some((of, s.with(vertical, to)));
        }
        for l in &mut self.lit {
            let over = at.is_some_and(|at| find(l.of).and_then(|s| s.shape(l.vertical)).is_some_and(|s| has(&s.track(), at)));
            if l.held && !over {
                l.since = now;
            }
            l.held = over;
        }
        None
    }

    /// The button goes down. `None` if it does not on a bar. Otherwise it is
    /// for the bar until [`release`](Self::release); a press beside the thumb
    /// scrolls by a page at once.
    pub fn press(&mut self, at: Point, now: Instant, find: impl Fn(K) -> Option<Scrolled>) -> Option<Option<(K, (f32, f32))>> {
        let _ = self.all(now, &find);
        let on = |l: &Lit<K>| {
            let s = find(l.of)?;
            let shape = s.shape(l.vertical).filter(|s| has(&s.track(), at))?;
            Some((*l, s, shape))
        };
        let (l, s, shape) = self.lit.iter().rev().find_map(on)?;
        let thumb = Scrollbar { wide: true, ..shape }.thumb()?;
        let (point, start, end) = match l.vertical {
            true => (at.y, thumb.y, thumb.bottom()),
            false => (at.x, thumb.x, thumb.right()),
        };
        self.show(l.of, (!l.vertical, l.vertical), now);
        if (start..end).contains(&point) {
            self.drag = Some((l.of, l.vertical, point - start));
            return Some(None);
        }
        let (seen, content) = match l.vertical {
            true => (shape.area.height, shape.content),
            false => (shape.area.width, shape.content),
        };
        let by = if point < start { -PAGE } else { PAGE } * seen;
        let to = (shape.offset + by).max(0.0).min(content - seen);
        Some(Some((l.of, s.with(l.vertical, to))))
    }

    /// The button is up again.
    pub fn release(&mut self, now: Instant) {
        if let Some((of, vertical, _)) = self.drag.take() {
            self.show(of, (!vertical, vertical), now);
        }
    }
}

fn has(r: &Rect, p: Point) -> bool {
    // Up to the edge, where a pointer stops.
    p.x >= r.x && p.x < r.right() + 2.0 && p.y >= r.y && p.y < r.bottom() + 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(offset: f32) -> Scrolled {
        Scrolled {
            area: Rect::new(0.0, 0.0, 100.0, 204.0),
            content: (100.0, 816.0),
            offset: (0.0, offset),
            ways: (false, true),
            style: BarStyle::default(),
            dark: false,
        }
    }

    #[test]
    fn css_controls_overlay_bars() {
        for (css, vertical, horizontal) in [
            ("div{scrollbar-width:none}", true, true),
            ("div::-webkit-scrollbar{display:none}", true, true),
            ("div::-webkit-scrollbar{width:0}", true, false),
            ("div::-webkit-scrollbar{height:0}", false, true),
            (
                "div{scrollbar-width:thin;scrollbar-color:red blue}",
                false,
                false,
            ),
        ] {
            let html = format!("<!doctype html><style>{css}</style><div></div>");
            let doc = lean_dom::parse_html(html.as_bytes(), None);
            let id = doc
                .descendants(doc.root())
                .find(|&n| doc.tag_name(n) == Some("div"))
                .unwrap();
            let map =
                lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
            let mut s = long(0.0);
            s.style = bar_style(map.get(id).unwrap(), &map, id, None);
            s.content.0 = 400.0;
            s.ways.0 = true;
            assert_eq!(s.shape(true).is_none(), vertical, "{css}");
            assert_eq!(s.shape(false).is_none(), horizontal, "{css}");
            if !vertical && !horizontal {
                assert!(s.shape(true).unwrap().thin);
                assert_eq!(s.style.colors, Some([0xff0000ff, 0x0000ffff]));
            }
        }
    }

    #[test]
    fn viewport_resolves_each_scrollbar_part() {
        let doc = lean_dom::parse_html(b"<!doctype html><style>html::-webkit-scrollbar{display:none}html::-webkit-scrollbar-track{background:blue}body::-webkit-scrollbar-thumb{background:red}</style><body>", None);
        let root = doc.document_element().unwrap();
        let body = doc
            .children(root)
            .find(|&n| doc.tag_name(n) == Some("body"))
            .unwrap();
        let map = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
        let bar = bar_style(map.get(root).unwrap(), &map, root, Some(body));
        assert!(bar.hide_vertical && bar.hide_horizontal);
        assert_eq!(bar.colors, Some([0xff0000ff, 0x0000ffff]));
    }

    #[test]
    fn webkit_bar_geometry_and_colors() {
        let doc = lean_dom::parse_html(
            b"<!doctype html><style>
            ::-webkit-scrollbar{width:13px;height:7px}
            ::-webkit-scrollbar-thumb{background:red}
            ::-webkit-scrollbar-track{background:blue}</style>",
            None,
        );
        let id = doc.document_element().unwrap();
        let map = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800.0, 600.0));
        let mut s = long(0.0);
        s.style = bar_style(map.get(id).unwrap(), &map, id, None);
        assert_eq!(s.style.colors, Some([0xff0000ff, 0x0000ffff]));
        assert_eq!(s.shape(true).unwrap().thumb().unwrap().width, 13.0);
        s.content.0 = 400.0;
        s.ways.0 = true;
        assert_eq!(s.shape(false).unwrap().track().height, 7.0);
    }

    #[test]
    fn a_bar_comes_and_goes() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut bars = Bars::default();
        bars.show(1, (true, true), start);
        let bar = bars.all(start, |_| Some(long(0.0)))[..].first().unwrap().1;
        assert!(bar.shape.vertical && bar.opacity(start) == 1.0);
        assert_eq!(bar.changes_at(start), Some(after(800)));
        assert_eq!(bar.changes_at(after(900)), Some(after(916)));
        assert_eq!((bar.opacity(after(1101)), bar.changes_at(after(1101))), (0.0, None));
        assert!(bars.all(after(1101), |_| Some(long(0.0))).is_empty() && bars.is_empty());
        // One whose content is gone is no more.
        bars.show(1, (false, true), start);
        assert!(bars.all(start, |_| None).is_empty() && bars.is_empty());
    }

    #[test]
    fn it_can_be_dragged_and_pressed() {
        let now = Instant::now();
        let mut bars = Bars::default();
        let at = |y| Point::new(95.0, y);
        assert_eq!(bars.press(at(10.0), now, |_| Some(long(0.0))), None);
        bars.show(7, (false, true), now);
        // It grows under the pointer and stays there.
        assert_eq!(bars.point(Some(at(100.0)), now, |_| Some(long(0.0))), None);
        let later = now + Duration::from_secs(9);
        assert!(bars.all(later, |_| Some(long(0.0)))[0].1.shape.wide);
        // The thumb has 50 of 200 px, for 204 of 816.
        assert_eq!(bars.press(at(12.0), later, |_| Some(long(0.0))), Some(None));
        assert_eq!(bars.point(Some(Point::new(-50.0, 87.0)), later, |_| Some(long(0.0))), Some((7, (0.0, 306.0))));
        assert_eq!(bars.point(Some(at(900.0)), later, |_| Some(long(0.0))), Some((7, (0.0, 612.0))));
        bars.release(later);
        assert_eq!(bars.point(None, later, |_| Some(long(0.0))), None);
        // Beside the thumb.
        assert_eq!(bars.press(at(150.0), later, |_| Some(long(0.0))), Some(Some((7, (0.0, 178.5)))));
        assert_eq!(bars.press(at(5.0), later, |_| Some(long(612.0))), Some(Some((7, (0.0, 433.5)))));
        assert_eq!(bars.press(Point::new(50.0, 10.0), later, |_| Some(long(0.0))), None);
    }
}
