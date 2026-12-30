//! A link belongs to two document handles in this Browser. It is not a tab
//! number, URL, name, or something restored from history. A new load revokes
//! it, including on a failed replacement. HTTP redirects precede arrive().
use super::{Browser, Instant, Navigation, PageId, Tab, ACTIVATION};
use lean_ipc::favor::Contact;
use lean_shell::security::ReferrerPolicy;
use lean_shell::session::window_restrictions as restrictions;

#[derive(Default)]
pub(super) struct Endpoint {
    document: PageId,
    origin: Option<String>,
    opener: Option<PageId>,
    popup: bool,
    pending: bool,
    references: u8,
}

impl Endpoint {
    /// Moving windows cannot revive a previous pair even if both tabs return.
    pub(super) fn disconnect(&mut self, moved: &std::collections::BTreeSet<PageId>) {
        if moved.contains(&self.document) || self.opener.is_some_and(|id| moved.contains(&id)) {
            self.opener = None;
        }
    }

    pub(super) fn arrive(&mut self, id: PageId, origin: Option<String>) {
        if self.document != id {
            *self = Self {
                document: id,
                ..Self::default()
            };
        }
        self.pending = false;
        self.origin = origin;
        if self.origin.is_none() {
            self.opener = None;
        }
    }
}

impl Tab {
    fn current_contact(&self, id: PageId) -> bool {
        self.contact.document == id
            && id != 0
            && self.leaving.is_none()
            && !self.stopped
            && self
                .loading
                .as_ref()
                .map(|l| l.page.id)
                .or_else(|| self.shown.as_ref().map(|s| s.page.id))
                == Some(id)
    }
}

impl Browser {
    /// Revoke both directions before loading. A 204/205 leaves the same
    /// document, verified origin and reference budget available for new opens.
    /// A replacement gets a fresh endpoint in arrive().
    pub(super) fn revoke_contacts(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else { return };
        let endpoint = &mut tab.contact;
        endpoint.opener = None;
        endpoint.popup = false;
        if endpoint.references != 0 {
            let id = endpoint.document;
            for other in &mut self.tabs {
                if other.contact.opener == Some(id) {
                    other.contact.opener = None;
                }
            }
        }
    }

    pub(super) fn window_contact(
        &mut self,
        index: usize,
        id: PageId,
        request: Contact,
        to: Option<Box<Navigation>>,
        now: Instant,
    ) -> Option<String> {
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
                || !(to.url.starts_with("https://") || to.url.starts_with("http://"))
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
            let show = shown.foreground_click == Some(request.command);
            let at = self.open_navigation(to, !show, now);
            let child = self.tabs.get_mut(at)?;
            let document = child.loading.as_ref()?.page.id;
            child.contact = Endpoint {
                document,
                opener: linked.then_some(id),
                popup: true,
                pending: true,
                ..Default::default()
            };
            return linked.then(|| document.to_string());
        }
        if request.action == "self" {
            if tab.contact.popup && self.tabs.len() > 1 {
                self.close_tab(index, now);
            }
            return None;
        }
        let origin = tab.contact.origin.clone()?;
        let up = request.action == "opener" || request.key == "up";
        let peer = if up {
            tab.contact.opener?
        } else {
            request.key.parse::<PageId>().ok()?
        };
        let other = self.tabs.iter().position(|t| t.current_contact(peer))?;
        let target = &self.tabs[other];
        if !up && target.contact.opener != Some(id) {
            return None;
        }
        if !target.contact.pending && target.contact.origin.is_none() {
            return None;
        }
        match request.action.as_str() {
            "opener" => return Some("up".into()),
            "live" => return Some("yes".into()),
            "close" if !up && target.contact.popup => {
                self.close_tab(other, now);
            }
            "post" if target.contact.origin.as_deref() == Some(&request.target) => {
                let page = &target.shown.as_ref()?.page;
                if page.id != peer {
                    return None;
                }
                let key = if up { id.to_string() } else { "up".into() };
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
}
