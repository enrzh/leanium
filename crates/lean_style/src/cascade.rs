//! The cascade: from matched declaration blocks to a computed style.

use std::cell::Cell;
use std::rc::Rc;

use crate::attr::{self, Attributes};
use crate::color::Exact;
use crate::containers::{Question, UNITS};
use crate::declarations::{Block, Custom, Decl, Late, Wide};
use crate::engine::Styler;
use crate::map::NONE;
use crate::parse::Blanks;
use crate::parse::{font_units, is_monospace, line_of, Cx};
use crate::properties::*;
use crate::rules::{Origin, PageMap, PageSet};
use crate::scope::OWN_CONTEXT;
use crate::shorthands::{parse_property, Flow, Property, Shorthand};
use crate::values::*;
use crate::vars::{self, Asked, CustomProperties, CustomValue, Names, Ties, Typing, Values};
use PropertyId as P;

/// A block that applies to the element.
#[derive(Clone, Copy)]
struct Matched<'s> {
    origin: Origin,
    /// Which tree it is from, see [`crate::scope`]; larger is further out.
    context: u32,
    layer: u32,
    block: &'s Block,
}

/// Those with important declarations, the strongest last.
fn by_importance<'s>(matched: &[Matched<'s>]) -> Vec<Matched<'s>> {
    let mut important: Vec<Matched> = matched
        .iter()
        .filter(|m| !m.block.important().is_empty())
        .copied()
        .collect();
    // Importance reverses the order of origins, contexts and layers.
    important.sort_by_key(|m| {
        (
            // Only transitions have important ones there, and nothing is above them.
            m.context == u32::MAX,
            m.origin == Origin::UserAgent,
            u32::MAX - m.context,
            m.origin == Origin::Inline,
            u32::MAX - m.layer,
        )
    });
    important
}

impl Matched<'_> {
    /// Orders cascade layers, for normal declarations.
    fn layer_order(&self) -> (bool, bool, u32, bool, u32) {
        (
            self.origin != Origin::UserAgent,
            self.origin != Origin::Hint,
            self.context,
            self.origin == Origin::Inline,
            self.layer,
        )
    }
}

/// What the cascade makes of matched blocks.
pub(crate) struct Computed {
    pub style: ComputedStyle,
    /// Properties that do not inherit by themselves and were taken from the
    /// parent.
    pub explicit: IdSet,
    /// A length refers to the viewport.
    pub sees_viewport: bool,
    /// What was asked about the containers around it.
    pub asks: Vec<Question>,
    /// The custom properties that were declared or looked at.
    pub names: Names,
    /// Rules of `@starting-style` were left out.
    pub starting: bool,
    /// For [`With::Block`]: the properties that have their value from it.
    pub own: Vec<PropertyId>,
}

/// What to compute a style with besides the rules that apply.
#[derive(Clone, Copy)]
pub(crate) enum With<'a> {
    Nothing,
    /// Track properties supplied by highlight rules.
    Highlight,
    /// Those of `@starting-style`.
    Starting,
    /// Declarations of an animation: above all normal ones, below the
    /// important ones.
    Block(&'a Block),
}

