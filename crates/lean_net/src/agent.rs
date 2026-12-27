//! `User-Agent`: what servers and pages hear about the browser.

/// The system. Pages look for these words to offer the right download and the right keys. On a Mac
/// they are the ones that every browser writes, whatever the version and the processor.
const SYSTEM: &str = if cfg!(target_os = "macos") {
    "Macintosh; Intel Mac OS X 10_15_7"
} else if cfg!(target_os = "windows") {
    "Windows NT 10.0; Win64; x64"
} else {
    "X11; Linux x86_64"
};

/// The value of the header, and of `navigator.userAgent`. `navigator.platform` follows from it.
///
/// It names Leanium and neither Chrome nor Firefox. The words around the name are those that all
/// browsers have in common; without them Google sends the page it has for browsers of 2010, and
/// WhatsApp none. It has not the form "compatible; name; +address",
/// which is that of crawlers: some sites refuse those.
pub fn user_agent() -> String {
    format!("Mozilla/5.0 ({SYSTEM}) AppleWebKit/537.36 (KHTML, like Gecko) Leanium/{} Safari/537.36", env!("CARGO_PKG_VERSION"))
}
