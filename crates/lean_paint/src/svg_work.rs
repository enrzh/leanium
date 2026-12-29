//! Finds SVG documents that would keep `usvg` and `resvg` busy without an end.
//!
//! What a reference points to is copied, or at least visited, for each of its
//! users. So fourteen patterns whose ten shapes use the next one are a file of
//! 10 KB and 10^14 visits. This adds up beforehand how much work the elements
//! are, each as often as references lead to it. The number is an upper bound,
//! except for the time to paint pixels, which depends on the scale.

use crate::svg_css::{steps, MAX_STEPS};
use std::collections::HashMap;
use usvg::roxmltree::{Document, Node};

/// What an element costs that has nothing special. Other costs are relative.
const UNIT: u64 = 16;
/// Work allowed on top of a visit of each element. Two million elements are
/// twice of what `usvg` makes of `<use>` before it gives up, and some seconds.
/// A map with 100,000 shapes that share a pattern of ten is half of that.
pub(crate) const MAX_WORK: u64 = (2 << 20) * UNIT;
/// Uses of definitions that are copied for each user. `usvg` compares each
/// copy with all others.
const MAX_COPIES: u64 = 1 << 17;
/// Edges to look at again to find out what cycles cost.
const MAX_LOOKS: usize = 20_000_000;
/// Costs from here on are all the same.
const ENDLESS: u64 = 1 << 50;
/// No node or edge.
const NONE: u32 = u32::MAX;

/// How much there is to do for a document.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Load {
    /// All visits of elements, in units of a sixteenth of one.
    pub work: u64,
    /// The part of the work that is due to references.
    extra: u64,
    /// How often one of the images inside may be drawn, at most.
    pub repeats: u64,
}

impl Load {
    pub(crate) fn reference_visits(self) -> u64 {
        self.extra.div_ceil(UNIT)
    }
}

/// The load of a document, or `None` if it is too much.
pub(crate) fn measure(doc: &Document) -> Option<Load> {
    let text = doc.input_text();
    if !text.contains('#') {
        // Without references all is visited once.
        let elements: Vec<Node> = doc.descendants().filter(Node::is_element).collect();
        let work = elements.len() as u64 * UNIT + text.len() as u64 / 8;
        let fine = steps(&elements, |_| 1) <= MAX_STEPS;
        return fine.then_some(Load { work, extra: 0, repeats: 1 });
    }
    let sum = Drawing::new(doc).sum()?;
    sum.is_fine().then_some(sum.load)
}

struct Sum {
    load: Load,
    copies: u64,
    /// To match style sheets.
    steps: u64,
}

impl Sum {
    fn is_fine(&self) -> bool {
        self.load.extra <= MAX_WORK && self.copies <= MAX_COPIES && self.steps <= MAX_STEPS
    }
}

/// Numbers that are added up along references.
type Cost = [u64; 3];

fn add(a: Cost, b: Cost, times: u64) -> Cost {
    std::array::from_fn(|i| a[i].saturating_add(b[i].saturating_mul(times)).min(ENDLESS))
}

/// Nodes that cost something and lead to others.
#[derive(Default)]
struct Graph {
    nodes: Vec<Step>,
    edges: Vec<Edge>,
}

struct Step {
    cost: Cost,
    /// Only the most expensive one of its edges counts, not all of them.
    either: bool,
    /// `usvg` leaves out references that would lead back to it.
    once: bool,
    first: u32,
}

struct Edge {
    to: u32,
    times: u64,
    next: u32,
}

impl Graph {
    fn node(&mut self, cost: Cost, either: bool) -> u32 {
        self.nodes.push(Step {
            cost,
            either,
            once: false,
            first: NONE,
        });
        self.nodes.len() as u32 - 1
    }

    /// Does nothing if there is no such target.
    fn link(&mut self, from: u32, to: u32, times: u64) {
        if to == NONE || times == 0 {
            return;
        }
        let first = &mut self.nodes[from as usize].first;
        let next = std::mem::replace(first, self.edges.len() as u32);
        self.edges.push(Edge { to, times, next });
    }

    fn edges(&self, v: usize) -> impl Iterator<Item = &Edge> {
        let get = |i: u32| self.edges.get(i as usize);
        std::iter::successors(get(self.nodes[v].first), move |e| get(e.next))
    }

    /// What a node costs if those that it leads to cost `values`.
    fn cost(&self, v: usize, values: &[Cost]) -> Cost {
        let Step { cost, either, .. } = self.nodes[v];
        if !either {
            return self
                .edges(v)
                .fold(cost, |sum, e| add(sum, values[e.to as usize], e.times));
        }
        self.edges(v).fold(cost, |most, e| {
            let one = add([0; 3], values[e.to as usize], e.times);
            std::array::from_fn(|i| most[i].max(one[i]))
        })
    }

