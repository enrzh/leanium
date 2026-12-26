//! The spell checker of macOS. It works on this machine, in a process of the system.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::ops::Range;

/// Words that are found wrong in one text, at most.
const MOST_WRONG: usize = 500;
/// Suggestions for a word.
const MOST_GUESSES: usize = 4;

/// Turns ranges in UTF-16 units, in order, into ranges of bytes.
fn in_bytes(text: &str, units: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out = Vec::with_capacity(units.len());
    let mut all = text.char_indices().map(|(i, c)| (i, c.len_utf16())).chain([(text.len(), usize::MAX / 2)]);
    let mut now = all.next();
    let mut at = 0;
    // The byte where these units are, or the end of the character around them.
    let mut byte = |wanted: usize| {
        while let Some((i, len)) = now {
            if at >= wanted {
                return i;
            }
            at += len;
            now = all.next();
        }
        text.len()
    };
    for r in units {
        let (from, to) = (byte(r.start), byte(r.end));
        if from < to {
            out.push(from..to);
        }
    }
    out
}

#[cfg(target_os = "macos")]
mod system {
    use super::{in_bytes, Range, MOST_GUESSES, MOST_WRONG};
    use crate::mac_app::{string, text_of};
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{msg_send, MainThreadMarker};

    /// `NSRange`
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Units {
        location: usize,
        length: usize,
    }

    // SAFETY: laid out and named as the system has it.
    unsafe impl Encode for Units {
        const ENCODING: Encoding = Encoding::Struct("_NSRange", &[usize::ENCODING, usize::ENCODING]);
    }

    /// Finds words that are written wrong, in the languages that the user has chosen for
    /// that. It belongs to the main thread.
    pub struct SpellChecker {
        checker: Retained<AnyObject>,
    }

    impl SpellChecker {
        /// The one of the system. `None` off the main thread, or without AppKit.
        pub fn of_system() -> Option<SpellChecker> {
            MainThreadMarker::new()?;
            let class = AnyClass::get(c"NSSpellChecker")?;
            // SAFETY: the method takes nothing and returns an object or nothing.
            let checker: Option<Retained<AnyObject>> = unsafe { msg_send![class, sharedSpellChecker] };
            checker.map(|checker| SpellChecker { checker })
        }

        /// The bytes of the words that are wrong, in order.
        pub fn wrong(&self, text: &str) -> Vec<Range<usize>> {
            let mut units = Vec::new();
            autoreleasepool(|_| {
                let (given, none) = (string(text), None::<&AnyObject>);
                let end = text.encode_utf16().count();
                let mut at = 0;
                while at < end && units.len() < MOST_WRONG {
                    // SAFETY: the types are those of the method; no language is the one of
                    // the user, tag 0 is no document, and nobody wants the number of words.
                    let found: Units = unsafe {
                        msg_send![
                            &*self.checker,
                            checkSpellingOfString: &*given,
                            startingAt: at as isize,
                            language: none,
                            wrap: false,
                            inSpellDocumentWithTag: 0isize,
                            wordCount: std::ptr::null_mut::<isize>()
                        ]
                    };
                    let to = found.location.saturating_add(found.length);
                    if found.length == 0 || found.location < at || to > end {
                        break;
                    }
                    units.push(found.location..to);
                    at = to;
                }
            });
            in_bytes(text, &units)
        }

        /// What may be meant by a word, the best first.
        pub fn guesses(&self, word: &str) -> Vec<String> {
            autoreleasepool(|_| {
                let (given, none) = (string(word), None::<&AnyObject>);
                let all = Units { location: 0, length: word.encode_utf16().count() };
                // SAFETY: as above; it returns an array of strings or nothing, and its
                // items are asked for within its length.
                unsafe {
                    let list: Option<Retained<AnyObject>> = msg_send![
                        &*self.checker, guessesForWordRange: all, inString: &*given, language: none, inSpellDocumentWithTag: 0isize
                    ];
                    let Some(list) = list else { return Vec::new() };
                    let count: usize = msg_send![&*list, count];
                    let at = |i: usize| -> Retained<AnyObject> { msg_send![&*list, objectAtIndex: i] };
                    (0..count.min(MOST_GUESSES)).filter_map(|i| text_of(&at(i))).filter(|g| !g.is_empty() && g != word).collect()
                }
            })
        }
    }
}

#[cfg(target_os = "macos")]
pub use system::SpellChecker;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_become_bytes() {
        let text = "\u{e4}b \u{1f600} cd";
        let units = [0..2, 3..5, 6..8];
        let found: Vec<&str> = in_bytes(text, &units).into_iter().map(|r| &text[r]).collect();
        assert_eq!(found, ["\u{e4}b", "\u{1f600}", "cd"]);
        assert_eq!(in_bytes("ab", &[1..9, 5..5]), [1..2]);
        assert!(in_bytes("", &[0..1]).is_empty());
    }
}
