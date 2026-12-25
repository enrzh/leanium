//! How long `usvg` needs to match the style sheets inside of an SVG document.
//!
//! It tries every selector at every element, and `a b c` with all ancestors
//! for `b`, and for each of them with all ancestors for `a`. So a file of 1 KB
//! can keep it busy for years: `x g g g g g g g g g g` and deep groups.

use crate::svg_work::required_name;
use std::borrow::Cow;
use std::collections::HashMap;
use usvg::roxmltree::{Document, Node};

/// Comparisons allowed, some seconds. A thousand rules for 100,000 elements
/// are a fifth of that.
pub(crate) const MAX_STEPS: u64 = 1 << 29;

/// Whether no comment of the document is in the middle of a selector or a
/// declaration of a style sheet. `usvg` joins the texts around it, while the
/// parts of this crate look at each one, and would miss what it tears apart.
pub(crate) fn sheets_are_whole(doc: &Document) -> bool {
    let is_style = |n: &Node| n.tag_name().name() == "style";
    doc.descendants().filter(is_style).all(|sheet| {
        let texts = sheet.children().filter(Node::is_text);
        let texts = texts.filter_map(|t| t.text()).map(str::trim_ascii_end);
        let texts: Vec<&str> = texts.filter(|t| !t.is_empty()).collect();
        let before = texts.split_last().map_or(&[][..], |(_, before)| before);
        before.iter().all(|t| t.ends_with(['}', '{', ';']))
    })
}

/// An upper bound for the comparisons of selectors with elements. `times` is
/// how often each element is read.
pub(crate) fn steps(elements: &[Node], times: impl Fn(usize) -> u64) -> u64 {
    let is_style = |e: &&Node| e.tag_name().name() == "style";
    let mut sheets = elements.iter().filter(is_style).peekable();
    if sheets.peek().is_none() {
        return 0;
    }
    let mut rules = Rules {
        deepest: depth(elements),
        ..Rules::default()
    };
    let mut count = 0u64;
    for sheet in sheets {
        count += 1;
        for text in sheet.children().filter_map(|c| c.text()) {
            rules.read(text);
        }
    }
    // All rules are sorted again after each sheet.
    let mut sum = count.saturating_mul(rules.selectors).saturating_mul(16);
    sum = sum.saturating_add(rules.copies.saturating_mul(4));
    for (i, e) in elements.iter().enumerate() {
        let class = e.attribute("class").unwrap_or_default();
        let names = class.split_ascii_whitespace();
        let names = names
            .chain(e.attribute("id"))
            .chain(["", e.tag_name().name()]);
        let found = names.filter_map(|n| rules.named.get(n));
        let one = found.fold(rules.selectors, |sum, n| sum.saturating_add(*n));
        // To look for an attribute, or a class.
        let look = 1 + e.attributes().count() as u64 / 8 + class.len() as u64 / 32;
        sum = sum.saturating_add(one.saturating_mul(look).saturating_mul(times(i)));
    }
    sum
}

/// How deep the deepest element is.
fn depth(elements: &[Node]) -> u64 {
    let id = |n: &Node| n.id().get_usize();
    // Parents come first.
    let mut depths = vec![0u64; elements.last().map_or(0, |e| id(e) + 1)];
    for e in elements {
        let parent = e.parent().and_then(|p| depths.get(id(&p)));
        depths[id(e)] = parent.map_or(0, |d| d + 1);
    }
    depths.into_iter().max().unwrap_or(0)
}

#[derive(Default)]
struct Rules {
    selectors: u64,
    /// Declarations; each selector of a list gets its own.
    copies: u64,
    /// The steps for an element with a class, id or tag. The empty name is
    /// for all.
    named: HashMap<String, u64>,
    /// Of the document, in elements.
    deepest: u64,
}

impl Rules {
    fn read(&mut self, text: &str) {
        // Spaces since the last rule, if a brace was not the end of one.
        let mut open = 0;
        for part in text.split('}') {
            let declarations = part.matches(';').count() as u64 + 1;
            let Some((head, _)) = part.rsplit_once('{') else {
                if !part.trim_ascii().is_empty() {
                    open += 1 + spaces(part);
                    self.add("", declarations);
                }
                continue;
            };
            let clean = without_comments(head);
            if open > 0 || clean.contains(['"', '\'']) || clean.contains("/*") {
                // A comma or a brace may be part of a text, so this could be
                // one long selector, for whatever element.
                self.selector("", spaces(head) + open, head.len(), declarations);
                open = 0;
                continue;
            }
            // Those in a rule like `@media`, which `usvg` skips.
            let list = clean.rsplit('{').next().unwrap_or_default();
            for selector in list.split(',') {
                let name = required_name(selector).unwrap_or_default();
                self.selector(name, spaces(selector), selector.len(), declarations);
            }
        }
    }

    fn selector(&mut self, name: &str, spaces: u64, len: usize, declarations: u64) {
        self.selectors += 1;
        self.copies = self.copies.saturating_add(declarations);
        // Each part can have many conditions.
        let tries = ways(self.deepest, spaces).saturating_mul(1 + len as u64 / 32);
        self.add(name, tries.saturating_add(declarations * 2));
    }

