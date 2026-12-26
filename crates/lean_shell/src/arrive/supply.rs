//! A document whose bytes another process has and hands on as they arrive: here it is
//! parsed and shown as one that comes from the network. How it was asked for, and whether
//! it may be shown at all, is over by then.

use super::*;

/// The end where the bytes come in. If it is dropped before the document has ended, that
/// has broken off.
pub struct Supply {
    to: mpsc::Sender<Message>,
    wake: Wake,
    /// Bytes that it may still have.
    left: usize,
    over: bool,
}

/// The end that is read, see [`Arrived::from_supply`](crate::session::Arrived::from_supply).
pub struct Supplied {
    messages: mpsc::Receiver<Message>,
    wake: Wake,
}

/// Both ends, for a document of at most `most` bytes. None of them ever waits for the
/// reader, as with a page that is fetched in its own process.
pub fn supply(most: usize) -> (Supply, Supplied) {
    let ((to, messages), wake) = (mpsc::channel(), Wake::default());
    (Supply { to, wake: wake.clone(), left: most, over: false }, Supplied { messages, wake })
}

impl Supply {
    /// The next bytes. After the end there are none. Returns `false`, and only once, if
    /// nobody wants more of them.
    pub fn push(&mut self, bytes: Vec<u8>) -> bool {
        if self.over {
            return true;
        }
        match self.left.checked_sub(bytes.len()) {
            Some(left) => {
                self.left = left;
                self.over = !self.say(Message::Data(bytes));
            }
            None => self.end(Err("the document is too large".into())),
        }
        !self.over
    }

    /// That was all, or it has broken off. The first word counts.
    pub fn end(&mut self, end: Result<(), String>) {
        if !std::mem::replace(&mut self.over, true) {
            self.say(Message::End(end));
        }
    }

    /// Returns whether somebody is still there for it.
    fn say(&self, message: Message) -> bool {
        let is_there = self.to.send(message).is_ok();
        self.wake.wake();
        is_there
    }
}

impl Drop for Supply {
    fn drop(&mut self) {
        self.end(Err("the browser is gone".into()));
    }
}

impl Incoming {
    pub(crate) fn supplied(from: Supplied, kind: Kind) -> Incoming {
        Incoming {
            kind,
            messages: from.messages,
            bytes: Vec::new(),
            end: None,
            wake: from.wake,
            thread: None,
            cancel: CancelHandle::new(),
            flow: Arc::default(),
        }
    }

    /// The bytes go on to another process. The server waits if that does not take them.
    pub(crate) fn hand_on(&self) {
        self.flow.is_handed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_there_as_they_come() {
        let (mut from, to) = supply(10);
        let mut incoming = Incoming::supplied(to, Kind::Html);
        assert!(incoming.take().is_empty() && incoming.end().is_none());
        from.push(b"<p>".to_vec());
        from.push(b"x".to_vec());
        assert_eq!(incoming.take(), b"<p>x");
        assert!(incoming.end().is_none());
        from.end(Ok(()));
        // Nothing counts after that.
        from.push(b"y".to_vec());
        from.end(Err("late".into()));
        assert!(incoming.take().is_empty() && incoming.end() == Some(&Ok(())));
    }

    #[test]
    fn it_is_known_once_that_nobody_wants_it() {
        let (mut from, to) = supply(10);
        assert!(from.push(vec![b'a']));
        drop(Incoming::supplied(to, Kind::Html));
        assert!(!from.push(vec![b'b']));
        assert!(from.push(vec![b'c']));
    }

    #[test]
    fn it_has_an_end_in_any_case() {
        let (mut from, to) = supply(4);
        let mut incoming = Incoming::supplied(to, Kind::Html);
        from.push(vec![b'a'; 4]);
        from.push(vec![b'b']);
        assert_eq!(incoming.take(), b"aaaa");
        assert!(incoming.end().is_some_and(Result::is_err));
        let (mut from, to) = supply(4);
        let mut incoming = Incoming::supplied(to, Kind::Html);
        from.push(vec![b'a']);
        drop(from);
        assert_eq!(incoming.take(), b"a");
        assert!(incoming.end().is_some_and(Result::is_err));
    }
}
