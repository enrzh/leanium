//! Custom properties and `var()` substitution.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::rc::Rc;
use std::sync::OnceLock;

use cssparser::{ParseError, Parser, Token};

use crate::declarations::Custom;
use crate::map::NONE;
use crate::parse::Res;
use crate::rules::{FastMap, Mix, PageMap, PageSet};
use crate::values::Field;

/// Longest text a substitution may produce ("billion laughs" protection).
const MAX_TEXT: usize = 1 << 20;
/// Deepest chain of custom properties referring to each other.
const MAX_DEPTH: usize = 100;
/// Ancestor links kept before the whole set is copied into one table.
const MAX_CHAIN: u32 = 8;

/// A name and its value; `None` is the guaranteed-invalid value.
type Entry = (Rc<str>, Option<Rc<str>>);

/// What one name and its value add to [`CustomProperties::sum`]. The key is
/// random, so a page cannot make two sets look the same.
fn entry_sum(name: &str, value: Option<&Rc<str>>) -> u64 {
    static KEY: OnceLock<RandomState> = OnceLock::new();
    value.map_or(0, |v| {
        KEY.get_or_init(RandomState::new).hash_one((name, &**v))
    })
}

/// A set of names that may have too many: one of 512 bits for each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Names([u64; 8]);

impl Names {
    fn place(name: &str) -> (usize, u64) {
        let mut h = Mix::default();
        h.write(name.as_bytes());
        let bit = h.finish() >> 55;
        (bit as usize / 64, 1 << (bit % 64))
    }
    pub fn add(&mut self, name: &str) {
        let (word, bit) = Self::place(name);
        self.0[word] |= bit;
    }
    pub fn may_have(&self, name: &str) -> bool {
        let (word, bit) = Self::place(name);
        self.0[word] & bit != 0
    }
    pub fn add_all(&mut self, other: &Names) {
        self.0.iter_mut().zip(other.0).for_each(|(a, b)| *a |= b);
    }
    pub fn is_empty(&self) -> bool {
        *self == Names::default()
    }
    /// Whether a name may be in both.
    pub fn meets(&self, other: &Names) -> bool {
        self.0.iter().zip(other.0).any(|(a, b)| a & b != 0)
    }
}

/// By style index: the custom properties that an element with this style or
/// its pseudo-elements declared or looked at.
#[derive(Default)]
pub(crate) struct NamesUsed {
    /// The different ones. The first is empty, the second for when there are
    /// too many.
    sets: Vec<Names>,
    /// Their positions; can be found out again.
    known: FastMap<Names, u16>,
    by_style: Vec<u16>,
}

impl NamesUsed {
    pub fn get(&self, style: u32) -> Option<&Names> {
        let set = *self.by_style.get(style as usize)?;
        self.sets.get(set as usize).filter(|_| set != 0)
    }

    pub fn add(&mut self, style: u32, names: &Names) {
        if names.is_empty() {
            return;
        }
        let mut all = *names;
        if let Some(old) = self.get(style) {
            all.add_all(old);
            if all == *old {
                return;
            }
        }
        if self.sets.is_empty() {
            self.sets = vec![Names::default(), Names([u64::MAX; 8])];
        }
        if self.known.is_empty() {
            let numbers = self.sets.iter().zip(0..);
            self.known = numbers.map(|(s, i)| (*s, i)).collect();
        }
        let set = *self.known.entry(all).or_insert_with(|| {
            let Ok(number) = u16::try_from(self.sets.len()) else {
                return 1;
            };
            self.sets.push(all);
            number
        });
        let style = style as usize;
        if self.by_style.len() <= style {
            self.by_style.resize(style + 1, 0);
        }
        self.by_style[style] = set;
    }

    /// What is known about one style also goes for the other.
    pub fn copy(&mut self, to: u32, from: u32) {
        if let Some(names) = self.get(from).copied() {
            self.add(to, &names);
        }
    }

    /// Gives styles other numbers; [`NONE`] for those that are gone.
    pub fn renumber(&mut self, place: &[u32]) {
        let old = std::mem::take(self);
        for (set, to) in old.by_style.iter().zip(place) {
            if *set != 0 && *to != NONE {
                self.add(*to, &old.sets[*set as usize]);
            }
        }
    }

    /// Keeps only what is needed.
    pub fn shrink_to_fit(&mut self) {
        self.known = FastMap::default();
        self.sets.shrink_to_fit();
        self.by_style.shrink_to_fit();
    }

