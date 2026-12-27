//! The words of a shader in GLSL ES 1.00 or 3.00, after its preprocessor has run.

use std::collections::HashMap;
use std::sync::Arc;

/// Bytes of source.
const MAX_SOURCE: usize = 256 << 10;
/// Words that a shader may have, macros replaced.
const MAX_WORDS: usize = 1 << 18;
/// Parameters of a macro. Each word of it is compared with all of them.
const MAX_PARAMS: usize = 256;
/// Macros within macros, each of which counts twice.
const MAX_DEPTH: usize = 128;

/// A word. Signs are those of [`SIGNS`].
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Name(Arc<str>),
    Int(i32),
    /// Only in GLSL ES 3.00.
    Uint(u32),
    Float(f32),
    Sign(&'static str),
    End,
}

/// A word and its line.
#[derive(Clone, Debug)]
pub struct Word {
    pub tok: Tok,
    pub line: u32,
}

/// What went wrong, with the line.
#[derive(Clone, Debug, PartialEq)]
pub struct Fault {
    pub line: u32,
    pub text: String,
}

pub fn fault<T>(line: u32, text: impl Into<String>) -> Result<T, Fault> {
    Err(Fault { line, text: text.into() })
}

/// What the preprocessor leaves.
#[derive(Debug, Default)]
pub struct Source {
    pub words: Vec<Word>,
    /// 100 or 300.
    pub version: u16,
    /// Extensions that the shader has switched on.
    pub extensions: Vec<Arc<str>>,
}

/// The longest first.
const SIGNS: &[&str] = &[
    "<<=", ">>=", "##", "++", "--", "<=", ">=", "==", "!=", "&&", "||", "^^", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<",
    ">>", "(", ")", "[", "]", "{", "}", ".", ",", ";", ":", "?", "+", "-", "*", "/", "%", "<", ">", "=", "!", "&", "|", "^", "~", "#",
];

/// Replaces comments by spaces and joins lines that end in a backslash. Lines keep their numbers.
fn without_comments(source: &str) -> Result<Vec<u8>, Fault> {
    let from = source.as_bytes();
    let mut out = Vec::with_capacity(from.len());
    let (mut i, mut line, mut owed) = (0, 1, 0);
    let at = |i: usize| from.get(i).copied().unwrap_or(0);
    while i < from.len() {
        let c = at(i);
        match c {
            b'/' if at(i + 1) == b'/' => {
                while i < from.len() && at(i) != b'\n' && at(i) != b'\r' {
                    i += 1;
                }
                continue;
            }
            b'/' if at(i + 1) == b'*' => {
                i += 2;
                while i < from.len() && !(at(i) == b'*' && at(i + 1) == b'/') {
                    if at(i) == b'\n' {
                        out.push(b'\n');
                        line += 1;
                    }
                    i += 1;
                }
                if i >= from.len() {
                    return fault(line, "a comment has no end");
                }
                out.push(b' ');
                i += 2;
                continue;
            }
            b'\\' if at(i + 1) == b'\n' || (at(i + 1) == b'\r' && at(i + 2) == b'\n') => {
                i += if at(i + 1) == b'\n' { 2 } else { 3 };
                owed += 1;
                line += 1;
                continue;
            }
            b'\r' | b'\n' => {
                i += if c == b'\r' && at(i + 1) == b'\n' { 2 } else { 1 };
                out.push(b'\n');
                line += 1;
                for _ in 0..std::mem::take(&mut owed) {
                    out.push(b'\n');
                }
                continue;
            }
            b'\t' | 0x0b | 0x0c => out.push(b' '),
            b' '..=b'~' => out.push(c),
            _ => return fault(line, "a character that a shader cannot have"),
        }
        i += 1;
    }
    Ok(out)
}

