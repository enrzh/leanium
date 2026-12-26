//! `Content-Type` parsing and the small MIME sniffer.

/// Split a `Content-Type` value into a lower-case essence (`type/subtype`) and
/// an optional lower-case charset label. Returns `None` for the essence when
/// the value is not a plausible MIME type.
pub fn parse_content_type(value: &str) -> (Option<String>, Option<String>) {
    let mut parts = value.split(';');
    let essence = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let valid = match essence.split_once('/') {
        Some((t, s)) => is_token(t) && is_token(s),
        None => false,
    };
    let mut charset = None;
    for p in parts {
        if let Some((k, v)) = p.split_once('=') {
            if k.trim().eq_ignore_ascii_case("charset") {
                let v = v.trim();
                let v = v
                    .strip_prefix('"')
                    .and_then(|x| x.strip_suffix('"'))
                    .unwrap_or(v)
                    .trim();
                if !v.is_empty() {
                    // The last charset parameter wins, as in the Fetch MIME parser.
                    charset = Some(v.to_ascii_lowercase());
                }
            }
        }
    }
    (if valid { Some(essence) } else { None }, charset)
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
        })
}

/// Sniff a MIME type from the first bytes and the URL path. Used only when the
/// server sent no usable `Content-Type`. Returns `None` if nothing matches.
pub fn sniff_mime(body: &[u8], path: &str) -> Option<&'static str> {
    let head = &body[..body.len().min(512)];
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if head.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if head.get(4..12).is_some_and(|b| b == b"ftypavif" || b == b"ftypavis") {
        return Some("image/avif");
    }
    let text = trim_leading_ws(skip_bom(head));
    if (starts_with_ci(text, b"<?xml") || starts_with_ci(text, b"<svg")) && contains_ci(head, b"<svg") {
        return Some("image/svg+xml");
    }
    const HTML_TAGS: [&[u8]; 17] = [
        b"<!doctype html", b"<html", b"<head", b"<body", b"<script", b"<iframe", b"<h1",
        b"<div", b"<font", b"<table", b"<a", b"<style", b"<title", b"<b", b"<br", b"<p",
        b"<!--",
    ];
    for tag in HTML_TAGS {
        if starts_with_ci(text, tag) {
            // The tag name must end at whitespace or '>' (or be a comment/doctype).
            let next = text.get(tag.len()).copied();
            if tag == b"<!--" || matches!(next, Some(b' ' | b'>' | b'\t' | b'\n' | b'\r' | 0x0c)) {
                return Some("text/html");
            }
        }
    }
    let ext = path.rsplit('/').next().unwrap_or("").rsplit_once('.').map(|(_, e)| e);
    match ext.map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("css") => Some("text/css"),
        Some("html" | "htm") => Some("text/html"),
        Some("svg") => Some("image/svg+xml"),
        Some("pdf") => Some("application/pdf"),
        Some("js" | "mjs") => Some("text/javascript"),
        Some("json") => Some("application/json"),
        Some("txt") => Some("text/plain"),
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        Some("avif") => Some("image/avif"),
        _ => None,
    }
}

fn skip_bom(b: &[u8]) -> &[u8] {
    b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b)
}

fn trim_leading_ws(b: &[u8]) -> &[u8] {
    let n = b
        .iter()
        .take_while(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c))
        .count();
    &b[n..]
}

fn starts_with_ci(h: &[u8], p: &[u8]) -> bool {
    h.len() >= p.len() && h[..p.len()].eq_ignore_ascii_case(p)
}

fn contains_ci(h: &[u8], p: &[u8]) -> bool {
    h.windows(p.len()).any(|w| w.eq_ignore_ascii_case(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_and_charset() {
        let (m, c) = parse_content_type("Text/HTML; Charset=\"UTF-8\"");
        assert_eq!(m.as_deref(), Some("text/html"));
        assert_eq!(c.as_deref(), Some("utf-8"));
        let (m, c) = parse_content_type("text/css;charset=iso-8859-1;x=y");
        assert_eq!((m.as_deref(), c.as_deref()), (Some("text/css"), Some("iso-8859-1")));
        assert_eq!(parse_content_type("garbage"), (None, None));
        assert_eq!(parse_content_type(""), (None, None));
        assert_eq!(parse_content_type("a/b; charset="), (Some("a/b".into()), None));
    }

    #[test]
    fn sniffing() {
        assert_eq!(sniff_mime(b"\x89PNG\r\n\x1a\nxxxx", "/a"), Some("image/png"));
        assert_eq!(sniff_mime(b"\xff\xd8\xff\xe0", "/a"), Some("image/jpeg"));
        assert_eq!(sniff_mime(b"GIF89a....", "/a"), Some("image/gif"));
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBPVP8 ", "/a"), Some("image/webp"));
        assert_eq!(sniff_mime(b"  \n<!DOCTYPE html><p>", "/a"), Some("text/html"));
        assert_eq!(sniff_mime(b"<HTML>", "/a"), Some("text/html"));
        assert_eq!(sniff_mime(b"<?xml version='1.0'?><svg xmlns=''/>", "/a"), Some("image/svg+xml"));
        assert_eq!(sniff_mime(b"<svg/>", "/a"), Some("image/svg+xml"));
        assert_eq!(sniff_mime(b"\0\0\0\x1cftypavif", "/a"), Some("image/avif"));
        assert_eq!(sniff_mime(b"a{color:red}", "/s/site.CSS"), Some("text/css"));
        assert_eq!(sniff_mime(b"<abc>", "/x"), None);
        assert_eq!(sniff_mime(b"", "/"), None);
        assert_eq!(sniff_mime(b"<a>", "/"), Some("text/html"));
    }
}
