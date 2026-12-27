//! Keys that an extension wants to be told of: `commands` in its manifest.

use super::json::Json;

/// Commands of one extension.
const MOST: usize = 50;

/// Keys that are pressed together.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    /// Control.
    pub ctrl: bool,
    /// Alt or Option.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
    /// Command.
    pub meta: bool,
    /// What the other key writes in small letters, or its name such as `left`.
    pub key: String,
}

impl Keys {
    /// Reads `Ctrl+Shift+Y`. `None` if it is no shortcut that an extension may have: without
    /// Control, Alt or Command it would take away what is typed.
    pub fn parse(text: &str, is_mac: bool) -> Option<Keys> {
        let mut out = Keys::default();
        for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            match part.as_str() {
                // As in other browsers, Ctrl means Command on a Mac.
                "ctrl" if is_mac => out.meta = true,
                "ctrl" | "macctrl" => out.ctrl = true,
                "command" => out.meta = true,
                "alt" | "option" => out.alt = true,
                "shift" => out.shift = true,
                _ if !out.key.is_empty() || part.is_empty() || part.len() > 20 => return None,
                "comma" => out.key = ",".into(),
                "period" => out.key = ".".into(),
                "space" => out.key = " ".into(),
                _ => out.key = part,
            }
        }
        (!out.key.is_empty() && (out.ctrl || out.alt || out.meta)).then_some(out)
    }

    /// Whether the user has pressed these. With Shift a digit may come as the sign above it, on an
    /// American keyboard.
    pub fn are(&self, pressed: &Keys) -> bool {
        let above = |digit: &str| digit.parse::<usize>().ok().and_then(|d| ")!@#$%^&*(".get(d..=d));
        let key = self.key == pressed.key || self.shift && above(&self.key) == Some(&pressed.key);
        key && (self.ctrl, self.alt, self.shift, self.meta) == (pressed.ctrl, pressed.alt, pressed.shift, pressed.meta)
    }
}

/// A command. `_execute_action` is a click on the button.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    /// Its name in script.
    pub name: String,
    /// What it does, for the user.
    pub description: String,
    /// The keys as the extension wants them, and what they are.
    pub shortcut: String,
    /// The same, if there are any that it can have.
    pub keys: Option<Keys>,
}

/// Reads `commands` of a manifest.
pub fn parse(whole: &Json, is_mac: bool) -> Vec<Command> {
    let short = |t: Option<&Json>, most| t.and_then(Json::text).unwrap_or_default().chars().filter(|c| !c.is_control()).take(most).collect::<String>();
    let all = whole.get("commands").map(Json::members).unwrap_or_default().iter().take(MOST);
    let read = |(name, info): &(String, Json)| {
        let wanted = info.get("suggested_key");
        let shortcut = match wanted {
            Some(Json::Text(_)) => wanted,
            _ => wanted.and_then(|w| w.get(if is_mac { "mac" } else { "windows" }).or_else(|| w.get("default"))),
        };
        let shortcut = short(shortcut, 60);
        Command { name: name.chars().take(100).collect(), description: short(info.get("description"), 200), keys: Keys::parse(&shortcut, is_mac), shortcut }
    };
    all.map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_read_and_known() {
        let all = Json::parse(r#"{"commands":{"_execute_action":{"suggested_key":{"default":"Ctrl+Shift+Y","mac":"Command+Shift+U"}},"b":{"suggested_key":"Ctrl+Shift+9"},"c":{"suggested_key":{"default":"Shift+A"}},"d":{}}}"#).unwrap();
        let of = |mac| parse(&all, mac).into_iter().map(|c| c.keys).collect::<Vec<_>>();
        let keys = |ctrl, shift, meta, key: &str| Keys { ctrl, shift, meta, key: key.into(), alt: false };
        assert_eq!(of(true), [Some(keys(false, true, true, "u")), Some(keys(false, true, true, "9")), None, None]);
        assert_eq!(of(false)[0], Some(keys(true, true, false, "y")));
        let nine = of(true).swap_remove(1).unwrap();
        assert!(nine.are(&keys(false, true, true, "(")) && nine.are(&nine) && !nine.are(&keys(false, false, true, "9")) && !nine.are(&keys(false, true, true, ")")));
        assert!(Keys::parse("Ctrl+A+B", true).is_none() && Keys::parse("Ctrl", true).is_none());
    }
}
