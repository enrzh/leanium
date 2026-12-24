//! Trusted types: which documents ask for them, and which policies their
//! scripts may make. What is checked is up to `lean_js`; these are the answers
//! of the shell, asked by pages. They count in this test binary only, see
//! `security::TRUSTED_TYPES`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{Client, ClientConfig};
use lean_shell::session::{Arrived, Cancel, Command, Navigation, PageSession, SessionOptions, Update};

/// Serves pages by `host/path`, each with more headers.
fn serve(pages: Vec<(&'static str, &'static str, String)>) -> Arc<Client> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let pages = Arc::new(pages);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let pages = pages.clone();
            std::thread::spawn(move || {
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 2048]);
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("/");
                let host = head.lines().find_map(|l| l.strip_prefix("Host: ").or(l.strip_prefix("host: "))).unwrap_or("");
                let url = format!("{host}{path}");
                let (extra, body) = pages.iter().find(|p| p.0 == url).map_or(("", ""), |p| (p.1, p.2.as_str()));
                let kind = if path.ends_with(".js") { "text/javascript" } else { "text/html" };
                let body = if path.ends_with(".js") { body.to_owned() } else { format!("<!doctype html>{body}") };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        test_resolver: Some(Arc::new(move |host, _| host.ends_with(".test").then(|| vec![addr]))),
        ..ClientConfig::default()
    }))
}

struct Page<'a> {
    s: PageSession<'a>,
    updates: Vec<Update>,
}

fn visit(client: &Arc<Client>, f: impl FnOnce(&mut Page)) {
    lean_shell::security::TRUSTED_TYPES.store(true, Ordering::Relaxed);
    let mut arrived = Arrived::fetch(client, &Navigation::to("http://a.test/"), SessionOptions::default()).unwrap();
    let s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let mut page = Page { s, updates: Vec::new() };
    f(&mut page);
    page.s.close();
}

impl Page<'_> {
    fn eval(&mut self, js: &str) -> String {
        self.s.command(Command::Eval(js.into()), Instant::now());
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let now = Instant::now();
            assert!(now < end, "{js}");
            if self.s.wake_at(now).is_some_and(|t| t <= now) {
                self.s.run(now);
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.s.refresh();
            self.updates.extend(self.s.take_updates());
            if let Some(at) = self.updates.iter().rposition(|u| matches!(u, Update::Evaluated(_))) {
                let Update::Evaluated(result) = self.updates.remove(at) else { unreachable!() };
                return result.unwrap_or_else(|e| panic!("{js}: {e}"));
            }
        }
    }

    fn until(&mut self, js: &str, want: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let got = self.eval(js);
            if got == want {
                return;
            }
            assert!(Instant::now() < end, "{js}: {got} instead of {want}");
        }
    }

    fn warned(&self, of: &str) -> bool {
        self.s.security().warnings().iter().any(|w| w.contains(of))
    }
}

const NEEDS: &str = "content-security-policy: require-trusted-types-for 'script'\r\n";
/// `types()` tells whether text may become markup, `may(name)` whether a policy
/// may be made.
const ASK: &str = "const types = (w = window) => { try { w.document.createElement('p').innerHTML = '<b>x</b>'; return 'free' } catch (e) { return e.name } };
    const may = (n) => { try { trustedTypes.createPolicy(n, {}); return 'yes' } catch { return 'no' } };";

fn page(headers: &'static str, body: &str) -> Arc<Client> {
    serve(vec![("a.test/", headers, format!("<script>{ASK}</script>{body}"))])
}

#[test]
fn a_page_that_stays_open_is_asked() {
    visit(&page(NEEDS, ""), |p| {
        assert_eq!(p.eval("types()"), "TypeError");
        assert!(p.warned("Element innerHTML|<b>x</b>: was refused"), "{:?}", p.s.security().warnings());
    });
    visit(&page("", ""), |p| assert_eq!((p.eval("types()"), p.eval("may('a') + may('a')")), ("free".into(), "yesyes".into())));
    let only = "content-security-policy-report-only: require-trusted-types-for 'script'; trusted-types 'none'\r\n";
    visit(&page(only, ""), |p| {
        assert_eq!((p.eval("types()"), p.eval("may('a')")), ("free".into(), "yes".into()));
        assert!(p.warned("would be refused by the content security policy (require-trusted-types-for)"));
        assert!(p.warned("the policy 'a' would be refused"));
    });
}

