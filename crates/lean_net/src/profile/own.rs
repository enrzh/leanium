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

    /// Keeps `bytes` under `name` in the profile directory, in place of what
    /// was there. The write is atomic and not forced to the device.
    ///
    /// # Errors
    ///
    /// [`ProfileError::ReadOnly`] for ephemeral and read-only profiles.
    pub fn write_own(&self, name: &str, bytes: &[u8]) -> Result<(), ProfileError> {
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
        Ok(atomic_write(&dir.join(file), bytes, false)?)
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
