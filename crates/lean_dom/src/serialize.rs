//! HTML serialization, for tests and debugging.

use crate::atom::atoms;
use crate::document::{Document, Namespace, NodeId, NodeKind};

/// Serializes a node and its subtree (outer HTML), following the HTML
/// fragment serialization algorithm. For the document or a fragment this is
/// its children. Does not recurse, so depth is not limited by the stack.
pub fn serialize(doc: &Document, id: NodeId) -> String {
    let mut out = String::new();
    let mut cur = id;
    'open: loop {
        open(doc, cur, &mut out);
        if let Some(child) = first_inside(doc, cur) {
            cur = child;
            continue;
        }
        loop {
            close(doc, cur, &mut out);
            if cur == id {
                return out;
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

fn is_void(doc: &Document, id: NodeId) -> bool {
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
                || (t == NOSCRIPT && doc.scripting_enabled())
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
            out.push_str("<!--");
            out.push_str(doc.text(id).unwrap_or(""));
            out.push_str("-->");
        }
        Some(NodeKind::Doctype) => {
            out.push_str("<!DOCTYPE ");
            out.push_str(doc.doctype(id).map_or("", |d| &d.name));
            out.push('>');
        }
        Some(NodeKind::Document | NodeKind::DocumentFragment) | None => {}
    }
}

fn close(doc: &Document, id: NodeId, out: &mut String) {
    if let Some(tag) = doc.tag_name(id).filter(|_| !is_void(doc, id)) {
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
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
