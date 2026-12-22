//! `data:` URL decoding (RFC 2397 as profiled by the Fetch standard).

use base64::{engine::general_purpose::GeneralPurpose, engine::GeneralPurposeConfig, Engine};
use base64::alphabet::STANDARD;
use base64::engine::DecodePaddingMode;
use percent_encoding::percent_decode;

/// A decoded `data:` URL.
#[derive(Debug, PartialEq, Eq)]
pub struct DataUrl {
    /// MIME essence, lower case (default `text/plain`).
    pub mime: String,
    /// Charset parameter if present (default `us-ascii` for `text/plain`).
    pub charset: Option<String>,
    /// Decoded payload.
    pub body: Vec<u8>,
}

/// Decode a `data:` URL given as a full string. Returns `None` if malformed.
/// `max_bytes` bounds the decoded size (checked before decoding where possible).
pub fn decode_data_url(url: &str, max_bytes: usize) -> Result<Option<DataUrl>, usize> {
    let rest = match url.get(..5) {
        Some(p) if p.eq_ignore_ascii_case("data:") => &url[5..],
        _ => return Ok(None),
    };
    let rest = rest.split('#').next().unwrap_or("");
    let Some((meta, payload)) = rest.split_once(',') else {
        return Ok(None);
    };
    let meta = meta.trim();
    let (meta, is_b64) = {
        let lower = meta.to_ascii_lowercase();
        match lower.strip_suffix(";base64") {
            Some(_) => (&meta[..meta.len() - 7], true),
            None => (meta, false),
        }
    };
    let raw: Vec<u8> = percent_decode(payload.as_bytes()).collect();
    let body = if is_b64 {
        let cleaned: Vec<u8> = raw.into_iter().filter(|b| !b.is_ascii_whitespace()).collect();
        if cleaned.len() / 4 * 3 > max_bytes.saturating_add(3) {
            return Err(max_bytes);
        }
        let engine = GeneralPurpose::new(
            &STANDARD,
            GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
        );
        match engine.decode(&cleaned) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        }
    } else {
        raw
    };
    if body.len() > max_bytes {
        return Err(max_bytes);
    }
    let (mime, charset) = crate::mime::parse_content_type(meta);
    let (mime, charset) = match mime {
        Some(m) => (m, charset),
        None => {
            let cs = if meta.is_empty() || meta.starts_with(';') {
                charset.or(Some("us-ascii".to_string()))
            } else {
                Some("us-ascii".to_string())
            };
            ("text/plain".to_string(), cs)
        }
    };
    Ok(Some(DataUrl { mime, charset, body }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(u: &str) -> DataUrl {
        decode_data_url(u, 1 << 20).unwrap().unwrap()
    }

    #[test]
    fn plain_and_percent() {
        let x = d("data:,Hello%2C%20World!");
        assert_eq!(x.body, b"Hello, World!");
        assert_eq!(x.mime, "text/plain");
        assert_eq!(x.charset.as_deref(), Some("us-ascii"));
    }

    #[test]
    fn base64_with_type_and_charset() {
        let x = d("data:text/html;charset=utf-8;base64,PGI+aGk8L2I+");
        assert_eq!(x.body, b"<b>hi</b>");
        assert_eq!(x.mime, "text/html");
        assert_eq!(x.charset.as_deref(), Some("utf-8"));
    }

    #[test]
    fn base64_unpadded_and_whitespace_and_fragment() {
        let x = d("data:text/plain;base64,aGl0 aGVy%20ZQ#frag");
        assert_eq!(x.body, b"hithere");
    }

    #[test]
    fn malformed() {
        assert_eq!(decode_data_url("data:text/plain", 100), Ok(None));
        assert_eq!(decode_data_url("data:;base64,@@@@", 100), Ok(None));
        assert_eq!(decode_data_url("http://x", 100), Ok(None));
    }

    #[test]
    fn size_limit() {
        assert_eq!(decode_data_url("data:,0123456789", 5), Err(5));
        assert_eq!(decode_data_url("data:;base64,MDEyMzQ1Njc4OQ==", 5), Err(5));
    }

    #[test]
    fn unicode_payload_no_panic() {
        let x = d("data:,héllo");
        assert_eq!(x.body, "héllo".as_bytes());
    }
}
