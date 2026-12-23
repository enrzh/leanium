//! A local proxy that speaks HTTP (`CONNECT` and whole URLs) and SOCKS5 on one port, and takes
//! every host for 127.0.0.1.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

pub struct Proxy {
    pub port: u16,
    /// What was asked for: `CONNECT host:port`, `GET http://…`, `SOCKS host:port`.
    pub log: Arc<Mutex<Vec<String>>>,
}

impl Proxy {
    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// For `http:` and `https:`; `scheme` is `http` or `socks5`, `who` is `user:password@` or empty.
    pub fn config(&self, scheme: &str, who: &str) -> lean_net::ProxyConfig {
        let p = lean_net::ProxyServer::parse(&format!("{scheme}://{who}127.0.0.1:{}", self.port)).unwrap();
        lean_net::ProxyConfig::new(Some(p.clone()), Some(p), "direct.test")
    }

    /// A client that must not resolve anything below `.test` but `direct.test` itself.
    pub fn client_config(&self, scheme: &str, who: &str) -> lean_net::ClientConfig {
        lean_net::ClientConfig {
            proxy: Some(self.config(scheme, who)),
            test_resolver: Some(Arc::new(|host, port| {
                assert!(host == "direct.test" || !host.ends_with(".test"), "{host} was resolved here");
                (host == "direct.test").then(|| vec![([127, 0, 0, 1], port).into()])
            })),
            ..Default::default()
        }
    }
}

/// `auth`: the `user:password` to ask for.
pub fn start(auth: Option<&'static str>) -> Proxy {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let l2 = log.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (s, log) = (s.unwrap(), l2.clone());
            std::thread::spawn(move || {
                let mut first = [0];
                match s.peek(&mut first) {
                    Ok(1) if first[0] == 5 => socks(s, auth, &log),
                    Ok(1) => http(s, auth, &log),
                    _ => None,
                }
            });
        }
    });
    Proxy { port, log }
}

fn exact(s: &mut TcpStream, n: usize) -> Option<Vec<u8>> {
    let mut b = vec![0; n];
    s.read_exact(&mut b).ok()?;
    Some(b)
}

fn socks(mut s: TcpStream, auth: Option<&str>, log: &Mutex<Vec<String>>) -> Option<()> {
    let n = exact(&mut s, 2)?[1] as usize;
    let methods = exact(&mut s, n)?;
    if let Some(auth) = auth {
        if !methods.contains(&2) {
            s.write_all(&[5, 0xff]).ok()?;
            return None;
        }
        s.write_all(&[5, 2]).ok()?;
        let n = exact(&mut s, 2)?[1] as usize;
        let user = exact(&mut s, n)?;
        let n = exact(&mut s, 1)?[0] as usize;
        let password = exact(&mut s, n)?;
        let ok = [user, b":".to_vec(), password].concat() == auth.as_bytes();
        s.write_all(&[1, u8::from(!ok)]).ok()?;
        if !ok {
            return None;
        }
    } else {
        s.write_all(&[5, 0]).ok()?;
    }
    let host = match exact(&mut s, 4)?[3] {
        1 => std::net::Ipv4Addr::from(<[u8; 4]>::try_from(exact(&mut s, 4)?).unwrap()).to_string(),
        3 => {
            let n = exact(&mut s, 1)?[0] as usize;
            String::from_utf8(exact(&mut s, n)?).unwrap()
        }
        _ => return None,
    };
    let p = exact(&mut s, 2)?;
    let port = u16::from_be_bytes([p[0], p[1]]);
    log.lock().unwrap().push(format!("SOCKS {host}:{port}"));
    if host == "refused.test" {
        s.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).ok()?;
        return None;
    }
    let to = TcpStream::connect(("127.0.0.1", port)).ok()?;
    // With a bound address that is a name, to see that it is skipped.
    s.write_all(b"\x05\x00\x00\x03\x04here\x00\x07").ok()?;
    splice(s, to)
}

fn http(mut s: TcpStream, auth: Option<&str>, log: &Mutex<Vec<String>>) -> Option<()> {
    loop {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(exact(&mut s, 1)?[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let line: Vec<&str> = head.lines().next()?.split(' ').collect();
        log.lock().unwrap().push(format!("{} {}", line[0], line[1]));
        let sent = head.lines().find_map(|l| l.strip_prefix("Proxy-Authorization: ").or(l.strip_prefix("proxy-authorization: ")));
        use base64::Engine as _;
        let want = auth.map(|a| format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(a)));
        if sent != want.as_deref() {
            s.write_all(b"HTTP/1.1 407 X\r\nProxy-Authenticate: Basic realm=x\r\nContent-Length: 0\r\n\r\n").ok()?;
            continue;
        }
        if line[0] == "CONNECT" {
            let port = line[1].rsplit(':').next()?.parse::<u16>().ok()?;
            if line[1].starts_with("refused.test") {
                s.write_all(b"HTTP/1.1 502 X\r\nContent-Length: 0\r\n\r\n").ok()?;
                return None;
            }
            let to = TcpStream::connect(("127.0.0.1", port)).ok()?;
            s.write_all(b"HTTP/1.1 200 Connection established\r\nVia: test\r\n\r\n").ok()?;
            return splice(s, to);
        }
        // One request per upstream connection; the client's stays open.
        let rest = line[1].strip_prefix("http://").expect("a whole URL");
        let (host, path) = rest.split_once('/')?;
        let mut to = TcpStream::connect(("127.0.0.1", host.split(':').nth(1).map_or(80, |p| p.parse().unwrap()))).ok()?;
        let kept: Vec<&str> = head.lines().skip(1).filter(|l| !l.to_ascii_lowercase().starts_with("proxy-") && !l.to_ascii_lowercase().starts_with("connection:") && !l.is_empty()).collect();
        to.write_all(format!("{} /{path} HTTP/1.1\r\n{}\r\nConnection: close\r\n\r\n", line[0], kept.join("\r\n")).as_bytes()).ok()?;
        let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ")?.parse::<usize>().ok()).unwrap_or(0);
        to.write_all(&exact(&mut s, len)?).ok()?;
        let _ = to.shutdown(Shutdown::Write);
        std::io::copy(&mut to, &mut s).ok()?;
    }
}

fn splice(a: TcpStream, b: TcpStream) -> Option<()> {
    let (mut a2, mut b2) = (a.try_clone().ok()?, b.try_clone().ok()?);
    let (mut a, mut b) = (a, b);
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut a2, &mut b2);
        let _ = b2.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut b, &mut a);
    let _ = a.shutdown(Shutdown::Write);
    Some(())
}
