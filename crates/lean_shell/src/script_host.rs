//! What scripts can ask of the shell: requests, the console, and questions
//! about style and layout.

use std::cell::{Ref, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_dom::{Document, NodeId};
use lean_js::{
    ContentCheck, DomView, FetchOptions, FetchRequest, JsError, JsHost, LogLevel, ResponseInfo,
};
use lean_layout::{LayoutResult, Size};
use lean_paint::FontContext;
use lean_style::{compute_styles_with, MediaQueryList, SheetSet, StyleContext, StyleMap};

use crate::clock::Clock;
use crate::computed::computed_value;
use crate::css::{sheet_signature, sheets_from_cache, CssCache};
use crate::options::Viewport;
use crate::security::{PageSecurity, ScriptContext};

/// Different messages kept for the report.
const MAX_MESSAGES: usize = 200;

/// Lives in both the host and the script driver.
pub(crate) struct Services {
    /// What the document allows. Every host asks here, whether the page is
    /// rendered once or stays open; there is none without it.
    pub page: ScriptContext,
    pub sheets: SheetSet,
    /// [`sheet_signature`] of the document `sheets` was made from.
    pub signature: u64,
    pub css: CssCache,
    /// Requests of `fetch` and `XMLHttpRequest`, to be sent by the driver.
    pub requests: Vec<FetchRequest>,
    pub exceptions: usize,
    /// Uncaught errors by message, with counts.
    pub messages: HashMap<String, usize>,
    /// How often layout ran for a script, and for how long.
    pub layouts: usize,
    pub layout_time: Duration,
    /// What layout for scripts has loaded. The page itself uses it afterwards:
    /// finding the first font of a process takes longer than most layouts.
    pub fonts: Option<FontContext>,
}

impl Services {
    pub fn new(page: ScriptContext, sheets: SheetSet, css: CssCache, doc: &Document) -> Services {
        Services {
            page,
            sheets,
            signature: sheet_signature(doc),
            css,
            requests: Vec::new(),
            exceptions: 0,
            messages: HashMap::new(),
            layouts: 0,
            layout_time: Duration::ZERO,
            fonts: None,
        }
    }

    /// Counts an error. Returns whether it is new.
    pub fn count_error(&mut self, message: &str) -> bool {
        self.exceptions += 1;
        if let Some(n) = self.messages.get_mut(message) {
            *n += 1;
            return false;
        }
        if self.messages.len() < MAX_MESSAGES {
            self.messages.insert(message.chars().take(300).collect(), 1);
        }
        true
    }
}

pub(crate) struct ShellHost {
    pub services: Rc<RefCell<Services>>,
    clock: Clock,
    cx: StyleContext<'static>,
    viewport: Viewport,
    console: bool,
    /// Styles and boxes with the document version they belong to.
    styles: Option<(u64, StyleMap)>,
    layout: Option<(u64, LayoutResult)>,
    /// Layout may take this long in total. After that, scripts get the last
    /// answers, however old: a page that measures in a loop must not hang.
    layout_budget: Duration,
}

impl ShellHost {
    pub fn new(
        services: Rc<RefCell<Services>>,
        clock: Clock,
        cx: StyleContext<'static>,
        viewport: Viewport,
        console: bool,
        layout_budget: Duration,
    ) -> ShellHost {
        ShellHost {
            services,
            clock,
            cx,
            viewport,
            console,
            styles: None,
            layout: None,
            layout_budget,
        }
    }

    fn security(&self) -> Ref<'_, PageSecurity> {
        Ref::map(self.services.borrow(), |s| &*s.page.security)
    }

    fn exhausted(&self) -> bool {
        self.services.borrow().layout_time >= self.layout_budget
    }

    /// Brings the styles up to date with the document, if there is time.
    fn update_styles(&mut self, view: &DomView) {
        let fresh = self.styles.as_ref().is_some_and(|s| s.0 == view.version);
        if fresh || (self.styles.is_some() && self.exhausted()) || too_deep(view.document) {
            return;
        }
        let t = Instant::now();
        let services = &mut *self.services.borrow_mut();
        let signature = sheet_signature(view.document);
        if signature != services.signature {
            services.sheets = sheets_from_cache(view.document, &self.cx, &services.css);
            services.signature = signature;
        }
        // SEAM: incremental styling and layout. `StyleMap::restyle` and
        // `LayoutResult::update` need every change since the last answer, but
        // `DomView` only tells that there were some, and `take_mutations`
        // cannot be called while a script runs. So every version is done from
        // scratch.
        let styles = compute_styles_with(view.document, &self.cx, &services.sheets);
        services.layout_time += t.elapsed();
        self.styles = Some((view.version, styles));
    }

    fn update_layout(&mut self, view: &DomView) {
        let fresh = self.layout.as_ref().is_some_and(|l| l.0 == view.version);
        if fresh || (self.layout.is_some() && self.exhausted()) || too_deep(view.document) {
            return;
        }
        self.update_styles(view);
        let Some((version, styles)) = &self.styles else {
            return;
        };
        if *version != view.version {
            return;
        }
        let t = Instant::now();
        let services = &mut *self.services.borrow_mut();
        let fonts = services.fonts.get_or_insert_with(FontContext::new);
        let size = Size {
            width: self.viewport.width,
            height: self.viewport.height,
        };
        let layout = lean_layout::layout_document(view.document, styles, fonts, &NoImages, size);
        self.layout = Some((view.version, layout));
        services.layouts += 1;
        services.layout_time += t.elapsed();
    }

    fn rect(&self, node: NodeId) -> Option<[f64; 4]> {
        let r = self.layout.as_ref()?.1.node_rect(node)?;
        Some([r.x, r.y, r.width, r.height].map(f64::from))
    }
}

