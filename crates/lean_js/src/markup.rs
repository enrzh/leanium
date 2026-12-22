//! Estimates what parsing a piece of markup costs before it is parsed. The
//! HTML parser cannot be interrupted, and some markup makes it do much more
//! than its size suggests: formatting elements that are left open are made
//! again in every following block, and the depth of open elements is walked
//! for every tag.
//!
//! The estimate errs on the high side where the text is ambiguous. Ordinary
//! markup, even sloppy one, is far from the limits.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

/// Markup up to this size cannot do harm.
const SMALL: usize = 8 << 10;

/// Open elements passed on the way, about the seconds the parser needs times
/// 10^9.
const MAX_STEPS: usize = 2_000_000_000;

/// Elements that leave implied end tags to the parser: a new one closes the
/// one before.
const IMPLIED: [&[u8]; 9] = [b"li", b"p", b"td", b"th", b"tr", b"option", b"dt", b"dd", b"a"];

const FORMATTING: [&[u8]; 14] = [
    b"a", b"b", b"big", b"code", b"em", b"font", b"i", b"nobr", b"s", b"small", b"strike", b"strong", b"tt", b"u",
];

/// End tags inside these do not close what is outside.
const BARRIER: [&[u8]; 13] = [
    b"applet", b"caption", b"html", b"table", b"td", b"th", b"marquee", b"object", b"template", b"select", b"svg",
    b"math", b"foreignobject",
];

const VOID: [&[u8]; 14] = [
    b"area", b"base", b"br", b"col", b"embed", b"hr", b"img", b"input", b"link", b"meta", b"param", b"source",
    b"track", b"wbr",
];

/// Elements whose content may be plain text, so that tags in it may not count.
const RAW: [&[u8]; 9] = [
    b"script", b"style", b"textarea", b"title", b"xmp", b"iframe", b"noembed", b"noframes", b"noscript",
];

struct Open<'a> {
    name: &'a [u8],
    /// Identifies a formatting element with its attributes.
    formatting: Option<u64>,
}

/// The open elements, as far as one can tell.
#[derive(Default)]
struct Stack<'a> {
    elements: Vec<Open<'a>>,
    /// How many of each name there are.
    names: HashMap<Vec<u8>, usize>,
    /// Formatting elements closed by something else than their end tag. The
    /// parser keeps at most three that are alike.
    leaked: HashMap<u64, usize>,
    leaked_count: usize,
}

impl<'a> Stack<'a> {
    fn push(&mut self, element: Open<'a>) {
        *self.names.entry(element.name.to_ascii_lowercase()).or_insert(0) += 1;
        self.elements.push(element);
    }

    /// Closes the innermost element of a name and what is in it, if all of
    /// that is `passable`. Returns how many elements it looked at.
    fn close(&mut self, name: &[u8], passable: impl Fn(&[u8]) -> bool) -> usize {
        if self.names.get(&name.to_ascii_lowercase()).is_none_or(|&n| n == 0) {
            return 0;
        }
        let mut above = 0;
        for o in self.elements.iter().rev() {
            if o.name.eq_ignore_ascii_case(name) {
                break;
            }
            above += 1;
            if !passable(o.name) {
                return above;
            }
        }
        let keep = self.elements.len().saturating_sub(above + 1);
        for (i, o) in self.elements.drain(keep..).enumerate() {
            if let Some(n) = self.names.get_mut(&o.name.to_ascii_lowercase()) {
                *n -= 1;
            }
            if let Some(key) = o.formatting.filter(|_| i > 0) {
                let count = self.leaked.entry(key).or_insert(0);
                if *count < 3 {
                    *count += 1;
                    self.leaked_count += 1;
                }
            }
        }
        above
    }
}

fn is(list: &[&[u8]], name: &[u8]) -> bool {
    list.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Finds text from places further and further on, reading none of it twice.
struct Finder<'a> {
    what: &'a [u8],
    found: Option<usize>,
}

impl<'a> Finder<'a> {
    fn new(what: &'a [u8]) -> Self {
        Finder { what, found: None }
    }

    fn next(&mut self, text: &[u8], from: usize) -> usize {
        match self.found {
            Some(at) if at >= from => at,
            _ => *self.found.insert(find(text, from, self.what)),
        }
    }
}

/// Where `what` occurs from `from` on, or the end.
fn find(text: &[u8], from: usize, what: &[u8]) -> usize {
    let rest = text.get(from..).unwrap_or(&[]);
    let first = what[0];
    let mut at = 0;
    while let Some(i) = rest[at..].iter().position(|&b| b == first) {
        if rest[at + i..].starts_with(what) {
            return from + at + i;
        }
        at += i + 1;
    }
    text.len()
}

