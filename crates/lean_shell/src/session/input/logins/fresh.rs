//! Fields for a new password. The page says so with `autocomplete=new-password`, or it can be
//! told from the form: a password that is to be repeated, or a button to sign up.

use lean_ipc::fresh::{FieldRules, MAX_RULE};

use super::buttons::{is_button, label, says, words};
use super::*;

/// What is said of a form with which one signs up, whole words in lower case.
const SIGNS_UP: &[&str] = &[
    "sign up", "signup", "register", "registration", "create account", "create an account", "create my account", "create your account",
    "new account", "join", "join now", "set password", "choose password", "new password",
    "registrieren", "registrierung", "konto erstellen", "konto anlegen", "neues konto", "neues passwort",
    "inscription", "s inscrire", "cr\u{e9}er un compte", "registrarse", "reg\u{ed}strate", "crear cuenta", "crear una cuenta",
    "registrati", "crea account", "crea un account", "cadastrar", "criar conta", "registreren", "account aanmaken",
];
const SIGNS_UP_PARTS: &[&str] = &["\u{6ce8}\u{518c}", "\u{8a3b}\u{518a}", "\u{65b0}\u{898f}\u{767b}\u{9332}", "\u{d68c}\u{c6d0}\u{ac00}\u{c785}"];

/// A field for a new password that the user is in.
#[derive(Clone, Debug, PartialEq)]
pub struct NewPassword {
    /// The field.
    pub field: LoginField,
    /// It is for a new one for sure. If not, a saved one may be meant.
    pub sure: bool,
    /// What the page says of it.
    pub rules: FieldRules,
}

/// The fields that get the new password, and what goes with them.
#[derive(Clone, Debug)]
pub(super) struct Fresh {
    pub fields: Vec<NodeId>,
    pub sure: bool,
    pub rules: FieldRules,
}

/// Whether the form of a field is one to sign up.
fn signs_up(d: &Document, node: NodeId, all: &[NodeId]) -> bool {
    let fits = |text: &str| says(&words(text), SIGNS_UP, SIGNS_UP_PARTS);
    let named = |n: NodeId, names: &[&str]| names.iter().any(|a| d.attr_by_name(n, a).is_some_and(|v| v.len() <= MAX_RULE && fits(v)));
    let mut sends = all.iter().copied().filter(|&n| is_button(d, n) && (forms::is_submit(d, n) || forms::form_of(d, n).is_none()));
    named(node, &["id", "name", "placeholder", "aria-label"])
        || forms::form_of(d, node).is_some_and(|f| named(f, &["id", "name", "class", "action", "aria-label"]))
        || sends.any(|b| fits(&label(d, b)))
}

/// The new password that belongs into this field, and into which others. `None` if it is for
/// something else, or there is something in it.
pub(super) fn fresh_in(d: &Document, node: NodeId) -> Option<Fresh> {
    let usable = |n: NodeId| is_password(d, n) && is_writable(d, n);
    if !usable(node) {
        return None;
    }
    let group = fields(d, node);
    let is_old = |n: NodeId| is_for(d, n, |w| w == "current-password");
    let has_old = group.iter().any(|&n| is_password(d, n) && is_old(n));
    let all: Vec<NodeId> = group.iter().copied().filter(|&n| usable(n) && !is_old(n)).collect();
    let said: Vec<NodeId> = all.iter().copied().skip_while(|&n| !is_new(d, n)).collect();
    // Of three the first is the old one, whatever it says.
    let (from, sure) = match (said.len(), all.len()) {
        (1 | 2, _) => (said, true),
        (3, _) => (said.get(1..)?.to_vec(), true),
        (0, 1) if has_old => (all, true),
        (0, 1) => (all, false),
        (0, 2) => (all, true),
        (0, 3) if !has_old => (all.get(1..)?.to_vec(), true),
        _ => return None,
    };
    let is_empty = |n: &NodeId| d.current_value(*n).is_none_or(str::is_empty);
    if !from.contains(&node) || !from.iter().all(is_empty) || !(sure || signs_up(d, node, &group)) {
        return None;
    }
    Some(Fresh { rules: rules_of(d, &from), fields: from, sure })
}

/// What the markup says of the password that goes into all of them.
fn rules_of(d: &Document, all: &[NodeId]) -> FieldRules {
    let number = |n: NodeId, name: &str| d.attr_by_name(n, name).and_then(|v| v.trim().parse::<u32>().ok());
    let text = |name: &str| {
        let mut said = all.iter().filter_map(|&n| d.attr_by_name(n, name));
        said.find(|v| !v.is_empty() && v.len() <= MAX_RULE).unwrap_or("").to_owned()
    };
    FieldRules {
        least: all.iter().filter_map(|&n| number(n, "minlength")).max(),
        most: all.iter().filter_map(|&n| number(n, "maxlength")).min(),
        rules: text("passwordrules"),
        pattern: text("pattern"),
    }
}

impl PageSession<'_> {
    /// The user has agreed to a new password for the field with this number. As with
    /// [`fill_login`](Self::fill_login), that counts once, and while he is there.
    pub(in crate::session) fn fill_new(&mut self, number: u32, password: &Secret) {
        let focus = self.input.edit.as_ref().map(|e| e.node);
        let l = &mut self.input.logins;
        if l.number != number || focus.is_none() || focus != l.looked {
            return;
        }
        let Some(fresh) = l.fresh.take() else { return };
        for field in fresh.fields {
            // Script has heard of the first one and may have changed the form.
            if self.engine.doc(|d| d.is_alive(field) && connected(d, field) && is_password(d, field) && is_writable(d, field)) {
                self.put_in(field, password.expose());
                (self.input.logins.sent, self.input.logins.typed) = (None, Some(field));
            }
        }
    }
}
