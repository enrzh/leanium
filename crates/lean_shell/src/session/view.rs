//! What a page looks like at the moment, shared by the session and by the
//! host that answers its scripts.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{atoms, Document, NodeId};
use lean_js::{
    AnimationClock, AnimationComposite, AnimationInfo, AnimationKeyframe, AnimationNumber, AnimationRequest, AnimationTiming, CssValue,
};
use lean_js::{BlobData, ChosenFile, Databases, FieldEdit, FrameInit, HostArg, ImageRequest, ImageState, InputFile, JsValue, NavigationKind, NavigationRequest};
use lean_js::{
    BroadcastGroup, CanvasCommand, CanvasFont, CanvasId, CanvasTextMetrics, GlAnswer, GlAttributes, GlData, ClipArea, CodeCache, CodeCacheKey, ContentCheck, FontOrder, FoundFont, DomView, ElementLayout, FetchOptions, FetchRequest, JsError,
    JsHost, LinkSheet, LogLevel, Permission, PermissionAsk, MediaId, MediaRequest, MediaSupport, ResponseInfo, ScrollBehavior, ScrollBox, ScrollIntoView, ServiceNote, SocketMessage, SocketRequest, SourceAnswer, SourceOrder, TopLayerKind, TrustedTypes, UserState, Waker, WorkerRequest, WriteOutcome,
};
use lean_layout::{layout_near, BoxIndex, Change, LayoutResult, Progress, ResolvedImage, Size, Updated};
use lean_paint::{FontContext, ImageStore, Point, Rect};
use lean_style::{
    ContentVisibility, ElementStates, MediaQueryList, StyleChange, StyleContext, StyleMap, Url};

use super::clicked::{Clicked, MAX_WAITING};
use super::forms::takes_text;
use super::glide::Glides;
use super::input::link_of;
use super::moves::Moves;
use super::play::Plays;
use super::screen::Screen;
use crate::canvas::{self, SharedCanvases};
use crate::computed::{computed_value, other_value, is_sized, tracks};
use crate::frames::{Whom, TOP};
use crate::incremental::{style_anew, Look};
use crate::page::LoadedImage;
use crate::places::{shift, stuck, Places, Scrolls};
use crate::pseudo_values;
use crate::render::resolved;
use crate::security::{PageSecurity, WantsPermission};
use crate::script_host::{too_deep, user_state, Services, ShellHost};
use crate::shadow::Sheets;
use crate::svg::Drawings;
use crate::web_moves::css_value;

/// Scripts can have style and layout computed for this long per task. After
/// that they get the last answers, however old.
const LAYOUT_BUDGET: Duration = Duration::from_millis(1000);
/// Wishes for permissions that wait at most until the session collects them.
const MAX_WANTS: usize = 64;
/// Console messages kept until the session collects them.
const MAX_CONSOLE: usize = 200;
/// Milliseconds from one frame to the next.
const FRAME_MS: f64 = 1000.0 / 60.0;
/// Nodes that scripts have measured and that stay laid out.
const MEASURED: usize = 32;

/// The images of a live page.
pub(crate) struct Images {
    pub store: Rc<ImageStore>,
    /// What scripts have drawn.
    pub canvases: SharedCanvases,
    /// By absolute URL; `None` for those that are on their way or failed.
    pub by_url: HashMap<String, Option<LoadedImage>>,
    /// Those that will not come, by the same names.
    pub failed: HashSet<String>,
    /// What elements show, and its pixels per CSS px.
    pub by_node: HashMap<NodeId, (String, f32)>,
    /// Pictures made from inline `<svg>` elements.
    pub drawings: RefCell<Drawings>,
}

impl Images {
    fn at(&self, url: &str) -> Option<&LoadedImage> {
        self.by_url.get(url).or_else(|| self.by_url.get(url.split_once('#')?.0))?.as_ref()
    }
}

impl Images {
    /// The picture of an element, if it is here.
    fn shown(&self, node: NodeId) -> Option<&LoadedImage> {
        self.at(&self.by_node.get(&node)?.0)
    }
}

struct Resolver<'a>(&'a Images, &'a StyleMap, &'a FontContext);

impl lean_layout::ImageResolver for Resolver<'_> {
    fn element_image(&self, doc: &Document, element: NodeId) -> Option<ResolvedImage> {
        if doc.tag(element) == Some(atoms::SVG) {
            return self.0.drawings.borrow_mut().picture(
                doc,
                self.1,
                &self.0.store,
                self.2,
                element,
                self,
            );
        }
        if matches!(doc.tag(element), Some(atoms::CANVAS | atoms::IFRAME)) {
            return self.0.canvases.borrow().picture(doc, element);
        }
        // A film that has begun is before the poster.
        if doc.tag(element) == Some(atoms::VIDEO) {
            if let Some(frame) = self.0.canvases.borrow().picture(doc, element) {
                return Some(frame);
            }
        }
        let (url, density) = self.0.by_node.get(&element)?;
        self.0.at(url).map(|i| resolved(i, *density))
    }
    fn has_failed(&self, _: &Document, element: NodeId) -> bool {
        self.0.by_node.get(&element).is_some_and(|u| self.0.failed.contains(&u.0))
    }
    fn url_image(&self, url: &str) -> Option<ResolvedImage> {
        self.0.at(url).map(|i| resolved(i, 1.0))
    }
    fn intrinsic_size(&self, id: lean_paint::ImageId) -> Option<lean_paint::IntrinsicSize> {
        self.0.store.intrinsic_size(id)
    }
}

/// A message of the bridge script, with the nodes that belong to it.
#[derive(Debug)]
pub(crate) struct Message {
    pub kind: String,
    pub args: Vec<String>,
    pub nodes: Vec<NodeId>,
    /// Of an entry in the history, as the script engine wrote it.
    pub state: Vec<u8>,
    /// The link that script has clicked.
    pub clicked: Option<Box<Clicked>>,
    /// What is under the `blob:` URL that script leads to, as it was then.
    pub made: Option<BlobData>,
}

pub(crate) struct View {
    pub cx: StyleContext<'static>,
    /// The URL that the document has given itself, or moved to.
    pub url: Option<Url>,
    pub states: ElementStates,
    pub styles: Option<StyleMap>,
    pub layout: Option<LayoutResult>,
    /// The layout before the current one, until the session has compared them.
    pub old: Option<LayoutResult>,
    /// The current layout was changed in place since `old` was last taken, so
    /// `old` says nothing about what was painted.
    pub edited: bool,
    pub(super) transition: Option<Box<super::transition::Transition>>,
    /// Offsets of scrolled elements.
    pub scrolls: HashMap<NodeId, Point>,
    /// Script has marked ranges with `CSS.highlights`.
    pub has_highlights: bool,
    /// They are others since the page was painted.
    pub new_highlights: bool,
    /// Counts layouts.
    pub generation: u64,
    // Copyable page text survives scrolling and paint-only frames.
    pub(super) service: Option<(super::hit::Selection, Option<String>)>,
    // Repeated animation updates on the same elements rarely change how their text copies.
    pub(super) copy_styles: Vec<(
        NodeId,
        lean_style::Display,
        lean_style::UserSelect,
        lean_style::Visibility,
        lean_style::WhiteSpace,
    )>,
    /// The same for the places and sizes of boxes alone.
    pub geometry: u64,
    /// What has happened to the page, for an open search.
    pub(super) heard: super::find::Heard,
    /// Why the whole page was laid out, with counts.
    pub rebuilt: BTreeMap<&'static str, usize>,
    /// The versions of the document that styles and layout belong to. `None`
    /// if it was changed since in a way that has no version.
    pub style_version: Option<u64>,
    pub layout_version: Option<u64>,
    /// A script had styles or layout computed since this was last reset.
    pub computed: bool,
    /// For bringing them up to date while a script runs.
    pub look: Look,
    /// What that has changed since then; `None` for everything.
    pub touched: Option<Vec<Change>>,
    /// Script knows that something was shown, and that it had content.
    pub shown: (bool, bool),
    pub presence: super::presence::Presence,
    /// States that the styles do not know yet.
    pub states_changed: Vec<StyleChange>,
    /// Those that scripts have changed, until the session has taken them over.
    pub states_told: Vec<StyleChange>,
    /// Whether something that gets the focus shows it (`:focus-visible`). Not
    /// after the pointer has given it to something, until a key is pressed.
    pub shows_focus: bool,
    /// What CSS moves.
    pub(super) moves: Moves,
    /// What fills the screen.
    pub(super) screen: Screen,
    /// Pictures that move.
    pub(super) plays: Plays,
    /// Elements whose picture has arrived since the last layout.
    pub arrived: Vec<NodeId>,
    pub fonts: Option<FontContext>,
    pub images: Images,
    pub scroll: (f32, f32),
    /// A script has scrolled the page, which the browser does not know yet.
    pub page_moved: bool,
    /// What scrolls bit by bit.
    pub(super) glides: Glides,
    /// What was scrolled by script since the last frame, which fires `scroll`:
    /// elements, or `None` for the page.
    pub scrolled: Vec<Option<NodeId>>,
    /// While that is of interest: what has been scrolled, where it was before,
    /// and whether it was among `scrolled` by then.
    pub(super) journal: Option<Vec<(Option<NodeId>, Point, bool)>>,
    /// Where the page begins: at the right for `vertical-rl`.
    pub start: Point,
    /// Finds boxes in the layout.
    pub index: crate::places::Index,
    /// How long the next layout for another size may take; the rest is for the
    /// one after that.
    pub until: Option<Instant>,
    /// The page has elements with `content-visibility: auto`. Of those that are
    /// far away, the content is not laid out.
    pub leaves_out: bool,
    /// Nodes that are laid out all the same: the focused one and the ends of
    /// the selection, and those that a script has measured last.
    pub kept: Vec<NodeId>,
    pub measured: VecDeque<NodeId>,
    /// Observers are told where things are. What is left out is nowhere.
    pub observing: bool,
    /// When the last frame began, if there will be another one.
    pub framed_at: Option<Instant>,
    pub messages: Vec<Message>,
    /// One slot per nested formdata dispatch, consumed before navigation.
    pub post_files: Vec<Option<Vec<super::files::Held>>>,
    /// What script wants that needs a word of the user.
    pub wants: Vec<WantsPermission>,
    pub console: Vec<(LogLevel, String)>,
    /// Script has opened the document anew, and with that no listener is there
    /// any more, not even that of the bridge.
    pub opened: bool,
}

