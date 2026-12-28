//! Where the app is, and the folder beside it that has all of an update:
//!
//! ```text
//! /Applications/Leanium.app
//! /Applications/.Leanium.app.update/   for the user only
//!     part-<hash>        the archive while it arrives
//!     new/Leanium.app    the new version; after the swap the old one
//!     step               which of the two is the new one, and how often it was started
//!     refused            latest failure for earlier releases
//!     refused-<version>  one for each version that did not start
//! ```
//!
//! It is on the volume of the app, so that a rename is enough. `step` names the new app by its
//! number in the file system, which it keeps wherever it is moved: a look at the disk says whether
//! the swap was done, and nothing has to be written down in the moment in which it happens.

use std::fmt;
use std::fs::{DirBuilder, File, Metadata};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use crate::archive::ROOT;
use crate::list::number;
use crate::Version;

/// Tests end here, as if the power had gone.
#[cfg(test)]
pub(crate) fn cut() {
    tests::cut();
}

#[cfg(not(test))]
pub(crate) fn cut() {}

/// The app that is installed.
#[derive(Clone, Debug)]
pub struct App {
    path: PathBuf,
    program: PathBuf,
}

fn number_of(m: &Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}

impl App {
    /// The one that has this program in it, if there is one.
    pub fn of(program: &Path) -> Option<App> {
        let program = program.canonicalize().ok()?;
        let (programs, contents) = (program.parent()?, program.parent()?.parent()?);
        let path = contents.parent().filter(|p| p.extension().is_some_and(|e| e == "app"))?;
        let is_app = programs.file_name()? == "MacOS" && contents.file_name()? == "Contents";
        is_app.then(|| App { path: path.to_owned(), program: program.clone() })
    }

    /// Its folder.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The program that it was found by.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// What stands for the app: whoever runs it holds this open, see [`swap`](crate::swap).
    pub(crate) fn sign(&self) -> PathBuf {
        self.path.join("Contents/Info.plist")
    }

    /// Whether that is what this file is.
    pub(crate) fn is_at(&self, file: &File) -> bool {
        let (there, here) = (std::fs::metadata(self.sign()), file.metadata());
        matches!((there, here), (Ok(a), Ok(b)) if number_of(&a) == number_of(&b))
    }

    /// The folder for another one beside it, which is made if need be. Whether the app can be
    /// changed there is seen by `App::try_room`, with the lock of the folder.
    ///
    /// # Errors
    ///
    /// Why it cannot.
    pub fn room(&self) -> Result<Room, Obstacle> {
        if self.path.components().any(|c| c.as_os_str() == "AppTranslocation") {
            return Err(Obstacle::Moved);
        }
        let room = Room::make(self).map_err(Obstacle::from)?;
        let (own, app) = (std::fs::metadata(&room.dir), std::fs::symlink_metadata(&self.path));
        let (Ok(own), Ok(app)) = (own, app) else { return Err(Obstacle::Rights) };
        // A folder of somebody else cannot be moved out of its place.
        if own.uid() != app.uid() || app.mode() & 0o200 == 0 {
            return Err(Obstacle::Rights);
        }
        if !app.is_dir() || own.dev() != app.dev() {
            return Err(Obstacle::Other("the app is on another volume".into()));
        }
        Ok(room)
    }

    /// Whether the app can be changed for another one there. Only for whoever has the lock of the
    /// folder: two of these at once would take each other's files away.
    pub(crate) fn try_room(room: &Room) -> Result<(), Obstacle> {
        let probe = room.dir.join("probe");
        File::create(&probe).and_then(|_| std::fs::remove_file(probe)).map_err(Obstacle::from)?;
        room.try_exchange().map_err(|e| Obstacle::Other(e.to_string()))
    }
}

/// The version of an app, from what it says about itself.
pub fn version_of(app: &Path) -> Option<Version> {
    let mut text = String::new();
    File::open(app.join("Contents/Info.plist")).ok()?.take(64 << 10).read_to_string(&mut text).ok()?;
    let rest = text.split_once("<key>CFBundleShortVersionString</key>")?.1;
    Version::parse(rest.trim_start().strip_prefix("<string>")?.split_once("</string>")?.0)
}

