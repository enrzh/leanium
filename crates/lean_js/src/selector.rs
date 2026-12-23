//! A small selector engine for `querySelector`, `matches` and `closest`.
//!
//! Supported: selector lists, compounds of type, `*`, `#id`, `.class`,
//! attribute selectors (all operators, `i`/`s` flags), the combinators
//! descendant, `>`, `+` and `~`, the structural pseudo-classes, `:not()`,
//! `:is()`, `:where()`, `:has()` and the states of form controls that show in
//! attributes. States that need a user, such as `:hover`, never match. Anything
//! else is a parse error, which script sees as a `SyntaxError`.

use std::rc::Rc;

use lean_dom::{Atom, Document, NodeId, QuirksMode};

use crate::events::Live;
use crate::fastmap::FastSet;

/// Nesting limit for `:not(:is(...))`.
const MAX_DEPTH: usize = 16;

/// A parsed selector list. Its atoms belong to one document.
#[derive(Debug)]
pub(crate) struct SelectorList(Vec<Complex>);

/// Compounds in source order; `combinators[i]` sits between compound `i` and
/// `i + 1`.
#[derive(Debug)]
struct Complex {
    compounds: Vec<Vec<Simple>>,
    combinators: Vec<Combinator>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
    Next,
    Later,
}

#[derive(Debug)]
enum Simple {
    /// The name as written, and lowercased for HTML elements.
    Type(Atom, Atom),
    Id(Atom),
    Class(Atom),
    Attr(Box<AttrTest>),
    Root,
    Scope,
    Empty,
    FirstChild,
    LastChild,
    Nth(Nth),
    Not(SelectorList),
    Is(SelectorList),
    /// Relative selectors: the leading combinator and the rest.
    Has(Vec<(Combinator, SelectorList)>),
    State(State),
    /// `:defined`, with the names of the custom elements at that time.
    Defined(Rc<FastSet<Atom>>),
    Live(LiveState, Rc<Live>),
    /// Valid, but true of nothing here.
    Never,
}

/// `an+b`, counted from either end, among all siblings or those of one type.
#[derive(Clone, Copy, Debug)]
struct Nth {
    a: i32,
    b: i32,
    from_end: bool,
    of_type: bool,
}

#[derive(Clone, Copy, Debug)]
enum State {
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    Link,
    PlaceholderShown,
}

/// What does not show in the document.
#[derive(Clone, Copy, Debug)]
enum LiveState {
    Modal,
    Popover,
    Focus,
    FocusWithin,
}

#[derive(Debug)]
struct AttrTest {
    name: Atom,
    lower: Atom,
    op: AttrOp,
    value: String,
    ignore_case: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttrOp {
    Exists,
    Equals,
    Word,
    Dash,
    Prefix,
    Suffix,
    Contains,
}

// ----- parsing -----

struct Parser<'a, 'd> {
    src: &'a str,
    pos: usize,
    doc: &'d mut Document,
    custom: &'d FastSet<Atom>,
    live: &'d Rc<Live>,
}

/// Parses a selector list, interning its names in `doc`. `custom` has the names
/// of the defined custom elements; if one is added, a list with `:defined` in
/// it has to be parsed again.
pub(crate) fn parse(
    src: &str,
    doc: &mut Document,
    custom: &FastSet<Atom>,
    live: &Rc<Live>,
) -> Result<SelectorList, String> {
    let mut p = Parser {
        src,
        pos: 0,
        doc,
        custom,
        live,
    };
    match p.list(0) {
        Some(list) if p.pos == src.len() => Ok(list),
        _ => Err(format!("'{src}' is not a valid or supported selector")),
    }
}

impl Parser<'_, '_> {
    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        let hit = self.peek() == Some(byte);
        self.pos += hit as usize;
        hit
    }

