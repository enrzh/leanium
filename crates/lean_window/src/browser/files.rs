//! Files that the user chooses for the browser itself: logins and bookmarks of another one to
//! import, and where to export his logins to. The dialog is one of the system, and waits on a
//! thread of its own, which also reads the file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use super::Browser;
use crate::transfer::{self, Found, Login};
use crate::import;
use crate::skills::Skill;
use crate::urlbar::interpret;

/// The name that a file with logins has unless the user gives it another one.
const EXPORTED: &str = "Leanium Passwords.csv";

/// What the file is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wanted {
    Logins,
    Bookmarks,
    /// A list for the blocker.
    Filters,
    /// A `.zip` or `.crx` file with an extension, or the folder of one.
    Extension,
    ExtensionFolder,
    /// The instructions of an agent: a `SKILL.md`, or the folder with one.
    Skill,
    SkillFolder,
    Export,
    /// To be shown in a tab.
    Page,
}

/// What came of it.
enum Chosen {
    /// The user has changed his mind.
    None,
    Failed(String),
    Logins(Found),
    Bookmarks(String),
    Filters(PathBuf, String),
    Extension(PathBuf),
    Skill(Skill),
    Export(PathBuf),
    Page(PathBuf),
}

#[derive(Default)]
pub(super) struct State(Option<Arc<Mutex<Option<Chosen>>>>);

fn read(path: &Path, wanted: Wanted) -> Chosen {
    let read = match wanted {
        Wanted::Logins => transfer::read(path).map(Chosen::Logins),
        Wanted::Bookmarks => path.to_str().ok_or_else(|| "This name cannot be read".into()).and_then(import::read).map(Chosen::Bookmarks),
        Wanted::Filters => path.to_str().ok_or_else(|| "This name cannot be read".into()).and_then(import::read).map(|text| Chosen::Filters(path.to_owned(), text)),
        Wanted::Extension | Wanted::ExtensionFolder => Ok(Chosen::Extension(path.to_owned())),
        Wanted::Skill | Wanted::SkillFolder => Skill::read(path).map(Chosen::Skill),
        Wanted::Export => Ok(Chosen::Export(path.to_owned())),
        Wanted::Page => Ok(Chosen::Page(path.to_owned())),
    };
    read.unwrap_or_else(Chosen::Failed)
}

impl Browser {
    /// Asks for a file, one at a time.
    pub(super) fn choose_file(&mut self, wanted: Wanted) {
        if self.passwords.files.0.as_ref().is_some_and(|c| Arc::strong_count(c) > 1) {
            return;
        }
        let (chooser, saver) = (self.options.chooser.clone(), self.options.saver.clone());
        let folders = self.options.folders.clone();
        let there = match wanted {
            Wanted::Export => saver.is_some(),
            Wanted::ExtensionFolder | Wanted::SkillFolder => folders.is_some(),
            _ => chooser.is_some(),
        };
        if !there {
            return self.tell("There is no dialog for files here".into());
        }
        self.leave_fullscreen();
        let answer = Arc::new(Mutex::new(None));
        self.passwords.files.0 = Some(answer.clone());
        let waker = self.waker.clone();
        let _ = std::thread::Builder::new().name("chooser".into()).spawn(move || {
            let path = match wanted {
                Wanted::Export => saver.and_then(|s| (s.0)(EXPORTED)),
                Wanted::ExtensionFolder => folders.and_then(|f| (f.0)("The folder of the extension, with its manifest.json")),
                Wanted::SkillFolder => folders.and_then(|f| (f.0)("The folder of the skill, with its SKILL.md")),
                _ => chooser.and_then(|c| (c.0)(false).into_iter().next()),
            };
            let chosen = path.map_or(Chosen::None, |p| read(&p, wanted));
            *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(chosen);
            drop(answer);
            waker();
        });
    }

    pub(super) fn tend_files(&mut self) {
        let chosen = self.passwords.files.0.as_ref().and_then(|c| c.lock().unwrap_or_else(PoisonError::into_inner).take());
        let Some(chosen) = chosen else { return };
        self.passwords.files.0 = None;
        match chosen {
            Chosen::None => {}
            Chosen::Failed(why) => self.tell(why),
            Chosen::Logins(found) => self.preview(found),
            Chosen::Bookmarks(text) => self.import_text(&text),
            Chosen::Filters(path, text) => self.add_filters(&path, text, Instant::now()),
            Chosen::Extension(path) => self.add_extension(&path, Instant::now()),
            Chosen::Skill(skill) => self.add_skill(skill, Instant::now()),
            Chosen::Export(path) => self.export_logins(&path),
            Chosen::Page(path) => match path.to_str().and_then(|p| interpret(p, &self.search_url())) {
                Some(url) => self.open_tab(&url, false, Instant::now()),
                None => self.tell("This name cannot be read".into()),
            },
        }
    }

    /// The user has read the warning, the system knows him, and this is where he wants it.
    fn export_logins(&mut self, path: &Path) {
        let (logins, all) = {
            let store = self.home_store();
            let (p, profile) = (&store.passwords, self.home_profile());
            let open = |e: &crate::passwords::Entry| {
                p.open(profile, e.id, &e.origin).map(|(name, password)| Login { origin: e.origin.clone(), name, password })
            };
            let logins: Vec<Login> = p.all().iter().filter_map(open).collect();
            (logins, p.all().len())
        };
        let done = transfer::write(path, &transfer::table(&logins));
        self.tell(match done {
            Ok(()) if logins.len() == all => format!("Exported {all} passwords. Delete the file when you are done"),
            Ok(()) => format!("Exported {} of {all} passwords: the others cannot be read", logins.len()),
            Err(e) => format!("Not exported: {e}"),
        });
    }
}
