//! `PageLoader`: document, style sheets, styles and images of one page.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig, MemoryCookieJar};
use lean_style::{compute_styles_with, StyleChange, StyleContext, StyleMap, Url};

use crate::arrive::{Ask, Incoming};
use crate::codestore::{PageCode, SiteCode};
use crate::css::load_sheets;
use crate::engine::Js;
use crate::frames::{end_guests, step_guests, Launch};
use crate::images::load_images;
use crate::options::{Budget, LoadOptions, Until, Viewport};
use crate::page::{
    LoadCounts, LoadedImages, LoadedPage, PageError, ResourceError, ResourceKind, Timings,
};
use crate::script_host::{too_deep, Services};
use crate::scripts::loading::{Advance, Loading, Start};
use crate::scripts::run_scripts;
use crate::security::{Ahead, PageSecurity, ScriptContext};
use crate::session::SessionOptions;
use crate::shadow::Sheets;
use crate::urls::parse_input_url;

/// A captured page waits for its frames this long after everything else.
const FRAME_PATIENCE: Duration = Duration::from_secs(4);

/// Loads pages. Sub-resources are fetched on a bounded pool of threads.
pub struct PageLoader {
    client: Arc<Client>,
    /// The client's cookies, for `document.cookie`.
    cookies: Option<Arc<MemoryCookieJar>>,
}

impl Default for PageLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl PageLoader {
    /// A loader with its own client. The client's response cache is off:
    /// the loader fetches each URL once per page, and cached copies would
    /// only duplicate the bytes the image store holds. Cookies are kept in
    /// memory for as long as the loader lives.
    pub fn new() -> Self {
        let cookies = Arc::new(MemoryCookieJar::new());
        Self::with_config(ClientConfig {
            cache_budget_bytes: 0,
            cookie_jar: Some(cookies.clone()),
            ..ClientConfig::default()
        })
        .with_script_cookies(cookies)
    }

    /// A loader with its own client built from `config`.
    pub fn with_config(config: ClientConfig) -> Self {
        Self::with_client(Arc::new(Client::new(config)))
    }

    /// A loader that shares a client (and so its connections and cache).
    pub fn with_client(client: Arc<Client>) -> Self {
        PageLoader { client, cookies: None }
    }

    /// Lets `document.cookie` read and write this jar, which should be the one
    /// the client was configured with. Without it, cookies set by script stay
    /// in the page and are never sent.
    pub fn with_script_cookies(mut self, jar: Arc<MemoryCookieJar>) -> Self {
        self.cookies = Some(jar);
        self
    }

    /// Shows a page as a window does until it has come to rest, or as long as
    /// `until` and `budget` of [`ScriptOptions`](crate::ScriptOptions) say, and
    /// returns a picture of the viewport as a PNG file.
    ///
    /// For test suites: with `leaniumTestInput` (see `session/test_input.js`)
    /// the page can do all that its user could. Never show it a page that is not
    /// a test.
    pub fn drive(&self, url: &str, opts: &LoadOptions) -> Result<Vec<u8>, String> {
        let options = SessionOptions { load: opts.clone(), script_cookies: self.cookies.clone(), ..SessionOptions::default() };
        crate::session::drive(&self.client, url, options)
    }

