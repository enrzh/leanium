//! W3C Fetch Metadata. Only the HTTP request gets these fields, after
//! service worker interception and the CORS preflight decision.

use lean_net::{CookieContext, CookiePartition, Request, RequestCookies};
use lean_style::Url;

use super::fetch::{Destination, RequestMode, SubresourceRequest};
use super::origin::{is_trustworthy, Origin};

/// The most distant relationship seen anywhere in the request URL list.
/// A return to the original origin cannot undo a cross-site redirect.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Site {
    SameOrigin,
    SameSite,
    CrossSite,
}

/// Metadata for one navigation hop, including the relationship of earlier
/// hops. A service worker may pass this on but cannot construct it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NavigationMetadata {
    site: Option<&'static str>,
    frame: bool,
    activated: bool,
    // Independent of Sec-Fetch-Site: the cookie rules use their own source.
    cookies: CookieContext,
}

impl NavigationMetadata {
    pub(crate) fn destination(self) -> &'static str {
        if self.frame { "iframe" } else { "document" }
    }

    /// Frame partitioning can further restrict this context at either caller.
    pub(super) fn apply_cookies(self, req: &mut Request) {
        req.cookies = RequestCookies::Send(self.cookies);
        if !self.frame {
            req.cookie_partition = Some(CookiePartition::top_level());
        }
    }

    pub(super) fn apply(self, req: &mut Request, url: &Url) {
        if !is_trustworthy(url) {
            return;
        }
        fields(&mut req.headers, self.site, "navigate", Some(self.destination()));
        if self.activated {
            req.headers.push(("Sec-Fetch-User".into(), "?1".into()));
        }
    }
}

impl Site {
    pub(super) fn visit(&mut self, source: &Origin, url: &Url) {
        if *self == Self::CrossSite {
            return;
        }
        let target = Origin::of(url);
        if source != &target {
            *self = if source.same_site(&target) { Self::SameSite } else { Self::CrossSite };
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::SameOrigin => "same-origin",
            Self::SameSite => "same-site",
            Self::CrossSite => "cross-site",
        }
    }

    pub(super) fn navigation(self, initiated: bool, frame: bool, activated: bool, cookies: CookieContext) -> NavigationMetadata {
        // Only a top-level load with no initiator is a direct navigation.
        let site = match (initiated, frame) {
            (true, _) => Some(self.name()),
            (false, false) => Some("none"),
            (false, true) => None,
        };
        NavigationMetadata { site, frame, activated, cookies }
    }

    pub(super) fn resource(self, req: &mut Request, url: &Url, resource: &SubresourceRequest) {
        if !is_trustworthy(url) {
            return;
        }
        let mode = match resource.mode {
            RequestMode::Cors => "cors",
            RequestMode::NoCors => "no-cors",
            RequestMode::SameOrigin => "same-origin",
        };
        fields(&mut req.headers, Some(self.name()), mode, resource.fetch_destination());
    }
}

/// The WebSocket opening handshake fetches the HTTP(S) equivalent URL.
pub(super) fn socket(headers: &mut Vec<(String, String)>, source: &Origin, http: &Url) {
    if is_trustworthy(http) {
        let mut site = Site::SameOrigin;
        site.visit(source, http);
        fields(headers, Some(site.name()), "websocket", Some("empty"));
    }
}

fn fields(headers: &mut Vec<(String, String)>, site: Option<&str>, mode: &str, destination: Option<&str>) {
    if let Some(site) = site {
        headers.push(("Sec-Fetch-Site".into(), site.into()));
    }
    headers.push(("Sec-Fetch-Mode".into(), mode.into()));
    if let Some(dest) = destination {
        headers.push(("Sec-Fetch-Dest".into(), dest.into()));
    }
}

impl SubresourceRequest {
    /// Fetch distinguishes several destinations that share policy checks.
    /// Leave an ambiguous destination out if the caller did not distinguish it.
    pub(crate) fn fetch_destination(&self) -> Option<&'static str> {
        Some(match self.destination {
            Destination::Script | Destination::Module | Destination::WorkerImport => "script",
            Destination::Style => "style",
            Destination::Image => "image",
            Destination::Font => "font",
            Destination::AudioWorklet => "audioworklet",
            Destination::Connect => self.detail.unwrap_or("empty"),
            Destination::Worker => self.detail.unwrap_or("worker"),
            Destination::Media | Destination::Object => self.detail?,
        })
    }
}
