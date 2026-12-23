//! The canvases of a page, and the pictures that its scripts draw on them.
//!
//! `lean_js` records what script draws, `lean_paint` draws it. The types of both
//! mirror each other, so most of this is translation. What it adds: which
//! element shows which canvas, and where the pictures of `<img>` elements come
//! from.
//!
//! # Pictures for script
//!
//! `lean_js` tells of every `src` that script sets ([`Pictures::load`]). Most
//! pages only want to hear `load`, which it fires as if the picture had
//! arrived. One that draws it needs the picture itself: on a page with a canvas
//! it is fetched, and `load` waits for it. Other pages do not send requests for
//! pictures that they may never show. What a `blob:` URL stands for is there
//! already, and gone when script revokes it, so it is always taken.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lean_dom::{atoms as a, Document, NodeId};
use lean_js as js;
use lean_layout::{ResolvedImage, Size};
use lean_net::Client;
use lean_paint::{self as paint, CanvasResources, CanvasStore, DeviceRect, DisplayList, FontContext, ImageId, ImageStore};
use lean_style::{FilterFunction, FontFace, Url};

use crate::images;
use crate::options::{Budget, LoadOptions};
use crate::page::LoadedImage;
use crate::pool::fetch_one;
use crate::security::PageSecurity;
use crate::urls::resolve_url;

/// A script that draws a picture nobody has sent for yet waits this long.
pub(crate) const DRAW_WAIT: Duration = Duration::from_secs(3);
/// Pictures that scripts of one page may load this way.
const MAX_PICTURES: usize = 2000;
/// Bytes of pixels that the canvases of a hidden page keep as they are; those
/// of the others are compressed.
const HIDDEN: usize = 4 << 20;

/// The canvases of a page.
pub(crate) struct Canvases {
    store: CanvasStore,
    /// Shows them, and everything else that the page paints.
    pub images: Rc<ImageStore>,
    /// Which canvas an element shows.
    nodes: HashMap<NodeId, u32>,
    /// What frames show, by the number of their canvas.
    frames: HashMap<u32, crate::frames::Picture>,
    framed: Vec<ImageId>,
    /// Elements that show one since [`take_shown`](Self::take_shown).
    shown: Vec<NodeId>,
    /// Something was drawn since [`take_damage`](Self::take_damage).
    drawn: bool,
    /// The page is out of sight.
    hidden: bool,
    /// The last `filter`, as text and as what it means.
    filter: Option<(Box<str>, Vec<paint::Filter>)>,
}

