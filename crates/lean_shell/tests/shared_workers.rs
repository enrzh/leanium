//! Shared workers: who shares one, what it can do, how long it stays.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, Client, ClientConfig, Profile};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};
use lean_shell::TabStorage;

/// Answers with its name, how many have connected, and what a message asks for.
const WORKER: &str = "
    let count = 0;
    const kinds = {
      what: () => [typeof document, typeof postMessage, typeof onconnect, self instanceof SharedWorkerGlobalScope, location.pathname].join(),
      fetch: async () => (await fetch('/words')).text(),
      far: async () => { try { await fetch('http://b.test/words'); return 'read' } catch (e) { return e.name } },
      import: () => { importScripts('/part.js'); return part },
      timer: () => new Promise((ok) => setTimeout(ok, 1, 'rang')),
      database: () => new Promise((ok, no) => { const r = indexedDB.open('d'); r.onsuccess = () => ok(r.result.name); r.onerror = no }),
      socket: () => new Promise((ok) => { new WebSocket(`ws://${location.host}/words`).onclose = (e) => ok(e.code) }),
      close: () => { close(); return 'closed' },
    };
    onconnect = (e) => {
      count += 1;
      const [port] = e.ports;
      if (e.source !== port || e.data !== '') throw new Error('that is no connect event');
      port.onmessage = async (m) => port.postMessage([name, count, await kinds[m.data]?.() ?? m.data].join(' '));
    };";

/// Path, headers and body.
const FILES: &[(&str, &str, &str)] = &[
    ("/middle", "content-type: text/html", "<iframe src='http://localhost/child'></iframe>"),
    ("/child", "content-type: text/html", r#"<script>
        const safe = isSecureContext;
        Object.defineProperty(self, 'isSecureContext', {value: !safe});
        const w = new SharedWorker('/context.js', 'same');
        w.port.onmessage = e => top.postMessage([safe, e.data].join(), '*');
        w.onerror = () => top.postMessage('worker error', '*');
    </script>"#),
    ("/context.js", "content-type: text/javascript", "
        let count = 0;
        onconnect = e => e.ports[0].postMessage([++count, isSecureContext, typeof crypto.subtle?.digest].join());
    "),
    ("/w.js", "content-type: text/javascript", WORKER),
    ("/m.js", "content-type: text/javascript", "import { part } from '/module.js'; onconnect = (e) => e.ports[0].postMessage(part)"),
    ("/module.js", "content-type: text/javascript", "export const part = 'of a module'"),
    ("/part.js", "content-type: text/javascript", "var part = 'imported'"),
    ("/bad.js", "content-type: text/javascript", "this is no script"),
    ("/lacks.js", "content-type: text/javascript", "import '/bad.js'"),
    ("/throws.js", "content-type: text/javascript", "onconnect = (e) => e.ports[0].postMessage('still there'); throw new Error('no')"),
    ("/text.js", "content-type: text/plain", "0"),
    ("/away.js", "location: http://b.test/w.js", ""),
    ("/words", "content-type: text/plain", "words"),
    ("/strict", "content-type: text/html\r\ncontent-security-policy: worker-src 'none'", "<!doctype html><script>0</script>"),
];

fn serve() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let path = lines.next().unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_owned();
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                let page = ("", "content-type: text/html", "<!doctype html><script>0</script>");
                let (_, head, body) = FILES.iter().find(|f| f.0 == path).unwrap_or(&page);
                let status = if head.starts_with("location") { "302 Found" } else { "200 OK" };
                let _ = write!(stream, "HTTP/1.1 {status}\r\n{head}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            });
        }
    });
    addr
}

fn client() -> Arc<Client> {
    let server = serve();
    Arc::new(Client::new(ClientConfig {
        test_address_spaces: vec![(server, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |_, _| Some(vec![server]))),
        profile: Some(Profile::ephemeral()),
        ..ClientConfig::default()
    }))
}

struct Tab<'a>(PageSession<'a>);

/// Opens a page and closes it after `f`.
fn on<R>(client: &Arc<Client>, url: &str, f: impl FnOnce(&mut Tab) -> R) -> R {
    let mut options = SessionOptions::default();
    options.load.tab = TabStorage::default();
    let mut arrived = Arrived::fetch(client, &Navigation::to(url), options).unwrap();
    let mut tab = Tab(PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap());
    f(&mut tab)
}

