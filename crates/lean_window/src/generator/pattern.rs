//! Whether a password fits the `pattern` of a field: a matcher for the part of the regular
//! expressions of script that such patterns are made of. It only knows ASCII, as made
//! passwords are, and gives up on everything else and on what takes too long. The page is
//! the judge in the end, not this.

/// A set of characters, one bit for each of ASCII.
pub(super) type Set = u128;

/// Groups in groups.
const MAX_DEPTH: usize = 6;
/// Calls in calls while matching.
const MAX_STACK: usize = 1000;

pub(super) fn of_range(from: u8, to: u8) -> Set {
    (from..=to.min(127)).fold(0, |set, c| set | 1 << c)
}

pub(super) fn of_text(text: &str) -> Set {
    text.bytes().filter(u8::is_ascii).fold(0, |set, c| set | 1 << c)
}

pub(super) fn has(set: Set, c: u8) -> bool {
    c < 128 && set >> c & 1 == 1
}

#[derive(Debug)]
enum Node {
    One(Set),
    Start,
    End,
    Group(Vec<Vec<Node>>),
    /// What follows has to be, or must not be, like this.
    Ahead(Vec<Vec<Node>>, bool),
    Repeat(Box<Node>, u32, u32),
}

/// A pattern, which has to fit the whole text.
#[derive(Debug)]
pub(super) struct Pattern(Vec<Vec<Node>>);

struct Parser<'a> {
    left: &'a [u8],
}

fn escaped(c: u8) -> Option<Set> {
    let word = of_range(b'a', b'z') | of_range(b'A', b'Z') | of_range(b'0', b'9') | of_text("_");
    let space = of_text(" \t\r\n\u{b}\u{c}");
    Some(match c {
        b'd' => of_range(b'0', b'9'),
        b'D' => !of_range(b'0', b'9'),
        b'w' => word,
        b'W' => !word,
        b's' => space,
        b'S' => !space,
        b'n' => 1 << 10,
        b'r' => 1 << 13,
        b't' => 1 << 9,
        // References, properties and numbers of characters.
        _ if c.is_ascii_alphanumeric() || !c.is_ascii() => return None,
        _ => 1 << c,
    })
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.left.first().copied()
    }

    fn next(&mut self) -> Option<u8> {
        let (first, rest) = self.left.split_first()?;
        self.left = rest;
        Some(*first)
    }

    fn eat(&mut self, text: &str) -> bool {
        let rest = self.left.strip_prefix(text.as_bytes());
        self.left = rest.unwrap_or(self.left);
        rest.is_some()
    }

    fn ways(&mut self, depth: usize) -> Option<Vec<Vec<Node>>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut all = vec![Vec::new()];
        while let Some(c) = self.peek().filter(|c| *c != b')') {
            self.next();
            if c == b'|' {
                all.push(Vec::new());
                continue;
            }
            let node = match c {
                b'^' => Node::Start,
                b'$' => Node::End,
                b'.' => Node::One(!of_text("\r\n")),
                b'[' => Node::One(self.class()?),
                b'\\' => Node::One(escaped(self.next()?)?),
                b'(' => {
                    let ahead = if self.eat("?=") {
                        Some(true)
                    } else if self.eat("?!") {
                        Some(false)
                    } else if self.eat("?:") || self.peek() != Some(b'?') {
                        None
                    } else {
                        return None;
                    };
                    let ways = self.ways(depth + 1)?;
                    if self.next() != Some(b')') {
                        return None;
                    }
                    match ahead {
                        Some(yes) => Node::Ahead(ways, yes),
                        None => Node::Group(ways),
                    }
                }
                b'*' | b'+' | b'?' | b'{' => return None,
                _ if c.is_ascii() => Node::One(1 << c),
                _ => return None,
            };
            let node = match self.times()? {
                Some((least, most)) => Node::Repeat(Box::new(node), least, most),
                None => node,
            };
            all.last_mut()?.push(node);
        }
        Some(all)
    }

    /// How often the last part comes, if that is said.
    fn times(&mut self) -> Option<Option<(u32, u32)>> {
        let (least, most) = match self.peek() {
            Some(b'*') => (0, u32::MAX),
            Some(b'+') => (1, u32::MAX),
            Some(b'?') => (0, 1),
            Some(b'{') => {
                self.next();
                let least = self.number()?;
                let most = if self.eat(",") { if self.peek() == Some(b'}') { u32::MAX } else { self.number()? } } else { least };
                if self.peek() != Some(b'}') || most < least {
                    return None;
                }
                (least, most)
            }
            _ => return Some(None),
        };
        self.next();
        // That it takes as few as it can makes no difference for the whole text.
        self.eat("?");
        Some(Some((least, most)))
    }

    fn number(&mut self) -> Option<u32> {
        let mut out = None;
        while let Some(c) = self.peek().filter(u8::is_ascii_digit) {
            self.next();
            out = Some(out.unwrap_or(0u32).saturating_mul(10).saturating_add(u32::from(c - b'0')));
        }
        out
    }

    /// The rest of a class.
    fn class(&mut self) -> Option<Set> {
        let not = self.eat("^");
        let mut set: Set = 0;
        loop {
            let c = self.next()?;
            if c == b']' {
                return Some(if not { !set } else { set });
            }
            let one = self.member(c)?;
            // A range has one character on both sides.
            let ranges = self.peek() == Some(b'-') && self.left.get(1).is_some_and(|c| *c != b']');
            if !ranges || one.count_ones() != 1 {
                set |= one;
                continue;
            }
            self.next();
            let end = self.next()?;
            let end = self.member(end)?;
            if end.count_ones() != 1 || end < one {
                return None;
            }
            set |= of_range(one.trailing_zeros() as u8, end.trailing_zeros() as u8);
        }
    }

    fn member(&mut self, c: u8) -> Option<Set> {
        match c {
            b'\\' => escaped(self.next()?),
            // Letters beyond are of no use here.
            _ => Some(if c.is_ascii() { 1 << c } else { 0 }),
        }
    }
}