impl Canvases {
    pub fn new(images: Rc<ImageStore>) -> Canvases {
        Canvases {
            store: CanvasStore::default(),
            images,
            nodes: HashMap::new(),
            frames: HashMap::new(),
            framed: Vec::new(),
            shown: Vec::new(),
            drawn: false,
            hidden: false,
            filter: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        // Those of frames are not drawn by script.
        self.store.memory().canvases == self.nodes.values().filter(|id| **id >> 31 == 1).count()
    }

    /// Bytes of the pixels, and of the pictures of frames.
    pub fn bytes(&self) -> usize {
        self.store.memory().bytes + self.frames.values().map(|p| p.list.memory_usage()).sum::<usize>()
    }

    pub fn open(&mut self, id: js::CanvasId, node: Option<NodeId>, width: u32, height: u32) -> bool {
        self.store.open(id.0, width, height, &self.images);
        // Those that are not shown only take part in drawing.
        self.store.set_hidden(id.0, self.hidden || node.is_none());
        if let Some(node) = node {
            self.nodes.insert(node, id.0);
            self.shown.push(node);
        }
        true
    }

    pub fn close(&mut self, id: js::CanvasId) {
        self.store.close(id.0, &self.images);
        self.nodes.retain(|_, c| *c != id.0);
    }

    // ----- pictures of frames, see `frames.rs` -----

    /// An `<iframe>` shows this from now on. For the layout it has an image of
    /// one empty pixel, in the place of which [`nest_frames`](Self::nest_frames)
    /// puts the picture.
    pub fn show_frame(&mut self, node: NodeId, surface: u32, picture: crate::frames::Picture) {
        if self.nodes.get(&node) != Some(&surface) {
            self.store.open(surface, 1, 1, &self.images);
            self.nodes.insert(node, surface);
            self.shown.push(node);
        }
        self.frames.insert(surface, picture);
        self.framed.extend(self.store.image(surface));
    }

    pub fn close_frame(&mut self, node: NodeId, surface: u32) {
        self.store.close(surface, &self.images);
        self.frames.remove(&surface);
        if self.nodes.get(&node) == Some(&surface) {
            self.nodes.remove(&node);
            self.shown.push(node);
        }
    }

    /// Puts what frames show into a list that paints a part of the page.
    pub fn nest_frames(&self, list: &mut DisplayList) {
        for (surface, p) in &self.frames {
            if let Some(image) = self.store.image(*surface) {
                list.replace_image(image, &p.list, &p.assets, p.at);
            }
        }
    }

    /// The images of the frames that look different since the last call.
    pub fn take_framed(&mut self) -> Vec<ImageId> {
        std::mem::take(&mut self.framed)
    }

    pub fn has_framed(&self) -> bool {
        !self.framed.is_empty()
    }

    /// Which canvas each element shows.
    pub fn nodes(&self) -> HashMap<NodeId, u32> {
        self.nodes.clone()
    }

    /// Has elements show canvases that they have shown before, if both are still
    /// there and the element shows no other.
    pub fn show_again(&mut self, doc: &Document, before: HashMap<NodeId, u32>) {
        for (node, id) in before {
            let is_there = doc.is_alive(node) && doc.tag(node) == Some(a::CANVAS) && self.store.image(id).is_some();
            if is_there && !self.nodes.contains_key(&node) {
                self.nodes.insert(node, id);
                self.shown.push(node);
            }
        }
    }

    /// The element is gone.
    pub fn forget(&mut self, node: NodeId) {
        self.nodes.remove(&node);
    }

    /// Draws at once. `picture` knows those of `<img>` elements.
    pub fn draw(
        &mut self,
        id: js::CanvasId,
        commands: Vec<js::CanvasCommand>,
        fonts: &FontContext,
        picture: &dyn Fn(NodeId) -> Option<ImageId>,
    ) {
        // Boxes have the size of the canvas.
        if commands.iter().any(|c| matches!(c, js::CanvasCommand::Reset { .. })) {
            self.shown.extend(self.nodes.iter().filter(|(_, c)| **c == id.0).map(|(n, _)| *n));
        }
        let commands: Vec<_> = commands.into_iter().filter_map(|c| self.translate(c, picture)).collect();
        self.store.draw(id.0, &commands, &CanvasResources { fonts, images: &self.images });
        self.drawn = true;
    }

    pub fn read(&mut self, id: js::CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        self.store.read(id.0, area)
    }

    pub fn write(&mut self, id: js::CanvasId, area: [u32; 4], pixels: &[u8]) {
        self.store.write(id.0, area, pixels);
        self.drawn = true;
    }

    pub fn encode(&mut self, id: js::CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)> {
        self.store.encode(id.0, kind, quality).map(|(kind, bytes)| (kind.to_owned(), bytes))
    }

    pub fn decode(&mut self, id: js::CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        self.drawn = true;
        self.store.decode(id.0, file, max_pixels)
    }

    /// What a `<canvas>` shows, if script has drawn on it. Its size comes from
    /// the attributes, as before.
    pub fn picture(&self, doc: &Document, node: NodeId) -> Option<ResolvedImage> {
        let id = self.store.image(*self.nodes.get(&node)?)?;
        if doc.tag(node) == Some(a::IFRAME) {
            return Some(ResolvedImage { id, size: Size { width: 300.0, height: 150.0 } });
        }
        let side = |name, default| {
            let value = doc.attr(node, name).and_then(|v| v.trim().parse::<f32>().ok());
            value.filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(default)
        };
        Some(ResolvedImage { id, size: Size { width: side(a::WIDTH, 300.0), height: side(a::HEIGHT, 150.0) } })
    }

    /// The elements that show a canvas now and did not before.
    pub fn take_shown(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.shown)
    }

