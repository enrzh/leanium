//! Dictionary break points for a short word, in Rust byte offsets.

use super::{string, Owned, Range, Ref};
use std::ptr::{null, null_mut};

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFLocaleCreate(allocator: Ref, identifier: Ref) -> Ref;
    fn CFStringIsHyphenationAvailableForLocale(locale: Ref) -> u8;
    fn CFStringGetHyphenationLocationBeforeIndex(
        string: Ref,
        before: isize,
        range: Range,
        options: usize,
        locale: Ref,
        mark: *mut u32,
    ) -> isize;
}

pub(crate) fn points(word: &str, locale: &str, out: &mut Vec<u32>) {
    let (Some(name), Some(text)) = (string(locale), string(word)) else {
        return;
    };
    let length = word.encode_utf16().count() as isize;
    let range = Range {
        location: 0,
        length,
    };
    let mut before = length;
    let start = out.len();
    // SAFETY: name and text are live CFStrings. The created locale is owned
    // until the final call. The range covers exactly text's UTF-16 units and
    // each returned insertion index must decrease and be strictly positive.
    unsafe {
        let Some(lang) = Owned::new(CFLocaleCreate(null(), name.get())) else {
            return;
        };
        if CFStringIsHyphenationAvailableForLocale(lang.get()) == 0 {
            return;
        }
        for _ in 0..16 {
            let at = CFStringGetHyphenationLocationBeforeIndex(
                text.get(),
                before,
                range,
                0,
                lang.get(),
                null_mut(),
            );
            if at <= 0 || at >= before {
                break;
            }
            before = at;
            let mut units = 0;
            for (byte, ch) in word.char_indices() {
                if units == at {
                    out.push(byte as u32);
                    break;
                }
                units += ch.len_utf16() as isize;
            }
        }
    }
    out[start..].reverse();
}
