//! Bringing styles and layout up to date instead of making them again.
//!
//! `lean_style` and `lean_layout` can do that if they are told what happened
//! to the document. For a frame of a live page the session tells, from the
//! mutations of `lean_js`. While a script runs and asks for sizes,
//! [`DomView::changes_since`] does: [`Look`] remembers the version of the
//! document that styles belong to and turns the changes since then into those
//! that `lean_style` understands.

use std::collections::{HashMap, HashSet};

use lean_dom::{atoms as a, Atom, Document, NodeId};
use lean_js::{DomChange, DomView};
use lean_layout::Change;
use lean_style::{compute_styles_with, Damage, Display, RestyleResult, SheetSet, StyleChange, StyleContext, StyleMap};

use crate::shadow::{above, below, is_connected, Scoped};

/// More new or changed boxes than this are laid out faster together.
pub(crate) const MANY_CHANGES: usize = 500;
/// More changes than this are not worth looking at one by one.
const TOO_MANY: usize = 4000;

/// Where a node is now.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Not in the document.
    Gone,
    /// In something that was inserted.
    Fresh,
    /// Where it was before.
    Old,
}

/// Turns what script did into what it means for styles. The changes describe
/// steps, the document their result: nodes can have moved on or be freed.
/// `None` if there is too much of it, or if the root was exchanged.
fn style_changes<'c>(doc: &Document, all: impl Iterator<Item = &'c DomChange>) -> Option<Vec<StyleChange>> {
    let all: Vec<&DomChange> = all.collect();
    let mut fresh: HashSet<NodeId> = HashSet::new();
    let mut known: HashMap<NodeId, Place> = HashMap::new();
    for change in &all {
        if let DomChange::Inserted { child, .. } = change {
            if !fresh.contains(child) && is_connected(doc, *child) {
                if doc.parent(*child) == Some(doc.root()) {
                    return None;
                }
                fresh.insert(*child);
            }
        }
    }
    let mut place = |n: NodeId| {
        *known.entry(n).or_insert_with(|| {
            if !doc.is_alive(n) {
                return Place::Gone;
            }
            let (mut top, mut new) = (n, fresh.contains(&n));
            for up in above(doc, n) {
                new |= fresh.contains(&up);
                top = up;
            }
            match () {
                _ if top != doc.root() => Place::Gone,
                _ if new => Place::Fresh,
                _ => Place::Old,
            }
        })
    };
    let (mut out, mut gone) = (Vec::new(), Vec::new());
    let mut attributes: HashSet<(NodeId, Atom)> = HashSet::new();
    let (mut texts, mut taken) = (HashSet::new(), HashSet::new());
    for change in all {
        match change {
            // Those in something new come with it.
            DomChange::Inserted { child, .. } => {
                let outermost = place(*child) == Place::Fresh && doc.parent(*child).is_some_and(|p| place(p) == Place::Old);
                if outermost && taken.insert((*child, true)) {
                    out.push(StyleChange::Inserted { node: *child });
                }
            }
            DomChange::Removed { parent, child, next } => {
                if *parent == doc.root() {
                    return None;
                }
                let mut nodes = vec![*child];
                if place(*child) == Place::Gone && doc.is_alive(*child) && taken.insert((*child, false)) {
                    // What has left it since has a change of its own.
                    nodes.extend(below(doc, *child));
                }
                if place(*parent) == Place::Old {
                    out.push(StyleChange::Removed { parent: *parent, next: *next, nodes: nodes.into() });
                } else {
                    gone.append(&mut nodes);
                }
            }
            // The first of several has the value that the styles know.
            DomChange::Attribute { element, name, old } => {
                if place(*element) == Place::Old && attributes.insert((*element, *name)) {
                    let known = *name == a::CLASS || *name == a::ID;
                    let old = old.clone().filter(|_| known);
                    out.push(StyleChange::Attribute { node: *element, name: doc.atom_str(*name).into(), old });
                }
            }
            DomChange::Text { node, .. } => {
                if place(*node) == Place::Old && texts.insert(*node) {
                    out.push(StyleChange::Text { node: *node });
                }
            }
            DomChange::Freed { node } => gone.push(*node),
        }
        if out.len() > TOO_MANY {
            return None;
        }
    }
    if !gone.is_empty() {
        // Only for forgetting their styles: nothing is around them any more.
        out.push(StyleChange::Removed { parent: doc.root(), next: None, nodes: gone.into() });
    }
    Some(out)
}

