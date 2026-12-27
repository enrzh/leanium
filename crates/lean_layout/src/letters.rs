//! `text-transform`, and characters that are shown as others.

use lean_style::{ComputedStyle, TextSecurity, TextTransform};

/// Half-width katakana from U+FF61 on in full width.
const KATAKANA: &str = "。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン\u{3099}\u{309A}";
/// Small kana, and the large ones.
const SMALL: &str = "ぁぃぅぇぉゕゖっゃゅょゎ𛄲𛅐𛅑𛅒ァィゥェォヵㇰヶㇱㇲッㇳㇴㇵㇶㇷㇸㇹㇺャュョㇻㇼㇽㇾㇿヮ𛅕𛅤𛅥𛅦𛅧ｧｨｩｪｫｯｬｭｮ";
const LARGE: &str = "あいうえおかけつやゆよわこゐゑをアイウエオカクケシスツトヌハヒフヘホムヤユヨラリルレロワコヰヱヲンｱｲｳｴｵﾂﾔﾕﾖ";

/// Applies `text-transform`. `before` is the character in front of the text
/// and `spaces` tells whether white space stays as it is.
#[inline(never)]
pub fn transform(
    text: &str,
    t: TextTransform,
    before: Option<char>,
    lang: &str,
    spaces: bool,
) -> String {
    let (case, wide, kana) = t.parts();
    let mut out = match case {
        TextTransform::Uppercase => upper(text, lang),
        TextTransform::Lowercase => lower(text, lang),
        TextTransform::Capitalize => capitalize(text, before, lang),
        _ => text.to_owned(),
    };
    if kana {
        out = out.chars().map(full_size).collect();
    }
    if wide {
        out = out.chars().map(|c| full_width(c, spaces)).collect();
    }
    out
}

/// How many characters [`transform`] makes of each one of a text that nothing is in front of.
/// Only the case of letters changes that.
pub fn shown_lengths<'a>(
    text: &'a str,
    t: TextTransform,
    lang: &str,
) -> impl Iterator<Item = usize> + 'a {
    let case = t.parts().0;
    let (greek, turkic) = (is_lang(lang, "el"), turkic(lang));
    let (mut inside, mut last) = (false, ' ');
    text.chars().map(move |c| {
        let before = std::mem::replace(&mut last, c);
        match case {
            TextTransform::Uppercase if greek && matches!(c, '\u{300}' | '\u{301}' | '\u{342}') => {
                0
            }
            // With a dialytika and an accent.
            TextTransform::Uppercase if greek && matches!(c, '\u{390}' | '\u{3B0}') => 1,
            TextTransform::Uppercase => c.to_uppercase().count(),
            TextTransform::Lowercase if turkic && c == '\u{307}' && before == 'I' => 0,
            TextTransform::Lowercase if turkic && c == '\u{130}' => 1,
            TextTransform::Lowercase => c.to_lowercase().count(),
            TextTransform::Capitalize => {
                let word = c.is_alphanumeric() || (inside && matches!(c, '\'' | '\u{2019}'));
                let first = word && !inside;
                inside = word;
                if first {
                    c.to_uppercase().count()
                } else {
                    1
                }
            }
            _ => 1,
        }
    })
}

/// What is shown for each character if `-webkit-text-security` hides them.
pub fn mask(st: &ComputedStyle) -> Option<char> {
    match st.fine().text_security {
        TextSecurity::None => None,
        TextSecurity::Disc => Some('\u{2022}'),
        TextSecurity::Circle => Some('\u{25E6}'),
        TextSecurity::Square => Some('\u{25A0}'),
    }
}

/// The `text-transform` that shows: none if there is a [`mask`].
pub fn shown_case(st: &ComputedStyle) -> TextTransform {
    match mask(st) {
        None => st.text.text_transform,
        Some(_) => TextTransform::None,
    }
}

