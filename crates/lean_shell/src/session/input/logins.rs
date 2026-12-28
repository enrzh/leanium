//! Logins: a name and a password that the user has sent somewhere, and the field that
//! saved ones could go into. What is saved, and whether to ask, is up to the browser; the
//! page, and this session, never learn whether there is anything.
//!
//! Embedded documents may request saved logins through same-origin parents.

use lean_ipc::secret::{Secret, MAX_NAME, MAX_PASSWORD};

use super::*;

mod addresses;
mod buttons;
mod fresh;

pub use fresh::NewPassword;

/// So long after the user has sent a form by script its field may still go away.
const WAITS: Duration = Duration::from_secs(60);
/// Fields that are looked at if they belong to no form.
const MOST_FIELDS: usize = 200;

/// A name and a password that were sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    /// The origin of the document, `null` if it has none.
    pub origin: String,
    /// The name, which may be empty.
    pub name: String,
    /// The password.
    pub password: Secret,
}

/// The field of a login form that the user is in.
#[derive(Clone, Debug, PartialEq)]
pub struct LoginField {
    /// The origin of the document, `null` if it has none.
    pub origin: String,
    /// Another one each time the user comes to such a field.
    pub number: u32,
    /// Where it is: on the page, or in the viewport.
    pub rect: Rect,
    /// It does not scroll with the page.
    pub fixed: bool,
    /// The user has come there by a click or Tab. If not, script has led him there, who may
    /// be about something else.
    pub led: bool,
}

#[derive(Default)]
pub(in crate::session) struct Logins {
    /// The field that was looked at last, and whether it is one of a login form.
    looked: Option<NodeId>,
    pair: Option<(Option<NodeId>, NodeId)>,
    frame: Option<(NodeId, u64, LoginField)>,
    number: u32,
    told: Option<LoginField>,
    address: Option<addresses::Target>,
    told_address: Option<LoginField>,
    edited: Vec<NodeId>,
    /// The field that was looked at last is for a new password, also in others with it.
    fresh: Option<fresh::Fresh>,
    told_new: Option<NewPassword>,
    /// The field for a password that the user has typed into, or had filled.
    typed: Option<NodeId>,
    /// What was in the form when the user has sent it, or seemed to. If the field goes
    /// away, that was it.
    sent: Option<(NodeId, Login, Instant)>,
}

impl Logins {
    // A blur and a new focus can happen within one script turn.
    pub(super) fn left_field(&mut self) {
        self.looked = None;
        self.frame = None;
        self.pair = None;
        self.fresh = None;
        self.address = None;
    }
}

/// Whether `autocomplete` has a word that is meant.
fn is_for(d: &Document, node: NodeId, meant: impl Fn(&str) -> bool) -> bool {
    d.attr_by_name(node, "autocomplete").is_some_and(|v| v.split_ascii_whitespace().any(|w| meant(&w.to_ascii_lowercase())))
}

fn is_new(d: &Document, node: NodeId) -> bool {
    is_for(d, node, |w| w == "new-password")
}

/// It is for a number of a card or a code, which looks like a password.
fn is_other(d: &Document, node: NodeId) -> bool {
    is_for(d, node, |w| w == "one-time-code" || w.starts_with("cc-"))
}

fn is_password(d: &Document, node: NodeId) -> bool {
    forms::text_kind(d, node) == Some(TextKind::Password) && !is_other(d, node)
}

fn is_name(d: &Document, node: NodeId) -> bool {
    matches!(forms::input_type(d, node).as_deref(), Some("text" | "email" | "tel")) && !is_other(d, node)
}

fn is_writable(d: &Document, node: NodeId) -> bool {
    d.attr_by_name(node, "readonly").is_none() && !forms::is_disabled(d, node)
}

/// The fields that belong together with this one, in document order.
fn fields(d: &Document, node: NodeId) -> Vec<NodeId> {
    match forms::form_of(d, node) {
        Some(form) => forms::controls(d, form),
        None => {
            let all = d.descendants(forms::tree_of(d, node)).filter(|&n| forms::input_type(d, n).is_some());
            all.filter(|&n| forms::form_of(d, n).is_none()).take(MOST_FIELDS).collect()
        }
    }
}

