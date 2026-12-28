//! Runs the real window with a script. Skipped where no window can be opened.

use std::process::Command;

fn run(name: &str, extra: &[&str], script: &str) -> Option<String> {
    let dir = std::env::temp_dir().join(format!("lean_window-bin-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (file, stats) = (dir.join("script.txt"), dir.join("stats.json"));
    let shot = dir.join("shot.png");
    let script = script
        .replace("STATS", stats.to_str().unwrap())
        .replace("SHOT", shot.to_str().unwrap());
    std::fs::write(&file, script).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
        .args(["--size", "640x480", "--script"])
        .arg(&file)
        .args(extra)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.code() == Some(3) {
        eprintln!("skipped: {errors}");
        return None;
    }
    assert!(out.status.success(), "{:?}: {errors}", out.status);
    let png = std::fs::read(&shot).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    let json = std::fs::read_to_string(&stats).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    Some(json)
}

const SCRIPT: &str = "
open data:text/html,<title>Test</title><body><h1>Hello</h1><div style=height:5000px>text</div>
wait-loaded
expect-title Test
glide 1500 3000
expect-scroll 1500 1500
key Home
wait-loaded
expect-scroll 0 0
screenshot SHOT
wait 2500
idle 1
stats STATS
";

/// The number after `\"key\":` in flat JSON.
fn number(json: &str, key: &str) -> f64 {
    let at = json
        .find(&format!("\"{key}\""))
        .unwrap_or_else(|| panic!("{key} in {json}"));
    let rest = json[at..].split_once(':').unwrap().1.trim_start();
    let end = rest.find([',', '}', '\n']).unwrap();
    rest[..end].trim().parse().unwrap()
}

fn check(json: &str) {
    assert!(number(json, "frames") >= 25.0, "{json}");
    let idle = &json[json.find("\"idle\"").unwrap()..];
    assert_eq!(number(idle, "frames"), 0.0, "{json}");
    assert!(number(idle, "cpu_ms") < 100.0, "{json}");
}

#[test]
fn window() {
    if let Some(json) = run("window", &[], SCRIPT) {
        check(&json);
    }
}

#[test]
fn offscreen_and_high_dpi() {
    let json = run("offscreen", &["--offscreen", "--scale", "2"], SCRIPT).unwrap();
    check(&json);
}

#[test]
fn offscreen_scroll_reports_the_offset_of_the_new_layout() {
    let script = "
open data:text/html,<!doctype html><style>html{scroll-behavior:smooth}</style>\
    <body style='height:3000px'><header style='position:sticky;top:0;backdrop-filter:blur(2px)'>Header</header>\
    <script>onscroll = () => document.body.style.width = (300 + scrollY / 10) + 'px'</script>
wait-loaded
eval scrollTo(0,700)
wait-idle
expect-scroll 700 700
eval if (scrollY !== 700) throw Error('scrollY=' + scrollY)
eval if (document.body.style.width !== '370px') throw Error('width=' + document.body.style.width)
screenshot SHOT
stats STATS
";
    run("offscreen-scroll", &["--offscreen"], script).unwrap();
}

#[test]
fn failed_expectations_and_bad_scripts_are_reported() {
    let file = std::env::temp_dir().join(format!("lean_window-bad-{}.txt", std::process::id()));
    let status = |script: &str| {
        std::fs::write(&file, script).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .args(["--offscreen", "--script"])
            .arg(&file)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, message) = status("open about:blank\nwait-loaded\nexpect-title nope");
    assert_eq!(code, Some(1));
    assert!(message.contains("line 3"), "{message}");
    assert_eq!(status("dance").0, Some(2));
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn nothing_is_kept_unless_asked() {
    let base = std::env::temp_dir().join(format!("lean_window-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (home, kept) = (base.join("home"), base.join("kept"));
    std::fs::create_dir_all(&home).unwrap();
    let script = base.join("script.txt");
    std::fs::write(&script, "open data:text/html,<title>Test</title>\nwait-loaded\nexpect-title Test").unwrap();
    let run = |extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_leanium-window"))
            .env("HOME", &home)
            .env_remove("XDG_DATA_HOME")
            .args(["--offscreen", "--script"])
            .arg(&script)
            .args(extra)
            .output()
            .unwrap();
        out.status.code()
    };
    let kept_at = kept.to_str().unwrap();
    assert_eq!(run(&["--incognito"]), Some(0));
    assert_eq!(run(&[]), Some(0), "a script leaves the profile of the user alone");
    assert_eq!(run(&["--incognito", "--profile", kept_at]), Some(2));
    assert!(!kept.exists());
    assert_eq!(run(&["--profile", kept_at]), Some(0));
    assert!(kept.join("layout").exists());
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
    std::fs::remove_dir_all(&base).unwrap();
}
