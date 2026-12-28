//! Elements that move without the page being painted again.
//!
//! An animation of `transform` or `opacity` changes nothing but where and how
//! strongly an element is drawn. [`LayoutResult::display_apart`] records such
//! elements in lists of their own, as far as nothing is painted over them, and
//! [`LayoutResult::move_layer`] takes over the values of the next frame.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lean_dom::NodeId;
use lean_paint::{Affine, Command, DisplayList, Filter, FontContext, Ink, Point, Rect, TextRun};
use lean_style::{AnimatedPart, ComputedStyle, Position};

use crate::boxes::*;
use crate::finish::{is_item, stacks, transform};
use crate::paint::Painter;
use crate::paint_box::intersect;
use crate::{build, paint, LayoutResult, StickAxis, StickyBox, View};

/// An element that moves, or a part of one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Apart {
    /// The element.
    pub node: NodeId,
    /// What of it: the element itself, `::before`, `::after` or `::backdrop`.
    pub part: AnimatedPart,
    /// It is a `position: sticky` box that is to be recorded where it is
    /// without sticking, for a window that moves it when it scrolls. See
    /// [`Moving::stick`].
    pub sticky: bool,
    /// All that it may touch while it is animated, in page coordinates, for a
    /// sticky one without sticking. How far that moves it is known here: if
    /// nothing else does, this is an empty rectangle.
    pub reach: Rect,
}

impl Apart {
    /// For a box that only sticks; `None` for a part of a line.
    pub fn sticky(b: &StickyBox) -> Option<Apart> {
        b.part.map(|(node, part)| Apart {
            node,
            part,
            sticky: true,
            reach: NOWHERE,
        })
    }
}

/// Why an element stays on the page; see [`LayoutResult::split`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stays {
    /// Something that is painted later touches what it can reach.
    Covered,
    /// Something around it has a transform, an opacity below 1, a filter, a
    /// mask or a blend mode.
    Effect,
    /// It is cut off by something that is no rectangle, or has a `clip`.
    Clip,
    /// It has a blend mode.
    Blend,
    /// It or something inside of it has a `backdrop-filter`.
    Backdrop,
    /// It is inside of another one that is apart, and so moves with it.
    Inside,
    /// A sticky box with another one inside that sticks by itself, or with
    /// something fixed to the viewport.
    MovesInside,
    /// It does not stick to the viewport, or its place does not follow from
    /// the scroll position alone; see [`StickyBox::axes`].
    NoAxes,
    /// A sticky box without room to move.
    Still,
    /// It has no box, or one that is no stacking context or a part of a line.
    NoBox,
    /// It cannot be seen in this part of the page, wherever it is.
    Away,
    /// There were too many.
    TooMany,
}

/// A page and what moves on it; see [`LayoutResult::split`].
#[derive(Clone, Debug, Default)]
pub struct Split {
    /// The page without them.
    pub page: DisplayList,
    /// What was recorded apart, in paint order.
    pub moving: Vec<Moving>,
    /// Those that are on the page, in the order of the request.
    pub stay: Vec<(NodeId, AnimatedPart, Stays)>,
}

/// The picture of an element that moves; see
/// [`LayoutResult::display_apart`].
#[derive(Clone, Debug)]
pub struct Moving {
    /// The element.
    pub node: NodeId,
    /// What of it.
    pub part: AnimatedPart,
    /// All of it, in page coordinates, before its transform and opacity.
    pub list: DisplayList,
    /// What the list touches at most.
    pub area: Rect,
    /// Its transform, about its origin, in page coordinates.
    pub matrix: Affine,
    /// Its opacity.
    pub opacity: f32,
    /// Where it shows after the transform, in page coordinates; `None` if it
    /// is not cut off.
    pub clip: Option<Rect>,
    /// It is fixed to the viewport, itself or with something around it. Its
    /// coordinates are those for the scroll position of the view.
    pub fixed: bool,
    /// For a sticky box that was asked for: how it moves, across and down.
    /// `list`, `area` and `matrix` are for where it is without sticking; it
    /// is drawn moved by the [`offset`](StickAxis::offset) of each, after the
    /// matrix. `clip` does not move.
    pub stick: Option<[StickAxis; 2]>,
}

impl Moving {
    /// How far sticking moves it in a window that shows `viewport`.
    pub fn offset(&self, viewport: Rect) -> Point {
        let v = &viewport;
        self.stick.map_or(Point::new(0.0, 0.0), |[x, y]| {
            Point::new(x.offset((v.x, v.right())), y.offset((v.y, v.bottom())))
        })
    }
}

/// More than these are not recorded apart at a time.
const MOST: usize = 256;
/// One element that cannot be apart may keep others from it, but it is not
/// tried more often than this.
const TRIES: usize = 8;
/// More boxes that stay where they are do not leave the page for what moves
/// under them, and none that is larger or has more in it.
const MOST_LIFTED: usize = 16;
const LIFTED_SIDE: f32 = 512.0;
const LIFTED_BOXES: usize = 64;
/// A place in a list is marked with an empty clip at this height.
pub(crate) const MARK: f32 = -8_388_608.0;
/// The heights of those where a layer begins and ends.
pub(crate) const BEGINS: f32 = 1.0;
pub(crate) const ENDS: f32 = 2.0;
/// The reach of a layer that has been moved is not known any more.
const FAR: f32 = 1e7;

