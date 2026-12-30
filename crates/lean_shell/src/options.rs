//! Load options and the shared limit accounting.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lean_net::CacheMode;

use crate::security::Initiator;
use crate::warm::Early;
use crate::dialogs::Dialogs;
use crate::web_storage::TabStorage;

/// The size of the window a page is laid out for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Width in CSS px.
    pub width: f32,
    /// Height in CSS px.
    pub height: f32,
    /// Device pixels per CSS px.
    pub device_pixel_ratio: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Viewport {
            width: 1280.0,
            height: 720.0,
            device_pixel_ratio: 1.0,
        }
    }
}

/// A synchronous, document-bound route to the browser. No route in frames.
#[derive(Clone, Default)]
pub struct WindowPort(pub Option<std::sync::Arc<dyn Fn(lean_ipc::favor::Contact, Option<crate::session::Navigation>) -> String + Send + Sync>>);

impl std::fmt::Debug for WindowPort {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("WindowPort")
    }
}

/// How a page is loaded, and its limits.
#[derive(Clone, Debug)]
pub struct LoadOptions {
    /// The viewport media queries and `srcset` are evaluated for. Sheets
    /// whose `media` does not match are not fetched, so styling for a very
    /// different viewport later needs a new load.
    pub viewport: Viewport,
    /// Fetch images (`<img>`, `<picture>`, CSS `background-image`).
    pub load_images: bool,
    /// Most sub-resources (sheets and images together) requested per page.
    pub max_resources: usize,
    /// Size limit of the document itself.
    pub max_document_bytes: usize,
    /// Size limit of one style sheet.
    pub max_stylesheet_bytes: usize,
    /// Size limit of one image.
    pub max_image_bytes: usize,
    /// Total body bytes of all sub-resources.
    pub total_byte_budget: usize,
    /// Timeout of one request, including redirects and the body.
    pub request_timeout: Duration,
    /// Time allowed for the whole load; later requests are not started.
    pub overall_deadline: Duration,
    /// Parallel fetches.
    pub workers: usize,
    /// How far below the viewport `loading=lazy` images are still loaded, in
    /// viewport heights.
    pub lazy_margin: f32,
    /// Fetch the fonts of `@font-face` rules that the page uses.
    pub load_fonts: bool,
    /// Size limit of one font file.
    pub max_font_bytes: usize,
    /// How long a page without its fonts waits for them before it is drawn
    /// with others.
    pub font_deadline: Duration,
    /// Bytes of decoded pixels the image store keeps at once.
    pub image_decoded_budget: usize,
    /// Scripts.
    pub scripts: ScriptOptions,
    /// The page that leads here, for a followed link; `None` if the user
    /// typed the address. Decides about `SameSite` cookies, the referrer and
    /// whether local files may be opened.
    pub initiator: Option<Initiator>,
    /// How the document, and what it loads until its `load` event, use the
    /// cache. `Reload` is for a hard reload, `NoCache` for one that asks the
    /// server whether the document is still the same, and `ForceCache` for
    /// going back and forward: what is kept is good enough. `OnlyIfCached` does
    /// that too, but fails if the document is not there, as for the answer to
    /// a form, which must not be sent again without asking.
    pub cache_mode: CacheMode,
    /// The `sessionStorage` of the tab the page is in.
    pub tab: TabStorage,
    /// Top-level browser window messages, if available.
    pub windows: WindowPort,
    /// Who answers `alert`, `confirm` and `prompt`. Nobody by default: scripts
    /// then go on at once.
    pub dialogs: Dialogs,
    /// The number that the browser knows the page by, for those who look at requests; zero if it
    /// has none.
    pub page: u64,
}

impl LoadOptions {
    /// The same for the parts of the document.
    pub(crate) fn cache_mode_of_parts(&self) -> CacheMode {
        cache_mode_of_parts(self.cache_mode)
    }
}

