//! Reads JSON that a stranger has written: manifests of extensions, and what they store and say.
//!
//! Limits on depth and on the number of values keep what comes out in proportion.

/// Values in one text.
const MAX_VALUES: usize = 200_000;
const MAX_DEPTH: usize = 64;

/// A value.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    /// `null`
    Null,
    /// `true` or `false`
    Bool(bool),
    /// Any number.
    Number(f64),
    /// Text. Halves of a pair that stand alone become U+FFFD.
    Text(String),
    /// A list.
    List(Vec<Json>),
    /// An object, in the order of the text. Of two with the same name, the last counts.
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Reads a text that is one value and nothing else.
    pub fn parse(text: &str) -> Option<Json> {
        Reader { bytes: text.as_bytes(), text, at: 0, left: MAX_VALUES, comments: false }.whole()
    }

    /// The same for a text of our own, which may have so many values.
    pub fn parse_own(text: &str, most: usize) -> Option<Json> {
        Reader { bytes: text.as_bytes(), text, at: 0, left: most, comments: false }.whole()
    }

    /// How many values it consists of, as they are counted when it is read.
    pub fn count(&self) -> usize {
        1 + match self {
            Json::List(all) => all.iter().map(Json::count).sum(),
            Json::Object(all) => all.iter().map(|(_, v)| v.count()).sum(),
            _ => 0,
        }
    }

    /// The same for a manifest, which may have comments that begin with `//`.
    pub fn parse_with_comments(text: &str) -> Option<Json> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        Reader { bytes: text.as_bytes(), text, at: 0, left: MAX_VALUES, comments: true }.whole()
    }

    /// A member of an object.
    pub fn get(&self, name: &str) -> Option<&Json> {
        self.members().iter().rev().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    /// Its text, if it is one.
    pub fn text(&self) -> Option<&str> {
        match self {
            Json::Text(t) => Some(t),
            _ => None,
        }
    }

    /// The number, if it is one.
    pub fn number(&self) -> Option<f64> {
        match self {
            Json::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// Whether it is `true`.
    pub fn is_true(&self) -> bool {
        *self == Json::Bool(true)
    }

    /// Its items; none if it is no list.
    pub fn items(&self) -> &[Json] {
        match self {
            Json::List(all) => all,
            _ => &[],
        }
    }

    /// Its members; none if it is no object.
    pub fn members(&self) -> &[(String, Json)] {
        match self {
            Json::Object(all) => all,
            _ => &[],
        }
    }

    /// The texts in a member that is a list.
    pub fn texts(&self, name: &str) -> Vec<String> {
        let all = self.get(name).map(Json::items).unwrap_or_default();
        all.iter().filter_map(|t| t.text().map(str::to_owned)).collect()
    }

    /// Bytes after escaping, without allocating a second copy.
    pub(super) fn written_len(&self) -> usize {
        match self {
            Json::Text(t) => quoted_len(t),
            Json::List(a) => 2 + a.len().saturating_sub(1) + a.iter().map(Json::written_len).sum::<usize>(),
            Json::Object(a) => 2 + a.len().saturating_sub(1) + a.iter().map(|(k, v)| quoted_len(k) + 1 + v.written_len()).sum::<usize>(),
            _ => self.write().len(),
        }
    }

    /// Writes it as text that is safe in a script as well.
    pub fn write(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(n) if n.is_finite() => out.push_str(&n.to_string()),
            Json::Number(_) => out.push_str("null"),
            Json::Text(t) => quote(t, out),
            Json::List(all) => {
                out.push('[');
                for (i, v) in all.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write_to(out);
                }
                out.push(']');
            }
            Json::Object(all) => {
                out.push('{');
                for (i, (name, v)) in all.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    quote(name, out);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

pub(super) fn quoted_len(text: &str) -> usize {
    2 + text.chars().map(|c| match c {
        '"' | '\\' | '\n' => 2,
        '<' | '\u{2028}' | '\u{2029}' | '\0'..='\x1f' | '\x7f' => 6,
        c => c.len_utf8(),
    }).sum::<usize>()
}

/// Adds a text with its quotes.
pub fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '<' | '\u{2028}' | '\u{2029}' | '\0'..='\x1f' | '\x7f' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Reader<'a> {
    bytes: &'a [u8],
    text: &'a str,
    at: usize,
    left: usize,
    comments: bool,
}

impl Reader<'_> {
    fn whole(&mut self) -> Option<Json> {
        let value = self.value(0)?;
        self.space();
        (self.at == self.bytes.len()).then_some(value)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn is_at(&self, text: &[u8]) -> bool {
        self.bytes.get(self.at..).is_some_and(|rest| rest.starts_with(text))
    }

    fn space(&mut self) {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                self.at += 1;
            }
            if !self.comments || !self.is_at(b"//") {
                return;
            }
            while self.peek().is_some_and(|b| b != b'\n') {
                self.at += 1;
            }
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.space();
        let is = self.peek() == Some(byte);
        self.at += usize::from(is);
        is
    }

    fn word(&mut self, word: &str, value: Json) -> Option<Json> {
        let is = self.is_at(word.as_bytes());
        self.at += word.len();
        is.then_some(value)
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        self.left = self.left.checked_sub(1)?;
        if depth > MAX_DEPTH {
            return None;
        }
        self.space();
        match self.peek()? {
            b'n' => self.word("null", Json::Null),
            b't' => self.word("true", Json::Bool(true)),
            b'f' => self.word("false", Json::Bool(false)),
            b'"' => self.string().map(Json::Text),
            b'[' => {
                self.at += 1;
                let mut all = Vec::new();
                if self.eat(b']') {
                    return Some(Json::List(all));
                }
                loop {
                    all.push(self.value(depth + 1)?);
                    if self.eat(b']') {
                        return Some(Json::List(all));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b'{' => {
                self.at += 1;
                let mut all = Vec::new();
                if self.eat(b'}') {
                    return Some(Json::Object(all));
                }
                loop {
                    self.space();
                    let name = self.string()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    all.push((name, self.value(depth + 1)?));
                    if self.eat(b'}') {
                        return Some(Json::Object(all));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            _ => self.number(),
        }
    }

    fn number(&mut self) -> Option<Json> {
        let from = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')) {
            self.at += 1;
        }
        let text = self.text.get(from..self.at)?;
        let digits = text.strip_prefix('-').unwrap_or(text).as_bytes();
        // What Rust reads but JSON does not have.
        let zero = digits.first() == Some(&b'0') && digits.get(1).is_some_and(u8::is_ascii_digit);
        let odd = zero || !digits.first()?.is_ascii_digit() || text.ends_with('.') || text.contains(".e") || text.contains(".E");
        text.parse().ok().filter(|n: &f64| !odd && n.is_finite()).map(Json::Number)
    }

    fn hex(&mut self) -> Option<u32> {
        let digits = self.text.get(self.at..self.at + 4)?;
        self.at += 4;
        digits.bytes().all(|b| b.is_ascii_hexdigit()).then(|| u32::from_str_radix(digits, 16).ok())?
    }

    fn string(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.at += 1;
        let mut out = String::new();
        loop {
            let from = self.at;
            while self.peek().is_some_and(|b| !matches!(b, b'"' | b'\\' | 0..=0x1f)) {
                self.at += 1;
            }
            out.push_str(self.text.get(from..self.at)?);
            let end = self.peek()?;
            self.at += 1;
            match end {
                b'"' => return Some(out),
                b'\\' => {}
                _ => return None,
            }
            let kind = self.peek()?;
            self.at += 1;
            out.push(match kind {
                b'"' | b'\\' | b'/' => char::from(kind),
                b'b' => '\x08',
                b'f' => '\x0c',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'u' => {
                    let first = self.hex()?;
                    let mut code = first;
                    if (0xd800..0xdc00).contains(&first) && self.is_at(b"\\u") {
                        let back = self.at;
                        self.at += 2;
                        let second = self.hex()?;
                        if (0xdc00..0xe000).contains(&second) {
                            code = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                        } else {
                            self.at = back;
                        }
                    }
                    char::from_u32(code).unwrap_or('\u{fffd}')
                }
                _ => return None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A letter by its number, as JSON has it.
    fn escape(code: &str) -> String {
        ["\\", "u", code].concat()
    }

    #[test]
    fn what_is_written_is_read_again() {
        let letters = [escape("00e4"), escape("d83d"), escape("de00")].concat();
        let text = format!("{{\"a\":[1,-2.5,1e3,true,false,null],\"b\":{{\"c\":\"{letters}\\n\\\"\\\\\\/\"}},\"d\":\"\"}}");
        let json = Json::parse(&text).unwrap();
        assert_eq!(json.get("b").unwrap().get("c").unwrap().text(), Some("\u{e4}\u{1f600}\n\"\\/"));
        assert_eq!(json.get("a").unwrap().items()[2].number(), Some(1000.0));
        assert_eq!(json.written_len(), json.write().len());
        assert_eq!(Json::parse(&json.write()), Some(json));
        assert_eq!(Json::Text("</script>\u{2028}".into()).write(), format!("\"{}/script>{}\"", escape("003c"), escape("2028")));
    }

    #[test]
    fn what_is_no_json_is_refused() {
        let cut = format!("\"{}", escape("d8"));
        let wide = format!("\"{}", escape("00\u{e4}"));
        for bad in ["", "{", "[1,]", "{\"a\"}", "{a:1}", "01", "1.", ".5", "+1", "tru", "\"\n\"", "\"\\x\"", &cut, "1 2", "// x\n1", "nul", "[1", "-", &wide] {
            assert_eq!(Json::parse(bad), None, "{bad}");
        }
        assert_eq!(Json::parse(&format!("\"{}x\"", escape("d800"))).unwrap().text(), Some("\u{fffd}x"));
        assert_eq!(Json::parse(&"[".repeat(100_000)), None);
        assert_eq!(Json::parse(&format!("[{}1]", "1,".repeat(MAX_VALUES))), None);
        assert_eq!(Json::parse_with_comments("\u{feff}// x\n[1, // y\n2]").unwrap().items().len(), 2);
    }
}
