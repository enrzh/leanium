//! Form predicates shared by selector queries and the cascade.
use crate::{atoms as a, Atom, Document, NodeId};

fn html_tag(doc: &Document, n: NodeId) -> Option<Atom> {
    doc.tag(n).filter(|_| doc.is_html_element(n))
}

/// A control state visible to CSS.
#[derive(Clone, Copy, Debug)]
pub enum Constraint {
    /// Whether a value is required.
    Required,
    /// Whether editing is allowed.
    Writable,
    /// Whether the value satisfies its bounds.
    InRange,
    /// Whether the control passes validation.
    Valid,
    /// Whether a nonempty placeholder is shown.
    Placeholder,
}

impl Constraint {
    /// None for inapplicable states and constraints that need more information.
    pub fn test(
        self,
        doc: &Document,
        node: NodeId,
        disabled: bool,
        checked: impl Fn(NodeId) -> bool,
        url: impl Fn(&str) -> bool,
    ) -> Option<bool> {
        let tag = html_tag(doc, node);
        match self {
            Self::Required => match tag {
                Some(a::INPUT) if !Kind::of(doc, node).can_be_required() => None,
                Some(a::INPUT | a::SELECT | a::TEXTAREA) => {
                    Some(doc.attr(node, a::REQUIRED).is_some())
                }
                _ => None,
            },
            Self::Writable => Some(is_writable(doc, node, tag, disabled)),
            Self::InRange if tag == Some(a::INPUT) && is_judged(doc, node, tag, disabled) => {
                in_range(doc, node, Kind::of(doc, node))
            }
            Self::Valid if is_judged(doc, node, tag, disabled) => {
                if doc.has_custom_error(node) {
                    return Some(false);
                }
                is_valid(doc, checked, url, node, tag)
            }
            Self::Placeholder => {
                let can = tag == Some(a::TEXTAREA)
                    || tag == Some(a::INPUT)
                        && matches!(
                            Kind::of(doc, node),
                            Kind::Text | Kind::Email | Kind::Url | Kind::Number
                        );
                Some(
                    can && doc
                        .attr(node, a::PLACEHOLDER)
                        .is_some_and(|p| !p.is_empty())
                        && is_empty(doc, node, tag),
                )
            }
            _ => None,
        }
    }
}

/// The type of an `input`, as far as it matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `text`, `search`, `tel` and `password`, and what is not known.
    Text,
    Email,
    Url,
    Number,
    Range,
    Date,
    Month,
    Week,
    Time,
    DateTime,
    Checkbox,
    Radio,
    File,
    Color,
    Submit,
    /// `hidden`, `reset` and `button`.
    Other,
}

impl Kind {
    fn of(doc: &Document, node: NodeId) -> Kind {
        const ALL: &[(&str, Kind)] = &[
            ("email", Kind::Email),
            ("url", Kind::Url),
            ("number", Kind::Number),
            ("range", Kind::Range),
            ("date", Kind::Date),
            ("month", Kind::Month),
            ("week", Kind::Week),
            ("time", Kind::Time),
            ("datetime-local", Kind::DateTime),
            ("checkbox", Kind::Checkbox),
            ("radio", Kind::Radio),
            ("file", Kind::File),
            ("color", Kind::Color),
            ("submit", Kind::Submit),
            ("image", Kind::Submit),
            ("hidden", Kind::Other),
            ("reset", Kind::Other),
            ("button", Kind::Other),
        ];
        let name = doc.attr(node, a::TYPE).unwrap_or("");
        let mut all = ALL.iter();
        let found = all.find(|k| k.0.eq_ignore_ascii_case(name));
        found.map_or(Kind::Text, |k| k.1)
    }

    /// Something is typed into it.
    fn is_field(self) -> bool {
        use Kind::*;
        matches!(
            self,
            Text | Email | Url | Number | Date | Month | Week | Time | DateTime
        )
    }

    fn can_be_required(self) -> bool {
        self.is_field() || matches!(self, Kind::Checkbox | Kind::Radio | Kind::File)
    }

    /// A value as a number that grows with it.
    fn number(self, text: &str) -> Option<f64> {
        match self {
            Kind::Number | Kind::Range => number(text),
            Kind::Date => date(text),
            Kind::Month => {
                let (y, m) = text.split_once('-')?;
                Some(year(y)? * 12.0 + digits(m, 2, 1, 12)?)
            }
            Kind::Week => {
                let (y, w) = text.split_once("-W")?;
                Some(year(y)? * 54.0 + digits(w, 2, 1, 53)?)
            }
            Kind::Time => time(text),
            Kind::DateTime => {
                let (d, t) = text.split_once(['T', ' '])?;
                Some(date(d)? * 86400.0 + time(t)?)
            }
            _ => None,
        }
    }
}

/// As HTML has it, and not all that Rust takes.
fn number(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let is_part = |b: &u8| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E');
    let fits = bytes.iter().all(is_part)
        && !text.starts_with('+')
        && bytes.last().is_some_and(u8::is_ascii_digit);
    let v = text.parse::<f64>().ok().filter(|_| fits)?;
    v.is_finite().then_some(v)
}

