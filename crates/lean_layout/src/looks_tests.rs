//! What few pages set about the look of text; see `looks.rs`.

use lean_dom::NodeId;
use lean_paint::{Color, Command, FontFeature, PositionedGlyph, Rect};
use lean_style::StyleChange;

use crate::random::Live;
use crate::tests::{fonts, page, Page};

/// The width of a text with some style.
fn width(style: &str, text: &str) -> f32 {
    let html = format!("<span id=a style='font-size:100px;{style}'>{text}</span>");
    page(&html).rect("a").width
}

fn glyphs(p: &Page) -> Vec<Vec<PositionedGlyph>> {
    let list = p.paint();
    list.text_runs()
        .iter()
        .map(|r| list.glyphs(r).to_vec())
        .collect()
}

#[test]
fn features_change_what_is_measured_and_painted() {
    let font = "font-family:Helvetica;";
    let plain = width(font, "AVAVA To.");
    for off in ["font-kerning:none", "font-feature-settings:\"kern\" 0"] {
        let without = width(&format!("{font}{off}"), "AVAVA To.");
        assert!(without > plain + 10.0, "{off}: {without} and {plain}");
        // Painting goes by the same widths.
        let html = format!("<p style='{font}'>AV</p><p style='{font}{off}'>AV</p>");
        let g = glyphs(&page(&html));
        assert_ne!(g[0], g[1], "{off}");
    }
    let on = width(
        &format!("{font}font-kerning:none;font-feature-settings:\"kern\""),
        "AVAVA To.",
    );
    assert_eq!(on, plain);
}

#[test]
fn ligatures_come_and_go() {
    let count = |style: &str| -> usize {
        let html = format!("<p style='font-family:Hoefler Text;{style}'>first");
        glyphs(&page(&html)).iter().map(Vec::len).sum()
    };
    assert_eq!(count(""), 4);
    assert_eq!(count("font-variant-ligatures:none"), 5);
    assert_eq!(count("font-variant-ligatures:no-common-ligatures"), 5);
    assert_eq!(
        count("letter-spacing:1px;font-variant-ligatures:common-ligatures"),
        5
    );
    assert_eq!(
        count("font-variant-ligatures:none;font-feature-settings:\"liga\""),
        4
    );
}

#[test]
fn later_properties_win() {
    let features = |css: &str| {
        let p = page(&format!("<p style='{css}'>x"));
        let all = p.out.styles.iter().map(|s| crate::looks::features(&s.text));
        all.max_by_key(|f| f.len()).unwrap_or_default()
    };
    let f = |tag: &[u8; 4], value| FontFeature { tag: *tag, value };
    assert!(features("color:red").is_empty());
    assert_eq!(
        *features("text-rendering:optimizeSpeed;font-feature-settings:\"liga\""),
        [f(b"clig", 0), f(b"kern", 0), f(b"liga", 1), f(b"vkrn", 0)]
    );
    assert!(features("caret-color:red").is_empty());
    assert_eq!(
        *features("font-variant-numeric:tabular-nums slashed-zero;font-feature-settings:\"ss01\" 2,\"zero\" 0"),
        [f(b"ss01", 2), f(b"tnum", 1), f(b"zero", 0)]
    );
    assert_eq!(
        *features("font-variant-east-asian:jis78 ruby;font-variant-ligatures:no-contextual"),
        [f(b"calt", 0), f(b"jp78", 1), f(b"ruby", 1)]
    );
    // Small capitals are made, unless the page does not want that.
    assert!(features("font-variant-caps:all-small-caps").is_empty());
    assert_eq!(
        *features("font-variant:all-small-caps historical-forms;font-synthesis:none"),
        [f(b"c2sc", 1), f(b"hist", 1), f(b"smcp", 1)]
    );
    assert_eq!(*features("font-variant-caps:titling-caps"), [f(b"titl", 1)]);
}