    /// The network client.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Loads a page: `http(s):`, `file:` or `data:` URL, or a file path.
    ///
    /// Stages: fetch the document and parse it as it arrives, sending for style
    /// sheets, scripts and the first images on the way and running scripts
    /// where they stand (see `scripts.rs`); compute styles for the
    /// load viewport (kept for the first [`style`] call), then fetch images
    /// in parallel. Failures of sub-resources land in [`LoadedPage::errors`];
    /// only a failing document is an `Err`.
    pub fn load(&self, input: &str, opts: &LoadOptions) -> Result<LoadedPage, PageError> {
        let started = Instant::now();
        let url = parse_input_url(input).map_err(PageError::InvalidUrl)?;
        let budget = Arc::new(Budget::new(opts, started));
        let mut errors: Vec<ResourceError> = Vec::new();
        let mut timings = Timings::default();

        // The document. It is parsed as it arrives.
        let failed = |message| PageError::Fetch { url: url.to_string(), message };
        let ahead = Ahead::default();
        let ask = Ask {
            url: &url,
            initiator: opts.initiator.as_ref(),
            frame: None,
            cancel: lean_net::CancelHandle::new(),
            post: None,
            saves: false,
            timeout: opts.overall_deadline,
            max_bytes: opts.max_document_bytes,
            cache_mode: opts.cache_mode,
            ahead: ahead.clone(),
            served: false,
            page: 0,
        };
        let (head, mut incoming) = Incoming::open(&self.client, ask).map_err(failed)?;
        if head.is_file {
            return Err(failed(format!("{} is saved as a file, not shown", head.response.mime)));
        }
        let (head, space) = (head.response, head.space);
        incoming.check(head.charset.as_deref()).map_err(failed)?;
        let status = head.status;
        if status >= 400 {
            errors.push(ResourceError {
                url: url.to_string(),
                kind: ResourceKind::Document,
                message: format!("HTTP {status}"),
            });
        }
        let final_url = lean_style::Url::parse(&head.final_url).unwrap_or_else(|_| url.clone());
        let security = PageSecurity::new(&final_url, &head.headers, space);
        security.set_cache_mode(opts.cache_mode_of_parts());
        security.set_ahead(ahead);
        let scripting = opts.scripts.enabled && security.allows_scripts();
        let page = ScriptContext { security: Arc::new(security), cookies: self.cookies.clone() };
        let vp = opts.viewport;
        let cx = context(&final_url, vp);
        let mut services = Services::new(page, opts.image_decoded_budget);
        services.profile = Some(self.client.profile().clone());
        services.code = SiteCode::open(self.client.profile(), services.page.security.origin()).map(PageCode::Own);
        services.frames.launch = Some(Launch {
            client: self.client.clone(),
            options: SessionOptions {
                load: LoadOptions { initiator: None, ..opts.clone() },
                script_cookies: self.cookies.clone(),
                ..SessionOptions::default()
            },
        });
        let services = Rc::new(RefCell::new(services));
        let shared = Rc::new(opts.clone());
        let start = Start {
            client: &self.client,
            budget: &budget,
            opts: shared.clone(),
            page_url: Rc::new(final_url.clone()),
            cx: &cx,
            services: &services,
        };
        services.borrow_mut().canvas_fonts.waits = true;
        if let Until::Console(text) = &opts.scripts.until {
            let services = &mut *services.borrow_mut();
            services.last_words = Some(text.clone());
            // Test suites take it that their fonts are installed.
            services.asks_for_fonts = true;
        }
        let (mut loading, mut document) = Loading::new(start, incoming, head.charset, false);
        let patience = Duration::from_millis(50);
        let engine = loop {
            match loading.advance(&mut document, None, patience) {
                Advance::Engine => break true,
                Advance::Done => break false,
                Advance::Moved | Advance::Waiting => {}
            }
        };

        // Scripts, taking turns with the parser.
        let mut outcome = None;
        let mut left = Some(loading);
        if engine {
            let t = Instant::now();
            let result = left.take().map(|l| run_scripts(document, l, Rc::new(final_url.clone()), &cx, shared, services.clone()));
            match result {
                Some(Ok(mut done)) => {
                    document = std::mem::take(&mut done.document);
                    (timings.scripts, outcome) = (t.elapsed(), Some(done));
                }
                Some(Err(failed)) => {
                    let failed = *failed;
                    (document, left) = (failed.document, failed.loading);
                    errors.push(ResourceError {
                        url: final_url.to_string(),
                        kind: ResourceKind::Script,
                        message: format!("scripts did not run: {}", failed.message),
                    });
                }
                None => document = lean_dom::Document::new(),
            }
        }
        let t = Instant::now();
        if let Some(l) = &mut left {
            while !l.is_parsed() {
                l.advance(&mut document, None, patience);
            }
            while l.is_busy() {
                if !l.receive() {
                    l.wake.wait(patience);
                }
            }
        }
        let times = left.map(|l| (l.arrived, l.parse_time)).or(outcome.as_ref().and_then(|o| o.timings));
        if let Some((arrived, parse)) = times {
            timings.fetch_document = arrived.map(|a| a - started).unwrap_or_default();
            timings.parse = parse;
        }
        let failure = services.borrow_mut().failure.take();
        if let Some(message) = failure {
            end_guests(&services, true);
            return Err(failed(message));
        }
        let mut cache = {
            let services = &mut *services.borrow_mut();
            errors.append(&mut services.errors);
            std::mem::take(&mut services.css)
        };

        // What the page is now. Scripts can add policies, but not take any away.
        let security = services.borrow().page.security.clone();
        let base_url = security.base(&document);
        let mut late_fetches = 0;
        let (styled, laid) = outcome.as_mut().map_or((None, None), |done| (done.styles.take(), done.layout.take()));
        let adopted = outcome.as_mut().map(|done| std::mem::take(&mut done.adopted)).unwrap_or_default();
        let undefined = outcome.as_mut().map(|done| std::mem::take(&mut done.undefined));
        document.update_slots();
        let (sheets, scoped) = match &mut outcome {
            Some(done) if done.fresh => (std::mem::take(&mut done.sheets), std::mem::take(&mut done.scoped)),
            _ => {
                let client = &self.client;
                let css =
                    load_sheets(client, &security, &document, &base_url, &cx, opts, &budget, &mut errors, &mut cache, &adopted);
                late_fetches = css.late_fetches;
                (css.sheets, css.scoped)
            }
        };
        drop(cache);
        timings.fetch_css = t.elapsed();
        timings.to_load = started.elapsed();
        let guests = outcome.as_mut().and_then(|done| done.guests.take());
        let mut fonts = None;
        let (mut scroll, mut scrolls) = ((0.0, 0.0), HashMap::new());
        let scripts = outcome.map(|mut done| {
            drop(done.mutations);
            done.report.restyles = usize::from(styled.is_none());
            fonts = done.fonts;
            (scroll, scrolls) = (done.scroll, done.scrolls);
            if let Some(at) = done.loaded {
                timings.to_load = at - started;
            }
            done.report
        });
        let changes = if scripting { clear_noscript(&mut document) } else { Vec::new() };

        // Styles, needed here to find `background-image` URLs.
        let t = Instant::now();
        let defined = |n| undefined.as_ref().is_some_and(|u| !u.contains(&n));
        let all = Sheets { document: &sheets, scoped: &scoped, defined: &defined };
        services.borrow_mut().follow_focus(&document);
        let states = std::mem::take(&mut services.borrow_mut().states);
        let dressed = all.dress(&cx, Some(&states));
        let styles = match styled {
            Some(mut styles) => {
                if !changes.is_empty() {
                    styles.restyle(&document, &dressed, &sheets, &changes);
                }
                styles
            }
            None => compute_styles_with(&document, &dressed, &sheets),
        };
        timings.style = t.elapsed();

        // Images.
        let t = Instant::now();
        let (pictures, mut tried) = {
            let services = &mut *services.borrow_mut();
            services.tried.goes_on = false;
            services.tried.urls.extend(services.pictures.failed());
            ((services.canvases.clone(), std::mem::take(&mut services.pictures.by_url)), std::mem::take(&mut services.tried))
        };
        let mut images: LoadedImages = load_images(
            &self.client,
            &security,
            &document,
            &styles,
            laid.as_ref(),
            &base_url,
            &cx,
            opts,
            &budget,
            &mut fonts,
            &mut errors,
            pictures,
            &mut tried,
        );
        let missing = |key: &&String| tried.urls.contains(*key) && !images.by_url.contains_key(*key);
        let failed: Vec<String> = images.by_node.values().map(|u| &u.0).filter(missing).cloned().collect();
        images.failed.extend(failed);
        drop(laid);
        timings.fetch_images = t.elapsed();
        timings.to_first_paint_ready = started.elapsed();

        let counts = LoadCounts {
            bytes_downloaded: budget.downloaded(),
            resources_requested: budget.requested(),
            stylesheets: sheets.sheets().count(),
            rules: sheets.sheets().map(|s| s.rule_count()).sum(),
            css_late_fetches: late_fetches,
            images: images.len(),
        };
        let page = LoadedPage {
            url: final_url,
            status,
            document,
            base_url,
            sheets,
            scoped,
            undefined,
            images,
            timings,
            counts,
            errors,
            scripts,
            states,
            security: Arc::unwrap_or_clone(security),
            styles: RefCell::new(Some((vp, styles))),
            fonts: RefCell::new(fonts),
            scroll: Cell::new(scroll),
            scrolls,
        };
        show_frames(&services, guests, &page, opts, budget.time_left());
        Ok(page)
    }
}

