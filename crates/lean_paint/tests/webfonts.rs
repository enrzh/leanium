//! WOFF, WOFF2 and `@font-face`. The web fonts are made here, from a font
//! that is installed; without one the tests have nothing to do.

use lean_paint::*;
use std::io::Write;

fn read(names: &[&str]) -> Option<Vec<u8>> {
    names.iter().find_map(|p| std::fs::read(p).ok())
}

fn serif() -> Option<Vec<u8>> {
    read(&[
        "/System/Library/Fonts/Supplemental/Georgia.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
    ])
}

fn mono() -> Option<Vec<u8>> {
    read(&[
        "/System/Library/Fonts/Supplemental/Courier New.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    ])
}

fn be32(d: &[u8], at: usize) -> usize {
    u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize
}

/// Packs a TrueType file as WOFF 1.0.
fn to_woff(sfnt: &[u8]) -> Vec<u8> {
    let count = usize::from(u16::from_be_bytes([sfnt[4], sfnt[5]]));
    let mut directory = Vec::new();
    let mut body: Vec<u8> = Vec::new();
    for i in 0..count {
        let entry = &sfnt[12 + 16 * i..][..16];
        let (offset, len) = (be32(entry, 8), be32(entry, 12));
        let table = &sfnt[offset..offset + len];
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(table).unwrap();
        let packed = z.finish().unwrap();
        let data = if packed.len() < len {
            &packed[..]
        } else {
            table
        };
        directory.extend(&entry[..4]);
        for v in [
            44 + 20 * count + body.len(),
            data.len(),
            len,
            be32(entry, 4),
        ] {
            directory.extend((v as u32).to_be_bytes());
        }
        body.extend(data);
        body.resize(body.len().next_multiple_of(4), 0);
    }
    let mut out = b"wOFF".to_vec();
    out.extend(&sfnt[..4]);
    out.extend(((44 + directory.len() + body.len()) as u32).to_be_bytes());
    out.extend((count as u16).to_be_bytes());
    out.extend([0; 2]);
    out.extend((sfnt.len() as u32).to_be_bytes());
    out.extend([0; 24]);
    assert_eq!(out.len(), 44);
    out.extend(directory);
    out.extend(body);
    out
}

fn to_woff2(sfnt: &[u8]) -> Vec<u8> {
    ttf2woff2::encode(sfnt, ttf2woff2::BrotliQuality::from(5)).unwrap()
}

fn named(name: &str) -> FontRequest {
    FontRequest::new([FontFamily::Named(name.into())])
}

/// Paints a line of text in one family.
fn paint(fonts: &FontContext, request: &FontRequest, text: &str) -> Pixmap {
    let mut l = DisplayList::new();
    let mut x = 4.0;
    for run in fonts.shape(text, request, 24.0) {
        l.shaped_run(&run, Point::new(x, 30.0), Color::BLACK, None);
        x += run.advance;
    }
    render(
        &l,
        &ImageStore::default(),
        fonts,
        320,
        40,
        1.0,
        Color::WHITE,
    )
    .unwrap()
}

fn context() -> FontContext {
    FontContext::without_system_fonts(FontBudget::default())
}

fn blank(p: &Pixmap) -> bool {
    p.data().iter().all(|v| *v == 255)
}

#[test]
fn web_font_files_look_like_the_original() {
    let Some(ttf) = serif() else { return };
    let draw = |data: Vec<u8>| {
        let fonts = context();
        assert_eq!(fonts.register_font(data, Some("Web")), 1);
        paint(&fonts, &named("web"), "Hamburgefonstiv ÄÖ 123")
    };
    let want = draw(ttf.clone());
    assert!(!blank(&want));
    for data in [to_woff(&ttf), to_woff2(&ttf)] {
        assert!(data.len() < ttf.len());
        let kind = String::from_utf8_lossy(&data[..4]).into_owned();
        assert!(draw(data).data() == want.data(), "{kind}");
    }
    // The unpacked WOFF holds the same tables.
    let back = unpack_font(to_woff(&ttf)).unwrap();
    assert_eq!(unpack_font(back.clone()), Ok(back));
}

#[test]
fn damaged_web_fonts_are_errors() {
    let Some(ttf) = serif() else { return };
    let fonts = context();
    for good in [to_woff(&ttf), to_woff2(&ttf)] {
        // All of the header and directory, then samples.
        let spots = (0..500).chain((500..good.len()).step_by(good.len() / 40));
        for i in spots {
            let mut flipped = good.clone();
            flipped[i] ^= 0xFF;
            for data in [good[..i].to_vec(), flipped] {
                if let Ok(font) = unpack_font(data) {
                    if fonts.register_font_face(font, FontFace::new("x")).is_ok() {
                        paint(&fonts, &named("x"), "Aé");
                    }
                    fonts.clear_font_faces();
                }
            }
        }
    }
    assert_eq!(fonts.memory_usage().registered_font_bytes, 0);
    // Units per em: 16 at least.
    let tables = usize::from(u16::from_be_bytes([ttf[4], ttf[5]]));
    let mut records = ttf[12..12 + tables * 16].chunks(16);
    let head = be32(records.find(|r| r.starts_with(b"head")).unwrap(), 8);
    for (units, good) in [
        (0u16, false),
        (1, false),
        (11, false),
        (15, false),
        (16, true),
    ] {
        let mut font = ttf.clone();
        font[head + 18..head + 20].copy_from_slice(&units.to_be_bytes());
        let done = fonts.register_font_face(font, FontFace::new("x"));
        assert_eq!(done.is_ok(), good, "{units}");
    }
    fonts.clear_font_faces();
    // A directory that promises far more than allowed.
    let mut bomb = to_woff(&ttf);
    bomb[44 + 12..44 + 16].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(unpack_font(bomb), Err(FontError::TooLarge));
    let face = FontFace::new("x");
    assert!(fonts.register_font_face(Vec::new(), face.clone()).is_err());
    assert!(fonts.register_font_face(vec![7; 999], face).is_err());
}

#[test]
fn faces_are_picked_by_weight_and_style() {
    let (Some(a), Some(b)) = (serif(), mono()) else {
        return;
    };
    let fonts = context();
    let regular = FontFace::new("Brand");
    let bold = FontFace {
        weight: (700, 700),
        ..regular.clone()
    };
    fonts.register_font_face(a.clone(), regular).unwrap();
    fonts.register_font_face(to_woff2(&b), bold).unwrap();
    let plain = context();
    plain.register_font_face(a, FontFace::new("Brand")).unwrap();
    let other = context();
    let heavy = FontFace {
        weight: (700, 700),
        ..FontFace::new("Brand")
    };
    other.register_font_face(b, heavy).unwrap();

    let request = named("BRAND");
    let bold = request.clone().with_weight(700);
    let draw = |f: &FontContext, r: &FontRequest| paint(f, r, "Brand 12").data().to_vec();
    assert_eq!(draw(&fonts, &request), draw(&plain, &request));
    assert_eq!(draw(&fonts, &bold), draw(&other, &bold));
    assert_ne!(draw(&fonts, &request), draw(&fonts, &bold));
    // One face only: bold and italic are imitated.
    assert_ne!(draw(&plain, &request), draw(&plain, &bold));
    let italic = request.clone().with_italic(true);
    assert_ne!(draw(&plain, &request), draw(&plain, &italic));
    let id = fonts.primary_font(&request, 16.0).unwrap();
    assert_eq!(fonts.family_name(id).as_deref(), Some("Brand"));
}

#[test]
fn unicode_ranges_split_the_text() {
    let (Some(a), Some(b)) = (serif(), mono()) else {
        return;
    };
    let fonts = context();
    fonts
        .register_font_face(a.clone(), FontFace::new("Mix"))
        .unwrap();
    let digits = FontFace {
        unicode_range: parse_unicode_range("U+30-39").unwrap(),
        ..FontFace::new("Mix")
    };
    fonts.register_font_face(b.clone(), digits).unwrap();
    let runs = fonts.shape("ab12cd", &named("Mix"), 20.0);
    let split: Vec<_> = runs.iter().map(|r| r.glyphs.len()).collect();
    assert_eq!(split, [2, 2, 2]);
    assert_ne!(runs[0].font_id, runs[1].font_id);
    assert_eq!(runs[0].font_id, runs[2].font_id);
    // Lines are laid out with the face that has the space.
    assert_eq!(
        fonts.primary_font(&named("Mix"), 20.0),
        Some(runs[0].font_id)
    );
    // Without a range the later rule wins.
    fonts.register_font_face(b, FontFace::new("Mix")).unwrap();
    assert_eq!(fonts.shape("ab12cd", &named("Mix"), 20.0).len(), 1);
}

#[test]
fn faces_hide_system_fonts_until_cleared() {
    let Some(data) = mono() else { return };
    let fonts = FontContext::new();
    let request = named("Georgia");
    let before = paint(&fonts, &request, "Text");
    fonts
        .register_font_face(data.clone(), FontFace::new("georgia"))
        .unwrap();
    assert_eq!(fonts.memory_usage().registered_font_bytes, data.len());
    let runs = fonts.shape("Text", &request, 24.0);
    assert!(paint(&fonts, &request, "Text").data() != before.data());
    fonts.clear_font_faces();
    assert_eq!(fonts.memory_usage().registered_font_bytes, 0);
    assert!(paint(&fonts, &request, "Text").data() == before.data());
    // An old display list paints nothing instead of the wrong glyphs.
    let mut l = DisplayList::new();
    l.shaped_run(&runs[0], Point::new(4.0, 30.0), Color::BLACK, None);
    let p = render(
        &l,
        &ImageStore::default(),
        &fonts,
        99,
        40,
        1.0,
        Color::WHITE,
    )
    .unwrap();
    assert!(blank(&p));
}

#[test]
fn variable_faces_use_the_requested_weight() {
    let Some(data) = read(&["/System/Library/Fonts/SFNS.ttf"]) else {
        return;
    };
    let fonts = context();
    let face = FontFace {
        weight: (100, 900),
        ..FontFace::new("Var")
    };
    fonts.register_font_face(data, face).unwrap();
    let ink = |weight| {
        let p = paint(&fonts, &named("Var").with_weight(weight), "Weight");
        p.data().iter().map(|v| u64::from(255 - *v)).sum::<u64>()
    };
    let (thin, normal, black) = (ink(100), ink(400), ink(900));
    assert!(thin < normal && normal < black, "{thin} {normal} {black}");
}

#[test]
fn variable_faces_use_the_requested_width() {
    let Some(data) = read(&["/System/Library/Fonts/SFNS.ttf"]) else {
        return;
    };
    let fonts = context();
    let long = |family: &str, width: f32| {
        let runs = fonts.shape("Width of a line", &named(family).with_width(width), 40.0);
        runs.iter().map(|r| r.advance).sum::<f32>()
    };
    let face = FontFace {
        width: (500, 1250),
        ..FontFace::new("Var")
    };
    fonts.register_font_face(data.clone(), face).unwrap();
    let (narrow, normal, wide) = (long("Var", 0.5), long("Var", 1.0), long("Var", 1.25));
    assert!(narrow < normal && normal < wide, "{narrow} {normal} {wide}");
    // Not beyond what the rule says.
    assert_eq!((long("Var", 0.2), long("Var", 9.0)), (narrow, wide));
    // A rule without a width is for the normal one.
    fonts
        .register_font_face(data, FontFace::new("Plain"))
        .unwrap();
    assert_eq!(long("Plain", 0.5), normal);
}

#[test]
fn faces_of_the_system_are_chosen_by_width() {
    let fonts = FontContext::new();
    let request = named("Helvetica Neue").with_weight(700);
    let long = |request: &FontRequest| {
        let runs = fonts.shape("Width of a line", request, 40.0);
        runs.iter().map(|r| r.advance).sum::<f32>()
    };
    if fonts
        .primary_font(&request, 40.0)
        .and_then(|f| fonts.family_name(f))
        .as_deref()
        != Some("Helvetica Neue")
    {
        return;
    }
    assert!(long(&request.clone().with_width(0.75)) < long(&request) * 0.9);
}

#[cfg(target_os = "macos")]
#[test]
fn size_adjust_preserves_legacy_ascent() {
    let Some(data) = serif() else { return };
    let fonts = context();
    let mut face = FontFace::new("Times");
    face.metrics = FaceMetrics::new([Some(1.25), None, None, Some(0.0)]);
    fonts.register_font_face(data, face).unwrap();
    let id = fonts.primary_font(&named("Times"), 20.0).unwrap();
    let m = fonts.metrics(id, 20.0);
    let (a, d) = (m.ascent.round(), m.descent.round());
    assert_eq!(
        fonts.line_extent(id, 20.0),
        (a + ((a + d) * 0.15).round(), d)
    );
}

#[test]
fn face_metrics_and_glyph_size() {
    let Some(data) = serif() else { return };
    let fonts = context();
    let mut face = FontFace::new("Sized");
    face.metrics = FaceMetrics::new([Some(1.25), Some(0.8), Some(0.2), Some(0.04)]);
    fonts.register_font_face(data.clone(), face).unwrap();
    fonts
        .register_font_face(data, FontFace::new("Plain"))
        .unwrap();
    let run = &fonts.shape("Test", &named("Sized"), 20.0)[0];
    assert_eq!(run.size_px, 25.0);
    assert_eq!(
        run.advance,
        fonts.shape("Test", &named("Plain"), 25.0)[0].advance
    );
    assert_eq!((run.ascent, run.descent, run.line_gap), (20.0, 5.0, 1.0));
    assert_eq!(fonts.line_extent(run.font_id, 20.0), (20.0, 5.0));
    assert_eq!(fonts.metrics(run.font_id, 20.0).line_gap, 1.0);
}
