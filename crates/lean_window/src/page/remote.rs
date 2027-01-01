//! The browser's side of a page in a process of its own (`--page-processes`):
//! the broker. It stays on the thread that the page would have had. The browser
//! fetches the document, with its cookies and cache, decides whether it is a page, and hands
//! the bytes to `leanium-page` as they come (`remote/coming.rs`); what comes back are pictures of rows of tiles, which go into
//! a [`Scene`] like those of a page in this process.
//!
//! What a page loads it asks for here, see `lean_ipc::want`: `Judge::fetch`
//! does the checks with what the browser knows of the document that asks, that of
//! the tab or of a frame in it (`lean_shell::security::Documents`). That includes the
//! policies from its `<meta>` elements, once the page process has told of them;
//! one that is taken over before that never does, see `lean_shell::security`.
//! WebSockets, decoders, loudspeakers, cookies, storage and databases are in `help`.
//!
//! Boxes that are fixed or stick are pictures of their own, see `pads`. What fills
//! the screen is painted with the rows, so the page is scrolled to its top meanwhile.
//! Answers that a page reads as they come arrive in parts, see `flows`, and long bodies of
//! requests are asked for in parts, see `uploads`.
//! Boxes that scroll have their rows painted again for each step, as there are no
//! layers here. Their scrollbars and the controls of players come with the marks
//! (`lean_ipc::favor::Marks`) and the window draws them; what the pointer does to
//! them is up to the page process, as in a page here. The same goes for
//! frames, of whatever site; controls that are only partly in the frame are not drawn.
//!
//! What a frame asks of the user goes by the record of its own document: dialogs,
//! what it saves, forms with files. A document in the page with an origin like no
//! other (`srcdoc` in a sandbox, `data:`) has none, so it gets no dialogs, saves
//! nothing and loads nothing. Forms sent into a frame include files up to
//! MAX_FORM for the whole body. An answer that is a file is not saved.
//!
//! Frames of the site of the page live in its process. One of another site gets a
//! process of its own, one for each site and page: neither its bytes nor its
//! pixels get into that of the page. See `remote/far.rs`. It can have such frames
//! itself, up to four deep, also one of the site of the page: that gets another
//! process than the page, so script of the two cannot reach into each other's
//! document. What a far frame does not do yet:
//!
//! * show arbitrary backgrounds through nested frames, fixed layers or on paper.
//!   Ordinary rows send a backdrop for direct far frames;
//! * use its own print styles: as in one process, it looks as on the screen, see
//!   `remote/far/print.rs`;
//! * lead other frames of the page than itself elsewhere;
//! * find all of its history again: of each stay in another process there is the last
//!   document, and the page's own buttons to go back do not go through frames.
//!
//! | from the window        | here                                        |
//! |------------------------|---------------------------------------------|
//! | `Command::Resize`      | laid out again in the page process          |
//! | input, scroll, visible | passed on, see `lean_ipc::act`; keys may be for a far frame |
//! | lists, files           | see `remote/desk.rs`                        |
//! | find, print            | the same                                    |
//! | full screen            | see `remote/far/screen.rs`                  |
//! | `FindLink`             | asked of the page process, once at a time   |
//! | `Part`, `Freeze`       | asked of the page process, see `remote/rest.rs` |
//! | `Relieve`              | passed on                                   |
//! | `Crash`                | gives up just this page process for tests   |
//! | rows that are wanted   | painted in the page process                 |
//!
//! Sent to the window: `Lost`, `Loaded`, `Layout`, `Parting`, `Frozen`, `Memory` (what the
//! system says of its processes, not what they say themselves), `LinkRect`. A
//! file to save is taken care of before this.
//!
//! When the page is over the process has a moment for its last words, see `remote/bye.rs`.
//!
//! Nothing that the other process sends is believed beyond its size. What it
//! asks for is measured against what the browser has sent it.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::atomic::AtomicUsize;
use lean_ipc::want::{Want, MAX_PIECE, WINDOW};

use lean_ipc::access::Touch;
use lean_ipc::act::{Field, Tell};
use lean_ipc::drag::Step;
use lean_ipc::far_frame::Word;
use lean_ipc::favor::Favor;
use lean_ipc::control::{greet_while, Control, FromBrowser, FromHelper, Role, Sent, Welcome, PROTOCOL};
use lean_ipc::helper::Helper;
use lean_ipc::scene::{self, News, Painting, Pixels};
use lean_ipc::still::{Down, Laid, Open, Up, Window, BUILD, MAX_DATA, MAX_WORLD, PADS, SHARPS};
use lean_ipc::{Port, Receiver, SendError};
use lean_paint::{FontContext, ImageStore, Sampling};

use lean_shell::far::{Heard, Share, Taken};
use lean_shell::session::{FrameSaid, Key, Login, LoginField, NewPassword};
use lean_shell::security::{Documents, Judge, StreamPart, Upload, WantsPermission};
use lean_shell::session::Mods;

use inlet::{Backlog, Inlet, Outlet};
use order::Order;
use patience::Patience;

use super::ahead::{Ahead, Begun};
use super::flows::Flows;
use super::help::{Common, Help};
use super::uploads::{self, Uploads};
use super::*;
use crate::hand;

mod bye;
mod coming;
mod desk;
mod far;
mod inlet;
mod menu;
mod order;
mod packed;
mod pads;
mod patience;
mod picture;
mod rest;

/// The program, next to this one.
const PROGRAM: &str = "leanium-page";
/// Time for the fence and the greeting, and for the silence before a layout or
/// a row.
const GREETING: Duration = Duration::from_secs(10);
const LAYOUT: Duration = Duration::from_secs(20);
/// Time for the first layout in all, however long servers take and whatever the process says,
/// without that in which the user is asked something. Scripts may run for long before it.
const WHOLE_LAYOUT: Duration = Duration::from_secs(300);
const ROW: Duration = Duration::from_secs(30);
/// How often a wait looks whether the page is dropped.
const LOOK: Duration = Duration::from_millis(50);
/// Messages of the page process that may wait. Then it is not read any more.
const QUEUE: usize = 256;
/// Bytes of them.
const QUEUED: usize = 16 << 20;
/// Messages, and their bytes, that are kept while a layout or a row is waited for.
/// More is a fault.
const KEPT: usize = 16 * QUEUE;
const KEPT_BYTES: usize = 32 << 20;
/// Time for a row in all, whatever else the process says meanwhile, without that in
/// which the user is asked something.
const WHOLE_ROW: Duration = Duration::from_secs(90);
/// So long after a click or a key a page that leads elsewhere counts as led by
/// the user.
const ACTIVATION: Duration = Duration::from_secs(5);
/// Most pages in a row that lead on by `<meta http-equiv=refresh>`.
const REFRESHES: u32 = 20;
/// Requests of one page that the browser works on at once, half of them at most for its
/// far frames.
const REQUESTS: usize = 64;
/// Those of one process that wait for others to end, and their bytes. More are refused.
const WAITING: usize = 1024;
const WAITING_BYTES: usize = 16 << 20;
/// Keys and wheel turns that an answer can be about.
const RECENT: usize = 64;
/// Most bytes of the pictures of rows that wait to be made into tiles, and as many of those
/// that show frames of other sites. That is a window of 2880 by 1800 pixels; a larger one is
/// filled in several rounds.
const ROOM: usize = 24 << 20;
/// Most bytes kept from the end of the page's error pipe.
const MAX_SAID: usize = 64 << 10;

/// Whether the page of this address gets a process of its own. The browser's
/// own pages do not.
pub(super) fn wants(url: &str) -> bool {
    let starts = |scheme: &str| url.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme));
    starts("http://") || starts("https://")
}

fn told<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

fn window(v: Viewport) -> Window {
    Window { width: v.width, height: v.height, scale: v.device_pixel_ratio }
}

