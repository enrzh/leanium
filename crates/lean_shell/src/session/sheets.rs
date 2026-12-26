//! Style sheets that a live page needs only in another window: those with a
//! `media` that did not match while it was loaded.

use std::time::{Duration, Instant};

use lean_dom::QuirksMode;
use lean_style::Url;

use super::PageSession;
use crate::link_sheets::is_open;
use crate::css::{decode_css, first_wave, import_request, imports_of, sheet_response};
use crate::page::{ResourceError, ResourceKind};
use crate::pool::{Fetcher, Job, Wake};
use crate::security::{SubresourceRequest, SubresourceResponse};

/// Threads for them.
const WORKERS: usize = 4;

#[derive(Default)]
pub(super) struct LateSheets {
    fetcher: Option<Fetcher<String, SubresourceResponse>>,
    in_flight: usize,
    /// The window has another size, so there may be others.
    pub check: bool,
}

impl LateSheets {
    pub fn waiting(&self) -> bool {
        self.in_flight > 0
    }
}

impl PageSession<'_> {
    /// Sends for the sheets that apply now and were never asked for.
    pub(super) fn find_sheets(&mut self) {
        // Until then, the parser does it.
        if self.loading.is_some() || !std::mem::take(&mut self.assets.sheets.check) {
            return;
        }
        if !self.services.borrow().depend_on_media() {
            return;
        }
        let requests = {
            let v = self.view.borrow();
            self.engine.doc(|doc| {
                let quirks = doc.quirks_mode() == QuirksMode::Quirks;
                first_wave(&self.security, doc, &self.base, &v.cx, quirks)
            })
        };
        self.want_sheets(requests);
    }

    fn want_sheets(&mut self, requests: Vec<SubresourceRequest>) {
        for request in requests {
            let url = request.url.to_string();
            {
                let css = &mut self.services.borrow_mut().css;
                if css.contains_key(&url) {
                    continue;
                }
                // Not here, until it arrives.
                css.insert(url.clone(), None);
            }
            self.follow_security();
            let (client, security, budget) = (&self.client, &self.security, &self.budget);
            let load = &self.options.load;
            let job = Job { request, max_bytes: load.max_stylesheet_bytes, timeout: load.request_timeout };
            let sheets = &mut self.assets.sheets;
            sheets.in_flight += 1;
            let new = || Fetcher::new(client, security, budget, WORKERS, &Wake::default());
            sheets.fetcher.get_or_insert_with(new).submit(url, job);
            (self.poll, self.poll_at) = (Duration::from_millis(2), Instant::now());
        }
    }

    /// Takes those that have arrived. Returns whether there were any.
    pub(super) fn receive_sheets(&mut self) -> bool {
        let mut any = false;
        while let Some((url, result)) = self.assets.sheets.fetcher.as_ref().and_then(|f| f.next(Duration::ZERO)) {
            any = true;
            self.assets.sheets.in_flight -= 1;
            let quirks = self.engine.doc(|d| d.quirks_mode() == QuirksMode::Quirks);
            let open = is_open(&result);
            let css = decode_css(&url, sheet_response(result, quirks));
            let imports = css.as_ref().ok().map(|css| {
                let base = Url::parse(css.final_url.as_deref().unwrap_or(&url)).ok();
                imports_of(&css.text, base.as_ref(), quirks, &self.view.borrow().cx)
            });
            {
                let services = &mut *self.services.borrow_mut();
                services.arrivals += 1;
                if let Err(message) = &css {
                    services.errors.push(ResourceError {
                        url: url.clone(),
                        kind: ResourceKind::Stylesheet,
                        message: message.clone(),
                    });
                }
                services.put_sheet(url, css.ok(), open);
            }
            self.want_sheets(imports.unwrap_or_default().iter().filter_map(|u| import_request(u)).collect());
        }
        if any {
            self.arrivals = self.services.borrow().arrivals;
            self.pending.sheets = true;
            self.restate();
        }
        if self.assets.sheets.in_flight == 0 {
            self.assets.sheets.fetcher = None;
        }
        any
    }
}
