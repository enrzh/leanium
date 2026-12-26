//! Editing as in `contenteditable`. `[` and `]` are the ends of the selection, `|` the caret.

use lean_dom::{
    clean_html, copy_html, copy_text, parse_html, reach, step, Boundary, Document, EditCommand, EditStep, EditTree, Editing, NodeId, Seen,
};

struct Page {
    doc: Document,
    host: NodeId,
    at: (Boundary, Boundary),
    editing: Editing,
}

/// Takes the marks out of the texts.
fn page_in(attribute: &str, html: &str) -> Page {
    let mut doc = parse_html(format!("<body><div id=h {attribute}>{html}</div></body>").as_bytes(), None);
    let all: Vec<_> = doc.descendants(doc.root()).collect();
    let host = *all.iter().find(|&&n| doc.attr_by_name(n, "id") == Some("h")).expect("host");
    let (mut from, mut to) = (None, None);
    for n in all.into_iter().filter(|&n| doc.is_text(n)) {
        while let Some((i, c)) = doc.text(n).and_then(|t| t.char_indices().find(|c| matches!(c.1, '[' | ']' | '|'))) {
            let text = doc.text(n).expect("text").to_owned();
            let at = text[..i].chars().map(char::len_utf16).sum();
            let rest = format!("{}{}", &text[..i], &text[i + 1..]);
            let place = if rest.is_empty() {
                let place = Boundary::new(doc.parent(n).expect("parent"), doc.node_index(n));
                doc.detach(n).expect("detach");
                place
            } else {
                doc.set_text(n, &rest).expect("text");
                Boundary::new(n, at)
            };
            if c != ']' {
                from = Some(place);
            }
            if c != '[' {
                to = Some(place);
            }
        }
    }
    Page { doc, host, at: (from.expect("start"), to.expect("end")), editing: Editing::default() }
}

fn page(html: &str) -> Page {
    page_in("contenteditable", html)
}

impl Page {
    fn html(&self) -> String {
        self.doc.children(self.host).map(|n| lean_dom::serialize(&self.doc, n)).collect::<String>().replace('\u{a0}', "&nbsp;")
    }

    fn run(&mut self, command: EditCommand) -> &mut Self {
        if let Some(done) = self.editing.run(&mut self.doc, self.at, &command, false) {
            self.at = done.selected;
        }
        self
    }

    fn text(&mut self, text: &str) -> &mut Self {
        self.run(EditCommand::Text(text.to_owned()))
    }

    fn back(&mut self) -> &mut Self {
        self.run(EditCommand::Delete { step: EditStep::Char, back: true })
    }

    fn exec(&mut self, name: &str, value: &str) -> &mut Self {
        if let Some((done, _)) = self.editing.exec(&mut self.doc, self.at, name, value, false) {
            self.at = done.selected;
        }
        self
    }

    fn undo(&mut self, redo: bool) -> &mut Self {
        if let Some(done) = self.editing.undo(&mut self.doc, self.host, redo) {
            self.at = done.selected;
        }
        self
    }
}

#[test]
fn text_goes_in() {
    assert_eq!(page("a|c").text("b").html(), "abc");
    assert_eq!(page("|").text("x").html(), "x");
    assert_eq!(page("<p>|<br></p>").text("x").html(), "<p>x</p>");
    assert_eq!(page("<p>a[b</p><p>c]d</p>").text("x").html(), "<p>axd</p>");
    assert_eq!(page("a<b>[bold]</b>c").text("x").html(), "a<b>x</b>c");
    assert_eq!(page_in("", "a|c").text("b").html(), "ac");
}

#[test]
fn spaces_are_seen() {
    let mut p = page("a|");
    assert_eq!(p.text(" ").html(), "a&nbsp;");
    assert_eq!(p.text("b").html(), "a b");
    assert_eq!(p.text(" ").text(" ").html(), "a b&nbsp;&nbsp;");
    assert_eq!(page("|a").text(" ").html(), "&nbsp;a");
    assert_eq!(p.text("c").html(), "a b&nbsp; c");
    // What was between two words still is at the end of one.
    assert_eq!(page("a [b]").run(EditCommand::Delete { step: EditStep::Char, back: true }).html(), "a&nbsp;");
}