impl Styler {
    /// Computes a style from the parent's style and the numbers of blocks;
    /// each may be `NONE`.
    pub(crate) fn compute(
        &self,
        [parent, _, hint, inline]: [u32; 4],
        list: &[u32],
        with: With,
    ) -> Computed {
        vars::refill();
        let (inline, attributes) = self.with_attributes(inline);
        if let Some(a) = attributes {
            a.restart();
        }
        let is_root = parent == NONE;
        let parent_style = match is_root {
            true => &self.initial,
            false => &*self.styles[parent as usize],
        };
        let get = |i: u32, context: u32| {
            let (origin, layer, block) = &self.blocks[i as usize];
            Matched {
                origin: *origin,
                context,
                layer: *layer,
                block,
            }
        };
        let mut matched: Vec<Matched> = Vec::with_capacity(list.len() + 2);
        // The last context so far, and that of the element's own tree.
        let (mut context, mut own) = (0, None);
        for &i in list {
            if i >= OWN_CONTEXT {
                if own == Some(context) && inline != NONE {
                    matched.push(get(inline, context));
                }
                context += 1;
                if i == OWN_CONTEXT {
                    own = Some(context);
                }
            } else {
                matched.push(get(i, context));
            }
        }
        if inline != NONE && own.is_none_or(|own| own == context) {
            matched.push(get(inline, context));
        }
        if hint != NONE {
            let at = matched.partition_point(|m| m.origin == Origin::UserAgent);
            matched.insert(at, get(hint, 0));
        }
        let extra = match with {
            With::Block(block) => Some(block),
            _ => None,
        };
        matched.extend(extra.map(|block| Matched {
            origin: Origin::Inline,
            context: u32::MAX,
            layer: u32::MAX,
            block,
        }));
        let mut starting = false;
        let explicit = Cell::new(IdSet::default());
        let mut asks = Vec::new();
        let mut names = Names::default();
        matched.retain(|m| match &m.block.query {
            _ if m.block.starting && !matches!(with, With::Starting) => {
                starting = true;
                false
            }
            None => true,
            Some(q) => {
                self.questions.list(q, &mut asks);
                q.names(&mut |n| names.add(n));
                !is_root && q.matches(parent_style, &self.containers, &self.questions)
            }
        });

        // How text runs decides which sides logical properties set. It nearly
        // always is as in the parent, so try that first.
        let guess = Flow {
            mode: parent_style.text.writing_mode,
            direction: parent_style.text.direction,
        };
        let mut cascade = Cascade::new(self, &matched, guess, extra.is_some(), attributes);
        let turns = |id: P| cascade.winner(id).is_some();
        if turns(P::WritingMode) || cascade.has_flow && turns(P::Direction) {
            let vars = match cascade.has_types() {
                false => cascade.variables(parent_style),
                true => {
                    let cx = Resolver::new(&cascade, parent_style, &None, is_root).values;
                    let none = PageSet::default();
                    cascade.typed(parent_style, &cx, is_root, &none).0
                }
            };
            let mut resolver = Resolver::new(&cascade, parent_style, &vars, is_root);
            let own = Flow {
                direction: match resolver.settle(P::Direction) {
                    None | Some(Settled::Inherit) => guess.direction,
                    Some(Settled::Value(Value::Direction(d))) => d,
                    Some(_) => Direction::Ltr,
                },
                mode: match resolver.settle(P::WritingMode) {
                    None | Some(Settled::Inherit) => guess.mode,
                    Some(Settled::Value(Value::WritingMode(m))) => m,
                    Some(_) => WritingMode::HorizontalTb,
                },
            };
            names.add_all(&cascade.names.get());
            if own != guess {
                cascade = Cascade::new(self, &matched, own, extra.is_some(), attributes);
            }
        }
        let typed = cascade.has_types();
        let mut banned = PageSet::default();
        let mut ties = Ties::default();
        let mut style = ComputedStyle {
            text: parent_style.text.clone(),
            custom: match typed {
                false => cascade.variables(parent_style),
                // The font size may refer to some.
                true => {
                    let cx = Resolver::new(&cascade, parent_style, &None, is_root).values;
                    let (set, found) = cascade.typed(parent_style, &cx, is_root, &banned);
                    ties = found;
                    set
                }
            },
            ..self.initial.clone()
        };
        if let Some((_, Decl::Late(_, l))) = cascade.winner(P::FontSize).filter(|_| typed) {
            let r = Resolver::new(&cascade, parent_style, &style.custom, is_root);
            banned = ties.cycle(&l.text, false, &mut Known::new(&r));
        }

        // The family decides which default size keywords refer to, and the
        // size must be known before other relative lengths.
        let mut font = Resolver::new(&cascade, parent_style, &style.custom, is_root);
        // For the font, a line is one of the parent.
        font.own_line = true;
        font.explicit = Some(&explicit);
        font.apply(P::FontFamily, &mut style);
        let mono = is_monospace(&style.text.font_family);
        let parent_text = &*parent_style.text;
        let parent_mono = is_monospace(&parent_text.font_family);
        const MONO: f32 = 13.0 / 16.0;
        let mut inherited = parent_text.font_size;
        if parent_text.size_from_keyword && mono != parent_mono {
            inherited *= if mono { MONO } else { 1.0 / MONO };
        }
        font.values.em = inherited;
        font.values.medium *= if mono { MONO } else { 1.0 };
        font.late.clear();
        font.values.size_keyword.set(false);
        font.values.size_relative.set(false);
        let (size, keyword) = match font.settle(P::FontSize) {
            _ if !banned.is_empty() => (inherited, parent_text.size_from_keyword),
            None | Some(Settled::Inherit) => (inherited, parent_text.size_from_keyword),
            Some(Settled::Initial) => (font.values.medium, true),
            Some(Settled::Value(Value::FontSize(v))) => {
                let relative = font.values.size_relative.get() && parent_text.size_from_keyword;
                (v, font.values.size_keyword.get() || relative)
            }
            Some(Settled::Value(_)) => (inherited, false),
        };
        style.set(&Value::FontSize(size));
        style.set(&Value::SizeFromKeyword(keyword));

        let mut rest = Resolver::new(&cascade, parent_style, &style.custom, is_root);
        rest.explicit = Some(&explicit);
        rest.values.em = size;
        rest.values.zero = font_units(&style.text.font_family);
        if is_root {
            rest.values.rem = size;
        }
        if cascade.winner(P::ColorScheme).is_some() {
            // Colours can depend on it.
            rest.apply(P::ColorScheme, &mut style);
        }
        rest.values.dark = style.fine().color_scheme.used_dark();
        if is_root && rest.values.dark {
            rest.values.current = Rgba::rgb(255, 255, 255);
            style.set(&Value::Color(rest.values.current));
        }
        if typed {
            let cx = &rest.values;
            let (mut set, ties) = cascade.typed(parent_style, cx, is_root, &banned);
            if cx.uses_line.get() {
                // Now that is needed too, and it may refer to some itself.
                if let Some((_, Decl::Late(_, l))) = cascade.winner(P::LineHeight) {
                    let r = Resolver::new(&cascade, parent_style, &set, is_root);
                    let more = ties.cycle(&l.text, true, &mut Known::new(&r));
                    rest.no_line = !more.is_empty();
                    banned.extend(more);
                }
                rest.vars = set;
                rest.find_line();
                set = cascade
                    .typed(parent_style, &rest.values, is_root, &banned)
                    .0;
                rest.late.clear();
            }
            rest.vars = set.clone();
            style.custom = set;
        }
        // Only color itself resolves currentcolor against the parent.
        if cascade.winner(P::Color).is_some() {
            rest.apply(P::Color, &mut style);
        }
        rest.values.current = style.text.color;
        rest.values.uses_current.set(false);
        let mut parts = false;
        for &id in &cascade.touched {
            match id {
                P::LineHeight if rest.no_line => {}
                P::Color | P::ColorScheme | P::FontFamily | P::FontSize | P::SizeFromKeyword => {}
                P::BackgroundPositionX
                | P::BackgroundPositionY
                | P::MaskPositionX
                | P::MaskPositionY
                | P::BaselineShift => parts = true,
                // The `font` shorthand is relative to the parent as a whole.
                _ if cascade.is_font_shorthand(id) => font.apply(id, &mut style),
                _ => rest.apply(id, &mut style),
            }
        }
        if parts {
            // They change what the whole has set.
            rest.apply(P::BackgroundPositionX, &mut style);
            rest.apply(P::BackgroundPositionY, &mut style);
            rest.apply(P::MaskPositionX, &mut style);
            rest.apply(P::MaskPositionY, &mut style);
            rest.apply(P::BaselineShift, &mut style);
        }
        if rest.values.uses_current.get() {
            style.set(&Value::UsesCurrent(true));
        }
        if rest.flow_sides != 0 {
            style.set(&Value::FlowSides(rest.flow_sides));
        }
        if style.rare.appearance == Appearance::None {
            cascade.undress(&mut style);
        }
        cascade.fix_line_widths(&mut style);
        let by_page = |id| cascade.winner(id).is_some_and(|(m, _)| m.origin != Origin::UserAgent);
        if by_page(P::OutlineStyle) || by_page(P::OutlineWidth) {
            style.set(&Value::OwnOutline(true));
        }
        adjust(&mut style, is_root, parent_style);
        let quirky = style.layout.quirky_margins;
        if quirky != 0 {
            // Margins from anywhere else are ordinary ones.
            let own = |id| {
                let w = cascade.winner(id);
                w.is_some_and(|(m, _)| m.origin == Origin::UserAgent)
            };
            let top = if own(P::MarginTop) { 1 } else { 0 };
            let bottom = if own(P::MarginBottom) {
                quirky & 2 | 4
            } else {
                0
            };
            style.set(&Value::QuirkyMargins(top | bottom));
        }
        if font.values.measures.get() || rest.values.measures.get() {
            asks.push(UNITS);
        }
        names.add_all(&cascade.names.get());
        let mut own = Vec::new();
        if matches!(with, With::Highlight) {
            own.extend(
                cascade
                    .touched
                    .iter()
                    .copied()
                    .filter(|&id| cascade.winner(id).is_some()),
            );
        }
        if let Some(extra) = extra {
            let is = |id: &P| {
                let w = cascade.winner(*id);
                w.is_some_and(|(m, _)| std::ptr::eq(m.block, extra))
            };
            own.extend(cascade.touched.iter().copied().filter(is));
            if own.contains(&P::FontRest) {
                own.retain(|id| *id != P::FontRest);
                for id in Shorthand::font_rest() {
                    if !own.contains(id) && cascade.winner(*id).is_none() {
                        own.push(*id);
                    }
                }
            }
        }
        Computed {
            names,
            starting,
            own,
            explicit: explicit.get(),
            sees_viewport: font.values.sees_viewport.get() || rest.values.sees_viewport.get(),
            asks,
            style,
        }
    }
}

