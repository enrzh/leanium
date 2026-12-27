use std::time::Duration;

use lean_ipc::frame_want::{EMBEDDER, FIRST};
use lean_net::{Client, ClientConfig};

use super::*;
use lean_js::{DatabaseAnswer, DatabaseAsk, DatabaseEvent, DatabaseFail, DatabaseSaid};
use crate::security::{Embedding, PageSecurity};

type Said = mpsc::Receiver<(u64, Down)>;

fn client() -> Arc<Client> {
    let client = Client::new(ClientConfig::default());
    Arc::new(client)
}

fn judge(client: &Arc<Client>, url: &str, headers: &[(&str, &str)]) -> Judge {
    let headers: Vec<_> = headers.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    Judge { security: PageSecurity::new(&Url::parse(url).unwrap(), &headers, None), client: client.clone() }
}

/// A process with one document, and what it is told.
fn keeper(judge: Judge, tab: &TabStorage) -> (Keeper, Said) {
    let (to, said) = mpsc::channel();
    let to = std::sync::Mutex::new(to);
    let tell = move |about, message| to.lock().unwrap().send((about, message)).is_ok();
    (Keeper::new(Arc::new(Documents::new(judge)), tab.clone(), tell), said)
}

/// The answer to a question; news may come before it.
fn answered(said: &Said, about: u64) -> Option<Vec<u8>> {
    let mut all = Vec::new();
    loop {
        match said.recv_timeout(Duration::from_secs(10)).expect("an answer") {
            (number, Down::Kept(Kept::Part { bytes, last })) if number == about => {
                all.extend(bytes);
                if last {
                    return Some(all);
                }
            }
            (number, Down::Kept(Kept::No)) if number == about => return None,
            _ => {}
        }
    }
}

fn cookies(keeper: &mut Keeper, said: &Said, document: u32, url: &str) -> Option<Cookies> {
    keeper.take(9, Keep::Cookie { document, url: url.into() }).unwrap();
    answered(said, 9).map(|bytes| Cookies::unpack(&bytes).unwrap())
}

fn set(keeper: &mut Keeper, cookie: &str) {
    keeper.take(0, Keep::SetCookie { document: FIRST, url: "https://a.test/x/y".into(), cookie: cookie.into() }).unwrap();
}

