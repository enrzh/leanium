//! Behaviour of the cascade and the computed values.

use std::cell::RefCell;
use std::rc::Rc;

use lean_dom::{parse_html, Document, NodeId};
use lean_style::*;

struct Page {
    doc: Document,
    map: StyleMap,
}

impl Page {
    fn new(html: &str) -> Page {
        // A doctype keeps the page out of quirks mode.
        Page::with(
            &format!("<!doctype html>{html}"),
            &StyleContext::new(1000.0, 500.0),
        )
    }
    fn with(html: &str, cx: &StyleContext) -> Page {
        let doc = parse_html(html.as_bytes(), Some("utf-8"));
        let map = compute_styles(&doc, cx);
        Page { doc, map }
    }
    /// The element with the id, or the first one with the tag.
    fn node(&self, name: &str) -> NodeId {
        let all = || self.doc.descendants(self.doc.root());
        all()
            .find(|&n| self.doc.attr_by_name(n, "id") == Some(name))
            .or_else(|| all().find(|&n| self.doc.tag_name(n) == Some(name)))
            .unwrap_or_else(|| panic!("no element {name}"))
    }
    fn style(&self, name: &str) -> Rc<ComputedStyle> {
        self.map.get(self.node(name)).unwrap().clone()
    }
}

/// The style of `<div id=x>` with these declarations in its attribute.
fn inline(decls: &str) -> Rc<ComputedStyle> {
    Page::new(&format!(
        "<div id=x style=\"{}\">",
        decls.replace('"', "&quot;")
    ))
    .style("x")
}

/// The style of `<div id=x class="a b"><p id=y>` under a sheet.
fn sheet(css: &str) -> Page {
    Page::new(&format!(
        "<style>{css}</style><div id=x class='a b'><p id=y>text</p></div>"
    ))
}

fn color(css: &str) -> Rgba {
    inline(&format!("color: rgb(1,2,3); color: {css}"))
        .text
        .color
}

const RED: Rgba = Rgba::rgb(255, 0, 0);
const GREEN: Rgba = Rgba::rgb(0, 128, 0);
const BLUE: Rgba = Rgba::rgb(0, 0, 255);
const PX: fn(f32) -> LengthPercentage = LengthPercentage::Px;

fn px(v: f32) -> LengthOrAuto {
    LengthOrAuto::Length(PX(v))
}

#[test]
fn style_record_is_small() {
    println!(
        "text {} layout {} visual {} rare {}",
        std::mem::size_of::<TextStyle>(),
        std::mem::size_of::<BoxStyle>(),
        std::mem::size_of::<VisualStyle>(),
        std::mem::size_of::<RareStyle>()
    );
    assert_eq!(
        std::mem::size_of::<ComputedStyle>(),
        5 * std::mem::size_of::<usize>()
    );
    // Groups: a regression here costs memory on every page.
    assert!(
        std::mem::size_of::<TextStyle>() <= 168,
        "{}",
        std::mem::size_of::<TextStyle>()
    );
    assert!(
        std::mem::size_of::<BoxStyle>() <= 328,
        "{}",
        std::mem::size_of::<BoxStyle>()
    );
    assert!(
        std::mem::size_of::<VisualStyle>() <= 232,
        "{}",
        std::mem::size_of::<VisualStyle>()
    );
    assert!(
        std::mem::size_of::<RareStyle>() <= 616,
        "{}",
        std::mem::size_of::<RareStyle>()
    );
}

// ----- scrolling -----

#[test]
fn scrolling() {
    let s = inline("");
    assert!(s.rare.scroll.is_none());
    assert_eq!(*s.scroll(), ScrollStyle::default());
    let s = inline(
        "scroll-behavior: smooth; overscroll-behavior: contain none; scroll-snap-type: both mandatory; \
         scroll-snap-align: start center; scroll-snap-stop: always; scroll-margin: 1px 2px 3px; \
         scroll-padding: 10% auto 4px; scrollbar-width: thin; scrollbar-gutter: stable both-edges",
    );
    let v = s.scroll();
    assert_eq!(v.scroll_behavior, ScrollBehavior::Smooth);
    assert_eq!(v.overscroll_behavior_x, OverscrollBehavior::Contain);
    assert_eq!(v.overscroll_behavior_y, OverscrollBehavior::None);
    assert_eq!(
        v.scroll_snap_type,
        SnapType {
            axis: SnapAxis::Both,
            mandatory: true
        }
    );
    assert_eq!(v.scroll_snap_align.block, SnapEdge::Start);
    assert_eq!(v.scroll_snap_align.inline, SnapEdge::Center);
    assert_eq!(v.scroll_snap_stop, SnapStop::Always);
    assert_eq!(
        [
            v.scroll_margin_top,
            v.scroll_margin_right,
            v.scroll_margin_bottom,
            v.scroll_margin_left
        ],
        [1.0, 2.0, 3.0, 2.0]
    );
    assert_eq!(
        v.scroll_padding_top,
        LengthOrAuto::Length(LengthPercentage::Percent(0.1))
    );
    assert_eq!(v.scroll_padding_left, LengthOrAuto::Auto);
    assert_eq!(v.scroll_padding_bottom, px(4.0));
    assert_eq!(v.scrollbar_width, ScrollbarWidth::Thin);
    assert_eq!(v.scrollbar_gutter, ScrollbarGutter::BothEdges);

    let s = inline("scroll-snap-type: y; scroll-snap-align: end; scroll-padding: -1px");
    let v = s.scroll();
    assert_eq!(v.scroll_snap_type.axis, SnapAxis::Y);
    assert!(!v.scroll_snap_type.mandatory);
    assert_eq!(v.scroll_snap_align.inline, SnapEdge::End);
    assert_eq!(v.scroll_padding_top, LengthOrAuto::Auto);

    let s = inline(
        "direction: rtl; scroll-margin-inline-start: 5px; scroll-padding-inline: 6px 7px; \
         writing-mode: vertical-rl; overscroll-behavior-inline: none; scroll-margin-block-start: 8px",
    );
    let v = s.scroll();
    assert_eq!((v.scroll_margin_bottom, v.scroll_margin_right), (5.0, 8.0));
    assert_eq!(v.scroll_padding_bottom, px(6.0));
    assert_eq!(v.scroll_padding_top, px(7.0));
    assert_eq!(v.overscroll_behavior_y, OverscrollBehavior::None);

    for bad in [
        "scroll-snap-type: none mandatory",
        "scroll-snap-type: mandatory",
        "scrollbar-gutter: both-edges",
        "scrollbar-gutter: auto both-edges",
        "scrollbar-gutter: both-edges auto",
        "scroll-margin: 5%",
        "scrollbar-width: 5px",
    ] {
        assert!(inline(bad).rare.scroll.is_none(), "{bad}");
    }
}

#[test]
fn scrollbar_colors_and_underlines_inherit() {
    let doc = lean_dom::parse_html(
        b"<div style='scrollbar-color: red currentcolor; text-underline-position: left under'><p>",
        None,
    );
    let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
    let p = doc
        .descendants(doc.root())
        .find(|n| doc.tag_name(*n) == Some("p"));
    let s = map.get(p.unwrap()).unwrap();
    let colors = s.fine().scrollbar_color.as_deref();
    assert_eq!(colors, Some(&[Color::Rgba(RED), Color::Current]));
    assert_eq!(s.text.text_underline_position, UnderlinePosition::UnderLeft);
    for (css, want) in [
        ("under", UnderlinePosition::Under),
        ("right", UnderlinePosition::Right),
        ("right from-font", UnderlinePosition::FromFontRight),
        ("auto", UnderlinePosition::Auto),
        ("auto left", UnderlinePosition::Auto),
        ("left right", UnderlinePosition::Auto),
        ("under under", UnderlinePosition::Auto),
    ] {
        let s = inline(&format!("text-underline-position: {css}"));
        assert_eq!(s.text.text_underline_position, want, "{css}");
    }
    assert_eq!(inline("scrollbar-color: red").fine().scrollbar_color, None);
}

// ----- user-agent defaults -----

#[test]
fn ua_defaults() {
    let p = Page::new(
        "<title>t</title><body><h1>x</h1><p>p<a href=/>l</a><a id=no>n</a><b><b id=bb>b</b></b>\
         <table><tr><th>h<td>c</table><ul><li>a<ul id=u2><li>b</ul></ul><pre>x</pre><script></script>",
    );
    let h1 = p.style("h1");
    assert_eq!(h1.text.font_size, 32.0);
    assert_eq!(h1.text.font_weight, 700);
    assert_eq!(h1.layout.margin_top, px(32.0 * 0.67));
    assert_eq!(h1.layout.display, Display::Block);
    assert_eq!(p.style("body").layout.margin_left, px(8.0));
    assert_eq!(p.style("p").layout.margin_top, px(16.0));
    let a = p.style("a");
    assert_eq!(a.text.color, Rgba::rgb(0, 0, 0xee));
    assert!(a.rare.text_decoration_line.underline);
    assert_eq!(a.text.cursor, Cursor::Pointer);
    assert_eq!(p.style("no").text.color, Rgba::BLACK);
    assert_eq!(p.style("bb").text.font_weight, 900);
    assert_eq!(p.style("table").layout.display, Display::Table);
    assert_eq!(
        p.style("table").text.border_spacing,
        BorderSpacing { x: 2.0, y: 2.0 }
    );
    assert_eq!(p.style("tbody").layout.display, Display::TableRowGroup);
    assert_eq!(p.style("tr").layout.display, Display::TableRow);
    let (td, th) = (p.style("td"), p.style("th"));
    assert_eq!(td.layout.display, Display::TableCell);
    assert_eq!(td.layout.vertical_align, VerticalAlign::Middle);
    assert_eq!(td.layout.padding_left, PX(1.0));
    assert_eq!(td.text.text_align, TextAlign::Start);
    assert_eq!(th.text.text_align, TextAlign::Center);
    assert_eq!(p.style("li").layout.display, Display::ListItem);
    assert_eq!(p.style("u2").text.list_style_type, ListStyleType::Circle);
    assert_eq!(p.style("u2").layout.margin_top, px(0.0));
    assert_eq!(p.style("pre").text.white_space, WhiteSpace::Pre);
    assert_eq!(p.style("pre").text.font_size, 13.0);
    assert_eq!(p.style("pre").layout.margin_top, px(13.0));
    for hidden in ["head", "title", "script"] {
        assert_eq!(p.style(hidden).layout.display, Display::None);
    }
    assert_eq!(p.map.get(p.doc.root()), None);
}

#[test]
fn monospace_follows_keyword_sizes_only() {
    let p = Page::new("<code id=a><span id=b style='font-family:serif'></span></code><div style='font-size:20px'><code id=c>");
    assert_eq!(p.style("a").text.font_size, 13.0);
    assert_eq!(p.style("b").text.font_size, 16.0);
    assert_eq!(p.style("c").text.font_size, 20.0);
}

/// `line-clamp` tells a number of lines from those that fit.
#[test]
fn limits_of_lines() {
    let of = |v: &str| {
        let s = inline(&format!("line-clamp: 9; line-clamp: {v}"));
        let x = s.extra();
        (
            x.line_clamp,
            x.block_ellipsis.as_deref().map(str::to_owned),
            x.continue_,
        )
    };
    let dots = || Some("\u{2026}".to_owned());
    use {Continue::*, MaxLines::*};
    assert_eq!(of("4"), (Count(4), dots(), Collapse));
    assert_eq!(of("auto"), (MaxLines::Auto, dots(), Collapse));
    assert_eq!(of("auto ellipsis 3"), (CountOrAuto(3), dots(), Collapse));
    assert_eq!(of("'x'"), (MaxLines::Auto, Some("x".into()), Collapse));
    assert_eq!(of("no-ellipsis 2 -webkit-legacy"), (Count(2), None, Legacy));
    assert_eq!(of("none"), (MaxLines::Auto, None, Normal));
    for wrong in [
        "0",
        "none 2",
        "3 4",
        "auto auto",
        "-webkit-legacy",
        "3 none",
    ] {
        assert_eq!(of(wrong).0, Count(9), "{wrong}");
    }
}

/// `lh` is a line of the element itself, wherever its height is declared, but
/// for the font and the line height it is one of the parent.
#[test]
fn heights_of_lines_are_a_unit() {
    let page = Page::new(
        "<style>html { font: 20px/30px serif } body { line-height: 2; font-size: 10px }
         #a { width: 2lh; height: 2rlh; font: 16px / 32px serif }
         #b { width: 2lh; line-height: 3lh; font-size: 1.5lh }
         #c { width: calc(1lh + 1px) }</style><p id=a><p id=b><p id=c>",
    );
    let width = |id: &str| page.style(id).layout.width.clone();
    assert_eq!(width("a"), Size::Length(PX(64.0)));
    assert_eq!(page.style("a").layout.height, Size::Length(PX(60.0)));
    let b = page.style("b");
    assert_eq!(
        (b.text.font_size, b.text.line_height),
        (30.0, LineHeight::Px(60.0))
    );
    assert_eq!(width("b"), Size::Length(PX(120.0)));
    assert_eq!(width("c"), Size::Length(PX(21.0)));
}

/// On the root element, for `line-height: normal`, in calculations inside of
/// others and in `calc-size()`.
#[test]
fn heights_of_lines_in_all_places() {
    let page = Page::new(
        "<style>html { font-size: 10px; line-height: 3; width: 2lh; height: 2rlh; min-width: calc(1lh + (2rlh - 1lh) / 2) }
         #a { font-size: 20px; line-height: normal; width: 1lh; height: calc(1px * 2 + max(1lh, calc(1rlh * 3)) - (1lh + 1px)) }
         #b { font-size: 40px; line-height: 0.5; width: calc-size(auto, size + 2lh + calc(1rlh / 3));
              height: calc-size(1lh, size * 2); min-height: calc(2 * calc(1lh + 1rlh)); zoom: 2 }
         #c { line-height: calc(1lh + 2rlh); width: 1lh; --x: 3lh; height: var(--x) }
         #d { line-height: 1e30; width: 1e30lh; height: calc(infinity * 1lh) }</style>
         <p id=a><p id=b><p id=c><p id=d>",
    );
    let root = &*page.style("html");
    let of = |s: &ComputedStyle, name: &str| property_value(s, name).unwrap();
    assert_eq!(of(root, "width"), "60px");
    assert_eq!(of(root, "height"), "60px");
    assert_eq!(of(root, "min-width"), "45px");
    let get = |id: &str, name: &str| of(&page.style(id), name);
    assert_eq!(get("a", "width"), "24px");
    assert_eq!(get("a", "height"), "67px");
    assert_eq!(get("b", "width"), "calc-size(auto, 50px + size)");
    // A length as the basis stays one in the computed value.
    assert_eq!(get("b", "height"), "calc-size(20px, 2 * size)");
    let height = page.style("b").layout.height.clone();
    assert_eq!(height.calc_size().unwrap().resolve(0.0, 0.0), 40.0);
    assert_eq!(get("b", "min-height"), "100px");
    assert_eq!(get("c", "line-height"), "90px");
    assert_eq!(get("c", "width"), "90px");
    assert_eq!(get("c", "height"), "270px");
    let Size::Length(LengthPercentage::Px(w)) = page.style("d").layout.width else {
        panic!("no length");
    };
    assert!(w.is_finite());

    // The root refers to the initial line for what decides about its own.
    let page = Page::new("<style>html { font-size: 2rlh; line-height: 1rlh; width: 1lh; height: 1rlh }</style><p id=a style='width: 1rlh'>");
    let root = &*page.style("html");
    assert_eq!(root.text.font_size, 38.4);
    assert_eq!(root.text.line_height, LineHeight::Px(19.2));
    assert_eq!(
        (of(root, "width"), of(root, "height")),
        ("19.2px".into(), "19.2px".into())
    );
    assert_eq!(of(&page.style("a"), "width"), "19.2px");
}

#[test]
fn quirks_tables_reset_fonts() {
    let html = "<div style='font-size:30px;font-weight:bold'><table><td id=c>x";
    let cx = StyleContext::new(800.0, 600.0);
    let quirks = Page::with(html, &cx).style("c");
    assert_eq!(
        (quirks.text.font_size, quirks.text.font_weight),
        (16.0, 400)
    );
    let standards = Page::new(html).style("c");
    assert_eq!(
        (standards.text.font_size, standards.text.font_weight),
        (30.0, 700)
    );
}

#[test]
fn quirks_mode_names_lengths_and_colors() {
    let p = Page::with(
        "<style>.FOO#BaR { width: 10; color: ff0000; line-height: 2 }</style><p class=foo id=bar>",
        &StyleContext::new(800.0, 600.0),
    );
    let s = p.style("bar");
    assert_eq!(s.layout.width, Size::Length(PX(10.0)));
    assert_eq!(s.text.color, RED);
    assert_eq!(s.text.line_height, LineHeight::Number(2.0));
    // Standards mode rejects both.
    let p =
        Page::new("<style>.FOO#BaR { color: red } #bar { width: 10 }</style><p class=foo id=bar>");
    assert_eq!(p.style("bar").text.color, Rgba::BLACK);
    assert_eq!(p.style("bar").layout.width, Size::Auto);
}

// ----- cascade -----

#[test]
fn specificity_and_order() {
    assert_eq!(
        sheet("p { color: red } p { color: blue }")
            .style("y")
            .text
            .color,
        BLUE
    );
    assert_eq!(
        sheet(".a p { color: red } p { color: blue }")
            .style("y")
            .text
            .color,
        RED
    );
    assert_eq!(
        sheet("#x { color: red } .a.b { color: blue }")
            .style("x")
            .text
            .color,
        RED
    );
    assert_eq!(
        sheet("#x { color: red } :where(#x) { color: blue }")
            .style("x")
            .text
            .color,
        RED
    );
    assert_eq!(
        sheet(":is(#x, .zz) { color: red } .a.b { color: blue }")
            .style("x")
            .text
            .color,
        RED
    );
    // The strongest matching selector of a list counts.
    assert_eq!(
        sheet("div, #x { color: red } .a { color: blue }")
            .style("x")
            .text
            .color,
        RED
    );
}

#[test]
fn importance_and_inline() {
    let css = "#x { color: red !important } #x { color: blue }";
    assert_eq!(sheet(css).style("x").text.color, RED);
    let page = |attr| {
        Page::new(&format!(
            "<style>p {{ color: red !important }}</style><p id=p style='{attr}'>"
        ))
    };
    assert_eq!(page("color: blue").style("p").text.color, RED);
    assert_eq!(page("color: blue ! important").style("p").text.color, BLUE);
    // An important UA rule beats authors.
    let p = Page::new("<style>input { display: block !important }</style><input type=hidden>");
    assert_eq!(p.style("input").layout.display, Display::None);
}

#[test]
fn importance_right_after_a_function() {
    let p = sheet(
        ":root { --a: 3px } #y { left: var(--a)!important; top: calc(1px + 1px)!important;
           color: rgb(1,2,3)!important; clip: rect(0,1px,1px,0)!important }
         #y { left: 0; top: 0; color: red; clip: auto }",
    );
    let s = p.style("y");
    assert_eq!((&s.layout.left, &s.layout.top), (&px(3.0), &px(2.0)));
    assert_eq!(s.text.color, Rgba::rgb(1, 2, 3));
    assert!(s.extra().clip.is_some());
    for bad in [
        "left: var(--a)!nope",
        "left: 1px!important!important",
        "left: !important",
    ] {
        assert_eq!(inline(bad).layout.left, LengthOrAuto::Auto, "{bad}");
    }
}

#[test]
fn layers() {
    let base = "@layer one, two; @layer two { p { color: blue } } @layer one { #y { color: red } }";
    assert_eq!(sheet(base).style("y").text.color, BLUE);
    assert_eq!(
        sheet(&format!("p {{ color: green }} {base}"))
            .style("y")
            .text
            .color,
        GREEN
    );
    let imp = "@layer one, two; @layer two { p { color: blue !important } } @layer one { p { color: red !important } }";
    assert_eq!(sheet(imp).style("y").text.color, RED);
    let nested = "@layer a { p { color: red } @layer b { p { color: blue } } }";
    assert_eq!(sheet(nested).style("y").text.color, RED);
}

#[test]
fn inheritance_and_wide_keywords() {
    let p = sheet("#x { color: red; border: 1px solid; margin: 7px } #y { margin: inherit }");
    let y = p.style("y");
    assert_eq!(y.text.color, RED);
    assert_eq!(y.visual.border_top_style, BorderStyle::None);
    assert_eq!(y.layout.margin_left, px(7.0));
    let y =
        sheet("#x { color: red } #y { color: initial; margin: unset; display: revert }").style("y");
    assert_eq!(y.text.color, Rgba::BLACK);
    assert_eq!(y.layout.margin_top, px(0.0));
    assert_eq!(y.layout.display, Display::Block);
    let y = sheet(
        "#x { color: red } p { color: blue } #y { color: unset; margin-top: 3px; margin: revert }",
    )
    .style("y");
    assert_eq!(y.text.color, RED);
    assert_eq!(y.layout.margin_top, px(16.0));
    let y = sheet("#y { all: initial }").style("y");
    assert_eq!(y.layout.display, Display::Inline);
    let y = sheet("p { color: green } @layer l { p { color: blue } } p { color: revert-layer }")
        .style("y");
    assert_eq!(y.text.color, BLUE);
}

#[test]
fn selectors() {
    let page = |sel: &str| {
        let html = format!(
            "<style>{sel} {{ color: red }}</style><body><ul id=ul data-k='A b' lang=en-US><li id=l1>1<li id=l2 class=c>2\
             <li id=l3><i id=e></i></ul><a id=a href=x>l</a><input id=in checked disabled>"
        );
        Page::new(&html)
    };
    let red = |sel: &str, id: &str| page(sel).style(id).text.color == RED;
    for (sel, yes, no) in [
        ("li:first-child", "l1", "l2"),
        ("li:last-child", "l3", "l2"),
        ("li:nth-child(2n)", "l2", "l3"),
        ("li:nth-last-child(1)", "l3", "l1"),
        ("li:nth-child(1 of .c)", "l2", "l1"),
        ("li:not(.c)", "l1", "l2"),
        ("i:only-child", "e", "l1"),
        ("i:empty", "e", "l1"),
        ("li + li", "l2", "l1"),
        ("li ~ li", "l3", "l1"),
        ("ul > li", "l1", "a"),
        ("li:has(i)", "l3", "l1"),
        ("li:has(+ .c)", "l1", "l2"),
        ("[data-k~=b]", "ul", "a"),
        ("[data-k^='a' i]", "ul", "a"),
        (":link", "a", "l1"),
        (":any-link:not(:hover):not(:focus)", "a", "l1"),
        ("li:lang(en)", "l1", "a"),
        ("LI.c", "l2", "l1"),
        (":root", "html", "none"),
    ] {
        assert!(red(sel, yes), "{sel} should match {yes}");
        if no != "none" {
            assert!(!red(sel, no), "{sel} should not match {no}");
        }
    }
    // States are not tracked; unknown selectors drop the rule.
    for sel in [
        ":hover",
        "input:checked",
        "input:disabled",
        "li:frob, li",
        "li::frob, li",
        "li::-webkit-x",
    ] {
        let p = page(sel);
        assert!(
            ["l1", "in"].iter().all(|i| p.style(i).text.color != RED),
            "{sel}"
        );
    }
    // A bad selector inside :is() does not.
    assert!(red(":is(:frob, li)", "l1"));
}