/// Why the app cannot be changed for another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obstacle {
    /// The system runs a copy of it from a place of its own, as it was never moved since it came.
    Moved,
    /// It is on a disk image, or something else that cannot be written to.
    Image,
    /// The user may not write there, or the app belongs to somebody else.
    Rights,
    /// Something else.
    Other(String),
}

impl From<io::Error> for Obstacle {
    fn from(e: io::Error) -> Obstacle {
        match e.kind() {
            io::ErrorKind::ReadOnlyFilesystem => Obstacle::Image,
            io::ErrorKind::PermissionDenied => Obstacle::Rights,
            _ => Obstacle::Other(e.to_string()),
        }
    }
}

impl fmt::Display for Obstacle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Obstacle::Moved => f.write_str("macOS runs Leanium from a temporary place. Quit it, move it to the folder Applications in the Finder, and open it there"),
            Obstacle::Image => f.write_str("Leanium runs from a disk image. Copy it to the folder Applications, and open it there"),
            Obstacle::Rights => f.write_str("Leanium may not be changed by this user. Whoever has installed it can put the new version in its place"),
            Obstacle::Other(why) => write!(f, "Leanium cannot be changed where it is: {why}"),
        }
    }
}

/// Which app is where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The new version waits in the folder.
    Ready(Version),
    /// It has taken the place of the old one, which waits there now.
    Trying(Version),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub to: Version,
    /// Device and number of the folder of the new app.
    pub app: (u64, u64),
    /// How often the new version was started before it ran well, but for the times that it was
    /// ended in order.
    pub starts: u64,
    /// The last time it was ended in order, before anybody knew whether it runs well.
    pub ended: bool,
}

/// Follows the numbers of a step whose version was ended in order.
const ENDED: &str = "ended";

const HEAD: &str = "leanium-step 1";

/// The folder beside the app.
#[derive(Clone, Debug)]
pub struct Room {
    dir: PathBuf,
    app: PathBuf,
}

impl Step {
    pub(crate) fn generation(&self) -> String {
        format!("{} {} {}", self.to, self.app.0, self.app.1)
    }

    fn matches(&self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && number_of(&m) == self.app)
    }
}

impl Room {
    fn of(app: &App) -> Option<Room> {
        let mut name = std::ffi::OsString::from(".");
        name.push(app.path.file_name()?);
        name.push(".update");
        Some(Room { dir: app.path.parent()?.join(name), app: app.path.clone() })
    }

    /// The one that there is.
    pub fn find(app: &App) -> Option<Room> {
        Room::of(app).filter(Room::is_ours)
    }

    /// A folder, no link, and nobody else gets in. As this user does, it is his.
    fn is_ours(&self) -> bool {
        std::fs::symlink_metadata(&self.dir).is_ok_and(|m| m.is_dir() && m.mode() & 0o777 == 0o700)
    }

