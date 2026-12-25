//! Finds SVG documents that would exhaust the stack.
//!
//! `usvg` limits how deep elements are nested, but not how long a chain of
//! references is, such as a mask with content that has a mask itself, and so
//! on. Parsing and drawing recurse along both, and a stack overflow ends the
//! process. This computes an upper bound for the recursion beforehand.

use crate::svg_work::{ids, refers, required_name, rule, short};
use std::collections::HashMap;
use usvg::roxmltree::{Document, Node};

/// Elements that may be nested in each other through any mix of parents and
/// references, if each definition counts with its deepest part. Real drawings
/// stay far below.
const MAX_CHAIN: u32 = 400;

/// Whether the longest chain of children and references is short enough.
pub(crate) fn is_shallow(doc: &Document) -> bool {
    // Without references there is only nesting, which `usvg` limits.
    let text = doc.input_text();
    if !text.contains('#') && !text.contains("&#") {
        return true;
    }
    let (graph, paints) = graph(doc);
    let longest = lengths(&graph, Some(paints)).into_iter().max();
    longest.unwrap_or(0) <= MAX_CHAIN
}

/// Nodes and what each of them leads to.
///
/// What a reference leads to is a definition, such as a mask. That counts with
/// its depth, including the copies that `<use>` makes, as those can be in each
/// of many definitions. All other nodes only say what leads where. Every
/// element has two: the element, and the paint that it hands down to its
/// children, which may lead to further definitions.
#[derive(Default)]
struct Graph {
    edges: Vec<Vec<u32>>,
    depths: Vec<u32>,
}

impl Graph {
    fn node(&mut self, depth: u32) -> u32 {
        self.edges.push(Vec::new());
        self.depths.push(depth);
        self.edges.len() as u32 - 1
    }

    fn link(&mut self, from: u32, to: u32) {
        self.edges[from as usize].push(to);
    }
}

/// Properties that children take over. Unknown text counts as such, which finds
/// longer chains, never shorter ones: an element leads to what it hands down.
fn is_inherited(property: &str) -> bool {
    let property = property.trim();
    !["mask", "clip-path", "filter", "href"].contains(&property)
}

/// What the references of a document lead to.
struct Targets<'a> {
    /// By the shortened id, as `url()` and CSS end one at different characters.
    /// Leads to all elements with such an id: `usvg` takes the last one that it
    /// knows.
    known: HashMap<&'a str, u32>,
    /// All that is used as a fill or stroke, for `context-fill`.
    paints: Vec<u32>,
    /// All that is used by what children do not take over, for `inherit`.
    others: Vec<u32>,
    /// Nodes that lead to those of each list.
    any_paint: u32,
    any_other: u32,
}

impl Targets<'_> {
    /// Adds what the value of a property leads to, for an element that has the
    /// nodes `own` and `inherited`.
    fn link(&mut self, graph: &mut Graph, name: &str, value: &str, own: u32, inherited: u32) {
        let handed_down = is_inherited(name);
        let from = if handed_down { inherited } else { own };
        let plain = |c: u8| c.is_ascii_alphabetic() || c == b'-';
        // Not one with a comment in it, for example.
        let sure = name.trim().bytes().all(plain);
        for target in ids(value).filter_map(|id| self.known.get(id)) {
            graph.link(from, *target);
            if !(handed_down && sure) {
                self.others.push(*target);
            }
            if handed_down && !name.trim().starts_with("marker") {
                self.paints.push(*target);
            }
        }
        if value.contains("context-fill") || value.contains("context-stroke") {
            graph.link(inherited, self.any_paint);
        }
        // Of the others, a child only has the one of its parent if it asks.
        if value.contains("inherit") && !(handed_down && sure) {
            graph.link(from, self.any_other);
        }
    }

    /// Links the nodes for any target, once all are known.
    fn finish(mut self, graph: &mut Graph) {
        for (node, list) in [
            (self.any_paint, &mut self.paints),
            (self.any_other, &mut self.others),
        ] {
            list.sort_unstable();
            list.dedup();
            for target in list {
                graph.link(node, *target);
            }
        }
    }
}

/// Adds the references of `name: value` declarations.
fn declarations(graph: &mut Graph, targets: &mut Targets, css: &str, own: u32, inherited: u32) {
    for declaration in css.split(';').filter(|d| refers(d)) {
        let name = declaration.split(':').next().unwrap_or_default();
        // With more of these the name may be that of something else.
        let sure = declaration.matches(':').count() == 1 && !declaration.contains('{');
        let name = if sure { name } else { "?" };
        targets.link(graph, name, declaration, own, inherited);
    }
}

/// Nodes by a name, each leading to all that have it.
fn by_name<'a>(graph: &mut Graph, all: &[(&'a str, u32)]) -> HashMap<&'a str, u32> {
    let mut lists: HashMap<&str, Vec<u32>> = HashMap::new();
    for &(name, node) in all {
        lists.entry(name).or_default().push(node);
    }
    let mut found = HashMap::with_capacity(lists.len());
    for (name, list) in lists {
        let node = match list.as_slice() {
            [one] => *one,
            several => {
                let node = graph.node(0);
                for one in several {
                    graph.link(node, *one);
                }
                node
            }
        };
        found.insert(name, node);
    }
    found
}

