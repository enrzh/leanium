//! Custom properties and `var()` substitution.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::rc::Rc;
use std::sync::OnceLock;

use cssparser::{Delimiter, ParseError, Parser, Token};

use crate::attr::{self, Attributes, Read};
use crate::declarations::{Custom, Wide};
use crate::engine::Styler;
use crate::geometry;
use crate::map::NONE;
use crate::parse::Blanks;
use crate::parse::{Cx, Res};
use crate::rules::{FastMap, Mix, PageMap, PageSet};
use crate::typed::{self, Syntax};
use crate::values::Field;

/// Longest text a substitution may produce ("billion laughs" protection).
const MAX_TEXT: usize = 1 << 20;
/// Bytes that substitutions may copy or hand on for one element: this much for
/// its custom properties, and again for its other ones.
const MAX_ELEMENT: usize = 32 << 20;
/// Bytes of texts that substitutions have made and that the custom properties
/// of all elements keep.
const MAX_KEPT: usize = 128 << 20;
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
    /// This sorted slice may supply SVG paint or geometry.
    has_lean: bool,
    /// The own ones are registered as not inheriting: children get the
    /// parent set instead of this one.
    local: bool,
    /// Counts the texts that were made for this set, and those in it that were
    /// made for others.
    held: Vec<Rc<Held>>,
}

/// How many bytes of made texts are alive.
pub(crate) type Kept = Rc<Cell<usize>>;

/// Texts that were made for one set, as part of all that are alive.
#[derive(Debug)]
struct Held {
    bytes: usize,
    all: Kept,
}

impl Held {
    fn new(bytes: usize, all: &Kept) -> Vec<Rc<Held>> {
        if bytes == 0 {
            return Vec::new();
        }
        all.set(all.get().saturating_add(bytes));
        vec![Rc::new(Held {
            bytes,
            all: all.clone(),
        })]
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.all.set(self.all.get().saturating_sub(self.bytes));
    }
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

/// A registered custom property: an `@property` rule, or a call of
/// `CSS.registerProperty()`; see
/// [`SheetSet::register`](crate::SheetSet::register).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Registered {
    pub(crate) name: Rc<str>,
    pub(crate) syntax: Syntax,
    pub(crate) inherits: bool,
    pub(crate) initial: Option<Rc<str>>,
}

impl Registered {
    /// `None` if the initial value does not fit.
    pub(crate) fn new(
        name: Rc<str>,
        syntax: Syntax,
        inherits: bool,
        initial: Option<Rc<str>>,
    ) -> Option<Self> {
        let fits = initial
            .as_ref()
            .is_none_or(|v| typed::is_initial(&syntax, v));
        fits.then_some(Registered {
            name,
            syntax,
            inherits,
            initial,
        })
    }

    /// What a script registers. `None` is a `SyntaxError`: the name, which has
    /// its dashes, or the syntax is wrong, or the initial value does not fit
    /// or is missing. Whether there is one of the name already is for the
    /// caller to know.
    pub fn from_script(
        name: &str,
        syntax: &str,
        inherits: bool,
        initial: Option<&str>,
    ) -> Option<Self> {
        let syntax = Syntax::parse(syntax)?;
        let is_name = name.len() > 2 && name.starts_with("--");
        if !is_name || initial.is_none() && !syntax.is_any() {
            return None;
        }
        Self::new(
            name.into(),
            syntax,
            inherits,
            initial.map(|v| v.css_trim().into()),
        )
    }

    /// The name, with the dashes.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the initial value is another one when the viewport is.
    pub(crate) fn sees_viewport(&self) -> bool {
        // Only its units have a `v` behind a digit or a letter.
        let lengths = !self.syntax.is_any();
        lengths
            && self.initial.as_ref().is_some_and(|v| {
                let v = v.as_bytes();
                v.windows(2)
                    .any(|w| w[0].is_ascii_alphanumeric() && w[1].eq_ignore_ascii_case(&b'v'))
            })
    }
}

/// The registered properties by name, with computed initial values.
#[derive(Default)]
pub(crate) struct Registry {
    all: PageMap<Rc<str>, Registered>,
    /// Some of the page have types.
    typed: bool,
}

impl Registry {
    /// With the geometry properties of SVG, which are like registered ones.
    pub fn with_geometry() -> Self {
        let mut all = PageMap::default();
        for rule in geometry::rules() {
            all.insert(rule.name.clone(), rule);
        }
        Registry { all, typed: false }
    }

    pub fn insert(&mut self, mut rule: Registered, cx: &Cx) {
        if !rule.syntax.is_any() {
            self.typed = true;
            if let Some(v) = &rule.initial {
                rule.initial = typed::compute(&rule.syntax, v, cx).map(Rc::from);
            }
        }
        self.all.insert(rule.name.clone(), rule);
    }

    pub fn get(&self, name: &str) -> Option<&Registered> {
        self.all.get(name)
    }