    /// Whether [`take_damage`](Self::take_damage) may have something.
    pub fn is_drawn(&self) -> bool {
        self.drawn
    }

    /// What was drawn on since the last call, in pixels of the canvas.
    pub fn take_damage(&mut self) -> Vec<(ImageId, DeviceRect)> {
        self.drawn = false;
        self.store.take_damage()
    }

    /// The page went out of sight or came back.
    pub fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
        for id in self.nodes.values() {
            self.store.set_hidden(*id, hidden);
        }
        if hidden {
            self.store.trim_hidden(HIDDEN);
        }
    }

    /// Compresses all canvases that nobody sees, and drops the pictures of
    /// frames, which come again with the page. Returns the bytes freed.
    pub fn trim(&mut self) -> usize {
        let before = self.bytes();
        if self.hidden {
            self.frames.clear();
        }
        self.store.trim_hidden(0);
        before.saturating_sub(self.bytes())
    }

    fn translate(&mut self, command: js::CanvasCommand, picture: &dyn Fn(NodeId) -> Option<ImageId>) -> Option<paint::CanvasCommand> {
        use js::CanvasCommand as From;
        use paint::CanvasCommand as To;
        let image = |source| match source {
            js::CanvasSource::Element(node) => picture(node),
            js::CanvasSource::Canvas(id) => self.store.image(id.0),
        };
        let paint = |p| {
            Some(match p {
                js::CanvasPaint::Color(c) => paint::CanvasPaint::Color(c),
                js::CanvasPaint::Gradient(g) => paint::CanvasPaint::Gradient(gradient(g)),
                js::CanvasPaint::Pattern { source, repeat, transform } => {
                    paint::CanvasPaint::Pattern { image: image(source)?, repeat, transform }
                }
            })
        };
        Some(match command {
            From::Reset { width, height } => To::Reset { width, height },
            From::Save => To::Save,
            From::Restore => To::Restore,
            From::Transform(m) => To::Transform(m),
            From::Clip { path: p, even_odd } => To::Clip { path: path(p), even_odd },
            From::FillPaint(p) => To::FillPaint(paint(p)?),
            From::StrokePaint(p) => To::StrokePaint(paint(p)?),
            From::Alpha(v) => To::Alpha(v),
            From::Composite(mode) => To::Composite(composite(mode)),
            From::Shadow { color, blur, offset } => To::Shadow { color, blur, offset },
            From::Line(l) => To::Line(paint::CanvasLine {
                width: l.width,
                cap: l.cap,
                join: l.join,
                miter_limit: l.miter_limit,
                dash: l.dash,
                dash_offset: l.dash_offset,
            }),
            From::Smoothing(on, quality) => To::Smoothing(on, quality),
            From::Filter(text) => To::Filter(self.filters(text)),
            From::Font(f) => To::Font(font(f)),
            From::FillRect(r) => To::FillRect(r),
            From::StrokeRect(r) => To::StrokeRect(r),
            From::ClearRect(r) => To::ClearRect(r),
            From::Fill { path: p, even_odd } => To::Fill { path: path(p), even_odd },
            From::Stroke(p) => To::Stroke(path(p)),
            From::Text { text, at, max_width, stroke } => To::Text { text, at, max_width, stroke },
            From::Image { source, from, to } => To::Image { image: image(source)?, from, to },
            _ => return None,
        })
    }

    /// What a CSS `filter` means. A page sets the same one again and again.
    fn filters(&mut self, text: Box<str>) -> Vec<paint::Filter> {
        if text.is_empty() || &*text == "none" {
            return Vec::new();
        }
        if self.filter.as_ref().is_none_or(|known| known.0 != text) {
            self.filter = Some((text.clone(), parse_filters(&text)));
        }
        self.filter.as_ref().map(|f| f.1.clone()).unwrap_or_default()
    }
}

