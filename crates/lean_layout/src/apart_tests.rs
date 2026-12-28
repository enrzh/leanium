//! Elements that are recorded apart and that move without layout.

use lean_dom::NodeId;
use lean_paint::{
    render, render_region, Affine, Color, DeviceRect, DisplayList, ImageStore, NestedList, Point,
    RasterAssets, Rect,
};
use lean_style::{AnimatedPart, StyleChange};

use crate::apart::{Apart, Moving, Stays};
use crate::random::{random_html, smallest, Live, Random, EFFECTS, PROPS};
use crate::tests::fonts;
use crate::{LayoutResult, View};

const SHEET: &str = "<style>body{background:#fed} div{background:#fc8} p{background:#8cf8} \
    td{background:#cfc} ul{background:#fff8;position:relative;overflow:hidden} \
    span{background:#f0f4;position:relative;z-index:1} b{position:absolute;z-index:2} \
    .m{will-change:transform} .m::before{content:'x';display:block;opacity:.6;background:#0a0} \
    .m::after{content:'y';float:right;rotate:20deg;background:#a00}</style>";

fn view(x: f32, y: f32) -> View {
    let all = Rect::new(x, y, 400.0, 300.0);
    View {
        viewport: all,
        clip: all,
        fixed: true,
    }
}

fn pixels(list: &DisplayList) -> Vec<u8> {
    let images = ImageStore::new(1024);
    let all = render(list, &images, &fonts(), 400, 300, 1.0, Color::WHITE);
    all.unwrap().data().to_vec()
}

/// The page in rows without what moves, which is drawn on top. Each row is recorded and painted by itself, as a window does it: what
/// is in the next one is no backdrop for it.
fn rows(live: &Live, v: &View, moving: &[Moving], height: u32) -> Vec<u8> {
    let images = ImageStore::new(1024);
    let gone: Vec<Apart> = moving
        .iter()
        .map(|m| Apart {
            node: m.node,
            part: m.part,
            sticky: false,
            reach: Rect::new(0.0, 0.0, 0.0, 0.0),
        })
        .collect();
    let mut out = Vec::new();
    for y in (0..300).step_by(height as usize) {
        let clip = Rect::new(v.clip.x, v.clip.y + y as f32, 400.0, height as f32);
        let list = live
            .page
            .display_without(&fonts(), &View { clip, ..*v }, &gone);
        let mut row = DisplayList::new();
        row.nested_list(NestedList {
            assets: RasterAssets::new(&list, &fonts(), &images),
            list: list.into(),
            clip: Rect::new(-1e6, -1e6, 2e6, 2e6),
            origin: Point::new(0.0, y as f32),
        });
        draw_moving(&mut row, moving.to_vec(), v);
        let region = DeviceRect {
            x: 0,
            y,
            width: 400,
            height: height.min(300 - y as u32),
        };
        let row = render_region(&row, &images, &fonts(), 1.0, Color::WHITE, region);
        out.extend_from_slice(row.unwrap().data());
    }
    out
}

/// Puts the parts together as whoever shows them does.
fn together(page: DisplayList, moving: Vec<Moving>, view: &View) -> DisplayList {
    let images = ImageStore::new(1024);
    let nested = NestedList {
        assets: RasterAssets::new(&page, &fonts(), &images),
        list: page.into(),
        clip: Rect::new(-1e6, -1e6, 2e6, 2e6),
        origin: Point::new(0.0, 0.0),
    };
    let mut out = DisplayList::new();
    out.nested_list(nested);
    draw_moving(&mut out, moving, view);
    out
}

fn draw_moving(out: &mut DisplayList, moving: Vec<Moving>, view: &View) {
    let images = ImageStore::new(1024);
    let by = Point::new(view.clip.x, view.clip.y);
    for m in moving {
        let to = m.offset(view.viewport);
        if let Some(c) = m.clip {
            out.push_clip_rect(Rect::new(c.x - by.x, c.y - by.y, c.width, c.height));
        }
        out.push_opacity(m.opacity);
        out.push_transform(Affine::translate(to.x - by.x, to.y - by.y).concat(&m.matrix));
        out.nested_list(NestedList {
            assets: RasterAssets::new(&m.list, &fonts(), &images),
            list: m.list.into(),
            clip: Rect::new(-1e6, -1e6, 2e6, 2e6),
            origin: Point::new(0.0, 0.0),
        });
        out.pop_transform();
        out.pop_layer();
        if m.clip.is_some() {
            out.pop_clip();
        }
    }
}

