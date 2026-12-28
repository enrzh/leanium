//! Automatic hyphenation leaves the source text and selection offsets intact.

use lean_style::ComputedStyle;

pub(super) fn collect(
    text: &str,
    base: u32,
    style: &ComputedStyle,
    out: &mut Vec<u32>,
    budget: &mut usize,
) {
    let Some(tag) = style.text.lang.as_deref() else {
        return;
    };
    let primary = tag.split(['-', '_']).next().unwrap_or("");
    let locale = if primary.eq_ignore_ascii_case("de") {
        "de_DE"
    } else if tag.eq_ignore_ascii_case("en-GB") {
        "en_GB"
    } else if primary.eq_ignore_ascii_case("en") {
        "en_US"
    } else {
        return;
    };
    let [min, left, right] = style.fine().hyphenate_limit_chars.0;
    let mut offset = 0;
    for word in text.split_inclusive(|c: char| !c.is_alphabetic() && c != '\u{ad}') {
        if *budget == 0 {
            break;
        }
        let start = base + offset;
        offset += word.len() as u32;
        let word = word.trim_end_matches(|c: char| !c.is_alphabetic() && c != '\u{ad}');
        if word.len() > 128 || word.contains('\u{ad}') {
            continue;
        }
        let n = word.chars().count();
        if n < usize::from(min.unwrap_or(6)) {
            continue;
        }
        *budget -= 1;
        let old = out.len();
        lean_sys::hyphenate(word, locale, out);
        let mut keep = old;
        for i in old..out.len() {
            let at = out[i];
            let before = word[..at as usize].chars().count();
            if before >= usize::from(left.unwrap_or(2))
                && n - before >= usize::from(right.unwrap_or(2))
            {
                out[keep] = start + at;
                keep += 1;
            }
        }
        out.truncate(keep);
    }
}
