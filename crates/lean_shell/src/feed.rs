//! The parser of a document that is still arriving, with the text it has not
//! read yet. Lives next to the script engine, as `document.write` feeds the
//! same parser.
//!
//! The document itself is elsewhere, where scripts, styles and layout find it;
//! the parser borrows it for each step.

use std::mem::swap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{atoms as a, Document, HtmlParser, NodeId, ParseLimits, ParseOptions, ParseReport, Progress};
use lean_js::{script_kind, ScriptKind, WriteOutcome};

use crate::scan::Cutter;
use crate::security::PageSecurity;
use crate::shadow::SHADOW_RENDERING;

/// Text goes to the parser in pieces of about this size.
const PIECE: usize = 64 << 10;

/// Where a step of the parser ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// This `<script>` is complete. It has to be dealt with before the next step.
    Script(NodeId),
    /// More text has to arrive.
    Hungry,
    /// The time is up.
    Time,
    /// Everything is read: call [`Feed::finish`].
    End,
}

/// What the steps have changed, for who has nobody else to tell.
#[derive(Debug, Default)]
pub(crate) struct Edits {
    /// Outermost new nodes and their parents.
    pub inserted: Vec<(NodeId, NodeId)>,
    /// Text that has grown.
    pub text: Vec<NodeId>,
    /// Something else happened: elements were moved or got attributes.
    pub other: bool,
}

pub(crate) struct Feed {
    parser: HtmlParser,
    /// Decoded text; what is before `at` was given to the parser.
    text: String,
    at: usize,
    /// How much was removed from the front of `text`.
    gone: usize,
    cutter: Cutter,
    /// All text is here.
    complete: bool,
    /// What `document.write` has put before `text` and the parser has not read,
    /// the last piece first, with how much of it was read.
    written: Vec<(String, usize)>,
    /// For the running script and those that wrote it: how many pieces of
    /// `written` come after what it writes.
    places: Vec<usize>,
    /// A script that was written holds up the parser.
    held: bool,
    /// Written scripts that the driver has to run or fetch.
    pub scripts: Vec<NodeId>,
    /// Nodes that nobody has looked at yet.
    news: Vec<NodeId>,
    /// A `<style>` that was open at the end of a step.
    open: Option<NodeId>,
    /// Script may create nodes too.
    pub scripted: bool,
    pub edits: Edits,
    /// Time spent parsing.
    pub time: Duration,
}

/// What a document is like before the parser goes on.
struct Before {
    capacity: usize,
    vacant: Vec<NodeId>,
    /// The nodes on the way to the last one, with parent and attributes.
    path: Vec<(NodeId, Option<NodeId>, usize)>,
    /// Those of them that are texts, with their lengths.
    texts: Vec<(NodeId, usize)>,
}

impl Before {
    fn new(doc: &Document, scripted: bool) -> Before {
        let capacity = doc.node_capacity();
        // The parser frees nothing, so there are gaps only if script has.
        let gaps = scripted && doc.node_count() + 1 != capacity;
        let ids = (0..if gaps { capacity } else { 0 }).filter_map(NodeId::from_index);
        let vacant = ids.filter(|n| !doc.is_alive(*n)).collect();
        let path = if scripted { Vec::new() } else { way(doc).map(|n| (n, doc.parent(n), doc.attrs(n).len())).collect() };
        let texts = path.iter().filter_map(|p: &(NodeId, _, _)| Some((p.0, doc.text(p.0)?.len()))).collect();
        Before { capacity, vacant, path, texts }
    }
}

/// The nodes on the way from the root to the last node, and to the last ones of
/// shadow trees on it.
fn way(doc: &Document) -> impl Iterator<Item = NodeId> + '_ {
    let mut next = vec![doc.root()];
    std::iter::from_fn(move || {
        let node = next.pop()?;
        next.extend(doc.shadow_root(node).filter(|_| SHADOW_RENDERING));
        next.extend(doc.last_child(node));
        Some(node)
    })
}

