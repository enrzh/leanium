//! Style sheet parsing.

use std::fmt;
use std::rc::Rc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, Token, UnicodeRange,
};
use selectors::SelectorList;
use url::Url;

use crate::anchor::PositionTry;
use crate::counter_style::CounterStyle;
use crate::declarations::{parse_declaration, parse_frame, Block, BlockBuilder};
use crate::dropped::{Counter, DroppedCss};
use crate::easing::Easing;
use crate::media::{parse_list, supports_prelude, MediaQueryList, StyleQuery};
use crate::motion::Composite;
use crate::parse::Blanks;
use crate::parse::{self as p, err, Env, Res};
use crate::selector::{
    clear_name_pool, parse_rule_selectors, Name, Namespaces, Parent, Rejected, Selectors,
};
use crate::typed::Syntax;
use crate::values::FontStyle;
use crate::vars::Registered;
use crate::within::ScopeCondition;

/// Where and how a sheet was written.
#[derive(Clone, Debug, Default)]
pub struct SheetOptions {
    /// Base for relative URLs; normally the sheet's own URL.
    pub base_url: Option<Url>,
    /// Parse with quirks mode rules (unitless lengths, hashless colours).
    pub quirks: bool,
}

/// A parsed style sheet. Independent of any document, so it can be reused.
#[derive(Default)]
pub struct Stylesheet {
    pub(crate) rules: Vec<StyleRule>,
    pub(crate) pages: Vec<(u32, crate::page::Rule)>,
    /// `@media` conditions; `parent` links nested ones. Index 0 is "always".
    pub(crate) conditions: Vec<MediaCondition>,
    /// Full layer names in order of appearance. Index 0 is "no layer".
    pub(crate) layers: Vec<LayerPath>,
    /// `@scope` rules, numbered from 1.
    pub(crate) scopes: Vec<ScopeCondition>,
    pub(crate) imports: Vec<ImportRule>,
    pub(crate) font_faces: Vec<(u32, FontFace)>,
    /// `@counter-style` rules.
    pub(crate) counter_styles: Vec<(u32, CounterStyle)>,
    pub(crate) keyframes: Vec<(u32, Rc<Keyframes>)>,
    /// `@position-try` rules.
    pub(crate) position_tries: Vec<(u32, Rc<PositionTry>)>,
    /// `@property` rules.
    pub(crate) properties: Vec<(u32, Registered)>,
    pub(crate) dropped: Counter,
}

/// First character of the made-up names of anonymous layers.
pub(crate) const ANONYMOUS: char = '\u{1}';
const MAX_LAYERS: usize = 4096;
const MAX_SCOPES: usize = u16::MAX as usize;
/// `@scope` rules inside each other; each multiplies the work.
const MAX_SCOPE_DEPTH: usize = 16;
/// Style rules inside each other; deeper ones are dropped.
const MAX_NESTING: usize = 32;

/// Layer names from the outermost to the innermost.
pub(crate) type LayerPath = Rc<[Rc<str>]>;

pub(crate) struct StyleRule {
    pub selectors: SelectorList<Selectors>,
    pub block: Rc<Block>,
    pub condition: u32,
    pub layer: u16,
    /// 0 is none.
    pub scope: u16,
}

pub(crate) struct MediaCondition {
    pub parent: u32,
    pub query: MediaQueryList,
}

/// An `@import` rule. This crate asks the caller's loader for the sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportRule {
    /// Absolute if the importing sheet has a base URL.
    pub url: Rc<str>,
    /// Condition for the import.
    pub media: MediaQueryList,
    pub(crate) layer: Option<LayerPath>,
    /// How many of the sheet's layers were declared up to this rule.
    pub(crate) layers_before: usize,
}

/// An `@font-face` rule.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontFace {
    /// Family name.
    pub family: Rc<str>,
    /// Sources in order of preference.
    pub sources: Vec<FontSource>,
    /// Range of weights; 400 to 400 by default.
    pub weight: (u16, u16),
    /// Slant.
    pub style: Option<FontStyle>,
    /// Range of widths as fractions; 1.0 to 1.0 by default.
    pub stretch: (f32, f32),
    /// Inclusive code point ranges; empty means everything.
    pub unicode_range: Vec<(u32, u32)>,
    /// Fractions of an em: size-adjust, ascent, descent and line-gap overrides.
    pub metrics: [Option<f32>; 4],
    /// `font-display`, lower case; empty if absent.
    pub display: Rc<str>,
}