/// Has `lean_style` read the text as the style of an element.
fn parse_filters(text: &str) -> Vec<paint::Filter> {
    // Not more than the one declaration.
    if text.contains([';', '{', '}']) {
        return Vec::new();
    }
    let mut doc = lean_dom::parse_html(b"<b>", None);
    let Some(b) = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("b")) else { return Vec::new() };
    if doc.set_attr(b, "style", &format!("color:#000;filter:{text}")).is_err() {
        return Vec::new();
    }
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(1.0, 1.0));
    let Some(style) = styles.get(b) else { return Vec::new() };
    let one = |f: &FilterFunction| {
        Some(match *f {
            FilterFunction::Blur(v) => paint::Filter::Blur(v),
            FilterFunction::DropShadow { x, y, blur, color } => {
                let c = color.resolve(style.text.color);
                let color = paint::Color::rgba(c.r, c.g, c.b, c.a);
                paint::Filter::DropShadow { offset: paint::Point::new(x, y), sigma: blur, color }
            }
            FilterFunction::Brightness(v) => paint::Filter::Brightness(v),
            FilterFunction::Contrast(v) => paint::Filter::Contrast(v),
            FilterFunction::Grayscale(v) => paint::Filter::Grayscale(v),
            FilterFunction::HueRotate(v) => paint::Filter::HueRotate(v),
            FilterFunction::Invert(v) => paint::Filter::Invert(v),
            FilterFunction::Opacity(v) => paint::Filter::Opacity(v),
            FilterFunction::Saturate(v) => paint::Filter::Saturate(v),
            FilterFunction::Sepia(v) => paint::Filter::Sepia(v),
            FilterFunction::Url => return None,
        })
    };
    style.rare.filter.iter().filter_map(one).collect()
}

fn path(p: js::CanvasPath) -> paint::CanvasPath {
    let verb = |v| match v {
        js::PathVerb::Move => paint::CanvasVerb::Move,
        js::PathVerb::Line => paint::CanvasVerb::Line,
        js::PathVerb::Quad => paint::CanvasVerb::Quad,
        js::PathVerb::Cubic => paint::CanvasVerb::Cubic,
        js::PathVerb::Close => paint::CanvasVerb::Close,
    };
    paint::CanvasPath { verbs: p.verbs.into_iter().map(verb).collect(), points: p.points }
}

fn gradient(g: js::CanvasGradient) -> paint::CanvasGradient {
    let kind = match g.kind {
        js::CanvasGradientKind::Linear { from, to } => paint::CanvasGradientKind::Linear { from, to },
        js::CanvasGradientKind::Radial { from, to } => paint::CanvasGradientKind::Radial { from, to },
        js::CanvasGradientKind::Conic { angle, center } => paint::CanvasGradientKind::Conic { angle, center },
    };
    paint::CanvasGradient { kind, stops: g.stops }
}

fn font(f: js::CanvasFont) -> paint::CanvasFont {
    paint::CanvasFont {
        size: f.size,
        weight: f.weight,
        italic: f.italic,
        small_caps: f.small_caps,
        families: f.families,
        letter_spacing: f.letter_spacing,
        word_spacing: f.word_spacing,
        align: f.align,
        baseline: f.baseline,
        rtl: f.rtl,
    }
}

/// Measures a line of text.
pub(crate) fn measure(fonts: &FontContext, text: &str, f: &js::CanvasFont) -> js::CanvasTextMetrics {
    let m = paint::measure_canvas_text(fonts, &font(f.clone()), text);
    js::CanvasTextMetrics { width: m.width, ink: m.ink, font: m.font }
}

macro_rules! same {
    ($mode:expr; $($name:ident)*) => {
        match $mode {
            $(js::CanvasComposite::$name => paint::CanvasComposite::$name,)*
        }
    };
}

fn composite(mode: js::CanvasComposite) -> paint::CanvasComposite {
    same!(mode; SourceOver SourceIn SourceOut SourceAtop DestinationOver DestinationIn DestinationOut DestinationAtop
        Lighter Copy Xor Multiply Screen Overlay Darken Lighten ColorDodge ColorBurn HardLight SoftLight Difference
        Exclusion Hue Saturation Color Luminosity)
}

// ----- pictures for script -----

