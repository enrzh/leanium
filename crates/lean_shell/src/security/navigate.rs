//! Fetching the document itself.

use std::time::{Duration, Instant};

use lean_net::{Client, CookieContext, Fetched, NetError, RedirectMode, Request, RequestCookies, MAX_REDIRECTS};
use lean_style::Url;

use super::origin::{Origin, ReferrerPolicy};

/// The page whose link or script starts a load.
#[derive(Clone, Debug, PartialEq)]
pub struct Initiator {
    /// Its URL.
    pub url: Url,
    /// Its referrer policy.
    pub referrer_policy: ReferrerPolicy,
}

/// Fetches a document. Without an initiator the user asked for it: all cookies
/// go along and no referrer. From another site only `SameSite=Lax` and `None`
/// cookies do, and a web page cannot open files or `data:` documents. `post`
/// is the body of a form: it takes only `SameSite=None` cookies to other sites.
pub(crate) fn fetch_document(
    client: &Client,
    url: &Url,
    initiator: Option<&Initiator>,
    mut post: Option<&[u8]>,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Fetched, String> {
    let deadline = Instant::now() + timeout;
    let from = initiator.map(|i| (Origin::of(&i.url), i));
    let web = |u: &Url| matches!(u.scheme(), "http" | "https");
    if initiator.is_some_and(|i| web(&i.url) || i.url.scheme() == "data") && !web(url) && url.as_str() != "about:blank" {
        return Err(format!("a web page may not open {}: URLs", url.scheme()));
    }
    let mut policy = initiator.map(|i| i.referrer_policy).unwrap_or_default();
    let mut current = url.clone();
    let mut cross_site = false;
    let mut tainted_origin = false;
    for _ in 0..=MAX_REDIRECTS {
        cross_site |= from.as_ref().is_some_and(|(origin, _)| !origin.same_site(&Origin::of(&current)));
        let mut request = Request::get(current.as_str());
        request.timeout = Some(deadline.saturating_duration_since(Instant::now()));
        request.max_response_bytes = Some(max_bytes);
        request.redirects = RedirectMode::Manual;
        request.cookies = RequestCookies::Send(match (cross_site, post) {
            (false, _) => CookieContext::SameSite,
            (true, None) => CookieContext::CrossSiteNavigation,
            (true, Some(_)) => CookieContext::CrossSiteSubresource,
        });
        let referer = from.as_ref().and_then(|(_, i)| policy.referer(&i.url, &current));
        if let Some(body) = post {
            request.method = "POST".into();
            request.headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
            request.body = body.to_vec();
            if let Some((origin, _)) = &from {
                // Told to nobody who may not have the referrer either.
                let hide = tainted_origin || referer.is_none();
                request.headers.push(("Origin".into(), if hide { "null".into() } else { origin.to_string() }));
            }
        }
        if let Some(referer) = referer {
            request.headers.push(("Referer".into(), referer));
        }
        let mut fetched = client.fetch_detailed(&request).map_err(|e| e.to_string())?;
        let response = &mut fetched.response;
        let Some(next) = redirect_target(response.status, response.header("location"), &current) else {
            if let Ok(mut last) = Url::parse(&response.final_url) {
                last.set_fragment(current.fragment());
                response.final_url = last.into();
            }
            return Ok(fetched);
        };
        let next = next?;
        if !web(&next) {
            return Err(NetError::UnsupportedScheme(next.scheme().to_owned()).to_string());
        }
        if matches!(response.status, 301..=303) {
            post = None;
        }
        let here = Origin::of(&current);
        tainted_origin |= !here.is_origin_of(&next) && from.as_ref().is_some_and(|(origin, _)| here != *origin);
        policy = response.header("referrer-policy").and_then(ReferrerPolicy::parse).unwrap_or(policy);
        current = next;
    }
    Err(NetError::TooManyRedirects.to_string())
}

/// Where a response redirects to, with the fragment carried over. `None` if it does not.
pub(super) fn redirect_target(status: u16, location: Option<&str>, current: &Url) -> Option<Result<Url, String>> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let target = current.join(location?.trim()).map(|mut next| {
        if next.fragment().is_none() {
            next.set_fragment(current.fragment());
        }
        next
    });
    Some(target.map_err(|e| format!("invalid redirect target: {e}")))
}
