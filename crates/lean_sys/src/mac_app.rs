//! What macOS sends an application: addresses and files to open, and the items
//! of the menu bar. It only collects them; the window takes them when it is
//! woken.
//!
//! The window library has its own application delegate and insists on it, so
//! the three methods needed are added to its class instead of replacing it.

pub(crate) mod services;

use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{class, ffi, msg_send, sel, MainThreadMarker};

/// Something the system asks of the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppEvent {
    /// An `http`, `https` or `file` URL to open.
    Open(String),
    /// Show the bookmark manager.
    Bookmarks,
    /// The system answered the request for a default browser.
    DefaultAnswered {
        /// HTTPS succeeded and HTTP may still need registration.
        check_http: bool,
    },
    /// A menu item: the shortcut with the Command key that means the same.
    Shortcut {
        /// The key.
        key: char,
        /// With Shift.
        shift: bool,
    },
    /// Quit, from the menu of the application. From the Dock, or because the
    /// session ends, only after [`ask_before_quitting`].
    Quit,
}

/// Nobody takes more than these, and more are dropped.
const MOST_WAITING: usize = 64;
/// The longest URL that is taken.
const LONGEST_URL: usize = 64 * 1024;
/// Added to the tag of a menu item that means Shift, too.
const SHIFTED: isize = 1 << 24;
/// The tag of Quit.
const QUIT: isize = 1 << 25;
const BOOKMARKS: isize = QUIT + 1;

const SHIFT_MASK: usize = 1 << 17;
const COMMAND_MASK: usize = 1 << 20;
/// `NSTerminateCancel` and `NSTerminateNow`
const STAY: usize = 0;
const END: usize = 1;
/// `NSUTF8StringEncoding`
const UTF8: usize = 4;

static WAITING: Mutex<VecDeque<AppEvent>> = Mutex::new(VecDeque::new());
/// Somebody wants to be asked before the application ends.
static ASKS: AtomicBool = AtomicBool::new(false);
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

fn waiting() -> MutexGuard<'static, VecDeque<AppEvent>> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

