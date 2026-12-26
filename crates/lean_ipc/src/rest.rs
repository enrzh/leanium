//! A page that nobody looks at: it is told to stop, to give memory back, or asked
//! what would be lost if its process ended ([`Order`]). What the user has entered
//! comes with the answer ([`Reply`]) and goes to the process that shows the page
//! again.
//!
//! The browser keeps these fields without looking at them. They are what one page
//! has said, so they only ever go back to a page at the same address.

use crate::wire::{Fault, Reader, Writer};

/// Most fields of one page.
pub const MAX_FIELDS: usize = 1024;
/// Longest text of one.
pub const MAX_TEXT: usize = 64 << 10;
/// Longest tag, type, name or id.
pub const MAX_NAME: usize = 1024;
/// Most chosen lines of a list.
pub const MAX_CHOSEN: usize = 4096;
/// Longest message about all of them.
pub const MAX: usize = 512 << 10;

/// What the user has made of a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Its text.
    Text(String),
    /// Whether it is ticked.
    Checked(bool),
    /// Which lines of a list are chosen.
    Chosen(Vec<u32>),
}

/// A field that the user has changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// Which one of the document.
    pub index: u32,
    /// Tag, type, name and id, to know it again.
    pub name: [String; 4],
    /// What is in it.
    pub state: State,
}

/// Whether all of these can be sent.
pub fn fits(fields: &[Field]) -> bool {
    let size = |f: &Field| {
        let state = match &f.state {
            State::Text(text) => (text.len() <= MAX_TEXT).then_some(text.len()),
            State::Checked(_) => Some(1),
            State::Chosen(lines) => (lines.len() <= MAX_CHOSEN).then_some(lines.len() * 4),
        };
        let names = f.name.iter().all(|n| n.len() <= MAX_NAME).then(|| f.name.iter().map(String::len).sum::<usize>());
        // The number, five lengths and the kind.
        Some(state? + names? + 32)
    };
    let all = fields.iter().try_fold(16usize, |all, f| all.checked_add(size(f)?));
    fields.len() <= MAX_FIELDS && all.is_some_and(|all| all <= MAX)
}

/// From the browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// Stop until the tab is shown again. Without `force` only if that cuts nothing
    /// short.
    Freeze {
        /// Also if something is under way.
        force: bool,
    },
    /// What would be lost if the process ended now?
    Part,
    /// Give back what can be made again; all of it if memory is critical.
    Relieve {
        /// It is.
        critical: bool,
    },
    /// Fill these in, as they were.
    Fill(Vec<Field>),
}

/// Why a page is not to be dropped, as `lean_shell` calls it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Something is on its way from the network.
    Fetching,
    /// The page is about to be left.
    Leaving,
    /// The user has typed something.
    Edited,
    /// Something is heard.
    Playing,
}

/// What the page says to that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Whether it has stopped. It also says so when it did that by itself.
    Frozen(bool),
    /// The answer to [`Order::Part`].
    Parting {
        /// What keeps it.
        hold: Option<Hold>,
        /// What the user has entered.
        fields: Vec<Field>,
    },
}

fn fields_out(to: &mut Writer, fields: &[Field]) {
    to.list(fields, |to, f| {
        to.u32(f.index);
        for name in &f.name {
            to.text(name);
        }
        match &f.state {
            State::Text(text) => {
                to.u8(0);
                to.text(text);
            }
            State::Checked(on) => {
                to.u8(1);
                to.bool(*on);
            }
            State::Chosen(lines) => {
                to.u8(2);
                to.list(lines, |to, line| to.u32(*line));
            }
        }
    });
}

fn fields_in(from: &mut Reader<'_>) -> Result<Vec<Field>, Fault> {
    from.list(MAX_FIELDS, "fields", |from| {
        let index = from.u32()?;
        let mut name = <[String; 4]>::default();
        for part in &mut name {
            from.text(MAX_NAME, "name of a field")?.clone_into(part);
        }
        let state = match from.u8()? {
            0 => State::Text(from.text(MAX_TEXT, "text of a field")?.to_owned()),
            1 => State::Checked(from.bool()?),
            2 => State::Chosen(from.list(MAX_CHOSEN, "chosen lines", Reader::u32)?),
            _ => return Err(Fault::Value("field")),
        };
        Ok(Field { index, name, state })
    })
}

impl Order {
    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Order::Freeze { force } => {
                to.u8(0);
                to.bool(*force);
            }
            Order::Part => to.u8(1),
            Order::Relieve { critical } => {
                to.u8(2);
                to.bool(*critical);
            }
            Order::Fill(fields) => {
                to.u8(3);
                fields_out(to, fields);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Order, Fault> {
        match from.u8()? {
            0 => Ok(Order::Freeze { force: from.bool()? }),
            1 => Ok(Order::Part),
            2 => Ok(Order::Relieve { critical: from.bool()? }),
            3 => fields_in(from).map(Order::Fill),
            _ => Err(Fault::Value("order to rest")),
        }
    }
}

impl Reply {
    pub(crate) fn write(&self, to: &mut Writer) {
        match self {
            Reply::Frozen(yes) => {
                to.u8(0);
                to.bool(*yes);
            }
            Reply::Parting { hold, fields } => {
                to.u8(1);
                to.u8(match hold {
                    None => 0,
                    Some(Hold::Fetching) => 1,
                    Some(Hold::Leaving) => 2,
                    Some(Hold::Edited) => 3,
                    Some(Hold::Playing) => 4,
                });
                fields_out(to, fields);
            }
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Reply, Fault> {
        match from.u8()? {
            0 => Ok(Reply::Frozen(from.bool()?)),
            1 => {
                let hold = match from.u8()? {
                    0 => None,
                    1 => Some(Hold::Fetching),
                    2 => Some(Hold::Leaving),
                    3 => Some(Hold::Edited),
                    4 => Some(Hold::Playing),
                    _ => return Err(Fault::Value("hold")),
                };
                Ok(Reply::Parting { hold, fields: fields_in(from)? })
            }
            _ => Err(Fault::Value("answer of a page at rest")),
        }
    }
}