    /// What each node costs with all that follows. Finds the cycles with
    /// Tarjan's algorithm, which ends with the nodes that lead to others.
    /// `None` if one of them never ends, or is too long to tell.
    fn solve(&self) -> Option<Vec<Cost>> {
        let n = self.nodes.len();
        let mut order = vec![NONE; n];
        let mut low = vec![0u32; n];
        let mut done = vec![false; n];
        let mut values = vec![[0; 3]; n];
        let mut looks = 0;
        let (mut open, mut calls) = (Vec::new(), Vec::new());
        let mut count = 0;
        for start in 0..n {
            let mut enter = (order[start] == NONE).then_some(start);
            loop {
                if let Some(v) = enter.take() {
                    (order[v], low[v]) = (count, count);
                    count += 1;
                    open.push(v);
                    calls.push((v, self.nodes[v].first));
                }
                let Some((v, next)) = calls.last_mut() else {
                    break;
                };
                let v = *v;
                if let Some(edge) = self.edges.get(*next as usize) {
                    *next = edge.next;
                    let w = edge.to as usize;
                    if order[w] == NONE {
                        enter = Some(w);
                    } else if !done[w] {
                        low[v] = low[v].min(order[w]);
                    }
                    continue;
                }
                calls.pop();
                if let Some((from, _)) = calls.last() {
                    low[*from] = low[*from].min(low[v]);
                }
                if low[v] != order[v] {
                    continue;
                }
                let first = open.iter().rposition(|w| *w == v).unwrap_or(0);
                let group = open.split_off(first);
                if group.len() > 1 || self.edges(v).any(|e| e.to as usize == v) {
                    self.settle(&group, &mut values, &mut looks)?;
                } else {
                    values[v] = self.cost(v, &values);
                }
                for w in group {
                    done[w] = true;
                }
            }
        }
        Some(values)
    }

    /// The costs in a group of nodes that lead to each other. No way through
    /// it visits a definition twice, so as many rounds as it has definitions
    /// are enough.
    fn settle(&self, group: &[usize], values: &mut [Cost], looks: &mut usize) -> Option<()> {
        let (once, others): (Vec<usize>, Vec<usize>) =
            group.iter().copied().partition(|v| self.nodes[*v].once);
        let sorted = self.sorted(&others)?;
        let edges: usize = group.iter().map(|v| self.edges(*v).count() + 1).sum();
        for round in 0..=once.len() {
            *looks += edges;
            if *looks > MAX_LOOKS {
                return None;
            }
            for v in &sorted {
                values[*v] = self.cost(*v, values);
            }
            if round == once.len() {
                break;
            }
            let new: Vec<Cost> = once.iter().map(|v| self.cost(*v, values)).collect();
            let same = once.iter().zip(&new).all(|(v, new)| values[*v] == *new);
            if same {
                break;
            }
            for (v, new) in once.iter().zip(new) {
                values[*v] = new;
            }
        }
        Some(())
    }

    /// Nodes in an order in which each comes after those it leads to. `None`
    /// if there is a cycle.
    fn sorted(&self, nodes: &[usize]) -> Option<Vec<usize>> {
        let mut state: HashMap<usize, bool> = nodes.iter().map(|v| (*v, false)).collect();
        let mut waiting: HashMap<usize, u32> = HashMap::new();
        let mut out = Vec::with_capacity(nodes.len());
        for start in nodes {
            let mut calls = Vec::new();
            if !waiting.contains_key(start) {
                calls.push(*start);
                waiting.insert(*start, self.nodes[*start].first);
            }
            while let Some(v) = calls.last().copied() {
                let next = waiting.entry(v).or_insert(NONE);
                let Some(edge) = self.edges.get(*next as usize) else {
                    state.insert(v, true);
                    out.push(v);
                    calls.pop();
                    continue;
                };
                *next = edge.next;
                let w = edge.to as usize;
                match (state.get(&w), waiting.contains_key(&w)) {
                    // Not one of them, or finished.
                    (None | Some(true), _) => {}
                    (Some(false), true) => return None,
                    (Some(false), false) => {
                        calls.push(w);
                        waiting.insert(w, self.nodes[w].first);
                    }
                }
            }
        }
        Some(out)
    }
}

/// Properties that refer to definitions. Children take over the first three.
const FILL: usize = 0;
const STROKE: usize = 1;
const MARKER: usize = 2;
const CLIP: usize = 3;
const MASK: usize = 4;
const FILTER: usize = 5;
const INHERITED: usize = 3;

fn property(name: &str) -> Option<usize> {
    Some(match name {
        "fill" => FILL,
        "stroke" => STROKE,
        "marker" | "marker-start" | "marker-mid" | "marker-end" => MARKER,
        "clip-path" => CLIP,
        "mask" => MASK,
        "filter" => FILTER,
        _ => return None,
    })
}