/// What changes to a document and its styles mean for its layout. `None` if
/// that is so much that the page is better laid out as a whole.
pub(crate) fn for_layout(
    doc: &Document,
    styles: &StyleMap,
    changes: &[StyleChange],
    result: &RestyleResult,
    arrived: &[NodeId],
) -> Option<Vec<Change>> {
    if result.changed.iter().filter(|c| c.1 == Damage::Relayout).count() > MANY_CHANGES {
        return None;
    }
    let mut boxes = Change::list(changes, result);
    // Change::list treats title, id and href as style-only. An image can show
    // its title as text, and SVG references are part of the drawing.
    for change in changes {
        if let StyleChange::Attribute { node, name, .. } = change {
            let image_text = &**name == "title" && doc.tag(*node) == Some(a::IMG) && doc.attr(*node, a::ALT).is_none();
            let svg_link = matches!(&**name, "href" | "id") && doc.namespace(*node) == Some(lean_dom::Namespace::Svg);
            if image_text || svg_link {
                boxes.push(Change::Content(*node));
            } else if matches!(&**name, "selected" | "label") && doc.tag(*node) == Some(a::OPTION) {
                // Options have no boxes of their own in a native select. Its
                // control box holds the current label or the marked rows.
                if let Some(select) = doc.ancestors(*node).find(|&n| doc.tag(n) == Some(a::SELECT)) {
                    boxes.push(Change::Content(select));
                }
            }
        }
    }
    let mut changes = boxes;
    // Those that `style_changes` adds for nodes that nothing is around.
    changes.retain(|c| !matches!(c, Change::Removed { parent, .. } if *parent == doc.root()));
    // What is not displayed has no boxes, and nothing around it changes.
    let mut unseen: HashSet<NodeId> = HashSet::new();
    for c in &changes {
        if let Change::Inserted(n) = *c {
            if doc.is_element(n) && styles.get(n).is_some_and(|s| s.layout.display == Display::None) {
                unseen.insert(n);
            }
        }
    }
    if !unseen.is_empty() {
        changes.retain(|c| match *c {
            Change::Style(n, _) | Change::Inserted(n) | Change::Content(n) | Change::Children(n) => {
                !unseen.contains(&n) && !above(doc, n).any(|n| unseen.contains(&n))
            }
            _ => true,
        });
    }
    changes.extend(arrived.iter().map(|n| Change::Content(*n)));
    // A drawing is one picture: whatever happens inside changes it.
    let mut drawings = HashSet::new();
    changes.retain(|c| {
        // Also custom properties, which carry the paint of drawings.
        let node = match *c {
            Change::Style(n, _) | Change::Inserted(n) | Change::Content(n) => n,
            Change::Removed { parent, .. } => parent,
            _ => return true,
        };
        let svg = |n: &NodeId| doc.tag(*n) == Some(a::SVG);
        if let Some(outer) = doc.ancestors(node).filter(svg).last() {
            drawings.insert(outer);
            return false;
        }
        let own = matches!(c, Change::Style(..) | Change::Removed { .. }) && svg(&node);
        if own {
            drawings.insert(node);
        }
        !matches!(c, Change::Removed { .. }) || !own
    });
    if result.silent {
        drawings.extend(drawings_with_variables(doc));
    }
    changes.extend(drawings.into_iter().map(Change::Content));
    Some(changes)
}

