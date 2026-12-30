// Synthetic top-level windows only, with distinct loopback origins.
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_window::input::Mods;
use lean_window::ui::HEIGHT;
use lean_window::{Browser, Options};

const SIZE: (u32, u32) = (600, 400);
struct Bench {
    b: Browser,
    pixels: Vec<u32>,
    wake: Receiver<()>,
    dir: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    fn new(name: &str, page_processes: bool) -> Bench {
        let dir = std::env::temp_dir().join(format!(
            "lean_window-contact-{name}-{page_processes}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, wake) = channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let page_program = page_processes.then(|| env!("CARGO_BIN_EXE_leanium-page").into());
        let options = Options {
            page_processes,
            page_program,
            downloads: Some(dir.clone()),
            ..Options::default()
        };
        Bench {
            b: Browser::new(options, SIZE, 1.0, waker),
            pixels: vec![0; (SIZE.0 * SIZE.1) as usize],
            wake,
            dir,
        }
    }

    fn step(&mut self) {
        let _ = self.wake.recv_timeout(Duration::from_millis(5));
        self.b.update(Instant::now());
        if self.b.needs_frame() {
            self.b.draw(&mut self.pixels, Instant::now());
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Browser) -> bool) {
        let start = Instant::now();
        while !done(&mut self.b) {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "waiting for: {what}; {:?} at {:?}",
                self.b.title(),
                self.b.address()
            );
            self.step();
        }
    }

    fn titled(&mut self, title: &str) {
        self.until(title, |b| {
            b.title() == title && b.complete() && !b.loading()
        });
    }

    fn shop(&mut self, base: &str) {
        self.b.navigate(base, Instant::now());
        self.titled("shop");
        self.until("settled", |b| b.settled());
    }

    /// Clicks on the line with this number.
    fn click(&mut self, line: f32) {
        self.b.pointer_moved(20.0, HEIGHT + 20.0 + 40.0 * line);
        self.b.pointer_pressed(Mods::default(), Instant::now());
        self.b.pointer_released(false, Instant::now());
    }
}
struct Servers {
    threads: Vec<(std::net::SocketAddr, std::thread::JoinHandle<()>)>,
    running: Arc<std::sync::atomic::AtomicBool>,
    recv: Receiver<(String, String)>,
}

impl Drop for Servers {
    fn drop(&mut self) {
        self.running
            .store(false, std::sync::atomic::Ordering::Release);
        for (addr, thread) in self.threads.drain(..) {
            let _ = std::net::TcpStream::connect(addr);
            let _ = thread.join();
        }
    }
}

fn serve(
    a: TcpListener,
    b: TcpListener,
    parent: String,
    child: String,
    dst: &str,
    mode: &str,
) -> Servers {
    let (send, recv) = channel();
    let mut threads = Vec::new();
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    for (listener, body) in [(a, parent), (b, child)] {
        let tx = send.clone();
        let running = running.clone();
        let dst = dst.to_owned();
        let mode = mode.to_owned();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                if !running.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut block = [0; 2048];
                while !buf.windows(4).any(|x| x == b"\r\n\r\n") {
                    match s.read(&mut block) {
                        Ok(n) if n > 0 => buf.extend_from_slice(&block[..n]),
                        _ => break,
                    }
                }
                let req = String::from_utf8_lossy(&buf);
                let route = req.split_whitespace().nth(1).unwrap_or("");
                if route == "/go" || route == "/end" {
                    let refer = req
                        .lines()
                        .find(|l| l.to_lowercase().starts_with("referer:"))
                        .unwrap_or("");
                    let _ = tx.send((route.to_string(), refer.to_string()));
                }
                let extra = match (route, mode.as_str()) {
                    ("/204", _) => "204 No Content".into(),
                    ("/205", _) => "205 Reset Content".into(),
                    ("/go", "policy") => {
                        format!("302 Found\r\nLocation: {dst}/end\r\nReferrer-Policy: unsafe-url")
                    }
                    ("/go", "direct") => "302 Found\r\nLocation: end".into(),
                    ("/go", _) => format!("302 Found\r\nLocation: {dst}/end"),
                    ("/end", "coop") | ("/shop", "parent_coop") => {
                        "200 OK\r\nCross-Origin-Opener-Policy: same-origin".into()
                    }
                    ("/shop", "sandbox") => {
                        "200 OK\r\nContent-Security-Policy: sandbox allow-scripts".into()
                    }
                    _ => "200 OK".into(),
                };
                let data=match route {
                "/go" | "/204" | "/205" => "",
                "/replace" => "<title>new</title><script>if(opener)document.title='bad';onmessage=()=>document.title='leak'</script>",
                _ => body.as_str(),
            };
                let _=write!(s,"HTTP/1.1 {extra}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len());
            }
        });
        threads.push((address, handle));
    }
    Servers {
        threads,
        running,
        recv,
    }
}

