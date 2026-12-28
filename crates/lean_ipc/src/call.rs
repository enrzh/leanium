//! Video calls: what the process with the network of a page's `RTCPeerConnection`s
//! ([`Role::Call`](crate::Role)) is told and says.
//!
//! Both ways there is one kind of message, a [`Word`]: a number that says what it is, and numbers,
//! texts and bytes with limits. `about` is the connection. What they mean, and whether they
//! fit, is known by `lean_call::words`, which reads each of them on arrival, in the browser as well:
//! script gives the same words to the browser, and nothing is passed on unread.

use crate::frame::{Message, Rule};
use crate::wire::{Fault, Reader, Writer};
use crate::FIRST_OWN;

/// Names these messages in the greeting; change it with them and with `lean_call::words`.
pub const BUILD: u64 = 0x6361_6c6c_0003;
/// Offer header and 100 video lines with two codec preferences each.
pub const MAX_NUMBERS: usize = 3 + 100 * 7;
/// Most texts of a word.
pub const MAX_TEXTS: usize = 1024;
/// Longest text: a session description of a large conference.
pub const MAX_TEXT: usize = 1 << 20;
/// Longest bytes: a picture that needs no other one.
pub const MAX_BYTES: usize = 2 << 20;
/// Most connections of a page.
pub const MAX_CALLS: usize = 64;

/// One message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Word {
    /// What it is.
    pub what: u8,
    /// Its numbers.
    pub numbers: Vec<u64>,
    /// Its texts.
    pub texts: Vec<String>,
    /// Its bytes.
    pub bytes: Vec<u8>,
}

impl Word {
    /// Whether it may be sent.
    pub fn fits(&self) -> bool {
        self.numbers.len() <= MAX_NUMBERS
            && self.texts.len() <= MAX_TEXTS
            && self.texts.iter().map(String::len).sum::<usize>() <= MAX_TEXT
            && self.bytes.len() <= MAX_BYTES
    }

    /// Longest body.
    pub const MAX: usize = MAX_NUMBERS * 8 + MAX_TEXTS * 4 + MAX_TEXT + MAX_BYTES + 64;

    /// Writes it as a part of another message.
    pub fn write_into(&self, to: &mut Writer) {
        to.u8(self.what);
        to.list(&self.numbers, |to, n| to.u64(*n));
        to.list(&self.texts, |to, t| to.text(t));
        to.bytes(&self.bytes);
    }

    /// Reads one that is a part of another message.
    pub fn read_from(from: &mut Reader<'_>) -> Result<Word, Fault> {
        let word = Word {
            what: from.u8()?,
            numbers: from.list(MAX_NUMBERS, "numbers of a call", Reader::u64)?,
            texts: from.list(MAX_TEXTS, "texts of a call", |from| from.text(MAX_TEXT, "text of a call").map(str::to_owned))?,
            bytes: from.bytes(MAX_BYTES, "bytes of a call")?.to_vec(),
        };
        if word.fits() { Ok(word) } else { Err(Fault::Long("texts of a call")) }
    }
}

const WORD: u16 = FIRST_OWN;

impl Message for Word {
    fn kind(&self) -> u16 {
        WORD
    }

    fn write(&self, to: &mut Writer) {
        self.write_into(to);
    }

    // All in one lane: what is said last of a channel may not pass its data.
    fn rule(kind: u16) -> Option<Rule> {
        (kind == WORD).then_some(Rule::bulk(Word::MAX))
    }

    fn read(_: u16, from: &mut Reader<'_>) -> Result<Word, Fault> {
        Word::read_from(from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_comes_back_as_it_was_and_too_long_ones_do_not() {
        let word = Word { what: 7, numbers: vec![0, u64::MAX], texts: vec![String::new(), "é".into()], bytes: vec![1, 2, 3] };
        let mut to = Writer::default();
        word.write_into(&mut to);
        let bytes = to.finish();
        let mut from = Reader::new(&bytes);
        assert_eq!(Word::read_from(&mut from), Ok(word));
        assert_eq!(from.finish(), Ok(()));
        for cut in 0..bytes.len() {
            assert!(Word::read_from(&mut Reader::new(&bytes[..cut])).is_err());
        }
        let long = Word { texts: vec!["a".repeat(MAX_TEXT / 2 + 1); 2], ..Word::default() };
        assert!(!long.fits());
        let mut to = Writer::default();
        long.write_into(&mut to);
        assert!(Word::read_from(&mut Reader::new(&to.finish())).is_err());
    }
}