/// A source of an `@font-face`.
#[derive(Clone, Debug, PartialEq)]
pub enum FontSource {
    /// A font file and its `format()`, if given.
    Url {
        /// Absolute URL.
        url: Rc<str>,
        /// Lower-case format such as `woff2`.
        format: Option<Rc<str>>,
    },
    /// `local(name)`.
    Local(Rc<str>),
}

/// A `@keyframes` rule.
#[derive(Clone, Debug)]
pub struct Keyframes {
    /// Animation name.
    pub name: Rc<str>,
    /// Frames in source order.
    pub frames: Vec<Keyframe>,
}

/// One frame of a [`Keyframes`] rule.
#[derive(Clone, Debug)]
pub struct Keyframe {
    /// Offsets, 0.0 to 1.0.
    pub offsets: Vec<f32>,
    /// With `animation-timing-function` and `animation-composition`.
    pub(crate) block: Rc<Block>,
    /// What scripts give in place of these.
    pub(crate) easing: Option<Easing>,
    pub(crate) composite: Option<Composite>,
}

impl fmt::Debug for Stylesheet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stylesheet")
            .field("rules", &self.rules.len())
            .field("imports", &self.imports)
            .field("font_faces", &self.font_faces.len())
            .field("keyframes", &self.keyframes.len())
            .finish()
    }
}

impl Stylesheet {
    /// Parses a sheet. Invalid rules and declarations are dropped.
    pub fn parse(css: &str, options: &SheetOptions) -> Stylesheet {
        let env = Env {
            base: options.base_url.clone().map(Rc::new),
            quirks: options.quirks,
            ua: false,
        };
        Self::parse_env(css, env)
    }

    pub(crate) fn parse_env(css: &str, env: Env) -> Stylesheet {
        let mut sheet = Stylesheet::default();
        sheet.conditions.push(MediaCondition {
            parent: 0,
            query: MediaQueryList::default(),
        });
        sheet.layers.push(Rc::new([]));
        let mut parser = SheetParser {
            sheet: &mut sheet,
            builder: BlockBuilder::new(Rc::new(env)),
            condition: 0,
            query: None,
            starting: false,
            layer: 0,
            scope: 0,
            nested: false,
            namespaces: Namespaces::default(),
            style: None,
            depth: 0,
        };
        parser.builder.collect_dropped = !parser.builder.env.ua;
        let mut input = Parser::new(css);
        for _ in StyleSheetParser::new(&mut input, &mut parser) {}
        parser.count_declarations();
        clear_name_pool();
        sheet.rules.shrink_to_fit();
        sheet
    }

    /// Approximate bytes held.
    pub fn memory_usage(&self) -> usize {
        let selector = |s: &selectors::parser::Selector<Selectors>| {
            // With the header and the length of a shared slice.
            32 + s.len() * size_of::<selectors::parser::Component<Selectors>>()
        };
        let rule = |r: &StyleRule| {
            let selectors = r.selectors.slice().iter().map(selector).sum::<usize>();
            // Rules that are nested or have several parts share a block.
            selectors + r.block.bytes() / Rc::strong_count(&r.block).max(1)
        };
        size_of::<Stylesheet>()
            + self.rules.capacity() * size_of::<StyleRule>()
            + self.rules.iter().map(rule).sum::<usize>()
            + self.pages.capacity() * size_of::<(u32, crate::page::Rule)>()
            + self.conditions.capacity() * size_of::<MediaCondition>()
            + self.layers.capacity() * size_of::<LayerPath>()
            + self.scopes.capacity() * size_of::<ScopeCondition>()
            + self.imports.capacity() * size_of::<ImportRule>()
            + self.font_faces.capacity() * size_of::<(u32, FontFace)>()
            + self.counter_styles.capacity() * size_of::<(u32, CounterStyle)>()
            + self.keyframes.capacity()
                * (size_of::<(u32, Rc<Keyframes>)>() + size_of::<Keyframes>())
            + self.position_tries.capacity() * size_of::<(u32, Rc<PositionTry>)>()
            + self
                .position_tries
                .iter()
                .map(|t| t.1.bytes())
                .sum::<usize>()
            + self.properties.capacity() * size_of::<(u32, Registered)>()
    }

    /// Number of style rules.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// The CSS that was dropped because it is invalid or not supported.
    pub fn dropped_css(&self) -> DroppedCss {
        self.dropped.list()
    }

    /// The `@import` rules in order.
    pub fn imports(&self) -> &[ImportRule] {
        &self.imports
    }

    /// The `@font-face` rules, whether or not their `@media` matches.
    pub fn font_faces(&self) -> impl Iterator<Item = &FontFace> {
        self.font_faces.iter().map(|f| &f.1)
    }