impl View {
    pub fn viewport(&self) -> Size {
        Size::new(self.cx.viewport.0, self.cx.viewport.1)
    }

    /// Styles the whole document. `freed` are the nodes freed since it was styled
    /// last, if that is known: then what moves goes on.
    pub fn style_all(&mut self, doc: &Document, sheets: Sheets, freed: Option<Vec<NodeId>>) {
        self.service = None;
        self.copy_styles.clear();
        self.keep_time();
        let cx = self.cx.clone();
        let cx = sheets.dress(&cx, Some(&self.states));
        style_anew(&mut self.styles, doc, &cx, sheets.document, freed);
        self.look.forget();
        self.states_changed.clear();
    }

    /// Brings the styles up to date with a document as `look` has followed it,
    /// as while a script runs.
    pub fn follow(&mut self, doc: &Document, sheets: Sheets) {
        self.service = None;
        self.copy_styles.clear();
        self.keep_time();
        let cx = self.cx.clone();
        let states = std::mem::take(&mut self.states_changed);
        let cx = sheets.dress(&cx, Some(&self.states));
        self.look.restyle(&mut self.styles, doc, &cx, sheets.document, states);
        let new = self.look.behind().map(<[Change]>::to_vec);
        self.touched = match (self.touched.take(), new) {
            (Some(mut all), Some(new)) if all.len() + new.len() < 4000 => {
                all.extend(new);
                Some(all)
            }
            _ => None,
        };
    }

    /// Brings the layout up to date with the styles after
    /// [`follow`](Self::follow).
    pub fn catch_up(&mut self, doc: &Document, sheets: Sheets) {
        match self.look.for_layout() {
            Some(mut changes) if self.layout.is_some() => {
                changes.extend(self.arrived.drain(..).map(Change::Content));
                if !changes.is_empty() || self.is_resized() || self.wants_update() {
                    self.update(doc, sheets, &changes);
                }
            }
            _ => self.lay_out(doc, sheets),
        }
    }

    /// Lays the document out. The styles must be up to date.
    pub fn lay_out(&mut self, doc: &Document, sheets: Sheets) {
        let size = self.viewport();
        let Some(styles) = &mut self.styles else { return };
        self.arrived.clear();
        let fonts = self.fonts.get_or_insert_with(FontContext::new);
        self.images.drawings.borrow_mut().begin();
        let near = near(self.scroll, size);
        let relevant: Vec<NodeId> = self.kept.iter().chain(&self.measured).copied().filter(|n| doc.is_alive(*n)).collect();
        let resolver = Resolver(&self.images, styles, fonts);
        let mut new = if self.cx.media == lean_style::MediaType::Print {
            lean_layout::layout_document(doc, styles, fonts, &resolver, size)
        } else {
            layout_near(doc, styles, fonts, &resolver, size, near, &relevant)
        };
        settle(&mut new, styles, fonts, (doc, sheets), &self.cx, &self.states, &self.images);
        self.images.drawings.borrow_mut().end(&self.images.store);
        self.index.clear();
        // A new layout does not know this.
        new.scroll_page(Point::new(self.scroll.0, self.scroll.1));
        let old = self.layout.replace(new);
        self.keep_offsets();
        let why = if old.is_none() { "first layout" } else { "size, fonts, style sheets or too many changes" };
        *self.rebuilt.entry(why).or_default() += 1;
        if self.old.is_none() && !self.edited {
            self.old = old;
        }
        self.service = None;
        self.copy_styles.clear();
        self.generation += 1;
        self.geometry += 1;
        self.heard.add(None);
        self.show_near(doc, sheets);
    }

    /// Lays out what has come near the viewport, and leaves out what is far
    /// from it. What is seen stays in its place.
    pub fn show_near(&mut self, doc: &Document, sheets: Sheets) {
        let size = self.viewport();
        // As far from the start as before.
        let start = self.layout.as_ref().map(LayoutResult::initial_scroll).unwrap_or_default();
        if start != self.start {
            let old = std::mem::replace(&mut self.start, start);
            self.scroll_page((self.scroll.0 + start.x - old.x, self.scroll.1 + start.y - old.y));
        }
        let Some(styles) = &self.styles else { return };
        let mut snaps = false;
        self.leaves_out = false;
        for s in styles.styles() {
            self.leaves_out |= s.rare.content_visibility == ContentVisibility::Auto;
            snaps |= s.scroll().scroll_snap_type.axis != lean_style::SnapAxis::None;
        }
        if snaps {
            self.snap_again();
        }
        let (Some(styles), Some(layout)) = (&mut self.styles, &mut self.layout) else { return };
        if self.cx.media == lean_style::MediaType::Print || !self.leaves_out || layout.pending_viewport().is_some() {
            return;
        }
        let fonts = self.fonts.get_or_insert_with(FontContext::new);
        self.measured.retain(|n| doc.is_alive(*n));
        let relevant: Vec<NodeId> = self.kept.iter().chain(&self.measured).copied().filter(|n| doc.is_alive(*n)).collect();
        let visible = Rect::new(self.scroll.0, self.scroll.1, size.width, size.height);
        let mut points = [1.0, size.height / 4.0, size.height / 2.0].into_iter();
        let anchor = if self.scroll.1 <= 0.0 {
            None
        } else {
            points.find_map(|y| {
                let node = layout.hit_test(doc, fonts, visible, Point::new(size.width / 2.0, y))?.node;
                let fixed = shift(doc, styles, &self.scrolls, node).1;
                Some((node, layout.node_rect(node).filter(|_| !fixed)?.y))
            })
        };
        let images = Resolver(&self.images, styles, fonts);
        if layout.show_near(doc, styles, fonts, &images, near(self.scroll, size), &relevant) == Updated::Nothing {
            return;
        }
        if settle(layout, styles, fonts, (doc, sheets), &self.cx, &self.states, &self.images) {
            self.heard.add(None);
        }
        self.index.clear();
        let by = anchor.and_then(|(node, y)| Some(layout.node_rect(node)?.y - y)).unwrap_or(0.0);
        if by.abs() >= 0.5 {
            let most = (layout.content_size().height - size.height).max(0.0);
            self.scroll_page((self.scroll.0, (self.scroll.1 + by).clamp(0.0, most)));
        }
        self.moved();
    }

    /// Lays out a node that is left out because it is far away.
    pub fn reveal(&mut self, doc: &Document, sheets: Sheets, node: NodeId) {
        if !self.leaves_out || self.observing {
            return;
        }
        let (Some(styles), Some(layout)) = (&self.styles, &self.layout) else { return };
        let out = layout.skipped_by(doc, styles, node).filter(|(_, how)| *how == ContentVisibility::Auto);
        if out.is_some() {
            if self.measured.len() >= MEASURED {
                self.measured.pop_front();
            }
            self.measured.push_back(node);
            self.show_near(doc, sheets);
        }
    }

    /// Whether the layout is on its way to another size of the window. Until
    /// then it is as it was.
    pub fn is_unfinished(&self) -> bool {
        self.layout.as_ref().is_some_and(|l| l.pending_viewport().is_some())
    }

    /// Whether the layout is for another size of the window.
    pub fn is_resized(&self) -> bool {
        self.layout.as_ref().is_some_and(|l| l.viewport() != self.viewport())
    }

    /// Whether the layout wants to be made again without any change: a box
    /// that follows an anchor does not fit anymore where it is.
    pub fn wants_update(&self) -> bool {
        self.layout.as_ref().is_some_and(LayoutResult::wants_update)
    }

    /// Tells the layout how far the page is scrolled: what follows an anchor
    /// on the other side of fixed and scrolling moves with that.
    pub fn follow_scroll(&mut self) {
        let at = Point::new(self.scroll.0, self.scroll.1);
        if self.layout.as_mut().is_some_and(|l| l.scroll_page(at)) {
            self.index.clear();
            self.moved();
        }
    }

