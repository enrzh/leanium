//! Newer versions of Leanium: when it looks for them, what the settings say about them, and the
//! part of a start and of an end that has to do with them. The rest is in `lean_update`.
//!
//! The user is asked once whether Leanium may look, and until he says yes nothing is asked for.
//! Then a thread looks once a day, while a window is awake anyway. What is sent says which version
//! of Leanium and which system this is, as every request of the browser does, and nothing else: no
//! cookies, no referrer, no name, and the same language for everybody.
//!
//! Without a [`Source`] that is built in none of this is there: no question, no part of the
//! settings, no thread, and a start looks at nothing.

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lean_net::{AddressPolicy, AddressSpace, CacheMode, CancelHandle, Client, IdleTimeout, Profile, ProfileMode, RedirectMode, Request, RequestCookies};
use lean_style::Url;
use lean_update::look::{Found, Look, Seen, Sink};
use lean_update::place::{App, Room, State as Waiting};
use lean_update::swap::{self, Guard, How, Start};
use lean_update::{list, signature, Source, Version, SYSTEM};

use crate::page::Waker;
use crate::pages::escape;
use crate::settings::FORM;

pub use lean_update::swap::{Stay, Trial, EXCHANGED};

/// What is set, in the profile.
const NAME: &str = "updates";
const HEAD: &str = "leanium-updates-set 1";
const MAX_FILE: usize = 4096;
/// Left in the profile by a window that ends to be there again at once.
const AGAIN_NAME: &str = "again";
/// Seconds between two looks,
const FRESH: u64 = 86_400;
/// or after a failure.
const AGAIN: u64 = 3600;
/// So often somebody looks whether it is time.
const LOOK: u64 = 60;
const MAX_HOPS: usize = 5;
/// The server may be silent for so long.
const PATIENCE: Duration = Duration::from_secs(60);
/// And an answer may take so long in all. What has come of an archive by then is kept, and the
/// next look goes on from there.
const WHOLE: Duration = Duration::from_secs(2 * 3600);

#[derive(Clone, Debug, Default, PartialEq)]
enum Standing {
    #[default]
    Unknown,
    Looking,
    Known(Found),
    Failed(String),
}

#[derive(Debug, Default)]
struct State {
    is_loaded: bool,
    on: bool,
    /// The user has answered, or let the question lapse.
    asked: bool,
    /// When the newest list was made that was seen. An older one does not count.
    made: u64,
    /// When somebody looked last, and whether that led to anything. Seconds since 1970.
    tried: u64,
    failed: bool,
    standing: Standing,
    busy: bool,
    /// How often it was turned off: what was begun before that is not gone on with.
    ends: u64,
    /// To be told once.
    news: Option<Version>,
    /// The user wants the new version now.
    restart: bool,
    /// Whether the list has run out. The user is told once, until there is a good one again.
    old: Old,
}

/// What the user knows of a list that has run out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Old {
    #[default]
    No,
    New,
    Told,
}

impl State {
    fn to_bytes(&self) -> Vec<u8> {
        let on = |b: bool| if b { "on" } else { "off" };
        format!("{HEAD}\nlook {}\nasked {}\nmade {}\ntried {}\nfailed {}\n", on(self.on), on(self.asked), self.made, self.tried, on(self.failed)).into_bytes()
    }

    fn parse(bytes: &[u8]) -> State {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines();
        let mut s = State::default();
        if lines.next() != Some(HEAD) {
            return s;
        }
        for (key, value) in lines.filter_map(|l| l.split_once(' ')) {
            match key {
                "look" => s.on = value == "on",
                "asked" => s.asked = value == "on",
                "made" => s.made = value.parse().unwrap_or(0),
                "tried" => s.tried = value.parse().unwrap_or(0),
                "failed" => s.failed = value == "on",
                _ => {}
            }
        }
        s
    }

    fn is_due(&self, now: u64) -> bool {
        let wait = if self.failed { AGAIN } else { FRESH };
        // Later than now: the clock was set back.
        self.on && !self.busy && (self.tried > now || now - self.tried >= wait)
    }
}

