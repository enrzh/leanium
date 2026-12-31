//! `leanium-page`: the process of one page, fenced in, started by
//! `leanium-window --page-processes`. It gets the socket to the browser as its
//! standard input, puts up the fence, and only then takes the document.
//!
//! The document is parsed and shown while it arrives, as in a page without a process.
//! It shows pictures of rows of the page, and goes on running its scripts and
//! timers. A thread reads from the browser, so that the page can wait for both.
//! There is no network and no profile. See `lean_ipc::still`.
//!
//! Or it is the process of a service worker, if the first message is for one, see
//! `lean_ipc::serve`. Then it shows nothing.
#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::act::Act;
use lean_ipc::control::{self, Control, FromBrowser, FromHelper, Role, Sent};
use lean_ipc::far_frame::{Place, Word};
use lean_ipc::favor::{Favor, Marks, Saved, MAX_SAVED};
use lean_ipc::icon::{self, Icon};
use lean_ipc::scene::{self, Head, News, Pixels, MAX_PIECE};
use lean_ipc::pad::Shift;
use lean_ipc::rest::Order;
use lean_ipc::serve::Piece;
use lean_ipc::still::{Down, Laid, Open, Sharp, Up, Window, BUILD, MAX_HEIGHT, MAX_PAGE, MAX_PAPER, MAX_WIDTH, PADS, SHARPS};
use lean_ipc::want::{Got, Want};
use lean_ipc::{Port, Receiver, SendError};
use lean_layout::View;
use lean_net::{Client, ClientConfig};
use lean_paint::{Color, DeviceRect, DisplayList, FontContext, ImageStore, RasterAssets, Rasterizer, Rect, Sampling};
use lean_shell::bars::Bar;
use lean_shell::dialogs::{Answer, Dialogs};
use lean_shell::far;
use lean_shell::security::{Judge, Permission, Pieces};
use lean_shell::session::{
    screen_told, supply, Arrived, Cancel, Command, FullscreenAnswer, Moved, PageSession, SessionOptions, Sheets, Supplied, Supply, Update, Whole, World,
};
use lean_shell::Viewport;
use lean_window::brush::Brush;
use lean_window::far_page::{cover, Rooms};
use lean_window::favors::{self, File, Outgoing, Reads};
use lean_window::hand;
use lean_window::pads::Pads;
use lean_window::repeat::Repeats;
use lean_window::resting::Resting;
use lean_window::scene::{row_area, Geometry, MovingLayer};
use lean_window::sheets;
use lean_window::outbox::Outbox;
use lean_window::streams::Streams;
use lean_window::tiles::TILE;

/// How long the browser may not read.
const PATIENCE: Duration = Duration::from_secs(10);
/// What comes right after the greeting is there within this.
const SOON: Duration = Duration::from_millis(3);
/// Shortest time between two frames of an animation.
const FRAME: Duration = Duration::from_micros(16_667);
/// A page whose next timer is at least this far away counts as quiet.
const QUIET: Duration = Duration::from_millis(50);
/// How long this process goes on after its page is over, at most. The browser does not wait
/// longer either.
const LAST_WORDS: Duration = Duration::from_millis(200);
/// The argument that says pages have WebGL. The browser asks nobody but itself when one wants a context.
const WEBGL: &str = "--webgl";

