//! The computed MIME type of a response, after the WHATWG "MIME Sniffing" standard (sections 5 to
//! 7), and the question whether a navigation ends in a download.
//!
//! [`sniff_mime`](crate::sniff_mime) is something else: the quick guess behind
//! [`Response::mime`](crate::Response::mime) for responses without a type.

use crate::mime::parse_content_type;

/// Bytes of a body worth waiting for before [`compute_mime`] is asked (the standard's 1445).
pub const SNIFF_LENGTH: usize = 1445;

/// The type to treat a response as. `content_type` is the header as sent, `nosniff` whether
/// `X-Content-Type-Options: nosniff` was there, `head` the first bytes of the body
/// ([`SNIFF_LENGTH`], or all of it if shorter).
///
/// The server's word counts, except where the standard knows it to be unreliable: no or an unknown
/// type is guessed from the bytes, `text/plain` that is binary becomes `application/octet-stream`
/// (so it is saved, never run), and images, audio and video are told apart by their signatures.
pub fn compute_mime(content_type: Option<&str>, nosniff: bool, head: &[u8]) -> String {
    let head = &head[..head.len().min(SNIFF_LENGTH)];
    let supplied = content_type.and_then(|v| parse_content_type(v).0);
    let Some(supplied) = supplied.filter(|m| !matches!(m.as_str(), "unknown/unknown" | "application/unknown" | "*/*")) else {
        return unknown(head, !nosniff).into();
    };
    if nosniff || supplied == "text/html" || is_xml(&supplied) {
        return supplied;
    }
    // Exactly the values old Apache versions sent for everything they did not know.
    if matches!(content_type.map(str::trim), Some("text/plain" | "text/plain; charset=ISO-8859-1" | "text/plain; charset=iso-8859-1" | "text/plain; charset=UTF-8")) {
        return text_or_binary(head).into();
    }
    let better = if supplied.starts_with("image/") {
        image(head)
    } else if supplied.starts_with("audio/") || supplied.starts_with("video/") || supplied == "application/ogg" {
        audio_video(head)
    } else {
        None
    };
    better.map_or(supplied, str::to_string)
}

/// Whether a navigation to a response saves it instead of showing it: the server says so
/// (`disposition` is its `Content-Disposition`), or nobody can show `mime` (from [`compute_mime`]).
/// A `204` or `205` is neither; the caller has dealt with those before.
pub fn is_download(disposition: Option<&str>, mime: &str, can_show: impl FnOnce(&str) -> bool) -> bool {
    disposition.is_some_and(|d| crate::parse_content_disposition(d).attachment) || !can_show(mime)
}

fn is_xml(m: &str) -> bool {
    m.ends_with("+xml") || matches!(m, "text/xml" | "application/xml")
}

fn is_binary(b: &[u8]) -> bool {
    b.iter().any(|b| matches!(b, 0..=8 | 0x0b | 0x0e..=0x1a | 0x1c..=0x1f))
}

fn text_or_binary(h: &[u8]) -> &'static str {
    let bom = h.starts_with(b"\xfe\xff") || h.starts_with(b"\xff\xfe") || h.starts_with(b"\xef\xbb\xbf");
    if bom || !is_binary(h) { "text/plain" } else { "application/octet-stream" }
}

fn unknown(h: &[u8], scriptable: bool) -> &'static str {
    if scriptable {
        let ws = h.iter().take_while(|c| matches!(c, b'\t' | b'\n' | 0x0c | b'\r' | b' ')).count();
        let t = &h[ws..];
        let tag = |name: &&[u8]| t.len() > name.len() && t[..name.len()].eq_ignore_ascii_case(name) && matches!(t[name.len()], b' ' | b'>');
        const TAGS: [&[u8]; 16] = [
            b"<!DOCTYPE HTML", b"<HTML", b"<HEAD", b"<SCRIPT", b"<IFRAME", b"<H1", b"<DIV", b"<FONT", b"<TABLE", b"<A", b"<STYLE", b"<TITLE", b"<B", b"<BODY",
            b"<BR", b"<P",
        ];
        if TAGS.iter().any(tag) || t.starts_with(b"<!--") {
            return "text/html";
        }
        if t.starts_with(b"<?xml") {
            return "text/xml";
        }
        if h.starts_with(b"%PDF-") {
            return "application/pdf";
        }
    }
    if h.starts_with(b"%!PS-Adobe-") {
        return "application/postscript";
    }
    if h.len() >= 4 && (h.starts_with(b"\xfe\xff") || h.starts_with(b"\xff\xfe") || h.starts_with(b"\xef\xbb\xbf")) {
        return "text/plain";
    }
    image(h).or_else(|| audio_video(h)).or_else(|| archive(h)).unwrap_or(if is_binary(h) { "application/octet-stream" } else { "text/plain" })
}

