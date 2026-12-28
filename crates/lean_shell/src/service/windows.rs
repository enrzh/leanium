//! A click belongs to the profile and registration that showed the notification.
//! No message from a page or worker can mint a click.

use super::*;
use crate::security::{Initiator, ReferrerPolicy};

/// A request for the browser. Existing documents are named by service client ID.
#[derive(Debug, PartialEq)]
pub enum WindowAction {
    /// Bring this document to the front.
    Focus(String),
    /// Navigate only if the tab still shows this document.
    Navigate(String, String, Initiator),
    /// Open a new top-level document.
    Open(String, Initiator),
}

/// Browser hooks for persistent notifications and their window clients.
pub trait ServiceWindows: Send + Sync {
    /// Check permission and rate limits for the origin. Invoke the callback only
    /// on a user click, outside the UI lock. Return whether the notice was shown.
    fn show(&self, origin: &str, title: &str, body: &str, click: Box<dyn FnOnce() + Send>) -> bool;

    /// Complete with the resulting PageSecurity::service_client_id, or None
    /// on failure. Never wait here for a load that may need this worker.
    fn request(&self, action: WindowAction, complete: Box<dyn FnOnce(Option<String>) + Send>);
}

/// Install the notification and tab handler for a profile.
pub fn service_windows(client: &Arc<Client>, windows: Arc<dyn ServiceWindows>) {
    lock(&hub(client).state).windows = Some(windows);
}

impl PageSecurity {
    /// The document identifier used by service workers for this tab.
    pub fn service_client_id(&self) -> Option<String> {
        self.guest()
            .filter(|g| g.serves && g.framing.is_none())
            .map(|g| g.id.clone())
    }
}

impl Hub {
    pub(super) fn show(
        self: &Arc<Self>,
        place: &Place,
        registration: Option<u32>,
        texts: &[String],
    ) -> bool {
        let [title, body, data] = texts else {
            return false;
        };
        if title.len() > 1024 || body.len() > 8192 || data.len() > 65536 {
            return false;
        }
        let state = lock(&self.state);
        let Some(windows) = state.windows.clone() else {
            return false;
        };
        let Some(part) = state.parts.get(place).filter(|p| p.framing.is_none()) else {
            return false;
        };
        let active = move |p: &Part| {
            p.registrations
                .iter()
                .find(|r| Some(r.id) == registration && !r.gone)?
                .slots[2]
        };
        if active(part).is_none() {
            return false;
        }
        let number = part.number;
        drop(state);
        let (weak, key, payload) = (Arc::downgrade(self), place.clone(), texts.to_vec());
        let click = move || {
            let Some(hub) = weak.upgrade() else { return };
            let version = lock(&hub.state)
                .parts
                .get(&key)
                .filter(|p| p.number == number)
                .and_then(active);
            if let Some(worker) = version.and_then(|v| hub.run(&key, v).ok()) {
                worker.begin(ServiceNote::new("notificationclick", 0, payload), false);
            }
        };
        windows.show(&place.origin, title, body, Box::new(click))
    }

    pub(super) fn window_request(
        self: &Arc<Self>,
        worker: &Arc<Running>,
        what: &str,
        id: u32,
        texts: &[String],
    ) {
        let fail = |name: &str| {
            worker.send(ServiceNote::new(
                "fail",
                id,
                vec![name.into(), "window request denied".into()],
            ))
        };
        let state = lock(&self.state);
        let place = &worker.place;
        if !state
            .alive(place, worker.version)
            .is_some_and(|w| Arc::ptr_eq(&w, worker))
        {
            return fail("InvalidStateError");
        }
        let Some(part) = state.parts.get(place).filter(|p| p.framing.is_none()) else {
            return fail("InvalidAccessError");
        };
        let Some(reg) = part
            .of_version(worker.version)
            .filter(|r| !r.gone && r.slots[2] == Some(worker.version))
        else {
            return fail("InvalidStateError");
        };
        let first = texts.first().map_or("", String::as_str);
        if what == "show" {
            let registration = reg.id;
            drop(state);
            if first.parse().ok() == Some(registration)
                && self.show(
                    place,
                    Some(registration),
                    texts.get(1..).unwrap_or_default(),
                )
            {
                worker.send(ServiceNote::new("done", id, Vec::new()));
            } else {
                fail("TypeError");
            }
            return;
        }
        let seat = part.seats.iter().find(|s| !s.framed && s.id == first);
        if what != "open" && seat.is_none() {
            return fail("TypeError");
        }
        let action = if what == "focus" {
            WindowAction::Focus(first.into())
        } else {
            let url = texts
                .get(1)
                .filter(|s| s.len() <= 65536)
                .and_then(|s| part.versions.get(&worker.version)?.url.join(s).ok())
                .filter(|u| {
                    Origin::of(u).to_string() == place.origin
                        && u.username().is_empty()
                        && u.password().is_none()
                });
            let Some(url) = url else {
                return fail("TypeError");
            };
            // The first URL is same-origin, but redirects can leave the site.
            let mut by = worker.page.as_initiator();
            by.referrer_policy = ReferrerPolicy::NoReferrer;
            if what == "open" {
                WindowAction::Open(url.to_string(), by)
            } else {
                if seat.and_then(|s| s.controller) != Some(worker.version) {
                    return fail("TypeError");
                }
                WindowAction::Navigate(first.into(), url.to_string(), by)
            }
        };
        let Some(windows) = state.windows.clone() else {
            return fail("InvalidAccessError");
        };
        drop(state);
        if what != "navigate" && !worker.take_interaction() {
            return fail("InvalidAccessError");
        }
        let (weak, running) = (Arc::downgrade(self), Arc::downgrade(worker));
        windows.request(
            action,
            Box::new(move |result| {
                let (Some(hub), Some(worker)) = (weak.upgrade(), running.upgrade()) else {
                    return;
                };
                let fields = result.as_ref().and_then(|client| {
                    let state = lock(&hub.state);
                    let part = state.parts.get(&worker.place)?;
                    part.seats
                        .iter()
                        .find(|s| !s.framed && &s.id == client)
                        .map(client_texts)
                });
                worker.send(match fields {
                    Some(fields) => ServiceNote::new("done", id, fields),
                    None => ServiceNote::new(
                        "fail",
                        id,
                        vec!["TypeError".into(), "window unavailable".into()],
                    ),
                });
            }),
        );
    }
}
