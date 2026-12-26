//! Who may lead which document of a page elsewhere.
//!
//! There are many ways to do it: a link or a form with a `target`, `location` of
//! another window, `window.open` with the name of a frame. All of them come
//! through [`Asker::lead`], which is the only maker of a [`Lead`]: it knows the
//! document that asks, with its sandbox, its policies and what the user has done
//! in it. What the frame then shows is for the document around it to decide,
//! see [`Frames::grant`](super::Frames::grant).

use std::sync::Arc;
use std::time::Instant;

use lean_dom::NodeId;
use lean_js::BlobData;
use lean_style::Url;

use super::group::TOP;
use super::{rules_of, Inline, Seat, Step};
use crate::script_host::Services;
use crate::security::PageSecurity;
use crate::session::Navigation;

/// Who is led elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Whom {
    Window(u32),
    /// The frame of an element in a document. It has no number yet if script has
    /// just made it.
    Within(u32, NodeId),
}

/// A document leads another one elsewhere, and may do so.
pub(crate) struct Lead {
    pub(super) whom: Whom,
    /// Its initiator is the document that asks.
    pub(super) to: Navigation,
    pub(super) step: Step,
    /// When, see [`Group::tick`](super::Group::tick).
    pub(super) at: u64,
    /// See [`Wish::by`](super::Wish::by).
    pub(super) by: Option<u64>,
    /// It is to a `blob:` URL.
    pub(super) made: Option<Made>,
}

impl Lead {
    /// The same to what the document has made under a `blob:` URL.
    pub fn to_made(self, services: &Services, url: Url, data: BlobData) -> Lead {
        let maker = rules_of(services, &data).unwrap_or_else(|| services.page.security.clone());
        Lead { made: Some(Made { maker, inline: Some(Arc::new(Inline::Blob(url, Arc::new(data)))) }), ..self }
    }
}

/// What a document has made itself and leads its own frame to. By the standard
/// it belongs to who has made the URL, wherever it is shown; so only that one
/// is asked for it, and nobody else can lead there.
pub(super) struct Made {
    /// The document, or what holds for the worker of it that has made it.
    pub maker: Arc<PageSecurity>,
    /// `None` if the document knows no such URL.
    pub inline: Option<Arc<Inline>>,
}

/// A document that wants to lead another one elsewhere.
pub(crate) struct Asker<'a> {
    page: &'a PageSecurity,
    seat: &'a Seat,
    /// The user has just done something in it.
    touched: Option<Instant>,
    /// Script of an empty document in it asks, for which the user has done
    /// nothing.
    empty: bool,
}

impl<'a> Asker<'a> {
    pub fn of(services: &'a Services) -> Asker<'a> {
        Asker { page: &services.page.security, seat: &services.frames.seat, touched: services.just_touched(), empty: false }
    }

    /// For the script of an empty document in that one.
    pub fn within(services: &'a Services) -> Asker<'a> {
        Asker { touched: None, empty: true, ..Asker::of(services) }
    }

    /// Whether it may. `needs_touch` is for a sandbox that only the script
    /// engine knows.
    pub fn may_lead(&self, whom: Whom, needs_touch: bool) -> bool {
        let (group, me) = (&self.seat.group, self.seat.me);
        let boxed = self.page.is_boxed();
        let may = match whom {
            Whom::Window(id) if id == me && !self.empty => true,
            Whom::Window(TOP) => {
                let touched = self.touched.is_some();
                self.page.may_leave_page(touched) && (touched || !needs_touch)
            },
            Whom::Window(id) => group.may_lead(me, id, boxed),
            Whom::Within(around, _) => around == me || group.may_lead(me, around, boxed),
        };
        if !may {
            self.page.warn("a frame may not lead that one, or the page around it, elsewhere".into());
        }
        may
    }

    /// The lead, if it may. A document that is not there any more, or is just
    /// saying its last words, leads nobody.
    pub fn lead(&self, whom: Whom, mut to: Navigation, step: Step, needs_touch: bool) -> Option<Lead> {
        to.touched = to.touched.filter(|_| !self.empty).or(self.touched);
        if !self.may_lead(whom, needs_touch) {
            return None;
        }
        let group = &self.seat.group;
        if !group.is_there(self.seat.me, self.seat.document) {
            return None;
        }
        let by = match whom {
            Whom::Window(id) if id != TOP => group.inside(self.seat.me, self.seat.document, id),
            _ => None,
        };
        (by != Some(0)).then(|| Lead { whom, to, step, at: group.tick(), by, made: None })
    }
}
