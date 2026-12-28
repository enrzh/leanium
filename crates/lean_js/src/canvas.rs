//! Canvas 2D: what script draws becomes commands for the host, which has the
//! pixels.
//!
//! The prelude keeps the state that script can read, and writes each call into
//! a buffer of numbers that all contexts of the page share, so that drawing
//! does not cross into native code. When the buffer is full, when script asks
//! for pixels, and at the end of each task, [`flush`] turns it into
//! [`CanvasCommand`]s: colours are parsed, curves are cubics, paths are in the
//! coordinates they are used in, and numbers are finite.
//!
//! A `<canvas>` costs nothing before `getContext`. After it there is a
//! [`Surface`] here, until its context is collected.

use lean_dom::NodeId;

use crate::bindings::{add_native, node_arg, throw_dom, Args, Ret, Scope, Natives};
use crate::canvas_color as color;
use crate::canvas_path::{self as path, from_svg, CanvasPath, Matrix, Outline, IDENTITY};
use crate::collect::collect;
use crate::event_loop;
use crate::ffi;
use crate::strings::{js_str, to_text};
use crate::web::byte_array;

/// Names the pixels of a `<canvas>`, an `OffscreenCanvas`, an `ImageBitmap` or
/// a pattern, as long as the document lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CanvasId(pub u32);

/// Something to draw in a canvas. Lengths are in the coordinates of the
/// current [transform](CanvasCommand::Transform) unless noted, colours are
/// sRGB with parts from 0 to 1, not premultiplied, and all numbers are finite.
///
/// The host keeps the state that the commands set. It begins with, and
/// [`Reset`](CanvasCommand::Reset) returns to: no transform, no clip, black
/// for filling and stroking, `Alpha(1.0)`, `Composite::SourceOver`, no shadow,
/// [`CanvasLine::default`], smoothing on, no filter and
/// [`CanvasFont::default`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum CanvasCommand {
    /// Clears the canvas to transparent, with this size in pixels and the
    /// state of a new one. Nothing is left to restore.
    Reset {
        /// In pixels; 0 if the canvas has none.
        width: u32,
        /// In pixels.
        height: u32,
    },
    /// Puts all of the state on a stack.
    Save,
    /// Takes it back. There is always a `Save` for it.
    Restore,
    /// Replaces the transform to canvas pixels, `[a, b, c, d, e, f]` as in CSS
    /// `matrix()`. It can be one that flattens everything.
    Transform([f64; 6]),
    /// Draws only inside of this path from now on, and of those before.
    Clip {
        /// The path; without parts, nothing is drawn any more.
        path: CanvasPath,
        /// Whether to fill by the even-odd rule.
        even_odd: bool,
    },
    /// How to fill.
    FillPaint(CanvasPaint),
    /// How to stroke.
    StrokePaint(CanvasPaint),
    /// Opacity of all that is drawn, pictures included.
    Alpha(f32),
    /// How what is drawn is mixed with what is there.
    Composite(CanvasComposite),
    /// A shadow under all that is drawn, unless it is transparent or neither
    /// blurred nor moved.
    Shadow {
        /// Its colour.
        color: [f32; 4],
        /// Twice the standard deviation of the blur, in canvas pixels.
        blur: f32,
        /// In canvas pixels, whatever the transform.
        offset: [f32; 2],
    },
    /// How lines look.
    Line(CanvasLine),
    /// Whether pictures are smoothed when their size is changed, and how
    /// well: 0 is low, 2 is high.
    Smoothing(bool, u8),
    /// The CSS `filter` of what is drawn, as script wrote it; empty for none.
    Filter(Box<str>),
    /// How text looks.
    Font(CanvasFont),
    /// Fills x, y, width and height, of which the last two can be negative.
    FillRect([f32; 4]),
    /// Strokes the outline of a rectangle.
    StrokeRect([f32; 4]),
    /// Makes a rectangle transparent, inside of the clip; nothing else of the
    /// state but the transform matters.
    ClearRect([f32; 4]),
    /// Fills a path.
    Fill {
        /// The path.
        path: CanvasPath,
        /// Whether by the even-odd rule.
        even_odd: bool,
    },
    /// Strokes a path.
    Stroke(CanvasPath),
    /// Draws a line of text, in which spaces of all kinds are spaces.
    Text {
        /// The text.
        text: Box<str>,
        /// The point that alignment and baseline refer to.
        at: [f32; 2],
        /// Text that is wider is made narrower.
        max_width: Option<f32>,
        /// Whether to draw outlines, with the stroke paint and line style.
        stroke: bool,
    },
    /// Draws part of a picture.
    Image {
        /// The picture.
        source: CanvasSource,
        /// x, y, width and height in the picture's own pixels; not negative,
        /// but may reach out of it.
        from: [f32; 4],
        /// Where to; negative sizes turn it around.
        to: [f32; 4],
    },
}

/// A picture for a canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasSource {
    /// An `<img>` whose [size](crate::JsHost::image_size) is known.
    Element(NodeId),
    /// Another canvas, or the same one, as it is now.
    Canvas(CanvasId),
}

/// What filling and stroking puts down.
#[derive(Clone, Debug, PartialEq)]
pub enum CanvasPaint {
    /// One colour.
    Color([f32; 4]),
    /// A gradient.
    Gradient(CanvasGradient),
    /// A picture, repeated.
    Pattern {
        /// The picture. A canvas is a copy made for the pattern, which does
        /// not change.
        source: CanvasSource,
        /// Whether it repeats along x and along y.
        repeat: [bool; 2],
        /// From the picture's pixels to the coordinates it is used in.
        transform: [f64; 6],
    },
}

/// A gradient in the coordinates it is used in.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasGradient {
    /// Its shape.
    pub kind: CanvasGradientKind,
    /// Offsets from 0 to 1, ascending, and colours. Those between are mixed
    /// without premultiplying. With none, nothing is drawn.
    pub stops: Vec<(f32, [f32; 4])>,
}

/// The shape of a [`CanvasGradient`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CanvasGradientKind {
    /// Between two points. If they are the same, nothing is drawn.
    Linear {
        /// Offset 0.
        from: [f32; 2],
        /// Offset 1.
        to: [f32; 2],
    },
    /// Between two circles, each x, y and radius, and beyond both of them. If
    /// they are the same, nothing is drawn.
    Radial {
        /// Offset 0.
        from: [f32; 3],
        /// Offset 1.
        to: [f32; 3],
    },
    /// Clockwise around a point.
    Conic {
        /// In radians, from the x axis.
        angle: f32,
        /// The point.
        center: [f32; 2],
    },
}

