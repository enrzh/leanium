//! Files that the user has chosen in a control, and those that script has put
//! there.
//!
//! Script gets a number, a name, a size, a type and a time for each, never a
//! path. A number belongs to the document in which the user has chosen the file.
//! Others of its origin in the same engine can read it too, as script can hand
//! a `File` on to them; nobody else can, and no number is used twice. All of
//! them end with their document.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lean_dom::NodeId;
use lean_js::{ChosenFile, InputFile};

use super::forms::known_type;
use crate::security::Origin;

/// Bytes of files made by script that the controls of a document hold.
const MAX_MADE: usize = 256 << 20;

/// A file as it was when the user chose it. It can only be read as long as it
/// is that one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFile {
    path: PathBuf,
    /// `None` if it could not be read then.
    stamp: Option<Stamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
    /// Device and inode: another file may have taken its place.
    place: (u64, u64),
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
        PickedFile { path, stamp }
    }

    /// Where it is. Not for script.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    fn check(&self, about: io::Result<Metadata>) -> io::Result<Stamp> {
        let gone = || io::Error::other(format!("{} is not the file any more that was chosen", self.path.display()));
        self.stamp.filter(|s| about.is_ok_and(|m| Stamp::of(&m) == Some(*s))).ok_or_else(gone)
    }

    /// Its size, if it is still the same.
    pub(crate) fn size(&self) -> io::Result<u64> {
        Ok(self.check(fs::metadata(&self.path))?.size)
    }

    fn open(&self) -> io::Result<File> {
        // Opening what is no file could wait forever.
        self.size()?;
        File::open(&self.path)
    }

    fn read_at(&self, start: u64, into: &mut [u8]) -> io::Result<()> {
        let file = self.open()?;
        file.read_exact_at(into, start)?;
        // Not before: it may change meanwhile.
        self.check(file.metadata()).map(|_| ())
    }

    /// All of its bytes. Reading fails once it has changed.
    pub(crate) fn reader(&self) -> io::Result<impl Read + Send> {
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
    /// Made by script.
    Made { name: String, mime: String, bytes: Rc<[u8]> },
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
pub(crate) struct Lent(Vec<Weak<RefCell<Picks>>>);

impl Lent {
    /// A file, if a document of this origin has it.
    pub fn find(&self, origin: &Origin, id: u64) -> Option<PickedFile> {
        let all = self.0.iter().filter_map(Weak::upgrade);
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
}

impl Chosen {
    /// Whether nothing would be lost without it.
    pub fn is_empty(&self) -> bool {
        self.controls.is_empty() && self.picks.is_none()
    }

    /// The user has chosen these files.
    pub fn choose(&mut self, lent: &mut Lent, origin: &Origin, control: NodeId, paths: Vec<PathBuf>) {
        static IDS: AtomicU64 = AtomicU64::new(1);
        let (mut files, mut told) = (Vec::new(), Vec::new());
        for path in paths {
            let (id, file) = (IDS.fetch_add(1, Ordering::Relaxed), PickedFile::new(path));
            let (name, stamp) = (file.name(), file.stamp);
            let since = stamp.and_then(|s| s.modified?.duration_since(UNIX_EPOCH).ok());
            told.push(ChosenFile {
                id,
                size: stamp.map_or(0, |s| s.size),
                mime: known_type(&name).unwrap_or_default().to_owned(),
                name,
                modified: since.map_or(0.0, |s| s.as_millis() as f64),
            });
            self.keep(lent, origin, id, &file);
            files.push(Held::Picked(file));
        }
        self.controls.insert(control, Control { files, told: Some(told) });
    }

    /// The file can be read under this number until the document ends.
    fn keep(&mut self, lent: &mut Lent, origin: &Origin, id: u64, file: &PickedFile) {
        let picks = self.picks.get_or_insert_with(|| {
            let new = Rc::new(RefCell::new(Picks { origin: origin.clone(), files: HashMap::new() }));
            lent.0.retain(|p| p.strong_count() > 0);
            lent.0.push(Rc::downgrade(&new));
            new
        });
        picks.borrow_mut().files.insert(id, file.clone());
    }

    /// For [`JsHost::files_set`](lean_js::JsHost::files_set). What the document
    /// must not have is left out; what is too much cannot be sent.
    pub fn set(&mut self, lent: &mut Lent, origin: &Origin, control: NodeId, files: Vec<InputFile>) {
        self.controls.remove(&control);
        let mut made: usize = self.controls.values().flat_map(|c| &c.files).map(Held::len).sum();
        let mut held = Vec::with_capacity(files.len());
        for file in files {
            held.push(match file {
                InputFile::Chosen(id) => {
                    let Some(file) = lent.find(origin, id) else { continue };
                    self.keep(lent, origin, id, &file);
                    Held::Picked(file)
                }
                InputFile::Made { name, bytes, .. } if made.saturating_add(bytes.len()) > MAX_MADE => {
                    Held::Picked(PickedFile { path: name.into(), stamp: None })
                }
                InputFile::Made { name, mime, bytes } => {
                    made += bytes.len();
                    Held::Made { name, mime, bytes: bytes.into() }
                }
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

    /// The node is gone, and its name is free.
    pub fn forget(&mut self, control: NodeId) {
        self.controls.remove(&control);
    }
}

impl Held {
    fn len(&self) -> usize {
        match self {
            Held::Picked(_) => 0,
            Held::Made { bytes, .. } => bytes.len(),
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
    fn a_number_is_good_for_its_document_and_its_origin() {
        let (a, b) = (Origin::Opaque(1), Origin::Opaque(2));
        let (one, two) = (NodeId::from_index(1).unwrap(), NodeId::from_index(2).unwrap());
        let path = scratch("a.txt", "0123456789");
        let mut lent = Lent::default();
        let (mut first, mut other, mut foreign) = (Chosen::default(), Chosen::default(), Chosen::default());
        first.choose(&mut lent, &a, one, vec![path.clone()]);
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
        again.choose(&mut lent, &a, one, vec![path]);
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
    fn made_files_have_a_limit() {
        let (origin, mut lent, mut c) = (Origin::Opaque(1), Lent::default(), Chosen::default());
        let made = || vec![InputFile::Made { name: "n".into(), mime: String::new(), bytes: vec![0; MAX_MADE / 2 + 1] }];
        let (one, two) = (NodeId::from_index(1).unwrap(), NodeId::from_index(2).unwrap());
        c.set(&mut lent, &origin, one, made());
        c.set(&mut lent, &origin, one, made());
        assert!(matches!(c.of(one), [Held::Made { .. }]));
        c.set(&mut lent, &origin, two, made());
        assert!(matches!(c.of(two), [Held::Picked(f)] if f.reader().is_err()));
    }
}
