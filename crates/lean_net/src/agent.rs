//! `User-Agent`: what servers and pages hear about the browser.

/// The system. Pages look for these words to offer the right download and the right keys. On a Mac
/// neither a version nor a processor is named: what other browsers write there has long been
/// untrue, and sites that check browsers by it take Leanium for an old one of those.
const SYSTEM: &str = if cfg!(target_os = "macos") {
    "Macintosh"
} else if cfg!(target_os = "windows") {
    "Windows NT 10.0; Win64; x64"
} else {
    "X11; Linux x86_64"
};

/// The value of the header, and of `navigator.userAgent`. `navigator.platform` follows from it.
///
/// It names Leanium and no other browser. It has not the form "compatible; name; +address",
/// which is that of crawlers: some sites refuse those.
pub fn user_agent() -> String {
    format!("Mozilla/5.0 ({SYSTEM}) Leanium/{}", env!("CARGO_PKG_VERSION"))
}
