//! The gate: what goes to `leanium-gpu` for one context. Whoever draws, a page of this process or one in a process of its own, gets through here and nowhere else.

use lean_ipc::gl::{Extra, Look, Order, Step, MAX_DATA, MAX_NUMBERS};
use lean_paint::webgl::Call;

use crate::office::{Office, Tell, Want};
use crate::record::{asks, shape, Record};

/// A number that no order has, so that there is one for the end.
const LAST: u64 = u32::MAX as u64;

/// An order that no page sends that is in order. Its context ends.
#[derive(Debug)]
pub(crate) struct Wrong;

/// A context as the browser has it. Dropping it closes the context.
pub(crate) struct Own {
    office: Office,
    id: u32,
    /// Number of the last order.
    last: u64,
    record: Record,
    /// Bytes that were announced, and how many have come.
    long: Option<(usize, usize)>,
}

impl Own {
    /// Opens one, and starts the process if there is none. What becomes of it is told, first `Opened` or `Refused` about `number`.
    pub fn open(office: Office, size: [u32; 2], look: Look, site: &str, number: u64, tell: Tell) -> Option<Own> {
        if number >= LAST {
            return None;
        }
        let id = office.open(size, look, site, number, tell)?;
        Some(Own { office, id, last: number, record: Record::default(), long: None })
    }

    /// Passes an order on, after a look at it.
    pub fn send(&mut self, number: u64, mut order: Order) -> Result<(), Wrong> {
        if number <= self.last || number >= LAST {
            return Err(Wrong);
        }
        self.last = number;
        let want = match &mut order {
            // These are made here.
            Order::Open { .. } | Order::Memory(_) | Order::Close => return Err(Wrong),
            Order::Long(length) => {
                let length = *length as usize;
                if self.long.is_some() || !(1..=MAX_DATA).contains(&length) {
                    return Err(Wrong);
                }
                self.long = Some((length, 0));
                Want::Done
            }
            Order::Data(bytes) => match &mut self.long {
                Some((length, got)) if !bytes.is_empty() && bytes.len() <= *length - *got => {
                    *got += bytes.len();
                    Want::Done
                }
                _ => return Err(Wrong),
            },
            Order::Steps(steps) => {
                for step in steps {
                    let (call, _) = self.look(step)?;
                    if asks(call, &step.numbers) {
                        return Err(Wrong);
                    }
                }
                Want::Done
            }
            Order::Ask(step) => {
                let (call, length) = self.look(step)?;
                Want::Answer { shape: shape(call, &step.numbers, &step.extra, length).ok_or(Wrong)?, got: 0 }
            }
            Order::Show => {
                self.office.make_room(self.id, number);
                Want::Show
            }
            Order::Painted => Want::Done,
        };
        self.office.send(self.id, number, want, &order)
    }

    /// Looks at a call. One that is wrong for GL becomes one that only notes the error. Returns the call, and how much data it has.
    fn look(&mut self, step: &mut Step) -> Result<(Call, usize), Wrong> {
        let call = Call::new(step.call.into()).ok_or(Wrong)?;
        if step.numbers.len() > MAX_NUMBERS {
            return Err(Wrong);
        }
        let length = match &step.extra {
            Extra::None => 0,
            Extra::Bytes(bytes) => bytes.len(),
            Extra::Text(text) => text.len(),
            Extra::Sent => match self.long.take() {
                Some((length, got)) if length == got => length,
                _ => return Err(Wrong),
            },
        };
        match self.record.check(call, step) {
            Ok(()) => Ok((call, length)),
            Err(error) => {
                // The helper must consume the pending bytes even for a rejected call.
                let extra = if matches!(step.extra, Extra::Sent) { Extra::Sent } else { Extra::None };
                *step = Step { call: Call::fail as u16, numbers: vec![error.into()], extra };
                Ok((Call::fail, 0))
            }
        }
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        self.office.close(self.id, self.last.saturating_add(1));
    }
}