/// The elements with an id that a selector matches.
fn matched(html: &str, selector: &str) -> String {
    let p = Page::new(&format!("<style>{selector} {{ top: 1px }}</style>{html}"));
    let all = p.doc.descendants(p.doc.root());
    let hit = |n: &NodeId| p.map.get(*n).is_some_and(|s| s.layout.top == px(1.0));
    all.filter(hit)
        .filter_map(|n| p.doc.attr_by_name(n, "id"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn directions() {
    let html = "<p id=a>x<p id=b dir=rtl><i id=c>x</i><i id=d dir=nonsense>x</i><i id=e dir=ltr>x</i></p>\
                <p id=f dir=auto><i dir=ltr>x</i><script>x</script> 1 \u{5d0}</p><p id=g dir=auto>x \u{5d0}</p>\
                <bdi id=h>\u{627}</bdi><input id=i dir=auto value=\u{5d0}>";
    assert_eq!(matched(html, "[id]:dir(rtl)"), "b c d f h i");
    assert_eq!(matched(html, "[id]:dir(ltr)"), "a e g");
    assert_eq!(matched(html, "[id]:not(:dir(x))"), "a b c d e f g h i");
    let p = Page::new(html);
    let rtl = |id| p.style(id).text.direction == Direction::Rtl;
    assert!(rtl("f") && rtl("h") && !rtl("g") && !rtl("a"));
}

#[test]
fn languages() {
    let html = "<p id=a lang=de-Latn-DE-1996><p id=b lang=de><p id=c lang=fr-CH><p id=d lang=''><p id=e lang=de-x-DE>";
    for (range, ids) in [
        ("de", "a b e"),
        ("\"de\"", "a b e"),
        ("'*-DE'", "a"),
        ("\\*-CH", "c"),
        ("'de-DE'", "a"),
        ("de-latn", "a"),
        ("''", "d"),
        ("'*'", "a b c e"),
        ("fr, 'de-DE'", "a c"),
    ] {
        assert_eq!(
            matched(html, &format!("[id]:lang({range})")),
            ids,
            "{range}"
        );
    }
}

#[test]
fn headings() {
    let html = "<h1 id=a></h1><h2 id=b></h2><section headingoffset=1><h1 id=c></h1><h6 id=d></h6>\
                <h1 id=e headingreset></h1></section><p id=f></p>";
    assert_eq!(matched(html, "[id]:heading"), "a b c d e");
    assert_eq!(matched(html, "[id]:heading(2)"), "b c");
    assert_eq!(matched(html, "[id]:heading(1, 7)"), "a d e");
}

#[test]
fn what_is_supported() {
    for (name, value, yes) in [
        ("display", "grid", true),
        ("display", "grid-lanes", true),
        ("display", "inline grid-lanes", true),
        ("flex-wrap", "wrap", true),
        ("flex-wrap", "balance", true),
        ("flex-wrap", "balance wrap-reverse", true),
        ("flex-wrap", "balance nowrap", false),
        ("flex-flow", "row balance", true),
        ("color", "", false),
        ("--x", "", true),
        ("colour", "red", false),
    ] {
        assert_eq!(supports_property(name, value), yes, "{name}: {value}");
    }
    assert!(supports_condition(
        "(display: grid) and (not (display: grid-rows))"
    ));
    assert!(supports_condition("display: grid"));
    assert!(supports_condition("selector(:has(a))"));
    assert!(!supports_condition("selector(:frob)"));
    assert!(!supports_condition("("));
    assert!(supports_selector(":heading(1), a:lang('de') > b"));
    assert!(supports_selector("video:playing") && supports_selector("video:paused"));
    assert!(!supports_selector("a::frob") && !supports_selector("a,") && !supports_selector(""));
    assert!(is_style_rule("a > b { color: red }") && is_style_rule("a{"));
    for bad in [
        "[disabled{}",
        ":host-context{}",
        "a",
        "a{} b{}",
        "{}",
        "a:frob{}",
    ] {
        assert!(!is_style_rule(bad), "{bad}");
    }
}

#[test]
fn valid_selectors_do_not_break_their_rule() {
    let harmless = [
        ":host",
        ":host(.a)",
        ":host(.a) p",
        ":host-context(.dark) p",
        "::slotted(p)",
        "::slotted(p)::before",
        ":state(open)",
        ":defined:not(*)",
        "::part(label)",
        "::part(label):hover",
        ":focus-visible",
        ":placeholder-shown",
        ":read-only",
        ":dir(rtl)",
        ":lang(xx)",
        ":target-within",
        "p::marker",
        "::placeholder",
        "::selection",
        "::backdrop",
        "::file-selector-button",
        "::highlight(x)",
        "::view-transition",
        "::view-transition-group(root)",
        "::view-transition-old(*)",
        "::-webkit-scrollbar",
        "::-webkit-scrollbar-thumb:hover",
        "::details-content",
        "li::before::marker",
        ":is(:nonsense, ::before)",
        ":where()",
    ];
    for s in harmless {
        let p = sheet(&format!("#y, {s} {{ top: 1px }}"));
        assert_eq!(p.style("y").layout.top, px(1.0), "{s}");
        assert_eq!(p.style("x").layout.top, LengthOrAuto::Auto, "{s}");
        assert_eq!(p.map.dropped_css(), DroppedCss::default(), "{s}");
    }
    // Only the bad branch is dropped.
    for s in [":is(p, :nonsense)", ":where(:host, p)", ":not(:host, i)"] {
        let p = sheet(&format!("{s} {{ top: 1px }}"));
        assert_eq!(p.style("y").layout.top, px(1.0), "{s}");
    }
    for s in [
        "p, :nonsense",
        "p, ::nonsense",
        "p, ::-moz-x",
        "p, ::part()",
    ] {
        let p = sheet(&format!("{s} {{ top: 1px }}"));
        assert_eq!(p.style("y").layout.top, LengthOrAuto::Auto, "{s}");
        assert_eq!(p.map.dropped_css().rules, 1, "{s}");
    }
    let p = sheet(":root, :host { --a: 7px } p { top: var(--a) }");
    assert_eq!(p.style("y").layout.top, px(7.0));
}

#[test]
fn dropped_css_is_counted() {
    let p = sheet(
        "p::nope, a { color: red } b::nope { color: red }
         @unheard-of x { p { color: red } }
         p { zoom-zoom: 2; top: 1furlong; left: 1px; a:hover { color: red } }
         @media screen { p { zoom-zoom: 3 } }",
    );
    let d = p.map.dropped_css();
    assert_eq!((d.rules, d.at_rules, d.declarations), (2, 1, 3));
    let reasons: Vec<_> = d.reasons.iter().map(|r| (&*r.0, r.1)).collect();
    let want = [
        ("property zoom-zoom", 2),
        ("selector nope", 2),
        ("at-rule @unheard-of", 1),
        ("value top: 1furlong", 1),
    ];
    assert_eq!(reasons, want);
}

#[test]
fn pseudo_elements() {
    let p = sheet(
        "p { color: red } p::before { content: '[' attr(id); font-size: 2em } p:after { content: none }\
         .a::after { content: counter(n, upper-roman) url(x.png); display: block } #x::before { color: blue }\
         q::before { content: open-quote } p::first-line, p::marker, p::placeholder { color: blue }",
    );
    let y = p.node("y");
    let before = p.map.before(y).unwrap();
    assert_eq!(before.text.color, RED);
    assert_eq!(before.text.font_size, 32.0);
    assert_eq!(
        before.rare.content,
        Content::Items(Rc::new([
            ContentItem::String("[".into()),
            ContentItem::Attr("id".into())
        ]))
    );
    assert!(p.map.after(y).is_none());
    let x = p.node("x");
    assert!(p.map.before(x).is_none());
    assert_eq!(p.map.after(x).unwrap().layout.display, Display::Block);
    assert_eq!(p.style("y").text.color, RED);
}

// ----- values -----

#[test]
fn custom_properties() {
    let p = sheet(
        ":root { --c: red; --m: 1em 2em; --empty: ; --Case: blue }\
         #x { color: var(--c); margin: var(--m); --local: var(--c) }\
         #y { color: var(--none, var(--Case)); padding: 0 var(--m, 4px) 0; border: var(--bw, 2px) solid var(--local) }",
    );
    let (x, y) = (p.style("x"), p.style("y"));
    assert_eq!(x.text.color, RED);
    assert_eq!(x.layout.margin_left, px(32.0));
    assert_eq!(x.custom_property("--local"), Some("red"));
    assert_eq!(x.custom_property("--empty"), Some(""));
    assert_eq!(x.custom_property("--nope"), None);
    assert_eq!(y.text.color, BLUE);
    // `0 1em 2em 0` after substitution.
    assert_eq!(
        (&y.layout.padding_right, &y.layout.padding_bottom),
        (&PX(16.0), &PX(32.0))
    );
    assert_eq!(y.border_width().top, 2.0);
    assert_eq!(y.border_color().left, RED);
}

#[test]
fn invalid_and_cyclic_variables() {
    let p = sheet(
        "#x { color: red; --a: var(--b); --b: var(--a, 1px); --c: var(--c); --d: var(--a, blue) }\
         #y { color: green; color: var(--a); width: 5px; width: var(--c, 9px); background: var(--d); --d: initial;\
              height: 3px; height: var(--missing) }",
    );
    let (x, y) = (p.style("x"), p.style("y"));
    assert_eq!(x.custom_property("--a"), None);
    assert_eq!(x.custom_property("--b"), None);
    assert_eq!(x.custom_property("--d"), Some("blue"));
    // Invalid at computed-value time means `unset`, not the previous value.
    assert_eq!(y.text.color, RED);
    assert_eq!(y.layout.width, Size::Length(PX(9.0)));
    assert_eq!(y.layout.height, Size::Auto);
    assert_eq!(y.background_color(), Rgba::TRANSPARENT);
}

#[test]
fn variable_bombs_are_bounded() {
    let mut css = String::from("#x { --v0: aaaaaaaaaa;");
    for i in 1..60 {
        css.push_str(&format!(
            "--v{i}: var(--v{0}) var(--v{0}) var(--v{0});",
            i - 1
        ));
    }
    for i in 0..5000 {
        css.push_str(&format!("--c{i}: var(--c{});", i + 1));
    }
    css.push_str("content: var(--v59) }");
    sheet(&css).style("x");
}

/// Each text is within its limit, but not all of them together.
#[test]
fn many_large_variables_are_bounded() {
    let mut css = String::from("#x { --a0: aaaaaaaaaaaaaaa ;");
    for i in 1..16 {
        css.push_str(&format!("--a{i}: var(--a{0}) var(--a{0});", i - 1));
    }
    for i in 0..500 {
        css.push_str(&format!("--b{i}: var(--a15) x; --c{i}: var( --a15 );"));
    }
    css.push_str(
        "--small: 7px; --d: var(--small) } #y { width: var(--small); --e: 1 var(--small) }",
    );
    let p = sheet(&css);
    let x = p.style("x");
    let value = |name: String| x.custom_property(&name).map(str::len);
    let all = |c: char| {
        (0..500)
            .filter_map(|i| value(format!("--{c}{i}")))
            .sum::<usize>()
    };
    assert!(all('b') <= 32 << 20, "{}", all('b'));
    assert!((all('b') + all('c')) <= 33 << 20);
    // Elements without such texts have theirs.
    let y = p.style("y");
    assert_eq!(y.layout.width, Size::Length(PX(7.0)));
    assert_eq!(y.custom_property("--e"), Some("1 7px"));
}

/// What all elements keep has a limit as well.
#[test]
fn large_variables_of_many_elements_are_bounded() {
    let big = "a".repeat(500_000);
    let mut html = format!("<!doctype html><style>:root {{ --big: {big} }}</style>");
    for i in 0..400 {
        html.push_str(&format!(
            "<i style='--i{i}: 1; --own: {i} var(--big); --same: var(--big)'></i>"
        ));
    }
    let p = Page::with(&html, &StyleContext::new(1000.0, 500.0));
    let (mut own, mut same) = (0, 0);
    for n in p
        .doc
        .descendants(p.doc.root())
        .filter(|&n| p.doc.tag_name(n) == Some("i"))
    {
        let style = p.map.get(n).unwrap();
        own += style.custom_property("--own").map_or(0, str::len);
        same += usize::from(style.custom_property("--same").is_some());
    }
    assert!((64 << 20..=128 << 20).contains(&own), "{own}");
    // One text for all.
    assert_eq!(same, 400);
}

#[test]
fn calc() {
    let width = |v: &str| match &inline(&format!("font-size: 10px; width: {v}")).layout.width {
        Size::Length(l) => l.clone(),
        other => panic!("{v}: {other:?}"),
    };
    assert_eq!(width("calc(2 * (3px + 1em) - 6px / 2)"), PX(23.0));
    assert_eq!(width("calc(50% + 25%)"), LengthPercentage::Percent(0.75));
    assert_eq!(width("calc(100% - 20px)").resolve(200.0), 180.0);
    assert_eq!(width("min(50%, 300px)").resolve(1000.0), 300.0);
    assert_eq!(width("max(10px, 2em, 3px)"), PX(20.0));
    assert_eq!(width("clamp(10px, 50% - 5px, 100px)").resolve(60.0), 25.0);
    assert_eq!(width("calc(-1 * min(-10%, 5px))").resolve(100.0), 10.0);
    assert_eq!(width("calc(1px * infinity)"), PX(1e7));
    assert_eq!(width("calc(-5px)"), PX(0.0));
    for bad in [
        "calc(1px + 1)",
        "calc(1px * 1px)",
        "calc(1 / 1px)",
        "calc()",
        "calc(1px 2px)",
        "min()",
        "5",
        "-5px",
    ] {
        assert_eq!(
            inline(&format!("width: {bad}")).layout.width,
            Size::Auto,
            "{bad}"
        );
    }
    assert_eq!(
        inline("line-height: calc(1 + .5)").text.line_height,
        LineHeight::Number(1.5)
    );
}

#[test]
fn units() {
    let html = "<style>:root { font-size: 20px }</style><div id=x style='font-size: 2em; WIDTH: 1REM; height: 50vh;\
                min-width: 10vw; padding: 1in 72pt 1ex 1cm; line-height: 150%'><p id=y style='width: 10vmin'>";
    let p = Page::new(html);
    let x = p.style("x");
    assert_eq!(x.text.font_size, 40.0);
    assert_eq!(x.layout.width, Size::Length(PX(20.0)));
    assert_eq!(x.layout.height, Size::Length(PX(250.0)));
    assert_eq!(x.layout.min_width, Size::Length(PX(100.0)));
    assert_eq!(x.layout.padding_top, PX(96.0));
    assert_eq!(x.layout.padding_right, PX(96.0));
    assert_eq!(x.layout.padding_bottom, PX(20.0));
    assert_eq!(x.text.line_height, LineHeight::Px(60.0));
    assert_eq!(p.style("y").text.line_height, LineHeight::Px(60.0));
    assert_eq!(p.style("y").layout.width, Size::Length(PX(50.0)));
}

#[test]
fn colors() {
    assert_eq!(color("#f00"), RED);
    assert_eq!(color("#ff000080"), Rgba { a: 128, ..RED });
    assert_eq!(color("rgb(255 0 0 / 50%)"), Rgba { a: 128, ..RED });
    assert_eq!(color("rgba(100%, 0%, 0%, 1)"), RED);
    assert_eq!(color("hsl(120, 100%, 25.1%)"), GREEN);
    assert_eq!(color("hsl(240deg 100% 50%)"), BLUE);
    assert_eq!(color("hwb(0 0% 0%)"), RED);
    assert_eq!(color("oklch(0.628 0.2577 29.23)"), RED);
    assert_eq!(color("lab(54.29 80.8 69.89)"), RED);
    assert_eq!(color("color(srgb 1 0 0)"), RED);
    assert_eq!(
        color("color-mix(in srgb, red, blue 25%)"),
        Rgba::rgb(191, 0, 64)
    );
    assert_eq!(color("light-dark(red, blue)"), RED);
    assert_eq!(color("Transparent"), Rgba::TRANSPARENT);
    for bad in ["rgb(1)", "#ff", "nocolor", "rgb(1,2,3,4,5)", "hsl()"] {
        assert_eq!(color(bad), Rgba::rgb(1, 2, 3), "{bad}");
    }
    let s = inline("color: red; border: 1px solid; background: currentcolor");
    assert_eq!(s.border_color().top, RED);
    assert_eq!(s.visual.border_top_color, Color::Current);
    assert_eq!(s.background_color(), RED);
}

#[test]
fn color_mix_spaces() {
    // Reference values: CSS Color 5 examples and hand calculation.
    for (css, want) in [
        ("color-mix(in srgb, white, black)", (128, 128, 128)),
        ("color-mix(in srgb-linear, white, black)", (188, 188, 188)),
        ("color-mix(in xyz, white, black)", (188, 188, 188)),
        ("color-mix(in oklab, white, black)", (99, 99, 99)),
        ("color-mix(in lab, white, black)", (119, 119, 119)),
        ("color-mix(in hsl, red, lime)", (255, 255, 0)),
        ("color-mix(in hsl longer hue, red, lime)", (0, 0, 255)),
        ("color-mix(in hsl shorter hue, red, blue)", (255, 0, 255)),
        ("color-mix(in hsl increasing hue, red, blue)", (0, 255, 0)),
        ("color-mix(in hwb, white, blue)", (128, 128, 255)),
        ("color-mix(in oklch, blue 100%, white 0%)", (0, 0, 255)),
        ("color-mix(in lch, green, green)", (0, 128, 0)),
        ("color(xyz 0.9505 1 1.089)", (255, 255, 255)),
        ("color(xyz-d50 0.4361 0.2225 0.0139)", (255, 0, 0)),
    ] {
        let c = color(css);
        let near = |a: u8, b: u8| a.abs_diff(b) <= 1;
        assert!(
            near(c.r, want.0) && near(c.g, want.1) && near(c.b, want.2),
            "{css}: {c:?}"
        );
    }
    for bad in [
        "color-mix(in foo, red, blue)",
        "color-mix(in srgb longer hue, red, blue)",
    ] {
        assert_eq!(color(bad), Rgba::rgb(1, 2, 3), "{bad}");
    }
}

#[test]
fn nesting() {
    let p = sheet(
        "#x { color: red; p { color: green } & > #y { top: 1px } &.a { left: 2px } .none & { left: 9px }\
              > p { right: 3px } @media screen { bottom: 4px; p { bottom: 5px } } @media print { left: 8px } }",
    );
    let (x, y) = (p.style("x"), p.style("y"));
    assert_eq!((x.text.color, y.text.color), (RED, GREEN));
    assert_eq!((&y.layout.top, &y.layout.right), (&px(1.0), &px(3.0)));
    assert_eq!((&x.layout.left, &x.layout.bottom), (&px(2.0), &px(4.0)));
    assert_eq!(y.layout.bottom, px(5.0));
    // Declarations after a nested rule stay after it.
    let p = sheet("#x { color: red; & { color: green } color: blue; color: nonsense }");
    assert_eq!(p.style("x").text.color, BLUE);
    // `&` has the specificity of the strongest selector of the parent.
    let p = sheet("#nope, .a { & p { color: red } } .a.b p { color: blue }");
    assert_eq!(p.style("y").text.color, RED);
    // Lists, several levels, layers, and a pseudo-element.
    let p = sheet(
        ".q, .a { p, i { &:is(#y) { &::before { content: 'x'; color: blue } } }\
         @layer low { p { width: 1px } } @layer high { p { width: 2px } } }",
    );
    assert_eq!(p.map.before(p.node("y")).unwrap().text.color, BLUE);
    assert_eq!(p.style("y").layout.width, Size::Length(PX(2.0)));
    // A pseudo-element cannot be a parent.
    let p = sheet("p::before { content: 'x'; & b, &.y, & { color: red } } p { color: blue }");
    assert_eq!(p.style("y").text.color, BLUE);
    // Style attributes have no nested rules.
    assert_eq!(
        inline("color: red; & { color: blue } top: 1px").text.color,
        RED
    );
}

/// `@scope` on `#a.s > #b.s > (#c.t > #d.u) + #e.u`.
fn scoped(css: &str) -> Page {
    Page::new(&format!(
        "<style>{css}</style><div id=a class=s><div id=b class=s>\
         <div id=c class=t><div id=d class=u></div></div><div id=e class=u></div></div></div>\
         <div id=f class=u></div>"
    ))
}

#[test]
fn scopes() {
    let lefts = |css: &str| -> String {
        let p = scoped(css);
        let is_set = |id: &&str| p.style(id).layout.left == px(1.0);
        ["a", "b", "c", "d", "e", "f"]
            .into_iter()
            .filter(is_set)
            .collect()
    };
    // What is inside; the root itself only if it is named.
    assert_eq!(lefts("@scope (.s) { div { left: 1px } }"), "bcde");
    assert_eq!(lefts("@scope (#b) { div { left: 1px } }"), "cde");
    assert_eq!(lefts("@scope (#b) { :scope { left: 1px } }"), "b");
    assert_eq!(lefts("@scope (#b) { & { left: 1px } }"), "b");
    assert_eq!(lefts("@scope (#b) { left: 1px }"), "b");
    assert_eq!(lefts("@scope (#b) { > div { left: 1px } }"), "ce");
    assert_eq!(lefts("@scope (#b) { #a & div { left: 1px } }"), "cde");
    assert_eq!(lefts("@scope (#b) { #f, :scope, .u { left: 1px } }"), "bde");
    // Next to the root is not in scope.
    assert_eq!(lefts("@scope (#c) { + div { left: 1px } }"), "");
    // Limits are out, and what they have is.
    assert_eq!(lefts("@scope (#a) to (.t) { div { left: 1px } }"), "be");
    assert_eq!(lefts("@scope (#a) to (> .t) { div { left: 1px } }"), "bcde");
    assert_eq!(
        lefts("@scope (.s) to (:scope > .t) { div { left: 1px } }"),
        "bcde"
    );
    assert_eq!(
        lefts("@scope (.s) to (.s) { :scope, div { left: 1px } }"),
        "abcde"
    );
    // Without a start: where the sheet is.
    assert_eq!(lefts("@scope { div { left: 1px } }"), "");
    let own = Page::new(
        "<div id=a><style>@scope to (.u) { div { left: 1px } :scope { top: 1px } }</style>\
         <div id=b><div id=c class=u></div></div></div><div id=d></div>",
    );
    let left = |id| own.style(id).layout.left == px(1.0);
    assert_eq!(
        [left("a"), left("b"), left("c"), left("d")],
        [false, true, false, false]
    );
    assert_eq!(own.style("a").layout.top, px(1.0));
    // In each other, in style rules, and the other way round.
    assert_eq!(
        lefts("@scope (#b) { @scope (.s, .t) { div { left: 1px } } }"),
        "d"
    );
    assert_eq!(
        lefts("@scope (#b) { @scope (:scope > .t) { :scope { left: 1px } } }"),
        "c"
    );
    assert_eq!(lefts("#b { @scope (& > .t) { .u { left: 1px } } }"), "d");
    assert_eq!(lefts("#b { @scope (.t) { :scope { left: 1px } } }"), "c");
    assert_eq!(lefts("@scope (#b) { .t { > .u { left: 1px } } }"), "d");
    assert_eq!(
        lefts("@scope (#b) { @media screen { .t { left: 1px } } }"),
        "c"
    );
    assert_eq!(
        lefts("@media print { @scope (#b) { .t { left: 1px } } }"),
        ""
    );
    // Not valid.
    assert_eq!(lefts("@scope (#b::before) { div { left: 1px } }"), "");
    assert_eq!(lefts("@scope (#b) from (.t) { div { left: 1px } }"), "");
    assert_eq!(lefts("@scope { x { left: 0 } } #a { left: 1px }"), "a");
}

#[test]
fn the_nearest_scope_wins() {
    let color = |css: &str| scoped(css).style("d").text.color;
    let (b, a) = (
        "@scope (#b) { .u { color: green } }",
        "@scope (#a) { .u { color: red } }",
    );
    assert_eq!(color(&format!("{a}{b}")), GREEN);
    assert_eq!(color(&format!("{b}{a}")), GREEN);
    // Any scope is nearer than none; the specificity counts more.
    assert_eq!(color(&format!("{b}.u {{ color: red }}")), GREEN);
    assert_eq!(color(&format!("{b}div.u {{ color: blue }}")), BLUE);
    assert_eq!(
        color(&format!("{b}@scope (#a) {{ :scope .u {{ color: blue }} }}")),
        BLUE
    );
    // The nearest root of one rule.
    let two = "@scope (#a) { #b, .u { color: red } } @scope (.s) { .u { color: green } }";
    assert_eq!(color(two), GREEN);
    // A layer counts more.
    assert_eq!(color(&format!("@layer x {{ {b} }} {a}")), RED);
    let deep = "<div class=s>".repeat(3000);
    let many = "@scope (.s) to (.t) { ".repeat(10);
    Page::new(&format!(
        "<style>{many} p {{ color: red }}</style>{deep}<p id=x>"
    ))
    .style("x");
}

#[test]
fn nesting_bombs_are_bounded() {
    let open = "& &, & & { color: red; ".repeat(200);
    sheet(&format!("div, p {{ {open}")).style("x");
    sheet(&format!("div {{ {}", ".a { width: 1px; ".repeat(100_000))).style("x");
    sheet(&format!(
        "div {{ {}",
        "@media screen { p { ".repeat(100_000)
    ))
    .style("x");
}

#[test]
fn long_selectors_are_bounded_wherever_they_are() {
    let chain = |n: usize, by: &str| vec!["p"; n].join(by);
    let around = [
        ("", ""),
        (":is(", ")"),
        (":where(a, ", ")"),
        ("p:not(", ")"),
        ("p:has(", ")"),
        (":nth-child(1 of ", ")"),
        (":host:has(", ")"),
        (":not(:is(", "))"),
        ("i ~ p:is(b, :not(", "))"),
    ];
    for by in [" ", ">", "+", "~"] {
        for (open, close) in around {
            let of = |n: usize| format!("{open}{}{close}", chain(n, by));
            assert!(supports_selector(&of(200)), "{open}{by}");
            assert!(!supports_selector(&of(300)), "{open}{by}");
            assert!(!supports_selector(&of(100_000)), "{open}{by}");
        }
    }
    // Compound selectors, too.
    let many = |n: usize| ".a".repeat(n);
    for open in [":host(", "::slotted(", ":host-context("] {
        assert!(supports_selector(&format!("{open}{})", many(200))));
        assert!(!supports_selector(&format!("{open}{})", many(100_000))));
    }
    // One in the other counts as one.
    let (a, b) = (chain(150, "~"), chain(150, " "));
    assert!(supports_selector(&format!(":is({a}, {b})")));
    assert!(!supports_selector(&format!("{a}:is({b})")));
    // So do nested rules.
    let nested = |n: usize| {
        let p = chain(n, "~");
        sheet(&format!(
            "{p} {{ & ~ {p} {{ left: 1px }} }} p {{ top: 1px }}"
        ))
    };
    nested(100).style("y");
    nested(200).style("y");
    // Many short ones are fine, up to a point.
    let list = |n: usize| format!(":is({})", vec!["a"; n].join(","));
    assert!(supports_selector(&list(3000)) && !supports_selector(&list(5000)));
    assert!(supports_selector(&vec!["a"; 20_000].join(",")));
}

#[test]
fn a_long_selector_does_not_need_much_stack() {
    let long = vec!["p"; 100_000].join("~");
    let fits = vec!["p"; 250].join("~");
    let many = "<p>".repeat(600);
    for s in [&long, &fits] {
        let page = Page::new(&format!(
            "<style>:is({s}) {{ left: 1px }} p:not({s}) {{ top: 1px }} div:has({s}) {{ left: 2px }}
             @scope (:is({s})) to (:not({s})) {{ p {{ right: 1px }} }}</style><div id=x>{many}</div>"
        ));
        page.style("x");
    }
}

#[test]
fn relative_colors() {
    let c = |r, g, b, a| Rgba { r, g, b, a };
    for (css, want) in [
        ("rgb(from #0a141e80 r g b)", c(10, 20, 30, 128)),
        ("rgb(from rgb(10 20 30) r g b / .5)", c(10, 20, 30, 128)),
        (
            "rgb(from rgb(10 20 30) b calc(g * 2) 0 / alpha)",
            c(30, 40, 0, 255),
        ),
        ("hsl(from red calc(h + 120) s l)", c(0, 255, 0, 255)),
        ("hwb(from lime h w b)", c(0, 255, 0, 255)),
        ("oklch(from #336699 l c h)", c(0x33, 0x66, 0x99, 255)),
        ("lab(from #336699 l a b)", c(0x33, 0x66, 0x99, 255)),
        ("oklch(from #336699 1 0 h)", c(255, 255, 255, 255)),
        ("color(from #336699 srgb r g b / 0)", c(0x33, 0x66, 0x99, 0)),
        ("color(from #336699 xyz x y z)", c(0x33, 0x66, 0x99, 255)),
        ("rgb(from hsl(from red h s l) r g b)", c(255, 0, 0, 255)),
        // Not valid: a name from another space, or without an origin.
        ("rgb(from red h g b)", c(1, 2, 3, 255)),
        ("rgb(r g b)", c(1, 2, 3, 255)),
    ] {
        assert_eq!(color(css), want, "{css}");
    }
}

#[test]
fn containment() {
    let p = sheet(
        "p { contain: layout style; } #x { contain: size layout paint; container: a b / inline-size }\
         #y { contain: strict; contain: layout layout; container: side }",
    );
    let (x, y) = (p.style("x"), p.style("y"));
    assert!(x.contains().has(Contain::SIZE) && x.contains().has(Contain::PAINT));
    assert!(!x.contains().has(Contain::STYLE) && x.holds_fixed());
    assert_eq!(x.rare.container_type, ContainerType::InlineSize);
    assert!(y.contains().has(Contain::STYLE) && y.contains().has(Contain::SIZE));
    let p = sheet("#x { container-type: size } #y { contain: inline-size }");
    assert!(p.style("x").contains().has(Contain::SIZE) && !p.style("x").holds_fixed());
    assert!(!p.style("y").contains().has(Contain::SIZE));
}

#[test]
fn line_widths_are_whole_pixels_and_ch_depends_on_the_font() {
    let p = sheet(
        "#x, #y { font: 10px sans-serif; border: 1.6px solid; outline: 0.2px solid; width: 10ch }\
         #y { font-family: Nothing, monospace; border-width: 2.99px }",
    );
    let (x, y) = (p.style("x"), p.style("y"));
    assert_eq!(
        (x.visual.border_top_width, x.rare.outline_width),
        (1.0, 1.0)
    );
    assert_eq!(y.visual.border_left_width, 2.0);
    assert_eq!(
        (&x.layout.width, &y.layout.width),
        (&Size::Length(PX(55.6)), &Size::Length(PX(60.2)))
    );
}

#[test]
fn size_queries_need_sizes_from_layout() {
    let p = sheet(
        "p { color: red } @container (min-width: 1px) { p { color: blue } }\
         @container side (width > 1px) { p { color: blue } } #x { @container (width) { color: blue } left: 1px } p { top: 2px }",
    );
    let y = p.style("y");
    assert_eq!((y.text.color, &y.layout.top), (RED, &px(2.0)));
    assert_eq!(p.style("x").layout.left, px(1.0));
}

#[test]
fn size_queries_ask_the_nearest_container() {
    let css = "
        .c { container-type: inline-size } #side { container: side big / size; font-size: 20px }
        @container (min-width: 400px) { p { left: 1px } }
        @container (width < 400px) { p { left: 2px } }
        @container side (300px <= inline-size <= 500px) { p { top: 3px } }
        @container big (min-width: 15em) and (max-width: 15rem) { p { top: 4px } }
        @container (min-width: 15em) { p { right: 5px } }
        @container (height > 90px) { p { bottom: 6px } @container (min-width: 1px) { p { z-index: 7 } } }
        @container (orientation: landscape) and (aspect-ratio > 2/1) { p { order: 8 } }
        @container not (width > 1px) { p { order: 9 } }
        @container other (width > 0px) { p { order: 10 } }
        @container (hover) { p { order: 11 } }
        p { width: 50cqw; height: calc(10cqh + 1px); margin-left: 1cqi; font-size: 10cqmin }
        #a::before { content: ''; width: 100cqw }";
    let html = format!(
        "<!doctype html><style>{css}</style><p id=o></p><div class=c id=a><p id=x></p>\
         <div id=side><p id=y></p><div class=c id=b><p id=z></p></div></div></div>",
    );
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let id = |s: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|n| doc.attr_by_name(*n, "id") == Some(s)).unwrap()
    };
    let cx = StyleContext::new(1000.0, 800.0);
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    assert!(map.has_containers());
    assert_eq!(map.get(id("x")).unwrap().layout.left, LengthOrAuto::Auto);
    assert_eq!(
        map.get(id("x")).unwrap().layout.width,
        Size::Length(PX(500.0))
    );
    let size = |s: &str, width, height| ContainerSize {
        node: id(s),
        width,
        height,
    };
    let sizes = [
        size("a", 600.0, 50.0),
        size("side", 310.0, 100.0),
        size("b", 200.0, 500.0),
    ];
    let r = map.resize_containers(&doc, &cx, &sheets, &sizes);
    assert!(r.relayout().any(|n| n == id("x")) && !r.relayout().any(|n| n == id("o")));
    let get = |map: &StyleMap, s: &str| map.get(id(s)).unwrap().clone();
    let o = get(&map, "o");
    assert_eq!(
        (&o.layout.left, &o.layout.width),
        (&LengthOrAuto::Auto, &Size::Length(PX(500.0)))
    );
    let x = get(&map, "x");
    assert_eq!((&x.layout.left, &x.layout.right), (&px(1.0), &px(5.0)));
    assert_eq!(
        (&x.layout.top, &x.layout.bottom),
        (&LengthOrAuto::Auto, &LengthOrAuto::Auto)
    );
    assert_eq!(
        (&x.layout.width, &x.layout.height),
        (&Size::Length(PX(300.0)), &Size::Length(PX(81.0)))
    );
    assert_eq!((&x.layout.margin_left, x.text.font_size), (&px(6.0), 60.0));
    let before = map.before(id("a")).unwrap().layout.width.clone();
    assert_eq!(before, Size::Length(PX(600.0)));
    let y = get(&map, "y");
    assert_eq!((&y.layout.left, &y.layout.top), (&px(2.0), &px(3.0)));
    assert_eq!((&y.layout.right, &y.layout.bottom), (&px(5.0), &px(6.0)));
    assert_eq!((y.layout.z_index, y.rare.order), (ZIndex::Index(7), 8));
    assert_eq!(
        (&y.layout.width, y.text.font_size),
        (&Size::Length(PX(155.0)), 10.0)
    );
    // The height is that of the next one further out that has it.
    let z = get(&map, "z");
    assert_eq!(
        (&z.layout.top, &z.layout.right),
        (&px(3.0), &LengthOrAuto::Auto)
    );
    assert_eq!(
        (z.layout.z_index, &z.layout.height),
        (ZIndex::Index(7), &Size::Length(PX(11.0)))
    );

    // Only what is in a container of another size is styled again.
    let r = map.resize_containers(&doc, &cx, &sheets, &sizes);
    assert_eq!((r.restyled, r.changed.len()), (0, 0));
    let next = [sizes[0], sizes[1], size("b", 450.0, 9.0)];
    let r = map.resize_containers(&doc, &cx, &sheets, &next);
    assert_eq!(r.restyled, 2);
    assert_eq!(get(&map, "z").layout.left, px(1.0));
    // Another viewport keeps them, and without sizes it is as before.
    let wide = StyleContext::new(1100.0, 800.0);
    // It only reaches what depends on it, not every element.
    assert!(!map.restyle(&doc, &wide, &sheets, &[]).full);
    assert_eq!(get(&map, "x").layout.left, px(1.0));
    map.resize_containers(&doc, &wide, &sheets, &[]);
    assert_eq!(get(&map, "x").layout.left, LengthOrAuto::Auto);
}

#[test]
fn namespaced_ancestors_survive_selector_filtering() {
    let p = Page::new(
        "<style>@namespace s url(http://www.w3.org/2000/svg);
         s|svg > a { top: 3px } s|svg:has(> s|a) { left: 5px }</style>
         <svg id=outer><a id=inner></a></svg>",
    );
    assert_eq!(p.style("inner").layout.top, px(3.0));
    assert_eq!(p.style("outer").layout.left, px(5.0));
}

#[test]
fn namespaces() {
    let body = "<svg id=s><a id=sa></a></svg><a id=ha></a>";
    let page = |css: &str| Page::new(&format!("<style>{css}</style>{body}"));
    let ns = "@namespace svg url(http://www.w3.org/2000/svg);";
    let p = page(&format!("{ns} svg|a {{ color: red }}"));
    assert_eq!(
        (p.style("sa").text.color, p.style("ha").text.color),
        (RED, Rgba::BLACK)
    );
    let p = page("@namespace 'http://www.w3.org/2000/svg'; a { color: red } *|a { top: 1px }");
    assert_eq!(
        (p.style("sa").text.color, p.style("ha").text.color),
        (RED, Rgba::BLACK)
    );
    assert_eq!(p.style("ha").layout.top, px(1.0));
    // Unknown prefixes and late rules are invalid.
    let p = page(&format!("b {{ top: 0 }} {ns} svg|a, a {{ color: red }}"));
    assert_eq!(p.style("sa").text.color, Rgba::BLACK);
}

#[test]
fn logical_properties_follow_the_direction() {
    let decls = "margin-inline-start: 1px; padding-inline: 2px 3px; inset-inline-end: 4px;\
                 border-inline-start: 5px solid; border-start-end-radius: 6px; margin-block: 7px";
    let l = inline(decls);
    assert_eq!(
        (&l.layout.margin_left, &l.layout.right),
        (&px(1.0), &px(4.0))
    );
    assert_eq!(
        (&l.layout.padding_left, &l.layout.padding_right),
        (&PX(2.0), &PX(3.0))
    );
    assert_eq!(
        (l.visual.border_left_width, l.visual.border_right_width),
        (5.0, 0.0)
    );
    for r in [
        inline(&format!("direction: rtl; {decls}")),
        inline(&format!("{decls}; --d: rtl; direction: var(--d)")),
    ] {
        assert_eq!(
            (&r.layout.margin_right, &r.layout.left),
            (&px(1.0), &px(4.0))
        );
        assert_eq!(r.layout.margin_left, px(0.0));
        assert_eq!(
            (&r.layout.padding_left, &r.layout.padding_right),
            (&PX(3.0), &PX(2.0))
        );
        assert_eq!(
            (r.visual.border_left_width, r.visual.border_right_width),
            (0.0, 5.0)
        );
        assert_eq!(r.visual.border_top_left_radius.x, PX(6.0));
        assert_eq!(
            (&r.layout.margin_top, &r.layout.margin_bottom),
            (&px(7.0), &px(7.0))
        );
    }
    // Order against physical properties counts, whichever side is meant.
    let r = inline("direction: rtl; margin-inline-start: 1px; margin-right: 2px; margin-left: 3px; margin-inline-end: 4px");
    assert_eq!(
        (&r.layout.margin_right, &r.layout.margin_left),
        (&px(2.0), &px(4.0))
    );
    // The direction is the element's own, also when inherited, and the
    // values may be relative.
    let p = Page::new("<div dir=rtl><p id=y style='margin-inline: 1em 2em'></p><p id=z dir=ltr style='margin-inline-start: 1em'>");
    assert_eq!(p.style("y").layout.margin_right, px(16.0));
    assert_eq!(p.style("y").layout.margin_left, px(32.0));
    assert_eq!(p.style("z").layout.margin_left, px(16.0));
}

#[test]
fn element_states() {
    let html = "<!doctype html><style>\
        #a:hover, #a:focus, i:active { color: red } div:focus-within { top: 1px } a:focus-visible { left: 1px }\
        :user-valid { top: 2px } :user-invalid { top: 3px } :target { right: 1px } :visited { color: blue } :checked { width: 5px } :disabled { height: 6px } :enabled { height: 7px }</style>\
        <div id=d><a id=a href=x>l<i id=i></i></a></div><input id=c1 type=checkbox checked><input id=c2 type=radio>\
        <input id=t checked><fieldset disabled id=f><legend id=l1><input id=in1></legend><legend><input id=in2></legend><button id=bt></button></fieldset>\
        <select><optgroup disabled><option id=o1><option id=o2 selected></select><p id=p disabled>";
    let doc = parse_html(html.as_bytes(), None);
    let mut states = ElementStates::new();
    let node = |id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|&n| doc.attr_by_name(n, "id") == Some(id))
            .unwrap()
    };
    let style = |states: &ElementStates, id: &str| {
        let cx = StyleContext::new(800.0, 600.0).with_states(states);
        compute_styles(&doc, &cx).get(node(id)).unwrap().clone()
    };
    let len = |v: f32| Size::Length(PX(v));
    let link = Rgba::rgb(0, 0, 0xee);
    assert_eq!(style(&states, "a").text.color, link);
    states.set_hovered(&doc, Some(node("i")));
    assert_eq!(style(&states, "a").text.color, RED);
    states.set_hovered(&doc, None);
    assert_eq!(states, ElementStates::new());
    states.set_focused(&doc, Some(node("a")), false);
    assert_eq!(style(&states, "a").text.color, RED);
    assert_eq!(style(&states, "a").layout.left, LengthOrAuto::Auto);
    assert_eq!(style(&states, "d").layout.top, px(1.0));
    states.set_focused(&doc, Some(node("a")), true);
    assert_eq!(style(&states, "a").layout.left, px(1.0));
    states.set_target(Some(node("p")));
    assert_eq!(style(&states, "p").layout.right, px(1.0));
    assert_eq!(style(&states, "c2").layout.top, LengthOrAuto::Auto);
    for (valid, top) in [(Some(true), 2.0), (Some(false), 3.0)] {
        assert!(states.set_user_validity(node("c2"), valid).is_some());
        assert_eq!(style(&states, "c2").layout.top, px(top));
    }
    assert!(states.set_user_validity(node("c2"), None).is_some());
    assert_eq!(style(&states, "c2").layout.top, LengthOrAuto::Auto);

    assert_eq!(style(&states, "c1").layout.width, len(5.0));
    assert_eq!(style(&states, "c2").layout.width, len(13.0));
    assert_eq!(style(&states, "o2").layout.width, len(5.0));
    assert_eq!(style(&states, "t").layout.width, Size::Auto);
    states.set_checked(node("c1"), Some(false));
    states.set_checked(node("c2"), Some(true));
    assert_eq!(style(&states, "c1").layout.width, len(13.0));
    assert_eq!(style(&states, "c2").layout.width, len(5.0));

    for (id, height) in [
        ("in1", 7.0),
        ("in2", 6.0),
        ("bt", 6.0),
        ("f", 6.0),
        ("o1", 6.0),
        ("t", 7.0),
    ] {
        assert_eq!(style(&states, id).layout.height, len(height), "{id}");
    }
    assert_eq!(style(&states, "p").layout.height, Size::Auto);
}

