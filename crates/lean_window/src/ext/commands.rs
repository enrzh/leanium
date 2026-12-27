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
    /// Of pressed ones: the letter or digit that the key at this place writes on an American
    /// keyboard. That is where a key has its digit also if it writes that with Shift only.
    pub place: Option<char>,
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

    /// Whether the user has pressed these. It is the key that counts, not what it writes with
    /// Shift or Option: a digit is a key of the upper row wherever its sign is, and a letter is
    /// where an American keyboard has it if this one has other letters, such as Greek ones.
    pub fn are(&self, pressed: &Keys) -> bool {
        let place = pressed.place.filter(|p| p.is_ascii_digit() || !pressed.key.is_ascii());
        let key = self.key == pressed.key || place.is_some_and(|p| self.key.chars().eq([p]));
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
        let keys = |ctrl, shift, meta, key: &str| Keys { ctrl, shift, meta, key: key.into(), alt: false, place: None };
        assert_eq!(of(true), [Some(keys(false, true, true, "u")), Some(keys(false, true, true, "9")), None, None]);
        assert_eq!(of(false)[0], Some(keys(true, true, false, "y")));
        let nine = of(true).swap_remove(1).unwrap();
        assert!(nine.are(&nine) && !nine.are(&keys(false, false, true, "9")) && !nine.are(&keys(false, true, true, "(")));
        // The key of the nine writes something else on a French keyboard, and with Shift on all.
        let at = |place, key: &str| Keys { place: Some(place), ..keys(false, true, true, key) };
        assert!(nine.are(&at('9', "\u{e7}")) && nine.are(&at('9', "(")) && !nine.are(&at('8', "(")));
        // A letter counts by what is on the key, if that is a letter that the shortcut can have.
        let u = of(true).swap_remove(0).unwrap();
        assert!(u.are(&at('u', "\u{3b8}")) && u.are(&at('f', "u")) && !u.are(&at('u', "g")));
        assert!(Keys::parse("Ctrl+A+B", true).is_none() && Keys::parse("Ctrl", true).is_none());
    }
}
