//! Tests of what boxes can be scrolled to.

use lean_dom::NodeId;

use crate::tests::{page, Page};
use crate::{BoxIndex, Point};

fn find(p: &Page, id: &str) -> NodeId {
    let mut all = p.doc.descendants(p.doc.root());
    all.find(|n| p.doc.attr(*n, lean_dom::atoms::ID) == Some(id))
        .unwrap()
}

/// `scrollWidth` and `scrollHeight` of `a`, which does not scroll.
fn size(html: &str) -> (f32, f32) {
    let p = page(html);
    let size = p.out.overflow_size(find(&p, "a"), &mut BoxIndex::default());
    let size = size.unwrap();
    (size.width, size.height)
}

fn scroll_size(outer: &str, child: &str, content: &str) -> (f32, f32) {
    let p = page(&format!(
        "<div id=a style='overflow:auto;width:100px;height:100px;{outer}'>\
         <div style='width:100px;height:100px;{child}'>{content}</div></div>"
    ));
    let node = find(&p, "a");
    let s = p
        .out
        .scroll_boxes()
        .into_iter()
        .find(|s| s.node == node)
        .unwrap();
    (s.content.width, s.content.height)
}

#[test]
fn orthogonal_flow_with_inline_end_margin() {
    // css/css-overflow/orthogonal-flow-with-inline-end-margin.html
    let child = "writing-mode:horizontal-tb;margin-bottom:200px";
    assert_eq!(
        scroll_size("writing-mode:vertical-rl", child, ""),
        (100.0, 300.0)
    );
}

#[test]
fn vertical_lr_inline_end_uses_the_inner_line_length() {
    let outer = "writing-mode:vertical-lr;width:140px;padding-bottom:8px";
    let child = "writing-mode:horizontal-tb;height:90px;margin-bottom:50%";
    assert_eq!(scroll_size(outer, child, "Text"), (140.0, 148.0));
}

#[test]
fn vertical_rl_block_end_is_on_the_left() {
    let child = "writing-mode:horizontal-tb;margin-left:35px";
    assert_eq!(
        scroll_size("writing-mode:vertical-rl", child, ""),
        (135.0, 100.0)
    );
}

#[test]
fn horizontal_scroller_keeps_its_end_margins() {
    for mode in ["vertical-rl", "vertical-lr", "horizontal-tb"] {
        let child = format!("writing-mode:{mode};margin-right:40px;margin-bottom:25px");
        assert_eq!(scroll_size("", &child, ""), (140.0, 125.0), "{mode}");
    }
}

#[test]
fn turned_margins_and_visible_content_are_unioned() {
    let outer = "writing-mode:vertical-rl";
    let content = "<div style='height:160px'>Text</div>";
    for (margin, height) in [(0, 160.0), (-20, 160.0), (30, 160.0), (80, 180.0)] {
        let child = format!("writing-mode:horizontal-tb;margin-bottom:{margin}px");
        assert_eq!(
            scroll_size(outer, &child, content),
            (100.0, height),
            "{margin}"
        );
    }
}

#[test]
fn turned_scroller_only_counts_its_own_flow() {
    let outer = "writing-mode:vertical-rl";
    let child = "writing-mode:horizontal-tb";
    let nested = "<div style='height:100px;margin-bottom:200px'>Text</div>";
    assert_eq!(scroll_size(outer, child, nested), (100.0, 100.0));
    for margin in [0, -20] {
        let child = format!("{child};margin-bottom:{margin}px");
        assert_eq!(scroll_size(outer, &child, ""), (100.0, 100.0));
    }
}