/// A picture of the whole page, whose list begins at the corner of `by`.
fn whole(page: DisplayList, by: Point) -> DisplayList {
    let images = ImageStore::new(1024);
    let mut out = DisplayList::new();
    out.push_transform(Affine::translate(-by.x, -by.y));
    out.nested_list(NestedList {
        assets: RasterAssets::new(&page, &fonts(), &images),
        list: page.into(),
        clip: Rect::new(-1e6, -1e6, 2e6, 2e6),
        origin: Point::new(0.0, 0.0),
    });
    out.pop_transform();
    out
}

/// How many pixels are clearly different from those of every one of `all`.
fn differ_from_all(all: &[Vec<u8>], b: &[u8]) -> usize {
    let near = |a: &[u8], i: usize| {
        let (a, b) = (&a[i..i + 4], &b[i..i + 4]);
        a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 3)
    };
    let pixels = (0..b.len()).step_by(4);
    pixels.filter(|i| !all.iter().any(|a| near(a, *i))).count()
}

fn differ(a: &[u8], b: &[u8]) -> usize {
    differ_from_all(&[a.to_vec()], b)
}

fn node(live: &Live, id: &str) -> NodeId {
    let doc = &live.doc;
    let mut all = doc.descendants(doc.root());
    all.find(|n| doc.attr_by_name(*n, "id") == Some(id))
        .unwrap()
}

fn element(live: &Live, id: &str) -> Apart {
    Apart {
        node: node(live, id),
        part: AnimatedPart::Element,
        sticky: false,
        reach: Rect::new(0.0, 0.0, 0.0, 0.0),
    }
}

/// Which of the elements are recorded apart.
fn apart(html: &str, ids: &[&str]) -> Vec<bool> {
    let live = Live::new(&format!("<!DOCTYPE html><style>body{{margin:0}} div{{height:50px}} .m{{will-change:transform;background:red}}</style>{html}"));
    let all: Vec<Apart> = ids.iter().map(|id| element(&live, id)).collect();
    let view = view(0.0, 0.0);
    let (page, moving) = live.page.display_apart(&fonts(), &view, &all);
    let found = all.iter().map(|a| moving.iter().any(|m| m.node == a.node));
    let found = found.collect();
    let whole = pixels(&live.page.display_view(&fonts(), &view));
    let parts = pixels(&together(page, moving, &view));
    assert_eq!(differ(&whole, &parts), 0, "{html}");
    found
}

#[test]
fn what_can_be_apart() {
    let one = |html: &str| apart(html, &["a"])[0];
    assert!(one("<div class=m id=a>x</div><div>below</div>"));
    assert!(one(
        "<div class=m id=a style='backface-visibility:hidden;transform:translateX(2px)'>x</div>"
    ));
    assert!(!one(
        "<div class=m id=a style='backface-visibility:hidden;transform:rotateY(30deg)'>x</div>"
    ));
    assert!(!one(
        "<div class=m id=a style='transform-style:preserve-3d'>x</div>"
    ));
    assert!(one(
        "<div class=m id=a style='rotate:9deg;opacity:.3'>x</div>"
    ));
    // Something is painted over it, or not.
    let over = "<div style='position:relative;margin-top:-30px;background:blue'></div>";
    assert!(!one(&format!("<div class=m id=a>x</div>{over}")));
    assert!(one(&format!(
        "<div style='height:200px'><div class=m id=a>x</div></div>{over}"
    )));
    // What is around it.
    for (style, can) in [
        ("overflow:hidden", true),
        ("overflow:hidden;border-radius:9px", false),
        ("opacity:.5", false),
        ("transform:scale(.5)", false),
        ("filter:blur(1px)", false),
        ("mix-blend-mode:multiply", false),
        ("clip-path:circle(20px)", false),
        ("position:relative;z-index:1", true),
    ] {
        let html = format!("<div style='{style}'><div class=m id=a>x</div></div>");
        assert_eq!(one(&html), can, "{style}");
    }
    // What it is itself, and what is in it.
    assert!(!one(
        "<div class=m id=a style='backdrop-filter:blur(2px)'></div>"
    ));
    assert!(!one(
        "<div class=m id=a style='mix-blend-mode:multiply'></div>"
    ));
    assert!(!one(
        "<div class=m id=a><div style='backdrop-filter:blur(2px)'></div></div>"
    ));
    assert!(one(
        "<div class=m id=a><div style='mix-blend-mode:multiply;background:red'></div></div>"
    ));
    // A backdrop that is painted later sees more than its box.
    let glass = "<div style='position:absolute;top:60px;width:100%;backdrop-filter:blur(9px)'>";
    assert!(!one(&format!("<div class=m id=a>x</div>{glass}")));
    // The outer one wins.
    let html = "<div class=m id=a><div class=m id=b>x</div></div>";
    assert_eq!(apart(html, &["a", "b"]), [true, false]);
    assert_eq!(apart(html, &["b"]), [true]);
    // One that stays covers those before it, but not those after it.
    let html = "<div class=m id=a></div><div class=m id=b style='margin-top:-20px;\
                backdrop-filter:blur(1px)'></div><div class=m id=c style='margin-top:-20px'></div>";
    assert_eq!(apart(html, &["a", "b", "c"]), [false, false, true]);
}

