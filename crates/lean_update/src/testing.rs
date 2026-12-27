//! What the tests need: folders that go again, archives, apps that are none, and keys of their own.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

use crate::archive::ROOT;
use crate::list::{digits, Entry};
use crate::signature::PROGRAMS;
use crate::Version;

/// A folder for one test.
pub struct Folder(PathBuf);

impl Folder {
    pub fn new(name: &str) -> Folder {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("lean_update-{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The folder for such things is behind a link.
        Folder(dir.canonicalize().unwrap())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Signs lists with a key that nobody else has.
pub struct Signer(Ed25519KeyPair);

impl Signer {
    pub fn new() -> Signer {
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Signer(Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap())
    }

    pub fn public(&self) -> [u8; 32] {
        self.0.public_key().as_ref().try_into().unwrap()
    }

    pub fn sign(&self, text: &str) -> Vec<u8> {
        format!("{text}sign {}\n", digits(self.0.sign(text.as_bytes()).as_ref())).into_bytes()
    }
}

pub fn pack(tar: &[u8]) -> Vec<u8> {
    let mut to = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    to.write_all(tar).unwrap();
    to.finish().unwrap()
}

#[derive(Default)]
pub struct Tar(Vec<u8>);

impl Tar {
    fn head(mut self, kind: u8, name: &str, link: &str, mode: u32, size: u64) -> Tar {
        let mut head = [0u8; 512];
        let mut put = |at: usize, bytes: &[u8]| head[at..at + bytes.len()].copy_from_slice(bytes);
        let (before, name) = match name.len() {
            0..=100 => ("", name),
            _ => name.rsplit_once('/').unwrap(),
        };
        put(0, name.as_bytes());
        put(100, format!("{mode:07o}\0").as_bytes());
        put(124, format!("{size:011o}\0").as_bytes());
        put(148, b"        ");
        put(156, &[kind]);
        put(157, link.as_bytes());
        put(257, b"ustar\x0000");
        put(345, before.as_bytes());
        let sum: u32 = head.iter().map(|b| u32::from(*b)).sum();
        head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        self.0.extend(head);
        self
    }

    pub fn entry(self, kind: u8, name: &str, link: &str, mode: u32, data: &[u8]) -> Tar {
        let mut tar = self.head(kind, name, link, mode, data.len() as u64);
        tar.0.extend(data);
        tar.0.resize(tar.0.len().next_multiple_of(512), 0);
        tar
    }

    pub fn file(self, name: &str, mode: u32, data: &[u8]) -> Tar {
        self.entry(b'0', name, "", mode, data)
    }

    pub fn folder(self, name: &str) -> Tar {
        self.entry(b'5', name, "", 0o755, b"")
    }

    /// A file that says how long it is, and nothing of it.
    pub fn claims(self, name: &str, size: u64) -> Tar {
        self.head(b'0', name, "", 0o644, size)
    }

    pub fn end(mut self) -> Vec<u8> {
        self.0.extend([0; 1024]);
        self.0
    }
}

fn plist(version: Version) -> String {
    format!("<plist><dict>\n<key>CFBundleShortVersionString</key>\n\t<string>{version}</string>\n</dict></plist>\n")
}

/// The archive of an app whose programs say which version they are of.
pub fn app_archive(version: Version) -> Vec<u8> {
    let start = Tar::default().folder(ROOT).folder("Leanium.app/Contents").folder("Leanium.app/Contents/MacOS").folder("Leanium.app/Contents/Helpers");
    let tar = start.file("Leanium.app/Contents/Info.plist", 0o644, plist(version).as_bytes());
    let all = PROGRAMS.iter().fold(tar, |t, p| t.file(&format!("Leanium.app/Contents/{p}"), 0o755, version.to_string().as_bytes()));
    pack(&all.end())
}

/// The same on the disk. Returns where the window is.
pub fn make_app(at: &Path, version: Version) -> PathBuf {
    let programs = at.join("Contents");
    ["MacOS", "Helpers"].iter().for_each(|f| std::fs::create_dir_all(programs.join(f)).unwrap());
    std::fs::write(at.join("Contents/Info.plist"), plist(version)).unwrap();
    PROGRAMS.iter().for_each(|p| std::fs::write(programs.join(p), version.to_string()).unwrap());
    programs.join(PROGRAMS[0])
}

/// The version that all programs of an app say they are of.
pub fn version_of(app: &Path) -> Version {
    let all: Vec<String> = PROGRAMS.iter().map(|p| std::fs::read_to_string(app.join("Contents").join(p)).unwrap()).collect();
    assert!(all.iter().all(|v| *v == all[0]), "{all:?}");
    Version::parse(&all[0]).unwrap()
}

pub fn entry(archive: &[u8], address: &str) -> Entry {
    let hash = ring::digest::digest(&ring::digest::SHA256, archive);
    Entry {
        version: Version([0, 0, 2]),
        system: crate::SYSTEM.into(),
        needs: Version([11, 0, 0]),
        length: archive.len() as u64,
        hash: hash.as_ref().try_into().unwrap(),
        address: address.into(),
    }
}
