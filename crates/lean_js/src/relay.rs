//! Message ports that lead to another process.
//!
//! A port that is sent there stays here in truth: its end of the link is kept at a
//! [`Line`], under a number, and the other process makes a new pair of ports, keeps one
//! under that number and gives the other to script. From then on everything that comes to
//! one of the two is said on the line ([`ServiceNote`]s with the words [`MESSAGE`] and
//! [`CLOSED`]) and sent on by the other. Between a page and a service worker there are two
//! lines, with the browser in between, which passes ports on like any others.
//!
//! A line belongs to one document or one worker. Its numbers mean nothing on others, so a
//! process can only speak through ports that it was given or has made itself.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::messages::{Endpoint, Family, Home, OnTheWay, Packet};
use crate::workers::service::{Parcel, ServiceNote};

/// A message for the port with the number of the note.
const MESSAGE: &str = "port";
/// The other end of that port is closed.
const CLOSED: &str = "port-closed";
/// Most ports of one line. More of them are closed from the beginning. A message has no more
/// either.
const MAX_PORTS: usize = 1000;

type Say = Box<dyn Fn(&ParcelRoom, ServiceNote) + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Ends {
    open: HashMap<u32, Arc<Endpoint>>,
    last: u32,
}

/// The ports that lead to one other process. No lock is held while one of them is used or
/// closed: that can lead to another line, or back to this one.
pub(crate) struct Line {
    say: Say,
    /// The two sides give odd and even numbers.
    odd: bool,
    ends: Mutex<Ends>,
    /// Ports for which something has come, and whether somebody sees to them. Only one
    /// does, so that messages stay in order.
    rung: Mutex<(VecDeque<u32>, bool)>,
    count: Arc<OnTheWay>,
    family: Family,
}

impl Line {
    /// Keeps a port that goes to the other side. Its messages wait until the other side
    /// has heard of the number, see [`Given`].
    fn give(&self, end: Endpoint) -> u32 {
        let mut ends = lock(&self.ends);
        ends.last = ends.last.wrapping_add(1);
        let number = ends.last.wrapping_mul(2).wrapping_add(self.odd.into());
        let end = Arc::new(end);
        let left = if ends.open.len() < MAX_PORTS { ends.open.insert(number, end) } else { Some(end) };
        drop(ends);
        drop(left);
        number
    }

    /// A port for one that has come from there.
    fn take(self: &Arc<Self>, number: u32) -> Endpoint {
        let (ours, theirs) = Endpoint::pair(&self.family);
        let ours = Arc::new(ours);
        let mut ends = lock(&self.ends);
        // Numbers of this side, and those that are taken, are no news.
        let is_new = (number % 2 == 1) != self.odd && ends.open.len() < MAX_PORTS && !ends.open.contains_key(&number);
        if is_new {
            ends.open.insert(number, ours.clone());
        }
        drop(ends);
        if is_new {
            ours.start_at(Home::Line(Arc::downgrade(self), number));
        }
        theirs
    }

    /// There is something for the port with this number.
    pub(crate) fn ring(self: &Arc<Self>, number: u32) {
        {
            let mut rung = lock(&self.rung);
            rung.0.push_back(number);
            if std::mem::replace(&mut rung.1, true) {
                return;
            }
        }
        loop {
            let next = {
                let mut rung = lock(&self.rung);
                let next = rung.0.pop_front();
                rung.1 = next.is_some();
                next
            };
            let Some(number) = next else { return };
            self.forward(number);
        }
    }

    fn end(&self, number: u32) -> Option<Arc<Endpoint>> {
        lock(&self.ends).open.get(&number).cloned()
    }

    fn close(&self, number: u32) {
        let end = lock(&self.ends).open.remove(&number);
        drop(end);
    }

    /// Says what has come to a port.
    fn forward(self: &Arc<Self>, number: u32) {
        let Some(end) = self.end(number) else { return };
        let room = ParcelRoom { count: self.count.clone(), line: Some(self.clone()) };
        loop {
            match end.receive() {
                Ok(packet) => (self.say)(&room, ServiceNote { parcel: Some(Parcel(packet)), ..ServiceNote::new(MESSAGE, number, Vec::new()) }),
                Err(false) => return,
                Err(true) => {
                    self.close(number);
                    return (self.say)(&room, ServiceNote::new(CLOSED, number, Vec::new()));
                }
            }
        }
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.family.end();
    }
}

/// Ports that were given to the other side. Dropping this, after the message with their
/// numbers was sent, lets their own messages follow.
#[derive(Default)]
#[must_use]
pub struct Given(Vec<(Weak<Line>, u32)>);

