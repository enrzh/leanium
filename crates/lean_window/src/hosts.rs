//! International hosts in the address bar: in their own letters where these cannot be taken
//! for others, else as they are sent, in punycode.
//!
//! A host is shown in letters if each of its labels is ASCII, or all of these are true:
//!
//! * its letters are of one script, which goes with a language of the user. Digits and the
//!   hyphen may be among them, other letters may not, not even Latin ones;
//! * the script and the letter are in the short lists below: there are no marks, no invisible
//!   characters, and none that look like a sign or a letter of the own script;
//! * a Cyrillic or Greek label has a letter that looks like no Latin one, or is under a
//!   top-level domain in that script, where no Latin name can be;
//! * the parser makes of these letters exactly the host that it was.

use lean_style::Url;

/// The scripts that can be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Script {
    Latin,
    /// With Latin.
    Vietnamese,
    Cyrillic,
    Greek,
    Han,
    /// With Han.
    Kana,
    Hangul,
}

/// Those that go with the languages of the user.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scripts(Vec<Script>);

impl Scripts {
    /// For languages like `de-DE`, or `sr-Latn-RS`.
    pub fn of(languages: &[String]) -> Scripts {
        let mut all = Vec::new();
        for language in languages {
            let language = language.to_ascii_lowercase();
            let mut parts = language.split(['-', '_']);
            let name = parts.next().unwrap_or_default();
            let latin = parts.any(|p| p == "latn");
            all.extend_from_slice(match name {
                "" | "c" | "posix" => &[],
                _ if latin => &[Script::Latin],
                "ru" | "uk" | "be" | "bg" | "mk" | "sr" | "kk" | "ky" | "mn" | "tg" => &[Script::Cyrillic],
                "vi" => &[Script::Latin, Script::Vietnamese],
                "el" => &[Script::Greek],
                "zh" | "yue" => &[Script::Han],
                "ja" => &[Script::Han, Script::Kana],
                "ko" => &[Script::Hangul],
                // Their scripts are not in the lists.
                "ar" | "fa" | "ur" | "ps" | "ug" | "sd" | "ckb" | "he" | "yi" | "hi" | "mr" | "ne" | "sa" | "bn" | "as" | "pa" | "gu"
                | "or" | "ta" | "te" | "kn" | "ml" | "si" | "th" | "lo" | "my" | "km" | "bo" | "dz" | "ka" | "hy" | "am" | "ti" | "dv" => &[],
                _ => &[Script::Latin],
            });
        }
        Scripts(all)
    }
}

/// Cyrillic and Greek letters that can pass for Latin ones or digits.
const ALIKE: &str = "асеорхуіјѕһԁԛԝпгьъзбёїѐѝќѓўαινορυκτχγωηεβμάίόύέήώϊϋΐΰ";

/// The script of a letter that may be shown. In small letters, as hosts are.
fn script(c: char) -> Option<Script> {
    Some(match c {
        'a'..='z' => Script::Latin,
        '÷' | 'þ' | 'ı' | 'ĸ' | 'ŀ' | 'ŉ' | 'ŋ' | 'ſ' => return None,
        'ß'..='ÿ' | 'Ā'..='ž' | 'ș' | 'ț' => Script::Latin,
        // A dot below is easily overlooked by others.
        'ạ'..='ỹ' | 'ơ' | 'ư' => Script::Vietnamese,
        'а'..='џ' | 'ґ' | 'ғ' | 'қ' | 'ң' | 'ү' | 'ұ' | 'ҳ' | 'ҷ' | 'һ' | 'ә' | 'ө' => Script::Cyrillic,
        'ά'..='ώ' => Script::Greek,
        // Strokes that pass for a slash, a bar, a dot or a hyphen.
        '丶' | '丿' | '丨' | '一' | 'ノ' => return None,
        '\u{4e00}'..='\u{9fff}' => Script::Han,
        '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}' | 'ー' => Script::Kana,
        '\u{ac00}'..='\u{d7a3}' => Script::Hangul,
        _ => return None,
    })
}

