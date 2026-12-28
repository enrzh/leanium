//! Tests of hit testing, scrolling and selections.

use lean_dom::NodeId;
use lean_paint::{Command, Point, Rect};
use lean_style::Cursor;

use crate::tests::{fonts, page, shadow_page, Page};
use crate::{HitResult, TextPosition, View};

const VIEW: Rect = Rect::new(0.0, 0.0, 800.0, 600.0);

fn find(p: &Page, id: &str) -> NodeId {
    let mut all = p.doc.descendants(p.doc.root());
    all.find(|n| p.doc.attr_by_name(*n, "id") == Some(id))
        .unwrap()
}

fn hit_in(p: &Page, view: Rect, x: f32, y: f32) -> Option<HitResult> {
    p.out.hit_test(&p.doc, &fonts(), view, Point::new(x, y))
}

fn hit(p: &Page, x: f32, y: f32) -> HitResult {
    hit_in(p, VIEW, x, y).unwrap()
}

fn id_at(p: &Page, x: f32, y: f32) -> String {
    let node = hit(p, x, y).node;
    p.doc.attr_by_name(node, "id").unwrap_or("").to_owned()
}

/// Rectangles filled with a color, as seen in a list.
fn fills(p: &Page, view: Rect, red: u8) -> Vec<Rect> {
    let list = p.out.display_list(&fonts(), view);
    let of = |c: &Command| match c {
        Command::FillRect(r, c) if c.r == red => Some(*r),
        _ => None,
    };
    list.commands().iter().filter_map(of).collect()
}