// Both ports include padding and exclude borders. The list's border box
// is 128 square. In the outer block axis 32 + 128 + 32 - 140 = 52.
// In the list's main axis 3 * 80 - 100 = 140. With visible overflow
// only the actual card edge propagates (CSS Overflow 3 §2.2).
#[track_caller]
fn nested_lists(overflow: &str) {
    for (mode, list, dx, dy, visible) in [
        // Outer start padding + spacer + list start border and padding + cards.
        // Down: 9 + 32 + 2 + 7 + 240.
        ("horizontal-tb", "writing-mode:vertical-rl", 0, 140, (162, 290)),
        // Upward overflow is before the downward page's origin.
        ("horizontal-tb", "writing-mode:vertical-lr;direction:rtl", 0, -140, (162, 204)),
        // Right: 7 + 32 + 8 + 5 + 240.
        ("vertical-lr", "writing-mode:horizontal-tb", 140, 0, (292, 152)),
        // Left: 15 + 32 + 4 + 11 + 240.
        ("vertical-rl", "writing-mode:horizontal-tb;direction:rtl", -140, 0, (302, 152)),
        // Across a downward page: 7 + 8 + 5 + 240, no horizontal spacer.
        ("horizontal-tb", "writing-mode:vertical-lr;flex-direction:column", 140, 0, (260, 204)),
    ] {
        let case = format!("{mode} / {list} / {overflow}");
        let mut p = page(&format!(
            "<style>#outer{{writing-mode:{mode};overflow:auto;width:140px;height:140px;\
             padding:9px 15px 3px 7px;border:solid;border-width:1px 3px 5px 7px}}\
             .space{{width:32px;height:32px}}\
             #list{{display:flex;{list};overflow:{overflow};width:100px;height:100px;\
             padding:7px 11px 13px 5px;border:solid;border-width:2px 4px 6px 8px}}\
             #list>div{{writing-mode:horizontal-tb;direction:ltr;flex:none;width:80px;height:80px}}\
             </style><div id=outer><div class=space></div><div id=list>\
             <div>Berlin</div><div>東京</div><div id=last>حيفا</div></div><div class=space></div></div>"
        ));
        let outer = find(&p, "outer");
        let inner = find(&p, "list");
        let boxes = p.out.scroll_boxes();
        let a = boxes.iter().find(|s| s.node == outer).unwrap();
        let b = boxes.iter().find(|s| s.node == inner);
        let clipped = overflow != "visible";
        let down = mode == "horizontal-tb";
        let left = mode == "vertical-rl";
        let (w, h) = match (clipped, down) {
            (false, _) => visible,
            (true, true) => (162, 204),
            (true, false) => (214, 152),
        };
        let zero = Point::new(0.0, 0.0);
        let low = Point::new(if left { (162 - w) as f32 } else { 0.0 }, 0.0);
        let high = Point::new(low.x + (w - 162) as f32, (h - 152) as f32);
        assert_eq!((a.rect.width, a.rect.height), (162.0, 152.0), "{case}");
        assert_eq!((a.content.width, a.content.height), (w as f32, h as f32), "{case}");
        assert_eq!((a.offset, a.start), (zero, low), "{case}");
        assert_eq!(p.out.scroll_to(outer, Point::new(-999.0, -999.0)), low, "{case}");
        assert_eq!(p.out.scroll_to(outer, Point::new(999.0, 999.0)), high, "{case}");
        // Centre the list with six pixels to spare on either side.
        let mid = match mode {
            "vertical-rl" => Point::new(-26.0, 0.0),
            "vertical-lr" => Point::new(26.0, 0.0),
            _ => Point::new(0.0, 26.0),
        };
        assert_eq!(p.out.scroll_to(outer, mid), mid, "{case}");
        if !clipped {
            assert!(b.is_none(), "{case}");
            assert_eq!(p.out.scroll_to(inner, Point::new(dx as f32, dy as f32)), zero, "{case}");
            continue;
        }
        let b = b.unwrap();
        let user = overflow == "auto";
        assert_eq!((b.scroll_x, b.scroll_y), (user && dx != 0, user && dy != 0), "{case}");
        assert_eq!((b.rect.width, b.rect.height), (116.0, 120.0), "{case}");
        let end = Point::new(dx as f32, dy as f32);
        let start = Point::new(end.x.min(0.0), end.y.min(0.0));
        assert_eq!((b.offset, b.start), (zero, start), "{case}");
        assert_eq!(
            (b.content.width, b.content.height),
            (116.0 + end.x.abs(), 120.0 + end.y.abs()),
            "{case}"
        );
        let last = p.out.boxes_of(find(&p, "last"), &mut BoxIndex::default())[0];
        for sign in [-1.0, 1.0] {
            let request = 999.0 * sign * if dx < 0 || dy < 0 { -1.0 } else { 1.0 };
            let want = if sign < 0.0 { zero } else { end };
            assert_eq!(p.out.scroll_to(inner, Point::new(request, request)), want, "{case}");
            let now = p.out.scroll_boxes();
            assert_eq!(now.iter().find(|s| s.node == outer).unwrap().offset, mid, "{case}");
            assert_eq!(now.iter().find(|s| s.node == inner).unwrap().offset, want, "{case}");
        }
        let item = p.out.tree.b(last);
        let card = p.out.on_page(last, crate::Rect::new(0.0, 0.0, item.w, item.h), true);
        assert_eq!((card.width, card.height), (80.0, 80.0), "{case}");
        let x = card.x + mid.x - b.rect.x;
        let y = card.y + mid.y - b.rect.y;
        let right = b.rect.width - x - card.width;
        let bottom = b.rect.height - y - card.height;
        assert!(x.min(y).min(right).min(bottom) >= 0.0, "{case} {card:?}");
        match dx {
            -140 => assert_eq!(x, 5.0, "{case}"),
            140 => assert_eq!(right, 11.0, "{case}"),
            _ if dy < 0 => assert_eq!(y, 7.0, "{case}"),
            _ => assert_eq!(bottom, 13.0, "{case}"),
        }
    }
}

