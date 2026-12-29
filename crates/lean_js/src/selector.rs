//! A small selector engine for `querySelector`, `matches` and `closest`.
//!
//! Supported: selector lists, compounds of type, `*`, `#id`, `.class`,
//! attribute selectors (all operators, `i`/`s` flags), the combinators
//! descendant, `>`, `+` and `~`, the structural pseudo-classes, `:not()`,
//! `:is()`, `:where()`, `:has()` and the states of form controls that show in
//! attributes. States that nothing here knows, such as `:visited`, never match, nor do
//! pseudo-elements. Names are those of the style engine, which
//! `tests/selectors.rs` checks. Anything else is a parse error, which script
//! sees as a `SyntaxError`.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use lean_dom::constraints::Constraint;
use lean_dom::{Atom, Document, Namespace, NodeId, QuirksMode};

use crate::events::Live;
use crate::fastmap::FastSet;
use crate::memo::{Memo, NEAR};
use crate::names::{Name, Seen};
use crate::states;

/// Nesting limit for `:not(:is(...))`.
const MAX_DEPTH: usize = 16;

/// How long a selector may be, with the longest one of each list inside, and so
/// on: matching needs a stack frame for each combinator on that way. Combinators
/// count as well as simple selectors. `lean_style` has the same two limits.
const MAX_LONG: usize = 512;
/// How much there may be in one selector with all lists inside.
const MAX_ALL: usize = 4096;

/// A parsed selector list, for one document.
#[derive(Debug)]
pub(crate) struct SelectorList {
    all: Vec<Complex>,
    /// Identifies the list in [`Memo`].
    pub number: u32,
    /// Whether matches depend on more than the document: on `:scope`, or on
    /// what has the focus.
    pub volatile: bool,
    /// Where script has asked for all matches before, or for one in vain.
    pub asked: Cell<Option<NodeId>>,
    /// When the names were looked up, those of the lists inside, too.
    seen: Seen,
}

/// Numbers for the parts of selectors that [`Memo`] has answers for.
fn numbers(count: usize) -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    NEXT.fetch_add(count as u32, Ordering::Relaxed)
}

/// The document an element is matched in, and what is known about it.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    pub doc: &'a Document,
    /// What `:scope` refers to.
    pub scope: NodeId,
    pub memo: &'a Memo,
}

/// Compounds in source order; `combinators[i]` sits between compound `i` and
/// `i + 1`.
#[derive(Debug)]
struct Complex {
    compounds: Vec<Vec<Simple>>,
    combinators: Vec<Combinator>,
    /// The number of the first compound; the others follow.
    number: u32,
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
    Type(Name, Name),
    Id(Name),
    Class(Name),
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
    /// `:nth-child(… of …)`: only siblings that match count. The number is for
    /// their places.
    NthOf(Nth, SelectorList, u32),
    /// `|name`
    NoNamespace,
    Open,
    HasSlotted,
    Lang(Vec<String>),
    /// `:dir()`: whether from right to left.
    Dir(bool),
    /// `:heading`, of any level if there are none.
    Heading(Vec<i32>),
    /// Valid, but true of nothing here.
    Never,
}

/// Pseudo-classes that are known, but that nothing here has.
const NEVER: &[&str] = &[
    "visited", "target-within", "indeterminate", "past", "future",
    "default", "autofill", "-webkit-autofill", "picture-in-picture", "local-link", "blank", "active-view-transition",
    "seeking", "buffering", "stalled", "muted", "volume-locked", "host",
];

/// No query finds pseudo-elements.
const ELEMENTS: &[&str] = &[
    "before", "after", "marker", "backdrop", "first-letter", "first-line", "placeholder",
    "selection", "file-selector-button", "details-content", "cue", "grammar-error",
    "spelling-error", "target-text", "view-transition", "checkmark", "picker-icon", "column",
    "scroll-marker", "scroll-marker-group", "search-text",
];
/// Those that take something in brackets, besides `part` and `slotted`.
const ELEMENTS_OF: &[&str] = &[
    "highlight", "cue", "cue-region", "picker", "scroll-button", "view-transition-group",
    "view-transition-image-pair", "view-transition-old", "view-transition-new",
    "view-transition-group-children",
];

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
    Constraint(Constraint, bool),
    Link,
    PlaceholderShown,
}

/// What does not show in the document.
#[derive(Clone, Copy, Debug)]
enum LiveState {
    Target,
    UserValid,
    UserInvalid,
    Fullscreen,
    Modal,
    Popover,
    Focus,
    FocusWithin,
    FocusVisible,
    Hover,
    Active,
    Playing,
    Paused,
}

#[derive(Debug)]
struct AttrTest {
    name: Name,
    lower: Name,
    op: AttrOp,
    value: String,
    ignore_case: bool,
    /// `*|name`
    any_namespace: bool,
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

/// CSS pseudo-elements that also accept a single colon.
pub(crate) fn legacy_pseudo_element(name: &str) -> bool {
    matches!(name, "before" | "after" | "first-line" | "first-letter")
}

/// Restrictions inherited by logical pseudo-classes in both selector parsers.
#[derive(Clone, Copy, Default)]
pub(crate) struct Restrictions {
    pub part: bool,
    pub compound: bool,
    pub in_has: bool,
}

impl Restrictions {
    pub fn allows(self, name: &str) -> bool {
        if self.in_has && name == "has" {
            return false;
        }
        // A part exposes states, never the structure of the shadow tree.
        !self.part || matches!(name,
            "is" | "where" | "not" | "lang" | "dir" | "state" | "hover" | "active"
            | "focus" | "focus-visible" | "focus-within" | "disabled" | "enabled" | "checked"
            | "indeterminate" | "default" | "required" | "optional" | "valid" | "invalid"
            | "user-valid" | "user-invalid" | "read-only" | "read-write" | "in-range"
            | "out-of-range" | "placeholder-shown" | "autofill" | "open" | "modal"
            | "popover-open" | "defined" | "link" | "any-link" | "visited" | "fullscreen"
            | "playing" | "paused" | "muted" | "seeking" | "buffering" | "stalled"
            | "volume-locked" | "picture-in-picture" | "target" | "past" | "future"
            | "active-view-transition" | "active-view-transition-type")
    }

