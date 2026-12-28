//! Styling again after changes, limited to the elements they can affect.

use std::collections::{HashMap, HashSet};
use std::mem::take;
use std::rc::Rc;
use std::sync::Arc;

use lean_dom::{Document, NodeId, NodeKind};

use crate::animate::Was;
use crate::collect::SheetSet;
use crate::containers::{ContainerSize, Questions};
use crate::engine::{
    compute_in, counter_styles, depth_below, find_undefined, matched_by, room, Basis, Engine,
    Styled, Styler, IDLE_BUDGET,
};
use crate::hints::HintContext;
use crate::invalidate::{Invalidator, Marks, OtherTrees};
use crate::map::{Bits, PseudoStyles, StyleMap, NONE, PSEUDOS};
use crate::matching::{Lists, Matcher, MIN_NODES, SAFE_HAS_DEPTH};
use crate::properties::{ComputedStyle, PropertyId as P};
use crate::rules::FastMap;
use crate::scope::{Loose, Roots, Shadows, MAX_CONTEXTS, NO_SCOPE};
use crate::selector::{for_each_below, parent_element, Kids, Tree};
use crate::state::{moved, ElementState};
use crate::values::*;
use crate::vars::Differences;
use crate::StyleContext;

/// Bytes of match lists kept between restyles.
const LISTS_BUDGET: usize = 1 << 20;
/// Changes to one element's children after which all of them are looked at
/// once instead of once per change.
const MANY: u32 = 8;

/// Something that happened to the document since it was last styled.
///
/// Report every change; the order does not matter. Styles of elements that
/// are not reported stay as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StyleChange {
    /// An attribute was set, changed or removed.
    Attribute {
        /// The element.
        node: NodeId,
        /// The attribute's name.
        name: Box<str>,
        /// The value before, `None` if there was none.
        old: Option<Box<str>>,
    },
    /// A node of any kind was inserted, with everything below it.
    Inserted {
        /// The node.
        node: NodeId,
    },
    /// A node of any kind was removed. A move is a removal and an insertion.
    Removed {
        /// The parent it had.
        parent: NodeId,
        /// The sibling after it, of any kind.
        next: Option<NodeId>,
        /// The node and everything below it.
        nodes: Box<[NodeId]>,
    },
    /// The content of a text node changed.
    Text {
        /// The text node.
        node: NodeId,
    },
    /// States of an element in [`StyleContext::states`] changed. The methods
    /// of [`ElementStates`](crate::ElementStates) return these.
    State {
        /// The element.
        node: NodeId,
        /// The states that differ.
        changed: ElementState,
    },
    /// An element got a shadow root. Not needed for one in a subtree that was
    /// inserted.
    ShadowAttached {
        /// The host.
        host: NodeId,
    },
    /// A slot shows other nodes than before, for whatever reason. Report that
    /// in addition to the change that led to it.
    SlotChanged {
        /// The slot.
        slot: NodeId,
    },
    /// A custom element is defined now, so that `:defined` matches.
    Defined {
        /// The element.
        node: NodeId,
    },
}

impl StyleChange {
    /// For an attribute that is about to change; call this *before*.
    pub fn attribute(doc: &Document, node: NodeId, name: &str) -> Self {
        StyleChange::Attribute {
            node,
            name: name.into(),
            old: doc.attr_by_name(node, name).map(Into::into),
        }
    }

    /// For an `<input>` that has something else in it, see
    /// [`Document::current_value`]. The same depends on it as on the attribute `value`,
    /// which has not changed.
    pub fn value(node: NodeId) -> Self {
        StyleChange::Attribute { node, name: "value".into(), old: None }
    }

    /// For a node that was inserted.
    pub fn inserted(node: NodeId) -> Self {
        StyleChange::Inserted { node }
    }

    /// For a node that is about to be removed; call this *before*. `None` if
    /// the node has no parent.
    pub fn removed(doc: &Document, node: NodeId) -> Option<Self> {
        Some(StyleChange::Removed {
            parent: doc.parent(node)?,
            next: doc.next_sibling(node),
            nodes: with_shadow_trees(doc, node),
        })
    }

    /// For a text node whose content changed.
    pub fn text(node: NodeId) -> Self {
        StyleChange::Text { node }
    }
}

/// A node and everything below it, also in shadow trees.
fn with_shadow_trees(doc: &Document, node: NodeId) -> Box<[NodeId]> {
    let mut out: Vec<NodeId> = std::iter::once(node).chain(doc.descendants(node)).collect();
    if doc.has_shadow_roots() {
        let mut next = 0;
        while let Some(&n) = out.get(next) {
            out.extend(
                doc.shadow_root(n)
                    .into_iter()
                    .flat_map(|r| doc.descendants(r)),
            );
            next += 1;
        }
    }
    out.into()
}

/// What a different style means for the page, mildest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Damage {
    /// Nothing to see: custom properties or the cursor.
    Invisible,
    /// The element must be painted again; sizes and positions stay.
    Repaint,
    /// Layout is needed.
    Relayout,
}

/// What [`StyleMap::restyle`] did.
#[derive(Clone, Debug, Default)]
pub struct RestyleResult {
    /// The elements whose style, or that of a pseudo-element, is different
    /// now, those with another place in the top layer, and the root when font
    /// rules change. New elements are [`Damage::Relayout`]; removed ones are
    /// not listed. With container queries, a few may be listed that are
    /// as before. Elements for which only custom properties of the root or the
    /// body are different, which they do not look at, may be left out.
    pub changed: Vec<(NodeId, Damage)>,
    /// How many elements were matched again.
    pub restyled: usize,
    /// Everything was styled again, because the sheets, the context, the root
    /// element or its font size changed, or because the changes affect most of
    /// a large document, which is faster with several threads.
    pub full: bool,
    /// Custom properties of elements that are not listed are different, which
    /// nothing in the style sheets looks at there. Whoever reads them from the
    /// styles has to look again.
    pub silent: bool,
}

impl RestyleResult {
    /// The strongest damage, `None` if no style changed.
    pub fn damage(&self) -> Option<Damage> {
        self.changed.iter().map(|c| c.1).max()
    }

    /// The elements that need layout.
    pub fn relayout(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.with(Damage::Relayout)
    }

    /// The elements that only need to be painted again.
    pub fn repaint(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.with(Damage::Repaint)
    }

    /// Adds what changed before.
    pub(crate) fn merge(&mut self, before: Vec<(NodeId, Damage)>) {
        let at: HashMap<NodeId, usize> = self
            .changed
            .iter()
            .enumerate()
            .map(|(i, c)| (c.0, i))
            .collect();
        for (n, d) in before {
            match at.get(&n) {
                Some(&i) => self.changed[i].1 = self.changed[i].1.max(d),
                None => self.changed.push((n, d)),
            }
        }
    }

    fn with(&self, d: Damage) -> impl Iterator<Item = NodeId> + '_ {
        self.changed.iter().filter(move |c| c.1 == d).map(|c| c.0)
    }
}

/// How the difference between two styles shows; `None` if they are equal.
pub(crate) fn damage(old: &ComputedStyle, new: &ComputedStyle) -> Option<Damage> {
    let mut worst = None;
    old.for_each_difference(new, |id| worst = worst.max(Some(damage_of(id, old, new))));
    if worst.is_none() && !old.same_custom_properties(new) {
        worst = Some(Damage::Invisible);
    }
    worst
}

