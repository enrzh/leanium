//! Tests with random documents whose sizes are negative, zero, or beyond
//! what anything can hold. What they look like does not matter, but any
//! panic would end the process.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use lean_dom::NodeId;
use lean_paint::{Point, Rect};
use lean_style::StyleChange;

use crate::boxes::{Kind, Tracks};
use crate::build::{cut, MAX_MADE};
use crate::flex::{add_names, cut_names, Name, MAX_NAME, MAX_NAMES};
use crate::random::{random_html, smallest, Live, Random, PROPS};
use crate::tests::{fonts, page};
use crate::{BoxIndex, Size, TextPosition, View};

/// Lengths that are put into every property of [`LONG`].
const LENGTHS: &[&str] = &[
    "0",
    "-1px",
    "-100px",
    "1e9px",
    "-1e9px",
    "1e30%",
    "-1e30%",
    "1e38px",
    "-1e38px",
    "1e-30px",
    "calc(1px * infinity)",
    "calc(-1px * infinity)",
    "calc(1px * NaN)",
    "calc(1e38% + 1e38px)",
    "calc(100% - 1e9px)",
    "1e9em",
    "99999999999vw",
    "50%",
    "7px",
];

/// Properties with a length for `@`.
const LONG: &[&str] = &[
    "width:@",
    "height:@",
    "width:@;height:@",
    "min-width:@",
    "min-height:@",
    "max-width:@",
    "max-height:@",
    "margin:@",
    "margin:0 @ 0 0",
    "margin:0 0 0 @",
    "margin:@ 0 0",
    "margin:0 0 @",
    "padding:@",
    "padding-left:@",
    "border:@ solid red",
    "border-radius:@",
    "border-radius:@ 3px/9px @",
    "border-spacing:@",
    "outline:@ dashed red;outline-offset:@",
    "border:@ double red",
    "border:@ dotted red",
    "box-shadow:@ @ 3px @ red",
    "box-shadow:inset 1px 2px @ @ red",
    "text-shadow:@ @ 2px red",
    "font-size:@",
    "line-height:@",
    "letter-spacing:@",
    "word-spacing:@",
    "text-indent:@",
    "vertical-align:@",
    "tab-size:@;white-space:pre",
    "position:absolute;left:@",
    "position:absolute;inset:@",
    "position:relative;top:@;left:@",
    "position:sticky;top:@;bottom:@",
    "position:fixed;right:@;width:@",
    "flex-basis:@",
    "display:flex;gap:@",
    "display:flex;flex-wrap:wrap;gap:@;width:@",
    "display:grid;gap:@;grid-template-columns:@ 1fr @",
    "display:grid;grid-template-columns:repeat(auto-fill,@)",
    "display:grid;grid-template-columns:repeat(auto-fit,minmax(@,1fr));width:@",
    "display:grid;grid-auto-rows:@;grid-template-rows:subgrid",
    "display:grid-lanes;grid-template-columns:repeat(auto-fill,@);gap:@",
    "columns:@",
    "columns:3;column-gap:@;height:@",
    "columns:@;column-rule:@ solid red;column-gap:@",
    "float:left;width:50px;height:50px;margin-right:@;shape-outside:circle()",
    "float:right;width:50px;height:50px;margin:@;shape-outside:ellipse(@ @)",
    "float:left;width:@;height:@;shape-outside:inset(@ @);shape-margin:@",
    "float:left;width:50px;height:50px;shape-outside:circle(@ at @ @);shape-margin:@",
    "float:left;width:50px;height:50px;shape-outside:polygon(@ 0,100% @,0 9px)",
    "float:right;width:50px;height:50px;padding:@;border-radius:@;shape-outside:content-box",
    "clip-path:inset(@)",
    "clip-path:circle(@)",
    "clip-path:polygon(@ 0,100% @,0 9px)",
    "clip:rect(@,5px,@,0)",
    "overflow:clip;overflow-clip-margin:@",
    "overflow:auto;scroll-padding:@;scroll-margin:@",
    "transform:translate(@,@)",
    "translate:@ @",
    "transform-origin:@ @;transform:rotate(9deg)",
    "perspective:@;transform:rotateY(20deg)",
    "background:repeating-linear-gradient(red,blue @)",
    "background:linear-gradient(red,blue) @ @/@ @",
    "background:url(a-9x7.png) 3px 3px/@ 2px",
    "background:url(a-9x7.png) space;background-size:@",
    "background:url(a-9x7.png) round;background-size:@",
    "border:9px solid;border-image:url(a-9x7.png) 3/@/@ round",
    "border:9px solid;border-image:url(a-9x7.png) 3/@ space",
    "mask:url(a-9x7.png) @ @/@",
    "filter:blur(@)",
    "filter:drop-shadow(@ @ @ red)",
    "backdrop-filter:blur(@)",
    "object-position:@ @",
    "contain:size;contain-intrinsic-size:@",
    "content-visibility:auto;contain-intrinsic-size:auto @",
    "text-decoration:underline wavy red @;text-underline-offset:@",
    "-webkit-text-stroke:@ red",
    "height:stretch(@)",
    "width:fit-content(@)",
    "width:calc-size(auto, size * -1e30)",
    "height:calc-size(auto, size * 1e30 + @)",
    "min-height:calc-size(auto, size - 1e9px)",
];