impl Tab<'_> {
    fn eval(&mut self, js: &str) -> String {
        self.0.command(Command::Eval(js.into()), Instant::now());
        self.0.run(Instant::now());
        self.0.refresh();
        let answer = self.0.take_updates().into_iter().rev().find_map(|u| match u {
            Update::Evaluated(r) => Some(r.unwrap_or_else(|e| panic!("{js}: {e}"))),
            _ => None,
        });
        answer.unwrap()
    }

    /// Makes a worker, says `what` to it, and returns what it or its error event says.
    fn ask(&mut self, made: &str, what: &str) -> String {
        self.eval(&format!(
            "window.end = ''; try {{ window.w = new SharedWorker({made}); w.onerror = (e) => {{ end = 'is ' + e.type }};
             w.port.onmessage = (e) => {{ end = 'is ' + e.data }}; w.port.postMessage('{what}') }} catch (e) {{ end = 'is ' + e.name }}; 0"
        ));
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let got = self.eval("end");
            if let Some(got) = got.strip_prefix("is ") {
                return got.to_owned();
            }
            assert!(Instant::now() < end, "{made} says nothing to {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn shared_workers_separate_secure_and_insecure_ancestors() {
    let c = client();
    on(&c, "http://a.localhost/", |tab| {
        tab.eval("window.answers = []; onmessage = e => answers.push(e.data); 0");
        // Same third-party origin and top-level site, with or without an insecure ancestor.
        let direct = "http://localhost/child";
        let nested = "http://b.test/middle";
        for (i, url) in [direct, nested, nested, direct].iter().enumerate() {
            tab.eval(&format!("document.body.appendChild(document.createElement('iframe')).src = '{url}'"));
            let end = Instant::now() + Duration::from_secs(20);
            while tab.eval("answers.length") == i.to_string() {
                assert!(Instant::now() < end, "no reply from {url}, got {}", tab.eval("answers.join(';')"));
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(
            tab.eval("answers.join(';')"),
            "true,1,true,function;false,1,false,undefined;false,2,false,undefined;true,2,true,function"
        );
    });
}

#[test]
fn two_pages_share_one_until_both_are_gone() {
    let c = client();
    on(&c, "http://a.test/", |one| {
        assert_eq!(one.ask("'/w.js', 'n'", "x"), "n 1 x");
        on(&c, "http://a.test/other", |two| {
            assert_eq!(two.ask("'/w.js', { name: 'n' }", "x"), "n 2 x");
            // Another name is another worker, and so is another origin.
            assert_eq!(two.ask("'/w.js'", "x"), " 1 x");
        });
        on(&c, "http://b.test/", |other| assert_eq!(other.ask("'/w.js', 'n'", "x"), "n 1 x"));
        assert_eq!(one.ask("'/w.js', 'n'", "x"), "n 3 x");
        // That one went with its page.
        assert_eq!(one.ask("'/w.js'", "x"), " 1 x");
    });
    on(&c, "http://a.test/", |t| {
        assert_eq!(t.ask("'/w.js', 'n'", "x"), "n 1 x");
        // One that has closed itself makes room for the next.
        assert_eq!(t.ask("'/w.js', 'n'", "close"), "n 2 closed");
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(t.ask("'/w.js', 'n'", "x"), "n 1 x");
    });
}

#[test]
fn it_has_what_workers_have() {
    let c = client();
    on(&c, "http://a.test/", |t| {
        let mut ask = |what: &str| t.ask("'/w.js', 'n'", what).splitn(3, ' ').nth(2).unwrap_or_default().to_owned();
        assert_eq!(ask("what"), "undefined,undefined,function,true,/w.js");
        assert_eq!(ask("fetch"), "words");
        assert_eq!(ask("far"), "TypeError");
        assert_eq!(ask("import"), "imported");
        assert_eq!(ask("timer"), "rang");
        assert_eq!(ask("database"), "d");
        // The server knows no WebSockets.
        assert_eq!(ask("socket"), "1006");
        assert_eq!(t.ask("'/m.js', { type: 'module' }", ""), "of a module");
        assert_eq!(t.ask("URL.createObjectURL(new Blob(['onconnect = (e) => e.ports[0].postMessage(name)'])), 'blob'", ""), "blob");
    });
}

#[test]
fn what_does_not_run_is_an_error() {
    let c = client();
    on(&c, "http://a.test/", |t| {
        for script in ["'/bad.js'", "'/text.js'", "'/away.js'", "'/lacks.js', { type: 'module' }"] {
            assert_eq!(t.ask(script, ""), "error", "{script}");
        }
        assert_eq!(t.ask("'http://b.test/w.js'", ""), "SecurityError");
        assert_eq!(t.ask("'http://['", ""), "SyntaxError");
        assert_eq!(t.ask("'/w.js', { type: 'x' }", ""), "TypeError");
        assert_eq!(t.ask("'/throws.js'", ""), "still there");
        // It runs, but not so.
        assert_eq!(t.ask("'/throws.js', { type: 'module' }", ""), "error");
    });
    on(&c, "http://a.test/strict", |t| assert_eq!(t.ask("'/w.js'", ""), "error"));
}
