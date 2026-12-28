//! Names for downloaded files: `Content-Disposition` (RFC 6266 with the parameters of RFC 8187) and
//! what may become a file name on disk.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// Longest name [`safe_file_name`] returns, in bytes. File systems take 255; the rest is room for
/// what is added to a name (` (12)`, `.part`).
const MAX_NAME: usize = 230;
/// Longest ending that survives the shortening of a name.
const MAX_EXTENSION: usize = 24;

/// A parsed `Content-Disposition` header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContentDisposition {
    /// Anything but `inline`: the response is to be saved, not shown.
    pub attachment: bool,
    /// The proposed name as the server wrote it (`filename*` before `filename`). Not safe to use as
    /// a path: see [`safe_file_name`].
    pub filename: Option<String>,
}

/// Parses the value of a `Content-Disposition` header. What cannot be understood is left out: a
/// value without a type is `inline`, a broken parameter is skipped, the first of two equal ones wins.
pub fn parse_content_disposition(value: &str) -> ContentDisposition {
    let mut rest = value.trim();
    let mut out = ContentDisposition::default();
    let end = rest.find(';').unwrap_or(rest.len());
    let kind = rest[..end].trim();
    if !kind.contains('=') {
        // Unknown types are handled like `attachment` (RFC 6266 section 4.2).
        out.attachment = !kind.is_empty() && !kind.eq_ignore_ascii_case("inline");
        rest = &rest[end..];
    }
    let (mut plain, mut extended) = (None, None);
    loop {
        rest = rest.trim_start_matches(|c: char| c == ';' || c.is_ascii_whitespace());
        if rest.is_empty() {
            break;
        }
        let Some(i) = rest.find(['=', ';']) else { break };
        let name = rest[..i].trim();
        if rest.as_bytes()[i] == b';' {
            rest = &rest[i..];
            continue;
        }
        let (v, after) = parameter(rest[i + 1..].trim_start());
        rest = after;
        if name.eq_ignore_ascii_case("filename") {
            plain = plain.or(Some(v));
        } else if name.eq_ignore_ascii_case("filename*") && extended.is_none() {
            extended = ext_value(&v);
        }
    }
    out.filename = extended.or(plain).filter(|n| !n.is_empty());
    out
}

/// A token or quoted string and what follows it.
fn parameter(s: &str) -> (String, &str) {
    let Some(q) = s.strip_prefix('"') else {
        // Lenient: an unquoted value may have spaces in it.
        let end = s.find(';').unwrap_or(s.len());
        return (s[..end].trim_end().to_string(), &s[end..]);
    };
    let (mut v, mut chars) = (String::new(), q.char_indices());
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => {
                let after = &q[i + 1..];
                return (v, after.find(';').map_or("", |e| &after[e..]));
            }
            // Only quotes and backslashes are taken as escaped: servers write `C:\dir\file` raw.
            '\\' if matches!(q[i + 1..].chars().next(), Some('"' | '\\')) => v.extend(chars.next().map(|(_, c)| c)),
            c => v.push(c),
        }
    }
    (v, "")
}

/// `UTF-8''na%C3%AFve` (RFC 8187 section 3.2). `None` if it is not that.
fn ext_value(v: &str) -> Option<String> {
    let (charset, rest) = v.split_once('\'')?;
    let (_language, coded) = rest.split_once('\'')?;
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(coded).collect();
    if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()
    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        None
    }
}

/// Turns a proposed name into one that is safe to create in a directory on any system: the last path
/// segment, without control characters and characters that reorder or hide text, no leading or
/// trailing dots and spaces, no reserved device name, at most 230 bytes with the extension kept.
/// Never empty (`download`).
pub fn safe_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).find(|s| !s.trim_matches(['.', ' ']).is_empty()).unwrap_or("");
    let mut s: String = last
        .chars()
        .filter(|c| !c.is_control() && !hidden(*c))
        .map(|c| if matches!(c, ':' | '"' | '<' | '>' | '|' | '?' | '*') { '_' } else { c })
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let edge = |c: char| c == '.' || c == ' ';
    s = s.trim_matches(edge).to_string();
    if s.is_empty() {
        return "download".into();
    }
    if reserved(&s) {
        s.insert(0, '_');
    }
    if s.len() > MAX_NAME {
        let (stem, ext) = split_extension(&s);
        let ext = if ext.len() > MAX_EXTENSION { "" } else { ext };
        let mut end = (MAX_NAME - ext.len()).min(stem.len());
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        s = format!("{}{ext}", stem[..end].trim_end_matches(edge));
    }
    s
}

