//! Tests of anchor positioning.

use lean_paint::{Point, Rect};
use lean_style::StyleChange;

use crate::boxes::{Kind, NONE};
use crate::random::{random_html, Live, Random, PROPS};
use crate::tests::{page, survives, Page};
use crate::Updated;

#[track_caller]
fn at(p: &Page, id: &str, want: [f32; 4]) {
    let r = p.rect(id);
    let got = [r.x, r.y, r.width, r.height];
    let same = got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 0.06);
    assert!(same, "{id}: got {got:?}, want {want:?}");
}

/// An anchor `a` of 40 x 20 at 100, 100 in a box of 400 x 300 with more style,
/// and `b` of 10 x 10 in there.
fn two(around: &str, own: &str) -> Page {
    page(&format!(
        "<div style='position:relative;width:400px;height:300px;{around}'>\
         <div id=a style='anchor-name:--a;position:absolute;left:100px;top:100px;\
         width:40px;height:20px'></div>\
         <div id=b style='position-anchor:--a;position:absolute;width:10px;height:10px;{own}'>\
         </div></div>"
    ))
}

#[test]
fn sides_of_anchors() {
    for (own, want) in [
        (
            "left:anchor(--a right);top:anchor(--a bottom)",
            [140.0, 120.0],
        ),
        ("left:anchor(right);top:anchor(top)", [140.0, 100.0]),
        (
            "right:anchor(--a left);bottom:anchor(--a top)",
            [90.0, 90.0],
        ),
        ("left:anchor(inside);top:anchor(outside)", [100.0, 120.0]),
        ("left:anchor(start);top:anchor(end)", [100.0, 120.0]),
        ("left:anchor(25%);top:anchor(center)", [110.0, 110.0]),
        (
            "left:calc(anchor(right) + 5px);top:anchor(150%)",
            [145.0, 130.0],
        ),
        // Another axis, and other anchors.
        ("left:anchor(top, 7px);top:anchor(--b top, 8px)", [7.0, 8.0]),
        (
            "left:3px;top:4px;margin-left:anchor-size(width)",
            [43.0, 4.0],
        ),
    ] {
        let p = two("", own);
        at(&p, "a", [100.0, 100.0, 40.0, 20.0]);
        at(&p, "b", [want[0], want[1], 10.0, 10.0]);
    }
    let p = two("direction:rtl", "left:anchor(start);top:anchor(top)");
    at(&p, "b", [140.0, 100.0, 10.0, 10.0]);
    let p = two("direction:rtl", "left:anchor(25%);top:anchor(top)");
    at(&p, "b", [130.0, 100.0, 10.0, 10.0]);
    let p = two(
        "",
        "width:anchor-size(--a height);height:calc(anchor-size(width) * 2);\
         max-height:anchor-size(--none);left:0;top:0",
    );
    at(&p, "b", [0.0, 0.0, 20.0, 80.0]);

    // In the flow, in a box with a border.
    let p = page(
        "<div style='position:relative;border:5px solid;width:400px;height:300px'>\
         <p style='margin:0;padding-left:30px'><span id=a style='anchor-name:--a;\
         display:inline-block;width:40px;height:20px'></span></p>\
         <div id=b style='position:absolute;left:anchor(--a right);top:anchor(--a bottom);\
         width:1px;height:1px'></div></div>",
    );
    let a = p.rect("a");
    at(&p, "a", [35.0, a.y, 40.0, 20.0]);
    at(&p, "b", [75.0, a.y + 20.0, 1.0, 1.0]);
}

#[test]
fn functions_in_the_flow_have_no_anchor() {
    let p = page(
        "<div id=a style='anchor-name:--a;width:40px;height:20px'></div>\
         <div id=b style='position:relative;left:anchor(--a right, 7px);height:9px;\
         width:anchor-size(--a width)'></div>\
         <div id=c style='position:absolute;left:0;top:0;width:1px;height:1px'></div>",
    );
    at(&p, "b", [7.0, 20.0, 800.0, 9.0]);
}

#[test]
fn which_anchor() {
    let asks = "position:absolute;left:anchor(--a right, 3px);top:0;width:1px;height:1px";
    let name = |w: u32| format!("anchor-name:--b,--a;width:{w}px;height:5px");
    let left = |html: &str| page(html).rect("b").x;
    // The last one in the flow, even behind the box; never the box itself.
    let html = format!(
        "<p style='{}'></p><div id=b style='{asks};anchor-name:--a'></div><p style='{}'></p>",
        name(10),
        name(20)
    );
    assert_eq!(left(&html), 20.0);
    // One that is out of the flow has to come first.
    let html = format!(
        "<p style='{}'></p><div id=b style='{asks}'></div><p style='{};position:absolute'></p>",
        name(10),
        name(20)
    );
    assert_eq!(left(&html), 10.0);
    // Unless what it is in there is in the flow.
    let html = format!(
        "<div id=b style='{asks}'></div><div style='position:relative;width:50px'>\
         <p style='{};position:absolute;left:30px'></p></div>",
        name(20)
    );
    assert_eq!(left(&html), 50.0);
    // Not outside of the containing block, nor that itself.
    let html = format!(
        "<p style='{}'></p><div style='position:relative;{}'><div id=b style='{asks}'></div></div>",
        name(10),
        name(20)
    );
    assert_eq!(left(&html), 3.0);
    // Names that end at an element.
    let part = |id: &str, w: u32| {
        format!(
            "<div style='anchor-scope:--a'><p style='{}'></p><div id={id} style='{asks}'></div></div>",
            name(w)
        )
    };
    let html = part("b", 10) + &part("c", 20) + &format!("<div id=d style='{asks}'></div>");
    let p = page(&html);
    assert_eq!(p.rect("b").x, 10.0);
    assert_eq!(p.rect("c").x, 20.0);
    assert_eq!(p.rect("d").x, 3.0);
}

