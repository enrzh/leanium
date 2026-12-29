//! The clipboard, through the tools that macOS ships. Elsewhere it is only
//! shared inside the process; a system clipboard there needs a dependency.

use lean_ipc::act::{MAX_PASTE, MAX_PASTED_FILES, MAX_RICH};
use lean_shell::session::{Command, Key, Mods, PickedFile};
use lean_sys::PasteFormats;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The clipboard of this process alone, once [`keep_inside`] was called.
static INSIDE: OnceLock<Mutex<PasteFormats>> = OnceLock::new();

/// From now on the clipboard of the system is left alone, for scripts.
pub fn keep_inside() {
    INSIDE.get_or_init(Mutex::default);
}

fn put(text: &str) {
    match INSIDE.get() {
        Some(own) => {
            *own.lock().unwrap_or_else(PoisonError::into_inner) = PasteFormats {
                text: Some(text.into()),
                ..Default::default()
            }
        }
        None => imp::write(text),
    }
}

pub(crate) fn formats(files: bool) -> Option<PasteFormats> {
    if let Some(own) = INSIDE.get() {
        return Some(own.lock().unwrap_or_else(PoisonError::into_inner).clone());
    }
    if !cfg!(target_os = "macos") {
        return Some(PasteFormats {
            text: Some(read()),
            ..Default::default()
        });
    }
    lean_sys::pasted_formats(
        MAX_PASTE,
        MAX_RICH,
        if files { MAX_PASTED_FILES } else { 0 },
    )
}

pub(crate) fn put_formats(item: PasteFormats) -> bool {
    if let Some(own) = INSIDE.get() {
        *own.lock().unwrap_or_else(PoisonError::into_inner) = item;
        return true;
    }
    lean_sys::copy_formats(&item)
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
    /// Snapshot for paste (true) or a granted async read (false).
    pub formats: Option<fn(bool) -> Option<PasteFormats>>,
    /// Replace all the representations at once.
    pub put_formats: Option<fn(PasteFormats) -> bool>,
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
        Pasteboard {
            formats: Some(formats),
            put_formats: Some(put_formats),
            text: Arc::new(read),
            put_text: Arc::new(put_text),
            put_picture: Arc::new(put_picture),
            put_secret: Arc::new(put_secret),
        }
    }
}

pub(crate) fn put_picture(png: &[u8]) -> bool {
    if INSIDE.get().is_none() {
        return lean_sys::copy_png(png);
    }
    put_formats(PasteFormats {
        png: Some(png.to_vec()),
        ..Default::default()
    })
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
    if !put_formats(PasteFormats {
        text: Some(text.into()),
        html: Some(html.into()),
        ..Default::default()
    }) && !cfg!(target_os = "macos")
    {
        write(text);
    }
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
    INSIDE.get().map_or_else(imp::read, |own| {
        own.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .text
            .clone()
            .unwrap_or_default()
    })
}

impl Pasteboard {
    pub(crate) fn snapshot(&self, files: bool) -> Option<PasteFormats> {
        match self.formats {
            Some(get) => get(files),
            None => Some(PasteFormats {
                text: Some((self.text)()),
                ..Default::default()
            }),
        }
    }

    pub(crate) fn read_item(&self) -> Option<String> {
        lean_shell::clipboard::answer(self.snapshot(false)?)
    }

    pub(crate) fn copy(&self, ask: &lean_shell::security::PermissionAsk) -> bool {
        use lean_shell::security::PermissionAsk;
        match ask {
            PermissionAsk::WriteClipboard(text) if text.len() <= MAX_PASTE => (self.put_text)(text),
            PermissionAsk::WriteRich(words) => {
                let Some(item) = lean_shell::clipboard::written(words) else {
                    return false;
                };
                if let Some(put) = self.put_formats {
                    return put(item);
                }
                item.text.is_none()
                    && item.html.is_none()
                    && item.png.is_some_and(|png| (self.put_picture)(&png))
            }
            _ => false,
        }
    }
}

/// Only a real paste key can turn local URLs into files. Send a snapshot, never
/// a path or a handle that a different document could use later.
pub(crate) fn snapshot(board: Option<&Pasteboard>, mods: Mods) -> PasteFormats {
    let item = match board {
        Some(board) => board.snapshot(!mods.shift),
        None => formats(!mods.shift),
    };
    item.unwrap_or_default()
}

