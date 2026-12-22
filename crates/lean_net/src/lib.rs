//! `lean_net`: Leanium's blocking network layer.
//!
//! Schemes: `http`, `https` (rustls, webpki roots), `file`, `data:`, `about:blank`.
//! Redirects (limit 20), gzip/deflate/brotli decoding, timeouts, a streaming size
//! limit, MIME sniffing, and a byte-budgeted LRU response cache.
//!
//! ```no_run
//! use lean_net::{Client, ClientConfig, Request};
//! let client = Client::new(ClientConfig::default());
//! let resp = client.fetch(&Request::get("https://example.com/")).unwrap();
//! assert_eq!(resp.status, 200);
//! ```
//!
//! Cookies are not implemented; see [`CookieJar`] for the hook.

mod cache;
mod client;
mod data;
mod decode;
mod error;
mod mime;

pub use client::{Client, ClientConfig, CookieJar, Request, Response, MAX_REDIRECTS};
pub use error::NetError;
pub use mime::{parse_content_type, sniff_mime};