/// Whether units of the font are those of the parent for this property, as the
/// font is not known without it.
fn is_of_font(id: PropertyId) -> bool {
    matches!(
        id,
        P::FontWeight
            | P::FontStyle
            | P::FontStretch
            | P::FontSizeAdjust
            | P::FontFeatureSettings
            | P::FontVariationSettings
    )
}

/// See [`Cx::line`].
pub(crate) fn line(s: &ComputedStyle) -> f32 {
    line_of(s.text.line_height, s.text.font_size)
}

const PROPERTY_COUNT: usize = PropertyId::ALL.len();

/// The winning declarations for one element.
struct Cascade<'s> {
    styler: &'s Styler,
    matched: Vec<Matched<'s>>,
    /// What logical properties are resolved with.
    flow: Flow,
    /// There is a logical property.
    has_flow: bool,
    /// Some custom properties depend on more than the others.
    own: bool,
    /// By property: which match won, and its declaration.
    /// The position in `won` and `touched` plus one; 0 is none.
    winners: [u16; PROPERTY_COUNT],
    won: Vec<(Matched<'s>, &'s Decl)>,
    touched: Vec<PropertyId>,
    /// Declarations with custom properties among them, weakest first.
    custom: Vec<(Matched<'s>, &'s [Decl])>,
    /// See [`Computed::names`].
    names: Cell<Names>,
    /// There is a block that will not stay where it is.
    fresh: bool,
    /// Those that `attr()` asks for.
    attributes: Option<&'s Rc<Attributes>>,
}

/// The property a declaration sets, and whether it depended on the flow.
fn decl_id(d: &Decl, flow: Flow) -> Option<(PropertyId, bool)> {
    let (id, logical) = match d {
        Decl::Value(v) => return Some((v.id(), false)),
        Decl::Logical(v) => (v.id(), true),
        Decl::Wide(id, _, logical) => (*id, *logical),
        Decl::Late(id, late) => (*id, late.logical),
        Decl::Custom(_) => return None,
    };
    let id = if logical { flow.physical(id) } else { id };
    Some((id, logical))
}

/// Room for the properties of most elements.
const SOME: usize = 32;

impl<'s> Cascade<'s> {
    fn winner(&self, id: PropertyId) -> Option<(Matched<'s>, &'s Decl)> {
        let at = self.winners[id as usize] as usize;
        self.won.get(at.wrapping_sub(1)).copied()
    }

