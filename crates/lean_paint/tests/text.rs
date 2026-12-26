//! Shaping, font fallback and glyph painting with the system's fonts.

use lean_paint::*;

fn generic(g: GenericFamily) -> FontRequest {
    FontRequest::new([FontFamily::Generic(g)])
}

fn sans() -> FontRequest {
    generic(GenericFamily::SansSerif)
}

fn width(runs: &[ShapedRun]) -> f32 {
    runs.iter().map(|r| r.advance).sum()
}

/// Draws paragraphs, one per line, and returns the pixmap.
fn page(
    fonts: &FontContext,
    lines: &[(&str, FontRequest, f32)],
    w: u32,
    h: u32,
    scale: f32,
) -> Pixmap {
    let mut l = DisplayList::new();
    let mut y = 8.0;
    for (text, request, size) in lines {
        let runs = fonts.shape(text, request, *size);
        let ascent = runs.iter().map(|r| r.ascent).fold(0.0, f32::max);
        let descent = runs.iter().map(|r| r.descent).fold(0.0, f32::max);
        let levels: Vec<u8> = runs.iter().map(|r| r.bidi_level).collect();
        let mut x = 10.0;
        for i in visual_order(&levels) {
            l.shaped_run(&runs[i], Point::new(x, y + ascent), Color::BLACK, None);
            x += runs[i].advance;
        }
        y += (ascent + descent).ceil() + 4.0;
    }
    render(
        &l,
        &ImageStore::default(),
        fonts,
        (w as f32 * scale) as u32,
        (h as f32 * scale) as u32,
        scale,
        Color::WHITE,
    )
    .unwrap()
}

fn save(name: &str, p: &Pixmap) {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(path, encode_png(p)).unwrap();
}

#[test]
fn advances_are_plausible() {
    let fonts = FontContext::new();
    let runs = fonts.shape("Hello", &sans(), 16.0);
    assert_eq!(runs.len(), 1);
    let r = &runs[0];
    assert_eq!(r.glyphs.len(), 5);
    assert_eq!(r.text_range, 0..5);
    assert!((30.0..45.0).contains(&r.advance), "{}", r.advance);
    assert!((10.0..20.0).contains(&r.ascent), "{}", r.ascent);
    assert!((2.0..7.0).contains(&r.descent), "{}", r.descent);
    // Advances scale linearly with the size.
    let double = fonts.shape("Hello", &sans(), 32.0);
    assert!((width(&double) / r.advance - 2.0).abs() < 0.01);
    // Monospace is monospace.
    let mono = fonts.shape("iW.m", &generic(GenericFamily::Monospace), 16.0);
    let g = &mono[0].glyphs;
    assert!(g
        .iter()
        .all(|x| (x.x_advance - g[0].x_advance).abs() < 0.01));
}

#[test]
fn kerning_pulls_pairs_together() {
    let fonts = FontContext::new();
    let kerned = width(&fonts.shape("AVAVAV", &sans(), 40.0));
    let options = ShapeOptions {
        kerning: false,
        ..ShapeOptions::default()
    };
    let plain = width(&fonts.shape_with("AVAVAV", &sans(), 40.0, &options));
    assert!(kerned < plain - 1.0, "{kerned} vs {plain}");
}

#[test]
fn spacing_is_added() {
    let fonts = FontContext::new();
    let base = width(&fonts.shape("ab cd", &sans(), 16.0));
    let options = ShapeOptions {
        letter_spacing: 2.0,
        word_spacing: 5.0,
        ..ShapeOptions::default()
    };
    let spaced = width(&fonts.shape_with("ab cd", &sans(), 16.0, &options));
    assert!((spaced - base - 15.0).abs() < 0.2, "{base} {spaced}");
}

#[test]
fn weight_and_style_pick_other_faces() {
    let fonts = FontContext::new();
    let regular = fonts.primary_font(&sans(), 16.0).unwrap();
    let bold = fonts.primary_font(&sans().with_weight(700), 16.0).unwrap();
    let italic = fonts.primary_font(&sans().with_italic(true), 16.0).unwrap();
    assert!(regular != bold && regular != italic && bold != italic);
    let w = |r: &FontRequest| width(&fonts.shape("mmmm", r, 30.0));
    let system = generic(GenericFamily::SystemUi);
    assert!(w(&system.clone().with_weight(800)) > w(&system));
}

