//! Files that the user has chosen in a control, and those that script has put
//! there.
//!
//! Script gets a number, a name, a size, a type and a time for each, never a
//! path. A number belongs to the document in which the user has chosen the file.
//! Others of its origin in the same engine can read it too, as script can hand
//! a `File` on to them; nobody else can, and no number is used twice. All of
//! them end with their document.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lean_dom::NodeId;
use lean_js::{ChosenFile, DomChange, DomView, InputFile};
use nix::fcntl::OFlag;

use super::forms::{input_type, known_type};
use super::handed;
use crate::security::Origin;

/// Bytes of files made by script that the controls of all documents of an
/// engine hold.
const MAX_MADE: usize = 256 << 20;
/// What each of them counts on top.
const EACH: usize = 128;
/// Files from this size on are kept once for all controls that have the same.
const SHARED: usize = 4 << 10;

/// In the number of [`Command::Files`](super::Command::Files): the rest is that of a
/// [`PermissionAsk::Files`](lean_js::PermissionAsk::Files), whose answer this is.
pub const FOR_HANDLE: u64 = 1 << 63;

/// A file as it was when the user chose it. It can only be read as long as it
/// is that one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFile {
    pub(super) path: PathBuf,
    /// `None` if it could not be read then.
    pub(super) stamp: Option<Stamp>,
    /// Another process has it under this number, see `handed.rs`. Then `path` is
    /// only its name.
    pub(super) number: Option<u64>,
    /// The way to it from the folder that the user has chosen, and the name of that.
    pub(super) within: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Device and inode: another file may have taken its place.
    pub place: (u64, u64),
}

impl Stamp {
    fn of(about: &Metadata) -> Option<Stamp> {
        let place = (about.dev(), about.ino());
        about.is_file().then(|| Stamp { size: about.len(), modified: about.modified().ok(), place })
    }
}

impl PickedFile {
    /// The file as it is now.
    pub fn new(path: PathBuf) -> PickedFile {
        let stamp = fs::metadata(&path).ok().and_then(|m| Stamp::of(&m));
        PickedFile { path, stamp, number: None, within: None }
    }

    /// What the user has chosen. If the first is a folder, the others are in it.
    pub fn all_of(mut paths: Vec<PathBuf>) -> Vec<PickedFile> {
        if !paths.first().is_some_and(|p| p.is_dir()) {
            return paths.into_iter().map(PickedFile::new).collect();
        }
        let folder = paths.remove(0);
        let around = folder.parent().unwrap_or(&folder);
        let inside = paths.into_iter().filter(|p| p.starts_with(&folder));
        inside
            .map(|path| {
                let within = path.strip_prefix(around).ok().map(|p| p.to_string_lossy().into_owned());
                PickedFile { within, ..PickedFile::new(path) }
            })
            .collect()
    }

    /// The way to it from the folder that the user has chosen, which it begins with.
    pub fn within(&self) -> Option<&str> {
        self.within.as_deref()
    }

    /// Where it is. Not for script.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Its name, without the path.
    pub fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    pub(super) fn label(files: &[Self]) -> Option<String> {
        match files {
            [] => None,
            [one] => Some(one.name()),
            many => Some(format!("{} files", many.len())),
        }
    }

