//! What is kept on disk between two runs, and for whom.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use lean_net::{AddressSpace, ClearWhat, Client, ClientConfig, CookieContext, CookieJar, MemoryCookieJar, Profile, ProfileMode};
use lean_shell::session::{Arrived, Cancel, Navigation, PageSession, SessionOptions};
use lean_shell::{clear_data, LoadOptions, PageLoader, ScriptReport};

/// Host and path of each request, with its cookies.
type Log = Arc<Mutex<Vec<(String, String)>>>;

const PAGE: &str = "<!doctype html><title>-</title><link rel=stylesheet href=http://cdn.test/s.css><img src=http://cdn.test/i.png>
    <script src=http://cdn.test/s.js></script>
    <script>document.cookie = 'script=1; max-age=1000'; fetch('/data').then(r => r.text()).then(t => { document.title = t })</script>";

/// Large enough to be worth a code cache.
const BIG: &str = const {
    const LINE: &[u8] = b"window.f = function (a, b) { return a + b * 2 };\n";
    const TEXT: [u8; LINE.len() * 80 + 30] = {
        let mut text = [b' '; LINE.len() * 80 + 30];
        let mut i = 0;
        while i < LINE.len() * 80 {
            text[i] = LINE[i % LINE.len()];
            i += 1;
        }
        let end = b"document.title = f(1, 2)";
        let mut j = 0;
        while j < end.len() {
            text[i + j] = end[j];
            j += 1;
        }
        text
    };
    match std::str::from_utf8(&TEXT) {
        Ok(text) => text,
        Err(_) => "",
    }
};

/// Everything may be kept for an hour and sets a cookie.
fn serve() -> (SocketAddr, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Log::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (mut path, mut host, mut cookies) = (String::new(), String::new(), String::new());
            for line in BufReader::new(&stream).lines().map_while(Result::ok).take_while(|l| !l.is_empty()) {
                match line.split_once(": ") {
                    Some((k, v)) if k.eq_ignore_ascii_case("host") => host = v.split(':').next().unwrap().into(),
                    Some((k, v)) if k.eq_ignore_ascii_case("cookie") => cookies = v.into(),
                    None => path = line.split(' ').nth(1).unwrap_or_default().into(),
                    _ => {}
                }
            }
            let (mime, body) = match path.rsplit('/').next().unwrap() {
                "s.css" => ("text/css", "body { color: red }"),
                "s.js" => ("text/javascript", ""),
                "big.js" => ("text/javascript", BIG),
                "big" => ("text/html", "<!doctype html><title>-</title><script src=/big.js></script>"),
                "i.png" => ("image/png", ""),
                "data" => ("text/plain", "data"),
                _ => ("text/html", PAGE),
            };
            seen.lock().unwrap().push((host + &path, cookies));
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nCache-Control: max-age=3600\r\nSet-Cookie: net=1; Max-Age=1000\r\n\
                 Set-Cookie: session=1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (addr, log)
}

fn urls(log: &Log) -> Vec<String> {
    let mut all: Vec<_> = log.lock().unwrap().drain(..).map(|r| r.0).collect();
    all.sort();
    all
}

/// A folder of its own that goes away again.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_shell-profile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One run of the browser: loads pages, then writes the profile. All names
/// lead to the server, which counts as public.
fn run(server: SocketAddr, profile: Profile, pages: &[&str]) -> Arc<MemoryCookieJar> {
    let jar = profile.cookie_jar();
    let loader = PageLoader::with_config(ClientConfig {
        cache_budget_bytes: 0,
        cookie_jar: Some(jar.clone()),
        cache_set_cookie_responses: true,
        test_address_spaces: vec![(server, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |_, _| Some(vec![server]))),
        profile: Some(profile),
        ..ClientConfig::default()
    })
    .with_script_cookies(jar.clone());
    for url in pages {
        let page = loader.load(url, &LoadOptions::default()).unwrap();
        assert_eq!(page.title().as_deref(), Some("data"), "{url}");
    }
    loader.client().profile().flush();
    jar
}

#[test]
fn the_second_run_uses_the_cache() {
    let (server, log) = serve();
    let dir = Dir::new("cache");
    let open = || Profile::open(&dir.0).unwrap();
    run(server, open(), &["http://a.test/"]);
    let all = ["a.test/", "a.test/data", "cdn.test/i.png", "cdn.test/s.css", "cdn.test/s.js"];
    assert_eq!(urls(&log), all);
    run(server, open(), &["http://a.test/"]);
    assert_eq!(urls(&log), [] as [&str; 0], "what scripts ask for included");

    // Another site gets its own copies, or it could find out where the user
    // has been. A subdomain is the same site.
    run(server, open(), &["http://b.test/", "http://www.a.test/"]);
    let other = ["b.test/", "b.test/data", "cdn.test/i.png", "cdn.test/s.css", "cdn.test/s.js", "www.a.test/", "www.a.test/data"];
    assert_eq!(urls(&log), other);
    run(server, Profile::ephemeral(), &["http://a.test/"]);
    assert_eq!(urls(&log), all, "a run of its own knows nothing");
}

