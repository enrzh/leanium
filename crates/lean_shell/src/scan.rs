//! Looks ahead in markup that the parser has not reached yet.
//!
//! While a script holds up the parser, or the parser waits for a script or
//! style sheet, more of the document arrives. [`Scan`] reads through it once,
//! as it comes, and picks out the tags that name other files. What it returns
//! is markup again, of those tags only: parsed as a small document of its own,
//! it goes through the same code as the elements of the page.
//!
//! It is a guess. Nothing it finds is used unless the parser finds it too, so
//! an odd piece of markup costs a request at worst.

/// A tag that is not complete after this many bytes is not waited for.
const LONGEST_TAG: usize = 64 << 10;

/// Reads markup in pieces.
#[derive(Default)]
pub(crate) struct Scan {
    /// The `<meta>` tags so far.
    pub metas: Vec<u8>,
    /// What was not understood without the bytes that follow.
    rest: Vec<u8>,
    /// Length of `rest` when it was last looked at.
    tried: usize,
    /// Inside of this element, whose content is no markup, or of a comment.
    inside: Option<&'static str>,
    /// Whether `<noscript>` has no markup in it.
    scripting: bool,
}

const COMMENT: &str = "--";

/// Elements whose content is text, or not part of the page.
const CLOSED: [&str; 10] =
    ["script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes", "template", "noscript"];
/// Tags that the page needs files for, or that change which.
const WANTED: [&str; 7] = ["link", "script", "base", "meta", "img", "picture", "source"];

fn find(haystack: &[u8], byte: u8) -> Option<usize> {
    haystack.iter().position(|b| *b == byte)
}

