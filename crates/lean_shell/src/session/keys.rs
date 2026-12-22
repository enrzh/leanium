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

    /// As fields of an event, in JavaScript syntax.
    pub(crate) fn fields(&self) -> String {
        format!(
            "shiftKey:{},ctrlKey:{},altKey:{},metaKey:{}",
            self.shift, self.ctrl, self.alt, self.meta
        )
    }
}

impl Key {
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
