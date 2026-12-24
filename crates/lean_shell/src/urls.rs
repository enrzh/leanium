//! URL handling: command-line input, resolution, `srcset` and `sizes`.

use std::borrow::Cow;

use encoding_rs::{EncoderResult, Encoding, UTF_8};
use lean_style::Url;

/// An address without what the URL standard ignores around it: control characters
/// and spaces of ASCII, and no other white space. With more taken off, an address
/// would mean something else here than to the script that has looked at it.
pub(crate) fn bare(address: &str) -> &str {
    address.trim_matches(|c| c <= ' ')
}

/// Whether an address is a script, without reading all of it.
pub(crate) fn is_code(address: &str) -> bool {
    // The parser drops these wherever they are.
    let mut chars = bare(address).chars().filter(|c| !matches!(c, '\t' | '\n' | '\r'));
    "javascript:".chars().all(|want| chars.next().is_some_and(|c| c.eq_ignore_ascii_case(&want)))
}

/// Turns what the user typed into a URL: `http(s):`, `file:`, `data:` and
/// `about:` URLs are kept; anything else is a file path (relative paths are
/// taken from the current directory).
pub fn parse_input_url(input: &str) -> Result<Url, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("empty URL".into());
    }
    if let Ok(url) = Url::parse(input) {
        if matches!(url.scheme(), "http" | "https" | "file" | "data" | "about") {
            return Ok(url);
        }
    }
    let path = std::path::Path::new(input);
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot read the current directory: {e}"))?
            .join(path)
    };
    Url::from_file_path(&abs).map_err(|()| format!("not a URL or usable path: {input}"))
}

/// Resolves `href` against `base`. The fragment is dropped, since it never
/// reaches the server. Returns `None` for empty references and for schemes
/// that are never fetched as sub-resources.
pub fn resolve_url(base: Option<&Url>, href: &str) -> Option<Url> {
    let href = bare(href);
    if href.is_empty() {
        return None;
    }
    let mut url = match base {
        Some(b) => b.join(href).ok()?,
        None => Url::parse(href).ok()?,
    };
    if !matches!(url.scheme(), "http" | "https" | "file" | "data" | "blob") {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

/// Text in another encoding; `instead` is for characters that it does not have.
pub(crate) fn encode<'t>(text: &'t str, encoding: &'static Encoding, instead: impl Fn(char) -> String) -> Cow<'t, [u8]> {
    if encoding == UTF_8 {
        return Cow::Borrowed(text.as_bytes());
    }
    let mut encoder = encoding.new_encoder();
    let (mut out, mut rest) = (Vec::with_capacity(text.len()), text);
    loop {
        out.reserve(rest.len() + 16);
        let (result, read) = encoder.encode_from_utf8_to_vec_without_replacement(rest, &mut out, true);
        rest = &rest[read..];
        match result {
            EncoderResult::InputEmpty => return Cow::Owned(out),
            EncoderResult::OutputFull => {}
            // It is back in ASCII then.
            EncoderResult::Unmappable(c) => out.extend(instead(c).into_bytes()),
        }
    }
}

/// `base.join(href)` for a document in this encoding: the query of a link is
/// written in it.
pub(crate) fn join(base: &Url, href: &str, encoding: &'static Encoding) -> Option<Url> {
    let encoding = encoding.output_encoding();
    if encoding == UTF_8 || href.is_ascii() {
        return base.join(href).ok();
    }
    fn query<'t>(text: &'t str, encoding: &'static Encoding) -> Cow<'t, [u8]> {
        encode(text, encoding, |c| format!("%26%23{}%3B", c as u32))
    }
    Url::options().base_url(Some(base)).encoding_override(Some(&|text| query(text, encoding))).parse(href).ok()
}

/// What a `srcset` candidate says about its resolution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Descriptor {
    /// `2x`: device pixels per image pixel.
    Density(f32),
    /// `640w`: the image is this many pixels wide.
    Width(u32),
    /// No descriptor, which means `1x`.
    None,
}

/// One entry of a `srcset`.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// The URL as written.
    pub url: String,
    /// Its descriptor.
    pub descriptor: Descriptor,
}