/// The letters of a label after `xn--`. `None` if it is none, or too long.
fn decode(coded: &str) -> Option<String> {
    const BASE: u32 = 36;
    if coded.len() > 63 || !coded.is_ascii() {
        return None;
    }
    let (plain, rest) = coded.rsplit_once('-').unwrap_or(("", coded));
    let mut out: Vec<char> = plain.chars().collect();
    let (mut n, mut i, mut bias) = (128u32, 0u32, 72u32);
    let mut digits = rest.bytes().peekable();
    while digits.peek().is_some() {
        let (before, mut weight, mut k) = (i, 1u32, BASE);
        loop {
            let digit = match digits.next()? {
                c @ b'a'..=b'z' => u32::from(c - b'a'),
                c @ b'0'..=b'9' => u32::from(c - b'0') + 26,
                _ => return None,
            };
            i = i.checked_add(digit.checked_mul(weight)?)?;
            let least = k.saturating_sub(bias).clamp(1, 26);
            if digit < least {
                break;
            }
            weight = weight.checked_mul(BASE - least)?;
            k = k.checked_add(BASE)?;
        }
        let count = u32::try_from(out.len()).ok()?.checked_add(1)?;
        let mut delta = i.checked_sub(before)? / if before == 0 { 700 } else { 2 };
        delta += delta / count;
        let mut k = 0;
        while delta > (BASE - 1) * 26 / 2 {
            delta /= BASE - 1;
            k += BASE;
        }
        bias = k + BASE * delta / (delta + 38);
        n = n.checked_add(i / count)?;
        i %= count;
        out.insert(i as usize, char::from_u32(n)?);
        i += 1;
    }
    Some(out.into_iter().collect())
}

/// Whether nothing in a label can be taken for something else. `own` is whether the
/// top-level domain is in the script of the label.
fn is_safe(label: &str, scripts: &Scripts, own: impl Fn(Script) -> bool) -> bool {
    let (mut first, mut before) = (None, None);
    for c in label.chars().filter(|c| !matches!(c, '0'..='9' | '-')) {
        let Some(s) = script(c).filter(|s| scripts.0.contains(s)) else { return false };
        let of = match s {
            Script::Kana => Script::Han,
            Script::Vietnamese => Script::Latin,
            _ => s,
        };
        // The long sound without one before it is a dash.
        if *first.get_or_insert(of) != of || c == 'ー' && before != Some(Script::Kana) {
            return false;
        }
        before = Some(s);
    }
    match first {
        Some(s @ (Script::Cyrillic | Script::Greek)) => own(s) || label.chars().any(|c| script(c) == Some(s) && !ALIKE.contains(c)),
        first => first.is_some(),
    }
}

/// The labels of a host that are punycode, each with its letters; `None` if the host has to
/// stay as it is.
fn labels<'a>(host: &'a str, scripts: &Scripts) -> Option<Vec<(&'a str, String)>> {
    // Most hosts are done here.
    if host.len() > 253 || !host.split('.').any(|l| l.starts_with("xn--")) {
        return None;
    }
    let coded: Vec<&str> = host.split('.').filter(|l| l.starts_with("xn--")).collect();
    let all: Option<Vec<(&str, String)>> = coded.into_iter().map(|l| Some((l, decode(l.strip_prefix("xn--")?)?))).collect();
    let all = all?;
    let top = host.trim_end_matches('.').rsplit('.').next().and_then(|top| all.iter().find(|l| l.0 == top));
    let own = |s: Script| top.is_some_and(|l| l.1.chars().all(|c| matches!(c, '0'..='9' | '-') || script(c) == Some(s)));
    if !all.iter().all(|l| is_safe(&l.1, scripts, own)) {
        return None;
    }
    let same = Url::parse(&format!("https://{}/", in_letters(host, &all))).is_ok_and(|u| u.host_str() == Some(host));
    same.then_some(all)
}

fn in_letters(host: &str, all: &[(&str, String)]) -> String {
    host.split('.').map(|label| all.iter().find(|l| l.0 == label).map_or(label, |l| l.1.as_str())).collect::<Vec<_>>().join(".")
}

/// Where the host is in a URL of the web, as the parser writes it.
fn host_of(url: &str) -> Option<std::ops::Range<usize>> {
    let start = ["https://", "http://"].iter().find(|s| url.starts_with(**s))?.len();
    let end = url[start..].find(['/', '?', '#']).map_or(url.len(), |at| start + at);
    let start = url[start..end].rfind('@').map_or(start, |at| start + at + 1);
    let end = url[start..end].rfind(':').map_or(end, |at| start + at);
    Some(start..end)
}

/// A URL as the address bar has it.
pub(crate) fn shown(url: &str, scripts: &Scripts) -> String {
    let changed = host_of(url).and_then(|at| {
        let all = labels(&url[at.clone()], scripts)?;
        Some(format!("{}{}{}", &url[..at.start], in_letters(&url[at.clone()], &all), &url[at.end..]))
    });
    changed.unwrap_or_else(|| url.to_owned())
}