    /// The `@keyframes` rules.
    pub fn keyframes(&self) -> impl Iterator<Item = &Keyframes> {
        self.keyframes.iter().map(|k| &*k.1)
    }

    /// Whether there is an `@scope` whose root is where the sheet is.
    pub(crate) fn has_own_scope(&self) -> bool {
        self.scopes.iter().any(|s| s.start.is_none())
    }

    /// Evaluates every `@media` condition for a context.
    pub(crate) fn active_conditions(&self, cx: &crate::StyleContext) -> Vec<bool> {
        let mut active: Vec<bool> = Vec::with_capacity(self.conditions.len());
        for c in &self.conditions {
            // Parents come before their children.
            let parent = active.get(c.parent as usize).copied().unwrap_or(true);
            active.push(parent && c.query.matches(cx));
        }
        active
    }
}

struct SheetParser<'s> {
    sheet: &'s mut Stylesheet,
    builder: BlockBuilder,
    condition: u32,
    query: Option<Rc<StyleQuery>>,
    /// Inside of `@starting-style`.
    starting: bool,
    layer: u32,
    /// The `@scope` rule being parsed.
    scope: u16,
    nested: bool,
    namespaces: Namespaces,
    /// The style rule being parsed, and what `&` means in it.
    style: Option<Open>,
    /// How many style rules are open.
    depth: usize,
}

/// What declarations are for: a style rule, or an `@scope`, for its root.
struct Open {
    selectors: SelectorList<Selectors>,
    parent: Parent,
    is_scope: bool,
}

enum AtRule {
    Page,
    Scope(ScopeCondition),
    Media(MediaQueryList),
    Starting,
    Supports(bool),
    Layers(Vec<LayerPath>),
    Import(ImportRule, bool),
    FontFace,
    CounterStyle(Rc<str>),
    PositionTry(Rc<str>),
    Keyframes(Rc<str>),
    Property(Rc<str>),
    /// `@property` in its short form.
    Registered(Registered),
    /// `None` if the rules inside never apply.
    Container(Option<StyleQuery>),
    Namespace(Option<Name>, Name),
}

impl SheetParser<'_> {
    fn count_declarations(&mut self) {
        for (known, name, value) in self.builder.dropped.drain(..) {
            self.sheet.dropped.declaration(known, &name, &value);
        }
    }

    /// Parses a nested rule list under another condition or layer.
    fn rules(&mut self, input: &mut Parser, condition: u32, layer: u32) {
        let saved = (self.condition, self.layer, self.nested);
        (self.condition, self.layer, self.nested) = (condition, layer, true);
        if self.style.is_some() {
            self.style_body(input);
        } else {
            for _ in StyleSheetParser::new(input, self) {}
        }
        (self.condition, self.layer, self.nested) = saved;
    }

    /// Parses the inside of a style rule, or of a conditional or layer rule
    /// within one.
    fn style_body(&mut self, input: &mut Parser) {
        for _ in RuleBodyParser::new(input, self) {}
        self.flush();
    }

    /// Ends a run of declarations with a rule of its own, so that nested rules
    /// and the declarations around them stay in order.
    fn flush(&mut self) {
        self.count_declarations();
        let Some(Open { selectors, .. }) = &self.style else {
            return;
        };
        if !self.builder.is_empty() {
            let mut block = self.builder.finish();
            block.query = self.query.clone();
            block.starting = self.starting;
            self.sheet.rules.push(StyleRule {
                selectors: selectors.clone(),
                block: Rc::new(block),
                condition: self.condition,
                layer: self.layer as u16,
                scope: self.scope,
            });
        }
    }

    /// Parses selectors that mean what is around them with `&` and `:scope`.
    fn selectors(&self, input: &mut Parser) -> Result<SelectorList<Selectors>, Rejected> {
        let parent = self.style.as_ref().map(|s| &s.parent);
        let scoped = self.style.as_ref().is_some_and(|s| s.is_scope);
        parse_rule_selectors(input, &self.namespaces, parent, scoped)
    }

    /// Parses `(<selector-list>)? [to (<selector-list>)]?` of an `@scope`.
    fn scope_condition(&self, input: &mut Parser) -> Res<ScopeCondition> {
        let mut depth = 1;
        let mut at = self.scope;
        while at != 0 {
            at = self.sheet.scopes[at as usize - 1].parent;
            depth += 1;
        }
        if depth > MAX_SCOPE_DEPTH || self.sheet.scopes.len() >= MAX_SCOPES {
            return err();
        }
        // Pseudo-elements are no roots and no limits.
        let elements = |l: SelectorList<Selectors>| match l.slice() {
            all if all.iter().any(|s| s.pseudo_element().is_some()) => err(),
            _ => Ok(l),
        };
        let mut start = None;
        if input.try_parse(|i| i.expect_parenthesis_block()).is_ok() {
            start = Some(input.parse_nested_block(|i| {
                elements(self.selectors(i).map_err(|_| ParseError::custom(()))?)
            })?);
        }
        let mut end = None;
        if p::try_word(input, "to") {
            input.expect_parenthesis_block()?;
            // These are about the root of this very rule.
            let root = Parent::new(&SelectorList::implicit_scope());
            end = Some(input.parse_nested_block(|i| {
                let list = parse_rule_selectors(i, &self.namespaces, Some(&root), true);
                elements(list.map_err(|_| ParseError::custom(()))?)
            })?);
        }
        input.expect_exhausted()?;
        Ok(ScopeCondition {
            parent: self.scope,
            start,
            end,
        })
    }

    /// The id of a layer below the current one; creates it and its parents.
    fn layer(&mut self, path: &[Rc<str>]) -> u32 {
        let mut id = self.layer;
        for name in path {
            let mut full = self.sheet.layers[id as usize].to_vec();
            full.push(name.clone());
            id = match self.sheet.layers.iter().position(|l| **l == full[..]) {
                Some(i) => i as u32,
                // Far beyond real use; keeps the search above cheap.
                None if self.sheet.layers.len() >= MAX_LAYERS => return id,
                None => {
                    self.sheet.layers.push(full.into());
                    self.sheet.layers.len() as u32 - 1
                }
            };
        }
        id
    }

    fn anonymous_layer(&self) -> LayerPath {
        // Numbered here, made unique across sheets by `collect`. An escaped
        // author name could start with this byte too, but not usefully.
        Rc::new([format!("{ANONYMOUS}{}", self.sheet.layers.len()).into()])
    }
}

