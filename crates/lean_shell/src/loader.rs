//! `PageLoader`: document, style sheets, styles and images of one page.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Instant;

use lean_dom::{parse_html_with, ParseOptions};
use lean_net::{Client, ClientConfig, Request};
use lean_style::{compute_styles_with, StyleContext, StyleMap};

use crate::css::{document_base, load_sheets};
use crate::images::load_images;
use crate::options::{Budget, LoadOptions, Viewport};
use crate::page::{LoadCounts, LoadedImages, LoadedPage, PageError, ResourceError, ResourceKind, Timings};
use crate::urls::parse_input_url;

/// Loads pages. Sub-resources are fetched on a bounded pool of threads.
pub struct PageLoader {
    client: Arc<Client>,
}

impl Default for PageLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl PageLoader {
    /// A loader with its own client. The client's response cache is off:
    /// the loader fetches each URL once per page, and cached copies would
    /// only duplicate the bytes the image store holds.
    pub fn new() -> Self {
        Self::with_config(ClientConfig {
            cache_budget_bytes: 0,
            ..ClientConfig::default()
        })
    }

    /// A loader with its own client built from `config`.
    pub fn with_config(config: ClientConfig) -> Self {
        Self::with_client(Arc::new(Client::new(config)))
    }

    /// A loader that shares a client (and so its connections and cache).
    pub fn with_client(client: Arc<Client>) -> Self {
        PageLoader { client }
    }

    /// The network client.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Loads a page: `http(s):`, `file:` or `data:` URL, or a file path.
    ///
    /// Stages: fetch the document, parse it (the HTTP charset is the encoding
    /// hint), fetch style sheets in parallel waves, compute styles for the
    /// load viewport (kept for the first [`style`] call), then fetch images
    /// in parallel. Failures of sub-resources land in [`LoadedPage::errors`];
    /// only a failing document is an `Err`.
    pub fn load(&self, input: &str, opts: &LoadOptions) -> Result<LoadedPage, PageError> {
        let started = Instant::now();
        let url = parse_input_url(input).map_err(PageError::InvalidUrl)?;
        let budget = Budget::new(opts, started);
        let mut errors: Vec<ResourceError> = Vec::new();
        let mut timings = Timings::default();

        // Document.
        let mut req = Request::get(url.as_str());
        req.timeout = Some(opts.overall_deadline);
        req.max_response_bytes = Some(opts.max_document_bytes);
        let resp = self.client.fetch(&req).map_err(|e| PageError::Fetch {
            url: url.to_string(),
            message: e.to_string(),
        })?;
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

        // Parse.
        let t = Instant::now();
        let document = parse_html_with(
            &resp.body,
            &ParseOptions {
                encoding_hint: resp.charset.as_deref(),
                scripting: false,
            },
        );
        drop(resp);
        timings.parse = t.elapsed();
        let base_url = document_base(&document, &final_url);

        // Style sheets.
        let vp = opts.viewport;
        let mut cx = StyleContext::new(vp.width, vp.height).with_base_url(final_url.as_str());
        cx.device_pixel_ratio = vp.device_pixel_ratio;
        let t = Instant::now();
        let css = load_sheets(
            &self.client,
            &document,
            &final_url,
            &base_url,
            &cx,
            opts,
            &budget,
            &mut errors,
        );
        timings.fetch_css = t.elapsed();

        // Styles, needed here to find `background-image` URLs.
        let t = Instant::now();
        let styles = compute_styles_with(&document, &cx, &css.sheets);
        timings.style = t.elapsed();

        // Images.
        let t = Instant::now();
        let images: LoadedImages = load_images(
            &self.client,
            &document,
            &styles,
            &base_url,
            &final_url,
            &cx,
            opts,
            &budget,
            &mut errors,
        );
        timings.fetch_images = t.elapsed();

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
            styles: RefCell::new(Some((vp, styles))),
        })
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
    let mut cx = StyleContext::new(viewport.width, viewport.height).with_base_url(page.url.as_str());
    cx.device_pixel_ratio = viewport.device_pixel_ratio;
    compute_styles_with(&page.document, &cx, &page.sheets)
}
