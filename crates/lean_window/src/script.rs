//! Scripts that drive a browser, for tests and measurements.
//!
//! One command per line; empty lines and lines starting with `#` are skipped.
//! Points are CSS px in the window, distances CSS px.
//!
//! | command | effect |
//! |---|---|
//! | `open URL` | loads a URL (or a search) in the active tab |
//! | `new-tab URL` | opens a URL in a new, active tab |
//! | `background-tab URL` | opens a URL in a background tab |
//! | `tab N` | shows tab N, counted from 1 |
//! | `close-tab` | closes the active tab |
//! | `close-window` | closes the window as the user does, which ends the script unless a page holds it back |
//! | `freeze-tabs`, `discard-tabs` | does that with all background tabs that allow it (within 2 s) |
//! | `expect-tab N STATE` | fails unless tab N is `active`, `hidden`, `frozen` or `discarded` |
//! | `wait-loaded` | waits until the page is loaded and painted (60 s at most) |
//! | `wait-idle` | like `wait-loaded`, and no script may be due either (10 s at most) |
//! | `wait-for TEXT` | waits until the visible text of the page contains TEXT (10 s at most) |
//! | `wait MS` | waits |
//! | `eval JS` | runs a script in the page and prints the result |
//! | `scroll DY` | one trackpad event |
//! | `scroll-to Y` | jumps |
//! | `glide DY SPEED` | scrolls at SPEED px per second, one step per frame |
//! | `click X Y` | moves the pointer there and clicks |
//! | `right-click X Y`, `shift-right-click X Y`, `ctrl-click X Y` | the same with the secondary button, with Shift, and with Control held |
//! | `expect-menu TEXT` | waits for a context menu with an entry that contains TEXT |
//! | `menu TEXT` | chooses the first entry of it that contains TEXT |
//! | `expect-zoom N` | fails unless the user has the page in front at N percent |
//! | `drag X Y X2 Y2` | drags the pointer from one point to the other within half a second |
//! | `drop-file X Y PATH` | drops a file there, as from another program |
//! | `mouse-move X Y`, `move X Y` | moves the pointer |
//! | `click-on JS`, `point-at JS` | clicks the middle of the element in view that the script gives, or moves the pointer there |
//! | `click-link TEXT` | scrolls to the first link whose text or address contains TEXT and clicks it |
//! | `key NAME` | presses a key: `PageDown`, `cmd+l`, `shift+Space` |
//! | `type TEXT` | types text |
//! | `back`, `forward`, `reload`, `reload hard` | navigates |
//! | `resize W H` | changes the size of the window |
//! | `drag-size W H W2 H2 MS` | changes it from one size to the other, a step per frame |
//! | `screenshot FILE` | writes the composed frame as PNG |
//! | `scheme dark`, `scheme light` | sets the window and page colour scheme (default light). Use `wait-loaded` before a screenshot of an open page. |
//! | `reduce-motion on\|off` | tells pages that the user wants less motion |
//! | `idle SECONDS` | does nothing and measures CPU time and frames |
//! | `mark NAME` | notes the memory use for the statistics |
//! | `reset-stats` | starts the frame statistics over |
//! | `stats FILE` | writes statistics as JSON (`-` for the standard output) |
//! | `expect-url TEXT`, `expect-title TEXT`, `expect-address TEXT` | fail unless it contains TEXT |
//! | `expect-scroll MIN MAX`, `expect-pointer link\|plain`, `expect-tabs N` | fail unless true |
//! | `tabs FILE` | adds a line to FILE: the state of each tab and its address, the one in front marked by `*` |
//! | `crash TEXT` | ends the process by a crash in the first page whose address contains TEXT |
//! | `expect-dialog TEXT` | waits for a dialog of the page in front whose message contains TEXT |
//! | `expect-question TEXT` | waits for a question in the bar that contains TEXT, such as `save the password of`, `wants to read the clipboard` or `wants to open`; see `--stand-ins` |
//! | `expect-no-question` | fails if there is one |
//! | `click-question LABEL` | clicks the button with this label in it: `Save`, `Update`, `Not now`, `Allow`, `Block` ... A click within half a second after the question came is not taken |
//! | `expect-login NAME` | waits for the list of saved logins at a field, with this name |
//! | `click-login NAME` | clicks it there |
//! | `dialog accept`, `dialog dismiss`, `dialog stop` | answers it; `stop` dismisses and allows no more |
//! | `agent-snapshot` | local ephemeral driver only, after `read-aloud on`: one JSON line of page control roles and disabled flags, without page text |
//! | `agent-press REF` | press the exact enabled control in the latest snapshot and wait for acceptance by the local page |
//! | `read-aloud on\|off` | has the browser tell what is in the window, as to VoiceOver |
//! | `check-words on\|off` | has the checker of the system look for wrong words in the field in use; without it a script has none |
//! | `expect-part ROLE TEXT` | waits for a part of the window or page with this role (`*` for any) and a name or value that contains TEXT |
//! | `press-part ROLE TEXT`, `focus-part ROLE TEXT` | the same, then presses it or gives it the keyboard as VoiceOver would |
//! | `follow` | takes further commands from the standard input, one by one, until it ends; each is answered by a line `done` or `failed: WHY`, and a failure does not end the script |
//! | `quit` | ends the script |
//!
//! Local check from the workspace root, without a profile or private window:
//! `leanium-driver --local-only --offscreen --script crates/lean_window/tests/agent-press.driver`.
//! The example selects the second of two identically labelled buttons with `agent-press 1:2`.
//!
//! One JSON line lists up to 200 buttons, links and checkboxes in page order under
//! `controls`. Each has a one-based `index` within this snapshot, a `role` and a `disabled`
//! flag. Use its `ref` (snapshot:entry) only in this window and with in-process pages.
//! One press per snapshot. Acceptance precedes the click handler, which may still be
//! running. Use `expect-dialog TEXT` and an explicit `dialog accept` or `dialog dismiss`
//! for a dialog. Use `wait-for TEXT` to check a visible result.
//! Take a fresh snapshot after switching tabs, navigation or tree changes. Invalid,
//! missing or disabled references fail without searching for a replacement.
//! No names, URLs, input values or checked states are printed. An empty list means
//! the page has no matching controls. A missing page reading times out without a snapshot.

use std::io::BufRead;
use std::path::Path;
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use lean_ipc::access::Touch;
#[path = "screenshot.rs"]
mod screenshot;
use screenshot::screenshot;
use lean_shell::JsonObject;

use lean_window::browser::Browser;
use lean_window::input::{parse_key, Key, Mods};
use lean_window::{Return, TabState};
use lean_window::stats::Spread;
use lean_window::ui;
use lean_window::urlbar::interpret;

/// Longest wait for a page.
const PATIENCE: Duration = Duration::from_secs(60);
/// Longest wait for a script of a page.
const SCRIPT_PATIENCE: Duration = Duration::from_secs(10);
/// A page that is complete but never at rest, because of an animation for
/// example, counts as loaded after this time.
const RESTLESS: Duration = Duration::from_secs(2);

