//! What script learns from the host's layout: `IntersectionObserver` and
//! `ResizeObserver`, decided here and delivered in the prelude, and scrolling.
//!
//! Targets are looked at once per frame, when the host calls
//! [`JsRuntime::deliver_layout`](crate::JsRuntime::deliver_layout), and only
//! those with news reach the JavaScript heap. An observation does not keep its
//! target alive.

use std::collections::{BTreeMap, HashSet};

use lean_dom::{Document, NodeId};

use crate::bindings::{coarse, list_length, node_arg, throw_dom, wrap, Args, Ret, Scope, Natives};
use crate::error::{JsError, JsErrorKind};
use crate::event_loop::{self, checkpoint};
use crate::fastmap::FastMap;
use crate::ffi;
use crate::host::{
    ClipArea, DomView, ElementLayout, JsHost, ScrollAlign, ScrollBehavior, ScrollIntoView,
};
use crate::state::{Shared, State};

/// Observations a page may have; one more throws.
const MAX_TARGETS: usize = 1_000_000;
/// How often resize observers may set off a new layout in one frame. Each
/// round only reports elements deeper in the tree than the last one did.
const MAX_ROUNDS: usize = 64;

type Rect = [f64; 4];

/// One side of a `rootMargin`: a length in px, or a part of the root's size.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Margin {
    value: f64,
    relative: bool,
}

impl Margin {
    fn of(self, size: f64) -> f64 {
        if self.relative {
            size * self.value / 100.0
        } else {
            self.value
        }
    }
}

/// Which box of a `ResizeObserver`'s target is compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Watched {
    Content,
    Border,
    DevicePixels,
}

enum Last {
    /// The size reported last. NaN, which equals nothing, before that.
    Size(Watched, [f64; 2]),
    /// Previous threshold index, zero when out of sight.
    Reached(Option<usize>),
}

struct Target {
    /// `None` once it is not observed any more, until the list is tidied up.
    node: Option<NodeId>,
    last: Last,
}

enum What {
    Resize,
    Intersection {
        root: Option<NodeId>,
        /// Top, right, bottom, left.
        margins: [Margin; 4],
        scroll_margins: [Margin; 4],
        /// Ascending, never empty.
        thresholds: Box<[f64]>,
    },
}

struct Observer {
    what: What,
    targets: Vec<Target>,
    dead: usize,
}

impl Observer {
    fn forget(&mut self, node: NodeId) {
        let Some(t) = self.targets.iter_mut().find(|t| t.node == Some(node)) else {
            return;
        };
        t.node = None;
        self.dead += 1;
        if self.dead * 2 > self.targets.len() {
            self.targets.retain(|t| t.node.is_some());
            self.dead = 0;
        }
    }
}

/// The observers with targets, in the order they were made.
#[derive(Default)]
pub(crate) struct LayoutObservers {
    list: BTreeMap<u32, Observer>,
    by_node: FastMap<NodeId, Vec<u32>>,
    count: usize,
    /// Something was not reported yet, whatever the layout says.
    due: bool,
}

impl LayoutObservers {
    #[inline]
    pub fn active(&self) -> bool {
        !self.list.is_empty()
    }

    pub fn due(&self) -> bool {
        self.due && self.active()
    }

    /// Has the host deliver once more, though nothing has changed.
    pub fn ask_again(&mut self) {
        self.due = true;
    }

    /// As if nothing had been reported of these targets, as script was
    /// interrupted before it heard of them.
    fn forget_reports(&mut self, id: u32, nodes: &HashSet<NodeId>) {
        let Some(observer) = self.list.get_mut(&id) else {
            return;
        };
        for target in &mut observer.targets {
            if target.node.is_some_and(|n| nodes.contains(&n)) {
                match &mut target.last {
                    Last::Size(_, last) => *last = [f64::NAN; 2],
                    Last::Reached(last) => *last = None,
                }
            }
        }
    }

