//! Memory pressure as the OS and the process footprint report it.
//!
//! [`OsPressure`] is a poll-based source: each [`poll`](OsPressure::poll) is
//! one cheap read, cached for [`OsPressureConfig::min_interval`], so a
//! controller that ticks every few milliseconds costs almost nothing. It
//! combines two signals and returns the higher level:
//!
//! 1. The system's own signal.
//!    - macOS: `kern.memorystatus_vm_pressure_level` (sysctl), the value the
//!      `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` source delivers: 1 normal,
//!      2 warning, 4 critical. A sysctl read needs no queue, thread or
//!      callback context, and it is one small unsafe call. A caller that does
//!      not want to poll uses [`PressureWatch`](crate::PressureWatch).
//!    - Linux: PSI (`/proc/pressure/memory`, `avg10` of `some` and `full`), or
//!      `MemAvailable / MemTotal` from `/proc/meminfo` where PSI is missing.
//! 2. The process footprint against two thresholds, with 10% hysteresis. This
//!    catches a tab that grows while the machine is still comfortable.
//!
//! The type does not depend on `lean_mem`; `lean_mem` (feature `os-pressure`)
//! implements its `PressureSource` trait for it, so the OS-facing code and its
//! `unsafe` stay here.

use std::time::{Duration, Instant};

/// How short memory is. Mirrors `lean_mem::MemoryPressure`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PressureLevel {
    /// Enough memory.
    #[default]
    None,
    /// Trim caches, compress cold data.
    Moderate,
    /// Free everything that can be rebuilt; freeze background tabs.
    Critical,
}

/// Settings of an [`OsPressure`].
#[derive(Clone, Copy, Debug)]
pub struct OsPressureConfig {
    /// Footprint at which the level is at least `Moderate`; `None` to ignore
    /// the footprint.
    pub moderate_footprint: Option<u64>,
    /// Footprint at which the level is `Critical`.
    pub critical_footprint: Option<u64>,
    /// Whether to read the system's signal.
    pub use_system_signal: bool,
    /// Linux PSI: `some avg10` (percent of time some task stalled) for
    /// `Moderate`.
    pub psi_some_moderate: f32,
    /// Linux PSI: `full avg10` for `Critical`.
    pub psi_full_critical: f32,
    /// Linux without PSI: free share of memory (`MemAvailable`) below which
    /// the level is `Moderate`, and below half of which it is `Critical`.
    pub available_moderate: f32,
    /// Shortest time between two reads of the OS. Polls in between return the
    /// last level (the footprint is read every time on macOS: it is one
    /// system call).
    pub min_interval: Duration,
}

impl Default for OsPressureConfig {
    /// No footprint limits, the system signal on, PSI thresholds of 10% and
    /// 5%, 15% available memory, and a read at most every 100 ms.
    fn default() -> Self {
        OsPressureConfig {
            moderate_footprint: None,
            critical_footprint: None,
            use_system_signal: true,
            psi_some_moderate: 10.0,
            psi_full_critical: 5.0,
            available_moderate: 0.15,
            min_interval: Duration::from_millis(100),
        }
    }
}

/// Pressure from the OS and the footprint. See the [module](self) docs.
pub struct OsPressure {
    config: OsPressureConfig,
    system: PressureLevel,
    read_at: Option<Instant>,
    footprint_level: PressureLevel,
}

impl OsPressure {
    /// A source with the given settings.
    pub fn new(config: OsPressureConfig) -> Self {
        OsPressure {
            config,
            system: PressureLevel::None,
            read_at: None,
            footprint_level: PressureLevel::None,
        }
    }

    /// The level now: the higher of the system's signal and the footprint's.
    pub fn poll(&mut self) -> PressureLevel {
        self.poll_with(0)
    }

    /// The same where other processes work for this one: `others` is what they hold, and
    /// counts as if this one held it.
    pub fn poll_with(&mut self, others: u64) -> PressureLevel {
        let due = self
            .read_at
            .is_none_or(|t| t.elapsed() >= self.config.min_interval);
        if due {
            self.read_at = Some(Instant::now());
            if self.config.use_system_signal {
                self.system = system_level(&self.config);
            }
        }
        if let (None, None) = (self.config.moderate_footprint, self.config.critical_footprint) {
            return self.system;
        }
        let m = crate::memory();
        let bytes = m.footprint_bytes.unwrap_or(m.resident_bytes).saturating_add(others);
        self.footprint_level = footprint_level(&self.config, bytes, self.footprint_level);
        self.system.max(self.footprint_level)
    }

