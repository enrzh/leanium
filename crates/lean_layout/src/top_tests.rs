//! Tests of the top layer: modal dialogs and popovers.

use lean_dom::{Document, NodeId};
use lean_paint::{Command, Point, Rect};
use lean_style::{ElementState, ElementStates, StyleChange, StyleContext, StyleMap};

use crate::boxes::NONE;
use crate::tests::{fonts, Pictures};
use crate::*;

const VIEW: Rect = Rect::new(0.0, 0.0, 800.0, 600.0);
const HEAD: &str = "<!DOCTYPE html><style>body{margin:0;font:16px/20px sans-serif} \
     dialog,[popover]{padding:0;border:0;width:200px;height:100px;background:rgb(1,0,0)} \
     ::backdrop{background:rgb(9,0,0)}</style><body>";

struct Page {
    doc: Document,
    states: ElementStates,
    sheets: lean_style::SheetSet,
    styles: StyleMap,
    out: LayoutResult,
}

fn cx() -> StyleContext<'static> {
    StyleContext::new(800.0, 600.0)
}

impl Page {
    /// With these elements in the top layer.
    fn new(html: &str, top: &[&str]) -> Self {
        let mut doc = lean_dom::parse_html(format!("{HEAD}{html}").as_bytes(), None);
        open(&mut doc, top);
        let mut states = ElementStates::default();
        states.set_top_layer(&list(&doc, top));
        let sheets = lean_style::collect_sheets(&doc, &cx());
        let styles = lean_style::compute_styles_with(&doc, &cx().with_states(&states), &sheets);
        let size = Size::new(800.0, 600.0);
        let out = layout_document(&doc, &styles, &fonts(), &Pictures, size);
        Page {
            doc,
            states,
            sheets,
            styles,
            out,
        }
    }

    fn set(&mut self, top: &[&str]) -> Updated {
        let mut changes = open(&mut self.doc, top);
        changes.extend(self.states.set_top_layer(&list(&self.doc, top)));
        let cx = cx().with_states(&self.states);
        let done = self.styles.restyle(&self.doc, &cx, &self.sheets, &changes);
        let changes = Change::list(&changes, &done);
        let (doc, styles) = (&self.doc, &self.styles);
        self.out.update(doc, styles, &fonts(), &Pictures, &changes)
    }

    fn at(&self, id: &str) -> [f32; 4] {
        let r = self.out.node_rect(find(&self.doc, id)).unwrap();
        [r.x, r.y, r.width, r.height]
    }

    fn hit(&self, x: f32, y: f32) -> String {
        let hit = self
            .out
            .hit_test(&self.doc, &fonts(), VIEW, Point::new(x, y));
        let node = hit.unwrap().node;
        let id = self.doc.attr_by_name(node, "id");
        id.or(self.doc.tag_name(node)).unwrap().to_owned()
    }

    /// The red parts of the colors of rectangles, in the order they are
    /// painted.
    fn fills(&self) -> Vec<u8> {
        let list = self.out.display_list(&fonts(), VIEW);
        let of = |c: &Command| match c {
            Command::FillRect(_, c) if c.g == 0 => Some(c.r),
            _ => None,
        };
        list.commands().iter().filter_map(of).collect()
    }
}

fn find(doc: &Document, id: &str) -> NodeId {
    let mut all = doc.descendants(doc.root());
    all.find(|n| doc.attr_by_name(*n, "id") == Some(id))
        .unwrap()
}

/// Dialogs that are shown have an attribute.
fn open(doc: &mut Document, top: &[&str]) -> Vec<StyleChange> {
    let all: Vec<NodeId> = doc.descendants(doc.root()).collect();
    let dialogs = all
        .into_iter()
        .filter(|n| doc.tag_name(*n) == Some("dialog"));
    let mut changes = Vec::new();
    for n in dialogs.collect::<Vec<_>>() {
        let is = doc
            .attr_by_name(n, "id")
            .is_some_and(|id| top.contains(&id));
        if is != doc.attr_by_name(n, "open").is_some() {
            changes.push(StyleChange::attribute(doc, n, "open"));
            match is {
                true => doc.set_attr(n, "open", "").unwrap(),
                false => drop(doc.remove_attr(n, "open")),
            }
        }
    }
    changes
}

fn list(doc: &Document, top: &[&str]) -> Vec<(NodeId, ElementState)> {
    let state = |n: NodeId| match doc.attr_by_name(n, "popover") {
        Some(_) => ElementState::POPOVER_OPEN,
        None => ElementState::MODAL,
    };
    let node = top.iter().map(|id| find(doc, id));
    node.map(|n| (n, state(n))).collect()
}

#[test]
fn closed_ones_have_no_box() {
    let p = Page::new(
        "<dialog id=a>a</dialog><div popover id=b>b</div><p id=c style='margin:0'>c",
        &[],
    );
    assert!(p.out.node_rect(find(&p.doc, "a")).is_none());
    assert!(p.out.node_rect(find(&p.doc, "b")).is_none());
    assert_eq!(p.at("c")[1], 0.0);
}