#[test]
fn nested_auto_lists_keep_their_own_scroll_range() {
    nested_lists("auto");
}

#[test]
fn nested_hidden_lists_scroll_only_by_script() {
    nested_lists("hidden");
}

#[test]
fn nested_visible_lists_extend_the_outer_range() {
    nested_lists("visible");
}

// CSSOM View: zero is the initial offset. The signed distance to the far
// edge determines both the scrollable size and the two clamped offsets.
#[track_caller]
fn check_range(css: &str, items: &str, dx: f32, dy: f32) -> Page {
    let mut p = page(&format!(
        "<style>#a{{overflow:auto;width:144px;height:120px;{css}}}\
         #a>div{{writing-mode:horizontal-tb;direction:ltr;flex:none}}</style>\
         <div id=a>{items}</div>"
    ));
    let id = find(&p, "a");
    let s = p
        .out
        .scroll_boxes()
        .into_iter()
        .find(|s| s.node == id)
        .unwrap();
    let low = Point::new(dx.min(0.0), dy.min(0.0));
    let high = Point::new(dx.max(0.0), dy.max(0.0));
    assert_eq!((s.rect.width, s.rect.height), (144.0, 120.0), "{css}");
    assert_eq!(s.offset, Point::new(0.0, 0.0), "{css}");
    assert_eq!(s.start, low, "{css} {s:?}");
    assert_eq!(
        (s.content.width, s.content.height),
        (144.0 + dx.abs(), 120.0 + dy.abs()),
        "{css} {s:?}"
    );
    assert_eq!((s.scroll_x, s.scroll_y), (dx != 0.0, dy != 0.0), "{css}");
    for (request, expected) in [(-1000.0, low), (1000.0, high), (0.0, Point::new(0.0, 0.0))] {
        let actual = p.out.scroll_to(id, Point::new(request, request));
        assert_eq!(actual, expected, "{css}");
    }
    p
}

#[track_caller]
fn check_flex_list(css: &str, height: u32, end: &str, dx: f32, dy: f32) {
    let item = format!("width:72px;height:{height}px");
    let items = format!(
        "<div style='{item}'>Berlin</div><div style='{item}'>東京</div>\
         <div id=last style='{item};margin-{end}:16px'>حيفا</div>"
    );
    let mut p = check_range(css, &items, dx, dy);
    let port = p.rect("a");
    let card = p.rect("last");
    let offset = p.out.scroll_to(find(&p, "a"), Point::new(dx, dy));
    let x = card.x - port.x - offset.x;
    let y = card.y - port.y - offset.y;
    let right = port.width - x - card.width;
    let bottom = port.height - y - card.height;
    assert!(x.min(y).min(right).min(bottom) >= 0.0, "{css}");
    let gap = match end {
        "left" => x,
        "right" => right,
        "top" => y,
        "bottom" => bottom,
        _ => unreachable!(),
    };
    assert_eq!(gap, 16.0, "{css}");
}