fn layer_name(input: &mut Parser) -> Res<LayerPath> {
    let mut path = vec![p::custom_ident(input)?];
    while input
        .try_parse(|i| match i.next_including_whitespace() {
            Ok(Token::Delim('.')) => Ok(()),
            _ => Err(()),
        })
        .is_ok()
    {
        path.push(p::custom_ident(input)?);
        if path.len() > 32 {
            return err();
        }
    }
    Ok(path.into())
}

impl<'i> AtRuleParser<'i> for SheetParser<'_> {
    type Prelude = AtRule;
    type AtRule = ();
    type Error = ();

    fn parse_prelude(&mut self, name: CowRcStr<'i>, input: &mut Parser<'i>) -> Res<AtRule> {
        let rule = self.at_rule(&name, input);
        if rule.is_err() {
            self.sheet.dropped.at_rule(&name);
        }
        rule
    }

    fn rule_without_block(&mut self, prelude: AtRule, _: &ParserState) -> Result<(), ()> {
        match prelude {
            AtRule::Import(mut rule, supported) => {
                if let Some(l) = &rule.layer {
                    self.layer(l);
                }
                rule.layers_before = self.sheet.layers.len();
                if supported {
                    self.sheet.imports.push(rule);
                }
                Ok(())
            }
            AtRule::Namespace(prefix, url) => {
                match prefix {
                    Some(p) => self.namespaces.prefixes.push((p, url)),
                    None => self.namespaces.default = Some(url),
                }
                Ok(())
            }
            AtRule::Layers(names) if !names.is_empty() && self.depth == 0 => {
                for n in &names {
                    self.layer(n);
                }
                Ok(())
            }
            AtRule::Registered(rule) => self.register(Some(rule)).map_err(|_| ()),
            AtRule::Property(name) => {
                let rule = Registered::new(name, Syntax::any(), true, None);
                self.register(rule).map_err(|_| ())
            }
            _ => Err(()),
        }
    }

    fn parse_block(&mut self, prelude: AtRule, _: &ParserState, input: &mut Parser<'i>) -> Res<()> {
        self.flush();
        match prelude {
            AtRule::Container(None) => while input.next().is_ok() {},
            AtRule::Container(Some(mut query)) => {
                let texts = query.take_attributes();
                if !texts.is_empty() {
                    self.for_all(&texts);
                }
                let outer = self.query.replace(Rc::new(query));
                self.rules(input, self.condition, self.layer);
                self.query = outer;
            }
            AtRule::Media(query) => {
                self.sheet.conditions.push(MediaCondition {
                    parent: self.condition,
                    query,
                });
                let id = self.sheet.conditions.len() as u32 - 1;
                self.rules(input, id, self.layer);
            }
            AtRule::Scope(scope) => {
                self.sheet.scopes.push(scope);
                let selectors = SelectorList::implicit_scope();
                let parent = Parent::new(&selectors);
                let outer = self.style.replace(Open {
                    selectors,
                    parent,
                    is_scope: true,
                });
                let outer_scope = self.scope;
                self.scope = self.sheet.scopes.len() as u16;
                self.rules(input, self.condition, self.layer);
                self.scope = outer_scope;
                self.style = outer;
            }
            AtRule::Starting => {
                let outer = std::mem::replace(&mut self.starting, true);
                self.rules(input, self.condition, self.layer);
                self.starting = outer;
            }
            AtRule::Supports(true) => self.rules(input, self.condition, self.layer),
            AtRule::Layers(names) => {
                let path = match &names[..] {
                    [] => self.anonymous_layer(),
                    [one] => one.clone(),
                    _ => return err(),
                };
                let id = self.layer(&path);
                self.rules(input, self.condition, id);
            }
            AtRule::Page => {
                let mut rule = crate::page::Rule::default();
                for _ in RuleBodyParser::new(input, &mut rule) {}
                if self.sheet.pages.len() < 1024 {
                    self.sheet.pages.push((self.condition, rule));
                }
            }
            AtRule::FontFace => {
                let mut face = FontFace {
                    weight: (400, 400),
                    stretch: (1.0, 1.0),
                    ..Default::default()
                };
                let env = self.builder.env.clone();
                for _ in RuleBodyParser::new(
                    input,
                    &mut FontFaceParser {
                        face: &mut face,
                        env: &env,
                    },
                ) {}
                if face.family.is_empty() || face.sources.is_empty() {
                    return err();
                }
                self.sheet.font_faces.push((self.condition, face));
            }
            AtRule::CounterStyle(name) => {
                let Some(style) = CounterStyle::parse(name, input) else {
                    return err();
                };
                self.sheet.counter_styles.push((self.condition, style));
            }
            AtRule::PositionTry(name) => {
                let rule = PositionTry::new(name, parse_frame(input, &mut self.builder));
                self.sheet
                    .position_tries
                    .push((self.condition, Rc::new(rule)));
            }
            AtRule::Keyframes(name) => {
                let mut frames = KeyframesParser {
                    frames: vec![],
                    builder: &mut self.builder,
                };
                for _ in RuleBodyParser::new(input, &mut frames) {}
                let frames = frames.frames;
                let rule = Rc::new(Keyframes { name, frames });
                self.sheet.keyframes.push((self.condition, rule));
            }
            AtRule::Registered(_) => return err(),
            AtRule::Property(name) => {
                let mut rule = PropertyParser::default();
                for _ in RuleBodyParser::new(input, &mut rule) {}
                let syntax = rule.syntax.unwrap_or_else(Syntax::any);
                let inherits = rule.inherits.unwrap_or(true);
                self.register(Registered::new(name, syntax, inherits, rule.initial))?;
            }
            AtRule::Supports(false) | AtRule::Import(..) | AtRule::Namespace(..) => return err(),
        }
        Ok(())
    }
}

