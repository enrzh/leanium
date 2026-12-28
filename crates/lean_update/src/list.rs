//! The list of versions, as the server has it:
//!
//! ```text
//! leanium-updates 1
//! made 1766700000
//! until 1774500000
//! app 0.0.2 macos-arm64 11.0.0 26214400 <SHA-256> https://example.com/Leanium-0.0.2.tar.gz
//! sign <Ed25519 signature of all lines before this one>
//! ```
//!
//! `app` is version, system, the oldest version of the system it runs on, length, hash and address.
//! Times are seconds since 1970. A list counts from `made` to `until`, so that nobody can keep an
//! old one in front of the user for ever, and none counts that is older than one seen before.

use std::fmt;

use ring::signature::{UnparsedPublicKey, ED25519};

use crate::Version;

/// Longest list.
pub const MAX_LIST: usize = 64 << 10;
/// Longest archive.
pub const MAX_ARCHIVE: u64 = 1 << 30;
const MAX_APPS: usize = 64;
const MAX_ADDRESS: usize = 2048;
const HEAD: &str = "leanium-updates 1";
/// The last line: the word, the signature in hexadecimal digits, and its end.
const SIGN: usize = 5 + 128 + 1;
/// Clocks may differ by so many seconds.
const SLACK: u64 = 86_400;

/// Why a list does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrong {
    /// It is not signed with the key, or was changed since.
    Unsigned,
    /// It is signed, but not what this version can read.
    Broken,
    /// There was a newer one before.
    Replayed,
    /// Its time is over.
    Over,
    /// It comes from a time that is still to be.
    Early,
}

impl fmt::Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Wrong::Unsigned => "The list of versions is not signed by Leanium",
            Wrong::Broken => "The list of versions cannot be read",
            Wrong::Replayed => "The list of versions is older than the last one",
            Wrong::Over => "The list of versions is out of date",
            Wrong::Early => "The list of versions is from the future; is the clock right?",
        })
    }
}

/// One version for one system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Which it is.
    pub version: Version,
    /// What it runs on, see [`SYSTEM`](crate::SYSTEM).
    pub system: String,
    /// The oldest version of the system.
    pub needs: Version,
    /// Bytes of the archive.
    pub length: u64,
    /// The SHA-256 of the archive.
    pub hash: [u8; 32],
    /// Where the archive is.
    pub address: String,
}

/// A list that is signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    /// When it was made.
    pub made: u64,
    /// Until when it counts.
    pub until: u64,
    /// The versions there are.
    pub apps: Vec<Entry>,
}

/// A number as it is written in one way only.
pub(crate) fn number(text: &str) -> Option<u64> {
    let plain = text.bytes().all(|b| b.is_ascii_digit()) && (text.len() == 1 || !text.starts_with('0'));
    text.parse().ok().filter(|_| plain)
}

/// Bytes from their digits, which are small letters.
pub(crate) fn bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut out = [0; N];
    if text.len() != 2 * N {
        return None;
    }
    for (to, pair) in out.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        *to = digit(*pair.first()?)? << 4 | digit(*pair.get(1)?)?;
    }
    Some(out)
}

