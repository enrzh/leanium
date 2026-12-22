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
    /// Formatting elements that something else than their end tag has closed, or
    /// may have. The parser keeps at most three that are alike.
    leaked: HashMap<u64, usize>,
    leaked_count: usize,
    /// So many of the elements, from the outermost on, are counted there.
    counted: usize,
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

    fn leak(&mut self, formatting: u64) {
        let count = self.leaked.entry(formatting).or_insert(0);
        *count += 1;
        self.leaked_count += usize::from(*count <= 3);
    }

    /// Something may have closed any of the open elements.
    fn leak_all(&mut self) {
        for i in self.counted..self.elements.len() {
            if self.elements[i].class & FORMATTING != 0 {
                self.leak(self.elements[i].formatting);
            }
        }
        self.counted = self.elements.len();
    }

    /// Closes the innermost element of a name and what is in it, if all of
    /// that is `passable`. Returns how many elements it looked at.
    fn close(&mut self, name: Name, passable: impl Fn(u8) -> bool) -> usize {
        if self.names[slot(name)] == 0 {
            return 0;
        }
        let mut above = 0;
        loop {
            let Some(o) = self.elements.iter().rev().nth(above) else {
                return above;
            };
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
            let counted = self.elements.len() < self.counted;
            if o.class & FORMATTING == 0 {
                continue;
            }
            if left > 0 && !counted {
                self.leak(o.formatting);
            } else if left == 0 && counted {
                // Its own end tag: it was open all the time.
                if let Some(count) = self.leaked.get_mut(&o.formatting) {
                    self.leaked_count -= usize::from(*count <= 3);
                    *count -= 1;
                }
            }
        }
        self.counted = self.counted.min(self.elements.len());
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

fn is_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

/// Whether a tag of this name starts here, `open` being `<` or `</`.
fn is_tag(text: &[u8], open: &[u8], name: &[u8]) -> bool {
    text.strip_prefix(open).is_some_and(|t| {
        t.get(..name.len())
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
            && t.get(name.len())
                .is_some_and(|&b| is_space(b) || b == b'/' || b == b'>')
    })
}

/// Where a tag ends whose name is at `from`: at its `>`, or the end of the
/// text. `None` if that takes more than `budget` bytes, which are taken off.
fn end_of_tag(text: &[u8], from: usize, budget: &mut usize) -> Option<usize> {
    let rest = &text[from..text.len().min(from.saturating_add(*budget))];
    let skip =
        |at: usize, on: &dyn Fn(u8) -> bool| at + rest[at..].iter().take_while(|&&b| on(b)).count();
    let mut at = skip(0, &|b| !is_space(b) && !matches!(b, b'/' | b'>'));
    let end = loop {
        at = skip(at, &|b| is_space(b) || b == b'/');
        if rest.get(at).is_none_or(|&b| b == b'>') {
            break at;
        }
        // A name may start with a `=`.
        at = skip(at + 1, &|b| {
            !is_space(b) && !matches!(b, b'/' | b'>' | b'=')
        });
        let value = skip(at, &is_space);
        if rest.get(value) != Some(&b'=') {
            continue;
        }
        at = skip(value + 1, &is_space);
        at = match rest.get(at) {
            // Only here do quotes mean anything.
            Some(&quote @ (b'"' | b'\'')) => (skip(at + 1, &|b| b != quote) + 1).min(rest.len()),
            _ => skip(at, &|b| !is_space(b) && b != b'>'),
        };
    };
    *budget -= end;
    (end < rest.len() || from + end == text.len()).then_some(from + end)
}

/// Where the end tag of a script is, or the end of the text, also if that takes
/// more than `budget`. In what looks like a comment, scripts can be nested.
fn end_of_script(text: &[u8], from: usize, budget: &mut usize) -> usize {
    let (mut escaped, mut nested) = (false, false);
    let mut at = from;
    while let Some(i) = text
        .get(at..)
        .and_then(|t| t.iter().position(|b| matches!(b, b'<' | b'-')))
    {
        let Some(left) = budget.checked_sub(i + 1) else {
            return text.len();
        };
        *budget = left;
        at += i;
        let here = &text[at..];
        if here.starts_with(b"-->") {
            (escaped, nested) = (false, false);
        } else if here.starts_with(b"<!--") {
            escaped = true;
        } else if is_tag(here, b"</", b"script") {
            if !nested {
                return at;
            }
            nested = false;
        } else if is_tag(here, b"<", b"script") {
            nested = escaped;
        }
        at += 1;
    }
    text.len()
}

/// Counts the bytes at which `is` holds for them and the two that follow.
/// Written so that the compiler makes vector code of it.
fn count(text: &[u8], is: impl Fn(u8, u8, u8) -> bool) -> usize {
    let n = text.len().saturating_sub(2);
    let (a, b, c) = (
        &text[..n],
        &text[text.len().min(1)..],
        &text[text.len().min(2)..],
    );
    let chunks = a.chunks(240).zip(b.chunks(240)).zip(c.chunks(240));
    chunks
        .map(|((a, b), c)| {
            let mut found = 0u8;
            for ((&a, &b), &c) in a.iter().zip(b).zip(c) {
                found += u8::from(is(a, b, c));
            }
            usize::from(found)
        })
        .sum()
}

/// Whether there may be a script element in the markup.
pub(crate) fn may_have_script(html: &str) -> bool {
    count(html.as_bytes(), |a, b, c| {
        (a == b'<') & (b | 32 == b's') & (c | 32 == b'c')
    }) > 0
}

/// What a `<` can cost at most: whether that bounds `text` well enough, no
/// matter how the parser reads it. Returns the number of `<`.
fn harmless(text: &[u8], most: usize) -> Option<usize> {
    // The last two bytes are not looked at.
    let tags = count(text, |a, _, _| a == b'<') + 2;
    // Each may walk all open elements, once as a tag and once closing some.
    if tags.checked_mul(tags)? > MAX_STEPS / 2 {
        return None;
    }
    // Start tags of formatting elements, and some others.
    let formatting = count(text, |a, b, c| {
        let (b, c) = (b | 32, c | 32);
        let one = (b == b'b') | (b == b'i') | (b == b'u') | (b == b's');
        let ends = !((c >= b'a') & (c <= b'z'));
        let two = ((b == b'e') & (c == b'm'))
            | ((b == b's') & ((c == b't') | (c == b'm')))
            | ((b == b'c') & (c == b'o'))
            | ((b == b'f') & (c == b'o'))
            | ((b == b'b') & (c == b'i'))
            | ((b == b't') & (c == b't'));
        (a == b'<') & ((one & ends) | two)
    });
    // Of links and `nobr` there is one at a time; three alike may be left open.
    // Each `<` makes an element, a text, and those that are left open.
    (tags.checked_mul(2 + formatting + 6)? < most).then_some(tags)
}

/// About how many nodes the parser makes of `html`; `None` if it would take
/// too long or make more than `most`. Script is held to this by the engine; an
/// embedder can ask the same about a document before it parses that.
pub fn estimate(html: &str, most: usize) -> Option<usize> {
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
    if let Some(tags) = harmless(text, most) {
        return Some(tags * 2 + 1);
    }
    let hasher = RandomState::new();
    let mut open = Stack {
        elements: Vec::with_capacity(64),
        names: [0; SLOTS],
        leaked: HashMap::new(),
        leaked_count: 0,
        counted: 0,
    };
    let (mut nodes, mut steps) = (1usize, 0usize);
    // Up to here, what looks like a tag may be text. It counts, and end tags may
    // or may not close something. From here on, the tokenizer of the parser is known to
    // be between tags. That is what everything depends on: if it were not,
    // markup could hide in what is skipped.
    let mut doubtful = 0;
    let (mut comment, mut bang) = (Finder::new(b"-->"), Finder::new(b"--!>"));
    let (mut tag_end, mut cdata) = (Finder::new(b">"), Finder::new(b"]]>"));
    // Every tag is read once, or a few times where that is doubtful.
    let mut budget = text.len().saturating_mul(4);
    // Only in SVG and MathML there can be tags in a script.
    let mut foreign = false;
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
            doubtful = doubtful.max(end);
            at += 4;
            continue;
        }
        let certain = at >= doubtful;
        let closing = next == b'/';
        let start = at + 1 + usize::from(closing);
        let length = text[start..]
            .iter()
            .position(|b| {
                matches!(
                    b,
                    b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>' | b'<'
                )
            })
            .unwrap_or(text.len() - start);
        let written = &text[start..start + length];
        if !written.first().is_some_and(u8::is_ascii_alphabetic) {
            if closing || matches!(next, b'!' | b'?') {
                // Some kind of comment. CDATA sections are only that in HTML.
                let section = text[at..].starts_with(b"<![CDATA[");
                let finder = if section { &mut cdata } else { &mut tag_end };
                doubtful = doubtful.max(finder.next(text, at));
            }
            at += 1;
            continue;
        }
        let name = name_of(written, &hasher);
        let end = end_of_tag(text, start, &mut budget);
        doubtful = doubtful.max(end.unwrap_or(text.len()));
        // What looks like a tag in the quotes of a tag is none.
        at = end.filter(|_| certain).unwrap_or(start + length);
        if closing {
            if certain {
                let walked = open.close(name, |o| o & BARRIER == 0);
                steps = steps.saturating_add(walked);
            } else {
                open.leak_all();
            }
            continue;
        }
        let end = end.unwrap_or(text.len());
        let class = class_of(name);
        foreign |= name == const { short_name(b"svg") } || name == const { short_name(b"math") };
        if class & RAW != 0 {
            let known = raw.iter().position(|r| r.0 == name).unwrap_or_else(|| {
                raw.push((name, 0));
                raw.len() - 1
            });
            let until = &mut raw[known].1;
            if written.eq_ignore_ascii_case(b"script") {
                *until = end_of_script(text, end, &mut budget);
            } else if *until < end {
                *until = (end..text.len())
                    .find(|&i| is_tag(&text[i..], b"</", written))
                    .unwrap_or(text.len());
            }
            doubtful = doubtful.max(*until);
            if certain && !foreign && written.eq_ignore_ascii_case(b"script") {
                at = *until;
            }
        }
        if class & VOID == 0 {
            if class & FORMATTING == 0 || class & SINGLE != 0 {
                // Many of these close a paragraph or the like.
                open.leak_all();
            }
            if class & IMPLIED != 0 {
                open.close(name, |o| o & IMPLIED != 0);
            }
            let formatting = match class & (FORMATTING | SINGLE) {
                0 => 0,
                FORMATTING => hasher.hash_one(&text[start..end]),
                // A new link ends the one before, whatever it looks like.
                _ => name as u64,
            };
            open.push(Open {
                name,
                class,
                formatting,
            });
        }
    }
    Some(nodes)
}

