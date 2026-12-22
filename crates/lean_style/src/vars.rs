//! Custom properties and `var()` substitution.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cssparser::{ParseError, Parser, Token};

use crate::parse::Res;
use crate::values::Field;

/// Longest text a substitution may produce ("billion laughs" protection).
const MAX_TEXT: usize = 1 << 20;
/// Deepest chain of custom properties referring to each other.
const MAX_DEPTH: usize = 100;
/// Ancestor links kept before the whole set is copied into one table.
const MAX_CHAIN: u32 = 8;

/// A name and its value; `None` is the guaranteed-invalid value.
type Entry = (Rc<str>, Option<Rc<str>>);

/// The custom properties of an element: its own ones and a link to the
/// inherited set, so that a page's `:root` variables exist once.
#[derive(Debug)]
pub(crate) struct CustomProperties {
    parent: Option<Rc<CustomProperties>>,
    /// Sorted by name.
    own: Box<[Entry]>,
    depth: u32,
}

impl PartialEq for CustomProperties {
    fn eq(&self, other: &Self) -> bool {
        let link = |c: &Self| c.parent.as_ref().map(Rc::as_ptr);
        link(self) == link(other) && self.own == other.own
    }
}

impl Field for CustomProperties {
    fn feed<H: Hasher>(&self, h: &mut H) {
        self.parent.as_ref().map(Rc::as_ptr).hash(h);
        self.own.hash(h);
    }
    fn heap(&self) -> usize {
        let text = |s: &Rc<str>| s.len() + 16;
        self.own
            .iter()
            .map(|(k, v)| 32 + text(k) + v.as_ref().map_or(0, text))
            .sum()
    }
}

impl CustomProperties {
    pub fn get(&self, name: &str) -> Option<&Rc<str>> {
        let mut set = self;
        loop {
            if let Ok(i) = set.own.binary_search_by(|(k, _)| (**k).cmp(name)) {
                return set.own[i].1.as_ref();
            }
            set = set.parent.as_deref()?;
        }
    }

    /// All names that have a value, own and inherited.
    pub fn values(&self) -> BTreeMap<&str, &str> {
        let mut all = BTreeMap::new();
        let mut set = Some(self);
        while let Some(s) = set {
            for (k, v) in s.own.iter() {
                all.entry(&**k).or_insert(v.as_deref());
            }
            set = s.parent.as_deref();
        }
        let given = all.into_iter().filter_map(|(k, v)| Some((k, v?)));
        given.collect()
    }

    pub fn parent(&self) -> Option<&Rc<CustomProperties>> {
        self.parent.as_ref()
    }

    fn extend(parent: Option<&Rc<Self>>, own: Vec<Entry>) -> Rc<Self> {
        let depth = parent.map_or(0, |p| p.depth + 1);
        if depth < MAX_CHAIN {
            return Rc::new(CustomProperties {
                parent: parent.cloned(),
                own: own.into(),
                depth,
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
            own: all.into_iter().collect(),
            depth: 0,
        })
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
    declared: &HashMap<&str, &CustomValue>,
) -> Option<Rc<CustomProperties>> {
    let mut r = Resolver {
        inherited,
        declared,
        done: HashMap::new(),
        stack: Vec::new(),
        cyclic: HashSet::new(),
    };
    let mut own = Vec::new();
    for (&name, value) in declared {
        if matches!(value, CustomValue::Inherit) {
            continue;
        }
        let v = r.lookup(name);
        if v.as_ref() != inherited.and_then(|c| c.get(name)) {
            own.push((Rc::from(name), v));
        }
    }
    if own.is_empty() {
        return inherited.cloned();
    }
    own.sort();
    Some(CustomProperties::extend(inherited, own))
}

struct Resolver<'a> {
    inherited: Option<&'a Rc<CustomProperties>>,
    declared: &'a HashMap<&'a str, &'a CustomValue>,
    done: HashMap<&'a str, Option<Rc<str>>>,
    stack: Vec<&'a str>,
    cyclic: HashSet<&'a str>,
}

impl<'a> Resolver<'a> {
    fn lookup(&mut self, name: &str) -> Option<Rc<str>> {
        let from_parent = |s: &Self| s.inherited.and_then(|c| c.get(name)).cloned();
        let declared = self.declared;
        let Some((&name, value)) = declared.get_key_value(name) else {
            return from_parent(self);
        };
        let text = match value {
            CustomValue::Inherit => return from_parent(self),
            CustomValue::Initial => return None,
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