fn is_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The words of one line.
fn split(text: &[u8], line: u32, es3: bool) -> Result<Vec<Word>, Fault> {
    let mut out = Vec::new();
    let mut i = 0;
    let at = |i: usize| text.get(i).copied().unwrap_or(0);
    while i < text.len() {
        let start = i;
        let c = at(i);
        if c == b' ' {
            i += 1;
            continue;
        }
        let tok = if c.is_ascii_digit() || (c == b'.' && at(i + 1).is_ascii_digit()) {
            let hex = c == b'0' && matches!(at(i + 1), b'x' | b'X');
            let mut float = false;
            i += if hex { 2 } else { 0 };
            while i < text.len() {
                let c = at(i);
                if hex && c.is_ascii_hexdigit() || c.is_ascii_digit() {
                    i += 1;
                } else if !hex && c == b'.' {
                    float = true;
                    i += 1;
                } else if !hex && matches!(c, b'e' | b'E') {
                    float = true;
                    i += if matches!(at(i + 1), b'+' | b'-') { 2 } else { 1 };
                } else {
                    break;
                }
            }
            let word = std::str::from_utf8(text.get(start..i).unwrap_or_default()).unwrap_or_default();
            let bad = || Fault { line, text: format!("'{word}' is not a number") };
            let unsigned = es3 && !float && matches!(at(i), b'u' | b'U');
            i += usize::from(unsigned || es3 && float && matches!(at(i), b'f' | b'F'));
            if is_name(at(i)) {
                return Err(bad());
            }
            if float {
                Tok::Float(word.parse::<f32>().map_err(|_| bad())?)
            } else {
                let value = if hex {
                    u32::from_str_radix(word.get(2..).unwrap_or_default(), 16)
                } else if word.len() > 1 && word.starts_with('0') {
                    u32::from_str_radix(word, 8)
                } else {
                    word.parse::<u32>()
                };
                let value = value.map_err(|_| bad())?;
                // Larger ones keep their bits.
                if unsigned { Tok::Uint(value) } else { Tok::Int(value as i32) }
            }
        } else if is_name(c) {
            while is_name(at(i)) {
                i += 1;
            }
            let word = std::str::from_utf8(text.get(start..i).unwrap_or_default()).unwrap_or_default();
            if word.len() > 256 {
                return fault(line, "a name has more than 256 characters");
            }
            Tok::Name(word.into())
        } else {
            let rest = text.get(i..).unwrap_or_default();
            match SIGNS.iter().find(|s| rest.starts_with(s.as_bytes())) {
                Some(sign) => {
                    i += sign.len();
                    Tok::Sign(sign)
                }
                None => return fault(line, format!("'{}' has no meaning here", c as char)),
            }
        };
        out.push(Word { tok, line });
    }
    Ok(out)
}

struct Macro {
    /// `None` for one without brackets.
    params: Option<Vec<Arc<str>>>,
    body: Vec<Word>,
}

struct Pre {
    macros: HashMap<Arc<str>, Macro>,
    /// Words made so far, thrown away ones included.
    made: usize,
    /// The last word that `expand` put out is the name of a macro within itself, which stays as it is.
    is_final: bool,
}

impl Pre {
    fn count(&mut self, n: usize, line: u32) -> Result<(), Fault> {
        self.made = self.made.saturating_add(n);
        if self.made > MAX_WORDS {
            return fault(line, "the shader is too long");
        }
        Ok(())
    }

