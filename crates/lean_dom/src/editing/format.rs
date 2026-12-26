//! How text looks: bold, colours, links. A look is an element around each text, and equal
//! ones next to each other become one.

use super::edit::{units, Editor, MOST};
use super::flow::{is_space, name, Flow, Role, Spot, Unit};
use super::{Look, LookKind, Tree};
use crate::{atoms, Document, NodeId};
use std::cmp::Ordering;

/// The declarations of a `style` attribute.
pub(crate) fn declarations(css: &str) -> impl Iterator<Item = (&str, &str)> {
    let (mut depth, mut quote) = (0u32, None);
    let parts = css.split(move |c: char| {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            _ => {}
        }
        c == ';' && depth == 0 && quote.is_none()
    });
    parts.filter_map(|d| d.split_once(':')).map(|(k, v)| (k.trim(), v.trim())).filter(|d| !d.0.is_empty())
}

pub(crate) fn style_of<'a>(doc: &'a Document, el: NodeId, property: &str) -> Option<&'a str> {
    let css = doc.attr(el, atoms::STYLE)?;
    declarations(css).filter(|d| d.0.eq_ignore_ascii_case(property)).last().map(|d| d.1)
}

/// A `style` attribute with one property set, or without it.
fn with_style(css: &str, property: &str, value: Option<&str>) -> String {
    let mut out = String::with_capacity(css.len() + 24);
    let kept = declarations(css).filter(|d| !d.0.eq_ignore_ascii_case(property));
    for (k, v) in kept.chain(value.map(|v| (property, v))) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend([k, ": ", v, ";"]);
    }
    out
}

fn property(kind: LookKind) -> &'static str {
    match kind {
        LookKind::Bold => "font-weight",
        LookKind::Italic => "font-style",
        LookKind::Underline | LookKind::Strike => "text-decoration",
        LookKind::Sub | LookKind::Super => "vertical-align",
        LookKind::Color => "color",
        LookKind::Back => "background-color",
        LookKind::Font => "font-family",
        LookKind::Size => "font-size",
    }
}

fn tags(kind: LookKind) -> &'static [&'static str] {
    match kind {
        LookKind::Bold => &["b", "strong"],
        LookKind::Italic => &["i", "em"],
        LookKind::Underline => &["u", "ins"],
        LookKind::Strike => &["strike", "s", "del"],
        LookKind::Sub => &["sub"],
        LookKind::Super => &["sup"],
        _ => &[],
    }
}

fn font_attribute(kind: LookKind) -> Option<&'static str> {
    match kind {
        LookKind::Color => Some("color"),
        LookKind::Font => Some("face"),
        LookKind::Size => Some("size"),
        _ => None,
    }
}

const SIZES: [&str; 7] = ["x-small", "small", "medium", "large", "x-large", "xx-large", "xxx-large"];

/// What an element says about a look: that it has it, and which, or that it has it not.
fn says(doc: &Document, el: NodeId, kind: LookKind) -> Option<Option<String>> {
    let on = || Some(Some(String::new()));
    if let Some(value) = style_of(doc, el, property(kind)) {
        let has = |word: &str| value.split_ascii_whitespace().any(|v| v.eq_ignore_ascii_case(word));
        match kind {
            LookKind::Bold => {
                let bold = has("bold") || has("bolder") || value.parse::<f32>().is_ok_and(|w| w >= 600.0);
                return Some(bold.then(String::new));
            }
            LookKind::Italic => return Some((has("italic") || has("oblique")).then(String::new)),
            LookKind::Underline if has("underline") => return on(),
            LookKind::Strike if has("line-through") => return on(),
            LookKind::Sub if has("sub") => return on(),
            LookKind::Super if has("super") => return on(),
            LookKind::Underline | LookKind::Strike | LookKind::Sub | LookKind::Super => {}
            LookKind::Size => {
                let size = SIZES.iter().position(|s| value.eq_ignore_ascii_case(s));
                return Some(Some(size.map_or_else(|| value.to_owned(), |i| (i + 1).to_string())));
            }
            _ => return Some(Some(value.to_owned())),
        }
    }
    let tag = name(doc, el);
    if tags(kind).contains(&tag) {
        return on();
    }
    let attribute = font_attribute(kind).filter(|_| tag == "font")?;
    doc.attr_by_name(el, attribute).map(|v| Some(v.to_owned()))
}

/// The look of what is at a node, as far as elements say.
pub(crate) fn look_at(flow: &Flow, node: NodeId, kind: LookKind) -> Option<String> {
    let doc = flow.doc;
    let around = std::iter::once(node).chain(doc.ancestors(node)).take_while(|&n| n != flow.host);
    around.filter(|&n| doc.is_element(n)).find_map(|n| says(doc, n, kind)).flatten()
}

