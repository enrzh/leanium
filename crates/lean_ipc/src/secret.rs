//! A password on its way through the browser.
//!
//! It is in one piece of memory that never grows, which is wiped when it is dropped, and
//! nothing prints it. Messages with one say so ([`Message::is_secret`](crate::Message)), so
//! that their bytes are wiped, too.

use std::fmt;

/// For what is on its way into a [`Secret`] or out of one.
pub use zeroize::{Zeroize, Zeroizing};

/// Longest password that is saved or filled in, in bytes.
pub const MAX_PASSWORD: usize = 1024;
/// Longest name that goes with it.
pub const MAX_NAME: usize = 1024;
/// Room for the body of a message with both.
pub(crate) const MAX_SECRET_BODY: usize = MAX_PASSWORD + MAX_NAME + 64;

/// A text that is wiped when it is dropped.
#[derive(Clone)]
pub struct Secret(Zeroizing<Box<str>>);

impl Secret {
    /// A copy of a text, which stays where it is.
    pub fn new(text: &str) -> Secret {
        Secret(Zeroizing::new(text.into()))
    }

    /// The text itself, not to be kept.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether there is nothing in it.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Secret) -> bool {
        self.expose() == other.expose()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret")
    }
}
