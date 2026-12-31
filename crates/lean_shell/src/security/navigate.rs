//! Fetching the document itself.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{
    AddressPolicy, AddressSpace, CacheMode, CancelHandle, Client, CookieContext, IdleTimeout, NetError, Priority, RedirectMode,
    Request, Response, MAX_REDIRECTS,
};
use lean_style::Url;

use crate::blocker::Seen;
use crate::session::FormBody;

use super::ahead::Ahead;
use super::csp::Policy;
use super::frame::Embedding;
use super::made::{origin_at, MadePage};
use super::origin::{Origin, ReferrerPolicy};

/// A document that is silent for longer than this has ended.
const MAX_SILENCE: Duration = Duration::from_secs(60);

/// The page whose link or script starts a load.
#[derive(Clone, Debug, PartialEq)]
pub struct Initiator {
    /// Its URL.
    pub url: Url,
    /// Its origin, which is not that of the URL in a sandbox.
    pub origin: Origin,
    /// Its referrer policy.
    pub referrer_policy: ReferrerPolicy,
    /// Where it came from. It leads to no address on a more private network.
    pub space: AddressSpace,
    /// The page sends a form.
    pub form: Option<FormRules>,
    /// What the documents of the tab are confined by.
    pub sandbox: Confinement,
    /// Whether what it leads to may be saved as a file: not out of a sandbox
    /// without `allow-downloads`.
    pub may_save: bool,
    /// It has not led to this URL: a document of another origin that was there
    /// has written it, with `pushState` for instance. The page around that
    /// does not hear of it.
    pub rewritten: bool,
    /// In the process of a page: the number by which the browser knows that
    /// document.
    pub document: Option<u32>,
    /// What it has made itself, if that is where it leads to: a `blob:` address
    /// stands for something only as long as somebody has it.
    pub made: Option<MadePage>,
}

/// The sandbox of a tab that a sandboxed document has opened without
/// `allow-popups-to-escape-sandbox`. It holds for all that is shown there because
/// a page has led to it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Confinement(pub(super) Vec<Policy>);

impl Confinement {
    /// Whether there is one.
    pub fn is_some(&self) -> bool {
        !self.0.is_empty()
    }

    /// As text for another process: the words of each sandbox.
    pub(crate) fn words(&self) -> Vec<String> {
        self.0.iter().filter_map(Policy::sandbox_words).collect()
    }

    /// The other way around.
    pub(crate) fn from_words(all: &[String]) -> Confinement {
        Confinement(all.iter().map(|words| Policy::of_sandbox(words)).collect())
    }

    /// What it consists of.
    pub(super) fn policies(&self) -> &[Policy] {
        &self.0
    }

    /// Whether it takes something away.
    pub(crate) fn sandboxes(&self, allowance: &str) -> bool {
        self.0.iter().any(|p| p.sandboxes(allowance))
    }
}

/// The rules of a page for where its forms go.
#[derive(Clone, Debug, PartialEq)]
pub struct FormRules {
    pub(super) origin: Origin,
    pub(super) policies: Vec<Policy>,
}

impl Initiator {
    /// Keep a link's restrictions across profiles. An opaque URL cannot
    /// become a referrer even if a redirect changes the referrer policy.
    pub fn private_link(&self) -> Option<Initiator> {
        Some(Initiator {
            sandbox: self.sandbox.clone(),
            may_save: self.may_save,
            ..Initiator::again(Url::parse("data:,").ok()?, self.space)
        })
    }

    /// For loading `url` again because the user wants to: as if typed, but
    /// still on no more private a network than the page in `space` that led
    /// there.
    pub fn again(url: Url, space: AddressSpace) -> Initiator {
        Initiator { url, origin: Origin::opaque(), referrer_policy: ReferrerPolicy::NoReferrer, space, form: None, sandbox: Confinement::default(), may_save: true, rewritten: false, document: None, made: None }
    }
}

#[test]
fn private_links_keep_the_popup_sandbox() {
    let mut by = Initiator::again(Url::parse("https://a.test/").unwrap(), AddressSpace::Public);
    by.sandbox = Confinement::from_words(&["allow-popups".into()]);
    by.may_save = false;
    let private = by.private_link().unwrap();
    assert!(private.sandbox.sandboxes("allow-scripts"));
    assert!(!private.may_save);
    assert!(ReferrerPolicy::UnsafeUrl
        .referer(&private.url, &by.url)
        .is_none());
}

