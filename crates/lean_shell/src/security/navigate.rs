//! Fetching the document itself.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{
    AddressPolicy, AddressSpace, CacheMode, CancelHandle, Client, CookieContext, EarlyHints, NetError, Priority, RedirectMode,
    Request, RequestCookies, Response, MAX_REDIRECTS,
};
use lean_style::Url;

use super::csp::Policy;
use super::frame::Embedding;
use super::origin::{Origin, ReferrerPolicy};

/// Most hosts connected to before the document is here.
const MAX_EARLY_HOSTS: usize = 4;

/// The page whose link or script starts a load.
#[derive(Clone, Debug, PartialEq)]
pub struct Initiator {
    /// Its URL.
    pub url: Url,
    /// Its referrer policy.
    pub referrer_policy: ReferrerPolicy,
    /// Where it came from. It leads to no address on a more private network.
    pub space: AddressSpace,
    /// The page sends a form.
    pub form: Option<FormRules>,
}

/// The rules of a page for where its forms go.
#[derive(Clone, Debug, PartialEq)]
pub struct FormRules {
    pub(super) origin: Origin,
    pub(super) policies: Vec<Policy>,
}

impl Initiator {
    /// For loading `url` again because the user wants to: as if typed, but
    /// still on no more private a network than the page in `space` that led
    /// there.
    pub fn again(url: Url, space: AddressSpace) -> Initiator {
        Initiator { url, referrer_policy: ReferrerPolicy::NoReferrer, space, form: None }
    }
}

/// A part of a document from the network.
pub(crate) enum Piece<'a> {
    /// The response without its body, and where it came from.
    Head(Response, Option<AddressSpace>),
    /// The next bytes of the body.
    Data(&'a [u8]),
}

