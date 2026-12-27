//! `lean_update`: how Leanium gets a newer version of itself.
//!
//! ```text
//! list (signed) -> archive (length, SHA-256) -> unpacked beside the app -> code signature, team
//!                                                                              |
//!      old app goes when the new one has run well <- one rename, at a start <--+
//! ```
//!
//! * [`list`] reads the list of versions. Nothing in it is looked at before its signature is right.
//! * [`part`] is the archive while it arrives, over several tries if need be; [`archive`] unpacks it.
//! * [`signature`] has the system check who has signed the app.
//! * [`place`] is the folder beside the app where all of that lies, and what is written down there.
//! * [`look`] does these steps, one after the other. The network is the caller's.
//! * [`swap`] exchanges the apps when a window starts and no other runs, and goes back to the old
//!   one if the new one does not get far.
//!
//! The address of the list, the public key and the team are built in: `LEANIUM_UPDATE_ADDRESS`,
//! `LEANIUM_UPDATE_KEY` and `LEANIUM_UPDATE_TEAM` when the compiler runs. Without them there is
//! no [`Source`], and whoever asks for one leaves all of this out.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fmt;

pub mod archive;
pub mod list;
pub mod look;
pub mod package;
pub mod part;
pub mod place;
pub mod signature;
pub mod swap;

#[cfg(test)]
mod testing;

/// A version of Leanium or of the system: three numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub [u32; 3]);

impl Version {
    /// Reads `1.2.3`, and nothing that is written in another way.
    pub fn parse(text: &str) -> Option<Version> {
        let mut parts = text.split('.');
        let mut number = || parts.next().and_then(|p| list::number(p)).and_then(|n| u32::try_from(n).ok()).filter(|n| *n < 1_000_000);
        let version = Version([number()?, number()?, number()?]);
        parts.next().is_none().then_some(version)
    }

    /// That of the system, which may leave out numbers at the end.
    pub fn of_system() -> Option<Version> {
        let out = std::process::Command::new("/usr/bin/sw_vers").arg("-productVersion").env_clear().output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        let text = text.trim();
        Version::parse(text).or_else(|| Version::parse(&format!("{text}.0"))).or_else(|| Version::parse(&format!("{text}.0.0")))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

/// The system and processor that this program is for, as the list names them.
pub const SYSTEM: &str = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "macos-arm64"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "macos-x86_64"
} else {
    "other"
};

/// Where updates come from, and who has to have signed them.
#[derive(Clone, Copy, Debug)]
pub struct Source {
    /// The address of the list.
    pub address: &'static str,
    /// The public key that the list is signed for.
    pub key: [u8; 32],
    /// The team in the code signature of the app.
    pub team: &'static str,
}

impl Source {
    /// The one that is built in, if there is one.
    pub const fn built_in() -> Option<Source> {
        BUILT_IN
    }
}

const BUILT_IN: Option<Source> =
    match (option_env!("LEANIUM_UPDATE_ADDRESS"), option_env!("LEANIUM_UPDATE_KEY"), option_env!("LEANIUM_UPDATE_TEAM")) {
        (None, None, None) => None,
        (Some(address), Some(key), Some(team)) => {
            assert!(is_https(address), "LEANIUM_UPDATE_ADDRESS has to begin with https://");
            assert!(is_team(team), "LEANIUM_UPDATE_TEAM has to be ten capital letters and digits");
            Some(Source { address, key: key_of(key), team })
        }
        _ => panic!("LEANIUM_UPDATE_ADDRESS, LEANIUM_UPDATE_KEY and LEANIUM_UPDATE_TEAM belong together"),
    };

const fn is_https(address: &str) -> bool {
    let (address, start) = (address.as_bytes(), b"https://");
    let mut i = 0;
    while i < start.len() {
        if address.len() <= start.len() || address[i] != start[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// It gets into the text of a requirement, so it may be nothing else.
pub(crate) const fn is_team(team: &str) -> bool {
    let team = team.as_bytes();
    let mut i = 0;
    while i < team.len() {
        if !(team[i].is_ascii_uppercase() || team[i].is_ascii_digit()) {
            return false;
        }
        i += 1;
    }
    team.len() == 10
}

const fn key_of(hex: &str) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("LEANIUM_UPDATE_KEY has to be 64 digits of 0-9 and a-f"),
        }
    }
    let hex = hex.as_bytes();
    assert!(hex.len() == 64, "LEANIUM_UPDATE_KEY has to be 64 digits of 0-9 and a-f");
    let mut key = [0; 32];
    let mut i = 0;
    while i < 32 {
        key[i] = digit(hex[2 * i]) << 4 | digit(hex[2 * i + 1]);
        i += 1;
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_written_in_one_way() {
        let v = Version::parse("1.20.3").unwrap();
        assert_eq!((v, v.to_string().as_str()), (Version([1, 20, 3]), "1.20.3"));
        assert!(Version([0, 10, 0]) > Version([0, 9, 9]) && Version([1, 0, 0]) > Version([0, 99, 99]));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.03", "+1.2.3", "1.2.3 ", "1.2.3-a", "1..3", "1.2.1000000", "1.2.99999999999999999999"] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn what_is_built_in_is_whole() {
        assert_eq!(key_of(&"0f".repeat(32)), [15; 32]);
        assert!(is_https("https://a.test/list") && !is_https("https://") && !is_https("http://a.test/") && !is_https(""));
        assert!(is_team("ABCDE12345") && !is_team("ABCDE1234") && !is_team("ABCDE1234\"") && !is_team("abcde12345"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_has_a_version() {
        assert!(Version::of_system().unwrap() >= Version([11, 0, 0]));
    }
}