const EVERYWHERE: Rect = Rect::new(-1e9, -1e9, 2e9, 2e9);
const NOWHERE: Rect = Rect::new(0.0, 0.0, 0.0, 0.0);

/// Where the box of a part is, if it is a layer.
#[derive(Clone, Copy)]
struct Place {
    id: u32,
    layer: u32,
    /// Its corner on the page when it was last recorded apart.
    corner: Option<Point>,
}

/// What is known about elements that move.
#[derive(Clone, Default)]
pub struct Moves {
    /// `None`: there is no box that could be apart.
    places: RefCell<HashMap<(NodeId, AnimatedPart), Option<Place>>>,
    /// Styles that only one element has, which are exchanged when it moves.
    own: HashSet<u32>,
    /// Something moved since the reach of everything was found.
    moved: Cell<bool>,
    /// The fixed boxes that are painted with the page; see `under`.
    pub(crate) under: RefCell<HashSet<u32>>,
}

impl Moves {
    pub fn memory(&self) -> usize {
        self.places.borrow().capacity() * 48 + self.own.capacity() * 5
    }

    /// The boxes are about to change. Returns whether something moved.
    pub fn forget(&mut self) -> bool {
        self.places.get_mut().clear();
        self.under.get_mut().clear();
        self.moved.take()
    }

    /// Whether the style is exchanged from time to time.
    pub fn owns(&self, style: u32) -> bool {
        self.own.contains(&style)
    }
}

/// What applies to all that is painted at some point.
#[derive(Clone, Copy, Default)]
pub struct Around {
    /// What the clips leave, in the coordinates of the list.
    room: Option<Rect>,
    /// Where none of their round corners cuts off anything.
    inner: Option<Rect>,
    /// What keeps everything in here on the page.
    blocked: Option<Stays>,
    fixed: bool,
}

/// A box to record apart.
#[derive(Clone, Copy)]
struct Wanted {
    node: NodeId,
    part: AnimatedPart,
    /// Where an animation takes it; empty if there is none.
    reach: Rect,
    stick: Option<[StickAxis; 2]>,
}

/// What a painter needs to record elements apart.
#[derive(Default)]
pub struct Parting {
    wanted: HashMap<u32, Wanted>,
    /// Those that were found on the way but cannot be apart.
    stay: HashMap<u32, Stays>,
    /// These are not painted at all.
    without: HashSet<u32>,
    /// These layers and those around them.
    held: HashSet<u32>,
    pub around: Around,
    /// The same outside of every clip that is open.
    outside: Vec<Around>,
    /// It is marked where layers begin and end.
    pub marks: bool,
    /// What was recorded, in paint order.
    out: Vec<(u32, Moving)>,
    /// Where those show that are inside of round corners: if they reach
    /// further, they have to stay.
    inner: HashMap<u32, Rect>,
    /// The corners of those boxes on the page.
    corners: HashMap<u32, Point>,
}

impl Parting {
    /// All that follows is inside of a clip, with `corners` of that size.
    /// `None`: it is no rectangle at all.
    pub fn enter(&mut self, area: Rect, corners: Option<f32>) {
        self.outside.push(self.around);
        let a = &mut self.around;
        let within = |old: Option<Rect>, new: Rect| match old {
            None => new,
            Some(r) => intersect(r, new).unwrap_or(Rect::new(new.x, new.y, 0.0, 0.0)),
        };
        match corners {
            None => a.blocked = a.blocked.or(Some(Stays::Clip)),
            Some(by) if by > 0.0 => a.inner = Some(within(a.inner, area.inflate(-by))),
            Some(_) => {}
        }
        a.room = Some(within(a.room, area));
    }

    /// The last clip ends.
    pub fn leave(&mut self) {
        self.around = self.outside.pop().unwrap_or(self.around);
    }

    /// All that follows is inside of an effect.
    pub fn block(&mut self, why: Stays) {
        self.around.blocked = self.around.blocked.or(Some(why));
    }

