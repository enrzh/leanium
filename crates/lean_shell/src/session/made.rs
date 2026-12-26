//! Pages that script has made: a tab is led to a `blob:` URL by a link, by `location` or
//! by `window.open`, see [`MadePage`]. The document that has made it is asked for the
//! bytes when the click or the call happens, as it often takes the URL back at once.

use lean_js::BlobData;

use super::*;
use crate::frames::rules_of;
use crate::security::MadePage;

/// Whether an address is a `blob:` one.
pub(super) fn is_made(url: &str) -> bool {
    url.trim_start().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("blob:"))
}

/// Such an address.
pub(super) fn made_url(url: &str) -> Option<Url> {
    Url::parse(url).ok().filter(|u| u.scheme() == "blob")
}

impl Arrived {
    /// What script has made and a tab is led to: a page, or a file to be saved if there
    /// is no way to show it.
    pub(super) fn from_made(client: &Arc<Client>, to: &Navigation, made: Option<MadePage>, options: SessionOptions) -> Result<Reply, PageError> {
        let began = Instant::now();
        let gone = || PageError::Fetch { url: to.url.clone(), message: "the page that has made this is gone, and its content with it".into() };
        let made = made.filter(|m| m.is_at(&to.url)).ok_or_else(gone)?;
        let by = to.initiator.as_ref().ok_or_else(gone)?;
        let bytes = made.bytes().ok_or_else(gone)?;
        let (mime, kind, is_file) = Incoming::look(&bytes, made.mime());
        let security = made.document(&by.sandbox);
        if is_file {
            if !by.may_save || security.is_sandboxed("allow-downloads") {
                let message = "a sandbox forbids to save files (allow-downloads)".into();
                return Err(PageError::Unsaved { url: to.url.clone(), message });
            }
            return Ok(Reply::File(Box::new(Answer::of("", &mime, bytes, to.touched))));
        }
        let charset = made.mime().split(';').skip(1).find_map(|p| {
            let (name, value) = p.split_once('=')?;
            name.trim().eq_ignore_ascii_case("charset").then(|| value.trim().trim_matches('"').to_owned())
        });
        let mut incoming = Incoming::of(bytes, kind);
        incoming.check(charset.as_deref()).map_err(|message| PageError::Fetch { url: to.url.clone(), message })?;
        security.note_navigation(began, 200);
        Ok(Reply::Page(Box::new(Arrived {
            url: security.url().clone(),
            status: 200,
            body: Some((incoming, charset)),
            referrer: by.referrer_policy.referer(&by.url, security.url()).unwrap_or_default(),
            headers: security.as_headers(),
            security,
            options,
            client: client.clone(),
            errors: Vec::new(),
            seat: Seat::default(),
            framed: false,
            may_seek: false,
            passages: Vec::new(),
            far: None,
        })))
    }
}

impl PageSession<'_> {
    /// Whether an address is a place in this page, which script has made.
    pub(super) fn is_in_made(&self, url: &Url) -> bool {
        let bare = |u: &Url| u.as_str().split('#').next().unwrap_or("").to_owned();
        self.url.scheme() == "blob" && url.fragment().is_some() && bare(url) == bare(&self.url)
    }

    /// Leads the tab, or a new one, to what this document has made under a `blob:` URL.
    /// `data` is `None` if it knows no such thing.
    pub(super) fn go_to_made(&mut self, url: Url, data: Option<BlobData>, new_tab: bool, replace: bool, referrer: Option<ReferrerPolicy>) {
        if !new_tab && self.is_in_made(&url) {
            return self.go_to_fragment(url, None);
        }
        // A frame is led there by the document around it, see `lead_to_made`.
        if !new_tab && self.is_framed() {
            return;
        }
        if new_tab && self.sandboxed("allow-popups") {
            return;
        }
        let made = match data {
            Some(data) => {
                let rules = rules_of(&self.services.borrow(), &data);
                let BlobData { mime, bytes, .. } = data;
                MadePage::new(rules.as_deref().unwrap_or(&self.security), &url, &mime, bytes)
            }
            None => Err("a blob: address that stands for nothing here leads nowhere".into()),
        };
        let made = match made {
            Ok(made) => made,
            Err(why) => return self.updates.push(Update::Console(format!("Warn: {why}"))),
        };
        let mut to = self.navigation(url, None, referrer, false);
        if let Some(by) = &mut to.initiator {
            by.made = Some(made);
            if new_tab {
                by.sandbox = self.security.sandbox_of_popups();
            }
        }
        self.updates.push(Update::Navigate { to, new_tab, replace });
    }
}