#[cfg(test)]
mod tests {
    use super::{end_of_script, end_of_tag, estimate};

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
            // An apostrophe is no quote in quotes, names and values.
            ("<p><code><a href=\"#it's\">x</a></code></p>", 4),
            ("<p><b title=\"a <i>'s\">x</b><u x=it's '>y</u></p>", 7),
            ("<p><b title=\"<script>, <title> and <i>\">x</b></p>", 4),
            ("<!-- <b> --><script>if (a<b) x('</b>')</script>", 5),
        ] {
            let nodes = estimate(&html.repeat(20_000), MOST).unwrap();
            assert!(nodes <= tags * 20_000 * 6, "{html}: {nodes}");
        }
    }

    #[test]
    fn markup_is_counted() {
        for n in [0, 1, 2, 3, 239, 240, 241, 1000] {
            let text = "<b>".repeat(n);
            assert_eq!(
                super::count(text.as_bytes(), |a, b, c| (a, b, c) == (b'<', b'b', b'>')),
                n
            );
        }
        assert!(
            super::may_have_script("x<ScRipt") && !super::may_have_script("<b>script</section>")
        );
        // All that the estimate knows as formatting counts here too.
        for tag in [
            "b", "i", "em", "strong", "small", "code", "u", "s", "font", "big", "strike", "tt",
        ] {
            assert_eq!(
                super::class_of(super::short_name(tag.as_bytes())),
                super::FORMATTING,
                "{tag}"
            );
            let text = format!("<{tag}>").repeat(1000) + "      ";
            assert!(
                super::harmless(text.as_bytes(), 1002 * 1007).is_none(),
                "{tag}"
            );
            assert!(
                super::harmless(text.to_uppercase().as_bytes(), 1002 * 1007).is_none(),
                "{tag}"
            );
            assert!(
                super::harmless(text.as_bytes(), 1010 * 1010).is_some(),
                "{tag}"
            );
        }
    }

    #[test]
    fn tags_end_where_they_do() {
        for (tag, rest) in [
            ("a", ""),
            ("a a", ""),
            ("a/", ""),
            ("a a=1", " b"),
            ("a a='>'", ""),
            ("a a = \">'\" b", ""),
            ("a a='1'b=\">\"", ""),
            ("a a=it's", "'"),
            ("a 'a", "'"),
            ("a =a", "'"),
            ("a ='", "'"),
            ("a a=", "'"),
            ("a a/='", "'"),
            ("a a=/", ""),
            ("a\n<b", "'"),
            ("a<b='", "'"),
            ("a='", "'"),
        ] {
            let text = format!("{tag}>{rest}>");
            assert_eq!(
                end_of_tag(text.as_bytes(), 0, &mut 100),
                Some(tag.len()),
                "{text}"
            );
        }
        assert_eq!(end_of_tag(b"a a='>", 0, &mut 100), Some(6));
        assert_eq!(end_of_tag(b"a a='>", 0, &mut 5), None);
        let mut budget = 9;
        assert_eq!(
            (end_of_tag(b"<b a=1>x", 1, &mut budget), budget),
            (Some(6), 4)
        );
    }

    #[test]
    fn scripts_end_where_they_do() {
        for script in [
            "",
            "<script>",
            "</scriptx>",
            "<!--",
            "<!-- -->",
            "<!--><script>",
            "<!-- --><script>",
            "<!--<scripts>",
            "<!--<script></SCRIPT >",
            "<!--<script></script><script/></script>",
            "<!--<script>-->",
            "<!-- <!-- <script> --> ",
        ] {
            let text = format!("{script}</script>");
            assert_eq!(
                end_of_script(text.as_bytes(), 0, &mut 1000),
                script.len(),
                "{text}"
            );
            assert_eq!(
                end_of_script(text.as_bytes(), 0, &mut 0),
                text.len(),
                "{text}"
            );
        }
    }

    /// Markup that only looks as if it was in the quotes of a tag.
    #[test]
    fn nothing_hides_in_quotes() {
        let open: String = (0..5000).map(|i| format!("<b id={i}>")).collect();
        let bomb = format!("<p>{open}</p>{}", "<p>x</p>".repeat(20_000));
        for before in [
            "</x a=\"<i c='\">",
            "<x a=\"<i c='\">",
            "<!x <i c='>",
            "<?x <i c='>",
            "</ <i c='>",
            "<!--<i c='-->",
            "<!doctype html \"<i c='>",
            "<svg><![CDATA[><i c=']]></svg>",
            "<title><i c='</title>",
            "<title></titlex><i c='</title>",
            "<title a='</title>'><i c='</title>",
            "<textarea><i c='</textarea>",
            "<style><i c='</style>",
            "<script><i c='</script>",
            "<script><!--<script></script><i c='</script>",
            "<noscript><script><!--<script></script></noscript><i c='</script>",
            "<svg><title><i c='</title>'></title></svg><!--<i c='-->",
            "<x<y='>",
            "<x y=z'>",
            "<x 'y>",
            "<x ='>",
            "<1 '",
            "< i c='",
        ] {
            assert_eq!(
                estimate(&format!("{before}{bomb}'>"), MOST),
                None,
                "{before}"
            );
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
            format!("<p>{open}</p><i title = \"'>{close}\">{blocks}"),
            format!("<p>{open}</p></i title='{close}'>{blocks}"),
            format!("<p>{open}</p><!x {close}{blocks}").replace("</b>", "</b "),
            format!("<p>{open}</p><i a='1'title='>{close}'>{blocks}"),
            format!("<p>{open}{}", "<p>x".repeat(20_000)),
            format!("<p>{open}{}", "<div>x</div>".repeat(20_000)),
            format!("<a>{open}{}", "<a>x".repeat(20_000)),
            (0..5000)
                .map(|i| format!("<div><b id={i}></div>"))
                .collect::<String>()
                + &blocks,
            "<div>".repeat(200_000),
            format!("{}{}", "<div>".repeat(100_000), "</span>".repeat(100_000)),
        ] {
            assert_eq!(estimate(&html, MOST), None, "{}", &html[..60]);
        }
        // Nor does looking at it take long.
        for odd in [
            "<!--",
            "<a",
            "<script>",
            "<a '",
            "<a \"<",
            "</b",
            "<",
            "<li>",
            "<a x='",
            "<a x=\"<a x='",
            "<a =",
            "<a x= ",
        ] {
            estimate(&odd.repeat(1_000_000), MOST);
        }
        let links: String = (0..20_000)
            .map(|i| format!("<div><a href={i}>x</div>"))
            .collect();
        assert!(estimate(&links, MOST).is_some());
        // Properly closed, it is fine, whatever is in it.
        let each: String = (0..20_000)
            .map(|i| format!("<b id={i}><div>x</div></b><!--</b>-->"))
            .collect();
        assert!(estimate(&each, MOST).is_some());
        let script = "<script>x = '<title><b></i>' + \"<!--\"</script>";
        assert!(estimate(&format!("{script}{each}"), MOST).is_some());
        assert!(estimate(&format!("<p>{open}{close}</p>{blocks}"), MOST).is_some());
    }
}