/// One line of a script.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)] // The table above describes them.
pub enum Command {
    Open(String),
    NewTab(String),
    BackgroundTab(String),
    Tab(usize),
    CloseTab,
    CloseWindow,
    Retire(TabState),
    ExpectTab(usize, String),
    WaitLoaded,
    WaitIdle,
    WaitFor(String),
    Eval(String),
    Wait(u64),
    Scroll(f32),
    ScrollTo(f32),
    Glide(f32, f32),
    Click(f32, f32),
    RightClick(f32, f32, bool),
    CtrlClick(f32, f32),
    ExpectMenu(String),
    AgentSnapshot,
    AgentPress(u64, usize),
    ReadAloud(bool),
    CheckWords(bool),
    /// With what is done to it then.
    Part(String, String, Option<Touch>),
    Menu(String),
    ExpectZoom(u32),
    Drag([f32; 4]),
    DropFile(f32, f32, String),
    Move(f32, f32),
    ClickLink(String),
    /// With whether to press there.
    ClickOn(String, bool),
    Follow,
    Key(Key, Mods),
    Type(String),
    Back,
    Forward,
    Reload(bool),
    Resize(u32, u32),
    DragSize([f32; 5]),
    Screenshot(String),
    Idle(f32),
    DarkMode(bool),
    ReduceMotion(bool),
    Mark(String),
    ResetStats,
    Stats(String),
    ExpectUrl(String),
    ExpectTitle(String),
    ExpectAddress(String),
    ExpectScroll(f32, f32),
    ExpectPointer(bool),
    ExpectTabs(usize),
    Tabs(String),
    Crash(String),
    ExpectDialog(String),
    Dialog(bool, bool),
    ExpectQuestion(String),
    ExpectNoQuestion,
    ClickQuestion(String),
    ExpectLogin(String),
    ClickLogin(String),
    Quit,
}

/// Parses a script. The error names the line.
pub fn parse(text: &str) -> Result<Vec<(usize, Command)>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_line(line) {
            Some(c) => out.push((i + 1, c)),
            None => return Err(format!("line {}: cannot understand \"{line}\"", i + 1)),
        }
    }
    Ok(out)
}

fn agent_reference(text: &str) -> Option<Command> {
    let (serial, slot) = text.split_once(':')?;
    let decimal = |s: &str| !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit());
    if !decimal(serial) || !decimal(slot) { return None; }
    Some(Command::AgentPress(serial.parse().ok()?, slot.parse().ok().filter(|n| *n <= 200)?))
}

fn parse_line(line: &str) -> Option<Command> {
    let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    let text = || (!rest.is_empty()).then(|| rest.to_owned());
    let number = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
    let pair = || {
        let (a, b) = rest.split_once(char::is_whitespace)?;
        Some((number(a)?, number(b.trim())?))
    };
    Some(match name {
        "open" => Command::Open(text()?),
        "new-tab" => Command::NewTab(text()?),
        "background-tab" => Command::BackgroundTab(text()?),
        "tab" => Command::Tab(rest.parse().ok().filter(|n| *n > 0)?),
        "close-tab" => Command::CloseTab,
        "close-window" => Command::CloseWindow,
        "freeze-tabs" => Command::Retire(TabState::Frozen),
        "discard-tabs" => Command::Retire(TabState::Discarded),
        "expect-tab" => {
            let (n, state) = rest.split_once(char::is_whitespace)?;
            Command::ExpectTab(n.parse().ok().filter(|n| *n > 0)?, state.trim().to_owned())
        }
        "drag" => {
            let points: Vec<f32> = rest.split_whitespace().map(number).collect::<Option<_>>()?;
            Command::Drag(points.try_into().ok()?)
        }
        "drop-file" => {
            let (x, rest) = rest.split_once(' ')?;
            let (y, path) = rest.trim_start().split_once(' ')?;
            Command::DropFile(number(x)?, number(y)?, Some(path.trim()).filter(|p| !p.is_empty())?.to_owned())
        }
        "wait-loaded" => Command::WaitLoaded,
        "wait-idle" => Command::WaitIdle,
        "wait-for" => Command::WaitFor(text()?),
        "eval" => Command::Eval(text()?),
        "wait" => Command::Wait(rest.parse().ok()?),
        "scroll" => Command::Scroll(number(rest)?),
        "scroll-to" => Command::ScrollTo(number(rest)?),
        "glide" => pair()
            .filter(|p| p.1 > 0.0)
            .map(|(a, b)| Command::Glide(a, b))?,
        "click" => pair().map(|(a, b)| Command::Click(a, b))?,
        "right-click" => pair().map(|(a, b)| Command::RightClick(a, b, false))?,
        "shift-right-click" => pair().map(|(a, b)| Command::RightClick(a, b, true))?,
        "ctrl-click" => pair().map(|(a, b)| Command::CtrlClick(a, b))?,
        "expect-menu" => Command::ExpectMenu(text()?),
        "menu" => Command::Menu(text()?),
        "agent-press" => agent_reference(rest)?,
        "agent-snapshot" if rest.is_empty() => Command::AgentSnapshot,
        "read-aloud" => Command::ReadAloud(match rest {
            "on" => true,
            "off" => false,
            _ => return None,
        }),
        "check-words" => Command::CheckWords(match rest {
            "on" => true,
            "off" => false,
            _ => return None,
        }),
        "expect-part" | "press-part" | "focus-part" => {
            let (role, what) = rest.split_once(' ')?;
            let touch = match name {
                "press-part" => Some(Touch::Press),
                "focus-part" => Some(Touch::Focus),
                _ => None,
            };
            Command::Part(role.to_owned(), what.trim().to_owned(), touch)
        }
        "expect-zoom" => Command::ExpectZoom(rest.parse().ok()?),
        "move" | "mouse-move" => pair().map(|(a, b)| Command::Move(a, b))?,
        "click-link" => Command::ClickLink(text()?),
        "click-on" => Command::ClickOn(text()?, true),
        "point-at" => Command::ClickOn(text()?, false),
        "follow" => Command::Follow,
        "key" => parse_key(rest).map(|(k, m)| Command::Key(k, m))?,
        "type" => Command::Type(text()?),
        "back" => Command::Back,
        "forward" => Command::Forward,
        "reload" => Command::Reload(rest == "hard"),
        "resize" => pair()
            .filter(|p| p.0 >= 1.0 && p.1 >= 1.0)
            .map(|(a, b)| Command::Resize(a as u32, b as u32))?,
        "drag-size" => {
            let v: Vec<f32> = rest.split_whitespace().map(number).collect::<Option<_>>()?;
            let v: [f32; 5] = v.try_into().ok()?;
            Command::DragSize(v.iter().all(|n| *n >= 1.0).then_some(v)?)
        }
        "screenshot" => Command::Screenshot(text()?),
        "idle" => Command::Idle(number(rest).filter(|s| *s > 0.0)?),
        "scheme" => Command::DarkMode(match rest {
            "dark" => true,
            "light" => false,
            _ => return None,
        }),
        "reduce-motion" => Command::ReduceMotion(match rest {
            "on" => true,
            "off" => false,
            _ => return None,
        }),
        "mark" => Command::Mark(text()?),
        "reset-stats" => Command::ResetStats,
        "stats" => Command::Stats(text()?),
        "expect-url" => Command::ExpectUrl(text()?),
        "expect-title" => Command::ExpectTitle(text()?),
        "expect-address" => Command::ExpectAddress(text()?),
        "expect-scroll" => pair().map(|(a, b)| Command::ExpectScroll(a, b))?,
        "expect-pointer" => Command::ExpectPointer(match rest {
            "link" => true,
            "plain" => false,
            _ => return None,
        }),
        "expect-tabs" => Command::ExpectTabs(rest.parse().ok()?),
        "tabs" => Command::Tabs(text()?),
        "crash" => Command::Crash(text()?),
        "expect-dialog" => Command::ExpectDialog(text()?),
        "dialog" => match rest {
            "accept" => Command::Dialog(true, false),
            "dismiss" => Command::Dialog(false, false),
            "stop" => Command::Dialog(false, true),
            _ => return None,
        },
        "expect-question" => Command::ExpectQuestion(text()?),
        "expect-no-question" => Command::ExpectNoQuestion,
        "click-question" => Command::ClickQuestion(text()?),
        "expect-login" => Command::ExpectLogin(text()?),
        "click-login" => Command::ClickLogin(text()?),
        "quit" => Command::Quit,
        _ => return None,
    })
}

