//! The other end of a decoder: its process, or, for a page in a process of its
//! own, the browser, which has that process ([`crate::relay`]).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use lean_ipc::control::{FromBrowser, FromHelper, Sent};
use lean_ipc::devices::{asked, question, DecoderAct, DecoderNews};
use lean_ipc::helper::Helper;
use lean_ipc::media::{News, Order};
use lean_ipc::still::{Down, Up};
use lean_ipc::{Port, Receiver, SendError};
use lean_sys::Decodes;

use crate::client::lock;

/// Time for the browser to start one, a wait for a free place included.
const START: Duration = Duration::from_secs(15);

/// How to speak to the browser: waits for room, `false` if it is gone.
type Say = Box<dyn Fn(u64, Up) -> bool + Send + Sync>;

static LINE: OnceLock<Say> = OnceLock::new();

/// Those that the browser has for this process.
static ALL: Mutex<BTreeMap<u32, mpsc::Sender<Heard>>> = Mutex::new(BTreeMap::new());

enum Heard {
    Decoder(DecoderNews),
    News(u64, News),
}

/// For the process of a page: decoders are asked for with `say` from now on,
/// which waits for room and returns whether the message is on its way. What the
/// browser answers goes to [`hear`].
pub fn connect(say: impl Fn(u64, Up) -> bool + Send + Sync + 'static) {
    // One process has one browser.
    let _ = LINE.set(Box::new(say));
}

/// Whether decoders are asked for at the browser.
pub(crate) fn is_connected() -> bool {
    LINE.get().is_some()
}

/// Takes what the browser says of a decoder; anything else is returned. Never
/// waits.
pub fn hear(about: u64, message: Down) -> Option<Down> {
    let (id, number) = asked(about);
    let heard = match message {
        Down::Decoder(news) => Heard::Decoder(news),
        Down::Decoded(news) => Heard::News(number, news),
        other => return Some(other),
    };
    let mut all = lock(&ALL);
    // One that has ended is taken out, so that whoever waits for it hears that.
    if matches!(heard, Heard::Decoder(DecoderNews::Ended)) {
        all.remove(&id);
    } else if let Some(to) = all.get(&id) {
        let _ = to.send(heard);
    }
    None
}

/// What a decoder is spoken to with.
pub(crate) enum End {
    /// A process of this one. Dropping it kills it.
    Own { helper: Helper, port: Port, from: Receiver },
    Far(Far),
}

/// A decoder that the browser has.
pub(crate) struct Far {
    id: u32,
    from: mpsc::Receiver<Heard>,
}

/// How a kind of decoder is named to the browser.
pub(crate) const KINDS: [Decodes; 3] = [Decodes::Pictures, Decodes::Films, Decodes::Sound];

impl Far {
    /// Has the browser start one.
    pub fn start(what: Decodes) -> Result<Far, String> {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let say = LINE.get().ok_or("there is no browser")?;
        let kind = KINDS.iter().position(|k| *k == what).ok_or("an unknown kind")? as u8;
        let last = LAST.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1));
        let id = last.map_err(|_| "there were too many")? + 1;
        let (to, from) = mpsc::channel();
        lock(&ALL).insert(id, to);
        let far = Far { id, from };
        if !say(u64::from(id) << 32, Up::Decoder(DecoderAct::Start(kind))) {
            return Err("the browser is gone".into());
        }
        match far.from.recv_timeout(START) {
            Ok(Heard::Decoder(DecoderNews::Started)) => Ok(far),
            _ => Err("the browser has none".into()),
        }
    }
}

impl Drop for Far {
    fn drop(&mut self) {
        // The browser has forgotten one that has ended.
        if lock(&ALL).remove(&self.id).is_some() {
            if let Some(say) = LINE.get() {
                say(u64::from(self.id) << 32, Up::Decoder(DecoderAct::End));
            }
        }
    }
}

impl End {
    /// The number of the process; 0 if the browser has it.
    pub fn id(&self) -> u32 {
        match self {
            End::Own { helper, .. } => helper.id(),
            End::Far(_) => 0,
        }
    }

    /// Sends, and waits for room until `end`; to the browser as long as it takes.
    pub fn send(&self, end: Instant, number: u64, order: Order) -> Option<()> {
        let port = match self {
            End::Own { port, .. } => port,
            End::Far(far) => {
                let (say, about) = (LINE.get()?, question(far.id, number)?);
                return say(about, Up::Decode(order)).then_some(());
            }
        };
        let message: FromBrowser<Order> = Sent::Own(order);
        loop {
            match port.send(number, &message) {
                Ok(()) => return Some(()),
                Err(SendError::Full) => {
                    let left = end.saturating_duration_since(Instant::now());
                    if left.is_zero() || !port.flush(left) {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
    }

    /// The next message, and the number of the question that it is about. Too late
    /// is the end, for a process of this one also of the connection.
    pub fn next(&mut self, end: Option<Instant>) -> Option<(u64, News)> {
        match self {
            End::Own { from, .. } => {
                let message = from.next_until::<FromHelper<News>>(end).ok()??;
                match message.message {
                    Sent::Own(news) => Some((message.about, news)),
                    Sent::Control(_) => None,
                }
            }
            End::Far(far) => {
                let heard = match end {
                    Some(end) => far.from.recv_timeout(end.saturating_duration_since(Instant::now())).ok()?,
                    None => far.from.recv().ok()?,
                };
                match heard {
                    Heard::News(number, news) => Some((number, news)),
                    Heard::Decoder(_) => None,
                }
            }
        }
    }
}