/// Fetches a document. Without an initiator the user asked for it: all cookies
/// go along and no referrer. From another site only `SameSite=Lax` and `None`
/// cookies do, and a web page cannot open files or `data:` documents. `post`
/// is the body of a form: it takes only `SameSite=None` cookies to other sites.
/// The rules of the initiator for addresses and forms hold for redirects too, and
/// so do those for a document in a `frame`.
///
/// The document goes to `sink` while it arrives: first its head, then the
/// pieces of its body. `false` from there ends the request.
pub(crate) fn fetch_document(
    client: &Arc<Client>,
    url: &Url,
    initiator: Option<&Initiator>,
    frame: Option<&Embedding>,
    mut post: Option<&[u8]>,
    (timeout, max_bytes, cache_mode): (Duration, usize, CacheMode),
    cancel: &CancelHandle,
    sink: &mut dyn FnMut(Piece) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let from = initiator.map(|i| (Origin::of(&i.url), i));
    let web = |u: &Url| matches!(u.scheme(), "http" | "https");
    if frame.is_none() && initiator.is_some_and(|i| web(&i.url) || i.url.scheme() == "data") && !web(url) && url.as_str() != "about:blank" {
        return Err(format!("a web page may not open {}: URLs", url.scheme()));
    }
    let mut policy = initiator.map(|i| i.referrer_policy).unwrap_or_default();
    let mut current = url.clone();
    let mut cross_site = false;
    let mut tainted_origin = false;
    for hop in 0..=MAX_REDIRECTS {
        if let Some(rules) = initiator.and_then(|i| i.form.as_ref()) {
            if !rules.policies.iter().all(|p| p.allows_form_action(&current, &rules.origin, hop > 0)) {
                return Err("the content security policy of the page forbids sending the form there (form-action)".into());
            }
        }
        if let Some(frame) = frame {
            frame.admit(&mut current, hop > 0)?;
        }
        cross_site |= from.as_ref().is_some_and(|(origin, _)| !origin.same_site(&Origin::of(&current)));
        let mut request = Request::get(current.as_str());
        request.timeout = Some(deadline.saturating_duration_since(Instant::now()));
        request.max_response_bytes = Some(max_bytes);
        request.cache_mode = cache_mode;
        request.priority = Priority::Document;
        request.cancel = Some(cancel.clone());
        if web(&current) {
            request.early_hints = Some(connect_early(client, &current));
        }
        request.redirects = RedirectMode::Manual;
        request.addresses = initiator.map_or(AddressPolicy::Any, |i| AddressPolicy::AtLeast(i.space));
        // Its own top-level site. The copy fetched for a link on another site
        // may be without `SameSite=Strict` cookies.
        let from_where = if cross_site { "cross-site" } else { "same-site" };
        request.cache_partition = Some(format!("{}|document|{from_where}", Origin::of(&current).site()));
        request.cookies = RequestCookies::Send(match (cross_site, post) {
            (false, _) => CookieContext::SameSite,
            (true, None) => CookieContext::CrossSiteNavigation,
            (true, Some(_)) => CookieContext::CrossSiteSubresource,
        });
        if let Some(frame) = frame.filter(|_| web(&current)) {
            frame.prepare(&mut request, &current, initiator.map(|i| i.space));
        }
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
        let leads_on = std::cell::Cell::new(false);
        let sink = std::cell::RefCell::new(&mut *sink);
        let unwanted = std::cell::RefCell::new(None);
        let on_head = |head: &Response, space: Option<AddressSpace>| {
            if let Some(frame) = frame.filter(|_| web(&current)) {
                frame.keep_cookies(&current, head);
            }
            leads_on.set(redirect_target(head.status, head.header("location"), &current).is_some());
            if leads_on.get() {
                return true;
            }
            if let Some(Err(why)) = frame.map(|f| f.accepts(&current, head)) {
                unwanted.replace(Some(why));
                return false;
            }
            let mut head = head.clone();
            if let Ok(mut last) = Url::parse(&head.final_url) {
                last.set_fragment(current.fragment());
                head.final_url = last.into();
            }
            (sink.borrow_mut())(Piece::Head(head, space))
        };
        let on_data = |data: &[u8]| leads_on.get() || (sink.borrow_mut())(Piece::Data(data));
        let result = client.fetch_streaming(&request, on_head, on_data);
        if let Some(why) = unwanted.take() {
            return Err(why);
        }
        let response = result.map_err(|e| e.to_string())?.response;
        let Some(next) = redirect_target(response.status, response.header("location"), &current) else {
            return Ok(());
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

/// Connects to the hosts that the server names while it prepares the document.
/// The files themselves wait for the document, as its policies are not known.
/// Neither is the address it comes from, so only public ones are contacted.
fn connect_early(client: &Arc<Client>, page: &Url) -> EarlyHints {
    let (client, page) = (Arc::downgrade(client), page.clone());
    EarlyHints(Arc::new(move |fields| {
        let Some(client) = client.upgrade() else { return };
        let site = Origin::of(&page).site();
        for to in announced(fields, &page) {
            client.preconnect_for(to.as_str(), Some(&site), AddressPolicy::AtLeast(AddressSpace::Public));
        }
    }))
}

/// The other hosts that `Link` fields announce something from.
fn announced(fields: &[(String, String)], page: &Url) -> Vec<Url> {
    let mut hosts: Vec<Url> = Vec::new();
    for (_, value) in fields.iter().filter(|(name, _)| name.eq_ignore_ascii_case("link")) {
        for link in value.split('<').skip(1) {
            let Some((target, params)) = link.split_once('>') else { continue };
            let params = params.to_ascii_lowercase();
            let useful = params.split(';').filter_map(|p| p.split_once('=')).any(|(k, v)| {
                let v = v.trim_matches([' ', '"', ',']);
                k.trim() == "rel" && v.split(' ').any(|r| matches!(r, "preconnect" | "preload" | "modulepreload"))
            });
            let Some(url) = page.join(target.trim()).ok().filter(|_| useful) else { continue };
            let new = url.origin() != page.origin() && hosts.iter().all(|h| h.origin() != url.origin());
            if new && url.scheme() == "https" && hosts.len() < MAX_EARLY_HOSTS {
                hosts.push(url);
            }
        }
    }
    hosts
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_hints_name_hosts() {
        let page = Url::parse("https://example.com/a/").unwrap();
        let fields = [
            ("link".to_owned(), "<https://cdn.example.net/a.css>; rel=preload; as=style, </b.css>; rel=preload".to_owned()),
            ("link".to_owned(), "<https://fonts.example.net>; crossorigin; rel=\"dns-prefetch preconnect\"".to_owned()),
            ("link".to_owned(), "<https://cdn.example.net>; rel=preconnect, <https://x.example>; rel=next, <nonsense".to_owned()),
            ("link".to_owned(), "<http://plain.example>; rel=preconnect, >; rel=preload <>".to_owned()),
            ("x-link".to_owned(), "<https://y.example>; rel=preconnect".to_owned()),
        ];
        let hosts: Vec<String> = announced(&fields, &page).iter().map(|u| u.host_str().unwrap_or("").to_owned()).collect();
        assert_eq!(hosts, ["cdn.example.net", "fonts.example.net"]);
        let many: String = (0..50).map(|i| format!("<https://h{i}.example>; rel=preconnect,")).collect();
        assert_eq!(announced(&[("Link".into(), many)], &page).len(), MAX_EARLY_HOSTS);
    }
}
