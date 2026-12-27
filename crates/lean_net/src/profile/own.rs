//! Small files of the program that uses the profile, such as bookmarks and
//! settings. They are sealed like the profile's own files.

use super::fsutil::{atomic_write, read_capped};
use super::seal::OVERHEAD;
use super::{Profile, ProfileError, ProfileMode};

/// The file for a name of up to 32 small letters.
fn file(name: &str) -> Result<String, ProfileError> {
    let good = !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_lowercase());
    good.then(|| format!("own-{name}")).ok_or(ProfileError::BadName)
}

impl Profile {
    /// What [`write_own`](Self::write_own) has kept under `name`. `None` if
    /// there is nothing, it is longer than `max`, or it cannot be opened.
    pub fn read_own(&self, name: &str, max: usize) -> Option<Vec<u8>> {
        let st = self.st();
        let file = file(name).ok()?;
        let data = read_capped(&st.dir.as_ref()?.join(&file), max.saturating_add(OVERHEAD) as u64)?;
        match &st.seal {
            Some(seal) => seal.open(&file, &data),
            None => Some(data),
        }
    }

    /// Whether there is something under that name, even if [`read_own`](Self::read_own) finds nothing.
    pub fn has_own(&self, name: &str) -> bool {
        let Some((dir, file)) = self.st().dir.as_ref().zip(file(name).ok()) else { return false };
        dir.join(file).exists()
    }

    /// Keeps `bytes` under `name` in the profile directory, in place of what
    /// was there. The write is atomic and not forced to the device.
    ///
    /// # Errors
    ///
    /// [`ProfileError::ReadOnly`] for ephemeral and read-only profiles.
    pub fn write_own(&self, name: &str, bytes: &[u8]) -> Result<(), ProfileError> {
        self.put_own(name, bytes, false)
    }

    /// The same, but it is forced to the device before it takes the place of what was there: a
    /// power cut leaves the old one or the new one. That may take some time.
    ///
    /// # Errors
    ///
    /// Those of [`write_own`](Self::write_own).
    pub fn write_own_through(&self, name: &str, bytes: &[u8]) -> Result<(), ProfileError> {
        self.put_own(name, bytes, true)
    }

    fn put_own(&self, name: &str, bytes: &[u8], through: bool) -> Result<(), ProfileError> {
        let st = self.st();
        let Some(dir) = st.dir.as_ref().filter(|_| st.mode == ProfileMode::ReadWrite) else { return Err(ProfileError::ReadOnly) };
        let file = file(name)?;
        let sealed;
        let bytes = match &st.seal {
            Some(seal) => {
                sealed = seal.seal(&file, bytes);
                &sealed[..]
            }
            None => bytes,
        };
        Ok(atomic_write(&dir.join(file), bytes, through)?)
    }

    /// Removes what is kept under `name`.
    ///
    /// # Errors
    ///
    /// [`ProfileError::ReadOnly`] for ephemeral and read-only profiles.
    pub fn remove_own(&self, name: &str) -> Result<(), ProfileError> {
        let st = self.st();
        let Some(dir) = st.dir.as_ref().filter(|_| st.mode == ProfileMode::ReadWrite) else { return Err(ProfileError::ReadOnly) };
        match std::fs::remove_file(dir.join(file(name)?)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileOptions;

    #[test]
    fn one_that_goes_through_takes_the_place_of_the_other() {
        let dir = std::env::temp_dir().join(format!("lean-net-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profile = Profile::open_with(&dir, ProfileOptions::default()).unwrap();
        profile.write_own("list", b"one").unwrap();
        profile.write_own_through("list", b"two").unwrap();
        assert_eq!(profile.read_own("list", 10).unwrap(), b"two");
        assert!(matches!(profile.write_own_through("Bad", b""), Err(ProfileError::BadName)));
        assert!(matches!(Profile::ephemeral().write_own_through("list", b"x"), Err(ProfileError::ReadOnly)));
        drop(profile);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
