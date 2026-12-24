//! A server that answers with anything: heads, lengths, chunks, encodings, ranges and redirects
//! with odd numbers and cut off anywhere. No thread may panic, which would end the browser.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lean_net::{CacheMode, Client, ClientConfig, Download, Request, ResumePoint, WsRequest};

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }

    fn number(&mut self) -> String {
        const EDGES: &[&str] = &[
            "", "-1", "+5", "0", "00", " 7", "1e9", "255", "65536", "2147483648", "4294967295", "4294967296", "9223372036854775807", "9223372036854775808",
            "18446744073709551614", "18446744073709551615", "18446744073709551616", "99999999999999999999999999",
        ];
        match self.below(3) {
            0 => self.of(EDGES).into(),
            1 => self.below(40).to_string(),
            _ => (1u128 << self.below(66)).to_string(),
        }
    }

    /// The pattern with a number for every `#`.
    fn text(&mut self, all: &[&str]) -> String {
        let mut out = String::new();
        for (i, part) in self.of(all).split('#').enumerate() {
            if i > 0 {
                out += &self.number();
            }
            out += part;
        }
        out
    }
}

const HEADERS: &[&str] = &[
    "Content-Length: #", "Content-Length: #, #", "Transfer-Encoding: chunked", "Transfer-Encoding: gzip, chunked", "Content-Encoding: gzip", "Content-Encoding: br", "Content-Encoding: deflate, gzip",
    "Content-Range: bytes #-#/#", "Content-Range: bytes 5-#/*", "Content-Range: bytes 5-#/#", "Content-Range: bytes */#", "Cache-Control: max-age=#, stale-while-revalidate=#",
    "Date: Sun, # Nov # #:#:# GMT", "Date: Sun, 06 Nov 1994 08:49:37 GMT", "Last-Modified: Sun, 06 Nov # 08:49:37 GMT", "Expires: Sun, 06 Nov # 08:49:37 GMT", "Age: #",
    "ETag: \"e\"", "ETag: \"#\"", "Vary: *", "Vary: accept, #", "Set-Cookie: a=#; Max-Age=#", "Set-Cookie: a=b; Expires=Sun, # Nov # #:#:# GMT", "Strict-Transport-Security: max-age=#",
    "Location: /#", "Location: ?#", "Location: //", "Location: http://[", "Location: ", "Location: #:#", "Location: data:,#", "Connection: close", "Connection: keep-alive", "Keep-Alive: timeout=#, max=#",
    "Retry-After: #", "Content-Type: text/html; charset=#", "Content-Type: #/#", "Content-Disposition: attachment; filename*=UTF-8''%#", "Link: </#>; rel=preload", "X: \u{fc}", " folded #", ": #", "#",
    "Upgrade: websocket", "Upgrade: h2c", "Connection: Upgrade", "Sec-WebSocket-Accept: #", "Sec-WebSocket-Extensions: permessage-deflate; server_max_window_bits=#",
];

fn answer(r: &mut Random, asked: &str) -> Vec<u8> {
    let mut out = String::new();
    if r.below(9) == 0 {
        out += &r.text(&["HTTP/1.1 100 X\r\n\r\n", "HTTP/1.1 103 X\r\nLink: </#>\r\n\r\n", "HTTP/1.1 101 X\r\nUpgrade: #\r\n\r\n"]);
    }
    if asked.to_ascii_lowercase().contains("\r\nrange:") && r.below(3) > 0 {
        // The rest of a file, or nearly.
        out += "HTTP/1.1 206 X\r\nETag: \"e\"\r\n";
        out += &r.text(&["Content-Range: bytes 5-#/*", "Content-Range: bytes 5-#/#", "Content-Range: bytes 5-9/#"]);
    } else {
        out += &r.text(&["HTTP/1.1 200 OK", "HTTP/1.1 200 OK", "HTTP/1.1 206 X", "HTTP/1.1 206 X", "HTTP/1.1 304 X", "HTTP/1.1 302 X", "HTTP/1.1 416 X", "HTTP/1.1 204", "HTTP/1.0 200 X", "HTTP/1.1 #", "HTTP/# 200 X", "#"]);
    }
    for _ in 0..r.below(8) {
        out += "\r\n";
        out += &r.text(HEADERS);
    }
    let chunked = out.contains("chunked");
    out += "\r\n\r\n";
    let mut out = out.into_bytes();
    if chunked {
        for _ in 0..r.below(4) {
            let body = vec![b'x'; r.below(40)];
            let size = match r.below(4) {
                0 => r.of(&["", "-1", "0", "ffffffff", "7fffffffffffffff", "8000000000000000", "ffffffffffffffff", "10000000000000000", "fffffffffffffffffffffffff", "g", "5;a=b", " 5", "+5", "0x5"]).into(),
                _ => format!("{:x}", body.len()),
            };
            out.extend_from_slice(format!("{size}\r\n").as_bytes());
            out.extend_from_slice(&body);
            out.extend_from_slice(b"\r\n");
        }
        if r.below(3) > 0 {
            out.extend_from_slice(b"0\r\nTrailer: x\r\n\r\n");
        }
    } else {
        // The start of a gzip file, so that decoders get somewhere.
        let gzip = b"\x1f\x8b\x08\0\0\0\0\0\0\xff\xcb\x48\xcd\xc9\xc9\x57\xc8\x40\x27\0\0\0\xff\xff";
        out.extend_from_slice(&gzip[..r.below(gzip.len() + 1)]);
        out.resize(out.len() + r.below(60), b'y');
    }
    if r.below(5) == 0 {
        out.truncate(r.below(out.len()));
    }
    out
}