/// What is small and over something that moves leaves the page as well.
#[test]
fn small_things_make_way() {
    let lifted = |html: &str| {
        let live = Live::new(&format!("<!DOCTYPE html><style>body{{margin:0}} div{{height:50px}} .m{{will-change:transform;background:red;position:relative}} .m::after,.o{{position:absolute}} .m::after{{content:'';left:9px;top:9px;width:12px;height:12px;background:blue}} .o{{margin:0;left:20px;top:10px;width:30px;height:30px;background:lime}}</style>{html}"));
        let all = [element(&live, "a")];
        let v = view(0.0, 0.0);
        let split = live.page.split_lifting(&fonts(), &v, &all);
        let whole = pixels(&live.page.display_view(&fonts(), &v));
        let count = split.moving.len();
        assert_eq!(differ(&whole, &rows(&live, &v, &split.moving, 40)), 0, "{html}");
        assert_eq!(differ(&whole, &pixels(&together(split.page, split.moving, &v))), 0, "{html}");
        count
    };
    let m = "<div class=m id=a>x</div>";
    assert_eq!(lifted(m), 1);
    assert_eq!(lifted(&format!("{m}<p class=o>over</p>")), 2);
    // What is over that goes along, in its order.
    assert_eq!(lifted(&format!("{m}<p class=o>over</p><p class=o style='left:40px;background:#00f8'>it</p>")), 3);
    // Not so what is large, has layers of its own or is a part of the text.
    assert_eq!(lifted(&format!("{m}<p class=o style='width:600px'>over</p>")), 0);
    assert_eq!(lifted(&format!("{m}<p class=o>over<b style='position:absolute;z-index:3'>b</b></p>")), 0);
    assert_eq!(lifted(&format!("{m}<p class=o style='mix-blend-mode:multiply'>over</p>")), 0);
    assert_eq!(lifted(&format!("{m}<div style='opacity:.5'><p class=o>over</p></div>")), 0);
    let clipped = "<div style='overflow:hidden;position:absolute;top:0;left:0;width:35px;height:20px'><p class=o>over</p></div>";
    assert_eq!(lifted(&format!("{m}{clipped}")), 2);
    // Round corners do not matter if it is far enough from them.
    let button = |how: &str| format!("{m}<div style='position:absolute;top:0;left:10px;width:50px;height:44px;overflow:hidden;border-radius:4px'><p class=o style='{how}'>o</p></div>");
    assert_eq!(lifted(&button("left:8px;top:8px")), 2);
    assert_eq!(lifted(&button("left:1px;top:8px")), 0);
}

#[test]
fn where_moving_elements_are() {
    let live = Live::new(
        "<!DOCTYPE html><style>body{margin:0;height:3000px}</style>\
         <div style='overflow:hidden;width:100px;height:40px;position:absolute;top:500px;left:10px'>\
         <div id=a style='opacity:0;width:300px;height:20px;background:red;\
         transform:translateX(200px)'></div></div>\
         <div id=b style='position:fixed;top:10px;left:20px;width:9px;height:9px;opacity:.5;\
         background:red'></div>",
    );
    let v = view(0.0, 450.0);
    let far = Rect::new(0.0, 500.0, 100.0, 40.0);
    let a = Apart {
        reach: far,
        ..element(&live, "a")
    };
    let b = Apart {
        reach: Rect::new(20.0, 460.0, 9.0, 9.0),
        ..element(&live, "b")
    };
    let (_, m) = live.page.display_apart(&fonts(), &v, &[a, b]);
    assert_eq!(m.len(), 2);
    // Also what cannot be seen at the moment.
    assert_eq!(m[0].clip, Some(Rect::new(10.0, 500.0, 100.0, 40.0)));
    assert_eq!(m[0].area, Rect::new(10.0, 500.0, 300.0, 20.0));
    assert_eq!((m[0].opacity, m[0].fixed), (0.0, false));
    let p = m[0].matrix.apply(Point::new(10.0, 500.0));
    assert_eq!((p.x, p.y), (210.0, 500.0));
    assert_eq!(m[1].area, Rect::new(20.0, 460.0, 9.0, 9.0));
    assert!(m[1].fixed && m[1].clip.is_none());
    // Elsewhere, neither matters.
    let v = View {
        fixed: false,
        ..view(0.0, 1500.0)
    };
    assert!(live.page.display_apart(&fonts(), &v, &[a, b]).1.is_empty());
}