#[test]
fn enter_makes_blocks() {
    assert_eq!(page("a|b").run(EditCommand::Paragraph).html(), "a<div>b</div>");
    assert_eq!(page("a|").run(EditCommand::Paragraph).text("b").html(), "a<div>b</div>");
    assert_eq!(page("|").run(EditCommand::Paragraph).text("b").html(), "<div><br></div><div>b</div>");
    assert_eq!(page("<p>a|b</p>").run(EditCommand::Paragraph).html(), "<p>a</p><p>b</p>");
    assert_eq!(page("<p>a|</p>").run(EditCommand::Paragraph).html(), "<p>a</p><p><br></p>");
    assert_eq!(page("<h1>a|</h1>").run(EditCommand::Paragraph).html(), "<h1>a</h1><div><br></div>");
    assert_eq!(page("<p><b>a|</b></p>").run(EditCommand::Paragraph).text("b").html(), "<p><b>a</b></p><p><b>b</b></p>");
    assert_eq!(page("<ul><li>a|</li></ul>").run(EditCommand::Paragraph).text("b").html(), "<ul><li>a</li><li>b</li></ul>");
    assert_eq!(page("<ul><li>a</li><li>|<br></li></ul>").run(EditCommand::Paragraph).html(), "<ul><li>a</li></ul><div><br></div>");
    assert_eq!(page("a|b").run(EditCommand::Break).html(), "a<br>b");
    assert_eq!(page("a|").run(EditCommand::Break).text("b").html(), "a<br>b");
    assert_eq!(page_in("contenteditable=plaintext-only", "a|b").run(EditCommand::Paragraph).html(), "a<br>b");
}

#[test]
fn blocks_are_joined() {
    assert_eq!(page("<p>a</p><p>|b</p>").back().html(), "<p>ab</p>");
    assert_eq!(page("a<div>|b</div>").back().html(), "ab");
    assert_eq!(page("<ul><li>a</li><li>|b</li></ul>").back().html(), "<ul><li>ab</li></ul>");
    assert_eq!(page("<p>a|</p>").back().html(), "<p><br></p>");
    assert_eq!(page("<p>a</p><p>|<br></p>").back().text("b").html(), "<p>ab</p>");
    assert_eq!(page("<p>a|</p><p>b</p>").run(EditCommand::Delete { step: EditStep::Char, back: false }).html(), "<p>ab</p>");
    assert_eq!(page("<p>[a</p><hr><p>b]</p>").back().html(), "<p><br></p>");
    assert_eq!(page("<table><tbody><tr><td>[a</td><td>b]</td></tr></tbody></table>").back().html().matches("<td>").count(), 2);
}

#[test]
fn steps() {
    assert_eq!(page("a\u{1f468}\u{200d}\u{1f469}|").back().html(), "a");
    assert_eq!(page("a\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}|").back().html(), "a\u{1f1e9}\u{1f1ea}");
    assert_eq!(page("a<span contenteditable=false>x</span>|b").back().html(), "ab");
    let p = page("one two|");
    let word = reach(&p.doc, p.at.1, EditStep::Word, true, false, false).expect("a word");
    assert_eq!((word.0.offset, word.1.offset), (4, 7));
    let p = page("<p>a|</p>\n<p>b</p>");
    let next = step(&p.doc, p.at.1, EditStep::Char, false, false, false).expect("a place");
    assert_eq!((p.doc.text(next.node), next.offset), (Some("b"), 0));
}

#[test]
fn undo_and_redo() {
    let mut p = page("<p>a|</p>");
    p.text("b").text("c").run(EditCommand::Paragraph).text("d");
    let end = p.html();
    assert_eq!(end, "<p>abc</p><p>d</p>");
    p.undo(false).undo(false);
    assert_eq!(p.html(), "<p>abc</p>");
    assert_eq!(p.undo(false).html(), "<p>a</p>");
    p.undo(false);
    p.undo(true).undo(true).undo(true);
    assert_eq!(p.html(), end);
    // The page has changed it.
    let node = p.at.1.node;
    p.doc.set_text(node, "other").expect("text");
    p.undo(false);
    assert!(!p.editing.can_undo(p.host, false));
}