impl Feed {
    /// A parser, and the document it works on.
    pub fn new(scripting: bool) -> (Feed, Document) {
        let most = lean_js::JsLimits::default().nodes_per_task;
        let limits = ParseLimits { max_nodes: most, ..ParseLimits::default() };
        let mut parser = HtmlParser::new(&ParseOptions { encoding_hint: None, scripting }, &limits);
        parser.pause_at_scripts(scripting);
        parser.allow_shadow_roots(true);
        // All input is inserted as text from here on.
        parser.close();
        parser.run(None);
        let document = std::mem::take(parser.document_mut());
        let feed = Feed {
            parser,
            text: String::new(),
            at: 0,
            gone: 0,
            cutter: Cutter::default(),
            complete: false,
            written: Vec::new(),
            places: Vec::new(),
            held: false,
            scripts: Vec::new(),
            news: Vec::new(),
            open: None,
            scripted: false,
            edits: Edits::default(),
            time: Duration::ZERO,
        };
        (feed, document)
    }

    /// Has the caller add text. `complete` says that no more will come.
    pub fn append<R>(&mut self, complete: bool, add: impl FnOnce(&mut String) -> R) -> R {
        if self.at > PIECE || self.at == self.text.len() {
            self.text.drain(..self.at);
            self.cutter.shift(self.at);
            self.gone += self.at;
            self.at = 0;
        }
        let result = add(&mut self.text);
        self.complete |= complete;
        result
    }

    /// The text from `from` on, counted from the start of the document, that
    /// the parser has not read; and where it begins and ends.
    pub fn ahead(&self, from: usize) -> (usize, &str) {
        let from = from.max(self.gone + self.at);
        (from, self.text.get(from - self.gone..).unwrap_or(""))
    }

    /// Whether a `<style>` is only partly read.
    pub fn in_style(&self) -> bool {
        self.open.is_some() && self.cutter.style().is_some_and(|start| start < self.at)
    }

