//! Line break opportunities. Plain English-like text, by far the most common
//! kind, gets a table instead of the full algorithm of UAX 14.

use lean_style::LineBreak;
use unicode_linebreak::BreakOpportunity;

use crate::letters::is_lang;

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

const fn class(c: u8) -> u8 {
    match c {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => WORD,
        b'.' | b',' | b':' | b';' => STOP,
        b'!' | b'?' => CALL,
        b'\'' | b'"' => QUOTE,
        b'(' => OPEN,
        b')' => CLOSE,
        b' ' => SPACE,
        _ => OTHER,
    }
}

/// `GLUED[a]` has a bit for every class that `a` never separates from, and
/// that may follow it at all here; other pairs go to the full algorithm.
const GLUED: [u8; 8] = {
    let mut t = [0u8; 8];
    t[WORD as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << OPEN | 1 << CLOSE;
    t[STOP as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << CLOSE;
    t[CALL as usize] = 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << CLOSE;
    // A double quote can break before '(', a single quote cannot.
    t[QUOTE as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << CLOSE;
    t[OPEN as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << OPEN | 1 << CLOSE;
    t[CLOSE as usize] = 1 << WORD | 1 << STOP | 1 << CALL | 1 << QUOTE | 1 << CLOSE;
    t
};
/// Classes that a line may start with after a space.
const STARTS: u8 = 1 << WORD | 1 << QUOTE | 1 << OPEN;

/// After spaces with a quotation mark in front.
const QUOTE_SPACE: u8 = 8;

/// What the text looks like after one more character, by the class of the
/// last one. [`OTHER`] is for what goes to the full algorithm, and stays.
const fn next(last: u8, class: u8) -> u8 {
    let goes_on = match last {
        OTHER => false,
        SPACE | QUOTE_SPACE => {
            if class == SPACE {
                return last;
            }
            // A quotation mark holds on to a bracket.
            STARTS >> class & 1 != 0 && !(last == QUOTE_SPACE && class == OPEN)
        }
        _ if class == SPACE => {
            return match last {
                // The rules look at an opening bracket through spaces.
                OPEN => OTHER,
                QUOTE => QUOTE_SPACE,
                _ => SPACE,
            };
        }
        _ => GLUED[last as usize] >> class & 1 != 0,
    };
    if goes_on {
        class
    } else {
        OTHER
    }
}

/// [`next`] for a character and all states: six bits for each, which are the
/// place of the next one in such a number.
const NEXT: [u64; 256] = {
    let mut t = [0; 256];
    let mut c = 0;
    while c < 256 {
        let mut last = 0;
        while last <= QUOTE_SPACE {
            t[c] |= (next(last, class(c as u8)) as u64 * 6) << (last * 6);
            last += 1;
        }
        c += 1;
    }
    t
};

/// Calls `add` with the offset of every opportunity inside the text and
/// whether the break is forced.
pub fn find(
    text: &str,
    atoms: impl Iterator<Item = u32>,
    add: &mut dyn FnMut(u32, bool),
    scratch: &mut Vec<u32>,
) {
    scratch.clear();
    if simple(text.as_bytes(), scratch) {
        for &i in scratch.iter() {
            add(i, false);
        }
        return;
    }
    // Merge in text order so the caller can check white-space in one pass.
    // Keep UAX 14's context across ASCII runs and distinguish real boxes
    // from literal object replacement characters in the text.
    let mut unicode = unicode_linebreak::linebreaks(text).peekable();
    let mut atoms = atoms.peekable();
    let mut previous_atom = false;
    let bytes = text.as_bytes();
    for (i, c) in text.char_indices() {
        let atom = c == '\u{fffc}' && atoms.next_if_eq(&(i as u32)).is_some();
        let after_atom = std::mem::replace(&mut previous_atom, atom);
        if i == 0 {
            continue;
        }
        let opportunity = unicode.next_if(|&(at, _)| at == i);
        let forced = matches!(opportunity, Some((_, BreakOpportunity::Mandatory)));
        let left = bytes[i - 1];
        let allowed = if left.is_ascii_graphic() && c.is_ascii_graphic() {
            ascii_pair(&bytes[..i], c as u8)
        } else {
            opportunity.is_some() || atom || after_atom && !matches!(c, ' ' | '\t' | '\r' | '\n')
        };
        if allowed {
            add(i as u32, forced);
        }
    }
}

/// The four distinct rows measured in Chrome for printable ASCII pairs.
fn ascii_pair(prefix: &[u8], right: u8) -> bool {
    let Some((&left, before)) = prefix.split_last() else {
        return false;
    };
    match left {
        b'-' if right.is_ascii_digit() => before.last().is_some_and(u8::is_ascii_alphanumeric),
        b'-' => !b"!$),./:;?]}".contains(&right),
        b'?' => !b"!\"'),./:;?]}".contains(&right),
        _ => b"(<[{".contains(&right) && b"!\"#%&)*+,.:;=>\\]|}~".contains(&left),
    }
}

/// Finds breaks between ideographs that the algorithm leaves out because it is
/// as strict as possible. `part` is the piece of the text with this style,
/// where all letters are like ideographs if it `cuts` words.
pub fn soften(
    text: &str,
    part: std::ops::Range<usize>,
    (rule, cuts): (LineBreak, bool),
    lang: &str,
    add: &mut dyn FnMut(usize),
) {
    let Some(own) = text.get(part.clone()) else {
        return;
    };
    if matches!(rule, LineBreak::Strict | LineBreak::Anywhere) || own.is_ascii() {
        return;
    }
    let loose = rule == LineBreak::Loose;
    let asian = is_lang(lang, "ja") || is_lang(lang, "zh");
    let mut last = text.get(..part.start).and_then(|t| t.chars().next_back());
    for (i, c) in own.char_indices() {
        let before = last.replace(c);
        let Some(before) = before.filter(|b| wide(*b) || cuts && b.is_alphanumeric()) else {
            if loose && inseparable(c) && before == Some(c) {
                add(part.start + i);
            }
            continue;
        };
        let ok = match c {
            _ if small_kana(c) => true,
            '\u{2010}' | '\u{2013}' => loose || asian && rule == LineBreak::Normal,
            '\u{301C}' | '\u{30A0}' => asian && loose || rule == LineBreak::Normal && asian,
            '\u{3005}' | '\u{303B}' | '\u{309D}' | '\u{309E}' | '\u{30FD}' | '\u{30FE}' => loose,
            '\u{30FB}' | '\u{FF1A}' | '\u{FF1B}' | '\u{FF65}' | '\u{203C}' | '\u{2047}'
            | '\u{2048}' | '\u{2049}' | '\u{FF01}' | '\u{FF1F}' => loose && asian,
            '\u{B0}' | '\u{2030}' | '\u{2032}' | '\u{2033}' | '\u{2103}' | '\u{FF05}'
            | '\u{FFE0}' | '%' => loose && asian,
            _ => prefix(before) && loose && asian && wide(c),
        };
        if ok {
            add(part.start + i);
        }
    }
}

/// Whether `word-break: break-all` adds a break between two characters.
pub fn between_letters(before: char, after: char) -> bool {
    let letter = |c: char| {
        c.is_alphanumeric()
            || matches!(
                c,
                '@' | '#' | '&' | '*' | '=' | '<' | '>' | '_' | '~' | '^' | '`'
            )
    };
    let after_it = |c: char| {
        matches!(
            c,
            '.' | ',' | ':' | ';' | '!' | '?' | '/' | '-' | ')' | ']' | '}' | '|'
        )
    };
    letter(before)
        && (letter(after) || matches!(after, '(' | '[' | '{' | '\\' | '$' | '+' | '£' | '€' | '¥'))
        || after_it(before) && letter(after)
}

/// Whether `word-break: keep-all` removes a break between two characters.
pub fn kept_together(before: char, after: char) -> bool {
    let letter = |c: char| c.is_alphanumeric() || wide(c) || small_kana(c);
    let closes = |c: char| {
        matches!(
            c,
            ')' | '）' | '」' | '』' | '】' | '〉' | '》' | '〕' | '］' | '｝'
        )
    };
    let opens = |c: char| {
        matches!(
            c,
            '(' | '（' | '「' | '『' | '【' | '〈' | '《' | '〔' | '［' | '｛'
        )
    };
    (letter(before) || closes(before)) && (letter(after) || opens(after))
}

/// `‥` and `…`
fn inseparable(c: char) -> bool {
    matches!(c, '\u{2025}' | '\u{2026}')
}

/// Signs for currencies and numbers, which hold on to what comes next.
fn prefix(c: char) -> bool {
    matches!(
        c,
        '\u{20AC}' | '\u{2116}' | '\u{FF04}' | '\u{FFE1}' | '\u{FFE5}'
    )
}

/// Small kana and the mark for long sounds.
fn small_kana(c: char) -> bool {
    matches!(c as u32,
        0x3041 | 0x3043 | 0x3045 | 0x3047 | 0x3049 | 0x3063 | 0x3083 | 0x3085 | 0x3087 | 0x308E
        | 0x3095 | 0x3096 | 0x30A1 | 0x30A3 | 0x30A5 | 0x30A7 | 0x30A9 | 0x30C3 | 0x30E3 | 0x30E5
        | 0x30E7 | 0x30EE | 0x30F5 | 0x30F6 | 0x30FC | 0x31F0..=0x31FF | 0xFF67..=0xFF70
        | 0x1B132 | 0x1B150..=0x1B152 | 0x1B155 | 0x1B164..=0x1B167)
}

/// Ideographs, kana and the like, and the prefixes from above.
fn wide(c: char) -> bool {
    prefix(c)
        || matches!(c as u32,
            0x2E80..=0x2FFF | 0x3005..=0x3007 | 0x3021..=0x302F | 0x3031..=0x3035 | 0x3038..=0x303C
            | 0x3041..=0x3096 | 0x309D..=0x309F | 0x30A1..=0x30FA | 0x30FC..=0x31FF
            | 0x3200..=0x4DBF | 0x4E00..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
            | 0xFF10..=0xFF19 | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A | 0xFF66..=0xFF9D
            | 0x1B000..=0x1B2FF | 0x1F200..=0x1F2FF | 0x20000..=0x3FFFD)
}

/// Collects the breaks after spaces, or returns false if the text is not
/// simple enough.
fn simple(text: &[u8], out: &mut Vec<u32>) -> bool {
    let mut state = WORD as u64 * 6;
    for (i, b) in text.iter().enumerate() {
        let next = NEXT[*b as usize] >> (state & 63) & 63;
        if state >= SPACE as u64 * 6 && next < SPACE as u64 * 6 {
            out.push(i as u32);
        }
        state = next;
    }
    state != OTHER as u64 * 6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_ascii_pairs() {
        let offsets = |text: &str| {
            let mut out = Vec::new();
            find(
                text,
                std::iter::empty(),
                &mut |i, _| out.push(i),
                &mut Vec::new(),
            );
            out
        };
        for text in [
            "http://ex.am/ple/path",
            "htmlstreamofficial/preline",
            "a|b!c}d&e",
            "/1|2!3}4&5",
            "a(",
            "1[",
            "/{",
            "$<",
            "@(",
            "^[",
            "_{",
            "`<",
            "'(",
            "-1",
            "+-2",
            "?!",
            "?\"",
            "?'",
            "-$",
            "-.",
            "?]",
        ] {
            assert!(offsets(text).is_empty(), "{text:?}");
        }
        for text in [
            "!(", "\"(", "#<", ")[", ">{", "\\(", "?a", "?1", "?$", "-z", "-'", "-\"",
        ] {
            assert_eq!(offsets(text), [1], "{text:?}");
        }
        assert_eq!(offsets("a-1"), [2]);
        assert_eq!(offsets("1-2"), [2]);
        assert_eq!(offsets("ä/ö"), [3]);
        assert_eq!(offsets("ä/a/b?c"), [7]);
    }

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