/// A part of [`shown`] for others: whole labels are punycode again.
pub(crate) fn sent(part: &str, url: &str, scripts: &Scripts) -> String {
    let mut out = part.to_owned();
    if part.is_ascii() {
        return out;
    }
    let mut all = host_of(url).and_then(|at| labels(&url[at], scripts)).unwrap_or_default();
    // One may be a part of another one.
    all.sort_by_key(|l| std::cmp::Reverse(l.1.len()));
    for (label, letters) in all {
        out = out.replace(&letters, label);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(languages: &[&str]) -> Scripts {
        Scripts::of(&languages.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>())
    }

    /// What the bar has for a host that is written like this.
    fn seen(host: &str, languages: &[&str]) -> String {
        let url = String::from(Url::parse(&format!("https://{host}/")).unwrap());
        shown(&url, &of(languages))[8..].trim_end_matches('/').to_owned()
    }

    const ALL: [&str; 8] = ["de-DE", "en-US", "ru", "el", "zh-Hans", "ja", "ko", "vi"];

    #[test]
    fn a_host_in_a_script_of_the_user_is_in_letters() {
        for (host, language) in [
            ("bücher.de", "de-DE"),
            ("www.straße-7.de", "en"),
            ("москва.рф", "ru-RU"),
            // Nothing in Latin letters is there.
            ("сосо.рф", "ru"),
            ("ελλάδα.gr", "el"),
            ("中文.com", "zh-Hans-CN"),
            ("ラーメン食.jp", "ja"),
            ("한국.kr", "ko"),
            ("việt.vn", "vi"),
        ] {
            assert_eq!(seen(host, &[language]), host);
            assert!(seen(host, &[]).contains("xn--"), "{host}");
        }
        assert_eq!(seen("bücher.de", &["ru"]), "xn--bcher-kva.de");
        assert_eq!(seen("москва.рф", &["de"]), "xn--80adxhks.xn--p1ai");
        assert_eq!(seen("example.com", &ALL), "example.com");
    }

    #[test]
    fn what_can_be_taken_for_something_else_stays_punycode() {
        for host in [
            // One Cyrillic letter, and only such as look Latin.
            "\u{430}pple.com",
            "\u{441}\u{43e}\u{441}\u{43e}.com",
            "\u{440}\u{430}\u{443}\u{440}.com",
            // The same in Greek.
            "\u{3bf}\u{3bd}\u{3b1}.com",
            // Letters of two scripts, a dotless i, a mark, and strokes like signs.
            "中a.com",
            "p\u{131}zza.com",
            "x\u{323}\u{307}\u{304}.com",
            "a\u{4e3f}b.com",
            "\u{30ce}.com",
            "\u{30fc}\u{30a2}.com",
            "שלום.com",
            "g\u{f6}ogle.\u{435}\u{445}.com",
            // One bad label counts for all.
            "bücher.\u{430}pple.com",
        ] {
            let got = seen(host, &ALL);
            assert!(got.is_ascii() && got.contains("xn--"), "{host}: {got}");
        }
        // Invisible characters: the parser drops or refuses them, and what is written in
        // punycode by hand is not what it would make of them.
        for host in ["a\u{200b}b.com", "a\u{ad}b.com"] {
            assert!(Url::parse(&format!("https://{host}/")).map_or(true, |u| u.host_str() == Some("ab.com")), "{host}");
        }
        for url in ["https://xn--ab-5da.com/", "https://xn--ab-g1t.com/", "https://xn--8i7caa.com/", "https://xn--a.com/", "https://xn--.com/", "https://xn--99999999.com/"] {
            assert_eq!(shown(url, &of(&ALL)), url);
        }
    }

    #[test]
    fn only_the_host_changes_and_others_get_punycode() {
        let scripts = of(&["de"]);
        let url = "http://me@www.xn--bcher-kva.de:8080/xn--bcher-kva.de?a=b#c";
        assert_eq!(shown(url, &scripts), "http://me@www.bücher.de:8080/xn--bcher-kva.de?a=b#c");
        assert_eq!(sent("www.bücher.de:8080/x", url, &scripts), "www.xn--bcher-kva.de:8080/x");
        assert_eq!(sent("büch", url, &scripts), "büch");
        for url in ["about:newtab", "https://[::1]/", "data:text/html,xn--bcher-kva.de", "https://a.test", ""] {
            assert_eq!(shown(url, &scripts), url);
        }
    }

    #[test]
    fn nonsense_is_no_label() {
        for coded in ["", "-", "a-", "99999999999999999999", "zzzzzzzzzz", "a_b", "é"] {
            if let Some(letters) = decode(coded) {
                assert!(letters.chars().count() <= 63, "{coded}");
            }
        }
        assert_eq!(decode("bcher-kva").as_deref(), Some("bücher"));
    }
}