/// A picture that a script has asked for.
struct Picture {
    /// As resolved.
    url: String,
    /// Whether to ask with CORS, and then with cookies for other origins.
    cors: Option<bool>,
    state: State,
}

enum State {
    /// Nobody has sent for it, as nobody seemed to need it.
    Untouched,
    /// `load` or `error` follow.
    Coming,
    Here(LoadedImage),
    Failed,
}

/// What fetches a picture that is needed at once.
pub(crate) struct Loader {
    pub client: Arc<Client>,
    pub budget: Arc<Budget>,
    pub opts: LoadOptions,
}

/// The web fonts that canvases of a captured page use. A script waits for
/// `document.fonts` before it draws, but that says at once that all is here.
/// So what draws or measures text waits for its font.
///
/// A page that a user sees sends for them, and uses them when they are here.
#[derive(Default)]
pub(crate) struct CanvasFonts {
    /// The page is only captured. One that a user sees must not wait.
    pub waits: bool,
    /// There is a canvas, or a script that will make one.
    pub used: bool,
    /// What the rules in `faces` were found in.
    pub signature: u64,
    pub faces: Vec<FontFace>,
    /// Those that are here or have failed.
    pub done: Vec<FontFace>,
    /// The font that each canvas is set to.
    set: HashMap<u32, js::CanvasFont>,
    /// What was drawn or measured so far: every character once for each font.
    pub asked: Vec<(js::CanvasFont, String)>,
    /// Some of that is new.
    pub is_new: bool,
}

/// Fonts that are told apart in [`CanvasFonts::asked`].
const MAX_ASKED: usize = 64;

impl CanvasFonts {
    /// Notes that some text is drawn or measured.
    pub fn ask(&mut self, font: &js::CanvasFont, text: &str) {
        let same = |f: &js::CanvasFont| f.families == font.families && f.weight == font.weight && f.italic == font.italic;
        let at = match self.asked.iter().position(|a| same(&a.0)) {
            Some(at) => at,
            None if self.asked.len() >= MAX_ASKED => return,
            None => {
                self.asked.push((font.clone(), String::new()));
                self.asked.len() - 1
            }
        };
        let known = &mut self.asked[at].1;
        for c in text.chars() {
            // More characters than that are of a font that is needed anyway.
            if known.len() < 4096 && !known.contains(c) {
                known.push(c);
                self.is_new = true;
            }
        }
    }

