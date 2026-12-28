//! What `leanium-call` does: one thread hears the browser, and each connection has one of its own.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use lean_ipc::call::{Word, BUILD, MAX_CALLS};
use lean_ipc::control::{begin, Control, FromBrowser, Role, Sent};

use crate::client::WIDE;
use crate::inbox::{weight, Inbox};
use crate::peer::{run, Voice};
use crate::words::{News, Order, State};

/// How long the browser may take to begin.
const PATIENCE: Duration = Duration::from_secs(10);

fn told<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

struct Line {
    orders: Arc<Inbox>,
    wake: UnixStream,
    thread: JoinHandle<()>,
}

/// The program. Returns when the browser is done.
pub fn serve() -> Result<(), String> {
    // Closes all but the standard files.
    let socket = lean_ipc::helper::inherited().map_err(told)?;
    // Before the fence, which forbids it.
    lean_sys::widen_socket(socket.as_fd(), WIDE);
    let (port, mut from) = lean_ipc::connect(socket, PATIENCE).map_err(told)?;
    begin(&port, &mut from, BUILD, |welcome| {
        if welcome.role != Role::Call {
            return Err("this program only has the network of calls".into());
        }
        lean_sys::confine_call().map_err(told)
    })
    .map_err(told)?;

    // Behind the fence from here on.
    let mut lines: HashMap<u64, Line> = HashMap::new();
    while let Some(message) = from.next::<FromBrowser<Word>>().map_err(told)? {
        let word = match message.message {
            Sent::Control(Control::Stop) => break,
            Sent::Control(_) => continue,
            Sent::Own(word) => word,
        };
        // The browser has read it before it was sent.
        let bytes = weight(&word);
        let order = Order::of(word).ok_or("not an order")?;
        let about = message.about;
        if let Order::Open { relayed, shown } = order {
            if lines.contains_key(&about) {
                continue;
            }
            lines.retain(|_, line| !line.thread.is_finished());
            let voice = Voice { port: port.clone(), about };
            if lines.len() >= MAX_CALLS {
                voice.say(News::State(State::Failed));
                continue;
            }
            let orders = Arc::<Inbox>::default();
            let inbox = orders.clone();
            let (wake, bell) = UnixStream::pair().map_err(told)?;
            // It never waits: one byte that is not read yet is as good as two.
            wake.set_nonblocking(true).map_err(told)?;
            let thread = std::thread::Builder::new().name("call".into()).spawn(move || run(voice, &inbox, bell, relayed, shown)).map_err(told)?;
            lines.insert(about, Line { orders, wake, thread });
            continue;
        }
        let is_last = order == Order::Close;
        if let Some(line) = lines.get_mut(&about) {
            if line.orders.push(order, bytes) {
                let _ = line.wake.write(&[1]);
            }
        }
        if is_last {
            lines.remove(&about);
        }
    }
    // Their goodbyes, but not for long: the browser ends the process.
    for (_, Line { orders, wake, thread }) in lines {
        drop((orders, wake));
        let _ = thread.join();
    }
    Ok(())
}