#[test]
fn crosses_shadow_boundaries() {
    let p = shadow_page(
        "<a id=link href=x style='display:block'><div id=host><template shadowrootmode=closed>
         <div id=box style='height:40px;overflow:auto'><p id=in style='margin:0;height:100px'>inside</p></div>
         <div id=low style='height:40px'><slot></slot></div></template><b id=light>slotted</b></div></a><p style='margin:0'>after",
    );
    let trees = |id: &str| {
        let host = find(&p, "host");
        let root = p.doc.shadow_root(host).unwrap();
        let mut all = p.doc.descendants(root).chain(p.doc.descendants(host));
        all.find(|n| p.doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    };
    // The innermost element, whatever tree it is in, and the link around it.
    for (y, id) in [(10.0, "in"), (45.0, "light"), (75.0, "low")] {
        let h = hit(&p, 5.0, y);
        assert_eq!(h.node, trees(id));
        assert_eq!(h.link_href_node, Some(find(&p, "link")), "{id}");
    }
    assert_eq!(hit(&p, 5.0, 10.0).scroll_node, Some(trees("box")));
    assert_eq!(hit(&p, 5.0, 45.0).scroll_node, None);
    let boxes: Vec<NodeId> = p.out.scroll_boxes().iter().map(|b| b.node).collect();
    assert_eq!(boxes, [trees("box")]);
    // From a shadow tree over a slotted child to the text behind the host.
    let from = hit(&p, 1.0, 10.0).text_offset.unwrap();
    let to = hit(&p, 30.0, 90.0).text_offset.unwrap();
    assert_eq!(p.doc.text(from.node), Some("inside"));
    let rects = p.out.selection_rects(&p.doc, &fonts(), from, to);
    let lines: Vec<f32> = rects.iter().map(|r| r.y).collect();
    assert_eq!(lines, [0.0, 40.0, 80.0]);
    assert_eq!(p.out.selection_rects(&p.doc, &fonts(), to, from), rects);
}

#[test]
fn finds_what_is_on_top() {
    let p = page(
        "<style>body{margin:0}div{position:absolute;width:100px;height:100px}</style>
         <div id=a style='left:0;top:0'></div>
         <div id=b style='left:50px;top:0;z-index:1'></div>
         <div id=c style='left:50px;top:50px'></div>
         <div id=d style='left:0;top:200px;pointer-events:none'></div>
         <div id=e style='left:0;top:300px;visibility:hidden'></div>
         <div id=f style='left:200px;top:0;transform:translate(100px,0) scale(.5)'></div>
         <div id=g style='left:400px;top:0;overflow:hidden'><p id=h style='height:500px'></div>",
    );
    assert_eq!(id_at(&p, 10.0, 10.0), "a");
    assert_eq!(id_at(&p, 60.0, 60.0), "b");
    assert_eq!(id_at(&p, 60.0, 120.0), "c");
    for y in [210.0, 310.0] {
        assert_eq!(hit(&p, 10.0, y).node, p.doc.document_element().unwrap());
    }
    // A quarter of the size, in the middle of where it was moved to.
    assert_eq!(id_at(&p, 350.0, 50.0), "f");
    assert_ne!(id_at(&p, 310.0, 50.0), "f");
    assert_ne!(id_at(&p, 250.0, 50.0), "f");
    assert_eq!(id_at(&p, 410.0, 50.0), "h");
    assert_ne!(id_at(&p, 410.0, 150.0), "h");
    assert!(hit_in(&p, VIEW, f32::NAN, 0.0).is_none());
}

#[test]
fn links_cursors_and_text() {
    let p = page(
        "<style>body{margin:0;font:16px monospace}</style>
         <p id=p style='margin:0'>  one   two <a id=l href=x>a <b id=b>link</b></a></p>
         <p id=q style='margin:0;cursor:move'>move</p><button id=c>ok</button>",
    );
    let b = p.out.node_rect(find(&p, "b")).unwrap();
    let h = hit(&p, b.x + 1.0, b.y + 5.0);
    assert_eq!(h.node, find(&p, "b"));
    assert_eq!(h.link_href_node, Some(find(&p, "l")));
    assert_eq!(h.cursor, Cursor::Pointer);
    assert_eq!(h.text_offset.unwrap().offset, 0);
    let w = b.width / 4.0;
    let h = hit(&p, b.x + 2.0 * w + 1.0, b.y + 5.0);
    assert_eq!(h.text_offset.unwrap().offset, 2);
    // Five characters into "one two", behind collapsed spaces.
    let h = hit(&p, 5.0 * w - 1.0, 8.0);
    assert_eq!(h.cursor, Cursor::Text);
    let at = h.text_offset.unwrap();
    assert_eq!(&p.doc.text(at.node).unwrap()[at.offset..], "wo ");
    assert_eq!(h.link_href_node, None);
    let h = hit(&p, 700.0, 8.0);
    assert_eq!((h.cursor, h.text_offset), (Cursor::Default, None));
    let q = p.out.node_rect(find(&p, "q")).unwrap();
    assert_eq!(hit(&p, 5.0, q.y + 5.0).cursor, Cursor::Move);
}

#[test]
fn elements_scroll() {
    let mut p = page(
        "<style>body{margin:0}</style>
         <div id=s style='width:100px;height:100px;overflow:auto;border:1px solid'>
         <p id=a style='margin:0;height:80px;background:#010000'></p>
         <p id=b style='margin:0;height:80px;background:#020000;position:relative'></p>
         <p id=c style='margin:0;height:80px'></p></div>
         <div id=n style='overflow:hidden;height:20px'><p>much<p>more</div>",
    );
    let all = p.out.scroll_boxes();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].node, find(&p, "s"));
    assert_eq!(all[0].rect, Rect::new(1.0, 1.0, 100.0, 100.0));
    assert_eq!(all[0].content.height, 240.0);
    assert!(all[0].scroll_y && !all[0].scroll_x);
    assert!(!all[1].scroll_y && all[1].content.height > 20.0);
    assert_eq!(id_at(&p, 50.0, 90.0), "b");
    assert_eq!(hit(&p, 50.0, 90.0).scroll_node, Some(find(&p, "s")));
    let s = find(&p, "s");
    let now = p.out.scroll_to(s, Point::new(9.0, 90.0));
    assert_eq!(now, Point::new(0.0, 90.0));
    assert!(fills(&p, VIEW, 1).is_empty());
    assert_eq!(fills(&p, VIEW, 2)[0].y, 1.0 + 80.0 - 90.0);
    assert_eq!(id_at(&p, 50.0, 60.0), "b");
    assert_eq!(id_at(&p, 50.0, 90.0), "c");
    let now = p.out.scroll_to(s, Point::new(0.0, 1e9));
    assert_eq!(now.y, 140.0);
    let a = find(&p, "a");
    assert_eq!(p.out.scroll_to(a, Point::new(0.0, 5.0)).y, 0.0);
}