    /// Replaces macros. `within` are those that are being replaced.
    fn expand(&mut self, words: &[Word], within: &mut Vec<Arc<str>>, out: &mut Vec<Word>) -> Result<(), Fault> {
        let mut i = 0;
        // The end of what a macro became, if that is a macro whose arguments are in `words`.
        let mut again: Option<Word> = None;
        loop {
            let word = match again.take() {
                Some(word) => word,
                None => {
                    let Some(word) = words.get(i) else { break };
                    i += 1;
                    word.clone()
                }
            };
            let word = &word;
            let line = word.line;
            self.count(1, line)?;
            self.is_final = false;
            let Tok::Name(name) = &word.tok else {
                out.push(word.clone());
                continue;
            };
            if &**name == "__LINE__" {
                out.push(Word { tok: Tok::Int(line as i32), line });
                continue;
            }
            let known = self.macros.get(name).filter(|_| !within.contains(name));
            let Some(known) = known else {
                self.is_final = within.contains(name);
                out.push(word.clone());
                continue;
            };
            let body = match &known.params {
                None => known.body.clone(),
                Some(params) => {
                    if words.get(i).map(|w| &w.tok) != Some(&Tok::Sign("(")) {
                        out.push(word.clone());
                        continue;
                    }
                    i += 1;
                    let mut args: Vec<Vec<Word>> = vec![Vec::new()];
                    let mut depth = 0usize;
                    loop {
                        let Some(w) = words.get(i) else {
                            return fault(line, format!("the arguments of '{name}' have no end"));
                        };
                        i += 1;
                        match &w.tok {
                            Tok::Sign(")") if depth == 0 => break,
                            Tok::Sign(",") if depth == 0 => {
                                args.push(Vec::new());
                                continue;
                            }
                            Tok::Sign("(") => depth += 1,
                            Tok::Sign(")") => depth -= 1,
                            _ => {}
                        }
                        if let Some(last) = args.last_mut() {
                            last.push(w.clone());
                        }
                    }
                    if params.is_empty() && args.len() == 1 && args[0].is_empty() {
                        args.clear();
                    }
                    if args.len() != params.len() {
                        return fault(line, format!("'{name}' takes {} arguments", params.len()));
                    }
                    let (params, body) = (params.clone(), known.body.clone());
                    let mut done = Vec::new();
                    for arg in &args {
                        let mut one = Vec::new();
                        self.deeper(arg, within, &mut one, line)?;
                        done.push(one);
                    }
                    let mut filled = Vec::new();
                    for w in &body {
                        let place = match &w.tok {
                            Tok::Name(n) => params.iter().position(|p| p == n),
                            _ => None,
                        };
                        match place.and_then(|p| done.get(p)) {
                            Some(arg) => {
                                self.count(arg.len(), line)?;
                                filled.extend(arg.iter().cloned());
                            }
                            None => filled.push(w.clone()),
                        }
                    }
                    filled
                }
            };
            let body: Vec<Word> = body.into_iter().map(|w| Word { tok: w.tok, line }).collect();
            let before = out.len();
            within.push(name.clone());
            let done = self.deeper(&body, within, out, line);
            within.pop();
            done?;
            // Its last word may take the brackets that come after it. Each time some of `words` go, so this has an end.
            let has_brackets = words.get(i).map(|w| &w.tok) == Some(&Tok::Sign("("));
            if out.len() > before && has_brackets && !self.is_final {
                let is_open = |w: &Word| matches!(&w.tok, Tok::Name(n) if self.macros.get(n).is_some_and(|m| m.params.is_some()));
                if out.last().is_some_and(is_open) {
                    again = out.pop();
                }
            }
        }
        Ok(())
    }

    fn deeper(&mut self, words: &[Word], within: &mut Vec<Arc<str>>, out: &mut Vec<Word>, line: u32) -> Result<(), Fault> {
        if within.len() >= MAX_DEPTH {
            return fault(line, "too many macros within macros");
        }
        // Counts arguments within arguments, too.
        within.push("".into());
        let done = self.expand(words, within, out);
        within.pop();
        done
    }

