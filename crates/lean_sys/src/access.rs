//! What macOS asks a window for on behalf of someone who does not see it: VoiceOver, and
//! programs that read the accessibility tree. `accesskit` answers it; this keeps what is
//! unsafe about that here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, MainThreadMarker};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub use accesskit;
use accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate};
use accesskit_macos::SubclassingAdapter;

/// More than these are not kept until the window has taken them.
const MOST_WAITING: usize = 64;

struct Asked {
    asked: Rc<Cell<bool>>,
    wake: Rc<dyn Fn()>,
}

impl ActivationHandler for Asked {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        // It is made when the window is awake, and until then there is nothing.
        self.asked.set(true);
        (self.wake)();
        None
    }
}

struct Wanted {
    wanted: Rc<RefCell<Vec<ActionRequest>>>,
    wake: Rc<dyn Fn()>,
}

impl ActionHandler for Wanted {
    fn do_action(&mut self, request: ActionRequest) {
        let mut wanted = self.wanted.borrow_mut();
        if wanted.len() < MOST_WAITING {
            wanted.push(request);
        }
        drop(wanted);
        (self.wake)();
    }
}

/// The accessibility tree of a window. It costs nothing until somebody asks for it. It has
/// to go before the window does.
pub struct WindowReader {
    services: crate::mac_app::services::Services,
    adapter: SubclassingAdapter,
    asked: Rc<Cell<bool>>,
    wanted: Rc<RefCell<Vec<ActionRequest>>>,
}

impl WindowReader {
    /// For a window that was not shown yet, once, on the main thread. `wake` is called there
    /// when somebody asks or wants something. `None` if the window cannot have one.
    pub fn new(window: &impl HasWindowHandle, wake: impl Fn() + 'static) -> Option<WindowReader> {
        MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
        let view = handle.ns_view;
        // SAFETY: the view lives as long as the window, which is borrowed; `class` takes
        // nothing and returns a class.
        let is_plain = unsafe {
            let object = view.cast::<AnyObject>().as_ref();
            let says: Option<&AnyClass> = msg_send![object, class];
            says.is_some_and(|c| std::ptr::eq(c, object.class()))
        };
        // Something observes it already; `accesskit` would end the program.
        if !is_plain {
            return None;
        }
        let (asked, wanted, wake) = (Rc::<Cell<bool>>::default(), Rc::<RefCell<Vec<_>>>::default(), Rc::new(wake) as Rc<dyn Fn()>);
        let (activation, action) = (Asked { asked: asked.clone(), wake: wake.clone() }, Wanted { wanted: wanted.clone(), wake });
        // SAFETY: a live `NSView`, on the main thread. The adapter keeps it.
        let adapter = unsafe { SubclassingAdapter::new(view.as_ptr(), activation, action) };
        // SAFETY: the adapter retains the view while Services is installed.
        let services = crate::mac_app::services::Services::new(unsafe { view.cast::<AnyObject>().as_ref() });
        Some(WindowReader { services, adapter, asked, wanted })
    }

    /// Publish a changed selection, invalidating any outstanding Service.
    pub fn service_selection(&self, text: &str, editable: bool) {
        self.services.update(text, editable);
    }

    /// Take a replacement from the Service pasteboard once.
    pub fn service_reply(&self) -> Option<String> {
        self.services.take()
    }

    /// Whether somebody has asked for the tree since the window is there.
    pub fn is_asked(&self) -> bool {
        self.asked.get()
    }

    /// What somebody has wanted since the last time.
    pub fn take_wanted(&self) -> Vec<ActionRequest> {
        self.wanted.take()
    }

    /// The tree is this now: all of it.
    pub fn tell(&mut self, tree: TreeUpdate) {
        if let Some(events) = self.adapter.update_if_active(|| tree) {
            events.raise();
        }
    }

    /// The window has the keyboard, or not.
    pub fn set_focused(&mut self, on: bool) {
        if let Some(events) = self.adapter.update_view_focus_state(on) {
            events.raise();
        }
    }
}