/// Parses a `srcset` attribute (HTML "parse a srcset attribute"). Malformed
/// candidates are dropped.
pub fn parse_srcset(input: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut rest = input;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            break;
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let mut url = &rest[..end];
        rest = &rest[end..];
        let mut descriptors = "";
        if url.ends_with(',') {
            url = url.trim_end_matches(',');
        } else {
            // Descriptors run to the next comma outside parentheses.
            let mut depth = 0i32;
            let mut stop = rest.len();
            for (i, c) in rest.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    ',' if depth <= 0 => {
                        stop = i;
                        break;
                    }
                    _ => {}
                }
            }
            descriptors = &rest[..stop];
            rest = &rest[stop..];
        }
        if url.is_empty() {
            continue;
        }
        if let Some(descriptor) = parse_descriptors(descriptors) {
            out.push(Candidate {
                url: url.to_owned(),
                descriptor,
            });
        }
    }
    out
}

fn parse_descriptors(text: &str) -> Option<Descriptor> {
    let mut result = Descriptor::None;
    let mut seen = false;
    for token in text.split_ascii_whitespace() {
        if seen {
            return None;
        }
        seen = true;
        let (num, unit) = token.split_at(token.len().checked_sub(1)?);
        result = match unit {
            "x" => {
                let d: f32 = num.parse().ok()?;
                if !(d.is_finite() && d > 0.0) {
                    return None;
                }
                Descriptor::Density(d)
            }
            "w" => {
                let w: u32 = num.parse().ok()?;
                if w == 0 {
                    return None;
                }
                Descriptor::Width(w)
            }
            _ => return None,
        };
    }
    Some(result)
}

/// Picks the candidate to load: the smallest density that reaches `dpr`, or
/// the largest density if none does. `slot_width` (CSS px) turns `w`
/// descriptors into densities. Ties go to the earlier candidate.
pub fn select_candidate(cands: &[Candidate], dpr: f32, slot_width: f32) -> Option<&Candidate> {
    let slot = if slot_width > 0.0 { slot_width } else { 1.0 };
    let density = |c: &Candidate| match c.descriptor {
        Descriptor::Density(d) => d,
        Descriptor::Width(w) => w as f32 / slot,
        Descriptor::None => 1.0,
    };
    let mut best: Option<(&Candidate, f32)> = None;
    for c in cands {
        let d = density(c);
        best = match best {
            None => Some((c, d)),
            Some((b, bd)) => {
                let better = if bd >= dpr {
                    d >= dpr && d < bd
                } else {
                    d > bd
                };
                if better {
                    Some((c, d))
                } else {
                    Some((b, bd))
                }
            }
        };
    }
    best.map(|b| b.0)
}

/// The slot width in CSS px from a `sizes` attribute. `media_matches`
/// evaluates the media condition of an entry. Falls back to `100vw`.
pub fn slot_width(sizes: &str, viewport_width: f32, media_matches: &dyn Fn(&str) -> bool) -> f32 {
    for entry in split_top_level(sizes) {
        let entry = entry.trim_ascii();
        if entry.is_empty() {
            continue;
        }
        let (cond, len) = split_last_token(entry);
        if !cond.trim_ascii().is_empty() && !media_matches(cond.trim_ascii()) {
            continue;
        }
        return parse_length(len, viewport_width).unwrap_or(viewport_width);
    }
    viewport_width
}

/// Splits at commas outside parentheses.
fn split_top_level(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Splits `(cond) 480px` into `(cond)` and `480px`; the length may be a
/// function like `calc(100vw - 20px)`.
fn split_last_token(entry: &str) -> (&str, &str) {
    let mut depth = 0i32;
    for (i, c) in entry.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => depth -= 1,
            c if c.is_ascii_whitespace() && depth == 0 => {
                return (&entry[..i], entry[i..].trim_ascii());
            }
            _ => {}
        }
    }
    ("", entry)
}