/// How much matching may still cost, for several texts together.
pub(super) struct Budget {
    pub steps: usize,
    depth: usize,
}

impl Budget {
    pub fn new(steps: usize) -> Budget {
        Budget { steps, depth: 0 }
    }

    pub fn is_over(&self) -> bool {
        self.steps == 0
    }
}

type Rest<'a> = &'a mut dyn FnMut(&mut Budget, usize) -> bool;

/// Whether these parts fit from `at` on, and then `rest`.
fn row(nodes: &[Node], text: &[u8], at: usize, b: &mut Budget, rest: Rest) -> bool {
    let Some((first, others)) = nodes.split_first() else { return rest(b, at) };
    one(first, text, at, b, &mut |b, at| row(others, text, at, b, rest))
}

fn one(node: &Node, text: &[u8], at: usize, b: &mut Budget, rest: Rest) -> bool {
    if b.steps == 0 || b.depth >= MAX_STACK {
        b.steps = 0;
        return false;
    }
    b.steps -= 1;
    b.depth += 1;
    let fits = match node {
        Node::One(set) => text.get(at).is_some_and(|c| has(*set, *c)) && rest(b, at + 1),
        Node::Start => at == 0 && rest(b, at),
        Node::End => at == text.len() && rest(b, at),
        Node::Group(ways) => ways.iter().any(|w| row(w, text, at, b, rest)),
        Node::Ahead(ways, yes) => {
            let there = ways.iter().any(|w| row(w, text, at, b, &mut |_, _| true));
            b.steps > 0 && there == *yes && rest(b, at)
        }
        Node::Repeat(node, least, most) => again(node, (*least, *most), text, at, b, rest),
    };
    b.depth = b.depth.saturating_sub(1);
    fits
}

fn again(node: &Node, (least, most): (u32, u32), text: &[u8], at: usize, b: &mut Budget, rest: Rest) -> bool {
    let more = most > 0
        && one(node, text, at, b, &mut |b, to| {
            // What takes nothing can be there as often as one likes.
            if to == at {
                return least > 0 && rest(b, to);
            }
            let left = (least.saturating_sub(1), if most == u32::MAX { most } else { most - 1 });
            again(node, left, text, to, b, rest)
        });
    more || least == 0 && rest(b, at)
}

impl Pattern {
    /// `None` if it has something in it that this does not know.
    pub fn parse(text: &str) -> Option<Pattern> {
        let mut parser = Parser { left: text.as_bytes() };
        let ways = parser.ways(0)?;
        parser.left.is_empty().then_some(Pattern(ways))
    }

    /// Whether the whole text is as the pattern wants it.
    pub fn fits(&self, text: &str, budget: &mut Budget) -> bool {
        budget.depth = 0;
        let text = text.as_bytes();
        self.0.iter().any(|w| row(w, text, 0, budget, &mut |_, at| at == text.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fits(pattern: &str, text: &str) -> Option<bool> {
        Some(Pattern::parse(pattern)?.fits(text, &mut Budget::new(100_000)))
    }

    #[test]
    fn what_forms_ask_for() {
        let usual = r"(?=.*\d)(?=.*[a-z])(?=.*[A-Z]).{8,}";
        assert_eq!(["Abcdefg1", "abcdefg1", "Abcdef1", "ABCDEFG1"].map(|t| fits(usual, t)), [Some(true), Some(false), Some(false), Some(false)]);
        let marks = r"^(?=.*?[#?!@$ %^&*-])[A-Za-z\d#?!@$ %^&*\-]{4,6}$";
        assert_eq!(["ab-c", "abcd", "ab-cdefg", "ab(-"].map(|t| fits(marks, t)), [Some(true), Some(false), Some(false), Some(false)]);
        assert_eq!([fits("a|bc", "bc"), fits("a|bc", "abc"), fits("(?!.*aa)\\w+", "abab"), fits("(?!.*aa)\\w+", "abaa")], [Some(true), Some(false), Some(true), Some(false)]);
        assert_eq!([fits("(ab)?c", "abc"), fits("(ab){2}", "abab"), fits("(ab){2}", "ab"), fits("[^a]", "a"), fits("", "")], [Some(true), Some(true), Some(false), Some(false), Some(true)]);
    }

    #[test]
    fn what_it_does_not_know_and_what_takes_too_long() {
        for odd in [r"(a)\1", r"\p{L}", "(?<=a)b", "(a", "a)", "[a", "a{2", "*", "a{3,2}", "[z-a]", "\u{e4}", "((((((((a))))))))", "\\", "\\\u{e4}"] {
            assert_eq!(fits(odd, "a"), None, "{odd}");
        }
        for evil in ["(a*)*b", "(a|a)*b", "((a+)+)+b", "(){99999999}b", "(a?){4000000000}b"] {
            assert_eq!(fits(evil, &"a".repeat(64)), Some(false), "{evil}");
        }
        let long = "a".repeat(500);
        assert_eq!(fits(&long, &long), Some(true));
    }
}
