//! The menu bar over a window that has the screen for itself.
//!
//! It is hidden there, and comes with the bar of the window when the pointer touches the top of
//! the screen. Both lie over what the window has at its top. AppKit moves only bars that are its
//! own out of the way, so the window has to know how much of it is covered. All of this follows
//! from where the pointer is, the same as with the system.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, MainThreadMarker};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// `NSWindowStyleMaskTitled`.
const TITLED: usize = 1;
/// So near to its edge the pointer touches the screen, in points.
const EDGE: f64 = 1.5;
/// More than the bars of any display have.
const MOST: f64 = 120.0;

/// Where things are, in points from the bottom left of the first display.
struct Places {
    pointer: CGPoint,
    screen: CGRect,
    window: CGRect,
    menu_bar: f64,
    title: f64,
}

/// How much of the top of the window is covered. `was` tells whether some of it is already: it
/// stays so while the pointer is no lower than the `rows` of the window that were moved down.
fn covered(at: &Places, was: bool, rows: f64) -> f64 {
    let top = |r: &CGRect| r.origin.y + r.size.height;
    let (left, right) = (at.screen.origin.x, at.screen.origin.x + at.screen.size.width);
    // Beside a camera the window begins below the menu bar.
    let by_menu = (top(&at.window) - (top(&at.screen) - at.menu_bar)).clamp(0.0, at.menu_bar.max(0.0));
    let all = by_menu + at.title.max(0.0);
    let end = if was { top(&at.window) - all - rows } else { top(&at.screen) - EDGE };
    let inside = (left..=right).contains(&at.pointer.x) && at.pointer.y >= end && at.pointer.y <= top(&at.screen) + EDGE;
    if inside && all <= MOST { all } else { 0.0 }
}

/// How many points at the top of this window, which fills a screen, are covered by the bars of
/// the system. `was` is what this has said last, and `rows` the height of what the user goes to
/// there. 0 if it cannot be known. For the main thread.
pub fn covered_by_menu_bar(window: &impl HasWindowHandle, was: f64, rows: f64) -> f64 {
    let places = || {
        MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
        // SAFETY: the handle is one of a window that lives, so this is its `NSView`. The rest are
        // getters on the main thread, with the points and rectangles that AppKit has by the
        // names `NSPoint` and `NSRect`, and what may be missing is asked for as such.
        unsafe {
            let view: &AnyObject = handle.ns_view.cast().as_ref();
            let window: Option<Retained<AnyObject>> = msg_send![view, window];
            let window = window?;
            let screen: Option<Retained<AnyObject>> = msg_send![&*window, screen];
            let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
            let menu: Option<Retained<AnyObject>> = msg_send![&*app, mainMenu];
            let content = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(100.0, 100.0));
            let framed: CGRect = msg_send![class!(NSWindow), frameRectForContentRect: content, styleMask: TITLED];
            Some(Places {
                pointer: msg_send![class!(NSEvent), mouseLocation],
                screen: msg_send![&*screen?, frame],
                window: msg_send![&*window, frame],
                menu_bar: msg_send![&*menu?, menuBarHeight],
                title: framed.size.height - content.size.height,
            })
        }
    };
    places().map_or(0.0, |at| covered(&at, was > 0.0, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64, y: f64, window_height: f64) -> Places {
        let area = |h| CGRect::new(CGPoint::new(100.0, 0.0), CGSize::new(1000.0, h));
        Places { pointer: CGPoint::new(x, y), screen: area(800.0), window: area(window_height), menu_bar: 30.0, title: 28.0 }
    }

    #[test]
    fn the_bars_come_at_the_edge_and_go_below_the_tabs() {
        assert_eq!(covered(&at(500.0, 800.0, 800.0), false, 80.0), 58.0);
        assert_eq!(covered(&at(500.0, 790.0, 800.0), false, 80.0), 0.0);
        // On the tabs, which are below the bars now, and then on the page.
        assert_eq!(covered(&at(500.0, 670.0, 800.0), true, 80.0), 58.0);
        assert_eq!(covered(&at(500.0, 660.0, 800.0), true, 80.0), 0.0);
        // On the next display.
        assert_eq!(covered(&at(50.0, 800.0, 800.0), true, 80.0), 0.0);
        assert_eq!(covered(&at(500.0, 900.0, 800.0), true, 80.0), 0.0);
    }

    #[test]
    fn a_menu_bar_beside_the_camera_covers_nothing() {
        assert_eq!(covered(&at(500.0, 800.0, 770.0), false, 80.0), 28.0);
        let odd = Places { menu_bar: f64::NAN, ..at(500.0, 800.0, 800.0) };
        assert_eq!(covered(&odd, false, 80.0), 0.0);
        let large = Places { menu_bar: 1e9, ..at(500.0, 800.0, 800.0) };
        assert_eq!(covered(&large, false, 80.0), 0.0);
    }
}
