//! Names of hosts, for a process that cannot look them up. This is in the browser.
//!
//! An address of this machine goes to script as `….local` with a random name, as other browsers do it.
//! They tell such names to the network they are in; this one does not. But another page of
//! this browser may be the other side of the call, so the names of all are kept here. The rest
//! finds a way by the packets that come from here.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::streams::Place;
use crate::words::{Reach, Server};

/// Most names that are kept.
const MAX_NAMES: usize = 1024;
/// Longest name of a host.
const MAX_HOST: usize = 253;

/// Nothing may leave this machine, as in tests and measurements.
static HOME: AtomicBool = AtomicBool::new(false);

/// From now on, connections of this process reach nothing but this machine.
pub fn stay_home() {
    HOME.store(true, Ordering::Relaxed);
}

/// Whether packets may go there.
fn may_reach(ip: IpAddr) -> bool {
    // The addresses of this machine that others go by have a name here.
    !HOME.load(Ordering::Relaxed) || ip.is_loopback() || names().as_ref().is_some_and(|all| all.values().any(|own| *own == ip))
}

static NAMES: Mutex<Option<HashMap<String, IpAddr>>> = Mutex::new(None);

fn names() -> MutexGuard<'static, Option<HashMap<String, IpAddr>>> {
    NAMES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps a name that a process has made up. `false` if it is none, or not a new one.
pub(crate) fn keep(name: &str, ip: IpAddr) -> bool {
    let stem = name.strip_suffix(".local").unwrap_or("");
    let is_ours = stem.len() == 36 && stem.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-');
    let mut names = names();
    let all = names.get_or_insert_default();
    if !is_ours || all.len() >= MAX_NAMES || all.contains_key(name) {
        return false;
    }
    all.insert(name.to_owned(), ip);
    true
}

/// Nobody needs these any more.
pub(crate) fn forget(gone: &[String]) {
    let mut names = names();
    if let Some(all) = names.as_mut() {
        all.retain(|name, _| !gone.contains(name));
        if all.is_empty() {
            *names = None;
        }
    }
}

/// A way to the other side with its address in place of a name. `None` if there is nothing to be
/// had: it is not by UDP, or nobody knows the name. This may take seconds.
pub(crate) fn candidate(text: &str, may: impl Fn(IpAddr) -> bool) -> Option<String> {
    let text = text.trim();
    let mut words: Vec<&str> = text.strip_prefix("a=").unwrap_or(text).split_ascii_whitespace().collect();
    if words.len() < 8 || !words[2].eq_ignore_ascii_case("udp") || !words[0].starts_with("candidate:") {
        return None;
    }
    let ip = words[4].parse::<IpAddr>().ok().or_else(|| {
        let host = words[4].to_ascii_lowercase();
        // Any other name would let a page ask the name servers of the user for whatever it likes.
        if host.len() > MAX_HOST || !host.ends_with(".local") {
            return None;
        }
        let known = names().as_ref().and_then(|all| all.get(&host).copied());
        if known.is_some() || HOME.load(Ordering::Relaxed) {
            return known;
        }
        Some((host.as_str(), 0).to_socket_addrs().ok()?.next()?.ip())
    })?;
    if !may_reach(ip) || !may(ip) {
        return None;
    }
    let ip = ip.to_string();
    words[4] = &ip;
    Some(words.join(" "))
}

/// How a server is spoken to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    Udp,
    Tcp,
    Tls,
}

/// The host and port of a server as script names it, whether it is one that passes on, and how it is spoken to.
/// `None` for those that cannot be, and for nonsense.
pub(crate) fn address(url: &str) -> Option<(&str, u16, bool, By)> {
    let (scheme, rest) = url.trim().split_once(':')?;
    let (passes_on, is_safe) = match scheme.to_ascii_lowercase().as_str() {
        "stun" => (false, false),
        "turn" => (true, false),
        "turns" => (true, true),
        _ => return None,
    };
    let (host, query) = rest.split_once('?').unwrap_or((rest, ""));
    let by = match query.to_ascii_lowercase().as_str() {
        "" | "transport=tcp" if is_safe => By::Tls,
        "" | "transport=udp" if !is_safe => By::Udp,
        "transport=tcp" if passes_on => By::Tcp,
        _ => return None,
    };
    let (host, port) = match host.strip_prefix('[').and_then(|h| h.split_once(']')) {
        Some((host, port)) => (host, port),
        None => host.find(':').map_or((host, ""), |at| host.split_at(at)),
    };
    let port = match port.strip_prefix(':') {
        Some(port) => port.parse().ok().filter(|p| *p != 0)?,
        None if port.is_empty() => if is_safe { 5349 } else { 3478 },
        None => return None,
    };
    (!host.is_empty() && host.len() <= MAX_HOST).then_some((host, port, passes_on, by))
}

