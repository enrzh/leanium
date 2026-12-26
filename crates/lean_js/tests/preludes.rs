//! What the sources of the preludes must not have in them.
//!
//! A page can replace the methods of arrays and promises, and what `...`,
//! `[a, b] = list` and `for (const x of list)` ask for the items. If the
//! preludes used those on what is inside, the page would get hold of it. So
//! they have functions of their own, see the top of `prelude.js`, and here is
//! looked whether they use them. This reads no JavaScript, only brackets and
//! words, so it can be deceived: it is there for what is written by habit.

use std::path::Path;

/// Places that may do it: the file, and what the line has in it.
const ALLOWED: &[(&str, &str)] = &[
    // A `Set` of the prelude's own, which has its own methods.
    ("prelude_dom.js", "fontSet.forEach("),
    // The same for a `Map`: these run each time a style is set.
    ("prelude_dom.js", "map.forEach(({ 0: value, 1: priority }, name)"),
    ("prelude_shorthands.js", "map.forEach((_, name)"),
    // A list that the page has, of nodes that it has.
    ("prelude_more.js", "this.find((e) => isRadio(e) && e."),
];

/// Those of arrays and promises that hand on what is in them. There are also
/// `slice`, `indexOf` and such, but strings have them too.
const METHODS: &[&str] = &[
    "push",
    "pop",
    "shift",
    "unshift",
    "splice",
    "map",
    "filter",
    "find",
    "findIndex",
    "findLast",
    "forEach",
    "some",
    "every",
    "reduce",
    "flatMap",
    "flat",
    "sort",
    "reverse",
    "then",
    "catch",
    "finally",
];

/// Words after which a `/` starts a regular expression.
const BEFORE_VALUE: &[&str] = &[
    "return",
    "typeof",
    "case",
    "in",
    "of",
    "else",
    "void",
    "delete",
    "new",
    "throw",
    "await",
    "yield",
    "do",
    "instanceof",
];

fn is_word(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'))
}

fn has(s: &[char], at: usize, text: &str) -> bool {
    text.chars()
        .enumerate()
        .all(|(i, c)| s.get(at + i) == Some(&c))
}

/// The end of what comes before `at`, without spaces.
fn before(s: &[char], at: usize) -> usize {
    s[..at]
        .iter()
        .rposition(|c| !c.is_whitespace())
        .map_or(0, |i| i + 1)
}

/// The start of what comes from `at` on.
fn after(s: &[char], at: usize) -> usize {
    (at..s.len())
        .find(|&i| !s[i].is_whitespace())
        .unwrap_or(s.len())
}

fn word_before(s: &[char], end: usize) -> String {
    let start = (0..end)
        .rev()
        .take_while(|&i| is_word(s.get(i)))
        .last()
        .unwrap_or(end);
    s[start..end].iter().collect()
}

/// The last character before `end`.
fn last(s: &[char], end: usize) -> Option<char> {
    end.checked_sub(1).and_then(|i| s.get(i)).copied()
}

/// The source with spaces for comments and for what is in strings, templates
/// and regular expressions.
fn bare(source: &str) -> Vec<char> {
    let s: Vec<char> = source.chars().collect();
    let mut out = s.clone();
    let blank = |out: &mut Vec<char>, from: usize, to: usize| {
        for c in out.iter_mut().take(to).skip(from) {
            if *c != '\n' {
                *c = ' ';
            }
        }
    };
    // From inside a template to after its end, or to the script in it.
    let template = |out: &mut Vec<char>, from: usize| {
        let mut i = from;
        while i < s.len() {
            if s[i] == '\\' {
                i += 2;
            } else if s[i] == '`' {
                blank(out, from, i);
                return (i + 1, false);
            } else if has(&s, i, "${") {
                blank(out, from, i + 1);
                return (i + 2, true);
            } else {
                i += 1;
            }
        }
        (s.len(), false)
    };
    // How deep the scripts in templates are.
    let mut inside = Vec::new();
    let (mut i, mut depth) = (0, 0_i32);
    while i < s.len() {
        let c = s[i];
        if has(&s, i, "//") {
            let end = (i..s.len()).find(|&e| s[e] == '\n').unwrap_or(s.len());
            blank(&mut out, i, end);
            i = end;
        } else if has(&s, i, "/*") {
            let end = (i + 2..s.len())
                .find(|&e| has(&s, e, "*/"))
                .map_or(s.len(), |e| e + 2);
            blank(&mut out, i, end);
            i = end;
        } else if c == '\'' || c == '"' {
            let mut end = i + 1;
            while end < s.len() && s[end] != c {
                end += if s[end] == '\\' { 2 } else { 1 };
            }
            blank(&mut out, i + 1, end);
            i = end + 1;
        } else if c == '`' || (c == '}' && inside.last() == Some(&(depth - 1))) {
            if c == '}' {
                depth -= 1;
                inside.pop();
            }
            let (end, open) = template(&mut out, i + 1);
            if open {
                inside.push(depth);
                depth += 1;
            }
            i = end;
        } else if c == '/' {
            let end = before(&out, i);
            let is_division = match last(&out, end) {
                Some(l) if is_word(Some(&l)) => {
                    !BEFORE_VALUE.contains(&word_before(&out, end).as_str())
                }
                Some(l) => ")]}'\"`".contains(l),
                None => false,
            };
            if is_division {
                i += 1;
                continue;
            }
            let (mut end, mut class) = (i + 1, false);
            while end < s.len() && (class || s[end] != '/') && s[end] != '\n' {
                match s[end] {
                    '[' => class = true,
                    ']' => class = false,
                    _ => {}
                }
                end += if s[end] == '\\' { 2 } else { 1 };
            }
            blank(&mut out, i + 1, end);
            i = end + 1;
        } else {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            i += 1;
        }
    }
    out
}