    /// The value of `#if`.
    fn condition(&mut self, words: &[Word], line: u32) -> Result<bool, Fault> {
        let mut plain = Vec::new();
        let mut i = 0;
        while let Some(w) = words.get(i) {
            i += 1;
            if w.tok != Tok::Name("defined".into()) {
                plain.push(w.clone());
                continue;
            }
            let brackets = words.get(i).map(|w| &w.tok) == Some(&Tok::Sign("("));
            i += usize::from(brackets);
            let Some(Tok::Name(name)) = words.get(i).map(|w| &w.tok) else {
                return fault(line, "'defined' wants a name");
            };
            i += 1;
            if brackets {
                if words.get(i).map(|w| &w.tok) != Some(&Tok::Sign(")")) {
                    return fault(line, "')' is missing");
                }
                i += 1;
            }
            plain.push(Word { tok: Tok::Int(self.macros.contains_key(name).into()), line });
        }
        let mut out = Vec::new();
        self.expand(&plain, &mut Vec::new(), &mut out)?;
        let mut sum = Sum { words: &out, at: 0, line, counts: true };
        let value = sum.level(0, 0)?;
        if sum.at < out.len() {
            return fault(line, "the condition goes on after its end");
        }
        Ok(value != 0)
    }
}

/// Works out the numbers of `#if`.
struct Sum<'a> {
    words: &'a [Word],
    at: usize,
    line: u32,
    /// Whether the value matters. What is on the right of `0 &&` or `1 ||` only has to be well formed.
    counts: bool,
}

const LEVELS: &[&[&str]] =
    &[&["||"], &["&&"], &["|"], &["^"], &["&"], &["==", "!="], &["<", ">", "<=", ">="], &["<<", ">>"], &["+", "-"], &["*", "/", "%"]];

impl Sum<'_> {
    fn level(&mut self, level: usize, depth: usize) -> Result<i64, Fault> {
        let Some(signs) = LEVELS.get(level) else { return self.one(depth) };
        let mut a = self.level(level + 1, depth)?;
        while let Some(Tok::Sign(sign)) = self.words.get(self.at).map(|w| &w.tok) {
            if !signs.contains(sign) {
                break;
            }
            self.at += 1;
            let counts = self.counts;
            self.counts &= !(*sign == "&&" && a == 0 || *sign == "||" && a != 0);
            let b = self.level(level + 1, depth);
            self.counts = counts;
            let b = b?;
            a = match *sign {
                "||" => (a != 0 || b != 0).into(),
                "&&" => (a != 0 && b != 0).into(),
                "|" => a | b,
                "^" => a ^ b,
                "&" => a & b,
                "==" => (a == b).into(),
                "!=" => (a != b).into(),
                "<" => (a < b).into(),
                ">" => (a > b).into(),
                "<=" => (a <= b).into(),
                ">=" => (a >= b).into(),
                "<<" => a.wrapping_shl(b as u32),
                ">>" => a.wrapping_shr(b as u32),
                "+" => a.wrapping_add(b),
                "-" => a.wrapping_sub(b),
                "*" => a.wrapping_mul(b),
                _ if b == 0 && !self.counts => 0,
                _ if b == 0 => return fault(self.line, "a division by zero"),
                "/" => a.wrapping_div(b),
                _ => a.wrapping_rem(b),
            };
            // As 32 bits have it.
            a = i64::from(a as i32);
        }
        Ok(a)
    }

    fn one(&mut self, depth: usize) -> Result<i64, Fault> {
        if depth > 64 {
            return fault(self.line, "the condition is too deep");
        }
        let tok = self.words.get(self.at).map(|w| w.tok.clone());
        self.at += 1;
        match tok {
            Some(Tok::Int(v)) => Ok(v.into()),
            Some(Tok::Uint(v)) => Ok((v as i32).into()),
            Some(Tok::Sign("-")) => Ok(self.one(depth + 1)?.wrapping_neg()),
            Some(Tok::Sign("+")) => self.one(depth + 1),
            Some(Tok::Sign("!")) => Ok((self.one(depth + 1)? == 0).into()),
            Some(Tok::Sign("~")) => Ok(!self.one(depth + 1)?),
            Some(Tok::Sign("(")) => {
                let v = self.level(0, depth + 1)?;
                if self.words.get(self.at).map(|w| &w.tok) != Some(&Tok::Sign(")")) {
                    return fault(self.line, "')' is missing");
                }
                self.at += 1;
                Ok(v)
            }
            Some(Tok::Name(_)) if !self.counts => Ok(0),
            Some(Tok::Name(name)) => fault(self.line, format!("'{name}' is not defined")),
            _ => fault(self.line, "the condition is not complete"),
        }
    }
}

