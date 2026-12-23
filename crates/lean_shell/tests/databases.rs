//! IndexedDB of pages: what lasts, for whom, and what is on the disk.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, ClearWhat, Client, ClientConfig, Profile, ProfileMode};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::{clear_data, open_profile};

/// Counts the visits, and keeps a text of 100 KB with each.
const COUNT: &str = "<!doctype html><title>-</title><script>
    let n = 0;
    const told = new Promise(done => {
      const r = indexedDB.open('visits of a.test', 1);
      r.onupgradeneeded = () => r.result.createObjectStore('all', { autoIncrement: true }).createIndex('who', 'who');
      r.onsuccess = () => {
        const t = r.result.transaction('all', 'readwrite');
        const all = t.objectStore('all');
        all.add({ who: 'me', text: 'very private '.repeat(8000) });
        all.index('who').getAll('me').onsuccess = e => {
          n = e.target.result.length;
          if (e.target.result.some(v => v.text.length !== 104000)) n = -1;
        };
        t.oncomplete = () => done(n);
        t.onerror = t.onabort = () => done('error ' + t.error);
      };
      r.onerror = () => done('error ' + r.error);
    });
    told.then(n => { document.title = n; parent.postMessage(n, '*') });
    </script>";
const FRAME: &str = "<!doctype html><title>-</title><script>onmessage = e => { document.title = e.data }</script>
    <iframe src=http://a.test/></iframe>";

fn serve() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(&stream).lines().map_while(Result::ok);
            let path = lines.take_while(|l| !l.is_empty()).next().unwrap_or_default();
            let body = if path.contains("/frame") { FRAME } else { COUNT };
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close";
            let _ = write!(stream, "{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    addr
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_shell-idb-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }

    /// All that is in it.
    fn bytes(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                match f.path() {
                    p if p.is_dir() => walk(&p, out),
                    p => out.push((p.clone(), std::fs::read(p).unwrap())),
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.0, &mut out);
        out
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn client(server: SocketAddr, profile: Profile) -> Arc<Client> {
    Arc::new(Client::new(ClientConfig {
        test_address_spaces: vec![(server, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |_, _| Some(vec![server]))),
        cookie_jar: Some(profile.cookie_jar()),
        profile: Some(profile),
        ..ClientConfig::default()
    }))
}

/// Opens a page, waits for its title, and leaves it open for `then`.
fn visit(client: &Arc<Client>, url: &str, then: impl FnOnce()) -> String {
    let mut arrived = Arrived::fetch(client, &Navigation::to(url), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        s.command(Command::Eval("document.title".into()), Instant::now());
        s.run(Instant::now());
        s.refresh();
        let title = s.take_updates().into_iter().rev().find_map(|u| match u {
            Update::Evaluated(r) => r.ok().filter(|t| t != "-"),
            _ => None,
        });
        if let Some(title) = title {
            then();
            return title;
        }
        assert!(Instant::now() < end, "{url} says nothing");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// `exec` in another test would hold the lock of the profile for a moment.
static ONE: Mutex<()> = Mutex::new(());

#[test]
fn what_pages_store_lasts() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let server = serve();
    for key in [None, Some([5; 32])] {
        let dir = Dir::new(if key.is_some() { "sealed" } else { "plain" });
        let open = || {
            let profile = open_profile(&dir.0, key).unwrap();
            assert_eq!(profile.mode(), ProfileMode::ReadWrite);
            client(server, profile)
        };
        let c = open();
        // Two tabs at a time have the same.
        assert_eq!(visit(&c, "http://a.test/", || assert_eq!(visit(&c, "http://a.test/", || ()), "2")), "1");
        drop(c);
        // The next run of the browser.
        let c = open();
        assert_eq!(visit(&c, "http://a.test/", || ()), "3");
        assert_eq!(visit(&c, "http://www.a.test/", || ()), "1", "another origin");
        // In a page of another site it has others, which last as well.
        assert_eq!(visit(&c, "http://b.test/frame", || ()), "1");
        assert_eq!(visit(&c, "http://b.test/frame", || ()), "2");
        assert_eq!(visit(&c, "http://c.test/frame", || ()), "1");
        assert_eq!(visit(&c, "http://www.a.test/frame", || ()), "4", "the same site");
        drop(c);
        let kept = dir.bytes();
        let has = |text: &[u8]| kept.iter().any(|(_, b)| b.windows(text.len()).any(|w| w == text));
        assert_eq!(has(b"very private"), key.is_none());
        assert_eq!(has(b"visits of a.test"), key.is_none());
        assert!(kept.iter().all(|(p, _)| !p.to_string_lossy().contains(".test")));

        let c = open();
        clear_data(&c, ClearWhat::Cache, None).unwrap();
        assert_eq!(visit(&c, "http://a.test/", || ()), "5");
        clear_data(&c, ClearWhat::Cookies, Some("b.test")).unwrap();
        assert_eq!(visit(&c, "http://b.test/frame", || ()), "1");
        // A page that is still open must not bring anything back.
        visit(&c, "http://a.test/", || clear_data(&c, ClearWhat::All, None).unwrap());
        assert!(!dir.0.join("databases").exists());
        assert_eq!(visit(&c, "http://a.test/", || ()), "1");
    }
}

#[test]
fn a_private_window_leaves_nothing() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let server = serve();
    let c = client(server, Profile::ephemeral());
    assert_eq!(visit(&c, "http://a.test/", || ()), "1");
    assert_eq!(visit(&c, "http://a.test/", || ()), "2", "as long as the window is open");
    assert_eq!(visit(&c, "http://b.test/frame", || ()), "1");
    assert_eq!(visit(&client(server, Profile::ephemeral()), "http://a.test/", || ()), "1");

    // Nor does one that must not write, or that could not keep a secret.
    let dir = Dir::new("others");
    let first = open_profile(&dir.0, None).unwrap();
    let second = open_profile(&dir.0, None).unwrap();
    assert_eq!(second.mode(), ProfileMode::ReadOnly);
    assert_eq!(visit(&client(server, second), "http://a.test/", || ()), "1");
    drop(first);
    let sealed = Profile::open_with_key(&dir.0, Default::default(), [1; 32]).unwrap();
    assert_eq!(visit(&client(server, sealed), "http://a.test/", || ()), "1");
    assert!(!dir.0.join("databases").exists());
}