/// One for each profile.
pub(crate) struct Updates {
    source: Source,
    state: Mutex<State>,
    next: AtomicU64,
    /// Ends the request that is under way.
    asks: Mutex<Option<CancelHandle>>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

fn running() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_default()
}

fn app() -> Option<App> {
    App::of(&std::env::current_exe().ok()?)
}

/// What waits for the next start.
fn waiting() -> Option<Version> {
    match Room::find(&app()?)?.state()? {
        Waiting::Ready(to) if to > running() => Some(to),
        _ => None,
    }
}

impl Updates {
    /// Those of a profile, if this program can have any.
    pub fn of(profile: &Profile) -> Option<Arc<Updates>> {
        let source = Source::built_in()?;
        let updates = profile.companion(|| Updates::new(source));
        updates.load(profile);
        Some(updates)
    }

    fn new(source: Source) -> Updates {
        Updates { source, state: Mutex::default(), next: AtomicU64::new(0), asks: Mutex::default() }
    }

    fn load(&self, profile: &Profile) {
        let mut state = self.lock();
        if !state.is_loaded {
            *state = profile.read_own(NAME, MAX_FILE).map(|b| State::parse(&b)).unwrap_or_default();
            state.is_loaded = true;
            if let Some(to) = state.on.then(waiting).flatten() {
                state.standing = Standing::Known(Found::Ready(to));
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep(&self, profile: &Profile, state: &State) -> bool {
        let kept = profile.write_own(NAME, &state.to_bytes()).is_ok();
        self.next.store(0, Ordering::Relaxed);
        kept
    }

    /// Whether the user has yet to be asked. Nobody is whose answer would not be kept.
    pub fn wants_answer(&self, profile: &Profile) -> bool {
        !self.lock().asked && profile.mode() == ProfileMode::ReadWrite
    }

    /// The user has said whether Leanium may look, here or in the settings.
    pub fn switch(self: &Arc<Self>, profile: &Profile, on: bool) -> bool {
        let mut state = self.lock();
        let was = std::mem::replace(&mut state.on, on);
        state.asked = true;
        if on && !was {
            state.tried = 0;
        }
        if was && !on {
            state.ends += 1;
            (state.standing, state.news) = (Standing::Unknown, None);
            if let Some(asks) = self.asks.lock().unwrap_or_else(PoisonError::into_inner).take() {
                asks.cancel();
            }
            // What was fetched is not wanted either. It is much to delete, and may be in use for a moment.
            let _ = std::thread::Builder::new().name("updates".into()).spawn(|| {
                if let Some(room) = app().and_then(|a| Room::find(&a)) {
                    room.give_up();
                }
            });
        }
        self.keep(profile, &state)
    }

    /// Takes a part of a form of the settings. False if it is about something else.
    pub fn change(self: &Arc<Self>, profile: &Profile, key: &str, value: &str) -> bool {
        match (key, value) {
            ("updates", "on" | "off") => { self.switch(profile, value == "on"); }
            ("update-look", "now") => {
                self.lock().tried = 0;
                self.next.store(0, Ordering::Relaxed);
            }
            ("update-restart", "now") => {
                let mut state = self.lock();
                state.restart = matches!(state.standing, Standing::Known(Found::Ready(_)));
            }
            _ => return false,
        }
        true
    }

    /// Whether the user wants the new version now. Says so once.
    pub fn takes_restart(&self) -> bool {
        std::mem::take(&mut self.lock().restart)
    }

    /// A version that has got ready since this was last asked.
    pub fn news(&self) -> Option<Version> {
        self.lock().news.take()
    }

    /// Whether the user is to hear that the list has run out. Says so once.
    pub fn has_run_out(&self) -> bool {
        let mut state = self.lock();
        let is_new = state.old == Old::New;
        if is_new {
            state.old = Old::Told;
        }
        is_new
    }

    /// Now and then: looks if it is time. All windows call this, but one thread is enough.
    pub fn tend(self: &Arc<Self>, client: &Arc<Client>, waker: &Waker) {
        if !self.is_time(now()) || client.profile().mode() != ProfileMode::ReadWrite {
            return;
        }
        let ends = {
            let mut state = self.lock();
            (state.busy, state.standing) = (true, Standing::Looking);
            state.ends
        };
        let (updates, client, waker) = (self.clone(), client.clone(), waker.clone());
        let begun = std::thread::Builder::new().name("updates".into()).spawn(move || {
            if let Some(cancel) = updates.may_ask(ends) {
                let seen = updates.look(&client, &cancel);
                updates.take(client.profile(), ends, seen);
            }
            updates.lock().busy = false;
            waker();
        });
        if begun.is_err() {
            self.lock().busy = false;
        }
    }

    fn is_time(&self, now: u64) -> bool {
        // Far beyond that the clock was set back.
        if self.next.load(Ordering::Relaxed).checked_sub(now).is_some_and(|left| left > 0 && left <= LOOK) {
            return false;
        }
        self.next.store(now + LOOK, Ordering::Relaxed);
        self.lock().is_due(now)
    }

    /// What ends the requests. `None` if the user has turned it off meanwhile.
    fn may_ask(&self, ends: u64) -> Option<CancelHandle> {
        let state = self.lock();
        let cancel = CancelHandle::new();
        let wanted = state.on && state.ends == ends;
        *self.asks.lock().unwrap_or_else(PoisonError::into_inner) = wanted.then(|| cancel.clone());
        wanted.then_some(cancel)
    }

    fn look(&self, client: &Client, cancel: &CancelHandle) -> Seen {
        let app = app();
        let look = Look {
            address: self.source.address,
            key: self.source.key,
            app: app.as_ref(),
            running: running(),
            os: Version::of_system().unwrap_or_default(),
            system: SYSTEM,
            seen: self.lock().made,
            now: now(),
            net: &|url, from, to| ask(client, cancel, url, from, to),
            check: &|path, version| signature::check(path, version, self.source.team),
        };
        look.run()
    }

    /// Notes what a look has led to.
    fn take(&self, profile: &Profile, ends: u64, seen: Seen) {
        let mut state = self.lock();
        // Whatever the user has said meanwhile, an older list does not count any more.
        state.made = state.made.max(seen.made);
        if state.on && state.ends == ends {
            (state.tried, state.failed) = (now(), seen.found.is_err());
            let before = std::mem::take(&mut state.standing);
            let is_over = seen.found.as_ref().is_err_and(|e| *e == list::Wrong::Over.to_string());
            state.old = match state.old {
                Old::No if is_over => Old::New,
                _ if seen.found.is_ok() => Old::No,
                old => old,
            };
            state.standing = seen.found.map_or_else(Standing::Failed, Standing::Known);
            if let Standing::Known(Found::Ready(to)) = state.standing {
                state.news = Some(to).filter(|_| before != state.standing);
            }
        }
        self.keep(profile, &state);
    }

    /// The part of `about:settings`.
    pub fn section(&self) -> String {
        let state = self.lock();
        let button = |key: &str, label: &str| {
            format!("<form method=get action=\"{FORM}\"><input type=hidden name={key} value=now><button>{label}</button></form>")
        };
        let mut out = format!("<h2>Updates</h2><p>This is Leanium {}.", running());
        out.push_str(&match &state.standing {
            _ if !state.on => String::new(),
            Standing::Unknown if state.tried == 0 => " It has not looked for a newer version yet.".into(),
            Standing::Unknown => String::new(),
            Standing::Looking => " It is looking for a newer version.".into(),
            Standing::Known(Found::Newest) => " There is no newer version.".into(),
            Standing::Known(Found::Ready(to)) => format!(" Leanium {to} is ready, and comes with the next start."),
            Standing::Known(Found::Blocked(to, why)) => format!(" There is Leanium {to}. {}.", escape(why)),
            Standing::Failed(why) => format!(" The last look failed: {}.", escape(why)),
        });
        out.push_str(&format!(
            "</p><p class=toggle><input type=hidden name=updates value=off>\
             <label><input type=checkbox name=updates value=on{}> Look for a newer version once a day, and fetch it</label>\
             <small>The request says which version of Leanium and which system this is, and nothing else.</small></p>",
            if state.on { " checked" } else { "" }
        ));
        if let Standing::Known(Found::Ready(_)) = state.standing {
            out.push_str("<p>The tabs come back after a restart. Private windows do not.</p>");
            out.push_str(&button("update-restart", "Restart now"));
        } else if !state.busy {
            let hidden = if state.on { "" } else { " style=\"display:none\"" };
            let look = button("update-look", if state.on { "Look now" } else { "" });
            out.push_str(&format!("<div id=check-updates{hidden}>{look}</div>"));
        }
        out
    }
}

/// Asks for an address, and goes where the server leads, over https only.
fn ask(client: &Client, cancel: &CancelHandle, url: &str, from: u64, to: &mut dyn Sink) -> Result<(), String> {
    ask_over("https", WHOLE, client, cancel, url, from, to)
}

fn ask_over(scheme: &str, whole: Duration, client: &Client, cancel: &CancelHandle, url: &str, from: u64, to: &mut dyn Sink) -> Result<(), String> {
    let mut url = Url::parse(url).map_err(|_| "The address of the update is none")?;
    let to = RefCell::new(to);
    let end = Instant::now() + whole;
    for hop in 0..=MAX_HOPS {
        if url.scheme() != scheme {
            return Err("Updates only come over https".into());
        }
        let mut r = Request::get(url.as_str());
        r.cancel = Some(cancel.clone());
        // The bytes are counted, so they have to be those of the server.
        r.headers = vec![("Accept".into(), "*/*".into()), ("Accept-Language".into(), "en".into()), ("Accept-Encoding".into(), "identity".into())];
        if from > 0 {
            r.headers.push(("Range".into(), format!("bytes={from}-")));
        }
        r.max_response_bytes = Some(usize::try_from(list::MAX_ARCHIVE).unwrap_or(usize::MAX));
        r.idle_timeout = IdleTimeout::After(PATIENCE);
        r.redirects = RedirectMode::Manual;
        r.cookies = RequestCookies::Omit;
        r.cache_mode = CacheMode::NoStore;
        r.cache_partition = Some("updates".into());
        r.disk_cache = false;
        if hop > 0 {
            r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
        }
        let (leads, why) = (RefCell::new(None), RefCell::new(None));
        let good = |done: Result<(), String>| done.map_err(|e| *why.borrow_mut() = Some(e)).is_ok();
        let result = client.fetch_streaming(
            &r,
            |head, _| match head.status {
                301 | 302 | 303 | 307 | 308 => {
                    *leads.borrow_mut() = Some(head.header("location").map(str::to_owned));
                    false
                }
                _ if head.header("content-encoding").is_some_and(|e| !e.trim().eq_ignore_ascii_case("identity")) => {
                    good(Err("The server has packed the update once more".into()))
                }
                status => good(to.borrow_mut().head(status, head.header("content-range"))),
            },
            |data| {
                let done = to.borrow_mut().data(data);
                good(done.and_then(|()| if Instant::now() < end { Ok(()) } else { Err("The server is too slow".into()) }))
            },
        );
        if let Some(location) = leads.into_inner() {
            url = location.and_then(|l| url.join(&l).ok()).ok_or("The server leads nowhere")?;
            continue;
        }
        if let Some(why) = why.into_inner() {
            return Err(why);
        }
        return result.map(drop).map_err(|e| e.to_string());
    }
    Err("The server leads around in circles".into())
}

// ----- the start and the end of the program -----

/// Every window calls this before it opens anything. It may put a new version in place, and then
/// the process goes on as that. `plain` is a window for the user, not a script or a command;
/// `args` are for the old version, should it have to come back. What it returns has to be kept
/// until the end: it says that somebody uses the app.
pub fn begin(plain: bool, args: &[OsString]) -> Result<Option<Stay>, &'static str> {
    let Some(source) = Source::built_in() else { return Ok(None) };
    let program: PathBuf = std::env::current_exe().map_err(|_| "cannot locate the running window")?;
    let mut all: Vec<OsString> = std::env::args_os().skip(1).collect();
    let before = all.len();
    all.retain(|a| a != EXCHANGED);
    let check = |path: &std::path::Path, version| signature::check(path, version, source.team);
    let guard = |app: &App| Guard::start(app, args);
    let how = How { check: &check, guard: &guard };
    let stay = match swap::begin(&program, running(), all.len() < before, plain.then_some(&how)) {
        Start::Go(stay) => Some(stay),
        Start::Leave(other) => other.become_it(&all),
        Start::Stop => None,
    };
    stay.map(Some).ok_or("cannot safely start the installed version of Leanium")
}

/// Has the window start again once this process has ended.
pub fn start_again(args: &[OsString]) {
    let done = std::env::current_exe().and_then(|program| swap::start_after_this(&program, args));
    if let Err(e) = done {
        eprintln!("leanium-window: it does not start again by itself: {e}");
    }
}

/// The program ends to be there again at once: the tabs come back, whatever is set.
pub(crate) fn come_again(profile: &Profile) {
    let _ = profile.write_own(AGAIN_NAME, b"1");
}

/// Whether that is so. True once.
pub(crate) fn has_come_again(profile: &Profile) -> bool {
    Source::built_in().is_some() && profile.read_own(AGAIN_NAME, 16).is_some() && profile.remove_own(AGAIN_NAME).is_ok()
}

/// The question whether Leanium may look, while it is in sight.
#[derive(Debug, Default)]
pub(crate) struct Question {
    /// Since when it is.
    pub since: Option<Instant>,
    /// When it lapses, which is a no. Only while it is in sight.
    pub until: Option<Instant>,
    /// The time that it had left when it went out of sight.
    pub left: Option<Duration>,
}

impl Question {
    /// It is in sight now, or not. The time that the user does not see it is none to answer in.
    pub fn show(&mut self, seen: bool, whole: Duration, now: Instant) {
        self.since = seen.then_some(now);
        if seen {
            self.until = Some(now + self.left.take().unwrap_or(whole));
        } else {
            self.left = self.until.take().map(|until| until.saturating_duration_since(now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn updates() -> Arc<Updates> {
        // Nobody is asked for anything in these tests.
        Arc::new(Updates::new(Source { address: "https://updates.invalid/", key: [0; 32], team: "ABCDE12345" }))
    }

    #[test]
    fn without_a_source_there_is_nothing() {
        // As this is built.
        if Source::built_in().is_none() {
            let profile = Profile::ephemeral();
            assert!(Updates::of(&profile).is_none());
            assert!(matches!(begin(true, &[]), Ok(None)));
            come_again(&profile);
            assert!(!has_come_again(&profile));
        }
    }

    /// The same with one, see tools/check-updater: nothing else goes into that code.
    #[test]
    fn with_a_source_all_of_it_is_there() {
        if Source::built_in().is_some() {
            let profile = Profile::ephemeral();
            let u = Updates::of(&profile).unwrap();
            assert!(u.section().contains("Look for a newer version") && !u.is_time(1_000_000));
            // A private window would not keep the answer, so nobody is asked there.
            assert!(!u.wants_answer(&profile));
            // A test is no app, so there is nothing to swap, with and without the rest.
            assert!(matches!(begin(true, &[]), Ok(Some(_))));
            assert!(matches!(begin(false, &[]), Ok(Some(_))));
            come_again(&profile);
            u.switch(&profile, false);
        }
    }

    #[derive(Default)]
    struct Kept(u16, Option<String>, Vec<u8>);

    impl Sink for Kept {
        fn head(&mut self, status: u16, range: Option<&str>) -> Result<(), String> {
            (self.0, self.1) = (status, range.map(str::to_owned));
            Ok(())
        }

        fn data(&mut self, data: &[u8]) -> Result<(), String> {
            self.2.extend_from_slice(data);
            if self.2.len() > 8 { Err("too long".into()) } else { Ok(()) }
        }
    }

    /// Asks a server on this machine that gives this answer. Returns what it has heard, too.
    fn asked(answer: &'static str, from: u64) -> (Result<(), String>, Kept, String) {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/list", server.local_addr().unwrap());
        let heard = std::thread::spawn(move || {
            let (mut to, _) = server.accept().unwrap();
            let (mut all, mut piece) = (Vec::new(), [0; 1024]);
            while !all.ends_with(b"\r\n\r\n") {
                let n = to.read(&mut piece).unwrap();
                all.extend_from_slice(&piece[..n]);
            }
            let _ = to.write_all(answer.as_bytes());
            String::from_utf8(all).unwrap().to_ascii_lowercase()
        });
        let mut kept = Kept::default();
        let done = ask_over("http", WHOLE, &Client::new(lean_net::ClientConfig::default()), &CancelHandle::new(), &url, from, &mut kept);
        (done, kept, heard.join().unwrap())
    }

    #[test]
    fn a_request_says_nothing_of_the_user() {
        let (done, kept, heard) = asked("HTTP/1.1 206 Partial Content\r\nContent-Type: application/gzip\r\nContent-Range: bytes 5-7/8\r\nContent-Length: 3\r\n\r\nabc", 5);
        assert_eq!((done, kept.0, kept.1.as_deref(), &kept.2[..]), (Ok(()), 206, Some("bytes 5-7/8"), &b"abc"[..]));
        assert!(heard.starts_with("get /list http/1.1\r\n") && heard.contains("\r\nrange: bytes=5-\r\n"), "{heard}");
        // Whatever is new here has to be thought about.
        let known = ["host", "accept", "accept-language", "accept-encoding", "range", "user-agent", "connection", "cache-control", "pragma"];
        for line in heard.lines().skip(1).filter(|l| !l.is_empty()) {
            assert!(known.contains(&line.split(':').next().unwrap()), "{line}");
        }
    }

    #[test]
    fn answers_that_are_of_no_use() {
        let refused = |answer| asked(answer, 0).0.is_err();
        assert!(refused("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n\r\n123456789"), "the sink says no");
        assert!(refused("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n\r\n123"), "cut off");
        assert!(refused("HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n"), "nowhere");
        assert!(refused("HTTP/1.1 302 Found\r\nLocation: ftp://a.test/\r\nContent-Length: 0\r\n\r\n"), "another scheme");
        // A server cannot send the updater into the network of the user.
        assert!(refused("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/\r\nContent-Length: 0\r\n\r\n"));
        let plain = ask(&Client::new(lean_net::ClientConfig::default()), &CancelHandle::new(), "http://127.0.0.1:9/", 0, &mut Kept::default());
        assert_eq!(plain, Err("Updates only come over https".into()));
    }

    #[test]
    fn a_server_that_drips_has_an_end() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/list", server.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut to, _) = server.accept().unwrap();
            let _ = to.read(&mut [0; 4096]);
            let _ = to.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 1000\r\n\r\n");
            while to.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let mut kept = Kept::default();
        let done = ask_over("http", Duration::from_millis(350), &Client::new(lean_net::ClientConfig::default()), &CancelHandle::new(), &url, 0, &mut kept);
        assert_eq!(done, Err("The server is too slow".into()));
        assert!(!kept.2.is_empty(), "what has come is kept");
    }

    /// The version before this one may come back and read what this one has written, and the other
    /// way round, see tools/UPDATES.md. So the file of the first release is read for ever, and lines
    /// that nobody knows yet change nothing.
    #[test]
    fn the_version_before_can_read_it() {
        let first = "leanium-updates-set 1\nlook on\nasked on\nmade 5\ntried 6\nfailed off\n";
        for text in [first.to_owned(), format!("{first}colour green\nword\n"), first.replace("look on", "since 7\nlook on")] {
            let s = State::parse(text.as_bytes());
            assert_eq!((s.on, s.asked, s.made, s.tried, s.failed), (true, true, 5, 6, false), "{text}");
        }
        let now = State { on: true, asked: true, made: 5, tried: 6, ..State::default() }.to_bytes();
        assert!(String::from_utf8(now).unwrap().starts_with(first), "what is new comes after what is known");
    }

    #[test]
    fn a_question_that_is_out_of_sight_does_not_lapse() {
        let (mut q, whole, start) = (Question::default(), Duration::from_secs(120), Instant::now());
        let at = |s: u64| start + Duration::from_secs(s);
        q.show(true, whole, at(0));
        q.show(false, whole, at(100));
        assert_eq!((q.since, q.until), (None, None));
        q.show(true, whole, at(5000));
        assert_eq!((q.since, q.until), (Some(at(5000)), Some(at(5020))));
    }

    #[test]
    fn a_list_that_has_run_out_is_told_once() {
        let (u, profile) = (updates(), Profile::ephemeral());
        u.switch(&profile, true);
        let over = || Seen { made: 1, found: Err(list::Wrong::Over.to_string()) };
        u.take(&profile, 0, Seen { made: 1, found: Err("The server answered 500".into()) });
        assert!(!u.has_run_out());
        u.take(&profile, 0, over());
        assert!(u.has_run_out() && !u.has_run_out());
        u.take(&profile, 0, over());
        assert!(!u.has_run_out(), "every hour would be too often");
        u.take(&profile, 0, Seen { made: 2, found: Ok(Found::Newest) });
        u.take(&profile, 0, over());
        assert!(u.has_run_out());
    }

    #[test]
    fn what_is_set_comes_back() {
        let s = State { on: true, asked: true, made: 5, tried: 6, failed: true, ..State::default() };
        let back = State::parse(&s.to_bytes());
        assert_eq!((back.on, back.asked, back.made, back.tried, back.failed), (true, true, 5, 6, true));
        let none = State::parse(b"look on\nasked on\n");
        assert!(!none.on && !none.asked);
    }

    #[test]
    fn nobody_looks_before_the_user_says_yes() {
        let (u, profile) = (updates(), Profile::ephemeral());
        assert!(!u.is_time(1_000_000));
        u.switch(&profile, false);
        let asked = u.lock().asked;
        assert!(asked && !u.is_time(1_000_000) && u.may_ask(0).is_none());
        u.switch(&profile, true);
        assert!(u.is_time(1_000_000), "at once");
        assert!(!u.is_time(1_000_001), "the other windows");
        // Turned off in the middle.
        let ends = u.lock().ends;
        let cancel = u.may_ask(ends).unwrap();
        u.switch(&profile, false);
        assert!(cancel.is_cancelled() && u.may_ask(ends).is_none());
        u.take(&profile, ends, Seen { made: 7, found: Ok(Found::Ready(Version([9, 0, 0]))) });
        let state = u.lock();
        assert_eq!((&state.standing, state.news, state.made), (&Standing::Unknown, None, 7), "only the list is remembered");
    }

    #[test]
    fn once_a_day_and_sooner_after_a_failure() {
        let day = State { on: true, tried: 1_000_000, ..State::default() };
        assert!(!day.is_due(1_000_000 + FRESH - 1) && day.is_due(1_000_000 + FRESH));
        assert!(day.is_due(999_999), "the clock was set back");
        let failed = State { failed: true, ..day };
        assert!(!failed.is_due(1_000_000 + AGAIN - 1) && failed.is_due(1_000_000 + AGAIN));
        assert!(!State { busy: true, ..failed }.is_due(u64::MAX));
    }

    #[test]
    fn the_settings_say_how_it_stands() {
        let (u, profile) = (updates(), Profile::ephemeral());
        assert!(!u.section().contains(">Save</button>"));
        assert!(!u.section().contains("checked") && !u.section().contains("Look now"));
        assert!(!u.change(&profile, "updates", "maybe") && !u.change(&profile, "webgl", "on"));
        assert!(u.change(&profile, "updates", "on"));
        assert!(u.section().contains(" checked") && u.section().contains("Look now"));
        // There is nothing to restart for.
        assert!(u.change(&profile, "update-restart", "now") && !u.takes_restart());
        let ready = || Seen { made: 1, found: Ok(Found::Ready(Version([9, 0, 0]))) };
        u.take(&profile, 0, ready());
        assert!(u.section().contains("Leanium 9.0.0 is ready") && u.section().contains("Restart now"));
        assert_eq!((u.news(), u.news()), (Some(Version([9, 0, 0])), None));
        u.take(&profile, 0, ready());
        assert_eq!(u.news(), None, "it is told once");
        assert!(u.change(&profile, "update-restart", "now"));
        assert!(u.takes_restart() && !u.takes_restart());
        // What comes from outside is text.
        u.take(&profile, 0, Seen { made: 1, found: Err("<b>".into()) });
        assert!(!u.section().contains("<b>"));
    }
}