/// See [`CanvasCommand::Line`].
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasLine {
    /// More than 0.
    pub width: f32,
    /// 0: butt, 1: round, 2: square.
    pub cap: u8,
    /// 0: miter, 1: round, 2: bevel.
    pub join: u8,
    /// More than 0.
    pub miter_limit: f32,
    /// Lengths of dashes and gaps, an even number of them; empty for none.
    pub dash: Box<[f32]>,
    /// Where in the dashes a line starts.
    pub dash_offset: f32,
}

impl Default for CanvasLine {
    fn default() -> Self {
        CanvasLine {
            width: 1.0,
            cap: 0,
            join: 0,
            miter_limit: 10.0,
            dash: Box::default(),
            dash_offset: 0.0,
        }
    }
}

/// See [`CanvasCommand::Font`].
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasFont {
    /// In px.
    pub size: f32,
    /// 1 to 1000.
    pub weight: u16,
    /// Italic or oblique.
    pub italic: bool,
    /// Small capitals.
    pub small_caps: bool,
    /// Reduce uppercase letters too.
    pub all_small_caps: bool,
    /// OpenType tags for petite, unicase and titling capitals.
    pub caps_features: &'static [[u8; 4]],
    /// Enable pair kerning.
    pub kerning: bool,
    /// Enable standard ligatures.
    pub ligatures: bool,
    /// The value of `font-family`, as in CSS.
    pub families: Box<str>,
    /// Added after each letter, in px.
    pub letter_spacing: f32,
    /// Added to each space, in px.
    pub word_spacing: f32,
    /// 0: start, 1: end, 2: left, 3: right, 4: center.
    pub align: u8,
    /// 0: alphabetic, 1: top, 2: hanging, 3: middle, 4: ideographic,
    /// 5: bottom.
    pub baseline: u8,
    /// Whether text runs from right to left.
    pub rtl: bool,
    /// `font-stretch` as a fraction, 1 for normal.
    pub stretch: f32,
}

impl Default for CanvasFont {
    fn default() -> Self {
        CanvasFont {
            size: 10.0,
            weight: 400,
            italic: false,
            small_caps: false,
            all_small_caps: false,
            caps_features: &[],
            kerning: true,
            ligatures: true,
            families: "sans-serif".into(),
            letter_spacing: 0.0,
            word_spacing: 0.0,
            align: 0,
            baseline: 0,
            rtl: false,
            stretch: 1.0,
        }
    }
}

/// The measures of a line of text in px; see
/// [`JsHost::measure_text`](crate::JsHost::measure_text). All distances are
/// from the left end of the alphabetic baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CanvasTextMetrics {
    /// The advance of all glyphs.
    pub width: f64,
    /// To the left, to the right, up and down to the edges of the ink.
    pub ink: [f64; 4],
    /// Ascent and descent of the font.
    pub font: [f64; 2],
}

macro_rules! composites {
    ($($name:ident $text:literal,)*) => {
        /// The `globalCompositeOperation`, named as in CSS and Porter-Duff.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        #[allow(missing_docs)]
        pub enum CanvasComposite {
            #[default]
            $($name,)*
        }

        const COMPOSITES: &[(CanvasComposite, &str)] = &[$((CanvasComposite::$name, $text),)*];
    };
}

composites! {
    SourceOver "source-over",
    SourceIn "source-in",
    SourceOut "source-out",
    SourceAtop "source-atop",
    DestinationOver "destination-over",
    DestinationIn "destination-in",
    DestinationOut "destination-out",
    DestinationAtop "destination-atop",
    Lighter "lighter",
    Copy "copy",
    Xor "xor",
    Multiply "multiply",
    Screen "screen",
    Overlay "overlay",
    Darken "darken",
    Lighten "lighten",
    ColorDodge "color-dodge",
    ColorBurn "color-burn",
    HardLight "hard-light",
    SoftLight "soft-light",
    Difference "difference",
    Exclusion "exclusion",
    Hue "hue",
    Saturation "saturation",
    Color "color",
    Luminosity "luminosity",
}

/// What the engine knows of a canvas.
struct Surface {
    id: CanvasId,
    /// The context, or whatever else script holds on to.
    owner: v8::Weak<v8::Object>,
    size: [u32; 2],
    /// Has pixels that script may not read, as they came from another origin.
    tainted: bool,
    outline: Outline,
    transform: Matrix,
    saved: Vec<Matrix>,
    /// Was drawn on since `canvasFresh` asked.
    fresh: bool,
    revision: u32,
}

impl Surface {
    fn pixels(&self) -> usize {
        self.size[0] as usize * self.size[1] as usize
    }
}

/// The canvases of a document that have pixels.
#[derive(Default)]
pub(crate) struct Canvases {
    list: Vec<Surface>,
    last: u32,
    /// The prelude has drawn something that [`flush`] did not see yet.
    pub pending: bool,
    /// Some WebGL context has something to show.
    pub gl_pending: bool,
    /// Task in which a WebGL fence was last observed unsignaled.
    pub gl_task: u64,
    swept: u64,
}

impl Canvases {
    // Zero means no canvas. Reusing an id could give an old bitmap the
    // pixels and origin flag of a different surface.
    fn next_id(&mut self) -> Option<CanvasId> {
        // Videos and frames use bits 30 and 31 of the same surface key.
        self.last = self.last.checked_add(1).filter(|&id| id < 1 << 30)?;
        Some(CanvasId(self.last))
    }

    fn get(&mut self, id: u32) -> Option<&mut Surface> {
        // Ids ascend.
        let at = self.list.binary_search_by_key(&id, |s| s.id.0).ok()?;
        self.list.get_mut(at)
    }

    /// It was drawn on.
    pub fn mark(&mut self, id: u32) {
        if let Some(surface) = self.get(id) {
            surface.fresh = true;
            surface.revision = surface.revision.wrapping_add(1);
        }
    }

    fn total(&self) -> usize {
        self.list.iter().map(Surface::pixels).sum()
    }