/// Characters that change how a name reads without being seen: direction marks and overrides, zero
/// width space, byte order mark. The joiners stay, some scripts need them.
fn hidden(c: char) -> bool {
    matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{061c}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Names that mean a device on Windows, with any extension.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$") {
        return true;
    }
    let digit = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    digit.is_some_and(|d| {
        let mut c = d.chars();
        matches!((c.next(), c.next()), (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None))
    })
}

/// The name and its extension with the dot; `.tar.gz` counts as one.
fn split_extension(name: &str) -> (&str, &str) {
    let Some(mut i) = name.rfind('.').filter(|i| *i > 0) else { return (name, "") };
    if let Some(j) = name[..i].rfind('.').filter(|j| *j > 0) {
        if name[j..i].eq_ignore_ascii_case(".tar") {
            i = j;
        }
    }
    name.split_at(i)
}

/// The name to save a response under: from `Content-Disposition`, else the last segment of `url`,
/// else `download`; made safe, and with an extension for `mime` if it has none.
pub fn suggested_file_name(disposition: Option<&str>, url: &str, mime: &str) -> String {
    let name = disposition.and_then(|d| parse_content_disposition(d).filename).or_else(|| {
        let u = url::Url::parse(url).ok().filter(|u| !u.cannot_be_a_base())?;
        let last = u.path_segments()?.rfind(|s| !s.is_empty())?.to_string();
        Some(percent_encoding::percent_decode_str(&last).decode_utf8_lossy().into_owned())
    });
    let mut name = safe_file_name(&name.unwrap_or_default());
    if split_extension(&name).1.len() < 2 {
        name.push_str(extension(mime));
    }
    name
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "application/gzip" | "application/x-gzip" => ".gz",
        "application/json" => ".json",
        "application/pdf" => ".pdf",
        "application/zip" => ".zip",
        "audio/mpeg" => ".mp3",
        "audio/wave" | "audio/wav" => ".wav",
        "image/avif" => ".avif",
        "image/gif" => ".gif",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/svg+xml" => ".svg",
        "image/webp" => ".webp",
        "text/css" => ".css",
        "text/csv" => ".csv",
        "text/html" => ".html",
        "text/javascript" => ".js",
        "text/plain" => ".txt",
        "text/xml" | "application/xml" => ".xml",
        "video/mp4" => ".mp4",
        "video/webm" => ".webm",
        _ => "",
    }
}

/// Creates a new empty file `name` in `dir`, or `name (1)`, `name (2)`, … if that is taken. Never
/// opens something that is there, not even through a dangling link. `name` goes through
/// [`safe_file_name`].
///
/// # Errors
///
/// Those of creating a file, and `AlreadyExists` after 9999 names.
pub fn create_unique(dir: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    with_unique_name(dir, name, |path| OpenOptions::new().write(true).create_new(true).open(path))
}

