//! A link belongs to the document that has opened a window and to that window
//! in this Browser. It is not a tab number, URL, name, or something restored
//! from history. The window keeps it while pages lead from one to the next, as
//! they do when somebody signs in there; each message goes to the document
//! that is there at the time, and only if its origin is the one asked for.
//! Going back to such a page, or loading it again, keeps the link as well. A
//! page that isolates itself, an error, or an address that the user enters
//! ends it, the last one even if it fails. So does everything that replaces
//! the document of the opener. An ended link stays so: where nothing comes of
//! the load, the document that remains is not linked again. A page that may
//! have popups but no opener loses only its opener if the one shown is of the
//! same origin and has the same policy: if nothing comes of it, that one still
//! has the popups it opened. Any other change of policy ends them, also one to
//! none at all. HTTP redirects precede arrive().
use super::{again, Browser, CacheMode, Instant, Kind, Navigation, PageId, Tab, ACTIVATION};
use crate::page::Reach;
use lean_ipc::favor::Contact;
use lean_shell::security::ReferrerPolicy;
use lean_shell::session::OpenerPolicy;
use lean_shell::session::window_restrictions as restrictions;

#[derive(Default)]
pub(super) struct Endpoint {
    document: PageId,
    /// How its opener knows the window: the first document that it had.
    key: PageId,
    origin: Option<String>,
    policy: OpenerPolicy,
    opener: Option<PageId>,
    popup: bool,
    /// Nothing has arrived yet.
    pending: bool,
    /// It was opened without an address, and has led nowhere yet.
    blank: bool,
    references: u8,
    /// Of the document still shown while the one above has arrived and not replaced it.
    last: Option<Box<Endpoint>>,
}

/// Which links of a tab a page on its way ends.
enum Ends {
    Nothing,
    /// That with the page that has opened the tab.
    Opener,
    /// Those with the windows that the tab has opened as well.
    All,
}

impl Endpoint {
    /// Moving windows cannot revive a previous pair even if both tabs return.
    pub(super) fn disconnect(&mut self, moved: &std::collections::BTreeSet<PageId>) {
        if moved.contains(&self.document) || self.opener.is_some_and(|id| moved.contains(&id)) {
            self.opener = None;
        }
        if let Some(last) = &mut self.last {
            last.disconnect(moved);
        }
    }

    /// Ends the link with the opener if `which` says so of it, also for the document that is
    /// back if nothing comes of the one on its way.
    fn forget_opener(&mut self, which: impl Fn(PageId) -> bool) {
        for opener in std::iter::once(&mut self.opener).chain(self.last.as_mut().map(|l| &mut l.opener)) {
            opener.take_if(|id| which(*id));
        }
    }

    /// `shown` is the document that this one is to replace.
    fn arrive(&mut self, id: PageId, reach: Reach, shown: Option<PageId>) -> Ends {
        if self.document != id {
            if shown == Some(self.document) {
                self.last = Some(Box::new(Self { last: None, origin: self.origin.clone(), ..*self }));
            }
            self.document = id;
            self.references = 0;
        }
        self.pending = false;
        if let (true, Reach::Blank) = (self.blank, &reach) {
            return Ends::Nothing;
        }
        self.blank = false;
        let Reach::Origin(origin, policy) = reach else {
            (self.origin, self.policy) = (None, OpenerPolicy::default());
            return Ends::All;
        };
        (self.origin, self.policy) = (Some(origin), policy);
        // Popups are those of the document shown. They stay with it only if the two would share them.
        let before = self.last.as_ref().filter(|l| shown == Some(l.document));
        let none = OpenerPolicy::UnsafeNone;
        match before {
            // Without a policy on either side the origin does not matter.
            _ if policy == none && before.is_none_or(|l| l.policy == none) => Ends::Nothing,
            Some(l) if l.policy == policy && l.origin == self.origin => Ends::Opener,
            _ => Ends::All,
        }
    }
}

impl Tab {
    fn current_contact(&self, id: PageId) -> bool {
        self.contact.document == id
            && id != 0
            && self.leaving.is_none()
            && !self.stopped
            && self.contact_page().is_some()
    }