    /// Takes out those that script has lost.
    pub fn sweep(&mut self) -> Vec<CanvasId> {
        let mut gone = Vec::new();
        self.list.retain(|s| {
            let alive = !s.owner.is_empty();
            if !alive {
                gone.push(s.id);
            }
            alive
        });
        gone
    }

    /// Takes out all.
    pub fn clear(&mut self) -> Vec<CanvasId> {
        self.pending = false;
        self.gl_pending = false;
        self.list.drain(..).map(|s| s.id).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Tells the host of canvases that are gone. Called with nothing borrowed.
pub(crate) fn sweep(shared: &crate::state::Shared) {
    if shared.state.borrow().canvases.is_empty() {
        return;
    }
    let gone = shared.state.borrow_mut().canvases.sweep();
    let host = &mut *shared.host.borrow_mut();
    for id in gone {
        host.canvas_close(id);
    }
}

// ----- the buffer of the prelude -----

/// Its operations; those on paths are in `canvas_path`.
mod code {
    pub const SELECT: u8 = 0;
    pub const SAVE: u8 = 1;
    pub const RESTORE: u8 = 2;
    pub const TRANSFORM: u8 = 3;
    pub const RESET: u8 = 4;
    pub const CLIP: u8 = 5;
    pub const FILL: u8 = 6;
    pub const STROKE: u8 = 7;
    pub const COLOR: u8 = 11;
    pub const GRADIENT: u8 = 13;
    pub const PATTERN: u8 = 15;
    pub const ALPHA: u8 = 17;
    pub const COMPOSITE: u8 = 18;
    pub const SHADOW: u8 = 19;
    pub const LINE: u8 = 20;
    pub const SMOOTHING: u8 = 21;
    pub const FILTER: u8 = 22;
    pub const FONT: u8 = 23;
    pub const FILL_RECT: u8 = 24;
    pub const STROKE_RECT: u8 = 25;
    pub const CLEAR_RECT: u8 = 26;
    pub const TEXT: u8 = 27;
    pub const IMAGE: u8 = 28;
    pub const BEGIN: u8 = 40;
}

fn arity(code: u8) -> Option<usize> {
    Some(match code {
        code::SELECT | code::ALPHA | code::COMPOSITE | code::FILTER => 1,
        code::SAVE | code::RESTORE | code::BEGIN => 0,
        code::TRANSFORM | code::LINE => 6,
        // The rule, and a `Path2D` or -1.
        code::CLIP | code::FILL | code::STROKE => 2,
        code::RESET | code::GRADIENT | code::SMOOTHING => 2,
        code::COLOR | code::TEXT => 5,
        code::PATTERN => 10,
        code::SHADOW => 7,
        code::FONT => 13,
        code::FILL_RECT | code::STROKE_RECT | code::CLEAR_RECT => 4,
        code::IMAGE => 10,
        _ => return path::path_arity(code),
    })
}

/// Commands handed over at once: a full buffer can stand for much more, as it
/// names paths and texts.
const MAX_BATCH_BYTES: usize = 1 << 20;

/// `canvasFlush(numbers, count, others)`: carries out the first `count`
/// numbers; `others` are the texts, paths and pictures they refer to.
fn flush<'s>(scope: &mut v8::PinScope<'s, '_>, args: Args<'s>, _rv: Ret<'s>) {
    let mut numbers = floats(args.get(0));
    numbers.truncate(args.get(1).uint32_value(scope).unwrap_or(0) as usize);
    let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(2)) else {
        return;
    };
    // The page can have got hold of the list, through a method of arrays that
    // it replaced. So reading it may run script, which must neither see the
    // state while it is taken out, nor come between the check whether a
    // picture is for script and the drawing of it. All is read before that.
    // Each operation names one of them at most.
    let count = (list.length() as usize).min(numbers.len()) as u32;
    let others: Vec<v8::Local<v8::Value>> =
        (0..count).map_while(|i| list.get_index(scope, i)).collect();
    let shared = ffi::shared(scope);
    let max_path = shared.limits.canvas_path;
    // Out of the state, as the host may ask for the document.
    let mut canvases = std::mem::take(&mut shared.state.borrow_mut().canvases);
    canvases.pending = false;
    let mut drawing = Drawing {
        canvases: &mut canvases,
        batch: Vec::new(),
        bytes: 0,
        current: 0,
    };
    let mut too_long = false;
    let mut rest = &numbers[..];
    while let Some((&code, tail)) = rest.split_first() {
        let code = code as u8;
        let Some(count) = arity(code).filter(|&c| c <= tail.len()) else {
            break;
        };
        let (n, tail) = tail.split_at(count);
        rest = tail;
        too_long |= drawing.step(scope, code, n, &others, max_path);
    }
    drawing.send(scope);
    shared.state.borrow_mut().canvases = canvases;
    if too_long {
        throw_dom(scope, "QuotaExceededError", "the path is too long");
    }
}

fn floats(value: v8::Local<v8::Value>) -> Vec<f64> {
    let Ok(view) = v8::Local::<v8::Float64Array>::try_from(value) else {
        return Vec::new();
    };
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    let (chunks, _) = bytes.as_chunks::<8>();
    chunks.iter().map(|c| f64::from_ne_bytes(*c)).collect()
}

struct Drawing<'a> {
    canvases: &'a mut Canvases,
    batch: Vec<CanvasCommand>,
    bytes: usize,
    current: u32,
}

/// A number for the host; huge ones become the largest there are.
fn small(v: f64) -> f32 {
    (v as f32).clamp(f32::MIN, f32::MAX)
}

fn rect(n: &[f64]) -> [f32; 4] {
    [small(n[0]), small(n[1]), small(n[2]), small(n[3])]
}