fn push(event: AppEvent) {
    {
        let mut queue = waiting();
        if queue.len() >= MOST_WAITING {
            return;
        }
        queue.push_back(event);
    }
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// Wakes the window, if it wants that.
pub(crate) fn wake() {
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// What has come since the last call.
pub fn take_app_events() -> Vec<AppEvent> {
    waiting().drain(..).collect()
}

/// Whether there is something to open.
pub fn has_url_to_open() -> bool {
    waiting().iter().any(|e| matches!(e, AppEvent::Open(_)))
}

/// Whether the end of the session and Quit in the Dock are to come as
/// [`AppEvent::Quit`]. The system is then told that the application stays, which
/// also stops the user from logging out: it is over a moment later if nobody
/// minds, and the user has to log out again. Without it the application ends at
/// once.
pub fn ask_before_quitting(ask: bool) {
    ASKS.store(ask, Ordering::Relaxed);
}

/// The answer to the system, and what comes of it.
fn end_or(ask: bool) -> (usize, Option<AppEvent>) {
    if ask { (STAY, Some(AppEvent::Quit)) } else { (END, None) }
}

fn accepted(url: &str) -> bool {
    url.len() <= LONGEST_URL
        && ["http:", "https:", "file:"].iter().any(|s| {
            url.get(..s.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(s))
        })
}

fn shortcut_of(tag: isize) -> Option<AppEvent> {
    if tag == BOOKMARKS {
        return Some(AppEvent::Bookmarks);
    }
    if tag == QUIT {
        return Some(AppEvent::Quit);
    }
    let key = char::from_u32(u32::try_from(tag & (SHIFTED - 1)).ok()?)?;
    Some(AppEvent::Shortcut {
        key,
        shift: tag & SHIFTED != 0,
    })
}

pub(crate) fn string(text: &str) -> Retained<AnyObject> {
    // SAFETY: `NSString` copies that many bytes of UTF-8 from a live `str`.
    unsafe {
        let empty: Allocated<AnyObject> = msg_send![class!(NSString), alloc];
        msg_send![empty, initWithBytes: text.as_ptr().cast::<std::ffi::c_void>(), length: text.len(), encoding: UTF8]
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    #[allow(clippy::too_many_arguments)]
    fn CFUserNotificationDisplayAlert(
        timeout: f64,
        flags: usize,
        icon: *const c_void,
        sound: *const c_void,
        localization: *const c_void,
        header: *const c_void,
        message: *const c_void,
        default: *const c_void,
        alternate: *const c_void,
        other: *const c_void,
        response: *mut usize,
    ) -> i32;
}

/// Asks the user something before there is a window, and waits for the answer.
/// The first button is the one that Return presses. Returns whether it was the
/// second.
pub fn ask_early(title: &str, text: &str, buttons: [&str; 2]) -> bool {
    const CAUTION: usize = 2;
    const ALTERNATE: usize = 1;
    let texts = [title, text, buttons[0], buttons[1]].map(string);
    let [title, text, first, second] = texts.each_ref().map(|t| Retained::as_ptr(t).cast::<c_void>());
    let none = std::ptr::null();
    let mut answer = 0;
    // SAFETY: an `NSString` is a `CFString`, and these live until the end of
    // this function; everything else may be null. The answer goes into a live
    // variable of the size of `CFOptionFlags`.
    let failed = unsafe {
        CFUserNotificationDisplayAlert(0.0, CAUTION, none, none, none, title, text, first, second, none, &mut answer)
    };
    failed == 0 && answer & 3 == ALTERNATE
}

/// The text of an `NSString` that is not too long to be a URL.
pub(crate) fn text_of(string: &AnyObject) -> Option<String> {
    // SAFETY: an `NSString`; `UTF8String` is terminated by a zero and lives at
    // least as long as the autorelease pool around the caller.
    unsafe {
        let length: usize = msg_send![string, lengthOfBytesUsingEncoding: UTF8];
        if length > LONGEST_URL {
            return None;
        }
        let bytes: *const c_char = msg_send![string, UTF8String];
        if bytes.is_null() {
            return None;
        }
        CStr::from_ptr(bytes).to_str().ok().map(str::to_owned)
    }
}

/// `application:openURLs:` of the delegate.
extern "C-unwind" fn open_urls(_: &AnyObject, _: Sel, _: &AnyObject, urls: &AnyObject) {
    // SAFETY: AppKit hands an `NSArray` of `NSURL`s; the indices are below its
    // count.
    unsafe {
        let count: usize = msg_send![urls, count];
        for i in 0..count.min(MOST_WAITING) {
            let mut url: Retained<AnyObject> = msg_send![urls, objectAtIndex: i];
            let file: bool = msg_send![&*url, isFileURL];
            if file {
                // The Finder may name a file by a number instead of its path.
                let by_path: Option<Retained<AnyObject>> = msg_send![&*url, filePathURL];
                url = by_path.unwrap_or(url);
            }
            let text: Option<Retained<AnyObject>> = msg_send![&*url, absoluteString];
            if let Some(text) = text.and_then(|t| text_of(&t)).filter(|t| accepted(t)) {
                push(AppEvent::Open(text));
            }
        }
    }
}

/// `applicationShouldTerminate:` of the delegate.
extern "C-unwind" fn should_end(_: &AnyObject, _: Sel, _: &AnyObject) -> usize {
    let (answer, event) = end_or(ASKS.load(Ordering::Relaxed));
    if let Some(event) = event {
        push(event);
    }
    answer
}

/// The action of the menu items.
extern "C-unwind" fn menu_item_chosen(_: &AnyObject, _: Sel, item: &AnyObject) {
    // SAFETY: the sender of this action is an `NSMenuItem`.
    let tag: isize = unsafe { msg_send![item, tag] };
    if let Some(event) = shortcut_of(tag) {
        push(event);
    }
}

fn application() -> Retained<AnyObject> {
    // SAFETY: the one application object; callers are on the main thread.
    unsafe { msg_send![class!(NSApplication), sharedApplication] }
}

/// Takes what the system sends from now on; `wake` is called when something has
/// come. Call it on the main thread after the event loop was built, which sets
/// the delegate, and before it runs, or what the application was started to
/// open is lost. Returns whether it worked.
pub fn watch_app(wake: Box<dyn Fn() + Send + Sync>) -> bool {
    if MainThreadMarker::new().is_none() || WAKE.set(wake).is_err() {
        return false;
    }
    let app = application();
    // SAFETY: a getter of the application.
    let delegate: Option<Retained<AnyObject>> = unsafe { msg_send![&*app, delegate] };
    let Some(delegate) = delegate else {
        return false;
    };
    let class = (delegate.class() as *const AnyClass).cast_mut();
    let open: extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &AnyObject) = open_urls;
    let chosen: extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) = menu_item_chosen;
    let ends: extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> usize = should_end;
    // SAFETY: the class is that of a live object. The functions take the
    // receiver, the selector and as many objects as the type strings say and
    // return nothing, or an `NSUInteger` where they say `Q`; a method that
    // exists is left as it is.
    let added = unsafe {
        let opens = ffi::class_addMethod(
            class,
            sel!(application:openURLs:),
            std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &AnyObject), Imp>(
                open,
            ),
            c"v@:@@".as_ptr(),
        );
        let chooses = ffi::class_addMethod(
            class,
            sel!(leaniumMenuItem:),
            std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, &AnyObject), Imp>(chosen),
            c"v@:@".as_ptr(),
        );
        let asks = ffi::class_addMethod(
            class,
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> usize, Imp>(ends),
            c"Q@:@".as_ptr(),
        );
        opens.as_bool() && chooses.as_bool() && asks.as_bool()
    };
    // SAFETY: the same delegate again, so that the application asks anew what it
    // can do. The second call has the standard defaults and a dictionary of two
    // strings: without it AppKit takes a file on the command line as one to
    // open, and it would come twice.
    unsafe {
        let _: () = msg_send![&*app, setDelegate: &*delegate];
        let defaults: Retained<AnyObject> = msg_send![class!(NSUserDefaults), standardUserDefaults];
        let (key, no) = (string("NSTreatUnknownArgumentsAsOpen"), string("NO"));
        let entry: Retained<AnyObject> =
            msg_send![class!(NSDictionary), dictionaryWithObject: &*no, forKey: &*key];
        let _: () = msg_send![&*defaults, registerDefaults: &*entry];
    }
    added
}