fn run(features: &str, redirect: bool, remote: bool) {
    let a = TcpListener::bind("127.0.0.1:0").unwrap();
    let b = TcpListener::bind("127.0.0.1:0").unwrap();
    let src = format!("http://{}", a.local_addr().unwrap());
    let dst = format!("http://{}", b.local_addr().unwrap());
    let path = if redirect { "go" } else { "end" };
    let parent = format!(
        r#"<!doctype html><title>shop</title><style>*{{margin:0}}</style><div id=p style="height:80px">open</div><script>
 if (window.open('{dst}/blocked') !== null) document.title='unexpected';
 window.close();
 let h, initial, reply='none';
 function report(){{document.title=(h===null?'null':'proxy:'+initial+':'+h.closed)+'/'+reply}}
 addEventListener('message',e=>{{reply=reply==='none'&&e.origin==='{dst}'&&e.source===h?e.data:'invalid';report()}});
 document.getElementById('p').onclick=()=>{{h=window.open('{dst}/{path}#mark','_blank','{features}');initial=h===null?null:h.closed;
 if(window.open('{dst}/twice')!==null)reply='twice';
 if(h && (h.document!==undefined || h.location!==undefined || h.opener!==undefined))reply='leaked';
 report();setInterval(report,100)}}
 </script>"#
    );
    let child = format!(
        r#"<!doctype html><title>child</title><script>
 document.title=(window.opener===null?'null':'linked')+'/'+window.closed;
 if(window.opener){{window.opener.postMessage('star','*');window.opener.postMessage('wrong','{dst}');window.opener.postMessage('ok','{src}');}}
 setTimeout(()=>{{document.title+='/closing';window.close()}},300)
 </script>"#
    );
    let servers = serve(a, b, parent, child, &dst, "direct");
    let mut t = Bench::new(&format!("popupweg-{features}-{redirect}"), remote);
    t.shop(&format!("{src}/shop"));
    t.click(0.);
    t.until("tab", |b| b.tab_count().0 == 2);
    t.b.select_tab(1, Instant::now());
    t.until("child", |b| b.title().contains("/false"));
    let url = t.b.url().to_owned();
    let title = t.b.title().to_owned();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        t.step()
    }
    let tabs = t.b.tab_count().0;
    let last = t.b.title().to_owned();
    t.b.select_tab(0, Instant::now());
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        t.step()
    }
    let result = t.b.title().to_owned();
    let req: Vec<_> = servers.recv.try_iter().collect();
    println!("features={features:?} redirect={redirect} src={src} dst={dst} url={url} child={title} last={last} tabs={tabs} parent={result} requests={req:?}");
    t.b.close();
    assert_eq!(url, format!("{dst}/end#mark"));
    assert_eq!(req.len(), if redirect { 2 } else { 1 });
    assert!(req.iter().all(|(_, r)| if features == "noreferrer" {
        r.is_empty()
    } else {
        r.ends_with(&format!("{src}/"))
    }));
    if features.is_empty() {
        assert_eq!(result, "proxy:false:true/ok");
        assert_eq!(title, "linked/false")
    } else {
        assert_eq!(result, "null/none");
        assert_eq!(title, "null/false")
    }
    assert_eq!(tabs, 1);
}
#[test]
fn normal_process() {
    run("", false, true)
}
#[test]
fn normal_local() {
    run("", false, false)
}
#[test]
fn redirect_process() {
    run("", true, true)
}
#[test]
fn redirect_local() {
    run("", true, false)
}
#[test]
fn no_opener_process() {
    run("noopener", false, true)
}
#[test]
fn no_opener_local() {
    run("noopener", false, false)
}
#[test]
fn no_referrer_process() {
    run("noreferrer", false, true)
}
#[test]
fn no_referrer_local() {
    run("noreferrer", false, false)
}