impl Drawing<'_> {
    /// Hands over what there is.
    fn send(&mut self, scope: &v8::Isolate) {
        self.bytes = 0;
        if self.batch.is_empty() {
            return;
        }
        let commands = std::mem::take(&mut self.batch);
        // The size may have changed with a command among these.
        if let Some(surface) = self.canvases.get(self.current) {
            surface.fresh = true;
            if commands.iter().any(|c| {
                matches!(
                    c,
                    CanvasCommand::Reset { .. }
                        | CanvasCommand::FillRect(_)
                        | CanvasCommand::StrokeRect(_)
                        | CanvasCommand::ClearRect(_)
                        | CanvasCommand::Fill { .. }
                        | CanvasCommand::Stroke(_)
                        | CanvasCommand::Text { .. }
                        | CanvasCommand::Image { .. }
                )
            }) {
                surface.revision = surface.revision.wrapping_add(1);
            }
            let host = &mut *ffi::shared(scope).host.borrow_mut();
            host.canvas_draw(CanvasId(self.current), commands);
        }
    }

    /// One operation. Returns whether a path has become too long, and was
    /// given up. Runs no script, so it converts nothing: what should be a text
    /// and is none counts as missing.
    fn step<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        code: u8,
        n: &[f64],
        others: &[v8::Local<'s, v8::Value>],
        max_path: usize,
    ) -> bool {
        if code == code::SELECT {
            self.send(scope);
            self.current = n[0] as u32;
            return false;
        }
        let need = match code {
            // Only the width of text may be left out.
            code::TEXT => 3,
            // Factors that were too large leave nothing to see.
            code::TRANSFORM => 0,
            _ => n.len(),
        };
        if n[..need].iter().any(|v| !v.is_finite()) {
            return false;
        }
        let Some(surface) = self.canvases.get(self.current) else {
            return false;
        };
        if code >= code::BEGIN {
            if code == code::BEGIN {
                surface.outline.clear();
            } else {
                surface.outline.op(&surface.transform, code, n);
            }
            let too_long = surface.outline.len() > max_path;
            if too_long {
                surface.outline.clear();
            }
            return too_long;
        }
        let dead = surface.pixels() == 0;
        let other = |i: f64| others.get(i as usize).copied().filter(|_| i >= 0.0);
        let text = |i: f64| other(i).filter(|t| t.is_string());
        let mut taints = false;
        let command = match code {
            code::SAVE => {
                surface.saved.push(surface.transform);
                CanvasCommand::Save
            }
            code::RESTORE => match surface.saved.pop() {
                Some(transform) => {
                    surface.transform = transform;
                    CanvasCommand::Restore
                }
                None => return false,
            },
            code::TRANSFORM if n.iter().any(|v| !v.is_finite()) => {
                surface.transform = [0.0; 6];
                CanvasCommand::Transform(surface.transform)
            }
            code::TRANSFORM => {
                surface.transform = [n[0], n[1], n[2], n[3], n[4], n[5]];
                CanvasCommand::Transform(surface.transform)
            }
            code::RESET => {
                surface.tainted = false;
                surface.transform = IDENTITY;
                surface.saved = Vec::new();
                surface.outline.clear();
                surface.size = [n[0] as u32, n[1] as u32];
                CanvasCommand::Reset {
                    width: surface.size[0],
                    height: surface.size[1],
                }
            }
            code::CLIP | code::FILL | code::STROKE => {
                let transform = surface.transform;
                let outline = match other(n[1]) {
                    None => surface.outline.seen_from(&transform),
                    Some(ops) => {
                        let mut outline = Outline::default();
                        outline.ops(&IDENTITY, &floats(ops), max_path);
                        path::invert(&transform).and_then(|_| outline.seen_from(&IDENTITY))
                    }
                };
                let even_odd = n[0] != 0.0;
                match (code, outline) {
                    (code::CLIP, path) => CanvasCommand::Clip {
                        path: path.unwrap_or_default(),
                        even_odd,
                    },
                    (_, None) => return false,
                    (code::FILL, Some(path)) => CanvasCommand::Fill { path, even_odd },
                    (_, Some(path)) => CanvasCommand::Stroke(path),
                }
            }
            code::COLOR => paint(
                n[0],
                CanvasPaint::Color([small(n[1]), small(n[2]), small(n[3]), small(n[4])]),
            ),
            code::GRADIENT => {
                let numbers = other(n[1]).map(floats).unwrap_or_default();
                let Some(gradient) = gradient(&numbers) else {
                    return false;
                };
                paint(n[0], CanvasPaint::Gradient(gradient))
            }
            code::PATTERN => {
                let Some(source) = source(scope, other(n[1]), n[2], &mut taints) else {
                    return false;
                };
                let repeat = n[3] as u8;
                let pattern = CanvasPaint::Pattern {
                    source,
                    repeat: [repeat & 1 != 0, repeat & 2 != 0],
                    transform: [n[4], n[5], n[6], n[7], n[8], n[9]],
                };
                paint(n[0], pattern)
            }
            code::ALPHA => CanvasCommand::Alpha(n[0].clamp(0.0, 1.0) as f32),
            code::COMPOSITE => {
                let mode = COMPOSITES.get(n[0] as usize);
                CanvasCommand::Composite(mode.map_or_else(Default::default, |m| m.0))
            }
            code::SHADOW => CanvasCommand::Shadow {
                color: rect(n),
                blur: small(n[4].max(0.0)),
                offset: [small(n[5]), small(n[6])],
            },
            code::LINE => CanvasCommand::Line(CanvasLine {
                width: small(n[0]).max(f32::MIN_POSITIVE),
                cap: n[1] as u8,
                join: n[2] as u8,
                miter_limit: small(n[3]).max(f32::MIN_POSITIVE),
                dash: other(n[4])
                    .map(floats)
                    .unwrap_or_default()
                    .into_iter()
                    .map(small)
                    .collect(),
                dash_offset: small(n[5]),
            }),
            code::SMOOTHING => CanvasCommand::Smoothing(n[0] != 0.0, n[1] as u8),
            code::FILTER => {
                let text = text(n[0]).and_then(|t| to_text(scope, t));
                CanvasCommand::Filter(text.unwrap_or_default().into())
            }
            code::FONT => {
                let families = text(n[0]);
                CanvasCommand::Font(font(scope, families, n))
            }
            code::FILL_RECT => CanvasCommand::FillRect(rect(n)),
            code::STROKE_RECT => CanvasCommand::StrokeRect(rect(n)),
            code::CLEAR_RECT => CanvasCommand::ClearRect(rect(n)),
            code::TEXT => {
                let Some(text) = text(n[0]).and_then(|t| to_text(scope, t)) else {
                    return false;
                };
                CanvasCommand::Text {
                    text: text.into(),
                    at: [small(n[1]), small(n[2])],
                    max_width: n[3].is_finite().then(|| small(n[3])),
                    stroke: n[4] != 0.0,
                }
            }
            code::IMAGE => {
                let Some(source) = source(scope, other(n[0]), n[1], &mut taints) else {
                    return false;
                };
                CanvasCommand::Image {
                    source,
                    from: rect(&n[2..]),
                    to: rect(&n[6..]),
                }
            }
            _ => return false,
        };
        if let CanvasCommand::Image { source, .. }
        | CanvasCommand::FillPaint(CanvasPaint::Pattern { source, .. })
        | CanvasCommand::StrokePaint(CanvasPaint::Pattern { source, .. }) = &command
        {
            if let CanvasSource::Canvas(id) = source {
                taints |= match self.canvases.get(id.0) {
                    Some(source) if source.pixels() > 0 => source.tainted,
                    _ => return false,
                };
            }
            if taints {
                if let Some(surface) = self.canvases.get(self.current) {
                    surface.tainted = true;
                }
            }
        }
        // One without pixels keeps count of its state only.
        if dead && !matches!(command, CanvasCommand::Reset { .. }) {
            return false;
        }
        self.bytes += 64
            + match &command {
                CanvasCommand::Fill { path, .. }
                | CanvasCommand::Clip { path, .. }
                | CanvasCommand::Stroke(path) => path.bytes(),
                CanvasCommand::Text { text, .. } | CanvasCommand::Filter(text) => text.len(),
                CanvasCommand::Font(font) => font.families.len(),
                CanvasCommand::Line(line) => line.dash.len() * 4,
                CanvasCommand::FillPaint(CanvasPaint::Gradient(g))
                | CanvasCommand::StrokePaint(CanvasPaint::Gradient(g)) => g.stops.len() * 20,
                _ => 0,
            };
        self.batch.push(command);
        if self.bytes > MAX_BATCH_BYTES {
            self.send(scope);
        }
        false
    }
}