/// Two slanted faces of this family say that they are upright.
#[cfg(target_os = "macos")]
#[test]
fn upright_text_is_never_slanted() {
    let fonts = FontContext::new();
    let request = |weight, italic| {
        FontRequest::new([FontFamily::Named("Helvetica Neue".into())]).with_weight(weight).with_italic(italic)
    };
    for weight in [100, 200, 300, 400, 500, 600, 700, 900] {
        let [upright, slanted] = [false, true].map(|italic| {
            // The left edge of the ink moves up the letter if it is slanted.
            let picture = page(&fonts, &[("l", request(weight, italic), 160.0)], 200, 200, 1.0);
            let left = |y: usize| {
                let row = &picture.data()[y * 200 * 4..(y + 1) * 200 * 4];
                row.chunks(4).position(|p| p[0] < 128).expect("ink") as i32
            };
            left(60) - left(130)
        });
        assert!(upright.abs() <= 1 && slanted > 10, "{weight}: {upright} {slanted}");
    }
}

#[test]
fn unknown_families_fall_through() {
    let fonts = FontContext::new();
    let request = FontRequest::new([
        FontFamily::Named("No Such Font 123".into()),
        FontFamily::Generic(GenericFamily::Monospace),
    ]);
    let mono = generic(GenericFamily::Monospace);
    assert_eq!(
        fonts.primary_font(&request, 16.0),
        fonts.primary_font(&mono, 16.0)
    );
    // An empty list still gives text.
    assert!(!fonts.shape("x", &FontRequest::new([]), 16.0).is_empty());
}

#[test]
fn fallback_splits_runs_and_covers_the_text() {
    let fonts = FontContext::new();
    let text = "Hi 世界 שלום ✓ e\u{301} 👩‍👩‍👧 end";
    let runs = fonts.shape(text, &sans(), 16.0);
    assert!(runs.len() >= 5, "{}", runs.len());
    let mut at = 0;
    for r in &runs {
        assert_eq!(r.text_range.start, at);
        at = r.text_range.end;
        if cfg!(target_os = "macos") {
            for g in &r.glyphs {
                let c = text[g.cluster as usize..].chars().next();
                assert!(
                    g.id != 0,
                    "no glyph for {c:?} in {:?}",
                    fonts.family_name(r.font_id)
                );
            }
        }
    }
    assert_eq!(at, text.len());
    // The family emoji is one cluster and, with ligation, one glyph.
    if cfg!(target_os = "macos") {
        let start = text.find('👩').unwrap();
        let emoji = runs.iter().find(|r| r.text_range.contains(&start)).unwrap();
        assert_eq!(
            emoji
                .glyphs
                .iter()
                .filter(|g| g.cluster as usize == start)
                .count(),
            1
        );
    }
}

#[test]
fn right_to_left_runs() {
    let fonts = FontContext::new();
    let runs = fonts.shape("abc שלום 123", &sans(), 16.0);
    let hebrew = runs.iter().find(|r| r.is_rtl()).unwrap();
    // Glyphs go left to right, so clusters descend.
    assert!(hebrew
        .glyphs
        .windows(2)
        .all(|w| w[0].cluster >= w[1].cluster));
    // Digits stay left to right.
    let digits = runs.last().unwrap();
    assert!(!digits.is_rtl());
    // Logical measuring starts at the right end.
    let first = hebrew.glyphs.last().unwrap();
    let next = hebrew.cluster_boundaries()[1];
    assert!((hebrew.advance_to(next) - first.x_advance).abs() < 0.01);
}