    /// Whether one of these names could have a type.
    pub fn may_type(&self, name: &str) -> bool {
        self.typed || geometry::is_key(name)
    }

    /// One with a type.
    pub fn typed(&self, name: &str) -> Option<&Registered> {
        self.may_type(name)
            .then(|| self.get(name))?
            .filter(|r| !r.syntax.is_any())
    }

    pub fn names(&self) -> impl Iterator<Item = &Rc<str>> {
        self.all.keys()
    }
}

impl CustomProperties {
    /// The initial values of registered properties, which everything starts
    /// from.
    pub fn initial(registry: &Registry) -> Option<Rc<Self>> {
        let mut own: Vec<Entry> = registry
            .all
            .values()
            .filter(|r| r.initial.is_some())
            .map(|r| (r.name.clone(), r.initial.clone()))
            .collect();
        own.sort();
        (!own.is_empty()).then(|| Self::extend(None, own, Vec::new()))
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
    /// them.
    pub fn on_top_of(
        this: Option<&Rc<Self>>,
        from: Option<&Rc<Self>>,
        to: Option<&Rc<Self>>,
        different: &Names,
        spent: &mut usize,
    ) -> Option<Option<Rc<Self>>> {
        Self::in_place_of(this, from, to, different).or_else(|| {
            let this = this?;
            // Charge before copying, including the parent chain if extend would flatten it.
            const MAX_ENTRIES: usize = 1 << 16;
            let flatten = (this.depth + 1 >= MAX_CHAIN).then_some(this);
            for set in [from, to, flatten] {
                for part in std::iter::successors(set, |c| c.parent.as_ref()) {
                    *spent = spent.saturating_add(part.own.len());
                    if *spent > MAX_ENTRIES {
                        return None;
                    }
                }
            }
            Self::with_changes(this, from, to)
        })
    }

    /// Equal sets are shared, so this may be the one of an element with other
    /// declarations and not have `from` in it. Then what is different comes on
    /// top.
    fn with_changes(
        this: &Rc<Self>,
        from: Option<&Rc<Self>>,
        to: Option<&Rc<Self>>,
    ) -> Option<Option<Rc<Self>>> {
        if this.local {
            return None;
        }
        let value = |c: Option<&Rc<Self>>, name: &str| c.and_then(|c| c.get(name)).cloned();
        let mut own: BTreeMap<Rc<str>, Option<Rc<str>>> = BTreeMap::new();
        for set in [from, to] {
            for (name, _) in std::iter::successors(set, |c| c.parent.as_ref()).flat_map(|c| c.own.iter()) {
                let new = value(to, name);
                if new != value(from, name) {
                    own.insert(name.clone(), new);
                }
            }
        }
        Some(Some(Self::extend(Some(this), own.into_iter().collect(), Vec::new())))
    }

    fn in_place_of(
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
        let parent = Self::in_place_of(this.parent.as_ref(), from, to, different)?;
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
            has_lean: this.has_lean,
            depth,
            local: this.local,
            held: this.held.clone(),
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
        let lean = name.starts_with("--lean-");
        let mut set = self;
        loop {
            if lean && !set.has_lean {
                set = set.parent.as_deref()?;
                continue;
            }
            if let Ok(i) = set.own.binary_search_by(|(k, _)| (**k).cmp(name)) {
                return set.own[i].1.as_ref();
            }
            set = set.parent.as_deref()?;
        }
    }

    pub fn parent(&self) -> Option<&Rc<CustomProperties>> {
        self.parent.as_ref()
    }

    fn has_lean(entries: &[Entry]) -> bool {
        entries.iter().any(|(name, _)| name.starts_with("--lean-"))
    }

    fn extend(parent: Option<&Rc<Self>>, own: Vec<Entry>, mut held: Vec<Rc<Held>>) -> Rc<Self> {
        let depth = parent.map_or(0, |p| p.depth + 1);
        let sum = Self::sum_with(parent, &own);
        if depth < MAX_CHAIN {
            return Rc::new(CustomProperties {
                parent: parent.cloned(),
                sum,
                has_lean: Self::has_lean(&own),
                own: own.into(),
                depth,
                local: false,
                held,
            });
        }
        let mut all: BTreeMap<Rc<str>, Option<Rc<str>>> = own.into_iter().collect();
        let mut set = parent;
        while let Some(s) = set {
            for (k, v) in s.own.iter() {
                all.entry(k.clone()).or_insert_with(|| v.clone());
            }
            held.extend(s.held.iter().cloned());
            set = s.parent.as_ref();
        }
        Rc::new(CustomProperties {
            parent: None,
            sum,
            has_lean: all.keys().any(|name| name.starts_with("--lean-")),
            own: all.into_iter().collect(),
            depth: 0,
            local: false,
            held,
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
    /// A text that says something else on another element with the same
    /// custom properties around it.
    Own(Rc<str>),
    /// `initial`: the guaranteed-invalid value.
    Initial,
    Inherit,
    Unset,
    /// `revert`, `revert-layer` or `revert-rule`. The cascade puts what they
    /// go back to in their place; `unset` where there is none.
    Back(Wide),
}

/// What the conditions of an `if()` are about.
#[derive(Clone, Copy)]
pub(crate) struct Asked<'a> {
    pub cx: &'a Cx<'a>,
    /// What the parent has.
    pub inherited: Option<&'a CustomProperties>,
    pub styler: &'a Styler,
}

/// Where the functions that are replaced get their values from.
pub(crate) trait Values {
    /// The value of a custom property.
    fn var(&mut self, name: &str) -> Option<Rc<str>>;

    /// Without it `if()` has no value.
    fn asked(&self) -> Option<Asked<'_>> {
        None
    }

    /// Without them `attr()` has no value.
    fn attributes(&self) -> Option<Rc<Attributes>> {
        None
    }
}

impl<F: FnMut(&str) -> Option<Rc<str>>> Values for F {
    fn var(&mut self, name: &str) -> Option<Rc<str>> {
        self(name)
    }
}

/// How values of registered properties with a type are computed.
pub(crate) struct Typing<'a> {
    pub cx: &'a Cx<'a>,
    pub styler: &'a Styler,
    pub attributes: Option<&'a Rc<Attributes>>,
    /// This is for the root, whose font size `rem` is about.
    pub is_root: bool,
    /// Those that are part of a cycle with a property of CSS.
    pub banned: &'a PageSet<Rc<str>>,
    pub ties: Ties,
}

/// What custom properties depend on.
#[derive(Default)]
pub(crate) struct Ties {
    /// Names and those that they look at.
    links: Vec<(Rc<str>, Rc<str>)>,
    /// Those that depend on the font size.
    font: Vec<Rc<str>>,
    /// Those that depend on the line height.
    line: Vec<Rc<str>>,
}

impl Ties {
    /// The names between a value of `font-size` with this text, or with
    /// `line` one of `line-height`, and what depends on it: none of them has
    /// a value then, nor has the property.
    pub fn cycle(&self, text: &str, line: bool, values: &mut dyn Values) -> PageSet<Rc<str>> {
        let ends = if line { &self.line } else { &self.font };
        if ends.is_empty() {
            return PageSet::default();
        }
        let mut first = First {
            values,
            names: Vec::new(),
        };
        let _ = substitute(text, &mut first);
        let first = first.names;
        let walk = |from: Vec<Rc<str>>, back: bool| {
            let mut next: PageMap<&str, Vec<&Rc<str>>> = PageMap::default();
            for (a, b) in &self.links {
                let (a, b) = if back { (b, a) } else { (a, b) };
                next.entry(a).or_default().push(b);
            }
            let mut found: PageSet<Rc<str>> = PageSet::default();
            let mut open = from;
            while let Some(n) = open.pop() {
                if found.contains(&n) {
                    continue;
                }
                let more = next.get(&*n).into_iter().flatten();
                open.extend(more.map(|n| (*n).clone()));
                found.insert(n);
            }
            found
        };
        let (from, to) = (walk(first, false), walk(ends.clone(), true));
        from.into_iter().filter(|n| to.contains(n)).collect()
    }
}

/// Notes the names that a text asks for.
struct First<'a> {
    values: &'a mut dyn Values,
    names: Vec<Rc<str>>,
}