#[test]
fn vertical_blocks_with_horizontal_rtl_and_ltr_lists() {
    // Writing Modes: rl/lr selects block progression, rtl makes inline
    // start the bottom. Three 64px blocks plus 16px, 160px high plus 12px.
    for (mode, side, dx) in [("vertical-rl", "left", -64.0), ("vertical-lr", "right", 64.0)] {
        for (dir, end, dy) in [("rtl", "top", -52.0), ("ltr", "bottom", 52.0)] {
            let item = "width:64px;height:160px";
            let items = format!(
                "<div style='{item}'>Berlin</div><div style='{item}'>東京</div>\
                 <div style='{item};margin-{side}:16px;margin-{end}:12px'>حيفا</div>"
            );
            check_range(&format!("writing-mode:{mode};direction:{dir}"), &items, dx, dy);
        }
    }
}

#[test]
fn vertical_rows_reverse_the_inline_axis() {
    // Flexbox §5: row-reverse swaps main-start and main-end. In rtl
    // this restores downward flow. 3 * 56 + 16 - 120 = 64.
    for mode in ["vertical-rl", "vertical-lr"] {
        for (dir, row, end, dy) in [
            ("ltr", "row", "bottom", 64.0),
            ("rtl", "row", "top", -64.0),
            ("ltr", "row-reverse", "top", -64.0),
            ("rtl", "row-reverse", "bottom", 64.0),
        ] {
            let css = format!("writing-mode:{mode};direction:{dir};display:flex;flex-direction:{row}");
            check_flex_list(&css, 56, end, 0.0, dy);
        }
    }
}

#[test]
fn vertical_wrap_reverse_swaps_the_block_end() {
    // Flexbox §5.2: only one 80px item fits per 120px line. Reversing
    // line stacking changes the sign of 3 * 72 + 16 - 144 = 88.
    for (mode, wrap, end, dx) in [
        ("vertical-rl", "wrap", "left", -88.0),
        ("vertical-lr", "wrap", "right", 88.0),
        ("vertical-rl", "wrap-reverse", "right", 88.0),
        ("vertical-lr", "wrap-reverse", "left", -88.0),
    ] {
        let css = format!("writing-mode:{mode};direction:rtl;display:flex;\
                           flex-direction:row-reverse;flex-wrap:{wrap};align-content:flex-start");
        check_flex_list(&css, 80, end, dx, 0.0);
    }
}

#[test]
fn wrap_reverse_excludes_painted_overflow_before_the_first_line() {
    // In vertical-rl, wrap-reverse starts on the left. A protrusion
    // there must not add another 48px before the first item.
    let css = "writing-mode:vertical-rl;direction:rtl;display:flex;\
               flex-direction:row-reverse;flex-wrap:wrap-reverse";
    let items = "<div style='width:144px;height:120px;margin-right:16px'>\
                 <div style='position:relative;left:-48px;height:120px'>東京</div></div>";
    check_range(css, items, 16.0, 0.0);
}

#[test]
fn vertical_rtl_only_reaches_painted_overflow_above() {
    // CSS Overflow 3 §2.2: union visible descendant overflow with the
    // margin box, excluding overflow before the scroll origin (below).
    for mode in ["vertical-rl", "vertical-lr"] {
        for (top, dy) in [(-48, -48.0), (0, -16.0), (48, -16.0)] {
            let items = format!(
                "<div style='width:144px;height:120px;margin-top:16px'>\
                 <div style='position:relative;top:{top}px;height:120px'>東京</div></div>"
            );
            check_range(&format!("writing-mode:{mode};direction:rtl"), &items, 0.0, dy);
        }
    }
}

// Measure through the same two paths as the shell, in this order.
fn offset_sizes(css: &str, children: &str) -> [(f32, f32); 4] {
    ["visible", "auto", "hidden", "clip"].map(|overflow| {
        let p = page(&format!(
            "<div id=a style='width:200px;height:100px;border:1px solid;overflow:{overflow}'>\
             <div style='position:relative;left:500px;top:300px;width:0;height:0;\
             box-shadow:0 0 0 10px blue;{css}'>{children}</div></div>"
        ));
        let node = find(&p, "a");
        let size = match p.out.scroll_boxes().into_iter().find(|s| s.node == node) {
            Some(s) => s.content,
            None => p.out.overflow_size(node, &mut BoxIndex::default()).unwrap(),
        };
        (size.width, size.height)
    })
}

#[test]
fn empty_offset_box_casts_no_scrollable_shadow() {
    assert_eq!(offset_sizes("", ""), [(200.0, 100.0); 4]);
}

