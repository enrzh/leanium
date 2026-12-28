use std::borrow::Cow;

use crate::{Document, NodeId};

impl Document {
    /// Concatenates direct text children, borrowing a single run in place.
    pub fn child_text(&self, parent: NodeId) -> Cow<'_, str> {
        let mut parts = self
            .children(parent)
            .filter(|&n| self.is_text(n))
            .filter_map(|n| self.text(n));
        let mut text = Cow::Borrowed(parts.next().unwrap_or_default());
        for part in parts {
            text.to_mut().push_str(part);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{atoms, parse_html};

    #[test]
    fn tags_from_parser_and_later_allocations() {
        let mut doc = parse_html(b"<link><style></style><p>", None);
        assert!(doc.may_have_tag(atoms::LINK) && doc.may_have_tag(atoms::STYLE));
        assert!(!doc.may_have_tag(atoms::BASE));
        let base = doc.create_element("BASE");
        assert!(doc.may_have_tag(atoms::BASE));
        doc.remove(base).unwrap();
        doc.create_element("noscript");
        assert!(doc.may_have_tag(atoms::NOSCRIPT));
        let custom = doc.intern("custom-element");
        assert!(doc.may_have_tag(custom));
    }

    #[test]
    fn only_direct_text_counts() {
        let mut doc = Document::new();
        let style = doc.create_element("style");
        let first = doc.create_text("a");
        let nested = doc.create_element("b");
        let inner = doc.create_text("ignored");
        let comment = doc.create_comment("ignored");
        doc.append_child(nested, inner).unwrap();
        for child in [first, nested, comment] {
            doc.append_child(style, child).unwrap();
        }
        assert!(matches!(doc.child_text(style), Cow::Borrowed("a")));
        let last = doc.create_text("{}");
        doc.append_child(style, last).unwrap();
        assert_eq!(doc.child_text(style), "a{}");
    }
}
