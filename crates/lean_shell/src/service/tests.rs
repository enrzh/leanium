use lean_js::ParcelRoom;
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

fn version(id: u32, phase: Phase, script: &str) -> Version {
    let scripts = Scripts::default();
    lock(&scripts.0).insert(SITE.to_owned(), shelf::Script { mime: "text/javascript".into(), text: script.to_owned() });
    Version {
        id,
        url: url(SITE),
        module: false,
        phase,
        skips: false,
        hears: true,
        space: AddressSpace::Public,
        headers: Vec::new(),
        fresh: Some(Arc::new(scripts)),
        seen: Weak::new(),
    }
}

fn registration(slots: [Option<u32>; 3]) -> Registration {
    Registration { id: 4, scope: "https://a.test/".into(), via: "imports".into(), slots, checked: SystemTime::now(), gone: false, moving: false }
}

/// A directory for a profile, which goes in the end.
struct Dir(std::path::PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        Dir(std::env::temp_dir().join(format!("leanium-{name}-{}", std::process::id())))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn shelf(profile: &Profile) -> Arc<Shelf> {
    let site = PageSecurity::new(&url("https://a.test/"), &[], None).cache_site();
    let shelf = Shelf::new(Place { origin: "https://a.test".into(), site }, Weak::new());
    shelf.load(profile);
    Arc::new(shelf)
}

/// Has a worker run for a page of `SITE`, as if it was installed.
fn run(c: &Arc<Client>, page: &PageSecurity, script: &str) -> (Arc<Hub>, Place, Arc<Running>) {
    welcome(c, page, false);
    let guest = page.guest().unwrap();
    let (hub, place) = (guest.hub.clone(), guest.place.clone());
    let state = &mut *lock(&hub.state);
    let part = state.parts.get_mut(&place).unwrap();
    part.registrations.push(registration([None, None, Some(5)]));
    part.versions.insert(5, version(5, Phase::Activated, script));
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

/// Has workers run in processes that take what they are told, and say nothing.
fn starts_silent_ones(c: &Arc<Client>) {
    service_workers_apart(c, Arc::new(|mut workshop: Workshop| {
        let _reports = workshop.reports();
        while workshop.next(|_| true) {}
        Ok(())
    }));
}

/// Does something that must not wait for a lock that it has itself.
fn in_time(what: impl FnOnce() + Send + 'static) {
    let (done, end) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        what();
        done.send(()).unwrap();
    });
    end.recv_timeout(Duration::from_secs(20)).expect("it locks itself");
}

#[test]
fn a_worker_that_does_not_say_that_it_ran_is_told_only_so_much() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    starts_silent_ones(&c);
    let (hub, _, running) = run(&c, &page, "0");
    let ask = || hub.told_by(&running, "clients", 7, &["1".to_owned()], None);
    (0..1000).for_each(|_| ask());
    assert_eq!(running.waiting(), (1000, 1000, 0));
    // Its questions fail now, but it goes on.
    ask();
    assert_eq!(running.waiting(), (1001, 1000, 1));
    assert!(!running.is_over());
    // Its events are counted for themselves, also those that it says are over.
    let event = || running.begin(ServiceNote { body: Some(vec![0; 40 << 20]), ..ServiceNote::new("message", 0, Vec::new()) }, false);
    let first = event().unwrap();
    running.on_note(ServiceNote::new("settled", first, vec!["1".into()]), &Weak::new());
    assert!(event().is_none());
    // One that asks on and on is ended.
    (0..5000).for_each(|_| ask());
    assert!(running.waiting().0 <= 2001);
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while !running.is_over() || running.waiting().0 > 0 {
        assert!(std::time::Instant::now() < end, "it goes on");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn messages_are_sent_and_dropped_without_the_lock_of_the_hub() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    starts_silent_ones(&c);
    let (hub, _, running) = run(&c, &page, "0");
    let guest = page.guest().unwrap();
    let theirs = hub.clone();
    guest.listen(Bell::of(Arc::new(move || drop(lock(&theirs.state)))), None);
    let parcel = ParcelRoom::default().parcel(vec![1], Vec::new(), &[]);
    let (theirs, worker, to) = (hub.clone(), running.clone(), vec![guest.id.clone()]);
    in_time(move || theirs.told_by(&worker, "post", 0, &to, parcel));
    assert_eq!(guest.news().iter().map(|n| n.what.as_str()).collect::<Vec<_>>(), ["message"]);
    // A message with a port that waits for a worker which ends. The port says so.
    let (closed, says) = std::sync::mpsc::channel();
    let theirs = Mutex::new((hub.clone(), closed));
    let room = ParcelRoom::default().with_ports(false, move |_, note| {
        let (hub, closed) = &*lock(&theirs);
        drop(lock(&hub.state));
        let _ = closed.send(note.what);
    });
    let parcel = room.parcel(vec![1], Vec::new(), &[1]);
    assert!(running.begin(ServiceNote { parcel, ..ServiceNote::new("message", 0, Vec::new()) }, false).is_some());
    let profile = c.profile().clone();
    in_time(move || clear(&profile, &|_, _| true));
    assert_eq!(says.recv_timeout(Duration::from_secs(20)).as_deref(), Ok("port-closed"));
}