#[test]
fn chains_of_anchors() {
    let link = |i: usize, style: &str| {
        format!(
            "<div id=b{i} style='position:absolute;top:0;width:10px;height:1px;\
             anchor-name:--a{i};{style}'></div>"
        )
    };
    let mut html = link(0, "left:0");
    for i in 1..100 {
        html += &link(i, &format!("left:anchor(--a{} right, 3px)", i - 1));
    }
    let p = page(&html);
    assert_eq!(p.rect("b1").x, 10.0);
    assert_eq!(p.rect("b60").x, 600.0);
    // Those behind too many others are as if there was no anchor.
    assert_eq!(p.rect("b99").x, 3.0);

    // In a circle only the later one has an anchor.
    let html = link(1, "left:anchor(--a2 right, 3px)") + &link(2, "left:anchor(--a1 right, 4px)");
    let p = page(&html);
    assert_eq!((p.rect("b1").x, p.rect("b2").x), (3.0, 13.0));

    // One inside of another.
    let p = page(
        "<div style='anchor-name:--a;width:30px;height:5px'></div>\
         <div style='position:absolute;left:anchor(--a right);top:0;width:200px;height:50px'>\
         <div style='anchor-name:--b;width:60px;height:5px'></div>\
         <div id=b style='position:absolute;left:anchor(--b right);top:0;width:1px;height:1px'>\
         </div></div>",
    );
    at(&p, "b", [90.0, 0.0, 1.0, 1.0]);
}

#[test]
fn areas_around_anchors() {
    for (own, want) in [
        ("position-area:top", [115.0, 90.0, 10.0, 10.0]),
        ("position-area:right", [140.0, 105.0, 10.0, 10.0]),
        ("position-area:bottom right", [140.0, 120.0, 10.0, 10.0]),
        ("position-area:left span-bottom", [90.0, 100.0, 10.0, 10.0]),
        ("position-area:left span-top", [90.0, 110.0, 10.0, 10.0]),
        ("position-area:center", [115.0, 105.0, 10.0, 10.0]),
        ("position-area:start end", [140.0, 90.0, 10.0, 10.0]),
        ("position-area:top;bottom:5px", [115.0, 85.0, 10.0, 10.0]),
        (
            "position-area:top;justify-self:start",
            [0.0, 90.0, 10.0, 10.0],
        ),
        // Percentages are of the area, and so are the functions.
        ("position-area:right;width:50%", [140.0, 105.0, 130.0, 10.0]),
        (
            "position-area:right;justify-self:stretch;width:auto",
            [140.0, 105.0, 260.0, 10.0],
        ),
        (
            "position-area:bottom right;left:anchor(right)",
            [140.0, 120.0, 10.0, 10.0],
        ),
        // What does not fit stays in the containing block.
        (
            "position-area:right;width:300px",
            [100.0, 105.0, 300.0, 10.0],
        ),
        // Without an anchor it does nothing.
        (
            "position-area:right;position-anchor:none",
            [0.0, 0.0, 10.0, 10.0],
        ),
        (
            "position-area:right;position-anchor:--b",
            [0.0, 0.0, 10.0, 10.0],
        ),
    ] {
        let p = two("", own);
        let r = p.rect("b");
        let got = [r.x, r.y, r.width, r.height];
        let same = got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 0.06);
        assert!(same, "{own}: got {got:?}, want {want:?}");
    }
    let p = two("direction:rtl", "position-area:start end");
    at(&p, "b", [90.0, 90.0, 10.0, 10.0]);
}

#[test]
fn the_middle_of_anchors() {
    let p = two("", "justify-self:anchor-center;width:60px;top:0");
    at(&p, "b", [90.0, 0.0, 60.0, 10.0]);
    let p = two("", "align-self:anchor-center;height:60px;left:0");
    at(&p, "b", [0.0, 80.0, 10.0, 60.0]);
    // It stays in the containing block.
    let p = two("", "justify-self:anchor-center;width:300px;top:0");
    at(&p, "b", [0.0, 0.0, 300.0, 10.0]);
    let p = two(
        "",
        "justify-self:anchor-center;position-anchor:none;left:0;right:0;top:0",
    );
    at(&p, "b", [195.0, 0.0, 10.0, 10.0]);
}