fn digits(text: &str, count: usize, least: u32, most: u32) -> Option<f64> {
    let fits = text.len() == count && text.bytes().all(|b| b.is_ascii_digit());
    let v = text.parse::<u32>().ok().filter(|_| fits)?;
    (least..=most).contains(&v).then_some(v.into())
}

fn year(text: &str) -> Option<f64> {
    match text.len() {
        4..=6 => digits(text, text.len(), 1, 999_999),
        _ => None,
    }
}

/// Not the number of the day, but one that grows with it.
fn date(text: &str) -> Option<f64> {
    let (y, rest) = text.split_once('-')?;
    let (m, d) = rest.split_once('-')?;
    let (y, m) = (year(y)?, digits(m, 2, 1, 12)?);
    let last = match m as u32 {
        2 if y % 4.0 == 0.0 && (y % 100.0 != 0.0 || y % 400.0 == 0.0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    Some((y * 12.0 + m) * 31.0 + digits(d, 2, 1, last)?)
}

fn time(text: &str) -> Option<f64> {
    let mut parts = text.splitn(3, ':');
    let hours = digits(parts.next()?, 2, 0, 23)?;
    let minutes = digits(parts.next()?, 2, 0, 59)?;
    let seconds = match parts.next() {
        None => 0.0,
        Some(s) => {
            let (whole, part) = s.split_once('.').unwrap_or((s, "0"));
            let is_part = (1..=3).contains(&part.len());
            let part = digits(part, part.len(), 0, 999).filter(|_| is_part)?;
            let size = 10_f64.powi(s.split_once('.').map_or(1, |p| p.1.len() as i32));
            digits(whole, 2, 0, 59)? + part / size
        }
    };
    Some((hours * 60.0 + minutes) * 60.0 + seconds)
}

fn is_empty(doc: &Document, node: NodeId, tag: Option<Atom>) -> bool {
    match tag {
        Some(a::TEXTAREA) => {
            if let Some(value) = doc.typed_value(node) {
                return value.is_empty();
            }
            // The text right in it; what scripts put in elements there is none.
            let mut all = doc.children(node);
            all.all(|n| !doc.is_text(n) || doc.text(n).is_none_or(str::is_empty))
        }
        _ => doc.current_value(node).is_none_or(str::is_empty),
    }
}

fn is_writable(doc: &Document, node: NodeId, tag: Option<Atom>, disabled: bool) -> bool {
    let is_open = || doc.attr(node, a::READONLY).is_none() && !disabled;
    match tag {
        Some(a::INPUT) => return Kind::of(doc, node).is_field() && is_open(),
        Some(a::TEXTAREA) => return is_open(),
        _ => {}
    }
    for n in std::iter::once(node).chain(doc.ancestors(node)) {
        match doc.attr(n, a::CONTENTEDITABLE) {
            Some(v) if v.eq_ignore_ascii_case("false") => return false,
            Some(v) => {
                let on = ["", "true", "plaintext-only"];
                if on.iter().any(|w| v.eq_ignore_ascii_case(w)) {
                    return true;
                }
            }
            None => {}
        }
    }
    false
}

/// Whether the value of an element has to be right.
fn is_judged(doc: &Document, node: NodeId, tag: Option<Atom>, disabled: bool) -> bool {
    let readonly = || doc.attr(node, a::READONLY).is_some();
    let can = match tag {
        Some(a::INPUT) => {
            let kind = Kind::of(doc, node);
            kind != Kind::Other && !(kind.is_field() && readonly())
        }
        Some(a::TEXTAREA) => !readonly(),
        Some(a::SELECT) => true,
        Some(a::BUTTON) => !doc
            .attr(node, a::TYPE)
            .is_some_and(|t| t.eq_ignore_ascii_case("button") || t.eq_ignore_ascii_case("reset")),
        _ => false,
    };
    can && !disabled
        && !doc
            .ancestors(node)
            .any(|n| html_tag(doc, n) == Some(a::DATALIST))
}

/// Whether a value lies between `min` and `max`; `None` without those.
fn in_range(doc: &Document, node: NodeId, kind: Kind) -> Option<bool> {
    let limit = |name| doc.attr(node, name).and_then(|v| kind.number(v));
    let (mut least, mut most) = (limit(a::MIN), limit(a::MAX));
    if kind == Kind::Range {
        least = least.or(Some(0.0));
        most = most.or(Some(100.0_f64.max(least?)));
    }
    if least.is_none() && most.is_none() {
        return None;
    }
    let value = doc.current_value(node).and_then(|v| kind.number(v));
    let Some(v) = value.filter(|_| kind != Kind::Range) else {
        // A slider cannot leave its range.
        return Some(true);
    };
    let (under, over) = (least.is_some_and(|l| v < l), most.is_some_and(|m| v > m));
    Some(match (kind, least, most) {
        // Over midnight.
        (Kind::Time, Some(l), Some(m)) if m < l => !(under && over),
        _ => !(under || over),
    })
}

/// `None` if it cannot be told from the document.
fn is_valid(
    doc: &Document,
    checked: impl Fn(NodeId) -> bool,
    url: impl Fn(&str) -> bool,
    node: NodeId,
    tag: Option<Atom>,
) -> Option<bool> {
    let is_required = doc.attr(node, a::REQUIRED).is_some();
    match tag {
        Some(a::BUTTON) => return Some(true),
        Some(a::SELECT) => {
            return match is_required {
                true => has_choice(doc, checked, node),
                false => Some(true),
            }
        }
        _ => {}
    }
    let kind = match tag {
        Some(a::INPUT) => Kind::of(doc, node),
        _ => Kind::Text,
    };
    match kind {
        Kind::Checkbox | Kind::Radio if !is_required => return Some(true),
        Kind::Checkbox => return Some(checked(node)),
        // Another one of the group could be checked, and ask as well.
        Kind::Radio => return checked(node).then_some(true),
        Kind::File => return (!is_required).then_some(true),
        Kind::Color | Kind::Submit | Kind::Range | Kind::Other => return Some(true),
        _ => {}
    }
    if is_empty(doc, node, tag) {
        return Some(!is_required);
    }
    let value = doc.current_value(node).unwrap_or("");
    if kind.is_field() && !matches!(kind, Kind::Text | Kind::Email | Kind::Url) {
        // What is no such value counts as none.
        let Some(v) = kind.number(value) else {
            return Some(!is_required);
        };
        if in_range(doc, node, kind) == Some(false) {
            return Some(false);
        }
        let step = doc.attr(node, a::STEP);
        if step.is_some_and(|s| s.eq_ignore_ascii_case("any")) {
            return Some(true);
        }
        if kind != Kind::Number {
            return step.is_none().then_some(true);
        }
        let step = step.and_then(number).filter(|s| *s > 0.0).unwrap_or(1.0);
        // Steps begin at `min`, else at the value of the markup.
        let base = doc.attr(node, a::MIN).and_then(number);
        let base = base
            .or_else(|| doc.attr(node, a::VALUE).and_then(number))
            .unwrap_or(0.0);
        let steps = (v - base) / step;
        return Some((steps - steps.round()).abs() < 1e-6 * steps.abs().max(1.0));
    }
    // Whether it is too short depends on who wrote it.
    let asks_more = [a::PATTERN, a::MINLENGTH, a::MAXLENGTH];
    if asks_more.iter().any(|n| doc.attr(node, *n).is_some()) {
        return None;
    }
    Some(match kind {
        Kind::Email if doc.attr(node, a::MULTIPLE).is_some() => {
            value.split(',').all(|v| is_address(v.trim_ascii()))
        }
        Kind::Email => is_address(value.trim_ascii()),
        Kind::Url => url(value.trim_ascii()),
        _ => true,
    })
}

/// Whether something else is chosen than the first option without a value.
fn has_choice(doc: &Document, checked: impl Fn(NodeId) -> bool, select: NodeId) -> Option<bool> {
    let several = doc.attr(select, a::MULTIPLE).is_some();
    let options = || {
        let all = doc.descendants(select);
        all.filter(|n| html_tag(doc, *n) == Some(a::OPTION))
    };
    let chosen = options().filter(|n| checked(*n)).last();
    if several {
        return Some(chosen.is_some());
    }
    let Some(first) = options().next() else {
        return Some(false);
    };
    // Script wants none.
    if chosen.is_none() && doc.shows_no_option(select) {
        return Some(false);
    }
    let chosen = chosen.unwrap_or(first);
    let is_empty = match doc.attr(chosen, a::VALUE) {
        Some(v) => v.is_empty(),
        // Its text without the white space around. What is in elements in there
        // is not looked at; they count as some.
        None => doc.children(chosen).all(|n| match doc.is_text(n) {
            true => doc.text(n).is_none_or(|t| t.trim_ascii().is_empty()),
            false => !doc.is_element(n),
        }),
    };
    Some(!(chosen == first && is_empty && doc.parent(first) == Some(select)))
}

/// An e-mail address as HTML has it.
fn is_address(text: &str) -> bool {
    let Some((name, host)) = text.split_once('@') else {
        return false;
    };
    let is_letter = |b: u8| b.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&b);
    let is_label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    !name.is_empty() && name.bytes().all(is_letter) && host.split('.').all(is_label)
}

#[test]
fn validity_and_numeric_range_are_independent() {
    let mut doc = crate::parse_html(b"<input type=number min=1 value=2>", None);
    let field = doc
        .descendants(doc.root())
        .find(|&n| doc.tag(n) == Some(a::INPUT))
        .unwrap();
    let test = |doc: &Document, c: Constraint| c.test(doc, field, false, |_| false, |_| false);
    assert_eq!(test(&doc, Constraint::Valid), Some(true));
    doc.set_custom_error(field, true);
    assert_eq!(test(&doc, Constraint::Valid), Some(false));
    assert_eq!(test(&doc, Constraint::InRange), Some(true));
    doc.set_custom_error(field, false);
    doc.set_typed_value(field, Some("0")).unwrap();
    assert_eq!(test(&doc, Constraint::InRange), Some(false));
}