/// One `#if`.
struct Branch {
    /// What is around it is in use.
    outer: bool,
    /// One of its parts was in use.
    taken: bool,
    now: bool,
    last: bool,
}

/// Reads a shader. `known` are the extensions that the context has switched on, `newest` is the highest version that it takes.
pub fn read(source: &str, known: &[&str], newest: u16) -> Result<Source, Fault> {
    if source.len() > MAX_SOURCE {
        return fault(0, "the shader is too long");
    }
    let text = without_comments(source)?;
    let mut pre = Pre { macros: HashMap::new(), made: 0, is_final: false };
    let number = |v| Macro { params: None, body: vec![Word { tok: Tok::Int(v), line: 0 }] };
    for (name, v) in [("GL_ES", 1), ("__VERSION__", 100), ("__FILE__", 0), ("GL_FRAGMENT_PRECISION_HIGH", 1)] {
        pre.macros.insert(name.into(), number(v));
    }
    for name in known {
        pre.macros.insert((*name).into(), number(1));
    }
    let mut out = Source { version: 100, ..Source::default() };
    let mut branches: Vec<Branch> = Vec::new();
    // Lines without a `#`, as the arguments of a macro can go over several.
    let mut waiting: Vec<Word> = Vec::new();
    let mut first = true;
    for (i, row) in text.split(|c| *c == b'\n').enumerate() {
        let line = i as u32 + 1;
        let on = branches.last().is_none_or(|b| b.outer && b.now);
        let is_order = row.iter().find(|c| **c != b' ') == Some(&b'#');
        if !is_order {
            if on {
                let words = split(row, line, out.version == 300)?;
                first &= words.is_empty();
                pre.count(words.len(), line)?;
                waiting.extend(words);
            }
            continue;
        }
        pre.expand(&std::mem::take(&mut waiting), &mut Vec::new(), &mut out.words)?;
        let words = match split(row, line, out.version == 300) {
            Ok(words) => words,
            Err(e) if on => return Err(e),
            // What is left out need not make sense.
            Err(_) => continue,
        };
        let is_first = std::mem::replace(&mut first, false);
        let Some(Tok::Name(order)) = words.get(1).map(|w| w.tok.clone()) else {
            if words.len() > 1 && on {
                return fault(line, "an order without a name");
            }
            continue;
        };
        let rest = words.get(2..).unwrap_or_default();
        let name = || match rest.first().map(|w| &w.tok) {
            Some(Tok::Name(name)) => Ok(name.clone()),
            _ => fault(line, format!("#{order} wants a name")),
        };
        match &*order {
            "if" | "ifdef" | "ifndef" => {
                let now = on
                    && match &*order {
                        "if" => pre.condition(rest, line)?,
                        "ifdef" => pre.macros.contains_key(&name()?),
                        _ => !pre.macros.contains_key(&name()?),
                    };
                if branches.len() > 64 {
                    return fault(line, "too many #if within each other");
                }
                branches.push(Branch { outer: on, taken: now, now, last: false });
            }
            "elif" | "else" => {
                let Some(b) = branches.last_mut().filter(|b| !b.last) else {
                    return fault(line, format!("#{order} without #if"));
                };
                b.last = &*order == "else";
                b.now = b.outer && !b.taken && (b.last || pre.condition(rest, line)?);
                b.taken |= b.now;
            }
            "endif" => {
                if branches.pop().is_none() {
                    return fault(line, "#endif without #if");
                }
            }
            _ if !on => {}
            "define" => {
                let name = name()?;
                if name.starts_with("GL_") || name.contains("__") && pre.macros.contains_key(&name) {
                    return fault(line, format!("'{name}' cannot be defined"));
                }
                // A bracket right after the name begins parameters.
                let touches = {
                    let text = String::from_utf8_lossy(row);
                    let after = text.split_once("define").map_or("", |t| t.1).trim_start();
                    after.get(name.len()..).is_some_and(|t| t.starts_with('('))
                };
                let mut body = rest.get(1..).unwrap_or_default();
                let mut params = None;
                if touches {
                    let end = body.iter().position(|w| w.tok == Tok::Sign(")"));
                    let Some(end) = end else { return fault(line, "')' is missing") };
                    if end > 2 * MAX_PARAMS {
                        return fault(line, "the macro has too many parameters");
                    }
                    let mut names = Vec::new();
                    for (i, w) in body[1..end].iter().enumerate() {
                        match &w.tok {
                            Tok::Name(n) if i % 2 == 0 && !names.contains(n) => names.push(n.clone()),
                            Tok::Sign(",") if i % 2 == 1 => {}
                            _ => return fault(line, "the parameters of the macro make no sense"),
                        }
                    }
                    params = Some(names);
                    body = &body[end + 1..];
                }
                if pre.macros.len() > 4096 {
                    return fault(line, "too many macros");
                }
                pre.macros.insert(name, Macro { params, body: body.to_vec() });
            }
            "undef" => {
                let name = name()?;
                pre.macros.remove(&name);
            }
            "error" => {
                let said: Vec<String> = rest.iter().map(|w| show(&w.tok)).collect();
                return fault(line, format!("#error {}", said.join(" ")));
            }
            "pragma" | "line" => {}
            "version" => {
                let version = match rest {
                    [Word { tok: Tok::Int(100), .. }] => 100,
                    [Word { tok: Tok::Int(300), .. }, Word { tok: Tok::Name(es), .. }] if &**es == "es" => 300,
                    _ => 0,
                };
                if !is_first || version == 0 || version > newest {
                    return fault(line, "this version is not supported, or it does not stand at the very start");
                }
                out.version = version;
                pre.macros.insert("__VERSION__".into(), number(version.into()));
            }
            "extension" => {
                let name = name()?;
                let how = match rest.get(2).map(|w| &w.tok) {
                    Some(Tok::Name(how)) => how.clone(),
                    _ => return fault(line, "#extension wants a name, ':' and what to do"),
                };
                let has = known.contains(&&*name);
                match &*how {
                    "require" if !has => return fault(line, format!("the extension '{name}' is not supported")),
                    "require" | "enable" | "warn" if has => out.extensions.push(name),
                    "disable" => out.extensions.retain(|e| *e != name),
                    _ => {}
                }
            }
            _ => return fault(line, format!("#{order} is not known")),
        }
    }
    if !branches.is_empty() {
        return fault(0, "#endif is missing");
    }
    pre.expand(&waiting, &mut Vec::new(), &mut out.words)?;
    let line = out.words.last().map_or(1, |w| w.line);
    out.words.push(Word { tok: Tok::End, line });
    Ok(out)
}