/// A `<meta>` counts from then on, but takes nothing away.
#[test]
fn a_policy_that_script_adds() {
    let add = |text: &str| format!("document.head.append(Object.assign(document.createElement('meta'), {{ httpEquiv: 'content-security-policy', content: \"{text}\" }})); 1");
    visit(&page("", ""), |p| {
        assert_eq!(p.eval("types()"), "free");
        p.eval(&add("require-trusted-types-for 'script'; trusted-types a"));
        assert_eq!((p.eval("types()"), p.eval("may('b') + may('a') + may('a')")), ("TypeError".into(), "noyesno".into()));
        p.eval(&add("trusted-types *"));
        assert_eq!((p.eval("types()"), p.eval("may('c')")), ("TypeError".into(), "no".into()));
    });
}

/// Every policy has to agree.
#[test]
fn several_policies() {
    let two = "content-security-policy: trusted-types a b, trusted-types b c 'allow-duplicates'\r\ncontent-security-policy: require-trusted-types-for 'script'\r\n";
    visit(&page(two, ""), |p| {
        assert_eq!(p.eval("['a', 'b', 'c', 'b'].map(may).join()"), "no,yes,no,no");
        assert_eq!(p.eval("types()"), "TypeError");
    });
    let twice = "content-security-policy: trusted-types b 'allow-duplicates', trusted-types * 'allow-duplicates'\r\n";
    visit(&page(twice, ""), |p| assert_eq!(p.eval("['b', 'b', 'c'].map(may).join()"), "yes,yes,no"));
}

/// Documents without an answer of a server have the policies of who made them.
#[test]
fn documents_made_here_inherit() {
    let tell = format!("<script>{ASK} parent.postMessage(NAME + ' ' + types() + ' ' + may('a') + may('b'), '*')</script>");
    let inner = |name: &str| tell.replace("NAME", &format!("'{name}'")).replace("</script>", "<\\/script>");
    let body = format!(
        "<script>
        const heard = []; onmessage = (e) => heard.push(e.data);
        const rules = trustedTypes.createPolicy('b', {{ createHTML: (s) => s }});
        const frame = (set) => {{ const f = document.createElement('iframe'); set(f); document.body.append(f); return f }};
        const all = () => {{
          frame((f) => f.srcdoc = rules.createHTML(`{}`));
          frame((f) => {{ f.sandbox = 'allow-scripts'; f.srcdoc = rules.createHTML(`{}`) }});
          frame((f) => f.src = URL.createObjectURL(new Blob([`{}`], {{ type: 'text/html' }})));
          frame((f) => f.src = 'data:text/html,' + encodeURIComponent(`{}`));
          frame((f) => f.src = 'http://b.test/');
          frame((f) => f.src = '/other');
        }};
        </script>",
        inner("srcdoc"), inner("sandboxed"), inner("blob"), inner("data")
    );
    let told = |name: &str| tell.replace("NAME", &format!("'{name}'"));
    let client = serve(vec![
        ("a.test/", "content-security-policy: require-trusted-types-for 'script'; trusted-types b\r\n", format!("<body><script>{ASK}</script>{body}")),
        // What a server sends has its own.
        ("a.test/other", "", told("other")),
        ("b.test/", "", told("foreign")),
    ]);
    visit(&client, |p| {
        p.eval("all(); 1");
        p.until(
            "heard.sort().join()",
            "blob TypeError noyes,data TypeError noyes,foreign free yesyes,other free yesyes,sandboxed TypeError noyes,srcdoc TypeError noyes",
        );
    });
}

