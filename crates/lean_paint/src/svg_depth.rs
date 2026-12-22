//! Finds SVG documents that would exhaust the stack.
//!
//! `usvg` limits how deep elements are nested, but not how long a chain of
//! references is, such as a mask with content that has a mask itself, and so
//! on. Parsing and drawing recurse along both, and a stack overflow ends the
//! process. This computes an upper bound for the recursion beforehand.

use std::collections::HashMap;
use usvg::roxmltree::{Document, Node};

/// Elements that may be nested in each other through any mix of parents and
/// references. Real drawings stay far below; the tests run chains of this
/// length on a stack of 2 MB.
const MAX_CHAIN: u32 = 400;

/// Whether the longest chain of children and references is short enough.
pub(crate) fn is_shallow(doc: &Document) -> bool {
    // Without references there is only nesting, which `usvg` limits.
    let text = doc.input_text();
    if !text.contains('#') && !text.contains("&#") {
        return true;
    }
    longest_chain(&graph(doc)) <= MAX_CHAIN
}

/// Nodes and what each of them leads to.
///
/// Every element has two nodes: the element, and the paint that it hands down
/// to its children. So a deep child of a filled group counts with its own
/// depth and that of the pattern.
#[derive(Default)]
struct Graph {
    edges: Vec<Vec<u32>>,
}

impl Graph {
    fn node(&mut self) -> u32 {
        self.edges.push(Vec::new());
        self.edges.len() as u32 - 1
    }

    fn link(&mut self, from: u32, to: u32) {
        self.edges[from as usize].push(to);
    }
}

/// Ids mentioned as `#id`, for example in `url(#id)` and `href="#id"`.
fn ids(text: &str) -> impl Iterator<Item = &str> {
    text.split('#').skip(1).map(|rest| {
        let end = rest.find([')', '"', '\'', ' ', '\t', '\n', '\r']);
        &rest[..end.unwrap_or(rest.len())]
    })
}

/// Properties that children take over. Unknown text counts as such.
fn is_inherited(property: &str) -> bool {
    let property = property.trim();
    !["mask", "clip-path", "filter", "href"].contains(&property)
}

/// Adds the references of `name: value` declarations.
fn declarations(
    graph: &mut Graph,
    css: &str,
    own: u32,
    inherited: u32,
    known: &HashMap<&str, u32>,
) {
    for declaration in css.split(';').filter(|d| d.contains('#')) {
        let name = declaration.split(':').next().unwrap_or_default();
        let name = name.rsplit('{').next().unwrap_or_default();
        let from = if is_inherited(name) { inherited } else { own };
        for target in ids(declaration).filter_map(|id| known.get(id)) {
            graph.link(from, *target);
        }
    }
}

/// A class, id or tag that an element must have to match a selector, or
/// `None` if that is not obvious.
fn required_name(selector: &str) -> Option<&str> {
    if selector.contains(['*', '[', ':', '\\', '/', '(']) {
        return None;
    }
    let last = selector
        .trim()
        .rsplit(|c: char| c.is_whitespace() || ">+~".contains(c));
    let name = last.into_iter().next()?.rsplit(['.', '#']).next()?;
    (!name.is_empty()).then_some(name)
}

fn graph(doc: &Document) -> Graph {
    let mut graph = Graph::default();
    let elements: Vec<Node> = doc.descendants().filter(Node::is_element).collect();
    // Element `i` is node `2 * i`, the paint it hands down `2 * i + 1`.
    let mut known = HashMap::new();
    let mut numbers = HashMap::new();
    for (i, e) in elements.iter().enumerate() {
        let (own, inherited) = (graph.node(), graph.node());
        graph.link(own, inherited);
        numbers.insert(e.id(), i as u32 * 2);
        if let Some(id) = e.attribute("id") {
            known.insert(id, own);
        }
    }
    // A rule is filed under one name that its element must have. That finds
    // more elements than really match, never fewer.
    let mut rules: HashMap<&str, (u32, u32)> = HashMap::new();
    let everything = (graph.node(), graph.node());
    for style in elements.iter().filter(|e| e.tag_name().name() == "style") {
        for text in style.children().filter_map(|c| c.text()) {
            for rule in text.split('}').filter(|r| r.contains('#')) {
                let (selectors, body) = match rule.rsplit_once('{') {
                    // A comment may hide a brace.
                    Some(parts) if !rule.contains("/*") => parts,
                    _ => ("*", rule),
                };
                let selectors = selectors.rsplit('{').next().unwrap_or_default();
                for selector in selectors.split(',') {
                    let (own, inherited) = match required_name(selector) {
                        Some(name) => *rules
                            .entry(name)
                            .or_insert_with(|| (graph.node(), graph.node())),
                        None => everything,
                    };
                    declarations(&mut graph, body, own, inherited, &known);
                }
            }
        }
    }
    for (i, e) in elements.iter().enumerate() {
        let (own, inherited) = (i as u32 * 2, i as u32 * 2 + 1);
        if let Some(parent) = e.parent().and_then(|p| numbers.get(&p.id())) {
            graph.link(*parent, own);
            graph.link(inherited, parent + 1);
        }
        for a in e.attributes() {
            if a.name() == "style" {
                declarations(&mut graph, a.value(), own, inherited, &known);
            } else if a.value().contains('#') {
                let from = if is_inherited(a.name()) {
                    inherited
                } else {
                    own
                };
                for target in ids(a.value()).filter_map(|id| known.get(id)) {
                    graph.link(from, *target);
                }
            }
        }
        let classes = e.attribute("class").unwrap_or_default().split_whitespace();
        let names = classes
            .chain(e.attribute("id"))
            .chain([e.tag_name().name()]);
        let matching = names.filter_map(|n| rules.get(n)).chain([&everything]);
        for rule in matching.copied().collect::<Vec<_>>() {
            graph.link(own, rule.0);
            graph.link(inherited, rule.1);
        }
    }
    graph
}