#[test]
fn line_breaking_helpers() {
    let fonts = FontContext::new();
    let text = "The quick brown fox";
    let run = &fonts.shape(text, &sans(), 16.0)[0];
    assert_eq!(run.advance_to(0), 0.0);
    assert!((run.advance_to(text.len()) - run.advance).abs() < 0.01);
    let prefix = width(&fonts.shape("The quick ", &sans(), 16.0));
    assert!((run.advance_to(10) - prefix).abs() < 0.6);
    assert_eq!(run.cluster_boundaries().len(), text.len());
    assert_eq!(run.offset_for_width(prefix + 0.6), 10);
    assert_eq!(run.offset_for_width(1e9), text.len());
    assert_eq!(run.offset_for_width(0.0), 0);
    let (a, b) = run.split_at(10).unwrap();
    assert_eq!(
        (a.text_range.clone(), b.text_range.clone()),
        (0..10, 10..19)
    );
    assert!((a.advance + b.advance - run.advance).abs() < 0.01);
    assert!(run.split_at(0).is_none() && run.split_at(19).is_none());
}

#[test]
fn control_characters_and_odd_sizes() {
    let fonts = FontContext::new();
    let tabbed = width(&fonts.shape("a\t\nb", &sans(), 16.0));
    let plain = width(&fonts.shape("ab", &sans(), 16.0));
    assert!((tabbed - plain).abs() < 1.0, "{tabbed} {plain}");
    assert!(fonts.shape("", &sans(), 16.0).is_empty());
    for size in [0.0, -3.0, f32::NAN, f32::INFINITY] {
        let w = width(&fonts.shape("abc", &sans(), size));
        assert_eq!(w, 0.0);
    }
}

#[test]
fn hello_paints_inside_its_box() {
    let fonts = FontContext::new();
    let run = fonts.shape("Hello", &sans(), 32.0).remove(0);
    let mut l = DisplayList::new();
    let (x, y) = (20.0, 60.0);
    l.shaped_run(&run, Point::new(x, y), Color::BLACK, None);
    let p = render(
        &l,
        &ImageStore::default(),
        &fonts,
        140,
        100,
        1.0,
        Color::WHITE,
    )
    .unwrap();
    let mut ink = 0;
    for (i, c) in p.pixels().iter().enumerate() {
        if c.red() == 255 {
            continue;
        }
        let (px, py) = ((i % 140) as f32, (i / 140) as f32);
        ink += 1;
        assert!(px >= x - 1.0 && px <= x + run.advance + 1.0, "x {px}");
        // No descenders in this word.
        assert!(py >= y - run.ascent - 1.0 && py <= y + 1.0, "y {py}");
    }
    assert!(ink > 200, "{ink}");
    assert!(p.pixels().iter().any(|c| c.red() == 0));
}

#[test]
fn decorations_are_drawn_in_place() {
    let fonts = FontContext::new();
    let run = fonts.shape("nnnn", &sans(), 40.0).remove(0);
    let mut l = DisplayList::new();
    let red = Color::rgb(255, 0, 0);
    let lines = DecorationLines::UNDERLINE | DecorationLines::LINE_THROUGH;
    let decoration = Decoration {
        lines,
        color: red,
        style: LineStyle::Solid,
        thickness: Some(2.0),
        ..Decoration::default()
    };
    l.shaped_run(&run, Point::new(10.0, 60.0), Color::BLACK, Some(decoration));
    let p = render(
        &l,
        &ImageStore::default(),
        &fonts,
        130,
        90,
        1.0,
        Color::WHITE,
    )
    .unwrap();
    let x = 12;
    let red_rows: Vec<u32> = (0..90)
        .filter(|y| {
            p.pixel(x, *y)
                .is_some_and(|c| c.red() == 255 && c.green() == 0)
        })
        .collect();
    assert_eq!(red_rows.len(), 4, "{red_rows:?}");
    assert!(red_rows[0] > 40 && red_rows[1] < 60 && red_rows[2] > 60 && red_rows[3] < 72);
}

