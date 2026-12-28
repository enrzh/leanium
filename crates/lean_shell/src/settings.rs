//! Profile settings shared by the window and the headless command line.

/// First line of the settings file.
pub const HEAD: &str = "leanium-settings 1";

/// Read the same bounded file in both programs.
pub fn read(profile: &lean_net::Profile) -> Option<Vec<u8>> {
    profile.read_own("settings", 64 << 10)
}

/// Older writers omitted the line for both an unchecked box and an untouched default.
pub fn webgl(text: &str) -> Option<bool> {
    let mut lines = text.lines();
    if lines.next() != Some(HEAD) {
        return None;
    }
    lines.rev().find_map(|line| match line {
        "webgl on" => Some(true),
        "webgl off" => Some(false),
        _ => None,
    })
}