impl std::fmt::Debug for Given {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Given").field(&self.0.len()).finish()
    }
}

impl Drop for Given {
    fn drop(&mut self) {
        for (weak, number) in std::mem::take(&mut self.0) {
            let Some(line) = weak.upgrade() else { continue };
            match line.end(number) {
                Some(end) => end.start_at(Home::Line(weak, number)),
                // There were too many.
                None => (line.say)(&ParcelRoom { count: line.count.clone(), line: None }, ServiceNote::new(CLOSED, number, Vec::new())),
            }
        }
    }
}

/// Counts what has come from another process and has not arrived at script, and knows the
/// ports that lead there.
#[derive(Clone, Default)]
pub struct ParcelRoom {
    count: Arc<OnTheWay>,
    line: Option<Arc<Line>>,
}

impl std::fmt::Debug for ParcelRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParcelRoom").field("ports", &self.line.is_some()).finish_non_exhaustive()
    }
}

impl ParcelRoom {
    /// Most ports of a message that goes to another process.
    pub const MAX_PORTS: usize = MAX_PORTS;

    /// The same with ports, which lead to the document or worker to which `say` sends a
    /// note. It is called from any thread, for one note at a time, and must not keep the
    /// room that it is given. `odd` is another at the other end.
    #[must_use]
    pub fn with_ports(&self, odd: bool, say: impl Fn(&ParcelRoom, ServiceNote) + Send + Sync + 'static) -> ParcelRoom {
        let line = Line { say: Box::new(say), odd, ends: Mutex::default(), rung: Mutex::default(), count: self.count.clone(), family: Family::default() };
        ParcelRoom { count: self.count.clone(), line: Some(Arc::new(line)) }
    }

    /// Takes a message apart for the other process: the value, the buffers that move with
    /// it, and the numbers of its ports. Without a line there, ports close, and what
    /// arrives has closed ones in their place.
    pub fn open(&self, parcel: Parcel, given: &mut Given) -> (Vec<u8>, Vec<Vec<u8>>, Vec<u32>) {
        let (data, buffers, ports) = parcel.0.into_parts();
        let numbers = ports.into_iter().map(|end| {
            let Some(line) = &self.line else { return 0 };
            let number = line.give(end);
            given.0.push((Arc::downgrade(line), number));
            number
        });
        let numbers = numbers.collect();
        (data, buffers, numbers)
    }

    /// The other side of [`ParcelRoom::open`]. `None` if too much is on its way. The
    /// bytes can be any: the runtime that reads them looks at them.
    pub fn parcel(&self, data: Vec<u8>, buffers: Vec<Vec<u8>>, ports: &[u32]) -> Option<Parcel> {
        let mut packet = Packet::of_bytes(&self.count, data, buffers, ports.len())?;
        let end = |number: &u32| match &self.line {
            Some(line) => line.take(*number),
            None => Endpoint::pair(&Family::default()).0,
        };
        packet.set_ports(ports.iter().map(end).collect());
        Some(Parcel(packet))
    }