    fn add(&mut self, id: u32, what: impl FnOnce() -> What, node: NodeId, last: Last) {
        let ids = self.by_node.entry(node).or_default();
        let list = &mut self.list;
        if ids.contains(&id) {
            let targets = list.get_mut(&id).map(|o| o.targets.iter_mut());
            let known = targets.and_then(|mut t| t.find(|t| t.node == Some(node)));
            match (known, &last) {
                (Some(t), Last::Size(new, _)) => {
                    if matches!(t.last, Last::Size(old, _) if old == *new) {
                        return;
                    }
                    t.last = last;
                    self.due = true;
                }
                // Observing for intersection again changes nothing.
                _ => return,
            }
            return;
        }
        ids.push(id);
        let observer = list.entry(id).or_insert_with(|| Observer {
            what: what(),
            targets: Vec::new(),
            dead: 0,
        });
        observer.targets.push(Target {
            node: Some(node),
            last,
        });
        self.count += 1;
        self.due = true;
    }

    fn remove(&mut self, id: u32, node: NodeId) {
        let Some(ids) = self.by_node.get_mut(&node) else {
            return;
        };
        let Some(at) = ids.iter().position(|&i| i == id) else {
            return;
        };
        ids.remove(at);
        if ids.is_empty() {
            self.by_node.remove(&node);
        }
        self.leave(id, node);
    }

    fn leave(&mut self, id: u32, node: NodeId) {
        let Some(observer) = self.list.get_mut(&id) else {
            return;
        };
        observer.forget(node);
        self.count -= 1;
        if observer.targets.is_empty() {
            self.list.remove(&id);
        }
    }

    fn disconnect(&mut self, id: u32) {
        let Some(observer) = self.list.remove(&id) else {
            return;
        };
        for node in observer.targets.iter().filter_map(|t| t.node) {
            self.count -= 1;
            if let Some(ids) = self.by_node.get_mut(&node) {
                ids.retain(|&i| i != id);
                if ids.is_empty() {
                    self.by_node.remove(&node);
                }
            }
        }
    }

    /// Drops a node that was freed.
    pub fn freed(&mut self, node: NodeId) {
        for id in self.by_node.remove(&node).unwrap_or_default() {
            self.leave(id, node);
        }
    }

    pub fn bytes(&self) -> usize {
        let target = std::mem::size_of::<Target>();
        let lists: usize = self.list.values().map(|o| o.targets.capacity()).sum();
        lists * target + self.by_node.capacity() * 40
    }
}

// ----- geometry -----

/// Where two rectangles overlap; those that only touch do so in an empty one.
fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a[0].max(b[0]), a[1].max(b[1]));
    let w = (a[0] + a[2]).min(b[0] + b[2]) - x;
    let h = (a[1] + a[3]).min(b[1] + b[3]) - y;
    (w >= 0.0 && h >= 0.0).then_some([x, y, w, h])
}

fn expand(r: Rect, by: &[Margin; 4]) -> Rect {
    let (top, bottom) = (by[0].of(r[3]), by[2].of(r[3]));
    let (right, left) = (by[1].of(r[2]), by[3].of(r[2]));
    [
        r[0] - left,
        r[1] - top,
        (r[2] + left + right).max(0.0),
        (r[3] + top + bottom).max(0.0),
    ]
}

pub(crate) fn parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.parent(node).or_else(|| doc.shadow_host(node))
}

fn depth(doc: &Document, node: NodeId) -> usize {
    std::iter::successors(Some(node), |&n| parent(doc, n)).count()
}

/// Whether `node` is inside of `root`, also in a shadow tree there.
fn is_inside(doc: &Document, node: NodeId, root: NodeId) -> bool {
    std::iter::successors(parent(doc, node), |&n| parent(doc, n)).any(|n| n == root)
}

/// The answers of the host for one pass over all targets.
struct Boxes<'a, 'v> {
    view: &'a DomView<'v>,
    host: &'a mut dyn JsHost,
    viewport: Rect,
    clips: FastMap<NodeId, (Option<ClipArea>, Option<NodeId>)>,
}

impl Boxes<'_, '_> {
    fn of(&mut self, node: NodeId) -> Option<ElementLayout> {
        if self.view.index.known_connected(node) == Some(true) {
            self.host.element_layout(self.view, node)
        } else {
            None
        }
    }

    /// How a clipping element clips, and what clips the element itself.
    fn clip(&mut self, node: NodeId) -> (Option<ClipArea>, Option<NodeId>) {
        if let Some(known) = self.clips.get(&node) {
            return *known;
        }
        let clip = (
            self.host.clip_area(self.view, node),
            self.host.clipping_ancestor(self.view, node),
        );
        self.clips.insert(node, clip);
        clip
    }

