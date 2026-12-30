//! Windows that crash and come back, and the watcher that does it.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use lean_window::recover::{Saved, SavedTab, Wake};

const WATCHER: &str = env!("CARGO_BIN_EXE_leanium-watch");
const WINDOW: &str = env!("CARGO_BIN_EXE_leanium-driver");

/// A folder that goes away again. Its name is in the arguments of everything
/// that is started, so that what is left of it can be found among the process
/// groups that were started for it.
struct Dir(PathBuf, RefCell<Vec<u32>>);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("lean_window-recover-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir.canonicalize().unwrap(), RefCell::default())
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.at(name)).unwrap_or_default()
    }

    /// Writes a program for the shell.
    fn program(&self, name: &str, text: &str) -> PathBuf {
        let path = self.at(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Starts a program in a process group of its own, in which what it starts is
    /// as well.
    fn start(&self, program: &mut Command) -> Child {
        let child = program.process_group(0).spawn().unwrap();
        self.1.borrow_mut().push(child.id());
        child
    }

    /// The commands that run in these groups and have the folder in their arguments.
    /// Only those are asked for: to read the arguments of any process of the system
    /// may take as long as that one is stuck.
    fn left(&self) -> Vec<String> {
        let groups: Vec<String> = self.1.borrow().iter().map(u32::to_string).collect();
        assert!(!groups.is_empty(), "nothing was started");
        let mut ps = Command::new("ps");
        ps.args(["-o", "command="]);
        if cfg!(target_os = "macos") {
            ps.args(["-g", &groups.join(",")]);
        } else {
            // There `-g` is for sessions.
            ps.arg("-ax");
        }
        let all = String::from_utf8_lossy(&ps.output().unwrap().stdout).into_owned();
        all.lines().filter(|l| l.contains(self.0.to_str().unwrap())).map(str::to_owned).collect()
    }

    /// Waits until nothing runs any more that has the folder in its arguments.
    fn until_nobody_is_left(&self) {
        let start = Instant::now();
        loop {
            let left = self.left();
            if left.is_empty() {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "left behind: {left:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn until(what: &str, seconds: u64, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(seconds), "waiting for: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const KEY: &str = "000102030405060708090a0b0c0d0e0f";

/// The record of a crash of the page 5.
fn record() -> Vec<u8> {
    let mut out: Vec<u8> = (0..16).collect();
    for n in [6u64, 5] {
        out.extend(n.to_le_bytes());
    }
    out
}

fn watcher(dir: &Dir, window: &Path) -> Child {
    let mut c = Command::new(WATCHER);
    c.args([KEY.as_ref(), window.as_os_str(), "--size".as_ref(), "9x9".as_ref()]);
    dir.start(c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()))
}

fn saved() -> Saved {
    let tab = |url: &str, page| SavedTab { url: url.into(), pages: [page, 0], ..SavedTab::default() };
    Saved { tabs: vec![tab("http://a.test/", 5), tab("http://b.test/", 6)], active: 1, ..Saved::default() }
}

#[test]
fn the_watcher_starts_the_window_after_a_crash_only() {
    let dir = Dir::new("watch");
    let window = dir.program("window", &format!("echo \"$@\" > {0}/args; cat > {0}/list; mv {0}/list {0}/whole", dir.0.display()));
    let list = saved().to_bytes();
    for end in [vec![], b"rubbish".to_vec(), vec![255; 300], record()[..30].to_vec()] {
        let mut w = watcher(&dir, &window);
        let mut pipe = w.stdin.take().unwrap();
        pipe.write_all(&[&list[..], &end].concat()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(w.try_wait().unwrap().is_none(), "it stays as long as the window");
        drop(pipe);
        assert!(w.wait().unwrap().success());
        dir.until_nobody_is_left();
        assert!(!dir.at("args").exists(), "{end:?}");
    }

    let mut w = watcher(&dir, &window);
    w.stdin.take().unwrap().write_all(&[&list[..], &list, &record()].concat()).unwrap();
    assert!(w.wait().unwrap().success());
    until("the list", 20, || dir.at("whole").exists());
    assert_eq!(dir.read("args"), "--recovered --size 9x9\n");
    let back = Saved::receive(&std::fs::read(dir.at("whole")).unwrap()[..]);
    assert_eq!(back.crashes.len(), 1);
    assert_eq!(back.tabs.iter().map(|t| t.wake).collect::<Vec<_>>(), [Wake::Guilty, Wake::Shown]);
    assert_eq!((back.tabs[1].url.as_str(), back.active), ("http://b.test/", 1));
    std::fs::remove_file(dir.at("whole")).unwrap();

    // A list that is none: the window comes back, but empty.
    let mut w = watcher(&dir, &window);
    w.stdin.take().unwrap().write_all(&[&[9, 0, 0, 0][..], b"not a list"[..9].as_ref(), &record()].concat()).unwrap();
    assert!(w.wait().unwrap().success());
    until("the list", 20, || dir.at("whole").exists());
    assert_eq!(Saved::receive(&std::fs::read(dir.at("whole")).unwrap()[..]).tabs, []);
    dir.until_nobody_is_left();
}

#[test]
fn the_watcher_holds_nothing_it_was_not_given() {
    let dir = Dir::new("open");
    // The shell opens the pipe a second time, as number 9.
    let start = dir.program("start", &format!("exec 9>&1; exec {WATCHER} {KEY} {}/none > /dev/null", dir.0.display()));
    let mut w = Command::new(start).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut out = w.stdout.take().unwrap();
    let (tell, closed) = std::sync::mpsc::channel();
    // This ends when nobody has the pipe any more.
    let reader = std::thread::spawn(move || {
        out.read_to_end(&mut Vec::new()).unwrap();
        let _ = tell.send(());
    });
    closed.recv_timeout(Duration::from_secs(20)).expect("it is still open");
    assert!(w.try_wait().unwrap().is_none(), "but it still runs");
    drop(w.stdin.take());
    assert!(w.wait().unwrap().success());
    reader.join().unwrap();
}

/// The whole way: a window crashes three times within a minute.
#[test]
fn a_window_comes_back_twice() {
    let dir = Dir::new("window");
    let (d, page) = (dir.0.display(), "<!doctype html><title>%</title><body style='margin:0;height:3000px'>%");
    for name in ["a", "b"] {
        std::fs::write(dir.at(&format!("{name}.html")), page.replace('%', name)).unwrap();
    }
    // The first line of a script is the number of the window.
    let window = dir.program("window", &format!("n=$(($(cat {d}/n) + 1)); echo $n > {d}/n; exec {WINDOW} \"$@\" --script {d}/$n"));
    std::fs::write(dir.at("n"), "1").unwrap();
    let script = |n: u32, text: &str| std::fs::write(dir.at(&n.to_string()), text.replace("DIR", &d.to_string())).unwrap();
    script(1, "open DIR/a.html\nwait-loaded\nscroll-to 500\nbackground-tab DIR/b.html\nwait 1500\ntabs DIR/out\ncrash b.html\nwait 20000");
    script(2, "wait-loaded\nexpect-scroll 499 501\ntabs DIR/out\ntab 2\nwait 300\ntabs DIR/out\nclick 300 300\nwait-loaded\n\
               tabs DIR/out\nwait 600\ncrash b.html\nwait 20000");
    script(3, "wait 500\ntabs DIR/out\nclick 300 300\nwait-loaded\nwait 600\ncrash b.html\nwait 20000");
    let mut first = dir.start(
        Command::new(WINDOW)
            .args(["--offscreen", "--local-only", "--recover", window.to_str().unwrap(), "--script", dir.at("1").to_str().unwrap()])
            .stdin(Stdio::null())
            .stderr(Stdio::null()),
    );
    assert!(!first.wait().unwrap().success());
    until("the third window", 60, || dir.read("out").lines().count() == 5);
    dir.until_nobody_is_left();
    assert_eq!(dir.read("n").trim(), "3", "after the third time it stays away");
    let out = dir.read("out").replace(&format!("file://{d}/"), "");
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            "*active a.html, hidden b.html",
            "*active a.html, guilty b.html",
            "hidden a.html, *guilty b.html",
            "hidden a.html, *active b.html",
            "asks a.html, *guilty b.html",
        ]
    );
}

#[test]
fn nothing_is_left_of_a_window_that_ends() {
    let dir = Dir::new("end");
    let script = dir.at("script");
    for (text, kill) in [("wait 1500", false), ("wait 30000", true)] {
        std::fs::write(&script, format!("open data:text/html,x\nwait-loaded\n{text}")).unwrap();
        let mut w = dir.start(
            Command::new(WINDOW)
                .args(["--offscreen", "--recover", dir.at("never").to_str().unwrap(), "--script", script.to_str().unwrap()])
                .stdin(Stdio::null()),
        );
        let watchers = || dir.left().iter().filter(|l| l.starts_with(WATCHER)).count();
        until("the watcher", 60, || watchers() == 1);
        if kill {
            w.kill().unwrap();
        }
        assert_eq!(w.wait().unwrap().success(), !kill);
        dir.until_nobody_is_left();
    }
}

/// Somebody kills the watcher of a window in which nothing happens: no zombie
/// stays behind, and the window goes on.
#[test]
fn a_killed_watcher_is_gone_at_once() {
    let dir = Dir::new("zombie");
    std::fs::write(dir.at("script"), "open data:text/html,x\nwait-loaded\nwait 30000").unwrap();
    let mut w = Command::new(WINDOW)
        .args(["--offscreen", "--recover", dir.at("never").to_str().unwrap(), "--script", dir.at("script").to_str().unwrap()])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let parent = w.id().to_string();
    // Its children, zombies as well.
    let children = || {
        let all = Command::new("ps").args(["-axo", "ppid=,pid="]).output().unwrap().stdout;
        let all = String::from_utf8_lossy(&all).into_owned();
        let mine = all.lines().filter_map(|l| l.trim().split_once(' ')).filter(|l| l.0 == parent);
        mine.map(|l| l.1.trim().to_owned()).collect::<Vec<_>>()
    };
    until("the watcher", 60, || children().len() == 1);
    // Until the last list was sent.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(Command::new("kill").args(["-9", &children()[0]]).status().unwrap().success());
    until("its end", 5, || children().is_empty());
    assert!(w.try_wait().unwrap().is_none(), "the window still runs");
    w.kill().unwrap();
    w.wait().unwrap();
}

/// A window without a watcher is as good as any.
#[test]
fn it_works_without_a_watcher() {
    let dir = Dir::new("alone");
    std::fs::copy(WINDOW, dir.at("leanium-driver")).unwrap();
    std::fs::write(dir.at("script"), "open data:text/html,<title>x</title>\nwait-loaded\nwait 500\nexpect-title x").unwrap();
    let c = Command::new(dir.at("leanium-driver"))
        .args(["--offscreen", "--recover", "/nowhere", "--script", dir.at("script").to_str().unwrap()])
        .stdin(Stdio::null())
        .status();
    assert!(c.unwrap().success());
}
