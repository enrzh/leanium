//! Keys, independent of the window system, and what script calls them.

/// A key.
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    /// Text, as the keyboard layout gives it. Space is `" "`.
    Text(String),
    /// Return.
    Enter,
    /// Escape.
    Escape,
    /// Tab.
    Tab,
    /// Deletes backwards.
    Backspace,
    /// Deletes forwards.
    Delete,
    /// Arrow.
    Left,
    /// Arrow.
    Right,
    /// Arrow.
    Up,
    /// Arrow.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Function key.
    F(u8),
    /// Shift, on its own.
    Shift,
    /// Control.
    Control,
    /// Alt or Option.
    Alt,
    /// Command or Super.
    Meta,
}

/// Modifier keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub ctrl: bool,
    /// Alt or Option.
    pub alt: bool,
    /// Command or Super.
    pub meta: bool,
}

impl Mods {
    /// The modifier of shortcuts: Command on macOS, Control elsewhere.
    pub fn primary(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.meta
        } else {
            self.ctrl
        }
    }

    /// The modifier that makes arrows move by words.
    pub fn word(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.alt
        } else {
            self.ctrl
        }
    }
}

impl From<Mods> for lean_js::Modifiers {
    fn from(m: Mods) -> lean_js::Modifiers {
        lean_js::Modifiers { ctrl: m.ctrl, shift: m.shift, alt: m.alt, meta: m.meta }
    }
}

impl Key {
    /// Whether it does nothing by itself.
    pub fn is_modifier(&self) -> bool {
        matches!(self, Key::Shift | Key::Control | Key::Alt | Key::Meta)
    }

    /// The modifiers in the event for this key, which it is one of when it goes
    /// down, and none when it goes up.
    pub(crate) fn mods_with(&self, mods: Mods, down: bool) -> Mods {
        match self {
            Key::Shift => Mods { shift: down, ..mods },
            Key::Control => Mods { ctrl: down, ..mods },
            Key::Alt => Mods { alt: down, ..mods },
            Key::Meta => Mods { meta: down, ..mods },
            _ => mods,
        }
    }

    /// `key`, `code` and `keyCode` after the UI Events specification. The code
    /// is that of a US keyboard, as only the text of a key is known.
    pub(crate) fn names(&self) -> (String, String, u32) {
        let named = |name: &str, code: u32| (name.to_owned(), name.to_owned(), code);
        match self {
            Key::Enter => named("Enter", 13),
            Key::Escape => named("Escape", 27),
            Key::Tab => named("Tab", 9),
            Key::Backspace => named("Backspace", 8),
            Key::Delete => named("Delete", 46),
            Key::Left => named("ArrowLeft", 37),
            Key::Up => named("ArrowUp", 38),
            Key::Right => named("ArrowRight", 39),
            Key::Down => named("ArrowDown", 40),
            Key::Home => named("Home", 36),
            Key::End => named("End", 35),
            Key::PageUp => named("PageUp", 33),
            Key::PageDown => named("PageDown", 34),
            Key::Shift => ("Shift".into(), "ShiftLeft".into(), 16),
            Key::Control => ("Control".into(), "ControlLeft".into(), 17),
            Key::Alt => ("Alt".into(), "AltLeft".into(), 18),
            Key::Meta => ("Meta".into(), "MetaLeft".into(), 91),
            Key::F(n) => named(&format!("F{n}"), 111 + u32::from(*n)),
            Key::Text(t) => {
                let c = t.chars().next().unwrap_or(' ');
                let upper = c.to_ascii_uppercase();
                let (code, number) = match c {
                    'a'..='z' | 'A'..='Z' => (format!("Key{upper}"), u32::from(upper)),
                    '0'..='9' => (format!("Digit{c}"), u32::from(c)),
                    ' ' => ("Space".into(), 32),
                    ';' => ("Semicolon".into(), 186),
                    '=' => ("Equal".into(), 187),
                    ',' => ("Comma".into(), 188),
                    '-' => ("Minus".into(), 189),
                    '.' => ("Period".into(), 190),
                    '/' => ("Slash".into(), 191),
                    _ => (String::new(), 0),
                };
                (t.clone(), code, number)
            }
        }
    }
}
