//! Whatever a server sends, no code here may panic: that would end the browser. Random values for
//! everything it decides about go through the parsers, in a debug build, where overflows show.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use url::Url;

use crate::cache::{self, Cache};
use crate::cookies::{CookieContext, MemoryCookieJar};
use crate::profile::hsts;
use crate::*;

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    fn of<'a, T: ?Sized>(&mut self, all: &[&'a T]) -> &'a T {
        all[self.below(all.len())]
    }

    /// A number, or what somebody may take for one.
    fn number(&mut self) -> String {
        const EDGES: &[&str] = &[
            "", "-", "+", "0", "00", "-0", "-1", "+5", " 7", "1e9", "0x10", "1.5", "NaN", "inf", "99", "100", "255", "256", "65535", "65536", "2147483647",
            "2147483648", "4294967295", "4294967296", "253402300799", "253402300800", "9223372036854775806", "9223372036854775807", "9223372036854775808",
            "-9223372036854775808", "-9223372036854775809", "18446744073709551614", "18446744073709551615", "18446744073709551616",
            "340282366920938463463374607431768211456", "\u{664}\u{665}",
        ];
        match self.below(6) {
            0..=2 => self.of(EDGES).into(),
            3 => (1u128 << self.below(70)).to_string(),
            4 => "9".repeat(1 + self.below(25)),
            _ => self.below(70).to_string(),
        }
    }

    /// One of the patterns with a number for every `#`, and sometimes damaged.
    fn text(&mut self, patterns: &[&str]) -> String {
        let pattern = self.of(patterns);
        // Often only one of them is odd, or nothing would get past the first check.
        let odd = (self.below(3) > 0).then(|| self.below(pattern.matches('#').count()));
        let mut out = String::new();
        for (i, part) in pattern.split('#').enumerate() {
            if i > 0 {
                match odd.is_none_or(|o| o == i - 1) {
                    true => out += &self.number(),
                    false => out += &(10 + self.below(13)).to_string(),
                }
            }
            out += part;
        }
        if self.below(4) == 0 {
            self.damage(&mut out);
        }
        out
    }

    fn damage(&mut self, s: &mut String) {
        for _ in 0..1 + self.below(3) {
            let mut at = self.below(s.len() + 1);
            while !s.is_char_boundary(at) {
                at -= 1;
            }
            match self.below(4) {
                0 => s.truncate(at),
                1 => s.insert_str(at, &s.clone()),
                2 => drop(s.drain(..at)),
                _ => {
                    let new = self.of(&["\"", "\\", "\0", ",", ";", "=", "%", "%F", "''", "/", "*", " ", "\t", "[", ":", "\u{fc}", "\u{1f600}", "\u{2028}"]);
                    s.insert_str(at, new);
                }
            }
        }
    }

    fn bytes(&mut self, good: &[u8]) -> Vec<u8> {
        let mut out = good.to_vec();
        for _ in 0..self.below(6) {
            let at = self.below(out.len());
            match self.below(5) {
                0 => out.truncate(at),
                1 if !out.is_empty() => out[at] = [0, 1, 0x7f, 0x80, 0xc0, 0xfe, 0xff][self.below(7)],
                2 if !out.is_empty() => out[at] ^= 1 << self.below(8),
                3 => out.extend_from_within(at..),
                _ => {
                    let new = self.below(256) as u8;
                    out.insert(at, new);
                }
            }
        }
        out
    }
}

const DATES: &[&str] = &[
    "Sun, # Nov # #:#:# GMT", "Sun, 06 Nov # 08:49:37 GMT", "Sun, # Feb 2026 08:49:37 GMT", "Sun, 06 Nov 1994 #:#:# GMT", "Sunday, #-Nov-# #:#:# GMT",
    "Sun Nov # #:#:# #", "# Dec # #:#", "Thu, 01 Jan # 00:00:00 GMT", "#",
];
const CONTROL: &[&str] = &["max-age=#", "max-age=#, stale-while-revalidate=#", "stale-while-revalidate=#, max-age=\"#\"", "no-cache, max-age=#", "private, must-revalidate", "max-age"];
const COOKIES: &[&str] = &[
    "a=b; Max-Age=#", "a=b; Expires=Sun, # Nov # #:#:# GMT; Path=/#", "a=#; Domain=example.com; Secure; HttpOnly; SameSite=None; Partitioned", "a=b; Max-Age=#; Expires=Sun Nov # #:#:# #",
    "__Host-a=#; Secure; Path=/", "=#", "a; Domain=.#.com", "a=b; Expires=#-Nov-# #:#:#; Domain=#",
];