/// The field for the name that goes with a password: before it, and the one that says so
/// if any does.
fn name_for(d: &Document, all: &[NodeId], password: NodeId) -> Option<NodeId> {
    let before = all.iter().take_while(|n| **n != password).copied();
    let names: Vec<NodeId> = before.filter(|&n| is_name(d, n)).collect();
    let says = |word: &'static str| names.iter().rfind(|&&n| is_for(d, n, |w| w == word)).copied();
    says("username").or_else(|| says("email")).or_else(|| names.last().copied())
}

/// The fields for name and password if a saved login can go into this one.
fn login_of(d: &Document, node: NodeId) -> Option<(Option<NodeId>, NodeId)> {
    let fits = |n: NodeId| is_password(d, n) && !is_new(d, n) && is_writable(d, n);
    let all = fields(d, node);
    let password = if fits(node) { node } else { all.iter().copied().find(|&n| fits(n))? };
    let name = name_for(d, &all, password);
    (node == password || name == Some(node)).then_some((name, password))
}

/// The field with the password that the user has with this site from now on. `None` if
/// nobody can tell: also if he has repeated a new one and it is not the same.
fn sent_in(d: &Document, all: &[NodeId]) -> Option<NodeId> {
    // The same one twice is new. Of three the first is the old one.
    let by_place = |of: &[NodeId]| {
        let (new, repeated) = match *of {
            [only] => return Some(only),
            [new, repeated] | [_, new, repeated] => (new, repeated),
            _ => return None,
        };
        (d.current_value(new) == d.current_value(repeated)).then_some(new)
    };
    let is_given = |n: NodeId| d.current_value(n).is_some_and(|v| !v.is_empty());
    let all: Vec<NodeId> = all.iter().copied().filter(|&n| is_password(d, n) && !forms::is_disabled(d, n)).collect();
    let given: Vec<NodeId> = all.iter().copied().filter(|&n| is_given(n)).collect();
    // From the first that says it is new. One that is left empty there is a repetition that
    // is not the same.
    let is_old = |n: NodeId| is_for(d, n, |w| w == "current-password");
    let new: Vec<NodeId> = all.iter().copied().skip_while(|&n| !is_new(d, n)).filter(|&n| !is_old(n)).collect();
    if !new.iter().any(|&n| is_given(n)) || new.len() == 1 && given.len() > 2 {
        return by_place(&given);
    }
    by_place(&new).filter(|&n| is_given(n))
}

