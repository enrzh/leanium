//! The loaded page and the types around it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use lean_dom::{atoms, Document, NodeId};
use lean_paint::{FontContext, ImageId, ImageStore, Point};
use lean_style::{FontFace, ScopedSheets, SheetSet, StyleMap, Url};

use crate::canvas::SharedCanvases;
use crate::options::Viewport;
use crate::scripts::ScriptReport;
use crate::security::{Initiator, PageSecurity};
use crate::shadow::Sheets;
use crate::svg::Drawings;

/// What kind of resource an error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceKind {
    /// The page itself (HTTP error status).
    Document,
    /// A style sheet or `@import`.
    Stylesheet,
    /// An image.
    Image,
    /// A script or module.
    Script,
    /// A web font.
    Font,
}

/// A sub-resource that could not be used. The page still renders.
#[derive(Clone, Debug)]
pub struct ResourceError {
    /// The URL, or the reference as written if it could not be resolved.
    pub url: String,
    /// What it was for.
    pub kind: ResourceKind,
    /// Why it failed.
    pub message: String,
}

impl fmt::Display for ResourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} {}: {}", self.kind, self.url, self.message)
    }
}

/// Why a page could not be loaded at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageError {
    /// The input is neither a URL nor a usable path.
    InvalidUrl(String),
    /// The document could not be fetched.
    Fetch {
        /// The URL.
        url: String,
        /// The reason.
        message: String,
    },
    /// It is a file, and who asked for it may not save any. What is there stays.
    Unsaved {
        /// The URL.
        url: String,
        /// The reason.
        message: String,
    },
}

impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PageError::InvalidUrl(m) => write!(f, "invalid URL: {m}"),
            PageError::Fetch { url, message } | PageError::Unsaved { url, message } => write!(f, "cannot load {url}: {message}"),
        }
    }
}

impl std::error::Error for PageError {}

/// Wall time per load stage.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    /// Fetching the document.
    pub fetch_document: Duration,
    /// Parsing it into a DOM.
    pub parse: Duration,
    /// Fetching and parsing style sheets (all waves of `@import`s).
    pub fetch_css: Duration,
    /// Running scripts, with the waits for them and what they request.
    pub scripts: Duration,
    /// Computing styles during the load (needed to find background images).
    pub style: Duration,
    /// Fetching images and registering them.
    pub fetch_images: Duration,
    /// From the start until the `load` event had been handled, or could have
    /// been on a page without scripts. Images are fetched after it.
    pub to_load: Duration,
    /// From the start until everything was here that the first picture needs.
    pub to_first_paint_ready: Duration,
}

/// Counts from a load.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoadCounts {
    /// Decoded body bytes received over http(s), document included. Not wire bytes.
    pub bytes_downloaded: u64,
    /// Sub-resource requests started (sheets and images).
    pub resources_requested: usize,
    /// Style sheets in the cascade, imports included, without the built-in one.
    pub stylesheets: usize,
    /// Style rules in those sheets.
    pub rules: usize,
    /// Sheets the loader had to fetch on the main thread because the
    /// prefetch did not know them. Zero means every sheet was fetched in parallel.
    pub css_late_fetches: usize,
    /// Images that were fetched and are known to the store.
    pub images: usize,
}

/// One image the page uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedImage {
    /// Handle in [`LoadedImages::store`].
    pub id: ImageId,
    /// Intrinsic width in pixels (EXIF orientation applied).
    pub width: u32,
    /// Intrinsic height in pixels.
    pub height: u32,
    /// Encoded size in bytes.
    pub bytes: usize,
    /// Whether scripts of the page may read its pixels: it is from the origin
    /// of the page or came with CORS.
    pub readable: bool,
}

/// The images of a page, by absolute URL (fragment removed).
///
/// The layout crate's image resolver is a lookup here: [`for_node`](Self::for_node)
/// for `<img>` elements and [`get`](Self::get) for CSS `url(...)` values.
pub struct LoadedImages {
    /// Holds the encoded files; decodes them when painting.
    pub store: Rc<ImageStore>,
    /// What scripts have drawn.
    pub(crate) canvases: SharedCanvases,
    pub(crate) by_url: HashMap<String, LoadedImage>,
    /// Those of elements that were asked for and did not come.
    pub(crate) failed: HashSet<String>,
    /// The URL an element shows, and its pixels per CSS px.
    pub(crate) by_node: HashMap<NodeId, (String, f32)>,
    /// Pictures made from inline `<svg>` elements.
    pub(crate) drawings: RefCell<Drawings>,
    /// The fonts of the page until they are registered.
    pub(crate) fonts: RefCell<Vec<PendingFont>>,
}

/// An unpacked web font.
pub(crate) struct PendingFont {
    /// The number of its rule.
    pub rule: usize,
    pub face: FontFace,
    pub url: String,
    pub data: Vec<u8>,
}