/// Waits until the frames of a page have come to rest, and ends them. Their
/// pictures stay.
fn show_frames(shared: &RefCell<Services>, guests: Option<Js>, page: &LoadedPage, opts: &LoadOptions, left: Duration) {
    let empty = {
        let services = &mut *shared.borrow_mut();
        if !too_deep(&page.document) {
            services.follow_frames(&page.document);
        }
        services.frames.is_empty()
    };
    if empty {
        return end_guests(shared, true);
    }
    let vp = opts.viewport;
    let mut styles = style(page, vp);
    let mut fonts = page.fonts.take().unwrap_or_default();
    let layout = crate::render::lay_out(page, &mut styles, &mut fonts, vp);
    shared.borrow_mut().place_frames(&layout, &styles, vp.device_pixel_ratio, vp.height * (1.0 + opts.lazy_margin));
    page.fonts.replace(Some(fonts));
    page.styles.replace(Some((vp, styles)));
    let end = Instant::now() + left.min(FRAME_PATIENCE);
    // At rest twice in a row, as an order may be on its way.
    let mut rests = 0;
    while rests < 2 && Instant::now() < end {
        if let Some(js) = &guests {
            step_guests(shared, js, Instant::now());
        }
        let services = &mut *shared.borrow_mut();
        services.receive_frames();
        rests = if services.frames.is_busy() || services.frames.is_loading() { 0 } else { rests + 1 };
        services.frames.take_loads();
        std::thread::sleep(Duration::from_millis(5));
    }
    shared.borrow_mut().receive_frames();
    end_guests(shared, true);
    let frames = std::mem::take(&mut shared.borrow_mut().frames);
    drop(frames);
}