#[test]
fn axes_make_other_instances() {
    let font = "font-family:system-ui;";
    let set = |v: &str| width(&format!("{font}font-variation-settings:{v}"), "Hamburg");
    let plain = width(font, "Hamburg");
    let bold = width(&format!("{font}font-weight:700"), "Hamburg");
    assert_eq!(set("\"wght\" 700"), bold);
    assert_eq!(set("\"wght\" 400, \"none\" 3"), plain);
    assert_ne!(plain, bold);
    // Far outside of what the font has.
    assert!(set("\"wght\" 1e30") > bold);
    // Small letters are wider in fonts that have an axis for the size.
    let small = width(&format!("{font}font-size:12px"), "Hamburg");
    let same = width(
        &format!("{font}font-size:12px;font-optical-sizing:none"),
        "Hamburg",
    );
    let set = width(
        &format!("{font}font-size:12px;font-variation-settings:\"opsz\" 12"),
        "Hamburg",
    );
    assert_ne!(small, same);
    assert_ne!(set, same);
}

#[test]
fn thousands_of_settings_cost_little() {
    let start = std::time::Instant::now();
    let tag = |i: usize| {
        let c = |n: usize| char::from(b'a' + (i / n % 26) as u8);
        format!("\"{}{}{}{}\" {i}", c(17576), c(676), c(26), c(1))
    };
    let all: Vec<_> = (0..20_000).map(tag).collect();
    let words: String = (0..2000).map(|i| format!("w{i} ")).collect();
    let p = page(&format!(
        "<p style='font-feature-settings:{};font-variation-settings:{}'>{words}",
        all.join(","),
        all.join(","),
    ));
    // One instance of a font for each.
    let html: String = (0..6000)
        .map(|i| {
            format!(
                "<i style='font:20px system-ui;font-variation-settings:\"wght\" {}.5'>a</i>",
                i / 8
            )
        })
        .collect();
    let q = page(&html);
    assert!(!p.paint().is_empty() && !q.paint().is_empty());
    let limit = if cfg!(debug_assertions) { 60 } else { 6 };
    assert!(start.elapsed().as_secs() < limit, "{:?}", start.elapsed());
}

#[test]
fn text_without_them_is_as_before() {
    let html = "<p>Text <b>bold</b></p><p style='caret-color:red'>Text <b>bold</b></p>";
    let p = page(html);
    let list = p.paint();
    let runs: Vec<_> = list.text_runs().iter().map(|r| (r.font, r.size)).collect();
    let half = runs.len() / 2;
    assert_eq!(runs[..half], runs[half..]);
    assert!(list
        .commands()
        .iter()
        .all(|c| matches!(c, Command::TextRun(_) | Command::FillRect(..))));
}

/// The offset and `skip_ink` of all lines, in the order they are painted.
fn underlines(html: &str) -> Vec<(Option<f32>, bool)> {
    let list = page(html).paint();
    let all = list.text_runs().iter().filter_map(|r| list.decoration(r));
    all.map(|d| (d.offset, d.skip_ink)).collect()
}

#[test]
fn underlines_are_moved() {
    let u = |css: &str| {
        underlines(&format!(
            "<p style='font-size:20px;text-decoration:underline;{css}'>x"
        ))[0]
    };
    assert_eq!(u(""), (None, true));
    assert_eq!(u("text-decoration-skip-ink:none"), (None, false));
    assert_eq!(u("text-underline-offset:3px"), (Some(3.0), true));
    assert_eq!(u("text-underline-offset:25%"), (Some(5.0), true));
    assert_eq!(u("text-underline-offset:-0.1em"), (Some(-2.0), true));
    assert_eq!(u("text-underline-offset:1e30px").0, Some(10_000.0));
    let (below, more) = (
        u("text-underline-position:under"),
        u("text-underline-position:under;text-underline-offset:4px"),
    );
    assert_eq!(more.0, below.0.map(|b| b + 4.0));
    let (font, more) = (
        u("text-underline-offset:0"),
        u("text-underline-position:from-font;text-underline-offset:0"),
    );
    assert!(more.0 > font.0);
    // It is the element with the line that says where that is.
    let html = "<p style='text-decoration:underline;text-underline-offset:9px'><b style='text-underline-offset:1px'>x</b>";
    assert_eq!(underlines(html), [(Some(9.0), true)]);
}

