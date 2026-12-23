//! How much do preconnect, early hints and priorities help a 30-resource page on a path with
//! 50 ms round trip? A local TLS server (HTTP/2 and HTTP/1.1) sits behind a relay that delays
//! every byte by 25 ms each way and the connection start by one more round trip (the TCP
//! handshake that a loopback connect does not have). Document on origin A, 29 sub-resources
//! (2 style sheets, 3 scripts, 24 images) on origin B, as on a site with a static host.
//!
//!   cargo run --release -p lean_net --example pageload
//!
//! The document takes 80 ms to produce and announces its style sheets and scripts in a `103`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use lean_net::{AddressPolicy, Client, ClientConfig, EarlyHints, Priority, Request};

const ONE_WAY: Duration = Duration::from_millis(25);
const THINK: Duration = Duration::from_millis(80);

// ------------------------------------------------------------ relay

fn pump(mut from: TcpStream, mut to: TcpStream) {
    let (tx, rx) = mpsc::channel::<(Instant, Vec<u8>)>();
    let writer = std::thread::spawn(move || {
        for (at, data) in rx {
            let due = at + ONE_WAY;
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            }
            if to.write_all(&data).is_err() {
                break;
            }
        }
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
    let mut buf = vec![0u8; 64 * 1024];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 || tx.send((Instant::now(), buf[..n].to_vec())).is_err() {
            break;
        }
    }
    drop(tx);
    let _ = writer.join();
}

/// Listens on a port and forwards to `backend` with the delays; returns the port.
fn relay(backend: u16) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for client in l.incoming().flatten() {
            std::thread::spawn(move || {
                // The TCP handshake: nothing moves before one round trip has passed.
                std::thread::sleep(ONE_WAY * 2);
                let Ok(server) = TcpStream::connect(("127.0.0.1", backend)) else { return };
                let _ = client.set_nodelay(true);
                let _ = server.set_nodelay(true);
                let (c2, s2) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                let up = std::thread::spawn(move || pump(c2, s2));
                pump(server, client);
                let _ = up.join();
            });
        }
    });
    port
}

// ------------------------------------------------------------ server

fn body_for(path: &str) -> (Vec<u8>, Duration, Option<&'static str>) {
    if path == "/" {
        let link = "</a.css>; rel=preload; as=style, </b.css>; rel=preload; as=style, </1.js>; rel=preload; as=script, </2.js>; rel=preload; as=script, </3.js>; rel=preload; as=script";
        (vec![b'h'; 20_000], THINK, Some(link))
    } else if path.ends_with(".css") || path.ends_with(".js") {
        (vec![b'c'; 30_000], Duration::from_millis(5), None)
    } else {
        (vec![b'i'; 12_000], Duration::from_millis(5), None)
    }
}