/// How another value of one property shows.
pub(crate) fn damage_of(id: P, old: &ComputedStyle, new: &ComputedStyle) -> Damage {
    let collapsed = |s: &ComputedStyle| s.text.border_collapse == BorderCollapse::Collapse;
    match id {
        P::Cursor
        | P::Fine
        | P::Extra
        | P::Resize
        | P::TouchAction
        | P::OverflowAnchor
        | P::InterpolateSize
        | P::TapHighlightColor
        | P::SizeFromKeyword
        | P::PointerEvents
        | P::UserSelect => Damage::Invisible,
        // What this does to other values shows there.
        P::Container
        | P::ContainerName
        | P::Scroll
        | P::Motion
        | P::ModernColors
        | P::UsesCurrent
        | P::FlowSides
        | P::ExactColors
        | P::ExactText
        | P::FontRest
        | P::AnimationName
        | P::AnimationDuration
        | P::AnimationTimingFunction
        | P::AnimationIterationCount
        | P::AnimationDirection
        | P::AnimationPlayState
        | P::AnimationDelay
        | P::AnimationFillMode
        | P::AnimationComposition
        | P::AnimationTimeline
        | P::AnimationRangeStart
        | P::AnimationRangeEnd
        | P::TransitionProperty
        | P::TransitionDuration
        | P::TransitionTimingFunction
        | P::TransitionDelay
        | P::TransitionBehavior => Damage::Invisible,
        // Those who scroll ask for them when they do.
        P::ScrollBehavior
        | P::OverscrollBehaviorX
        | P::OverscrollBehaviorY
        | P::ScrollMarginTop
        | P::ScrollMarginRight
        | P::ScrollMarginBottom
        | P::ScrollMarginLeft
        | P::ScrollPaddingTop
        | P::ScrollPaddingRight
        | P::ScrollPaddingBottom
        | P::ScrollPaddingLeft
        | P::ScrollSnapType
        | P::ScrollSnapAlign
        | P::ScrollSnapStop => Damage::Invisible,
        P::Color
        | P::CaretColor
        | P::TextUnderlineOffset
        | P::TextDecorationInset
        | P::TextDecorationSkipInk
        | P::TextEmphasisColor
        | P::TextFillColor
        | P::TextStrokeColor
        | P::TextStrokeWidth
        | P::PrintColorAdjust
        | P::ForcedColorAdjust
        | P::FontSmoothing
        | P::FontPalette
        | P::BackgroundBlendMode
        | P::BorderImageSource
        | P::BorderImageSlice
        | P::BorderImageWidth
        | P::BorderImageOutset
        | P::BorderImageRepeat
        | P::MaskBorderSource
        | P::MaskBorderSlice
        | P::MaskBorderWidth
        | P::MaskBorderOutset
        | P::MaskBorderRepeat
        | P::MaskBorderMode
        | P::OffsetPath
        | P::OffsetDistance
        | P::OffsetRotate
        | P::OffsetAnchor
        | P::OffsetPosition
        | P::VectorEffect
        | P::MaskType
        | P::OverflowClipMargin
        | P::BackfaceVisibility
        | P::PerspectiveOrigin
        | P::TransformBox
        | P::TextShadow
        | P::TextUnderlinePosition
        | P::ScrollbarColor
        | P::EmptyCells
        | P::Opacity
        | P::MixBlendMode
        | P::ViewTransitionName
        | P::ZIndex
        | P::TextDecorationLine
        | P::TextDecorationStyle
        | P::TextDecorationColor
        | P::TextDecorationThickness
        | P::TransformOrigin
        | P::BoxShadow
        | P::OutlineWidth
        | P::OutlineStyle
        | P::OwnOutline
        | P::OutlineColor
        | P::OutlineOffset
        | P::ObjectFit
        | P::ObjectPosition
        | P::Clip
        | P::BorderTopColor
        | P::BorderRightColor
        | P::BorderBottomColor
        | P::BorderLeftColor
        | P::BorderTopLeftRadius
        | P::BorderTopRightRadius
        | P::BorderBottomRightRadius
        | P::BorderBottomLeftRadius
        | P::BackgroundColor
        | P::BackgroundImage
        | P::MaskImage
        | P::MaskRepeat
        | P::MaskPosition
        | P::MaskSize
        | P::MaskOrigin
        | P::MaskClip
        | P::MaskComposite
        | P::AccentColor
        | P::ImageRendering
        | P::ColumnRuleWidth
        | P::ColumnRuleStyle
        | P::ColumnRuleColor
        | P::BackgroundRepeat
        | P::BackgroundPosition
        | P::BackgroundPositionX
        | P::BackgroundPositionY
        | P::MaskPositionX
        | P::MaskPositionY
        | P::BackgroundSize
        | P::BackgroundAttachment
        | P::BackgroundOrigin
        | P::BackgroundClip => Damage::Repaint,
        // Styles take part in resolving the conflicts of collapsed borders.
        P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle
            if !collapsed(old) && !collapsed(new) =>
        {
            Damage::Repaint
        }
        P::Visibility
            if old.text.visibility != Visibility::Collapse
                && new.text.visibility != Visibility::Collapse =>
        {
            Damage::Repaint
        }
        // Any transform or filter makes a containing block for fixed boxes.
        P::Transform
        | P::Perspective
        | P::TransformStyle
        | P::Translate
        | P::Rotate
        | P::Scale
        | P::Filter
        | P::BackdropFilter
        | P::Moving
            if old.holds_fixed() == new.holds_fixed() =>
        {
            Damage::Repaint
        }
        _ => Damage::Relayout,
    }
}

/// Damage by pairs of style indices, since many elements change alike.
#[derive(Default)]
struct DamageCache(FastMap<(u32, u32), Option<Damage>>);

impl DamageCache {
    fn between(
        &mut self,
        (old, a): (&[Rc<ComputedStyle>], u32),
        (new, b): (&[Rc<ComputedStyle>], u32),
    ) -> Option<Damage> {
        match (old.get(a as usize), new.get(b as usize)) {
            (None, None) => None,
            (Some(x), Some(y)) => *self.0.entry((a, b)).or_insert_with(|| damage(x, y)),
            _ => Some(Damage::Relayout),
        }
    }
}

/// Why the children of an element are visited.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Children {
    /// Only those that are marked themselves.
    Marked,
    /// Those that inherit something unusual as well.
    Explicit,
    /// All, because the container around them or custom properties changed.
    Shift,
    /// All, because other inherited values changed.
    Inherit,
    /// All, and everything below, for the first time.
    New,
}

/// Which children of an open element come next.
enum Next<'a> {
    /// Positions in the sorted links.
    Links(usize, usize),
    All(Kids<'a>),
}

struct Frame<'a> {
    style: u32,
    /// The style before.
    was: u32,
    mark: usize,
    why: Children,
    kids: Next<'a>,
    /// Whether what is in it is not displayed, before and now. Only known
    /// with a clock.
    hidden: (bool, bool),
}

impl StyleMap {
    /// Brings the styles up to date after changes to the document.
    ///
    /// The map must have been computed for this document, and `changes` must
    /// list everything that happened to it since. The result is the same as
    /// computing all styles again, but only elements that the changes can
    /// affect are matched. If `sheets` or `cx` are not the ones used before,
    /// everything is styled again; `sheets` can stay the same as long as no
    /// style sheet was added, removed or edited.
    ///
    /// A document with fewer nodes than there are styles is noticed to be
    /// another one, and styled from scratch. Any other goes unnoticed if its
    /// root has the same id, and gets styles of the first one.
    ///
    /// The first call also builds the rule index, which later calls reuse;
    /// call this with no changes to do that ahead of time.
    pub fn restyle(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        changes: &[StyleChange],
    ) -> RestyleResult {
        let top = cx.states.map_or(&[][..], |s| s.top_layer());
        self.scrollbar_room = room(cx);
        let old = match *self.top == *top {
            true => None,
            false => Some(std::mem::replace(&mut self.top, top.into())),
        };
        let faces = self.font_face_snapshot();
        let mut result = self.restyle_with(doc, cx, sheets, changes, &[]);
        self.check_faces(faces, &mut result);
        // The place in the top layer is not in the styles.
        let moved = old.map_or(Vec::new(), |old| moved(&old, top));
        if !moved.is_empty() {
            let shown = moved.into_iter().filter(|n| self.style_index(*n).is_some());
            let before = shown.map(|n| (n, Damage::Repaint)).collect();
            result.merge(before);
        }
        result
    }

    // Even when every computed style is unchanged, the shell must visit layout.
    fn check_faces(&mut self, faces: Rc<Vec<crate::FontFace>>, result: &mut RestyleResult) {
        if !Rc::ptr_eq(&faces, &self.font_faces) {
            if faces == self.font_faces {
                self.font_faces = faces;
            } else if let Some(root) = self.root {
                result.merge(vec![(root, Damage::Relayout)]);
            }
        }
    }

    /// Whether an element is a container for queries about its size, or was
    /// one before the last change; then
    /// [`resize_containers`](Self::resize_containers) wants to know the sizes.
    pub fn has_containers(&self) -> bool {
        let is = |s: &Rc<ComputedStyle>| s.rare.container_type != ContainerType::Normal;
        !self.containers.is_empty() || self.styles.iter().any(is)
    }