#[test]
fn letters_have_colours_of_their_own() {
    let runs = |css: &str| -> Vec<(Color, f32)> {
        let list = page(&format!("<p style='color:rgb(1,2,3);{css}'>x")).paint();
        list.text_runs()
            .iter()
            .map(|r| (r.color, r.stroke))
            .collect()
    };
    let (own, red) = (Color::rgb(1, 2, 3), Color::rgb(255, 0, 0));
    assert_eq!(runs(""), [(own, 0.0)]);
    assert_eq!(runs("-webkit-text-fill-color:red"), [(red, 0.0)]);
    assert_eq!(
        runs("-webkit-text-stroke:2px red"),
        [(own, 0.0), (red, 2.0)]
    );
    assert_eq!(runs("-webkit-text-stroke:2px"), [(own, 0.0), (own, 2.0)]);
    assert_eq!(runs("-webkit-text-stroke:2px transparent"), [(own, 0.0)]);
    // Lines have the colour of the text.
    let list =
        page("<p style='color:rgb(1,2,3);-webkit-text-fill-color:red;text-decoration:underline'>x")
            .paint();
    let line = list
        .text_runs()
        .iter()
        .find_map(|r| list.decoration(r))
        .unwrap();
    assert_eq!(line.color, own);
}

#[test]
fn what_is_far_from_its_text_is_painted() {
    for (css, down) in [
        (
            "text-decoration:underline;text-underline-offset:900px",
            910.0,
        ),
        ("-webkit-text-stroke:900px red", 300.0),
    ] {
        for inside in [
            "x",
            "<div><i>x</i></div>",
            "<span style='text-underline-offset:auto'>x</span>",
        ] {
            let p = page(&format!("<div style='height:20px'><div style='{css}'>{inside}</div></div><p style='height:3000px'>"));
            let all = p
                .out
                .display_list(&crate::tests::fonts(), Rect::new(0.0, down, 100.0, 20.0));
            assert!(!all.text_runs().is_empty(), "{css} {inside}");
        }
    }
}

#[test]
fn a_repaint_finds_out_what_is_far_away() {
    let html = "<!DOCTYPE html><style>*{margin:0}</style><div style='height:20px'><div id=a>x</div></div><p style='height:3000px'>";
    let far = "text-decoration:underline;text-underline-offset:900px";
    let mut live = Live::new(html);
    let root = live.doc.document_element().unwrap();
    let a = live
        .doc
        .descendants(root)
        .find(|n| live.doc.id(*n).is_some())
        .unwrap();
    for (css, seen) in [
        ("text-decoration:underline", false),
        (far, true),
        ("color:red", false),
        (far, true),
    ] {
        live.change(|doc| {
            let change = StyleChange::attribute(doc, a, "style");
            doc.set_attr(a, "style", css).unwrap();
            vec![change]
        });
        let view = Rect::new(0.0, 900.0, 100.0, 30.0);
        let list = live.page.display_list(&crate::tests::fonts(), view);
        assert_eq!(!list.text_runs().is_empty(), seen, "{css}");
        assert_eq!(live.difference(), None);
    }
}

/// The fragments of `#a`: x, width and the text of its line.
fn pieces(p: &Page) -> Vec<(f32, f32)> {
    let t = &p.out.tree;
    let all = t
        .frags
        .iter()
        .filter(|f| f.kind == crate::boxes::FragKind::Box);
    all.map(|f| (f.x, f.w)).collect()
}

