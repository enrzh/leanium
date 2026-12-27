//! An extension that comes as one file: a `zip`, or a `crx`, which is one with a signature in front.
//!
//! Whoever made it is a stranger. So it is read as a whole before anything of it is on the disk:
//! only plain files with plain names, nothing twice, every size and checksum as it says, and limits
//! on all of it. A signature only shows that the file is whole and which name the extension has; it
//! says nothing about who made it.

use std::collections::HashSet;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use flate2::read::DeflateDecoder;
use flate2::Crc;
use ring::{digest, signature};

/// Bytes of the file itself.
pub const MAX_PACKED: u64 = 64 << 20;
/// Files and folders.
const MAX_ENTRIES: usize = 8192;
/// Bytes of one file, and of all together.
const MAX_FILE: u64 = 32 << 20;
const MAX_BYTES: u64 = 192 << 20;
const MAX_DEPTH: usize = 16;
const MAX_NAME: usize = 240;
/// Bytes before the `zip` in a `crx`.
const MAX_HEAD: usize = 1 << 20;
/// Signatures in it.
const MAX_PROOFS: usize = 16;

/// Reads bytes from the front; `None` if there are not enough.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn u16(&mut self) -> Option<usize> {
        self.take(2)?.try_into().ok().map(|b| usize::from(u16::from_le_bytes(b)))
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4)?.try_into().ok().map(u32::from_le_bytes)
    }

    fn varint(&mut self) -> Option<u64> {
        let mut n = 0u64;
        for i in 0..10 {
            let b = *self.take(1)?.first()?;
            n |= u64::from(b & 0x7f).checked_shl(7 * i)?;
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
        None
    }

    /// A field of a message in the form of protocol buffers: its number, and what is in it if that
    /// has a length of its own.
    fn field(&mut self) -> Option<(u64, &'a [u8])> {
        let key = self.varint()?;
        let inside = match key & 7 {
            0 => {
                self.varint()?;
                &[]
            }
            1 => {
                self.take(8)?;
                &[]
            }
            2 => {
                let length = usize::try_from(self.varint()?).ok()?;
                self.take(length)?
            }
            5 => {
                self.take(4)?;
                &[]
            }
            _ => return None,
        };
        Some((key >> 3, inside))
    }
}

/// The name of an extension with this public key: the first half of its hash, in the letters a to p.
pub fn id_of_key(key: &[u8]) -> String {
    letters(digest::digest(&digest::SHA256, key).as_ref())
}

fn letters(hash: &[u8]) -> String {
    hash.iter().take(16).flat_map(|b| [b >> 4, b & 15]).map(|n| char::from(b'a' + n)).collect()
}

/// What a DER element with this tag has in it, and what follows.
fn der(from: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let mut c = Cursor(from);
    if c.take(1)? != [tag] {
        return None;
    }
    let first = usize::from(*c.take(1)?.first()?);
    let length = match first {
        0..=0x7f => first,
        0x81..=0x83 => c.take(first - 0x80)?.iter().fold(0, |n, b| (n << 8) | usize::from(*b)),
        _ => return None,
    };
    let inside = c.take(length)?;
    Some((inside, c.0))
}

/// The key itself in a `SubjectPublicKeyInfo`.
fn bare_key(info: &[u8]) -> Option<&[u8]> {
    let (all, _) = der(info, 0x30)?;
    let (_, rest) = der(all, 0x30)?;
    let (bits, _) = der(rest, 0x03)?;
    // How many bits of the last byte do not count.
    bits.split_first().filter(|(unused, _)| **unused == 0).map(|(_, key)| key)
}

