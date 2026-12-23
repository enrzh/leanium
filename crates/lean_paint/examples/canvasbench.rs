//! Times canvas drawing on 1280 x 720 pixels: `canvasbench [rounds [name]]`.

use lean_paint::*;
use std::time::Instant;
use CanvasCommand as C;

/// A repeatable stream of numbers from 0 to `n`.
struct Numbers(u32);

impl Numbers {
    fn next(&mut self, n: f32) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1 << 24) as f32 * n
    }
    fn color(&mut self, a: f32) -> C {
        C::FillPaint(CanvasPaint::Color([
            self.next(1.0),
            self.next(1.0),
            self.next(1.0),
            a,
        ]))
    }
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(9);
    let (fonts, images) = (FontContext::new(), ImageStore::default());
    let res = CanvasResources {
        fonts: &fonts,
        images: &images,
    };
    let mut n = Numbers(1);
    let photo: Vec<u8> = (0..256 * 256 * 4)
        .map(|i| if i % 4 == 3 { 255 } else { (i / 64) as u8 })
        .collect();
    let photo = images.add_rgba(256, 256, photo).expect("an image");
    let mut tests: Vec<(&str, Vec<C>)> = Vec::new();

    let mut rects = |whole: bool, a: f32, count: usize| -> Vec<C> {
        let place = |v: f32| if whole { v.floor() } else { v };
        (0..count)
            .flat_map(|_| {
                let r = [
                    n.next(1200.0),
                    n.next(680.0),
                    5.0 + n.next(60.0),
                    5.0 + n.next(35.0),
                ];
                [n.color(a), C::FillRect(r.map(place))]
            })
            .collect()
    };
    tests.push(("10,000 rects, whole pixels", rects(true, 1.0, 10_000)));
    tests.push(("10,000 rects, any place", rects(false, 1.0, 10_000)));
    tests.push(("10,000 rects, half transparent", rects(false, 0.5, 10_000)));

    let mut paths = |stroke: bool| -> Vec<C> {
        (0..2000)
            .flat_map(|_| {
                let (x, y) = (n.next(1200.0), n.next(640.0));
                let mut p = CanvasPath::default();
                p.verbs.push(CanvasVerb::Move);
                p.points.push([x, y]);
                for i in 0..8 {
                    let k = if i % 2 == 0 { 3 } else { 1 };
                    p.verbs.push(if k == 3 {
                        CanvasVerb::Cubic
                    } else {
                        CanvasVerb::Line
                    });
                    p.points
                        .extend((0..k).map(|_| [x + n.next(80.0), y + n.next(80.0)]));
                }
                p.verbs.push(CanvasVerb::Close);
                [
                    n.color(1.0),
                    if stroke {
                        C::Stroke(p)
                    } else {
                        C::Fill {
                            path: p,
                            even_odd: false,
                        }
                    },
                ]
            })
            .collect()
    };
    tests.push(("2,000 filled paths", paths(false)));
    tests.push(("2,000 stroked paths", paths(true)));

    let mut texts = |size: f32, stroke: bool| -> Vec<C> {
        let font = CanvasFont {
            size,
            families: "Helvetica, sans-serif".into(),
            ..CanvasFont::default()
        };
        let mut out = vec![C::Font(font)];
        for i in 0..500 {
            let text = format!("Label {i}: the quick brown fox").into();
            out.extend([
                n.color(1.0),
                C::Text {
                    text,
                    at: [n.next(1100.0), 20.0 + n.next(680.0)],
                    max_width: None,
                    stroke,
                },
            ]);
        }
        out
    };
    tests.push(("500 texts, 14 px", texts(14.0, false)));
    tests.push(("500 texts, 14 px, outlines", texts(14.0, true)));

    let mut blits = |scale: f32| -> Vec<C> {
        (0..200)
            .map(|_| {
                let to = [
                    n.next(1000.0).floor(),
                    n.next(450.0).floor(),
                    256.0 * scale,
                    256.0 * scale,
                ];
                C::Image {
                    image: photo,
                    from: [0.0, 0.0, 256.0, 256.0],
                    to,
                }
            })
            .collect()
    };
    tests.push(("200 images, 256 x 256", blits(1.0)));
    tests.push(("200 images, scaled", blits(0.8)));
    let mut turned = vec![C::Transform([0.9, 0.3, -0.3, 0.9, 100.0, 0.0])];
    turned.extend(blits(0.8));
    tests.push(("200 images, turned", turned));

    let all = C::FillRect([0.0, 0.0, 1280.0, 720.0]);
    let gradient = |kind| {
        let stops = vec![
            (0.0, [1.0, 0.0, 0.0, 1.0]),
            (0.5, [0.0, 1.0, 0.0, 1.0]),
            (1.0, [0.0, 0.0, 1.0, 1.0]),
        ];
        C::FillPaint(CanvasPaint::Gradient(CanvasGradient { kind, stops }))
    };
    let kind = CanvasGradientKind::Linear {
        from: [0.0, 0.0],
        to: [1280.0, 720.0],
    };
    tests.push(("linear gradient, all", vec![gradient(kind), all.clone()]));
    let kind = CanvasGradientKind::Radial {
        from: [640.0, 360.0, 0.0],
        to: [600.0, 360.0, 600.0],
    };
    tests.push(("radial gradient, all", vec![gradient(kind), all]));
    let mut shadows = vec![C::Shadow {
        color: [0.0, 0.0, 0.0, 0.5],
        blur: 10.0,
        offset: [3.0, 3.0],
    }];
    shadows.extend((0..200).map(|_| C::FillRect([n.next(1200.0), n.next(640.0), 60.0, 40.0])));
    tests.push(("200 rects with shadows", shadows));

    let wanted = std::env::args().nth(2).unwrap_or_default();
    for (name, commands) in tests.iter().filter(|t| t.0.contains(&wanted)) {
        let mut s = CanvasSurface::new(1280, 720);
        s.replay(
            &[C::FillRect([0.0; 4]), C::FillRect([0.0, 0.0, 1.0, 1.0])],
            &res,
        );
        let mut times: Vec<f64> = (0..rounds)
            .map(|_| {
                let t = Instant::now();
                s.replay(commands, &res);
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "{name:32} {:8.2} ms   best {:8.2} ms",
            times[times.len() / 2],
            times[0]
        );
    }
    let mut s = CanvasSurface::new(1280, 720);
    println!("bytes when empty {}", s.bytes());
    s.replay(&tests[0].1, &res);
    println!("bytes when drawn {}", s.bytes());
    let time = |name: &str, f: &mut dyn FnMut() -> usize| {
        let t = Instant::now();
        let size = f();
        println!(
            "{name:32} {:8.2} ms   {size} bytes",
            t.elapsed().as_secs_f64() * 1e3
        );
    };
    time("getImageData, all", &mut || {
        s.read([0, 0, 1280, 720]).map_or(0, |v| v.len())
    });
    time("image/png", &mut || {
        s.encode("image/png", None).map_or(0, |v| v.1.len())
    });
    time("image/jpeg", &mut || {
        s.encode("image/jpeg", None).map_or(0, |v| v.1.len())
    });
    time("compress", &mut || {
        s.compress();
        s.bytes()
    });
    time("decompress", &mut || {
        s.read([0, 0, 1, 1]).map_or(0, |v| v.len())
    });
}