#[test]
fn each_line_has_all_edges_of_a_cloned_box() {
    let html = |css: &str, text: &str| {
        page(&format!(
            "<div style='width:200px'><b id=a style='font:20px sans-serif;background:red;padding:0 30px;margin:0 5px;{css}'>{text}</b></div>"
        ))
    };
    let clone = "-webkit-box-decoration-break:clone";
    let text = "some words that need a few lines to fit in here";
    let (cut, all) = (pieces(&html("", text)), pieces(&html(clone, text)));
    assert!(all.len() > cut.len(), "{cut:?} {all:?}");
    assert!(
        all.iter().all(|f| f.0 == 5.0 && f.1 > 60.0 && f.1 <= 190.0),
        "{all:?}"
    );
    // The text starts after the padding, on the lines after a break too.
    let p = html(clone, "one<br>two");
    let xs: Vec<f32> = p
        .out
        .tree
        .frags
        .iter()
        .filter(|f| f.kind == crate::boxes::FragKind::Text)
        .map(|f| f.x)
        .collect();
    assert_eq!(xs, [35.0, 35.0]);
    assert_eq!(pieces(&p).len(), 2);
    // One line is the same.
    assert_eq!(pieces(&html(clone, "one")), pieces(&html("", "one")));
    // The narrowest and the widest it can be.
    for (words, how) in [
        ("wwwwwww wwwwwww", "min-content"),
        ("wwwwww<br>wwwwww", "max-content"),
    ] {
        let of = |css: &str| {
            page(&format!(
                "<div id=a style='width:{how}'><b style='padding:0 30px;{css}'>{words}</b></div>"
            ))
            .rect("a")
            .width
        };
        let word = page(&format!(
            "<b id=a>{}</b>",
            &words[..words.find([' ', '<']).unwrap()]
        ))
        .rect("a")
        .width;
        assert!(
            (of(clone) - word - 60.0).abs() < 0.1,
            "{how}: {} {word}",
            of(clone)
        );
        assert!((of("") - word - 30.0).abs() < 0.1, "{how}: {}", of(""));
    }
    // From right to left, inside of each other and without room for any of it.
    for text in ["\u{5d0}\u{5d1} abc \u{5d2}\u{5d3} def \u{5d4}\u{5d5} ghi", "a <i style='border:9px solid;box-decoration-break:clone'>b c d e f g h i j k l m n o p</i>"] {
        for css in ["direction:rtl", "padding:0 300px", "word-break:break-all"] {
            let p = html(&format!("{clone};{css}"), text);
            let t = &p.out.tree;
            for l in t.lines.iter() {
                let frags = t.frags_of(l);
                let Some(b) = frags.iter().find(|f| f.kind == crate::boxes::FragKind::Box) else { continue };
                for f in frags.iter().filter(|f| f.kind == crate::boxes::FragKind::Text && f.w > 0.0) {
                    assert!(f.x >= b.x + 29.9 && f.x + f.w <= b.x + b.w - 29.9, "{css} {text}: {f:?} in {b:?}");
                }
            }
        }
    }
}

/// The commands of a box with a style, as text.
fn commands(css: &str) -> Vec<String> {
    let list = page(&format!(
        "<div id=a style='width:100px;height:60px;{css}'></div>"
    ))
    .paint();
    let all = list.commands().iter().map(|c| format!("{c:?}"));
    all.collect()
}

#[test]
fn layers_of_a_background_are_mixed() {
    let two = "background:linear-gradient(red,blue),linear-gradient(blue,red),lime;";
    let count =
        |css: &str, what: &str| commands(css).iter().filter(|c| c.starts_with(what)).count();
    assert_eq!(count(two, "PushBlend"), 0);
    assert_eq!(
        count(&format!("{two}background-blend-mode:normal"), "PushBlend"),
        0
    );
    // One around all of them, and one for each that is mixed.
    assert_eq!(
        count(&format!("{two}background-blend-mode:multiply"), "PushBlend"),
        3
    );
    assert_eq!(
        count(
            &format!("{two}background-blend-mode:normal,screen"),
            "PushBlend"
        ),
        2
    );
    assert_eq!(
        count(
            &format!("{two}background-blend-mode:normal,screen"),
            "PopLayer"
        ),
        2
    );
    assert_eq!(
        count("background:red;background-blend-mode:multiply", "PushBlend"),
        0
    );
    // Thousands of layers do not get thousands of surfaces.
    let many = vec!["linear-gradient(red,blue)"; 3000].join(",");
    assert!(
        count(
            &format!("background:{many};background-blend-mode:screen"),
            "PushBlend"
        ) < 70
    );
}

