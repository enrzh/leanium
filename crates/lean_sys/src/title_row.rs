//! The buttons that macOS puts into a window, in a row that the program draws itself.
//!
//! They stay those of the system: only their height in the window changes. AppKit puts them
//! back whenever it lays out the frame of the window, so each one is watched and moved again
//! at once. In full screen they belong to the bar that slides in, and are left alone.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{class, ffi, msg_send, sel, MainThreadMarker};
use objc2_core_foundation::{CGPoint, CGRect};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::mac_app::{string, text_of};

/// `NSWindowStyleMaskFullScreen`.
const FULL_SCREEN: usize = 1 << 14;
/// `NSEventTypeLeftMouseDown`.
const LEFT_DOWN: usize = 1;
/// Movements that are none.
const NEAR: f64 = 0.1;

/// What a double click on the bar of a window does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowAction {
    /// As the green button with Option.
    Zoom,
    /// Into the Dock.
    Minimize,
    /// Nothing.
    None,
}

/// Close, minimize and full screen of a window, held in the middle of a row at its top until
/// this is dropped.
pub struct TitleButtons {
    buttons: Vec<Retained<AnyObject>>,
    observers: Vec<Retained<AnyObject>>,
    /// The height of the row, in points.
    row: f64,
}

fn center() -> Retained<AnyObject> {
    // SAFETY: the one that every program has.
    unsafe { msg_send![class!(NSNotificationCenter), defaultCenter] }
}

/// The origin of a button of this height whose middle is at `middle`, on a whole pixel.
fn origin(middle: f64, height: f64, scale: f64) -> f64 {
    let scale = if scale >= 1.0 { scale } else { 1.0 };
    ((middle - height / 2.0) * scale).round() / scale
}

/// Moves a button to the middle of the row.
fn place(button: &AnyObject, row: f64) {
    // SAFETY: getters and a setter of a live button and what it is in, on the main thread; a
    // point and a rectangle are what AppKit has by the names `NSPoint` and `NSRect`.
    unsafe {
        let window: Option<Retained<AnyObject>> = msg_send![button, window];
        let holder: Option<Retained<AnyObject>> = msg_send![button, superview];
        let (Some(window), Some(holder)) = (window, holder) else { return };
        let mask: usize = msg_send![&*window, styleMask];
        if mask & FULL_SCREEN != 0 {
            return;
        }
        let whole: CGRect = msg_send![&*window, frame];
        let scale: f64 = msg_send![&*window, backingScaleFactor];
        let is: CGRect = msg_send![button, frame];
        let none: Option<&AnyObject> = None;
        let middle: CGPoint = msg_send![&*holder, convertPoint: CGPoint::new(0.0, whole.size.height - row / 2.0), fromView: none];
        let y = origin(middle.y, is.size.height, scale);
        if (y - is.origin.y).abs() > NEAR {
            let _: () = msg_send![button, setFrameOrigin: CGPoint::new(is.origin.x, y)];
        }
    }
}

/// What buttons from `from` to `to` take of a window at its left and at its right, with as much
/// behind them as there is before them.
fn taken(from: f64, to: f64, width: f64) -> (f64, f64) {
    if from > to {
        (0.0, 0.0)
    } else if from + to <= width {
        (to + from.max(0.0), 0.0)
    } else {
        // Where people read from the right, they are there.
        (0.0, width - from + (width - to).max(0.0))
    }
}

/// `mouseDownCanMoveWindow` of the view.
extern "C-unwind" fn stays(_: &AnyObject, _: Sel) -> Bool {
    Bool::NO
}