#[test]
fn automatic_margins_are_nothing_next_to_anchors() {
    let p = two("", "position-area:bottom right;margin:auto");
    at(&p, "b", [140.0, 120.0, 10.0, 10.0]);
    let own = "justify-self:anchor-center;margin:auto;left:0;right:0;top:0";
    at(&two("", own), "b", [115.0, 0.0, 10.0, 10.0]);
    // Without that anchor they are what they always were.
    let own = "position-anchor:--none;position-area:bottom;margin:auto;inset:0";
    at(&two("", own), "b", [195.0, 145.0, 10.0, 10.0]);
}

#[test]
fn anchors_with_vertical_lines() {
    for mode in ["vertical-rl", "vertical-lr", "sideways-lr"] {
        let around = format!("writing-mode:{mode}");
        for (own, want) in [
            ("position-area:top right", [140.0, 90.0, 10.0, 10.0]),
            ("position-area:bottom", [115.0, 120.0, 10.0, 10.0]),
            (
                "left:anchor(right);top:anchor(bottom)",
                [140.0, 120.0, 10.0, 10.0],
            ),
            (
                "right:anchor(left);bottom:anchor(top)",
                [90.0, 90.0, 10.0, 10.0],
            ),
            (
                "left:0;top:0;width:anchor-size(width);height:anchor-size(height)",
                [0.0, 0.0, 40.0, 20.0],
            ),
            (
                "left:0;top:0;width:anchor-size(block);height:anchor-size(inline)",
                [0.0, 0.0, 40.0, 20.0],
            ),
        ] {
            let p = two(&around, own);
            at(&p, "a", [100.0, 100.0, 40.0, 20.0]);
            let r = p.rect("b");
            let got = [r.x, r.y, r.width, r.height];
            let same = got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 0.06);
            assert!(same, "{mode} {own}: got {got:?}, want {want:?}");
        }
    }
    // The first line is on the right, and lines start at the top.
    let p = two("writing-mode:vertical-rl", "position-area:start end");
    at(&p, "b", [140.0, 120.0, 10.0, 10.0]);
}

#[test]
fn pseudo_elements_and_what_they_belong_to() {
    let p = page(
        "<style>#a::before{content:'';position:absolute;position-area:bottom;\
         width:10px;height:10px}</style>\
         <div id=a style='position:absolute;left:50px;top:30px;width:40px;height:20px'></div>\
         <div id=b></div>",
    );
    // The element is the containing block here, so it is no anchor.
    let t = &p.out.tree;
    let own = |i: usize| t.offset_to(t.abs[i].id, NONE);
    assert_eq!(own(1), (50.0, 30.0));
    let p = page(
        "<style>#a::before{content:'';position:absolute;position-area:bottom;\
         width:10px;height:10px}</style>\
         <div id=a style='margin:30px 0 0 50px;width:40px;height:20px'></div>",
    );
    let t = &p.out.tree;
    let (x, y) = t.offset_to(t.abs[0].id, NONE);
    let a = p.rect("a");
    assert_eq!((x, y), (a.x + 15.0, a.y + 20.0));
}

/// Texts keep where their letters are where other boxes keep their first
/// child.
#[test]
fn anchors_after_texts() {
    let p = page(
        "<!DOCTYPE html><body style='margin:0'><p>x</p><p>more text</p>\
         <div id=a style='anchor-name:--a;width:40px;height:20px'></div>\
         <div id=b style='position:absolute;left:anchor(--a right, 5px);top:0;width:1px;\
         height:1px'></div>",
    );
    assert_eq!(p.rect("b").x, 40.0);
}

#[test]
fn updates_with_anchors() {
    let mut p = Live::new(
        "<!DOCTYPE html><body style='margin:0'>\
         <div id=a style='anchor-name:--a;width:40px;height:20px'></div>\
         <div id=b style='position:absolute;left:anchor(--a right, 5px);top:0;width:1px;\
         height:1px'></div>",
    );
    let set = |p: &mut Live, id: &str, style: &str| {
        p.change(|doc| {
            let named = |n: &lean_dom::NodeId| doc.attr_by_name(*n, "id") == Some(id);
            let node = doc.descendants(doc.root()).find(named).unwrap();
            let change = StyleChange::attribute(doc, node, "style");
            doc.set_attr(node, "style", style).unwrap();
            vec![change]
        })
    };
    let left = |p: &Live| {
        let t = &p.page.tree;
        t.offset_to(t.abs[0].id, NONE).0
    };
    assert_eq!(left(&p), 40.0);
    let out = set(&mut p, "a", "anchor-name:--a;width:70px;height:20px");
    assert_eq!((out, left(&p)), (Updated::Rebuilt, 70.0));
    assert_eq!(p.page.rebuilt_because(), Some("anchors"));
    assert_eq!(p.difference(), None);
    set(&mut p, "a", "width:70px;height:20px");
    assert_eq!(left(&p), 5.0);
    // Back to a page like any other, and to one with anchors.
    set(&mut p, "b", "position:absolute;left:9px;top:0");
    set(&mut p, "a", "anchor-name:--a;width:30px;height:20px");
    assert_eq!((p.page.tree.anchored, left(&p)), (false, 9.0));
    set(
        &mut p,
        "b",
        "position:absolute;left:anchor(--a right);top:0",
    );
    assert_eq!((p.page.tree.anchored, left(&p)), (true, 30.0));
    assert_eq!(p.difference(), None);
}

