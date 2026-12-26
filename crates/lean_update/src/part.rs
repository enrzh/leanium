//! The archive while it arrives. What is there after a break is gone on with; whether all of it is
//! right is known by the hash at the end, however many tries it took and whoever has answered.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use ring::digest::{Context, SHA256};

use crate::list::{digits, Entry};

const NAME: &str = "part-";

/// See the module.
#[derive(Debug)]
pub struct Part {
    path: PathBuf,
    file: File,
    have: u64,
    length: u64,
    hash: [u8; 32],
}

fn says(e: io::Error) -> String {
    format!("The update cannot be written: {e}")
}

impl Part {
    /// Opens what there is of the archive in `dir`, or begins it. Those of other archives go.
    ///
    /// # Errors
    ///
    /// What the disk says, in words for the user; as with all that follows.
    pub fn open(dir: &Path, entry: &Entry) -> Result<Part, String> {
        let name = format!("{NAME}{}", digits(&entry.hash));
        for other in std::fs::read_dir(dir).map_err(says)?.flatten() {
            let other_name = other.file_name();
            if other_name.to_string_lossy().starts_with(NAME) && other_name.to_string_lossy() != name {
                let _ = std::fs::remove_file(other.path());
            }
        }
        let path = dir.join(name);
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(says)?;
        let mut have = file.seek(SeekFrom::End(0)).map_err(says)?;
        if have > entry.length {
            file.set_len(0).and_then(|()| file.rewind()).map_err(says)?;
            have = 0;
        }
        Ok(Part { path, file, have, length: entry.length, hash: entry.hash })
    }

    /// The first byte that is missing.
    pub fn have(&self) -> u64 {
        self.have
    }

    /// Whether as much is there as there has to be.
    pub fn is_full(&self) -> bool {
        self.have == self.length
    }

    /// The server has answered, to a request for all from [`have`](Self::have) on. `range` is its
    /// `Content-Range`.
    ///
    /// # Errors
    ///
    /// If it is of no use. After an answer that does not go on where this ends, the next try
    /// begins anew.
    pub fn head(&mut self, status: u16, range: Option<&str>) -> Result<(), String> {
        let goes_on = format!("bytes {}-{}/{}", self.have, self.length - 1, self.length);
        match status {
            206 if range.map(str::trim) == Some(goes_on.as_str()) => Ok(()),
            // All of it, from the beginning.
            200 => self.begin(),
            206 | 416 => {
                self.begin()?;
                Err("The server did not go on where the last try has ended".into())
            }
            other => Err(format!("The server answered {other}")),
        }
    }

    fn begin(&mut self) -> Result<(), String> {
        self.have = 0;
        self.file.set_len(0).and_then(|()| self.file.rewind()).map_err(says)
    }

    /// The next bytes.
    ///
    /// # Errors
    ///
    /// If there are more than there should be, or the disk is full.
    pub fn write(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() as u64 > self.length - self.have {
            self.begin()?;
            return Err("The update is longer than the list says".into());
        }
        self.file.write_all(data).map_err(says)?;
        self.have += data.len() as u64;
        Ok(())
    }

    /// Checks all of it. Returns where it is.
    ///
    /// # Errors
    ///
    /// If it is not the one from the list. A short one stays, to be gone on with; a wrong one goes.
    pub fn finish(mut self) -> Result<PathBuf, String> {
        if !self.is_full() {
            return Err("The update did not arrive as a whole".into());
        }
        self.file.rewind().map_err(says)?;
        let (mut context, mut piece) = (Context::new(&SHA256), vec![0; 256 << 10]);
        loop {
            match self.file.read(&mut piece).map_err(says)? {
                0 => break,
                n => context.update(&piece[..n]),
            }
        }
        if context.finish().as_ref() != self.hash {
            let _ = std::fs::remove_file(&self.path);
            return Err("The update is not the one from the list".into());
        }
        Ok(self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{entry, Folder};

    #[test]
    fn it_goes_on_after_a_break() {
        let dir = Folder::new("part-on");
        let all: Vec<u8> = (0..100_000u32).map(|i| (i * 7) as u8).collect();
        let entry = entry(&all, "https://a.test/");
        std::fs::write(dir.join("part-other"), b"x").unwrap();
        let mut part = Part::open(dir.path(), &entry).unwrap();
        assert!(!dir.join("part-other").exists());
        part.head(200, None).unwrap();
        part.write(&all[..40_000]).unwrap();
        // The program ends here, in whatever way.
        drop(part);
        let mut part = Part::open(dir.path(), &entry).unwrap();
        assert_eq!((part.have(), part.is_full()), (40_000, false));
        part.head(206, Some("bytes 40000-99999/100000")).unwrap();
        part.write(&all[40_000..]).unwrap();
        assert_eq!(std::fs::read(part.finish().unwrap()).unwrap(), all);
        // It is all there: nobody has to be asked.
        assert!(Part::open(dir.path(), &entry).unwrap().is_full());
    }

    #[test]
    fn nothing_but_what_the_list_says() {
        let dir = Folder::new("part-bad");
        let all = vec![5; 1000];
        let entry = entry(&all, "https://a.test/");
        let open = || Part::open(dir.path(), &entry).unwrap();
        let mut part = open();
        part.head(200, None).unwrap();
        part.write(&all[..600]).unwrap();
        assert!(part.finish().is_err());
        // Another part than the one that was asked for: it begins anew.
        for range in [None, Some("bytes 0-999/1000"), Some("bytes 600-999/1001"), Some("bytes 600-700/1000"), Some("bytes 600-999/*")] {
            std::fs::write(&open().path, &all[..600]).unwrap();
            let mut part = open();
            assert!(part.head(206, range).is_err(), "{range:?}");
            assert_eq!(open().have(), 0);
        }
        // A server that knows no ranges sends all of it.
        std::fs::write(&open().path, &all[..600]).unwrap();
        let mut part = open();
        part.head(200, None).unwrap();
        part.write(&all).unwrap();
        assert!(part.write(b"x").is_err(), "too long");
        assert_eq!(open().have(), 0);
        for status in [204, 301, 404, 500] {
            assert!(open().head(status, None).is_err());
        }
        // As long as it should be, but another one.
        let mut part = open();
        part.write(&[6; 1000]).unwrap();
        let path = part.path.clone();
        assert!(part.finish().is_err() && !path.exists());
        // Too long from before.
        std::fs::write(&path, [5; 1001]).unwrap();
        assert_eq!(open().have(), 0);
    }
}