/// The short form of an `@property` rule: a syntax, a colon and the initial
/// value. There may be only one of the two.
fn registered(name: Rc<str>, input: &mut Parser) -> Res<Registered> {
    let start = input.position();
    let mut syntax = Syntax::any();
    let is_type = |i: &mut Parser| i.expect_function_matching("type");
    if input.try_parse(is_type).is_ok() {
        syntax = input.parse_nested_block(|i| {
            let start = i.position();
            while i.next().is_ok() {}
            Syntax::parse(i.slice_from(start)).ok_or_else(|| ParseError::custom(()))
        })?;
        if !input.is_exhausted() {
            input.expect_colon()?;
        } else {
            return Registered::new(name, syntax, true, None).ok_or_else(|| ParseError::custom(()));
        }
    } else {
        let mut end = start;
        let mut colon = false;
        while let Ok(t) = input.next() {
            if matches!(t, Token::Colon) {
                colon = true;
                break;
            }
            end = input.position();
        }
        let text = input.slice(start..end).css_trim();
        // Only a single type can be without `type()`.
        if !text.is_empty() {
            let one = text.starts_with('<') && !text.contains('|');
            let one = Syntax::parse(text).filter(|_| one);
            syntax = one.ok_or_else(|| ParseError::custom(()))?;
        }
        if !colon {
            return Registered::new(name, syntax, true, None).ok_or_else(|| ParseError::custom(()));
        }
    }
    let start = input.position();
    while input.next().is_ok() {}
    let initial = input.slice_from(start).css_trim().into();
    Registered::new(name, syntax, true, Some(initial)).ok_or_else(|| ParseError::custom(()))
}

