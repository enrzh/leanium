//! `PageLoader`: document, style sheets, styles and images of one page.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Instant;

use lean_dom::{parse_html_with, ParseOptions};
use lean_net::{Client, ClientConfig, MemoryCookieJar};
use lean_style::{compute_styles_with, StyleContext, StyleMap, Url};

use crate::css::{document_base, load_sheets, sheet_signature, CssCache};
use crate::images::load_images;
use crate::options::{Budget, LoadOptions, Viewport};
use crate::page::{
    LoadCounts, LoadedImages, LoadedPage, PageError, ResourceError, ResourceKind, Timings,
};
use crate::scripts::{plan, run_scripts, start_fetches, ScriptInput, ScriptOutcome};
use crate::security::{fetch_document, PageSecurity, ScriptContext};
use crate::urls::parse_input_url;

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

    /// The network client.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Loads a page: `http(s):`, `file:` or `data:` URL, or a file path.
    ///
    /// Stages: fetch the document, parse it (the HTTP charset is the encoding
    /// hint), fetch style sheets in parallel waves, run the scripts (see
    /// `scripts.rs`; their files travel with the sheets), compute styles for the
    /// load viewport (kept for the first [`style`] call), then fetch images
    /// in parallel. Failures of sub-resources land in [`LoadedPage::errors`];
    /// only a failing document is an `Err`.
    pub fn load(&self, input: &str, opts: &LoadOptions) -> Result<LoadedPage, PageError> {
        let started = Instant::now();
        let url = parse_input_url(input).map_err(PageError::InvalidUrl)?;
        let budget = Arc::new(Budget::new(opts, started));
        let mut errors: Vec<ResourceError> = Vec::new();
        let mut timings = Timings::default();

        // Document.
        let fetched = fetch_document(
            &self.client,
            &url,
            opts.initiator.as_ref(),
            None,
            opts.overall_deadline,
            opts.max_document_bytes,
        )
        .map_err(|message| PageError::Fetch {
            url: url.to_string(),
            message,
        })?;
        let resp = fetched.response;
        timings.fetch_document = started.elapsed();
        let network = matches!(url.scheme(), "http" | "https");
        budget.record_document(resp.body.len(), network);
        let status = resp.status;
        if status >= 400 {
            errors.push(ResourceError {
                url: url.to_string(),
                kind: ResourceKind::Document,
                message: format!("HTTP {status}"),
            });
        }
        let final_url = lean_style::Url::parse(&resp.final_url).unwrap_or_else(|_| url.clone());
        let mut security = PageSecurity::new(&final_url, &resp.headers, fetched.address_space);
        let scripting = opts.scripts.enabled && security.allows_scripts();

        // Parse.
        let t = Instant::now();
        let mut document = parse_html_with(
            &resp.body,
            &ParseOptions {
                encoding_hint: resp.charset.as_deref(),
                scripting,
            },
        );
        drop(resp);
        security.add_meta(&document);
        security.sanitize(&mut document);
        let mut security = Arc::new(security);
        timings.parse = t.elapsed();
        let mut base_url = document_base(&document, &final_url);

        // Style sheets.
        let vp = opts.viewport;
        let cx = context(&final_url, vp);
        let plan = scripting
            .then(|| plan(&document, &base_url, &security))
            .flatten();
        let fetcher = plan
            .as_ref()
            .map(|p| start_fetches(p, &self.client, &security, &budget, opts));
        budget.keep_early(crate::warm::start(&self.client, &security, &document, (&final_url, &base_url), &cx, opts, &budget));
        let t = Instant::now();
        let mut cache = CssCache::new();
        let mut css = load_sheets(
            &self.client,
            &security,
            &document,
            &base_url,
            &cx,
            opts,
            &budget,
            &mut errors,
            &mut cache,
            plan.is_some(),
        );
        timings.fetch_css = t.elapsed();

        // Scripts.
        let mut scripts = None;
        let mut fonts = None;
        timings.to_load = started.elapsed();
        if let (Some(plan), Some(fetcher)) = (plan, fetcher) {
            let t = Instant::now();
            let input = ScriptInput {
                plan,
                page_url: &final_url,
                page: ScriptContext { security: security.clone(), cookies: self.cookies.clone() },
                cx: &cx,
                opts,
                fetcher,
                sheets: css.sheets,
                css: std::mem::take(&mut cache),
            };
            let result = run_scripts(document, input, &mut errors);
            let mut outcome = result.unwrap_or_else(|failed| {
                let (message, document) = *failed;
                errors.push(ResourceError {
                    url: final_url.to_string(),
                    kind: ResourceKind::Script,
                    message: format!("scripts did not run: {message}"),
                });
                ScriptOutcome::without_scripts(document)
            });
            document = outcome.document;
            css.sheets = outcome.sheets;
            // Scripts can add policies, but not take any away.
            security = outcome.security.unwrap_or(security);
            base_url = document_base(&document, &final_url);
            if base_url != final_url && !security.allows_base(&base_url) {
                base_url = final_url.clone();
            }
            if outcome.signature != Some(sheet_signature(&document)) {
                cache = outcome.css;
                css = load_sheets(
                    &self.client,
                    &security,
                    &document,
                    &base_url,
                    &cx,
                    opts,
                    &budget,
                    &mut errors,
                    &mut cache,
                    false,
                );
            }
            // SEAM: incremental restyling. `outcome.mutations` lists what the
            // scripts changed. The styles below are computed from scratch, as
            // none exist yet; once they are computed before the scripts (to
            // start image requests early), pass both to `lean_style` here.
            drop(outcome.mutations);
            outcome.report.restyles = 1;
            scripts = Some(outcome.report);
            fonts = outcome.fonts;
            let loaded = outcome.loaded.map(|at| at - started);
            timings.to_load = loaded.unwrap_or_else(|| started.elapsed());
            timings.scripts = t.elapsed();
        }
        if scripting {
            clear_noscript(&mut document);
        }

        // Styles, needed here to find `background-image` URLs.
        let t = Instant::now();
        let styles = compute_styles_with(&document, &cx, &css.sheets);
        timings.style = t.elapsed();

        // Images.
        let t = Instant::now();
        let images: LoadedImages = load_images(
            &self.client,
            &security,
            &document,
            &styles,
            &base_url,
            &cx,
            opts,
            &budget,
            &mut fonts,
            &mut errors,
        );
        timings.fetch_images = t.elapsed();
        timings.to_first_paint_ready = started.elapsed();

        let counts = LoadCounts {
            bytes_downloaded: budget.downloaded(),
            resources_requested: budget.requested(),
            stylesheets: css.sheets.sheets().count(),
            rules: css.sheets.sheets().map(|s| s.rule_count()).sum(),
            css_late_fetches: css.late_fetches,
            images: images.len(),
        };
        Ok(LoadedPage {
            url: final_url,
            status,
            document,
            base_url,
            sheets: css.sheets,
            images,
            timings,
            counts,
            errors,
            scripts,
            security: Arc::unwrap_or_clone(security),
            styles: RefCell::new(Some((vp, styles))),
            fonts: RefCell::new(fonts),
        })
    }
}

/// Empties `<noscript>`. With scripting on, its content is one piece of text
/// that must not show.
pub(crate) fn clear_noscript(doc: &mut lean_dom::Document) {
    let all: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.tag(n) == Some(lean_dom::atoms::NOSCRIPT) && doc.is_html_element(n))
        .collect();
    for node in all {
        while let Some(child) = doc.first_child(node) {
            if doc.remove(child).is_err() {
                break;
            }
        }
    }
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
    compute_styles_with(&page.document, &context(&page.url, viewport), &page.sheets)
}

/// What styles depend on besides the document and its sheets.
pub(crate) fn context(url: &Url, viewport: Viewport) -> StyleContext<'static> {
    let mut cx = StyleContext::new(viewport.width, viewport.height).with_base_url(url.as_str());
    cx.device_pixel_ratio = viewport.device_pixel_ratio;
    cx
}