/// `RIFF`-like containers: four bytes, a length, the kind.
fn container(h: &[u8], outer: &[u8], kind: &[u8]) -> bool {
    h.starts_with(outer) && h.get(8..).is_some_and(|r| r.starts_with(kind))
}

fn image(h: &[u8]) -> Option<&'static str> {
    Some(match h {
        _ if h.starts_with(b"\0\0\x01\0") || h.starts_with(b"\0\0\x02\0") => "image/x-icon",
        _ if h.starts_with(b"BM") => "image/bmp",
        _ if h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a") => "image/gif",
        _ if container(h, b"RIFF", b"WEBPVP") => "image/webp",
        _ if h.starts_with(b"\x89PNG\r\n\x1a\n") => "image/png",
        _ if h.starts_with(b"\xff\xd8\xff") => "image/jpeg",
        _ if h.get(4..12).is_some_and(|b| b == b"ftypavif" || b == b"ftypavis") => "image/avif",
        _ => return None,
    })
}

fn audio_video(h: &[u8]) -> Option<&'static str> {
    Some(match h {
        _ if container(h, b"FORM", b"AIFF") => "audio/aiff",
        _ if h.starts_with(b"ID3") => "audio/mpeg",
        _ if h.starts_with(b"OggS\0") => "application/ogg",
        _ if h.starts_with(b"MThd\0\0\0\x06") => "audio/midi",
        _ if container(h, b"RIFF", b"AVI ") => "video/avi",
        _ if container(h, b"RIFF", b"WAVE") => "audio/wave",
        _ if is_mp4(h) => "video/mp4",
        _ if is_webm(h) => "video/webm",
        _ if is_mp3(h) => "audio/mpeg",
        _ => return None,
    })
}

fn archive(h: &[u8]) -> Option<&'static str> {
    Some(match h {
        _ if h.starts_with(b"\x1f\x8b\x08") => "application/x-gzip",
        _ if h.starts_with(b"PK\x03\x04") => "application/zip",
        _ if h.starts_with(b"Rar \x1a\x07\0") || h.starts_with(b"Rar!\x1a\x07") => "application/x-rar-compressed",
        _ => return None,
    })
}

/// An `ftyp` box with a brand that starts with `mp4`.
fn is_mp4(h: &[u8]) -> bool {
    if h.len() < 12 || &h[4..8] != b"ftyp" {
        return false;
    }
    let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
    if h.len() < size || size % 4 != 0 {
        return false;
    }
    // The major brand, then (after the version) the compatible ones.
    &h[8..11] == b"mp4" || (16..size).step_by(4).any(|i| h.get(i..i + 3) == Some(b"mp4"))
}

/// An EBML header whose DocType is `webm`.
fn is_webm(h: &[u8]) -> bool {
    if !h.starts_with(b"\x1a\x45\xdf\xa3") {
        return false;
    }
    for i in 4..h.len().min(38) {
        if h[i..].starts_with(b"\x42\x82") {
            // The length is a number of 1 to 8 bytes; its first byte tells how many.
            let width = h.get(i + 2).map_or(1, |b| b.leading_zeros() as usize + 1).min(8);
            let name = h.get(i + 2 + width..).unwrap_or(&[]);
            let zeros = name.iter().take_while(|b| **b == 0).count();
            return name[zeros..].starts_with(b"webm");
        }
    }
    false
}

/// Two MPEG audio frames in a row, for files without an ID3 tag.
fn is_mp3(h: &[u8]) -> bool {
    mp3_frame(h).is_some_and(|n| h.get(n..).is_some_and(|rest| mp3_frame(rest).is_some()))
}