fn parse_length(s: &str, viewport_width: f32) -> Option<f32> {
    let s = s.trim();
    let split = s.find(|c: char| c.is_ascii_alphabetic())?;
    let value: f32 = s[..split].trim().parse().ok()?;
    let v = match &s[split..].to_ascii_lowercase()[..] {
        "px" => value,
        "vw" => value * viewport_width / 100.0,
        "em" | "rem" => value * 16.0,
        _ => return None,
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_urls() {
        assert_eq!(parse_input_url("https://example.com/a").unwrap().as_str(), "https://example.com/a");
        assert_eq!(parse_input_url("data:text/html,hi").unwrap().scheme(), "data");
        assert_eq!(parse_input_url("file:///tmp/x.html").unwrap().path(), "/tmp/x.html");
        let rel = parse_input_url("some/page.html").unwrap();
        assert_eq!(rel.scheme(), "file");
        assert!(rel.path().ends_with("/some/page.html"));
        assert!(parse_input_url("  ").is_err());
    }

    #[test]
    fn resolution() {
        let base = Url::parse("https://a.test/dir/page.html?q=1").unwrap();
        let r = |h| resolve_url(Some(&base), h).map(String::from);
        assert_eq!(r("x.png").as_deref(), Some("https://a.test/dir/x.png"));
        assert_eq!(r("/x.png#f").as_deref(), Some("https://a.test/x.png"));
        assert_eq!(r("../x.png").as_deref(), Some("https://a.test/x.png"));
        assert_eq!(r("//b.test/x").as_deref(), Some("https://b.test/x"));
        assert_eq!(r("  ").as_deref(), None);
        assert_eq!(r("javascript:alert(1)").as_deref(), None);
        assert_eq!(r("mailto:a@b").as_deref(), None);
        assert!(r("data:image/png;base64,AAAA").is_some());
        // Without a base only absolute references work.
        assert!(resolve_url(None, "x.png").is_none());
        assert!(resolve_url(None, "http://a.test/x.png").is_some());
    }

    #[test]
    fn srcset_parsing() {
        let c = parse_srcset("a.png, b.png 2x,c.png 1.5x , d.png 640w");
        let got: Vec<_> = c.iter().map(|c| (c.url.as_str(), c.descriptor)).collect();
        assert_eq!(
            got,
            vec![
                ("a.png", Descriptor::None),
                ("b.png", Descriptor::Density(2.0)),
                ("c.png", Descriptor::Density(1.5)),
                ("d.png", Descriptor::Width(640)),
            ]
        );
        // Commas inside a data URL are part of the URL.
        let c = parse_srcset("data:image/png;base64,AAA= 2x, b.png");
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].url, "data:image/png;base64,AAA=");
        // Malformed input never panics and drops the bad entries.
        assert!(parse_srcset("a.png 2y").is_empty());
        assert!(parse_srcset("a.png 0x").is_empty());
        assert!(parse_srcset("a.png 2x 3x").is_empty());
        assert!(parse_srcset(",,, ,").is_empty());
        assert!(parse_srcset("").is_empty());
        assert!(parse_srcset("a.png (").len() <= 1);
    }

    #[test]
    fn srcset_selection() {
        let c = parse_srcset("a.png 1x, b.png 2x, c.png 3x");
        assert_eq!(select_candidate(&c, 1.0, 100.0).unwrap().url, "a.png");
        assert_eq!(select_candidate(&c, 2.0, 100.0).unwrap().url, "b.png");
        assert_eq!(select_candidate(&c, 1.5, 100.0).unwrap().url, "b.png");
        // No candidate reaches the ratio: take the largest.
        assert_eq!(select_candidate(&c, 4.0, 100.0).unwrap().url, "c.png");
        // Width descriptors against a 400px slot.
        let w = parse_srcset("s.png 400w, m.png 800w, l.png 1600w");
        assert_eq!(select_candidate(&w, 1.0, 400.0).unwrap().url, "s.png");
        assert_eq!(select_candidate(&w, 2.0, 400.0).unwrap().url, "m.png");
        assert_eq!(select_candidate(&w, 3.0, 400.0).unwrap().url, "l.png");
        assert!(select_candidate(&[], 1.0, 400.0).is_none());
    }

    #[test]
    fn sizes() {
        let never = |_: &str| false;
        let always = |_: &str| true;
        assert_eq!(slot_width("", 1000.0, &never), 1000.0);
        assert_eq!(slot_width("50vw", 1000.0, &never), 500.0);
        assert_eq!(slot_width("320px", 1000.0, &never), 320.0);
        assert_eq!(slot_width("(max-width: 600px) 480px, 800px", 1000.0, &never), 800.0);
        assert_eq!(slot_width("(max-width: 600px) 480px, 800px", 1000.0, &always), 480.0);
        // Unknown lengths fall back to the viewport.
        assert_eq!(slot_width("calc(100vw - 20px)", 1000.0, &never), 1000.0);
    }

    #[test]
    fn a_query_is_written_in_the_encoding_of_the_document() {
        let base = Url::parse("https://a.test/d/").unwrap();
        let to = |href, encoding| String::from(join(&base, href, encoding).unwrap());
        assert_eq!(to("ä?ä#ä", UTF_8), "https://a.test/d/%C3%A4?%C3%A4#%C3%A4");
        assert_eq!(to("ä?ä&あ#ä", encoding_rs::WINDOWS_1252), "https://a.test/d/%C3%A4?%E4&%26%2312354%3B#%C3%A4");
        assert_eq!(to("?あ", encoding_rs::UTF_16LE), "https://a.test/d/?%E3%81%82");
        assert_eq!(to("?a %", encoding_rs::EUC_KR), "https://a.test/d/?a%20%");
    }
}
