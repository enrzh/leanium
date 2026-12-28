//! Draw controls before the browser transforms the frame. The same geometry
//! then applies to content, controls, clipping and pointer input.

use super::{Bar, Instant, PlayerControls};
use crate::tiles::PxRect;

pub(super) fn paint(
    (width, height, rgba): &mut (u32, u32, Vec<u8>),
    scale: f32,
    players: &[PlayerControls],
    bars: &[Bar],
    now: Instant,
) {
    let bounds = PxRect::new(0, 0, *width as i32, *height as i32);
    let stride = *width as usize * 4;
    if stride == 0 {
        return;
    }
    let mut fill = |r: PxRect, color: u32| {
        let r = r.intersect(&bounds);
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let [a, red, green, blue] = color.to_be_bytes();
        let keep = 255 - u32::from(a);
        for line in rgba
            .chunks_exact_mut(stride)
            .skip(r.y as usize)
            .take(r.h as usize)
        {
            for pixel in line[r.x as usize * 4..]
                .chunks_exact_mut(4)
                .take(r.w as usize)
            {
                for (to, over) in pixel.iter_mut().zip([red, green, blue, a]) {
                    *to = over.saturating_add(((u32::from(*to) * keep + 127) / 255) as u8);
                }
            }
        }
    };
    let px = |v: f32| (v * scale).clamp(-1e8, 1e8).round() as i32;
    for player in players {
        player.draw(|r, color| {
            let (x, y) = (px(r.x), px(r.y));
            fill(
                PxRect::new(x, y, px(r.right()) - x, px(r.bottom()) - y),
                color,
            );
        });
    }
    for bar in bars {
        crate::browser::bar_rects(bar, now, (0, 0), scale, &mut fill);
    }
}

#[test]
fn scaled_scrollbars_clip_and_fade_in_the_picture() {
    use lean_paint::{Rect, Scrollbar};
    use std::time::Duration;

    let now = Instant::now();
    let mut bar = Bar {
        shape: Scrollbar::new(Rect::new(0.0, 0.0, 100.0, 100.0), true, 400.0, 300.0),
        style: Default::default(),
        clip: Rect::new(0.0, 0.0, 100.0, 90.0),
        fixed: false,
        since: now,
        held: false,
    };
    bar.style.colors = Some([0xff0000ff, 0x0000ffff]);
    let at = |time| {
        let mut image = (200, 200, vec![0; 200 * 200 * 4]);
        paint(&mut image, 2.0, &[], &[bar], time);
        let sample = |y: usize| {
            let start = (y * 200 + 190) * 4;
            image.2[start..start + 4].to_vec()
        };
        (sample(160), sample(190))
    };
    assert_eq!(at(now), (vec![255, 0, 0, 255], vec![0; 4]));
    assert_eq!(at(now + Duration::from_secs(2)), (vec![0; 4], vec![0; 4]));
}
