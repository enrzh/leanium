//! The questions about passwords and permissions in the program itself, run by a script with
//! `--stand-ins`, with and without page processes. Names and passwords are made up; nothing
//! touches the keychain, the clipboard or the notifications of the system.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

const LOGIN: &str = "<!doctype html><title>login</title><style>*{margin:0;border:0;padding:0}input,button{display:block;width:300px;height:40px}</style>
<form action=/in method=post><input id=u name=u><input id=p name=p type=password><button>go</button></form>
<script>p.oninput = () => document.title = 'filled ' + u.value + ' ' + p.value</script>";

const ASKS: &str = "<!doctype html><title>asks</title><style>*{margin:0;border:0;padding:0}button,input{display:block;width:300px;height:40px}</style>
<input>
<button onclick=\"navigator.clipboard.readText().then((t) => document.title = 'read ' + t, () => document.title = 'refused')\">read</button>
<button onclick=\"Notification.requestPermission().then((p) => { document.title = 'may ' + p; if (p == 'granted') new Notification('hello', { body: 'there' }) })\">notify</button>";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut got, mut chunk) = (Vec::new(), [0u8; 2048]);
            loop {
                let text = String::from_utf8_lossy(&got).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
                    if body.len() >= length.unwrap_or(0) {
                        break;
                    }
                }
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let path = String::from_utf8_lossy(&got).split(' ').nth(1).unwrap_or("").to_owned();
            let body = match path.as_str() {
                "/in" => "<title>in</title>in",
                "/asks" => ASKS,
                _ => LOGIN,
            };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    at
}

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dir(name: &str) -> Dir {
    let dir = std::env::temp_dir().join(format!("lean_window-stand-ins-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Dir(dir)
}

/// Runs a script; what it says on both outputs, and whether it succeeded.
fn run(dir: &Path, args: &[&str], script: &str) -> (bool, String) {
    let file = dir.join("script");
    std::fs::write(&file, script).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--size", "900x400", "--script"])
        .arg(&file)
        .arg("--profile")
        .arg(dir.join("profile"))
        .args(args)
        .output()
        .unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// Both ways to show a page.
const MODES: [&[&str]; 2] = [&["--stand-ins"], &["--stand-ins", "--page-processes"]];

/// Types a login and sends it.
fn login(at: &str, name: &str, password: &str) -> String {
    let y = lean_window::ui::HEIGHT;
    format!(
        "open {at}/\nwait-loaded\nclick 20 {}\ntype {name}\nclick 20 {}\ntype {password}\nclick 20 {}\nwait-for in\n",
        y + 20.0,
        y + 60.0,
        y + 100.0
    )
}

#[test]
fn passwords_are_saved_filled_in_and_updated() {
    let at = serve();
    let y = lean_window::ui::HEIGHT;
    for (i, mode) in MODES.into_iter().enumerate() {
        let d = dir(&format!("passwords-{i}"));
        // What comes too early is not taken. The next run finds what this one has saved.
        let save = "expect-question save the password of ann\nclick-question Save\nexpect-question save\nwait 700\nclick-question Save\nexpect-no-question\nquit";
        let (ok, said) = run(&d.0, mode, &format!("{}{save}", login(&at, "ann", "made-up-1")));
        assert!(ok, "{mode:?}: {said}");
        let fill = format!("open {at}/\nwait-loaded\nclick 20 {}\nexpect-login ann\nwait 700\nclick-login ann\nwait 500\nexpect-title filled ann made-up-1\n", y + 60.0);
        let update = "expect-question update the password of ann\nwait 700\nclick-question Update\nexpect-no-question\n";
        let same = login(&at, "ann", "made-up-2");
        let never = "expect-question save the password of bob\nwait 700\nclick-question Never for this site\nexpect-no-question\n";
        let script = format!(
            "{fill}{}{update}{same}wait 700\nexpect-no-question\n{}{never}{}wait 700\nexpect-no-question\nquit",
            login(&at, "ann", "made-up-2"),
            login(&at, "bob", "made-up-3"),
            login(&at, "cid", "made-up-4"),
        );
        let (ok, said) = run(&d.0, mode, &script);
        assert!(ok, "{mode:?}: {said}");
    }
}

#[test]
fn a_page_asks_for_the_clipboard_and_for_notifications() {
    let at = serve();
    let y = lean_window::ui::HEIGHT;
    let notification = if lean_sys::languages().first().is_some_and(|l| l.split('-').next().is_some_and(|s| s.eq_ignore_ascii_case("de"))) {
        "möchte Benachrichtigungen anzeigen"
    } else {
        "wants to show notifications"
    };
    let (field, read, notify) = (y + 20.0, y + 60.0, y + 100.0);
    for (i, mode) in MODES.into_iter().enumerate() {
        let d = dir(&format!("asks-{i}"));
        // Without a click nobody is asked.
        let script = format!(
            "open {at}/asks\nwait-loaded\neval void navigator.clipboard.readText().catch(() => 0)\nwait 300\nexpect-no-question\n\
             click 20 {field}\ntype of the user\nkey cmd+a\nkey cmd+c\nwait 300\nclick 20 {read}\nexpect-question wants to read the clipboard\nwait 700\nclick-question Allow\nwait 300\nexpect-title read of the user\n\
             click 20 {notify}\nexpect-question {notification}\nwait 700\nclick-question Allow\nwait 500\nexpect-title may granted\nquit"
        );
        let (ok, said) = run(&d.0, mode, &script);
        assert!(ok, "{mode:?}: {said}");
        assert!(said.contains(&format!("stand-in: {at} shows \"hello\": \"there\"")), "{mode:?}: {said}");
        let d = dir(&format!("blocks-{i}"));
        let script = format!(
            "open {at}/asks\nwait-loaded\nclick 20 {read}\nexpect-question wants to read the clipboard\nwait 700\nclick-question Block\nwait 300\nexpect-title refused\n\
             click 20 {notify}\nexpect-question {notification}\nwait 700\nclick-question Block\nwait 300\nexpect-title may denied\n\
             reload\nwait-loaded\nclick 20 {read}\nwait 500\nexpect-no-question\nexpect-title refused\nquit"
        );
        let (ok, said) = run(&d.0, mode, &script);
        assert!(ok && !said.contains("stand-in:"), "{mode:?}: {said}");
    }
}

/// Without the option nobody is asked, and it takes neither another profile nor the web.
#[test]
fn only_with_the_option_and_only_in_a_script() {
    let at = serve();
    let d = dir("without");
    let script = format!("{}wait 700\nexpect-no-question\nquit", login(&at, "ann", "made-up-1"));
    let (ok, said) = run(&d.0, &[], &script);
    assert!(ok, "{said}");
    let (ok, said) = run(&d.0, &["--stand-ins"], "quit");
    assert!(!ok && said.contains("was not made with --stand-ins"), "{said}");
    for args in [&["--stand-ins"][..], &["--stand-ins", "--profile", "x"], &["--stand-ins", "--script", "/dev/null"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window")).current_dir(&d.0).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    assert!(!d.0.join("x").exists());
}
