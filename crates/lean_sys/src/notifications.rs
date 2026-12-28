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

extern "C-unwind" fn clicked(_: *mut AnyObject, _: Sel, _: *mut AnyObject, response: *mut AnyObject, done: *const Block<dyn Fn()>) {
    // SAFETY: UNNotificationResponse and its nonnull properties are alive
    // during the delegate call. Only opening the notification is a click.
    unsafe {
        let action: Object = msg_send![response, actionIdentifier];
        let open: bool = msg_send![&*action, isEqualToString: UNNotificationDefaultActionIdentifier];
        if open {
            let note: Object = msg_send![response, notification];
            let request: Object = msg_send![&*note, request];
            let name: Object = msg_send![&*request, identifier];
            if let Some(id) = text_of(&name) {
                let route = take(&mut ROUTES.lock().unwrap_or_else(PoisonError::into_inner), &id);
                if let Some(flag) = route {
                    flag.store(true, Ordering::Release);
                    wake();
                }
            }
        }
        (*done).call(());
    }
}

extern "C-unwind" fn present(_: *mut AnyObject, _: Sel, _: *mut AnyObject, _: *mut AnyObject, done: *const Block<dyn Fn(usize)>) {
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
        let click: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *const Block<dyn Fn()>) = clicked;
        let show: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *const Block<dyn Fn(usize)>) = present;
        builder.add_method(sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:), click);
        builder.add_method(sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:), show);
        let class = builder.register();
        let delegate: Object = msg_send![class, new];
        let () = msg_send![&*center, setDelegate: &*delegate];
        Some(delegate)
    }
}

fn submit(words: &[String; 3], flag: &Weak<AtomicBool>, fallback: Arc<dyn Fn() + Send + Sync>) -> Option<()> {
    let center = center()?;
    let content = AnyClass::get(c"UNMutableNotificationContent")?;
    let request = AnyClass::get(c"UNNotificationRequest")?;
    // SAFETY: the strings are copied by the content and the request. A nil
    // trigger delivers immediately. The framework copies the completion block.
    unsafe {
        let uuid: Object = msg_send![class!(NSUUID), UUID];
        let name: Object = msg_send![&*uuid, UUIDString];
        let id = text_of(&name)?;
        let content: Object = msg_send![content, new];
        let () = msg_send![&*content, setSubtitle: &*string(&words[0])];
        let () = msg_send![&*content, setTitle: &*string(&words[1])];
        let () = msg_send![&*content, setBody: &*string(&words[2])];
        let request: Object = msg_send![request, requestWithIdentifier: &*name, content: &*content, trigger: std::ptr::null::<AnyObject>()];
        {
            let mut routes = ROUTES.lock().unwrap_or_else(PoisonError::into_inner);
            routes.retain(|r| r.1.strong_count() > 0);
            if routes.len() >= 256 {
                routes.pop_front();
            }
            routes.push_back((id.clone(), flag.clone()));
        }
        let done = RcBlock::new(move |error: *mut AnyObject| {
            if !error.is_null() {
                take(&mut ROUTES.lock().unwrap_or_else(PoisonError::into_inner), &id);
                fallback();
            }
        });
        let () = msg_send![&*center, addNotificationRequest: &*request, withCompletionHandler: &*done];
    }
    Some(())
}

/// Asks for alerts on first use. Calls the fallback if unavailable, refused,
/// or rejected. The returned flag is set once when the user opens the alert.
pub fn notify(words: [String; 3], fallback: Arc<dyn Fn() + Send + Sync>) -> Option<Arc<AtomicBool>> {
    thread_local! {
        static DELEGATE: Option<Object> = install();
    }
    let Some(center) = DELEGATE.with(|d| d.as_ref().and_then(|_| center())) else {
        fallback();
        return None;
    };
    let flag = Arc::new(AtomicBool::new(false));
    let route = Arc::downgrade(&flag);
    let reply = RcBlock::new(move |yes: Bool, error: *mut AnyObject| {
        if !yes.as_bool() || !error.is_null() || submit(&words, &route, fallback.clone()).is_none() {
            fallback();
        }
    });
    // SAFETY: UNAuthorizationOptionAlert, with a copied BOOL/NSError block.
    let () = unsafe { msg_send![&*center, requestAuthorizationWithOptions: 4usize, completionHandler: &*reply] };
    Some(flag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_live_request_can_be_opened_once() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut routes = Routes::from([("a".into(), Arc::downgrade(&flag)), ("b".into(), Weak::new())]);
        assert!(take(&mut routes, "b").is_none());
        assert!(take(&mut routes, "unknown").is_none());
        assert!(Arc::ptr_eq(&take(&mut routes, "a").unwrap(), &flag));
        assert!(take(&mut routes, "a").is_none());
    }
}