#[test]
fn empty_offset_clip_does_not_extend_its_parent() {
    let child = "<div style='width:30px;height:20px;background:red'></div>";
    assert_eq!(offset_sizes("overflow:hidden", child), [(200.0, 100.0); 4]);
}

#[test]
fn empty_offset_wrapper_passes_on_visible_overflow() {
    let child = "<div style='width:30px;height:20px;background:red'></div>";
    assert_eq!(offset_sizes("", child), [(530.0, 320.0); 4]);
}

#[test]
fn offset_border_boxes_with_extent_still_count() {
    for (css, expected) in [
        ("width:30px;height:20px", (530.0, 320.0)),
        ("border:2px solid", (504.0, 304.0)),
        ("width:30px", (530.0, 300.0)),
        ("height:20px", (500.0, 320.0)),
        ("width:30px;height:20px;top:0", (530.0, 100.0)),
        ("width:30px;height:20px;left:0", (200.0, 320.0)),
    ] {
        assert_eq!(offset_sizes(css, ""), [expected; 4], "{css}");
    }
}

#[test]
fn boxes_that_do_not_scroll_have_their_overflow() {
    let outer = "<style>#a{width:80px;height:80px;padding:1px 4px 8px 16px;border:solid;\
        border-width:1px 50px 40px 4px}</style>";
    let inner = "<div style='margin:-100px;width:300px;height:300px'></div>";
    assert_eq!(
        size(&format!("{outer}<div id=a>{inner}</div>")),
        (216.0, 201.0)
    );
    // The padding is after what is in the box itself only.
    let outer = "<style>#a{width:200px;height:40px;padding:0 40px 50px 0;border:1px solid}</style>";
    let large = "<div style='width:250px;height:150px'></div>";
    assert_eq!(
        size(&format!("{outer}<div id=a>{large}</div>")),
        (290.0, 200.0)
    );
    let deep = format!("{outer}<div id=a><div style='width:60px;height:30px'>{large}</div></div>");
    assert_eq!(size(&deep), (250.0, 150.0));
    // Nothing sticks out.
    let none =
        "<div id=a style='width:100px;border:2px solid'><div style='height:20px'></div></div>";
    assert_eq!(size(none), (100.0, 20.0));
    // Margins do not count there.
    let margin = "<div id=a style='width:100px;height:50px;display:flex'>\
        <div style='width:50px;margin-right:950px'></div></div>";
    assert_eq!(size(margin), (100.0, 50.0));
}

#[test]
fn what_scrolls_begins_at_either_end() {
    let p = page(
        "<div style='width:100px;height:50px;display:flex;overflow:auto'>\
         <div style='width:50px;margin-right:950px'></div></div>",
    );
    assert_eq!(p.out.scroll_boxes()[0].content.width, 950.0);
    let p = page(
        "<div style='box-sizing:border-box;display:flex;flex-direction:column-reverse;\
         overflow:auto;width:100px;height:206px;padding:100px 0'>\
         <div style='flex:none;height:38px'></div><div style='flex:none;height:38px'></div></div>",
    );
    let s = p.out.scroll_boxes()[0];
    assert_eq!((s.content.height, s.start.y), (276.0, -70.0));
    let p = page(
        "<div style='direction:rtl;width:100px;height:50px;overflow:auto'>\
         <div style='width:300px;height:10px'></div></div>",
    );
    let s = p.out.scroll_boxes()[0];
    assert_eq!((s.content.width, s.start.x), (300.0, -200.0));
}

