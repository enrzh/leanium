//! The program: a thread that reads, and one for each context. While one of them compiles or waits for the graphics processor,
//! the others go on.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use lean_ipc::control::{begin, Role, Sent};
use lean_ipc::devices::{asked, question};
use lean_ipc::gl::{Extra, Look, News, Order, Reply, Step, BUILD, MAX_ANSWER, MAX_DATA, MAX_PIECE, MAX_TEXT};
use lean_ipc::{Control, FromBrowser, Port};
use lean_paint::webgl::{Answer, Attributes, Call, Context, Data, Shared, Trouble};

use crate::office::{SILENCE, WIDE};
use crate::push;

/// How often a context says that it is still at work.
const SIGN: Duration = Duration::from_secs(1);
/// Deeply nested shaders need it.
const STACK: usize = 16 << 20;

fn told<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

/// An order with its number, and the file of memory.
type Job = (u64, Order, Option<OwnedFd>);

// Refused opens never get a Close. Reap them before adding another thread.
// A site stays shared while any context (including one closing) still holds it.
fn reap(contexts: &mut HashMap<u32, Sender<Job>>, sites: &mut HashMap<u64, Trouble>, ended: &Receiver<u32>) {
    for id in ended.try_iter() {
        contexts.remove(&id);
    }
    sites.retain(|_, trouble| !trouble.is_alone());
}

#[cfg(test)]
#[test]
fn refused_contexts_leave_only_active_sites() {
    let (done, ended) = mpsc::channel();
    let mut contexts = HashMap::new();
    let mut sites = HashMap::<u64, Trouble>::new();
    let active = sites.entry(1).or_default().clone();
    for id in 2..100 {
        contexts.insert(id, mpsc::channel().0);
        sites.insert(id.into(), Trouble::default());
        done.send(id).unwrap();
        reap(&mut contexts, &mut sites, &ended);
        assert!(contexts.is_empty());
        assert_eq!(sites.len(), 1);
        assert!(sites[&1].is_same(&active));
    }
}

/// Returns when the browser is done, or has sent something that cannot be.
pub fn serve() -> Result<(), String> {
    // Closes all but the standard files.
    let socket = lean_ipc::helper::inherited().map_err(told)?;
    // Before the fence, which forbids it.
    lean_sys::widen_socket(socket.as_fd(), WIDE);
    let (port, mut from) = lean_ipc::connect(socket, SILENCE).map_err(told)?;
    begin(&port, &mut from, BUILD, |welcome| {
        if welcome.role != Role::Gpu {
            return Err("this program only draws".into());
        }
        // Opens the graphics processor first: behind the fence nobody can.
        lean_sys::confine_gpu().map_err(told)
    })
    .map_err(told)?;

    // Behind the fence from here on.
    let mut contexts: HashMap<u32, Sender<Job>> = HashMap::new();
    // Work that hung, or failed, by site. The browser remembers it, too, for longer.
    let mut sites: HashMap<u64, Trouble> = HashMap::new();
    let (done, ended) = mpsc::channel();
    while let Some(envelope) = from.next::<FromBrowser<Order>>().map_err(told)? {
        let order = match envelope.message {
            Sent::Control(Control::Stop) => break,
            Sent::Control(_) => continue,
            Sent::Own(order) => order,
        };
        let (id, number) = asked(envelope.about);
        let file = envelope.handles.into_iter().next();
        if let Order::Open { size, look, site } = order {
            reap(&mut contexts, &mut sites, &ended);
            let done = done.clone();
            let (to, jobs) = mpsc::channel();
            let desk = Desk { port: port.clone(), id, number, sign: Instant::now() };
            let trouble = sites.entry(site).or_default().clone();
            let thread = std::thread::Builder::new().name("context".into()).stack_size(STACK);
            thread.spawn(move || {
                let _ = desk.run(size, look, &trouble, &jobs);
                drop(trouble);
                let _ = done.send(id);
            }).map_err(told)?;
            contexts.insert(id, to);
            continue;
        }
        let ends = matches!(order, Order::Close);
        // It may be gone already if there was none to be had.
        if let Some(to) = contexts.get(&id) {
            let _ = to.send((number, order, file));
        }
        if ends {
            contexts.remove(&id);
        }
    }
    Ok(())
}

/// Whoever works on one context.
struct Desk {
    port: Port,
    id: u32,
    /// Of the order that is worked on.
    number: u64,
    /// When the browser last heard of it.
    sign: Instant,
}

