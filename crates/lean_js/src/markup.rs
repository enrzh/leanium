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

/// An element name without regard to case. Exact up to 15 bytes; longer ones
/// are hashed.
type Name = u128;

const fn short_name(name: &[u8]) -> Name {
    let (mut key, mut i) = (name.len() as Name, 0);
    while i < name.len() {
        key = key << 8 | name[i].to_ascii_lowercase() as Name;
        i += 1;
    }
    key
}

fn name_of(name: &[u8], hasher: &RandomState) -> Name {
    if name.len() <= 15 {
        short_name(name)
    } else {
        // Larger than any short one: their first byte is their length.
        1 << 127 | Name::from(hasher.hash_one(name.to_ascii_lowercase()))
    }
}

/// Leaves its end tag to the parser: a new one closes the one before.
const IMPLIED: u8 = 1;
const FORMATTING: u8 = 2;
/// End tags inside do not close what is outside.
const BARRIER: u8 = 4;
const VOID: u8 = 8;
/// The content may be plain text, so that tags in it may not count.
const RAW: u8 = 16;
/// There is only one at a time, whatever its attributes.
const SINGLE: u8 = 32;

macro_rules! table {
    ($name:expr; $($class:expr => $($tag:literal)*;)*) => {
        $($(if const { short_name($tag) } == $name { return $class; })*)*
    };
}

fn class_of(name: Name) -> u8 {
    // The common ones first.
    table! { name;
        0 => b"div" b"span";
        IMPLIED => b"li" b"p" b"tr" b"option" b"dt" b"dd";
        IMPLIED | BARRIER => b"td" b"th";
        IMPLIED | FORMATTING | SINGLE => b"a";
        FORMATTING | SINGLE => b"nobr";
        FORMATTING => b"b" b"i" b"em" b"strong" b"small" b"code" b"u" b"s" b"font" b"big" b"strike" b"tt";
        VOID => b"img" b"br" b"input" b"area" b"base" b"col" b"embed" b"hr" b"link" b"meta" b"param" b"source"
            b"track" b"wbr";
        BARRIER => b"svg" b"table" b"select" b"applet" b"caption" b"html" b"marquee" b"object" b"template" b"math"
            b"foreignobject";
        RAW => b"script" b"style" b"textarea" b"title" b"xmp" b"iframe" b"noembed" b"noframes" b"noscript";
    }
    0
}

struct Open {
    name: Name,
    class: u8,
    /// Identifies a formatting element with its attributes.
    formatting: u64,
}

const SLOTS: usize = 256;

/// The open elements, as far as one can tell.
struct Stack {
    elements: Vec<Open>,
    /// How many there are of the names that share a slot. Zero means that
    /// there is no need to look for one.
    names: [u32; SLOTS],
    /// Formatting elements closed by something else than their end tag. The
    /// parser keeps at most three that are alike.
    leaked: HashMap<u64, usize>,
    leaked_count: usize,
}

fn slot(name: Name) -> usize {
    let mixed = ((name ^ name >> 64) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed >> 56) as usize % SLOTS
}

impl Stack {
    fn push(&mut self, element: Open) {
        self.names[slot(element.name)] += 1;
        self.elements.push(element);
    }

    /// Closes the innermost element of a name and what is in it, if all of
    /// that is `passable`. Returns how many elements it looked at.
    fn close(&mut self, name: Name, passable: impl Fn(u8) -> bool) -> usize {
        if self.names[slot(name)] == 0 {
            return 0;
        }
        let mut above = 0;
        loop {
            let Some(o) = self.elements.iter().rev().nth(above) else { return above };
            if o.name == name {
                break;
            }
            above += 1;
            if !passable(o.class) {
                return above;
            }
        }
        for left in (0..=above).rev() {
            let Some(o) = self.elements.pop() else { break };
            let count = &mut self.names[slot(o.name)];
            *count = count.saturating_sub(1);
            if left > 0 && o.class & FORMATTING != 0 {
                let count = self.leaked.entry(o.formatting).or_insert(0);
                if *count < 3 {
                    *count += 1;
                    self.leaked_count += 1;
                }
            }
        }
        above
    }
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
    let mut open = Stack {
        elements: Vec::with_capacity(64),
        names: [0; SLOTS],
        leaked: HashMap::new(),
        leaked_count: 0,
    };
    let (mut nodes, mut steps) = (1usize, 0usize);
    // Up to here, end tags may be just text.
    let mut doubtful = 0;
    let (mut comment, mut bang) = (Finder::new(b"-->"), Finder::new(b"--!>"));
    let mut tag_end = Finder::new(b">");
    let mut quotes = [Finder::new(b"\""), Finder::new(b"'")];
    // Where the content of raw elements ends, by name.
    let mut raw: Vec<(Name, usize)> = Vec::new();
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
        let written = &text[start..start + length];
        if !written.first().is_some_and(u8::is_ascii_alphabetic) {
            at += 1;
            continue;
        }
        let name = name_of(written, &hasher);
        if closing {
            if at >= doubtful {
                let walked = open.close(name, |o| o & BARRIER == 0);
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
        // A `>` in quotes is not the end of the tag.
        let odd = attributes.iter().fold([false; 2], |[a, b], &c| [a ^ (c == b'"'), b ^ (c == b'\'')]);
        for (finder, _) in quotes.iter_mut().zip(odd).filter(|x| x.1) {
            doubtful = doubtful.max(finder.next(text, end));
        }
        let class = class_of(name);
        if class & RAW != 0 {
            let known = raw.iter().position(|r| r.0 == name).unwrap_or_else(|| {
                raw.push((name, 0));
                raw.len() - 1
            });
            let until = &mut raw[known].1;
            if *until < end {
                let closes = |w: &[u8]| {
                    w.starts_with(b"</") && w.get(2..2 + length).is_some_and(|n| n.eq_ignore_ascii_case(written))
                };
                *until = (end..text.len()).find(|&i| closes(&text[i..])).unwrap_or(text.len());
            }
            doubtful = doubtful.max(*until);
        }
        if class & VOID == 0 {
            if class & IMPLIED != 0 {
                open.close(name, |o| o & IMPLIED != 0);
            }
            let formatting = match class & (FORMATTING | SINGLE) {
                0 => 0,
                FORMATTING => hasher.hash_one(&text[start..end]),
                // A new link ends the one before, whatever it looks like.
                _ => name as u64,
            };
            open.push(Open { name, class, formatting });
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
