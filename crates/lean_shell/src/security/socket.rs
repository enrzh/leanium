//! The rules for WebSockets: those for requests of `fetch`, as far as they
//! apply. There is no CORS and no redirect; the server decides by the `Origin`.

use lean_net::{AddressPolicy, CookieContext, Profile, RequestCookies, WsRequest};
use lean_style::Url;

use super::csp::{CspSubject, CspUse};
use super::origin::{is_trustworthy, Origin};
use super::page::{short, PageSecurity};
use crate::blocker::Kind;

impl PageSecurity {
    /// What to ask the network for, for a `new WebSocket()` of the page or of a
    /// worker. `profile` knows which hosts are only to be asked securely. The
    /// error is for the developer.
    pub(crate) fn socket_request(&self, profile: &Profile, url: &str, protocols: Vec<String>) -> Result<WsRequest, String> {
        self.check_socket(profile, url).inspect_err(|why| self.warn(format!("{}: {why}", short(url)))).map(|request| {
            WsRequest { protocols, ..request }
        })
    }

    fn check_socket(&self, profile: &Profile, url: &str) -> Result<WsRequest, String> {
        let mut url = Url::parse(url).map_err(|e| e.to_string())?;
        if !matches!(url.scheme(), "ws" | "wss") {
            return Err("the URL is not one of a WebSocket".into());
        }
        if self.local {
            return Err("scripts of a local file may not use the network".into());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("the URL contains a user name or password".into());
        }
        url.set_fragment(None);
        if url.scheme() == "ws" && !is_trustworthy(&url) {
            if self.upgrades_requests() {
                url.set_scheme("wss").map_err(|()| "mixed content: the page is secure, the WebSocket is not")?;
            } else if self.is_secure() {
                return Err("mixed content: the page is secure, the WebSocket is not".into());
            }
        }
        // After the rule for mixed content, as for other requests.
        if let Some(secure) = profile.hsts_upgrade(&url) {
            url = secure;
        }
        self.check_url(CspUse::Connect, &url, CspSubject::default())?;
        self.check_blocker(profile, &url, Kind::Socket)?;
        // Of the same site if a request over HTTP would be.
        let mut like = url.clone();
        let twin = if url.scheme() == "wss" { "https" } else { "http" };
        like.set_scheme(twin).map_err(|()| "invalid WebSocket scheme")?;
        let same_site = self.origin.same_site(&Origin::of(&like));
        let context = if same_site { CookieContext::SameSite } else { CookieContext::CrossSiteSubresource };
        let mut request = WsRequest::new(url);
        request.origin = Some(self.origin.to_string());
        super::metadata::socket(&mut request.headers, &self.origin, &like);
        request.cookies = RequestCookies::Send(context);
        if let Some(third) = self.partition() {
            request.cookies = RequestCookies::Send(CookieContext::CrossSiteSubresource);
            request.cookie_partition = Some(third.cookies);
        }
        request.addresses = AddressPolicy::AtLeast(self.space);
        request.cache_partition = Some(format!("{}|{}|true", self.cache_site(), self.origin));
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_net::AddressSpace;

    #[test]
    fn who_may_connect_where() {
        const LAX: CookieContext = CookieContext::SameSite;
        const CROSS: CookieContext = CookieContext::CrossSiteSubresource;
        // page, policy, URL, URL connected to with the cookies
        let profile = Profile::ephemeral();
        profile.hsts_note(&Url::parse("https://safe.test/").unwrap(), "max-age=100");
        let cases = [
            // The host wants to be asked securely, so it is another site than the page.
            ("http://safe.test/", "", "ws://safe.test/", Some(("wss://safe.test/", CROSS))),
            ("http://a.test/", "connect-src wss:", "ws://safe.test/", Some(("wss://safe.test/", CROSS))),
            ("https://a.test/", "", "ws://safe.test/", None),
            ("https://a.test/", "", "wss://a.test/x#f", Some(("wss://a.test/x", LAX))),
            ("https://a.test/", "", "wss://ws.a.test/", Some(("wss://ws.a.test/", LAX))),
            ("https://a.test/", "", "wss://b.test/", Some(("wss://b.test/", CROSS))),
            ("https://a.test/", "", "ws://a.test/", None),
            ("https://a.test/", "", "ws://127.0.0.1:1/", Some(("ws://127.0.0.1:1/", CROSS))),
            ("https://a.test/", "upgrade-insecure-requests", "ws://a.test/", Some(("wss://a.test/", LAX))),
            ("http://a.test/", "", "ws://a.test/", Some(("ws://a.test/", LAX))),
            ("http://a.test/", "", "wss://a.test/", Some(("wss://a.test/", CROSS))),
            ("http://a.test/", "", "http://a.test/", None),
            ("http://a.test/", "", "ws://u:p@a.test/", None),
            ("file:///x", "", "ws://a.test/", None),
            ("https://a.test/", "connect-src 'self'", "wss://a.test/", Some(("wss://a.test/", LAX))),
            ("http://a.test/", "connect-src 'self'", "wss://a.test/", Some(("wss://a.test/", CROSS))),
            ("http://a.test:81/", "connect-src 'self'", "ws://a.test:81/", Some(("ws://a.test:81/", LAX))),
            ("http://a.test:81/", "connect-src 'self'", "ws://a.test/", None),
            ("https://a.test/", "connect-src 'self'", "wss://b.test/", None),
            ("https://a.test/", "default-src 'none'", "wss://a.test/", None),
            ("https://a.test/", "connect-src https://b.test", "wss://b.test/", Some(("wss://b.test/", CROSS))),
            ("https://a.test/", "connect-src https:", "wss://b.test/", Some(("wss://b.test/", CROSS))),
            ("https://a.test/", "connect-src wss://b.test/x", "wss://b.test/y", None),
        ];
        for (page, policy, url, want) in cases {
            let headers = [("Content-Security-Policy".to_owned(), policy.to_owned())];
            let page = PageSecurity::new(&Url::parse(page).unwrap(), &headers, Some(AddressSpace::Public));
            let got = page.socket_request(&profile, url, vec!["p".into()]);
            match want {
                None => assert!(got.is_err() && page.warnings().len() == 1, "{policy} {url}"),
                Some((to, cookies)) => {
                    let got = got.unwrap_or_else(|e| panic!("{policy} {url}: {e}"));
                    assert_eq!((got.url.as_str(), got.cookies), (to, RequestCookies::Send(cookies)));
                    assert_eq!(got.origin, Some(page.origin().to_string()));
                    assert_eq!(got.addresses, AddressPolicy::AtLeast(AddressSpace::Public));
                    assert_eq!(got.protocols, ["p"]);
                }
            }
        }
        let page = PageSecurity::new(&Url::parse("https://a.test/").unwrap(), &[], None).of_opaque_worker();
        assert!(page.socket_request(&profile, "ws://a.test/", Vec::new()).is_err(), "still a part of a secure page");
        let got = page.socket_request(&profile, "wss://a.test/", Vec::new()).unwrap();
        assert_eq!((got.origin.as_deref(), got.cookies), (Some("null"), RequestCookies::Send(CROSS)));
    }
}