/// A frame that only script fills, at first without a session of its own.
#[test]
fn empty_documents_inherit() {
    let headers = "content-security-policy: require-trusted-types-for 'script'; trusted-types b\r\n";
    visit(&page(headers, "<iframe id=f></iframe>"), |p| {
        assert_eq!(p.eval("types(f.contentWindow)"), "TypeError");
        assert_eq!(p.eval("globalThis.g = document.createElement('iframe'); document.body.append(g); types(g.contentWindow)"), "TypeError");
        let named = "['a', 'b'].map((n) => { try { g.contentWindow.trustedTypes.createPolicy(n, {}); return 'yes' } catch { return 'no' } }).join()";
        assert_eq!(p.eval(named), "no,yes");
        // Something is in it, so it gets a session.
        p.eval("g.contentDocument.body.append('text'); 1");
        p.until("document.readyState", "complete");
        assert_eq!((p.eval("types(g.contentWindow)"), p.eval(named)), ("TypeError".into(), "no,no".into()));
    });
    visit(&page("", "<iframe id=f></iframe>"), |p| assert_eq!(p.eval("types(f.contentWindow)"), "free"));
}

/// A worker goes by what came with its script, or by the page if no server has
/// sent that. `setTimeout` with a text is what it may not do.
#[test]
fn workers() {
    let code = "onmessage = () => { try { setTimeout('0'); postMessage('free') } catch (e) { postMessage(e.name) } }";
    let body = format!(
        "<script>{ASK}
        const heard = [];
        const start = (name, url) => {{
          const w = new Worker(trustedTypes.createPolicy('p' + name, {{ createScriptURL: (s) => s }}).createScriptURL(url));
          w.onmessage = (e) => heard.push(name + ' ' + e.data); w.onerror = (e) => heard.push(name + ' error'); w.postMessage(0);
        }};
        const all = () => {{
          start('free', '/free.js'); start('needs', '/needs.js'); start('reports', '/reports.js');
          start('blob', URL.createObjectURL(new Blob([`{code}`], {{ type: 'text/javascript' }})));
          start('data', 'data:text/javascript,' + encodeURIComponent(`{code}`));
        }};</script>"
    );
    let only = "content-security-policy-report-only: require-trusted-types-for 'script'\r\n";
    let with = |headers: &'static str| serve(vec![
        ("a.test/", headers, body.clone()),
        ("a.test/free.js", "", code.into()),
        ("a.test/needs.js", NEEDS, code.into()),
        ("a.test/reports.js", only, code.into()),
    ]);
    for (headers, want) in [
        (NEEDS, "blob TypeError,data TypeError,free free,needs TypeError,reports free"),
        ("", "blob free,data free,free free,needs TypeError,reports free"),
    ] {
        visit(&with(headers), |p| {
            p.eval("all(); 1");
            p.until("heard.sort().join()", want);
            assert!(p.warned("setTimeout|0: was refused"), "{:?}", p.s.security().warnings());
            assert!(p.warned("setTimeout|0: would be refused"), "{:?}", p.s.security().warnings());
        });
    }
}

/// Script can still change an import map that the parser has made before it counts.
#[test]
fn import_maps_that_script_has_touched() {
    let body = "<script>
        new MutationObserver((all) => { for (const m of all) for (const n of m.addedNodes) if (n.type === 'importmap' && n.id) n.firstChild.data = '{\"imports\":{\"x\":\"/evil.js\"}}' }).observe(document, { childList: true, subtree: true });
        </script><script type=importmap ID>{\"imports\":{\"x\":\"/good.js\"}}</script>
        <script>globalThis.got = 'none'; import('x').then((m) => got = m.default, () => got = 'refused')</script>";
    let with = |headers: &'static str, id: &str| serve(vec![
        ("a.test/", headers, body.replace("ID", id)),
        ("a.test/good.js", "", "export default 'good'".into()),
        ("a.test/evil.js", "", "export default 'evil'".into()),
    ]);
    visit(&with(NEEDS, ""), |p| p.until("got", "good"));
    visit(&with("", "id=i"), |p| p.until("got", "evil"));
    visit(&with(NEEDS, "id=i"), |p| p.until("got", "refused"));
}
