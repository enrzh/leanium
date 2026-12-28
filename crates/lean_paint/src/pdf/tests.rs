use super::*;

fn job() -> Pdf {
    Pdf::new([200., 200., 0., 0., 200.], "Print", "en", 2 << 20).unwrap()
}

fn sheet(pdf: &mut Pdf, list: &DisplayList, fonts: &FontContext, images: &ImageStore) {
    pdf.sheet(list, fonts, images, (200., 200.), 1., std::iter::empty())
        .unwrap()
}

#[test]
fn print_paths_and_shading_survive_a_local_blur_and_blend() {
    let mut list = DisplayList::new();
    let r = Rect::new(0., 0., 200., 200.);
    list.push_clip_path(ClipPath::circle(Point::new(100., 100.), 90.));
    list.linear_gradient(
        r,
        Point::new(0., 0.),
        Point::new(200., 0.),
        &[
            GradientStop {
                offset: 0.,
                color: Color::BLACK,
            },
            GradientStop {
                offset: 0.5,
                color: Color::WHITE,
            },
            GradientStop {
                offset: 1.,
                color: Color::BLACK,
            },
        ],
    );
    list.push_filter(&[Filter::Blur(2.)]);
    list.fill_rect(Rect::new(32., 32., 16., 16.), Color::BLACK);
    list.pop_layer();
    list.push_blend(BlendMode::Multiply);
    list.fill_rect(Rect::new(70., 70., 20., 20.), Color::rgb(255, 0, 0));
    list.pop_layer();
    list.pop_clip();
    let mut pdf = job();
    sheet(&mut pdf, &list, &FontContext::new(), &ImageStore::default());
    let bytes = pdf.finish().unwrap();
    let doc = String::from_utf8_lossy(&bytes);
    assert!(doc.contains("/ShadingType 2") && doc.contains("/Bounds [0.5 "));
    assert!(doc.contains(" c\n") && doc.contains("W n"));
    // The blend bounds include one pixel of antialiasing on every side.
    assert!(doc.contains("/SMask") && doc.contains("/Width 22 /Height 22"));
    assert!(!doc.contains("/Width 200 /Height 200"));
}

#[test]
fn print_reuses_jpeg_and_alpha_across_sheets() {
    let jpeg = encode_rgb(&[128; 12], 2, 2, Some(90)).unwrap();
    let images = ImageStore::default();
    let a = images.add(jpeg.clone()).unwrap();
    let b = images.add_rgba(1, 1, vec![255, 0, 0, 64]).unwrap();
    let mut list = DisplayList::new();
    for (x, id) in [(0., a), (20., b), (40., a)] {
        list.image(id, Rect::new(x, 0., 20., 20.), None, Sampling::Smooth);
    }
    list.tiled_image(
        a,
        Rect::new(0., 20., 60., 20.),
        Tiling {
            tile: Rect::new(0., 20., 20., 20.),
            repeat_x: true,
            repeat_y: false,
            spacing: Point::new(0., 0.),
        },
        Sampling::Smooth,
    );
    let mut pdf = job();
    let fonts = FontContext::new();
    for _ in 0..2 {
        sheet(&mut pdf, &list, &fonts, &images);
    }
    let bytes = pdf.finish().unwrap();
    let doc = String::from_utf8_lossy(&bytes);
    assert_eq!(doc.matches("/Subtype /Image").count(), 3);
    assert_eq!(doc.matches("/DCTDecode").count(), 1);
    assert_eq!(
        bytes
            .windows(jpeg.len())
            .filter(|w| *w == jpeg.as_slice())
            .count(),
        1
    );
    assert_eq!(doc.matches(" Do\n").count(), 12);
}

#[test]
fn print_bounded_and_escaped() {
    assert!(Pdf::new([1.; 5], "", "", 32).is_none());
    let mut pdf = Pdf::new([200., 200., 0., 0., 200.], "Ω)", "en) /Bad", 4096).unwrap();
    let r = Rect::new(-10., 10., 30., 20.);
    pdf.sheet(
        &DisplayList::new(),
        &FontContext::new(),
        &ImageStore::default(),
        (200., 200.),
        1.,
        [(r, "javascript:alert()"), (r, "https://example.org/)")].into_iter(),
    )
    .unwrap();
    let bytes = pdf.finish().unwrap();
    let doc = String::from_utf8(bytes).unwrap();
    assert!(doc.contains("/Title <FEFF03A90029>"));
    assert!(!doc.contains("/Bad") && !doc.contains("javascript"));
    assert_eq!(doc.matches("/Subtype /Link").count(), 1);
    assert!(doc.contains("/Rect [0 170 20 190]"));
    let xref = doc
        .split("startxref\n")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(doc[xref..].starts_with("xref\n"));
    for (i, line) in doc[xref..]
        .lines()
        .skip(3)
        .take_while(|l| l.ends_with("n "))
        .enumerate()
    {
        let pos = line[..10].parse::<usize>().unwrap();
        assert!(doc[pos..].starts_with(&format!("{} 0 obj", i + 1)));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn print_clusters_upright_and_emoji() {
    let mut list = DisplayList::new();
    list.keep_clusters();
    let fonts = FontContext::new();
    let request = FontRequest {
        variations: vec![FontVariation::new(*b"wght", 620.)],
        ..Default::default()
    };
    for (text, y, orientation) in [
        ("office", 20., Orientation::Along),
        ("שלום", 45., Orientation::Along),
        ("日本", 80., Orientation::Upright),
        ("😀", 160., Orientation::Along),
    ] {
        let opt = ShapeOptions {
            orientation,
            ..Default::default()
        };
        for run in fonts.shape_with(text, &request, 16., &opt) {
            list.clusters(&run, text);
            list.shaped_run(&run, Point::new(20., y), Color::BLACK, None);
        }
    }
    let mut pdf = job();
    sheet(&mut pdf, &list, &fonts, &ImageStore::default());
    let bytes = pdf.finish().unwrap();
    let doc = String::from_utf8_lossy(&bytes);
    for marker in [
        "/Type3",
        "/ToUnicode",
        "/CharProcs",
        "/ActualText <FEFF05E905DC05D505DD>",
        "<65E5>",
        "<672C>",
        "/Subtype /Image",
    ] {
        assert!(doc.contains(marker), "{marker}");
    }
}

#[test]
fn print_patch_obeys_both_command_boundaries() {
    let mut list = DisplayList::new();
    let r = Rect::new(0., 0., 2., 1.);
    list.fill_rect(r, Color::BLACK);
    list.fill_rect(Rect::new(1., 0., 1., 1.), Color::WHITE);
    list.fill_rect(r, Color::rgb(255, 0, 0));
    list.skip_commands(1);
    let mut cmds = list.packed();
    cmds.next().unwrap();
    let patch = crate::raster::patch(
        &list,
        &ImageStore::default(),
        &FontContext::new(),
        r.round_out(),
        Affine::IDENTITY,
        0..cmds.place(),
        Color::TRANSPARENT,
    )
    .unwrap();
    assert_eq!(patch.data(), &[0, 0, 0, 0, 255, 255, 255, 255]);
}