#[test]
fn cookies_survive_a_restart() {
    let (server, log) = serve();
    let dir = Dir::new("cookies");
    let get = |jar: &MemoryCookieJar| jar.cookies_in(&"http://a.test/".parse().unwrap(), CookieContext::SameSite);
    let sorted = |c: Option<String>| {
        let mut all: Vec<_> = c.unwrap_or_default().split("; ").map(str::to_owned).collect();
        all.sort();
        all
    };
    let jar = run(server, open(&dir), &["http://a.test/"]);
    assert_eq!(sorted(get(&jar)), ["net=1", "script=1", "session=1"], "one jar for the network and for scripts");
    drop(jar);
    log.lock().unwrap().clear();
    let jar = run(server, open(&dir), &["http://a.test/other"]);
    let sent = log.lock().unwrap().iter().find(|r| r.0 == "a.test/other").unwrap().1.clone();
    assert_eq!(sorted(Some(sent)), ["net=1", "script=1"], "without those of the last session");
    drop(jar);
}

#[test]
fn the_command_line_keeps_only_what_it_is_told_to() {
    let (server, log) = serve();
    let (dir, home) = (Dir::new("cli"), Dir::new("cli-home"));
    std::fs::create_dir_all(&home.0).unwrap();
    let url = format!("http://{server}/none");
    let leanium = |extra: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_leanium"));
        let out = c.args(["--headless", "--stats", "--no-js", "--local-only"]).args(extra).arg(&url);
        let out = out.env("HOME", &home.0).env_remove("XDG_DATA_HOME").current_dir(&home.0);
        let out = out.stdout(Stdio::piped()).stderr(Stdio::piped());
        let spawns = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let out = out.spawn().unwrap();
        drop(spawns);
        let out = out.wait_with_output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let cookie = |log: &Log| log.lock().unwrap().drain(..).next().unwrap().1;
    let (code, stats) = leanium(&[]);
    assert_eq!(code, Some(0));
    assert!(stats.contains("\"ephemeral\""), "{stats}");
    assert_eq!(cookie(&log), "");
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0, "nothing is written without the option");

    let kept = ["--profile", dir.0.to_str().unwrap()];
    let (_, stats) = leanium(&kept);
    assert!(stats.contains("\"read-write\""), "{stats}");
    assert_eq!(cookie(&log), "");
    leanium(&kept);
    assert_eq!(cookie(&log), "net=1");
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);

    // Not a directory.
    let file = home.0.join("file");
    std::fs::write(&file, "x").unwrap();
    assert_eq!(leanium(&["--profile", file.to_str().unwrap()]).0, Some(2));
}

fn config(server: SocketAddr, profile: Profile) -> ClientConfig {
    ClientConfig {
        cache_budget_bytes: 0,
        cache_set_cookie_responses: true,
        test_address_spaces: vec![(server, AddressSpace::Public)],
        test_resolver: Some(Arc::new(move |_, _| Some(vec![server]))),
        profile: Some(profile),
        ..ClientConfig::default()
    }
}

/// Hits and new code caches of a visit.
fn visit(server: SocketAddr, profile: Profile, url: &str) -> (usize, usize) {
    let loader = PageLoader::with_config(config(server, profile));
    let page = loader.load(url, &LoadOptions::default()).unwrap();
    assert_eq!(page.title().as_deref(), Some("5"), "{url}");
    loader.client().profile().flush();
    let ScriptReport { code_cache_hits, code_cache_stored, .. } = page.scripts.unwrap();
    (code_cache_hits, code_cache_stored)
}

/// The files of the code caches in a profile, without the lists of what was seen.
fn caches(dir: &Dir) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir.0.join("blobs")).into_iter().flatten().flatten();
    let folders = entries.filter(|entry| {
        // Retiring the old mixed namespace leaves an empty marker beside the shards.
        let name = entry.file_name();
        if let Some(hash) = name.to_string_lossy().strip_prefix(".retired-") {
            assert!(hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(entry.file_type().unwrap().is_file());
            assert_eq!(entry.metadata().unwrap().len(), 0);
            return false;
        }
        true
    });
    let files = folders.flat_map(|s| std::fs::read_dir(s.path()).unwrap().flatten().map(|f| f.path()));
    // The lists have a few entries of 8 bytes here.
    files.filter(|f| std::fs::metadata(f).unwrap().len() > 300).collect()
}