#[test]
fn in_the_middle_of_the_window() {
    // Whatever is around them.
    let around = "position:relative;overflow:hidden;width:50px;height:50px;margin:200px;\
                  transform:scale(.5);filter:blur(2px);opacity:.1;clip-path:inset(20px);\
                  contain:strict;z-index:-1";
    let html = format!(
        "<div style='{around}'><dialog id=a><b id=in>x</b></dialog><div popover id=b>b</div></div>"
    );
    let mut p = Page::new(&html, &["a"]);
    assert_eq!(p.at("a"), [300.0, 250.0, 200.0, 100.0]);
    assert_eq!(p.hit(303.0, 262.0), "in");
    assert_eq!(p.hit(490.0, 340.0), "a");
    // Its backdrop is a part of it.
    assert_eq!(p.hit(10.0, 10.0), "a");
    assert_eq!(p.fills(), [9, 1]);
    let list = p.out.display_list(&fonts(), VIEW);
    let end = |c: &Command| matches!(c, Command::PopLayer { .. });
    let from = list.commands().iter().rposition(end);
    let fill = list
        .commands()
        .iter()
        .position(|c| matches!(c, Command::FillRect(_, c) if c.r == 9));
    assert!(from < fill, "in no group of its ancestors");
    // It stays there when the page is scrolled.
    let list = p
        .out
        .display_list(&fonts(), Rect::new(0.0, 70.0, 800.0, 600.0));
    let rect = |c: &Command| match c {
        Command::FillRect(r, c) if c.r == 1 => Some(*r),
        _ => None,
    };
    let rects: Vec<Rect> = list.commands().iter().filter_map(rect).collect();
    assert_eq!(rects, [Rect::new(300.0, 250.0, 200.0, 100.0)]);
    // One does not see through the backdrop of a popover, but points at what
    // is behind it.
    assert_eq!(p.set(&["b"]), Updated::Relaid);
    assert_eq!(p.at("b"), [300.0, 250.0, 200.0, 100.0]);
    assert_eq!(p.hit(310.0, 255.0), "b");
    assert_eq!(p.hit(10.0, 590.0), "html");
    assert_eq!(p.fills(), [9, 1]);
}

#[test]
fn the_last_one_is_on_top() {
    let html = "<style>#a{background:rgb(2,0,0)} #c{background:rgb(3,0,0)} #a::backdrop{background:rgb(7,0,0)}</style>\
        <div style='position:fixed;inset:0;z-index:2147483647;background:rgb(5,0,0)'></div>\
        <dialog id=a>a<div id=c popover>c</div></dialog><dialog id=b>b</dialog>";
    let mut p = Page::new(html, &["a", "b"]);
    assert_eq!(p.fills(), [5, 7, 2, 9, 1]);
    assert_eq!(p.hit(310.0, 255.0), "b");
    assert_eq!(p.set(&["b", "a"]), Updated::Repainted);
    assert_eq!(p.fills(), [5, 9, 1, 7, 2]);
    assert_eq!(p.hit(310.0, 255.0), "a");
    // One inside of another.
    assert_eq!(p.set(&["b", "a", "c"]), Updated::Relaid);
    assert_eq!(p.fills(), [5, 9, 1, 7, 2, 9, 3]);
    assert_eq!(p.hit(310.0, 255.0), "c");
    // Without the outer one it has no box either.
    assert_eq!(p.set(&["b", "c"]), Updated::Relaid);
    assert_eq!(p.fills(), [5, 9, 1]);
    assert_eq!(p.set(&[]), Updated::Relaid);
    assert_eq!(p.fills(), [5]);
}

#[test]
fn scrolls_inside() {
    let html = "<div style='overflow:auto;height:50px'><div style='height:900px'>\
        <dialog id=a style='overflow:auto'><p id=p style='margin:0;height:500px'>x</p></dialog></div></div>";
    let mut p = Page::new(html, &["a"]);
    let (a, para) = (find(&p.doc, "a"), find(&p.doc, "p"));
    let own = p.out.scroll_boxes().into_iter().find(|s| s.node == a);
    let own = own.unwrap();
    assert_eq!(own.rect, Rect::new(300.0, 250.0, 200.0, 100.0));
    assert_eq!(own.content.height, 500.0);
    assert_eq!(p.out.scroll_to(a, Point::new(0.0, 90.0)).y, 90.0);
    let hit = p
        .out
        .hit_test(&p.doc, &fonts(), VIEW, Point::new(400.0, 300.0));
    assert_eq!(hit.unwrap().scroll_node, Some(a));
    assert_eq!(hit.unwrap().node, para);
    // The page does not get larger, and not scrolled from there.
    assert_eq!(p.out.content_size().height, 600.0);
    let hit = p
        .out
        .hit_test(&p.doc, &fonts(), VIEW, Point::new(400.0, 20.0));
    assert_eq!(hit.unwrap().scroll_node, None);
}

