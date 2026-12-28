//! Canvas 2D, checked against the text of the HTML standard with single
//! pixels.

use lean_paint::*;
use CanvasCommand as C;
use CanvasVerb::{Close, Cubic, Line, Move, Quad};

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const HALF: [f32; 4] = [1.0, 0.0, 0.0, 0.5];

const R: [u8; 4] = [255, 0, 0, 255];
const G: [u8; 4] = [0, 255, 0, 255];
const B: [u8; 4] = [0, 0, 255, 255];
const NONE: [u8; 4] = [0; 4];

struct Page {
    fonts: FontContext,
    images: ImageStore,
}

impl Page {
    fn new() -> Self {
        Self {
            fonts: FontContext::new(),
            images: ImageStore::default(),
        }
    }
    fn res(&self) -> CanvasResources<'_> {
        CanvasResources {
            fonts: &self.fonts,
            images: &self.images,
        }
    }
    fn draw(&self, w: u32, h: u32, commands: &[C]) -> CanvasSurface {
        let mut s = CanvasSurface::new(w, h);
        s.replay(commands, &self.res());
        s
    }
    fn image(&self, w: u32, h: u32, px: &[[u8; 4]]) -> ImageId {
        self.images
            .add_rgba(w, h, px.as_flattened().to_vec())
            .unwrap()
    }
}

fn draw(w: u32, h: u32, commands: &[C]) -> CanvasSurface {
    let page = Page {
        fonts: FontContext::without_system_fonts(FontBudget::default()),
        images: ImageStore::default(),
    };
    page.draw(w, h, commands)
}

fn px(s: &CanvasSurface, x: u32, y: u32) -> [u8; 4] {
    s.read([x, y, 1, 1]).unwrap().try_into().unwrap()
}

#[track_caller]
fn near(got: [u8; 4], want: [u8; 4], by: u8) {
    let ok = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= by);
    assert!(ok, "{got:?} is not {want:?}");
}

fn fill(c: [f32; 4]) -> C {
    C::FillPaint(CanvasPaint::Color(c))
}

fn stroke(c: [f32; 4]) -> C {
    C::StrokePaint(CanvasPaint::Color(c))
}

fn path(verbs: &[CanvasVerb], points: &[[f32; 2]]) -> CanvasPath {
    CanvasPath {
        verbs: verbs.to_vec(),
        points: points.to_vec(),
    }
}