#[test]
fn fixed_and_sticky_follow_the_window() {
    let mut p = page(
        "<style>body{margin:0}</style>
         <div style='height:300px'></div>
         <div style='height:500px'>
           <h2 style='position:sticky;top:10px;margin:0;height:50px;background:#010000'></h2>
         </div>
         <div style='position:fixed;top:5px;width:9px;height:9px;background:#020000'></div>
         <div id=s style='height:200px;overflow:scroll'><div style='height:400px'>
           <b style='position:sticky;bottom:0;top:0;display:block;height:20px;margin-top:30px;
             background:#030000'></b></div></div>
         <div style='height:3000px'></div>",
    );
    let top = |p: &Page, scroll: f32, red| {
        fills(p, Rect::new(0.0, scroll, 800.0, 600.0), red)
            .first()
            .map(|r| r.y)
    };
    assert_eq!(top(&p, 0.0, 1), Some(300.0));
    assert_eq!(top(&p, 100.0, 1), Some(200.0));
    assert_eq!(top(&p, 400.0, 1), Some(10.0));
    // At the end of its container it leaves with it.
    assert_eq!(top(&p, 780.0, 1), Some(-30.0));
    for y in [0.0, 1000.0] {
        assert_eq!(top(&p, y, 2), Some(5.0));
    }
    let view = Rect::new(0.0, 400.0, 800.0, 600.0);
    let node = hit_in(&p, view, 20.0, 15.0).unwrap().node;
    assert_eq!(p.doc.tag_name(node), Some("h2"));
    // In a box that scrolls itself.
    let s = find(&p, "s");
    assert_eq!(top(&p, 700.0, 3), Some(130.0));
    p.out.scroll_to(s, Point::new(0.0, 100.0));
    assert_eq!(top(&p, 700.0, 3), Some(100.0));
}

#[test]
fn sticky_boxes_follow_a_scroll_position_of_their_own() {
    let p = page(
        "<style>body{margin:0}</style>
         <div style='height:300px'></div>
         <div style='height:2000px'>
           <h2 style='position:sticky;top:10px;margin:0;height:50px;background:#010000'>
             <i style='position:absolute;top:90px;width:9px;height:9px;background:#030000'></i></h2>
         </div>
         <div style='position:fixed;top:5px;width:9px;height:9px;background:#020000'></div>
         <div style='height:3000px'></div>",
    );
    let view = |scroll, top, height, fixed| View {
        viewport: Rect::new(0.0, scroll, 800.0, 600.0),
        clip: Rect::new(0.0, top, 800.0, height),
        fixed,
    };
    let of = |v: View, red| {
        let list = p.out.display_view(&fonts(), &v);
        let all = list.commands().iter().filter_map(|c| match c {
            Command::FillRect(r, c) if c.r == red => Some(r.y + v.clip.y),
            _ => None,
        });
        let inside = |y: &f32| *y < v.clip.bottom() && *y + 50.0 >= v.clip.y;
        all.filter(inside).collect::<Vec<f32>>()
    };
    // Every tile knows where the window is.
    for y in [0.0, 256.0, 512.0, 768.0, 1024.0] {
        let hit = |at: f32| (at < y + 256.0 && at + 50.0 >= y).then_some(at);
        for (scroll, at) in [(0.0, 300.0), (400.0, 410.0), (1000.0, 1010.0)] {
            let got = of(view(scroll, y, 256.0, false), 1);
            assert_eq!(
                got.first().copied(),
                hit(at),
                "row {y}, scrolled to {scroll}"
            );
            assert!(of(view(scroll, y, 256.0, false), 2).is_empty());
        }
    }
    assert_eq!(of(view(1000.0, 768.0, 512.0, true), 2), [1005.0]);
    let boxes = |scroll| {
        p.out
            .sticky_boxes(&fonts(), Rect::new(0.0, scroll, 800.0, 600.0))
    };
    let (a, b) = (boxes(0.0)[0], boxes(1000.0)[0]);
    assert_eq!(boxes(0.0).len(), 1);
    assert_eq!((a.rect.y, a.rect.height), (300.0, 50.0));
    assert!(
        a.top <= 300.0 && (399.0..460.0).contains(&a.bottom),
        "{a:?}"
    );
    assert_eq!((b.rect.y, b.top - a.top), (1010.0, 710.0));
    assert_eq!(boxes(200.0), boxes(0.0));
}