    /// A note has come from the other process. Returns it if it is not about a port that
    /// is open already.
    pub fn hear(&self, note: ServiceNote) -> Option<ServiceNote> {
        let is_message = note.what == MESSAGE;
        if !is_message && note.what != CLOSED {
            return Some(note);
        }
        let line = self.line.as_ref()?;
        match note.parcel {
            Some(parcel) if is_message => {
                if let Some(end) = line.end(note.id) {
                    end.send(parcel.0);
                }
            }
            _ => line.close(note.id),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What has arrived at a port: the bytes, and its ports.
    fn got(end: &Endpoint) -> Option<(Vec<u8>, Vec<Endpoint>)> {
        let (data, _, ports) = end.receive().ok()?.into_parts();
        Some((data, ports))
    }

    fn packet(byte: u8, ports: Vec<Endpoint>) -> Packet {
        let mut packet = Packet::of_bytes(&Arc::default(), vec![byte], Vec::new(), ports.len()).unwrap();
        packet.set_ports(ports);
        packet
    }

    /// Two rooms, each of which hears what the other says, as if in another process.
    fn rooms() -> (ParcelRoom, ParcelRoom) {
        let ways: [Arc<Mutex<Option<ParcelRoom>>>; 2] = Default::default();
        let room = |odd: bool| {
            let to = ways[usize::from(!odd)].clone();
            ParcelRoom::default().with_ports(odd, move |own, note| {
                let mut given = Given::default();
                let moved = note.parcel.map(|p| own.open(p, &mut given));
                let there = lock(&to).clone().unwrap();
                let parcel = moved.map(|(data, buffers, ports)| there.parcel(data, buffers, &ports).unwrap());
                assert!(there.hear(ServiceNote { parcel, ..ServiceNote::new(&note.what, note.id, Vec::new()) }).is_none());
            })
        };
        let (a, b) = (room(false), room(true));
        (*lock(&ways[0]), *lock(&ways[1])) = (Some(a.clone()), Some(b.clone()));
        (a, b)
    }

    fn cross(end: Endpoint, from: &ParcelRoom, to: &ParcelRoom) -> Endpoint {
        let mut given = Given::default();
        let (data, buffers, ports) = from.open(Parcel(packet(0, vec![end])), &mut given);
        let mut there = to.parcel(data, buffers, &ports).unwrap().0.into_parts().2;
        drop(given);
        there.pop().unwrap()
    }

    #[test]
    fn a_port_leads_to_another_process_and_further() {
        let family = Family::default();
        let ((a, b), (c, d)) = (rooms(), rooms());
        let (near, end) = Endpoint::pair(&family);
        near.send(packet(1, Vec::new()));
        // Over two lines, as from a page to a worker.
        let far = cross(cross(end, &a, &b), &c, &d);
        near.send(packet(2, Vec::new()));
        assert_eq!((got(&far).unwrap().0, got(&far).unwrap().0), (vec![1], vec![2]));
        assert!(got(&far).is_none());
        // Back, with a port in it that has a message already.
        let (own, other) = Endpoint::pair(&family);
        own.send(packet(4, Vec::new()));
        far.send(packet(3, vec![other]));
        let (data, mut ports) = got(&near).unwrap();
        let there = ports.pop().unwrap();
        assert_eq!((data, got(&there).unwrap().0), (vec![3], vec![4]));
        there.send(packet(5, Vec::new()));
        assert_eq!(got(&own).unwrap().0, [5]);
        // Closing one closes the other, after what was sent.
        near.send(packet(6, Vec::new()));
        drop(near);
        assert_eq!(got(&far).unwrap().0, [6]);
        assert!(matches!(far.receive(), Err(true)));
        assert!(matches!(own.receive(), Err(false)));
    }

    #[test]
    fn numbers_that_were_not_given_lead_nowhere() {
        let (a, b) = rooms();
        let (near, end) = Endpoint::pair(&Family::default());
        let far = cross(end, &a, &b);
        // One of its own numbers, and one that is taken.
        for number in [2, 3] {
            let port = a.parcel(Vec::new(), Vec::new(), &[number, 5, 5]).unwrap().0.into_parts().2;
            assert_eq!(matches!(port[0].receive(), Err(true)), number == 2);
            assert!(matches!(port[2].receive(), Err(true)));
        }
        let word = |id: u32| ServiceNote { parcel: a.parcel(vec![9], Vec::new(), &[]), ..ServiceNote::new(MESSAGE, id, Vec::new()) };
        assert!(a.hear(word(77)).is_none() && got(&near).is_none());
        near.send(packet(1, Vec::new()));
        assert_eq!(got(&far).unwrap().0, [1]);
        // Without a line there are no ports, and other notes are none of its business.
        assert!(ParcelRoom::default().hear(word(1)).is_none());
        assert!(a.hear(ServiceNote::new("get", 1, Vec::new())).is_some());
    }

    #[test]
    fn ports_that_wait_in_messages_are_counted() {
        let room = ParcelRoom::default().with_ports(false, |_, _| ());
        let ports: Vec<u32> = (0..MAX_PORTS as u32).map(|i| 2 * i + 1).collect();
        let mut all: Vec<Parcel> = std::iter::from_fn(|| room.parcel(Vec::new(), Vec::new(), &ports)).take(1000).collect();
        assert!((100..300).contains(&all.len()), "{}", all.len());
        assert!(all.iter().all(|p| p.ports() == MAX_PORTS && p.bytes() > 200 * MAX_PORTS));
        // Nor is there room for one without, until some have arrived.
        assert!(room.parcel(vec![0; 1 << 20], Vec::new(), &[]).is_none());
        all.truncate(1);
        assert!(room.parcel(vec![0; 1 << 20], Vec::new(), &ports).is_some());
        all.clear();
        assert_eq!(room.count.bytes(), 0);
    }

    #[test]
    fn there_are_only_so_many_ports() {
        let (a, b) = rooms();
        let mut all: Vec<_> = (0..=MAX_PORTS).map(|_| {
            let (near, end) = Endpoint::pair(&Family::default());
            (near, cross(end, &a, &b))
        }).collect();
        let (near, far) = all.pop().unwrap();
        assert!(matches!(near.receive(), Err(true)) && matches!(far.receive(), Err(true)));
        assert!(matches!(all[0].0.receive(), Err(false)));
    }
}