fn paint(stroke: f64, paint: CanvasPaint) -> CanvasCommand {
    if stroke != 0.0 {
        CanvasCommand::StrokePaint(paint)
    } else {
        CanvasCommand::FillPaint(paint)
    }
}

/// The picture of an element, or else the canvas `id`. Notes if its pixels are
/// not for script.
fn source<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    element: Option<v8::Local<'s, v8::Value>>,
    id: f64,
    taints: &mut bool,
) -> Option<CanvasSource> {
    let Some(element) = element else {
        return Some(CanvasSource::Canvas(CanvasId(id as u32)));
    };
    let node = node_arg(scope, element)?;
    let host = &mut *ffi::shared(scope).host.borrow_mut();
    host.image_size(node)?;
    *taints |= !host.image_is_readable(node);
    Some(CanvasSource::Element(node))
}

/// `[kind, six numbers, then offset and colour of each stop]`
fn gradient(numbers: &[f64]) -> Option<CanvasGradient> {
    let (head, stops) = numbers.split_at_checked(7)?;
    if numbers.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let n = |i: usize| small(head[i]);
    let kind = match head[0] as u8 {
        0 => CanvasGradientKind::Linear {
            from: [n(1), n(2)],
            to: [n(3), n(4)],
        },
        1 => CanvasGradientKind::Radial {
            from: [n(1), n(2), n(3)],
            to: [n(4), n(5), n(6)],
        },
        _ => CanvasGradientKind::Conic {
            angle: n(1),
            center: [n(2), n(3)],
        },
    };
    let mut stops: Vec<_> = stops
        .chunks_exact(5)
        .map(|s| (s[0].clamp(0.0, 1.0) as f32, rect(&s[1..])))
        .collect();
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(CanvasGradient { kind, stops })
}

/// `n` without its first number: size, weight, italic, small capitals, letter
/// and word spacing, alignment, baseline, direction
/// and width.
fn font<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    families: Option<v8::Local<'s, v8::Value>>,
    n: &[f64],
) -> CanvasFont {
    const PETITE_CAPS: &[[u8; 4]] = &[*b"pcap"];
    const ALL_PETITE_CAPS: &[[u8; 4]] = &[*b"c2pc", *b"pcap"];
    const UNICASE: &[[u8; 4]] = &[*b"unic"];
    const TITLING_CAPS: &[[u8; 4]] = &[*b"titl"];

    let families = families.and_then(|f| to_text(scope, f)).unwrap_or_default();
    CanvasFont {
        size: small(n[1]),
        weight: n[2].clamp(1.0, 1000.0) as u16,
        italic: n[3] != 0.0,
        small_caps: matches!(n[4] as u8, 1 | 2),
        all_small_caps: n[4] == 2.0,
        caps_features: match n[4] as u8 {
            3 => PETITE_CAPS,
            4 => ALL_PETITE_CAPS,
            5 => UNICASE,
            6 => TITLING_CAPS,
            _ => &[],
        },
        kerning: n[11] != 0.0,
        ligatures: n[12] != 0.0,
        families: families.into(),
        letter_spacing: small(n[5]),
        word_spacing: small(n[6]),
        align: n[7] as u8,
        baseline: n[8] as u8,
        rtl: n[9] != 0.0,
        stretch: n[10].clamp(0.0, 10.0) as f32,
    }
}

// ----- what the prelude calls -----

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    use add_native as add;
    add(s, natives, "canvasOpen", open);
    add(s, natives, "canvasPending", pending);
    add(s, natives, "canvasFlush", flush);
    add(s, natives, "canvasFits", fits);
    add(s, natives, "canvasFresh", fresh);
    add(s, natives, "canvasRead", read);
    add(s, natives, "canvasFrame", frame);
    add(s, natives, "canvasWrite", write);
    add(s, natives, "canvasEncode", encode);
    add(s, natives, "canvasDecode", decode);
    add(s, natives, "canvasColor", parse_color);
    add(s, natives, "canvasText", measure);
    add(s, natives, "canvasPath", convert_path);
    add(s, natives, "canvasHit", hit);
    crate::webgl::natives_into(s, natives);
}

pub(crate) fn draws_canvas(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_bool(ffi::shared(scope).host.borrow_mut().draws_canvas());
}

/// `canvasPending()`: there is something in the buffer now.
fn pending(scope: Scope, _args: Args, _rv: Ret) {
    ffi::shared(scope).state.borrow_mut().canvases.pending = true;
}