/// The text with a mask. White space stays as it is where it collapses or ends a line, so
/// that there is still one character for each.
pub fn masked(text: &str, mask: char, spaces: bool) -> String {
    let stays = |c: char| c == '\n' || (!spaces && matches!(c, ' ' | '\t' | '\r' | '\x0C'));
    text.chars().map(|c| if stays(c) { c } else { mask }).collect()
}

/// Whether `lang` is a language or a variety of it.
pub fn is_lang(lang: &str, of: &str) -> bool {
    let (Some(start), rest) = (lang.get(..of.len()), lang.as_bytes().get(of.len())) else {
        return false;
    };
    start.eq_ignore_ascii_case(of) && matches!(rest, None | Some(b'-'))
}

fn turkic(lang: &str) -> bool {
    is_lang(lang, "tr") || is_lang(lang, "az")
}

fn upper(text: &str, lang: &str) -> String {
    if turkic(lang) {
        return text.replace('i', "\u{130}").to_uppercase();
    }
    if is_lang(lang, "el") && !text.is_ascii() {
        return greek(text);
    }
    text.to_uppercase()
}

fn lower(text: &str, lang: &str) -> String {
    if turkic(lang) {
        let text = text.replace("I\u{307}", "i").replace('\u{130}', "i");
        return text.replace('I', "\u{131}").to_lowercase();
    }
    text.to_lowercase()
}

/// Capital letters have no accents in Greek, other than a dialytika.
fn greek(text: &str) -> String {
    let plain = |c: char| {
        Some(match c {
            'ά' | 'Ά' => 'Α',
            'έ' | 'Έ' => 'Ε',
            'ή' | 'Ή' => 'Η',
            'ί' | 'Ί' => 'Ι',
            'ό' | 'Ό' => 'Ο',
            'ύ' | 'Ύ' => 'Υ',
            'ώ' | 'Ώ' => 'Ω',
            _ => return None,
        })
    };
    let mut out = String::with_capacity(text.len());
    // Whether the letter before had an accent, and whether it was a letter.
    let (mut accent, mut inside) = (false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let alone = !inside && !chars.peek().is_some_and(|n| n.is_alphabetic());
        inside = c.is_alphabetic();
        let had = std::mem::take(&mut accent);
        match c {
            'ή' | 'Ή' if alone => out.push('Ή'),
            'ΐ' => out.push('Ϊ'),
            'ΰ' => out.push('Ϋ'),
            // The accent kept these two apart.
            'ι' | 'Ι' if had => out.push('Ϊ'),
            'υ' | 'Υ' if had => out.push('Ϋ'),
            '\u{301}' | '\u{300}' | '\u{342}' => {}
            _ => match plain(c) {
                Some(p) => {
                    accent = matches!(p, 'Α' | 'Ε' | 'Ο' | 'Υ');
                    out.push(p);
                }
                None => out.extend(c.to_uppercase()),
            },
        }
    }
    out
}

fn capitalize(text: &str, before: Option<char>, lang: &str) -> String {
    let mut inside = before.is_some_and(|c| c.is_alphanumeric());
    let mut out = String::with_capacity(text.len());
    let dutch = is_lang(lang, "nl");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let word = c.is_alphanumeric() || (inside && (c == '\'' || c == '\u{2019}'));
        if word && !inside {
            match c {
                // One letter that looks like two.
                '\u{1C4}'..='\u{1C6}' => out.push('\u{1C5}'),
                '\u{1C7}'..='\u{1C9}' => out.push('\u{1C8}'),
                '\u{1CA}'..='\u{1CC}' => out.push('\u{1CB}'),
                '\u{1F1}'..='\u{1F3}' => out.push('\u{1F2}'),
                'i' if turkic(lang) => out.push('\u{130}'),
                'i' if dutch && chars.peek() == Some(&'j') => {
                    chars.next();
                    out.push_str("IJ");
                }
                // Only the first of several letters is a capital.
                _ => {
                    let mut up = c.to_uppercase();
                    out.extend(up.next());
                    out.extend(up.flat_map(char::to_lowercase));
                }
            }
        } else {
            out.push(c);
        }
        inside = word;
    }
    out
}

