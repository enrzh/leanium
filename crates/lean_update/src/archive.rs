//! The archive with the app: a `tar` file in the plain old format (`ustar`), packed with `gzip`.
//!
//! Its hash is in the signed list, so it is what somebody has made for us. It is still read as if
//! it were not: there are only folders and ordinary files, all of them in [`ROOT`], each folder
//! comes before what is in it, and nothing is there twice. As no link is ever made, no name leads
//! out of the new folder that all of it goes to.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use flate2::bufread::GzDecoder;

/// The app in the archive.
pub const ROOT: &str = "Leanium.app";
const BLOCK: usize = 512;
/// Files and folders.
const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 12;
/// Bytes of all files together.
const MAX_BYTES: u64 = 2 << 30;
/// Zeros after the end; `tar` fills up its last record.
const MAX_END: u64 = 1 << 20;

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("The archive is broken: {why}"))
}

/// A number in the head of an entry.
fn octal(field: &[u8]) -> Option<u64> {
    let end = field.iter().position(|b| matches!(b, 0 | b' ')).unwrap_or(field.len());
    let (digits, rest) = field.split_at(end);
    if digits.is_empty() || rest.iter().any(|b| !matches!(b, 0 | b' ')) {
        return None;
    }
    digits.iter().try_fold(0u64, |n, d| matches!(d, b'0'..=b'7').then(|| n.checked_mul(8)?.checked_add(u64::from(d - b'0')))?)
}

fn text(field: &[u8]) -> Option<&str> {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    let (text, rest) = field.split_at(end);
    std::str::from_utf8(text).ok().filter(|_| rest.iter().all(|b| *b == 0))
}

/// Where an entry goes, from the folder of the archive.
fn path_of(name: &str) -> Option<PathBuf> {
    // ASCII only: other letters can be written in several ways, which are one name to the system.
    let plain = |p: &str| !p.is_empty() && p != "." && p != ".." && p.bytes().all(|b| (b' '..=b'~').contains(&b) && !matches!(b, b'\\' | b':'));
    let parts: Vec<&str> = name.split('/').collect();
    (parts.first() == Some(&ROOT) && parts.len() <= MAX_DEPTH && parts.iter().all(|p| plain(p))).then(|| parts.iter().collect())
}

struct Entry {
    path: PathBuf,
    is_folder: bool,
    runs: bool,
    size: u64,
}

fn head(block: &[u8; BLOCK]) -> Option<Entry> {
    let sum: u64 = block.iter().enumerate().map(|(i, b)| u64::from(if (148..156).contains(&i) { b' ' } else { *b })).sum();
    if octal(&block[148..156])? != sum || &block[257..263] != b"ustar\0" {
        return None;
    }
    let is_folder = match block[156] {
        b'0' => false,
        b'5' => true,
        // Links, devices, and whatever else.
        _ => return None,
    };
    let (name, before) = (text(&block[..100])?, text(&block[345..500])?);
    let name = if is_folder { name.strip_suffix('/').unwrap_or(name) } else { name };
    let whole = if before.is_empty() { name.to_owned() } else { format!("{before}/{name}") };
    let size = octal(&block[124..136])?;
    if is_folder && size != 0 {
        return None;
    }
    Some(Entry { path: path_of(&whole)?, is_folder, runs: octal(&block[100..108])? & 0o100 != 0, size })
}