#[test]
fn looks() {
    assert_eq!(page("a[b]c").exec("bold", "").html(), "a<b>b</b>c");
    assert_eq!(page("<b>a[b]c</b>").exec("Bold", "").html(), "<b>a</b>b<b>c</b>");
    let mut p = page("a[b]c");
    p.exec("bold", "").exec("bold", "");
    assert_eq!(p.html(), "abc");
    assert_eq!(p.doc.children(p.host).count(), 1);
    assert_eq!(page("a|").exec("italic", "").text("b").text("c").html(), "a<i>bc</i>");
    assert_eq!(page("[a]").exec("styleWithCSS", "true").exec("bold", "").html(), "<span style=\"font-weight: bold;\">a</span>");
    assert_eq!(page("[a]").exec("foreColor", "red").html(), "<font color=\"red\">a</font>");
    assert_eq!(page("a[b]").exec("createLink", "https://x.example/").html(), "a<a href=\"https://x.example/\">b</a>");
    assert_eq!(page("<a href=x>a|b</a>").exec("unlink", "").html(), "ab");
    assert_eq!(page("[a<b>b</b><i>c</i>]").exec("removeFormat", "").html(), "abc");
    let p = page("<b>a|</b>");
    assert!(p.editing.state(&p.doc, p.at, "bold", false));
    assert!(!p.editing.state(&p.doc, p.at, "italic", false));
}

#[test]
fn lines() {
    assert_eq!(page("a|").exec("formatBlock", "<h1>").html(), "<h1>a</h1>");
    assert_eq!(page("<p>a[</p><p>]b</p>").exec("insertUnorderedList", "").html(), "<ul><li>a</li></ul><p>b</p>");
    assert_eq!(page("<p>[a</p><p>b]</p>").exec("insertOrderedList", "").html(), "<ol><li>a</li><li>b</li></ol>");
    assert_eq!(page("<ul><li>a|</li></ul>").exec("insertUnorderedList", "").html(), "<div>a</div>");
    assert_eq!(page("<ul><li>a</li><li>b|</li></ul>").exec("indent", "").html(), "<ul><li>a<ul><li>b</li></ul></li></ul>");
    assert_eq!(page("<ul><li>a<ul><li>b|</li></ul></li></ul>").exec("outdent", "").html(), "<ul><li>a</li><li>b</li></ul>");
    assert_eq!(page("<p>a|</p>").exec("indent", "").exec("outdent", "").html(), "<p>a</p>");
    assert_eq!(page("<p>a|</p>").exec("justifyCenter", "").html(), "<p style=\"text-align: center;\">a</p>");
}

#[test]
fn markup() {
    assert_eq!(page("a|d").exec("insertHTML", "b<b>c</b>").html(), "ab<b>c</b>d");
    assert_eq!(page("<p>a|d</p>").exec("insertHTML", "<p>b</p><p>c</p>").html(), "<p>ab</p><p>cd</p>");
    assert_eq!(page("<p>|<br></p>").exec("insertHTML", "<h1>b</h1><p>c</p>").text("d").html(), "<h1>b</h1><p>cd</p>");
}

#[test]
fn only_harmless_markup() {
    let clean = |html: &str| clean_html(html, &|a| Some(a.to_owned()));
    assert_eq!(clean("a<script>x()</script><b onclick=x()>b</b>"), "a<b>b</b>");
    assert_eq!(clean("<a href='java\tscript:x()'>a</a>"), "<a>a</a>");
    assert_eq!(clean("<a href=' JavaScript:x()'>a</a>"), "<a>a</a>");
    assert_eq!(clean("<a href=https://x.example/?a:b>a</a>"), "<a href=\"https://x.example/?a:b\">a</a>");
    assert_eq!(clean("<img src=x onerror=y()>"), "<img src=\"x\">");
    assert_eq!(clean("<img src='data:image/svg+xml,<svg>'>"), "<img>");
    assert_eq!(clean("<svg><circle r=1></circle></svg><my-tag>a</my-tag>"), "a");
    assert_eq!(clean("<iframe src=x></iframe><style>*{}</style><form><input>a</form>"), "a");
    assert_eq!(clean("<p style='color:red;background:url(x);position:fixed'>a</p>"), "<p style=\"color: red;\">a</p>");
    assert_eq!(clean("<p title='\"><script>'>a</p>"), "<p title=\"&quot;&gt;&lt;script&gt;\">a</p>");
}