fn full_size(c: char) -> char {
    if (c as u32) < 0x3041 {
        return c;
    }
    let at = SMALL.chars().position(|s| s == c);
    at.and_then(|i| LARGE.chars().nth(i)).unwrap_or(c)
}

fn full_width(c: char, spaces: bool) -> char {
    let n = c as u32;
    let other = match n {
        0x20 if spaces => 0x3000,
        0x21..=0x7E => n + 0xFEE0,
        0xA2 | 0xA3 => n - 0xA2 + 0xFFE0,
        0xA5 => 0xFFE5,
        0xA6 => 0xFFE4,
        0xAC => 0xFFE2,
        0xAF => 0xFFE3,
        0x20A9 => 0xFFE6,
        0x2985 | 0x2986 => n - 0x2985 + 0xFF5F,
        0xFF61..=0xFF9F => return KATAKANA.chars().nth(n as usize - 0xFF61).unwrap_or(c),
        0xFFA0 => 0x3164,
        0xFFA1..=0xFFBE => n - 0xFFA1 + 0x3131,
        0xFFC2..=0xFFC7 => n - 0xFFC2 + 0x314F,
        0xFFCA..=0xFFCF => n - 0xFFCA + 0x3155,
        0xFFD2..=0xFFD7 => n - 0xFFD2 + 0x315B,
        0xFFDA..=0xFFDC => n - 0xFFDA + 0x3161,
        0xFFE8 => 0x2502,
        0xFFE9..=0xFFEC => n - 0xFFE9 + 0x2190,
        0xFFED => 0x25A0,
        0xFFEE => 0x25CB,
        _ => n,
    };
    char::from_u32(other).unwrap_or(c)
}

/// Whether a character is as wide as an ideograph, or half of that but from
/// the same scripts. Hangul is not, as it has spaces between words.
pub fn is_asian(c: char) -> bool {
    matches!(c as u32,
        0x2329 | 0x232A | 0x2E80..=0x303E | 0x3041..=0x312F | 0x3190..=0x4DBF | 0x4E00..=0xA4CF
        | 0xF900..=0xFAFF | 0xFE10..=0xFE19 | 0xFE30..=0xFE6F | 0xFF01..=0xFF9F | 0xFFE0..=0xFFEE
        | 0x1B000..=0x1B2FF | 0x1F200 | 0x20000..=0x3FFFD)
        && !matches!(c as u32, 0x302E | 0x302F)
}

/// The length of the space other than U+0020 that a text ends with, which
/// takes no room at the end of a line; 0 without one.
#[cold]
pub fn trailing_space(text: &[u8]) -> u32 {
    match text {
        [.., b'\t'] => 1,
        // An ideographic one, those of a certain width and one for formulas.
        [.., 0xE3, 0x80, 0x80] | [.., 0xE2, 0x81, 0x9F] | [.., 0xE1, 0x9A, 0x80] => 3,
        [.., 0xE2, 0x80, 0x80..=0x86 | 0x88..=0x8A] => 3,
        _ => 0,
    }
}

/// Whether there may be a character for [`show_controls`] in a text.
#[inline]
pub fn may_have_controls(text: &str) -> bool {
    let odd = |b: u8| {
        let space = (b == b'\t') | (b == b'\n') | (b == b'\r');
        (b < 0x20) & !space | (b == 0x7F) | (b == 0xC2)
    };
    let exact = |part: &[u8]| part.iter().any(|b| odd(*b));
    let bytes = text.as_bytes();
    let Some(last) = bytes.last_chunk::<16>() else {
        return exact(bytes);
    };
    // Most text is ASCII without line feeds. No early end, so that this works
    // on many bytes at once. The last piece overlaps the one before it.
    let other = |b: u8| u8::from(b.wrapping_sub(b' ') >= 0x7F - b' ');
    let any = |part: &[u8; 16]| part.iter().fold(0, |any, b| any | other(*b));
    let (parts, _) = bytes.as_chunks::<16>();
    parts.iter().fold(any(last), |all, part| all | any(part)) != 0 && exact(bytes)
}