    /// Takes the sizes of all elements with a `container-type` from layout and
    /// styles again what is in those that have another size than before:
    /// `@container` rules and units like `cqw` refer to them. Until the first
    /// call no such rule about sizes applies, and the units refer to the
    /// viewport. The sizes are kept for later restyling.
    pub fn resize_containers(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        sizes: &[ContainerSize],
    ) -> RestyleResult {
        let changed = self.containers.resize(sizes);
        if changed.is_empty() {
            return RestyleResult::default();
        }
        if self.containers.is_crowded() {
            return self.restyle_whole(doc, cx, sheets);
        }
        self.restyle_with(doc, cx, sheets, &[], &changed)
    }

    /// Tells containers what elements ask them. Returns those for which that
    /// was new.
    fn introduce(&mut self, doc: &Document, questions: &Questions) -> Vec<NodeId> {
        let mut containers = take(&mut self.containers);
        let style = |n| self.get(n).map(|s| &**s);
        let out = containers.introduce(doc, self.is_flat(), questions, style);
        self.containers = containers;
        out
    }

    /// `also` are containers of another size.
    fn restyle_with(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        changes: &[StyleChange],
        also: &[NodeId],
    ) -> RestyleResult {
        self.conceal();
        self.forget_removed(doc, cx, changes);
        if self.elements >= doc.node_count() {
            // More than there are: this is another document, or nobody told of
            // what was removed. What is known may be about other nodes.
            self.engine = None;
            return self.restyle_whole(doc, cx, sheets);
        }
        let root = doc.document_element();
        let basis = Basis::new(doc, cx, sheets);
        let same = self.basis == basis;
        let news = match same {
            true => Some(Vec::new()),
            false => self.basis.news(&basis, cx, sheets, !changes.is_empty()),
        };
        let resized = !same && self.basis.is_resized(&basis);
        let (Some(root), Some(news)) = (
            root.filter(|r| self.style_index(*r).is_some() && self.root == root),
            news,
        ) else {
            return self.restyle_whole(doc, cx, sheets);
        };
        if HintContext::new(doc, Rc::default()).link != self.link {
            return self.restyle_whole(doc, cx, sheets);
        }
        let scoped = cx.shadow.filter(|_| doc.has_shadow_roots());
        let mut tree = Tree::new(doc, cx.states);
        tree.flat = scoped.is_some();
        if !self.is_flat() && tree.flat {
            // The first shadow root. Nothing else was different without it.
            self.engine = None;
            self.roots = Some(Roots::default());
        }
        // It knows the rules that did not apply until now.
        let flipped = !news.is_empty() && self.basis.same_layers(&basis);
        if !news.is_empty() {
            if !flipped {
                self.engine = None;
            }
            self.font_faces = Rc::new(sheets.font_faces(cx));
            Rc::make_mut(&mut self.font_faces)
                .extend(scoped.into_iter().flat_map(|s| s.font_faces(cx)));
            self.counter_styles = counter_styles(cx, sheets, scoped);
        }
        let kept = self.engine.take().filter(|e| !e.is_worn());
        let is_new = kept.is_none();
        let mut engine = match kept {
            Some(mut e) => {
                if flipped {
                    e.update_conditions(&tree, cx, sheets);
                }
                e
            }
            None => Box::new(Engine::resume(&tree, cx, sheets, self)),
        };
        if engine.deep {
            return self.restyle_whole(doc, cx, sheets);
        }
        // Shadow roots with other sheets than before, with their old scopes.
        let mut moved = Vec::new();
        if let (Some(scoped), Some(old)) = (scoped, &self.roots) {
            if !Arc::ptr_eq(old, &scoped.roots) {
                moved = different_scopes(old, &scoped.roots);
            }
        }
        // Those of scopes that go now still match what they did before. A new
        // engine does not know them.
        let had_parts = moved.iter().map(|m| is_new || engine.has_parts(m.1));
        let had_parts: Vec<bool> = had_parts.collect();
        if !engine.update_scopes(&tree, cx) {
            return self.restyle_whole(doc, cx, sheets);
        }
        if let (Some(scoped), false) = (scoped, moved.is_empty()) {
            self.font_faces = Rc::new(sheets.font_faces(cx));
            Rc::make_mut(&mut self.font_faces).extend(scoped.font_faces(cx));
            self.counter_styles = counter_styles(cx, sheets, Some(scoped));
        }
        if let Some(scoped) = scoped {
            self.roots = Some(scoped.roots.clone());
        }
        // Not kept while nothing asks: it would miss changes.
        let mut undefined = take(&mut self.undefined).filter(|_| engine.has_defined());
        if engine.has_defined() {
            let all = match undefined.take() {
                Some(mut all) => {
                    update_undefined(doc, cx, changes, &mut all);
                    all
                }
                None => {
                    let mut all = Box::default();
                    find_undefined(doc, cx, doc.root(), &mut all);
                    all
                }
            };
            undefined = Some(all);
        }
        tree.undefined = undefined.as_deref();
        engine.styler.trim_caches(IDLE_BUDGET);
        engine.styler.clock = cx.now.filter(|t| t.is_finite());
        engine.styler.between_frames = cx.between_frames;
        let has_rules = !news.is_empty() || !moved.is_empty();
        if has_rules {
            let had = !engine.styler.position_tries.is_empty();
            engine.styler.find_keyframes(&tree, cx, sheets);
            let has = !engine.styler.position_tries.is_empty();
            if !moved.is_empty() && (had || has) {
                return self.restyle_whole(doc, cx, sheets);
            }
        }
        if resized {
            engine.styler.set_viewport(cx.viewport);
        }
        self.basis = basis;
        if engine.lists.bytes() > LISTS_BUDGET {
            engine.lists = Lists::default();
            engine.styler.forget_results();
        }

        let mut marks = Marks::new(doc.node_capacity() + 1, tree.flat);
        let marked = match &engine.shadows {
            None => mark_changes(doc, &mut engine, &mut marks, root, changes),
            Some(_) => mark_in_all_trees(doc, &mut engine, &mut marks, root, changes),
        };
        if !marked {
            return self.restyle_whole(doc, cx, sheets);
        }
        if self.has_siblings || engine.styler.has_siblings {
            mark_siblings(doc, &mut marks, changes);
        }
        if let Some(shadows) = &engine.shadows {
            for (m, had_parts) in moved.iter().zip(had_parts) {
                mark_instance(doc, shadows, &mut marks, m.0, had_parts);
            }
            self.forget_unslotted(doc, changes);
        }
        let mut moving = self.dirty();
        if has_rules {
            moving.extend(self.named());
        }
        for n in moving {
            if doc.is_alive(n) && self.style_index(n).is_some() {
                marks.mark(doc, n);
            }
        }
        let asked = self.introduce(doc, &engine.styler.questions);
        let also = also.iter().filter(|n| self.containers.is_asked(**n));
        for &n in also.chain(&asked) {
            if doc.is_alive(n) && self.style_index(n).is_some() {
                marks.mark(doc, n);
            }
        }
        if resized {
            // Those inside get what they inherit from them.
            let is = |s: u32| s != NONE && self.sized.get(s as usize);
            let own = self.index.iter().enumerate().filter(|(_, s)| is(**s));
            let own = own.map(|(i, _)| i);
            let pseudo = self.pseudo.iter().filter(|p| p.styles.into_iter().any(is));
            for i in own.chain(pseudo.map(PseudoStyles::index)) {
                if let Some(n) = NodeId::from_index(i).filter(|n| doc.is_alive(*n)) {
                    marks.mark(doc, n);
                }
            }
        }
        if !news.is_empty() {
            // The document's rules only reach elements outside of shadow
            // trees; what those inside inherit from them is seen to anyway.
            let mut light = Tree::new(doc, cx.states);
            light.undefined = undefined.as_deref();
            matched_by(&light, cx, sheets, &news, root, |n| marks.mark(doc, n));
        }
        // Restyling runs on one thread, a full run on several.
        let nodes = doc.node_count();
        if cx.threads != 1 && nodes >= MIN_NODES && marks.links.len() > nodes / 3 {
            return self.restyle_whole(doc, cx, sheets);
        }
        if self.index.len() <= doc.node_capacity() {
            self.index.resize(doc.node_capacity() + 1, NONE);
        }
        let result = if marks.path.get(root.index()) {
            self.trade(&mut engine.styler);
            let result = self.restyle_marked(&tree, cx, &mut engine, root, marks);
            self.trade(&mut engine.styler);
            result
        } else {
            Ok(RestyleResult::default())
        };
        let result = match result {
            Ok(r) => r,
            Err(before) => {
                let mut all = self.restyle_whole(doc, cx, sheets);
                all.merge(before);
                all.silent = true;
                return all;
            }
        };
        self.end_unstyled(doc, cx.now, false);
        self.drop_unused_styles(&mut engine.styler);
        let asked = self.introduce(doc, &engine.styler.questions);
        self.engine = Some(engine);
        self.undefined = undefined;
        if asked.is_empty() {
            return result;
        }
        // Something asks a container what nothing asked before.
        let mut all = self.restyle_with(doc, cx, sheets, &[], &asked);
        all.restyled += result.restyled;
        all.silent |= result.silent;
        all.merge(result.changed);
        all
    }