const ANCHORS: &[&str] = &[
    "position-try-fallbacks:flip-block",
    "position-try-fallbacks:flip-start flip-x,top left,flip-inline",
    "position-try:most-height flip-start,right",
    "position-try-fallbacks:--t,--t flip-start",
    "position-visibility:no-overflow anchor-valid;overflow:hidden;height:9px",
    "anchor-name:--a",
    "anchor-name:--a,--b",
    "anchor-name:--b",
    "anchor-scope:all",
    "anchor-scope:--a",
    "position:absolute;position-anchor:--a;position-area:top",
    "position:absolute;position-anchor:--b;position-area:self-start span-self-end",
    "position:fixed;position-anchor:--a;position-area:center span-all",
    "position:absolute;left:anchor(--a right);top:anchor(--b 1e30%, 3px)",
    "position:absolute;right:calc(anchor(--a start) * 1e30);width:anchor-size(--b)",
    "position:absolute;inset:anchor(--b outside, anchor(--a inside, 1e38px))",
    "position:absolute;justify-self:anchor-center;align-self:anchor-center;position-anchor:--a",
    "position:absolute;height:calc(anchor-size(--a) / 0);margin:anchor-size(--b, 9px)",
    "position:relative",
    "left:anchor(--a left);height:anchor-size(--a height, 20px)",
    "writing-mode:vertical-rl",
    "writing-mode:sideways-lr",
    "zoom:2",
    "display:contents",
    "direction:rtl",
];

#[test]
fn random_documents_with_anchors() {
    let mut rng = Random(0x6d2b_79f5_1234_5671);
    let props: Vec<&str> = PROPS
        .iter()
        .chain(ANCHORS)
        .chain(ANCHORS)
        .copied()
        .collect();
    for _ in 0..1500 {
        let rule =
            "<style>@position-try --t{inset:anchor(--a 1e38%,1%);margin:-1e38px;width:9%}</style>";
        let html = format!("<!DOCTYPE html>{rule}{}", random_html(&mut rng, &props, 40));
        let p = std::panic::catch_unwind(|| survives(&html)).unwrap_or_else(|_| panic!("{html}"));
        for b in &p.out.tree.boxes {
            let h = if b.kind == Kind::Text { 0.0 } else { b.h };
            let ok = [b.x, b.y, b.w, h].iter().all(|v| v.is_finite());
            assert!(ok && b.w >= 0.0 && h >= 0.0, "{b:?} in {html}");
        }
    }
}

#[test]
fn other_places_to_try() {
    for (own, want) in [
        (
            "position-area:top;height:150px;position-try-fallbacks:top,top,top,top,top,top,top,top,top,top,top,top,top,top,top,top,bottom",
            [115.0, 120.0, 10.0, 150.0],
        ),
        // There is room, there is none, and there is nowhere any.
        (
            "position-area:top;height:50px;position-try-fallbacks:flip-block",
            [115.0, 50.0, 10.0, 50.0],
        ),
        (
            "position-area:top;height:150px;position-try-fallbacks:flip-block",
            [115.0, 120.0, 10.0, 150.0],
        ),
        (
            "position-area:top;height:290px;position-try-fallbacks:flip-block",
            [115.0, 0.0, 10.0, 290.0],
        ),
        (
            "right:anchor(left);top:anchor(top);width:200px;position-try-fallbacks:flip-inline",
            [140.0, 100.0, 200.0, 10.0],
        ),
        // First up and down, then the axes.
        (
            "bottom:anchor(top);left:anchor(left);width:20px;height:110px;\
             position-try-fallbacks:flip-block flip-start",
            [140.0, 100.0, 110.0, 20.0],
        ),
        // The margins count, and go along.
        (
            "bottom:anchor(top);left:0;height:95px;margin-bottom:10px;\
             position-try-fallbacks:flip-y",
            [0.0, 130.0, 10.0, 95.0],
        ),
        (
            "position-area:top;height:150px;position-try-fallbacks:right,bottom",
            [140.0, 35.0, 10.0, 150.0],
        ),
        (
            "position-area:top;height:150px;position-try:most-width right,bottom",
            [115.0, 120.0, 10.0, 150.0],
        ),
        // No anchor is needed.
        (
            "left:-20px;top:5px;position-try-fallbacks:flip-x,flip-y,flip-start",
            [-20.0, 5.0, 10.0, 10.0],
        ),
    ] {
        let p = two("", own);
        at(&p, "b", want);
    }
    // Percentages are of the other side then.
    let own = "right:350px;top:5px;margin-left:30px;width:10%;\
         position-try-fallbacks:flip-x,flip-start";
    at(&two("height:500px", own), "b", [5.0, 100.0, 10.0, 50.0]);
}