// Reply to a bootstrap message in both directions. The redirector is the
// opener's site, but only the final response is allowed to speak for the child.
fn exchange(remote: bool, mode: &str) {
    let a = TcpListener::bind("127.0.0.1:0").unwrap();
    let b = TcpListener::bind("127.0.0.1:0").unwrap();
    let src = format!("http://{}", a.local_addr().unwrap());
    let dst = format!("http://{}", b.local_addr().unwrap());
    let parent = format!(
        r#"<!doctype html><title>shop</title><style>*{{margin:0}}</style>
    <div id=p style="height:80px">open</div><script>
    let h, count=0;
    document.getElementById('p').onclick=()=>{{
        h=open('{src}/go','_blank');
        document.title=h===null?'blocked':'opened';
    }};
    addEventListener('message',e=>{{
        if (++count!==1 || e.source!==h || e.origin!=='{dst}' || e.data.ready!==true) {{
            document.title='unexpected'; return;
        }}
        e.source.postMessage('wrong','{src}');
        e.source.postMessage('welcome',{{targetOrigin:'{dst}'}});
        document.title='answered';
    }});
    </script>"#
    );
    let child = format!(
        r#"<!doctype html><title>waiting</title><script>
    let count=0;
    if(!opener) document.title='isolated';
    else {{
        addEventListener('message',e=>{{
            document.title=(++count===1 && e.source===opener && e.origin==='{src}' && e.data==='welcome')?'received':'wrong';
        }});
        opener.close();
    }}
    </script>"#
    );
    let _servers = serve(a, b, parent, child, &dst, mode);
    let mut t = Bench::new(mode, remote);
    t.shop(&format!("{src}/shop"));
    t.click(0.);
    if mode == "sandbox" {
        t.titled("blocked");
        assert_eq!(t.b.tab_count().0, 1);
        t.b.close();
        return;
    }
    t.until("tab", |b| b.tab_count().0 == 2);
    t.b.select_tab(1, Instant::now());
    if mode == "coop" || mode == "parent_coop" {
        t.titled("isolated");
        t.b.select_tab(0, Instant::now());
        t.b.eval("document.title=h===null||h.closed?'revoked':'bad'");
        t.titled("revoked");
    } else {
        t.titled("waiting");
        t.b.eval(&format!("opener.postMessage({{ready:true}},'{src}')"));
        t.until("reply", |b| b.title() != "waiting");
        assert_eq!(t.b.title(), "received");
        if mode == "replace" {
            t.b.navigate(&format!("{src}/replace"), Instant::now());
            t.titled("new");
        }
        t.b.select_tab(0, Instant::now());
        t.titled("answered");
        if mode == "replace_parent" {
            t.b.navigate(&format!("{src}/replace"), Instant::now());
            t.titled("new");
            t.b.select_tab(1, Instant::now());
            t.b.eval("document.title=opener===null?'gone':'leak'");
            t.titled("gone");
            t.b.close();
            return;
        }
        t.b.eval(&format!(
            "h.close();h.postMessage('stale','{src}');document.title=h.closed?'closed':'bad'"
        ));
        t.titled("closed");
        if mode == "replace" {
            assert_eq!(t.b.tab_count().0, 2);
            t.b.select_tab(1, Instant::now());
            t.titled("new");
        } else {
            assert_eq!(t.b.tab_count().0, 1);
        }
    }
    t.b.close();
}
#[test]
fn exchange_local() {
    exchange(false, "reply")
}
#[test]
fn exchange_process() {
    exchange(true, "reply")
}
#[test]
fn replacement_local() {
    exchange(false, "replace")
}
#[test]
fn replacement_process() {
    exchange(true, "replace")
}
#[test]
fn coop_local() {
    exchange(false, "coop")
}
#[test]
fn coop_process() {
    exchange(true, "coop")
}
#[test]
fn parent_coop_local() {
    exchange(false, "parent_coop")
}
#[test]
fn parent_coop_process() {
    exchange(true, "parent_coop")
}
#[test]
fn sandbox_local() {
    exchange(false, "sandbox")
}
#[test]
fn sandbox_process() {
    exchange(true, "sandbox")
}
#[test]
fn replace_parent_local() {
    exchange(false, "replace_parent")
}
#[test]
fn replace_parent_process() {
    exchange(true, "replace_parent")
}

