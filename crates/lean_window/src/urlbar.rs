//! The address bar: a one-line text editor, and what typed text means.

use lean_style::Url;

/// A line of text with a caret and a selection. Offsets are byte offsets on
/// character boundaries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineEdit {
    text: String,
    caret: usize,
    anchor: usize,
}

/// A caret movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// One character left.
    Left,
    /// One character right.
    Right,
    /// To the start of the word on the left.
    WordLeft,
    /// To the end of the word on the right.
    WordRight,
    /// To the start of the line.
    Start,
    /// To the end of the line.
    End,
}

impl LineEdit {
    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Caret position.
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// The selected range, start before end; empty if nothing is selected.
    pub fn selection(&self) -> std::ops::Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    /// Replaces everything and puts the caret at the end.
    pub fn set(&mut self, text: &str) {
        self.text = text.chars().filter(|c| !c.is_control()).collect();
        self.caret = self.text.len();
        self.anchor = self.caret;
    }

    /// Selects all text.
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// The selected text.
    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Types or pastes text over the selection. Control characters (line
    /// breaks in pasted text) are left out.
    pub fn insert(&mut self, text: &str) {
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        let sel = self.selection();
        self.text.replace_range(sel.clone(), &clean);
        self.caret = sel.start + clean.len();
        self.anchor = self.caret;
    }

    /// Where a motion leads from the caret.
    fn target(&self, motion: Motion) -> usize {
        let (before, after) = self.text.split_at(self.caret);
        let word = |c: char| c.is_alphanumeric();
        match motion {
            Motion::Left => before.char_indices().next_back().map_or(0, |(i, _)| i),
            Motion::Right => self.caret + after.chars().next().map_or(0, char::len_utf8),
            Motion::Start => 0,
            Motion::End => self.text.len(),
            Motion::WordLeft => {
                let end = before.trim_end_matches(|c| !word(c));
                end.trim_end_matches(word).len()
            }
            Motion::WordRight => {
                let rest = after.trim_start_matches(|c| !word(c));
                self.text.len() - rest.trim_start_matches(word).len()
            }
        }
    }

    /// Moves the caret; `extend` keeps the other end of the selection.
    pub fn move_caret(&mut self, motion: Motion, extend: bool) {
        let sel = self.selection();
        self.caret = match motion {
            // Without shift, an arrow first collapses the selection.
            Motion::Left if !extend && !sel.is_empty() => sel.start,
            Motion::Right if !extend && !sel.is_empty() => sel.end,
            _ => self.target(motion),
        };
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Deletes the selection, or else what `motion` moves over.
    pub fn delete(&mut self, motion: Motion) {
        if self.selection().is_empty() {
            self.caret = self.target(motion);
        }
        self.insert("");
    }

    /// Puts the caret at an offset (rounded down to a character boundary).
    pub fn place(&mut self, offset: usize, extend: bool) {
        let mut at = offset.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        self.caret = at;
        if !extend {
            self.anchor = at;
        }
    }
}

/// Percent-encodes a query value.
fn encode_query(text: &str) -> String {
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

/// Turns address bar input into a URL: a URL as it is, an absolute path as a
/// `file:` URL, something that looks like a host with `https://` in front
/// (`http://` for this computer), and anything else as a search. In
/// `search_url`, `%s` stands for the search term.
pub fn interpret(input: &str, search_url: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let search = || Some(search_url.replace("%s", &encode_query(input)));
    let lower = input.to_ascii_lowercase();
    if ["http://", "https://", "file:", "data:", "about:"]
        .iter()
        .any(|s| lower.starts_with(s))
    {
        return match Url::parse(input) {
            Ok(url) => Some(url.into()),
            Err(_) => search(),
        };
    }
    if input.starts_with('/') {
        return Url::from_file_path(input).ok().map(Into::into);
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
            return Some(url.into());
        }
    }
    search()
}

/// Where a link on the page at `page` leads; `base` is what relative links
/// refer to, which `<base href>` can set to anything. `None` if it must not be
/// followed: other schemes (`javascript:`, `mailto:`), web pages linking to
/// local files, and `data:` documents.
pub fn resolve_link(page: &Url, base: &Url, href: &str) -> Option<Url> {
    let href = href.trim();
    // Fragments of a `data:` document cannot be joined to other bases.
    let base = if page.scheme() == "data" && href.starts_with('#') {
        page
    } else {
        base
    };
    let url = base.join(href).ok()?;
    match url.scheme() {
        "http" | "https" => Some(url),
        "file" => (page.scheme() == "file").then_some(url),
        "data" => (page.scheme() == "data" && href.starts_with('#')).then_some(url),
        _ => None,
    }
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
