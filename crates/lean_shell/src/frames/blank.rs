//! An empty document (`about:blank`) that script of the page around it fills.
//! It has no session of its own at first, but script can measure what is in it.
//! Once there is something, it gets one: see [`Frames::adopt`](super::Frames::adopt).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use lean_dom::{Document, NodeId};
use lean_js::{
    CanvasCommand, CanvasFont, CanvasId, CanvasTextMetrics, GlAnswer, GlAttributes, GlData, ChosenFile, ClipArea, ContentCheck, DomChange, DomView, ElementLayout, FrameInit, FrameOrigin, ImageRequest, ImageState, InputFile, JsHost, LogLevel,
    NavigationRequest, ScrollBehavior, ScrollBox, ScrollIntoView, TrustedTypes,
};
use lean_style::StyleContext;

use super::relay::Relay;
use super::windows::Desk;
use super::Whom;
use crate::canvas::SharedCanvases;
use crate::script_host::{Services, ShellHost};
use crate::security::PageSecurity;
use crate::session::files::Chosen;

/// What the document takes from the one around it.
pub(crate) struct Origin {
    pub page: crate::security::ScriptContext,
    pub cx: StyleContext<'static>,
    pub clock: crate::clock::Clock,
    pub budget: std::time::Duration,
    /// Bytes of decoded pictures.
    pub decoded: usize,
}

/// The host. What leads it elsewhere is for the document around it. Styles and layout are made when script first asks for them.
pub(crate) struct Blank {
    origin: Option<Origin>,
    shell: Option<ShellHost>,
    desk: Rc<RefCell<Desk>>,
    me: Whom,
    /// What the session gets that will follow. `None` without an origin.
    legacy: Option<Rc<RefCell<Legacy>>>,
}

/// What script has done in a document that its session does.
#[derive(Default)]
pub(crate) struct Left {
    /// The forms that were submitted, with the buttons for it.
    pub forms: Vec<(NodeId, Option<NodeId>)>,
    /// What is in file controls.
    pub files: Chosen,
    /// The version of the document that the forms are about.
    seen: u64,
}

impl Left {
    /// Drops what is about nodes that are gone, as others get their names.
    pub fn tidy(&mut self, view: &DomView) {
        self.files.tidy(view);
        let seen = std::mem::replace(&mut self.seen, view.version);
        if self.forms.is_empty() {
            return;
        }
        let gone: Vec<NodeId> = match view.changes_since(seen) {
            Some(changes) => changes.filter_map(|c| if let DomChange::Freed { node } = c { Some(*node) } else { None }).collect(),
            None => self.forms.iter().flat_map(|f| [Some(f.0), f.1]).flatten().filter(|n| !view.document.is_alive(*n)).collect(),
        };
        self.forms.retain(|(form, by)| !gone.contains(form) && !by.is_some_and(|b| gone.contains(&b)));
    }
}

/// What an empty document leaves to its session.
pub(super) struct Legacy {
    /// Its policies, with those that script has written into it.
    pub page: Arc<PageSecurity>,
    pub left: Left,
    /// What script has drawn on, if it has.
    pub canvases: Option<SharedCanvases>,
}

impl Blank {
    fn shell(&mut self) -> Option<&mut ShellHost> {
        if let Some(Origin { page, cx, clock, budget, decoded }) = self.origin.take() {
            let services = Rc::new(RefCell::new(Services::new(page, decoded)));
            self.shell = Some(ShellHost::new(services, clock, cx, false, budget));
        }
        self.shell.as_mut()
    }
}

/// The document, under the policies of the page around it and the sandbox of
/// its element. Without `origin`, nothing in it can be measured and no script
/// runs.
pub(crate) fn blank(origin: Option<Origin>, desk: Rc<RefCell<Desk>>, me: Whom) -> FrameInit {
    let viewport = origin.as_ref().map(|o| (o.cx.viewport.0 as u32, o.cx.viewport.1 as u32));
    let page = origin.as_ref().map(|o| o.page.security.clone());
    let legacy = page.as_ref().map(|page| Rc::new(RefCell::new(Legacy { page: page.clone(), left: Left::default(), canvases: None })));
    let host: Box<dyn JsHost> = Box::new(Blank { origin, shell: None, desk: desk.clone(), me, legacy: legacy.clone() });
    let host = Rc::new(RefCell::new(host));
    if let Some(legacy) = legacy {
        desk.borrow_mut().note_blank(me, &host, &legacy);
    }
    let host = Relay(host);
    let document = lean_dom::parse_html(b"", None);
    let init = FrameInit { viewport, ..FrameInit::new(Box::new(host), document, "about:blank") };
    let Some(page) = page else { return init };
    let origin = if page.origin().is_opaque() { FrameOrigin::Opaque } else { FrameOrigin::Parent };
    FrameInit { origin, sandbox: page.sandbox(), ..init }
}