/// The drawings with `var()` in an attribute, which no style sheet knows of.
fn drawings_with_variables(doc: &Document) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut inside: Option<NodeId> = None;
    let asks = |n: NodeId| {
        // The long ones are shapes.
        doc.is_element(n) && doc.attrs(n).any(|a| a.value.len() < 4096 && a.value.contains("var("))
    };
    for n in below(doc, doc.root()) {
        if doc.tag(n) == Some(a::SVG) && doc.ancestors(n).all(|up| doc.tag(up) != Some(a::SVG)) {
            inside = Some(n);
        }
        let Some(outer) = inside.filter(|_| doc.namespace(n) == Some(lean_dom::Namespace::Svg)) else { continue };
        if out.last() != Some(&outer) && asks(n) {
            out.push(outer);
        }
    }
    out
}

/// What is known about the document that styles and layout belong to.
#[derive(Default)]
pub(crate) struct Look {
    /// The version of the document that `told` leads to. `None` if nobody
    /// follows it.
    at: Option<u64>,
    /// What happened to the document since it was styled; `None` if that is not
    /// known.
    told: Option<Vec<StyleChange>>,
    /// What the layout does not know yet; `None` if it needs to be made anew.
    behind: Option<Vec<Change>>,
    /// The nodes freed since the document was styled, also when it is not known
    /// what else has happened: others may have their ids by now. `None` if that
    /// is not known either.
    freed: Option<Vec<NodeId>>,
}

/// Styles the whole document. The animations of the styles so far go on if it
/// is known which nodes were `freed` since.
pub(crate) fn style_anew(
    styles: &mut Option<StyleMap>,
    doc: &Document,
    cx: &StyleContext,
    sheets: &SheetSet,
    freed: Option<Vec<NodeId>>,
) {
    match (styles, freed) {
        // Where nothing moves, a new map is faster.
        (Some(styles), Some(freed)) if cx.now.is_some() => {
            styles.forget_freed(freed);
            styles.restyle_all(doc, cx, sheets);
        }
        (styles, _) => *styles = Some(compute_styles_with(doc, cx, sheets)),
    }
}

impl Look {
    /// Notes what script did since the last time. `scoped` knows what happened
    /// to shadow trees. Returns that.
    pub fn gather(&mut self, view: &DomView, scoped: &mut Scoped) -> Vec<StyleChange> {
        let news = scoped.news(view);
        self.gather_records(view);
        if news.is_none() {
            self.told = None;
        }
        let news = news.unwrap_or_default();
        news.iter().for_each(|n| self.tell(n.clone()));
        news
    }

    fn gather_records(&mut self, view: &DomView) {
        let Some(at) = self.at.replace(view.version) else {
            (self.told, self.freed) = (None, None);
            return;
        };
        if at == view.version {
            return;
        }
        let all = view.changes_since(at).map(|all| all.collect::<Vec<_>>());
        self.freed = self.freed.take().zip(all.as_ref()).map(|(mut freed, all)| {
            freed.extend(all.iter().filter_map(|c| match c {
                DomChange::Freed { node } => Some(*node),
                _ => None,
            }));
            freed
        });
        let new = all.and_then(|all| style_changes(view.document, all.into_iter()));
        self.told = match (self.told.take(), new) {
            (Some(mut all), Some(new)) if all.len() + new.len() <= TOO_MANY => {
                all.extend(new);
                Some(all)
            }
            _ => None,
        };
    }

    /// Whether an element is the one whose style is there under its id, to be
    /// asked after [`gather`](Self::gather).
    pub fn knows(&self, node: NodeId) -> bool {
        self.freed.as_ref().is_some_and(|freed| !freed.contains(&node))
    }

    /// Notes a change that script did not make. Before it, [`gather`](Self::gather) has to be called, and after it [`goes_to`](Self::goes_to).
    pub fn tell(&mut self, change: StyleChange) {
        if let Some(told) = &mut self.told {
            told.push(change);
        }
    }