#[test]
fn hidden_contents_are_left_out_on_request() {
    let doc = parse_html(
        b"<!doctype html><title id=t>t</title><div id=h style='display:none;color:red'><p id=p><b id=b>x</b></p></div><p id=v>",
        None,
    );
    let node = |id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|&n| doc.attr_by_name(n, "id") == Some(id))
            .unwrap()
    };
    let cx = StyleContext {
        skip_hidden: true,
        ..StyleContext::new(800.0, 600.0)
    };
    let sheets = collect_sheets(&doc, &cx);
    let mut map = compute_styles_with(&doc, &cx, &sheets);
    let full = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
    // html, head, body, div and the visible paragraph.
    assert_eq!((map.element_count(), full.element_count()), (5, 8));
    assert!(map.get(node("h")).is_some() && map.get(node("p")).is_none());
    map.reveal(&doc, &cx, &sheets, node("b"));
    assert_eq!(map.get(node("b")), full.get(node("b")));
    assert_eq!(map.get(node("b")).unwrap().text.color, RED);
    assert!(map.get(node("t")).is_none());
    map.reveal(&doc, &cx, &sheets, doc.document_element().unwrap());
    assert_eq!(map.element_count(), 8);
    map.restyle(&doc, &cx, &sheets, &[]);
    assert_eq!(map.element_count(), 5);
}

#[test]
fn shorthands() {
    let s = inline("margin: 1px 2px 3px; padding: 4px; inset: 0 auto");
    assert_eq!(
        s.margin(),
        Sides {
            top: &px(1.0),
            right: &px(2.0),
            bottom: &px(3.0),
            left: &px(2.0)
        }
    );
    assert_eq!(s.layout.padding_bottom, PX(4.0));
    assert_eq!(
        (&s.layout.top, &s.layout.left),
        (&px(0.0), &LengthOrAuto::Auto)
    );

    let s = inline(
        "border: solid red; border-left: none; border-top-width: thick; outline: 2px dotted",
    );
    assert_eq!(
        s.border_width(),
        Sides {
            top: 5.0,
            right: 3.0,
            bottom: 3.0,
            left: 0.0
        }
    );
    assert_eq!(s.rare.outline_width, 2.0);
    assert_eq!(inline("border-style: solid").border_width().top, 3.0);
    assert_eq!(inline("border-width: 9px").border_width().top, 0.0);

    let s = inline("border-radius: 1px 2px / 3px");
    assert_eq!(
        s.visual.border_top_right_radius,
        CornerRadius {
            x: PX(2.0),
            y: PX(3.0)
        }
    );

    let s = inline("font: italic small-caps bold 20px/1.5 'Foo Bar', Baz Qux, sans-serif");
    let t = &s.text;
    assert_eq!(
        (t.font_style, t.font_weight, t.font_size),
        (FontStyle::Italic, 700, 20.0)
    );
    assert_eq!(
        (t.font_variant_caps, t.line_height),
        (FontVariantCaps::SmallCaps, LineHeight::Number(1.5))
    );
    assert_eq!(
        t.font_family[..],
        [
            FontFamily::Named("Foo Bar".into()),
            FontFamily::Named("Baz Qux".into()),
            FontFamily::SansSerif
        ]
    );
    let s = inline("font: 2em/2em serif");
    assert_eq!(
        (s.text.font_size, s.text.line_height),
        (32.0, LineHeight::Px(64.0))
    );

    let flex = |v: &str| {
        let s = inline(&format!("flex: {v}"));
        (
            s.rare.flex_grow,
            s.rare.flex_shrink,
            s.rare.flex_basis.clone(),
        )
    };
    assert_eq!(
        flex("1"),
        (1.0, 1.0, FlexBasis::Length(LengthPercentage::Percent(0.0)))
    );
    assert_eq!(flex("none"), (0.0, 0.0, FlexBasis::Auto));
    assert_eq!(flex("auto"), (1.0, 1.0, FlexBasis::Auto));
    assert_eq!(flex("2 3 10px"), (2.0, 3.0, FlexBasis::Length(PX(10.0))));
    assert_eq!(
        flex("2 0"),
        (2.0, 0.0, FlexBasis::Length(LengthPercentage::Percent(0.0)))
    );

    let s = inline(
        "list-style: none; text-decoration: underline wavy red; overflow: hidden; gap: 1px 2px",
    );
    assert_eq!(s.text.list_style_type, ListStyleType::None);
    assert!(s.rare.text_decoration_line.underline);
    assert_eq!(s.rare.text_decoration_color, Color::Rgba(RED));
    assert_eq!(
        (s.layout.overflow_x, s.layout.overflow_y),
        (Overflow::Hidden, Overflow::Hidden)
    );
    assert_eq!((&s.rare.row_gap, &s.rare.column_gap), (&PX(1.0), &PX(2.0)));
    let s = inline("place-content: center; margin-inline: auto; border-inline-start: 1px solid");
    assert_eq!(s.rare.justify_content, Align::Center);
    assert_eq!(s.layout.margin_right, LengthOrAuto::Auto);
    assert_eq!(s.border_width().left, 1.0);
}

#[test]
fn backgrounds() {
    let html = "<!doctype html><div id=x style='background: url(a.png) no-repeat right 10px top 5px / 50% auto, #f00'>";
    let cx = StyleContext::new(100.0, 100.0).with_base_url("https://e.com/d/p.html");
    let s = Page::with(html, &cx).style("x");
    let v = &s.visual;
    assert_eq!(v.background_color, Color::Rgba(RED));
    assert_eq!(
        v.background_image[0],
        BackgroundImage::Url("https://e.com/d/a.png".into(), 1.0)
    );
    assert_eq!(v.background_image.len(), 2);
    assert_eq!(v.background_repeat[0].x, RepeatMode::NoRepeat);
    assert_eq!(v.background_position[0].x.resolve(100.0), 90.0);
    assert_eq!(v.background_position[0].y, PX(5.0));
    assert_eq!(
        v.background_size[0],
        BackgroundSize::Size(
            LengthOrAuto::Length(LengthPercentage::Percent(0.5)),
            LengthOrAuto::Auto
        )
    );
    let g = inline("background: linear-gradient(to right, red, blue 50%)");
    let BackgroundImage::LinearGradient(g) = &g.visual.background_image[0] else {
        panic!()
    };
    assert_eq!(g.direction, GradientDirection::Angle(90.0));
    assert_eq!(
        g.stops[1],
        ColorStop {
            color: Color::Rgba(BLUE),
            position: Some(LengthPercentage::Percent(0.5)),
            blend: None
        }
    );
    let pos = |v: &str| {
        inline(&format!("object-position: {v}"))
            .rare
            .object_position
            .clone()
    };
    let pct = LengthPercentage::Percent;
    assert_eq!(
        pos("top"),
        Position2D {
            x: pct(0.5),
            y: pct(0.0)
        }
    );
    assert_eq!(
        pos("top left"),
        Position2D {
            x: pct(0.0),
            y: pct(0.0)
        }
    );
    assert_eq!(
        pos("center right"),
        Position2D {
            x: pct(1.0),
            y: pct(0.5)
        }
    );
    assert_eq!(
        pos("10px"),
        Position2D {
            x: PX(10.0),
            y: pct(0.5)
        }
    );
    assert_eq!(pos("left 0px bottom 5px").y.resolve(100.0), 95.0);
}

#[test]
fn radial_and_conic_gradients() {
    let layer = |v: &str| {
        let s = inline(&format!("background-image: {v}"));
        s.visual.background_image.first().cloned()
    };
    let radial = |v: &str| match layer(v) {
        Some(BackgroundImage::RadialGradient(g)) => (*g).clone(),
        other => panic!("{v}: {other:?}"),
    };
    let conic = |v: &str| match layer(v) {
        Some(BackgroundImage::ConicGradient(g)) => (*g).clone(),
        other => panic!("{v}: {other:?}"),
    };
    let pct = LengthPercentage::Percent;
    let old = layer(
        "-webkit-gradient(linear,left top,left bottom,from(red),color-stop(50%,green),to(blue))",
    );
    assert_eq!(
        old,
        layer("-webkit-gradient(linear,0 0,0 100%,from(red),color-stop(50%,green),to(blue))")
    );
    assert!(matches!(old, Some(BackgroundImage::LinearGradient(g))
        if g.direction == GradientDirection::Angle(180.0) && g.stops[1].position == Some(pct(0.5))));
    let g = radial("-webkit-radial-gradient(20% 30%, circle contain, red, blue)");
    assert_eq!((g.circle, g.size), (true, RadialSize::ClosestSide));
    assert_eq!((g.position.x, g.position.y), (pct(0.2), pct(0.3)));
    let g = radial("radial-gradient(red, blue)");
    assert_eq!((g.circle, g.repeating, g.stops.len()), (false, false, 2));
    assert_eq!(g.size, RadialSize::FarthestCorner);
    assert_eq!(g.position.x, pct(0.5));
    let g = radial("repeating-radial-gradient(circle closest-side at 10px 20%, red 0 5px, blue)");
    assert_eq!((g.circle, g.repeating, g.stops.len()), (true, true, 3));
    assert_eq!(g.size, RadialSize::ClosestSide);
    assert_eq!((g.position.x, g.position.y), (PX(10.0), pct(0.2)));
    let g = radial("radial-gradient(40px at top, red, blue)");
    assert_eq!(
        (g.circle, g.size),
        (true, RadialSize::Radii(PX(40.0), PX(40.0)))
    );
    let g = radial("radial-gradient(10% 2em ellipse, red, blue)");
    assert_eq!(
        (g.circle, g.size),
        (false, RadialSize::Radii(pct(0.1), PX(32.0)))
    );
    let g = conic("conic-gradient(from .25turn at 0 0, red 90deg, blue 50%)");
    assert_eq!((g.from, &g.position.x), (90.0, &PX(0.0)));
    assert_eq!(g.stops[0].position, Some(pct(0.25)));
    assert_eq!(g.stops[1].position, Some(pct(0.5)));
    assert!(conic("repeating-conic-gradient(red, blue 10deg)").repeating);
    for bad in [
        "radial-gradient(red)",
        "radial-gradient(circle 10%, red, blue)",
        "radial-gradient(circle 1px 2px, red, blue)",
        "radial-gradient(ellipse 3px, red, blue)",
        "conic-gradient(red 3px, blue)",
        "conic-gradient(from 3px, red, blue)",
    ] {
        assert_eq!(layer(bad), None, "{bad}");
    }
}

#[test]
fn gradients_interpolate_the_elements_current_color() {
    for stops in ["in oklab, currentColor, blue", "currentColor, 20%, blue"] {
        let gradient = |color: &str, stops: &str| {
            let s = inline(&format!(
                "background:linear-gradient({stops});color:{color}"
            ));
            let Some(BackgroundImage::LinearGradient(g)) = s.visual.background_image.first() else {
                panic!()
            };
            if stops.contains("currentColor") {
                assert!(s.rare.uses_current);
            }
            g.stops[0].blend.as_ref().unwrap().colors.clone()
        };
        let red = gradient("red", stops);
        assert_eq!(red.len(), 15);
        assert_eq!(
            red,
            gradient("black", &stops.replace("currentColor", "red"))
        );
        assert_ne!(red, gradient("green", stops));
    }
}

#[test]
fn gradients_name_the_space_and_the_middle() {
    let layer = |v: &str| {
        let s = inline(&format!("background-image: {v}"));
        s.visual.background_image.first().cloned()
    };
    let linear = |v: &str| match layer(v) {
        Some(BackgroundImage::LinearGradient(g)) => (*g).clone(),
        other => panic!("{v}: {other:?}"),
    };
    let between = |g: &LinearGradient| g.stops[0].blend.as_ref().map_or(0, |b| b.colors.len());
    // A line in sRGB is left to painting.
    for plain in ["red, blue", "in srgb, red, blue", "in oklab, red, red"] {
        assert_eq!(between(&linear(&format!("linear-gradient({plain})"))), 0, "{plain}");
    }
    let g = linear("linear-gradient(in oklab, red, blue)");
    assert_eq!((g.direction, between(&g)), (GradientDirection::Angle(180.0), 15));
    let Color::Rgba(c) = g.stops[0].blend.as_ref().unwrap().colors[7] else { panic!() };
    for (is, wanted) in [(c.r, 140_i32), (c.g, 83), (c.b, 162)] {
        assert!((i32::from(is) - wanted).abs() <= 1, "{c:?}");
    }
    // The space comes before or after the direction, and by itself with new colours.
    for v in ["in oklch longer hue to right", "to right in oklch longer hue"] {
        let g = linear(&format!("linear-gradient({v}, red, red)"));
        assert_eq!((g.direction, between(&g)), (GradientDirection::Angle(90.0), 31), "{v}");
    }
    assert_eq!(between(&linear("linear-gradient(oklch(.6 .2 20), blue)")), 15);
    // The middle of the way, and positions before the colour.
    let g = linear("linear-gradient(red, 20%, blue 80%)");
    assert_eq!((g.stops.len(), between(&g)), (2, 15));
    assert_eq!(g.stops[0].blend.as_ref().unwrap().hint, Some(LengthPercentage::Percent(0.2)));
    assert_eq!(linear("linear-gradient(10% red, blue)").stops[0].position, Some(LengthPercentage::Percent(0.1)));
    // The old one names the side where it starts.
    assert_eq!(linear("-webkit-linear-gradient(top, red, blue)").direction, GradientDirection::Angle(180.0));
    assert_eq!(linear("-webkit-linear-gradient(left, red, blue)").direction, GradientDirection::Angle(90.0));
    assert_eq!(linear("-webkit-linear-gradient(0deg, red, blue)").direction, GradientDirection::Angle(90.0));
    // Many colours do not become more than there may be.
    let many = vec!["red, blue"; 2000].join(",");
    let g = linear(&format!("linear-gradient(in oklab, {many})"));
    assert_eq!((g.stops.len(), between(&g)), (4000, 0));
    for bad in [
        "linear-gradient(red, 20%)",
        "linear-gradient(20%, red, blue)",
        "linear-gradient(red, 20%, 30%, blue)",
        "linear-gradient(in nowhere, red, blue)",
        "linear-gradient(in srgb longer hue, red, blue)",
        "linear-gradient(in oklab to right in oklab, red, blue)",
        "-webkit-linear-gradient(to top, red, blue)",
    ] {
        assert_eq!(layer(bad), None, "{bad}");
    }
}

#[test]
fn masks_and_other_late_additions() {
    let s = inline("-webkit-mask: url(a.svg) center / contain no-repeat content-box");
    let r = &s.rare;
    assert!(matches!(&r.mask_image[0], BackgroundImage::Url(u, _) if u.ends_with("a.svg")));
    assert_eq!(r.mask_repeat[0].x, RepeatMode::NoRepeat);
    assert_eq!(r.mask_position[0].y, LengthPercentage::Percent(0.5));
    assert_eq!(r.mask_size[0], BackgroundSize::Contain);
    assert_eq!(r.mask_origin[0], BackgroundBox::ContentBox);
    assert_eq!(r.mask_clip[0], BackgroundBox::ContentBox);
    let s = inline("mask-image: url(a.svg), linear-gradient(red, blue); -webkit-mask-size: 2px");
    assert_eq!((s.rare.mask_image.len(), s.rare.mask_size.len()), (2, 1));
    assert!(inline("mask: none").rare.mask_image.is_empty());
    let s = inline("quotes: '<' '>' '(' ')'; accent-color: red; column-rule: 2px solid blue");
    assert!(matches!(&s.text.quotes, Quotes::Pairs(p) if p.len() == 2 && &*p[1].0 == "("));
    assert_eq!(s.text.accent_color, Some(Color::Rgba(RED)));
    assert_eq!(s.rare.column_rule_width, 2.0);
    assert_eq!(inline("column-rule-width: 9px").rare.column_rule_width, 0.0);
    assert_eq!(inline("quotes: 'a'").text.quotes, Quotes::Auto);
    let s = inline("unicode-bidi: bidi-override; pointer-events: none; image-rendering: pixelated");
    assert_eq!(s.rare.unicode_bidi, UnicodeBidi::BidiOverride);
    assert_eq!(s.text.pointer_events, PointerEvents::None);
    assert_eq!(s.text.image_rendering, ImageRendering::Pixelated);
}

#[test]
fn grid() {
    let s = inline("display: grid; grid-template-columns: [a] 1fr repeat(2, minmax(10px, 2fr)) [b c] auto; grid-area: 1 / span 2 / foo");
    let r = &s.rare;
    assert_eq!(r.grid_template_columns.len(), 5);
    let two = TrackSize::MinMax(TrackBreadth::Length(PX(10.0)), TrackBreadth::Fr(2.0));
    assert_eq!(
        r.grid_template_columns[2],
        GridTrack::Repeat(GridRepeat::Count(2), vec![GridTrack::Size(two)].into())
    );
    assert_eq!(r.grid_row_start, GridLine::Line(1));
    assert_eq!(r.grid_column_start, GridLine::Span(2));
    assert_eq!(r.grid_row_end, GridLine::Named("foo".into(), 0));
    assert_eq!(r.grid_column_end, GridLine::Auto);
    let s = inline("grid-template: 'h h' 2em 'n m' / 12.25rem minmax(0, 1fr)");
    let areas = s.rare.grid_template_areas.as_ref().unwrap();
    assert_eq!((areas.rows, areas.columns, areas.areas.len()), (2, 2, 3));
    assert_eq!(areas.areas[0].column_end, 3);
    assert_eq!(
        s.rare.grid_template_rows[0],
        GridTrack::Size(TrackSize::Breadth(TrackBreadth::Length(PX(32.0))))
    );
    assert_eq!(s.rare.grid_template_columns.len(), 2);
    assert!(inline("grid-template-areas: 'a b' 'b a'")
        .rare
        .grid_template_areas
        .is_none());
    let s = inline("grid: auto-flow dense 10px / 1fr 1fr");
    assert!(
        s.rare.grid_auto_flow.dense
            && s.rare.grid_auto_rows.len() == 1
            && s.rare.grid_template_columns.len() == 2
    );
}

#[test]
fn effects_and_misc() {
    let s = inline(
        "transform: translate(10px, 50%) rotate(.5turn) scale(2); box-shadow: inset 0 1px 2px red, 3px 4px;\
         aspect-ratio: 16 / 9; opacity: 50%; z-index: -3; cursor: url(x), pointer; vertical-align: 25%;\
         white-space: pre-wrap; object-fit: cover; clip: rect(1px, 1px, 1px, 1px); -webkit-line-clamp: 3",
    );
    let r = &s.rare;
    assert_eq!(
        r.transform[..],
        [
            TransformOp::Translate(PX(10.0), LengthPercentage::Percent(0.5)),
            TransformOp::Rotate(180.0),
            TransformOp::Scale(2.0, 2.0)
        ]
    );
    assert!(r.box_shadow[0].inset && r.box_shadow[0].color == Color::Rgba(RED));
    assert_eq!(
        (r.box_shadow[1].x, r.box_shadow[1].y, r.box_shadow[1].blur),
        (3.0, 4.0, 0.0)
    );
    assert_eq!(
        r.aspect_ratio,
        AspectRatio {
            auto: false,
            ratio: Some(16.0 / 9.0)
        }
    );
    assert_eq!((r.opacity, s.layout.z_index), (0.5, ZIndex::Index(-3)));
    assert_eq!(s.text.cursor, Cursor::Pointer);
    assert_eq!(
        s.layout.vertical_align,
        VerticalAlign::Length(LengthPercentage::Percent(0.25))
    );
    assert_eq!(s.text.white_space, WhiteSpace::PreWrap);
    assert_eq!(
        (r.object_fit, s.extra().line_clamp),
        (ObjectFit::Cover, MaxLines::Count(3))
    );
    assert_eq!(s.extra().clip.as_ref().unwrap().top, px(1.0));
}

#[test]
fn box_fixups() {
    assert_eq!(
        inline("display: inline; float: left").layout.display,
        Display::Block
    );
    let s = inline("display: inline-flex; float: left; position: absolute");
    assert_eq!(
        (s.layout.display, s.layout.float),
        (Display::Flex, Float::None)
    );
    let s = inline("overflow-x: hidden");
    assert_eq!(s.layout.overflow_y, Overflow::Auto);
    let p = sheet("#x { display: flex } #y { display: inline-block }");
    assert_eq!(p.style("y").layout.display, Display::Block);
    let p = Page::new("<style>:root { display: inline }</style>");
    assert_eq!(p.style("html").layout.display, Display::Block);
    assert_eq!(
        inline("display: inline flow-root").layout.display,
        Display::InlineBlock
    );
}

// ----- at-rules -----

#[test]
fn media_queries() {
    let on = |q: &str| {
        let p = sheet(&format!("@media {q} {{ p {{ color: red }} }}"));
        p.style("y").text.color == RED
    };
    // The viewport is 1000 x 500.
    for q in [
        "screen",
        "all",
        "only screen and (min-width: 600px)",
        "(max-width: 1000px)",
        "(width >= 62.5em)",
        "(400px < width <= 1000px)",
        "(orientation: landscape)",
        "print, screen",
        "not print",
        "(prefers-color-scheme: light)",
        "not all and (max-width: 999px)",
        "(min-width:1px) and (max-height:500px)",
        "(min-width: 9999px) or (height: 500px)",
        "not (width < 10px)",
        "(hover)",
        "(prefers-reduced-motion: no-preference)",
        "(min-aspect-ratio: 2/1)",
        "(min-resolution: 1dppx)",
        "(-webkit-max-device-pixel-ratio: 1.5)",
        "",
    ] {
        assert!(on(q), "{q}");
    }
    for q in [
        "print",
        "(min-width: 1001px)",
        "(orientation: portrait)",
        "not screen",
        "(prefers-color-scheme: dark)",
        "(frob: 1)",
        "not (frob: 1)",
        "tv",
        "screen and",
        "&%$",
        "(hover: none)",
        "(forced-colors: active)",
        // Sites ask for Internet Explorer with it, and mean the rest of the rules for that.
        "all and (-ms-high-contrast: none)",
        "(-ms-high-contrast: active)",
    ] {
        assert!(!on(q), "{q}");
    }
    assert!(!on("screen { } @media print"));
    let nested =
        "@media screen { @media (min-width: 9999px) { p { color: red } } p { color: blue } }";
    assert_eq!(sheet(nested).style("y").text.color, BLUE);
    let dark = StyleContext {
        color_scheme: ColorScheme::Dark,
        ..StyleContext::new(10.0, 10.0)
    };
    let html = "<style>@media (prefers-color-scheme: dark) { p { color: red } }</style><p>";
    assert_eq!(Page::with(html, &dark).style("p").text.color, RED);
    assert!(MediaQueryList::parse("(min-width: 5px)").matches(&dark));
}

#[test]
fn supports() {
    let on = |q: &str| {
        sheet(&format!("@supports {q} {{ p {{ color: red }} }}"))
            .style("y")
            .text
            .color
            == RED
    };
    for q in [
        "(display: grid)",
        "(display: grid) and (not (display: frob))",
        "((color: red) or (foo: bar))",
        "(--x: 1)",
        "selector(a > b)",
        "not (foo: bar)",
        "(width: calc(1px + 1em))",
    ] {
        assert!(on(q), "{q}");
    }
    for q in [
        "(display: frob)",
        "not (display: grid)",
        "selector(:frob)",
        "(foo)",
        "frob(x)",
    ] {
        assert!(!on(q), "{q}");
    }
}

#[test]
fn imports_links_and_urls() {
    let log = RefCell::new(Vec::new());
    let loader = |url: &str| {
        log.borrow_mut().push(url.to_owned());
        let text = match url {
            "https://e.com/css/main.css" => {
                "@charset 'utf-8'; @import 'sub/a.css'; @import url(print.css) print; @import 'main.css';\
                 p { color: green; background: url(i.png) } @import 'late.css';"
            }
            "https://e.com/css/sub/a.css" => "p { color: red; border: 1px solid; list-style-image: url(../m.png) }",
            _ => return None,
        };
        Some(LoadedCss {
            text: text.into(),
            final_url: None,
        })
    };
    let html =
        "<!doctype html><base href='https://e.com/css/x'><link rel='Stylesheet' href='main.css'>\
                <link rel=stylesheet href=gone.css><link rel='alternate stylesheet' href=alt.css>\
                <link rel=stylesheet media=print href=p.css><link rel=icon href=i.ico><p id=p>";
    let cx = StyleContext::new(1000.0, 500.0)
        .with_base_url("https://other.org/")
        .with_loader(&loader);
    // A part of a page that was put into the body has its own base with it.
    let part = "<!doctype html><p id=p><div><base href='https://e.com/css/x'><base href='/no/'>\
                <link rel=stylesheet href=main.css></div>";
    assert_eq!(Page::with(part, &cx).style("p").text.color, GREEN);
    log.borrow_mut().clear();
    let s = Page::with(html, &cx).style("p");
    assert_eq!(s.text.color, GREEN);
    assert_eq!(s.border_width().top, 1.0);
    assert_eq!(
        s.text.list_style_image.as_deref(),
        Some("https://e.com/css/m.png")
    );
    assert_eq!(
        s.visual.background_image[0],
        BackgroundImage::Url("https://e.com/css/i.png".into(), 1.0)
    );
    assert_eq!(
        *log.borrow(),
        [
            "https://e.com/css/main.css",
            "https://e.com/css/sub/a.css",
            "https://e.com/css/gone.css"
        ]
    );
}

#[test]
fn font_faces_and_keyframes() {
    let options = SheetOptions {
        base_url: Url::parse("https://e.com/a.css").ok(),
        quirks: false,
    };
    let s = Stylesheet::parse(
        "@font-face { font-family: 'My Font'; font-weight: 100 900; font-style: italic; font-display: Swap; size-adjust:125%; ascent-override:80%; descent-override:20%; line-gap-override:0%; size-adjust:-1%;\
           unicode-range: U+0-FF, U+4??; src: local(Foo Bar), url(f.woff2) format('woff2'), frob(x), url('f.ttf') }\
         @font-face { font-family: X }\
         @keyframes spin { from { opacity: 0 } 50%, 75% { opacity: .5 } to { opacity: 1 } 200% { opacity: 1 } }",
        &options,
    );
    let faces: Vec<_> = s.font_faces().collect();
    assert_eq!(faces.len(), 1);
    let f = faces[0];
    assert_eq!(
        (&*f.family, f.weight, &*f.display),
        ("My Font", (100, 900), "swap")
    );
    assert_eq!(f.metrics, [Some(1.25), Some(0.8), Some(0.2), Some(0.0)]);
    assert_eq!(f.unicode_range, [(0, 0xff), (0x400, 0x4ff)]);
    assert_eq!(f.sources[0], FontSource::Local("Foo Bar".into()));
    assert_eq!(
        f.sources[1],
        FontSource::Url {
            url: "https://e.com/f.woff2".into(),
            format: Some("woff2".into())
        }
    );
    assert_eq!(f.sources.len(), 3);
    let k = s.keyframes().next().unwrap();
    assert_eq!((&*k.name, k.frames.len()), ("spin", 3));
    assert_eq!(k.frames[1].offsets, [0.5, 0.75]);
    let p = Page::new("<style>@font-face { font-family: Z; src: url(z) } @media print { @font-face { font-family: Y; src: url(y) } }</style>");
    assert_eq!(p.map.font_faces().len(), 1);
}

// ----- presentational hints -----

#[test]
fn legacy_attributes() {
    let p = Page::new(
        "<body bgcolor=#f6f6ef text=red link=#00f><center><table id=t border=0 cellpadding=3 cellspacing=0 width='85%' bgcolor=ff6600>\
         <tr id=r height=20><td id=c width=18 align=right valign=top nowrap><img id=i src=s.gif height=1 width=0>\
         <font id=f color=green size=+1 face='Arial, serif'>x</font><a id=a href=x>l</a></table></center>\
         <table id=t2 border align=center><td id=c2>x</table><h2 id=h align=center>x</h2><div id=d align=center></div>\
         <p id=hid hidden>x</p><img id=i2 width=40 height=20 align=right hspace=5><ol type=a id=o><li type=I id=li></ol>\
         <br id=b clear=all><hr id=hr width=50% align=left>",
    );
    let body = p.style("body");
    assert_eq!(body.background_color(), Rgba::rgb(0xf6, 0xf6, 0xef));
    assert_eq!(body.text.color, RED);
    assert_eq!(p.style("a").text.color, BLUE);
    assert_eq!(p.style("center").text.text_align, TextAlign::LegacyCenter);
    let t = p.style("t");
    assert_eq!(
        t.layout.width,
        Size::Length(LengthPercentage::Percent(0.85))
    );
    assert_eq!(t.background_color(), Rgba::rgb(255, 0x66, 0));
    assert_eq!(t.text.border_spacing, BorderSpacing { x: 0.0, y: 0.0 });
    assert_eq!(t.border_width().top, 0.0);
    assert_eq!(t.text.text_align, TextAlign::Start);
    assert_eq!(p.style("r").layout.height, Size::Length(PX(20.0)));
    let c = p.style("c");
    assert_eq!(c.layout.width, Size::Length(PX(18.0)));
    assert_eq!(c.layout.padding_top, PX(3.0));
    assert_eq!(c.text.text_align, TextAlign::LegacyRight);
    assert_eq!(c.layout.vertical_align, VerticalAlign::Top);
    assert_eq!(c.text.white_space, WhiteSpace::Nowrap);
    assert_eq!(c.border_width().top, 0.0);
    let i = p.style("i");
    assert_eq!(
        (&i.layout.width, &i.layout.height),
        (&Size::Length(PX(0.0)), &Size::Length(PX(1.0)))
    );
    let f = p.style("f");
    assert_eq!(
        (f.text.color, f.text.font_size, f.text.font_family.len()),
        (GREEN, 18.0, 2)
    );
    let t2 = p.style("t2");
    assert_eq!(
        (t2.border_width().top, t2.border_style().top),
        (1.0, BorderStyle::Outset)
    );
    assert_eq!(t2.layout.margin_left, LengthOrAuto::Auto);
    assert_eq!(p.style("c2").border_style().left, BorderStyle::Inset);
    assert_eq!(p.style("h").text.text_align, TextAlign::Center);
    assert_eq!(p.style("d").text.text_align, TextAlign::LegacyCenter);
    assert_eq!(p.style("hid").layout.display, Display::None);
    let i2 = p.style("i2");
    assert_eq!(
        i2.rare.aspect_ratio,
        AspectRatio {
            auto: true,
            ratio: Some(2.0)
        }
    );
    assert_eq!(
        (i2.layout.float, i2.layout.margin_left.resolve(0.0)),
        (Float::Right, Some(5.0))
    );
    assert_eq!(p.style("o").text.list_style_type, ListStyleType::LowerAlpha);
    assert_eq!(
        p.style("li").text.list_style_type,
        ListStyleType::UpperRoman
    );
    assert_eq!(p.style("b").layout.clear, Clear::Both);
    assert_eq!(p.style("hr").layout.margin_right, LengthOrAuto::Auto);
    // Hints lose to any author rule.
    let p = Page::new("<style>* { width: 5px }</style><table width=100>");
    assert_eq!(p.style("table").layout.width, Size::Length(PX(5.0)));
}

// ----- robustness -----

#[test]
fn invalid_declarations_are_dropped() {
    let s = inline("color: red; color: 12px; width: ; foo: bar; color green; ; height: 5px; margin: 1px 2px 3px 4px 5px");
    assert_eq!(
        (s.text.color, &s.layout.height),
        (RED, &Size::Length(PX(5.0)))
    );
    assert_eq!(s.layout.margin_top, px(0.0));
    let p = sheet(
        "p { color: red; & b { color: blue } .n { x: y } @media print { a: b } width: 3px }\
         } p { height: 4px } @frob x { p { color: blue } } @bar; <!-- p { top: 1px } --> .a { left: 2px",
    );
    let y = p.style("y");
    assert_eq!(
        (y.text.color, &y.layout.width),
        (RED, &Size::Length(PX(3.0)))
    );
    assert_eq!(y.layout.top, px(1.0));
    assert_eq!(p.style("x").layout.left, px(2.0));
}

