//! Live timing tests (need internet): `cargo test -p lean_net --test live -- --ignored --nocapture`.

use lean_net::{Client, ClientConfig, Request};
use std::time::Instant;

fn client() -> Client {
    Client::new(ClientConfig { cache_budget_bytes: 0, ..ClientConfig::default() })
}

fn timed(c: &Client, url: &str) -> (f64, u16) {
    let t = Instant::now();
    let r = c.fetch(&Request::get(url)).unwrap();
    (t.elapsed().as_secs_f64() * 1000.0, r.status)
}

/// Ten sequential requests to one HTTPS host: one DNS lookup, one connection, one TLS handshake.
#[test]
#[ignore]
fn live_ten_sequential_requests_one_host() {
    let c = client();
    let t = Instant::now();
    let each: Vec<f64> = (0..10).map(|_| timed(&c, "https://news.ycombinator.com/news.css").0).collect();
    let s = c.stats();
    println!("10 sequential: total {:.0} ms, each {:?}", t.elapsed().as_secs_f64() * 1000.0, each.iter().map(|d| d.round()).collect::<Vec<_>>());
    println!("{s:?}");
    assert_eq!(s.connections_opened, 1);
    assert_eq!(s.tls_handshakes, 1);
    assert_eq!(s.dns_lookups, 1);
    assert_eq!(s.dns_cache_hits, 9);
}

/// The shell's pattern on Hacker News: document, then the style sheet, then the image
/// (one thread per wave, one shared client), with and without a preconnect at the start.
#[test]
#[ignore]
fn live_hacker_news_three_resources() {
    for warm in [false, true] {
        let c = client();
        let t = Instant::now();
        if warm {
            c.preconnect_many("https://news.ycombinator.com/", 3);
        }
        let doc = timed(&c, "https://news.ycombinator.com/");
        let css = std::thread::scope(|s| s.spawn(|| timed(&c, "https://news.ycombinator.com/news.css")).join().unwrap());
        let img = std::thread::scope(|s| s.spawn(|| timed(&c, "https://news.ycombinator.com/y18.svg")).join().unwrap());
        println!(
            "HN preconnect={warm}: document {:.0} ms, css {:.0} ms, svg {:.0} ms, total {:.0} ms | conns={} resumed={}/{}",
            doc.0,
            css.0,
            img.0,
            t.elapsed().as_secs_f64() * 1000.0,
            c.stats().connections_opened,
            c.stats().tls_resumed,
            c.stats().tls_handshakes
        );
        assert_eq!((doc.1, css.1, img.1), (200, 200, 200));
    }
}

/// Several hosts in sequence, twice: the second round shows reuse and DNS caching.
#[test]
#[ignore]
fn live_several_hosts() {
    let urls = ["https://example.com/", "https://github.com/", "https://www.wikipedia.org/", "https://news.ycombinator.com/news.css"];
    let c = client();
    for round in 0..2 {
        let each: Vec<f64> = urls.iter().map(|u| timed(&c, u).0.round()).collect();
        println!("round {round}: {each:?}");
    }
    let s = c.stats();
    println!("{s:?}");
    assert!(s.connections_opened <= urls.len() as u64 + 1);
}

/// TLS session resumption: a second connection to the same host resumes the first session.
#[test]
#[ignore]
fn live_tls_session_resumption() {
    let c = client();
    c.fetch(&Request::get("https://example.com/")).unwrap();
    // A burst needs more connections than the one idle one.
    let reqs: Vec<Request> = (0..3).map(|_| Request::get("https://example.com/")).collect();
    c.fetch_many(&reqs, 3);
    let s = c.stats();
    println!("{s:?}");
    assert!(s.tls_handshakes >= 2);
    assert!(s.tls_resumed >= 1, "{s:?}");
}

/// A pooled HTTPS connection that the server closed while idle must not be reused as if alive.
#[test]
#[ignore]
fn live_https_request_after_idle_period() {
    let c = client();
    for host in ["https://example.com/", "https://news.ycombinator.com/news.css"] {
        c.fetch(&Request::get(host)).unwrap();
    }
    std::thread::sleep(std::time::Duration::from_secs(25));
    for host in ["https://example.com/", "https://news.ycombinator.com/news.css"] {
        let r = c.fetch(&Request::get(host)).unwrap();
        assert_eq!(r.status, 200);
    }
    println!("{:?}", c.stats());
}