/// The `zip` in a `crx`, and the name of the extension.
///
/// Every signature has to be right, and one has to be by the key that the name comes from.
fn open_crx(file: &[u8]) -> Result<(&[u8], String), &'static str> {
    const CUT: &str = "its head is broken";
    let mut c = Cursor(file);
    c.take(4).ok_or(CUT)?;
    if c.u32().ok_or(CUT)? != 3 {
        return Err("only version 3 of the format is known");
    }
    let length = c.u32().and_then(|n| usize::try_from(n).ok()).filter(|n| *n <= MAX_HEAD).ok_or(CUT)?;
    let mut head = Cursor(c.take(length).ok_or(CUT)?);
    let zip = c.0;
    let (mut proofs, mut signed) = (Vec::new(), None);
    while !head.0.is_empty() {
        match head.field().ok_or(CUT)? {
            (2, proof) => proofs.push((true, proof)),
            (3, proof) => proofs.push((false, proof)),
            (10000, data) if signed.is_none() => signed = Some(data),
            (10000, _) => return Err(CUT),
            _ => {}
        }
    }
    let signed = signed.ok_or("it has no signature")?;
    let mut name = None;
    let mut inside = Cursor(signed);
    while !inside.0.is_empty() {
        if let (1, id) = inside.field().ok_or(CUT)? {
            name = Some(id);
        }
    }
    let name = name.filter(|id| id.len() == 16).ok_or(CUT)?;
    if proofs.is_empty() || proofs.len() > MAX_PROOFS {
        return Err("it has no signature");
    }
    let mut message = Vec::with_capacity(zip.len().saturating_add(signed.len()).saturating_add(20));
    message.extend_from_slice(b"CRX3 SignedData\0");
    message.extend_from_slice(&u32::try_from(signed.len()).map_err(|_| CUT)?.to_le_bytes());
    message.extend_from_slice(signed);
    message.extend_from_slice(zip);
    let mut named = false;
    for (rsa, proof) in proofs {
        let (mut key, mut mark) = (None, None);
        let mut proof = Cursor(proof);
        while !proof.0.is_empty() {
            match proof.field().ok_or(CUT)? {
                (1, k) => key = Some(k),
                (2, s) => mark = Some(s),
                _ => {}
            }
        }
        let (key, mark) = key.zip(mark).ok_or(CUT)?;
        let bare = bare_key(key).ok_or("a key in it is broken")?;
        let how: &dyn signature::VerificationAlgorithm = match rsa {
            true => &signature::RSA_PKCS1_2048_8192_SHA256,
            false => &signature::ECDSA_P256_SHA256_ASN1,
        };
        signature::UnparsedPublicKey::new(how, bare).verify(&message, mark).map_err(|_| "a signature in it is wrong")?;
        named |= digest::digest(&digest::SHA256, key).as_ref().get(..16) == Some(name);
    }
    if !named {
        return Err("it is not signed by the key that its name comes from");
    }
    Ok((zip, letters(name)))
}

/// A file in the `zip`.
struct Entry<'a> {
    name: &'a str,
    /// Whether it is a folder.
    folder: bool,
    packed: &'a [u8],
    deflated: bool,
    size: u64,
    crc: u32,
}

/// Whether a name leads to a file below the folder, and to the same one on every system.
fn is_plain(name: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty() && !p.starts_with('.') && !p.ends_with([' ', '.']) && p.bytes().all(|b| (b' '..=b'~').contains(&b) && !matches!(b, b'\\' | b':'))
    };
    name.len() <= MAX_NAME && name.split('/').count() <= MAX_DEPTH && name.split('/').all(part)
}

/// What nobody needs, but some programs put there.
fn is_litter(name: &str) -> bool {
    name.starts_with("__MACOSX/") || name.split('/').any(|p| matches!(p, ".DS_Store" | "Thumbs.db"))
}