    /// All that follows is fixed to the viewport.
    pub fn fix(&mut self) {
        self.around.fixed = true;
    }
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

fn between(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
    Rect::new(left, top, right - left, bottom - top)
}

fn join(a: Rect, b: Rect) -> Rect {
    between(
        a.x.min(b.x),
        a.y.min(b.y),
        a.right().max(b.right()),
        a.bottom().max(b.bottom()),
    )
}

fn is_finite(r: &Rect) -> bool {
    (r.x + r.y + r.width + r.height).is_finite()
}

/// How far a filter spreads what it is given.
fn spread(filters: &[Filter]) -> f32 {
    let blur = |s: f32| if s > 0.0 { s * 3.0 + 2.0 } else { 0.0 };
    let one = |f: &Filter| match *f {
        Filter::Blur(s) => blur(s),
        Filter::DropShadow { offset, sigma, .. } => blur(sigma) + offset.x.hypot(offset.y),
        _ => 0.0,
    };
    filters.iter().map(one).sum()
}

/// How far outlines and lines stick out of what letters cover.
fn around_letters(list: &DisplayList, run: &TextRun) -> f32 {
    // Corners of outlines reach out by the miter limit of 4 at most.
    let stroke = 2.0 * run.stroke;
    let line = list.decoration(run).map_or(0.0, |d| {
        let clean = |v: Option<f32>| v.filter(|v| v.is_finite()).unwrap_or(0.0).abs();
        // A wave has the largest swing.
        clean(d.offset) + 5.0 * clean(d.thickness) + 4.0
    });
    stroke.max(line)
}

/// What a command may touch, in its own coordinates. `None` for those that
/// draw nothing.
fn bounds(list: &DisplayList, command: &Command) -> Option<Rect> {
    Some(match *command {
        Command::FillRect(r, _) => r,
        Command::FillRoundedRect(i, _) => list.rounded_rects().get(i as usize)?.rect,
        Command::Border(i) => list.borders().get(i as usize)?.rect,
        Command::TextRun(i) => {
            let t = list.text_runs().get(i as usize)?;
            let (mut from, mut to) = (Point::new(0.0, 0.0), Point::new(t.width, 0.0));
            for g in list.glyphs(t) {
                from = Point::new(from.x.min(g.x), from.y.min(g.y));
                to = Point::new(to.x.max(g.x), to.y.max(g.y));
            }
            // Ink rarely leaves two ems around the origin of a glyph.
            let pad = t.size * 2.0 + around_letters(list, t);
            let (x, y) = (t.origin.x, t.origin.y);
            between(
                x + from.x - pad,
                y + from.y - pad,
                x + to.x + pad,
                y + to.y + pad,
            )
        }
        Command::Image(i) => list.images().get(i as usize)?.dest,
        Command::LinearGradient(i) => list.gradients().get(i as usize)?.rect,
        Command::BoxShadow(i) => {
            let s = list.shadows().get(i as usize)?;
            let r = s.rect.inflate(s.spread + s.blur.max(0.0) * 1.5 + 2.0);
            Rect::new(r.x + s.offset.x, r.y + s.offset.y, r.width, r.height)
        }
        Command::InsetShadow(i) => list.inset_shadows().get(i as usize)?.rect,
        Command::Gradient(i) => list.any_gradients().get(i as usize)?.area,
        Command::TiledImage(i) => list.tiled_images().get(i as usize)?.area,
        Command::Backdrop(i) => {
            // It also shows what is around it.
            let b = list.backdrops().get(i as usize)?;
            b.shape.rect.inflate(spread(list.filters(b.filters)))
        }
        Command::List(i) => list.nested_lists().get(i as usize)?.clip,
        _ => return None,
    })
}

/// What text really covers, if the font can say so.
fn covered(list: &DisplayList, command: &Command, ink: &mut Ink) -> Option<Rect> {
    let Command::TextRun(i) = *command else {
        return None;
    };
    // The pixels at the edges are covered in part.
    let run = list.text_runs().get(i as usize)?;
    let r = ink.of(list, run)?;
    Some(match r.width > 0.0 && r.height > 0.0 {
        true => r.inflate(1.0 + around_letters(list, run)),
        false => r,
    })
}

/// What a list draws: calls `f` with the number of marks before it, the
/// innermost layer around it if those are marked, and the area, after clips
/// and transforms, and the drawing command.
pub(crate) fn each_drawn(
    list: &DisplayList,
    ink: &mut Ink,
    near: impl Fn(usize, &Rect) -> bool,
    mut f: impl FnMut(usize, Option<u32>, Rect, &Command),
) {
    // Looking at the commands leaves a copy of them in the list.
    let list = list.clone();
    let mut marks = 0;
    let mut layers: Vec<u32> = Vec::new();
    let mut ts = Affine::IDENTITY;
    let mut transforms = Vec::new();
    let mut clip = EVERYWHERE;
    let mut clips = Vec::new();
    // For filters: how far they spread, and the clip around them.
    let mut groups: Vec<Option<(f32, Rect)>> = Vec::new();
    let cut = |a: Rect, b: Rect| intersect(a, b).unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
    for command in list.commands() {
        let mut enter = |r: Rect| {
            let r = ts.map_rect(&r);
            clips.push(clip);
            if is_finite(&r) {
                clip = cut(clip, r);
            }
        };
        match *command {
            Command::PushClipRect(r) if r.y == MARK && r.width == 0.0 => {
                if r.height == BEGINS {
                    layers.push(r.x.max(0.0) as u32);
                } else if r.height == ENDS {
                    layers.pop();
                } else {
                    marks = (r.x.max(0.0) as usize).saturating_add(1);
                }
                enter(r);
            }
            Command::PushClipRect(r) => enter(r),
            Command::PushClipRoundedRect(i) => {
                let r = list.rounded_rects().get(i as usize);
                enter(r.map_or(EVERYWHERE, |r| r.rect));
            }
            Command::PushClipPath(_) => clips.push(clip),
            Command::PopClip => clip = clips.pop().unwrap_or(clip),
            Command::PushTransform(i) => {
                transforms.push(ts);
                if let Some(t) = list.transforms().get(i as usize) {
                    ts = ts.concat(t);
                }
            }
            Command::PopTransform => ts = transforms.pop().unwrap_or(ts),
            Command::PushFilter(i) => {
                let scale = ts.a.hypot(ts.b).max(ts.c.hypot(ts.d));
                groups.push(Some((spread(list.filters(i)) * scale, clip)));
                // What is cut off here still casts a shadow.
            }
            Command::PushOpacity(_) | Command::PushMask(_) | Command::PushBlend(_) => {
                groups.push(None);
            }
            Command::PopLayer => {
                groups.pop();
            }
            _ => {
                let place = |r: Rect| {
                    if r.width <= 0.0 || r.height <= 0.0 {
                        return None;
                    }
                    let mut r = ts.map_rect(&r);
                    if !is_finite(&r) {
                        return Some(EVERYWHERE);
                    }
                    if !groups.iter().any(|g| g.is_some()) {
                        r = cut(r, clip);
                    }
                    for (by, around) in groups.iter().rev().flatten() {
                        r = match by.is_finite() {
                            true => cut(r.inflate(*by), *around),
                            false => *around,
                        };
                    }
                    Some(r).filter(|r| r.width > 0.0 && r.height > 0.0)
                };
                let Some(r) = bounds(&list, command).and_then(place) else {
                    continue;
                };
                // Looking at the letters takes longer.
                if !near(marks, &r) {
                    continue;
                }
                let r = match covered(&list, command, ink) {
                    Some(r) => place(r),
                    None => Some(r),
                };
                if let Some(r) = r {
                    f(marks, layers.last().copied(), r, command);
                }
            }
        }
    }
}

impl Painter<'_> {
    /// Whether a layer is not to be painted, with all that is in it.
    #[inline]
    pub fn leaves_out(&self, id: u32) -> bool {
        self.apart.as_ref().is_some_and(|a| a.without.contains(&id))
    }