    pub fn take_news(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.news)
    }

    /// Goes on parsing.
    pub fn run(&mut self, doc: &mut Document, security: &mut Arc<PageSecurity>, until: Option<Instant>) -> Stop {
        self.held = false;
        self.step(doc, security, |feed| loop {
            match feed.parser.run(until) {
                Progress::Script(node) => return Stop::Script(node),
                Progress::Yielded => return Stop::Time,
                // A limit: what is parsed is shown.
                Progress::Stopped(_) => {
                    feed.complete = true;
                    return Stop::End;
                }
                Progress::NeedInput => {}
            }
            if feed.insert_written(0) {
                continue;
            }
            let Some(end) = feed.cutter.cut(feed.text.as_bytes(), feed.at, feed.complete) else {
                return if feed.complete { Stop::End } else { Stop::Hungry };
            };
            let mut end = end.min(feed.at + PIECE);
            while !feed.text.is_char_boundary(end) {
                end += 1;
            }
            feed.parser.insert(&feed.text[feed.at..end]);
            feed.at = end;
        })
    }

    /// Whether a script runs that the parser waits for. Only such a script can
    /// write.
    pub fn let_write(&mut self, on: bool) {
        self.places.clear();
        if on {
            self.held = false;
            self.places.push(self.written.len());
        }
    }

    /// Gives the parser the next piece of what was written, up to the end of a
    /// script. `false` if only `rest` pieces are left, which stay.
    fn insert_written(&mut self, rest: usize) -> bool {
        if self.written.len() <= rest {
            return false;
        }
        let Some((text, at)) = self.written.last_mut() else { return false };
        let left = &text.as_bytes()[*at..];
        // An end tag may have begun in the piece before.
        let close = |from: usize| left[from..].iter().position(|b| *b == b'>').map(|i| from + i + 1);
        let first = close(0).unwrap_or(left.len());
        let is_end = |w: &[u8]| w.eq_ignore_ascii_case(b"</script");
        let length = match *at {
            0 => first,
            _ => left.windows(8).position(is_end).and_then(close).unwrap_or(left.len()),
        };
        self.parser.insert(&text[*at..*at + length]);
        *at += length;
        if *at == text.len() {
            self.written.pop();
        }
        true
    }

    /// `document.write`. After [`WriteOutcome::Script`] the call that follows
    /// that script has no markup.
    pub fn write(&mut self, doc: &mut Document, security: &mut Arc<PageSecurity>, markup: &str) -> WriteOutcome {
        if markup.is_empty() && self.places.len() > 1 {
            self.places.pop();
        }
        let Some(&place) = self.places.last() else { return WriteOutcome::Unhandled };
        if !markup.is_empty() {
            self.written.insert(place.min(self.written.len()), (markup.to_owned(), 0));
        }
        if self.held {
            return WriteOutcome::Parsed;
        }
        let mut found = None;
        self.step(doc, security, |feed| loop {
            let Progress::Script(node) = feed.parser.run(None) else {
                if feed.insert_written(place) {
                    continue;
                }
                break;
            };
            {
                let doc = &*feed.parser.document();
                let has = |name| doc.attr(node, name).is_some();
                let classic = script_kind(doc, node) == ScriptKind::Classic;
                if classic && !has(a::SRC) && !has(a::NOMODULE) {
                    found = Some(node);
                    feed.places.push(feed.written.len());
                    break;
                }
                feed.scripts.push(node);
                if classic && !has(a::NOMODULE) && !has(a::DEFER) && !has(a::ASYNC) {
                    feed.held = true;
                    break;
                }
            }
        });
        found.map_or(WriteOutcome::Parsed, WriteOutcome::Script)
    }

    /// Ends the parse.
    pub fn finish(mut self: Box<Self>, doc: &mut Document, security: &mut Arc<PageSecurity>) -> (ParseReport, Vec<NodeId>, Edits) {
        let before = Before::new(doc, self.scripted);
        swap(self.parser.document_mut(), doc);
        *doc = self.parser.finish();
        let mut tail = Tail { news: self.news, open: self.open, edits: self.edits, scripted: self.scripted };
        tail.look(doc, security, before);
        (doc.parse_report(), tail.news, tail.edits)
    }

    fn step<R>(&mut self, doc: &mut Document, security: &mut Arc<PageSecurity>, f: impl FnOnce(&mut Feed) -> R) -> R {
        let t = Instant::now();
        let before = Before::new(doc, self.scripted);
        swap(self.parser.document_mut(), doc);
        let result = f(self);
        swap(self.parser.document_mut(), doc);
        let mut tail = Tail {
            news: std::mem::take(&mut self.news),
            open: self.open.take(),
            edits: std::mem::take(&mut self.edits),
            scripted: self.scripted,
        };
        tail.look(doc, security, before);
        (self.news, self.open, self.edits) = (tail.news, tail.open, tail.edits);
        self.time += t.elapsed();
        result
    }
}

/// The part of a [`Feed`] that notes what the parser did.
struct Tail {
    news: Vec<NodeId>,
    open: Option<NodeId>,
    edits: Edits,
    scripted: bool,
}

impl Tail {
    /// Finds the new nodes, and takes out of them what the policies forbid.
    fn look(&mut self, doc: &mut Document, security: &mut Arc<PageSecurity>, before: Before) {
        let mut new: Vec<NodeId> = self.open.take().into_iter().collect();
        let again = new.len();
        new.extend(before.vacant.iter().copied().filter(|n| doc.is_alive(*n)));
        new.extend((before.capacity..doc.node_capacity()).filter_map(NodeId::from_index).filter(|n| doc.is_alive(*n)));

        let grown = if new.iter().any(|n| doc.tag(*n) == Some(a::META)) { security.with_meta(doc) } else { None };
        if let Some(grown) = grown {
            // The new policies count for what is there already.
            grown.sanitize(doc);
            *security = Arc::new(grown);
        } else {
            // Another `<html>` or `<body>` tag adds attributes to the element.
            let html = doc.document_element();
            let body = html.and_then(|h| doc.children(h).find(|c| doc.tag(*c) == Some(a::BODY)));
            security.sanitize_nodes(doc, new.iter().copied().chain(html).chain(body));
        }

        if !self.scripted {
            self.edits_of(doc, &before, &new[again..]);
        }
        self.open = way(doc).find(|n| doc.tag(*n) == Some(a::STYLE));
        self.news.extend(new);
    }

