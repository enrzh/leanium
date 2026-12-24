//! What `Ink` says about text against the pixels that are painted.

use lean_paint::*;

#[test]
fn text_stays_inside_of_its_ink() {
    let fonts = FontContext::default();
    let images = ImageStore::default();
    let mut ink = Ink::new(&fonts);
    let named = |n: &str| FontFamily::Named(n.into());
    let families = [
        FontFamily::Generic(GenericFamily::Serif),
        FontFamily::Generic(GenericFamily::SansSerif),
        FontFamily::Generic(GenericFamily::Monospace),
        FontFamily::Generic(GenericFamily::Cursive),
        named("Zapfino"),
        named("Impact"),
    ];
    let texts = ["fjord, Quick (jf) ÅÇŷ", "Z\u{35b}\u{321}\u{489}a\u{30a}\u{323}lgo", "مرحبا بالعالم", "नमस्ते ที่นี่ 漢字、かな", "  "];
    let (w, h) = (900u32, 500u32);
    let (mut known, mut tight) = (0, 0);
    for family in families {
        for (weight, italic) in [(400, false), (700, true)] {
            for text in texts {
                for (size, scale) in [(11.0, 1.0), (31.5, 1.0), (23.0, 2.0)] {
                    let mut request = FontRequest::new([family.clone()]);
                    (request.weight, request.italic) = (weight, italic);
                    let mut list = DisplayList::new();
                    let mut at = Point::new(150.3 / scale, 250.7 / scale);
                    for run in fonts.shape(text, &request, size) {
                        list.shaped_run(&run, at, Color::BLACK, None);
                        at.x += run.advance;
                    }
                    let runs: Option<Vec<Rect>> = list.text_runs().iter().map(|r| ink.of(&list, r)).collect();
                    let Some(runs) = runs else { continue };
                    known += 1;
                    let all: Vec<Rect> = runs.iter().filter(|r| r.width > 0.0).map(|r| r.inflate(1.0 / scale)).collect();
                    let p = render(&list, &images, &fonts, w, h, scale, Color::WHITE).unwrap();
                    let mut painted = 0;
                    for (i, c) in p.pixels().iter().enumerate() {
                        if (c.red(), c.green(), c.blue()) == (255, 255, 255) {
                            continue;
                        }
                        painted += 1;
                        let (x, y) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
                        let (x, y) = (x / scale, y / scale);
                        let inside = all.iter().any(|r| r.x <= x && x <= r.right() && r.y <= y && y <= r.bottom());
                        assert!(inside, "{text:?} in {family:?} {weight} {size}: {x},{y} is outside of {all:?}");
                    }
                    assert_eq!(painted > 0, text != "  ", "{text:?}");
                    // Much less than two ems around it.
                    let sum = all.iter().map(|r| r.height).fold(0.0, f32::max);
                    tight += u32::from(sum < size * 2.0);
                }
            }
        }
    }
    assert!(known > 100 && tight > known / 2, "{known} known, {tight} tight");
}

#[test]
fn lines_and_places_count() {
    let fonts = FontContext::default();
    let mut ink = Ink::new(&fonts);
    let request = FontRequest::new([FontFamily::Generic(GenericFamily::SansSerif)]);
    let of = |ink: &mut Ink, decoration, x: f32| {
        let mut list = DisplayList::new();
        list.shaped_run(&fonts.shape("n  ", &request, 20.0)[0], Point::new(x, 100.0), Color::BLACK, decoration);
        ink.of(&list, &list.text_runs()[0]).unwrap()
    };
    let plain = of(&mut ink, None, 10.0);
    assert!(plain.x > 10.0 && plain.width < 12.0 && plain.bottom() < 101.0, "{plain:?}");
    assert!((of(&mut ink, None, 60.0).x - plain.x - 50.0).abs() < 0.01);
    let line = Decoration { lines: DecorationLines::UNDERLINE, color: Color::BLACK, style: LineStyle::Solid, thickness: None, offset: None, skip_ink: false };
    let under = of(&mut ink, Some(line), 10.0);
    assert!(under.x == 10.0 && under.width > plain.width + 5.0 && under.bottom() > 105.0, "{under:?}");
}