#[test]
fn hostile_css_does_not_panic() {
    let deep = |open: &str, n: usize| open.repeat(n);
    let cases = [
        format!("p {{ width: {}1px", deep("calc(", 100_000)),
        format!("p {{ width: {}1px", deep("min(1px,(", 50_000)),
        format!("p {{ color: {}red", deep("light-dark(", 50_000)),
        format!("p {{ color: {}", deep("var(--a,", 50_000)),
        format!("p {{ --a: {}", deep("{[(", 50_000)),
        format!("{}p", deep(":not(", 50_000)),
        format!("{}p {{ color: red }}", deep(":is(", 50_000)),
        format!("{} {{ color: red }}", deep("p ", 100_000)),
        format!("{} {{ color: red }}", deep("p+", 100_000)),
        deep("@media screen {", 50_000),
        deep("@layer a {", 50_000),
        format!("@supports {}", deep("(", 50_000)),
        format!("@media {}", deep("(", 50_000)),
        format!("@media {}(hover) {{}}", deep("not ", 50_000)),
        format!("p {{ {}", deep("a { ", 50_000)),
        format!("p {{ width: calc(1px{})", deep(" + 1%", 100_000)),
        format!("p {{ width: calc(min(1%,2px){})", deep(" * 2", 100_000)),
        "p { font-size: 1e999px; width: calc(1px / 0); margin: -1e999em; line-height: 1e999 }".into(),
        "p { z-index: 99999999999999; order: calc(1e30); grid-row: 99999999999; opacity: calc(0/0) }".into(),
        "\u{0}\\\u{fffd}'\"/*@import url(\n@media{;}}])".into(),
    ];
    for c in &cases {
        let p = sheet(c);
        assert!(p.style("y").text.font_size.is_finite(), "{:.40}", c);
    }
}

/// Mutates valid CSS at random; only checks that nothing panics.
#[test]
fn mutated_css_does_not_panic() {
    let seed = include_str!("../src/ua.css").to_owned()
        + "@import url(x) layer(a.b) supports(display:grid) screen; @layer q,r; @media (100px<=width<900px){p{color:red}}\
           @font-face{font-family:x;src:url(a) format(b),local(c);unicode-range:U+1-2} @keyframes k{from{top:0}to{top:1px}}\
           #x:nth-child(2n+1 of .a):has(> p)::before{content:'a' counter(b,upper-roman) attr(c);background:url(x) left 1px top/cover,\
           linear-gradient(to top left,red 1px 2px,blue)fixed;grid:'a b' 1fr 'c d' [x] 2fr/repeat(auto-fill,minmax(1px,1fr));\
           transform:matrix(1,2,3,4,5,6);mask:url(m) 1px/2px;background:radial-gradient(circle at 1px,red,blue 3px),conic-gradient(from 1deg,red,blue);quotes:'a' 'b';font:italic 1em/2 a,b;--v:var(--w,1px);width:calc(var(--v)*2 + 1%);box-shadow:0 0 1px red,inset 1em 2px}";
    let bytes = seed.as_bytes();
    let mut rng = 0x1234_5678_9abc_def1_u64;
    let mut next = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng % n as u64) as usize
    };
    for _ in 0..1500 {
        let start = next(bytes.len());
        let mut css = bytes[start..(start + 600).min(bytes.len())].to_vec();
        for _ in 0..next(12) {
            let at = next(css.len());
            match next(4) {
                0 => css[at] = b"(){}[]:;,'\"/*!@#.%\\-+ 09azA"[next(27)],
                1 => drop(css.remove(at)),
                2 => css.truncate(at + 1),
                _ => {
                    let from = next(css.len());
                    let piece = css[from..(from + 20).min(css.len())].to_vec();
                    css.splice(at..at, piece);
                }
            }
            if css.is_empty() {
                css.push(b'a');
            }
        }
        let html = [
            b"<style>".as_slice(),
            &css,
            b"</style><div id=x class=a><p>x",
        ]
        .concat();
        let styled = parse_html(&html, Some("utf-8"));
        compute_styles(&styled, &StyleContext::new(500.0, 500.0));
        let sheet = Stylesheet::parse(&String::from_utf8_lossy(&css), &SheetOptions::default());
        assert!(sheet.rule_count() < 1000);
    }
}

// ----- fixed-up values, registered properties, markers, quirks -----

fn quirky(html: &str) -> Page {
    let p = Page::with(html, &StyleContext::new(1000.0, 500.0));
    assert_eq!(p.doc.quirks_mode(), lean_dom::QuirksMode::Quirks);
    p
}

#[test]
fn floats_are_ignored_on_flex_and_grid_items() {
    let p = Page::new(
        "<style>i { float: left; clear: both; vertical-align: top } #c { display: contents }</style>
         <div style='display:flex'><i id=a>x</i><span id=c><i id=b>y</i></span></div>
         <div style='display:grid'><i id=g>x</i></div><p><i id=n>z</i>",
    );
    for id in ["a", "b", "g"] {
        let l = &p.style(id).layout;
        assert_eq!(
            (l.float, l.clear, l.display),
            (Float::None, Clear::None, Display::Block),
            "{id}"
        );
    }
    assert_eq!(p.style("n").layout.float, Float::Left);
}

#[test]
fn single_transforms_and_breaks() {
    let p = Page::new(
        "<style>#a { translate: 10px 50%; rotate: 45deg; scale: 2; transform: scale(3) }
         #b { rotate: z 0.5turn; scale: 1 2 3; translate: 5px }
         #c { translate: none; break-inside: avoid-column; page-break-before: always; column-fill: auto }
         #d { -webkit-column-break-after: avoid; break-before: column; outline: auto 2px }
         </style><p id=a><p id=b><p id=c><p id=d>",
    );
    let a = p.style("a");
    let ops: Vec<_> = a.transforms().cloned().collect();
    assert_eq!(ops.len(), 4);
    assert_eq!(ops[1], TransformOp::Rotate(45.0));
    assert_eq!(ops[2], TransformOp::Scale(2.0, 2.0));
    let b: Vec<_> = p.style("b").transforms().cloned().collect();
    assert_eq!(
        b[1..],
        [TransformOp::Rotate(180.0), TransformOp::Scale(1.0, 2.0)]
    );
    let c = p.style("c");
    assert!(!c.is_transformed());
    assert_eq!(c.rare.break_inside, BreakInside::AvoidColumn);
    assert_eq!(c.rare.break_before, BreakBetween::Page);
    assert_eq!(c.rare.column_fill, ColumnFill::Auto);
    let d = p.style("d");
    assert_eq!(d.rare.break_after, BreakBetween::Avoid);
    assert_eq!(d.rare.break_before, BreakBetween::Column);
    assert_eq!(
        (d.rare.outline_width, d.rare.outline_style),
        (2.0, BorderStyle::Solid)
    );
}

#[test]
fn column_gap_tells_normal_from_zero() {
    let p = Page::new(
        "<style>#a { column-gap: 0 } #b { gap: 0 } #c { gap: 3px normal } #d { gap: 4px } #e { grid-column-gap: 5px }</style>
         <p id=a><p id=b><p id=c><p id=d><p id=e><p id=f>",
    );
    let gap = |id: &str| {
        let r = &p.style(id).rare;
        (r.column_gap.to_px().unwrap(), r.column_gap_normal)
    };
    assert_eq!(gap("a"), (0.0, false));
    assert_eq!(gap("b"), (0.0, false));
    assert_eq!(gap("c"), (0.0, true));
    assert_eq!(gap("d"), (4.0, false));
    assert_eq!(gap("e"), (5.0, false));
    assert_eq!(gap("f"), (0.0, true));
}

#[test]
fn text_wrap_mode_is_part_of_white_space() {
    let p = Page::new(
        "<style>#a { text-wrap: nowrap } #b { white-space: pre; text-wrap: wrap } #c { white-space: normal; text-wrap: balance }
         #d { white-space: nowrap }</style>
         <div id=a><b id=a2>x</b></div><p id=b><p id=c><div id=d><b id=d2>",
    );
    let ws = |id: &str| p.style(id).text.white_space;
    assert_eq!(ws("a"), WhiteSpace::Nowrap);
    assert_eq!(ws("a2"), WhiteSpace::Nowrap);
    assert_eq!(ws("b"), WhiteSpace::PreWrap);
    assert_eq!(ws("c"), WhiteSpace::Normal);
    assert_eq!(ws("d2"), WhiteSpace::Nowrap);
}

#[test]
fn registered_custom_properties() {
    let p = Page::new(
        "<style>
         @property --w { syntax: '<length>'; inherits: false; initial-value: 7px }
         @property --i { syntax: '*'; inherits: true; initial-value: 3px }
         @property --bad { syntax: '<length>'; inherits: false }
         p, div, i { width: var(--w); height: var(--i) }
         #a { --w: 20px; --i: 5px; --n: 1px } #x { --w: initial } #y { --w: inherit; } #z { --w: var(--none) }
         #m { margin-left: var(--bad, 9px) }
         </style><p id=none><div id=a><i id=in>x</i><i id=x></i><i id=y></i><i id=z></i><i id=m><i id=deep></div>",
    );
    let wh = |id: &str| {
        let l = &p.style(id).layout;
        (l.width.clone(), l.height.clone())
    };
    let size = |v: f32| Size::Length(PX(v));
    assert_eq!(wh("none"), (size(7.0), size(3.0)));
    assert_eq!(wh("a"), (size(20.0), size(5.0)));
    assert_eq!(wh("in"), (size(7.0), size(5.0)));
    assert_eq!(wh("x").0, size(7.0));
    assert_eq!(wh("y").0, size(20.0));
    assert_eq!(wh("z").0, size(7.0));
    assert_eq!(wh("deep"), (size(7.0), size(5.0)));
    assert_eq!(p.style("m").layout.margin_left, px(9.0));
}

#[test]
fn marker_styles() {
    let p = Page::new(
        "<style>li::marker { color: red; content: '> ' } p::marker { color: red } li.n::marker { content: none }
         li::before::marker { color: blue }</style><ul><li id=a>x<li id=b class=n>y</ul><p id=c>z",
    );
    let get = |id: &str| p.map.marker(p.node(id));
    let a = get("a").expect("a marker style");
    assert_eq!(a.text.color, Rgba::rgb(255, 0, 0));
    assert!(matches!(a.rare.content, Content::Items(_)));
    assert_eq!(
        get("b").map(|s| s.rare.content.clone()),
        Some(Content::None)
    );
    assert!(get("c").is_none());
    assert_eq!(p.style("a").text.color, Rgba::rgb(0, 0, 0));
}

#[test]
fn quirky_margins() {
    // Which margins layout may leave out: those of the built-in sheet.
    let html = "<style>.t{margin-top:1em}.b{margin-bottom:3px}</style>
        <p id=p><p id=t class=t><p id=b class=b><h1 id=h>x</h1><ul id=u></ul><div id=d>x</div>";
    let p = quirky(html);
    let q = |id: &str| p.style(id).layout.quirky_margins;
    assert_ne!(q("p") & 1, 0);
    assert_ne!(q("p") & 2, 0);
    assert_eq!(q("t") & 1, 0);
    assert_ne!(q("t") & 2, 0);
    assert_ne!(q("b") & 1, 0);
    assert_eq!(q("b") & 2, 0);
    assert_ne!(q("h") & 1, 0);
    assert_eq!(q("h") & 2, 0);
    assert_ne!(q("u") & 1, 0);
    assert_eq!(q("d"), 0);
    let p = Page::new(html);
    assert_eq!(p.style("p").layout.quirky_margins, 0);
    // Pages cannot set the flags.
    let p = quirky("<style>div{-lean-quirky-margins:3}</style><div id=d>x");
    assert_eq!(p.style("d").layout.quirky_margins, 0);
}

#[test]
fn quirky_tables_take_the_color_of_the_body() {
    let html = "<body text=green><font color=red size=6><table id=t><tr><td id=c>x</table></font>";
    let p = quirky(html);
    assert_eq!(p.style("t").text.color, Rgba::rgb(0, 128, 0));
    assert_eq!(p.style("c").text.color, Rgba::rgb(0, 128, 0));
    assert_eq!(p.style("c").text.font_size, 16.0);
    let p = Page::new(html);
    assert_eq!(p.style("c").text.color, Rgba::rgb(255, 0, 0));
}

#[test]
fn style_queries_ask_the_parent() {
    let p = sheet(
        "body { --caps: true; --two: a  b } #y { --caps: no }\
         p { @container style(--caps: true) { text-transform: uppercase; b { left: 9px } } }\
         @container style(--two: a b) and (not style(--none)) { #x { top: 1px } }\
         @container style((--none) or (--caps)) { #x { right: 2px } }\
         @container style(--none) { #x { top: 3px } }\
         @container style(--caps: true) and (width > 1px) { #x { top: 4px } }\
         @container style(--caps: true) { @container style(--none) { #x { top: 5px } } }\
         @container named style(--caps: true) { #x { top: 6px } }\
         html { @container (not style(--none)) { top: 7px } }",
    );
    let x = p.style("x");
    assert_eq!((&x.layout.top, &x.layout.right), (&px(1.0), &px(2.0)));
    // Its own value is only for its children.
    assert_eq!(p.style("y").text.text_transform, TextTransform::Uppercase);
}

#[test]
fn effects_make_stacking_contexts() {
    let p = |css: &str| sheet(&format!("#x {{ {css} }}")).style("x").clone();
    for css in [
        "isolation: isolate",
        "mix-blend-mode: multiply",
        "clip-path: inset(1px 5% round 3px / 2px 1px) border-box",
        "clip-path: polygon(0 0, 1px 1px) border-box",
        "will-change: color, opacity",
        "opacity: .5",
        "mask-image: url(x)",
    ] {
        assert!(p(css).is_isolated() && !p(css).holds_fixed(), "{css}");
    }
    for css in [
        "filter: blur(1px) url(x)",
        "-webkit-backdrop-filter: blur(1px)",
        "will-change: transform",
    ] {
        assert!(p(css).is_isolated() && p(css).holds_fixed(), "{css}");
    }
    for css in [
        "filter: none; clip-path: none; mix-blend-mode: normal; will-change: auto, color",
        "filter: blur; isolation: no; mix-blend-mode: x",
        "isolation: isolate; @supports (filter: url(x)) { filter: blur(1px) } isolation: auto",
        "filter: blur(-1px); filter: sepia(-1) none",
        "backdrop-filter: none; filter: drop-shadow(red)",
    ] {
        assert!(!p(css).is_isolated(), "{css}");
    }
}

#[test]
fn filters_and_blending() {
    use FilterFunction::*;
    let p = |css: &str| {
        sheet(&format!("#x {{ color: lime; {css} }}"))
            .style("x")
            .clone()
    };
    let x = p(
        "filter: blur(2px) brightness(50%) contrast(3) opacity(7) invert() hue-rotate(.5turn);
        -webkit-backdrop-filter: saturate(180%) blur(20px) url(#x); mix-blend-mode: color-dodge",
    );
    let want = [
        Blur(2.0),
        Brightness(0.5),
        Contrast(3.0),
        Opacity(1.0),
        Invert(1.0),
        HueRotate(180.0),
    ];
    assert_eq!(x.rare.filter[..], want);
    assert_eq!(x.rare.backdrop_filter[..], [Saturate(1.8), Blur(20.0), Url]);
    assert_eq!(x.rare.mix_blend_mode, BlendMode::ColorDodge);
    let shadow = |v: &str| p(&format!("filter: drop-shadow({v})")).rare.filter[0];
    let red = Color::Rgba(Rgba::rgb(255, 0, 0));
    let want = |blur, color| DropShadow {
        x: 1.0,
        y: -2.0,
        blur,
        color,
    };
    assert_eq!(shadow("1px -2px 3px red"), want(3.0, red));
    assert_eq!(shadow("red 1px -2px"), want(0.0, red));
    assert_eq!(shadow("1px -2px"), want(0.0, Color::Current));
    // The names of the old property stand for the same.
    let masks = |css: &str| p(css).rare.mask_composite.to_vec();
    use MaskComposite::{Add, Exclude, Intersect};
    assert_eq!(
        masks("-webkit-mask-composite: xor, source-in"),
        [Exclude, Intersect]
    );
    assert_eq!(
        masks("mask: url(a) exclude, url(b) luminance"),
        [Exclude, Add]
    );
    assert_eq!(masks("mask-composite: exclude; mask: url(a)"), []);
}

#[test]
fn math_functions() {
    let p = |v: &str| {
        sheet(&format!("#x {{ left: {v} }}"))
            .style("x")
            .layout
            .left
            .clone()
    };
    for (v, want) in [
        ("mod(18px, 5px)", 3.0),
        ("mod(-18px, 5px)", 2.0),
        ("rem(-18px, 5px)", -3.0),
        ("round(up, 101px, 10px)", 110.0),
        ("round(17px, 5px)", 15.0),
        ("round(to-zero, -17px, 5px)", -15.0),
        ("calc(round(2.6) * 1px)", 3.0),
        ("abs(-2em)", 32.0),
        ("calc(1px * sign(-3px))", -1.0),
        ("hypot(3px, 4px)", 5.0),
        ("calc(1px * pow(2, 3) + 1px * sqrt(9))", 11.0),
    ] {
        assert_eq!(p(v), px(want), "{v}");
    }
    for v in [
        "mod(1px, 1)",
        "abs(5%)",
        "sqrt(4px)",
        "mod(1px)",
        "calc(1px * mod(1, 0) / 0)",
    ] {
        let _ = p(v);
    }
}

#[test]
fn local_clip_paths_keep_their_fragment() {
    let st = inline("clip-path:url('#cut')");
    assert!(matches!(st.rare.clip_path.as_deref(), Some(ClipPath::Fragment(u)) if &**u == "#cut"));
}

#[test]
fn data_urls_keep_their_white_space() {
    let p = sheet("#x { background-image: url('data:image/svg+xml,<svg \\\n\twidth=\"1\">') }");
    let want = BackgroundImage::Url("data:image/svg+xml,<svg %09width=\"1\">".into(), 1.0);
    assert_eq!(p.style("x").visual.background_image[..], [want]);
}

#[test]
fn pseudo_elements_of_the_root_use_its_font_size() {
    let p = Page::new("<style>html { font-size: 30px } html::before { content: ''; width: 2rem }");
    let root = p.doc.document_element().unwrap();
    let width = p.map.before(root).unwrap().layout.width.clone();
    assert_eq!(width, Size::Length(PX(60.0)));
}

#[test]
fn clip_path_data() {
    let path = |data: &str| match inline(&format!("clip-path: path({data})"))
        .rare
        .clip_path
        .as_deref()
    {
        Some(ClipPath::Path(d, even_odd)) => Some((d.to_string(), *even_odd)),
        _ => None,
    };
    for data in [
        "M0 0",
        "M0,0 10-10.5.5.5 z",
        "m1e3 2E-1 l+1 -.5L3,4,5,6 H1v2 3 c1 2 3 4 5 6 S1 2 3 4 q1 2 3 4T1 2",
        "M0 0a1 2 30 01.5.5 1 1 0 1,0 3 4Z M1 1",
    ] {
        assert_eq!(path(&format!("'{data}'")), Some((data.into(), false)));
    }
    assert_eq!(path("evenodd, 'M0 0'"), Some(("M0 0".into(), true)));
    assert_eq!(path("nonzero, 'M0 0'"), Some(("M0 0".into(), false)));
    for bad in [
        "''",
        "'L0 0'",
        "'M0'",
        "'M0 0 1'",
        "'M0 0,'",
        "'M0 0 a1 2 3 2 0 1 1'",
        "'M0 0 x'",
        "M0",
        "'M0 0 h'",
    ] {
        assert_eq!(path(bad), None, "{bad}");
    }
}

#[test]
fn new_longhands() {
    let st = inline("font-synthesis: style small-caps; content-visibility: auto; contain-intrinsic-size: auto 30px 2em; text-orientation: upright; text-combine-upright: all; counter-set: a b 3; text-wrap: pretty");
    assert_eq!(
        (st.text.font_synthesis_weight, st.text.font_synthesis_style),
        (FontSynthesis::None, FontSynthesis::Auto)
    );
    assert_eq!(st.text.text_combine_upright, TextCombineUpright::All);
    let (w, h) = (
        st.rare.contain_intrinsic_width,
        st.rare.contain_intrinsic_height,
    );
    assert_eq!((w.is_auto(), w.px()), (true, Some(30.0)));
    assert_eq!((h.is_auto(), h.px()), (false, Some(32.0)));
    assert_eq!(IntrinsicLength::NONE.px(), None);
    assert!(st.contains().has(Contain::PAINT) && !st.contains().has(Contain::SIZE));
    assert!(st.is_isolated());
    let set: Vec<i32> = st.rare.counter_set.iter().map(|c| c.value).collect();
    assert_eq!(set, [0, 3]);
    assert_eq!(st.text.text_wrap_style, TextWrapStyle::Pretty);
    for bad in [
        "font-synthesis: weight weight",
        "contain-intrinsic-size: -1px",
        "content-visibility: none",
    ] {
        let st = inline(bad);
        assert_eq!(st, inline(""), "{bad}");
    }
    assert!(inline("content-visibility: hidden")
        .contains()
        .has(Contain::SIZE));
}

#[test]
fn language_is_inherited() {
    let p = Page::new(
        "<html lang=de><p id=a>x<b id=b lang=''>y</b><input id=c width=9 lang=' ja '></p>",
    );
    let lang = |id: &str| p.style(id).text.lang.as_deref().map(|l| l.to_string());
    assert_eq!(
        [lang("a"), lang("b"), lang("c")],
        [Some("de".into()), None, Some("ja".into())]
    );
    assert_eq!(p.style("c").layout.width, inline("").layout.width);
}

#[test]
fn logical_properties_follow_the_writing_mode() {
    // CSS Writing Modes 4, section 6.4: the sides of block-start, block-end,
    // inline-start and inline-end; T, R, B and L are 1, 2, 3 and 4.
    let table = [
        ("horizontal-tb", "ltr", [1, 3, 4, 2]),
        ("horizontal-tb", "rtl", [1, 3, 2, 4]),
        ("vertical-rl", "ltr", [2, 4, 1, 3]),
        ("vertical-rl", "rtl", [2, 4, 3, 1]),
        ("sideways-rl", "ltr", [2, 4, 1, 3]),
        ("sideways-rl", "rtl", [2, 4, 3, 1]),
        ("vertical-lr", "ltr", [4, 2, 1, 3]),
        ("vertical-lr", "rtl", [4, 2, 3, 1]),
        ("sideways-lr", "ltr", [4, 2, 3, 1]),
        ("sideways-lr", "rtl", [4, 2, 1, 3]),
    ];
    for (mode, direction, sides) in table {
        let set = |property: &str, value: &str| {
            let physical = ["", "top", "right", "bottom", "left"];
            let names = ["block-start", "block-end", "inline-start", "inline-end"];
            let logical: String = (names.iter().zip(1..))
                .map(|(n, i)| {
                    format!(
                        "{};",
                        property
                            .replace('@', n)
                            .replace('#', &value.replace('N', &i.to_string()))
                    )
                })
                .collect();
            let other: String = (sides.iter().zip(1..))
                .map(|(&s, i)| {
                    format!(
                        "{};",
                        property
                            .replace('@', physical[s])
                            .replace('#', &value.replace('N', &i.to_string()))
                    )
                })
                .collect();
            let flow = format!("writing-mode: {mode}; direction: {direction};");
            assert_eq!(
                inline(&format!("{flow}{logical}")),
                inline(&format!("{flow}{other}")),
                "{flow} {property} {value}"
            );
        };
        for value in ["Npx", "Nem", "calc(var(--x, N) * 1px)"] {
            set("margin-@: #", value);
            set("padding-@: #", value);
            set("border-@: # solid", value);
        }
        set("border-@-color: rgb(#, 0, 0)", "N");
        let flow = format!("writing-mode: {mode}; direction: {direction};");
        let both = |a: &str, b: &str| {
            assert_eq!(
                inline(&format!("{flow}{a}")),
                inline(&format!("{flow}{b}")),
                "{flow} {a}"
            )
        };
        let vertical = mode != "horizontal-tb";
        let (w, h) = if vertical {
            ("height", "width")
        } else {
            ("width", "height")
        };
        both(
            "inline-size: 1em; min-block-size: 2px; max-inline-size: 3px",
            &format!("{w}: 1em; min-{h}: 2px; max-{w}: 3px"),
        );
        both(
            "-webkit-logical-width:1em;-webkit-min-logical-height:2px;-webkit-max-logical-width:3px",
            &format!("{w}:1em;min-{h}:2px;max-{w}:3px"),
        );
        both(
            "-webkit-logical-height:3em;-webkit-min-logical-width:2px;-webkit-max-logical-height:8em",
            &format!("{h}:3em;min-{w}:2px;max-{h}:8em"),
        );
        let (x, y) = if vertical { ("y", "x") } else { ("x", "y") };
        both(
            "overflow-inline: scroll; overflow-block: hidden",
            &format!("overflow-{x}: scroll; overflow-{y}: hidden"),
        );
        both(
            "contain-intrinsic-inline-size: 5px",
            &format!("contain-intrinsic-{w}: 5px"),
        );
        both(
            "width: 100vi; height: 100vb",
            if vertical {
                "width: 100vh; height: 100vw"
            } else {
                "width: 100vw; height: 100vh"
            },
        );
        // A corner is between the two sides its name says.
        let name = |a: usize, b: usize| {
            let n = ["", "top", "right", "bottom", "left"];
            let (a, b) = if a % 2 == 1 { (a, b) } else { (b, a) };
            format!("border-{}-{}-radius", n[a], n[b])
        };
        for (logical, a, b) in [
            ("start-start", 0, 2),
            ("start-end", 0, 3),
            ("end-start", 1, 2),
            ("end-end", 1, 3),
        ] {
            both(
                &format!("border-{logical}-radius: 7px 8px"),
                &format!("{}: 7px 8px", name(sides[a], sides[b])),
            );
        }
        both(
            "margin: 1px; margin-block-start: 2px; margin: 3px",
            "margin: 3px",
        );
    }
}

#[test]
fn lines_of_another_kind_need_a_block() {
    let p = Page::new("<p><b id=a style='writing-mode: vertical-rl'>x <i id=b>y</i></b><b id=c style='writing-mode: horizontal-tb'>z</b>");
    let display = |id: &str| p.style(id).layout.display;
    assert_eq!(
        [display("a"), display("b"), display("c")],
        [Display::InlineBlock, Display::Inline, Display::Inline]
    );
    // The margins of the built-in sheet are logical.
    let p = Page::new("<div style='writing-mode: vertical-lr'><p id=p>");
    let l = &p.style("p").layout;
    assert_eq!(
        (l.margin_top.clone(), l.margin_left.clone()),
        (
            LengthOrAuto::Length(LengthPercentage::ZERO),
            LengthOrAuto::Length(PX(16.0))
        )
    );
}

/// Rules that need an attribute are left out early for elements without it.
#[test]
fn attributes_of_all_kinds_are_found() {
    let p = Page::new(
        "<style>
         [Title] { top: 1px } [data-x='1' i] { left: 1px } :link { right: 1px }
         [viewBox] { bottom: 1px } :not([title]) { z-index: 1 } :is([title], [lang]) { order: 1 }
         [title]::before { content: 'x' } [*|href] { flex-grow: 3 }
         p[title] > [data-x] { opacity: .5 }</style>
         <p id=a title=t><b id=b data-x=1></b></p><a id=c href=x>x</a><p id=d lang=en></p>
         <svg id=e viewBox='0 0 1 1'><a id=f xlink:href=x></a></svg><p id=g class=title></p>",
    );
    let st = |id: &str| p.style(id);
    let set = |v: &LengthOrAuto| *v == px(1.0);
    let of = |f: &dyn Fn(&ComputedStyle) -> bool| -> String {
        "abcdefg"
            .chars()
            .filter(|c| f(&st(&c.to_string())))
            .collect()
    };
    assert_eq!(of(&|s| set(&s.layout.top)), "a");
    assert_eq!(of(&|s| set(&s.layout.left)), "b");
    assert_eq!(of(&|s| set(&s.layout.right)), "cf");
    assert_eq!(of(&|s| set(&s.layout.bottom)), "e");
    assert_eq!(of(&|s| s.rare.order == 1), "ad");
    assert_eq!(of(&|s| s.rare.flex_grow == 3.0), "cf");
    assert_eq!(of(&|s| s.rare.opacity == 0.5), "b");
    assert_eq!(
        of(&|s| s.layout.z_index != lean_style::ZIndex::Auto),
        "bcdefg"
    );
    assert!(p.map.before(p.node("a")).is_some() && p.map.before(p.node("g")).is_none());
}

#[test]
fn grid_values_as_text() {
    let check = |property: &str, value: &str, want: &str| {
        let html = format!("<div style='font-size:10px;{property}:{value}'>");
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
        let mut all = doc.descendants(doc.root());
        let div = all
            .find(|n| doc.tag(*n) == Some(lean_dom::atoms::DIV))
            .unwrap();
        let got = lean_style::grid_value(map.get(div).unwrap(), property);
        assert_eq!(got.as_deref(), Some(want), "{property}: {value}");
    };
    let same = |property: &str, value: &str| check(property, value, value);
    for v in [
        "none",
        "[a] 1px repeat(auto-fill, 2px [b] 3px) 4px [d]",
        "minmax(4%, auto) fit-content(50%) minmax(min-content, 5fr)",
        "calc(50% + 10px)",
    ] {
        same("grid-template-columns", v);
    }
    check("grid-template-rows", "[a b] 2em", "[a b] 20px");
    same("grid-template-areas", "\"a a .\" \"b c c\"");
    check("grid-auto-flow", "row dense", "dense");
    same("grid-auto-rows", "1px 2fr");
    same("grid-auto-columns", "auto");
    check("grid-row-start", "span 1 i", "span i");
    same("grid-row-start", "1 a");
    same("grid-row-start", "a");
    check("grid-row", "a", "a");
    check("grid-row", "a / a", "a");
    check("grid-row", "2 / auto", "2");
    same("grid-column", "2 / span 3 k");
    check("grid-area", "auto / i / auto / i", "auto / i");
    same("grid-area", "auto / i / 2 j");
}

#[test]
fn first_letter_styles() {
    let html = "<style>p{font-size:10px;color:red} p::first-letter{font-size:3em;position:absolute}
        i:first-letter{float:left} li::first-letter{display:none}</style><p><i></i><b></b><li>";
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
    let of = |tag| {
        let mut all = doc.descendants(doc.root());
        let n = all.find(|n| doc.tag(*n) == Some(tag)).unwrap();
        map.first_letter(n)
    };
    assert!(map.has_first_letters());
    let p = of(lean_dom::atoms::P).unwrap();
    assert_eq!(p.text.font_size, 30.0);
    assert_eq!(p.text.color, Rgba::rgb(255, 0, 0));
    assert_eq!(p.layout.display, Display::Inline);
    assert_eq!(p.layout.position, Position::Static);
    let i = of(lean_dom::atoms::I).unwrap();
    assert_eq!(i.layout.display, Display::Block);
    assert!(of(lean_dom::atoms::B).is_none());
    // `display` does not apply.
    let li = of(lean_dom::atoms::LI).unwrap();
    assert_eq!(li.layout.display, Display::Inline);
}

/// WPT css/css-flexbox/flexbox_first-letter.html.
#[test]
fn a_first_letter_is_no_item() {
    let html =
        "<style>div{display:flex;order:3} div::first-letter{order:2;flex:2 3 4px;align-self:center;
        justify-self:end;transform:scale(2);margin-left:5px}</style><div>Triceratops</div>";
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
    let div = doc
        .descendants(doc.root())
        .find(|n| doc.tag(*n) == Some(lean_dom::atoms::DIV))
        .unwrap();
    let letter = map.first_letter(div).unwrap();
    let of = |name| lean_style::property_value(letter, name).unwrap();
    assert_eq!(
        ["order", "flex-grow", "flex-shrink", "flex-basis"].map(of),
        ["0", "0", "1", "auto"]
    );
    assert_eq!(
        ["align-self", "justify-self", "transform", "margin-left"].map(of),
        ["auto", "auto", "none", "5px"]
    );
    assert_eq!(map.get(div).unwrap().rare.order, 3);
}

#[test]
fn safe_alignment() {
    let of = |v: &str| {
        let html = format!("<div style='align-self:center;align-self:{v}'>");
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
        let mut all = doc.descendants(doc.root());
        let div = all.find(|n| doc.tag(*n) == Some(lean_dom::atoms::DIV));
        map.get(div.unwrap()).unwrap().rare.align_self
    };
    assert_eq!(of("safe end"), Align::SafeEnd);
    assert_eq!(of("safe end").safety(), (Align::End, true));
    assert_eq!(of("unsafe end"), Align::UnsafeEnd);
    assert_eq!(of("safe end").as_str(), "safe end");
    // Nonsense.
    assert_eq!(of("safe baseline"), Align::Center);
    assert_eq!(of("safe"), Align::Center);
}