impl Values for First<'_> {
    fn var(&mut self, name: &str) -> Option<Rc<str>> {
        self.names.push(name.into());
        self.values.var(name)
    }

    fn asked(&self) -> Option<Asked<'_>> {
        self.values.asked()
    }

    fn attributes(&self) -> Option<Rc<Attributes>> {
        self.values.attributes()
    }
}

/// Computes an element's custom properties from the winning declarations.
/// `kept` counts the texts that all sets keep.
pub(crate) fn resolve(
    inherited: Option<&Rc<CustomProperties>>,
    declared: &PageMap<&str, &Custom>,
    registry: &Registry,
    names: &mut Names,
    typing: Option<&mut Typing>,
    kept: &Kept,
) -> Option<Rc<CustomProperties>> {
    refill();
    let base = CustomProperties::inherited(inherited);
    let mut r = Resolver {
        registry,
        inherited,
        declared,
        done: PageMap::default(),
        stack: Vec::new(),
        open: Vec::new(),
        seen: 0,
        names,
        typing,
        room: MAX_KEPT.saturating_sub(kept.get()),
        made: 0,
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
    refill();
    let held = Held::new(r.made, kept);
    let mut set = base.cloned();
    if !own.is_empty() {
        own.sort();
        set = Some(CustomProperties::extend(base, own, held.clone()));
    }
    if !local.is_empty() {
        local.sort();
        let depth = set.as_ref().map_or(0, |s| s.depth + 1);
        let sum = CustomProperties::sum_with(set.as_ref(), &local);
        set = Some(Rc::new(CustomProperties {
            // Without one, children would get nothing instead of this.
            parent: set.or_else(|| Some(CustomProperties::extend(None, Vec::new(), Vec::new()))),
            sum,
            has_lean: CustomProperties::has_lean(&local),
            own: local.into(),
            depth,
            local: true,
            held,
        }));
    }
    set
}

/// What is known about a name.
enum Known {
    Value(Option<Rc<str>>),
    /// It leads back to one that is not done yet; its number.
    Open(usize),
}

struct Visit<'a> {
    name: &'a Rc<str>,
    number: usize,
    /// The lowest number of those that it leads back to, or its own.
    low: usize,
    /// It refers to itself.
    looped: bool,
}

