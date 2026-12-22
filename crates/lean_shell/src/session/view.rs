//! What a page looks like at the moment, shared by the session and by the
//! host that answers its scripts.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use lean_dom::{Document, NodeId};
use lean_js::{ContentCheck, DomView, FetchOptions, FetchRequest, JsError, JsHost, LogLevel, ResponseInfo};
use lean_layout::{layout_document, LayoutResult, ResolvedImage, Size};
use lean_paint::{FontContext, ImageStore};
use lean_style::{
    compute_styles_with, ElementStates, MediaQueryList, Position, SheetSet, StyleContext, StyleMap,
};

use crate::computed::computed_value;
use crate::css::{sheet_signature, sheets_from_cache};
use crate::page::LoadedImage;
use crate::script_host::{too_deep, Services, ShellHost};

/// Scripts can have style and layout computed for this long per task. After
/// that they get the last answers, however old.
const LAYOUT_BUDGET: Duration = Duration::from_millis(1000);
/// Console messages kept until the session collects them.
const MAX_CONSOLE: usize = 200;

/// The images of a live page.
pub(crate) struct Images {
    pub store: ImageStore,
    /// By absolute URL; `None` for those that are on their way or failed.
    pub by_url: HashMap<String, Option<LoadedImage>>,
    /// What `<img>` elements show.
    pub by_node: HashMap<NodeId, String>,
}

impl Images {
    fn at(&self, url: &str) -> Option<&LoadedImage> {
        self.by_url.get(url)?.as_ref()
    }
}

fn resolved(image: &LoadedImage) -> ResolvedImage {
    ResolvedImage { id: image.id, size: Size::new(image.width as f32, image.height as f32) }
}

impl lean_layout::ImageResolver for Images {
    fn element_image(&self, _: &Document, element: NodeId) -> Option<ResolvedImage> {
        self.at(self.by_node.get(&element)?).map(resolved)
    }
    fn url_image(&self, url: &str) -> Option<ResolvedImage> {
        self.at(url).map(resolved)
    }
}

/// A message of the bridge script, with the nodes that belong to it.
#[derive(Debug)]
pub(crate) struct Message {
    pub kind: String,
    pub args: Vec<String>,
    pub nodes: Vec<NodeId>,
    /// How many nodes are still to come.
    missing: usize,
}

pub(crate) struct View {
    pub cx: StyleContext<'static>,
    pub states: ElementStates,
    pub styles: Option<StyleMap>,
    pub layout: Option<LayoutResult>,
    /// The layout before the current one, until the session has compared them.
    pub old: Option<LayoutResult>,
    /// Counts layouts.
    pub generation: u64,
    /// The versions of the document that styles and layout belong to. `None`
    /// if it was changed since in a way that has no version.
    pub style_version: Option<u64>,
    pub layout_version: Option<u64>,
    /// A script had styles or layout computed since this was last reset.
    pub computed: bool,
    pub fonts: Option<FontContext>,
    pub images: Images,
    pub scroll: (f32, f32),
    /// Starts the messages of the bridge.
    pub secret: String,
    pub messages: Vec<Message>,
    /// The next question for a rectangle only names a node and a version.
    pub probing: bool,
    pub probed: Option<u64>,
    pub console: Vec<(LogLevel, String)>,
}

impl View {
    pub fn viewport(&self) -> Size {
        Size::new(self.cx.viewport.0, self.cx.viewport.1)
    }

    /// Styles the whole document.
    pub fn style_all(&mut self, doc: &Document, sheets: &SheetSet) {
        let cx = self.cx.clone();
        self.styles = Some(compute_styles_with(doc, &cx.with_states(&self.states), sheets));
    }

    /// Lays the document out. The styles must be up to date.
    pub fn lay_out(&mut self, doc: &Document) {
        let size = self.viewport();
        let Some(styles) = &self.styles else { return };
        let fonts = self.fonts.get_or_insert_with(FontContext::new);
        let new = layout_document(doc, styles, fonts, &self.images, size);
        let old = self.layout.replace(new);
        if self.old.is_none() {
            self.old = old;
        }
        self.generation += 1;
    }

    /// Whether an element is in a box that does not scroll.
    pub fn is_fixed(&self, doc: &Document, node: NodeId) -> bool {
        let Some(styles) = &self.styles else { return false };
        std::iter::once(node)
            .chain(doc.ancestors(node))
            .any(|n| styles.get(n).is_some_and(|s| s.layout.position == Position::Fixed))
    }

    fn message(&mut self, text: &str) {
        let mut parts = text.split(' ').map(|p| crate::session::decode(p, false));
        let kind = parts.next().unwrap_or_default();
        let args: Vec<String> = parts.collect();
        let missing = match kind.as_str() {
            "focus" | "activate" | "reset" | "show" => 1,
            "submit" if args.first().is_some_and(|a| a == "1") => 2,
            "submit" => 1,
            _ => 0,
        };
        if self.messages.len() < 1000 {
            self.messages.push(Message { kind, args, nodes: Vec::new(), missing });
        }
    }
}

/// Answers the scripts of a live page.
pub(crate) struct LiveHost {
    pub shell: ShellHost,
    pub services: Rc<RefCell<Services>>,
    pub view: Rc<RefCell<View>>,
}

