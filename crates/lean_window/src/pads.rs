//! In the process of a page: the boxes that do not scroll with it, each painted as a
//! picture of its own. `position: fixed` boxes stay in the window ([`fixed`]); `sticky`
//! ones are moved by the window, as the layers of a page without a process, if nothing
//! that is painted later covers them; so are elements of which only `transform` and
//! `opacity` are animated, but the page says where they are. The others are painted with the rows, which are sent
//! again when one of them is in another place. So is one with a frame of another site in
//! it, as only the rows can show that where it is then.

use std::rc::Rc;

use lean_ipc::pad::{Axis, Moves, Pad, MAX_BYTES, MAX_PADS, MAX_SIDE};
use lean_layout::{Apart, LayoutResult, Moving, StickAxis, StickyBox, View};
use lean_paint::{Color, DeviceRect, DisplayList, FontContext, ImageId, RasterAssets, Rasterizer, Rect};
use lean_shell::session::PageSession;
use lean_shell::Viewport;

use crate::far_page::cover;
use crate::fixed;
use crate::moving::{cost, region};
use crate::page::{swept, PICTURES};
use crate::scene::MovingLayer;

/// Most boxes that stick or are animated and have a picture of their own. The rest is for fixed ones.
const MAX_MOVING: usize = MAX_PADS / 2;

/// What is painted, with white where far frames are in the second.
struct Shown {
    list: DisplayList,
    assets: RasterAssets,
    white: Option<(DisplayList, RasterAssets)>,
}

struct Drawn {
    pad: Pad,
    scale: f32,
    shown: Rc<Shown>,
    /// Pictures in it have other pixels since.
    stale: bool,
}

/// What does not scroll, as it was in the layout that was sent last.
#[derive(Default)]
pub struct Pads {
    window: Rect,
    sticky: Vec<StickyBox>,
    /// Those of them that are not on the page.
    apart: Vec<Apart>,
    drawn: Vec<Drawn>,
    last: u32,
}