#[test]
fn sizes_by_function_and_by_font() {
    let r = inline("width: stretch; min-width: fit-content(30px); max-width: fit-content(50%); flex-basis: max-content");
    assert_eq!(r.layout.width, Size::Stretch);
    for (size, len) in [(&r.layout.min_width, 30.0), (&r.layout.max_width, 100.0)] {
        let (_, l) = size.within().unwrap();
        assert_eq!(l.resolve(200.0), len);
    }
    assert!(matches!(&r.rare.flex_basis, FlexBasis::Size(s) if **s == Size::MaxContent));
    assert_eq!(
        inline("flex-basis: content").rare.flex_basis,
        FlexBasis::Content
    );
    assert_eq!(inline("flex-line-count: 3").rare.flex_line_count, 3);
    for bad in ["0", "-1", "1.5", "auto"] {
        let r = inline(&format!("flex-line-count: 2; flex-line-count: {bad}"));
        assert_eq!(r.rare.flex_line_count, 2, "{bad}");
    }
}

/// Only what would stand in a line remembers that it was taken out of one.
#[test]
fn boxes_taken_out_of_lines() {
    let of = |decls: &str| inline(decls).layout.from_line;
    assert!(of("position: absolute; display: inline"));
    assert!(!of("position: absolute; display: block"));
    assert!(!of("display: inline"));
}

// ----- properties that few pages set -----

#[test]
fn rare_properties_cost_nothing_until_used() {
    let s = inline("color: red; display: flex");
    assert!(s.text.fine.is_none() && s.rare.extra.is_none());
    assert_eq!(*s.fine(), FineStyle::default());
    assert_eq!(*s.extra(), ExtraStyle::default());
    // The initial values do not count.
    let s = inline("font: 12px serif; resize: none; caret-color: auto");
    assert!(s.text.fine.is_none() && s.rare.extra.is_none());
}

#[test]
fn values_as_scripts_see_them() {
    for (property, value, want) in [
        ("color-scheme", "only light", "light only"),
        (
            "font-feature-settings",
            "\"tnum\", \"liga\" off, \"tnum\" 2",
            "\"liga\" 0, \"tnum\" 2",
        ),
        (
            "font-variation-settings",
            "\"wght\" 450.5",
            "\"wght\" 450.5",
        ),
        (
            "font-variant-numeric",
            "tabular-nums slashed-zero",
            "tabular-nums slashed-zero",
        ),
        (
            "font-variant",
            "small-caps lining-nums",
            "small-caps lining-nums",
        ),
        ("text-underline-offset", "0.25em", "4px"),
        ("-webkit-text-stroke", "2px red", "2px rgb(255, 0, 0)"),
        ("-webkit-text-fill-color", "currentcolor", "rgb(0, 0, 0)"),
        ("-webkit-text-security", "disc", "disc"),
        ("touch-action", "pan-y pan-x", "pan-x pan-y"),
        ("resize", "vertical", "vertical"),
        ("perspective", "2em", "32px"),
        (
            "border-image",
            "url(a.png) 30 fill / 2px 1 / 3px round",
            "url(\"a.png\") 30 fill / 2px 1 / 3px round",
        ),
        ("text-box", "trim-both cap alphabetic", "cap alphabetic"),
        (
            "offset",
            "path(\"m 1 2 h 3\") 50% auto 45deg",
            "path(\"M 1 2 H 4\") 50% auto 45deg",
        ),
        (
            "shape-outside",
            "circle(50%) padding-box",
            "circle(50% at 50% 50%) padding-box",
        ),
        ("zoom", "150%", "1.5"),
        ("white-space", "wrap", "normal"),
        ("white-space", "preserve nowrap", "pre"),
        ("grid-template-areas", "\"a .b\" \".a.\"", ""),
        (
            "grid-template-areas",
            "\"a.b\"\"a...b\"",
            "\"a . b\" \"a . b\"",
        ),
        ("margin", "1px 2px 1px", "1px 2px"),
        (
            "font",
            "italic 12px/2 \"A B\", serif",
            "italic 12px / 2 \"A B\", serif",
        ),
        (
            "transition",
            "opacity 1s ease-in, left 0s 2s",
            "opacity 1s ease-in, left 0s 2s",
        ),
        ("background", "red", "rgb(255, 0, 0)"),
        ("opacity", "calc(25% + 25%)", "0.5"),
        (
            "text-shadow",
            "1px 1px calc(1px - 3px)",
            "rgb(0, 0, 0) 1px 1px 0px",
        ),
    ] {
        let s = inline(&format!("{property}: {value}"));
        let got = property_value(&s, property).unwrap_or_default();
        let want = if want.is_empty() { "none" } else { want };
        assert_eq!(got, want, "{property}: {value}");
    }
    // Every longhand has a text but one.
    let s = ComputedStyle::default();
    for name in [
        "cursor", "contain", "quotes", "content", "clip", "mask", "columns", "border",
    ] {
        assert!(property_value(&s, name).is_some(), "{name}");
    }
}

#[test]
fn fine_properties_inherit_and_fonts_reset_them() {
    let doc = parse_html(
        b"<style>div { font-feature-settings: 'tnum'; caret-color: red; resize: both }
          i { font: 20px serif }</style><div><b></b><i></i></div>",
        None,
    );
    let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
    let of = |tag: &str| {
        let is = |n: &NodeId| {
            doc.tag_name(*n)
                .is_some_and(|t| t.eq_ignore_ascii_case(tag))
        };
        map.get(doc.descendants(doc.root()).find(is).unwrap())
            .unwrap()
            .clone()
    };
    let (b, i) = (of("b"), of("i"));
    assert_eq!(b.fine().font_feature_settings.len(), 1);
    assert_eq!(b.fine().caret_color, Some(Color::Rgba(RED)));
    assert_eq!(b.extra().resize, Resize::None);
    assert!(i.fine().font_feature_settings.is_empty());
    assert!(i.fine().caret_color.is_some());
}

#[test]
fn colours_go_by_the_colour_scheme() {
    let of = |css: &str, dark: bool| {
        let doc = parse_html(
            format!("<p style='{css}; color: light-dark(red, blue)'>").as_bytes(),
            None,
        );
        let mut cx = StyleContext::new(800.0, 600.0);
        cx.color_scheme = if dark {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        };
        let map = compute_styles(&doc, &cx);
        let p = doc
            .descendants(doc.root())
            .find(|n| doc.tag(*n) == Some(lean_dom::atoms::P));
        map.get(p.unwrap()).unwrap().text.color
    };
    assert_eq!(of("", true), RED);
    assert_eq!(of("color-scheme: light dark", true), BLUE);
    assert_eq!(of("color-scheme: light dark", false), RED);
    assert_eq!(of("color-scheme: dark", false), BLUE);
    assert_eq!(of("color-scheme: light", true), RED);
}

#[test]
fn what_nobody_paints_is_not_supported() {
    assert!(supports_property("text-box", "trim-both cap alphabetic"));
    assert!(!supports_property("offset-path", "none"));
    assert!(supports_property("touch-action", "none"));
}

// ----- transforms in space -----

#[test]
fn hints_for_layers_stay_flat() {
    for (css, want) in [
        (
            "translate3d(0, 0, 0)",
            TransformOp::Translate(lp(0.0), lp(0.0)),
        ),
        ("translateZ(0)", TransformOp::Translate(lp(0.0), lp(0.0))),
        (
            "translate3d(5px, 6px, 0)",
            TransformOp::Translate(lp(5.0), lp(6.0)),
        ),
        ("scale3d(2, 3, 1)", TransformOp::Scale(2.0, 3.0)),
        ("rotate3d(0, 0, -2, 30deg)", TransformOp::Rotate(-30.0)),
        (
            "matrix3d(1,2,0,0, 3,4,0,0, 0,0,1,0, 5,6,0,1)",
            TransformOp::Matrix([1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
        ),
    ] {
        let s = inline(&format!("transform: {css}"));
        assert_eq!(s.rare.transform[..], [want], "{css}");
        assert!(!s.is_spatial() && s.holds_fixed(), "{css}");
    }
}

fn lp(v: f32) -> LengthPercentage {
    LengthPercentage::Px(v)
}

/// Where the flat steps of a style bring a point of a 200 x 100 box.
fn seen(s: &ComputedStyle, (x, y): (f32, f32)) -> (f32, f32) {
    let steps: Vec<_> = s.transforms().collect();
    steps.into_iter().rev().fold((x, y), |(x, y), op| match op {
        TransformOp::Matrix([a, b, c, d, e, f]) => (a * x + c * y + e, b * x + d * y + f),
        TransformOp::Translate(u, v) => (x + u.resolve(200.0), y + v.resolve(100.0)),
        TransformOp::Scale(u, v) => (x * u, y * v),
        TransformOp::Rotate(a) => {
            let (sin, cos) = a.to_radians().sin_cos();
            (x * cos - y * sin, x * sin + y * cos)
        }
        TransformOp::Skew(..) => unreachable!(),
    })
}

#[test]
fn what_is_seen_of_space_without_perspective() {
    for css in [
        "transform: rotateY(180deg)",
        "transform: rotateX(60deg) translate(10%, 20%)",
        "transform: rotateY(90deg) translateZ(30px)",
        "transform: translate(-50%, -50%) rotate3d(1, 2, 3, 40deg) scale3d(1, 2, 3) translate3d(50%, 25%, 9px)",
        "transform: rotate(90deg) translate(50%, 10%) rotateX(20deg)",
        "transform: matrix3d(1,0,3,0, 0,1,0,0, 0,2,1,0, 4,5,6,2)",
        "rotate: y 45deg",
        "translate: 1px 2px 3px; scale: 1 2 3",
    ] {
        let s = inline(css);
        assert!(s.is_spatial(), "{css}");
        let m = s.matrix(200.0, 100.0);
        for (x, y) in [(0.0, 0.0), (200.0, 0.0), (30.0, 100.0)] {
            let at = |i: usize| (m[i] * x + m[i + 4] * y + m[i + 12]) / m[15];
            let (u, v) = seen(&s, (x, y));
            assert!((u - at(0)).abs() < 1e-2 && (v - at(1)).abs() < 1e-2, "{css} {u} {v}");
        }
    }
}

#[test]
fn transforms_in_space_as_scripts_see_them() {
    let of = |css: &str| inline(&format!("transform: {css}")).transform_text(200.0, 100.0);
    assert_eq!(of("none"), "none");
    assert_eq!(of("translate3d(0, 0, 0)"), "matrix(1, 0, 0, 1, 0, 0)");
    assert_eq!(of("translate(50%, 10px)"), "matrix(1, 0, 0, 1, 100, 10)");
    assert_eq!(
        of("translateZ(5px)"),
        "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 5, 1)"
    );
    assert_eq!(
        of("perspective(100px)"),
        "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.01, 0, 0, 0, 1)"
    );
    for (css, name, want) in [
        (
            "transform-origin: left top 12px",
            "transform-origin",
            "0% 0% 12px",
        ),
        ("rotate: 0 1 0 45deg", "rotate", "y 45deg"),
        ("rotate: 1 1 0 45deg", "rotate", "1 1 0 45deg"),
        ("scale: 1 2 3", "scale", "1 2 3"),
        ("translate: 1px 0 3px", "translate", "1px 0px 3px"),
        (
            "transform: rotateX(10deg) scale(2)",
            "transform",
            "rotate3d(1, 0, 0, 10deg) scale(2)",
        ),
    ] {
        assert_eq!(
            property_value(&inline(css), name).as_deref(),
            Some(want),
            "{css}"
        );
    }
}

#[test]
fn odd_numbers_in_space() {
    for css in [
        "perspective(0) rotateY(1e38deg) translateZ(1e38px)",
        "matrix3d(0,0,0,0, 0,0,0,0, 0,0,0,0, 0,0,0,0)",
        "rotate3d(0, 0, 0, 90deg) rotate3d(1e38, 1e38, 1e38, 1e38turn)",
        "scale3d(1e38, 1e38, 1e38) scale3d(1e38, 1e38, 1e38) translateZ(1px)",
        "translateX(50%) perspective(9px) rotateY(9deg) translateX(50%) rotateX(1deg) translate(50%, 50%)",
    ] {
        let s = inline(&format!("transform: {css}"));
        assert!(!s.rare.transform.is_empty(), "{css}");
        assert!(s.matrix(1e7, 1e7).iter().all(|v| v.is_finite()), "{css}");
        assert!(s.transform_text(0.0, 0.0).starts_with("matrix"), "{css}");
    }
    assert!(inline("transform: rotate3d(1, 1, 45deg)")
        .rare
        .transform
        .is_empty());
    assert!(inline("transform: perspective(-1px)")
        .rare
        .transform
        .is_empty());
}

#[test]
fn perspective_and_preserved_space_hold_fixed_boxes() {
    assert!(inline("perspective: 100px").holds_fixed());
    assert!(inline("transform-style: preserve-3d").holds_fixed());
    assert!(!inline("resize: both; transform-style: flat").holds_fixed());
}

#[test]
fn font_resets_what_it_does_not_say() {
    let kerning = |css: &str| {
        let page = Page::new(&format!(
            "<style>{css}</style><section style='font-kerning: none; font-optical-sizing: none'><div id=x class=a></div></section>"
        ));
        let s = page.style("x");
        (
            s.fine().font_kerning.as_str(),
            s.fine().font_optical_sizing.as_str(),
        )
    };
    for (css, want) in [
        ("", ("none", "none")),
        (".a { font: 12px serif }", ("auto", "auto")),
        (".a { font: inherit }", ("none", "none")),
        (".a { font: initial }", ("auto", "auto")),
        (".a { font: var(--no, 12px serif) }", ("auto", "auto")),
        (".a { font: var(--no) }", ("none", "none")),
        (".a { font: 12px serif; font-kerning: normal }", ("normal", "auto")),
        (".a { font-kerning: normal; font: 12px serif }", ("auto", "auto")),
        (".a { font-kerning: normal; font: inherit }", ("none", "none")),
        (".a { font-kerning: normal !important; font: 12px serif }", ("normal", "auto")),
        ("@layer a { .a { font: 12px serif } } .a { font-kerning: revert-layer }", ("auto", "auto")),
        ("@layer a { .a { font-kerning: normal } } .a { font: revert-layer }", ("normal", "none")),
        ("@layer a { .a { font-kerning: normal } } .a { font: 1px a; font-kerning: revert-layer }", ("normal", "auto")),
    ] {
        assert_eq!(kerning(css), want, "{css}");
    }
}

#[test]
fn background_position_by_axis() {
    let position = |css: &str| {
        let page = Page::new(&format!(
            "<style>{css}</style><div style='background-position: 7px 8px'><div id=x class=a></div></div>"
        ));
        let s = page.style("x");
        let get = |p| lean_style::property_value(&s, p).unwrap();
        let whole = get("background-position");
        let (x, y) = (get("background-position-x"), get("background-position-y"));
        if !whole.contains(',') {
            assert_eq!(whole, format!("{x} {y}"));
        }
        whole
    };
    for (css, want) in [
        ("", "0% 0%"),
        (".a { background-position-x: 5px }", "5px 0%"),
        (".a { background-position-y: bottom }", "0% 100%"),
        (
            ".a { background-position-x: right 10%; background-position-y: center }",
            "90% 50%",
        ),
        // The later one counts.
        (
            ".a { background-position: 1px 2px; background-position-x: 5px }",
            "5px 2px",
        ),
        (
            ".a { background-position-x: 5px; background-position: 1px 2px }",
            "1px 2px",
        ),
        (
            ".a { background-position-x: 5px; background: red; background-position-y: 3px }",
            "0% 3px",
        ),
        (
            ".a { background-position-x: 5px !important; background-position: 1px 2px }",
            "5px 2px",
        ),
        (".a { background-position-x: inherit }", "7px 0%"),
        (
            ".a { background-position: 1px 2px; background-position-x: initial }",
            "0% 2px",
        ),
        (
            ".a { --p: 4px; background: url(a) 1px 2px; background-position-x: var(--p) }",
            "4px 2px",
        ),
        // From the shorthand of the layer below.
        (
            "@layer { .a { background-position: 1px 2px } } .a { background-position-x: revert-layer }",
            "1px 2px",
        ),
        // Lists are repeated.
        (
            ".a { background-position: 1px 2px, 3px 4px; background-position-x: 5px }",
            "5px 2px, 5px 4px",
        ),
        (
            ".a { background-position-x: 1px, 2px; background-position-y: 9px }",
            "1px 9px, 2px 9px",
        ),
        (".a { background-position-x: top }", "0% 0%"),
        (".a { background-position-x: center 5px }", "0% 0%"),
    ] {
        assert_eq!(position(css), want, "{css}");
    }
}

#[test]
fn colours_of_wide_spaces() {
    let color = |value: &str| {
        let page = Page::new(&format!(
            "<div id=x style='color: red; color: {value}'></div>"
        ));
        let c = page.style("x").text.color;
        (c.r, c.g, c.b, c.a)
    };
    for (value, want) in [
        ("color(srgb 0 0.5 1)", (0, 128, 255, 255)),
        // White is white everywhere, and what sRGB lacks is cut off.
        ("color(display-p3 1 1 1)", (255, 255, 255, 255)),
        ("color(display-p3-linear 1 1 1)", (255, 255, 255, 255)),
        ("color(a98-rgb 1 1 1)", (255, 255, 255, 255)),
        ("color(prophoto-rgb 1 1 1)", (255, 255, 255, 255)),
        ("color(rec2020 1 1 1)", (255, 255, 255, 255)),
        ("color(display-p3 0 1 0 / 0.5)", (0, 255, 0, 128)),
        ("color(display-p3 0.5 0.4 0.3)", (132, 101, 73, 255)),
        // There and back.
        (
            "color(from rgb(10 100 200) display-p3 r g b)",
            (10, 100, 200, 255),
        ),
        (
            "color(from rgb(10 100 200) a98-rgb r g b)",
            (10, 100, 200, 255),
        ),
        (
            "color(from rgb(10 100 200) prophoto-rgb r g b)",
            (10, 100, 200, 255),
        ),
        (
            "color(from rgb(10 100 200) rec2020 r g b)",
            (10, 100, 200, 255),
        ),
        ("color(display-p3 1e30 -1e30 none)", (255, 0, 255, 255)),
        ("contrast-color(white)", (0, 0, 0, 255)),
        ("contrast-color(navy)", (255, 255, 255, 255)),
        ("alpha(from rgb(1 2 3) / 0.5)", (1, 2, 3, 128)),
        ("rgb(10%, 20, 30%)", (255, 0, 0, 255)),
    ] {
        assert_eq!(color(value), want, "{value}");
    }
}

#[test]
fn conditions_as_text() {
    let media = |t: &str| condition_text("media", t);
    for (from, to) in [
        ("", ""),
        ("  all ", "all"),
        ("all and (color)", "(color)"),
        ("NOT all AND (Color)", "not all and (color)"),
        ("only screen", "screen"),
        (" ( color   ", "(color)"),
        ("  color ), ( color", "not all, (color)"),
        (" foo,", "foo, not all"),
        ("screen,print", "screen, print"),
        ("not and", "not all"),
        ("(min-width:0px)", "(min-width: 0px)"),
        ("(aspect-ratio:1/3)", "(aspect-ratio: 1 / 3)"),
        ("(100px<=WIDTH<20em)", "(100px <= width < 20em)"),
        ("(resolution: calc(6x / 2))", "(resolution: calc(3dppx))"),
        ("(resolution: 2x)", "(resolution: 2x)"),
        (
            "(color)  and  ((hover)or (not (grid)))",
            "(color) and ((hover) or (not (grid)))",
        ),
        (
            "\\{screen and (--\\(FOO: bar)",
            "\\{screen and (--\\(FOO: bar)",
        ),
        ("(orientation) and (color) or (grid)", "not all"),
    ] {
        assert_eq!(media(from), to, "{from}");
    }
    let container = |t: &str| condition_text("container", t);
    for (from, to) in [
        (
            "\\!-name (inline-size > 200px    )",
            "\\!-name (inline-size > 200px)",
        ),
        ("(calc(1em + 1px) >= width)", "(calc(1em + 1px) >= width)"),
        ("(width),(height) ,--foo", "(width), (height), --foo"),
        ("STyle(--foo:    )", "style(--foo: )"),
        (
            "style(((--FOO: BAR)) and (--bar: foo))",
            "style(((--FOO: BAR)) and (--bar: foo))",
        ),
        (
            "style(  ( --FOO: BAR) OR ( prop: val  ) )",
            "style((--FOO: BAR) or ( prop: val  ))",
        ),
        (
            "style(100px  > --\\{foo >10px)",
            "style(100px > --\\{foo > 10px)",
        ),
    ] {
        assert_eq!(container(from), to, "{from}");
    }
    assert_eq!(
        condition_text("supports", " at-rule( @supports) and (color:red) "),
        "at-rule(@supports) and (color:red)"
    );
    // Nothing to fall over.
    media(&"(".repeat(5000));
    container(&"style(".repeat(5000));
}

#[test]
fn media_features_and_their_values() {
    let mut cx = StyleContext::new(1000.0, 500.0);
    cx.device_pixel_ratio = 2.0;
    let is = |q: &str| MediaQueryList::parse(q).matches(&cx);
    // A feature is known if it or its opposite is true.
    let known = |f: &str| is(&format!("({f}), not all and ({f})"));
    for f in [
        "width >= -1px",
        "min-width: -100px",
        "0px < width <= 1000px",
        "color",
        "min-color: 8",
        "color > 1",
        "monochrome: 0",
        "aspect-ratio: calc(-1)/2",
        "resolution: calc(1x + 96dpi)",
        "resolution < infinite",
        "scripting: enabled",
        "grid: 0",
        "-webkit-transform-3d",
    ] {
        assert!(known(f), "{f}");
    }
    for f in [
        "min-width",
        "0px < width > 5px",
        "width > = 0px",
        "0px = width = 0px",
        "dynamic-range: 0",
        "color-gamut: dci-p3",
        "prefers-contrast: high",
        "min-grid: 0",
        "min-orientation: portrait",
        "resolution: 2",
        "aspect-ratio: 1/-1",
        "display-mode: random",
        "color: 1.5",
    ] {
        assert!(!known(f), "{f}");
    }
    assert!(is(
        "(resolution: calc(1x + 96dpi)) and (-webkit-min-device-pixel-ratio: 1.5)"
    ));
    assert!(is("screen and not (min-width: 2000px)"));
    assert!(is("(max-aspect-ratio: 0/0)") && !is("(min-aspect-ratio: 0/0)"));
    assert!(is("(resolution > calc(-1dppx * sign(17px - 1rem)))"));
    assert!(!is("(scripting: none)"));
}

#[test]
fn supports_what_is_known() {
    for (text, want) in [
        ("at-rule(@supports)", true),
        ("at-rule(@support\\73)", true),
        ("at-rule(@swash)", false),
        ("at-rule(@media screen)", false),
        ("font-format(TrueType)", true),
        ("not font-format(\"woff\")", true),
        ("not font-tech(features-opentype, variations)", true),
        ("not (@page)", true),
        ("not ({ something @with [ balanced ] parens })", true),
        ("selector(&)", true),
        ("selector(> a)", false),
        ("selector(a, b)", false),
        ("selector(:is(.a))", true),
        ("selector(:is(:foo, .a))", false),
        ("selector(::-webkit-scrollbar-thumb)", true),
        ("selector(::-webkit-slider-thumb)", true),
        ("selector(::-webkit-input-placeholder)", true),
        ("selector(::-webkit-unknown-pseudo)", false),
        ("selector(x|a)", false),
        ("color: red", true),
    ] {
        assert_eq!(supports_condition(text), want, "{text}");
    }
    let p = sheet(
        "@namespace n 'http://a'; @supports selector(n|a) { #x { top: 1px } }\
         @supports selector(m|a) { #x { left: 1px } }",
    );
    let l = &p.style("x").layout;
    assert_eq!((&l.top, &l.left), (&px(1.0), &LengthOrAuto::Auto));
}

#[test]
fn references_that_are_not_well_formed() {
    for bad in [
        "var(--b,!)",
        "var(--b,;)",
        "var(--b,!important)",
        "var()",
        "var({})",
        "var({--b} x)",
        "var(--b {x}, red)",
    ] {
        let p = sheet(&format!(
            "#x {{ color: red; color: {bad}; --a: 1px; --a: {bad}; top: var(--a) }}"
        ));
        let s = p.style("x");
        assert_eq!((s.text.color, &s.layout.top), (RED, &px(1.0)), "{bad}");
    }
    // The name is only looked at when it is needed.
    for late in ["var(b)", "var(--b x)", "var(1px)", "var({--b, --c})"] {
        let p = sheet(&format!("#x {{ color: red; color: {late} }}"));
        assert_ne!(p.style("x").text.color, RED, "{late}");
    }
    let p = sheet("#x { color: red; color: var(--a, \"\n) }");
    assert_eq!(p.style("x").text.color, RED);
    let s = inline("--a: var(--b,); --c: {!;}; color: var(--b, red)");
    assert_eq!(s.text.color, RED);
}

#[test]
fn attributes_in_namespaces() {
    let mut doc = parse_html(
        b"<!doctype html><style>@namespace a url(http://a); @namespace b url(http://b);\
          b|q { left: 1px } #x[a|t=v] { top: 1px } #x[|t] { right: 1px } #x[*|t] { bottom: 1px }\
          </style><div id=x></div><div id=y></div>",
        Some("utf-8"),
    );
    let find = |doc: &Document, id: &str| {
        doc.descendants(doc.root())
            .find(|&n| doc.attr_by_name(n, "id") == Some(id))
            .unwrap()
    };
    let (x, y) = (find(&doc, "x"), find(&doc, "y"));
    doc.set_attr_qualified(x, "http://a", "a:t", "v").unwrap();
    let q = doc.create_element_qualified("http://b", "b:q");
    let other = doc.create_element_qualified("http://a", "b:q");
    doc.append_child(y, q).unwrap();
    doc.append_child(y, other).unwrap();
    let map = compute_styles(&doc, &StyleContext::new(1000.0, 500.0));
    let l = &map.get(x).unwrap().layout;
    assert_eq!(
        (&l.top, &l.right, &l.bottom),
        (&px(1.0), &LengthOrAuto::Auto, &px(1.0))
    );
    let left = |n| map.get(n).unwrap().layout.left.clone();
    assert_eq!((left(q), left(other)), (px(1.0), LengthOrAuto::Auto));
}

#[test]
fn styles_of_borders_and_of_outlines() {
    let get = |css: &str, property: &str| property_value(&inline(css), property).unwrap();
    assert_eq!(get("border: hidden", "border-top-style"), "hidden");
    assert_eq!(
        get("border-left: 3px hidden red", "border-left-style"),
        "hidden"
    );
    assert_eq!(get("column-rule: hidden", "column-rule-style"), "hidden");
    assert_eq!(get("border: auto", "border-top-style"), "none");
    assert_eq!(get("outline: hidden", "outline-style"), "none");
    assert_ne!(get("outline: auto 1px", "outline-style"), "none");
}

#[test]
fn text_is_not_cut_while_it_is_edited() {
    let html = "<style>* { text-overflow: ellipsis }</style><textarea id=t></textarea><p id=p>";
    let doc = parse_html(html.as_bytes(), None);
    let node = |id: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|&n| doc.attr_by_name(n, "id") == Some(id))
            .unwrap()
    };
    let cut = |id: &str, focused: Option<&str>| {
        let mut states = ElementStates::new();
        states.set_focused(&doc, focused.map(node), false);
        let cx = StyleContext::new(800.0, 600.0).with_states(&states);
        let map = compute_styles(&doc, &cx);
        map.get(node(id)).unwrap().rare.text_overflow == lean_style::TextOverflow::Ellipsis
    };
    assert!(cut("t", None) && cut("p", Some("p")));
    assert!(!cut("t", Some("t")));
}

#[test]
fn calculations_with_all_types() {
    for (value, want) in [
        ("calc(10px * 6 / 2)", 30.0),
        ("calc(2px * sqrt(100000000))", 20000.0),
        ("calc(1px * (3s / 100ms))", 30.0),
        ("calc(1px * (1turn / 90deg))", 4.0),
        ("calc(1px * (32px / 1em))", 2.0),
        ("calc(5px * sign(1ms))", 5.0),
        ("round(17px, 5px)", 15.0),
        ("round(up, 17px, 5px)", 20.0),
        ("round(to-zero, -17px, 5px)", -15.0),
        ("round(down, 0.3px, 0.1px)", 0.3),
        ("mod(-18px, 5px)", 2.0),
        ("rem(-18px, 5px)", -3.0),
        ("calc(10px * progress(5, 0, 10))", 5.0),
        ("calc(10px * progress(20, 0, 10))", 10.0),
        ("calc(10px * progress(no-clamp 20, 0, 10))", 20.0),
        ("clamp(none, 30px, 20px)", 20.0),
        ("clamp(20px, 3px, none)", 20.0),
        ("clamp(none, 3px, none)", 3.0),
        ("calc-mix(10px 25%, 30px)", 25.0),
        ("calc(1px * NaN)", 0.0),
        ("calc(1px * tan(45deg))", 1.0),
        ("calc(1px * cos(90deg))", 0.0),
        ("hypot(-3px)", 3.0),
        // Whether a zero is negative shows below a fraction.
        ("max(-7px, 1px / (1 / -infinity))", -7.0),
    ] {
        let own = inline(&format!("left: {value}"));
        let LengthOrAuto::Length(LengthPercentage::Px(v)) = own.layout.left else {
            panic!("{value}: {:?}", own.layout.left);
        };
        assert!((v - want).abs() < 1e-3, "{value}: {v}");
    }
    for value in [
        "calc(1px * 1px)",
        "calc(1px / 1s)",
        "calc(1px + 1)",
        "calc(1 / 1px)",
        "round(1px)",
        "round(1px, 1s)",
        "progress(1px, 0px, 2px)",
        "clamp(1px, none, 2px)",
        "min()",
        "calc-mix(1px, 1s)",
    ] {
        assert_eq!(
            inline(&format!("left: {value}")).layout.left,
            LengthOrAuto::Auto,
            "{value}"
        );
    }
}

#[test]
fn percentages_inside_of_functions() {
    for (value, want) in [
        ("calc(100% / round(100% / 100px))", 100.0),
        ("calc(100% * mod(100% / 160px, 1))", 200.0),
        ("calc(100% * sign(50% - 150px))", 400.0),
        ("calc(100% / abs(100% / -100px))", 100.0),
        ("calc(1px * round(100% / 100px))", 4.0),
        ("calc(100% / round(100% / 100px) + 10px)", 110.0),
        ("hypot(75%, 400px)", 500.0),
        // Nothing of it is a number.
        ("calc(100% / (50% - 200px) * 0px)", 0.0),
    ] {
        let own = inline(&format!("width: {value}"));
        let Size::Length(l) = &own.layout.width else {
            panic!("{value}: {:?}", own.layout.width);
        };
        assert!(
            (l.resolve(400.0) - want).abs() < 1e-3,
            "{value}: {}",
            l.resolve(400.0)
        );
    }
}

#[test]
fn calculations_as_scripts_see_them() {
    for (property, value, want) in [
        (
            "width",
            "calc(1vmin + 10px + 10%)",
            "calc(10% + 10px + 1vmin)",
        ),
        ("width", "calc(-10px + 1em)", "calc(1em - 10px)"),
        ("width", "calc(1vmin - 10px)", "calc(-10px + 1vmin)"),
        (
            "width",
            "calc(calc(2 * calc(calc(3)) + 4) * 10px)",
            "calc(100px)",
        ),
        (
            "width",
            "calc((min(10px, 20%) + max(1rem, 2%)) * 2)",
            "calc(2 * (min(10px, 20%) + max(1rem, 2%)))",
        ),
        ("width", "min(1px)", "calc(1px)"),
        ("width", "min(10%, 2px, 1px)", "min(10%, 1px)"),
        ("width", "calc(1px * infinity)", "calc(infinity * 1px)"),
        ("width", "calc(1px * NaN)", "calc(NaN * 1px)"),
        ("opacity", "round(up, 1.5, 1)", "calc(2)"),
        ("rotate", "calc(1turn / 2)", "calc(180deg)"),
    ] {
        let got = check_declaration(property, value);
        assert_eq!(
            got,
            DeclarationCheck::Valid(want.into()),
            "{property}: {value}"
        );
    }
}