/// Empties `<noscript>`. With scripting on, its content is one piece of text
/// that must not show. Returns what that is for styles; for layout it is
/// nothing.
fn clear_noscript(doc: &mut lean_dom::Document) -> Vec<StyleChange> {
    let mut changes = Vec::new();
    let all: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.tag(n) == Some(lean_dom::atoms::NOSCRIPT) && doc.is_html_element(n))
        .collect();
    for node in all {
        while let Some(child) = doc.first_child(node) {
            let nodes = std::iter::once(child).chain(doc.descendants(child)).collect();
            changes.push(StyleChange::Removed { parent: node, next: doc.next_sibling(child), nodes });
            if doc.remove(child).is_err() {
                break;
            }
        }
    }
    changes
}

/// Computes the styles of a loaded page for `viewport`.
///
/// If the viewport equals the one the page was loaded for, this returns the
/// styles computed during the load (once; later calls recompute). Style
/// sheets with a non-matching `media` were not fetched at load time, so a
/// very different viewport needs a new load.
pub fn style(page: &LoadedPage, viewport: Viewport) -> StyleMap {
    if let Some((vp, map)) = page.styles.borrow_mut().take() {
        if vp == viewport {
            return map;
        }
    }
    let defined = |n| page.is_defined(n);
    let cx = page.sheets_of_trees(&defined).dress(&context(&page.url, viewport), Some(&page.states));
    compute_styles_with(&page.document, &cx, &page.sheets)
}

/// What styles depend on besides the document and its sheets.
pub(crate) fn context(url: &Url, viewport: Viewport) -> StyleContext<'static> {
    let mut cx = StyleContext::new(viewport.width, viewport.height).with_base_url(url.as_str());
    cx.device_pixel_ratio = viewport.device_pixel_ratio;
    cx
}
