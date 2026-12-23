//! The numbers of the predefined counter styles that are not digits of ours
//! or letters of ours (CSS Counter Styles 3, section 6).

/// What a style is made of.
enum System {
    /// Ten digits from this one on.
    Digits(u32),
    /// The same for digits that are not next to each other.
    Numeric(&'static str),
    /// Letters: after the last one there are two.
    Letters(&'static str),
    /// Values from the largest one down that add up, and the largest number.
    Sum(i32, &'static [(i32, &'static str)]),
}

const HEBREW: &[(i32, &str)] = &[
    (10000, "י׳"),
    (9000, "ט׳"),
    (8000, "ח׳"),
    (7000, "ז׳"),
    (6000, "ו׳"),
    (5000, "ה׳"),
    (4000, "ד׳"),
    (3000, "ג׳"),
    (2000, "ב׳"),
    (1000, "א׳"),
    (400, "ת"),
    (300, "ש"),
    (200, "ר"),
    (100, "ק"),
    (90, "צ"),
    (80, "פ"),
    (70, "ע"),
    (60, "ס"),
    (50, "נ"),
    (40, "מ"),
    (30, "ל"),
    (20, "כ"),
    (19, "יט"),
    (18, "יח"),
    (17, "יז"),
    (16, "טז"),
    (15, "טו"),
    (10, "י"),
    (9, "ט"),
    (8, "ח"),
    (7, "ז"),
    (6, "ו"),
    (5, "ה"),
    (4, "ד"),
    (3, "ג"),
    (2, "ב"),
    (1, "א"),
];

const GEORGIAN: &[(i32, &str)] = &[
    (10000, "ჵ"),
    (9000, "ჰ"),
    (8000, "ჯ"),
    (7000, "ჴ"),
    (6000, "ხ"),
    (5000, "ჭ"),
    (4000, "წ"),
    (3000, "ძ"),
    (2000, "ც"),
    (1000, "ჩ"),
    (900, "შ"),
    (800, "ყ"),
    (700, "ღ"),
    (600, "ქ"),
    (500, "ფ"),
    (400, "ჳ"),
    (300, "ტ"),
    (200, "ს"),
    (100, "რ"),
    (90, "ჟ"),
    (80, "პ"),
    (70, "ო"),
    (60, "ჲ"),
    (50, "ნ"),
    (40, "მ"),
    (30, "ლ"),
    (20, "კ"),
    (10, "ი"),
    (9, "თ"),
    (8, "ჱ"),
    (7, "ზ"),
    (6, "ვ"),
    (5, "ე"),
    (4, "დ"),
    (3, "გ"),
    (2, "ბ"),
    (1, "ა"),
];

/// The system and what follows the number of a marker.
fn system(name: &str) -> Option<(System, &'static str)> {
    use System::{Digits, Letters, Numeric, Sum};
    const COMMA: &str = "\u{3001}";
    let s = match name {
        "arabic-indic" => Digits(0x660),
        "persian" | "urdu" => Digits(0x6F0),
        "devanagari" => Digits(0x966),
        "bengali" => Digits(0x9E6),
        "gurmukhi" => Digits(0xA66),
        "gujarati" => Digits(0xAE6),
        "oriya" => Digits(0xB66),
        "tamil" => Digits(0xBE6),
        "telugu" => Digits(0xC66),
        "kannada" => Digits(0xCE6),
        "malayalam" => Digits(0xD66),
        "thai" => Digits(0xE50),
        "lao" => Digits(0xED0),
        "tibetan" => Digits(0xF20),
        "myanmar" => Digits(0x1040),
        "cambodian" | "khmer" => Digits(0x17E0),
        "mongolian" => Digits(0x1810),
        "cjk-decimal" => return Some((Numeric("〇一二三四五六七八九"), COMMA)),
        "hiragana" => {
            let all = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわゐゑをん";
            return Some((Letters(all), COMMA));
        }
        "katakana" => {
            let all = "アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヰヱヲン";
            return Some((Letters(all), COMMA));
        }
        "hiragana-iroha" => {
            let all = "いろはにほへとちりぬるをわかよたれそつねならむうゐのおくやまけふこえてあさきゆめみしゑひもせす";
            return Some((Letters(all), COMMA));
        }
        "katakana-iroha" => {
            let all = "イロハニホヘトチリヌルヲワカヨタレソツネナラムウヰノオクヤマケフコエテアサキユメミシヱヒモセス";
            return Some((Letters(all), COMMA));
        }
        "cjk-earthly-branch" => return Some((Letters("子丑寅卯辰巳午未申酉戌亥"), COMMA)),
        "cjk-heavenly-stem" => return Some((Letters("甲乙丙丁戊己庚辛壬癸"), COMMA)),
        "hebrew" => Sum(10999, HEBREW),
        "georgian" => Sum(19999, GEORGIAN),
        _ => return None,
    };
    Some((s, ". "))
}

fn positional(mut n: u32, digit: impl Fn(u32) -> Option<char>) -> Option<String> {
    let mut out = Vec::new();
    loop {
        out.push(digit(n % 10)?);
        n /= 10;
        if n == 0 {
            return Some(out.iter().rev().collect());
        }
    }
}

