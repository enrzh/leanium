//! `configure_allocator` restarts the process, so it is tried on a child: this
//! very test program, asked to run only the test that plays the child.
#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
#[ignore = "run by the other test"]
fn child() {
    println!("start {}", std::process::id());
    lean_sys::configure_allocator();
    println!("on with {:?}", std::env::var("MallocSpaceEfficient"));
}

#[test]
fn restarts_once_unless_the_user_decided() {
    let run = |setting: Option<&str>| {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["child", "--exact", "--ignored", "--nocapture"]);
        c.env_remove("MallocSpaceEfficient");
        c.envs(setting.map(|v| ("MallocSpaceEfficient", v)));
        let out = c.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let out = run(None);
    assert_eq!(out.matches("start ").count(), 2, "{out}");
    assert!(out.contains("on with Ok(\"1\")"), "{out}");
    let out = run(Some("0"));
    assert_eq!(out.matches("start ").count(), 1, "{out}");
    assert!(out.contains("on with Ok(\"0\")"), "{out}");
}
