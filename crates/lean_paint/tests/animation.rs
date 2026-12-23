//! Animated pictures through the image store, as a page drives them.

use lean_paint::*;
use std::time::Duration;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// 20 x 10, three whole frames: red and green for 100 ms and blue for 200 ms.
fn gif(repeat: Option<gif::Repeat>) -> Vec<u8> {
    let mut out = Vec::new();
    let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
    {
        let mut e = gif::Encoder::new(&mut out, 20, 10, &palette).unwrap();
        if let Some(r) = repeat {
            e.set_repeat(r).unwrap();
        }
        for (i, delay) in [10, 10, 20].into_iter().enumerate() {
            let frame = gif::Frame { width: 20, height: 10, delay, buffer: vec![i as u8; 200].into(), ..gif::Frame::default() };
            e.write_frame(&frame).unwrap();
        }
    }
    out
}

fn shown(images: &ImageStore, id: ImageId) -> [u8; 4] {
    let mut list = DisplayList::new();
    list.image(id, Rect::new(0.0, 0.0, 20.0, 10.0), None, Sampling::Smooth);
    let fonts = FontContext::without_system_fonts(FontBudget::default());
    let p = render(&list, images, &fonts, 20, 10, 1.0, Color::WHITE).unwrap();
    let c = p.pixel(10, 5).unwrap();
    // The same through what raster threads use.
    let assets = RasterAssets::new(&list, &fonts, images);
    let region = DeviceRect { x: 0, y: 0, width: 20, height: 10 };
    let r = Rasterizer::new(1 << 16, DecodedImages::new(1 << 20));
    let q = r.render_region(&list, &assets, 1.0, Color::WHITE, region).unwrap();
    assert_eq!(p.data(), q.data());
    [c.red(), c.green(), c.blue(), c.alpha()]
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

#[test]
fn a_page_drives_the_animation() {
    let images = ImageStore::default();
    let id = images.add(gif(Some(gif::Repeat::Infinite))).unwrap();
    let info = images.animation_info(id).unwrap();
    assert_eq!((info.frames, info.loops, info.loop_duration), (3, LoopCount::Infinite, ms(400)));
    // Without a call it is the first frame, as for any picture.
    assert_eq!(shown(&images, id), RED);

    let step = images.animate(id, ms(1000), Some((20.0, 10.0)));
    assert_eq!(step.changed, Some(PixelRect { x: 0, y: 0, width: 20, height: 10 }));
    assert_eq!(step.next_due, Some(ms(1100)));
    assert!(!step.finished);
    assert_eq!(shown(&images, id), RED);
    assert_eq!(images.memory_usage().decoded_bytes, 20 * 10 * 4);

    // Called early: nothing changes, and the same time is due.
    let step = images.animate(id, ms(1050), Some((20.0, 10.0)));
    assert_eq!((step.changed, step.next_due), (None, Some(ms(1100))));
    let step = images.animate(id, ms(1100), Some((20.0, 10.0)));
    assert!(step.changed.is_some());
    assert_eq!(step.next_due, Some(ms(1200)));
    assert_eq!(shown(&images, id), GREEN);
    // A late timer skips a frame.
    let step = images.animate(id, ms(1350), Some((20.0, 10.0)));
    assert_eq!(step.next_due, Some(ms(1400)));
    assert_eq!(shown(&images, id), BLUE);
    // And another play.
    images.animate(id, ms(1405), Some((20.0, 10.0)));
    assert_eq!(shown(&images, id), RED);

    // Out of sight: nothing decoded, memory back, the first frame if it is painted.
    let step = images.animate(id, ms(5000), None);
    assert_eq!((step.changed, step.next_due), (None, None));
    assert_eq!(images.memory_usage().decoded_bytes, 0);
    assert_eq!(shown(&images, id), RED);
    // Back after an hour: the frame that is due, without the hour's frames.
    let step = images.animate(id, ms(1000 + 3_600_000 + 250), Some((20.0, 10.0)));
    assert_eq!(shown(&images, id), BLUE);
    assert_eq!(step.next_due, Some(ms(1000 + 3_600_000 + 400)));
}

#[test]
fn pressure_frees_the_canvas_and_playback_recovers() {
    let images = ImageStore::default();
    let id = images.add(gif(Some(gif::Repeat::Infinite))).unwrap();
    images.animate(id, ms(0), Some((20.0, 10.0)));
    images.animate(id, ms(150), Some((20.0, 10.0)));
    assert_eq!(shown(&images, id), GREEN);
    assert!(images.purge_decoded() >= 800);
    assert_eq!(images.memory_usage().decoded_bytes, 0);
    let step = images.animate(id, ms(160), Some((20.0, 10.0)));
    assert!(step.changed.is_some());
    assert_eq!(shown(&images, id), GREEN);
    images.remove(id);
    assert_eq!(images.memory_usage().decoded_bytes, 0);
}

#[test]
fn a_small_place_gets_a_small_canvas() {
    let images = ImageStore::default();
    let id = images.add(gif(Some(gif::Repeat::Infinite))).unwrap();
    images.animate(id, ms(0), Some((10.0, 5.0)));
    assert_eq!(images.memory_usage().decoded_bytes, 10 * 5 * 4);
    assert_eq!(shown(&images, id), RED);
    // Needing more later: it is made again, larger.
    images.animate(id, ms(10), Some((20.0, 10.0)));
    assert_eq!(images.memory_usage().decoded_bytes, 20 * 10 * 4);
}

#[test]
fn the_last_play_ends_on_the_last_frame() {
    let images = ImageStore::default();
    // No extension: once.
    let id = images.add(gif(None)).unwrap();
    assert_eq!(images.animation_info(id).unwrap().loops, LoopCount::Times(1));
    let step = images.animate(id, ms(0), Some((20.0, 10.0)));
    assert!(!step.finished);
    let step = images.animate(id, ms(100_000), Some((20.0, 10.0)));
    assert_eq!((step.finished, step.next_due), (true, None));
    assert_eq!(shown(&images, id), BLUE);
    // A still is not an animation.
    let png = {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, 1, 1);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&[1, 2, 3, 255]).unwrap();
        out
    };
    let still = images.add(png).unwrap();
    assert_eq!(images.animation_info(still), None);
    assert_eq!(images.animate(still, ms(0), Some((1.0, 1.0))).next_due, None);
}
