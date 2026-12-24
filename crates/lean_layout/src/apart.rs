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
use lean_paint::{Affine, Command, DisplayList, Filter, FontContext, Point, Rect};
use lean_style::{AnimatedPart, ComputedStyle};

use crate::boxes::*;
use crate::finish::{is_item, stacks, transform};
use crate::paint::Painter;
use crate::paint_box::intersect;
use crate::{build, paint, LayoutResult, View};

/// An element that moves, or a part of one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Apart {
    /// The element.
    pub node: NodeId,
    /// What of it: the element itself, `::before`, `::after` or `::backdrop`.
    pub part: AnimatedPart,
    /// All that it may touch while it moves, in page coordinates.
    pub reach: Rect,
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
}

/// More than these are not recorded apart at a time.
const MOST: usize = 256;
/// One element that cannot be apart may keep others from it, but it is not
/// tried more often than this.
const TRIES: usize = 8;
/// A place in a list is marked with an empty clip at this height.
const MARK: f32 = -8_388_608.0;
/// The reach of a layer that has been moved is not known any more.
const FAR: f32 = 1e7;

const EVERYWHERE: Rect = Rect::new(-1e9, -1e9, 2e9, 2e9);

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
}

impl Moves {
    pub fn memory(&self) -> usize {
        self.places.borrow().capacity() * 48 + self.own.capacity() * 5
    }

    /// The boxes are about to change. Returns whether something moved.
    pub fn forget(&mut self) -> bool {
        self.places.get_mut().clear();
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
    /// There is an effect or a clip that is no rectangle.
    blocked: bool,
    fixed: bool,
}

/// What a painter needs to record elements apart.
#[derive(Default)]
pub struct Parting {
    /// Boxes to record apart, with their position in the request.
    wanted: HashMap<u32, (usize, NodeId, AnimatedPart)>,
    /// These layers and those around them.
    held: HashSet<u32>,
    pub around: Around,
    /// The same outside of every clip that is open.
    outside: Vec<Around>,
    /// What was recorded, in paint order.
    out: Vec<(usize, Moving)>,
    /// The corners of those boxes on the page.
    corners: HashMap<u32, Point>,
}

impl Parting {
    /// All that follows is inside of a clip.
    pub fn enter(&mut self, area: Rect, straight: bool) {
        self.outside.push(self.around);
        let a = &mut self.around;
        a.blocked |= !straight;
        a.room = Some(match a.room {
            None => area,
            Some(r) => intersect(r, area).unwrap_or(Rect::new(area.x, area.y, 0.0, 0.0)),
        });
    }

    /// The last clip ends.
    pub fn leave(&mut self) {
        self.around = self.outside.pop().unwrap_or(self.around);
    }

    /// All that follows is inside of an effect.
    pub fn block(&mut self) {
        self.around.blocked = true;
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
            let pad = t.size * 2.0;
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

/// What a list draws: calls `f` with the number of marks before it and the
/// area, after clips and transforms.
fn each_drawn(list: &DisplayList, mut f: impl FnMut(usize, Rect)) {
    // Looking at the commands leaves a copy of them in the list.
    let list = list.clone();
    let mut marks = 0;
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
                marks = r.x.max(0.0) as usize + 1;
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
                let Some(r) = bounds(&list, command) else {
                    continue;
                };
                if r.width <= 0.0 || r.height <= 0.0 {
                    continue;
                }
                let mut r = ts.map_rect(&r);
                if !is_finite(&r) {
                    f(marks, EVERYWHERE);
                    continue;
                }
                let filtered = groups.iter().any(|g| g.is_some());
                if !filtered {
                    r = cut(r, clip);
                }
                for (by, around) in groups.iter().rev().flatten() {
                    r = match by.is_finite() {
                        true => cut(r.inflate(*by), *around),
                        false => *around,
                    };
                }
                if r.width > 0.0 && r.height > 0.0 {
                    f(marks, r);
                }
            }
        }
    }
}

