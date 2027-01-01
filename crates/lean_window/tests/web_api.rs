//! What pages find with functions of the web platform, with and without page processes. The
//! clipboard is that of the test, not of the user.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);

/// Path, headers and body.
type File = (&'static str, &'static str, Vec<u8>);

/// The heads of the requests.
type Heads = Arc<Mutex<Vec<String>>>;

const HTML: &str = "content-type: text/html\r\n";

/// A server with these files.
fn serve(files: Vec<File>) -> (String, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let heads = Heads::default();
    let seen = heads.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
            let head: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
            let path = head.first().and_then(|l| l.split(' ').nth(1)).unwrap_or_default().to_owned();
            seen.lock().unwrap().push(head.join("\n"));
            let file = files.iter().find(|f| path.split('?').next() == Some(f.0));
            let (status, headers, body) = file.map_or(("404 X", "", &[][..]), |f| ("200 OK", f.1, &f.2));
            let _ = write!(stream, "HTTP/1.1 {status}\r\nconnection: close\r\ncache-control: no-store\r\n{headers}content-length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(body);
        }
    });
    (at, heads)
}

struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
}

impl Bench {
    fn new(page_processes: bool, options: Options) -> Bench {
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options { page_processes, page_processes_given: true, page_program, system_pressure: false, ..options };
        Bench { b: Browser::new(options, SIZE, 1.0, waker), pixels: vec![0; (SIZE.0 * SIZE.1) as usize], wake }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn titled(&mut self, title: &str) {
        let start = Instant::now();
        while self.b.title() != title {
            assert!(start.elapsed() < Duration::from_secs(20), "waiting for {title:?}, there is {:?}", self.b.title());
            self.step();
        }
    }

    fn open(&mut self, url: &str) {
        self.b.navigate(url, Instant::now());
        self.step();
    }
}

#[test]
fn there_is_no_touch_screen() {
    let page = "<!doctype html><script>document.title = ['(pointer: fine)', '(any-pointer: coarse)', '(hover: hover)', '(any-hover: none)'].map((q) => matchMedia(q).matches)
        .concat('ontouchstart' in window, navigator.maxTouchPoints).join()</script>";
    let (at, _) = serve(vec![("/", HTML, page.into())]);
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, Options::default());
        t.open(&at);
        t.titled("true,false,true,false,false,0");
    }
}

#[test]
fn servers_hear_the_languages_that_scripts_find() {
    let page = "<!doctype html><link rel=stylesheet href=/a.css><script src=/a.js></script><script>
        const worker = new Promise((r) => { new Worker('/w.js').onmessage = (e) => r(e.data); });
        const frame = new Promise((r) => { onmessage = (e) => r(e.data); });
        const other = document.createElement('iframe');
        other.src = `http://localhost:${location.port}/frame`;
        document.documentElement.append(other);
        Promise.all([worker, frame, fetch('/data').then((r) => r.status)]).then((all) => { document.title = [navigator.languages, ...all].join(' '); });
        </script>";
    let script = "content-type: text/javascript\r\n";
    let files = vec![
        ("/", HTML, page.into()),
        ("/a.css", "content-type: text/css\r\n", Vec::new()),
        ("/a.js", script, Vec::new()),
        ("/w.js", script, "postMessage(`${navigator.languages}`)".into()),
        ("/frame", HTML, "<!doctype html><script>parent.postMessage(`${navigator.languages}`, '*')</script>".into()),
        ("/data", "", Vec::new()),
    ];
    let (at, heads) = serve(files);
    for page_processes in [false, true] {
        for (languages, both, header) in [(vec!["de-DE", "en-GB", "fr"], "de-DE,en-GB", "de-DE,en-GB;q=0.9"), (vec![], "en-US,en", "en-US,en;q=0.9")] {
            heads.lock().unwrap().clear();
            let languages = languages.into_iter().map(str::to_owned).collect();
            let mut t = Bench::new(page_processes, Options { languages, ..Options::default() });
            t.open(&at);
            t.titled(&format!("{both} {both} {both} 200"));
            let heads = heads.lock().unwrap();
            for path in ["/", "/a.css", "/a.js", "/w.js", "/frame", "/data"] {
                let head = heads.iter().find(|h| h.starts_with(&format!("GET {path} "))).unwrap_or_else(|| panic!("no request for {path}"));
                let said: Vec<&str> = head.lines().filter_map(|l| l.split_once(": ")).filter(|(k, _)| k.eq_ignore_ascii_case("accept-language")).map(|(_, v)| v).collect();
                assert_eq!(said, [header], "{path}, {page_processes}");
            }
        }
    }
}

