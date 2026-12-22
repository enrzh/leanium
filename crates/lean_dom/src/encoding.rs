//! Choosing the character encoding of a byte stream: BOM, then the caller's
//! hint, then a `<meta>` prescan, then UTF-8.

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252, X_USER_DEFINED};

/// How far into the document a `<meta>` declaration may be, per the HTML spec.
pub(crate) const PRESCAN_BYTES: usize = 1024;

/// Returns the encoding and the length of the byte order mark to skip.
pub(crate) fn detect(bytes: &[u8], hint: Option<&str>) -> (&'static Encoding, usize) {
    if let Some(found) = Encoding::for_bom(bytes) {
        return found;
    }
    if let Some(e) = hint.and_then(|h| Encoding::for_label(h.as_bytes())) {
        return (e, 0);
    }
    (
        prescan(&bytes[..bytes.len().min(PRESCAN_BYTES)]).unwrap_or(UTF_8),
        0,
    )
}

fn is_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn rest(&self) -> &[u8] {
        self.bytes.get(self.pos..).unwrap_or(&[])
    }

    fn skip_while(&mut self, f: impl Fn(u8) -> bool) {
        while self.peek().is_some_and(&f) {
            self.pos += 1;
        }
    }

    /// Moves just past the next occurrence of `needle`, or to the end.
    fn skip_past(&mut self, needle: &[u8]) {
        let found = self.rest().windows(needle.len()).position(|w| w == needle);
        self.pos = found.map_or(self.bytes.len(), |i| self.pos + i + needle.len());
    }

    /// The next attribute of a tag as lowercase (name, value); `None` at `>`
    /// or the end of the input.
    fn attribute(&mut self) -> Option<(Vec<u8>, Vec<u8>)> {
        self.skip_while(|b| is_space(b) || b == b'/');
        if self.peek()? == b'>' {
            return None;
        }
        let start = self.pos;
        // A leading `=` belongs to the name.
        self.pos += 1;
        self.skip_while(|b| !is_space(b) && !matches!(b, b'=' | b'/' | b'>'));
        let name = self.bytes[start..self.pos].to_ascii_lowercase();
        self.skip_while(is_space);
        if self.peek() != Some(b'=') {
            return Some((name, Vec::new()));
        }
        self.pos += 1;
        self.skip_while(is_space);
        let value = match self.peek()? {
            quote @ (b'"' | b'\'') => {
                self.pos += 1;
                let start = self.pos;
                self.skip_while(|b| b != quote);
                self.peek()?;
                self.pos += 1;
                &self.bytes[start..self.pos - 1]
            }
            _ => {
                let start = self.pos;
                self.skip_while(|b| !is_space(b) && b != b'>');
                &self.bytes[start..self.pos]
            }
        };
        Some((name, value.to_ascii_lowercase()))
    }
}

fn prescan(bytes: &[u8]) -> Option<&'static Encoding> {
    let mut s = Scanner { bytes, pos: 0 };
    loop {
        s.skip_while(|b| b != b'<');
        let rest = s.rest();
        if rest.is_empty() {
            return None;
        }
        if rest.starts_with(b"<!--") {
            // `<!-->` is a complete comment, so its dashes count twice.
            s.pos += 2;
            s.skip_past(b"-->");
        } else if rest.len() > 5
            && rest[1..5].eq_ignore_ascii_case(b"meta")
            && (is_space(rest[5]) || rest[5] == b'/')
        {
            s.pos += 5;
            if let Some(e) = meta(&mut s) {
                return Some(e);
            }
        } else if matches!(rest, [b'<', b'!' | b'?', ..]) {
            s.skip_past(b">");
        } else if matches!(rest, [b'<', b'/', c, ..] | [b'<', c, ..] if c.is_ascii_alphabetic()) {
            s.skip_while(|b| !is_space(b) && b != b'>');
            while s.attribute().is_some() {}
        } else if rest.starts_with(b"</") {
            s.skip_past(b">");
        } else {
            s.pos += 1;
        }
    }
}

