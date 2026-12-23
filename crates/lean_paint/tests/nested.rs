//! Lists inside of lists.

use lean_paint::*;
use std::sync::Arc;

const RED: Color = Color::rgb(220, 30, 30);
const BLUE: Color = Color::rgb(30, 30, 220);

fn text(list: &mut DisplayList, fonts: &FontContext, text: &str, x: f32, y: f32) {
    let request = FontRequest {
        families: vec![FontFamily::Generic(GenericFamily::Serif)],
        ..FontRequest::default()
    };
    for run in fonts.shape(text, &request, 15.0) {
        list.shaped_run(&run, Point::new(x, y), Color::BLACK, None);
    }
}

/// A document with a bit of everything, and a backdrop if wanted.
fn document(list: &mut DisplayList, fonts: &FontContext, images: &ImageStore, backdrop: bool) {
    list.fill_rect(Rect::new(0.0, 0.0, 400.0, 900.0), Color::rgb(240, 240, 220));
    let pixels: Vec<u8> = (0..32 * 32).flat_map(|i| [i as u8, (i / 5) as u8, 90, 255]).collect();
    let image = images.add_rgba(32, 32, pixels).unwrap();
    for i in 0..30 {
        let y = i as f32 * 27.3;
        text(list, fonts, "Some words in a frame", 10.5, y + 14.0);
        list.fill_rounded_rect(Rect::new(180.0, y, 60.0, 20.0), CornerRadii::uniform(6.0), BLUE);
    }
    list.push_opacity(0.5);
    list.fill_rect(Rect::new(20.0, 30.0, 90.0, 90.0), RED);
    list.fill_rect(Rect::new(60.0, 60.0, 90.0, 90.0), BLUE);
    list.pop_layer();
    list.push_filter(&[Filter::Blur(3.0)]);
    list.fill_rect(Rect::new(150.0, 150.0, 50.0, 50.0), RED);
    list.pop_layer();
    list.image(image, Rect::new(30.0, 200.0, 77.0, 55.0), None, Sampling::Smooth);
    if backdrop {
        let area = Rect::new(20.0, 100.0, 220.0, 130.0);
        list.backdrop(area, CornerRadii::uniform(9.0), 1.0, &[Filter::Blur(5.0)]);
    }
}

#[test]
fn a_nested_list_looks_as_if_it_were_copied() {
    for backdrop in [false, true] {
        let clip = Rect::new(40.3, 50.6, 230.0, 420.2);
        let origin = Point::new(40.3, 50.6 - 33.0);
        let around = |list: &mut DisplayList, f: &mut dyn FnMut(&mut DisplayList)| {
            list.fill_rect(Rect::new(0.0, 0.0, 300.0, 600.0), Color::rgb(200, 220, 255));
            list.push_clip_rounded_rect(Rect::new(20.0, 20.0, 240.0, 460.0), CornerRadii::uniform(30.0));
            list.push_opacity(0.8);
            f(list);
            list.pop_layer();
            list.pop_clip();
            list.fill_rect(Rect::new(100.0, 90.0, 30.0, 30.0), RED);
        };
        let (fonts, images) = (FontContext::new(), ImageStore::default());
        let mut flat = DisplayList::new();
        around(&mut flat, &mut |list| {
            list.push_clip_rect(clip);
            list.push_transform(Affine::translate(origin.x, origin.y));
            document(list, &fonts, &images, backdrop);
            list.pop_transform();
            list.pop_clip();
        });

        // A document with ids of its own, which mean something else outside.
        let (own_fonts, own_images) = (FontContext::new(), ImageStore::default());
        let mut inner = DisplayList::new();
        document(&mut inner, &own_fonts, &own_images, backdrop);
        let assets = RasterAssets::new(&inner, &own_fonts, &own_images);
        let inner = Arc::new(inner);
        let mut outer = DisplayList::new();
        around(&mut outer, &mut |list| {
            list.nested_list(NestedList { list: inner.clone(), assets: assets.clone(), clip, origin });
        });
        let (no_fonts, no_images) = (FontContext::new(), ImageStore::default());
        for scale in [1.0, 1.5] {
            let (w, h) = ((300.0 * scale) as u32, (600.0 * scale) as u32);
            let want = render(&flat, &images, &fonts, w, h, scale, Color::WHITE).unwrap();
            let got = render(&outer, &no_images, &no_fonts, w, h, scale, Color::WHITE).unwrap();
            assert!(want.data() == got.data(), "scale {scale}, backdrop {backdrop}");

            // The same in tiles by a raster thread.
            let raster = Rasterizer::new(1 << 20, DecodedImages::new(1 << 22));
            let none = RasterAssets::new(&outer, &no_fonts, &no_images);
            for y in (0..h).step_by(128) {
                let region = DeviceRect { x: 7, y: y as i32, width: 200, height: 128.min(h - y) };
                let tile = raster.render_region(&outer, &none, scale, Color::WHITE, region).unwrap();
                for (row, got) in tile.data().chunks(800).enumerate() {
                    let from = ((y as usize + row) * w as usize + 7) * 4;
                    assert!(want.data()[from..from + 800] == *got, "row {row} of the tile at {y}");
                }
            }
        }
    }
}

