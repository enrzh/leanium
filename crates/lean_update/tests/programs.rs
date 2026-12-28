//! The swap with real processes: this program puts copies of itself into two apps, as their
//! window and their `leanium-watch`, and starts them.

#[cfg(target_os = "macos")]
fn main() {
    let name = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
    match name.as_str() {
        "leanium-window" => real::window(),
        "leanium-watch" => {
            let mut args = std::env::args_os().skip(1);
            let what = args.next().unwrap();
            lean_update::swap::help(&what, args).unwrap().unwrap();
        }
        _ => real::test(),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod real {
    use std::ffi::OsString;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use lean_update::place::{version_of, App, Room, State};
    use lean_update::signature::{is_whole, PROGRAMS};
    use lean_update::swap::{begin, start_after_this, Guard, How, Start, EXCHANGED};
    use lean_update::Version;

    const OLD: Version = Version([0, 0, 1]);
    const NEW: Version = Version([0, 0, 2]);

    /// Writes a line beside the app.
    fn note(app: &Path, line: &str) {
        let mut file = std::fs::File::options().append(true).create(true).open(app.with_file_name("log")).unwrap();
        file.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    /// A window without a window.
    pub fn window() {
        let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
        let again = args.first().is_some_and(|a| a == EXCHANGED);
        args.drain(..usize::from(again));
        let program = std::env::current_exe().unwrap();
        let app = App::of(&program).unwrap();
        let running = version_of(app.path()).unwrap();
        let guard = |app: &App| Guard::start(app, &args);
        let mut stay = match begin(&program, running, again, Some(&How { check: &is_whole, guard: &guard })) {
            Start::Go(stay) => stay,
            Start::Leave(other) => other.become_it(&args).unwrap(),
            Start::Stop => panic!("mismatched app"),
        };
        let trial = stay.trial();
        let words: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        note(app.path(), &format!("{running} {} {}", if trial.is_some() { "new" } else { "known" }, words.join(" ")));
        if app.path().join("Contents/breaks").exists() {
            std::process::abort();
        }
        if words.iter().any(|w| w == "restart") {
            start_after_this(&program, &["restarted".into()]).unwrap();
        }
        match trial {
            Some(trial) if words.iter().any(|w| w == "quit") => trial.ends(),
            Some(trial) => trial.well(),
            None => {}
        }
    }

    fn make(at: &Path, version: Version) {
        let programs = at.join("Contents");
        ["MacOS", "Helpers"].iter().for_each(|f| std::fs::create_dir_all(programs.join(f)).unwrap());
        let info = format!("<plist><dict><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>");
        std::fs::write(at.join("Contents/Info.plist"), info).unwrap();
        for p in PROGRAMS {
            std::fs::copy(std::env::current_exe().unwrap(), programs.join(p)).unwrap();
        }
    }

    /// An old app, and a new one that is as good as fetched. The step is written as the crate does.
    fn installed(dir: &Path) -> (App, Room) {
        use std::os::unix::fs::MetadataExt;
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        make(&dir.join("Leanium.app"), OLD);
        let app = App::of(&dir.join("Leanium.app/Contents/MacOS/leanium-window")).unwrap();
        let room = app.room().unwrap();
        make(&room.other(), NEW);
        let folder = std::fs::metadata(room.other()).unwrap();
        std::fs::write(room.dir().join("step"), format!("leanium-step 1 {NEW} {} {} 0\n", folder.dev(), folder.ino())).unwrap();
        assert_eq!(room.state(), Some(State::Ready(NEW)));
        (app, room)
    }

    /// Waits until the log has so many lines.
    fn log(app: &App, lines: usize) -> Vec<String> {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let text = std::fs::read_to_string(app.path().with_file_name("log")).unwrap_or_default();
            if text.lines().count() >= lines || Instant::now() > end {
                return text.lines().map(str::to_owned).collect();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// What the tools of a release make is what the updater takes.
    fn release(dir: &Path) {
        let (bin, out) = (dir.join("bin"), dir.join("out"));
        std::fs::create_dir_all(&bin).unwrap();
        for p in PROGRAMS {
            std::fs::copy(std::env::current_exe().unwrap(), bin.join(Path::new(p).file_name().unwrap())).unwrap();
        }
        let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools");
        let made = Command::new(tools.join("make-app")).arg(&out).arg("--bin").arg(&bin).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let app = out.join("Leanium.app");
        assert_eq!(is_whole(&app, version_of(&app).unwrap()), Ok(()));
        let mut update = Command::new(tools.join("make-update"));
        update.arg(&app).args(["--address", "https://updates.invalid/", "--dry-run", "--unsigned"]);
        let made = update.output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        assert!(String::from_utf8_lossy(&made.stdout).contains("\napp "));
    }

    pub fn test() {
        let dir: PathBuf = std::env::temp_dir().join(format!("lean_update-programs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();

        release(&dir.join("release"));

        // The process that was started is the new version in the end, with what it was given.
        let (app, room) = installed(&dir.join("good"));
        assert!(Command::new(app.program()).args(["one", "two"]).status().unwrap().success());
        assert_eq!(log(&app, 1), ["0.0.2 new one two"]);
        assert!(!room.other().exists() && room.state().is_none());
        assert!(Command::new(app.program()).status().unwrap().success());
        assert_eq!(log(&app, 2)[1], "0.0.2 known ");

        // One that crashes: the guard puts the old one back and starts it.
        let (app, room) = installed(&dir.join("bad"));
        std::fs::write(room.other().join("Contents/breaks"), b"").unwrap();
        assert!(!Command::new(app.program()).arg("one").status().unwrap().success());
        assert_eq!(log(&app, 2), ["0.0.2 new one", "0.0.1 known one"]);
        assert_eq!((version_of(app.path()), room.refused(), room.state()), (Some(OLD), Some(NEW), None));

        // One that the user quits at once: it stays, and is watched the next time as well.
        let (app, room) = installed(&dir.join("quit"));
        assert!(Command::new(app.program()).arg("quit").status().unwrap().success());
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(log(&app, 1), ["0.0.2 new quit"]);
        assert_eq!((version_of(app.path()), room.refused()), (Some(NEW), None));
        std::fs::write(app.path().join("Contents/breaks"), b"").unwrap();
        assert!(!Command::new(app.program()).arg("one").status().unwrap().success());
        assert_eq!(log(&app, 3), ["0.0.2 new quit", "0.0.2 new one", "0.0.1 known one"]);
        assert_eq!((version_of(app.path()), room.refused()), (Some(OLD), Some(NEW)));

        // One that is no program for this system at all.
        let (app, room) = installed(&dir.join("none"));
        std::fs::write(room.other().join("Contents/MacOS/leanium-window"), b"\xcf\xfa\xed\xfe nothing").unwrap();
        let _ = Command::new(app.program()).arg("one").status().unwrap();
        assert_eq!(log(&app, 1), ["0.0.1 known one"]);
        assert_eq!((version_of(app.path()), room.refused()), (Some(OLD), Some(NEW)));

        // The user wants it now.
        let (app, room) = installed(&dir.join("restart"));
        let ready = std::fs::read(room.dir().join("step")).unwrap();
        std::fs::remove_file(room.dir().join("step")).unwrap();
        let mut window = Command::new(app.program()).arg("restart").spawn().unwrap();
        std::fs::write(room.dir().join("step"), ready).unwrap();
        assert!(window.wait().unwrap().success());
        assert!(log(&app, 2).last().unwrap().ends_with("restarted"));

        // Guards that are still there see that all is well, and end.
        std::thread::sleep(Duration::from_secs(1));
        std::fs::remove_dir_all(&dir).unwrap();
        println!("programs: ok");
    }
}