fn serve(h1_and_h2: bool) -> Ports {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
            let der = ck.cert.der().to_vec();
            let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut tls = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![rustls::pki_types::CertificateDer::from(der.clone())], key)
                .unwrap();
            tls.alpn_protocols = if h1_and_h2 { vec![b"h2".to_vec(), b"http/1.1".to_vec()] } else { vec![b"http/1.1".to_vec()] };
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send((l.local_addr().unwrap().port(), der)).unwrap();
            loop {
                let Ok((sock, _)) = l.accept().await else { continue };
                let _ = sock.set_nodelay(true);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let Ok(mut tls) = acceptor.accept(sock).await else { return };
                    if tls.get_ref().1.alpn_protocol() != Some(b"h2".as_slice()) {
                        let mut buf = Vec::new();
                        loop {
                            let end = loop {
                                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                    break p;
                                }
                                let mut tmp = [0u8; 4096];
                                match tls.read(&mut tmp).await {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                                }
                            };
                            let head = String::from_utf8_lossy(&buf[..end]).to_string();
                            buf.drain(..end + 4);
                            let path = head.split(' ').nth(1).unwrap_or("/").to_string();
                            let (body, think, hint) = body_for(&path);
                            if let Some(h) = hint {
                                let _ = tls.write_all(format!("HTTP/1.1 103 Early Hints\r\nLink: {h}\r\n\r\n").as_bytes()).await;
                            }
                            tokio::time::sleep(think).await;
                            let mut out = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
                            out.extend_from_slice(&body);
                            if tls.write_all(&out).await.is_err() {
                                return;
                            }
                        }
                    }
                    let mut b = h2::server::Builder::new();
                    b.initial_window_size(1 << 20);
                    let Ok(mut conn) = b.handshake::<_, Bytes>(tls).await else { return };
                    while let Some(Ok((req, mut respond))) = conn.accept().await {
                        tokio::spawn(async move {
                            let (body, think, hint) = body_for(req.uri().path());
                            if let Some(h) = hint {
                                let _ = respond.send_informational(http::Response::builder().status(103).header("link", h).body(()).unwrap());
                            }
                            tokio::time::sleep(think).await;
                            let resp = http::Response::builder().status(200).header("content-type", "application/octet-stream").body(()).unwrap();
                            let Ok(mut send) = respond.send_response(resp, false) else { return };
                            let mut sent = 0;
                            while sent < body.len() {
                                send.reserve_capacity(body.len() - sent);
                                let cap = match std::future::poll_fn(|cx| send.poll_capacity(cx)).await {
                                    Some(Ok(c)) => c,
                                    _ => return,
                                };
                                let n = cap.min(body.len() - sent);
                                if n == 0 {
                                    continue;
                                }
                                if send.send_data(Bytes::copy_from_slice(&body[sent..sent + n]), sent + n == body.len()).is_err() {
                                    return;
                                }
                                sent += n;
                            }
                        });
                    }
                });
            }
        });
    });
    let (backend, cert) = rx.recv().unwrap();
    Ports { backend, cert }
}

struct Ports {
    backend: u16,
    cert: Vec<u8>,
}

// ------------------------------------------------------------ the page

#[derive(Clone, Copy)]
struct Opts {
    h2: bool,
    preconnect: bool,
    hints: bool,
    priorities: bool,
}

fn resources() -> Vec<(String, Priority)> {
    let mut v = vec![("/a.css".to_string(), Priority::Style), ("/b.css".into(), Priority::Style)];
    v.extend((1..=3).map(|i| (format!("/{i}.js"), Priority::Script)));
    v.extend((0..24).map(|i| (format!("/img{i}.png"), Priority::Image)));
    v
}