/// Numbers that are just as bad.
const NUMBERS: &[&str] = &[
    "zoom:0",
    "zoom:1e-9",
    "zoom:1e9",
    "zoom:1e30",
    "zoom:.01",
    "aspect-ratio:0/1",
    "aspect-ratio:1/0",
    "aspect-ratio:1e30",
    "aspect-ratio:1e-30;height:9px",
    "flex:1e38 1e38 0",
    "flex:1e-38 0 9px",
    "flex:0 1e38 9999px",
    "order:-2147483648",
    "order:2147483647",
    "z-index:2147483647;position:relative",
    "z-index:-2147483648;position:relative",
    "display:grid;grid-template-columns:1e38fr 1e38fr 0fr",
    "display:grid;grid-template-columns:repeat(9999999,1px)",
    "display:grid;grid-template-rows:repeat(3,[a] 1fr [b])",
    "grid-area:2147483647/-2147483648/span 2147483647/1",
    "grid-column:-2147483648/2147483647",
    "grid-row:span 9999/a 9999",
    "display:grid;grid-template-columns:subgrid;grid-column:span 9999",
    "columns:2147483647",
    "column-count:1000;column-gap:0",
    "column-count:1;height:1e-30px;width:1e9px",
    "line-height:1e38",
    "line-height:0",
    "line-height:1e-30",
    "tab-size:1e38;white-space:pre",
    "tab-size:0;white-space:pre",
    "orphans:2147483647;widows:2147483647",
    "-webkit-line-clamp:2147483647",
    "counter-reset:list-item 2147483647",
    "counter-increment:list-item -2147483648",
    "counter-increment:x 2147483647",
    "transform:scale(0)",
    "transform:scale(1e38)",
    "transform:scale(1e-38)",
    "scale:-1e30",
    "rotate:1e38deg",
    "transform:matrix(0,0,0,0,1e38,-1e38)",
    "transform:perspective(1e-30px) rotateX(89deg)",
    "font-size-adjust:1e30",
    "initial-letter:1e30",
    "initial-letter:1e-9",
    "initial-letter:9999 1",
    "display:flex;flex-wrap:balance;flex-line-count:65535",
    "writing-mode:vertical-rl",
    "writing-mode:vertical-lr;direction:rtl",
    "overflow:scroll",
    "overflow:auto;height:0;width:0",
    "display:flow-root",
    "border:5px solid",
    "line-clamp:3",
    "initial-letter:3",
    "text-overflow:ellipsis;overflow:hidden;white-space:nowrap;width:0",
];

/// Attributes of cells, fields and pictures.
const MARKUP: &[&str] = &[
    "<table border=9999999999 cellpadding=99999999 cellspacing=99999999><tr><td colspan=9999 rowspan=99999>x<td rowspan=0>y</table>",
    "<table width=1e30 height=99999999999><col span=9999 width=9999999999><tr><td width=9999999999%>x</table>",
    "<textarea cols=4294967295 rows=4294967295>a</textarea>",
    "<input size=4294967295>",
    "<img width=99999999999 height=0 src=a.png>",
    "<img width=0 height=99999999999 hspace=99999999999>",
    "<ol start=-2147483648 reversed><li value=2147483647>a<li>b</ol>",
    "<progress value=1e308 max=1e-308></progress><meter min=9 max=-9 value=NaN low=5 high=-5></meter>",
    "<hr size=99999999999 width=-5>",
    "<marquee scrollamount=99999999999>x</marquee><font size=+99999999999>y</font>",
    "<svg width=1e38 height=1e-38 viewBox='0 0 1e-30 1e38'><rect width=1e38 height=9 /></svg>",
    "<svg viewBox='0 0 0 0'><circle r=-5 /></svg><canvas width=4294967295 height=0></canvas>",
];

fn styles(rng: &mut Random) -> Vec<String> {
    let mut one = |_| match rng.below(4) {
        0 => PROPS[rng.below(PROPS.len())].to_owned(),
        1 => NUMBERS[rng.below(NUMBERS.len())].to_owned(),
        _ => {
            let p = LONG[rng.below(LONG.len())];
            let mut out = String::new();
            for (i, part) in p.split('@').enumerate() {
                if i > 0 {
                    out.push_str(LENGTHS[rng.below(LENGTHS.len())]);
                }
                out.push_str(part);
            }
            out
        }
    };
    (0..24).map(&mut one).collect()
}