#[test]
fn the_place_of_sticky_boxes_follows_from_the_scroll_position() {
    let p = page(
        "<style>body{margin:0}h2{position:sticky;margin:0;height:50px}</style>
         <div style='height:300px'></div>
         <div style='height:2000px;padding:7px 0 9px'>
           <h2 style='top:10px;margin:5px 0 6px'></h2>
           <div style='height:900px'></div>
           <h2 style='bottom:20px'></h2>
           <h2 style='top:5%'><div style='position:sticky;top:9px;height:9px'></div></h2>
         </div><div style='height:3000px'></div>",
    );
    let at = |scroll: f32, height: f32| {
        let port = Rect::new(0.0, scroll, 800.0, height);
        p.out.sticky_boxes(&fonts(), port)
    };
    let first = at(0.0, 600.0);
    assert_eq!(first.len(), 4);
    assert!(first[2].axes.is_some() && first[3].axes.is_none());
    assert!(at(0.0, 500.0)[0].axes.is_some() && at(0.0, 500.0)[2].axes.is_none());
    let y = first[0].axes.unwrap()[1];
    assert_eq!(
        (y.at, y.size, y.start, y.end),
        (312.0, 50.0, Some(10.0), None)
    );
    assert_eq!((y.hold, y.range()), ((312.0, 2301.0), (0.0, 1939.0)));
    for scroll in (0..5000).step_by(37) {
        let scroll = scroll as f32;
        for (a, b) in first.iter().zip(at(scroll, 600.0)) {
            assert_eq!(a.axes, b.axes);
            let Some([x, y]) = a.axes else { continue };
            let by = y.offset((scroll, scroll + 600.0));
            assert_eq!((x.at, y.at + by), (b.rect.x, b.rect.y));
            assert!(y.range().0 <= by && by <= y.range().1);
        }
    }
}

#[test]
fn a_picture_of_the_page_shows_sticky_boxes_unscrolled() {
    let p = page(
        "<style>body{margin:0}</style>
         <div style='height:2000px'><div style='height:1500px'></div>
           <p style='position:sticky;bottom:20px;margin:0;height:50px;background:#010000'></p></div>
         <p style='position:sticky;bottom:20px;margin:0;height:50px;background:#020000'></p>",
    );
    let size = p.out.content_size();
    let all = Rect::new(0.0, 0.0, size.width, size.height);
    // The first may only go up to the start of its container.
    assert_eq!(fills(&p, all, 1)[0].y, 600.0 - 70.0);
    assert_eq!(fills(&p, VIEW, 1), fills(&p, all, 1));
    assert_eq!(fills(&p, VIEW, 2), fills(&p, all, 2));
}