#[test]
fn a_process_gets_the_cookies_of_its_documents_and_no_others() {
    let client = client();
    let jar = client.profile().cookie_jar();
    for (url, cookie) in [("https://a.test/", "seen=1"), ("https://a.test/", "secret=1; HttpOnly"), ("https://b.test/", "theirs=1"), ("https://a.test/", "deep=1; Path=/x")] {
        assert!(jar.set_from_script(&Url::parse(url).unwrap(), cookie) != cookie.contains("HttpOnly"));
    }
    jar.store_at(&Url::parse("https://a.test/").unwrap(), "secret=1; HttpOnly", false, std::time::SystemTime::now());
    let (mut keeper, said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let mut text = |document, url| cookies(&mut keeper, &said, document, url).map(|c| c.text);
    assert_eq!(text(FIRST, "https://a.test/").as_deref(), Some("seen=1"));
    // Another path of the origin is what `history.pushState` gives.
    assert_eq!(text(FIRST, "https://a.test/x").as_deref(), Some("deep=1; seen=1"));
    for url in ["https://b.test/", "http://a.test/", "file:///", ""] {
        assert_eq!(text(FIRST, url).as_deref(), Some(""), "{url}");
    }
    for document in [FIRST + 1, EMBEDDER, EMBEDDER | 1, u32::MAX] {
        assert_eq!(text(document, "https://a.test/"), None);
    }
    // Nor does it change what it may not.
    // The same cookie is one with the same path; `/x` would be another one.
    set(&mut keeper, "secret=2; Path=/");
    set(&mut keeper, "new=1; HttpOnly");
    set(&mut keeper, "far=1; Domain=b.test");
    keeper.take(0, Keep::SetCookie { document: FIRST, url: "https://b.test/".into(), cookie: "far=1".into() }).unwrap();
    keeper.take(0, Keep::SetCookie { document: 77, url: "https://a.test/".into(), cookie: "none=1".into() }).unwrap();
    let mut kept: Vec<_> = jar.snapshot().into_iter().map(|c| format!("{}={}", c.name, c.value)).collect();
    kept.sort();
    assert_eq!(kept, ["deep=1", "secret=1", "seen=1", "theirs=1"]);
}

#[test]
fn a_copy_of_cookies_is_called_old_once() {
    let client = client();
    let jar = client.profile().cookie_jar();
    let (mut keeper, said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let first = cookies(&mut keeper, &said, FIRST, "https://a.test/").unwrap();
    assert_eq!(first.text, "");
    let at = |url: &str| Url::parse(url).unwrap();
    // What another site does is not for this one to know.
    jar.set_from_script(&at("https://b.test/"), "x=1");
    assert!(said.try_recv().is_err());
    jar.set_from_script(&at("https://www.a.test/"), "x=1; Domain=a.test");
    let Ok((0, Down::Note(Note::Stale(number)))) = said.try_recv() else { panic!("nothing is said") };
    assert!(number > first.number);
    jar.set_from_script(&at("https://a.test/"), "y=1");
    assert!(said.try_recv().is_err(), "said twice");
    let next = cookies(&mut keeper, &said, FIRST, "https://a.test/").unwrap();
    assert!(next.number > number && next.text == "x=1; y=1", "{next:?}");
}

/// Whenever the change comes: once it is made, a copy without it is called old.
#[test]
fn a_change_while_cookies_are_read_is_not_missed() {
    let client = client();
    let jar = client.profile().cookie_jar();
    for host in ["https://a.test/", "https://a.test./"] {
        let at = Url::parse(host).unwrap();
        let newest = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (to, said) = mpsc::channel();
        let (to, theirs) = (Mutex::new(to), newest.clone());
        let tell = move |about, message| match message {
            Down::Note(Note::Stale(number)) => theirs.fetch_max(number, Ordering::AcqRel) < number,
            other => lock(&to).send((about, other)).is_ok(),
        };
        let mut keeper = Keeper::new(Arc::new(Documents::new(judge(&client, host, &[]))), TabStorage::default(), tell);
        for round in 0..500 {
            let (jar, at) = (jar.clone(), at.clone());
            // Two answers at the same time as the question of the script.
            let answers = ["a", "b"].map(|name| {
                let (jar, at) = (jar.clone(), at.clone());
                std::thread::spawn(move || jar.set_from_script(&at, &format!("{name}={round}")))
            });
            let copy = cookies(&mut keeper, &said, FIRST, host).unwrap();
            assert!(answers.into_iter().all(|a| a.join().unwrap()));
            let is_old = copy.number < newest.load(Ordering::Acquire);
            assert!(is_old || Some(copy.text) == jar.cookies_for_script(&at), "{round}");
        }
    }
}

/// A frame of another site has cookies and storage for the site of the page only.
#[test]
fn a_far_frame_has_its_own_partition() {
    let client = client();
    let page = judge(&client, "https://page.test/", &[]);
    let security = Embedding::new(&page.security, None).document(&Url::parse("https://a.test/").unwrap(), &[], None);
    let tab = TabStorage::default();
    let (mut far, heard) = keeper(Judge { security, client: client.clone() }, &tab);
    let (mut near, said) = keeper(judge(&client, "https://a.test/", &[]), &tab);
    set(&mut near, "own=1; SameSite=None; Secure");
    set(&mut far, "framed=1; SameSite=None; Secure");
    assert_eq!(cookies(&mut near, &said, FIRST, "https://a.test/x/y").unwrap().text, "own=1");
    assert_eq!(cookies(&mut far, &heard, FIRST, "https://a.test/x/y").unwrap().text, "framed=1");
    for area in [0, 1] {
        open(&mut near, 1, area);
        open(&mut far, 1, area);
        write(&mut near, 1, area, Some("\"k\""), Some("\"near\""));
        assert_eq!(items(&mut far, &heard, 1, area).as_deref(), Some("[]"));
        assert_eq!(items(&mut near, &said, 1, area).as_deref(), Some("[[\"k\",\"near\"]]"));
    }
}

fn open(keeper: &mut Keeper, ear: u64, area: u8) {
    keeper.take(0, Keep::Area { ear, document: FIRST, engine: 1, area, items: false }).unwrap();
}

fn items(keeper: &mut Keeper, said: &Said, ear: u64, area: u8) -> Option<String> {
    keeper.take(5, Keep::Area { ear, document: FIRST, engine: 1, area, items: true }).unwrap();
    answered(said, 5).map(|bytes| String::from_utf8(bytes).unwrap())
}

fn write(keeper: &mut Keeper, ear: u64, area: u8, key: Option<&str>, value: Option<&str>) {
    let change = Change { ear, area, url: "\"https://a.test/\"".into(), key: key.map(Into::into), value: value.map(Into::into) }.pack();
    let count = change.chunks(MAX_PIECE).count();
    for (i, piece) in change.chunks(MAX_PIECE).enumerate() {
        keeper.take(0, Keep::Change { bytes: piece.to_vec(), last: i + 1 == count }).unwrap();
    }
}

#[test]
fn other_tabs_hear_of_a_change_and_the_same_engine_does_not() {
    let client = client();
    let (mut one, first) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let (mut two, second) = keeper(judge(&client, "https://a.test/other", &[]), &TabStorage::default());
    // Two documents of one engine, and in another process one with the same numbers.
    open(&mut one, 1, 0);
    open(&mut one, 2, 0);
    open(&mut two, 1, 0);
    let long = format!("\"{}\"", "v".repeat(3 * MAX_PIECE));
    write(&mut one, 1, 0, Some("\"k\""), Some(&long));
    let mut news = String::new();
    loop {
        let (about, Down::Kept(Kept::News { area: 0, lost: false, bytes, last })) = second.recv_timeout(Duration::from_secs(10)).unwrap() else { panic!("something else") };
        assert_eq!(about, 1);
        news += std::str::from_utf8(&bytes).unwrap();
        if last {
            break;
        }
    }
    assert_eq!(news, format!("[\"k\",null,{long},\"https://a.test/\"]"));
    assert_eq!(items(&mut two, &second, 1, 0), Some(format!("[[\"k\",{long}]]")));
    // `sessionStorage` is that of the tab.
    open(&mut one, 1, 1);
    write(&mut one, 1, 1, Some("\"s\""), Some("\"1\""));
    assert_eq!(items(&mut two, &second, 1, 1).as_deref(), Some("[]"));
    assert!(first.recv_timeout(Duration::from_millis(100)).is_err());
}

/// A process that does not read its news costs no more for having many documents, and each
/// of them hears at least that something has changed.
#[test]
fn news_for_many_documents_have_a_limit() {
    const EARS: u64 = 100;
    let client = client();
    let (mut one, _said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let gate = Arc::new(Mutex::new(()));
    let (to, said) = mpsc::channel();
    let (to, theirs) = (Mutex::new(to), gate.clone());
    let tell = move |about, message| {
        drop(lock(&theirs));
        lock(&to).send((about, message)).is_ok()
    };
    let documents = Arc::new(Documents::new(judge(&client, "https://a.test/", &[])));
    let mut two = Keeper::new(documents, TabStorage::default(), tell);
    (1..=EARS).for_each(|ear| open(&mut two, ear, 0));
    // Those that go leave nothing.
    for ear in 1000..3000 {
        open(&mut two, ear, 0);
        two.take(0, Keep::Shut(ear)).unwrap();
    }
    let ears = |keeper: &Keeper| lock(&keeper.bells.as_ref().unwrap().0.state).ears.len();
    assert_eq!(ears(&two), EARS as usize);
    open(&mut one, 1, 0);
    let shut = lock(&gate);
    write(&mut one, 1, 0, Some("\"k\""), Some(&format!("\"{}\"", "v".repeat(2 << 20))));
    assert!(two.room.held() <= MAX_NEWS);
    drop(shut);
    let (mut told, mut lost) = (BTreeSet::new(), 0);
    while told.len() < EARS as usize {
        let (ear, message) = said.recv_timeout(Duration::from_secs(10)).expect("news for all");
        if let Down::Kept(Kept::News { lost: is_lost, last: true, .. }) = message {
            told.insert(ear);
            lost += usize::from(is_lost);
        }
    }
    assert!(lost >= EARS as usize - 1 - MAX_NEWS / (2 << 20), "{lost}");
    // Everything is passed on, and there is room again.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while two.room.held() > 0 {
        assert!(std::time::Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What was written is there although the process is gone: the next one in the tab sees it.
#[test]
fn storage_stays_when_the_process_goes() {
    let (client, tab) = (client(), TabStorage::default());
    let page = || judge(&client, "https://a.test/", &[]);
    let (mut one, _) = keeper(page(), &tab);
    for area in [0, 1] {
        open(&mut one, 1, area);
        write(&mut one, 1, area, Some("\"k\""), Some("\"v\""));
    }
    drop(one);
    let (mut two, said) = keeper(page(), &tab);
    for area in [0, 1] {
        assert_eq!(items(&mut two, &said, 1, area).as_deref(), Some("[[\"k\",\"v\"]]"));
    }
}

#[test]
fn storage_of_unknown_documents_and_of_those_without_an_origin_is_refused() {
    let client = client();
    let (mut boxed, said) = keeper(judge(&client, "https://a.test/", &[("content-security-policy", "sandbox allow-scripts")]), &TabStorage::default());
    assert_eq!(items(&mut boxed, &said, 1, 0), None);
    assert_eq!(cookies(&mut boxed, &said, FIRST, "https://a.test/").unwrap().text, "");
    let (mut page, said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    for document in [FIRST + 1, EMBEDDER | 3, u32::MAX] {
        page.take(5, Keep::Area { ear: 1, document, engine: 1, area: 0, items: true }).unwrap();
        assert_eq!(answered(&said, 5), None);
    }
    // One that was never opened, and too many of them.
    write(&mut page, 8, 0, Some("\"k\""), Some("\"1\""));
    assert_eq!(items(&mut page, &said, 8, 0).as_deref(), Some("[]"));
    for ear in 100..100 + MAX_EARS as u64 {
        open(&mut page, ear, 0);
    }
    assert_eq!(items(&mut page, &said, 7, 0), None);
    page.take(0, Keep::Shut(100)).unwrap();
    assert!(items(&mut page, &said, 7, 0).is_some());
}

#[test]
fn the_browser_sets_the_quota() {
    let client = client();
    let (mut page, said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let large = format!("\"{}\"", "v".repeat(9 << 20));
    for key in ["\"1\"", "\"2\""] {
        open(&mut page, 1, 0);
        write(&mut page, 1, 0, Some(key), Some(&large));
    }
    // The second one did not fit.
    assert_eq!(items(&mut page, &said, 1, 0).unwrap().len(), large.len() + 8);
    // One that never ends is a fault.
    let piece = || Keep::Change { bytes: vec![0; MAX_PIECE], last: false };
    let refused = (0..=MAX_CHANGE / MAX_PIECE).any(|_| page.take(0, piece()).is_err());
    assert!(refused);
}

/// Another tab parses what this one has written.
#[test]
fn storage_takes_only_strings_in_json() {
    for text in ["\"\"", "\"a\\\"b\\u00e9\\\\\"", "\"\u{e9}\""] {
        assert!(is_string(text), "{text}");
    }
    for text in ["", "\"", "null", "\"a\",\"b\"", "\"a\\\"", "\"\\x\"", "\"\\u12\"", "\"\n\""] {
        assert!(!is_string(text), "{text}");
    }
    let client = client();
    let (mut page, _said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let change = Change { ear: 1, url: "\"\"".into(), key: Some("1],[2".into()), ..Change::default() };
    assert!(page.take(0, Keep::Change { bytes: change.pack(), last: true }).is_err());
}

fn desk(keeper: &mut Keeper, desk: u64, document: u32) {
    keeper.take(0, Keep::Desk { desk, document }).unwrap();
}

fn query(keeper: &mut Keeper, said: &Said, desk: u64, ask: DatabaseAsk) -> DatabaseAnswer {
    send(keeper, 6, desk, &databases::pack(&ask).unwrap()).unwrap();
    databases::unpack_answer(&answered(said, 6).expect("an answer")).unwrap()
}

fn send(keeper: &mut Keeper, about: u64, desk: u64, question: &[u8]) -> Result<(), String> {
    let count = question.chunks(MAX_PIECE).count();
    let mut pieces = question.chunks(MAX_PIECE).enumerate();
    pieces.try_for_each(|(i, piece)| keeper.query(about, Query { desk, bytes: piece.to_vec(), last: i + 1 == count }))
}

/// Opens a database and returns the connection and, if it is new, the transaction.
fn connect(keeper: &mut Keeper, said: &Said, desk: u64, version: Option<u64>) -> (u32, Option<u32>) {
    query(keeper, said, desk, DatabaseAsk::Open { name: "d".into(), version }).unwrap();
    let mut found = None;
    for _ in 0..100 {
        let Ok(DatabaseSaid::Events(events)) = query(keeper, said, desk, DatabaseAsk::Poll) else { panic!("no events") };
        for event in events {
            if let DatabaseEvent::Opened { connection, upgrade, .. } = event {
                found = Some((connection, upgrade.map(|(_, id)| id)));
            }
        }
        match found {
            // Until the transaction may start.
            Some((_, Some(id))) if query(keeper, said, desk, DatabaseAsk::Generator { transaction: id, store: 1, next: None }).is_err() => {}
            Some(found) => return found,
            None => {}
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("not opened");
}

fn names(keeper: &mut Keeper, said: &Said, desk: u64) -> usize {
    match query(keeper, said, desk, DatabaseAsk::Names) {
        Ok(DatabaseSaid::Names(all)) => all.len(),
        other => panic!("{other:?}"),
    }
}

fn row(transaction: u32, value: Vec<u8>) -> DatabaseAsk {
    DatabaseAsk::Put { transaction, store: 1, key: b"any\xFFbytes".to_vec(), value, entries: Vec::new(), add: false }
}

fn all(transaction: u32) -> DatabaseAsk {
    DatabaseAsk::Scan { transaction, store: 1, index: 0, start: Vec::new(), end: vec![0xFF; 8], flags: 4, limit: 10 }
}

/// A database is that of the origin and site of the document, whatever else is said, and
/// stays when the process goes.
#[test]
fn databases_are_those_of_the_document() {
    let client = client();
    let tab = TabStorage::default();
    let (mut one, said) = keeper(judge(&client, "https://a.test/", &[]), &tab);
    desk(&mut one, 1, FIRST);
    let (_, upgrade) = connect(&mut one, &said, 1, Some(1));
    let upgrade = upgrade.expect("it is new");
    let large = vec![7; 5 * MAX_PIECE];
    assert_eq!(query(&mut one, &said, 1, row(upgrade, large.clone())), Ok(DatabaseSaid::Nothing));
    // Another document of the process knows nothing of that transaction.
    desk(&mut one, 2, FIRST);
    assert_eq!(query(&mut one, &said, 2, all(upgrade)), Err(DatabaseFail::Gone));
    assert_eq!(query(&mut one, &said, 2, DatabaseAsk::Begin { connection: 1, stores: vec![1], writes: true }), Err(DatabaseFail::Closed));
    // The last word of the process counts although it is gone then.
    send(&mut one, 8, 1, &databases::pack(&DatabaseAsk::Commit { transaction: upgrade, durable: true }).unwrap()).unwrap();
    drop(one);

    let (mut two, said) = keeper(judge(&client, "https://a.test/other", &[]), &tab);
    desk(&mut two, 1, FIRST);
    let (connection, None) = connect(&mut two, &said, 1, Some(0)) else { panic!("it was lost") };
    let Ok(DatabaseSaid::Number(id)) = query(&mut two, &said, 1, DatabaseAsk::Begin { connection, stores: vec![1], writes: false }) else { panic!("no transaction") };
    query(&mut two, &said, 1, DatabaseAsk::Poll).unwrap();
    assert_eq!(query(&mut two, &said, 1, all(id)), Ok(DatabaseSaid::Rows(vec![(b"any\xFFbytes".to_vec(), Some(large))])));
    assert_eq!(query(&mut two, &said, 1, row(id, vec![1])), Err(DatabaseFail::Gone), "it only reads");

    let page = judge(&client, "https://page.test/", &[]);
    let security = Embedding::new(&page.security, None).document(&Url::parse("https://a.test/").unwrap(), &[], None);
    let boxed = judge(&client, "https://a.test/", &[("content-security-policy", "sandbox allow-scripts")]);
    for (other, known) in [(Judge { security, client: client.clone() }, true), (page, true), (boxed, false)] {
        let (mut other, said) = keeper(other, &tab);
        desk(&mut other, 1, FIRST);
        if known {
            assert_eq!(names(&mut other, &said, 1), 0);
        } else {
            assert!(query(&mut other, &said, 1, DatabaseAsk::Names).is_err());
        }
        for document in [FIRST + 1, EMBEDDER | 3, u32::MAX] {
            desk(&mut other, 2, document);
            assert!(query(&mut other, &said, 2, DatabaseAsk::Names).is_err());
        }
    }
}

#[test]
fn a_process_that_goes_leaves_no_transaction() {
    let client = client();
    let page = || judge(&client, "https://a.test/", &[]);
    let (mut one, said) = keeper(page(), &TabStorage::default());
    desk(&mut one, 1, FIRST);
    let (_, upgrade) = connect(&mut one, &said, 1, Some(1));
    query(&mut one, &said, 1, row(upgrade.unwrap(), vec![1])).unwrap();
    // The other one hears when it is its turn.
    let (mut two, heard) = keeper(page(), &TabStorage::default());
    desk(&mut two, 1, FIRST);
    query(&mut two, &heard, 1, DatabaseAsk::Open { name: "d".into(), version: Some(1) }).unwrap();
    query(&mut two, &heard, 1, DatabaseAsk::Poll).unwrap();
    drop(one);
    let rung = std::iter::from_fn(|| heard.recv_timeout(Duration::from_secs(10)).ok()).any(|said| matches!(said, (1, Down::Note(Note::Poll))));
    assert!(rung, "nothing is said");
    // It is new, as if the first one had never been.
    assert!(connect(&mut two, &heard, 1, Some(2)).1.is_some());
}

#[test]
fn questions_to_databases_have_an_order_and_an_end() {
    let client = client();
    let page = || keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let piece = |desk, last| Query { desk, bytes: vec![0; MAX_PIECE], last };
    let (mut mixed, _said) = page();
    mixed.query(1, piece(1, false)).unwrap();
    assert!(mixed.query(2, piece(1, false)).is_err());
    let (mut mixed, _said) = page();
    mixed.query(1, piece(1, false)).unwrap();
    assert!(mixed.query(1, piece(2, false)).is_err());
    let (mut endless, _said) = page();
    assert!((0..=MAX_QUERY / MAX_PIECE).any(|_| endless.query(1, piece(1, false)).is_err()));
    let (mut wrong, _said) = page();
    assert!(wrong.query(1, Query { desk: 1, bytes: vec![99; 5], last: true }).is_err());
    assert!(wrong.query(2, Query { desk: 1, bytes: Vec::new(), last: true }).is_err());
}

/// All transactions of a process together hold no more than one may.
#[test]
fn a_process_holds_only_so_many_changes() {
    let client = client();
    let (mut page, said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let key = vec![1; 48 << 20];
    let mut refused = false;
    for id in 1..=8 {
        desk(&mut page, id, FIRST);
        query(&mut page, &said, id, DatabaseAsk::Open { name: format!("d{id}"), version: Some(1) }).unwrap();
        let mut transaction = None;
        while transaction.is_none() {
            let Ok(DatabaseSaid::Events(events)) = query(&mut page, &said, id, DatabaseAsk::Poll) else { panic!("no events") };
            transaction = events.iter().find_map(|e| match e {
                DatabaseEvent::Opened { upgrade, .. } => upgrade.map(|(_, id)| id),
                _ => None,
            });
        }
        let ask = DatabaseAsk::Put { transaction: transaction.unwrap(), store: 1, key: key.clone(), value: Vec::new(), entries: Vec::new(), add: false };
        match query(&mut page, &said, id, ask) {
            Ok(_) => assert!(!refused && id <= 5),
            Err(fail) => {
                assert_eq!(fail, DatabaseFail::Full);
                refused = true;
            }
        }
    }
    assert!(refused);
}

/// Each open database costs the browser memory, and files. Script hears that it is too many,
/// and goes on with those that it has.
#[test]
fn a_process_uses_only_so_many_databases() {
    let client = client();
    let (mut page, said) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let open = |page: &mut Keeper, desk, name: usize| query(page, &said, desk, DatabaseAsk::Open { name: name.to_string(), version: Some(0) });
    desk(&mut page, 1, FIRST);
    desk(&mut page, 2, FIRST);
    let refused = (0..1000).position(|i| open(&mut page, 1 + i as u64 % 2, i).is_err()).expect("an end");
    assert_eq!(refused, 64);
    assert_eq!(open(&mut page, 1, refused), Err(DatabaseFail::TooMany));
    // One that is open may be opened again, by the other document, too.
    assert!(open(&mut page, 1, 1).is_ok() && open(&mut page, 2, 0).is_ok());
    // Another process is not held up by that, and with a document its databases go.
    let (mut other, heard) = keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    desk(&mut other, 1, FIRST);
    assert!(query(&mut other, &heard, 1, DatabaseAsk::Open { name: "new".into(), version: Some(0) }).is_ok());
    page.take(0, Keep::Leave(2)).unwrap();
    assert!(open(&mut page, 1, refused).is_ok());
}

/// While the thread with the databases waits for the process, the process waits, too, and
/// nothing is lost or piles up.
#[test]
fn orders_for_databases_wait() {
    let client = client();
    let gate = Arc::new(Mutex::new(()));
    let (to, said) = mpsc::channel();
    let (to, theirs) = (Mutex::new(to), gate.clone());
    let tell = move |about, message| {
        drop(lock(&theirs));
        lock(&to).send((about, message)).is_ok()
    };
    let mut page = Keeper::new(Arc::new(Documents::new(judge(&client, "https://a.test/", &[]))), TabStorage::default(), tell);
    desk(&mut page, 1, FIRST);
    let shut = lock(&gate);
    send(&mut page, 6, 1, &databases::pack(&DatabaseAsk::Names).unwrap()).unwrap();
    let done = Arc::new(AtomicUsize::new(0));
    let count = done.clone();
    let thread = std::thread::spawn(move || {
        for id in 2..5000 {
            desk(&mut page, id, FIRST);
            page.take(0, Keep::Leave(id)).unwrap();
            count.fetch_add(2, Ordering::AcqRel);
        }
        page
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(done.load(Ordering::Acquire) <= databases::MAX_ORDERS + 2);
    drop(shut);
    let mut page = thread.join().unwrap();
    assert!(answered(&said, 6).is_some());
    assert_eq!(names(&mut page, &said, 1), 0);
}

/// A profile on the disk that is gone afterwards.
struct Shelf(std::path::PathBuf);

impl Shelf {
    fn new(name: &str) -> Shelf {
        Shelf(std::env::temp_dir().join(format!("leanium-codes-{name}-{}", std::process::id())))
    }

    fn client(&self) -> Arc<Client> {
        let profile = Some(lean_net::Profile::open(&self.0).unwrap());
        Arc::new(Client::new(ClientConfig { profile, ..ClientConfig::default() }))
    }
}

impl Drop for Shelf {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a process hears of a compiled script of its first document.
fn compiled(keeper: &mut Keeper, said: &Said, key: u8) -> Option<Vec<u8>> {
    keeper.take(9, Keep::Code { document: FIRST, key: [key; 32] }).unwrap();
    answered(said, 9)
}

fn made(key: u8, bytes: &[u8], last: bool) -> Keep {
    Keep::Made { document: FIRST, key: [key; 32], bytes: bytes.to_vec(), last }
}

#[test]
fn a_script_seen_twice_is_kept_compiled_for_its_site_only() {
    let dir = Shelf::new("twice");
    let client = dir.client();
    let tab = TabStorage::default();
    {
        let (mut first, said) = keeper(judge(&client, "https://a.test/", &[]), &tab);
        assert_eq!(compiled(&mut first, &said, 1), Some(vec![CODE_NO]));
    }
    let (mut second, said) = keeper(judge(&client, "https://www.a.test/x", &[]), &tab);
    assert_eq!(compiled(&mut second, &said, 1), Some(vec![CODE_WANTED]));
    second.take(0, made(1, b"com", false)).unwrap();
    second.take(0, made(1, b"piled", true)).unwrap();
    // A thread writes it.
    let start = std::time::Instant::now();
    while compiled(&mut second, &said, 1).unwrap() != [&[CODE_IS][..], b"compiled"].concat() {
        assert!(start.elapsed() < Duration::from_secs(10), "it is not written");
        std::thread::sleep(Duration::from_millis(5));
    }
    // A page in the process of the window does not get what such a process has made.
    let page = judge(&client, "https://a.test/", &[]);
    let (mut own, key) = (SiteCode::open(client.profile(), page.security.origin()).unwrap(), CodeCacheKey::of_bytes([1; 32]));
    assert!(matches!(own.get(&key), CodeCache::Skip));
    own.put(&key, b"our own".to_vec());
    own.save();
    assert!(matches!(own.get(&key), CodeCache::Bytes(b) if b[..] == *b"our own"));
    assert!(compiled(&mut second, &said, 1).unwrap().ends_with(b"compiled"));

    let page = judge(&client, "https://b.test/", &[]);
    let (mut other, heard) = keeper(page, &tab);
    assert_eq!(compiled(&mut other, &heard, 1), Some(vec![CODE_NO]));
    // Neither a frame of the site on a page of another one nor a box has any.
    let page = judge(&client, "https://b.test/", &[]);
    let security = Embedding::new(&page.security, None).document(&Url::parse("https://a.test/").unwrap(), &[], None);
    let boxed = judge(&client, "https://a.test/", &[("content-security-policy", "sandbox allow-scripts")]);
    for none in [Judge { security, client: client.clone() }, boxed] {
        let (mut none, heard) = keeper(none, &tab);
        assert_eq!(compiled(&mut none, &heard, 1), None);
        none.take(0, made(1, b"theirs", true)).unwrap();
    }
    assert!(compiled(&mut second, &said, 1).unwrap().ends_with(b"compiled"));
}

#[test]
fn a_private_window_keeps_no_compiled_scripts() {
    let (mut keeper, said) = keeper(judge(&client(), "https://a.test/", &[]), &TabStorage::default());
    assert_eq!(compiled(&mut keeper, &said, 1), None);
    keeper.take(0, made(1, b"x", true)).unwrap();
    assert_eq!(compiled(&mut keeper, &said, 1), None);
}

#[test]
fn compiled_scripts_have_a_limit() {
    let dir = Shelf::new("limit");
    let client = dir.client();
    let new = || keeper(judge(&client, "https://a.test/", &[]), &TabStorage::default());
    let (mut mixed, _said) = new();
    mixed.take(0, made(1, b"x", false)).unwrap();
    assert!(mixed.take(0, made(2, b"x", true)).is_err());
    let (mut long, _said) = new();
    let piece = vec![7; MAX_PIECE];
    let fit = MAX_CODE / MAX_PIECE;
    for _ in 0..fit {
        long.take(0, made(1, &piece, false)).unwrap();
    }
    assert!(long.take(0, made(1, &piece, false)).is_err());

    // More than all of it is read, and not kept.
    let mut codes = Codes { site: "a.test".into(), code: SiteCode::open(client.profile(), judge(&client, "https://a.test/", &[]).security.origin()), coming: None, left: 3 };
    codes.take([1; 32], b"four", true).unwrap();
    assert!(codes.left == 0 && codes.coming.is_none());
    codes.take([1; 32], b"x", false).unwrap();
    assert!(codes.coming.as_ref().is_some_and(|(_, all)| all.is_empty()));
}
