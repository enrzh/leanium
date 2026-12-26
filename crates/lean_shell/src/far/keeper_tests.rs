use std::time::Duration;

use lean_ipc::frame_want::{EMBEDDER, FIRST};
use lean_net::{Client, ClientConfig};

use super::*;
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
    set(&mut keeper, "secret=2");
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