/// Opens a profile that nobody else has.
///
/// `flock` counts for a process, and a child has the files of its parent until
/// it starts its program: while the test of the command line starts one, it
/// would hold the lock too.
fn open(dir: &Dir) -> Profile {
    let _spawns = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
    let profile = Profile::open(&dir.0).unwrap();
    assert_eq!(profile.mode(), ProfileMode::ReadWrite, "something of the last run still has it");
    profile
}

static SPAWN: Mutex<()> = Mutex::new(());

#[test]
fn scripts_are_compiled_once() {
    let (server, _) = serve();
    let dir = Dir::new("code");
    let go = |url| visit(server, open(&dir), url);
    assert_eq!(go("http://a.test/big"), (0, 0), "most scripts are never seen again");
    assert_eq!(go("http://a.test/big"), (0, 1));
    assert_eq!(go("http://a.test/big"), (1, 0));
    assert_eq!(go("http://www.a.test/big"), (1, 0), "the same site");
    assert_eq!(go("http://b.test/big"), (0, 0), "another site must not find out");
    assert_eq!(go("http://b.test/big"), (0, 1));

    let files = caches(&dir);
    assert_eq!(files.len(), 2);
    assert_eq!(open(&dir).blob_usage(Some("code-own")).blobs, 2);
    for path in files.iter().chain([&dir.0.join("blobs")]) {
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, if path.is_file() { 0o600 } else { 0o700 }, "{path:?}");
        assert!(!path.to_string_lossy().contains(".test"), "no names of sites: {path:?}");
    }

    // Damage costs only the time to compile, and is repaired.
    for damage in [&b""[..], b"LJC1", &[7; 5000]] {
        caches(&dir).iter().for_each(|f| std::fs::write(f, damage).unwrap());
        assert_eq!(go("http://a.test/big").0, 0);
        assert_eq!(go("http://a.test/big"), (1, 0));
        assert_eq!(go("http://b.test/big"), (0, 1));
    }

    let visited = |site| (go(site), go(site));
    let client = Client::new(config(server, open(&dir)));
    clear_data(&client, ClearWhat::Cookies, None).unwrap();
    assert_eq!(caches(&dir).len(), 2);
    clear_data(&client, ClearWhat::Cache, Some("a.test")).unwrap();
    drop(client);
    assert_eq!(caches(&dir).len(), 1);
    assert_eq!(visited("http://a.test/big"), ((0, 0), (0, 1)));
    let client = Client::new(config(server, open(&dir)));
    clear_data(&client, ClearWhat::All, None).unwrap();
    drop(client);
    assert_eq!(caches(&dir).len(), 0);

    // Without a profile, or without the right to write to it, nothing is kept.
    visit(server, Profile::ephemeral(), "http://a.test/big");
    let first = open(&dir);
    let reader = || Profile::open(&dir.0).unwrap();
    assert_eq!((visit(server, reader(), "http://a.test/big"), visit(server, reader(), "http://a.test/big")), ((0, 0), (0, 0)));
    assert_eq!(first.blob_usage(None).blobs, 0);
    assert_eq!(caches(&dir).len(), 0);
}

#[test]
fn live_pages_keep_compiled_scripts_when_they_rest() {
    let (server, _) = serve();
    let dir = Dir::new("code-live");
    let visit = |time: Duration| {
        let client = Arc::new(Client::new(config(server, open(&dir))));
        let mut arrived = Arrived::fetch(&client, &Navigation::to("http://a.test/big"), SessionOptions::default()).unwrap();
        let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        let end = Instant::now() + time;
        while Instant::now() < end {
            let now = Instant::now();
            match s.wake_at(now) {
                Some(at) if at <= now => s.run(now),
                at => std::thread::sleep(at.unwrap_or(end).min(end).saturating_duration_since(now)),
            }
            s.refresh();
        }
        assert_eq!(s.title(), "5");
        drop(s);
    };
    visit(Duration::from_millis(3300));
    assert_eq!(caches(&dir).len(), 0);
    visit(Duration::from_millis(300));
    assert_eq!(caches(&dir).len(), 0, "too early");
    visit(Duration::from_millis(3300));
    assert_eq!(caches(&dir).len(), 1);
}

#[test]
fn mixed_code_of_unvisited_sites_is_retired() {
    let (server, _) = serve();
    let dir = Dir::new("mixed");
    let profile = open(&dir);
    for space in ["code", "code-own", "code-far", "code-seen"] {
        profile.blob_put(space, "b.test", "old", b"data").unwrap();
    }
    visit(server, profile.clone(), "http://a.test/big");
    profile.flush();
    assert_eq!(profile.blob_usage(Some("code")).blobs, 0);
    for space in ["code-own", "code-far", "code-seen"] {
        assert!(profile.blob_get(space, "b.test", "old").is_some());
    }
}