    fn new(
        styler: &'s Styler,
        matched: &[Matched<'s>],
        flow: Flow,
        fresh: bool,
        attributes: Option<&'s Rc<Attributes>>,
    ) -> Self {
        let mut c = Cascade {
            styler,
            matched: matched.to_vec(),
            flow,
            has_flow: false,
            own: false,
            winners: [0; PROPERTY_COUNT],
            won: Vec::with_capacity(SOME),
            touched: Vec::with_capacity(SOME),
            custom: Vec::new(),
            names: Cell::default(),
            fresh,
            attributes,
        };
        for m in matched {
            c.take(m, m.block.normal());
        }
        for m in &by_importance(matched) {
            c.take(m, m.block.important());
        }
        c
    }

    fn take(&mut self, m: &Matched<'s>, decls: &'s [Decl]) {
        let mut custom = false;
        for d in decls {
            match decl_id(d, self.flow) {
                Some((id, logical)) => {
                    self.has_flow |= logical;
                    if matches!(
                        id,
                        P::FontRest | P::BackgroundPosition | P::MaskPosition | P::VerticalAlign
                    ) {
                        let covered: &[P] = match id {
                            P::FontRest => Shorthand::font_rest(),
                            P::VerticalAlign => &[P::BaselineShift],
                            P::MaskPosition => &[P::MaskPositionX, P::MaskPositionY],
                            _ => &[P::BackgroundPositionX, P::BackgroundPositionY],
                        };
                        // Those that were set before lose; the others follow
                        // from this one.
                        for id in covered {
                            let at = self.winners[*id as usize] as usize;
                            if let Some(w) = self.won.get_mut(at.wrapping_sub(1)) {
                                *w = (*m, d);
                            }
                        }
                    }
                    let at = &mut self.winners[id as usize];
                    match self.won.get_mut((*at as usize).wrapping_sub(1)) {
                        Some(w) => *w = (*m, d),
                        None => {
                            self.won.push((*m, d));
                            self.touched.push(id);
                            *at = self.won.len() as u16;
                        }
                    }
                }
                None => {
                    custom = true;
                    self.own |= matches!(d, Decl::Custom(c) if matches!(c.1, CustomValue::Own(_)));
                }
            }
        }
        if custom {
            self.custom.push((*m, decls));
        }
    }

    /// The element's custom properties.
    fn variables(&self, parent: &ComputedStyle) -> Option<Rc<CustomProperties>> {
        if self.custom.is_empty() {
            CustomProperties::inherited(parent.custom.as_ref()).cloned()
        } else {
            // Many elements have the same rules for them, and little else in
            // common.
            let inherited = parent.custom.as_ref();
            let from = self.custom.iter().map(|d| d.1.as_ptr() as usize);
            let key: Box<[usize]> =
                std::iter::once(inherited.map_or(0, |c| Rc::as_ptr(c) as usize))
                    .chain(from)
                    .collect();
            let mut known = self.styler.variables.borrow_mut();
            if self.fresh {
                known.remove(&key);
            }
            let (_, set, names) = known.entry(key.clone()).or_insert_with(|| {
                let mut names = Names::default();
                let registry = &self.styler.registry;
                let set = vars::resolve(
                    inherited,
                    &self.declared(),
                    registry,
                    &mut names,
                    None,
                    &self.styler.kept,
                );
                (inherited.cloned(), set, names)
            });
            let mut all = self.names.get();
            all.add_all(names);
            self.names.set(all);
            let set = set.clone();
            if self.fresh {
                known.remove(&key);
            }
            set
        }
    }

    /// Whether one of the element's custom properties is registered with a
    /// type, or depends on the element in another way.
    fn has_types(&self) -> bool {
        if self.own {
            return true;
        }
        let registry = &self.styler.registry;
        let mut all = self.custom.iter().flat_map(|d| d.1.iter());
        !self.custom.is_empty()
            && all.any(|d| matches!(d, Decl::Custom(c) if registry.typed(&c.0).is_some()))
    }

    /// The same for one where [`has_types`](Self::has_types) says so. The
    /// values depend on more than the declarations then.
    fn typed(
        &self,
        parent: &ComputedStyle,
        cx: &Cx,
        is_root: bool,
        banned: &PageSet<Rc<str>>,
    ) -> (Option<Rc<CustomProperties>>, Ties) {
        let declared = self.declared();
        let mut names = self.names.get();
        let mut typing = Typing {
            cx,
            styler: self.styler,
            attributes: self.attributes,
            is_root,
            banned,
            ties: Ties::default(),
        };
        let registry = &self.styler.registry;
        let inherited = parent.custom.as_ref();
        let set = vars::resolve(
            inherited,
            &declared,
            registry,
            &mut names,
            Some(&mut typing),
            &self.styler.kept,
        );
        self.names.set(names);
        (set, typing.ties)
    }

    /// The custom properties that are declared, by name.
    fn declared(&self) -> PageMap<&'s str, &'s Custom> {
        let mut declared = PageMap::default();
        let mut back = false;
        for d in self.custom.iter().flat_map(|d| d.1.iter()) {
            if let Decl::Custom(c) = d {
                back |= matches!(c.1, CustomValue::Back(_));
                declared.insert(&*c.0, &**c);
            }
        }
        if back {
            declared.retain(|name, c| match c.1 {
                CustomValue::Back(_) => {
                    let below = self.below(name);
                    below.inspect(|b| *c = b).is_some()
                }
                _ => true,
            });
        }
        declared
    }

    /// The declaration that a custom property goes back to.
    fn below(&self, name: &str) -> Option<&'s Custom> {
        let find = |decls: &'s [Decl]| {
            decls.iter().rev().find_map(|d| match d {
                Decl::Custom(c) if *c.0 == *name => Some(&**c),
                _ => None,
            })
        };
        let mut all = self.custom.iter().rev();
        let (mut own, mut found) = all.find_map(|(m, d)| Some((m, find(d)?)))?;
        // Each round moves to a weaker one.
        while let CustomValue::Back(wide) = found.1 {
            (own, found) = all.find_map(|(m, d)| {
                let is_normal = std::ptr::eq(m.block.normal(), *d);
                let fits = match wide {
                    Wide::RevertRule => !std::ptr::eq(m.block, own.block),
                    Wide::RevertLayer => is_normal && m.layer_order() < own.layer_order(),
                    _ => is_normal && m.origin == Origin::UserAgent,
                };
                Some((m, find(d).filter(|_| fits)?))
            })?;
        }
        Some(found)
    }

    /// The next weaker declaration, important or not, in another rule.
    fn rollback_rule(
        &self,
        id: PropertyId,
        from: &Matched,
        decl: &Decl,
    ) -> Option<(Matched<'s>, &'s Decl)> {
        let is_it = |d: &Decl| std::ptr::eq(d, decl);
        let place = self
            .matched
            .iter()
            .position(|m| std::ptr::eq(m.block, from.block));
        if !from.block.important().iter().any(is_it) {
            let weaker = self.matched.get(..place?)?;
            return self.last_of(weaker.iter().rev(), id, Block::normal);
        }
        let important = by_importance(&self.matched);
        let own = important
            .iter()
            .position(|m| std::ptr::eq(m.block, from.block))?;
        let weaker = important.get(..own)?.iter().rev();
        self.last_of(weaker, id, Block::important).or_else(|| {
            let others = self.matched.iter().rev();
            let others = others.filter(|m| !std::ptr::eq(m.block, from.block));
            self.last_of(others, id, Block::normal)
        })
    }

    /// The strongest normal declaration among weaker matches.
    fn rollback(
        &self,
        id: PropertyId,
        keep: impl Fn(&Matched) -> bool,
    ) -> Option<(Matched<'s>, &'s Decl)> {
        let weaker = self.matched.iter().rev().filter(|m| keep(m));
        self.last_of(weaker, id, Block::normal)
    }

    /// The first of these matches that says something, and its last word.
    fn last_of<'m>(
        &self,
        mut matches: impl Iterator<Item = &'m Matched<'s>>,
        id: PropertyId,
        part: fn(&Block) -> &[Decl],
    ) -> Option<(Matched<'s>, &'s Decl)>
    where
        's: 'm,
    {
        matches.find_map(|m| {
            let mut decls = part(m.block).iter().rev();
            let whole = match Shorthand::font_rest().contains(&id) {
                true => Some(P::FontRest),
                false => id.whole(),
            };
            let is_it = |d: &&Decl| {
                let own = decl_id(d, self.flow).map(|d| d.0);
                own == Some(id) || whole.is_some() && own == whole
            };
            let d = decls.find(is_it)?;
            Some((*m, d))
        })
    }

    fn is_font_shorthand(&self, id: PropertyId) -> bool {
        matches!(self.winner(id),
            Some((_, Decl::Late(_, l))) if l.property == Property::Short(Shorthand::Font)
                || is_of_font(id))
    }

    /// The size and the border of a check box are part of its look. When the
    /// page takes that away, they go too, but for those that it has set.
    fn undress(&self, s: &mut ComputedStyle) {
        let ours = |m: &Matched| m.origin == Origin::UserAgent;
        if self.winner(P::Appearance).is_none_or(|(m, _)| ours(&m)) {
            return;
        }
        // Nothing else has this width from the browser's own sheet.
        const LOOK: Value = Value::Width(Size::Length(LengthPercentage::Px(13.0)));
        if !matches!(self.rollback(P::Width, ours), Some((_, Decl::Value(v))) if *v == LOOK) {
            return;
        }
        for (id, value) in [
            (P::Width, Value::Width(Size::Auto)),
            (P::Height, Value::Height(Size::Auto)),
            (P::BorderTopStyle, Value::BorderTopStyle(BorderStyle::None)),
            (P::BorderRightStyle, Value::BorderRightStyle(BorderStyle::None)),
            (P::BorderBottomStyle, Value::BorderBottomStyle(BorderStyle::None)),
            (P::BorderLeftStyle, Value::BorderLeftStyle(BorderStyle::None)),
        ] {
            if self.winner(id).is_some_and(|(m, _)| ours(&m)) {
                s.set(&value);
            }
        }
    }

    /// Line widths are 0 without a line. The initial width is `medium`, but
    /// the groups store the used 0, so a line without a width gets it here.
    fn fix_line_widths(&self, s: &mut ComputedStyle) {
        let v = &*s.visual;
        let sides = [
            (P::BorderTopWidth, v.border_top_width, v.border_top_style),
            (
                P::BorderRightWidth,
                v.border_right_width,
                v.border_right_style,
            ),
            (
                P::BorderBottomWidth,
                v.border_bottom_width,
                v.border_bottom_style,
            ),
            (P::BorderLeftWidth, v.border_left_width, v.border_left_style),
            (P::OutlineWidth, s.rare.outline_width, s.rare.outline_style),
            (
                P::ColumnRuleWidth,
                s.rare.column_rule_width,
                s.rare.column_rule_style,
            ),
        ];
        for (id, width, line) in sides {
            let unset = match self.winner(id) {
                None => true,
                Some((_, Decl::Wide(_, w, _))) => *w != Wide::Inherit,
                _ => false,
            };
            let used = match line {
                BorderStyle::None | BorderStyle::Hidden => 0.0,
                _ if unset && width == 0.0 => 3.0,
                _ => whole_pixels(width, self.styler.pixel_ratio),
            };
            if used != width {
                s.set(&match id {
                    P::BorderTopWidth => Value::BorderTopWidth(used),
                    P::BorderRightWidth => Value::BorderRightWidth(used),
                    P::BorderBottomWidth => Value::BorderBottomWidth(used),
                    P::BorderLeftWidth => Value::BorderLeftWidth(used),
                    P::ColumnRuleWidth => Value::ColumnRuleWidth(used),
                    _ => Value::OutlineWidth(used),
                });
            }
        }
    }
}