struct Resolver<'a, 't, 'c> {
    registry: &'a Registry,
    inherited: Option<&'a Rc<CustomProperties>>,
    declared: &'a PageMap<&'a str, &'a Custom>,
    done: PageMap<&'a str, Known>,
    /// Those whose values are being made, each inside of the one before.
    stack: Vec<Visit<'a>>,
    /// Those that are done but for whether they are part of a cycle, by number.
    open: Vec<(usize, &'a str)>,
    /// How many there were so far; numbers start with 1.
    seen: usize,
    /// All names that were looked up.
    names: &'a mut Names,
    /// Without it, values are what the text says.
    typing: Option<&'t mut Typing<'c>>,
    /// How many bytes of texts may be made for this set, and how many were.
    room: usize,
    made: usize,
}

impl<'a> Resolver<'a, '_, '_> {
    /// The value of a registered property with a type; `None` if it has none.
    fn compute(&mut self, rule: &Registered, text: &str) -> Option<Rc<str>> {
        let Some(t) = &mut self.typing else {
            return Some(text.into());
        };
        let cx = t.cx.with_em(t.cx.em);
        let value = typed::compute(&rule.syntax, text, &cx);
        if cx.size_relative.get() || t.is_root && cx.uses_rem.get() {
            t.ties.font.push(rule.name.clone());
        }
        if cx.uses_line.get() {
            t.ties.line.push(rule.name.clone());
        }
        for (own, all) in [
            (&cx.measures, &t.cx.measures),
            (&cx.sees_viewport, &t.cx.sees_viewport),
            (&cx.uses_line, &t.cx.uses_line),
        ] {
            all.set(all.get() || own.get());
        }
        value.map(|v| if v == text { text.into() } else { v.into() })
    }

    fn lookup(&mut self, name: &str) -> Option<Rc<str>> {
        self.names.add(name);
        let declared = self.declared;
        if let (Some(from), Some(t)) = (self.stack.last(), &mut self.typing) {
            t.ties.links.push((from.name.clone(), name.into()));
        }
        let Some((&name, value)) = declared.get_key_value(name) else {
            let base = CustomProperties::inherited(self.inherited);
            return base.and_then(|c| c.get(name)).cloned();
        };
        let initial = |s: &Self| s.registry.get(name).and_then(|r| r.initial.clone());
        let text = match &value.1 {
            CustomValue::Unset | CustomValue::Back(_)
                if self.registry.get(name).is_some_and(|r| !r.inherits) =>
            {
                return initial(self)
            }
            CustomValue::Inherit | CustomValue::Unset | CustomValue::Back(_) => {
                return self.inherited.and_then(|c| c.get(name)).cloned()
            }
            CustomValue::Initial => return initial(self),
            CustomValue::Text(t) | CustomValue::Own(t) => t,
        };
        let replaces = has_substitution(text);
        if !replaces && self.registry.typed(name).is_none() {
            // Most are like this. It leads nowhere and is done at once.
            return self.finish(name, Some(text.clone()));
        }
        // Every member of a cycle is invalid, fallbacks or not. One reached
        // on a second way belongs to it as well.
        let back = match self.done.get(name) {
            Some(Known::Value(v)) => return v.clone(),
            Some(Known::Open(number)) => Some(*number),
            None => self
                .stack
                .iter()
                .find(|v| **v.name == *name)
                .map(|v| v.number),
        };
        if let Some(number) = back {
            if let Some(from) = self.stack.last_mut() {
                from.low = from.low.min(number);
                from.looped |= from.number == number;
            }
            return None;
        }
        if self.stack.len() >= MAX_DEPTH {
            return None;
        }
        self.seen += 1;
        self.stack.push(Visit {
            name: &value.0,
            number: self.seen,
            low: self.seen,
            looped: false,
        });
        // Where a keyword is what is left after replacing, it counts.
        let mut wide = None;
        let whole = match self.registry.typed(name) {
            None => only_var(text),
            Some(_) => None,
        };
        let result: Option<Rc<str>> = match replaces {
            // It is the same text, which is shared.
            true if whole.is_some() => {
                let found = whole.and_then(|n| self.lookup(n));
                found.filter(|v| spend(v.len()))
            }
            true => {
                let new = match value.1 {
                    CustomValue::Own(_) => self.replace_own(&value.0, text),
                    _ => substitute(text, self),
                };
                let new = new.map(|s| match attr::is_marked(&s) {
                    true => attr::seal(&s),
                    false => s,
                });
                wide = new
                    .as_ref()
                    .and_then(|s| Wide::from_keyword(attr::plain(s).css_trim()));
                let new: Option<Rc<str>> = new.map(|s| s.css_trim().into());
                new.filter(|s| {
                    let made = self.made.saturating_add(s.len());
                    let fits = made <= self.room;
                    if fits {
                        self.made = made;
                    }
                    fits
                })
            }
            false => Some(text.clone()),
        };
        let visit = self.stack.pop()?;
        if visit.low < visit.number {
            if let Some(from) = self.stack.last_mut() {
                from.low = from.low.min(visit.low);
            }
            self.open.push((visit.number, name));
            self.done.insert(name, Known::Open(visit.number));
            return None;
        }
        let mut cyclic = visit.looped;
        while let Some((_, n)) = self.open.pop_if(|o| o.0 > visit.number) {
            cyclic = true;
            let v = self.finish(n, None);
            self.done.insert(n, Known::Value(v));
        }
        let result = match wide {
            Some(w) if !cyclic => self.keyword(name, w),
            _ => self.finish(name, result.filter(|_| !cyclic)),
        };
        self.done.insert(name, Known::Value(result.clone()));
        result
    }

