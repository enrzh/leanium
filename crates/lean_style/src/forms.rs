//! Pseudo-classes of form controls that show in the document: what a control
//! asks for, and whether its value is right. The value is the `value`
//! attribute, or the text of a `textarea`.
//!
//! Where that is not enough to know, neither of two opposite pseudo-classes
//! matches: a `pattern`, a group of radio buttons that asks for one of them,
//! `form` and `fieldset`.

use lean_dom::{atoms as a, Document, NodeId};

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

        use lean_dom::constraints::Constraint;
        if !doc.is_html_element(node) {
            return false;
        }
        let tag = html_tag(doc, node);
        let has = |name| doc.attr(node, name).is_some();
        let test = |c: Constraint| {
            c.test(
                doc,
                node,
                self.asks_disabled() && is_disabled(doc, node) == Some(true),
                |n| states.is_checked(doc, n),
                |v| url::Url::parse(v).is_ok(),
            )
        };
        let checkable = |radio| {
            has(a::TYPE)
                && doc.attr(node, a::TYPE).is_some_and(|t| {
                    t.eq_ignore_ascii_case("checkbox") || radio && t.eq_ignore_ascii_case("radio")
                })
        };
        match self {
            FormState::Required(on) => test(Constraint::Required) == Some(on),
            FormState::Writable(on) => test(Constraint::Writable) == Some(on),
            FormState::PlaceholderShown => test(Constraint::Placeholder) == Some(true),
            FormState::Indeterminate => match tag {
                Some(a::PROGRESS) => !has(a::VALUE),
                Some(a::INPUT) => {
                    states.get(node).contains(ElementState::INDETERMINATE) && checkable(false)
                }
                _ => false,
            },
            FormState::Default => match tag {
                Some(a::INPUT) => has(a::CHECKED) && checkable(true),
                Some(a::OPTION) => has(a::SELECTED),
                _ => false,
            },
            FormState::InRange(on) => test(Constraint::InRange) == Some(on),
            FormState::Valid(on) => test(Constraint::Valid) == Some(on),
        }
    }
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
    fn custom_error_affects_the_cascade() {
        let mut doc = parse_html(b"<style>input:invalid {top: 7px}</style><input>", None);
        let field = doc
            .descendants(doc.root())
            .find(|&n| doc.tag_name(n) == Some("input"))
            .unwrap();
        let top = |doc: &lean_dom::Document| {
            let states = ElementStates::new();
            let map = compute_styles(doc, &StyleContext::new(800.0, 600.0).with_states(&states));
            property_value(map.get(field).unwrap(), "top").unwrap()
        };
        assert_eq!(top(&doc), "auto");
        doc.set_custom_error(field, true);
        assert_eq!(top(&doc), "7px");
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