/// Pictures are fetched after scripts, so layout for a script knows only the
/// sizes given in the markup and in style sheets.
struct NoImages;

impl lean_layout::ImageResolver for NoImages {
    fn element_image(&self, _: &Document, _: NodeId) -> Option<lean_layout::ResolvedImage> {
        None
    }
    fn url_image(&self, _: &str) -> Option<lean_layout::ResolvedImage> {
        None
    }
}

/// Script can nest elements deeper than the parser allows; style and layout
/// recurse, so such a document is not measured. (The driver caps the depth
/// before the final layout.)
pub(crate) fn too_deep(doc: &Document) -> bool {
    let limit = match doc.max_depth() {
        0 => return false,
        limit => limit,
    };
    let (mut depth, mut at) = (0usize, doc.root());
    loop {
        if let Some(child) = doc.first_child(at) {
            depth += 1;
            if depth > limit {
                return true;
            }
            at = child;
            continue;
        }
        while doc.next_sibling(at).is_none() {
            match doc.parent(at) {
                Some(p) => at = p,
                None => return false,
            }
            depth = depth.saturating_sub(1);
        }
        match doc.next_sibling(at) {
            Some(next) => at = next,
            None => return false,
        }
    }
}

impl JsHost for ShellHost {
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        self.services.borrow_mut().requests.push(request);
        Ok(())
    }

    fn fetch_with(&mut self, mut request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        self.security().note_options(&mut request, options)?;
        self.fetch(request)
    }

    fn response_info(&mut self, id: u32) -> Option<ResponseInfo> {
        self.security().take_info(id)
    }

    fn has_content_policy(&mut self) -> bool {
        self.security().has_policies()
    }

    fn meta_changed(&mut self, document: &Document) {
        let page = &mut self.services.borrow_mut().page;
        if let Some(new) = page.security.with_meta(document) {
            page.security = Arc::new(new);
        }
    }

    fn allows(&mut self, check: &ContentCheck) -> bool {
        self.security().allows_content(check)
    }

    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        self.security().set_nonce(node, nonce);
    }

    fn document_cookie(&mut self, url: &str) -> Option<String> {
        self.services.borrow().page.cookie(url)
    }

    fn set_document_cookie(&mut self, url: &str, cookie: &str) {
        self.services.borrow().page.set_cookie(url, cookie);
    }

    fn mutes_errors(&mut self, url: &str) -> bool {
        self.security().mutes_errors(url)
    }

    fn module_integrity(&mut self, url: &str, integrity: &str) {
        self.security().set_module_integrity(url, integrity);
    }

    fn log(&mut self, level: LogLevel, message: &str) {
        if self.console {
            let text: String = message.chars().take(2000).collect();
            eprintln!("leanium: console {level:?}: {text}");
        }
    }

    fn uncaught(&mut self, error: &JsError) {
        let new = self.services.borrow_mut().count_error(&error.message);
        if self.console && new {
            eprintln!("leanium: script error: {error}");
            if let Some(stack) = Some(&error.stack).filter(|s| !s.is_empty()) {
                eprintln!("{}", stack.chars().take(1500).collect::<String>());
            }
        }
    }

    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.update_layout(view);
        self.rect(node)
    }

    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        self.update_styles(view);
        let border_box = if matches!(property, "width" | "height") {
            self.update_layout(view);
            self.rect(node).map(|r| (r[2] as f32, r[3] as f32))
        } else {
            None
        };
        let (_, styles) = self.styles.as_ref()?;
        computed_value(styles.get(node)?, property, border_box)
    }

    fn match_media(&mut self, query: &str) -> bool {
        MediaQueryList::parse(query).matches(&self.cx)
    }

    fn now(&mut self) -> f64 {
        self.clock.now().as_secs_f64() * 1000.0
    }

    fn unix_time_origin(&mut self) -> Option<f64> {
        self.clock.unix_origin()
    }
}
