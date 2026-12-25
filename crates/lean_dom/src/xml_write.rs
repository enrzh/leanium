//! XML serialization, as the DOM Parsing standard has it.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use crate::atom::atoms;
use crate::document::{AttrRef, Document, Namespace, NodeId, NodeKind};
use crate::serialize::is_void;
use crate::xml::{is_name, is_xml_char};

/// The tree cannot be written as well-formed XML (an `InvalidStateError`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotWellFormed;

impl fmt::Display for NotWellFormed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the node cannot be written as well-formed XML")
    }
}

impl std::error::Error for NotWellFormed {}

/// `new XMLSerializer().serializeToString(node)`: a node and all in it as XML,
/// with the declarations of namespaces that it needs. What XML cannot express,
/// such as a comment with `--` in it, is written as it is.
///
/// Prefixes are chosen as in the standard, except that one that means something
/// else at that place is not used and a new one never hides one that exists;
/// so the markup always has the namespaces of the tree. Does not recurse.
pub fn serialize_xml(doc: &Document, id: NodeId) -> String {
    let mut w = Writer::new(doc, false);
    // Never an error if nothing is checked.
    let _ = w.write(id, true);
    w.out
}

/// The `innerHTML` (`outer` false) or `outerHTML` of a node in a document that
/// is not an HTML document. Fails for trees that would not be well-formed.
pub fn serialize_xml_checked(
    doc: &Document,
    id: NodeId,
    outer: bool,
) -> Result<String, NotWellFormed> {
    let mut w = Writer::new(doc, true);
    w.write(id, outer)?;
    Ok(w.out)
}

enum Task {
    /// A node, with the default namespace around it.
    Node(NodeId, Rc<str>),
    /// The end tag, and how many bindings to keep.
    End(String, usize),
}

struct Writer<'a> {
    doc: &'a Document,
    /// Whether to check.
    strict: bool,
    out: String,
    /// The prefixes of each namespace, in the order they were found.
    prefixes: HashMap<Rc<str>, Vec<Rc<str>>>,
    /// The namespaces of each prefix, innermost last.
    bound: HashMap<Rc<str>, Vec<Rc<str>>>,
    /// Prefix and namespace of all bindings that are in effect.
    log: Vec<(Rc<str>, Rc<str>)>,
    index: usize,
}

type Res = Result<(), NotWellFormed>;

/// The prefix an attribute has in the tree. Known namespaces come without, as
/// they are stored.
fn split_attr<'a>(doc: &'a Document, a: &AttrRef<'a>, uri: &str) -> (Option<&'a str>, &'a str) {
    let name = doc.atom_str(a.name);
    match a.namespace {
        Namespace::XLink => (Some("xlink"), name),
        Namespace::Xml => (Some("xml"), name),
        Namespace::XmlNs if a.name != atoms::XMLNS => (Some("xmlns"), name),
        Namespace::Other if !uri.is_empty() => match name.split_once(':') {
            Some((p, l)) => (Some(p), l),
            None => (None, name),
        },
        _ => (None, name),
    }
}

