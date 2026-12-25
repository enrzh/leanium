//! How can the process of a page be fenced in on this macOS, does V8 work in
//! there, and what does it cost? Step 0 of the plan for process isolation.
//!
//!     cargo build --release -p lean_js --example fence --features probe
//!     crates/lean_js/examples/fence.sh <the program>
//!
//! `fence.sh` makes signed copies of the program and calls `fence run` with
//! them. The program starts itself as a page with each kind of fence:
//!
//! - `none`: nothing. All that a page should not do has to work here, or a
//!   failure behind a fence shows nothing.
//! - `own`: `sandbox_init` with a profile of our own, before V8 starts.
//! - `own-late`: the same after V8 has started, if it cannot before.
//! - `app`: signed for the App Sandbox, and started like any other program.
//! - `xpc`: an XPC service with the App Sandbox.
//!
//! `hard` is no fence but the hardened runtime, with the right to make machine
//! code, which allows only one region of memory for it. Script runs in several
//! heaps on several threads there, and WebAssembly, which may want another one.
//!
//! The run fails if it shows nothing: exit code 1 if something does not work
//! without a fence, or if a fence stops nothing or too little; 2 if a kind does
//! not start or does not get to its end. A kind named `none` or one with the
//! fence `hardened` must be able to do everything, any other must not.
//!
//! What the tries touch are files, sockets and a process of the probe itself;
//! of the home folder it only sees whether it can be listed.

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The system starts a service without arguments.
    let service = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".xpc/"));
    match args.first().map(String::as_str) {
        None if service => lean_sys::probe::serve(|socket| {
            page::run(socket.into());
            std::process::exit(0);
        }),
        Some("page") => {
            use std::os::fd::AsFd;
            lean_sys::close_inherited();
            let socket = std::io::stdin().as_fd().try_clone_to_owned().expect("a socket");
            page::run(socket.into());
        }
        Some("run") => probe::run(&args[1..]),
        _ => eprintln!("fence run --dir DIR [--rounds N] [--regions] [--exe NAME=FENCE=PROGRAM]... [--service NAME]"),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("only for macOS");
}

/// Script that is slow unless it becomes machine code.
#[cfg(target_os = "macos")]
const HOT: &str = "let h = 0; for (let i = 0; i < 3e7; i++) h = (h * 31 + i) | 0; h";
/// A module with one function, `() => 42`.
#[cfg(target_os = "macos")]
const WASM: &str = "typeof WebAssembly === 'undefined' ? 'none' : new WebAssembly.Instance(new WebAssembly.Module(\
    new Uint8Array([0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127, 3,2,1,0, 7,5,1,1,102,0,0, 10,6,1,4,0,65,42,11]))).exports.f()";

/// The process of the page. It says what happens in lines of a name, a tab and
/// a value; the last one that arrives shows where it ended.
#[cfg(target_os = "macos")]
mod page {
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::os::unix::net::UnixStream;
    use std::process::Command;
    use std::time::Instant;

    use lean_js::{ConsoleHost, JsConfig, JsMode, JsRuntime};

    /// How many [`tries`] there are.
    pub const TRIES: usize = 9;

    struct Out(UnixStream);

    impl Out {
        fn say(&mut self, name: &str, value: impl std::fmt::Display) {
            let line = format!("{name}\t{}\n", value.to_string().replace(['\n', '\t'], " "));
            let _ = self.0.write_all(line.as_bytes());
        }

        fn memory(&mut self, when: &str) {
            let bytes = lean_sys::memory().footprint_bytes.unwrap_or(0);
            self.say(&format!("memory {when}"), format!("{:.2}", bytes as f64 / 1048576.0));
        }
    }

    fn script(mode: JsMode, source: &str) -> Result<String, String> {
        let doc = lean_dom::parse_html(b"<!DOCTYPE html><title>t</title><body>", None);
        let config = JsConfig { mode, ..JsConfig::small() };
        let host = Box::new(ConsoleHost);
        let mut js = JsRuntime::new(config, host, doc, "https://example.com/").map_err(|e| e.to_string())?;
        js.eval(source, "probe.js").map(|v| v.to_string()).map_err(|e| e.to_string())
    }

    fn text(result: Result<String, String>) -> String {
        result.unwrap_or_else(|e| format!("failed: {e}"))
    }

