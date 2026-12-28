//! Where the blocker of the user has its say: for every request of a document, next to the
//! policies of the page. See [`crate::blocker`].
//!
//! In a page process there is no table, so nothing is refused there; the browser, which makes the
//! requests, does it with what it knows of the document. A document that a tab is led to is not
//! asked about, wherever that comes from.
//!
//! What has no address of the web counts as the document that has made it: `about:blank`,
//! `srcdoc`, `blob:` and workers from `data:`. Else all that a page asks for from there would be
//! of a third party, its own files too, and rules for its site would not hold. A document at a
//! `data:` address is nobody's.

use lean_ipc::want::Want;
use lean_net::Profile;
use lean_style::Url;

use super::fetch::Destination;
use super::{Documents, Judge, PageSecurity};
use super::page::is_of_extension;
use crate::blocker::{self, Blocker, Kind, Seen};
use std::sync::Arc;

/// The destination of a [`Want`] that is no request, but asks what is hidden in a document.
pub(super) const HIDING: u8 = 0xff;
/// The same for what extensions have for the document of a frame.
const WORLD: u8 = 0xfe;

impl Destination {
    /// What rules call it. `last` is for what goes on without the page.
    pub(super) fn kind(self, last: bool) -> Kind {
        match self {
            Destination::Script | Destination::Module | Destination::Worker | Destination::AudioWorklet | Destination::WorkerImport => Kind::Script,
            Destination::Style => Kind::Style,
            Destination::Image => Kind::Image,
            Destination::Font => Kind::Font,
            Destination::Media => Kind::Media,
            Destination::Object => Kind::Object,
            Destination::Connect if last => Kind::Ping,
            Destination::Connect => Kind::Xhr,
        }
    }
}

impl PageSecurity {
    /// The address of the document that makes the requests, as the rules see it. What is in a
    /// document, or was made by it, has the address of that as `url` already.
    pub(super) fn party(&self) -> &Url {
        self.party.as_ref().unwrap_or(&self.url)
    }

    /// Whether a rule refuses a request of this document. Nobody is told.
    pub(super) fn is_blocked(&self, profile: &Profile, url: &Url, kind: Kind) -> bool {
        matches!(url.scheme(), "http" | "https" | "ws" | "wss")
            && (Blocker::working(profile).is_some_and(|b| b.refuses(&self.tally, self.party(), url, kind)) || self.is_refused_too(profile, url, kind))
    }

    /// The same for the rules of extensions. They have no say about the pages and files of extensions.
    fn is_refused_too(&self, profile: &Profile, url: &Url, kind: Kind) -> bool {
        !is_of_extension(url) && !is_of_extension(self.party()) && profile.known_companion::<Blocker>().is_some_and(|b| b.refuses_too(&self.tally, self.party(), url, kind))
    }

    /// Tells an extension that looks at requests of this one.
    pub(super) fn begin_request(&self, profile: &Profile, url: &Url, kind: Kind, method: &str) -> Seen {
        Seen::begin(profile, &self.tally, self.party(), url, kind, method)
    }

    /// The same for a request that is about to be made: it is counted for the page.
    pub(super) fn check_blocker(&self, profile: &Profile, url: &Url, kind: Kind) -> Result<(), String> {
        if self.is_blocked(profile, url, kind) {
            self.tally.add(url);
            return Err("refused by a filter list of the user, or by an extension".into());
        }
        Ok(())
    }

    /// See [`Blocker::hide`].
    pub(crate) fn hiding(&self, blocker: &Blocker, first: bool, names: &[u32]) -> Option<String> {
        if !matches!(self.party().scheme(), "http" | "https") {
            return None;
        }
        blocker.hide(&self.tally, self.party(), first, names)
    }

    /// The same in a page process. `None` if nothing is hidden, or nobody knows.
    pub(crate) fn ask_for_hiding(&self, question: Vec<u8>) -> Option<Vec<u8>> {
        super::fetch::ask_plainly(Want { document: super::document_of(self)?, destination: HIDING, body: question, ..Want::default() }).filter(|a| !a.is_empty())
    }

    /// What extensions have for this document of a frame, see [`lean_net::OwnWorlds`]. For a
    /// page process.
    pub(crate) fn ask_for_world(&self, inline: bool) -> Option<(bool, String)> {
        let want = Want { document: super::document_of(self)?, destination: WORLD, body: vec![u8::from(inline)], ..Want::default() };
        let mut answer = super::fetch::ask_plainly(want).filter(|a| !a.is_empty())?;
        let own = answer.remove(0) == 1;
        Some((own, String::from_utf8(answer).ok()?))
    }
}

impl Judge {
    /// The browser's address for extension messages. A sandboxed extension
    /// document with an opaque origin cannot speak for its extension.
    pub fn world_url(&self) -> Option<&str> {
        let url = self.security.url();
        (!is_of_extension(url) || self.security.origin().is_origin_of(url)).then_some(url.as_str())
    }

    /// What the blocker has refused on the page.
    pub fn tally(&self) -> Arc<blocker::Tally> {
        self.security.tally.clone()
    }

    /// Whether the blocker may hide something in this document. A page process is told, so that
    /// it does not ask for nothing.
    pub fn hides(&self) -> bool {
        Blocker::working(self.client.profile()).is_some_and(|b| b.may_hide(&self.security.tally))
    }

    /// The same as it is told, in the process of the page.
    pub fn expect_hiding(&self, hides: bool) {
        blocker::expect(hides);
    }
}

