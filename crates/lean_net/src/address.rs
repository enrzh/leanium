//! Address spaces and the per-request rule about which addresses may be contacted.
//!
//! After "Private Network Access": an address is public, on the local network, or on this
//! machine. A request may carry an [`AddressPolicy`]; it is applied to the addresses a name
//! resolved to, before connecting, and to the peer of every connection that is about to be
//! reused. So it does not matter what a name resolved to earlier (DNS rebinding), nor who
//! opened a pooled connection.

use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Where an address is, ordered from the most private to the most public.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AddressSpace {
    /// This machine: 127.0.0.0/8, 0.0.0.0/8, `::1`, `::`.
    Loopback,
    /// The local network and everything else that is not globally reachable: RFC 1918,
    /// link-local, carrier-grade NAT, unique-local, multicast, reserved and test ranges.
    Local,
    /// The public internet.
    Public,
}

impl AddressSpace {
    /// Classifies an address. IPv6 addresses that embed an IPv4 one (mapped, compatible,
    /// NAT64, 6to4) are judged by the embedded address.
    pub fn of(ip: IpAddr) -> AddressSpace {
        match ip {
            IpAddr::V4(a) => of_v4(a),
            IpAddr::V6(a) => of_v6(a),
        }
    }
}

fn of_v4(a: Ipv4Addr) -> AddressSpace {
    let local = match a.octets() {
        [0 | 127, ..] => return AddressSpace::Loopback,
        [10, ..] | [192, 168, ..] | [169, 254, ..] => true,
        [172, b, ..] => (16..32).contains(&b),
        [100, b, ..] => (64..128).contains(&b),
        [198, 18 | 19, ..] => true,
        [192, 0, 0 | 2, _] | [198, 51, 100, _] | [203, 0, 113, _] => true,
        [224..=255, ..] => true,
        _ => false,
    };
    if local {
        AddressSpace::Local
    } else {
        AddressSpace::Public
    }
}

fn of_v6(a: Ipv6Addr) -> AddressSpace {
    let s = a.segments();
    let v4 = |hi: u16, lo: u16| {
        let ([a, b], [c, d]) = (hi.to_be_bytes(), lo.to_be_bytes());
        of_v4(Ipv4Addr::new(a, b, c, d))
    };
    match s {
        [0, 0, 0, 0, 0, 0, 0, 0 | 1] => AddressSpace::Loopback,
        [0, 0, 0, 0, 0, 0 | 0xffff, hi, lo] => v4(hi, lo),
        // IPv4-translated (RFC 2765) and NAT64.
        [0, 0, 0, 0, 0xffff, 0, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => v4(hi, lo),
        [0x2002, hi, lo, ..] => v4(hi, lo),
        // Only 2000::/3 is global unicast; Teredo and documentation ranges are not wanted.
        [0x2001, 0 | 0xdb8, ..] => AddressSpace::Local,
        [first, ..] if first & 0xe000 == 0x2000 => AddressSpace::Public,
        _ => AddressSpace::Local,
    }
}

/// Which addresses a request may contact.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AddressPolicy {
    /// All. For what the user asked for, such as a typed address.
    #[default]
    Any,
    /// Only addresses at least as public as this. A page passes the space it was itself
    /// loaded from: public pages reach public addresses only, local ones everything but
    /// (from another machine) this machine.
    AtLeast(AddressSpace),
}

impl AddressPolicy {
    /// Whether an address in `space` may be contacted.
    pub fn allows(self, space: AddressSpace) -> bool {
        match self {
            AddressPolicy::Any => true,
            AddressPolicy::AtLeast(least) => space >= least,
        }
    }
}

/// Classification with the overrides of [`crate::ClientConfig::test_address_spaces`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Spaces(pub(crate) Vec<(SocketAddr, AddressSpace)>);

impl Spaces {
    pub(crate) fn of(&self, addr: SocketAddr) -> AddressSpace {
        let known = self.0.iter().find(|(a, _)| *a == addr);
        known.map_or_else(|| AddressSpace::of(addr.ip()), |k| k.1)
    }
}