    pub fn nested(mut self, name: &str) -> Self {
        match name {
            // A relative selector list has its own combinators, even inside :host().
            "has" => {
                self.in_has = true;
                self.compound = false;
            }
            "host" | "host-context" | "slotted" => self.compound = true,
            _ => {}
        }
        self
    }
}


/// CSS View Transitions 2 excludes reserved names from <view-transition-type>.
pub(crate) fn transition_type(value: &str) -> Option<()> {
    let reserved = ["none", "default", "initial", "inherit", "unset", "revert", "revert-layer"];
    if value.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("-ua-"))
        || reserved.iter().any(|name| value.eq_ignore_ascii_case(name))
    {
        return None;
    }
    Some(())
}

struct Parser<'a, 'd> {
    src: &'a str,
    pos: usize,
    custom: &'d FastSet<Atom>,
    live: &'d Rc<Live>,
    volatile: bool,
    /// The last compound ends in a pseudo-element, so nothing may follow.
    ended: bool,
    limits: Restrictions,
    /// What there is so far of the selector of the outermost list.
    all: usize,
    /// The longest one inside of the one that is being read, see [`MAX_LONG`].
    long: usize,
    /// A limit was passed. Also a forgiving list does not forgive that.
    too_much: bool,
}

/// A name as written, and lowercased.
fn names(name: &str) -> (Name, Name) {
    (Name::new(name), Name::new(&name.to_ascii_lowercase()))
}

/// Comments separate tokens but never create a descendant combinator.
pub(crate) fn comments(mut rest: &str) -> &str {
    while let Some(body) = rest.strip_prefix("/*") {
        rest = body.split_once("*/").map_or("", |(_, after)| after);
    }
    rest
}

