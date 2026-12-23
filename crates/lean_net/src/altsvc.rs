//! `Alt-Svc` (RFC 7838), as far as HTTP/3 needs it: which UDP port of the same host speaks `h3`.
//!
//! Stricter than the standard allows. Only the origin's own host counts: another host would let any
//! page make the browser send QUIC handshakes wherever its server likes. And an origin on a
//! privileged port only gets an alternative on a privileged port, because on a shared machine
//! anybody can open the others.

/// Longest header value looked at.
const MAX_VALUE: usize = 4096;
/// `ma` when the header does not say (RFC 7838 section 3.1): a day.
const DEFAULT_MA: u64 = 86_400;

/// The port and lifetime in seconds of the first usable `h3` alternative for the origin
/// `host:port`. `None`: there is none (any more), forget what was known; that is also what
/// `clear` and `ma=0` mean.
pub(crate) fn h3_alternative(value: &str, host: &str, port: u16) -> Option<(u16, u64)> {
    if value.len() > MAX_VALUE {
        return None;
    }
    split(value, ',').into_iter().find_map(|entry| {
        let mut parts = split(entry, ';').into_iter();
        let (proto, authority) = parts.next()?.split_once('=')?;
        if proto.trim() != "h3" {
            return None;
        }
        let authority = unquote(authority);
        let (h, p) = authority.rsplit_once(':')?;
        let p: u16 = p.parse().ok().filter(|p| *p != 0)?;
        let brackets = |s: &str| s.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        if !(h.is_empty() || brackets(h) == brackets(host)) || (port < 1024 && p >= 1024) {
            return None;
        }
        let mut ma = DEFAULT_MA;
        for param in parts {
            if let Some((k, v)) = param.split_once('=') {
                if k.trim().eq_ignore_ascii_case("ma") {
                    ma = unquote(v).parse().ok()?;
                }
            }
        }
        (ma > 0).then_some((p, ma))
    })
}

/// Splits at `sep` outside quoted strings.
fn split(s: &str, sep: char) -> Vec<&str> {
    let (mut out, mut from, mut quoted, mut escaped) = (Vec::new(), 0, false, false);
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            c if c == sep && !quoted => {
                out.push(s[from..i].trim());
                from = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(s[from..].trim());
    out
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else { return s.to_string() };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_first_usable_h3_entry() {
        let f = |v: &str| h3_alternative(v, "example.com", 443);
        assert_eq!(f(r#"h3=":443"; ma=2592000,h3-29=":443"; ma=2592000"#), Some((443, 2_592_000)));
        assert_eq!(f(r#"h2="alt:443", h3=":444";persist=1"#), Some((444, 86_400)));
        assert_eq!(f(r#"h3="EXAMPLE.com:443"; ma="60""#), Some((443, 60)));
        assert_eq!(f(r#"h3="other.com:443", h3=":445""#), Some((445, 86_400)));
        assert_eq!(f(r#"foo="a,b;c\"d:1", h3=":443""#), Some((443, 86_400)));
        for none in ["clear", "", "h3", "h3=", "h3=443", r#"h3=":0""#, r#"h3=":99999""#, r#"h3=":443"; ma=0"#, r#"h3=":443"; ma=x"#, r#"h3=":8443""#, r#"h3-29=":443""#, "\"", ",,;;=="] {
            assert_eq!(f(none), None, "{none:?}");
        }
        assert_eq!(h3_alternative(r#"h3=":8443""#, "example.com", 8080), Some((8443, 86_400)));
        assert_eq!(h3_alternative(r#"h3="[::1]:8443""#, "[::1]", 8080), Some((8443, 86_400)));
        assert_eq!(f(&format!("h3=\":443\"; x={}", "a".repeat(MAX_VALUE))), None);
    }
}