impl SheetParser<'_> {
    /// Adds a rule for all elements, with declarations of its own.
    fn for_all(&mut self, declarations: &[(String, Rc<str>)]) {
        let mut builder = BlockBuilder::new(self.builder.env.clone());
        for (name, text) in declarations {
            builder.add(name, text);
        }
        let none = Namespaces::default();
        let all = parse_rule_selectors(&mut Parser::new("*"), &none, None, false);
        if let Ok(selectors) = all {
            self.sheet.rules.push(StyleRule {
                selectors,
                block: Rc::new(builder.finish()),
                condition: self.condition,
                layer: self.layer as u16,
                scope: 0,
            });
        }
    }

    fn register(&mut self, rule: Option<Registered>) -> Res<()> {
        match rule {
            Some(rule) => {
                self.sheet.properties.push((self.condition, rule));
                Ok(())
            }
            None => err(),
        }
    }

    /// Parses what comes before the block of an at-rule.
    fn at_rule(&mut self, name: &str, input: &mut Parser) -> Res<AtRule> {
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        let in_style = [
            "media",
            "supports",
            "layer",
            "container",
            "scope",
            "starting-style",
        ];
        if self.depth > 0 && !in_style.iter().any(|s| is(s)) {
            return err();
        }
        if is("page") && self.style.is_none() {
            input.expect_exhausted()?;
            return Ok(AtRule::Page);
        }
        if is("container") {
            if input.is_exhausted() {
                return err();
            }
            let query = StyleQuery::parse(input, self.query.as_ref())?;
            return Ok(AtRule::Container(query));
        }
        if is("starting-style") {
            input.expect_exhausted()?;
            return Ok(AtRule::Starting);
        }
        if is("media") {
            return Ok(AtRule::Media(parse_list(input)));
        }
        if is("scope") {
            return Ok(AtRule::Scope(self.scope_condition(input)?));
        }
        if is("supports") {
            return Ok(AtRule::Supports(supports_prelude(input, &self.namespaces)?));
        }
        if is("layer") {
            if input.is_exhausted() {
                return Ok(AtRule::Layers(vec![]));
            }
            return Ok(AtRule::Layers(input.parse_comma_separated(layer_name)?));
        }
        if is("font-face") {
            return Ok(AtRule::FontFace);
        }
        if is("counter-style") {
            return Ok(AtRule::CounterStyle(CounterStyle::parse_name(input)?));
        }
        if is("position-try") {
            return Ok(AtRule::PositionTry(crate::anchor::dashed_name(input)?));
        }
        if is("property") {
            let name = input.expect_ident_cloned()?;
            if !name.starts_with("--") {
                return err();
            }
            let name = Rc::from(&*name);
            if input.is_exhausted() {
                return Ok(AtRule::Property(name));
            }
            return registered(name, input).map(AtRule::Registered);
        }
        if is("keyframes") || is("-webkit-keyframes") {
            if let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
                return Ok(AtRule::Keyframes((&*s).into()));
            }
            return Ok(AtRule::Keyframes(p::custom_ident(input)?));
        }
        if is("namespace") {
            let first = self.sheet.rules.is_empty()
                && self.sheet.font_faces.is_empty()
                && self.sheet.keyframes.is_empty()
                && self.sheet.counter_styles.is_empty()
                && self.sheet.position_tries.is_empty()
                && self.sheet.conditions.len() == 1
                && !self.nested;
            if !first {
                return err();
            }
            let prefix = input.try_parse(|i| i.expect_ident_cloned()).ok();
            let url = input.expect_url_or_string()?;
            return Ok(AtRule::Namespace(
                prefix.map(|p| (&*p).into()),
                (&*url).into(),
            ));
        }
        if is("import") {
            // Only valid before all other rules except `@layer` statements.
            let first = self.sheet.rules.is_empty()
                && self.sheet.font_faces.is_empty()
                && self.sheet.keyframes.is_empty()
                && self.sheet.counter_styles.is_empty()
                && self.sheet.position_tries.is_empty()
                && self.sheet.conditions.len() == 1
                && self.namespaces.default.is_none()
                && self.namespaces.prefixes.is_empty()
                && !self.nested;
            if !first {
                return err();
            }
            let raw = input.expect_url_or_string()?;
            let url = p::Cx::probe(&self.builder.env, &Default::default()).url(&raw);
            let layer = if p::try_word(input, "layer") {
                Some(self.anonymous_layer())
            } else {
                input
                    .try_parse(|i| -> Res<LayerPath> {
                        i.expect_function_matching("layer")?;
                        i.parse_nested_block(layer_name)
                    })
                    .ok()
            };
            let supported = match input.try_parse(|i| i.expect_function_matching("supports")) {
                Ok(()) => input.parse_nested_block(|i| -> Res<bool> {
                    if let Ok(b) = i.try_parse(|i| supports_prelude(i, &self.namespaces)) {
                        return Ok(b);
                    }
                    let start = i.position();
                    while i.next().is_ok() {}
                    let (n, v) = i.slice_from(start).split_once(':').unwrap_or(("", ""));
                    Ok(crate::declarations::supports_property(n.css_trim(), v))
                })?,
                Err(_) => true,
            };
            let media = parse_list(input);
            return Ok(AtRule::Import(
                ImportRule {
                    url,
                    media,
                    layer,
                    layers_before: 0,
                },
                supported,
            ));
        }
        err()
    }
}