    pub fn bytes(&self) -> usize {
        self.sets.capacity() * 64 + self.known.capacity() * 67 + self.by_style.capacity() * 2
    }
}

/// The custom properties of an element: its own ones and a link to the
/// inherited set, so that a page's `:root` variables exist once.
///
/// Sets are equal if all names have equal values, however that came about.
/// Pages have thousands of names, so this compares sums of hashes.
#[derive(Debug)]
pub(crate) struct CustomProperties {
    parent: Option<Rc<CustomProperties>>,
    /// Over all names with a value, inherited ones included.
    sum: u64,
    /// Sorted by name.
    own: Box<[Entry]>,
    depth: u32,
    /// The own ones are registered as not inheriting: children get the
    /// parent set instead of this one.
    local: bool,
}

impl PartialEq for CustomProperties {
    fn eq(&self, other: &Self) -> bool {
        self.sums() == other.sums()
    }
}

impl Field for CustomProperties {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.sums().hash(h);
    }
    fn heap(&self) -> usize {
        // Most are those of the sheet.
        let text = |s: &Rc<str>| (s.len() + 16) / Rc::strong_count(s);
        self.own
            .iter()
            .map(|(k, v)| 32 + text(k) + v.as_ref().map_or(0, text))
            .sum()
    }
}

/// An `@property` rule.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Registered {
    pub name: Rc<str>,
    pub syntax: Rc<str>,
    pub inherits: bool,
    pub initial: Option<Rc<str>>,
}

pub(crate) type Registry = PageMap<Rc<str>, Registered>;

impl CustomProperties {
    /// The initial values of registered properties, which everything starts
    /// from.
    pub fn initial(registry: &Registry) -> Option<Rc<Self>> {
        let mut own: Vec<Entry> = registry
            .values()
            .filter(|r| r.initial.is_some())
            .map(|r| (r.name.clone(), r.initial.clone()))
            .collect();
        own.sort();
        (!own.is_empty()).then(|| Self::extend(None, own))
    }

    /// What children get of an element's set.
    pub fn inherited(this: Option<&Rc<Self>>) -> Option<&Rc<Self>> {
        this.and_then(|c| match c.local {
            true => c.parent.as_ref(),
            false => Some(c),
        })
    }

    /// This set with another one in the place of the inherited `from`, for an
    /// element that has nothing to do with the names that are different in
    /// them. `None` if it is not made that way: equal sets are shared, so this
    /// may be the one of an element with other declarations.
    pub fn on_top_of(
        this: Option<&Rc<Self>>,
        from: Option<&Rc<Self>>,
        to: Option<&Rc<Self>>,
        different: &Names,
    ) -> Option<Option<Rc<Self>>> {
        let same = |a: Option<&Rc<Self>>, b: Option<&Rc<Self>>| match (a, b) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same(from, to) {
            return Some(this.cloned());
        }
        if same(this, from) || this == from {
            return Some(to.cloned());
        }
        let this = this?;
        if this.own.iter().any(|(name, _)| different.may_have(name)) {
            return None;
        }
        let parent = Self::on_top_of(this.parent.as_ref(), from, to, different)?;
        if same(parent.as_ref(), this.parent.as_ref()) {
            return Some(Some(this.clone()));
        }
        let depth = parent.as_ref().map_or(0, |p| p.depth + 1);
        if depth >= MAX_CHAIN {
            return None;
        }
        Some(Some(Rc::new(CustomProperties {
            sum: Self::sum_with(parent.as_ref(), &this.own),
            parent,
            own: this.own.clone(),
            depth,
            local: this.local,
        })))
    }

    /// Stands for the element's own values and for those its children get.
    fn sums(&self) -> (u64, u64) {
        let outer = self.parent.as_ref().filter(|_| self.local);
        (self.sum, outer.map_or(self.sum, |p| p.sum))
    }

    /// Whether all names have equal values.
    pub fn same_values(a: Option<&Rc<Self>>, b: Option<&Rc<Self>>) -> bool {
        let sum = |c: Option<&Rc<Self>>| c.map_or(0, |c| c.sum);
        sum(a) == sum(b)
    }