thread_local! {
    /// Where the last panic was.
    static LAST: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Lays out, changes, paints and asks for everything there is; returns what
/// went wrong.
fn trouble(html: &str, seed: u64) -> Option<(String, String)> {
    let start = Instant::now();
    let done = std::panic::catch_unwind(|| use_it(html, seed));
    match done {
        Err(_) => {
            let at = LAST.with(|l| l.borrow().clone());
            Some((at.lines().next().unwrap_or("").to_owned(), at))
        }
        Ok(Some(what)) => Some(("geometry".into(), what)),
        Ok(None) if start.elapsed() > Duration::from_secs(6) => {
            Some(("slow".into(), format!("{:?}", start.elapsed())))
        }
        Ok(None) => None,
    }
}

fn use_it(html: &str, seed: u64) -> Option<String> {
    let mut rng = Random(seed ^ 0x77);
    let mut live = Live::new(html);
    for step in 0..3 {
        if step > 0 {
            let style = styles(&mut rng).swap_remove(0);
            if rng.below(3) == 0 {
                let sides = [0.0, 1.0, 333.0, 1e6];
                live.size = Size::new(sides[rng.below(4)], sides[rng.below(4)]);
            }
            live.change(|doc| {
                let all = doc.descendants(doc.root());
                let all: Vec<_> = all.filter(|n| doc.is_element(*n)).collect();
                let node = all[rng.below(all.len())];
                let c = StyleChange::attribute(doc, node, "style");
                let old = doc.attr_by_name(node, "style").unwrap_or("").to_owned();
                doc.set_attr(node, "style", &format!("{old};{style}"))
                    .unwrap();
                vec![c]
            });
        }
        for b in &live.page.tree.boxes {
            let h = if b.kind == Kind::Text { 0.0 } else { b.h };
            let ok = [b.x, b.y, b.w, h].iter().all(|v| v.is_finite());
            if !ok || b.w < 0.0 || h < 0.0 {
                let html = lean_dom::serialize(&live.doc, live.doc.root());
                return Some(format!("step {step}: {b:?} in {html} {:?}", live.size));
            }
        }
        let (doc, fonts) = (&live.doc, fonts());
        let size = live.page.content_size();
        for b in live.page.scroll_boxes() {
            for to in [(f32::MAX, f32::MAX), (-1e30, 5.0), (f32::NAN, 7.0)] {
                live.page.scroll_to(b.node, Point::new(to.0, to.1));
            }
        }
        for view in [
            Rect::new(0.0, 0.0, 800.0, 600.0),
            Rect::new(size.width - 800.0, size.height - 600.0, 800.0, 600.0),
            Rect::new(0.0, 0.0, size.width, size.height),
            Rect::new(1e30, -1e30, 0.0, 1e30),
        ] {
            live.page.display_list(&fonts, view);
            live.page.display_view(&fonts, &View::of(view));
            live.page.sticky_boxes(&fonts, view);
            for p in [(5.0, 5.0), (1e30, 5.0), (-3.0, 1e9), (f32::NAN, 5.0)] {
                live.page.hit_test(doc, &fonts, view, Point::new(p.0, p.1));
            }
        }
        live.page.container_sizes(&fonts);
        let mut index = BoxIndex::default();
        let mut texts = Vec::new();
        for n in doc.descendants(doc.root()) {
            if let Some(r) = live.page.node_rect_with(n, &mut index) {
                live.page.transformed(n, r, &mut index);
            }
            live.page.grid_template(n, true, &mut index);
            live.page.grid_template(n, false, &mut index);
            if let Some(t) = doc.text(n) {
                texts.push((n, t.len()));
            }
        }
        let place = |(node, offset): (NodeId, usize)| TextPosition { node, offset };
        let pieces: Vec<_> = texts.iter().map(|t| (place((t.0, 0)), place(*t))).collect();
        let near = Rect::new(0.0, 0.0, 800.0, 600.0);
        live.page.text_rects(doc, &fonts, &pieces, None);
        live.page.text_rects(doc, &fonts, &pieces, Some(near));
        if let (Some(a), Some(b)) = (texts.first(), texts.last()) {
            live.page.selection_rects(doc, &fonts, place(*a), place(*b));
        }
    }
    None
}

#[test]
fn hostile_sizes_do_not_end_the_process() {
    let number = |name| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let (rounds, first) = (number("ROUNDS").unwrap_or(300), number("SEED").unwrap_or(1));
    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() != Some("hostile::hostile_sizes_do_not_end_the_process") {
            return old(info);
        }
        LAST.with(|l| *l.borrow_mut() = info.to_string());
    }));
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    for seed in first..first + rounds {
        let mut rng = Random(seed.wrapping_mul(0x9E37_79B9));
        let props = styles(&mut rng);
        let props: Vec<&str> = props.iter().map(|p| p.as_str()).collect();
        let doctype = ["", "<!DOCTYPE html>"][usize::from(seed % 4 > 0)];
        let mut parts = Vec::new();
        for _ in 0..1 + rng.below(6) {
            let steps = 2 + rng.below(8);
            let html = random_html(&mut rng, &props, steps);
            parts.extend(html.split_inclusive('>').map(str::to_owned));
            if rng.below(6) == 0 {
                parts.push(MARKUP[rng.below(MARKUP.len())].to_owned());
            }
            parts.push("</div></p></span></td></table><p>some words".into());
        }
        if number("SHOW").is_some() {
            println!("{seed}");
        }
        let whole = |h: &str| format!("{doctype}<body>{h}");
        let Some((at, _)) = trouble(&whole(&parts.concat()), seed) else {
            continue;
        };
        if failed.contains_key(&at) {
            continue;
        }
        let same = |h: &str| trouble(&whole(h), seed).is_some_and(|t| t.0 == at);
        let html = match at == "slow" {
            true => parts.concat(),
            false => smallest(parts, same),
        };
        let what = trouble(&whole(&html), seed).map_or(String::new(), |t| t.1);
        failed.insert(at, format!("seed {seed}: {what}\n{doctype}{html}"));
        if failed.len() == 12 {
            break;
        }
    }
    drop(std::panic::take_hook());
    let all: Vec<_> = failed.into_values().collect();
    assert!(all.is_empty(), "{}", all.join("\n\n"));
}