/// How the parts of a document that is loaded like this use the cache.
pub(crate) fn cache_mode_of_parts(document: CacheMode) -> CacheMode {
    match document {
        CacheMode::NoCache => CacheMode::Default,
        CacheMode::OnlyIfCached => CacheMode::ForceCache,
        mode => mode,
    }
}

/// Whether and how scripts run.
#[derive(Clone, Debug)]
pub struct ScriptOptions {
    /// Run scripts at all. Without, `<noscript>` content is shown.
    pub enabled: bool,
    /// Interpreter only: no machine code is generated.
    pub jitless: bool,
    /// Time for running scripts, timers and waiting for what they request.
    /// Waiting for the scripts of the page itself does not count.
    pub budget: Duration,
    /// Print the console and uncaught errors to stderr.
    pub console: bool,
    /// Size limit of one script.
    pub max_script_bytes: usize,
    /// Limit of the script heap. Smaller limits also restrict buffers.
    pub max_heap: usize,
    /// When the page is far enough to be shown.
    pub until: Until,
}

/// How long the scripts of a page that is only captured run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Until {
    /// Until the `load` event has been handled, with the tasks that were due
    /// by then and one animation frame.
    Load,
    /// Until nothing happens any more, within limits on time and frames.
    #[default]
    Settled,
    /// Until the console has shown something with this text, or the time for
    /// scripts is up. For tests that say when they are done.
    Console(String),
}

impl ScriptOptions {
    /// Keep frame and custom limits. Only enlarge the default external budget,
    /// never the V8 heap. Workers retain their individual lower caps.
    pub(crate) fn buffer_limit(&self) -> usize {
        buffer_limit(self.max_heap, lean_sys::installed_memory().unwrap_or(0))
    }
}

fn buffer_limit(heap: usize, installed: u64) -> usize {
    if heap != 512 << 20 {
        return heap;
    }
    match installed >> 30 {
        16.. => 1024 << 20,
        12.. => 768 << 20,
        _ => heap,
    }
}

#[test]
fn external_budget_scales_only_for_default_pages() {
    assert_eq!(buffer_limit(512 << 20, 8 << 30), 512 << 20);
    assert_eq!(buffer_limit(512 << 20, 12 << 30), 768 << 20);
    assert_eq!(buffer_limit(512 << 20, 64 << 30), 1024 << 20);
    assert_eq!(buffer_limit(96 << 20, 64 << 30), 96 << 20);
}

impl Default for ScriptOptions {
    fn default() -> Self {
        ScriptOptions {
            enabled: true,
            jitless: false,
            budget: Duration::from_millis(3000),
            console: false,
            // Editors come as one file of 20 MB and more.
            max_script_bytes: 64 << 20,
            max_heap: 512 << 20,
            until: Until::default(),
        }
    }
}

impl Default for LoadOptions {
    fn default() -> Self {
        LoadOptions {
            viewport: Viewport::default(),
            load_images: true,
            max_resources: 300,
            max_document_bytes: 32 << 20,
            max_stylesheet_bytes: 4 << 20,
            max_image_bytes: 16 << 20,
            total_byte_budget: 96 << 20,
            request_timeout: Duration::from_secs(15),
            overall_deadline: Duration::from_secs(30),
            workers: 8,
            lazy_margin: 3.0,
            load_fonts: true,
            max_font_bytes: 8 << 20,
            font_deadline: Duration::from_secs(3),
            image_decoded_budget: 32 << 20,
            scripts: ScriptOptions::default(),
            initiator: None,
            cache_mode: CacheMode::Default,
            tab: TabStorage::default(),
            windows: WindowPort::default(),
            dialogs: Dialogs::default(),
            page: 0,
        }
    }
}

/// Counters shared by the fetch stages and their worker threads.
pub(crate) struct Budget {
    pub deadline: Instant,
    total_bytes: u64,
    used_bytes: AtomicU64,
    max_resources: usize,
    requested: AtomicUsize,
    /// Bytes received over http(s), decoded.
    downloaded: AtomicU64,
    /// What was sent for ahead of time, until someone can use it.
    early: Mutex<Option<Early>>,
}