impl Painter<'_> {
    /// Whether a layer must be visited wherever it is.
    #[inline]
    pub fn holds(&self, id: u32) -> bool {
        self.apart.as_ref().is_some_and(|a| a.held.contains(&id))
    }

    /// Whether a layer is to be recorded apart, and can be.
    #[inline]
    pub fn parts(&self, id: u32) -> bool {
        let Some(a) = &self.apart else {
            return false;
        };
        let st = self.st(id);
        a.wanted.contains_key(&id)
            && !a.around.blocked
            && st.rare.backdrop_filter.is_empty()
            && st.rare.mix_blend_mode == lean_style::BlendMode::Normal
            && stacks(st, is_item(self.t, id))
    }

    /// Records a layer at (`x`, `y`) in a list of its own.
    pub fn record_apart(&mut self, id: u32, x: f32, y: f32) {
        // Nothing inside of it is recorded apart from it.
        let Some(mut a) = self.apart.take() else {
            return;
        };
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
        self.effects(id, x, y, r);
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
        let (i, node, part) = a.wanted[&id];
        a.out.push((
            i,
            Moving {
                node,
                part,
                list,
                area: Rect::new(x, y, 0.0, 0.0),
                matrix: match turned {
                    true => transform(st, r),
                    false => Affine::IDENTITY,
                },
                opacity: st.rare.opacity,
                clip: a.around.room.map(page),
                fixed: a.around.fixed,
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
    pub fn display_apart(
        &self,
        fonts: &FontContext,
        view: &View,
        apart: &[Apart],
    ) -> (DisplayList, Vec<Moving>) {
        let mut wanted = HashMap::new();
        for (i, a) in apart.iter().enumerate() {
            if wanted.len() == MOST {
                break;
            }
            if overlap(&reach_of(a), &view.clip.inflate(1.0)) {
                if let Some(p) = self.place(a.node, a.part) {
                    wanted.entry(p.id).or_insert((i, a.node, a.part));
                }
            }
        }
        for _ in 0..TRIES {
            if wanted.is_empty() {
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
                ..Default::default()
            }));
            p.draw();
            let (origin, visible) = (p.origin, p.visible);
            let Some(done) = p.apart.take() else {
                break;
            };
            let list = std::mem::take(&mut p.list);
            drop(p);
            wanted = done.wanted;
            let mut out = done.out;
            for (_, m) in &mut out {
                let mut area: Option<Rect> = None;
                each_drawn(&m.list, |_, r| {
                    area = Some(area.map_or(r, |a| join(a, r)));
                });
                m.area = area.unwrap_or(m.area);
            }
            let off = off_the_page(&list, apart, &out, origin, visible);
            if off.contains(&true) {
                let gone: Vec<usize> = (0..out.len())
                    .filter(|i| off[*i])
                    .map(|i| out[i].0)
                    .collect();
                wanted.retain(|_, w| !gone.contains(&w.0));
                continue;
            }
            let mut places = self.moves.places.borrow_mut();
            // The matrices of the next frames are about the same corners.
            for a in apart {
                if let Some(Some(p)) = places.get_mut(&(a.node, a.part)) {
                    p.corner = done.corners.get(&p.id).copied();
                }
            }
            return (list, out.into_iter().map(|(_, m)| m).collect());
        }
        (self.display_view(fonts, view), Vec::new())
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
            let b = t.b(l.id);
            if b.kind == Kind::Inline || b.extra & DEAD != 0 {
                continue;
            }
            let top = t.tops.iter().find(|top| top.behind == l.id);
            let key = match top {
                Some(top) => Some((top.node, AnimatedPart::Backdrop)),
                None if b.node != 0 => {
                    NodeId::from_index(b.node as usize).map(|n| (n, AnimatedPart::Element))
                }
                None => {
                    let part = match b.flags & (NO_START | NO_END) {
                        NO_START => AnimatedPart::Before,
                        NO_END => AnimatedPart::After,
                        _ => continue,
                    };
                    let mut up = b.parent;
                    while up != NONE && t.b(up).node == 0 {
                        up = t.b(up).parent;
                    }
                    let node = (up != NONE).then(|| t.b(up).node as usize);
                    node.and_then(NodeId::from_index).map(|n| (n, part))
                }
            };
            let Some(key) = key else {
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

/// The `reach` of an element, unless it means nothing.
fn reach_of(a: &Apart) -> Rect {
    match is_finite(&a.reach) {
        true => a.reach.inflate(1.0),
        false => EVERYWHERE,
    }
}

/// Which of the elements that were recorded apart have to stay on the page.
fn off_the_page(
    page: &DisplayList,
    apart: &[Apart],
    out: &[(usize, Moving)],
    origin: Point,
    visible: Rect,
) -> Vec<bool> {
    let shown = Rect::new(
        visible.x + origin.x,
        visible.y + origin.y,
        visible.width,
        visible.height,
    );
    // What each may touch, and what it touches now.
    let none = Rect::new(0.0, 0.0, 0.0, 0.0);
    let areas: Vec<(Rect, Rect)> = out
        .iter()
        .map(|(i, m)| {
            let cut = |r: Rect| {
                let r = intersect(r, shown);
                let r = match m.clip {
                    Some(c) => r.and_then(|r| intersect(r, c.inflate(1.0))),
                    None => r,
                };
                r.unwrap_or(none)
            };
            let now = m.matrix.map_rect(&m.area);
            let now = match is_finite(&now) {
                true => now.inflate(1.0),
                false => EVERYWHERE,
            };
            let now = match m.area.width > 0.0 && m.area.height > 0.0 {
                true => now,
                false => none,
            };
            (join_or(cut(reach_of(&apart[*i])), cut(now)), cut(now))
        })
        .collect();
    let mut off: Vec<bool> = out
        .iter()
        .map(|(_, m)| !m.list.backdrops().is_empty())
        .collect();
    // What the first ones reach together.
    let mut together = Vec::with_capacity(areas.len());
    let mut all = none;
    for (reach, _) in &areas {
        all = join_or(all, *reach);
        together.push(all);
    }
    each_drawn(page, |before, r| {
        let r = Rect::new(r.x + origin.x, r.y + origin.y, r.width, r.height);
        if before == 0 || !together.get(before - 1).is_some_and(|t| overlap(t, &r)) {
            return;
        }
        for i in 0..before {
            off[i] = off[i] || overlap(&areas[i].0, &r);
        }
    });
    // Those that stay are painted over the earlier ones.
    for i in (0..out.len()).rev() {
        off[i] = off[i] || (i + 1..out.len()).any(|k| off[k] && overlap(&areas[i].0, &areas[k].1));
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
fn only_moves(old: &ComputedStyle, new: &ComputedStyle) -> bool {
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
