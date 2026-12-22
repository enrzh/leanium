use std::fmt;

/// Why compressed data or a snapshot could not be read or written.
#[derive(Debug)]
#[non_exhaustive]
pub enum MemError {
    /// The data is damaged; says what did not fit.
    Corrupt(&'static str),
    /// The data ends too early.
    Truncated,
    /// A checksum does not match.
    Checksum,
    /// Not a snapshot, or one of a format this build does not read.
    UnsupportedFormat,
    /// A section that is needed is missing.
    MissingSection,
    /// A range is outside the data, or cuts a character in two.
    OutOfRange,
    /// Writing the snapshot to its destination failed.
    Io(std::io::Error),
}

impl fmt::Display for MemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemError::Corrupt(what) => write!(f, "corrupt data: {what}"),
            MemError::Truncated => f.write_str("data ends too early"),
            MemError::Checksum => f.write_str("checksum mismatch"),
            MemError::UnsupportedFormat => f.write_str("not a snapshot of a supported format"),
            MemError::MissingSection => f.write_str("snapshot section is missing"),
            MemError::OutOfRange => f.write_str("range is out of bounds"),
            MemError::Io(e) => write!(f, "cannot write snapshot: {e}"),
        }
    }
}

impl std::error::Error for MemError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MemError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MemError {
    fn from(e: std::io::Error) -> Self {
        MemError::Io(e)
    }
}