/// The list at the end of the file, compared with what is before each file.
fn entries(zip: &[u8]) -> Result<Vec<Entry<'_>>, &'static str> {
    const CUT: &str = "it is no whole zip file";
    // The end has a comment of any length, so it is looked for from behind.
    let last = zip.len().checked_sub(22).ok_or(CUT)?;
    let first = last.saturating_sub(65535);
    let whole = |at: &usize| {
        let mut c = Cursor(zip.get(*at..).unwrap_or_default());
        let begins = c.take(4) == Some(b"PK\x05\x06");
        begins && c.take(16).is_some() && c.u16() == Some(c.0.len())
    };
    let end = (first..=last).rev().find(whole).ok_or(CUT)?;
    let mut c = Cursor(zip.get(end + 4..).ok_or(CUT)?);
    let (disk, start_disk, here, count) = (c.u16(), c.u16(), c.u16(), c.u16());
    if (disk, start_disk) != (Some(0), Some(0)) || here != count {
        return Err("it is in several parts");
    }
    let count = count.filter(|n| *n <= MAX_ENTRIES).ok_or("it has too many files")?;
    let mut offset = || c.u32().and_then(|n| usize::try_from(n).ok()).ok_or(CUT);
    let (length, start) = (offset()?, offset()?);
    if start.checked_add(length) != Some(end) {
        return Err(CUT);
    }
    let mut list = Cursor(zip.get(start..end).ok_or(CUT)?);
    let (mut out, mut names, mut total) = (Vec::with_capacity(count), HashSet::new(), 0u64);
    for _ in 0..count {
        if list.take(4).ok_or(CUT)? != b"PK\x01\x02" {
            return Err(CUT);
        }
        let made_by = list.u16().ok_or(CUT)?;
        list.u16().ok_or(CUT)?;
        let flags = list.u16().ok_or(CUT)?;
        let method = list.u16().ok_or(CUT)?;
        list.take(4).ok_or(CUT)?;
        let crc = list.u32().ok_or(CUT)?;
        let packed = list.u32().ok_or(CUT)?;
        let size = u64::from(list.u32().ok_or(CUT)?);
        let (name, extra, comment) = (list.u16().ok_or(CUT)?, list.u16().ok_or(CUT)?, list.u16().ok_or(CUT)?);
        list.take(4).ok_or(CUT)?;
        let attributes = list.u32().ok_or(CUT)?;
        let at = list.u32().and_then(|n| usize::try_from(n).ok()).ok_or(CUT)?;
        let name = list.take(name).ok_or(CUT)?;
        list.take(extra).and_then(|_| list.take(comment)).ok_or(CUT)?;
        // Encrypted, or a patch.
        if flags & 0x61 != 0 || !matches!(method, 0 | 8) {
            return Err("a file in it is packed in a way that is not known");
        }
        // What Unix says of it: a plain file, a folder, or nothing.
        if made_by >> 8 == 3 && !matches!(attributes >> 28, 0 | 4 | 8) {
            return Err("it has something in it that is no plain file");
        }
        let mut before = Cursor(zip.get(at..start).ok_or(CUT)?);
        let same = before.take(4) == Some(b"PK\x03\x04") && before.take(22).is_some();
        let (name_there, extra_there) = (before.u16().ok_or(CUT)?, before.u16().ok_or(CUT)?);
        if !same || before.take(name_there) != Some(name) {
            return Err(CUT);
        }
        before.take(extra_there).ok_or(CUT)?;
        let packed = usize::try_from(packed).ok().and_then(|n| before.take(n)).ok_or(CUT)?;
        let name = std::str::from_utf8(name).map_err(|_| "a file in it has a name that is not plain")?;
        if is_litter(name) {
            continue;
        }
        let folder = name.ends_with('/');
        let name = name.strip_suffix('/').unwrap_or(name);
        if !is_plain(name) {
            return Err("a file in it has a name that is not plain");
        }
        total = total.saturating_add(size);
        if size > MAX_FILE || total > MAX_BYTES || folder && size != 0 {
            return Err("there is too much in it");
        }
        // Two names that differ in case only are one to most disks.
        if !names.insert(name.to_ascii_lowercase()) {
            return Err("a file is in it twice");
        }
        out.push(Entry { name, folder, packed, deflated: method == 8, size, crc });
    }
    if !list.0.is_empty() {
        return Err(CUT);
    }
    Ok(out)
}

fn unpacked(entry: &Entry) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    if entry.deflated {
        // One more than it says, to see whether that is all.
        DeflateDecoder::new(entry.packed).take(entry.size.saturating_add(1)).read_to_end(&mut bytes).ok()?;
    } else {
        bytes.extend_from_slice(entry.packed);
    }
    let mut crc = Crc::new();
    crc.update(&bytes);
    (bytes.len() as u64 == entry.size && crc.sum() == entry.crc).then_some(bytes)
}