    fn root(&mut self, root: Option<NodeId>) -> Rect {
        let doc = self.view.document;
        match root.filter(|&r| doc.is_element(r)) {
            None => self.viewport,
            Some(root) => match self.clip(root).0 {
                Some(clip) => clip.area,
                None => self.of(root).map_or([0.0; 4], |b| b.bounds),
            },
        }
    }

    /// The part of `bounds`, the box of `node`, that is seen in the root.
    fn seen(
        &mut self,
        (node, bounds): (NodeId, Rect),
        root: Option<NodeId>,
        area: Rect,
        scroll_margins: &[Margin; 4],
    ) -> Option<Rect> {
        let doc = self.view.document;
        let root = root.filter(|&r| doc.is_element(r));
        if root.is_some_and(|r| !is_inside(doc, node, r)) {
            return None;
        }
        let mut seen = bounds;
        let mut next = self.host.clipping_ancestor(self.view, node);
        // A host may be wrong, but not for ever.
        for _ in 0..1000 {
            let Some(by) = next else { break };
            if root.is_some_and(|r| r == by || !is_inside(doc, by, r)) {
                break;
            }
            let (clip, outer) = self.clip(by);
            if let Some(clip) = clip {
                let area = if clip.scrolls {
                    expand(clip.area, scroll_margins)
                } else {
                    clip.area
                };
                seen = overlap(seen, area)?;
            }
            next = outer;
        }
        overlap(seen, area)
    }
}

struct Seen {
    node: NodeId,
    intersects: bool,
    ratio: f64,
    bounds: Rect,
    part: Rect,
    root: Rect,
}

fn look_for_intersections(
    observers: &mut LayoutObservers,
    boxes: &mut Boxes,
) -> Vec<(u32, Vec<Seen>)> {
    let mut news = Vec::new();
    for (&id, observer) in &mut observers.list {
        let What::Intersection {
            root,
            margins,
            scroll_margins,
            thresholds,
        } = &observer.what
        else {
            continue;
        };
        let area = expand(boxes.root(*root), margins);
        let mut entries = Vec::new();
        for target in &mut observer.targets {
            let (Some(node), Last::Reached(last)) = (target.node, &mut target.last) else {
                continue;
            };
            let bounds = boxes.of(node).map(|b| b.bounds);
            let part =
                bounds.and_then(|b| boxes.seen((node, b), *root, area, scroll_margins));
            let size = bounds.map_or(0.0, |b| b[2] * b[3]);
            let ratio = match part {
                None => 0.0,
                Some(_) if size == 0.0 => 1.0,
                Some(p) => (p[2] * p[3] / size).clamp(0.0, 1.0),
            };
            // An element that has not reached the lowest threshold counts as
            // out of sight, which is what other browsers tell pages.
            let reached = match part {
                Some(_) => thresholds.partition_point(|&t| t <= ratio),
                None => 0,
            };
            if last.replace(reached) == Some(reached) {
                continue;
            }
            entries.push(Seen {
                node,
                intersects: reached > 0,
                ratio,
                bounds: bounds.unwrap_or_default(),
                part: part.unwrap_or_default(),
                root: area,
            });
        }
        if !entries.is_empty() {
            news.push((id, entries));
        }
    }
    news
}

struct Resized {
    node: NodeId,
    layout: ElementLayout,
}

/// Targets of a new size that are deeper in the tree than `below`, the depth
/// of the least deep one, and whether there are others.
fn look_for_sizes(
    observers: &mut LayoutObservers,
    boxes: &mut Boxes,
    below: usize,
    ratio: f64,
) -> (Vec<(u32, Vec<Resized>)>, usize, bool) {
    let (mut news, mut least, mut skipped) = (Vec::new(), usize::MAX, false);
    for (&id, observer) in &mut observers.list {
        if !matches!(observer.what, What::Resize) {
            continue;
        }
        let mut entries = Vec::new();
        for target in &mut observer.targets {
            let (Some(node), Last::Size(watched, last)) = (target.node, &mut target.last) else {
                continue;
            };
            let layout = boxes.of(node).unwrap_or_default();
            let content = [layout.content[2], layout.content[3]];
            let size = match watched {
                Watched::Content => content,
                Watched::Border => layout.border_size,
                Watched::DevicePixels => content.map(|v| (v * ratio).round()),
            };
            if size == *last || size.iter().any(|v| v.is_nan()) {
                continue;
            }
            let depth = depth(boxes.view.document, node);
            if depth <= below {
                skipped = true;
                continue;
            }
            *last = size;
            least = least.min(depth);
            entries.push(Resized { node, layout });
        }
        if !entries.is_empty() {
            news.push((id, entries));
        }
    }
    (news, least, skipped)
}