fn rounds() -> u64 {
    std::env::var("ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(4000)
}

/// What is printed last leads to a failure.
fn each(seed: u64, f: impl Fn(&mut Random)) {
    let first = std::env::var("SEED").ok().and_then(|r| r.parse().ok()).unwrap_or(0);
    for round in first..first + rounds() {
        println!("round {round}");
        f(&mut Random((seed + round * 8).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
    }
}

#[test]
fn headers_about_the_cache() {
    let now = Instant::now();
    each(1, |r| {
        let mut heads = Vec::new();
        for _ in 0..2 {
            let mut head: Vec<(String, String)> = Vec::new();
            for _ in 0..1 + r.below(6) {
                let (name, value) = match r.below(7) {
                    0 => ("date", r.text(DATES)),
                    1 => ("expires", r.text(DATES)),
                    2 => ("last-modified", r.text(DATES)),
                    3 => ("age", r.text(&["#"])),
                    4 => ("etag", r.text(&["\"#\"", "W/\"#\"", "#"])),
                    5 => ("vary", r.text(&["*", "accept, x-#", "#"])),
                    _ => ("cache-control", r.text(CONTROL)),
                };
                head.push((name.into(), value));
            }
            heads.push(head);
        }
        println!("{heads:?}");
        let at = match r.below(3) {
            0 => UNIX_EPOCH,
            1 => UNIX_EPOCH + Duration::from_secs(253_402_300_799),
            _ => SystemTime::now(),
        };
        let response = Response { status: 200, headers: heads[0].clone(), body: vec![1; r.below(99)], final_url: "http://x/".into(), mime: String::new(), charset: None };
        let mut c = Cache::new(4096);
        if let Some(p) = cache::policy(&heads[0], at) {
            c.insert("a", response, p, Vec::new(), now);
            c.lookup("a", &|_| None, now + p.fresh_for);
        }
        c.refresh("a", &heads[1], at, now);
        c.lookup("a", &|_| None, now);
    });
}

#[test]
fn cookies_of_any_kind() {
    let url = Url::parse("https://www.example.com/a/b").unwrap();
    each(2, |r| {
        let jar = MemoryCookieJar::with_budget(4096);
        let now = if r.below(2) == 0 { UNIX_EPOCH } else { SystemTime::now() };
        for _ in 0..4 {
            let line = r.text(COOKIES);
            println!("{line:?}");
            jar.store_at(&url, &line, r.below(2) == 0, now);
        }
        jar.cookie_header(&url, CookieContext::SameSite);
        let all = jar.snapshot();
        let file = crate::profile::small::encode_cookies(&all);
        crate::profile::small::decode_cookies(&file, 100);
    });
}

#[test]
fn other_headers() {
    each(3, |r| {
        let hsts = r.text(&["max-age=#", "max-age=\"#\"; includeSubDomains", "includeSubDomains; max-age=#; preload"]);
        let _alt = r.text(&["h3=\":#\"; ma=#", "h3=\"a.test:#\"; ma=\"#\"; persist=1", "h2=\":1\", h3=\":443\"; ma=#", "clear"]);
        let range = r.text(&["bytes #-#/#", "bytes 0-#/*", "bytes 5-9/#", "bytes */#", "bytes #-#/*"]);
        let kind = r.text(&["text/html; charset=#", "text/html; charset=\"#", "a/b;c=d;charset='#'", "#/#", ";#"]);
        let name = r.text(&["attachment; filename=\"#.txt\"", "attachment; filename*=UTF-8''%#%e4.pdf", "inline; filename=../#/..", "attachment; filename*=#''#", "attachment;filename=\"\\#"]);
        println!("{hsts:?} {_alt:?} {range:?} {kind:?} {name:?}");
        if let Some(p) = hsts::parse_header(&hsts) {
            let mut all = hsts::HstsStore::new(2);
            for host in ["a.test", "b.test", "c.test"] {
                all.record(host, p, u64::MAX >> r.below(64));
                all.is_known("x.a.test", r.below(9) as u64);
            }
        }
        #[cfg(feature = "http3")]
        crate::altsvc::h3_alternative(&_alt, "a.test", 443);
        crate::download::content_range(&range);
        parse_content_type(&kind);
        parse_content_disposition(&name);
        suggested_file_name(Some(&name), &format!("http://a.test/{name}?{kind}"), &kind);
        crate::proxy::ProxyServer::parse(&r.text(&["http://a.test:#", "socks5://a:b@[::1]:#", "#:#"])).ok();
        let data = r.text(&["data:text/plain;charset=#;base64,QUJD#", "data:,%#%4", "data:;base64;#,%", "data:#"]);
        println!("{data:?}");
        crate::data::decode_data_url(&data, r.below(9)).ok();
    });
}

#[test]
fn bytes_of_any_kind() {
    let gzip = {
        use std::io::Write;
        let mut g = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        g.write_all(&b"some words, some more words, and some words again. ".repeat(20)).unwrap();
        g.finish().unwrap()
    };
    let brotli = {
        let mut out = Vec::new();
        brotli::BrotliCompress(&mut &b"some words, some more words, and some words again. ".repeat(20)[..], &mut out, &Default::default()).unwrap();
        out
    };
    // Two addresses behind an alias, as DNS over HTTPS answers.
    let mut dns = b"\0\0\x81\x80\0\x01\0\x03\0\0\0\0\x01a\x04test\0\0\x01\0\x01".to_vec();
    dns.extend_from_slice(b"\xc0\x0c\0\x05\0\x01\0\0\0\x09\0\x02\xc0\x0c");
    for i in 0..2 {
        dns.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 9, 0, 4, 127, 0, 0, i]);
    }
    let heads: [&[u8]; 8] = [
        b"\0\0\0\x18ftypmp42\0\0\0\0isommp42", b"\x1a\x45\xdf\xa3\x01\0\0\0\0\0\0\x23\x42\x86\x81\x01\x42\x82\x84webm", b"\xff\xfb\x90\x64\0\x0f\xf0\0\0\x69\0\0\0\x08\0\0",
        b"RIFF\xff\xff\xff\xffWEBPVP8 ", b"  <!DOCTYPE html><p>x", b"\xef\xbb\xbf<?xml version", b"PK\x03\x04", b"ID3\x03\0\0\0\0\0",
    ];
    each(4, |r| {
        let data = r.bytes(&gzip);
        println!("gzip {data:x?}");
        decode::decode_bytes(&data, r.of(&["gzip", "x-gzip, gzip", "deflate", "br, gzip", "gzip,", "GZIP", ","]), r.below(3000)).ok();
        let data = r.bytes(&brotli);
        println!("br {data:x?}");
        decode::decode_bytes(&data, "br", r.below(3000)).ok();
        let data = r.bytes(&dns);
        println!("dns {data:x?}");
        doh::parse(&data, 1);
        let head = r.of(&heads);
        let data = r.bytes(head);
        println!("head {data:x?}");
        compute_mime(None, r.below(2) == 0, &data);
        compute_mime(Some("text/plain"), false, &data);
        sniff_mime(&data, "/a.b");
        // Frames of WebSocket and HTTP/2.
        let data = r.bytes(&[0x82, 0x7f, 0, 0, 0, 0, 0, 0, 1, 0, 0x81, 0x7e, 0, 5, b'a']);
        println!("frames {data:x?}");
        ws::parse_frame_head(&data, r.below(2) == 0).ok();
        let data = r.bytes(b"\0\0\x06\x04\0\0\0\0\0\0\x04\x7f\xff\xff\xff\0\0\x04\x08\0\0\0\0\0\0\0\0\x01\0\0\0\x07\0\0\0\0\0");
        h2guard::FrameWatch::new().feed(&data).ok();
    });
}
