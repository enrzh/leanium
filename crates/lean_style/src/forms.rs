//! Pseudo-classes of form controls that show in the document: what a control
//! asks for, and whether its value is right. The value is the `value`
//! attribute, or the text of a `textarea`.
//!
//! Where that is not enough to know, neither of two opposite pseudo-classes
//! matches: a `pattern`, a group of radio buttons that asks for one of them,
//! `form` and `fieldset`.

use lean_dom::{atoms as a, Atom, Document, NodeId};

use crate::state::{html_tag, is_disabled, ElementState, ElementStates};

/// What a pseudo-class of a form control asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FormState {
    /// `:required`, or `:optional` if false.
    Required(bool),
    /// `:read-write`, or `:read-only` if false.
    Writable(bool),
    /// `:placeholder-shown`.
    PlaceholderShown,
    /// `:indeterminate`.
    Indeterminate,
    /// `:default`.
    Default,
    /// `:in-range`, or `:out-of-range` if false.
    InRange(bool),
    /// `:valid`, or `:invalid` if false.
    Valid(bool),
}

impl FormState {
    pub fn from_name(name: &str) -> Option<FormState> {
        use FormState::*;
        const ALL: &[(&str, FormState)] = &[
            ("required", Required(true)),
            ("optional", Required(false)),
            ("read-write", Writable(true)),
            ("read-only", Writable(false)),
            ("placeholder-shown", PlaceholderShown),
            ("indeterminate", Indeterminate),
            ("default", Default),
            ("in-range", InRange(true)),
            ("out-of-range", InRange(false)),
            ("valid", Valid(true)),
            ("invalid", Valid(false)),
        ];
        let mut all = ALL.iter();
        all.find(|s| s.0.eq_ignore_ascii_case(name)).map(|s| s.1)
    }