    /// The sum with the names in `own` replaced.
    fn sum_with(parent: Option<&Rc<Self>>, own: &[Entry]) -> u64 {
        own.iter()
            .fold(parent.map_or(0, |p| p.sum), |sum, (name, v)| {
                let old = entry_sum(name, parent.and_then(|p| p.get(name)));
                sum.wrapping_sub(old)
                    .wrapping_add(entry_sum(name, v.as_ref()))
            })
    }

    pub fn get(&self, name: &str) -> Option<&Rc<str>> {
        let mut set = self;
        loop {
            if let Ok(i) = set.own.binary_search_by(|(k, _)| (**k).cmp(name)) {
                return set.own[i].1.as_ref();
            }
            set = set.parent.as_deref()?;
        }
    }

    pub fn parent(&self) -> Option<&Rc<CustomProperties>> {
        self.parent.as_ref()
    }

    fn extend(parent: Option<&Rc<Self>>, own: Vec<Entry>) -> Rc<Self> {
        let depth = parent.map_or(0, |p| p.depth + 1);
        let sum = Self::sum_with(parent, &own);
        if depth < MAX_CHAIN {
            return Rc::new(CustomProperties {
                parent: parent.cloned(),
                sum,
                own: own.into(),
                depth,
                local: false,
            });
        }
        let mut all: BTreeMap<Rc<str>, Option<Rc<str>>> = own.into_iter().collect();
        let mut set = parent;
        while let Some(s) = set {
            for (k, v) in s.own.iter() {
                all.entry(k.clone()).or_insert_with(|| v.clone());
            }
            set = s.parent.as_ref();
        }
        Rc::new(CustomProperties {
            parent: None,
            sum,
            own: all.into_iter().collect(),
            depth: 0,
            local: false,
        })
    }
}

/// Which names have different values in two sets, for one restyle, during which
/// no set goes away.
#[derive(Default)]
pub(crate) struct Differences {
    known: FastMap<(usize, usize), Names>,
}

impl Differences {
    /// At least all names that have different values for the children of an
    /// element, be it that they ask for them with `inherit`.
    pub fn between(
        &mut self,
        a: Option<&Rc<CustomProperties>>,
        b: Option<&Rc<CustomProperties>>,
    ) -> Names {
        let mut names = self.find(a, b);
        if [a, b].iter().any(|c| c.is_some_and(|c| c.local)) {
            let inherited = CustomProperties::inherited;
            names.add_all(&self.find(inherited(a), inherited(b)));
        }
        names
    }

    fn find(
        &mut self,
        a: Option<&Rc<CustomProperties>>,
        b: Option<&Rc<CustomProperties>>,
    ) -> Names {
        let address = |c: Option<&Rc<CustomProperties>>| c.map_or(0, |c| Rc::as_ptr(c) as usize);
        let key = (address(a), address(b));
        if key.0 == key.1 {
            return Names::default();
        }
        if let Some(names) = self.known.get(&key) {
            return *names;
        }
        // Many elements are different only because one far out is, so go up a
        // step at a time.
        let depth = |c: Option<&Rc<CustomProperties>>| c.map_or(0, |c| c.depth + 1);
        let (up_a, up_b) = (depth(a) >= depth(b), depth(b) >= depth(a));
        let outer = |c: Option<&Rc<CustomProperties>>, up: bool| match up {
            true => c.and_then(|c| c.parent.clone()),
            false => c.cloned(),
        };
        let mut names = self.find(outer(a, up_a).as_ref(), outer(b, up_b).as_ref());
        fn entries(c: Option<&Rc<CustomProperties>>, up: bool) -> &[Entry] {
            c.filter(|_| up).map_or(&[], |c| &c.own[..])
        }
        let mut check = |name: &str| {
            let value = |c: Option<&Rc<CustomProperties>>| c.and_then(|c| c.get(name)).cloned();
            if !names.may_have(name) && value(a) != value(b) {
                names.add(name);
            }
        };
        let (mut x, mut y) = (entries(a, up_a), entries(b, up_b));
        loop {
            match (x.split_first(), y.split_first()) {
                (Some((p, rest_x)), Some((q, rest_y))) => {
                    let order = p.0.cmp(&q.0);
                    if order.is_eq() && p.1 != q.1 {
                        check(&p.0);
                    } else if order.is_lt() {
                        check(&p.0);
                    } else if order.is_gt() {
                        check(&q.0);
                    }
                    if order.is_le() {
                        x = rest_x;
                    }
                    if order.is_ge() {
                        y = rest_y;
                    }
                }
                (None, None) => break,
                _ => {
                    x.iter().chain(y).for_each(|(name, _)| check(name));
                    break;
                }
            }
        }
        self.known.insert(key, names);
        names
    }
}