/// The corner and the size of a box that has to go where the rule `--r` says,
/// next to an anchor of 60 x 70 at 150, 150.
fn ruled(around: &str, rule: &str, flips: &str) -> [f32; 4] {
    let p = page(&format!(
        "<style>@position-try --r {{ {rule} }}</style>\
         <div style='position:relative;width:400px;height:400px;{around}'>\
         <div style='anchor-name:--a;position:absolute;left:150px;top:150px;\
         width:60px;height:70px'></div>\
         <div id=b style='position-anchor:--a;position:absolute;left:99999px;\
         right:0;width:30px;height:40px;position-try-fallbacks:--r {flips}'></div></div>"
    ));
    let r = p.rect("b");
    [r.x, r.y, r.width, r.height]
}

#[test]
fn seventeenth_named_fallback() {
    let absent = "--missing,".repeat(16);
    let p = page(&format!(
        "<style>@position-try --fits {{ left:10px }}</style>\
         <div id=b style='position:absolute;left:99999px;top:0;width:30px;height:40px;\
         position-try-fallbacks:{absent}--fits'></div>"
    ));
    assert_eq!(p.rect("b").x, 10.0);
}

#[test]
fn rules_for_places_to_try() {
    let rule = "inset:auto;left:10px;top:20px";
    for (flips, want) in [
        ("", [10.0, 20.0, 30.0, 40.0]),
        ("flip-block", [10.0, 340.0, 30.0, 40.0]),
        ("flip-x", [360.0, 20.0, 30.0, 40.0]),
        ("flip-start", [20.0, 10.0, 40.0, 30.0]),
        ("flip-start flip-block", [20.0, 360.0, 40.0, 30.0]),
        ("flip-inline flip-start", [20.0, 360.0, 40.0, 30.0]),
        ("flip-block flip-start", [340.0, 10.0, 40.0, 30.0]),
        ("flip-x flip-start flip-y", [20.0, 10.0, 40.0, 30.0]),
        ("flip-start flip-x flip-y", [340.0, 360.0, 40.0, 30.0]),
    ] {
        assert_eq!(ruled("", rule, flips), want, "{flips}");
    }
    let rtl = ruled("direction:rtl", rule, "flip-start");
    assert_eq!(rtl, [340.0, 360.0, 40.0, 30.0]);
    let down = ruled("writing-mode:vertical-lr", rule, "flip-inline");
    assert_eq!(down, [10.0, 340.0, 30.0, 40.0]);
    // The same as another rule without flips.
    let same = |around: &str, rule: &str, flips: &str, plain: &str| {
        let of = |rule: &str, flips| ruled(around, &format!("inset:auto;{rule}"), flips);
        assert_eq!(of(rule, flips), of(plain, ""), "{rule} {flips}");
    };
    for (rule, flips, plain) in [
        ("right:anchor(left)", "flip-inline", "left:anchor(right)"),
        (
            "bottom:anchor(start)",
            "flip-block flip-x",
            "top:anchor(bottom)",
        ),
        ("left:anchor(10%)", "flip-x", "right:anchor(90%)"),
        (
            "inset:0;justify-self:start;align-self:end",
            "flip-x flip-y",
            "inset:0;justify-self:end;align-self:start",
        ),
        (
            "inset:0;justify-self:left;align-self:self-end",
            "flip-x",
            "inset:0;justify-self:right;align-self:self-end",
        ),
        (
            "position-area:left top",
            "flip-block",
            "position-area:left bottom",
        ),
        (
            "position-area:span-left span-top",
            "flip-x flip-y",
            "position-area:span-right span-bottom",
        ),
        (
            "position-area:x-start y-end",
            "flip-inline",
            "position-area:x-end y-end",
        ),
    ] {
        same("", rule, flips, plain);
        same("writing-mode:vertical-rl", rule, "", rule);
    }
    // Both axes of a square, from the right on.
    let square = "width:30px;height:30px";
    same(
        "direction:rtl",
        &format!("{square};inset:0;justify-self:start;align-self:center"),
        "flip-start",
        &format!("{square};inset:0;justify-self:center;align-self:start"),
    );
    same(
        "",
        &format!("{square};position-area:right top"),
        "flip-start",
        &format!("{square};position-area:left bottom"),
    );
    // No such rule.
    let p = two(
        "",
        "left:-5px;right:0;position-try-fallbacks:--none,--none flip-x",
    );
    at(&p, "b", [-5.0, 0.0, 10.0, 10.0]);
}

fn node(p: &Live, id: &str) -> lean_dom::NodeId {
    let named = |n: &lean_dom::NodeId| p.doc.attr_by_name(*n, "id") == Some(id);
    p.doc.descendants(p.doc.root()).find(named).unwrap()
}

/// The corner of the box of an element, with nothing around it scrolled.
fn corner(p: &Live, id: &str) -> [f32; 2] {
    let r = p.page.node_rect(node(p, id)).unwrap();
    [r.x, r.y]
}

fn scroll(p: &mut Live, id: &str, x: f32, y: f32) {
    let node = node(p, id);
    p.page.scroll_to(node, Point::new(x, y));
}