    /// Notes what has to be styled and laid out again.
    fn edits_of(&mut self, doc: &Document, before: &Before, new: &[NodeId]) {
        let is_new = |n: NodeId| n.index() >= before.capacity;
        for (node, parent, attributes) in &before.path {
            self.edits.other |= doc.parent(*node) != *parent || doc.attrs(*node).len() != *attributes;
        }
        let grown = before.texts.iter().filter(|(n, length)| doc.text(*n).is_some_and(|t| t.len() != *length));
        self.edits.text.extend(grown.map(|t| t.0));
        for n in new {
            // Elements that were not closed properly take their content along.
            self.edits.other |= doc.children(*n).any(|c| !is_new(c));
            if let Some(parent) = doc.parent(*n).filter(|p| !is_new(*p)) {
                self.edits.inserted.push((parent, *n));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_style::Url;

    /// Parses in pieces and returns the document with all edits applied to a
    /// set of known nodes.
    fn parse(html: &str, size: usize, scripting: bool) -> Document {
        let mut security = Arc::new(PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &[], None));
        let (mut feed, mut doc) = Feed::new(scripting);
        let mut seen = std::collections::HashSet::new();
        for piece in html.as_bytes().chunks(size) {
            feed.append(false, |t| t.push_str(std::str::from_utf8(piece).unwrap()));
            while let Stop::Script(_) = feed.run(&mut doc, &mut security, None) {}
            for n in feed.take_news() {
                seen.insert(n);
            }
        }
        feed.append(true, |_| ());
        while feed.run(&mut doc, &mut security, None) != Stop::End {}
        let (report, news, _) = Box::new(feed).finish(&mut doc, &mut security);
        seen.extend(news);
        assert_eq!(report.stopped, None);
        for n in doc.descendants(doc.root()) {
            assert!(seen.contains(&n), "{:?}", doc.tag_name(n));
        }
        doc
    }

    #[test]
    fn pieces_make_the_same_document() {
        let pages = [
            "", "x", "<title>a</title>b", "<!doctype html><html lang=en><head><style>p{}</style><script>var s = '<style>';</script><body a=1><p>x<b>y</p>z</b><body b=2><table>q<tr><td>1</table>end &am",
            "<p>1<b><i>2</b>3</i><!-- <script> --><textarea><style></textarea><noscript><p>n</noscript><template><li></template>last<style>x{",
            "<script src=a></script><scr", "<frameset><frame></frameset>", "<svg><style>a</style><script/></svg><a>1<a>2<div><a>3</div>",
        ];
        for html in pages {
            for scripting in [false, true] {
                let options = ParseOptions { encoding_hint: Some("utf-8"), scripting };
                let want = lean_dom::parse_html_with(html.as_bytes(), &options);
                for size in [1, 3, 10, 1000] {
                    let got = parse(html, size, scripting);
                    assert_eq!(lean_dom::serialize(&got, got.root()), lean_dom::serialize(&want, want.root()), "{html} {size}");
                    assert_eq!(got.quirks_mode(), want.quirks_mode());
                }
            }
        }
    }

    #[test]
    fn policies_count_from_where_they_stand_and_backwards() {
        let html = "<p style=color:red onclick=x>a<style>p{}</style>";
        let page = format!("<head><style>a{{}}</style><meta http-equiv=content-security-policy content=\"default-src 'none'\"></head>{html}");
        for size in [1, 7, 1000] {
            let doc = parse(&page, size, true);
            let text = lean_dom::serialize(&doc, doc.root());
            assert!(!text.contains("color") && !text.contains("onclick") && !text.contains("{}"), "{text}");
        }
    }

    #[test]
    fn a_style_sheet_is_never_seen_in_part() {
        let mut security = Arc::new(PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &[], None));
        let (mut feed, mut doc) = Feed::new(true);
        feed.append(false, |t| t.push_str("<p>a</p><style>p{color:red}p{dis"));
        assert_eq!(feed.run(&mut doc, &mut security, None), Stop::Hungry);
        assert!(!lean_dom::serialize(&doc, doc.root()).contains("color") && doc.text_content(doc.root()) == "a");
        feed.append(false, |t| t.push_str("play:none}</style>"));
        feed.run(&mut doc, &mut security, None);
        assert!(doc.text_content(doc.root()).contains("none"));
    }
}
