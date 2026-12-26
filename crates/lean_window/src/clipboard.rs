//! The clipboard, through the tools that macOS ships. Elsewhere it is only
//! shared inside the process; a system clipboard there needs a dependency.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The clipboard of this process alone, once [`keep_inside`] was called.
static INSIDE: OnceLock<Mutex<String>> = OnceLock::new();

/// From now on the clipboard of the system is left alone, for scripts.
pub fn keep_inside() {
    INSIDE.get_or_init(Mutex::default);
}

/// Markup for the text in [`INSIDE`].
static INSIDE_HTML: Mutex<Option<String>> = Mutex::new(None);

fn put(text: &str) {
    *INSIDE_HTML.lock().unwrap_or_else(PoisonError::into_inner) = None;
    match INSIDE.get() {
        Some(own) => text.clone_into(&mut own.lock().unwrap_or_else(PoisonError::into_inner)),
        None => imp::write(text),
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn write(text: &str) {
        let child = Command::new("/usr/bin/pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(Stdio::piped())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut pipe) = child.stdin.take() {
                let _ = pipe.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }

    pub fn read() -> String {
        let out = Command::new("/usr/bin/pbpaste")
            .env("LC_CTYPE", "UTF-8")
            .output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::Mutex;
    static TEXT: Mutex<String> = Mutex::new(String::new());

    pub fn write(text: &str) {
        *TEXT.lock().unwrap_or_else(|e| e.into_inner()) = text.to_owned();
    }

    pub fn read() -> String {
        TEXT.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// What a page may get or the menu may put on the clipboard beyond text that the user copies:
/// tests have one of their own.
#[derive(Clone)]
pub struct Pasteboard {
    /// The text on it.
    pub text: Arc<dyn Fn() -> String + Send + Sync>,
    /// Puts text of a page on it, as [`Self::put_picture`].
    pub put_text: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// Puts a PNG file on it. Called by the thread of the window. False if that failed.
    pub put_picture: Arc<dyn Fn(&[u8]) -> bool + Send + Sync>,
    /// Puts a password on it, for this computer only and not for a history of what was
    /// copied; an empty one clears it. As with the picture.
    pub put_secret: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl std::fmt::Debug for Pasteboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pasteboard")
    }
}

impl Pasteboard {
    /// That of the system.
    pub fn of_system() -> Pasteboard {
        Pasteboard { text: Arc::new(read), put_text: Arc::new(put_text), put_picture: Arc::new(lean_sys::copy_png), put_secret: Arc::new(put_secret) }
    }
}

/// Puts text on the clipboard; an empty selection leaves it alone.
pub fn write(text: &str) {
    if !text.is_empty() {
        put(text);
    }
}

/// Puts text on the clipboard with the markup for it.
pub fn write_rich(text: &str, html: &str) {
    if html.is_empty() {
        return write(text);
    }
    if INSIDE.get().is_some() {
        put(text);
        *INSIDE_HTML.lock().unwrap_or_else(PoisonError::into_inner) = Some(html.to_owned());
    } else if !lean_sys::copy_html(text, html) {
        write(text);
    }
}

/// The markup on the clipboard, if there is any that is not too long to be pasted.
pub fn read_html() -> Option<String> {
    let html = match INSIDE.get() {
        Some(_) => INSIDE_HTML.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        None => lean_sys::pasted_html(lean_ipc::act::MAX_PASTE),
    };
    html.filter(|h| !h.is_empty() && h.len() <= lean_ipc::act::MAX_PASTE)
}

/// An empty text clears it.
pub(crate) fn put_text(text: &str) -> bool {
    put(text);
    true
}

pub(crate) fn put_secret(text: &str) -> bool {
    if text.is_empty() || INSIDE.get().is_some() {
        put(text);
        return true;
    }
    if cfg!(target_os = "macos") {
        return lean_sys::copy_secret(text);
    }
    imp::write(text);
    true
}

/// The text on the clipboard.
pub fn read() -> String {
    INSIDE.get().map_or_else(imp::read, |own| own.lock().unwrap_or_else(PoisonError::into_inner).clone())
}