#[test]
fn selections_are_in_the_order_of_the_document() {
    let html = "<p id=a>one</p><dialog id=b>two</dialog><p id=c>three</p>";
    let p = Page::new(html, &["b"]);
    let place = |id: &str, offset| TextPosition {
        node: p.doc.first_child(find(&p.doc, id)).unwrap(),
        offset,
    };
    let count = |from, to| {
        p.out
            .selection_rects(&p.doc, &fonts(), from, to)
            .iter()
            .map(|r| r.y >= 250.0 && r.x >= 300.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(count(place("a", 1), place("c", 2)), [false, true, false]);
    assert_eq!(count(place("c", 1), place("b", 1)), [true, false]);
    assert_eq!(count(place("b", 0), place("b", 3)), [true]);
    assert_eq!(count(place("a", 1), place("b", 2)), [false, true]);
}

#[test]
fn opening_costs_as_much_as_the_dialog() {
    let mut html = String::new();
    for i in 0..400 {
        html.push_str(&format!("<p>paragraph {i} <b>x</b></p>"));
    }
    html.push_str("<ul><li>1<dialog id=a><ul><li>x</ul><p>y</dialog><li>2</ul>");
    let mut p = Page::new(&html, &[]);
    for top in [&["a"][..], &[], &["a"]] {
        let boxes = p.out.tree.boxes.len();
        assert_eq!(p.set(top), Updated::Relaid);
        assert!(p.out.tree.boxes.len() - boxes < 12);
        assert_eq!(p.out.rebuilt_because(), None);
    }
}

#[test]
fn absolute_ones_scroll_with_the_page() {
    let html = "<div style='height:2000px'></div>\
        <dialog id=a style='position:absolute;inset:auto;top:700px;left:10px;margin:0'>x</dialog>";
    let p = Page::new(html, &["a"]);
    assert_eq!(p.at("a"), [10.0, 700.0, 200.0, 100.0]);
    let list = p
        .out
        .display_list(&fonts(), Rect::new(0.0, 650.0, 800.0, 600.0));
    let rect = |c: &Command| match c {
        Command::FillRect(r, c) if c.r == 1 => Some(*r),
        _ => None,
    };
    let rects: Vec<Rect> = list.commands().iter().filter_map(rect).collect();
    assert_eq!(rects, [Rect::new(10.0, 50.0, 200.0, 100.0)]);
}

#[test]
fn on_vertical_pages() {
    let html = "<style>body{writing-mode:vertical-rl}</style><p style='width:3000px'>x</p>\
        <dialog id=a><b id=in>x</b></dialog>";
    let mut p = Page::new(html, &["a"]);
    let list = |p: &Page| {
        let at = p.out.initial_scroll();
        let part = Rect::new(at.x, at.y, 800.0, 600.0);
        let list = p.out.display_list(&fonts(), part);
        let rect = |c: &Command| match c {
            Command::FillRect(r, c) if c.r == 1 => Some(*r),
            _ => None,
        };
        list.commands()
            .iter()
            .filter_map(rect)
            .collect::<Vec<Rect>>()
    };
    assert_eq!(list(&p), [Rect::new(300.0, 250.0, 200.0, 100.0)]);
    p.set(&[]);
    assert_eq!(list(&p), []);
    p.set(&["a"]);
    assert_eq!(list(&p), [Rect::new(300.0, 250.0, 200.0, 100.0)]);
}

/// The box of a popover is in the initial containing block, but its element is
/// still inside of those with an `anchor-scope`, also of one in a popover that
/// was opened later.
#[test]
fn popover_in_a_scope() {
    let row = |i: usize| {
        format!(
            "<div style='anchor-scope:--x'><p style='anchor-name:--x;margin:0;width:{}px;height:5px'></p>\
             <div id=t{i} popover style='position-anchor:--x;margin:0;inset:auto;left:anchor(right, 1px)'></div></div>",
            10 * (i + 1)
        )
    };
    let p = Page::new(&(row(0) + &row(1)), &["t0"]);
    let x = |p: &Page, i: usize| p.out.tree.offset_to(p.out.tree.tops[i].id, NONE).0;
    assert_eq!(x(&p, 0), 10.0);

    let around = "<div style='position:fixed;margin:0;inset:auto;left:0' id=u popover>";
    let html = format!("{around}{}</div>{}", row(2), row(4));
    let p = Page::new(&html, &["t2", "u"]);
    assert_eq!(x(&p, 0), 1.0, "its anchor comes later");
    let p = Page::new(&html, &["u", "t2"]);
    assert_eq!(x(&p, 1), 30.0);
}

#[test]
fn popover_levels() {
    let n = 2000;
    let tops: Vec<String> = (0..n).map(|i| format!("t{i}")).collect();
    let mut html: String = tops
        .iter()
        .map(|t| format!("<div id={t} popover></div>"))
        .collect();
    html += &"<div style='position:absolute'>".repeat(60);
    html += "<b style='position:fixed;anchor-name:--a'></b>";
    html += &"<i style='position:fixed;left:anchor(--a right, 1px)'></i>".repeat(5000);
    let ids: Vec<&str> = tops.iter().map(|t| t.as_str()).collect();
    let start = std::time::Instant::now();
    Page::new(&html, &ids);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}
