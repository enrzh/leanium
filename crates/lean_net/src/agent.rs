//! `User-Agent`: what servers and pages hear about the browser.

/// The system, as pages expect it. These are the fixed values that all Chrome browsers give on
/// it: they say neither its version nor the processor, so they are the same on every machine.
const SYSTEM: &str = if cfg!(target_os = "macos") {
    "Macintosh; Intel Mac OS X 10_15_7"
} else if cfg!(target_os = "windows") {
    "Windows NT 10.0; Win64; x64"
} else {
    "X11; Linux x86_64"
};

/// The value of the header, and of `navigator.userAgent`. `navigator.platform` follows from it.
pub fn user_agent() -> String {
    format!("Mozilla/5.0 ({SYSTEM}; compatible; Leanium/{}; +https://leanium.invalid)", env!("CARGO_PKG_VERSION"))
}
