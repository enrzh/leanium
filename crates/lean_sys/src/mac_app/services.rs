//! AppKit asks synchronously on the main thread. Keep one snapshot per
//! view, independent of whether an accessibility client has connected.
use super::*;
use objc2::runtime::Bool;
use objc2_core_foundation::{CGPoint, CGRect};
use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Default)]
struct State {
    text: String,
    editable: bool,
    sent: bool,
    reply: Option<String>,
}

thread_local! {
    static VIEWS:RefCell<HashMap<usize,State>>=RefCell::new(HashMap::new());
    static SPEAKER:RefCell<Option<Retained<AnyObject>>>=const {RefCell::new(None)};
}

pub(crate) struct Services(usize);

impl Drop for Services {
    fn drop(&mut self) {
        VIEWS.with(|views| views.borrow_mut().remove(&self.0));
    }
}

impl Services {
    pub(crate) fn new(view: &AnyObject) -> Self {
        let key = view as *const _ as usize;
        VIEWS.with(|views| views.borrow_mut().insert(key, State::default()));
        let class = (view.class() as *const AnyClass).cast_mut();
        let boolean = cfg!(target_arch = "aarch64");
        type Action = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject);
        type Valid = extern "C-unwind" fn(&AnyObject, Sel, Option<&AnyObject>, Option<&AnyObject>) -> *const AnyObject;
        type Write = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &AnyObject) -> Bool;
        type Read = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> Bool;
        // SAFETY: the live view's class gets only these methods, once per
        // class. Signatures match NSResponder and NSServicesMenuRequestor.
        unsafe {
            ffi::class_addMethod(
                class,
                sel!(validRequestorForSendType:returnType:),
                std::mem::transmute::<Valid, Imp>(valid),
                c"@@:@@".as_ptr(),
            );
            ffi::class_addMethod(
                class,
                sel!(writeSelectionToPasteboard:types:),
                std::mem::transmute::<Write, Imp>(write),
                if boolean { c"B@:@@" } else { c"c@:@@" }.as_ptr(),
            );
            ffi::class_addMethod(
                class,
                sel!(readSelectionFromPasteboard:),
                std::mem::transmute::<Read, Imp>(read),
                if boolean { c"B@:@" } else { c"c@:@" }.as_ptr(),
            );
            for selector in [sel!(leaniumDefine:), sel!(leaniumSpeak:), sel!(leaniumSilence:)] {
                ffi::class_addMethod(class, selector, std::mem::transmute::<Action, Imp>(action), c"v@:@".as_ptr());
            }
        }
        Self(key)
    }

    pub(crate) fn update(&self, text: &str, editable: bool) {
        VIEWS.with(|views| {
            let mut views = views.borrow_mut();
            if let Some(state) = views.get_mut(&self.0) {
                *state = State::default();
                if text.len() <= LONGEST_URL && !text.contains('\0') {
                    state.text = text.into();
                    state.editable = editable;
                }
            }
        });
    }

    pub(crate) fn take(&self) -> Option<String> {
        VIEWS.with(|views| views.borrow_mut().get_mut(&self.0)?.reply.take())
    }
}

fn with_view<T>(view: &AnyObject, f: impl FnOnce(&mut State) -> T) -> Option<T> {
    VIEWS.with(|views| views.borrow_mut().get_mut(&(view as *const _ as usize)).map(f))
}

const PLAIN: &str = "public.utf8-plain-text";

fn accepts(text: &str, editable: bool, send: Option<&str>, receive: Option<&str>) -> bool {
    !text.is_empty() && send == Some(PLAIN) && (receive.is_none() || editable && receive == Some(PLAIN))
}

extern "C-unwind" fn valid(view: &AnyObject, _: Sel, send: Option<&AnyObject>, receive: Option<&AnyObject>) -> *const AnyObject {
    let send = send.and_then(text_of);
    let kind = receive.and_then(text_of);
    if receive.is_some() && kind.is_none() {
        return std::ptr::null();
    }
    if with_view(view, |s| accepts(&s.text, s.editable, send.as_deref(), kind.as_deref())) == Some(true) {
        view
    } else {
        std::ptr::null()
    }
}

extern "C-unwind" fn write(view: &AnyObject, _: Sel, board: &AnyObject, types: &AnyObject) -> Bool {
    let Some(text) = with_view(view, |s| s.text.clone()).filter(|t| !t.is_empty()) else {
        return Bool::NO;
    };
    let kind = string(PLAIN);
    // SAFETY: AppKit supplied an NSArray and the Service's NSPasteboard.
    let ok: Bool = unsafe {
        let has: Bool = msg_send![types,containsObject:&*kind];
        if !has.as_bool() {
            return Bool::NO;
        }
        let _: isize = msg_send![board, clearContents];
        msg_send![board,setString:&*string(&text),forType:&*kind]
    };
    with_view(view, |s| s.sent = ok.as_bool() && s.editable && s.text == text);
    ok
}