    /// Whether a layer must be visited wherever it is.
    #[inline]
    pub fn holds(&self, id: u32) -> bool {
        self.apart.as_ref().is_some_and(|a| a.held.contains(&id))
    }

    /// Whether a layer is to be recorded apart, and can be. `cut`: it has a
    /// `clip` of its own.
    #[inline]
    pub fn parts(&mut self, id: u32, cut: bool) -> bool {
        let Some(a) = &self.apart else {
            return false;
        };
        if !a.wanted.contains_key(&id) {
            return false;
        }
        let st = self.st(id);
        let why = match a.around.blocked {
            Some(why) => Some(why),
            _ if cut => Some(Stays::Clip),
            // StyleMap::reach already excludes spatial animation tracks.
            _ if st.is_spatial()
                && st.extra().backface_visibility == lean_style::BackfaceVisibility::Hidden
                || st.extra().transform_style == lean_style::TransformStyle::Preserve3d =>
            {
                Some(Stays::Effect)
            }
            _ if !st.rare.backdrop_filter.is_empty() => Some(Stays::Backdrop),
            _ if st.rare.mix_blend_mode != lean_style::BlendMode::Normal => Some(Stays::Blend),
            _ if !stacks(st, is_item(self.t, id)) && !is_whole(self.t, id) => Some(Stays::NoBox),
            _ => None,
        };
        if let (Some(a), Some(why)) = (&mut self.apart, why) {
            a.stay.insert(id, why);
        }
        why.is_none()
    }

    /// Marks where a layer begins, or where it ends.
    #[inline]
    pub fn mark_layer(&mut self, id: u32, begins: bool) {
        if self.apart.as_ref().is_some_and(|a| a.marks) {
            let which = if begins { BEGINS } else { ENDS };
            self.list.push_clip_rect(Rect::new(id as f32, MARK, 0.0, which));
            self.list.pop_clip();
        }
    }

    /// Records a layer in a list of its own. It is at `now`, and without
    /// sticking `free`.
    pub fn record_apart(&mut self, id: u32, now: (f32, f32), free: (f32, f32)) {
        // Nothing inside of it is recorded apart from it.
        let Some(mut a) = self.apart.take() else {
            return;
        };
        let wanted = a.wanted[&id];
        let (x, y) = if wanted.stick.is_some() { free } else { now };
        let st = self.st(id);
        let by = self.origin;
        let page = |r: Rect| Rect::new(r.x + by.x, r.y + by.y, r.width, r.height);
        let place = (self.origin, self.port, self.visible);
        self.port = page(self.port);
        self.origin = Point::new(0.0, 0.0);
        self.visible = Rect::new(-1e7, -1e7, 2e7, 2e7);
        let list = std::mem::take(&mut self.list);
        let (x, y) = (x + by.x, y + by.y);
        let b = self.t.b(id);
        let r = Rect::new(x, y, b.w, b.h);
        let turned = st.is_transformed();
        self.turned += u32::from(turned);
        let blends = self.t.blends && self.blends_inside(id);
        if blends {
            self.list.push_blend(lean_paint::BlendMode::Normal);
        }
        self.ride = wanted.stick.map(|_| None);
        self.effects(id, x, y, r, u8::from(blends));
        let off = self.ride.take().flatten();
        if blends {
            self.list.pop_layer();
        }
        self.turned -= u32::from(turned);
        let list = std::mem::replace(&mut self.list, list);
        (self.origin, self.port, self.visible) = place;
        // What is painted from now on is above it.
        let mark = Rect::new(a.out.len() as f32, MARK, 0.0, 0.0);
        self.list.push_clip_rect(mark);
        self.list.pop_clip();
        a.corners.insert(id, Point::new(x, y));
        if let Some(inner) = a.around.inner {
            a.inner.insert(id, page(inner));
        }
        if let Some(why) = off {
            a.stay.insert(id, why);
        }
        a.out.push((
            id,
            Moving {
                node: wanted.node,
                part: wanted.part,
                list,
                area: Rect::new(x, y, 0.0, 0.0),
                matrix: match turned {
                    true => transform(st, r),
                    false => Affine::IDENTITY,
                },
                opacity: st.rare.opacity,
                clip: a.around.room.map(page),
                fixed: a.around.fixed,
                stick: wanted.stick,
            },
        ));
        self.apart = Some(a);
    }
}

