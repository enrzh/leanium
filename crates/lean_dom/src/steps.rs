//! Counts steps of loops that hostile input could make long, so that tests can
//! say that work is linear without a clock. Does nothing outside of the unit
//! tests of this crate.

#[cfg(test)]
thread_local! {
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Adds to the count of this thread.
#[inline(always)]
pub(crate) fn add(_steps: usize) {
    #[cfg(test)]
    STEPS.with(|s| s.set(s.get() + _steps));
}

#[cfg(test)]
mod tests {
    use super::STEPS;
    use crate::{parse_xml_text, Document, NodeId, ParseLimits};

    /// How many steps `f` makes.
    fn steps<T>(f: impl FnOnce() -> T) -> (usize, T) {
        let before = STEPS.get();
        let out = f();
        (STEPS.get() - before, out)
    }

    fn xml(text: &str) -> Document {
        let out = parse_xml_text(text, &ParseLimits::default());
        assert_eq!((out.error, out.document.parse_report().stopped), (None, None));
        out.document
    }

    fn first(doc: &Document, tag: &str) -> NodeId {
        doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some(tag)).unwrap()
    }

    #[test]
    fn attributes_of_xml_and_of_copies_are_not_compared_one_by_one() {
        // This is what is counted.
        let mut doc = Document::new();
        let b = doc.create_element("b");
        let one_by_one = steps(|| {
            for i in 0..100 {
                doc.set_attr_qualified(b, "u", &format!("p:a{i}"), "").unwrap();
            }
        });
        assert!(one_by_one.0 >= 2 * 100 * 99 / 2, "{}", one_by_one.0);

        for prefix in ["", "p:", "xlink:"] {
            let all: String = (0..4_000).map(|i| format!(" {prefix}a{i}='{i}'")).collect();
            let link = "http://www.w3.org/1999/xlink";
            let text = format!("<a xmlns:p='u' xmlns:xlink='{link}'>{}</a>", format!("<b{all}/>").repeat(3));
            let (parsed, mut doc) = steps(|| xml(&text));
            let b = first(&doc, "b");
            assert_eq!(doc.attrs(b).len(), 4_000);
            let last = doc.attrs(b).last().unwrap();
            assert_eq!(last.value, "3999");
            let uri = doc.attr_namespace_uri(b, last.namespace, last.name);
            assert_eq!(uri, [None, Some("u"), Some(link)][prefix.len().div_ceil(3)]);
            let (cloned, copy) = steps(|| doc.clone_node(b, true));
            let mut other = Document::new();
            let (imported, import) = steps(|| other.import_node(&doc, b, true));
            assert!(doc.attrs(b).eq(doc.attrs(copy)));
            let values = |d: &Document, n| d.attrs(n).map(|a| a.value.to_owned()).collect::<Vec<_>>();
            assert_eq!(values(&doc, b), values(&other, import));
            // A few for each attribute at most, and not thousands.
            for n in [parsed, cloned, imported] {
                assert!(n < 100_000, "{prefix}: {n}");
            }
        }
    }

    #[test]
    fn a_long_namespace_is_read_once() {
        let uri = "u".repeat(200_000);
        let items = "<b/><c p:x='' p:y=''/>".repeat(2_000);
        let (n, doc) = steps(|| xml(&format!("<a xmlns='{uri}' xmlns:p='{uri}'>{items}</a>")));
        assert_eq!(doc.namespace_uri(first(&doc, "b")), Some(&uri[..]));
        assert!(n < 200_000, "{n}");
    }
}