    /// Brings the layout up to date with changes to the document and its
    /// styles, and with the size of the window.
    pub fn update(&mut self, doc: &Document, sheets: Sheets, changes: &[Change]) {
        if (self.service.is_some() || !self.copy_styles.is_empty())
            && (!changes.is_empty() || self.is_resized())
        {
            let style = |change: &Change| {
                let Change::Style(node, _) = change else {
                    return None;
                };
                let s = self.styles.as_ref()?.get(*node)?;
                Some((
                    *node,
                    s.layout.display,
                    s.text.user_select,
                    s.text.visibility,
                    s.text.white_space,
                ))
            };
            let current = if changes.len() <= 64 && !self.is_resized() {
                changes.iter().map(style).collect::<Option<Vec<_>>>()
            } else {
                None
            };
            if current.as_ref() != Some(&self.copy_styles) {
                self.service = None;
                self.copy_styles = current.unwrap_or_default();
            }
        }
        let (size, resized) = (self.viewport(), self.is_resized());
        let (Some(styles), Some(layout)) = (&mut self.styles, &mut self.layout) else {
            return self.lay_out(doc, sheets);
        };
        self.heard.add(Some(changes));
        self.arrived.clear();
        let fonts = self.fonts.get_or_insert_with(FontContext::new);
        self.images.drawings.borrow_mut().changed();
        let resolver = Resolver(&self.images, styles, fonts);
        let updated = match self.until.take().filter(|_| resized) {
            Some(until) => {
                let mut late = || Instant::now() >= until;
                match layout.resize_until(doc, styles, fonts, &resolver, size, changes, &mut late) {
                    Progress::Done(updated) => updated,
                    Progress::Pending => return,
                }
            }
            None => layout.resize(doc, styles, fonts, &resolver, size, changes),
        };
        if let Some(why) = layout.rebuilt_because().filter(|_| updated == Updated::Rebuilt) {
            *self.rebuilt.entry(why).or_default() += 1;
        }
        let settled = settle(layout, styles, fonts, (doc, sheets), &self.cx, &self.states, &self.images);
        if settled {
            self.service = None;
            self.copy_styles.clear();
            self.heard.add(None);
        }
        // The box index contains only node and box numbers. Repainting
        // changes neither. Embedded SVG documents have their own cache.
        if updated > Updated::Repainted
            || settled
            || resized
            || !changes.iter().all(|c| matches!(c, Change::Style(_, _)))
        {
            self.index.clear();
        } else {
            self.index.foreign = Default::default();
        }
        self.keep_offsets();
        let at = Point::new(self.scroll.0, self.scroll.1);
        let followed = self.layout.as_mut().is_some_and(|l| l.scroll_page(at));
        if updated > Updated::Repainted || settled || followed {
            self.moved();
        } else if updated == Updated::Repainted {
            self.repainted();
        }
        self.show_near(doc, sheets);
    }

    /// Elements stay scrolled in another layout, as far as they reach. Those
    /// without a box now have their place again when they come back.
    fn keep_offsets(&mut self) {
        let Some(layout) = self.layout.as_mut().filter(|_| !self.scrolls.is_empty()) else { return };
        let mut less = Vec::new();
        let mut index = BoxIndex::default();
        for (node, at) in &mut self.scrolls {
            if layout.node_rect_with(*node, &mut index).is_none() {
                continue;
            }
            let old = std::mem::replace(at, layout.scroll_to(*node, *at));
            if old != *at {
                less.push((*node, old));
            }
        }
        for (node, old) in less {
            if !self.scrolled.contains(&Some(node)) {
                self.scrolled.push(Some(node));
            }
            self.glides.moved(Some(node), old, Instant::now());
        }
    }

    /// The layout looks different now, without being a new one.
    fn moved(&mut self) {
        self.geometry += 1;
        self.repainted();
    }

    /// The same if every box is where it was.
    pub(super) fn repainted(&mut self) {
        self.old = None;
        self.edited = true;
        self.generation += 1;
    }

    fn note_scroll(&mut self, node: Option<NodeId>, from: Point) {
        let known = |j: &Vec<(Option<NodeId>, Point, bool)>| j.iter().any(|e| e.0 == node);
        if self.journal.as_ref().is_some_and(|j| !known(j)) {
            let told = self.scrolled.contains(&node);
            self.journal.get_or_insert_default().push((node, from, told));
        }
    }

    pub(super) fn box_offset(&self, node: NodeId) -> Point {
        self.scrolls
            .get(&node)
            .copied()
            .or_else(|| {
                self.layout
                    .as_ref()?
                    .area_box(node, &mut self.index.borrow_mut())
                    .map(|b| b.offset)
            })
            .unwrap_or_default()
    }

    /// Scrolls the content of an element. Returns the offset it has now.
    pub fn scroll_box(&mut self, node: NodeId, to: Point) -> Point {
        let old = self.box_offset(node);
        let Some(layout) = &mut self.layout else { return Point::new(0.0, 0.0) };
        let now = layout.scroll_to(node, to);
        if now != old {
            self.note_scroll(Some(node), old);
            self.scrolls.insert(node, now);
            self.moved();
        }
        now
    }

    /// The focus has moved. Scripts that hear of it see the new styles already.
    pub fn focus(&mut self, doc: &Document, to: Option<NodeId>) {
        let visible = to.is_some_and(|n| self.shows_focus || takes_text(doc, n));
        let changes = self.states.set_focused(doc, to, visible);
        self.tell_states(changes);
    }

    /// The states of elements have changed while a script runs.
    pub fn tell_states(&mut self, changes: Vec<StyleChange>) {
        if !changes.is_empty() {
            self.states_changed.extend(changes.iter().cloned());
            self.states_told.extend(changes);
            (self.style_version, self.layout_version) = (None, None);
        }
    }

    fn note(&mut self, kind: &str, args: Vec<String>, nodes: Vec<NodeId>) {
        if self.messages.len() < 1000 {
            self.messages.push(Message { kind: kind.to_owned(), args, nodes, state: Vec::new(), clicked: None, made: None });
        }
    }

    /// Whether so many bytes more may wait for clicks to be followed.
    fn has_room_for(&self, more: usize) -> bool {
        let weight = |m: &Message| m.clicked.as_deref().map_or(0, Clicked::weight).saturating_add(m.made.as_ref().map_or(0, |b| b.bytes.len()));
        let waits = self.messages.iter().fold(0, |sum: usize, m| sum.saturating_add(weight(m)));
        waits.saturating_add(more) <= MAX_WAITING
    }

    /// Script leads somewhere, perhaps to what it has made. That is not there if too much
    /// waits already, but for a single one.
    fn note_way(&mut self, kind: &str, args: Vec<String>, blob: Option<&BlobData>) {
        let first = !self.messages.iter().any(|m| m.made.is_some());
        let made = blob.filter(|b| first || self.has_room_for(b.bytes.len())).cloned();
        let before = self.messages.len();
        self.note(kind, args, Vec::new());
        if let Some(new) = self.messages.get_mut(before) {
            new.made = made;
        }
    }

    /// The engine holds the blob that the last click on `node` leads to, if there is room.
    fn hold(&mut self, node: NodeId, key: String, size: usize) -> bool {
        // One alone may have any size. It is there anyway.
        let first = !self.messages.iter().any(|m| m.clicked.as_ref().is_some_and(|c| c.held.is_some()));
        let fits = first || self.has_room_for(size);
        let last = self.messages.iter_mut().rev().find(|m| m.kind == "activate" && m.nodes.first() == Some(&node));
        let Some(clicked) = last.and_then(|m| m.clicked.as_mut()).filter(|c| fits && c.held.is_none()) else { return false };
        clicked.held = Some((key, size));
        true
    }

    /// Script has clicked an element, perhaps one in a link.
    fn note_click(&mut self, node: NodeId, clicked: Option<Clicked>) {
        let more = clicked.as_ref().map_or(0, Clicked::weight);
        let held = self.messages.len();
        if self.has_room_for(more) {
            self.note("activate", Vec::new(), vec![node]);
            if let Some(new) = self.messages.get_mut(held) {
                new.clicked = clicked.map(Box::new);
            }
        }
    }
}

/// The part of the page that is laid out in any case.
fn near(scroll: (f32, f32), size: Size) -> Rect {
    Rect::new(scroll.0, scroll.1 - size.height / 2.0, size.width, size.height * 2.0)
}

/// Apply container queries, then resolve SVG effects at the final size.
/// The return value reports changes from container queries.
fn settle(
    layout: &mut LayoutResult,
    styles: &mut StyleMap,
    fonts: &FontContext,
    (doc, sheets): (&Document, Sheets),
    cx: &StyleContext<'static>,
    states: &ElementStates,
    images: &Images,
) -> bool {
    let changed = styles.has_containers() && lean_layout::settle_containers(
        layout,
        styles,
        fonts,
        |styles, sizes| styles.resize_containers(doc, &sheets.dress(cx, Some(states)), sheets.document, sizes),
        |layout, styles, changes| {
            layout.update(doc, styles, fonts, &Resolver(images, styles, fonts), changes);
        },
    );
    images.drawings.borrow_mut().html_effects(doc, styles, &images.store, fonts, layout);
    changed
}

