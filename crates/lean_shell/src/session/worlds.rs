//! Extensions in the frames of a page: which of them have scripts there, and how what they say
//! finds the browser and the way back.
//!
//! The browser knows a frame by its number among the documents of the page. Whatever a page
//! process says of a frame, the browser looks up the address of the document itself.

use super::*;
use crate::frames::Order;

impl World {
    /// Keep the approved load address and the request with the injection through
    /// IPC and the frame mailbox. Neither extension IDs nor URLs contain newlines.
    pub fn for_frame(url: &str, n: u64, extension: &str, text: &str) -> String {
        format!("@{n}:{extension}\n{url}\n{text}")
    }

    // On refusal return just the request header. Never run the payload in a
    // different document, even to produce the error reply.
    pub(super) fn delivered(mut text: String, url: &str, ready: bool) -> Result<String, String> {
        if text.starts_with('@') {
            let Some((request, rest)) = text.split_once('\n') else { return Err(String::new()) };
            let Some((approved, _)) = rest.split_once('\n') else { return Err(request.to_owned()) };
            if !ready || approved != url {
                return Err(request.to_owned());
            }
            text.drain(..request.len() + url.len() + 2);
        }
        Ok(text)
    }
}

#[test]
fn frame_injection_checks_the_address_at_delivery() {
    let words = r#"{"do":"inject"}"#;
    let queued = World::for_frame("https://a.test/", 7, "abc", words);
    assert_eq!(World::delivered(queued.clone(), "https://b.test/", true), Err("@7:abc".into()));
    assert_eq!(World::delivered(queued.clone(), "https://a.test/", false), Err("@7:abc".into()));
    assert_eq!(World::delivered(queued, "https://a.test/", true).as_deref(), Ok(words));
}

/// What an extension in a frame says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameSaid {
    /// The frame, and the document that it is in: 0 for the page.
    pub frame: u32,
    /// See [`frame`](Self::frame).
    pub parent: u32,
    /// The number by which the browser knows the document, 0 without page processes.
    pub document: u32,
    /// There is no such document any more, or nothing of an extension in it.
    pub gone: bool,
    /// The address of the document. From a page process the browser does not take it.
    pub url: String,
    /// JSON, see `world.js`. Empty as soon as there is a document that extensions are in.
    pub text: String,
}

impl FrameSaid {
    /// Nobody is there.
    pub(crate) fn gone(frame: u32) -> FrameSaid {
        FrameSaid { frame, gone: true, ..FrameSaid::default() }
    }
}

/// What extensions have for the document of a frame: nothing of what they have for the page.
pub(super) fn of_frame(client: &Client, security: &PageSecurity) -> Option<Arc<World>> {
    let inline = security.shown().1.is_some();
    let (own, text) = match document_of(security).filter(|_| crate::far::line().is_some()) {
        Some(_) => security.ask_for_world(inline)?,
        None => client.world_of(security.url().as_str(), inline)?,
    };
    // A sandbox takes the interfaces from a page of the extension, too.
    let may = !own || !inline && !security.origin().is_opaque();
    may.then(|| Arc::new(World { own, text }))
}

impl PageSession<'_> {
    /// What this document says, if it is in a frame.
    pub(super) fn frame_said(&self, text: String) -> FrameSaid {
        let services = self.services.borrow();
        let seat = &services.frames.seat;
        FrameSaid {
            frame: seat.me,
            parent: seat.group.around(seat.me).unwrap_or(0),
            document: document_of(&self.security).unwrap_or(0),
            gone: false,
            url: self.page_url.to_string(),
            text,
        }
    }

    /// An extension in this document says something.
    pub(super) fn hear_world(&mut self, text: String) {
        let update = if self.is_framed() { Update::ExtensionIn(Box::new(self.frame_said(text))) } else { Update::Extension(text) };
        self.updates.push(update);
    }

    /// Tells the browser which frames of this document with extensions in them are gone.
    pub(super) fn tell_lost(&mut self) {
        let lost = std::mem::take(&mut self.services.borrow_mut().frames.lost);
        self.updates.extend(lost.into_iter().map(|frame| Update::ExtensionIn(Box::new(FrameSaid::gone(frame)))));
    }

    /// The browser says something to an extension in a frame of the page.
    pub(super) fn tell_frame(&mut self, frame: u32, text: String) {
        let group = self.services.borrow().frames.seat.group.clone();
        if !group.tell_world(frame, text) {
            self.updates.push(Update::ExtensionIn(Box::new(FrameSaid::gone(frame))));
        }
    }
}

impl crate::frames::Group {
    /// Passes on what is for an extension in one of the documents that are here. False if that
    /// is not there.
    pub(crate) fn tell_world(&self, frame: u32, text: String) -> bool {
        let Some(mail) = self.mail(frame).filter(|m| !m.is_ended() && m.far().is_none()) else { return false };
        mail.order(Order::Command(Command::Extension(text)));
        // The one that looks after it may sleep.
        mail.poke();
        true
    }
}