// ----- products of two numbers that a page chooses -----

/// The names of the lines are counted against the tracks of a repetition, of
/// which `taffy` counts no more than 65,535.
#[test]
fn more_tracks_in_a_repetition_than_can_be_counted() {
    let tracks = "1px ".repeat(65_536);
    for axis in ["columns", "rows"] {
        for count in ["2", "auto-fill"] {
            let html = format!(
                "<div style='display:grid;width:99px;height:99px;grid-template-{axis}:\
                 5px [a] repeat({count},{tracks}) [b]'><div id=x style='grid-{side}:a'></div></div>",
                side = &axis[..axis.len() - 1],
            );
            let r = page(&html).rect("x");
            let at = if axis == "columns" { r.x } else { r.y };
            assert_eq!(at, 5.0, "{axis} {count}");
        }
    }
}

/// Balancing takes memory for each item times each line.
#[test]
fn too_many_items_to_balance() {
    // Three boxes fit into a line. This is where the last four are.
    let last = |n: usize, wrap: &str| {
        let items = "<i style='flex:none;width:30px;height:9px'></i>".repeat(n - 4);
        let html = format!(
            "<div style='display:flex;flex-wrap:{wrap};width:100px'>\
             {items}<b id=a style='width:30px'></b><b id=b style='width:30px'></b>\
             <b id=c style='width:30px'></b><b id=d style='width:30px'></b></div>"
        );
        let p = page(&html);
        ["a", "b", "c", "d"].map(|i| p.rect(i).x)
    };
    // Four boxes: two and two, or three and one.
    assert_eq!(last(4, "balance"), [0.0, 30.0, 0.0, 30.0]);
    assert_eq!(last(4, "wrap"), [0.0, 30.0, 60.0, 0.0]);
    for (wrap, plain) in [
        ("balance", "wrap"),
        ("wrap-reverse balance", "wrap-reverse"),
    ] {
        assert_eq!(last(3_001, wrap), last(3_001, plain));
        assert_ne!(last(2_998, wrap), last(2_998, plain));
    }
}

/// Every name counts as often as it is repeated.
#[test]
fn very_many_names_of_lines() {
    let names = "a ".repeat(20_000);
    let html = format!(
        "<div style='display:grid;grid-template-columns:repeat(1000,[{names}] 1px)'>\
         <div id=x style='grid-column:a 2'></div>\
         <div id=y style='display:grid;grid-row:2;grid-column:1/-1;\
         grid-template-columns:subgrid repeat(1000,[b {names}])'>\
         <div id=z style='grid-column:b 3'></div></div></div>"
    );
    let p = page(&html);
    // What there is still works.
    assert_eq!(p.rect("x").x, 1.0);
    assert_eq!(p.rect("z").x, 2.0);
    for t in p.out.tree.grids.values() {
        let Tracks::Grid(t) = &*t.0 else { continue };
        let all: usize = t.columns.iter_line_names().map(|n| n.len()).sum();
        assert!(all <= MAX_NAMES);
    }
    for s in p.out.tree.shared.values() {
        let lines = s.columns.iter().flat_map(|l| &l.names);
        assert!(lines.map(Vec::len).sum::<usize>() <= MAX_NAMES);
    }
}

#[test]
fn names_are_cut_where_they_become_too_many() {
    let name = |s: &str| Name::from(s);
    let mut lines = vec![vec![name("a"), name("b")], vec![], vec![name("c"); 3]];
    assert_eq!(cut_names(&mut lines, 9), 5);
    assert_eq!(cut_names(&mut lines, 3), 3);
    assert_eq!(lines, [vec![name("a"), name("b")], vec![], vec![name("c")]]);
    let (mut line, mut left) = (Vec::new(), 2);
    let long = name(&"x".repeat(MAX_NAME + 1));
    add_names(
        &mut line,
        &[long, name("a"), name("b"), name("c")],
        &mut left,
    );
    assert_eq!((line, left), (vec![name("a"), name("b")], 0));
}