    /// Its type, by its name; empty if that is not known.
    pub fn kind(&self) -> &'static str {
        known_type(&self.name()).unwrap_or_default()
    }

    fn check(&self, about: io::Result<Metadata>) -> io::Result<Stamp> {
        let gone = || io::Error::other(format!("{} is not the file any more that was chosen", self.path.display()));
        self.stamp.filter(|s| about.is_ok_and(|m| Stamp::of(&m) == Some(*s))).ok_or_else(gone)
    }

    /// Its size, if it is still the same.
    pub fn size(&self) -> io::Result<u64> {
        if let (Some(_), Some(stamp)) = (self.number, self.stamp) {
            return Ok(stamp.size);
        }
        Ok(self.check(fs::metadata(&self.path))?.size)
    }

    fn open(&self) -> io::Result<File> {
        // Opening a device can do something already.
        self.size()?;
        self.open_now()
    }

    fn open_now(&self) -> io::Result<File> {
        // Another one may have come since that was looked at. Nobody waits for the other end
        // of a pipe, and what was opened is looked at before it is read.
        let file = File::options().read(true).custom_flags(OFlag::O_NONBLOCK.bits()).open(&self.path)?;
        self.check(file.metadata())?;
        Ok(file)
    }

    /// Fills `into` with the bytes from `start` on, if it is still the same.
    pub fn read_at(&self, start: u64, into: &mut [u8]) -> io::Result<()> {
        if let Some(number) = self.number {
            return handed::read(number, start, into);
        }
        let file = self.open()?;
        file.read_exact_at(into, start)?;
        // Not before: it may change meanwhile.
        self.check(file.metadata()).map(|_| ())
    }

    /// All of its bytes. Reading fails once it has changed.
    pub(crate) fn reader(&self) -> io::Result<impl Read + Send> {
        if self.number.is_some() {
            return Err(io::Error::other("the file is in another process"));
        }
        let size = self.size()?;
        Ok(Reader { file: self.open()?, picked: self.clone(), left: size })
    }
}

struct Reader {
    file: File,
    picked: PickedFile,
    left: u64,
}

impl Read for Reader {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let most = into.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.file.read(&mut into[..most])?;
        self.picked.check(self.file.metadata())?;
        if n == 0 && most > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// A file in a control.
#[derive(Clone, Debug)]
pub(crate) enum Held {
    Picked(PickedFile),
    Made(Rc<Made>),
}

/// A file made by script.
#[derive(Debug)]
pub(crate) struct Made {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    /// Gives back what it counts when it goes, wherever that is.
    used: Rc<Cell<usize>>,
}

impl Made {
    fn weight(&self) -> usize {
        self.bytes.len() + self.name.len() + self.mime.len() + EACH
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        self.used.set(self.used.get() - self.weight());
    }
}

/// The files made by script that the controls of an engine hold.
#[derive(Default)]
struct Shelf {
    used: Rc<Cell<usize>>,
    /// The larger ones.
    known: Vec<Weak<Made>>,
}

impl Shelf {
    /// `None` if there is no room for it.
    fn put(&mut self, name: String, mime: String, bytes: Vec<u8>) -> Option<Rc<Made>> {
        let new = Made { name, mime, bytes, used: self.used.clone() };
        let large = new.bytes.len() >= SHARED;
        // Counted before anything else, as it takes that back when it goes.
        self.used.set(self.used.get() + new.weight());
        if large {
            self.known.retain(|m| m.strong_count() > 0);
            let same = |m: &Rc<Made>| m.name == new.name && m.mime == new.mime && m.bytes == new.bytes;
            if let Some(known) = self.known.iter().filter_map(Weak::upgrade).find(same) {
                return Some(known);
            }
        }
        if self.used.get() > MAX_MADE {
            return None;
        }
        let new = Rc::new(new);
        if large {
            self.known.push(Rc::downgrade(&new));
        }
        Some(new)
    }
}

#[derive(Default)]
struct Control {
    files: Vec<Held>,
    /// What the user has chosen. `None` if script came after that.
    told: Option<Vec<ChosenFile>>,
}

/// The files that the user has chosen in a document, by number.
pub(crate) struct Picks {
    origin: Origin,
    files: HashMap<u64, PickedFile>,
}

/// The files of the documents of an engine. Those of a document that has ended
/// are gone.
#[derive(Default)]
pub(crate) struct Lent {
    picks: Vec<Weak<RefCell<Picks>>>,
    made: Shelf,
}

impl Lent {
    /// An edited upload must resolve in this origin. A script-provided name is
    /// only metadata, even if its bytes exceed the available storage.
    pub(super) fn upload(&mut self, origin: &Origin, file: InputFile) -> Option<Held> {
        match file {
            InputFile::Chosen(id) => self.find(origin, id).map(Held::Picked),
            InputFile::Made { name, mime, bytes } => self.made.put(name, mime, bytes).map(Held::Made),
        }
    }

