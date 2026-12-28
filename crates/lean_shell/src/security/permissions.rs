//! Which documents may ask for something: to read the clipboard or write to it, to show
//! notifications, to keep the screen on, or where the user is. Whether they get it is up to the browser, which asks the user but for text
//! that he has just clicked to copy.
//!
//! Only the document of a tab may ask, and only if its origin says whom the user would trust:
//! `https`, or this machine. One in a frame may keep the screen on and ask for the place too, if
//! all around let it (see `fullscreen`). The user is asked in the name of the page then, which
//! has let the frame do that. For WebAuthn, the caller keeps its own origin through the chain.

pub use lean_js::{Permission, PermissionAsk, POINTER_HELD};

use super::{Judge, PageSecurity};

/// What a page would like to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WantsPermission {
    /// To answer it with [`Command::Permission`](crate::session::Command::Permission).
    pub number: u32,
    /// The origin of the page, as the browser knows it.
    pub origin: String,
    /// What.
    pub ask: PermissionAsk,
}

impl PageSecurity {
    /// The origin by which the document may ask for this, if it may.
    pub(crate) fn asks_as(&self, ask: &PermissionAsk) -> Option<String> {
        if let PermissionAsk::Pointer(_) = ask {
            // Nothing is told or taken, so any page may ask, also one without a name.
            let boxed = self.policies().iter().any(|p| p.sandboxes("allow-pointer-lock"));
            return (!boxed).then(|| self.origin().to_string());
        }
        let (reads, writes) = self.allows_clipboard();
        let allowed = match ask {
            PermissionAsk::ReadClipboard | PermissionAsk::ReadRich => reads,
            PermissionAsk::WriteClipboard(_) | PermissionAsk::WriteRich(_) => writes,
            PermissionAsk::StayAwake(_) => self.allows_waking(),
            PermissionAsk::Place => self.allows_place(),
            PermissionAsk::Capture { sound, pictures } => {
                let (hears, sees) = self.allows_capture();
                (hears || !sound) && (sees || !pictures)
            },
            PermissionAsk::SecurityKey { options: None, .. } => true,
            PermissionAsk::SecurityKey { create, .. } => {
                let allowed = if *create { self.rights.register.allowed } else { self.rights.authenticate.allowed };
                allowed && self.framing().is_none_or(|f| f.is_safe())
            },
            PermissionAsk::Screen => self.allows_sharing(),
            PermissionAsk::CloseNotice
            | PermissionAsk::MenuPicture(..)
            | PermissionAsk::Notifications
            | PermissionAsk::Notify { .. }
            | PermissionAsk::Files(_)
            | PermissionAsk::Small(_) => true,
            PermissionAsk::Pointer(_) | PermissionAsk::Share(_) => true,
        };
        let url = lean_style::Url::parse(&self.origin().to_string()).ok()?;
        let web = matches!(url.scheme(), "http" | "https") && super::is_trustworthy(&url);
        (web && allowed).then(|| self.origin().to_string())
    }
}

impl Judge {
    /// Whether this document has any cross-origin ancestor.
    pub fn cross_origin_frame(&self) -> bool {
        self.security.cross_origin_frame()
    }

    /// The origin by which the document may ask the user for this, if it may. The user is asked
    /// by that of the tab.
    pub fn asks_as(&self, ask: &PermissionAsk) -> Option<String> {
        self.security.asks_as(ask)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_page_may_hold_the_pointer() {
        let of = |url: &str, policy: &str| {
            let headers = [("Content-Security-Policy".to_owned(), policy.to_owned())];
            let page = PageSecurity::new(&lean_style::Url::parse(url).unwrap(), &headers, None);
            page.asks_as(&PermissionAsk::Pointer(None)).is_some()
        };
        for url in ["https://a.test/", "http://a.test/", "data:text/html,x"] {
            assert!(of(url, "img-src *") && of(url, "sandbox allow-pointer-lock") && !of(url, "sandbox allow-scripts"), "{url}");
        }
    }

    #[test]
    fn webauthn_policies_are_independent() {
        let headers = [("Permissions-Policy".into(), "publickey-credentials-get=(), publickey-credentials-create=(self)".into())];
        let allowed = |url, create| PageSecurity::new(&lean_style::Url::parse(url).unwrap(), &headers, None)
            .asks_as(&PermissionAsk::SecurityKey { by: 0, cross: false, create, options: Some("{}".into()) }).is_some();
        assert!(allowed("https://a.test/", true));
        assert!(!allowed("https://a.test/", false));
        assert!(!allowed("http://a.test/", true));
    }

    #[test]
    fn only_a_page_with_a_name_may_ask() {
        let of = |url: &str, headers: &[(&str, &str)]| {
            let headers: Vec<(String, String)> = headers.iter().map(|h| (h.0.to_owned(), h.1.to_owned())).collect();
            let page = PageSecurity::new(&lean_style::Url::parse(url).unwrap(), &headers, None);
            assert_eq!(page.asks_as(&PermissionAsk::ReadClipboard), page.asks_as(&PermissionAsk::ReadRich));
            (page.asks_as(&PermissionAsk::ReadClipboard).is_some(), page.asks_as(&PermissionAsk::Notifications).is_some())
        };
        for url in ["https://a.test/x", "http://127.0.0.1:8080/", "http://a.localhost/"] {
            assert_eq!(of(url, &[]), (true, true), "{url}");
        }
        for url in ["http://a.test/", "data:text/html,x", "file:///x", "about:blank"] {
            assert_eq!(of(url, &[]), (false, false), "{url}");
        }
        assert_eq!(of("https://a.test/", &[("Content-Security-Policy", "sandbox allow-scripts")]), (false, false));
        assert_eq!(of("https://a.test/", &[("Permissions-Policy", "fullscreen=(), clipboard-read=()")]), (false, true));
        assert_eq!(of("https://a.test/", &[("Permissions-Policy", "clipboard-read=(self)")]), (true, true));
        for (value, may) in [("clipboard-read=()", true), ("clipboard-write=()", false)] {
            let headers = [("Permissions-Policy".to_owned(), value.to_owned())];
            let page = PageSecurity::new(&lean_style::Url::parse("https://a.test/").unwrap(), &headers, None);
            assert_eq!(page.asks_as(&PermissionAsk::WriteRich(String::new())).is_some(), may, "{value}");
            assert_eq!(page.asks_as(&PermissionAsk::WriteClipboard(String::new())).is_some(), may, "{value}");
        }
        let headers = [("Permissions-Policy".to_owned(), "camera=(), microphone=(self), display-capture=()".to_owned())];
        let page = PageSecurity::new(&lean_style::Url::parse("https://a.test/").unwrap(), &headers, None);
        let may = |sound, pictures| page.asks_as(&PermissionAsk::Capture { sound, pictures }).is_some();
        assert_eq!((may(true, false), may(false, true), may(true, true)), (true, false, false));
        assert!(page.asks_as(&PermissionAsk::Screen).is_none());
        let headers = [("Permissions-Policy".to_owned(), "screen-wake-lock=(), geolocation=()".to_owned())];
        let page = PageSecurity::new(&lean_style::Url::parse("https://a.test/").unwrap(), &headers, None);
        assert!(page.asks_as(&PermissionAsk::StayAwake(true)).is_none() && page.asks_as(&PermissionAsk::Place).is_none() && page.asks_as(&PermissionAsk::Notifications).is_some());
    }
}
