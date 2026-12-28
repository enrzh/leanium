use std::borrow::Cow;

use lean_dom::parse_html;
use lean_style::{collect_sheets, LoadedCss, StyleContext, StylesheetLoader, Url};

struct Cached(LoadedCss);

impl StylesheetLoader for Cached {
    fn load(&self, _: &str) -> Option<LoadedCss> {
        panic!("collector requested an owned copy")
    }

    fn load_cow(&self, url: &str) -> Option<Cow<'_, LoadedCss>> {
        assert_eq!(url, "https://a.test/css/site.css");
        Some(Cow::Borrowed(&self.0))
    }
}

#[test]
fn newly_inserted_sheets_and_base_are_seen_after_an_empty_scan() {
    let mut doc = parse_html(b"<p>", None);
    let loader = Cached(LoadedCss {
        text: "p { color: red }".into(),
        final_url: None,
    });
    let mut cx = StyleContext::new(800.0, 600.0).with_loader(&loader);
    cx.base_url = Some(Url::parse("https://a.test/").unwrap());
    assert_eq!(collect_sheets(&doc, &cx).sheets().count(), 0);
    let root = doc.document_element().unwrap();
    let link = doc.create_element("link");
    doc.set_attr(link, "rel", "stylesheet").unwrap();
    doc.set_attr(link, "href", "site.css").unwrap();
    doc.append_child(root, link).unwrap();
    let base = doc.create_element("base");
    doc.set_attr(base, "href", "/css/").unwrap();
    doc.append_child(root, base).unwrap();
    let style = doc.create_element("style");
    let text = doc.create_text("b { color: blue }");
    doc.append_child(style, text).unwrap();
    doc.append_child(root, style).unwrap();
    assert_eq!(collect_sheets(&doc, &cx).sheets().count(), 2);
}