#[test]
fn borders_are_cut_out_of_pictures() {
    let picture =
        "border:10px solid red;border-image-source:url(a-30x30.png);border-image-slice:10;";
    let list = |css: &str| {
        page(&format!(
            "<div style='width:100px;height:60px;{picture}{css}'></div>"
        ))
        .paint()
    };
    let of = |css: &str| -> Vec<(Rect, Option<Rect>)> {
        let list = list(css);
        assert!(!list
            .commands()
            .iter()
            .any(|c| matches!(c, Command::Border(_))));
        let tiled = list.tiled_images().iter().map(|t| (t.tiling.tile, t.src));
        list.images()
            .iter()
            .map(|i| (i.dest, i.src))
            .chain(tiled)
            .collect()
    };
    let r = |x, y, w, h| Rect::new(x, y, w, h);
    let has = |all: &[(Rect, Option<Rect>)], dest, src| {
        let near = |a: Rect, b: Rect| {
            [a.x - b.x, a.y - b.y, a.width - b.width, a.height - b.height]
                .iter()
                .all(|d| d.abs() < 0.01)
        };
        assert!(
            all.iter()
                .any(|(d, s)| near(*d, dest) && near(s.unwrap(), src)),
            "{dest:?} {src:?} in {all:?}"
        );
    };
    let all = of("");
    assert_eq!(all.len(), 8);
    has(&all, r(0.0, 0.0, 10.0, 10.0), r(0.0, 0.0, 10.0, 10.0));
    has(&all, r(110.0, 70.0, 10.0, 10.0), r(20.0, 20.0, 10.0, 10.0));
    has(&all, r(10.0, 0.0, 100.0, 10.0), r(10.0, 0.0, 10.0, 10.0));
    has(&all, r(0.0, 10.0, 10.0, 60.0), r(0.0, 10.0, 10.0, 10.0));
    // The middle, too.
    let all = of("border-image-slice:10 fill");
    assert_eq!(all.len(), 9);
    has(&all, r(10.0, 10.0, 100.0, 60.0), r(10.0, 10.0, 10.0, 10.0));
    // Widths and what sticks out.
    let all = of("border-image-width:2;border-image-outset:5px");
    has(&all, r(-5.0, -5.0, 20.0, 20.0), r(0.0, 0.0, 10.0, 10.0));
    has(&all, r(105.0, 65.0, 20.0, 20.0), r(20.0, 20.0, 10.0, 10.0));
    let all = of("border-image-width:auto");
    has(&all, r(0.0, 0.0, 10.0, 10.0), r(0.0, 0.0, 10.0, 10.0));
    // Too wide for the box: all are made smaller, by the same factor.
    let all = of("border-image-width:80px");
    has(&all, r(0.0, 0.0, 40.0, 40.0), r(0.0, 0.0, 10.0, 10.0));
    // Tiles: 100 px have room for ten.
    has(
        &of("border-image-repeat:round;border-width:7px"),
        r(7.0, 0.0, 100.0 / 14.0, 7.0),
        r(10.0, 0.0, 10.0, 10.0),
    );
    has(
        &of("border-image-repeat:repeat"),
        r(55.0, 0.0, 10.0, 10.0),
        r(10.0, 0.0, 10.0, 10.0),
    );
    let gap = 2.0 / 15.0;
    has(
        &of("border-image-repeat:space;border-width:7px"),
        r(7.0 + gap, 0.0, 7.0, 7.0),
        r(10.0, 0.0, 10.0, 10.0),
    );
    // Without the picture there are the usual lines.
    let missing = list("border-image-source:url(none)");
    assert!(missing
        .commands()
        .iter()
        .any(|c| matches!(c, Command::Border(_))));
}

