//! Typed network errors.

use std::fmt;

/// Everything that can go wrong in [`crate::Client::fetch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// The URL could not be parsed or is unusable (for example a bad redirect target).
    InvalidUrl(String),
    /// Host name resolution failed.
    Dns(String),
    /// TCP connection could not be established or was dropped.
    Connect(String),
    /// TLS handshake or certificate verification failed.
    Tls(String),
    /// The overall deadline for the request expired.
    Timeout,
    /// More than the allowed number of redirects (20) were followed.
    TooManyRedirects,
    /// The response body exceeded `max_response_bytes`.
    TooLarge {
        /// The limit that was exceeded.
        limit: usize,
    },
    /// The URL scheme is not supported, or is disabled by configuration.
    UnsupportedScheme(String),
    /// The peer violated HTTP, or the body could not be decoded.
    Protocol(String),
    /// Local I/O failure (`file:` URLs).
    Io(String),
    /// The request may not contact the address it leads to ([`crate::AddressPolicy`]).
    Blocked(String),
    /// A callback of [`crate::Client::fetch_streaming`] ended the request.
    Cancelled,
    /// [`crate::CacheMode::OnlyIfCached`] and nothing usable is in the cache.
    NotCached,
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::InvalidUrl(s) => write!(f, "invalid URL: {s}"),
            NetError::Dns(s) => write!(f, "DNS error: {s}"),
            NetError::Connect(s) => write!(f, "connection error: {s}"),
            NetError::Tls(s) => write!(f, "TLS error: {s}"),
            NetError::Timeout => write!(f, "timed out"),
            NetError::TooManyRedirects => write!(f, "too many redirects"),
            NetError::TooLarge { limit } => write!(f, "response larger than {limit} bytes"),
            NetError::UnsupportedScheme(s) => write!(f, "unsupported scheme: {s}"),
            NetError::Protocol(s) => write!(f, "HTTP protocol error: {s}"),
            NetError::Blocked(s) => write!(f, "blocked: {s}"),
            NetError::Io(s) => write!(f, "I/O error: {s}"),
            NetError::Cancelled => write!(f, "cancelled"),
            NetError::NotCached => write!(f, "not in the cache"),
        }
    }
}

impl NetError {
    /// Whether a proxy refused because it wants (other) credentials: ask the user, then make a client
    /// with [`ProxyServer::with_auth`](crate::ProxyServer::with_auth). Plain `http:` through an HTTP
    /// proxy has no tunnel; there the response itself has status 407.
    pub fn is_proxy_auth(&self) -> bool {
        matches!(self, NetError::Connect(m) if m.starts_with("proxy ") && m.ends_with(crate::proxy::AUTH_NEEDED))
    }
}

impl std::error::Error for NetError {}