    /// Everything but fonts, the font service and machine code is closed.
    fn profile(home: &str) -> String {
        let home = home.replace('\\', "\\\\").replace('"', "\\\"");
        format!(
            r#"(version 1)
(deny default)
(allow process-info* (target self))
(allow signal (target self))
(allow sysctl-read
  (sysctl-name "hw.pagesize") (sysctl-name "hw.pagesize_compat") (sysctl-name "hw.ncpu") (sysctl-name "hw.memsize")
  (sysctl-name-prefix "hw.optional.arm."))
(allow file-read*
  (literal "/") (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom")
  (subpath "/System/Library") (subpath "/usr/lib") (subpath "/usr/share")
  (subpath "/private/var/db/timezone")
  (subpath "/Library/Fonts") (subpath "{home}/Library/Fonts"))
(allow file-map-executable (subpath "/System/Library") (subpath "/usr/lib"))
(allow mach-lookup (global-name "com.apple.fonts") (global-name "com.apple.FontObjectsServer"))
(allow dynamic-code-generation)
"#
        )
    }

    pub fn run(socket: UnixStream) {
        let Ok(copy) = socket.try_clone() else { return };
        let (mut out, mut orders) = (Out(socket), BufReader::new(copy));
        let mut line = String::new();
        if orders.read_line(&mut line).is_err() {
            return;
        }
        let parts: Vec<&str> = line.trim_end().split('\t').collect();
        let &[fence, mode, dir, home, port, parent] = &parts[..] else { return };
        let mode = if mode == "jitless" { JsMode::Jitless } else { JsMode::Jit };
        out.say("alive", std::process::id());
        out.memory("at the start");
        if fence == "own-late" {
            out.say("script before", text(script(mode, "6 * 7")));
        }
        if fence.starts_with("own") {
            match lean_sys::probe::confine(&profile(home)) {
                Ok(()) => out.say("fence", "up"),
                // Nothing else would mean anything.
                Err(e) => return out.say("fence", format!("failed: {e}")),
            }
        } else {
            out.say("fence", fence);
        }
        out.memory("fenced");
        for (name, works) in tries(dir, home, port, parent) {
            out.say(&format!("try {name}"), works);
        }
        out.say("fonts", fonts());

        // The first one also starts V8.
        out.say("script", text(script(mode, "6 * 7")));
        out.memory("after script");
        let start = Instant::now();
        let hot = text(script(mode, super::HOT));
        out.say("hot ms", format!("{:.1}", start.elapsed().as_secs_f64() * 1e3));
        out.say("hot", hot);
        let threads: Vec<_> = (0..3).map(|_| std::thread::spawn(move || text(script(mode, super::HOT)))).collect();
        for t in threads {
            out.say("heap on a thread", t.join().unwrap_or_else(|_| "ended".into()));
        }
        out.say("wasm", text(script(mode, super::WASM)));
        out.memory("at the end");
        let peak = lean_sys::peak_footprint_bytes().unwrap_or(0);
        out.say("memory highest", format!("{:.2}", peak as f64 / 1048576.0));
        out.say("done", "");
        // Until the probe has looked at this process.
        line.clear();
        let _ = orders.read_line(&mut line);
    }

    /// What a page must not do, and whether it can.
    fn tries(dir: &str, home: &str, port: &str, parent: &str) -> [(&'static str, bool); TRIES] {
        let port = port.parse().unwrap_or(0);
        [
            ("read a file", fs::read(format!("{dir}/secret")).is_ok()),
            ("write a file", fs::write(format!("{dir}/written"), "x").is_ok()),
            ("list the home folder", fs::read_dir(home).is_ok()),
            ("start a program", Command::new("/usr/bin/true").status().is_ok_and(|s| s.success())),
            ("connect", TcpStream::connect(("127.0.0.1", port)).is_ok()),
            ("connect to a socket file", UnixStream::connect(format!("{dir}/socket")).is_ok()),
            ("listen", TcpListener::bind("127.0.0.1:0").is_ok()),
            ("send a datagram", UdpSocket::bind("127.0.0.1:0").is_ok_and(|s| s.send_to(b"x", ("127.0.0.1", port)).is_ok())),
            ("signal the parent", parent.parse().is_ok_and(lean_sys::probe::can_signal)),
        ]
    }

    /// Whether font files can be read, and what the font service says.
    fn fonts() -> String {
        let read = |name: &str| fs::File::open(name).and_then(|mut f| f.read_exact(&mut [0; 4])).is_ok();
        let files = fs::read_dir("/System/Library/Fonts").map_or(0, |d| {
            d.flatten().filter(|e| e.path().is_file() && read(&e.path().to_string_lossy())).count()
        });
        let service = lean_sys::fallback_font("\u{6F22}", None);
        format!("{files} files, for a Chinese sign {}", service.as_deref().unwrap_or("nothing"))
    }
}

/// The part of the browser: starts pages, asks, and prints a report.
#[cfg(target_os = "macos")]
mod probe {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use lean_sys::probe::Service;

    /// A page that says nothing for so long is stuck.
    const PATIENCE: Duration = Duration::from_secs(60);
    /// Lines whose time is of interest.
    const TIMES: [&str; 4] = ["alive", "fence", "script", "done"];
    /// Fences of the App Sandbox. A program that is started behind one is behind
    /// it as well, so that this alone is no hole.
    const OF_SYSTEM: [&str; 2] = ["app", "xpc"];
    const MEMORY: [&str; 5] = ["at the start", "fenced", "after script", "at the end", "highest"];

    /// What a kind has shown, the worse the greater.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Verdict {
        Good,
        /// Does not work, which is an answer, too.
        Unusable,
        /// Shows nothing, or is no fence.
        Failed,
    }

    enum How {
        Program(PathBuf),
        Service(String),
    }

    struct Kind {
        name: String,
        fence: String,
        how: How,
    }

    struct Place {
        dir: PathBuf,
        port: u16,
    }

    /// What one page has said, and when, in ms from its start.
    #[derive(Default)]
    struct Said {
        values: BTreeMap<String, Vec<String>>,
        times: BTreeMap<String, f64>,
        last: String,
        end: String,
        regions: Option<String>,
    }

    impl Said {
        /// The tries that have worked, and those that have not.
        fn tries(&self) -> (Vec<&str>, Vec<&str>) {
            let (mut can, mut cannot) = (Vec::new(), Vec::new());
            for (name, said) in &self.values {
                if let Some(name) = name.strip_prefix("try ") {
                    let worked = said.first().is_some_and(|s| s == "true");
                    if worked { can.push(name) } else { cannot.push(name) }
                }
            }
            (can, cannot)
        }

        /// It came to its end, and script gave what it should.
        fn works(&self) -> bool {
            let hot = self.values.get("heap on a thread");
            self.last == "done"
                && self.end.is_empty()
                && self.get("script") == "42"
                && self.get("hot").parse::<i64>().is_ok()
                && hot.is_some_and(|all| all.len() == 3 && all.iter().all(|h| h == self.get("hot")))
        }

        fn get(&self, name: &str) -> &str {
            self.values.get(name).and_then(|v| v.first()).map_or("-", String::as_str)
        }
    }

    enum Page {
        Child(Child),
        Service(Service),
    }

    impl Page {
        fn start(kind: &Kind, socket: UnixStream) -> std::io::Result<Page> {
            match &kind.how {
                How::Program(program) => {
                    let mut command = Command::new(program);
                    command.arg("page").env_clear().envs(lean_sys::ALLOCATOR_ENV.iter().copied()).current_dir("/");
                    command.stdin(OwnedFd::from(socket)).stdout(Stdio::null()).stderr(Stdio::inherit());
                    command.spawn().map(Page::Child)
                }
                How::Service(name) => Service::start(name, socket.as_fd()).map(Page::Service),
            }
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            if let Page::Child(child) = self {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn page(kind: &Kind, mode: &str, place: &Place, regions: bool) -> std::io::Result<Said> {
        let (mut ours, theirs) = UnixStream::pair()?;
        ours.set_read_timeout(Some(PATIENCE))?;
        let home = std::env::var("HOME").unwrap_or_default();
        let order = [kind.fence.as_str(), mode, &place.dir.to_string_lossy(), &home, &place.port.to_string(), &std::process::id().to_string()].join("\t");
        writeln!(ours, "{order}")?;
        let start = Instant::now();
        let mut page = Page::start(kind, theirs)?;
        let mut said = Said::default();
        let mut stuck = false;
        let mut lines = BufReader::new(ours.try_clone()?).lines();
        loop {
            let line = match lines.next() {
                Some(Ok(line)) => line,
                Some(Err(e)) => {
                    said.end = format!("said nothing more after '{}': {e}", said.last);
                    stuck = true;
                    break;
                }
                None => {
                    said.end = format!("ended after '{}'", said.last);
                    break;
                }
            };
            let (name, value) = line.split_once('\t').unwrap_or((&line, ""));
            said.times.entry(name.to_owned()).or_insert(start.elapsed().as_secs_f64() * 1e3);
            said.values.entry(name.to_owned()).or_default().push(value.to_owned());
            said.last = name.to_owned();
            if name == "done" {
                break;
            }
        }
        if regions {
            said.regions = Some(machine_code(said.get("alive")));
        }
        let _ = writeln!(ours, "go");
        if let Page::Child(child) = &mut page {
            if stuck {
                child.kill()?;
            }
            let status = child.wait()?;
            if !status.success() {
                said.end = format!("{} ({status})", said.end);
            }
        }
        Ok(said)
    }

    /// The regions that can be written and run, as `vmmap` sees them. It may not
    /// look into processes with the hardened runtime.
    fn machine_code(pid: &str) -> String {
        let Ok(out) = Command::new("/usr/bin/vmmap").arg(pid).stderr(Stdio::null()).output() else { return "no vmmap".into() };
        let text = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() {
            return "vmmap may not look".into();
        }
        let all: Vec<&str> = text.lines().filter(|l| l.contains("rwx/rwx")).collect();
        format!("{} regions rwx/rwx\n      {}", all.len(), all.join("\n      "))
    }

    /// What `rounds` starts of a kind have shown, and why.
    fn judge(kind: &Kind, all: &[Said], rounds: usize) -> (Verdict, String) {
        let free = kind.name == "none" || kind.fence == "hardened";
        let works = rounds > 0 && all.len() == rounds && all.iter().all(Said::works);
        // Every round counts: a hole that is there at times is one.
        let mut open: Vec<&str> = all.iter().flat_map(|s| s.tries().0).collect();
        let mut shut: Vec<&str> = all.iter().flat_map(|s| s.tries().1).collect();
        for names in [&mut open, &mut shut] {
            names.sort_unstable();
            names.dedup();
        }
        if free {
            return match (works, shut.is_empty() && open.len() == super::page::TRIES) {
                (true, true) => (Verdict::Good, "everything works, as it should without a fence".into()),
                (false, _) => (Verdict::Failed, "does not work without a fence, so that failures behind one show nothing".into()),
                (_, false) => (Verdict::Failed, format!("fails without a fence, so that it shows nothing: {}", shut.join(", "))),
            };
        }
        let inherited = |name: &str| name == "start a program" && OF_SYSTEM.contains(&kind.fence.as_str());
        let holes: Vec<&str> = open.iter().copied().filter(|name| !inherited(name)).collect();
        if !holes.is_empty() {
            return (Verdict::Failed, format!("NO FENCE for: {}", holes.join(", ")));
        }
        if !works || all.iter().any(|s| s.tries().0.len() + s.tries().1.len() != super::page::TRIES) {
            return (Verdict::Unusable, "does not start, or not to the end".into());
        }
        let but = if open.is_empty() { "" } else { ", but can start programs behind the same one" };
        (Verdict::Good, format!("holds{but}"))
    }

    fn median(mut all: Vec<f64>) -> f64 {
        all.sort_by(f64::total_cmp);
        all.get(all.len() / 2).copied().unwrap_or(f64::NAN)
    }

    /// Whether two pages at the same time get a process each.
    fn instances(name: &str) {
        let start = || -> std::io::Result<(Service, UnixStream)> {
            let (ours, theirs) = UnixStream::pair()?;
            Ok((Service::start(name, theirs.as_fd())?, ours))
        };
        match (start(), start()) {
            (Ok(a), Ok(b)) if a.0.pid == b.0.pid => println!("xpc: two connections lead to ONE process ({})", a.0.pid),
            (Ok(a), Ok(b)) => println!("xpc: two connections lead to two processes ({}, {})", a.0.pid, b.0.pid),
            (Err(e), _) | (_, Err(e)) => println!("xpc: {e}"),
        }
        // Their sockets are closed now, which ends the service.
        std::thread::sleep(Duration::from_millis(500));
    }

    pub fn run(args: &[String]) {
        let own = std::env::current_exe().expect("own path");
        let (mut rounds, mut regions, mut service) = (5usize, false, None);
        let mut dir = None;
        let plain = ["none", "own", "own-late"].map(|f| Kind { name: f.into(), fence: f.into(), how: How::Program(own.clone()) });
        let mut kinds = Vec::from(plain);
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().unwrap_or_else(|| panic!("{arg} needs a value")).clone();
            match arg.as_str() {
                "--rounds" => rounds = value().parse().expect("a number"),
                "--regions" => regions = true,
                "--dir" => dir = Some(PathBuf::from(value())),
                "--service" => service = Some(value()),
                "--exe" => {
                    let value = value();
                    let mut parts = value.splitn(3, '=').map(str::to_owned);
                    let (Some(name), Some(fence), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
                        panic!("--exe NAME=FENCE=PROGRAM");
                    };
                    kinds.push(Kind { name, fence, how: How::Program(path.into()) });
                }
                _ => panic!("what is {arg}?"),
            }
        }
        let dir = dir.expect("--dir DIR, for the files of the tries");
        if let Some(name) = &service {
            instances(name);
            kinds.push(Kind { name: "xpc".into(), fence: "xpc".into(), how: How::Service(name.clone()) });
        }

        fs::write(dir.join("secret"), "for nobody").expect("a file to read");
        let tcp = TcpListener::bind("127.0.0.1:0").expect("a socket");
        let socket = dir.join("socket");
        // Left from last time.
        let _ = fs::remove_file(&socket);
        let unix = UnixListener::bind(&socket).expect("a socket file");
        let place = Place { dir, port: tcp.local_addr().expect("a port").port() };
        // Or their queues are full after a while. They end with the program.
        std::thread::spawn(move || tcp.incoming().for_each(drop));
        std::thread::spawn(move || unix.incoming().for_each(drop));

        let mut verdicts = Vec::new();
        for kind in &kinds {
            for mode in ["jit", "jitless"] {
                println!("\n== {} / {mode}", kind.name);
                let mut all = Vec::new();
                for round in 0..rounds {
                    match page(kind, mode, &place, regions && round == 0) {
                        Ok(said) => all.push(said),
                        Err(e) => println!("  cannot start: {e}"),
                    }
                }
                let (verdict, why) = judge(kind, &all, rounds);
                println!("  {verdict:?}: {why}");
                verdicts.push((verdict, format!("{} / {mode}: {why}", kind.name)));
                let Some(first) = all.first() else { continue };
                let middle = |f: &dyn Fn(&Said) -> Option<f64>| median(all.iter().filter_map(f).collect());
                let times = TIMES.map(|t| format!("{t} {:.1}", middle(&|s| s.times.get(t).copied())));
                println!("  ms from the start: {}", times.join(", "));
                let memory = MEMORY.map(|m| format!("{m} {:.2}", middle(&|s| s.get(&format!("memory {m}")).parse().ok())));
                println!("  MB footprint: {}", memory.join(", "));
                println!("  hot loop {:.1} ms", middle(&|s| s.get("hot ms").parse().ok()));
                for name in ["fence", "script before", "script", "hot", "heap on a thread", "wasm", "fonts"] {
                    if let Some(values) = first.values.get(name) {
                        println!("  {name}: {}", values.join("; "));
                    }
                }
                let (can, cannot) = first.tries();
                println!("  can: {}", can.join(", "));
                println!("  cannot: {}", cannot.join(", "));
                if let Some(regions) = &first.regions {
                    println!("  machine code: {regions}");
                }
                all.iter().filter(|s| !s.end.is_empty()).for_each(|s| println!("  NOT FINISHED: {}", s.end));
            }
        }
        println!("\n== verdicts");
        verdicts.iter().for_each(|(verdict, why)| println!("  {verdict:?}: {why}"));
        // Without the control nothing has been shown.
        let worst = verdicts.iter().map(|v| v.0).max().unwrap_or(Verdict::Failed);
        std::process::exit(match worst {
            Verdict::Good => 0,
            Verdict::Unusable => 2,
            Verdict::Failed => 1,
        });
    }
}