    /// What happened to the document since it was styled, `None` if that is not
    /// known.
    pub fn told(&self) -> Option<&[StyleChange]> {
        self.told.as_deref()
    }

    /// The document has this version after the changes that were told.
    pub fn goes_to(&mut self, version: u64) {
        self.at = self.at.map(|_| version);
    }

    /// Brings styles up to date with the document as last
    /// [gathered](Self::gather). `also` are changes that do not show in the
    /// document: states.
    pub fn restyle(
        &mut self,
        styles: &mut Option<StyleMap>,
        doc: &Document,
        cx: &StyleContext,
        sheets: &SheetSet,
        also: Vec<StyleChange>,
    ) {
        let freed = self.freed.replace(Vec::new());
        if let (Some(styles), Some(mut changes)) = (styles.as_mut(), self.told.replace(Vec::new())) {
            changes.extend(also);
            let result = styles.restyle(doc, cx, sheets, &changes);
            let new = for_layout(doc, styles, &changes, &result, &[]);
            self.add(doc, new);
            return;
        }
        style_anew(styles, doc, cx, sheets, freed);
        self.behind = None;
    }

    /// Notes what the layout does not know yet; `None` if it needs to be made
    /// anew.
    pub fn add(&mut self, doc: &Document, new: Option<Vec<Change>>) {
        self.behind = match (self.behind.take(), new) {
            (Some(mut all), Some(new)) => {
                // Those from before may be about nodes that are gone.
                all.retain(|c| match *c {
                    Change::Style(n, _) | Change::Inserted(n) | Change::Content(n) => is_connected(doc, n),
                    Change::Removed { parent, .. } => is_connected(doc, parent),
                    _ => true,
                });
                all.extend(new);
                let moves = |c: &&Change| !matches!(c, Change::Style(_, d) if *d < Damage::Relayout);
                let many = all.len() > TOO_MANY && all.iter().filter(moves).count() > TOO_MANY;
                Some(all).filter(|_| !many)
            }
            _ => None,
        };
    }

    /// Whether the document is followed.
    pub fn is_kept(&self) -> bool {
        self.at.is_some()
    }

    /// Takes the changes the layout has to be told, as it will be up to date
    /// next.
    pub fn for_layout(&mut self) -> Option<Vec<Change>> {
        self.behind.replace(Vec::new())
    }

    /// What [`for_layout`](Self::for_layout) would give.
    pub fn behind(&self) -> Option<&[Change]> {
        self.behind.as_deref()
    }

    /// Tells the layout that an element has another picture.
    pub fn arrived(&mut self, node: NodeId) {
        if let Some(behind) = &mut self.behind {
            behind.push(Change::Content(node));
        }
    }

    /// Has the layout made anew next time.
    pub fn relayout(&mut self) {
        self.behind = None;
    }

    /// Styles and layout were brought up to date with this version of the
    /// document by someone else.
    pub fn note(&mut self, version: u64) {
        *self = Look { at: Some(version), told: Some(Vec::new()), behind: Some(Vec::new()), freed: Some(Vec::new()) };
    }

    /// It is not known what has happened besides what was freed.
    pub fn lose(&mut self) {
        self.told = None;
    }

    /// The styles were changed by someone else.
    pub fn forget(&mut self) {
        *self = Look::default();
    }