    /// The system's signal alone, read now, for diagnostics. `None` where the
    /// platform has none.
    pub fn system_level_now(&self) -> Option<PressureLevel> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            Some(system_level(&self.config))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            None
        }
    }
}

/// Footprint thresholds with 10% hysteresis: a level is left only once the
/// footprint is 10% below the threshold that started it.
fn footprint_level(c: &OsPressureConfig, bytes: u64, current: PressureLevel) -> PressureLevel {
    let reached = |threshold: Option<u64>, level: PressureLevel| {
        threshold.is_some_and(|t| {
            let t = if current >= level { t - t / 10 } else { t };
            bytes >= t
        })
    };
    if reached(c.critical_footprint, PressureLevel::Critical) {
        PressureLevel::Critical
    } else if reached(c.moderate_footprint, PressureLevel::Moderate)
        || reached(c.critical_footprint, PressureLevel::Moderate)
    {
        // A critical threshold without a moderate one also starts Moderate.
        PressureLevel::Moderate
    } else {
        PressureLevel::None
    }
}

#[cfg(target_os = "macos")]
fn system_level(_: &OsPressureConfig) -> PressureLevel {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: the name is a NUL-terminated string; `value` is a writable
    // `c_int` and `len` holds its exact size, which is what this sysctl
    // returns (a 32-bit integer). No new value is passed (null, 0). On a
    // non-zero return `value` is ignored.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut value as *mut libc::c_int).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return PressureLevel::None;
    }
    // DISPATCH_MEMORYPRESSURE_NORMAL 1, WARN 2, CRITICAL 4.
    match value {
        4.. => PressureLevel::Critical,
        2..=3 => PressureLevel::Moderate,
        _ => PressureLevel::None,
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn system_level(c: &OsPressureConfig) -> PressureLevel {
    if let Ok(text) = std::fs::read_to_string("/proc/pressure/memory") {
        if let Some(psi) = parse_psi(&text) {
            return psi_level(c, psi);
        }
    }
    match std::fs::read_to_string("/proc/meminfo").ok().as_deref().and_then(parse_meminfo) {
        Some(share) => available_level(c, share),
        None => PressureLevel::None,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_level(_: &OsPressureConfig) -> PressureLevel {
    PressureLevel::None
}

/// The `avg10` figures of `/proc/pressure/memory`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)] // used on Linux and in tests
pub(crate) struct Psi {
    pub some_avg10: f32,
    pub full_avg10: f32,
}

/// Parses `some avg10=0.00 avg60=... total=...` and the `full` line.
#[allow(dead_code)]
pub(crate) fn parse_psi(text: &str) -> Option<Psi> {
    let avg10 = |kind: &str| -> Option<f32> {
        let line = text.lines().find(|l| l.starts_with(kind))?;
        line.split_ascii_whitespace()
            .find_map(|w| w.strip_prefix("avg10="))?
            .parse()
            .ok()
    };
    Some(Psi {
        some_avg10: avg10("some")?,
        full_avg10: avg10("full").unwrap_or(0.0),
    })
}

#[allow(dead_code)]
pub(crate) fn psi_level(c: &OsPressureConfig, psi: Psi) -> PressureLevel {
    if psi.full_avg10 >= c.psi_full_critical || psi.some_avg10 >= 4.0 * c.psi_some_moderate {
        PressureLevel::Critical
    } else if psi.some_avg10 >= c.psi_some_moderate {
        PressureLevel::Moderate
    } else {
        PressureLevel::None
    }
}

/// `MemAvailable / MemTotal` from `/proc/meminfo` text.
#[allow(dead_code)]
pub(crate) fn parse_meminfo(text: &str) -> Option<f32> {
    let kb = |key: &str| -> Option<f64> {
        text.lines()
            .find_map(|l| l.strip_prefix(key))?
            .trim_start_matches(':')
            .split_ascii_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let (total, available) = (kb("MemTotal")?, kb("MemAvailable")?);
    (total > 0.0).then(|| (available / total) as f32)
}

#[allow(dead_code)]
pub(crate) fn available_level(c: &OsPressureConfig, share: f32) -> PressureLevel {
    if share < c.available_moderate / 2.0 {
        PressureLevel::Critical
    } else if share < c.available_moderate {
        PressureLevel::Moderate
    } else {
        PressureLevel::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PSI: &str = "some avg10=12.50 avg60=3.00 avg300=1.00 total=123456\n\
                       full avg10=0.40 avg60=0.10 avg300=0.00 total=2345\n";

    #[test]
    fn psi_is_parsed_and_classified() {
        let psi = parse_psi(PSI).unwrap();
        assert_eq!(psi, Psi { some_avg10: 12.5, full_avg10: 0.4 });
        let c = OsPressureConfig::default();
        assert_eq!(psi_level(&c, psi), PressureLevel::Moderate);
        let bad = Psi { full_avg10: 6.0, ..psi };
        assert_eq!(psi_level(&c, bad), PressureLevel::Critical);
        let calm = Psi { some_avg10: 0.5, full_avg10: 0.0 };
        assert_eq!(psi_level(&c, calm), PressureLevel::None);
        assert!(parse_psi("garbage").is_none());
        // Kernels without a `full` line for memory still work.
        assert_eq!(parse_psi("some avg10=1.00 avg60=0 avg300=0 total=1").unwrap().full_avg10, 0.0);
    }

    #[test]
    fn meminfo_is_parsed_and_classified() {
        let text = "MemTotal:       16000000 kB\nMemFree: 100 kB\nMemAvailable:    1200000 kB\n";
        let share = parse_meminfo(text).unwrap();
        assert!((share - 0.075).abs() < 1e-4);
        let c = OsPressureConfig::default();
        assert_eq!(available_level(&c, share), PressureLevel::Moderate);
        assert_eq!(available_level(&c, 0.05), PressureLevel::Critical);
        assert_eq!(available_level(&c, 0.4), PressureLevel::None);
        assert!(parse_meminfo("MemTotal: 1 kB\n").is_none());
    }

    #[test]
    fn footprint_levels_have_hysteresis() {
        let c = OsPressureConfig {
            moderate_footprint: Some(1000),
            critical_footprint: Some(2000),
            ..Default::default()
        };
        use PressureLevel::*;
        assert_eq!(footprint_level(&c, 999, None), None);
        assert_eq!(footprint_level(&c, 1000, None), Moderate);
        assert_eq!(footprint_level(&c, 2000, Moderate), Critical);
        // Still critical until 10% below the threshold.
        assert_eq!(footprint_level(&c, 1850, Critical), Critical);
        assert_eq!(footprint_level(&c, 1799, Critical), Moderate);
        assert_eq!(footprint_level(&c, 950, Moderate), Moderate);
        assert_eq!(footprint_level(&c, 899, Moderate), None);
    }

    #[test]
    fn footprint_alone_drives_the_level() {
        let mut p = OsPressure::new(OsPressureConfig {
            use_system_signal: false,
            moderate_footprint: Some(1),
            critical_footprint: Some(u64::MAX / 2),
            ..Default::default()
        });
        // The test process is far above 1 byte and far below the other limit.
        assert_eq!(p.poll(), PressureLevel::Moderate);
        let mut p = OsPressure::new(OsPressureConfig {
            use_system_signal: false,
            critical_footprint: Some(1),
            ..Default::default()
        });
        assert_eq!(p.poll(), PressureLevel::Critical);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn system_signal_is_readable() {
        let mut p = OsPressure::new(OsPressureConfig::default());
        let now = p.system_level_now();
        assert!(now.is_some());
        // Cheap: 1000 polls inside the cache interval cost one read.
        let t = Instant::now();
        for _ in 0..1000 {
            p.poll();
        }
        assert!(t.elapsed() < Duration::from_millis(50), "{:?}", t.elapsed());
    }
}