#[test]
fn generated_content_moves() {
    let mut live = Live::new(
        "<!DOCTYPE html><style>body{margin:0} i::before,i::after{content:'';display:block;\
         width:9px;height:9px;opacity:.5;background:red}</style><i id=a style='display:block'></i>",
    );
    let part = |part| Apart {
        part,
        ..element(&live, "a")
    };
    // The one is under the other.
    let all = [part(AnimatedPart::After), part(AnimatedPart::Before)];
    let v = view(0.0, 0.0);
    let (_, m) = live.page.display_apart(&fonts(), &v, &all);
    let found: Vec<_> = m.iter().map(|m| (m.part, m.area.y)).collect();
    assert_eq!(
        found,
        [(AnimatedPart::Before, 0.0), (AnimatedPart::After, 9.0)]
    );
    let n = node(&live, "a");
    let mut st = (**live.styles.after(n).unwrap()).clone();
    std::rc::Rc::make_mut(&mut st.rare).opacity = 0.25;
    let st = std::rc::Rc::new(st);
    let moved = live.page.move_layer(n, AnimatedPart::After, &st);
    assert_eq!(moved, Some((Affine::IDENTITY, 0.25)));
    assert!(live
        .page
        .move_layer(n, AnimatedPart::Element, &st)
        .is_none());
}

#[test]
fn where_generated_content_is() {
    let live = Live::new(
        "<!DOCTYPE html><style>body{margin:0} #a{margin:30px 0 0 40px;width:200px;height:90px}
         #a::before{content:'';position:absolute;margin:5px;width:20px;height:10px;rotate:45deg}
         #a::after{content:'';display:block;width:7px;height:8px;opacity:.5}
         #b::before{content:'';display:inline-block;width:9px;height:9px;transform:scale(2)}
         #c::before{content:'';display:block;height:9px}</style>
         <div id=a></div><div id=b></div><div id=c></div>",
    );
    let of = |id: &str, part| live.page.part_rect(node(&live, id), part);
    let rect = |x, y, w, h| Some(Rect::new(x, y, w, h));
    let a = [
        AnimatedPart::Element,
        AnimatedPart::Before,
        AnimatedPart::After,
    ];
    assert_eq!(
        a.map(|p| of("a", p)),
        [
            None,
            rect(45.0, 35.0, 20.0, 10.0),
            rect(40.0, 30.0, 7.0, 8.0)
        ]
    );
    let b = of("b", AnimatedPart::Before).unwrap();
    assert_eq!((b.x, b.width, b.height), (0.0, 9.0, 9.0));
    assert!((120.0..140.0).contains(&b.y), "{b:?}");
    assert_eq!(of("c", AnimatedPart::Before), None);
}

/// The elements and parts of a page that could move.
fn movable(p: &LayoutResult) -> Vec<(NodeId, AnimatedPart)> {
    let t = &p.tree;
    let mut out = Vec::new();
    for l in &t.layers {
        let b = t.b(l.id);
        if let Some(n) = NodeId::from_index(b.node as usize).filter(|_| b.node != 0) {
            let parts = [
                AnimatedPart::Element,
                AnimatedPart::Before,
                AnimatedPart::After,
            ];
            out.extend(parts.map(|p| (n, p)));
        }
    }
    out
}

/// Records some elements of a page apart, and returns how many of them were.
/// Together, the parts must give the picture of the page.
fn part_some(html: &str, seed: u64) -> Result<(usize, usize), String> {
    let mut rng = Random(seed.wrapping_mul(0x1234_5679) | 1);
    let live = Live::new(&format!("<!DOCTYPE html>{SHEET}{html}"));
    let mut all = movable(&live.page);
    for i in (1..all.len()).rev() {
        all.swap(i, rng.below(i + 1));
    }
    all.truncate(1 + rng.below(12));
    let content = live.page.content_size();
    let mut at = |size: f32, max: usize| (rng.below((size as usize).clamp(1, max))) as f32;
    let v = view(
        at(content.width - 400.0, 900),
        at(content.height - 300.0, 3000),
    );
    let all: Vec<Apart> = all
        .into_iter()
        .map(|(node, part)| Apart {
            node,
            part,
            sticky: false,
            reach: Rect::new(
                at(500.0, 500),
                v.clip.y + at(400.0, 400),
                at(300.0, 300),
                50.0,
            ),
        })
        .collect();
    let (page, moving) = match seed % 2 {
        0 => live.page.display_apart(&fonts(), &v, &all),
        _ => {
            let split = live.page.split_lifting(&fonts(), &v, &all);
            (split.page, split.moving)
        }
    };
    let parts: Vec<_> = moving.iter().map(|m| (m.node, m.part)).collect();
    if !parts.is_empty() {
        // Drawn in the same way as the parts, which is not quite the same for
        // the glyphs of some fonts.
        let draw = |v: &View, by: Point| pixels(&whole(live.page.display_view(&fonts(), v), by));
        let height = [300, 150, 64][seed as usize % 3];
        let wholes = [
            rows(&live, &v, &[], height),
            draw(&v, Point::new(0.0, 0.0)),
            // An edge in the middle of a pixel may go either way, depending on
            // where coordinates begin.
            draw(
                &View {
                    clip: Rect::new(0.0, 0.0, v.clip.right(), v.clip.bottom()),
                    ..v
                },
                Point::new(v.clip.x, v.clip.y),
            ),
        ];
        let n = differ_from_all(&wholes[1..], &wholes[0]);
        if n > 0 {
            return Err(format!(
                "{n} pixels of the page in rows of {height} at {:?}",
                v.clip
            ));
        }
        let n = differ_from_all(&wholes, &pixels(&together(page, moving.clone(), &v)));
        if n > 0 {
            return Err(format!("{parts:?}: {n} pixels at {:?}", v.clip));
        }
        let n = differ_from_all(&wholes, &rows(&live, &v, &moving, height));
        if n > 0 {
            return Err(format!(
                "{parts:?}: {n} pixels in rows of {height} at {:?}",
                v.clip
            ));
        }
    }
    Ok((all.len(), parts.len()))
}