/// Whether a page may have a connection to this port opened. What it says there is not HTTP, so the ports of other
/// services are none of its business.
fn is_fit(port: u16) -> bool {
    port >= 1024 || matches!(port, 53 | 80 | 443)
}

/// Looks up the servers of a page: of each the first address of either kind. Those that are reached by a stream get a number from
/// `stream`, and are looked up when they are dialled. The others are left out unless the page `may` reach their address.
pub(crate) fn servers(named: Vec<[String; 3]>, stream: impl Fn(Place) -> Option<u32>, may: impl Fn(IpAddr) -> bool) -> Vec<Server> {
    let mut all: Vec<Server> = Vec::new();
    for [url, user, password] in named {
        let Some((host, port, passes_on, by)) = address(&url) else { continue };
        if HOME.load(Ordering::Relaxed) && !host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
            continue;
        }
        if by != By::Udp {
            let place = Place { host: host.to_owned(), port, tls: by == By::Tls };
            if let Some(number) = Some(place).filter(|_| is_fit(port) && all.len() < crate::words::MAX_SERVERS).and_then(&stream) {
                all.push(Server { at: Reach::Stream(number), login: Some((user, password)) });
            }
            continue;
        }
        let Ok(found) = (host, port).to_socket_addrs() else { continue };
        let found: Vec<SocketAddr> = found.filter(|a| may(a.ip())).collect();
        for wants_four in [true, false] {
            let Some(at) = found.iter().find(|a| a.is_ipv4() == wants_four) else { continue };
            let server = Server { at: Reach::Udp(*at), login: passes_on.then(|| (user.clone(), password.clone())) };
            if all.len() < crate::words::MAX_SERVERS && !all.contains(&server) {
                all.push(server);
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_read_as_script_names_them() {
        assert_eq!(address("stun:stun.example.org"), Some(("stun.example.org", 3478, false, By::Udp)));
        assert_eq!(address("TURN:[2001:db8::1]:99?transport=udp"), Some(("2001:db8::1", 99, true, By::Udp)));
        assert_eq!(address("turn:a?transport=tcp"), Some(("a", 3478, true, By::Tcp)));
        assert_eq!(address("turns:a"), Some(("a", 5349, true, By::Tls)));
        assert_eq!(address("turns:a:443?transport=tcp"), Some(("a", 443, true, By::Tls)));
        for bad in ["", "stun:", "http://a", "turns:a?transport=udp", "stun:a?transport=tcp", "turn:a?x", "stun:a:0", "stun:a:99999", "stun:[::1"] {
            assert_eq!(address(bad), None, "{bad}");
        }
        let some = |url: &str| servers(vec![[url.into(), "u".into(), "p".into()]], |_| Some(7), |ip| ip != "127.0.0.2".parse::<IpAddr>().unwrap());
        assert_eq!(some("turn:127.0.0.1:5")[0].at, Reach::Udp("127.0.0.1:5".parse().unwrap()));
        assert!(some("stun:127.0.0.2:5000").is_empty() && some("turn:127.0.0.2:5000").is_empty());
        assert_eq!(some("turns:127.0.0.1:443")[0].at, Reach::Stream(7));
        assert!(some("turn:127.0.0.1:25?transport=tcp").is_empty());
    }

    #[test]
    fn the_document_must_allow_the_resolved_peer() {
        let name = "01234567-89ab-4cde-8f01-23456789abce.local";
        let ip = IpAddr::from([127, 0, 0, 1]);
        assert!(keep(name, ip));
        for host in [name, "127.0.0.1", "::1"] {
            let text = format!("candidate:1 1 udp 99 {host} 5000 typ host");
            assert_eq!(candidate(&text, |at| !at.is_loopback()), None);
            assert!(candidate(&text, |at| at.is_loopback()).is_some());
        }
        forget(&[name.to_owned()]);
    }

    #[test]
    fn a_made_up_name_leads_to_its_address() {
        let name = "01234567-89ab-4cde-8f01-23456789abcd.local";
        let ip: IpAddr = "192.0.2.5".parse().unwrap();
        let way = |host: &str| format!("candidate:1 1 udp 99 {host} 7 typ host");
        assert!(keep(name, ip) && !keep(name, ip) && !keep("www.example.org", ip));
        let candidate = |text: &str| candidate(text, |_| true);
        assert_eq!(candidate(&way(name)), Some(way("192.0.2.5")));
        forget(&[name.to_owned()]);
        assert_eq!(candidate(&way("192.0.2.5")), Some(way("192.0.2.5")));
        assert_eq!(candidate(&way("www.example.org")), None);
        assert_eq!(candidate("candidate:1 1 tcp 99 192.0.2.5 9 typ host tcptype active"), None);
        assert_eq!(candidate("candidate:1"), None);
    }
}
