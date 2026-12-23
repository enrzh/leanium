//! A local origin that speaks HTTP/1.1 or HTTP/2 over TCP and HTTP/3 over UDP on the same port,
//! and says so with `Alt-Svc`. Shared by `tests/h3.rs` and `examples/h3load.rs`.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf, Bytes};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub enum Udp {
    /// HTTP/3.
    Serve,
    /// The port swallows everything, like a firewall.
    Silent,
    /// A QUIC server whose streams answer with these bytes, for ever if told so.
    Raw(Vec<u8>, bool),
}

pub struct Opts {
    pub udp: Udp,
    /// Offer HTTP/2 on TCP.
    pub h2: bool,
    /// `Alt-Svc` value; `{port}` is replaced.
    pub alt_svc: String,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts { udp: Udp::Serve, h2: true, alt_svc: "h3=\":{port}\"; ma=3600".into() }
    }
}

#[derive(Default)]
pub struct Counts {
    pub tcp: AtomicUsize,
    pub quic: AtomicUsize,
    /// Datagrams swallowed by [`Udp::Silent`].
    pub datagrams: AtomicUsize,
    pub h3_requests: AtomicUsize,
    /// Requests whose sender gave up on them.
    pub aborted: AtomicUsize,
    /// Refuse new QUIC connections.
    pub closed: AtomicBool,
}

pub struct Origin {
    pub port: u16,
    pub cert: Vec<u8>,
    pub counts: Arc<Counts>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

impl Origin {
    pub fn url(&self, path: &str) -> String {
        format!("https://localhost:{}{path}", self.port)
    }

    pub fn config(&self) -> lean_net::ClientConfig {
        lean_net::ClientConfig {
            test_root_certs: vec![self.cert.clone()],
            test_resolver: Some(Arc::new(|_, port| Some(vec![([127, 0, 0, 1], port).into()]))),
            cache_budget_bytes: 0,
            ..Default::default()
        }
    }
}

/// `/bytes/<n>/<think ms>` has n bytes, `/echo` returns the body, `/status/<n>` that status, the
/// rest its own name after `via`.
fn answer(via: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>, Duration) {
    let mut p = path.split('/').skip(1);
    match p.next() {
        Some("bytes") => {
            let mut n = || p.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
            let size = n();
            (200, (0..size).map(|i| (i % 251) as u8).collect(), Duration::from_millis(n() as u64))
        }
        Some("echo") => (200, body.to_vec(), Duration::ZERO),
        Some("status") if via == "h3" => (p.next().and_then(|n| n.parse().ok()).unwrap_or(500), vec![], Duration::ZERO),
        _ => (200, format!("{via}:{path}").into_bytes(), Duration::ZERO),
    }
}

pub fn start(opts: Opts) -> Origin {
    let ck = rcgen::generate_simple_self_signed(["localhost", "a.test"].map(String::from).to_vec()).unwrap();
    let cert = ck.cert.der().to_vec();
    let key = PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der());
    let tls = |alpn: &[&[u8]]| {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut c = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(cert.clone())], PrivateKeyDer::Pkcs8(key.clone_key()))
            .unwrap();
        c.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
        c
    };
    let tcp_tls = tls(if opts.h2 { &[b"h2", b"http/1.1"] } else { &[b"http/1.1"] });
    let quic_tls = tls(&[b"h3"]);
    // The same number for both protocols.
    let (tcp, udp) = std::iter::repeat_with(|| {
        let t = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let u = std::net::UdpSocket::bind(t.local_addr().unwrap());
        (t, u)
    })
    .find_map(|(t, u)| u.ok().map(|u| (t, u)))
    .unwrap();
    let port = tcp.local_addr().unwrap().port();
    let alt = opts.alt_svc.replace("{port}", &port.to_string());
    let counts = Arc::new(Counts::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let c = counts.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            tcp.set_nonblocking(true).unwrap();
            let tcp = tokio::net::TcpListener::from_std(tcp).unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tcp_tls));
            let (c2, alt2) = (c.clone(), alt.clone());
            tokio::spawn(async move {
                while let Ok((sock, _)) = tcp.accept().await {
                    let _ = sock.set_nodelay(true);
                    c2.tcp.fetch_add(1, Ordering::SeqCst);
                    let (acceptor, alt) = (acceptor.clone(), alt2.clone());
                    tokio::spawn(async move {
                        let Ok(tls) = acceptor.accept(sock).await else { return };
                        if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
                            serve_h2(tls, alt).await;
                        } else {
                            serve_h1(tls, alt).await;
                        }
                    });
                }
            });
            match opts.udp {
                Udp::Silent => {
                    udp.set_nonblocking(true).unwrap();
                    let udp = tokio::net::UdpSocket::from_std(udp).unwrap();
                    tokio::spawn(async move {
                        let mut b = [0; 2048];
                        while udp.recv(&mut b).await.is_ok() {
                            c.datagrams.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                }
                udp_mode => {
                    let raw = match udp_mode {
                        Udp::Raw(b, forever) => Some((Bytes::from(b), forever)),
                        _ => None,
                    };
                    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(quic_tls).unwrap();
                    let cfg = quinn::ServerConfig::with_crypto(Arc::new(crypto));
                    let ep = quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(cfg), udp, Arc::new(quinn::TokioRuntime)).unwrap();
                    tokio::spawn(async move {
                        while let Some(inc) = ep.accept().await {
                            c.quic.fetch_add(1, Ordering::SeqCst);
                            if c.closed.load(Ordering::SeqCst) {
                                inc.refuse();
                                continue;
                            }
                            let (raw, alt, c) = (raw.clone(), alt.clone(), c.clone());
                            tokio::spawn(async move {
                                let Ok(conn) = inc.await else { return };
                                match raw {
                                    Some((b, forever)) => serve_raw(conn, b, forever).await,
                                    None => serve_h3(conn, alt, c).await,
                                }
                            });
                        }
                    });
                }
            }
            let _ = stopped.await;
        });
    });
    Origin { port, cert, counts, _stop: stop }
}