/// What the connection layer under `ureq` knows about the request it works for. `ureq` has no
/// way to hand request data to a resolver or connector, but it calls them, and probes pooled
/// connections, on the thread of the request.
struct Active {
    policy: AddressPolicy,
    spaces: Spaces,
    peer: Option<SocketAddr>,
    blocked: bool,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

/// Applies a policy to the connection work this thread does until it is dropped.
pub(crate) struct PolicyGuard(());

impl PolicyGuard {
    pub(crate) fn new(policy: AddressPolicy, spaces: &Spaces) -> PolicyGuard {
        let active = Active { policy, spaces: spaces.clone(), peer: None, blocked: false };
        ACTIVE.with(|a| *a.borrow_mut() = Some(active));
        PolicyGuard(())
    }

    /// The other end of the connection used last.
    pub(crate) fn peer(&self) -> Option<SocketAddr> {
        ACTIVE.with(|a| a.borrow().as_ref().and_then(|a| a.peer))
    }

    /// Whether an address was refused.
    pub(crate) fn blocked(&self) -> bool {
        ACTIVE.with(|a| a.borrow().as_ref().is_some_and(|a| a.blocked))
    }
}

impl Drop for PolicyGuard {
    fn drop(&mut self) {
        ACTIVE.with(|a| *a.borrow_mut() = None);
    }
}

/// Whether the current request, if there is one, may contact `addr`.
pub(crate) fn permitted(addr: SocketAddr) -> bool {
    ACTIVE.with(|a| match a.borrow_mut().as_mut() {
        Some(a) => {
            let ok = a.policy.allows(a.spaces.of(addr));
            a.blocked |= !ok;
            ok
        }
        None => true,
    })
}

/// Notes the connection the current request is going to use. Returns whether it may.
pub(crate) fn use_peer(addr: Option<SocketAddr>) -> bool {
    let Some(addr) = addr else {
        // Unknown peer: fine only if nobody asked.
        return ACTIVE.with(|a| a.borrow().as_ref().is_none_or(|a| a.policy == AddressPolicy::Any));
    };
    let ok = permitted(addr);
    if ok {
        ACTIVE.with(|a| {
            if let Some(a) = a.borrow_mut().as_mut() {
                a.peer = Some(addr);
            }
        });
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        use AddressSpace::*;
        let cases = [
            (Loopback, "127.0.0.1 127.9.9.9 0.0.0.0 0.1.2.3 ::1 :: ::ffff:127.0.0.1 64:ff9b::7f00:1 2002:7f00:1::"),
            (
                Local,
                "10.0.0.1 172.16.0.1 172.31.255.255 192.168.1.1 169.254.169.254 100.64.0.1 100.127.255.255 \
                 198.18.0.1 192.0.2.1 224.0.0.1 255.255.255.255 fe80::1 fc00::1 fd12::1 ff02::1 fec0::1 \
                 ::ffff:192.168.0.1 ::10.0.0.1 64:ff9b::a00:1 2002:c0a8:1::1 2001:db8::1 2001::1 64:ff9b:1::1 1::1",
            ),
            (
                Public,
                "1.1.1.1 172.15.0.1 172.32.0.1 100.63.0.1 100.128.0.1 192.169.0.1 198.20.0.1 223.255.255.1 \
                 2606:4700::1111 2a00::1 ::ffff:8.8.8.8 64:ff9b::808:808",
            ),
        ];
        for (space, addrs) in cases {
            for a in addrs.split_whitespace() {
                assert_eq!(AddressSpace::of(a.parse().unwrap()), space, "{a}");
            }
        }
    }

    #[test]
    fn policies() {
        use AddressSpace::*;
        for s in [Loopback, Local, Public] {
            assert!(AddressPolicy::Any.allows(s));
            assert!(AddressPolicy::AtLeast(Loopback).allows(s));
            assert_eq!(AddressPolicy::AtLeast(Local).allows(s), s != Loopback);
            assert_eq!(AddressPolicy::AtLeast(Public).allows(s), s == Public);
        }
    }

    #[test]
    fn the_guard_ends_with_its_scope() {
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
        {
            let g = PolicyGuard::new(AddressPolicy::AtLeast(AddressSpace::Public), &Spaces::default());
            assert!(!permitted(addr) && !use_peer(Some(addr)) && !use_peer(None));
            assert!(g.blocked() && g.peer().is_none());
        }
        assert!(permitted(addr) && use_peer(None));
    }
}
