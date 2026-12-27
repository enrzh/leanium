//! Names and passwords that a server asks for (`Basic`, RFC 7617), where somebody here knows them:
//! an extension that the user has let do that. Without one the answer 401 is an answer like others.
//!
//! Only the server itself is answered. What a proxy asks for (407) never comes here.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;

use crate::client::Response;

/// How often a server is told a name and a password for one request.
pub(crate) const MAX_TRIES: u32 = 3;
/// The longest wait for them.
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(20);
/// Longest name, password or realm.
const MAX_TEXT: usize = 4096;

/// What is known of a request that may be answered so. One without this never is.
#[derive(Clone, Debug, PartialEq)]
pub struct LoginFor {
    /// The number of the request for those who look at requests.
    pub number: u64,
    /// The number of the page, zero if it is not known.
    pub page: u64,
    /// The address of the document that asks; empty for the page itself.
    pub by: String,
    /// What it is for.
    pub kind: &'static str,
}

/// A server wants a name and a password.
#[derive(Clone, Debug, PartialEq)]
pub struct Challenge {
    /// The request.
    pub request: LoginFor,
    /// Where it went.
    pub url: String,
    /// Its method.
    pub method: String,
    /// What the server calls the part of it that they are for.
    pub realm: String,
    /// How many the server has refused for this request.
    pub refused: u32,
}

/// Who knows names and passwords. It is asked by the thread of the request, and may take so long,
/// unless the last argument says that nobody waits any more.
#[derive(Clone)]
#[allow(clippy::type_complexity)]
pub struct OwnLogins(pub Arc<dyn Fn(&Challenge, Duration, &dyn Fn() -> bool) -> Option<(String, String)> + Send + Sync>);

/// The realm if one of the ways that the server offers is `Basic`.
pub(crate) fn basic_realm(response: &Response) -> Option<String> {
    let mut all = response.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("www-authenticate"));
    all.find_map(|(_, v)| realm_in(v))
}

/// A header has a list of ways, each with a list of its own; both have commas between them.
fn realm_in(value: &str) -> Option<String> {
    let mut basic = None;
    for item in items(value) {
        let item = item.trim();
        let (word, rest) = item.split_at(item.find([' ', '\t', '=']).unwrap_or(item.len()));
        let rest = rest.trim_start();
        let mut part = item;
        if !word.is_empty() && !rest.starts_with('=') {
            // A new way begins, perhaps with its first part.
            if basic.is_some() {
                return basic;
            }
            if !word.eq_ignore_ascii_case("basic") {
                part = "";
            } else {
                basic = Some(String::new());
                part = rest;
            }
        }
        let Some((name, value)) = part.split_once('=') else { continue };
        if let (Some(realm), true) = (&mut basic, name.trim().eq_ignore_ascii_case("realm")) {
            *realm = unquoted(value.trim()).chars().filter(|c| !c.is_control()).take(MAX_TEXT).collect();
        }
    }
    basic
}

/// What is between commas that are in no quotes.
fn items(value: &str) -> Vec<&str> {
    let (mut all, mut from, mut quoted, mut escaped) = (Vec::new(), 0, false, false);
    for (at, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                all.push(&value[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    all.push(&value[from..]);
    all
}

fn unquoted(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"') else { return value.to_owned() };
    let (mut out, mut escaped) = (String::new(), false);
    for c in inner.chars() {
        match c {
            _ if escaped => {
                out.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => break,
            _ => out.push(c),
        }
    }
    out
}

/// The value of `Authorization`. `None` if there is none for these two.
pub(crate) fn authorization((name, password): &(String, String)) -> Option<String> {
    let is_text = |t: &str| t.len() <= MAX_TEXT && !t.chars().any(char::is_control);
    if name.contains(':') || !is_text(name) || !is_text(password) {
        return None;
    }
    Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{name}:{password}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_is_found_among_others() {
        for (header, realm) in [
            (r#"Basic realm="a""#, Some("a")),
            (r#"basic Realm = "a, \"b\"" , charset="UTF-8""#, Some(r#"a, "b""#)),
            (r#"Digest realm="d", nonce="x, Basic realm=no", Basic charset="UTF-8", realm=b"#, Some("b")),
            (r#"Negotiate, Basic realm="b", Digest realm="d""#, Some("b")),
            ("Basic", Some("")),
            ("Negotiate", None),
            (r#"Digest realm="Basic""#, None),
            (r#"Digest qop="auth", basic="1""#, None),
            ("", None),
            (",,=\"", None),
        ] {
            assert_eq!(realm_in(header).as_deref(), realm, "{header}");
        }
    }

    #[test]
    fn a_name_goes_with_a_password() {
        let of = |n: &str, p: &str| authorization(&(n.into(), p.into()));
        assert_eq!(of("Aladdin", "open sesame").as_deref(), Some("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="));
        assert!(of("a:b", "c").is_none() && of("a", "c\r\nX: y").is_none() && of("a", "b:c").is_some());
    }
}