type Tls = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;

async fn serve_h1(mut s: Tls, alt: String) {
    let mut buf = Vec::new();
    loop {
        let end = loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p + 4;
            }
            match s.read_buf(&mut buf).await {
                Ok(n) if n > 0 => {}
                _ => return,
            }
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
        let len = head.lines().find_map(|l| l.strip_prefix("content-length: ")?.parse::<usize>().ok()).unwrap_or(0);
        while buf.len() < end + len {
            if s.read_buf(&mut buf).await.unwrap_or(0) == 0 {
                return;
            }
        }
        let path = head.split(' ').nth(1).unwrap_or("/").to_string();
        let (status, body, think) = answer("h1", &path, &buf[end..end + len]);
        buf.drain(..end + len);
        tokio::time::sleep(think).await;
        let mut out = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nalt-svc: {alt}\r\n\r\n", body.len()).into_bytes();
        out.extend(body);
        if s.write_all(&out).await.is_err() {
            return;
        }
    }
}

async fn serve_h2(s: Tls, alt: String) {
    let mut b = h2::server::Builder::new();
    b.initial_window_size(1 << 20).initial_connection_window_size(4 << 20).max_send_buffer_size(4 << 20);
    let Ok(mut conn) = b.handshake::<_, Bytes>(s).await else { return };
    while let Some(Ok((req, mut respond))) = conn.accept().await {
        let alt = alt.clone();
        tokio::spawn(async move {
            let path = req.uri().path().to_string();
            let mut data = Vec::new();
            let mut body = req.into_body();
            while let Some(Ok(b)) = body.data().await {
                let _ = body.flow_control().release_capacity(b.len());
                data.extend_from_slice(&b);
            }
            let (status, body, think) = answer("h2", &path, &data);
            tokio::time::sleep(think).await;
            let r = http::Response::builder().status(status).header("alt-svc", alt).header("content-length", body.len()).body(()).unwrap();
            if let Ok(mut s) = respond.send_response(r, false) {
                let _ = s.send_data(body.into(), true);
            }
        });
    }
}

async fn serve_h3(conn: quinn::Connection, alt: String, counts: Arc<Counts>) {
    let quic = conn.clone();
    let Ok(mut h) = h3::server::builder().build::<_, Bytes>(h3_quinn::Connection::new(conn)).await else { return };
    while let Ok(Some(r)) = h.accept().await {
        counts.h3_requests.fetch_add(1, Ordering::SeqCst);
        let (alt, counts, quic) = (alt.clone(), counts.clone(), quic.clone());
        tokio::spawn(async move {
            let Ok((req, mut s)) = r.resolve_request().await else { return };
            let path = req.uri().path().to_string();
            let mut data = Vec::new();
            loop {
                match s.recv_data().await {
                    Ok(Some(mut b)) => {
                        let n = b.remaining();
                        data.extend_from_slice(&b.copy_to_bytes(n));
                    }
                    Ok(None) => break,
                    Err(_) => {
                        counts.aborted.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                }
            }
            match path.as_str() {
                "/reject" => return s.stop_stream(h3::error::Code::H3_REQUEST_REJECTED),
                "/die" => return quic.close(1u32.into(), b"gone"),
                "/hints" => {
                    let _ = s.send_response(http::Response::builder().status(103).header("link", "</a.css>; rel=preload").body(()).unwrap()).await;
                }
                _ => {}
            }
            let (status, body, think) = answer("h3", &path, &data);
            tokio::time::sleep(think).await;
            let len = if path == "/short" { body.len() + 5 } else { body.len() };
            let r = http::Response::builder().status(status).header("alt-svc", alt).header("content-type", "text/plain").header("content-length", len).body(()).unwrap();
            let mut ok = s.send_response(r).await.is_ok();
            let mut body = Bytes::from(body);
            while ok && !body.is_empty() {
                let n = body.len().min(16 * 1024);
                ok = s.send_data(body.split_to(n)).await.is_ok();
            }
            if ok && path == "/hang" {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            if !ok || s.finish().await.is_err() {
                counts.aborted.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
}

/// Correct set-up, then `bytes` on every request stream (over and over).
async fn serve_raw(conn: quinn::Connection, bytes: Bytes, forever: bool) {
    let Ok(mut control) = conn.open_uni().await else { return };
    let _ = control.write_all(&[0, 4, 0]).await;
    while let Ok((mut s, _r)) = conn.accept_bi().await {
        let bytes = bytes.clone();
        tokio::spawn(async move {
            while s.write_all(&bytes).await.is_ok() && forever {}
            let _ = s.finish();
            let _ = s.stopped().await;
        });
    }
}