/// Where the tracks of all grids are is kept, so not all of them can have ten
/// thousand.
#[test]
fn very_many_tracks_in_very_many_grids() {
    let tracks = "1px ".repeat(10);
    let grid =
        format!("<div style='display:grid;grid-template-columns:repeat(1000,{tracks})'></div>");
    let p = page(&grid.repeat(60));
    let tracks = |t: &Tracks| match t {
        Tracks::Grid(t) => t.columns.positions.len(),
        Tracks::Lanes(_) => 0,
    };
    let all: Vec<usize> = p.out.tree.grids.values().map(|t| tracks(&t.0)).collect();
    assert!(all.iter().all(|n| *n == 10_000));
    // There is less room in tests.
    assert!((30..=40).contains(&all.len()), "{}", all.len());
}

/// All text that the style makes has one limit, wherever it is from.
#[test]
fn very_much_text_from_the_style() {
    // Words, as a single one takes long. There are 40 KB of them.
    let long = "\u{E9}\u{E9}\u{E9} ".repeat(5_800);
    let attribute = format!("<i class=c title='{long}'></i>").repeat(20);
    let (open, close) = ("<div>".repeat(40), "</div>".repeat(40));
    let texts = [
        "<i class=a></i>".repeat(20),
        "<ol class=b><li>x</ol>".repeat(20),
        "<ol class=o><li>x</ol>".repeat(20),
        attribute,
        "<q>x</q>".repeat(20),
        format!("{open}x{close}"),
    ];
    let style = format!(
        "<style>.a::before{{content:'{long}'}}.b{{list-style-type:'{long}'}}\
         .o{{list-style:'{long}' inside}}.c::after{{content:attr(title)}}\
         q{{quotes:'{long}' ''}}div{{counter-reset:n}}\
         div::before{{content:counters(n,'{long}')}}</style>"
    );
    for (i, text) in texts.iter().enumerate() {
        // The end is there, whatever was cut.
        let p = page(&format!("{style}{text}<p id=end>end</p>"));
        let all = p.out.tree.text.len();
        assert!(all > MAX_MADE * 9 / 10, "{i}: {all}");
        assert!(all < MAX_MADE + 1_000, "{i}: {all}");
        assert!(p.rect("end").height > 0.0, "{i}");
    }
}

#[test]
fn texts_are_cut_between_letters() {
    let t = "a\u{E9}\u{20AC}";
    let cuts = [0, 1, 2, 3, 4, 5, 6, 9].map(|n| cut(t, n));
    assert_eq!(cuts, [0, 1, 1, 3, 3, 3, 6, 6]);
}

/// Names of counters cost memory for each open element.
#[test]
fn very_many_counters() {
    let names = |k: usize| (0..200).map(|i| format!("c{k}-{i} 1 ")).collect::<String>();
    let open: String = (0..60)
        .map(|k| format!("<div style='counter-reset:{}'>", names(k)))
        .collect();
    let html = format!(
        "<style>#x::before{{content:counter(c0-7) counter(c59-7)}}</style>\
         {open}<b id=x></b>"
    );
    let p = page(&html);
    // The last ones are too many, and like those that nobody has set.
    assert_eq!(&p.out.tree.text[..], "10");
}

/// Each row has a cell that goes on to the end, so that each has to go past all
/// that began above.
#[test]
fn a_staircase_of_rowspans() {
    let table = |rows: usize| {
        let steps = "<tr><td rowspan=0>".repeat(rows - 1);
        let html = format!(
            "<style>tr{{height:1px}}td{{padding:0;width:1px}}</style>\
             <table cellspacing=0 cellpadding=0>{steps}<tr><td id=x></table>"
        );
        page(&html).rect("x")
    };
    // It is a real staircase as long as it is not too long.
    assert_eq!((table(100).x, table(100).y), (99.0, 99.0));
    // Those that are open end somewhere, and the rest is in the first column.
    let r = table(1_500);
    assert_eq!((r.x, r.y), (0.0, 1_499.0));
}

/// No slot is looked at twice here, but all rows of every cell are added up.
#[test]
fn many_cells_over_many_rows() {
    let html = format!(
        "<style>td{{padding:0}}tr{{height:1px}}</style>\
         <table cellspacing=0 cellpadding=0><tr><td id=a rowspan=0>{}<td id=b rowspan=0>{}</table>",
        "<td rowspan=0>".repeat(898),
        "<tr>".repeat(1_500),
    );
    let p = page(&html);
    // There is room for the first ones only.
    assert_eq!((p.rect("a").height, p.rect("b").height), (1_501.0, 1.0));
}

