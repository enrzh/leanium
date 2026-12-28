//! Top-level WebAuthn. Neither the RP scope nor the signed client data comes
//! from the renderer. The device only receives the SHA-256 of the latter.
mod cbor;
mod ctap;
mod pin;
#[cfg(target_os = "macos")]
mod window;
#[cfg(target_os = "macos")]
pub(super) use window::Job;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD as URL64, Engine};
use lean_style::Url;
use ring::digest::{digest, SHA256};
use serde::Deserialize;

const DENIED: &str = "NotAllowedError";
const SECURITY: &str = "SecurityError";
const UNSUPPORTED: &str = "NotSupportedError";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    challenge: String,
    timeout: u64,
    ids: Vec<String>,
    rp: String,
    uv: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    uid: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    display: String,
    #[serde(default)]
    algorithms: Vec<i64>,
    #[serde(default)]
    props: bool,
    #[serde(default)]
    rk: String,
}

struct Request {
    create: bool,
    options: Options,
    ids: Vec<Vec<u8>>,
    user: Vec<u8>,
    client: String,
}

fn sha(data: &[u8]) -> Vec<u8> {
    digest(&SHA256, data).as_ref().to_vec()
}

fn rp_id(origin: &str, requested: &str) -> Result<String> {
    let url = Url::parse(origin).map_err(|_| SECURITY)?;
    let host = url.domain().ok_or(SECURITY)?;
    let local = host == "localhost" || host.ends_with(".localhost");
    if !(url.scheme() == "https" || url.scheme() == "http" && local)
        || url.origin().ascii_serialization() != origin
    {
        return Err(SECURITY);
    }
    let rp = if requested.is_empty() {
        host.to_owned()
    } else {
        requested.to_ascii_lowercase()
    };
    let invalid = |domain: &str| {
        domain.len() > 253
            || domain.split('.').any(|l| {
                l.is_empty()
                    || l.len() > 63
                    || l.starts_with('-')
                    || l.ends_with('-')
                    || !l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
    };
    if invalid(&rp) || invalid(host) {
        return Err(SECURITY);
    }
    if host != rp && !host.strip_suffix(&rp).is_some_and(|s| s.ends_with('.')) {
        return Err(SECURITY);
    }
    if !(rp == "localhost" && host == rp) && lean_net::registrable_domain(&rp).is_none() {
        return Err(SECURITY);
    }
    Ok(rp)
}

fn binary(s: &str, limit: usize) -> Result<Vec<u8>> {
    let bytes = URL64.decode(s).map_err(|_| DENIED)?;
    if bytes.is_empty() || bytes.len() > limit {
        return Err(DENIED);
    }
    Ok(bytes)
}

impl Request {
    fn parse(origin: &str, create: bool, text: &str) -> Result<Self> {
        if text.len() > 131072 {
            return Err(DENIED);
        }
        let mut o: Options = serde_json::from_str(text).map_err(|_| DENIED)?;
        o.rp = rp_id(origin, &o.rp)?;
        binary(&o.challenge, 4096)?;
        let pref = |s: &str| matches!(s, "preferred" | "required" | "discouraged");
        if !pref(&o.uv)
            || o.ids.len() > 64
            || o.algorithms.len() > 64
            || !(1..=120000).contains(&o.timeout)
        {
            return Err(DENIED);
        }
        let ids = o
            .ids
            .iter()
            .map(|s| binary(s, 1024))
            .collect::<Result<_>>()?;
        let user = if create {
            if !pref(&o.rk)
                || [&o.name, &o.username, &o.display]
                    .iter()
                    .any(|s| s.len() > 256 || s.contains('\0'))
            {
                return Err(DENIED);
            }
            o.algorithms.retain(|a| matches!(a, -7 | -8 | -257));
            if o.algorithms.is_empty() {
                return Err(UNSUPPORTED);
            }
            binary(&o.uid, 64)?
        } else {
            Vec::new()
        };
        // CollectedClientData: preserve the limited-verification prefix and member order.
        let kind = if create { "create" } else { "get" };
        let origin = serde_json::to_string(origin).map_err(|_| SECURITY)?;
        let client = format!(
            r#"{{"type":"webauthn.{kind}","challenge":"{}","origin":{origin},"crossOrigin":false}}"#,
            o.challenge
        );
        Ok(Self {
            create,
            options: o,
            ids,
            user,
            client,
        })
    }
}

#[cfg(test)]
mod tests;