/// What a declaration gives a custom property.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CustomValue {
    Text(Rc<str>),
    /// `initial`: the guaranteed-invalid value.
    Initial,
    /// `inherit`, `unset` and the `revert` keywords.
    Inherit,
}

/// Computes an element's custom properties from the winning declarations.
pub(crate) fn resolve(
    inherited: Option<&Rc<CustomProperties>>,
    declared: &PageMap<&str, &Custom>,
    registry: &Registry,
    names: &mut Names,
) -> Option<Rc<CustomProperties>> {
    let base = CustomProperties::inherited(inherited);
    let mut r = Resolver {
        registry,
        inherited,
        declared,
        done: PageMap::default(),
        stack: Vec::new(),
        cyclic: PageSet::default(),
        names,
    };
    let (mut own, mut local) = (Vec::new(), Vec::new());
    for (&name, custom) in declared {
        let v = r.lookup(name);
        if v.as_ref() != base.and_then(|c| c.get(name)) {
            match registry.get(name) {
                Some(r) if !r.inherits => local.push((r.name.clone(), v)),
                _ => own.push((custom.0.clone(), v)),
            }
        }
    }
    let mut set = base.cloned();
    if !own.is_empty() {
        own.sort();
        set = Some(CustomProperties::extend(base, own));
    }
    if !local.is_empty() {
        local.sort();
        let depth = set.as_ref().map_or(0, |s| s.depth + 1);
        let sum = CustomProperties::sum_with(set.as_ref(), &local);
        set = Some(Rc::new(CustomProperties {
            // Without one, children would get nothing instead of this.
            parent: set.or_else(|| Some(CustomProperties::extend(None, Vec::new()))),
            sum,
            own: local.into(),
            depth,
            local: true,
        }));
    }
    set
}

struct Resolver<'a> {
    registry: &'a Registry,
    inherited: Option<&'a Rc<CustomProperties>>,
    declared: &'a PageMap<&'a str, &'a Custom>,
    done: PageMap<&'a str, Option<Rc<str>>>,
    stack: Vec<&'a str>,
    cyclic: PageSet<&'a str>,
    /// All names that were looked up.
    names: &'a mut Names,
}

impl<'a> Resolver<'a> {
    fn lookup(&mut self, name: &str) -> Option<Rc<str>> {
        self.names.add(name);
        let declared = self.declared;
        let Some((&name, value)) = declared.get_key_value(name) else {
            let base = CustomProperties::inherited(self.inherited);
            return base.and_then(|c| c.get(name)).cloned();
        };
        let initial = |s: &Self| s.registry.get(name).and_then(|r| r.initial.clone());
        let text = match &value.1 {
            CustomValue::Inherit => return self.inherited.and_then(|c| c.get(name)).cloned(),
            CustomValue::Initial => return initial(self),
            CustomValue::Text(t) => t,
        };
        if let Some(v) = self.done.get(name) {
            return v.clone();
        }
        if let Some(i) = self.stack.iter().position(|n| *n == name) {
            // Every member of a cycle is invalid, fallbacks or not.
            self.cyclic.extend(&self.stack[i..]);
            return None;
        }
        if self.stack.len() >= MAX_DEPTH {
            return None;
        }
        self.stack.push(name);
        let result = if has_substitution(text) {
            substitute(text, &mut |n| self.lookup(n)).map(|s| s.trim().into())
        } else {
            Some(text.clone())
        };
        self.stack.pop();
        let result = result.filter(|_| !self.cyclic.contains(name));
        let result = result.or_else(|| initial(self));
        self.done.insert(name, result.clone());
        result
    }
}

/// Whether the text may contain `var()` or `env()`. False positives (inside a
/// string) only cost a second parse.
pub(crate) fn has_substitution(text: &str) -> bool {
    text.as_bytes().windows(4).any(|w| {
        w[3] == b'(' && (w[..3].eq_ignore_ascii_case(b"var") || w[..3].eq_ignore_ascii_case(b"env"))
    })
}

/// Whether nothing is in the text that no value may contain, at any depth, and
/// each `var()` and `env()` is written as it should be.
pub(crate) fn is_well_formed(text: &str) -> bool {
    check(&mut Parser::new(text), 0).is_ok()
}

