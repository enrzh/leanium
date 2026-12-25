//! Whether text is a selector, and how the CSS object model writes it.
//!
//! What styles match is up to the style engine; this is for
//! `CSSStyleRule.selectorText` and for `insertRule`, which has to refuse what
//! is not one. Known here are the names that browsers know, whether or not the
//! engine does anything with them.

use std::fmt::Write;

/// How deep selectors may be in each other.
const MAX_DEPTH: usize = 32;

const PSEUDO_CLASSES: &str = " active active-view-transition any-link autofill buffering checked current default defined \
    disabled empty enabled first-child first-of-type focus focus-visible focus-within fullscreen future has-slotted \
    heading host hover in-range indeterminate invalid last-child last-of-type link local-link modal muted only-child \
    only-of-type open optional out-of-range past paused picture-in-picture placeholder-shown playing popover-open \
    read-only read-write required root scope seeking stalled target target-after target-before target-current target-within \
    user-invalid user-valid valid visited volume-locked -webkit-any-link -webkit-autofill -webkit-full-screen \
    -webkit-drag -webkit-resizer horizontal vertical decrement increment start end double-button single-button \
    no-button corner-present window-inactive ";

const PSEUDO_ELEMENTS: &str = " after backdrop before checkmark clear-icon color-swatch column cue details-content \
    field-text file-selector-button first-letter first-line grammar-error marker picker-icon placeholder reveal-icon \
    scroll-marker scroll-marker-group search-text selection slider-fill slider-thumb slider-track spelling-error \
    step-control step-up step-down target-text view-transition ";

fn listed(list: &str, name: &str) -> bool {
    list.split(' ').any(|n| !n.is_empty() && n == name)
}

/// How a list is read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Context {
    /// A rule by itself.
    Top,
    /// A rule in another one, or in `:has()`: may start with a combinator.
    Relative,
}

/// The selector list in the form of the object model, or `None` if it is
/// none.
pub(crate) fn serialize(text: &str, context: Context) -> Option<String> {
    let mut p = Parser {
        rest: text,
        too_deep: false,
    };
    let out = p.list(0, context)?;
    (p.rest.is_empty() && !p.too_deep).then_some(out)
}

