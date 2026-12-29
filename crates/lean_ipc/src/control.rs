//! What is the same for all helpers: how they begin, end and hold back streams.
//!
//! ```text
//! browser                          helper
//!   Welcome  ------------------->    checks the version, prepares itself,
//!                                    puts up the fence
//!            <-------------------  Ready, or Refused
//!   FromBrowser  <----------->     FromHelper
//! ```
//!
//! The browser sends nothing that comes from the network before `Ready`. That
//! the fence is up is what the helper says; it is true as long as nothing has
//! taken it over, and before that it has seen nothing that could.

#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::frame::{Message, Rule};
#[cfg(unix)]
use crate::link::{LinkError, Port, Receiver, SendError};
use crate::wire::{Fault, Reader, Writer};

/// Changes with every change of the messages.
pub const PROTOCOL: u32 = 1;
/// Kinds below this are those of this module. The messages of each kind of
/// helper begin here.
pub const FIRST_OWN: u16 = 64;
/// Longest reason in [`Answer::Refused`].
const MAX_REASON: usize = 1024;

const WELCOME: u16 = 1;
const READY: u16 = 2;
const REFUSED: u16 = 3;
const STOP: u16 = 8;
const GRANT: u16 = 9;
const CANCEL: u16 = 10;

/// What a helper is for, which decides on its fence and its messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Shows the page of a tab.
    Page,
    /// Decodes a sound, a film or pictures, see [`media`](crate::media).
    Media,
    /// Draws for WebGL with the graphics processor, see [`gl`](crate::gl).
    Gpu,
    /// Has the network of video calls, see [`call`](crate::call).
    Call,
}

impl Role {
    fn write(self, to: &mut Writer) {
        to.u8(match self {
            Role::Page => 1,
            Role::Media => 2,
            Role::Gpu => 3,
            Role::Call => 4,
        });
    }

    fn read(from: &mut Reader<'_>) -> Result<Role, Fault> {
        match from.u8()? {
            1 => Ok(Role::Page),
            2 => Ok(Role::Media),
            3 => Ok(Role::Gpu),
            4 => Ok(Role::Call),
            _ => Err(Fault::Value("role")),
        }
    }
}

/// The first message, from the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Welcome {
    /// [`PROTOCOL`].
    pub protocol: u32,
    /// Names the build. After an update the files on disk can be newer than the
    /// browser that runs.
    pub build: u64,
    /// What the helper is to be.
    pub role: Role,
    /// Its number, which no other helper has had since the browser started. All
    /// [`Numbers`](crate::Numbers) of the connection contain it.
    pub instance: u32,
}

impl Message for Welcome {
    fn kind(&self) -> u16 {
        WELCOME
    }

    fn write(&self, to: &mut Writer) {
        to.u32(self.protocol);
        to.u64(self.build);
        self.role.write(to);
        to.u32(self.instance);
    }

    fn rule(kind: u16) -> Option<Rule> {
        (kind == WELCOME).then_some(Rule::urgent(17))
    }

    fn read(_: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        Ok(Welcome { protocol: from.u32()?, build: from.u64()?, role: Role::read(from)?, instance: from.u32()? })
    }
}

/// The answer of the helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It is behind its fence and has understood [`Welcome`].
    Ready {
        /// [`PROTOCOL`].
        protocol: u32,
        /// As in [`Welcome`].
        build: u64,
    },
    /// It cannot work, for this reason, and ends.
    Refused(String),
}

impl Message for Answer {
    fn kind(&self) -> u16 {
        match self {
            Answer::Ready { .. } => READY,
            Answer::Refused(_) => REFUSED,
        }
    }

    fn write(&self, to: &mut Writer) {
        match self {
            Answer::Ready { protocol, build } => {
                to.u32(*protocol);
                to.u64(*build);
            }
            Answer::Refused(why) => to.text(why),
        }
    }

    fn rule(kind: u16) -> Option<Rule> {
        match kind {
            READY => Some(Rule::urgent(12)),
            REFUSED => Some(Rule::urgent(MAX_REASON + 4)),
            _ => None,
        }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        match kind {
            READY => Ok(Answer::Ready { protocol: from.u32()?, build: from.u64()? }),
            REFUSED => from.text(MAX_REASON, "reason").map(|why| Answer::Refused(why.to_owned())),
            _ => Err(Fault::Kind(kind)),
        }
    }
}

/// Greets a helper and waits until it is ready. If this fails, end the process.
#[cfg(unix)]
pub fn greet(port: &Port, from: &mut Receiver, welcome: &Welcome, patience: Duration) -> Result<(), LinkError> {
    greet_while(port, from, welcome, patience, || true)
}

