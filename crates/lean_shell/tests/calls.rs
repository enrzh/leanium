//! Two connections of a page find each other and speak, through the fenced process and the network of
//! this machine. Needs `leanium-call` (`cargo build -p lean_call`).
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_shell::session::{Arrived, Cancel, Navigation, PageSession, SessionOptions};

/// Serves one page to all who ask.
fn serve(html: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", html.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(html.as_bytes());
        }
    });
    origin
}

const PAGE: &str = "<!doctype html><p></p><script>
    const say = (v) => { document.querySelector('p').textContent += v + ';' };
    const a = new RTCPeerConnection(), b = new RTCPeerConnection();
    let hidden = true;
    for (const [from, to] of [[a, b], [b, a]]) from.onicecandidate = (e) => {
      if (e.candidate !== null) hidden &&= e.candidate.address.endsWith('.local');
      to.addIceCandidate(e.candidate);
    };
    const d = a.createDataChannel('chat');
    d.onopen = () => d.send('hello');
    d.onmessage = (e) => { say(e.data); say(hidden); say(a.connectionState); a.close(); b.close(); document.title = document.querySelector('p').textContent; };
    b.ondatachannel = ({ channel }) => { channel.onmessage = (e) => { say(channel.label); say(e.data); channel.send('back'); } };
    (async () => {
      await a.setLocalDescription();
      await b.setRemoteDescription(a.localDescription);
      await b.setLocalDescription();
      await a.setRemoteDescription(b.localDescription);
    })().catch((e) => say(e));
    </script>";

#[test]
fn two_connections_of_a_page_speak_to_each_other() {
    // One that stays open: a load alone does not wait for connections.
    let client = Arc::new(Client::new(Default::default()));
    let mut arrived = Arrived::fetch(&client, &Navigation::to(serve(PAGE)), SessionOptions::default()).unwrap();
    let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while s.title().is_empty() && Instant::now() < end {
        s.run(Instant::now());
        s.refresh();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(s.title(), "chat;hello;back;true;connected;");
}