/// What scripts are told is where things are painted.
#[test]
fn sticky_boxes_can_be_measured() {
    let css = "<style>body{margin:0;height:3000px}#s{overflow:auto;height:100px;width:300px}
        #o,#i,#x{position:sticky;top:0} #x{background:#010000;height:9px;width:50px}
        .f{height:60px}</style>";
    let tall = "<div style='height:900px'></div>";
    let inner = format!("<div class=f></div><div id=x></div>{tall}");
    let pages = [
        // By the window, and by a box that scrolls.
        inner.clone(),
        format!("<div id=s>{inner}</div>"),
        format!("<div id=s><section>{inner}</section>{tall}</div>"),
        // One in another: it only moves by what is missing.
        format!(
            "<div id=s><div class=f></div><div id=o><div class=f></div>{inner}</div>{tall}</div>"
        ),
        format!("<div id=o style='height:500px'>{inner}</div>{tall}"),
        // A box that scrolls and sticks.
        format!("<div class=f></div><div id=o><div id=s>{inner}</div></div>{tall}"),
        // Turned, fixed, and from below.
        format!(
            "<div style='transform:scale(2);transform-origin:0 0'><div id=s>{inner}</div></div>"
        ),
        format!("<div style='position:fixed;top:20px'><div id=s>{inner}</div></div>"),
        format!("<div id=s>{tall}<div id=x style='top:auto;bottom:5px'></div></div>"),
        // Nothing to stick to inside of a transform.
        format!("<div style='transform:translateY(9px)'>{inner}</div>"),
    ];
    for html in pages {
        let mut p = page(&format!("{css}{html}"));
        for (scroll, inside) in [
            (0.0, 0.0),
            (0.0, 75.0),
            (90.0, 0.0),
            (90.0, 130.0),
            (700.0, 700.0),
        ] {
            let s = p
                .doc
                .descendants(p.doc.root())
                .find(|n| p.doc.attr_by_name(*n, "id") == Some("s"));
            let by = match s {
                Some(s) => p.out.scroll_to(s, Point::new(0.0, inside)).y,
                None => 0.0,
            };
            let x = find(&p, "x");
            let window = Rect::new(0.0, scroll, 800.0, 600.0);
            // All that is painted, wherever it is in the window.
            let view = View {
                viewport: window,
                clip: Rect::new(0.0, 0.0, 800.0, 6000.0),
                fixed: true,
            };
            let list = p.out.display_view(&fonts(), &view);
            let turn = if html.contains("scale(2)") { 2.0 } else { 1.0 };
            let painted = list.commands().iter().find_map(|c| match c {
                Command::FillRect(r, c) if c.r == 1 => Some(r.y),
                _ => None,
            });
            let index = &mut Default::default();
            let r = p.out.node_rect(x).unwrap();
            let seen = p.out.transformed(x, r, index).y - by * turn;
            let seen = seen + p.out.stuck(&fonts(), x, window, index).y;
            let fixed = html.contains("fixed");
            let seen = seen + if fixed { scroll } else { 0.0 };
            // Not if it is scrolled out of sight.
            let Some(y) = painted else { continue };
            let y = match html.contains("translateY") {
                true => y + 9.0,
                false => y * turn,
            };
            assert!(
                (y - seen).abs() < 0.01,
                "{y} {seen} at {scroll}, {inside}: {html}"
            );
        }
    }
    // The inner one follows from the outer one, which is moved by 70.
    let html = "<div id=s><div class=f></div><div id=o style='height:500px'><div class=f></div>
        <div id=x></div></div><div style='height:900px'></div></div>";
    let mut p = page(&format!("{css}{html}"));
    p.out.scroll_to(find(&p, "s"), Point::new(0.0, 130.0));
    let at = |id| {
        p.out
            .stuck(&fonts(), find(&p, id), VIEW, &mut Default::default())
            .y
    };
    assert_eq!((at("o"), at("x")), (70.0, 70.0));
}