/// How deep each element is, and what a `<use>` in it shows. In elements.
fn depths(elements: &[Node], named: &[(&str, u32)]) -> Vec<u32> {
    let mut graph = Graph::default();
    let mut numbers = HashMap::new();
    for e in elements {
        let node = graph.node(1);
        numbers.insert(e.id(), node);
        if let Some(parent) = e.parent().and_then(|p| numbers.get(&p.id())) {
            graph.link(*parent, node);
        }
    }
    let known = by_name(&mut graph, named);
    for (i, e) in elements.iter().enumerate() {
        for target in used(e).iter().filter_map(|id| known.get(id)) {
            graph.link(i as u32, *target);
        }
    }
    lengths(&graph, None)
}

/// The short ids of what a `<use>` shows; none for other elements.
fn used<'a>(e: &Node<'a, '_>) -> Vec<&'a str> {
    if e.tag_name().name() != "use" {
        return Vec::new();
    }
    let href = e.attributes().filter(|a| a.name() == "href");
    href.flat_map(|a| ids(a.value())).collect()
}

/// The graph of a document, and the node that leads to all paints.
fn graph(doc: &Document) -> (Graph, u32) {
    let mut graph = Graph::default();
    let elements: Vec<Node> = doc.descendants().filter(Node::is_element).collect();
    let mut named = Vec::new();
    let mut numbers = HashMap::new();
    for (i, e) in elements.iter().enumerate() {
        numbers.insert(e.id(), i as u32 * 2);
        // `usvg` takes an `xml:id` as well.
        for id in e.attributes().filter(|a| a.name() == "id") {
            named.push((short(id.value()), i as u32));
        }
    }
    let depths = depths(&elements, &named);
    // Element `i` is node `2 * i`, the paint it hands down `2 * i + 1`.
    for _ in &elements {
        let (own, inherited) = (graph.node(0), graph.node(0));
        graph.link(own, inherited);
    }
    // The drawing itself is like a definition.
    let root = graph.node(depths.first().copied().unwrap_or(0));
    graph.link(root, 0);
    let (mut shown, mut handed, mut defined) = (Vec::new(), Vec::new(), Vec::new());
    for (id, i) in named {
        let definition = graph.node(depths[i as usize]);
        graph.link(definition, i * 2);
        defined.push((id, definition));
        shown.push((id, i * 2));
        handed.push((id, i * 2 + 1));
    }
    let mut targets = Targets {
        known: by_name(&mut graph, &defined),
        paints: Vec::new(),
        others: Vec::new(),
        any_paint: graph.node(0),
        any_other: graph.node(0),
    };
    // What a `<use>` shows takes over the paint of the `<use>`.
    let shown = by_name(&mut graph, &shown);
    let mut users: HashMap<&str, u32> = HashMap::new();
    for (i, e) in elements.iter().enumerate() {
        for id in used(e) {
            let user = i as u32 * 2;
            if let Some(target) = shown.get(id) {
                graph.link(user, *target);
                let node = *users.entry(id).or_insert_with(|| graph.node(0));
                graph.link(node, user + 1);
            }
        }
    }
    for (id, inherited) in &handed {
        if let Some(node) = users.get(id) {
            graph.link(*inherited, *node);
        }
    }
    // A rule is filed under one name that its element must have. That finds
    // more elements than really match, never fewer.
    let mut rules: HashMap<&str, (u32, u32)> = HashMap::new();
    let everything = (graph.node(0), graph.node(0));
    for style in elements.iter().filter(|e| e.tag_name().name() == "style") {
        for text in style.children().filter_map(|c| c.text()) {
            // The part before had no rule, or a text that goes on in this one.
            let mut torn = false;
            for text in text.split('}') {
                let (selectors, body) = if torn { ("*", text) } else { rule(text) };
                torn = !text.contains('{') && !text.trim_ascii().is_empty()
                    || text.matches('"').count() % 2 == 1
                    || text.matches('\'').count() % 2 == 1;
                if !refers(text) {
                    continue;
                }
                for selector in selectors.split(',') {
                    let (own, inherited) = match required_name(selector) {
                        Some(name) => *rules
                            .entry(name)
                            .or_insert_with(|| (graph.node(0), graph.node(0))),
                        None => everything,
                    };
                    declarations(&mut graph, &mut targets, body, own, inherited);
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
                declarations(&mut graph, &mut targets, a.value(), own, inherited);
            } else if a.name() == "href" && e.tag_name().name() == "use" {
                // Done above.
            } else if a.name() != "id" && refers(a.value()) {
                targets.link(&mut graph, a.name(), a.value(), own, inherited);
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
    let paints = targets.any_paint;
    targets.finish(&mut graph);
    (graph, paints)
}

/// An upper bound for the depths added up along any path from each node that
/// visits no node twice. Finds cycles with Tarjan's algorithm and counts all of
/// their nodes. Works without recursion, of course.
///
/// `paints` is the node for `context-fill`. The markers that use it are in each
/// of the patterns that they lead to, if those have such markers in turn.
fn lengths(graph: &Graph, paints: Option<u32>) -> Vec<u32> {
    const NEW: u32 = u32::MAX;
    let n = graph.edges.len();
    let mut order = vec![NEW; n];
    let mut low = vec![0u32; n];
    // The result, once a node is done.
    let mut length = vec![0u32; n];
    let mut done = vec![false; n];
    let (mut open, mut calls) = (Vec::new(), Vec::new());
    let mut count = 0;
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
                if !done[*w as usize] {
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
                let depths = cycle.iter().map(|w| graph.depths[*w]);
                let mut sum = depths.clone().fold(0u32, u32::saturating_add);
                if cycle.len() > 1 && cycle.iter().any(|w| Some(*w as u32) == paints) {
                    sum = sum.saturating_mul(depths.filter(|d| *d > 0).count() as u32);
                }
                let total = after.unwrap_or(0).saturating_add(sum);
                for w in cycle {
                    length[w] = total;
                    done[w] = true;
                }
            }
        }
    }
    length
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(edges: &[&[u32]]) -> u32 {
        let graph = Graph {
            edges: edges.iter().map(|e| e.to_vec()).collect(),
            depths: vec![1; edges.len()],
        };
        lengths(&graph, None).into_iter().max().unwrap_or(0)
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
        let makes: [Make; 12] = [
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
            // An id with a space, which `url()` takes in quotes.
            |i, j| format!("<mask id='m{i} b'><g mask=\"url('#m{j} b')\"/></mask>"),
            |i, j| format!("<mask id='m{i}'><g mask=\"url('#m{j}\u{a0}')\"/></mask>"),
            // The same id again, where `usvg` does not look.
            |i, j| format!("<mask id='m{i}'><g mask='url(#m{j})'/></mask><foo id='m{i}'/>"),
            |i, j| format!("<mask xml:id='m{i}'><g mask='url(#m{j})'/></mask>"),
            |i, j| {
                format!("<style>.c{i}{{x:\"}} .q{{\";mask:url(#m{j})}}</style><mask id='m{i}'><g class='c{i}'/></mask>")
            },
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

    /// Few references, but those are deep inside of what they lead to. The way
    /// there is not always the one from parents to children.
    #[test]
    fn what_is_handed_down_counts_with_the_depth() {
        let deep = |inside: &str| format!("{}{inside}{}", "<g>".repeat(100), "</g>".repeat(100));
        type Make = fn(usize, &str) -> String;
        let makes: [(String, Make); 4] = [
            // The file of the review: an id with a space, 120 groups each.
            (deep("<rect fill=\"url('#p@ b')\"/>"), |i, inside| {
                format!("<pattern id='p{i} b'>{inside}</pattern>")
            }),
            // The paint of the `<use>` is that of the shape in the groups.
            (
                format!("<g id='deep'>{}</g>", deep("<rect/>")),
                |i, inside| {
                    let first = if i == 0 { inside } else { "" };
                    format!(
                        "{first}<pattern id='p{i}'><use href='#deep' fill='url(#p{})'/></pattern>",
                        i + 1
                    )
                },
            ),
            (
                format!(
                    "<marker id='deep'>{}</marker>",
                    deep("<rect fill='context-fill'/>")
                ),
                |i, inside| {
                    let first = if i == 0 { inside } else { "" };
                    format!("{first}<pattern id='p{i}'><path marker-end='url(#deep)' fill='url(#p{})'/></pattern>", i + 1)
                },
            ),
            (
                deep("<g mask='inherit'/>").replace("<g>", "<g mask='inherit'>"),
                |i, inside| {
                    format!(
                        "<mask id='p{i}'><g mask='url(#p{})'>{inside}</g></mask>",
                        i + 1
                    )
                },
            ),
        ];
        for (n, (inside, make)) in makes.iter().enumerate() {
            let body = |len: usize| {
                let one = |i: usize| make(i, &inside.replace('@', &(i + 1).to_string()));
                (0..len).map(one).collect::<String>()
            };
            assert!(shallow(&body(1)), "{n}: short");
            assert!(!shallow(&body(50)), "{n}: long");
        }
    }

    #[test]
    fn usual_drawings_pass() {
        // Icons that are used in a pattern and with it.
        let icon = format!(
            "<symbol id='i'>{}</symbol>",
            "<path d='M0 0h9'/>".repeat(100)
        );
        let uses = "<use href='#i' fill='url(#p)'/>".repeat(1000);
        assert!(shallow(&format!(
            "{icon}<pattern id='p'><use href='#i'/></pattern>{uses}"
        )));
        // Layers that are named with spaces, and arrows in the colour of a line.
        let layers: String = (0..1000)
            .map(|i| format!("<g id='Layer {i}'><rect/></g>"))
            .collect();
        let arrows = "<marker id='m'><path fill='context-stroke'/></marker>".to_owned()
            + &"<path stroke='url(#g)' marker-end='url(#m)'/>".repeat(1000);
        assert!(shallow(&format!(
            "{layers}<linearGradient id='g'/>{arrows}"
        )));
    }
}