#[test]
fn parts_equal_the_whole() {
    let rounds = std::env::var("ROUNDS").ok().and_then(|v| v.parse().ok());
    let first = std::env::var("SEED").ok().and_then(|v| v.parse().ok());
    let first: u64 = first.unwrap_or(1);
    let mut props = PROPS.to_vec();
    props.extend(EFFECTS);
    let (mut asked, mut apart) = (0, 0);
    for seed in first..first + rounds.unwrap_or(300) {
        let mut rng = Random(seed.wrapping_mul(0x9E37_79B9) | 1);
        let size = 10 + rng.below(40);
        let html = random_html(&mut rng, &props, size);
        let html = html.replace("<div ", "<div class=m ");
        match part_some(&html, seed) {
            Ok((n, m)) => (asked, apart) = (asked + n, apart + m),
            Err(_) => {
                let parts = html.split_inclusive('>').map(str::to_owned).collect();
                let html = smallest(parts, |h| part_some(h, seed).is_err());
                panic!("seed {seed}: {:?} in {html}", part_some(&html, seed));
            }
        }
    }
    println!("{apart} of {asked} apart");
    assert!(apart * 12 > asked, "{apart} of {asked}");
}

/// Moves some elements of a page. Returns how many, or what is wrong: every
/// one must give the picture of a page that was laid out with it there, and
/// so must an update after that.
fn move_some(html: &str, seed: u64) -> Result<usize, String> {
    let steps = [
        "transform:rotate(30deg)",
        "translate:30px 20%;opacity:.4",
        "scale:1.5;rotate:5deg",
        "transform:translate(-90px,300px)",
        "opacity:0",
        "",
    ];
    let mut rng = Random(seed.wrapping_mul(0x1234_5679) | 1);
    let mut live = Live::new(&format!("<!DOCTYPE html>{SHEET}{html}"));
    let all = movable(&live.page);
    let mut changes = Vec::new();
    let mut log = String::new();
    for _ in 0..(1 + rng.below(5)).min(all.len()) {
        let n = all[rng.below(all.len())].0;
        let old = live.doc.attr_by_name(n, "style").unwrap_or("").to_owned();
        let change = StyleChange::attribute(&live.doc, n, "style");
        let step = steps[rng.below(steps.len())];
        live.doc
            .set_attr(n, "style", &format!("{old};{step}"))
            .unwrap();
        let cx = lean_style::StyleContext::new(800.0, 600.0);
        let sheets = lean_style::collect_sheets(&live.doc, &cx);
        let styles = lean_style::compute_styles_with(&live.doc, &cx, &sheets);
        let Some(st) = styles.get(n) else {
            continue;
        };
        // Where it was may be known or not.
        if rng.below(2) == 0 {
            let a = Apart {
                node: n,
                part: AnimatedPart::Element,
                sticky: false,
                reach: Rect::new(0.0, 0.0, 400.0, 300.0),
            };
            let _ = live.page.display_apart(&fonts(), &view(0.0, 0.0), &[a]);
        }
        let known = live.page.styles.len();
        let moved = live.page.move_layer(n, AnimatedPart::Element, st);
        if moved.is_none() {
            live.doc.set_attr(n, "style", &old).unwrap();
            continue;
        }
        assert!(live.page.styles.len() <= known + 4);
        log += &format!("{n:?} {step}, ");
        changes.push(change);
        let fresh = crate::layout_document(
            &live.doc,
            &styles,
            &fonts(),
            &crate::tests::Pictures,
            live.page.viewport(),
        );
        let v = view(rng.below(100) as f32, rng.below(400) as f32);
        let [a, b] = [&live.page, &fresh].map(|p| pixels(&p.display_view(&fonts(), &v)));
        if differ(&a, &b) > 0 {
            return Err(format!("{log}: another picture at {:?}", v.clip));
        }
        for _ in 0..20 {
            let p = Point::new(rng.below(800) as f32, rng.below(900) as f32);
            let [a, b] = [&live.page, &fresh].map(|page| {
                let hit = page.hit_test(&live.doc, &fonts(), v.viewport, p);
                hit.map(|h| (h.node, h.scroll_node))
            });
            if a != b {
                return Err(format!("{log}: {a:?} at {p:?}, want {b:?}"));
            }
        }
    }
    let moves = changes.len();
    if moves > 0 {
        live.change(|_| changes);
        if let Some(d) = live.difference() {
            return Err(format!("{log}: {d}"));
        }
    }
    Ok(moves)
}

