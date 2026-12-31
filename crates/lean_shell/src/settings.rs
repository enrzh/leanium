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

/// Browser identity for the next client. Older profiles use Leanium.
pub fn user_agent(text: &str) -> lean_net::UserAgent {
    let mut lines = text.lines();
    if lines.next() != Some(HEAD) {
        return lean_net::UserAgent::default();
    }
    lines.rev().find_map(|line| line.strip_prefix("user-agent "))
        .and_then(lean_net::UserAgent::parse).unwrap_or_default()
}