    /// Replaces what depends on the element itself, and notes on what.
    fn replace_own(&mut self, name: &Rc<str>, text: &str) -> Option<String> {
        let cx = self.typing.as_ref()?.cx;
        let flags = [&cx.size_relative, &cx.uses_rem, &cx.uses_line];
        let before = flags.map(|f| f.replace(false));
        let attributes = self.attributes();
        let outer = attributes.as_ref().map(|a| a.enter());
        let result = substitute(text, self);
        if let (Some(a), Some(outer)) = (attributes, outer) {
            a.leave(outer);
        }
        if let Some(t) = &mut self.typing {
            if cx.size_relative.get() || t.is_root && cx.uses_rem.get() {
                t.ties.font.push(name.clone());
            }
            if cx.uses_line.get() {
                t.ties.line.push(name.clone());
            }
        }
        for (f, was) in flags.into_iter().zip(before) {
            f.set(f.get() || was);
        }
        result
    }

    /// What a keyword gives a property.
    fn keyword(&self, name: &str, wide: Wide) -> Option<Rc<str>> {
        let rule = self.registry.get(name);
        let from_parent = match wide {
            Wide::Initial => false,
            Wide::Inherit => true,
            _ => rule.is_none_or(|r| r.inherits),
        };
        match from_parent {
            true => self.inherited.and_then(|c| c.get(name)).cloned(),
            false => rule.and_then(|r| r.initial.clone()),
        }
    }

    /// The value of a property that a text was made for.
    fn finish(&mut self, name: &str, text: Option<Rc<str>>) -> Option<Rc<str>> {
        let banned = self
            .typing
            .as_ref()
            .is_some_and(|t| t.banned.contains(name));
        let text = text.filter(|_| !banned);
        let registry = self.registry;
        let Some(rule) = registry.typed(name) else {
            // Those of SVG are never looked at again.
            let is_bad = |t: &str| attr::is_marked(t) && !attr::allows(attr::marked(t));
            return text.filter(|t| !name.starts_with("--lean-") || !is_bad(t));
        };
        // What does not fit is as `unset`.
        let value = text.and_then(|t| match attr::is_marked(&t) {
            true => {
                if !attr::allows(attr::marked(&t)) {
                    return None;
                }
                let new = self.compute(rule, attr::plain(&t))?;
                Some(attr::seal(&attr::mark(&new)).into())
            }
            false => self.compute(rule, &t),
        });
        value.or_else(|| match rule.inherits {
            true => self.inherited.and_then(|c| c.get(name)).cloned(),
            false => rule.initial.clone(),
        })
    }
}

impl Values for Resolver<'_, '_, '_> {
    fn var(&mut self, name: &str) -> Option<Rc<str>> {
        self.lookup(name)
    }

    fn asked(&self) -> Option<Asked<'_>> {
        let t = self.typing.as_ref()?;
        Some(Asked {
            cx: t.cx,
            inherited: self.inherited.map(|c| &**c),
            styler: t.styler,
        })
    }

    fn attributes(&self) -> Option<Rc<Attributes>> {
        self.typing.as_ref()?.attributes.cloned()
    }
}

/// The functions that are replaced by something else before a value is parsed.
#[derive(Clone, Copy, PartialEq)]
enum Function {
    Var,
    Env,
    If,
    Attr,
}

impl Function {
    fn from_name(name: &str) -> Option<Function> {
        Some(match () {
            _ if name.eq_ignore_ascii_case("var") => Function::Var,
            _ if name.eq_ignore_ascii_case("env") => Function::Env,
            _ if name.eq_ignore_ascii_case("if") => Function::If,
            _ if name.eq_ignore_ascii_case("attr") => Function::Attr,
            _ => return None,
        })
    }
}