fn poly(points: &[[f32; 2]]) -> CanvasPath {
    let mut verbs = vec![Line; points.len()];
    verbs[0] = Move;
    path(&verbs, points)
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> CanvasPath {
    let mut p = poly(&[[x, y], [x + w, y], [x + w, y + h], [x, y + h]]);
    p.verbs.push(Close);
    p
}

fn wide(width: f32) -> C {
    C::Line(CanvasLine {
        width,
        ..CanvasLine::default()
    })
}

// --- State and memory ---

#[test]
fn nothing_is_allocated_before_something_is_drawn() {
    let mut s = draw(
        1000,
        1000,
        &[
            fill(RED),
            C::Save,
            C::ClearRect([0.0, 0.0, 10.0, 10.0]),
            C::Restore,
        ],
    );
    assert_eq!(s.bytes(), 0);
    assert_eq!(s.take_damage(), None);
    assert_eq!(px(&s, 5, 5), NONE);
    // Outside, or on nothing.
    let out = [2000.0, 0.0, 10.0, 10.0];
    s = draw(
        1000,
        1000,
        &[
            C::FillRect(out),
            C::Composite(CanvasComposite::SourceAtop),
            C::FillRect([0.0, 0.0, 9.0, 9.0]),
        ],
    );
    assert_eq!(s.bytes(), 0);
    s = draw(1000, 1000, &[C::FillRect([0.0, 0.0, 1.0, 1.0])]);
    assert_eq!(s.bytes(), 4_000_000);
}

#[test]
fn sizes_that_cannot_be_are_ignored() {
    for (w, h) in [
        (0, 0),
        (0, 10),
        (40_000, 1),
        (32_000, 32_000),
        (u32::MAX, u32::MAX),
    ] {
        let mut s = draw(w, h, &[C::FillRect([0.0, 0.0, 10.0, 10.0])]);
        s.write([0, 0, 1, 1], &[1, 2, 3, 4]);
        assert_eq!(s.bytes(), 0, "{w} {h}");
        assert!(s.encode("image/png", None).is_none());
        assert_eq!(s.read([0, 0, 1, 1]).unwrap(), [0; 4]);
    }
    let s = draw(2, 2, &[]);
    assert!(s.read([0, 0, u32::MAX, u32::MAX]).is_none());
}

#[test]
fn save_and_restore_keep_all_of_the_state() {
    let s = draw(
        20,
        10,
        &[
            fill(GREEN),
            C::Save,
            fill(RED),
            C::Transform([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
            C::Alpha(0.5),
            C::Clip {
                path: rect(0.0, 0.0, 2.0, 2.0),
                even_odd: false,
            },
            C::Composite(CanvasComposite::Copy),
            C::Shadow {
                color: BLUE,
                blur: 0.0,
                offset: [3.0, 0.0],
            },
            C::Restore,
            C::FillRect([0.0, 0.0, 10.0, 10.0]),
            // One too many does nothing.
            C::Restore,
        ],
    );
    assert_eq!([px(&s, 0, 0), px(&s, 9, 9), px(&s, 10, 0)], [G, G, NONE]);
}

#[test]
fn a_reset_clears_pixels_state_and_stack() {
    let mut s = draw(
        10,
        10,
        &[
            fill(RED),
            C::Save,
            C::FillRect([0.0, 0.0, 10.0, 10.0]),
            C::Reset {
                width: 5,
                height: 4,
            },
            C::Restore,
        ],
    );
    assert_eq!((s.size(), s.bytes()), ((5, 4), 0));
    let page = Page::new();
    s.replay(&[C::FillRect([0.0, 0.0, 10.0, 10.0])], &page.res());
    assert_eq!(px(&s, 4, 3), [0, 0, 0, 255]);
    assert_eq!(s.bytes(), 80);
}

#[test]
fn damage_is_what_changed() {
    let page = Page::new();
    let mut s = CanvasSurface::new(100, 100);
    s.replay(&[C::FillRect([10.0, 20.0, 5.0, 5.0])], &page.res());
    let d = s.take_damage().unwrap();
    assert!(
        d.x >= 8 && d.y >= 18 && d.width <= 9 && d.height <= 9,
        "{d:?}"
    );
    assert_eq!(s.take_damage(), None);
    s.replay(
        &[
            C::Composite(CanvasComposite::Copy),
            C::FillRect([1.0, 1.0, 1.0, 1.0]),
        ],
        &page.res(),
    );
    let all = DeviceRect {
        x: 0,
        y: 0,
        width: 100,
        height: 100,
    };
    assert_eq!(s.take_damage(), Some(all));
    s.write([90, 90, 20, 20], &[255; 1600]);
    let d = s.take_damage().unwrap();
    assert_eq!((d.x, d.y, d.width, d.height), (90, 90, 10, 10));
}

// --- Rectangles, paths, clips ---

#[test]
fn rectangles_can_have_negative_sizes() {
    let s = draw(
        10,
        10,
        &[
            fill(GREEN),
            C::FillRect([8.0, 8.0, -4.0, -4.0]),
            C::ClearRect([6.0, 6.0, -1.0, -1.0]),
            C::FillRect([0.0, 0.0, 0.0, 9.0]),
        ],
    );
    assert_eq!(
        [px(&s, 4, 4), px(&s, 7, 7), px(&s, 3, 4), px(&s, 8, 7)],
        [G, G, NONE, NONE]
    );
    assert_eq!([px(&s, 5, 5), px(&s, 0, 0)], [NONE, NONE]);
}

#[test]
fn edges_between_pixels_are_smooth() {
    let s = draw(10, 10, &[C::FillRect([1.5, 1.0, 2.0, 1.25])]);
    let alphas: Vec<u8> = (0..5).map(|x| px(&s, x, 1)[3]).collect();
    assert_eq!(alphas, [0, 128, 255, 128, 0]);
    assert_eq!(px(&s, 2, 2)[3], 64);
}

#[test]
fn clear_rect_ignores_all_but_transform_and_clip() {
    let s = draw(
        10,
        10,
        &[
            fill(RED),
            C::FillRect([0.0, 0.0, 10.0, 10.0]),
            C::Alpha(0.0),
            C::Composite(CanvasComposite::DestinationOver),
            C::Shadow {
                color: BLUE,
                blur: 0.0,
                offset: [1.0, 1.0],
            },
            C::Clip {
                path: rect(0.0, 0.0, 5.0, 10.0),
                even_odd: false,
            },
            C::Transform([1.0, 0.0, 0.0, 1.0, 2.0, 0.0]),
            C::ClearRect([0.0, 0.0, 10.0, 5.0]),
        ],
    );
    assert_eq!(
        [
            px(&s, 1, 0),
            px(&s, 2, 0),
            px(&s, 4, 4),
            px(&s, 5, 0),
            px(&s, 3, 5)
        ],
        [R, NONE, NONE, R, R]
    );
}

#[test]
fn fill_rules_and_open_parts() {
    let mut p = rect(0.0, 0.0, 10.0, 10.0);
    let inner = rect(3.0, 3.0, 4.0, 4.0);
    p.verbs.extend(&inner.verbs);
    p.points.extend(&inner.points);
    let s = draw(
        10,
        10,
        &[
            fill(GREEN),
            C::Fill {
                path: p.clone(),
                even_odd: true,
            },
        ],
    );
    assert_eq!([px(&s, 1, 1), px(&s, 5, 5)], [G, NONE]);
    let s = draw(
        10,
        10,
        &[
            fill(GREEN),
            C::Fill {
                path: p,
                even_odd: false,
            },
        ],
    );
    assert_eq!(px(&s, 5, 5), G);
    // Filling closes parts without closing the path.
    let s = draw(
        10,
        10,
        &[
            fill(GREEN),
            C::Fill {
                path: poly(&[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]),
                even_odd: false,
            },
        ],
    );
    assert_eq!(px(&s, 0, 5), G);
}

#[test]
fn a_part_after_a_close_starts_at_the_same_point() {
    let p = path(
        &[Move, Line, Line, Close, Line, Line],
        &[[5.0, 5.0], [9.0, 5.0], [9.0, 9.0], [0.0, 5.0], [0.0, 0.0]],
    );
    let s = draw(
        10,
        10,
        &[
            fill(GREEN),
            C::Fill {
                path: p.clone(),
                even_odd: false,
            },
        ],
    );
    assert_eq!([px(&s, 8, 6), px(&s, 1, 3), px(&s, 8, 2)], [G, G, NONE]);
    let s = draw(10, 10, &[stroke(GREEN), wide(2.0), C::Stroke(p)]);
    assert_eq!(px(&s, 2, 4), G);
}

#[test]
fn curves_go_through_the_right_places() {
    // A quarter circle as a cubic, and a parabola with its top at y = 5.
    let k = 5.522_85;
    let c = path(
        &[Move, Cubic, Line],
        &[[10.0, 0.0], [10.0, k], [k, 10.0], [0.0, 10.0], [0.0, 0.0]],
    );
    let q = path(&[Move, Quad], &[[0.0, 20.0], [10.0, 10.0], [20.0, 20.0]]);
    let s = draw(
        20,
        20,
        &[
            fill(GREEN),
            C::Fill {
                path: c,
                even_odd: false,
            },
            C::Fill {
                path: q,
                even_odd: false,
            },
        ],
    );
    assert_eq!([px(&s, 6, 6), px(&s, 8, 8)], [G, NONE]);
    assert_eq!(
        [px(&s, 10, 16), px(&s, 10, 14), px(&s, 2, 16)],
        [G, NONE, NONE]
    );
}

#[test]
fn clips_intersect_and_an_empty_one_hides_all() {
    let clip = |p| C::Clip {
        path: p,
        even_odd: false,
    };
    let all = C::FillRect([0.0, 0.0, 20.0, 20.0]);
    let s = draw(
        20,
        20,
        &[
            fill(GREEN),
            clip(rect(0.0, 0.0, 10.0, 10.0)),
            clip(rect(5.0, 5.0, 10.0, 10.0)),
            all.clone(),
        ],
    );
    assert_eq!(
        [px(&s, 5, 5), px(&s, 9, 9), px(&s, 4, 4), px(&s, 10, 10)],
        [G, G, NONE, NONE]
    );
    let s = draw(
        20,
        20,
        &[fill(GREEN), clip(CanvasPath::default()), all.clone()],
    );
    assert_eq!(s.bytes(), 0);
    // A triangle, smooth along its long side.
    let s = draw(
        20,
        20,
        &[
            fill(GREEN),
            clip(poly(&[[0.0, 0.0], [20.0, 20.0], [0.0, 20.0]])),
            all,
        ],
    );
    assert_eq!([px(&s, 2, 10), px(&s, 10, 2)], [G, NONE]);
    near(px(&s, 7, 7), [0, 255, 0, 128], 1);
}

#[test]
fn transforms_apply_to_shapes_and_to_lines() {
    // Turned by 90 degrees around (10, 10), then twice as wide.
    let s = draw(
        20,
        20,
        &[
            fill(GREEN),
            C::Transform([0.0, 1.0, -1.0, 0.0, 10.0, 0.0]),
            C::FillRect([0.0, 0.0, 4.0, 8.0]),
        ],
    );
    assert_eq!(
        [px(&s, 9, 0), px(&s, 2, 3), px(&s, 1, 0), px(&s, 9, 4)],
        [G, G, NONE, NONE]
    );
    let s = draw(
        40,
        20,
        &[
            stroke(GREEN),
            wide(2.0),
            C::Transform([5.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            C::Stroke(poly(&[[4.0, 0.0], [4.0, 20.0]])),
        ],
    );
    assert_eq!(
        [px(&s, 15, 9), px(&s, 24, 9), px(&s, 14, 9), px(&s, 25, 9)],
        [G, G, NONE, NONE]
    );
    // One that flattens everything draws nothing.
    let s = draw(
        20,
        20,
        &[
            C::Transform([0.0; 6]),
            C::FillRect([0.0, 0.0, 9.0, 9.0]),
            C::StrokeRect([0.0, 0.0, 9.0, 9.0]),
        ],
    );
    assert_eq!(px(&s, 0, 0), NONE);
}

// --- Lines ---

fn line_style(cap: u8, join: u8) -> CanvasLine {
    CanvasLine {
        width: 10.0,
        cap,
        join,
        ..CanvasLine::default()
    }
}

#[test]
fn caps() {
    for (cap, beyond, corner) in [(0, NONE, NONE), (1, G, NONE), (2, G, G)] {
        let s = draw(
            40,
            40,
            &[
                stroke(GREEN),
                C::Line(line_style(cap, 0)),
                C::Stroke(poly(&[[10.0, 20.0], [30.0, 20.0]])),
            ],
        );
        assert_eq!(
            [px(&s, 20, 15), px(&s, 20, 24), px(&s, 20, 25)],
            [G, G, NONE],
            "{cap}"
        );
        assert_eq!([px(&s, 6, 20), px(&s, 5, 15)], [beyond, corner], "{cap}");
    }
}

#[test]
fn joins_and_the_miter_limit() {
    let corner = poly(&[[0.0, 20.0], [20.0, 20.0], [20.0, 40.0]]);
    let at = |line: CanvasLine| {
        let s = draw(
            40,
            40,
            &[stroke(GREEN), C::Line(line), C::Stroke(corner.clone())],
        );
        [px(&s, 24, 15), px(&s, 22, 17)]
    };
    assert_eq!(at(line_style(0, 0)), [G, G]);
    assert_eq!(at(line_style(0, 1)), [NONE, G]);
    let bevel = at(line_style(0, 2));
    assert_eq!(bevel[0], NONE);
    // A right angle has a miter of about 1.414 widths.
    let limited = CanvasLine {
        miter_limit: 1.4,
        ..line_style(0, 0)
    };
    assert_eq!(at(limited), bevel);
    let enough = CanvasLine {
        miter_limit: 1.42,
        ..line_style(0, 0)
    };
    assert_eq!(at(enough), [G, G]);
}

#[test]
fn dashes() {
    let line = |dash: &[f32], dash_offset| {
        C::Line(CanvasLine {
            width: 4.0,
            dash: dash.into(),
            dash_offset,
            ..CanvasLine::default()
        })
    };
    let row = |l: C| {
        let s = draw(
            40,
            10,
            &[
                stroke(GREEN),
                l,
                C::Stroke(poly(&[[0.0, 5.0], [40.0, 5.0]])),
            ],
        );
        [2, 7, 12, 17].map(|x| px(&s, x, 5) == G)
    };
    assert_eq!(row(line(&[5.0, 5.0], 0.0)), [true, false, true, false]);
    assert_eq!(row(line(&[5.0, 5.0], 5.0)), [false, true, false, true]);
    assert_eq!(row(line(&[5.0, 5.0], -5.0)), [false, true, false, true]);
    // All zero is a solid line.
    assert_eq!(row(line(&[0.0, 0.0], 0.0)), [true; 4]);
}

#[test]
fn lines_of_no_length_do_not_show() {
    for cap in 0..3 {
        let p = path(
            &[Move, Line, Move, Line, Close, Move],
            &[
                [10.0, 10.0],
                [10.0, 10.0],
                [30.0, 10.0],
                [30.0, 10.0],
                [20.0, 10.0],
            ],
        );
        let s = draw(40, 20, &[C::Line(line_style(cap, 1)), C::Stroke(p)]);
        assert_eq!(s.bytes(), 0, "{cap}");
    }
}

#[test]
fn stroked_rectangles() {
    let s = draw(
        20,
        20,
        &[
            stroke(GREEN),
            wide(2.0),
            C::StrokeRect([4.0, 4.0, 10.0, 10.0]),
        ],
    );
    assert_eq!(
        [px(&s, 3, 3), px(&s, 14, 14), px(&s, 9, 9), px(&s, 2, 9)],
        [G, G, NONE, NONE]
    );
    // Without a height it is a line, with nothing at all nothing.
    let s = draw(
        20,
        20,
        &[
            stroke(GREEN),
            wide(4.0),
            C::StrokeRect([4.0, 10.0, 10.0, 0.0]),
            C::StrokeRect([1.0, 1.0, 0.0, 0.0]),
        ],
    );
    assert_eq!(
        [px(&s, 5, 8), px(&s, 5, 11), px(&s, 3, 10), px(&s, 1, 1)],
        [G, G, NONE, NONE]
    );
}

// --- Colours, alpha, compositing ---

#[test]
fn colours_and_global_alpha() {
    let s = draw(
        4,
        4,
        &[
            fill(HALF),
            C::FillRect([0.0, 0.0, 1.0, 4.0]),
            C::Alpha(0.5),
            fill(RED),
            C::FillRect([1.0, 0.0, 1.0, 4.0]),
            fill(HALF),
            C::FillRect([2.0, 0.0, 1.0, 4.0]),
            C::Alpha(7.0),
            C::Alpha(f32::NAN),
            fill(RED),
            C::FillRect([3.0, 0.0, 1.0, 4.0]),
        ],
    );
    assert_eq!(px(&s, 0, 0), [255, 0, 0, 128]);
    assert_eq!(px(&s, 1, 0), [255, 0, 0, 128]);
    assert_eq!(px(&s, 2, 0), [255, 0, 0, 64]);
    assert_eq!(px(&s, 3, 0), [255, 0, 0, 128]);
}

/// Composites half-transparent green over half-transparent red by the formula
/// of the specification, in a place that both cover.
#[test]
fn porter_duff_follows_its_formula() {
    use CanvasComposite::*;
    let (sa, da) = (0.5, 0.75);
    let (s, d) = ([0.0, sa, 0.0, sa], [da, 0.0, 0.0, da]);
    for (op, fs, fd) in [
        (SourceOver, 1.0, 1.0 - sa),
        (SourceIn, da, 0.0),
        (SourceOut, 1.0 - da, 0.0),
        (SourceAtop, da, 1.0 - sa),
        (DestinationOver, 1.0 - da, 1.0),
        (DestinationIn, 0.0, sa),
        (DestinationOut, 0.0, 1.0 - sa),
        (DestinationAtop, 1.0 - da, sa),
        (Lighter, 1.0, 1.0),
        (Copy, 1.0, 0.0),
        (Xor, 1.0 - da, 1.0 - sa),
    ] {
        let got = draw(
            8,
            8,
            &[
                fill([1.0, 0.0, 0.0, da]),
                C::FillRect([0.0, 0.0, 6.0, 8.0]),
                C::Composite(op),
                fill([0.0, 1.0, 0.0, sa]),
                C::FillRect([3.0, 0.0, 5.0, 8.0]),
            ],
        );
        let mix = |s: [f32; 4], d: [f32; 4], fs: f32, fd: f32| {
            let c: [f32; 4] = std::array::from_fn(|i| (s[i] * fs + d[i] * fd).min(1.0));
            let a = c[3].max(1e-6);
            let straight = |v: f32| (v / a * 255.0).round() as u8;
            [
                straight(c[0]),
                straight(c[1]),
                straight(c[2]),
                (c[3] * 255.0).round() as u8,
            ]
        };
        let zero = [0.0; 4];
        near(px(&got, 4, 4), mix(s, d, fs, fd), 3);
        // Only one of them: with the other fully transparent.
        let only_d = match op {
            SourceIn | SourceOut | DestinationIn | DestinationAtop | Copy => zero,
            _ => d,
        };
        near(px(&got, 1, 4), mix(zero, only_d, 0.0, 1.0), 2);
        let only_s = match op {
            SourceIn | SourceAtop | DestinationIn | DestinationOut => zero,
            _ => s,
        };
        near(px(&got, 7, 4), mix(only_s, zero, 1.0, 0.0), 2);
    }
}

#[test]
fn unbounded_operations_stay_inside_the_clip() {
    let s = draw(
        10,
        10,
        &[
            fill(RED),
            C::FillRect([0.0, 0.0, 10.0, 10.0]),
            C::Clip {
                path: rect(0.0, 0.0, 5.0, 10.0),
                even_odd: false,
            },
            C::Composite(CanvasComposite::Copy),
            fill(GREEN),
            C::FillRect([0.0, 0.0, 2.0, 2.0]),
        ],
    );
    assert_eq!([px(&s, 0, 0), px(&s, 4, 4), px(&s, 6, 6)], [G, NONE, R]);
    // A transparent source clears, too.
    let s = draw(
        4,
        4,
        &[
            fill(RED),
            C::FillRect([0.0, 0.0, 4.0, 4.0]),
            C::Composite(CanvasComposite::Copy),
            fill([0.0; 4]),
            C::FillRect([0.0, 0.0, 1.0, 1.0]),
        ],
    );
    assert_eq!([px(&s, 0, 0), px(&s, 3, 3)], [NONE, NONE]);
}

#[test]
fn blend_modes() {
    use CanvasComposite::*;
    let (b, s) = (
        [200.0 / 255.0, 100.0 / 255.0, 50.0 / 255.0, 1.0],
        [100.0 / 255.0, 200.0 / 255.0, 250.0 / 255.0, 1.0],
    );
    for (op, want) in [
        (Multiply, [78, 78, 49, 255]),
        (Screen, [222, 222, 251, 255]),
        (Overlay, [188, 157, 98, 255]),
        (Darken, [100, 100, 50, 255]),
        (Lighten, [200, 200, 250, 255]),
        (ColorDodge, [255, 255, 255, 255]),
        (ColorBurn, [115, 57, 46, 255]),
        (HardLight, [157, 188, 247, 255]),
        (Difference, [100, 100, 200, 255]),
        (Exclusion, [143, 143, 202, 255]),
    ] {
        let got = draw(
            2,
            2,
            &[
                fill(b),
                C::FillRect([0.0, 0.0, 2.0, 2.0]),
                C::Composite(op),
                fill(s),
                C::FillRect([0.0, 0.0, 1.0, 2.0]),
            ],
        );
        near(px(&got, 0, 0), want, 1);
        near(px(&got, 1, 0), [200, 100, 50, 255], 0);
    }
    // Brightness of one side, colour of the other.
    for op in [Hue, Saturation, Color, Luminosity, SoftLight] {
        let got = draw(
            1,
            1,
            &[
                fill([0.5, 0.5, 0.5, 1.0]),
                C::FillRect([0.0, 0.0, 1.0, 1.0]),
                C::Composite(op),
                fill(s),
                C::FillRect([0.0, 0.0, 1.0, 1.0]),
            ],
        );
        let p = px(&got, 0, 0);
        let l =
            |p: [u8; 4]| 0.3 * f32::from(p[0]) + 0.59 * f32::from(p[1]) + 0.11 * f32::from(p[2]);
        match op {
            Hue | Saturation | Color => assert!((l(p) - 128.0).abs() < 2.0, "{op:?} {p:?}"),
            Luminosity => assert!(
                p[0].abs_diff(p[2]) <= 1 && (l(p) - 175.5).abs() < 2.0,
                "{p:?}"
            ),
            _ => assert!(p[0] < 128 && p[2] > 128, "{p:?}"),
        }
    }
}

// --- Gradients and patterns ---

fn gradient(kind: CanvasGradientKind, stops: &[(f32, [f32; 4])]) -> C {
    C::FillPaint(CanvasPaint::Gradient(CanvasGradient {
        kind,
        stops: stops.to_vec(),
    }))
}

const ACROSS: CanvasGradientKind = CanvasGradientKind::Linear {
    from: [0.0, 0.0],
    to: [100.0, 0.0],
};

#[test]
fn linear_gradients() {
    let all = C::FillRect([0.0, 0.0, 100.0, 4.0]);
    let s = draw(
        100,
        4,
        &[gradient(ACROSS, &[(0.0, RED), (1.0, BLUE)]), all.clone()],
    );
    near(px(&s, 0, 0), [254, 0, 1, 255], 1);
    near(px(&s, 49, 2), [129, 0, 126, 255], 2);
    // Before the first and after the last stop their colours go on; two stops
    // at one place make an edge.
    let s = draw(
        100,
        4,
        &[
            gradient(
                ACROSS,
                &[(0.2, RED), (0.5, RED), (0.5, GREEN), (0.7, GREEN)],
            ),
            all.clone(),
        ],
    );
    assert_eq!(
        [px(&s, 3, 0), px(&s, 49, 0), px(&s, 50, 0), px(&s, 99, 0)],
        [R, R, G, G]
    );
    // Colours are mixed without premultiplying: no dark in the middle, and the
    // colour of a transparent end counts.
    let s = draw(
        100,
        4,
        &[
            gradient(ACROSS, &[(0.0, RED), (1.0, [0.0, 0.0, 1.0, 0.0])]),
            all.clone(),
        ],
    );
    near(px(&s, 50, 0), [127, 0, 128, 127], 3);
    // The transform moves the gradient with the shape.
    let s = draw(
        100,
        4,
        &[
            gradient(ACROSS, &[(0.0, RED), (0.5, GREEN)]),
            C::Transform([0.5, 0.0, 0.0, 1.0, 50.0, 0.0]),
            all.clone(),
        ],
    );
    near(px(&s, 50, 0), [252, 3, 0, 255], 2);
    assert_eq!(px(&s, 80, 0), G);
    for nothing in [
        gradient(ACROSS, &[]),
        gradient(
            CanvasGradientKind::Linear {
                from: [3.0, 3.0],
                to: [3.0, 3.0],
            },
            &[(0.0, RED)],
        ),
        gradient(
            CanvasGradientKind::Radial {
                from: [3.0, 3.0, 1.0],
                to: [3.0, 3.0, 1.0],
            },
            &[(0.0, RED)],
        ),
    ] {
        assert_eq!(draw(100, 4, &[nothing, all.clone()]).bytes(), 0);
    }
}

#[test]
fn radial_gradients_between_two_circles() {
    let all = C::FillRect([0.0, 0.0, 100.0, 100.0]);
    let radial = |from, to| CanvasGradientKind::Radial { from, to };
    let stops = [(0.0, RED), (0.5, RED), (0.5, GREEN), (1.0, BLUE)];
    let s = draw(
        100,
        100,
        &[
            gradient(radial([50.0, 50.0, 0.0], [50.0, 50.0, 40.0]), &stops),
            all.clone(),
        ],
    );
    assert_eq!([px(&s, 50, 50), px(&s, 50, 66), px(&s, 95, 95)], [R, R, B]);
    near(px(&s, 50, 71), [0, 240, 15, 255], 10);
    // Two circles next to each other make a cone; behind its tip is nothing.
    let cone = radial([30.0, 50.0, 5.0], [60.0, 50.0, 20.0]);
    let s = draw(
        100,
        100,
        &[gradient(cone, &[(0.0, RED), (1.0, GREEN)]), all.clone()],
    );
    assert_eq!([px(&s, 10, 50), px(&s, 21, 50)], [NONE, R]);
    assert_eq!(px(&s, 90, 50), G);
    assert_eq!(px(&s, 22, 90), NONE);
    // Equal radii: a strip.
    let strip = radial([30.0, 50.0, 10.0], [70.0, 50.0, 10.0]);
    let s = draw(
        100,
        100,
        &[gradient(strip, &[(0.0, RED), (1.0, GREEN)]), all],
    );
    assert_eq!(
        [px(&s, 5, 50), px(&s, 95, 50), px(&s, 50, 30)],
        [R, G, NONE]
    );
}

#[test]
fn conic_gradients_start_at_the_x_axis_and_go_clockwise() {
    let kind = CanvasGradientKind::Conic {
        angle: 0.0,
        center: [50.0, 50.0],
    };
    let stops = [
        (0.0, RED),
        (0.25, RED),
        (0.25, GREEN),
        (0.5, GREEN),
        (0.5, BLUE),
        (1.0, BLUE),
    ];
    let all = C::FillRect([0.0, 0.0, 100.0, 100.0]);
    let s = draw(100, 100, &[gradient(kind, &stops), all.clone()]);
    assert_eq!(
        [
            px(&s, 80, 80),
            px(&s, 20, 80),
            px(&s, 20, 20),
            px(&s, 80, 20)
        ],
        [R, G, B, B]
    );
    let kind = CanvasGradientKind::Conic {
        angle: std::f32::consts::FRAC_PI_2,
        center: [50.0, 50.0],
    };
    let s = draw(100, 100, &[gradient(kind, &stops), all]);
    assert_eq!([px(&s, 20, 80), px(&s, 20, 20), px(&s, 80, 80)], [R, G, B]);
}

#[test]
fn patterns_repeat_along_the_axes_they_are_asked_to() {
    let page = Page::new();
    let image = page.image(2, 2, &[R, G, B, [9, 9, 9, 255]]);
    let paint = |repeat, transform| {
        C::FillPaint(CanvasPaint::Pattern {
            image,
            repeat,
            transform,
        })
    };
    let still = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let all = C::FillRect([0.0, 0.0, 10.0, 10.0]);
    let s = page.draw(10, 10, &[paint([true, true], still), all.clone()]);
    assert_eq!([px(&s, 0, 0), px(&s, 7, 8), px(&s, 4, 9)], [R, G, B]);
    let s = page.draw(10, 10, &[paint([true, false], still), all.clone()]);
    assert_eq!([px(&s, 9, 0), px(&s, 0, 2)], [G, NONE]);
    let s = page.draw(10, 10, &[paint([false, false], still), all.clone()]);
    assert_eq!([px(&s, 0, 1), px(&s, 2, 0)], [B, NONE]);
    // Moved, and turned by 90 degrees.
    let s = page.draw(
        10,
        10,
        &[
            paint([true, true], [1.0, 0.0, 0.0, 1.0, 1.0, 0.0]),
            all.clone(),
        ],
    );
    assert_eq!([px(&s, 0, 0), px(&s, 1, 0)], [G, R]);
    let s = page.draw(
        10,
        10,
        &[
            C::Smoothing(false, 0),
            paint([true, true], [0.0, 1.0, -1.0, 0.0, 0.0, 0.0]),
            all,
        ],
    );
    assert_eq!([px(&s, 1, 0), px(&s, 1, 1), px(&s, 0, 0)], [R, G, B]);
}

// --- Shadows and filters ---

#[test]
fn shadows_fall_below_and_ignore_the_transform() {
    let s = draw(
        40,
        40,
        &[
            fill(RED),
            C::Shadow {
                color: BLUE,
                blur: 0.0,
                offset: [10.0, 5.0],
            },
            C::Transform([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
            C::FillRect([2.0, 2.0, 8.0, 8.0]),
        ],
    );
    assert_eq!(
        [px(&s, 5, 5), px(&s, 19, 19), px(&s, 25, 20), px(&s, 29, 24)],
        [R, R, B, B]
    );
    assert_eq!([px(&s, 30, 20), px(&s, 10, 25)], [NONE, NONE]);
    // No shadow without offset and blur.
    let s = draw(
        9,
        9,
        &[
            C::Shadow {
                color: BLUE,
                blur: 0.0,
                offset: [0.0, 0.0],
            },
            fill(HALF),
            C::FillRect([0.0, 0.0, 9.0, 9.0]),
        ],
    );
    assert_eq!(px(&s, 4, 4), [255, 0, 0, 128]);
    // Its opacity is that of the shape times its own.
    let s = draw(
        20,
        9,
        &[
            C::Shadow {
                color: [0.0, 0.0, 1.0, 0.5],
                blur: 0.0,
                offset: [10.0, 0.0],
            },
            C::Alpha(0.5),
            fill(RED),
            C::FillRect([0.0, 0.0, 9.0, 9.0]),
        ],
    );
    near(px(&s, 14, 4), [0, 0, 255, 64], 1);
    // From something outside.
    let s = draw(
        20,
        9,
        &[
            C::Shadow {
                color: BLUE,
                blur: 0.0,
                offset: [100.0, 0.0],
            },
            C::FillRect([-100.0, 0.0, 9.0, 9.0]),
        ],
    );
    assert_eq!([px(&s, 4, 4), px(&s, 10, 4)], [B, NONE]);
}

#[test]
fn shadow_blur_is_twice_the_standard_deviation() {
    // At the edge of a wide shape half of it is left; one deviation further
    // out it is 16 percent, two further 2 percent.
    let s = draw(
        200,
        100,
        &[
            C::Shadow {
                color: BLUE,
                blur: 20.0,
                offset: [0.0, 1000.0],
            },
            C::FillRect([-500.0, -1000.0, 600.0, 200.0]),
        ],
    );
    let a = |x| f32::from(px(&s, x, 50)[3]) / 255.0;
    assert!((a(20) - 1.0).abs() < 0.01);
    assert!((a(99) - 0.5).abs() < 0.04, "{}", a(99));
    assert!((a(110) - 0.16).abs() < 0.03, "{}", a(110));
    assert!(a(120) < 0.04 && a(135) == 0.0);
}

#[test]
fn shadows_use_the_composite_operation_and_the_clip() {
    let s = draw(
        20,
        10,
        &[
            fill(GREEN),
            C::FillRect([10.0, 0.0, 5.0, 10.0]),
            C::Composite(CanvasComposite::DestinationOver),
            C::Shadow {
                color: BLUE,
                blur: 0.0,
                offset: [10.0, 0.0],
            },
            C::Clip {
                path: rect(0.0, 0.0, 18.0, 10.0),
                even_odd: false,
            },
            fill(RED),
            C::FillRect([0.0, 0.0, 10.0, 10.0]),
        ],
    );
    assert_eq!(
        [px(&s, 5, 5), px(&s, 12, 5), px(&s, 16, 5), px(&s, 19, 5)],
        [R, G, B, NONE]
    );
    let s = draw(
        20,
        10,
        &[
            C::Composite(CanvasComposite::Copy),
            C::Shadow {
                color: BLUE,
                blur: 0.0,
                offset: [10.0, 0.0],
            },
            fill(RED),
            C::FillRect([0.0, 0.0, 10.0, 10.0]),
        ],
    );
    assert_eq!([px(&s, 5, 5), px(&s, 12, 5)], [R, NONE]);
}

#[test]
fn filters_apply_before_shadow_and_opacity() {
    let s = draw(
        30,
        30,
        &[
            C::Filter(vec![Filter::Invert(1.0)]),
            fill([1.0, 1.0, 0.0, 1.0]),
            C::FillRect([0.0, 0.0, 10.0, 10.0]),
            C::Filter(vec![Filter::DropShadow {
                offset: Point::new(10.0, 0.0),
                sigma: 0.0,
                color: Color::rgb(0, 255, 0),
            }]),
            fill(RED),
            C::FillRect([0.0, 20.0, 10.0, 10.0]),
            C::Filter(vec![]),
            C::FillRect([25.0, 0.0, 5.0, 5.0]),
        ],
    );
    assert_eq!(
        [px(&s, 5, 5), px(&s, 5, 25), px(&s, 15, 25), px(&s, 27, 2)],
        [B, R, G, R]
    );
    let s = draw(
        60,
        60,
        &[
            C::Filter(vec![Filter::Blur(5.0)]),
            fill(RED),
            C::FillRect([20.0, 20.0, 20.0, 20.0]),
        ],
    );
    assert!(
        px(&s, 30, 30)[3] > 200 && (90..160).contains(&px(&s, 20, 30)[3]) && px(&s, 14, 30)[3] > 5
    );
}

// --- Images ---

fn image(image: ImageId, from: [f32; 4], to: [f32; 4]) -> C {
    C::Image { image, from, to }
}

#[test]
fn parts_of_images_are_placed_scaled_and_turned_around() {
    let page = Page::new();
    let id = page.image(2, 2, &[R, G, B, [0, 0, 0, 128]]);
    let whole = [0.0, 0.0, 2.0, 2.0];
    let hard = C::Smoothing(false, 0);
    let s = page.draw(10, 10, &[image(id, whole, [1.0, 1.0, 2.0, 2.0])]);
    assert_eq!(
        [
            px(&s, 1, 1),
            px(&s, 2, 1),
            px(&s, 1, 2),
            px(&s, 2, 2),
            px(&s, 3, 1)
        ],
        [R, G, B, [0, 0, 0, 128], NONE]
    );
    let s = page.draw(
        10,
        10,
        &[hard.clone(), image(id, whole, [0.0, 0.0, 10.0, 10.0])],
    );
    assert_eq!([px(&s, 4, 4), px(&s, 5, 4), px(&s, 4, 5)], [R, G, B]);
    let s = page.draw(
        10,
        10,
        &[
            hard.clone(),
            image(id, [1.0, 0.0, 1.0, 1.0], [0.0, 0.0, 10.0, 10.0]),
        ],
    );
    assert_eq!([px(&s, 0, 0), px(&s, 9, 9)], [G, G]);
    // Smoothing does not reach into the rest of the image.
    let s = page.draw(
        10,
        10,
        &[image(id, [1.0, 0.0, 1.0, 1.0], [0.0, 0.0, 10.0, 10.0])],
    );
    assert_eq!([px(&s, 0, 0), px(&s, 9, 9)], [G, G]);
    // A part that reaches out of the image leaves its place empty.
    let s = page.draw(
        10,
        10,
        &[
            hard.clone(),
            image(id, [-2.0, 0.0, 4.0, 2.0], [0.0, 0.0, 8.0, 4.0]),
        ],
    );
    assert_eq!(
        [px(&s, 3, 0), px(&s, 4, 0), px(&s, 7, 0), px(&s, 8, 0)],
        [NONE, R, G, NONE]
    );
    let s = page.draw(
        10,
        10,
        &[hard.clone(), image(id, whole, [10.0, 0.0, -10.0, 10.0])],
    );
    assert_eq!([px(&s, 1, 1), px(&s, 8, 1)], [G, R]);
    let s = page.draw(
        10,
        10,
        &[
            hard,
            C::Alpha(0.5),
            C::Transform([0.0, 1.0, -1.0, 0.0, 10.0, 0.0]),
            image(id, whole, [0.0, 0.0, 10.0, 10.0]),
        ],
    );
    assert_eq!(
        [px(&s, 8, 1), px(&s, 8, 8)],
        [[255, 0, 0, 128], [0, 255, 0, 128]]
    );
    // Between two pixels the smooth picture is a mix.
    let s = page.draw(20, 20, &[image(id, whole, [0.0, 0.0, 20.0, 20.0])]);
    let p = px(&s, 10, 1);
    assert!(p[0] > 90 && p[1] > 90 && p[2] == 0, "{p:?}");
}

#[test]
fn good_smoothing_averages_when_making_smaller() {
    let page = Page::new();
    let stripes: Vec<[u8; 4]> = (0..64 * 64)
        .map(|i| if i % 8 == 0 { [255; 4] } else { [0, 0, 0, 255] })
        .collect();
    let source = page.image(64, 64, &stripes);
    let canvas = page.draw(
        64,
        64,
        &[image(
            source,
            [0.0, 0.0, 64.0, 64.0],
            [0.0, 0.0, 64.0, 64.0],
        )],
    );
    let id = canvas.show(&page.images);
    let s = page.draw(
        8,
        8,
        &[
            C::Smoothing(true, 2),
            image(id, [0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 8.0, 8.0]),
        ],
    );
    for x in 0..8 {
        near(px(&s, x, 4), [32, 32, 32, 255], 1);
    }
}

#[test]
fn canvases_draw_others_and_themselves_as_they_are_then() {
    let page = Page::new();
    let mut a = page.draw(4, 4, &[fill(RED), C::FillRect([0.0, 0.0, 4.0, 4.0])]);
    let id = a.show(&page.images);
    let still = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let whole = [0.0, 0.0, 4.0, 4.0];
    let mut b = page.draw(
        8,
        8,
        &[
            image(id, whole, whole),
            C::FillPaint(CanvasPaint::Pattern {
                image: id,
                repeat: [true; 2],
                transform: still,
            }),
        ],
    );
    a.replay(
        &[fill(GREEN), C::FillRect([0.0, 0.0, 4.0, 4.0])],
        &page.res(),
    );
    assert_eq!([px(&a, 0, 0), px(&b, 0, 0)], [G, R]);
    // The pattern is a copy from before.
    b.replay(
        &[
            C::FillRect([4.0, 0.0, 4.0, 4.0]),
            image(id, whole, [0.0, 4.0, 4.0, 4.0]),
        ],
        &page.res(),
    );
    assert_eq!([px(&b, 5, 1), px(&b, 1, 5)], [R, G]);
    // Moving its own pixels; what is drawn is what was there before.
    let own = b.show(&page.images);
    b.replay(
        &[image(own, [0.0, 0.0, 8.0, 8.0], [0.0, 2.0, 8.0, 8.0])],
        &page.res(),
    );
    assert_eq!([px(&b, 1, 1), px(&b, 1, 5), px(&b, 1, 6)], [R, R, G]);
    let pattern = CanvasPaint::Pattern {
        image: own,
        repeat: [true; 2],
        transform: still,
    };
    b.replay(
        &[
            C::FillPaint(pattern),
            C::FillRect([4.0, 4.0, 4.0, 4.0]),
            fill(BLUE),
            C::FillRect([0.0, 0.0, 8.0, 8.0]),
        ],
        &page.res(),
    );
    assert_eq!(px(&b, 7, 7), B);
}

// --- Pixels in and out ---

#[test]
fn pixels_come_back_as_they_were_written() {
    let mut s = CanvasSurface::new(4, 4);
    let page = Page::new();
    s.replay(
        &[
            C::Alpha(0.1),
            C::Clip {
                path: CanvasPath::default(),
                even_odd: false,
            },
        ],
        &page.res(),
    );
    let data = [
        10, 20, 30, 255, 200, 100, 50, 128, 7, 7, 7, 0, 255, 255, 255, 1,
    ];
    s.write([1, 1, 2, 2], &data);
    let back = s.read([1, 1, 2, 2]).unwrap();
    assert_eq!(back[..4], data[..4]);
    near(back[4..8].try_into().unwrap(), [200, 100, 50, 128], 1);
    assert_eq!(back[8..], [0, 0, 0, 0, 255, 255, 255, 1]);
    // Beyond the edge there is nothing, and data that is too short is fine.
    let edge = s.read([3, 3, 3, 2]).unwrap();
    assert_eq!(edge, [0; 24]);
    s.write([3, 3, 9, 9], &[255; 40]);
    s.write([9, 9, 1, 1], &[255; 4]);
    s.write([u32::MAX, u32::MAX, u32::MAX, u32::MAX], &[255; 4]);
    assert_eq!(px(&s, 3, 3), [255; 4]);
}

#[test]
fn files_have_the_type_asked_for() {
    let s = draw(3, 2, &[fill(HALF), C::FillRect([0.0, 0.0, 3.0, 2.0])]);
    for (kind, want) in [
        ("image/png", "image/png"),
        ("IMAGE/JPEG", "image/jpeg"),
        ("image/webp", "image/webp"),
        ("image/bmp", "image/png"),
    ] {
        let (got, file) = s.encode(kind, Some(1.0)).unwrap();
        assert_eq!(got, want);
        let mut back = CanvasSurface::new(1, 1);
        assert_eq!(back.decode(&file, 100), Some((3, 2)));
        // JPEG has no transparency; it is over black.
        match got {
            "image/jpeg" => near(px(&back, 1, 1), [128, 0, 0, 255], 3),
            _ => near(px(&back, 1, 1), [255, 0, 0, 128], 1),
        }
        assert_eq!(back.decode(&file, 5), None);
    }
    let quality = |q| s.encode("image/jpeg", q).unwrap().1;
    assert_eq!(quality(Some(9.0)), quality(None));
    assert_ne!(quality(Some(0.0)), quality(Some(1.0)));
    // A canvas on which nothing was drawn is a file, too.
    assert!(draw(3, 2, &[]).encode("image/png", None).is_some());
    assert_eq!(CanvasSurface::new(1, 1).decode(b"no picture", 100), None);
}

#[test]
fn webp_files_trade_looks_for_size() {
    // Odd sizes, soft colours, an edge and transparency.
    let (w, h) = (163u32, 97u32);
    let picture = |alpha: bool| {
        let mut s = CanvasSurface::new(w, h);
        let data: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let wave = ((x as f32 / 19.0).sin() * (y as f32 / 17.0).cos() * 60.0 + 128.0) as u8;
                let a = if alpha && x > 100 { (y * 2) as u8 } else { 255 };
                [wave, (x + y / 2) as u8, if x >= 64 { 200 } else { 40 }, a]
            })
            .collect();
        s.write([0, 0, w, h], &data);
        s
    };
    for alpha in [false, true] {
        let s = picture(alpha);
        let want = s.read([0, 0, w, h]).unwrap();
        // Mean error of premultiplied colours, and size.
        let test = |q: Option<f64>| {
            let (kind, file) = s.encode("image/webp", q).unwrap();
            assert_eq!(kind, "image/webp");
            let mut back = CanvasSurface::new(1, 1);
            assert_eq!(back.decode(&file, 1 << 20), Some((w, h)));
            let got = back.read([0, 0, w, h]).unwrap();
            let mut sum = 0.0;
            for (a, b) in want.chunks(4).zip(got.chunks(4)) {
                assert!(a[3].abs_diff(b[3]) <= 1, "transparency has no loss");
                for i in 0..3 {
                    let e = (f64::from(a[i]) - f64::from(b[i])) * f64::from(a[3]) / 255.0;
                    sum += e * e;
                }
            }
            ((sum / f64::from(w * h * 3)).sqrt(), file.len())
        };
        let (low, usual, best) = (test(Some(0.2)), test(None), test(Some(1.0)));
        println!("alpha {alpha}: low {low:?}, usual {usual:?}, best {best:?}");
        assert!(best.0 < 0.8, "{best:?}");
        assert!(usual.0 < 8.0 && usual.0 < low.0, "{usual:?} {low:?}");
        assert!(low.1 < usual.1 && usual.1 < best.1);
        assert_eq!(usual, test(Some(0.8)));
        assert_eq!(usual, test(Some(7.0)));
    }
}

// --- Text ---

fn font(size: f32) -> CanvasFont {
    CanvasFont {
        size,
        ..CanvasFont::default()
    }
}

fn text(text: &str, at: [f32; 2]) -> C {
    C::Text {
        text: text.into(),
        at,
        max_width: None,
        stroke: false,
    }
}

/// The box of all pixels that are not transparent: left, top, right, bottom.
fn ink(s: &CanvasSurface) -> [f64; 4] {
    let (w, h) = s.size();
    let data = s.read([0, 0, w, h]).unwrap();
    let mut b = [w, h, 0, 0];
    for (i, p) in data.as_chunks::<4>().0.iter().enumerate() {
        if p[3] > 40 {
            let (x, y) = (i as u32 % w, i as u32 / w);
            b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
        }
    }
    b.map(f64::from)
}

#[track_caller]
fn close_to(got: f64, want: f64, by: f64) {
    assert!((got - want).abs() <= by, "{got} is not {want}");
}

#[test]
fn metrics_are_those_of_the_drawn_text() {
    let page = Page::new();
    let f = font(40.0);
    let m = measure_canvas_text(&page.fonts, &f, "Hxgp");
    let s = page.draw(300, 100, &[C::Font(f.clone()), text("Hxgp", [50.0, 60.0])]);
    let i = ink(&s);
    close_to(50.0 - m.ink[0], i[0], 1.1);
    close_to(50.0 + m.ink[1], i[2], 1.1);
    close_to(60.0 - m.ink[2], i[1], 1.1);
    close_to(60.0 + m.ink[3], i[3], 1.1);
    assert!(m.width > 60.0 && m.font[0] > 25.0 && m.font[1] > 5.0);
    let two = measure_canvas_text(&page.fonts, &f, "HxgpHxgp");
    close_to(two.width, 2.0 * m.width, 0.5);
    let empty = measure_canvas_text(&page.fonts, &f, "");
    assert_eq!((empty.width, empty.ink), (0.0, [0.0; 4]));
    assert!(empty.font[0] > 25.0);
    let spaced = CanvasFont {
        letter_spacing: 3.0,
        ..f.clone()
    };
    close_to(
        measure_canvas_text(&page.fonts, &spaced, "Hxgp").width,
        m.width + 12.0,
        0.6,
    );
    for size in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert_eq!(
            measure_canvas_text(&page.fonts, &font(size), "a"),
            CanvasTextMetrics::default()
        );
    }
}

#[test]
fn alignment_and_direction() {
    let page = Page::new();
    let width = measure_canvas_text(&page.fonts, &font(30.0), "HHH").width;
    let left = |align, rtl| {
        let f = CanvasFont {
            align,
            rtl,
            ..font(30.0)
        };
        ink(&page.draw(300, 60, &[C::Font(f), text("HHH", [150.0, 40.0])]))[0]
    };
    let start = left(2, false);
    close_to(start, 152.0, 3.0);
    close_to(left(0, false), start, 0.0);
    close_to(left(1, true), start, 0.0);
    close_to(left(3, false), start - width, 1.0);
    close_to(left(0, true), start - width, 1.0);
    close_to(left(1, false), start - width, 1.0);
    close_to(left(4, false), start - width / 2.0, 1.0);
}

#[test]
fn baselines_go_from_top_to_bottom() {
    let page = Page::new();
    let bottom = |baseline| {
        let f = CanvasFont {
            baseline,
            ..font(40.0)
        };
        ink(&page.draw(100, 200, &[C::Font(f), text("H", [10.0, 100.0])]))[3]
    };
    let [alphabetic, top, hanging, middle, ideographic, low] = [0, 1, 2, 3, 4, 5].map(bottom);
    close_to(alphabetic, 100.0, 1.0);
    assert!(
        top > hanging - 6.0 && hanging > middle && middle > alphabetic,
        "{top} {hanging} {middle}"
    );
    assert!(alphabetic > ideographic && alphabetic > low);
    // Top and bottom are an em apart.
    close_to(top - low, 40.0, 1.0);
}

#[test]
fn a_maximum_width_makes_text_narrower() {
    let page = Page::new();
    let limited = |max_width, x| {
        let c = C::Text {
            text: "HHHHHHHH".into(),
            at: [x, 40.0],
            max_width,
            stroke: false,
        };
        ink(&page.draw(400, 60, &[C::Font(font(30.0)), c]))
    };
    let free = limited(None, 10.0);
    assert_eq!(limited(Some(1000.0), 10.0), free);
    let narrow = limited(Some(60.0), 10.0);
    close_to(
        narrow[2] - narrow[0],
        (free[2] - free[0]) * 60.0
            / f64::from(measure_canvas_text(&page.fonts, &font(30.0), "HHHHHHHH").width as f32),
        2.0,
    );
    close_to(narrow[3] - narrow[1], free[3] - free[1], 1.0);
    let c = C::Text {
        text: "H".into(),
        at: [10.0, 40.0],
        max_width: Some(0.0),
        stroke: false,
    };
    assert_eq!(page.draw(40, 40, &[c]).bytes(), 0);
}

#[test]
fn text_takes_paints_strokes_and_transforms() {
    let page = Page::new();
    let big = C::Font(font(80.0));
    // The bar of an H is solid when filled, and hollow as an outline.
    let bar = |s: &CanvasSurface| {
        let i = ink(s).map(|v| v as u32);
        let x = i[0] + 3;
        (0..8)
            .map(|d| px(s, x + d, (i[1] + i[3]) / 2)[3])
            .collect::<Vec<_>>()
    };
    let filled = page.draw(100, 100, &[big.clone(), text("H", [10.0, 80.0])]);
    assert!(bar(&filled)[0] == 255);
    let line = C::Line(CanvasLine {
        width: 1.0,
        ..CanvasLine::default()
    });
    let outline = C::Text {
        text: "H".into(),
        at: [10.0, 80.0],
        max_width: None,
        stroke: true,
    };
    let hollow = page.draw(100, 100, &[big.clone(), line, stroke(GREEN), outline]);
    assert!(bar(&hollow).contains(&0));
    let s = page.draw(
        100,
        100,
        &[
            big.clone(),
            gradient(
                ACROSS,
                &[(0.0, RED), (0.35, RED), (0.35, GREEN), (1.0, GREEN)],
            ),
            text("H", [10.0, 80.0]),
        ],
    );
    let i = ink(&s).map(|v| v as u32);
    assert_eq!(
        [px(&s, i[0] + 4, i[1] + 5), px(&s, i[2] - 5, i[1] + 5)],
        [R, G]
    );
    // Turned by 90 degrees it is as wide as it was high.
    let turned = page.draw(
        100,
        100,
        &[
            big,
            C::Transform([0.0, 1.0, -1.0, 0.0, 20.0, 10.0]),
            text("H", [0.0, 0.0]),
        ],
    );
    let (a, b) = (ink(&filled), ink(&turned));
    close_to(b[2] - b[0], a[3] - a[1], 1.0);
    close_to(b[3] - b[1], a[2] - a[0], 1.0);
}

#[test]
fn bidi_text_and_small_capitals() {
    let page = Page::new();
    let m = |f: &CanvasFont, t: &str| measure_canvas_text(&page.fonts, f, t).width;
    let f = font(30.0);
    close_to(
        m(&f, "abc \u{5d0}\u{5d1} 12"),
        m(&f, "abc ") + m(&f, "\u{5d0}\u{5d1}") + m(&f, " 12"),
        1.0,
    );
    let small = CanvasFont {
        small_caps: true,
        ..f.clone()
    };
    close_to(m(&small, "aB"), m(&f, "A") * 0.8 + m(&f, "B"), 1.0);
}

// --- On the page ---

#[test]
fn a_page_shows_what_the_canvas_has_now() {
    let page = Page::new();
    let mut s = CanvasSurface::new(10, 10);
    let id = s.show(&page.images);
    assert_eq!(page.images.size(id), Some((10, 10)));
    let mut list = DisplayList::new();
    list.push_transform(Affine::translate(5.0, 5.0));
    list.image(
        id,
        Rect::new(10.0, 0.0, 20.0, 20.0),
        None,
        Sampling::Pixelated,
    );
    list.pop_transform();
    let threads = Rasterizer::new(1 << 16, DecodedImages::new(1 << 20));
    let region = DeviceRect {
        x: 0,
        y: 0,
        width: 40,
        height: 40,
    };
    let paint = || {
        let here = render(&list, &page.images, &page.fonts, 40, 40, 1.0, Color::WHITE).unwrap();
        let assets = RasterAssets::new(&list, &page.fonts, &page.images);
        let there = threads
            .render_region(&list, &assets, 1.0, Color::WHITE, region)
            .unwrap();
        assert!(here.data() == there.data());
        let p = here.pixel(16, 6).unwrap();
        ([p.red(), p.green(), p.blue(), p.alpha()], assets)
    };
    assert_eq!(paint().0, [255; 4]);
    s.replay(
        &[fill(RED), C::FillRect([0.0, 0.0, 10.0, 10.0])],
        &page.res(),
    );
    let (seen, before) = paint();
    assert_eq!(seen, R);
    s.take_damage();
    // Threads that still paint the old picture are not disturbed.
    s.replay(
        &[fill(GREEN), C::FillRect([0.0, 0.0, 2.0, 2.0])],
        &page.res(),
    );
    let old = threads
        .render_region(&list, &before, 1.0, Color::WHITE, region)
        .unwrap();
    assert_eq!(old.pixel(16, 6).unwrap().red(), 255);
    assert_eq!(paint().0, G);
    // The changed pixels, twice as large, with room for smoothing.
    let part = s.take_damage().unwrap();
    let area = list.image_area(id, s.size(), part).unwrap();
    assert!(
        area.x == 15.0 && area.y == 5.0 && area.right() >= 19.0 && area.right() <= 25.0,
        "{area:?}"
    );
    let other = page.image(1, 1, &[R]);
    assert_eq!(list.image_area(other, (1, 1), part), None);
    page.images.remove(id);
    assert_eq!(px(&s, 0, 0), G);
}

#[test]
fn hidden_canvases_give_way() {
    let page = Page::new();
    let res = page.res();
    let mut store = CanvasStore::new(100_000, 200_000);
    let all = [fill(RED), C::FillRect([0.0, 0.0, 100.0, 100.0])];
    for id in 0..3 {
        store.open(id, 100, 100, &page.images);
    }
    assert_eq!(store.memory().bytes, 0);
    assert!(store.draw(0, &all, &res) && store.draw(1, &all, &res));
    assert_eq!(store.memory().bytes, 80_000);
    store.set_hidden(0, true);
    store.set_hidden(1, true);
    store.set_recreatable(1, true);
    // The one that can be drawn again goes first.
    assert!(store.draw(2, &all, &res));
    assert_eq!(
        (
            store.memory().bytes,
            store.take_lost(1),
            store.take_lost(1),
            store.take_lost(0)
        ),
        (80_000, true, false, false)
    );
    store.trim_hidden(0);
    assert!(store.memory().bytes < 45_000);
    // Compressed pixels come back.
    assert_eq!(store.read(0, [99, 99, 1, 1]).unwrap(), R);
    assert_eq!(store.read(1, [99, 99, 1, 1]).unwrap(), NONE);
    // Above the limit nothing more is drawn.
    store.open(9, 1000, 1000, &page.images);
    assert!(!store.draw(9, &all, &res));
    assert_eq!(store.read(9, [0, 0, 1, 1]).unwrap(), NONE);
    assert!(!store.draw(77, &all, &res) && store.read(77, [0; 4]).is_none());
    assert_eq!(store.take_damage().len(), 3);
    let shown = store.image(0).unwrap();
    store.clear(&page.images);
    assert_eq!(
        (store.memory(), page.images.size(shown)),
        (CanvasMemory::default(), None)
    );
}

// --- Hostile input ---

#[test]
fn strange_numbers_neither_panic_nor_hang() {
    let page = Page::new();
    let id = page.image(2, 2, &[R; 4]);
    let odd = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::MAX,
        f32::MIN,
        -0.0,
        1e-40,
        1e20,
        5.0,
    ];
    let mut s = CanvasSurface::new(50, 50);
    let own = s.show(&page.images);
    let still = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for a in odd {
        for b in odd {
            let r = [a, b, b, a];
            let p = path(
                &[Move, Line, Cubic, Quad, Close, Line],
                &[
                    [a, b],
                    [b, a],
                    [1.0, a],
                    [b, 9.0],
                    [a, a],
                    [3.0, b],
                    [9.0, 9.0],
                    [a, 1.0],
                ],
            );
            let (wa, wb) = (f64::from(a), f64::from(b));
            // Large blurs take their time without optimisation.
            let small = |v: f32| if v.abs() > 9.0 { 9.0 } else { v };
            let far = small(a);
            let radial = CanvasGradientKind::Radial {
                from: [a, b, a],
                to: [b, 3.0, b],
            };
            s.replay(
                &[
                    C::Save,
                    C::FillRect(r),
                    C::ClearRect(r),
                    C::StrokeRect(r),
                    C::Line(CanvasLine {
                        width: a,
                        miter_limit: b,
                        dash: [a, b].into(),
                        dash_offset: a,
                        ..CanvasLine::default()
                    }),
                    C::Stroke(p.clone()),
                    C::Fill {
                        path: p.clone(),
                        even_odd: true,
                    },
                    C::Shadow {
                        color: [a, b, a, 1.0],
                        blur: far,
                        offset: [a, b],
                    },
                    C::FillRect([1.0, 1.0, 5.0, 5.0]),
                    C::Filter(vec![
                        Filter::Blur(far),
                        Filter::DropShadow {
                            offset: Point::new(far, small(b)),
                            sigma: 1.0,
                            color: Color::BLACK,
                        },
                        Filter::HueRotate(a),
                    ]),
                    C::FillRect([1.0, 1.0, 5.0, 5.0]),
                    C::Filter(vec![]),
                    gradient(radial, &[(a, RED), (b, GREEN)]),
                    C::FillRect([1.0, 1.0, 5.0, 5.0]),
                    image(id, r, [0.0, 0.0, 9.0, 9.0]),
                    image(id, [0.0, 0.0, 2.0, 2.0], r),
                    image(own, r, r),
                    C::Smoothing(true, 9),
                    image(own, [0.0, 0.0, 50.0, 50.0], [0.0, 0.0, a, 1e-6]),
                    C::Font(CanvasFont {
                        size: a,
                        letter_spacing: b,
                        word_spacing: a,
                        weight: 0,
                        align: 9,
                        baseline: 9,
                        ..CanvasFont::default()
                    }),
                    C::Text {
                        text: "a b".into(),
                        at: [b, a],
                        max_width: Some(b),
                        stroke: false,
                    },
                    C::Transform([wa, wb, wb, wa, wa, wb]),
                    C::FillPaint(CanvasPaint::Pattern {
                        image: id,
                        repeat: [true, true],
                        transform: [wb, 0.0, 0.0, wa, wb, wa],
                    }),
                    C::FillRect([0.0, 0.0, 9.0, 9.0]),
                    C::Transform(still),
                    C::FillRect([0.0, 0.0, 9.0, 9.0]),
                    C::Clip {
                        path: p,
                        even_odd: false,
                    },
                    C::FillRect([0.0, 0.0, 9.0, 9.0]),
                    C::Restore,
                ],
                &page.res(),
            );
        }
    }
    // Paths whose points are missing.
    let short = path(&[Move, Cubic, Line, Line], &[[0.0, 0.0], [1.0, 1.0]]);
    s.replay(
        &[
            C::Fill {
                path: short.clone(),
                even_odd: false,
            },
            C::Stroke(short),
        ],
        &page.res(),
    );
    // Far too many saves.
    s.replay(&vec![C::Save; 70_000], &page.res());
    s.replay(&vec![C::Restore; 70_001], &page.res());
}

#[test]
fn many_paths_at_once_look_the_same() {
    let mut commands = vec![C::FillRect([0.0, 0.0, 1.0, 1.0])];
    for i in 0..400 {
        let v = |k: usize| ((i * 37 + k * 101) % 997) as f32 * 0.2 - 10.0;
        let p = path(
            &[Move, Cubic, Line],
            &[
                [v(0), v(1)],
                [v(2), v(3)],
                [v(4), v(5)],
                [v(6), v(7)],
                [v(8), v(9)],
            ],
        );
        let c = [v(3) / 200.0, v(4) / 200.0, v(5) / 200.0, 0.7];
        commands.extend([wide(0.5 + v(7).abs() / 40.0), stroke(c), fill(c)]);
        commands.push(match i % 3 {
            0 => C::Fill {
                path: p,
                even_odd: i % 2 == 0,
            },
            _ => C::Stroke(p),
        });
    }
    let page = Page::new();
    let mut together = CanvasSurface::new(180, 170);
    together.replay(&commands, &page.res());
    let mut alone = CanvasSurface::new(180, 170);
    for c in commands.chunks(1) {
        alone.replay(c, &page.res());
    }
    assert!(together.read([0, 0, 180, 170]) == alone.read([0, 0, 180, 170]));
    assert_eq!(together.take_damage(), alone.take_damage());
}

#[test]
fn canvas_kerning_changes_metrics_and_ink_together() {
    let page = Page::new();
    let mut f = font(40.0);
    let measure = |f: &CanvasFont| {
        let m = measure_canvas_text(&page.fonts, f, "AVATAR");
        let s = page.draw(300, 100, &[C::Font(f.clone()), text("AVATAR", [10.0, 60.0])]);
        close_to(10.0 + m.ink[1], ink(&s)[2], 1.1);
        m.width
    };
    let kerned = measure(&f);
    f.kerning = false;
    assert!(kerned < measure(&f));
}