/// Has the prelude flush what it has. Called at the end of each task.
pub(crate) fn finish(scope: &mut v8::PinScope) {
    let shared = ffi::shared(scope);
    let (hook, sweep, draw) = {
        let mut state = shared.state.borrow_mut();
        let epoch = shared.heap.collections.get();
        let sweep = state.canvases.swept != epoch;
        let draw = state.canvases.pending || state.canvases.gl_pending;
        if !sweep && !draw {
            return;
        }
        state.canvases.swept = epoch;
        (state.hooks.draw.clone(), sweep, draw)
    };
    if let Some(hook) = hook {
        v8::scope!(let scope, scope);
        if sweep {
            let sweep = v8::null(scope).into();
            event_loop::call(scope, &hook, &[sweep]);
        }
        if draw {
            event_loop::call(scope, &hook, &[]);
        }
    }
    let canvases = &mut shared.state.borrow_mut().canvases;
    canvases.pending = false;
    canvases.gl_pending = false;
}

/// An `<img>` is about to get another picture: what script has drawn with the
/// one it has is carried out first. Called with nothing borrowed.
pub(crate) fn picture_leaves(scope: &mut v8::PinScope, element: NodeId) {
    let shared = ffi::shared(scope);
    let (hook, element) = {
        let state = &mut *shared.state.borrow_mut();
        if state.canvases.last == 0 {
            return;
        }
        (state.hooks.draw.clone(), crate::bindings::wrap(scope, state, element))
    };
    if let (Some(hook), Some(element)) = (hook, element) {
        v8::scope!(let scope, scope);
        event_loop::call(scope, &hook, &[element.into()]);
    }
}

/// The size a canvas gets of what script wants: nothing, if that is too large
/// for one, or for all together. Those of canvas `id` are not counted.
fn allowed(scope: &mut v8::PinScope, id: u32, size: [f64; 2]) -> [u32; 2] {
    let [w, h] = size.map(|v| {
        if v.is_finite() {
            v.max(0.0).trunc()
        } else {
            0.0
        }
    });
    let limits = ffi::shared(scope).limits;
    let side = limits.canvas_side as f64;
    if w > side || h > side || w * h > limits.canvas_pixels as f64 {
        return [0, 0];
    }
    let fits = |scope: &v8::Isolate| {
        let canvases = &mut ffi::shared(scope).state.borrow_mut().canvases;
        let own = canvases.get(id).map_or(0, |s| s.pixels());
        let total = canvases.total().saturating_sub(own) as f64;
        total + w * h <= limits.canvas_total_pixels as f64
    };
    if !fits(scope) {
        // Those that script has dropped may be all that is in the way.
        collect(scope);
        if !fits(scope) {
            return [0, 0];
        }
    }
    [w as u32, h as u32]
}

/// `canvasFits(id, width, height)`: the size that such a canvas gets.
fn fits(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let size = [1, 2].map(|i| args.get(i).number_value(scope).unwrap_or(0.0));
    let size = allowed(scope, id, size);
    let values = size.map(|v| v8::Integer::new_from_unsigned(scope, v).into());
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `canvasFresh(id)`: whether it was drawn on since the last call.
fn fresh(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let canvases = &mut ffi::shared(scope).state.borrow_mut().canvases;
    rv.set_bool(canvases.get(id).is_some_and(|s| std::mem::take(&mut s.fresh)));
}

/// `canvasOpen(owner, element, width, height)`: the number of a new canvas
/// that lives as long as `owner`, or 0.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_uint32(0);
    let Ok(owner) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let size = [2, 3].map(|i| args.get(i).number_value(scope).unwrap_or(0.0));
    let node = node_arg(scope, args.get(1));
    let size = allowed(scope, 0, size);
    let shared = ffi::shared(scope);
    if shared.state.borrow().canvases.list.len() >= shared.limits.canvases {
        collect(scope);
        if shared.state.borrow().canvases.list.len() >= shared.limits.canvases {
            return throw_dom(scope, "QuotaExceededError", "too many canvases");
        }
    }
    let Some(id) = shared.state.borrow_mut().canvases.next_id() else {
        return;
    };
    crate::media::tell_freed(shared);
    let opened = shared
        .host
        .borrow_mut()
        .canvas_open(id, node, size[0], size[1]);
    if !opened {
        return;
    }
    let owner = v8::Weak::new(scope, owner);
    shared.state.borrow_mut().canvases.list.push(Surface {
        id,
        owner,
        size,
        tainted: false,
        outline: Outline::default(),
        transform: IDENTITY,
        saved: Vec::new(),
        fresh: true,
        revision: 1,
    });
    rv.set_uint32(id.0);
}

/// Reads x, y, width and height from `at` on; `None` if it is empty or too
/// large.
fn area(scope: &mut v8::PinScope, args: &Args, at: i32) -> Option<[i64; 4]> {
    let mut out = [0; 4];
    for (i, o) in out.iter_mut().enumerate() {
        let v = args.get(at + i as i32).number_value(scope)?;
        if !(v.abs() < 1e10) {
            return None;
        }
        *o = v.trunc() as i64;
    }
    let pixels = out[2].checked_mul(out[3])?;
    let max = ffi::shared(scope).limits.canvas_pixels as i64;
    (out[2] > 0 && out[3] > 0 && pixels <= max).then_some(out)
}

/// The part of an area that is on a canvas.
fn on_canvas([x, y, w, h]: [i64; 4], size: [u32; 2]) -> Option<[u32; 4]> {
    let (left, top) = (x.max(0), y.max(0));
    let right = (x + w).min(size[0].into());
    let bottom = (y + h).min(size[1].into());
    (right > left && bottom > top).then(|| {
        [
            left as u32,
            top as u32,
            (right - left) as u32,
            (bottom - top) as u32,
        ]
    })
}

/// Whether script may have the pixels of a canvas. Throws if not. All that
/// gives out pixels asks this right before it reads them: converting an
/// argument can run script, which draws a picture of another origin.
fn may_read(scope: &mut v8::PinScope, id: u32) -> bool {
    let tainted = {
        let canvases = &mut ffi::shared(scope).state.borrow_mut().canvases;
        canvases.get(id).is_some_and(|s| s.tainted)
    };
    if tainted {
        let why = "the canvas has pixels of another origin";
        throw_dom(scope, "SecurityError", why);
    }
    !tainted
}