#[test]
fn style_queries_that_compare() {
    let holds = |query: &str| {
        let p = sheet(&format!(
            "#x {{ font-size: 20px; --n: 3; --l: 11px; --t: 1s; --minus: -1 }}\
             @container {query} {{ #y {{ left: 1px }} }}"
        ));
        p.style("y").layout.left == px(1.0)
    };
    for q in [
        "style(5 >= calc(3 + 1))",
        "style(0 = 0px)",
        "style(1em = 20px)",
        "style(3turn > 3deg)",
        "style(3 <= --n)",
        "style(--l > 3px)",
        "style(--t <= 1000ms)",
        "style(--minus = -1)",
        "style(1 < --n <= 3)",
        "style(calc(var(--n) + 1) > var(--none, 3))",
        "style(--n: var(--n))",
        "style((--n: 4) or (--n > 2))",
        "(width > 1px), style(--n: 3)",
        "style(--n: 4), style(--n: 3)",
    ] {
        assert!(holds(q), "{q}");
    }
    for q in [
        "style(3px > 3px)",
        "style(0 = 0deg)",
        "style(3px > 1)",
        "style(1px >= 1%)",
        "style(1 < --n > 2)",
        "style(--n + 1 >= 1)",
        "style(calc(--n + 1) >= 1)",
        "style(--none > 0)",
        "not style(--none > 0)",
        // One unknown part is enough.
        "style((unknown) or (--n: 3))",
        "style(--n: 3) or foo(1)",
        // The whole rule is invalid.
        "style(--n: 3),",
        ", style(--n: 3)",
        "initial style(--n: 3)",
    ] {
        assert!(!holds(q), "{q}");
    }
    holds(&"style(--n: 3), ".repeat(5000));
}

#[test]
fn functions_with_percentages_under_zoom() {
    let page = sheet(
        "p { zoom: 2; padding-left: round(up, 50%, 10px);
             padding-right: calc(3px * (50% / 1px)); padding-top: calc(10px + 10%) }",
    );
    let map = page.map.zoomed(&page.doc).unwrap();
    let p = page
        .doc
        .descendants(page.doc.root())
        .find(|n| page.doc.tag(*n) == Some(lean_dom::atoms::P))
        .unwrap();
    // As in a box of half the size, and then twice as large.
    let l = &map.get(p).unwrap().layout;
    assert_eq!(l.padding_left.resolve(100.0), 60.0);
    assert_eq!(l.padding_right.resolve(100.0), 150.0);
    assert_eq!(l.padding_top.resolve(100.0), 30.0);
}

#[test]
fn ranges_insets_and_shifts() {
    for (css, property, want) in [
        ("", "animation-range-start", Some("normal")),
        (
            "animation-range: entry",
            "animation-range-end",
            Some("entry"),
        ),
        ("animation-range: entry", "animation-range", Some("entry")),
        (
            "animation-range: entry 10% exit",
            "animation-range",
            Some("entry 10% exit"),
        ),
        ("animation-range: 10px", "animation-range", Some("10px")),
        (
            "animation-range: 1em 50%, normal",
            "animation-range-start",
            Some("16px, normal"),
        ),
        (
            "animation-range: normal 50%",
            "animation-range",
            Some("normal 50%"),
        ),
        (
            "animation-range-start: cover 0%",
            "animation-range-start",
            Some("cover"),
        ),
        (
            "animation-range-start: cover 100%",
            "animation-range-start",
            Some("cover 100%"),
        ),
        (
            "animation-range-start: 5% cover",
            "animation-range-start",
            Some("normal"),
        ),
        (
            "animation-range: entry; animation: a 1s",
            "animation-range",
            Some("normal"),
        ),
        ("animation: a 1s; animation-range: entry", "animation", None),
        ("animation: a 1s; animation-timeline: view()", "animation", None),
        ("animation-timeline: view(); animation: a 1s", "animation-timeline", Some("auto")),
        ("", "animation-timeline", Some("auto")),
        ("animation-timeline: scroll( nearest block ), --a, none", "animation-timeline", Some("scroll(), --a, none")),
        ("animation-timeline: scroll(x root), scroll(self)", "animation-timeline", Some("scroll(root x), scroll(self)")),
        ("animation-timeline: view(10% inline), view(1px auto)", "animation-timeline", Some("view(inline 10%), view(1px auto)")),
        ("animation-timeline: scroll(root root)", "animation-timeline", Some("auto")),
        ("animation-timeline: a", "animation-timeline", Some("auto")),
        ("scroll-timeline: --a x, --b", "scroll-timeline", Some("--a x, --b")),
        ("scroll-timeline: --a x, --b", "scroll-timeline-axis", Some("x, block")),
        ("view-timeline: --a 10px 20% y", "view-timeline", Some("--a y 10px 20%")),
        ("view-timeline: --a", "view-timeline-inset", Some("auto")),
        ("timeline-scope: --a, --b", "timeline-scope", Some("--a, --b")),
        ("timeline-scope: all", "timeline-scope", Some("all")),
        ("timeline-scope: a", "timeline-scope", Some("none")),
        (
            "text-decoration-inset: -.5em",
            "text-decoration-inset",
            Some("-8px"),
        ),
        (
            "text-decoration-inset: 0 20%",
            "text-decoration-inset",
            Some("0px 20%"),
        ),
        (
            "text-decoration-inset: auto 1px",
            "text-decoration-inset",
            Some("0px"),
        ),
        ("", "baseline-shift", Some("0px")),
        ("baseline-shift: super", "vertical-align", Some("super")),
        ("baseline-shift: middle", "vertical-align", Some("baseline")),
        ("vertical-align: 2px", "baseline-shift", Some("2px")),
        ("vertical-align: middle", "baseline-shift", Some("0px")),
        (
            "vertical-align: 2px; baseline-shift: 3px",
            "vertical-align",
            Some("3px"),
        ),
        (
            "baseline-shift: 3px; vertical-align: 2px",
            "vertical-align",
            Some("2px"),
        ),
        (
            "baseline-shift: 3px !important; vertical-align: 2px",
            "vertical-align",
            Some("3px"),
        ),
        (
            "vertical-align: middle; baseline-shift: 0",
            "vertical-align",
            Some("middle"),
        ),
    ] {
        assert_eq!(
            property_value(&inline(css), property).as_deref(),
            want,
            "{css}"
        );
    }
}

/// A sheet with `@property --p` of this syntax and initial value.
fn registered(syntax: &str, initial: &str, css: &str) -> Page {
    sheet(&format!(
        "@property --p {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }}\
         #x {{ font-size: 10px; line-height: 20px; color: blue }} {css}"
    ))
}

#[test]
fn values_of_registered_properties_are_computed() {
    for (syntax, initial, value, want) in [
        ("<length>", "0", "14em", "140px"),
        ("<length>", "0", "calc(16px - 7em + 10vh)", "-4px"),
        ("<length>", "0", "10lh", "200px"),
        ("<length>", "0", "2.54cm", "96px"),
        ("<length>", "3px", "50%", "3px"),
        ("<length>", "3px", "tomato", "3px"),
        ("<length>", "1in", "unset", "96px"),
        ("<length>", "3px", "revert", "3px"),
        (
            "<length-percentage>",
            "0",
            "calc(19em - 2%)",
            "calc(-2% + 190px)",
        ),
        ("<length>#", "0", "4em ,9px", "40px, 9px"),
        ("<length>+", "0", "10px 3em", "10px 30px"),
        (
            "<transform-function>",
            "scale(1)",
            "translateX(10em)",
            "translateX(100px)",
        ),
        ("<integer>+", "0", "15 calc(2.4) calc(2.6)", "15 2 3"),
        ("<number>", "0", "calc(24 / 10)", "2.4"),
        ("<color>", "red", "#badbee33", "rgba(186, 219, 238, 0.2)"),
        ("<color>", "red", "light-dark(lime, red)", "rgb(0, 255, 0)"),
        ("*", "a", "tomato", "tomato"),
        ("tomato | plum | <color>", "plum", "plum", "plum"),
        ("<angle>", "0deg", "400grad", "360deg"),
        ("<time>", "0s", "calc(1000ms + 1s)", "2s"),
        ("<resolution>", "1x", "calc(1dppx + 96dpi)", "2dppx"),
        ("<string>", "''", "'\"a\" b'", "\"\\\"a\\\" b\""),
        ("<url>", "url(a)", "url(b)", "url(\"b\")"),
    ] {
        let css = format!("#x {{ --p: {value}; --q: var(--p) }}");
        let s = registered(syntax, initial, &css).style("x");
        assert_eq!(s.custom_property("--p"), Some(want), "{syntax}: {value}");
        assert_eq!(s.custom_property("--q"), Some(want), "{syntax}: {value}");
    }
    let page = registered("<length>", "10vw", "#x { --p: 1px }");
    assert_eq!(page.style("x").custom_property("--p"), Some("1px"));
    assert_eq!(page.style("y").custom_property("--p"), Some("100px"));
    // Units of the line need the line height, which has units of the font.
    let s =
        sheet("#x { font-size: 10px; line-height: 3em; width: 2lh; font-weight: calc(1em / 1px) }");
    assert_eq!(s.style("x").layout.width, Size::Length(PX(60.0)));
}

#[test]
fn what_does_not_register() {
    let is = |rule: &str, want: Option<&str>| {
        let s = sheet(rule).style("x");
        assert_eq!(s.custom_property("--p"), want, "{rule}");
    };
    is(
        "@property --p { initial-value: green; inherits: false }",
        Some("green"),
    );
    is(
        "@property --p { syntax: '<color>'; initial-value: green }",
        Some("rgb(0, 128, 0)"),
    );
    is(
        "@property --p { syntax: '<gandalf>'; initial-value: grey }",
        Some("grey"),
    );
    is(
        "@property --p { syntax: 'gandalf'; initial-value: grey }",
        None,
    );
    is(
        "@property --p { syntax: '<length>'; initial-value: 10em }",
        None,
    );
    is(
        "@property --p { syntax: '<length>'; initial-value: 1px; initial-value: red }",
        None,
    );
    is("@property --p <length>: 1in;", Some("96px"));
    is("@property --p type(<length> | auto): auto;", Some("auto"));
    is("@property --p : one, two;", Some("one, two"));
    is("@property --p <length> | auto: auto;", None);
    is("@property --p <number>; #x { --p: red }", None);
    is("@property --p <length>: 1px {}", None);
}

#[test]
fn registered_properties_in_cycles() {
    let get = |css: &str, names: &[&str]| -> Vec<String> {
        let s = registered("<length>", "3px", css).style("x");
        let one = |n: &&str| match property_value(&s, n) {
            Some(v) => v,
            None => s.custom_property(n).unwrap_or("none").into(),
        };
        names.iter().map(one).collect()
    };
    assert_eq!(
        get(
            "#x { --p: 3em; --y: var(--p); font-size: var(--y); --zx: var(--p, 5px); --zy: var(--y, 5px) }",
            &["--p", "--zx", "--zy", "font-size"],
        ),
        ["3px", "3px", "5px", "16px"]
    );
    assert_eq!(
        get("#x { --p: 3em; font-size: var(--p, 42px) }", &["font-size"]),
        ["16px"]
    );
    assert_eq!(
        get(
            "#x { --p: 3em; font-size: var(--no, var(--p)) }",
            &["font-size"]
        ),
        ["16px"]
    );
    assert_eq!(
        get(
            "#x { --p: 2rem; font-size: var(--p) }",
            &["font-size", "--p"]
        ),
        ["32px", "32px"]
    );
    assert_eq!(
        get(
            "#x { --p: 2px; font-size: var(--p) }",
            &["font-size", "--p"]
        ),
        ["2px", "2px"]
    );
    assert_eq!(
        get("#x { --p: 2em; line-height: var(--p) }", &["line-height"]),
        ["20px"]
    );
    assert_eq!(
        get(
            "#x { --p: 2lh; line-height: var(--p, 9px) }",
            &["line-height", "--p"]
        ),
        ["normal", "3px"]
    );
    assert_eq!(
        get(
            "#x { --p: var(--a, 10px); --a: var(--p, 20px); left: var(--a, 80px) }",
            &["--p", "--a", "left"]
        ),
        ["3px", "none", "80px"]
    );
    let root = sheet(
        "@property --p { syntax: '<length>'; inherits: true; initial-value: 3px }\
         html { --p: 2rem; font-size: var(--p) } #x { --p: nolength }",
    );
    assert_eq!(root.style("html").text.font_size, 16.0);
    assert_eq!(root.style("x").custom_property("--p"), Some("3px"));
    // Long chains take a time in proportion.
    let mut css = String::from("#x { font-size: var(--c0); --c5000: var(--p); --p: 1em;");
    (0..5000).for_each(|i| css += &format!("--c{i}: var(--c{});", i + 1));
    get(&(css + "}"), &["font-size"]);
}

#[test]
fn scripts_register_properties() {
    assert!(Registered::from_script("--p", "<length>", false, None).is_none());
    assert!(Registered::from_script("--p", "<length>", false, Some("red")).is_none());
    assert!(Registered::from_script("p", "*", false, None).is_none());
    assert!(Registered::from_script("--p", "nope nope", false, Some("nope")).is_none());
    let doc = parse_html(
        b"<!doctype html><p id=x style='--p: 2em'><b>",
        Some("utf-8"),
    );
    let cx = StyleContext::new(1000.0, 500.0);
    let mut cache = SheetCache::default();
    let mut map = StyleMap::default();
    let get = |map: &StyleMap, tag: &str| {
        let n = doc
            .descendants(doc.root())
            .find(|&n| doc.tag_name(n) == Some(tag));
        map.get(n.unwrap())
            .unwrap()
            .custom_property("--p")
            .map(String::from)
    };
    let mut sheets = cache.collect(&doc, &cx, None);
    map.restyle(&doc, &cx, &sheets, &[]);
    assert_eq!(get(&map, "b").as_deref(), Some("2em"));
    let p = Registered::from_script("--p", "<length>", false, Some(" 1in ")).unwrap();
    assert_eq!(p.name(), "--p");
    sheets.register(Rc::new([p]));
    map.restyle(&doc, &cx, &sheets, &[]);
    assert_eq!(get(&map, "p").as_deref(), Some("32px"));
    assert_eq!(get(&map, "b").as_deref(), Some("96px"));
}

#[test]
fn positions_as_scripts_see_them() {
    for (property, value, said, computed) in [
        ("align-self", "flex-start", "flex-start", "flow-start"),
        (
            "justify-content",
            "unsafe flex-end",
            "unsafe flex-end",
            "unsafe flow-end",
        ),
        (
            "place-self",
            "normal flex-start",
            "normal flex-start",
            "normal flow-start",
        ),
        (
            "place-items",
            "safe flex-end safe flex-end",
            "safe flex-end",
            "safe flow-end",
        ),
        (
            "place-items",
            "safe center unsafe center",
            "safe center unsafe center",
            "safe center unsafe center",
        ),
        (
            "place-self",
            "last baseline last baseline",
            "last baseline",
            "last baseline",
        ),
        ("order", "999999999", "999999999", "999999999"),
        ("order", "-2147483647", "-2147483647", "-2147483647"),
    ] {
        let DeclarationCheck::Valid(text) = check_declaration(property, value) else {
            panic!("{property}: {value}");
        };
        assert_eq!(text, said, "{property}: {value}");
        let s = inline(&format!("{property}: {value}"));
        assert_eq!(
            property_value(&s, property).as_deref(),
            Some(computed),
            "{value}"
        );
    }
    // What boxes do that nobody aligns can be guarded, for what it is worth.
    for value in ["safe normal unsafe normal", "normal safe normal"] {
        let check = check_declaration("place-items", value);
        assert!(
            matches!(check, DeclarationCheck::Valid(t) if t == value),
            "{value}"
        );
    }
}

/// As `css-align/content-distribution/baseline` of the web platform tests.
#[test]
fn a_baseline_for_the_content_of_a_place_shows_both_halves() {
    for (property, value, said) in [
        ("place-content", "baseline", "baseline start"),
        ("place-content", "first baseline", "baseline start"),
        ("place-content", "last baseline", "last baseline start"),
        ("place-content", "baseline start", "baseline start"),
        ("place-content", "last baseline end", "last baseline end"),
        ("place-content", "center center", "center"),
        ("place-items", "first baseline", "baseline"),
        ("place-self", "last baseline", "last baseline"),
        ("place-items", "center legacy", "center legacy"),
        ("place-items", "center legacy center", "center legacy center"),
        ("place-items", "center center legacy", "center legacy center"),
    ] {
        let got = check_declaration(property, value);
        let want = DeclarationCheck::Valid(said.into());
        assert_eq!(got, want, "{property}: {value}");
    }
}

#[test]
fn cycles_within_cycles() {
    // The order in which they are looked at is another one each time.
    for _ in 0..20 {
        let s = inline(
            "--x: var(--a, valid); --a: var(--b, no); --b: var(--c, no); --c: var(--d, no) \
             var(--a, no); --d: var(--b, no) var(--y); --y: valid; --s: var(--s, no)",
        );
        let get = |n| s.custom_property(n).map(|v| v.to_string());
        for n in ["--a", "--b", "--c", "--d", "--s"] {
            assert_eq!(get(n), None, "{n}");
        }
        assert_eq!(get("--x").as_deref(), Some("valid"));
        assert_eq!(get("--y").as_deref(), Some("valid"));
    }
}

#[test]
fn values_of_attributes() {
    let long = "x".repeat(20);
    for (value, a, want) in [
        ("attr(data-a)", "abc", Some("\"abc\"")),
        ("attr(DATA-A raw-string)", "var(--n)", Some("\"var(--n)\"")),
        ("attr(data-a)", "attr(", Some("\"attr(\"")),
        ("attr(data-a,)", "a\\", Some("\"a\\\\\"")),
        ("attr(|data-a)", "abc", Some("\"abc\"")),
        ("attr(ns|data-a, no)", "abc", Some("no")),
        ("attr(data-x)", "", Some("\"\"")),
        ("attr(data-x raw-string)", "", None),
        ("attr(data-x, b, c)", "", Some("b, c")),
        ("attr(data-x, {b, c})", "", Some("b, c")),
        ("attr(data-a px) 11px", "10", Some("10px 11px")),
        ("attr(data-a px)11px", "10", Some("10px/**/11px")),
        ("attr(data-a %)", " 10 ", Some("10%")),
        ("attr(data-a px)", "10px", None),
        ("attr(data-a px)", "calc(1 + 1)", None),
        ("attr(data-a px)", "/**/3", None),
        ("attr(data-a xx, 3px)", "10", Some("3px")),
        ("attr(data-a string)", "10", None),
        ("attr(data-a number)", "1e2", Some("1e2")),
        ("attr(data-a type(<length>))", "3EM", Some("3em")),
        ("attr(data-a type(<length>), 1px)", "3", Some("1px")),
        ("attr(data-a type(<length>))", "var(--l, 1px)", Some("7px")),
        ("attr(data-a type(<number> | auto))", "auto", Some("auto")),
        ("attr(data-a type(<number> +))", "1", None),
        ("attr(data-a type(<custom-ident>))", "initial", None),
        ("attr(data-a type(<number>) &, 30)", "1", Some("30")),
        ("attr(data-a type(*))", "attr(data-b number) 1", Some("5 1")),
        ("attr(data-a type(*))", "initial", None),
        ("attr(data-a type(*), ok)", "\"abc", Some("ok")),
        ("attr(data-a type(*), ok)", "abc /*", Some("ok")),
        ("attr(data-a type(*), ok)", "abc \\", Some("ok")),
        ("attr(data-a type(*), ok)", "a; b", Some("ok")),
        ("attr(data-a type(*), ok)", "a ! b", Some("ok")),
        ("attr(data-a type(*), ok)", "a)", Some("ok")),
        ("attr(data-a type(<url>), ok)", "url(x)", Some("ok")),
        ("attr(data-a type(<image>), ok)", "url(x)", Some("ok")),
        ("attr(var(--what))", "4", Some("4")),
        ("attr(var(--none), ok)", "4", Some("ok")),
        (
            "var(attr(data-a type(*)))",
            "--type",
            Some("type(<number>)"),
        ),
        ("var(attr(data-a), ok)", "--type", Some("ok")),
        ("var({ var(--name) })", "", Some("type(<number>)")),
        ("var(--none var(--name), ok)", "", Some("ok")),
        ("var(var(--none), ok)", "", Some("ok")),
        ("var(--, ok)", "", Some("ok")),
        ("attr(var(--two))", "4", None),
        ("attr(data-a var(--type))", "4", Some("4")),
        // It leads back to itself, over others or not.
        (
            "attr(data-a type(*), 1px)",
            "attr(data-a type(*), 2px)",
            Some("1px"),
        ),
        ("attr(data-a type(*), 1px)", "attr(data-a)", Some("1px")),
        (
            "attr(data-a type(*), 1px)",
            "attr(data-c type(*), 2px)",
            Some("1px"),
        ),
        ("attr(data-a type(*), 1px)", "var(--p)", None),
        ("attr(data-a type(*), var(--p))", "3", Some("3")),
        (
            "attr(data-a type(*), ok)",
            "attr(data-a type(*)",
            Some("ok"),
        ),
        ("attr(data-a type(*))", &long, Some(&long)),
        // What only the engine may write.
        (
            "attr(data-a)",
            "a\u{fdd0}b\u{fdd2}",
            Some("\"a\u{fffd}b\u{fffd}\""),
        ),
    ] {
        let html = format!(
            "<!doctype html><style>
             @property --l {{ syntax: '<length>'; inherits: false; initial-value: 7px }}
             #x {{ --what: data-a type(<number>); --two: data-a type(<number>), 10;
                  --type: type(<number>); --name: --type; --p: {value} }}</style>
             <p id=x data-a='{a}' data-b=5 data-c='attr(data-a type(*), 3px)'>x"
        );
        let page = Page::new(&html);
        let has = page.style("x");
        assert_eq!(has.custom_property("--p"), want, "{value} with {a:?}");
    }
}

#[test]
fn attributes_in_other_values() {
    let page = Page::new(
        "<!doctype html><style>
         p { width: attr(data-w px, 5px); color: attr(data-c type(<color>), blue) }
         p::before { content: attr(data-t, 'none'); width: calc(attr(data-w px) * 2) }
         i::before { content: attr(title) }
         #e { font-size: 20px; --f: 2em; height: attr(data-h type(*)) }
         @keyframes k { from, to { width: attr(data-w px) } }
         </style>
         <p id=a data-w=10 data-c=red data-t=x></p><p id=b data-w=10 data-c=red data-t=x></p>
         <p id=c data-w=11></p><p id=d></p>
         <p id=e data-h='var(--f)'></p>
         <p id=f style='width: attr(data-w em)' data-w=2></p>
         <p id=g style='width: attr(data-w em)' data-w=3></p>
         <p id=k style='width: attr(data-w type(<length>)' data-w=9px></p>
         <i id=h title=x></i><i id=j title=y></i>",
    );
    let width = |n: &str| page.style(n).layout.width.clone();
    let px = |v: f32| Size::Length(LengthPercentage::Px(v));
    assert_eq!(width("a"), px(10.0));
    assert_eq!(width("c"), px(11.0));
    assert_eq!(width("d"), px(5.0));
    assert_eq!(width("f"), px(32.0));
    assert_eq!(width("g"), px(48.0));
    assert_eq!(width("k"), px(9.0));
    assert_eq!(page.style("e").layout.height, px(40.0));
    assert_eq!(page.style("a").text.color, color("red"));
    assert_eq!(page.style("d").text.color, color("blue"));
    // The same attributes give one style, and so does a plain `attr(name)`.
    assert!(Rc::ptr_eq(&page.style("a"), &page.style("b")));
    let before = |n: &str| page.map.before(page.node(n)).cloned().unwrap();
    assert_eq!(before("a").layout.width, px(20.0));
    assert!(Rc::ptr_eq(&before("h"), &before("j")));
}

#[test]
fn attributes_do_not_get_into_urls() {
    let url = "https://a.test/s.png";
    for (value, a, fine) in [
        ("url(x.png)", "", true),
        ("image-set(attr(data-a))", url, false),
        ("image-set(var(--s))", url, false),
        ("image-set(var(--typed))", url, false),
        ("var(attr(data-a type(*)))", "--image", false),
        ("var(attr(data-a), url(x.png))", "--image", false),
        ("var(--url)", "--image", false),
        ("var(--any)", "url(x.png)", false),
        ("attr(data-a type(*))", "url(x.png)", false),
        ("attr(data-a type(*))", "url(\"x.png\")", false),
        ("image-set(url(x.png) attr(data-a x))", "1", false),
        (
            "image-set(url(x.png) calc(attr(data-a number) * 1x))",
            "1",
            false,
        ),
        (
            "image-set(linear-gradient(attr(data-a type(<color>)), red) 1x)",
            "red",
            true,
        ),
        (
            "url(x.png), linear-gradient(attr(data-a type(<color>)), red)",
            "red",
            true,
        ),
        (
            "if(style(--any: 3): url(x.png); else: url(y.png))",
            "3",
            false,
        ),
        (
            "if(style(--any: 4): url(x.png); else: url(y.png))",
            "3",
            false,
        ),
        ("if(style(--n > 2): url(x.png))", "3", false),
        (
            "if(style(--what: attr(data-a type(*))): url(x.png); else: url(y.png))",
            "3",
            false,
        ),
        (
            "if(style(--what): url(x.png); style(--any: 3): url(y.png))",
            "3",
            true,
        ),
    ] {
        let page = Page::new(&format!(
            "<!doctype html><style>
             @property --typed {{ syntax: '<string>'; inherits: true; initial-value: 'x' }}
             @property --n {{ syntax: '<number>'; inherits: true; initial-value: 0 }}
             @property --url {{ syntax: '<url> | none'; inherits: false; initial-value: none }}
             div {{ --s: attr(data-a); --typed: attr(data-a); --any: attr(data-a type(*));
                   --n: attr(data-a number); --what: 3; --image: url(x.png) }}
             #x {{ --url: var(attr(data-a type(*))) }}
             p {{ background-image: {value} }}</style>
             <div data-a='{a}'><p id=x data-a='{a}'>x"
        ));
        let has = !page.style("x").visual.background_image.is_empty();
        assert_eq!(has, fine, "{value}");
    }
}

#[test]
fn attributes_with_too_much_to_do() {
    // Each asks twice for the next one, which would never end.
    let mut attrs = String::new();
    for i in 0..60 {
        let n = i + 1;
        attrs += &format!(" data-a{i}='attr(data-a{n} type(*)) attr(data-a{n} type(*))'");
    }
    let page = Page::new(&format!(
        "<!doctype html><style>p {{ --p: attr(data-a0 type(*), no) }}</style>
         <p id=x{attrs} data-a60=''>x"
    ));
    assert!(page.style("x").custom_property("--p").is_some());
    let deep = "(".repeat(5000);
    for a in [deep.clone(), format!("var(--x, {deep}"), "{[".repeat(3000)] {
        let page = Page::new(&format!(
            "<!doctype html><style>p {{ width: attr(data-a type(*), 3px);
             background: attr(data-a type(*)) }}</style><p id=x data-a='{a}'>x"
        ));
        page.style("x");
    }
}

#[test]
fn values_with_conditions() {
    let html = |value: &str, x: &str| {
        format!(
            "<style>
             @property --n {{ syntax: '<number>'; inherits: true; initial-value: 3 }}
             @property --l {{ syntax: '<length>'; inherits: false; initial-value: 3px }}
             #o {{ --i: outer; font-size: 20px }}
             #x {{ --i: inner; {x}; --p: {value} }}</style><div id=o><p id=x>x"
        )
    };
    for (x, value, want) in [
        ("--x: 3", "if(style(--x: 3): yes)", Some("yes")),
        (
            "--x: 3",
            "if( style( --x : 3 ) : yes ; else : no)",
            Some("yes"),
        ),
        ("--x: 3", "if(style(--x: 4): yes; else: no;)", Some("no")),
        ("--x: 3", "if(style(--x: 4): yes)", None),
        ("--x: 3", "if(style(--x: 3): )", Some("")),
        (
            "--x: 3",
            "if(style(--y): a; style(--x): b; else: c)",
            Some("b"),
        ),
        ("--x: 3", "if(style(--x): {a; b} ; else: c)", Some("a; b")),
        (
            "--x: 3",
            "a if(style(--x):b)if(style(--x):c)",
            Some("a b/**/c"),
        ),
        ("--x: 3", "if(not style(--x: 3): a; else: b)", Some("b")),
        (
            "--x: 3",
            "if(style(--x: 0) or (style(--x)): a; else: b)",
            Some("a"),
        ),
        ("--x: 3", "if(style(--x: initial): a; else: b)", Some("b")),
        ("--y: 1", "if(style(--x: initial): a; else: b)", Some("a")),
        ("--x: 3", "if(style(--i: inherit): a; else: b)", Some("b")),
        (
            "--i: outer",
            "if(style(--i: inherit): a; else: b)",
            Some("a"),
        ),
        (
            "--n: 3",
            "if(style(--n: calc(1 + 2)): a; else: b)",
            Some("a"),
        ),
        ("--l: 2em", "if(style(--l: 40px): a; else: b)", Some("a")),
        ("--l: 2em", "if(style(--l >= 40px): a; else: b)", Some("a")),
        ("--x: 2em", "if(style(--x < 41px): a; else: b)", Some("a")),
        (
            "--x: var(--y); --y: 3",
            "if(style(--x: 3): a; else: b)",
            Some("a"),
        ),
        (
            "--x: 3; --y: 3",
            "if(style(--x: var(--y)): a; else: b)",
            Some("a"),
        ),
        ("--y: 3", "if(media(width >= 500px): a; else: b)", Some("a")),
        ("--y: 3", "if(media(print): a; else: b)", Some("b")),
        (
            "--y: 3",
            "if(media((width < 500px) or (height > 1px)): a; else: b)",
            Some("a"),
        ),
        ("--y: 3", "if(supports(color: red): a; else: b)", Some("a")),
        (
            "--y: 3",
            "if(supports(not (color: rot)): a; else: b)",
            Some("a"),
        ),
        (
            "--y: 3",
            "if(unknown(a) or supports(color: rot): a; else: b)",
            Some("b"),
        ),
        ("--y: 3", "if(not unknown(a): a; else: b)", Some("b")),
        // Not looked at, so no cycle.
        ("--x: 3", "if(style(--x: 3): a; else: var(--p))", Some("a")),
        ("--x: 3", "if(style(--x: 4): a; else: var(--p))", None),
        ("--x: 3", "if(style(--p): a; else: b)", None),
        ("--x: var(--p)", "if(style(--x): a; else: b)", None),
        // Not written as it should be.
        ("--x: 3", "if()", None),
        ("--x: 3", "if(style(--x))", None),
        ("--x: 3", "if(style(--x) a; else: b)", None),
        ("--x: 3", "if(style(--x): a; else: b!)", None),
    ] {
        let p = Page::new(&html(value, x));
        assert_eq!(p.style("x").custom_property("--p"), want, "{x} | {value}");
    }
    // In other properties, and in what decides about units.
    let p = sheet(
        "#x { --a: 1; color: if(style(--a: 1): red; else: blue);
         --s: if(style(1em > 1px): 30px; else: 10px); font-size: var(--s);
         margin: if(style(--a: 2): 1px; else: 2px 3px) }",
    );
    let s = p.style("x");
    assert_eq!(s.text.color, RED);
    assert_eq!(s.layout.margin_left, px(3.0));
    assert_eq!(s.text.font_size, 16.0, "a cycle");
    assert!(supports_condition("color: if(else: red)"));
    assert!(!supports_condition("color: if(red)"));
    // Deep and long ones end.
    let deep = format!("{}x{}", "if(else:".repeat(5000), ")".repeat(5000));
    let s = inline(&format!(
        "--a: {deep}; --b: {}",
        "if(style(--c):x;else:y)".repeat(5000)
    ));
    assert_eq!(s.custom_property("--a"), None);
    assert!(s.custom_property("--b").is_some());
}

#[test]
fn deep_values_that_refer_to_deep_values() {
    // One limit for the nesting in a text and one for the texts are not enough.
    for (open, close) in [
        ("(", ")"),
        ("var(--none, ", ")"),
        ("if(else: ", ")"),
        ("if(style(--none: ", "): a; else: b)"),
        ("if(style((", ")): a; else: b)"),
        (
            "if(style((((((((((((((((--none: ",
            ")))))))))))))))): a; else: b)",
        ),
    ] {
        let mut decls = String::from("--v0: x;");
        for i in 1..99 {
            let (open, close) = (open.repeat(45), close.repeat(45));
            decls += &format!("--v{i}: {open}var(--v{}){close};", i - 1);
        }
        let s = inline(&decls);
        assert_eq!(s.custom_property("--v0"), Some("x"));
    }
}

#[test]
fn keywords_that_are_left_after_replacing() {
    let p = sheet(
        "#x { --a: 1; --b: 2; --none: } #y { --a: var(--none) initial; --b: var(--none) inherit;
         --c: var(--none) unset; --d: x var(--none) initial }",
    );
    let s = p.style("y");
    let get = |n| s.custom_property(n);
    assert_eq!(
        (get("--a"), get("--b"), get("--c")),
        (None, Some("2"), None)
    );
    assert!(get("--d").is_some());
}