impl TitleButtons {
    /// For a window whose contents reach up to its top, before it is shown. `row` is the height
    /// of the row in points. The contents get every press in the row from now on: AppKit would
    /// take those for the ones on its own bar and move the window. `None` if this is not the
    /// main thread or there are no such buttons.
    pub fn new(window: &impl HasWindowHandle, row: f64) -> Option<TitleButtons> {
        MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
        // SAFETY: the handle is one of a window that lives, so this is its `NSView`.
        let view: &AnyObject = unsafe { handle.ns_view.cast().as_ref() };
        let class = (view.class() as *const AnyClass).cast_mut();
        let answer: extern "C-unwind" fn(&AnyObject, Sel) -> Bool = stays;
        // SAFETY: the class is that of a live object. The function takes the receiver and the
        // selector and returns a `BOOL`, as the type string says and as this method does; a
        // method that the class has itself is left as it is.
        unsafe {
            ffi::class_addMethod(
                class,
                sel!(mouseDownCanMoveWindow),
                std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> Bool, Imp>(answer),
                c"B@:".as_ptr(),
            );
        }
        // SAFETY: getters of the view and its window; 0, 1 and 2 are `NSWindowCloseButton`,
        // `NSWindowMiniaturizeButton` and `NSWindowZoomButton`.
        let buttons: Vec<Retained<AnyObject>> = unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![view, window];
            let window = window?;
            let button = |kind: usize| -> Option<Retained<AnyObject>> { msg_send![&*window, standardWindowButton: kind] };
            (0..3).filter_map(button).collect()
        };
        if buttons.is_empty() {
            return None;
        }
        let name = string("NSViewFrameDidChangeNotification");
        let mut observers = Vec::new();
        for button in &buttons {
            let its = button.clone();
            let moved = RcBlock::new(move |_: NonNull<AnyObject>| place(&its, row));
            // SAFETY: a setter of the button, and a method that takes a name, an object, no
            // queue, so that it calls at once and on this thread, and a block with one object
            // as its argument, which it copies. It returns what `drop` hands back.
            unsafe {
                let _: () = msg_send![&**button, setPostsFrameChangedNotifications: true];
                let queue: Option<&AnyObject> = None;
                let observer: Retained<AnyObject> =
                    msg_send![&*center(), addObserverForName: &*name, object: &**button, queue: queue, usingBlock: &*moved];
                observers.push(observer);
            }
        }
        let all = TitleButtons { buttons, observers, row };
        all.place();
        Some(all)
    }

    /// Puts them where they belong, unless they are there: after full screen nobody tells.
    pub fn place(&self) {
        self.buttons.iter().for_each(|b| place(b, self.row));
    }

    /// What they take at the left and at the right end of the row, in points, with a gap.
    pub fn taken(&self) -> (f64, f64) {
        let (mut from, mut to, mut width) = (f64::MAX, f64::MIN, 0.0);
        for button in &self.buttons {
            // SAFETY: getters of live objects on the main thread, as in `place`.
            unsafe {
                let window: Option<Retained<AnyObject>> = msg_send![&**button, window];
                let holder: Option<Retained<AnyObject>> = msg_send![&**button, superview];
                let (Some(window), Some(holder)) = (window, holder) else { continue };
                let whole: CGRect = msg_send![&*window, frame];
                let frame: CGRect = msg_send![&**button, frame];
                let none: Option<&AnyObject> = None;
                let is: CGRect = msg_send![&*holder, convertRect: frame, toView: none];
                width = whole.size.width;
                from = is.origin.x.min(from);
                to = (is.origin.x + is.size.width).max(to);
            }
        }
        taken(from, to, width)
    }
}

impl Drop for TitleButtons {
    fn drop(&mut self) {
        let center = center();
        for observer in &self.observers {
            // SAFETY: each is what adding it has returned, and is removed once.
            let _: () = unsafe { msg_send![&*center, removeObserver: &**observer] };
        }
    }
}

/// Has the system write nothing down about a window: it would keep its title, and what it looked
/// like, to open it again. Returns false if there is none.
pub fn keep_no_state(window: &impl HasWindowHandle) -> bool {
    if MainThreadMarker::new().is_none() {
        return false;
    }
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return false };
    // SAFETY: the handle is one of a window that lives, so this is its `NSView`; a getter of that
    // and a setter of the window it is in, on the main thread.
    unsafe {
        let view: &AnyObject = handle.ns_view.cast().as_ref();
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        let Some(window) = window else { return false };
        let _: () = msg_send![&*window, setRestorable: false];
    }
    true
}

/// How often the primary button went down in a row, while that is worked on: 2 for a double
/// click, with the time and distance that the user has set. 0 if it is something else.
pub fn click_count() -> usize {
    if MainThreadMarker::new().is_none() {
        return 0;
    }
    // SAFETY: getters of the one application object and of the event it is at, which has a
    // count as it is one of the pointer.
    unsafe {
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let event: Option<Retained<AnyObject>> = msg_send![&*app, currentEvent];
        let Some(event) = event else { return 0 };
        let kind: usize = msg_send![&*event, type];
        if kind != LEFT_DOWN {
            return 0;
        }
        let count: isize = msg_send![&*event, clickCount];
        count.max(0).unsigned_abs()
    }
}

fn action_of(setting: Option<&str>) -> RowAction {
    match setting {
        Some("Minimize") => RowAction::Minimize,
        Some("None") => RowAction::None,
        // Also for the newer "Fill", which has no way for programs.
        _ => RowAction::Zoom,
    }
}

/// What the user has set for a double click on the bar of a window.
pub fn double_click_action() -> RowAction {
    // SAFETY: a getter of the settings, which takes a string and returns one or null.
    let value: Option<Retained<AnyObject>> = unsafe {
        let settings: Retained<AnyObject> = msg_send![class!(NSUserDefaults), standardUserDefaults];
        msg_send![&*settings, stringForKey: &*string("AppleActionOnDoubleClick")]
    };
    action_of(value.and_then(|v| text_of(&v)).as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_stand_in_the_middle() {
        // A row of 34 points at the top of a window of 800, on both kinds of screens.
        assert_eq!(origin(783.0, 14.0, 2.0), 776.0);
        assert_eq!((origin(783.0, 15.0, 2.0), origin(783.0, 15.0, 1.0)), (775.5, 776.0));
        assert_eq!(origin(783.0, 14.0, 0.0), 776.0);
    }

    #[test]
    fn they_take_one_end() {
        assert_eq!(taken(9.0, 69.0, 1000.0), (78.0, 0.0));
        assert_eq!(taken(931.0, 991.0, 1000.0), (0.0, 78.0));
        assert_eq!(taken(f64::MAX, f64::MIN, 0.0), (0.0, 0.0));
    }

    #[test]
    fn the_setting_of_the_system() {
        assert_eq!(["Minimize", "None", "Maximize", "Fill"].map(|s| action_of(Some(s))), [RowAction::Minimize, RowAction::None, RowAction::Zoom, RowAction::Zoom]);
        assert_eq!(action_of(None), RowAction::Zoom);
    }
}