/// Subgrids of lanes without a place count in every track.
#[test]
fn many_subgrids_that_can_be_anywhere() {
    let sub = |w: u32| {
        format!(
            "<div style='display:grid;grid-template-columns:subgrid'>\
             <b style='width:{w}px'></b></div>"
        )
    };
    let subs: String = (0..300).map(|i| sub(1 + i % 7)).collect();
    let html = format!(
        "<div style='display:grid-lanes;width:0;grid-template-columns:repeat(300,auto)'>\
         {subs}<b id=x style='grid-column:300'></b></div>"
    );
    // The widest one counts everywhere.
    assert_eq!(page(&html).rect("x").x, 299.0 * 7.0);
}

/// Each collapsed item is found at once.
#[test]
fn many_collapsed_items() {
    let item = "<i style='visibility:collapse;width:9px;height:3px'></i>\
                <b style='width:1px;height:1px'></b>";
    let html = format!(
        "<div style='display:flex;flex-wrap:wrap;width:600px'>{}<b id=x style='width:5px'></b></div>",
        item.repeat(500)
    );
    let r = page(&html).rect("x");
    assert_eq!((r.x, r.height), (500.0, 3.0));
}

/// Tables that are small enough one by one.
#[test]
fn many_staircases_of_rowspans() {
    let steps = "<tr><td rowspan=0>".repeat(899);
    let table =
        |id: &str| format!("<table cellspacing=0 cellpadding=0>{steps}<tr><td id={id}></table>");
    // Wide enough for the columns, which shrink otherwise.
    let html = format!(
        "<style>table{{width:900px}}tr{{height:1px}}td{{padding:0;width:1px}}</style>{}{}{}",
        table("a"),
        table("b"),
        table("c")
    );
    let p = page(&html);
    assert_eq!(p.rect("a").x, 899.0);
    // The second one is cut on its way, and the third one is none.
    assert_eq!((p.rect("b").x, p.rect("c").x), (0.0, 0.0));
    assert_eq!(p.rect("c").y, 2_699.0);
}

/// The tracks of all grids around are in memory while the innermost one is laid
/// out.
#[test]
fn very_many_tracks_in_nested_grids() {
    let nest = |n: usize, style: &str| {
        let open = format!("<div style='display:grid;{style}'>").repeat(n);
        let p = page(&format!("{open}<b id=x style='width:5px;height:7px'></b>"));
        assert_eq!(
            (p.rect("x").width, p.rect("x").height),
            (5.0, 7.0),
            "{style}"
        );
        p.out.tree.grids.len()
    };
    // There is less room in tests.
    let many = "1px ".repeat(10);
    assert_eq!(
        nest(30, &format!("grid-template-columns:repeat(1000,{many})")),
        9
    );
    assert_eq!(nest(30, "grid-template-rows:repeat(auto-fill,9px)"), 9);
    assert_eq!(nest(30, "grid-row:900/901"), 28);
    // Few tracks do not count.
    assert_eq!(nest(200, "grid-template-columns:repeat(500,auto)"), 200);
}

/// What is around a box may give it more than one size. If each of those led to
/// several sizes of the box inside, time would grow by a factor per level, and
/// remembered results would not help. The sizes here are all different, as the
/// padding and the part do not commute.
#[test]
fn nested_containers_are_not_laid_out_exponentially_often() {
    let count = |style: &str, before: &str, n: usize| {
        let open = format!("<div style='{style}'>{before}").repeat(n);
        let close = "</div>".repeat(n);
        crate::engine::LAID.with(|n| n.set(0));
        page(&format!(
            "<div style='display:grid;align-items:start;width:1000000px;height:1000000px'>\
             {open}<b style='width:5px;height:5px'></b>{close}</div>"
        ));
        crate::engine::LAID.with(|n| n.get())
    };
    let gone = "<i style='visibility:collapse;flex:1'></i>";
    let mut slow = Vec::new();
    for (style, before) in [
        // Twice for the rows, with a height that comes from the least one.
        ("display:grid;align-items:start;min-height:99%;grid-template-rows:99%;padding:1px", ""),
        ("display:grid;align-items:start;min-height:99%;grid-template-rows:.9fr;padding:1px", ""),
        ("display:grid;align-items:start;min-height:99%;row-gap:9%;padding:1px", "<i></i>"),
        // Twice for the struts.
        ("display:flex;flex:1;padding:1px", gone),
        ("display:flex;flex:1;flex-direction:column;height:99%;padding:1px", gone),
        ("display:flex;flex:1;flex-wrap:wrap;padding:1px", gone),
        // First as high as they are, and then as high as they have to be.
        ("display:grid;row-gap:9%;padding:1px", "<i></i>"),
        ("display:grid;grid-template-rows:.9fr;padding:1px", "<i></i>"),
        // Only `taffy` decides how often.
        ("display:grid;grid-template-rows:99%;padding:1px", ""),
        ("display:grid;height:99%;grid-template-rows:99%;padding:1px", ""),
        ("display:grid;height:99%;grid-template:1fr/1fr;padding:1px", ""),
        ("display:grid;height:99%;grid-template:minmax(9%,1fr)/minmax(9%,1fr);padding:1px", ""),
        ("display:grid;justify-items:start;grid-template-columns:99%;padding:1px", ""),
        ("display:grid;justify-items:start;width:99%;grid-template-columns:99%;padding:1px", ""),
        ("display:grid;height:99%;aspect-ratio:1;padding:1px", ""),
        ("display:grid;justify-items:start;height:99%;aspect-ratio:1;grid-template:99%/auto;padding:1px", ""),
        ("display:flex;flex:1;flex-direction:column;min-height:99%;padding:1px", ""),
        ("display:flex;flex-wrap:wrap;height:99%;padding:1px", ""),
        ("display:flex;height:99%;aspect-ratio:1;padding:1px", ""),
        ("display:grid;align-items:baseline;min-height:99%;grid-template-rows:99%;padding:1px", "a"),
        ("display:grid-lanes;height:99%;grid-template-columns:99%;padding:1px", ""),
    ] {
        let all = [4, 8, 16].map(|n| count(style, before, n));
        // 65,536 is what doubling leads to. With 8 of them there are 256 for
        // each of the others, and some more.
        if all[2] > 20_000 {
            slow.push(format!("{all:?} {style}"));
        }
    }
    assert!(slow.is_empty(), "{}", slow.join("\n"));
}