    /// The attributes of the control that it depends on.
    pub fn attributes(self) -> &'static [&'static str] {
        match self {
            FormState::Required(_) => &["type", "required"],
            FormState::Writable(_) => &["type", "readonly"],
            FormState::PlaceholderShown => &["type", "placeholder", "value"],
            FormState::Indeterminate => &["type", "value"],
            FormState::Default => &["type", "checked", "selected"],
            FormState::InRange(_) => &["type", "value", "min", "max", "readonly"],
            FormState::Valid(_) => &[
                "type",
                "value",
                "min",
                "max",
                "readonly",
                "required",
                "step",
                "pattern",
                "minlength",
                "maxlength",
                "multiple",
                "checked",
            ],
        }
    }

    /// Whether an element around it that is disabled matters.
    pub fn asks_disabled(self) -> bool {
        use FormState::*;
        matches!(self, Writable(_) | InRange(_) | Valid(_))
    }

    /// Whether what is inside of the control matters.
    pub fn asks_content(self) -> bool {
        matches!(self, FormState::PlaceholderShown | FormState::Valid(_))
    }

    /// The other states it depends on.
    pub fn states(self) -> ElementState {
        match self {
            FormState::Indeterminate => ElementState::INDETERMINATE,
            FormState::Valid(_) => ElementState::CHECKED | ElementState::UNCHECKED,
            _ => ElementState::NONE,
        }
    }

    /// Whether the whole value of this element may have to be read, or all that
    /// is in it, so that the answer is worth remembering.
    pub fn is_costly(self, doc: &Document, node: NodeId) -> bool {
        use FormState::*;
        matches!(self, PlaceholderShown | InRange(_) | Valid(_))
            && matches!(
                html_tag(doc, node),
                Some(a::INPUT | a::SELECT | a::TEXTAREA | a::BUTTON)
            )
    }

    pub fn holds(self, doc: &Document, states: &ElementStates, node: NodeId) -> bool {
        #[cfg(test)]
        tests::READ.set(tests::READ.get() + 1);

        if !doc.is_html_element(node) {
            return false;
        }
        let tag = html_tag(doc, node);
        let has = |name: Atom| doc.attr(node, name).is_some();
        match self {
            FormState::Required(on) => {
                let can = match tag {
                    Some(a::INPUT) => Kind::of(doc, node).can_be_required(),
                    Some(a::SELECT | a::TEXTAREA) => true,
                    _ => false,
                };
                can && has(a::REQUIRED) == on
            }
            FormState::Writable(on) => is_writable(doc, node, tag) == on,
            FormState::PlaceholderShown => {
                let can = match tag {
                    Some(a::INPUT) => {
                        matches!(Kind::of(doc, node), Kind::Text | Kind::Email | Kind::Url)
                            || Kind::of(doc, node) == Kind::Number
                    }
                    Some(a::TEXTAREA) => true,
                    _ => false,
                };
                can && doc
                    .attr(node, a::PLACEHOLDER)
                    .is_some_and(|p| !p.is_empty())
                    && is_empty(doc, node, tag)
            }
            FormState::Indeterminate => match tag {
                Some(a::PROGRESS) => !has(a::VALUE),
                Some(a::INPUT) => {
                    states.get(node).contains(ElementState::INDETERMINATE)
                        && Kind::of(doc, node) == Kind::Checkbox
                }
                _ => false,
            },
            FormState::Default => match tag {
                Some(a::INPUT) => {
                    has(a::CHECKED) && matches!(Kind::of(doc, node), Kind::Checkbox | Kind::Radio)
                }
                Some(a::OPTION) => has(a::SELECTED),
                _ => false,
            },
            FormState::InRange(on) => {
                tag == Some(a::INPUT)
                    && is_judged(doc, node, tag)
                    && in_range(doc, node, Kind::of(doc, node)) == Some(on)
            }
            FormState::Valid(on) => {
                is_judged(doc, node, tag) && is_valid(doc, states, node, tag) == Some(on)
            }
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

fn is_writable(doc: &Document, node: NodeId, tag: Option<Atom>) -> bool {
    let is_open = || doc.attr(node, a::READONLY).is_none() && is_disabled(doc, node) != Some(true);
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
fn is_judged(doc: &Document, node: NodeId, tag: Option<Atom>) -> bool {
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
    can && is_disabled(doc, node) != Some(true)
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
    states: &ElementStates,
    node: NodeId,
    tag: Option<Atom>,
) -> Option<bool> {
    let is_required = doc.attr(node, a::REQUIRED).is_some();
    match tag {
        Some(a::BUTTON) => return Some(true),
        Some(a::SELECT) => {
            return match is_required {
                true => has_choice(doc, states, node),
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
        Kind::Checkbox => return Some(states.is_checked(doc, node)),
        // Another one of the group could be checked, and ask as well.
        Kind::Radio => return states.is_checked(doc, node).then_some(true),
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
        let base = base.or_else(|| doc.attr(node, a::VALUE).and_then(number)).unwrap_or(0.0);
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
        Kind::Url => url::Url::parse(value.trim_ascii()).is_ok(),
        _ => true,
    })
}

/// Whether something else is chosen than the first option without a value.
fn has_choice(doc: &Document, states: &ElementStates, select: NodeId) -> Option<bool> {
    let several = doc.attr(select, a::MULTIPLE).is_some();
    let options = || {
        let all = doc.descendants(select);
        all.filter(|n| html_tag(doc, *n) == Some(a::OPTION))
    };
    let chosen = options().filter(|n| states.is_checked(doc, *n)).last();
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

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;

    use lean_dom::parse_html;

    use crate::{compute_styles, property_value, ElementStates, StyleContext};

    thread_local! {
        /// How often a state was found out.
        pub static READ: Cell<usize> = const { Cell::new(0) };
    }

    #[test]
    fn many_rules_read_a_control_once() {
        let rules: String = (0..200)
            .map(|i| format!("select:valid {{ top: {i}px }} input:invalid + p {{ left: {i}px }}"))
            .collect();
        let options = "<option value=1>x".repeat(100);
        let html = format!(
            "<style>{rules}</style><select required><option value=''>{options}</select>
             <input type=url value='http://a/b'><p>x"
        );
        let doc = parse_html(html.as_bytes(), None);
        let states = ElementStates::new();
        let mut cx = StyleContext::new(800.0, 600.0).with_states(&states);
        cx.threads = 1;
        READ.set(0);
        let map = compute_styles(&doc, &cx);
        // The second one is right, and the first one has no choice.
        assert_eq!(READ.get(), 2);
        let get = |name: &str, property: &str| {
            let mut all = doc.descendants(doc.root());
            let n = all.find(|n| doc.tag_name(*n) == Some(name)).unwrap();
            property_value(map.get(n).unwrap(), property).unwrap()
        };
        assert_eq!([get("select", "top"), get("p", "left")], ["auto"; 2]);
    }
}