/// A box of 200 x 200 that scrolls, with an anchor of 40 x 20 at 0, 100.
const SCROLLER: &str = "<!DOCTYPE html><body style='margin:0'>\
     <div id=s style='overflow:scroll;width:200px;height:200px'>\
     <div style='width:900px;height:100px'></div>\
     <div id=a style='anchor-name:--a;width:40px;height:20px'></div>\
     <div style='height:900px'></div></div>";

const TIED: &str = "position-anchor:--a;width:10px;height:10px;position:absolute";

#[test]
fn boxes_follow_anchors_that_are_scrolled() {
    let mut p = Live::new(&format!(
        "{SCROLLER}\
         <div id=b style='{TIED};left:anchor(right);top:anchor(bottom);anchor-name:--b'></div>\
         <div id=c style='position:fixed;top:anchor(--a bottom);left:7px;width:1px;\
         height:1px'></div>\
         <div id=d style='{TIED};left:anchor(right);top:3px'></div>\
         <div id=e style='{TIED};position-anchor:--b;position-area:bottom right'></div>\
         <div id=f style='{TIED};top:0;left:0;right:0;justify-self:anchor-center'></div>"
    ));
    let all = |p: &Live| ["b", "c", "d", "e", "f"].map(|id| corner(p, id));
    let still = [[40.0, 120.0], [7.0, 120.0], [40.0, 3.0], [50.0, 130.0]];
    assert_eq!(all(&p)[..4], still);
    let middle = corner(&p, "f");
    scroll(&mut p, "s", 30.0, 50.0);
    // Only those that have a usual anchor, and only where they are about it.
    let moved = [[10.0, 70.0], [7.0, 120.0], [10.0, 3.0], [20.0, 80.0]];
    assert_eq!(all(&p)[..4], moved);
    assert_eq!(corner(&p, "f"), [middle[0] - 30.0, 0.0]);
    assert!(!p.page.wants_update());
    // The next layout puts them at the same places.
    let change = |p: &mut Live| {
        let c = node(p, "c");
        p.change(|doc| {
            let change = StyleChange::attribute(doc, c, "class");
            doc.set_attr(c, "class", "x").unwrap();
            vec![change, StyleChange::inserted(c)]
        })
    };
    assert_eq!(change(&mut p), Updated::Rebuilt);
    assert_eq!(all(&p)[..4], moved);
    assert_eq!(p.difference(), None);
    // No further than there is.
    scroll(&mut p, "s", 0.0, 1e30);
    let end = p.page.scroll_boxes()[0].offset.y;
    assert_eq!(corner(&p, "b"), [40.0, 120.0 - end]);
    scroll(&mut p, "s", f32::NAN, 0.0);
    scroll(&mut p, "s", 0.0, 0.0);
    assert_eq!(all(&p)[..4], still);
}

#[test]
fn boxes_follow_anchors_on_the_page() {
    let mut p = Live::new(&format!(
        "<!DOCTYPE html><body style='margin:0;height:3000px'>\
         <div style='height:100px'></div>\
         <div style='anchor-name:--a;width:40px;height:20px'></div>\
         <div style='anchor-name:--f;position:fixed;top:9px;left:0;width:1px;height:1px'></div>\
         <div id=b style='{TIED};position:fixed;position-area:right'></div>\
         <div id=c style='{TIED};left:0;top:anchor(bottom)'></div>\
         <div id=d style='{TIED};position-anchor:--f;left:0;top:anchor(bottom)'></div>"
    ));
    let all = |p: &Live| ["b", "c", "d"].map(|id| corner(p, id)[1]);
    assert_eq!(all(&p), [105.0, 120.0, 10.0]);
    assert!(p.page.scroll_page(Point::new(0.0, 60.0)));
    assert_eq!(all(&p), [45.0, 120.0, 70.0]);
    assert!(!p.page.scroll_page(Point::new(0.0, 60.0)));
    let b = node(&p, "b");
    p.change(|doc| {
        let change = StyleChange::attribute(doc, b, "class");
        doc.set_attr(b, "class", "x").unwrap();
        vec![change, StyleChange::inserted(b)]
    });
    assert_eq!(all(&p), [45.0, 120.0, 70.0]);
    assert_eq!(p.difference(), None);
}

#[test]
fn other_places_after_scrolling() {
    let mut p = Live::new(&format!(
        "{}<div id=b style='{TIED};left:anchor(left);bottom:anchor(top);\
         position-try-fallbacks:flip-block'></div>\
         <div id=c style='{TIED};left:anchor(left);bottom:anchor(top);\
         position-try-fallbacks:flip-inline'></div></div>",
        SCROLLER.replacen(
            "<div id=s",
            "<div style='position:relative;width:200px'><div id=s",
            1
        )
    ));
    let y = |p: &Live| corner(p, "b")[1];
    let update = |p: &mut Live| p.change(|_| Vec::new());
    assert_eq!(y(&p), 90.0);
    scroll(&mut p, "s", 0.0, 90.0);
    assert_eq!((y(&p), p.page.wants_update()), (0.0, false));
    assert_eq!(update(&mut p), Updated::Nothing);
    scroll(&mut p, "s", 0.0, 95.0);
    assert_eq!((y(&p), p.page.wants_update()), (-5.0, true));
    assert_eq!(update(&mut p), Updated::Rebuilt);
    assert_eq!((y(&p), p.page.wants_update()), (25.0, false));
    assert_eq!(p.difference(), None);
    // It stays there as long as it fits.
    scroll(&mut p, "s", 0.0, 50.0);
    assert_eq!((y(&p), p.page.wants_update()), (70.0, false));
    // The other one fits nowhere, but that is not tried again and again.
    scroll(&mut p, "s", 0.0, 400.0);
    assert_eq!((y(&p), p.page.wants_update()), (-280.0, true));
    update(&mut p);
    assert!(!p.page.wants_update());
    scroll(&mut p, "s", 0.0, 400.0);
    assert!(!p.page.wants_update());
}