fn policy_redirect(remote: bool, features: &str, linked: bool, hidden: bool) {
    let a = TcpListener::bind("127.0.0.1:0").unwrap();
    let b = TcpListener::bind("127.0.0.1:0").unwrap();
    let src = format!("http://{}", a.local_addr().unwrap());
    let dst = format!("http://{}", b.local_addr().unwrap());
    let parent = format!(
        r#"<!doctype html><title>shop</title><style>*{{margin:0}}</style>
        <div style="height:80px" onclick="openChild()">open</div><script>
        let peer;
        function openChild() {{
            peer = window.open('/go', '_blank', '{features}');
            document.title = peer === null ? 'detached' : 'waiting';
        }}
        onmessage = e => document.title =
            e.source === peer && e.origin === '{dst}' && e.data === 'ready' ? 'verified' : 'bad';
        </script>"#
    );
    let child = format!(
        r#"<!doctype html><title>child</title><script>
        document.title = opener === null ? 'alone' : 'connected';
        if (opener) opener.postMessage('ready', '{src}');
        </script>"#
    );
    let servers = serve(a, b, parent, child, &dst, "policy");
    let mut t = Bench::new("contact-policy", remote);
    let shop = format!("{src}/shop");
    t.shop(&shop);
    t.click(0.);
    t.until("tab", |b| b.tab_count().0 == 2);
    t.b.select_tab(1, Instant::now());
    t.until("child script", |b| {
        matches!(b.title(), "alone" | "connected") && b.complete()
    });
    assert_eq!(t.b.title(), if linked { "connected" } else { "alone" });
    assert_eq!(t.b.url(), format!("{dst}/end"));
    for path in ["/go", "/end"] {
        let (route, header) = servers.recv.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(route, path);
        assert_eq!(
            header.split_once(':').map(|(_, v)| v.trim()),
            (!hidden).then_some(shop.as_str())
        );
    }
    t.b.select_tab(0, Instant::now());
    t.titled(if linked { "verified" } else { "detached" });
    t.b.close();
}

fn long_open_features(remote: bool) {
    // Window features are parsed locally, even beyond the postMessage byte limit.
    for spaces in [16374, 16375] {
        policy_redirect(remote, &format!("{}noreferrer", " ".repeat(spaces)), false, true);
    }
    let padding = " ".repeat(16385);
    policy_redirect(remote, &format!("{padding}noopener"), false, false);
    policy_redirect(remote, &format!("noreferrer,{padding}noreferrer=no"), true, false);
}

#[test]
fn long_open_features_local() {
    long_open_features(false);
}

#[test]
fn long_open_features_process() {
    long_open_features(true);
}

#[test]
fn policy_redirect_without_source() {
    for remote in [false, true] {
        policy_redirect(remote, "noopener=0, NoReFeRrEr = 001tail", false, true);
    }
}

#[test]
fn policy_redirect_with_source() {
    for remote in [false, true] {
        policy_redirect(remote, "noreferrer,noreferrer=no", true, false);
        policy_redirect(remote, "noopener, noreferrer = 0", false, false);
    }
}

