use lean_dom::Document;

#[test]
fn reusable_ids_follow_allocation_and_exclude_held_nodes() {
    let mut doc = Document::new();
    let a = doc.create_element("i");
    let b = doc.create_element("i");
    let c = doc.create_element("i");
    doc.remove(a).unwrap();
    doc.remove(b).unwrap();
    doc.hold_ids(true);
    doc.remove(c).unwrap();
    assert_eq!(doc.reusable_ids().collect::<Vec<_>>(), [b, a]);
    assert_eq!(doc.create_element("p"), b);
    doc.hold_ids(false);
    assert_eq!(doc.reusable_ids().collect::<Vec<_>>(), [c, a]);
}