/// Whether an element is of the kind that a property refers to.
fn suits(property: usize, tag: &str) -> bool {
    match property {
        FILL | STROKE => matches!(tag, "pattern" | "linearGradient" | "radialGradient"),
        MARKER => tag == "marker",
        CLIP => tag == "clipPath",
        MASK => tag == "mask",
        _ => tag == "filter",
    }
}

/// An id up to the first character that ends it in some place. The parsers of
/// CSS and `url()` differ in which those are.
pub(crate) fn short(id: &str) -> &str {
    let end = id.find([
        ')', '(', '"', '\'', ' ', '\t', '\n', '\r', '\x0C', ';', '{', '}', '/', '#',
    ]);
    // `usvg` trims an id in quotes of all that Unicode calls a space.
    id[..end.unwrap_or(id.len())].trim_end()
}

/// Short ids mentioned as `#id`.
pub(crate) fn ids(text: &str) -> impl Iterator<Item = &str> {
    text.split('#').skip(1).map(short)
}

/// Whether a value may lead to a definition.
pub(crate) fn refers(value: &str) -> bool {
    value.contains('#') || value.contains("inherit") || value.contains("context-")
}

/// Calls `f` for the properties that `name: value` declarations may set to
/// something that refers to a definition, with the text around.
fn declarations<'a>(css: &'a str, mut f: impl FnMut(usize, &'a str)) {
    for part in css.split([';', '{', '}']).filter(|p| refers(p)) {
        for (at, _) in part.match_indices(':') {
            let before = part[..at].trim_ascii_end();
            let mut names = before.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            match names.next().unwrap_or_default() {
                // A comment, perhaps.
                "" => (0..=FILTER).for_each(|p| f(p, part)),
                name => {
                    if let Some(p) = property(name) {
                        f(p, part);
                    }
                }
            }
        }
    }
}

/// The class, id or tag that an element must have to match a selector, or
/// `None` if that is not obvious.
pub(crate) fn required_name(selector: &str) -> Option<&str> {
    if selector.contains(['[', '"', '\'', '\\', '/', '(', '@']) {
        return None;
    }
    let last = selector
        .trim_ascii()
        .rsplit(|c: char| c.is_ascii_whitespace() || ">+~".contains(c))
        .next()?;
    let last = last.split(':').next()?;
    let name = last.rsplit(['.', '#']).next()?;
    (!name.is_empty() && name != "*").then_some(name)
}

/// The selectors of a rule, and its declarations.
pub(crate) fn rule(text: &str) -> (&str, &str) {
    let Some((head, body)) = text.rsplit_once('{') else {
        return ("*", text);
    };
    let (outer, selectors) = head.rsplit_once('{').unwrap_or(("@", head));
    // More braces are those of a rule like `@media`, or part of a comment, a
    // text or a mistake.
    let plain = outer.trim_ascii_start().starts_with('@') && !outer.contains([';', '"', '\'']);
    if plain && !text.contains("/*") && !text.contains("*/") {
        return (selectors, body);
    }
    ("*", text)
}

fn is_shape(tag: &str) -> bool {
    matches!(
        tag,
        "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
    )
}

/// Has text that is drawn.
fn is_text(tag: &str) -> bool {
    matches!(tag, "text" | "tspan" | "textPath" | "tref" | "a")
}

/// Definitions that `usvg` never uses inside of themselves.
fn is_definition(tag: &str) -> bool {
    matches!(
        tag,
        "pattern" | "clipPath" | "mask" | "filter" | "marker" | "linearGradient" | "radialGradient"
    )
}

/// How many points of a shape may have a marker, at most.
fn vertices(e: &Node, tag: &str) -> u64 {
    match tag {
        "path" => {
            let data = e.attribute("d").unwrap_or_default();
            let parts = svgtypes::PathParser::from(data).map_while(Result::ok);
            parts.fold(2, |sum, p| match p {
                svgtypes::PathSegment::EllipticalArc { .. } => sum + 8,
                _ => sum + 1,
            })
        }
        "polyline" | "polygon" => {
            // The shortest point is `0 0`.
            let bytes = e.attribute("points").unwrap_or_default().len();
            bytes as u64 / 3 + 2
        }
        _ if is_shape(tag) => 16,
        _ => 0,
    }
}

/// The element that a `<use>` refers to, found like `usvg` does.
fn used_id<'a>(e: &Node<'a, '_>) -> Option<&'a str> {
    let href = |namespace: Option<&str>| {
        let mut all = e.attributes();
        all.find(|a| a.name() == "href" && a.namespace() == namespace)
    };
    let href = href(None).or_else(|| href(Some("http://www.w3.org/1999/xlink")))?;
    Some(svgtypes::IRI::from_str(href.value()).ok()?.0)
}

/// Definitions that the rules of style sheets assign.
type Assigned = [Vec<u32>; 6];

