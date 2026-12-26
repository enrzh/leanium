//! Which family the system shows a script in, asked in one process for others.
//!
//! The first question starts the font service of macOS in the process, which is 1.3 MB
//! that no other process shares. An article with links to itself in other languages asks
//! it. So a process for one page has the browser ask, see [`ask_through`].

use std::sync::OnceLock;

use fontique::{FallbackKey, Language, Script, ScriptExt};

/// Takes the tag of a script (ISO 15924) and a language (BCP 47).
type Ask = dyn Fn([u8; 4], Option<&str>) -> Option<String> + Send + Sync;

static THROUGH: OnceLock<Box<Ask>> = OnceLock::new();

/// Has this process ask `ask` from now on, and never the system. Only the first call counts.
pub fn ask_through(ask: impl Fn([u8; 4], Option<&str>) -> Option<String> + Send + Sync + 'static) {
    let _ = THROUGH.set(Box::new(ask));
}

/// The name of the family for a script, preferably for a language. `None` if there is
/// none, for what is no script, and on systems other than macOS. It may come from
/// anywhere: only the pairs that fonts are looked for by lead to a question.
pub fn fallback_family(script: [u8; 4], language: Option<&str>) -> Option<String> {
    let language = language.and_then(|l| Language::parse(l).ok());
    of_system(&FallbackKey::new(Script::from_bytes(script), language.as_ref()))
}

fn of_system(key: &FallbackKey) -> Option<String> {
    lean_sys::fallback_font(key.script().sample()?, key.locale_str())
}

/// What the system or the other process says.
#[cfg(target_os = "macos")]
pub(crate) fn find(key: &FallbackKey) -> Option<String> {
    match THROUGH.get() {
        Some(ask) => ask(key.script().to_bytes(), key.locale_str()),
        None => of_system(key),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn only_scripts_have_a_family() {
        assert_eq!(fallback_family(*b"Thai", None), lean_sys::fallback_font("ก", None));
        assert!(fallback_family(*b"Hani", Some("ja")).is_some_and(|f| f.contains("Hiragino")));
        // A language that makes no difference is no other question.
        assert_eq!(fallback_family(*b"Thai", Some("ja")), fallback_family(*b"Thai", None));
        assert_eq!(fallback_family(*b"Thai", Some("no language \0")), fallback_family(*b"Thai", None));
        assert_eq!(fallback_family([0, 255, 1, 2], None), None);
        assert_eq!(fallback_family(*b"Zzzz", None), None);
    }
}