/// Unpacks a `zip` or `crx` into `to`, which has to be a new, empty folder that nobody else writes to.
/// Returns the name that the signature gives the extension, if it has one.
///
/// # Errors
///
/// Those of the disk, and [`io::ErrorKind::InvalidData`] with what is wrong with the file. What was
/// unpacked until then is still there.
pub fn unpack(file: &[u8], to: &Path) -> io::Result<Option<String>> {
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, format!("The file is refused: {why}"));
    if file.len() as u64 > MAX_PACKED {
        return Err(bad("it is too large"));
    }
    let (zip, id) = match file.starts_with(b"Cr24") {
        true => open_crx(file).map(|(zip, id)| (zip, Some(id))).map_err(bad)?,
        false => (file, None),
    };
    let entries = entries(zip).map_err(bad)?;
    if !entries.iter().any(|e| e.name == "manifest.json" && !e.folder) {
        return Err(bad("there is no manifest.json in it"));
    }
    for entry in &entries {
        let path = to.join(entry.name);
        let folder = if entry.folder { Some(path.as_path()) } else { path.parent() };
        if let Some(folder) = folder {
            DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
        }
        if !entry.folder {
            let bytes = unpacked(entry).ok_or_else(|| bad("a file in it is broken"))?;
            OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?.write_all(&bytes)?;
        }
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    /// A folder that goes with the test.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let at = std::env::temp_dir().join(format!("lean-package-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&at).unwrap();
            Folder(at)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = Crc::new();
        crc.update(bytes);
        crc.sum()
    }

    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut list) = (Vec::new(), Vec::new());
        for (name, bytes) in files {
            let deflated = bytes.len() > 10;
            let mut packed = bytes.to_vec();
            if deflated {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(bytes).unwrap();
                packed = e.finish().unwrap();
            }
            let mut common = vec![0, 0, if deflated { 8 } else { 0 }, 0, 0, 0, 0, 0];
            common.extend(crc(bytes).to_le_bytes());
            common.extend((packed.len() as u32).to_le_bytes());
            common.extend((bytes.len() as u32).to_le_bytes());
            common.extend((name.len() as u16).to_le_bytes());
            common.extend([0, 0]);
            list.extend(b"PK\x01\x02\x14\x03\x14\0");
            list.extend(&common);
            list.extend([0; 6]);
            list.extend((0o100644u32 << 16).to_le_bytes());
            list.extend((out.len() as u32).to_le_bytes());
            list.extend(name.as_bytes());
            out.extend(b"PK\x03\x04\x14\0");
            out.extend(&common);
            out.extend(name.as_bytes());
            out.extend(&packed);
        }
        let (start, count) = (out.len() as u32, (files.len() as u16).to_le_bytes());
        out.extend(&list);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend(count);
        out.extend(count);
        out.extend((list.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    fn field(number: u64, inside: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for mut n in [number << 3 | 2, inside.len() as u64] {
            while n >= 0x80 {
                out.push(n as u8 | 0x80);
                n >>= 7;
            }
            out.push(n as u8);
        }
        out.extend(inside);
        out
    }

    fn crx(zip: &[u8]) -> (Vec<u8>, String) {
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &random).unwrap();
        let mut info = vec![0x30, 0x59, 0x30, 0x13, 6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1, 6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7, 3, 0x42, 0];
        info.extend(pair.public_key().as_ref());
        let signed = field(1, &digest::digest(&digest::SHA256, &info).as_ref()[..16]);
        let message = [b"CRX3 SignedData\0", &(signed.len() as u32).to_le_bytes()[..], &signed, zip].concat();
        let mark = pair.sign(&random, &message).unwrap();
        let head = [field(3, &[field(1, &info), field(2, mark.as_ref())].concat()), field(10000, &signed)].concat();
        ([b"Cr24\x03\0\0\0", &(head.len() as u32).to_le_bytes()[..], &head, zip].concat(), id_of_key(&info))
    }

    const MANIFEST: (&str, &[u8]) = ("manifest.json", b"{\"manifest_version\": 3}");

    #[test]
    fn files_come_out_of_both() {
        let plain = zip(&[MANIFEST, ("js/a.js", b"1"), ("js/b/c.js", &[b'x'; 5000]), ("__MACOSX/._a", b"?")]);
        let dir = Folder::new("good");
        assert_eq!(unpack(&plain, &dir.0).unwrap(), None);
        assert_eq!(std::fs::read(dir.0.join("js/b/c.js")).unwrap(), [b'x'; 5000]);
        assert!(!dir.0.join("__MACOSX").exists());
        let (signed, id) = crx(&plain);
        let dir = Folder::new("signed");
        assert_eq!(unpack(&signed, &dir.0).unwrap(), Some(id.clone()));
        assert!(id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b)), "{id}");
        assert_eq!(std::fs::read(dir.0.join("js/a.js")).unwrap(), b"1");
    }

    #[test]
    fn names_that_lead_elsewhere_are_refused() {
        for (i, name) in ["../x", "/x", "a/../../x", "a//x", "a\\x", "c:x", ".hidden", "a/.", "MANIFEST.json", "\u{e4}"].iter().enumerate() {
            let dir = Folder::new(&format!("name{i}"));
            assert!(unpack(&zip(&[MANIFEST, (name, b"x")]), &dir.0).is_err(), "{name}");
            assert!(std::fs::read_dir(&dir.0).unwrap().next().is_none(), "{name}");
        }
        assert!(unpack(&zip(&[("a.js", b"x")]), &Folder::new("none").0).is_err());
    }

    #[test]
    fn a_byte_that_is_wrong_ends_nothing_but_the_file() {
        let plain = zip(&[MANIFEST, ("a.js", &[b'y'; 300])]);
        let (signed, _) = crx(&plain);
        for cut in 0..signed.len() {
            let dir = Folder::new("cut");
            assert!(unpack(&signed[..cut], &dir.0).is_err(), "{cut}");
        }
        for at in 4..signed.len() {
            let mut other = signed.clone();
            other[at] ^= 0x41;
            assert!(unpack(&other, &Folder::new("flip").0).is_err(), "{at}");
        }
        for at in 0..plain.len() {
            let mut other = plain.clone();
            other[at] ^= 0xff;
            // Dates and the like do not matter; it only has to come back.
            let _ = unpack(&other, &Folder::new("byte").0);
        }
    }
}