    /// A file, if a document of this origin has it.
    pub fn find(&self, origin: &Origin, id: u64) -> Option<PickedFile> {
        let all = self.picks.iter().filter_map(Weak::upgrade);
        all.filter(|p| p.borrow().origin == *origin).find_map(|p| p.borrow().files.get(&id).cloned())
    }

    /// For [`JsHost::read_file`](lean_js::JsHost::read_file).
    pub fn read(&self, origin: &Origin, id: u64, start: u64, into: &mut [u8]) -> bool {
        self.find(origin, id).is_some_and(|f| f.read_at(start, into).is_ok())
    }
}

/// What the file controls of a document hold.
#[derive(Default)]
pub(crate) struct Chosen {
    controls: HashMap<NodeId, Control>,
    picks: Option<Rc<RefCell<Picks>>>,
    /// The version of the document that this is about.
    seen: u64,
}

impl Chosen {
    /// Whether nothing would be lost without it.
    pub fn is_empty(&self) -> bool {
        self.controls.is_empty() && self.picks.is_none()
    }

    /// The user has chosen these files.
    pub fn choose(&mut self, lent: &mut Lent, origin: &Origin, control: NodeId, picked: Vec<PickedFile>) {
        let told = self.offer(lent, origin, &picked);
        self.controls.insert(control, Control { files: picked.into_iter().map(Held::Picked).collect(), told: Some(told) });
    }

    /// The user has dropped these files on the document, which can read them from now on.
    pub fn offer(&mut self, lent: &mut Lent, origin: &Origin, picked: &[PickedFile]) -> Vec<ChosenFile> {
        static IDS: AtomicU64 = AtomicU64::new(1);
        let mut told = Vec::new();
        for file in picked {
            let id = IDS.fetch_add(1, Ordering::Relaxed);
            let (name, stamp) = (file.name(), file.stamp);
            let since = stamp.and_then(|s| s.modified?.duration_since(UNIX_EPOCH).ok());
            told.push(ChosenFile {
                id,
                size: stamp.map_or(0, |s| s.size),
                mime: known_type(&name).unwrap_or_default().to_owned(),
                name: file.within.clone().unwrap_or(name),
                modified: since.map_or(0.0, |s| s.as_millis() as f64),
            });
            self.keep(lent, origin, id, file);
        }
        told
    }

    /// The same for one that script reads by its handle, maybe again and again.
    pub fn offer_once(&mut self, lent: &mut Lent, origin: &Origin, file: &PickedFile) -> Option<ChosenFile> {
        let known = self.picks.as_ref().and_then(|p| p.borrow().files.iter().find(|(_, f)| *f == file).map(|(id, _)| *id));
        let mut told = self.offer(lent, origin, std::slice::from_ref(file)).pop()?;
        if let Some(id) = known {
            if let Some(picks) = &self.picks {
                picks.borrow_mut().files.remove(&told.id);
            }
            told.id = id;
        }
        Some(told)
    }

    /// The file can be read under this number until the document ends.
    fn keep(&mut self, lent: &mut Lent, origin: &Origin, id: u64, file: &PickedFile) {
        let picks = self.picks.get_or_insert_with(|| {
            let new = Rc::new(RefCell::new(Picks { origin: origin.clone(), files: HashMap::new() }));
            lent.picks.retain(|p| p.strong_count() > 0);
            lent.picks.push(Rc::downgrade(&new));
            new
        });
        picks.borrow_mut().files.insert(id, file.clone());
    }

    /// For [`JsHost::files_set`](lean_js::JsHost::files_set). What the document
    /// must not have is left out; what is too much cannot be sent.
    pub fn set(&mut self, lent: &mut Lent, origin: &Origin, control: NodeId, files: Vec<InputFile>) {
        self.controls.remove(&control);
        let mut held = Vec::with_capacity(files.len());
        for file in files {
            held.push(match file {
                InputFile::Chosen(id) => {
                    let Some(file) = lent.find(origin, id) else { continue };
                    self.keep(lent, origin, id, &file);
                    Held::Picked(file)
                }
                InputFile::Made { name, mime, bytes } => match lent.made.put(name.clone(), mime, bytes) {
                    Some(made) => Held::Made(made),
                    None => Held::Picked(PickedFile { path: name.into(), stamp: None, number: None, within: None }),
                },
            });
        }
        self.controls.insert(control, Control { files: held, told: None });
    }