/// The functions in front of the opening parentheses of a text. This runs for
/// every value, so it only looks at a few bytes.
fn functions(text: &str) -> impl Iterator<Item = Function> + '_ {
    let bytes = text.as_bytes();
    let ends = (2..bytes.len()).filter(|i| bytes[*i] == b'(');
    ends.filter_map(|end| {
        let is = |name: &[u8]| {
            let start = end.checked_sub(name.len());
            start.is_some_and(|s| bytes[s..end].eq_ignore_ascii_case(name))
        };
        match bytes[end - 1] {
            b'r' | b'R' if is(b"var") => Some(Function::Var),
            b'r' | b'R' if is(b"attr") => Some(Function::Attr),
            b'v' | b'V' if is(b"env") => Some(Function::Env),
            b'f' | b'F' if is(b"if") => Some(Function::If),
            _ => None,
        }
    })
}

/// Whether the text may contain `var()` or another one that is replaced. False
/// positives (inside a string, or longer names) only cost a second parse.
pub(crate) fn has_substitution(text: &str) -> bool {
    functions(text).next().is_some()
}

/// The name if the text is one `var()` without a fallback, and nothing else.
fn only_var(text: &str) -> Option<&str> {
    let (function, rest) = text.css_trim().split_at_checked(4)?;
    let name = rest.strip_suffix(')')?.css_trim();
    let simple = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    let fits = function.eq_ignore_ascii_case("var(")
        && name.len() > 2
        && name.starts_with("--")
        && name.bytes().all(simple);
    fits.then_some(name)
}

/// Whether what is replaced may depend on more than custom properties.
pub(crate) fn is_own(text: &str) -> bool {
    functions(text).any(|f| matches!(f, Function::If | Function::Attr))
}

/// Whether `attr()` is in it.
pub(crate) fn has_attr(text: &str) -> bool {
    functions(text).any(|f| f == Function::Attr)
}

/// Whether nothing but `attr()` is replaced in it, if anything.
pub(crate) fn only_attr(text: &str) -> bool {
    functions(text).all(|f| f == Function::Attr)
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
        let function = match input.next_including_whitespace_and_comments() {
            Err(_) => return Ok(()),
            Ok(Token::Function(name)) => Function::from_name(name),
            Ok(Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock) => {
                None
            }
            Ok(t) if t.is_parse_error() => return bad(),
            Ok(_) => continue,
        };
        input.parse_nested_block(|i| -> Res<()> {
            match function {
                None => {}
                Some(Function::If) => {
                    let start = i.state();
                    branches(i)?;
                    i.reset(&start);
                }
                Some(f) => {
                    if f == Function::Env {
                        i.expect_ident()?;
                        while i.try_parse(|i| i.expect_integer()).is_ok() {}
                    } else {
                        // What the name is shows when the value is computed.
                        argument(i)?;
                    }
                    if i.is_exhausted() {
                        return Ok(());
                    }
                    i.expect_comma()?;
                    let start = i.state();
                    let (mut parts, mut braces) = (0, false);
                    while let Ok(t) = i.next() {
                        match t {
                            Token::Semicolon | Token::Delim('!') => return bad(),
                            Token::CurlyBracketBlock => braces = true,
                            _ => {}
                        }
                        parts += 1;
                    }
                    if braces && parts > 1 {
                        return bad();
                    }
                    i.reset(&start);
                }
            }
            check(i, depth + 1)
        })?;
    }
}

/// Checks what is in an `if()`: conditions with a colon and a value, with
/// semicolons between them.
fn branches(input: &mut Parser) -> Res<()> {
    let bad = || Err(ParseError::custom(()));
    let mut count = 0;
    while !input.is_exhausted() {
        let (mut parts, mut colon) = (0, false);
        loop {
            match input.next() {
                Err(_) | Ok(Token::Semicolon) => break,
                Ok(Token::Colon) if !colon => {
                    if parts == 0 {
                        return bad();
                    }
                    colon = true;
                }
                Ok(Token::Delim('!')) => return bad(),
                Ok(t) if t.is_parse_error() => return bad(),
                Ok(_) => parts += 1,
            }
        }
        if !colon {
            return bad();
        }
        count += 1;
    }
    match count {
        0 => bad(),
        _ => Ok(()),
    }
}

/// Skips an argument of a function that is parsed after what is in it has been
/// replaced: anything up to a comma, or one block in braces.
fn argument(input: &mut Parser) -> Res<()> {
    let bad = || Err(ParseError::custom(()));
    let start = input.state();
    // Nearly always it is one word.
    if input.expect_ident().is_ok() {
        let end = input.state();
        if matches!(input.next(), Err(_) | Ok(Token::Comma)) {
            input.reset(&end);
            return Ok(());
        }
    }
    input.reset(&start);
    let (mut parts, mut braces) = (0, false);
    loop {
        let before = input.state();
        match input.next() {
            Err(_) => break,
            Ok(Token::Comma) => {
                input.reset(&before);
                break;
            }
            Ok(Token::Semicolon | Token::Delim('!')) => return bad(),
            Ok(Token::CurlyBracketBlock) => {
                braces = true;
                input.parse_nested_block(|i| -> Res<()> {
                    i.next()?;
                    while i.next().is_ok() {}
                    Ok(())
                })?;
            }
            Ok(t) if t.is_parse_error() => return bad(),
            Ok(_) => {}
        }
        parts += 1;
    }
    if parts == 0 || braces && parts > 1 {
        return bad();
    }
    Ok(())
}

