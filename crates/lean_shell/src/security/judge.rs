//! What the browser knows of a document whose page runs in another process,
//! and judges by. That process may be taken over, so nothing that it says of
//! its own origin or network counts, nor that it has fewer policies: all of it is
//! taken from the response that the browser itself has received. Only further
//! policies are taken from there, see `security::meta`.

use std::sync::Arc;

use lean_net::{AddressSpace, Client, WebSocket, WsBudget, WsFlushed};
use lean_style::Url;

use super::PageSecurity;
use crate::session::{FullscreenName, Navigation};

/// A document, as the browser knows it.
#[derive(Clone)]
pub struct Judge {
    pub(crate) security: PageSecurity,
    pub(crate) client: Arc<Client>,
}

impl Judge {
    /// Its address after redirects.
    pub fn url(&self) -> &str {
        self.security.url().as_str()
    }

    /// How a dialog names it.
    pub fn site(&self) -> String {
        crate::dialogs::named(self.security.origin())
    }

    /// Whether scripts may show dialogs, in a page whose own document is `top`. Those of
    /// another origin may not speak for it.
    pub fn may_ask(&self, top: &Judge) -> bool {
        !self.security.is_sandboxed("allow-modals") && self.security.origin() == top.security.origin()
    }

    /// Its origin as script knows it, `null` for one like no other.
    pub fn origin(&self) -> String {
        let origin = self.security.origin();
        if origin.is_opaque() { "null".into() } else { origin.to_string() }
    }

    /// Whether two far frames of one page with these documents may be in one process: both are
    /// of the same site, also with the site of the tab to which their storage belongs. Those
    /// that a sandbox gives an origin like no other are only with each other, by the site of
    /// the address that they came from; one without such an address is alone.
    pub fn may_share(&self, other: &Judge) -> bool {
        let opaque = |judge: &Judge| judge.security.origin().is_opaque();
        opaque(self) == opaque(other) && self.security.site_of_address().is_some_and(|site| other.security.site_of_address() == Some(site))
    }

    /// Whether the document of a frame may lead the whole page elsewhere. `touched`
    /// is whether the user has just done something in it.
    pub fn may_leave_page(&self, touched: bool) -> bool {
        self.security.may_leave_page(touched)
    }

    /// Whether it may fill the screen: all frames around it let it, and so do the documents
    /// that these are in, and its own header.
    pub fn may_fill(&self) -> bool {
        self.security.allows_fullscreen()
    }

    /// Who fills the screen then. It is seen in all that are around it.
    pub fn filler(&self) -> FullscreenName {
        FullscreenName::of(self.security.names())
    }

    /// Whether it may open tabs.
    pub fn may_open_tabs(&self) -> bool {
        !self.security.is_sandboxed("allow-popups")
    }

    /// For a process that shows only frames of others: what has to be set for all of
    /// it is set with this, see [`fetch_through`](Self::fetch_through).
    pub fn of_nobody(client: &Arc<Client>) -> Result<Judge, String> {
        let nowhere = Url::parse("data:,").map_err(|e| e.to_string())?;
        Ok(Judge { security: PageSecurity::new(&nowhere, &[], None), client: client.clone() })
    }

    /// The network that it came from.
    pub fn space(&self) -> AddressSpace {
        self.security.space()
    }

    /// What a link with `download` in it wants to have saved, under the rules that
    /// the page itself goes by. `None` if it may not.
    pub fn download(&self, url: &str, name: String) -> Option<Navigation> {
        let to = Url::parse(url).ok()?;
        let own = matches!(to.scheme(), "http" | "https") && to.origin() == self.security.url().origin();
        if !self.may_save() || !(own || to.scheme() == "data") {
            return None;
        }
        let initiator = Some(self.security.as_initiator());
        Some(Navigation { url: to.into(), download: Some(name), initiator, ..Navigation::default() })
    }

    /// Whether the document may have files saved.
    pub fn may_save(&self) -> bool {
        !self.security.is_sandboxed("allow-downloads")
    }

    /// Whether the document may call itself by this address, as with
    /// `history.pushState`.
    pub fn may_rename(&self, url: &str) -> bool {
        // One that script has made changes nothing but its fragment.
        Url::parse(url).is_ok_and(|to| match self.security.made_url() {
            Some(_) => self.security.is_made_at(&to),
            None => self.security.origin().is_origin_of(&to),
        })
    }

    /// Connects a WebSocket for the document, with its origin, its cookies and
    /// what its policies and its network allow. `wake` is called when there is
    /// something to look at; `budget` is what the page has for what comes in.
    pub fn socket(&self, url: &str, protocols: Vec<String>, budget: Arc<WsBudget>, wake: Arc<dyn Fn() + Send + Sync>) -> Result<WebSocket, String> {
        // The page hears of refusals in its own process, not here.
        let mut request = self.security.silent().socket_request(self.client.profile(), url, protocols)?;
        request.budget = Some(budget);
        let left = wake.clone();
        request.on_flushed = Some(WsFlushed(Arc::new(move |_| left())));
        self.client.websocket(request, Some(wake)).map_err(|e| e.to_string())
    }
}
