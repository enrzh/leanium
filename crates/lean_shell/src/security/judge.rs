//! What the browser knows of a document whose page runs in another process,
//! and judges by. That process may be taken over, so nothing that it says of
//! its own origin, network or policies counts: all of it is taken from the
//! response that the browser itself has received.

use std::sync::Arc;

use lean_net::{AddressSpace, Client, WebSocket, WsFlushed};
use lean_style::Url;

use super::PageSecurity;
use crate::session::{FormBody, Navigation};

/// A document, as the browser knows it.
pub struct Judge {
    pub(crate) security: PageSecurity,
    pub(crate) client: Arc<Client>,
}

impl Judge {
    /// Its address after redirects.
    pub fn url(&self) -> &str {
        self.security.url().as_str()
    }

    /// The network that it came from.
    pub fn space(&self) -> AddressSpace {
        self.security.space()
    }

    /// Where the page wants to go, with the document as the one that leads
    /// there. `None` for an address that a page does not lead to.
    pub fn navigation(&self, url: &str, post: Option<(String, Vec<u8>)>, form: bool) -> Option<Navigation> {
        let to = Url::parse(url).ok()?;
        if !matches!(to.scheme(), "http" | "https") && to.as_str() != "about:blank" {
            return None;
        }
        let initiator = if form { self.security.as_form_initiator() } else { self.security.as_initiator() };
        let post = post.map(|(kind, bytes)| FormBody { kind, bytes, files: Vec::new() });
        Some(Navigation { url: to.into(), post, initiator: Some(initiator), ..Navigation::default() })
    }

    /// Whether the document may call itself by this address, as with
    /// `history.pushState`.
    pub fn may_rename(&self, url: &str) -> bool {
        Url::parse(url).is_ok_and(|to| self.security.origin().is_origin_of(&to))
    }

    /// Connects a WebSocket for the document, with its origin, its cookies and
    /// what its policies and its network allow. `wake` is called when there is
    /// something to look at.
    pub fn socket(&self, url: &str, protocols: Vec<String>, wake: Arc<dyn Fn() + Send + Sync>) -> Result<WebSocket, String> {
        // The page hears of refusals in its own process, not here.
        let mut request = self.security.silent().socket_request(self.client.profile(), url, protocols)?;
        let left = wake.clone();
        request.on_flushed = Some(WsFlushed(Arc::new(move |_| left())));
        self.client.websocket(request, Some(wake)).map_err(|e| e.to_string())
    }
}