// ----- delivery -----

/// Calls `f` with the observers, the host and the document.
fn with_boxes<R>(
    scope: &v8::Isolate,
    f: impl FnOnce(&mut LayoutObservers, &mut Boxes, f64) -> R,
) -> R {
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let mut observers = std::mem::take(&mut state.layout);
    // Fills the index that `Boxes::of` asks.
    let root = state.doc.root();
    state.is_connected(root);
    let (width, height) = state.viewport;
    let ratio = state.device_pixel_ratio;
    let result = {
        let mut view = state.view();
        view.measuring_observers = true;
        let mut boxes = Boxes {
            view: &view,
            host: &mut **shared.host.borrow_mut(),
            viewport: [0.0, 0.0, width.into(), height.into()],
            clips: FastMap::default(),
        };
        f(&mut observers, &mut boxes, ratio)
    };
    state.layout = observers;
    result
}

/// Calls the hook for one observer with its entries, arrays of a node and
/// numbers.
fn tell<T>(
    scope: &mut v8::PinScope,
    id: u32,
    entries: &[T],
    parts: impl Fn(&T) -> (NodeId, Vec<f64>),
) {
    v8::scope!(let scope, scope);
    let shared = ffi::shared(scope);
    let list: Vec<v8::Local<v8::Value>> = {
        let state = &mut *shared.state.borrow_mut();
        entries
            .iter()
            .filter_map(|entry| {
                let (node, numbers) = parts(entry);
                // The callback before may have made it go.
                let node = Some(node).filter(|&n| state.doc.is_alive(n))?;
                let mut fields = vec![wrap(scope, state, node)?.into()];
                fields.extend(
                    numbers
                        .into_iter()
                        .map(|n| v8::Local::<v8::Value>::from(v8::Number::new(scope, n))),
                );
                Some(v8::Array::new_with_elements(scope, &fields).into())
            })
            .collect()
    };
    crate::html::complete(scope);
    let hook = shared.state.borrow().hooks.layout.clone();
    if let (Some(hook), false) = (hook, list.is_empty()) {
        let args = [
            v8::Integer::new_from_unsigned(scope, id).into(),
            v8::Array::new_with_elements(scope, &list).into(),
        ];
        event_loop::call(scope, &hook, &args);
    }
    checkpoint(scope);
}

/// An interrupt came: the observers that are left are told the next time.
fn tell_later(shared: &Shared, left: impl Iterator<Item = (u32, HashSet<NodeId>)>) {
    if !shared.heap.is_full() {
        let layout = &mut shared.state.borrow_mut().layout;
        left.for_each(|(id, nodes)| layout.forget_reports(id, &nodes));
        layout.ask_again();
    }
}

/// See [`JsRuntime::deliver_layout`](crate::JsRuntime::deliver_layout).
pub(crate) fn deliver(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    if !shared.state.borrow().layout.active() {
        return;
    }
    shared.state.borrow_mut().layout.due = false;
    let batch = event_loop::Batch::begin(scope);
    let mut below = 0;
    for round in 0.. {
        let (news, least, skipped) =
            with_boxes(scope, |observers, boxes, ratio| {
                // Past the last round, everything that is left is skipped.
                let below = if round < MAX_ROUNDS { below } else { usize::MAX };
                look_for_sizes(observers, boxes, below, ratio)
            });
        if news.is_empty() {
            if skipped {
                shared.state.borrow_mut().layout.due = true;
                let error = JsError::new(
                    JsErrorKind::Exception,
                    "ResizeObserver loop completed with undelivered notifications.",
                );
                // Harmless, and not for the host to report.
                event_loop::fire_error(scope, &error.into());
                checkpoint(scope);
            }
            break;
        }
        below = least;
        let mut news = news.into_iter();
        while let Some((id, entries)) = news.next() {
            tell(scope, id, &entries, |e| {
                let l = &e.layout;
                let mut numbers = l.content.to_vec();
                numbers.extend(l.border_size);
                numbers.push(l.vertical.into());
                (e.node, numbers)
            });
            if batch.is_cut(scope) {
                return tell_later(shared, news.map(|(id, list)| (id, list.iter().map(|e| e.node).collect())));
            }
        }
    }
    let time = coarse(event_loop::now(scope) - shared.time_origin.get());
    let news = with_boxes(scope, |observers, boxes, _| {
        look_for_intersections(observers, boxes)
    });
    let mut news = news.into_iter();
    while let Some((id, entries)) = news.next() {
        tell(scope, id, &entries, |e| {
            let mut numbers = vec![time, e.intersects.into(), e.ratio];
            for rect in [e.bounds, e.part, e.root] {
                numbers.extend(rect);
            }
            (e.node, numbers)
        });
        if batch.is_cut(scope) {
            return tell_later(shared, news.map(|(id, list)| (id, list.iter().map(|e| e.node).collect())));
        }
    }
}

