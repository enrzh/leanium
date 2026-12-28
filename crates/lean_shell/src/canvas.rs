//! The canvases of a page, and the pictures that its scripts draw on them.
//!
//! `lean_js` records what script draws, `lean_paint` draws it. The types of both
//! mirror each other, so most of this is translation. What it adds: which
//! element shows which canvas. The pictures that are drawn come from
//! [`pictures`](crate::pictures).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use lean_dom::{atoms as a, Document, NodeId};
use lean_js as js;
use lean_layout::{ResolvedImage, Size};
use lean_paint::{self as paint, CanvasResources, CanvasStore, DeviceRect, DisplayList, FontContext, ImageId, ImageStore};
use lean_style::{FilterFunction, FontFace};


/// A script that draws a picture nobody has sent for yet waits this long.
pub(crate) const DRAW_WAIT: Duration = Duration::from_secs(3);
/// Bytes of pixels that the canvases of a hidden page keep as they are; those
/// of the others are compressed.
const HIDDEN: usize = 4 << 20;

/// The canvases of a page.
pub(crate) struct Canvases {
    store: CanvasStore,
    /// Those that WebGL draws on.
    gl: crate::webgl::Contexts,
    /// Shows them, and everything else that the page paints.
    pub images: Rc<ImageStore>,
    /// Which canvas an element shows.
    nodes: HashMap<NodeId, u32>,
    /// What frames show, by the number of their canvas.
    frames: HashMap<u32, crate::frames::Picture>,
    /// The players whose film is of another origin: not for script.
    opaque: std::collections::HashSet<u32>,
    framed: Vec<ImageId>,
    /// What the players of the page are doing, for their controls.
    pub players: HashMap<NodeId, crate::controls::State>,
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
            gl: Default::default(),
            images,
            nodes: HashMap::new(),
            frames: HashMap::new(),
            opaque: Default::default(),
            framed: Vec::new(),
            players: HashMap::new(),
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
        self.store.memory().bytes + self.gl.bytes() + self.frames.values().map(|p| p.list.memory_usage()).sum::<usize>()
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
        self.gl.close(id);
        self.store.close(id.0, &self.images);
        self.nodes.retain(|_, c| *c != id.0);
    }

    // ----- pictures of players, see `media.rs` -----

    /// The number of the canvas of a player; those of script count from one.
    fn film(player: u32) -> u32 {
        player | 1 << 30
    }

    /// A `<video>` shows this picture from now on.
    pub fn show_film(&mut self, node: NodeId, player: u32, frame: &crate::film::Frame, readable: bool) {
        let surface = Self::film(player);
        if !readable {
            self.opaque.insert(surface);
        }
        let (width, height) = (frame.width, frame.height);
        if self.nodes.get(&node) != Some(&surface) {
            self.store.open(surface, width, height, &self.images);
            self.store.set_hidden(surface, self.hidden);
            self.nodes.insert(node, surface);
            self.shown.push(node);
        }
        self.store.write(surface, [0, 0, width, height], &frame.pixels);
        self.drawn = true;
    }

    /// The player is gone, and its picture with it.
    pub fn close_film(&mut self, player: u32) {
        let surface = Self::film(player);
        self.shown.extend(self.nodes.iter().filter(|(_, c)| **c == surface).map(|(n, _)| *n));
        self.store.close(surface, &self.images);
        self.nodes.retain(|_, c| *c != surface);
        self.opaque.remove(&surface);
    }

    /// The surface of the film that an element shows.
    fn film_of(&self, node: NodeId) -> Option<u32> {
        self.nodes.get(&node).copied().filter(|surface| surface & (1 << 30) != 0)
    }

    /// The size of the pictures of the film that an element shows.
    pub fn film_size(&self, node: NodeId) -> Option<(u32, u32)> {
        let image = self.store.image(self.film_of(node)?)?;
        self.images.size(image)
    }

    /// Whether script may read the film of an element, if it shows one.
    pub fn film_readable(&self, node: NodeId) -> Option<bool> {
        Some(!self.opaque.contains(&self.film_of(node)?))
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
    /// One whose document another process has is a black box, or a white one.
    pub fn nest_frames(&self, list: &mut DisplayList, white: bool) {
        for (surface, p) in &self.frames {
            if let Some(image) = self.store.image(*surface) {
                let picture = p.white.as_ref().filter(|_| white).unwrap_or(&p.list);
                list.replace_image(image, picture, &p.assets, p.at);
            }
        }
    }

    /// Leaves out direct far frames so the browser can see what is behind them.
    pub fn backdrop(&self, list: &mut DisplayList) -> bool {
        let empty = std::sync::Arc::new(DisplayList::new());
        let mut found = false;
        for (surface, p) in &self.frames {
            if let Some(image) = self.store.image(*surface) {
                let picture = if p.placeholder { &empty } else { &p.list };
                let replaced = list.replace_image(image, picture, &p.assets, p.at);
                // A local child with holes has no transparent pass of its own.
                // Keep the page-color fallback instead of painting black in them.
                if replaced && !p.placeholder && p.white.is_some() {
                    return false;
                }
                found |= replaced && p.placeholder;
            }
        }
        found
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
        self.players.remove(&node);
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

    // ----- WebGL, see `webgl.rs` -----

    pub fn webgl_open(&mut self, id: js::CanvasId, width: u32, height: u32, attributes: js::GlAttributes, origin: &crate::security::Origin) -> Option<[u32; 2]> {
        self.gl.open(id, width, height, attributes, origin)
    }

    pub fn webgl(&mut self, id: js::CanvasId, call: u32, numbers: &[f64], data: js::GlData) -> js::GlAnswer {
        self.gl.call(id, call, numbers, data)
    }

    /// Puts what a context has drawn on its canvas. False on loss or a pending picture.
    pub fn webgl_show(&mut self, id: js::CanvasId) -> bool {
        let (shown, complete) = self.gl.show(id, &mut self.store);
        self.drawn |= shown;
        complete
    }

    /// What a `<canvas>` shows, if script has drawn on it. Its size comes from
    /// the attributes, as before.
    pub fn picture(&self, doc: &Document, node: NodeId) -> Option<ResolvedImage> {
        let id = self.store.image(*self.nodes.get(&node)?)?;
        if doc.tag(node) == Some(a::IFRAME) {
            return Some(ResolvedImage { id, size: Size { width: 300.0, height: 150.0 } });
        }
        if doc.tag(node) == Some(a::VIDEO) {
            // The size of the film, not that of the attributes.
            let (width, height) = self.images.size(id)?;
            return Some(ResolvedImage { id, size: Size { width: width as f32, height: height as f32 } });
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
        self.gl.painted();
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
            // A film is drawn as it is now, not as its poster.
            js::CanvasSource::Element(node) => match self.film_of(node) {
                Some(surface) => self.store.image(surface),
                None => picture(node),
            },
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
        all_small_caps: f.all_small_caps,
        caps_features: f.caps_features,
        kerning: f.kerning,
        ligatures: f.ligatures,
        families: f.families,
        letter_spacing: f.letter_spacing,
        word_spacing: f.word_spacing,
        align: f.align,
        baseline: f.baseline,
        rtl: f.rtl,
        stretch: f.stretch,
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

/// Shared by the hosts, the driver and the view of a page.
pub(crate) type SharedCanvases = Rc<RefCell<Canvases>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_direct_placeholder_gets_a_backdrop() {
        let mut frames = Canvases::new(Rc::new(ImageStore::new(0)));
        let node = lean_dom::parse_html(b"<iframe>", None).root();
        for placeholder in [false, true] {
            let picture = crate::frames::Picture {
                list: Default::default(),
                white: Some(Default::default()),
                at: paint::Point::new(0.0, 0.0),
                assets: Default::default(),
                placeholder,
            };
            frames.show_frame(node, 1, picture);
            let mut list = DisplayList::new();
            assert!(!frames.backdrop(&mut list));
            let image = frames.store.image(1).unwrap();
            list.image(image, paint::Rect::new(0.0, 0.0, 20.0, 20.0), None, paint::Sampling::Pixelated);
            assert_eq!(frames.backdrop(&mut list), placeholder);
        }
    }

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
}
