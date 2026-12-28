//! Stand-ins for windows that live in another runtime.
//!
//! Script sees one as it sees the window of a frame of another origin, through
//! a view of `prelude_frames.js`: `postMessage`, `closed`, `length`, `parent`,
//! `top` and `location` for navigating it, nothing else. There is no document
//! and no context, only an entry in a table. What happens to it goes to the
//! host of the document whose script it is, see
//! [`JsHost::post_to_remote`](crate::JsHost::post_to_remote) and
//! [`JsHost::navigate_remote`](crate::JsHost::navigate_remote).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use lean_dom::{atoms, NodeId};

use crate::error::{JsError, JsErrorKind};
use crate::event_loop;
use crate::frames::{is_shown, FrameId, Frames, Posted};
use crate::messages::{self, Packet};
use crate::runtime::JsRuntime;
use crate::state::Shared;

pub(crate) struct Remote {
    pub parent: u32,
    /// The `<iframe>`; none for a window above the page.
    pub element: Option<NodeId>,
    pub name: String,
    pub length: u32,
}

/// The table of a page.
#[derive(Default)]
pub(crate) struct Remotes {
    all: RefCell<BTreeMap<u32, Remote>>,
    /// The parent of the page, or 0.
    above: Cell<u32>,
}

impl Remotes {
    pub fn add(&self, id: u32, remote: Remote) {
        self.all.borrow_mut().insert(id, remote);
    }

    pub fn is_empty(&self) -> bool {
        self.all.borrow().is_empty()
    }

    pub fn len(&self) -> usize {
        self.all.borrow().len()
    }

    /// The number of the window that `parent` is in the page, if it is not the
    /// page itself.
    pub fn above(&self) -> Option<u32> {
        Some(self.above.get()).filter(|&id| id != 0)
    }

    pub fn of(&self, parent: u32, element: NodeId) -> Option<u32> {
        let all = self.all.borrow();
        let mut found = all
            .iter()
            .filter(|(_, r)| r.parent == parent && r.element == Some(element));
        found.next().map(|(&id, _)| id)
    }

    /// Those in a document, with their elements.
    pub fn children(&self, parent: u32) -> Vec<(u32, NodeId)> {
        let all = self.all.borrow();
        let found = all.iter().filter(|(_, r)| r.parent == parent);
        found.filter_map(|(&id, r)| Some((id, r.element?))).collect()
    }

    pub fn is_named(&self, id: u32, name: &str) -> bool {
        self.all.borrow().get(&id).is_some_and(|r| r.name == name)
    }

    pub fn clear(&self) {
        self.all.borrow_mut().clear();
    }

    /// The parent and the number of frames of a window that is still there.
    pub fn look(&self, frames: &Frames, id: u32) -> Option<(u32, u32)> {
        let (parent, element, length) = {
            let all = self.all.borrow();
            let r = all.get(&id)?;
            (r.parent, r.element, r.length)
        };
        let Some(element) = element else {
            return Some((parent, length));
        };
        let above = frames.get(parent)?;
        let shown = above.state.borrow_mut().is_connected(element);
        (shown && is_shown(frames, &above)).then_some((parent, length))
    }
}

/// A message between windows of different runtimes. It may go to another
/// thread.
pub struct WindowMessage {
    pub(crate) packet: Packet,
    pub(crate) origin: String,
    /// `*`, or the origin that the receiver must have.
    pub(crate) target: String,
}

impl WindowMessage {
    /// The origin of the sender: `null` if it is opaque.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// How much memory it takes on its way.
    pub fn bytes(&self) -> usize {
        self.packet.bytes()
    }
}

impl std::fmt::Debug for WindowMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowMessage")
            .field("origin", &self.origin)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// Stand-ins for windows of other runtimes.
impl JsRuntime {
    /// Gives an `<iframe>` of a document a stand-in for a frame that lives in
    /// another runtime. For script it is the window of a frame of another
    /// origin. It costs an entry in a table, and about 5 KB more once script
    /// looks at it. Like a frame it lasts until
    /// [`JsRuntime::drop_remote_frame`] or until the document is replaced.
    ///
    /// # Errors
    ///
    /// If there is no such parent or element, the element has a frame, or there
    /// are [too many](crate::JsLimits::frames).
    pub fn create_remote_frame(
        &mut self,
        parent: FrameId,
        element: NodeId,
    ) -> Result<FrameId, JsError> {
        let refuse = |why: &str| Err(JsError::new(JsErrorKind::Config, why));
        let frames = self.frames();
        let Some(above) = frames.get(parent.0) else {
            return refuse("there is no such parent frame");
        };
        if frames.len() + frames.remotes.len() > above.limits.frames {
            return refuse("the page has too many frames");
        }
        if frames.of(parent.0, element).is_some() || frames.remotes.of(parent.0, element).is_some()
        {
            return refuse("the element has a frame already");
        }
        let name = {
            let state = &mut *above.state.borrow_mut();
            let tag = state
                .doc
                .tag(element)
                .filter(|_| state.doc.is_alive(element));
            let holds = [atoms::IFRAME, atoms::FRAME, atoms::OBJECT, atoms::EMBED];
            if !tag.is_some_and(|t| holds.contains(&t)) {
                return refuse("there is no such element");
            }
            state.kept.insert(element);
            state
                .doc
                .attr(element, atoms::NAME)
                .unwrap_or("")
                .to_owned()
        };
        let remote = Remote {
            parent: parent.0,
            element: Some(element),
            name,
            length: 0,
        };
        Ok(FrameId(frames.add_remote(remote)))
    }