#[test]
fn moving_equals_layout() {
    let rounds = std::env::var("ROUNDS").ok().and_then(|v| v.parse().ok());
    let first = std::env::var("SEED").ok().and_then(|v| v.parse().ok());
    let first: u64 = first.unwrap_or(1);
    let mut moves = 0;
    for seed in first..first + rounds.unwrap_or(300) {
        let mut rng = Random(seed.wrapping_mul(0x9E37_79B9) | 1);
        let size = 10 + rng.below(40);
        let html = random_html(&mut rng, PROPS, size);
        let html = html.replace("<div ", "<div class=m ");
        match move_some(&html, seed) {
            Ok(n) => moves += n,
            Err(_) => {
                let parts = html.split_inclusive('>').map(str::to_owned).collect();
                let html = smallest(parts, |h| move_some(h, seed).is_err());
                panic!("seed {seed}: {:?} in {html}", move_some(&html, seed));
            }
        }
    }
    println!("{moves} moves");
    assert!(moves > 50, "{moves}");
}

/// The cost of a move does not grow with the page, nor do the styles.
#[test]
fn styles_are_exchanged() {
    let mut live = Live::new("<!DOCTYPE html><p>x<div id=a style='opacity:.5'>x<b>y</b></div>");
    let n = node(&live, "a");
    let first = live.styles.get(n).unwrap().clone();
    let known = live.page.styles.len();
    for i in 1..100 {
        let mut st = (*first).clone();
        std::rc::Rc::make_mut(&mut st.rare).opacity = i as f32 / 200.0;
        let moved = live
            .page
            .move_layer(n, AnimatedPart::Element, &std::rc::Rc::new(st));
        assert_eq!(moved.unwrap().1, i as f32 / 200.0);
    }
    assert!(live.page.styles.len() <= known + 2);
    // Another change is for an update.
    let mut st = (*first).clone();
    std::rc::Rc::make_mut(&mut st.rare).order = 3;
    let st = std::rc::Rc::new(st);
    assert!(live
        .page
        .move_layer(n, AnimatedPart::Element, &st)
        .is_none());
}

/// Records the sticky boxes of a page apart in a window at one place, and
/// compares the picture with the page at others.
fn stick_some(html: &str, seed: u64) -> Result<(usize, usize), String> {
    let mut rng = Random(seed.wrapping_mul(0x1234_5679) | 1);
    let sizes = "<style>*{line-height:20px!important;font-size:16px!important}</style>";
    let live = Live::new(&format!("<!DOCTYPE html>{SHEET}{sizes}{html}"));
    let height = live.page.content_size().height;
    let mut at = |max: f32| rng.below(max.clamp(1.0, 2000.0) as usize) as f32;
    let clip = Rect::new(0.0, at(height - 300.0), 400.0, 300.0);
    let mut look = || View {
        viewport: Rect::new(
            at(60.0),
            (clip.y + at(900.0) - 450.0).max(0.0),
            800.0,
            600.0,
        ),
        clip,
        fixed: false,
    };
    let v = look();
    let boxes = live.page.sticky_boxes(&fonts(), v.viewport);
    let all: Vec<Apart> = boxes.iter().filter_map(Apart::sticky).collect();
    let split = live.page.split(&fonts(), &v, &all);
    let n = split.moving.len();
    if n + split.stay.len() != all.len() || split.moving.iter().any(|m| m.stick.is_none()) {
        return Err(format!("{n} and {:?} of {}", split.stay, all.len()));
    }
    let settled = |s: &Stays| matches!(s, Stays::Still | Stays::Inside | Stays::Away);
    let same = all.len() == boxes.len() && split.stay.iter().all(|s| settled(&s.2));
    if n == 0 {
        return Ok((all.len(), 0));
    }
    let mut compared = 0;
    for (i, w) in [v, look(), look()].iter().enumerate() {
        // Letters are put on whole pixels where they are recorded.
        let whole_pixels = split.moving.iter().all(|m| {
            let to = m.offset(w.viewport);
            to.x.fract() == 0.0 && to.y.fract() == 0.0
        });
        if i > 0 && !same || !whole_pixels {
            continue;
        }
        // Where it was recorded, that says less.
        compared += if i > 0 { n } else { 0 };
        let page = live.page.display_view(&fonts(), w);
        let wanted = pixels(&whole(page, Point::new(0.0, 0.0)));
        let got = pixels(&together(split.page.clone(), split.moving.clone(), w));
        let mut n = differ(&wanted, &got);
        if n == 0 {
            let wholes = [wanted, rows(&live, w, &[], 100)];
            n = differ_from_all(&wholes, &rows(&live, w, &split.moving, 100));
        }
        if n > 0 {
            return Err(format!(
                "{n} pixels at {w:?}, {i}, from {v:?}, {:?}",
                split.stay
            ));
        }
    }
    Ok((all.len(), compared))
}