    /// For [`JsHost::chosen_files`](lean_js::JsHost::chosen_files).
    pub fn told(&self, control: NodeId) -> Option<Vec<ChosenFile>> {
        self.controls.get(&control).map_or(Some(Vec::new()), |c| c.told.clone())
    }

    /// What a control sends.
    pub fn of(&self, control: NodeId) -> &[Held] {
        self.controls.get(&control).map_or(&[], |c| &c.files)
    }

    /// Empties controls. The files can be read still.
    pub fn reset(&mut self, controls: &[NodeId]) {
        self.controls.retain(|n, _| !controls.contains(n));
    }

    /// Drops what is about nodes that are gone, as others get their names. Has to
    /// come before anything else that is about a node.
    pub fn tidy(&mut self, view: &DomView) {
        let seen = std::mem::replace(&mut self.seen, view.version);
        if self.controls.is_empty() {
            return;
        }
        match view.changes_since(seen) {
            Some(changes) => changes.for_each(|c| {
                if let DomChange::Freed { node } = c {
                    self.controls.remove(node);
                }
            }),
            // Nobody knows which ones are others now. Most are what they were.
            None => {
                let doc = view.document;
                self.controls.retain(|n, _| doc.is_alive(*n) && input_type(doc, *n).as_deref() == Some("file"));
            }
        }
    }

