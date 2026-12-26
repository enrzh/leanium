//! Which button sends a login. The markup says so of the one that sends the form. Of others,
//! with which script does it, only what is on them and where they are can tell.

use super::*;
use crate::shadow::above;

/// So much of what is on a button is looked at.
const MOST_TEXT: usize = 200;
/// Elements that are looked at for one button, and buttons for one field.
const MOST_NODES: usize = 200;

/// What is on buttons that do something else, in lower case and without punctuation. Whole
/// words only.
const NO: &[&str] = &[
    "cancel", "close", "dismiss", "abort", "back", "skip", "not now", "show", "hide", "reveal", "toggle", "visibility", "eye",
    "clear", "forgot", "with google", "with apple", "with facebook", "with microsoft", "with github", "with a passkey",
    "abbrechen", "schlie\u{df}en", "schliessen", "zur\u{fc}ck", "\u{fc}berspringen", "nicht jetzt", "anzeigen", "einblenden",
    "ausblenden", "verbergen", "vergessen", "l\u{f6}schen", "mit google", "mit apple", "mit facebook", "mit microsoft", "mit github",
    "annuler", "fermer", "retour", "afficher", "masquer", "oubli\u{e9}", "cancelar", "cerrar", "volver", "mostrar", "ocultar",
    "annulla", "chiudi", "indietro", "mostra", "nascondi", "fechar", "voltar", "annuleren", "sluiten", "tonen",
];
/// The same for writing without spaces.
const NO_PARTS: &[&str] = &["\u{53d6}\u{6d88}", "\u{5173}\u{95ed}", "\u{95dc}\u{9589}", "\u{663e}\u{793a}", "\u{986f}\u{793a}", "\u{8868}\u{793a}", "\u{9589}\u{3058}\u{308b}", "\u{30ad}\u{30e3}\u{30f3}\u{30bb}\u{30eb}"];

/// What is on those that send a login. Not what leads to another form, as "register".
const YES: &[&str] = &[
    "log in", "login", "log on", "logon", "sign in", "signin", "sign on", "submit", "continue", "next", "enter", "unlock", "go", "send",
    "save", "confirm", "change password", "update password", "reset password", "set password",
    "anmelden", "einloggen", "weiter", "senden", "absenden", "best\u{e4}tigen", "speichern", "passwort \u{e4}ndern",
    "connexion", "se connecter", "continuer", "valider", "entrar", "acceder", "iniciar sesi\u{f3}n", "continuar", "accedi", "continua",
    "inloggen", "aanmelden", "verder",
];
const YES_PARTS: &[&str] = &["\u{767b}\u{5f55}", "\u{767b}\u{9304}", "\u{767b}\u{5165}", "\u{63d0}\u{4ea4}", "\u{7ee7}\u{7eed}", "\u{7e7c}\u{7e8c}", "\u{30ed}\u{30b0}\u{30a4}\u{30f3}", "\u{b85c}\u{adf8}\u{c778}"];

/// Lower case, and one space around every word.
pub(super) fn words(text: &str) -> String {
    let mut out = String::from(" ");
    for c in text.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

pub(super) fn says(words: &str, whole: &[&str], parts: &[&str]) -> bool {
    whole.iter().any(|w| words.contains(&format!(" {w} "))) || parts.iter().any(|p| words.contains(*p))
}

/// Whether an element is a button, whatever it does.
pub(super) fn is_button(d: &Document, n: NodeId) -> bool {
    d.is_html_element(n)
        && (d.tag(n) == Some(a::BUTTON)
            || matches!(forms::input_type(d, n).as_deref(), Some("submit" | "button" | "image" | "reset"))
            || d.attr_by_name(n, "role").is_some_and(|r| r.eq_ignore_ascii_case("button")))
}

/// What a button says to the user, else what the page calls it.
pub(super) fn label(d: &Document, button: NodeId) -> String {
    let mut out = String::new();
    let mut add = |text: &str| {
        out.extend(text.chars().take(MOST_TEXT));
        out.push(' ');
    };
    for n in std::iter::once(button).chain(d.descendants(button)).take(MOST_NODES) {
        if let Some(text) = d.text(n) {
            add(text);
        }
        for name in ["aria-label", "title", "alt"] {
            if let Some(text) = d.attr_by_name(n, name) {
                add(text);
            }
        }
    }
    if d.tag(button) == Some(a::INPUT) {
        add(d.attr(button, a::VALUE).unwrap_or(""));
    }
    if out.trim().is_empty() {
        for name in ["id", "name", "class"] {
            out.push_str(d.attr_by_name(button, name).unwrap_or(""));
            out.push(' ');
        }
    }
    out
}

/// Whether a button does something else for sure.
pub(super) fn is_other(d: &Document, button: NodeId) -> bool {
    if forms::is_reset(d, button) || forms::is_disabled(d, button) {
        return true;
    }
    if d.attr_by_name(button, "formmethod").is_some_and(|m| m.eq_ignore_ascii_case("dialog")) {
        return true;
    }
    // One that switches something, or opens it.
    let switches = ["aria-pressed", "aria-expanded", "aria-haspopup"].iter().any(|n| d.attr_by_name(button, n).is_some());
    let label = label(d, button);
    let cross = matches!(label.trim(), "x" | "X" | "\u{d7}" | "\u{2715}" | "\u{2716}" | "\u{2717}" | "\u{2a2f}");
    switches && !forms::is_submit(d, button) || cross || says(&words(&label), NO, NO_PARTS)
}

/// The form around a button, also if it is in a component of its own there.
fn form_around(d: &Document, button: NodeId) -> Option<NodeId> {
    let is_form = |n: &NodeId| d.is_html_element(*n) && d.tag(*n) == Some(a::FORM);
    forms::form_of(d, button).or_else(|| above(d, button).find(is_form))
}

/// Whether a button sends the login that a field belongs to, or is plausibly meant to.
pub(super) fn sends(d: &Document, button: NodeId, field: NodeId) -> bool {
    if is_other(d, button) {
        return false;
    }
    let form = forms::form_of(d, field);
    let around = form_around(d, button);
    if form.is_some() && form == around && forms::is_submit(d, button) {
        return true;
    }
    let says_so = |n: NodeId| says(&words(&label(d, n)), YES, YES_PARTS);
    if around != form {
        // One of another form is not meant, but there may be one beside the form.
        return around.is_none() && says_so(button);
    }
    if says_so(button) {
        return true;
    }
    if words(&label(d, button)).trim().is_empty() {
        return false;
    }
    // Nothing tells but that there is no better one: the last at the field.
    let candidates = |root: NodeId| -> Vec<NodeId> {
        let all = d.descendants(root).filter(|&n| is_button(d, n) && form_around(d, n) == form);
        all.take(MOST_NODES).filter(|&n| !is_other(d, n)).collect()
    };
    let near = match form {
        Some(form) => candidates(form),
        None => above(d, field).take(MOST_NODES).map(candidates).find(|c| !c.is_empty()).unwrap_or_default(),
    };
    let better = |n: NodeId| form.is_some() && forms::is_submit(d, n) || says_so(n);
    near.last() == Some(&button) && !near.iter().any(|&n| better(n))
}
