//! UserNotifications owns the requests. Only a live document keeps the
//! receiving end, so a response after navigation or restart is harmless.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel, MainThreadMarker};

use crate::mac_app::{string, text_of, wake};

type Object = Retained<AnyObject>;
type Routes = VecDeque<(String, Weak<AtomicBool>)>;
static ROUTES: Mutex<Routes> = Mutex::new(VecDeque::new());

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {
    static UNNotificationDefaultActionIdentifier: *mut AnyObject;
}

fn take(routes: &mut Routes, id: &str) -> Option<Arc<AtomicBool>> {
    let at = routes.iter().position(|r| r.0 == id)?;
    routes.remove(at)?.1.upgrade()
}

extern "C-unwind" fn clicked(
    _: *mut AnyObject,
    _: Sel,
    _: *mut AnyObject,
    response: *mut AnyObject,
    done: *const Block<dyn Fn()>,
) {
    // SAFETY: UNNotificationResponse and its nonnull properties are alive
    // during the delegate call. Only opening the notification is a click.
    unsafe {
        let action: Object = msg_send![response, actionIdentifier];
        let open: bool =
            msg_send![&*action, isEqualToString: UNNotificationDefaultActionIdentifier];
        if open {
            let note: Object = msg_send![response, notification];
            let request: Object = msg_send![&*note, request];
            let name: Object = msg_send![&*request, identifier];
            if let Some(id) = text_of(&name) {
                let route = take(
                    &mut ROUTES.lock().unwrap_or_else(PoisonError::into_inner),
                    &id,
                );
                if let Some(flag) = route {
                    flag.store(true, Ordering::Release);
                    wake();
                }
            }
        }
        (*done).call(());
    }
}

extern "C-unwind" fn present(
    _: *mut AnyObject,
    _: Sel,
    _: *mut AnyObject,
    _: *mut AnyObject,
    done: *const Block<dyn Fn(usize)>,
) {
    // SAFETY: the foreground completion block takes UNNotificationPresentationOptions.
    unsafe { (*done).call((4,)) }; // Alert
}

fn center() -> Option<Object> {
    let class = AnyClass::get(c"UNUserNotificationCenter")?;
    // SAFETY: the shared center is available to an application bundle.
    unsafe { msg_send![class, currentNotificationCenter] }
}

fn install() -> Option<Object> {
    MainThreadMarker::new()?;
    // SAFETY: NSBundle's identifier is nil for an unbundled executable.
    // Calling currentNotificationCenter there would raise an exception.
    unsafe {
        let bundle: Object = msg_send![class!(NSBundle), mainBundle];
        let id: Option<Object> = msg_send![&*bundle, bundleIdentifier];
        id?;
        let path: Object = msg_send![&*bundle, bundlePath];
        if !text_of(&path)?.ends_with(".app") {
            return None;
        }
    }
    let center = center()?;
    let mut builder = ClassBuilder::new(c"LeaniumNotifications", class!(NSObject))?;
    // SAFETY: the two UNUserNotificationCenterDelegate methods have the
    // signatures above. The center holds a weak reference to the delegate.
    unsafe {
        let click: extern "C-unwind" fn(
            *mut AnyObject,
            Sel,
            *mut AnyObject,
            *mut AnyObject,
            *const Block<dyn Fn()>,
        ) = clicked;
        let show: extern "C-unwind" fn(
            *mut AnyObject,
            Sel,
            *mut AnyObject,
            *mut AnyObject,
            *const Block<dyn Fn(usize)>,
        ) = present;
        builder.add_method(
            sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
            click,
        );
        builder.add_method(
            sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
            show,
        );
        let class = builder.register();
        let delegate: Object = msg_send![class, new];
        let () = msg_send![&*center, setDelegate: &*delegate];
        Some(delegate)
    }
}

fn withdraw(id: &str) {
    take(
        &mut ROUTES.lock().unwrap_or_else(PoisonError::into_inner),
        id,
    );
    let Some(center) = center() else { return };
    // SAFETY: both methods take an NSArray of NSString request identifiers.
    unsafe {
        let ids: Object = msg_send![class!(NSArray), arrayWithObject: &*string(id)];
        let () = msg_send![&*center, removePendingNotificationRequestsWithIdentifiers: &*ids];
        let () = msg_send![&*center, removeDeliveredNotificationsWithIdentifiers: &*ids];
    }
}