fn check(input: &mut Parser, depth: usize) -> Res<()> {
    let bad = || Err(ParseError::custom(()));
    if depth > MAX_DEPTH {
        return bad();
    }
    loop {
        let (is_var, is_env) = match input.next_including_whitespace_and_comments() {
            Err(_) => return Ok(()),
            Ok(Token::Function(name)) => (
                name.eq_ignore_ascii_case("var"),
                name.eq_ignore_ascii_case("env"),
            ),
            Ok(Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock) => {
                (false, false)
            }
            Ok(t) if t.is_parse_error() => return bad(),
            Ok(_) => continue,
        };
        input.parse_nested_block(|i| -> Res<()> {
            if is_var || is_env {
                let name = i.expect_ident_cloned()?;
                if is_var && !name.starts_with("--") {
                    return bad();
                }
                while is_env && i.try_parse(|i| i.expect_integer()).is_ok() {}
                if i.is_exhausted() {
                    return Ok(());
                }
                i.expect_comma()?;
                let start = i.state();
                while let Ok(t) = i.next() {
                    if matches!(t, Token::Semicolon | Token::Delim('!')) {
                        return bad();
                    }
                }
                i.reset(&start);
            }
            check(i, depth + 1)
        })?;
    }
}

/// Replaces `var()` and `env()`. `None` if a reference has no value.
pub(crate) fn substitute(
    text: &str,
    lookup: &mut dyn FnMut(&str) -> Option<Rc<str>>,
) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut input = Parser::new(text);
    expand(&mut input, lookup, &mut out).ok()?;
    (out.len() <= MAX_TEXT).then_some(out)
}

/// Appends `s`, keeping it from merging with the token before it.
fn push(out: &mut String, s: &str) -> Res<()> {
    let joins = |c: char| {
        c.is_alphanumeric() || matches!(c, '-' | '_' | '%' | '#' | '.' | '@' | '+' | '\\')
    };
    if out.chars().next_back().is_some_and(joins)
        && s.chars().next().is_some_and(|c| joins(c) || c == '(')
    {
        out.push_str("/**/");
    }
    out.push_str(s);
    if out.len() > MAX_TEXT {
        return Err(ParseError::custom(()));
    }
    Ok(())
}

/// Copies everything up to the end of the current block.
fn expand(
    input: &mut Parser,
    lookup: &mut dyn FnMut(&str) -> Option<Rc<str>>,
    out: &mut String,
) -> Res<()> {
    let mut copied = input.position();
    loop {
        let before = input.position();
        let function = match input.next_including_whitespace_and_comments() {
            Err(_) => break,
            Ok(Token::Function(name)) => {
                if name.eq_ignore_ascii_case("var") {
                    Some(true)
                } else if name.eq_ignore_ascii_case("env") {
                    Some(false)
                } else {
                    None
                }
            }
            Ok(Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock) => {
                None
            }
            Ok(_) => continue,
        };
        let Some(is_var) = function else {
            // Copy the opening token, then look inside.
            let opening = input.slice(copied..input.position());
            push(out, opening)?;
            input.parse_nested_block(|i| expand(i, lookup, out))?;
            copied = input.position();
            // The nested call stops before the closing bracket.
            let close = match opening.chars().next_back() {
                Some('[') => "]",
                Some('{') => "}",
                _ => ")",
            };
            out.push_str(close);
            continue;
        };
        push(out, input.slice(copied..before))?;
        let value = input.parse_nested_block(|i| -> Res<String> {
            let name = i.expect_ident_cloned()?;
            let found = if is_var {
                if !name.starts_with("--") {
                    return Err(ParseError::custom(()));
                }
                lookup(&name)
            } else {
                while i.try_parse(|i| i.expect_integer()).is_ok() {}
                name.starts_with("safe-area-inset-").then(|| "0px".into())
            };
            let fallback = !i.is_exhausted();
            if fallback {
                i.expect_comma()?;
            }
            match found {
                Some(v) => {
                    while i.next().is_ok() {}
                    Ok(v.to_string())
                }
                None if fallback => {
                    let mut s = String::new();
                    expand(i, lookup, &mut s)?;
                    Ok(s.trim().to_owned())
                }
                None => Err(ParseError::custom(())),
            }
        })?;
        push(out, &value)?;
        copied = input.position();
    }
    push(out, input.slice_from(copied))
}