/// Why a request was not made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    ResourceLimit,
    ByteBudget,
    Deadline,
}

impl Refused {
    pub fn message(self) -> &'static str {
        match self {
            Refused::ResourceLimit => "skipped: resource limit reached",
            Refused::ByteBudget => "skipped: byte budget used up",
            Refused::Deadline => "skipped: load deadline passed",
        }
    }
}

/// Permission for one request.
pub(crate) struct Grant {
    pub timeout: Duration,
    pub max_bytes: usize,
}

impl Budget {
    pub fn new(opts: &LoadOptions, started: Instant) -> Budget {
        Budget {
            deadline: started + opts.overall_deadline,
            total_bytes: opts.total_byte_budget as u64,
            used_bytes: AtomicU64::new(0),
            max_resources: opts.max_resources,
            requested: AtomicUsize::new(0),
            downloaded: AtomicU64::new(0),
            early: Mutex::new(None),
        }
    }

    /// Until the deadline of the load.
    pub fn time_left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Keeps requests that were sent ahead of time for the stage that needs
    /// them.
    pub fn keep_early(&self, early: Option<Early>) {
        *self.early.lock().unwrap_or_else(|e| e.into_inner()) = early;
    }

    /// Lets somebody look at them.
    pub fn with_early<R>(&self, f: impl FnOnce(&mut Option<Early>) -> R) -> R {
        f(&mut self.early.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn take_early(&self) -> Option<Early> {
        self.early.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// For what the document itself contains: takes no request slot.
    pub fn grant_local(&self, per_request: Duration, per_resource_bytes: usize) -> Result<Grant, Refused> {
        self.check(per_request, per_resource_bytes)
    }

    /// Reserves a request slot. The timeout is clamped to the deadline and the
    /// size to what is left of the byte budget.
    pub fn grant(
        &self,
        per_request: Duration,
        per_resource_bytes: usize,
    ) -> Result<Grant, Refused> {
        let grant = self.check(per_request, per_resource_bytes)?;
        let n = self.requested.fetch_add(1, Ordering::Relaxed);
        if n >= self.max_resources {
            self.requested.fetch_sub(1, Ordering::Relaxed);
            return Err(Refused::ResourceLimit);
        }
        Ok(grant)
    }

    fn check(&self, per_request: Duration, per_resource_bytes: usize) -> Result<Grant, Refused> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(Refused::Deadline);
        }
        let left = self
            .total_bytes
            .saturating_sub(self.used_bytes.load(Ordering::Relaxed));
        if left == 0 {
            return Err(Refused::ByteBudget);
        }
        Ok(Grant {
            timeout: per_request.min(self.deadline - now),
            max_bytes: per_resource_bytes.min(left.min(usize::MAX as u64) as usize),
        })
    }

    /// Records a received body.
    pub fn record(&self, bytes: usize, over_network: bool) {
        self.used_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        if over_network {
            self.downloaded.fetch_add(bytes as u64, Ordering::Relaxed);
        }
    }

    /// Counts a received document body; it is not charged to the sub-resource budget.
    pub fn record_document(&self, bytes: usize, over_network: bool) {
        if over_network {
            self.downloaded.fetch_add(bytes as u64, Ordering::Relaxed);
        }
    }

    pub fn requested(&self) -> usize {
        self.requested.load(Ordering::Relaxed)
    }

    pub fn downloaded(&self) -> u64 {
        self.downloaded.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(f: impl FnOnce(&mut LoadOptions)) -> Budget {
        let mut o = LoadOptions::default();
        f(&mut o);
        Budget::new(&o, Instant::now())
    }

    #[test]
    fn names_below_localhost_are_this_machine_without_a_question() {
        let find = resolver(vec![("given.localhost".into(), [10, 0, 0, 1].into())], true);
        let of = |host: &str| find(host, 81).map(|all| all.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        for host in ["localhost", "a.localhost", "A.b.LOCALHOST"] {
            assert_eq!(of(host).unwrap(), ["127.0.0.1:81", "[::1]:81"], "{host}");
        }
        assert_eq!(of("given.localhost").unwrap(), ["10.0.0.1:81"]);
        // An address needs nobody to find it, and others are not found.
        assert_eq!((of("127.0.0.1"), of("[::1]")), (None, None));
        for host in ["example.com", "notlocalhost", "localhost.example", "10.0.0.2"] {
            assert_eq!(of(host), Some(Vec::new()), "{host}");
        }
        assert_eq!(resolver(Vec::new(), false)("a.localhost", 81), None);
    }

    #[test]
    fn defaults_are_sensible() {
        let o = LoadOptions::default();
        assert!(o.max_resources >= 100);
        assert!(o.max_image_bytes <= o.total_byte_budget);
        assert!(o.workers >= 2);
        assert!(o.request_timeout <= o.overall_deadline);
        assert_eq!(o.viewport, Viewport::default());
    }

    #[test]
    fn resource_limit() {
        let b = budget(|o| o.max_resources = 2);
        let t = Duration::from_secs(1);
        assert!(b.grant(t, 10).is_ok());
        assert!(b.grant(t, 10).is_ok());
        assert_eq!(b.grant(t, 10).err(), Some(Refused::ResourceLimit));
        assert_eq!(b.requested(), 2);
    }

    #[test]
    fn byte_budget_clamps_requests() {
        let b = budget(|o| o.total_byte_budget = 100);
        let t = Duration::from_secs(1);
        assert_eq!(b.grant(t, 1000).unwrap().max_bytes, 100);
        b.record(60, true);
        assert_eq!(b.grant(t, 1000).unwrap().max_bytes, 40);
        assert_eq!(b.grant(t, 10).unwrap().max_bytes, 10);
        b.record(40, false);
        assert_eq!(b.grant(t, 10).err(), Some(Refused::ByteBudget));
        assert_eq!(b.downloaded(), 60);
    }

    #[test]
    fn deadline_clamps_timeout() {
        let b = budget(|o| o.overall_deadline = Duration::from_millis(500));
        let g = b.grant(Duration::from_secs(60), 10).unwrap();
        assert!(g.timeout <= Duration::from_millis(500));
        let b = budget(|o| o.overall_deadline = Duration::ZERO);
        assert_eq!(
            b.grant(Duration::from_secs(1), 10).err(),
            Some(Refused::Deadline)
        );
    }
}

/// Finds the hosts that are given, and no others with `only`: this machine
/// apart.
pub fn resolver(hosts: Vec<(String, std::net::IpAddr)>, only: bool) -> lean_net::TestResolver {
    std::sync::Arc::new(move |host, port| {
        let known: Vec<_> = hosts.iter().filter(|h| h.0.eq_ignore_ascii_case(host)).map(|h| std::net::SocketAddr::new(h.1, port)).collect();
        if !known.is_empty() {
            return Some(known);
        }
        if !only {
            return None;
        }
        let host = host.trim_start_matches('[').trim_end_matches(']');
        // All names below `localhost` are this machine for the network, too.
        let name = host.to_ascii_lowercase();
        if name == "localhost" || name.ends_with(".localhost") {
            // Whatever the resolver of the system makes of them.
            let own: [std::net::IpAddr; 2] = [std::net::Ipv4Addr::LOCALHOST.into(), std::net::Ipv6Addr::LOCALHOST.into()];
            return Some(own.map(|ip| std::net::SocketAddr::new(ip, port)).to_vec());
        }
        let local = host.parse().is_ok_and(|ip: std::net::IpAddr| ip.is_loopback());
        (!local).then(Vec::new)
    })
}
