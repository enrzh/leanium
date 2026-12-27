//! The network for `RTCPeerConnection`: what `lean_js::calls` asks for, and `lean_call` has, in a
//! fenced process for each document that has a connection. Words of script are read here before
//! they go on, and only news that is for script goes back.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use lean_call::client::{self, Call};
use lean_call::words::{News, Order};
use lean_ipc::call::Word;
use lean_js::{CallEar, CallHost, CallLine, CallWord};
use lean_net::ProxyConfig;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A connection that script has, until it is taken away from it.
struct Slot {
    call: Mutex<Option<Call>>,
    ear: Arc<CallEar>,
}

/// Those of a document. Nothing runs before the first one.
#[derive(Default)]
pub(crate) struct Calls {
    net: client::Calls,
    slots: Mutex<Vec<Weak<Slot>>>,
}

impl Calls {
    /// Whether there is a connection.
    pub fn is_open(&self) -> bool {
        lock(&self.slots).iter().any(|slot| slot.strong_count() > 0)
    }

    /// Ends all: the page is frozen, and nobody would hear what comes. Script learns of it when it runs again.
    pub fn end(&self) {
        let slots = std::mem::take(&mut *lock(&self.slots));
        for slot in slots.iter().filter_map(Weak::upgrade) {
            let call = lock(&slot.call).take();
            if call.is_some() {
                drop(call);
                (slot.ear)(given(News::Lost.word()));
            }
        }
    }
}

fn given(word: Word) -> CallWord {
    let Word { what, numbers, texts, bytes } = word;
    CallWord { what, numbers, texts, bytes }
}

fn is_for_script(news: &News) -> bool {
    !matches!(news, News::Frame(_) | News::WantKey(..) | News::Rate(_) | News::Name(..))
}

struct Line(Arc<Slot>);

impl CallLine for Line {
    fn send(&self, word: CallWord) -> bool {
        let CallWord { what, numbers, texts, bytes } = word;
        // The first word of a connection is said below.
        let order = Order::of(Word { what, numbers, texts, bytes }).filter(|o| o.is_for_script() && !matches!(o, Order::Open { .. }));
        let Some(order) = order else { return false };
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

impl CallHost for Calls {
    fn open(&self, relayed: bool, ear: CallEar) -> Option<Box<dyn CallLine>> {
        if has_proxy() {
            return None;
        }
        let ear = Arc::new(ear);
        let hears = ear.clone();
        // Script sees the addresses of this machine only if the user lets it hear or see him: calls
        // in one network need them then, and it knows more of him anyway.
        let shown = lean_sys::capture::allowed(lean_sys::current_job()).any();
        let call = self.net.open(relayed, shown, Arc::new(move |news| {
            if is_for_script(&news) {
                hears(given(news.word()));
            }
        }))?;
        let slot = Arc::new(Slot { call: Mutex::new(Some(call)), ear });
        let mut slots = lock(&self.slots);
        slots.retain(|slot| slot.strong_count() > 0);
        slots.push(Arc::downgrade(&slot));
        Some(Box::new(Line(slot)))
    }
}
