//! The options of `leanium` for test runners.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Instant;

/// Answers every request with `html`.
fn serve(html: &'static str, tls: Option<Arc<rustls::ServerConfig>>) -> u16 {
    fn answer(mut s: impl Read + Write, html: &str) {
        let (mut got, mut buf) = (Vec::new(), [0; 1024]);
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut buf) {
                Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                _ => return,
            }
        }
        let _ = write!(s, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{html}", html.len());
        let _ = s.flush();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let (s, tls) = (s.unwrap(), tls.clone());
            std::thread::spawn(move || match tls {
                Some(tls) => answer(rustls::StreamOwned::new(rustls::ServerConnection::new(tls).unwrap(), s), html),
                None => answer(s, html),
            });
        }
    });
    port
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_leanium")).args(["--headless", "--js-console"]).args(args).output().unwrap()
}

fn errors(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn webgl_without_the_helper_leaves_the_canvas_free_for_2d() {
    let dir = std::env::temp_dir().join(format!("lean_shell-no-gpu-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    // The helper is looked up beside the executable. Leave the build directory alone.
    let exe = dir.join("leanium");
    std::fs::copy(env!("CARGO_BIN_EXE_leanium"), &exe).unwrap();
    let run_copy = |port: u16, args: &[&str]| {
        let out = Command::new(&exe)
            .args(["--headless", "--local-only", "--js-console"])
            .args(args)
            .arg(format!("http://127.0.0.1:{port}/"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", errors(&out));
        errors(&out)
    };
    let flat = serve("<canvas id=c></canvas><script>console.log('flat ' + !!c.getContext('2d') + typeof WebGLRenderingContext)</script>", None);
    let log = run_copy(flat, &[]);
    assert!(
        log.contains("flat true") && !log.contains("leanium-gpu"),
        "{log}"
    );

    let port = serve(
        "<canvas id=c></canvas><script>
        console.log('probe ' + [typeof WebGLRenderingContext, c.getContext('webgl') === null,
            c.getContext('webgl2') === null, c.getContext('2d') !== null].join());
        </script>",
        None,
    );
    let check = |args: &[&str], enabled: bool| {
        let log = run_copy(port, args);
        let interface = if enabled { "function" } else { "undefined" };
        assert!(
            log.contains(&format!("probe {interface},true,true,true")),
            "{log}"
        );
        assert_eq!(log.contains("leanium-gpu"), enabled, "{log}");
    };
    check(&[], lean_shell::WEBGL_SUPPORTED);
    check(&["--no-webgl"], false);
    let profile = dir.join("profile");
    lean_net::Profile::open(&profile)
        .unwrap()
        .write_own("settings", b"leanium-settings 1\nwebgl off\n")
        .unwrap();
    let path = profile.to_str().unwrap();
    check(&["--profile", path], false);
    check(&["--profile", path, "--webgl"], lean_shell::WEBGL_SUPPORTED);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn hosts_are_mapped() {
    let port = serve("<script>console.log('at ' + location.hostname)</script>", None);
    let url = format!("http://www.some.test:{port}/");
    let out = run(&["--local-only", "--host-map", "other.test=127.0.0.1", "--host-map", "www.Some.test=127.0.0.1", &url]);
    assert!(errors(&out).contains("at www.some.test"), "{}", errors(&out));
    let out = run(&["--local-only", "--host-map", "other.test=127.0.0.1", &url]);
    assert_eq!(out.status.code(), Some(1), "{}", errors(&out));
    for bad in ["www.some.test", "=127.0.0.1", "a=b"] {
        assert_eq!(run(&["--host-map", bad, &url]).status.code(), Some(2), "{bad}");
    }
}

#[test]
fn a_certificate_counts_for_one_run() {
    let key = rcgen::generate_simple_self_signed(vec!["safe.test".to_owned()]).unwrap();
    let dir = std::env::temp_dir().join(format!("lean_shell-runner-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (pem, bad, profile) = (dir.join("ca.pem"), dir.join("bad.pem"), dir.join("profile"));
    std::fs::write(&pem, format!("some words\n{}", key.cert.pem())).unwrap();
    std::fs::write(&bad, "nothing").unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![key.cert.der().clone()], rustls::pki_types::PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into()))
        .unwrap();
    let port = serve("<script>console.log('safe ' + isSecureContext)</script>", Some(Arc::new(config)));
    let url = format!("https://safe.test:{port}/");
    let common = ["--local-only", "--host-map", "safe.test=127.0.0.1", "--profile", profile.to_str().unwrap(), &url];
    let with = |file: &std::path::Path| run(&[&["--ca-file", file.to_str().unwrap()], &common[..]].concat());
    let good = with(&pem);
    assert!(errors(&good).contains("safe true"), "{}", errors(&good));
    assert_eq!(run(&common).status.code(), Some(1), "the profile does not remember it");
    assert_eq!(with(&bad).status.code(), Some(2));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_page_lives_until_its_last_words() {
    // Nothing moves for much longer than a page is waited for otherwise.
    let late = "<script>setTimeout(() => { console.log('all DONE now'); setTimeout(() => console.log('too late'), 500); }, 1500)</script>";
    let port = serve(late, None);
    let url = format!("http://127.0.0.1:{port}/");
    let out = run(&["--local-only", "--js-budget-ms", "20000", "--until-console", "DONE", &url]);
    let text = errors(&out);
    assert!(text.contains("all DONE now") && !text.contains("too late"), "{text}");
    // It ends all the same if they never come.
    let from = Instant::now();
    let out = run(&["--local-only", "--js-budget-ms", "1000", "--until-console", "never", &url]);
    assert!(out.status.success(), "{}", errors(&out));
    assert!(from.elapsed().as_secs() < 15);
}

/// Timers do not go off early because only a frame is on its way, or `load`.
#[test]
fn no_time_is_skipped_while_a_frame_loads() {
    for page in [
        "<body><script>if (self === top) {
            setTimeout(() => console.log('late DONE'), 8000);
            const f = document.createElement('iframe');
            f.src = '/frame';
            f.onload = () => f.remove();
            document.body.append(f);
            onload = () => console.log('DONE');
        }</script>",
        "<body><script>if (self === top) onload = () => {
            setTimeout(() => console.log('late DONE'), 8000);
            const f = document.createElement('iframe');
            f.src = '/frame';
            f.onload = () => console.log('DONE');
            document.body.append(f);
        }</script>",
    ] {
        let port = serve(page, None);
        let out = run(&["--local-only", "--js-budget-ms", "20000", "--until-console", "DONE", &format!("http://127.0.0.1:{port}/")]);
        let text = errors(&out);
        assert!(text.find(": DONE") < text.find("late").or(Some(usize::MAX)) && text.contains(": DONE"), "{text}");
    }
}

/// What the page says about the input it has, line by line.
const INPUT: &str = "<!DOCTYPE html><style>body { margin: 0; height: 5000px } #box:hover { color: red } div, input, iframe { position: absolute; border: 0 }</style>
<div id=box style='left: 100px; top: 100px; width: 40px; height: 20px'></div>
<input id=text style='left: 100px; top: 200px; width: 100px; height: 20px'>
<div id=inner style='left: 300px; top: 100px; width: 50px; height: 50px; overflow: scroll'><p style='height: 500px'></div>
<iframe id=frame style='left: 100px; top: 300px; width: 100px; height: 60px; border: 5px solid; padding: 10px' srcdoc='<body style=margin:0><button style=\"width:50px;height:30px\">x</button>'></iframe>
<script>
const $ = (id) => document.getElementById(id), say = (...a) => console.log(...a);
const t = window.leaniumTestInput;
if (!t) say('no input', 'leaniumTestInput' in window);
else onload = async () => {
  try {
    for (const type of ['mousedown', 'mouseup', 'click', 'pointerdown']) $('box').addEventListener(type, (e) => say(type, e.isTrusted, e.clientX, e.clientY, e.button, e.shiftKey));
    await t.click($('box'));
    say('hover', getComputedStyle($('box')).color);
    $('text').addEventListener('keydown', (e) => say('key', e.key, e.isTrusted, e.ctrlKey));
    await t.sendKeys($('text'), 'aXb\\ue003c\\ue012d');
    say('value', $('text').value, document.activeElement.id);
    await t.actions([
      { type: 'key', id: 'k', actions: [{ type: 'keyDown', value: '\\ue008' }, { type: 'pause' }, { type: 'pause' }, { type: 'keyUp', value: '\\ue008' }] },
      { type: 'pointer', id: 'p', parameters: { pointerType: 'mouse' }, actions: [
        { type: 'pointerMove', x: 5, y: -2, origin: $('box') }, { type: 'pointerDown', button: 0 }, { type: 'pointerUp', button: 0 }, { type: 'pause', duration: 20 }] },
    ]);
    const wheel = (x, y, deltaY, origin) => t.actions([{ type: 'wheel', id: 'w', actions: [{ type: 'scroll', x, y, deltaX: 0, deltaY, origin }] }]);
    await wheel(0, 0, 30, $('inner'));
    say('inner', $('inner').scrollTop, scrollY);
    await wheel(10, 10, 70);
    say('page', scrollY);
    scrollTo(0, 0);
    const b = $('frame').contentDocument.querySelector('button');
    b.onclick = (e) => say('framed', e.isTrusted, e.clientX, e.clientY);
    await t.click(b);
    await t.click($('nothing') ?? document.createElement('p')).catch((e) => say('refused', e.message));
    await t.actions([{ type: 'pointer', id: 'f', parameters: { pointerType: 'touch' }, actions: [] }]).catch((e) => say('refused', e.message));
    await t.sendKeys($('text'), '\\ue020').catch((e) => say('refused', e.message));
  } catch (e) { say('broken', e.message, e.stack); }
  say('done');
};
</script>";

#[test]
fn a_test_acts_as_the_user() {
    let url = format!("http://127.0.0.1:{}/", serve(INPUT, None));
    let dir = std::env::temp_dir().join(format!("lean_shell-input-{}.png", std::process::id()));
    let picture = dir.to_str().unwrap();
    let common = ["--local-only", "--width", "800", "--height", "600", "--js-budget-ms", "60000", "--until-console", "done"];
    let out = run(&[&common[..], &["--test-input", "--screenshot", picture, &url]].concat());
    let said: Vec<_> = errors(&out).lines().filter_map(|l| Some(l.split_once("console Log: ")?.1.to_owned())).collect();
    let want = "pointerdown true 120 110 0 false
mousedown true 120 110 0 false
mouseup true 120 110 0 false
click true 120 110 0 false
hover rgb(255, 0, 0)
key a true false
key X true false
key b true false
key Backspace true false
key c true false
key ArrowLeft true false
key d true false
value aXdc text
key Shift true false
pointerdown true 125 108 0 true
mousedown true 125 108 0 true
mouseup true 125 108 0 true
click true 125 108 0 true
inner 30 0
page 70
framed true 25 15
refused the element has no box
refused there is no input by touch
refused there is no key for \"\\u{e020}\"
done";
    assert_eq!(said.join("\n"), want, "{}", errors(&out));
    assert!(std::fs::read(&dir).unwrap().starts_with(b"\x89PNG"));
    std::fs::remove_file(&dir).unwrap();

    // Nobody else has it.
    let out = run(&["--local-only", &url]);
    assert!(errors(&out).contains("no input false"), "{}", errors(&out));
    for with in ["--stats", "--full-page"] {
        assert_eq!(run(&["--test-input", with, &url]).status.code(), Some(2), "{with}");
    }
}