/// The width of a line in whole device pixels, but at least one.
pub(crate) fn whole_pixels(width: f32, pixel_ratio: f32) -> f32 {
    match width > 0.0 {
        true => (width * pixel_ratio + 1e-3).floor().max(1.0) / pixel_ratio,
        false => width,
    }
}

enum Settled {
    Value(Value),
    Inherit,
    Initial,
}

/// Colours that change through Oklab, if there are any in a declaration.
type Modern = Option<Rc<[Exact]>>;

/// The outcome of parsing a [`Late`] declaration for this element.
enum LateResult {
    Values(Vec<Value>),
    Wide(Wide),
    Invalid,
}

/// Turns winning declarations into values in one length context.
struct Resolver<'c, 's> {
    cascade: &'c Cascade<'s>,
    parent: &'c ComputedStyle,
    vars: Option<Rc<CustomProperties>>,
    values: Cx<'c>,
    /// Results by declaration, since a shorthand is asked once per longhand.
    late: Vec<(*const Late, LateResult, Modern)>,
    /// Gets the properties that do not inherit by themselves and do here.
    explicit: Option<&'c Cell<IdSet>>,
    /// What [`settle`](Self::settle) gave last has a colour that changes
    /// through Oklab.
    modern: Modern,
    /// Colours with more than 8 bits are inherited.
    exact: bool,
    /// `values.line` is the line height of the element and not the parent's.
    own_line: bool,
    /// `line-height` refers to itself.
    no_line: bool,
    /// For [`ComputedStyle`]: see `flow_sides` there.
    flow_sides: u8,
}

