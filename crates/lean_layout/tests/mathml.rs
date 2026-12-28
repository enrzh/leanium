use lean_layout::{layout_document, NoImages, Size};

#[test]
fn math_boxes_have_independent_geometry() {
    let doc=lean_dom::parse_html(b"<!doctype html><math><mrow><mspace width='39px' height='17px'/><mfrac><mn>12</mn><mi>x</mi></mfrac><msubsup><mi>n</mi><mn>1</mn><mn>2</mn></msubsup></mrow></math>",None);
    let styles = lean_style::compute_styles(&doc, &lean_style::StyleContext::new(800., 600.));
    let fonts = lean_paint::FontContext::new();
    let page = layout_document(&doc, &styles, &fonts, &NoImages, Size::new(800., 600.));
    let rect = |name, index| {
        page.node_rect(
            doc.descendants(doc.root())
                .filter(|&n| doc.tag_name(n) == Some(name))
                .nth(index)
                .unwrap(),
        )
        .unwrap()
    };
    let gap = rect("mspace", 0);
    assert_eq!((gap.width, gap.height), (39., 17.));
    assert!(rect("mn", 0).y < rect("mi", 0).y);
    assert!(rect("mn", 1).y > rect("mn", 2).y);
}