    /// Bytes held.
    pub fn memory_usage(&self) -> usize {
        let told = self.told.as_ref().map_or(0, |t| t.capacity() * size_of::<StyleChange>());
        let freed = self.freed.as_ref().map_or(0, |f| f.capacity() * size_of::<NodeId>());
        told + freed + self.behind.as_ref().map_or(0, |b| b.capacity() * size_of::<Change>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_js::{JsConfig, JsHost, JsRuntime, LogLevel, TrustedTypes};
    use lean_layout::{layout_document, LayoutResult, NoImages, Size};
    use lean_paint::FontContext;
    use lean_style::{collect_sheets, Adopted, LoadedCss, ScopedSheets};
    use crate::shadow::Sheets;
    use std::cell::RefCell;
    use std::rc::Rc;

    const PAGE: &str = "<style>
        .a{color:red;padding:3px} .b{display:flex} .c>i{font-weight:700;margin:4px} #x~p{height:30px}
        li:nth-child(2n){height:9px} .a .b{width:50%} [title]{border:2px solid} p:empty{height:5px}
        .box{container-type:inline-size;width:300px} .c .box{width:120px} @container (max-width:200px){.a{height:44px}}
        .d{display:none} .e{float:left;width:40px} p+p{margin-top:7px} .f{position:absolute;top:3px}
        li:last-child{padding-left:5px} i:first-child{padding-top:2px}
        </style><main id=m><p class=a>one</p><p>two <i>three</i></p><ul><li>1<li>2<li>3</ul><div class=box><p>q</p></div></main>";

    /// Changes at random, through everything that script has for it; now and
    /// then it asks for a style or a size.
    const SCRIPT: &str = r"(seed => {
        let state = BigInt(seed);
        const roll = n => {
            state = (state * 6364136223846793005n + 1442695040888963407n) & 0xffffffffffffffffn;
            return Number(state >> 33n) % Math.max(n, 1);
        };
        const root = document.querySelector('main');
        const roots = [], sheet = new CSSStyleSheet();
        // Those in shadow trees too.
        const all = () => [root, ...roots].flatMap(r => [...r.querySelectorAll('*')]);
        const element = () => { const e = [root, ...all()]; return e[roll(e.length)]; };
        const any = () => { const e = element(); return e.childNodes[roll(e.childNodes.length)] ?? e; };
        const kept = [];
        const make = () => {
            const e = document.createElement(['p', 'div', 'i', 'li', 'span'][roll(5)]);
            e.append('new');
            return e;
        };
        const change = () => {
            switch (roll(17)) {
                case 0: case 1: element().className = ['a', 'b', 'c', 'd', 'e', 'f', 'box', 'a b', 'c box', ''][roll(10)]; break;
                case 2: {
                    const [e, name] = [element(), ['id', 'title', 'style'][roll(3)]];
                    if (e === root) break;
                    if (roll(2)) e.removeAttribute(name); else e.setAttribute(name, name === 'style' ? 'height:21px' : 'x');
                    break;
                }
                case 3: { const n = any(); if (n !== root) { n.remove(); if (roll(2)) kept.push(n); } break; }
                case 4: { const [n, to] = [any(), element()]; if (n !== root && !n.contains(to)) to.insertBefore(n, to.childNodes[roll(3)] ?? null); break; }
                case 5: { const n = any(); if (n.nodeType === 3) n.data = ['', 'x', 'some longer words here'][roll(3)]; break; }
                case 6: { const e = element(); if (e !== root) e.innerHTML = '<p class=a>in <i>it</i></p><p>two</p>'; break; }
                case 7: { const f = document.createDocumentFragment(); f.append(make(), 'text', make()); element().append(f); break; }
                case 8: { const e = kept.pop(); if (e) element().prepend(e); break; }
                // Built up in the document, and changed while out of it.
                case 9: { const e = make(); element().append(e); e.append(make()); e.className = 'c'; e.firstChild.remove(); break; }
                case 10: { const e = kept[0]; if (e?.nodeType === 1) { e.append(make()); e.className = 'a'; e.firstChild?.remove(); } break; }
                case 11: { const e = element(); if (e !== root) e.replaceWith(make()); break; }
                case 12: {
                    const e = element();
                    if (e === root || e.shadowRoot || !['DIV', 'P', 'SECTION', 'SPAN'].includes(e.tagName)) break;
                    const r = e.attachShadow({ mode: 'open' });
                    r.innerHTML = '<style>:host{padding:3px} :host(.a){margin:2px} ::slotted(.b){height:9px} p{color:red;width:70px}</style><p class=a><slot></slot></p><slot name=x>else <b>this</b></slot>';
                    roots.push(r);
                    break;
                }
                case 13: { const e = element(); if (e !== root) e.slot = ['', 'x', 'y'][roll(3)]; break; }
                case 14: {
                    const r = roots[roll(roots.length)];
                    if (!r) break;
                    if (roll(2)) r.append(make());
                    else (r.querySelector('slot') ?? r.lastChild)?.remove();
                    break;
                }
                case 15: {
                    const r = roots[roll(roots.length)];
                    if (!r) break;
                    if (roll(2)) r.adoptedStyleSheets = roll(2) ? [sheet] : [];
                    else sheet.replaceSync(`p{height:${roll(30)}px}`);
                    break;
                }
                default: element().appendChild(make());
            }
        };
        for (let step = 0; step < 40; step++) {
            if (roll(3)) root.offsetWidth; else getComputedStyle(root).color;
            // A host cannot be moved into its own tree.
            for (let i = roll(5); i >= 0; i--) try { change(); } catch (e) { if (e.name !== 'HierarchyRequestError') throw e; }
        }
    })";