impl LayoutResult {
    /// Records the page like [`display_view`](Self::display_view), but
    /// without some elements that move, and those by themselves. They are in
    /// paint order, to be drawn on top of the page: each inside of its `clip`,
    /// with its opacity, through its matrix. Inside of `view.clip` that gives
    /// the same picture.
    ///
    /// An element stays on the page, and is not in the second list, if that
    /// cannot be:
    ///
    /// - something that stays on the page and is painted later touches the
    ///   `reach` of the element or what it touches now,
    /// - it is inside of something with a transform, an opacity below 1, a
    ///   filter, a mask, a blend mode or a clip that is no rectangle, or it
    ///   has a blend mode itself,
    /// - it or something inside has a `backdrop-filter`, or one that is
    ///   painted later may show it,
    /// - it is inside of another one that is apart, and so moves with it,
    /// - it is not visible in `view.clip` wherever it is in its `reach`, or
    ///   fixed to the viewport while `view.fixed` is not set,
    /// - it is no stacking context, or a part of a line.
    ///
    /// [`split`](Self::split) also says why.
    pub fn display_apart(
        &self,
        fonts: &FontContext,
        view: &View,
        apart: &[Apart],
    ) -> (DisplayList, Vec<Moving>) {
        let split = self.split(fonts, view, apart);
        (split.page, split.moving)
    }

    /// [`display_apart`](Self::display_apart) with the reasons why some of the
    /// elements stay on the page. The answer holds for `view.clip`: a part of
    /// the page that is larger may have more that covers them.
    pub fn split(&self, fonts: &FontContext, view: &View, apart: &[Apart]) -> Split {
        self.split_with(fonts, view, apart, false)
    }

    /// The same, but small positioned boxes that would keep an element on the
    /// page because they are painted over it are recorded apart as well. They
    /// are in `moving` without having been asked for.
    pub fn split_lifting(&self, fonts: &FontContext, view: &View, apart: &[Apart]) -> Split {
        self.split_with(fonts, view, apart, true)
    }

    fn split_with(&self, fonts: &FontContext, view: &View, apart: &[Apart], lift: bool) -> Split {
        let mut lifted: HashSet<u32> = HashSet::new();
        let mut stay = HashMap::new();
        let mut wanted = self.wanted(fonts, view, apart, &mut stay);
        let mut ink = Ink::new(fonts);
        for _ in 0..TRIES {
            if wanted.keys().all(|id| lifted.contains(id)) {
                break;
            }
            let mut held = HashSet::new();
            for id in wanted.keys() {
                let mut at = *id;
                while at != NONE && (!self.tree.b(at).has(LAYER) || held.insert(at)) {
                    at = self.tree.b(at).parent;
                }
            }
            let mut p = paint::painter(self, fonts, view, None);
            p.apart = Some(Box::new(Parting {
                wanted: std::mem::take(&mut wanted),
                held,
                marks: lift,
                ..Default::default()
            }));
            p.draw();
            let (origin, visible) = (p.origin, p.visible);
            let Some(mut done) = p.apart.take() else {
                break;
            };
            let page = std::mem::take(&mut p.list);
            drop(p);
            for (_, m) in &mut done.out {
                let mut area: Option<Rect> = None;
                each_drawn(
                    &m.list,
                    &mut ink,
                    |_, _| true,
                    |_, _, r, _| {
                        area = Some(area.map_or(r, |a| join(a, r)));
                    },
                );
                m.area = area.unwrap_or(m.area);
            }
            let mut more: HashMap<u32, Wanted> = HashMap::new();
            let off = off_the_page(&page, &done, origin, visible, &mut ink, |id| {
                if !lift || lifted.contains(&id) || done.held.contains(&id) {
                    return false;
                }
                if more.contains_key(&id) {
                    return true;
                }
                let Some(w) = self.liftable(id) else {
                    return false;
                };
                let fits = lifted.len() + more.len() < MOST_LIFTED;
                if fits {
                    more.insert(id, w);
                }
                fits
            });
            if off.iter().any(|o| o.is_some()) || !more.is_empty() {
                wanted = done.wanted;
                lifted.extend(more.keys());
                wanted.extend(more);
                for ((id, _), why) in done.out.iter().zip(off) {
                    if let Some(why) = why {
                        wanted.remove(id);
                        stay.insert(*id, why);
                    }
                }
                continue;
            }
            stay.extend(done.stay);
            let out: HashSet<u32> = done.out.iter().map(|o| o.0).collect();
            for id in done.wanted.keys().filter(|id| !out.contains(id)) {
                let mut up = self.tree.b(*id).parent;
                while up != NONE && !out.contains(&up) {
                    up = self.tree.b(up).parent;
                }
                let why = if up == NONE {
                    Stays::Away
                } else {
                    Stays::Inside
                };
                stay.entry(*id).or_insert(why);
            }
            // The matrices of the next frames are about the same corners.
            if let Ok(mut places) = self.moves.places.try_borrow_mut() {
                for a in apart {
                    if let Some(Some(p)) = places.get_mut(&(a.node, a.part)) {
                        p.corner = done.corners.get(&p.id).copied();
                    }
                }
            }
            return Split {
                page,
                stay: self.staying(apart, |id| match out.contains(&id) {
                    true => None,
                    false => Some(stay.get(&id).copied().unwrap_or(Stays::TooMany)),
                }),
                moving: done.out.into_iter().map(|o| o.1).collect(),
            };
        }
        Split {
            page: self.display_view(fonts, view),
            moving: Vec::new(),
            stay: self.staying(apart, |id| {
                Some(stay.get(&id).copied().unwrap_or(Stays::TooMany))
            }),
        }
    }