/// Time from the start of the navigation until the last of the 30 resources is complete.
fn load(o: Opts, a: &Ports, b: &Ports, port_a: u16, port_b: u16) -> (Duration, Duration) {
    let c = Arc::new(Client::new(ClientConfig {
        cache_budget_bytes: 0,
        http2: o.h2,
        max_connections_per_host: 6,
        test_root_certs: vec![a.cert.clone(), b.cert.clone()],
        ..ClientConfig::default()
    }));
    let origin_b = format!("https://localhost:{port_b}");
    let t0 = Instant::now();
    if o.preconnect {
        // The shell knows the asset host from the previous visit (or a `preconnect` link): it
        // starts opening the connection before the document is even requested.
        if o.h2 {
            c.preconnect_for(&format!("{origin_b}/"), Some("https://page.test"), AddressPolicy::Any);
        } else {
            c.preconnect_many(&format!("{origin_b}/"), 6);
        }
    }
    let early: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::default();
    let hinted: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut doc = Request::get(format!("https://localhost:{port_a}/"));
    if o.priorities {
        doc.priority = Priority::Document;
    }
    if o.hints {
        let (c2, early2, hinted2, origin) = (c.clone(), early.clone(), hinted.clone(), origin_b.clone());
        doc.early_hints = Some(EarlyHints(Arc::new(move |h| {
            for (k, v) in h {
                if k != "link" {
                    continue;
                }
                for part in v.split(", ") {
                    let Some(path) = part.strip_prefix('<').and_then(|p| p.split('>').next()) else { continue };
                    let prio = if path.ends_with(".css") { Priority::Style } else { Priority::Script };
                    hinted2.lock().unwrap().push(path.to_string());
                    let (c3, url) = (c2.clone(), format!("{origin}{path}"));
                    let h = std::thread::spawn(move || {
                        let mut r = Request::get(url);
                        r.priority = prio;
                        c3.fetch(&r).unwrap();
                    });
                    early2.lock().unwrap().push(h);
                }
            }
        })));
    }
    c.fetch(&doc).unwrap();
    let doc_done = t0.elapsed();
    if std::env::var("STATS").is_ok() {
        eprintln!("  after doc: parked {} idle {} live {}", c.parked_connections(), c.idle_connections(), c.live_connections());
    }
    // "Parsing" the document found the sub-resources (those announced earlier are in flight already).
    let skip = hinted.lock().unwrap().clone();
    let reqs: Vec<Request> = resources()
        .into_iter()
        .filter(|(p, _)| !skip.contains(p))
        .map(|(p, prio)| {
            let mut r = Request::get(format!("{origin_b}{p}"));
            if o.priorities {
                r.priority = prio;
            }
            r
        })
        .collect();
    let results = c.fetch_many(&reqs, 30);
    assert!(results.iter().all(|r| r.is_ok()), "{:?}", results.iter().find(|r| r.is_err()));
    for h in std::mem::take(&mut *early.lock().unwrap()) {
        h.join().unwrap();
    }
    let total = t0.elapsed();
    if std::env::var("STATS").is_ok() {
        let st = c.stats();
        eprintln!("  [{} doc {} ms, page {} ms] opened {} h2 {} preconn started {} ready {} hits {} tls {} resumed {}", if o.h2 { "h2" } else { "h1" }, doc_done.as_millis(), total.as_millis(), st.connections_opened, st.h2_connections, st.preconnects_started, st.preconnects_ready, st.preconnect_hits, st.tls_handshakes, st.tls_resumed);
    }
    (doc_done, total)
}

fn median(v: &mut [Duration]) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn main() {
    let runs: usize = std::env::var("RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(9);
    let a: Ports = serve(true);
    let b: Ports = serve(true);
    let (port_a, port_b) = (relay(a.backend), relay(b.backend));
    println!("30 resources (document on A, 29 on B), 50 ms round trip, document think time 80 ms, median of {runs}");
    let cases = [
        ("HTTP/2 baseline", Opts { h2: true, preconnect: false, hints: false, priorities: false }),
        ("HTTP/2 + preconnect to the asset host", Opts { h2: true, preconnect: true, hints: false, priorities: false }),
        ("HTTP/2 + early hints", Opts { h2: true, preconnect: false, hints: true, priorities: false }),
        ("HTTP/2 + preconnect + early hints + priorities", Opts { h2: true, preconnect: true, hints: true, priorities: true }),
        ("HTTP/1.1 baseline (6 connections)", Opts { h2: false, preconnect: false, hints: false, priorities: false }),
        ("HTTP/1.1 + preconnect_many(6) to the asset host", Opts { h2: false, preconnect: true, hints: false, priorities: false }),
        ("HTTP/1.1 + preconnect + early hints", Opts { h2: false, preconnect: true, hints: true, priorities: false }),
    ];
    for (name, o) in cases {
        let (mut docs, mut alls) = (Vec::new(), Vec::new());
        for _ in 0..runs {
            let (d, t) = load(o, &a, &b, port_a, port_b);
            docs.push(d);
            alls.push(t);
        }
        println!("{name:<52} document {:>4} ms, page {:>4} ms", median(&mut docs).as_millis(), median(&mut alls).as_millis());
    }
}