impl<'c, 's> Resolver<'c, 's> {
    fn new(
        cascade: &'c Cascade<'s>,
        parent: &'c ComputedStyle,
        vars: &Option<Rc<CustomProperties>>,
        is_root: bool,
    ) -> Self {
        let styler = cascade.styler;
        let medium = styler.initial.text.font_size;
        let values = Cx {
            em: parent.text.font_size,
            zero: font_units(&parent.text.font_family),
            rem: if is_root {
                medium
            } else {
                styler.root_font_size
            },
            line: (line(parent), (!is_root).then_some(styler.root_line)),
            viewport: styler.viewport,
            container: styler
                .containers
                .units(parent.text.container, styler.viewport),
            medium,
            dark: styler.dark,
            pixel_ratio: styler.pixel_ratio,
            body_color: styler.body_color,
            vertical: cascade.flow.mode != WritingMode::HorizontalTb,
            siblings: Some(cascade.attributes.map_or((1, 1), |a| a.siblings())),
            ..Cx::probe(&styler.attr_env, &parent.text)
        };
        Resolver {
            cascade,
            parent,
            vars: vars.clone(),
            values,
            late: Vec::new(),
            explicit: None,
            modern: None,
            exact: !parent.fine().exact_text.is_empty(),
            own_line: false,
            no_line: false,
            flow_sides: 0,
        }
    }

    /// Finds out about the line height of the element, for units of it.
    fn find_line(&mut self) {
        self.own_line = true;
        let settled = match self.no_line {
            true => None,
            false => self.settle(P::LineHeight),
        };
        let height = match settled {
            None | Some(Settled::Inherit) => self.parent.text.line_height,
            Some(Settled::Value(Value::LineHeight(v))) => v,
            Some(_) => LineHeight::Normal,
        };
        self.values.line.0 = line_of(height, self.values.em);
    }

    /// What `font` resets, if nothing is declared for it itself.
    fn reset_font(&mut self, style: &mut ComputedStyle) {
        // Inheriting is what happens anyway.
        let resets = !matches!(self.settle(P::FontRest), None | Some(Settled::Inherit));
        if resets && style.text.fine.is_some() {
            for id in Shorthand::font_rest() {
                if self.cascade.winner(*id).is_none() {
                    style.copy(*id, &self.cascade.styler.initial);
                }
            }
        }
    }

    fn apply(&mut self, id: PropertyId, style: &mut ComputedStyle) {
        if id == P::FontRest {
            return self.reset_font(style);
        }
        // Next to all of them; no copy is needed for these. A value may also be
        // the one of a whole that this is a part of.
        if let Some((_, Decl::Value(v))) = self.cascade.winner(id) {
            if v.id() == id {
                if self.exact {
                    crate::color::forget(style, id);
                }
                return style.set(v);
            }
        }
        match self.settle(id) {
            None => {}
            // It is reset by `font`.
            Some(Settled::Value(Value::FontRest(_))) => {
                style.copy(id, &self.cascade.styler.initial)
            }
            // It is a part of this.
            Some(Settled::Value(v)) if id.whole() == Some(v.id()) => {
                let mut from = ComputedStyle::default();
                from.set(&v);
                style.copy(id, &from);
            }
            Some(Settled::Value(v)) => {
                crate::color::forget(style, id);
                style.set(&v);
                let modern = match &self.modern {
                    Some(all) => crate::color::keep(style, &v, all),
                    None => false,
                };
                if let Some(bit) = modern_bit(id).filter(|_| modern) {
                    style.set(&Value::ModernColors(style.rare.modern_colors | bit));
                }
            }
            Some(Settled::Inherit) => {
                if let Some(e) = self.explicit.filter(|_| !id.inherited()) {
                    let mut all = e.get();
                    all.add(id.whole().unwrap_or(id));
                    e.set(all);
                }
                // Color starts inherited, or as the root's initial CanvasText.
                if id != P::Color {
                    style.copy(id, self.parent);
                    crate::color::inherit(style, id, self.parent);
                }
            }
            Some(Settled::Initial) => {
                crate::color::forget(style, id);
                if id == P::Color && self.values.dark {
                    style.set(&Value::Color(Rgba::rgb(255, 255, 255)));
                } else {
                    style.copy(id, &self.cascade.styler.initial)
                }
            }
        }
    }