    /// A box that can leave the page though it does not move.
    fn liftable(&self, id: u32) -> Option<Wanted> {
        let b = self.tree.boxes.get(id as usize)?;
        let st = self.styles.get(b.style as usize)?;
        let (node, part) = part_of(&self.tree, id)?;
        let can = id != 0
            && b.w <= LIFTED_SIDE
            && b.h <= LIFTED_SIDE
            && st.layout.position != Position::Sticky
            && is_whole(&self.tree, id)
            && self.place(node, part).is_some_and(|p| p.id == id);
        can.then_some(Wanted {
            node,
            part,
            reach: NOWHERE,
            stick: None,
        })
    }

    /// Records a part of the page like [`display_view`](Self::display_view),
    /// but without these elements. Nothing is checked: they are those that
    /// [`split`](Self::split) recorded apart for an area with all of
    /// `view.clip` in it, which may be recorded in pieces this way. `reach`
    /// and `sticky` do not matter.
    pub fn display_without(
        &self,
        fonts: &FontContext,
        view: &View,
        apart: &[Apart],
    ) -> DisplayList {
        let places = apart.iter().filter_map(|a| self.place(a.node, a.part));
        let without: HashSet<u32> = places.map(|p| p.id).collect();
        let mut p = paint::painter(self, fonts, view, None);
        if !without.is_empty() {
            p.apart = Some(Box::new(Parting {
                without,
                ..Default::default()
            }));
        }
        p.draw();
        std::mem::take(&mut p.list)
    }

    /// The boxes to record apart, and why some are not even tried.
    fn wanted(
        &self,
        fonts: &FontContext,
        view: &View,
        apart: &[Apart],
        stay: &mut HashMap<u32, Stays>,
    ) -> HashMap<u32, Wanted> {
        let sticky: HashMap<u32, StickyBox> = match apart.iter().any(|a| a.sticky) {
            true => {
                let p = paint::painter(self, fonts, view, None);
                p.sticky_boxes().into_iter().collect()
            }
            false => HashMap::new(),
        };
        let mut wanted: HashMap<u32, Wanted> = HashMap::new();
        for a in apart {
            let Some(Place { id, .. }) = self.place(a.node, a.part) else {
                continue;
            };
            let mut new = Wanted {
                node: a.node,
                part: a.part,
                reach: NOWHERE,
                stick: None,
            };
            let mut near = false;
            let animated = !a.sticky || a.reach.width > 0.0 && a.reach.height > 0.0;
            if a.sticky {
                let found = sticky.get(&id).and_then(|b| Some((b, b.axes?)));
                let Some((b, axes)) = found else {
                    stay.insert(id, Stays::NoAxes);
                    continue;
                };
                let y = axes[1];
                let (up, down) = y.range();
                let (top, bottom) = (b.top - b.rect.y, b.bottom - b.rect.y);
                near = y.at + top + up <= view.clip.bottom() && y.at + bottom + down >= view.clip.y;
                if axes.iter().all(|a| a.range() == (0.0, 0.0)) && !animated {
                    stay.insert(id, Stays::Still);
                    continue;
                }
                new.stick = Some(axes);
            }
            if animated {
                new.reach = match is_finite(&a.reach) {
                    true => a.reach.inflate(1.0),
                    false => EVERYWHERE,
                };
                let reach = swept(new.reach, &new.stick);
                near |= overlap(&reach, &view.clip.inflate(1.0));
            }
            if let Some(old) = wanted.get_mut(&id) {
                old.stick = old.stick.or(new.stick);
                old.reach = join_or(old.reach, new.reach);
            } else if !near {
                stay.insert(id, Stays::Away);
            } else if wanted.len() < MOST {
                wanted.insert(id, new);
            }
        }
        wanted
    }

    /// Why the elements stay, as far as `why` has something to say.
    fn staying(
        &self,
        apart: &[Apart],
        why: impl Fn(u32) -> Option<Stays>,
    ) -> Vec<(NodeId, AnimatedPart, Stays)> {
        let one = |a: &Apart| {
            let why = match self.place(a.node, a.part) {
                Some(p) => why(p.id)?,
                None => Stays::NoBox,
            };
            Some((a.node, a.part, why))
        };
        apart.iter().filter_map(one).collect()
    }

    /// The border box of a part of an element in page coordinates, without
    /// transforms, as [`node_rect`](Self::node_rect) gives it for elements.
    /// Only for boxes that could be apart: `None` for one that is no layer,
    /// such as generated content that is not positioned, animated or
    /// transformed, and for a part of a line.
    pub fn part_rect(&self, node: NodeId, part: AnimatedPart) -> Option<Rect> {
        self.place(node, part).map(|p| self.page_rect(p.id))
    }

