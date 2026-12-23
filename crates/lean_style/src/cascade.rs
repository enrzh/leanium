//! The cascade: from matched declaration blocks to a computed style.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::containers::{Question, UNITS};
use crate::declarations::{Block, Decl, Late, Wide};
use crate::engine::Styler;
use crate::map::NONE;
use crate::parse::{font_units, is_monospace, Cx};
use crate::properties::*;
use crate::rules::Origin;
use crate::scope::OWN_CONTEXT;
use crate::shorthands::{parse_property, Flow, Property, Shorthand};
use crate::values::*;
use crate::vars::{self, CustomProperties, Names};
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
    /// A property that does not inherit by itself was taken from the parent.
    pub explicit: bool,
    /// A length refers to the viewport.
    pub sees_viewport: bool,
    /// What was asked about the containers around it.
    pub asks: Vec<Question>,
    /// The custom properties that were declared or looked at.
    pub names: Names,
}

impl Styler {
    /// Computes a style from the parent's style and the numbers of blocks;
    /// each may be `NONE`.
    pub(crate) fn compute(&self, parent: u32, list: &[u32], hint: u32, inline: u32) -> Computed {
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
        let explicit = Cell::new(false);
        let mut asks = Vec::new();
        let mut names = Names::default();
        matched.retain(|m| match &m.block.query {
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
        let mut cascade = Cascade::new(self, &matched, guess);
        let turns = |id: P| cascade.winners[id as usize].is_some();
        if turns(P::WritingMode) || cascade.has_flow && turns(P::Direction) {
            let vars = cascade.variables(parent_style);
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
                cascade = Cascade::new(self, &matched, own);
            }
        }
        let mut style = ComputedStyle {
            text: parent_style.text.clone(),
            custom: cascade.variables(parent_style),
            ..self.initial.clone()
        };

        // The family decides which default size keywords refer to, and the
        // size must be known before other relative lengths.
        let mut font = Resolver::new(&cascade, parent_style, &style.custom, is_root);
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
        for &id in &cascade.touched {
            match id {
                P::FontFamily | P::FontSize | P::SizeFromKeyword => {}
                // The `font` shorthand is relative to the parent as a whole.
                _ if cascade.is_font_shorthand(id) => font.apply(id, &mut style),
                _ => rest.apply(id, &mut style),
            }
        }
        cascade.fix_line_widths(&mut style);
        adjust(&mut style, is_root, parent_style);
        let quirky = style.layout.quirky_margins;
        if quirky != 0 {
            // Margins from anywhere else are ordinary ones.
            let own = |id| {
                let w = cascade.winners[id as usize];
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
        Computed {
            names,
            explicit: explicit.get(),
            sees_viewport: font.values.sees_viewport.get() || rest.values.sees_viewport.get(),
            asks,
            style,
        }
    }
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
    /// By property: which match won, and its declaration.
    winners: [Option<(Matched<'s>, &'s Decl)>; PROPERTY_COUNT],
    touched: Vec<PropertyId>,
    /// Declarations with custom properties among them, weakest first.
    custom: Vec<&'s [Decl]>,
    /// See [`Computed::names`].
    names: Cell<Names>,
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

impl<'s> Cascade<'s> {
    fn new(styler: &'s Styler, matched: &[Matched<'s>], flow: Flow) -> Self {
        let mut c = Cascade {
            styler,
            matched: matched.to_vec(),
            flow,
            has_flow: false,
            winners: [None; PROPERTY_COUNT],
            touched: Vec::new(),
            custom: Vec::new(),
            names: Cell::default(),
        };
        for m in matched {
            c.take(m, m.block.normal());
        }
        let mut important: Vec<Matched> = matched
            .iter()
            .filter(|m| !m.block.important().is_empty())
            .copied()
            .collect();
        // Importance reverses the order of origins, contexts and layers.
        important.sort_by_key(|m| {
            (
                m.origin == Origin::UserAgent,
                u32::MAX - m.context,
                m.origin == Origin::Inline,
                u32::MAX - m.layer,
            )
        });
        for m in &important {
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
                    if self.winners[id as usize].replace((*m, d)).is_none() {
                        self.touched.push(id);
                    }
                }
                None => {
                    custom = true;
                }
            }
        }
        if custom {
            self.custom.push(decls);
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
            let from = self.custom.iter().map(|d| d.as_ptr() as usize);
            let key: Box<[usize]> =
                std::iter::once(inherited.map_or(0, |c| Rc::as_ptr(c) as usize))
                    .chain(from)
                    .collect();
            let mut known = self.styler.variables.borrow_mut();
            let (_, set, names) = known.entry(key).or_insert_with(|| {
                let mut declared = HashMap::new();
                for d in self.custom.iter().flat_map(|d| d.iter()) {
                    if let Decl::Custom(c) = d {
                        declared.insert(&*c.0, &c.1);
                    }
                }
                let mut names = Names::default();
                let registry = &self.styler.registry;
                let set = vars::resolve(inherited, &declared, registry, &mut names);
                (inherited.cloned(), set, names)
            });
            let mut all = self.names.get();
            all.add_all(names);
            self.names.set(all);
            set.clone()
        }
    }

    /// The strongest normal declaration among weaker matches.
    fn rollback(
        &self,
        id: PropertyId,
        keep: impl Fn(&Matched) -> bool,
    ) -> Option<(Matched<'s>, &'s Decl)> {
        self.matched.iter().rev().filter(|m| keep(m)).find_map(|m| {
            let mut decls = m.block.normal().iter().rev();
            let is_it = |d: &&Decl| decl_id(d, self.flow).is_some_and(|d| d.0 == id);
            let d = decls.find(is_it)?;
            Some((*m, d))
        })
    }

    fn is_font_shorthand(&self, id: PropertyId) -> bool {
        matches!(self.winners[id as usize],
            Some((_, Decl::Late(_, l))) if l.property == Property::Short(Shorthand::Font))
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
            let unset = match self.winners[id as usize] {
                None => true,
                Some((_, Decl::Wide(_, w, _))) => *w != Wide::Inherit,
                _ => false,
            };
            // Whole device pixels, but at least one.
            let dpr = self.styler.pixel_ratio;
            let used = match line {
                BorderStyle::None | BorderStyle::Hidden => 0.0,
                _ if unset && width == 0.0 => 3.0,
                _ if width > 0.0 => (width * dpr + 1e-3).floor().max(1.0) / dpr,
                _ => width,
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

enum Settled {
    Value(Value),
    Inherit,
    Initial,
}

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
    late: Vec<(*const Late, LateResult)>,
    /// Set when a property that does not inherit by itself does.
    explicit: Option<&'c Cell<bool>>,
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
            viewport: styler.viewport,
            container: styler
                .containers
                .units(parent.text.container, styler.viewport),
            medium,
            dark: styler.dark,
            body_color: styler.body_color,
            vertical: cascade.flow.mode != WritingMode::HorizontalTb,
            ..Cx::probe(&styler.attr_env, &parent.text)
        };
        Resolver {
            cascade,
            parent,
            vars: vars.clone(),
            values,
            late: Vec::new(),
            explicit: None,
        }
    }

    fn apply(&mut self, id: PropertyId, style: &mut ComputedStyle) {
        match self.settle(id) {
            None => {}
            Some(Settled::Value(v)) => style.set(&v),
            Some(Settled::Inherit) => {
                if let Some(e) = self.explicit.filter(|_| !id.inherited()) {
                    e.set(true);
                }
                style.copy(id, self.parent)
            }
            Some(Settled::Initial) => style.copy(id, &self.cascade.styler.initial),
        }
    }

    /// The value of a property, or `None` if nothing was declared.
    fn settle(&mut self, id: PropertyId) -> Option<Settled> {
        let unset = if id.inherited() {
            Settled::Inherit
        } else {
            Settled::Initial
        };
        let mut winner = self.cascade.winners[id as usize]?;
        // Each round moves to a strictly weaker match.
        loop {
            let (m, decl) = winner;
            let wide = match decl {
                Decl::Value(v) => return Some(Settled::Value(v.clone())),
                Decl::Logical(v) => return Some(Settled::Value(v.clone().moved(id))),
                Decl::Wide(_, w, _) => *w,
                Decl::Late(own, late) => match self.parse_late(late) {
                    LateResult::Values(v) => {
                        return Some(match v.iter().find(|v| v.id() == *own) {
                            Some(v) => Settled::Value(v.clone().moved(id)),
                            None => unset,
                        })
                    }
                    LateResult::Wide(w) => *w,
                    LateResult::Invalid => return Some(unset),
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
            };
            match next {
                Some(w) => winner = w,
                None => return Some(unset),
            }
        }
    }

    fn parse_late(&mut self, late: &Rc<Late>) -> &LateResult {
        let key = Rc::as_ptr(late);
        let i = match self.late.iter().position(|l| l.0 == key) {
            Some(i) => i,
            None => {
                let r = self.evaluate(late);
                self.late.push((key, r));
                self.late.len() - 1
            }
        };
        &self.late[i].1
    }

    fn evaluate(&self, late: &Late) -> LateResult {
        let replaced;
        let mut text = &*late.text;
        if late.has_var {
            let vars = self.vars.as_ref();
            let mut names = self.cascade.names.get();
            let mut value = |n: &str| {
                names.add(n);
                vars.and_then(|v| v.get(n)).cloned()
            };
            let text_now = vars::substitute(text, &mut value);
            self.cascade.names.set(names);
            match text_now {
                Some(s) => replaced = s,
                None => return LateResult::Invalid,
            }
            text = replaced.trim();
            if let Some(w) = Wide::from_keyword(text) {
                return LateResult::Wide(w);
            }
        }
        let cx = Cx {
            env: &late.env,
            dependent: Default::default(),
            ..self.values.with_em(self.values.em)
        };
        let mut values = Vec::new();
        let result = parse_property(late.property, text, &cx, &mut values);
        if cx.measures.get() {
            self.values.measures.set(true);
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
            Ok(()) => LateResult::Values(values),
            Err(_) => LateResult::Invalid,
        }
    }
}

/// Fixes combinations that CSS computes to something else.
fn adjust(s: &mut ComputedStyle, is_root: bool, parent: &ComputedStyle) {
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
    let display = match l.display {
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