extern "C-unwind" fn read(view: &AnyObject, _: Sel, board: &AnyObject) -> Bool {
    // SAFETY: a plain NSString from the Service's NSPasteboard.
    let text: Option<Retained<AnyObject>> = unsafe { msg_send![board,stringForType:&*string(PLAIN)] };
    let Some(value) = text else { return Bool::NO };
    let Some(text) = text_of(&value) else { return Bool::NO };
    // SAFETY: NSString length is in UTF-16 units. Reject a result that
    // contained an embedded NUL rather than applying a prefix.
    let units: usize = unsafe { msg_send![&*value, length] };
    if text.encode_utf16().count() != units {
        return Bool::NO;
    }
    let ok = with_view(view, |s| {
        if !std::mem::take(&mut s.sent) {
            return false;
        }
        s.reply = Some(text);
        true
    })
    .unwrap_or(false);
    if ok {
        wake();
    }
    Bool::new(ok)
}

extern "C-unwind" fn action(view: &AnyObject, cmd: Sel, _: *mut AnyObject) {
    // SAFETY: main-thread AppKit action on a live NSView. The attributed
    // string is plain text. The synthesizer must live until speech ends.
    unsafe {
        if cmd != sel!(leaniumDefine:) {
            if let Some(old) = SPEAKER.take() {
                let _: () = msg_send![&*old, stopSpeaking];
            }
            if cmd == sel!(leaniumSilence:) {
                return;
            }
        }
        let Some(text) = with_view(view, |s| s.text.clone()).filter(|t| !t.is_empty()) else {
            return;
        };
        let text = string(&text);
        if cmd == sel!(leaniumDefine:) {
            let empty: Allocated<AnyObject> = msg_send![class!(NSAttributedString), alloc];
            let words: Retained<AnyObject> = msg_send![empty,initWithString:&*text];
            let bounds: CGRect = msg_send![view, bounds];
            let at = CGPoint::new(bounds.size.width / 2., bounds.size.height / 2.);
            let _: () = msg_send![view,showDefinitionForAttributedString:&*words,atPoint:at];
        } else if let Some(class) = AnyClass::get(c"NSSpeechSynthesizer") {
            let voice: Option<Retained<AnyObject>> = msg_send![class, new];
            if let Some(voice) = voice {
                let started: Bool = msg_send![&*voice,startSpeakingString:&*text];
                if started.as_bool() {
                    SPEAKER.set(Some(voice));
                }
            }
        }
    }
}

fn titles(de: bool) -> [&'static str; 5] {
    if de {
        [
            "Dienste",
            "Nachschlagen",
            "Sprachausgabe",
            "Sprachausgabe starten",
            "Sprachausgabe stoppen",
        ]
    } else {
        ["Services", "Look Up", "Speech", "Start Speaking", "Stop Speaking"]
    }
}

pub(super) fn add(app: &AnyObject, edit: &AnyObject) {
    let de = crate::languages().first().is_some_and(|s| s.split('-').next() == Some("de"));
    let [services, lookup, speech, start, stop] = titles(de);
    let list = menu(speech);
    // SAFETY: winit installs the Services submenu. Register the send
    // and return types once. Untargeted actions go to the key view.
    unsafe {
        let submenu: Option<Retained<AnyObject>> = msg_send![app, servicesMenu];
        if let Some(submenu) = submenu {
            let parent: Option<Retained<AnyObject>> = msg_send![&*submenu, supermenu];
            if let Some(parent) = parent {
                let index: isize = msg_send![&*parent, indexOfItemWithSubmenu: &*submenu];
                let count: isize = msg_send![&*parent, numberOfItems];
                if (0..count).contains(&index) {
                    let item: Retained<AnyObject> = msg_send![&*parent, itemAtIndex: index];
                    let _: () = msg_send![&*item, setTitle: &*string(services)];
                }
            }
        }
        let types: Retained<AnyObject> = msg_send![class!(NSArray),arrayWithObject:&*string(PLAIN)];
        let _: () = msg_send![app,registerServicesMenuSendTypes:&*types,returnTypes:&*types];
        for (parent, title, selector) in [
            (edit, lookup, sel!(leaniumDefine:)),
            (&*list, start, sel!(leaniumSpeak:)),
            (&*list, stop, sel!(leaniumSilence:)),
        ] {
            let item = menu_item(title, Some(selector), "");
            let _: () = msg_send![parent,addItem:&*item];
        }
        add_menu(edit, &list, speech);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_selected_plain_text_and_editable_returns() {
        assert!(!accepts("", true, Some(PLAIN), None));
        assert!(accepts("Hallo", false, Some(PLAIN), None));
        assert!(!accepts("Hallo", false, Some(PLAIN), Some(PLAIN)));
        assert!(accepts("Hello", true, Some(PLAIN), Some(PLAIN)));
        assert!(!accepts("Hello", true, Some(PLAIN), Some("public.html")));
        assert_eq!(titles(true)[1], "Nachschlagen");
        assert_eq!(titles(false)[3], "Start Speaking");
    }
}