    /// A style without the number of its container, which has no meaning.
    fn plain(styles: &StyleMap, node: NodeId) -> Option<String> {
        let text = format!("{:?}", styles.get(node)?);
        let (a, b) = text.split_once(", container: ")?;
        Some(format!("{a}{}", b.trim_start_matches(|c: char| c.is_ascii_digit())))
    }

    /// Follows the document like the hosts of the shell, and starts over each
    /// time to compare.
    struct Check {
        look: Look,
        scoped: Scoped,
        /// Shadow trees and changed slots that were told.
        news: Rc<RefCell<(usize, usize)>>,
        styles: Option<StyleMap>,
        layout: Option<LayoutResult>,
        fonts: FontContext,
        seed: usize,
        /// Questions, and those that were answered by an update.
        counts: Rc<RefCell<(usize, usize)>>,
        /// A panic would not get through the engine.
        wrong: Rc<RefCell<Vec<String>>>,
    }

    impl Check {
        fn check(&mut self, view: &DomView, with_layout: bool) {
            let (doc, fonts) = (view.document, &self.fonts);
            let size = Size::new(500.0, 400.0);
            let cx = StyleContext::new(500.0, 400.0);
            let sheets = collect_sheets(doc, &cx);
            let news = self.look.gather(view, &mut self.scoped);
            for n in &news {
                let mut count = self.news.borrow_mut();
                count.0 += usize::from(matches!(n, StyleChange::ShadowAttached { .. }));
                count.1 += usize::from(matches!(n, StyleChange::SlotChanged { .. }));
            }
            let texts = |root: NodeId, f: &mut dyn FnMut(u32, &str)| view.adopted_sheets(root).for_each(|(n, t)| f(n, t));
            let adopted = Adopted { version: view.adopted_version(), sheets: &texts };
            let none = |_: &str| -> Option<LoadedCss> { None };
            self.scoped.follow(doc, &cx, &none, self.look.told(), Some(&adopted));
            let defined = |n: NodeId| view.is_defined(n);
            let mut anew = ScopedSheets::new();
            anew.collect(doc, &cx, Some(&adopted));
            let bare = cx;
            let cx = Sheets { document: &sheets, scoped: &self.scoped.sheets, defined: &defined }.dress(&bare, None);
            let fresh_cx = Sheets { document: &sheets, scoped: &anew, defined: &defined }.dress(&bare, None);
            let settle = |styles: &mut StyleMap, layout: &mut LayoutResult| {
                lean_layout::settle_containers(
                    layout,
                    styles,
                    fonts,
                    |s, sizes| s.resize_containers(doc, &cx, &sheets, sizes),
                    |l, s, c| {
                        l.update(doc, s, fonts, &NoImages, c);
                    },
                );
            };
            let mut counts = self.counts.borrow_mut();
            counts.0 += 1;
            counts.1 += usize::from(self.look.told.is_some());
            self.look.restyle(&mut self.styles, doc, &cx, &sheets, Vec::new());
            let map = self.styles.as_mut().unwrap();
            if !with_layout && !map.has_containers() {
                return;
            }
            match (self.look.for_layout(), &mut self.layout) {
                (Some(changes), Some(l)) => {
                    l.update(doc, map, fonts, &NoImages, &changes);
                }
                (_, l) => *l = Some(layout_document(doc, map, fonts, &NoImages, size)),
            }
            let l = self.layout.as_mut().unwrap();
            settle(map, l);
            let mut new = compute_styles_with(doc, &fresh_cx, &sheets);
            let mut page = layout_document(doc, &new, fonts, &NoImages, size);
            settle(&mut new, &mut page);
            for n in below(doc, doc.root()).filter(|&n| doc.is_element(n)) {
                let at = format!("{:?} {n:?}, seed {}, question {}", doc.tag_name(n), self.seed, counts.0);
                let mut wrong = self.wrong.borrow_mut();
                if plain(map, n) != plain(&new, n) {
                    wrong.push(format!("style of {at}"));
                }
                let (a, b) = (l.node_rect(n), page.node_rect(n));
                let near = match (a, b) {
                    (Some(a), Some(b)) => [a.x - b.x, a.y - b.y, a.width - b.width, a.height - b.height]
                        .iter()
                        .all(|v| v.abs() < 0.02),
                    (a, b) => a.is_none() && b.is_none(),
                };
                if !near {
                    wrong.push(format!("{a:?} is not {b:?}: {at}"));
                }
            }
        }
    }

