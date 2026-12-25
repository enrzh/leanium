//! Tests of scroll snapping and of the room for scrollbars.

use lean_dom::{Document, NodeId};
use lean_paint::Point;
use lean_style::StyleContext;

use crate::tests::{fonts, Pictures};
use crate::*;

pub struct Page {
    doc: Document,
    out: LayoutResult,
}

pub fn page(html: &str, bars: f32) -> Page {
    let head = "<!DOCTYPE html><style>body{margin:0}</style>";
    let doc = lean_dom::parse_html(format!("{head}{html}").as_bytes(), None);
    let mut cx = StyleContext::new(800.0, 600.0);
    cx.scrollbar_room = bars;
    let styles = lean_style::compute_styles(&doc, &cx);
    let out = layout_document(&doc, &styles, &fonts(), &Pictures, Size::new(800.0, 600.0));
    Page { doc, out }
}

impl Page {
    fn find(&self, id: &str) -> NodeId {
        let mut all = self.doc.descendants(self.doc.root());
        all.find(|n| self.doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    }

    /// Where scrolling the element `s` ends.
    fn snap(&self, from: (f32, f32), to: (f32, f32)) -> (f32, f32) {
        let p = |v: (f32, f32)| Point::new(v.0, v.1);
        let out = self.out.snap(Some(self.find("s")), p(from), p(to));
        (out.x, out.y)
    }

    fn page_snap(&self, from: f32, to: f32) -> f32 {
        let p = |y| Point::new(0.0, y);
        self.out.snap(None, p(from), p(to)).y
    }

    pub fn template(&self, id: &str, rows: bool) -> Option<String> {
        let index = &mut crate::BoxIndex::default();
        self.out.grid_template(self.find(id), rows, index)
    }

    pub fn zoom_of(&self, id: &str) -> f32 {
        let index = &mut crate::BoxIndex::default();
        self.out.zoom_of(self.find(id), index)
    }

    pub fn at(&self, id: &str) -> [f32; 4] {
        let r = self.out.node_rect(self.find(id)).unwrap();
        [r.x, r.y, r.width, r.height]
    }
}

/// A row of five boxes of 200 px in a window of 300 px.
fn row(style: &str, item: &str) -> Page {
    let items = "<div class=i></div>".repeat(5);
    page(
        &format!(
            "<style>#s{{display:flex;overflow:auto;width:300px;height:100px;border:5px solid;{style}}}\
             .i{{flex:none;width:200px;height:50px;{item}}}</style><div id=s>{items}</div>"
        ),
        0.0,
    )
}

#[test]
fn snaps_to_the_edges_of_boxes() {
    let p = row("scroll-snap-type: x mandatory", "scroll-snap-align: start");
    assert_eq!(p.snap((0.0, 0.0), (90.0, 0.0)), (0.0, 0.0));
    assert_eq!(p.snap((0.0, 0.0), (110.0, 0.0)), (200.0, 0.0));
    // The last ones cannot get to the start.
    assert_eq!(p.snap((0.0, 0.0), (690.0, 0.0)), (700.0, 0.0));
    let p = row("scroll-snap-type: x mandatory", "scroll-snap-align: end");
    assert_eq!(p.snap((0.0, 0.0), (110.0, 0.0)), (100.0, 0.0));
    let p = row("scroll-snap-type: x mandatory", "scroll-snap-align: center");
    assert_eq!(p.snap((0.0, 0.0), (160.0, 0.0)), (150.0, 0.0));
    // No axis, another one, or no boxes.
    let p = row("", "scroll-snap-align: start");
    assert_eq!(p.snap((0.0, 0.0), (110.0, 0.0)), (110.0, 0.0));
    let p = row(
        "scroll-snap-type: y mandatory",
        "scroll-snap-align: none start",
    );
    assert_eq!(p.snap((0.0, 0.0), (110.0, 0.0)), (110.0, 0.0));
    let p = row("scroll-snap-type: x mandatory", "");
    assert_eq!(p.snap((0.0, 0.0), (110.0, 0.0)), (110.0, 0.0));
}

#[test]
fn proximity_margins_and_padding() {
    let p = row("scroll-snap-type: x", "scroll-snap-align: start");
    assert_eq!(p.snap((0.0, 0.0), (180.0, 0.0)), (200.0, 0.0));
    let wide = row(
        "scroll-snap-type: x",
        "scroll-snap-align: start; margin-right: 200px",
    );
    assert_eq!(wide.snap((0.0, 0.0), (210.0, 0.0)), (210.0, 0.0));
    let p = row(
        "scroll-snap-type: inline mandatory; scroll-padding: 0 10% 0 20px",
        "scroll-snap-align: start; scroll-margin-left: 5px",
    );
    assert_eq!(p.snap((0.0, 0.0), (190.0, 0.0)), (175.0, 0.0));
    let s = p.find("s");
    assert_eq!(p.out.scroll_padding(Some(s)), [0.0, 30.0, 0.0, 20.0]);
    let mut index = BoxIndex::default();
    let first = p.doc.children(s).next().unwrap();
    let r = p.out.scroll_target(first, &mut index).unwrap();
    assert_eq!((r.x, r.width), (0.0, 205.0));
}

#[test]
fn some_boxes_cannot_be_passed() {
    let p = row(
        "scroll-snap-type: x mandatory",
        "scroll-snap-align: start; scroll-snap-stop: always",
    );
    assert_eq!(p.snap((0.0, 0.0), (590.0, 0.0)), (200.0, 0.0));
    assert_eq!(p.snap((600.0, 0.0), (10.0, 0.0)), (400.0, 0.0));
    assert_eq!(p.snap((200.0, 0.0), (210.0, 0.0)), (200.0, 0.0));
}

#[test]
fn large_boxes_can_be_read() {
    let p = page(
        "<style>html{scroll-snap-type:y mandatory} div{scroll-snap-align:start}</style>\
         <div style='height:1500px'></div><div style='height:600px'></div>\
         <div style='height:600px;position:fixed;top:77px'></div>",
        0.0,
    );
    assert_eq!(p.page_snap(0.0, 500.0), 500.0);
    assert_eq!(p.page_snap(500.0, 1000.0), 900.0);
    assert_eq!(p.page_snap(500.0, 1400.0), 1500.0);
}

#[test]
fn snaps_right_to_left_and_through_transforms() {
    let p = row(
        "scroll-snap-type: x mandatory; direction: rtl",
        "scroll-snap-align: start",
    );
    // The start is on the right.
    let to = p.snap((0.0, 0.0), (0.0, 0.0)).0;
    assert_eq!(to, 0.0);
    let p = row(
        "scroll-snap-type: x mandatory",
        "scroll-snap-align: start; transform: translateX(10px)",
    );
    assert_eq!(p.snap((0.0, 0.0), (190.0, 0.0)), (210.0, 0.0));
}

#[test]
fn nested_scrollers_have_their_own_boxes() {
    let p = page(
        "<div id=s style='overflow:auto;height:100px;scroll-snap-type:y mandatory'>\
         <div style='overflow:auto;height:300px;scroll-snap-align:start'>\
         <p style='margin:0;height:130px'></p><p style='scroll-snap-align:start;margin:0;height:900px'></p>\
         </div><div style='height:300px;scroll-snap-align:start'></div></div>",
        0.0,
    );
    assert_eq!(p.snap((0.0, 0.0), (0.0, 130.0)), (0.0, 130.0));
    assert_eq!(p.snap((0.0, 0.0), (0.0, 280.0)), (0.0, 300.0));
}

#[test]
fn room_for_scrollbars() {
    let html = |style: &str| {
        format!(
            "<div id=s style='width:200px;height:100px;overflow:auto;{style}'>\
             <div id=in style='height:500px'></div></div>"
        )
    };
    let width = |style: &str, bars| page(&html(style), bars).at("in")[2];
    // Those that lie over the content take none.
    assert_eq!(width("scrollbar-gutter:stable;overflow:scroll", 0.0), 200.0);
    assert_eq!(width("", 16.0), 200.0);
    assert_eq!(width("scrollbar-gutter:stable", 16.0), 184.0);
    assert_eq!(width("scrollbar-gutter:stable both-edges", 16.0), 168.0);
    assert_eq!(width("overflow:scroll", 16.0), 184.0);
    assert_eq!(width("overflow:scroll;scrollbar-width:thin", 16.0), 192.0);
    assert_eq!(width("overflow:scroll;scrollbar-width:none", 16.0), 200.0);
    assert_eq!(width("overflow:scroll;display:flex", 16.0), 0.0);
    assert_eq!(
        width("overflow:visible;scrollbar-gutter:stable", 16.0),
        200.0
    );
    let p = page(&html("overflow:scroll;padding:3px;border:1px solid"), 16.0);
    assert_eq!(p.at("s")[2..], [208.0, 108.0]);
    assert_eq!(p.at("in")[2], 184.0);
    let b = &p.out.scroll_boxes()[0];
    assert_eq!((b.rect.width, b.rect.height), (190.0, 90.0));
    assert_eq!((b.content.width, b.scroll_x), (190.0, false));
    assert_eq!(b.content.height, 506.0);
    // As an item, and for what is placed in it.
    let p = page(
        "<div style='display:flex'><div id=s style='flex:none;width:100px;height:100px;\
         overflow:scroll;position:relative'><i id=in style='position:absolute;right:0;bottom:0;\
         width:10px;height:10px'></i></div><b id=b style='flex:1'>x</b></div>",
        16.0,
    );
    assert_eq!(p.at("s"), [0.0, 0.0, 100.0, 100.0]);
    assert_eq!(p.at("in"), [74.0, 74.0, 10.0, 10.0]);
    assert_eq!(p.at("b")[0], 100.0);
}
