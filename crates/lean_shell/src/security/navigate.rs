//! Fetching the document itself.

use std::time::{Duration, Instant};

use lean_net::{AddressPolicy, AddressSpace, Client, CookieContext, Fetched, NetError, RedirectMode, Request, RequestCookies, MAX_REDIRECTS};
use lean_style::Url;

use super::csp::Policy;
use super::origin::{Origin, ReferrerPolicy};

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

/// Fetches a document. Without an initiator the user asked for it: all cookies
/// go along and no referrer. From another site only `SameSite=Lax` and `None`
/// cookies do, and a web page cannot open files or `data:` documents. `post`
/// is the body of a form: it takes only `SameSite=None` cookies to other sites.
/// The rules of the initiator for addresses and forms hold for redirects too.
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
    for hop in 0..=MAX_REDIRECTS {
        if let Some(rules) = initiator.and_then(|i| i.form.as_ref()) {
            if !rules.policies.iter().all(|p| p.allows_form_action(&current, &rules.origin, hop > 0)) {
                return Err("the content security policy of the page forbids sending the form there (form-action)".into());
            }
        }
        cross_site |= from.as_ref().is_some_and(|(origin, _)| !origin.same_site(&Origin::of(&current)));
        let mut request = Request::get(current.as_str());
        request.timeout = Some(deadline.saturating_duration_since(Instant::now()));
        request.max_response_bytes = Some(max_bytes);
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
            check_markup(&response.body, response.charset.as_deref())?;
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

/// Refuses a document that would keep the HTML parser busy without end or make
/// it use up the memory, since nothing can stop the parser. The limits are those
/// for the markup of scripts.
fn check_markup(body: &[u8], charset: Option<&str>) -> Result<(), String> {
    use encoding_rs::{Encoding, ISO_2022_JP, UTF_16BE, UTF_16LE};
    // As `lean_dom` chooses it. In nearly all other encodings markup looks like
    // ASCII; UTF-16 cannot be declared in the document itself.
    let label = || charset.and_then(|l| Encoding::for_label(l.as_bytes()));
    let encoding = Encoding::for_bom(body).map(|found| found.0).or_else(label);
    let text = match encoding.filter(|e| *e == UTF_16LE || *e == UTF_16BE) {
        Some(utf16) => utf16.decode(body).0,
        None => String::from_utf8_lossy(body),
    };
    let most = lean_js::JsLimits::default().nodes_per_task;
    let fits = |text: &str| lean_js::estimate_markup(text, most).is_some();
    // The one where ASCII can be something else. It may be declared anywhere, so
    // the document has to pass both ways.
    if fits(&text) && (!body.contains(&0x1b) || fits(&ISO_2022_JP.decode_without_bom_handling(body).0)) {
        return Ok(());
    }
    Err("the document is too large or too deeply nested to be shown".into())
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
    use super::check_markup;

    #[test]
    fn documents_the_parser_cannot_take() {
        let open: String = (0..5000).map(|i| format!("<b id={i}>")).collect();
        let bomb = format!("<!doctype html><p>{open}</p>{}", "<p>x</p>".repeat(20_000));
        let wide: Vec<u8> = bomb.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(check_markup(bomb.as_bytes(), None).is_err());
        assert!(check_markup(bomb.as_bytes(), Some("windows-1252")).is_err());
        assert!(check_markup(&wide, Some("utf-16")).is_err());
        assert!(check_markup(&[&[0xff, 0xfe], &wide[..]].concat(), Some("utf-8")).is_err());
        assert!(check_markup("<div>".repeat(200_000).as_bytes(), None).is_err());
        assert!(check_markup("<p>x".repeat(1_100_000).as_bytes(), None).is_err());
        // In ISO-2022-JP the first tag is no tag, and hides nothing.
        let hidden = format!("\x1b$B<i c='\x1b(B{bomb}'>");
        assert!(check_markup(hidden.as_bytes(), Some("iso-2022-jp")).is_err());
        assert!(check_markup(hidden.as_bytes(), None).is_err());
        let large = "<li><a href=/x title='a > b'>one</a> two\n".repeat(100_000);
        assert!(check_markup(large.as_bytes(), None).is_ok());
        assert!(check_markup(b"", Some("nonsense")).is_ok());
    }
}
