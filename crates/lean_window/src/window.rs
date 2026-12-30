//! The interactive browser.
#![forbid(unsafe_code)]

include!("main.rs");

#[derive(Default)]
struct Controls;
impl Mode for Controls {}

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