/// CSS Syntax §3.3, before either list parser reads strings or skips branches.
pub(crate) fn selector_lines(text: &str) -> Cow<'_, str> {
    if !text.contains(['\r', '\x0c', '\0']) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['\r', '\x0c', '\0']) {
        out.push_str(&rest[..at]);
        out.push(if rest.as_bytes()[at] == 0 { char::REPLACEMENT_CHARACTER } else { '\n' });
        rest = &rest[at + if rest[at..].starts_with("\r\n") { 2 } else { 1 }..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// A wildcard or empty namespace prefix, for both types and attributes.
/// Only comments may intervene between tokens here, never whitespace.
pub(crate) fn namespace_prefix(text: &str) -> Option<(bool, &str)> {
    let (any, rest) = match text.strip_prefix('*') {
        Some(after) => (true, comments(after)),
        None => (false, text),
    };
    Some((any, comments(rest.strip_prefix('|')?)))
}

/// Skip CSS whitespace and comments, reporting only actual whitespace.
pub(crate) fn spacing(mut rest: &str) -> (&str, bool) {
    let mut spaced = false;
    loop {
        rest = comments(rest);
        let trimmed = rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
        if trimmed.len() == rest.len() {
            return (rest, spaced);
        }
        spaced = true;
        rest = trimmed;
    }
}

/// One signed integer token in :heading(). The caller checks the separator.
pub(crate) fn heading_integer(text: &str) -> Option<&str> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let len = digits.bytes().take_while(u8::is_ascii_digit).count();
    (len != 0).then(|| &text[..text.len() - digits.len() + len])
}

/// Find a list separator outside strings, escapes, comments and nested blocks.
/// At EOF the DOM allows implicit closers; CSSOM checks for a real delimiter.
pub(crate) fn branch_end(text: &str) -> Option<usize> {
    let mut open = Vec::new();
    let mut rest = text;
    let mut quote = None;
    loop {
        if quote.is_none() {
            rest = comments(rest);
        }
        let Some(c) = rest.chars().next() else {
            return Some(text.len());
        };
        let index = text.len() - rest.len();
        rest = &rest[c.len_utf8()..];
        match c {
            '\\' => {
                let mut chars = rest.chars();
                chars.next();
                rest = chars.as_str();
            }
            _ if quote.is_some() => {
                if quote == Some(c) || matches!(c, '\n' | '\r' | '\x0c') {
                    quote = None;
                }
            }
            '"' | '\'' => quote = Some(c),
            '(' => open.push(')'),
            '[' => open.push(']'),
            '{' => open.push('}'),
            ',' | ')' if open.is_empty() => return Some(index),
            ')' | ']' | '}' => {
                if open.pop() != Some(c) {
                    return None;
                }
            }
            _ => {}
        }
    }
}

/// Parses a selector list and looks up its names in `doc`. `custom` has the names
/// of the defined custom elements; if one is added, a list with `:defined` in
/// it has to be parsed again.
pub(crate) fn parse(
    src: &str,
    doc: &Document,
    custom: &FastSet<Atom>,
    live: &Rc<Live>,
) -> Result<SelectorList, String> {
    let lines = selector_lines(src);
    let mut p = Parser {
        src: &lines,
        pos: 0,
        custom,
        live,
        volatile: false,
        ended: false,
        limits: Restrictions::default(),
        all: 0,
        long: 0,
        too_much: false,
    };
    match p.list(0) {
        Some(list) if p.pos == lines.len() && !p.too_much => {
            list.look_up(doc);
            Ok(list)
        }
        _ if p.too_much => Err("the selector is too long".into()),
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

    /// A closing bracket. The end of the text closes all that is open.
    fn close(&mut self, bracket: u8) -> bool {
        self.eat(bracket) || self.pos == self.src.len()
    }

    fn comments(&mut self) {
        if self.peek() == Some(b'/') {
            self.pos = self.src.len() - comments(&self.src[self.pos..]).len();
        }
    }

    /// Skips whitespace; returns whether there was any.
    fn space(&mut self) -> bool {
        let (rest, spaced) = spacing(&self.src[self.pos..]);
        self.pos = self.src.len() - rest.len();
        spaced
    }

    fn list(&mut self, depth: usize) -> Option<SelectorList> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut list = Vec::new();
        loop {
            if depth == 0 {
                self.all = 0;
            }
            self.space();
            list.push(self.complex(depth)?);
            if !self.eat(b',') {
                return Some(self.made(list));
            }
        }
    }

    /// The list of `:is()`: what is not valid in it is left out.
    fn forgiving_list(&mut self, depth: usize) -> Option<SelectorList> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut list = Vec::new();
        loop {
            self.space();
            let (start, all, long) = (self.pos, self.all, self.long);
            match self.complex(depth) {
                Some(complex) if matches!(self.peek(), None | Some(b',' | b')')) => {
                    list.push(complex);
                }
                _ if self.too_much => return None,
                _ => {
                    (self.pos, self.all, self.long) = (start, all, long);
                    self.skip()?;
                }
            }
            if !self.eat(b',') {
                return Some(self.made(list));
            }
        }
    }

    /// Goes to the next comma or bracket that closes what is around.
    fn skip(&mut self) -> Option<()> {
        self.pos += branch_end(&self.src[self.pos..])?;
        Some(())
    }

    fn made(&self, all: Vec<Complex>) -> SelectorList {
        SelectorList {
            all,
            number: numbers(1),
            // Inner lists may be marked for what came before them, which is
            // of no matter: only the whole one is asked.
            volatile: self.volatile,
            asked: Cell::new(None),
            seen: Seen::default(),
        }
    }

    fn complex(&mut self, depth: usize) -> Option<Complex> {
        if depth == 0 {
            self.limits = Restrictions::default();
        }
        self.ended = self.limits.part;
        if self.ended && self.peek() != Some(b':') {
            return None;
        }
        // Those inside of this one count from here.
        let beside = std::mem::take(&mut self.long);
        let mut own = 0;
        let mut compounds = vec![self.compound(depth, &mut own)?];
        let mut combinators = Vec::new();
        loop {
            let spaced = self.space();
            let combinator = match self.peek() {
                None | Some(b',' | b')') => break,
                _ if self.ended || self.limits.compound => return None,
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
            self.count(&mut own)?;
            compounds.push(self.compound(depth, &mut own)?);
        }
        self.long = beside.max(own + self.long);
        if self.long > MAX_LONG {
            self.too_much = true;
            return None;
        }
        Some(Complex {
            number: numbers(compounds.len()),
            compounds,
            combinators,
        })
    }

    /// Counts a simple selector or a combinator of the selector that has `own`.
    fn count(&mut self, own: &mut usize) -> Option<()> {
        *own += 1;
        self.all += 1;
        self.too_much |= self.all > MAX_ALL || *own + self.long > MAX_LONG;
        (!self.too_much).then_some(())
    }

    fn compound(&mut self, depth: usize, own: &mut usize) -> Option<Vec<Simple>> {
        let mut out = Vec::new();
        let prefix = namespace_prefix(&self.src[self.pos..]);
        if let Some((any, rest)) = prefix {
            self.pos = self.src.len() - rest.len();
            self.count(own)?;
            if !any {
                out.push(Simple::NoNamespace);
            }
        }
        let universal = self.eat(b'*');
        if prefix.is_some() && !universal && !self.at_ident() {
            return None;
        }
        if !universal && self.at_ident() {
            let name = self.ident()?;
            let (exact, lower) = names(&name);
            out.push(Simple::Type(exact, lower));
        }
        if universal || !out.is_empty() {
            self.count(own)?;
        }
        loop {
            self.comments();
            if matches!(self.peek(), Some(b'#' | b'.' | b'[' | b':')) {
                self.count(own)?;
            }
            match self.peek() {
                Some(b'#' | b'.' | b'[') if self.ended => return None,
                Some(b'#') => {
                    self.pos += 1;
                    let id = self.name(true)?;
                    out.push(Simple::Id(Name::new(&id)));
                }
                Some(b'.') => {
                    self.pos += 1;
                    self.comments();
                    let class = self.ident()?;
                    out.push(Simple::Class(Name::new(&class)));
                }
                Some(b'[') => {
                    self.pos += 1;
                    out.push(self.attribute()?);
                }
                Some(b':') => {
                    self.pos += 1;
                    self.comments();
                    if self.eat(b':') {
                        self.comments();
                        let name = self.ident()?.to_ascii_lowercase();
                        out.push(self.pseudo_element(depth, &name)?);
                    } else {
                        self.pseudo(depth, &mut out)?;
                    }
                }
                _ => break,
            }
        }
        (universal || !out.is_empty()).then_some(out)
    }

    fn pseudo(&mut self, depth: usize, out: &mut Vec<Simple>) -> Option<()> {
        let name = self.ident()?.to_ascii_lowercase();
        let of_user = ["hover", "active", "focus", "focus-visible", "focus-within"];
        let old = legacy_pseudo_element(&name);
        if (!old && !self.limits.allows(&name))
            || (self.ended && !self.limits.part && !of_user.contains(&name.as_str()))
        {
            return None;
        }
        let simple = match name.as_str() {
            _ if old => self.pseudo_element(depth, &name)?,
            _ if self.peek() == Some(b'(') => {
                let outer = self.limits;
                self.limits = outer.nested(&name);
                let result = self.functional(depth, &name);
                self.limits = outer;
                result?
            },
            "root" => Simple::Root,
            "scope" => {
                self.volatile = true;
                Simple::Scope
            }
            "empty" => Simple::Empty,
            "first-child" => Simple::FirstChild,
            "last-child" => Simple::LastChild,
            "only-child" => {
                out.push(Simple::FirstChild);
                Simple::LastChild
            }
            "first-of-type" => Simple::Nth(Nth::one(false)),
            "last-of-type" => Simple::Nth(Nth::one(true)),
            "only-of-type" => {
                out.push(Simple::Nth(Nth::one(false)));
                Simple::Nth(Nth::one(true))
            }
            "checked" => Simple::State(State::Checked),
            "disabled" => Simple::State(State::Disabled),
            "enabled" => Simple::State(State::Enabled),
            "required" => Simple::State(State::Constraint(Constraint::Required, true)),
            "optional" => Simple::State(State::Constraint(Constraint::Required, false)),
            "read-write" => Simple::State(State::Constraint(Constraint::Writable, true)),
            "read-only" => Simple::State(State::Constraint(Constraint::Writable, false)),
            "in-range" => Simple::State(State::Constraint(Constraint::InRange, true)),
            "out-of-range" => Simple::State(State::Constraint(Constraint::InRange, false)),
            "valid" => Simple::State(State::Constraint(Constraint::Valid, true)),
            "invalid" => Simple::State(State::Constraint(Constraint::Valid, false)),
            "link" | "any-link" | "-webkit-any-link" => Simple::State(State::Link),
            "defined" => Simple::Defined(Rc::new(self.custom.clone())),
            "placeholder-shown" => Simple::State(State::PlaceholderShown),
            "modal" => Simple::Live(LiveState::Modal, self.live.clone()),
            "popover-open" => Simple::Live(LiveState::Popover, self.live.clone()),
            "playing" => Simple::Live(LiveState::Playing, self.live.clone()),
            "paused" => Simple::Live(LiveState::Paused, self.live.clone()),
            "focus" => Simple::Live(LiveState::Focus, self.live.clone()),
            "focus-within" => Simple::Live(LiveState::FocusWithin, self.live.clone()),
            "focus-visible" => Simple::Live(LiveState::FocusVisible, self.live.clone()),
            "hover" => Simple::Live(LiveState::Hover, self.live.clone()),
            "active" => Simple::Live(LiveState::Active, self.live.clone()),
            "target" => Simple::Live(LiveState::Target, self.live.clone()),
            "user-valid" => Simple::Live(LiveState::UserValid, self.live.clone()),
            "user-invalid" => Simple::Live(LiveState::UserInvalid, self.live.clone()),
            "fullscreen" | "-webkit-full-screen" => {
                Simple::Live(LiveState::Fullscreen, self.live.clone())
            }
            "open" => Simple::Open,
            "has-slotted" => Simple::HasSlotted,
            "heading" => Simple::Heading(Vec::new()),
            name if NEVER.contains(&name) => Simple::Never,
            _ => return None,
        };
        self.volatile |= matches!(
            simple,
            Simple::Live(..) | Simple::Dir(_) | Simple::HasSlotted
        );
        out.push(simple);
        Some(())
    }

    /// A pseudo-class with something in brackets.
    fn functional(&mut self, depth: usize, name: &str) -> Option<Simple> {
        self.pos += 1;
        let simple = match name {
            "not" => Simple::Not(self.list(depth + 1)?),
            "is" | "where" | "-webkit-any" => Simple::Is(self.forgiving_list(depth + 1)?),
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                let (a, b, consumed, of) = nth_argument(&self.src[self.pos..])?;
                self.pos += consumed;
                let nth = Nth {
                    a,
                    b,
                    from_end: name.contains("last"),
                    of_type: name.ends_with("type"),
                };
                if of {
                    if nth.of_type {
                        return None;
                    }
                    Simple::NthOf(nth, self.list(depth + 1)?, numbers(1))
                } else {
                    Simple::Nth(nth)
                }
            }
            "has" => {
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
                    list.push((combinator, self.made(vec![complex])));
                    if !self.eat(b',') {
                        break Simple::Has(list);
                    }
                }
            }
            "lang" => {
                let mut ranges = Vec::new();
                loop {
                    self.space();
                    ranges.push(match self.peek()? {
                        quote @ (b'"' | b'\'') => {
                            self.pos += 1;
                            self.string(quote)?
                        }
                        _ => self.ident()?,
                    });
                    self.space();
                    if !self.eat(b',') {
                        break Simple::Lang(ranges);
                    }
                }
            }
            "dir" => {
                self.space();
                match self.ident()?.to_ascii_lowercase().as_str() {
                    "rtl" => Simple::Dir(true),
                    "ltr" => Simple::Dir(false),
                    // Allowed, but nothing has it.
                    _ => Simple::Never,
                }
            }
            "heading" => {
                let mut levels = Vec::new();
                loop {
                    self.space();
                    let token = heading_integer(&self.src[self.pos..])?;
                    // An overflowing integer is valid but, like zero, cannot match.
                    levels.push(token.parse().unwrap_or(0));
                    self.pos += token.len();
                    self.space();
                    if !self.eat(b',') {
                        break Simple::Heading(levels);
                    }
                }
            }
            // The host of a shadow tree is in none of the trees that are
            // searched.
            "host" | "host-context" => {
                self.one_compound(depth)?;
                Simple::Never
            }
            "state" => {
                self.space();
                self.ident()?;
                Simple::Never
            }
            "active-view-transition-type" => {
                self.space();
                if !self.eat(b'*') {
                    loop {
                        transition_type(&self.ident()?)?;
                        self.space();
                        if !self.eat(b',') {
                            break;
                        }
                        self.space();
                    }
                }
                Simple::Never
            }
            _ => return None,
        };
        self.space();
        self.close(b')').then_some(simple)
    }

    fn one_compound(&mut self, depth: usize) -> Option<()> {
        if depth >= MAX_DEPTH {
            return None;
        }
        self.space();
        let beside = std::mem::take(&mut self.long);
        let mut own = 0;
        self.compound(depth + 1, &mut own)?;
        self.long = beside.max(own + self.long);
        (!self.ended).then_some(())
    }

    /// Something that is in brackets and of no matter here.
    fn anything(&mut self) -> Option<Simple> {
        self.space();
        let start = self.pos;
        self.skip()?;
        while self.eat(b',') {
            self.skip()?;
        }
        (self.pos > start).then_some(Simple::Never)
    }

    /// What follows `::`.
    fn pseudo_element(&mut self, depth: usize, name: &str) -> Option<Simple> {
        if depth > 0 || (self.ended && matches!(name, "part" | "slotted")) {
            return None;
        }
        if self.eat(b'(') {
            match name {
                "slotted" => self.one_compound(depth)?,
                "part" => {
                    self.space();
                    self.ident()?;
                    self.space();
                    while self.at_ident() {
                        self.ident()?;
                        self.space();
                    }
                }
                _ if ELEMENTS_OF.contains(&name) => {
                    self.anything()?;
                }
                _ => return None,
            }
            self.space();
            if !self.close(b')') {
                return None;
            }
        } else if !ELEMENTS.contains(&name) && !name.starts_with("-webkit-") {
            return None;
        }
        self.limits.part = name == "part";
        self.ended = true;
        Some(Simple::Never)
    }

    fn attribute(&mut self) -> Option<Simple> {
        self.space();
        let any_namespace = if let Some((any, rest)) = namespace_prefix(&self.src[self.pos..]) {
            self.pos = self.src.len() - rest.len();
            any
        } else {
            false
        };
        let name = self.ident()?;
        let (name, lower) = names(&name);
        self.space();
        let mut test = AttrTest {
            name,
            lower,
            op: AttrOp::Exists,
            value: String::new(),
            ignore_case: false,
            any_namespace,
        };
        if self.close(b']') {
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
        self.close(b']').then(|| Simple::Attr(Box::new(test)))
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
            self.name(false)
        } else {
            None
        }
    }

    /// A run of name characters, with escapes resolved.
    fn name(&mut self, hash: bool) -> Option<String> {
        let mut out = String::new();
        while let Some(c) = self.src[self.pos..].chars().next() {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                out.push(c);
                self.pos += c.len_utf8();
            } else if c == '\\' {
                self.pos += 1;
                // CSS Syntax: EOF during a hash token's escape yields U+FFFD.
                // Keep the existing restrictions on non-hash identifiers.
                if hash && self.pos == self.src.len() {
                    out.push(char::REPLACEMENT_CHARACTER);
                } else {
                    out.push(self.escape()?);
                }
            } else {
                break;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn string(&mut self, quote: u8) -> Option<String> {
        let mut out = String::new();
        loop {
            let Some(c) = self.src[self.pos..].chars().next() else {
                return Some(out);
            };
            self.pos += c.len_utf8();
            match c {
                '\\' if self.pos == self.src.len() => {}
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

    // Not inlined, like the others that take long: it would only make room on
    // the stack for all the selectors that do without.
    #[inline(never)]
    fn matches(self, cx: &Place, el: NodeId) -> bool {
        let (doc, memo) = (cx.doc, cx.memo);
        let mut position = 1i32;
        if let Some(place) = memo.place(doc, el, self.of_type) {
            return self.fits(place);
        }
        let mut cur = el;
        let mut steps = 0;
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
            if self.a == 0 && position > self.b {
                return false;
            }
            steps += 1;
            if steps % NEAR == 0 && memo.walked(NEAR) {
                return self.fits(memo.find_place(doc, el, self.of_type));
            }
        }
        self.has(position)
    }

    /// The place of an element among the siblings that match. Each sibling is
    /// looked at once in all, as the places on the way are remembered.
    #[inline(never)]
    fn matches_of(self, cx: &Place, el: NodeId, list: &SelectorList, number: u32) -> bool {
        let mut way = Vec::new();
        let mut before = 0;
        let mut at = Some(el);
        while let Some(n) = at {
            if let Some(known) = cx.memo.answer((number, n)) {
                before = known;
                break;
            }
            way.push(n);
            at = if self.from_end {
                cx.doc.next_element_sibling(n)
            } else {
                cx.doc.prev_element_sibling(n)
            };
        }
        for &n in way.iter().rev() {
            before += u32::from(list.matches(cx, n));
            cx.memo.remember((number, n), before);
        }
        self.has(before as i32)
    }

    fn fits(self, (start, end): (u32, u32)) -> bool {
        self.has(if self.from_end { end } else { start } as i32)
    }

    fn has(self, position: i32) -> bool {
        let offset = i64::from(position) - i64::from(self.b);
        let step = i64::from(self.a);
        if self.a == 0 {
            offset == 0
        } else {
            offset % step == 0 && offset / step >= 0
        }
    }
}

/// Parse just the formula and optional "of", leaving the selector list intact.
/// Comments in the formula are token boundaries, even when they contain ')'.
pub(crate) fn nth_argument(text: &str) -> Option<(i32, i32, usize, bool)> {
    let mut formula = String::new();
    let mut rest = text;
    loop {
        let n = rest.find(['/', ')']).unwrap_or(rest.len());
        let chunk = &rest[..n];
        let space = |b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 12);
        let of = chunk.as_bytes().windows(2).enumerate().find(|&(i, w)| {
            w.eq_ignore_ascii_case(b"of")
                && (i > 0 && space(chunk.as_bytes()[i - 1]) || i == 0 && !formula.is_empty())
                && rest.as_bytes().get(i + 2).is_some_and(|&b| space(b) || b == b'/')
        });
        let part = &chunk[..of.map_or(n, |(i, _)| i)];
        if of.is_some() || !rest[n..].starts_with("/*") {
            let (a, b) = if formula.is_empty() {
                an_plus_b(part)?
            } else {
                formula.push_str(part);
                an_plus_b(&formula)?
            };
            let consumed = text.len() - rest.len() + part.len() + if of.is_some() { 2 } else { 0 };
            return Some((a, b, consumed, of.is_some()));
        }
        formula.push_str(part);
        formula.push(' ');
        rest = comments(&rest[n..]);
    }
}

/// Parses `odd`, `even`, `3`, `2n+1`, `-n + 3`.
pub(crate) fn an_plus_b(text: &str) -> Option<(i32, i32)> {
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c');
    let text = text.trim_matches(space);
    if text.eq_ignore_ascii_case("odd") {
        return Some((2, 1));
    }
    if text.eq_ignore_ascii_case("even") {
        return Some((2, 0));
    }
    let Some((a, b)) = text.split_once(['n', 'N']) else {
        return Some((0, text.parse().ok()?));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        a => a.parse().ok()?,
    };
    // A separate sign may be followed by whitespace, then one unsigned integer.
    let b = b.trim_start_matches(space);
    if b.is_empty() {
        return Some((a, 0));
    }
    let digits = b.strip_prefix(['+', '-'])?.trim_start_matches(space);
    if !digits.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    let magnitude = digits.parse::<i64>().ok()?;
    let b = i32::try_from(if b.starts_with('-') { -magnitude } else { magnitude }).ok()?;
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
            State::Constraint(c, on) => c.test(
                doc, el, control && is_disabled(doc, el),
                |n| State::Checked.matches(doc, n), |v| url::Url::parse(v).is_ok(),
            ) == Some(on),
            State::Link => matches!(tag, Some(a::A | a::AREA)) && has(a::HREF),
            State::PlaceholderShown => {
                has(a::PLACEHOLDER)
                    && match tag {
                        Some(a::TEXTAREA) => doc.textarea_value(el).is_empty(),
                        _ => doc.current_value(el).unwrap_or("").is_empty(),
                    }
            }
        }
    }
}

