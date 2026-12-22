//! Tiny HTTP/1.1 test server on 127.0.0.1 (std only).
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub struct ReqInfo {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl ReqInfo {
    pub fn header(&self, n: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
    }
}

pub struct Reply {
    pub bytes: Vec<u8>,
    pub close: bool,
    pub delay: Duration,
}

impl From<Vec<u8>> for Reply {
    fn from(bytes: Vec<u8>) -> Self {
        Reply { bytes, close: false, delay: Duration::ZERO }
    }
}

pub fn http(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} X\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut v = out.into_bytes();
    v.extend_from_slice(body);
    v
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub conns: Arc<AtomicUsize>,
    pub hits: Arc<AtomicUsize>,
}

impl TestServer {
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
    pub fn conns(&self) -> usize {
        self.conns.load(Ordering::SeqCst)
    }
}

pub fn serve<F, R>(handler: F) -> TestServer
where
    F: Fn(&ReqInfo) -> R + Send + Sync + 'static,
    R: Into<Reply>,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let hits = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(handler);
    let (c2, h2) = (conns.clone(), hits.clone());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            c2.fetch_add(1, Ordering::SeqCst);
            let handler = handler.clone();
            let hits = h2.clone();
            thread::spawn(move || handle(stream, &*handler, &hits));
        }
    });
    TestServer { addr, conns, hits }
}

fn handle<F, R>(mut s: TcpStream, handler: &F, hits: &AtomicUsize)
where
    F: Fn(&ReqInfo) -> R,
    R: Into<Reply>,
{
    let mut buf: Vec<u8> = Vec::new();
    loop {
        // Read head.
        let head_end = loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p;
            }
            let mut tmp = [0u8; 4096];
            match s.read(&mut tmp) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let mut lines = head.split("\r\n");
        let first = lines.next().unwrap_or("");
        let mut parts = first.split(' ');
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let clen: usize = headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        let total = head_end + 4 + clen;
        while buf.len() < total {
            let mut tmp = [0u8; 4096];
            match s.read(&mut tmp) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
            }
        }
        let body = buf[head_end + 4..total].to_vec();
        buf.drain(..total);
        hits.fetch_add(1, Ordering::SeqCst);
        let req = ReqInfo { method, path, headers, body };
        let reply: Reply = handler(&req).into();
        if !reply.delay.is_zero() {
            thread::sleep(reply.delay);
        }
        if s.write_all(&reply.bytes).is_err() || reply.close {
            return;
        }
    }
}