    /// Styles everything again, for when it is not known what changed or when
    /// that is too much. Unlike with a new map from
    /// [`compute_styles_with`](crate::compute_styles_with), animations go on,
    /// and what is different now starts transitions.
    ///
    /// Ids that belong to other nodes than before have to be told with
    /// [`forget_freed`](Self::forget_freed) first. Only elements with
    /// another name are noticed without that.
    pub fn restyle_all(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
    ) -> RestyleResult {
        let top = cx.states.map_or(&[][..], |s| s.top_layer());
        self.scrollbar_room = room(cx);
        let old = std::mem::replace(&mut self.top, top.into());
        self.conceal();
        self.forget_strangers(doc);
        self.engine = None;
        let faces = self.font_face_snapshot();
        let mut result = self.restyle_whole(doc, cx, sheets);
        self.check_faces(faces, &mut result);
        let moved = moved(&old, top).into_iter();
        let shown = moved.filter(|n| self.style_index(*n).is_some());
        result.merge(shown.map(|n| (n, Damage::Repaint)).collect());
        result
    }

    /// Styles everything again and compares.
    fn restyle_whole(
        &mut self,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
    ) -> RestyleResult {
        let mut old = take(self);
        let mut animations = old.animations.take();
        let same = old.basis.same_sheets(&Basis::new(doc, cx, sheets));
        let mut containers = take(&mut old.containers).renewed(same);
        let old = Rc::new(old);
        loop {
            let before = match cx.now {
                Some(_) => Some((&old, animations.take().unwrap_or_default())),
                None => None,
            };
            let (map, questions) = compute_in(doc, cx, sheets, containers, before);
            *self = map;
            if self.introduce(doc, &questions).is_empty() {
                break;
            }
            animations = self.animations.take();
            // Now it is known what the containers are asked.
            containers = take(&mut self.containers).renewed(true);
        }
        self.end_unstyled(doc, cx.now, true);
        let mut cache = DamageCache::default();
        let mut result = RestyleResult {
            changed: Vec::new(),
            restyled: self.elements,
            full: true,
            silent: false,
        };
        for (i, &new) in self.index.iter().enumerate() {
            let Some(id) = NodeId::from_index(i).filter(|_| new != NONE) else {
                continue;
            };
            let was = old.index.get(i).copied().unwrap_or(NONE);
            let mut d = cache.between((&old.styles, was), (&self.styles, new));
            if !(old.pseudo.is_empty() && self.pseudo.is_empty()) {
                for (a, b) in old.pseudos(id).into_iter().zip(self.pseudos(id)) {
                    d = d.max(cache.between((&old.styles, a), (&self.styles, b)));
                }
            }
            if let Some(d) = d {
                result.changed.push((id, d));
            }
        }
        result
    }

    fn clear(&mut self, i: usize, pseudo: &mut Vec<PseudoStyles>) {
        if let Some(s) = self.index.get_mut(i).filter(|s| **s != NONE) {
            *s = NONE;
            self.elements -= 1;
            self.lost.push(i as u32);
            if let Some(id) = NodeId::from_index(i).filter(|_| !self.pseudo.is_empty()) {
                let [most, seldom, parts, bars] = PseudoStyles::of(id, [NONE; PSEUDOS]);
                pseudo.push(most);
                pseudo.push(parts);
                pseudo.push(bars);
                if self.has_seldom() {
                    pseudo.push(seldom);
                }
            }
        }
    }

    fn forget_removed(&mut self, doc: &Document, cx: &StyleContext, changes: &[StyleChange]) {
        let mut pseudo = Vec::new();
        for c in changes {
            if let StyleChange::Removed { nodes, .. } = c {
                for n in nodes.iter() {
                    self.clear(n.index(), &mut pseudo);
                    self.containers.forget(*n);
                    // Not of what `moveBefore` has moved.
                    if !doc.is_alive(*n) || !doc.was_moved(*n) {
                        self.end_removed(*n, cx.now);
                    }
                    // Scripts animate what has no style as well.
                    self.lost.push(n.index() as u32);
                    if !self.is_flat() || !doc.is_alive(*n) {
                        continue;
                    }
                    // The caller may not have thought of shadow trees.
                    if let Some(root) = doc.shadow_root(*n) {
                        let all: Vec<NodeId> = doc.descendants(root).collect();
                        for n in all.iter().flat_map(|n| with_shadow_trees(doc, *n)) {
                            self.clear(n.index(), &mut pseudo);
                            self.containers.forget(n);
                            self.end_removed(n, cx.now);
                            self.lost.push(n.index() as u32);
                        }
                    }
                }
            }
        }
        self.update_pseudo(pseudo);
    }

    /// Forgets which styles some nodes had.
    pub(crate) fn forget_styles(&mut self, nodes: &HashSet<NodeId>) {
        let mut pseudo = Vec::new();
        for n in nodes {
            self.clear(n.index(), &mut pseudo);
            self.containers.forget(*n);
        }
        self.update_pseudo(pseudo);
    }

    /// Replaces entries of the pseudo-element table; both styles `NONE`
    /// removes one. The last update of a node counts.
    pub(crate) fn update_pseudo(&mut self, mut updates: Vec<PseudoStyles>) {
        let gone = PseudoStyles::is_empty;
        if updates.len() <= 16 {
            for u in updates {
                match self
                    .pseudo
                    .binary_search_by_key(&u.key(), PseudoStyles::key)
                {
                    Ok(i) if gone(&u) => drop(self.pseudo.remove(i)),
                    Ok(i) => self.pseudo[i] = u,
                    Err(_) if gone(&u) => {}
                    Err(i) => self.pseudo.insert(i, u),
                }
            }
            return;
        }
        // Stable, so that the last one of a node stays last.
        updates.sort_by_key(PseudoStyles::key);
        let old = take(&mut self.pseudo);
        let mut old = old.iter().copied().peekable();
        let mut updates = updates.into_iter().peekable();
        while let Some(u) = updates.next() {
            if updates.peek().is_some_and(|n| n.key() == u.key()) {
                continue;
            }
            while let Some(p) = old.next_if(|p| p.key() < u.key()) {
                self.pseudo.push(p);
            }
            old.next_if(|p| p.key() == u.key());
            if !gone(&u) {
                self.pseudo.push(u);
            }
        }
        self.pseudo.extend(old);
    }