    /// `float` and `clear` go by the text around: `left` stands for the start
    /// here, wherever that is.
    fn flow_side(&mut self, value: Value) -> Value {
        let (is_start, bits) = match value {
            Value::Float(f) => (f == Float::Left, [1, 2]),
            Value::Clear(c) => (c == Clear::Left, [4, 8]),
            _ => return value,
        };
        self.flow_sides |= bits[usize::from(!is_start)];
        let is_left = is_start == (self.parent.text.direction == Direction::Ltr);
        match (value, is_left) {
            (Value::Float(_), true) => Value::Float(Float::Left),
            (Value::Float(_), false) => Value::Float(Float::Right),
            (_, true) => Value::Clear(Clear::Left),
            (_, false) => Value::Clear(Clear::Right),
        }
    }

    /// The value of a property, or `None` if nothing was declared.
    fn settle(&mut self, id: PropertyId) -> Option<Settled> {
        let unset = if id.inherited() {
            Settled::Inherit
        } else {
            Settled::Initial
        };
        self.modern = None;
        let mut winner = self.cascade.winner(id)?;
        // Each round moves to a strictly weaker match.
        loop {
            let (m, decl) = winner;
            let wide = match decl {
                Decl::Value(v) => return Some(Settled::Value(v.clone())),
                Decl::Logical(v) => {
                    let v = v.clone().moved(id);
                    return Some(Settled::Value(self.flow_side(v)));
                }
                Decl::Wide(_, w, _) => *w,
                Decl::Late(own, late) => match self.parse_late(late) {
                    (LateResult::Values(v), modern) => {
                        let modern = modern.clone();
                        let value = Some(match v.iter().find(|v| v.id() == *own) {
                            Some(v) => Settled::Value(v.clone().moved(id)),
                            None => unset,
                        });
                        self.modern = modern;
                        return value;
                    }
                    (LateResult::Wide(w), _) => *w,
                    (LateResult::Invalid, _) => return Some(unset),
                },
                Decl::Custom(_) => return None,
            };
            let next = match wide {
                Wide::Initial => return Some(Settled::Initial),
                Wide::Inherit => return Some(Settled::Inherit),
                Wide::Unset => return Some(unset),
                Wide::Revert if m.origin == Origin::UserAgent => return Some(unset),
                Wide::Revert => self.cascade.rollback(id, |o| o.origin == Origin::UserAgent),
                Wide::RevertLayer => self
                    .cascade
                    .rollback(id, |o| o.layer_order() < m.layer_order()),
                Wide::RevertRule => self.cascade.rollback_rule(id, &m, decl),
            };
            match next {
                Some(w) => winner = w,
                None => return Some(unset),
            }
        }
    }

    fn parse_late(&mut self, late: &Rc<Late>) -> (&LateResult, &Modern) {
        let key = Rc::as_ptr(late);
        let i = match self.late.iter().position(|l| l.0 == key) {
            Some(i) => i,
            None => {
                let (mut r, mut modern) = self.evaluate(late);
                let is_line = late.property == Property::Long(P::LineHeight);
                if self.values.uses_line.replace(false) && !self.own_line && !is_line {
                    self.find_line();
                    (r, modern) = self.evaluate(late);
                }
                self.late.push((key, r, modern));
                self.late.len() - 1
            }
        };
        let (_, r, modern) = &self.late[i];
        (r, modern)
    }

    /// With whether there is a colour that changes through Oklab.
    fn evaluate(&self, late: &Late) -> (LateResult, Modern) {
        let replaced;
        let mut text = &*late.text;
        if late.has_var {
            let mut values = Known::new(self);
            let text_now = vars::substitute(text, &mut values);
            self.cascade.names.set(values.names);
            match text_now {
                Some(s) if !attr::is_marked(&s) => replaced = s,
                Some(s) if attr::allows(&s) => replaced = attr::strip(&s),
                _ => return (LateResult::Invalid, None),
            }
            text = replaced.css_trim();
            if let Some(w) = Wide::from_keyword(text) {
                return (LateResult::Wide(w), None);
            }
        }
        let cx = Cx {
            env: &late.env,
            dependent: Default::default(),
            ..self.values.with_em(self.values.em)
        };
        let mut values = Vec::new();
        let result = parse_property(late.property, text, &cx, &mut values);
        if cx.uses_current.get() {
            self.values.uses_current.set(true);
        }
        if cx.measures.get() {
            self.values.measures.set(true);
        }
        if cx.uses_line.get() {
            self.values.uses_line.set(true);
        }
        if cx.sees_viewport.get() {
            self.values.sees_viewport.set(true);
        }
        // Remember how a font size was obtained.
        if cx.size_keyword.get() {
            self.values.size_keyword.set(true);
        }
        if cx.size_relative.get() {
            self.values.size_relative.set(true);
        }
        match result {
            Ok(()) => {
                let modern = cx.modern.get().then(|| cx.exact.take().into());
                (LateResult::Values(values), modern)
            }
            Err(_) => (LateResult::Invalid, None),
        }
    }
}