/// The digits of bytes.
pub fn digits(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Entry {
    fn parse(line: &str) -> Option<Entry> {
        let mut parts = line.strip_prefix("app ")?.split(' ');
        let mut next = || parts.next();
        let entry = Entry {
            version: Version::parse(next()?)?,
            system: next().filter(|s| !s.is_empty() && s.len() <= 32)?.to_owned(),
            needs: Version::parse(next()?)?,
            length: number(next()?).filter(|n| (1..=MAX_ARCHIVE).contains(n))?,
            hash: bytes(next()?)?,
            address: next().filter(|a| is_address(a))?.to_owned(),
        };
        next().is_none().then_some(entry)
    }
}

/// `https`, a host, and nobody's name in it.
fn is_address(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    text.len() <= MAX_ADDRESS && !host.is_empty() && !host.contains(['@', '\\'])
}

impl List {
    /// Reads a list that was signed with the private half of `key`.
    ///
    /// # Errors
    ///
    /// Nothing of it counts if anything about it is not as it should be.
    pub fn read(all: &[u8], key: &[u8; 32]) -> Result<List, Wrong> {
        let split = all.len().checked_sub(SIGN).filter(|_| all.len() <= MAX_LIST).ok_or(Wrong::Unsigned)?;
        let (text, last) = all.split_at(split);
        let signature = std::str::from_utf8(last).ok().and_then(|l| bytes::<64>(l.strip_prefix("sign ")?.strip_suffix('\n')?));
        // Before anything else is made of it.
        let good = signature.is_some_and(|s| UnparsedPublicKey::new(&ED25519, key).verify(text, &s).is_ok());
        if !good {
            return Err(Wrong::Unsigned);
        }
        List::parse(text).ok_or(Wrong::Broken)
    }

    fn parse(text: &[u8]) -> Option<List> {
        let text = std::str::from_utf8(text).ok().filter(|t| t.bytes().all(|b| b == b'\n' || (b' '..=b'~').contains(&b)))?;
        let mut lines = text.strip_suffix('\n')?.split('\n');
        if lines.next()? != HEAD {
            return None;
        }
        let made = number(lines.next()?.strip_prefix("made ")?)?;
        let until = number(lines.next()?.strip_prefix("until ")?).filter(|u| *u > made)?;
        let mut apps: Vec<Entry> = Vec::new();
        for line in lines {
            let entry = Entry::parse(line)?;
            let twice = apps.iter().any(|a| a.version == entry.version && a.system == entry.system);
            if twice || apps.len() >= MAX_APPS {
                return None;
            }
            apps.push(entry);
        }
        Some(List { made, until, apps })
    }

    /// Whether it counts at `now`, for somebody who has seen one that was made at `seen`.
    ///
    /// # Errors
    ///
    /// Why it does not.
    pub fn check(&self, now: u64, seen: u64) -> Result<(), Wrong> {
        if self.made < seen {
            Err(Wrong::Replayed)
        } else if self.made > now.saturating_add(SLACK) {
            Err(Wrong::Early)
        } else if self.until < now {
            Err(Wrong::Over)
        } else {
            Ok(())
        }
    }

    /// The newest version for `system` that is newer than `running`, runs on `os` and is not the
    /// version of any failed start here.
    pub fn newest(&self, system: &str, os: Version, running: Version, refused: impl Fn(Version) -> bool) -> Option<&Entry> {
        let fits = |a: &&Entry| a.system == system && a.needs <= os && a.version > running && !refused(a.version);
        self.apps.iter().filter(fits).max_by_key(|a| a.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Signer;

    const HASH: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn text() -> String {
        format!(
            "{HEAD}\nmade 1000000\nuntil 2000000\n\
             app 0.0.2 macos-arm64 11.0.0 500 {HASH} https://a.test/2\n\
             app 0.0.10 macos-arm64 11.0.0 500 {HASH} https://a.test/10\n\
             app 0.1.0 macos-arm64 99.0.0 500 {HASH} https://a.test/new\n\
             app 9.0.0 macos-x86_64 11.0.0 500 {HASH} https://a.test/x\n"
        )
    }

    #[test]
    fn only_what_is_signed_is_read() {
        let (signer, other) = (Signer::new(), Signer::new());
        let list = signer.sign(&text());
        let read = List::read(&list, &signer.public()).unwrap();
        assert_eq!((read.made, read.until, read.apps.len(), read.apps[1].address.as_str()), (1_000_000, 2_000_000, 4, "https://a.test/10"));
        assert_eq!(List::read(&list, &other.public()), Err(Wrong::Unsigned));
        // Each byte counts, and so does the length.
        for i in 0..list.len() {
            let mut bad = list.clone();
            bad[i] ^= 1;
            assert_eq!(List::read(&bad, &signer.public()), Err(Wrong::Unsigned), "{i}");
            assert_eq!(List::read(&list[..i], &signer.public()), Err(Wrong::Unsigned), "{i}");
            assert_eq!(List::read(&list[i + 1..], &signer.public()), Err(Wrong::Unsigned), "{i}");
        }
        assert!(List::read(&[&list[..], b"\n"].concat(), &signer.public()).is_err());
        // Two of them do not make one.
        assert!(List::read(&[&list[..], &list[..]].concat(), &signer.public()).is_err());
    }

    #[test]
    fn what_is_signed_is_still_read_strictly() {
        let signer = Signer::new();
        let is = |text: &str| List::read(&signer.sign(text), &signer.public());
        assert!(is(&text()).is_ok());
        let changes = [
            ("updates 1", "updates 2"),
            ("made 1000000", "made 01000000"),
            ("made 1000000", "made +1000000"),
            ("until 2000000", "until 1000000"),
            ("until 2000000\n", ""),
            ("0.0.2 ", "0.0.2  "),
            ("0.0.2 ", "0.0.10 "),
            ("0.0.2 ", "0.2 "),
            (" 500 ", " 0 "),
            (" 500 ", " 1073741825 "),
            (" 500 ", " 99999999999999999999999 "),
            ("ccddeeff ", "ccddeef "),
            ("ccddeeff ", "CCDDEEFF "),
            ("https://a.test/2", "http://a.test/2"),
            ("https://a.test/2", "https://me@a.test/2"),
            ("https://a.test/2", "https:///2"),
            ("https://a.test/2", "https://a.test/2 more"),
            ("https://a.test/2", "https://a.test/\u{e4}"),
            ("https://a.test/2\n", "https://a.test/2\r\n"),
            ("https://a.test/2\n", "https://a.test/2\n\n"),
            ("app 0.0.2", "add 0.0.2"),
        ];
        for (from, to) in changes {
            let bad = text().replacen(from, to, 1);
            assert_ne!(bad, text(), "{from}");
            assert_eq!(is(&bad), Err(Wrong::Broken), "{from} {to}");
        }
        assert_eq!(is(""), Err(Wrong::Broken));
        let many = |n: u32| {
            let apps: String = (0..n).map(|i| format!("app 0.0.{i} macos-arm64 11.0.0 5 {HASH} https://a.test/\n")).collect();
            is(&format!("{HEAD}\nmade 1\nuntil 2\n{apps}"))
        };
        assert!(many(64).is_ok() && many(65).is_err());
        assert_eq!(is(&"x".repeat(MAX_LIST)), Err(Wrong::Unsigned));
    }

    #[test]
    fn an_old_list_does_not_come_back_and_none_lasts_for_ever() {
        let signer = Signer::new();
        let list = List::read(&signer.sign(&text()), &signer.public()).unwrap();
        assert_eq!(list.check(1_500_000, 0), Ok(()));
        assert_eq!(list.check(1_500_000, 1_000_000), Ok(()));
        assert_eq!(list.check(1_500_000, 1_000_001), Err(Wrong::Replayed));
        assert_eq!(list.check(2_000_001, 0), Err(Wrong::Over));
        assert_eq!((list.check(1_000_000 - SLACK, 0), list.check(999_999 - SLACK, 0)), (Ok(()), Err(Wrong::Early)));
    }

    #[test]
    fn never_an_older_version_nor_one_for_another_system() {
        let signer = Signer::new();
        let list = List::read(&signer.sign(&text()), &signer.public()).unwrap();
        let v = |c| Version([0, 0, c]);
        let os = Version([15, 0, 0]);
        let newest = |system, running, refused| list.newest(system, os, running, |v| Some(v) == refused).map(|e| e.version);
        assert_eq!(newest("macos-arm64", v(1), None), Some(v(10)));
        assert_eq!(newest("macos-arm64", v(1), Some(v(10))), Some(v(2)));
        assert!(list.newest("macos-arm64", os, v(1), |version| [v(2), v(10)].contains(&version)).is_none());
        assert_eq!(newest("macos-arm64", v(10), None), None);
        assert_eq!(newest("macos-arm64", v(11), None), None);
        assert_eq!(newest("macos-x86_64", v(1), None), Some(Version([9, 0, 0])));
        assert_eq!(newest("other", v(1), None), None);
        assert_eq!(list.newest("macos-arm64", Version([99, 0, 0]), v(1), |_| false).unwrap().version, Version([0, 1, 0]));
    }
}