#[test]
fn places_in_what_is_scrolled() {
    // The containing block scrolls itself: what is seen of it counts.
    let mut p = Live::new(&format!(
        "{}<div id=b style='{TIED};left:0;top:anchor(bottom);\
         position-try-fallbacks:flip-block'></div></div>",
        SCROLLER
            .replacen(
                "<div id=s style='",
                "<div id=s style='position:relative;",
                1
            )
            .replacen("height:100px", "height:180px", 1)
            .trim_end_matches("</div>")
    ));
    let y = |p: &Live| corner(p, "b")[1];
    assert_eq!(y(&p), 170.0);
    scroll(&mut p, "s", 0.0, 100.0);
    assert_eq!((y(&p), p.page.wants_update()), (170.0, false));
    scroll(&mut p, "s", 0.0, 175.0);
    assert!(p.page.wants_update());
    p.change(|_| Vec::new());
    assert_eq!(y(&p), 200.0);
    assert_eq!(p.difference(), None);
}

#[test]
fn boxes_without_their_anchors_do_not_show() {
    let mut p = Live::new(&format!(
        "{SCROLLER}\
         <div id=b style='{TIED};position-area:right'><p id=k style='position:absolute;\
         z-index:1;left:0;top:0;margin:0;width:9px;height:60px'></p></div>\
         <div id=c style='{TIED};position-area:right;position-visibility:always'></div>\
         <div id=d style='{TIED};top:anchor(--a top);left:anchor(--b left, 90px);\
         position-anchor:--none;position-visibility:anchor-valid'></div>\
         <div id=e style='{TIED};top:anchor(top, 8px);position-anchor:--none;\
         position-visibility:anchor-valid'></div>\
         <div id=f style='{TIED};top:0;left:0;width:801px;\
         position-visibility:no-overflow'></div>"
    ));
    let unseen = |p: &Live| {
        let is = |id: &&str| p.page.is_unseen(node(p, id));
        ["b", "c", "d", "e", "f"]
            .into_iter()
            .filter(is)
            .collect::<String>()
    };
    let hit = |p: &Live| {
        let view = Rect::new(0.0, 0.0, 800.0, 600.0);
        let at = Point::new(44.0, 20.0);
        let hit = p.page.hit_test(&p.doc, &crate::tests::fonts(), view, at);
        hit.map(|h| h.node)
    };
    assert_eq!(unseen(&p), "ef");
    scroll(&mut p, "s", 0.0, 90.0);
    assert_eq!(unseen(&p), "ef");
    assert_eq!(corner(&p, "c"), [40.0, 15.0]);
    assert_eq!(hit(&p), Some(node(&p, "k")));
    scroll(&mut p, "s", 0.0, 121.0);
    assert_eq!(unseen(&p), "bef");
    // Nor does what is in them.
    assert_ne!(hit(&p), Some(node(&p, "k")));
    scroll(&mut p, "s", 0.0, 0.0);
    assert_eq!(unseen(&p), "ef");
}

#[test]
fn random_scrolling_with_anchors() {
    let mut rng = Random(0x1b87_3593_cc9e_2d51);
    let props: Vec<&str> = PROPS
        .iter()
        .chain(ANCHORS)
        .chain(ANCHORS)
        .copied()
        .collect();
    for round in 0..200 {
        let body = random_html(&mut rng, &props, 30);
        let html = format!("{SCROLLER}<div style='overflow:hidden;height:90px'>{body}</div>{body}");
        let mut p = Live::new(&html);
        for _ in 0..3 {
            let mut far = || rng.below(300) as f32 - 50.0;
            for s in p.page.scroll_boxes() {
                p.page.scroll_to(s.node, Point::new(far(), far()));
            }
            p.page.scroll_page(Point::new(far(), far()));
            for b in &p.page.tree.boxes {
                assert!(b.x.is_finite() && b.y.is_finite(), "{round}: {html}");
            }
            let a = node(&p, "a");
            p.change(|doc| {
                let change = StyleChange::attribute(doc, a, "class");
                doc.set_attr(a, "class", "x").unwrap();
                vec![change, StyleChange::inserted(a)]
            });
            assert_eq!(p.difference(), None, "{round}: {html}");
        }
    }
}