    /// The fonts and texts in some commands.
    pub fn texts(&mut self, id: js::CanvasId, commands: &[js::CanvasCommand]) -> Vec<(js::CanvasFont, String)> {
        if !commands.iter().any(|c| matches!(c, js::CanvasCommand::Font(_) | js::CanvasCommand::Text { .. })) {
            return Vec::new();
        }
        let mut out: Vec<(js::CanvasFont, String)> = Vec::new();
        for c in commands {
            match c {
                js::CanvasCommand::Font(f) => drop(self.set.insert(id.0, f.clone())),
                js::CanvasCommand::Text { text, .. } => {
                    let Some(font) = self.set.get(&id.0) else { continue };
                    match out.last_mut().filter(|o| o.0 == *font) {
                        Some(o) => o.1.push_str(text),
                        None => out.push((font.clone(), text.to_string())),
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// The pictures of `<img>` elements that scripts may draw.
#[derive(Default)]
pub(crate) struct Pictures {
    of: HashMap<NodeId, Picture>,
    /// To be sent for by whoever looks after the page.
    wanted: Vec<(NodeId, String)>,
    /// What came with the `src`, and whether it is a picture.
    ready: Vec<(NodeId, bool)>,
    /// How many elements wait for theirs.
    coming: usize,
    /// How often script has loaded one, and whether there was a canvas when
    /// this was last looked at.
    loads: usize,
    drawn: bool,
    /// All that have arrived, by [`key`].
    pub by_url: HashMap<String, LoadedImage>,
    pub loader: Option<Loader>,
}

/// One that came with CORS can be read where the same without cannot, so both
/// are kept.
pub(crate) fn key(url: &str, cors: bool) -> String {
    if cors { format!("cors {url}") } else { url.to_owned() }
}

impl Pictures {
    /// Script has given an element another picture; `url` is what it shows with
    /// its `srcset`. Returns whether [`JsRuntime::image_done`](js::JsRuntime::image_done)
    /// follows.
    pub fn load(&mut self, doc: &Document, request: js::ImageRequest, url: String, canvases: &Canvases) -> bool {
        let node = request.element;
        if self.of.len() >= MAX_PICTURES && !self.of.contains_key(&node) {
            return false;
        }
        let cors = doc.attr_by_name(node, "crossorigin").map(|v| v.trim().eq_ignore_ascii_case("use-credentials"));
        if self.of.get(&node).is_some_and(|p| matches!(p.state, State::Coming) && p.url == url && p.cors == cors) {
            // `src` and `srcset` are set one after the other.
            return true;
        }
        self.forget(node);
        let mut picture = Picture { url, cors, state: State::Untouched };
        self.loads += 1;
        if !canvases.is_empty() {
            self.drawn = true;
        } else if !self.drawn && self.loads.is_power_of_two() {
            // Looking through the document each time would take too long. If
            // one is missed, drawing waits for the picture.
            self.drawn = crate::shadow::below(doc, doc.root()).any(|n| doc.tag(n) == Some(a::CANVAS));
        }
        let mut follows = false;
        if let Some(blob) = request.blob {
            let body = images::Body { bytes: blob.bytes, readable: true };
            let image = images::add(&canvases.images, body).ok();
            self.ready.push((node, image.is_some()));
            if let Some(image) = image {
                self.by_url.insert(key(&picture.url, false), image);
            }
            picture.state = image.map_or(State::Failed, State::Here);
            follows = true;
        } else if self.drawn && !picture.url.is_empty() {
            picture.state = State::Coming;
            self.coming += 1;
            self.wanted.push((node, picture.url.clone()));
            follows = true;
        }
        self.of.insert(node, picture);
        follows
    }

    /// How far the picture of an element is, if it was sent for.
    pub fn state(&self, node: NodeId) -> Option<js::ImageState> {
        match self.of.get(&node)?.state {
            State::Untouched => None,
            State::Coming => Some(js::ImageState::Loading),
            State::Here(_) => Some(js::ImageState::Loaded),
            State::Failed => Some(js::ImageState::Broken),
        }
    }

    /// Those that did not have to be fetched, once each.
    pub fn take_ready(&mut self) -> Vec<(NodeId, bool)> {
        std::mem::take(&mut self.ready)
    }

    /// Whether nothing is known.
    pub fn is_empty(&self) -> bool {
        self.of.is_empty()
    }

    /// The element is gone, or wants another picture.
    pub fn forget(&mut self, node: NodeId) {
        if let Some(Picture { state: State::Coming, .. }) = self.of.remove(&node) {
            self.coming -= 1;
            self.wanted.retain(|w| w.0 != node);
        }
        self.ready.retain(|r| r.0 != node);
    }

    /// Has the pictures of the document fetched before its `load` event, as
    /// scripts may draw them then.
    pub fn want_all(&mut self, doc: &Document, base: &Url) {
        for node in crate::shadow::below(doc, doc.root()).filter(|&n| doc.tag(n) == Some(a::IMG)) {
            let lazy = doc.attr(node, a::LOADING).is_some_and(|l| l.trim().eq_ignore_ascii_case("lazy"));
            if lazy || self.of.contains_key(&node) || self.of.len() >= MAX_PICTURES {
                continue;
            }
            let url = doc.attr(node, a::SRC).filter(|s| !s.trim().is_empty()).and_then(|s| resolve_url(Some(base), s));
            if let Some(url) = url {
                self.of.insert(node, Picture { url: url.to_string(), cors: None, state: State::Coming });
                self.coming += 1;
                self.wanted.push((node, url.into()));
            }
        }
    }

    pub fn take_wanted(&mut self) -> Vec<(NodeId, String)> {
        std::mem::take(&mut self.wanted)
    }

    /// Whether some are on their way.
    pub fn is_waiting(&self) -> bool {
        self.coming > 0
    }

    /// The picture that was wanted for an element is here, or will not come.
    /// Returns whether it still wants that one.
    pub fn arrived(&mut self, node: NodeId, url: &str, image: Option<LoadedImage>) -> bool {
        let Some(p) = self.of.get_mut(&node).filter(|p| p.url == url) else { return false };
        if matches!(p.state, State::Coming) {
            self.coming -= 1;
        }
        p.state = image.map_or(State::Failed, State::Here);
        true
    }

    /// The picture of an element. If it was not sent for, but there are
    /// canvases to draw it on, script waits for it now.
    pub fn get(&mut self, node: NodeId, canvases: &Canvases, page: &PageSecurity) -> Option<LoadedImage> {
        let p = self.of.get_mut(&node)?;
        match p.state {
            State::Here(image) => return Some(image),
            State::Untouched if !canvases.is_empty() => {}
            _ => return None,
        }
        p.state = State::Failed;
        let loader = self.loader.as_ref().filter(|l| l.opts.load_images)?;
        let key = key(&p.url, p.cors.is_some());
        let image = match self.by_url.get(&key) {
            Some(image) => *image,
            None => {
                let (_, mut job) = images::image_job(images::script_request(&p.url, p.cors)?, &loader.opts);
                job.timeout = job.timeout.min(DRAW_WAIT);
                let response = fetch_one(&loader.client, page, &job, &loader.budget).ok()?;
                images::add(&canvases.images, images::body_of(response).ok()?).ok()?
            }
        };
        self.by_url.insert(key, image);
        p.state = State::Here(image);
        Some(image)
    }

    /// The picture of an element, after [`get`](Self::get).
    pub fn here(&self, node: NodeId) -> Option<LoadedImage> {
        match self.of.get(&node)?.state {
            State::Here(image) => Some(image),
            _ => None,
        }
    }
}

/// Shared by the hosts, the driver and the view of a page.
pub(crate) type SharedCanvases = Rc<RefCell<Canvases>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_are_css() {
        let f = parse_filters("blur(2px) drop-shadow(1px 2px 3px red) opacity(50%)");
        assert_eq!(f.len(), 3, "{f:?}");
        assert_eq!(f[0], paint::Filter::Blur(2.0));
        assert!(matches!(f[1], paint::Filter::DropShadow { offset, .. } if (offset.x, offset.y) == (1.0, 2.0)));
        assert_eq!(f[2], paint::Filter::Opacity(0.5));
        assert!(parse_filters("nonsense").is_empty());
        assert!(parse_filters("blur(1px);background:url(https://x.test/)").is_empty());
    }

    #[test]
    fn a_picture_belongs_to_its_last_url() {
        let doc = lean_dom::parse_html(b"<img><img><canvas>", None);
        let nodes: Vec<NodeId> = doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::IMG)).collect();
        let canvases = Canvases::new(Rc::new(ImageStore::new(1 << 20)));
        let mut p = Pictures::default();
        let load = |p: &mut Pictures, url: &str, blob: Option<&[u8]>| {
            let blob = blob.map(|b| js::BlobData { mime: String::new(), bytes: b.to_vec() });
            let request = js::ImageRequest { element: nodes[0], url: url.into(), blob };
            p.load(&doc, request, url.into(), &canvases)
        };
        assert!(load(&mut p, "https://a.test/2", None) && load(&mut p, "https://a.test/3", None));
        assert!(load(&mut p, "https://a.test/3", None), "the same again");
        assert_eq!(p.take_wanted(), [(nodes[0], "https://a.test/3".to_owned())]);
        assert_eq!((p.state(nodes[0]), p.state(nodes[1])), (Some(js::ImageState::Loading), None));
        assert!(!p.arrived(nodes[0], "https://a.test/2", None) && p.is_waiting());
        assert!(p.arrived(nodes[0], "https://a.test/3", None) && !p.is_waiting());
        assert_eq!(p.state(nodes[0]), Some(js::ImageState::Broken));
        assert!(load(&mut p, "blob:https://a.test/x", Some(b"no picture")) && !p.is_waiting());
        assert_eq!(p.take_ready(), [(nodes[0], false)]);
    }
}
