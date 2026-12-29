//! HTML serialization, for tests and debugging.

use std::collections::HashSet;

use crate::atom::atoms;
use crate::document::{Document, Namespace, NodeId, NodeKind};
use crate::shadow::{ShadowRootInit, ShadowRootMode};

/// Serializes a node and its subtree (outer HTML), following the HTML
/// fragment serialization algorithm. For the document or a fragment this is
/// its children. Shadow roots are left out; see [`Document::get_html`]. Does
/// not recurse, so depth is not limited by the stack.
pub fn serialize(doc: &Document, id: NodeId) -> String {
    write(doc, id, !doc.is_shadow_root(id), &|_| None)
}

/// What [`Document::get_html`] includes.
#[derive(Clone, Copy, Debug, Default)]
pub struct HtmlOptions<'a> {
    /// All shadow roots that are serializable.
    pub serializable_shadow_roots: bool,
    /// These shadow roots in any case.
    pub shadow_roots: &'a [NodeId],
}

impl Document {
    /// `node.getHTML(options)` for an element or a shadow root: the markup of
    /// what is in it, with shadow roots as `<template shadowrootmode>`.
    /// Without options, this is `innerHTML`.
    pub fn get_html(&self, node: NodeId, options: &HtmlOptions<'_>) -> String {
        let listed: HashSet<NodeId> = options.shadow_roots.iter().copied().collect();
        write(self, node, false, &|host| {
            let root = self.shadow_root(host)?;
            let info = self.shadow_root_info(root)?;
            let wanted = options.serializable_shadow_roots && info.init.serializable;
            (wanted || listed.contains(&root)).then_some(root)
        })
    }
}

/// `shadow_of` returns the shadow root to print for an element.
fn write(
    doc: &Document,
    id: NodeId,
    outer: bool,
    shadow_of: &dyn Fn(NodeId) -> Option<NodeId>,
) -> String {
    let mut out = String::new();
    let mut cur = id;
    'open: loop {
        if outer || cur != id {
            open(doc, cur, &mut out);
        }
        if let Some(child) = shadow_of(cur).or_else(|| first_inside(doc, cur)) {
            cur = child;
            continue;
        }
        loop {
            if outer || cur != id {
                close(doc, cur, &mut out);
            }
            if cur == id {
                return out;
            }
            if let Some(host) = doc.shadow_host(cur) {
                // The shadow root comes before the children.
                match first_inside(doc, host) {
                    Some(child) => {
                        cur = child;
                        continue 'open;
                    }
                    None => {
                        cur = host;
                        continue;
                    }
                }
            }
            if let Some(next) = doc.next_sibling(cur) {
                cur = next;
                continue 'open;
            }
            // From template contents, climb to the template element itself.
            let parent = doc.parent(cur).unwrap_or(id);
            cur = match doc.template_host(parent) {
                Some(host) if parent != id => host,
                _ => parent,
            };
        }
    }
}

/// The first node to print inside `id`: a child, or for a template the first
/// child of its contents.
fn first_inside(doc: &Document, id: NodeId) -> Option<NodeId> {
    if is_void(doc, id) {
        return None;
    }
    doc.first_child(doc.template_contents(id).unwrap_or(id))
}

pub(crate) fn is_void(doc: &Document, id: NodeId) -> bool {
    use atoms::*;
    doc.is_html_element(id)
        && doc.tag(id).is_some_and(|t| {
            [
                AREA, BASE, BASEFONT, BGSOUND, BR, COL, EMBED, FRAME, HR, IMG, INPUT, KEYGEN, LINK,
                META, PARAM, SOURCE, TRACK, WBR,
            ]
            .contains(&t)
        })
}

/// Whether text inside this element is written without escaping.
fn is_raw_text(doc: &Document, id: NodeId) -> bool {
    use atoms::*;
    doc.is_html_element(id)
        && doc.tag(id).is_some_and(|t| {
            [STYLE, SCRIPT, XMP, IFRAME, NOEMBED, NOFRAMES, PLAINTEXT].contains(&t)
                // Template contents belong to an inert document even when
                // the parser of the host document had scripting enabled.
                || (t == NOSCRIPT
                    && doc.scripting_enabled()
                    && doc.template_host(doc.composed_root_node(id)).is_none())
        })
}

fn open(doc: &Document, id: NodeId, out: &mut String) {
    match doc.kind(id) {
        Some(NodeKind::Element) => {
            out.push('<');
            out.push_str(doc.tag_name(id).unwrap_or(""));
            for a in doc.attrs(id) {
                out.push(' ');
                out.push_str(match a.namespace {
                    Namespace::XLink => "xlink:",
                    Namespace::Xml => "xml:",
                    Namespace::XmlNs if a.name != atoms::XMLNS => "xmlns:",
                    _ => "",
                });
                out.push_str(doc.atom_str(a.name));
                out.push_str("=\"");
                escape(a.value, true, out);
                out.push('"');
            }
            out.push('>');
        }
        Some(NodeKind::Text) => {
            let text = doc.text(id).unwrap_or("");
            if doc.parent(id).is_some_and(|p| is_raw_text(doc, p)) {
                out.push_str(text);
            } else {
                escape(text, false, out);
            }
        }
        Some(NodeKind::Comment) => {
            let data = doc.text(id).unwrap_or("");
            match doc.instruction_target(id) {
                Some(target) => {
                    for s in ["<?", target, " ", data, ">"] {
                        out.push_str(s);
                    }
                }
                None => {
                    for s in ["<!--", data, "-->"] {
                        out.push_str(s);
                    }
                }
            }
        }
        Some(NodeKind::Doctype) => {
            out.push_str("<!DOCTYPE ");
            out.push_str(doc.doctype(id).map_or("", |d| &d.name));
            out.push('>');
        }
        Some(NodeKind::Document | NodeKind::DocumentFragment) | None => {
            if let Some(info) = doc.shadow_root_info(id) {
                open_shadow(&info.init, out);
            }
        }
    }
}

fn open_shadow(init: &ShadowRootInit, out: &mut String) {
    out.push_str("<template shadowrootmode=\"");
    out.push_str(match init.mode {
        ShadowRootMode::Open => "open",
        ShadowRootMode::Closed => "closed",
    });
    out.push('"');
    for (on, name) in [
        (init.delegates_focus, "delegatesfocus"),
        (init.serializable, "serializable"),
        (init.clonable, "clonable"),
    ] {
        if on {
            out.push_str(" shadowroot");
            out.push_str(name);
            out.push_str("=\"\"");
        }
    }
    out.push('>');
}

fn close(doc: &Document, id: NodeId, out: &mut String) {
    if let Some(tag) = doc.tag_name(id).filter(|_| !is_void(doc, id)) {
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    } else if doc.is_shadow_root(id) {
        out.push_str("</template>");
    }
}

fn escape(s: &str, attribute: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{A0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}
