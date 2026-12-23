//! A page load over HTTP/2 and over HTTP/3 through a simulated path: 1 document (20 KB, 80 ms of
//! thinking), then 5 style sheets and scripts of 30 KB and 24 images of 12 KB, 50 ms round trip.
//! Both are repeat visits with cold connections: the client knows what the origin speaks.
//!
//!   cargo run --release -p lean_net --features http3 --example h3load [runs]
//!
//! The path is a relay in this process. For UDP it delays each datagram by half the round trip and
//! drops the given share; `quinn` on both ends reacts to that itself. TCP cannot be treated like
//! this without privileges (the kernel would have to lose the segments), so its side is a MODEL:
//! the relay reads the bytes and computes when each 1448-byte segment would arrive under NewReno
//! with an initial window of 10 (RFC 6928), where a lost segment is resent one round trip later,
//! halves the window (times 0.7, as Cubic does), and holds back everything behind it. Bandwidth
//! is not limited on either side.

#[cfg(not(feature = "http3"))]
fn main() {
    eprintln!("needs --features http3");
}

#[cfg(feature = "http3")]
#[path = "../tests/h3_support/mod.rs"]
mod h3_support;

#[cfg(feature = "http3")]
fn main() {
    run::main();
}

#[cfg(feature = "http3")]
mod run {
    use super::h3_support::{start, Opts, Origin, Udp};
    use lean_net::{Client, ClientConfig, NetProtocol, Profile, Request};
    use std::collections::{HashMap, VecDeque};
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream, UdpSocket};
    use tokio::time::Instant;

    const ONE_WAY: Duration = Duration::from_millis(25);
    const SEGMENT: usize = 1448;

    /// Loss in units of 1/10000 and a small generator (SplitMix64) for it.
    #[derive(Default)]
    struct Net {
        loss: AtomicU64,
        rng: AtomicU64,
        block_udp: std::sync::atomic::AtomicBool,
    }

    impl Net {
        fn lost(&self) -> bool {
            let mut z = self.rng.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) % 10_000 < self.loss.load(Ordering::Relaxed)
        }
    }

    /// One direction of a TCP connection under the model in the head comment.
    async fn tcp_half(mut from: tokio::net::tcp::OwnedReadHalf, mut to: tokio::net::tcp::OwnedWriteHalf, net: Arc<Net>, open_at: Instant) {
        let rtt = ONE_WAY * 2;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Instant, Vec<u8>)>(4096);
        tokio::spawn(async move {
            while let Some((at, b)) = rx.recv().await {
                tokio::time::sleep_until(at).await;
                if to.write_all(&b).await.is_err() {
                    return;
                }
            }
            let _ = to.shutdown().await;
        });
        let (mut cwnd, mut ssthresh) = (10f64, f64::MAX);
        // When each segment under way is acknowledged.
        let mut acks: VecDeque<Instant> = VecDeque::new();
        let mut in_order = open_at;
        loop {
            // Room in the window first: what waits, waits in the sender's socket.
            tokio::time::sleep_until(open_at).await;
            while acks.len() as f64 >= cwnd.floor() {
                let a = acks.pop_front().unwrap();
                tokio::time::sleep_until(a).await;
                cwnd += if cwnd < ssthresh { 1.0 } else { 1.0 / cwnd };
            }
            while acks.front().is_some_and(|a| *a <= Instant::now()) {
                acks.pop_front();
                cwnd += if cwnd < ssthresh { 1.0 } else { 1.0 / cwnd };
            }
            let mut b = vec![0; SEGMENT];
            let Ok(n @ 1..) = from.read(&mut b).await else { return };
            b.truncate(n);
            let mut sent = Instant::now();
            if net.lost() {
                sent += rtt;
                ssthresh = (cwnd * 0.7).max(2.0);
                cwnd = ssthresh;
                while net.lost() {
                    sent += Duration::from_millis(200).max(rtt * 2);
                }
            }
            acks.push_back(sent + rtt);
            in_order = in_order.max(sent + ONE_WAY);
            if tx.send((in_order, b)).await.is_err() {
                return;
            }
        }
    }

    async fn relay(tcp: TcpListener, udp: UdpSocket, origin: u16, net: Arc<Net>) {
        let n2 = net.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = tcp.accept().await {
                let _ = c.set_nodelay(true);
                let net = n2.clone();
                tokio::spawn(async move {
                    let s = TcpStream::connect(("127.0.0.1", origin)).await.unwrap();
                    let _ = s.set_nodelay(true);
                    // The connection is there one round trip after it was asked for.
                    let open_at = Instant::now() + ONE_WAY * 2;
                    let ((cr, cw), (sr, sw)) = (c.into_split(), s.into_split());
                    tokio::spawn(tcp_half(cr, sw, net.clone(), open_at));
                    tokio::spawn(tcp_half(sr, cw, net, open_at));
                });
            }
        });
        let udp = Arc::new(udp);
        let paths: Mutex<HashMap<SocketAddr, Arc<UdpSocket>>> = Mutex::default();
        let mut b = vec![0; 65_536];
        while let Ok((n, client)) = udp.recv_from(&mut b).await {
            if net.block_udp.load(Ordering::Relaxed) || net.lost() {
                continue;
            }
            let known = paths.lock().unwrap().get(&client).cloned();
            let up = match known {
                Some(u) => u,
                None => {
                    let u = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                    u.connect(("127.0.0.1", origin)).await.unwrap();
                    paths.lock().unwrap().insert(client, u.clone());
                    let (u2, down, net) = (u.clone(), udp.clone(), net.clone());
                    tokio::spawn(async move {
                        let mut b = vec![0; 65_536];
                        loop {
                            let Ok(n) = u2.recv(&mut b).await else { continue };
                            if !net.lost() {
                                let (d, down) = (b[..n].to_vec(), down.clone());
                                let at = Instant::now() + ONE_WAY;
                                tokio::spawn(async move {
                                    tokio::time::sleep_until(at).await;
                                    let _ = down.send_to(&d, client).await;
                                });
                            }
                        }
                    });
                    u
                }
            };
            let (d, at) = (b[..n].to_vec(), Instant::now() + ONE_WAY);
            tokio::spawn(async move {
                tokio::time::sleep_until(at).await;
                let _ = up.send(&d).await;
            });
        }
    }

    fn load(o: &Origin, port: u16, http3: bool) -> (Duration, NetProtocol) {
        let profile = Profile::ephemeral();
        let config = |http3| ClientConfig { profile: Some(profile.clone()), http3, ..o.config() };
        let url = |p: &str| format!("https://localhost:{port}{p}");
        // The earlier visit.
        Client::new(config(false)).fetch(&Request::get(url("/"))).unwrap();
        Client::new(config(true)).fetch(&Request::get(url("/"))).unwrap();
        let c = Client::new(config(http3));
        let t = std::time::Instant::now();
        let doc = c.fetch_detailed(&Request::get(url("/bytes/20000/80"))).unwrap();
        let rest: Vec<Request> = (0..29).map(|i| Request::get(url(if i < 5 { "/bytes/30000/0" } else { "/bytes/12000/0" }))).collect();
        assert!(c.fetch_many(&rest, 29).iter().all(|r| r.is_ok()));
        (t.elapsed(), doc.protocol)
    }

    pub fn main() {
        let runs: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(31);
        let net = Arc::new(Net::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let (n2, (otx, orx)) = (net.clone(), std::sync::mpsc::channel::<u16>());
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = tcp.local_addr().unwrap().port();
                let udp = UdpSocket::bind(("127.0.0.1", port)).await.unwrap();
                tx.send(port).unwrap();
                relay(tcp, udp, orx.recv().unwrap(), n2).await;
            });
        });
        let port = rx.recv().unwrap();
        let o = start(Opts { udp: Udp::Serve, h2: true, alt_svc: format!("h3=\":{port}\"; ma=3600") });
        otx.send(o.port).unwrap();
        println!("30 resources, 50 ms round trip, {runs} runs each; TCP loss is modelled (see the source)");
        println!("{:<22} {:>10} {:>10} {:>10}", "", "median", "10%", "90%");
        let show = |label: &str, http3: bool| {
            net.rng.store(1, Ordering::Relaxed);
            let mut t: Vec<Duration> = (0..runs).map(|_| load(&o, port, http3).0).collect();
            t.sort_unstable();
            let ms = |d: Duration| format!("{:.0} ms", d.as_secs_f64() * 1000.0);
            println!("{label:<22} {:>10} {:>10} {:>10}", ms(t[runs / 2]), ms(t[runs / 10]), ms(t[runs * 9 / 10]));
        };
        for loss in [0, 100, 200] {
            net.loss.store(loss, Ordering::Relaxed);
            show(&format!("h2, {} % loss", loss / 100), false);
            show(&format!("h3, {} % loss", loss / 100), true);
        }
        net.loss.store(0, Ordering::Relaxed);
        net.block_udp.store(true, Ordering::Relaxed);
        let (t, p) = load(&o, port, true);
        println!("h3 known, UDP blocked:  {:.0} ms over {}", t.as_secs_f64() * 1000.0, p.alpn());
    }
}