#[test]
fn sticky_boxes_move_without_painting() {
    let number = |name| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let (rounds, first) = (number("ROUNDS").unwrap_or(300), number("SEED").unwrap_or(1));
    let mut props = PROPS.to_vec();
    for _ in 0..4 {
        props.extend([
            "position:sticky;top:0",
            "position:sticky;top:20px;height:40px",
        ]);
        props.extend(["position:sticky;bottom:10px", "height:300px"]);
    }
    let (mut asked, mut apart) = (0, 0);
    for seed in first..first + rounds {
        let mut rng = Random(seed.wrapping_mul(0x9E37_79B9) | 1);
        let size = 10 + rng.below(40);
        let html = random_html(&mut rng, &props, size);
        match stick_some(&html, seed) {
            Ok((n, m)) => (asked, apart) = (asked + n, apart + m),
            Err(_) => {
                let parts = html.split_inclusive('>').map(str::to_owned).collect();
                let html = smallest(parts, |h| stick_some(h, seed).is_err());
                panic!("seed {seed}: {:?} in {html}", stick_some(&html, seed));
            }
        }
    }
    println!("{apart} pictures of {asked} that stick");
    assert!(rounds < 50 || apart * 6 > asked, "{apart} of {asked}");
}

#[test]
fn pinned_header_masks_its_backdrop_below_the_content() {
    let fonts = fonts();
    let images = ImageStore::default();
    for position in ["sticky", "fixed"] {
        for z in ["auto", "-1"] {
            let p = crate::tests::page(&format!(
                "<style>
                 body {{height:1200px;background:white}}
                 aside {{position:absolute;left:0;top:0;width:60px;height:300px;background:black}}
                 aside + aside {{top:300px;left:60px}}
                 header {{position:{position};top:0;left:0;width:120px;height:40px;z-index:40}}
                 header::after {{content:'';position:absolute;left:0;top:0;width:100%;height:200%;
                   z-index:{z};backdrop-filter:blur(4px);
                   mask-image:linear-gradient(black 40%,transparent 80%)}}
                 nav {{position:relative;z-index:10;width:24px;height:32px;background:red}}
                 </style><aside></aside><aside></aside><header><nav></nav></header>"
            ));
            for scroll in [0.0, 300.0] {
                let viewport = Rect::new(0.0, scroll, 120.0, 100.0);
                let v = View {
                    fixed: false,
                    ..View::of(viewport)
                };
                p.out.settle_fixed(&fonts, viewport);
                let over = p.out.display_fixed(&fonts, 120.0, 100.0);
                assert!(over.drawn_areas().is_empty());
                let boxes = p.out.sticky_boxes(&fonts, viewport);
                let asked: Vec<_> = boxes.iter().filter_map(Apart::sticky).collect();
                assert_eq!(asked.len(), usize::from(position == "sticky"));
                let split = p.out.split_lifting(&fonts, &v, &asked);
                assert!(split.moving.is_empty());
                let draw = |list: &DisplayList| {
                    render(list, &images, &fonts, 120, 100, 1.0, Color::WHITE).unwrap()
                };
                let row = draw(&split.page);
                let full = draw(&p.out.display_view(&fonts, &View::of(viewport)));
                let case = format!("{position} z={z} scroll={scroll}");
                assert!(row.data() == full.data(), "{case}");
                let at = |x, y| row.pixel(x, y).unwrap();
                let red = at(23, 16);
                assert_eq!((red.red(), red.green(), red.blue()), (255, 0, 0), "{case}");
                // The edge reverses at 300. It is soft at the top and sharp
                // where the mask is transparent, still inside the pseudo.
                let left = if scroll == 0.0 { 0 } else { 255 };
                assert_eq!(at(24, 16).red(), left, "{case}");
                let blur = at(59, 16).red().abs_diff(left);
                let fade = at(59, 48).red().abs_diff(left);
                assert!(0 < fade && fade < blur && blur < 255, "{case}");
                assert_eq!(at(59, 72).red(), left, "{case}");
                assert_eq!(at(60, 72).red(), 255 - left, "{case}");
            }
        }
    }
}