/// Reads what the page process says and wakes the thread of the page. When nobody
/// listens to it any more, it is still read to the end: what documents have written into
/// their storage before counts.
fn read(mut from: Receiver, to: Outlet<(u64, Up)>, mailbox: Arc<Mailbox>, mut help: Help) {
    let mut to = Some(to);
    loop {
        let envelope = match from.next::<FromHelper<Up>>() {
            Ok(Some(envelope)) => envelope,
            Err(lean_ipc::LinkError::Fault(fault)) => {
                eprintln!("leanium-window: invalid page IPC: {fault}");
                break;
            }
            _ => break,
        };
        let size = envelope.size;
        match envelope.message {
            Sent::Own(message) => match help.take(envelope.about, message) {
                Ok(None) => continue,
                Ok(Some(message)) => {
                    if to.as_ref().is_none_or(|to| !to.send(size, (envelope.about, message))) {
                        to = None;
                        continue;
                    }
                }
                Err(why) => {
                    eprintln!("leanium-window: a page process is not heard any more: {why}");
                    break;
                }
            },
            Sent::Control(Control::Stop | Control::Grant(_) | Control::Cancel) => continue,
        }
        mailbox.lock().news = true;
        mailbox.wake.notify_one();
    }
    // The end is news, too.
    drop(to);
    mailbox.lock().news = true;
    mailbox.wake.notify_one();
}

/// Drain even a noisy process. Keep the end so earlier warnings cannot
/// crowd out a fatal panic. Never pass the pipe through to the terminal.
fn tail(mut from: impl Read) -> VecDeque<u8> {
    let mut buffer = [0u8; 1024];
    let mut output = VecDeque::new();
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return output,
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return output,
        };
        let said = buffer.get_mut(..read).unwrap_or_default();
        for byte in said.iter_mut() {
            if !matches!(*byte, b'\n' | b'\t' | b' '..=b'~') {
                *byte = b'?';
            }
        }
        output.drain(..(output.len() + said.len()).saturating_sub(MAX_SAID));
        output.extend(said.iter().copied());
    }
}

/// Only the location written by the panic hook, never a payload, path or native log.
fn last_panic(output: &[u8]) -> Option<&str> {
    output.rsplit(|b| *b == b'\n').find_map(|line| {
        let site = std::str::from_utf8(line.strip_prefix(b"leanium-panic ")?).ok()?;
        let (file, position) = site.split_once(':')?;
        let (line, column) = position.split_once(':')?;
        let name = file.strip_suffix(".rs")?;
        let valid = !name.is_empty() && name.len() <= 100
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        (valid && line.parse::<u32>().is_ok() && column.parse::<u32>().is_ok()).then_some(site)
    })
}

fn page_error(log: &[u8]) -> Option<&'static str> {
    log.split(|b| *b == b'\n').any(|line| line == b"leanium-page: failed").then_some("leanium-page: failed")
}

/// Starts a program that shows pages, and greets it for as long as `wanted` says so.
pub(super) fn start_program(program: &PageProgram, instance: u32, wanted: impl Fn() -> bool) -> Result<Begun, String> {
    let path = match &program.path {
        Some(path) => path.clone(),
        None => std::env::current_exe().map_err(told)?.with_file_name(PROGRAM),
    };
    let (said, errors) = std::io::pipe().map_err(told)?;
    let flag = program.webgl.then_some("--webgl");
    let agent = (!program.user_agent.is_empty()).then(|| format!("--user-agent={}", program.user_agent));
    let args: Vec<&str> = flag.into_iter().chain(agent.as_deref()).chain(program.languages.iter().map(String::as_str)).collect();
    // Behind its fence it cannot look itself. Script may know it in any case.
    let zone = lean_sys::time_zone();
    let zone: Vec<_> = zone.iter().map(|name| ("TZ", name.as_str())).collect();
    let starting = program.processes.start();
    let (helper, socket) = Helper::start_with(&path, &args, &zone, Some(errors.as_fd())).map_err(told)?;
    let mut helper = starting.register(helper);
    // Else the pipe would not end with the process.
    drop(errors);
    let thread = std::thread::Builder::new().name("page errors".into()).stack_size(64 << 10);
    let pid = helper.id();
    thread.spawn(lean_sys::same_job(move || {
        let mut output = tail(said);
        let log = output.make_contiguous();
        if let Some(error) = page_error(log) { eprintln!("{error} (pid {pid})"); }
        if let Some(site) = last_panic(log) {
            eprintln!("leanium-window: page process {pid} last panic at {site}");
        }
        if log.split(|b| *b == b'\n').any(|line| line == b"leanium-invalid-ipc") {
            eprintln!("leanium-window: page process {pid} rejected browser IPC");
        }
    })).map_err(told)?;
    let (port, mut from) = lean_ipc::connect(socket, GREETING).map_err(told)?;
    let welcome = Welcome { protocol: PROTOCOL, build: BUILD, role: Role::Page, instance };
    greet_while(&port, &mut from, &welcome, GREETING, wanted).map_err(|error| match error {
        lean_ipc::LinkError::Gone => helper.disconnected(),
        other => told(other),
    })?;
    Ok((helper, port, from))
}

struct Process {
    /// Killed when this is dropped, see `bye` for what comes before.
    helper: super::processes::Registered,
    port: Port,
    /// How long [`Process::send`] waits for it to read.
    patience: Duration,
    from: Inlet<(u64, Up)>,
    /// What came while something else was waited for.
    backlog: Backlog<(u64, Up)>,
    /// Which layout an answer can be about.
    order: Order,
    mailbox: Arc<Mailbox>,
    /// Who asks the user.
    dialogs: Dialogs,
    /// One press shared by navigation, files, fullscreen and synchronous opens.
    pressed: Option<Instant>,
    /// The user has pressed something in the page.
    used: bool,
    /// A `beforeunload` is under way.
    leaving: bool,
    /// Questions that the user has not answered.
    asking: Arc<AtomicUsize>,
    /// What the browser knows of the documents in the process. Requests under way
    /// keep the policies that they have begun with.
    documents: Arc<Documents>,
    /// What it may have of those, and the ones that wait.
    loading: Share,
    turns: Backlog<(u64, Want)>,
    /// Answers that it gets while they arrive.
    flows: Arc<Flows>,
    /// Bodies of its requests that it sends when they are asked for.
    uploads: Arc<Uploads>,
    /// Its document is still arriving.
    arriving: Arc<coming::Way>,
    /// Of the page and all its frames.
    common: Common,
    /// When it was heard last.
    heard: Heard,
    /// What the page has asked the user for.
    desk: desk::Desk,
}

impl Process {
    fn start(
        (helper, port, from): Begun,
        mailbox: &Arc<Mailbox>,
        dialogs: &Dialogs,
        documents: Arc<Documents>,
        common: Common,
    ) -> Result<Process, String> {
        let (to, queue) = inlet::pipe(QUEUE, QUEUED);
        let theirs = mailbox.clone();
        let (tells, flows, uploads) = (port.clone(), Arc::new(Flows::default()), Arc::new(Uploads::default()));
        let draws = port.clone();
        let help = Help::new(
            documents.clone(),
            common.clone(),
            flows.clone(),
            uploads.clone(),
            move |about, message| send(&tells, about, message).is_ok(),
            move |about, message, file| send_with(&draws, about, message, file).is_ok(),
        );
        let heard = help.heard();
        let thread = std::thread::Builder::new().name("page-ipc".into()).stack_size(512 << 10);
        // What it starts works for this page.
        thread.spawn(lean_sys::same_job(move || read(from, to, theirs, help))).map_err(told)?;
        Ok(Process {
            helper,
            port,
            patience: GREETING,
            from: queue,
            backlog: Backlog::new(KEPT, KEPT_BYTES),
            order: Order::default(),
            mailbox: mailbox.clone(),
            pressed: None,
            dialogs: dialogs.clone(),
            used: false,
            leaving: false,
            asking: Arc::default(),
            documents,
            loading: Share::new(REQUESTS),
            turns: Backlog::new(WAITING, WAITING_BYTES),
            flows,
            uploads,
            arriving: Arc::default(),
            common,
            heard,
            desk: desk::Desk::default(),
        })
    }

    /// As [`send`], but the wait for a process that does not read ends when the
    /// page is dropped.
    fn send(&self, about: u64, message: Down) -> Result<(), String> {
        let message: FromBrowser<Down> = Sent::Own(message);
        let end = Instant::now() + self.patience;
        loop {
            match self.port.send(about, &message) {
                Err(SendError::Full) if Instant::now() < end && !self.mailbox.lock().quit => {
                    self.port.flush(LOOK);
                }
                sent => return sent.map_err(told),
            }
        }
    }

