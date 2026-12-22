//! Keys, and their names in scripts.

pub use lean_shell::session::{Key, Mods};

/// Parses a key as scripts write it: `PageDown`, `cmd+l`, `shift+Space`.
/// `cmd` and `primary` stand for the shortcut modifier of the platform.
pub fn parse_key(text: &str) -> Option<(Key, Mods)> {
    let mut mods = Mods::default();
    let mut rest = text.trim();
    while let Some((m, r)) = rest
        .split_once('+')
        .filter(|(m, r)| !m.is_empty() && !r.is_empty())
    {
        match m.to_ascii_lowercase().as_str() {
            "shift" => mods.shift = true,
            "ctrl" => mods.ctrl = true,
            "alt" => mods.alt = true,
            "cmd" | "primary" if cfg!(target_os = "macos") => mods.meta = true,
            "cmd" | "primary" => mods.ctrl = true,
            _ => return None,
        }
        rest = r;
    }
    let lower = rest.to_ascii_lowercase();
    let key = match lower.as_str() {
        "enter" | "return" => Key::Enter,
        "escape" | "esc" => Key::Escape,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "left" => Key::Left,
        "right" => Key::Right,
        "up" => Key::Up,
        "down" => Key::Down,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "space" => Key::Text(" ".into()),
        _ if rest.chars().count() == 1 => Key::Text(rest.into()),
        _ => Key::F(
            lower
                .strip_prefix('f')?
                .parse()
                .ok()
                .filter(|n| (1..=24).contains(n))?,
        ),
    };
    Some((key, mods))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names() {
        assert_eq!(
            parse_key("PageDown"),
            Some((Key::PageDown, Mods::default()))
        );
        let (k, m) = parse_key("cmd+shift+L").unwrap();
        assert_eq!(k, Key::Text("L".into()));
        assert!(m.primary() && m.shift);
        assert_eq!(parse_key("+").unwrap().0, Key::Text("+".into()));
        assert_eq!(parse_key("F12").unwrap().0, Key::F(12));
        assert_eq!(parse_key("space").unwrap().0, Key::Text(" ".into()));
        assert!(
            parse_key("hyper+x").is_none() && parse_key("foo").is_none() && parse_key("").is_none()
        );
    }
}