#[test]
fn why_sticky_boxes_stay() {
    let of = |html: &str| {
        let live = Live::new(&format!(
            "<!DOCTYPE html><style>body{{margin:0;height:3000px}} .s{{position:sticky;top:0;\
             height:50px;background:red}} .g{{height:900px}}</style>{html}"
        ));
        let v = View::of(Rect::new(0.0, 0.0, 800.0, 600.0));
        let boxes = live.page.sticky_boxes(&fonts(), v.viewport);
        let all: Vec<Apart> = boxes.iter().filter_map(Apart::sticky).collect();
        let split = live.page.split(&fonts(), &v, &all);
        assert_eq!(split.moving.len() + split.stay.len(), all.len());
        split.stay.iter().map(|s| s.2).collect::<Vec<_>>()
    };
    let bar = "<div class=s>x</div>";
    assert_eq!(of(bar), []);
    assert_eq!(
        of(&format!("{bar}<p style='position:relative'>x</p>")),
        [Stays::Covered]
    );
    assert_eq!(of(&format!("<p style='position:relative'>x</p>{bar}")), []);
    // Further down than it gets.
    let far = "<div class=g></div><p style='position:relative'>x</p>";
    assert_eq!(
        of(&format!("<div style='height:300px'>{bar}</div>{far}")),
        []
    );
    // Letters below, whose outlines or lines come up to it.
    for (style, why) in [
        ("", None),
        ("-webkit-text-stroke:100px red", Some(Stays::Covered)),
        (
            "text-decoration:underline;text-underline-offset:-65px",
            Some(Stays::Covered),
        ),
        (
            "text-decoration:underline 90px;text-underline-offset:-20px",
            Some(Stays::Covered),
        ),
    ] {
        let low = format!("<p style='position:relative;margin:40px 0;{style}'>x</p>");
        let got = of(&format!("<div style='height:300px'>{bar}</div>{low}"));
        assert_eq!(got, Vec::from_iter(why), "{style}");
    }
    for (style, why) in [
        ("opacity:.5", Stays::Effect),
        ("filter:blur(2px)", Stays::Effect),
        ("overflow:clip;border-radius:9px", Stays::Clip),
    ] {
        assert_eq!(
            of(&format!("<div class=g style='{style}'>{bar}</div>")),
            [why],
            "{style}"
        );
    }
    assert_eq!(
        of(&format!("<div class=g style='overflow:clip'>{bar}</div>")),
        []
    );
    assert_eq!(
        of("<div class=s style='backdrop-filter:blur(2px)'></div>"),
        [Stays::Backdrop]
    );
    assert_eq!(
        of("<div class=s style='mix-blend-mode:multiply'></div>"),
        [Stays::Blend]
    );
    assert_eq!(of(&format!("<div>{bar}</div>")), [Stays::Still]);
    // One inside of another that has room to move, or none.
    let inner = format!("<div class=s style='height:200px'>{bar}</div>");
    assert_eq!(of(&inner), [Stays::MovesInside, Stays::NoAxes]);
    let inner = "<div class=s><div class=s></div></div>";
    assert_eq!(of(inner), [Stays::NoAxes]);
    let fixed = "<div class=s><i style='position:fixed;top:0'>x</i></div>";
    assert_eq!(of(fixed), [Stays::MovesInside]);
}

#[test]
fn view_transition_separates_named_boxes_from_the_root() {
    let live = Live::new("<!doctype html><style>body{margin:0}div{background:red;height:30px;view-transition-name:card}</style><div></div>");
    let parts = live
        .page
        .snapshots(&fonts(), view(0.0, 0.0).viewport)
        .unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1].name.as_ref(), "card");
    assert_eq!(&pixels(&parts[0].list)[..4], &[255, 255, 255, 255]);
    assert_eq!(&pixels(&parts[1].list)[..4], &[255, 0, 0, 255]);
    let dup = Live::new("<!doctype html><style>div{height:30px;view-transition-name:card}</style><div></div><div></div>");
    assert!(dup
        .page
        .snapshots(&fonts(), view(0.0, 0.0).viewport)
        .is_none());
}
