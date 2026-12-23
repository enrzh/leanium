//! Text in SVG images, with the fonts of the system. Boxes around the ink are
//! compared, not single pixels.

use lean_paint::*;

struct Page {
    fonts: FontContext,
    images: ImageStore,
}

/// Left, top, right and bottom of the pixels that are not white.
type Ink = Option<[u32; 4]>;

impl Page {
    fn new() -> Self {
        Self {
            fonts: FontContext::new(),
            images: ImageStore::default(),
        }
    }

    fn pixels(&self, id: ImageId, scale: f32) -> Pixmap {
        let mut list = DisplayList::new();
        list.image(
            id,
            Rect::new(0.0, 0.0, 200.0, 100.0),
            None,
            Sampling::Smooth,
        );
        let side = |v: f32| (v * scale) as u32;
        let (w, h) = (side(200.0), side(100.0));
        render(&list, &self.images, &self.fonts, w, h, scale, Color::WHITE).unwrap()
    }

    fn picture(&self, body: &str) -> Pixmap {
        let text = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' \
             width='200' height='100' font-family='Helvetica, Arial, sans-serif' \
             font-size='20'>{body}</svg>"
        );
        let id = self.images.add(text.into_bytes()).unwrap();
        self.images.load_svg_fonts(id, &self.fonts);
        let p = self.pixels(id, 1.0);
        self.images.remove(id);
        p
    }

    fn ink(&self, body: &str) -> Ink {
        ink(&self.picture(body), |c| {
            c.red() < 200 || c.green() < 200 || c.blue() < 200
        })
    }

    fn has_fonts(&self) -> bool {
        !self
            .fonts
            .shape("a", &FontRequest::default(), 20.0)
            .is_empty()
    }
}

fn ink(p: &Pixmap, dark: impl Fn(tiny_skia::PremultipliedColorU8) -> bool) -> Ink {
    let mut out: Ink = None;
    for (i, c) in p.pixels().iter().enumerate() {
        if dark(*c) {
            let (x, y) = (i as u32 % p.width(), i as u32 / p.width());
            let [l, t, r, b] = out.unwrap_or([x, y, x, y]);
            out = Some([l.min(x), t.min(y), r.max(x), b.max(y)]);
        }
    }
    out
}

fn near(a: u32, b: u32) -> bool {
    a.abs_diff(b) <= 2
}

#[test]
fn text_needs_fonts() {
    let page = Page::new();
    if !page.has_fonts() {
        return;
    }
    let svg = |body: &str| {
        let text = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='200' height='100'>{body}</svg>"
        );
        page.images.add(text.into_bytes()).unwrap()
    };
    let dark = |c: tiny_skia::PremultipliedColorU8| c.red() < 200;
    let id = svg("<text x='10' y='50' font-size='30'>Hxg</text>");
    assert_eq!(ink(&page.pixels(id, 1.0), dark), None);
    assert!(page.images.load_svg_fonts(id, &page.fonts));
    let one = ink(&page.pixels(id, 1.0), dark).unwrap();
    assert!(
        !page.images.load_svg_fonts(id, &page.fonts),
        "nothing has changed"
    );
    assert!(
        (10..15).contains(&one[0]) && one[1] > 20 && (50..62).contains(&one[3]),
        "{one:?}"
    );
    // Drawn anew at other sizes.
    let two = ink(&page.pixels(id, 2.0), dark).unwrap();
    for (a, b) in one.into_iter().zip(two) {
        assert!((a * 2).abs_diff(b) <= 3, "{one:?} {two:?}");
    }
    // Nothing to do for the others.
    assert!(!page
        .images
        .load_svg_fonts(svg("<rect width='9' height='9'/>"), &page.fonts));
    assert!(!page
        .images
        .load_svg_fonts(svg("<text x='1' y='9'/>"), &page.fonts));
    page.images.remove(id);
    assert!(!page.images.load_svg_fonts(id, &page.fonts));
}