/// Replaces `var()`, `env()` and `if()`. `None` if one of them has no value.
pub(crate) fn substitute(text: &str, values: &mut dyn Values) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut input = Parser::new(text);
    expand(&mut input, values, &mut out).ok()?;
    (out.len() <= MAX_TEXT).then_some(out)
}

thread_local! {
    /// What is left of [`MAX_ELEMENT`].
    static LEFT: Cell<usize> = const { Cell::new(MAX_ELEMENT) };
}

/// The values of another element are computed, or others of the same one.
pub(crate) fn refill() {
    LEFT.set(MAX_ELEMENT);
}

/// Takes bytes off what the element may use. `false` if there is no more.
fn spend(bytes: usize) -> bool {
    let left = LEFT.get().checked_sub(bytes);
    LEFT.set(left.unwrap_or(0));
    left.is_some()
}

/// Appends `s` as part of a substitution, as far as there may be more.
fn push(out: &mut String, s: &str) -> Res<()> {
    if out.len().saturating_add(s.len()) > MAX_TEXT || !spend(s.len()) {
        return Err(ParseError::custom(()));
    }
    join(out, s);
    Ok(())
}

/// Appends `s`, keeping it from merging with the token before it.
pub(crate) fn join(out: &mut String, s: &str) {
    let joins = |c: char| {
        c.is_alphanumeric() || matches!(c, '-' | '_' | '%' | '#' | '.' | '@' | '+' | '\\')
    };
    if out.chars().next_back().is_some_and(joins)
        && s.chars().next().is_some_and(|c| joins(c) || c == '(')
    {
        out.push_str("/**/");
    }
    out.push_str(s);
}

thread_local! {
    /// How deep the substitution is, over all texts that refer to each other.
    static LEVEL: Cell<usize> = const { Cell::new(0) };
}

/// One more level of a substitution, until this goes away.
pub(crate) struct Level;

impl Level {
    /// `None` if there are too many, for the stack.
    pub fn enter() -> Option<Level> {
        let level = LEVEL.get();
        (level < 2 * MAX_DEPTH).then(|| {
            LEVEL.set(level + 1);
            Level
        })
    }
}

impl Drop for Level {
    fn drop(&mut self) {
        LEVEL.set(LEVEL.get() - 1);
    }
}

