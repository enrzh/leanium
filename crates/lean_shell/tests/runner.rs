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