impl Documents {
    /// The answer if a page process asks what is hidden in one of its documents, and not for a
    /// file. It takes no time worth mentioning.
    pub fn hiding(&self, want: &Want) -> Option<Vec<u8>> {
        if want.destination != HIDING || want.frame.is_some() {
            return None;
        }
        let judge = self.get(want.document);
        Some(judge.map(|j| blocker::answer(j.client.profile(), &j.security, &want.body)).unwrap_or_default())
    }

    /// The same if it asks what extensions have for one of them. The address is that which the
    /// browser has loaded.
    pub fn world(&self, want: &Want) -> Option<Vec<u8>> {
        if want.destination != WORLD || want.frame.is_some() {
            return None;
        }
        let inline = want.body.first() == Some(&1);
        let found = self.get(want.document).and_then(|j| j.client.world_of(j.world_url()?, inline));
        Some(found.map(|(own, text)| [&[u8::from(own)], text.as_bytes()].concat()).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::frame::Embedding;

    #[test]
    fn a_page_counts_for_its_frames_and_can_be_left_alone() {
        let profile = Profile::ephemeral();
        let url = |s: &str| Url::parse(s).unwrap();
        let blocker = Blocker::of(&profile);
        let mut b = blocker::Builder::default();
        b.add("||ads.test^\n||frame.test^$subdocument\n@@||free.test^$document");
        let page = PageSecurity::new(&url("https://a.test/"), &[], None);
        let ad = url("https://ads.test/x.js");
        assert!(page.check_blocker(&profile, &ad, Kind::Script).is_ok(), "it is off");
        blocker.begin();
        blocker.set(b.build().map(Arc::new), 1);
        assert!(page.check_blocker(&profile, &ad, Kind::Script).is_err());
        let embedding = Embedding::new(&page, None);
        let inner = embedding.document(&url("https://b.test/"), &[], None);
        assert!(inner.check_blocker(&profile, &ad, Kind::Image).is_err());
        assert_eq!(page.tally.refused(), 1, "the same file");
        assert!(embedding.admit(&profile, &mut url("https://frame.test/"), None).is_err());
        assert!(page.check_blocker(&profile, &url("https://frame.test/x.js"), Kind::Script).is_ok());
        assert!(page.socket_request(&profile, "wss://ads.test/", Vec::new()).is_err());
        assert_eq!(page.tally.refused(), 3);
        // The site at the top decides, not that of the frame.
        blocker.leave_alone(["b.test".to_owned()]);
        assert!(inner.is_blocked(&profile, &ad, Kind::Image));
        blocker.leave_alone(["a.test".to_owned()]);
        assert!(!inner.is_blocked(&profile, &ad, Kind::Image) && blocker.is_off_for("https://www.a.test/x"));
        let free = PageSecurity::new(&url("https://free.test/"), &[], None);
        assert!(!free.is_blocked(&profile, &ad, Kind::Script));
    }

    #[test]
    fn what_a_document_has_made_counts_as_that() {
        let profile = Profile::ephemeral();
        let url = |s: &str| Url::parse(s).unwrap();
        let blocker = Blocker::of(&profile);
        let mut b = blocker::Builder::default();
        b.add("/file.$third-party\n/own.$domain=b.test\nb.test##.ad");
        blocker.begin();
        blocker.set(b.build().map(Arc::new), 1);
        let page = PageSecurity::new(&url("https://a.test/"), &[], None);
        let maker = Embedding::new(&page, None).document(&url("https://b.test/"), &[], None);
        // Its own files are its own, those of the page around it are not, and rules for it hold.
        let is_maker = |doc: &PageSecurity| {
            let refused = |at: &str| doc.is_blocked(&profile, &url(at), Kind::Image);
            !refused("https://b.test/file.png") && refused("https://a.test/file.png") && refused("https://b.test/own.png")
        };
        assert!(is_maker(&maker));
        let here = Embedding::new(&maker, None);
        let boxed = Embedding::new(&maker, Some("allow-scripts"));
        for shown in ["about:blank", "about:srcdoc", "blob:https://b.test/1"] {
            for frame in [&here, &boxed] {
                let doc = frame.inline(url(shown), url("https://b.test/"));
                assert!(is_maker(&doc), "{shown}");
                assert!(doc.hiding(&blocker, true, &[]).is_some_and(|s| s.contains(".ad")), "{shown}");
                assert!(Arc::ptr_eq(&doc.tally, &page.tally), "{shown}");
            }
        }
        // In a frame of somebody else: still its maker, but on that page.
        let blob = url("blob:https://b.test/1");
        let other = PageSecurity::new(&url("https://c.test/"), &[], None);
        for stranger in [None, Some(&blob)] {
            let doc = Embedding::new(&other, None).made_by(&maker, stranger).inline(blob.clone(), blob.clone());
            assert!(is_maker(&doc) && Arc::ptr_eq(&doc.tally, &other.tally));
        }
        // In a tab it is a page of that site, with a count of its own.
        let made = crate::security::made::MadePage::new(&maker, &blob, "text/html", Vec::new()).unwrap();
        let doc = made.document(&Default::default());
        assert!(is_maker(&doc) && !Arc::ptr_eq(&doc.tally, &page.tally) && blocker.may_hide(&doc.tally));
        blocker.leave_alone(["b.test".to_owned()]);
        assert!(blocker.is_off_for(blob.as_str()) && !doc.is_blocked(&profile, &url("https://a.test/file.png"), Kind::Image));
        assert!(is_maker(&maker), "the page at the top decides");
        // A worker from a data: address, but not such a document.
        assert!(is_maker(&maker.of_opaque_worker()));
        let data = Embedding::new(&maker, None).document(&url("data:text/html,x"), &[], None);
        assert!(data.is_blocked(&profile, &url("https://b.test/file.png"), Kind::Image));
    }
}