#[test]
fn copies_what_is_selected() {
    let p = page("<p>a<b>b[c</b>d]e</p>");
    assert_eq!(copy_html(&p.doc, p.at.0, p.at.1, &|_| Seen::All), "<b>c</b>d");
    let p = page("<ul><li>a[b</li><li>c]d</li></ul>");
    assert_eq!(copy_html(&p.doc, p.at.1, p.at.0, &|_| Seen::All), "<ul><li>b</li><li>c</li></ul>");
    let p = page("<b><i>a[b]</i></b>");
    assert_eq!(copy_html(&p.doc, p.at.0, p.at.1, &|_| Seen::All), "<b><i>b</i></b>");
}

#[test]
fn copies_only_what_is_seen() {
    let p = page("<p>[a<b data-s=n>b<i data-s=a>c</i></b><u data-s=b>d<i data-s=a>e</i><img></u><script>f</script>g]</p>");
    let seen = |n| match p.doc.attr_by_name(n, "data-s") {
        Some("n") => Seen::Nothing,
        Some("b") => Seen::Below,
        _ => Seen::All,
    };
    assert_eq!(copy_text(&p.doc, p.at.0, p.at.1, &seen), "aeg");
    let html = clean_html(&copy_html(&p.doc, p.at.0, p.at.1, &seen), &|a| Some(a.to_owned()));
    assert_eq!(html, "a<i>e</i><img>g");
    // Also if all of it is in what hides it.
    for (html, text) in [("<p data-s=n><i>[a]</i></p>", ""), ("<p data-s=b>[a]</p>", ""), ("<p data-s=b><i data-s=a>[a]</i></p>", "a")] {
        let p = page(html);
        let seen = |n| match p.doc.attr_by_name(n, "data-s") {
            Some("n") => Seen::Nothing,
            Some("b") => Seen::Below,
            _ => Seen::All,
        };
        assert_eq!(copy_text(&p.doc, p.at.0, p.at.1, &seen), text, "{html}");
    }
}

/// A document that takes no markup.
struct Full(Document);

impl EditTree for Full {
    fn doc(&self) -> &Document {
        &self.0
    }
    fn insert(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool {
        EditTree::insert(&mut self.0, parent, child, before)
    }
    fn detach(&mut self, node: NodeId) -> bool {
        EditTree::detach(&mut self.0, node)
    }
    fn replace(&mut self, node: NodeId, at: usize, count: usize, text: &str) -> bool {
        EditTree::replace(&mut self.0, node, at, count, text)
    }
    fn set_attr(&mut self, node: NodeId, name: &str, value: Option<&str>) -> bool {
        EditTree::set_attr(&mut self.0, node, name, value)
    }
    fn element(&mut self, tag: &str) -> Option<NodeId> {
        EditTree::element(&mut self.0, tag)
    }
    fn text(&mut self, text: &str) -> Option<NodeId> {
        EditTree::text(&mut self.0, text)
    }
    fn copy(&mut self, node: NodeId) -> Option<NodeId> {
        EditTree::copy(&mut self.0, node)
    }
    fn parse(&mut self, _: NodeId, _: &str) -> Vec<NodeId> {
        Vec::new()
    }
}

#[test]
fn refused_markup_deletes_nothing() {
    let Page { doc, host, at, mut editing } = page("<p>a[b]c</p>");
    let mut full = Full(doc);
    assert!(editing.run(&mut full, at, &EditCommand::Html("<b>x</b>".into()), false).is_none());
    assert_eq!(full.0.text_content(host), "abc");
}

#[test]
fn the_last_step_can_be_taken_back_whatever_its_size() {
    let text = "a".repeat(17 << 20);
    let mut p = page(&format!("[<p>{text}</p><p>b</p>]"));
    let done = p.editing.run(&mut p.doc, p.at, &EditCommand::Delete { step: EditStep::Char, back: true }, false).expect("done");
    let done = p.editing.run(&mut p.doc, done.selected, &EditCommand::Text("c".into()), false).expect("done");
    assert!(done.changed && p.editing.undo(&mut p.doc, p.host, false).is_some());
    // What was removed before took too much.
    assert!(!p.editing.can_undo(p.host, false));
}

#[test]
fn a_look_for_the_next_letter_holds_its_place() {
    let mut p = page("<p>a|</p>");
    p.editing.exec(&mut p.doc, p.at, "bold", "", false).expect("done");
    assert!(p.editing.held().contains(&p.at.0.node));
    p.editing.undo(&mut p.doc, p.host, false);
    assert!(!p.editing.held().contains(&p.at.0.node));
}