#[test]
fn an_image_becomes_a_list() {
    let (fonts, images) = (FontContext::new(), ImageStore::default());
    let id = images.add_rgba(1, 1, vec![0, 255, 0, 255]).unwrap();
    let other = images.add_rgba(1, 1, vec![0, 255, 0, 255]).unwrap();
    let mut inner = DisplayList::new();
    inner.fill_rect(Rect::new(0.0, 0.0, 500.0, 100.0), RED);
    inner.fill_rect(Rect::new(0.0, 100.0, 500.0, 500.0), BLUE);
    let inner = Arc::new(inner);
    let mut outer = DisplayList::new();
    // Enough for the image to be in a chunk with others.
    for i in 0..40 {
        outer.fill_rect(Rect::new(i as f32, 0.0, 1.0, 5.0), RED);
        if i == 12 {
            outer.image(id, Rect::new(10.0, 10.0, 40.0, 40.0), None, Sampling::Smooth);
            outer.image(other, Rect::new(60.0, 10.0, 10.0, 10.0), None, Sampling::Smooth);
        }
    }
    let assets = RasterAssets::default();
    let absent = images.add_rgba(1, 1, vec![0; 4]).unwrap();
    assert!(!outer.replace_image(absent, &inner, &assets, Point::default()));
    assert!(outer.replace_image(id, &inner, &assets, Point::new(0.0, 80.0)));
    let n = &outer.nested_lists()[0];
    assert_eq!((n.clip, n.origin), (Rect::new(10.0, 10.0, 40.0, 40.0), Point::new(10.0, -70.0)));
    let p = render(&outer, &images, &fonts, 80, 60, 1.0, Color::WHITE).unwrap();
    let at = |x: u32, y: u32| p.pixel(x, y).map(|p| (p.red(), p.green(), p.blue())).unwrap();
    assert_eq!(at(30, 29), (220, 30, 30));
    assert_eq!(at(30, 31), (30, 30, 220));
    assert_eq!(at(30, 51), (255, 255, 255));
    assert_eq!(at(65, 15), (0, 255, 0));
}