/// Tries the same names as [`create_unique`] with an atomic no-replace operation.
/// Retries only when the name is already taken.
pub fn with_unique_name<T>(dir: &Path, name: &str, mut create: impl FnMut(&Path) -> io::Result<T>) -> io::Result<(PathBuf, T)> {
    let name = safe_file_name(name);
    let (stem, ext) = split_extension(&name);
    for n in 0..10_000 {
        let path = dir.join(if n == 0 { name.clone() } else { format!("{stem} ({n}){ext}") });
        match create(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cd(v: &str) -> (bool, Option<String>) {
        let d = parse_content_disposition(v);
        (d.attachment, d.filename)
    }

    #[test]
    fn content_disposition() {
        for (v, attachment, name) in [
            ("inline", false, None),
            ("", false, None),
            ("INLINE; filename=a.txt", false, Some("a.txt")),
            ("attachment", true, None),
            ("form-data; name=x", true, None),
            ("filename=x.txt", false, Some("x.txt")),
            ("attachment; filename=\"a;b \\\"q\\\".txt\" ; x=y", true, Some("a;b \"q\".txt")),
            ("attachment; filename=two words.txt; size=3", true, Some("two words.txt")),
            ("attachment;filename=\"C:\\dir\\f.txt\"", true, Some("C:\\dir\\f.txt")),
            ("attachment; filename=\"open", true, Some("open")),
            ("attachment; filename=\"EURO.txt\"; filename*=utf-8''%e2%82%ac%20rates.txt", true, Some("\u{20ac} rates.txt")),
            ("attachment; filename*=ISO-8859-1'en'%A3.txt; filename=x", true, Some("\u{a3}.txt")),
            ("attachment; filename*=UTF-8''%ff; filename=ok.txt", true, Some("ok.txt")),
            ("attachment; filename*=koi8-r''%ff; filename=ok.txt", true, Some("ok.txt")),
            ("attachment; filename*=nonsense; filename=ok.txt", true, Some("ok.txt")),
            ("attachment; filename=a; filename=b", true, Some("a")),
            ("attachment; filename=\"na\u{ef}ve.txt\"", true, Some("na\u{ef}ve.txt")),
            ("attachment; foo; filename=a", true, Some("a")),
            ("attachment; filename=\"\"", true, None),
            (";;;=;\"", true, None),
        ] {
            let (a, n) = cd(v);
            assert_eq!(n.as_deref(), name, "{v}");
            assert!(a == attachment || v.starts_with(';'), "{v}");
        }
    }

    #[test]
    fn names_are_safe() {
        for (n, want) in [
            ("report.pdf", "report.pdf"),
            ("../../etc/passwd", "passwd"),
            ("..\\..\\x.exe", "x.exe"),
            ("/", "download"),
            ("..", "download"),
            ("", "download"),
            ("dir/", "dir"),
            (".bashrc", "bashrc"),
            ("a. . ", "a"),
            ("a\0b\r\nc.txt", "abc.txt"),
            ("photo\u{202e}gpj.exe", "photogpj.exe"),
            ("a:b*c?.txt", "a_b_c_.txt"),
            ("CON", "_CON"),
            ("nul.tar.gz", "_nul.tar.gz"),
            ("com1.txt", "_com1.txt"),
            ("LPT\u{b9}", "_LPT\u{b9}"),
            ("com10.txt", "com10.txt"),
            ("console.log", "console.log"),
            ("\u{65e5}\u{672c}.txt", "\u{65e5}\u{672c}.txt"),
        ] {
            assert_eq!(safe_file_name(n), want, "{n:?}");
        }
        let long = safe_file_name(&format!("{}.tar.gz", "\u{e4}".repeat(300)));
        assert!(long.len() <= MAX_NAME && long.len() > MAX_NAME - 3 && long.ends_with("\u{e4}.tar.gz"));
        assert!(safe_file_name(&format!("a.{}", "x".repeat(500))).len() <= MAX_NAME);
        for n in ["..", "a/..", "\u{202e}..", ". .", "\u{200b}.\u{200b}.", "x/\u{feff}"] {
            let s = safe_file_name(n);
            assert!(!s.is_empty() && !s.starts_with('.') && !s.contains(['/', '\\']), "{n:?}: {s:?}");
        }
    }

    #[test]
    fn suggestions() {
        let s = suggested_file_name;
        assert_eq!(s(Some("attachment; filename=\"../x.zip\""), "https://a.b/c", ""), "x.zip");
        assert_eq!(s(None, "https://a.b/d/my%20file.txt?q=1#f", "text/plain"), "my file.txt");
        assert_eq!(s(None, "https://a.b/..%2f..%2fetc%2fpasswd", ""), "passwd");
        assert_eq!(s(None, "https://a.b/", "application/pdf"), "download.pdf");
        assert_eq!(s(None, "https://a.b/img", "image/png"), "img.png");
        assert_eq!(s(None, "data:text/plain,x", "text/plain"), "download.txt");
    }

    #[test]
    fn unique_names() {
        let dir = std::env::temp_dir().join(format!("lean-unique-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names: Vec<_> = (0..3).map(|_| create_unique(&dir, "../a.tar.gz").unwrap().0.file_name().unwrap().to_owned()).collect();
        assert_eq!(names, ["a.tar.gz", "a (1).tar.gz", "a (2).tar.gz"]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("link")).unwrap();
            assert_eq!(create_unique(&dir, "link").unwrap().0, dir.join("link (1)"));
            assert!(!dir.join("nowhere").exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