/// What the owner of the browser has to do next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Run the browser and call [`Runner::step`] again when it did something,
    /// or at this time.
    Wait(Instant),
    /// Resize the window to this many CSS px, then go on.
    Resize(u32, u32),
    /// The script is over.
    Done,
}

struct Idle {
    since: Instant,
    until: Instant,
    cpu: Duration,
    frames: u64,
}

/// Result of an `idle` command.
struct IdleResult {
    seconds: f64,
    cpu_ms: f64,
    frames: u64,
}

struct Mark {
    name: String,
    footprint: u64,
    peak: u64,
    resident: u64,
    tiles: usize,
    pages: usize,
}

/// Runs a script against a [`Browser`].
pub struct Runner {
    commands: std::vec::IntoIter<(usize, Command)>,
    /// Commands from the standard input, after `follow`.
    live: Option<Receiver<Result<(usize, Command), String>>>,
    /// The command being waited for, since when, and its line.
    current: Option<(usize, Command, Instant)>,
    pressing: Option<Receiver<bool>>,
    idle: Option<Idle>,
    idled: Option<IdleResult>,
    marks: Vec<Mark>,
    loads_ms: Vec<f32>,
    /// When the next step of `drag-size` is due.
    size_at: Option<Instant>,
    /// Since when, and the CPU time by then, for the statistics.
    reset: (Instant, Duration),
}

/// Write exactly one line when the active page has supplied its own tree.
fn write_snapshot(b: &mut Browser, out: &mut impl std::io::Write) -> Result<bool, String> {
    let Some((serial, nodes)) = b.agent_controls()? else { return Ok(false) };
    let controls: Vec<_> = nodes.into_iter().enumerate().map(|(i, (role, disabled))| {
        serde_json::json!({"index": i + 1, "ref": format!("{serial}:{}", i + 1), "role": format!("{role:?}"), "disabled": disabled})
    }).collect();
    writeln!(out, "{}", serde_json::json!({"controls": controls})).map_err(|e| e.to_string())?;
    Ok(true)
}

fn snapshot_step(b: &mut Browser, elapsed: Duration, soon: Instant) -> Result<Option<Instant>, String> {
    if write_snapshot(b, &mut std::io::stdout().lock())? {
        Ok(None)
    } else if elapsed > SCRIPT_PATIENCE {
        Err("no current page reading for agent-snapshot".into())
    } else {
        Ok(Some(soon))
    }
}

/// CPU time used by the process so far, all threads.
fn cpu_time() -> Duration {
    use nix::sys::resource::{getrusage, UsageWho};
    let Ok(u) = getrusage(UsageWho::RUSAGE_SELF) else {
        return Duration::ZERO;
    };
    let of = |t: nix::sys::time::TimeVal| {
        Duration::from_micros((t.tv_sec() * 1_000_000 + i64::from(t.tv_usec())) as u64)
    };
    of(u.user_time()) + of(u.system_time())
}

impl Runner {
    /// A runner for a parsed script.
    pub fn new(commands: Vec<(usize, Command)>) -> Self {
        Runner {
            commands: commands.into_iter(),
            live: None,
            current: None,
            pressing: None,
            idle: None,
            idled: None,
            marks: Vec::new(),
            loads_ms: Vec::new(),
            size_at: None,
            reset: (Instant::now(), cpu_time()),
        }
    }

    /// Runs commands until one has to wait. Call it after
    /// [`Browser::update`] and after each frame. `period` is the time between
    /// two frames of the display.
    pub fn step(&mut self, b: &mut Browser, now: Instant, period: Duration) -> Result<Step, String> {
        loop {
            match self.advance(b, now, period) {
                // Whoever types the commands wants to go on.
                Err(e) if self.live.is_some() => {
                    println!("failed: {e}");
                    self.current = None;
                }
                other => return other,
            }
        }
    }