#[cfg(test)]
fn paste(board: Option<&Pasteboard>, key: Key, mods: Mods) -> Command {
    prepare(snapshot(board, mods), key, mods)
}

pub(crate) fn prepare(mut item: PasteFormats, key: Key, mods: Mods) -> Command {
    let mut text = item.text.take().unwrap_or_default();
    text.truncate(text.floor_char_boundary(MAX_PASTE));
    let mut html = item
        .html
        .take()
        .filter(|h| !mods.shift && h.len() <= MAX_PASTE)
        .map(|h| lean_dom::clean_html(&h, &|link| Some(link.to_owned())))
        .filter(|h| h.len() <= MAX_PASTE)
        .unwrap_or_default();
    let mut files = Vec::new();
    if !mods.shift && !item.paths.is_empty() {
        text.clear();
        html.clear();
        let mut left = MAX_RICH;
        for path in item.paths.into_iter().take(MAX_PASTED_FILES) {
            if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                continue;
            }
            let file = PickedFile::new(path);
            let name = file.name();
            let Ok(size) = file.size() else { continue };
            if name.is_empty()
                || name.len() > lean_ipc::act::MAX_TITLE
                || name.len() > left
                || size > (left - name.len()) as u64
            {
                continue;
            }
            let mut bytes = vec![0; size as usize];
            if file.read_at(0, &mut bytes).is_err() {
                continue;
            }
            left -= name.len() + bytes.len();
            files.push((name, bytes.into()));
        }
    } else if !mods.shift {
        item.convert_image(MAX_RICH);
        if let Some(png) = item.png.filter(|p| p.len() <= MAX_RICH) {
            if let Some(bytes) = lean_paint::clean_png(&png, 16 << 20) {
                if bytes.len() + text.len() + html.len() + "image.png".len() <= MAX_RICH {
                    files.push(("image.png".to_owned(), bytes.into()));
                }
            }
        }
    }
    if files.is_empty() && html.is_empty() {
        Command::Key {
            key,
            mods,
            down: true,
            paste: Some(text),
        }
    } else {
        Command::Paste {
            key,
            mods,
            text,
            html,
            files,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_keeps_markup_beyond_one_combined_megabyte() {
        let item = PasteFormats {
            text: Some("a".repeat(700 << 10)),
            html: Some("b".repeat(400 << 10)),
            ..Default::default()
        };
        let Command::Paste { text, html, .. } =
            prepare(item, Key::Text("v".into()), Mods::default())
        else {
            panic!()
        };
        assert_eq!((text.len(), html.len()), (700 << 10, 400 << 10));
    }

    #[test]
    fn clipboard_file_is_only_read_for_the_key() {
        let board = Pasteboard {
            formats: Some(|files| {
                Some(PasteFormats {
                    paths: files
                        .then(|| {
                            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")
                        })
                        .into_iter()
                        .collect(),
                    ..Default::default()
                })
            }),
            put_formats: None,
            text: Arc::new(String::new),
            put_text: Arc::new(|_| false),
            put_picture: Arc::new(|_| false),
            put_secret: Arc::new(|_| false),
        };
        assert_eq!(board.read_item().as_deref(), Some("-\n-\n-"));
        let key = Key::Text("v".into());
        let Command::Paste { files, .. } = paste(Some(&board), key, Mods::default()) else {
            panic!()
        };
        assert_eq!(files[0].0, "Cargo.toml");
        assert_eq!(files[0].1.as_ref(), include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")));

        let board = Pasteboard {
            formats: Some(|_| Some(PasteFormats {
                png: Some(lean_paint::encode_png(&lean_paint::Pixmap::new(1, 1)?)),
                ..Default::default()
            })),
            ..board
        };
        let key = Key::Text("v".into());
        let shift = Mods { shift: true, ..Mods::default() };
        assert!(matches!(paste(Some(&board), key.clone(), shift), Command::Key { .. }));
        let Command::Paste { files, .. } = paste(Some(&board), key, Mods::default()) else {
            panic!()
        };
        assert_eq!(files[0].0, "image.png");
        assert!(files[0].1.starts_with(b"\x89PNG"));
    }
}
