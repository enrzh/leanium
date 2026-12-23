//! An empty document (`about:blank`) that script of the page around it fills.
//! It has no session of its own at first, but script can measure what is in it.
//! Once there is something, it gets one: see [`Frames::adopt`](super::Frames::adopt).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use lean_dom::{Document, NodeId};
use lean_js::{
    CanvasFont, CanvasTextMetrics, ChosenFile, ClipArea, ContentCheck, DomView, ElementLayout, FrameInit, FrameOrigin, InputFile, JsHost, LogLevel,
    NavigationRequest, ScrollBehavior, ScrollBox, ScrollIntoView,
};
use lean_style::StyleContext;

use super::relay::Relay;
use super::windows::Desk;
use super::Whom;
use crate::script_host::{Services, ShellHost};
use crate::security::PageSecurity;

/// Pixels of its pictures; nobody loads any.
const DECODED: usize = 1 << 20;

/// What the document takes from the one around it.
pub(crate) struct Origin {
    pub page: crate::security::ScriptContext,
    pub cx: StyleContext<'static>,
    pub clock: crate::clock::Clock,
    pub budget: std::time::Duration,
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

/// Forms with the buttons that submit them.
pub(crate) type Forms = Vec<(NodeId, Option<NodeId>)>;

/// What script has put into file controls.
pub(crate) type Files = BTreeMap<NodeId, Vec<InputFile>>;

/// What an empty document leaves to its session.
pub(super) struct Legacy {
    /// Its policies, with those that script has written into it.
    pub page: Arc<PageSecurity>,
    /// The forms that script has submitted.
    pub forms: Forms,
    pub files: Files,
}

impl Blank {
    fn shell(&mut self) -> Option<&mut ShellHost> {
        if let Some(Origin { page, cx, clock, budget }) = self.origin.take() {
            let services = Rc::new(RefCell::new(Services::new(page, DECODED)));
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
    let legacy = page.as_ref().map(|page| Rc::new(RefCell::new(Legacy { page: page.clone(), forms: Forms::new(), files: Files::new() })));
    let host: Box<dyn JsHost> = Box::new(Blank { origin, shell: None, desk: desk.clone(), me, legacy: legacy.clone() });
    let host = Rc::new(RefCell::new(host));
    if let Some(legacy) = legacy {
        desk.borrow_mut().note_blank(me, &host, legacy);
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

    fn chosen_files(&mut self, _: &DomView, input: NodeId) -> Option<Vec<ChosenFile>> {
        let by_script = self.legacy.as_ref().is_some_and(|l| l.borrow().files.contains_key(&input));
        (!by_script).then(Vec::new)
    }

    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        let Some(legacy) = &self.legacy else { return false };
        self.desk.borrow().lent.read(legacy.borrow().page.origin(), id, start, into)
    }

    fn files_set(&mut self, _: &DomView, input: NodeId, files: Vec<InputFile>) {
        if let Some(legacy) = &self.legacy {
            legacy.borrow_mut().files.insert(input, files);
        }
    }

    fn submit_form(&mut self, _: &DomView, form: NodeId, submitter: Option<NodeId>) -> bool {
        let Some(legacy) = &self.legacy else { return true };
        let forms = &mut legacy.borrow_mut().forms;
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

    fn observes_layout(&mut self) -> bool {
        self.shell().is_some_and(|s| s.observes_layout())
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

    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        self.shell()?.measure_text(text, font)
    }
}