#[test]
fn pictures_of_borders_are_painted_where_they_stick_out() {
    let html = "<div style='height:20px'><div style='height:9px;width:9px;border:1px solid;border-image:linear-gradient(red,blue) 1/9px/900px'></div></div><p style='height:3000px'>";
    let p = page(html);
    let list = p
        .out
        .display_list(&crate::tests::fonts(), Rect::new(0.0, 890.0, 100.0, 30.0));
    assert!(!list.any_gradients().is_empty() || !list.gradients().is_empty());
    // On a line, and a million times.
    let p = page("<span style='border-image:url(a-30x30.png) 1/9px/3px repeat'>x</span><div style='height:1px;width:1000000px;border:1px solid;border-image:url(a-3000x3000.png) 1000/1px repeat'>");
    let list = p.paint();
    // There is no room between the corners of the first.
    assert_eq!(list.tiled_images().len() + list.images().len(), 6 + 8);
}

#[test]
fn clipped_boxes_may_show_more_around_them() {
    let clip = |css: &str| {
        let html = format!("<div style='width:100px;height:60px;border:5px solid;padding:10px;{css}'><p style='width:900px;height:900px;margin:0;background:red'></p></div>");
        let list = page(&html).paint();
        let of = |c: Command| match c {
            Command::PushClipRect(r) => Some(r),
            _ => None,
        };
        list.commands().iter().cloned().find_map(of)
    };
    let r = |x, y, w, h| Some(Rect::new(x, y, w, h));
    assert_eq!(clip("overflow:clip"), r(5.0, 5.0, 120.0, 80.0));
    assert_eq!(
        clip("overflow:clip;overflow-clip-margin:20px"),
        r(-15.0, -15.0, 160.0, 120.0)
    );
    assert_eq!(
        clip("overflow:clip;overflow-clip-margin:content-box"),
        r(15.0, 15.0, 100.0, 60.0)
    );
    assert_eq!(
        clip("overflow:clip;overflow-clip-margin:border-box 3px"),
        r(-3.0, -3.0, 136.0, 96.0)
    );
    assert_eq!(
        clip("contain:paint;overflow-clip-margin:20px"),
        r(-15.0, -15.0, 160.0, 120.0)
    );
    // Not where something can be scrolled.
    assert_eq!(
        clip("overflow:hidden;overflow-clip-margin:20px"),
        r(5.0, 5.0, 120.0, 80.0)
    );
}

#[test]
fn what_a_clip_margin_shows_is_painted_from_afar() {
    let html = |css: &str| {
        format!("<div style='width:50px;height:20px;overflow:clip;overflow-clip-margin:{css}'><p style='height:5000px;margin:0;background:red'></p></div><p style='height:3000px'>")
    };
    let seen = |css: &str, y: f32| {
        let p = page(&html(css));
        let list = p
            .out
            .display_list(&crate::tests::fonts(), Rect::new(0.0, y, 100.0, 30.0));
        list.commands().len() > 2
    };
    assert!(seen("400px", 380.0));
    assert!(!seen("400px", 480.0));
    assert!(!seen("0px", 380.0));
}

#[test]
fn empty_parts_of_cloned_boxes_have_no_line() {
    let high = |inside: &str| {
        let p = page(&format!("<div id=a><span style='border:9px solid;box-decoration-break:clone'>a<div style='height:50px'></div>{inside}<div style='height:50px'></div>c</span></div>"));
        p.rect("a").height
    };
    let without = high("");
    assert_eq!(high("<b></b>"), without);
    assert!(high("<b>x</b>") > without + 5.0);
}

/// Size, colour, and whether there is a line, of all texts.
fn hints(list: &lean_paint::DisplayList) -> Vec<(f32, [u8; 4], bool)> {
    let all = list.text_runs().iter();
    all.map(|r| {
        let c = r.color;
        (r.size, [c.r, c.g, c.b, c.a], list.decoration(r).is_some())
    })
    .collect()
}