    /// Visits the marked elements, parents first. Fails if the font size of
    /// the root changed, which `rem` lengths anywhere may refer to, or the
    /// color tables have in quirks mode; then with what changed so far. The
    /// styles are in the engine during this.
    fn restyle_marked(
        &mut self,
        tree: &Tree,
        cx: &StyleContext,
        engine: &mut Engine,
        root: NodeId,
        mut marks: Marks,
    ) -> Result<RestyleResult, Vec<(NodeId, Damage)>> {
        let doc = tree.doc;
        let Engine {
            rules,
            atoms,
            lists,
            styler,
            shadows,
            conditions,
            ..
        } = engine;
        let link = styler.hint_cx.link.is_some();
        let shadows = shadows.as_deref();
        let scopes = styler.scopes.clone();
        let mut matcher =
            Matcher::new(tree, rules, shadows, link, scopes, take(atoms), take(lists));
        matcher.conditions = conditions;
        // With many marks, looking at all children is cheaper than sorting.
        let dense = marks.links.len() > 64 && marks.links.len() > doc.node_count() / 16;
        if !dense {
            marks.links.sort_unstable();
        }
        let mut cache = DamageCache::default();
        let mut result = RestyleResult::default();
        let mut pseudo = Vec::new();
        let mut complete = true;
        let mut differences = Differences::default();
        styler.shifted.clear();
        styler.shift_entries = 0;
        styler.places.clear();

        let mut open: Vec<Frame> = Vec::new();
        let mut cur = root;
        // How often to try the short way for custom properties.
        let mut tries = 3;
        loop {
            let (parent, was, why, around) = match open.last() {
                Some(f) => (Some(f.style), f.was, f.why, f.hidden),
                None => (None, NONE, Children::Marked, (false, false)),
            };
            let i = cur.index();
            let new = why == Children::New || marks.fresh.get(i);
            let old = if new { NONE } else { self.index[i] };
            let mut style = self.index[i];
            let mut inner = Children::Marked;
            let visit = new
                || why == Children::Inherit
                || marks.dirty.get(i)
                || (matches!(why, Children::Explicit | Children::Shift)
                    && self.is_explicit(styler, cur));
            let mut now = None;
            let mut hidden = around;
            if why == Children::Shift && !visit && old != NONE {
                // Most elements do not ask for what changed around them.
                let scope = |i: u32| {
                    let s = styler.styles.get(i as usize);
                    s.map_or(0, |s| s.text.container)
                };
                let is_same = |to: &u32| {
                    let (a, b) = (scope(was), scope(*to));
                    let containers = &styler.containers;
                    containers.is_same_for(&styler.questions, cur, a, b)
                };
                if let Some(to) = parent.filter(is_same) {
                    let set = |i: u32| {
                        let s = styler.styles.get(i as usize);
                        s.and_then(|s| s.custom.as_ref())
                    };
                    let names = differences.between(set(was), set(to));
                    let own = Styled {
                        element: old,
                        pseudo: self.pseudos(cur),
                    };
                    now = styler.shift(own, was, to, &names);
                }
            }
            if visit || why == Children::Shift || old == NONE {
                let (body, rem) = (styler.body_color, (styler.root_font_size, styler.root_line));
                let now = now.unwrap_or_else(|| {
                    let found = matcher.find(cur);
                    result.restyled += 1;
                    let gone = Styled {
                        element: NONE,
                        pseudo: [NONE; PSEUDOS],
                    };
                    let was = Was {
                        styles: match old {
                            NONE => gone,
                            _ if styler.clock.is_none() => gone,
                            element => Styled {
                                element,
                                pseudo: self.pseudos(cur),
                            },
                        },
                        hidden: around,
                    };
                    let lists = &matcher.lists;
                    match styler.clock {
                        None => styler.element::<false>(doc, cur, parent, &found, lists, &was),
                        Some(_) => styler.element::<true>(doc, cur, parent, &found, lists, &was),
                    }
                });
                if body != styler.body_color || rem != (styler.root_font_size, styler.root_line) {
                    complete = false;
                    break;
                }
                let was = self.replace(cur, now, old == NONE, &mut pseudo);
                let styles = &styler.styles[..];
                let pairs = was.pseudo.into_iter().zip(now.pseudo);
                let d = std::iter::once((was.element, now.element))
                    .chain(pairs)
                    .filter(|(a, b)| a != b)
                    .filter_map(|(a, b)| cache.between((styles, a), (styles, b)))
                    .max();
                if let Some(d) = d {
                    result.changed.push((cur, d));
                }
                inner = children_of(styles, was.element, now.element);
                style = now.element;
                if styler.clock.is_some() {
                    hidden.0 |= old != NONE && styler.is_hidden(old);
                    hidden.1 |= styler.is_hidden(style);
                    // Animations start and end with what is displayed.
                    let flips = hidden.0 != hidden.1 && styler.has_motion;
                    if flips && inner != Children::New {
                        inner = Children::Inherit;
                    }
                }
                if inner == Children::Shift && old != NONE && open.len() < 3 && tries > 0 {
                    tries -= 1;
                    let set = |i: u32| {
                        let s = styler.styles.get(i as usize);
                        s.and_then(|s| s.custom.as_ref())
                    };
                    let names = differences.between(set(was.element), set(style));
                    let change = (was.element, style);
                    let found = self.shift_below(tree, styler, &mut marks, cur, change, &names);
                    if let Some(users) = found {
                        inner = Children::Marked;
                        result.silent = true;
                        if users > 0 && !dense {
                            marks.links.sort_unstable();
                            // The links that are still to come have moved.
                            let mut inner = cur;
                            for f in open.iter_mut().rev() {
                                let Some(p) = parent_element(doc, tree.flat, inner) else {
                                    break;
                                };
                                if let Next::Links(start, end) = &mut f.kids {
                                    let at = (p.index() as u32, inner.index() as u32);
                                    *start = marks.links.partition_point(|l| *l <= at);
                                    *end = marks.links.partition_point(|l| l.0 <= at.0);
                                }
                                inner = p;
                            }
                        }
                    }
                }
                if cx.skip_hidden {
                    let hidden = styler.is_hidden(style);
                    let shown = old != NONE && !styler.is_hidden(old);
                    if hidden && shown {
                        // What is in it had styles until now.
                        for_each_below(doc, tree.flat, cur, &mut |n| {
                            self.clear(n.index(), &mut pseudo)
                        });
                    } else if !hidden && !shown {
                        inner = Children::New;
                    }
                }
            }

            // Go down, right or up.
            let skip = cx.skip_hidden && styler.is_hidden(style);
            if !skip && (inner != Children::Marked || marks.path.get(i)) {
                let kids = if inner != Children::Marked || dense {
                    Next::All(tree.kids(cur))
                } else {
                    let i = i as u32;
                    let start = marks.links.partition_point(|l| l.0 < i);
                    let end = start + marks.links[start..].partition_point(|l| l.0 == i);
                    Next::Links(start, end)
                };
                open.push(Frame {
                    style,
                    was: old,
                    mark: matcher.open(cur),
                    why: inner,
                    kids,
                    hidden,
                });
            }
            let next = loop {
                let Some(f) = open.last_mut() else {
                    break None;
                };
                let next = match &mut f.kids {
                    Next::Links(start, end) => {
                        let link = marks.links[..*end].get(*start);
                        *start += 1;
                        link.and_then(|l| NodeId::from_index(l.1 as usize))
                    }
                    Next::All(kids) => loop {
                        let next = kids.next(doc);
                        let wanted =
                            |n: NodeId| f.why != Children::Marked || marks.path.get(n.index());
                        if next.is_none_or(wanted) {
                            break next;
                        }
                    },
                };
                if next.is_some() {
                    break next;
                }
                matcher.close(f.mark);
                open.pop();
            };
            match next {
                Some(n) => cur = n,
                None => break,
            }
        }
        *atoms = take(&mut matcher.atoms);
        *lists = take(&mut matcher.lists);
        self.update_pseudo(pseudo);
        match complete {
            true => Ok(result),
            false => Err(result.changed),
        }
    }

    /// Lends the styler what it needs to compute styles, or takes it back.
    fn trade(&mut self, styler: &mut Styler) {
        use std::mem::swap;
        swap(&mut self.styles, &mut styler.styles);
        swap(&mut self.explicit, &mut styler.explicit);
        swap(&mut self.explicit_ids, &mut styler.explicit_ids);
        swap(&mut self.sized, &mut styler.sized);
        swap(&mut self.names, &mut styler.names);
        swap(&mut self.containers, &mut styler.containers);
        swap(&mut self.animations, &mut styler.animations);
        styler.note_siblings(self.has_siblings);
        self.has_siblings = styler.has_siblings;
    }

    /// Whether the element's current styles inherit something unusual.
    fn is_explicit(&self, styler: &Styler, id: NodeId) -> bool {
        let is = |i: u32| i != NONE && styler.explicit.get(i as usize);
        is(self.index[id.index()])
    }

    /// Stores an element's styles and returns the previous ones.
    fn replace(
        &mut self,
        id: NodeId,
        now: Styled,
        new: bool,
        pseudo: &mut Vec<PseudoStyles>,
    ) -> Styled {
        let old = std::mem::replace(&mut self.index[id.index()], now.element);
        if old == NONE {
            self.elements += 1;
        }
        let was = self.pseudos(id);
        if was != now.pseudo {
            let (old, new) = (PseudoStyles::of(id, was), PseudoStyles::of(id, now.pseudo));
            let differ = old.iter().zip(new).filter(|(a, b)| *a != b);
            pseudo.extend(differ.map(|(_, b)| b));
            let mut pairs = was.into_iter().zip(now.pseudo);
            if pairs.any(|(a, b)| a != NONE && b == NONE) {
                self.lost.push(id.index() as u32);
            }
        }
        if new {
            return Styled {
                element: NONE,
                pseudo: [NONE; PSEUDOS],
            };
        }
        Styled {
            element: old,
            pseudo: was,
        }
    }

