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

/// Browser identity selected at startup. Only these presets can become request headers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UserAgent {
    /// The native identity on this system.
    #[default]
    Leanium,
    /// Safari on macOS.
    Safari,
    /// Chrome on macOS.
    Chrome,
}

impl UserAgent {
    /// Parse a settings value or a form submission.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "leanium" => Some(Self::Leanium),
            "safari" => Some(Self::Safari),
            "chrome" => Some(Self::Chrome),
            _ => None,
        }
    }

    /// The value in the profile and settings form.
    pub fn key(self) -> &'static str {
        match self {
            Self::Leanium => "leanium",
            Self::Safari => "safari",
            Self::Chrome => "chrome",
        }
    }

    /// The same string for requests and scripts.
    pub fn header(self) -> String {
        match self {
            Self::Leanium => user_agent(),
            Self::Safari => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Safari/605.1.15".into(),
            Self::Chrome => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/161.0.0.0 Safari/537.36".into(),
        }
    }
}