    /// Takes over the style of the next frame of an animation, which differs
    /// from the last one only in `opacity`, `translate`, `rotate`, `scale` or
    /// `transform`. Hit tests and later lists see it; nothing is laid out, and
    /// the cost does not depend on the size of the page. The next
    /// [`update`](Self::update) knows about it, too.
    ///
    /// Returns the matrix and the opacity for the element, as in [`Moving`].
    /// `None` if nothing was done, because the style differs in something
    /// else, or in what the change means for other elements (as when there was
    /// no transform before, and none that is expected), or because the part
    /// has no box that could be apart. Then an update is needed.
    pub fn move_layer(
        &mut self,
        node: NodeId,
        part: AnimatedPart,
        style: &Rc<ComputedStyle>,
    ) -> Option<(Affine, f32)> {
        let place = self.place(node, part)?;
        let id = place.id;
        let at = self.tree.b(id).style;
        let old = self.styles.get(at as usize)?.clone();
        if !Rc::ptr_eq(&old, style) && old != *style {
            let item = is_item(&self.tree, id);
            if !only_moves(&old, style)
                || stacks(&old, item) != stacks(style, item)
                || old.holds_fixed() != style.holds_fixed()
            {
                return None;
            }
            self.replace_motion(id, at, &old, style);
            self.moves.moved.set(true);
            self.loosen(place.layer);
        }
        let b = self.tree.b(id);
        let corner = place.corner.unwrap_or_else(|| {
            let (x, y) = self.tree.offset_to(id, NONE);
            Point::new(x, y)
        });
        let matrix = match style.is_transformed() {
            true => transform(style, Rect::new(corner.x, corner.y, b.w, b.h)),
            false => Affine::IDENTITY,
        };
        Some((matrix, style.rare.opacity))
    }

    /// Reuse a private style slot even when the window paints this layer
    /// with the rest of the page. Its text and box structure must be unchanged.
    pub(crate) fn replace_motion(
        &mut self,
        id: u32,
        at: u32,
        old: &ComputedStyle,
        style: &Rc<ComputedStyle>,
    ) {
        // The cache of text goes by the address of these.
        let style = match Rc::ptr_eq(&old.text, &style.text) {
            true => style.clone(),
            false => {
                let mut own = (**style).clone();
                own.text = old.text.clone();
                Rc::new(own)
            }
        };
        if self.moves.owns(at) {
            self.styles[at as usize] = style;
        } else {
            let new = build::push_style(&mut self.styles, style);
            self.moves.own.insert(new);
            self.restyle(id, at, new);
        }
    }

    /// It is not known any more how far a layer and those around it reach.
    fn loosen(&mut self, layer: u32) {
        let mut at = layer as usize;
        loop {
            let Some(l) = self.tree.layers.get_mut(at) else {
                return;
            };
            if (l.top, l.bottom) == (-FAR, FAR) {
                return;
            }
            (l.top, l.bottom) = (-FAR, FAR);
            let owner = l.owner;
            // The one it belongs to is a layer of one further out.
            let mut up = self.tree.b(owner).parent;
            let styles = &self.styles;
            let t = &self.tree;
            let context = |id: u32| {
                let b = t.b(id);
                id == 0 || b.has(LAYER) && stacks(&styles[b.style as usize], is_item(t, id))
            };
            while up != NONE && !context(up) {
                up = t.b(up).parent;
            }
            if up == NONE {
                return;
            }
            let from = t.layers.partition_point(|l| l.owner < up);
            let same = t.layers[from..].iter().take_while(|l| l.owner == up);
            let i = same.into_iter().position(|l| l.id == owner);
            let i = i.map(|i| from + i);
            let Some(i) = i.or_else(|| t.layers.iter().position(|l| l.id == owner)) else {
                return;
            };
            at = i;
        }
    }

    /// The box of a part of an element, if it is a layer.
    fn place(&self, node: NodeId, part: AnimatedPart) -> Option<Place> {
        if let Some(p) = self.moves.places.borrow().get(&(node, part)) {
            return *p;
        }
        self.find_places();
        let mut places = self.moves.places.borrow_mut();
        *places.entry((node, part)).or_insert(None)
    }

    /// Finds all of them. Elements that move are layers, and nothing else says
    /// which box an element has before the first update.
    fn find_places(&self) {
        let t = &self.tree;
        let mut places = self.moves.places.borrow_mut();
        for (i, l) in t.layers.iter().enumerate() {
            let Some(key) = part_of(t, l.id) else {
                continue;
            };
            let place = Place {
                id: l.id,
                layer: i as u32,
                corner: None,
            };
            // Of two boxes, neither is all of it.
            places
                .entry(key)
                .and_modify(|p| {
                    if p.is_some_and(|p| p.id != place.id) {
                        *p = None;
                    }
                })
                .or_insert(Some(place));
        }
    }
}

/// The element that a layer belongs to, and which part of it it is. `None` for
/// a part of a line, and if it does not say.
pub fn part_of(t: &Tree, id: u32) -> Option<(NodeId, AnimatedPart)> {
    let b = t.b(id);
    if b.kind == Kind::Inline || b.extra & DEAD != 0 {
        return None;
    }
    if let Some(top) = t.tops.iter().find(|top| top.behind == id) {
        return Some((top.node, AnimatedPart::Backdrop));
    }
    if b.node != 0 {
        return NodeId::from_index(b.node as usize).map(|n| (n, AnimatedPart::Element));
    }
    let part = match b.flags & (NO_START | NO_END) {
        NO_START => AnimatedPart::Before,
        NO_END => AnimatedPart::After,
        _ => return None,
    };
    let mut up = b.parent;
    while up != NONE && t.b(up).node == 0 {
        up = t.b(up).parent;
    }
    let node = (up != NONE).then(|| t.b(up).node as usize);
    node.and_then(NodeId::from_index).map(|n| (n, part))
}