#[test]
fn positions_and_anchors() {
    let page = Page::new();
    if !page.has_fonts() {
        return;
    }
    let at = |attributes: &str| {
        page.ink(&format!("<text {attributes}>HHHH</text>"))
            .unwrap()
    };
    let start = at("x='100' y='50'");
    let middle = at("x='100' y='50' text-anchor='middle'");
    let end = at("x='100' y='50' text-anchor='end'");
    let width = start[2] - start[0];
    assert!(near(start[0], 101) && near(middle[0] + width / 2, 100) && near(end[2], 99));
    assert!(near(start[3], 49));
    // Lists give each letter its place.
    let spread = at("x='0 50 100 150' y='50'");
    assert!(
        near(spread[0], 1) && (155..170).contains(&spread[2]),
        "{spread:?}"
    );
    let steps = at("x='10' y='30' dy='0 10 10 10'");
    assert!(near(steps[3], 59), "{steps:?}");
    let moved = at("x='10' dx='5' y='50'");
    assert!(near(moved[0], 16));
    let turned = at("x='0' y='0' transform='translate(100 10) rotate(90)'");
    assert!(
        near(turned[1], 11) && near(turned[3] - turned[1], width),
        "{turned:?}"
    );
    // Baselines: hanging text is below the line, middle around it.
    let hanging = at("x='10' y='50' dominant-baseline='hanging'");
    let center = at("x='10' y='50' dominant-baseline='middle'");
    assert!(
        hanging[1] >= 46 && center[1] < 50 && center[3] > 50,
        "{hanging:?} {center:?}"
    );
}

#[test]
fn spans_fill_and_stroke() {
    let page = Page::new();
    if !page.has_fonts() {
        return;
    }
    let p = page.picture(
        "<text x='10' y='40' fill='red'>HH<tspan x='10' dy='40' fill='blue'>HH</tspan></text>",
    );
    let red = ink(&p, |c| c.red() > 200 && c.blue() < 50).unwrap();
    let blue = ink(&p, |c| c.blue() > 200 && c.red() < 50).unwrap();
    assert!(
        near(red[3], 39) && near(blue[3], 79) && near(red[0], blue[0]),
        "{red:?} {blue:?}"
    );
    let plain = page
        .ink("<text x='50' y='60' font-size='40'>H</text>")
        .unwrap();
    let p = page.picture(
        "<text x='50' y='60' font-size='40' fill='none' stroke='#000' stroke-width='4'>H</text>",
    );
    let outline = ink(&p, |c| c.red() < 200).unwrap();
    assert!(outline[0] < plain[0] && outline[2] > plain[2]);
    let bold = page
        .ink("<text x='10' y='50' font-weight='700'>nnnnnnnn</text>")
        .unwrap();
    let thin = page.ink("<text x='10' y='50'>nnnnnnnn</text>").unwrap();
    assert!(bold[2] >= thin[2]);
}

#[test]
fn text_follows_a_path() {
    let page = Page::new();
    if !page.has_fonts() {
        return;
    }
    let along = page
        .ink("<defs><path id='p' d='M100 5V95'/></defs><text><textPath xlink:href='#p'>HHHH</textPath></text>")
        .unwrap();
    assert!(
        along[3] - along[1] > 40 && along[2] - along[0] < 20,
        "{along:?}"
    );
}

#[test]
fn other_scripts_use_other_fonts() {
    let page = Page::new();
    if !page.has_fonts() {
        return;
    }
    let p = page.ink("<text x='10' y='50'>a漢字b</text>").unwrap();
    assert!(p[2] - p[0] > 40);
}

#[test]
fn bad_text_does_no_harm() {
    let page = Page::new();
    let long = "x".repeat(1 << 17);
    let many = "<tspan dx='1'>é漢</tspan>".repeat(300);
    for body in [
        "<text x='NaN' y='1e39'>a</text>",
        "<text x='1' y='1' font-size='1e30'>a</text>",
        "<text x='1' y='1' font-size='0'>a</text>",
        "<text x='1' y='1' font-size='-4'>a</text>",
        "<text><textPath xlink:href='#none'>a</textPath></text>",
        "<text id='t'><textPath xlink:href='#t'>a</textPath></text>",
        "<text x='1' y='9' textLength='-5' letter-spacing='1e38'>abc</text>",
        "<text font-family=\"',,&quot;\" y='9'>\u{202e}\u{0}abc</text>"
            .replace('\0', "")
            .as_str(),
        &format!("<text y='9'>{long}</text>"),
        &format!("<text y='9'>{many}</text>"),
    ] {
        page.picture(body);
    }
}
