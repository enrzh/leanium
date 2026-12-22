//! A minimal JSON object writer (no serde).

use std::fmt::Write;

/// Builds one JSON object. Keys are written in insertion order.
#[derive(Default)]
pub struct JsonObject {
    out: String,
}

impl JsonObject {
    /// An empty object.
    pub fn new() -> Self {
        Self::default()
    }

    fn key(&mut self, key: &str) {
        if !self.out.is_empty() {
            self.out.push(',');
        }
        write_string(&mut self.out, key);
        self.out.push(':');
    }

    /// An unsigned integer.
    pub fn uint(mut self, key: &str, v: u64) -> Self {
        self.key(key);
        let _ = write!(self.out, "{v}");
        self
    }

    /// A number with three decimals (times in ms).
    pub fn float(mut self, key: &str, v: f64) -> Self {
        self.key(key);
        if v.is_finite() {
            let _ = write!(self.out, "{v:.3}");
        } else {
            self.out.push_str("null");
        }
        self
    }

    /// A boolean.
    pub fn boolean(mut self, key: &str, v: bool) -> Self {
        self.key(key);
        self.out.push_str(if v { "true" } else { "false" });
        self
    }

    /// A string.
    pub fn string(mut self, key: &str, v: &str) -> Self {
        self.key(key);
        write_string(&mut self.out, v);
        self
    }

    /// An integer or `null`.
    pub fn opt_uint(mut self, key: &str, v: Option<u64>) -> Self {
        self.key(key);
        match v {
            Some(v) => {
                let _ = write!(self.out, "{v}");
            }
            None => self.out.push_str("null"),
        }
        self
    }

    /// A nested object.
    pub fn object(mut self, key: &str, v: JsonObject) -> Self {
        self.key(key);
        self.out.push_str(&v.finish());
        self
    }

    /// The finished text.
    pub fn finish(self) -> String {
        format!("{{{}}}", self.out)
    }
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_objects() {
        let j = JsonObject::new()
            .uint("a", 1)
            .float("b", 1.5)
            .string("c", "q\"\n\u{1}")
            .boolean("d", true)
            .opt_uint("e", None)
            .object("f", JsonObject::new().uint("x", 2))
            .finish();
        assert_eq!(j, r#"{"a":1,"b":1.500,"c":"q\"\n\u0001","d":true,"e":null,"f":{"x":2}}"#);
        assert_eq!(JsonObject::new().finish(), "{}");
    }
}