/// A word as the shader has it.
pub fn show(tok: &Tok) -> String {
    match tok {
        Tok::Name(n) => n.to_string(),
        Tok::Int(v) => v.to_string(),
        Tok::Uint(v) => format!("{v}u"),
        Tok::Float(v) => format!("{v:?}"),
        Tok::Sign(s) => (*s).to_owned(),
        Tok::End => "the end of the shader".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(source: &str) -> String {
        match read(source, &["GL_OES_standard_derivatives"], 300) {
            Ok(s) => s.words[..s.words.len() - 1].iter().map(|w| show(&w.tok)).collect::<Vec<_>>().join(" "),
            Err(e) => format!("{}: {}", e.line, e.text),
        }
    }

    #[test]
    fn words_and_numbers() {
        assert_eq!(text("a+=1.5e2; // no\nb /* x\n y */ <= .5"), "a += 150.0 ; b <= 0.5");
        assert_eq!(text("0x10 010 7"), "16 8 7");
        assert_eq!(text("a\n\n1x"), "3: '1' is not a number");
        assert_eq!(text("a \u{e4}"), "1: a character that a shader cannot have");
        assert_eq!(text("/* a"), "1: a comment has no end");
    }

    #[test]
    fn the_newer_version_has_more_numbers() {
        assert_eq!(text("#version 300 es\n1u 0xffffffffu 1.5f __VERSION__"), "1u 4294967295u 1.5 300");
        assert_eq!(text("1u"), "1: '1' is not a number");
        let old = "1: this version is not supported, or it does not stand at the very start";
        assert_eq!(text("#version 300"), old);
        assert_eq!(text("#version 310 es"), old);
        assert_eq!(read("#version 300 es\n", &[], 100).unwrap_err().text, &old[3..]);
    }

    #[test]
    fn macros() {
        assert_eq!(text("#define N 3\n#define F(a, b) (a*b)\nN F(N,\n (1,2))"), "3 ( 3 * ( 1 , 2 ) )");
        assert_eq!(text("#define A B\n#define B A\nA"), "A");
        assert_eq!(text("#define A (1)\nA"), "( 1 )");
        assert_eq!(text("#if defined(GL_ES) && __VERSION__ == 100\na\n#else\n'\n#endif"), "a");
        assert_eq!(text("#if 0\n#if 1\na\n#endif\n#elif 1\nb\n#else\nc\n#endif"), "b");
        assert_eq!(text("#error no way"), "1: #error no way");
        assert_eq!(text("#if 1"), "0: #endif is missing");
        assert_eq!(text("#extension GL_X : require"), "1: the extension 'GL_X' is not supported");
    }

    #[test]
    fn what_a_macro_becomes_can_take_the_brackets_after_it() {
        let with = |rest: &str| text(&format!("#define F(x) ((x) + 1)\n#define G F\n#define H G\n#define I(x) x F\n{rest}"));
        assert_eq!(with("G(2)"), "( ( 2 ) + 1 )");
        assert_eq!(with("H\n(2) H"), "( ( 2 ) + 1 ) F");
        assert_eq!(with("I(7)(G(3))"), "7 ( ( ( ( 3 ) + 1 ) ) + 1 )");
        // A macro within itself stays.
        assert_eq!(text("#define F(x) x F\nF(1)(2)"), "1 F ( 2 )");
        assert_eq!(text("#define F(x) G\n#define G F\nG(1)(2)(3)"), "F ( 2 ) ( 3 )");
        assert_eq!(text("#define E\nE(2)"), "( 2 )");
    }

    #[test]
    fn a_condition_stops_where_its_value_is_known() {
        let is = |c: &str| text(&format!("#if {c}\na\n#else\nb\n#endif"));
        assert_eq!(is("0 && (1 / 0)"), "b");
        assert_eq!(is("-1 || NONE % 0 == NONE"), "a");
        assert_eq!(is("0 && (1 || 1 / 0) || 1"), "a");
        assert_eq!(is("1 && 1 / 0"), "1: a division by zero");
        assert_eq!(is("0 || NONE"), "1: 'NONE' is not defined");
        assert_eq!(is("(0 && 1 / 0) + 1 / 0"), "1: a division by zero");
        assert_eq!(is("0 && ("), "1: the condition is not complete");
    }

    #[test]
    fn a_macro_has_a_limit_of_parameters() {
        let with = |n: usize| {
            let names: Vec<String> = (0..n).map(|i| format!("p{i}")).collect();
            format!("#define F({}) p0\nF({})", names.join(","), vec!["7"; n].join(","))
        };
        assert_eq!(text(&with(256)), "7");
        assert_eq!(text(&with(257)), "1: the macro has too many parameters");
    }

    #[test]
    fn a_macro_cannot_grow_without_end() {
        let mut source = String::from("#define a0 x x\n");
        for i in 1..31 {
            source += &format!("#define a{i} a{0} a{0}\n", i - 1);
        }
        source += "a30";
        assert!(text(&source).ends_with("the shader is too long") || text(&source).ends_with("too many macros within macros"));
    }
}