// ----- what the prelude calls -----

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    use crate::bindings::add_native as add;
    add(s, natives, "watchSize", watch_size);
    add(s, natives, "watchSight", watch_sight);
    add(s, natives, "unwatch", unwatch);
    add(s, natives, "watches", watches);
    add(s, natives, "scrollBox", scroll_box);
    add(s, natives, "offsetParent", offset_parent);
    add(s, natives, "elementsAt", elements_at);
    add(s, natives, "offset", offset);
    add(s, natives, "offsetSize", offset_size);
    add(s, natives, "zoomOf", zoom_of);
    add(s, natives, "scrollTo", scroll_to);
    add(s, natives, "scrollIntoView", scroll_into_view);
}

fn numbers(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Vec<f64> {
    let Ok(array) = v8::Local::<v8::Array>::try_from(value) else {
        return Vec::new();
    };
    (0..list_length(array))
        .filter_map(|i| array.get_index(scope, i)?.number_value(scope))
        .collect()
}

fn watch(scope: Scope, args: &Args, rv: &mut Ret, what: impl FnOnce() -> What, last: Last) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let Some(node) = node_arg(scope, args.get(1)) else {
        return;
    };
    let shared = ffi::shared(scope);
    if !shared.host.borrow_mut().observes_layout() {
        rv.set_bool(false);
        return;
    }
    let full = {
        let layout = &mut shared.state.borrow_mut().layout;
        let full = layout.count >= MAX_TARGETS;
        if !full {
            layout.add(id, what, node, last);
        }
        full
    };
    if full {
        return throw_dom(scope, "QuotaExceededError", "too many observed elements");
    }
    rv.set_bool(true);
}

/// `watchSize(id, element, box)`: false if the host does not report layout.
fn watch_size(scope: Scope, args: Args, mut rv: Ret) {
    let watched = match args.get(2).uint32_value(scope) {
        Some(1) => Watched::Border,
        Some(2) => Watched::DevicePixels,
        _ => Watched::Content,
    };
    let last = Last::Size(watched, [f64::NAN; 2]);
    watch(scope, &args, &mut rv, || What::Resize, last);
}

/// `watchSight(id, element, root, margins, thresholds)`, as `watchSize`. The
/// margins are pairs of a number and whether it is a percentage, four of the
/// root and four of scroll containers.
fn watch_sight(scope: Scope, args: Args, mut rv: Ret) {
    let root = node_arg(scope, args.get(2));
    let sides = numbers(scope, args.get(3));
    let side = |i: usize| Margin {
        value: sides.get(i * 2).copied().unwrap_or(0.0),
        relative: sides.get(i * 2 + 1).is_some_and(|&r| r != 0.0),
    };
    let mut thresholds = numbers(scope, args.get(4));
    thresholds.sort_by(f64::total_cmp);
    if thresholds.is_empty() {
        thresholds.push(0.0);
    }
    let what = || What::Intersection {
        root,
        margins: [side(0), side(1), side(2), side(3)],
        scroll_margins: [side(4), side(5), side(6), side(7)],
        thresholds: thresholds.into(),
    };
    watch(scope, &args, &mut rv, what, Last::Reached(None));
}

/// `unwatch(id, element)`, or all elements without one.
fn unwatch(scope: Scope, args: Args, _rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let node = node_arg(scope, args.get(1));
    let layout = &mut ffi::shared(scope).state.borrow_mut().layout;
    match node {
        Some(node) => layout.remove(id, node),
        None => layout.disconnect(id),
    }
}