/// A part of a document from the network.
pub(crate) enum Piece<'a> {
    /// The response without its body.
    Head {
        response: Response,
        /// Where it came from.
        space: Option<AddressSpace>,
        /// The size of its body, if the server has told it.
        total: Option<u64>,
        /// What it answers.
        request: Request,
    },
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
/// pieces of its body. `false` from there ends the request. It has to see to it
/// that a page has an end, as a file may be of any size. `saves` says that no page
/// is wanted; `served`, that service workers may answer. `page` is the number of the page that the
/// document is to be, for those who look at requests; zero if it is none.
pub(crate) fn fetch_document(
    client: &Arc<Client>,
    url: &Url,
    initiator: Option<&Initiator>,
    frame: Option<&Embedding>,
    mut post: Option<&FormBody>,
    (timeout, cache_mode): (Duration, CacheMode),
    saves: bool,
    activated: bool,
    cancel: &CancelHandle,
    ahead: &Ahead,
    served: bool,
    page: u64,
    sink: &mut dyn FnMut(Piece) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let from = initiator.map(|i| (origin_at(&i.url), i));
    let web = |u: &Url| matches!(u.scheme(), "http" | "https");
    if frame.is_none() && initiator.is_some_and(|i| web(&i.url) || matches!(i.url.scheme(), "data" | "blob")) && !web(url) && url.as_str() != "about:blank" && !(saves && url.scheme() == "data") {
        return Err(format!("a web page may not open {}: URLs", url.scheme()));
    }
    // Where others lead the frame is not for the page around it to know.
    let quiet = frame.filter(|f| !initiator.is_some_and(|i| !i.rewritten && f.is_led_by(&i.origin))).map(Embedding::silent);
    let frame = quiet.as_ref().or(frame);
    let mut policy = initiator.map(|i| i.referrer_policy).unwrap_or_default();
    // A GET that starts without a referrer has no source for a redirect
    // policy to recover. Keep the initiator for cookies and origin checks.
    let referrer_source = from.as_ref().filter(|_| post.is_some() || policy != ReferrerPolicy::NoReferrer);
    let mut current = url.clone();
    let mut site = super::metadata::Site::SameOrigin;
    let mut cross_site = false;
    let mut tainted_origin = false;
    let mut before: Option<Origin> = None;
    let method = if post.is_some() { "POST" } else { "GET" };
    let mut seen: Option<Seen> = None;
    for hop in 0..=MAX_REDIRECTS {
        // All that follows is about where the request really goes. In a frame, the
        // page around it has a say before that.
        match frame {
            Some(frame) => frame.admit(client.profile(), &mut current, (hop > 0).then_some(url))?,
            None => current = client.profile().hsts_upgrade(&current).unwrap_or(current),
        }
        // Include hops answered by a service worker, too. The URL used for
        // cookies or referrers need not have the initiator's actual origin.
        if let Some(by) = initiator {
            site.visit(&by.origin, &current);
        }
        if let Some(here) = before.take() {
            tainted_origin |= !here.is_origin_of(&current) && from.as_ref().is_some_and(|(origin, _)| here != *origin);
        }
        if let Some(rules) = initiator.and_then(|i| i.form.as_ref()) {
            if !rules.policies.iter().all(|p| p.allows_form_action(&current, &rules.origin, hop > 0)) {
                return Err("the content security policy of the page forbids sending the form there (form-action)".into());
            }
        }
        cross_site |= from.as_ref().is_some_and(|(origin, _)| !origin.same_site(&Origin::of(&current)));
        // Dropped before the end it says that nothing came.
        let seen = seen.get_or_insert_with(|| match frame {
            Some(frame) => frame.begin_request(client.profile(), &current, method),
            None => Seen::begin_page(client.profile(), page, &current, method),
        });
        // Decide before interception. Returning to the worker's own site
        // does not reset the cookie context of the navigation.
        let cookies = match (cross_site, frame.is_some()) {
            (false, _) => CookieContext::SameSite,
            (true, false) => CookieContext::CrossSiteNavigation,
            (true, true) => CookieContext::CrossSiteSubresource,
        };
        let metadata = site.navigation(initiator.is_some(), frame.is_some(), activated, cookies);
        if served && post.is_none() && !saves && cache_mode != CacheMode::Reload {
            let until = deadline;
            if let Some(answer) = crate::service::ask_document(client, &current, frame, initiator, metadata, cancel, until) {
                let (mut reply, space) = answer?;
                if let Some(next) = redirect_target(reply.head.status, reply.head.header("location"), &current) {
                    // The next one passes the checks above, and may have a worker too.
                    let (next, now) = lead_on(&reply.head, next, policy)?;
                    seen.leads(&next, reply.head.status);
                    before = Some(Origin::of(&current));
                    (current, policy) = (next, now);
                    continue;
                }
                if let Some(frame) = frame.filter(|f| !f.is_lent(client, &current)) {
                    frame.accepts(&current, &reply.head)?;
                }
                seen.ends(reply.head.status);
                let request = Request::get(current.as_str());
                let head = Piece::Head { response: reply.head, space: Some(space), total: None, request };
                let mut wanted = sink(head);
                while wanted {
                    let Some(piece) = reply.body.next() else { break };
                    wanted = sink(Piece::Data(&piece?));
                }
                return Ok(());
            }
        }
        let mut request = Request::get(current.as_str());
        request.timeout = Some(deadline.saturating_duration_since(Instant::now()));
        request.max_response_bytes = Some(usize::MAX);
        request.idle_timeout = IdleTimeout::After(timeout.min(MAX_SILENCE));
        request.cache_mode = cache_mode;
        request.priority = Priority::Document;
        request.cancel = Some(cancel.clone());
        if web(&current) {
            if !saves {
                metadata.apply(&mut request, &current);
            }
            // What a frame may use of its site is known with the document.
            request.early_hints = Some(ahead.listen(client, &current, frame.is_none().then_some(cache_mode)));
        }
        request.redirects = RedirectMode::Manual;
        request.login = seen.login();
        request.addresses = initiator.map_or(AddressPolicy::Any, |i| AddressPolicy::AtLeast(i.space));
        // Its own top-level site. The copy fetched for a link on another site
        // may be without `SameSite=Strict` cookies.
        let from_where = if cross_site { "cross-site" } else { "same-site" };
        request.cache_partition = Some(format!("{}|document|{from_where}", Origin::of(&current).site()));
        metadata.apply_cookies(&mut request);
        if let Some(frame) = frame.filter(|_| web(&current)) {
            frame.prepare(&mut request, &current, initiator.map(|i| i.space));
        }
        let referer = referrer_source.and_then(|(_, i)| policy.referer(&i.url, &current));
        ahead.refer(referer.as_deref());
        if let Some(body) = post {
            request.method = "POST".into();
            request.headers.push(("Content-Type".into(), body.kind.clone()));
            if body.files.is_empty() {
                request.body = body.bytes.clone();
            } else {
                request.body_stream = Some(body.upload()?);
                // As long as it takes; silence still ends it.
                request.timeout = None;
            }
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
        let watched = std::cell::RefCell::new(&mut *seen);
        let on_head = |head: &Response, space: Option<AddressSpace>, total: Option<u64>| {
            leads_on.set(redirect_target(head.status, head.header("location"), &current).is_some());
            if leads_on.get() {
                return true;
            }
            // The client may have learned a moment ago that the host wants https.
            let answered = Url::parse(&head.final_url).unwrap_or_else(|_| current.clone());
            if let Some(Err(why)) = frame.filter(|f| !f.is_lent(client, &answered)).map(|f| f.accepts(&answered, head)) {
                unwanted.replace(Some(why));
                return false;
            }
            watched.borrow_mut().ends(head.status);
            let mut head = head.clone();
            if let Ok(mut last) = Url::parse(&head.final_url) {
                last.set_fragment(current.fragment());
                head.final_url = last.into();
            }
            // For going on with a file: for the URL and the rules of this answer.
            let mut again = Request { cancel: None, early_hints: None, login: None, timeout: None, ..request.clone() };
            // A resumed download is a separate request, without navigation activation.
            again.headers.retain(|(name, _)| !name.starts_with("Sec-Fetch-"));
            (sink.borrow_mut())(Piece::Head { response: head, space, total, request: again })
        };
        let on_data = |data: &[u8]| leads_on.get() || (sink.borrow_mut())(Piece::Data(data));
        let result = client.fetch_streaming_sized(&request, on_head, on_data);
        if let Some(why) = unwanted.take() {
            return Err(why);
        }
        let response = result.map_err(|e| e.to_string())?.response;
        let Some(next) = redirect_target(response.status, response.header("location"), &current) else {
            return Ok(());
        };
        let (next, now) = lead_on(&response, next, policy)?;
        seen.leads(&next, response.status);
        if matches!(response.status, 301..=303) {
            post = None;
        }
        before = Some(Origin::of(&current));
        (current, policy) = (next, now);
    }
    Err(NetError::TooManyRedirects.to_string())
}

/// Where a document is looked for after a redirect, and what is said there of
/// where it was asked for.
fn lead_on(response: &Response, next: Result<Url, String>, policy: ReferrerPolicy) -> Result<(Url, ReferrerPolicy), String> {
    let next = next?;
    if !matches!(next.scheme(), "http" | "https") {
        return Err(NetError::UnsupportedScheme(next.scheme().to_owned()).to_string());
    }
    if next.host_str().is_some_and(|h| h.ends_with(".extension.invalid")) {
        // Pages of extensions are not for sites to open.
        return Err("the site leads to a page of an extension".into());
    }
    Ok((next, response.header("referrer-policy").and_then(ReferrerPolicy::parse).unwrap_or(policy)))
}

/// Where a response redirects to, with the fragment carried over. `None` if it does not.
pub(super) fn redirect_target(status: u16, location: Option<&str>, current: &Url) -> Option<Result<Url, String>> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let target = current.join(location?).map(|mut next| {
        if next.fragment().is_none() {
            next.set_fragment(current.fragment());
        }
        next
    });
    Some(target.map_err(|e| format!("invalid redirect target: {e}")))
}