    /// Says that the page of this runtime is itself a frame of a page in
    /// another one: `parent` and `top` become stand-ins. They are the same
    /// window if `top` is false, else there are others between them. Returns
    /// them as `(parent, top)`. Call it before any script runs.
    pub fn set_remote_parent(&mut self, top: bool) -> (FrameId, FrameId) {
        let frames = self.frames();
        let above = |parent: Option<u32>| {
            let id = frames.add_remote(Remote {
                parent: parent.unwrap_or(0),
                element: None,
                name: String::new(),
                length: 1,
            });
            if parent.is_none() {
                // The topmost window is its own parent.
                if let Some(r) = frames.remotes.all.borrow_mut().get_mut(&id) {
                    r.parent = id;
                }
            }
            id
        };
        let topmost = above(None);
        let parent = if top { above(Some(topmost)) } else { topmost };
        frames.remotes.above.set(parent);
        (FrameId(parent), FrameId(topmost))
    }

    /// Ends a stand-in: `closed` is true from now on. Returns whether there was
    /// one.
    pub fn drop_remote_frame(&mut self, id: FrameId) -> bool {
        let frames = self.frames();
        let Some(gone) = frames.remotes.all.borrow_mut().remove(&id.0) else {
            return false;
        };
        if let (Some(element), Some(above)) = (gone.element, frames.get(gone.parent)) {
            self.with_shared(above, |js| js.unpin_node(element));
        }
        true
    }

    /// The stand-in of an `<iframe>` in the document of `parent`.
    pub fn remote_frame_of(&self, parent: FrameId, element: NodeId) -> Option<FrameId> {
        self.frames().remotes.of(parent.0, element).map(FrameId)
    }

    /// Sets the `length` of a stand-in: how many frames its document has.
    pub fn set_remote_length(&mut self, id: FrameId, length: u32) {
        if let Some(r) = self.frames().remotes.all.borrow_mut().get_mut(&id.0) {
            r.length = length;
        }
    }

    /// A message that [`JsHost::post_to_remote`](crate::JsHost::post_to_remote)
    /// got in another runtime arrives at the document. `source` is the stand-in
    /// of the sender here, for `event.source`. Returns false if it was dropped:
    /// it was for another origin, no script ran here yet, or there are too many.
    pub fn deliver_message(&mut self, message: WindowMessage, source: Option<FrameId>) -> bool {
        let WindowMessage {
            packet,
            origin,
            target,
        } = message;
        let shared = self.current();
        if target != "*" && (target == "null" || target != shared.origin().text()) {
            return false;
        }
        let source = source.map(|id| id.0);
        self.with_scope(|scope| {
            queue(
                scope,
                &shared,
                || Posted {
                    packet,
                    origin,
                    source,
                },
            )
        })
    }
}

/// Queues the task that delivers a message to a window.
pub(crate) fn queue(
    scope: &mut v8::PinScope,
    target: &Shared,
    message: impl FnOnce() -> Posted,
) -> bool {
    let hook = target.state.borrow().hooks.receive.clone();
    let Some(function) = hook.filter(|_| target.is_realised()) else {
        return false;
    };
    let queues = &mut *target.queues.borrow_mut();
    if queues.tasks.len() >= target.limits.timers {
        return false;
    }
    let kind: v8::Local<v8::Value> =
        v8::Integer::new(scope, messages::Event::Window as i32).into();
    queues.tasks.push_back(event_loop::Call {
        function,
        args: vec![v8::Global::new(scope, kind)],
        from: None,
    });
    target.place.posted.borrow_mut().push_back(message());
    true
}

/// Whether `home` may navigate a stand-in: `Ok(true)` if only after an action
/// of the user.
pub(crate) fn may_navigate(frames: &Frames, home: &Rc<Shared>, id: u32) -> Result<bool, ()> {
    let sandbox = home.place.sandbox.get();
    let Some((parent, _)) = frames.remotes.look(frames, id) else {
        return Err(());
    };
    let element = {
        let all = frames.remotes.all.borrow();
        all.get(&id).and_then(|r| r.element)
    };
    if element.is_none() {
        // Of the windows above, only the topmost.
        return match sandbox {
            _ if parent != id => Err(()),
            None => Ok(false),
            Some(s) if s.top_navigation => Ok(false),
            Some(s) if s.top_navigation_by_user => Ok(true),
            Some(_) => Err(()),
        };
    }
    let mut at = frames.get(parent);
    while let Some(above) = at {
        if Rc::ptr_eq(&above, home) || (sandbox.is_none() && above.same_origin(home)) {
            return Ok(false);
        }
        at = above
            .place
            .element
            .and_then(|_| frames.get(above.place.parent));
    }
    Err(())
}