/// About how many nodes the parser makes of `html`; `None` if it would take
/// too long or make more than `most`.
pub(crate) fn estimate(html: &str, most: usize) -> Option<usize> {
    let text = html.as_bytes();
    if text.len() <= SMALL {
        // Every tag takes at least three bytes and comes with one text.
        let tags = if text.len() < 256 {
            text.len() / 4
        } else {
            text.iter().filter(|&&b| b == b'<').count()
        };
        return Some(tags * 2 + 1).filter(|&n| n <= most);
    }
    let hasher = RandomState::new();
    let mut open = Stack::default();
    let (mut nodes, mut steps) = (1usize, 0usize);
    // Up to here, end tags may be just text.
    let mut doubtful = 0;
    let (mut comment, mut bang) = (Finder::new(b"-->"), Finder::new(b"--!>"));
    let mut tag_end = Finder::new(b">");
    let mut quotes = [(b'"', Finder::new(b"\"")), (b'\'', Finder::new(b"'"))];
    let mut raw = RAW.map(|name| (name, 0));
    let mut at = 0;
    loop {
        at = find(text, at, b"<");
        let Some(&next) = text.get(at + 1) else { break };
        nodes = nodes.saturating_add(2 + open.leaked_count);
        steps = steps.saturating_add(open.elements.len());
        if nodes > most || steps > MAX_STEPS {
            return None;
        }
        if text[at..].starts_with(b"<!--") {
            let end = comment.next(text, at + 2).min(bang.next(text, at + 2));
            // Whether this is a comment depends on where it is, so tags in it
            // count; only end tags are not relied on.
            doubtful = doubtful.max(end);
            at += 4;
            continue;
        }
        let closing = next == b'/';
        let start = at + 1 + usize::from(closing);
        let length = text[start..]
            .iter()
            .position(|b| matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>' | b'<'))
            .unwrap_or(text.len() - start);
        let name = &text[start..start + length];
        if !name.first().is_some_and(u8::is_ascii_alphabetic) {
            at += 1;
            continue;
        }
        if closing {
            if at >= doubtful {
                let walked = open.close(name, |o| !is(&BARRIER, o));
                steps = steps.saturating_add(walked);
            }
            at = start + length;
            continue;
        }
        let mut end = tag_end.next(text, start);
        let attributes = &text[start + length..end];
        if let Some(other) = attributes.iter().position(|&b| b == b'<') {
            // Looks like a tag in a tag.
            doubtful = doubtful.max(end);
            end = start + length + other;
        }
        let attributes = &text[start + length..end];
        for (quote, finder) in &mut quotes {
            // A `>` in quotes is not the end of the tag.
            if attributes.iter().filter(|&b| b == quote).count() % 2 == 1 {
                doubtful = doubtful.max(finder.next(text, end));
            }
        }
        if let Some((name, until)) = raw.iter_mut().find(|r| r.0.eq_ignore_ascii_case(name)) {
            if *until < end {
                let closes = |w: &[u8]| {
                    w.starts_with(b"</") && w.get(2..2 + name.len()).is_some_and(|n| n.eq_ignore_ascii_case(name))
                };
                *until = (end..text.len()).find(|&i| closes(&text[i..])).unwrap_or(text.len());
            }
            doubtful = doubtful.max(*until);
        }
        if !is(&VOID, name) {
            if is(&IMPLIED, name) {
                open.close(name, |o| is(&IMPLIED, o));
            }
            // A new link ends the one before, whatever it looks like.
            let single = is(&[b"a", b"nobr"], name);
            let like = if single { name } else { &text[start..end] };
            let formatting = is(&FORMATTING, name).then(|| hasher.hash_one(like));
            open.push(Open { name, formatting });
        }
        // Not to `end`: that may be in quotes, and what follows it a tag.
        at = start + length;
    }
    Some(nodes)
}

#[cfg(test)]
mod tests {
    use super::estimate;

    const MOST: usize = 2_000_000;

    #[test]
    fn ordinary_markup_passes() {
        for (html, tags) in [
            ("<p>text <b>bold</b> and <a href=x>link</a></p>", 6),
            // Sloppy, but in ways that pages are.
            ("<li>one<li>two <p>three<p>four", 4),
            ("<div><font color=red>x</div>", 3),
            ("<div><a href=x>x</div>", 3),
            ("<tr><td>a<td><b>b</b><br><img src='a>b'>", 7),
            ("<!-- <b> --><script>if (a<b) x('</b>')</script>", 5),
        ] {
            let nodes = estimate(&html.repeat(20_000), MOST).unwrap();
            assert!(nodes <= tags * 20_000 * 6, "{html}: {nodes}");
        }
    }

    #[test]
    fn explosive_markup_does_not() {
        let open: String = (0..5000).map(|i| format!("<b id={i}>")).collect();
        let blocks = "<p>x</p>".repeat(20_000);
        let close = "</b>".repeat(5000);
        for html in [
            format!("<p>{open}</p>{blocks}"),
            format!("<div>{open}</div>{blocks}"),
            format!("<p>{open}</p><!--{close}-->{blocks}"),
            format!("<p>{open}</p><i title='>{close}'>{blocks}"),
            format!("<p>{open}</p><style>{close}</style>{blocks}"),
            (0..5000).map(|i| format!("<div><b id={i}></div>")).collect::<String>() + &blocks,
            "<div>".repeat(200_000),
            format!("{}{}", "<div>".repeat(100_000), "</span>".repeat(100_000)),
        ] {
            assert_eq!(estimate(&html, MOST), None, "{}", &html[..60]);
        }
        // Nor does looking at it take long.
        for odd in ["<!--", "<a", "<script>", "<a '", "<a \"<", "</b", "<", "<li>"] {
            estimate(&odd.repeat(1_000_000), MOST);
        }
        let links: String = (0..20_000).map(|i| format!("<div><a href={i}>x</div>")).collect();
        assert!(estimate(&links, MOST).is_some());
        // Properly closed, it is fine.
        assert!(estimate(&format!("<p>{open}{close}</p>{blocks}"), MOST).is_some());
    }
}
