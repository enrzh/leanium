//! WebSockets of a page in a process of its own (`--page-processes`), with a
//! server on this machine.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Sends a word, then more than fits into one message to the browser, looks
/// whether it leaves, and closes.
const ECHO: &str = "<title>waits</title><body><script>
    const big = new Uint8Array(3000000).map((_, i) => i % 251);
    const s = new WebSocket(`ws://${location.host}/echo`, ['one', 'two']);
    s.binaryType = 'arraybuffer';
    s.onopen = () => { document.body.append(`open ${s.protocol}; `); s.send('hällo'); s.send(''); s.send(big) };
    s.onmessage = (e) => {
        if (typeof e.data === 'string') return document.body.append(`[${e.data}] `);
        const same = new Uint8Array(e.data).every((b, i) => b === big[i]);
        document.body.append(`${e.data.byteLength} ${same}; `);
        // It may hear a little later that all has left.
        const leave = () => s.bufferedAmount ? setTimeout(leave, 10) : s.close(4002, 'bye');
        leave();
    };
    s.onerror = () => document.body.append('error; ');
    s.onclose = (e) => document.body.append(`closed ${e.code} ${e.reason} ${e.wasClean}`)</script>";

/// Nothing is there, and nothing may be there.
const REFUSED: &str = "<title>waits</title><body><script>
    const s = new WebSocket(`ws://${location.host}/none`);
    s.onclose = (e) => document.body.append(`closed ${e.code} ${e.wasClean}`)</script>";

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut text = data.to_vec();
    text.push(0x80);
    text.resize(text.len().next_multiple_of(64), 0);
    if data.len() % 64 > 55 {
        text.resize(text.len() + 64, 0);
    }
    let at = text.len() - 8;
    text[at..].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in text.chunks(64) {
        let mut w: Vec<u32> = block.chunks(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).collect();
        for i in 16..80 {
            w.push((w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1));
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, w) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5A82_7999u32),
                1 => (b ^ c ^ d, 0x6ED9_EBA1),
                2 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*w);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (h, x) in h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(x);
        }
    }
    let mut out = [0; 20];
    out.chunks_mut(4).zip(h).for_each(|(o, h)| o.copy_from_slice(&h.to_be_bytes()));
    out
}

fn base64(data: &[u8]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        for i in 0..4 {
            out.push(if i <= c.len() { LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn frame(op: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x80 | op];
    match data.len() {
        n if n < 126 => out.push(n as u8),
        n if n < 65536 => {
            out.push(126);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    out.extend(data);
    out
}

/// The next message of the client.
fn read(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let (first, mut all) = read_frame(stream)?;
    let mut last = first;
    while last & 0x80 == 0 {
        let (next, more) = read_frame(stream)?;
        all.extend(more);
        last = next;
    }
    Some((first & 15, all))
}

fn read_frame(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut head = [0; 2];
    stream.read_exact(&mut head).ok()?;
    let mut n = usize::from(head[1] & 127);
    if n >= 126 {
        let mut long = vec![0; if n == 126 { 2 } else { 8 }];
        stream.read_exact(&mut long).ok()?;
        n = long.iter().fold(0, |n, b| n << 8 | usize::from(*b));
    }
    let mut mask = [0; 4];
    stream.read_exact(&mut mask).ok()?;
    let mut data = vec![0; n];
    stream.read_exact(&mut data).ok()?;
    data.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
    Some((head[0], data))
}


/// Serves the page, and sockets that send back what they get. Returns the
/// address, and what was asked for with which origin.
fn serve(policy: &'static str, page: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let log = Arc::<Mutex<Vec<String>>>::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let seen = seen.clone();
            std::thread::spawn(move || answer(stream, policy, page, &seen));
        }
    });
    (url, log)
}

fn answer(mut stream: TcpStream, policy: &str, page: &str, seen: &Mutex<Vec<String>>) {
    let mut lines = Vec::new();
    {
        // Byte by byte: what follows the head belongs to the socket.
        let mut head = BufReader::with_capacity(1, stream.try_clone().unwrap());
        let mut line = String::new();
        while head.read_line(&mut line).is_ok_and(|n| n > 2) {
            lines.push(std::mem::take(&mut line).trim().to_owned());
        }
    }
    let first = lines.first().cloned().unwrap_or_default();
    let header = |name: &str| {
        let found = lines.iter().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(name));
        found.map(|(_, v)| v.trim().to_owned()).unwrap_or_default()
    };
    let path = first.split(' ').nth(1).unwrap_or_default();
    seen.lock().unwrap().push(format!("{path} {}", header("origin")));
    match path {
        "/echo" => {
            let accept = base64(&sha1(format!("{}258EAFA5-E914-47DA-95CA-C5AB0DC85B11", header("sec-websocket-key")).as_bytes()));
            let head = "HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Protocol: two";
            let _ = write!(stream, "{head}\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
            while let Some((op, data)) = read(&mut stream) {
                if stream.write_all(&frame(op, &data)).is_err() || op == 8 {
                    return;
                }
            }
        }
        "/" => {
            let head = format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: text/html; charset=utf-8\r\n{policy}");
            let _ = write!(stream, "{head}content-length: {}\r\n\r\n{page}", page.len());
        }
        _ => {
            let _ = write!(stream, "HTTP/1.1 404 X\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
        }
    }
}

/// Opens the page and waits for this text.
fn shows(name: &str, url: &str, text: &str) {
    let file = std::env::temp_dir().join(format!("lean_window-page-sockets-{name}-{}.txt", std::process::id()));
    std::fs::write(&file, format!("open {url}\nwait-loaded\nwait-for {text}\nquit\n")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--offscreen", "--page-processes", "--local-only", "--size", "640x480", "--script"])
        .arg(&file)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?}: {errors}", out.status);
    assert!(!errors.contains("leanium-page:") && !errors.contains("is given up") && !errors.contains("not heard"), "{errors}");
    let _ = std::fs::remove_file(&file);
}

#[test]
fn a_page_process_talks_through_the_browser() {
    let (url, log) = serve("", ECHO);
    shows("echo", &url, "open two; [hällo] [] 3000000 true; closed 4002 bye true");
    // The origin is that of the page, without the slash.
    let wanted = format!("/echo {}", url.trim_end_matches('/'));
    assert!(log.lock().unwrap().contains(&wanted), "{:?}", log.lock().unwrap());
}

#[test]
fn a_socket_that_is_not_there_fails() {
    let (url, _) = serve("", REFUSED);
    shows("none", &url, "closed 1006 false");
}

#[test]
fn the_policy_of_the_page_holds() {
    let (url, log) = serve("content-security-policy: connect-src 'none'\r\n", REFUSED);
    shows("policy", &url, "closed 1006 false");
    assert!(!log.lock().unwrap().iter().any(|l| l.starts_with("/none")));
}