/// Reads the attributes of a `<meta>` tag and returns the encoding it declares.
fn meta(s: &mut Scanner<'_>) -> Option<&'static Encoding> {
    let mut seen: Vec<Vec<u8>> = Vec::new();
    let (mut pragma, mut need_pragma, mut charset) = (false, false, None);
    while let Some((name, value)) = s.attribute() {
        if seen.contains(&name) {
            continue;
        }
        match name.as_slice() {
            b"http-equiv" => pragma = value == b"content-type",
            b"content" if charset.is_none() => {
                if let Some(e) = charset_in_content(&value) {
                    (charset, need_pragma) = (Some(e), true);
                }
            }
            b"charset" => (charset, need_pragma) = (Encoding::for_label(&value), false),
            _ => {}
        }
        seen.push(name);
    }
    if need_pragma && !pragma {
        return None;
    }
    // A readable `<meta>` proves the bytes are ASCII-compatible.
    match charset? {
        e if e == UTF_16LE || e == UTF_16BE => Some(UTF_8),
        e if e == X_USER_DEFINED => Some(WINDOWS_1252),
        e => Some(e),
    }
}

/// Finds `charset=...` in a lowercase `content` attribute value.
fn charset_in_content(value: &[u8]) -> Option<&'static Encoding> {
    let mut s = Scanner {
        bytes: value,
        pos: 0,
    };
    loop {
        s.skip_past(b"charset");
        s.skip_while(is_space);
        if s.peek()? != b'=' {
            continue;
        }
        s.pos += 1;
        s.skip_while(is_space);
        let label = match s.peek()? {
            quote @ (b'"' | b'\'') => {
                let rest = &s.rest()[1..];
                &rest[..rest.iter().position(|&b| b == quote)?]
            }
            _ => {
                let rest = s.rest();
                let end = rest.iter().position(|&b| is_space(b) || b == b';');
                &rest[..end.unwrap_or(rest.len())]
            }
        };
        return Encoding::for_label(label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(bytes: &[u8]) -> &'static str {
        detect(bytes, None).0.name()
    }

    #[test]
    fn precedence() {
        let meta = b"<meta charset=windows-1251>";
        assert_eq!(name(meta), "windows-1251");
        assert_eq!(detect(meta, Some("shift_jis")).0.name(), "Shift_JIS");
        assert_eq!(detect(meta, Some("nonsense")).0.name(), "windows-1251");
        assert_eq!(detect(b"\xEF\xBB\xBF<p>", Some("shift_jis")), (UTF_8, 3));
        assert_eq!(detect(b"\xFF\xFEa\0", None), (UTF_16LE, 2));
        assert_eq!(name(b"plain"), "UTF-8");
    }

    #[test]
    fn meta_forms() {
        assert_eq!(
            name(b"<!doctype html><head><META CHARSET = 'latin1' >"),
            "windows-1252"
        );
        let pragma = b"<meta http-equiv=Content-Type content='text/html; charset=koi8-r'>";
        assert_eq!(name(pragma), "KOI8-R");
        assert_eq!(name(b"<meta content='text/html; charset=koi8-r'>"), "UTF-8");
        assert_eq!(
            name(b"<!-- <meta charset=koi8-r> --><meta charset=gbk>"),
            "GBK"
        );
        assert_eq!(
            name(b"<a title='<meta charset=koi8-r>'><meta charset=gbk>"),
            "GBK"
        );
        assert_eq!(name(b"<!--><meta charset=gbk>"), "GBK");
        assert_eq!(name(b"<meta charset=utf-16>"), "UTF-8");
        assert_eq!(name(b"<meta charset=x-user-defined>"), "windows-1252");
    }

    #[test]
    fn truncated_input_does_not_panic() {
        let s: &[u8] = b"<!-- x --></b a><?x><meta http-equiv = 'content-type' content=\"charset='gbk' charset\"/><";
        for end in 0..=s.len() {
            for start in 0..=end {
                detect(&s[start..end], None);
            }
        }
    }
}