    /// Takes over what an earlier session of the document has known. What is new
    /// counts.
    pub fn inherit(&mut self, old: Chosen) {
        for (node, control) in old.controls {
            self.controls.entry(node).or_insert(control);
        }
        if let Some(old) = old.picks {
            match &self.picks {
                Some(new) => new.borrow_mut().files.extend(old.borrow_mut().files.drain()),
                None => self.picks = Some(old),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leanium-files-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn file_control_labels() {
        let files = [PickedFile::new("one".into()), PickedFile::new("two".into())];
        assert_eq!(PickedFile::label(&files[..1]).as_deref(), Some("one"));
        assert_eq!(PickedFile::label(&files).as_deref(), Some("2 files"));
    }

    #[test]
    fn a_number_is_good_for_its_document_and_its_origin() {
        let (a, b) = (Origin::Opaque(1), Origin::Opaque(2));
        let (one, two) = (NodeId::from_index(1).unwrap(), NodeId::from_index(2).unwrap());
        let path = scratch("a.txt", "0123456789");
        let mut lent = Lent::default();
        let (mut first, mut other, mut foreign) = (Chosen::default(), Chosen::default(), Chosen::default());
        first.choose(&mut lent, &a, one, vec![PickedFile::new(path.clone())]);
        let told = first.told(one).unwrap().remove(0);
        assert_eq!((told.name.as_str(), told.size, told.mime.as_str()), ("a.txt", 10, "text/plain"));
        assert!(told.modified > 1e12);
        let read = |lent: &Lent, origin, start, len| {
            let mut into = vec![0; len];
            lent.read(origin, told.id, start, &mut into).then(|| String::from_utf8(into).unwrap())
        };
        assert_eq!(read(&lent, &a, 2, 3).as_deref(), Some("234"));
        assert_eq!((read(&lent, &a, 8, 3), read(&lent, &a, u64::MAX, 1), read(&lent, &b, 0, 1)), (None, None, None));
        // Handed on within the origin, and to nobody else.
        foreign.set(&mut lent, &b, one, vec![InputFile::Chosen(told.id)]);
        assert_eq!((foreign.of(one).len(), foreign.told(one)), (0, None));
        other.set(&mut lent, &a, two, vec![InputFile::Chosen(told.id), InputFile::Chosen(told.id + 1000)]);
        assert_eq!(other.of(two).len(), 1);
        // Taken back, it can be read still.
        first.set(&mut lent, &a, one, Vec::new());
        assert_eq!((first.of(one).len(), first.told(one)), (0, None));
        first.reset(&[one]);
        assert_eq!(first.told(one), Some(Vec::new()));
        drop(first);
        assert!(read(&lent, &a, 0, 1).is_some(), "the other one has it too");
        drop(other);
        assert_eq!(read(&lent, &a, 0, 1), None);
        // Another time, another number.
        let mut again = Chosen::default();
        again.choose(&mut lent, &a, one, vec![PickedFile::new(path)]);
        assert_ne!(again.told(one).unwrap()[0].id, told.id);
    }

    #[test]
    fn a_file_that_has_changed_is_not_read() {
        let changes: [(&str, fn(&Path)); 5] = [
            ("longer", |p| fs::write(p, "what it is now, which is longer").unwrap()),
            ("later", |p| File::options().write(true).open(p).unwrap().set_modified(UNIX_EPOCH).unwrap()),
            ("gone", |p| fs::remove_file(p).unwrap()),
            ("folder", |p| {
                fs::remove_file(p).unwrap();
                fs::create_dir(p).unwrap();
            }),
            ("another", |p| {
                let time = fs::metadata(p).unwrap().modified().unwrap();
                let new = p.with_extension("new");
                fs::write(&new, "other text").unwrap();
                File::options().write(true).open(&new).unwrap().set_modified(time).unwrap();
                fs::rename(new, p).unwrap();
            }),
        ];
        for (name, change) in changes {
            let path = scratch(name, "0123456789");
            let file = PickedFile::new(path.clone());
            let mut reader = file.reader().unwrap();
            let mut two = [0; 2];
            file.read_at(4, &mut two).unwrap();
            assert_eq!(&two, b"45");
            assert_eq!(reader.read(&mut two).unwrap(), 2);
            change(&path);
            assert!(file.read_at(0, &mut two).is_err() && file.reader().is_err(), "{name}");
            // One that is being sent and only has another name by now is the same.
            if matches!(name, "longer" | "later") {
                assert!(reader.read(&mut two).is_err(), "{name}");
            }
            let _ = fs::remove_dir(&path);
        }
    }

    #[test]
    fn nobody_waits_for_a_pipe() {
        let path = scratch("pipe", "text");
        let file = PickedFile::new(path.clone());
        assert!(file.open_now().is_ok());
        fs::remove_file(&path).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
        // As if it had come after the first look.
        assert!(file.open_now().is_err() && file.reader().is_err());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn made_files_have_a_limit() {
        let (origin, mut lent, mut c) = (Origin::Opaque(1), Lent::default(), Chosen::default());
        let mut other = Chosen::default();
        let made = |fill: u8| vec![InputFile::Made { name: "n".into(), mime: String::new(), bytes: vec![fill; MAX_MADE / 2 + 1] }];
        let (one, two) = (NodeId::from_index(1).unwrap(), NodeId::from_index(2).unwrap());
        let is_made = |c: &Chosen, node| matches!(c.of(node), [Held::Made(_)]);
        c.set(&mut lent, &origin, one, made(1));
        c.set(&mut lent, &origin, one, made(2));
        assert!(is_made(&c, one), "the first one is gone");
        // The same bytes are there once, also for other documents.
        c.set(&mut lent, &origin, two, made(2));
        other.set(&mut lent, &Origin::Opaque(2), one, made(2));
        assert!(is_made(&c, two) && is_made(&other, one));
        // All documents have one limit.
        other.set(&mut lent, &Origin::Opaque(2), two, made(3));
        assert!(matches!(other.of(two), [Held::Picked(f)] if f.reader().is_err()));
        c.reset(&[one, two]);
        drop(other);
        assert_eq!(lent.made.used.get(), 0, "all is given back");
        c.set(&mut lent, &origin, one, made(3));
        assert!(is_made(&c, one));
        // Small ones count too, and so do names.
        let small = |n: usize| (0..n).map(|i| InputFile::Made { name: i.to_string(), mime: String::new(), bytes: Vec::new() }).collect();
        c.set(&mut lent, &origin, one, small(1000));
        assert!((1000 * EACH..2000 * EACH).contains(&lent.made.used.get()));
    }
}