impl PageSession<'_> {
    /// What is in the form of a field.
    fn login_in(&self, all: &[NodeId]) -> Option<Login> {
        let origin = self.security.origin().to_string();
        self.engine.doc(|d| {
            let field = sent_in(d, all)?;
            let password = Secret::new(d.current_value(field)?);
            let name = name_for(d, all, all.iter().copied().find(|&n| is_password(d, n))?);
            let name = name.map(|n| forms::value(d, n).trim().to_owned()).unwrap_or_default();
            let short = name.len() <= MAX_NAME && password.expose().len() <= MAX_PASSWORD;
            short.then_some(Login { origin, name, password })
        })
    }

    /// The user has changed the text of a field.
    pub(super) fn login_typed(&mut self, field: NodeId, kind: TextKind) {
        let edited = &mut self.input.logins.edited;
        if kind != TextKind::Password && edited.len() < MOST_FIELDS && !edited.contains(&field) {
            edited.push(field);
        }
        if kind == TextKind::Password {
            // What was sent before was not taken.
            self.input.logins.sent = None;
            self.input.logins.typed = Some(field);
        }
    }

    /// A form is sent, by a button if there is one.
    pub(super) fn login_sent(&mut self, form: NodeId, by: Option<NodeId>) {
        if self.is_framed() {
            return;
        }
        // Enter in a field presses the first button, whatever that is; then it is known by now.
        if self.input.logins.sent.is_none() && by.is_some_and(|b| self.engine.doc(|d| buttons::is_other(d, b))) {
            return;
        }
        let all = self.engine.doc(|d| forms::controls(d, form));
        if let Some(login) = self.login_in(&all) {
            (self.input.logins.sent, self.input.logins.typed) = (None, None);
            self.updates.push(Update::Login(login));
        }
    }

    /// Before the page gets a command: Enter, or a click on a button, may be what sends a
    /// login by script, which can empty the fields right away. After any other button nothing
    /// is sent: what goes away then was given up.
    pub(in crate::session) fn before_login(&mut self, command: &Command, now: Instant) {
        let Some(field) = self.input.logins.typed.filter(|_| !self.is_framed()) else { return };
        let (at, enters) = match command {
            Command::Key { key: Key::Enter, down: true, .. } => (self.input.focus, true),
            Command::Key { key: Key::Text(t), down: true, .. } if t == " " => (self.input.focus, false),
            Command::Mouse { kind: MouseKind::Up(0), point, .. } => (self.hit(*point).map(|h| h.node), false),
            _ => return,
        };
        let Some(at) = at else { return };
        if !self.engine.doc(|d| d.is_alive(field) && connected(d, field)) {
            // It may have gone just now, after what has sent it.
            if self.input.logins.sent.is_none() {
                self.input.logins.typed = None;
            }
            return;
        }
        let (all, sends) = self.engine.doc(|d| {
            let all = fields(d, field);
            let button = std::iter::once(at).chain(around(d, at)).find(|&n| buttons::is_button(d, n));
            let sends = match button {
                Some(button) => Some(buttons::sends(d, button, field)),
                None => (enters && all.contains(&at) && forms::text_kind(d, at) != Some(TextKind::Area)).then_some(true),
            };
            (all, sends)
        });
        match sends {
            Some(true) => self.input.logins.sent = self.login_in(&all).map(|login| (field, login, now)),
            Some(false) => self.input.logins.sent = None,
            None => {}
        }
    }

    /// Before the browser gets the updates: tells it of a login whose field is gone, and
    /// where the user is.
    pub(in crate::session) fn follow_logins(&mut self) {
        if self.frozen || self.is_gone() {
            self.input.logins.sent = None;
            return;
        }
        if let Some((field, at)) = self.input.logins.sent.as_ref().map(|s| (s.0, s.2)) {
            let late = at.elapsed() > WAITS;
            if late || self.leaves() || self.is_away(field) {
                self.input.logins.typed = None;
                let sent = self.input.logins.sent.take().filter(|_| !late);
                self.updates.extend(sent.map(|s| Update::Login(s.1)));
            }
        }
        let field = self.login_field().or_else(|| self.in_frame());
        if field != self.input.logins.told {
            self.input.logins.told.clone_from(&field);
            self.updates.push(Update::LoginField(field));
        }
        if self.is_framed() {
            return;
        }
        let address = self.input.logins.address.as_ref().and_then(|a| self.place_of_login(a.node));
        if address != self.input.logins.told_address {
            self.input.logins.told_address.clone_from(&address);
            self.updates.push(Update::AddressField(address));
        }
        let new = self.new_field();
        if new != self.input.logins.told_new {
            self.input.logins.told_new.clone_from(&new);
            self.updates.push(Update::NewPassword(new.map(Box::new)));
        }
    }

    /// Whether script leads the tab elsewhere right now.
    fn leaves(&self) -> bool {
        self.updates.iter().any(|u| matches!(u, Update::Navigate { new_tab: false, .. } | Update::Reload(_)))
    }

    /// Whether a field is not to be seen any more.
    fn is_away(&self, field: NodeId) -> bool {
        let v = self.view.borrow();
        self.engine.doc(|d| {
            // Without styles nobody knows.
            !d.is_alive(field) || !connected(d, field) || v.styles.as_ref().is_some_and(|s| !displayed(d, s, field))
        })
    }

    /// The field of a login form that has the keyboard.
    fn login_field(&mut self) -> Option<LoginField> {
        let focus = self.input.edit.as_ref().map(|e| e.node);
        let top = !self.is_framed();
        let l = &mut self.input.logins;
        if focus != l.looked {
            l.looked = focus;
            // The whole form is only looked at once.
            l.pair = focus.and_then(|n| self.engine.doc(|d| {
                (forms::text_kind(d, n) != Some(TextKind::Area)).then(|| login_of(d, n)).flatten()
            }));
            l.fresh = focus.filter(|_| top).and_then(|n| self.engine.doc(|d| fresh::fresh_in(d, n)));
            l.address = focus.filter(|_| top && l.pair.is_none() && l.fresh.is_none()).and_then(|n| self.engine.doc(|d| addresses::target(d, n)));
            l.number = l.number.wrapping_add(u32::from(l.pair.is_some() || l.fresh.is_some() || l.address.is_some()));
        }
        let field = focus.filter(|_| l.pair.is_some())?;
        self.place_of_login(field)
    }

    /// The same for a new password. The field was looked at before, by
    /// [`login_field`](Self::login_field).
    fn new_field(&self) -> Option<NewPassword> {
        let (field, fresh) = (self.input.logins.looked?, self.input.logins.fresh.as_ref()?);
        Some(NewPassword { field: self.place_of_login(field)?, sure: fresh.sure, rules: fresh.rules.clone() })
    }

    fn place_of_login(&self, field: NodeId) -> Option<LoginField> {
        let (rect, fixed) = self.rect_of(field)?;
        Some(LoginField { origin: self.security.origin().to_string(), number: self.input.logins.number, rect, fixed, led: self.input.led })
    }

    /// Each parent issues its own field number. Siblings and successive documents
    /// can all have a field numbered one.
    pub(in crate::session) fn frame_login(&mut self, node: NodeId, document: u64, field: Option<LoginField>) {
        if self.input.focus != Some(node) || self.services.borrow().frames.document(node) != Some(document) {
            return;
        }
        let origin = self.security.origin();
        let field = field.filter(|f| !origin.is_opaque() && f.origin == origin.to_string());
        let l = &mut self.input.logins;
        if let Some(f) = &field {
            if !l.frame.as_ref().is_some_and(|(n, d, old)| (*n, *d, old.number) == (node, document, f.number)) {
                l.number = l.number.wrapping_add(1);
            }
        }
        l.frame = field.map(|f| (node, document, f));
    }

    fn in_frame(&self) -> Option<LoginField> {
        let l = &self.input.logins;
        let (node, document, field) = l.frame.as_ref()?;
        if self.input.focus != Some(*node) || self.services.borrow().frames.document(*node) != Some(*document) {
            return None;
        }
        let area = self.frame_area(*node)?;
        let mut f = field.clone();
        let r = &mut f.rect;
        let right = r.right().min(area.width);
        let bottom = r.bottom().min(area.height);
        r.x = r.x.max(0.0);
        r.y = r.y.max(0.0);
        if right <= r.x || bottom <= r.y {
            return None;
        }
        f.fixed = self.rect_of(*node)?.1;
        let (dx, dy) = if f.fixed { (0.0, 0.0) } else { self.view.borrow().scroll };
        *r = Rect::new(area.x + dx + r.x, area.y + dy + r.y, right - r.x, bottom - r.y);
        f.number = l.number;
        Some(f)
    }

    /// The user has released a login for the field with this number. It is for that field
    /// only, once, and only while the user is still there.
    pub(in crate::session) fn fill_login(&mut self, number: u32, name: &str, password: &Secret) {
        if self.input.logins.number != number || self.leaves() || self.is_gone() {
            return;
        }
        if self.in_frame().is_some() {
            if let Some((node, document, f)) = self.input.logins.frame.take() {
                let fill = Command::Fill { field: f.number, name: name.to_owned(), password: password.clone() };
                self.order(node, crate::frames::Order::Login(document, fill));
            }
            return;
        }
        let Some(focus) = self.input.edit.as_ref().map(|e| e.node) else { return };
        let l = &mut self.input.logins;
        if Some(focus) != l.looked {
            return;
        }
        let Some(pair @ (user, field)) = l.pair.take() else { return };
        let valid = |d: &Document| d.is_alive(focus) && connected(d, focus) && login_of(d, focus) == Some(pair);
        if !self.engine.doc(valid) || self.is_away(field) {
            return;
        }
        if let Some(user) = user.filter(|&n| !name.is_empty() && self.engine.doc(|d| is_writable(d, n))) {
            self.put_in(user, name);
        }
        // Script has heard of the name and may have changed the form.
        if !self.leaves() && !self.is_gone() && self.input.logins.looked == Some(focus)
            && self.input.edit.as_ref().is_some_and(|e| e.node == focus)
            && self.engine.doc(valid) && !self.is_away(field) {
            self.put_in(field, password.expose());
            (self.input.logins.sent, self.input.logins.typed) = (None, Some(field));
        }
    }

    /// Changes the text of a field, for which script gets the events of typing.
    fn put_in(&mut self, node: NodeId, text: &str) {
        self.remember(node);
        self.set_value(node, Some(text));
        let edited = self.input.edit.as_ref().is_some_and(|e| e.node == node);
        self.sync_edit();
        self.fire(node, "input", EventData::Input { input_type: "insertReplacementText".into(), data: None, is_composing: false });
        if edited {
            self.sync_edit();
            self.report_change();
        } else {
            self.fire_plain(node, "change", true);
            self.judge(&[node]);
        }
    }
}