/// `watches(id)`: whether an observer has targets still.
fn watches(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    rv.set_bool(
        ffi::shared(scope)
            .state
            .borrow()
            .layout
            .list
            .contains_key(&id),
    );
}

/// The element of a question about scrolling, the first argument: `Some(None)`
/// for the viewport, given as `null`; `None` for one that is not in the
/// document.
fn scroller(scope: &mut v8::PinScope, args: &Args) -> Option<Option<NodeId>> {
    if args.get(0).is_null() {
        return Some(None);
    }
    let node = node_arg(scope, args.get(0))?;
    let connected = ffi::shared(scope)
        .state
        .borrow_mut()
        .is_connected(node);
    connected.then_some(Some(node))
}

fn ask<R>(scope: &v8::Isolate, f: impl FnOnce(&mut dyn JsHost, &DomView) -> R) -> R {
    let shared = ffi::shared(scope);
    let state: &mut State = &mut shared.state.borrow_mut();
    let view = state.view();
    let host = &mut *shared.host.borrow_mut();
    f(&mut **host, &view)
}

/// `scrollBox(element, frame)`: `[x, y, width and height of the content, the client
/// box]`, or `undefined`. With `frame` the content is not measured.
fn scroll_box(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = scroller(scope, &args) else {
        return;
    };
    let frame = args.get(1).is_true();
    let found = ask(scope, |host, view| {
        let found = match frame {
            true => host.scroll_frame(view, node),
            false => host.scroll_box(view, node),
        };
        Some((found?, node.map_or(1.0, |n| host.zoom(view, n))))
    });
    if let Some((b, zoom)) = found {
        let ([x, y], [w, h], [left, top, cw, ch]) = (b.offset, b.content, b.client);
        let values = [x, y, w, h, left, top, cw, ch].map(|v| v8::Number::new(scope, v / zoom).into());
        rv.set(v8::Array::new_with_elements(scope, &values).into());
    }
}

fn body_of(doc: &lean_dom::Document) -> Option<NodeId> {
    let html = doc.document_element().filter(|&e| doc.tag(e) == Some(lean_dom::atoms::HTML))?;
    crate::bindings::child_with(doc, html, &[lean_dom::atoms::BODY, lean_dom::atoms::FRAMESET])
}

/// The element that `offsetLeft` and `offsetTop` of `el` count from; `None` for
/// the page.
fn offset_parent_of(host: &mut dyn JsHost, view: &DomView, el: NodeId) -> Option<NodeId> {
    use lean_dom::atoms as a;
    let doc = view.document;
    if body_of(doc) == Some(el) || doc.document_element() == Some(el) {
        return None;
    }
    host.layout_rect(view, el)?;
    // Whether `position: fixed` in there is not fixed to the viewport.
    let holds_fixed = |host: &mut dyn JsHost, node| {
        ["transform", "perspective", "filter", "backdrop-filter", "translate", "rotate", "scale"]
            .into_iter()
            .any(|p| {
                host.computed_style(view, node, p)
                    .is_some_and(|v| !v.is_empty() && v != "none")
            })
    };
    let position = host.computed_style(view, el, "position");
    let fixed = position.as_deref() == Some("fixed");
    let positioned = position.is_some_and(|p| !p.is_empty() && p != "static");
    // Not one in a shadow tree that `el` is not in.
    let visible = |node| {
        let Some(root) = doc.containing_shadow_root(node) else {
            return true;
        };
        let mut own = doc.containing_shadow_root(el);
        while let Some(r) = own {
            if r == root {
                return true;
            }
            own = doc
                .shadow_host(r)
                .and_then(|h| doc.containing_shadow_root(h));
        }
        false
    };
    let mut next = doc.flat_parent_element(el);
    while let Some(node) = next {
        next = doc.flat_parent_element(node);
        let shown = !doc.has_shadow_roots() || visible(node);
        let body = body_of(doc) == Some(node);
        if fixed {
            if shown && holds_fixed(host, node) {
                return Some(node);
            }
            continue;
        }
        if body {
            return Some(node);
        }
        let table = !positioned
            && doc.is_html_element(node)
            && matches!(doc.tag(node), Some(a::TD | a::TH | a::TABLE));
        if shown
            && (table
                || host
                    .computed_style(view, node, "position")
                    .is_some_and(|p| !p.is_empty() && p != "static")
                || holds_fixed(host, node))
        {
            return Some(node);
        }
    }
    None
}