struct Request {
    id: String,
    closed: AtomicBool,
    result: Arc<std::sync::OnceLock<bool>>,
}

impl Request {
    fn finish(&self, success: bool) {
        if self.closed.load(Ordering::Acquire) {
            // Close may have raced the asynchronous add.
            withdraw(&self.id);
        } else {
            if !success {
                take(
                    &mut ROUTES.lock().unwrap_or_else(PoisonError::into_inner),
                    &self.id,
                );
            }
            let _ = self.result.set(success);
            wake();
        }
    }
}

fn submit(words: &[String; 3], flag: &Weak<AtomicBool>, state: Arc<Request>) -> Option<()> {
    let center = center()?;
    let content = AnyClass::get(c"UNMutableNotificationContent")?;
    let request = AnyClass::get(c"UNNotificationRequest")?;
    // SAFETY: content and request copy the strings. A nil trigger delivers
    // immediately and the framework copies the completion block.
    unsafe {
        let name = string(&state.id);
        let content: Object = msg_send![content, new];
        let () = msg_send![&*content, setSubtitle: &*string(&words[0])];
        let () = msg_send![&*content, setTitle: &*string(&words[1])];
        let () = msg_send![&*content, setBody: &*string(&words[2])];
        let request: Object = msg_send![request, requestWithIdentifier: &*name, content: &*content, trigger: std::ptr::null::<AnyObject>()];
        {
            let mut routes = ROUTES.lock().unwrap_or_else(PoisonError::into_inner);
            if state.closed.load(Ordering::Acquire) {
                return Some(());
            }
            routes.retain(|r| r.1.strong_count() > 0);
            if routes.len() >= 256 {
                routes.pop_front();
            }
            routes.push_back((state.id.clone(), flag.clone()));
        }
        let done = RcBlock::new(move |error: *mut AnyObject| state.finish(error.is_null()));
        let () =
            msg_send![&*center, addNotificationRequest: &*request, withCompletionHandler: &*done];
    }
    Some(())
}

fn authorized(granted: bool, error: bool, send: impl FnOnce() -> Option<()>) -> bool {
    granted && !error && send().is_some()
}

/// Requests an alert. The result is set after rejection or completion of
/// the immediate system request. Invoke the returned function to close it.
pub fn notify(
    words: [String; 3],
    click: &Arc<AtomicBool>,
    result: Arc<std::sync::OnceLock<bool>>,
) -> Option<Box<dyn Fn() + Send + Sync>> {
    thread_local! {
        static DELEGATE: Option<Object> = install();
    }
    let center = DELEGATE.with(|d| d.as_ref().and_then(|_| center()))?;
    // SAFETY: NSUUID returns an immutable identifier and its string.
    let id = unsafe {
        let uuid: Object = msg_send![class!(NSUUID), UUID];
        let name: Object = msg_send![&*uuid, UUIDString];
        text_of(&name)?
    };
    let state = Arc::new(Request {
        id,
        closed: AtomicBool::new(false),
        result,
    });
    let route = Arc::downgrade(click);
    let pending = state.clone();
    let reply = RcBlock::new(move |yes: Bool, error: *mut AnyObject| {
        if !authorized(yes.as_bool(), !error.is_null(), || {
            submit(&words, &route, pending.clone())
        }) {
            pending.finish(false);
        }
    });
    // SAFETY: UNAuthorizationOptionAlert, with a copied BOOL/NSError block.
    let () = unsafe {
        msg_send![&*center, requestAuthorizationWithOptions: 4usize, completionHandler: &*reply]
    };
    Some(Box::new(move || {
        state.closed.store(true, Ordering::Release);
        withdraw(&state.id);
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denial_never_submits_an_alert() {
        assert!(!authorized(false, false, || panic!("denied")));
        assert!(!authorized(true, true, || panic!("authorization error")));
        assert!(!authorized(true, false, || None));
    }

    #[test]
    fn only_a_live_request_can_be_opened_once() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut routes = Routes::from([
            ("a".into(), Arc::downgrade(&flag)),
            ("b".into(), Weak::new()),
        ]);
        assert!(take(&mut routes, "b").is_none());
        assert!(take(&mut routes, "unknown").is_none());
        assert!(Arc::ptr_eq(&take(&mut routes, "a").unwrap(), &flag));
        assert!(take(&mut routes, "a").is_none());
    }
}
