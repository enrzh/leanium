use lean_net::ClientConfig;

use super::*;
use crate::security::Embedding;

fn client(profile: Profile) -> Arc<Client> {
    Arc::new(Client::new(ClientConfig { profile: Some(profile), ..ClientConfig::default() }))
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

const SITE: &str = "https://a.test/sw.js";

/// Has a worker run for a page of `SITE`, as if it was installed.
fn run(c: &Arc<Client>, page: &PageSecurity, script: &str) -> (Arc<Hub>, Place, Arc<Running>) {
    welcome(c, page, false);
    let guest = page.guest().unwrap();
    let (hub, place) = (guest.hub.clone(), guest.place.clone());
    let scripts = Scripts::default();
    lock(&scripts.0).insert(SITE.to_owned(), shelf::Script { mime: "text/javascript".into(), text: script.to_owned() });
    let state = &mut *lock(&hub.state);
    let part = state.parts.get_mut(&place).unwrap();
    let slots = [None, None, Some(5)];
    part.registrations.push(Registration { id: 4, scope: "https://a.test/".into(), via: "imports".into(), slots, checked: SystemTime::now(), gone: false, moving: false });
    let version = Version {
        id: 5,
        url: url(SITE),
        module: false,
        phase: Phase::Activated,
        skips: false,
        hears: true,
        space: AddressSpace::Public,
        headers: Vec::new(),
        fresh: Some(Arc::new(scripts)),
        seen: Weak::new(),
    };
    part.versions.insert(5, version);
    let running = state.run(&hub, &place, 5, None).unwrap();
    (hub.clone(), place, running)
}

#[test]
fn nobody_reaches_the_worker_of_another_place() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    let (hub, place, running) = run(&c, &page, "0");
    let state = &mut *lock(&hub.state);
    assert!(Arc::ptr_eq(&state.alive(&place, 5).unwrap(), &running));
    let others = [
        Place { origin: "https://b.test".into(), ..place.clone() },
        Place { site: "https://b.test".into(), ..place.clone() },
    ];
    for other in others {
        assert!(state.alive(&other, 5).is_none());
        assert_eq!(state.running_at(&other).count(), 0);
        assert!(state.run(&hub, &other, 5, None).is_err());
    }
}

#[test]
fn nothing_is_left_of_a_profile_that_is_closed() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    welcome(&c, &page, false);
    let hub = Arc::downgrade(&page.guest().unwrap().hub);
    drop(page);
    assert!(hub.upgrade().is_some());
    drop(c);
    // Threads of the client may need a moment.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while hub.upgrade().is_some() {
        assert!(std::time::Instant::now() < end, "the hub is still there");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_frame_stays_a_third_party_when_its_data_is_cleared() {
    let c = client(Profile::ephemeral());
    let top = PageSecurity::new(&url("https://top.test/"), &[], None);
    let page = Embedding::new(&top, None).document(&url("https://a.test/"), &[], None);
    welcome(&c, &page, false);
    let guest = page.guest().unwrap();
    let framing = || lock(&guest.hub.state).parts.get(&guest.place).map(|p| p.framing.is_some());
    assert_eq!(framing(), Some(true));
    clear(c.profile(), &|_, _| true);
    assert_eq!(framing(), None);
    guest.told(ServiceNote::new("list", 1, Vec::new()), &page).unwrap();
    assert_eq!(framing(), Some(true));
}

#[test]
fn only_what_came_from_the_network_has_another_address() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    let made = "onfetch = (e) => { const r = new Response('x'); Object.defineProperty(r, 'url', { value: 'https://b.test/' }); e.respondWith(r) }";
    let (_, _, running) = run(&c, &page, made);
    assert!(running.source(1).is_none());
    let texts = ["https://a.test/x", "GET", "cors", "omit", "follow", "default", "", "", "", "", "", "", ""].map(str::to_owned);
    let id = running.begin(ServiceNote::new("fetch", 0, texts.into()), true).unwrap();
    let answer = running.answer(id, std::time::Instant::now() + Duration::from_secs(20), None).flatten().unwrap();
    assert!(!answer.iter().any(|t| t.contains("b.test")), "{answer:?}");
    running.end();
}

#[test]
fn bodies_are_counted_in_bytes() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    let (_, _, running) = run(&c, &page, "onmessage = (e) => e.waitUntil(new Promise(() => {}))");
    let event = |bytes: usize| running.begin(ServiceNote { body: Some(vec![0; bytes]), ..ServiceNote::new("message", 0, Vec::new()) }, true);
    let first = event(40 << 20).unwrap();
    assert!(event(40 << 20).is_none(), "together they are too much");
    assert!(event(10 << 20).is_some());
    // A piece that nobody has asked for breaks the answer off.
    let chunk = ServiceNote { body: Some(vec![0; 9]), ..ServiceNote::new("chunk", first, Vec::new()) };
    running.on_note(chunk, &Weak::new());
    let soon = std::time::Instant::now() + Duration::from_secs(5);
    assert!(running.piece(first, soon, None).unwrap().is_err());
    running.end();
}