#[test]
fn scripts_read_the_rules_of_sheets_that_are_open_to_them() {
    const CSS: &str = "content-type: text/css\r\n";
    let (far, _) = serve(vec![
        ("/closed.css", CSS, "#a { width: 1px }".into()),
        ("/open.css", "content-type: text/css\r\naccess-control-allow-origin: *\r\n", "#a { width: 2px }".into()),
    ]);
    let page = format!(
        "<!doctype html><link rel=stylesheet href='{far}/closed.css'><link rel=stylesheet href='{far}/open.css'>
        <link rel=stylesheet crossorigin href='{far}/open.css?c'><link rel=stylesheet href=/own.css><div id=a>x</div><script>
        const of = (f) => {{ try {{ return f(); }} catch (e) {{ return e.name; }} }};
        onload = () => {{
          const all = [...document.styleSheets].map((s) => of(() => s.cssRules[0].style.width));
          const [closed, , cors, own] = document.styleSheets;
          all.push(of(() => closed.insertRule('p {{}}')), of(() => closed.deleteRule(0)), getComputedStyle(a).width);
          own.insertRule('#a {{ width: 4px }}', 1);
          cors.insertRule('#a {{ height: 5px !important }}');
          // Without asking for the layout before the next frame.
          requestAnimationFrame(() => requestAnimationFrame(() => {{ document.title = [...all, a.offsetWidth, a.offsetHeight].join(' '); }}));
        }};
        </script>"
    );
    let (at, _) = serve(vec![("/", HTML, page.into()), ("/own.css", CSS, "#a { width: 3px }".into())]);
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, Options::default());
        t.open(&at);
        t.titled("SecurityError SecurityError 2px 3px SecurityError SecurityError 3px 4 5");
    }
}

#[test]
fn scripts_bring_fonts() {
    let Ok(impact) = std::fs::read("/System/Library/Fonts/Supplemental/Impact.ttf") else { return };
    let page = "<!doctype html><style>span{font:40px serif;display:inline-block}</style><span id=a style='font-family:Impact'>mmmm</span><span id=b>mmmm</span><span id=c>mmmm</span>
        <span id=d>mmmm</span><script>(async () => {
        const w = (e) => e.offsetWidth, out = [], plain = w(d);
        b.style.fontFamily = 'Far, serif'; c.style.fontFamily = 'Near, serif';
        out.push(w(b) === plain);
        const far = new FontFace('Far', 'url(/a.ttf)');
        document.fonts.add(far);
        out.push(far.status, document.fonts.status);
        await document.fonts.ready;
        out.push(far.status, w(b) === w(a));
        const near = new FontFace('Near', await (await fetch('/a.ttf')).arrayBuffer());
        document.fonts.add(near);
        out.push(w(c) === w(a));
        d.style.fontFamily = 'Sheet';
        const list = await document.fonts.load('40px Sheet', 'm');
        out.push(list.length, w(d) === w(a), document.fonts.check('40px Sheet', 'm'));
        const blob = new FontFace('Blob', `url(${URL.createObjectURL(new Blob([await (await fetch('/a.ttf')).arrayBuffer()]))})`);
        out.push((await blob.load()).status);
        document.fonts.clear();
        out.push(w(b) === plain, w(d) === w(a));
        document.title = out.join();
        })().catch((e) => { document.title = 'failed: ' + e; });</script><style>@font-face{font-family:Sheet;src:url(/a.ttf)}</style>";
    let (at, _) = serve(vec![("/", HTML, page.into()), ("/a.ttf", "content-type: font/ttf\r\n", impact)]);
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, Options::default());
        t.open(&at);
        t.titled("true,loading,loading,loaded,true,true,1,true,true,loaded,true,true");
    }
}