    /// Frees styles that no element uses, once there are many.
    fn drop_unused_styles(&mut self, styler: &mut Styler) {
        if self.styles.len() < 2 * styler.live_styles + 256 {
            return;
        }
        let mut place = vec![NONE; self.styles.len()];
        let mut kept: Vec<Rc<ComputedStyle>> = Vec::new();
        let (mut explicit, mut sized) = (Bits::default(), Bits::default());
        let pseudo = self.pseudo.iter_mut().flat_map(|p| p.styles.iter_mut());
        let mut keep = |place: &mut Vec<u32>, old: u32| {
            let old = old as usize;
            if place[old] == NONE {
                place[old] = kept.len() as u32;
                if self.explicit.get(old) {
                    explicit.set(kept.len());
                }
                if self.sized.get(old) {
                    sized.set(kept.len());
                }
                kept.push(self.styles[old].clone());
            }
            place[old]
        };
        for i in self.index.iter_mut().chain(pseudo).filter(|i| **i != NONE) {
            *i = keep(&mut place, *i);
        }
        if let Some(a) = &mut self.animations {
            let used = place.clone();
            a.renumber(|s| used[s as usize] != NONE, |s| keep(&mut place, s));
        }
        self.styles = kept;
        self.explicit = explicit;
        self.sized = sized;
        self.names.renumber(&place);
        styler.adopt(&mut self.styles, self.animations.as_deref());
        styler.live_styles = self.styles.len();
    }

    /// Styles the contents of hidden elements around and below `node`, which
    /// [`StyleContext::skip_hidden`] left out, so that [`get`](Self::get)
    /// works for them. They are forgotten at the next
    /// [`restyle`](Self::restyle). Does nothing if `node` has a style and is
    /// not hidden itself.
    pub fn reveal(&mut self, doc: &Document, cx: &StyleContext, sheets: &SheetSet, node: NodeId) {
        let Some(root) = self.root.filter(|r| self.style_index(*r).is_some()) else {
            return;
        };
        if self.basis != Basis::new(doc, cx, sheets) {
            return;
        }
        let undefined = take(&mut self.undefined);
        let mut tree = Tree::new(doc, cx.states);
        tree.flat = self.is_flat();
        tree.undefined = undefined.as_deref();
        let mut engine = match self.engine.take() {
            Some(e) => e,
            None => Box::new(Engine::resume(&tree, cx, sheets, self)),
        };
        // The nearest ancestor with a style is where to go on.
        let up = |&n: &NodeId| match tree.flat {
            true => doc.flat_parent(n),
            false => doc.parent(n),
        };
        let mut path: Vec<NodeId> = std::iter::successors(Some(node), up).collect();
        if path.iter().all(|n| *n != root) || engine.deep {
            self.engine = Some(engine);
            self.undefined = undefined;
            return;
        }
        path.retain(|n| doc.is_element(*n));
        path.reverse();
        self.trade(&mut engine.styler);
        self.index
            .resize(self.index.len().max(doc.node_capacity() + 1), NONE);
        let Engine {
            rules,
            atoms,
            lists,
            styler,
            shadows,
            conditions,
            ..
        } = &mut *engine;
        let link = styler.hint_cx.link.is_some();
        let shadows = shadows.as_deref();
        let scopes = styler.scopes.clone();
        let mut matcher = Matcher::new(
            &tree,
            rules,
            shadows,
            link,
            scopes,
            take(atoms),
            take(lists),
        );
        matcher.conditions = conditions;
        let mut pseudo = Vec::new();
        let mut parent = None;
        let mut add = |map: &mut Self, m: &mut Matcher, n: NodeId, parent: Option<u32>| {
            let style = map.index[n.index()];
            if style != NONE {
                return style;
            }
            let found = m.find(n);
            let now = styler.element::<false>(doc, n, parent, &found, &m.lists, &Was::NOTHING);
            map.replace(n, now, true, &mut pseudo);
            map.revealed.push(n.index() as u32);
            now.element
        };
        for &n in &path {
            parent = Some(add(self, &mut matcher, n, parent));
            matcher.open(n);
        }
        // Then everything below the node itself.
        let mut open = vec![(tree.kids(node), parent, usize::MAX)];
        while let Some((kids, style, mark)) = open.last_mut() {
            let Some(n) = kids.next(doc) else {
                if *mark != usize::MAX {
                    matcher.close(*mark);
                }
                open.pop();
                continue;
            };
            let style = add(self, &mut matcher, n, *style);
            open.push((tree.kids(n), Some(style), matcher.open(n)));
        }
        *atoms = take(&mut matcher.atoms);
        *lists = take(&mut matcher.lists);
        self.trade(&mut engine.styler);
        self.update_pseudo(pseudo);
        self.engine = Some(engine);
        self.undefined = undefined;
    }

    /// Undoes [`reveal`](Self::reveal).
    fn conceal(&mut self) {
        self.answers.clear();
        let mut pseudo = Vec::new();
        for i in take(&mut self.revealed) {
            self.clear(i as usize, &mut pseudo);
        }
        self.update_pseudo(pseudo);
    }
}

/// What a changed style means for the children's styles.
fn children_of(styles: &[Rc<ComputedStyle>], old: u32, new: u32) -> Children {
    if old == new {
        return Children::Marked;
    }
    let (Some(a), Some(b)) = (styles.get(old as usize), styles.get(new as usize)) else {
        return Children::New;
    };
    // Groups with equal content are the same allocation.
    let same_custom = match (&a.custom, &b.custom) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    let blockifies = |s: &ComputedStyle| {
        let l = &*s.layout;
        (l.display.blockifies_children(), l.holds_items)
    };
    let same_text = Rc::ptr_eq(&a.text, &b.text);
    if blockifies(a) != blockifies(b) {
        Children::Inherit
    } else if same_text && same_custom {
        Children::Explicit
    } else if same_text || a.same_text_but_container(b) {
        Children::Shift
    } else {
        Children::Inherit
    }
}

/// Marks the elements that the changes can affect. False if everything has
/// to be styled again.
fn mark_changes(
    doc: &Document,
    engine: &mut Engine,
    marks: &mut Marks,
    root: NodeId,
    changes: &[StyleChange],
) -> bool {
    let is_live = |n: NodeId| {
        let top = std::iter::successors(Some(n), |&n| doc.parent(n)).last();
        doc.is_alive(n) && top == Some(doc.root())
    };
    let changes: Vec<&StyleChange> = changes.iter().collect();
    let mut inv = Invalidator::new(
        doc,
        &engine.rules,
        &engine.deps,
        &mut engine.atoms,
        marks,
        root,
    );
    let ok = mark_in_tree(&mut inv, &changes, is_live);
    inv.finish();
    ok
}

/// Marks all children of elements that have got others.
fn mark_siblings(doc: &Document, marks: &mut Marks, changes: &[StyleChange]) {
    let mut parents: Vec<NodeId> = Vec::new();
    for c in changes {
        parents.extend(match c {
            StyleChange::Inserted { node } if doc.is_alive(*node) && doc.is_element(*node) => {
                doc.parent(*node)
            }
            StyleChange::Removed { parent, .. } if doc.is_alive(*parent) => Some(*parent),
            _ => None,
        });
    }
    parents.sort_unstable();
    parents.dedup();
    for p in parents {
        for n in doc.children(p).filter(|n| doc.is_element(*n)) {
            marks.mark(doc, n);
        }
    }
}