/// The custom properties of an element, for the values of its others.
struct Known<'r, 'c, 's> {
    resolver: &'r Resolver<'c, 's>,
    /// All names that were looked up.
    names: Names,
}

impl<'r, 'c, 's> Known<'r, 'c, 's> {
    fn new(resolver: &'r Resolver<'c, 's>) -> Self {
        Known {
            resolver,
            names: resolver.cascade.names.get(),
        }
    }
}

impl Values for Known<'_, '_, '_> {
    fn var(&mut self, name: &str) -> Option<Rc<str>> {
        self.names.add(name);
        self.resolver.vars.as_ref()?.get(name).cloned()
    }

    fn asked(&self) -> Option<Asked<'_>> {
        Some(Asked {
            cx: &self.resolver.values,
            inherited: self.resolver.parent.custom.as_deref(),
            styler: self.resolver.cascade.styler,
        })
    }

    fn attributes(&self) -> Option<Rc<Attributes>> {
        self.resolver.cascade.attributes.cloned()
    }
}

/// The bit in `modern_colors` of a property with colours.
pub(crate) fn modern_bit(id: PropertyId) -> Option<u16> {
    const IDS: [PropertyId; 13] = [
        P::Color,
        P::BackgroundColor,
        P::BorderTopColor,
        P::BorderRightColor,
        P::BorderBottomColor,
        P::BorderLeftColor,
        P::OutlineColor,
        P::TextDecorationColor,
        P::ColumnRuleColor,
        P::AccentColor,
        P::BoxShadow,
        P::TextShadow,
        P::BackgroundImage,
    ];
    IDS.iter().position(|i| *i == id).map(|i| 1 << i)
}

/// Fixes combinations that CSS computes to something else.
pub(crate) fn adjust(s: &mut ComputedStyle, is_root: bool, parent: &ComputedStyle) {
    // `white-space` stands for how spaces collapse and whether lines wrap.
    let ws = match (s.text.white_space, s.text.text_wrap_mode) {
        (WhiteSpace::Normal, TextWrapMode::Nowrap) => WhiteSpace::Nowrap,
        (WhiteSpace::PreWrap, TextWrapMode::Nowrap) => WhiteSpace::Pre,
        (WhiteSpace::Nowrap, TextWrapMode::Wrap) => WhiteSpace::Normal,
        (WhiteSpace::Pre, TextWrapMode::Wrap) => WhiteSpace::PreWrap,
        (ws, _) => ws,
    };
    if ws != s.text.white_space {
        s.set(&Value::WhiteSpace(ws));
    }
    // Children of an element with `display: contents` count as its parent's.
    let p = &*parent.layout;
    let is_item = !is_root && (p.display.blockifies_children() || p.holds_items);
    if s.layout.display == Display::Contents && is_item {
        s.set(&Value::HoldsItems(true));
    }
    if is_item {
        // These have no effect on flex and grid items.
        s.set(&Value::Float(Float::None));
        s.set(&Value::Clear(Clear::None));
        s.set(&Value::VerticalAlign(VerticalAlign::Baseline));
    }
    if s.layout.overlay {
        // In the top layer.
        if !matches!(s.layout.position, Position::Absolute | Position::Fixed) {
            s.set(&Value::Position(Position::Absolute));
        }
        if s.layout.display == Display::Contents {
            s.set(&Value::Display(Display::Block));
        }
    }
    let l = &*s.layout;
    let out_of_flow = matches!(l.position, Position::Absolute | Position::Fixed);
    if out_of_flow && l.float != Float::None {
        s.set(&Value::Float(Float::None));
    }
    let l = &*s.layout;
    let blockify = is_root || out_of_flow || l.float != Float::None || is_item;
    // A clamped vertical WebKit box lays out lines in block flow. Its
    // inline children must not be blockified as flex items.
    let clamped = || {
        let x = s.extra();
        x.box_orient == BoxOrient::Vertical
            && x.continue_ == Continue::Legacy
            && x.line_clamp.count().is_some()
    };
    let display = match l.display {
        Display::WebkitBox if clamped() => Display::Block,
        Display::WebkitInlineBox if clamped() && blockify => Display::Block,
        Display::WebkitInlineBox if clamped() => Display::InlineBlock,
        // The root cannot be removed from the box tree by `contents`.
        Display::Contents if is_root => Display::Block,
        d if blockify => d.blockified(),
        // Lines of another kind need a box of their own.
        Display::Inline if s.text.writing_mode != parent.text.writing_mode => Display::InlineBlock,
        d => d,
    };
    let from_line = out_of_flow && l.display.is_in_line();
    if display != l.display {
        s.set(&Value::Display(display));
    }
    if from_line {
        s.set(&Value::FromLine(true));
    }
    // `visible` and `clip` cannot be combined with a scrolling axis.
    let (x, y) = (s.layout.overflow_x, s.layout.overflow_y);
    let scrolls = |o| !matches!(o, Overflow::Visible | Overflow::Clip);
    let fixed = |o| match o {
        Overflow::Visible => Overflow::Auto,
        Overflow::Clip => Overflow::Hidden,
        o => o,
    };
    if scrolls(x) != scrolls(y) {
        s.set(&Value::OverflowX(fixed(x)));
        s.set(&Value::OverflowY(fixed(y)));
    }
}