/// Rows of `50% 50%` in the innermost of many grids.
const HALVES: &str = "<div><div style='display:grid;grid-template-rows:50% 50%'>\
    <i style='height:40px'></i><b id=x style='height:10px'></b></div></div>";

/// Percentages lead to a second layout only where the height is not known.
#[test]
fn grids_with_a_height_do_not_count() {
    let y = |style: &str, n: usize| {
        let open = format!("<div style='display:grid;{style}'>").repeat(n);
        page(&format!("{open}{HALVES}")).rect("x").y
    };
    for n in [1, 8, 9, 30] {
        assert_eq!(y("height:900px;grid-template-rows:100%", n), 25.0, "{n}");
    }
    let auto = "align-items:start;grid-template-rows:100%";
    assert_eq!((y(auto, 7), y(auto, 8), y(auto, 30)), (25.0, 40.0, 40.0));
}

/// What is remembered is only true with as many containers around, and an
/// update has to say the same as a new page.
#[test]
fn updates_around_and_inside_of_many_containers() {
    let at = |live: &Live, id: &str| {
        let mut all = live.doc.descendants(live.doc.root());
        all.find(|n| live.doc.attr_by_name(*n, "id") == Some(id))
            .unwrap()
    };
    let set = |live: &mut Live, id: &str, style: &str| {
        let n = at(live, id);
        live.change(|doc| {
            let c = StyleChange::attribute(doc, n, "style");
            doc.set_attr(n, "style", style).unwrap();
            vec![c]
        });
        assert_eq!(live.difference(), None, "{id}: {style}");
    };
    let fixed = "display:grid;height:900px;grid-template-rows:100%";
    let auto = "display:grid;align-items:start;grid-template-rows:100%";
    for around in [fixed, auto] {
        let open = format!("<div style='{around}'>").repeat(7);
        let mut live = Live::new(&format!(
            "<div id=a style='{fixed}'>{open}<div><p id=p>x</p><section>{HALVES}</section>\
             <span style='display:inline-grid;grid-template-rows:50% 50%'>\
             <i style='height:40px'></i><u style='height:10px'></u></span></div>"
        ));
        for _ in 0..2 {
            set(&mut live, "a", auto);
            set(&mut live, "a", fixed);
            set(
                &mut live,
                "a",
                "display:grid;height:900px;grid-template-rows:900px",
            );
        }
        // Something inside is laid out without what is around it.
        set(&mut live, "a", auto);
        set(&mut live, "p", "display:grid;grid-template-rows:50% 50%");
        set(&mut live, "p", "height:30px");
        set(
            &mut live,
            "p",
            "display:grid;grid-template-rows:.5fr;row-gap:10%",
        );
    }
}