    /// A page that had arrived was given up, for instance stopped by the user. The one that
    /// stays is as it was.
    fn recall_contact(&mut self) {
        let shown = self.shown.as_ref().map(|s| s.page.id);
        if self.contact_page().is_none() && self.contact.last.as_ref().is_some_and(|l| shown == Some(l.document)) {
            self.contact = *self.contact.last.take().unwrap_or_default();
        }
    }

    /// The page of the document that is linked. It may still load, and another may be on its way.
    fn contact_page(&self) -> Option<&crate::page::PageHandle> {
        let pages = [self.loading.as_ref().map(|l| &l.page), self.shown.as_ref().map(|s| &s.page)];
        pages.into_iter().flatten().find(|p| p.id == self.contact.document)
    }
}

impl Browser {
    /// A page on its way in this tab has come so far that its origin is known.
    pub(super) fn arrive_contact(&mut self, index: usize, id: PageId, reach: Reach) {
        let Some(tab) = self.tabs.get_mut(index) else { return };
        match tab.contact.arrive(id, reach, tab.shown.as_ref().map(|s| s.page.id)) {
            Ends::Nothing => {}
            Ends::Opener => tab.contact.forget_opener(|_| true),
            Ends::All => self.end_contacts(index),
        }
    }

    /// Ends the links of a tab in both directions, those of the document shown and those of the
    /// one on its way.
    fn end_contacts(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else { return };
        tab.contact.forget_opener(|_| true);
        let ends = [Some(tab.contact.document), tab.contact.last.as_ref().map(|l| l.document)];
        for other in &mut self.tabs {
            other.contact.forget_opener(|id| ends.contains(&Some(id)));
        }
    }

    /// Revoke both directions before a load that the user asks for. A 204/205
    /// leaves the same document, verified origin and reference budget available
    /// for new opens. Revoked is revoked, also if nothing comes of the load.
    pub(super) fn revoke_contacts(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else { return };
        tab.recall_contact();
        let endpoint = &mut tab.contact;
        if let Some(last) = &mut endpoint.last {
            last.popup = false;
        }
        endpoint.popup = false;
        self.end_contacts(index);
    }