#[test]
fn a_server_that_answers_anything() {
    static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        PANICS.lock().unwrap().push(p.to_string());
        usual(p);
    }));
    let number = |name| std::env::var(name).ok().and_then(|v: String| v.parse::<u64>().ok());
    let (rounds, first) = (number("ROUNDS").unwrap_or(400), number("SEED").unwrap_or(1));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new((Random(1), Vec::<Vec<u8>>::new())));
    let server = state.clone();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let server = server.clone();
            std::thread::spawn(move || {
                s.set_read_timeout(Some(Duration::from_secs(2))).ok();
                // Some requests on a connection, then it ends.
                for _ in 0..3 {
                    let mut asked = [0; 8192];
                    let Ok(n @ 1..) = s.read(&mut asked) else { break };
                    let (bytes, close) = {
                        let (r, sent) = &mut *server.lock().unwrap();
                        let bytes = answer(r, &String::from_utf8_lossy(&asked[..n]));
                        sent.push(bytes.clone());
                        (bytes, r.below(4) > 0)
                    };
                    if s.write_all(&bytes).is_err() || close {
                        break;
                    }
                }
                s.shutdown(Shutdown::Write).ok();
                std::io::copy(&mut s, &mut std::io::sink()).ok();
            });
        }
    });
    let client = || {
        let short = Some(Duration::from_millis(100));
        Client::new(ClientConfig { read_timeout: short, default_timeout: short, ..ClientConfig::default() })
    };
    let mut c = client();
    let dir = std::env::temp_dir().join(format!("leanium-random-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("file");
    let mut good = 0;
    for seed in first..first + rounds {
        let mut r = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        *state.lock().unwrap() = (Random(r.0 ^ 0x5555), Vec::new());
        if r.below(20) == 0 {
            c = client();
        }
        // Few addresses, so that stored answers are asked about again.
        let mut request = Request::get(format!("http://{addr}/{}", r.below(3)));
        request.max_response_bytes = [None, Some(30), Some(usize::MAX)][r.below(3)];
        let done = match r.below(8) {
            0 => {
                let total = [None, Some(5), Some(20), Some(u64::MAX)][r.below(4)];
                let resume = ResumePoint { received: 5, validator: "\"e\"".into(), total };
                std::fs::write(&path, b"12345").unwrap();
                let d = Download { request, path: path.clone(), resume: (r.below(4) > 0).then_some(resume) };
                c.download(&d, |p| p.received < 1 << 20).is_ok()
            }
            1 => {
                request.method = "HEAD".into();
                c.fetch(&request).is_ok()
            }
            2 => c.fetch_streaming(&request, |_, _| true, |_| true).is_ok(),
            3 => {
                let w = c.websocket(WsRequest::new(format!("ws://{addr}/")), None);
                w.is_ok_and(|w| w.recv_timeout(Duration::from_millis(5)).is_some())
            }
            4 => c.fetch_shared(&request).is_ok(),
            _ => {
                request.cache_mode = [CacheMode::Default, CacheMode::NoCache, CacheMode::ForceCache][r.below(3)];
                c.fetch(&request).is_ok()
            }
        };
        good += u64::from(done);
        let panics = std::mem::take(&mut *PANICS.lock().unwrap());
        if !panics.is_empty() {
            let sent = std::mem::take(&mut state.lock().unwrap().1);
            let sent: Vec<_> = sent.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
            panic!("seed {seed}: {panics:?} by {sent:#?}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    println!("{good} of {rounds} were answers");
    assert!(good * 10 > rounds, "{good} of {rounds}");
}