/// Whether a layer has no others inside, which may be painted elsewhere, and
/// not much of anything.
fn is_whole(t: &Tree, id: u32) -> bool {
    let mut open = vec![t.b(id).first];
    let mut count = 0;
    while let Some(at) = open.pop() {
        if at == NONE {
            continue;
        }
        let b = t.b(at);
        count += 1;
        if b.has(LAYER) || count > LIFTED_BOXES {
            return false;
        }
        // That of a text is something else.
        let first = if b.kind == Kind::Text { NONE } else { b.first };
        open.extend([b.next, first]);
    }
    true
}

/// All that something touches while it sticks here and there.
fn swept(r: Rect, stick: &Option<[StickAxis; 2]>) -> Rect {
    let (Some([x, y]), true) = (stick, r.width > 0.0 && r.height > 0.0) else {
        return r;
    };
    let ((left, right), (up, down)) = (x.range(), y.range());
    let r = between(r.x + left, r.y + up, r.right() + right, r.bottom() + down);
    match is_finite(&r) {
        true => r,
        false => EVERYWHERE,
    }
}

/// Which of the elements that were recorded apart have to stay on the page.
fn off_the_page(
    page: &DisplayList,
    done: &Parting,
    origin: Point,
    visible: Rect,
    ink: &mut Ink,
    mut lift: impl FnMut(u32) -> bool,
) -> Vec<Option<Stays>> {
    let out = &done.out;
    let shown = Rect::new(
        visible.x + origin.x,
        visible.y + origin.y,
        visible.width,
        visible.height,
    );
    // What each may touch, and what it would touch on the page: where a sticky
    // one is there changes with every scroll position.
    let mut round = Vec::with_capacity(out.len());
    let areas: Vec<(Rect, Rect)> = out
        .iter()
        .map(|(id, m)| {
            let cut = |r: Rect| {
                let r = intersect(r, shown);
                let r = match m.clip {
                    Some(c) => r.and_then(|r| intersect(r, c.inflate(1.0))),
                    None => r,
                };
                r.unwrap_or(NOWHERE)
            };
            let now = m.matrix.map_rect(&m.area);
            let now = match is_finite(&now) {
                true => now.inflate(1.0),
                false => EVERYWHERE,
            };
            let now = match m.area.width > 0.0 && m.area.height > 0.0 {
                true => cut(swept(now, &m.stick)),
                false => NOWHERE,
            };
            let reach = done.wanted.get(id).map_or(NOWHERE, |w| w.reach);
            if let Some(inner) = done.inner.get(id) {
                let all = join_or(swept(reach, &m.stick), swept(m.matrix.map_rect(&m.area), &m.stick));
                let fits = all.x >= inner.x && all.y >= inner.y && all.right() <= inner.right() && all.bottom() <= inner.bottom();
                round.push(!fits);
            } else {
                round.push(false);
            }
            (join_or(cut(swept(reach, &m.stick)), now), now)
        })
        .collect();
    let mut off: Vec<Option<Stays>> = out
        .iter()
        .zip(round)
        .map(|((id, m), round)| match m.list.backdrops().is_empty() {
            true => done.stay.get(id).copied().or(round.then_some(Stays::Clip)),
            false => Some(Stays::Backdrop),
        })
        .collect();
    // What the first ones reach together.
    let mut together = Vec::with_capacity(areas.len());
    let mut all = NOWHERE;
    for (reach, _) in &areas {
        all = join_or(all, *reach);
        together.push(all);
    }
    let on_page = |r: &Rect| Rect::new(r.x + origin.x, r.y + origin.y, r.width, r.height);
    let near = |before: usize, r: &Rect| {
        before > 0
            && together
                .get(before - 1)
                .is_some_and(|t| overlap(t, &on_page(r)))
    };
    each_drawn(page, ink, near, |before, layer, r, _| {
        let r = on_page(&r);
        for i in 0..before {
            if off[i].is_none() && overlap(&areas[i].0, &r) && !layer.is_some_and(&mut lift) {
                off[i] = Some(Stays::Covered);
            }
        }
    });
    // Those that stay are painted over the earlier ones.
    for i in (0..out.len()).rev() {
        let mut later = i + 1..out.len();
        if off[i].is_none() && later.any(|k| off[k].is_some() && overlap(&areas[i].0, &areas[k].1))
        {
            off[i] = Some(Stays::Covered);
        }
    }
    off
}

fn join_or(a: Rect, b: Rect) -> Rect {
    match (
        a.width > 0.0 && a.height > 0.0,
        b.width > 0.0 && b.height > 0.0,
    ) {
        (true, true) => join(a, b),
        (true, false) => a,
        _ => b,
    }
}

/// Whether two styles differ only in what moves an element.
pub(crate) fn only_moves(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    if !(old.text == new.text && old.layout == new.layout && old.visual == new.visual) {
        return false;
    }
    let mut same = (*new.rare).clone();
    let o = &*old.rare;
    same.opacity = o.opacity;
    same.translate = o.translate.clone();
    same.rotate = o.rotate.clone();
    same.scale = o.scale.clone();
    same.transform = o.transform.clone();
    same == *o
}