impl LoadedImages {
    pub(crate) fn new(canvases: SharedCanvases, page: &PageSecurity) -> Self {
        let store = canvases.borrow().images.clone();
        LoadedImages {
            store,
            canvases,
            by_url: HashMap::new(),
            failed: HashSet::new(),
            by_node: HashMap::new(),
            drawings: RefCell::new(Drawings::new(page)),
            fonts: RefCell::default(),
        }
    }

    /// The image at an absolute URL.
    pub fn get(&self, url: &str) -> Option<&LoadedImage> {
        self.by_url.get(url).or_else(|| self.by_url.get(url.split_once('#')?.0))
    }

    /// Pixels of that image per CSS px of the element.
    pub fn density(&self, node: NodeId) -> f32 {
        self.by_node.get(&node).map_or(1.0, |u| u.1)
    }

    /// Hands the web fonts of the page over to a font context. Does nothing
    /// the second time.
    pub fn register_fonts(&self, origin: &str, fonts: &FontContext) {
        for f in self.fonts.take() {
            crate::fonts::register(fonts, origin, &f.face, &f.url, f.data);
        }
    }

    /// The image an element shows, for `<img>` after `srcset`/`<picture>` selection.
    pub fn for_node(&self, node: NodeId) -> Option<&LoadedImage> {
        self.by_node.get(&node).and_then(|u| self.by_url.get(&u.0))
    }

    /// The URL chosen for an element, even if it failed to load.
    pub fn url_for_node(&self, node: NodeId) -> Option<&str> {
        self.by_node.get(&node).map(|u| crate::pictures::url_of(&u.0)).filter(|u| !u.is_empty())
    }

    /// Number of distinct images.
    pub fn len(&self) -> usize {
        self.by_url.len()
    }

    /// True if no image was loaded.
    pub fn is_empty(&self) -> bool {
        self.by_url.is_empty()
    }

    /// All images with their URLs.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &LoadedImage)> {
        self.by_url.iter().map(|(u, i)| (crate::pictures::url_of(u), i))
    }
}

/// A document with everything it needs to be styled and drawn.
pub struct LoadedPage {
    /// The URL after redirects.
    pub url: Url,
    /// HTTP status (200 for files and data URLs).
    pub status: u16,
    /// The parsed document.
    pub document: Document,
    /// The base for relative URLs: the document URL, or `<base href>` joined to it.
    pub base_url: Url,
    /// The author style sheets in cascade order.
    pub sheets: SheetSet,
    /// Those of shadow trees.
    pub(crate) scoped: ScopedSheets,
    /// The custom elements without a definition; `None` if none has one.
    pub(crate) undefined: Option<HashSet<NodeId>>,
    /// The images.
    pub images: LoadedImages,
    /// Stage times of the load.
    pub timings: Timings,
    /// Counts of the load.
    pub counts: LoadCounts,
    /// Sub-resources that failed.
    pub errors: Vec<ResourceError>,
    /// What scripts did; `None` if none ran.
    pub scripts: Option<ScriptReport>,
    /// Origin and policies. Its [`warnings`](PageSecurity::warnings) list what
    /// was blocked, requests of scripts included.
    pub security: PageSecurity,
    /// What its scripts have given the focus.
    pub(crate) states: lean_style::ElementStates,
    /// Styles computed during the load, kept for the first [`style`](crate::style) call.
    pub(crate) styles: RefCell<Option<(Viewport, StyleMap)>>,
    /// Fonts that were needed during the load.
    pub(crate) fonts: RefCell<Option<FontContext>>,
    /// Where scripts have scrolled the page, and its elements.
    pub(crate) scroll: Cell<(f32, f32)>,
    pub(crate) scrolls: HashMap<NodeId, Point>,
}

impl LoadedPage {
    pub(crate) fn is_defined(&self, node: NodeId) -> bool {
        self.undefined.as_ref().is_some_and(|u| !u.contains(&node))
    }

    pub(crate) fn sheets_of_trees<'a>(&'a self, defined: &'a dyn Fn(NodeId) -> bool) -> Sheets<'a> {
        Sheets { document: &self.sheets, scoped: &self.scoped, defined }
    }

    /// For [`LoadOptions::initiator`](crate::LoadOptions::initiator) of a load that a link on this page starts.
    pub fn as_initiator(&self) -> Initiator {
        self.security.as_initiator()
    }

    /// Fonts for the first rendering, those that the load has already used
    /// included. Later calls give a new context.
    pub fn take_fonts(&self) -> FontContext {
        self.fonts.take().unwrap_or_else(FontContext::new)
    }

    /// The text of the first `<title>`, whitespace collapsed.
    pub fn title(&self) -> Option<String> {
        let doc = &self.document;
        let node = doc
            .descendants(doc.root())
            .find(|&n| doc.tag(n) == Some(atoms::TITLE) && doc.is_html_element(n))?;
        let text = doc.text_content(node);
        let title = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!title.is_empty()).then_some(title)
    }
}