/// Disabled itself or by a `fieldset` around it.
fn is_disabled(doc: &Document, el: NodeId) -> bool {
    use lean_dom::atoms as a;
    let disabled = |n| doc.attr(n, a::DISABLED).is_some();
    if disabled(el) {
        return true;
    }
    match doc.tag(el) {
        Some(a::OPTION) => {
            return doc
                .parent(el)
                .is_some_and(|p| doc.tag(p) == Some(a::OPTGROUP) && disabled(p))
        }
        Some(a::OPTGROUP) => return false,
        _ => {}
    }
    doc.disabled_by_fieldset(el)
}

const NO: u32 = 0;
const YES: u32 = 1;

/// Whether something in the given relation to `el` matches.
#[inline(never)]
fn has_related(cx: &Place, el: NodeId, combinator: Combinator, list: &SelectorList) -> bool {
    let doc = cx.doc;
    let test = |n: NodeId| doc.is_element(n) && list.matches(cx, n);
    // The rest may contain more combinators, whose left ends must not leave
    // the relation; for the common single compound this is exact.
    match combinator {
        Combinator::Child if list.all.iter().all(|c| c.compounds.len() == 1) => {
            let question = (list.number, el);
            if let Some(answer) = cx.memo.answer(question) {
                return answer == YES;
            }
            let mut steps = 0;
            let hit = doc.children(el).inspect(|_| steps += 1).any(test);
            if steps > NEAR {
                cx.memo.remember(question, if hit { YES } else { NO });
            }
            hit
        }
        Combinator::Descendant | Combinator::Child => has_below(cx, el, list),
        Combinator::Next => doc.next_element_sibling(el).is_some_and(test),
        Combinator::Later => {
            let parent = doc.parent(el);
            let known = |last: u32| last > cx.memo.find_place(doc, el, false).0;
            if let Some(last) = parent.and_then(|p| cx.memo.answer((list.number, p))) {
                return known(last);
            }
            let mut cur = doc.next_element_sibling(el);
            let mut steps = 0;
            while let Some(n) = cur {
                if test(n) {
                    return true;
                }
                cur = doc.next_element_sibling(n);
                steps += 1;
                let Some(parent) = parent.filter(|_| steps % NEAR == 0 && cx.memo.walked(NEAR))
                else {
                    continue;
                };
                // The last one that matches is what counts for all siblings.
                let mut last = doc.last_element_child(parent);
                while let Some(n) = last.filter(|&n| !test(n)) {
                    last = doc.prev_element_sibling(n);
                    steps += 1;
                }
                let last = last.map_or(0, |n| cx.memo.find_place(doc, n, false).0);
                cx.memo.remember_walk((list.number, parent), last, steps);
                return known(last);
            }
            false
        }
    }
}