fn meet(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

fn css(r: DeviceRect, scale: f32) -> Rect {
    Rect::new((r.x - 1) as f32 / scale, (r.y - 1) as f32 / scale, (r.width + 2) as f32 / scale, (r.height + 2) as f32 / scale)
}

fn device(pad: &Pad) -> DeviceRect {
    DeviceRect { x: pad.at.0, y: pad.at.1, width: pad.size.0, height: pad.size.1 }
}

impl Pads {
    /// The part of the page that the rows are painted for.
    pub fn window(&self) -> Rect {
        self.window
    }

    /// The page without what has a picture of its own.
    pub fn without(&self, result: &LayoutResult, fonts: &FontContext, view: &View) -> DisplayList {
        if self.apart.is_empty() { result.display_view(fonts, view) } else { result.display_without(fonts, view, &self.apart) }
    }

    /// These images look different.
    pub fn outdate(&mut self, images: &[ImageId]) {
        for d in &mut self.drawn {
            let list = &d.shown.list;
            d.stale |= !list.tiled_images().is_empty() || list.images().iter().any(|i| images.contains(&i.image));
        }
    }

    /// Those that stick and are painted with the page.
    fn stuck<'a>(&'a self, all: &'a [StickyBox]) -> impl Iterator<Item = &'a StickyBox> {
        all.iter().filter(|b| b.part.is_none_or(|p| !self.apart.iter().any(|a| (a.node, a.part) == p)))
    }

    /// Whether one that is painted with the page and can be seen is somewhere else now.
    pub fn have_moved(&self, session: &PageSession<'_>) -> bool {
        let (x, y) = session.scroll();
        if (x, y) == (self.window.x, self.window.y) {
            return false;
        }
        let window = Rect { x, y, ..self.window };
        if session.paint(|result, fonts, _| result.unsettles_fixed(fonts, window)) == Some(true) {
            return true;
        }
        if self.stuck(&self.sticky).next().is_none() {
            return false;
        }
        let now = session.paint(|result, fonts, _| result.sticky_boxes(fonts, window)).unwrap_or_default();
        let seen = |b: &StickyBox| b.top < window.bottom() && b.bottom > window.y;
        let mut pairs = self.stuck(&self.sticky).zip(self.stuck(&now));
        pairs.any(|(a, b)| a != b && (seen(a) || seen(b)))
    }

    /// Finds out what does not scroll in the layout as it is now. Rows are painted without
    /// it from then on.
    pub fn record(&mut self, session: &PageSession<'_>, viewport: Viewport) -> Vec<Pad> {
        let old = std::mem::take(&mut self.drawn);
        self.apart.clear();
        self.sticky.clear();
        session.set_apart([]);
        self.window = Rect::new(0.0, 0.0, viewport.width, viewport.height);
        if session.fills_screen() {
            // That is fixed and painted with the rows, with the page at its top.
            return Vec::new();
        }
        (self.window.x, self.window.y) = session.scroll();
        let window = self.window;
        session.paint(|result, fonts, _| result.settle_fixed(fonts, window));
        let scale = viewport.device_pixel_ratio;
        let far = session.far_frames();
        let mut all = self.record_moving(session, scale, &far);
        // The page is not painted again when one of these moves by itself.
        session.set_apart(self.apart.iter().filter(|a| !a.sticky).map(|a| (a.node, a.part)));
        self.record_fixed(session, viewport, &far, &mut all);
        let mut room = MAX_BYTES;
        for (mut pad, shown) in all {
            // Only a window that is larger than any display gets here with too much.
            let Some(left) = room.checked_sub(pad.bytes()).filter(|_| self.drawn.len() < MAX_PADS) else { continue };
            room = left;
            pad.look = match old.iter().find(|d| is_same(d, &pad, &shown, scale)) {
                Some(d) => d.pad.look,
                None => {
                    self.last = self.last.wrapping_add(1);
                    self.last
                }
            };
            self.drawn.push(Drawn { pad, scale, shown, stale: false });
        }
        self.drawn.iter().map(|d| d.pad.clone()).collect()
    }

    fn record_moving(&mut self, session: &PageSession<'_>, scale: f32, far: &[lean_ipc::far_frame::Place]) -> Vec<(Pad, Rc<Shown>)> {
        let window = self.window;
        self.sticky = session.paint(|result, fonts, _| result.sticky_boxes(fonts, window)).unwrap_or_default();
        let has_far = far.iter().any(|p| !p.fixed);
        // A far frame is all that looks different with white in its place.
        let holds = |m: &Moving| {
            let (mut black, mut white) = (m.list.clone(), m.list.clone());
            session.nest_frames(&mut black);
            session.nest_frames_on_white(&mut white);
            white.changed_area(&black).is_some()
        };
        self.apart = self.sticky.iter().filter_map(Apart::sticky).collect();
        // A box that sticks as well is painted with the page when it fades.
        let sticks = |a: &Apart| self.sticky.iter().any(|b| b.part == Some((a.node, a.part)));
        let animated: Vec<Apart> = session.may_be_apart().into_iter().filter(|a| !sticks(a)).collect();
        self.apart.extend(animated);
        let mut lift = true;
        while !self.apart.is_empty() {
            let split = session.paint(|result, fonts, _| {
                // One answer for all rows.
                let size = result.content_size();
                let animated = self.apart.iter().map(|a| a.reach).filter(|r| r.height > 0.0);
                let reach = self.sticky.iter().map(swept).chain(animated).fold((f32::INFINITY, f32::NEG_INFINITY), |(t, b), r| (t.min(r.y), b.max(r.bottom())));
                let (top, bottom) = (reach.0.max(0.0), reach.1.min(size.height.max(window.height)));
                let clip = Rect::new(0.0, top, size.width.max(window.width), (bottom - top).max(0.0));
                let view = View { viewport: window, clip, fixed: false };
                match lift {
                    true => result.split_lifting(fonts, &view, &self.apart).moving,
                    false => result.split(fonts, &view, &self.apart).moving,
                }
            });
            lift = false;
            let moving = split.unwrap_or_default();
            // Small things that are over them go along.
            for m in &moving {
                if !self.apart.iter().any(|a| (a.node, a.part) == (m.node, m.part)) {
                    self.apart.push(Apart { node: m.node, part: m.part, sticky: false, reach: m.area });
                }
            }
            self.apart.retain(|a| moving.iter().any(|m| (m.node, m.part) == (a.node, a.part)));
            let mut keep = self.can_move(&moving, scale);
            if has_far {
                keep.retain(|k| moving.iter().any(|m| (m.node, m.part) == *k && !holds(m)));
            }
            if keep.len() == moving.len() {
                return moving.into_iter().filter_map(|m| moving_pad(session, m, scale)).collect();
            }
            // What is on the page now may cover some of the rest.
            self.apart.retain(|a| keep.contains(&(a.node, a.part)));
        }
        Vec::new()
    }

    /// Which can really move on top of the page.
    fn can_move(&self, moving: &[Moving], scale: f32) -> Vec<(lean_dom::NodeId, lean_style::AnimatedPart)> {
        // Those that stay on the page are somewhere else later, and it is not known which of
        // the two is above the other.
        let moves = |b: &&StickyBox| b.axes.is_none_or(|a| a.iter().any(|a| a.range() != (0.0, 0.0)));
        let stuck: Vec<Rect> = self.stuck(&self.sticky).filter(moves).map(swept).collect();
        let free = |m: &&Moving| {
            let sticks = self.sticky.iter().find(|b| b.part == Some((m.node, m.part))).map(swept);
            let own = sticks.or_else(|| self.apart.iter().find(|a| (a.node, a.part) == (m.node, m.part)).map(|a| a.reach));
            own.is_some_and(|own| !stuck.iter().any(|s| meet(s, &own)))
        };
        let mut room = PICTURES;
        let fits = |m: &&Moving| {
            let r = region(m.area, scale);
            let left = room.checked_sub(cost(m.area, scale)).filter(|_| r.width <= MAX_SIDE && r.height <= MAX_SIDE);
            room = left.unwrap_or(room);
            left.is_some()
        };
        let mut can: Vec<&Moving> = moving.iter().filter(|m| !m.fixed).filter(free).collect();
        // These would be missed the most.
        can.sort_by_key(|m| m.stick.is_none());
        let can = can.into_iter().filter(fits);
        can.take(MAX_MOVING).map(|m| (m.node, m.part)).collect()
    }

    fn record_fixed(&self, session: &PageSession<'_>, viewport: Viewport, far: &[lean_ipc::far_frame::Place], all: &mut Vec<(Pad, Rc<Shown>)>) {
        let boxes = session.fixed_boxes();
        let recorded = session.paint(|result, fonts, _| fixed::record(result, fonts, &boxes, viewport)).flatten();
        let Some((parts, list)) = recorded else { return };
        let scale = viewport.device_pixel_ratio;
        let far: Vec<Rect> = far.iter().filter(|p| p.fixed).map(|p| Rect::new(p.clip[0], p.clip[1], p.clip[2], p.clip[3])).collect();
        let Some(shown) = nested(session, list, !far.is_empty()) else { return };
        for part in parts {
            let (Ok(width), Ok(height)) = (u32::try_from(part.w), u32::try_from(part.h)) else { continue };
            let mut pad = Pad { look: 0, holes: false, at: (part.x, part.y), size: (width, height), moves: None };
            let area = css(device(&pad), scale);
            pad.holes = far.iter().any(|f| meet(f, &area));
            all.push((pad, shown.clone()));
        }
    }

    /// Paints one: its size and pixels, premultiplied. `None` if there is nothing to see.
    pub fn paint(&self, rasterizer: &Rasterizer, index: u32) -> Option<((u32, u32), Vec<u8>)> {
        let d = self.drawn.get(index as usize)?;
        let render = |list: &DisplayList, assets: &RasterAssets| {
            let pixmap = rasterizer.render_region(list, assets, d.scale, Color::TRANSPARENT, device(&d.pad)).ok()?;
            Some(pixmap.data().to_vec())
        };
        let mut pixels = render(&d.shown.list, &d.shown.assets)?;
        if let Some((list, assets)) = d.shown.white.as_ref().filter(|_| d.pad.holes) {
            // The browser has the rest of the picture. Black without alpha is nothing.
            cover(&mut pixels, &render(list, assets)?);
        }
        (d.pad.holes || pixels.iter().any(|v| *v != 0)).then_some((d.pad.size, pixels))
    }

    /// Paints a part of one that stays where it is, at another scale: at `region` of the
    /// window as it is then. `None` if there is none, or if frames of other sites are in it.
    pub fn paint_sharp(&self, rasterizer: &Rasterizer, region: DeviceRect, scale: f32) -> Option<Vec<u8>> {
        // Its own pixels come from rounding.
        let (x, y) = ((region.x as f32 + region.width as f32 / 2.0) / scale, (region.y as f32 + region.height as f32 / 2.0) / scale);
        let holds = |d: &&Drawn| {
            let at = css(device(&d.pad), d.scale);
            d.pad.moves.is_none() && x >= at.x && x < at.right() && y >= at.y && y < at.bottom()
        };
        let d = self.drawn.iter().find(holds).filter(|d| !d.pad.holes)?;
        let pixmap = rasterizer.render_region(&d.shown.list, &d.shown.assets, scale, Color::TRANSPARENT, region).ok()?;
        Some(pixmap.data().to_vec())
    }
}

/// Whether one has been sent that looks the same.
fn is_same(old: &Drawn, pad: &Pad, shown: &Shown, scale: f32) -> bool {
    let id = |p: &Pad| p.moves.as_ref().map(|m| m.id);
    let alike = !old.stale && old.scale == scale && (old.pad.at, old.pad.size, old.pad.holes, id(&old.pad)) == (pad.at, pad.size, pad.holes, id(pad));
    alike && !shown.list.changed_parts(&old.shown.list, &[css(device(pad), scale)]).contains(&true)
}

/// Puts what frames show into the list.
fn nested(session: &PageSession<'_>, mut list: DisplayList, has_far: bool) -> Option<Rc<Shown>> {
    session.paint(|_, fonts, images| {
        let white = has_far.then(|| {
            let mut list = list.clone();
            session.nest_frames_on_white(&mut list);
            let assets = RasterAssets::new(&list, fonts, images);
            (list, assets)
        });
        session.nest_frames(&mut list);
        list.shrink_to_fit();
        let assets = RasterAssets::new(&list, fonts, images);
        Rc::new(Shown { list, assets, white })
    })
}

fn moving_pad(session: &PageSession<'_>, m: Moving, scale: f32) -> Option<(Pad, Rc<Shown>)> {
    let r = region(m.area, scale);
    let axis = |a: StickAxis| Axis { at: a.at, size: a.size, start: a.start, end: a.end, hold: a.hold };
    let moves = Moves {
        id: MovingLayer::id_of(m.node, m.part),
        matrix: [m.matrix.a, m.matrix.b, m.matrix.c, m.matrix.d, m.matrix.e, m.matrix.f],
        stick: m.stick.map(|axes| axes.map(axis)),
        opacity: m.opacity,
        clip: m.clip.map(|c| [c.x, c.y, c.width, c.height]),
    };
    let pad = Pad { look: 0, holes: false, at: (r.x, r.y), size: (r.width, r.height), moves: Some(moves) };
    Some((pad, nested(session, m.list, false)?))
}