#[test]
fn placeholders_have_a_style() {
    let of = |css: &str, field: &str| {
        let style = format!("<style>input,textarea{{font-size:10px;color:blue}} {css}</style>");
        hints(&page(&(style + field)).paint())
    };
    let (gray, blue) = ([117, 117, 117, 255], [0, 0, 255, 255]);
    for field in ["<input placeholder=x>", "<textarea placeholder=x></textarea>"] {
        assert_eq!(of("", field), [(10.0, gray, false)]);
        let css = "::marker{color:lime} ::placeholder{color:red;font-size:2em;text-decoration:underline}";
        assert_eq!(of(css, field), [(20.0, [255, 0, 0, 255], true)]);
        let css = "::-webkit-input-placeholder{color:rgb(9,9,9);opacity:.5}";
        assert_eq!(of(css, field), [(10.0, [9, 9, 9, 128], false)]);
        for gone in ["opacity:0", "display:none", "visibility:hidden", "color:transparent"] {
            let seen = of(&format!("::placeholder{{{gone}}}"), field);
            assert!(seen.iter().all(|h| h.1[3] == 0), "{gone} {seen:?}");
        }
    }
    let red = "::placeholder{color:red}";
    assert_eq!(of(red, "<input placeholder=x value=y>"), [(10.0, blue, false)]);
    assert_eq!(of(red, "<input type=button placeholder=x value=y>").len(), 1);
    // Only of the element it is about.
    let css = "li::placeholder,li::marker{color:red} .a::placeholder{color:lime}";
    assert_eq!(of(css, "<input placeholder=x>"), [(10.0, gray, false)]);
}

/// Another look comes without anything else of the page, and goes with a value.
#[test]
fn placeholders_follow_the_rules() {
    let html = "<!DOCTYPE html><style>input{font-size:10px;color:blue} .a::placeholder{color:red}\
         .b::placeholder{opacity:.5;font-size:20px} .c{color:lime} .d::placeholder{display:none}</style>\
         <input id=x size=9 placeholder=hint>";
    let mut l = Live::new(html);
    let root = l.doc.document_element().unwrap();
    let is = |n: &NodeId| l.doc.tag(*n) == Some(lean_dom::atoms::INPUT);
    let x = l.doc.descendants(root).find(is).unwrap();
    let (gray, lime) = ([117, 117, 117, 255], [0, 255, 0, 255]);
    let steps = [
        ("class", "a", vec![(10.0, [255, 0, 0, 255], false)]),
        ("class", "b", vec![(20.0, [117, 117, 117, 128], false)]),
        ("class", "c", vec![(10.0, gray, false)]),
        ("class", "d", vec![]),
        ("class", "c", vec![(10.0, gray, false)]),
        ("value", "v", vec![(10.0, lime, false)]),
        ("class", "c a", vec![(10.0, lime, false)]),
        ("value", "", vec![(10.0, [255, 0, 0, 255], false)]),
        ("class", "", vec![(10.0, gray, false)]),
    ];
    for (name, value, want) in steps {
        l.change(|doc| {
            let c = StyleChange::attribute(doc, x, name);
            doc.set_attr(x, name, value).unwrap();
            vec![c]
        });
        assert_eq!(l.difference(), None, "{name}={value}");
        let list = l.page.display_list(&fonts(), Rect::new(0.0, 0.0, 800.0, 600.0));
        assert_eq!(hints(&list), want, "{name}={value}");
    }
}