#[test]
fn link_redirect_without_source_or_contact() {
    for remote in [false, true] {
        let a = TcpListener::bind("127.0.0.1:0").unwrap();
        let b = TcpListener::bind("127.0.0.1:0").unwrap();
        let src = format!("http://{}", a.local_addr().unwrap());
        let dst = format!("http://{}", b.local_addr().unwrap());
        let parent = r#"<!doctype html><title>shop</title><style>*{margin:0}</style>
            <a style="display:block;height:80px" rel="noreferrer" target="_blank" href="/go">open</a>
            <script>0</script>"#;
        let child =
            "<title>child</title><script>document.title=opener===null?'alone':'linked'</script>";
        let servers = serve(a, b, parent.into(), child.into(), &dst, "policy");
        let mut t = Bench::new("contact-link", remote);
        t.shop(&format!("{src}/shop"));
        t.click(0.);
        t.until("tab", |b| b.tab_count().0 == 2);
        t.b.select_tab(1, Instant::now());
        t.titled("alone");
        assert_eq!(t.b.url(), format!("{dst}/end"));
        for path in ["/go", "/end"] {
            assert_eq!(
                servers.recv.recv_timeout(Duration::from_secs(2)).unwrap(),
                (path.into(), String::new())
            );
        }
        t.b.close();
    }
}

fn fresh_click(remote: bool, status: u16) {
    let a = TcpListener::bind("127.0.0.1:0").unwrap();
    let b = TcpListener::bind("127.0.0.1:0").unwrap();
    let src = format!("http://{}", a.local_addr().unwrap());
    let dst = format!("http://{}", b.local_addr().unwrap());
    let parent = format!(
        r#"<!doctype html><title>shop</title><style>*{{margin:0}}div{{height:40px}}</style>
        <div id="first">first</div><div id="second">detached</div><div id="third">linked</div>
        <script>
        let old;
        document.getElementById('first').onclick=()=>{{old=window.open('{dst}/end')}};
        document.getElementById('second').onclick=()=>{{
            window.open('{dst}/end','_blank','noopener');
            document.title='clicked';
        }};
        document.getElementById('third').onclick=()=>{{
            let fresh=window.open('{dst}/end');
            document.title=old.closed + '/' + !!fresh;
        }};
        </script>"#
    );
    let child = "<title>child</title><script>if(opener) document.title='linked'</script>";
    let _servers = serve(a, b, parent, child.into(), &dst, "");
    let mut t = Bench::new(&format!("fresh-{status}"), remote);
    let shop = format!("{src}/shop");
    t.shop(&shop);
    t.click(0.);
    t.until("first tab", |b| b.tab_count().0 == 2);
    assert_eq!(t.b.tab_count(), (2, 0));
    t.b.select_tab(1, Instant::now());
    t.titled("linked");
    t.b.select_tab(0, Instant::now());
    t.titled("shop");
    if status != 0 {
        t.b.navigate(&format!("{src}/{status}"), Instant::now());
        assert!(t.b.loading());
        t.titled("shop");
        assert_eq!(t.b.url(), shop);
        t.click(1.);
        t.titled("clicked");
        assert_eq!(t.b.tab_count(), (3, 0));
        t.click(2.);
        t.until("fresh handle", |b| b.title().contains('/'));
        assert_eq!(t.b.title(), "true/true");
        assert_eq!(t.b.tab_count(), (4, 0));
        t.b.select_tab(3, Instant::now());
        t.titled("linked");
    } else {
        let mods = Mods {
            meta: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            shift: true,
            ..Mods::default()
        };
        t.b.pointer_moved(20., HEIGHT + 60.);
        t.b.pointer_pressed(mods, Instant::now());
        t.b.pointer_released(false, Instant::now());
        t.until("foreground tab", |b| b.tab_count().0 == 3);
        assert_eq!(t.b.tab_count(), (3, 1));
        t.titled("child");
    }
    t.b.close();
}

#[test]
fn fresh_click_204_local() { fresh_click(false, 204) }
#[test]
fn fresh_click_204_process() { fresh_click(true, 204) }
#[test]
fn fresh_click_205_local() { fresh_click(false, 205) }
#[test]
fn fresh_click_205_process() { fresh_click(true, 205) }
#[test]
fn fresh_click_primary_shift_local() { fresh_click(false, 0) }
#[test]
fn fresh_click_primary_shift_process() { fresh_click(true, 0) }
