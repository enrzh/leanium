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
    let mut jpeg = encode_rgb(&[128; 12], 2, 2, Some(90)).unwrap();
    // A JPEG comment survives even a lossless copy of the encoded scan.
    jpeg.splice(2..2, [0xff, 0xfe, 0, 9].into_iter().chain(*b"private"));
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
    assert!(!doc.contains("/DCTDecode") && !doc.contains("private"));
    assert_eq!(
        bytes
            .windows(jpeg.len())
            .filter(|w| *w == jpeg.as_slice())
            .count(),
        0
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
        &[],
    )
    .unwrap();
    assert_eq!(patch.data(), &[0, 0, 0, 0, 255, 255, 255, 255]);
}

#[test]
fn print_crop_never_embeds_the_source() {
    let images = ImageStore::default();
    let id = images.add_rgba(32, 4, vec![255; 32 * 4 * 4]).unwrap();
    let mut list = DisplayList::new();
    list.image(
        id,
        Rect::new(0., 0., 4., 4.),
        Some(Rect::new(8., 0., 4., 4.)),
        Sampling::Smooth,
    );
    let mut pdf = job();
    sheet(&mut pdf, &list, &FontContext::new(), &images);
    let bytes = pdf.finish().unwrap();
    let doc = String::from_utf8_lossy(&bytes);
    assert!(doc.contains("/Width 4 /Height 4") && !doc.contains("/Width 32 "));
}

#[test]
fn print_clip_parts_use_union_mask() {
    let mut clip = ClipPath::circle(Point::new(10., 10.), 8.);
    let mut other = clip.parts[0].clone();
    other.even_odd = true;
    other.transform = Affine::new(-1., 0., 0., 1., 20., 0.);
    clip.parts.push(other);
    let mut list = DisplayList::new();
    list.push_clip_path(clip);
    list.fill_rect(Rect::new(0., 0., 20., 20.), Color::BLACK);
    list.pop_clip();
    let mut pdf = job();
    sheet(&mut pdf, &list, &FontContext::new(), &ImageStore::default());
    let bytes = pdf.finish().unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("/SMask"));
}

#[cfg(target_os = "macos")]
#[test]
fn print_styled_lines_use_raster_geometry() {
    let fonts = FontContext::new();
    for style in [
        LineStyle::Double,
        LineStyle::Dotted,
        LineStyle::Dashed,
        LineStyle::Wavy,
    ] {
        let mut list = DisplayList::new();
        list.keep_clusters();
        for run in fonts.shape_with("g", &FontRequest::default(), 16., &ShapeOptions::default()) {
            list.clusters(&run, "g");
            list.shaped_run(
                &run,
                Point::new(20., 40.),
                Color::BLACK,
                Some(Decoration {
                    lines: DecorationLines::UNDERLINE,
                    color: Color::BLACK,
                    style,
                    skip_ink: true,
                    ..Default::default()
                }),
            );
        }
        let mut pdf = job();
        sheet(&mut pdf, &list, &fonts, &ImageStore::default());
        assert!(String::from_utf8_lossy(&pdf.finish().unwrap()).contains("/Subtype /Image"));
    }
}

#[test]
fn print_rect_clip_crops_pixels_and_charges_the_whole_job() {
    let images = ImageStore::default();
    let id = images.add_rgba(32, 4, vec![255; 32 * 4 * 4]).unwrap();
    let mut list = DisplayList::new();
    list.push_clip_rect(Rect::new(8., 0., 4., 4.));
    list.image(id, Rect::new(0., 0., 32., 4.), None, Sampling::Smooth);
    list.pop_clip();
    let fonts = FontContext::new();
    let mut pdf = job();
    pdf.pixels = 16;
    sheet(&mut pdf, &list, &fonts, &images);
    assert_eq!(pdf.pixels, 0);
    assert!(pdf
        .sheet(&list, &fonts, &images, (200., 200.), 1., std::iter::empty())
        .is_none());
    let doc = String::from_utf8_lossy(&pdf.file.bytes);
    assert!(doc.contains("/Width 4 /Height 4") && !doc.contains("/Width 32 "));
}

#[cfg(target_os = "macos")]
#[test]
fn print_clipped_text_keeps_only_pixels() {
    let fonts = FontContext::new();
    let text = "שלום";
    let runs = fonts.shape(text, &FontRequest::default(), 16.);
    // The inner clip always fits. Moving the run can cross the outer
    // field edge or the sheet itself.
    for (width, dx, clipped) in [(120., 0., false), (52., 20., true), (300., 168., true)] {
        let mut list = DisplayList::new();
        list.keep_clusters();
        list.push_clip_rect(Rect::new(0., 0., width, 60.));
        list.push_transform(Affine::translate(dx, 0.));
        list.push_clip_rect(Rect::new(0., 0., 160., 80.));
        for run in &runs {
            list.clusters(run, text);
            list.shaped_run(run, Point::new(20., 40.), Color::BLACK, None);
        }
        list.pop_clip();
        list.pop_transform();
        list.pop_clip();
        let mut pdf = job();
        sheet(&mut pdf, &list, &fonts, &ImageStore::default());
        let bytes = pdf.finish().unwrap();
        let doc = String::from_utf8_lossy(&bytes);
        assert_eq!(doc.contains("/Subtype /Image"), clipped);
        for marker in ["/ActualText", "/ToUnicode", "/CharProcs", " Tj"] {
            assert_eq!(doc.contains(marker), !clipped, "{marker}");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn print_links_exclude_clipped_ink_and_empty_space() {
    let fonts = FontContext::new();
    let mut list = DisplayList::new();
    list.keep_clusters();
    list.print_owner(1);
    for (text, y) in [("word", 40.), ("word", 80.), ("   ", 100.)] {
        list.push_clip_rect(Rect::new(0., 0., 25., if y == 80. { 50. } else { 110. }));
        for run in fonts.shape(text, &FontRequest::default(), 16.) {
            list.clusters(&run, text);
            list.shaped_run(&run, Point::new(20., y), Color::BLACK, None);
        }
        list.pop_clip();
    }
    let links = list.print_links(&fonts, Rect::new(0., 0., 200., 200.), Some);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].0.right(), 25.);
}

#[cfg(target_os = "macos")]
#[test]
fn print_solid_underline_leaves_a_gap_across_ink() {
    let fonts = FontContext::new();
    let mut list = DisplayList::new();
    list.keep_clusters();
    for run in fonts.shape("  H  ", &FontRequest::default(), 24.) {
        list.clusters(&run, "  H  ");
        list.shaped_run(
            &run,
            Point::new(10., 40.),
            Color::BLACK,
            Some(Decoration {
                lines: DecorationLines::UNDERLINE,
                color: Color::BLACK,
                offset: Some(-8.),
                thickness: Some(1.),
                skip_ink: true,
                ..Default::default()
            }),
        );
    }
    let mut pdf = job();
    sheet(&mut pdf, &list, &fonts, &ImageStore::default());
    let bytes = pdf.finish().unwrap();
    let doc = String::from_utf8_lossy(&bytes);
    assert_eq!(doc.matches(" 1 re\nf Q").count(), 2);
}
