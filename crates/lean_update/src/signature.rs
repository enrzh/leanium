//! Who has signed an app, as the system sees it. Nothing of the app is run for that.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::place::version_of;
use crate::Version;

/// The programs of the app and where they are in its `Contents`, the window first, as
/// `tools/make-app` lays them out. They belong together: all are there, and all are signed by
/// the same team.
pub const PROGRAMS: [&str; 7] = [
    "MacOS/leanium-window",
    "MacOS/leanium-watch",
    "MacOS/leanium-page",
    "MacOS/leanium-gpu",
    "Helpers/leanium-decode",
    "Helpers/leanium-call",
    "Helpers/leanium-translate",
];
const IDENTIFIER: &str = "de.aiity.leanium";
/// All that the system checks of an app may take so long. Whoever waits for a swap waits
/// longer than that.
pub const PATIENCE: Duration = Duration::from_secs(120);

/// What the system is to find in a signature: a Developer ID of this team, given out by Apple.
fn requirement(team: &str, identifier: Option<&str>) -> String {
    let own = identifier.map(|i| format!(" and identifier \"{i}\"")).unwrap_or_default();
    // The two numbers mark the certificates for Developer ID.
    format!(
        "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and \
         certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = \"{team}\"{own}"
    )
}

fn is_signed(path: &Path, requirement: &str, until: Instant) -> bool {
    let mut check = Command::new("/usr/bin/codesign");
    check.args(["--verify", "--deep", "--strict"]).arg(format!("-R={requirement}")).arg(path);
    check.env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let Ok(mut child) = check.spawn() else { return false };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Checks that the app is whole, of this version, and signed by the team.
///
/// # Errors
///
/// What is wrong with it, for the user.
pub fn check(app: &Path, version: Version, team: &str) -> Result<(), String> {
    is_whole(app, version)?;
    let until = Instant::now() + PATIENCE;
    // The team gets into the text of the requirement.
    let good = crate::is_team(team)
        && is_signed(app, &requirement(team, Some(IDENTIFIER)), until)
        && PROGRAMS.iter().all(|p| is_signed(&app.join("Contents").join(p), &requirement(team, None), until));
    good.then_some(()).ok_or_else(|| "The new version is not signed by the makers of Leanium".into())
}

/// Checks all of that but the signature.
///
/// # Errors
///
/// What is wrong with it.
pub fn is_whole(app: &Path, version: Version) -> Result<(), String> {
    let has = |p: &&str| std::fs::symlink_metadata(app.join("Contents").join(p)).is_ok_and(|m| m.is_file());
    if !PROGRAMS.iter().all(|p| has(&p)) {
        return Err("The new version is not complete".into());
    }
    if version_of(app) != Some(version) {
        return Err("The new version is another one than the list says".into());
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::testing::{make_app, Folder};

    #[test]
    fn who_has_signed_is_known() {
        let is_signed = |path: &Path, requirement: &str| super::is_signed(path, requirement, Instant::now() + PATIENCE);
        // Something that is on every Mac: it is good, but not ours.
        let program = Path::new("/usr/bin/true");
        assert!(is_signed(program, "anchor apple"));
        assert!(!is_signed(program, "anchor apple and identifier \"de.aiity.leanium\""));
        assert!(!is_signed(program, &requirement("ABCDE12345", None)));
        assert!(!is_signed(Path::new("/nowhere"), "anchor apple"));
        // The requirement can be read: turned around, it holds.
        assert!(is_signed(program, &format!("!({})", requirement("ABCDE12345", Some(IDENTIFIER)))));
    }

    #[test]
    fn an_app_without_a_team_is_refused() {
        let dir = Folder::new("signature");
        let (app, version) = (dir.join("Leanium.app"), Version([0, 0, 2]));
        make_app(&app, version);
        assert_eq!(is_whole(&app, version), Ok(()));
        assert!(check(&app, version, "ABCDE12345").is_err());
        assert!(check(&app, version, "\" or true").is_err());
        assert!(is_whole(&app, Version([0, 0, 3])).is_err());
        let translator = app.join("Contents/Helpers/leanium-translate");
        let apart = app.join("Contents/MacOS/leanium-translate");
        std::fs::rename(&translator, &apart).unwrap();
        assert!(is_whole(&app, version).is_err());
        std::fs::rename(&apart, &translator).unwrap();
        // The decoder is not where the others are.
        let (right, wrong) = (app.join("Contents/Helpers/leanium-decode"), app.join("Contents/MacOS/leanium-decode"));
        std::fs::rename(&right, &wrong).unwrap();
        assert!(is_whole(&app, version).is_err());
        std::fs::rename(&wrong, &right).unwrap();
        assert_eq!(is_whole(&app, version), Ok(()));
        // One program too few, or a link in its place.
        let page = app.join("Contents/MacOS/leanium-page");
        std::fs::remove_file(&page).unwrap();
        assert!(is_whole(&app, version).is_err());
        std::os::unix::fs::symlink("/usr/bin/true", &page).unwrap();
        assert!(is_whole(&app, version).is_err());
    }
}

#[test]
fn signing_instructions_name_the_helpers_outside_macos() {
    let instructions = include_str!("../../../tools/UPDATES.md");
    for path in PROGRAMS.iter().filter(|p| p.starts_with("Helpers/")) {
        assert!(instructions.contains(&format!("Contents/{path}")), "{path}");
    }
}
