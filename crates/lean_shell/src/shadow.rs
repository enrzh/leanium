//! Shadow trees: the switch for rendering them, and the ways through a
//! document that lead into them if it is on.
//!
//! The document has the trees in any case, script works with them, and content
//! policies count in them. Without the switch, `lean_js` makes do with the
//! children of the hosts (`JsRuntime::hide_unslotted`).
//!
//! With the switch, the shell fetches the style sheets and pictures that shadow
//! trees need, `lean_js` keeps `adoptedStyleSheets` for [`each_adopted`], and
//! changes in shadow trees reach `StyleMap::restyle` and
//! `LayoutResult::update`. What is left are the scoped sheets themselves, for
//! which `lean_style` has to land first. `Services` keeps them next to
//! `sheets` and
//! - collects them in `refresh_sheets`, whose signature covers what they are
//!   made of, with `sheets_from_cache`'s loader and [`each_adopted`];
//! - tells them the changes of `Look::restyle` before the styles;
//! - puts them, and [`DomView::is_defined`] for `:defined`, into every
//!   `StyleContext` that `compute_styles_with`, `restyle` and
//!   `resize_containers` get.

use std::iter::successors;

use lean_dom::{Document, NodeId};
use lean_js::DomView;

/// Whether shadow trees are rendered. Everything in the shell asks here.
pub(crate) const SHADOW_RENDERING: bool = cfg!(feature = "shadow-rendering");

/// The shadow root of an element, if it is rendered.
fn inner(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.shadow_root(node).filter(|_| SHADOW_RENDERING)
}

/// Whether a node is in the document, or in a shadow tree of it that is
/// rendered.
pub(crate) fn is_connected(doc: &Document, node: NodeId) -> bool {
    doc.is_alive(node) && (if SHADOW_RENDERING { doc.composed_root_node(node) } else { doc.root_node(node) }) == doc.root()
}

/// The parents of a node, and the host after a shadow root.
pub(crate) fn above(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let up = |n: NodeId| doc.parent(n).or_else(|| doc.shadow_host(n).filter(|_| SHADOW_RENDERING));
    successors(up(node), move |n| up(*n))
}

/// What a node is shown in, from the inside out.
pub(crate) fn around(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let flat = SHADOW_RENDERING && doc.has_shadow_roots();
    let up = move |n: NodeId| if flat { doc.flat_parent(n) } else { doc.parent(n) };
    successors(up(node), move |n| up(*n))
}

/// Everything below a node in document order. A shadow tree comes right after
/// its host.
pub(crate) fn below(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let mut walks = vec![doc.descendants(node)];
    let mut root = inner(doc, node);
    let enters = SHADOW_RENDERING && doc.has_shadow_roots();
    std::iter::from_fn(move || {
        if let Some(root) = root.take() {
            walks.push(doc.descendants(root));
            return Some(root);
        }
        loop {
            if let Some(n) = walks.last_mut()?.next() {
                root = if enters { inner(doc, n) } else { None };
                return Some(n);
            }
            walks.pop();
        }
    })
}

/// Calls `f` with the number and the text of each sheet that a shadow root has
/// adopted, in order. Equal numbers are the same sheet.
// For the scoped sheets of `lean_style`, see above.
#[allow(dead_code)]
pub(crate) fn each_adopted(view: &DomView, root: NodeId, f: &mut dyn FnMut(u32, &str)) {
    view.adopted_sheets(root).for_each(|(number, text)| f(number, text));
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_dom::{HtmlParser, ParseLimits, ParseOptions};

    #[test]
    fn ways_lead_into_shadow_trees_only_if_they_are_rendered() {
        let mut parser = HtmlParser::new(&ParseOptions::default(), &ParseLimits::default());
        parser.allow_shadow_roots(true);
        parser.feed(b"<body><div id=h><template shadowrootmode=open><p id=in><slot></slot></p></template><b id=s>x</b></div><i id=after></i>");
        let doc = parser.finish();
        let ids = |nodes: Vec<NodeId>| nodes.into_iter().filter_map(|n| doc.attr(n, lean_dom::atoms::ID)).collect::<Vec<_>>().join(" ");
        let all = below(&doc, doc.root()).collect::<Vec<_>>();
        assert_eq!(ids(all.clone()), if SHADOW_RENDERING { "h in s after" } else { "h s after" });
        let host = all.iter().copied().find(|n| doc.shadow_root(*n).is_some()).unwrap();
        let inside = doc.first_child(doc.shadow_root(host).unwrap()).unwrap();
        assert_eq!(is_connected(&doc, inside), SHADOW_RENDERING);
        assert_eq!(ids(above(&doc, inside).collect()), if SHADOW_RENDERING { "h" } else { "" });
        let slotted = doc.last_child(host).unwrap();
        assert!(is_connected(&doc, slotted));
        assert_eq!(ids(above(&doc, slotted).collect()), "h");
        assert_eq!(ids(around(&doc, slotted).collect()), if SHADOW_RENDERING { "in h" } else { "h" });
    }
}