/// Every subgrid has all lines of the grid around it for itself.
#[test]
fn very_many_lines_of_subgrids() {
    let sub = |id: &str, inside: &str| {
        format!(
            "<div id={id} style='grid-column:1/-1;display:grid;\
             grid-template-columns:subgrid'>{inside}</div>"
        )
    };
    let html = format!(
        "<div style='display:grid;width:4000px;gap:0 1px;\
         grid-template-columns:repeat(1000,1px 1px 1px 1px)'>{}{}{}</div>",
        sub("a", "<b id=x style='grid-column:-2'></b>"),
        // An empty `id=` would take the style for its value.
        sub("e", "").repeat(500),
        sub(
            "z",
            "<b id=y style='grid-column:3'></b><b id=v style='grid-column:-2'></b>"
        )
    );
    let p = page(&html);
    let shared = &p.out.tree.shared;
    let lines: usize = (shared.values())
        .filter_map(|s| s.columns.as_ref())
        .map(|l| l.sizes.len())
        .sum();
    // There is less room in tests. Some always have a few.
    assert!((50_000..=110_000).contains(&lines), "{lines}");
    assert!(p.out.tree.memory() > lines * 28);
    // The first ones are whole. In the others the last track is the rest.
    assert_eq!((p.rect("x").x, p.rect("x").width), (7_998.0, 1.0));
    assert_eq!((p.rect("y").x, p.rect("y").width), (4.0, 1.0));
    assert_eq!((p.rect("v").x, p.rect("v").width), (30.0, 7_969.0));
    assert_eq!(p.rect("a").width, p.rect("z").width);
}

/// Lines that a page asks for end at 1,000, but not the tracks that there are.
#[test]
fn stand_ins_behind_a_thousand_tracks() {
    let html = "<div style='display:grid-lanes;width:0;\
                grid-template-columns:repeat(1000,auto) repeat(500,auto)'>\
                <div style='display:grid;grid-template-columns:subgrid'>\
                <b style='width:7px'></b></div>\
                <b id=x style='grid-column:-2'></b></div>";
    assert_eq!(page(html).rect("x").x, 1_499.0 * 7.0);
}

/// Updates add up: what they leave behind is only gone with a new page.
#[test]
fn text_from_the_style_in_many_updates() {
    let long = "abc ".repeat(12_000);
    let items = "<p>x</p>".repeat(60);
    let mut live = Live::new(&format!(
        "<style>.a::before{{content:'{long}'}}</style><div>{items}</div>"
    ));
    let all = live.doc.descendants(live.doc.root());
    let all: Vec<NodeId> = all.filter(|n| live.doc.tag_name(*n) == Some("p")).collect();
    let set = |live: &mut Live, p: NodeId, class: &str| {
        live.change(|doc| {
            let c = StyleChange::attribute(doc, p, "class");
            doc.set_attr(p, "class", class).unwrap();
            vec![c]
        });
        assert!(live.page.tree.text.len() < 2 * MAX_MADE + 1_000);
        assert!(live.page.tree.made <= MAX_MADE);
    };
    // The same one again and again is always whole.
    for i in 0..40 {
        set(&mut live, all[0], ["a", ""][i % 2]);
        assert_eq!(live.difference(), None, "{i}");
    }
    for p in all {
        set(&mut live, p, "a");
    }
}

/// Grids with few enough tracks one by one.
#[test]
fn some_tracks_in_very_many_grids() {
    let grid = "<div style='display:grid;grid-template-columns:repeat(450,1px)'></div>";
    let p = page(&grid.repeat(3_000));
    let t = &p.out.tree;
    let all: usize = t.grids.values().map(|g| g.1 as usize).sum();
    assert_eq!(all, t.kept);
    // There is less room in tests.
    assert!((799_000..=800_000).contains(&all), "{all}");
}

/// Containers with few enough items one by one.
#[test]
fn many_containers_to_balance() {
    let flex = |id: &str| {
        let items = "<i style='flex:none;width:30px;height:9px'></i>".repeat(2_496);
        format!(
            "<div style='display:flex;flex-wrap:balance;width:100px'>{items}\
             <i id={id} style='flex:none;width:30px;height:9px'></i></div>"
        )
    };
    // 2,497 are one more than fill lines of three.
    let few = "<div style='display:flex;flex-wrap:balance;width:100px'>\
               <b style='width:30px'></b><b style='width:30px'></b>\
               <b style='width:30px'></b><b id=few style='width:30px'></b></div>";
    let p = page(&format!("{}{}{few}", flex("a"), flex("b")));
    let y = |id: &str| p.rect(id).y;
    // Both have as many lines, but the last one of the second has one item.
    assert_eq!(y("b") - y("a"), 833.0 * 9.0);
    assert!(p.rect("a").x > 0.0);
    assert_eq!(p.rect("b").x, 0.0);
    // Those with few items always are.
    assert_eq!(p.rect("few").x, 30.0);
}

/// Every element looks through the counters around it.
#[test]
fn many_elements_that_look_for_counters() {
    let set: String = (0..5_000).map(|i| format!("c{i} ")).collect();
    let html = |set: &str| {
        format!(
            "<style>p{{counter-increment:c0}}p::before{{content:counter(c0) ' '}}</style>\
             <div style='counter-reset:{set}'>{}</div>",
            "<p>x</p>".repeat(3_000)
        )
    };
    // With few of them all count.
    let p = page(&html("c0 c1 c2"));
    assert!(p.out.tree.text.contains("3000 x"));
    // Setting up so many is 25 million already, and there is less room in tests.
    let p = page(&html(&set));
    assert!(p.out.tree.text.ends_with("0 x") && !p.out.tree.text.contains("3000 x"));
}