/// `offsetParent(element)`
fn offset_parent(scope: Scope, args: Args, mut rv: Ret) {
    let Some(Some(node)) = scroller(scope, &args) else {
        return rv.set_null();
    };
    let found = ask(scope, |host, view| offset_parent_of(host, view, node));
    match found {
        Some(node) => {
            let state = &mut *ffi::shared(scope).state.borrow_mut();
            crate::bindings::return_node(scope, &mut rv, state, Some(node));
        }
        None => rv.set_null(),
    }
}

/// `elementsAt(x, y, root, one)`: what is there, the element on top first, with
/// `one` nothing but that. Those in shadow trees other than `root` are given as
/// their hosts.
fn elements_at(scope: Scope, args: Args, mut rv: Ret) {
    let [x, y] = [0, 1].map(|i| args.get(i).number_value(scope).unwrap_or(f64::NAN));
    let asked = node_arg(scope, args.get(2));
    let one = args.get(3).is_true();
    let mut found = ask(scope, |host, view| {
        let doc = view.document;
        let known = match one {
            true => host.element_at(view, x, y),
            false => host.elements_at(view, x, y),
        };
        let mut found = known.unwrap_or_else(|| {
            let Some(body) = body_of(doc) else {
                return Vec::new();
            };
            let mut all: Vec<NodeId> = doc.descendants(body).filter(|&n| doc.is_element(n)).collect();
            all.retain(|&n| {
                let hit = host.layout_rect(view, n).is_some_and(|[left, top, w, h]| {
                    x >= left && y >= top && x < left + w && y < top + h
                });
                let none = |host: &mut dyn JsHost, name: &str, value: &str| {
                    host.computed_style(view, n, name).as_deref() == Some(value)
                };
                hit && !none(host, "visibility", "hidden") && !none(host, "pointer-events", "none")
            });
            all.reverse();
            all.extend(Some(body).filter(|&b| !all.contains(&b)));
            all.extend(doc.document_element());
            all
        });
        for node in &mut found {
            while let Some(root) = doc.containing_shadow_root(*node).filter(|r| Some(*r) != asked) {
                let Some(outer) = doc.shadow_host(root) else { break };
                *node = outer;
            }
        }
        found.dedup();
        found
    });
    let state = &mut *ffi::shared(scope).state.borrow_mut();
    found.retain(|&n| state.doc.is_element(n));
    if one {
        found.truncate(1);
    }
    let nodes: Vec<v8::Local<v8::Value>> = found
        .into_iter()
        .filter_map(|n| Some(crate::bindings::wrap(scope, state, n)?.into()))
        .collect();
    rv.set(v8::Array::new_with_elements(scope, &nodes).into());
}

/// `offset(element, axis)`: `offsetLeft` for 0, `offsetTop` for 1.
fn offset(scope: Scope, args: Args, mut rv: Ret) {
    let axis = usize::from(args.get(1).is_true());
    let Some(Some(node)) = scroller(scope, &args) else {
        return rv.set_int32(0);
    };
    let value = ask(scope, |host, view| {
        let doc = view.document;
        let own = host
            .flat_rect(view, node)
            .filter(|_| body_of(doc) != Some(node))?[axis];
        let page = |host: &mut dyn JsHost| host.scroll_box(view, None).map_or(0.0, |b| b.offset[axis]);
        let parent = offset_parent_of(host, view, node);
        let position = |host: &mut dyn JsHost, node| host.computed_style(view, node, "position");
        let Some(parent) = parent else {
            // Fixed to the viewport, or the root element.
            let fixed = position(host, node).as_deref() == Some("fixed");
            return Some(own + if fixed { 0.0 } else { page(host) });
        };
        // The scrolling of what is in between does not count.
        let mut scrolled = 0.0;
        let mut next = doc.flat_parent_element(node);
        while let Some(n) = next {
            if body_of(doc) != Some(n) && doc.document_element() != Some(n) {
                scrolled += host.scroll_frame(view, Some(n)).map_or(0.0, |b| b.offset[axis]);
            }
            if n == parent {
                break;
            }
            next = doc.flat_parent_element(n);
        }
        // Browsers count from the page for a body that is not positioned.
        if body_of(doc) == Some(parent)
            && position(host, parent).is_none_or(|p| p.is_empty() || p == "static")
        {
            return Some(own + scrolled + page(host));
        }
        let edge = host.flat_rect(view, parent)?[axis]
            + host.scroll_frame(view, Some(parent)).map_or(0.0, |b| b.client[axis]);
        Some(own + scrolled - edge)
    });
    let zoom = ask(scope, |host, view| host.zoom(view, node));
    rv.set_int32((value.unwrap_or(0.0) / zoom).round() as i32);
}

