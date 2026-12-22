//! A small selector engine for `querySelector`, `matches` and `closest`.
//!
//! Supported: selector lists, compounds of type, `*`, `#id`, `.class`,
//! attribute selectors (all operators, `i`/`s` flags), the combinators
//! descendant, `>`, `+` and `~`, and the pseudo-classes `:root`, `:scope`,
//! `:empty`, `:first-child`, `:last-child`, `:only-child` and `:not(<list>)`,
//! `:is(<list>)`, `:where(<list>)`. Anything else is a parse error, which
//! script sees as a `SyntaxError`.

use lean_dom::{Atom, Document, NodeId, QuirksMode};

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
    Not(SelectorList),
    Is(SelectorList),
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
}

/// Parses a selector list, interning its names in `doc`.
pub(crate) fn parse(src: &str, doc: &mut Document) -> Result<SelectorList, String> {
    let mut p = Parser { src, pos: 0, doc };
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
        self.0.iter().any(|c| {
            let last = c.compounds.len() - 1;
            matches_compound(&c.compounds[last], doc, el, scope)
                && matches_left(c, last, doc, el, scope) == Outcome::Match
        })
    }

    /// The matching elements below `root` in document order.
    pub fn query<'a>(
        &'a self,
        doc: &'a Document,
        root: NodeId,
    ) -> impl Iterator<Item = NodeId> + 'a {
        doc.descendants(root)
            .filter(move |&n| doc.is_element(n) && self.matches(doc, n, root))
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
    })
}

/// Class test that follows the document's quirks mode.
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
        let list = parse(selector, &mut doc).unwrap();
        list.query(&doc, doc.root()).count()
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
            ":hover",
            "p::before",
            "a:not(",
            "a)",
            "[a='x]",
            ":nth-child(2)",
            "\\",
        ] {
            assert!(parse(bad, &mut doc).is_err(), "{bad}");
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
        let list = parse("p div div div div div div div div div div", &mut doc).unwrap();
        assert_eq!(list.query(&doc, doc.root()).count(), 0);
    }
}
