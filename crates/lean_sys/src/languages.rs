//! The languages of the user.

/// Most of them that are looked at.
const MOST: usize = 32;

/// The languages that the user has chosen in the system, the first one first, like `de-DE`.
#[cfg(target_os = "macos")]
pub fn languages() -> Vec<String> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    let Some(class) = AnyClass::get(c"NSLocale") else { return Vec::new() };
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: it has no arguments and returns an `NSArray` of `NSString`s; the indices are
        // below its count.
        unsafe {
            let all: Option<Retained<AnyObject>> = msg_send![class, preferredLanguages];
            let Some(all) = all else { return Vec::new() };
            let count: usize = msg_send![&*all, count];
            let at = |i: usize| -> Retained<AnyObject> { msg_send![&*all, objectAtIndex: i] };
            (0..count.min(MOST)).filter_map(|i| crate::mac_app::text_of(&at(i))).collect()
        }
    })
}

/// The languages of the environment.
#[cfg(not(target_os = "macos"))]
pub fn languages() -> Vec<String> {
    let set = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let of = set("LANGUAGE").or_else(|| set("LC_ALL")).or_else(|| set("LANG")).unwrap_or_default();
    of.split(':').take(MOST).map(|l| l.split('.').next().unwrap_or(l).to_owned()).collect()
}