fn main() -> ExitCode {
    // Neither the payload nor a thread name is safe to print for a page.
    std::panic::set_hook(Box::new(|panic| {
        use std::io::Write;
        if let Some(at) = panic.location() {
            let file = at.file().rsplit('/').next().unwrap_or("unknown.rs");
            let _ = writeln!(std::io::stderr(), "\nleanium-panic {file}:{}:{}", at.line(), at.column());
        }
    }));
    match serve().inspect_err(|_| eprintln!("\nleanium-page: failed")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn told<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

/// What the page waits for.
enum Heard {
    /// Something from the browser, and what it is about.
    Browser(u64, Down),
    /// The bell of the page: something has come for its scripts.
    Bell,
    /// The page is over, see [`Down::Bye`].
    Leave,
    /// The browser is gone, or wants the process to end.
    End,
}

type Messages = mpsc::Receiver<Heard>;

/// Reads from the browser until it ends the page.
#[allow(clippy::too_many_arguments)]
fn read(mut from: Receiver, to: mpsc::Sender<Heard>, dialogs: Dialogs, requests: Arc<Requests>, reads: Arc<Reads>, cancel: Cancel, answers: Port, mut document: Supply) {
    loop {
        let envelope = match from.next::<FromBrowser<Down>>() {
            Ok(Some(envelope)) => envelope,
            Err(lean_ipc::LinkError::Fault(_)) => {
                eprintln!("\nleanium-invalid-ipc");
                break;
            }
            _ => break,
        };
        match envelope.message {
            Sent::Control(Control::Stop) => break,
            Sent::Control(_) => {}
            // The page reads it when it can; it may be running a script.
            Sent::Own(Down::Data(bytes)) => {
                document.push(bytes);
            }
            Sent::Own(Down::All(why)) => document.end(why.map_or(Ok(()), Err)),
            // The main thread waits for this one.
            Sent::Own(Down::Answer(r)) => dialogs.answer(r.number, Answer { accept: r.accept, text: r.text, stop: r.stop }),
            Sent::Own(Down::Got(got)) => {
                if let Some(got) = requests.streams.got(envelope.about, got) {
                    requests.got(envelope.about, got);
                }
            }
            Sent::Own(Down::Piece(bytes)) => {
                if let Some(bytes) = requests.streams.piece(envelope.about, bytes) {
                    requests.piece(envelope.about, &bytes);
                }
            }
            Sent::Own(Down::Refused(why)) => {
                if let Some(why) = requests.streams.end(envelope.about, Err(why)) {
                    requests.end(envelope.about, Err(why));
                }
            }
            Sent::Own(Down::Send { from, length }) => {
                let port = answers.clone();
                requests.outbox.asked(envelope.about, from, length, move |about, up| send(&port, about, up).is_ok());
            }
            Sent::Own(Down::Done) => drop(requests.streams.end(envelope.about, Ok(()))),
            Sent::Own(Down::Bytes(bytes)) => reads.answer(envelope.about, bytes),
            // Answers may still come: what a page says at last can depend on them.
            Sent::Own(Down::Bye) => {
                dialogs.close();
                cancel.cancel();
                if to.send(Heard::Leave).is_err() {
                    break;
                }
            }
            Sent::Own(Down::Gl(news)) => far::hear_webgl(envelope.about, news, envelope.handles.into_iter().next()),
            Sent::Own(Down::Studio(news)) => far::hear_studio(envelope.about, news, envelope.handles.into_iter().next()),
            Sent::Own(message) => {
                let Some(message) = far::hear(envelope.about, message) else { continue };
                if to.send(Heard::Browser(envelope.about, message)).is_err() {
                    break;
                }
            }
        }
    }
    drop(document);
    dialogs.close();
    requests.close();
    far::close();
    reads.close();
    // The bell of the page has a sender, too.
    let _ = to.send(Heard::End);
}

/// What a request comes to.
type Outcome = Result<(Got, Vec<u8>), String>;

/// A request that the browser works on.
struct Request {
    done: mpsc::SyncSender<Outcome>,
    head: Option<Got>,
    body: Vec<u8>,
}

/// The requests that threads of the page wait for, by number.
struct Requests {
    /// `None` once the browser is gone.
    open: Mutex<Option<HashMap<u64, Request>>>,
    last: AtomicU64,
    /// Those whose answers are read while they arrive.
    streams: Arc<Streams>,
    /// Bodies that are sent when the browser asks for them.
    outbox: Arc<Outbox>,
    /// How many of those that outlive the page are at the browser.
    handed: AtomicUsize,
}

impl Requests {
    fn new() -> Requests {
        Requests { open: Mutex::new(Some(HashMap::new())), last: AtomicU64::new(0), streams: Arc::default(), outbox: Arc::default(), handed: AtomicUsize::new(0) }
    }

    fn lock(&self) -> MutexGuard<'_, Option<HashMap<u64, Request>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next(&self) -> u64 {
        self.last.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Asks the browser and waits for the answer. It makes sure that there is
    /// one in the end, or ends the connection.
    fn ask(&self, port: &Port, mut want: Want) -> Outcome {
        let number = self.next();
        let _held = self.outbox.hold(number, &mut want);
        let (done, answer) = mpsc::sync_channel(1);
        match self.lock().as_mut() {
            Some(open) => open.insert(number, Request { done, head: None, body: Vec::new() }),
            None => return Err("the browser is gone".into()),
        };
        let outlives = usize::from(want.outlives);
        send(port, number, Up::Want(want))?;
        self.handed.fetch_add(outlives, Ordering::AcqRel);
        let answer = answer.recv();
        self.handed.fetch_sub(outlives, Ordering::AcqRel);
        answer.unwrap_or_else(|_| Err("the browser is gone".into()))
    }

    fn got(&self, number: u64, got: Got) {
        let length = got.length;
        if let Some(request) = self.lock().as_mut().and_then(|open| open.get_mut(&number)) {
            request.head = Some(got);
        }
        if length == 0 {
            self.complete(number);
        }
    }

    fn piece(&self, number: u64, bytes: &[u8]) {
        let full = self.lock().as_mut().and_then(|open| open.get_mut(&number)).is_some_and(|request| {
            request.body.extend_from_slice(bytes);
            request.head.as_ref().is_some_and(|head| request.body.len() >= head.length as usize)
        });
        if full {
            self.complete(number);
        }
    }

    fn complete(&self, number: u64) {
        if let Some(mut request) = self.lock().as_mut().and_then(|open| open.remove(&number)) {
            let body = std::mem::take(&mut request.body);
            let outcome = request.head.take().map(|head| (head, body)).ok_or_else(|| "a body without a head".to_owned());
            let _ = request.done.send(outcome);
        }
    }

    fn end(&self, number: u64, outcome: Outcome) {
        if let Some(request) = self.lock().as_mut().and_then(|open| open.remove(&number)) {
            let _ = request.done.send(outcome);
        }
    }

    /// Whoever waits, or would, gets an error.
    fn close(&self) {
        *self.lock() = None;
        self.streams.close();
    }
}

/// Sends, and waits for room if there is none.
fn send(port: &Port, about: u64, message: Up) -> Result<(), String> {
    if matches!(message, Up::Favor(Favor::Save { .. })) {
        // It would overtake a file that was made before it, and the press of the user is
        // for the first of them. If that takes too long, so be it.
        port.flush(PATIENCE);
    }
    let message: FromHelper<Up> = Sent::Own(message);
    loop {
        match port.send(about, &message) {
            Err(SendError::Full) if port.flush(PATIENCE) => {}
            sent => return sent.map_err(told),
        }
    }
}

fn serve() -> Result<(), String> {
    // Closes all but the standard files.
    let socket = lean_ipc::helper::inherited().map_err(told)?;
    // The allocator reads it before `main`, and starting again is not possible
    // behind the fence.
    if lean_sys::ALLOCATOR_ENV.iter().any(|(name, _)| std::env::var_os(name).is_none()) {
        return Err("started without the settings for the allocator".into());
    }
    let (port, mut from) = lean_ipc::connect(socket, PATIENCE).map_err(told)?;
    let welcome = control::begin(&port, &mut from, BUILD, |welcome| {
        if welcome.role != Role::Page {
            return Err("this program only shows pages".into());
        }
        lean_sys::confine_page().map_err(told)
    })
    .map_err(told)?;

    // Behind the fence from here on.
    // Without a limit: a thread of the page may wait for the reading one.
    let (to, messages) = mpsc::channel();
    let requests = Arc::new(Requests::new());
    let thread = std::thread::Builder::new().name("browser".into()).stack_size(128 << 10);
    let asks = port.clone();
    let dialogs = Dialogs::new(move |question| {
        // If it cannot be said, the connection is over and the dialog is closed.
        let _ = send(&asks, 0, Up::Ask(favors::question(question)));
    });
    let theirs = dialogs.clone();
    let answers = requests.clone();
    let bell = to.clone();
    let reads = Arc::new(Reads::default());
    let bytes = reads.clone();
    let cancel = Cancel::default();
    let stop = cancel.clone();
    let sends = port.clone();
    // Before the head is there it is not known what it is. The browser knows the limit for that.
    let (document, supplied) = supply(MAX_PAGE.max(MAX_PAPER));
    thread.spawn(move || read(from, to, theirs, answers, bytes, stop, sends, document)).map_err(told)?;
    let (asks, own) = (port.clone(), reads.clone());
    // The font service of the system takes more memory than a small page. A service worker has
    // no such question: what it may say to the browser is another matter.
    let through = move |script, language: Option<&str>| own.family(script, language, |number, favor| send(&asks, number, Up::Favor(favor)).is_ok());
    let asks = port.clone();
    lean_shell::session::read_handed_through(move |file, start, into| {
        reads.read(file, start, into, |number, favor| send(&asks, number, Up::Favor(favor)).is_ok())
    });
    // The process of a page is started before its document is there. The others hear at
    // once what they are for.
    let mut fonts = None;
    let first = match messages.recv_timeout(SOON) {
        Err(RecvTimeoutError::Timeout) if welcome.instance != 0 => {
            fonts = Some(FontContext::new());
            messages.recv().map_err(|_| ())
        }
        Err(RecvTimeoutError::Timeout) => messages.recv().map_err(|_| ()),
        first => first.map_err(|_| ()),
    };
    let open = match first {
        Ok(Heard::Browser(_, Down::Open(open))) => {
            lean_paint::ask_through(through);
            open
        }
        // It is for frames of pages in other processes.
        Ok(Heard::Browser(about, first @ Down::Far(_))) => {
            // Each frame has its own.
            drop(fonts);
            lean_paint::ask_through(through);
            return show_far((about, first), &port, (&messages, bell), dialogs, requests);
        }
        Ok(Heard::Browser(_, Down::Work(piece))) => return work(piece, &port, &messages),
        Ok(Heard::Leave | Heard::End) => return Ok(()),
        Ok(_) => return Err("no document to begin with".into()),
        Err(_) => return Ok(()),
    };
    show(open, supplied, &port, (&messages, bell), dialogs, requests, &cancel, fonts)
}

/// The scripts have been told that all is over. Whatever they still wanted to say is on its
/// way after this, if it takes no longer than it may.
fn see_off(port: &Port, requests: &Requests) {
    let end = Instant::now() + LAST_WORDS;
    // Frames have threads, and so have requests, which may not have asked yet. Nobody waits
    // for the answers.
    let busy = || far::far_pages() > 0 || lean_shell::left_behind() > requests.handed.load(Ordering::Acquire);
    while busy() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    port.flush(end.saturating_duration_since(Instant::now()));
    // Whatever this process has to clean up, the browser need not wait for that.
    port.close();
}

fn viewport(window: Window) -> Viewport {
    Viewport { width: window.width, height: window.height, device_pixel_ratio: window.scale }
}

/// Has what the documents of the process need asked of the browser.
fn connect(judge: &Judge, port: &Port, requests: Arc<Requests>) {
    let (asks, same) = (port.clone(), requests.clone());
    judge.fetch_through(move |want| requests.ask(&asks, want));
    let asks = port.clone();
    judge.stream_through(move |mut want, cancel| {
        let (port, number) = (asks.clone(), same.next());
        let held = same.outbox.hold(number, &mut want);
        let (got, mut next) = same.streams.ask(number, want, cancel, move |about, up| send(&port, about, up).is_ok())?;
        // The answer may begin before all of the body is sent.
        let pieces: Pieces = Box::new(move || {
            let _ = &held;
            next()
        });
        Ok((got, pieces))
    });
    let tells = port.clone();
    judge.tell_policies(move |document, meta| {
        // If it cannot be said, the connection is over, and with it all requests.
        let _ = send(&tells, 0, Up::Meta(document, meta));
    });
    let line = port.clone();
    far::connect(move |about, message| send(&line, about, message).is_ok());
    if std::env::args_os().any(|a| a == WEBGL) {
        lean_shell::allow_webgl();
    }
}

/// Without a profile; behind the fence it reaches nothing but `data:` URLs. What is on the web
/// is asked of the browser. Scripts see its identity and languages.
fn client() -> Client {
    let mut config = ClientConfig::default();
    for arg in std::env::args_os().skip(1).filter(|a| a != WEBGL).filter_map(|a| a.into_string().ok()) {
        if let Some(agent) = arg.strip_prefix("--user-agent=").filter(|v| !v.is_empty()) {
            config.user_agent = agent.to_owned();
        } else if config.languages.len() < 2 {
            config.languages.push(arg);
        }
    }
    // The helper has no window privacy state. Leave speculative requests to the browser.
    Client::new(ClientConfig { max_preconnect_origins: 0, ..config })
}

/// Runs a service worker until the browser ends this process. The worker asks for nothing
/// here: its requests are reports.
fn work(first: Piece, port: &Port, messages: &Messages) -> Result<(), String> {
    // It shows no text, and behind the fence the system does not answer.
    lean_paint::ask_through(|_, _| None);
    let line = port.clone();
    far::connect(move |about, message| send(&line, about, message).is_ok());
    let says = port.clone();
    let next = || match messages.recv() {
        Ok(Heard::Browser(_, Down::Work(piece))) => Some(piece),
        _ => None,
    };
    lean_shell::work_as_service_worker(first, next, move |piece| send(&says, 0, Up::Work(piece)).is_ok())
}

/// Shows frames of pages in other processes until the browser ends this one. They
/// have threads of their own.
fn show_far(first: (u64, Down), port: &Port, (messages, bell): (&Messages, mpsc::Sender<Heard>), dialogs: Dialogs, requests: Arc<Requests>) -> Result<(), String> {
    let client = Arc::new(client());
    connect(&Judge::of_nobody(&client)?, port, requests.clone());
    // They can have far frames in turn.
    far::write_acts(hand::act);
    let rung = Arc::new(AtomicBool::new(false));
    let ringing = rung.clone();
    let ring = Arc::new(move || {
        if !ringing.swap(true, Ordering::AcqRel) {
            let _ = bell.send(Heard::Bell);
        }
    });
    let says = port.clone();
    let say = Arc::new(move |about, message| send(&says, about, message));
    let mut rooms = Rooms::new(client, dialogs, ring, say);
    rooms.hear(first.0, first.1)?;
    loop {
        rooms.tell()?;
        let next = match rooms.due() {
            Some(at) => messages.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        rooms.rest();
        match next {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Heard::Browser(about, message)) => rooms.hear(about, message)?,
            Ok(Heard::Bell) => rung.store(false, Ordering::Release),
            Ok(Heard::Leave) => {
                drop(rooms);
                see_off(port, &requests);
                return Ok(());
            }
            Ok(Heard::End) | Err(_) => return Ok(()),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn show(open: Open, body: Supplied, port: &Port, (messages, bell): (&Messages, mpsc::Sender<Heard>), dialogs: Dialogs, requests: Arc<Requests>, cancel: &Cancel, fonts: Option<FontContext>) -> Result<(), String> {
    let window = open.window;
    let mut options = SessionOptions::default();
    options.load.viewport = viewport(window);
    options.load.load_images = open.images;
    options.dark = open.dark;
    options.reduced_motion = open.less_motion;
    options.freeze_after = Duration::from_millis(open.freeze_after.into());
    options.notifications = match open.notifications {
        1 => Permission::Ask,
        2 => Permission::Granted,
        _ => Permission::Denied,
    };
    options.load.dialogs = dialogs;
    options.world = open.world.map(|(own, text)| Arc::new(World { own, text }));
    let client = Arc::new(client());
    let fragment = open.made.as_ref().unwrap_or(&open.url).split_once('#').map(|(_, f)| f.to_owned());
    let whole = Whole { url: open.url, made: open.made, kind: open.kind, charset: open.charset, headers: open.headers, sandbox: open.sandbox, bytes: Vec::new() };
    let mut arrived = Arrived::from_supply(&client, whole, body, options)?;
    arrived.set_came(open.came);
    let judge = arrived.judge();
    judge.expect_hiding(open.hides);
    connect(&judge, port, requests.clone());
    far::write_acts(hand::act);
    // Without one it has already ended.
    let Some(mut session) = PageSession::open(&mut arrived, fragment.as_deref(), fonts, true, cancel) else { return Ok(()) };
    // One ring is enough until the page has heard it.
    let rung = Arc::new(AtomicBool::new(false));
    let ringing = rung.clone();
    session.set_waker(Arc::new(move || {
        if !ringing.swap(true, Ordering::AcqRel) {
            let _ = bell.send(Heard::Bell);
        }
    }));
    // Timers come after the first picture: a script may open a dialog, and then
    // nothing is painted before that is answered. One that a script opens while the
    // document is read comes before any picture, as in a page without a process.
    session.refresh();
    let mut page = Page {
        session,
        port,
        window,
        brush: Brush::default(),
        resting: Resting::default(),
        laid: None,
        pads: Pads::default(),
        repeats: Repeats::default(),
        places: Vec::new(),
        sheets: None,
        marks: Marks::default(),
        bars: Vec::new(),
        generation: 0,
        unsent: true,
        awaiting: false,
        visible: true,
        watched: false,
        command: 0,
        answered: None,
        frame_at: Instant::now(),
    };
    page.tell(false)?;
    // What came while the browser was taking in a layout. It asks for the rows that
    // are seen first, which nobody could paint while a script waits for a dialog.
    let mut later = VecDeque::new();
    loop {
        let kept = if page.awaiting { None } else { later.pop_front() };
        let message = match (kept, page.wake(Instant::now())) {
            (Some((about, message)), _) => Some(Heard::Browser(about, message)),
            (None, Some(at)) => match messages.recv_timeout(at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            (None, None) => match messages.recv() {
                Ok(message) => Some(message),
                Err(_) => break,
            },
        };
        let message = match message {
            Some(Heard::Browser(about, message)) => Some((about, message)),
            Some(Heard::Bell) => {
                rung.store(false, Ordering::Release);
                None
            }
            Some(Heard::Leave) => {
                page.session.close();
                see_off(port, &requests);
                break;
            }
            Some(Heard::End) => break,
            None => None,
        };
        let message = match message {
            Some(other) if page.awaiting && !matches!(other.1, Down::Row(..) | Down::Pad(_) | Down::Sharp(_) | Down::Shown) => {
                later.push_back(other);
                continue;
            }
            other => other,
        };
        match message {
            Some((_, Down::Row(row, known))) => {
                page.paint(row, known)?;
                continue;
            }
            Some((_, Down::Pad(index))) => {
                page.paint_pad(index)?;
                continue;
            }
            Some((_, Down::Sharp(part))) => {
                page.paint_sharp(part)?;
                continue;
            }
            Some((number, Down::Probe)) => {
                send(port, number, Up::Alive)?;
                continue;
            }
            Some((_, Down::Shown)) => {
                page.awaiting = false;
                // A slow frame makes the next animation due on every acknowledgement.
                // Give a deferred command its turn before another layout can fence it out.
                if !later.is_empty() {
                    continue;
                }
            }
            Some((number, Down::Resize(to))) => {
                page.window = to;
                page.command = number;
                page.answered = None;
                // Sent again even if the page came out the same.
                page.unsent = true;
                page.session.command(Command::Resize(viewport(to)), Instant::now());
            }
            Some((number, Down::Act(act))) => {
                page.command = number;
                page.answered = None;
                page.visible = match &act {
                    Act::Visible(on) => *on,
                    _ => page.visible,
                };
                if let Act::Watch(on) = act {
                    page.watched = on;
                }
                let hides = matches!(act, Act::Visible(false));
                // The browser has dropped the pictures.
                page.unsent |= matches!(act, Act::Visible(true));
                page.session.set_turn(number);
                page.session.numbered_command(number, hand::command(act), Instant::now());
                if hides {
                    page.hide();
                }
            }
            Some((number, Down::Deed(deed))) => {
                page.command = number;
                page.answered = None;
                page.session.command(favors::command(deed), Instant::now());
            }
            Some((number, Down::FindLink(text))) => {
                page.command = number;
                page.answered = None;
                page.session.refresh();
                // The place is one of this layout.
                page.tell(is_brief(later.front()))?;
                let area = page.session.find_link(&text).map(|r| [r.x, r.y, r.width, r.height]);
                send(port, number, Up::Link(area))?;
                // It is done only now.
                page.answered = None;
            }
            Some((number, Down::Rest(order))) => {
                if let Order::Relieve { critical } = order {
                    page.brush.let_go(critical);
                }
                if let Some(reply) = page.resting.hear(&mut page.session, order) {
                    send(port, number, Up::Rest(reply))?;
                }
                // Its figures are looked at after this.
                page.answered = None;
            }
            Some((_, Down::Open(_))) => return Err("a second document".into()),
            // Taken by the reading thread.
            Some((_, Down::Data(_) | Down::All(_) | Down::Answer(_) | Down::Got(_) | Down::Piece(_) | Down::Refused(_) | Down::Bytes(_) | Down::Send { .. })) => {}
            Some((0, Down::Far(Word::Screen(said)))) => {
                if let Some(answer) = FullscreenAnswer::of(said) {
                    page.answered = None;
                    page.session.command(Command::Fullscreen(answer), Instant::now());
                }
            }
            Some((0, Down::Far(Word::Sheet(at)))) => {
                page.sheet(at)?;
                if at.is_some() {
                    continue;
                }
                // Run and report effects of afterprint as for any other event.
            }
            // About a frame that is gone.
            Some((_, Down::Far(_))) => {}
            Some((_, Down::Socket(_) | Down::Decoder(_) | Down::Decoded(_) | Down::Speaker(_) | Down::Studio(_) | Down::Gl(_) | Down::Kept(_) | Down::Note(_) | Down::Cast(_) | Down::Serve(_) | Down::Work(_) | Down::Done | Down::Bye)) => {}
            None => {}
        }
        page.run(Instant::now());
        page.tell(is_brief(later.front()))?;
    }
    Ok(())
}

/// Whether something waits that is done before the next layout is sent. Else there
/// would be one for each move of the pointer. Not what often opens a dialog: the page
/// is seen behind that as it was before.
fn is_brief(next: Option<&(u64, Down)>) -> bool {
    let presses = |act: &Act| matches!(act, Act::Mouse { kind: 2 | 3, .. } | Act::Key { .. } | Act::Paste { .. } | Act::Compose { .. } | Act::Eval(_) | Act::Leave);
    next.is_some_and(|(_, message)| !matches!(message, Down::Act(act) if presses(act)))
}

/// The page, and what the browser knows of it.
struct Page<'a, 'p> {
    session: PageSession<'p>,
    port: &'a Port,
    window: Window,
    brush: Brush,
    resting: Resting,
    /// The layout that was sent last.
    laid: Option<Laid>,
    /// What does not scroll, as it was sent with that.
    pads: Pads,
    /// What rows were painted from.
    repeats: Repeats,
    /// Where frames were then that other processes show.
    places: Vec<Place>,
    /// What is printed and is not all sent yet.
    sheets: Option<Box<Sheets>>,
    /// What was sent last of what is drawn over the page.
    marks: Marks,
    /// The scrollbars that were sent with them.
    bars: Vec<Bar>,
    /// The one of the session that it is of.
    generation: u64,
    /// The page has changed since.
    unsent: bool,
    /// The browser has not yet taken in the last one.
    awaiting: bool,
    /// The tab is in front. Else nothing is sent to be shown.
    visible: bool,
    /// Somebody reads its console.
    watched: bool,
    /// The number of the last command.
    command: u64,
    /// Whether the last answer to it said the page is quiet; `None` if there
    /// was none.
    answered: Option<bool>,
    /// When the next frame of an animation may be made.
    frame_at: Instant,
}

impl Page<'_, '_> {
    /// When there is something to do without a message. Nothing before the browser
    /// has taken in the last layout, see [`run`](Self::run).
    fn wake(&self, now: Instant) -> Option<Instant> {
        if self.awaiting {
            return None;
        }
        let timer = self.session.wake_at(now);
        let frame = (self.visible && self.session.wants_animation()).then_some(self.frame_at);
        timer.into_iter().chain(frame).chain(self.brush.due()).min()
    }

    /// Runs what is due. No script runs while the browser still asks for the rows of
    /// the last layout: if it opened a dialog, they would be missing behind that.
    fn run(&mut self, now: Instant) {
        if self.awaiting {
            return;
        }
        self.brush.rest(now);
        if self.session.wake_at(now).is_some_and(|at| at <= now) {
            self.session.run(now);
        }
        if self.visible && now >= self.frame_at && self.session.wants_animation() {
            self.frame_at = now + FRAME;
            self.session.animate();
        }
    }

    /// Sends a new layout if there is one, and whether the page is at rest. With
    /// `more` the layout waits, see [`is_brief`].
    fn tell(&mut self, more: bool) -> Result<(), String> {
        if self.session.is_dirty() && !self.session.is_frozen() {
            self.session.refresh();
        }
        if self.session.has_drawn() || self.session.has_framed() {
            let mut changed: Vec<_> = self.session.take_canvas_damage().into_iter().map(|(image, _)| image).collect();
            changed.extend(self.session.take_framed());
            self.pads.outdate(&changed);
            self.repeats.outdate(&changed);
            self.unsent = true;
        }
        self.unsent |= self.session.generation() != self.generation;
        // What sticks but has to be painted with the page.
        self.unsent |= self.visible && !self.awaiting && self.pads.have_moved(&self.session);
        if self.unsent && !self.awaiting && !more && (self.visible || self.laid.is_none()) {
            // It may be further down in a document that is still arriving.
            let anchor = (self.laid.is_none() || self.session.is_fetching()).then(|| self.anchor()).flatten();
            let mut laid = Laid { anchor, ..measure(&self.session, self.window) };
            laid.pads = self.pads.record(&self.session, viewport(self.window));
            self.generation = self.session.generation();
            (self.unsent, self.awaiting) = (false, true);
            let places = self.session.far_frames();
            if places != self.places {
                send(self.port, 0, Up::Far(Word::Places(places.clone())))?;
                self.places = places;
            }
            send(self.port, 0, Up::Laid(laid.clone()))?;
            self.laid = Some(laid);
        }
        self.shift()?;
        // The search goes on with this, too, whether or not it is sent.
        let overlay = self.session.overlay();
        let marks = favors::marks(&overlay);
        if !self.unsent && (marks != self.marks || overlay.bars != self.bars) {
            let bars = favors::bars(&overlay.bars, Instant::now());
            send(self.port, self.command, Up::Favor(Favor::Marks(Marks { bars, ..marks.clone() })))?;
            (self.marks, self.bars) = (marks, overlay.bars);
        }
        self.session.follow_icon();
        for update in self.session.take_updates() {
            match favors::outgoing(update) {
                Outgoing::Favor(favor) => send(self.port, self.command, Up::Favor(favor))?,
                Outgoing::Nothing => {}
                Outgoing::Other(Update::Printed(job, result)) => {
                    for part in favors::print_told(job, result) {
                        send(self.port, self.command, Up::Saved(part))?;
                    }
                }
                Outgoing::Other(Update::Access(tree)) => send(self.port, self.command, Up::Access(Arc::unwrap_or_clone(tree)))?,
                Outgoing::Other(Update::Kept(turn, stays)) => send(self.port, 0, Up::Far(Word::Kept(turn, stays)))?,
                Outgoing::Other(Update::Fullscreen(ask)) => send(self.port, 0, Up::Far(Word::Screen(screen_told(ask.as_ref()))))?,
                Outgoing::Other(Update::Icon(file)) => {
                    let icon = file.and_then(|file| self.session.paint(|_, fonts, _| small(self.brush.take(), fonts, file)).flatten());
                    send(self.port, self.command, Up::Icon(icon))?;
                }
                Outgoing::Other(Update::Console(_)) if !self.watched => {}
                Outgoing::Other(Update::WheelBack { turn: 0, .. }) => {}
                Outgoing::Other(Update::WheelBack { turn, .. }) => send(self.port, 0, Up::Far(Word::Unused(turn)))?,
                Outgoing::Lost { name, by, large } => send(self.port, self.command, Up::Saved(Saved::Lost { name, by, large }))?,
                Outgoing::Page(page) => {
                    for part in page.told() {
                        send(self.port, self.command, Up::Saved(part))?;
                    }
                }
                Outgoing::Form(post) => {
                    for part in favors::form_told(post) {
                        send(self.port, self.command, Up::Saved(part))?;
                    }
                }
                Outgoing::File(File { name, mime, bytes, by }) => {
                    let length = bytes.len() as u64;
                    send(self.port, self.command, Up::Saved(Saved::Head { name, mime, length, by }))?;
                    for piece in bytes.chunks(MAX_SAVED) {
                        send(self.port, self.command, Up::Saved(Saved::Piece(piece.to_vec())))?;
                    }
                }
                Outgoing::Other(update) => {
                    if let Some(tell) = hand::tell(update) {
                        send(self.port, self.command, Up::Tell(tell))?;
                    }
                }
            }
        }
        // One at a time.
        if let Some(sheets) = self.session.take_sheets() {
            if self.sheets.is_some() {
                let job = sheets.current.job;
                self.session.finish_print();
                send(self.port, self.command, Up::Saved(Saved::PrintFailed { job, why: "Another print job is active".into() }))?;
            } else {
                send(self.port, 0, Up::Far(Word::Sheets(Box::new(sheets.current.clone()))))?;
                self.sheets = Some(sheets);
            }
        }
        let now = Instant::now();
        let quiet = !(self.visible && (self.unsent || self.session.is_dirty() || self.session.wants_animation())) && !self.session.is_fetching()
            && self.session.wake_at(now).is_none_or(|at| at > now + QUIET)
            && {
                let waits = self.session.pending(Duration::ZERO);
                waits.tasks + waits.fetches + waits.resources == 0
            };
        if quiet && self.resting.settle(&mut self.session) {
            // Once, as there is nothing left to fill in.
            return self.tell(more);
        }
        if let Some(reply) = self.resting.news(&self.session) {
            send(self.port, 0, Up::Rest(reply))?;
        }
        if self.answered != Some(quiet) {
            self.answered = Some(quiet);
            send(self.port, self.command, Up::Done { quiet })?;
        }
        Ok(())
    }

    /// Says where animations have moved what the browser has pictures of. While it takes in a
    /// layout none of them goes on.
    fn shift(&mut self) -> Result<(), String> {
        if self.awaiting || !self.visible {
            return Ok(());
        }
        let shift = |m: Moved| Shift {
            id: MovingLayer::id_of(m.piece.0, m.piece.1),
            matrix: [m.matrix.a, m.matrix.b, m.matrix.c, m.matrix.d, m.matrix.e, m.matrix.f],
            opacity: m.opacity,
        };
        let all: Vec<Shift> = self.session.take_moved().into_iter().map(shift).collect();
        if all.is_empty() { Ok(()) } else { send(self.port, 0, Up::Shifts(all)) }
    }

    /// Sends a strip of a sheet, or drops all of them.
    fn sheet(&mut self, at: Option<(u32, u32)>) -> Result<(), String> {
        let Some(at) = at else {
            if self.sheets.take().is_some() { self.session.finish_print(); }
            return Ok(());
        };
        let Some(words) = self.sheets.as_mut().and_then(|s| sheets::strip(self.brush.take(), s, at)) else {
            return send(self.port, 0, Up::Far(Word::Sheet(None)));
        };
        words.into_iter().try_for_each(|word| send(self.port, 0, Up::Far(word)))
    }

    /// Where the address leads in the document.
    fn anchor(&mut self) -> Option<f32> {
        let found = self.session.anchor();
        if !self.session.is_dirty() {
            return found;
        }
        // It was in something that was closed.
        self.session.refresh();
        self.session.anchor()
    }

    /// Drops what is only there to paint. The page itself has done so.
    fn hide(&mut self) {
        self.repeats.clear();
        self.brush.let_go(true);
    }

    /// Paints a row of tiles in one piece and sends it.
    fn paint(&mut self, row: u32, known: Option<u64>) -> Result<(), String> {
        match &self.laid {
            Some(laid) => paint(&self.session, self.brush.take(), self.window, (laid, &self.pads, &mut self.repeats), (row, known), self.port),
            None => Err("a row before there is a layout".into()),
        }
    }

    /// Paints something that does not scroll and sends it.
    fn paint_pad(&self, index: u32) -> Result<(), String> {
        let painted = self.pads.paint(self.brush.take(), index);
        send_picture(self.port, PADS + u64::from(index), painted, Pixels::Plain)
    }

    /// Paints a part of what is seen magnified and sends it. Nothing of it is kept.
    fn paint_sharp(&self, part: Sharp) -> Result<(), String> {
        let region = DeviceRect { x: part.at.0, y: part.at.1, width: part.size.0, height: part.size.1 };
        let painted = match &self.laid {
            Some(_) if part.fixed => self.pads.paint_sharp(self.brush.take(), region, part.scale),
            Some(laid) => self.paint_magnified(laid, region, part.scale),
            None => None,
        };
        send_picture(self.port, SHARPS, painted.map(|pixels| (part.size, pixels)), Pixels::Plain)
    }

    /// Paints a part of the page, which is at `region` if that is painted at `scale`.
    fn paint_magnified(&self, laid: &Laid, region: DeviceRect, scale: f32) -> Option<Vec<u8>> {
        let css = |px: f64| (px / f64::from(scale)) as f32;
        let area = Rect::new(css(region.x.into()), css(region.y.into()), css(region.width.into()), css(region.height.into()));
        // Of a frame of another site the browser only has the picture that is there.
        let far = |f: &lean_ipc::far_frame::Place| {
            let [x, y, width, height] = f.clip;
            !f.fixed && x < area.right() && x + width > area.x && y < area.bottom() && y + height > area.y
        };
        if self.session.far_frames().iter().any(far) {
            return None;
        }
        let view = View { viewport: self.pads.window(), clip: area, fixed: self.session.fills_screen() };
        let (list, assets) = self.session.paint(|result, fonts, images| {
            let mut list = self.pads.without(result, fonts, &view);
            self.session.nest_frames(&mut list);
            let assets = RasterAssets::new(&list, fonts, images);
            (list, assets)
        })?;
        let [_, r, g, b] = laid.background.to_be_bytes();
        let own = DeviceRect { x: 0, y: 0, ..region };
        let pixmap = self.brush.take().render_region(&list, &assets, scale, Color::rgb(r, g, b), own).ok()?;
        Some(pixmap.data().to_vec())
    }
}

/// Decodes the picture for the tab and makes it as large as the browser wants it. How
/// large the file and its picture are has been looked at when it came.
fn small(rasterizer: &Rasterizer, fonts: &FontContext, file: Arc<[u8]>) -> Option<Icon> {
    let images = ImageStore::new(0);
    let id = images.add(file).ok()?;
    let mut list = DisplayList::new();
    list.image(id, Rect::new(0.0, 0.0, icon::SIDE as f32, icon::SIDE as f32), None, Sampling::default());
    let assets = RasterAssets::new(&list, fonts, &images);
    let region = DeviceRect { x: 0, y: 0, width: icon::SIDE, height: icon::SIDE };
    let pixmap = rasterizer.render_region(&list, &assets, 1.0, Color::TRANSPARENT, region).ok()?;
    Icon::new(pixmap.data().to_vec())
}

fn measure(session: &PageSession<'_>, window: Window) -> Laid {
    let found = session.paint(|result, _, _| (result.content_size(), result.canvas_color()));
    let (size, color) = found.map_or(((window.width, window.height), 0x00ff_ffff), |(content, c)| {
        ((content.width, content.height), u32::from_be_bytes([0, c.r, c.g, c.b]))
    });
    let px = |content: f32, view: f32, most: u32| ((content.max(view) * window.scale).round() as u32).clamp(1, most);
    Laid {
        content: (px(size.0, window.width, MAX_WIDTH), px(size.1, window.height, MAX_HEIGHT)),
        background: color,
        bars: session.viewport_bars(),
        title: session.title().to_owned(),
        anchor: None,
        window,
        pads: Vec::new(),
    }
}

/// Paints a row of tiles in one piece and sends it, unless its look is `known`.
fn paint(session: &PageSession<'_>, rasterizer: &Rasterizer, window: Window, (laid, pads, repeats): (&Laid, &Pads, &mut Repeats), (row, known): (u32, Option<u64>), port: &Port) -> Result<(), String> {
    let about = u64::from(row) + 1;
    let (width, all) = laid.content;
    let height = all.saturating_sub(row.saturating_mul(TILE)).min(TILE);
    let geometry = Geometry { content: laid.content, scale: window.scale, shift: 0 };
    let mut has_holes = false;
    let recorded = (height > 0).then(|| {
        let area = row_area(&geometry, row);
        // What fills the screen is fixed; the browser has the page at its top then.
        let view = View { viewport: pads.window(), clip: area, fixed: session.fills_screen() };
        let has_far = session.far_frames().iter().any(|f| !f.fixed && f.clip[1] < area.bottom() && f.clip[1] + f.clip[3] > area.y);
        has_holes = has_far;
        session.paint(|result, fonts, images| {
            let mut list = pads.without(result, fonts, &view);
            let backdrop = if has_far {
                let mut behind = list.clone();
                session.frame_backdrop(&mut behind).then(|| {
                    let assets = RasterAssets::new(&behind, fonts, images);
                    (behind, assets)
                })
            } else {
                None
            };
            let white = has_far.then(|| {
                let mut list = pads.without(result, fonts, &view);
                session.nest_frames_on_white(&mut list);
                let assets = RasterAssets::new(&list, fonts, images);
                (list, assets)
            });
            session.nest_frames(&mut list);
            let assets = RasterAssets::new(&list, fonts, images);
            (list, assets, white, backdrop)
        })
    });
    // One with holes for far frames differs only there from what is painted with white, so it
    // is enough to know that there are any.
    let base = (width, height, window.scale, laid.background | u32::from(has_holes) << 24);
    let drawn = recorded.as_ref().and_then(Option::as_ref).map(|(list, ..)| list);
    if drawn.zip(known).is_some_and(|(list, look)| repeats.is_same(row, base, list, look)) {
        return send(port, about, Up::Picture(News::Same));
    }
    let [_, r, g, b] = laid.background.to_be_bytes();
    let render = |list: &DisplayList, assets: &RasterAssets| {
        let region = DeviceRect { x: 0, y: 0, width, height };
        let pixmap = rasterizer.render_region(list, assets, window.scale, Color::rgb(r, g, b), region).ok()?;
        Some(pixmap.data().to_vec())
    };
    let mut drawn = None;
    let mut how = Pixels::Plain;
    let pixels = recorded.flatten().and_then(|(list, assets, white, backdrop)| {
        let mut pixels = render(&list, &assets)?;
        if let Some((list, assets)) = white {
            // The browser has the rest of the picture.
            cover(&mut pixels, &render(&list, &assets)?);
        }
        if let Some((list, assets)) = backdrop.filter(|_| pixels.chunks_exact(4).any(|p| p[3] < 255)) {
            if let Some(mut behind) = render(&list, &assets) {
                if lean_window::far_page::backdrop(&pixels, &mut behind, [r, g, b]) {
                    how = Pixels::Layered;
                    pixels.append(&mut behind);
                }
            }
        }
        drawn = Some(list);
        Some(pixels)
    });
    let look = pixels.as_ref().map(|p| scene::look(&scene::looks(p, width)));
    if let (Some(list), Some(look)) = (drawn, look) {
        repeats.put(row, base, list, look);
    }
    if known.is_some() && known == look {
        return send(port, about, Up::Picture(News::Same));
    }
    send_picture(port, about, pixels.map(|pixels| ((width, height), pixels)), how)
}

fn send_picture(port: &Port, about: u64, picture: Option<((u32, u32), Vec<u8>)>, how: Pixels) -> Result<(), String> {
    let Some((size, pixels)) = picture else { return send(port, about, Up::Picture(News::Nothing)) };
    send(port, about, Up::Picture(News::Head(Head { size, pixels: how })))?;
    for piece in pixels.chunks(MAX_PIECE) {
        send(port, about, Up::Picture(News::Piece(piece.to_vec())))?;
    }
    Ok(())
}
