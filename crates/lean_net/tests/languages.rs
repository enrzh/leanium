//! `Accept-Language` on the wire.

mod common;

use common::{http, serve};
use lean_net::{Client, ClientConfig, ProxyConfig, Request};

#[test]
fn requests_say_the_languages() {
    let srv = serve(|r| {
        let said = r.header("accept-language").unwrap_or("none").to_string();
        http(200, &[("Cache-Control", "max-age=60"), ("Vary", "Accept-Language")], said.as_bytes())
    });
    let with = |languages: &[&str]| {
        let languages = languages.iter().map(|&l| l.to_owned()).collect();
        Client::new(ClientConfig { languages, proxy: Some(ProxyConfig::direct()), ..ClientConfig::default() })
    };
    let body = |c: &Client, r: &Request| String::from_utf8(c.fetch(r).unwrap().body).unwrap();
    let plain = Request::get(srv.url("/"));
    let c = with(&["de-DE", "en-US", "fr"]);
    assert_eq!(c.languages(), ["de-DE", "en-US"]);
    assert_eq!(body(&c, &plain), "de-DE,en-US;q=0.9");
    // The stored one is that of these languages.
    assert_eq!(body(&c, &plain), "de-DE,en-US;q=0.9");
    assert_eq!(srv.hits(), 1);
    let mut own = plain.clone();
    own.headers.push(("accept-language".into(), "it".into()));
    assert_eq!(body(&c, &own), "it");
    assert_eq!(body(&with(&[]), &plain), "none");
}