    pub(super) fn window_contact(
        &mut self,
        index: usize,
        id: PageId,
        request: Contact,
        to: Option<Box<Navigation>>,
        now: Instant,
    ) -> Option<String> {
        self.tabs.iter_mut().for_each(Tab::recall_contact);
        let tab = self.tabs.get_mut(index)?;
        if !tab.current_contact(id) {
            return None;
        }
        if request.action == "open" {
            if index != self.active || tab.loading.is_some() {
                return None;
            }
            let shown = tab.shown.as_mut()?;
            let pressed = shown.touched.take()?;
            let mut to = *to?;
            if pressed.elapsed() >= ACTIVATION
                || to.touched?.elapsed() >= ACTIVATION
                || !(is_web(&to.url) || to.url == "about:blank")
            {
                return None;
            }
            let (detached, hidden) = restrictions(&request.data);
            if hidden {
                to.initiator.as_mut()?.referrer_policy = ReferrerPolicy::NoReferrer;
            }
            let linked = !detached && tab.contact.origin.is_some() && tab.contact.references < 64;
            if linked {
                tab.contact.references += 1;
            }
            // Use the browser's own release number, just as for link navigation.
            // One with a size, as for signing in, is to be seen at once.
            let show = shown.foreground_click == Some(request.command) || lean_shell::session::window_is_popup(&request.data);
            let blank = to.url == "about:blank";
            let at = self.open_navigation(to, !show, now);
            let child = self.tabs.get_mut(at)?;
            let document = child.loading.as_ref()?.page.id;
            child.contact = Endpoint {
                document,
                key: document,
                opener: linked.then_some(id),
                popup: true,
                pending: true,
                blank,
                ..Default::default()
            };
            return linked.then(|| document.to_string());
        }
        if request.action == "self" {
            if tab.contact.popup && self.tabs.len() > 1 {
                self.close_contact(index, now);
            }
            return None;
        }
        let (origin, sender) = (tab.contact.origin.clone()?, tab.contact.key);
        let up = request.action == "opener" || request.key == "up";
        let other = if up {
            let opener = tab.contact.opener?;
            self.tabs.iter().position(|t| t.current_contact(opener))?
        } else {
            // While it is on its way from one page to the next, it is there as well.
            let key = request.key.parse::<PageId>().ok()?;
            self.tabs.iter().position(|t| t.contact.key == key && t.contact.opener == Some(id))?
        };
        let target = &self.tabs[other];
        if !target.contact.pending && !target.contact.blank && target.contact.origin.is_none() {
            return None;
        }
        let same = target.contact.origin.as_deref() == Some(&origin);
        match request.action.as_str() {
            "opener" => return Some("up".into()),
            "live" => return Some("yes".into()),
            "close" if !up && target.contact.popup => self.close_contact(other, now),
            // Not out of another page that the user is looking at.
            "focus" if index == self.active => self.select_tab(other, now),
            "href" if target.contact.blank => return Some("about:blank".into()),
            "href" if same => {
                let shown = target.shown.as_ref().filter(|s| s.page.id == target.contact.document)?;
                return Some(shown.info.url.clone());
            }
            "go" if !up || same => {
                let mut to = *to.filter(|to| is_web(&to.url))?;
                if up {
                    // What confines the opener goes on to do so.
                    let led = target.history.current().and_then(|e| e.initiator.as_ref());
                    to.initiator.as_mut()?.sandbox = led.map(|i| i.sandbox.clone()).unwrap_or_default();
                }
                let replace = target.shown.is_some() && (target.contact.blank || request.data == "replace");
                self.load(other, to, if replace { Kind::Replace } else { Kind::New }, now);
            }
            "reload" if same => {
                let s = target.shown.as_ref()?;
                let led = target.history.current().and_then(|e| e.initiator.as_ref());
                let space = to?.initiator?.space;
                let to = again(s.info.url.clone(), Some(space), led, CacheMode::NoCache);
                self.load(other, to, Kind::Reload, now);
            }
            "post" if target.contact.origin.as_deref() == Some(&request.target) => {
                let page = target.contact_page()?;
                let key = if up { sender.to_string() } else { "up".into() };
                page.post_window(super::Command::WindowMessage(
                    key,
                    origin,
                    request.target,
                    request.data,
                ));
            }
            _ => {}
        }
        None
    }

    /// Closes a popup. Whoever was looking at it is back at the page that has opened it.
    fn close_contact(&mut self, index: usize, now: Instant) {
        let (opener, seen, tabs) = (self.tabs[index].contact.opener, index == self.active, self.tabs.len());
        self.close_tab(index, now);
        if seen && self.tabs.len() < tabs {
            if let Some(at) = opener.and_then(|id| self.tabs.iter().position(|t| t.current_contact(id))) {
                self.select_tab(at, now);
            }
        }
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_either_document_severs_the_link() {
        for id in [10, 11] {
            let mut child = Endpoint {
                document: 11,
                opener: Some(10),
                ..Default::default()
            };
            child.disconnect(&[id].into());
            assert!(child.opener.is_none());
        }
    }

    #[test]
    fn restrictive_features() {
        assert_eq!(restrictions("width=20, NoOpener=yes"), (true, false));
        assert_eq!(restrictions("noreferrer=1,noopener=0"), (true, true));
        assert_eq!(restrictions("noreferrer=0,noopener=false"), (false, false));
    }

    #[test]
    fn features_of_a_popup() {
        use lean_shell::session::window_is_popup;
        for yes in ["width=500,height=600", "toolbar=no, Width = 500", "popup", "popup=yes", "noopener popup"] {
            assert!(window_is_popup(yes), "{yes}");
        }
        for no in ["", "noopener", "noreferrer", "popup=0,width=500", "popup=no", "location=yes"] {
            assert!(!window_is_popup(no), "{no}");
        }
    }
}