impl JsHost for Blank {
    fn log(&mut self, _: LogLevel, _: &str) {}

    fn navigate(&mut self, request: &NavigationRequest) -> bool {
        let desk = &mut *self.desk.borrow_mut();
        let lead = desk.judge(self.me, request);
        lead.into_iter().for_each(|l| desk.post(l));
        true
    }

    fn chosen_files(&mut self, view: &DomView, input: NodeId) -> Option<Vec<ChosenFile>> {
        let Some(legacy) = &self.legacy else { return Some(Vec::new()) };
        let left = &mut legacy.borrow_mut().left;
        left.tidy(view);
        left.files.told(input)
    }

    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        let Some(legacy) = &self.legacy else { return false };
        self.desk.borrow().lent.read(legacy.borrow().page.origin(), id, start, into)
    }

    fn files_set(&mut self, view: &DomView, input: NodeId, files: Vec<InputFile>) {
        if let Some(legacy) = &self.legacy {
            let Legacy { page, left, .. } = &mut *legacy.borrow_mut();
            left.tidy(view);
            left.files.set(&mut self.desk.borrow_mut().lent, page.origin(), input, files);
        }
    }

    fn submit_form(&mut self, view: &DomView, form: NodeId, submitter: Option<NodeId>) -> bool {
        let Some(legacy) = &self.legacy else { return true };
        let left = &mut legacy.borrow_mut().left;
        left.tidy(view);
        let forms = &mut left.forms;
        // Only the last one of a task counts anyway.
        if forms.len() < 10 {
            forms.push((form, submitter));
        }
        true
    }

    fn styles_shadow_trees(&mut self) -> bool {
        self.origin.is_some() || self.shell.is_some()
    }

    fn has_content_policy(&mut self) -> bool {
        self.shell().is_none_or(|s| s.has_content_policy())
    }

    fn allows(&mut self, check: &ContentCheck) -> bool {
        self.shell().is_some_and(|s| s.allows(check))
    }

    fn trusted_types(&mut self) -> TrustedTypes {
        self.shell().map_or(TrustedTypes::Required, |s| s.trusted_types())
    }

    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool {
        self.shell().is_some_and(|s| s.allows_trusted_policy(name, again))
    }

    fn trusted_types_violated(&mut self, sink: &str, text: &str) {
        if let Some(shell) = self.shell() {
            shell.trusted_types_violated(sink, text);
        }
    }

    fn worker_trusted_types(&mut self, worker: u32, url: &str) -> Option<TrustedTypes> {
        Some(self.shell().and_then(|s| s.worker_trusted_types(worker, url)).unwrap_or(TrustedTypes::Required))
    }

    fn worker_types_violated(&mut self, worker: u32, sink: &str, text: &str) {
        if let Some(shell) = self.shell() {
            shell.worker_types_violated(worker, sink, text);
        }
    }

    fn worker_allows_policy(&mut self, worker: u32, name: &str, again: bool) -> bool {
        self.shell().is_some_and(|s| s.worker_allows_policy(worker, name, again))
    }

    fn allows_fullscreen(&mut self) -> bool {
        self.shell().is_some_and(|s| s.allows_fullscreen())
    }

    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        if let Some(shell) = self.shell() {
            shell.element_nonce(node, nonce);
        }
    }

    fn meta_changed(&mut self, document: &Document) {
        if let Some(shell) = self.shell() {
            shell.meta_changed(document);
            let page = shell.services.borrow().page.security.clone();
            if let Some(legacy) = &self.legacy {
                legacy.borrow_mut().page = page;
            }
        }
    }

    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.shell()?.layout_rect(view, node)
    }

    fn flat_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.shell()?.flat_rect(view, node)
    }

    fn is_skipped(&mut self, view: &DomView, node: NodeId) -> bool {
        self.shell().is_some_and(|s| s.is_skipped(view, node))
    }

    /// The session that adopts the document looks at all that are in it, and
    /// tells them. A document with an element in it is adopted.
    fn load_image(&mut self, view: &DomView, request: ImageRequest) -> bool {
        self.legacy.is_some() && crate::shadow::is_connected(view.document, request.element)
    }

    fn image_state(&mut self, view: &DomView, node: NodeId) -> Option<ImageState> {
        let doc = view.document;
        let asks = doc.attr(node, lean_dom::atoms::SRC).is_some() || doc.attr(node, lean_dom::atoms::SRCSET).is_some();
        (asks && self.legacy.is_some() && crate::shadow::is_connected(doc, node)).then_some(ImageState::Loading)
    }

    fn observes_layout(&mut self) -> bool {
        self.shell().is_some_and(|s| s.observes_layout())
    }

    fn highlights(&mut self, any: bool) {
        if let Some(shell) = self.shell() {
            shell.highlights(any);
        }
    }

    fn zoom(&mut self, view: &DomView, node: NodeId) -> f64 {
        self.shell().map_or(1.0, |s| s.zoom(view, node))
    }

    fn element_layout(&mut self, view: &DomView, node: NodeId) -> Option<ElementLayout> {
        self.shell()?.element_layout(view, node)
    }

    fn clipping_ancestor(&mut self, view: &DomView, node: NodeId) -> Option<NodeId> {
        self.shell()?.clipping_ancestor(view, node)
    }

    fn clip_area(&mut self, view: &DomView, node: NodeId) -> Option<ClipArea> {
        self.shell()?.clip_area(view, node)
    }

    fn scroll_frame(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.shell()?.scroll_frame(view, node)
    }

    fn scroll_box(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.shell()?.scroll_box(view, node)
    }

    fn scroll_to(&mut self, view: &DomView, node: Option<NodeId>, to: [f64; 2], behavior: ScrollBehavior) {
        if let Some(shell) = self.shell() {
            shell.scroll_to(view, node, to, behavior);
        }
    }

    fn scroll_into_view(&mut self, view: &DomView, node: NodeId, how: ScrollIntoView) {
        if let Some(shell) = self.shell() {
            shell.scroll_into_view(view, node, how);
        }
    }

    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        self.shell()?.computed_style(view, node, property)
    }

    fn match_media(&mut self, query: &str) -> bool {
        self.shell().is_some_and(|s| s.match_media(query))
    }

    // ----- canvases, which the session takes over as they are -----

    fn draws_canvas(&mut self) -> bool {
        self.legacy.is_some()
    }

    fn canvas_open(&mut self, id: CanvasId, node: Option<NodeId>, width: u32, height: u32) -> bool {
        let Some(shell) = self.shell() else { return false };
        let opened = shell.canvas_open(id, node, width, height);
        let canvases = shell.services.borrow().canvases.clone();
        if let Some(legacy) = &self.legacy {
            legacy.borrow_mut().canvases = Some(canvases);
        }
        opened
    }

    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        if let Some(shell) = &mut self.shell {
            shell.canvas_draw(id, commands);
        }
    }

    fn canvas_close(&mut self, id: CanvasId) {
        if let Some(shell) = &mut self.shell {
            shell.canvas_close(id);
        }
    }

    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        self.shell.as_mut()?.canvas_read(id, area)
    }

    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]) {
        if let Some(shell) = &mut self.shell {
            shell.canvas_write(id, area, pixels);
        }
    }

    fn canvas_encode(&mut self, id: CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)> {
        self.shell.as_mut()?.canvas_encode(id, kind, quality)
    }

    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        self.shell.as_mut()?.canvas_decode(id, file, max_pixels)
    }

    fn worker_canvases(&mut self) -> Option<lean_js::WorkerCanvases> {
        self.shell.as_mut()?.worker_canvases()
    }

    fn draws_webgl(&mut self) -> bool {
        self.legacy.is_some() && lean_gpu::available()
    }

    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]> {
        self.shell.as_mut()?.webgl_open(id, width, height, attributes)
    }

    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        match &mut self.shell {
            Some(shell) => shell.webgl(id, call, numbers, data),
            None => GlAnswer::None,
        }
    }

    fn webgl_show(&mut self, id: CanvasId) -> bool {
        self.shell.as_mut().is_some_and(|s| s.webgl_show(id))
    }

    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        self.shell()?.measure_text(text, font)
    }
}