/// Answers the scripts of a live page.
pub(crate) struct LiveHost {
    pub shell: ShellHost,
    pub services: Rc<RefCell<Services>>,
    pub view: Rc<RefCell<View>>,
}

impl LiveHost {
    /// The URL of the document as script sees it: the session may not have
    /// looked at the last change yet.
    fn current_url(&self) -> String {
        let v = self.view.borrow();
        let page = &self.services.borrow().page.security;
        let told = v.messages.iter().rev().filter(|m| matches!(&*m.kind, "push" | "replace"));
        let own = page.made_url().unwrap_or(page.url());
        let told = told.filter_map(|m| Url::parse(m.args.first()?).ok()).find(|u| super::may_become(own, u));
        told.or_else(|| v.url.clone()).unwrap_or_else(|| own.clone()).into()
    }

    /// The rules for the document with that URL.
    fn page_now(&self) -> Arc<PageSecurity> {
        let page = self.services.borrow().page.security.clone();
        let moved = Url::parse(&self.current_url()).ok().and_then(|url| page.moved(&url));
        moved.map_or(page, Arc::new)
    }

    fn update(&mut self, dom: &DomView, layout: bool) {
        let services = &mut *self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        if v.hides_moves(dom) && !too_deep(dom.document) {
            bring_up(services, v, dom, false);
            let defined = |n: NodeId| dom.is_defined(n);
            v.show_moves(dom.document, services.sheets(&defined));
        }
        bring_up(services, v, dom, layout);
    }

    /// Has the box of a node made, wherever it is.
    fn reveal(&mut self, dom: &DomView, node: NodeId) {
        self.update(dom, true);
        let services = &mut *self.services.borrow_mut();
        let defined = |n: NodeId| dom.is_defined(n);
        self.view.borrow_mut().reveal(dom.document, services.sheets(&defined), node);
    }

    /// A computed value of a pseudo-element.
    fn pseudo_value(&mut self, dom: &DomView, node: NodeId, which: &str, name: &str) -> Option<String> {
        self.update(dom, false);
        let style = {
            let services = &mut *self.services.borrow_mut();
            let v = self.view.borrow();
            // They may have been put away.
            services.refresh_sheets(&v.cx, dom.document);
            let defined = |n: NodeId| dom.is_defined(n);
            let sheets = services.sheets(&defined);
            let cx = sheets.dress(&v.cx, Some(&v.states));
            v.styles.as_ref()?.pseudo_style(dom.document, &cx, &services.sheets, node, which)
        };
        let used = style.as_deref().filter(|s| pseudo_values::wants_box(which, s, name));
        let used = used.and_then(|s| self.ask(dom, |p| Some(p.used_beside(node, which == "after", s))));
        let v = self.view.borrow();
        pseudo_values::value(v.styles.as_ref()?, node, (which, name), style.as_deref(), used.unwrap_or_default(), v.cx.now.is_some())
    }

    /// Asks the layout of the document as it is now.
    fn ask<R>(&mut self, dom: &DomView, f: impl FnOnce(&Places) -> Option<R>) -> Option<R> {
        self.update(dom, true);
        self.view.borrow().look(dom.document, f).flatten()
    }
}

/// Brings styles, and with `layout` that too, up to date with the document as
/// scripts see it.
pub(super) fn bring_up(services: &mut Services, v: &mut View, dom: &DomView, layout: bool) {
    let version = Some(dom.version);
    let styled = v.styles.is_some() && v.style_version == version;
    let laid = v.layout.is_some() && v.layout_version == version;
    if styled && (laid || !layout) {
        return;
    }
    let late = services.layout_time >= LAYOUT_BUDGET && v.styles.is_some() && v.layout.is_some();
    if late || too_deep(dom.document) {
        return;
    }
    let t = Instant::now();
    if !styled {
        services.refresh_sheets(&v.cx, dom.document);
        v.look.gather(dom, &mut services.scoped);
        services.follow_scopes(&v.cx, dom.document, Some(dom), v.look.told());
    }
    let defined = |n: NodeId| dom.is_defined(n);
    let sheets = services.sheets(&defined);
    if !styled {
        v.follow(dom.document, sheets);
        v.style_version = version;
    }
    // `@container` rules are part of the styles.
    if layout || v.styles.as_ref().is_some_and(|s| s.has_containers()) {
        v.catch_up(dom.document, sheets);
        v.layout_version = version;
        services.layouts += 1;
    }
    v.computed = true;
    services.layout_time += t.elapsed();
}

impl View {
    /// See [`stuck`].
    pub fn stuck(&self, node: NodeId) -> (f32, f32) {
        let (Some(layout), Some(fonts)) = (&self.layout, &self.fonts) else { return (0.0, 0.0) };
        stuck(layout, fonts, &mut self.index.borrow_mut(), self.scroll, node)
    }
}

impl Scrolls for View {
    fn look<R>(&self, doc: &Document, f: impl FnOnce(&Places) -> R) -> Option<R> {
        Some(f(&Places {
            doc,
            images: &Resolver(&self.images, self.styles.as_ref()?, self.fonts.as_ref()?),
            styles: self.styles.as_ref()?,
            layout: self.layout.as_ref()?,
            fonts: self.fonts.as_ref()?,
            index: &self.index,
            scroll: self.scroll,
            start: self.start,
            scrolls: &self.scrolls,
        }))
    }

    fn scroll_element(&mut self, node: NodeId, to: Point) {
        let old = self.generation;
        self.scroll_box(node, to);
        if self.generation != old && !self.scrolled.contains(&Some(node)) {
            self.scrolled.push(Some(node));
        }
    }

    fn scroll_page(&mut self, to: (f32, f32)) {
        if self.scroll != to {
            self.note_scroll(None, Point::new(self.scroll.0, self.scroll.1));
            self.scroll = to;
            self.page_moved = true;
            if !self.scrolled.contains(&None) {
                self.scrolled.push(None);
            }
            self.follow_scroll();
        }
    }
}

/// HTML window features use comma or ASCII whitespace between names.
/// Only an equals sign starts a value.
fn window_features(mut rest: &str) -> impl Iterator<Item = (&str, &str)> {
    let space = |c: char| c.is_ascii_whitespace();
    let separator = move |c: char| space(c) || matches!(c, ',' | '=');
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches(separator);
        if rest.is_empty() {
            return None;
        }
        let (name, after) = rest.split_at(rest.find(separator).unwrap_or(rest.len()));
        rest = after.trim_start_matches(space);
        let mut value = "";
        if rest.starts_with('=') {
            rest = rest.trim_start_matches(|c| space(c) || c == '=');
            (value, rest) = rest.split_at(rest.find(separator).unwrap_or(rest.len()));
        }
        Some((name, value))
    })
}

/// Whether the value of a feature turns it on.
fn is_on(value: &str) -> bool {
    // A nonzero integer prefix counts, even if it would overflow.
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    value.is_empty() || value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("true")
        || digits.bytes().take_while(u8::is_ascii_digit).any(|b| b != b'0')
}

/// What window features take away. Returns (detach opener, hide referrer).
/// The last noreferrer wins. Keep explicit noopener restrictions even if
/// another occurrence follows, and treat unknown noopener values as restrictive.
pub fn window_restrictions(features: &str) -> (bool, bool) {
    let mut detach = false;
    let mut hide = false;
    for (name, value) in window_features(features) {
        if name.eq_ignore_ascii_case("noreferrer") {
            hide = is_on(value);
        } else if name.eq_ignore_ascii_case("noopener") {
            detach |= value != "0" && !value.eq_ignore_ascii_case("no") && !value.eq_ignore_ascii_case("false");
        }
    }
    (detach || hide, hide)
}

/// Whether window features ask for a window of its own to look at now: by name, or with a size.
pub fn window_is_popup(features: &str) -> bool {
    let (mut said, mut sized) = (None, false);
    for (name, value) in window_features(features) {
        if name.eq_ignore_ascii_case("popup") {
            said = Some(is_on(value));
        }
        sized |= ["width", "height", "innerwidth", "innerheight"].iter().any(|n| name.eq_ignore_ascii_case(n));
    }
    said.unwrap_or(sized)
}

impl JsHost for LiveHost {
    fn reports_performance(&mut self) -> bool {
        true
    }