/// None of these may take longer with the square of its size.
#[test]
fn many_anchors() {
    let start = std::time::Instant::now();
    const N: usize = 5000;
    // One name for all, and a box that looks for it in each of them.
    let one = "<div style='anchor-name:--a;position:relative'>x<i style='position:absolute;\
         left:anchor(--a right, 1px);position-anchor:--a;position-area:top'></i></div>";
    survives(&one.repeat(N));
    // None of them fits: all are inside of boxes that come later.
    let ask = "<i style='position:absolute;left:anchor(--a right, 1px)'></i>";
    let name = "<b style='position:absolute;anchor-name:--a'></b>";
    survives(&(ask.repeat(N) + &name.repeat(N)));
    // A name for each, and each asks for the one before.
    let chain: String = (1..N)
        .map(|i| {
            format!(
                "<i style='position:absolute;anchor-name:--a{i};left:anchor(--a{} right, 1px)'></i>",
                i - 1
            )
        })
        .collect();
    survives(&chain);
    // Many names on many boxes, and many questions.
    let names: Vec<String> = (0..64).map(|i| format!("--n{i}")).collect();
    let sum: Vec<String> = (0..64)
        .map(|i| format!("anchor(--n{i} left, 1px)"))
        .collect();
    survives(&format!(
        "<style>p{{anchor-name:{}}}i{{position:absolute;left:calc({})}}</style>{}{}",
        names.join(","),
        sum.join(" + "),
        "<p>".repeat(500),
        "<i></i>".repeat(500)
    ));
    // Scopes and containing blocks inside of each other.
    let deep = "<div style='anchor-scope:--b;position:absolute;anchor-name:--a;\
         top:anchor(--a bottom)'>";
    survives(&deep.repeat(3000));
    let took = start.elapsed().as_secs();
    assert!(took < 60, "{took} s");
}

/// All rows count, not only the last ones, and also with the box that asks in
/// front of its anchor.
#[test]
fn an_anchor_behind_the_box_in_many_rows() {
    let row = |i: usize| {
        format!(
            "<div style='position:relative;height:20px'>\
             <i id=t{i} style='position:absolute;left:anchor(--x right, 1px);top:0'></i>\
             <b style='anchor-name:--x;display:inline-block;width:30px;height:5px'></b></div>"
        )
    };
    let p = page(&(0..200).map(row).collect::<String>());
    for i in [0, 100, 135, 199] {
        assert_eq!(p.rect(&format!("t{i}")).x, 30.0, "row {i}");
    }
}

/// A name in a shadow tree means nothing outside of it, and the other way
/// round.
#[test]
fn names_of_shadow_trees() {
    let doc = crate::random::with_shadow_trees(
        "<!DOCTYPE html><style>body{margin:0}</style><body>\
         <p style='anchor-name:--a;width:10px;height:5px;margin:0'></p>\
         <i id=b style='position:absolute;top:0;left:anchor(--a right, 1px)'></i>\
         <div><template shadowrootmode=open>\
         <p style='anchor-name:--a;width:70px;height:5px;margin:0'></p>\
         <i id=c style='position:absolute;top:0;left:anchor(--a right, 1px)'></i>\
         <slot></slot></template>\
         <i id=d style='position:absolute;top:0;left:anchor(--a right, 1px)'></i></div>",
    );
    let p = crate::tests::lay_out(doc);
    let x = |id: &str| p.rect(id).x;
    assert_eq!([x("b"), x("c"), x("d")], [10.0, 70.0, 10.0]);
}

fn timed(what: &str, html: &str) {
    let start = std::time::Instant::now();
    survives(html);
    let took = start.elapsed();
    assert!(took.as_secs() < 5, "{what}: {took:?}");
}

/// 64 names on each of many boxes, in 64 elements with other names in their
/// `anchor-scope`.
#[test]
fn scopes_times_names() {
    let names = |w: &str| {
        (0..64)
            .map(|i| format!("--{w}{i}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    timed(
        "scopes",
        &format!(
            "<style>u{{anchor-scope:{}}}b{{anchor-name:{}}}i{{position:absolute;left:anchor(--n0 left, 1px)}}</style>\
             {}<i></i>{}",
            names("s"),
            names("n"),
            "<u>".repeat(64),
            "<b></b>".repeat(16_000)
        ),
    );
}

#[test]
fn long_names() {
    timed(
        "long names",
        &format!(
            "<style>b{{anchor-name:--{}}}i{{position:absolute;left:anchor(--x left, 1px)}}</style><i></i>{}",
            "n".repeat(1 << 20),
            "<b></b>".repeat(20_000)
        ),
    );
}

/// Each box works out a long calculation for itself, but keeps only a length.
#[test]
fn long_calculations() {
    const BOXES: usize = 5000;
    let row = format!("min({})", vec!["min(1%,2px)"; 15].join(","));
    let all = format!("min({})", vec![row; 15].join(","));
    timed(
        "calculations",
        &format!(
            "<style>i{{position:absolute;left:calc(anchor(--a left, 1px) + {all})}}</style>\
             <p style='anchor-name:--a'></p>{}",
            "<i></i>".repeat(BOXES)
        ),
    );
}
