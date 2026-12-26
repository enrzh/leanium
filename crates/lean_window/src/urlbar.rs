//! The address bar: what typed text means. The editor is the one of text
//! fields in pages.

use lean_style::Url;

pub use lean_shell::session::{resolve_link, Motion, TextEdit as LineEdit};

/// An address as the parser writes it: its host is punycode, so that no letter
/// looks like another one. What is no URL stays as it is.
pub(crate) fn written(address: String) -> String {
    Url::parse(&address).map_or(address, Into::into)
}

/// Percent-encodes a query value.
pub(crate) fn encode_query(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The address of a search for any text, see [`interpret`].
pub(crate) fn search_for(text: &str, search_url: &str) -> String {
    search_url.replace("%s", &encode_query(text.trim()))
}

/// Turns address bar input into a URL: a URL as it is, an absolute path as a
/// `file:` URL, something that looks like a host with `https://` in front
/// (`http://` for this computer), and anything else as a search. In
/// `search_url`, `%s` stands for the search term.
pub fn interpret(input: &str, search_url: &str) -> Option<String> {
    typed(input, search_url).map(|(url, _)| url)
}

/// The same, and whether `https` in front is only a guess: the user has typed a host alone.
pub(crate) fn typed(input: &str, search_url: &str) -> Option<(String, bool)> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let search = || Some((search_for(input, search_url), false));
    let lower = input.to_ascii_lowercase();
    if ["http://", "https://", "file:", "data:", "about:"]
        .iter()
        .any(|s| lower.starts_with(s))
    {
        return match Url::parse(input) {
            Ok(url) => Some((url.into(), false)),
            Err(_) => search(),
        };
    }
    if input.starts_with('/') {
        return Url::from_file_path(input).ok().map(|url| (url.into(), false));
    }
    if input.contains(char::is_whitespace) {
        return search();
    }
    let host = lower.split(['/', '?', '#']).next().unwrap_or("");
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (n, true),
        Some(_) if !host.starts_with('[') => return search(),
        _ => (host, false),
    };
    let local = name == "localhost"
        || name.ends_with(".localhost")
        || name.starts_with("127.")
        || name == "[::1]";
    let dotted = name.contains('.') && !name.starts_with('.') && !name.ends_with("..");
    // A dotted name whose last part is a number is a version, unless it is an address.
    let last = name.trim_end_matches('.').rsplit('.').next().unwrap_or("");
    let numeric = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
    let address = name.parse::<std::net::Ipv4Addr>().is_ok();
    if local || port || (dotted && (!numeric || address)) {
        let scheme = if local { "http" } else { "https" };
        if let Ok(url) = Url::parse(&format!("{scheme}://{input}")) {
            return Some((url.into(), !local));
        }
    }
    search()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = "https://search.test/?q=%s";

    #[test]
    fn typing_and_deleting() {
        let mut e = LineEdit::default();
        e.insert("grüße");
        e.move_caret(Motion::Left, false);
        e.delete(Motion::Left);
        assert_eq!(e.text(), "grüe");
        e.move_caret(Motion::Left, false);
        e.delete(Motion::Right);
        assert_eq!(e.text(), "gre");
        e.insert("a\nb");
        assert_eq!(e.text(), "grabe");
        assert_eq!(e.caret(), 4);
        e.delete(Motion::Start);
        assert_eq!(e.text(), "e");
    }

    #[test]
    fn selection() {
        let mut e = LineEdit::default();
        e.set("https://example.com/a-page");
        e.move_caret(Motion::WordLeft, true);
        assert_eq!(e.selected(), "page");
        e.insert("b");
        assert_eq!(e.text(), "https://example.com/a-b");
        e.select_all();
        e.move_caret(Motion::Left, false);
        assert_eq!((e.caret(), e.selection()), (0, 0..0));
        e.move_caret(Motion::WordRight, false);
        assert_eq!(e.caret(), 5);
        e.select_all();
        e.insert("x");
        assert_eq!(e.text(), "x");
        e.set("é");
        e.place(1, false);
        assert_eq!(e.caret(), 0);
    }

    #[test]
    fn input_becomes_a_url_or_a_search() {
        let is = |input: &str, want: &str| {
            assert_eq!(interpret(input, SEARCH).as_deref(), Some(want), "{input}")
        };
        is("https://a.test/x?y#z", "https://a.test/x?y#z");
        is(" example.com ", "https://example.com/");
        is(
            "example.com/a b",
            "https://search.test/?q=example.com%2Fa+b",
        );
        is("localhost:8080/x", "http://localhost:8080/x");
        is("127.0.0.1", "http://127.0.0.1/");
        is("192.168.1.4", "https://192.168.1.4/");
        is("nas:5000", "https://nas:5000/");
        is("/tmp/a.html", "file:///tmp/a.html");
        is("about:blank", "about:blank");
        is("rust", "https://search.test/?q=rust");
        is("rust 1.80", "https://search.test/?q=rust+1.80");
        is("1.80", "https://search.test/?q=1.80");
        is("c++ & käse", "https://search.test/?q=c%2B%2B+%26+k%C3%A4se");
        is(
            "javascript:alert(1)",
            "https://search.test/?q=javascript%3Aalert%281%29",
        );
        is("site:x.org", "https://search.test/?q=site%3Ax.org");
        assert_eq!(interpret("  ", SEARCH), None);
    }

    #[test]
    fn https_is_a_guess_only_where_nobody_has_typed_it() {
        for (input, guessed) in [("nas:5000", true), ("a.test/x", true), ("https://a.test/", false), ("localhost", false), ("rust", false), ("/tmp/a", false)] {
            assert_eq!(typed(input, SEARCH).unwrap().1, guessed, "{input}");
        }
    }

    #[test]
    fn a_host_is_shown_in_punycode() {
        // The first letter is Cyrillic.
        for input in ["\u{430}pple.com", "https://\u{430}pple.com/", "%D0%B0pple.com"] {
            assert_eq!(interpret(input, SEARCH).as_deref(), Some("https://xn--pple-43d.com/"), "{input}");
        }
    }

    #[test]
    fn a_host_in_ascii_stays_what_it_is() {
        // The second one would be "www" to somebody who decodes it.
        for host in ["xn--a.com", "xn--8i7caa.com"] {
            let url = format!("https://{host}/");
            assert_eq!(interpret(&host.to_uppercase(), SEARCH).as_deref(), Some(&*url), "{host}");
            assert_eq!(written(url.clone()), url);
        }
    }

    #[test]
    fn what_is_handed_in_is_written_as_the_parser_does() {
        let is = |input: &str, want: &str| assert_eq!(written(input.into()), want, "{input}");
        is("https://\u{430}pple.com/x", "https://xn--pple-43d.com/x");
        is("about:newtab", "about:newtab");
        is("no address", "no address");
    }

    #[test]
    fn links() {
        let web = Url::parse("https://a.test/dir/page").unwrap();
        assert_eq!(
            resolve_link(&web, &web, "../x#y").unwrap().as_str(),
            "https://a.test/x#y"
        );
        for bad in [
            "javascript:alert(1)",
            "mailto:a@b",
            "file:///etc/passwd",
            "data:text/html,x",
        ] {
            assert!(resolve_link(&web, &web, bad).is_none(), "{bad}");
        }
        let file = Url::parse("file:///tmp/a.html").unwrap();
        assert!(resolve_link(&file, &file, "b.html").is_some());
        assert!(
            resolve_link(&web, &file, "b.html").is_none(),
            "base href=file:"
        );
        let data = Url::parse("data:text/html,x").unwrap();
        assert!(resolve_link(&data, &data, "#top").is_some());
    }
}