mod handlers;
pub use handlers::{default_browser, request_default_browser};

/// An item of a menu: title, key, with Shift.
type Item = (&'static str, char, bool);

const MENUS: [(&str, &[Item]); 5] = [
    (
        "File",
        &[
            ("New Tab", 't', false),
            ("New Window", 'n', false),
            ("New Private Window", 'n', true),
            ("Open File\u{2026}", 'o', false),
            ("Open Location\u{2026}", 'l', false),
            ("Close Tab", 'w', false),
            ("Close Window", 'w', true),
            ("Save Page", 's', false),
            ("Print\u{2026}", 'p', false),
        ],
    ),
    (
        "Edit",
        &[
            ("Undo", 'z', false),
            ("Redo", 'z', true),
            ("Cut", 'x', false),
            ("Copy", 'c', false),
            ("Paste", 'v', false),
            ("Select All", 'a', false),
            ("Find\u{2026}", 'f', false),
            ("Use Selection for Find", 'e', false),
            ("Find Next", 'g', false),
            ("Find Previous", 'g', true),
        ],
    ),
    (
        "View",
        &[
            ("Reload Page", 'r', false),
            ("Reload From Origin", 'r', true),
            ("Actual Size", '0', false),
            ("Zoom In", '+', false),
            ("Zoom Out", '-', false),
            ("Toggle Toolbar in Full Screen", 'f', true),
            ("Downloads", 'j', true),
        ],
    ),
    (
        "History",
        &[
            ("Back", '[', false),
            ("Forward", ']', false),
            ("Reopen Closed Tab", 't', true),
            ("Show All History", 'y', false),
        ],
    ),
    (
        "Bookmarks",
        &[
            ("Bookmark This Page", 'd', false),
            ("Bookmark All Tabs", 'd', true),
            ("Toggle Bookmarks Bar", 'b', true),
        ],
    ),
];

fn menu(title: &str) -> Retained<AnyObject> {
    // SAFETY: a new `NSMenu` with a title.
    unsafe {
        let empty: Allocated<AnyObject> = msg_send![class!(NSMenu), alloc];
        msg_send![empty, initWithTitle: &*string(title)]
    }
}

/// A menu item; `key` is empty if it has none.
fn menu_item(title: &str, action: Option<Sel>, key: &str) -> Retained<AnyObject> {
    // SAFETY: a new `NSMenuItem` with a title, a selector and a string.
    unsafe {
        let empty: Allocated<AnyObject> = msg_send![class!(NSMenuItem), alloc];
        msg_send![empty, initWithTitle: &*string(title), action: action, keyEquivalent: &*string(key)]
    }
}

fn add_menu(bar: &AnyObject, menu: &AnyObject, title: &str) {
    let holder = menu_item(title, None, "");
    // SAFETY: a new item gets the submenu and goes into the bar; all are live
    // menu objects on the main thread.
    unsafe {
        let _: () = msg_send![&*holder, setSubmenu: menu];
        let _: () = msg_send![bar, addItem: &*holder];
    }
}

/// Has Quit in the menu of the application come here, so that pages can be asked
/// first. As the window library has made it, it ends the process at once. For the
/// end of the session and Quit in the Dock there is [`ask_before_quitting`].
fn take_over_quit(bar: &AnyObject, delegate: &AnyObject) {
    // SAFETY: getters of live menu objects on the main thread, with indices
    // below the count, and setters of an item; the delegate, which the target
    // does not own, lives as long as the application.
    unsafe {
        let menus: isize = msg_send![bar, numberOfItems];
        if menus < 1 {
            return;
        }
        let holder: Option<Retained<AnyObject>> = msg_send![bar, itemAtIndex: 0isize];
        let Some(holder) = holder else { return };
        let list: Option<Retained<AnyObject>> = msg_send![&*holder, submenu];
        let Some(list) = list else { return };
        let count: isize = msg_send![&*list, numberOfItems];
        for i in 0..count {
            let item: Option<Retained<AnyObject>> = msg_send![&*list, itemAtIndex: i];
            let Some(item) = item else { continue };
            let action: Option<Sel> = msg_send![&*item, action];
            if action == Some(sel!(terminate:)) {
                let _: () = msg_send![&*item, setTag: QUIT];
                let _: () = msg_send![&*item, setTarget: delegate];
                let _: () = msg_send![&*item, setAction: sel!(leaniumMenuItem:)];
            }
        }
    }
}

/// An item that comes back as [`AppEvent::Shortcut`].
fn shortcut_item(&(name, key, shift): &Item, delegate: &AnyObject) -> Retained<AnyObject> {
    let item = menu_item(name, Some(sel!(leaniumMenuItem:)), key.encode_utf8(&mut [0; 4]));
    let mask = if shift { COMMAND_MASK | SHIFT_MASK } else { COMMAND_MASK };
    let tag = key as isize + if shift { SHIFTED } else { 0 };
    // SAFETY: setters of a menu item; the delegate, which the target does not
    // own, lives as long as the application.
    unsafe {
        let _: () = msg_send![&*item, setKeyEquivalentModifierMask: mask];
        let _: () = msg_send![&*item, setTag: tag];
        let _: () = msg_send![&*item, setTarget: delegate];
    }
    item
}

/// Settings stand in the menu of the application, below About.
fn add_settings(bar: &AnyObject, delegate: &AnyObject) {
    let item = shortcut_item(&("Settings\u{2026}", ',', false), delegate);
    // SAFETY: getters of live menu objects on the main thread; the index is that
    // of an item, or the count.
    unsafe {
        let menus: isize = msg_send![bar, numberOfItems];
        if menus < 1 {
            return;
        }
        let holder: Option<Retained<AnyObject>> = msg_send![bar, itemAtIndex: 0isize];
        let Some(holder) = holder else { return };
        let list: Option<Retained<AnyObject>> = msg_send![&*holder, submenu];
        let Some(list) = list else { return };
        let count: isize = msg_send![&*list, numberOfItems];
        let _: () = msg_send![&*list, insertItem: &*item, atIndex: count.min(1)];
    }
}

/// Adds File, Edit, View, History, Bookmarks and Window to the menu bar, which has the
/// menu of the application with Quit already and gets Settings there. Call it once, on the main thread,
/// after [`watch_app`] and after the application has finished launching.
pub fn add_menus() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let app = application();
    // SAFETY: getters of the application.
    let (bar, delegate): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) =
        unsafe { (msg_send![&*app, mainMenu], msg_send![&*app, delegate]) };
    let (Some(bar), Some(delegate)) = (bar, delegate) else {
        return;
    };
    take_over_quit(&bar, &delegate);
    add_settings(&bar, &delegate);
    let german = crate::languages().first().is_some_and(|s| {
        s.split(['-', '_'])
            .next()
            .is_some_and(|l| l.eq_ignore_ascii_case("de"))
    });
    let local = |en: &'static str, de: &'static str| if german { de } else { en };
    for (kind, items) in MENUS {
        let title = match kind {
            "View" => local(kind, "Darstellung"),
            "Bookmarks" => local(kind, "Lesezeichen"),
            _ => kind,
        };
        let list = menu(title);
        for &(name, key, shift) in items {
            let name = match (key, shift) {
                ('f', true) => local(name, "Symbolleiste im Vollbild ein-/ausblenden"),
                ('e', false) => local(name, "Auswahl für Suche übernehmen"),
                ('d', true) => local(name, "Lesezeichen für alle Tabs erstellen"),
                ('b', true) => local(name, "Lesezeichenleiste ein-/ausblenden"),
                _ => name,
            };
            let item = shortcut_item(&(name, key, shift), &delegate);
            // SAFETY: a new item goes into a live menu, on the main thread.
            let _: () = unsafe { msg_send![&*list, addItem: &*item] };
        }
        if kind == "View" {
            let full = menu_item(
                local("Toggle Full Screen", "Vollbild ein-/ausschalten"),
                Some(sel!(toggleFullScreen:)),
                "f",
            );
            // SAFETY: standard responder action sent to the key window, Control-Command-F.
            unsafe {
                let _: () =
                    msg_send![&*full, setKeyEquivalentModifierMask: COMMAND_MASK | (1usize << 18)];
                let _: () = msg_send![&*list, addItem: &*full];
            }
        }
        if kind == "Bookmarks" {
            let manager = shortcut_item(
                &(local("Bookmark Manager", "Lesezeichenmanager"), 'b', false),
                &delegate,
            );
            // SAFETY: same target as other shortcuts, with Option-Command-B.
            unsafe {
                let _: () = msg_send![&*manager, setKeyEquivalentModifierMask: COMMAND_MASK | (1usize << 19)];
                let _: () = msg_send![&*manager, setTag: BOOKMARKS];
                let _: () = msg_send![&*list, addItem: &*manager];
            }
        }
        if kind == "Edit" {
            services::add(&app, &list);
        }
        add_menu(&bar, &list, title);
    }
    let window = menu("Window");
    let minimize = menu_item("Minimize", Some(sel!(performMiniaturize:)), "m");
    // SAFETY: a standard action without a target goes to the window in front.
    unsafe {
        let _: () = msg_send![&*window, addItem: &*minimize];
        add_menu(&bar, &window, "Window");
        let _: () = msg_send![&*app, setWindowsMenu: &*window];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_waits_only_if_somebody_asks() {
        assert_eq!(end_or(false), (1, None));
        assert_eq!(end_or(true), (0, Some(AppEvent::Quit)));
    }

    #[test]
    fn urls_and_menu_items() {
        assert!(accepted("https://example.test/") && accepted("FILE:///a%20b.html"));
        assert!(!accepted("data:text/html,x") && !accepted("javascript:1") && !accepted("htt"));
        assert!(!accepted(&format!("http://{}", "a".repeat(LONGEST_URL))));
        assert_eq!(
            shortcut_of('r' as isize + SHIFTED),
            Some(AppEvent::Shortcut {
                key: 'r',
                shift: true
            })
        );
        assert_eq!(
            shortcut_of('[' as isize),
            Some(AppEvent::Shortcut {
                key: '[',
                shift: false
            })
        );
        assert_eq!(shortcut_of(BOOKMARKS), Some(AppEvent::Bookmarks));
        assert!(MENUS
            .iter()
            .any(|(title, items)| *title == "View" && items.iter().any(|i| i.1 == 'f' && i.2)));
        assert_eq!(shortcut_of(QUIT), Some(AppEvent::Quit));
        assert_eq!(shortcut_of(0xd800), None);
    }
}