struct Drawing<'a, 'input> {
    elements: Vec<Node<'a, 'input>>,
    /// The last element inside of each one.
    ends: Vec<u32>,
    /// The first element with an id.
    first: HashMap<&'a str, u32>,
    /// All elements with a shortened id, in the order of these.
    known: Vec<(&'a str, u32)>,
    /// Node `i` is the visit of element `i`.
    graph: Graph,
    /// Nodes that lead to one of the elements that suit a property.
    targets: HashMap<(&'a str, usize), u32>,
    /// Nodes that lead to all that a property is set to anywhere.
    any: [u32; 6],
    /// The work without references.
    plain: u64,
}

impl<'a, 'input> Drawing<'a, 'input> {
    fn new(doc: &'a Document<'input>) -> Self {
        let elements: Vec<Node> = doc.descendants().filter(Node::is_element).collect();
        let mut graph = Graph::default();
        let (mut first, mut known) = (HashMap::new(), Vec::new());
        let mut plain = 0;
        for (i, e) in (0..).zip(&elements) {
            let tag = e.tag_name().name();
            let mut cost = match tag {
                // They stay what they are when they are used.
                "stop" => 2,
                "linearGradient" | "radialGradient" => UNIT / 2,
                _ => UNIT,
            };
            for a in e.attributes() {
                cost += a.value().len() as u64 / 8;
                if a.name() == "id" {
                    known.push((short(a.value()), i));
                }
            }
            if is_text(tag) {
                let text = e.children().filter_map(|c| c.text());
                cost += text.map(|t| t.trim().len() as u64 * UNIT).sum::<u64>();
            }
            plain += cost;
            let image = matches!(tag, "image" | "feImage");
            // The copies are made for the size of the user.
            let units = |name: &'static str| e.attribute(name).unwrap_or_default();
            let copied = match tag {
                "clipPath" => units("clipPathUnits") == "objectBoundingBox",
                _ => is_definition(tag) && tag != "marker",
            };
            let copied = copied
                && !["patternUnits", "gradientUnits"]
                    .into_iter()
                    .any(|n| units(n) == "userSpaceOnUse");
            graph.node([cost, u64::from(image), u64::from(copied)], false);
            graph.nodes[i as usize].once = is_definition(tag);
            if let Some(id) = e.attribute("id") {
                first.entry(id).or_insert(i);
            }
        }
        known.sort_unstable();
        let any = std::array::from_fn(|_| graph.node([0; 3], true));
        Self {
            ends: Vec::new(),
            elements,
            first,
            known,
            graph,
            targets: HashMap::new(),
            any,
            plain,
        }
    }

    /// Links parents to their children. Gives the parent of each element.
    fn nest(&mut self) -> Vec<u32> {
        let mut numbers = HashMap::with_capacity(self.elements.len());
        let mut parents = vec![NONE; self.elements.len()];
        for (i, e) in (0..).zip(&self.elements) {
            numbers.insert(e.id(), i);
            if let Some(p) = e.parent().and_then(|p| numbers.get(&p.id())) {
                parents[i as usize] = *p;
                self.graph.link(*p, i, 1);
            }
        }
        self.ends = (0..self.elements.len() as u32).collect();
        for i in (0..parents.len()).rev() {
            if let Some(end) = self.ends.get(parents[i] as usize) {
                self.ends[parents[i] as usize] = (*end).max(self.ends[i]);
            }
        }
        parents
    }

    fn is_inside(&self, inner: u32, outer: u32) -> bool {
        outer <= inner
            && self
                .ends
                .get(outer as usize)
                .is_some_and(|end| inner <= *end)
    }

    /// The node for the elements that have a short id and suit a property.
    fn target(&mut self, id: &'a str, property: usize) -> u32 {
        if let Some(node) = self.targets.get(&(id, property)) {
            return *node;
        }
        let from = self.known.partition_point(|k| k.0 < id);
        let same = self.known[from..].iter().take_while(|k| k.0 == id);
        let elements = &self.elements;
        let suitable = |i: u32| suits(property, elements[i as usize].tag_name().name());
        let found: Vec<u32> = same.map(|k| k.1).filter(|i| suitable(*i)).collect();
        let node = self.one_of(&found);
        self.targets.insert((id, property), node);
        node
    }

    /// A node that leads to one of some others.
    fn one_of(&mut self, nodes: &[u32]) -> u32 {
        match nodes {
            [] => NONE,
            [one] => *one,
            _ => {
                let node = self.graph.node([0; 3], true);
                for n in nodes {
                    self.graph.link(node, *n, 1);
                }
                node
            }
        }
    }

    /// The node for the value of a property.
    fn value(&mut self, property: usize, text: &'a str) -> u32 {
        let mut found: Vec<u32> = ids(text)
            .map(|id| self.target(id, property))
            .filter(|n| *n != NONE)
            .collect();
        let pure = found.clone();
        if text.contains("inherit") && property >= INHERITED {
            found.push(self.any[property]);
        }
        if text.contains("context-") && property < MARKER {
            found.extend([self.any[FILL], self.any[STROKE]]);
        }
        let other = found.len() > pure.len();
        let node = match property {
            // All filters of a list are applied.
            FILTER if found.len() > 1 => {
                let node = self.graph.node([0; 3], false);
                for n in found {
                    self.graph.link(node, n, 1);
                }
                node
            }
            _ => self.one_of(&found),
        };
        if other {
            // Not `node`, which leads there itself.
            for n in pure {
                self.graph.link(self.any[property], n, 1);
            }
        } else {
            self.graph.link(self.any[property], node, 1);
        }
        node
    }

    /// What the style sheets assign, filed under one name that an element must
    /// have. That finds more elements than really match, never fewer. The
    /// empty name is for all elements.
    fn rules(&mut self) -> HashMap<&'a str, Assigned> {
        let mut rules: HashMap<&str, Assigned> = HashMap::new();
        let is_style = |e: &&Node| e.tag_name().name() == "style";
        let styles: Vec<Node> = self.elements.iter().filter(is_style).copied().collect();
        for style in styles {
            let texts = style.children().filter_map(|c| c.text());
            for (n, text) in texts.enumerate() {
                // Something before the rule has no braces, so it is a mistake,
                // or part of a comment, and what the rule is for is unclear.
                let mut torn = false;
                for (i, text) in text.split('}').enumerate() {
                    let (selectors, body) = if torn { ("*", text) } else { rule(text) };
                    torn = !text.contains('{') && !text.trim_ascii().is_empty();
                    if !refers(text) {
                        continue;
                    }
                    let mut found: Assigned = Default::default();
                    if n > 0 && i == 0 {
                        // It goes on after a comment of the document.
                        for (p, found) in found.iter_mut().enumerate() {
                            found.push(self.value(p, text));
                        }
                    }
                    declarations(body, |p, value| found[p].push(self.value(p, value)));
                    let found = found.map(|mut f| {
                        f.retain(|n| *n != NONE);
                        self.one_of(&f)
                    });
                    for selector in selectors.split(',') {
                        let name = required_name(selector).unwrap_or_default();
                        let filed = rules.entry(name).or_default();
                        for (filed, node) in filed.iter_mut().zip(found) {
                            if node != NONE {
                                filed.push(node);
                            }
                        }
                    }
                }
            }
        }
        rules
            .into_iter()
            .map(|(name, all)| (name, all.map(|a| vec![self.one_of(&a)])))
            .collect()
    }

    /// How many elements, shapes and points of these each element stands for
    /// with all copies that `<use>` makes. And what each `<use>` refers to,
    /// and the steps to match style sheets.
    fn copies(&mut self) -> Option<(Vec<Cost>, Vec<u32>, u64)> {
        let count_points = self
            .elements
            .first()?
            .document()
            .input_text()
            .contains("marker");
        let mut copies = Graph::default();
        let mut used = vec![NONE; self.elements.len()];
        for e in &self.elements {
            let tag = e.tag_name().name();
            // Text can have lines, which are up to three shapes more.
            let shapes = if is_text(tag) {
                4
            } else {
                u64::from(is_shape(tag))
            };
            let points = if count_points { vertices(e, tag) } else { 0 };
            copies.node([1, shapes, points], false);
        }
        for i in 0..self.elements.len() as u32 {
            let e = &self.elements[i as usize];
            // The links to children are already there.
            for edge in self.graph.edges(i as usize) {
                copies.link(i, edge.to, edge.times);
            }
            if e.tag_name().name() != "use" {
                continue;
            }
            let Some(target) = used_id(e).and_then(|id| self.first.get(id)).copied() else {
                continue;
            };
            if self.is_inside(i, target) {
                // It is left out, but only after a search through all of it.
                let size = u64::from(self.ends[target as usize] - target);
                let cost = &mut self.graph.nodes[i as usize].cost;
                *cost = add(*cost, [size / 16, 0, 0], 1);
                continue;
            }
            used[i as usize] = target;
            copies.link(i, target, 1);
        }
        let costs = copies.solve()?;
        // Each copy is matched as well.
        let all: Vec<usize> = (0..self.elements.len()).collect();
        let mut times = vec![1u64; all.len()];
        if used.iter().any(|u| *u != NONE) {
            times[1..].fill(0);
            for v in copies.sorted(&all)?.into_iter().rev() {
                for e in copies.edges(v) {
                    let of_v = times[v];
                    let sum = &mut times[e.to as usize];
                    *sum = add([*sum, 0, 0], [of_v, 0, 0], e.times)[0];
                }
            }
        }
        let steps = steps(&self.elements, |i| times[i]);
        Some((costs, used, steps))
    }

    /// Adds the costs that grow with the square of something, and those of
    /// text from elsewhere.
    fn special(&mut self, i: u32) {
        let e = self.elements[i as usize];
        let children = u64::from(self.ends[i as usize] - i);
        let more = match e.tag_name().name() {
            "linearGradient" | "radialGradient" => children.saturating_mul(children) / 256,
            "filter" => children.saturating_mul(children) / 64,
            "textPath" | "tref" => {
                let target = used_id(&e).and_then(|id| self.first.get(id));
                target.map_or(0, |t| {
                    let range = self.elements[*t as usize].range();
                    (range.end - range.start) as u64
                })
            }
            _ => 0,
        };
        let cost = &mut self.graph.nodes[i as usize].cost;
        *cost = add(*cost, [more, 0, 0], 1);
    }

    fn sum(mut self) -> Option<Sum> {
        let parents = self.nest();
        let (copies, used, steps) = self.copies()?;
        let rules = self.rules();
        // What each element hands down to its children.
        let mut inherited = vec![[NONE; INHERITED]; self.elements.len()];
        let mut names: Vec<&str> = Vec::new();
        for i in 0..self.elements.len() as u32 {
            self.special(i);
            let e = self.elements[i as usize];
            let tag = e.tag_name().name();
            let mut found: Assigned = Default::default();
            // An attribute leaves nothing to inherit.
            let mut set = [false; 6];
            for a in e.attributes() {
                let value: &'a str = a.value();
                if a.name() == "style" {
                    declarations(value, |p, text| found[p].push(self.value(p, text)));
                } else if let Some(p) = property(a.name()) {
                    if refers(value) {
                        found[p].push(self.value(p, value));
                    }
                    set[p] |= a.namespace().is_none() && !value.contains("inherit");
                }
            }
            names.clear();
            names.extend(["", tag]);
            names.extend(e.attribute("id"));
            names.extend(
                e.attribute("class")
                    .unwrap_or_default()
                    .split_ascii_whitespace(),
            );
            for assigned in names.iter().filter_map(|n| rules.get(n)) {
                for (found, assigned) in found.iter_mut().zip(assigned) {
                    found.extend(assigned);
                }
            }
            let parent = inherited.get(parents[i as usize] as usize).copied();
            let mut nodes = [NONE; 6];
            for (p, mut found) in found.into_iter().enumerate() {
                if let Some(above) = parent.and_then(|all| all.get(p).copied()) {
                    if !set[p] {
                        found.push(above);
                    }
                }
                found.retain(|n| *n != NONE);
                nodes[p] = self.one_of(&found);
            }
            inherited[i as usize].copy_from_slice(&nodes[..INHERITED]);

            // A copy takes over what is set at the `<use>`.
            let target = used[i as usize];
            let what = if target == NONE { i } else { target };
            let [_, mut shapes, mut points] = copies[what as usize];
            if target == NONE && !is_shape(tag) && !is_text(tag) {
                (shapes, points) = (0, 0);
            } else if target == NONE {
                shapes = if is_text(tag) { 4 } else { 1 };
            }
            let times = [shapes, shapes, points, 1, 1, 1];
            for (node, times) in nodes.into_iter().zip(times) {
                self.graph.link(i, node, times);
            }
            self.graph.link(i, target, 1);
            // Definitions can take their content from others.
            if (is_definition(tag) || tag == "feImage")
                && !matches!(tag, "mask" | "marker" | "clipPath")
            {
                for a in e.attributes().filter(|a| a.name() == "href") {
                    self.content(i, a.value());
                }
            }
        }
        let root = *self.graph.solve()?.first()?;
        let images = self.graph.nodes[..self.elements.len()]
            .iter()
            .map(|n| n.cost[1]);
        // Each image is counted at least once.
        let others = images.sum::<u64>().saturating_sub(1);
        Some(Sum {
            load: Load {
                work: root[0],
                extra: root[0].saturating_sub(self.plain),
                repeats: root[1].saturating_sub(others).max(1),
            },
            copies: root[2],
            steps,
        })
    }

    /// Links a definition to those that a reference to its content may mean.
    fn content(&mut self, from: u32, href: &'a str) {
        for id in ids(href) {
            // Of any kind, so not one of the properties.
            const ANY: usize = usize::MAX;
            let node = match self.targets.get(&(id, ANY)) {
                Some(node) => *node,
                None => {
                    let start = self.known.partition_point(|k| k.0 < id);
                    let same = self.known[start..].iter().take_while(|k| k.0 == id);
                    let found: Vec<u32> = same.map(|k| k.1).collect();
                    let node = self.one_of(&found);
                    self.targets.insert((id, ANY), node);
                    node
                }
            };
            self.graph.link(from, node, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(body: &str) -> Option<Sum> {
        let text = format!("<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink'>{body}</svg>");
        Drawing::new(&Document::parse(&text).unwrap()).sum()
    }

    fn is_fine(body: &str) -> bool {
        sum(body).is_some_and(|s| s.is_fine())
    }

    /// Definition `i` with something in it `n` times that uses the next one.
    type Make = fn(usize, usize) -> String;
    const CHAINS: [Make; 18] = [
        |i, n| {
            format!(
                "<pattern id='d{i}'>{}</pattern>",
                format!("<rect fill='url(#d{})'/>", i + 1).repeat(n)
            )
        },
        |i, n| {
            format!(
                "<pattern id='d{i}' fill='url( \"#d{}\" ) red'>{}</pattern>",
                i + 1,
                "<g><rect/></g>".repeat(n)
            )
        },
        |i, n| {
            format!(
                "<pattern id='d{i}'><rect style='a:b;stroke : url(#d{})'/>{}</pattern>",
                i + 1,
                format!(
                    "<rect style='x:y !important/**/stroke/**/:url(#d{})'/>",
                    i + 1
                )
                .repeat(n)
            )
        },
        |i, n| {
            format!(
                "<clipPath id='d{i}'>{}</clipPath>",
                format!("<rect clip-path='url(#d{})'/>", i + 1).repeat(n)
            )
        },
        |i, n| {
            format!(
                "<mask id='d{i}'>{}</mask>",
                format!("<g mask='url(#d{})'/>", i + 1).repeat(n)
            )
        },
        |i, n| {
            format!(
                "<mask id='d{i}'>{}</mask>",
                format!("<g mask='url(#d{0})'><g mask='inherit'/></g>", i + 1).repeat(n)
            )
        },
        |i, n| {
            format!(
                "<g id='d{i}'>{}</g>",
                format!("<use href='#d{}'/>", i + 1).repeat(n)
            )
        },
        |i, n| {
            format!(
                "<g id='d{i}'>{}</g>",
                format!("<use xlink:href=' #d{} '/>", i + 1).repeat(n)
            )
        },
        // The shapes take over what is set where they are used.
        |i, n| {
            format!("<g id='g{i}'>{}</g><pattern id='d{i}'><use href='#g{i}' fill='url(#d{})'/></pattern>", "<rect/>".repeat(n), i + 1)
        },
        |i, n| {
            format!(
                "<marker id='d{i}'><path d='M0 0{}' marker-mid='url(#d{})'/></marker>",
                " 1 1".repeat(n),
                i + 1
            )
        },
        |i, n| {
            format!(
                "<marker id='d{i}'><polyline points='0 0{}' style='marker:url(#d{})'/></marker>",
                " 1 1".repeat(n),
                i + 1
            )
        },
        |i, n| {
            format!(
                "<filter id='d{i}'>{}</filter><g id='g{i}' filter='url(#d{})'/>",
                format!("<feImage href='#g{i}'/>").repeat(n),
                i + 1
            )
        },
        |i, n| {
            format!(
                "<filter id='d{i}'><feImage href='#g{i}'/></filter><g id='g{i}' filter='{}'/>",
                format!("url(#d{}) ", i + 1).repeat(n)
            )
        },
        // The second one takes its content from the first.
        |i, n| {
            format!(
                "<pattern id='c{i}'>{}</pattern><pattern id='d{i}' href='#c{i}'/>",
                format!("<rect fill='url(#d{})'/>", i + 1).repeat(n)
            )
        },
        |i, n| {
            format!("<style>a, g > rect.c{i}:first-child{{fill:url(#d{})}}</style><pattern id='d{i}'>{}</pattern>", i + 1, format!("<rect class='z c{i}'/>").repeat(n))
        },
        |i, n| {
            format!("<style>#p{i} rect{{fill:url(#d{})}}</style><pattern id='d{i}'><g id='p{i}'>{}</g></pattern>", i + 1, "<rect/>".repeat(n))
        },
        |i, n| {
            format!("<style>rect,}} .q{{/*;*/fill/**/:url(#d{})}}</style><pattern id='d{i}'>{}</pattern>", i + 1, "<rect/>".repeat(n))
        },
        |i, n| {
            format!(
                "<pattern id='d{i}'><text fill='url(#d{})'>{}</text></pattern>",
                i + 1,
                "<tspan>a</tspan>".repeat(n)
            )
        },
    ];

    /// How long this takes depends on the length of the text only.
    #[test]
    fn work_is_counted_for_each_use() {
        for (n, make) in CHAINS.iter().enumerate() {
            // Rules without a name are for all levels at once.
            let body = |levels, times| (0..levels).map(|i| make(i, times)).collect::<String>();
            let work = |levels| sum(&body(levels, 10)).map_or(ENDLESS, |s| s.load.work);
            assert!(work(4) >= 1000 * UNIT, "{n}: {} units", work(4));
            assert!(!is_fine(&body(14, 10)), "{n}: endless");
            assert!(is_fine(&body(1, 1000)), "{n}: wide");
            assert!(is_fine(&body(3, 3)), "{n}: small");
        }
    }

    #[test]
    fn work_is_exact_without_doubts() {
        let work = |body: &str| sum(body).unwrap().load.work / UNIT;
        assert_eq!(work("<g/><g><rect/></g>"), 4);
        assert_eq!(
            work("<pattern id='p'><rect/></pattern><rect fill='url(#p)'/><rect fill='url(#q)'/>"),
            7
        );
        assert_eq!(work("<g fill='url(#p)'><rect/><rect fill='red'/><g/></g><pattern id='p'><rect/></pattern>"), 9);
        assert_eq!(
            work("<g id='a'><rect/></g><use href='#a'/><use href='#a'/>"),
            9
        );
        // Colours, links and what no such property can refer to.
        assert_eq!(
            work("<g id='fff'><rect/></g><a href='#fff'><rect fill='#fff' mask='url(#fff)'/></a>"),
            5
        );
    }

    #[test]
    fn style_sheets_are_matched_with_each_copy() {
        let steps = |uses: usize| {
            let body = "<style>rect{x:y}</style><g id='a'><rect/></g>".to_owned();
            sum(&(body + &"<use href='#a'/>".repeat(uses)))
                .unwrap()
                .steps
        };
        // Two for all of them, and three more for a `<rect>`.
        assert_eq!(steps(200) - steps(100), 100 * (1 + 1 + 4));
        let many = " g".repeat(12);
        let deep = "<g>".repeat(100) + "<g id='a'/>" + &"</g>".repeat(100);
        assert!(!is_fine(&format!(
            "<style>x{many}{{fill:red}}</style>{deep}"
        )));
        let text = format!(
            "<svg><style>x{many}{{fill:red}}</style>{}</svg>",
            deep.replace(" id='a'", "")
        );
        assert!(measure(&Document::parse(&text).unwrap()).is_none());
    }

    #[test]
    fn cycles_end() {
        // Itself, from inside and from all around.
        assert!(is_fine(
            "<pattern id='p'><rect fill='url(#p)'/></pattern><rect fill='url(#p)'/>"
        ));
        assert!(is_fine(
            "<g fill='url(#p)'><pattern id='p'><rect/><rect/></pattern><rect/></g>"
        ));
        assert!(is_fine("<g id='g'><use href='#g'/><rect/></g>"));
        assert!(is_fine(
            "<linearGradient id='a' href='#b'/><linearGradient id='b' href='#a'/>"
        ));
        assert!(is_fine("<marker id='m'><path d='M0 0' fill='context-stroke'/></marker><path d='M1 1' stroke='url(#p)' marker-end='url(#m)'/><pattern id='p'><path fill='context-fill'/></pattern>"));
        // All to each other: harmless with three, but 10! ways with ten.
        let all = |n: usize| {
            let users: String = (0..n)
                .map(|i| format!("<rect fill='url(#p{i})'/>"))
                .collect();
            (0..n)
                .map(|i| format!("<pattern id='p{i}'>{users}</pattern>"))
                .collect::<String>()
        };
        assert!(is_fine(&all(3)));
        assert!(!is_fine(&all(12)));
        // `usvg` goes round in this one until it is too deep.
        assert!(!is_fine("<g id='a'><use href='#b'/></g><g id='b'><use href='#c'/></g><g id='c'><use href='#a'/></g>"));
    }

    #[test]
    fn real_drawings_have_room() {
        // A map with a hatched area, 60,000 times.
        let hatch = format!(
            "<pattern id='p' patternUnits='userSpaceOnUse'>{}</pattern>",
            "<path d='M0 0h9'/>".repeat(10)
        );
        assert!(is_fine(
            &(hatch + &"<path fill='url(#p)' d='M0 0h9v9z'/>".repeat(60_000))
        ));
        // A chart with points, and icons from a list.
        let dots = "<marker id='m'><circle r='2'/></marker>";
        let line = format!(
            "<path marker-mid='url(#m)' marker-end='url(#m)' d='M0 0{}'/>",
            "L9 9".repeat(50_000)
        );
        assert!(is_fine(&(dots.to_owned() + &line)));
        let icon = format!(
            "<symbol id='i'>{}</symbol>",
            "<path d='M0 0h9'/>".repeat(20)
        );
        assert!(is_fine(&(icon + &"<use href='#i'/>".repeat(20_000))));
        // Bars with a gradient each.
        let bars: String = (0..10_000).map(|i| format!("<linearGradient id='g{i}'><stop/><stop/></linearGradient><rect fill='url(#g{i})'/>")).collect();
        assert!(is_fine(&bars));
    }

    #[test]
    fn drawings_inside_are_counted() {
        let repeats = |body: &str| sum(body).unwrap().load.repeats;
        assert_eq!(repeats("<image/><image/><rect id='a'/>"), 1);
        assert_eq!(
            repeats(
                "<pattern id='p'><image/></pattern><rect fill='url(#p)'/><rect fill='url(#p)'/>"
            ),
            3
        );
    }
}