/// Copies everything up to the end of the current block.
fn expand(input: &mut Parser, values: &mut dyn Values, out: &mut String) -> Res<()> {
    let Some(_level) = Level::enter() else {
        return Err(ParseError::custom(()));
    };
    let mut copied = input.position();
    loop {
        let before = input.position();
        let function = match input.next_including_whitespace_and_comments() {
            Err(_) => break,
            Ok(Token::Function(name)) => Function::from_name(name),
            Ok(Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock) => {
                None
            }
            Ok(_) => continue,
        };
        let Some(function) = function else {
            // Copy the opening token, then look inside.
            let opening = input.slice(copied..input.position());
            push(out, opening)?;
            input.parse_nested_block(|i| expand(i, values, out))?;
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
        let value = input.parse_nested_block(|i| match function {
            Function::If => branch(i, values),
            Function::Attr => attribute(i, values),
            _ => reference(i, values, function),
        })?;
        push(out, &value)?;
        copied = input.position();
    }
    push(out, input.slice_from(copied))
}

/// The first argument of a function with everything replaced, `None` if that is
/// not possible, and whether there is another one, which comes next.
fn first(i: &mut Parser, values: &mut dyn Values) -> Res<(Option<String>, bool)> {
    let start = i.position();
    argument(i)?;
    let more = !i.is_exhausted();
    // The position after a function is inside of it, so not before the comma.
    let _ = i.next();
    let text = i.slice_from(start);
    let text = match more {
        true => text.strip_suffix(',').unwrap_or(text),
        false => text,
    };
    let value = argument_value(&mut Parser::new(text), values);
    Ok((value.ok(), more))
}

/// What a `var()` or `env()` stands for.
fn reference(i: &mut Parser, values: &mut dyn Values, function: Function) -> Res<String> {
    // Nearly always there is just a name.
    let start = i.state();
    let mut name = i.expect_ident_cloned().ok();
    let mut marked = false;
    let (mut fallback, found);
    if function == Function::Var {
        fallback = !i.is_exhausted();
        if name.is_none() || fallback && i.expect_comma().is_err() {
            i.reset(&start);
            let text;
            (text, fallback) = first(i, values)?;
            let text = text.unwrap_or_default();
            marked = attr::is_marked(&text);
            let mut own = Parser::new(&text);
            let word = own.expect_ident_cloned().ok();
            name = word.map(|n| n.to_string().into());
            if !own.is_exhausted() {
                name = None;
            }
        }
        let name = name.filter(|n| n.len() > 2 && n.starts_with("--"));
        found = name.and_then(|n| values.var(&n));
    } else {
        while i.try_parse(|i| i.expect_integer()).is_ok() {}
        let name = name.ok_or(ParseError::custom(()))?;
        let is_known = name.starts_with("safe-area-inset-");
        found = is_known.then(|| "0px".into());
        fallback = !i.is_exhausted();
        if fallback {
            i.expect_comma()?;
        }
    }
    let value = match found {
        Some(v) => {
            while i.next().is_ok() {}
            attr::marked(&v).to_owned()
        }
        None if fallback => argument_value(i, values)?,
        None => return Err(ParseError::custom(())),
    };
    Ok(match marked {
        true => attr::mark(&value),
        false => value,
    })
}

/// What an `attr()` stands for.
fn attribute(i: &mut Parser, values: &mut dyn Values) -> Res<String> {
    let (what, fallback) = first(i, values)?;
    let found = match what {
        Some(s) => attr::read(&attr::strip(&s), values),
        None => Read::Invalid,
    };
    let value = match found {
        Read::Value(v) => {
            while i.next().is_ok() {}
            v
        }
        _ if fallback => argument_value(i, values)?,
        Read::Missing => "\"\"".to_owned(),
        Read::Invalid => return Err(ParseError::custom(())),
    };
    Ok(attr::mark(&value))
}

/// The rest of the input with everything replaced, or what is in the one block
/// in braces that it is.
fn argument_value(input: &mut Parser, values: &mut dyn Values) -> Res<String> {
    let start = input.state();
    let braces = match input.next() {
        Ok(Token::CurlyBracketBlock) => {
            input.parse_nested_block(|i| -> Res<()> {
                while i.next().is_ok() {}
                Ok(())
            })?;
            input.is_exhausted()
        }
        _ => false,
    };
    input.reset(&start);
    let mut s = String::new();
    if braces {
        input.next()?;
        input.parse_nested_block(|i| expand(i, values, &mut s))?;
    } else {
        expand(input, values, &mut s)?;
    }
    Ok(s.css_trim().to_owned())
}

/// The value of the first condition in an `if()` that holds. The others are
/// not looked at, so they are no part of a cycle.
fn branch(input: &mut Parser, values: &mut dyn Values) -> Res<String> {
    let mut tells = false;
    while !input.is_exhausted() {
        let start = input.position();
        let condition = loop {
            // The position after a function is inside of it, so not before.
            if matches!(input.next()?, Token::Colon) {
                let text = input.slice_from(start);
                break text.strip_suffix(':').unwrap_or(text).css_trim();
            }
        };
        let marked = Cell::new(false);
        let holds = crate::media::holds_for(condition, values, &marked);
        // Which branch it is tells something about the attribute.
        tells |= marked.get();
        let value = input.parse_until_before(Delimiter::Semicolon, |i| -> Res<_> {
            if holds {
                return argument_value(i, values).map(Some);
            }
            while i.next().is_ok() {}
            Ok(None)
        })?;
        if let Some(value) = value {
            while input.next().is_ok() {}
            return Ok(match tells {
                true => attr::mark(&value),
                false => value,
            });
        }
        // The semicolon, if there is one.
        let _ = input.next();
    }
    Err(ParseError::custom(()))
}

#[test]
fn conflicting_changes_share_one_copy_budget() {
    let set = |value: &str| CustomProperties::extend(None, vec![("--x".into(), Some(value.into()))], Vec::new());
    let (own, new) = (set("local"), set("new"));
    let mut names = Names::default();
    names.add("--x");
    let mut spent = (1 << 16) - 1;
    let mut shift =
        || CustomProperties::on_top_of(Some(&own), None, Some(&new), &names, &mut spent);
    assert!(shift().is_some());
    assert!(shift().is_none());
}

#[test]
fn svg_names_skip_unrelated_sets_but_keep_inheritance_and_resets() {
    let set = |parent: Option<&Rc<CustomProperties>>, key: &str, value: Option<&str>| {
        CustomProperties::extend(parent, vec![(key.into(), value.map(Rc::from))], vec![])
    };
    let mut root = set(None, "--lean-fill", Some("red"));
    for _ in 0..=MAX_CHAIN {
        root = set(Some(&root), "--other", Some("blue"));
        assert_eq!(root.get("--lean-fill").map(|v| &**v), Some("red"));
    }
    assert!(!root.has_lean);
    let reset = set(Some(&root), "--lean-fill", None);
    assert_eq!(reset.get("--lean-fill"), None);
}
