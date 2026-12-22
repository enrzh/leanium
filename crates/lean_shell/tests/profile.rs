//! What is kept on disk between two runs, and for whom.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use lean_net::{AddressSpace, ClientConfig, CookieContext, CookieJar, MemoryCookieJar, Profile};
use lean_shell::{LoadOptions, PageLoader};

/// Host and path of each request, with its cookies.
type Log = Arc<Mutex<Vec<(String, String)>>>;

const PAGE: &str = "<!doctype html><title>-</title><link rel=stylesheet href=http://cdn.test/s.css><img src=http://cdn.test/i.png>
    <script src=http://cdn.test/s.js></script>
    <script>document.cookie = 'script=1; max-age=1000'; fetch('/data').then(r => r.text()).then(t => { document.title = t })</script>";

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
    let jar = run(server, Profile::open(&dir.0).unwrap(), &["http://a.test/"]);
    assert_eq!(sorted(get(&jar)), ["net=1", "script=1", "session=1"], "one jar for the network and for scripts");
    drop(jar);
    log.lock().unwrap().clear();
    let jar = run(server, Profile::open(&dir.0).unwrap(), &["http://a.test/other"]);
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
        let out = out.env("HOME", &home.0).env_remove("XDG_DATA_HOME").current_dir(&home.0).output().unwrap();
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