    fn add(&mut self, name: &str, steps: u64) {
        let sum = self.named.entry(name.to_owned()).or_default();
        *sum = sum.saturating_add(steps);
    }
}

/// How many spaces in a selector mean "somewhere inside of".
fn spaces(selector: &str) -> u64 {
    let mut count = 0;
    let mut joined = true;
    for word in selector.split_ascii_whitespace() {
        count += u64::from(!joined && !word.starts_with(['>', '+']));
        joined = word.ends_with(['>', '+', ',']);
    }
    count
}

fn without_comments(text: &str) -> Cow<'_, str> {
    if !text.contains("/*") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, comment)) = rest.split_once("/*") {
        let Some((_, after)) = comment.split_once("*/") else {
            break;
        };
        out.push_str(before);
        out.push(' ');
        rest = after;
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// In how many ways up to `names` elements can be chosen from `deepest` ones
/// inside of each other.
fn ways(deepest: u64, names: u64) -> u64 {
    let (mut sum, mut some) = (1u64, 1u64);
    for i in 0..names.min(deepest) {
        // Exact, as each product of `i + 1` neighbours has that divisor.
        let Some(product) = some.checked_mul(deepest - i) else {
            return u64::MAX;
        };
        some = product / (i + 1);
        sum = sum.saturating_add(some);
        if sum > MAX_STEPS {
            return u64::MAX;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(css: &str, body: &str) -> u64 {
        let text =
            format!("<svg xmlns='http://www.w3.org/2000/svg'><style>{css}</style>{body}</svg>");
        let doc = Document::parse(&text).unwrap();
        let elements: Vec<Node> = doc.descendants().filter(Node::is_element).collect();
        steps(&elements, |_| 1)
    }

    fn deep(levels: usize) -> String {
        "<g>".repeat(levels) + "<rect class='a b' id='c'/>" + &"</g>".repeat(levels)
    }

    #[test]
    fn comments_that_tear_a_rule_are_found() {
        let whole = |css: &str| {
            let text = format!("<svg><style>{css}</style><g/></svg>");
            sheets_are_whole(&Document::parse(&text).unwrap())
        };
        for fine in [
            "",
            "a{}",
            "<!-- a -->a{}<!-- b --> b{x:y;<!-- c -->z:0}",
            " <![CDATA[a{}]]> ",
        ] {
            assert!(whole(fine), "{fine}");
        }
        for torn in [
            "a{mask:url(#m<!-- -->1)}",
            ".<!-- -->a{x:y}",
            "x g<!-- --> g{x:y}",
        ] {
            assert!(!whole(torn), "{torn}");
        }
    }

    #[test]
    fn ways_to_choose() {
        assert_eq!(ways(5, 0), 1);
        assert_eq!(ways(5, 1), 6);
        assert_eq!(ways(5, 2), 16);
        assert_eq!(ways(5, 9), 32);
        assert_eq!(ways(100, 12), u64::MAX);
        assert_eq!(spaces(" a  b > c+ d\n+e f "), 2);
        assert_eq!(without_comments("a/* b */c/*d"), "a c/*d");
    }

    /// Each of these would never have ended.
    #[test]
    fn selectors_that_try_all_ways_are_found() {
        let many = " g".repeat(12);
        for css in [
            format!("x{many}{{fill:red}}"),
            format!("a, x{many} .b:first-child{{fill:red}}"),
            format!("x{many} #c{{fill:red}} a{{}}"),
            format!("x{many} [class]{{fill:red}}"),
            format!("x{many}[z='}}']{{fill:red}}"),
            format!("x{many}[z='{{']{{fill:red}}"),
            format!("x{many}[z=','] rect{{fill:red}}"),
            format!("x[z='}}']{many}[z='}}']{many}[z='}}'] g{{fill:red}}"),
            format!("/* a */ x{many}/* b }} */{{fill:red}}"),
        ] {
            assert!(count(&css, &deep(100)) > MAX_STEPS, "{css}");
            // That does not matter without the depth.
            assert!(count(&css, &deep(5)) < 200_000, "{css}");
        }
    }

    #[test]
    fn usual_style_sheets_have_room() {
        let rules: String = (0..500).map(|i| format!("/* A map, by and for many people of all kinds and places */\n#layer .c{i} > path, .d{i} text {{ fill: #abc; stroke-width: 2 }}\n")).collect();
        let body: String = (0..20_000)
            .map(|i| format!("<path class='c{}'/>", i % 500))
            .collect();
        let body = format!("<g id='layer'><g><g>{body}</g></g></g>");
        assert!(count(&rules, &body) < MAX_STEPS / 2);
        // Elements that no rule is for, however deep.
        assert!(count(&format!("x{} .q{{fill:red}}", " g".repeat(12)), &deep(100)) < 1000);
        // A sheet for each element.
        let sheets = "<style>a{fill:red}</style>".repeat(10_000);
        assert!(count("", &sheets) > MAX_STEPS);
        assert_eq!(steps(&[], |_| 1), 0);
    }
}