    /// The next command of the script, or of the standard input.
    fn next_command(&mut self) -> Result<Option<(usize, Command)>, TryRecvError> {
        if let Some(next) = self.commands.next() {
            return Ok(Some(next));
        }
        let Some(live) = &self.live else { return Ok(None) };
        loop {
            match live.try_recv() {
                Ok(Ok(next)) => return Ok(Some(next)),
                Ok(Err(e)) => println!("failed: {e}"),
                Err(TryRecvError::Disconnected) => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }

    fn advance(&mut self, b: &mut Browser, now: Instant, period: Duration) -> Result<Step, String> {
        loop {
            if self.current.is_none() {
                let (line, command) = match self.next_command() {
                    Ok(Some(next)) => next,
                    Ok(None) => return Ok(Step::Done),
                    Err(_) => return Ok(Step::Wait(now + Duration::from_millis(10))),
                };
                if command == Command::Follow {
                    self.live.get_or_insert_with(follow);
                    continue;
                }
                if let Command::Resize(w, h) = command {
                    return Ok(Step::Resize(w, h));
                }
                if command == Command::Quit || command == Command::CloseWindow && b.may_close(now) {
                    return Ok(Step::Done);
                }
                self.start(b, &command, now)
                    .map_err(|e| format!("line {line}: {e}"))?;
                self.current = Some((line, command, now));
            }
            let Some((line, command, since)) = self.current.take() else {
                continue;
            };
            if let Command::DragSize([w, h, w2, h2, ms]) = command {
                let part = ((now - since).as_secs_f32() * 1000.0 / ms).min(1.0);
                let due = self.size_at.unwrap_or(now);
                if now < due {
                    self.current = Some((line, command, since));
                    return Ok(Step::Wait(due));
                }
                self.size_at = (part < 1.0).then(|| (due + period).max(now + period / 2));
                if part < 1.0 {
                    self.current = Some((line, command, since));
                }
                return Ok(Step::Resize((w + (w2 - w) * part) as u32, (h + (h2 - h) * part) as u32));
            }
            match self.finished(b, &command, since, now, period) {
                Ok(None) => {
                    if command == Command::WaitLoaded {
                        self.loads_ms.push((now - since).as_secs_f32() * 1000.0);
                    }
                    if self.live.is_some() {
                        println!("done");
                    }
                }
                Ok(Some(at)) => {
                    self.current = Some((line, command, since));
                    return Ok(Step::Wait(at));
                }
                Err(e) => return Err(format!("line {line}: {e}")),
            }
        }
    }

    fn press_step(&mut self, b: &mut Browser, elapsed: Duration, soon: Instant) -> Result<Option<Instant>, String> {
        let reply = self.pressing.take().ok_or("missing agent press")?;
        // Close the gate before the final poll. If acceptance won the race, its
        // reply is already in the channel and the click must not be retried.
        if elapsed >= SCRIPT_PATIENCE {
            b.invalidate_agent();
        }
        match reply.try_recv() {
            Ok(true) => Ok(None),
            Err(TryRecvError::Empty) if elapsed < SCRIPT_PATIENCE => {
                self.pressing = Some(reply);
                Ok(Some(soon))
            }
            _ => {
                b.invalidate_agent();
                Err("agent press rejected or expired".into())
            }
        }
    }

    fn start(&mut self, b: &mut Browser, command: &Command, now: Instant) -> Result<(), String> {
        let url = |text: &str| interpret(text, "about:blank").unwrap_or_default();
        let expect = |ok: bool, what: String| if ok { Ok(()) } else { Err(what) };
        match command {
            Command::Open(u) => b.navigate(&url(u), now),
            Command::NewTab(u) => b.open_tab(&url(u), false, now),
            Command::BackgroundTab(u) => b.open_tab(&url(u), true, now),
            Command::Tab(n) => b.select_tab(n - 1, now),
            Command::Retire(to) => b.retire(*to),
            Command::ExpectTab(n, state) => {
                let tabs = b.tab_memory();
                let is = tabs.get(n - 1).map_or("missing", |t| t.state.name());
                expect(is == state, format!("tab {n} is {is}"))?;
            }
            Command::Tabs(file) => {
                use std::io::Write;
                let mut line = b.tabs_line();
                line.push('\n');
                let open = std::fs::File::options().create(true).append(true).open(file);
                open.and_then(|mut f| f.write_all(line.as_bytes())).map_err(|e| format!("cannot write {file}: {e}"))?;
            }
            Command::Crash(text) => expect(b.crash(text), "there is no such page".into())?,
            Command::Drag([x, y, ..]) => {
                b.pointer_moved(*x, *y);
                b.pointer_pressed(Mods::default(), now);
            }
            Command::DropFile(x, y, path) => b.files_dropped(&[path.into()], (*x, *y), Mods::default(), now),
            Command::CloseTab => {
                b.close_tab(b.tab_count().1, now);
            }
            Command::Scroll(dy) => b.scroll_pixels(0.0, *dy, now),
            Command::ScrollTo(y) => b.scroll_to(*y, now),
            Command::Glide(dy, speed) => b.glide(*dy, *speed, now),
            Command::Click(x, y) => click(b, *x, *y, now),
            Command::RightClick(x, y, shift) => {
                let mods = Mods { shift: *shift, ..Mods::default() };
                b.pointer_moved(*x, *y);
                b.secondary(true, mods, now);
                b.secondary(false, mods, now);
            }
            Command::CtrlClick(x, y) => {
                b.pointer_moved(*x, *y);
                b.pointer_pressed(Mods { ctrl: true, ..Mods::default() }, now);
                b.pointer_released(false, now);
            }
            Command::Menu(label) => expect(b.choose_menu(label, now), format!("the menu is {:?}", b.menu()))?,
            Command::ExpectZoom(percent) => expect(b.zoom() == *percent, format!("the page is at {} %", b.zoom()))?,
            Command::Dialog(accept, stop) => expect(b.answer_dialog(*accept, *stop), "there is no dialog".into())?,
            Command::Move(x, y) => b.pointer_moved(*x, *y),
            Command::ClickLink(text) => b.find_link(text),
            Command::ClickOn(js, _) => b.eval(&format!(
                "(()=>{{const e=({js}),r=e&&e.getBoundingClientRect();if(!r||!r.width||!r.height)return'';\
                 const x=r.x+r.width/2,y=r.y+r.height/2;return x<0||y<0||x>innerWidth||y>innerHeight?'':x+' '+y}})()"
            )),
            Command::Key(k, m) => {
                b.key(k, *m, now);
                b.key_up(k, *m);
            }
            Command::Type(text) => {
                for c in text.chars() {
                    let key = Key::Text(c.into());
                    b.key(&key, Mods::default(), now);
                    b.key_up(&key, Mods::default());
                }
            }
            Command::Eval(source) => b.eval(source),
            Command::WaitFor(text) => b.ask_contains(text),
            Command::Back => b.traverse(-1, now),
            Command::Forward => b.traverse(1, now),
            Command::Reload(hard) => b.reload(*hard, now),
            Command::Idle(s) => {
                self.idle = Some(Idle {
                    since: now,
                    until: now + Duration::from_secs_f32(*s),
                    cpu: cpu_time(),
                    frames: b.stats.frames,
                });
            }
            Command::DarkMode(on) => b.set_dark_mode(*on),
            Command::ReduceMotion(on) => b.set_reduced_motion(*on),
            Command::Mark(name) => {
                lean_sys::release_free_memory();
                let m = lean_sys::memory();
                self.marks.push(Mark {
                    name: name.clone(),
                    footprint: m.footprint_bytes.unwrap_or(0),
                    peak: lean_sys::peak_footprint_bytes().unwrap_or(m.peak_resident_bytes),
                    resident: m.resident_bytes,
                    tiles: b.tile_usage().0,
                    pages: b.tab_memory().iter().map(|t| t.page.total()).sum(),
                });
            }
            Command::ResetStats => {
                b.stats.reset();
                self.reset = (now, cpu_time());
            }
            Command::Stats(file) => {
                let json = self.stats(b);
                if file == "-" {
                    println!("{json}");
                } else {
                    std::fs::write(file, json).map_err(|e| format!("cannot write {file}: {e}"))?;
                }
            }
            Command::ExpectUrl(t) => {
                expect(b.url().contains(t), format!("the URL is {:?}", b.url()))?
            }
            Command::ExpectTitle(t) => expect(
                b.title().contains(t),
                format!("the title is {:?}", b.title()),
            )?,
            Command::ExpectAddress(t) => expect(
                b.address().contains(t),
                format!("the address is {:?}", b.address()),
            )?,
            Command::ExpectScroll(min, max) => {
                let y = b.scroll().0 .1;
                expect(y >= *min && y <= *max, format!("the scroll offset is {y}"))?;
            }
            Command::ExpectPointer(link) => expect(
                b.over_link() == *link,
                format!("over a link: {}", b.over_link()),
            )?,
            Command::ReadAloud(on) => b.read_aloud(*on),
            Command::CheckWords(on) => b.set_checker(if *on { lean_window::Checker::of_system() } else { None }),
            Command::ExpectNoQuestion => match b.question_text() {
                Some(text) => return Err(format!("there is a question: {text}")),
                None => {}
            },
            Command::ClickQuestion(label) => {
                let (x, y) = b.question_place(label).ok_or_else(|| format!("no such answer; the question is {:?}", b.question_text()))?;
                click(b, x, y, now);
            }
            Command::ClickLogin(name) => {
                let (x, y) = login_place(b, name).ok_or_else(|| format!("there is no login of {name:?}"))?;
                click(b, x, y, now);
            }
            Command::AgentPress(serial, slot) => self.pressing = Some(b.agent_press(*serial, *slot)?),
            Command::AgentSnapshot | Command::ExpectDialog(_) | Command::ExpectMenu(_) | Command::ExpectQuestion(_) | Command::ExpectLogin(_) | Command::Part(..) => {}
            Command::ExpectTabs(n) => {
                expect(b.tab_count().0 == *n, format!("{} tabs", b.tab_count().0))?
            }
            Command::WaitLoaded
            | Command::WaitIdle
            | Command::Wait(_)
            | Command::Screenshot(_)
            | Command::Resize(..)
            | Command::DragSize(_)
            | Command::CloseWindow
            | Command::Follow
            | Command::Quit => {}
        }
        Ok(())
    }

    /// `None` if the command is done, else when to look again.
    fn finished(
        &mut self,
        b: &mut Browser,
        command: &Command,
        since: Instant,
        now: Instant,
        period: Duration,
    ) -> Result<Option<Instant>, String> {
        let soon = now + period;
        match command {
            Command::WaitLoaded => {
                if b.settled() || (b.complete() && now - since > RESTLESS) {
                    return Ok(None);
                }
                if now - since > PATIENCE {
                    return Err("the page did not load in time".into());
                }
                Ok(Some(soon))
            }
            Command::ExpectDialog(text) => match b.dialog() {
                Some((_, message)) if message.contains(text.as_str()) => Ok(None),
                _ if now - since > SCRIPT_PATIENCE => Err(format!("no dialog says {text:?}")),
                _ => Ok(Some(soon)),
            },
            Command::ExpectMenu(text) => match b.menu() {
                Some(all) if all.iter().any(|e| e.0.contains(text.as_str())) => Ok(None),
                other if now - since > SCRIPT_PATIENCE => Err(format!("no menu has {text:?}, but {other:?}")),
                _ => Ok(Some(soon)),
            },
            Command::AgentPress(..) => self.press_step(b, now - since, soon),
            Command::AgentSnapshot => snapshot_step(b, now - since, soon),
            Command::Part(role, text, touch) => match b.reading().and_then(|r| r.find(role, text)).map(|p| p.0) {
                Some(id) => {
                    if let Some(touch) = touch {
                        b.reader_wants(id, *touch, now);
                    }
                    Ok(None)
                }
                _ if now - since > SCRIPT_PATIENCE => Err(format!("nothing in the window is a {role} {text:?}")),
                _ => Ok(Some(soon)),
            },
            Command::ExpectQuestion(text) => match b.question_text() {
                Some(asked) if asked.contains(text.as_str()) => Ok(None),
                other if now - since > SCRIPT_PATIENCE => Err(format!("no question says {text:?}, but {other:?}")),
                _ => Ok(Some(soon)),
            },
            Command::ExpectLogin(name) => match login_place(b, name) {
                Some(_) => Ok(None),
                None if now - since > SCRIPT_PATIENCE => Err(format!("no list has a login of {name:?}")),
                None => Ok(Some(soon)),
            },
            Command::WaitIdle => {
                if b.settled() {
                    return Ok(None);
                }
                if now - since > SCRIPT_PATIENCE {
                    return Err("the page does not come to rest".into());
                }
                Ok(Some(soon))
            }
            Command::Eval(_) => match b.take_evaluated() {
                Some(Ok(value)) => {
                    println!("{value}");
                    Ok(None)
                }
                Some(Err(e)) => Err(e),
                None if now - since > SCRIPT_PATIENCE => Err("no answer".into()),
                None => Ok(Some(soon)),
            },
            Command::WaitFor(text) => match b.take_contains() {
                Some(true) => Ok(None),
                _ if now - since > SCRIPT_PATIENCE => Err(format!("the page does not show {text:?}")),
                Some(false) => {
                    b.ask_contains(text);
                    Ok(Some(now + Duration::from_millis(30)))
                }
                // The page may have been replaced since.
                None if (now - since).as_millis() % 500 < 20 => {
                    b.ask_contains(text);
                    Ok(Some(now + Duration::from_millis(30)))
                }
                None => Ok(Some(soon)),
            },
            Command::Wait(ms) => {
                let until = since + Duration::from_millis(*ms);
                Ok((now < until).then_some(until))
            }
            Command::Retire(to) => {
                let done = b.tab_memory().iter().all(|t| t.state == TabState::Active || t.state >= *to);
                Ok((!done && now - since < Duration::from_secs(2)).then_some(soon))
            }
            Command::Drag([x, y, x2, y2]) => {
                let part = ((now - since).as_secs_f32() / 0.5).min(1.0);
                b.pointer_moved(x + (x2 - x) * part, y + (y2 - y) * part);
                if part < 1.0 {
                    return Ok(Some(soon));
                }
                b.pointer_released(false, now);
                Ok(None)
            }
            Command::Glide(..) => Ok(b.moving().then_some(soon)),
            Command::Screenshot(file) => {
                // The frame on screen may lack tiles that are being painted.
                if !b.settled() && now - since < Duration::from_secs(2) {
                    return Ok(Some(soon));
                }
                screenshot(b, Path::new(file), now)?;
                Ok(None)
            }
            Command::ClickOn(_, press) => match b.take_evaluated() {
                Some(Ok(at)) => {
                    let at = at.trim_matches('"').split_once(' ').and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?)));
                    let (x, y) = at.ok_or("no such element, or it is not in view")?;
                    let (x, y) = (x * b.enlarged(), y * b.enlarged() + b.top());
                    if *press {
                        click(b, x, y, now);
                    } else {
                        b.pointer_moved(x, y);
                    }
                    Ok(None)
                }
                Some(Err(e)) => Err(e),
                None if now - since > SCRIPT_PATIENCE => Err("no answer".into()),
                None => Ok(Some(soon)),
            },
            Command::ClickLink(text) => match b.take_found_link() {
                None if now - since > Duration::from_secs(10) => Err("no answer".into()),
                None => Ok(Some(soon)),
                Some(None) => Err(format!("no link contains {text:?}")),
                Some(Some(r)) => {
                    let height = b.page_area().h as f32;
                    b.scroll_to(r.y - height / 3.0, now);
                    let ((sx, sy), _) = b.scroll();
                    // Near the start of the first line, which is part of a wrapped link too.
                    let (dx, dy) = (r.width.min(12.0) / 2.0, r.height.min(16.0) / 2.0);
                    let z = b.enlarged();
                    click(b, (r.x + dx - sx) * z, (r.y + dy - sy) * z + b.top(), now);
                    Ok(None)
                }
            },
            Command::Idle(_) => {
                let Some(i) = &self.idle else { return Ok(None) };
                if now < i.until {
                    return Ok(Some(i.until));
                }
                self.idled = Some(IdleResult {
                    seconds: (now - i.since).as_secs_f64(),
                    cpu_ms: (cpu_time() - i.cpu).as_secs_f64() * 1000.0,
                    frames: b.stats.frames - i.frames,
                });
                self.idle = None;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn stats(&self, b: &Browser) -> String {
        let spread = |s: Spread| {
            JsonObject::new()
                .uint("count", s.count as u64)
                .float("median", s.median)
                .float("p95", s.p95)
                .float("p99", s.p99)
                .float("max", s.max)
        };
        let mb = |v: u64| v as f64 / f64::from(1 << 20);
        let ((_, y), (_, max)) = b.scroll();
        let (tile_bytes, tile_budget, tiles) = b.tile_usage();
        let m = lean_sys::memory();
        let mut marks = JsonObject::new();
        for k in &self.marks {
            let o = JsonObject::new()
                .float("footprint_mb", mb(k.footprint))
                .float("peak_footprint_mb", mb(k.peak))
                .float("resident_mb", mb(k.resident))
                .float("tiles_mb", mb(k.tiles as u64))
                .float("pages_mb", mb(k.pages as u64));
            marks = marks.object(&k.name, o);
        }
        let mut tabs = JsonObject::new();
        for (i, t) in b.tab_memory().into_iter().enumerate() {
            let o = JsonObject::new()
                .string("title", &t.title)
                .string("state", t.state.name())
                .uint("dom", t.page.dom as u64)
                .uint("styles", t.page.styles as u64)
                .uint("layout", t.page.layout as u64)
                .uint("images_encoded", t.page.images_encoded as u64)
                .uint("images_decoded", t.page.images_decoded as u64)
                .uint("canvases", t.page.canvases as u64)
                .uint("fonts", t.page.fonts as u64)
                .uint("script", t.page.script as u64)
                .uint("frames", t.page.frames as u64)
                .uint("decoders", t.page.decoders as u64)
                .uint("processes", t.page.processes as u64)
                .uint("tiles", t.tiles as u64);
            let usage = t.account.usage();
            let kinds = usage.largest().into_iter().fold(JsonObject::new(), |o, (kind, bytes)| o.uint(kind.name(), bytes));
            let o = o.object("by_kind", kinds);
            tabs = tabs.object(&(i + 1).to_string(), o);
        }
        let mut returns = JsonObject::new();
        for from in [TabState::Hidden, TabState::Frozen, TabState::Discarded] {
            let ms = |f: fn(&Return) -> Duration| {
                let of = b.returns().iter().filter(|r| r.from == from);
                spread(Spread::of(of.map(|r| f(r).as_secs_f32() * 1000.0)))
            };
            let o = JsonObject::new().object("first_ms", ms(|r| r.first)).object("live_ms", ms(|r| r.live));
            returns = returns.object(from.name(), o);
        }
        let mut out = JsonObject::new()
            .string("url", b.url())
            .string("title", b.title())
            .uint("frames", b.stats.frames)
            .uint("dropped_frames", b.stats.dropped)
            .uint("incomplete_frames", b.stats.incomplete)
            .uint("stale_frames", b.stats.stale)
            .object("frame_work_ms", spread(b.stats.work()))
            .object("frame_interval_ms", spread(b.stats.intervals()))
            .object("input_latency_ms", spread(b.stats.latency()))
            .object("update_latency_ms", spread(Spread::of(b.update_latency())))
            .object("resize_ms", spread(Spread::of(b.resize_latency())))
            .object("settle_ms", spread(Spread::of(b.settle_latency())))
            .object(
                "wait_loaded_ms",
                spread(Spread::of(self.loads_ms.iter().copied())),
            )
            .float("seconds", self.reset.0.elapsed().as_secs_f64())
            .float("cpu_ms", (cpu_time() - self.reset.1).as_secs_f64() * 1000.0)
            .float("layout_ms", b.layout_time().as_secs_f64() * 1000.0)
            .float("scroll_y", y.into())
            .float("scroll_max", max.into())
            .float("footprint_mb", mb(m.footprint_bytes.unwrap_or(0)))
            .float(
                "peak_footprint_mb",
                mb(lean_sys::peak_footprint_bytes().unwrap_or(0)),
            )
            .float("page_processes_mb", mb(b.page_processes().1 as u64))
            .uint("tile_bytes", tile_bytes as u64)
            .uint("tile_budget", tile_budget as u64)
            .uint("tiles", tiles as u64)
            .uint("raster_threads", b.raster_usage().0 as u64)
            .uint("raster_image_bytes", b.raster_usage().1 as u64)
            .object("returns", returns)
            .object("marks", marks)
            .object("tabs", tabs);
        if let Some(i) = &self.idled {
            let o = JsonObject::new()
                .float("seconds", i.seconds)
                .float("cpu_ms", i.cpu_ms)
                .float("cpu_percent", i.cpu_ms / i.seconds / 10.0)
                .uint("frames", i.frames);
            out = out.object("idle", o);
        }
        out.finish()
    }
}

/// Reads commands from the standard input on a thread of its own.
fn follow() -> Receiver<Result<(usize, Command), String>> {
    let (send, receive) = sync_channel(64);
    std::thread::spawn(move || {
        for (i, line) in std::io::stdin().lock().lines().enumerate() {
            let Ok(line) = line else { return };
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let next = parse_line(line).map(|c| (i + 1, c)).ok_or_else(|| format!("cannot understand \"{line}\""));
            if send.send(next).is_err() {
                return;
            }
        }
    });
    receive
}

/// Where a saved login is in the list at a field.
fn login_place(b: &Browser, name: &str) -> Option<(f32, f32)> {
    let (names, at) = b.password_offer()?;
    let row = names.iter().position(|n| *n == name)?;
    // The first line says what this is.
    Some((at.x + at.width / 2.0, at.y + (row as f32 + 1.5) * ui::ROW)).filter(|p| p.1 < at.y + at.height)
}

fn click(b: &mut Browser, x: f32, y: f32, now: Instant) {
    b.pointer_moved(x, y);
    b.pointer_pressed(Mods::default(), now);
    b.pointer_released(false, now);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic(width: u32, local_only: bool, private: bool) -> Browser {
        let options = lean_window::Options { local_only, private, system_pressure: false, ..Default::default() };
        Browser::new(options, (width, 720), 1.0, std::sync::Arc::new(|| {}))
    }

    fn pump(b: &mut Browser, width: u32, mut ready: impl FnMut(&mut Browser) -> bool) {
        let mut pixels = vec![0; width as usize * 720];
        let start = Instant::now();
        loop {
            let now = Instant::now();
            b.update(now);
            if b.needs_frame() {
                b.draw(&mut pixels, now);
            }
            if ready(b) { break; }
            assert!(start.elapsed() < SCRIPT_PATIENCE, "synthetic page timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn settings_controls_fit_and_take_focus() {
        for width in [360, 390, 1440] {
            let mut b = synthetic(width, true, false);
            b.navigate("about:settings", Instant::now());
            pump(&mut b, width, |b| b.settled());
            b.eval("(() => {
                const controls = ['#filter','[name=default-zoom]','[name=user-agent]','[name=start-page]','#forget'].map(s => document.querySelector(s));
                return controls.map(c => {
                    c.focus();
                    const r = c.getBoundingClientRect();
                    return document.activeElement === c && r.left >= 0 && r.width > 0 && r.right <= innerWidth;
                }).join();
            })()");
            pump(&mut b, width, |b| {
                let Some(result) = b.take_evaluated() else { return false };
                assert_eq!(result.unwrap(), "true,true,true,true,true", "width {width}");
                true
            });
        }
    }

    #[test]
    fn snapshot_writes_only_current_page_control_metadata() {
        let mut b = synthetic(600, true, false);
        b.read_aloud(true);
        let mut out = Vec::new();
        assert!(!write_snapshot(&mut b, &mut out).unwrap());
        let fixture = "data:text/html,<title>fixture</title><input value=sample><input type=password value=sample>\
            <button disabled aria-label=sample>sample</button><a href='about:blank'>sample</a>\
            <input type=checkbox checked aria-label=sample><textarea>sample</textarea>";
        b.navigate(fixture, Instant::now());
        pump(&mut b, 600, |b| write_snapshot(b, &mut out).unwrap());
        assert_eq!(out.iter().filter(|&&c| c == b'\n').count(), 1);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&out).unwrap(), serde_json::json!({"controls": [
            {"index": 1, "ref": "1:1", "role": "Button", "disabled": true},
            {"index": 2, "ref": "1:2", "role": "Link", "disabled": false},
            {"index": 3, "ref": "1:3", "role": "CheckBox", "disabled": false}
        ]}));
        let mut runner = Runner::new(parse("agent-snapshot").unwrap());
        assert!(matches!(runner.step(&mut b, Instant::now(), Duration::from_millis(16)), Ok(Step::Done)));
        out.clear();
        b.navigate("data:text/html,<p>sample</p>", Instant::now());
        assert!(!write_snapshot(&mut b, &mut out).unwrap());
        pump(&mut b, 600, |b| write_snapshot(b, &mut out).unwrap());
        assert_eq!(out, b"{\"controls\":[]}\n");
    }

    #[test]
    fn snapshot_waits_for_a_page_and_bounds_its_output() {
        let mut b = synthetic(600, true, false);
        b.read_aloud(true);
        assert!(snapshot_step(&mut b, SCRIPT_PATIENCE + Duration::from_secs(1), Instant::now()).is_err());
        let page = format!("data:text/html,{}", "<button>sample</button>".repeat(205));
        b.navigate(&page, Instant::now());
        let mut out = Vec::new();
        pump(&mut b, 600, |b| write_snapshot(b, &mut out).unwrap());
        let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(json["controls"].as_array().unwrap().len(), 200);
        assert_eq!(json["controls"][199]["index"], 200);
    }

    #[test]
    fn snapshot_refuses_unsafe_contexts_without_output() {
        for (local, private, error) in [(true, true, "private"), (false, false, "--local-only"), (true, false, "read-aloud")] {
            let mut b = synthetic(600, local, private);
            b.read_aloud(private || !local);
            let mut out = Vec::new();
            assert!(write_snapshot(&mut b, &mut out).unwrap_err().contains(error));
            assert!(out.is_empty());
            assert!(b.agent_press(1, 1).unwrap_err().contains(error));
            let mut runner = Runner::new(parse("agent-snapshot").unwrap());
            assert!(matches!(runner.step(&mut b, Instant::now(), Duration::from_millis(16)), Err(e) if e.contains(error)));
        }
    }

    #[test]
    fn agent_example_runs_offscreen() {
        let commands = parse(include_str!("../tests/agent-press.driver")).unwrap();
        let options = lean_window::Options { local_only: true, system_pressure: false, ..Default::default() };
        crate::offscreen::run(options, (600, 720), 1.0, commands).unwrap();
    }

    #[test]
    fn agent_rejects_an_old_reference_after_a_new_reading() {
        let mut b = snapshot_page(r#"<button onclick="this.textContent='Changed'">Change</button><button>Same</button>"#);
        let id = b.reading().unwrap().find("Button", "Change").unwrap().0;
        assert!(b.reader_wants(id, Touch::Press, Instant::now()));
        pump(&mut b, 600, |b| b.reading().is_some_and(|r| r.find("Button", "Changed").is_some()));
        let mut runner = Runner::new(parse("agent-press 1:2").unwrap());
        assert!(runner.step(&mut b, Instant::now(), Duration::from_millis(5)).is_err());
    }

    #[test]
    fn agent_presses_only_the_referenced_duplicate() {
        let mut b = synthetic(600, true, false);
        b.navigate("data:text/html,<title>ready</title><button onclick=\"document.title='wrong'\">Same</button>\
            <button onclick=\"document.title='second'\">Same</button>", Instant::now());
        let mut runner = Runner::new(parse("wait-loaded\nread-aloud on\nagent-snapshot\nagent-press 1:2").unwrap());
        pump(&mut b, 600, |b| matches!(runner.step(b, Instant::now(), Duration::from_millis(5)).unwrap(), Step::Done));
        pump(&mut b, 600, |b| b.title() == "second");
    }

    fn snapshot_page(html: &str) -> Browser {
        let mut b = synthetic(600, true, false);
        b.read_aloud(true);
        b.navigate(&format!("data:text/html,<title>ready</title>{html}"), Instant::now());
        let mut out = Vec::new();
        pump(&mut b, 600, |b| write_snapshot(b, &mut out).unwrap());
        b
    }

    #[test]
    fn agent_press_allows_the_script_to_answer_an_alert() {
        let mut b = snapshot_page(r#"<button onclick="alert(1);document.title+='!';">Same</button>"#);
        let mut runner = Runner::new(parse("agent-press 1:1\nexpect-dialog 1\ndialog accept").unwrap());
        let tick = Duration::from_millis(5);
        let start = Instant::now();
        let _ = runner.step(&mut b, start, tick).unwrap();
        pump(&mut b, 600, |b| b.dialog().is_some());
        assert_eq!(b.dialog().unwrap().1, "1");
        assert!(matches!(runner.step(&mut b, start + SCRIPT_PATIENCE + tick, tick).unwrap(), Step::Done));
        pump(&mut b, 600, |b| b.settled() && b.title() == "ready!");
        assert!(b.dialog().is_none());
    }

    #[test]
    fn agent_press_is_accepted_while_a_slow_handler_is_still_running() {
        // The confirmation is a synchronous barrier. Advance only the driver's clock.
        let mut b = snapshot_page(r#"<button onclick="document.title+=confirm('pause')?'yes':'no'">Same</button>"#);
        let mut runner = Runner::new(parse("agent-press 1:1").unwrap());
        let tick = Duration::from_millis(5);
        let start = Instant::now();
        let _ = runner.step(&mut b, start, tick).unwrap();
        pump(&mut b, 600, |b| b.dialog().is_some());
        let late = start + SCRIPT_PATIENCE * 2;
        for _ in 0..2 {
            assert!(matches!(runner.step(&mut b, late, tick).unwrap(), Step::Done));
            assert_eq!(b.dialog().unwrap().1, "pause");
        }
        let mut answer = Runner::new(parse("dialog dismiss").unwrap());
        assert!(matches!(answer.step(&mut b, late, tick).unwrap(), Step::Done));
        pump(&mut b, 600, |b| b.settled() && b.title() == "readyno");
        assert!(b.dialog().is_none());
    }

    #[test]
    fn agent_acceptance_consumes_the_snapshot_once() {
        let b = snapshot_page("<button>Same</button>");
        let first = b.agent_press(1, 1).unwrap();
        let second = b.agent_press(1, 1);
        assert_eq!(first.recv_timeout(SCRIPT_PATIENCE), Ok(true));
        if let Ok(queued) = second {
            assert_eq!(queued.recv_timeout(SCRIPT_PATIENCE), Ok(false));
        }
        assert!(b.agent_press(1, 1).is_err());
    }

    #[test]
    fn agent_timeout_cancels_a_press_still_in_the_queue() {
        let mut b = snapshot_page(r#"<button onclick="alert('hold')">Hold</button>
            <button onclick="document.title='wrong'">Same</button>"#);
        let id = b.reading().unwrap().find("Button", "Hold").unwrap().0;
        assert!(b.reader_wants(id, Touch::Press, Instant::now()));
        let mut runner = Runner::new(parse("agent-press 1:2").unwrap());
        let tick = Duration::from_millis(5);
        let start = Instant::now();
        assert!(matches!(runner.step(&mut b, start, tick), Ok(Step::Wait(_))));
        pump(&mut b, 600, |b| b.dialog().is_some());
        assert!(runner.step(&mut b, start + SCRIPT_PATIENCE, tick).is_err());
        assert_eq!(b.dialog().unwrap().1, "hold");
        let mut answer = Runner::new(parse("dialog accept").unwrap());
        assert!(matches!(answer.step(&mut b, Instant::now(), tick).unwrap(), Step::Done));
        pump(&mut b, 600, |b| b.settled());
        assert_eq!(b.title(), "ready");
    }

    #[test]
    fn agent_respects_the_first_legend_of_a_disabled_fieldset() {
        let mut b = snapshot_page(r#"<fieldset disabled><legend><button onclick="document.title='first'">A</button></legend>
            <legend><button>B</button></legend><button>C</button></fieldset>"#);
        assert!(b.agent_press(1, 2).unwrap_err().contains("disabled"));
        assert!(b.agent_press(1, 3).unwrap_err().contains("disabled"));
        let reply = b.agent_press(1, 1).unwrap();
        pump(&mut b, 600, |b| b.title() == "first");
        assert_eq!(reply.try_recv(), Ok(true));
    }

    #[test]
    fn agent_rejects_missing_disabled_and_superseded_references() {
        let mut b = snapshot_page("<button disabled>Same</button><button>Same</button>");
        assert!(b.agent_press(1, 1).is_err());
        assert!(b.agent_press(1, 3).is_err());
        assert!(b.agent_press(2, 2).is_err());
        assert!(write_snapshot(&mut b, &mut Vec::new()).unwrap());
        assert!(b.agent_press(1, 2).is_err());
        b.read_aloud(false);
        b.read_aloud(true);
        assert!(b.agent_press(2, 2).is_err());
    }

    #[test]
    fn agent_rejects_a_tab_round_trip_and_document_replacement() {
        let mut b = snapshot_page("<button>Same</button>");
        b.open_tab("about:blank", true, Instant::now());
        b.select_tab(1, Instant::now());
        b.select_tab(0, Instant::now());
        assert!(b.agent_press(1, 1).is_err());
        pump(&mut b, 600, |b| write_snapshot(b, &mut Vec::new()).unwrap());
        b.navigate("data:text/html,<title>new</title><button>Same</button>", Instant::now());
        assert!(b.agent_press(2, 1).is_err());
        pump(&mut b, 600, |b| b.title() == "new" && b.settled());
        assert!(b.agent_press(2, 1).is_err());
    }

    #[test]
    fn agent_rechecks_on_the_page_before_the_next_tree_arrives() {
        for change in ["t.disabled=true", "t.replaceWith(t.cloneNode(true))", "t.parentNode.appendChild(t)", "t.textContent='Other'"] {
            let mut b = snapshot_page(&format!(r#"<button onclick="const t=document.getElementById('target');{change}">Change</button>
                <button id=target onclick="document.title='wrong'">Same</button><button>Same</button>"#));
            // Queue both actions before the browser can consume another reading.
            let id = b.reading().unwrap().find("Button", "Change").unwrap().0;
            assert!(b.reader_wants(id, Touch::Press, Instant::now()));
            let reply = b.agent_press(1, 2).unwrap();
            pump(&mut b, 600, |_| match reply.try_recv() {
                Ok(pressed) => { assert!(!pressed, "{change}"); true }
                Err(TryRecvError::Empty) => false,
                Err(_) => panic!("missing acknowledgement"),
            });
            assert_eq!(b.title(), "ready");
        }
    }

    #[test]
    fn agent_press_needs_an_exact_reference() {
        assert!(parse("agent-press 1:2").is_ok());
        for bad in ["", "2", "1:0", "0:1", "1:201", "1:2 extra", "1:2:3", "+1:2", "1:Same"] {
            assert!(parse(&format!("agent-press {bad}")).is_err());
        }
    }

    #[test]
    fn snapshot_command_takes_no_arguments() {
        assert_eq!(parse("agent-snapshot").unwrap(), [(1, Command::AgentSnapshot)]);
        assert!(parse("agent-snapshot unexpected").is_err());
    }

    #[test]
    fn parsing() {
        let s = parse(
            "# comment\n\nopen https://a.test/\nwait-loaded\nscroll -20.5\nglide 100 500\n click 1 2 \nkey cmd+l\n\
             type two words\neval 1 + 1\nwait-for some text\nmouse-move 3 4\nresize 800 600\nexpect-pointer link\nquit",
        )
        .unwrap();
        assert_eq!(s[0], (3, Command::Open("https://a.test/".into())));
        assert_eq!(s[2].1, Command::Scroll(-20.5));
        assert_eq!(s[4], (7, Command::Click(1.0, 2.0)));
        assert_eq!(s[6].1, Command::Type("two words".into()));
        assert_eq!(s.last().unwrap().1, Command::Quit);
        let s = parse("right-click 1 2\nshift-right-click 1 2\nctrl-click 1 2\nexpect-menu Save Link\nmenu Back\nexpect-zoom 110").unwrap();
        assert_eq!((&s[0].1, &s[1].1), (&Command::RightClick(1.0, 2.0, false), &Command::RightClick(1.0, 2.0, true)));
        assert_eq!((&s[3].1, &s[5].1), (&Command::ExpectMenu("Save Link".into()), &Command::ExpectZoom(110)));
        let s = parse("click-on document.links[0]\npoint-at document.body\nfollow").unwrap();
        assert_eq!((&s[0].1, &s[2].1), (&Command::ClickOn("document.links[0]".into(), true), &Command::Follow));
        let s = parse("read-aloud on\npress-part Button Two words").unwrap();
        assert_eq!((&s[0].1, &s[1].1), (&Command::ReadAloud(true), &Command::Part("Button".into(), "Two words".into(), Some(Touch::Press))));
        for bad in [
            "open",
            "right-click 1",
            "expect-zoom x",
            "scheme",
            "scheme auto",
            "scheme dark light",
            "scroll x",
            "click 1",
            "glide 5 0",
            "tab 0",
            "key nope",
            "jump",
            "scroll NaN",
            "idle -1",
            "drag-size 1 2 3 4",
            "drag-size 800 600 700 600 0",
        ] {
            let e = parse(&format!("wait-loaded\n{bad}")).unwrap_err();
            assert!(e.starts_with("line 2:"), "{e}");
        }
    }

    #[test]
    fn cpu_time_grows() {
        let before = cpu_time();
        let mut x = 1u64;
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(30) {
            x = std::hint::black_box(x.wrapping_mul(3));
        }
        assert!(cpu_time() - before > Duration::from_millis(10));
    }
}
