//! Whether this machine is in a network, and word of it when that changes.

/// Calls a function each time the network of this machine has changed, until it is dropped: a
/// cable, a wireless network, addresses, names of hosts. No thread waits for that. The function
/// runs on a thread of the system, and should only pass the news on; one change can call it
/// several times. Only on macOS.
pub struct NetworkWatch {
    _token: imp::Token,
}

impl NetworkWatch {
    /// `None` if the system does not tell.
    pub fn new(changed: impl Fn() + Send + Sync + 'static) -> Option<NetworkWatch> {
        imp::watch(changed).map(|_token| NetworkWatch { _token })
    }
}

impl std::fmt::Debug for NetworkWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetworkWatch")
    }
}

/// Whether this machine has an address in some network. That says nothing of whether the
/// network leads anywhere. True if it cannot be found out.
pub fn has_network() -> bool {
    #[cfg(unix)]
    {
        let mut all: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `all` is a place for the list, which is freed below.
        if unsafe { libc::getifaddrs(&mut all) } != 0 {
            return true;
        }
        let (mut at, mut found) = (all, false);
        while !at.is_null() && !found {
            // SAFETY: an entry of the list, which is there until it is freed.
            let one = unsafe { &*at };
            // SAFETY: the name is a C string and the address null or one of its family, both of
            // this entry.
            found = unsafe { leads_out(one) };
            at = one.ifa_next;
        }
        // SAFETY: the list from above, and nothing of it is used any more.
        unsafe { libc::freeifaddrs(all) };
        found
    }
    #[cfg(not(unix))]
    true
}

/// # Safety
/// The entry has to be one of `getifaddrs` whose list is not freed yet.
#[cfg(unix)]
unsafe fn leads_out(one: &libc::ifaddrs) -> bool {
    let (up, own) = (libc::IFF_UP | libc::IFF_RUNNING, libc::IFF_LOOPBACK);
    let flags = one.ifa_flags as libc::c_int;
    if flags & up != up || flags & own != 0 || one.ifa_addr.is_null() || one.ifa_name.is_null() {
        return false;
    }
    // SAFETY: see above.
    let name = unsafe { std::ffi::CStr::from_ptr(one.ifa_name) };
    // A tunnel keeps its address when what it goes through is gone.
    if name.to_bytes().starts_with(b"utun") {
        return false;
    }
    // SAFETY: the address is as long as its family says; it need not be aligned.
    unsafe {
        match i32::from((*one.ifa_addr).sa_family) {
            libc::AF_INET => {
                let to = one.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned();
                let ip = std::net::Ipv4Addr::from(u32::from_be(to.sin_addr.s_addr));
                !ip.is_link_local() && !ip.is_unspecified()
            }
            libc::AF_INET6 => {
                let to = one.ifa_addr.cast::<libc::sockaddr_in6>().read_unaligned();
                let ip = std::net::Ipv6Addr::from(to.sin6_addr.s6_addr);
                !ip.is_unicast_link_local() && !ip.is_unspecified()
            }
            _ => false,
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_int, c_void};

    use block2::{Block, RcBlock};

    // <notify.h> and <dispatch/dispatch.h>, parts of libSystem.
    extern "C" {
        fn notify_register_dispatch(name: *const c_char, token: *mut c_int, queue: *mut c_void, handler: *const c_void) -> u32;
        fn notify_cancel(token: c_int) -> u32;
        fn dispatch_get_global_queue(class: isize, flags: usize) -> *mut c_void;
    }

    /// `QOS_CLASS_UTILITY`
    const UTILITY: isize = 0x11;

    pub struct Token(c_int);

    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: the token comes from the call below and is given back once.
            unsafe { notify_cancel(self.0) };
        }
    }

    pub fn watch(changed: impl Fn() + Send + Sync + 'static) -> Option<Token> {
        let block = RcBlock::new(move |_token: c_int| changed());
        let block: &Block<dyn Fn(c_int)> = &block;
        let mut token = 0;
        // SAFETY: the name is a C string (`kNotifySCNetworkChange`), `token` a place for a
        // number, and a global queue lives forever. The block takes what the system gives it,
        // and is copied; all that it has can go to other threads.
        let failed = unsafe {
            let queue = dispatch_get_global_queue(UTILITY, 0);
            let name = c"com.apple.system.config.network_change".as_ptr();
            notify_register_dispatch(name, &mut token, queue, std::ptr::from_ref(block).cast())
        };
        (failed == 0).then_some(Token(token))
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub struct Token;

    pub fn watch(_changed: impl Fn() + Send + Sync + 'static) -> Option<Token> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_come_and_go() {
        for _ in 0..20 {
            assert_eq!(NetworkWatch::new(|| ()).is_some(), cfg!(target_os = "macos"));
        }
        // Whatever it is on this machine, asking does no harm.
        let _ = has_network();
    }
}