/// Whether something below `el` matches. Subtrees that were searched before
/// are not searched again.
fn has_below(cx: &Place, el: NodeId, list: &SelectorList) -> bool {
    let (doc, memo) = (cx.doc, cx.memo);
    let answer = |n: NodeId| memo.answer((list.number, n));
    if let Some(answer) = answer(el) {
        return answer == YES;
    }
    let mut steps = 0;
    let mut next = doc.first_child(el);
    let mut at = el;
    let hit = 'search: loop {
        while let Some(n) = next {
            at = n;
            steps += 1;
            if doc.is_element(n) && list.matches(cx, n) {
                // For the parent and all around it.
                at = doc.parent(n).unwrap_or(el);
                break 'search true;
            }
            next = match answer(n) {
                Some(NO) => None,
                Some(_) => break 'search true,
                None => doc.first_child(n),
            };
        }
        // Nothing below `at`.
        loop {
            if at == el {
                break 'search false;
            }
            next = doc.next_sibling(at);
            if next.is_some() {
                break;
            }
            let Some(parent) = doc.parent(at) else {
                break 'search false;
            };
            at = parent;
            if steps > NEAR && at != el {
                memo.remember((list.number, at), NO);
            }
        }
    };
    if steps > NEAR {
        if hit {
            while at != el {
                memo.remember((list.number, at), YES);
                let Some(parent) = doc.parent(at) else { break };
                at = parent;
            }
        }
        memo.remember((list.number, el), if hit { YES } else { NO });
    }
    hit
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
    /// Finds the atoms of the names, if they may be others than the last time.
    /// To be called before each use, unless the document is the same.
    #[inline]
    pub fn look_up(&self, doc: &Document) {
        if !self.seen.is_current(doc) {
            self.seen.look_up(doc, |f| self.each_name(f));
        }
    }

    #[cold]
    fn each_name(&self, f: &mut dyn FnMut(&Name)) {
        for simple in self.all.iter().flat_map(|c| &c.compounds).flatten() {
            match simple {
                Simple::Type(exact, lower) => {
                    f(exact);
                    f(lower);
                }
                Simple::Id(name) | Simple::Class(name) => f(name),
                Simple::Attr(test) => {
                    f(&test.name);
                    f(&test.lower);
                }
                Simple::Not(list) | Simple::Is(list) | Simple::NthOf(_, list, _) => list.each_name(f),
                Simple::Has(lists) => lists.iter().for_each(|(_, list)| list.each_name(f)),
                _ => {}
            }
        }
    }

    /// The id, if the whole selector is a single `#id`. It is empty if nothing
    /// in the document has it.
    pub fn as_id(&self) -> Option<Atom> {
        match self.all.as_slice() {
            [c] if c.compounds.len() == 1 => match c.compounds[0].as_slice() {
                [Simple::Id(id)] => Some(id.atom()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The name, if the whole selector is one class or one type, and if it means
    /// the same to a collection, which may be of several classes.
    pub fn as_name(&self) -> Option<(crate::collections::Kind, &str)> {
        use crate::collections::Kind;
        let [c] = self.all.as_slice() else {
            return None;
        };
        match c.compounds.as_slice() {
            [compound] => match compound.as_slice() {
                [Simple::Class(class)] if !class.text().contains(|c: char| c.is_ascii_whitespace()) => {
                    Some((Kind::Class, class.text()))
                }
                [Simple::Type(exact, _)] => Some((Kind::Type, exact.text())),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the element matches.
    pub fn matches(&self, cx: &Place, el: NodeId) -> bool {
        self.all.iter().any(|c| c.matches(cx, el))
    }

    /// Whether [`search`](SelectorList::search) will ask for ids.
    pub fn has_id(&self) -> bool {
        let is_id = |s: &Simple| matches!(s, Simple::Id(_));
        self.all
            .iter()
            .any(|c| c.compounds.iter().flatten().any(is_id))
    }

    /// Calls `found` for the matching elements below `root` in document order,
    /// until it returns false. `ids` tells the only element with an id in the
    /// tree of `root`; see [`Lookup`].
    pub fn search(
        &self,
        doc: &Document,
        memo: &Memo,
        root: NodeId,
        mut ids: impl FnMut(Atom) -> Lookup,
        mut found: impl FnMut(NodeId) -> bool,
    ) {
        let cx = Place {
            doc,
            scope: root,
            memo,
        };
        if let [c] = self.all.as_slice() {
            if let ([compound], true) = (c.compounds.as_slice(), c.combinators.is_empty()) {
                if let [Simple::Type(exact, lower)] = compound.as_slice() {
                    let (exact, lower) = (exact.atom(), lower.atom());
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
                doc.tag(n).is_none() || !self.matches(&cx, n) || found(n)
            });
            return;
        }
        // Where the matches of each selector can be. Ids are few and known, so
        // most selectors with one need no look at the rest of the document.
        let mut area = None;
        let mut live = 0;
        let dead = |place: &Area| matches!(place, Area::Nowhere);
        let places: Vec<Area> = if doc.quirks_mode() == QuirksMode::Quirks {
            Vec::new()
        } else {
            self.all.iter().map(|c| c.place(&mut ids)).collect()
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
            self.all
                .iter()
                .enumerate()
                .any(|(i, c)| !places.get(i).is_some_and(dead) && c.matches(&cx, n))
        };
        match area.filter(|_| live == 1) {
            Some(&Area::At(e)) => {
                if e != root && contains(doc, root, e) && test(e) {
                    found(e);
                }
            }
            Some(&Area::Below(e)) if e == root || contains(doc, root, e) => {
                walk(doc, e, |n| doc.tag(n).is_none() || !test(n) || found(n));
            }
            Some(&Area::Below(e)) if !contains(doc, e, root) => {}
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
enum Area {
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

pub(crate) fn contains(doc: &Document, root: NodeId, node: NodeId) -> bool {
    root == node || doc.ancestors(node).any(|n| n == root)
}

impl Complex {
    #[inline(always)]
    fn matches(&self, cx: &Place, el: NodeId) -> bool {
        let last = self.compounds.len() - 1;
        matches_compound(&self.compounds[last], cx, el)
            && matches_left(self, last, cx, el) == Outcome::Match
    }

    fn place(&self, ids: &mut impl FnMut(Atom) -> Lookup) -> Area {
        let mut place = Area::Anywhere;
        let mut inside = true;
        for (i, compound) in self.compounds.iter().enumerate().rev() {
            if let Some(combinator) = self.combinators.get(i) {
                inside &= matches!(combinator, Combinator::Child | Combinator::Descendant);
            }
            for simple in compound {
                let Simple::Id(id) = simple else { continue };
                match ids(id.atom()) {
                    Lookup::Nobody => return Area::Nowhere,
                    Lookup::Only(e) if matches!(place, Area::Anywhere) && inside => {
                        place = if i + 1 == self.compounds.len() {
                            Area::At(e)
                        } else {
                            Area::Below(e)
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
fn matches_left(c: &Complex, at: usize, cx: &Place, el: NodeId) -> Outcome {
    if at == 0 {
        return Outcome::Match;
    }
    let doc = cx.doc;
    let left = &c.compounds[at - 1];
    let try_at = |n: NodeId| {
        if matches_compound(left, cx, n) {
            matches_left(c, at - 1, cx, n)
        } else {
            Outcome::Fail
        }
    };
    let number = c.number.wrapping_add(at as u32);
    match c.combinators[at - 1] {
        Combinator::Child => doc.parent_element(el).map_or(Outcome::FailAll, try_at),
        Combinator::Next => doc.prev_element_sibling(el).map_or(Outcome::Fail, try_at),
        Combinator::Descendant => {
            let mut cur = el;
            for _ in 0..NEAR {
                let Some(p) = doc.parent_element(cur) else {
                    return Outcome::FailAll;
                };
                match try_at(p) {
                    Outcome::Fail => cur = p,
                    done => return done,
                }
            }
            matches_far(number, cx, cur, &try_at)
        }
        Combinator::Later => matches_earlier(number, cx, el, &try_at),
    }
}

/// Whether an ancestor of `far` matches. The answer holds for all that is
/// passed on the way.
#[inline(never)]
fn matches_far(
    number: u32,
    cx: &Place,
    far: NodeId,
    try_at: &dyn Fn(NodeId) -> Outcome,
) -> Outcome {
    let (doc, memo) = (cx.doc, cx.memo);
    let mut cur = far;
    let mut answer = Outcome::FailAll;
    loop {
        match memo.answer((number, cur)) {
            Some(YES) => answer = Outcome::Match,
            Some(_) => {}
            None => {
                if let Some(p) = doc.parent_element(cur) {
                    match try_at(p) {
                        Outcome::Fail => {
                            cur = p;
                            continue;
                        }
                        done => answer = done,
                    }
                }
            }
        }
        break;
    }
    let end = cur;
    cur = far;
    loop {
        memo.remember((number, cur), if answer == Outcome::Match { YES } else { NO });
        match doc.parent_element(cur) {
            Some(p) if cur != end => cur = p,
            _ => return answer,
        }
    }
}

/// Whether an earlier sibling of `el` matches.
#[inline(never)]
fn matches_earlier(
    number: u32,
    cx: &Place,
    el: NodeId,
    try_at: &dyn Fn(NodeId) -> Outcome,
) -> Outcome {
    let (doc, memo) = (cx.doc, cx.memo);
    let parent = doc.parent(el);
    let known = |first: u32| {
        if first < memo.find_place(doc, el, false).0 {
            Outcome::Match
        } else {
            Outcome::Fail
        }
    };
    if let Some(first) = parent.and_then(|p| memo.answer((number, p))) {
        return known(first);
    }
    let mut cur = el;
    let mut steps = 0;
    while let Some(p) = doc.prev_element_sibling(cur) {
        match try_at(p) {
            Outcome::Fail => cur = p,
            done => return done,
        }
        steps += 1;
        let Some(parent) = parent.filter(|_| steps % NEAR == 0 && memo.walked(NEAR))
        else {
            continue;
        };
        // The first one that matches is what counts for all siblings.
        let mut first = doc.first_element_child(parent);
        while let Some(n) = first.filter(|&n| try_at(n) != Outcome::Match) {
            first = doc.next_element_sibling(n);
            steps += 1;
        }
        let first = first.map_or(u32::MAX, |n| memo.find_place(doc, n, false).0);
        memo.remember_walk((number, parent), first, steps);
        return known(first);
    }
    Outcome::Fail
}

fn matches_compound(simples: &[Simple], cx: &Place, el: NodeId) -> bool {
    let &Place { doc, scope, .. } = cx;
    simples.iter().all(|s| match s {
        Simple::Type(exact, lower) => {
            let name = if doc.is_html_element(el) {
                lower
            } else {
                exact
            };
            name.is(doc.tag(el))
        }
        Simple::Id(id) => {
            id.is(doc.id(el))
                || (doc.quirks_mode() == QuirksMode::Quirks
                    && doc
                        .id(el)
                        .is_some_and(|a| doc.atom_str(a).eq_ignore_ascii_case(id.text())))
        }
        Simple::Class(class) => has_class(doc, el, class),
        Simple::Attr(test) => test.matches(doc, el),
        Simple::Root => doc.is_root_element(el),
        Simple::Scope => el == scope || (scope == doc.root() && doc.is_root_element(el)),
        Simple::Empty => doc.is_empty(el),
        Simple::FirstChild => doc.prev_element_sibling(el).is_none(),
        Simple::LastChild => doc.next_element_sibling(el).is_none(),
        Simple::Not(list) => !list.matches(cx, el),
        Simple::Is(list) => list.matches(cx, el),
        Simple::Nth(nth) => nth.matches(cx, el),
        Simple::Has(list) => list
            .iter()
            .any(|(c, rest)| has_related(cx, el, *c, rest)),
        Simple::State(state) => state.matches(doc, el),
        Simple::Defined(custom) => is_defined(doc, el, custom),
        Simple::NthOf(nth, list, number) => {
            list.matches(cx, el) && nth.matches_of(cx, el, list, *number)
        }
        Simple::NoNamespace => {
            doc.namespace(el) == Some(Namespace::None) && doc.namespace_uri(el).is_none()
        }
        Simple::Open => states::is_open(doc, el),
        Simple::HasSlotted => states::has_slotted(doc, el),
        Simple::Lang(ranges) => states::has_language(doc, el, ranges),
        Simple::Dir(rtl) => states::is_rtl(doc, el) == *rtl,
        Simple::Heading(levels) => states::heading_level(doc, el)
            .is_some_and(|l| levels.is_empty() || levels.contains(&l)),
        Simple::Never => false,
        Simple::Live(state, live) => match state {
            LiveState::Modal => live.is_modal(el),
            LiveState::Popover => live.is_popover(el),
            LiveState::Focus => live.focused() == Some(el),
            LiveState::FocusWithin => live.has_focus_within(doc, el),
            LiveState::FocusVisible => live.has_visible_focus(el) || live.user(el).focus_visible,
            LiveState::Hover => live.is_hovered(doc, el) || live.user(el).hover,
            LiveState::Active => live.is_active(doc, el) || live.user(el).active,
            LiveState::Target => live.user(el).target,
            LiveState::UserValid => live.user(el).user_valid,
            LiveState::UserInvalid => live.user(el).user_invalid,
            LiveState::Fullscreen => live.fullscreen.get() == Some(el) || live.user(el).fullscreen,
            LiveState::Playing => is_media(doc, el) && live.is_playing(el),
            LiveState::Paused => is_media(doc, el) && !live.is_playing(el),
        },
    })
}

fn is_media(doc: &Document, el: NodeId) -> bool {
    doc.is_html_element(el) && matches!(doc.tag(el), Some(lean_dom::atoms::AUDIO | lean_dom::atoms::VIDEO))
}

/// `:defined`: any element but one with the name of a custom element that has no
/// definition yet.
pub(crate) fn is_defined(doc: &Document, el: NodeId, custom: &FastSet<Atom>) -> bool {
    let Some(tag) = doc.tag(el).filter(|_| doc.is_html_element(el)) else {
        return true;
    };
    if doc.atom_str(tag).contains('-') {
        return custom.contains(&tag);
    }
    // One of HTML that says which class it is for.
    let is = doc.attrs(el).find(|a| doc.atom_str(a.name) == "is");
    is.is_none_or(|is| custom.iter().any(|&name| doc.atom_str(name) == is.value))
}

pub(crate) fn has_class(doc: &Document, el: NodeId, class: &Name) -> bool {
    // No element has the empty class.
    doc.has_class(el, class.atom())
        || (doc.quirks_mode() == QuirksMode::Quirks
            && doc.has_class_ignore_case(el, class.text()))
}

impl AttrTest {
    fn matches(&self, doc: &Document, el: NodeId) -> bool {
        let name = if doc.is_html_element(el) {
            self.lower.atom()
        } else {
            self.name.atom()
        };
        if name == Atom::EMPTY {
            return false;
        }
        if self.any_namespace {
            let mut attrs = doc.attrs(el).filter(|a| a.name == name);
            return attrs.any(|a| self.holds(a.value));
        }
        doc.attr(el, name).is_some_and(|value| self.holds(value))
    }

    fn holds(&self, value: &str) -> bool {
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
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let list = parse(selector, &doc, &FastSet::default(), &Rc::default()).unwrap();
        let all = |list: &SelectorList, ids: &dyn Fn(Atom) -> Lookup| {
            let mut found = Vec::new();
            list.search(&doc, &Memo::default(), doc.root(), ids, |n| {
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
            ("[lang", 1),
            ("[lang='en-GB", 1),
            (":not(p", 6),
            ("p::before, p:after, ::-webkit-x, ::part(a b), ::slotted(p)", 0),
            (":is(p, ::before, 5, :unknown(','), b)", 4),
            (":is()", 0),
            ("*|p, *|*:root", 4),
            ("|p", 0),
            ("[*|lang], [|class]", 2),
            (":lang(en), :lang('de', fr)", 1),
            (":lang('*-gb')", 1),
            (":dir(rtl)", 0),
            ("p:dir(ltr)", 3),
            (":nth-child(1 of .x)", 2),
            (":nth-last-child(1 of p)", 2),
            ("p:nth-child(2n of p:not(.x), .x)", 2),
        ] {
            assert_eq!(count(html, selector), n, "{selector}");
        }
    }

    #[test]
    fn rejects_unsupported_and_malformed() {
        let doc = Document::new();
        for bad in [
            "",
            " ",
            "p,",
            "p >",
            "> p",
            "..a",
            "#",
            "[a=]",
            ":unknown",
            "a:not(",
            "a)",
            "p::unknown",
            "p::before b",
            "p::before.a",
            ":not(p::before)",
            "x|p",
            ":lang()",
            ":heading(a)",
            ":nth-of-type(2 of p)",
            "[a='x\n']",
            ":nth-child(x)",
            "\\",
        ] {
            assert!(parse(bad, &doc, &FastSet::default(), &Rc::default()).is_err(), "{bad}");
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
            &doc,
            &FastSet::default(),
            &Rc::default(),
        )
        .unwrap();
        list.search(&doc, &Memo::default(), doc.root(), |_| Lookup::Unknown, |_| panic!("a match"));
    }
}
