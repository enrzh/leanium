use super::*;

fn questions() -> Vec<DatabaseAsk> {
    let entry = |unique| DatabaseEntry { index: 9, key: vec![0, 255], unique };
    vec![
        DatabaseAsk::Open { name: "n\u{e9}".into(), version: Some(u64::MAX) },
        DatabaseAsk::Open { name: String::new(), version: None },
        DatabaseAsk::Poll,
        DatabaseAsk::Acknowledge(1),
        DatabaseAsk::Close(2),
        DatabaseAsk::Names,
        DatabaseAsk::Usage,
        DatabaseAsk::Begin { connection: 3, stores: vec![1, 2], writes: true },
        DatabaseAsk::Put { transaction: 4, store: 5, key: vec![1], value: vec![2; 300], entries: vec![entry(true), entry(false)], add: true },
        DatabaseAsk::Index { transaction: 4, store: 5, key: Vec::new(), entries: vec![entry(true)] },
        DatabaseAsk::Delete { transaction: 4, store: 5, start: vec![1], end: vec![2] },
        DatabaseAsk::Clear { transaction: 4, store: 5, indexes: vec![7], forever: true },
        DatabaseAsk::DropIndex { transaction: 4, index: 7 },
        DatabaseAsk::Generator { transaction: 4, store: 5, next: Some(-0.5) },
        DatabaseAsk::Generator { transaction: 4, store: 5, next: None },
        DatabaseAsk::Describe { transaction: 4, text: "{}".into() },
        DatabaseAsk::Scan { transaction: 4, store: 5, index: 6, start: vec![1], end: vec![2], flags: 31, limit: u32::MAX },
        DatabaseAsk::Commit { transaction: 4, durable: true },
        DatabaseAsk::Abort(4),
        DatabaseAsk::Detach,
        DatabaseAsk::Attach,
    ]
}

#[test]
fn questions_arrive_as_they_were() {
    for ask in questions() {
        let bytes = pack(&ask).unwrap();
        assert_eq!(unpack(&bytes), Ok(ask));
        // Less, or more, is none.
        assert!((0..bytes.len()).all(|n| unpack(&bytes[..n]).is_err()));
        assert!(unpack(&[&bytes[..], &[0]].concat()).is_err());
    }
}

/// Whatever the process says, reading it ends well.
#[test]
fn any_bytes_may_come() {
    let mut seed = 1u64;
    let mut random = move || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    for ask in questions() {
        let bytes = pack(&ask).unwrap();
        for _ in 0..500 {
            let mut bytes = bytes.clone();
            let at = random() % bytes.len();
            bytes[at] = random() as u8;
            let _ = unpack(&bytes);
            let _ = unpack_answer(&bytes);
        }
    }
    // A list that is said to be long, and is not.
    let mut to = Writer::default();
    to.u8(6);
    to.u32(1);
    to.u32(u32::MAX);
    assert!(unpack(&to.finish()).is_err());
}

#[test]
fn answers_arrive_as_they_were() {
    let events = vec![
        DatabaseEvent::Blocked { request: 1, version: 2 },
        DatabaseEvent::Failed { request: 1, name: "E".into(), why: "so".into() },
        DatabaseEvent::Deleted { request: 1, version: 2 },
        DatabaseEvent::Opened { request: 1, connection: 2, version: 3, description: "{}".into(), upgrade: Some((4, 5)) },
        DatabaseEvent::Opened { request: 1, connection: 2, version: 3, description: String::new(), upgrade: None },
        DatabaseEvent::Change { connection: 1, old: 2, new: 0 },
        DatabaseEvent::Start(1),
        DatabaseEvent::Lost(2),
    ];
    let answers: Vec<DatabaseAnswer> = vec![
        Ok(DatabaseSaid::Nothing),
        Ok(DatabaseSaid::Number(7)),
        Ok(DatabaseSaid::Amount(1e300)),
        Ok(DatabaseSaid::Names(vec![("a".into(), 1), (String::new(), 2)])),
        Ok(DatabaseSaid::Usage(1, 1 << 40)),
        Ok(DatabaseSaid::Rows(vec![(vec![1], None), (Vec::new(), Some(vec![2, 3]))])),
        Ok(DatabaseSaid::Events(events)),
        Err(DatabaseFail::Constraint("why".into())),
        Err(DatabaseFail::Full),
        Err(DatabaseFail::Failed("why".into())),
        Err(DatabaseFail::Gone),
        Err(DatabaseFail::Closed),
        Err(DatabaseFail::TooMany),
    ];
    for answer in answers {
        assert_eq!(unpack_answer(&pack_answer(&answer)), Ok(answer));
    }
}

#[test]
fn what_is_too_large_is_refused_before_it_is_sent() {
    let put = |value, entries| DatabaseAsk::Put { transaction: 1, store: 1, key: vec![1], value, entries, add: false };
    assert!(pack(&put(vec![0; MAX_QUERY - 100], Vec::new())).is_some());
    assert!(pack(&put(vec![0; MAX_QUERY], Vec::new())).is_none());
    let entry = DatabaseEntry { index: 1, key: Vec::new(), unique: false };
    let most = pack(&put(Vec::new(), vec![entry.clone(); MAX_ENTRIES])).unwrap();
    assert!(unpack(&most).is_ok());
    assert!(pack(&put(Vec::new(), vec![entry; MAX_ENTRIES + 1])).is_none());
    assert!(pack(&DatabaseAsk::Open { name: "n".repeat(MAX_NAME + 1), version: None }).is_none());
    // The answer, too: the page hears of it.
    let rows = DatabaseSaid::Rows(vec![(Vec::new(), Some(vec![0; MAX_QUERY]))]);
    assert_eq!(unpack_answer(&pack_answer(&Ok(rows))), Ok(Err(DatabaseFail::Full)));
}