    /// The next message from the connection itself; the backlog is not looked
    /// at. It comes with its length. `patience` is for all that is waited for; the process
    /// cannot make the whole of it longer by saying something.
    fn receive(&mut self, patience: &mut Patience) -> Result<(usize, (u64, Up)), String> {
        patience.renew(Instant::now());
        loop {
            // While the user thinks, or something loads, the page cannot go on.
            let (began, asks) = (Instant::now(), self.asking.load(Ordering::Acquire) > 0);
            self.begin_waiting()?;
            // How long a server may be silent has a limit elsewhere.
            let loads = self.loading.held() > 0 || self.arriving.waits_for_server();
            if self.mailbox.lock().quit {
                return Err("the page is dropped".into());
            }
            let next = self.from.recv_timeout(LOOK);
            patience.passes(began, Instant::now(), asks, loads);
            if patience.is_used_up() {
                return Err("the page process takes too long".into());
            }
            match next {
                Ok((size, message)) => match self.serve(size, message)? {
                    Some(message) => return Ok((size, message)),
                    None => patience.renew(Instant::now()),
                },
                Err(RecvTimeoutError::Disconnected) => return Err(self.helper.disconnected()),
                Err(RecvTimeoutError::Timeout) if patience.is_over(Instant::now()) => return Err("the page process takes too long".into()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn contact(&mut self, request: lean_ipc::favor::Contact) -> Option<String> {
        if self.desk.is_strict || self.leaving { return None; }
        let route = self.mailbox.contact.get()?;
        let to = if request.action == "open" {
            let pressed = self.pressed.take().filter(|at| at.elapsed() < ACTIVATION)?;
            if !self.documents.first().may_open_tabs() { return None; }
            let mut to = self.documents.navigation(lean_ipc::frame_want::FIRST, &request.target, None, false, true)?;
            to.touched = Some(pressed);
            Some(to)
        } else if matches!(request.action.as_str(), "go" | "reload") {
            Some(self.documents.navigation(lean_ipc::frame_want::FIRST, &request.target, None, false, true)?)
        } else { None };
        Some(route.contact(request, to))
    }

    /// Does what does not wait for its turn: the page may not go on before that.
    /// Returns every other message.
    fn serve(&mut self, size: usize, message: (u64, Up)) -> Result<Option<(u64, Up)>, String> {
        match message {
            (about, Up::Favor(Favor::Contact(request))) => {
                let answer = self.contact(request).unwrap_or_default();
                let reply = lean_ipc::store::Kept::Part { bytes: answer.into_bytes(), last: true };
                self.send(about, Down::Kept(reply))?;
            }
            // Whether these may is for `far` to say.
            other @ (_, Up::Ask(_) | Up::Saved(_)) if self.desk.is_strict => return Ok(Some(other)),
            (_, Up::Ask(question)) => self.consent(question, &self.documents.first())?,
            (about, Up::Want(want)) => self.want(size, about, want)?,
            (about, Up::Favor(Favor::Read { file, start, length })) => self.read_file(about, file, start, length)?,
            (about, Up::Favor(Favor::Family { script, language })) => {
                let name = lean_paint::fallback_family(script, language.as_deref());
                self.send(about, Down::Bytes(name.map(String::into_bytes)))?;
            }
            (_, Up::Saved(saved)) => self.desk.save(saved)?,
            other => return Ok(Some(other)),
        }
        Ok(None)
    }

    /// What is there, without waiting.
    fn take(&mut self) -> Result<Option<(u64, Up)>, String> {
        if let Some(message) = self.backlog.pop() {
            return Ok(Some(message));
        }
        self.begin_waiting()?;
        loop {
            match self.from.try_recv() {
                Ok((size, message)) => {
                    if let Some(message) = self.serve(size, message)? {
                        return Ok(Some(message));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(mpsc::TryRecvError::Disconnected) => return Err(self.helper.disconnected()),
            }
        }
    }

    /// Makes a request of the page, once there is room for it.
    fn want(&mut self, size: usize, about: u64, want: Want) -> Result<(), String> {
        if self.turns.is_empty() {
            if let Some(turn) = self.loading.take(1) {
                return self.fetch(about, want, turn);
            }
        }
        if self.turns.push((size, (about, want))) {
            return Ok(());
        }
        self.flows.end(about);
        self.send(about, Down::Refused("too many requests at once".into()))
    }

    /// Makes the requests that have waited, as far as there is room now. When one ends
    /// the thread of the page is woken, so it comes here.
    fn begin_waiting(&mut self) -> Result<(), String> {
        while !self.turns.is_empty() {
            let Some(turn) = self.loading.take(1) else { break };
            let Some((about, want)) = self.turns.pop() else { break };
            self.fetch(about, want, turn)?;
        }
        Ok(())
    }

    /// Makes a request on a thread of its own, and sends what the page may have of the
    /// answer.
    fn fetch(&self, about: u64, want: Want, turn: Taken) -> Result<(), String> {
        if want.stream {
            return self.stream(about, want, turn);
        }
        let (documents, port, mailbox) = (self.documents.clone(), self.port.clone(), self.mailbox.clone());
        let common = self.common.clone();
        let body = match self.body(about, &want, &lean_net::CancelHandle::new()) {
            Ok(body) => body,
            Err(why) => return self.send(about, Down::Refused(why)),
        };
        // The browser waits a moment for it before it ends.
        let left = if want.outlives { lean_shell::Left::of_request() } else { None };
        if want.outlives && left.is_none() {
            return self.send(about, Down::Refused("too much is sent with keepalive".into()));
        }
        let spawned = std::thread::Builder::new().name("page-fetch".into()).spawn(move || {
            // A page that is gone hears nothing of it.
            let (upload, open) = body.unzip();
            let answer = documents.fetch_with(want, upload);
            drop(open);
            // Until all of it is sent.
            let carried = common.carry(answer.as_ref().map_or(0, |(_, body)| body.len()));
            let _ = match answer {
                Ok(_) if carried.is_none() => send(&port, about, Down::Refused("too much is loaded at once".into())),
                Ok((got, body)) => send(&port, about, Down::Got(got))
                    .and_then(|()| body.chunks(MAX_PIECE).try_for_each(|piece| send(&port, about, Down::Piece(piece.to_vec())))),
                Err(why) => send(&port, about, Down::Refused(why)),
            };
            drop(left);
            // Before the bell: another one may wait for this place.
            drop(turn);
            mailbox.lock().news = true;
            mailbox.wake.notify_one();
        });
        spawned.map(drop).map_err(told)
    }

    /// The body of a request, if that is still with the process.
    fn body(&self, about: u64, want: &Want, cancel: &lean_net::CancelHandle) -> Result<Option<(Upload, uploads::Open)>, String> {
        if want.length == 0 {
            return Ok(None);
        }
        let port = self.port.clone();
        let ask = move |from, length| send(&port, about, Down::Send { from, length }).is_ok();
        self.uploads.open(about, want.length, cancel, ask).map(Some).ok_or_else(|| "two bodies for one request".into())
    }

    /// The same for an answer that is sent on as it arrives, for as long as that takes.
    fn stream(&self, about: u64, want: Want, turn: Taken) -> Result<(), String> {
        let Some(flow) = self.flows.get(about) else { return self.send(about, Down::Refused("too many requests at once".into())) };
        let (documents, port, mailbox) = (self.documents.clone(), self.port.clone(), self.mailbox.clone());
        let (common, flows) = (self.common.clone(), self.flows.clone());
        let body = match self.body(about, &want, &flow.cancel) {
            Ok(body) => body,
            Err(why) => {
                flows.end(about);
                return self.send(about, Down::Refused(why));
            }
        };
        let spawned = std::thread::Builder::new().name("page-stream".into()).spawn(move || {
            let ring = || {
                mailbox.lock().news = true;
                mailbox.wake.notify_one();
            };
            let (mut turn, mut place, mut large) = (Some(turn), None, false);
            let (upload, open) = body.unzip();
            let done = documents.stream(want, upload, &flow.cancel, &mut |part| match part {
                StreamPart::Head(got) => {
                    let sent = send(&port, about, Down::Got(got)).is_ok();
                    // It may last. If there are many, others wait for it.
                    place = common.flows();
                    if place.is_some() {
                        drop(turn.take());
                        ring();
                    }
                    sent
                }
                StreamPart::Data(bytes) => {
                    // One that had to be looked at as a whole is here until all of it is taken.
                    let carried = if bytes.len() > WINDOW { common.carry(bytes.len()) } else { common.carry(0) };
                    large |= carried.is_none();
                    !large && bytes.chunks(MAX_PIECE).all(|piece| flow.wait_for(piece.len()) && send(&port, about, Down::Piece(piece.to_vec())).is_ok())
                }
            });
            drop(open);
            flows.end(about);
            let _ = match done {
                _ if large => send(&port, about, Down::Refused("too much is loaded at once".into())),
                Ok(()) => send(&port, about, Down::Done),
                Err(why) => send(&port, about, Down::Refused(why)),
            };
            drop((turn, place));
            ring();
        });
        spawned.map(drop).map_err(told)
    }

    /// Keeps a message for later.
    fn keep(&mut self, message: (usize, (u64, Up))) -> Result<(), String> {
        if matches!(message.1.1, Up::Favor(Favor::Save { .. })) {
            self.desk.link_waits();
        }
        if self.backlog.push(message) { Ok(()) } else { Err("the page process sends too much".into()) }
    }

    fn laid(&mut self) -> Result<Laid, String> {
        // How much is kept meanwhile has a limit, too.
        let mut patience = Patience::new(LAYOUT, WHOLE_LAYOUT);
        loop {
            match self.receive(&mut patience)? {
                (_, (_, Up::Laid(laid))) => {
                    self.order.begin();
                    return Ok(laid);
                }
                (_, (_, Up::Picture(_))) => return Err("a picture that nobody asked for".into()),
                other => self.keep(other)?,
            }
        }
    }

    /// The last layout is taken in; the page may send the next.
    fn shown(&mut self) -> Result<(), String> {
        self.send(0, Down::Shown)?;
        self.order.shown();
        Ok(())
    }

    /// Asks for a row and returns its pixels, `width` * `height` of them. `None` if
    /// there are none, or a newer layout is there: its rows are asked for with that.
    /// `known` is its look as it is known here.
    fn row(&mut self, row: u32, width: u32, height: u32, known: Option<u64>) -> Result<Option<Answer>, String> {
        if self.order.is_old() {
            return Ok(None);
        }
        self.picture(u64::from(row) + 1, Down::Row(row, known), (width, height), Some(row))
    }

    /// The same for something that does not scroll. That is only asked for before the page
    /// may send another layout.
    fn pad(&mut self, index: u32, size: (u32, u32)) -> Result<Option<Vec<u8>>, String> {
        match self.picture(PADS + u64::from(index), Down::Pad(index), size, None)? {
            Some(Answer::Pixels(rgba)) => Ok(Some(rgba)),
            _ => Ok(None),
        }
    }

    /// The same for a part at another scale. The first `None` if a newer layout is there, the
    /// second if the page cannot paint it.
    fn sharp(&mut self, part: lean_ipc::still::Sharp) -> Result<Option<Option<Vec<u8>>>, String> {
        if self.order.is_old() {
            return Ok(None);
        }
        let answer = self.picture(SHARPS, Down::Sharp(part), part.size, None)?;
        Ok((!self.order.is_old()).then_some(match answer {
            Some(Answer::Pixels(rgba)) => Some(rgba),
            _ => None,
        }))
    }

    /// Asks for a picture and waits for it.
    fn picture(&mut self, about: u64, ask: Down, size: (u32, u32), row: Option<u32>) -> Result<Option<Answer>, String> {
        let known = matches!(ask, Down::Row(_, Some(_)));
        self.send(about, ask)?;
        let (mut painting, mut patience) = (Painting::new(size), Patience::new(ROW, WHOLE_ROW));
        let mut begun = false;
        loop {
            let (number, news) = match self.receive(&mut patience)? {
                (_, (number, Up::Picture(news))) => (number, news),
                other => {
                    if let (_, (_, Up::Laid(laid))) = &other {
                        self.order.comes(laid.content)?;
                    }
                    self.keep(other)?;
                    continue;
                }
            };
            if number != about {
                return Err("another picture".into());
            }
            let picture = match news {
                News::Head(head) => {
                    if !std::mem::replace(&mut begun, true) && row.is_some_and(|row| self.order.is_of_next(row, head.size)) {
                        painting = Painting::new(head.size);
                    }
                    painting.head(&head)
                }
                News::Piece(bytes) => painting.piece(&bytes),
                News::Nothing => {
                    self.order.answered()?;
                    return Ok(None);
                }
                News::Same if known && !begun => {
                    let is_current = self.order.answered()?;
                    return Ok(is_current.then_some(Answer::Same));
                }
                News::Same => return Err("the same as nothing".into()),
                News::Change(_) => return Err("a change that nobody asked for".into()),
            };
            if let Some(picture) = picture.map_err(told)? {
                let is_current = self.order.answered()?;
                return match picture.pixels {
                    Pixels::Plain => Ok(is_current.then_some(Answer::Pixels(picture.bytes))),
                    Pixels::Layered if row.is_some() => Ok(is_current.then_some(Answer::Layered(picture.bytes))),
                    _ => Err("pixels that were not agreed on".into()),
                };
            }
        }
    }
}

fn send(port: &Port, about: u64, message: Down) -> Result<(), String> {
    send_with(port, about, message, None)
}

/// The same with an open file.
fn send_with(port: &Port, about: u64, message: Down, file: Option<OwnedFd>) -> Result<(), String> {
    let message: FromBrowser<Down> = Sent::Own(message);
    loop {
        let files = file.as_ref().map(OwnedFd::try_clone).transpose().map_err(told)?;
        match port.send_with(about, &message, files.into_iter().collect()) {
            Err(SendError::Full) if port.flush(GREETING) => {}
            sent => return sent.map_err(told),
        }
    }
}

/// What a page process says to the question for a picture.
enum Answer {
    Pixels(Vec<u8>),
    Layered(Vec<u8>),
    /// It looks as it did.
    Same,
}

/// The rows as the page process has painted them last, as far as that is known.
#[derive(Default)]
struct Rows(BTreeMap<u32, Painted>);

struct Painted {
    look: u64,
    /// Frames of other sites are seen through it.
    holes: bool,
    /// The packed pixels include a second plane for the backdrop.
    layered: bool,
    /// Its pixels, if it has such holes. Not all are kept.
    raw: Option<packed::Packed>,
    /// What was put below it last, and the color below that.
    below: Option<(Vec<far::Below>, [u8; 3])>,
}

impl Rows {
    /// Bytes of what is kept.
    fn bytes(&self) -> usize {
        self.0.values().filter_map(|p| p.raw.as_ref()).map(packed::Packed::bytes).sum()
    }

    /// Keeps no more than [`ROOM`], those that are near the view.
    fn trim(&mut self, view: &std::ops::Range<u32>) {
        let gap = |r: u32| view.start.saturating_sub(r).max(r.saturating_sub(view.end.saturating_sub(1)));
        let mut all = self.bytes();
        while all > ROOM {
            let far = self.0.iter_mut().filter(|(_, p)| p.raw.is_some()).max_by_key(|(r, _)| gap(**r));
            let Some(raw) = far.and_then(|(_, p)| p.raw.take()) else { break };
            all = all.saturating_sub(raw.bytes());
        }
    }
}

/// A page that is shown, and its process.
struct Remote<'a> {
    id: PageId,
    process: Process,
    images: ImageStore,
    fonts: &'a FontContext,
    url: String,
    /// The window as it is.
    viewport: Viewport,
    /// Where the window is scrolled to.
    scroll: (f32, f32),
    scene: Arc<Scene>,
    /// The layout that was sent to the window last.
    layout: u64,
    /// The number of the last command that was passed on, of the last one that
    /// was answered, and whether the page had nothing to do then.
    passed: u64,
    echoed: u64,
    idle: bool,
    probe: patience::Probe,
    /// What was sent: keys, turns of the wheel, and whether the answer to a
    /// copy, a script or a search is still open.
    keys: VecDeque<(u64, Key, Mods)>,
    wheels: VecDeque<(u64, (f32, f32), bool)>,
    copies: bool,
    evals: usize,
    /// The page was given something of an extension.
    extended: bool,
    /// The developer tools read its console.
    watched: bool,
    searches: usize,
    /// The window waits to hear where a link is.
    seeks_link: bool,
    /// What is drawn over the page.
    overlay: Overlay,
    /// The user looks for something in the page.
    finding: bool,
    /// Pages that have led here by themselves.
    refreshes: u32,
    /// Its frames of other sites.
    far: far::Far,
    /// The rows of the scene as the page has painted them. They are seen through where
    /// such a frame is.
    rows: Rows,
    /// What does not scroll with the page.
    pads: pads::Pads,
    /// What is done while nobody looks at it.
    rest: rest::Rest,
    /// Its document, as long as that arrives.
    coming: coming::Coming,
}

/// The size of everything. How large that can be was checked when it was read.
fn geometry(laid: &Laid, scale: f32) -> Geometry {
    Geometry { content: laid.content, scale, shift: 0 }
}

/// The part of an area that is on a page of this size. A click there does not
/// reach the bars of the window.
fn on_page([x, y, width, height]: [f32; 4], size: (f32, f32)) -> Option<Rect> {
    let (left, top) = (x.max(0.0), y.max(0.0));
    let (right, bottom) = ((x + width).min(size.0), (y + height).min(size.1));
    (left < right && top < bottom).then(|| Rect::new(left, top, right - left, bottom - top))
}

/// The rows that are seen.
fn view_rows(viewport: Viewport, scroll: f32) -> std::ops::Range<u32> {
    let px = |css: f32| (css.max(0.0) * viewport.device_pixel_ratio).ceil() as u32;
    let first = px(scroll) / TILE;
    first..first.saturating_add(px(viewport.height).div_ceil(TILE)).saturating_add(1)
}

impl Remote<'_> {
    /// Gets a row and puts it into the scene. Returns whether it did.
    fn record(&mut self, scene: &Scene, row: u32) -> Result<bool, String> {
        let g = scene.geometry();
        if row >= g.content.1.div_ceil(TILE) || scene.is_fresh(row) {
            return Ok(false);
        }
        let (width, height) = (g.content.0, g.content.1.saturating_sub(row * TILE).min(TILE));
        let view = view_rows(self.viewport, self.scroll.1);
        // The window asks again once it has made tiles of some.
        if !scene.make_room(row, width as usize * height as usize * 4, ROOM, &view) {
            return Ok(false);
        }
        let known = self.rows.0.get(&row).filter(|p| scene.knows(row) && (!p.holes || p.raw.is_some()));
        let (known, holes) = (known.map(|p| p.look), known.is_some_and(|p| p.holes));
        let (rgba, layered) = match self.process.row(row, width, height, known)? {
            Some(Answer::Pixels(rgba)) => (rgba, false),
            Some(Answer::Layered(rgba)) => (rgba, true),
            // What is below may be another picture.
            Some(Answer::Same) if holes => {
                if !self.is_below(scene, row) || !scene.keep(row, None) {
                    self.compose(scene, row)?;
                }
                return Ok(true);
            }
            Some(Answer::Same) => return Ok(scene.keep(row, None)),
            None => return Ok(false),
        };
        let looks = scene::looks(&rgba, width);
        let painted = Painted { look: scene::look(&looks), holes: false, layered, raw: None, below: None };
        if !layered && rgba.chunks_exact(4).all(|p| p[3] == 255) {
            self.rows.0.insert(row, painted);
            self.put(scene, row, rgba, looks)?;
        } else {
            self.rows.0.insert(row, Painted { holes: true, raw: Some(packed::Packed::new(&rgba)), ..painted });
            self.compose(scene, row)?;
            self.rows.trim(&view);
        }
        Ok(true)
    }

    /// Has a part of the page painted at another scale, and hands it to the window.
    fn sharpen(&mut self, part: &Sharp, post: &Post) -> Result<(), String> {
        let (r, size) = (part.region, (part.region.width, part.region.height));
        let asked = lean_ipc::still::Sharp { fixed: part.fixed, scale: part.scale, at: (r.x, r.y), size };
        let Some(rgba) = self.process.sharp(asked)? else { return Ok(()) };
        post.send(PageEvent::Sharp(part.key, rgba.and_then(|rgba| Tile::of(&rgba, size.0, size.1))));
        Ok(())
    }

    /// Puts the pixels of a row into the scene.
    fn put(&mut self, scene: &Scene, row: u32, rgba: Vec<u8>, looks: Vec<u64>) -> Result<(), String> {
        if scene.keep(row, Some(&looks)) {
            return Ok(());
        }
        let (g, bytes) = (scene.geometry(), rgba.len());
        let (width, height) = (g.content.0, g.content.1.saturating_sub(row * TILE).min(TILE));
        let id = self.images.add_rgba(width, height, rgba).map_err(told)?;
        let mut list = DisplayList::new();
        let css = |px: u32| px as f32 / g.scale;
        list.image(id, Rect::new(0.0, 0.0, css(width), css(height)), None, Sampling::Pixelated);
        let assets = RasterAssets::new(&list, self.fonts, &self.images);
        // The assets keep it; the next one gets another number.
        self.images.remove(id);
        scene.put_picture(row, Band { list: Arc::new(list), assets, scale: g.scale, page: current_job() }, bytes, looks);
        Ok(())
    }

    /// Makes a scene of a layout, with the rows that are seen, and returns what
    /// tells the window of it.
    fn show_layout(&mut self, laid: &Laid, time: Duration) -> Result<PageEvent, String> {
        // The page was laid out for this window; it may be an older one.
        let window = laid.window;
        let viewport = Viewport { width: window.width, height: window.height, device_pixel_ratio: window.scale };
        let geometry = geometry(laid, viewport.device_pixel_ratio);
        let scene = Arc::new(Scene::after(&self.scene, geometry));
        let count = geometry.content.1.div_ceil(TILE);
        self.rows.0.retain(|row, _| *row < count);
        let [_, r, g, b] = laid.background.to_be_bytes();
        self.far.ground = [r, g, b];
        if self.rest.is_seen() {
            for row in view_rows(viewport, self.scroll.1) {
                self.record(&scene, row)?;
            }
            self.show_pads(&scene, &laid.pads)?;
        } else {
            // The first one, or it was sent before the page process knew.
            scene.clear();
        }
        self.scene = scene;
        self.layout = next_id();
        let g = self.scene.geometry();
        let css = |px: u32| px as f32 / g.scale;
        Ok(PageEvent::Layout(Box::new(LayoutInfo {
            layout: self.layout,
            scene: self.scene.clone(),
            viewport,
            content: (css(g.content.0), css(g.content.1)),
            content_px: g.content,
            background: 0xff00_0000 | laid.background,
            bars: laid.bars,
            url: self.url.clone(),
            title: laid.title.clone(),
            anchor: laid.anchor,
            overlay: self.marks(),
            failed: false,
            time,
        })))
    }

    /// Hands on the files and pages that have arrived.
    fn send_saved(&mut self, post: &Post) {
        for update in self.saved() {
            post.send(PageEvent::Update(self.passed, update));
        }
    }

    /// Takes in what the page process says.
    fn hear(&mut self, about: u64, message: Up, post: &Post) -> Result<(), String> {
        if !matches!(message, Up::Alive) {
            self.rest.changed();
        }
        match message {
            Up::Alive => self.probe.answered(Instant::now()),
            Up::Laid(laid) => {
                self.process.order.begin();
                let event = self.show_layout(&laid, Duration::ZERO)?;
                post.send(event);
                self.process.shown()?;
            }
            Up::Shifts(all) => {
                if self.shift(&all) && self.rest.is_seen() {
                    self.scene.announce();
                    (post.waker)();
                }
            }
            Up::Done { quiet } => {
                // An answer to nothing is none.
                if about <= self.passed && about >= self.echoed {
                    self.echoed = about;
                    self.idle = quiet;
                    let mut s = self.process.mailbox.lock();
                    s.done = s.done.max(about.min(s.sent));
                }
            }
            Up::Picture(_) => return Err("a picture that nobody asked for".into()),
            // Answered where they arrive.
            Up::Ask(_) | Up::Want(_) | Up::Saved(_) | Up::Meta(..) => {}
            Up::Socket(_) | Up::Decoder(_) | Up::Decode(_) | Up::Speaker(_) | Up::Studio(_) | Up::Gl(_) | Up::Keep(_) | Up::Query(_) | Up::Cast(_) | Up::Serve(_) | Up::Flow(_) | Up::Part(_) | Up::Work(_) => {}
            Up::Favor(favor) => {
                if matches!(favor, Favor::Save { .. }) {
                    // The page has made these before, so the press is for one of them.
                    self.send_saved(post);
                    self.process.desk.link_heard();
                }
                if let Some(event) = self.favor(about, favor)? {
                    post.send(event);
                }
            }
            // No frame had a use for it, nor anything in the page.
            Up::Far(Word::Unused(turn)) => {
                if let Some(at) = self.wheels.iter().position(|w| w.0 == turn) {
                    let (_, delta, notched) = self.wheels.remove(at).unwrap_or_default();
                    post.send(PageEvent::Update(turn | LATE, Update::WheelDefault { delta, notched }));
                }
            }
            Up::Far(Word::Screen(said)) if about == 0 => self.far.screen(None, said, &mut self.process.pressed),
            Up::Far(Word::Sheets(sheets)) if about == 0 => {
                let may = self.process.desk.is_printing(sheets.job) || (sheets.job == 0 && self.process.documents.first().may_save());
                self.far.print(*sheets, may);
            }
            Up::Far(word) => self.far.from_page(about, word),
            Up::Rest(reply) => self.rested(about, reply, post),
            Up::Icon(icon) => post.send(PageEvent::Icon(icon.map(|i| i.into_pixels().into()))),
            // The browser takes it if somebody reads the page.
            Up::Access(tree) => post.send(PageEvent::Update(self.passed, Update::Access(Arc::new(tree)))),
            Up::Link(area) => {
                if std::mem::take(&mut self.seeks_link) {
                    let content = self.scene.geometry();
                    let css = |px: u32| px as f32 / content.scale;
                    let size = (css(content.content.0), css(content.content.1));
                    post.send(PageEvent::LinkRect(area.and_then(|a| on_page(a, size))));
                }
            }
            Up::Tell(tell) => {
                let hovers = matches!(tell, Tell::Hover { .. });
                // Over a frame, that has the word.
                if let Some(update) = self.weigh(about, tell).filter(|u| !hovers || self.far.hover(u)) {
                    post.send(PageEvent::Update(about, update));
                }
            }
        }
        Ok(())
    }

    /// What of this the browser is to do.
    fn weigh(&mut self, about: u64, tell: Tell) -> Option<Update> {
        Some(match tell {
            Tell::Listens(bits) => Update::Listens(hand::listens(bits)),
            Tell::Navigate { url, post, form, new_tab, replace, refresh, by, no_referrer } => {
                let mut to = self.process.documents.navigation(by, &url, post, form, new_tab)?;
                hand::restrict_referrer(&mut to, new_tab && no_referrer);
                to.touched = self.process.pressed.take().filter(|at| at.elapsed() < ACTIVATION);
                if refresh {
                    to.refreshes = if self.process.used { 1 } else { self.refreshes.saturating_add(1) };
                    if to.refreshes > REFRESHES {
                        return None;
                    }
                }
                Update::Navigate { to, new_tab, replace }
            }
            Tell::Reload => Update::Reload(self.process.documents.first().space()),
            Tell::Travel(delta) => Update::Travel(delta.clamp(-100, 100)),
            Tell::SameDocument { url, state, push } => {
                self.process.documents.first().may_rename(&url).then_some(Update::SameDocument { url, state, push })?
            }
            Tell::Title(title) => Update::Title(title),
            Tell::Hover { cursor, link } => Update::Hover { cursor: hand::cursor(cursor), link },
            Tell::ScrollTo(x, y) => Update::ScrollTo(x.max(0.0), y.max(0.0)),
            // The key and the distance are those that were sent.
            Tell::KeyDefault => {
                let at = self.keys.iter().position(|k| k.0 == about)?;
                let (_, key, mods) = self.keys.remove(at)?;
                Update::KeyDefault(key, mods)
            }
            Tell::WheelDefault => {
                let at = self.wheels.iter().position(|w| w.0 == about)?;
                let (_, delta, notched) = self.wheels.remove(at)?;
                Update::WheelDefault { delta, notched }
            }
            // Once, after the user has copied or cut.
            Tell::Clipboard(text) => {
                std::mem::take(&mut self.copies).then_some(Update::Clipboard(text))?
            }
            Tell::Copied { text, html } => {
                std::mem::take(&mut self.copies).then(|| Update::Copied(Box::new((text, html))))?
            }
            Tell::Menu { link, image, video, selected, field, by } => {
                Update::Menu(Box::new(menu::judged(&self.process.documents, by, link, image, video, selected, field)))
            }
            Tell::Evaluated(result) => {
                self.evals = self.evals.checked_sub(1)?;
                Update::Evaluated(result)
            }
            Tell::Console(line) => self.watched.then_some(Update::Console(line))?,
            // Only from a page that was given something of an extension. What it may ask for is
            // up to the browser, see `ext::host`.
            Tell::Extension(text) => self.extended.then_some(Update::Extension(text))?,
            // Its far frames speak for themselves, see `far::Far::weigh`.
            Tell::ExtensionIn { frame, parent, document, gone, text } => {
                if frame == 0 || self.far.is_far(frame) {
                    return None;
                }
                let url = if gone { String::new() } else { self.process.documents.get_near(document)?.world_url()?.to_owned() };
                Update::ExtensionIn(Box::new(FrameSaid { frame, parent, document, gone, url, text }))
            }
            // A page that the user has not used cannot keep him.
            Tell::Leave(leave) => {
                std::mem::take(&mut self.process.leaving).then_some(Update::Leave(leave || !self.process.used))?
            }
            // Whether the user has done something is up to the window, which answers.
            // Those numbers are for far frames.
            Tell::Permission { number, .. } if far::asks::is_far(number) => return None,
            Tell::Permission { number, what, title, body } => {
                let mut ask = hand::asked(what, title, body);
                let judge = if let PermissionAsk::SecurityKey { by, cross, .. } = &mut ask {
                    let caller = self.process.documents.get_near(*by)?;
                    *cross = caller.cross_origin_frame();
                    caller
                } else { self.process.documents.first() };
                let origin = judge.asks_as(&ask)?;
                Update::Permission(Box::new(WantsPermission { number, origin, ask }))
            }
            // For the site that the browser has loaded, whatever the page says, and only if
            // the user has done anything there.
            Tell::Address(address) => self.process.used.then(|| Update::Address(self.process.documents.first().origin(), address))?,
            Tell::AddressField(field) => Update::AddressField(field.map(|f| self.login_field(&f))),
            Tell::Login { name, password } => {
                let origin = self.process.documents.first().origin();
                self.process.used.then_some(Update::Login(Login { origin, name, password }))?
            }
            Tell::LoginField(field) => Update::LoginField(field.map(|f| self.login_field(&f))),
            Tell::NewField(new) => Update::NewPassword(new.map(|n| {
                Box::new(NewPassword { field: self.login_field(&n.field), sure: n.sure, rules: n.rules })
            })),
            Tell::Words(words) => Update::Words(words.map(Box::new)),
            // Both were measured when they were read, see `lean_ipc::stage`.
            Tell::Playing(playing) => Update::Playing(playing.map(Box::new)),
            Tell::Film(film) => Update::Film(Box::new(film)),
            // The origin is that of the document that the browser gave out under the number.
            Tell::Outside { url, by } => {
                let judge = self.process.documents.get(by).filter(|j| j.may_open_tabs())?;
                self.process.pressed.take().filter(|at| at.elapsed() < ACTIVATION)?;
                Update::Outside { to: Box::new(Navigation::to(url)), origin: judge.origin() }
            }
            // Only with the button down that went down on the page. The window looks once more.
            Tell::Drag(start) => self.far.drag_begins(None).then(|| Update::Drag(Box::new(start)))?,
            Tell::DragTold { effect, dropped } => self.far.drag_told(None, dropped).then_some(Update::DragTold { effect, dropped })?,
            Tell::Block(area) => Update::Block(area.map(|[x, y, width, height]| Rect::new(x, y, width, height))),
            Tell::Contains(yes) => {
                self.searches = self.searches.checked_sub(1)?;
                Update::Contains(yes)
            }
        })
    }

    /// A field, with the origin of the page as the browser knows it.
    fn login_field(&self, f: &Field) -> LoginField {
        let ([x, y, width, height], origin) = (f.area, self.process.documents.first().origin());
        LoginField { origin, number: f.number, rect: Rect::new(x, y, width, height), fixed: f.fixed, led: f.led }
    }

    /// Notes what was sent, to judge answers by.
    fn note(&mut self, number: u64, command: &Command) {
        let presses = match command {
            Command::Mouse { kind: MouseKind::Down(_), .. } | Command::Compose { acts: true, .. } => true,
            Command::Touch(_, Touch::Press | Touch::More | Touch::Less) | Command::Enter(..) | Command::Respell(_) | Command::Video(..) => true,
            Command::Key { key, down: true, .. } | Command::Paste { key, .. } => *key != Key::Escape && !key.is_modifier(),
            _ => false,
        };
        if presses {
            self.process.used = true;
            self.process.pressed = Some(Instant::now());
        }
        match command {
            Command::Scroll(x, y) => self.scroll = (*x, *y),
            Command::Key { key, mods, down: true, .. } | Command::Paste { key, mods, .. } => {
                if far::is_copy(key, *mods) {
                    self.copies = true;
                }
                if self.keys.len() >= RECENT {
                    self.keys.pop_front();
                }
                self.keys.push_back((number, key.clone(), *mods));
            }
            Command::Wheel { delta, notched, .. } => {
                if self.wheels.len() >= RECENT {
                    self.wheels.pop_front();
                }
                self.wheels.push_back((number, *delta, *notched));
            }
            Command::Leave => self.process.leaving = true,
            Command::Eval(_) => self.evals += 1,
            Command::Extension(_) => self.extended = true,
            Command::Watch(on) => self.watched = *on,
            Command::Contains(_) => self.searches += 1,
            Command::Find(words) => {
                self.finding = !words.is_empty();
                self.far.seek(words);
            }
            _ => {}
        }
    }

    /// Passes a command on. False if it is of no use to the page process.
    fn pass(&mut self, number: u64, command: &Command) -> Result<bool, String> {
        match command {
            Command::Resize(to) => {
                self.viewport = *to;
                self.process.send(number, Down::Resize(window(*to)))?;
            }
            Command::Fullscreen(answer) => {
                self.far.answer_screen(*answer);
                return Ok(false);
            }
            Command::Permission { number, answer } if self.far.answer_wish(*number, answer) => return Ok(false),
            Command::Drag { drag, mods, files } => {
                self.far.drag((**drag).clone(), *mods, files);
                if !self.drag_on(number)? {
                    return Ok(false);
                }
            }
            Command::ExtensionIn { frame, text } if self.far.tell_world(*frame, text) => return Ok(false),
            // It is in a far frame.
            Command::FindNext { back } if self.far.seek_next(*back) => return Ok(false),
            // The page does not see what is typed into a frame of another site.
            other if self.far.takes(number, other) => return Ok(false),
            other => {
                self.far.note(number, other);
                let message = match self.deed(other) {
                    Some(deed) => Down::Deed(deed),
                    None => match hand::act(other) {
                        Some(act) => Down::Act(act),
                        None => return Ok(false),
                    },
                };
                self.note(number, other);
                self.process.send(number, message)?;
            }
        }
        self.passed = number;
        Ok(true)
    }

    /// Sends the page process what it is to know of a drag now. Returns whether that was anything.
    fn drag_on(&mut self, number: u64) -> Result<bool, String> {
        let mut any = false;
        for (drag, mods, files) in self.far.drag_on() {
            let mut mine = Vec::new();
            if drag.step == Step::Drop {
                (self.process.used, self.process.pressed) = (true, Some(Instant::now()));
                mine = self.process.desk.drop_files(&files);
            }
            let Some(act) = hand::act(&Command::Drag { drag: Box::new(drag), mods, files: mine }) else { continue };
            self.process.send(number, Down::Act(act))?;
            any = true;
        }
        Ok(any)
    }

    /// Asks the page process where a link is.
    fn find_link(&mut self, number: u64, text: String) -> Result<(), String> {
        self.process.send(number, Down::FindLink(text))?;
        (self.passed, self.seeks_link) = (number, true);
        Ok(())
    }

    fn check_page(&mut self) -> Result<Instant, String> {
        let p = &self.process;
        let user = p.asking.load(Ordering::Acquire) > 0;
        let server = p.loading.held() > 0 || p.arriving.waits_for_server();
        let (send, next) = self
            .probe
            .check(Instant::now(), self.rest.is_seen(), user, server)?;
        if send {
            p.send(0, Down::Probe)?;
        }
        Ok(next)
    }

    fn quiet(&self) -> bool {
        self.idle && self.passed == self.echoed && self.process.loading.held() == 0 && self.process.turns.is_empty() && !self.process.arriving.is_going() && self.far.is_quiet()
    }
}

/// Shows the document in its own process. Startup can fail even after the
/// first layout has been posted. The caller reports that loss to the window.
#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    shared: &Shared,
    arrived: Arrived,
    to: &Navigation,
    viewport: Viewport,
    visible: bool,
    forms: Vec<FormValue>,
    mailbox: &Arc<Mailbox>,
    cancel: &Cancel,
    dialogs: &Dialogs,
    post: &Post,
    fonts: &mut Fonts,
    storage: TabStorage,
    ahead: Option<Ahead>,
) -> Result<(), String> {
    let started = Instant::now();
    // The browser waits for the end of it before it ends itself.
    let _open = shared.pages.clone();
    let judge = arrived.judge();
    let (tally, hides) = (judge.tally(), judge.hides());
    let most = arrived.most_bytes();
    let notifications = arrived.notifications() as u8;
    let came = arrived.came(&to.url);
    let world = arrived.world().map(|w| (w.own, w.text.clone())).filter(|(_, text)| text.len() <= MAX_WORLD);
    let extended = world.is_some();
    let (mut whole, body) = arrived.into_parts(most)?;
    if cancel.is_cancelled() {
        return Ok(());
    }
    // The fragment is not sent to the server and may be missing after a redirect.
    let address = whole.made.as_mut().unwrap_or(&mut whole.url);
    if let Some((_, fragment)) = to.url.split_once('#').filter(|_| !address.contains('#')) {
        *address = format!("{address}#{fragment}");
    }
    let url = address.clone();
    let begun = match ahead {
        Some(ahead) => ahead.take()?,
        None => start_program(&shared.page_program, post.id as u32, || !mailbox.lock().quit)?,
    };
    let process = Process::start(begun, mailbox, dialogs, Arc::new(Documents::new(judge)), Common::of_tab(storage))?;
    let (dark, less_motion) = (shared.dark.load(Ordering::Acquire), shared.reduces_motion.load(Ordering::Acquire));
    let far = far::Far::new(&shared.page_program, post.id as u32, dialogs, &process, (dark, less_motion), shared.session.load.load_images);
    process.send(0, Down::Open(Open {
        url: whole.url,
        made: whole.made,
        kind: whole.kind,
        charset: whole.charset,
        headers: whole.headers,
        sandbox: whole.sandbox,
        window: window(viewport),
        dark,
        less_motion,
        notifications,
        images: shared.session.load.load_images,
        freeze_after: u32::try_from(shared.session.freeze_after.as_millis()).unwrap_or(u32::MAX),
        hides,
        came,
        world,
    }))?;
    let coming = coming::Coming::start(None, body, process.port.clone(), process.arriving.clone(), mailbox.clone(), false, |part| match part {
        coming::Part::Bytes(bytes) => (0, Down::Data(bytes)),
        coming::Part::End(why) => (0, Down::All(why)),
    })?;
    let fonts = fonts.get_or_insert_with(FontContext::new);
    let scene = Arc::new(Scene::new(Geometry { content: (1, 1), scale: viewport.device_pixel_ratio, shift: 0 }));
    let mut remote = Remote {
        id: post.id,
        process,
        images: ImageStore::new(1 << 20),
        fonts,
        url,
        viewport,
        scroll: (0.0, 0.0),
        scene,
        layout: 0,
        passed: 0,
        echoed: 0,
        probe: patience::Probe::new(Instant::now()),
        idle: false,
        keys: VecDeque::new(),
        wheels: VecDeque::new(),
        copies: false,
        evals: 0,
        extended,
        watched: false,
        searches: 0,
        seeks_link: false,
        overlay: Overlay::default(),
        finding: false,
        refreshes: to.refreshes,
        far,
        rows: Rows::default(),
        pads: pads::Pads::default(),
        rest: rest::Rest::new(visible),
        coming,
    };
    let laid = remote.process.laid()?;
    // Unless the user comes back to it, the window begins there.
    remote.scroll.1 = laid.anchor.unwrap_or(0.0).min((laid.content.1 as f32 / viewport.device_pixel_ratio - viewport.height).max(0.0));
    let event = remote.show_layout(&laid, started.elapsed())?;
    post.send(PageEvent::Tally(tally));
    post.send(PageEvent::Loaded);
    post.send(event);
    remote.process.shown()?;
    remote.fill(&to.url, forms)?;
    if !visible {
        // A page process begins as one that is seen.
        remote.pass(0, &Command::Visible(false))?;
    }

    // After a fault the process is gone. The browser is told, and drops this page.
    let mut remote = Some(remote);
    let fail = |remote: &mut Option<Remote<'_>>, why: String| {
        if let Some(gone) = remote.take().filter(|_| !mailbox.lock().quit) {
            eprintln!("leanium-window: the process of page {} is given up: {why}", gone.id);
            post.send(PageEvent::Lost);
        }
    };
    loop {
        // What the page process has to say.
        while let Some(r) = remote.as_mut() {
            // Not faster than the window can hear of it. Then the process waits, too.
            while post.is_crowded() {
                if mailbox.lock().quit {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let heard = r.process.take().and_then(|m| match m {
                Some((about, message)) => {
                    let layout = matches!(message, Up::Laid(_));
                    r.hear(about, message, post)?;
                    // Painting may have filled the inbox again. Let the window and
                    // far frames have a turn, then resume even without a new wake.
                    if layout {
                        mailbox.lock().news = true;
                    }
                    Ok(!layout)
                }
                None => Ok(false),
            });
            match heard {
                Ok(true) => {}
                Ok(false) => break,
                Err(why) => fail(&mut remote, why),
            }
            if mailbox.lock().quit {
                return Ok(());
            }
        }
        if let Some(r) = remote.as_mut() {
            r.attend(post);
            r.send_saved(post);
            if let Err(why) = r.check_rest() {
                fail(&mut remote, why);
            }
        }
        let probe = match remote.as_mut().map(Remote::check_page).transpose() {
            Ok(next) => next,
            Err(why) => {
                fail(&mut remote, why);
                None
            }
        };
        let waits = remote.as_ref().and_then(|r| r.far.waits());
        let report = remote.as_mut().and_then(|r| r.report(post));
        let rest = remote.as_mut().and_then(|r| r.rest_pictures(Instant::now()));
        let prints = remote.as_ref().and_then(|r| r.far.print_waits());
        let turns = remote.as_ref().and_then(|r| r.far.turn_waits());
        let drags = remote.as_ref().and_then(|r| r.far.drag_waits());
        let (request, rows, sharp, ahead) = {
            let mut s = mailbox.lock();
            if s.quit {
                return Ok(());
            }
            // Keys wait until it is known whose they are, and all that comes after them.
            let now = Instant::now();
            let mut held = waits.filter(|_| far::is_typed(s.requests.front()));
            if held.is_some_and(|until| now >= until || far::is_too_much(&s.requests)) {
                held = None;
                if let Some(r) = remote.as_mut() {
                    r.far.give_up_keys(s.sent);
                }
            }
            // But not what is no input: to leave, or another size.
            let ahead = held.and_then(|_| far::overtakes(&s.requests));
            let has_next = if held.is_some() { ahead.is_some() } else { !s.requests.is_empty() };
            if !has_next && s.wanted.1.is_empty() && s.sharp.1.is_empty() && !s.news {
                s.quiet = remote.as_ref().is_none_or(|r| r.quiet());
                s = match held.into_iter().chain(report).chain(rest).chain(prints).chain(turns).chain(drags).chain(probe).min() {
                    Some(until) => mailbox.wake.wait_timeout(s, until.saturating_duration_since(now)).unwrap_or_else(|e| e.into_inner()).0,
                    None => mailbox.wake.wait(s).unwrap_or_else(|e| e.into_inner()),
                };
                s.quiet = false;
                // It may be a key.
                continue;
            }
            s.news = false;
            let request = match ahead {
                // Numbers only go up, so that it has that of the last one before the keys.
                Some(at) => s.requests.remove(at).map(|(_, request)| (remote.as_ref().map_or(0, |r| r.passed), request)),
                None if held.is_some() => None,
                None => s.requests.pop_front(),
            };
            let ahead = ahead.is_some();
            let mut rows = Vec::new();
            if request.is_none() {
                if remote.as_ref().is_some_and(|r| s.wanted.0 == r.layout) {
                    rows.append(&mut s.wanted.1);
                } else {
                    s.wanted.1.clear();
                }
            }
            let mut sharp = None;
            if request.is_none() && rows.is_empty() {
                if remote.as_ref().is_some_and(|r| s.sharp.0 == r.layout) {
                    sharp = s.sharp.1.pop_front();
                } else {
                    s.sharp.1.clear();
                }
            }
            (request, rows, sharp, ahead)
        };
        if let Some((number, request)) = request {
            let mut passed = false;
            if let Some(r) = remote.as_mut().filter(|_| ahead) {
                r.idle = false;
            }
            match request {
                Request::Session(command) => {
                    // Nothing keeps the user on a page whose process is gone.
                    if remote.is_none() && matches!(command, Command::Leave) {
                        post.send(PageEvent::Update(number, Update::Leave(true)));
                    }
                    if let Some(r) = remote.as_mut() {
                        if let Command::Visible(on) = &command {
                            r.look(*on, post);
                        }
                        match r.pass(number, &command) {
                            Ok(sent) => passed = sent,
                            Err(why) => fail(&mut remote, why),
                        }
                    }
                }
                Request::Relieve(pressure) => {
                    if let Some(Err(why)) = remote.as_mut().map(|r| r.relieve(pressure)) {
                        fail(&mut remote, why);
                    }
                }
                Request::AgentAction(..) | Request::ReadText(_) | Request::Translate(_) => {}
                Request::FindLink(text) => {
                    match remote.as_mut().map(|r| r.find_link(number, text)) {
                        Some(Ok(())) => passed = true,
                        Some(Err(why)) => fail(&mut remote, why),
                        None => {}
                    }
                    if !passed {
                        post.send(PageEvent::LinkRect(None));
                    }
                }
                // A failed process cannot authorize discarding the crash page.
                Request::Part => {
                    if let Some(Err(why)) = remote.as_mut().map(|r| r.part(number)) {
                        fail(&mut remote, why);
                    }
                }
                Request::Freeze(force) => match remote.as_ref().map(|r| r.freeze(force)) {
                    Some(Ok(())) => {}
                    Some(Err(why)) => fail(&mut remote, why),
                    None => post.send(PageEvent::Frozen(true)),
                },
                Request::Crash => fail(&mut remote, "a test wants that".into()),
            }
            // What was passed on is done when the page process says so.
            if !passed && !ahead {
                mailbox.lock().done = number;
            }
            continue;
        }
        // One after the other: something more important may come meanwhile.
        if let Some(Err(why)) = sharp.and_then(|part| remote.as_mut().map(|r| r.sharpen(&part, post))) {
            fail(&mut remote, why);
        }
        let mut any = false;
        for row in rows {
            let Some(r) = remote.as_mut() else { break };
            let scene = r.scene.clone();
            match r.record(&scene, row) {
                Ok(put) => any |= put,
                Err(why) => fail(&mut remote, why),
            }
        }
        if any {
            if let Some(r) = &remote {
                r.scene.announce();
                (post.waker)();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_only_on_the_page() {
        let size = (800.0, 2000.0);
        assert_eq!(on_page([10.0, 1500.0, 30.0, 20.0], size), Some(Rect::new(10.0, 1500.0, 30.0, 20.0)));
        assert_eq!(on_page([-10.0, -5.0, 30.0, 20.0], size), Some(Rect::new(0.0, 0.0, 20.0, 15.0)));
        // Above the page are the bars of the window.
        assert_eq!(on_page([10.0, -50.0, 30.0, 20.0], size), None);
        assert_eq!(on_page([10.0, 1e8, 30.0, 20.0], size), None);
        assert_eq!(on_page([10.0, 10.0, 0.0, 20.0], size), None);
    }

    #[test]
    fn only_a_panic_location_reaches_the_window() {
        let log = b"leanium-panic a.rs:1:2\nprivate\nleanium-panic b.rs:3:4\nleanium-panic /private/file.rs:5:6\n";
        assert_eq!(last_panic(log), Some("b.rs:3:4"));
        assert_eq!(last_panic(b"leanium-panic a.rs:1:2 private\n"), None);
    }

    #[test]
    fn what_a_page_prints_cannot_drive_a_terminal() {
        assert_eq!(page_error(b"private\nleanium-page: failed\n"), Some("leanium-page: failed"));
        let to = tail(&b"ok\n\x1b]0;title\x07\r\xc2\x9b"[..]);
        let to = Vec::from(to);
        assert_eq!(to, b"ok\n?]0;title????");
        let noise = std::io::repeat(b'a').take(1 << 20);
        let mut to = tail(noise.chain(&b"\nleanium-panic late.rs:2:3\n"[..]));
        assert_eq!(to.len(), MAX_SAID);
        assert_eq!(last_panic(to.make_contiguous()), Some("late.rs:2:3"));
    }
}