/// Length of the layer III frame that begins here.
fn mp3_frame(h: &[u8]) -> Option<usize> {
    const V1: [usize; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const V2: [usize; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
    let [a, b, c, ..] = *h else { return None };
    if a != 0xff || b & 0xe0 != 0xe0 {
        return None;
    }
    let (version, layer) = (b >> 3 & 3, b >> 1 & 3);
    let hz = *[44_100usize, 48_000, 32_000].get((c >> 2 & 3) as usize)?;
    // Version: 3 is MPEG 1, 2 is MPEG 2, 0 is 2.5, 1 is reserved. Layer: 1 is III.
    if version == 1 || layer != 1 {
        return None;
    }
    let (rate, hz, scale) = match version {
        3 => (V1[(c >> 4) as usize], hz, 144),
        2 => (V2[(c >> 4) as usize], hz / 2, 72),
        _ => (V2[(c >> 4) as usize], hz / 4, 72),
    };
    (rate > 0).then(|| scale * rate * 1000 / hz + usize::from(c >> 1 & 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_types_are_guessed() {
        let mut mp3 = vec![0u8; 900];
        for at in [0, 417] {
            mp3[at..at + 3].copy_from_slice(&[0xff, 0xfb, 0x90]);
        }
        for (h, want) in [
            (&b"  \n<!doctype html>"[..], "text/html"),
            (b"<a>", "text/html"),
            (b"<a", "text/plain"),
            (b"<abbr>", "text/plain"),
            (b"<!--x", "text/html"),
            (b" <?xml version", "text/xml"),
            (b"%PDF-1.7", "application/pdf"),
            (b"%!PS-Adobe-3", "application/postscript"),
            (b"\xff\xfea\0b\0", "text/plain"),
            (b"\x89PNG\r\n\x1a\n\0", "image/png"),
            (b"RIFF\x01\x02\x03\x04WEBPVP8 ", "image/webp"),
            (b"\0\0\0\x14ftypavif", "image/avif"),
            (b"RIFF\x01\x02\x03\x04WAVEfmt", "audio/wave"),
            (b"\0\0\0\x18ftypisom\0\0\0\0isommp42....", "video/mp4"),
            (b"\0\0\0\x14ftypheic\0\0\0\0heic", "application/octet-stream"),
            (b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm", "video/webm"),
            (b"\x1a\x45\xdf\xa3\x9f\x42\x82\x88matroska", "application/octet-stream"),
            (&mp3, "audio/mpeg"),
            (&mp3[..417], "application/octet-stream"),
            (b"PK\x03\x04\x14", "application/zip"),
            (b"\x1f\x8b\x08\0", "application/x-gzip"),
            (b"hello", "text/plain"),
            (b"", "text/plain"),
            (b"a\0b", "application/octet-stream"),
        ] {
            assert_eq!(compute_mime(None, false, h), want, "{h:x?}");
            assert_eq!(compute_mime(Some("*/*"), false, h), want);
        }
        // `nosniff` never turns bytes into something that runs.
        assert_eq!(compute_mime(None, true, b"<script>"), "text/plain");
        assert_eq!(compute_mime(None, true, b"%PDF-1.7"), "text/plain");
    }

    #[test]
    fn supplied_types_are_believed_mostly() {
        let png = b"\x89PNG\r\n\x1a\n\0";
        for (ct, nosniff, h, want) in [
            ("text/html; charset=x", false, &png[..], "text/html"),
            ("image/svg+xml", false, png, "image/svg+xml"),
            ("text/plain", false, png, "application/octet-stream"),
            ("text/plain", true, png, "text/plain"),
            ("text/plain; charset=utf-8", false, png, "text/plain"),
            ("text/plain", false, b"<script>", "text/plain"),
            ("image/jpeg", false, png, "image/png"),
            ("image/jpeg", true, png, "image/jpeg"),
            ("image/avif", false, b"\0\0\0\x14ftypavif", "image/avif"),
            ("audio/x", false, b"ID3", "audio/mpeg"),
            ("application/octet-stream", false, b"<html>", "application/octet-stream"),
            ("application/json", false, b"<html>", "application/json"),
            ("garbage", false, b"<html>", "text/html"),
        ] {
            assert_eq!(compute_mime(Some(ct), nosniff, h), want, "{ct}");
        }
    }

    #[test]
    fn downloads() {
        let show = |m: &str| m == "text/html";
        assert!(!is_download(None, "text/html", show));
        assert!(!is_download(Some("inline; filename=a"), "text/html", show));
        assert!(is_download(Some("attachment"), "text/html", show));
        assert!(is_download(None, "application/zip", show));
    }
}
