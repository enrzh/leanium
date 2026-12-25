//! Bookmarks files in the Netscape format, which every browser can export:
//! `<DT><A HREF="...">title</A>` in nested `<DL>` lists, folders named by the
//! `<H3>` before their list.

use std::io::Read;
use std::path::PathBuf;

/// Bytes of a file. Icons are part of it.
const MAX_FILE: u64 = 32 << 20;
/// Lists in lists whose names are kept.
const MAX_DEPTH: usize = 32;

/// The contents of the file that the user names; `~/` is the home folder.
pub(crate) fn read(path: &str) -> Result<String, String> {
    let path = match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(PathBuf::from).ok_or("There is no home folder")?.join(rest),
        None => PathBuf::from(path),
    };
    // Nothing that has no end, or waits for one.
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err("There is no such file".into());
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(&path).map_err(|e| format!("Cannot read the file: {e}"))?;
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|e| format!("Cannot read the file: {e}"))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("The file is too large".into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

struct Tag<'a> {
    name: &'a str,
    closes: bool,
    href: Option<&'a str>,
    /// Where it ends.
    end: usize,
}

/// The tag that starts with the `<` at `at`. Quoted values may have `>` in them.
fn tag(text: &str, at: usize) -> Tag<'_> {
    let b = text.as_bytes();
    let is = |i: usize, f: fn(u8) -> bool| b.get(i).is_some_and(|&c| f(c));
    let mut i = at + 1;
    let closes = b.get(i) == Some(&b'/');
    i += usize::from(closes);
    let start = i;
    while is(i, |c| c.is_ascii_alphanumeric()) {
        i += 1;
    }
    let name = text.get(start..i).unwrap_or("");
    let mut href = None;
    loop {
        while is(i, |c| c.is_ascii_whitespace() || c == b'/') {
            i += 1;
        }
        if i >= b.len() || b[i] == b'>' {
            break;
        }
        let key = i;
        i += 1;
        while is(i, |c| !c.is_ascii_whitespace() && !matches!(c, b'=' | b'>' | b'/')) {
            i += 1;
        }
        let key = text.get(key..i).unwrap_or("");
        while is(i, |c| c.is_ascii_whitespace()) {
            i += 1;
        }
        if b.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while is(i, |c| c.is_ascii_whitespace()) {
            i += 1;
        }
        let (from, to);
        match b.get(i) {
            Some(&q @ (b'"' | b'\'')) => {
                from = i + 1;
                to = b.iter().skip(from).position(|&c| c == q).map_or(b.len(), |n| from + n);
                i = (to + 1).min(b.len());
            }
            _ => {
                from = i;
                while is(i, |c| !c.is_ascii_whitespace() && c != b'>') {
                    i += 1;
                }
                to = i;
            }
        }
        if key.eq_ignore_ascii_case("href") {
            href = text.get(from..to);
        }
    }
    Tag { name, closes, href, end: (i + 1).min(b.len()) }
}

/// Decodes the character references that exporters write.
fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let end = after.bytes().take(10).position(|c| c == b';');
        let name = end.and_then(|e| after.get(..e));
        let c = name.and_then(|n| match n {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                let n = n.strip_prefix('#')?;
                let code = match n.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => n.parse().ok(),
                };
                code.and_then(char::from_u32)
            }
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = after.get(e + 1..).unwrap_or("");
            }
            _ => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Calls `each` with the address, title and folder of every link.
pub(crate) fn parse(text: &str, mut each: impl FnMut(&str, &str, &str)) {
    let mut folders: Vec<String> = Vec::new();
    // The name of the next list.
    let mut named = String::new();
    // Where the text of an open `<a>` or `<h3>` starts, with the address.
    let mut open: Option<(usize, Option<&str>)> = None;
    let mut at = 0;
    while let Some(start) = text.get(at..).and_then(|t| t.find('<')).map(|n| at + n) {
        if text.get(start..).is_some_and(|t| t.starts_with("<!--")) {
            at = text.get(start + 4..).and_then(|t| t.find("-->")).map_or(text.len(), |n| start + 4 + n + 3);
            continue;
        }
        let t = tag(text, start);
        at = t.end.max(start + 1);
        let name = t.name.to_ascii_lowercase();
        match (name.as_str(), t.closes) {
            ("a", false) => open = t.href.map(|h| (t.end, Some(h))),
            ("h3", false) => open = Some((t.end, None)),
            ("a", true) => {
                if let Some((from, Some(href))) = open.take() {
                    let title = decode(text.get(from..start).unwrap_or("").trim());
                    let path: Vec<&str> = folders.iter().map(String::as_str).filter(|f| !f.is_empty()).collect();
                    each(&decode(href), &title, &path.join(" / "));
                }
            }
            ("h3", true) => {
                if let Some((from, None)) = open.take() {
                    named = decode(text.get(from..start).unwrap_or("").trim()).chars().take(100).collect();
                }
            }
            ("dl", false) if folders.len() < MAX_DEPTH => folders.push(std::mem::take(&mut named)),
            ("dl", true) => {
                folders.pop();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(text: &str) -> Vec<(String, String, String)> {
        let mut all = Vec::new();
        parse(text, |u, t, f| all.push((u.to_owned(), t.to_owned(), f.to_owned())));
        all
    }

    #[test]
    fn folders_and_references() {
        let file = "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<!-- <a href=no>no</a> -->\n<H1>Bookmarks</H1>\n<DL><p>\n\
            <DT><H3 ADD_DATE=\"1\">Work</H3>\n<DL><p>\n\
            <DT><A ICON=\"data:image/png;base64,a>b\" HREF=\"https://a.test/?x=1&amp;y=2\">R&amp;D &#8364; &nope;</A>\n\
            </DL><p>\n<dt><a href='https://b.test/'>B</a>\n</DL>";
        let want = [
            ("https://a.test/?x=1&y=2", "R&D \u{20ac} &nope;", "Work"),
            ("https://b.test/", "B", ""),
        ];
        let want: Vec<_> = want.map(|(u, t, f)| (u.to_owned(), t.to_owned(), f.to_owned())).into();
        assert_eq!(links(file), want);
    }

    #[test]
    fn damage_ends() {
        for bad in ["<", "<a href=\"", "<a href='x'>y", "</dl></dl><!--", "<a =\"\"\"<<", "<a href=é>é</a>&#99999999;&"] {
            links(bad);
            assert_eq!(decode("&#x41;&"), "A&");
        }
    }
}