/// Script without strings, and its brackets.
struct Script {
    s: Vec<char>,
    /// Where the other one of a bracket is.
    other: Vec<Option<usize>>,
    /// The bracket that is open around each place.
    around: Vec<Option<usize>>,
    /// Those that close another kind: then this was read wrongly.
    wrong: Vec<usize>,
}

impl Script {
    fn new(source: &str) -> Script {
        let s = bare(source);
        let (mut other, mut around, mut wrong) =
            (vec![None; s.len()], vec![None; s.len()], Vec::new());
        let mut open: Vec<usize> = Vec::new();
        for (i, c) in s.iter().enumerate() {
            if let Some(kind) = ")]}".find(*c) {
                // The first and the last part have halves of brackets.
                if let Some(o) = open.pop() {
                    other[o] = Some(i);
                    other[i] = Some(o);
                    if "([{".find(s[o]) != Some(kind) {
                        wrong.push(i);
                    }
                }
            }
            around[i] = open.last().copied();
            if "([{".contains(*c) {
                open.push(i);
            }
        }
        Script {
            s,
            other,
            around,
            wrong,
        }
    }

    /// Where the value starts that what ends at `close` is assigned.
    fn assigned(&self, close: usize) -> Option<usize> {
        let at = after(&self.s, close + 1);
        let is = has(&self.s, at, "=") && !has(&self.s, at, "==") && !has(&self.s, at, "=>");
        is.then(|| after(&self.s, at + 1))
    }

    /// Whether the brackets that open here are a pattern that takes a value apart.
    fn is_pattern(&self, open: usize) -> bool {
        self.other[open].is_some_and(|close| self.assigned(close).is_some())
    }

    /// Whether the parameters of a function start here.
    fn is_params(&self, open: usize) -> bool {
        let Some(close) = self.other[open].filter(|_| self.s[open] == '(') else {
            return false;
        };
        let next = after(&self.s, close + 1);
        let word = word_before(&self.s, before(&self.s, open));
        has(&self.s, next, "=>")
            || (has(&self.s, next, "{")
                && !["if", "for", "while", "switch", "await"].contains(&word.as_str()))
    }

    fn is_walked(&self, value: usize) -> bool {
        !has(&self.s, value, "each(")
    }

    fn dots(&self, i: usize) -> Option<String> {
        let rest = self.around[i].is_none_or(|o| {
            self.s[o] == '{' || self.is_params(o) || (self.s[o] == '[' && self.is_pattern(o))
        });
        (!rest && self.is_walked(after(&self.s, i + 3))).then(|| "...".to_owned())
    }

    fn brackets(&self, i: usize) -> Option<String> {
        let s = &self.s;
        let close = self.other[i]?;
        let end = before(s, i);
        let last = last(s, end);
        let is_member = match last {
            Some(l) if is_word(Some(&l)) => {
                !["const", "let", "var", "else"].contains(&word_before(s, end).as_str())
            }
            Some(l) => ")]'\"`".contains(l) || (end >= 2 && has(s, end - 2, "?.")),
            None => false,
        };
        if is_member {
            return None;
        }
        let next = after(s, close + 1);
        let value = self.assigned(close);
        let around = self.around[i];
        let bad = value.is_some_and(|v| self.is_walked(v))
            || (has(s, next, "of") && !is_word(s.get(next + 2)))
            || (last == Some(':') && around.is_some_and(|o| s[o] == '{' && self.is_pattern(o)))
            || (matches!(last, Some('(' | ','))
                && value.is_none()
                && around.is_some_and(|o| self.is_params(o)));
        bad.then(|| "[a, b] = ".to_owned())
    }