/// The pixels of an area as RGBA, not premultiplied. What is not on the canvas
/// is transparent. For script only after [`may_read`].
fn pixels(isolate: &v8::Isolate, id: u32, area: [i64; 4]) -> Vec<u8> {
    let [x, y, w, h] = area;
    let mut out = vec![0; (w * h * 4) as usize];
    let shared = ffi::shared(isolate);
    let size = shared.state.borrow_mut().canvases.get(id).map(|s| s.size);
    let Some(part) = size.and_then(|size| on_canvas(area, size)) else {
        return out;
    };
    let read = shared.host.borrow_mut().canvas_read(CanvasId(id), part);
    let row = part[2] as usize * 4;
    if let Some(bytes) = read.filter(|b| b.len() == row * part[3] as usize) {
        let left = (i64::from(part[0]) - x) as usize * 4;
        let top = (i64::from(part[1]) - y) as usize;
        for (line, from) in out
            .chunks_exact_mut(w as usize * 4)
            .skip(top)
            .zip(bytes.chunks_exact(row))
        {
            line[left..left + row].copy_from_slice(from);
        }
    }
    out
}

/// Check origin cleanliness even before a track has a consumer. Read the
/// actual surface size, never dimensions supplied by a page getter.
fn frame(scope: Scope, args: Args, mut rv: Ret) {
    use lean_sys::capture::{Caught, Picture};
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let track = args.get(1).uint32_value(scope).unwrap_or(0);
    if track == 0 {
        may_read(scope, id);
        return;
    }
    let last = args.get(2).uint32_value(scope).unwrap_or(0);
    let shared = ffi::shared(scope);
    let Some((tainted, revision)) = shared
        .state
        .borrow_mut()
        .canvases
        .get(id)
        .map(|s| (s.tainted, s.revision))
    else {
        return;
    };
    if tainted {
        rv.set_bool(false);
        return;
    }
    if last == revision {
        return;
    }
    let Some(feed) = crate::capture::feed(shared, track).filter(|f| f.wanted()) else {
        return;
    };
    let size = shared.state.borrow_mut().canvases.get(id).map(|s| s.size);
    let Some([width, height]) = size else { return };
    if width == 0 || height == 0 || width > 4096 || height > 4096 || width * height > 4096 * 2160 {
        return;
    }
    let pixels = pixels(scope, id, [0, 0, width.into(), height.into()]);
    rv.set_uint32(revision);
    feed.send(Caught::Picture(std::sync::Arc::new(Picture {
        width,
        height,
        pixels,
    })));
}

/// `canvasRead(id, x, y, width, height)`: a `Uint8Array`, or `undefined` if
/// that is too much. Throws if the pixels are not for script.
fn read(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let Some(area) = area(scope, &args, 1) else {
        return;
    };
    if !may_read(scope, id) {
        return;
    }
    let bytes = pixels(scope, id, area);
    if let Some(array) = byte_array(scope, bytes) {
        rv.set(array.into());
    }
}