impl<'i> QualifiedRuleParser<'i> for SheetParser<'_> {
    type Prelude = SelectorList<Selectors>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Res<Self::Prelude> {
        let start = input.position();
        self.selectors(input).map_err(|why| {
            while input.next().is_ok() {}
            let text = input.slice_from(start).css_trim();
            // In a style rule, a failed declaration is tried as a selector.
            let declaration = self.builder.dropped.last().is_some_and(|(_, name, value)| {
                text.starts_with(&**name) && text.ends_with(&**value)
            });
            if !declaration {
                self.sheet.dropped.rule(text, why.0.as_deref());
            }
            ParseError::custom(())
        })
    }

    fn parse_block(
        &mut self,
        selectors: Self::Prelude,
        _: &ParserState,
        input: &mut Parser<'i>,
    ) -> Res<()> {
        if self.depth >= MAX_NESTING {
            return err();
        }
        self.flush();
        let parent = Parent::new(&selectors);
        let outer = self.style.replace(Open {
            selectors,
            parent,
            is_scope: false,
        });
        self.depth += 1;
        self.style_body(input);
        self.depth -= 1;
        self.style = outer;
        Ok(())
    }
}

impl<'i> DeclarationParser<'i> for SheetParser<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _: &ParserState,
    ) -> Res<()> {
        parse_declaration(&name, input, &mut self.builder)
    }
}

impl RuleBodyItemParser<'_, (), ()> for SheetParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        true
    }
}

struct FontFaceParser<'a> {
    face: &'a mut FontFace,
    env: &'a Env,
}

impl<'i> DeclarationParser<'i> for FontFaceParser<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _: &ParserState,
    ) -> Res<()> {
        let text = Default::default();
        let cx = p::Cx::probe(self.env, &text);
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        let face = &mut *self.face;
        if is("font-family") {
            face.family = match input.try_parse(|i| i.expect_string_cloned()) {
                Ok(s) => (&*s).into(),
                Err(_) => {
                    let mut s = input.expect_ident()?.to_string();
                    while let Ok(more) = input.try_parse(|i| i.expect_ident_cloned()) {
                        s.push(' ');
                        s.push_str(&more);
                    }
                    s.into()
                }
            };
        } else if is("src") {
            // Skip sources that are not understood, keep the others.
            face.sources = input.parse_comma_separated_ignoring_errors(|i| font_source(i, &cx));
        } else if is("font-weight") {
            if p::try_word(input, "auto") {
                return Ok(());
            }
            let a = p::font_weight(input, &cx)?;
            let b = input.try_parse(|i| p::font_weight(i, &cx)).unwrap_or(a);
            face.weight = (a.min(b), a.max(b));
        } else if is("font-stretch") || is("font-width") {
            if p::try_word(input, "auto") {
                return Ok(());
            }
            let a = p::font_stretch(input, &cx)?;
            let b = input.try_parse(|i| p::font_stretch(i, &cx)).unwrap_or(a);
            face.stretch = (a.min(b), a.max(b));
        } else if is("font-style") {
            face.style = Some(p::font_style(input, &cx)?);
            while input.next().is_ok() {}
        } else if let Some(index) = [
            "size-adjust",
            "ascent-override",
            "descent-override",
            "line-gap-override",
        ]
        .iter()
        .position(|key| is(key))
        {
            let value = if index != 0 && p::try_word(input, "normal") {
                None
            } else {
                let v = input.expect_percentage()?;
                if !v.is_finite() || v < 0.0 {
                    return err();
                }
                Some(v)
            };
            input.expect_exhausted()?;
            face.metrics[index] = value;
        } else if is("font-display") {
            face.display = input.expect_ident()?.to_ascii_lowercase().into();
        } else if is("unicode-range") {
            face.unicode_range = input.parse_comma_separated(|i| -> Res<(u32, u32)> {
                let r = UnicodeRange::parse(i)?;
                Ok((r.start, r.end))
            })?;
        } else {
            return err();
        }
        Ok(())
    }
}