    fn make(app: &App) -> io::Result<Room> {
        let room = Room::of(app).ok_or(io::ErrorKind::InvalidInput)?;
        match DirBuilder::new().mode(0o700).create(&room.dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        if room.is_ours() { Ok(room) } else { Err(io::ErrorKind::PermissionDenied.into()) }
    }

    /// Some volumes cannot exchange folders. It is better to know that before anything is fetched.
    fn try_exchange(&self) -> io::Result<()> {
        let pair = [self.dir.join("probe-a"), self.dir.join("probe-b")];
        for p in &pair {
            match std::fs::create_dir(p) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        let done = lean_sys::exchange(&pair[0], &pair[1]);
        pair.iter().for_each(|p| drop(std::fs::remove_dir(p)));
        done
    }

    /// Its path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the app is that is not in use.
    pub fn other(&self) -> PathBuf {
        self.dir.join("new").join(ROOT)
    }

    fn lock_file(&self) -> io::Result<File> {
        File::options().read(true).write(true).create(true).truncate(false).open(self.dir.join("lock"))
    }

    /// Trial windows share the app lock but serialize changes to the step.
    pub(crate) fn wait_lock(&self) -> io::Result<File> {
        let file = self.lock_file()?;
        file.lock()?;
        Ok(file)
    }

    /// Only one program at a time works here, as long as it has this.
    pub(crate) fn lock(&self) -> io::Result<Option<File>> {
        let file = self.lock_file()?;
        Ok(file.try_lock().is_ok().then_some(file))
    }

    /// Writes a small file so that it is there as a whole or not at all, also after a power cut.
    fn put(&self, name: &str, text: &str) -> io::Result<()> {
        let new = self.dir.join(format!("{name}.new"));
        let mut file = File::create(&new)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        cut();
        std::fs::rename(&new, self.dir.join(name))?;
        cut();
        self.sync()
    }

    /// Has the names in the folder, and those beside it, on the disk.
    pub(crate) fn sync(&self) -> io::Result<()> {
        for dir in [Some(self.dir.as_path()), self.dir.parent()].into_iter().flatten() {
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    }

    fn read(&self, name: &str) -> Option<String> {
        let mut text = String::new();
        File::open(self.dir.join(name)).ok()?.take(1024).read_to_string(&mut text).ok()?;
        Some(text)
    }

    pub(crate) fn step(&self) -> Option<Step> {
        let text = self.read("step")?;
        let mut parts = text.strip_suffix('\n')?.strip_prefix(HEAD)?.strip_prefix(' ')?.split(' ');
        let to = Version::parse(parts.next()?)?;
        let mut next = || parts.next().and_then(number);
        let (app, starts) = ((next()?, next()?), next()?);
        let ended = match parts.next() {
            None => false,
            Some(ENDED) => true,
            Some(_) => return None,
        };
        parts.next().is_none().then_some(Step { to, app, starts, ended })
    }

    pub(crate) fn put_step(&self, step: Step) -> io::Result<()> {
        let ended = if step.ended { format!(" {ENDED}") } else { String::new() };
        self.put("step", &format!("{HEAD} {} {} {} {}{ended}\n", step.to, step.app.0, step.app.1, step.starts))
    }

    /// The app that was unpacked and checked is to be the next one.
    pub(crate) fn is_ready(&self, to: Version) -> io::Result<()> {
        let app = number_of(&std::fs::symlink_metadata(self.other())?);
        self.put_step(Step { to, app, starts: 0, ended: false })
    }

    pub(crate) fn end_step(&self) -> io::Result<()> {
        remove(&self.dir.join("step"))?;
        cut();
        self.sync()
    }

    /// How it stands. `None` if there is no update, or if somebody has put another app in the
    /// place since: then the step counts for nothing.
    pub fn state(&self) -> Option<State> {
        let step = self.step()?;
        if step.matches(&self.app) {
            Some(State::Trying(step.to))
        } else if step.matches(&self.other()) && !self.refuses(step.to) {
            Some(State::Ready(step.to))
        } else {
            None
        }
    }

    // A started app back in the staging area is never a fresh download, even
    // if the disk was too full for either the link or the final rename.
    pub(crate) fn rolled_back(&self, step: Step) -> bool {
        step.matches(&self.other()) && (step.starts != 0 || step.ended || self.refusal(step.to).is_file())
    }

    fn refusal(&self, version: Version) -> PathBuf {
        self.dir.join(format!("refused-{version}"))
    }

    /// Most recent refusal recorded for readers of the old format.
    pub fn refused(&self) -> Option<Version> {
        Version::parse(self.read("refused")?.trim_end())
    }

    /// The old single refusal still counts. Each later failure has its own name.
    pub fn refuses(&self, version: Version) -> bool {
        self.refusal(version).try_exists().unwrap_or(true)
            || self.step().is_some_and(|s| s.to == version && self.rolled_back(s))
            || self.refused() == Some(version)
    }

    // Reuse the durable step. No new contents need to be written on a full disk.
    pub(crate) fn refuse(&self, version: Version) -> io::Result<()> {
        std::fs::hard_link(self.dir.join("step"), self.refusal(version))?;
        cut();
        self.sync()
    }

    // The restored app may only understand the single-line file. Preserve
    // that refusal too before replacing it with the most recent failure.
    fn legacy_refusal(&self, version: Version) -> io::Result<()> {
        if self.dir.join("refused").try_exists()? {
            let previous = self.refused().ok_or(io::ErrorKind::InvalidData)?;
            if !self.refusal(previous).try_exists()? {
                std::fs::hard_link(self.dir.join("refused"), self.refusal(previous))?;
                self.sync()?;
            }
        }
        self.put("refused", &format!("{version}\n"))
    }

    /// After exchange, even a volume without hard links can keep the refusal by rename.
    pub(crate) fn finish_rollback(&self, step: Step) -> io::Result<()> {
        if self.step() != Some(step) || !step.matches(&self.other()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let version = step.to;
        if self.refusal(version).try_exists()? {
            let _ = self.legacy_refusal(version);
            self.end_step()?;
        } else {
            std::fs::rename(self.dir.join("step"), self.refusal(version))?;
            self.sync()?;
            let _ = self.legacy_refusal(version);
        }
        self.drop_other()
    }

    /// Exchanges the apps. All programs of them change together, in one step.
    pub(crate) fn exchange(&self) -> io::Result<()> {
        cut();
        lean_sys::exchange(&self.app, &self.other())?;
        cut();
        // It is done, whether or not it is on the disk already.
        let _ = self.sync();
        Ok(())
    }

    /// The user does not want the version that waits here, nor the rest of one that was arriving.
    /// Nothing happens while a new version has yet to run well.
    pub fn give_up(&self) {
        let Ok(Some(_lock)) = self.lock() else { return };
        if !matches!(self.state(), Some(State::Trying(_))) && self.clear_step().is_ok() {
            let _ = self.drop_other();
            for file in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
                if file.file_name().to_string_lossy().starts_with("part-") {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
    }

    fn clear_step(&self) -> io::Result<()> {
        if let Some(step) = self.step().filter(|s| self.rolled_back(*s)) {
            return self.finish_rollback(step);
        }
        self.end_step()
    }

    /// Makes an empty folder for a new app. The one that was there goes.
    pub(crate) fn clear(&self) -> io::Result<PathBuf> {
        self.clear_step()?;
        self.drop_other()?;
        let new = self.dir.join("new");
        DirBuilder::new().mode(0o700).create(&new)?;
        Ok(new)
    }

    /// Deletes the app that is not in use. There must be no step any more.
    pub(crate) fn drop_other(&self) -> io::Result<()> {
        match std::fs::remove_dir_all(self.dir.join("new")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testing::{make_app, Folder};

    thread_local!(static LEFT: Cell<Option<usize>> = const { Cell::new(None) });

    pub fn cut() {
        if let Some(left) = LEFT.get() {
            LEFT.set(left.checked_sub(1));
            assert!(left > 0, "the power is gone");
        }
    }

    /// Runs `work` until it has come to the place with this number. Returns whether it got to its
    /// end before.
    pub fn until_cut(at: usize, work: impl FnOnce()) -> bool {
        LEFT.set(Some(at));
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_ok();
        LEFT.set(None);
        done
    }

    fn app(dir: &Folder) -> App {
        App::of(&make_app(&dir.join("Leanium.app"), Version([0, 0, 1]))).unwrap()
    }

    #[test]
    fn an_app_is_found_by_its_program() {
        let dir = Folder::new("place-app");
        let app = app(&dir);
        assert_eq!((app.path(), version_of(app.path())), (dir.join("Leanium.app").as_path(), Some(Version([0, 0, 1]))));
        assert!(app.is_at(&File::open(app.sign()).unwrap()));
        let loose = dir.join("leanium-window");
        std::fs::write(&loose, b"").unwrap();
        assert!(App::of(&loose).is_none() && App::of(&dir.join("none")).is_none());
    }

    #[test]
    fn where_an_app_cannot_be_changed() {
        let dir = Folder::new("place-rights");
        let good = app(&dir);
        let room = good.room().unwrap();
        assert_eq!(std::fs::metadata(room.dir()).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(good.room().is_ok_and(|r| App::try_room(&r).is_ok()), "again");
        assert_eq!(std::fs::read_dir(room.dir()).unwrap().count(), 0, "nothing is left of that");
        // Somebody else may write into it.
        std::fs::set_permissions(room.dir(), PermissionsExt::from_mode(0o777)).unwrap();
        assert_eq!(good.room().unwrap_err(), Obstacle::Rights);
        assert!(Room::find(&good).is_none());
        std::fs::remove_dir(room.dir()).unwrap();
        // It is a link.
        std::fs::create_dir(dir.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(dir.join("elsewhere"), room.dir()).unwrap();
        assert_eq!(good.room().unwrap_err(), Obstacle::Rights);
        std::fs::remove_file(room.dir()).unwrap();
        // The folder around the app is closed.
        std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o555)).unwrap();
        let closed = good.room().unwrap_err();
        std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o755)).unwrap();
        assert_eq!(closed, Obstacle::Rights);
        let moved = dir.join("AppTranslocation/1234/d");
        std::fs::create_dir_all(&moved).unwrap();
        let app = App::of(&make_app(&moved.join("Leanium.app"), Version([0, 0, 1]))).unwrap();
        assert_eq!(app.room().unwrap_err(), Obstacle::Moved);
        assert_eq!(std::fs::read_dir(moved).unwrap().count(), 1, "nothing was made there");
    }

    #[test]
    fn steps_come_back_or_are_none() {
        let dir = Folder::new("place-step");
        let app = app(&dir);
        let room = app.room().unwrap();
        assert!(room.state().is_none() && !room.refuses(Version([0, 0, 2])));
        room.clear().unwrap();
        make_app(&room.other(), Version([0, 0, 2]));
        room.is_ready(Version([0, 0, 2])).unwrap();
        assert_eq!(room.state(), Some(State::Ready(Version([0, 0, 2]))));
        let whole = std::fs::read(room.dir().join("step")).unwrap();
        for bad in [&whole[..whole.len() - 1], &whole[1..], b"", b"\xff\n"] {
            std::fs::write(room.dir().join("step"), bad).unwrap();
            assert_eq!(room.state(), None);
        }
        std::fs::write(room.dir().join("step"), &whole).unwrap();
        let step = Step { ended: true, starts: 2, ..room.step().unwrap() };
        room.put_step(step).unwrap();
        assert_eq!(room.step(), Some(step));
        let ended = std::fs::read(room.dir().join("step")).unwrap();
        for bad in [&ended[..ended.len() - 2], &[&ended[..ended.len() - 1], b" 1\n"].concat()] {
            std::fs::write(room.dir().join("step"), bad).unwrap();
            assert_eq!(room.step(), None);
        }
        std::fs::write(room.dir().join("step"), &whole).unwrap();
        room.refuse(Version([0, 0, 2])).unwrap();
        assert!(room.state().is_none() && room.refuses(Version([0, 0, 2])));
        std::fs::remove_file(room.refusal(Version([0, 0, 2]))).unwrap();
        // The user has replaced what was to be swapped.
        std::fs::rename(room.other(), dir.join("away")).unwrap();
        make_app(&room.other(), Version([0, 0, 2]));
        assert_eq!(room.state(), None);
        // He does not want it any more; but the old app stays while the new one is tried.
        room.is_ready(Version([0, 0, 2])).unwrap();
        std::fs::write(room.dir().join("part-1"), b"x").unwrap();
        room.exchange().unwrap();
        room.give_up();
        assert!(room.other().exists() && room.state() == Some(State::Trying(Version([0, 0, 2]))));
        room.exchange().unwrap();
        room.give_up();
        assert!(!room.other().exists() && room.state().is_none() && !room.dir().join("part-1").exists());
    }
}
