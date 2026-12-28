//! The page process while nobody looks at its page: it stops when the browser says so
//! or after some time, gives memory back, and tells what the user has entered before the
//! browser ends it. The other side is `page/remote/rest.rs`.

use std::time::Instant;

use lean_ipc::rest::{fits, Field, Hold, Order, Reply};
use lean_mem::MemoryPressure;
use lean_shell::relieve;
use lean_shell::session::{Command, FormValue, PageSession};

/// What the page process keeps for that.
#[derive(Default)]
pub struct Resting {
    /// Fields to fill in that are not there yet: a script may still make them.
    forms: Vec<FormValue>,
    /// The browser knows that the page has stopped.
    frozen: bool,
}

impl Resting {
    /// Does what the browser says, and returns the answer if there is one.
    pub fn hear(&mut self, session: &mut PageSession<'_>, order: Order) -> Option<Reply> {
        match order {
            Order::Freeze { force } => {
                if force || session.can_freeze() {
                    session.command(Command::Freeze, Instant::now());
                }
                self.frozen = session.is_frozen();
                if self.frozen {
                    lean_sys::release_free_memory();
                }
                Some(Reply::Frozen(self.frozen))
            }
            Order::Part => {
                let hold = session.discard_hold().map(Hold::from);
                let entered = session.form_values().into_iter().chain(self.forms.iter().cloned());
                Some(parting(hold, entered.map(Field::from).collect()))
            }
            Order::Relieve { critical } => {
                let pressure = if critical { MemoryPressure::Critical } else { MemoryPressure::Moderate };
                relieve(pressure, None, Some(session));
                None
            }
            Order::Fill(fields) => {
                self.forms = session.restore_form(fields.into_iter().map(FormValue::from).collect());
                None
            }
        }
    }

    /// The page has nothing to do: what scripts have not made by now will not come.
    /// Returns whether something was filled in.
    pub fn settle(&mut self, session: &mut PageSession<'_>) -> bool {
        let forms = std::mem::take(&mut self.forms);
        let any = !forms.is_empty();
        if any {
            session.restore_form(forms);
        }
        any
    }

    /// What the browser is told if the page has stopped by itself.
    pub fn news(&mut self, session: &PageSession<'_>) -> Option<Reply> {
        let frozen = session.is_frozen();
        let before = std::mem::replace(&mut self.frozen, frozen);
        let new = frozen && !before;
        if new {
            lean_sys::release_free_memory();
        }
        new.then_some(Reply::Frozen(true))
    }
}

/// What does not fit into a message keeps the page: it would be lost.
fn parting(hold: Option<Hold>, fields: Vec<Field>) -> Reply {
    if fits(&fields) { Reply::Parting { hold, fields } } else { Reply::Parting { hold: hold.or(Some(Hold::Edited)), fields: Vec::new() } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_ipc::rest::{State, MAX_TEXT};

    #[test]
    fn what_cannot_be_kept_keeps_the_page() {
        let field = |text: &str| Field { index: 0, name: Default::default(), state: State::Text(text.into()) };
        assert_eq!(parting(None, vec![field("a")]), Reply::Parting { hold: None, fields: vec![field("a")] });
        let long = field(&"a".repeat(MAX_TEXT + 1));
        assert_eq!(parting(None, vec![long.clone()]), Reply::Parting { hold: Some(Hold::Edited), fields: Vec::new() });
        assert_eq!(parting(Some(Hold::Playing), vec![long]), Reply::Parting { hold: Some(Hold::Playing), fields: Vec::new() });
    }
}
