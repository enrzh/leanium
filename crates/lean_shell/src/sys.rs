//! Process-level memory figures, without `unsafe`.
//!
//! `getrusage` goes through the `nix` crate's safe wrapper. The current
//! resident size comes from `/proc/self/status` (Linux) or the `ps` tool
//! (macOS and other Unix).

/// Peak resident set size of this process in bytes, if the OS reports it.
pub fn peak_rss_bytes() -> Option<u64> {
    use nix::sys::resource::{getrusage, UsageWho};
    let usage = getrusage(UsageWho::RUSAGE_SELF).ok()?;
    let max = u64::try_from(usage.max_rss()).ok()?;
    // `ru_maxrss` is in bytes on macOS and in kilobytes elsewhere.
    Some(if cfg!(target_vendor = "apple") { max } else { max * 1024 })
}

/// Current resident set size of this process in bytes, if it can be read.
pub fn current_rss_bytes() -> Option<u64> {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        let kb = status
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?;
        return Some(kb * 1024);
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    let kb = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>().ok()?;
    Some(kb * 1024)
}

/// Asks the allocator to hand freed pages back to the OS.
///
/// TODO(coordinator): this is a no-op. The calls that do it
/// (`malloc_zone_pressure_relief(NULL, 0)` on macOS, `malloc_trim(0)` on
/// glibc) are `unsafe` FFI, and ARCHITECTURE.md allows `unsafe` only in
/// `lean_js` and documented arena internals. Add a tiny audited `lean_sys`
/// crate (or extend an allowed one) and call it here; the `--stats` report
/// has a `released_to_os` flag that follows the return value.
pub fn release_free_memory() -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn rss_is_plausible() {
        let peak = super::peak_rss_bytes().expect("getrusage");
        assert!(peak > 1 << 20, "peak {peak}");
        if let Some(now) = super::current_rss_bytes() {
            assert!(now > 1 << 20);
        }
    }
}