#[test]
fn malformed_fonts_are_ignored() {
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    assert_eq!(fonts.register_font(b"garbage".to_vec(), None), 0);
    assert!(fonts.shape("abc", &sans(), 16.0).is_empty());
    let Some(good) = small_font() else { return };
    // Damage in many places; shaping and painting must survive.
    for i in 0..60usize {
        let mut data = good.clone();
        let step = 97 + i * 13;
        for at in (12 + i * 7..data.len()).step_by(step * 11) {
            data[at] ^= 0xA5;
        }
        if i % 4 == 0 {
            data.truncate(data.len() * (i + 1) / 61);
        }
        let fonts = FontContext::without_system_fonts(FontBudget::default());
        fonts.register_font(data, Some("Broken"));
        let request = FontRequest::new([FontFamily::Named("Broken".into())]);
        let mut l = DisplayList::new();
        for run in fonts.shape("AVfi office Hq", &request, 20.0) {
            l.shaped_run(&run, Point::new(5.0, 30.0), Color::BLACK, None);
        }
        render(
            &l,
            &ImageStore::default(),
            &fonts,
            100,
            50,
            1.0,
            Color::WHITE,
        )
        .unwrap();
    }
}

fn small_font() -> Option<Vec<u8>> {
    [
        "/System/Library/Fonts/Supplemental/Georgia.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ]
    .iter()
    .find_map(|p| std::fs::read(p).ok())
}

#[test]
fn registered_fonts_are_used_and_ids_stay_valid() {
    let Some(data) = small_font() else { return };
    let fonts = FontContext::new();
    let request = FontRequest::new([FontFamily::Named("My Web Font".into())]);
    assert_eq!(fonts.register_font(data.clone(), Some("My Web Font")), 1);
    let id = fonts.primary_font(&request, 16.0).unwrap();
    assert_eq!(fonts.family_name(id).as_deref(), Some("My Web Font"));
    let before = fonts.metrics(id, 16.0);
    // Another face in the same family shifts the first; the id must follow.
    let other = std::fs::read("/System/Library/Fonts/Supplemental/Courier New.ttf");
    if let Ok(other) = other {
        fonts.register_font(other, Some("My Web Font"));
        fonts.purge();
        assert_eq!(fonts.metrics(id, 16.0), before);
    }
    assert!(fonts.memory_usage().registered_font_bytes >= data.len());
}

#[test]
fn caches_stay_in_budget_and_can_be_purged() {
    let budget = FontBudget {
        mapped_font_bytes: 8 << 20,
        loaded_fonts: 3,
        glyph_bytes: 64 << 10,
    };
    let fonts = FontContext::with_budget(budget);
    let text = "The quick brown fox jumps over the lazy dog";
    let before = fonts.shape(text, &sans(), 14.0);
    for size in 10..40 {
        for family in [
            GenericFamily::Serif,
            GenericFamily::SansSerif,
            GenericFamily::Monospace,
        ] {
            let request = generic(family).with_weight(if size % 2 == 0 { 400 } else { 700 });
            page(&fonts, &[(text, request, size as f32)], 600, 60, 1.0);
            let m = fonts.memory_usage();
            assert!(m.glyph_cache_bytes <= budget.glyph_bytes);
        }
    }
    fonts.purge();
    let m = fonts.memory_usage();
    assert_eq!((m.glyph_cache_bytes, m.mapped_font_bytes), (0, 0));
    assert_eq!(fonts.shape(text, &sans(), 14.0), before);
}

#[test]
fn long_text_shapes_in_linear_time() {
    let fonts = FontContext::new();
    let text = "Lorem ipsum dolor sit amet é ".repeat(4000);
    let start = std::time::Instant::now();
    let runs = fonts.shape(&text, &sans(), 16.0);
    assert_eq!(runs.last().unwrap().text_range.end, text.len());
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

#[test]
fn sample_page() {
    let fonts = FontContext::new();
    let mut zh = sans();
    zh.lang = Some("zh-Hans".into());
    let lines = [
        (
            "Serif: The quick brown fox jumps over the lazy dog.",
            generic(GenericFamily::Serif),
            18.0,
        ),
        ("Sans: AVATAR Tomato, office, fluffy affine", sans(), 18.0),
        ("Bold sans 700", sans().with_weight(700), 18.0),
        (
            "Italic serif: Hamburgefonstiv",
            generic(GenericFamily::Serif).with_italic(true),
            18.0,
        ),
        (
            "mono: fn main() { let x = 0; }",
            generic(GenericFamily::Monospace),
            16.0,
        ),
        (
            "system-ui 300 / Grüße aus Köln",
            generic(GenericFamily::SystemUi).with_weight(300),
            18.0,
        ),
        (
            "system-ui 800 / Grüße aus Köln",
            generic(GenericFamily::SystemUi).with_weight(800),
            18.0,
        ),
        (
            "Small print at eleven pixels: the quick brown fox jumps over the lazy dog",
            sans(),
            11.0,
        ),
        ("中文字体回退 日本語 한국어", zh, 18.0),
        ("Mixed: שלום עולם 123 مرحبا بالعالم end", sans(), 18.0),
        ("हिन्दी ไทย Ελληνικά Русский ✓ ★ → ∑", sans(), 18.0),
        ("Emoji 😀 👩‍👩‍👧 🇩🇪 ❤️ ok", sans(), 18.0),
    ];
    save("text-1x.png", &page(&fonts, &lines, 560, 330, 1.0));
    save("text-2x.png", &page(&fonts, &lines, 560, 330, 2.0));
    eprintln!("{:?}", fonts.memory_usage());
}

#[test]
fn upright_glyphs() {
    let fonts = FontContext::new();
    let request = FontRequest::new([FontFamily::Named("Hiragino Sans".into())]);
    let shape = |text: &str, orientation| {
        let options = ShapeOptions {
            orientation,
            ..Default::default()
        };
        fonts.shape_with(text, &request, 20.0, &options)
    };
    let mixed = shape("ab日本、c", Orientation::Mixed);
    let kinds: Vec<_> = mixed.iter().map(|r| (r.upright, r.text_range.clone())).collect();
    assert_eq!(kinds, [(false, 0..2), (true, 2..11), (false, 11..12)]);
    let up = &mixed[1];
    assert_eq!(up.advance, 60.0);
    for g in &up.glyphs {
        // On the middle of the line, with the baseline inside of its place.
        assert_eq!(g.x_offset, 8.0 - 10.0);
        assert!(g.y_offset > 14.0 && g.y_offset < 20.0, "{g:?}");
    }
    // The comma, a bracket and the long sound have forms for vertical lines.
    for c in ["、", "「", "ー"] {
        let flat = shape(c, Orientation::Along);
        let [up] = &shape(c, Orientation::Mixed)[..] else {
            panic!("{c}");
        };
        assert!(up.upright && up.glyphs[0].id != flat[0].glyphs[0].id, "{c}");
    }
    assert!(shape("ab", Orientation::Upright)[0].upright);
    for text in ["1", "12", "123", "2026", "123456"] {
        let runs = shape(text, Orientation::Combined);
        assert_eq!(runs.iter().map(|r| r.advance).sum::<f32>(), 20.0);
        let xs = || runs.iter().flat_map(|r| &r.glyphs).map(|g| g.x_offset);
        assert!(xs().all(|x| (-3.0..19.0).contains(&x)), "{text}");
        assert!(xs().is_sorted());
    }
    assert!(shape("123456", Orientation::Combined)[0].stretch < 1.0);
}

#[test]
fn faces_are_not_made_up_when_that_is_off() {
    let fonts = FontContext::new();
    let images = ImageStore::default();
    // It has neither a bold nor an italic face.
    let plain = FontRequest::new([FontFamily::Named("Papyrus".into())]);
    let mut made = plain.clone().with_weight(700).with_italic(true);
    let draw = |request: &FontRequest| {
        let runs = fonts.shape("Hallo", request, 24.0);
        let mut list = DisplayList::new();
        list.shaped_run(&runs[0], Point::new(5.0, 30.0), Color::BLACK, None);
        let done = render(&list, &images, &fonts, 100, 40, 1.0, Color::WHITE).unwrap();
        done.data().to_vec()
    };
    assert_ne!(draw(&made), draw(&plain));
    made.font_synthesis = FontSynthesis::NONE;
    assert_eq!(draw(&made), draw(&plain));
}
