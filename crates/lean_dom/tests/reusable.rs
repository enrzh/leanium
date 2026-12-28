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

#[test]
fn parser_steps_record_only_consumed_slots() {
    let mut doc = Document::new();
    let ids: Vec<_> = (0..1024).map(|_| doc.create_element("b")).collect();
    for id in ids {
        doc.remove(id).unwrap();
    }
    doc.record_reuse();
    assert!(doc.take_reused().is_empty());
    doc.record_reuse();
    let used = doc.create_element("p");
    assert_eq!(doc.take_reused(), [used]);
    doc.create_element("p");
    assert!(doc.take_reused().is_empty());
}
