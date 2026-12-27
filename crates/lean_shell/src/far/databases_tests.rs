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
        DatabaseAsk::File(FileAsk { deed: FileDeed::Write, handle: 3, at: 1 << 40, count: 9, path: "a/ü".into(), more: vec![1, 0] }),
        DatabaseAsk::File(FileAsk { deed: FileDeed::Drop, handle: 0, at: 0, count: 0, path: String::new(), more: Vec::new() }),
        DatabaseAsk::Many(vec![put(4, 1), put(4, 2)]),
    ]
}

fn put(transaction: u32, key: u8) -> DatabaseAsk {
    DatabaseAsk::Put { transaction, store: 5, key: vec![key], value: vec![2; 30], entries: Vec::new(), add: false }
}

#[test]
fn only_records_come_together() {
    let nested = DatabaseAsk::Many(vec![DatabaseAsk::Many(vec![put(4, 1)])]);
    assert!(unpack(&pack(&nested).unwrap()).is_err());
    assert!(unpack(&pack(&DatabaseAsk::Many(vec![DatabaseAsk::Abort(4)])).unwrap()).is_err());
}

#[test]
fn records_are_there_before_what_comes_after_them() {
    let (mut c, mut seen) = (Collected::default(), Vec::new());
    let mut ask = |ask| c.ask(ask, &mut |a| { seen.push(a); Ok(DatabaseSaid::Nothing) });
    for key in [1, 2] {
        ask(put(4, key)).unwrap();
    }
    // One that may be in the way of another waits for its answer.
    let DatabaseAsk::Put { transaction, store, key, value, entries, .. } = put(4, 3) else { unreachable!() };
    let add = DatabaseAsk::Put { transaction, store, key, value, entries, add: true };
    ask(add.clone()).unwrap();
    ask(put(4, 4)).unwrap();
    ask(put(6, 5)).unwrap();
    let commit = DatabaseAsk::Commit { transaction: 6, durable: false };
    ask(commit.clone()).unwrap();
    assert_eq!(seen, [DatabaseAsk::Many(vec![put(4, 1), put(4, 2)]), add, put(4, 4), put(6, 5), commit]);
}

#[test]
fn a_transaction_without_room_ends_without_a_trace() {
    let (mut c, mut seen) = (Collected::default(), Vec::new());
    let mut ask = |ask| {
        c.ask(ask, &mut |a| {
            let fails = matches!(a, DatabaseAsk::Many(_));
            seen.push(a);
            if fails { Err(DatabaseFail::Full) } else { Ok(DatabaseSaid::Nothing) }
        })
    };
    ask(put(4, 1)).unwrap();
    ask(put(4, 2)).unwrap();
    assert!(ask(DatabaseAsk::Poll).is_ok());
    assert_eq!(ask(put(4, 3)), Err(DatabaseFail::Full));
    assert_eq!(ask(DatabaseAsk::Commit { transaction: 4, durable: false }), Err(DatabaseFail::Full));
    // The next one does not suffer.
    assert!(ask(put(6, 1)).is_ok());
    assert!(ask(DatabaseAsk::Commit { transaction: 6, durable: false }).is_ok());
    assert_eq!(seen[2], DatabaseAsk::Abort(4));
    assert_eq!(seen.len(), 5);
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
        Err(DatabaseFail::Named("NotFoundError".into(), "why".into())),
        Ok(DatabaseSaid::Bytes(vec![0; 300])),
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
    let describe = |length| DatabaseAsk::Describe { transaction: 1, text: "x".repeat(length) };
    assert!(unpack(&pack(&describe(MAX_DESCRIPTION)).unwrap()).is_ok());
    assert!(pack(&describe(MAX_DESCRIPTION + 1)).is_none());
    // The answer, too: the page hears of it.
    let rows = DatabaseSaid::Rows(vec![(Vec::new(), Some(vec![0; MAX_QUERY]))]);
    assert_eq!(unpack_answer(&pack_answer(&Ok(rows))), Ok(Err(DatabaseFail::Full)));
}

#[test]
fn changes_of_all_processes_have_a_limit() {
    static ALL: AtomicUsize = AtomicUsize::new(0);
    let (mut one, mut two) = (Held { all: &ALL, own: 0 }, Held { all: &ALL, own: 0 });
    assert!(one.reserve(MAX_ALL_HELD / 2) && two.reserve(MAX_ALL_HELD / 2));
    assert!(!one.reserve(1) && !two.reserve(usize::MAX));
    // It was less than it could have been.
    one.set(100);
    assert!(two.reserve(1000));
    two.set(MAX_ALL_HELD);
    assert_eq!(ALL.load(Ordering::Acquire), MAX_ALL_HELD + 100);
    drop(two);
    assert_eq!(ALL.load(Ordering::Acquire), 100);
    drop(one);
    assert_eq!(ALL.load(Ordering::Acquire), 0);
}

/// The key of a record is in each entry again.
#[test]
fn entries_count_with_the_key_of_their_record() {
    let entries = vec![DatabaseEntry { index: 1, key: vec![0; 10], unique: false }; 100];
    assert!(size(&[0; 1000], &entries) >= 101 * 1000 + 100 * 10);
}

#[test]
fn a_question_takes_room_as_it_gets_longer() {
    let (all, mut has) = (Share::new(3 * STEP), Vec::new());
    assert!(grow(&all, SMALL, &mut has) && has.is_empty());
    assert!(grow(&all, SMALL + 1, &mut has) && has.len() == 1);
    assert!(grow(&all, SMALL + 2 * STEP, &mut has) && has.len() == 2);
    // Others have some, too.
    let mut others = Vec::new();
    assert!(grow(&all, SMALL + 1, &mut others) && !grow(&all, SMALL + 3 * STEP, &mut has));
    // Whoever needs little always gets it.
    assert!(grow(&all, SMALL, &mut Vec::new()));
}