    fn word(&self, i: usize, end: usize) -> Option<String> {
        let s = &self.s;
        let word: String = s[i..end].iter().collect();
        let start = before(s, i);
        let is_call = has(s, end, "(");
        let bad = match word.as_str() {
            "of" => {
                let head = self.around[i]
                    .filter(|&o| s[o] == '(')
                    .map(|o| word_before(s, before(s, o)));
                let is_loop = head.is_some_and(|w| w == "for" || w == "await");
                is_loop && !is_call && last(s, start) != Some('.') && self.is_walked(after(s, end))
            }
            "Map" | "Set" | "WeakMap" | "WeakSet" => {
                let first = after(s, end + 1);
                is_call
                    && word_before(s, start) == "new"
                    && !has(s, first, ")")
                    && self.is_walked(first)
            }
            "yield" => has(s, after(s, end), "*"),
            _ => {
                METHODS.contains(&word.as_str())
                    && last(s, start) == Some('.')
                    && (is_call || has(s, end, "?.("))
            }
        };
        bad.then_some(word)
    }
}

/// What is wrong in a source, each with its line.
fn faults(source: &str) -> Vec<(usize, String)> {
    let script = Script::new(source);
    let s = &script.s;
    let mut all: Vec<(usize, String)> = script
        .wrong
        .iter()
        .map(|&i| (i, "a bracket".to_owned()))
        .collect();
    let mut i = 0;
    while i < s.len() {
        let mut next = i + 1;
        let found = if has(s, i, "...") {
            next = i + 3;
            script.dots(i)
        } else if s[i] == '[' {
            script.brackets(i)
        } else if is_word(s.get(i)) {
            next = (i..s.len())
                .find(|&e| !is_word(s.get(e)))
                .unwrap_or(s.len());
            script.word(i, next)
        } else {
            None
        };
        all.extend(found.map(|f| (i, f)));
        i = next;
    }
    let line = |at: usize| s[..at].iter().filter(|c| **c == '\n').count();
    all.into_iter().map(|(at, what)| (line(at), what)).collect()
}

#[test]
fn preludes_walk_nothing_by_the_iterator_of_the_page() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let (mut files, mut bad) = (0, Vec::new());
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !(name.starts_with("prelude") && name.ends_with(".js")) {
            continue;
        }
        files += 1;
        let source = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = source.split('\n').collect();
        for (at, what) in faults(&source) {
            let line = lines[at];
            if !ALLOWED
                .iter()
                .any(|(file, text)| *file == name && line.contains(text))
            {
                bad.push(format!("{name}:{}: {what}: {}", at + 1, line.trim()));
            }
        }
    }
    assert!(files > 15, "{files}");
    assert!(
        bad.is_empty(),
        "use `each` and the `list…` functions of prelude.js:\n{}",
        bad.join("\n")
    );
}

#[test]
fn the_check_finds_what_it_is_for() {
    for source in [
        "for (const x of list) f(x);",
        "for await (const x of y) z()",
        "for (const [a] of each(list)) f();",
        "f(...list)",
        "[...list]",
        "x = `a${[...list]}b`",
        "const [a, b] = list;",
        "[a, b] = [b, a]",
        "const { a: [b] } = c",
        "(([a, b]) => a)(x)",
        "f({ m([a]) { } })",
        "new Map(list)",
        "yield* list",
        "list.push(x)",
        "p?.then(f)",
        "f(')', a / b, /[/(]/, `)`); g(...x)",
        "f(a]",
    ] {
        assert_eq!(faults(source).len(), 1, "{source}: {:?}", faults(source));
    }
    let good = "/* [...a] */ '[...a]'; `[...a]`; /[...a]/; // f(...a)\n ({ ...a }); (...a) => a; f(...each(a)); \
        const [b, ...c] = each(a); a[0] = 1; new Map(); a.b[c] = 1; m(...x) { }; a == [1]; \
        class A { m(a, b = [1]) { } } for (const { 0: a } of each(b)) { } of(a); if (f([a])) { }";
    assert!(faults(good).is_empty(), "{:?}", faults(good));
}
