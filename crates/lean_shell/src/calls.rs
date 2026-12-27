//! The network for `RTCPeerConnection`: what `lean_js::calls` asks for, and `lean_call` has, in a
//! fenced process for each document that has a connection. Words of script are read here before
//! they go on, and only news that is for script goes back.

use std::os::fd::{AsFd, BorrowedFd};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use lean_call::client::{self, Call};
use lean_call::streams::Stream;
use lean_call::words::{News, Order};
use lean_ipc::call::Word;
use lean_js::{CallEar, CallHost, CallLine, CallWire, CallWord, TrackEar};
use lean_net::{AddressPolicy, AddressSpace, ByteStream, Client, ProxyConfig};

use crate::call_media::{say_to, Media};
use crate::tracks::Tracks;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A connection that script has, until it is taken away from it.
struct Slot {
    call: Mutex<Option<Call>>,
    ear: Arc<CallEar>,
    media: Arc<Media>,
}

/// A connection of which script has the end, here or at the browser.
pub(crate) trait Ends: Send + Sync {
    /// Ends it, and tells script that it is lost.
    fn end(&self);
}

impl Ends for Slot {
    fn end(&self) {
        let call = lock(&self.call).take();
        self.media.end();
        if call.is_some() {
            drop(call);
            (self.ear)(lost());
        }
    }
}

/// What script hears of one that is gone.
pub(crate) fn lost() -> CallWord {
    given(News::Lost.word())
}

/// What script has said, if it may say that.
pub(crate) fn order_of(word: CallWord) -> Option<Order> {
    let CallWord { what, numbers, texts, bytes } = word;
    // The first word of a connection is said in `Host::connect`.
    Order::of(Word { what, numbers, texts, bytes }).filter(|o| o.is_for_script() && !matches!(o, Order::Open { .. }))
}

/// Those of a document. Nothing runs before the first one.
#[derive(Default)]
pub(crate) struct Calls {
    net: client::Calls,
    /// What dials servers by TCP and TLS, for a document that came from there.
    reach: OnceLock<(Arc<Client>, AddressSpace)>,
    slots: Mutex<Vec<Weak<dyn Ends>>>,
}

impl Calls {
    /// Servers by TCP and TLS are reached with this client, for a document from this network, and those by UDP
    /// only if a fetch of it could reach them, too.
    pub fn reach(&self, client: &Arc<Client>, space: AddressSpace) {
        let _ = self.reach.set((client.clone(), space));
    }

    /// Whether there is a connection.
    pub fn is_open(&self) -> bool {
        lock(&self.slots).iter().any(|slot| slot.strong_count() > 0)
    }

    /// Ends all: the page is frozen, and nobody would hear what comes. Script learns of it when it runs again.
    pub fn end(&self) {
        let slots = std::mem::take(&mut *lock(&self.slots));
        slots.iter().filter_map(Weak::upgrade).for_each(|slot| slot.end());
    }

    /// This is one of them.
    pub fn add(&self, slot: Weak<dyn Ends>) {
        let mut slots = lock(&self.slots);
        slots.retain(|slot| slot.strong_count() > 0);
        slots.push(slot);
    }
}

pub(crate) fn given(word: Word) -> CallWord {
    let Word { what, numbers, texts, bytes } = word;
    CallWord { what, numbers, texts, bytes }
}

fn is_for_script(news: &News) -> bool {
    !matches!(news, News::Frame(_) | News::WantKey(..) | News::Rate(_) | News::Name(..) | News::Stream(..))
}

/// The end that script has.
pub(crate) struct Line(Arc<Slot>, Arc<Tracks>);

/// A connection to a server that passes on.
struct Dialled(ByteStream);

impl Stream for Dialled {
    fn read(&mut self) -> Option<Vec<u8>> {
        self.0.read().ok()
    }

    fn send(&mut self, bytes: &[u8]) -> bool {
        self.0.send(bytes).is_ok()
    }

    fn is_waiting(&self) -> bool {
        self.0.is_waiting()
    }

    fn file(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.0.media.end();
    }
}

/// The connections of a document, with its tracks.
pub(crate) struct Host {
    pub calls: Arc<Calls>,
    pub tracks: Arc<Tracks>,
}

impl CallLine for Line {
    fn receive(&self, line: u32, sound: bool, track: u32, ear: TrackEar) -> bool {
        self.0.media.receive(&self.1, line, sound, track, ear)
    }

    fn wire(&self, wire: CallWire) {
        self.0.media.wire(&self.1, wire);
    }

    fn send(&self, word: CallWord) -> bool {
        let Some(order) = order_of(word) else { return false };
        lock(&self.0.call).as_ref().is_some_and(|call| call.send(order))
    }
}

/// Whether the user has put a proxy between this machine and the rest, as `lean_net` sees it. UDP would go
/// around it, and show the other side the address that the proxy hides.
fn has_proxy() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| !ProxyConfig::from_vars(|name| std::env::var(name).ok()).is_direct())
}

/// Connections of this process reach only this machine from now on.
pub fn calls_stay_home() {
    lean_call::names::stay_home();
}

impl CallHost for Host {
    fn open(&self, relayed: bool, ear: CallEar) -> Option<Box<dyn CallLine>> {
        Some(Box::new(self.connect(relayed, ear)?))
    }
}

impl Host {
    /// Opens a connection.
    pub fn connect(&self, relayed: bool, ear: CallEar) -> Option<Line> {
        if has_proxy() {
            return None;
        }
        let ear = Arc::new(ear);
        let hears = ear.clone();
        let media = Arc::<Media>::default();
        let heard = media.clone();
        // Script sees the addresses of this machine only if the user lets it hear or see him: calls
        // in one network need them then, and it knows more of him anyway.
        let shown = self.tracks.allowed().any();
        if let Some((client, space)) = self.calls.reach.get() {
            let (client, policy) = (client.clone(), AddressPolicy::AtLeast(*space));
            let own = policy;
            self.calls.net.allow_only(Arc::new(move |ip| own.allows(AddressSpace::of(ip))));
            self.calls.net.dial_with(Arc::new(move |host, port, tls| {
                client.stream(host, port, tls, policy).ok().map(|s| Box::new(Dialled(s)) as Box<dyn Stream>)
            }));
        }
        let call = self.calls.net.open(relayed, shown, Arc::new(move |news| match news {
            News::Frame(frame) => heard.frame(frame),
            News::WantKey(mid, layer) => heard.want_key(&mid, &layer),
            News::Rate(bits) => heard.rate(bits),
            news if is_for_script(&news) => hears(given(news.word())),
            _ => {}
        }))?;
        let slot = Arc::new(Slot { call: Mutex::new(Some(call)), ear, media });
        slot.media.connect(say_to(Arc::downgrade(&slot), |slot: &Slot, order| lock(&slot.call).as_ref().is_some_and(|call| call.send(order))));
        let known: Weak<dyn Ends> = Arc::<Slot>::downgrade(&slot);
        self.calls.add(known);
        Some(Line(slot, self.tracks.clone()))
    }
}