/// Marks what the changes can affect in the tree they happened in.
fn mark_in_tree(
    inv: &mut Invalidator,
    changes: &[&StyleChange],
    is_live: impl Fn(NodeId) -> bool,
) -> bool {
    let doc = inv.doc;
    // Elements at the top of a shadow tree are siblings as well.
    let holds = |p: &NodeId| doc.is_element(*p) || doc.is_shadow_root(*p);
    let parent = |n: NodeId| doc.parent(n).filter(holds);
    // Long lists of children should not be walked once per insertion.
    let parent_of = |c: &&StyleChange| match c {
        StyleChange::Inserted { node } => parent(*node),
        StyleChange::Removed { parent, .. } => Some(*parent),
        _ => None,
    };
    let mut counts: HashMap<NodeId, u32> = HashMap::new();
    if changes.len() > MANY as usize {
        for p in changes.iter().filter_map(parent_of) {
            *counts.entry(p).or_default() += 1;
        }
        counts.retain(|_, n| *n > MANY);
    }

    for c in changes {
        match c {
            StyleChange::Attribute { node, name, old } => {
                if doc.is_element(*node) && is_live(*node) {
                    inv.attribute(*node, name, old.as_deref());
                }
            }
            StyleChange::State { node, changed } => {
                if doc.is_element(*node) && is_live(*node) {
                    inv.state(*node, *changed);
                }
            }
            StyleChange::Defined { node } => {
                if doc.is_element(*node) && is_live(*node) {
                    inv.defined(*node);
                }
            }
            StyleChange::Text { node } => {
                if let Some(p) = parent(*node).filter(|p| is_live(*p)) {
                    inv.content(p);
                }
            }
            StyleChange::Inserted { node } => {
                if !is_live(*node) {
                    continue;
                }
                if doc.is_element(*node) {
                    inv.marks.mark(doc, *node);
                    inv.marks.fresh.set(node.index());
                    if inv.rules.has_has && depth_with(doc, *node) > SAFE_HAS_DEPTH {
                        return false;
                    }
                }
                let Some(parent) = parent(*node) else {
                    continue;
                };
                if counts.contains_key(&parent) {
                    continue;
                }
                if doc.is_element(*node) {
                    inv.children(parent, Some(*node), None);
                } else if doc.kind(*node) == Some(NodeKind::Text) {
                    inv.content(parent);
                }
            }
            StyleChange::Removed { parent, next, .. } => {
                if counts.contains_key(parent) || !holds(parent) || !is_live(*parent) {
                    continue;
                }
                match next {
                    // If the sibling is gone too, its place is unknown.
                    Some(n) if !doc.is_alive(*n) || doc.parent(*n) != Some(*parent) => {
                        inv.children(*parent, None, None)
                    }
                    n => inv.children(*parent, None, Some(*n)),
                }
            }
            StyleChange::SlotChanged { slot } => {
                if doc.is_element(*slot) && is_live(*slot) {
                    inv.slotted(*slot);
                }
            }
            // About the flat tree only.
            StyleChange::ShadowAttached { .. } => {}
        }
    }
    for &p in counts.keys() {
        if holds(&p) && is_live(p) {
            inv.children(p, None, None);
        }
    }
    true
}

/// The depth of the deepest element at or below a node.
fn depth_with(doc: &Document, node: NodeId) -> usize {
    let above = doc.ancestors(node).count();
    // Most insertions are far from any limit.
    match doc.first_element_child(node) {
        None => above,
        Some(_) => above + depth_below(doc, node),
    }
}

// ----- shadow trees -----

/// The node that says which tree a change happened in.
pub(crate) fn place_of(change: &StyleChange) -> NodeId {
    match change {
        StyleChange::Attribute { node, .. }
        | StyleChange::Inserted { node }
        | StyleChange::Text { node }
        | StyleChange::State { node, .. }
        | StyleChange::Defined { node } => *node,
        StyleChange::Removed { parent, .. } => *parent,
        StyleChange::ShadowAttached { host } => *host,
        StyleChange::SlotChanged { slot } => *slot,
    }
}

/// What is in a slot is also in the slots that show it further in, and so is
/// what a slot shows if there is nothing for it.
fn slots_further_in(doc: &Document, changes: &[StyleChange]) -> Vec<StyleChange> {
    let mut out = Vec::new();
    for c in changes {
        let slot = match c {
            StyleChange::SlotChanged { slot } => Some(*slot),
            StyleChange::Inserted { node } if doc.is_alive(*node) => doc.parent(*node),
            StyleChange::Removed { parent, .. } => Some(*parent),
            _ => None,
        };
        let Some(slot) = slot.filter(|s| doc.is_alive(*s) && doc.is_slot(*s)) else {
            continue;
        };
        let inner = |s: &NodeId| doc.assigned_slot(*s);
        let all = std::iter::successors(inner(&slot), inner).take(MAX_CONTEXTS as usize);
        out.extend(all.map(|slot| StyleChange::SlotChanged { slot }));
    }
    out
}

/// Like [`mark_changes`] for a document with shadow trees: the changes in
/// each tree are looked at with the rules of that tree, then come those that
/// matter in others.
fn mark_in_all_trees(
    doc: &Document,
    engine: &mut Engine,
    marks: &mut Marks,
    root: NodeId,
    changes: &[StyleChange],
) -> bool {
    let Engine {
        rules,
        deps,
        atoms,
        shadows: Some(shadows),
        ..
    } = engine
    else {
        return true;
    };
    shadows.caches(atoms);
    let more = slots_further_in(doc, changes);
    let changes = || changes.iter().chain(&more);
    // By the top of the tree.
    let mut trees: Vec<(NodeId, Vec<&StyleChange>)> = Vec::new();
    let mut at: HashMap<NodeId, Option<usize>> = HashMap::new();
    for c in changes() {
        let place = place_of(c);
        if !doc.is_alive(place) {
            continue;
        }
        let top = doc.root_node(place);
        let i = *at.entry(top).or_insert_with(|| {
            doc.is_connected(top).then(|| {
                trees.push((top, Vec::new()));
                trees.len() - 1
            })
        });
        if let Some(i) = i {
            trees[i].1.push(c);
        }
    }

    for (top, changes) in &trees {
        let top = *top;
        let mut other = OtherTrees::default();
        if top == doc.root() {
            let mut inv = Invalidator::new(doc, rules, deps, atoms, marks, root);
            if !mark_in_tree(&mut inv, changes, |_| true) {
                return false;
            }
            other = inv.finish();
        } else {
            let (ua, ua_deps) = (&shadows.ua, &shadows.ua_deps);
            let mut inv = Invalidator::new(doc, ua, ua_deps, &mut atoms.inner[0], marks, top);
            mark_in_tree(&mut inv, changes, |_| true);
            inv.finish();
            if let Some((i, s)) = shadows.scope(top) {
                let atoms = &mut atoms.inner[i + 1];
                let mut inv = Invalidator::new(doc, &s.rules, &s.deps, atoms, marks, top);
                if !mark_in_tree(&mut inv, changes, |_| true) {
                    return false;
                }
                other = inv.finish();
            }
        }
        mark_elsewhere(doc, shadows, marks, top, other);

        for c in changes {
            let node = place_of(c);
            match c {
                StyleChange::ShadowAttached { .. } => {
                    marks.mark(doc, node);
                    marks.fresh.set(node.index());
                }
                StyleChange::SlotChanged { .. } => {
                    // Also what is shown further in, which more slots can
                    // style now.
                    let mut slots = vec![node];
                    while let Some(slot) = slots.pop() {
                        for n in doc.flat_children(slot).filter(|n| doc.is_element(*n)) {
                            marks.mark(doc, n);
                            if doc.is_slot(n) {
                                slots.push(n);
                            }
                        }
                    }
                }
                _ => {}
            }
            if !doc.is_element(node) {
                continue;
            }
            if let StyleChange::State { changed, .. } = c {
                if top != doc.root() && doc.part_names(node).next().is_some() {
                    marks.mark(doc, node);
                }
                let mut shown = node;
                for _ in 0..MAX_CONTEXTS {
                    let Some(slot) = doc.assigned_slot(shown) else {
                        break;
                    };
                    let root = doc.parent(shown).and_then(|h| doc.shadow_root(h));
                    let scope = root.and_then(|r| shadows.scope(r));
                    if scope.is_some_and(|(_, s)| s.slotted_states.meets(*changed)) {
                        marks.mark(doc, node);
                    }
                    shown = slot;
                }
            }
            // The host of a shadow tree.
            let Some(own) = doc.shadow_root(node) else {
                continue;
            };
            if matches!(c, StyleChange::Attribute { name, .. } if &**name == "exportparts") {
                mark_parts_in(doc, marks, own);
            }
            let Some((i, s)) = shadows.scope(own) else {
                continue;
            };
            if s.host_deps.is_empty() {
                continue;
            }
            let atoms = &mut atoms.inner[i + 1];
            let mut inv = Invalidator::new(doc, &s.rules, &s.host_deps, atoms, marks, own);
            inv.host = Some((node, own));
            match c {
                StyleChange::Attribute { name, old, .. } => {
                    inv.attribute(node, name, old.as_deref())
                }
                StyleChange::State { changed, .. } => inv.state(node, *changed),
                StyleChange::Defined { .. } => inv.defined(node),
                _ => {}
            }
            let other = inv.finish();
            mark_elsewhere(doc, shadows, marks, own, other);
        }
    }

    // What depends on more than the host itself.
    for (slot, s) in shadows.scopes.iter().enumerate() {
        let Some(s) = s.as_ref() else { continue };
        if s.loose.is_empty() && s.slotted_loose.is_empty() && s.inside.is_empty() {
            continue;
        }
        for (top, changes) in &trees {
            let hits = |loose: &Loose| -> Vec<NodeId> {
                let hits = changes.iter().filter(|c| loose.is_hit(doc, &s.rules, c));
                hits.map(|c| place_of(c)).collect()
            };
            let (around, slotted) = (hits(&s.loose), hits(&s.slotted_loose));
            if !s.inside.is_empty() && shadows.scope(*top).is_some_and(|(i, _)| i == slot) {
                let mut all = changes.iter();
                if all.any(|c| s.inside.is_hit(doc, &s.rules, c)) {
                    mark_instance(doc, shadows, marks, *top, false);
                }
            }
            if around.is_empty() && slotted.is_empty() {
                continue;
            }
            let up = |n: &NodeId| doc.parent(*n).or_else(|| doc.shadow_host(*n));
            let above = slotted
                .iter()
                .flat_map(|n| std::iter::successors(Some(*n), up));
            let above: HashSet<NodeId> = above.collect();
            let beside = !around.is_empty() && s.loose.structure;
            let of_scope = shadows.roots.iter().filter(|r| r.slot as usize == slot);
            for root in of_scope.filter_map(|r| NodeId::from_index(r.root as usize)) {
                let host = doc.is_alive(root).then(|| doc.shadow_host(root)).flatten();
                let Some(host) = host else { continue };
                if above.contains(&host)
                    || std::iter::successors(Some(host), up)
                        .any(|n| around.contains(&n) || slotted.contains(&n) || beside && n == *top)
                {
                    mark_instance(doc, shadows, marks, root, false);
                }
            }
        }
    }
    true
}

