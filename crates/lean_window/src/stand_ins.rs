//! What a script gets in place of the things of the user, with `--stand-ins`: a profile of
//! its own with a key that everybody knows, a clipboard inside the process, and somebody who
//! always says that he is the user. Without these no scripted run ever sees a question about
//! a password or a permission, because it has no place to keep the one and nothing to give
//! for the other.
//!
//! Nothing here touches the keychain, the clipboard or the notifications of the system.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lean_net::Profile;

use crate::{clipboard, Authenticator, Keeper, Locator, Notifier, Opener, Options, Pasteboard, Stage, StageTools};

/// Says what the system would show of what plays.
struct StandIn;

impl StageTools for StandIn {
    fn playing(&self, playing: Option<&lean_ipc::stage::Playing>) {
        match playing {
            Some(p) => eprintln!("stand-in: {:?} {}", p.title, if p.plays { "plays" } else { "rests" }),
            None => eprintln!("stand-in: nothing plays"),
        }
    }

    fn film(&self, film: Option<(&lean_ipc::stage::Film, &str)>) -> bool {
        if film.is_none() {
            eprintln!("stand-in: the small window is closed");
        }
        true
    }

    fn plays(&self, _: bool) {}

    fn pressed(&self) -> Vec<lean_sys::StageKey> {
        Vec::new()
    }
}

/// Says that a profile was made here, so that no other one is ever opened with this key.
const MARK: &str = "stand-ins";
/// Not a secret.
const KEY: [u8; 32] = *b"leanium stand-in key, no secret!";

/// The path without links and dots, as far as it exists.
fn real(path: &Path) -> PathBuf {
    if let Ok(p) = fs::canonicalize(path) {
        return p;
    }
    match (path.parent(), path.file_name()) {
        (Some(up), Some(name)) if !up.as_os_str().is_empty() => real(up).join(name),
        _ => std::env::current_dir().map(|d| d.join(path)).unwrap_or(path.to_path_buf()),
    }
}

/// Opens a profile for a script: a new one, or one that was made here. `users` is the place
/// of the user's own, which is refused also if it is not there yet.
///
/// # Errors
///
/// If there is something else, or it cannot be opened.
pub fn open(dir: &Path, users: Option<&Path>) -> Result<Profile, String> {
    let at = real(dir);
    if users.is_some_and(|u| real(u) == at) {
        return Err("this is the profile of the user".into());
    }
    let mark = at.join(MARK);
    let is_new = match fs::read_dir(&at) {
        Ok(mut all) => all.next().is_none(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => return Err(format!("cannot read {}: {e}", at.display())),
    };
    if !is_new && !mark.is_file() {
        return Err(format!("{} was not made with --stand-ins", at.display()));
    }
    if is_new {
        fs::create_dir_all(&at).and_then(|()| fs::File::create_new(&mark)).map_err(|e| format!("cannot write {}: {e}", mark.display()))?;
    }
    lean_shell::open_profile(&at, Some(KEY)).map_err(|e| format!("cannot open the profile {}: {e}", at.display()))
}

/// Puts the rest in place. Only this machine is contacted, as passwords in such a profile are
/// not safe. What the system would have shown is written to the standard error.
pub fn equip(options: &mut Options) {
    clipboard::keep_inside();
    options.local_only = true;
    options.pasteboard = Some(Pasteboard {
        formats: Some(clipboard::formats),
        put_formats: Some(clipboard::put_formats),
        text: Arc::new(clipboard::read),
        put_text: Arc::new(clipboard::put_text),
        put_picture: Arc::new(|png| {
            eprintln!("stand-in: a picture of {} bytes is copied", png.len());
            clipboard::put_picture(png)
        }),
        put_secret: Arc::new(|text| {
            eprintln!("stand-in: a password is {}", if text.is_empty() { "taken back" } else { "copied" });
            clipboard::put_secret(text)
        }),
    });
    options.notifier = Some(Notifier(Arc::new(|origin, title, body| eprintln!("stand-in: {origin} shows {title:?}: {body:?}"))));
    options.keeper = Some(Keeper(Arc::new(|page, on| {
        eprintln!("stand-in: the screen {} for page {page}", if on { "stays on" } else { "may go dark" });
        true
    })));
    options.stage = Some(Stage::new(Arc::new(StandIn)));
    options.locator = Some(Locator(Arc::new(|tell: std::sync::mpsc::Sender<Option<lean_sys::Place>>| {
        eprintln!("stand-in: a page is told where the user is");
        let _ = tell.send(Some(lean_sys::Place { latitude: 52.5, longitude: 13.4, accuracy: 50.0, at: 1.7e12, ..lean_sys::Place::default() }));
    })));
    options.opener = Some(Opener {
        // Named by the scheme: which programs there are is the matter of this machine.
        program: Arc::new(|url| lean_sys::outside_scheme(url).map(|scheme| format!("the program for {scheme}"))),
        open: Arc::new(|url| {
            eprintln!("stand-in: opened outside: {url}");
            true
        }),
    });
    options.file_opener = Some(crate::downloads::FileOpener(Arc::new(|path| eprintln!("stand-in: opened: {}", path.display()))));
    options.authenticator = Some(Authenticator(Arc::new(|reason| {
        eprintln!("stand-in: the user agrees to {reason}");
        true
    })));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_profiles_that_were_made_here_are_opened() {
        let dir = std::env::temp_dir().join(format!("lean_window-stand-ins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (own, others, users) = (dir.join("own"), dir.join("others"), dir.join("users"));
        for _ in 0..2 {
            assert!(open(&own, Some(&users)).unwrap().keeps_secrets());
        }
        fs::create_dir_all(&others).unwrap();
        fs::write(others.join("cookies"), "x").unwrap();
        assert!(open(&others, None).is_err());
        assert_eq!(fs::read_dir(&others).unwrap().count(), 1, "it is left alone");
        assert!(open(&dir.join("own/../users"), Some(&users)).is_err());
        assert!(!users.exists());
        let sealed = dir.join("sealed");
        drop(lean_shell::open_profile(&sealed, Some([4; 32])).unwrap());
        fs::write(sealed.join(MARK), "kept").unwrap();
        assert!(open(&sealed, None).is_err());
        assert_eq!(fs::read(sealed.join(MARK)).unwrap(), b"kept");
        fs::remove_dir_all(&dir).unwrap();
    }
}
