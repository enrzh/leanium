//! Canvas 2D, with a host that notes the commands and has pixels for filled
//! rectangles without transforms.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use common::{check, run};
use lean_dom::NodeId;
use lean_js::{
    CanvasCommand as C, CanvasFont, CanvasGradientKind, CanvasId, CanvasPaint, CanvasSource,
    CanvasTextMetrics, JsConfig, JsError, JsHost, JsLimits, JsRuntime, LogLevel, PathVerb,
};

#[derive(Default)]
struct Surface {
    node: Option<NodeId>,
    size: (u32, u32),
    pixels: Vec<[u8; 4]>,
    fill: [u8; 4],
}

#[derive(Default)]
struct Canvases {
    open: BTreeMap<u32, Surface>,
    commands: Vec<(u32, C)>,
    batches: usize,
    largest: usize,
    closed: usize,
    errors: Vec<String>,
    readable: bool,
    encodes: bool,
    /// Forgets commands at once.
    counts_only: bool,
    count: usize,
}

#[derive(Clone, Default)]
struct Painter(Rc<RefCell<Canvases>>);

impl JsHost for Painter {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, error: &JsError) {
        self.0.borrow_mut().errors.push(error.message.clone());
    }
    fn draws_canvas(&mut self) -> bool {
        true
    }
    fn image_size(&mut self, _: NodeId) -> Option<(u32, u32)> {
        Some((20, 10))
    }
    fn image_is_readable(&mut self, _: NodeId) -> bool {
        self.0.borrow().readable
    }
    fn canvas_open(&mut self, id: CanvasId, node: Option<NodeId>, w: u32, h: u32) -> bool {
        let mut s = Surface {
            node,
            ..Default::default()
        };
        s.resize(w, h);
        self.0.borrow_mut().open.insert(id.0, s);
        true
    }
    fn canvas_close(&mut self, id: CanvasId) {
        let c = &mut *self.0.borrow_mut();
        assert!(c.open.remove(&id.0).is_some());
        c.closed += 1;
    }
    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<C>) {
        let c = &mut *self.0.borrow_mut();
        c.batches += 1;
        c.count += commands.len();
        c.largest = c.largest.max(bytes(&commands));
        let s = c.open.get_mut(&id.0).expect("an open canvas");
        for command in &commands {
            assert!(finite(command), "{command:?}");
            match command {
                C::Reset { width, height } => s.resize(*width, *height),
                C::FillPaint(CanvasPaint::Color(rgba)) => {
                    s.fill = rgba.map(|v| (v * 255.0).round() as u8)
                }
                C::FillRect(r) | C::ClearRect(r) => {
                    let color = if matches!(command, C::FillRect(_)) {
                        s.fill
                    } else {
                        [0; 4]
                    };
                    for y in 0..s.size.1 {
                        for x in 0..s.size.0 {
                            let inside =
                                |v: u32, at: f32, len: f32| v as f32 >= at && (v as f32) < at + len;
                            if inside(x, r[0], r[2]) && inside(y, r[1], r[3]) {
                                s.pixels[(y * s.size.0 + x) as usize] = color;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !c.counts_only {
            c.commands
                .extend(commands.into_iter().map(|command| (id.0, command)));
        }
    }
    fn canvas_read(&mut self, id: CanvasId, [x, y, w, h]: [u32; 4]) -> Option<Vec<u8>> {
        let c = self.0.borrow();
        let s = &c.open[&id.0];
        assert!(w > 0 && h > 0 && x + w <= s.size.0 && y + h <= s.size.1);
        let at = |x: u32, y: u32| s.pixels[(y * s.size.0 + x) as usize];
        Some(
            (y..y + h)
                .flat_map(|y| (x..x + w).flat_map(move |x| at(x, y)))
                .collect(),
        )
    }
    fn canvas_write(&mut self, id: CanvasId, [x, y, w, h]: [u32; 4], pixels: &[u8]) {
        let c = &mut *self.0.borrow_mut();
        let s = c.open.get_mut(&id.0).unwrap();
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        for (i, p) in pixels.chunks(4).enumerate() {
            let (px, py) = (x + i as u32 % w, y + i as u32 / w);
            s.pixels[(py * s.size.0 + px) as usize] = p.try_into().unwrap();
        }
    }
    fn canvas_encode(
        &mut self,
        _: CanvasId,
        kind: &str,
        quality: Option<f64>,
    ) -> Option<(String, Vec<u8>)> {
        self.0
            .borrow()
            .encodes
            .then(|| (kind.to_owned(), format!("{quality:?}").into_bytes()))
    }
    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], _: usize) -> Option<(u32, u32)> {
        let c = &mut *self.0.borrow_mut();
        (file == b"picture").then(|| c.open.get_mut(&id.0).unwrap().resize(4, 2))?;
        Some((4, 2))
    }
    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        let width = text.len() as f64 * f64::from(font.size);
        Some(CanvasTextMetrics {
            width,
            ink: [1.0, width, 8.0, 2.0],
            font: [10.0, 4.0],
        })
    }
}

impl Surface {
    fn resize(&mut self, w: u32, h: u32) {
        self.size = (w, h);
        self.pixels = vec![[0; 4]; (w * h) as usize];
        self.fill = [0, 0, 0, 255];
    }
}

fn bytes(commands: &[C]) -> usize {
    let all = commands.iter().map(|c| match c {
        C::Fill { path, .. } | C::Clip { path, .. } | C::Stroke(path) => path.points.len() * 8,
        C::Text { text, .. } => text.len(),
        _ => 0,
    });
    all.sum::<usize>() + std::mem::size_of_val(commands)
}

fn finite(command: &C) -> bool {
    let text = format!("{command:?}");
    !text.contains("NaN") && !text.contains("inf")
}

fn start_with(limits: JsLimits) -> (JsRuntime, Painter) {
    let host = Painter::default();
    let doc = lean_dom::parse_html(
        b"<canvas id=c width=8 height=4></canvas><img id=i src=i.png>",
        None,
    );
    let config = JsConfig {
        limits,
        ..Default::default()
    };
    let mut js = JsRuntime::new(config, Box::new(host.clone()), doc, "https://a.b/").unwrap();
    assert!(js.uses_snapshot());
    run(&mut js, "var c = document.getElementById('c'), i = document.getElementById('i'), x; var bad = (f) => { try { return `${f()}` } catch (e) { return e.name } }");
    (js, host)
}

fn start() -> (JsRuntime, Painter) {
    start_with(JsLimits::default())
}

impl Painter {
    /// The commands since the last time, for one canvas.
    fn take(&self) -> Vec<C> {
        self.0
            .borrow_mut()
            .commands
            .drain(..)
            .map(|c| c.1)
            .collect()
    }
    fn after(&self, js: &mut JsRuntime, source: &str) -> Vec<C> {
        let result = run(js, &format!("x ??= c.getContext('2d'); {source}; 0"));
        assert_eq!(result, "0", "{source}");
        self.take()
    }
}

#[test]
fn nothing_happens_before_there_is_a_context() {
    let (mut js, host) = start();
    check(
        &mut js,
        &[
            ("[c.width, c.height, c.getContext('webgl'), c.getContext('webgl2'), c.getContext('webgpu')].join()", "8,4,,,"),
            ("c.width = 9; c.setAttribute('height', 'x'); [c.width, c.height, c.outerHTML].join()", "9,150,<canvas id=\"c\" width=\"9\" height=\"x\"></canvas>"),
            ("c.width = -5; c.height = 4; c.width", "300"),
        ],
    );
    assert!(host.0.borrow().open.is_empty());
    run(&mut js, "c.width = 8; x = c.getContext('2d')");
    check(&mut js, &[("c.getContext('2d') === x && x.canvas === c && x instanceof CanvasRenderingContext2D", "true"), ("String(x)", "[object CanvasRenderingContext2D]")]);
    let node = js.with_document(|d| {
        d.descendants(d.root())
            .find(|&n| d.tag_name(n) == Some("canvas"))
    });
    let h = host.0.borrow();
    assert_eq!(
        (h.open[&1].node, h.open[&1].size, h.batches),
        (node, (8, 4), 0)
    );
}

#[test]
fn hosts_without_canvases() {
    let (mut js, _) = common::page("<canvas id=c></canvas>");
    check(
        &mut js,
        &[
            ("document.getElementById('c').getContext('2d')", "null"),
            ("[typeof OffscreenCanvas, typeof Path2D, 'createImageBitmap' in window, typeof HTMLCanvasElement].join()", "undefined,undefined,false,function"),
            ("document.getElementById('c').toDataURL()", "data:,"),
        ],
    );
}

#[test]
fn state_and_rectangles() {
    let (mut js, host) = start();
    assert_eq!(
        host.after(&mut js, "x.fillRect(1, 2, 3, 4); x.fillStyle = 'red'; x.fillStyle = '#f00'; x.fillStyle = 'nonsense'; x.fillRect(0, 0, 1, 1); x.clearRect(0, 0, 5, 5); x.strokeStyle = 'rgba(0, 0, 255, .5)'; x.lineWidth = 3; x.strokeRect(1, 1, 2, 2)"),
        [
            C::FillRect([1.0, 2.0, 3.0, 4.0]),
            C::FillPaint(CanvasPaint::Color([1.0, 0.0, 0.0, 1.0])),
            C::FillRect([0.0, 0.0, 1.0, 1.0]),
            C::ClearRect([0.0, 0.0, 5.0, 5.0]),
            C::StrokePaint(CanvasPaint::Color([0.0, 0.0, 1.0, 0.5])),
            C::Line(lean_js::CanvasLine { width: 3.0, ..Default::default() }),
            C::StrokeRect([1.0, 1.0, 2.0, 2.0]),
        ]
    );
    assert_eq!(
        host.after(&mut js, "x.save(); x.translate(10, 5); x.scale(2, 3); x.globalAlpha = 0.5; x.globalCompositeOperation = 'copy'; x.fillRect(0, 0, 1, 1); x.restore(); x.restore(); x.fillRect(0, 0, 1, 1)"),
        [
            C::Save,
            C::Alpha(0.5),
            C::Composite(lean_js::CanvasComposite::Copy),
            C::Transform([2.0, 0.0, 0.0, 3.0, 10.0, 5.0]),
            C::FillRect([0.0, 0.0, 1.0, 1.0]),
            C::Restore,
            C::FillRect([0.0, 0.0, 1.0, 1.0]),
        ]
    );
    check(
        &mut js,
        &[
            ("[x.fillStyle, x.strokeStyle, x.globalAlpha, x.globalCompositeOperation, x.lineWidth, x.getTransform().e].join()", "#ff0000,rgba(0, 0, 255, 0.5),1,source-over,3,0"),
            ("x.lineWidth = 0; x.lineWidth = NaN; x.lineCap = 'x'; x.lineJoin = 'round'; x.miterLimit = -1; x.setLineDash([1, 2, 3]); [x.lineWidth, x.lineCap, x.lineJoin, x.miterLimit, x.getLineDash()].join()", "3,butt,round,10,1,2,3,1,2,3"),
            ("x.setLineDash([1, -1]); x.setLineDash([Infinity]); x.getLineDash().length", "6"),
            ("x.shadowColor = 'lime'; x.shadowBlur = -1; x.shadowOffsetX = 4; [x.shadowColor, x.shadowBlur, x.shadowOffsetX].join()", "#00ff00,0,4"),
            ("x.filter = 'blur(2px) drop-shadow(1px 1px rgb(0, 0, 0))'; x.filter = '}'; x.filter", "blur(2px) drop-shadow(1px 1px rgb(0, 0, 0))"),
            ("x.imageSmoothingEnabled = false; x.imageSmoothingQuality = 'high'; x.imageSmoothingQuality = 'x'; x.imageSmoothingEnabled + x.imageSmoothingQuality", "falsehigh"),
            ("x.setTransform({ a: 2, f: 7 }); x.rotate(0); x.transform(1, 0, 0, 1, 1, 1); var m = x.getTransform(); [m.a, m.d, m.e, m.f].join()", "2,1,2,8"),
            ("x.reset(); [x.fillStyle, x.lineWidth, x.getLineDash().length, x.filter, x.getTransform().a, x.font].join()", "#000000,1,0,none,1,10px sans-serif"),
        ],
    );
    let last = host.take().pop();
    assert_eq!(
        last,
        Some(C::Reset {
            width: 8,
            height: 4
        })
    );
}

#[test]
fn paths_are_in_the_coordinates_they_are_used_in() {
    let (mut js, host) = start();
    let all = host.after(&mut js, "x.beginPath(); x.moveTo(10, 10); x.scale(2, 2); x.lineTo(10, 10); x.closePath(); x.fill('evenodd'); x.stroke()");
    let [C::Transform(_), C::Fill {
        path,
        even_odd: true,
    }, C::Stroke(same)] = &all[..]
    else {
        panic!("{all:?}")
    };
    assert_eq!(path.points, [[5.0, 5.0], [10.0, 10.0]]);
    assert_eq!(
        path.verbs,
        [PathVerb::Move, PathVerb::Line, PathVerb::Close]
    );
    assert_eq!(path, same);
    // A Path2D moves with the transform.
    let all = host.after(&mut js, "var p = new Path2D('M1 1h2v2z'); p.addPath(new Path2D('M0 0L1 1'), { e: 5 }); x.clip(p); x.fill(new Path2D(p), 'nonzero'); x.scale(0, 1); x.fill(p); x.fill()");
    let [C::Clip { path, .. }, C::Fill { path: same, .. }, C::Transform(_)] = &all[..] else {
        panic!("{all:?}")
    };
    assert_eq!(
        path.points,
        [[1.0, 1.0], [3.0, 1.0], [3.0, 3.0], [5.0, 0.0], [6.0, 1.0]]
    );
    assert_eq!(path, same);
    check(
        &mut js,
        &[
            ("x.reset(); x.rect(1, 1, 4, 4); x.lineWidth = 2; [x.isPointInPath(2, 2), x.isPointInPath(6, 2), x.isPointInStroke(5.5, 2), x.isPointInStroke(3, 3), x.isPointInPath(NaN, 1)].join()", "true,false,true,false,false"),
            ("x.scale(2, 2); [x.isPointInPath(p, 5, 3), x.isPointInPath(p, 5, 3, 'evenodd'), x.isPointInPath(new Path2D(), 0, 0)].join()", "true,true,false"),
            ("bad(() => x.arc(0, 0, -1, 0, 1)) + bad(() => x.ellipse(0, 0, 1, -1, 0, 0, 1)) + bad(() => x.roundRect(0, 0, 1, 1, -1)) + bad(() => x.fill('x')) + bad(() => x.arcTo(1, 1, 1, 1, -1))", "IndexSizeErrorIndexSizeErrorRangeErrorTypeErrorIndexSizeError"),
        ],
    );
    host.take();
    let all = host.after(&mut js, "x.reset(); x.beginPath(); x.roundRect(0, 0, 10, 10, [2, { x: 3, y: 1 }]); x.arc(5, 5, 2, 0, 7); x.ellipse(5, 5, 1, 2, 1, 0, 1, true); x.arcTo(1, 2, 3, 4, 5); x.bezierCurveTo(1, 2, 3, 4, 5, 6); x.quadraticCurveTo(1, 2, 3, 4); x.fill()");
    assert!(matches!(&all[..], [C::Reset { .. }, C::Fill { path, .. }] if path.verbs.len() > 20));
}

#[test]
fn paints() {
    let (mut js, host) = start();
    let all = host.after(&mut js, "var g = x.createLinearGradient(0, 0, 8, 0); g.addColorStop(1, 'white'); g.addColorStop(0, 'black'); x.fillStyle = g; x.fillRect(0, 0, 8, 4); x.fillRect(0, 0, 8, 4); g.addColorStop(0.5, 'red'); x.fillRect(0, 0, 8, 4)");
    let [C::FillPaint(CanvasPaint::Gradient(a)), C::FillRect(_), C::FillRect(_), C::FillPaint(CanvasPaint::Gradient(b)), C::FillRect(_)] =
        &all[..]
    else {
        panic!("{all:?}")
    };
    assert_eq!(
        a.kind,
        CanvasGradientKind::Linear {
            from: [0.0, 0.0],
            to: [8.0, 0.0]
        }
    );
    assert_eq!(a.stops.iter().map(|s| s.0).collect::<Vec<_>>(), [0.0, 1.0]);
    assert_eq!(b.stops[1], (0.5, [1.0, 0.0, 0.0, 1.0]));
    let all = host.after(&mut js, "x.strokeStyle = x.createRadialGradient(1, 2, 3, 4, 5, 6); x.stroke(); x.beginPath(); x.lineTo(1, 1); x.stroke(); x.strokeStyle = x.createConicGradient(1, 2, 3); x.stroke()");
    assert!(all.contains(&C::StrokePaint(CanvasPaint::Gradient(
        lean_js::CanvasGradient {
            kind: CanvasGradientKind::Conic {
                angle: 1.0,
                center: [2.0, 3.0]
            },
            stops: Vec::new(),
        }
    ))));
    // A pattern of a canvas is a copy of its own.
    let all = host.after(&mut js, "var p = x.createPattern(c, 'repeat-x'); p.setTransform({ e: 3 }); x.fillStyle = p; x.fillRect(0, 0, 1, 1); x.fillStyle = x.createPattern(i, null); x.fillRect(0, 0, 1, 1)");
    let source = CanvasSource::Canvas(CanvasId(2));
    assert!(matches!(
        all[0],
        C::Image {
            source: CanvasSource::Canvas(CanvasId(1)),
            ..
        }
    ));
    assert_eq!(
        all[1],
        C::FillPaint(CanvasPaint::Pattern {
            source,
            repeat: [true, false],
            transform: [1.0, 0.0, 0.0, 1.0, 3.0, 0.0]
        })
    );
    assert!(matches!(
        all[3],
        C::FillPaint(CanvasPaint::Pattern {
            source: CanvasSource::Element(_),
            repeat: [true, true],
            ..
        })
    ));
    check(
        &mut js,
        &[
            ("x.fillStyle instanceof CanvasPattern && x.strokeStyle instanceof CanvasGradient", "true"),
            ("bad(() => g.addColorStop(2, 'red')) + bad(() => g.addColorStop(0, 'x')) + bad(() => x.createPattern(c, 'x')) + bad(() => x.createPattern({}, '')) + bad(() => new CanvasGradient()) + bad(() => x.createLinearGradient(NaN, 1, 1, 1)) + bad(() => x.createRadialGradient(0, 0, -1, 0, 0, 1))", "IndexSizeErrorSyntaxErrorSyntaxErrorTypeErrorTypeErrorTypeErrorIndexSizeError"),
        ],
    );
}

#[test]
fn text() {
    let (mut js, host) = start();
    let all = host.after(&mut js, "x.font = 'italic bold 1.5em/2 \"A B\", serif'; x.textAlign = 'center'; x.letterSpacing = '2px'; x.fillText('a\\nb', 1, 2); x.strokeText('c', 3, 4, 5); x.fillText('d', 1, 2, 0); x.fillText('e', NaN, 1)");
    let [C::Font(font), C::Text {
        text,
        max_width: None,
        stroke: false,
        ..
    }, C::Text {
        max_width: Some(5.0),
        stroke: true,
        at: [3.0, 4.0],
        ..
    }] = &all[..]
    else {
        panic!("{all:?}")
    };
    assert_eq!(
        (
            font.size,
            font.weight,
            font.italic,
            &*font.families,
            font.align
        ),
        (15.0, 700, true, "\"A B\", serif", 4)
    );
    assert_eq!((font.letter_spacing, &**text), (2.0, "a b"));
    check(
        &mut js,
        &[
            ("x.font", "italic bold 15px \"A B\", serif"),
            ("for (const f of ['x', '12px', 'px serif', '12px a,', '12px ;', '', '-1px a', '12px a;b']) x.font = f; x.font", "italic bold 15px \"A B\", serif"),
            ("x.font = '12PT Arial'; x.font", "16px Arial"),
            ("x.font = '20px/1.2 A'; var m = x.measureText('abc'); [m.width, m.actualBoundingBoxLeft, m.actualBoundingBoxRight, m.actualBoundingBoxAscent, m instanceof TextMetrics].join()", "60,31,30,8,true"),
            ("x.save(); x.font = 'condensed 20px A'; var w = [x.font, x.fontStretch]; x.fontStretch = 'expanded'; x.fontStretch = '80%'; w = w.concat(x.fontStretch).join(); x.restore(); w", "condensed 20px A,condensed,expanded"),
            ("x.textAlign = 'end'; x.textBaseline = 'top'; m = x.measureText('abc'); [m.actualBoundingBoxLeft, m.fontBoundingBoxAscent, m.fontBoundingBoxDescent, m.actualBoundingBoxAscent, m.alphabeticBaseline].join()", "61,0,14,-2,-10"),
            ("x.direction = 'rtl'; x.measureText('abc').actualBoundingBoxLeft", "1"),
            ("x.textAlign = 'x'; x.textBaseline = 'x'; x.direction = 'x'; x.wordSpacing = 'x'; [x.textAlign, x.textBaseline, x.direction, x.wordSpacing].join()", "end,top,rtl,0px"),
        ],
    );
}

#[test]
fn images_and_pixels() {
    let (mut js, host) = start();
    let all = host.after(&mut js, "x.drawImage(i, 1, 2); x.drawImage(i, 1, 2, 3, 4); x.drawImage(c, 9, 9, -4, -5, 1, 2, -3, 4)");
    let image = |i: usize| match &all[i] {
        C::Image { from, to, .. } => (*from, *to),
        other => panic!("{other:?}"),
    };
    assert_eq!(image(0), ([0.0, 0.0, 20.0, 10.0], [1.0, 2.0, 20.0, 10.0]));
    assert_eq!(image(1).1, [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(image(2), ([5.0, 4.0, 4.0, 5.0], [1.0, 2.0, -3.0, 4.0]));
    check(
        &mut js,
        &[
            // The picture is from elsewhere, for all this host says.
            ("bad(() => c.captureStream())", "SecurityError"),
            ("bad(() => x.getImageData(0, 0, 1, 1)) + bad(() => c.toDataURL()) + bad(() => c.toBlob(() => 0))", "SecurityErrorSecurityErrorSecurityError"),
            // And so is what was drawn with this canvas.
            ("var o = new OffscreenCanvas(4, 4), y = o.getContext('2d'); y.fillStyle = y.createPattern(c, ''); y.fillRect(0, 0, 1, 1); bad(() => y.getImageData(0, 0, 1, 1))", "SecurityError"),
            ("bad(() => x.drawImage({}, 0, 0)) + bad(() => x.drawImage(i, 0)) + bad(() => x.drawImage(new OffscreenCanvas(0, 5), 0, 0))", "TypeErrorTypeErrorInvalidStateError"),
        ],
    );
    let (mut js, host) = start();
    host.0.borrow_mut().readable = true;
    check(
        &mut js,
        &[
            ("x = c.getContext('2d'); x.drawImage(i, 0, 0); x.fillStyle = 'rgb(1 2 3 / 0.2)'; x.fillRect(1, 1, 2, 2); var d = x.getImageData(0, 1, 2, 1); [d.width, d.height, d.data].join()", "2,1,0,0,0,0,1,2,3,51"),
            ("d = x.getImageData(9, 5, -8, -4); [d.width, d.height, d.data.slice(0, 4), d.data.slice(-4)].join()", "8,4,1,2,3,51,0,0,0,0"),
            ("d = x.createImageData(3, 2); d.data.fill(7); x.putImageData(d, -1, 3); x.getImageData(0, 3, 3, 1).data.join()", "7,7,7,7,7,7,7,7,0,0,0,0"),
            ("x.putImageData(d, 4, 0, 2, 1, -1, -1); [...x.getImageData(4, 0, 3, 1).data].join('')", "000077770000"),
            ("bad(() => x.getImageData(0, 0, 0, 1)) + bad(() => x.getImageData(0, 0, 1e9, 1e9)) + bad(() => x.getImageData(0, 0)) + bad(() => x.putImageData({}, 0, 0)) + bad(() => x.createImageData(0, 1))", "IndexSizeErrorRangeErrorTypeErrorTypeErrorIndexSizeError"),
            // Setting the size clears, however it is done.
            ("var any = () => x.getImageData(0, 0, 8, 4).data.some(Boolean); var log = [any()]; c.width = 8; log.push(any(), x.fillStyle); x.fillRect(0, 0, 1, 1); log.push(any()); c.setAttribute('height', 5); log.push(any()); x.fillRect(0, 0, 1, 1); log.push(any()); c.removeAttribute('width'); log.push(any(), c.width); log.join()", "true,false,#000000,true,false,true,false,300"),
            ("c.width = 1; c.height = 1; c.toDataURL('image/webp').slice(0, 32)", "data:image/png;base64,iVBORw0KGg"),
            ("c.width = 0; c.toDataURL()", "data:,"),
        ],
    );
    host.0.borrow_mut().encodes = true;
    check(
        &mut js,
        &[(
            "c.width = 2; c.toDataURL('image/JPEG', 0.5) + c.toDataURL('image/png', 7)",
            "data:image/jpeg;base64,U29tZSgwLjUpdata:image/png;base64,Tm9uZQ==",
        )],
    );
    run(
        &mut js,
        "var got; c.toBlob((b) => { got = b.type + b.size }, 'image/webp', 1)",
    );
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(run(&mut js, "got"), "image/webp9");
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

/// Script that runs while an argument is converted draws a picture of another
/// origin, after the prelude had a look at the canvas.
#[test]
fn pixels_of_others_stay_unread_whatever_runs_in_between() {
    let (mut js, host) = start();
    run(
        &mut js,
        "var open = () => { const o = new OffscreenCanvas(4, 4), y = o.getContext('2d'); y.fillRect(0, 0, 4, 4); return [o, y]; };
         // Draws and has it carried out, then gives what was asked for.
         var trap = (y, v) => { const f = () => { y.drawImage(i, 0, 0); y.isPointInPath(0, 0); return v; }; return { toString: f, valueOf: f }; };
         var told = [], tell = (name) => told.push(name);",
    );
    check(
        &mut js,
        &[
            ("var k = document.createElement('canvas'), z = k.getContext('2d'); bad(() => k.toDataURL(trap(z, 'image/png')))", "SecurityError"),
            ("k = document.createElement('canvas'); z = k.getContext('2d'); bad(() => k.toBlob(() => 0, trap(z, 'image/png')))", "SecurityError"),
            // Methods of the page have no say in the numbers, so the trap stays shut.
            ("var [o, y] = open(); const { map, every } = Array.prototype;
              Array.prototype.map = function (f) { return f === Math.trunc ? [trap(y, 0), 0, 1, 1] : map.call(this, f); };
              Array.prototype.every = () => true;
              var got = bad(() => y.getImageData(0, 0, 1, 1)); Array.prototype.map = map; Array.prototype.every = every; got", "[object ImageData]"),
            // Copies are as much of another origin as the canvas.
            ("[o, y] = open(); y.drawImage(i, 0, 0); var b = o.transferToImageBitmap(); var [p, w] = open(); w.drawImage(b, 0, 0); bad(() => w.getImageData(0, 0, 1, 1))", "SecurityError"),
            ("[p, w] = open(); w.fillStyle = w.createPattern(b, 'repeat'); w.fillRect(0, 0, 1, 1); bad(() => w.getImageData(0, 0, 1, 1))", "SecurityError"),
        ],
    );
    run(
        &mut js,
        "[o, y] = open(); o.convertToBlob({ type: trap(y, 'image/png') }).then(() => tell('blob'), (e) => tell(e.name));
         var [r, q] = open(); q.drawImage(i, 0, 0); createImageBitmap(r).then((b) => { const [o, y] = open(); y.drawImage(b, 0, 0); tell(bad(() => y.getImageData(0, 0, 1, 1))); });",
    );
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(run(&mut js, "told.join()"), "SecurityError,SecurityError");
    assert!(host.0.borrow().errors.is_empty());
}

/// The list of texts and pictures does not go through the `push` of the page, so
/// it cannot put something in it that runs script when it is read.
#[test]
fn the_list_of_pictures_stays_inside() {
    let (mut js, host) = start();
    run(
        &mut js,
        "var r = new OffscreenCanvas(4, 4), q = r.getContext('2d'); q.drawImage(i, 0, 0); q.isPointInPath(0, 0);
         var o = new OffscreenCanvas(4, 4), y = o.getContext('2d'), list, seen;
         const { push } = Array.prototype;
         Array.prototype.push = function (...v) { if (v[0] === i) list = this; for (const one of v) this[this.length] = one; return this.length; };
         y.drawImage(i, 0, 0);
         Array.prototype.push = push;
         if (list) Object.defineProperty(list, 0, { get() { seen ??= bad(() => q.getImageData(0, 0, 1, 1)); return i; } });
         y.isPointInPath(0, 0);",
    );
    check(
        &mut js,
        &[
            ("list", "undefined"),
            ("seen", "undefined"),
            ("bad(() => y.getImageData(0, 0, 1, 1))", "SecurityError"),
        ],
    );
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn offscreen_canvases_and_bitmaps() {
    let (mut js, host) = start();
    run(
        &mut js,
        "var log = []; (async () => {
           const o = new OffscreenCanvas(3, 2); const y = o.getContext('2d');
           log.push(y instanceof OffscreenCanvasRenderingContext2D, y.canvas === o);
           y.fillRect(0, 0, 3, 2); const b = o.transferToImageBitmap();
           log.push(b.width, b.height, y.getImageData(0, 0, 1, 1).data[3]);
           y.drawImage(b, 0, 0); b.close(); log.push(b.width);
           try { y.drawImage(b, 0, 0) } catch (e) { log.push(e.name) }
           const p = await createImageBitmap(new Blob(['picture'])); log.push(p.width, p.height);
           const q = await createImageBitmap(p, 1, 0, 2, 2, { resizeWidth: 6, imageOrientation: 'flipY' }); log.push(q.width, q.height);
           const d = await createImageBitmap(new ImageData(5, 6)); log.push(d.width, d.height);
           await createImageBitmap(new Blob(['no'])).catch((e) => log.push(e.name));
           await createImageBitmap({}).catch((e) => log.push(e.name));
           log.push((await o.convertToBlob()).type);
           o.width = 7; log.push(o.width, y.getImageData(0, 0, 1, 1).data[3]);
         })().catch((e) => log.push('failed: ' + e))",
    );
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(
        run(&mut js, "log.join()"),
        "true,true,3,2,0,0,InvalidStateError,4,2,6,6,5,6,InvalidStateError,TypeError,image/png,7,0"
    );
    let flipped = host.0.borrow().commands.iter().any(|(_, c)| {
        matches!(
            c,
            C::Image {
                from: [1.0, 0.0, 2.0, 2.0],
                to: [0.0, 6.0, 6.0, -6.0],
                ..
            }
        )
    });
    assert!(flipped);
    // Pixels go once script has lost them; those in the document stay.
    run(&mut js, "x = c.getContext('2d'); for (let i = 0; i < 20; i++) document.createElement('canvas').getContext('2d').fillRect(0, 0, 1, 1); 0");
    js.collect_garbage();
    assert_eq!(
        host.0.borrow().open.len(),
        1,
        "{:?}",
        host.0.borrow().open.keys()
    );
    js.replace_document(lean_dom::parse_html(b"<p>", None), "about:blank")
        .unwrap();
    assert!(host.0.borrow().open.is_empty());
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

#[test]
fn drawing_arrives_after_each_task() {
    let (mut js, host) = start();
    run(&mut js, "x = c.getContext('2d'); setTimeout(() => x.fillRect(0, 0, 1, 1)); requestAnimationFrame(() => x.fillRect(0, 0, 2, 2)); c.addEventListener('click', () => x.fillRect(0, 0, 3, 3)); 0");
    assert!(host.take().is_empty());
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(host.take(), [C::FillRect([0.0, 0.0, 1.0, 1.0])]);
    js.run_animation_frame();
    assert_eq!(host.take(), [C::FillRect([0.0, 0.0, 2.0, 2.0])]);
    let node = host.0.borrow().open[&1].node.unwrap();
    js.dispatch_event(node, "click", true);
    assert_eq!(host.take(), [C::FillRect([0.0, 0.0, 3.0, 3.0])]);
}

#[test]
fn hostile_sizes() {
    let limits = JsLimits {
        canvas_pixels: 1 << 16,
        canvas_total_pixels: 1 << 17,
        canvases: 50,
        ..JsLimits::default()
    };
    let (mut js, host) = start_with(limits);
    // Too large: a canvas without pixels, whose context goes on.
    check(
        &mut js,
        &[
            ("var d; for (const [w, h] of [[1e9, 1e9], [2147483647, 1], [1, 40000], [300, 300]]) { d = document.createElement('canvas'); d.width = w; d.height = h; const y = d.getContext('2d'); y.save(); y.fillRect(0, 0, 9, 9); y.restore(); y.fillText('x', 1, 1); if (y.getImageData(0, 0, 1, 1).data[3] || d.toDataURL() !== 'data:,') throw 'pixels' } 1", "1"),
            ("d.width = 10; d.getContext('2d').fillRect(0, 0, 1, 1); d.getContext('2d').getImageData(0, 0, 1, 1).data[3]", "255"),
            // Two at a time are all there is.
            ("var all = []; for (let i = 0; i < 4; i++) { const e = document.createElement('canvas'); e.width = e.height = 250; e.getContext('2d').fillRect(0, 0, 1, 1); all.push(e) } all.map((e) => e.getContext('2d').getImageData(0, 0, 1, 1).data[3]).join()", "255,255,0,0"),
            // In one go, too.
            ("for (const e of all) e.width = 1; for (const e of all) e.width = 250; for (const e of all) e.getContext('2d').fillRect(0, 0, 1, 1); all.map((e) => e.getContext('2d').getImageData(0, 0, 1, 1).data[3]).join()", "255,255,0,0"),
            ("bad(() => { for (let i = 0; i < 100; i++) all.push(new OffscreenCanvas(1, 1).getContext('2d')) })", "QuotaExceededError"),
            ("bad(() => new OffscreenCanvas(NaN, 1)) + bad(() => new OffscreenCanvas(-1, 1))", "TypeErrorTypeError"),
        ],
    );
    let h = host.0.borrow();
    let total: u32 = h.open.values().map(|s| s.size.0 * s.size.1).sum();
    assert!(total <= 1 << 17 && h.open.len() <= 50);
    // What script has dropped makes room.
    drop(h);
    assert_eq!(run(&mut js, "all = d = null; for (let i = 0; i < 200; i++) { const o = new OffscreenCanvas(200, 200); x = o.getContext('2d'); x.fillRect(0, 0, 1, 1) } x.getImageData(0, 0, 1, 1).data[3]"), "255");
}

#[test]
fn hostile_drawing() {
    let limits = JsLimits {
        canvas_path: 10_000,
        ..JsLimits::default()
    };
    let (mut js, host) = start_with(limits);
    host.0.borrow_mut().counts_only = true;
    // Numbers that are none, in all places.
    let result = run(
        &mut js,
        "x = c.getContext('2d'); var odd = [NaN, Infinity, -Infinity, 1e308, -1e308, 1e39, -0, 5e-324, 2 ** 53, undefined, null, 'x', {}, []];
         var calls = { fillRect: 4, strokeRect: 4, clearRect: 4, moveTo: 2, lineTo: 2, rect: 4, arc: 6, arcTo: 5, ellipse: 8, quadraticCurveTo: 4, bezierCurveTo: 6, roundRect: 5,
           translate: 2, scale: 2, rotate: 1, transform: 6, setTransform: 6, createLinearGradient: 4, createRadialGradient: 6, createConicGradient: 3, isPointInPath: 2, isPointInStroke: 2,
           getImageData: 4, setLineDash: 1, save: 0, restore: 0, fill: 0, stroke: 0, clip: 0, closePath: 0, beginPath: 0, resetTransform: 0 };
         var seed = 1; var random = (n) => (seed = seed * 48271 % 2147483647) % n;
         for (let n = 0; n < 60000; n++) {
           const names = Object.keys(calls); const name = names[random(names.length)];
           const args = Array.from({ length: calls[name] }, () => random(3) ? random(200) - 50 : odd[random(odd.length)]);
           try { const r = x[name](...args); if (r instanceof CanvasGradient) { r.addColorStop(random(10) / 10, 'red'); x.fillStyle = r } } catch (e) { if (!(e instanceof Error)) throw e }
           if (random(9) === 0) for (const p of ['lineWidth', 'globalAlpha', 'shadowBlur', 'shadowOffsetX', 'lineDashOffset', 'miterLimit']) x[p] = odd[random(odd.length)];
           if (random(20) === 0) { x.shadowColor = 'red'; x.fillText('x', odd[random(5)], random(9), odd[random(6)]); x.drawImage(i, odd[random(6)], random(9)) }
         } 0",
    );
    assert_eq!(result, "0");
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
    let count = host.0.borrow().count;
    assert!(count > 10_000, "{count}");
    // Millions of commands come in pieces.
    host.0.borrow_mut().count = 0;
    assert_eq!(
        run(
            &mut js,
            "x.reset(); for (let n = 0; n < 2e6; n++) x.fillRect(n, 0, 0, 0); 1"
        ),
        "1"
    );
    assert_eq!(host.0.borrow().count, 2_000_001);
    // Few that stand for much do as well.
    assert_eq!(run(&mut js, "x.beginPath(); for (let n = 0; n < 9000; n++) x.lineTo(n, n); for (let n = 0; n < 3000; n++) x.fill(); var long = 'x'.repeat(3e5); for (let n = 0; n < 50; n++) x.fillText(long, 0, 0); 1"), "1");
    assert!(
        host.0.borrow().largest < 3 << 20,
        "{}",
        host.0.borrow().largest
    );
    check(
        &mut js,
        &[
            ("bad(() => { for (;;) x.lineTo(1, 2) })", "QuotaExceededError"),
            ("bad(() => { for (;;) x.save() })", "QuotaExceededError"),
            ("x.reset(); x.fillRect(0, 0, 1, 1); var p = new Path2D(); for (let n = 0; n < 1e5; n++) p.lineTo(n, 1); x.fill(p); x.isPointInPath(p, 1, 1)", "true"),
            // Conversions that draw, in the middle of drawing.
            ("var evil = { valueOf() { x.fillRect(0, 0, 1, 1); x.save(); c.width = 5; return 1 } }; x.fillRect(evil, evil, evil, evil); x.moveTo(evil, evil); x.lineWidth = evil; x.translate(evil, 1); x.fillText({ toString() { c.height = 3; return 'a' } }, evil, 1); 1", "1"),
            ("bad(() => x.lineTo(1n, 1))", "TypeError"),
        ],
    );
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
}

#[test]
fn shaping_changes_refresh_the_canvas_font() {
    let (mut js, host) = start();
    let all = host.after(&mut js, "x.fontKerning='none'; x.fontVariantCaps='small-caps'; x.fillText('a',1,2); x.textRendering='optimizeSpeed'; x.fontKerning='normal'; x.fillText('AV',3,4)");
    let [C::Font(a), C::Text { .. }, C::Font(b), C::Text { .. }] = &all[..] else { panic!("{all:?}") };
    assert!(a.small_caps && !a.kerning && a.ligatures);
    assert!(b.small_caps && b.kerning && !b.ligatures);
}

#[test]
fn an_idle_offscreen_canvas_can_be_collected() {
    let (mut js, _) = start();
    run(
        &mut js,
        "var weak = new WeakRef(c.transferControlToOffscreen()); 0",
    );
    js.collect_garbage();
    js.collect_garbage();
    assert_eq!(run(&mut js, "weak.deref() === undefined"), "true");
    assert_eq!(js.pending(std::time::Duration::ZERO).tasks, 0);
}

#[test]
fn failed_transfer_leaves_the_bitmap_and_canvas_usable() {
    let (mut js, _) = start();
    run(
        &mut js,
        "var o = c.transferControlToOffscreen(), source = new OffscreenCanvas(3, 2);
        source.getContext('2d').fillRect(0, 0, 3, 2);
        var b = source.transferToImageBitmap(), memory = new WebAssembly.Memory({initial: 1})",
    );
    check(&mut js, &[
        ("bad(() => structuredClone([o,b], {transfer: [o,b,memory.buffer]}))", "DataCloneError"),
        ("[o.width,b.width].join()", "8,3"),
        ("var copy = structuredClone([o,b], {transfer: [o,b]}); [copy[0].width,copy[1].width,o.width,b.width].join()", "8,3,0,0"),
    ]);
}
