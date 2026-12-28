//! Text of downloaded scripts and style sheets.

use encoding_rs::{Encoding, UTF_8};

/// Keep the response allocation for ordinary UTF-8. Leave BOM handling,
/// legacy encodings and replacement of malformed sequences to the decoder.
pub(crate) fn decode(body: Vec<u8>, charset: Option<&str>) -> String {
    let encoding = charset
        .and_then(|label| Encoding::for_label(label.as_bytes()))
        .unwrap_or(UTF_8);
    let body = if encoding == UTF_8 && Encoding::for_bom(&body).is_none() {
        match String::from_utf8(body) {
            Ok(text) => return text,
            Err(error) => error.into_bytes(),
        }
    } else {
        body
    };
    encoding.decode(&body).0.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_keeps_the_response_buffer() {
        let body = "const name = '東京';".as_bytes().to_vec();
        let start = body.as_ptr();
        let text = decode(body, None);
        assert_eq!(text.as_ptr(), start);
        assert_eq!(text, "const name = '東京';");
    }

    #[test]
    fn labels_marks_and_errors_match_the_decoder() {
        for bytes in [
            &b"\xef\xbb\xbf\xef\xbb\xbfabc"[..],
            b"\xff\xfea\0",
            b"\xfe\xff\0b",
            b"a\xe9",
            b"\xf0\x90",
        ] {
            for label in ["utf-8", "windows-1252", "unknown"] {
                let encoding = Encoding::for_label(label.as_bytes()).unwrap_or(UTF_8);
                assert_eq!(
                    decode(bytes.to_vec(), Some(label)),
                    encoding.decode(bytes).0
                );
            }
        }
    }
}
