//! Only the installed application can offer to handle links.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, sel, MainThreadMarker};

use super::{push, string, text_of, AppEvent};
use block2::RcBlock;

fn application_url() -> Option<(Retained<AnyObject>, Retained<AnyObject>)> {
    MainThreadMarker::new()?;
    // SAFETY: getters of NSBundle and NSWorkspace on the main thread.
    unsafe {
        let bundle: Retained<AnyObject> = msg_send![class!(NSBundle), mainBundle];
        let id: Option<Retained<AnyObject>> = msg_send![&*bundle, bundleIdentifier];
        if text_of(&*id?)? != "de.aiity.leanium" {
            return None;
        }
        let url: Retained<AnyObject> = msg_send![&*bundle, bundleURL];
        let space: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let can: bool = msg_send![&*space, respondsToSelector: sel!(setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:)];
        can.then_some((space, url))
    }
}

fn handles(space: &AnyObject, app: &AnyObject, scheme: &str) -> bool {
    // SAFETY: resolves a fixed URL through Launch Services without opening it.
    unsafe {
        let link: Retained<AnyObject> = msg_send![class!(NSURL), URLWithString: &*string(&format!("{scheme}://example.invalid/"))];
        let handler: Option<Retained<AnyObject>> =
            msg_send![space, URLForApplicationToOpenURL: &*link];
        handler.is_some_and(|url| msg_send![app, isEqual: &*url])
    }
}

/// Whether this app handles both web schemes, or None outside the app.
pub fn default_browser() -> Option<bool> {
    let (space, app) = application_url()?;
    Some(handles(&space, &app, "https") && handles(&space, &app, "http"))
}

fn missing_scheme(https: bool, http: bool, check_http: bool) -> Option<&'static str> {
    match (https, http, check_http) {
        (false, _, false) => Some("https"),
        (true, false, _) => Some("http"),
        _ => None,
    }
}

/// Asks macOS after a button press. Only continue with HTTP after HTTPS succeeded.
pub fn request_default_browser(check_http: bool) {
    let Some((space, app)) = application_url() else {
        return;
    };
    let Some(missing) = missing_scheme(
        handles(&space, &app, "https"),
        handles(&space, &app, "http"),
        check_http,
    ) else {
        return;
    };
    let scheme = string(missing);
    let done = RcBlock::new(move |error: *mut AnyObject| {
        push(AppEvent::DefaultAnswered {
            check_http: missing == "https" && error.is_null(),
        });
    });
    // SAFETY: available since macOS 12 (checked above). AppKit copies the
    // completion block, which only queues a value and may run on any thread.
    unsafe {
        let _: () = msg_send![&*space, setDefaultApplicationAtURL: &*app, toOpenURLsWithScheme: &*scheme, completionHandler: &*done];
    }
}

#[test]
fn the_second_request_never_repeats_a_prompt() {
    assert_eq!(missing_scheme(false, false, false), Some("https"));
    assert_eq!(missing_scheme(false, false, true), None);
    assert_eq!(missing_scheme(true, false, true), Some("http"));
    assert_eq!(missing_scheme(true, true, true), None);
    assert_eq!(missing_scheme(true, true, false), None);
}
