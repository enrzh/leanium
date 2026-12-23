//! Line break opportunities. Plain English-like text, by far the most common
//! kind, gets a table instead of the full algorithm of UAX 14.

use unicode_linebreak::BreakOpportunity;

/// Classes of ASCII characters whose rules the table knows.
const OTHER: u8 = 0;
/// Letters and digits.
const WORD: u8 = 1;
/// `. , : ;`
const STOP: u8 = 2;
/// `! ?`
const CALL: u8 = 3;
/// `' "`
const QUOTE: u8 = 4;
const OPEN: u8 = 5;
const CLOSE: u8 = 6;
const SPACE: u8 = 7;

const CLASS: [u8; 256] = {
    let mut t = [OTHER; 256];
    let mut i = 0;
    while i < 128 {
        let c = i as u8;
        t[i] = match c {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => WORD,
            b'.' | b',' | b':' | b';' => STOP,
            b'!' | b'?' => CALL,
            b'\'' | b'"' => QUOTE,
            b'(' => OPEN,
            b')' => CLOSE,
            b' ' => SPACE,
            _ => OTHER,
        };
        i += 1;
    }
    t
};

/// `GLUED[a]` has a bit for every class that `a` never separates from, and
/// that may follow it at all here; other pairs go to the full algorithm.
const GLUED: [u8; 8] = {
    let mut t = [0u8; 8];
    t[WORD as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << OPEN | 1 << CLOSE;
    t[STOP as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << CLOSE;
    t[CALL as usize] = 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << CLOSE;
    t[QUOTE as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << OPEN | 1 << CLOSE;
    t[OPEN as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << OPEN | 1 << CLOSE;
    t[CLOSE as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << CLOSE;
    t
};
/// Classes that a line may start with after a space.
const STARTS: u8 = 1 << WORD | 1 << QUOTE | 1 << OPEN;

/// Calls `add` with the offset of every opportunity inside the text and
/// whether the break is forced.
// Large, but there is one place that uses it, for every text.
#[inline(always)]
pub fn find(text: &str, add: &mut dyn FnMut(u32, bool), scratch: &mut Vec<u32>) {
    scratch.clear();
    if simple(text.as_bytes(), scratch) {
        for &i in scratch.iter() {
            add(i, false);
        }
        return;
    }
    for (i, kind) in unicode_linebreak::linebreaks(text) {
        if i < text.len() {
            add(i as u32, kind == BreakOpportunity::Mandatory);
        }
    }
}

/// Collects the breaks after spaces, or returns false if the text is not
/// simple enough.
fn simple(text: &[u8], out: &mut Vec<u32>) -> bool {
    let mut last = WORD;
    // Before the current spaces.
    let mut solid = WORD;
    for (i, b) in text.iter().enumerate() {
        let class = CLASS[*b as usize];
        if last == SPACE {
            // A quotation mark holds on to a bracket.
            if solid == QUOTE && class == OPEN {
                return false;
            }
            if STARTS >> class & 1 != 0 {
                out.push(i as u32);
            } else if class != SPACE {
                return false;
            }
        } else if class == SPACE {
            // The rules look at an opening bracket through spaces.
            if last == OPEN {
                return false;
            }
            solid = last;
        } else if GLUED[last as usize] >> class & 1 == 0 {
            return false;
        }
        last = class;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_agrees_with_the_algorithm() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % n
        };
        let letters = b"aZ09.,:;!?'\"()  -/\n";
        let (mut table, mut breaks) = (0, Vec::new());
        for round in 0..400_000 {
            let few = if round % 4 == 0 { 19 } else { 16 };
            let text: Vec<u8> = (0..next(9)).map(|_| letters[next(few)]).collect();
            let text = String::from_utf8(text).unwrap();
            breaks.clear();
            if !simple(text.as_bytes(), &mut breaks) {
                continue;
            }
            table += 1;
            let want: Vec<u32> = unicode_linebreak::linebreaks(&text)
                .map(|b| b.0 as u32)
                .filter(|i| (*i as usize) < text.len())
                .collect();
            assert_eq!(breaks, want, "{text:?}");
        }
        assert!(table > 50_000, "{table}");
    }

    #[test]
    fn ordinary_sentences_are_simple() {
        let mut out = Vec::new();
        assert!(simple(
            b"It's (as of 1.5.2026) \"done\", isn't it? Yes!",
            &mut out
        ));
        assert_eq!(out.len(), 7);
    }
}