/// A Chinese or Japanese number up to 9999. `digits` is zero to nine; `one`:
/// whether "one hundred" is not just "hundred", and `null` whether gaps show.
fn ideographic(n: u32, digits: &str, places: &str, one: bool, null: bool) -> Option<String> {
    let (digits, places): (Vec<char>, Vec<char>) =
        (digits.chars().collect(), places.chars().collect());
    if n > 9999 {
        return None;
    }
    if n == 0 {
        return digits.first().map(char::to_string);
    }
    let (mut out, mut gap) = (String::new(), false);
    for (i, unit) in [1000, 100, 10, 1].into_iter().enumerate() {
        let d = n / unit % 10;
        if d == 0 {
            gap |= !out.is_empty();
            continue;
        }
        if std::mem::take(&mut gap) && null {
            out.push(*digits.first()?);
        }
        let place = places.get(i);
        // Ten to nineteen start with "ten" in informal numbers.
        let bare = d == 1 && place.is_some() && (!one || unit == 10 && n < 20);
        if !bare {
            out.push(*digits.get(d as usize)?);
        }
        out.extend(place);
    }
    Some(out)
}

fn armenian(value: i32, upper: bool) -> Option<String> {
    if !(1..=9999).contains(&value) {
        return None;
    }
    let first = if upper { 0x531 } else { 0x561 };
    let mut out = String::new();
    for (i, unit) in [1000, 100, 10, 1].into_iter().enumerate() {
        let d = (value / unit % 10) as u32;
        if d > 0 {
            out.push(char::from_u32(first + (3 - i as u32) * 9 + d - 1)?);
        }
    }
    Some(out)
}

/// A number in the predefined style of this name; `None` if there is no such
/// style, or if it does not have the number.
pub fn number(value: i32, name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase();
    let sign = if value < 0 { "-" } else { "" };
    let n = value.unsigned_abs();
    let cjk = |digits, places, one, null| ideographic(n, digits, places, one, null);
    let out = match &*name {
        "armenian" | "upper-armenian" => return armenian(value, true),
        "lower-armenian" => return armenian(value, false),
        "cjk-ideographic" | "trad-chinese-informal" | "simp-chinese-informal" => {
            cjk("零一二三四五六七八九", "千百十", true, true)?
        }
        "trad-chinese-formal" => cjk("零壹貳參肆伍陸柒捌玖", "仟佰拾", true, true)?,
        "simp-chinese-formal" => cjk("零壹贰叁肆伍陆柒捌玖", "仟佰拾", true, true)?,
        "japanese-informal" => cjk("〇一二三四五六七八九", "千百十", false, false)?,
        "japanese-formal" => cjk("零壱弐参四伍六七八九", "阡百拾", true, false)?,
        "korean-hangul-formal" => cjk("영일이삼사오육칠팔구", "천백십", true, false)?,
        "korean-hanja-informal" => cjk("零一二三四五六七八九", "千百十", false, false)?,
        "korean-hanja-formal" => cjk("零壹貳參四五六七八九", "仟百拾", true, false)?,
        _ => match system(&name)?.0 {
            System::Digits(zero) => positional(n, |d| char::from_u32(zero + d))?,
            System::Numeric(digits) => positional(n, |d| digits.chars().nth(d as usize))?,
            System::Letters(all) => {
                let all: Vec<char> = all.chars().collect();
                let (mut n, mut out) = (Some(n).filter(|_| value > 0)?, Vec::new());
                while n > 0 {
                    n -= 1;
                    out.push(all[n as usize % all.len()]);
                    n /= all.len() as u32;
                }
                return Some(out.iter().rev().collect());
            }
            System::Sum(most, all) => {
                let mut n = Some(value).filter(|v| (1..=most).contains(v))?;
                let mut out = String::new();
                for (v, s) in all {
                    while n >= *v {
                        out.push_str(s);
                        n -= v;
                    }
                }
                return Some(out);
            }
        },
    };
    Some(format!("{sign}{out}"))
}

/// What stands between the number of a marker in this style and the text.
pub fn suffix(name: &str) -> &'static str {
    let name = name.to_ascii_lowercase();
    let cjk = ["cjk-", "trad-chinese-", "simp-chinese-", "japanese-"];
    match system(&name) {
        Some(s) => s.1,
        None if name.starts_with("korean-") => ", ",
        None if cjk.iter().any(|c| name.starts_with(c)) => "\u{3001}",
        None => ". ",
    }
}

#[cfg(test)]
mod tests {
    use super::{number, suffix};

    #[test]
    fn predefined_styles() {
        for (name, value, text) in [
            ("arabic-indic", 105, "١٠٥"),
            ("Devanagari", -12, "-१२"),
            ("cjk-decimal", 20, "二〇"),
            ("hiragana", 1, "あ"),
            ("hiragana", 48, "ん"),
            ("hiragana", 49, "ああ"),
            ("katakana-iroha", 2, "ロ"),
            ("cjk-ideographic", 0, "零"),
            ("cjk-ideographic", 12, "十二"),
            ("cjk-ideographic", 110, "一百一十"),
            ("cjk-ideographic", 6001, "六千零一"),
            ("simp-chinese-formal", 321, "叁佰贰拾壹"),
            ("japanese-informal", 1100, "千百"),
            ("japanese-formal", 1100, "壱阡壱百"),
            ("korean-hangul-formal", 11, "십일"),
            ("hebrew", 15, "טו"),
            ("hebrew", 1995, "א׳תתקצה"),
            ("georgian", 11, "ია"),
            ("armenian", 1996, "ՌՋՂԶ"),
            ("lower-armenian", 4, "դ"),
        ] {
            assert_eq!(number(value, name).as_deref(), Some(text), "{name} {value}");
        }
        assert_eq!(number(0, "hebrew"), None);
        assert_eq!(number(10000, "cjk-ideographic"), None);
        assert_eq!(number(3, "my-own"), None);
        assert_eq!(
            (suffix("katakana"), suffix("thai"), suffix("my-own")),
            ("、", ". ", ". ")
        );
        for v in [i32::MIN, -1, 0, 1, i32::MAX] {
            for n in [
                "thai",
                "hiragana",
                "cjk-decimal",
                "cjk-heavenly-stem",
                "armenian",
            ] {
                number(v, n);
            }
        }
    }
}