/// Marks what a rule of the tree below `top` can match in other trees.
fn mark_elsewhere(
    doc: &Document,
    shadows: &Shadows,
    marks: &mut Marks,
    top: NodeId,
    other: OtherTrees,
) {
    if other.slotted {
        let mut hosts: Vec<NodeId> = doc.shadow_host(top).into_iter().collect();
        while let Some(n) = hosts.pop() {
            // The nodes in its slots, and what is in those that are slots.
            let nodes: Vec<NodeId> = match doc.shadow_root(n) == Some(top) {
                true => doc
                    .children(n)
                    .filter(|c| doc.assigned_slot(*c).is_some())
                    .collect(),
                false => doc.assigned_nodes(n).to_vec(),
            };
            for n in nodes.into_iter().filter(|n| doc.is_element(*n)) {
                marks.mark(doc, n);
                if doc.is_slot(n) {
                    hosts.push(n);
                }
            }
        }
    }
    if other.parts {
        if shadows
            .scope(top)
            .is_some_and(|(_, s)| !s.own_parts.is_empty())
        {
            mark_parts_in(doc, marks, top);
        }
        for r in shadows.roots.iter() {
            let root = NodeId::from_index(r.root as usize).filter(|r| doc.is_alive(*r));
            let host = root.and_then(|r| doc.shadow_host(r));
            if let (Some(root), Some(host)) = (root, host) {
                if doc.root_node(host) == top {
                    mark_parts_in(doc, marks, root);
                }
            }
        }
    }
}

/// Marks the parts in a shadow tree and those that hosts in it export.
fn mark_parts_in(doc: &Document, marks: &mut Marks, root: NodeId) {
    let mut todo = vec![root];
    while let Some(root) = todo.pop() {
        for n in doc.descendants(root).filter(|n| doc.is_element(*n)) {
            if doc.part_names(n).next().is_some() {
                marks.mark(doc, n);
            }
            if let Some(inner) = doc.shadow_root(n) {
                if doc.exported_parts(n).next().is_some() {
                    todo.push(inner);
                }
            }
        }
    }
}

/// Marks everything that the rules of a shadow tree can match.
fn mark_instance(
    doc: &Document,
    shadows: &Shadows,
    marks: &mut Marks,
    root: NodeId,
    had_parts: bool,
) {
    if !doc.is_alive(root) || !doc.is_connected(root) {
        return;
    }
    let Some(host) = doc.shadow_host(root) else {
        return;
    };
    marks.mark(doc, host);
    for n in doc.descendants(root).filter(|n| doc.is_element(*n)) {
        marks.mark(doc, n);
    }
    let has_parts = shadows
        .scope(root)
        .is_some_and(|(_, s)| !s.parts.is_empty() || !s.own_parts.is_empty());
    let other = OtherTrees {
        slotted: true,
        parts: had_parts || has_parts,
    };
    mark_elsewhere(doc, shadows, marks, root, other);
}

/// The shadow roots that have another scope than before, with the position of
/// that.
fn different_scopes(old: &Roots, new: &Roots) -> Vec<(NodeId, u32)> {
    let mut old = old.iter().peekable();
    let mut out = Vec::new();
    for n in new.iter() {
        while old.next_if(|o| o.root < n.root).is_some() {}
        let was = old.next_if(|o| o.root == n.root);
        if was.is_none_or(|w| w.serial != n.serial) {
            let slot = was.map_or(NO_SCOPE, |w| w.slot);
            out.extend(NodeId::from_index(n.root as usize).map(|r| (r, slot)));
        }
    }
    out
}

/// Brings the set of custom elements that are not defined up to date.
fn update_undefined(
    doc: &Document,
    cx: &StyleContext,
    changes: &[StyleChange],
    all: &mut HashSet<NodeId>,
) {
    for c in changes {
        match c {
            StyleChange::Removed { nodes, .. } => all.retain(|n| !nodes.contains(n)),
            StyleChange::Defined { node } => {
                all.remove(node);
            }
            _ => {}
        }
    }
    for c in changes {
        match c {
            StyleChange::Inserted { node }
            | StyleChange::Defined { node }
            | StyleChange::ShadowAttached { host: node }
                if doc.is_alive(*node) =>
            {
                find_undefined(doc, cx, *node, all)
            }
            _ => {}
        }
    }
}

/// Whether a node is in the flat tree of the document. A slot that shows it
/// need not be, as it can be in another that shows something else. What is
/// found out about the nodes above is kept.
fn is_shown(doc: &Document, node: NodeId, known: &mut HashMap<NodeId, bool>) -> bool {
    let mut path = Vec::new();
    let mut at = node;
    let shown = loop {
        if at == doc.root() {
            break true;
        }
        if let Some(&s) = known.get(&at) {
            break s;
        }
        path.push(at);
        match doc.flat_parent(at) {
            Some(p) => at = p,
            None => break false,
        }
    };
    known.extend(path.into_iter().map(|n| (n, shown)));
    shown
}

impl StyleMap {
    /// Forgets the styles of elements that are not in the flat tree any more
    /// because of slots: children of a host without one, and those of a slot
    /// that shows others.
    fn forget_unslotted(&mut self, doc: &Document, changes: &[StyleChange]) {
        let mut parents: HashSet<NodeId> = HashSet::new();
        for c in changes {
            let node = place_of(c);
            if !doc.is_alive(node) {
                continue;
            }
            let host = || doc.shadow_host(doc.containing_shadow_root(node)?);
            match c {
                StyleChange::ShadowAttached { .. } => {
                    parents.insert(node);
                }
                StyleChange::SlotChanged { .. } => {
                    parents.insert(node);
                    parents.extend(host());
                }
                // It may have had a slot in it.
                StyleChange::Removed { .. } => parents.extend(host()),
                _ => {}
            }
        }
        if parents.is_empty() {
            return;
        }
        self.containers.moved();
        let mut shown = HashMap::new();
        let mut pseudo = Vec::new();
        for c in parents.into_iter().flat_map(|p| doc.children(p)) {
            if self.style_index(c).is_none() || is_shown(doc, c, &mut shown) {
                continue;
            }
            for n in std::iter::once(c).chain(doc.flat_descendants(c)) {
                self.clear(n.index(), &mut pseudo);
                self.containers.forget(n);
            }
        }
        self.update_pseudo(pseudo);
    }
}