    /// Skips whitespace; returns whether there was any.
    fn space(&mut self) -> bool {
        let start = self.pos;
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')) {
            self.pos += 1;
        }
        self.pos > start
    }

    fn list(&mut self, depth: usize) -> Option<SelectorList> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut list = Vec::new();
        loop {
            self.space();
            list.push(self.complex(depth)?);
            if !self.eat(b',') {
                return Some(SelectorList(list));
            }
        }
    }

    fn complex(&mut self, depth: usize) -> Option<Complex> {
        let mut compounds = vec![self.compound(depth)?];
        let mut combinators = Vec::new();
        loop {
            let spaced = self.space();
            let combinator = match self.peek() {
                None | Some(b',' | b')') => break,
                Some(b'>') => Combinator::Child,
                Some(b'+') => Combinator::Next,
                Some(b'~') => Combinator::Later,
                Some(_) if spaced => Combinator::Descendant,
                Some(_) => return None,
            };
            if combinator != Combinator::Descendant {
                self.pos += 1;
                self.space();
            }
            combinators.push(combinator);
            compounds.push(self.compound(depth)?);
        }
        Some(Complex {
            compounds,
            combinators,
        })
    }

    fn compound(&mut self, depth: usize) -> Option<Vec<Simple>> {
        let mut out = Vec::new();
        let mut universal = false;
        if self.eat(b'*') {
            universal = true;
        } else if self.at_ident() {
            let name = self.ident()?;
            let (exact, lower) = self.names(&name);
            out.push(Simple::Type(exact, lower));
        }
        loop {
            match self.peek() {
                Some(b'#') => {
                    self.pos += 1;
                    let id = self.name()?;
                    out.push(Simple::Id(self.doc.intern(&id)));
                }
                Some(b'.') => {
                    self.pos += 1;
                    let class = self.ident()?;
                    out.push(Simple::Class(self.doc.intern(&class)));
                }
                Some(b'[') => {
                    self.pos += 1;
                    out.push(self.attribute()?);
                }
                Some(b':') => {
                    self.pos += 1;
                    self.pseudo(depth, &mut out)?;
                }
                _ => break,
            }
        }
        (universal || !out.is_empty()).then_some(out)
    }

    fn pseudo(&mut self, depth: usize, out: &mut Vec<Simple>) -> Option<()> {
        let name = self.ident()?.to_ascii_lowercase();
        let simple = match name.as_str() {
            "root" => Simple::Root,
            "scope" => Simple::Scope,
            "empty" => Simple::Empty,
            "first-child" => Simple::FirstChild,
            "last-child" => Simple::LastChild,
            "only-child" => {
                out.push(Simple::FirstChild);
                Simple::LastChild
            }
            "not" | "is" | "where" => {
                if !self.eat(b'(') {
                    return None;
                }
                let list = self.list(depth + 1)?;
                if !self.eat(b')') {
                    return None;
                }
                if name == "not" {
                    Simple::Not(list)
                } else {
                    Simple::Is(list)
                }
            }
            "first-of-type" => Simple::Nth(Nth::one(false)),
            "last-of-type" => Simple::Nth(Nth::one(true)),
            "only-of-type" => {
                out.push(Simple::Nth(Nth::one(false)));
                Simple::Nth(Nth::one(true))
            }
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                if !self.eat(b'(') {
                    return None;
                }
                let rest = &self.src[self.pos..];
                let end = rest.find(')')?;
                let (a, b) = an_plus_b(&rest[..end])?;
                self.pos += end + 1;
                Simple::Nth(Nth {
                    a,
                    b,
                    from_end: name.contains("last"),
                    of_type: name.ends_with("type"),
                })
            }
            "has" => {
                if !self.eat(b'(') {
                    return None;
                }
                let mut list = Vec::new();
                loop {
                    self.space();
                    let combinator = match self.peek() {
                        Some(b'>') => Combinator::Child,
                        Some(b'+') => Combinator::Next,
                        Some(b'~') => Combinator::Later,
                        _ => Combinator::Descendant,
                    };
                    if combinator != Combinator::Descendant {
                        self.pos += 1;
                        self.space();
                    }
                    if depth >= MAX_DEPTH {
                        return None;
                    }
                    let complex = self.complex(depth + 1)?;
                    list.push((combinator, SelectorList(vec![complex])));
                    if self.eat(b')') {
                        break Simple::Has(list);
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            "checked" => Simple::State(State::Checked),
            "disabled" => Simple::State(State::Disabled),
            "enabled" => Simple::State(State::Enabled),
            "required" => Simple::State(State::Required),
            "optional" => Simple::State(State::Optional),
            "link" | "any-link" => Simple::State(State::Link),
            "defined" => Simple::Defined(Rc::new(self.custom.clone())),
            "placeholder-shown" => Simple::State(State::PlaceholderShown),
            "modal" => Simple::Live(LiveState::Modal, self.live.clone()),
            "popover-open" => Simple::Live(LiveState::Popover, self.live.clone()),
            "focus" => Simple::Live(LiveState::Focus, self.live.clone()),
            "focus-within" => Simple::Live(LiveState::FocusWithin, self.live.clone()),
            "hover" | "active" | "focus-visible" | "visited" | "target" | "indeterminate"
            | "invalid" | "user-invalid" | "autofill" | "fullscreen" | "host" | "playing" => Simple::Never,
            _ => return None,
        };
        out.push(simple);
        Some(())
    }

    fn attribute(&mut self) -> Option<Simple> {
        self.space();
        let name = self.ident()?;
        let (name, lower) = self.names(&name);
        self.space();
        let mut test = AttrTest {
            name,
            lower,
            op: AttrOp::Exists,
            value: String::new(),
            ignore_case: false,
        };
        if self.eat(b']') {
            return Some(Simple::Attr(Box::new(test)));
        }
        test.op = match self.peek()? {
            b'=' => AttrOp::Equals,
            b'~' => AttrOp::Word,
            b'|' => AttrOp::Dash,
            b'^' => AttrOp::Prefix,
            b'$' => AttrOp::Suffix,
            b'*' => AttrOp::Contains,
            _ => return None,
        };
        self.pos += 1;
        if test.op != AttrOp::Equals && !self.eat(b'=') {
            return None;
        }
        self.space();
        test.value = match self.peek()? {
            quote @ (b'"' | b'\'') => {
                self.pos += 1;
                self.string(quote)?
            }
            _ => self.ident()?,
        };
        self.space();
        if self.at_ident() {
            test.ignore_case = match self.ident()?.as_str() {
                "i" | "I" => true,
                "s" | "S" => false,
                _ => return None,
            };
            self.space();
        }
        self.eat(b']').then(|| Simple::Attr(Box::new(test)))
    }

    fn names(&mut self, name: &str) -> (Atom, Atom) {
        let exact = self.doc.intern(name);
        let lower = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            self.doc.intern(&name.to_ascii_lowercase())
        } else {
            exact
        };
        (exact, lower)
    }

    fn at_ident(&self) -> bool {
        let rest = &self.src.as_bytes()[self.pos..];
        let start = |b: Option<&u8>| {
            b.is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_' || b == b'\\' || b >= 0x80)
        };
        start(rest.first())
            || (rest.first() == Some(&b'-') && (start(rest.get(1)) || rest.get(1) == Some(&b'-')))
    }

    fn ident(&mut self) -> Option<String> {
        if self.at_ident() {
            self.name()
        } else {
            None
        }
    }

    /// A run of name characters, with escapes resolved.
    fn name(&mut self) -> Option<String> {
        let mut out = String::new();
        while let Some(c) = self.src[self.pos..].chars().next() {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                out.push(c);
                self.pos += c.len_utf8();
            } else if c == '\\' {
                self.pos += 1;
                out.push(self.escape()?);
            } else {
                break;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn string(&mut self, quote: u8) -> Option<String> {
        let mut out = String::new();
        loop {
            let c = self.src[self.pos..].chars().next()?;
            self.pos += c.len_utf8();
            match c {
                '\\' if self.eat(b'\n') => {}
                '\\' => out.push(self.escape()?),
                '\n' => return None,
                c if c == quote as char => return Some(out),
                c => out.push(c),
            }
        }
    }

    /// The character after a backslash.
    fn escape(&mut self) -> Option<char> {
        let rest = &self.src[self.pos..];
        let digits = rest
            .bytes()
            .take(6)
            .take_while(u8::is_ascii_hexdigit)
            .count();
        if digits == 0 {
            let c = rest.chars().next().filter(|&c| c != '\n')?;
            self.pos += c.len_utf8();
            return Some(c);
        }
        let code = u32::from_str_radix(&rest[..digits], 16).ok()?;
        self.pos += digits;
        if matches!(self.peek(), Some(b' ' | b'\t' | b'\n')) {
            self.pos += 1;
        }
        Some(
            char::from_u32(code)
                .filter(|&c| c != '\0')
                .unwrap_or('\u{FFFD}'),
        )
    }
}

impl Nth {
    /// `:first-of-type` or `:last-of-type`.
    fn one(from_end: bool) -> Nth {
        Nth {
            a: 0,
            b: 1,
            from_end,
            of_type: true,
        }
    }

    fn matches(self, doc: &Document, el: NodeId) -> bool {
        let mut position = 1i32;
        let mut cur = el;
        loop {
            let next = if self.from_end {
                doc.next_element_sibling(cur)
            } else {
                doc.prev_element_sibling(cur)
            };
            let Some(n) = next else { break };
            cur = n;
            let same = doc.tag(n) == doc.tag(el) && doc.namespace(n) == doc.namespace(el);
            position += (!self.of_type || same) as i32;
        }
        let offset = position.saturating_sub(self.b);
        if self.a == 0 {
            offset == 0
        } else {
            offset % self.a == 0 && offset / self.a >= 0
        }
    }
}

/// Parses `odd`, `even`, `3`, `2n+1`, `-n + 3`.
fn an_plus_b(text: &str) -> Option<(i32, i32)> {
    let text = text.trim().to_ascii_lowercase();
    match text.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let Some((a, b)) = text.split_once('n') else {
        return Some((0, text.parse().ok()?));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        a => a.parse().ok()?,
    };
    let b: String = b.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let b = if b.is_empty() {
        0
    } else if b.starts_with(['+', '-']) {
        b.parse().ok()?
    } else {
        return None;
    };
    Some((a, b))
}

impl State {
    fn matches(self, doc: &Document, el: NodeId) -> bool {
        use lean_dom::atoms as a;
        if !doc.is_html_element(el) {
            return false;
        }
        let tag = doc.tag(el);
        let has = |name| doc.attr(el, name).is_some();
        let field = matches!(tag, Some(a::INPUT | a::SELECT | a::TEXTAREA));
        let control =
            field || matches!(tag, Some(a::BUTTON | a::FIELDSET | a::OPTION | a::OPTGROUP));
        match self {
            State::Checked => match tag {
                Some(a::INPUT) => has(a::CHECKED),
                Some(a::OPTION) => has(a::SELECTED),
                _ => false,
            },
            State::Disabled => control && is_disabled(doc, el),
            State::Enabled => control && !is_disabled(doc, el),
            State::Required => field && has(a::REQUIRED),
            State::Optional => field && !has(a::REQUIRED),
            State::Link => matches!(tag, Some(a::A | a::AREA)) && has(a::HREF),
            State::PlaceholderShown => {
                has(a::PLACEHOLDER) && doc.attr(el, a::VALUE).unwrap_or("").is_empty()
            }
        }
    }
}

/// Disabled itself or by a `fieldset` around it.
fn is_disabled(doc: &Document, el: NodeId) -> bool {
    use lean_dom::atoms as a;
    doc.attr(el, a::DISABLED).is_some()
        || (doc.tag(el) != Some(a::OPTION)
            && doc
                .ancestors(el)
                .any(|n| doc.tag(n) == Some(a::FIELDSET) && doc.attr(n, a::DISABLED).is_some()))
}

/// Whether something in the given relation to `el` matches.
fn has_related(
    doc: &Document,
    el: NodeId,
    scope: NodeId,
    combinator: Combinator,
    list: &SelectorList,
) -> bool {
    let test = |n: NodeId| doc.is_element(n) && list.matches(doc, n, scope);
    // The rest may contain more combinators, whose left ends must not leave
    // the relation; for the common single compound this is exact.
    match combinator {
        Combinator::Descendant => doc.descendants(el).any(test),
        Combinator::Child => {
            let single = list.0.iter().all(|c| c.compounds.len() == 1);
            if single {
                doc.children(el).any(test)
            } else {
                doc.descendants(el).any(test)
            }
        }
        Combinator::Next => doc.next_element_sibling(el).is_some_and(test),
        Combinator::Later => {
            let mut cur = doc.next_element_sibling(el);
            while let Some(n) = cur {
                if test(n) {
                    return true;
                }
                cur = doc.next_element_sibling(n);
            }
            false
        }
    }
}

// ----- matching -----

/// Result of matching the compounds left of a combinator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Match,
    /// Another candidate further up or left may still match.
    Fail,
    /// No candidate further up can match either. This keeps chains of
    /// descendant combinators from backtracking exponentially.
    FailAll,
}

impl SelectorList {
    /// The id, if the whole selector is a single `#id`.
    pub fn as_id(&self) -> Option<Atom> {
        match self.0.as_slice() {
            [c] if c.compounds.len() == 1 => match c.compounds[0].as_slice() {
                [Simple::Id(id)] => Some(*id),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the element matches. `scope` is what `:scope` refers to.
    pub fn matches(&self, doc: &Document, el: NodeId, scope: NodeId) -> bool {
        self.0.iter().any(|c| c.matches(doc, el, scope))
    }

    /// Whether [`search`](SelectorList::search) will ask for ids.
    pub fn has_id(&self) -> bool {
        let is_id = |s: &Simple| matches!(s, Simple::Id(_));
        self.0
            .iter()
            .any(|c| c.compounds.iter().flatten().any(is_id))
    }

    /// Calls `found` for the matching elements below `root` in document order,
    /// until it returns false. `ids` tells the only element with an id in the
    /// tree of `root`; see [`Lookup`].
    pub fn search(
        &self,
        doc: &Document,
        root: NodeId,
        mut ids: impl FnMut(Atom) -> Lookup,
        mut found: impl FnMut(NodeId) -> bool,
    ) {
        if let [c] = self.0.as_slice() {
            if let ([compound], true) = (c.compounds.as_slice(), c.combinators.is_empty()) {
                if let [Simple::Type(exact, lower)] = compound.as_slice() {
                    let (exact, lower) = (*exact, *lower);
                    // Two loops, as this one is worth it.
                    if exact == lower {
                        walk(doc, root, |n| doc.tag(n) != Some(lower) || found(n));
                    } else {
                        walk(doc, root, |n| {
                            let name = if doc.is_html_element(n) { lower } else { exact };
                            doc.tag(n) != Some(name) || found(n)
                        });
                    }
                    return;
                }
            }
        }
        if !self.has_id() {
            walk(doc, root, |n| {
                doc.tag(n).is_none() || !self.matches(doc, n, root) || found(n)
            });
            return;
        }
        // Where the matches of each selector can be. Ids are few and known, so
        // most selectors with one need no look at the rest of the document.
        let mut area = None;
        let mut live = 0;
        let dead = |place: &Place| matches!(place, Place::Nowhere);
        let places: Vec<Place> = if doc.quirks_mode() == QuirksMode::Quirks {
            Vec::new()
        } else {
            self.0.iter().map(|c| c.place(&mut ids)).collect()
        };
        for place in &places {
            if !dead(place) {
                live += 1;
                area = Some(place);
            }
        }
        if live == 0 && !places.is_empty() {
            return;
        }
        let test = |n: NodeId| {
            self.0
                .iter()
                .enumerate()
                .any(|(i, c)| !places.get(i).is_some_and(dead) && c.matches(doc, n, root))
        };
        match area.filter(|_| live == 1) {
            Some(&Place::At(e)) => {
                if e != root && contains(doc, root, e) && test(e) {
                    found(e);
                }
            }
            Some(&Place::Below(e)) if e == root || contains(doc, root, e) => {
                walk(doc, e, |n| doc.tag(n).is_none() || !test(n) || found(n));
            }
            Some(&Place::Below(e)) if !contains(doc, e, root) => {}
            _ => walk(doc, root, |n| doc.tag(n).is_none() || !test(n) || found(n)),
        }
    }
}

/// Which element has an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// There may be several, or nobody knows.
    Unknown,
    Nobody,
    Only(NodeId),
}

/// Where the elements are that a selector can match.
#[derive(Clone, Copy, Debug)]
enum Place {
    Anywhere,
    Nowhere,
    At(NodeId),
    Below(NodeId),
}

/// Calls `f` for everything below `root` in document order, until it returns
/// false.
#[inline(always)]
fn walk(doc: &Document, root: NodeId, mut f: impl FnMut(NodeId) -> bool) {
    let mut next = doc.first_child(root);
    while let Some(node) = next {
        if !f(node) {
            return;
        }
        next = doc.first_child(node).or_else(|| {
            let mut at = node;
            loop {
                if at == root {
                    return None;
                }
                match doc.next_sibling(at) {
                    None => at = doc.parent(at)?,
                    next => return next,
                }
            }
        });
    }
}

fn contains(doc: &Document, root: NodeId, node: NodeId) -> bool {
    root == node || doc.ancestors(node).any(|n| n == root)
}

impl Complex {
    #[inline(always)]
    fn matches(&self, doc: &Document, el: NodeId, scope: NodeId) -> bool {
        let last = self.compounds.len() - 1;
        matches_compound(&self.compounds[last], doc, el, scope)
            && matches_left(self, last, doc, el, scope) == Outcome::Match
    }

    fn place(&self, ids: &mut impl FnMut(Atom) -> Lookup) -> Place {
        let mut place = Place::Anywhere;
        let mut inside = true;
        for (i, compound) in self.compounds.iter().enumerate().rev() {
            if let Some(combinator) = self.combinators.get(i) {
                inside &= matches!(combinator, Combinator::Child | Combinator::Descendant);
            }
            for simple in compound {
                let Simple::Id(id) = simple else { continue };
                match ids(*id) {
                    Lookup::Nobody => return Place::Nowhere,
                    Lookup::Only(e) if matches!(place, Place::Anywhere) && inside => {
                        place = if i + 1 == self.compounds.len() {
                            Place::At(e)
                        } else {
                            Place::Below(e)
                        };
                    }
                    _ => {}
                }
            }
        }
        place
    }
}

/// Matches everything left of compound `at`, which already matches `el`.
fn matches_left(c: &Complex, at: usize, doc: &Document, el: NodeId, scope: NodeId) -> Outcome {
    if at == 0 {
        return Outcome::Match;
    }
    let left = &c.compounds[at - 1];
    let try_at = |n: NodeId| {
        if matches_compound(left, doc, n, scope) {
            matches_left(c, at - 1, doc, n, scope)
        } else {
            Outcome::Fail
        }
    };
    match c.combinators[at - 1] {
        Combinator::Child => doc.parent_element(el).map_or(Outcome::FailAll, try_at),
        Combinator::Next => doc.prev_element_sibling(el).map_or(Outcome::Fail, try_at),
        Combinator::Descendant => {
            let mut cur = el;
            while let Some(p) = doc.parent_element(cur) {
                match try_at(p) {
                    Outcome::Fail => cur = p,
                    done => return done,
                }
            }
            Outcome::FailAll
        }
        Combinator::Later => {
            let mut cur = el;
            while let Some(p) = doc.prev_element_sibling(cur) {
                match try_at(p) {
                    Outcome::Fail => cur = p,
                    done => return done,
                }
            }
            Outcome::Fail
        }
    }
}

fn matches_compound(simples: &[Simple], doc: &Document, el: NodeId, scope: NodeId) -> bool {
    simples.iter().all(|s| match s {
        Simple::Type(exact, lower) => {
            let name = if doc.is_html_element(el) {
                lower
            } else {
                exact
            };
            doc.tag(el) == Some(*name)
        }
        Simple::Id(id) => {
            doc.id(el) == Some(*id)
                || (doc.quirks_mode() == QuirksMode::Quirks
                    && doc
                        .id(el)
                        .is_some_and(|a| doc.atom_str(a).eq_ignore_ascii_case(doc.atom_str(*id))))
        }
        Simple::Class(class) => has_class(doc, el, *class),
        Simple::Attr(test) => test.matches(doc, el),
        Simple::Root => doc.is_root_element(el),
        Simple::Scope => el == scope || (scope == doc.root() && doc.is_root_element(el)),
        Simple::Empty => doc.is_empty(el),
        Simple::FirstChild => doc.prev_element_sibling(el).is_none(),
        Simple::LastChild => doc.next_element_sibling(el).is_none(),
        Simple::Not(list) => !list.matches(doc, el, scope),
        Simple::Is(list) => list.matches(doc, el, scope),
        Simple::Nth(nth) => nth.matches(doc, el),
        Simple::Has(list) => list
            .iter()
            .any(|(c, rest)| has_related(doc, el, scope, *c, rest)),
        Simple::State(state) => state.matches(doc, el),
        Simple::Defined(custom) => is_defined(doc, el, custom),
        Simple::Never => false,
        Simple::Live(state, live) => match state {
            LiveState::Modal => live.is_modal(el),
            LiveState::Popover => live.is_popover(el),
            LiveState::Focus => live.focused() == Some(el),
            LiveState::FocusWithin => live.has_focus_within(doc, el),
        },
    })
}

/// Class test that follows the document's quirks mode.
/// `:defined`: any element but one with the name of a custom element that has no
/// definition yet.
pub(crate) fn is_defined(doc: &Document, el: NodeId, custom: &FastSet<Atom>) -> bool {
    let Some(tag) = doc.tag(el).filter(|_| doc.is_html_element(el)) else {
        return true;
    };
    !doc.atom_str(tag).contains('-') || custom.contains(&tag)
}

pub(crate) fn has_class(doc: &Document, el: NodeId, class: Atom) -> bool {
    doc.has_class(el, class)
        || (doc.quirks_mode() == QuirksMode::Quirks
            && doc.has_class_ignore_case(el, doc.atom_str(class)))
}

impl AttrTest {
    fn matches(&self, doc: &Document, el: NodeId) -> bool {
        let name = if doc.is_html_element(el) {
            self.lower
        } else {
            self.name
        };
        let Some(value) = doc.attr(el, name) else {
            return false;
        };
        if self.op == AttrOp::Exists {
            return true;
        }
        if self.ignore_case {
            self.test(
                &value.to_ascii_lowercase(),
                &self.value.to_ascii_lowercase(),
            )
        } else {
            self.test(value, &self.value)
        }
    }

    fn test(&self, have: &str, want: &str) -> bool {
        // An empty operand never matches the substring operators.
        match self.op {
            AttrOp::Exists => true,
            AttrOp::Equals => have == want,
            AttrOp::Word => !want.is_empty() && have.split_ascii_whitespace().any(|w| w == want),
            AttrOp::Dash => have
                .strip_prefix(want)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-')),
            AttrOp::Prefix => !want.is_empty() && have.starts_with(want),
            AttrOp::Suffix => !want.is_empty() && have.ends_with(want),
            AttrOp::Contains => !want.is_empty() && have.contains(want),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(html: &str, selector: &str) -> usize {
        let mut doc = lean_dom::parse_html(html.as_bytes(), None);
        let list = parse(selector, &mut doc, &FastSet::default(), &Rc::default()).unwrap();
        let all = |list: &SelectorList, ids: &dyn Fn(Atom) -> Lookup| {
            let mut found = Vec::new();
            list.search(&doc, doc.root(), ids, |n| {
                found.push(n);
                true
            });
            found
        };
        let slow = all(&list, &|_| Lookup::Unknown);
        let quick = all(&list, &|id| {
            let mut with = doc.descendants(doc.root()).filter(|&n| doc.id(n) == Some(id));
            match (with.next(), with.next()) {
                (None, _) => Lookup::Nobody,
                (Some(n), None) => Lookup::Only(n),
                _ => Lookup::Unknown,
            }
        });
        assert_eq!(slow, quick, "{selector}");
        slow.len()
    }

    #[test]
    fn combinators_and_simple_selectors() {
        let html = "<!DOCTYPE html><div id=a class='x y'><p>1</p><p class=x lang=en-GB>2</p>\
                    <span data-k='a b'><b></b></span></div><p>3</p>";
        for (selector, n) in [
            ("p", 3),
            ("P", 3),
            ("div p", 2),
            ("div > p.x", 1),
            ("p + p", 1),
            ("p ~ span", 1),
            ("#a", 1),
            (".x.y, .x", 2),
            ("[lang|=en]", 1),
            ("[data-k~=b]", 1),
            ("[data-k^='A' i]", 1),
            ("[data-k$=b][data-k*=' ']", 1),
            ("div p:first-child", 1),
            ("body > :last-child", 1),
            ("p:not(.x)", 2),
            (":is(b, span) , #zz", 2),
            ("b:empty", 1),
            (":root > body *", 6),
            ("html body div span b", 1),
            ("p:nth-child(2)", 2),
            ("p:nth-child(odd)", 1),
            ("p:nth-of-type(2n + 1)", 2),
            ("div > :nth-last-child(-n+2)", 2),
            ("p:last-of-type", 2),
            ("div:has(> span b)", 1),
            ("p:has(+ span)", 1),
            ("p:has(b)", 0),
            ("p:hover, :focus", 0),
            ("#a p", 2),
            ("#a > p + p", 1),
            ("#a b, #zz p, #a", 2),
            ("#a ~ p", 1),
            ("#a + p, #zz", 1),
            ("body #a #a", 0),
            ("body #a", 1),
            ("#a :not(#a)", 4),
        ] {
            assert_eq!(count(html, selector), n, "{selector}");
        }
    }

    #[test]
    fn rejects_unsupported_and_malformed() {
        let mut doc = Document::new();
        for bad in [
            "",
            " ",
            "p,",
            "p >",
            "> p",
            "..a",
            "#",
            "[a",
            "[a=]",
            ":unknown",
            "p::before",
            "a:not(",
            "a)",
            "[a='x]",
            ":nth-child(x)",
            "\\",
        ] {
            assert!(parse(bad, &mut doc, &FastSet::default(), &Rc::default()).is_err(), "{bad}");
        }
    }

    #[test]
    fn descendant_chains_do_not_backtrack_exponentially() {
        let mut doc = Document::new();
        let mut cur = doc.create_element("html");
        doc.append_child(doc.root(), cur).unwrap();
        for _ in 0..400 {
            let next = doc.create_element("div");
            doc.append_child(cur, next).unwrap();
            cur = next;
        }
        let list = parse(
            "p div div div div div div div div div div",
            &mut doc,
            &FastSet::default(),
            &Rc::default(),
        )
        .unwrap();
        list.search(&doc, doc.root(), |_| Lookup::Unknown, |_| panic!("a match"));
    }
}