#[test]
fn sizes_made_of_others() {
    if !CALC_SIZE {
        return;
    }
    for (property, value, want) in [
        ("width", "calc-size(auto, size)", "calc-size(auto, size)"),
        (
            "max-width",
            "calc-size(max-content, size / 2)",
            "calc-size(max-content, 0.5 * size)",
        ),
        (
            "max-height",
            "calc-size(fit-content, 30px + size / 2)",
            "calc-size(fit-content, 30px + (0.5 * size))",
        ),
        (
            "width",
            "calc-size(any, 50px + 30%)",
            "calc-size(any, 30% + 50px)",
        ),
        (
            "width",
            "calc-size(10px, sign(size) * size)",
            "calc-size(10px, sign(size) * size)",
        ),
        (
            "width",
            "calc-size(calc-size(2in, 30px), 25em)",
            "calc-size(calc-size(192px, 30px), 25em)",
        ),
        (
            "flex-basis",
            "calc-size(content, size)",
            "calc-size(content, size)",
        ),
    ] {
        let has = check_declaration(property, value);
        assert_eq!(
            has,
            DeclarationCheck::Valid(want.into()),
            "{property}: {value}"
        );
    }
    let deep = format!("{}any{}", "calc-size(".repeat(3000), ", 1px)".repeat(3000));
    for (property, value) in [
        ("max-height", "calc-size(auto, size)"),
        ("width", "calc-size(none, size)"),
        ("width", "calc-size(content, size)"),
        ("width", "calc-size(any, size)"),
        ("width", "calc-size(any, fit-content)"),
        ("width", "size"),
        ("width", "calc(50px * sign(size))"),
        ("width", "calc-size(any, calc-size(any, 10px))"),
        ("width", "calc(calc-size(auto, size))"),
        ("width", "min(calc-size(auto, 0px), 1px)"),
        ("width", "calc-size(30px)"),
        ("width", "calc-size(0, 0px)"),
        ("width", "calc-size(0px, 0)"),
        ("width", "calc-size(auto, size * size)"),
        ("margin-left", "calc-size(any, 1px)"),
        ("width", &deep),
    ] {
        let has = check_declaration(property, value);
        assert_eq!(
            has,
            DeclarationCheck::Invalid,
            "{property}: {}",
            &value[..value.len().min(60)]
        );
    }
    // For a size of 100px and percentages of 200px.
    let size = |v: &str| {
        let s = inline(&format!("font-size: 20px; width: {v}"))
            .layout
            .width
            .clone();
        let c = s.calc_size().unwrap().clone();
        (c.basis().clone(), c.resolve(100.0, 200.0))
    };
    let auto = SizeBasis::Size(Size::Auto);
    assert_eq!(
        size("calc-size(auto, size * 2 + 10%)"),
        (auto.clone(), 220.0)
    );
    assert_eq!(size("calc-size(auto, 10px - size)"), (auto.clone(), 0.0));
    assert_eq!(
        size("calc-size(auto, min(size, 2em))"),
        (auto.clone(), 40.0)
    );
    assert_eq!(
        size("calc-size(auto, round(up, size, 70px))"),
        (auto.clone(), 140.0)
    );
    assert_eq!(
        size("calc-size(calc-size(auto, size + 1px), size * 2)"),
        (auto, 202.0)
    );
    assert_eq!(size("calc-size(any, 1em + 5px)"), (SizeBasis::Any, 25.0));
    assert_eq!(size("calc-size(50%, size / 4)").1, 25.0);
    let s = inline("height: calc-size(calc-size(50%, size + 5px), size * 2 + 10%)");
    let c = s.layout.height.calc_size().unwrap().clone();
    assert_eq!(
        (c.resolve(30.0, 100.0), c.resolve_open(30.0)),
        (120.0, 70.0)
    );
    let mut large = "auto".to_owned();
    for _ in 0..30 {
        large = format!("calc-size({large}, size * 1e30 + size * size / 1px)");
    }
    assert!(size(&large).1.is_finite());
    let large = large.replace(" + size * size / 1px", "");
    assert!(size(&large).1.is_finite());
    let large = large.replace("1e30", "infinity");
    assert!(size(&large).1.is_finite());
    // What scripts see is a value that means the same.
    for v in [
        "calc-size(auto, size)",
        "calc-size(min-content, 10% - size * 2 + 1em)",
        "calc-size(calc-size(50%, size / 4), min(size, 2em) + round(up, size, 7px) * 2)",
        "calc-size(any, 0px)",
        "calc-size(calc(10px + 5%), -1 * (size + 3px))",
    ] {
        let style = inline(&format!("width: {v}"));
        let text = property_value(&style, "width").unwrap();
        let again = inline(&format!("width: {text}"));
        assert_eq!(again.layout.width, style.layout.width, "{v}: {text}");
        assert!(again.layout.width.calc_size().is_some(), "{v}: {text}");
    }
    // Zoomed, it is as much larger as the size that goes into it.
    let page = sheet("#x { zoom: 2; width: calc-size(auto, round(up, size, 70px) + 1px) }");
    let map = page.map.zoomed(&page.doc).unwrap();
    let x = page.doc.descendants(page.doc.root());
    let x = { x }.find(|n| page.doc.attr_by_name(*n, "id") == Some("x"));
    let width = map.get(x.unwrap()).unwrap().layout.width.clone();
    let s = width.calc_size().unwrap().resolve(200.0, 0.0);
    assert_eq!(s, 282.0);
}