/// An upper bound for the length of all paths that visit no node twice.
/// Finds cycles with Tarjan's algorithm and counts all of their nodes. Works
/// without recursion, of course.
fn longest_chain(graph: &Graph) -> u32 {
    const NEW: u32 = u32::MAX;
    let n = graph.edges.len();
    let mut order = vec![NEW; n];
    let mut low = vec![0u32; n];
    // Length of the longest chain from here on; 0 until that is known.
    let mut length = vec![0u32; n];
    let (mut open, mut calls) = (Vec::new(), Vec::new());
    let (mut count, mut longest) = (0, 0);
    for start in 0..n {
        if order[start] != NEW {
            continue;
        }
        calls.push((start, 0));
        while let Some((v, next)) = calls.pop() {
            if next == 0 {
                order[v] = count;
                low[v] = count;
                count += 1;
                open.push(v);
            }
            if let Some(w) = graph.edges[v].get(next) {
                let w = *w as usize;
                calls.push((v, next + 1));
                if order[w] == NEW {
                    calls.push((w, 0));
                }
                continue;
            }
            for w in &graph.edges[v] {
                // Nodes of finished cycles have a length already.
                if length[*w as usize] == 0 {
                    low[v] = low[v].min(low[*w as usize]);
                }
            }
            if low[v] == order[v] {
                let first = open.iter().rposition(|w| *w == v).unwrap_or(0);
                let cycle = open.split_off(first);
                let after = cycle
                    .iter()
                    .flat_map(|w| &graph.edges[*w])
                    .map(|w| length[*w as usize])
                    .max();
                let total = after.unwrap_or(0).saturating_add(cycle.len() as u32);
                for w in cycle {
                    length[w] = total;
                }
                longest = longest.max(total);
            }
        }
    }
    longest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(edges: &[&[u32]]) -> u32 {
        longest_chain(&Graph {
            edges: edges.iter().map(|e| e.to_vec()).collect(),
        })
    }

    #[test]
    fn chains_and_cycles() {
        assert_eq!(chain(&[]), 0);
        assert_eq!(chain(&[&[]]), 1);
        assert_eq!(chain(&[&[1, 2], &[2], &[]]), 3);
        // Two nodes in a cycle, with one before and one after.
        assert_eq!(chain(&[&[1], &[2], &[1, 3], &[]]), 4);
        assert_eq!(chain(&[&[0]]), 1);
        assert_eq!(chain(&[&[1], &[0], &[0], &[2]]), 4);
        // Cycles that share a node, found from the back.
        assert_eq!(chain(&[&[], &[2, 0], &[1, 3], &[2]]), 4);
    }

    fn shallow(body: &str) -> bool {
        let text = format!("<svg xmlns='http://www.w3.org/2000/svg'>{body}</svg>");
        is_shallow(&Document::parse(&text).unwrap())
    }

    #[test]
    fn references_are_found_wherever_they_are() {
        type Make = fn(usize, usize) -> String;
        let makes: [Make; 7] = [
            |i, j| format!("<mask id='m{i}'><g mask='url(#m{j})'/></mask>"),
            |i, j| format!("<mask id='m{i}'><g style='x:y; mask : url( \"#m{j}\" )'/></mask>"),
            |i, j| format!("<g id='m{i}'><use href='#m{j}'/></g>"),
            |i, j| {
                format!("<style>a, mask > .c{i}{{mask:url(#m{j})}}</style><mask id='m{i}'><g class='z c{i}'/></mask>")
            },
            |i, j| format!("<style>#m{i} g{{mask:url(#m{j})}}</style><mask id='m{i}'><g/></mask>"),
            |i, j| {
                format!(
                    "<style>/*{{*/ g {{/*}}*/mask:url(#m{j})}}</style><mask id='m{i}'><g/></mask>"
                )
            },
            |i, j| format!("<pattern id='m{i}'><g fill='url(#m{j})'><g><g/></g></g></pattern>"),
        ];
        for (n, make) in makes.iter().enumerate() {
            let body = |len: usize| (0..len).map(|i| make(i, i + 1)).collect::<String>();
            assert!(shallow(&body(20)), "{n}: short");
            assert!(!shallow(&body(1000)), "{n}: long");
            // Many, but all pointing to the same one.
            let flat: String = (0..1000).map(|i| make(i, 2000)).collect();
            let flat = flat + &make(2000, 2001);
            assert!(shallow(&flat), "{n}: flat");
        }
    }
}