/// The descriptors of an `@property` rule.
#[derive(Default)]
struct PropertyParser {
    syntax: Option<Syntax>,
    inherits: Option<bool>,
    initial: Option<Rc<str>>,
}

impl<'i> DeclarationParser<'i> for PropertyParser {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _: &ParserState,
    ) -> Res<()> {
        let is = |s: &str| name.eq_ignore_ascii_case(s);
        if is("syntax") {
            // What nobody knows is as if it was not there.
            let syntax = Syntax::parse(&input.expect_string()?);
            self.syntax = Some(syntax.ok_or_else(|| ParseError::custom(()))?);
        } else if is("inherits") {
            self.inherits = Some(match p::try_word(input, "true") {
                true => true,
                false => {
                    input.expect_ident_matching("false")?;
                    false
                }
            });
        } else if is("initial-value") {
            let start = input.position();
            while input.next().is_ok() {}
            self.initial = Some(input.slice_from(start).css_trim().into());
        } else {
            return err();
        }
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for PropertyParser {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}
impl<'i> QualifiedRuleParser<'i> for PropertyParser {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}
impl RuleBodyItemParser<'_, (), ()> for PropertyParser {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

fn font_source(input: &mut Parser, cx: &p::Cx) -> Res<FontSource> {
    if let Ok(url) = input.try_parse(|i| i.expect_url()) {
        let mut format = None;
        while let Ok(name) = input.try_parse(|i| i.expect_function().cloned()) {
            let value = input.parse_nested_block(|i| -> Res<Rc<str>> {
                let v = i.expect_ident_or_string()?.to_ascii_lowercase().into();
                while i.next().is_ok() {}
                Ok(v)
            })?;
            if name.eq_ignore_ascii_case("format") {
                format = Some(value);
            }
        }
        return Ok(FontSource::Url {
            url: cx.url(&url),
            format,
        });
    }
    input.expect_function_matching("local")?;
    input.parse_nested_block(|i| {
        let mut name = i.expect_ident_or_string()?.to_string();
        while let Ok(more) = i.try_parse(|i| i.expect_ident_cloned()) {
            name.push(' ');
            name.push_str(&more);
        }
        Ok(FontSource::Local(name.into()))
    })
}

impl<'i> AtRuleParser<'i> for FontFaceParser<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}
impl<'i> QualifiedRuleParser<'i> for FontFaceParser<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}
impl RuleBodyItemParser<'_, (), ()> for FontFaceParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}

struct KeyframesParser<'a> {
    frames: Vec<Keyframe>,
    builder: &'a mut BlockBuilder,
}

impl<'i> QualifiedRuleParser<'i> for KeyframesParser<'_> {
    type Prelude = Vec<f32>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Res<Vec<f32>> {
        input.parse_comma_separated(|i| {
            if p::try_word(i, "from") {
                return Ok(0.0);
            }
            if p::try_word(i, "to") {
                return Ok(1.0);
            }
            match i.expect_percentage()? {
                v if (0.0..=1.0).contains(&v) => Ok(v),
                _ => err(),
            }
        })
    }

    fn parse_block(
        &mut self,
        offsets: Vec<f32>,
        _: &ParserState,
        input: &mut Parser<'i>,
    ) -> Res<()> {
        let block = Rc::new(parse_frame(input, self.builder));
        self.frames.push(Keyframe {
            offsets,
            block,
            easing: None,
            composite: None,
        });
        Ok(())
    }
}
impl<'i> AtRuleParser<'i> for KeyframesParser<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}
impl<'i> DeclarationParser<'i> for KeyframesParser<'_> {
    type Declaration = ();
    type Error = ();
}
impl RuleBodyItemParser<'_, (), ()> for KeyframesParser<'_> {
    fn parse_declarations(&self) -> bool {
        false
    }
    fn parse_qualified(&self) -> bool {
        true
    }
}