/// `canvasWrite(id, pixels, width, x, y, dirty x, y, width, height)`: puts a
/// part of a picture that is `width` wide on the canvas, its corner at x, y.
fn write(scope: Scope, args: Args, _rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(args.get(1)) else {
        return;
    };
    let width = args.get(2).uint32_value(scope).unwrap_or(0) as usize;
    let [x, y] = [3, 4].map(|i| args.get(i).integer_value(scope).unwrap_or(0));
    let far = |v: i64| v.abs() > 1 << 32;
    let Some([dx, dy, dw, dh]) = area(scope, &args, 5).filter(|_| !far(x) && !far(y)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let size = {
        let canvases = &mut shared.state.borrow_mut().canvases;
        canvases.pending = true;
        canvases.mark(id);
        canvases.get(id).map(|s| s.size)
    };
    let part = size.and_then(|size| on_canvas([x + dx, y + dy, dw, dh], size));
    let Some(part) = part else { return };
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    let left = (i64::from(part[0]) - x) as usize;
    let top = (i64::from(part[1]) - y) as usize;
    let (w, h) = (part[2] as usize, part[3] as usize);
    let mut out = Vec::with_capacity(w * h * 4);
    for line in top..top + h {
        let at = (line * width + left) * 4;
        let Some(row) = bytes.get(at..at + w * 4) else {
            return;
        };
        out.extend_from_slice(row);
    }
    shared
        .host
        .borrow_mut()
        .canvas_write(CanvasId(id), part, &out);
}

/// `canvasEncode(id, type, quality)`: `[type, bytes]`, or `undefined` for a
/// canvas without pixels. Throws if they are not for script.
fn encode(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let kind = to_text(scope, args.get(1)).unwrap_or_default();
    let quality = args.get(2);
    let quality = quality
        .is_number()
        .then(|| quality.number_value(scope))
        .flatten()
        .filter(|q| (0.0..=1.0).contains(q));
    if !may_read(scope, id) {
        return;
    }
    let shared = ffi::shared(scope);
    let size = shared.state.borrow_mut().canvases.get(id).map(|s| s.size);
    let Some([w, h]) = size.filter(|s| s[0] > 0 && s[1] > 0) else {
        return;
    };
    let made = shared
        .host
        .borrow_mut()
        .canvas_encode(CanvasId(id), &kind, quality);
    let (kind, bytes) = made.unwrap_or_else(|| {
        let pixels = pixels(scope, id, [0, 0, w.into(), h.into()]);
        ("image/png".to_owned(), png(&pixels, w, h))
    });
    if let Some(bytes) = byte_array(scope, bytes) {
        let values = [js_str(scope, &kind).into(), bytes.into()];
        rv.set(v8::Array::new_with_elements(scope, &values).into());
    }
}

/// `canvasDecode(id, bytes)`: turns the empty canvas `id` into the picture in
/// a file. Returns its size, or `undefined` if there is none in it.
fn decode(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(args.get(1)) else {
        return;
    };
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    let shared = ffi::shared(scope);
    let limits = shared.limits;
    let total = shared.state.borrow().canvases.total();
    let max = limits
        .canvas_pixels
        .min(limits.canvas_total_pixels.saturating_sub(total));
    let size = shared
        .host
        .borrow_mut()
        .canvas_decode(CanvasId(id), &bytes, max);
    let Some((w, h)) = size else { return };
    if let Some(surface) = shared.state.borrow_mut().canvases.get(id) {
        surface.size = [w, h];
    }
    let values = [w, h].map(|v| v8::Integer::new_from_unsigned(scope, v).into());
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `canvasColor(text)`: `[r, g, b, a, how it is shown]`, or `undefined`.
fn parse_color(scope: Scope, args: Args, mut rv: Ret) {
    if args.length() == 3 {
        let Some(text) = to_text(scope, args.get(0)) else { return };
        let value = color::input_color(&text, args.get(1).is_true(), args.get(2).is_true());
        return rv.set(js_str(scope, &value).into());
    }
    let Some(value) = to_text(scope, args.get(0)).and_then(|t| color::parse(&t)) else {
        return;
    };
    let mut values: Vec<v8::Local<v8::Value>> = value
        .iter()
        .map(|&v| v8::Number::new(scope, v.into()).into())
        .collect();
    values.push(js_str(scope, &color::show(value)).into());
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `canvasText(text, numbers of the font, families)`: `[width, left, right,
/// up, down, ascent, descent]`
fn measure<'s>(scope: &mut v8::PinScope<'s, '_>, args: Args<'s>, mut rv: Ret<'s>) {
    let Some(text) = to_text(scope, args.get(0)) else {
        return;
    };
    let n = floats(args.get(1));
    if n.len() < 13 {
        return;
    }
    let font = font(scope, Some(args.get(2)), &n);
    let host = &mut *ffi::shared(scope).host.borrow_mut();
    let m = host.measure_text(&text, &font).unwrap_or_else(|| {
        // Close enough for pages that only want to know if something fits.
        let size = f64::from(font.size);
        let letters = text.chars().count() as f64;
        let width = letters * (size * 0.5 + f64::from(font.letter_spacing));
        CanvasTextMetrics {
            width,
            ink: [0.0, width, size * 0.7, size * 0.2],
            font: [size * 0.9, size * 0.2],
        }
    });
    let [left, right, up, down] = m.ink;
    let values = [m.width, left, right, up, down, m.font[0], m.font[1]]
        .map(|v| v8::Number::new(scope, if v.is_finite() { v } else { 0.0 }).into());
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `canvasPath(svg text)` or `canvasPath(numbers, transform)`: a `Uint8Array`
/// with the numbers of a path of points only.
fn convert_path(scope: Scope, args: Args, mut rv: Ret) {
    let outline = if args.get(0).is_string() {
        from_svg(&to_text(scope, args.get(0)).unwrap_or_default())
    } else {
        let mut outline = Outline::default();
        let transform = Matrix::try_from(floats(args.get(1))).unwrap_or(IDENTITY);
        let max = ffi::shared(scope).limits.canvas_path;
        outline.ops(&transform, &floats(args.get(0)), max);
        outline
    };
    let bytes = outline
        .to_ops()
        .iter()
        .flat_map(|v| v.to_ne_bytes())
        .collect();
    if let Some(array) = byte_array(scope, bytes) {
        rv.set(array.into());
    }
}

/// `canvasHit(id, x, y, rule, width, path)`: whether a point is in the path or
/// the current one or, with a width that is not 0, on its outline.
fn hit(scope: Scope, args: Args, mut rv: Ret) {
    let n = [0, 1, 2, 3, 4].map(|i| args.get(i).number_value(scope).unwrap_or(f64::NAN));
    let given = args.get(5);
    let max_path = ffi::shared(scope).limits.canvas_path;
    let canvases = &mut ffi::shared(scope).state.borrow_mut().canvases;
    let Some(surface) = canvases.get(n[0] as u32) else {
        return rv.set_bool(false);
    };
    if n.iter().any(|v| !v.is_finite()) {
        return rv.set_bool(false);
    }
    let mut own = Outline::default();
    let outline = if given.is_float64_array() {
        own.ops(&surface.transform, &floats(given), max_path);
        &own
    } else {
        &surface.outline
    };
    let point = [n[1], n[2]];
    rv.set_bool(if n[4] != 0.0 {
        outline.stroke_covers(&surface.transform, point, n[4])
    } else {
        outline.covers(point, n[3] != 0.0)
    });
}

// ----- PNG -----

/// A PNG file that is not compressed, for hosts that do not
/// [encode](crate::JsHost::canvas_encode).
fn png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let row = width as usize * 4;
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for line in rgba.chunks_exact(row) {
        raw.push(0);
        raw.extend_from_slice(line);
    }
    let mut data = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xffff).peekable();
    while let Some(block) = blocks.next() {
        data.push(blocks.peek().is_none().into());
        let len = block.len() as u16;
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&(!len).to_le_bytes());
        data.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    // So many can be added before they have to be reduced.
    for chunk in raw.chunks(5552) {
        for &v in chunk {
            a += u32::from(v);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    data.extend_from_slice(&(b << 16 | a).to_be_bytes());

    let table: [u32; 256] = std::array::from_fn(|i| {
        (0..8).fold(i as u32, |c, _| {
            if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            }
        })
    });
    let mut head = Vec::new();
    head.extend_from_slice(&width.to_be_bytes());
    head.extend_from_slice(&height.to_be_bytes());
    head.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (name, body) in [(b"IHDR", &head), (b"IDAT", &data), (b"IEND", &Vec::new())] {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        let crc = out[start..].iter().fold(!0u32, |c, &v| {
            table[((c ^ u32::from(v)) & 255) as usize] ^ (c >> 8)
        });
        out.extend_from_slice(&(!crc).to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_ids_stop_before_video_ids() {
        let mut canvases = Canvases {
            last: (1 << 30) - 2,
            ..Default::default()
        };
        assert_eq!(canvases.next_id(), Some(CanvasId((1 << 30) - 1)));
        assert_eq!(canvases.next_id(), None);
        assert_eq!(canvases.next_id(), None);
    }

    #[test]
    fn a_png_has_the_right_sums() {
        let file = png(&[255, 0, 0, 255], 1, 1);
        assert_eq!(&file[..8], b"\x89PNG\r\n\x1a\n");
        // Known from other encoders: the CRC of an empty IEND.
        assert_eq!(&file[file.len() - 4..], [0xae, 0x42, 0x60, 0x82]);
        let sum = [0x05, 0x00, 0x01, 0xff];
        assert_eq!(&file[file.len() - 20..file.len() - 16], sum, "Adler-32");
    }

    #[test]
    fn composites_match_the_prelude() {
        let names: Vec<_> = COMPOSITES.iter().map(|c| c.1).collect();
        let prelude = include_str!("prelude_canvas.js").replace("'\n      + '", "");
        assert!(prelude.contains(&names.join(" ")));
        assert_eq!(COMPOSITES[9].0, CanvasComposite::Copy);
    }
}