#[test]
fn an_active_version_and_one_that_waits_are_both_kept() {
    let dir = Dir::new("two-versions");
    {
        let profile = crate::open_profile(&dir.0, None).unwrap();
        let shelf = shelf(&profile);
        let (one, two) = (version(5, Phase::Activated, "1"), version(6, Phase::Installed, "2"));
        shelf.keep(&registration([None, None, Some(5)]), Some(&one), None, None);
        assert!(!shelf.is_settled());
        assert_eq!(shelf.settle().iter().map(|w| w.0).collect::<Vec<_>>(), [5]);
        assert!(shelf.is_settled());
        shelf.keep(&registration([None, Some(6), Some(5)]), Some(&one), Some(&two), None);
        assert_eq!(shelf.settle().iter().map(|w| w.0).collect::<Vec<_>>(), [5, 6]);
    }
    {
        let profile = crate::open_profile(&dir.0, None).unwrap();
        let shelf = shelf(&profile);
        let (registrations, versions) = shelf.load(&profile);
        assert_eq!(registrations.iter().map(|r| r.slots).collect::<Vec<_>>(), [[None, Some(6), Some(5)]]);
        let phase = |id: u32| versions.iter().find(|v| v.id == id).map(|v| v.phase);
        assert_eq!((phase(5), phase(6)), (Some(Phase::Activated), Some(Phase::Installed)));
        assert!(shelf.scripts(5).is_some() && shelf.scripts(6).is_some());
        // The second one takes over.
        shelf.keep(&registration([None, None, Some(6)]), Some(&version(6, Phase::Activating, "2")), None, Some(5));
        // Whoever reads finds what is still to be written.
        assert!(shelf.scripts(5).is_none());
    }
    // The browser has ended while it was being activated. That goes on when
    // somebody comes.
    let c = client(crate::open_profile(&dir.0, None).unwrap());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    welcome(&c, &page, false);
    let guest = page.guest().unwrap();
    let phase = || {
        let state = lock(&guest.hub.state);
        let part = state.parts.get(&guest.place)?;
        assert_eq!(part.registrations.first()?.slots, [None, None, Some(6)]);
        part.versions.get(&6).map(|v| v.phase)
    };
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while phase() != Some(Phase::Activated) {
        assert!(std::time::Instant::now() < end, "{:?}", phase());
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn bodies_that_no_cache_has_go_after_a_restart() {
    let dir = Dir::new("lost-veils");
    let veil = shelf::Veil { status: 200, url: "https://b.test/".into(), headers: Vec::new(), body: vec![1; 9] };
    {
        let profile = crate::open_profile(&dir.0, None).unwrap();
        assert!(shelf(&profile).veil("lost", &veil));
    }
    let c = client(crate::open_profile(&dir.0, None).unwrap());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    welcome(&c, &page, false);
    let guest = page.guest().unwrap();
    let has = |name: &str| {
        let state = &mut *lock(&guest.hub.state);
        state.parts.get_mut(&guest.place).is_some_and(|p| p.shelf.veiled(name).is_some())
    };
    assert!(has("lost"));
    // One that has just come is not in a cache yet.
    assert!(lock(&guest.hub.state).parts.get_mut(&guest.place).unwrap().shelf.veil("new", &veil));
    let (_, _, running) = run(&c, &page, "0");
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while has("lost") {
        assert!(std::time::Instant::now() < end, "it is still there");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(has("new"));
    running.end();
}

#[test]
fn a_slow_disk_holds_up_only_who_needs_it() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    let (hub, place, running) = run(&c, &page, "0");
    let shelf = hub.shelf(&place).unwrap();
    let busy = shelf.busy();
    // The worker wants a copy of a body, and one that was just installed is written down.
    let (theirs, to) = (running.clone(), Arc::downgrade(&hub));
    let copies = std::thread::spawn(move || theirs.on_note(ServiceNote::new("keep", 7, vec!["old".into(), "new".into()]), &to));
    let (theirs, at) = (hub.clone(), place.clone());
    let writes = std::thread::spawn(move || {
        let _later = Later(&theirs, &at);
        let state = &mut *lock(&theirs.state);
        let part = state.parts.get(&at).unwrap();
        part.shelf.keep(&part.registrations[0], part.versions.get(&5), None, None);
    });
    std::thread::sleep(Duration::from_millis(100));
    // Meanwhile the hub is there for all others, and for the documents of this site.
    // The page itself stays here, as its end waits for what is to be written.
    let (theirs, same) = (c.clone(), page.clone());
    in_time(move || {
        welcome(&theirs, &PageSecurity::new(&url("https://b.test/"), &[], None), false);
        same.guest().unwrap().told(ServiceNote::new("list", 1, Vec::new()), &same).unwrap();
        drop(lock(&hub.state));
    });
    assert!(!copies.is_finished() && !writes.is_finished());
    drop(busy);
    copies.join().unwrap();
    writes.join().unwrap();
    assert!(shelf.is_settled() && shelf.scripts(5).is_some());
    running.end();
}

#[test]
fn what_is_read_while_the_user_removes_it_does_not_come_back() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    let (hub, place, running) = run(&c, &page, "0");
    let old = hub.shelf(&place).unwrap();
    clear(c.profile(), &|_, _| true);
    assert!(old.is_closed() && hub.shelf(&place).is_none());
    let state = hub.open(c.profile(), &place, None);
    let part = state.parts.get(&place).unwrap();
    assert!(!Arc::ptr_eq(&part.shelf, &old) && part.registrations.is_empty());
    drop(state);
    running.end();
}

/// In the process of a far frame the documents further out are not known.
#[test]
fn a_far_frame_in_an_unsafe_page_has_no_workers() {
    let has = |around: Option<&str>, safe: bool| {
        let embedding = Embedding::far(around, 3, &[], &Default::default()).in_safe_page(safe);
        let frame = embedding.document(&url("https://a.test/"), &[], None);
        let inner = Embedding::new(&frame, None).document(&url("https://a.test/inner"), &[], None);
        assert_eq!(may_have(&frame), may_have(&inner));
        may_have(&frame)
    };
    assert!(has(Some("https://b.test"), true) && has(None, true));
    assert!(!has(Some("https://b.test"), false) && !has(None, false) && !has(Some("http://b.test"), true));
}

#[test]
fn notification_click_controls_only_its_own_clients() {
    struct Browser {
        net: Weak<Client>,
        client: String,
        actions: Mutex<Vec<WindowAction>>,
    }
    impl ServiceWindows for Browser {
        fn show(
            &self,
            origin: &str,
            title: &str,
            _: &str,
            click: Box<dyn FnOnce() + Send>,
        ) -> bool {
            assert_eq!((origin, title), ("https://a.test", "Inbox"));
            click();
            true
        }

        fn request(&self, action: WindowAction, complete: Box<dyn FnOnce(Option<String>) + Send>) {
            let opens = matches!(&action, WindowAction::Open(..));
            lock(&self.actions).push(action);
            if opens {
                let opened = PageSecurity::new(&url("https://a.test/new"), &[], None);
                welcome(&self.net.upgrade().unwrap(), &opened, false);
                complete(opened.service_client_id());
            } else {
                complete(Some(self.client.clone()));
            }
        }
    }

    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    let script = r#"
        async function denied(p, name) {
            try { await p } catch (e) { if (e.name === name) return; throw e }
            throw Error('unexpected success');
        }
        onactivate = e => e.waitUntil((async () => {
            await clients.claim();
            const [client] = await clients.matchAll();
            await denied(client.focus(), 'InvalidAccessError');
            await denied(client.navigate('https://b.test/'), 'TypeError');
            await registration.showNotification('Inbox', {data: {path: 'mail#42'}});
        })());
        onnotificationclick = e => e.waitUntil((async () => {
            const [client] = await clients.matchAll();
            if (client) {
                const focused = await client.focus();
                await focused.navigate(e.notification.data.path);
            } else {
                const opened = await clients.openWindow('/new');
                if (opened.url !== 'https://a.test/new') throw Error('wrong client');
            }
            await denied(clients.openWindow('/twice'), 'InvalidAccessError');
            client?.postMessage('done');
        })());
    "#;
    let (_, _, worker) = run(&c, &page, script);
    let id = page.service_client_id().unwrap();
    let browser = Arc::new(Browser {
        net: Arc::downgrade(&c),
        client: id.clone(),
        actions: Mutex::default(),
    });
    service_windows(&c, browser.clone());
    let activate = worker
        .begin(ServiceNote::new("activate", 0, Vec::new()), true)
        .unwrap();
    worker.settle(activate).unwrap();
    let guest = page.guest().unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !guest.news().iter().any(|n| n.what == "message") {
        assert!(std::time::Instant::now() < until, "click did not complete");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(guest);
    drop(page);
    let click = ServiceNote::new(
        "notificationclick",
        0,
        vec!["Inbox".into(), "".into(), "null".into()],
    );
    worker.settle(worker.begin(click, true).unwrap()).unwrap();
    let mut by = PageSecurity::new(&url(SITE), &[], Some(AddressSpace::Public)).as_initiator();
    by.referrer_policy = crate::security::ReferrerPolicy::NoReferrer;
    assert_eq!(
        *lock(&browser.actions),
        [
            WindowAction::Focus(id.clone()),
            WindowAction::Navigate(id, "https://a.test/mail#42".into(), by.clone()),
            WindowAction::Open("https://a.test/new".into(), by),
        ]
    );
    worker.end();
}