/// Only `direction` says where a box is scrolled from, but with `unicode-bidi:
/// plaintext` every paragraph has its own side.
#[test]
fn paragraphs_with_a_direction_of_their_own() {
    let long = "\u{5D0}\u{5D1}\u{5D2}/%20/test/\u{5D0}\u{5D1}\u{5D2}";
    let style = "<style>*{margin:0} .s{width:60px;font:30px sans-serif;overflow-x:auto;white-space:nowrap;\
         unicode-bidi:plaintext}</style>";
    let room = |html: &str| {
        let p = page(&format!("{style}{html}"));
        let all = p.out.tree.boxes.iter().position(|b| b.kind == crate::boxes::Kind::Control);
        match all {
            Some(id) => p.out.field_room(id as u32).map_or((0.0, 0.0), |r| (r.left, r.right)),
            None => {
                let s = p.out.scroll_boxes()[0];
                (s.start.x, s.content.width - 60.0 + s.start.x)
            }
        }
    };
    for (tag, end) in [("div", "</div>"), ("textarea rows=1", "</textarea>")] {
        assert_eq!(room(&format!("<{tag} class=s>{long}{end}")), (0.0, 0.0), "{tag}");
        let (left, right) = room(&format!("<{tag} class=s style='direction:rtl'>{long}{end}"));
        assert!(left < -20.0 && right == 0.0, "{tag} {left} {right}");
    }
    for (css, wide) in [("", false), ("direction:rtl", true), ("direction:rtl;text-align:center", true)] {
        let (left, right) = room(&format!("<input class=s style='{css}' value='{long}'>"));
        assert_eq!((left < -20.0, right), (wide, 0.0), "{css}");
    }
    // Where the lines of a block begin, on the left or not.
    let sides = |css: &str| -> Vec<bool> {
        let text = "ab \u{5D0}<br>\u{5D0} ab<br>12<br>- \u{5D1}";
        let p = page(&format!("<div style='width:300px;{css}'>{text}</div>"));
        let frags = p.out.tree.frags.iter();
        let mut lines: Vec<(f32, f32)> = Vec::new();
        for f in frags.filter(|f| f.kind == crate::boxes::FragKind::Text && f.w > 0.0) {
            match lines.last_mut() {
                Some(l) if l.0 == f.y => l.1 = l.1.min(f.x),
                _ => lines.push((f.y, f.x)),
            }
        }
        lines.iter().map(|l| l.1 < 1.0).collect()
    };
    assert_eq!(sides(""), [true; 4]);
    assert_eq!(sides("direction:rtl"), [false; 4]);
    assert_eq!(sides("unicode-bidi:plaintext"), [true, false, true, false]);
    assert_eq!(sides("unicode-bidi:plaintext;direction:rtl"), [true, false, false, false]);
    assert_eq!(sides("unicode-bidi:plaintext;text-align:left"), [true; 4]);
}

/// The string at the end of a line stands as it is read there: in a line to
/// the left, its first character is the one on the right.
#[test]
fn the_string_for_the_rest_follows_the_line() {
    // Where the first and the last glyph of the string are, by what they are
    // when they stand alone.
    let glyphs = |html: &str| -> Vec<(u16, f32)> {
        let p = page(&format!("<style>div{{font:20px Helvetica;width:150px;unicode-bidi:plaintext}}</style>{html}"));
        let list = p.paint();
        let runs = list.text_runs().iter();
        runs.flat_map(|r| list.glyphs(r).iter().map(|g| (g.id, r.origin.x + g.x)).collect::<Vec<_>>()).collect()
    };
    let (plus, z) = (glyphs("<div>+</div>")[0].0, glyphs("<div>z</div>")[0].0);
    let at = |text: &str| {
        let all = glyphs(&format!("<div style='line-clamp:1 \"+ z\"'>{text}</div>"));
        let x = |id: u16| all.iter().find(|g| g.0 == id).map(|g| g.1).unwrap();
        (x(plus), x(z))
    };
    let (first, last) = at("ab ab ab ab ab ab ab ab ab ab ab ab");
    assert!(first < last, "{first} {last}");
    let (first, last) = at(&"\u{5D0}\u{5D1} ".repeat(12));
    assert!(first > last, "{first} {last}");
}

#[test]
fn clipping_without_scrolling_keeps_the_inline_block_baseline() {
    let p = page("<style>span{display:inline-block;height:50px}</style>
        <span id=a>x</span><span id=b style='overflow:clip'>x</span><span id=c style='overflow:hidden'>x</span>");
    assert_eq!(p.rect("a").y, p.rect("b").y);
    assert!(p.rect("c").y < p.rect("a").y);
}

#[test]
fn clipping_one_axis_keeps_the_flex_content_minimum() {
    for (overflow, width) in [("clip visible", 100.0), ("clip auto", 40.0)] {
        let p = page(&format!(
            "<div style='display:flex;width:40px'>
            <div id=a style='overflow:{overflow}'><div style='width:100px'></div></div></div>"
        ));
        assert_eq!(p.rect("a").width, width, "{overflow}");
    }
}
