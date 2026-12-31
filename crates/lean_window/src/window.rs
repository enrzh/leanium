//! The interactive browser.
#![forbid(unsafe_code)]

include!("main.rs");

mod local_agent;

#[derive(Default)]
struct Controls {
    enabled: bool,
    session: Option<local_agent::Session>,
}

impl Mode for Controls {
    fn help() -> String {
        format!("{USAGE}\n  --local-agent       isolated stdin/stdout session on built-in sample pages only (use alone)")
    }

    fn option(&mut self, arg: &str, _: impl FnMut() -> Result<String, String>) -> Result<(), String> {
        if arg != "--local-agent" { return Err(format!("unknown option {arg}")); }
        self.enabled = true;
        Ok(())
    }

    fn validate(all: &[String]) -> Result<(), String> {
        if all.len() != 1 && all.iter().any(|arg| arg == "--local-agent") {
            return Err("--local-agent must be used alone".into());
        }
        Ok(())
    }

    fn local_agent(&self) -> bool { self.enabled }

    fn prepare(a: &mut Args, own: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
        if !a.controls.enabled { return Ok(own); }
        a.options.local_only = true;
        a.options.load_images = false;
        a.options.webgl = false;
        Ok(None)
    }

    fn start(a: &mut Args) -> Option<Result<(), String>> {
        if a.controls.enabled {
            lean_window::keep_inside();
            match local_agent::Session::start() {
                Ok(session) => a.controls.session = Some(session),
                Err(e) => return Some(Err(e)),
            }
        }
        None
    }

    fn tick(&mut self, o: &mut Open, _: Option<f32>, now: &mut Instant, wake: &mut Option<Instant>) -> Result<bool, String> {
        let Some(session) = &mut self.session else { return Ok(true) };
        let next = *now + Duration::from_millis(20);
        *wake = Some(wake.map_or(next, |at| at.min(next)));
        session.tick(&mut o.browser, *now)
    }
}

#[test]
fn the_browser_has_no_test_controls() {
    let mut leaks = Vec::new();
    for flag in ["--script", "--offscreen", "--stand-ins", "--recover"] {
        let error = parse_args(&[flag.into(), "unused".into()]).err();
        if error != Some(format!("unknown option {flag}")) {
            leaks.push(format!("{flag} parsed: {error:?}"));
        }
        if Controls::help().contains(flag) {
            leaks.push(format!("{flag} in help"));
        }
    }
    if Controls::help().contains("script") {
        leaks.push("script instructions in help".into());
    }
    assert!(leaks.is_empty(), "{leaks:?}");
    for help in ["--help", "-h"] {
        assert_eq!(parse_args(&[help.into()]).err(), Some(String::new()));
    }
}

#[test]
fn a_recovered_browser_restarts_itself_with_its_options() {
    let a = parse_args(&[ARGUMENT.into(), "--incognito".into(), "about:blank".into()]).unwrap();
    assert!(a.recovered && a.incognito);
    let recovery = a.options.recovery.unwrap();
    let own = std::env::current_exe().unwrap();
    assert_eq!(recovery.window, own);
    assert_eq!(recovery.watcher, own.with_file_name(WATCHER));
    assert_eq!(recovery.args, [OsString::from("--incognito")]);
}

#[test]
fn local_agent_requires_an_exclusive_opt_in() {
    let a = parse_args(&["--local-agent".into()]).unwrap();
    assert!(a.options.local_only && a.options.recovery.is_none());
    assert!(a.options.pasteboard.is_none() && a.options.network.is_none() && a.options.downloads.is_none());
    assert!(open_profile(&a).unwrap().is_none());
    for flag in ["--profile", "--incognito", "--script", "--stand-ins", "--local-only", "--local-agent", "about:blank"] {
        assert!(parse_args(&["--local-agent".into(), flag.into(), "unused".into()]).is_err());
    }
    for option in ["--profile", "--size", "--scale", "--search-url", "--incognito", "about:blank"] {
        assert!(parse_args(&[option.into(), "--local-agent".into()]).is_err());
    }
    assert!(parse_args(&["--profile".into(), "--local-agent".into()]).is_err());
    assert!(parse_args(&[]).unwrap().options.recovery.is_some());
}