struct Parser<'a> {
    rest: &'a str,
    /// [`MAX_DEPTH`] was passed. Also a forgiving list does not forgive that.
    too_deep: bool,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn eat(&mut self, c: char) -> bool {
        match self.rest.strip_prefix(c) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// Skips white space and comments; returns whether there was space.
    fn space(&mut self) -> bool {
        let mut any = false;
        loop {
            let trimmed = self
                .rest
                .trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
            any |= trimmed.len() != self.rest.len();
            self.rest = trimmed;
            let Some(comment) = trimmed.strip_prefix("/*") else {
                return any;
            };
            self.rest = comment.find("*/").map_or("", |end| &comment[end + 2..]);
        }
    }

    /// `None` if that is too deep, which is remembered.
    fn fits(&mut self, depth: usize) -> Option<()> {
        self.too_deep |= depth > MAX_DEPTH;
        (!self.too_deep).then_some(())
    }

    fn list(&mut self, depth: usize, context: Context) -> Option<String> {
        self.fits(depth)?;
        let mut out = self.complex(depth, context)?;
        while self.eat(',') {
            out.push_str(", ");
            out.push_str(&self.complex(depth, context)?);
        }
        Some(out)
    }

    /// The list of `:is()`: what is not valid in it is left out.
    fn forgiving(&mut self, depth: usize) -> Option<String> {
        self.fits(depth)?;
        let mut parts = Vec::new();
        loop {
            let before = self.rest;
            match self.complex(depth, Context::Top) {
                Some(part) if matches!(self.peek(), None | Some(',' | ')')) => parts.push(part),
                _ if self.too_deep => return None,
                _ => {
                    self.rest = before;
                    self.skip();
                }
            }
            if !self.eat(',') {
                return Some(parts.join(", "));
            }
        }
    }

    /// Goes to the next comma or closing bracket.
    fn skip(&mut self) {
        let mut open = Vec::new();
        let mut chars = self.rest.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' | '\'' => {
                    while let Some((_, s)) = chars.next() {
                        if s == '\\' {
                            chars.next();
                        } else if s == c {
                            break;
                        }
                    }
                }
                '(' => open.push(')'),
                '[' => open.push(']'),
                '{' => open.push('}'),
                ',' | ')' if open.is_empty() => {
                    self.rest = &self.rest[i..];
                    return;
                }
                c if open.last() == Some(&c) => {
                    open.pop();
                }
                _ => {}
            }
        }
        self.rest = "";
    }

    fn combinator(&mut self) -> Option<char> {
        let c = self.peek().filter(|c| matches!(c, '>' | '+' | '~'))?;
        self.eat(c);
        self.space();
        Some(c)
    }

    fn complex(&mut self, depth: usize, context: Context) -> Option<String> {
        let mut out = String::new();
        self.space();
        if context == Context::Relative {
            if let Some(c) = self.combinator() {
                let _ = write!(out, "{c} ");
            }
        }
        loop {
            let ended = self.compound(depth, &mut out)?;
            let spaced = self.space();
            match self.peek() {
                None | Some(',' | ')') => return Some(out),
                _ if ended => return None,
                Some('>' | '+' | '~') => {
                    let c = self.combinator()?;
                    let _ = write!(out, " {c} ");
                }
                Some(_) if spaced => out.push(' '),
                Some(_) => return None,
            }
        }
    }

    /// Returns whether it ends in a pseudo-element, which nothing is in.
    fn compound(&mut self, depth: usize, out: &mut String) -> Option<bool> {
        // Those of `:host()` come here without a list around.
        self.fits(depth)?;
        let start = out.len();
        let universal = self.element_name(out)?;
        let mut in_element = false;
        loop {
            match self.peek() {
                Some('&') => {
                    self.eat('&');
                    out.push('&');
                }
                Some('#') if !in_element => {
                    self.eat('#');
                    let id = self.name()?;
                    out.push('#');
                    // An id need not be an identifier only as a hash token.
                    write_ident(out, &id);
                }
                Some('.') if !in_element => {
                    self.eat('.');
                    let class = self.ident()?;
                    out.push('.');
                    write_ident(out, &class);
                }
                Some('[') if !in_element => {
                    self.eat('[');
                    self.attribute(out)?;
                }
                Some(':') => {
                    self.eat(':');
                    let element = self.eat(':');
                    in_element |= self.pseudo(depth, element, out)?;
                }
                _ => break,
            }
        }
        if out.len() == start {
            if !universal {
                return None;
            }
            out.push('*');
        }
        Some(in_element)
    }

    /// A type selector. Returns whether it was `*`, which is written only if
    /// nothing follows.
    fn element_name(&mut self, out: &mut String) -> Option<bool> {
        let mut any = self.eat('*');
        let mut name = if any { None } else { self.ident() };
        // `*|a`, `|a`; no prefix is declared, so there can be no other.
        if self.rest.starts_with('|') && !self.rest.starts_with("|=") {
            if name.is_some() {
                return None;
            }
            self.eat('|');
            if !any {
                out.push('|');
            }
            let bare = !any;
            any = self.eat('*');
            name = if any { None } else { Some(self.ident()?) };
            if bare && any {
                out.push('*');
            }
        }
        if let Some(name) = name {
            write_ident(out, &name);
        }
        Some(any)
    }

    fn attribute(&mut self, out: &mut String) -> Option<()> {
        self.space();
        out.push('[');
        if !self.rest.starts_with("*|") || self.rest.starts_with("*|=") {
            if self.eat('|') {
                // No namespace, as without a prefix.
            }
        } else {
            self.rest = &self.rest[2..];
            out.push_str("*|");
        }
        let name = self.ident()?;
        write_ident(out, &name);
        self.space();
        if self.eat(']') {
            out.push(']');
            return Some(());
        }
        if let Some(c) = self
            .peek()
            .filter(|c| matches!(c, '~' | '|' | '^' | '$' | '*'))
        {
            self.eat(c);
            out.push(c);
        }
        if !self.eat('=') {
            return None;
        }
        out.push('=');
        self.space();
        let value = match self.peek()? {
            quote @ ('"' | '\'') => {
                self.eat(quote);
                self.string(quote)?
            }
            _ => self.ident()?,
        };
        write_string(out, &value);
        self.space();
        if let Some(flag) = self.ident() {
            let flag = flag.to_ascii_lowercase();
            if flag != "i" && flag != "s" {
                return None;
            }
            out.push(' ');
            out.push_str(&flag);
            self.space();
        }
        if !self.eat(']') {
            return None;
        }
        out.push(']');
        Some(())
    }

    /// Returns whether it is a pseudo-element.
    fn pseudo(&mut self, depth: usize, element: bool, out: &mut String) -> Option<bool> {
        let name = self.ident()?.to_ascii_lowercase();
        let old = matches!(
            name.as_str(),
            "before" | "after" | "first-line" | "first-letter"
        );
        // None is what another selector could be about.
        if (element || old) && depth > 0 {
            return None;
        }
        if self.eat('(') {
            let _ = write!(out, "{}{name}(", if element { "::" } else { ":" });
            self.space();
            self.arguments(depth, element, &name, out)?;
            self.space();
            if !self.eat(')') {
                return None;
            }
            out.push(')');
            return Some(element);
        }
        if element || old {
            // Browsers take any with their own prefix.
            if !listed(PSEUDO_ELEMENTS, &name) && !name.starts_with("-webkit-") {
                return None;
            }
            out.push_str("::");
        } else {
            if !listed(PSEUDO_CLASSES, &name) {
                return None;
            }
            out.push(':');
        }
        write_ident(out, &name);
        Some(element || old)
    }

    fn arguments(
        &mut self,
        depth: usize,
        element: bool,
        name: &str,
        out: &mut String,
    ) -> Option<()> {
        match (element, name) {
            (false, "is" | "where" | "-webkit-any" | "-moz-any") => {
                out.push_str(&self.forgiving(depth + 1)?);
            }
            (false, "not") => out.push_str(&self.list(depth + 1, Context::Top)?),
            (false, "has") => {
                out.push_str(&self.list(depth + 1, Context::Relative)?);
            }
            (false, "host" | "host-context") | (true, "slotted" | "cue") => {
                self.compound(depth + 1, out)?;
            }
            (false, "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type") => {
                let end = self.rest.find([')'])?;
                let text = &self.rest[..end];
                let of = text.to_ascii_lowercase().find(" of ").map(|i| (i, i + 4));
                let (formula, rest) = match of {
                    Some((end, next)) => (&text[..end], &self.rest[next..]),
                    None => (text, &self.rest[end..]),
                };
                let (a, b) = crate::selector::an_plus_b(formula)?;
                match a {
                    0 => {}
                    1 => out.push('n'),
                    -1 => out.push_str("-n"),
                    a => {
                        let _ = write!(out, "{a}n");
                    }
                }
                let _ = match (a, b) {
                    (0, b) => write!(out, "{b}"),
                    (_, 0) => Ok(()),
                    (_, b) => write!(out, "{b:+}"),
                };
                self.rest = rest;
                if of.is_some() {
                    if !name.ends_with("child") {
                        return None;
                    }
                    out.push_str(" of ");
                    out.push_str(&self.list(depth + 1, Context::Top)?);
                }
            }
            (false, "lang") => loop {
                self.space();
                match self.peek()? {
                    quote @ ('"' | '\'') => {
                        self.eat(quote);
                        let value = self.string(quote)?;
                        write_string(out, &value);
                    }
                    _ => write_ident(out, &self.ident()?),
                }
                self.space();
                if !self.eat(',') {
                    break;
                }
                out.push_str(", ");
            },
            (false, "dir" | "state") | (true, "highlight" | "picker" | "scroll-button") => {
                let value = self.ident()?;
                write_ident(out, &value);
            }
            (false, "active-view-transition-type") | (true, "part") => {
                let mut first = true;
                while let Some(value) = self.ident() {
                    if !std::mem::take(&mut first) {
                        out.push(' ');
                    }
                    write_ident(out, &value);
                    self.space();
                    if name != "part" && self.eat(',') {
                        out.push(',');
                        self.space();
                    }
                }
                if first {
                    return None;
                }
            }
            (false, "heading") => loop {
                self.space();
                let digits = self.rest.len()
                    - self
                        .rest
                        .trim_start_matches(|c: char| c.is_ascii_digit())
                        .len();
                let level: u32 = self.rest[..digits].parse().ok()?;
                let _ = write!(out, "{level}");
                self.rest = &self.rest[digits..];
                self.space();
                if !self.eat(',') {
                    break;
                }
                out.push_str(", ");
            },
            (
                true,
                "view-transition-group"
                | "view-transition-image-pair"
                | "view-transition-old"
                | "view-transition-new"
                | "view-transition-group-children",
            ) => {
                if self.eat('*') {
                    out.push('*');
                } else if let Some(value) = self.ident() {
                    write_ident(out, &value);
                } else if !self.rest.starts_with('.') {
                    return None;
                }
                while self.eat('.') {
                    out.push('.');
                    let class = self.ident()?;
                    write_ident(out, &class);
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn ident(&mut self) -> Option<String> {
        let mut chars = self.rest.chars();
        let starts = |c: Option<char>| {
            c.is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '\\' || !c.is_ascii())
        };
        let fits = match chars.next() {
            Some('-') => {
                let next = chars.next();
                next == Some('-') || starts(next)
            }
            c => starts(c),
        };
        if fits {
            self.name()
        } else {
            None
        }
    }

    fn name(&mut self) -> Option<String> {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                self.eat(c);
                out.push(c);
            } else if c == '\\' {
                self.eat(c);
                out.push(self.escape()?);
            } else {
                break;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn string(&mut self, quote: char) -> Option<String> {
        let mut out = String::new();
        loop {
            let c = self.peek()?;
            self.eat(c);
            match c {
                '\\' if self.eat('\n') => {}
                '\\' => out.push(self.escape()?),
                '\n' => return None,
                c if c == quote => return Some(out),
                c => out.push(c),
            }
        }
    }

    /// The character after a backslash.
    fn escape(&mut self) -> Option<char> {
        let digits = self
            .rest
            .bytes()
            .take(6)
            .take_while(u8::is_ascii_hexdigit)
            .count();
        if digits == 0 {
            let c = self.peek().filter(|&c| c != '\n')?;
            self.eat(c);
            return Some(c);
        }
        let code = u32::from_str_radix(&self.rest[..digits], 16).ok()?;
        self.rest = &self.rest[digits..];
        if let Some(c) = self.peek().filter(|c| matches!(c, ' ' | '\t' | '\n')) {
            self.eat(c);
        }
        let c = char::from_u32(code).filter(|&c| c != '\0');
        Some(c.unwrap_or('\u{FFFD}'))
    }
}

/// An identifier, escaped as `CSS.escape` does it.
fn write_ident(out: &mut String, name: &str) {
    let mut before = None;
    for (i, c) in name.chars().enumerate() {
        let leading = c.is_ascii_digit() && (i == 0 || i == 1 && before == Some('-'));
        if c == '\0' {
            out.push('\u{FFFD}');
        } else if c.is_ascii_control() || leading {
            let _ = write!(out, "\\{:x} ", c as u32);
        } else if name == "-" || !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
        {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
        before = Some(c);
    }
}

fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '\0' => out.push('\u{FFFD}'),
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_ascii_control() => {
                let _ = write!(out, "\\{:x} ", c as u32);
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
    fn writes_what_is_valid() {
        for (text, wanted) in [
            ("  a  >b+ c~d   e ", "a > b + c ~ d e"),
            ("*.x, *", ".x, *"),
            ("[ foo = bar ]/* x */", "[foo=\"bar\"]"),
            ("[a='b\"c' I]", "[a=\"b\\\"c\" i]"),
            ("A:HOVER::BEFORE", "A:hover::before"),
            ("a:before", "a::before"),
            (":nth-child( odd )", ":nth-child(2n+1)"),
            (":nth-last-child(-N + 3 of a, .b)", ":nth-last-child(-n+3 of a, .b)"),
            (":is(a, :nope, b)", ":is(a, b)"),
            (":where()", ":where()"),
            (":not( a , b )", ":not(a, b)"),
            (":has(> a, + b)", ":has(> a, + b)"),
            (":lang(\"de\", en)", ":lang(\"de\", en)"),
            ("::slotted( .a:hover )::after", "::slotted(.a:hover)::after"),
            (":host(.x) b", ":host(.x) b"),
            ("&:hover &", "&:hover &"),
            (".\\31 a\\:b", ".\\31 a\\:b"),
            ("::-webkit-scrollbar-thumb:hover", "::-webkit-scrollbar-thumb:hover"),
            ("*|a, |b", "a, |b"),
            ("::part(a b)", "::part(a b)"),
        ] {
            assert_eq!(serialize(text, Context::Top).as_deref(), Some(wanted), "{text}");
        }
        assert_eq!(serialize("> a", Context::Relative).as_deref(), Some("> a"));
    }

    #[test]
    fn refuses_the_rest() {
        for text in [
            "", " ", ",", "a,", "a,,b", "> a", "a >", "a > > b", "[disabled", "[a=]", "[a=1]", "[a=b x]",
            ".1a", "#", "..", ":nope", "::nope", ":not()", ":has()", ":not(a", "a)", "a{", "x|a", "a:before.b",
            ":nth-child(n of)", ":nth-of-type(n of a)", "a b\\", "$", "::slotted", ":is", ":hover()",
            "::before(a)", ":-moz-focusring",
        ] {
            assert_eq!(serialize(text, Context::Top), None, "{text}");
        }
        let deep = format!("{}a{}", ":not(".repeat(5000), ")".repeat(5000));
        assert_eq!(serialize(&deep, Context::Top), None);
        let forgiven = format!("{}a{}", ":is(".repeat(100_000), ")".repeat(100_000));
        assert_eq!(serialize(&forgiven, Context::Top), None);
        let open = ":is(".repeat(100_000);
        assert_eq!(serialize(&open, Context::Top), None);
    }
}
