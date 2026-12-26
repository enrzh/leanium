//! Addresses that other programs open: `mailto:`, `tel:` and the like. What may be one at all
//! is decided here for all of Leanium; whether it is opened the user decides.

/// Longest address that is given to another program.
pub const MAX_OUTSIDE: usize = 8 << 10;

/// Never for other programs: what Leanium shows or runs itself, what leads to files and other
/// machines without another word, and what steers this system.
const NEVER: [&str; 38] = [
    "about", "afp", "applescript", "blob", "chrome", "cifs", "data", "disk", "disks", "file", "filesystem", "ftp", "ftps", "help", "hcp",
    "http", "https", "itms-services", "javascript", "leanium", "livescript", "message", "ms-its", "nfs", "resource", "sftp", "shell", "smb",
    "ssh", "telnet", "vbscript", "view-source", "vnc", "webcal-file", "ws", "wss", "x-help-script", "x-man-page",
];

/// The scheme of an address that another program could open, in small letters. `None` if that
/// must not be.
pub fn outside_scheme(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once(':')?;
    let named = scheme.len() <= 64
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    let scheme = scheme.to_ascii_lowercase();
    let never = NEVER.contains(&scheme.as_str()) || scheme.starts_with("x-apple.") || scheme.starts_with("com.apple.");
    let clean = url.len() <= MAX_OUTSIDE && url.bytes().all(|b| b.is_ascii_graphic());
    (named && !never && clean && !rest.is_empty()).then_some(scheme)
}

#[cfg(target_os = "macos")]
mod system {
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{msg_send, MainThreadMarker};

    use super::outside_scheme;
    use crate::mac_app::{string, text_of};

    /// The `NSWorkspace` and the `NSURL` for an address that may go outside.
    fn asked(url: &str) -> Option<(Retained<AnyObject>, Retained<AnyObject>)> {
        MainThreadMarker::new()?;
        outside_scheme(url)?;
        let (space, class) = (AnyClass::get(c"NSWorkspace")?, AnyClass::get(c"NSURL")?);
        // SAFETY: class methods that take and return what is named here.
        unsafe {
            let space: Option<Retained<AnyObject>> = msg_send![space, sharedWorkspace];
            let url: Option<Retained<AnyObject>> = msg_send![class, URLWithString: &*string(url)];
            Some((space?, url?))
        }
    }

    /// See the function of this name outside.
    pub fn program_for(url: &str) -> Option<String> {
        autoreleasepool(|_| {
            let (space, url) = asked(url)?;
            // SAFETY: getters that take and return what is named here.
            let (path, own) = unsafe {
                let app: Option<Retained<AnyObject>> = msg_send![&*space, URLForApplicationToOpenURL: &*url];
                let path: Option<Retained<AnyObject>> = msg_send![&*app?, path];
                let bundle: Option<Retained<AnyObject>> = msg_send![AnyClass::get(c"NSBundle")?, mainBundle];
                let own: Option<Retained<AnyObject>> = msg_send![&*bundle?, bundlePath];
                (text_of(&*path?)?, own.and_then(|p| text_of(&p)))
            };
            // Whatever comes back here leads nowhere.
            if own.is_some_and(|own| own == path) {
                return None;
            }
            let name = path.trim_end_matches('/').rsplit('/').next()?;
            let name: String = name.strip_suffix(".app").unwrap_or(name).chars().filter(|c| !c.is_control()).take(40).collect();
            Some(name).filter(|n| !n.trim().is_empty())
        })
    }

    /// See the function of this name outside.
    pub fn open_outside(url: &str) -> bool {
        autoreleasepool(|_| {
            let Some((space, url)) = asked(url) else { return false };
            // SAFETY: takes an `NSURL` and returns whether that worked.
            unsafe { msg_send![&*space, openURL: &*url] }
        })
    }
}

/// The name of the program that opens this address, if there is one and it may. For the main
/// thread.
#[cfg(target_os = "macos")]
pub fn program_for(url: &str) -> Option<String> {
    system::program_for(url)
}

/// Gives the address to that program. For the main thread, after the user has agreed.
#[cfg(target_os = "macos")]
pub fn open_outside(url: &str) -> bool {
    system::open_outside(url)
}

/// There is none.
#[cfg(not(target_os = "macos"))]
pub fn program_for(_: &str) -> Option<String> {
    None
}

/// There is none.
#[cfg(not(target_os = "macos"))]
pub fn open_outside(_: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_some_addresses_go_outside() {
        let of = |url: &str| outside_scheme(url);
        for (url, scheme) in [("mailto:a@b.test?subject=c%20d", "mailto"), ("TEL:+49-1", "tel"), ("facetime:a", "facetime"), ("sms:1", "sms"), ("x-app+1.a:b", "x-app+1.a")] {
            assert_eq!(of(url).as_deref(), Some(scheme));
        }
        let long = format!("mailto:{}", "a".repeat(MAX_OUTSIDE));
        let never = ["file:///etc/passwd", "JavaScript:a()", "data:,a", "blob:a", "http://a.test/", "smb://a/b", "x-apple.systempreferences:a", "vbscript:a", "about:blank", "ssh://a"];
        for url in never.into_iter().chain(["tel:", "tel", ":a", "1a:b", "a b:c", "mailto:a b", "mailto:a\n", "mailto:\u{e4}", &long]) {
            assert_eq!(of(url), None, "{url:?}");
        }
    }
}