/// Selected text is painted once more, on its own ground and in its colour.
#[test]
fn selected_text_has_a_look() {
    let html = "<!DOCTYPE html><style>body{font-size:20px;color:blue} ::selection{background:lime;color:red}\
         .n{user-select:none}</style><p>one two three</p><p class=n>none</p><p>four</p>";
    let mut p = page(html);
    let texts: Vec<NodeId> = {
        let all = p.doc.descendants(p.doc.root());
        all.filter(|n| p.doc.text(*n).is_some_and(|t| t == "one two three" || t == "four")).collect()
    };
    let at = |i: usize, offset| crate::TextPosition { node: texts[i], offset };
    let cx = lean_style::StyleContext::new(800.0, 600.0);
    let sheets = lean_style::collect_sheets(&p.doc, &cx);
    let styles = lean_style::compute_styles(&p.doc, &cx);
    let before = hints(&p.paint());
    let doc = &p.doc;
    let find = |ids: &[NodeId]| styles.selections(doc, &cx, &sheets, ids);
    let (all, plain, new) = p.out.choose(doc, &fonts(), at(0, 4), at(1, 4), find);
    assert_eq!((all.len(), plain.len(), new), (2, 0, true));
    assert_eq!(all, p.out.selection_rects(doc, &fonts(), at(0, 4), at(1, 4)));
    let list = p.out.display_list(&fonts(), Rect::new(0.0, 0.0, 800.0, 600.0));
    let red = hints(&list).iter().filter(|h| h.1 == [255, 0, 0, 255]).count();
    let blue = hints(&list).iter().filter(|h| h.1 == [0, 0, 255, 255]).count();
    // The first beside and in the selection; the last only there.
    assert_eq!((red, blue), (2, 3));
    let lime = Color::rgb(0, 255, 0);
    let ground = list.commands().iter().filter_map(|c| match c {
        Command::FillRect(r, c) if *c == lime => Some(*r),
        _ => None,
    });
    let ground: Vec<Rect> = ground.collect();
    assert_eq!(ground.len(), 2);
    for (a, b) in ground.iter().zip(&all) {
        assert!((a.x - b.x).abs() < 0.01 && (a.width - b.width).abs() < 0.01);
        assert!((a.y - b.y).abs() < 0.01 && (a.height - b.height).abs() < 0.01);
    }
    let (_, _, new) = p.out.choose(doc, &fonts(), at(0, 4), at(1, 4), find);
    assert!(!new);
    // Without a style it is for others to mark.
    let (all, plain, new) = p.out.choose(doc, &fonts(), at(0, 4), at(1, 4), |_| Vec::new());
    assert!(all == plain && new && !p.out.choose_nothing());
    assert_eq!(hints(&p.paint()), before);
}

#[test]
fn long_placeholders_end_with_dots() {
    let ends = |css: &str, field: &str| {
        let p = page(&format!("<style>input,textarea{{width:80px}} {css}</style>{field}"));
        let dots = p.out.tree.frags.iter().any(|f| f.ellipsis != crate::boxes::Dots::No);
        let id = p.out.tree.boxes.iter().position(|b| b.kind == crate::boxes::Kind::Control);
        (dots, p.out.field_room(id.unwrap() as u32).is_some())
    };
    let long = "<input placeholder='what are you looking for in this shop'>";
    assert_eq!(ends("", long), (false, true));
    assert_eq!(ends("input{text-overflow:ellipsis}", long), (true, false));
    assert_eq!(ends("::placeholder{text-overflow:ellipsis}", long), (true, false));
    let css = "input,textarea{text-overflow:ellipsis}";
    assert_eq!(ends(css, "<input placeholder=what>"), (false, false));
    // What was typed as well, unless it is being edited: `:focus` says so.
    let value = "<input value='what are you looking for in this shop'>";
    assert_eq!(ends(css, value), (true, false));
    assert_eq!(ends("input{text-overflow:clip}", value), (false, true));
    let area = "<textarea>what_are_you_looking_for_in_this_shop</textarea>";
    assert!(ends("textarea{text-overflow:'[...]';white-space:nowrap}", area).0);
    assert!(!ends("div{text-overflow:ellipsis} textarea{white-space:nowrap}", area).0);
    assert!(!ends(css, "<textarea placeholder='what are you looking for in this shop'></textarea>").0);
}