/// Unpacks the archive into `to`, which has to be a new, empty folder that nobody else can write to.
/// Returns where the app is.
///
/// # Errors
///
/// Those of the disk, and [`io::ErrorKind::InvalidData`]. What was unpacked until then is still there.
pub fn unpack(archive: &Path, to: &Path) -> io::Result<PathBuf> {
    let mut from = GzDecoder::new(BufReader::new(File::open(archive)?));
    let (mut entries, mut left) = (0, MAX_BYTES);
    let mut block = [0; BLOCK];
    loop {
        from.read_exact(&mut block)?;
        if block == [0; BLOCK] {
            break;
        }
        let entry = head(&block).ok_or_else(|| bad("an entry is not a plain file or folder"))?;
        entries += 1;
        left = left.checked_sub(entry.size).filter(|_| entries <= MAX_ENTRIES).ok_or_else(|| bad("there is too much in it"))?;
        // Neither goes over what is there, and both need the folder around it.
        let path = to.join(&entry.path);
        if entry.is_folder {
            DirBuilder::new().mode(0o755).create(&path)?;
            continue;
        }
        let mut file = OpenOptions::new().write(true).create_new(true).mode(if entry.runs { 0o755 } else { 0o644 }).open(&path)?;
        if io::copy(&mut (&mut from).take(entry.size), &mut file)? != entry.size {
            return Err(bad("it ends too early"));
        }
        file.flush()?;
        file.sync_all()?;
        let rest = (entry.size.next_multiple_of(BLOCK as u64) - entry.size) as usize;
        from.read_exact(&mut block[..rest])?;
    }
    // To the end, so that the checksum of the packed file is looked at as well.
    let mut end = Vec::new();
    (&mut from).take(MAX_END + 1).read_to_end(&mut end)?;
    if end.len() < BLOCK || end.len() as u64 > MAX_END || end.iter().any(|b| *b != 0) {
        return Err(bad("something comes after its end"));
    }
    let app = to.join(ROOT);
    if entries == 0 || !std::fs::symlink_metadata(&app)?.is_dir() {
        return Err(bad("there is no app in it"));
    }
    Ok(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{pack, Folder, Tar};

    fn unpacked(dir: &Folder, name: &str, tar: Vec<u8>) -> io::Result<PathBuf> {
        let (archive, to) = (dir.join(&format!("{name}.gz")), dir.join(name));
        std::fs::write(&archive, pack(&tar)).unwrap();
        std::fs::create_dir(&to).unwrap();
        unpack(&archive, &to)
    }

    fn app() -> Tar {
        Tar::default().folder("Leanium.app/").folder("Leanium.app/Contents")
    }

    #[test]
    fn files_and_folders_come_out() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Folder::new("archive-good");
        let long = format!("Leanium.app/Contents/{}/{}", "a".repeat(90), "b".repeat(90));
        let tar = app()
            .file("Leanium.app/Contents/run", 0o4777, &[7; 1000])
            .file("Leanium.app/Contents/empty", 0o666, b"")
            .folder(long.rsplit_once('/').unwrap().0)
            .file(&long, 0o644, b"long");
        let at = unpacked(&dir, "good", tar.end()).unwrap();
        assert_eq!(std::fs::read(at.join("Contents/run")).unwrap(), [7; 1000]);
        let mode = |name: &str| std::fs::metadata(at.join(name)).unwrap().permissions().mode() & 0o7133;
        assert_eq!((mode("Contents/run"), mode("Contents/empty")), (0o111, 0));
        assert_eq!(std::fs::read(dir.join("good").join(long)).unwrap(), b"long");
    }

    #[test]
    fn nothing_leaves_the_folder() {
        let dir = Folder::new("archive-bad");
        std::fs::write(dir.join("outside"), b"as it was").unwrap();
        let bad: Vec<(&str, Tar)> = vec![
            ("up", app().file("Leanium.app/../../outside", 0o644, b"x")),
            ("up2", app().file("../outside", 0o644, b"x")),
            ("root", app().file("/outside", 0o644, b"x")),
            ("dot", app().file("Leanium.app/./x", 0o644, b"x")),
            ("two", app().file("Leanium.app//x", 0o644, b"x")),
            ("beside", app().file("Other.app/x", 0o644, b"x")),
            ("only", Tar::default().file("Leanium.app", 0o644, b"x")),
            ("symbolic", app().entry(b'2', "Leanium.app/link", "../../outside", 0o777, b"")),
            ("hard", app().entry(b'1', "Leanium.app/link", "../../outside", 0o777, b"")),
            ("device", app().entry(b'3', "Leanium.app/link", "", 0o777, b"")),
            ("pax", app().entry(b'x', "Leanium.app/x", "", 0o644, b"11 path=/x\n")),
            ("gnu", app().entry(b'L', "Leanium.app/x", "", 0o644, b"/outside\0")),
            ("old", app().entry(0, "Leanium.app/x", "", 0o644, b"")),
            ("letters", app().file("Leanium.app/\u{e4}", 0o644, b"x")),
            ("colon", app().file("Leanium.app/a:b", 0o644, b"x")),
            ("twice", app().file("Leanium.app/x", 0o644, b"1").file("Leanium.app/x", 0o644, b"2")),
            ("into", app().file("Leanium.app/x", 0o644, b"1").file("Leanium.app/x/y", 0o644, b"2")),
            ("none", app().file("Leanium.app/no/y", 0o644, b"2")),
            ("deep", app().folder(&format!("Leanium.app{}", "/a".repeat(12)))),
            ("empty", Tar::default()),
        ];
        for (name, tar) in bad {
            assert!(unpacked(&dir, name, tar.end()).is_err(), "{name}");
            assert_eq!(std::fs::read(dir.join("outside")).unwrap(), b"as it was", "{name}");
        }
        assert!(!Path::new("/outside").exists());
    }

    #[test]
    fn broken_ones_are_an_error_and_nothing_else() {
        let dir = Folder::new("archive-cut");
        let whole = app().file("Leanium.app/Contents/x", 0o644, &[1; 700]).end();
        let mut after = whole.clone();
        after.push(1);
        assert!(unpacked(&dir, "after", after).is_err());
        assert!(unpacked(&dir, "long-end", [&whole[..], &vec![0; MAX_END as usize + 1]].concat()).is_err());
        for cut in [0, 100, 512, 1536, 2000, 2048 + 512] {
            assert!(unpacked(&dir, &format!("cut{cut}"), whole[..cut].to_vec()).is_err(), "{cut}");
        }
        // One bit of a head.
        for at in (0..512).step_by(7) {
            let mut bad = whole.clone();
            bad[at] ^= 1;
            assert!(unpacked(&dir, &format!("bit{at}"), bad).is_err(), "{at}");
        }
        // One of the packed file, and a cut in it.
        let packed = pack(&whole);
        for (i, bad) in [packed[..packed.len() - 4].to_vec(), [&packed[..packed.len() - 8], &[9; 8]].concat()].into_iter().enumerate() {
            let (archive, to) = (dir.join("packed"), dir.join(&format!("packed{i}")));
            std::fs::write(&archive, bad).unwrap();
            std::fs::create_dir(&to).unwrap();
            assert!(unpack(&archive, &to).is_err(), "{i}");
        }
        // It says that it is longer than anything may be.
        assert!(unpacked(&dir, "huge", app().claims("Leanium.app/x", 0o77_777_777_777).end()).is_err());
        assert_eq!((octal(b"0000644\0"), octal(b"8\0"), octal(b"\0"), octal(b"1 2"), octal(b"-1\0")), (Some(0o644), None, None, None, None));
    }
}
