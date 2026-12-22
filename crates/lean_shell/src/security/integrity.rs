//! Subresource Integrity, and the hashes content security policies share with it.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ring::digest;

/// A hash as written in `integrity` or a `'sha256-…'` source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hash {
    /// 256, 384 or 512; larger is stronger.
    bits: u16,
    /// Base64 with the standard alphabet and without padding.
    value: String,
}

impl Hash {
    /// Parses `sha256-…`, `sha384-…` or `sha512-…`; also takes the URL-safe alphabet.
    pub fn parse(text: &str) -> Option<Hash> {
        let (name, value) = text.split_once('-')?;
        let bits = match name.to_ascii_lowercase().as_str() {
            "sha256" => 256,
            "sha384" => 384,
            "sha512" => 512,
            _ => return None,
        };
        let value = value.trim_end_matches('=');
        let valid = |b: u8| b.is_ascii_alphanumeric() || b"+/-_".contains(&b);
        (!value.is_empty() && value.bytes().all(valid)).then(|| Hash {
            bits,
            value: value.replace('-', "+").replace('_', "/"),
        })
    }

    pub fn matches(&self, bytes: &[u8]) -> bool {
        let algorithm = match self.bits {
            256 => &digest::SHA256,
            384 => &digest::SHA384,
            _ => &digest::SHA512,
        };
        let actual = STANDARD.encode(digest::digest(algorithm, bytes));
        actual.trim_end_matches('=') == self.value
    }
}

/// The hashes of an `integrity` attribute, without those that cannot be understood.
pub(crate) fn parse_integrity(attribute: &str) -> Vec<Hash> {
    attribute
        .split_ascii_whitespace()
        .filter_map(|token| Hash::parse(token.split('?').next().unwrap_or(token)))
        .collect()
}

/// Whether the content is what `integrity` says: one of the hashes of the strongest algorithm
/// named must match. Without a usable hash everything matches.
pub fn integrity_matches(attribute: &str, bytes: &[u8]) -> bool {
    let hashes = parse_integrity(attribute);
    let Some(strongest) = hashes.iter().map(|h| h.bits).max() else {
        return true;
    };
    hashes.iter().any(|h| h.bits == strongest && h.matches(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FIPS 180-2 test vectors for "abc", in base64.
    const S256: &str = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
    const S384: &str = "sha384-ywB1P0WjXou1oD1pmsZQBycsMqsO3tFjGotgWkP/W+2AhgcroefMI1i67KE0yCWn";
    const S512: &str =
        "sha512-3a81oZNherrMQXNJriBBMRLm+k6JqX6iCp7u5ktV05ohkpkqJ0/BqDa6PCOj/uu9RU1EI2Q86A4qmslPpUyknw==";

    #[test]
    fn matching() {
        let wrong256 = S256.replace("ung", "xxx");
        let cases = [
            (S256.to_owned(), true),
            (S384.to_owned(), true),
            (S512.to_owned(), true),
            (format!("{S256}?opt=1"), true),
            (S256.trim_end_matches('=').to_owned(), true),
            (S384.replace('/', "_").replace('+', "-"), true),
            (S256.replace("sha256", "SHA256"), true),
            (wrong256.clone(), false),
            (format!("{wrong256} {S256}"), true),
            // Only the strongest algorithm counts.
            (format!("{wrong256} {S384}"), true),
            (format!("{S256} {}", S384.replace("ywB", "xxx")), false),
            // Nothing usable: no check.
            (String::new(), true),
            ("md5-abc sha1-xyz garbage sha256- sha256-***".to_owned(), true),
        ];
        for (attribute, want) in cases {
            assert_eq!(integrity_matches(&attribute, b"abc"), want, "{attribute}");
        }
    }
}