/// The browser shows PDF files itself on a Mac and says so, whatever its name: a list without plugins
/// says that it cannot. Google refuses to sign in with a browser that says that. The names are those
/// of the HTML standard, "PDF viewing support".
#[test]
fn a_browser_that_shows_pdf_files_says_so() {
    let page = "<!doctype html><script>
        const { plugins: p, mimeTypes: m } = navigator;
        document.title = [navigator.pdfViewerEnabled, p.length, [...p].map((x) => x.name), [...m].map((x) => x.type),
            p[0]?.[0] === m[0], m[1]?.enabledPlugin === p[0], !navigator.userAgent.includes('Chrome')].join('|');
        </script>";
    let (at, _) = serve(vec![("/", HTML, page.into())]);
    let names = "PDF Viewer,Chrome PDF Viewer,Chromium PDF Viewer,Microsoft Edge PDF Viewer,WebKit built-in PDF";
    let want = if cfg!(target_os = "macos") {
        format!("true|5|{names}|application/pdf,text/pdf|true|true|true")
    } else {
        "false|0|||false|false|true".to_owned()
    };
    for page_processes in [false, true] {
        let mut t = Bench::new(page_processes, Options::default());
        t.open(&at);
        t.titled(&want);
    }
}

/// The same words on every Mac, for servers and for all scripts.
#[test]
fn the_system_is_named_as_in_every_browser() {
    let page = "<!doctype html><script>const say = (n) => `${n.platform}|${n.userAgent}`;
        const worker = new Promise((r) => { new Worker('/w.js').onmessage = (e) => r(e.data); });
        const frame = new Promise((r) => { onmessage = (e) => r(e.data); });
        const other = document.createElement('iframe');
        other.src = `http://localhost:${location.port}/frame`;
        document.documentElement.append(other);
        Promise.all([worker, frame, fetch('/data').then(() => say(navigator))]).then((all) => {
            document.title = all.every((s) => s === all[0]) && typeof navigator.userAgentData === 'undefined' ? all[0] : `different: ${all}`;
        });</script>";
    let files = vec![
        ("/", HTML, page.into()),
        ("/w.js", "content-type: text/javascript\r\n", "postMessage(`${navigator.platform}|${navigator.userAgent}`)".into()),
        ("/frame", HTML, "<!doctype html><script>parent.postMessage(`${navigator.platform}|${navigator.userAgent}`, '*')</script>".into()),
        ("/data", "", Vec::new()),
    ];
    let (at, heads) = serve(files);
    let agent = lean_net::user_agent();
    assert!(agent.starts_with("Mozilla/5.0 (Macintosh; ") && agent.contains(" Leanium/"), "{agent}");
    assert!(!["Chrome", "Firefox", "Version/", "Edg", "compatible"].iter().any(|w| agent.contains(w)), "{agent}");
    for page_processes in [false, true] {
        heads.lock().unwrap().clear();
        let mut t = Bench::new(page_processes, Options::default());
        t.open(&at);
        t.titled(&format!("MacIntel|{agent}"));
        let heads = heads.lock().unwrap();
        for path in ["/", "/w.js", "/frame", "/data"] {
            let head = heads.iter().find(|h| h.starts_with(&format!("GET {path} "))).unwrap_or_else(|| panic!("no request for {path}"));
            let said: Vec<&str> = head.lines().filter_map(|l| l.split_once(": ")).filter(|(k, _)| k.eq_ignore_ascii_case("user-agent")).map(|(_, v)| v).collect();
            assert_eq!(said, [agent.as_str()], "{path}, {page_processes}");
        }
    }
}