/// Control characters that are not white space have to be visible, but fonts
/// have nothing for them: others are shown in their places.
#[cold]
pub fn show_controls(text: &str) -> String {
    let show = |c: char| match c as u32 {
        0x9 | 0xA | 0xD => c,
        n @ 0..=0x1F => char::from_u32(0x2400 + n).unwrap_or(c),
        0x7F => '\u{2421}',
        0x80..=0x9F => '\u{FFFD}',
        _ => c,
    };
    text.chars().map(show).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use TextTransform::*;

    #[test]
    fn letters_depend_on_the_language() {
        let t = |text, t, lang| transform(text, t, Option::None, lang, false);
        assert_eq!(t("iı", Uppercase, "tr"), "İI");
        assert_eq!(t("Iİ", Lowercase, "az-Latn"), "ıi");
        assert_eq!(t("iı", Uppercase, "trx"), "II");
        assert_eq!(t("μαΐου ή άι", Uppercase, "el"), "ΜΑΪΟΥ Ή ΑΪ");
        assert_eq!(t("ijs ij", Capitalize, "nl"), "IJs IJ");
        assert_eq!(t("ǆ ﬁx it's", Capitalize, ""), "ǅ Fix It's");
    }

    #[test]
    fn each_character_has_its_length() {
        let of = |text, t, lang| shown_lengths(text, t, lang).collect::<Vec<_>>();
        assert_eq!(of("aßb", Uppercase, "de"), [1, 2, 1]);
        assert_eq!(of("ßß ß", Capitalize, "de"), [2, 1, 1, 2]);
        assert_eq!(of("α\u{301}β", Uppercase, "el"), [1, 0, 1]);
        assert_eq!(of("I\u{307}İ", Lowercase, "tr"), [1, 0, 1]);
        assert_eq!(of("ßİ", TextTransform::None, ""), [1, 1]);
        let texts = [
            "Straße 5 ﬃ ŉ ǆ ǰ",
            "μαΐου ή άι ΰ \u{1FD3} ᾳ ς ΟΔΟΣ α\u{301}\u{342}",
            "ijs ij Ij it's ’tis",
            "I\u{307}İıi I \u{307}",
            "ｶa ゃ\n\tb",
        ];
        let cases = [
            TextTransform::None,
            Uppercase,
            Lowercase,
            Capitalize,
            FullWidth,
            UppercaseFullWidth,
            FullSizeKana,
        ];
        for text in texts {
            for t in cases {
                for lang in ["", "tr", "el", "nl"] {
                    // Up to each place, as long as no word is cut.
                    for (i, _) in text.match_indices(' ').chain([(text.len(), "")]) {
                        let part = &text[..i];
                        let all = transform(part, t, Option::None, lang, true).chars().count();
                        assert_eq!(
                            shown_lengths(part, t, lang).sum::<usize>(),
                            all,
                            "{part:?} {t:?} {lang}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn widths_and_kana() {
        assert_eq!(
            transform("a ｶ", FullWidth, Option::None, "", true),
            "ａ\u{3000}カ"
        );
        assert_eq!(
            transform("aﾡ ", UppercaseFullWidth, Option::None, "", false),
            "Ａㄱ "
        );
        assert_eq!(
            transform("ゃㇰｧ", FullSizeKana, Option::None, "", false),
            "やクｱ"
        );
        assert_eq!(SMALL.chars().count(), LARGE.chars().count());
        assert_eq!(KATAKANA.chars().count(), 0xFF9F - 0xFF61 + 1);
    }

    #[test]
    fn control_characters_show() {
        assert!(!may_have_controls("a\tb\r\n é"));
        assert!(may_have_controls("a\u{1}"));
        assert_eq!(
            show_controls("a\u{1}\n\u{7F}\u{85}\u{A0}"),
            "a␁\n␡\u{FFFD}\u{A0}"
        );
    }
}