impl<'a> Writer<'a> {
    fn new(doc: &'a Document, strict: bool) -> Writer<'a> {
        let mut w = Writer {
            doc,
            strict,
            out: String::new(),
            prefixes: HashMap::new(),
            bound: HashMap::new(),
            log: Vec::new(),
            index: 1,
        };
        w.bind("xml".into(), Namespace::Xml.url().into());
        w
    }

    fn check(&self, fine: impl FnOnce() -> bool) -> Res {
        if self.strict && !fine() {
            return Err(NotWellFormed);
        }
        Ok(())
    }

    fn bind(&mut self, prefix: Rc<str>, uri: Rc<str>) {
        self.prefixes.entry(uri.clone()).or_default().push(prefix.clone());
        self.bound.entry(prefix.clone()).or_default().push(uri.clone());
        self.log.push((prefix, uri));
    }

    fn unbind(&mut self, keep: usize) {
        for (prefix, uri) in self.log.drain(keep..).rev() {
            if let Some(l) = self.prefixes.get_mut(&uri) {
                l.pop();
            }
            if let Some(l) = self.bound.get_mut(&prefix) {
                l.pop();
            }
        }
    }

    fn means(&self, prefix: &str, uri: &str) -> bool {
        self.bound.get(prefix).and_then(|l| l.last()).is_some_and(|u| **u == *uri)
    }

    /// *Retrieve a preferred prefix string*
    fn preferred(&self, wanted: Option<&str>, uri: &str) -> Option<Rc<str>> {
        if let Some(p) = wanted.filter(|p| self.means(p, uri)) {
            return Some(p.into());
        }
        let list = self.prefixes.get(uri)?;
        list.iter().rev().find(|p| self.means(p, uri)).cloned()
    }

    /// *Generate a prefix*
    fn generate(&mut self, local: &HashMap<Rc<str>, Rc<str>>) -> Rc<str> {
        loop {
            let new = format!("ns{}", self.index);
            self.index += 1;
            let used = self.bound.get(&new[..]).is_some_and(|l| !l.is_empty());
            if !used && !local.contains_key(&new[..]) {
                return new.into();
            }
        }
    }

    fn write(&mut self, id: NodeId, outer: bool) -> Res {
        let doc = self.doc;
        let none: Rc<str> = "".into();
        let mut tasks = Vec::new();
        if outer {
            if doc.kind(id) == Some(NodeKind::Document) {
                self.check(|| doc.document_element().is_some())?;
            }
            tasks.push(Task::Node(id, none));
        } else {
            let from = doc.template_contents(id).unwrap_or(id);
            tasks.extend(doc.children(from).rev().map(|c| Task::Node(c, none.clone())));
        }
        while let Some(task) = tasks.pop() {
            let (id, around) = match task {
                Task::Node(id, around) => (id, around),
                Task::End(name, keep) => {
                    if !name.is_empty() {
                        for s in ["</", &name, ">"] {
                            self.out.push_str(s);
                        }
                    }
                    self.unbind(keep);
                    continue;
                }
            };
            match doc.kind(id) {
                Some(NodeKind::Element) => {
                    let keep = self.log.len();
                    let (name, inside) = self.start(id, around)?;
                    tasks.push(Task::End(name, keep));
                    let from = doc.template_contents(id).unwrap_or(id);
                    tasks.extend(doc.children(from).rev().map(|c| Task::Node(c, inside.clone())));
                }
                Some(NodeKind::Document | NodeKind::DocumentFragment) => {
                    tasks.extend(doc.children(id).rev().map(|c| Task::Node(c, around.clone())));
                }
                _ => self.leaf(id)?,
            }
        }
        Ok(())
    }

    fn leaf(&mut self, id: NodeId) -> Res {
        let doc = self.doc;
        let text = doc.text(id).unwrap_or("");
        self.check(|| text.chars().all(is_xml_char))?;
        match doc.kind(id) {
            Some(NodeKind::Text) if doc.is_cdata(id) => {
                self.check(|| !text.contains("]]>"))?;
                for s in ["<![CDATA[", text, "]]>"] {
                    self.out.push_str(s);
                }
            }
            Some(NodeKind::Text) => {
                for c in text.chars() {
                    match c {
                        '&' => self.out.push_str("&amp;"),
                        '<' => self.out.push_str("&lt;"),
                        '>' => self.out.push_str("&gt;"),
                        c => self.out.push(c),
                    }
                }
            }
            Some(NodeKind::Comment) => match doc.instruction_target(id) {
                Some(target) => {
                    self.check(|| {
                        !target.contains(':')
                            && !target.eq_ignore_ascii_case("xml")
                            && !text.contains("?>")
                    })?;
                    for s in ["<?", target, " ", text, "?>"] {
                        self.out.push_str(s);
                    }
                }
                None => {
                    self.check(|| !text.contains("--") && !text.ends_with('-'))?;
                    for s in ["<!--", text, "-->"] {
                        self.out.push_str(s);
                    }
                }
            },
            Some(NodeKind::Doctype) => {
                let Some(d) = doc.doctype(id) else { return Ok(()) };
                self.check(|| {
                    let public = |c: char| {
                        c.is_ascii_alphanumeric() || " \r\n-'()+,./:=?;!*#@$_%".contains(c)
                    };
                    d.public_id.chars().all(public)
                        && d.system_id.chars().all(is_xml_char)
                        && !(d.system_id.contains('"') && d.system_id.contains('\''))
                })?;
                self.out.push_str("<!DOCTYPE ");
                self.out.push_str(&d.name);
                if !d.public_id.is_empty() {
                    for s in [" PUBLIC \"", &d.public_id, "\""] {
                        self.out.push_str(s);
                    }
                } else if !d.system_id.is_empty() {
                    self.out.push_str(" SYSTEM");
                }
                if !d.system_id.is_empty() {
                    let quote = if d.system_id.contains('"') { "'" } else { "\"" };
                    for s in [" ", quote, &d.system_id, quote] {
                        self.out.push_str(s);
                    }
                }
                self.out.push('>');
            }
            _ => {}
        }
        Ok(())
    }

    fn declare(&mut self, prefix: Option<&str>, uri: &str) {
        self.out.push_str(" xmlns");
        if let Some(p) = prefix {
            self.out.push(':');
            self.out.push_str(p);
        }
        self.out.push_str("=\"");
        self.escape(uri);
        self.out.push('"');
    }

    fn escape(&mut self, value: &str) {
        for c in value.chars() {
            match c {
                '&' => self.out.push_str("&amp;"),
                '<' => self.out.push_str("&lt;"),
                '>' => self.out.push_str("&gt;"),
                '"' => self.out.push_str("&quot;"),
                '\t' => self.out.push_str("&#9;"),
                '\n' => self.out.push_str("&#xA;"),
                '\r' => self.out.push_str("&#xD;"),
                c => self.out.push(c),
            }
        }
    }

    /// Writes the start tag. Returns the name for the end tag, empty if there
    /// is none, and the default namespace inside.
    fn start(&mut self, id: NodeId, around: Rc<str>) -> Result<(String, Rc<str>), NotWellFormed> {
        let doc = self.doc;
        let local_name = doc.tag_name(id).unwrap_or("");
        self.check(|| !local_name.contains(':') && is_name(local_name))?;
        let uri: Rc<str> = doc.namespace_uri(id).unwrap_or("").into();
        let attrs: Vec<(AttrRef<'a>, &'a str)> = doc
            .attrs(id)
            .map(|a| {
                let uri = doc.attr_namespace_uri(id, a.namespace, a.name).unwrap_or("");
                (a, uri)
            })
            .collect();

        // *Recording the namespace information*
        let mut local: HashMap<Rc<str>, Rc<str>> = HashMap::new();
        // Prefixes that must not get another meaning on this element.
        let mut used: HashSet<Rc<str>> = HashSet::new();
        let mut default: Option<&str> = None;
        for (a, _) in attrs.iter().filter(|(a, _)| a.namespace == Namespace::XmlNs) {
            if a.name == atoms::XMLNS {
                default = Some(a.value);
                continue;
            }
            let prefix = doc.atom_str(a.name);
            if a.value == Namespace::Xml.url() || self.means(prefix, a.value) {
                used.insert(prefix.into());
                continue;
            }
            let (prefix, value): (Rc<str>, Rc<str>) = (prefix.into(), a.value.into());
            self.bind(prefix.clone(), value.clone());
            local.insert(prefix, value);
        }

        let mut inside = around.clone();
        let mut ignore_default = false;
        let mut new: Option<(Option<Rc<str>>, Rc<str>)> = None;
        let name = if around == uri {
            ignore_default = default.is_some();
            if *uri == *Namespace::Xml.url() {
                format!("xml:{local_name}")
            } else {
                local_name.to_owned()
            }
        } else {
            let prefix = doc.prefix(id);
            self.check(|| prefix != Some("xmlns"))?;
            let candidate = match prefix {
                Some("xmlns") => Some("xmlns".into()),
                p => self.preferred(p, &uri),
            };
            let from_default = |inside: &mut Rc<str>| {
                if let Some(d) = default.filter(|&d| d != Namespace::Xml.url()) {
                    *inside = d.into();
                }
            };
            if let Some(p) = candidate {
                from_default(&mut inside);
                let name = format!("{p}:{local_name}");
                used.insert(p);
                name
            } else if let Some(p) = prefix.filter(|_| !uri.is_empty()) {
                let p = if local.contains_key(p) || used.contains(p) { self.generate(&local) } else { p.into() };
                self.bind(p.clone(), uri.clone());
                local.insert(p.clone(), uri.clone());
                from_default(&mut inside);
                let name = format!("{p}:{local_name}");
                new = Some((Some(p), uri.clone()));
                name
            } else {
                if default != Some(&uri) {
                    ignore_default = true;
                    new = Some((None, uri.clone()));
                }
                inside = uri.clone();
                local_name.to_owned()
            }
        };
        self.out.push('<');
        self.out.push_str(&name);
        if let Some((prefix, uri)) = &new {
            self.declare(prefix.as_deref(), uri);
        }
        self.attributes(&attrs, &mut local, used, ignore_default)?;

        let html = *uri == *Namespace::Html.url();
        let empty = doc.first_child(doc.template_contents(id).unwrap_or(id)).is_none();
        if empty && (!html || is_void(doc, id)) {
            self.out.push_str(if html { " />" } else { "/>" });
            return Ok((String::new(), inside));
        }
        self.out.push('>');
        Ok((name, inside))
    }

    fn attributes(
        &mut self,
        attrs: &[(AttrRef<'a>, &'a str)],
        local: &mut HashMap<Rc<str>, Rc<str>>,
        mut used: HashSet<Rc<str>>,
        ignore_default: bool,
    ) -> Res {
        let doc = self.doc;
        let mut seen = HashSet::new();
        for (a, uri) in attrs {
            let (prefix, name) = split_attr(doc, a, uri);
            if self.strict && !seen.insert((*uri, name)) {
                return Err(NotWellFormed);
            }
            let mut candidate: Option<Rc<str>> = None;
            if a.namespace == Namespace::XmlNs {
                let redundant = match prefix {
                    None => ignore_default,
                    Some(_) => {
                        local.get(name).is_none_or(|u| **u != *a.value) && self.means(name, a.value)
                    }
                };
                if a.value == Namespace::Xml.url() || redundant {
                    continue;
                }
                self.check(|| {
                    a.value != Namespace::XmlNs.url() && !(prefix.is_some() && a.value.is_empty())
                })?;
                candidate = prefix.map(Rc::from);
            } else if !uri.is_empty() {
                candidate = self.preferred(prefix, uri);
                if candidate.is_none() {
                    let fits = |p: &&str| {
                        !local.contains_key(*p) && !used.contains(*p) && !p.starts_with("xml")
                    };
                    let new = match prefix.filter(fits) {
                        Some(p) => p.into(),
                        None => self.generate(local),
                    };
                    self.bind(new.clone(), (*uri).into());
                    local.insert(new.clone(), (*uri).into());
                    self.declare(Some(&new), uri);
                    candidate = Some(new);
                }
                used.extend(candidate.clone());
            }
            self.check(|| {
                !name.contains(':')
                    && is_name(name)
                    && !(name == "xmlns" && uri.is_empty())
                    && a.value.chars().all(is_xml_char)
            })?;
            self.out.push(' ');
            if let Some(p) = &candidate {
                self.out.push_str(p);
                self.out.push(':');
            }
            self.out.push_str(name);
            self.out.push_str("=\"");
            self.escape(a.value);
            self.out.push('"');
        }
        Ok(())
    }
}