#[test]
fn profile_user_agent_reaches_requests_frames_and_workers() {
    let identity = "[navigator.userAgent, navigator.appVersion, navigator.platform, (navigator.userAgentData?.brands ?? []).map(b => JSON.stringify(b.brand) + ';v=' + JSON.stringify(b.version)).join(', ')].join('|')";
    let page = r#"<!doctype html><script>
        const worker = new Promise(r => new Worker('/w.js').onmessage = e => r(e.data));
        const shared = new SharedWorker('/shared.js');
        const reply = new Promise(r => shared.port.onmessage = e => r(e.data));
        const frame = new Promise(r => onmessage = e => r(e.data));
        const other = document.createElement('iframe');
        other.src = 'http://localhost:' + location.port + '/frame';
        document.documentElement.append(other);
        const sw = navigator.serviceWorker;
        const service = sw.register('/sw.js').then(() => sw.ready).then(reg => new Promise(r => {
            sw.onmessage = e => r(e.data);
            reg.active.postMessage('identity');
        }));
        Promise.all([worker, reply, frame, service, fetch('/data').then(() => IDENTITY)]).then(all => {
            document.title = all.every(s => s === all[0]) ? all[0] : 'different: ' + all;
        }).catch(e => document.title = String(e));
        </script>"#.replace("IDENTITY", identity);
    let js = "content-type: text/javascript\r\n";
    let (at, heads) = serve(vec![
        ("/", HTML, page.into()),
        ("/w.js", js, format!("postMessage({identity})").into()),
        ("/shared.js", js, format!("onconnect = e => e.ports[0].postMessage({identity})").into()),
        ("/sw.js", js, format!("addEventListener('message', e => e.source.postMessage({identity}))").into()),
        ("/frame", HTML, format!("<!doctype html><script>parent.postMessage({identity}, '*')</script>").into()),
        ("/data", "", Vec::new()),
    ]);
    let default = lean_net::user_agent();
    for (choice, agent) in [
        ("chrome", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/160.0.0.0 Safari/537.36"),
        ("safari", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Safari/605.1.15"),
        ("unknown", default.as_str()),
        ("leanium", default.as_str()),
    ] {
        for separate in [false, true] {
            heads.lock().unwrap().clear();
            let dir = std::env::temp_dir().join(format!("leanium-agent-{}-{choice}-{separate}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let profile = lean_net::Profile::open(&dir).unwrap();
            profile.write_own("settings", format!("leanium-settings 1\nuser-agent {choice}\n").as_bytes()).unwrap();
            let mut t = Bench::new(separate, Options { profile: Some(profile), ..Options::default() });
            t.open(&at);
            let start = Instant::now();
            while !t.b.title().contains('|') && start.elapsed() < Duration::from_secs(20) {
                t.step();
            }
            let title = t.b.title().to_owned();
            drop(t);
            std::fs::remove_dir_all(dir).unwrap();
            let heads = heads.lock().unwrap();
            for path in ["/", "/w.js", "/shared.js", "/sw.js", "/frame", "/data"] {
                let head = heads.iter().find(|h| h.starts_with(&format!("GET {path} "))).unwrap_or_else(|| panic!("no request for {path}, {title}"));
                let said: Vec<_> = head.lines().filter_map(|l| l.split_once(": ")).filter(|(k, _)| k.eq_ignore_ascii_case("user-agent")).map(|(_, v)| v).collect();
                assert_eq!(said, [agent], "{path}, {separate}, {title}");
                // Servers and scripts hear the same brands, and only those of Chrome.
                let hint: Vec<_> = head.lines().filter_map(|l| l.split_once(": ")).filter(|(k, _)| k.eq_ignore_ascii_case("sec-ch-ua")).map(|(_, v)| v).collect();
                assert_eq!(hint.concat(), title.rsplit('|').next().unwrap(), "{path}, {separate}");
                assert_eq!(hint.len(), usize::from(choice == "chrome"), "{path}, {separate}");
            }
            assert!(title.starts_with(&format!("{agent}|{}|MacIntel|", &agent[8..])), "{choice}, {separate}, {title}");
        }
    }
}