    fn styles_shadow_trees(&mut self) -> bool {
        self.shell.styles_shadow_trees()
    }

    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        self.shell.fetch(request)
    }

    // Security decisions of live pages are those of the shell host, so a
    // page that stays open is checked exactly like one rendered once.
    fn fetch_with(&mut self, request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        self.shell.fetch_with(request, options)
    }

    fn fetch_sync(&mut self, request: FetchRequest, options: FetchOptions, timeout: std::time::Duration) -> Result<lean_js::FetchResponse, &'static str> {
        self.shell.fetch_sync(request, options, timeout)
    }

    fn abort_fetch(&mut self, id: u32) {
        self.shell.abort_fetch(id)
    }

    fn knows_worker_origins(&mut self) -> bool {
        self.shell.knows_worker_origins()
    }

    fn open_socket(&mut self, request: SocketRequest) -> Result<(), String> {
        self.shell.open_socket(request)
    }

    fn send_socket(&mut self, id: u32, message: SocketMessage) {
        self.shell.send_socket(id, message)
    }

    fn close_socket(&mut self, id: u32, code: Option<u16>, reason: &str) {
        self.shell.close_socket(id, code, reason)
    }

    fn drop_socket(&mut self, id: u32) {
        self.shell.drop_socket(id)
    }

    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        self.shell.worker_script(request)
    }

    fn waker(&mut self) -> Option<Waker> {
        self.shell.waker()
    }

    fn user_state(&mut self, node: NodeId) -> UserState {
        // While the page is brought up to date, nobody needs to know.
        self.view.try_borrow().map(|v| user_state(v.states.get(node))).unwrap_or_default()
    }

    fn broadcast_group(&mut self) -> Option<BroadcastGroup> {
        self.shell.broadcast_group()
    }

    fn keeps_code_cache(&mut self) -> bool {
        self.shell.keeps_code_cache()
    }

    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        self.shell.code_cache(key)
    }

    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        self.shell.store_code_cache(key, bytes)
    }

    fn response_info(&mut self, id: u32) -> Option<ResponseInfo> {
        self.shell.response_info(id)
    }

    fn has_content_policy(&mut self) -> bool {
        self.shell.has_content_policy()
    }

    fn meta_changed(&mut self, document: &Document) {
        self.shell.meta_changed(document)
    }

    fn allows(&mut self, check: &ContentCheck) -> bool {
        self.shell.allows(check)
    }

    fn trusted_types(&mut self) -> TrustedTypes {
        self.shell.trusted_types()
    }

    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool {
        self.shell.allows_trusted_policy(name, again)
    }

    fn trusted_types_violated(&mut self, sink: &str, text: &str) {
        self.shell.trusted_types_violated(sink, text)
    }

    fn worker_trusted_types(&mut self, worker: u32, url: &str) -> Option<TrustedTypes> {
        self.shell.worker_trusted_types(worker, url)
    }

    fn worker_types_violated(&mut self, worker: u32, sink: &str, text: &str) {
        self.shell.worker_types_violated(worker, sink, text)
    }

    fn worker_allows_policy(&mut self, worker: u32, name: &str, again: bool) -> bool {
        self.shell.worker_allows_policy(worker, name, again)
    }

    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        self.shell.element_nonce(node, nonce)
    }

    fn document_cookie(&mut self, url: &str) -> Option<String> {
        self.shell.document_cookie(url)
    }

    fn set_document_cookie(&mut self, url: &str, cookie: &str) {
        self.shell.set_document_cookie(url, cookie)
    }

    fn mutes_errors(&mut self, url: &str) -> bool {
        self.shell.mutes_errors(url)
    }

    fn module_integrity(&mut self, url: &str, integrity: &str) {
        self.shell.module_integrity(url, integrity)
    }

    fn document_write(&mut self, document: &mut Document, markup: &str) -> WriteOutcome {
        self.shell.document_write(document, markup)
    }

    fn document_opened(&mut self) {
        self.view.borrow_mut().opened = true;
        self.shell.document_opened();
    }

    /// What `bridge.js` and the scripts of all pages have to say.
    fn chosen_files(&mut self, view: &DomView, input: NodeId) -> Option<Vec<ChosenFile>> {
        self.shell.chosen_files(view, input)
    }

    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        self.shell.read_file(id, start, into)
    }

    fn files_set(&mut self, view: &DomView, input: NodeId, files: Vec<InputFile>) {
        self.shell.files_set(view, input, files)
    }

    fn post_files(&mut self, files: Vec<InputFile>) -> bool {
        let mut view = self.view.borrow_mut();
        let Some(slot) = view.post_files.last_mut() else { return false };
        if slot.is_some() {
            return false;
        }
        let services = self.services.borrow();
        let mut desk = services.frames.desk.borrow_mut();
        let origin = services.page.security.origin();
        *slot = files.into_iter().map(|file| desk.lent.upload(origin, file)).collect();
        slot.is_some()
    }

    fn told(&mut self, dom: &DomView, name: &str, values: &[HostArg]) -> JsValue {
        if name.starts_with("storage ") {
            return self.shell.told(dom, name, values);
        }
        // With what `pushState` has just said.
        let page = (name == "activate").then(|| self.page_now());
        let v = &mut *self.view.borrow_mut();
        let (mut args, mut nodes) = (Vec::new(), Vec::new());
        for value in values {
            match value {
                HostArg::Node(n) => nodes.push(*n),
                HostArg::Value(JsValue::String(s)) => args.push(s.clone()),
                HostArg::Value(JsValue::Number(n)) => args.push(n.to_string()),
                HostArg::Value(_) => {}
            }
        }
        if name == "held" {
            // `bridge.js` has been given a `blob:` URL below.
            let size = args.get(1).and_then(|n| n.parse::<f64>().ok()).unwrap_or(f64::MAX) as usize;
            let held = nodes.first().copied().is_some_and(|node| !args.is_empty() && v.hold(node, args.swap_remove(0), size));
            return JsValue::Bool(held);
        }
        let Some(page) = page else {
            v.note(name, args, nodes);
            return JsValue::Undefined;
        };
        if let Some(node) = nodes.first().copied().filter(|n| dom.document.is_element(*n)) {
            let clicked = link_of(dom.document, node).map(|link| {
                let encoding = self.services.borrow().encoding;
                Clicked::read(dom.document, link, page.url(), &page.base(dom.document), encoding)
            });
            let blob = clicked.as_ref().and_then(|c| c.blob()).map(|u| u.to_string());
            v.note_click(node, clicked);
            return blob.map_or(JsValue::Undefined, JsValue::String);
        }
        JsValue::Undefined
    }

    fn log(&mut self, level: LogLevel, message: &str) {
        {
            let mut v = self.view.borrow_mut();
            if v.console.len() < MAX_CONSOLE {
                let text = message.chars().take(2000).collect();
                v.console.push((level, text));
            }
        }
        self.shell.log(level, message);
    }

    fn uncaught(&mut self, error: &JsError) {
        {
            let mut v = self.view.borrow_mut();
            if v.console.len() < MAX_CONSOLE {
                v.console.push((LogLevel::Error, error.to_string().chars().take(2000).collect()));
            }
        }
        self.shell.uncaught(error);
    }

    fn css_value(&mut self, property: &str, value: &str) -> CssValue {
        css_value(property, value)
    }

    fn view_transition(&mut self, dom: &DomView, phase: &str, elapsed: f64) -> Option<bool> {
        if matches!(phase, "old" | "new" | "frame") {
            self.update(dom, true);
        }
        self.view
            .borrow_mut()
            .transition_step(&mut self.services.borrow_mut(), dom, phase, elapsed)
    }

    fn animates(&mut self) -> bool {
        self.view.borrow_mut().moves.is_asked()
    }

    fn scroll_timeline(
        &mut self,
        dom: &DomView,
        node: NodeId,
        text: &str,
        id: AnimationNumber,
        start: f64,
    ) -> Option<f64> {
        let line = lean_style::Line::anonymous(text)?;
        if id != 0 {
            self.view
                .borrow_mut()
                .with_web(Some(dom), |web, styles, _| {
                    web.follow(styles, id, node, line, start)
                });
            return None;
        }
        self.ask(dom, |p| {
            p.along(node, &line, &mut crate::timelines::Scopes::default())
        })
    }

    fn view_source(&mut self, dom: &DomView, node: NodeId) -> Option<NodeId> {
        self.ask(dom, |p| {
            p.nearest(node).or_else(|| dom.document.document_element())
        })
    }

    fn animate(&mut self, dom: &DomView, request: AnimationRequest) -> Option<AnimationNumber> {
        // Nothing has to move for it, which would take long for many. No
        // transition may begin either, so a new style is only made if there is
        // none of this element, but maybe of who had its id before.
        {
            let (services, v) = (&mut *self.services.borrow_mut(), &mut *self.view.borrow_mut());
            v.go_to(dom);
            v.look.gather(dom, &mut services.scoped);
            if !(v.look.knows(request.node) && v.styles.as_ref().is_some_and(|s| s.get(request.node).is_some())) {
                bring_up(services, v, dom, false);
            }
        }
        self.view.borrow_mut().with_web(Some(dom), |web, styles, cx| web.animate(styles, cx, request)).flatten()
    }

    fn set_animation_clock(&mut self, dom: &DomView, id: AnimationNumber, clock: AnimationClock) {
        self.view.borrow_mut().with_web(Some(dom), |web, styles, cx| web.set_clock(styles, cx, id, clock));
    }

    fn set_animation_timing(&mut self, dom: &DomView, id: AnimationNumber, timing: AnimationTiming) {
        self.view.borrow_mut().with_web(Some(dom), |web, styles, cx| web.set_timing(styles, cx, id, &timing));
    }

    fn set_animation_keyframes(&mut self, dom: &DomView, id: AnimationNumber, keyframes: Vec<AnimationKeyframe>, composite: AnimationComposite) {
        self.view.borrow_mut().with_web(Some(dom), |web, styles, cx| web.set_keyframes(styles, cx, id, keyframes, composite));
    }

    fn animation_keyframes(&mut self, dom: &DomView, id: AnimationNumber) -> Vec<AnimationKeyframe> {
        self.update(dom, false);
        self.view.borrow_mut().ask_web(dom, |web, styles, _| web.keyframes(styles, id)).unwrap_or_default()
    }

    fn animation(&mut self, dom: &DomView, id: AnimationNumber) -> Option<AnimationInfo> {
        self.view.borrow_mut().ask_web(dom, |web, styles, cx| web.info(styles, cx, id)).flatten()
    }

    fn animations(&mut self, dom: &DomView, node: Option<NodeId>, below: bool) -> Vec<AnimationNumber> {
        self.update(dom, false);
        let list = self.view.borrow_mut().ask_web(dom, |web, styles, cx| web.list(styles, dom.document, cx, node, below));
        list.unwrap_or_default()
    }

    fn animation_styles(&mut self, dom: &DomView, id: AnimationNumber) -> Option<Vec<(String, String)>> {
        self.update(dom, false);
        self.view.borrow_mut().ask_web(dom, |web, styles, _| web.commit(styles, id)).flatten()
    }

    fn persist_animation(&mut self, dom: &DomView, id: AnimationNumber) {
        self.view.borrow_mut().with_web(Some(dom), |web, styles, cx| web.persist(styles, cx, id));
    }

    fn drop_animation(&mut self, id: AnimationNumber) {
        self.view.borrow_mut().with_web(None, |web, styles, cx| web.drop(styles, cx, id));
    }

    fn is_skipped(&mut self, dom: &DomView, node: NodeId) -> bool {
        self.update(dom, true);
        let v = self.view.borrow();
        let (Some(styles), Some(layout)) = (&v.styles, &v.layout) else { return false };
        layout.skipped_by(dom.document, styles, node).is_some_and(|(_, how)| how == ContentVisibility::Auto)
    }

    fn layout_rect(&mut self, dom: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.reveal(dom, node);
        self.ask(dom, |p| p.bounds(node))
    }

    fn flat_rect(&mut self, dom: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.reveal(dom, node);
        self.ask(dom, |p| p.flat(node))
    }

    fn focus_changed(&mut self, dom: &DomView, element: Option<NodeId>) {
        let v = &mut *self.view.borrow_mut();
        v.focus(dom.document, element);
        v.messages.push(Message {
            kind: "focus".into(),
            args: Vec::new(),
            nodes: element.into_iter().collect(),
            state: Vec::new(),
            clicked: None,
            made: None,
        });
    }

    fn top_layer_changed(&mut self, dom: &DomView, top: &[(NodeId, TopLayerKind)]) {
        self.view.borrow_mut().set_raised(dom.document, top);
    }

    fn allows_fullscreen(&mut self) -> bool {
        self.shell.allows_fullscreen()
    }

    // Without these a page in a window could play nothing.
    fn can_play_type(&mut self, mime: &str) -> MediaSupport {
        self.shell.can_play_type(mime)
    }

    fn media_may_play(&mut self, view: &DomView, element: NodeId, silent: bool, gesture: bool) -> bool {
        self.shell.media_may_play(view, element, silent, gesture)
    }

    fn media_open(&mut self, view: &DomView, request: MediaRequest) -> bool {
        self.shell.media_open(view, request)
    }

    fn media_source_supports(&mut self, mime: &str) -> bool {
        self.shell.media_source_supports(mime)
    }

    fn media_source(&mut self, id: MediaId, order: SourceOrder) -> SourceAnswer {
        self.shell.media_source(id, order)
    }

    fn media_play(&mut self, id: MediaId) {
        self.shell.media_play(id)
    }

    fn media_pause(&mut self, id: MediaId) {
        self.shell.media_pause(id)
    }

    fn media_seek(&mut self, id: MediaId, seconds: f64) {
        self.shell.media_seek(id, seconds)
    }

    fn media_rate(&mut self, id: MediaId, rate: f64, keeps_pitch: bool) {
        self.shell.media_rate(id, rate, keeps_pitch)
    }

    fn media_volume(&mut self, id: MediaId, volume: f64) {
        self.shell.media_volume(id, volume)
    }

    fn media_close(&mut self, id: MediaId) {
        self.shell.media_close(id)
    }

    fn media_session(&mut self, info: &lean_js::MediaSessionInfo) {
        self.services.borrow_mut().session = Some(Box::new(info.clone()));
    }

    fn audio_host(&mut self) -> Option<std::sync::Arc<dyn lean_js::AudioHost>> {
        self.shell.audio_host()
    }

    fn track_host(&mut self) -> Option<std::sync::Arc<dyn lean_js::TrackHost>> {
        self.shell.track_host()
    }

    fn call_host(&mut self) -> Option<std::sync::Arc<dyn lean_js::CallHost>> {
        self.shell.call_host()
    }

    fn media_tap(&mut self, id: MediaId) -> Option<std::sync::Arc<dyn lean_js::AudioTap>> {
        self.shell.media_tap(id)
    }

    fn request_fullscreen(&mut self, _: &DomView, element: Option<NodeId>) -> bool {
        if element.is_some() {
            // One thing for each click or key.
            let services = &mut *self.services.borrow_mut();
            let touched = services.just_touched().is_some();
            services.touched = None;
            if !touched || !services.page.security.allows_fullscreen() {
                return false;
            }
        }
        self.view.borrow_mut().wish(element)
    }

    fn observes_layout(&mut self) -> bool {
        true
    }

    fn highlights(&mut self, any: bool) {
        let v = &mut *self.view.borrow_mut();
        (v.has_highlights, v.new_highlights) = (any, true);
    }

    fn zoom(&mut self, dom: &DomView, node: NodeId) -> f64 {
        self.ask(dom, |p| Some(p.zoom(node))).unwrap_or(1.0)
    }

    fn element_layout(&mut self, dom: &DomView, node: NodeId) -> Option<ElementLayout> {
        if dom.measuring_observers && self.view.borrow().observer_current(dom, node) {
            return self
                .view
                .borrow()
                .look(dom.document, |p| p.layout_of(node))
                .flatten();
        }
        self.reveal(dom, node);
        self.ask(dom, |p| p.layout_of(node))
    }

    fn range_rects(&mut self, dom: &DomView, range: &lean_dom::StaticRange) -> Option<Vec<[f64; 4]>> {
        self.reveal(dom, range.start.node);
        self.ask(dom, |p| Some(p.range_rects(range)))
    }

    fn clipping_ancestor(&mut self, dom: &DomView, node: NodeId) -> Option<NodeId> {
        if dom.measuring_observers && self.view.borrow().observer_current(dom, node) {
            return self
                .view
                .borrow()
                .look(dom.document, |p| p.clipping_ancestor(node))
                .flatten();
        }
        self.ask(dom, |p| p.clipping_ancestor(node))
    }

    fn elements_at(&mut self, dom: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        self.ask(dom, |p| Some(p.elements_at(x, y)))
    }

    fn element_at(&mut self, dom: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        self.ask(dom, |p| Some(p.element_at(x, y).into_iter().collect()))
    }

    fn scroll_frame(&mut self, dom: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.ask(dom, |p| p.scroll_frame(node))
    }

    fn clip_area(&mut self, dom: &DomView, node: NodeId) -> Option<ClipArea> {
        if dom.measuring_observers && self.view.borrow().observer_current(dom, node) {
            return self
                .view
                .borrow()
                .look(dom.document, |p| p.clip_area(node))
                .flatten();
        }
        self.ask(dom, |p| p.clip_area(node))
    }

    fn scroll_box(&mut self, dom: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.ask(dom, |p| p.scroll_box(node))
    }

    fn scroll_to(&mut self, dom: &DomView, node: Option<NodeId>, to: [f64; 2], how: ScrollBehavior) {
        self.update(dom, true);
        self.view.borrow_mut().scroll_how(dom.document, how, |v| v.scroll(dom.document, node, to));
    }

    fn scroll_into_view(&mut self, dom: &DomView, node: NodeId, how: ScrollIntoView) {
        self.update(dom, true);
        self.reveal(dom, node);
        self.view.borrow_mut().scroll_how(dom.document, how.behavior, |v| v.show(dom.document, node, how));
    }

    fn idle_time(&mut self) -> f64 {
        // Without a frame in sight there is time, and one that is long overdue
        // will not come, as in a window that is hidden.
        let since = self.view.borrow().framed_at.map(|at| at.elapsed().as_secs_f64() * 1000.0);
        since.filter(|ms| *ms < 100.0).map_or(50.0, |ms| (FRAME_MS - ms).max(0.0))
    }

    fn link_sheet(&mut self, dom: &DomView, link: NodeId, known: u32) -> LinkSheet {
        self.shell.link_sheet(dom, link, known)
    }

    fn set_link_sheet(&mut self, dom: &DomView, link: NodeId, text: String) -> u32 {
        let stamp = self.shell.set_link_sheet(dom, link, text);
        // The session hears of it as of a sheet that has arrived.
        let mut v = self.view.borrow_mut();
        (v.style_version, v.layout_version) = (None, None);
        stamp
    }

    fn script_font(&mut self, dom: &DomView, number: u32, order: FontOrder) -> Option<bool> {
        let services = &mut *self.services.borrow_mut();
        if let FontOrder::Load { text, data } = order {
            return services.load_script_font(dom.document, number, &text, data, false);
        }
        let v = &mut *self.view.borrow_mut();
        // Script may measure with it or draw on a canvas right away.
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let done = match order {
            FontOrder::Show => services.show_script_font(number, fonts),
            _ => services.hide_script_font(number, fonts),
        };
        // The session hears of it as of a sheet that has arrived.
        (v.style_version, v.layout_version) = (None, None);
        v.look.relayout();
        Some(done)
    }

    fn sheet_fonts(&mut self, dom: &DomView, load: Option<usize>) -> Vec<lean_js::SheetFont> {
        self.update(dom, false);
        let services = &mut *self.services.borrow_mut();
        let v = self.view.borrow();
        let rules = v.styles.as_ref().map_or(&[][..], |s| s.font_faces());
        services.script_fonts.observed = true;
        if let Some(face) = load.and_then(|i| rules.get(i)).filter(|_| services.loads_fonts()) {
            services.canvas_fonts.is_new |= services.script_fonts.request(face, rules);
        }
        services.sheet_list(rules, v.fonts.as_ref())
    }

    fn fonts_for(&mut self, dom: &DomView, font: &CanvasFont, text: &str, load: Option<u32>) -> Option<Vec<FoundFont>> {
        if !self.services.borrow().loads_fonts() {
            return Some(Vec::new());
        }
        self.update(dom, false);
        let services = &mut *self.services.borrow_mut();
        let v = self.view.borrow();
        let rules = v.styles.as_ref().map_or(&[][..], |s| s.font_faces());
        let found = services.found_fonts(rules, v.fonts.as_ref(), font, text);
        if let Some(number) = load.filter(|_| found.iter().any(|f| !f.here)) {
            // The session sends for what is missing.
            let own = &mut services.script_fonts;
            for face in found.iter().filter(|f| !f.here).filter_map(|f| rules.get(f.rule)) {
                own.request(face, rules);
            }
            services.canvas_fonts.is_new = true;
            services.script_fonts.waits.push(number);
            return None;
        }
        Some(found)
    }

    fn computed_style(&mut self, dom: &DomView, node: NodeId, property: &str) -> Option<String> {
        if property.starts_with("-lean-svg ") || property == "-lean-bbox" {
            // Many are only made to be measured, and need no layout.
            return match dom.document.is_connected(node) {
                true => self.ask(dom, |p| p.svg_query(node, property)),
                false => crate::svg_parts::query_loose(dom.document, node, property),
            };
        }
        if let Some((which, name)) = pseudo_values::split(property) {
            if which.starts_with("view-transition") {
                if dom.document.document_element() != Some(node) {
                    return None;
                }
                return self
                    .view
                    .borrow()
                    .transition
                    .as_ref()?
                    .computed(which, name);
            }
            return self.pseudo_value(dom, node, which, name);
        }
        let tracks = tracks(property);
        self.update(dom, tracks.is_some());
        if let Some(rows) = tracks {
            let view = self.view.borrow();
            let value = view.layout.as_ref().and_then(|l| l.grid_template(node, rows, &mut view.index.borrow_mut()));
            if value.is_some() {
                return value;
            }
        }
        {
            let v = self.view.borrow();
            if let Some(value) = other_value(dom.document, v.styles.as_ref()?, node, property) {
                return value;
            }
        }
        let style = self.view.borrow().styles.as_ref()?.get(node)?.clone();
        let used = is_sized(&style, property).then(|| self.ask(dom, |p| Some(p.used(node)))).flatten().unwrap_or_default();
        let v = self.view.borrow();
        // Sizes of containers may have changed it.
        let style = v.styles.as_ref()?.get(node)?;
        computed_value(style, property, used, v.cx.now.is_some())
    }

    fn databases(&mut self) -> Option<std::sync::Arc<Databases>> {
        self.shell.databases()
    }

    fn offers_services(&mut self) -> bool {
        self.shell.offers_services()
    }

    fn service(&mut self, note: ServiceNote) -> Result<String, String> {
        self.shell.service(note)
    }

    fn service_transfer(
        &mut self,
        note: ServiceNote,
        transfer: lean_js::ServiceTransfer<'_>,
    ) -> Result<String, String> {
        self.shell.service_transfer(note, transfer)
    }

    fn empty_frame_inserted(&mut self, view: &DomView, element: NodeId) -> bool {
        self.shell.empty_frame_inserted(view, element)
    }

    fn open_frame(&mut self, view: &DomView, element: NodeId) -> Option<FrameInit> {
        self.shell.open_frame(view, element)
    }

    fn navigate(&mut self, request: &NavigationRequest) -> bool {
        let (kind, replace) = match request.kind {
            NavigationKind::Push => ("go", "0"),
            NavigationKind::Replace => ("go", "1"),
            NavigationKind::Reload => ("reload", ""),
        };
        let (me, desk) = {
            let frames = &self.services.borrow().frames;
            (frames.seat.me, frames.desk.clone())
        };
        let desk = &mut *desk.borrow_mut();
        let is_own = desk.is_own(request, &self.services);
        if !is_own || me != TOP {
            // The document around a frame has the last word about where that is
            // led.
            let Some(lead) = desk.judge(Whom::Window(me), request) else { return true };
            let bare = |url: &str| url.split('#').next().unwrap_or("").to_owned();
            let own = self.current_url();
            // Script of the document itself never says so.
            let here = !is_own && request.url.contains('#') && bare(request.url) == bare(&own);
            if request.kind != NavigationKind::Reload && !here {
                desk.post(lead);
                return true;
            }
        }
        self.view.borrow_mut().note_way(kind, vec![request.url.to_owned(), replace.to_owned()], request.blob);
        true
    }

    fn history_go(&mut self, delta: i32) -> bool {
        self.view.borrow_mut().note("travel", vec![delta.to_string()], Vec::new());
        true
    }

    fn push_fragment(&mut self, url: &str, replace: bool, state: &[u8]) {
        self.push_history(url, replace, state);
        self.view.borrow_mut().note("fragment", Vec::new(), Vec::new());
    }

    fn push_history(&mut self, url: &str, replace: bool, state: &[u8]) {
        let v = &mut *self.view.borrow_mut();
        // Some pages write down where the user is many times a second.
        if let Some(last) = v.messages.last_mut().filter(|m| replace && matches!(&*m.kind, "push" | "replace")) {
            last.args[0] = url.to_owned();
            last.state = state.to_owned();
            return;
        }
        let held = v.messages.len();
        v.note(if replace { "replace" } else { "push" }, vec![url.to_owned()], Vec::new());
        if let Some(new) = v.messages.get_mut(held) {
            new.state = state.to_owned();
        }
    }

    fn notifications(&mut self) -> Permission {
        let services = self.services.borrow();
        let may = services.frames.seat.me == TOP && services.page.security.asks_as(&PermissionAsk::Notifications).is_some();
        if may { services.notifications } else { Permission::Denied }
    }

    fn ask_permission(&mut self, number: u32, mut ask: PermissionAsk) -> bool {
        let origin = {
            let services = &mut *self.services.borrow_mut();
            // One thing for each click or key.
            if let PermissionAsk::SecurityKey { by, cross, .. } = &mut ask {
                let page = &services.page.security;
                *by = page.document_number().unwrap_or(if services.frames.seat.me == TOP { lean_ipc::frame_want::FIRST } else { lean_ipc::frame_want::UNKNOWN });
                *cross = page.cross_origin_frame();
            }
            let is_free = ask.is_free() && !matches!(ask, PermissionAsk::SecurityKey { create: true, cross: true, .. });
            let framed = matches!(ask, PermissionAsk::StayAwake(_) | PermissionAsk::Place | PermissionAsk::SecurityKey { .. });
            if services.frames.seat.me != TOP && !framed || !is_free && services.just_touched().is_none() {
                return false;
            }
            // Text can be copied for as long as the click lasts. What is longer than what a page
            // process may send is refused here too.
            let (spares, fits) = match &ask {
                PermissionAsk::WriteRich(item) => (ask.spares_click(), item.len() <= lean_ipc::act::MAX_RICH),
                PermissionAsk::WriteClipboard(text) => (ask.spares_click(), text.len() <= lean_ipc::act::MAX_PASTE),
                PermissionAsk::Files(text) | PermissionAsk::Share(text) => (false, text.len() <= lean_ipc::act::MAX_PASTE),
                _ => (ask.spares_click(), true),
            };
            if !fits {
                return false;
            }
            if !is_free && !spares {
                services.touched = None;
            }
            services.page.security.asks_as(&ask)
        };
        let Some(origin) = origin else { return false };
        let mut v = self.view.borrow_mut();
        // A notification closed in the same task need never reach the system.
        // Leave room to withdraw older notifications even during a burst of requests.
        let closing = ask == PermissionAsk::CloseNotice;
        if closing {
            if let Some(i) = v
                .wants
                .iter()
                .position(|w| w.number == number && matches!(w.ask, PermissionAsk::Notify { .. }))
            {
                v.wants.remove(i);
                return true;
            }
        }
        let has_room = v.wants.len() < if closing { 2 * MAX_WANTS } else { MAX_WANTS };
        if has_room {
            v.wants.push(WantsPermission { number, origin, ask });
        }
        has_room
    }

    fn desktop_visible(&mut self) -> bool {
        self.services.borrow().desktop_visible
    }

    fn protocol_handler(&mut self, scheme: &str, template: &str, remove: bool) {
        let Ok(url) = lean_style::Url::parse(template) else { return };
        if !self.services.borrow().page.security.origin().is_origin_of(&url) { return; }
        let question = format!("Allow {} to open {scheme}: links in this tab?", url.origin().ascii_serialization());
        if remove || matches!(self.shell.dialog(lean_js::DialogKind::Confirm, &question, ""), Some(Some(_))) {
            self.services.borrow().web.handler(scheme, template, remove);
        }
    }

    fn dialog(&mut self, kind: lean_js::DialogKind, message: &str, default: &str) -> Option<Option<String>> {
        self.shell.dialog(kind, message, default)
    }

    /// `requestSubmit()` when no listener has refused; the session does it.
    /// (`submit()` is that of `bridge.js`, which a control of the form with
    /// that name hides.)
    fn submit_form(&mut self, _: &DomView, form: NodeId, submitter: Option<NodeId>) -> bool {
        let nodes = [form].into_iter().chain(submitter).collect();
        self.view.borrow_mut().note("submit", Vec::new(), nodes);
        true
    }

    fn field_edited(&mut self, field: NodeId, edit: FieldEdit) -> bool {
        let args = match edit {
            FieldEdit::Changed { kind, at, old, new } => vec![kind, at.to_string(), old, new],
            FieldEdit::Undo => vec!["undo".to_owned()],
            FieldEdit::Redo => vec!["redo".to_owned()],
        };
        self.view.borrow_mut().note("field", args, vec![field]);
        true
    }

    fn window_contact(&mut self, action: &str, key: &str, target: &str, data: &str) -> Option<String> {
        let route = self.services.borrow().windows.0.clone()?;
        // Parse the full feature list before applying the message limit.
        // Only opener and referrer restrictions and the kind of window cross the process boundary.
        let data = if action == "open" {
            match (window_restrictions(data), window_is_popup(data)) {
                ((_, true), false) => "noreferrer",
                ((_, true), true) => "noreferrer popup",
                ((true, false), false) => "noopener",
                ((true, false), true) => "noopener popup",
                ((false, false), false) => "",
                ((false, false), true) => "popup",
            }
        } else {
            data
        };
        if data.len() > 16384 || target.len() > lean_ipc::act::MAX_URL {
            return Some(String::new());
        }
        let mut to = None;
        if action == "open" {
            let security = self.page_now();
            let touched = self.services.borrow_mut().touched.take();
            if !touched.is_some_and(|at| at.elapsed() < crate::frames::ACTIVATION) || security.is_sandboxed("allow-popups") {
                return Some(String::new());
            }
            let mut by = security.as_initiator();
            by.sandbox = security.sandbox_of_popups();
            to = Some(super::Navigation { url: target.into(), initiator: Some(by), touched, ..Default::default() });
        } else if matches!(action, "go" | "reload") {
            let security = self.page_now();
            let mut by = security.as_initiator();
            by.sandbox = security.sandbox_of_popups();
            to = Some(super::Navigation { url: target.into(), initiator: Some(by), ..Default::default() });
        }
        let request = lean_ipc::favor::Contact {
            command: self.services.borrow().window_command,
            action: action.into(), key: if action == "open" { String::new() } else { key.into() },
            target: target.into(), data: data.into(),
        };
        Some(route(request, to))
    }

    fn open_window(&mut self, url: &str, _: &str, features: &str) -> bool {
        if !url.is_empty() {
            let mut args = vec![url.to_owned()];
            let (_, hide) = window_restrictions(features);
            if hide {
                args.push("noreferrer".into());
            }
            self.view.borrow_mut().note("open", args, Vec::new());
        }
        true
    }

    fn open_made(&mut self, url: &str, _: &str, _: &str, blob: &BlobData) -> bool {
        self.view.borrow_mut().note_way("open", vec![url.to_owned()], Some(blob));
        true
    }

    fn match_media(&mut self, query: &str) -> bool {
        MediaQueryList::parse(query).matches(&self.view.borrow().cx)
    }

    fn image_size(&mut self, node: NodeId) -> Option<(u32, u32)> {
        if let Some(size) = self.shell.image_size(node) {
            return Some(size);
        }
        {
            let v = self.view.borrow();
            let shown = v.images.by_node.get(&node);
            if let Some((image, density)) = shown.and_then(|(url, density)| Some((v.images.at(url)?, density))) {
                let size = resolved(image, *density).size;
                return Some((size.width.round() as u32, size.height.round() as u32));
            }
        }
        None
    }

    fn nodes_freed(&mut self, nodes: &[NodeId]) {
        self.shell.nodes_freed(nodes);
    }

    fn load_image(&mut self, dom: &DomView, request: ImageRequest) -> bool {
        // What it shows until the page has looked at it again is old.
        self.view.borrow_mut().images.by_node.remove(&request.element);
        let page = self.page_now();
        self.shell.load_picture(dom, request, &page)
    }

    fn image_state(&mut self, dom: &DomView, node: NodeId) -> Option<ImageState> {
        let page = self.page_now();
        self.shell.picture_state(dom, node, &page)
    }

    fn image_source(&mut self, node: NodeId) -> Option<String> {
        self.shell.image_source(node)
    }

    fn frame_source_set(&mut self, dom: &DomView, element: NodeId) {
        self.shell.frame_source_set(dom, element);
    }

    fn referrer(&mut self) -> Option<String> {
        self.shell.referrer()
    }

    fn image_is_readable(&mut self, node: NodeId) -> bool {
        let film = self.view.borrow().images.canvases.borrow().film_readable(node);
        if let Some(readable) = film {
            return readable;
        }
        let here = self.services.borrow().pictures.here(node);
        here.or_else(|| self.view.borrow().images.shown(node).copied()).is_some_and(|i| i.readable)
    }

    fn draws_canvas(&mut self) -> bool {
        true
    }

    fn canvas_open(&mut self, id: CanvasId, node: Option<NodeId>, width: u32, height: u32) -> bool {
        self.shell.canvas_open(id, node, width, height)
    }

    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        let services = &mut *self.services.borrow_mut();
        for (font, text) in services.canvas_fonts.texts(id, &commands) {
            services.canvas_fonts.ask(&font, &text);
        }
        let v = &mut *self.view.borrow_mut();
        let (fonts, images) = (v.fonts.get_or_insert_with(FontContext::new), &v.images);
        let picture = |n| services.pictures.here(n).or_else(|| images.shown(n).copied()).map(|i| i.id);
        images.canvases.borrow_mut().draw(id, commands, fonts, &picture);
    }

    fn canvas_close(&mut self, id: CanvasId) {
        self.shell.canvas_close(id)
    }

    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        self.shell.canvas_read(id, area)
    }

    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]) {
        self.shell.canvas_write(id, area, pixels)
    }

    fn canvas_encode(&mut self, id: CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)> {
        self.shell.canvas_encode(id, kind, quality)
    }

    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        self.shell.canvas_decode(id, file, max_pixels)
    }

    fn worker_canvases(&mut self) -> Option<lean_js::WorkerCanvases> {
        self.shell.worker_canvases()
    }

    fn draws_webgl(&mut self) -> bool {
        self.shell.draws_webgl()
    }

    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]> {
        self.shell.webgl_open(id, width, height, attributes)
    }

    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        self.shell.webgl(id, call, numbers, data)
    }

    fn webgl_show(&mut self, id: CanvasId) -> bool {
        self.shell.webgl_show(id)
    }

    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        self.services.borrow_mut().canvas_fonts.ask(font, text);
        let v = &mut *self.view.borrow_mut();
        Some(canvas::measure(v.fonts.get_or_insert_with(FontContext::new), text, font))
    }

    fn now(&mut self) -> f64 {
        self.shell.now()
    }

    fn unix_time_origin(&mut self) -> Option<f64> {
        self.shell.unix_time_origin()
    }
}

#[cfg(test)]
mod tests {
    /// What the shell answers for a page rendered once and nobody for one that
    /// stays open would work in no window.
    #[test]
    fn answers_all_that_the_shell_does() {
        let answered = |text: &str, from: &str| -> Vec<String> {
            let text = &text[text.find(from).unwrap()..];
            let text = &text[..text.find("\n}\n").unwrap()];
            let name = |l: &str| l.strip_prefix("    fn ").map(|l| l.split(['(', '<']).next().unwrap().to_owned());
            text.lines().filter_map(name).collect()
        };
        let shell = answered(include_str!("../script_host.rs"), "impl JsHost for ShellHost");
        let live = answered(include_str!("view.rs"), "impl JsHost for LiveHost");
        assert!(shell.len() > 60);
        let missing: Vec<_> = shell.iter().filter(|n| !live.contains(n)).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