/// The numbers are those of Chrome 158.
#[test]
fn sticky_boxes_in_boxes_that_scroll() {
    let css = "<style>body{margin:0}#s{overflow:auto;height:100px;width:200px;padding:7px;border:2px solid}
        .f{height:60px}.t{height:900px}#o,#x{position:sticky;top:0}#x{height:9px}</style>";
    let at = [0.0, 70.0, 130.0, 400.0, 2000.0];
    for (inside, want) in [
        ("<div class=f></div><div id=x></div><div class=t></div>", [69, 9, 9, 9, 9]),
        ("<div class=f></div><div id=o style='height:500px'><div class=f></div><div id=x></div></div>
          <div class=t></div>", [129, 69, 69, 69, 9]),
        ("<section><div class=f></div><div id=x></div><div class=t></div></section>", [69, 9, 9, 9, 9]),
        ("<div class=t></div><div id=x style='top:auto;bottom:0'></div>", [100; 5]),
        ("<div id=x style='height:120px'></div><div class=t></div>", [9, 9, 9, 9, -11]),
    ] {
        let mut p = page(&format!("{css}<div id=s>{inside}</div>"));
        let x = find(&p, "x");
        let got = at.map(|to| {
            let s = find(&p, "s");
            let by = p.out.scroll_to(s, Point::new(0.0, to)).y;
            let stuck = p.out.stuck(&fonts(), x, VIEW, &mut Default::default()).y;
            (p.out.node_rect(x).unwrap().y - by + stuck).round() as i32
        });
        assert_eq!(got, want, "{inside}");
    }
}

#[test]
fn table_heads_stick() {
    let rows = "<tr><td>x".repeat(100);
    let p = page(&format!(
        "<style>body{{margin:0}}th{{position:sticky;top:0;background:#010000;height:30px}}</style>
         <table><tr><th>head{rows}</table>"
    ));
    let view = Rect::new(0.0, 700.0, 800.0, 600.0);
    assert_eq!(fills(&p, view, 1)[0].y, 0.0);
}

#[test]
fn sticky_header_stops_before_bottom_caption() {
    let p = page(
        "<style>table{border-spacing:0}th,td{padding:0}
        th{position:sticky;top:0;background:#010000;height:30px}</style>
        <table><caption style='caption-side:bottom;height:80px'></caption>
        <tr><th>head<tr><td style='height:100px'></table><div style='height:900px'></div>",
    );
    let view = Rect::new(0.0, 115.0, 800.0, 600.0);
    assert_eq!(fills(&p, view, 1)[0].y, -15.0);
}

#[test]
fn selections_have_rectangles() {
    let p = page(
        "<style>body{margin:0;font:16px monospace}p{margin:0}</style>
         <p id=a>first line</p><p id=n style='user-select:none'>not this</p><p id=b>last  one</p>",
    );
    let text = |id| p.doc.children(find(&p, id)).next().unwrap();
    let place = |id, offset| TextPosition {
        node: text(id),
        offset,
    };
    let rects = |a, b| p.out.selection_rects(&p.doc, &fonts(), a, b);
    let one = rects(place("a", 0), place("a", 10));
    let w = one[0].width / 10.0;
    assert_eq!((one.len(), one[0].x, one[0].y), (1, 0.0, 0.0));
    let two = rects(place("a", 6), place("b", 6));
    assert_eq!(two, rects(place("b", 6), place("a", 6)));
    assert_eq!(two.len(), 2, "{two:?}");
    assert!((two[0].x - 6.0 * w).abs() < 0.1 && (two[0].width - 4.0 * w).abs() < 0.1);
    assert!(two[1].x == 0.0 && (two[1].width - 5.0 * w).abs() < 0.1);
    assert!(rects(place("a", 3), place("a", 3)).is_empty());
}

#[test]
fn first_letters_are_part_of_their_text() {
    let p = page(
        "<style>p{margin:0;font-size:20px} p::first-letter{font-size:60px;color:red}</style>
         <p id=p>  \"Once upon</p>",
    );
    let text = p.doc.first_child(find(&p, "p")).unwrap();
    let at = |offset| TextPosition { node: text, offset };
    let place = |x| hit(&p, x, 20.0).text_offset.map(|t| (t.node, t.offset));
    assert_eq!(place(1.0), Some((text, 2)));
    let all = p.out.selection_rects(&p.doc, &fonts(), at(0), at(12));
    assert_eq!(all.len(), 2, "{all:?}");
    let letter = p.out.selection_rects(&p.doc, &fonts(), at(0), at(4));
    assert_eq!(letter[..], all[..1]);
    let rest = p.out.selection_rects(&p.doc, &fonts(), at(4), at(12));
    assert_eq!(rest[..], all[1..]);
    // The second character after the big ones.
    let second = p.out.selection_rects(&p.doc, &fonts(), at(4), at(5))[0];
    let x = second.x + second.width * 0.9;
    assert_eq!(place(x), Some((text, 5)));
}

#[test]
fn items_are_painted_in_their_order() {
    let both = |a: &str, b: &str| {
        let p = page(&format!(
            "<body style='margin:0;display:flex'>
             <a id=a style='width:50px;height:50px;order:2;background:#010101;margin-left:-20px;{a}'></a>
             <a id=b style='width:50px;height:50px;order:1;background:#020202;{b}'></a>"
        ));
        id_at(&p, 40.0, 20.0)
    };
    assert_eq!(both("", ""), "a");
    assert_eq!(both("position:relative", "position:relative"), "a");
    assert_eq!(both("position:relative", "z-index:1"), "b");
    assert_eq!(both("", "position:relative"), "b");
}

#[test]
fn one_direction_can_be_clipped_alone() {
    let p = page(
        "<style>body{margin:0}.o{width:100px;height:100px;border-radius:20px}
         .o div{width:200px;height:200px;background:#010000}</style>
         <div class=o style='overflow-y:clip'><div id=a></div></div>
         <div class=o style='overflow-x:clip'><div id=b></div></div>
         <div class=o style='margin-top:500px;overflow-x:clip'><div></div></div>",
    );
    assert_eq!(id_at(&p, 150.0, 50.0), "a");
    assert_ne!(id_at(&p, 50.0, 250.0), "a");
    assert_eq!(id_at(&p, 50.0, 250.0), "b");
    assert_ne!(id_at(&p, 150.0, 250.0), "b");
    // What is only seen because of that is painted as well.
    assert_eq!(fills(&p, Rect::new(120.0, 0.0, 50.0, 50.0), 1).len(), 1);
    // And it can be scrolled to.
    assert_eq!(p.out.content.height, 900.0);
}

#[test]
fn round_corners_are_not_hit() {
    let p = page(
        "<style>body{margin:0}.o{width:100px;height:100px;border-radius:50%}</style><div id=w>
         <div class=o style='overflow:hidden'><div id=a style='height:100px'></div></div>
         <div class=o id=b></div><div class=o><div id=c style='height:100px'></div></div>
         <div class=o id=d style='box-sizing:border-box;border:20px solid;border-radius:0 40px 0 0;overflow:hidden'><p id=e>x</p></div></div>",
    );
    for (x, y, want) in [
        (27.0, 95.0, "w"),
        (32.0, 90.0, "a"),
        (50.0, 1.0, "a"),
        (5.0, 105.0, "w"),
        (50.0, 101.0, "b"),
        // What is in it is only cut off by `overflow`.
        (5.0, 205.0, "c"),
        (1.0, 301.0, "d"),
        (98.0, 302.0, "w"),
        (90.0, 315.0, "d"),
    ] {
        assert_eq!(id_at(&p, x, y), want, "{x} {y}");
    }
}

#[test]
fn the_room_beside_a_block_belongs_to_the_link_around_it() {
    let p = page(
        "<style>body{margin:0}</style><div id=o style='padding:0 9px;width:200px'><a id=a href=x>\
         <div id=x style='width:50px;height:20px;margin:30px'></div></a>\
         <div id=y style='width:50px;height:20px'></div></div>\
         <div id=s><a id=b href=y><p id=z style='position:relative;z-index:-1;margin:0;height:20px'></p></a></div>",
    );
    for (x, y, want) in [
        (50.0, 40.0, "x"),
        (150.0, 40.0, "a"),
        (12.0, 40.0, "a"),
        (4.0, 40.0, "o"),
        (150.0, 90.0, "o"),
        (150.0, 110.0, "b"),
    ] {
        assert_eq!(id_at(&p, x, y), want, "{x} {y}");
    }
    assert!(hit(&p, 150.0, 40.0).link_href_node.is_some());
}

/// All places of `what` in the text that a page shows.
fn places(p: &Page, what: &str) -> Vec<(TextPosition, TextPosition)> {
    let mut out = Vec::new();
    for n in p.doc.descendants(p.doc.root()) {
        let hidden = p.doc.parent(n).and_then(|e| p.doc.tag_name(e)) == Some("style");
        let text = p.doc.text(n).filter(|_| !hidden).unwrap_or("");
        for (at, _) in text.match_indices(what) {
            let to = |offset| TextPosition { node: n, offset };
            out.push((to(at), to(at + what.len())));
        }
    }
    out
}

#[test]
fn many_pieces_of_text_have_rectangles_at_once() {
    let p = page(
        "<style>body{margin:0;font:16px/20px sans-serif}</style>\
         <p style='width:90px'>one  two one two\n one <b>two</b> one</p>\
         <div dir=rtl>one &#1488;&#1489;one two</div><pre>one\n\none two</pre>\
         <table><tr><td>one<td>two one</table><div style='height:30px;overflow:auto'>one<br>one<br>one</div>\
         <div style='writing-mode:vertical-rl'>one two one</div>",
    );
    for what in ["one", "two", "o", "one two"] {
        let all = places(&p, what);
        assert!(!all.is_empty(), "{what}");
        let got = p.out.text_rects(&p.doc, &fonts(), &all, None);
        for ((from, to), got) in all.iter().zip(&got) {
            let want = p.out.selection_rects(&p.doc, &fonts(), *from, *to);
            assert_eq!(*got, want, "{what} at {from:?}");
        }
    }
    // From one node to another, over others, and with others inside.
    let all = places(&p, "o");
    let mut long = Vec::new();
    for i in (0..all.len() - 9).step_by(3) {
        long.push((all[i].0, all[i + 9].1));
    }
    let got = p.out.text_rects(&p.doc, &fonts(), &long, None);
    for ((from, to), got) in long.iter().zip(&got) {
        assert_eq!(
            *got,
            p.out.selection_rects(&p.doc, &fonts(), *from, *to),
            "{from:?} {to:?}"
        );
    }
    // Backwards, only the start is shown, and nothing panics.
    let back = [(all[9].0, all[0].1), (all[0].1, all[0].0)];
    assert_eq!(p.out.text_rects(&p.doc, &fonts(), &back, None).len(), 2);
}

/// The marks of a search are there at once.
#[test]
fn ten_thousand_matches_on_a_long_page() {
    let mut html = String::from("<style>body{margin:0;font:16px/20px sans-serif}</style>");
    for i in 0..5_000 {
        html.push_str(&format!("<p>word {i} and <b>another</b> word</p>"));
    }
    let p = page(&html);
    let all = places(&p, "word");
    assert_eq!(all.len(), 10_000);
    let start = std::time::Instant::now();
    let rects = p.out.text_rects(&p.doc, &fonts(), &all, None);
    let whole = start.elapsed();
    assert!(rects.iter().all(|r| r.len() == 1));
    let middle = rects[5_000][0];
    let seen = Rect::new(0.0, middle.y, 800.0, 600.0);
    let start = std::time::Instant::now();
    let near = p.out.text_rects(&p.doc, &fonts(), &all, Some(seen));
    println!("all {whole:?}, near {:?}", start.elapsed());
    for (all, near) in rects.iter().zip(&near) {
        let there = all[0].bottom() >= seen.y && all[0].y <= seen.bottom();
        assert_eq!(near.len(), usize::from(there));
    }
    // One at a time takes minutes for these.
    assert!(whole.as_secs() < 20, "{whole:?}");
}

#[test]
fn selections_in_text_to_the_left() {
    let p = page("<div dir=rtl id=a>&#1488;&#1489;&#1490;&#1491;</div>");
    let node = p.doc.children(find(&p, "a")).next().unwrap();
    let of = |a, b| {
        let to = |offset| TextPosition { node, offset };
        let all = p.out.selection_rects(&p.doc, &fonts(), to(a), to(b));
        assert_eq!(all.len(), 1);
        (all[0].x, all[0].right())
    };
    let (whole, first, last) = (of(0, 8), of(0, 2), of(2, 8));
    assert_eq!(whole.1, 800.0);
    assert_eq!((first.1, last.0), (800.0, whole.0));
    assert!((first.0 - last.1).abs() < 0.01 && first.0 < 799.0);
}

/// The box of a text is the one around all of its letters.
#[test]
fn every_text_has_a_box() {
    let p = page(
        "<style>body{margin:0;font:16px/20px sans-serif}</style>\
         <p style='width:90px'>one two one two <b>two</b> one</p><div dir=rtl>one &#1488;&#1489;</div>\
         <table><tr><td>one<td>two one</table><div style='height:30px;overflow:auto'>one<br>two</div>\
         <div style='writing-mode:vertical-rl'>one two one</div><p style='display:none'>gone</p>",
    );
    let boxes = p.out.text_boxes();
    let mut texts = 0;
    for n in p.doc.descendants(p.doc.root()) {
        let Some(text) = p.doc.text(n).filter(|_| p.doc.is_text(n)) else {
            continue;
        };
        let to = |offset| TextPosition { node: n, offset };
        let want = p.out.selection_rects(&p.doc, &fonts(), to(0), to(text.len()));
        let Some(got) = boxes.get(&(n.index() as u32)) else {
            assert!(want.iter().all(|r| r.width < 0.5), "{text:?}: {want:?}");
            continue;
        };
        texts += 1;
        let around = |of: fn(&Rect) -> f32, pick: fn(f32, f32) -> f32| want.iter().map(of).reduce(pick).unwrap();
        let edges = [
            (got.x, around(|r| r.x, f32::min)),
            (got.y, around(|r| r.y, f32::min)),
            (got.right(), around(|r| r.right(), f32::max)),
            (got.bottom(), around(|r| r.bottom(), f32::max)),
        ];
        // A space at the end of a line may count or not.
        assert!(edges.iter().all(|(a, b)| (a - b).abs() < 6.0), "{text:?}: {got:?}, {want:?}");
    }
    assert!(texts >= 9, "{texts}");
}