#[test]
fn damage_goes_through_frames() {
    let inner = |color: Color| {
        let mut l = DisplayList::new();
        l.fill_rect(Rect::new(0.0, 0.0, 300.0, 300.0), Color::WHITE);
        l.fill_rect(Rect::new(20.0, 50.0, 30.0, 10.0), color);
        l.fill_rect(Rect::new(0.0, 290.0, 30.0, 10.0), RED);
        Arc::new(l)
    };
    let outer = |list: &Arc<DisplayList>, first: Color, scroll: f32| {
        let mut l = DisplayList::new();
        l.fill_rect(Rect::new(0.0, 0.0, 5.0, 5.0), first);
        l.push_transform(Affine::translate(100.0, 0.0));
        l.nested_list(NestedList {
            list: list.clone(),
            assets: RasterAssets::default(),
            clip: Rect::new(10.0, 10.0, 35.0, 100.0),
            origin: Point::new(10.0, 10.0 - scroll),
        });
        l.pop_transform();
        l
    };
    let (a, same, b) = (inner(RED), inner(RED), inner(BLUE));
    let base = outer(&a, RED, 0.0);
    assert_eq!(base.changed_area(&outer(&a, RED, 0.0)), None);
    assert_eq!(base.changed_area(&outer(&same, RED, 0.0)), None);
    // Clipped at the right: 10 + 20 to 45.
    let part = Rect::new(130.0, 60.0, 15.0, 10.0);
    assert_eq!(base.changed_area(&outer(&b, RED, 0.0)), Some(part));
    assert_eq!(outer(&a, RED, 40.0).changed_area(&outer(&b, RED, 40.0)), Some(Rect::new(130.0, 20.0, 15.0, 10.0)));
    // With a change before it, too.
    assert_eq!(base.changed_area(&outer(&b, BLUE, 0.0)), Some(Rect::new(0.0, 0.0, 145.0, 70.0)));
    assert_eq!(base.changed_area(&outer(&a, BLUE, 0.0)), Some(Rect::new(0.0, 0.0, 5.0, 5.0)));
    // Scrolling shows all of the frame anew.
    assert_eq!(base.changed_area(&outer(&a, RED, 1.0)), Some(Rect::new(110.0, 10.0, 35.0, 100.0)));

    // What is not in the list, at two levels.
    let page = Arc::new(outer(&a, RED, 0.0));
    let top = outer(&page, RED, 0.0);
    assert_eq!(page.nested_area(&a, Rect::new(20.0, 50.0, 30.0, 10.0)), Some(part));
    assert_eq!(page.nested_area(&a, Rect::new(0.0, 290.0, 30.0, 10.0)), None);
    assert_eq!(top.nested_area(&page, Rect::new(0.0, 0.0, 5.0, 5.0)), Some(Rect::new(110.0, 10.0, 5.0, 5.0)));
    assert_eq!(top.nested_area(&a, Rect::new(20.0, 50.0, 30.0, 10.0)), None);
    assert_eq!(top.nested_area(&b, Rect::new(20.0, 50.0, 30.0, 10.0)), None);
}

#[test]
fn the_same_list_with_another_font_has_changed() {
    let fonts = |family: GenericFamily| {
        let fonts = FontContext::new();
        let mut l = DisplayList::new();
        let request = FontRequest { families: vec![FontFamily::Generic(family)], ..FontRequest::default() };
        for run in fonts.shape(" ", &request, 15.0) {
            l.shaped_run(&run, Point::new(0.0, 20.0), Color::BLACK, None);
        }
        let assets = RasterAssets::new(&l, &fonts, &ImageStore::default());
        (l, assets)
    };
    let clip = Rect::new(0.0, 0.0, 50.0, 50.0);
    let origin = Point::default();
    let (list, serif) = fonts(GenericFamily::Serif);
    let (_, mono) = fonts(GenericFamily::Monospace);
    let list = Arc::new(list);
    let page = |assets: &RasterAssets| {
        let mut l = DisplayList::new();
        l.nested_list(NestedList { list: list.clone(), assets: assets.clone(), clip, origin });
        l
    };
    assert_eq!(page(&serif).changed_area(&page(&serif)), None);
    assert_eq!(page(&serif).changed_area(&page(&mono)), Some(clip));
}

#[test]
fn endless_nesting_ends() {
    let (fonts, images) = (FontContext::new(), ImageStore::default());
    let mut list = Arc::new(DisplayList::new());
    for _ in 0..40 {
        let mut outer = DisplayList::new();
        outer.fill_rect(Rect::new(0.0, 0.0, 1.0, 1.0), RED);
        outer.backdrop(Rect::new(0.0, 0.0, 3.0, 3.0), CornerRadii::ZERO, 1.0, &[Filter::Blur(1.0)]);
        outer.nested_list(NestedList {
            list,
            assets: RasterAssets::default(),
            clip: Rect::new(1.0, 1.0, 50.0, 50.0),
            origin: Point::new(1.0, 1.0),
        });
        list = Arc::new(outer);
    }
    render(&list, &images, &fonts, 40, 40, 1.0, Color::WHITE).unwrap();
}