    impl JsHost for Check {
        fn trusted_types(&mut self) -> TrustedTypes {
            TrustedTypes::Free
        }

        fn allows_trusted_policy(&mut self, _: &str, _: bool) -> bool {
            true
        }

        fn trusted_types_violated(&mut self, _: &str, _: &str) {}

        fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<TrustedTypes> {
            None
        }

        fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}

        fn worker_allows_policy(&mut self, _: u32, _: &str, _: bool) -> bool {
            false
        }

        fn log(&mut self, _: LogLevel, _: &str) {}

        fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
            self.check(view, true);
            let r = self.layout.as_ref()?.node_rect(node)?;
            Some([r.x, r.y, r.width, r.height].map(f64::from))
        }
        fn computed_style(&mut self, view: &DomView, _: NodeId, _: &str) -> Option<String> {
            self.check(view, false);
            Some(String::new())
        }
    }

    #[test]
    fn following_equals_starting_over() {
        let (counts, wrong) = (Rc::new(RefCell::new((0, 0))), Rc::new(RefCell::new(Vec::new())));
        let news = Rc::new(RefCell::new((0, 0)));
        // More on request.
        let runs = std::env::var("LEANIUM_RUNS").ok().and_then(|n| n.parse().ok()).unwrap_or(60);
        for seed in 0..runs {
            let doc = lean_dom::parse_html(PAGE.as_bytes(), None);
            let host = Check {
                look: Look::default(),
                scoped: Scoped::default(),
                news: news.clone(),
                styles: None,
                layout: None,
                fonts: FontContext::new(),
                seed,
                counts: counts.clone(),
                wrong: wrong.clone(),
            };
            let mut js = JsRuntime::new(JsConfig::default(), Box::new(host), doc, "https://a.test/").unwrap();
            js.eval(&format!("({SCRIPT})({})", seed * 7919 + 1), "test").unwrap();
            assert!(wrong.borrow().is_empty(), "{:#?}", wrong.borrow());
        }
        let (all, followed) = *counts.borrow();
        assert!(all >= runs * 30 && followed >= all - runs, "{followed} of {all}");
        let (trees, slots) = *news.borrow();
        assert!(trees > runs && slots > runs / 2, "{trees} shadow trees, {slots} slots");
    }
}