/// As long as the layout does not know it, nobody else does.
#[test]
fn sizes_made_of_others_are_known_all_or_nothing() {
    let page = sheet(
        "#x { width: 10px; width: calc-size(auto, size); interpolate-size: allow-keywords }
         #y { --a: calc-size(auto, size); height: 10px; height: var(--a) }
         @supports (interpolate-size: allow-keywords) { #x { left: 1px } }
         @supports (width: calc-size(auto, size)) { #x { right: 1px } }",
    );
    let (x, y) = (page.style("x"), page.style("y"));
    let get = |p| property_value(&x, p).unwrap();
    assert_eq!(get("width") != "10px", CALC_SIZE);
    assert_eq!(x.layout.width.calc_size().is_some(), CALC_SIZE);
    assert_eq!(y.layout.height.calc_size().is_some(), CALC_SIZE);
    assert_eq!(get("left") == "1px", CALC_SIZE);
    assert_eq!(get("right") == "1px", CALC_SIZE);
    assert_eq!(
        supports_property("interpolate-size", "allow-keywords"),
        CALC_SIZE
    );
    let check = check_declaration("interpolate-size", "allow-keywords");
    assert_eq!(matches!(check, DeclarationCheck::Valid(_)), CALC_SIZE);
}

#[test]
fn goes_back_to_the_rule_before() {
    let color = |css: &str| {
        let p = sheet(css);
        let x = p.style("x");
        let of = |name| property_value(&x, name).unwrap_or_default();
        format!(
            "{} {} {}",
            of("z-index"),
            of("order"),
            x.custom_property("--a").unwrap_or_default()
        )
    };
    for (css, want) in [
        ("#x { z-index: 1 } #x { z-index: 2; z-index: revert-rule }", "1 0 "),
        // By strength, not by place.
        ("#x { z-index: 1 } #x#x#x { z-index: revert-rule } #x#x { z-index: 2 }", "2 0 "),
        // Several, and to nothing.
        (
            "#x { z-index: 1; order: revert-rule } #x { z-index: revert-rule } #x { z-index: revert-rule }",
            "1 0 ",
        ),
        // Across layers, and with the other keywords.
        (
            "@layer { #x { z-index: 1 } } @layer { #x { z-index: 2 } #x { z-index: revert-layer } }
             @layer { #x { z-index: revert-rule; order: 3 } } @layer { #x { order: revert-rule } }",
            "1 3 ",
        ),
        // Important ones go back to normal ones, wherever they are.
        ("#x { z-index: revert-rule !important; z-index: 5 } #x { z-index: 1 }", "1 0 "),
        (
            "#x { z-index: 1 !important } #x { z-index: revert-rule !important } #x { z-index: 2 }",
            "1 0 ",
        ),
        // Custom properties, and after `var()`.
        ("#x { --a: 1 } #x { --a: 2; --a: revert-rule }", "auto 0 1"),
        ("#x { --a: 1 } #x { --a: revert }", "auto 0 "),
        (
            "@layer { #x { --a: 1 } } @layer { #x { --a: 2 } #x { --a: revert-layer } }",
            "auto 0 1",
        ),
        ("#x { --a: 1 } #x { --a: 2 !important; --a: revert-rule !important }", "auto 0 1"),
        ("#x { --a: 1; z-index: 4 } #x { z-index: var(--b, revert-rule) }", "4 0 1"),
        ("div { --a: 1 } #x { --a: revert-layer }", "auto 0 "),
    ] {
        assert_eq!(color(css), want, "{css}");
    }
    let p = Page::new("<style>#x { z-index: 1; --a: 1 }</style><p id=x style='z-index: revert-rule; --a: revert-layer'>");
    let x = p.style("x");
    assert_eq!(property_value(&x, "z-index").unwrap(), "1");
    assert_eq!(x.custom_property("--a").unwrap(), "1");
    let check = check_declaration("color", "Revert-Rule");
    assert_eq!(check, DeclarationCheck::Valid("revert-rule".into()));
}

#[test]
fn what_is_hidden_until_it_is_found_has_a_box_without_content() {
    use lean_style::ContentVisibility::{Hidden, Visible};
    let page = Page::new(
        "<div id=a hidden></div><div id=b hidden=hidden></div><div id=c hidden=Until-Found></div>
         <embed id=d hidden><embed id=e hidden=until-found>",
    );
    let of = |id: &str| {
        let s = page.style(id);
        (s.layout.display, s.rare.content_visibility)
    };
    assert_eq!(of("a"), (Display::None, Visible));
    assert_eq!(of("b"), (Display::None, Visible));
    assert_eq!(of("c"), (Display::Block, Hidden));
    assert_eq!(of("d"), (Display::Inline, Visible));
    assert_eq!(of("e"), (Display::Inline, Hidden));
}

// ----- colours as scripts read them -----

#[test]
fn colours_keep_their_space_and_precision() {
    let get = |css: &str| property_value(&inline(css), "background-color").unwrap();
    for (css, want) in [
        ("rgb(1 2 3 / 50%)", "rgba(1, 2, 3, 0.5)"),
        ("hsl(120 100% 25%)", "rgb(0, 128, 0)"),
        ("rgb(none 2 3)", "color(srgb none 0.007843 0.011765)"),
        ("hsl(none 50% 50%)", "hsl(none 50% 50%)"),
        (
            "color(display-p3 1 0.5 0 / none)",
            "color(display-p3 1 0.5 0 / none)",
        ),
        ("color(xyz 0.1 20% -3)", "color(xyz-d65 0.1 0.2 -3)"),
        ("lab(200% -10 300)", "lab(100 -10 300)"),
        ("oklch(50% -1 400deg)", "oklch(0.5 0 40)"),
        ("lab(from lch(50 none 20) l a b)", "lab(50 0 0)"),
        ("rgb(from red g r b)", "color(srgb 0 1 0)"),
        ("lch(from hsl(none 0% 50%) l c h)", "lch(53.389 0 none)"),
        (
            "color-mix(in oklab, oklab(0.2 0 0), oklab(0.6 none 0.1) 25%)",
            "oklab(0.3 0 0.025)",
        ),
        (
            "color-mix(in srgb, red 20%, blue 20%)",
            "color(srgb 0.5 0 0.5 / 0.4)",
        ),
        (
            "color(srgb calc(infinity) calc(NaN) 0)",
            "color(srgb 10000000000 0 0)",
        ),
    ] {
        let got = get(&format!("background: {css}"));
        if !css.contains("infinity") {
            assert_eq!(got, want, "{css}");
        }
        assert!(!got.contains("inf") && !got.contains("NaN"), "{got}");
    }
    // Deep ones are refused, not followed.
    let deep = "color-mix(in srgb, red, ".repeat(5000) + "red" + &")".repeat(5000);
    assert_eq!(get(&format!("background: {deep}")), "rgba(0, 0, 0, 0)");
}

#[test]
fn exact_colours_are_only_those_of_the_property() {
    let page = Page::new(
        "<style>#x { color: color(srgb 1 1 1); background: lab(50 0 0); border-color: currentcolor }
         #same { color: white } #back { color: initial; background: inherit }</style>
         <div id=x><p id=y></p><p id=same><b id=in></b></p><p id=back></p></div>",
    );
    let get = |id: &str, p: &str| property_value(&page.style(id), p).unwrap();
    assert_eq!(get("x", "color"), "color(srgb 1 1 1)");
    assert_eq!(get("x", "border-top-color"), "color(srgb 1 1 1)");
    assert_eq!(get("y", "color"), "color(srgb 1 1 1)");
    assert_eq!(get("y", "background-color"), "rgba(0, 0, 0, 0)");
    assert_eq!(get("same", "color"), "rgb(255, 255, 255)");
    assert_eq!(get("in", "color"), "rgb(255, 255, 255)");
    assert_eq!(get("back", "color"), "rgb(0, 0, 0)");
    assert_eq!(get("back", "background-color"), "lab(50 0 0)");
}

#[test]
fn colours_in_declarations_as_scripts_see_them() {
    for (css, want) in [
        ("lab(50% 0 0 / 1)", "lab(50 0 0)"),
        ("lch(50 10 -40deg / 150%)", "lch(50 10 320)"),
        ("lab(calc(50 * 3) 20% 0 / 1)", "lab(calc(150) 25 0)"),
        ("color(XYZ 10% 0 0)", "color(xyz-d65 0.1 0 0)"),
        (
            "RGBA(from Red R calc(g * .5) 10% / alpha)",
            "rgb(from red r calc(0.5 * g) 10% / alpha)",
        ),
        (
            "hsl(from hsl(120 20% 50% / .5) 0deg s l)",
            "hsl(from rgba(102, 153, 102, 0.5) 0deg s l)",
        ),
        ("color-mix(in oklab, 50% red, blue)", "color-mix(red, blue)"),
        (
            "color-mix(in hsl longer hue, red, 25% blue)",
            "color-mix(in hsl longer hue, red 75%, blue 25%)",
        ),
        (
            "color-mix(in lch shorter hue, red 20%, blue 20%)",
            "color-mix(in lch, red 20%, blue 20%)",
        ),
        (
            "color-mix(in srgb, red calc(50%), blue)",
            "color-mix(in srgb, red calc(50%), blue)",
        ),
        (
            "color-mix(in srgb, #f00, min(20%, 30%) currentColor)",
            "color-mix(in srgb, rgb(255, 0, 0), currentcolor calc(20%))",
        ),
        (
            "light-dark(#FFF, lab(50% 0 0))",
            "light-dark(rgb(255, 255, 255), lab(50 0 0))",
        ),
        (
            "alpha(from lab(50% 0 0) / 0.5)",
            "alpha(from lab(50 0 0) / 0.5)",
        ),
    ] {
        let got = lean_style::check_declaration("color", css);
        assert_eq!(
            got,
            lean_style::DeclarationCheck::Valid(want.into()),
            "{css}"
        );
    }
}

#[test]
fn has_with_relative_arguments() {
    let page = Page::new(
        "<style>.x:has(+ .a > .b) { top: 1px } .x:has(~ .a .b) { left: 1px } .x:has(+ .a + .c) { right: 1px }
         .o:has(.d .e) { bottom: 1px }</style>
         <div><p id=p1 class=x></p><p id=p2 class=x></p><div class=a><b class=b></b></div>
         <p id=p3 class=x></p><div class=a></div><div class=c></div></div>
         <div class='o d' id=o1><i class='o' id=o2><i class='d o' id=o3><i class=e></i></i></i></div>",
    );
    let set = |id: &str, p: &str| property_value(&page.style(id), p).unwrap() == "1px";
    for (p, ids) in [
        ("top", "p2"),
        ("left", "p1 p2"),
        ("right", "p3"),
        ("bottom", "o1 o2"),
    ] {
        let got = ["p1", "p2", "p3", "o1", "o2", "o3"];
        let got: Vec<_> = got.into_iter().filter(|id| set(id, p)).collect();
        assert_eq!(got.join(" "), ids, "{p}");
    }
}

#[test]
fn a_vertical_tab_is_no_white_space() {
    use lean_style::{check_declaration, DeclarationCheck};
    for (name, value) in [
        ("width", "5px"),
        ("opacity", "0.5"),
        ("transform", "rotate(10deg)"),
    ] {
        for good in ["\t", "\n", "\r", "\u{c}", " "] {
            let check = check_declaration(name, &format!("{good}{value}"));
            assert_eq!(check, DeclarationCheck::Valid(value.into()));
        }
        for bad in ["\u{b}", "\u{a0}", "\u{2003}"] {
            let check = check_declaration(name, &format!("{bad}{value}"));
            assert_eq!(check, DeclarationCheck::Invalid);
            assert!(!supports_condition(&format!("({name}: {bad}{value})")));
        }
    }
    let width = inline("width: 1px; width: \u{b}5px").layout.width.clone();
    assert_eq!(width, inline("width: 1px").layout.width);
}

#[test]
fn the_old_names_of_system_colours() {
    let get = |c: &str| property_value(&inline(&format!("color: {c}")), "color").unwrap();
    for (old, new) in [
        ("Menu", "Canvas"),
        ("WindowText", "CanvasText"),
        ("ThreeDFace", "ButtonFace"),
        ("InactiveCaptionText", "GrayText"),
        ("windowframe", "ButtonBorder"),
    ] {
        assert!(supports_condition(&format!("(color: {old})")), "{old}");
        assert_eq!(get(old), get(new), "{old}");
    }
    assert!(!supports_condition("(color: Menus)"));
}

#[test]
fn a_mix_of_too_many_colours_is_refused() {
    let mix = |n: usize| format!("(color: color-mix(in srgb{}))", ", red".repeat(n));
    assert!(supports_condition(&mix(64)));
    assert!(!supports_condition(&mix(65)));
    assert!(!supports_condition(&mix(100_000)));
}

/// Each factor with a percentage is a level of the result.
#[test]
fn calc_has_a_limit_of_levels() {
    fn level(k: usize, factors: usize) -> String {
        match k {
            0 => "(1%/1px)".into(),
            _ => format!("({}{})", level(k - 1, factors), "*(1%/1px)".repeat(factors)),
        }
    }
    let page = |k, factors| {
        let v = format!("calc(1% * {})", level(k, factors));
        Page::new(&format!(
            "<div id=a style='border-top-left-radius: {v}; width: {v}; margin: {v}'>x"
        ))
    };
    let read = |p: &Page, name| property_value(&p.style("a"), name).unwrap();
    let p = page(30, 250);
    assert_eq!(read(&p, "border-top-left-radius"), "0px");
    assert_eq!(read(&p, "width"), "auto");
    // As many as anybody writes are fine.
    let p = page(5, 10);
    assert!(read(&p, "border-top-left-radius").starts_with("calc("));
    assert!(read(&p, "width").len() > 100);
    let long = "calc(1%".to_string() + &" * 2".repeat(200) + &" + 1px".repeat(200) + ")";
    let p = Page::new(&format!("<div id=a style='width: {long}'>x"));
    assert_ne!(read(&p, "width"), "auto");
}

#[test]
fn each_side_of_a_border_has_its_own_colour() {
    let page = Page::new(
        "<p id=a style='border-color: lime color(srgb 0 1 0)'><p id=b style='border-color: color(srgb 0 1 0) lime #0f0'>
         <p id=c style='border-color: color(srgb 0 1 0)'>",
    );
    let of = |id| {
        ["top", "right", "bottom", "left"]
            .map(|side| property_value(&page.style(id), &format!("border-{side}-color")).unwrap())
    };
    let [old, new] = ["rgb(0, 255, 0)", "color(srgb 0 1 0)"];
    assert_eq!(of("a"), [old, new, old, new]);
    assert_eq!(of("b"), [new, old, old, old]);
    assert_eq!(of("c"), [new; 4]);
}

#[test]
fn form_controls_have_their_states() {
    let states = ElementStates::new();
    let all = |html: &str, selector: &str| -> String {
        let html = format!("<!doctype html><style>{selector} {{ top: 7px }}</style>{html}");
        let doc = parse_html(html.as_bytes(), None);
        let cx = StyleContext::new(800.0, 600.0).with_states(&states);
        let styles = compute_styles(&doc, &cx);
        let ids = doc.descendants(doc.root()).filter_map(|n| {
            let is = styles.get(n)?.layout.top == px(7.0);
            doc.attr_by_name(n, "id").filter(|_| is)
        });
        ids.collect::<Vec<_>>().join(" ")
    };
    let html = "<input id=a required><input id=b type=checkbox><input id=c type=button required>\
        <select id=d required><option value='' id=e>x<option id=f>y</select><textarea id=g></textarea>\
        <progress id=h></progress><progress id=i value=1></progress><p id=j contenteditable>x<b id=k>y</b>\
        <input id=l readonly value=x><input id=m disabled><textarea id=n placeholder=x></textarea>\
        <textarea id=o placeholder=x>y</textarea><input id=q placeholder=''><input id=r placeholder=x>\
        <input id=s placeholder=x value=y><input id=t type=checkbox checked>";
    for (selector, want) in [
        (":required", "a d"),
        (":optional", "b g l m n o q r s t"),
        (":read-write", "a g j k n o q r s"),
        ("input:read-only", "b c l m t"),
        (":placeholder-shown", "n r"),
        (":indeterminate", "h"),
        (":default", "t"),
        (":invalid", "a d"),
        (":valid", "b g n o q r s t"),
    ] {
        assert_eq!(all(html, selector), want, "{selector}");
    }
    let field = |attributes: &str| {
        let html = format!("<input id=x {attributes}>");
        [":in-range", ":out-of-range", ":valid", ":invalid"].map(|s| !all(&html, s).is_empty())
    };
    let [inside, outside] = [[true, false, true, false], [false, true, false, true]];
    let [right, wrong, unknown] = [
        [false, false, true, false],
        [false, false, false, true],
        [false; 4],
    ];
    for (attributes, want) in [
        ("type=number min=1 max=10 value=5", inside),
        ("type=number min=1 max=10 value=12", outside),
        ("type=number min=1 value=", inside),
        ("type=number value=12", right),
        // Steps begin at the value of the markup, unless there is a `min`.
        ("type=number value=1.5", right),
        ("type=number value=1.5 step=0.1", right),
        ("type=number value=1.5 step=any", right),
        ("type=number min=1 max=10 value=12 readonly", unknown),
        ("type=number min=1 max=10 value=12 disabled", unknown),
        ("type=range value=1000", inside),
        ("type=date min=2024-02-01 value=2024-02-29", inside),
        ("type=date max=2024-02-01 value=2024-02-29", outside),
        ("type=date min=2024-02-01 value=2023-02-29", inside),
        ("type=time min=22:00 max=06:00 value=23:30:01.5", inside),
        ("type=time min=22:00 max=06:00 value=12:00", outside),
        ("type=week min=2024-W10 value=2024-W09", outside),
        ("type=month max=2024-10 value=2025-01", outside),
        (
            "type=datetime-local max=2024-10-01T10:00 value=2024-10-01T10:01",
            outside,
        ),
        ("type=email value=a@b.c", right),
        ("type=email value='a b@c'", wrong),
        ("type=email multiple value='a@b, c@d'", right),
        ("type=url value=x:y", right),
        ("type=url value=x", wrong),
        ("pattern=a value=b", unknown),
        ("type=radio required", unknown),
        ("type=radio required checked", right),
        ("type=checkbox required", wrong),
        ("type=hidden required", unknown),
    ] {
        assert_eq!(field(attributes), want, "{attributes}");
    }
    let html = "<select disabled><option id=a><optgroup id=b><option id=c></select><fieldset disabled><select><option id=d></select>";
    assert_eq!(all(html, "option:disabled, optgroup:disabled"), "a b c d");
}

#[test]
fn the_screen_is_not_the_viewport() {
    let mut cx = StyleContext::new(400.0, 300.0);
    let is = |cx: &StyleContext, q: &str| MediaQueryList::parse(q).matches(cx);
    assert!(is(
        &cx,
        "(device-width: 400px) and (device-aspect-ratio: 4/3)"
    ));
    cx.screen = Some((1000.0, 500.0));
    assert!(is(
        &cx,
        "(device-width: 1000px) and (min-device-height: 500px)"
    ));
    assert!(is(
        &cx,
        "(device-aspect-ratio: 2/1) and (width: 400px) and (aspect-ratio: 4/3)"
    ));
    assert!(!is(&cx, "(max-device-width: 999px)"));
    // Of televisions only.
    for no in [
        "(scan)",
        "(scan: progressive)",
        "(resolution: -3dpi)",
        "not all and (resolution: -3dpi)",
    ] {
        assert!(!is(&cx, no), "{no}");
    }
    for yes in [
        "not all and (scan)",
        "(display-state: normal)",
        "(resizable)",
        "not all and (prefers-bold-text)",
    ] {
        assert!(is(&cx, yes), "{yes}");
    }
}

#[test]
fn addresses_are_trimmed_as_the_url_standard_says() {
    let log = RefCell::new(Vec::new());
    let loader = |url: &str| -> Option<LoadedCss> {
        log.borrow_mut().push(url.to_owned());
        None
    };
    let load = |head: &str| {
        let html = format!("<!doctype html>{head}<p id=p>");
        let cx = StyleContext::new(100.0, 100.0)
            .with_base_url("https://e.com/")
            .with_loader(&loader);
        Page::with(&html, &cx);
        log.borrow_mut().drain(..).collect::<Vec<_>>().join(" ")
    };
    // Control characters and the space go, any other white space is a part.
    let link = |href: &str| load(&format!("<link rel=stylesheet href='{href}'>"));
    assert_eq!(link(" \n\u{1}a.css\u{1f}\t "), "https://e.com/a.css");
    assert_eq!(
        link("\u{a0}a.css\u{3000}"),
        "https://e.com/%C2%A0a.css%E3%80%80"
    );
    assert_eq!(link("\u{85}"), "https://e.com/%C2%85");
    assert_eq!(link(""), "");
    let base = |href: &str| {
        load(&format!(
            "<base href='{href}'><link rel=stylesheet href=a.css>"
        ))
    };
    assert_eq!(base("\u{1} b/ "), "https://e.com/b/a.css");
    assert_eq!(base("\u{2003}b/"), "https://e.com/%E2%80%83b/a.css");
    let image = |url: &str| {
        let cx = StyleContext::new(100.0, 100.0).with_base_url("https://e.com/");
        let html = format!("<!doctype html><p id=p style='background: url(\"{url}\")'>");
        let BackgroundImage::Url(u, _) =
            Page::with(&html, &cx).style("p").visual.background_image[0].clone()
        else {
            panic!("no image");
        };
        u.to_string()
    };
    assert_eq!(image(" \u{1}a.png "), "https://e.com/a.png");
    assert_eq!(image("\u{a0}a.png"), "https://e.com/%C2%A0a.png");
}

#[test]
fn boxes_float_to_sides_of_the_text() {
    let page = Page::new(
        "<style>.s { float: inline-start; clear: Inline-End } .e { float: inline-end; clear: inline-start }</style>
         <div><p id=a class=s><p id=b class=e></div>
         <div dir=rtl><p id=c class=s><p id=d class=e><p id=e class=s dir=ltr>
         <p id=f class=s style='float: left; clear: both'><p id=g class=s style='position: absolute'></div>",
    );
    let of = |id: &str| {
        let s = page.style(id);
        let text = |name| property_value(&s, name).unwrap();
        (
            s.layout.float,
            s.layout.clear,
            text("float") + " " + &text("clear"),
        )
    };
    let (start, end) = ("inline-start inline-end", "inline-end inline-start");
    assert_eq!(of("a"), (Float::Left, Clear::Right, start.into()));
    assert_eq!(of("b"), (Float::Right, Clear::Left, end.into()));
    assert_eq!(of("c"), (Float::Right, Clear::Left, start.into()));
    assert_eq!(of("d"), (Float::Left, Clear::Right, end.into()));
    // Not its own direction, but the one around it.
    assert_eq!(of("e"), (Float::Right, Clear::Left, start.into()));
    assert_eq!(of("f"), (Float::Left, Clear::Both, "left both".into()));
    assert_eq!(
        of("g"),
        (Float::None, Clear::Left, "none inline-end".into())
    );
}

#[test]
fn anchors_and_areas() {
    let valid = |property: &str, value: &str, want: &str| {
        let has = check_declaration(property, value);
        let want = DeclarationCheck::Valid(want.into());
        assert_eq!(has, want, "{property}: {value}");
    };
    let computed = |css: &str, property: &str| property_value(&inline(css), property).unwrap();
    for (property, initial) in [
        ("anchor-name", "none"),
        ("anchor-scope", "none"),
        ("position-anchor", "normal"),
        ("position-area", "none"),
        ("position-visibility", "anchor-visible"),
    ] {
        assert_eq!(computed("", property), initial);
        valid(property, initial, initial);
    }
    for (property, value) in [
        ("anchor-name", "--Foo, --bar"),
        ("anchor-scope", "all"),
        ("anchor-scope", "--a, --b"),
        ("position-anchor", "auto"),
        ("position-anchor", "--foo"),
    ] {
        valid(property, value, value);
        assert_eq!(computed(&format!("{property}: {value}"), property), value);
    }
    // As written, and computed.
    for (value, want, own) in [
        ("left", "left", "left"),
        ("center center", "center", "center"),
        ("span-all", "span-all", "span-all"),
        ("top left", "left top", "left top"),
        ("top span-all", "top", "top"),
        ("top center", "center top", "center top"),
        ("start start", "start", "start"),
        ("start end", "start end", "start end"),
        ("start span-all", "start span-all", "block-start"),
        ("span-all start", "span-all start", "inline-start"),
        (
            "inline-end block-start",
            "block-start inline-end",
            "start end",
        ),
        ("inline-start", "inline-start", "inline-start"),
        (
            "self-inline-start center",
            "center self-inline-start",
            "center self-start",
        ),
        ("left self-y-end", "left self-y-end", "left self-y-end"),
    ] {
        valid("position-area", value, want);
        let css = format!("position-area: {value}");
        assert_eq!(computed(&css, "position-area"), own, "{value}");
    }
    let many = vec!["--a"; 1000].join(",");
    let long = format!("--{}", "a".repeat(2000));
    for (property, value) in [
        ("anchor-name", "foo"),
        ("anchor-name", "--foo --bar"),
        ("anchor-name", many.as_str()),
        ("anchor-name", long.as_str()),
        ("anchor-scope", "none, --a"),
        ("position-anchor", "--a, --b"),
        ("position-area", "none none"),
        ("position-area", "left right"),
        ("position-area", "left start"),
        ("position-area", "start self-end"),
        ("position-area", "block-start self-inline-end"),
        ("position-area", "top left top"),
    ] {
        let has = check_declaration(property, value);
        assert_eq!(has, DeclarationCheck::Invalid, "{property}");
    }
}

#[test]
fn areas_on_the_screen() {
    use AreaSpan::*;
    let lines = |css: &str| {
        let s = inline(css);
        Lines {
            mode: s.text.writing_mode,
            direction: s.text.direction,
        }
    };
    let ltr = lines("");
    let rtl = lines("direction: rtl");
    let right_left = lines("writing-mode: vertical-rl");
    let up = lines("writing-mode: sideways-lr");
    for (value, container, own, want) in [
        ("none", ltr, ltr, None),
        ("left", ltr, ltr, Some([Start, All])),
        ("top", ltr, ltr, Some([All, Start])),
        ("left", rtl, rtl, Some([Start, All])),
        ("x-start", rtl, ltr, Some([End, All])),
        ("self-x-start", rtl, ltr, Some([Start, All])),
        ("start end", ltr, ltr, Some([End, Start])),
        ("start end", rtl, ltr, Some([Start, Start])),
        ("start end", right_left, ltr, Some([End, End])),
        ("self-start self-end", ltr, right_left, Some([End, End])),
        ("start", up, ltr, Some([Start, End])),
        ("span-inline-start", rtl, ltr, Some([ToEnd, All])),
        ("span-all center", ltr, ltr, Some([Center, All])),
        ("span-all center", right_left, ltr, Some([All, Center])),
    ] {
        let area = inline(&format!("position-area: {value}"));
        let area = area.extra().position_area;
        assert_eq!(area.spans(container, own), want, "{value}");
    }
}

#[test]
fn functions_about_anchors() {
    let check = |property: &str, value: &str| check_declaration(property, value);
    for (property, value, want) in [
        ("top", "anchor(top)", "anchor(top)"),
        ("top", "anchor(self-end --Foo)", "anchor(--Foo self-end)"),
        ("left", "ANCHOR(--a 50%, 0)", "anchor(--a 50%, 0px)"),
        ("left", "anchor(min(50%, 100%))", "anchor(calc(50%))"),
        (
            "top",
            "calc((anchor(--a top) + anchor(--b bottom)) / 2)",
            "calc(0.5 * (anchor(--a top) + anchor(--b bottom)))",
        ),
        (
            "bottom",
            "calc(anchor(--a left, 1px) + 10%)",
            "calc(10% + anchor(--a left, 1px))",
        ),
        (
            "top",
            "anchor(--a top, anchor-size(width, calc(5px + 1%)))",
            "anchor(--a top, anchor-size(width, calc(1% + 5px)))",
        ),
        ("width", "anchor-size()", "anchor-size()"),
        ("width", "anchor-size(10px)", "anchor-size(10px)"),
        ("margin-left", "anchor-size(--a)", "anchor-size(--a)"),
        (
            "max-height",
            "anchor-size(self-inline --a, calc(1px + 5%))",
            "anchor-size(--a self-inline, calc(5% + 1px))",
        ),
    ] {
        let want = DeclarationCheck::Valid(want.into());
        assert_eq!(check(property, value), want, "{property}: {value}");
    }
    let deep = format!("{}1px{}", "anchor(top, ".repeat(5000), ")".repeat(5000));
    // Each box works it out for itself.
    let row = |n: usize| format!("min({})", vec!["min(1%, 2px)"; n].join(","));
    let long = |n: usize| format!("calc(anchor(top) + max({}))", vec![row(100); n].join(","));
    let valid = |v: &str| check("top", v) != DeclarationCheck::Invalid;
    assert!(valid(&long(2)) && !valid(&long(100)));
    assert!(valid(&long(100).replace("anchor(top)", "1px")));
    for (property, value) in [
        ("top", "anchor()"),
        ("top", "anchor(--a)"),
        ("top", "anchor(foo top)"),
        ("top", "anchor(--a width)"),
        ("top", "anchor(--a top 1px)"),
        ("top", "anchor(--a top, 1)"),
        ("top", "anchor(--a top, auto)"),
        ("top", "anchor(--a calc(50% + 1px))"),
        ("top", "anchor(--a 2 * 20%)"),
        ("top", deep.as_str()),
        ("width", "anchor(--a top)"),
        ("margin-top", "anchor(--a top)"),
        ("width", "anchor-size(, 10px)"),
        ("width", "anchor-size(--a,)"),
        ("width", "anchor-size(--a, width)"),
        ("padding-left", "anchor-size(--a width)"),
        ("flex-basis", "anchor-size(--a width)"),
    ] {
        let short = &value[..value.len().min(60)];
        let has = check(property, value);
        assert_eq!(has, DeclarationCheck::Invalid, "{property}: {short}");
    }
}

#[test]
fn answers_about_anchors() {
    let px = |v| LengthOrAuto::Length(LengthPercentage::Px(v));
    let with = |css: &str| {
        let s = inline(css);
        assert!(s.has_anchor_functions(), "{css}");
        let answer = &mut |id: PropertyId, f: &AnchorFn| match (f.name.as_deref(), f.part) {
            (Some("--none"), _) => None,
            (_, AnchorPart::Side(AnchorSide::Top)) => {
                Some(if id == PropertyId::Top { 7.0 } else { 0.0 })
            }
            (_, AnchorPart::Share(v)) => Some(v * 100.0),
            (_, AnchorPart::Size(_)) => Some(-20.0),
            _ => None,
        };
        s.with_anchors(None, &mut 1000, answer)
    };
    for (css, want) in [
        ("top: anchor(top)", px(7.0)),
        ("top: anchor(25%)", px(25.0)),
        ("top: calc(2 * anchor(top) + 1px)", px(15.0)),
        ("top: anchor(--none top)", LengthOrAuto::Auto),
        ("top: calc(1px + anchor(--none top))", LengthOrAuto::Auto),
        ("top: anchor(--none top, anchor(top))", px(7.0)),
        ("top: max(anchor(--none top, 3px), 2px)", px(3.0)),
        (
            "top: anchor(--none top, 10%)",
            LengthOrAuto::Length(LengthPercentage::Percent(0.1)),
        ),
    ] {
        assert_eq!(with(css).layout.top, want, "{css}");
    }
    let s = with(
        "width: anchor-size(); max-width: anchor-size(--none); margin-left: anchor-size(--none)",
    );
    assert_eq!(s.layout.width, Size::Length(LengthPercentage::Px(0.0)));
    assert_eq!(s.layout.max_width, Size::None);
    assert_eq!(s.layout.margin_left, px(0.0));
    assert!(!inline("top: 1px").has_anchor_functions());

    // Before there is an answer, and with `zoom`.
    let s = inline("top: calc(anchor(top, 10px) + 1px)");
    assert_eq!(s.layout.top.resolve(0.0), Some(11.0));
    let p = Page::new("<div id=x style='zoom: 2; top: calc(hypot(3px, anchor(top, 4px)))'>");
    let zoomed = p.map.zoomed(&p.doc).unwrap();
    let s = zoomed.get(p.node("x")).unwrap();
    assert_eq!(s.layout.top.resolve(0.0), Some(10.0));
    let s = s.with_anchors(None, &mut 1000, &mut |_, _| Some(8.0));
    assert_eq!(s.layout.top.resolve(0.0), Some(10.0));

    // With something that percentages are of, nothing of the calculation is
    // left, but it costs as much as it is long.
    let css = "top: calc(anchor(top) + 10%); left: calc(anchor(--none top, 5px) + 10%);\
         margin-top: calc(anchor-size(width) + 10%); width: calc(anchor-size() + 10%)";
    let room = AnchorRoom {
        width: 100.0,
        height: 200.0,
        margin: 300.0,
    };
    let mut left = 1000;
    let s = inline(css).with_anchors(Some(room), &mut left, &mut |_, f| {
        f.name.is_none().then_some(1.0)
    });
    assert_eq!((&s.layout.top, &s.layout.left), (&px(21.0), &px(15.0)));
    assert_eq!(s.layout.margin_top, px(31.0));
    assert_eq!(s.layout.width, Size::Length(LengthPercentage::Px(11.0)));
    assert!(left < 1000);
    let s = inline(css).with_anchors(Some(room), &mut 0, &mut |_, _| Some(1.0));
    assert_eq!(s.layout.top, LengthOrAuto::Auto);
}

#[test]
fn aligned_to_the_middle_of_anchors() {
    for property in ["justify-self", "align-self"] {
        let css = format!("{property}: anchor-center");
        let s = inline(&css);
        assert_eq!(property_value(&s, property).unwrap(), "anchor-center");
        assert!(s.asks_anchors());
        let has = check_declaration(property, "anchor-center");
        assert_eq!(has, DeclarationCheck::Valid("anchor-center".into()));
        let has = check_declaration(property, "safe anchor-center");
        assert_eq!(has, DeclarationCheck::Invalid);
    }
    assert_eq!(Align::AnchorCenter.safety(), (Align::Center, false));
    for property in ["align-content", "justify-content", "align-items"] {
        let has = check_declaration(property, "anchor-center");
        assert_eq!(has, DeclarationCheck::Invalid, "{property}");
    }
    let has = |css: &str| Page::new(&format!("<p style='{css}'>")).map.has_anchors();
    assert!(has("position-area: top") && has("top: anchor(top)"));
    assert!(has("position-try-fallbacks: flip-x"));
    assert!(!has(
        "anchor-name: --a; position-anchor: --a; align-self: center"
    ));
}

#[test]
fn places_to_try() {
    let computed = |css: &str, property: &str| property_value(&inline(css), property).unwrap();
    for (property, value, want) in [
        ("position-visibility", "always", "always"),
        (
            "position-visibility",
            "no-overflow anchor-valid",
            "anchor-valid no-overflow",
        ),
        ("position-try-order", "MOST-WIDTH", "most-width"),
        ("position-try-fallbacks", "none", "none"),
        (
            "position-try-fallbacks",
            "flip-inline flip-block --Foo, flip-x",
            "--Foo flip-inline flip-block, flip-x",
        ),
        (
            "position-try-fallbacks",
            "top left, flip-start",
            "left top, flip-start",
        ),
        ("position-try", "normal flip-block", "flip-block"),
        (
            "position-try",
            "most-height --a, top",
            "most-height --a, top",
        ),
    ] {
        let has = check_declaration(property, value);
        let want = DeclarationCheck::Valid(want.into());
        assert_eq!(has, want, "{property}: {value}");
    }
    let css = "position-try: most-width inline-end block-start, --a flip-y";
    assert_eq!(computed(css, "position-try-order"), "most-width");
    assert_eq!(
        computed(css, "position-try-fallbacks"),
        "start end, --a flip-y"
    );
    for (property, value) in [
        ("position-visibility", "always no-overflow"),
        ("position-visibility", "no-overflow no-overflow"),
        ("position-try-order", "none"),
        ("position-try-fallbacks", "none, flip-x"),
        ("position-try-fallbacks", "flip-x flip-x"),
        ("position-try-fallbacks", "--a --b"),
        ("position-try-fallbacks", "--a top"),
        ("position-try-fallbacks", "top flip-x"),
        ("position-try", "most-width"),
        ("position-try", "flip-x most-width"),
    ] {
        let has = check_declaration(property, value);
        assert_eq!(has, DeclarationCheck::Invalid, "{property}: {value}");
    }
    // Anchored boxes are laid out, so that a page that asks is told so.
    assert!(supports_property("position-try", "flip-x"));
    assert!(!supports_property("position-try", "most-width"));

    let html = "<style>@position-try --a { top: 1px }\
         @media print { @position-try --b { top: 1px } }\
         @position-try c { top: 1px } @position-try --d --e { top: 1px }\
         @position-try --f {}</style>";
    let doc = parse_html(html.as_bytes(), Some("utf-8"));
    let cx = StyleContext::new(800.0, 600.0);
    let all = collect_sheets(&doc, &cx).position_tries(&cx);
    let all: Vec<_> = all.iter().map(|t| (&*t.name, t.is_empty())).collect();
    assert_eq!(all, [("--a", false), ("--f", true)]);

    // What the rules make of a style, with those of the element below them.
    let html = "<style>@position-try --a { left: 7px; margin-inline-start: 2em; color: red;\
         width: var(--w); height: 5px !important }\
         @position-try --b { inset: unset; position-area: top; align-self: end }\
         p { font-size: 10px; left: 1px; top: 3px; height: 9px !important; --w: 40px;\
         position-try-fallbacks: flip-x, --a, --none, --b flip-y }</style><p id=x><p id=y>";
    let p = Page::new(html);
    let s = p.style("x");
    let places: Vec<_> = s.extra().try_places.iter().collect();
    assert_eq!(places.iter().map(|p| p.option).collect::<Vec<_>>(), [1, 3]);
    let px = |v| LengthPercentage::Px(v);
    let (a, b) = (&places[0].layout, &places[1].layout);
    assert_eq!(a.left, LengthOrAuto::Length(px(7.0)));
    assert_eq!(a.top, LengthOrAuto::Length(px(3.0)));
    assert_eq!(a.margin_left, LengthOrAuto::Length(px(20.0)));
    assert_eq!(a.width, Size::Length(px(40.0)));
    assert_eq!(a.height, Size::Length(px(9.0)));
    assert_eq!(
        (&b.left, &b.top),
        (&LengthOrAuto::Auto, &LengthOrAuto::Auto)
    );
    assert!(!places[1].position_area.is_none() && places[0].position_area.is_none());
    assert_eq!(places[1].align_self, Align::End);
    // The style itself knows nothing of that.
    assert_eq!(s.layout.left, LengthOrAuto::Length(px(1.0)));
}

#[test]
fn buttons_break_lines_as_what_is_around_them() {
    let p = Page::new("<div style='white-space: nowrap'><button id=a>x</button><input id=b type=button></div><button id=c>x</button>");
    assert_eq!(
        property_value(&p.style("a"), "white-space").unwrap(),
        "nowrap"
    );
    assert_eq!(property_value(&p.style("b"), "white-space").unwrap(), "pre");
    assert_eq!(
        property_value(&p.style("c"), "white-space").unwrap(),
        "normal"
    );
}

#[test]
fn values_have_one_form_for_scripts() {
    for (property, value, said) in [
        ("background-position", "top", "center top"),
        (
            "background-position",
            "10px, bottom left",
            "10px center, left bottom",
        ),
        ("background-position", "center right 7%", "right 7% center"),
        (
            "object-position",
            "bottom 10% right 20%",
            "right 20% bottom 10%",
        ),
        ("offset-anchor", "auto", "auto"),
        (
            "background-size",
            "1px, auto auto, cover",
            "1px auto, auto, cover",
        ),
        ("border-top-left-radius", "1px 1px", "1px"),
        ("grid-auto-flow", "dense row", "dense"),
        ("grid-auto-flow", "dense column", "column dense"),
        ("grid-template-areas", "\"a   ..  b\"", "\"a . b\""),
        ("white-space-collapse", "Preserve", "preserve"),
    ] {
        let got = check_declaration(property, value);
        let want = DeclarationCheck::Valid(said.into());
        assert_eq!(got, want, "{property}: {value}");
    }
}

#[test]
fn half_of_white_space() {
    for (css, whole, half) in [
        ("white-space: pre", "pre", "preserve"),
        (
            "white-space: nowrap; white-space-collapse: preserve",
            "pre",
            "preserve",
        ),
        (
            "white-space-collapse: preserve-breaks",
            "pre-line",
            "preserve-breaks",
        ),
        (
            "white-space: pre; white-space-collapse: collapse",
            "nowrap",
            "collapse",
        ),
        // Not one of its own values.
        ("white-space-collapse: pre", "normal", "collapse"),
    ] {
        let s = inline(css);
        let of = |name| property_value(&s, name);
        assert_eq!(of("white-space").as_deref(), Some(whole), "{css}");
        assert_eq!(of("white-space-collapse").as_deref(), Some(half), "{css}");
    }
}

#[test]
fn control_parts_only_match_their_own_controls() {
    let p = Page::new(
        "<style>::-webkit-slider-thumb{width:12px}
         ::-webkit-progress-value{width:24px}
         ::file-selector-button{width:32px}
         ::-webkit-file-upload-button{height:16px}
         ::-webkit-scrollbar-thumb{width:7px} ::-webkit-scrollbar-track{width:13px}
         ::-webkit-scrollbar{display:none}</style>
         <input type=range id=r><input type=file id=f><progress id=p></progress><div id=d></div>",
    );
    let parts = |id| p.map.control_parts(p.node(id));
    let width = |s: &ComputedStyle| s.layout.width.resolve(100.0);
    let [thumb, track] = p.map.scrollbar_parts(p.node("r"));
    assert_eq!(width(thumb.unwrap()), Some(7.0));
    assert_eq!(width(track.unwrap()), Some(13.0));
    assert!(!p.map.has_first_letters());
    assert_eq!(width(parts("r")[1].unwrap()), Some(12.0));
    assert_eq!(width(parts("p")[1].unwrap()), Some(24.0));
    let button = parts("f")[0].unwrap();
    assert_eq!(width(button), Some(32.0));
    assert_eq!(button.layout.height.resolve(100.0), Some(16.0));
    assert!(parts("f")[1].is_none());
    assert_eq!(parts("d"), [None, None]);
    assert_eq!(
        p.map.scrollbar(p.node("f")).unwrap().layout.display,
        Display::None
    );
}

#[test]
fn styles_of_pseudo_elements_on_request() {
    let doc = parse_html(
        b"<!doctype html><style>::selection { background: lime } #a::selection { color: red }
          input::placeholder { color: teal } @media print { input::placeholder { color: red } }</style>
          <p id=a><b>x</b></p><i>y</i><input>",
        Some("utf-8"),
    );
    let cx = StyleContext::new(1000.0, 500.0);
    let mut cache = SheetCache::default();
    let sheets = cache.collect(&doc, &cx, None);
    let mut map = StyleMap::default();
    map.restyle(&doc, &cx, &sheets, &[]);
    let of = |tag: &str, which: &str, property: &str| {
        let mut all = doc.descendants(doc.root());
        let n = all.find(|&n| doc.tag_name(n) == Some(tag)).unwrap();
        let s = map.pseudo_style(&doc, &cx, &sheets, n, which)?;
        property_value(&s, property)
    };
    // Twice, as the second time it is known.
    for _ in 0..2 {
        // From the highlight around it.
        assert_eq!(
            of("b", "selection", "color").as_deref(),
            Some("rgb(255, 0, 0)")
        );
        assert_eq!(
            of("b", "selection", "background-color").as_deref(),
            Some("rgb(0, 255, 0)")
        );
        assert_eq!(
            of("i", "selection", "color").as_deref(),
            Some("rgb(0, 0, 0)")
        );
        assert_eq!(
            of("input", "placeholder", "color").as_deref(),
            Some("rgb(0, 128, 128)")
        );
        assert_eq!(
            of("i", "placeholder", "color").as_deref(),
            Some("rgb(117, 117, 117)")
        );
        assert_eq!(of("i", "marker", "color"), None);
        assert_eq!(of("i", "nothing", "color"), None);
    }
}

#[test]
fn variants_of_fonts() {
    for (property, value, said) in [
        (
            "font-variant",
            "super slashed-zero small-caps",
            Some("small-caps slashed-zero super"),
        ),
        (
            "font-variant",
            "historical-forms titling-caps",
            Some("titling-caps historical-forms"),
        ),
        ("font-variant", "small-caps all-small-caps", None),
        ("font-variant", "small-caps normal", None),
        (
            "font-variant-caps",
            "All-Petite-Caps",
            Some("all-petite-caps"),
        ),
        ("font-variant-alternates", "stylistic(a)", None),
        (
            "font-variant-numeric",
            "slashed-zero tabular-nums",
            Some("tabular-nums slashed-zero"),
        ),
        (
            "font-feature-settings",
            "'dlig' 1, \"smcp\" on, 'liga' off",
            Some("\"dlig\", \"smcp\", \"liga\" 0"),
        ),
        ("font-feature-settings", "'swsh' 2", Some("\"swsh\" 2")),
        ("font-kerning", "None", Some("none")),
        ("font", "all-small-caps 1px a", None),
        ("font", "small-caps 1px a", Some("small-caps 1px a")),
    ] {
        let want = said.map_or(DeclarationCheck::Invalid, |s| {
            DeclarationCheck::Valid(s.into())
        });
        assert_eq!(
            check_declaration(property, value),
            want,
            "{property}: {value}"
        );
    }
    let s = inline("font-variant: unicase historical-forms ordinal; font-feature-settings: 'zero', 'aalt' 2, 'zero' off");
    for (property, want) in [
        ("font-variant", "unicase historical-forms ordinal"),
        ("font-variant-caps", "unicase"),
        ("font-variant-alternates", "historical-forms"),
        ("font-feature-settings", "\"aalt\" 2, \"zero\" 0"),
        ("font", ""),
    ] {
        assert_eq!(
            property_value(&s, property).as_deref(),
            Some(want),
            "{property}"
        );
    }
}

#[test]
fn appearances() {
    let all = "none auto textfield menulist-button button checkbox listbox menulist meter progress-bar radio searchfield textarea";
    for value in all.split(' ') {
        for name in ["appearance", "-webkit-appearance"] {
            assert_eq!(
                check_declaration(name, value),
                DeclarationCheck::Valid(value.into())
            );
            let s = inline(&format!("{name}: {value}"));
            assert_eq!(property_value(&s, name).as_deref(), Some(value));
        }
    }
    for value in ["push-button", "caret", "button-bevel", "auto none"] {
        assert_eq!(
            check_declaration("appearance", value),
            DeclarationCheck::Invalid
        );
    }
    let s = inline("appearance: button; appearance: slider-horizontal");
    assert_eq!(property_value(&s, "appearance").as_deref(), Some("button"));
}

#[test]
fn geometry_and_presentation_of_svg() {
    let doc = lean_dom::parse_html(
        b"<style>g { r: 5px; cx: 1px } #a { r: 2em; font-size: 10px; cx: unset; d: path('M0 0') } #b { r: 3px; r: 4; r: red; cx: inherit; x: calc(50% - 1px) }</style>\
          <svg><g font-size=9 pointer-events=none><circle id=a /><rect id=b display=none /></g></svg><p id=c font-size=9>",
        None,
    );
    let styles = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
    let style = |id: &str| {
        let mut all = doc.descendants(doc.root());
        let node = all.find(|n| doc.attr_by_name(*n, "id") == Some(id)).unwrap();
        styles.get(node).unwrap()
    };
    let of = |id: &str, name: &str| {
        let custom = SVG_GEOMETRY.iter().find(|p| p.0 == name).unwrap().1;
        style(id).custom_property(custom).map(str::to_owned)
    };
    assert_eq!(of("a", "r").as_deref(), Some("20px"));
    assert_eq!(of("a", "cx"), None);
    assert_eq!(of("a", "d").as_deref(), Some("path('M0 0')"));
    assert_eq!(of("b", "r").as_deref(), Some("3px"));
    assert_eq!(of("b", "cx").as_deref(), Some("1px"));
    assert_eq!(of("b", "x").as_deref(), Some("calc(50% - 1px)"));
    assert_eq!(style("b").text.font_size, 9.0);
    assert_eq!(style("b").text.pointer_events, PointerEvents::None);
    assert_eq!(style("b").layout.display, Display::None);
    assert_eq!(style("c").text.font_size, 16.0);
}

#[test]
fn only_controls_with_text_have_a_placeholder() {
    let doc = parse_html(
        b"<!doctype html><style>::placeholder { color: teal; direction: rtl } ::marker { color: red }
          input:focus::placeholder { color: lime }</style><input><textarea></textarea><li>x</li>",
        Some("utf-8"),
    );
    let cx = StyleContext::new(1000.0, 500.0);
    let sheets = collect_sheets(&doc, &cx);
    let map = compute_styles(&doc, &cx);
    let node = |tag: &str| {
        let mut all = doc.descendants(doc.root());
        all.find(|&n| doc.tag_name(n) == Some(tag)).unwrap()
    };
    let color = |s: Option<&std::rc::Rc<ComputedStyle>>| property_value(s?, "color");
    for tag in ["input", "textarea"] {
        let style = map.placeholder(&doc, node(tag));
        assert_eq!(color(style).as_deref(), Some("rgb(0, 128, 128)"));
        assert_eq!(property_value(style.unwrap(), "direction").as_deref(), Some("ltr"));
        // Which it does not show, but scripts may ask.
        let marker = map.pseudo_style(&doc, &cx, &sheets, node(tag), "marker");
        assert_eq!(color(marker.as_ref()).as_deref(), Some("rgb(255, 0, 0)"));
        assert!(map.pseudo_style(&doc, &cx, &sheets, node(tag), "selection").is_none());
    }
    assert!(map.placeholder(&doc, node("li")).is_none());
    assert_eq!(color(map.marker(node("li"))).as_deref(), Some("rgb(255, 0, 0)"));
}

#[test]
fn nested_highlights_resolve_variables_at_their_origin() {
    let doc = parse_html(
        b"<!doctype html><style>
        div { --ink: red } div::highlight(note) { color: var(--ink) }
        p::highlight(note) { background: lime }
        b { --ink: blue } i { --ink: green }
        </style><div><p><b>x</b><i>y</i></p></div>",
        Some("utf-8"),
    );
    let cx = StyleContext::new(800.0, 600.0);
    let sheets = collect_sheets(&doc, &cx);
    let map = compute_styles(&doc, &cx);
    let ids: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| matches!(doc.tag_name(n), Some("b" | "i")))
        .collect();
    let found = map.highlights(&doc, &cx, &sheets, &ids, "note");
    assert_eq!(found.len(), 2);
    let first = found[0].as_ref().unwrap();
    assert_eq!(first.text.color, RED);
    assert_eq!(first.background_color(), Rgba::rgb(0, 255, 0));
    assert!(std::rc::Rc::ptr_eq(first, found[1].as_ref().unwrap()));
}

#[test]
fn highlights_of_many_elements_are_as_asked_one_by_one() {
    let html = "<!doctype html><style>::selection { background: lime } .a::selection { color: red }
          b::selection { background: blue; color: currentcolor } i { color: teal }</style>
          <div class=a><p>x <b>y <i>z</i></b></p><i>u</i></div><p><i>v</i></p>";
    let doc = parse_html(html.as_bytes(), Some("utf-8"));
    let cx = StyleContext::new(1000.0, 500.0);
    let sheets = collect_sheets(&doc, &cx);
    let map = compute_styles(&doc, &cx);
    let all: Vec<NodeId> = doc.descendants(doc.root()).filter(|&n| doc.is_element(n)).collect();
    let found = map.selections(&doc, &cx, &sheets, &all);
    assert_eq!(found.len(), all.len());
    for (&n, style) in all.iter().zip(&found) {
        let one = map.pseudo_style(&doc, &cx, &sheets, n, "selection");
        assert_eq!(style.as_deref(), one.as_deref(), "{:?}", doc.tag_name(n));
    }
    // Nothing is looked at without a rule.
    let doc = parse_html(b"<!doctype html><style>p { color: red }</style><p>x", Some("utf-8"));
    let sheets = collect_sheets(&doc, &cx);
    let all: Vec<NodeId> = doc.descendants(doc.root()).filter(|&n| doc.is_element(n)).collect();
    assert!(compute_styles(&doc, &cx).selections(&doc, &cx, &sheets, &all).is_empty());
}

#[test]
fn own_currentcolor_in_functions() {
    let p = Page::new("<body style='color:blue'><b style='background:color-mix(in srgb,currentcolor 50%,transparent);color:red'></b>
        <i style='color:rgb(from currentcolor b g r);background:rgb(from currentcolor r g b)'></i>");
    let bg = p.style("b").background_color();
    assert_eq!((bg.r, bg.g, bg.b), (255, 0, 0));
    assert_eq!(bg.a, 128);
    assert_eq!(p.style("i").text.color, RED);
    assert_eq!(p.style("i").background_color(), RED);
}

#[test]
fn dark_system_colors() {
    let p = Page::new(
        "<html style='color-scheme:dark'><input><button>OK</button>
        <i style='color:initial;background:Canvas'></i><input id=x style='color-scheme:light'>",
    );
    let white = Rgba::rgb(255, 255, 255);
    for tag in ["html", "body", "input", "button", "i"] {
        assert_eq!(p.style(tag).text.color, white, "{tag}");
    }
    assert_eq!(p.style("i").background_color(), Rgba::rgb(18, 18, 18));
    assert_eq!(p.style("input").background_color(), Rgba::rgb(48, 48, 48));
    assert_eq!(p.style("button").background_color(), Rgba::rgb(69, 69, 69));
    assert_eq!(p.style("x").background_color(), white);
    assert_eq!(p.style("x").text.color, Rgba::BLACK);
}

#[test]
fn image_set_density_type_and_cursor() {
    let list = inline("list-style-image:image-set(url(marker.png) 2x)");
    assert_eq!(list.text.list_style_image.as_ref().unwrap().density(), 2.0);
    let html = "<!doctype html><div style='background-image:image-set(url(bad) type(\"image/unknown\") 1x,
        url(big) 3x, url(small) 1x, url(mid) 192dpi type(\"image/png\"));cursor:image-set(url(a) 1x) 1 2,pointer'>";
    for (ratio, want, density) in [(1.0, "small", 1.0), (1.5, "mid", 2.0), (4.0, "big", 3.0)] {
        let mut cx = StyleContext::new(500.0, 500.0);
        cx.device_pixel_ratio = ratio;
        let s = Page::with(html, &cx).style("div");
        assert!(
            matches!(&s.visual.background_image[0], BackgroundImage::Url(u, d) if u.ends_with(want) && *d == density)
        );
        assert_eq!(s.text.cursor, Cursor::Pointer);
    }
}

#[test]
fn mask_axes_and_legacy_box_properties_leave_flex_alone() {
    let s = inline(
        "mask-position-x:9px;mask-position:1px 2px;-webkit-mask-position-y:4px;
        display:flex;justify-content:center;align-items:stretch;flex-grow:2;
        -webkit-box-pack:end;-webkit-box-pack:justify;-webkit-box-align:center;-webkit-box-flex:3",
    );
    let r = &s.rare;
    assert_eq!(r.mask_position[0].x, PX(1.0));
    assert_eq!(r.mask_position[0].y, PX(4.0));
    assert_eq!(r.justify_content, Align::Center);
    assert_eq!(r.align_items, Align::Stretch);
    assert_eq!(r.flex_grow, 2.0);
}

#[test]
fn view_transition_named_and_wildcard_keyframes() {
    let page = sheet(
        "::view-transition-new(*) {opacity:.2}
        ::view-transition-new(card) {animation: show 1s linear both}
        @keyframes show {from {opacity:0} to {opacity:1}}",
    );
    let root = page.node("html");
    assert_eq!(
        page.style("html").extra().view_transition_name.as_deref(),
        Some("root")
    );
    let cx = StyleContext::new(1000.0, 500.0);
    let sheets = collect_sheets(&page.doc, &cx);
    let sample = |name| {
        page.map
            .view_effect(&page.doc, &cx, &sheets, root, name)
            .sample(500.0, 250.0)
    };
    let (card, fade, active) = sample("view-transition-new(card)");
    assert!(active && fade.is_none());
    assert!((card.rare.opacity - 0.5).abs() < 0.001);
    assert_eq!(sample("view-transition-new(other)").0.rare.opacity, 0.2);
    assert_eq!(sample("view-transition-old(card)").0.rare.opacity, 1.0);
}

#[test]
fn legacy_box_values_are_independent_longhands() {
    let s = inline("display:-webkit-inline-box;-webkit-box-pack:justify;-webkit-box-align:center;-webkit-box-flex:1.5");
    for (name, value) in [
        ("display", "-webkit-inline-box"),
        ("-webkit-box-pack", "justify"),
        ("-webkit-box-align", "center"),
        ("-webkit-box-flex", "1.5"),
    ] {
        assert!(supports_property(name, value));
        assert_eq!(property_value(&s, name).as_deref(), Some(value));
    }
    assert!(!supports_property("-webkit-box-align", "justify"));
    assert!(!supports_property("-webkit-box-pack", "space-between"));
    assert!(!supports_property("-webkit-box-flex", "-1"));
}

#[test]
fn disclosure_and_control_defaults() {
    let p = Page::new("<details><summary id=a>A</summary><summary id=b>B</summary></details><dialog></dialog><textarea wrap=off></textarea><select style='appearance:base-select'></select>");
    assert_eq!(p.style("a").layout.display, Display::ListItem);
    assert_eq!(p.style("b").layout.display, Display::None);
    assert_eq!(p.style("dialog").layout.display, Display::None);
    assert_eq!(p.style("textarea").text.white_space, WhiteSpace::Pre);
    assert_eq!(p.style("textarea").extra().resize, Resize::Both);
    assert_eq!(p.style("select").rare.appearance, Appearance::BaseSelect);
}

#[test]
fn initial_letter_values() {
    for (value, css) in [
        ("2.5 2", "2.5 2"),
        ("2", "2"),
        ("1 0", "normal"),
        ("0.5", "normal"),
    ] {
        let style = inline(&format!("initial-letter:{value}"));
        assert_eq!(
            property_value(&style, "initial-letter").as_deref(),
            Some(css)
        );
    }
    assert!(supports_property("text-emphasis", "dot red"));
}

#[test]
fn inherited_gradient_uses_the_child_color_between_stops() {
    for stops in ["in oklab, currentColor, blue", "blue, 20%, currentColor"] {
        let p = sheet(&format!(
            "#x {{color:blue;background-image:linear-gradient({stops})}}
             #y {{color:red;background-image:inherit}}"
        ));
        let child = p.style("y");
        let direct = inline(&format!(
            "color:red;background-image:linear-gradient({stops})"
        ));
        let colors = |s: &ComputedStyle| {
            let Some(BackgroundImage::LinearGradient(g)) = s.visual.background_image.first() else {
                panic!()
            };
            g.stops[0]
                .blend
                .as_ref()
                .unwrap()
                .colors_for(s.text.color, g.stops.len())
                .into_owned()
        };
        assert_eq!(colors(&child).len(), 15);
        assert_eq!(colors(&child), colors(&direct));
    }
}

#[test]
fn ancestor_highlight_only_overrides_declared_ink() {
    let p = sheet("#x::highlight(note) { background:lime }
        #x::highlight(edge) { -webkit-text-stroke-color:red; text-shadow:none }
        #y { -webkit-text-fill-color:blue; -webkit-text-stroke:3px green; text-shadow:2px 3px red }");
    let cx = StyleContext::new(1000.0, 500.0);
    let sheets = collect_sheets(&p.doc, &cx);
    let child = p.style("y");
    let highlight = |name| {
        p.map.highlights(&p.doc, &cx, &sheets, &[p.node("y")], name)[0]
            .clone()
            .unwrap()
    };
    let note = highlight("note");
    assert_eq!(note.background_color(), Rgba::rgb(0, 255, 0));
    let edge = highlight("edge");
    for name in [
        "-webkit-text-fill-color",
        "-webkit-text-stroke-width",
        "-webkit-text-stroke-color",
        "text-shadow",
    ] {
        let own = property_value(&child, name).unwrap();
        assert_eq!(property_value(&note, name).unwrap(), own);
        let expected = match name {
            "-webkit-text-stroke-color" => "rgb(255, 0, 0)",
            "text-shadow" => "none",
            _ => &own,
        };
        assert_eq!(property_value(&edge, name).unwrap(), expected);
    }
}