/// Where the end tag of `name`, or the end of a comment, begins.
fn find_end(bytes: &[u8], name: &str) -> Option<usize> {
    let mut at = 0;
    if name == COMMENT {
        while let Some(i) = find(&bytes[at..], b'-') {
            at += i;
            if bytes[at..].starts_with(b"-->") {
                return Some(at);
            }
            at += 1;
        }
        return None;
    }
    while let Some(i) = find(&bytes[at..], b'<') {
        at += i;
        let tag = bytes[at..].strip_prefix(b"</").and_then(|t| t.get(..=name.len()));
        if tag.is_some_and(|t| t[..name.len()].eq_ignore_ascii_case(name.as_bytes()) && !t[name.len()].is_ascii_alphanumeric()) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The length of the tag at the start of `bytes`, with its `>`.
fn tag_end(bytes: &[u8]) -> Option<usize> {
    let mut quote = None;
    let mut value = false;
    for (i, b) in bytes.iter().enumerate().skip(1) {
        match quote {
            Some(q) if *b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'>' => return Some(i + 1),
                // Quotes count only where a value begins.
                b'"' | b'\'' if value => quote = Some(*b),
                b if b.is_ascii_whitespace() => continue,
                _ => {}
            },
        }
        value = quote.is_none() && *b == b'=';
    }
    None
}

impl Scan {
    pub fn new(scripting: bool) -> Scan {
        Scan { scripting, ..Scan::default() }
    }

    /// Reads the next piece. Returns the tags that matter.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        // A tag that comes byte by byte is not looked at every time.
        if !self.rest.is_empty() {
            self.rest.extend_from_slice(bytes);
            if self.rest.len() < self.tried + self.tried / 4 {
                return out;
            }
            let all = std::mem::take(&mut self.rest);
            let done = self.read(&all, &mut out);
            self.rest = all[done..].to_vec();
        } else {
            let done = self.read(bytes, &mut out);
            self.rest = bytes[done..].to_vec();
        }
        self.tried = self.rest.len();
        if self.rest.len() > LONGEST_TAG {
            self.rest = Vec::new();
        }
        out
    }

    /// Reads as far as it can and returns how far that was.
    fn read(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> usize {
        let mut at = 0;
        loop {
            let left = &bytes[at..];
            if let Some(name) = self.inside {
                let Some(end) = find_end(left, name) else {
                    // The end may have begun.
                    return bytes.len() - left.len().min(name.len() + 2);
                };
                at += end + 1;
                self.inside = None;
                if name == "script" {
                    out.extend_from_slice(b"</script>");
                }
                continue;
            }
            let Some(start) = find(left, b'<') else { return bytes.len() };
            at += start;
            let left = &bytes[at..];
            if left.len() < 4 {
                return at;
            }
            if left.starts_with(b"<!--") {
                // `<!-->` is a whole comment.
                self.inside = Some(COMMENT);
                at += 2;
                continue;
            }
            let closing = left[1] == b'/';
            let name_at = 1 + usize::from(closing);
            if !left[name_at].is_ascii_alphabetic() {
                at += 1;
                continue;
            }
            let Some(end) = tag_end(&left[..left.len().min(LONGEST_TAG)]) else {
                if left.len() >= LONGEST_TAG {
                    // Skipped as a whole, so that no byte is read often.
                    at += LONGEST_TAG;
                    continue;
                }
                return at;
            };
            let (tag, name) = (&left[..end], &left[name_at..end]);
            let length = name.iter().position(|b| !b.is_ascii_alphanumeric()).unwrap_or(name.len());
            let is = |n: &&str| name[..length].eq_ignore_ascii_case(n.as_bytes());
            at += end;
            if closing {
                if is(&"picture") {
                    out.extend_from_slice(b"</picture>");
                }
                continue;
            }
            if is(&"meta") && self.metas.len() < LONGEST_TAG {
                self.metas.extend_from_slice(tag);
            }
            if WANTED.iter().any(|n| is(n)) {
                out.extend_from_slice(tag);
            }
            self.inside = CLOSED.iter().copied().find(|n| is(n)).filter(|n| self.scripting || *n != "noscript");
        }
    }
}

/// Finds out how much text the parser may be given at once: nothing behind the
/// end of a script, as that may write markup there, and no part of a `<style>`,
/// as the page could be shown before the rest arrives.
#[derive(Default)]
pub(crate) struct Cutter {
    /// Everything before this was looked at.
    at: usize,
    /// Inside of this element, whose tag begins there, or of a comment.
    inside: Option<(&'static str, usize)>,
    /// The end of the script that comes next, if it was found.
    script: Option<usize>,
}

impl Cutter {
    /// The text has lost `n` bytes in front.
    pub fn shift(&mut self, n: usize) {
        self.at = self.at.saturating_sub(n);
        self.script = self.script.and_then(|s| s.checked_sub(n)).filter(|s| *s > 0);
        if let Some((_, start)) = &mut self.inside {
            *start = start.saturating_sub(n);
        }
    }

    /// Where the `<style>` begins whose end is not here yet.
    pub fn style(&self) -> Option<usize> {
        self.inside.filter(|i| i.0 == "style").map(|i| i.1)
    }

    /// The end of the piece that begins at `from`. `None` if there is nothing
    /// that can be parsed yet.
    pub fn cut(&mut self, text: &[u8], from: usize, complete: bool) -> Option<usize> {
        self.script = self.script.filter(|s| *s > from);
        self.at = self.at.max(from);
        let end = self.script.or_else(|| self.look(text)).unwrap_or(match self.inside {
            _ if complete => text.len(),
            Some(("style", start)) if start >= from => start,
            // `-->` may have begun, or the end of a script.
            Some((COMMENT, _)) => {
                let dashes = text[from..].iter().rev().take(2).take_while(|b| **b == b'-').count();
                text.len() - dashes
            }
            _ => {
                let tail = text.len().saturating_sub(9).max(from);
                find(&text[tail..], b'<').map_or(text.len(), |i| tail + i)
            }
        });
        (end > from).then_some(end)
    }

    /// Looks for the end of the next script.
    fn look(&mut self, text: &[u8]) -> Option<usize> {
        while self.at < text.len() {
            let left = &text[self.at..];
            if let Some((name, _)) = self.inside {
                let Some(end) = find_end(left, name) else {
                    self.at = self.at.max(text.len().saturating_sub(name.len() + 2));
                    return None;
                };
                self.at += end;
                if name == "script" {
                    let Some(close) = find(&text[self.at..], b'>') else { return None };
                    self.at += close;
                    self.script = Some(self.at + 1);
                }
                self.at += 1;
                self.inside = None;
                if self.script.is_some() {
                    return self.script;
                }
                continue;
            }
            let Some(start) = find(left, b'<') else {
                self.at = text.len();
                return None;
            };
            self.at += start;
            let left = &text[self.at..];
            if left.starts_with(b"<!--") {
                self.inside = Some((COMMENT, self.at));
                self.at += 2;
                continue;
            }
            // Long enough for `<textarea` and what follows it.
            if left.len() < 10 {
                return None;
            }
            let opens = |name: &&str| {
                let name = name.as_bytes();
                left[1..=name.len()].eq_ignore_ascii_case(name) && !left[name.len() + 1].is_ascii_alphanumeric()
            };
            self.inside = ["script", "style", "title", "textarea"].into_iter().find(opens).map(|n| (n, self.at));
            self.at += 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "<!doctype html><!-- <link href=no> --><head><title><link href=no></title>
        <base href=/x/><LINK rel=stylesheet href='a>b.css'><style>p{} <link href=no></style>
        <script>'<img src=no>'</script><script src=\"s.js\" defer></SCRIPT ><meta name=x content=y>
        <body><p title=it's>1 < 2 <picture><source srcset=l><img src=i alt='<link href=no>'></picture>
        <noscript><img src=n></noscript><template><img src=no></template><textarea><img src=no></textarea><!--><img src=last>";

    fn all(size: usize, scripting: bool) -> String {
        let mut s = Scan::new(scripting);
        let mut out = Vec::new();
        for piece in PAGE.as_bytes().chunks(size) {
            out.extend(s.feed(piece));
        }
        out.extend(s.feed(&[b' '; 100]));
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn finds_what_the_parser_would() {
        let whole = all(usize::MAX, true);
        assert_eq!(
            whole,
            "<base href=/x/><LINK rel=stylesheet href='a>b.css'><script></script><script src=\"s.js\" defer></script>\
             <meta name=x content=y><picture><source srcset=l><img src=i alt='<link href=no>'></picture><img src=last>"
        );
        for size in [1, 2, 3, 7, 16, 100] {
            assert_eq!(all(size, true), whole, "{size}");
        }
        assert!(all(50, false).contains("src=n>"));
    }

    #[test]
    fn text_is_cut_behind_scripts_and_before_styles() {
        let page = "<p>a</p><script>'<style>'</script >b<style>p{}</style><!-- <script> --><title></script></title><i>c</i><SCRIPT src=x></SCRIPT>d<style>x";
        for size in [1, 5, 1000] {
            let (mut cutter, mut from, mut pieces) = (Cutter::default(), 0, Vec::new());
            let mut have = 0;
            while have < page.len() {
                have = (have + size).min(page.len());
                while let Some(end) = cutter.cut(&page.as_bytes()[..have], from, false) {
                    pieces.push(&page[from..end]);
                    from = end;
                }
            }
            assert_eq!(cutter.cut(page.as_bytes(), from, true), Some(page.len()));
            // Pieces end at the end of a script wherever there is one, and
            // never inside of a style sheet.
            let ends: Vec<usize> = pieces.iter().scan(0, |at, p| { *at += p.len(); Some(*at) }).collect();
            for (i, _) in page.match_indices("script >b").chain(page.match_indices("SCRIPT>d")) {
                assert!(ends.contains(&(i + page[i..].find('>').unwrap() + 1)), "{size} {pieces:?}");
            }
            assert!(pieces.iter().all(|p| !p.ends_with("<style>") && !p.ends_with("p{")), "{pieces:?}");
            assert_eq!(&page[from..], "<style>x");
        }
    }

    #[test]
    fn hostile_markup_takes_linear_time() {
        let t = std::time::Instant::now();
        for unit in ["<", "<a '", "<!--", "<a =\"", "</script", "<script>", "-", "<img src='"] {
            let mut s = Scan::new(true);
            let text = unit.repeat((1 << 20) / unit.len());
            for piece in text.as_bytes().chunks(500) {
                s.feed(piece);
            }
            assert!(s.rest.len() <= LONGEST_TAG);
        }
        assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
    }
}