/// The texts between two places, also those that are only partly there, without white space
/// between blocks.
pub(crate) fn texts(flow: &Flow, start: Spot, end: Spot) -> Vec<NodeId> {
    let mut out = Vec::new();
    let doc = flow.doc;
    let last = flow.boundary(end);
    let mut at = start;
    for _ in 0..MOST {
        let Some((unit, to)) = flow.next(at) else { break };
        let from = match (unit, to) {
            (Unit::Char(c), Spot::Text(n, i)) => Spot::Text(n, i - c.len_utf8()),
            (_, to) => to,
        };
        let order = doc.compare_boundaries(flow.boundary(from), last);
        if !matches!(order, Some(Ordering::Less)) {
            break;
        }
        at = to;
        if let Spot::Text(n, _) = to {
            let text = doc.text(n).unwrap_or("");
            at = Spot::Text(n, text.len());
            let blank = !flow.keeps && text.chars().all(is_space);
            let beside = [doc.prev_sibling(n), doc.next_sibling(n)];
            let gap = blank && beside.into_iter().flatten().any(|n| flow.role(n) == Role::Block);
            if !gap && out.last() != Some(&n) {
                out.push(n);
            }
        }
    }
    out
}

impl<T: Tree> Editor<'_, T> {
    pub fn set_style(&mut self, el: NodeId, property: &str, value: Option<&str>) {
        let css = with_style(self.doc().attr(el, atoms::STYLE).unwrap_or(""), property, value);
        self.tree.set_attr(el, "style", Some(css.as_str()).filter(|c| !c.is_empty()));
    }

    /// The texts between two places, split so that they have nothing else in them.
    pub fn pieces(&mut self, start: Spot, end: Spot) -> Vec<NodeId> {
        let mut all = texts(&self.flow(), start, end);
        if let (Spot::Text(n, i), Some(&last)) = (end, all.last()) {
            if n == last {
                self.halve(n, i);
            }
        }
        if let (Spot::Text(n, i), Some(first)) = (start, all.first_mut()) {
            if n == *first {
                if let Some(rest) = self.halve(n, i) {
                    *first = rest;
                }
            }
        }
        all
    }

    /// Splits a text in two, and returns the second one, or the first if that has it all.
    fn halve(&mut self, n: NodeId, i: usize) -> Option<NodeId> {
        let text = self.doc().text(n)?;
        if i == 0 || i >= text.len() {
            return None;
        }
        let rest = text.get(i..)?.to_owned();
        let (at, count) = (units(text.get(..i)?), units(&rest));
        let (parent, next) = (self.doc().parent(n)?, self.doc().next_sibling(n));
        let new = self.tree.text(&rest)?;
        self.tree.replace(n, at, count, "");
        self.tree.insert(parent, new, next);
        Some(new)
    }

    /// The nearest inline element around a node for which `f` holds.
    fn around(&self, node: NodeId, f: impl Fn(&Document, NodeId) -> bool) -> Option<NodeId> {
        let (doc, flow) = (self.doc(), self.flow());
        doc.ancestors(node).take_while(|&n| n != self.host.node && flow.role(n) != Role::Block).find(|&n| f(doc, n))
    }

    /// Whether an element has nothing to say any more.
    fn is_plain(&self, el: NodeId) -> bool {
        matches!(self.tag(el), "span" | "font") && self.doc().attrs(el).len() == 0
    }

    /// Takes a look from an element.
    fn strip(&mut self, mut el: NodeId, kind: LookKind) {
        if tags(kind).contains(&self.tag(el)) {
            if self.doc().attrs(el).len() == 0 {
                return self.unwrap(el);
            }
            el = self.rename(el, "span");
        }
        if let Some(name) = font_attribute(kind).filter(|_| self.tag(el) == "font") {
            self.tree.set_attr(el, name, None);
        }
        let property = property(kind);
        if let Some(value) = style_of(self.doc(), el, property) {
            // The other lines stay.
            let gone = match kind {
                LookKind::Underline => "underline",
                LookKind::Strike => "line-through",
                _ => "",
            };
            let words = value.split_ascii_whitespace().filter(|v| !gone.is_empty() && !v.eq_ignore_ascii_case(gone));
            let rest = words.collect::<Vec<_>>().join(" ");
            self.set_style(el, property, Some(rest.as_str()).filter(|r| !r.is_empty()));
        }
        if self.is_plain(el) {
            self.unwrap(el);
        }
    }

    fn dress(&mut self, text: NodeId, kind: LookKind, value: &str, css: bool) {
        let tag = match (tags(kind).first().copied(), font_attribute(kind)) {
            (Some(tag), _) if !css || matches!(kind, LookKind::Sub | LookKind::Super) => tag,
            (None, Some(_)) if !css => "font",
            _ => "span",
        };
        let Some(el) = self.tree.element(tag) else { return };
        match font_attribute(kind) {
            Some(name) if tag == "font" => {
                self.tree.set_attr(el, name, Some(value));
            }
            _ if tag == "span" => {
                let value = match kind {
                    LookKind::Bold => "bold",
                    LookKind::Italic => "italic",
                    LookKind::Underline => "underline",
                    LookKind::Strike => "line-through",
                    LookKind::Size => value.parse().ok().and_then(|i: usize| SIZES.get(i.checked_sub(1)?).copied()).unwrap_or(value),
                    _ => value,
                };
                self.set_style(el, property(kind), Some(value));
            }
            _ => {}
        }
        self.wrap(&[text], el);
        self.unite(el);
    }

    /// Joins an element with equal ones on both sides.
    fn unite(&mut self, mut el: NodeId) {
        let equal = |e: &Self, a: NodeId, b: NodeId| {
            let doc = e.doc();
            doc.is_element(b)
                && e.flow().role(b) == Role::Inline
                && e.tag(a) == e.tag(b)
                && doc.attrs(a).len() == doc.attrs(b).len()
                && doc.attrs(a).all(|x| doc.attrs(b).any(|y| x == y))
        };
        if let Some(before) = self.doc().prev_sibling(el).filter(|&n| equal(self, el, n)) {
            self.pour(el, before);
            el = before;
        }
        if let Some(after) = self.doc().next_sibling(el).filter(|&n| equal(self, el, n)) {
            self.pour(after, el);
        }
    }

    fn pour(&mut self, from: NodeId, into: NodeId) {
        while let Some(n) = self.doc().first_child(from) {
            if !self.tree.insert(into, n, None) {
                break;
            }
        }
        self.tree.detach(from);
    }

    /// Gives texts a look, or takes it from them.
    pub fn apply(&mut self, texts: &[NodeId], look: &Look, css: bool) {
        let kind = look.kind;
        for &t in texts {
            if look_at(&self.flow(), t, kind) == look.value {
                continue;
            }
            let other = match kind {
                LookKind::Sub => Some(LookKind::Super),
                LookKind::Super => Some(LookKind::Sub),
                _ => None,
            };
            for kind in std::iter::once(kind).chain(other) {
                for _ in 0..64 {
                    let Some(el) = self.around(t, |doc, n| says(doc, n, kind).is_some()) else { break };
                    let el = self.isolate(t, el);
                    self.strip(el, kind);
                }
            }
            match &look.value {
                Some(value) => {
                    if look_at(&self.flow(), t, kind).as_ref() != Some(value) {
                        self.dress(t, kind, value, css);
                    }
                }
                // A block around it has it.
                None if look_at(&self.flow(), t, kind).is_some() => {
                    if let (LookKind::Bold | LookKind::Italic, Some(el)) = (kind, self.tree.element("span")) {
                        self.set_style(el, property(kind), Some("normal"));
                        self.wrap(&[t], el);
                        self.unite(el);
                    }
                }
                None => {}
            }
        }
    }

    /// Joins texts next to each other that a command has split. The places move along.
    pub fn join_texts(&mut self, texts: &[NodeId], spots: &mut [Spot; 2]) {
        for &t in texts {
            let next = self.doc().next_sibling(t);
            for t in [Some(t), next].into_iter().flatten() {
                let doc = self.doc();
                let Some(before) = doc.prev_sibling(t).filter(|&n| doc.is_text(n) && doc.is_text(t)) else { continue };
                let (len, text) = (doc.text(before).unwrap_or(""), doc.text(t).unwrap_or("").to_owned());
                let (bytes, at) = (len.len(), units(len));
                if !self.tree.replace(before, at, 0, &text) {
                    continue;
                }
                for s in spots.iter_mut() {
                    match *s {
                        Spot::Text(n, i) if n == t => *s = Spot::Text(before, bytes + i),
                        Spot::In(p, Some(n)) if n == t => *s = Spot::In(p, self.doc().next_sibling(t)),
                        _ => {}
                    }
                }
                self.tree.detach(t);
            }
        }
    }

    pub fn link(&mut self, texts: &[NodeId], href: &str) {
        self.unlink(texts);
        for &t in texts {
            let Some(a) = self.tree.element("a") else { return };
            self.tree.set_attr(a, "href", Some(href));
            self.wrap(&[t], a);
            self.unite(a);
        }
    }

    /// Takes the links from texts.
    pub fn unlink(&mut self, texts: &[NodeId]) {
        for &t in texts {
            for _ in 0..8 {
                let Some(a) = self.around(t, |doc, n| name(doc, n) == "a") else { break };
                let a = self.isolate(t, a);
                self.unwrap(a);
            }
        }
    }

    /// The link that a place is in.
    pub fn link_at(&self, node: NodeId) -> Option<NodeId> {
        let own = Some(node).filter(|&n| self.tag(n) == "a" && n != self.host.node);
        own.or_else(|| self.around(node, |doc, n| name(doc, n) == "a"))
    }

    pub fn remove_format(&mut self, texts: &[NodeId]) {
        let format = |doc: &Document, n: NodeId| {
            matches!(
                name(doc, n),
                "b" | "strong" | "i" | "em" | "u" | "ins" | "s" | "strike" | "del" | "sub" | "sup" | "font" | "span" | "small"
                    | "big" | "code" | "mark" | "tt" | "kbd" | "samp" | "var" | "cite" | "dfn" | "q" | "abbr" | "acronym" | "bdo"
            )
        };
        for &t in texts {
            for _ in 0..64 {
                let Some(el) = self.around(t, format) else { break };
                let el = self.isolate(t, el);
                self.unwrap(el);
            }
        }
    }
}