/// `offsetSize(element, axis, content)`: `offsetWidth` for 0, `offsetHeight` for
/// 1; with `content` the same without padding and border.
fn offset_size(scope: Scope, args: Args, mut rv: Ret) {
    let axis = usize::from(args.get(1).is_true());
    let content = args.get(2).is_true();
    let Some(Some(node)) = scroller(scope, &args) else {
        return rv.set_int32(0);
    };
    // An inline element has no box of its own, and may be known by its place only.
    let boxed = |b: &ElementLayout| b.border_size != [0.0; 2];
    let size = ask(scope, |host, view| match host.element_layout(view, node).filter(boxed) {
        Some(b) if content => b.content[2 + axis],
        Some(b) => b.border_size[if b.vertical { 1 - axis } else { axis }],
        None => host.flat_rect(view, node).map_or(0.0, |r| r[2 + axis]),
    });
    let zoom = ask(scope, |host, view| host.zoom(view, node));
    rv.set_int32((size / zoom).round() as i32);
}

/// `zoomOf(element)`: `currentCSSZoom`.
fn zoom_of(scope: Scope, args: Args, mut rv: Ret) {
    let zoom = match scroller(scope, &args) {
        Some(Some(node)) => ask(scope, |host, view| host.zoom(view, node)),
        _ => 1.0,
    };
    // It was worked out with less precision than it is told with.
    rv.set_double((zoom * 1e5).round() / 1e5);
}

/// `scrollTo(element, x, y, behavior)`
fn scroll_to(scope: Scope, args: Args, _rv: Ret) {
    let Some(node) = scroller(scope, &args) else {
        return;
    };
    let to = [1, 2].map(|i| args.get(i).number_value(scope).unwrap_or(0.0));
    let how = behavior(args.get(3).uint32_value(scope));
    if to.iter().all(|v| v.is_finite()) {
        ask(scope, |host, view| {
            let zoom = node.map_or(1.0, |n| host.zoom(view, n));
            host.scroll_to(view, node, to.map(|v| v * zoom), how)
        });
    }
}

fn behavior(number: Option<u32>) -> ScrollBehavior {
    match number {
        Some(1) => ScrollBehavior::Instant,
        Some(2) => ScrollBehavior::Smooth,
        _ => ScrollBehavior::Auto,
    }
}

/// `scrollIntoView(element, block, inline, behavior)`
fn scroll_into_view(scope: Scope, args: Args, _rv: Ret) {
    let Some(Some(node)) = scroller(scope, &args) else {
        return;
    };
    let [block, inline] = [1, 2].map(|i| match args.get(i).uint32_value(scope) {
        Some(1) => ScrollAlign::Center,
        Some(2) => ScrollAlign::End,
        Some(3) => ScrollAlign::Nearest,
        _ => ScrollAlign::Start,
    });
    let how = ScrollIntoView {
        block,
        inline,
        behavior: behavior(args.get(3).uint32_value(scope)),
    };
    ask(scope, |host, view| host.scroll_into_view(view, node, how));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlaps() {
        let a = [0.0, 0.0, 10.0, 10.0];
        assert_eq!(
            overlap(a, [5.0, -5.0, 10.0, 10.0]),
            Some([5.0, 0.0, 5.0, 5.0])
        );
        assert_eq!(
            overlap(a, [10.0, 0.0, 5.0, 5.0]),
            Some([10.0, 0.0, 0.0, 5.0])
        );
        assert_eq!(overlap(a, [11.0, 0.0, 5.0, 5.0]), None);
        assert_eq!(overlap(a, [f64::NAN; 4]).is_some_and(|r| r[2].is_nan()), false);
    }
}