impl LiveHost {
    fn update(&mut self, dom: &DomView, layout: bool) {
        let mut services = self.services.borrow_mut();
        let v = &mut *self.view.borrow_mut();
        let version = Some(dom.version);
        let styled = v.styles.is_some() && v.style_version == version;
        let laid = v.layout.is_some() && v.layout_version == version;
        if styled && (laid || !layout) {
            return;
        }
        let late = services.layout_time >= LAYOUT_BUDGET && v.styles.is_some() && v.layout.is_some();
        if late || too_deep(dom.document) {
            return;
        }
        let t = Instant::now();
        if !styled {
            refresh_sheets(&mut services, &v.cx, dom.document);
            v.style_all(dom.document, &services.sheets);
            v.style_version = version;
        }
        if layout {
            v.lay_out(dom.document);
            v.layout_version = version;
            services.layouts += 1;
        }
        v.computed = true;
        services.layout_time += t.elapsed();
    }

    fn rect(&self, doc: &Document, node: NodeId) -> Option<[f64; 4]> {
        let v = self.view.borrow();
        let r = v.layout.as_ref()?.node_rect(node)?;
        let (x, y) = if v.is_fixed(doc, node) { (0.0, 0.0) } else { v.scroll };
        Some([r.x - x, r.y - y, r.width, r.height].map(f64::from))
    }
}

/// Collects the style sheets again if the document has others now, or if one
/// has arrived. Returns whether they changed.
pub(crate) fn refresh_sheets(services: &mut Services, cx: &StyleContext<'static>, doc: &Document) -> bool {
    // An arrival counts as a change, so the number of texts is part of it.
    let here = services.css.values().filter(|c| c.is_some()).count() as u64;
    let signature = sheet_signature(doc) ^ here.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if signature == services.signature {
        return false;
    }
    services.sheets = sheets_from_cache(doc, cx, &services.css);
    services.signature = signature;
    true
}

impl JsHost for LiveHost {
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        self.shell.fetch(request)
    }

    // Security decisions of live pages are those of the shell host, so a
    // page that stays open is checked exactly like one rendered once.
    fn fetch_with(&mut self, request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        self.shell.fetch_with(request, options)
    }

    fn response_info(&mut self, id: u32) -> Option<ResponseInfo> {
        self.shell.response_info(id)
    }

    fn has_content_policy(&mut self) -> bool {
        self.shell.has_content_policy()
    }

    fn meta_changed(&mut self, document: &Document) {
        self.shell.meta_changed(document)
    }

    fn allows(&mut self, check: &ContentCheck) -> bool {
        self.shell.allows(check)
    }

    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        self.shell.element_nonce(node, nonce)
    }

    fn document_cookie(&mut self, url: &str) -> Option<String> {
        self.shell.document_cookie(url)
    }

    fn set_document_cookie(&mut self, url: &str, cookie: &str) {
        self.shell.set_document_cookie(url, cookie)
    }

    fn mutes_errors(&mut self, url: &str) -> bool {
        self.shell.mutes_errors(url)
    }

    fn module_integrity(&mut self, url: &str, integrity: &str) {
        self.shell.module_integrity(url, integrity)
    }

    fn log(&mut self, level: LogLevel, message: &str) {
        {
            let mut v = self.view.borrow_mut();
            if let Some(text) = message.strip_prefix(v.secret.as_str()) {
                return v.message(text);
            }
            if v.console.len() < MAX_CONSOLE {
                let text = message.chars().take(2000).collect();
                v.console.push((level, text));
            }
        }
        self.shell.log(level, message);
    }

    fn uncaught(&mut self, error: &JsError) {
        {
            let mut v = self.view.borrow_mut();
            if v.console.len() < MAX_CONSOLE {
                v.console.push((LogLevel::Error, error.to_string().chars().take(2000).collect()));
            }
        }
        self.shell.uncaught(error);
    }

    fn layout_rect(&mut self, dom: &DomView, node: NodeId) -> Option<[f64; 4]> {
        {
            let mut v = self.view.borrow_mut();
            if std::mem::take(&mut v.probing) {
                v.probed = Some(dom.version);
                return None;
            }
            if let Some(m) = v.messages.last_mut().filter(|m| m.missing > 0) {
                m.missing -= 1;
                m.nodes.push(node);
                return None;
            }
        }
        self.update(dom, true);
        self.rect(dom.document, node)
    }

    fn computed_style(&mut self, dom: &DomView, node: NodeId, property: &str) -> Option<String> {
        let sized = matches!(property, "width" | "height");
        self.update(dom, sized);
        let border_box = if sized {
            self.rect(dom.document, node).map(|r| (r[2] as f32, r[3] as f32))
        } else {
            None
        };
        let v = self.view.borrow();
        computed_value(v.styles.as_ref()?.get(node)?, property, border_box)
    }

    fn match_media(&mut self, query: &str) -> bool {
        MediaQueryList::parse(query).matches(&self.view.borrow().cx)
    }

    fn image_size(&mut self, node: NodeId) -> Option<(u32, u32)> {
        let v = self.view.borrow();
        let image = v.images.at(v.images.by_node.get(&node)?)?;
        Some((image.width, image.height))
    }

    fn now(&mut self) -> f64 {
        self.shell.now()
    }
}
