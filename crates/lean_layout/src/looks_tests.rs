//! What few pages set about the look of text; see `looks.rs`.

use lean_paint::{Color, Command, FontFeature, PositionedGlyph, Rect};
use lean_style::StyleChange;

use crate::random::Live;
use crate::tests::{page, Page};

/// The width of a text with some style.
fn width(style: &str, text: &str) -> f32 {
    let html = format!("<span id=a style='font-size:100px;{style}'>{text}</span>");
    page(&html).rect("a").width
}

fn glyphs(p: &Page) -> Vec<Vec<PositionedGlyph>> {
    let list = p.paint();
    list.text_runs().iter().map(|r| list.glyphs(r).to_vec()).collect()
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
    let on = width(&format!("{font}font-kerning:none;font-feature-settings:\"kern\""), "AVAVA To.");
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
    assert_eq!(count("letter-spacing:1px;font-variant-ligatures:common-ligatures"), 5);
    assert_eq!(count("font-variant-ligatures:none;font-feature-settings:\"liga\""), 4);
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
    assert!(features("caret-color:red").is_empty());
    assert_eq!(
        *features("font-variant-numeric:tabular-nums slashed-zero;font-feature-settings:\"ss01\" 2,\"zero\" 0"),
        [f(b"ss01", 2), f(b"tnum", 1), f(b"zero", 0)]
    );
    assert_eq!(
        *features("font-variant-east-asian:jis78 ruby;font-variant-ligatures:no-contextual"),
        [f(b"calt", 0), f(b"jp78", 1), f(b"ruby", 1)]
    );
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
    let same = width(&format!("{font}font-size:12px;font-optical-sizing:none"), "Hamburg");
    let set = width(&format!("{font}font-size:12px;font-variation-settings:\"opsz\" 12"), "Hamburg");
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
        .map(|i| format!("<i style='font:20px system-ui;font-variation-settings:\"wght\" {}.5'>a</i>", i / 8))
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
    assert!(list.commands().iter().all(|c| matches!(c, Command::TextRun(_) | Command::FillRect(..))));
}

/// The offset and `skip_ink` of all lines, in the order they are painted.
fn underlines(html: &str) -> Vec<(Option<f32>, bool)> {
    let list = page(html).paint();
    let all = list.text_runs().iter().filter_map(|r| list.decoration(r));
    all.map(|d| (d.offset, d.skip_ink)).collect()
}

#[test]
fn underlines_are_moved() {
    let u = |css: &str| underlines(&format!("<p style='font-size:20px;text-decoration:underline;{css}'>x"))[0];
    assert_eq!(u(""), (None, true));
    assert_eq!(u("text-decoration-skip-ink:none"), (None, false));
    assert_eq!(u("text-underline-offset:3px"), (Some(3.0), true));
    assert_eq!(u("text-underline-offset:25%"), (Some(5.0), true));
    assert_eq!(u("text-underline-offset:-0.1em"), (Some(-2.0), true));
    assert_eq!(u("text-underline-offset:1e30px").0, Some(10_000.0));
    let (below, more) = (u("text-underline-position:under"), u("text-underline-position:under;text-underline-offset:4px"));
    assert_eq!(more.0, below.0.map(|b| b + 4.0));
    let (font, more) = (u("text-underline-offset:0"), u("text-underline-position:from-font;text-underline-offset:0"));
    assert!(more.0 > font.0);
    // It is the element with the line that says where that is.
    let html = "<p style='text-decoration:underline;text-underline-offset:9px'><b style='text-underline-offset:1px'>x</b>";
    assert_eq!(underlines(html), [(Some(9.0), true)]);
}

#[test]
fn letters_have_colours_of_their_own() {
    let runs = |css: &str| -> Vec<(Color, f32)> {
        let list = page(&format!("<p style='color:rgb(1,2,3);{css}'>x")).paint();
        list.text_runs().iter().map(|r| (r.color, r.stroke)).collect()
    };
    let (own, red) = (Color::rgb(1, 2, 3), Color::rgb(255, 0, 0));
    assert_eq!(runs(""), [(own, 0.0)]);
    assert_eq!(runs("-webkit-text-fill-color:red"), [(red, 0.0)]);
    assert_eq!(runs("-webkit-text-stroke:2px red"), [(own, 0.0), (red, 2.0)]);
    assert_eq!(runs("-webkit-text-stroke:2px"), [(own, 0.0), (own, 2.0)]);
    assert_eq!(runs("-webkit-text-stroke:2px transparent"), [(own, 0.0)]);
    // Lines have the colour of the text.
    let list = page("<p style='color:rgb(1,2,3);-webkit-text-fill-color:red;text-decoration:underline'>x").paint();
    let line = list.text_runs().iter().find_map(|r| list.decoration(r)).unwrap();
    assert_eq!(line.color, own);
}

#[test]
fn what_is_far_from_its_text_is_painted() {
    for (css, down) in [
        ("text-decoration:underline;text-underline-offset:900px", 910.0),
        ("-webkit-text-stroke:900px red", 300.0),
    ] {
        for inside in ["x", "<div><i>x</i></div>", "<span style='text-underline-offset:auto'>x</span>"] {
            let p = page(&format!("<div style='height:20px'><div style='{css}'>{inside}</div></div><p style='height:3000px'>"));
            let all = p.out.display_list(&crate::tests::fonts(), Rect::new(0.0, down, 100.0, 20.0));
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
    let a = live.doc.descendants(root).find(|n| live.doc.id(*n).is_some()).unwrap();
    for (css, seen) in [("text-decoration:underline", false), (far, true), ("color:red", false), (far, true)] {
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
