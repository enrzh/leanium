//! What needs more care than the rest of the profile: the passwords of the user.
//!
//! They are sealed as the other files are ([`Profile::open_with_key`]), but with a key of
//! their own, derived from that of the profile with HKDF-SHA-256. Only a profile that is
//! encrypted and written to keeps any: everything here fails for a plaintext, read-only or
//! ephemeral one, so that nothing ever gets to the disk in the clear.
//!
//! A file that was changed is refused, but an older one that somebody has put back as a whole
//! is not noticed: that would need a record outside of the profile.

use ring::hkdf::{Salt, HKDF_SHA256};
use zeroize::Zeroizing;

use super::fsutil::atomic_write;
use super::seal::{Seal, OVERHEAD};
use super::{Profile, ProfileError, ProfileMode};

/// The seal for the secrets of a profile with this key.
pub(super) fn seal_of(key: &[u8; 32]) -> Option<Seal> {
    let mut own = Zeroizing::new([0u8; 32]);
    let from = Salt::new(HKDF_SHA256, b"leanium profile").extract(key);
    let info: [&[u8]; 1] = [b"passwords 1"];
    from.expand(&info, HKDF_SHA256).ok()?.fill(&mut own[..]).ok()?;
    Some(Seal::new(&own))
}

fn file(name: &str) -> Result<String, ProfileError> {
    let good = !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_lowercase());
    good.then(|| format!("secret-{name}")).ok_or(ProfileError::BadName)
}

impl Profile {
    fn secrets(&self) -> Option<&Seal> {
        let st = self.st();
        st.secrets.as_deref().filter(|_| st.mode == ProfileMode::ReadWrite)
    }

    /// Whether this profile keeps secrets.
    pub fn keeps_secrets(&self) -> bool {
        self.secrets().is_some()
    }

    /// Seals one secret. `about` says whose it is: only with the same can it be opened, so
    /// that nobody passes one off as another. `None` if this profile keeps none.
    pub fn seal_secret(&self, about: &str, secret: &[u8]) -> Option<Vec<u8>> {
        let sealed = self.secrets()?.seal(&format!("one:{about}"), secret);
        (sealed.len() == secret.len() + OVERHEAD).then_some(sealed)
    }

    /// Opens what [`seal_secret`](Self::seal_secret) has made. It is wiped when it is dropped.
    pub fn open_secret(&self, about: &str, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        self.secrets()?.open(&format!("one:{about}"), sealed).map(Zeroizing::new)
    }

    /// The file `name` of secrets, `Ok(None)` if there is none. What is in it should be sealed
    /// one by one as well: this does not wipe anything.
    ///
    /// # Errors
    ///
    /// If this profile keeps no secrets, or the file is there but cannot be read or opened, or
    /// is longer than `max`. It should be left alone then.
    pub fn read_secrets(&self, name: &str, max: usize) -> Result<Option<Vec<u8>>, ProfileError> {
        let (Some(seal), Some(dir)) = (self.secrets(), self.path()) else { return Err(ProfileError::ReadOnly) };
        let file = file(name)?;
        let path = dir.join(&file);
        let length = match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => m.len(),
            Ok(_) => return Err(std::io::Error::other("not a file").into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if length > max.saturating_add(OVERHEAD) as u64 {
            return Err(std::io::Error::other("too long").into());
        }
        let data = std::fs::read(&path)?;
        seal.open(&file, &data).map(Some).ok_or_else(|| std::io::Error::other("cannot be opened").into())
    }

    /// Writes that file: at once or not at all, on the device before this returns, and for
    /// its owner only.
    ///
    /// # Errors
    ///
    /// [`ProfileError::ReadOnly`] if this profile keeps no secrets.
    pub fn write_secrets(&self, name: &str, bytes: &[u8]) -> Result<(), ProfileError> {
        let (Some(seal), Some(dir)) = (self.secrets(), self.path()) else { return Err(ProfileError::ReadOnly) };
        let file = file(name)?;
        Ok(atomic_write(&dir.join(&file), &seal.seal(&file, bytes), true)?)
    }

    /// Deletes that file, also if it cannot be opened.
    ///
    /// # Errors
    ///
    /// [`ProfileError::ReadOnly`] for ephemeral and read-only profiles.
    pub fn remove_secrets(&self, name: &str) -> Result<(), ProfileError> {
        let Some(dir) = self.path().filter(|_| self.mode() == ProfileMode::ReadWrite) else { return Err(ProfileError::ReadOnly) };
        match std::fs::remove_file(dir.join(file(name)?)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_another_one() {
        let key = [7u8; 32];
        let own = seal_of(&key).unwrap();
        let sealed = own.seal("a", b"made up");
        assert!(Seal::new(&key).open("a", &sealed).is_none());
        assert!(seal_of(&[8u8; 32]).unwrap().open("a", &sealed).is_none());
        assert_eq!(seal_of(&key).unwrap().open("a", &sealed).unwrap(), b"made up");
    }
}