/// The same, given up as late once `go_on` says no.
#[cfg(unix)]
pub fn greet_while(port: &Port, from: &mut Receiver, welcome: &Welcome, patience: Duration, go_on: impl FnMut() -> bool) -> Result<(), LinkError> {
    send(port, welcome)?;
    match from.next_while::<Answer>(Instant::now() + patience, go_on)?.map(|e| e.message) {
        None => Err(LinkError::Gone),
        Some(Answer::Refused(why)) => Err(LinkError::Refused(why)),
        Some(Answer::Ready { protocol, build }) if (protocol, build) == (welcome.protocol, welcome.build) => Ok(()),
        Some(Answer::Ready { .. }) => Err(Fault::Value("version").into()),
    }
}

/// The part of the helper: waits for the browser, calls `prepare`, which puts
/// up the fence, and says how that went. After an error the helper must end.
#[cfg(unix)]
pub fn begin(
    port: &Port,
    from: &mut Receiver,
    build: u64,
    prepare: impl FnOnce(&Welcome) -> Result<(), String>,
) -> Result<Welcome, LinkError> {
    let welcome = from.next::<Welcome>()?.ok_or(LinkError::Gone)?.message;
    let fits = (welcome.protocol, welcome.build) == (PROTOCOL, build);
    let done = if fits { prepare(&welcome) } else { Err("it is of another version".to_owned()) };
    match done {
        Ok(()) => {
            send(port, &Answer::Ready { protocol: PROTOCOL, build })?;
            Ok(welcome)
        }
        Err(mut why) => {
            why.truncate(why.floor_char_boundary(MAX_REASON));
            send(port, &Answer::Refused(why.clone()))?;
            // The process will end now, and what is not written with it.
            port.flush(Duration::from_secs(1));
            Err(LinkError::Refused(why))
        }
    }
}

#[cfg(unix)]
fn send<M: Message>(port: &Port, message: &M) -> Result<(), LinkError> {
    port.send(0, message).map_err(|e| match e {
        SendError::Fault(fault) => LinkError::Fault(fault),
        SendError::Full | SendError::Closed => LinkError::Gone,
    })
}

/// Messages that every helper knows, once it is ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// From the browser: finish and end. It does not wait for long.
    Stop,
    /// There is room for so much more of the stream that this is about;
    /// see [`Credit`](crate::Credit).
    Grant(u64),
    /// Nobody wants the question, or the rest of the stream, that this is about.
    Cancel,
}

impl Control {
    fn kind(self) -> u16 {
        match self {
            Control::Stop => STOP,
            Control::Grant(_) => GRANT,
            Control::Cancel => CANCEL,
        }
    }

    fn rule(kind: u16, by_helper: bool) -> Option<Rule> {
        match kind {
            STOP if !by_helper => Some(Rule::urgent(0)),
            GRANT => Some(Rule::urgent(8)),
            CANCEL => Some(Rule::urgent(0)),
            _ => None,
        }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Control, Fault> {
        match kind {
            STOP => Ok(Control::Stop),
            GRANT => from.u64().map(Control::Grant),
            CANCEL => Ok(Control::Cancel),
            _ => Err(Fault::Kind(kind)),
        }
    }
}

/// Everything that goes one way: what is in this module, or a message of the
/// role, whose kinds start at [`FIRST_OWN`].
#[derive(Clone, Debug, PartialEq)]
pub enum Sent<M, const BY_HELPER: bool> {
    /// Known to all helpers.
    Control(Control),
    /// One of this kind of helper.
    Own(M),
}

/// What a helper receives.
pub type FromBrowser<M> = Sent<M, false>;
/// What the browser receives.
pub type FromHelper<M> = Sent<M, true>;

impl<M: Message, const BY_HELPER: bool> Message for Sent<M, BY_HELPER> {
    fn kind(&self) -> u16 {
        match self {
            Sent::Control(c) => c.kind(),
            // One below would be taken for one of ours; 0 is never allowed.
            Sent::Own(m) => if m.kind() < FIRST_OWN { 0 } else { m.kind() },
        }
    }

    fn write(&self, to: &mut Writer) {
        match self {
            Sent::Control(Control::Grant(bytes)) => to.u64(*bytes),
            Sent::Control(Control::Stop | Control::Cancel) => {}
            Sent::Own(m) => m.write(to),
        }
    }

    fn is_secret(&self) -> bool {
        matches!(self, Sent::Own(m) if m.is_secret())
    }

    fn rule(kind: u16) -> Option<Rule> {
        if kind < FIRST_OWN { Control::rule(kind, BY_HELPER) } else { M::rule(kind) }
    }

    fn read(kind: u16, from: &mut Reader<'_>) -> Result<Self, Fault> {
        if kind < FIRST_OWN { Control::read(kind, from).map(Sent::Control) } else { M::read(kind, from).map(Sent::Own) }
    }
}