/// Data that comes before its call.
#[derive(Default)]
struct Long {
    bytes: Vec<u8>,
    length: usize,
}

impl Desk {
    fn say(&mut self, news: News) -> Option<()> {
        self.sign = Instant::now();
        push(&self.port, question(self.id, self.number)?, &news, None).then_some(())
    }

    /// Returns when the context is closed or the browser is gone.
    fn run(mut self, size: [u32; 2], look: Look, trouble: &Trouble, jobs: &Receiver<Job>) -> Option<()> {
        let has = Attributes { alpha: look.alpha, depth: look.depth, stencil: look.stencil, premultiplied: look.premultiplied, preserve: look.preserve, smooth: look.smooth, is_two: look.is_two };
        let Some(mut context) = Context::new(size[0], size[1], has, std::slice::from_ref(trouble)) else { return self.say(News::Refused) };
        let (width, height) = context.size();
        self.say(News::Opened([width, height]))?;
        let (mut long, mut to, mut lost) = (Long::default(), None::<Shared>, false);
        while let Ok((number, order, file)) = jobs.recv() {
            self.number = number;
            let mut news = News::Done(0);
            match order {
                // The browser does not send a second one.
                Order::Open { .. } => return None,
                Order::Memory(length) => match file.and_then(|file| context.share(&file, length as usize)) {
                    Some(shared) => to = Some(shared),
                    None => news = News::Nothing,
                },
                Order::Long(length) => {
                    let length = (length as usize).min(MAX_DATA);
                    long = Long { bytes: Vec::with_capacity(length), length };
                }
                Order::Data(bytes) => {
                    let room = long.length - long.bytes.len();
                    long.bytes.extend_from_slice(bytes.get(..room).unwrap_or(&bytes));
                }
                Order::Steps(steps) => {
                    for step in steps {
                        step_of(&mut context, step, &mut long);
                        if self.sign.elapsed() >= SIGN {
                            self.say(News::Busy)?;
                        }
                    }
                }
                Order::Ask(step) => news = News::Answer(self.reply(step_of(&mut context, step, &mut long))?),
                Order::Show => {
                    news = match to.as_ref().and_then(|to| context.show_in(to)) {
                        Some((width, height)) => News::Shown { size: [width, height], premultiplied: context.is_premultiplied() },
                        None if context.is_drawn() && !context.is_lost() => News::Retry,
                        None => News::Nothing,
                    };
                }
                Order::Painted => context.painted(),
                Order::Close => {
                    // Waits for the work under way, which can still fail.
                    drop((to, context));
                    return self.say(News::Closed(trouble.is_noted()));
                }
            }
            // Before the answer, so that who asked knows it then.
            if !lost && context.is_lost() {
                lost = true;
                self.say(News::Lost(trouble.is_noted()))?;
            }
            if matches!(news, News::Done(_)) {
                news = News::Done(context.bytes() as u64);
            }
            self.say(news)?;
        }
        None
    }

    /// Sends the bytes of an answer.
    fn reply(&mut self, answer: Answer) -> Option<Reply> {
        let cut = |mut text: String| {
            text.truncate(text.floor_char_boundary(MAX_TEXT));
            text
        };
        Some(match answer {
            Answer::None => Reply::None,
            Answer::Bool(v) => Reply::Bool(v),
            Answer::Number(v) => Reply::Number(v),
            Answer::Numbers(mut v) => {
                v.truncate(MAX_ANSWER);
                Reply::Numbers(v)
            }
            Answer::Text(v) => Reply::Text(cut(v)),
            Answer::Info(name, size, kind) => Reply::Info(cut(name), size, kind),
            Answer::Bytes(bytes) => {
                for piece in bytes.chunks(MAX_PIECE) {
                    self.say(News::Piece(piece.to_vec()))?;
                }
                Reply::Sent
            }
        })
    }
}

/// Does a call. The browser has looked at it.
fn step_of(context: &mut Context, step: Step, long: &mut Long) -> Answer {
    let Some(call) = Call::new(step.call.into()) else { return Answer::None };
    let data = match step.extra {
        Extra::None => Data::None,
        Extra::Bytes(bytes) => Data::Bytes(bytes),
        Extra::Text(text) => Data::Text(text),
        Extra::Sent => Data::Bytes(std::mem::take(long).bytes),
    };
    context.call(call, &step.numbers, data)
}
